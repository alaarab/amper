# Amper audio

`Audio::with_capacity` starts device-free. Use `Audio::null(capacity, recorded_calls)` to retain a bounded call log in tests, or attach the existing `observer`. The same voice admission, cue cooldowns, listener mix, ducking, and clock drive both backends. `active_voices`, `voice_mix`, `music_layers`, and `stats` expose mix state.

Call `enable_output()` during interactive startup, before loading banks. On the web, Amper's window shell calls `Audio::unlock()` directly from trusted canvas events. If the first-click handler lives outside the shell, call `unlock()` directly in the DOM handler for mouse `pointerdown`, touch or pen `pointerup`, or an activating `keydown`, before yielding to an async task or a frame. The call creates or resumes the context in the gesture. The browser may finish resuming asynchronously. Before the context is running, one-shots are skipped and loop and music requests can wait for unlock.

The browser can stop the context again after the unlock: a phone call, an app switch on iOS, a device change. `begin_frame` and every play call read the context's state, and while it is not running the mixer is back in the locked state: new one-shots are skipped, loops and music requests are held, and loops and music already playing carry on when it runs again. One-shots that were playing are removed, because the mixer would otherwise hold them frozen and play them all at once on resume. `stats().dropped_while_suspended` counts both kinds. `begin_frame` asks a stopped context to resume once a second; a gesture that reaches `unlock()` resumes it at once.

Continue calling `begin_frame()` while WebAudio starts. It submits pending loops in admission order once the context runs. The voice pool bounds the queue, and its handles let callers cancel or steal pending loops. The last pending music request wins.

The window shell records the `amper:audio-unlock` performance mark after the trusted input handler requests unlock. Browser checks can correlate it with the input timestamp and verify actual playback through WebAudio output.

A game whose clips are ranges of one file loads its banks with `load_bank_shared` or `load_bank_deferred_shared`, whose callback returns `ClipBytes::slice(buffer, range)`: no clip is copied. `load_bank_with` and `load_bank_deferred` take one buffer per clip.

Clips can be PCM WAV, Ogg Vorbis or Ogg Opus (one mono or stereo stream; it plays at 48 kHz). Every format decodes on the bank's decode threads, up to four natively, and `load_bank_deferred` keeps that off the main thread (a browser has no such thread: there it decodes a few milliseconds a frame), so a callback returns the file's bytes as they are and decodes nothing itself. Streamed music in Opus decodes one packet at a time on Kira's streaming thread, and a seek decodes again from the start of the track. In the browser, music in either format stays encoded and decodes a little at a time as it plays. A music cue in Opus that is played as a voice (`play_one_shot`, `play_loop`, `music_stem`) decodes whole at its first play there.

Use `sound(name)` to look up a cue once and pass the resulting id to `play`, `play_one_shot`, `play_loop`, or `music`. Use `stop(handle, fade_seconds)` for a cue and `music(None, fade_seconds)` to fade out music. Music loops and has two dedicated crossfade lanes. Native music decodes on Kira's streaming thread. Browser music uses the same mixer: a streamed track is decoded on the main thread into a 1.37 s buffer that a 100 ms timer and every frame top up, so it keeps playing while no frame runs. A main-thread stall longer than the buffer fades the music out and back in.

Outside browsers the output follows the default sound device. When there is none at the start, the last one is unplugged or a new one does not open, Amper looks for a device twice a second, and every five seconds after a minute, but only while frames run. A new output gets at least 15 seconds to request its first samples. After that, an output that has asked for no samples for about four seconds of running frames counts as lost too. Meanwhile the rules of a stopped browser context apply: new one-shots are skipped and counted in `stats().dropped_while_suspended`, loops and music are held, and both carry on from their place once a device plays. A one-shot that was playing carries on too if a device plays again within a second, and is removed otherwise. `Audio::has_output` is false during that time. `set_suspended`, which the client calls when a phone sends the app to the background, ends the search; clearing it looks for the device at once. During a call the client holds the stream and pauses the score. Once the session is active, the usual four-second check replaces a stream that fails to restart.

