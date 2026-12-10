# B2B Connect — DJ User Guide

> **License:** CC BY 4.0

Welcome to **B2B Connect** — the free, open-source virtual cable connecting two remote DJ booths over the Internet.

You keep using your existing DJ software, controller, audio interface, and headphones. B2B Connect handles encrypted audio transport, master mixing, OBS livestream output (**B2B Master**), and 3-track recording.

---

## 1. Quick Start (5 Minutes)

1. **Install B2B Connect** and the **B2B Master** virtual audio device (see [INSTALLATION.md](../installation/INSTALLATION.md)).
2. **Plug in wired Ethernet** if possible. Wi-Fi works, but wired Ethernet dramatically reduces audio jitter and latency.
3. Open **B2B Connect** -> **2. Audio & Wizard**:
   - Step 1: Pick the audio source carrying your DJ software's Master Output.
   - Step 2: Pick your headphones/booth monitor device and adjust incoming remote volume.
   - Step 3: Play a track in your DJ app and verify the green L/R bars move cleanly without triggering red clip LEDs.
4. Go to **1. Session**:
   - **DJ 1 (Master Host):** Click **Create Session** and send the Room Code (e.g. `ABCD-EFGH`) or Invite Link (`b2bconnect://join/ABCD-EFGH`) to DJ 2.
   - **DJ 2 (Guest):** Paste the Room Code or Invite Link and click **Join DJ**.
5. Once status shows **Connected**, both DJs hear each other in stereo 48 kHz Opus audio!

---

## 2. DJ Software Setup (Universal Audio + Optional Sync)

Universal audio capture works with **every** DJ application. Follow these audio output settings to avoid exclusive-mode lockouts:

| DJ Software | Recommended Audio Output Setting | Optional Tempo/Beat Sync |
| :--- | :--- | :--- |
| **Algoriddim djay Pro** | Route **Main Output** to your controller/loopback and **Pre-Cueing** to headphones (`Ch 3–4`). **CRITICAL: Keep `Split Output` OFF** so Master stays true 48 kHz stereo and headphone cue never leaks to your partner or OBS. | Enable **Ableton Link** (macOS: top-right Main Volume / `⌘,`; Windows: top-left `≡` menu -> Ableton Link) **AND turn Deck `SYNC` ON**. Recommend `Settings -> General -> Sync Mode -> BPM Only`. |
| **Rekordbox** | Enable **"Output audio from the computer's built-in speakers and your DJ equipment" (PC Master Out)** in *Preferences -> Audio*, then capture that shared output/loopback in B2B Connect. | Enable **Ableton Link** (Performance Mode) for local bridge, or use B2B Connect's built-in Audio BPM Analysis. |
| **Serato DJ Pro** | Enable **"Make Audio Available to Other Applications"** in *Settings -> Audio*, or route via hardware/WASAPI loopback. | Enable **Ableton Link** locally, or use Audio BPM Analysis. (Serato does not emit software MIDI Clock.) |
| **Traktor Pro** | Select shared audio or route Master Output to an interface/loopback channel captured by B2B Connect. | Enable **Ableton Link** or **Send MIDI Clock** in Traktor Preferences. |
| **VirtualDJ** | Use Dual-Output / Shared audio output in *Settings -> Audio*. | Enable **OS2L** (for direct BPM & beat phase) or **Ableton Link**. |
| **Mixxx** | Select your shared audio output or loopback source in *Preferences -> Sound Hardware*. | Install `crates/dj-integrations/mixxx/B2BConnect.scripts.js` + `.midi.xml` in Mixxx Controllers for direct BPM, beat phase, and deck transport telemetry. |

### 2.1 Live BPM Sync Across the Internet (Ableton Link Bridge)

B2B Connect includes a native **Ableton Link 4.1.1** bridge so DJs on **different DJ apps** (for example, **djay Pro on macOS** and **Rekordbox or Serato on Windows**) can lock exact BPM over the Internet:

