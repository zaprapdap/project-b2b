# B2B Connect — DJ User Guide

> **License:** CC BY 4.0

Welcome to **B2B Connect** — the free, open-source virtual cable connecting two remote DJ booths over the Internet.

You keep using your existing DJ software, controller, audio interface, microphone, and headphones. B2B Connect handles encrypted audio transport, master mixing, 3-mode local booth monitoring, private DJ booth talkback + toggleable On-Air mic, OBS livestream output (**VB-Cable** on Windows, **BlackHole 2ch** on macOS, or OBS **Application Audio Capture**), and 3-track recording.

---

## 1. Quick Start (5 Minutes)

1. **Install B2B Connect** (see [INSTALLATION.md](../installation/INSTALLATION.md)):
   - **Windows:** Run the `.exe` installer. Optionally install free **VB-Cable** in Step 5 for dedicated OBS routing.
   - **macOS:** Open the `.dmg` for your Mac (Apple Silicon or Intel) and drag **B2B Connect** into **Applications**. Optionally install free **BlackHole 2ch** in Step 5 for dedicated OBS routing.
2. **Plug in wired Ethernet** if possible. Wi-Fi works, but wired Ethernet dramatically reduces audio jitter and latency.
3. Open **B2B Connect** -> **2. Audio & Wizard**:
   - Step 1: Pick the audio source carrying your DJ software's Master Output (and optionally pick your Booth Mic).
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

## 3. Local Booth Monitoring & Livestreaming with OBS Studio (Zero Plugins Required)

### 3.1 Choosing What You Hear Locally (Booth Monitor)
Open **3. Master Mixer** (or **2. Audio & Wizard -> Step 2**) to switch what plays into your local headphones/speakers at any time—**without ever altering OBS or your 3-track recording**:

- **Partner Only *(Default)*:** Hear only your remote partner (zero echo when cueing directly on your DJ controller headphones).
- **Master Mix:** Hear the exact post-fader, post-limiter combined Master Bus (DJ 1 + DJ 2). Great for **solo pre-stream soundchecks** and hearing exactly what your livestream audience hears!
- **Custom Mix:** Independently toggle and level **Hear Remote Partner** and **Hear My Local Booth**.
- **Automatic Feedback-Loop Guard:** If your DJ Audio Input uses loopback on the same output device as your Local Monitor, B2B Connect automatically blocks local/master passthrough to protect your ears from howling feedback and guides you to select separate headphones.

### 3.2 Connecting B2B Connect to OBS Studio