`stop` invalidates the handle at once and the voice stops counting toward bus and cue limits, so a cue can be stopped and replaced in one frame. With output, the fade keeps the voice's pool slot until the mixer reports it finished, or until 0.5 s past the fade on the frame clock when the device or browser context is not running. Fading voices never reject a cue: when no slot is free, the new cue takes a fading slot. It prefers a slot fading on another bus, then the one nearest its end. The displaced voice fades out within 5 ms beside the new cue. Each bus therefore renders at most one voice and one such 5 ms tail per slot. Without output, and for `stop(handle, 0.0)`, the slot is free at once.

`set_bus_volumes` takes linear sliders for master, music, SFX, UI, and voice. `set_muted` applies focus mute at the master bus, which leaves loop playback running. Register more buses with `register_bus` or the bank's `buses` array. Use `mixer_buses()` to list their names and slider positions. Changes through `set_bus_volume` reach cues already playing. `set_voice_limit(bus, n)` applies to the bus and its descendants. Cues that reach their own instance limit or cooldown are rejected before a bus can steal. A full bus takes the lowest eligible priority, then the quietest voice at that moment (its gain after distance, bus sliders and ducks, so a voice beyond its `far` distance goes before an audible one), then the oldest. The stolen voice fades out over 5 ms. Every steal increments `stats().stolen` and emits `AudioCall::Stolen`.

Call `begin_frame` before presenting cues to advance the audio clock, including on minimized frames. `update_spatial` receives the camera focus, a world-space screen-right direction, rig sockets, and this frame's animation events. The `update` convenience method uses world X for screen right. A cue played at `Emit::Rig` has no position until an update reads the rig's sockets. With output it starts in that frame's `update_spatial`, at the gain and pan the update computes, so its first samples are right; `voice_mix` reports silence until then. Call `end_minimized_frame` when a minimized frame skips that update. It drops unplaced one-shots and keeps loops for the first update. A game may supply `set_footstep_surface` and `set_footstep_cue` to choose sounds by rig, foot, speed, and surface; without them footstep events are ignored, and a game can play footsteps itself.

## Bank JSON

```json
{
  "buses": [{"name":"impacts","parent":"sfx","volume":0.8,"voice_limit":6}],
  "sounds": {
    "impact": {
      "files": ["impact_1.ogg", "impact_2.ogg"],
      "bus": "impacts",
      "volume": 0.8,
      "volume_range": [0.9, 1.1],
      "pitch": [0.95, 1.05],
      "class": "important",
      "priority": 4,
      "limit": 3,
      "retrigger": 0.05,
      "attenuation": {"near": 2, "far": 40, "exponent": 1.5}
    },
    "arena_music": {"files": ["arena.ogg"], "bus": "music", "loop": true}
  },
  "ducking": [
    {"when": "highlight", "duck": "music", "db": -6, "attack": 0.04, "hold": 0.15, "release": 0.45}
  ]
}
```

The sound map can also be the whole document. `variants`, `max_instances`, and `cooldown` are accepted aliases for `files`, `limit`, and `retrigger`. Priority defaults to the cue class in increasing order from ambient to normal, important, and critical. Instance limit defaults to one, and gain and pitch multipliers default to 1. `PlayParams::seed` selects the variant, pitch, and gain multiplier. World gain is full through `near` and reaches zero at `far`. `duration` supplies a metadata-only duration for headless playback without audio bytes.

Call `trigger("highlight")` on the named gameplay event. Admitted cues also trigger `class:ambient`, `class:normal`, `class:important`, or `class:critical`. Overlapping ducks on the same bus use the lowest resulting gain. Only a bank with a `ducking` section changes the rules, and its section replaces all of them (`"ducking": []` removes them); a bank without one leaves them alone. A rule installed again for the same event and bus keeps the duck it has in progress, so the same section can come with every bank and the order banks load in does not matter.

`load_bank` reads native media next to the bank file when output is enabled. `load_bank_with` takes a byte callback for packaged assets, prefetched web assets, or media-backed tests. Media entries use relative asset URI syntax. Encode spaces as `%20`. The callback receives paths resolved against the bank document's parent, URL-encoded on the browser. Music-bus clips keep compressed bytes for streaming via `music()` by default. Set `"stream": false` on a music-bus cue that needs ordinary one-shot or loop handles.
