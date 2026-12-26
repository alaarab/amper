# Play a cutscene

1. Add `amper_video` to the game. Use a local, seekable VP9 WebM with a
   duration, constant frame rate and optional Opus audio. Keep a keyframe
   every second for fast seeks. Try `crates/amper_video/tests/colors.webm`.
   Native desktop builds require `ffprobe` and `ffmpeg` on PATH. Open trusted
   files during loading. Probing reads metadata synchronously. A worker then
   streams pixels from disk. A separate decoder feeds stereo audio to the music bus.
2. Enable output once with `audio.enable_output()?`. Add an image called
   `movie` and a text label bound to the text slot `captions` in your screen.
   Give the image the movie's aspect ratio. Put the label over a dark backing.
3. Keep the player and slot with your screen. The last argument enables audio.
   Use `false` for a silent screen in the world.

   ```rust,ignore
   use amper_video::{Preset, VideoPlayer};
   let slot = ui.model().declare("captions", amper_ui::Kind::Text);
   let mut movie = VideoPlayer::open("intro.webm", Preset::Medium, true)?;
   movie.set_subtitles(include_str!("intro.vtt"))?;
   movie.play()?;
   ```

4. Use UTF-8 WebVTT. Plain captions can overlap. A long track costs no more per frame than a short one. Styles and positioning are ignored.

   ```text
   WEBVTT

   door
   00:00.200 --> 00:01.500
   [Door opens]
   ```

5. Tick before composing UI. Pass elapsed real time as a Duration. Native audio
   drives playback when present. Without a sound output, or once the last sound
   device has gone for half a second, the film goes on silently by the elapsed
   time. Its sound joins in again when the output works. Use the game's accessibility setting to show
   captions. Forward changes to `movie.caption()` to your screen reader.
   Cue indices refer to `movie.cues()` in time order.

   ```rust,ignore
   movie.captions_enabled = show_captions;
   let events = movie.tick(delta, &mut audio)?;
   for event in events {
       match event {
           amper_video::Event::Finished => close_screen = true,
           amper_video::Event::Cue(index) => println!("cue {index}"),
           amper_video::Event::Looped => {}
       }
   }
   movie.present(&mut ui, "movie", Some(slot))?;
   ```

6. Call `pause()` and `play()?` to pause and resume. Seek in seconds with
   `seek(1.25)?` after `duration()` returns a value. Set `looping = true`
   to restart at the end. Native loops reopen decoders and can have a gap.
   Use `set_speed(0.5)?` for half speed. The range is 0.25 to 4.
   Native resampling changes pitch. Set `set_volume_db(-6.0)?` to lower the
   player level. Use -60 to mute. `stop()?` pauses and returns to the start.
   Pass the application pause state to `set_suspended(paused)?` before
   suspending updates and when resuming. This preserves a manual pause.
   During a seek, `buffering()` stays true until a new picture arrives.
   Seeking to the end holds the last picture. Start again to replay.
   After clearing UI images, call `invalidate_ui()` to restore paused frames. Drop the player and call
   `ui.unregister_image("movie")` when the screen closes.

## Put the movie on a mesh

1. Before building the renderer, push
   `VideoTexture::material("movie", [1920, 1080], Preset::Medium)?`
   into `module.textures`. Supply the actual source dimensions and the same
   preset as the player. The first owned texture is group 1 binding 6.
   Sample it with the mesh UVs in your material shader.
2. After building the renderer, get the view with
   `setup.material_texture(device, model_id, 0)`. Reacquire it after device loss
   and reset the last upload revision to zero.
3. After each tick, compare `movie.texture().revision()` with the last upload.
   Skip zero and unchanged values. Call `movie.texture().upload(queue, &view)?`
   before drawing. One RGBA8 level costs four bytes per pixel. The long edge
   is capped at 640, 1280 or 1920 for Mobile, Medium or High.

## Run in a browser

1. Select the same backend feature as the game, `webgpu` or `webgl2`.
   Pass a URL to open. Serve the movie with range requests and permit
   cross-origin reads if needed. Check browser VP9 and Opus support.
2. Start playback from a click. Pass the game mixer to every tick. Browser sound starts silent until the first tick and follows Music and Master gain, mute and suspension. The browser decodes the track directly, so engine effects do not process its samples.
   Both backends copy through a 2D canvas. Use Mobile on WebGL2 to reduce
   readback cost. Handle load errors and rejected playback on tick.
   Retry playback from a new click if the browser blocks autoplay.

## Resource limits

Use square-pixel SDR clips. Native playback normalizes frames to the reported
average rate. It accepts clips up to 24 hours at up to 240 fps. A player
holds a displayed frame, two queued frames, a worker buffer and at most
one spare. Budget up to 40 MiB for those pixels at 1920 by 1080. Allow
additional space for the UI atlas, material texture, audio and codec processes.
The output cap does not limit the decoder's own reference frames. Encode for
the target device. Native mobile platforms without process support need a
different decoder.

## Distribution

Review the [WebM software license](https://www.webmproject.org/license/software/)
and [Google patent grant](https://www.webmproject.org/license/additional/).
The grant covers specified claims and implementations and has termination
conditions. It does not clear every third-party claim. Check the
[FFmpeg build license](https://ffmpeg.org/legal.html) before shipping binaries.
This crate bundles no decoder executable.

## Measure presentation cost

Run `cargo run -p amper_video --example video_budget -- intro.webm` on the
target desktop. It reports the 95th percentile for a tick that updates the UI,
plus the bytes in a single texture. This excludes GPU draw time and measures
up to one minute of silent playback.