#### On Windows 10 & 11
1. Open **2. Audio & Wizard -> Step 5 (OBS & Stream Output)**.
2. Choose your preferred OBS path:
   - **Recommended (Cleanest Separation — OBS, Audacity, Reaper):** Install free **[VB-Cable](https://vb-audio.com/Cable/)** and click **Refresh & Auto-Detect** so B2B Connect sends its stream output to **`CABLE Input (VB-Audio Virtual Cable)`**. In OBS Studio, add **Audio Input Capture** -> **`CABLE Output (VB-Audio Virtual Cable)`**.
   - **No Extra Install (OBS 28+):** Pick any spare playback output (such as monitor HDMI audio) and select it in OBS **Audio Output Capture**, **or** leave OBS & Stream Output **Off**, switch Booth Monitor to **Master Mix**, and add OBS **Application Audio Capture (BETA)** targeting **`B2B Connect`**.
3. Open **OBS Studio -> Settings -> Audio** and confirm **Sample Rate** is **48 kHz** (Stereo).
4. Click **`Test OBS Feed (2s L/R)`** in Step 5, Step 6, or Master Mixer to play a soft `-12 dBFS` Left -> Right stereo pulse and confirm OBS's mixer bounces cleanly before going live!

#### On macOS
1. Open **2. Audio & Wizard -> Step 5 (OBS & Stream Output)**.
2. Choose your preferred OBS path:
   - **Recommended (Cleanest Separation — OBS, Audacity, Reaper):** Install free **[BlackHole 2ch](https://existential.audio/blackhole/)** and click **Refresh & Auto-Detect** so B2B Connect sends its stream output to **`BlackHole 2ch`**. In OBS Studio, add **Audio Input Capture** -> **`BlackHole 2ch`**.
   - **No Extra Install (macOS 13+ & OBS 29+):** Leave OBS & Stream Output **Off**, switch Booth Monitor to **Master Mix**, and add OBS **macOS Audio Capture -> Application Audio Capture** targeting **`B2B Connect`**.
3. Open **OBS Studio -> Settings -> Audio** and confirm **Sample Rate** is **48 kHz** (Stereo).
4. Click **`Test OBS Feed (2s L/R)`** to confirm OBS matches B2B Connect's Master Meter, then click **Start Streaming**!

---

## 4. DJ Booth Talkback & On-Air Broadcast Mic

B2B Connect includes a dedicated voice talkback channel right inside **3. Master Mixer** so both DJs can talk privately between transitions — or flip **ON AIR** to shout out the livestream crowd — without ever adding noise or voice compression to your DJ music.

1. **Pick Your Mic:** Select your USB or XLR microphone in **Master Mixer -> Booth Talkback & On-Air Mic** (or in **Audio Wizard -> Step 1**). Even while muted, the live green **Mic Check** meter lets you test your mic level silently before going live.
2. **Safe by Default:** Every session starts **Muted** and set to **Booth Intercom (Private)** — your mic **never** goes to OBS or your recordings unless you explicitly switch it to **ON AIR → Broadcast**.
3. **Talk Modes:**
   - **Muted:** Mic is silent to your partner and OBS (local mic meter still works for soundcheck).
   - **Push-to-Talk *(Recommended)*:** Hold the **`HOLD TO TALK`** pad or hold the `` ` `` (Backquote) key from anywhere in the app to talk; release to mute cleanly.
   - **Open Mic:** Hands-free talking with an 80 Hz rumble filter and 3-preset **Noise Gate** (**Quiet Room**, **Home Booth**, **Loud Booth / Speakers**). *Tip: Use closed-back headphones in Open Mic mode so room speakers don't bleed into the mic.*
4. **ON AIR → Broadcast & Auto-Ducking:**
   - Flip Destination from **Booth Intercom** to **ON AIR → Broadcast** to send your voice to OBS and Track 3 Master.
   - A bright red **`● ON AIR (Click to Mute)`** pill immediately appears in the top bar from every tab — click it once anytime for an instant panic mute back to private Booth Intercom.
   - **Auto-Duck Music (`-6 dB`)** smoothly lowers the broadcast music while anyone speaks On-Air, then glides back up cleanly when you stop talking.
   - **Host Safety Gate:** By default, the Master Host keeps **`Partner Mic: Booth Only`** enabled so your remote partner can talk to you privately without accidentally going on your livestream. Flip to **`Allow Partner On-Air`** when you want your partner's mic to reach OBS too.

---

## 5. Multitrack Recording (3 Independent Tracks)

Recording **never** starts automatically. To record your B2B set:
1. Open **Master Mixer** -> **Multitrack Recording**.
2. Choose **WAV 32-bit Float** (recommended for maximum headroom), **WAV 24-bit PCM**, or **FLAC 24-bit Lossless**.
3. Click **Start 3-Track Recording**. A persistent red **`● REC 3-TRACK`** indicator appears in the top bar.
4. When finished, click **Stop Recording**. B2B Connect writes:
   - `track_01_dj1.{wav|flac}` — DJ 1 dry stereo music stem (zero mic bleed)
   - `track_02_dj2.{wav|flac}` — DJ 2 remote stereo music stem (zero mic bleed)
   - `track_03_master.{wav|flac}` — Combined Master broadcast mix (includes On-Air mic when enabled)
   - `session_manifest.json` — Session metadata, timestamps, and honest estimated remote latency offset

WAV headers flush every second so even a power outage preserves your set up to the final second.

---

## 6. Troubleshooting & FAQ

- **"Device is locked in exclusive mode" (Windows):** Your DJ app is holding ASIO or WASAPI Exclusive access. Enable shared PC Master Out (Rekordbox) / Make Audio Available to Other Apps (Serato) or route through a second loopback output.
- **"No audio signal detected":** Play a track with the deck fader and Master knob up, and confirm your DJ software's Master Output matches the device chosen in Step 1 of the Audio Wizard.
- **macOS audio input is silent:** Open **System Settings -> Privacy & Security -> Microphone** and confirm **B2B Connect** is switched ON (macOS requires Microphone permission for both DJ audio interfaces and talkback mics).
- **Audio crackles or drops out:** Switch to wired Ethernet, close heavy background uploads, and select the **Unstable Connection** profile in *Audio -> Step 4* (increases jitter buffer and enables stronger Opus FEC).
- **Why is audible latency higher than RTT?** Network RTT only measures the round-trip wire time. Audible one-way delay equals `(RTT / 2) + capture buffer + Opus frame/lookahead (26.5 ms) + jitter buffer + playback buffer`. B2B Connect always shows both values honestly.
- **Does B2B Connect scan my music library?** Never. B2B Connect only captures audio from the live device you choose.
