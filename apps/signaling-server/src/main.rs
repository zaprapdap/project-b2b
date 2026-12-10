// SPDX-License-Identifier: GPL-3.0-or-later
//! Standalone binary entry point for the B2B Connect self-hostable signaling server.

use b2b_signaling_server::{SignalingServerConfig, SignalingServerHandle};
use std::env;
use std::thread;
use std::time::Duration;

fn main() {
    let mut cfg = SignalingServerConfig::default();
    if let Ok(bind) = env::var("B2B_BIND_ADDR") {
        cfg.bind_addr = bind.parse().expect("invalid B2B_BIND_ADDR");
    }
    if let Ok(base) = env::var("B2B_INVITE_BASE") {
        cfg.public_invite_base = base;
    }
    if let Ok(secret) = env::var("B2B_COTURN_SECRET") {
        cfg.coturn_auth_secret = Some(secret);
    }
    if let Ok(turn_urls) = env::var("B2B_TURN_URLS") {
        cfg.turn_urls = turn_urls
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
    }
    if let Ok(stun_urls) = env::var("B2B_STUN_URLS") {
        cfg.stun_urls = stun_urls
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
    }

    let server = SignalingServerHandle::start(cfg).expect("failed to start B2B signaling server");
    println!("B2B Connect Signaling Server listening on {}", server.ws_url());
    println!("Health:  http://{}/healthz", server.local_addr());
    println!("Metrics: http://{}/metrics", server.local_addr());

    loop {
        thread::sleep(Duration::from_secs(60));
    }
}
