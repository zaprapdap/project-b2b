// SPDX-License-Identifier: GPL-3.0-or-later
//! Wait-free Single-Producer Single-Consumer (SPSC) lock-free ring buffer for real-time audio threads.
//!
//! Guarantees zero heap allocation, zero mutex locking, and cache-line separation between
//! producer (`write_pos`) and consumer (`read_pos`) indices.

use std::cell::UnsafeCell;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

#[repr(align(64))]
struct CachePaddedAtomicUsize(AtomicUsize);

struct RingInner<T> {
    buf: Box<[UnsafeCell<T>]>,
    mask: usize,
    capacity: usize,
    write_pos: CachePaddedAtomicUsize,
    read_pos: CachePaddedAtomicUsize,
}

// SAFETY: Access to disjoint index ranges is strictly synchronized via Acquire/Release
// on `write_pos` and `read_pos` with exactly one RingProducer and one RingConsumer.
unsafe impl<T: Send> Sync for RingInner<T> {}
unsafe impl<T: Send> Send for RingInner<T> {}

pub struct RingProducer<T> {
    inner: Arc<RingInner<T>>,
}

pub struct RingConsumer<T> {
    inner: Arc<RingInner<T>>,
}

/// Create a wait-free SPSC ring buffer with capacity rounded up to the next power of two.
pub fn spsc_ring_buffer<T: Copy + Default>(min_capacity: usize) -> (RingProducer<T>, RingConsumer<T>) {
    let capacity = min_capacity.max(2).next_power_of_two();
    let mut vec = Vec::with_capacity(capacity);
    for _ in 0..capacity {
        vec.push(UnsafeCell::new(T::default()));
    }
    let inner = Arc::new(RingInner {
        buf: vec.into_boxed_slice(),
        mask: capacity - 1,
        capacity,
        write_pos: CachePaddedAtomicUsize(AtomicUsize::new(0)),
        read_pos: CachePaddedAtomicUsize(AtomicUsize::new(0)),
    });
    (
        RingProducer {
            inner: Arc::clone(&inner),
        },
        RingConsumer { inner },
    )
}

impl<T: Copy> RingProducer<T> {
    #[inline]
    pub fn capacity(&self) -> usize {
        self.inner.capacity
    }

    #[inline]
    pub fn len(&self) -> usize {
        let w = self.inner.write_pos.0.load(Ordering::Relaxed);
        let r = self.inner.read_pos.0.load(Ordering::Acquire);
        w.wrapping_sub(r)
    }

    #[inline]
    pub fn available_write(&self) -> usize {
        self.inner.capacity - self.len()
    }

    /// Push as many elements from `src` as fit without blocking or allocating.
    /// Returns the number of elements written.
    #[inline]
    pub fn push_slice(&mut self, src: &[T]) -> usize {
        let w = self.inner.write_pos.0.load(Ordering::Relaxed);
        let r = self.inner.read_pos.0.load(Ordering::Acquire);
        let free = self.inner.capacity - w.wrapping_sub(r);
        let count = src.len().min(free);
        let mask = self.inner.mask;
        for (i, &val) in src.iter().take(count).enumerate() {
            let slot = (w.wrapping_add(i)) & mask;
            // SAFETY: slot is exclusively owned by producer until write_pos Release store.
            unsafe {
                *self.inner.buf[slot].get() = val;
            }
        }
        self.inner
            .write_pos
            .0
            .store(w.wrapping_add(count), Ordering::Release);
        count
    }
}

impl<T: Copy> RingConsumer<T> {
    #[inline]
    pub fn capacity(&self) -> usize {
        self.inner.capacity
    }

    #[inline]
    pub fn len(&self) -> usize {
        let w = self.inner.write_pos.0.load(Ordering::Acquire);
        let r = self.inner.read_pos.0.load(Ordering::Relaxed);
        w.wrapping_sub(r)
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Pop up to `dst.len()` elements without blocking or allocating.
    /// Returns the number of elements read.
    #[inline]
    pub fn pop_slice(&mut self, dst: &mut [T]) -> usize {
        let r = self.inner.read_pos.0.load(Ordering::Relaxed);
        let w = self.inner.write_pos.0.load(Ordering::Acquire);
        let avail = w.wrapping_sub(r);
        let count = dst.len().min(avail);
        let mask = self.inner.mask;
        for (i, out) in dst.iter_mut().take(count).enumerate() {
            let slot = (r.wrapping_add(i)) & mask;
            // SAFETY: slot was published by producer Release store prior to our Acquire load.
            *out = unsafe { *self.inner.buf[slot].get() };
        }
        self.inner
            .read_pos
            .0
            .store(r.wrapping_add(count), Ordering::Release);
        count
    }

    /// Discard `count` buffered elements without copying.
    #[inline]
    pub fn skip(&mut self, count: usize) -> usize {
        let r = self.inner.read_pos.0.load(Ordering::Relaxed);
        let w = self.inner.write_pos.0.load(Ordering::Acquire);
        let avail = w.wrapping_sub(r);
        let skipped = count.min(avail);
        self.inner
            .read_pos
            .0
            .store(r.wrapping_add(skipped), Ordering::Release);
        skipped
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread;

    #[test]
    fn multithreaded_spsc_transfers_one_million_samples_bit_exact() {
        let (mut tx, mut rx) = spsc_ring_buffer::<u32>(4096);
        let total = 1_000_000u32;

        let prod = thread::spawn(move || {
            let mut next = 0u32;
            let mut chunk = [0u32; 256];
            while next < total {
                let n = ((total - next) as usize).min(chunk.len());
                for (i, slot) in chunk.iter_mut().take(n).enumerate() {
                    *slot = next + i as u32;
                }
                let mut offset = 0;
                while offset < n {
                    let w = tx.push_slice(&chunk[offset..n]);
                    if w == 0 {
                        thread::yield_now();
                    } else {
                        offset += w;
                    }
                }
                next += n as u32;
            }
        });

        let mut expected = 0u32;
        let mut out = [0u32; 192];
        while expected < total {
            let r = rx.pop_slice(&mut out);
            if r == 0 {
                thread::yield_now();
                continue;
            }
            for &v in &out[..r] {
                assert_eq!(v, expected, "ring buffer corruption at index {}", expected);
                expected += 1;
            }
        }
        prod.join().unwrap();
        assert!(rx.is_empty());
    }
}
