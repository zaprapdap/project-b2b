// SPDX-License-Identifier: GPL-3.0-or-later
// Mixxx Controller Script for B2B Connect (Tier 1 Open-Source Integration)
//
// Installation:
//   Copy `B2BConnect.scripts.js` and `B2BConnect.midi.xml` into your Mixxx user
//   controllers directory, enable "B2B Connect Sync Bridge" in Mixxx Preferences -> Controllers.
//   Mixxx will emit real-time master deck BPM, beat phase, and play state over MIDI Clock / CC
//   to B2B Connect without touching your music library or audio routing.

var B2BConnect = {};
B2BConnect.timerId = 0;

B2BConnect.init = function (id, debugging) {
    // Poll active master deck every 50 ms (20 Hz) and emit compact MIDI/SysEx telemetry
    B2BConnect.timerId = engine.beginTimer(50, function () {
        var deck = B2BConnect.activeDeck();
        var bpm = engine.getValue(deck, "bpm") || 0.0;
        var playing = engine.getValue(deck, "play") > 0.5 ? 1 : 0;
        var beatDist = engine.getValue(deck, "beat_distance") || 0.0; // 0.0..1.0

        // Encode BPM * 100 across two 7-bit MIDI CC bytes (CC 102 MSB, CC 103 LSB)
        // Encode beat phase (0..127) on CC 104, play state on CC 105
        var bpmScaled = Math.max(0, Math.min(16383, Math.round(bpm * 100)));
        midi.sendShortMsg(0xB0, 102, (bpmScaled >> 7) & 0x7F);
        midi.sendShortMsg(0xB0, 103, bpmScaled & 0x7F);
        midi.sendShortMsg(0xB0, 104, Math.max(0, Math.min(127, Math.round(beatDist * 127))));
        midi.sendShortMsg(0xB0, 105, playing ? 127 : 0);
    });
};

B2BConnect.activeDeck = function () {
    if (engine.getValue("[Channel1]", "play") > 0.5 && engine.getValue("[Channel1]", "volume") > 0.05) {
        return "[Channel1]";
    }
    if (engine.getValue("[Channel2]", "play") > 0.5 && engine.getValue("[Channel2]", "volume") > 0.05) {
        return "[Channel2]";
    }
    return "[Channel1]";
};

B2BConnect.shutdown = function () {
    if (B2BConnect.timerId) {
        engine.stopTimer(B2BConnect.timerId);
        B2BConnect.timerId = 0;
    }
};
