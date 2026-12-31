# Audio

Choose a bus for each sound and set limits for overlapping cues. On the web, check the unlock rules before scheduling music.

{{#include ../../docs/specs/client.md:audio}}

`Audio::output_callbacks()` returns a wrapping count of mixer callbacks.
Compare two readings to check whether the output is pulling samples.
Silence and muting still advance the count. Without a mixer it returns `None`.

On a native device, `Audio::has_output()` stays false until the first callback.
Opening the output does not wait for the device, which can take seconds on
a phone. What the game plays meanwhile is kept: a one-shot sounds as soon as
the device opens, even if the game is still loading. Loops, music and one-shots
on a rig start with the next frame or the next call that plays something. If the
device does not open, those one-shots are dropped.
A device that is open gets at least 15 seconds to start. If it still has not
asked for samples after a quarter of a second, new one-shots are skipped until
it does, and loops and music wait. A one-shot already playing can
resume after a device switch if it missed less than a second of playback.
This includes silence during a long frame. A call during the switch
ends any one-shot waiting for the new device. If the app is suspended,
the search for a replacement waits until it resumes.

When the device is missing, `music_on` reports the next beat or bar as
if playback resumed now. Further silence pushes that deadline back.

If browser audio stops temporarily, `audio.music(None, 0.0)` still stops the
current track and cancels any queued track before playback resumes.

## Keep a large bank small in memory

A decoded clip takes many times the memory of its file. When one match needs
only a part of a bank, load it on demand.

```rust,ignore
audio.load_bank_on_demand(&voices, |file| Ok(files.read(file)?))?;
audio.set_prepared_budget(Some(64 * 1024 * 1024));

// The units of this match are known.
audio.prepare(units.iter().flat_map(|unit| unit.voices()));
// Hold the start until `audio.decoded()`.
```

`prepare` decodes on a thread, or between frames in a browser. A cue that is
played before it is ready decodes in that frame, so it is never late or silent.
`AudioStats::decoded_late` counts these. If it rises during a match, prepare
more cues or raise the budget.

Above the budget, the cues used longest ago drop their samples and decode again
when needed. Cues with a playing voice keep theirs. `Audio::prepared_bytes`
shows the current size. Reloading a bank replaces its cues together. A shared
encoded clip stays available while any cue in the old bank still uses it.

On a memory warning from Android or iOS, the shell drops decoded samples of
idle on-demand cues, keeping active voices and the configured budget. It also
frees the graphics buffers that the next frame can make again. It
then calls `Game::memory_warning` so you can release optional resources.
Set `cx.shell.save_settings = true` there to save before the callback returns.

On a phone or in a small browser tab, `audio.set_compact_samples(true)` before
loading any bank halves the memory of decoded clips: 16 bits a sample instead
of 32. Clips from 16-bit sources sound exactly the same. A stereo clip on the
music bus with `"stream": false` keeps its 32 bits, because the mixer plays
music from those.

Music on the music bus streams as before.