1. Open **4. Synchronization** and switch **`Ableton Link Bridge: ON`**.
2. Enable **Ableton Link** inside your DJ app (and on **djay Pro**, remember to turn **Deck `SYNC` ON**). Confirm the green badge shows **`● 1 local Link app connected`**. *(You can test this solo before your partner even joins!)*
3. Pick **`Tempo Lead`** on the DJ currently setting the BPM and **`Follow Partner`** on the incoming DJ. Use **1-click `Take Tempo Lead` / `Pass Lead ->`** anytime during your set to swap cleanly without pitch-fader fights.
4. Keep **Sync Mode** on **`Sync BPM Only (Recommended)`**:
   - **Exact BPM lock works cleanly at any Internet latency** (10 ms to 300 ms+), including smooth tempo ramps.
   - Because Internet audio takes ~65–110 ms to travel between cities, Ableton Link cannot eliminate travel time — simply cue your drop on the beat by ear & jogwheel nudge, and your decks will ride together with zero BPM drift.
   - Use **`Sync BPM + Beat Phase`** when both booths are on ultra-low-latency fiber/LAN or when syncing local FX/loops.

---

## 3. Livestreaming with OBS Studio (Zero Plugins Required)

B2B Connect creates a combined stereo mix in the **Master Mixer** and exposes it to your operating system as **`B2B Master`**.

1. Connect both DJs in B2B Connect (Host operates the Master Mixer).
2. Open **OBS Studio** -> **Settings -> Audio** -> confirm **Sample Rate** is **48 kHz** and **Channels** is **Stereo**.
3. In your OBS Scene -> **Sources** -> click **`+`** -> **Audio Input Capture**.
4. Select **`B2B Master`** as the device.
5. Check B2B Connect's **Master Mixer**:
   - Balance **DJ 1** and **DJ 2** faders so transitions stay clean.
   - Enable the **Limiter** toggle (`-0.3 dBFS` ceiling) if you want transparent protection against clipping when two hot tracks overlap.
6. Confirm OBS's audio meter moves in sync with B2B Connect's Master Meter, then click **Start Streaming**!

---

## 4. Multitrack Recording (3 Independent Tracks)

Recording **never** starts automatically. To record your B2B set:
1. Open **Master Mixer** -> **Multitrack Recording**.
2. Choose **WAV 32-bit Float** (recommended for maximum headroom), **WAV 24-bit PCM**, or **FLAC 24-bit Lossless**.
3. Click **Start 3-Track Recording**. A persistent red **`● REC 3-TRACK`** indicator appears in the top bar.
4. When finished, click **Stop Recording**. B2B Connect writes:
   - `track_01_dj1.{wav|flac}` — DJ 1 dry stereo feed
   - `track_02_dj2.{wav|flac}` — DJ 2 remote stereo feed
   - `track_03_master.{wav|flac}` — Combined Master mix
   - `session_manifest.json` — Session metadata, timestamps, and honest estimated remote latency offset

WAV headers flush every second so even a power outage preserves your set up to the final second.

---

## 5. Troubleshooting & FAQ

- **"Device is locked in exclusive mode" (Windows):** Your DJ app is holding ASIO or WASAPI Exclusive access. Enable shared PC Master Out (Rekordbox) / Make Audio Available to Other Apps (Serato) or route through a second loopback output.
- **"No audio signal detected":** Play a track with the deck fader and Master knob up, and confirm your DJ software's Master Output matches the device chosen in Step 1 of the Audio Wizard.
- **Audio crackles or drops out:** Switch to wired Ethernet, close heavy background uploads, and select the **Unstable Connection** profile in *Audio -> Step 4* (increases jitter buffer and enables stronger Opus FEC).
- **Why is audible latency higher than RTT?** Network RTT only measures the round-trip wire time. Audible one-way delay equals `(RTT / 2) + capture buffer + Opus frame/lookahead (26.5 ms) + jitter buffer + playback buffer`. B2B Connect always shows both values honestly.
- **Does B2B Connect scan my music library?** Never. B2B Connect only captures audio from the live device you choose.
