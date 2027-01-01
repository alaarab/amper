# Changelog

All notable changes to Amper are recorded here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/). The engine does not
follow semantic versioning yet: one release may rename a method, add a field or
change a JSON key.

## [Unreleased]

## [0.3.40]

### Fixed

- A browser game that starts on WebGL2 because WebGPU did not answer stays on WebGL2 when the
  page recovers by itself. A reload by the player checks WebGPU again.
- If the renderer cannot start, `Game::shell_failed` is called once, also for a game that is
  already initialized.
- Closing the window while the renderer starts reaches the game: `CloseRequested`, `allow_close`
  and a requested save work as they do later. A veto keeps the window open, but the game cannot
  draw a question yet.
- With `pipelines_on_demand(false)` on WebGPU in a browser, a model whose material the browser
  rejects is drawn with the stock material. It stayed missing before. The loading screen waits
  for every main-view pipeline.
- A preview drawn on its own uses the stock material too when its own is rejected.
- A browser game that is suspended before its first frame hears `Game::suspended` and
  `Game::resumed` once, its sound stops, and a save it asked for is written.
- A window that is covered or uncovered while the app is suspended has the right state when the
  app returns.
- The first frame after a resume has zero delta, also when `Game::resumed` takes long.
- A new surface tries the presentation mode the player chose again. One fallback to FIFO stayed
  for the whole session before.
- An automatic quality change at the start does not overwrite a setting that another copy of the
  game saved at the same time. This needs a file system with locks. A save waits up to two
  seconds for another copy that is writing, and then fails.
- Touch controls that are installed again do not hold an action from a finger that was already
  down.
- A sound on a rig starts when its position is known, not at the wrong volume or side.
- An update that changes only the case of a file name removes the old copy, unless the player
  changed it.
- The renderer forgets a static world that is dropped. Its descriptors stayed before, and many
  worlds built and dropped used more and more memory.

## [0.3.39]

### Fixed

- The start of a game does not wait for the sound device, which can take seconds on a phone.
  The device opens beside the first picture. On iOS the audio session is set there too.
- What a game plays while its first device opens is kept. A one-shot sounds as soon as the device
  is open, and music and loops start then. If the device does not open, the one-shot is dropped.
- On iPhone and Mac the first scene behind a menu (`InitCx::menu_first`) is ready about as soon as
  without the menu. The threads that build it had a lower priority than the main thread, and on a
  busy machine took two to three times as long. On a Mac a start without the menu builds with
  that priority too.
- Behind a menu, a game that does not ask for a pipeline warm-up also leaves two cores to the
  menu and audio while its first pipelines build.

### Added

- `Audio::enable_output_after` makes a call on the thread that opens the device, before it looks
  for one.
- `amper_platform::ios::default_audio_session` sets the default session unless the game has
  chosen one with `set_audio_session`.
- The startup mark `amper:audio-plays`.
- `amper_render::urgency::player_waits` marks a thread as doing work the player waits for, and
  `is_waited_for` tells whether it is.

## [0.3.38]

### Fixed

- The intro's logo stays until the game's first frame is ready. It left after 2.4 seconds
  before, and a game that took longer to start showed an empty dark window until then, with
  only a small mark in the corner. The logo and its dark background now leave together, so no
  frame in between shows neither. The intro is still 2.6 seconds long when the game is ready
  within 2.15 seconds.

## [0.3.37]

### Changed

- `Ui::node` finds a node by name in an index of its screen. It compared the name with every
  node of the screen before, which cost most in games that ask for many nodes each frame. It
  finds the same node as before.

## [0.3.36]

### Fixed

- On iOS a game that calls `InitCx::menu_first` shows its menu while the graphics
  pipelines are built behind it, as on a computer. They were built on the main thread
  before the first picture, which took a minute and longer on a cold start.
- `ClientSession` and `MatchLink` keep their large buffers on the heap. In a game with
  128 entity slots, starting local practice used about 360 KB of stack in these two alone,
  and the main thread of an iPhone app has 1 MB.
- A server match keeps the views it makes snapshots from in three buffers on the heap, shared
  by its connections. They were on the stack, 384 KB in one function with 128 entity slots,
  and local practice runs the match on the main thread.

### Added

- The startup marks `amper:intro-surface` and `amper:audio`.

### Changed

- On iOS, after a menu-first start, a change of the graphics preset builds what is on
  screen first and the rest behind it, as on a computer.

## [0.3.35]

### Fixed

- On the Mobile preset with `RenderSetup::mobile_msaa`, the render scale of the settings
  counts up to 1. It was held to 0.7, which is meant for one sample. The default stays 0.7.
  A phone too slow for the larger scene goes back to 0.7 before its frame rate drops.

## [0.3.34]

### Added

- `RenderSetup::mobile_msaa` draws the scene with four samples per pixel on the
  Mobile preset, where the device can resolve them. Off by default.
- `RenderStatus::set_supersampling` draws a High scene up to 1.5 times as large
  as the window. A game may change it on any frame. A scale the player chose wins.
- `SceneGpu` gained the public field `samples`, the sample count of the scene
  targets. A game pass that draws into the scene takes it in place of
  `Preset::samples`, and code that builds a `SceneGpu` itself has to set it.

### Security

- `zbus` 5.19.2 and `zvariant` 5.15.2 fix RUSTSEC-2026-0740 and RUSTSEC-2026-0741.
  Another program on the Linux message bus could use up memory or end the connection.

## [0.3.33]

### Added

- `Ui::register_image_on_demand` names an interface picture without loading it.
  It loads when it is drawn, strip by strip behind a small preview, and may leave
  memory again when it is not drawn. `Ui::prefetch_image` loads it ahead.

### Changed

- A full interface image sheet no longer fails with "UI image atlas is full".
  Images that are not drawn make room and return when they are drawn again, so
  the `source` of `Ui::register_image_from` can be called at any time.
- The engine compresses its copy of the pixels given to `Ui::register_image`
  while nothing else is loading.

## [0.3.32]

### Fixed

- On iPhone, returning to a password field and typing a character keeps
  the text already entered.
- When a game shader fails to compile, the renderer logs an error once per
  material label and uses the stock material.

### Added

- `RenderSetup::set_stylised` draws a model in flat light with one step into a
  painted shadow, a face shadow from a map that follows the sun, a rim measured in
  pixels, one highlight band on hair and ink where forms overlap. See the new chapter in the book.
- `RenderSetup::smooth_cutouts` gives stock cut-out materials such as hair cards,
  leaves and fences an edge one pixel wide on High. Off by default.
- `Lobes::weave`, `weave_threads`, `twill` and `sheen` draw woven cloth without a
  texture. The threads fade before they shimmer.
- `PostProcess::smooth_ao` removes the woven pattern from ambient occlusion,
  `PostProcess::smooth_edges` smooths jagged edges, drawn outlines and glowing
  shapes without history, and `PostProcess::dither` hides rings in dark
  gradients on High. All start off.
- `ShadowSettings::round_edges` hides the squares of the shadow map along
  shadow edges on every preset. Off by default.
- The `look_points` example renders one scene per part of the picture and
  reports GPU times.

### Upgrading

- For complete struct literals, add `..Default::default()` to `PostProcess`
  and `Lobes`, and `round_edges: false` to `ShadowSettings`. Existing
  material files keep their settings.

## [0.3.31]

### Fixed

- Large roofs cast continuous sun shadows. Captions wrap to their box and
  lists coast according to pointer speed across different refresh rates.
- A new controller can use its first press. A pause or an interruption
  during an audio device change no longer brings back an expired sound.
- Joining respects unlimited waits and a close received with the welcome.
  The simulation keeps delayed controls in order through disconnects.
  Vacant seats release their snapshot payloads and queued events.
- A damaged menu title falls back to the save. Failed renderer startup
  preserves the suspend hook. An update that fails to restart no longer
  blocks an unrelated installation.

### Added

- The Linux `load_peak` example measures memory during model uploads.

## [0.3.30] - 2026-12-27

Amper tries every server address, restores input and sound after interruptions, and recovers from a start
that failed before the first picture. Players and spectators receive the final match state even when a
datagram goes missing.

### Upgrading from 0.3.29

- Keep the engine dependencies and the `wgpu-hal` patch on the same tag. See the 0.3 release notes in the book.
- Check `DisplayStatus::error` from the first frame. It can now report a fallback to a working quality.
  A confirmed quality is saved only after it draws a picture. On Windows, use `cx.shell.quit` to quit
  during loading. An abrupt process exit can count as a failed start.
- After a frame that lays out the UI without drawing it, `ui.immediate().quads` is empty.
- Handle `Storage` from `AccountService::guest` when a new guest cannot be saved. Retrying reuses that guest.

### Added

- `settings::cache_dir()` locates files that can be regenerated. On iOS and Android they stay out of backups.
- `RenderStatus::upload_error` reports why a model failed to upload. Custom shells can use
  `Renderer::take_failed_uploads` to offer a fallback.
- `Ui::discard_immediate` clears queued quads, rich text and world UI when a frame draws no UI.
- `amper_update::SideFile` signs a small companion file with the release key. Fetch it with
  `HttpSource::side_file` or your own transport. The client checks the signature and rejects older copies.

### Fixed

- Guest sign-in and account creation preserve the current guest after a connection failure. Concurrent
  copies running this version share the guest and respect each other's sessions. A damaged session file
  is set aside. Password sign-in and resume can still work in memory when the disk is unavailable.
- Clients learn that a match ended after packet loss, late acknowledgements or a reconnect. Prediction
  returns to the final server state. Spectators receive the last view and all reliable events. The server
  repeats the end notice eight times per client and sends one final keyframe per spectator.
- Final snapshots include late arrivals in a full table. Repeatedly deferred entities stay visible, and
  time under bot control counts toward the limit on replaying a seat's last input.
- WebTransport joins can recover from a lost early packet on a slow connection. The default server
  handshake limit rises from two seconds to four. Native clients allow up to five seconds total if the
  server responds, retain the 2.5-second limit for silent servers and report a server timeout promptly.
- Connections and downloads try other server addresses when a connection stalls before the session opens.
  A rejected certificate ends the attempt. Blocking fetch functions can run inside a Tokio runtime, and a
  short file remains readable after its session closes, including when an older server sends the whole
  file to resume a partial download.
- Phone games save and suspend even while the renderer starts. Returning restores focus and audio without
  leaving keys or touches held. On iOS, a reconnected scene shows its window again, and sound retries after
  a call. Android keeps the pipeline cache out of the backup.
- A failed graphics start falls back to the last quality that drew a picture, or Low on the first recovery.
  Hidden windows pause the confirmation timer. Changes to lighting, scale or VSync preserve a pending choice.
- A missing monitor no longer prevents opening a window. A visible native window that stops receiving
  pictures while the GPU is idle tries to restore its surface after two seconds.
- Browser downloads retry after a minute without progress across active downloads. Repeated attempts with
  little new data eventually stop. Releasing a file cancels its download or frees its deferred data.
  Pack and model URLs can include a query. Slow terrain and tuning downloads can continue while progress lasts.
- Deferred models get an upload turn, and a model whose pixels cannot be restored leaves the queue after
  three failures. Outlines and lighting ignore triangles with missing vertices. Built-in shapes support more
  than 65,536 vertices. Draws trim excess instances to fit device limits. A single oversized `MultiMesh`
  can still exceed those limits.
- Reloading a screen cancels held presses. Scrolling and changing focus no longer activate the wrong
  control. Blocking transitions stop accessibility clicks on game controls. Long lists find their scroll
  containers faster, and momentum survives a delayed lift. On iOS, AutoFill follows changes to sign-in forms.
- Controller changes and context switches no longer repeat held presses. A held drag pad keeps its position
  across scale changes. Floating and dismissed keyboards report the area they cover more accurately.
- Background audio pauses even when the device keeps playing. Stopping music immediately ends both sides
  of a crossfade. Preparing a large bank spends less time looking up cues each frame.
- A second Windows process leaves a pending update alone. Updates reject an unexpected executable rename,
  preserve user files when a directory becomes a file and keep new programs executable on Linux and macOS.
  Recovery checks the contents before removing a dropped file or undoing a new one. It retries when it
  cannot move a replaced directory to a free backup name.
- Crash report review copes with concurrent decisions, undeletable traces and equivalent paths. An invalid
  dead zone resets only the dead zones.

### Testing limits

Real iPhone, iPad and Android devices, a physical Steam controller and an IPv6-only network remain unverified.

## [0.3.29] - 2026-12-26

One fix for the start of a game.

### Fixed

- A game with the opening picture no longer rarely stays on that picture for ever, until its window is minimized and
  restored. It happened when the game took over just as the picture's thread had acquired its next image, or when the
  picture or its sound failed at that point. The image was lost, and on Vulkan no other one came.

## [0.3.28] - 2026-12-26

Games stall far less while they load. In our test, loading a 101 MB pack, the longest frame fell from 118 to 21 ms. That
was on a computer with a software renderer, so other devices will show other numbers.

What this version saves on phones (memory, drawing time, heat and battery) is calculated from the code, not measured on
a phone. Tests check the counts of render passes, draws, uploads and bytes.

### Upgrading from 0.3.27

- Bake occluders again. A bake with model geometry made before this version is reported as a stale occlusion bake,
  because a mirrored wall in it could hide objects through its back. Bakes of box and quad proxies alone still load.
- Look at mirrored objects in your game, and at one-sided models that were mirrored to turn them inside out on purpose.
  Many mirrored copies between ordinary ones of the same model cost more draws; put them in a group of their own.
- A program that calls `Renderer::encode` or `encode_with_targets` itself has to submit every encoder that comes back
  without an error, because later frames keep the lamp shadows in it. The client shell already does.
- No public call was removed or renamed. `FrameStats` has two new fields.
- An on-screen stick or button takes no finger while its action's context is off. A thumb that already lies on it when
  the context comes on has to lift and press again.
- A part of a model that needs more joints than its pose has is left out. Search the log for "palette has" once.
- In a browser, a view texture is destroyed once a frame has replaced it. A `PassContributor` must use
  `SceneGpu::scene_depth` only in the frame that hands it over, and compare it before it reuses a bind group.
- A web page that listens to `amper-restart` now also gets it before a reload on the same backend. Read
  `detail.backend`, which can be `webgpu` or `webgl2`. A hidden page stays until the player comes back.
- The renderer is rebuilt once a quality setting has not changed for a quarter of a second, not at every step of a
  slider. Send `confirm_display` when the player releases a slider, because each one writes the settings file.
- On the Mobile preset, an orthographic camera now shows the whole scene. The preset's draw distance of 60 m counted
  from the camera, however far away it stood, and cut off the far part of the picture. It now limits perspective cameras
  only. Set `RenderSetup::draw_distance` if you want a limit for an orthographic camera.
- A perspective camera set with `Camera::set_view_projection` alone now has the draw distance too. It drew everything.
  Set `RenderSetup::draw_distance` if 60 m is too near for your game on Mobile.
- Some text looks different, because fonts now play the file and weight a style names. Look at styles with a `weight`
  or `[b]`, at names given with `Ui::load_font_as`, and at text with fallback fonts. See Fixed.
- A model larger than the upload budget and than 4 MiB appears a few frames later than before, also in a headless run
  that waits for `cx.render.prepare_models`. On a loading screen, wait for that or for `cx.render.uploaded`.
- Outside browsers, a device without the texture format of a pack gets the converted RGBA8 textures from
  `Assets::model`, not those of the pack. Set `AppConfig::keep_model_pixels` if the game reads the original ones.
- `Headless` runs, films and screenshots end with an error when the graphics device is lost or its memory runs out. They
  used to go on and return a black picture.
- Keep calling `update` on a terrain stream after an error, and keep drawing. A failed page is tried again after one
  second, then after twice as long each time, up to 30 seconds. The call in which a try fails returns the error, the
  first one if several fail, and the other pages go on loading.
- A pack whose compressed data does not match its checksum no longer loads. If one of yours reports that, pack it again.
- On Android, load packs with `app::android_asset` instead of `read_asset`, which keeps all bytes of the file in memory.
- An Android game with a manifest of its own needs two settings on its activity: the `android:configChanges` list from
  the Android page of the book and `android:enableOnBackInvokedCallback="false"`. The exporter writes both.

### Added

- `Game::debug_rules` shows a game's own rules in the debugger's script panel. `Rules::inspect` in `amper_koob` returns
  them for Koob, with the running World and the mistakes in the files, and `amper_edit::rules` has the format.
- `app::android_asset` gives an Android game a packaged file as an ordinary path. The file is copied to private storage
  once for each installed version, by `amper_platform::android::unpack_asset`, so a pack no longer stays in memory for
  as long as the game runs. If the storage is full, the bytes stay in memory as before.
- `PassContributor::reads_scene_depth` tells whether a contributor reads the scene depth. It is true by default, so a
  contributor of your own works as before. Return false to save the copy of the depth. `before_transparents` can then
  run before the opaque parts are drawn.
- `FrameStats::attachment_loads` and `attachment_stores` count the attachments that the render passes of a frame read
  from memory and write to it.
- The environment variable `AMPER_TRACE` switches frame tracing on, like `--trace`. Android starts a game without
  arguments, so tracing was not possible there without the `dev` feature.
- `Audio::has_output` tells whether sound is switched on and has a device to play on. Browsers do not have it, because a
  page cannot tell whether there is a device.
- For a program that uses the renderer or the interface without the client shell, which does all of this itself:
  `Renderer::set_point_lights` changes the point light budget without a new renderer. `Renderer::collect_replaced`,
  `destroy_replaced`, `rest_target` and `retire` free replaced view textures at once. `Renderer::take_texture_uploads`
  names the textures that are uploaded while the rest of their model is not, and `Assets::release_texture` frees the
  pixels of such a texture. `Ui::frame_submitted` frees replaced
  atlases in a browser. `GpuCx::is_same_device` compares devices.
- `Assets::set_texture_support` tells the loader outside browsers which texture formats and sizes a device takes.
  `render::texture_support` fills in the `TextureSupport` for it.
- `FontAtlas::extend` adds the letters of another atlas of the same font, and `font::weight_range` reads the weights of
  a variable font.
- `amper_platform::ios::show_stopped` shows the alert of a game that stopped on an error.

### What players get

- A browser game whose graphics the browser stopped, often in a phone's sleeping tab, reloads when the player comes
  back. On WebGPU it stays there and no longer falls back to WebGL2 with fewer effects. On WebGL2 it used to stop and
  blame the hardware acceleration. If the graphics stop again within a minute while the player looks, or for the
  fourth time in five minutes, WebGPU falls back and WebGL2 shows a message. The rest of the page's address stays as it
  was, also when a game falls back.
- On iPhone and iPad, a game that stops on an error such as a lost graphics device now says so in an alert. Before, it
  tried again without end behind a frozen picture, used the whole processor and called `Game::shell_failed` each time.
- When graphics memory runs out, drawing stops with a message that explains why, also if the game cannot start for it.
  Outside browsers this includes a driver that gives the device up, and memory for instance groups, morph poses and
  canvas quads, which used to panic. In browsers only the instance groups a game registered no longer panic. Browsers
  with WebGPU also offer a reload. They used to note it in the log and go on with parts of the picture missing. WebGL2
  does not report it.
- Changing the quality, vsync, the frame cap or another setting no longer moves, resizes or restores a window the player
  dragged or maximized. Only a new window mode, resolution or monitor does. After Escape leaves browser fullscreen, a
  changed setting no longer brings it back on the next click.
- New text no longer stays without letters while older text on screen keeps every letter page in use. It was most likely
  with Chinese, Japanese or Korean names, several sizes, and in browsers, where the pages are smaller. Full pages are
  now emptied in turn, not always the one with the letters of the interface, and letters prepared for a new size no
  longer push out letters on the screen.
- Native films with sound play silently to their end on a computer without a sound output instead of failing. When the
  last sound device goes away during a film, the picture goes on after half a second, and the sound joins in again at
  the film's position once the output works.
- The mouse wheel over a list with nothing to scroll moves the page around it. It did nothing there.
- A finger scrolls a list also from a disabled row, and so does a mouse in a list with `momentum`. The error sound of
  such a row waits until a finger taps it. A disabled list lets the page around it scroll.
- A finger that stops a coasting list no longer presses the row it lands on.
- A menu over an on-screen stick or button gets the taps at that place while the control's context is off. The hidden
  control took them. A finger a control already holds stays with it.
- A finger that lifts no longer takes the focus back from a control that a key or controller chose during the press.
- A text field stays open when a second finger goes down beside it in the frame in which the first one lifts.
- On Android a game no longer stops responding when a controller or keyboard connects, dark mode switches on, the window
  is split or folded, or the text size, display size, language or wallpaper colors change. Android restarted the
  activity for these, which the game could not survive.
- On Android the picture follows a window that was resized while the game was paused, as when the screen is split.
- Android's Back button and gesture press `Escape` in the action map. They did nothing. Bind `Escape` to the action that
  opens and closes your menu.
- The first click after coming back to the window or closing the platform's overlay has the place of the mouse, also if
  the mouse did not move.
- iPhone and iPad: a field for a new password had no keyboard after the player left the game and came back, and a tap on
  the field didn't bring it. The engine now closes that keyboard when the game goes to the background, and the first tap
  on the field opens it again. The text stays, and other fields keep their keyboard, as before.
- iPhone and iPad: if the system refuses the keyboard for a form, the field asks again for one second. If that doesn't
  help, the editing ends, so that the next tap starts it again.
- The mouse pointer stays visible over a game window in the background after playing with a controller.
- In a browser on a Mac, a key let go while Command is down no longer stays held. The browser does not report such a
  release, so letting go of the last Command key now releases the other keys, except modifiers.
- A saved key that an update gives to another action no longer leaves the player's action without any key. If none of
  its saved keyboard and mouse controls is left, the action gets back its defaults that are free, and the same holds for
  controller buttons. What the player emptied stays empty.
- On Windows, films no longer open console windows when they start, seek or loop.
- A page of streamed terrain no longer vanishes for some frames when it changes its detail while other models load.
  `Assets::publish_terrain` replaces the geometry that is drawn instead of unloading it first.

### Speed and memory

- The shadow of a lamp is drawn again only where something changed. All faces of all lamps were drawn in every frame.
  Skinned characters, instance groups, cutout materials and custom shadow shaders still count as changed.
- Render targets and the main view share the texture of the same sky panorama. Each converted and kept its own copy, up
  to 64 MiB on High.
- A fading gradient or physical sky costs less per frame. The background still changes at once, but reflections, ambient
  light and the sky's part of the fog colour follow together every six frames. Large jumps still show at once.
- Outlines, silhouettes, ambient occlusion, fog and transparent parts are drawn in one render pass instead of up to
  four, and a frame that has none of them has no pass for them. With MSAA the last pass that draws the scene also
  resolves it. A phone then no longer writes the picture to memory and reads it back for each step. A `PassContributor`
  with an `opaque_snapshot` keeps a pass of its own for the transparent parts, and so do the effects that bloom leaves
  out (`overlay_queue`). With `RenderSetup::profile_passes` or the live profiler every step keeps its own pass and time.
  The picture is the same.
- The scene depth is copied only in frames in which something reads it: fog, ambient occlusion, reflections, camera
  effects, the capture mask, effects on the ground, soft or GPU particles, world UI that the scene can hide, a
  contributor that does not say otherwise, or a transparent material that names the depth or has a bind group of its
  own. In other frames the opaque pass also draws the outlines and transparent parts, unless the frame has diffuse
  scattering or an `opaque_snapshot`. A phone then draws the scene in one pass. The picture is the same.
- Stock, glowing, graph and terrain materials without an alpha cutoff are drawn with a fragment shader that cannot
  discard, so a phone's GPU can skip the shader of surfaces that others hide. The picture is the same. Material modules
  of a game keep the entry points they name. If no material of the model is cut out, name `amper_opaque_forward` instead
  of `forward` in the opaque pass to get the same. Each stock or graph family builds two more pipelines at the start, or
  four with `SsaoNormals::Prepass`.
- The sky is drawn after the opaque parts of the scene and fills only what they left free. The picture is the same. A
  frame draws the sky first, as before, if the material of an opaque part blends, masks colours, does not write the
  depth or compares it in an unusual way, has a depth bias, writes `frag_depth`, has a vertex entry point of its own or
  comes from a shader graph that moves vertices. So does a frame in which the bounds of something opaque reach the
  camera's far plane, even if its surface does not. The bounds are a sphere around each part, or the box of a group of
  scattered ones: a flat ground 400 m wide reaches 283 m in every direction. Divide a large ground or set the far plane
  farther behind the scene to have the sky drawn last.
- A model larger than the upload budget and than 4 MiB uploads over several frames and frees most textures once they are
  uploaded. It used to go in one frame, which paused the game and held the model in memory about three times
  (calculated). A model for a static world, a render target or a capture still uploads in one go, and so does one named
  in `prewarm_models` and a new version of a model that is on screen or was not complete yet. After the upload, the
  copies of the detail level indices are freed too.
- Outside browsers, a device without the texture format of a pack no longer unpacks and keeps the full resolution, which
  it never shows. The conversion to RGBA8 moved from the frame that uploads the model to the loading thread.
- A new quality frees the buffers of the old view before it builds the new renderer, so a device does not need graphics
  memory for both. Effect textures are not uploaded again.
- Browsers free replaced view textures, pose textures and the interface's image and letter pages once the frame is
  submitted. They stayed until the page collected its garbage, so changing the quality a few times could use up a
  phone's memory.
- Each material of an effect mesh keeps only the textures it names. Every one held all textures of the model.
- A character's joint transforms are worked out about once per frame instead of up to five times. Lean, pose hooks, foot
  placement, springs and look-at only bring up to date what they move. The poses are the same to the last bit.
  With all of them on, animation takes 17 to 20 % less processor time (200 figures of 60 bones, measured on x86 and ARM
  servers). A plain clip or a foot lock alone costs the same within 4 %.
- A layer no longer samples or mixes the bones that its mask leaves out, also in mirrored clips.
- Browsers can draw between steps while unpacking a large texture level from a model pack.
- A new point light budget needs no new renderer and changes with the next frame.
- A static world that is on screen while its models still load shows new ones every 100 ms, and at once when the last
  one is there. It was sorted and uploaded as a whole for each model that arrived. Captures and headless runs without
  an upload budget still show each model in the next frame.
- A static world that a game replaces again and again while its window is hidden is copied once when the window comes
  back, not once for each change. A dropped one gives its memory back with the next picture of each view that drew it,
  not only once that view draws another world.
- Damage numbers in a theme's `number_style` share the digits of a few sizes, whatever `Number::scale` a game gives
  them. Each pixel size drew its own digits, which pushed other text out of memory again and again in a fight.
- Loading a font file again under the name that plays it already no longer lays out all text again.
- Particles that follow each other with the same draw settings and depth are sorted as one, not one by one. The picture
  is the same.
- Nameplates over empty parts of the screen are no longer compared with every quad of the HUD.
- Buffers and shaders are used again: the buffer of an instance group that is moved or recoloured and keeps its number
  of instances, up to four upload buffers of the 2D canvas, and one field shader for all chunks and detail levels of a
  terrain.

### Fixed

- A large wall or floor that reaches behind a lamp casts that lamp's shadow to all sides. Light went through it outside
  the direction that faced it straight on.
- A mirrored object, one with a negative scale, shows and lights its outside. It was drawn inside out, or lit from
  behind when its material has two sides. The same holds for characters whose joints mirror a part.
- A skinned part that needs more joints than its palette has is skipped, with one line in the log. It read the joints of
  another character.
- Water and wind of a `SceneBatch` no longer jump every 4.5 hours.
- Something that stands wholly between the sun and the start of its shadow map casts a shadow.
- Automatic exposure measures only the part of the window inside `Scene::viewport_clip`. In the scene editor the area
  behind the panels made the view too bright.
- A list that was still coasting when its screen closed stands still when the screen opens again. A focused row that
  was scrolled into view no longer glides out of it.
- Starting with a missing monitor, a smaller window or unavailable fullscreen keeps the display the player chose, and
  the game returns to it once it is possible again. Applying another choice in Video replaces it, also when that is
  what the game already uses.
- A window made smaller to fit a monitor opens at its chosen size again unless the player resized it.
- A maximized window moving to a monitor with another scale now takes its new size without reporting a refusal.
- Text that is not valid UTF-8 in the settings file now counts as damage, and the save before it is used. The damaged
  file is kept as `settings.json.bad`, and the player can save again afterwards.
- Screen edits reload at the usual speed while play is paused or slowed.
- A cue can use an effect or a newly added impact preset saved in the same frame.
- On Windows, macOS and Linux sound returns after the last sound device was unplugged or switched off, for example a
  monitor that slept, and after a device that another program held becomes free. The game stayed silent until it was
  started again. Loops and music go on from their place. A one-shot that was playing goes on too if a device plays
  again within a second, and one-shots asked for during the silence are skipped. The sound rises within 20 ms instead
  of starting with a click.
- Sound also returns when it stopped without a word from the system, for example after the Windows audio service was
  restarted or a computer with Linux woke from sleep. A device that keeps failing is tried less often after a minute.
- On iPhone, iPad and Android the sound no longer stays away until the game is started again when the output cannot be
  opened at once, for example right after a headset was unplugged, during a call that changes the sample rate, or after
  the system restarted its audio service. The game looks for it twice a second while it is shown, and at once when the
  player comes back to it.
- A call pauses the music and ends the one-shots that play, so they no longer sound together when the call is over.
- The tests of these sound fixes run on Windows, Linux and macOS with a simulated device. Real headsets, calls and
  sleeping computers are not tested yet.
- A game started on a computer without a sound device plays sound once there is one. `Audio::enable_output` succeeds
  there, `Audio::has_output` is false until a device plays, and one-shots return no voice until then.
- A sound stopped with a fade no longer comes back for the rest of its fade when the sound device or the browser's
  audio returns after an interruption.
- Music queued with `Audio::music_on` still changes on the beat after the output stood still for a while, and both
  tracks of a crossfade keep their levels.
- One-shots played on a rig while the window is minimized no longer fill the voices and sound all at once when it is
  shown again.
- A sound clip with samples that are not numbers no longer silences its bus until the game is started again. Those
  samples are silent.
- At text quality Medium and High, a style with a `weight` and `[b]` in rich text draw a variable font at that weight.
  The letters had the spacing of the bold and the shape of the regular weight.
- A name given with `Ui::load_font_as` plays the file it was loaded from, also when two files share their family, weight
  and style. The width of a face counts too, and loading a name again repoints it in that case as well. For a `weight`
  or `[b]` that its file lacks, it takes a loaded cut of the same family, also from a variable font that reaches that
  weight, and otherwise draws its own file. Bold italic text does the same with an italic font. On Linux, iOS and
  Windows such text could come out in a font of another family.
- Text with fallback fonts whose `font` is a family name, or empty for the default face, takes every letter from that
  font first. Digits and spaces came from the first fallback that had them.
- When two names play the same font file, `Ui::install_font_atlas` for the second one adds its glyphs. It dropped those
  of the first, which were then drawn during play.
- Selecting presets in quick succession applies the quality of the last one, and the render scale stays as it is until
  the new quality takes effect.
- A quality that the player kept is saved once a picture was drawn with it. One that the device cannot draw stays out of
  the settings file, so the next start uses the quality before it.
- A field declared with `Ui::declare_item_field` wins in its list over a model slot of the same name, also in a list
  inside another list's rows. Every row showed the slot, also in the friends list of the online screens. A name with a
  dot still means the slot.
- `Ui::focus` takes a control of a screen that was just pushed over another one, and the first layout scrolls it into
  view. It was ignored before the first layout.
- A `nav` direction that names a hidden or disabled control goes to the nearest control that way. It did nothing.
- A custom `Widget` gets `UiInput::PointerLeft` when a press on it ends in any other way than a release over it. Before,
  it heard nothing and could stay held.
- Saving a screen's file during development keeps the chosen tab. The first tab showed after each save.
- A ragdoll no longer jerks when it starts. Its joints allow the pose it is given, and bones that overlap in that pose
  do not collide.
- The knees of a ragdoll bend one way. A leg is found by the name of its foot, like `foot_l` or `LeftFoot`. With more
  than two legs or extra joints such as hocks, the knee needs a name of its own, like `front_knee_l`. The toes show the
  direction, or without toes a clear bend at the start of the fall. Other knees stay as loose as before.
- A camera set with `Camera::set_view_projection` alone has the right sun shadows, highlights and depth of field, also
  in custom materials and a `PassContributor`. The shadows were missing or cut off, depending on where the camera
  looked, and faded with the distance from the origin of the world. An orthographic matrix does not tell where the eye
  is, so use `Camera::set_matrices` to place it exactly.
- Billboards and particles face the camera also when it is set with one matrix whose projection is off centre.
- A perspective camera without a far plane has sun shadows, and `Camera::screen_to_ground` finds the ground with it.
- Effect recipes skip a mesh box whose material they do not have, as before, and now the log names it once. The log also
  names a material in the recipe that the mesh's own model does not have.
- Developer freelook releases and shows the pointer when the window loses focus or the platform's overlay opens.
- More than 24 boxes in `Scene::gi_solids`, a box without thickness or an invalid GI volume no longer ends the game. The
  first 24 valid boxes are used and the last valid volume stays. The log names each case once.
- An invalid second GI volume no longer makes distant probes override nearby lighting, and thin GI boxes still block
  light in a second room when the first volume cannot run.
- Terrain saves flush edited pages and the recovery journal to disk before they rename them, and on Linux and macOS the
  folder too, so that the renames last through a power cut. If the journal cannot be read, the error names it.
- Packs compare the checksums they always carried. A damaged file ends with an error that names it, instead of wrong
  pixels or shapes. A pack whose bounds are inside out is an error too. Compressed data without a checksum loads as
  before.
- A damaged font whose glyph box is empty or inside out, or which states no units per em, no longer reads outside
  memory. That glyph is drawn without its distance field.
- A GLB that claims to be shorter than its own header gives an error instead of a panic in development builds.
- A model asked for with `upload_model` or `prepare_models` no longer waits without end when the scene uploads another
  one in every frame.
- In browsers too, textures that have to be decoded before their upload count with their decoded size in the upload
  budget, so fewer of them load in one frame.
- Replacing a streamed model with generated geometry no longer stalls other models when texture decoding is paused.
- Seeking a native film to a point where only its sound goes on shows the last picture instead of failing.
- Videos made with `VideoPipe` or `amper capture clip` keep the captured colours: they are converted with the BT.709
  matrix and carry matching colour tags, so strong reds and greens no longer shift in players.
- `VideoPipe::finish` gives a slow encoder up to 70 seconds for the frames it still holds instead of always stopping it
  after ten, and its error says when the video is incomplete.
- The picture server of `capture::headless` starts a new client after a request that failed. It went on with the failed
  one, so after a lost graphics device every later request of that size failed too.
- Outside browsers, the log says why streamed music stopped when its file is damaged.

## [0.3.27] - 2026-12-26

Many fixes for drawing, the interface, effects, animation and loading, and less work for phones in menus.

### Upgrading from 0.3.26

- Change the tag of the engine and of `wgpu-hal`. No call that a game uses was removed or renamed.
- In phone apps a text field or button takes the focus when the finger lifts, not when it goes down. A test that looks
  between the two has to expect the old focus there.
- `Cargo.lock` gains one outside package, `texture2ddecoder` 0.1.2. Add it to your list of licenses.
- On phones and tablets, a menu in which nothing moves is drawn at 30 frames per second. It needs
  `Input::set_in_match(false)` outside a match, and `Scene::clear_world` once a menu no longer shows the static world.
  Return false from `Game::slow_still_menus` to keep the full rate.
- `TextureFormat` has four new variants, `Astc4x4`, `Astc4x4Srgb`, `Astc5x5` and `Astc5x5Srgb`. A `match` over it
  without a wildcard needs them.
- Packs with ASTC textures need this version or a later one to load. All other packs stay as they are.
- Recipe files with an unknown telegraph shape no longer load, and the error names the shape. Check the recipes of your
  effects.

### Added

- `Game::slow_still_menus`, `Input::in_match`, `Ui::is_still`, `Scene::is_empty`, `Scene::background`, `Vfx::is_idle`
  and `Assets::is_loading`.
- ASTC textures for phones. `amper pack --color-encoding astc` stores color and data in 5×5 blocks and normal maps in
  4×4 blocks, and `astc4x4` uses 4×4 blocks for all. Phones without BC, such as every iPhone before the A17 Pro, then
  show the full resolution instead of half. The tool runs Arm's `astcenc`, which you install; without it, it warns and
  packs BC7. A device without ASTC decodes to RGBA8 at half resolution. `pack.color_encoding` in `art.json` takes the
  same names.
- `TextureFormat::is_astc` and `TextureFormat::block_edge`.
- `PresentCx::render_target_waits` tells whether a render target's last submission is still to be drawn.

### Changed

- The final picture and the overlays, UI included, are drawn in one render pass. On a phone this saves writing the whole
  window to memory and reading it back in every frame. The picture is the same. With `RenderSetup::profile_passes` or
  the live profiler they keep a pass each, so that both still have a time.
- A phone draws a still menu at 30 frames per second instead of 60, to save battery and heat. The first touch, key or
  change on the screen brings the full rate back at once. It never happens in a match, while a scene, target or effect
  is drawn, while a text field is edited, while a controller is in use or while something loads.

### Fixed

- `amper_xr` compiles for macOS and iOS. `amper_xr::native` is left out there, because it needs Vulkan.
- Scrollbars no longer show through a panel that covers their list.
- The interface gives picture memory back once enough pictures are unregistered, also in frames that draw no interface.
- Resizing the window, or turning depth of field, motion blur or temporal anti-aliasing off and on again, no longer
  compiles their graphics pipelines again. The same holds for diffuse scattering after a resize.
- Motion blur and temporal anti-aliasing keep the buffers for moving objects from frame to frame. They made new ones
  every frame.
- On WebGL2, bloom, auto exposure, ambient occlusion and fog now appear when a scene switches them on during play.
  The renderer started their compilation again in every frame, so they could stay off for good and slow the game down.
- A `SceneBatch` of water keeps its graphics pipeline when the window size changes, and the pipeline statistics count
  it.
- Registered instance groups now share the main view’s model upload budget.
- The renderer reuses one list of visible ranges across instance groups and frames.
- Instance groups keep finer detail when horizontal or depth changes would move points too far on screen.
- A model upload now returns an error if a mesh buffer exceeds the device limit.
- Textures now repeat correctly when the second set of texture coordinates spans multiple tiles.
- Material variants now preserve the separate clearcoat normal when they inherit a packed normal map.
- The buffers for diffuse scattering are freed after 60 frames in which nothing scatters light.
- When one GPU particle emitter ends, the others keep their buffers.
- Effects no longer hold the scene depth of an old window size when none is on screen.
- An effect texture larger than the graphics device allows no longer ends the program. Its effects are left out, and the
  log names it once.
- Render targets and the main view share the texture of the same baked light. Each had its own copy.
- A memory warning from iOS or Android now also frees the graphics buffers that the next frame can make again. Before,
  it freed only sounds.
- Debug views no longer return the previous frame’s capture mask.
- Capture masks now clip model classes and effects to the scene viewport.
- A camera cut during a debug view clears the history of motion blur, temporal anti-aliasing and volumetric fog for the
  next normal frame.
- A render target uses the lighting of its own scene before that of the main scene.
- Replacing a material or model now frees textures uploaded in advance once their sources have no owners left.
- Scenes inherit changes to renderer lighting until the override is cleared.
- Unchanged repeated lists now match rows in linear time and keep their identities when reordered. Rows that share a key keep theirs too.
- Very small row heights no longer overflow the visible row count on 32-bit devices.
- Virtual lists can scroll past the first 2,048 items while keeping at most 2,048 rows at a time.
- Moving up in a virtual list reveals the preceding row, and Tab follows the displayed order after a reorder.
- Controls in removed rows can no longer change shared values before the next layout.
- Percentage-height virtual lists fill their viewport on the first frame and as soon as their parent grows.
- One moving object with detail levels no longer sorts the detail history of every object each frame, and a frame in
  which nothing moved no longer copies that history. Scenes without detail levels keep none.
- A static world seen only in part no longer copies and uploads its visible objects again for each view. Neighbouring
  objects of one model now lie together, and a view draws a few runs of them from the first upload. Where two copies of
  one model partly overlap at exactly the same depth, another one can show now. Copies in the same place, transparent
  materials and materials with stencil keep their order.
- Switching size classes keeps the current edit and password masking across copies of the same bound field.
- A modal above a large screen stays visible with its tooltip and responds to clicks and Back.
- Changing letter spacing reuses font metrics and keeps the font size of the current size class.
- Reloading a closing screen keeps its exit animation running and removes it on time.
- Popping a screen with an exit animation now plays its close sound once when the exit starts.
- Outlined interface text now looks up each glyph tile once for all eight outline steps and the face.
- Unchanged text reuses its glyph tiles across frames and refreshes them when the atlas recycles a page.
- Distant changes to interface quads no longer force an upload of every quad between them.
- With vsync on Vulkan, the picture no longer stops for good after the window was minimized or covered a few times.
- With a frame cap, the game no longer stops for a moment about two seconds after loading or other slow frames.
- Moving a control no longer rewrites its accessibility attributes in the browser.
- The browser now reuses unchanged accessibility information while still handling focus and text edits from the page.
- World labels, bars and numbers no longer pile up in memory while the window is minimized or covered, or in
  `Headless::fast_forward`, and no longer all appear at once afterwards. What a game submits in such a frame is dropped,
  so a damage number that starts while the window is hidden can be missing unless the game submits it again.
- Loading a font file again, for example when the language changes, no longer keeps another copy of it in memory.
- On Windows with D3D12, a full shader store deletes its oldest shaders instead of never saving a new one again.
- In browsers, a model whose streamed data still waits for its turn is no longer downloaded a second time.
- In browsers other than Safari, assets keep loading during play in a game that nearly fills every frame. Idle time
  under 2 ms was skipped again and again without an end.
- Outside browsers, textures that have to be decoded before their upload count with their decoded size in the upload
  budget, so fewer of them load in one frame.
- Trails keep their full length at high frame rates and when their clock slows down, each layer on its own clock.
- Warm-up now builds GPU particle pipelines when a loaded recipe and the device support them.
- Overlap dimming now also affects secondary particle colours, death bursts and flipbook accents.
- Reloading an effect keeps its prepared mesh models and warns once if a change requires a restart, such as a first mesh layer.
- Characters that share a pose (`PosePool`, `RigConfig::model_space`) no longer keep one foot pinned while they walk.
- A character that is moved to another place at once, or comes back into sight, stands there with both feet. One leg no
  longer reaches for the old place.
- A character whose size is 0 for a frame, for example while it grows in, gets its legs back afterwards.
- The chest no longer leans for a single frame when a running character comes back into sight.
- The feet and hips of large and small characters move at the pace of their size.
- Rig hit-stop clocks now use binary search to avoid scanning every clock in a crowd.
- When a model arrives after its rigs, asset sync now reports why binding failed once per model and graph.
- After a model or graph reload, sockets now follow the rig's world position immediately, even out of sight.
- Each glTF primitive now keeps only the vertices it uses and computes its own bounds within the model's decoded geometry limit.
- GLB textures from PNG images now get smaller levels on native loads and fit the 2048-pixel content limit in browsers.
- Packs now reject more than eight vertex colour sets per primitive and check each set against the vertex count as it arrives.
- Import warnings now name each material whose texture transform is ignored.
- Text with `overflow` no longer blinks or gains a `…` for single frames while its screen or widget changes size.
- Damage numbers in a theme's `number_style` keep their digits while they pop and from frame to frame. Each size of the
  pop drew the whole alphabet, and numbers with `features` were shaped again in every frame.
- Rich text is sharp again when its rectangle or scroll position is not on a whole pixel.
- A render target that is submitted once is drawn in the next frame that is drawn, also if the window was hidden or
  the renderer not ready, and its picture survives a change of the quality.
- A download of an update waits half a second for the install's lock. A program that started at the wrong moment could
  make it fail as if another copy were updating.
- With the on-screen keyboard up, the first tap on a button such as Sign in presses it. Before, on iOS, the keyboard
  closed as soon as the finger went down, the screen moved, and the finger lifted beside the button. In phone apps a
  finger now moves the focus when it lifts, so scrolling a form from one of its fields opens no keyboard either.

## [0.3.26] - 2026-12-26

Two repairs for iPhone and iPad since 0.3.25. Nothing else changed.

### Upgrading from 0.3.25

- Change the tag of the engine and of `wgpu-hal`. No call was removed or renamed, and a game's code and screens stay
  as they are. `TextHost` has two new methods, both with defaults.
- Mark a sign-in form's fields with `autofill`: `username` and `password`, or `new_password` for each field of a
  password being chosen.
- Remove a game's own correction of the sideways safe area. `Ui::safe_area` is in points: use
  `ui.safe_area().physical(ui.scale_factor())` to compare it with pixels.

### Fixed

- On iOS a password manager fills the username and the password in one go. Before, only the field being edited was
  filled and the other half was lost, because iOS does not look for it inside a view that takes typed text itself.
- Each half of a login goes to the field it was meant for. After the player moved between the two fields, the password
  could land in the username field, because the native fields swapped their roles. They keep them now, also when the
  login arrives after the password manager's sheet closed.
- An iPhone held sideways always reports the camera's room at its sides. iOS 27.2 kept the insets of an upright phone.

## [0.3.25] - 2026-12-26

The engine since 0.3.24: the fixes of a full review, and rules in Koob as an optional crate.

### Upgrading from 0.3.24

- No public call was removed or renamed. New trait methods have defaults, except `TextHost::holds_keyboard`, which only
  a custom native text host has to add.
- The network packets, replay files and save files keep their format. Old replays still play.
- A match server advances the match at least once after `ServerMatch::finish`, and best until the players have
  acknowledged the end. Those advances send the last state and events, in the step that ends the match and before
  anything the game sends after `advance`. Keep passing the players' packets to the match, because they carry the
  acknowledgement.
- A command that does not fit into a packet by itself is dropped at once and counted in `command_full`.
- Set `RenderSetup::draw_distance` on phones if registered groups more than 60 m away have to stay visible.
  `Some(f32::INFINITY)` draws them all.
- Look again at the order of transparent quads and effects in scenes with an orthographic camera.
- Handle `WouldBlock` from `amper_update`'s `download` and `download_resumable`: another copy of the game is updating.
- A game that sends touches to `Ui::input` itself calls `Ui::touch_started` for each new finger, so that a tap beside a
  text field closes the keyboard.
- `amper_koob` is optional. A game that does not depend on it does not build it.

### Added

- `Ui::touch_started` is public.

- `amper_koob` runs a game's rules in Koob, a compiled language with the syntax of TypeScript. `Rules::poll` takes in
  a change while the game runs and keeps its state. `amper_koob_build` makes the rules a part of the game, for
  browsers, phones, Windows and macOS. See the book's "Write a game's rules in Koob".
- `amper agent` has a `reload` tool, which calls the new `Game::agent_reload` on a game that it holds.
- `SceneAdapter::move_many` sets many poses at once.
- `Game::memory_warning` tells a game that the phone runs low on memory, and `Audio::release_idle_samples` frees
  sounds that are not playing.
- `Audio::output_callbacks`, `Input::pointer_events`, `Clipboard::try_copy`, `Texture::try_generate_mips` and
  `glb_dependencies`.

### Changed

- Registered instance groups follow `RenderSetup::draw_distance` like other objects. On Mobile a group more than 60 m
  away is no longer drawn unless a game raises it. Its shadow stays.
- With an orthographic camera, transparent effects and quads sort by depth instead of by the order they were added.
- `Plan::bytes` in `amper_update` counts files with the same content once, as the download does. `download` and
  `download_resumable` hold the install lock while they run and return `WouldBlock` when another copy of the game has
  it.
- On Android the intro starts when setup is done, because the window must stay with the event loop.
- A graphics card that finishes nothing for two minutes while the game starts now ends in an error message.

### Fixed

- On iOS the on-screen keyboard closes when nothing is being edited any more, also when iOS moved it to the form's
  other field, refused to close it, or gave it back after a system sheet or a pause.
- The last state and the last events of a match now reach every player, also between two snapshots or after packet
  loss.
- A match no longer drops a player because its last state could not be sent. The player stays attached for the result.
- A recovery keyframe no longer makes other players' objects vanish for a moment.
- Controls keep working when several large commands do not fit into one packet.
- A delayed event that outgrows a snapshot no longer blocks the events behind it.
- Local movement holds still during a network stall instead of jumping back and forth.
- With a zero prediction timeout, events are no longer taken back too early.
- Damaged replay files can no longer request huge amounts of memory.
- Replays keep the difference between positive and negative zero.
- Empty replays now report a wrong final state.
- A second copy of a game can no longer delete or change a running update download.
- An update can replace a file with a folder, and undo it.
- An interrupted browser download continues only if the file is still the same.
- Unloading a model also stops the download of its animation file.
- Overlapping taps release each button where that finger lifted.
- The last text edit on iOS is kept when a tap moves on or submits a form.
- Interrupted sound on iOS is tried again until it plays, up to a limit.
- A hidden or unfocused browser game goes silent at once.
- Browser error messages follow the game's own canvas.
- Drag pads stay neutral until the finger moves.
- Pinch zoom starts fresh after a finger lifts.
- The window stays responsive while effects are prepared at startup.
- Static scenery is no longer rebuilt when an unrelated model changes.
- Locked exposure uses the first real game picture.
- A lost surface during the intro is replaced without restarting the intro.
- Motion vectors use the visible detail level.
- Camera cuts clear old shadowing and fog.
- Transparent instances sort by their real depth.
- Unused depth pipelines are no longer built.
- Preparing effects no longer touches camera history or frame statistics.
- Actions in lists follow rows that moved, and ignore removed rows.
- Cut keeps the text if the clipboard refuses it.
- Held game keys no longer type into a text field that just got focus.
- Two equally specific shortcuts on one axis no longer cancel each other.
- Music stopped while the browser paused sound stays stopped.
- Browser timelines can start sounds that are not decoded yet.
- Replacing a large sound bank is done in one pass.
- A changed external image or buffer now refreshes the published pack.
- Exporting a model without animation clears old animation data.
- Split detail packs keep the right simplified mesh.
- Texture compression skips models it would damage.
- Missing texture pixels no longer cause a crash when smaller levels are made.
- Reloading a scene from disk keeps unsaved animation and sequence edits.
- Live characters pass through triggers and respect collision groups.
- A rejected live step restores sleeping bodies, and moving a group refreshes collisions once.
- Time controls scale scripted frame times.
- Captured script variables are private to each object and are rolled back on failure.
- Exports hidden by a constant are refused instead of crashing.
- Koob rules: new objects never replace existing ones with the same name, and reused numbers start fresh.
- Koob rules: going back restores saved values, shared fields and waiting signals.
- Koob rules: a failed first step, step or reload leaves the scene as it was.
- Koob rules: unusable replacements, old checkpoints and swapped fields are refused.
- Koob rules: startup effects reach their object, and large impulses keep their exact value.
- Reloading refreshes signal connections without running setup twice.
- Android gets its window back when the app returns while it still starts.

## [0.3.24] - 2026-12-25

### Changed

- Medium and Mobile no longer draw every solid object a second time to store the scene depth. One full-screen pass copies
  it from the depth buffer, as High already did. Soft particles, ambient occlusion and transparent materials read it as
  before. A material's own `MaterialPhase::SceneDepth` pass is no longer drawn, and an opaque pass that writes no depth
  is not in the scene depth, on any preset.

### Fixed

- On Medium and Mobile, holes that an opaque material cuts with its own `discard` no longer count as solid in the scene
  depth.

## [0.3.23] - 2026-12-24

**A game that updates itself with `amper_update` must call `amper_update::recover(&install)` as the first thing in
`main`.** Without that call an update that is cut short can still leave the game broken or, on Windows, without its
program. `plan` logs a warning once when the running game never called it. See "Finish or repair an update at the start"
in the self-update chapter.

### Added

- Main views can switch auto exposure, bloom, depth-based SSAO and GTAO, SSIL and fog without rebuilding the renderer.
- An animation transition with `"immediate": true` cuts to its state in the same update, also through several states
  in a row. A blend after a cut starts from the cut pose on the next update. `RigMut::travel` sends a layer
  to a state over the shortest way through the graph.
- `controllers::NativePads` gives each local player a controller on desktop without the `sdl2` feature.
- `Character::move_and_ride` takes the speed of a moving platform along when the character leaves it, and `Ride::on_leave`
  sets how much of it. `move_and_slide` still leaves without it.
- `CharacterBody2D::move_and_slide_with` and `dim2::World::step_at` take a tick rate, and the character a direction up.
- `CharacterBody2D::move_all` moves many characters with the same result as one by one, and its cost no longer grows
  with the square of their number.
- `one_way_polygons` makes single collision polygons of a tile one-way.
- `Slots::menu` lists saves from a small file beside each slot instead of reading every complete save.
- `amper new` records the engine revision in `starter.json` and pins the exact engine version in `Cargo.toml`, so
  Cargo refuses a checkout of another version. Linking a checkout at another revision prints a note.
- `scripts/collect-notices` prints each licence text once, uses the engine's licence for its own crates and the
  standard text for crates that offer Apache-2.0 but ship no file. It used to stop at all of them.
- `settings::reduced_motion()` reports the system preference before startup. A request for less motion now defaults
  reduced motion to on and screen shake to Off.
- The `amper:cache-init` line ends with `backend_source` to show whether the graphics API came from a saved setting,
  the environment or the platform default.
- The debug stream shows measured CPU stages inside the `render` scope.
- `FrameStats::passes` counts the render passes of a frame.
- `Audio::open_output` opens the audio device on a thread of its own and `Audio::enable_opened_output` takes it over.
  On Windows the thread exits when the device is dropped or fails to open. Different bus parents or low-pass
  settings cause the receiving mixer to open a new output.
- `ClipBytes` can be made from a `&'static [u8]`, so sounds built in with `include_bytes!` are read where they are.
  Return `ClipBytes::from(bytes)` from `load_bank_shared` or `load_bank_deferred_shared`. Streamed music and clips
  loaded on demand no longer keep a second copy of their encoded bytes in memory. Projects made with `amper new` do so.
- GPU particles take `"world_space": true` in a recipe's `gpu` block. They stay where a moving emitter left them instead
  of following it, including during pauses and on CPU fallback for bursts and streams.
- `Renderer::copy_model` gives an instance its own morph blend. The copy shares buffers and textures with the model.
  Replacing or removing a copy clears its motion history.
- `StringTable::get_plural` picks the right form for a count, such as `coins.one` or `coins.few`, by the plural rules
  of the language. `PluralCategory::of` gives the rule by itself.
- `RichText::set_align` centers a paragraph or aligns it to its end, and `set_line_spacing` widens its lines.
- `SpriteClip2D` gives each frame of a 2D sprite its own time and an optional event. A scene node plays one as `clip`.
- `CameraFollow2D` adds a dead zone and look-ahead to a 2D camera.
- The browser launcher sends `amper-restart` to the page before it starts over on WebGL2, so a game can save first.
- `amper export web --offline icon.png` makes the page installable and playable without a connection. `--title` names it.
- `RenderSetup::warm_first` names the models of the scene behind a desktop menu. The scene opens as soon as their
  materials and the stock ones are ready. All others are built on other threads while it is on screen, and
  `Renderer::want_models` puts those a loading screen waits for first. A model whose material is not ready counts as
  missing (`Renderer::model_waits`). A frame that draws one anyway waits for it and is complete.
  `RenderSetup::material_models` lists the models with a material of their own, for a game that names all but some.
  It works without a `prewarm` call. A copy made with `Renderer::copy_model` waits for the material of its model.
- `RenderSetup::warm_debug_views` has a warm-up build the debug views of all materials, for a game whose players can open
  one. Without it a release builds them when a view is first drawn, and that frame waits.
- `RenderStatus::prepare_models` counts a model as ready only when its pipelines are too, and has them built next.
  `RenderStatus::prepare_pipelines` does the same for models that have nothing to load, such as the effect meshes
  `Vfx::recipe_models` lists. `RenderStatus::materials_left` says how many materials still wait.
- The start-up mark `amper:pipelines-ready` on the desktop: every pipeline behind the first scene is built.
  `amper:first-scene` carries the pipeline counts of that moment.
  `amper:window` marks the moment the window shows.
- `tools/windows-boot-matrix/run --watch SECONDS` keeps a run open until those pipelines are built, and `runs.jsonl`
  has `pipelines_ready_s`.
- `ModuleTexture::from_source` takes a material texture as a name and a `TextureSource`. The source decodes it when it
  uploads, one texture at a time, and the pixels are dropped right after, so a game no longer holds all of them at once
  before the first upload.
- `Audio::set_compact_samples` keeps decoded clips with 16 bits a sample instead of 32, in half the memory, for a device
  with little of it. It is off by default. Stereo clips of cues on the music bus stay at 32 bits.

### Changed

- **Rust source change.** Exhaustive struct literals for `Node2D` and `Tile` no longer compile without the new
  fields. Add `clip: None` to `Node2D` and `one_way_polygons: Vec::new()` to `Tile` to keep the previous
  behaviour. Existing JSON needs no changes.
- The startup intro's sound is stored as Ogg Vorbis, 105 KB instead of 499 KB. It sounds the same: the difference is more
  than 30 dB below the sound in every range. The `intro_capture` example writes it as `sting.ogg`.
- On Windows, macOS and Linux the audio device opens while the window and the graphics device are made. The start
  waited for it before the game could load.
- A frame without outlines or silhouettes has no pass for them, and multisampled colour and depth are not written back
  after their last use. On a GPU that draws in tiles, such as Apple's and most phones', that is about 144 bytes per
  pixel less memory traffic on High.
- The atlas for shadows of lamps, 12 MiB on High and 2 MiB on Medium, is allocated when a light first casts one.
- Decal tables, shader graph parameters, the sky and plain fog are uploaded only when they changed.
- With `InitCx::menu_first` the material pipelines are built on several threads behind the menu, as the effects
  already were. They leave two cores to the game and to audio. `AMPER_PIPELINE_THREADS` sets the number, 1 builds them
  one after another. Which materials are rejected, and the order of their warnings, stays the same.
- Behind `InitCx::menu_first` game materials with the same shader and pass state share one shader module and one set of
  pipelines, as they do without it. Until now each compiled its own. If the device rejects one, every material that
  shares it falls back to stock. The modules are made on the same threads instead of one after another.
- A game that calls `RenderSetup::warm_first` changes its graphics preset the same way: the window stands still for the
  materials of the first scene and of the models it last asked for, not for all.
- In a build without debug assertions `InitCx::menu_first` no longer builds the debug views of game materials while
  loading, nor their diffuse scattering outside High. They are built on first use. A broken debug hook is then a
  warning and the material stays, also when the player changes the graphics preset. Development builds and tests check
  them all while loading, as before.
- `RenderSetup::upload_ahead`, and with it a page's startup, also uploads the textures a material module owns. They were
  uploaded inside the renderer's constructor, in one long frame. A WebGL2 page with a `ModuleTexture::from_source` starts
  with its interface like a WebGPU one, so its textures are decoded over several frames too: draw the scene once
  `cx.render.pipelines_warm()` is true.
- One large texture no longer holds up a frame of a page's startup when it is a PNG: its rows, its smaller levels and
  their upload are spread over as many frames as they need. `TextureSource::file` does this by itself. A game that
  decodes in its own callback changes from `TextureSource::new` to `TextureSource::in_steps` and returns a
  `TextureDecoder`. A callback of `TextureSource::new` still runs in one piece, and so does a KTX2 or an interlaced PNG.

### Fixed

- `NativePads` releases a player's seat and held actions even when a controller reconnects with the same ID
  during one poll.
- At a whole millisecond boundary `SpriteClip2D` now selects the new frame and reports its event in the
  interval starting there, including when the clip loops.
- A server given as an IPv4 address, also as the second host of `set_fallback_host`, is reached from a network that
  has only IPv6 and a NAT64 gateway. Match connections and downloads timed out there. If the network names several
  gateways, one that does not answer no longer matters.
- On iOS relative `assets` and `data` roots in `AppConfig` are taken from the app bundle, where `amper export ios`
  puts the assets. The default root was looked up in the device's root folder and found nothing.
- On iOS sound returns when the player comes back to the app after an interruption whose end iOS does not report, or
  after which iOS says not to resume. It stayed silent until the app was restarted.
- A project made with `amper new` compiles again and keeps compiled Direct3D 12 shaders between launches. Since 0.3.15
  its `Cargo.toml` lacked the engine's `wgpu-hal` patch. [Share a starter](book/src/share-starter.md) has the two
  lines an older project needs.
- A panic inside the engine, physics included, names its source lines in the backtrace of a project made with
  `amper new`.
- In the script editor F6 also returns from a definition in the same script, to the exact place F12 was pressed.
- The release policy says that 0.3 patch releases do more than fix bugs, and `docs/ci.md` says what checks the
  starters.
- Bright lights outside the picture no longer push out visible ones when a scene has more than 256 lights, or more than
  32 lights from effects. A scene keeps every light and each view picks its own.
- A smooth surface in an off-screen target mirrors the sky of its own scene as sharply as in the main view. It showed a
  blurred approximation. WebGL2 still does. Opening a preview keeps the main sky and any lighting bake in progress.
- Sky lighting is right at once when the sun jumps back past the hour it was baked for. It could first show the hour
  before the jump.
- Loading a model no longer uploads the placements of every `MultiMesh` group again.
- Deserializing display settings with a preset and no quality block now uses the preset's options.
- Reloading a scene that switches a spinning physics body between Local and World puts the body and its attached
  children at the new pose. The body kept its simulated rotation when its physics settings were unchanged.
- The X and Y buttons in the 2D view move a Local object by one grid step of the value they show. Under a rotated or
  scaled parent they changed the other axis or moved by the wrong amount.
- `Ui::dropped_actions` counts the UI actions lost because a frame's buffer was full. The first one is also logged.
- `Canvas::missing_atlases` lists the atlases a tilemap was drawn without. Each one is also logged once. Before this,
  their tiles were left out without a word.
- Undo and redo shortcuts work in a text field on desktop. Before this, the field took the keys and did nothing.
  Game writes to masked fields clear undo and redo. Use `Model::reset_text` to do the same for ordinary fields
  even when the text is unchanged. Undo after Backspace or Delete in browser and iOS input restores the caret
  without selecting the deleted text.
- `Audio::play_window` applies fades to a window with a zero duration, which plays to the end of the sample.
- Reflections and ambient light follow a jump of the sun in the same frame, as in a cut from night to noon. They
  showed the old hour for up to twelve frames.
- 2D lights no longer pop when a view shows more of them than its preset draws. The last few places fade, as in 3D.
- A browser screen reader is told when a change is urgent. Before this, every announcement waited for a pause.
- Turning off `Effects::reflected_light` also removes the constant sky of `Reflections`. It still brightened every
  opaque surface, also with screen-space reflections alone.
- A shader graph accepts a linear KTX2 file as a named map and keeps its values, for roughness, metallic and masks.
  Such a file was refused before.
- Submitting the same `MultiMesh` groups in another order, or adding and removing one, no longer uploads the unchanged
  groups again.
- Mesh and shadow draws share the instance buffer binding even when another vertex entry point reads `instance_index`.
- `amper_update::recover` finishes an update, or puts the old release back when a crash or a power cut stopped it
  halfway. Call it at the top of `main`, before the game reads its files. On Windows it may start the game again and end
  the process. `cleanup` repairs too, but never starts or ends a program, so it does not replace `recover`.
- An update that stops halfway no longer leaves files of two releases, or no program, in a game that calls `recover`. The running program is replaced
  last and in one rename. On Windows the new one waits as `<name>.update-new` until the game has closed, so after `apply`
  the program and `update-manifest.json` are still the old ones until `relaunch` or the next start. Only a program that
  has called `recover` is updated that way.
- `amper_update::apply` refuses a plan that no longer fits the install, for example after another copy of the game updated
  it. One lock file, `update-manifest.json.lock`, keeps copies apart; it stays in the install directory.
- `amper_update::apply` refuses a release that does not contain the running program; it deleted that program before. A
  release can no longer list `update-manifest.json.tmp`, or one of the updater's files in other capitals.
- `amper_update::apply` checks every download again before it changes a file. Two copies of a game that downloaded at the
  same time could install a file that was only half there.
- Drawing a tilemap reads each tile's definition once per layer and frame. It did that for every visible cell.
- Subtitles of a long film cost no more per caption than those of a short one. Each change went through all earlier ones.
- On D3D12 a compiled shader is kept for the next launch also when another thread, or another copy of the game, finishes
  one at the same moment. Until now the second one was thrown away and compiled again at the next start.
- A page aims for 256 MiB of memory when it starts, and for 320 MiB before the scene renderer is built. It does not grow
  as long as it has that room free. Since 0.3.16 it grew by 256 MiB and then by up to 64 MiB more, so a page that
  already held 230 MiB took about 500. Past those targets, and on a phone that refuses the first step, the shell asks
  for pieces of 16 MiB between frames where the browser grants them. A frame that needs more than the free piece still
  grows the page by 64 KiB at a time.
- A page that draws slowly in Firefox 160 or newer sends its inputs on time again. That version renamed the setting for
  the depth of the outgoing datagram queue, so the queue held one datagram.
- Tapping a text field in a browser on an iPhone or iPad opens the keyboard. The browser opens it only for a focus given
  during the touch, and the field got its focus one frame later. A finger that scrolls from a field does not open it.
- In a browser the end of a touch and a click without a mouse also start the sound, as Safari and screen readers need.
  A request for full screen waits for an event the browser accepts instead of being spent on one it refuses.
- When the browser takes the WebGL context away, the canvas reports `failed` with the reason in `data-amper-error`, as
  for a lost WebGPU device, also while the game is still starting. The last picture used to stay without a word.
- A GPU that stalls while a new graphics preset is prepared no longer freezes the window for good. The wait ends after
  10 seconds and one more for each material or effect, and the preset before stays.

## [0.3.22] - 2026-12-24

### Added

- `Input::pointer_touch` returns the finger that stands in for the mouse.
- `RenderStatus::warmup_progress` tells a loading screen how many steps of the renderer's warm-up are finished, of how
  many.

### Fixed

- Objects with the stock lit material are drawn again in High and Medium quality on Apple's M3, M4 and M5 and on an
  iPhone with an A17 Pro or newer, under macOS or iOS 26 and 27. Since 0.3.21 Apple's shader compiler crashed on that
  material's shader. Mobile quality was not affected.
- Opening a party of your own no longer discards the party invitations you have. Leave it and you can still accept them.
- On browser WebGPU a picture drawn once into a render target is complete. Since 0.3.16 an object whose material was
  still compiling stayed out of it for good. The first such draw of a material waits again.
- On browser WebGL2 an object whose material the driver never reports as compiled appears after five seconds, as
  intended.
- `flow::Failure` says that a failed room had a problem and leads back to the menu. It said the connection was lost
  and offered to try again.
- A pinned certificate that names only the fallback host is also accepted from a first host given as an IPv6 address.
- A page starts on a phone whose browser refuses 256 MiB of memory in one step. Since 0.3.16 it would have stopped.
- A node that reaches past the safe area is drawn, and can be pressed, up to the window's edge instead of being cut off,
  so the dark veil behind a page covers a phone's whole screen.
- A finger scrolls every list, also from one of its buttons, and then presses nothing. It scrolls after 10 logical
  pixels along the list instead of 4 physical pixels in any direction, so a shaky tap still presses.
- A finger that goes down on a slider in a list scrolls the list and leaves the value alone. A tap or a sideways move
  sets it.

## [0.3.21] - 2026-12-23

### Added

- `amper_net::transport::set_fallback_host` names a second host for a game's server. Native connections and downloads
  dial it when the first cannot be resolved or does not answer, then try it first for ten minutes. A pinned certificate
  that names only the fallback is accepted from the first, so a server can move from a bare IP to a name.
- Spell hits can light nearby surfaces. `RenderSetup` turns it on per preset: up to 16 at once on High, four on Medium
  and two on Mobile, chosen by screen area and faded over four frames. They share the local light limit. Off by default.
- `ContactSettings` adds short sun contacts and occlusion at the base of units, with a cap on how dark they get together.
  Off by default.
- `Highlights` can hold the automatic exposure within bounds, keep the hue of very bright hits and leave overlays such as
  target lines out of the bloom. Off by default.
- The `look_bench` example shows a ten-second fight and saves timed views of it.
- `SsaoNormals::PrepassOnHigh` runs ambient occlusion on Medium and Low without changing how High looks, so a scene is
  not brighter at the lower levels.
- `ShadowSettings::world_box_in_view` fits a box shadow map to the part of the box the camera sees, so shadows on a
  large level get finer as the camera moves in. `ShadowFrame::fit_box_in_view` does the same for one frame.
- A scene takes up to 256 lights, 64 before. When there are more than the preset draws, the renderer now picks them
  for each view by brightness, size and place in the picture, and the last quarter of them fades towards the first
  one left out. Before, only brightness counted, and lights switched on and off at once.
- A panic in one room no longer stops the whole server. `amper_net::server::rooms::Rooms` holds a game's rooms:
  one that panics is closed and logged with its message, place and backtrace, its players are free for
  another room, and the others play on. `ServerLoop::isolate` does the same for engine matches. Clients can
  tell from close code 10, `Close::is_room_failed`. `rooms::edit` changes shared state whole or not at all.
  See the book page "Keep a server running when a room fails".
- A signed-in player whose connection dropped takes their seat back at once and the old connection is closed. Play
  tickets now say which sign-in asked for them, and only the same account in the same sign-in may do this.
  `ServerTransport::same_login` answers that for a game's own server.
- `LOBBY_PLAYERS` and `authenticated::Lobby::bind_with_limit` set how many players a lobby takes, 256 as before. A full
  lobby closes with the new code 11, `Close::is_full`, and the player reads that the server is full.
- `Audio::load_bank_on_demand` keeps a sound bank's clips encoded. `Audio::prepare` decodes the cues a match needs,
  a cue played unprepared decodes at once, and `Audio::set_prepared_budget` drops the samples used longest ago.
  Other banks load as before.
- `Ui::register_image_from` takes a function that supplies a picture's pixels, so a large picture no longer stays
  in memory beside the graphics card's copy. `register_image` works as before.
- `AppConfig::keep_model_clips` and `Assets::release_clips` drop the second copy of a model's animation
  clips once its rig holds them. The default keeps them.
- `amper pack --dense` compresses a finished pack again. Model packs came out about 10% smaller with identical
  content, but took three to four times as long to unpack in WebAssembly, so it is off by default.
- The `unit_crowd` example reports load time, memory and frame cost for a crowd of skinned models.

### Changed

- Names for captured scenes in `amper_render` now say what they do: `LightingFrame::unpack_sh`,
  `Cascade::from_source_atlas` and `bringup::SOURCE_TO_WORLD`. The old names still work for this version and
  warn with the new one; the next version drops them.
- A server keeps the views it sent to each player packed, so empty unit and effect slots take no memory. What goes
  over the network is unchanged.
- Shadows are drawn pipeline by pipeline instead of model by model, so scenes with many different models change
  pipelines less often. The picture is the same.
- A loaded screen takes less memory: it holds no room for nodes, state looks or row bindings it does not have.
- When the interface's image atlas grows, the graphics card copies the old pictures. They were all sent again.
- Only the part of the interface that changed is sent to the graphics card each frame.
- Looking up drawn glyphs takes a faster hash, so text costs less processor time each frame.
- The field for the captured time vector in `bringup::ShaderTime` is now `source`. A field cannot keep its old
  name beside the new one, so code that reads or builds it needs the new name. Capture files are unchanged.

### Fixed

- A fault in one lobby request or account request no longer locks out everyone else. The lobby keeps the state
  from before the request, and the log has the full error.
- A dedicated match server that hits a fault tells its players, keeps its last good checkpoint and exits with
  an error, so a supervisor can start it again.
- A client that repeats its join after it is ready no longer takes a second seat in `SeatHost`.
- The account service still answers new players when thousands have signed in within 15 minutes. One IPv6
  network now counts as one source, and the address that tried longest ago makes room.
- A party invitation accepted while still in another party, or while the party is full, can be accepted again.
- The guest lobby goes on when it cannot take one connection. It ended for everyone.
- An error on a match server's admin port no longer ends the match without saving.
- Quitting from the macOS menu or the Dock tells the game with `ShellEvent::CloseRequested` and saves what it
  asks for, as closing the window does. The game cannot refuse this one.
- Settings damaged by a power cut come back from the save before them instead of resetting.
- A finger that stays on a touch button while a menu opens and closes no longer presses it again. Actions with
  `Handoff::Carry`, such as movement, go on without a new press.
- A scroll panel whose content got shorter moves at the first scroll back, and brings the focused control into view.
- Toggles, sliders and selects in list rows keep the value the player gives them. A game that writes the value
  itself needs no change.
- In Safari, the Enter that accepts a Japanese or Chinese word no longer also sends the line.
- An animation layer that is told to stop every frame now fades out.
- Streamed music on desktop no longer has a short gap at each loop. Vorbis tracks lost about 9 ms there and
  drifted behind the beat. Opus and browser music were not affected.
- An object between two detail levels keeps its own when others join or leave in front of it.
- A skinned object without a motion ID is no longer blurred when one leaves as another joins.
- Holding Enter as a browser menu opens no longer presses the menu's own button again and again.
- Redo keeps the right nodes selected when a step moved a parent and its child apart.

## [0.3.20] - 2026-12-23

### Added

- A game update cut off by a bad connection continues inside the file it stopped in.
  `amper_update::download_resumable` keeps what arrived and passes the byte to start at,
  `amper_net::transport::fetch_from` asks for the rest over either transport, and
  `HttpSource::fetch_from` does so for a plain HTTPS host. Game servers now answer
  `Range: bytes=<offset>-` on release files. With an older server the file is sent whole and the known part
  is dropped. The finished file is still checked against its size and SHA-256. `download` and `fetch` are
  unchanged (#22).
- A UI screen can set `max_scale`, the most logical pixels one layout unit takes. In a larger window its
  panels, buttons and text stop growing and the content gets the extra room. `Ui::screen_scale` reads the
  scale a screen uses (#8).
- A windowed game opens where the player left it: the same size, position and maximized state, moved
  onto a connected screen when needed. The engine keeps this in `window.json` next to the settings. A
  size or screen chosen later in the settings wins. Games need no change (#23).
- `Scene::set_reflection_sky` lets surfaces mirror a sky while the frame keeps its own ambient
  light, background and fog.

### Changed

- `CameraEffects::object_blur_only` blurs only draws inside `Scene::with_motion_id`. A draw without an ID stays
  sharp; temporal anti-aliasing still follows its motion.

### Fixed

- A browser page saves what the game asks for as its tab is hidden, and calls `Game::suspended` when the tab
  closes or goes to another address. Such a save was lost before.
- A clip's first play on a rig with feet no longer allocates or samples the whole skeleton inside the frame.
  Since 0.3.19 that frame measured every joint's lowest point; now it follows only the two toes.
- Motion blur and temporal anti-aliasing no longer make still objects jump when another object joins or
  leaves the scene. Draws without a motion ID were matched by their place in the draw list; now by where they
  stand. Moving objects should still have an ID.
- `cx.shell.save_settings` set in `Game::suspended` saves at once. It waited for the next frame, so the save
  was lost when a phone ended the app in the background (#39).
- In browsers the game's keys, such as Escape and F7, stopped after Enter or Tab in a menu until the
  next click. A menu button now keeps only the keys it uses, and closing the menu gives the keyboard
  back to the game. Sliders do the same, and F1 to F12 now work while the player types in a text field. A
  page workaround for this can go.

## [0.3.19] - 2026-12-23

### Added

- `cx.render.prepare_models` uploads a match's models during the loading screen and says how
  many are ready. One call a frame replaces waiting for `model_complete`.
- Frame traces have three more columns: `model_upload_ms`, `pipelines` and `pipeline_ms`, also in
  `FrameStats`. The `load_frames` example measures frames while many characters load.
- `Scene::set_camera_effects` gives games temporal anti-aliasing, motion blur, depth of field and
  sharpening. Until now only the renderer itself could turn them on. They stay off by default.
  `Scene::cut_camera` clears their history after a camera cut
  ([Focus, motion and scaling](book/src/camera-effects.md)).
- `CameraEffects::object_blur_only` blurs moving objects and keeps the scene sharp while the
  camera moves. Code that lists every field of `CameraEffects` needs the new one.
- Custom shaders can call `image_reflection` and `image_specular` to reflect the scene's sky
  ([Share an environment](book/src/environment.md#reflect-the-sky-in-your-own-shader)).
- `QualityPreset::Ultra`: High with a 4096-texel shadow map and GTAO. The stock Video page does
  not cycle to it, so a game offers it in its own settings.
- GPU pass times list camera effects on their own row. They were counted under Post.
- `DisplaySettings::frame_cap_auto`: a phone or tablet draws at 30 frames per second while it is
  hot, in battery saver or unable to hold its frame cap, and goes back up by itself. It is on by
  default there, with a switch on the stock Video page. A browser reports neither heat nor battery
  saver, so there only the measured rate counts.

### Changed

- Phones and tablets start at 60 frames per second instead of 30. A saved cap of 30 from an older
  version rises to 60 once; a player who picks 30 again keeps it. No real phone
  has tried this yet.
- The Windows boot check no longer passes a graphics mode that ran on another backend. It shows
  the backend of every run, and `--settings FILE` starts from a game's current settings.
- A window no longer uploads every model a frame draws at once. The main scene uploads up to
  8 MiB of new models a frame and draws the rest from later frames on, so many characters that
  appear together take a few frames instead of one long one. `cx.render.set_upload_budget` sets
  the size, and now covers these draws too. Static worlds, render targets and captures still
  upload at once, and so does a headless run unless the game sets a budget.
  **Games that only wait for `model_complete` must act,** or characters can be missing for the
  first frames of a match: call `cx.render.prepare_models` during the loading screen and start
  once all are ready. `cx.render.set_upload_budget(usize::MAX)` keeps the old
  behavior. Games that already draw a model only once it is `uploaded` need no change
  ([Load models on demand](book/src/models-on-demand.md#the-upload-budget)).
- Uploading a model with an outline takes about a third of the time, and registering an animated
  model with many clips less than half.

### Fixed

- Text on High and Medium quality is placed to a quarter of a pixel, as on the other presets. Each
  letter was drawn at a whole pixel, which left uneven gaps.

## [0.3.18] - 2026-12-22

### Changed

- The WebGPU browser build uses WebAssembly SIMD for animation, culling and other
  vector maths. `amper export web` and `scripts/web` turn it on. The WebGL2 build
  stays scalar, and the launcher now sends a browser without SIMD to it with the
  reason `simd-unavailable`. Rules keep the same bits. Animation poses can
  round differently in the last bits between the two builds. A game with its own
  build script adds the flag to the WebGPU build only, and copies the new launcher with it
  ([Building for the browser](book/src/browser.md#one-target-two-graphics-backends)).
- A large static world that is mostly out of view takes less CPU time per frame.
  The renderer groups its meshes into chunks by position and skips the chunks no
  camera, sun cascade or shadowed light can reach. What it draws is unchanged.
- `ci/game-perf.sh` fails only when a game is slower by more than 10% and by more
  than the interquartile spread of both runs, so one stray launch no longer hides
  a regression. A slowdown above 25% inside the spread exits 3 as inconclusive
  instead of passing. Games take turns, and pinning respects the CPUs the script
  may use. `ci/game-perf.py report --baseline` compares two runs directly.
- On browser WebGPU the renderer's own pipelines compile while the page keeps running. This was
  a pause of one to two seconds before the first scene.
- Making smaller copies of a color texture takes less time.
- If a browser rejects one of the engine's own shaders, the page shows a message with a reload
  button and the rest of the picture still draws. It could stay black without a word.

### Fixed

- Firefox on Windows refused the stock material on browser WebGL2, after almost a minute of
  waiting. Games must move their `wgpu-hal` line to this version too.
- Players on a touch screen can close the on-screen keyboard. A touch away from every
  control stops text entry, and so does closing the keyboard itself, which the browser
  build used to reopen at once. `Ui::end_editing` does the same from game code.
- Browser WebGL2 draws canvases larger than 2048 pixels, as on large or high-density screens.
  They stayed black. A canvas larger than the browser's own limit is drawn smaller and scaled up.
  If the browser still refuses the canvas, the page shows a message with a reload button.
- In browsers the first click or tap on a button that did not have focus was lost, so Send or
  Sign in needed a second press after typing. The game's keys also stopped until the next press
  on the canvas. The press now activates the button and the canvas keeps the keyboard.
  This also holds when the game moves the focus itself in answer to the press.

## [0.3.17] - 2026-12-22

### Added

- Browser downloads that fail or stop partway are tried again three times. If they still fail,
  the page shows a message with a reload button. `amper_assets::download` does the same for
  files a game loads itself, and `crates/amper_assets/web/load.js` for the page's own files.

### Changed

- On browser WebGL2 a draw is left out of the frame until its material has compiled, as on
  WebGPU. The first scene used to wait for all of its materials.

### Fixed

- On browser WebGPU, `data-amper-status` leaves `intro` within 15 seconds of the first picture
  on a slow GPU too. In 0.3.16 that could take minutes.

## [0.3.16] - 2026-12-22

### Added

- `PresentCx::render` can upload a model before anything draws it: `upload_model`,
  `set_upload_budget` and `uploaded`. See "Load models on demand" in the book.

- Time controls for development builds: pause, step, run to the next hit, slow motion and
  restart, with keys the game can choose. See "Time controls" in the book's hot reload page.

### Changed

- Browser WebGPU compiles materials on the browser's own threads, when they are first drawn
  or when their model has loaded. An object whose material is not ready is left out of the
  frame, or the render target, for a moment. The page used to stop until every material was
  compiled, for a minute in a large game.
- In browsers a material's shader is built with its first pipeline, so a broken material is
  reported when it is first used and not at startup.
- A page grows its memory in one step at startup, uploads the first scene's textures over
  several frames, and makes smaller color mips with less work. The mips are unchanged.
- A render target that has not been drawn for 60 frames frees its depth, multisample and
  intermediate buffers and keeps its picture. `RenderTarget::rest` does the same by hand.
- Unloading a model also frees its skeleton, clips and graph bindings, once no rig uses
  it. They return when the model loads again.

## [0.3.15] - 2026-12-22

### Changed

- `amper agent` steps a game without a window much faster: only the last frames of
  a step are drawn. `ui` lists real controls and no layout boxes.
- Ogg Opus decodes with a fast transform instead of a direct sum, which cuts
  the decoder's work by a large factor for music and other full-band clips.
  Decoded samples can differ from before by a step or two of 16-bit rounding,
  and sit closer to the reference decoder. `amper_audio` now uses a patched
  copy of `opus-decoder` in `vendor/`, so games need no `[patch]` entry.
- Browser WebGL2 starts without creating every material pipeline first. A material's
  shader is still checked at startup, but each pipeline is created when it is first
  drawn. Those of loaded models compile one at a time in the background while frames
  go on, where the browser has `KHR_parallel_shader_compile`. One the browser
  rejects switches to the stock material. Preview, diagnostic and scattering
  versions are created only if used. This changes the patched `wgpu-hal`: move that
  line under `[patch.crates-io]` to the same tag as the engine.
- Small numbers no longer have uneven gaps between digits. All digits still share one
  width, now a fraction of a pixel wide instead of rounded up, so a label made only of
  digits can be a few pixels narrower.
- A damaged Opus packet no longer panics a build with overflow checks.

## [0.3.14] - 2026-12-22

A browser game keeps its sound when a click moves focus to a page control. An
agent can run and playtest a game on your PC. Games move from `v0.3.13` by
changing the tag, including the `wgpu-hal` patch line. The remaining
release checks were left for the end of the build phase.

### Added

- `amper agent`: an MCP server that lets an agent run one game on this PC. It can
  start, step, play, look at and playtest the game, and compare two replays. The
  game's half is `amper_client`'s `agent` feature, which compiles to nothing
  without debug assertions. A game it runs uses a throwaway profile and reaches
  servers and account services on this PC only. See the book's agent page.
- A data file that `Game::reload_data` refuses shows its error on screen until it
  reads cleanly again.

### Changed

- The debug link is absent from builds without debug assertions. `amper profile`
  on an optimized build now needs `amper_client`'s `debug-link` feature. Do not
  ship a game with it.

### Fixed

- Browser: a click that moves focus from the canvas to one of the page's
  accessible controls no longer mutes the game or tells it that the player left.

## [0.3.13] - 2026-12-22

Long Opus music no longer freezes a browser game. Games can skip building the
desktop editor and the physics engine when they use neither. Games move from `v0.3.12` by changing the tag, including the `wgpu-hal`
patch line. The savings are opt-in. Only a
project that already turned off the defaults of `amper_client`, `amper_anim` or
`amper_dylib` and uses ragdolls or foot planting has to add the `physics` feature.

### Changed

- `amper` builds for `wasm32-wasip1` again, without `export` and `audio-check`.
- `amper_tools` has default features `cli` and `editor`. A game that uses only
  `netsim`, `parity`, `capture` or `golden` sets `default-features = false` and
  no longer builds the desktop editor, plugins, scripting or exporters.
- `amper_client`, `amper_anim` and `amper_dylib` have a default feature
  `physics` for `anim::ragdoll` and `anim::modifiers` foot planting. A game that
  uses neither sets `default-features = false` on `amper_client` and skips the
  physics engine. A project that already sets it and uses those items now has to
  enable `physics`. `amper_dylib` builds the physics engine either way, for hot
  reload.

### Fixed

- Two captures that start at the same moment no longer fail with "unsafe capture
  lock directory" when neither had run since the machine started.
- Browser: Ogg Opus music streams, as Ogg Vorbis music does. A track used to
  decode whole in one frame, which froze the page for about a second per 100
  seconds of music each time one started or its turn to decode came. A music cue
  played as a voice (`play_one_shot`, `play_loop`, `music_stem`) still decodes
  whole at its first play, and can freeze the page then.
- Browser: `load_bank_deferred` spreads a long clip's decode over frames. Its
  3 ms a frame applied between clips only, so a 40 second loop held up one
  frame for all of its decode.

## [0.3.12] - 2026-12-22

A game with a large state no longer overflows the iOS main thread's 1 MB stack
at launch. Games move from `v0.3.11` by changing the tag, including the
`wgpu-hal` patch line. This tag was made before its full test run.

### Fixed

- Startup keeps the runtime and renderer on the heap instead of moving them by
  value through several stack frames.

## [0.3.11] - 2026-12-22

Games can open with the Amperhall gate and sound while they load: enable the
`intro` feature and set `AppConfig::intro`. Generated web and iOS exports default
to a coal launch background. Games move from `v0.3.10` by changing the tag,
including the `wgpu-hal` patch line. Release tests were skipped by owner
decision; the full CI runs after the tag.

### Added

- `amper_client` can play the optional Amperhall gate and sound during
  startup. Enable the `intro` Cargo feature and set `AppConfig::intro` to
  `Intro::Amperhall`. Struct literals that list every field need
  `intro: Intro::None`.

### Changed

- Generated web and iOS exports now default to a coal launch background
  (`#120f0e`), including when the intro is disabled. Set a different color
  with `--launch-background '#RRGGBB'`.

## [0.3.10] - 2026-12-21

Browser players and pinned desktop clients can share one server: a dedicated
server can hold a publicly trusted certificate for a browser hostname next to
the long-lived certificate its native clients pin. `amper_update` can also
download releases from a plain HTTPS host. On iOS the game fills the screen
after a resume, lays out by the view's own safe area, and text fields take
Paste and password AutoFill. Games move from `v0.3.9` by changing the tag,
including the `wgpu-hal` patch line. Nothing else changes for existing callers.

### Added

- iOS: `AMPER_IOS_GEOMETRY` prints the window, view, safe-area and Metal layer
  geometry on every resize and resume, and `AMPER_IOS_ORIENTATION=landscape`
  turns the app to landscape when it starts. `ci/ios-sim.sh` runs each sample
  in portrait and in landscape.
- iOS: the field being edited is backed by a UIKit text field, so Paste from
  the edit menu, the QuickType bar, dictation and password AutoFill (iCloud
  Keychain and password managers) work in game text fields. The text-entry
  clipboard uses the system pasteboard.
- A `text_input`'s `autofill` property (`off`, `username`, `password`,
  `new_password`) tells the platform what the field holds. A `password` field
  defaults to `password`. On iOS a username and password field on one screen
  fill together. `Ui::editing_autofill`, `Ui::autofill_partner` and
  `Ui::fill_text` expose it to hosts; the account and online sign-in screens
  set it.
- `amper_net` servers can serve a public browser certificate by TLS server
  name while keeping the default certificate for pinned clients. Both
  listeners reload renewed PEM pairs independently.
- `amper_update` feature `http`: `HttpSource` downloads a release from a plain HTTPS host
  (`https://dl.amperhall.com/<game>/<platform>/`, files by manifest path), checks the manifest
  signature with the game's release keys, fills regions from the host's `regions.json`, and
  resumes a cut file with `Range`. Use it first and keep the game server as the fallback.

### Fixed

- iOS: the game fills the screen after the app returns from the background or
  the app switcher. Each new surface used to add another Metal layer under the
  view, and the old one, holding its last frame, showed around the new one.
  The surface now stays while the app is inactive, and the client keeps one
  Metal layer, sized to the view, on every resize and resume.
- iOS: the safe area comes from the view's own insets, so a landscape game
  lays out clear of the Dynamic Island. winit's inner geometry kept the
  portrait insets after a rotation.

## [0.3.9] - 2026-12-20

iOS: apps built with the current SDK launch (scene life cycle), the audio
session follows the silent switch, and the on-screen keyboard moves screens
above it. Also deterministic replays, keyed predicted events, fast-forward for
tests and faster startup for games with many VFX mesh slots. Games move from
`v0.3.8` by changing the tag, including the `wgpu-hal` patch line. A `match` on
`EventSource` needs a wildcard arm.

### Added

- iOS: the on-screen keyboard counts as unsafe area. While it is up, the bottom
  safe-area inset covers it, so screens move their fields above the keys.
- iOS: `amper_platform::ios::set_audio_session` picks how the game's sound
  shares the device (`Ambient` mixes with other apps' music and follows the
  silent switch; `Playback` takes over). The client sets `Ambient` before it
  opens audio output. A `touch_controls` example shows a virtual stick, a
  button, tap counting and the safe area, and `scripts/ios-app` packages it.
  A hand-started `ios` CI lane builds both iOS samples on a Mac, launches
  them on a fresh simulator, backgrounds and resumes them, and keeps
  screenshots.

- `AMPER_FRAME_STATS=SECONDS` or `DELAY+SECONDS` makes a native build print one
  `amper:frame-stats` line with the p50, p99 and maximum time between presented
  frames over a window after the first present. `ci/game-perf.sh` uses it to
  record each downstream game's startup and frame time per release and to flag
  a regression of more than 10% against the last release.
- Deterministic replays in `amper_core::replay`: a `Recorder` stores the seed,
  the game's configuration bytes, every seat's input per tick (ticks with no
  change cost nothing) and a state hash every N ticks plus the final one.
  `Replay::read`/`write` store it as bytes. A `Player` rebuilds the world from
  the configuration and seed, steps it unpaced, seeks to any tick and reports
  the first tick whose hash differs. `Replay::inputs` reads the inputs without
  a world. `ServerMatch::set_replay_writer` records a server match through its
  journal as `ReplayStep`s.
- `Headless::fast_forward(frames)` steps a game's `simulate` and `present`
  hooks unpaced and skips posing, VFX, UI and rendering, as a minimized window
  does, for tests that need a match's outcome rather than its picture.
- Replay clips can carry sound. `HeadlessConfig::offline_audio` mixes the
  game's audio into an offline 48 kHz backend (`Audio::enable_offline_output`).
  `Headless::render_audio` and `Capture::frame_audio` pull each frame's exact
  share of samples, and `clip::Recorder::push_audio` muxes them into the MP4
  as AAC. The built-in cube fixture takes `"tones"` ticks to demonstrate it.
- Keyed predicted events. `PredictReplication::predicted_key` and
  `receipt_key` (default `None`) pair a predicted rules event with the
  authoritative event that confirms it. A keyed event for the local seat is
  delivered on arrival as `EventSource::Confirmed` when it matches a pending
  prediction, or `EventSource::Receipt` otherwise, instead of waiting for the
  render clock. `ClientSession::mispredicted` reports predictions left
  unconfirmed for `SessionConfig::prediction_timeout` ticks (60 by default),
  and three `ClientCounters` fields count confirmations, mispredictions and
  evictions. The pending ring holds 64 keys and allocates nothing (#32).
- `DelayFloor::SnapshotInterval`, opted into with
  `SessionConfig::with_delay_floor`, lowers the interpolation delay floor from
  4 ticks to one more than the observed snapshot interval (2 ticks at 60 Hz
  snapshots). The default is unchanged (#32).
- `amper_core::ability::PressBuffer` fires a press made up to N ticks before an
  action is ready on the first ready tick (#32).
- `amper netsim latency` and `netsim::run_latency` measure press-to-visible
  hit latency and remote-unit delay on `m2-gate` and `bad` (#32).

### Changed

- `EventSource` gains `Confirmed` and is now `#[non_exhaustive]`. A `match` on
  it needs a wildcard arm (#32).

### Fixed

- `Vfx::prepare_meshes` validates the mesh slot shader once per preset
  instead of once per slot. Slots differ only in finite constants, so one check
  covers them all. A game with about 250 slots reaches its first frame about
  2.5 s sooner on a desktop GPU. The shader each slot compiles is unchanged
  (#25).

## [0.3.8] - 2026-12-16

Ogg Opus sound and music, and a switch that keeps a build from updating itself.
Games move from `v0.3.7` by changing the tag, including the `wgpu-hal` patch
line.

### Added

- Ogg Opus clips (one mono or stereo stream) decode on the bank decode
  threads, off the main thread with `load_bank_deferred`, so a game hands over
  the file's bytes and decodes nothing itself. Streamed Opus music decodes one
  packet at a time instead of being held as PCM. In the browser, Opus music
  decodes whole (#18).
- `AMPER_NO_UPDATE` turns self-update off for a process: `amper_update::plan`
  finds nothing to fetch, and `download` and `apply` refuse.
  `amper_update::updates_off()` reports it (#17).
- The Windows boot check sets `AMPER_NO_UPDATE=1` on every launch, so a staged
  build cannot update itself mid-run. `--updates` leaves updates on, and
  `--env NAME=VALUE` passes more variables to the game (#17).

## [0.3.7] - 2026-12-16

Vulkan on Windows no longer freezes after the first frame. Games move from
`v0.3.6` by changing the tag, including the `wgpu-hal` patch line.

### Fixed

- Vulkan on Windows no longer freezes after the first frame with VSync on.
  It now queues two frames under FIFO, whatever the frame latency setting
  says; with one, an NVIDIA driver kept a core busy and never presented the
  second frame (#7).

## [0.3.6] - 2026-12-16

Direct3D 12 by default on Windows, with shaders kept between launches, and a
boot check for every graphics mode. Games add one `[patch.crates-io]` line for
`wgpu-hal` (see Added). The profile folder is opt-in for games. `screen_shake`
becomes an enum (see Changed).

### Added

- `AMPER_PROFILE_DIR` moves settings and the pipeline cache into one folder, for
  checks that must leave the player's own profile alone. Games can use
  `amper_client::settings::config_dir()` and `data_local_dir()` to put their
  own player files there too.
- `tools/windows-boot-matrix/run` boots a Windows build in Auto, Direct3D 12 and
  Vulkan, cold and warm, and fails on a hang, a frozen picture, a crash or a
  slow menu. `AMPER_FRAME_HEARTBEAT` makes a build print its presented frame
  count every second for it. See
  [Check that a Windows build boots in every graphics mode](book/src/windows-boot-check.md).
- Video now offers Off, Low and Full for camera and UI shake. Full is the
  default, as before, or Off with system reduced motion. Bursts last at most 150 ms
  and never rotate the view.
  For games: call `camera.enable_shake(Shake::default())` once.
  Use `camera.kick(0.6)` on impact and `camera.set_matrices` for the view.
- On Windows, Direct3D 12 saves compiled shaders to disk and reuses them on
  later launches, so only the first launch pays for shader compilation. Amper
  carries a patched copy of `wgpu-hal` 30.0.2 for this. Games must add
  `[patch.crates-io] wgpu-hal = { git = "https://github.com/alaarab/amper", tag = "v0.3.6" }`
  to their root `Cargo.toml`. `disable_pipeline_cache` turns it off.

### Changed

- Auto now uses Direct3D 12 on Windows and falls back to Vulkan only when no
  Direct3D 12 adapter fits the window. Vulkan stays selectable, and a saved
  `"backend": "vulkan"` is kept. See #7.
- `AccessibilitySettings::screen_shake` is now `ScreenShake` (`Off`, `Low`,
  `Full`) instead of an `f32`. Use `f32::from(level)` or `.into()` for the old
  strength (0, 0.5 or 1). Saved files still hold a number: 0 loads as Off,
  up to 0.5 as Low and above 0.5 as Full.
- Use `amper export --optimize-png` to shrink PNG files and images inside GLB models without changing their pixels.

## [0.3.5] - 2026-12-15

Faster startup, data-driven tuning and smaller exports. Every new behaviour is
opt-in: a game that changes nothing starts, saves and exports as on 0.3.4. The
API only gains items, and nothing that existed changed on the wire or in a file
format.

### Added

- `InitCx::menu_first()` lets desktop Vulkan, D3D12 and Metal games draw an
  interactive menu while the scene renderer compiles. Check
  `cx.render.pipelines_warm()` before entering play. The default startup
  placeholder is unchanged. On a shared host running debug `practice` with
  Intel Iris Xe, Vulkan and Weston, the median first UI marker moved from
  19.323 s to 1.358 s cold and from 4.048 s to 0.875 s warm. See
  [The frame](book/src/the-frame.md#show-a-menu-while-desktop-shaders-compile)
  for the five-launch measurements and first-scene times. Display edits made
  in the menu are visible to the game and saved at once; the final choice
  applies after the first scene, when the Video confirmation controls unlock.

- Tune unit stats in JSON and see valid edits before the next simulation step
  after debounce. On the GPU test host, a warm debug rebuild of the tuning example took
  890 ms. Saving damage took 130 ms to reach the running example (median
  of five saves). Invalid edits keep the last good stats. Desktop and web
  exports include `data/tuning/`.

- `amper export` reports shipped bytes per asset kind, the largest files and
  files nothing references. New opt-in options: `--compress-textures` (BC7/BC5
  KTX2 with full mips, and a CPU fallback for GPUs without BC) cut one game's
  asset tree from 1,300,217,696 to 1,219,038,632 bytes and its texture GPU
  payload to about a third, or to 1,129,425,312 bytes with
  `--recompress-textures`; `--recompress-packs` cut another from 312,731,318
  to 288,396,997 bytes. Both recompression passes are lossless but decode about
  three times slower, so they stay opt-in. Also `--strip-buffer-gaps`, and
  Vorbis for WAV clips and selected music. A game that opts into nothing
  exports the same bytes as before.

### Changed

- The pre-tag performance check now waits up to 5 minutes for quiet hardware instead of giving up immediately. Developers can compare 3 startup and frame CPU series when setting budgets, up from 1.
- `scripts/integration-gate --full` runs the whole pre-tag gate (tests, clippy,
  wasm, rustdoc, deny, notices, book, Windows builds, FXC, D3D12, game builds)
  with bounded parallel stages, and skips stages that already passed on the
  same clean tree and toolchain. On a busy GPU test host a cold run took 38 minutes
  (17 of them queued) against 128 for the serial steps.

## [0.3.4] - 2026-12-14

A stock Video options page that games can load. The API only gains items, and
nothing that existed changed on the wire or in a file format.

### Added

- Games can load a themed [Video options](book/src/video-options.md) page with monitor selection, borderless fullscreen, frame pacing, quality controls and timed display rollback.

### Fixed

- When monitors share a name, the client keeps the selected monitor index if its name still matches. A unique name still follows a monitor when its index changes.
- Reverting a preset trial now restores custom quality values even when they match another preset. Previously the client could save the preset defaults instead.

## [0.3.3] - 2026-12-14

One friend list across every game, and two more of the engine costs the games
measured on 0.3: UI texture memory and renderer startup. The API only gains
items. The friends messages are new and opt-in, and nothing that existed
changed on the wire or in a file format.

### Added

- Share account friends across games with exact name or code requests, blocking, game presence and local party joins. This feature is additive. Existing guest lobbies and Social screens keep their defaults. Upgrade the account service first, then the lobbies, then the clients; the book's Friends chapter has the steps.

### Changed

- UI textures now grow as you add text and images, cutting GPU memory from 32 MiB to 1.5 MiB on both ui-kit HUDs and from 16 MiB to 256 KiB for Expedition menu text while fitting the same content.
- At native startup the renderer builds material shaders on its pipeline workers, and a material's debug views share the material's shader module. On an Apple M1 Max running Metal, a same-device rebuild of 96 pipelines fell from 166.9 ms with one worker to 44.9 ms with four (median of five alternating runs, no pipeline cache file). The browser's stepped warm-up is unchanged.

### Fixed

- `RigTrace::strike` clears when the layer that set it finishes fading out. It stayed set after the only striking layer stopped.
- `amper_crash::Destination::new` rejects an upload URL with an empty host.
- About 170 doc comments that described behaviour wrongly are corrected, and about 1,500 more public items have doc comments.

Before a tag, `ci/perf-check.sh` now measures first present on Vulkan and D3D12, frame CPU, GPU memory and executable size on the release commit against budgets in `ci/perf-budgets.txt`.

## [0.3.2] - 2026-12-14

The first engine costs the games measured on 0.3: D3D12 startup, GPU memory
and per-frame CPU. The API only gains items, and there are no wire or file
format changes.

### Added

- `amper export windows --dxc DIR` and `AMPER_DXC_DIR` package the DXC libraries and their licence files beside the game.
- `Headless::new_with_display` applies the windowed client’s quality settings, render scale and shadow size without a window or settings file.

### Changed

- Windows games that ship DXC use it for D3D12. On an RTX 3080, `practice` presented its first frame in 1.4 s with DXC and 13.5 s with FXC (medians of three launches each from a Windows folder on a quiet machine). On Vulkan, shipping the libraries does not change startup.
- A scene whose materials use no stencil gets a depth target without a stencil plane. At 1920×1080 with 4× MSAA that is 33 MB of GPU memory instead of 66 MB. Scenes with screen outlines or stencil passes, and WebGL2, are unchanged.
- Render Prep reuses job order and model lookups. On an M1 Max, a headless 1080p High scene with 300 draws and 5,000 instances went from 2.88 to 1.98 ms per frame (median of five alternating release runs).
- The `shipping` Cargo profile in `amper new` projects uses fat LTO and one codegen unit where it used thin LTO. On one game that cut the Windows executable from 100 MB to 68 MB and CPU time per frame by 5 to 8 percent, for a longer build. The book's desktop export chapter has the TOML for an existing game.
- `amper export --release` builds with the game workspace's `shipping` profile when it defines one, and with `release` otherwise, and prints the profile it used. A game that already has a `shipping` profile gets it on its next export.

### Fixed

- On D3D12 with FXC, the 120-second renderer startup limit restarts after each finished pipeline.
- The desktop client prefers a hardware GPU across enabled backends and starts at Low on a software renderer unless the player has saved a quality choice.

## [0.3.1] - 2026-12-14

Bug fixes for 0.3.0, found by the games moving to 0.3. There are no API, wire
or file format changes. Games pin the `v0.3.1` tag.

### Fixed

- A Windows client no longer sits on a blank window for minutes at startup.
  wgpu keeps no pipeline cache on D3D12, so every launch compiled every shader
  with FXC, and the lit material's fragment shader needed 94 s of FXC time, up
  from 2 s in 0.2.0. On D3D12 it now reaches its indirect light, shadows and
  lights through one call each and compiles in 10 to 17 s, with the same
  pixels. The other backends keep the 0.3.0 call structure for the indirect
  light, which renders faster there, and the same frame cost. See the Windows
  backend change below.
- D3D12 can create the MSAA nearest-colour resolve pipeline again. FXC failed
  the 0.3.0 shader with an internal error, which stopped a D3D12 client on the
  High preset with screen reflections.
- Restored sun shadows and surface detail on High terrain materials that use nine extra textures.
- Reliable events with custom 24-bit ages no longer overflow when they fit in a snapshot.
- `amper_tools` builds for `wasm32-wasip1` again. The script editor's client
  and clipboard crates are native-only, as they were in 0.2.
- The golden test targets (`cargo test -p amper_tools --features golden`) and
  `ci/windows-gpu-check.sh` compile again. Their debug views fixture still
  listed two shadow cascades.

### Changed

- The automatic Windows backend is Vulkan, with D3D12 as the fallback for a
  machine with no Vulkan driver for its GPU. Vulkan starts from the pipeline
  cache. `WGPU_BACKEND=dx12`, or `"backend": "d3d12"` in the settings file,
  selects D3D12. A game that worked around the slow start by forcing Vulkan
  can remove the workaround.
- `ci/fxc-check.sh` fails a shader that takes more than 30 s of FXC CPU time
  and prints the five slowest, so D3D12 compile time is checked on every run.

## [0.3.0] - 2026-12-13

The 0.3 release aims at a complete, production-ready engine and editor. Read
the [release notes](book/src/release-notes-0.3.md) for an overview and follow
the [0.2 to 0.3 migration guide](book/src/migrating-0.2-to-0.3.md) before
upgrading. Games pin the `v0.3.0` tag.

### Release trains since 0.2

| Train | Highlights |
| ---: | --- |
| 62 | Render area: colour and glow parity, spot and point shadows, mesh LOD, GPU particles, occlusion culling, depth of field, motion blur and TAA, sky and aerial perspective, and the WebGPU to WebGL2 browser launcher |
| 63 | Foundation: incremental builds, async shader compile, live shader and asset reload, measured dev-loop budgets and contributor guides |
| 64 | Platform: 2D sprites, cameras, lights and parallax, tilemaps and the TileSet editor, 2D physics with character bodies and one-way platforms, XR and mobile export work |
| 65 | Render follow-ups: one Environment resource, skinned motion vectors, occlusion bakes, subsurface and coat lobes |
| 66 | Editor: profiler and debugger panels, remote inspector, Rhai scripting with breakpoints, the visual shader editor |
| 67 | Runtime: Rapier physics with a character controller and simulate-in-editor, hot-reloadable game code, audio effects, navigation crowds |
| 68 | Reference scenes, editable PBR materials, a benchmark runner and the starter kits |
| 69 | Editor performance at 10,000 entities and XY 2D authoring |
| 70 | Security review and fuzzing: signed update manifests, validated prefab and texture paths, cargo-fuzz targets |
| 71 | The 0.2 to 0.3 migration guide |
| 72–75 | Whole-engine critic round 1 fixes: runtime, foundation, XY artwork, render, platform, XR, iOS and editor |
| 76 | 32-bit network ticks (wire protocol 2) and single-voice audio crossfades |
| 77–78 | Critic round 2 fixes: bounded 2D buffers, wrapped text carets, safe site packaging, render, editor and foundation |
| 79–81 | Critic round 3 fixes: starters export and finish as authored, MultiMesh targets, browser text editing, nested cinematic audio, editor fixes, experimental parent-relative placement |
| 82–83 | Critic round 4 fixes: multiplayer first arrival, skinned palettes, trimmed cinematic audio, editor shortcuts and overlays, browser edit delivery |
| 84 | Final-round blocking fixes: starter panics, dedicated-server handoff, F4 script stepping, render-target instance transforms |

### Added

- A full 2D toolkit: sprites, Camera2D, 2D lights, parallax, nine-patch,
  tilemaps with terrains, a TileSet editor and 2D physics.
- Editor profiler, debugger, remote inspector, Rhai scripting with
  breakpoints and stepping, and a visual shader editor.
- Rapier 3D physics with a character controller and simulate-in-editor.
- Hot reload of game code, shaders and assets.
- Rendering: spot and point shadows, mesh LOD, GPU particles, occlusion
  culling, depth of field, motion blur, TAA, sky and aerial perspective.
- Reference scenes, editable PBR materials, starter kits and a benchmark runner.
- Signed update manifests and fuzzing of every untrusted input format.

### Experimental

- Parent-relative placement (Local) for scene and prefab children is opt-in
  and marked experimental in the editor and the book. Scenes that don't opt in
  keep their 0.2 bytes. Remaining work is tracked in issue #216.

### Breaking changes

Follow the [0.2 to 0.3 migration guide](book/src/migrating-0.2-to-0.3.md)
before repacking assets or publishing updates.

- Add fields to full `Material`, `Model`, `PostProcess`, `DevOverlay` and
  `Manifest` literals. Handle `DebugView::Lod` and `Dock::Workspace`.
  Material texture arrays now have eight entries.
- Use relative prefab links and project-relative material texture paths.
  Instances now inherit missing source children. Exported branches can
  retain links and omit unchanged descendants. Package their dependencies.
- Ship new readers before writing APAK v3 packs. Clear generated LODs
  before editing imported geometry.
- Check reduced-tier bloom and the smaller fragment texture budget.
  Select a browser backend explicitly. Keep authenticated lobby code native.
- Review saved trigger overrides for conflicts between analog and digital inputs.
- Network packets carry the full 32-bit world tick (wire protocol 2). Deploy
  0.3 clients, spectators and servers together.
- Dedicated-server worlds must implement `PartialEq`; handoff rejects lossy
  checkpoints.

### Rollout notes

- If you used the development physics crate with bincode, regenerate
  rollback checkpoints and hashes for Postcard.
- Sign update manifests and verify them with embedded release keys.
  Account tickets keep their wire format with ed25519-dalek 3.

### Known issues

- Non-blocking findings from the final whole-engine review are tracked in
  issue #222. They include light and probe limits, render-path costs,
  editor workflow gaps, starter coverage and export packaging.
- Not yet validated on physical hardware: GPU frame times and pipeline-cache
  savings, Android safe areas, XR headsets, and iOS builds on a Mac.

## [0.2.0] - 2026-12-13

The first public early-access release. The train numbers below follow the
first-parent merges on the engine branch. See the API rename table below
and the [migration guide](book/src/migrating-48-to-52.md) when upgrading.

### Release trains since 0.1

Before the numbered trains, Amper added the client shell, replication,
transport, animation, UI, audio and rendering. Early merges added deferred
asset loads, UI render targets, pose hooks, Vulkan pipeline caching,
WebGL2 texture streaming and heap reports.

| Train | Highlights |
| ---: | --- |
| 1 | Windows builds, render debug views and Steam friends |
| 2 | Instancing counters, cosmetic variants and a Wasm shipping profile |
| 3 | Steam Input, animation budgets and smaller native builds |
| 4 | Updated engine guides |
| 5 | Lower browser memory use for GL uploads, UI and texture streams |
| 6 | Keyboard and wheel menu navigation and display modes |
| 7 | Connection failure reasons and separate announcement and ping audio tracks |
| 8 | Modifier chords and gamepad replay |
| 9 | D3D12 shader checks with FXC |
| 10 | Seat retention for stalled clients and server transport tests |
| 11 | Display confirmation, device loss recovery, audio fixes and peak heap tracking |
| 12 | Continued input during clock lag and bounded keepalives |
| 13 | Text entry and fixes to rendering, loading and networking |
| 14 | Shadow settings and deterministic render tests |
| 15 | Touch input, stuck key fixes and grapheme editing |
| 16 | Pinned CI image and stricter dependency and integration checks |
| 17 | Browser checks and fixes for dependency advisories and CI failures |
| 18 | Visibility culling and required browser and dependency checks |
| 19 | Hidden tab handling, GPU checks and a debug view fix |
| 20 | Per-snapshot size reporting for hosts |
| 21 | Keyframe resend timing and regression coverage |
| 22 | Submission timing, fewer redundant state changes and joint-sized palette uploads |
| 23 | Static world culling before draw preparation and shared instances across views |
| 24 | Browser worker keepalives and preservation of unreadable settings |
| 25 | Bounded startup image decoding, GPU allocator reports and memory hints |
| 26 | Parallel D3D12 pipeline creation |
| 27 | Window sizing, headless UI input and stock mesh primitives |
| 28 | World UI beyond 1,024 calls and key type re-exports |
| 29 | Programmatic particles, billboards, tighter shadows and world UI depth |
| 30 | Shared poses, crowd culling and painted UI skins |
| 31 | Scene growth, GL atlas fixes, dual licensing, starter examples and public API renames |
| 32 | Runtime static worlds, frozen poses, simpler joins and the skinned example |
| 33 | Touch controls, safe areas, suspension, mobile quality, join compatibility and lazy WebGL2 pipelines |
| 34 | Custom audio buses, shrinkable UI, ellipsis and prediction policies |
| 35 | Correct control drop accounting for join prefaces |
| 36 | Android NativeActivity starter and per-instance mesh part masks |
| 37 | Rotation for UI nodes, images and text |
| 38 | UI fills and more reliable WebTransport shutdown under load |
| 39 | UI image masks and world label outlines and shadows |
| 40 | iPhone client builds |
| 41 | iOS starter verified on macOS in CI |
| 42 | Caret placement, clipping and focus fixes for rotated controls |
| 43 | UI prefabs, live editing, graph validation, art export and retargeting |
| 44 | Art workflow, text quality, animation diagnostics and VFX improvements |
| 45 | Character motion, UI widgets, camera effects, audio mixing, streaming and parties |
| 46 | Asset hot reload, art watching, warm captures and animated nine-slice skins |
| 47 | Optional lobby integration, incremental art baking, LOD export and feature tour |
| 48 | Team tint for baked art and browser lobby support |
| 49 | Lobby client recovery and build speed improvements |
| 50 | Replay clips, game feel, animation events, abilities and status effects |
| 51 | Cue tables, two-client online tests and animation event fixes |
| 52 | Editor overlay, image pipeline, shadows and online recovery |
| 53 | HUD editing, volumetric fog and build provenance |
| 54 | Baked lighting, reflections, standalone editor and asset browser |
| 55 | Physically based materials and ground-truth ambient occlusion |
| 56 | Reorganized book and improved reading layout |
| 57 | Scene tree and inspector in the editor |
| 58 | Editor previews and animation tools, terrain, game-defined prediction and settings, APAK assets, self-hosted lobbies and accounts |
| 59 | Live scene viewport, editor improvements, decals and engine independence from game projects |
| 60 | Viewport gizmos, terrain editing and streaming, property animation, asset previews, self-hosting and crate packaging |
| 61 | Resizable editor docks, keyboard navigation, snap settings, animation curves, material editing and browser terrain streaming |

Between trains, browser fullscreen began requiring a user gesture,
mesh slots began rejecting non-finite constants and ground shadows outside
the representable range were skipped.

### Platform, tooling and gameplay details

When constructing an `amper_edit::Entity` by hand, set `detached` to `false` or use
`..Default::default()`. Make Local sets this flag on detached prefab children.
Older scene files load with the flag off.

#### Tools

- `amper art watch <unit-dir>` rebuilds and atomically replaces the unit pack on source edits.
- Unix capture servers reuse a headless client across screenshots. `amper capture request` falls back to a cold render, and `amper capture status` lists active and queued work. Art gameview, portrait and golden renders share the machine limit set by `AMPER_CAPTURE_SLOTS`.

#### Game changes

- Stock and emissive materials use `Look::color` for per-instance team tint on masked `amper art` atlases. Re-export and repack old bakes to mark the coverage channel. Gameview and portraits use the same shader.

- Use `amper_net::lobby::LobbyService` for friends, presence, parties, invitations and match tickets. Run `amper_lobby` to host a guest service.

- Stock materials support per-model rim and Fresnel strengths. Scenes can draw soft ground shadows under units.
- Graph look chains can ease toward and away from targets with an optional half_life.
- Locomotion states can opt into terrain height queries with eased foot IK and pelvis adjustment.
- A tested humanoid graph combines locomotion, a timed attack, additive hit reaction and death.
- Graph states can opt into `root_motion`. Read each update’s displacement and turn with `LayerView::root_motion()`.
- The graph guide shows how to keep direction and speed blends in phase across different stride lengths.
- The retarget proof checks CPU and GPU silhouettes and measures shared clip memory.
- A headless animation test renders two shared clips on two target rigs to an optional SVG contact sheet.
- Load one humanoid clip set for several skeletons with `RetargetSet` and `Anim::register_retargeted`.
- Screens and nodes can animate on push, pop and `Ui::replace`.
- Widget styles can animate a `focused` look alongside hover, press, selection and disabled looks.
- Menus can use wrapping grids, tab panels, momentum scrolling, a scrollbar and a bundled modal dialog.
- Screens can flag small or truncated labels in dev builds and with `amper ui-check`.
- The `ui_gallery` example shows a responsive player, queue and mixer with headless PNG capture.

- Heap scopes now cover direct source reads, sidecars and palette storage. `Snapshot::unscoped()` exposes the existing `other` row.
- After upload, `Assets::release_uploaded_to_path` can free an embedded model source when the same file is available externally.
- With `heap-scopes`, log live bytes by subsystem with `amper_client_core::heap::report()`.
- Themes, screens and widgets can play bank cues automatically on UI events.
- Music supports beat and bar transitions, intensity-controlled stems and bus-driven ducking.
- Sound and bus quotas support stealing policies. Cues can avoid repeats, use occlusion and inherit filtered mix snapshots.
- Run `amper audio-check` to check banks, file formats, peak levels, estimated loudness and unused cues without an audio device.

- Camera helpers add seeded shake, follow, edge scrolling and zoom smoothing.
- Presentation layers can pause or slow animation, VFX and displayed simulation motion independently.
- HUD JSON supports number pops, delayed bar drains and node shake.
- Impact recipes add two-socket ribbons, expanding rings and capped fading decals.
- Closed opaque character materials can add a depth-tested pixel-width rim with `MaterialModule::with_screen_outline`.
- Image and icon nodes can use precomputed MSDF icons through `Ui::register_msdf`.
- World UI can batch health bars and names with distance fading and screen HUD exclusion.

- Call `RenderSetup::warm_pack_pipelines` to compile selected browser materials during loading.
- Use `Assets::stream_pack` to defer distant models, textures and audio until a playable frame presents.
- The browser fixture test compares KTX2 color encodings, pack sizes and CPU fallback pixels.
- Enable `load-profile` to read browser load times with `amper_client::load_profile()`.
- Image and nine-slice nodes can play sprite sheets with looping and ping-pong playback.

- Native debug builds with `dev` can call `cx.watch_assets(dir)?` to reload models, textures,
  clips, animation graphs and VFX recipes. Subscribe to tuning edits with `cx.assets.watch_data(path)?`.

- UI text supports OpenType `features`, ordered theme `font_fallbacks` and a theme `number_style` for floating world numbers.
- Screen text styles can set `text_glow`, `text_shadow.softness` and `text_gradient`.
  The gradient runs from top to bottom on each line.
- `amper art all --changed` skips verified steps and reuses the pack produced during validation.
- Art check and gameview flag lost shader colour by material name. Atlas baking now supports mixed diffuse and emission shaders.
- Art export can bake base colour, team coverage and emission into one atlas material.
- The shared art exporter can generate mesh LODs from triangle targets.
- VFX mesh slots can use `blend: "alpha_over"` to darken the scene. Set `emission_limit` per slot
  to change the emission cap on HDR frames.
- UI themes and styles can set `min_text_px` in logical pixels. Text styles can set `line_height`.
  `Ui::text_metrics` reports the drawn font size, measured and available space, and whether the text was cut short.
- Animation graphs reject a state whose blend tree expands to more than 65,536 points.
  Repeated references count each time. The loader checks the size before allocating the tree.
- `QualityPreset`, `render::Preset` and `DeviceClass` gained a variant each (`Mobile`, `Mobile`, `Touch`) and are now
  `#[non_exhaustive]`, so later tiers and devices don't break games again. A `match` on one of them in a game needs
  a wildcard arm. To stay warning-free on both the old and the new engine, replace one named arm with `_`. For
  example, `Low => 0, High => 2, _ => 1` instead of listing `Medium`.

#### Added

- `RenderSetup::set_film_grain` adds optional film grain after grading on every preset.
  UI and preview targets stay clean.
- `RenderSetup::set_emissive_material` adds a model's packed emission after lighting.
  `amper art gameview` uses it so artists can see glowing parts in the engine.
- `amper art` can run several Blenders at once. Set `AMPER_ART_SLOTS` to choose how many.
  The default load limit is 1.5 times the CPU thread count. `amper art status` shows the
  slots, load and limit.
- `amper art portrait` renders unit portraits and icons from a pack with the engine renderer.
  List them in `art.json` to get PNGs, a labelled sheet and a file list without starting Blender.
- `amper art` finds shared Blender kits on `AMPER_ART_KIT_ROOTS` and records build inputs in
  `provenance.json`. Use `--profile FILE` to give one unit different budgets, colours and clip names.
- `amper art` adds quick draft reviews, JSON summaries and a setup check with `doctor`.
  Units can set a triangle minimum, limits for each detail level, a maximum texture edge
  and a total clip duration limit.
- Games can measure a join from dial through first draw with `client::JoinTiming`.
- Hosts can opt into a first-step keyframe for joining and returning seats.
- Opt-in join progress exposes retry countdowns, host and loading waits, and typed failures.
- Party membership now survives matchmaking, timed ready checks, loading and reconnect. Joining with a short code is optional.

- Added an opt-in online flow with room invites, ready checks and recovery advice.
- Added a two-client loopback example with ordered flow assertions and a headless menu gallery.
- Added themed online menus with ready states, code entry and loader progress.
- Added a two-client loopback example with ordered flow assertions and a headless menu gallery.
  Both players return to their party after the match.
- Party membership survives matchmaking, timed ready checks, loading and reconnect.
  Joining with a short code is optional.
- Online menus include a party bar, invite toast, queue timer, team lobby, ready check,
  player loading bars and reconnect controls.

- `amper retarget` rewrites clips made for one humanoid rig for another, from automatic bone
  mapping or a profile file, refuses a rig with left and right swapped or a bone it cannot tell
  from another (`retarget map --write-profile` still writes the mapping to edit), warns when a
  rig's sides cannot be checked and it faces the other way, and reports limb direction, hand
  twist, foot slide and foot height for each clip. `amper pack --clips` merges the result into the
  target's pack (`docs/retarget.md`).
- Work on a HUD live in development builds: with `InitCx::watch_ui`, saving a screen, fragment, theme or strings
  file rebuilds the screens that read it in place, keeping focus, scroll, text being typed and node references by
  `id`, and a broken save, of a screen or of a theme the UI holds itself, keeps the last good tree and shows the
  error until every file is good again. `Ui::set_inspector` outlines the node under the pointer as drawn and lists
  its file and place in it, the `for` pass or fragment it came through, the screen's size class, rect, rotation,
  clip, mask, resolved style, binds, actions and parents; while it is on, every click is the UI's. Both need the
  `dev` feature.
- Package the Hello, Amper starter for the arm64 iOS simulator or a device with `scripts/ios-app`.
- Set UI letter spacing in reference units for labels and text inputs.
- Repeat atlas images and skins at a configurable scale and composite them with multiply blending.

- UI nodes support clockwise rotation around a configurable pivot, including nested skins, images, text, pointer hits and rotation tweens.

- UI nodes and their descendants can be clipped by a registered image's alpha, including under rotation.
- World UI label styles support SDF outlines and soft shadows in HUD documents and Rust.

- Build debug-signed Android NativeActivity APKs for the `hello_window` starter
  on arm64-v8a and x86_64 with `scripts/android-apk`.
- Resolve named mesh parts at load time and select which parts each skinned or rigid instance
  draws and casts shadows from, including socket attachments and render targets.
- glTF mesh names, with node names as a fallback, remain available from packed models for
  part selection across LODs.
- Games can override prediction correction classification, snap distance and blend duration
  through `Predicted::correction_policy`.
- Animation graphs can supply a `lean_fallback` table for procedural lean presets.
- Motion gate JSON accepts `required_units` for the required roster. Existing
  `complete_heroes` configurations still load.
- UI flex items can opt into `shrink` and use `min_size` and `max_size` to bound their size.
- UI text can opt into `overflow: "clip"` or `overflow: "ellipsis"` to fit the laid-out box.
- `amper art` runs a unit's Blender script through build, export, check, review sheet, critic
  packet, pack and a headless engine render, from one `art.json` per unit
  (`docs/art-pipeline.md`). It writes only into an output folder it made or found empty, runs
  Blender one at a time per machine across users, and stops waiting for a busy machine or
  another run's Blender after 30 minutes.
- **UI prefabs and window-shape layouts.** Fragments take `params` and `args` that fill `{name}`
  placeholders in ids, binds, actions, text and styles, and an instance overrides its root's
  properties. A `for` block stamps nodes at load by a literal count or one the game names with
  `ScreenAssets::set_count`. A screen's `size_classes` restyle or hide nodes per window shape
  and follow resizes and rotations, so one HUD file replaces one per shape. A panel hidden, or
  a screen popped, while the window changes size or class now comes back laid out for the new
  window, its bound sizes and list heights included. In a screen with size classes, `Ui::node`
  and `default_focus` take the copy the class shows of a node written twice; screens without
  them keep the first node with the id. Theme styles can be variations
  through `extends`, which is reserved in every object of a theme: an `extends` that is not a
  `$token` anywhere in a theme now stops screens from loading. Bad arguments, placeholders,
  token cycles and runaway expansion fail the load naming the file and the node (a theme
  error names the screen being loaded), and `Ui::node_origin` reports where a node was
  written.
  Existing screens load unchanged.
- Animation graph states can be `"empty": true`: the layer plays nothing and fades out, so a masked
  layer can play a one-shot and step aside. A graph that uses it needs this engine or later. Load and
  binding errors now name the graph, then the layer, state, transition, blend, mask or rig preset, and
  the one rule that failed or the missing clip, marker or bone. `amper anim-graph` loads a graph against
  a model, prints and binds it, binds the rig presets named with `--lean`, `--springs` and
  `--foot-placement`, and steps a parameter script headless after checking every line. The format,
  with the lean, spring and foot placement presets, is documented in `docs/specs/anim-graph.md`.
- **Game-registered audio buses.** Register named buses with `BusSpec` in Rust or declare them
  in a sound bank. Nested buses inherit their ancestors' gain, ducking and voice limits.
  Existing `Bus` variants, bank names and settings sliders retain their behavior.

- **Multi-touch input.** `Input` tracks every finger by its window id through
  `touches`, `touches_started` and `touches_ended`, with physical and logical
  positions, start position and start time. `gestures` reports taps, long
  presses, drags and pinches each frame, measured in logical pixels against
  `TAP_SLOP`, `DRAG_SLOP`, `TAP_MAX_SECONDS` and `LONG_PRESS_SECONDS`, so a game
  can follow or recognize a touch without hand-rolling thresholds.
- **On-screen touch controls.** `TouchControls` maps buttons, virtual sticks
  (with a radius and dead zone) and drag pads (raw pull) onto existing actions,
  so game code reads them like keys and gamepad sticks. Controls sit in logical
  pixels, optionally anchored to a screen edge, capture the finger that lands in
  them until it lifts, and publish only while their action's context is active.
  `Input::set_touch_mouse_emulation(false)` turns off the first-finger mouse
  emulation that keeps menu UIs working on a phone; a captured finger never
  clicks or reports gestures.
- **`DeviceClass::Touch`** reports the last input as a touch (a second finger, a
  touch on a control, or any finger with mouse emulation off), so prompts can
  switch. The finger that stands in for the mouse still reports `KeyboardMouse`.
- **`Input::set_scale_factor`** keeps logical touch positions and control areas
  current; `ScaleFactorChanged` events feed it, and a headless client sets it
  itself.
- **Safe areas, orientation and small-screen scaling.** `SafeArea { top, right, bottom, left }`
  carries the insets of the usable screen in logical pixels, and every screen now lays out
  inside the rectangle they leave; it is zero on a desktop window. The browser client reads
  the page's CSS `env(safe-area-inset-*)` values when it starts and again on every resize
  (which covers a rotation), and the shipped example pages ask for
  `viewport-fit=cover` so those values exist. `Orientation::{Portrait, Landscape}` derives
  the window's shape from its size, with `Ui::orientation_changed` true on the frame a
  rotation lands. `UiScale::Auto` raises the layout scale on a small, high-density screen so
  a unit is about one logical pixel wide and the layout is never narrower than
  `AUTO_MIN_LOGICAL_WIDTH` (400 units); `MIN_TOUCH_TARGET` names the 44-logical-pixel edge a
  touch control should keep. The default policy, `UiScale::Reference`, is the old behaviour,
  so desktop layouts and goldens are unchanged. `UiCx::safe_area`, `PresentCx::safe_area` and
  `PresentCx::orientation` expose the same values to the game hooks.
- **Suspend and resume.** The window shell handles winit's background lifecycle:
  it drops the window surface, silences the mixer and stops the frame clock, and
  recreates all three on resume without re-running game initialization. A hidden
  browser tab is not a suspend and behaves as before. Games get two additive hooks with empty
  defaults, `Game::suspended(&mut self, cx: &mut ShellCx<'_>)` and
  `Game::resumed(&mut self, cx: &mut ShellCx<'_>)`, to save and restore what the
  host may reclaim. `Audio::set_suspended(bool)` and `Audio::is_suspended()` are
  public for a game that drives the mixer itself; a suspend restores the volumes
  the sliders and `Audio::set_muted` ask for, so a game's mute setting survives.
- **Mobile backends.** The automatic graphics backend now selects Metal on iOS
  and Vulkan with a GL fallback on Android. Desktop Linux, Windows and macOS pick
  exactly what they picked before.
- **A mobile quality tier.** `Preset::Mobile` is a phone and tablet tier with documented
  values: 0.7 render scale, no MSAA, 8-bit colour, one 512-texel shadow cascade out to 20 m,
  four point lights, a 60 m draw distance and a soft 2048-instance budget. A scene still grows
  past the budget; the first submission over it logs once, and `SceneStats::budget`,
  `Scene::set_instance_budget` and `RenderStatus::instance_budget` expose the number. A game
  can select the tier itself, and the client selects it by default on a detected phone or
  tablet: `mobile::is_mobile` decides from a browser's user agent,
  `navigator.userAgentData.mobile`, touch points and screen size, and the native iOS and
  Android targets answer directly. A desktop keeps its presets, uncapped frame rate and far
  plane exactly as before. `RenderSetup::draw_distance` overrides the tier's cull distance,
  `Preset::{is_high, reduced, fallback, draw_distance, instance_budget}` name the tier's
  behaviour, and `RenderSetup::set_shadow_settings` now covers all three presets.
- **A thermal-friendly frame cap.** A phone or tablet starts with a 30 fps cap in display
  settings (`DisplaySettings::frame_cap`, `mobile::MOBILE_FRAME_CAP`), and a desktop still
  starts uncapped. On the web the cap skips `requestAnimationFrame` callbacks (`FramePacer`)
  rather than sleeping, so the page and its input stay responsive; the native shell uses the
  existing limiter.

#### Fixed

- Web builds now start on iPhone Safari even without the Fullscreen API. The canvas waits for
  a user gesture before requesting fullscreen and stays windowed if the browser refuses (#169).

### Starter examples and API details

#### Added

- **Server status and join compatibility.** Servers can publish JSON at
  `/status` over WebTransport and HTTPS, and require an opt-in join preface
  with a protocol number and SHA-256 fingerprint of game rules and data.

- **Lighting and materials.** `Lighting::sun_toward` aims the sun from a direction
  pointing toward it. Custom material fragments can encode linear RGB with the
  shared WGSL `linear_to_display` helper. `primitives::lit_material_shadowed`
  lets stock lit primitives cast shadows.

- **Dual licence.** Amper is now licensed under MIT OR Apache-2.0, with both
  licence files shipped in the repository and in every crate package.
- **Examples.** `hello_window` opens a window and draws a line of text in under
  60 lines. `lit_scene` draws shapes under a shadowing sun and a point light with
  an orbiting camera. `net_game` runs a dedicated server and two clients over the
  real transport. `skinned_character` loads a skinned glTF and blends idle and wave clips.
  Pass `--procedural` to build a figure in Rust. The examples build for the browser too, with an `index.html`
  for the WebGPU and WebGL2 paths.
- **Documentation.** Every crate has a front page describing what it is, where it
  sits in the engine, its main types and its platform notes, and the key types in
  `amper_core`, `amper_net`, `amper_render` and `amper_client` are documented for
  outside readers. The Amper Book (`book/`) covers getting started, a walk
  through `lit_scene`, the frame hooks, deterministic rules and netcode, UI, the
  browser build, a crate reference and the current status.
- **Scene growth.** `Scene::with_capacity` is now a starting reservation:
  `instance()` and `attach_mesh()` grow the scene past it up to a 4M-instance
  safety maximum. `Scene::stats` reports `SceneStats { peak, reserved, dropped }`,
  and the client logs once when a scene first outgrows its reservation.
- **Static worlds after init.** `PresentCx::worlds` (and `Headless`) can `build`,
  `replace` and `drop` static worlds while a game runs. The renderer resolves
  each world once — sorting, per-primitive bounds and one instance upload — and
  each frame only culls it. Worlds keep their ids across a replace, never count
  against the scene's instance capacity, and a dropped id draws nothing and logs
  once.
- **Retained VFX effects.** `spawn_retained` holds an effect on screen until
  `release_retained` or `stop_retained`, surviving pool pressure: an evicted
  retained effect respawns on the first frame with a free slot.
  `update_retained` moves it and updates live parameters, and
  `VfxStats::retained_respawns` counts respawns.
- **VFX handle status.** `Vfx::keep` returns `HandleStatus` (`Live`, `Stale` or
  `Unknown`, generation-checked) instead of silently ignoring an evicted handle.
- **Input action handoff.** Actions declare a handoff policy: `release` (the
  default) or `carry`, where a hold drives the new owner at once across a context
  switch, a rebind or a new platform action set, with no press edge.
- **`amper_update`.** A self-update crate: hash manifest, verified download,
  rename-aside swap with rollback, cleanup and relaunch. `amper_net` serves plain
  HTTPS file routes on the WSS port when configured, using the same certificate
  pin as a match.
- **`amper_accounts`.** Username policy, password authentication with bounded
  hashing work, and remembered sign-in sessions stored in private per-server
  files, shared by clients and servers.
- **Module texture sources.** A module texture with a `TextureSource` drops its
  decoded pixels after its first upload, and `RenderSetup::retained_textures`
  lists the pixels the setup still holds.
- **One-call skinned models.** `InitCx::register_skinned_model` registers a
  code-built skinned model with the animation runtime and the renderer under one
  id, and rejects a model without a skin before either side keeps a copy.
- **Single-clip animation graphs.** `Anim::single_clip_graph` builds a one-state
  graph that loops a clip on the base layer, with no JSON or data file.
- **Rig seek.** `RigMut::set_time` samples every animation layer at a clip time
  on the next update instead of advancing the clock, then lets playback
  continue, so a tool or screenshot can pose a rig at an exact moment.
- **Skinned vertex constructors.** `Vertex::new` packs a position, normal, UV,
  joint indices and weights exactly as the glTF importer does, and
  `Vertex::with_tangent` adds an explicit tangent with bitangent handedness.
- **Derived inverse binds.** `Skin::inverse_binds_from_bones` builds each joint's
  inverse bind matrix from the bones' rest pose, walking the parent chain in
  parent-before-child order.
- **Joint from a bind pose.** `Joint::from_bind_pose` makes one joint whose
  inverse bind inverts a bone's model-space bind transform.
- **Spheres at any radius.** `primitives::sphere_radius` builds a smooth sphere
  of a given radius, resting on the ground; `primitives::sphere` is the same mesh
  at radius 0.5.
- **Join ergonomics.** `amper_net::client::Join` runs a host-assigned seat over
  the reliable control stream (`Join`, `Welcome { seat }`, `Ready`) and hands
  the connection to the session with everything that arrived in between, aged;
  `MatchLink::join` does the same for a windowed client in one call.
  `amper_net::server::SeatHost` answers those joins: it holds a free seat per
  connection, queues the `Welcome` for after the transport poll, closes the
  ones it refuses or replaces, and names the seat a close frees.
  `ServerMatch::free_seat` is the engine's free-seat query. A game with no
  effects, events, presses or requests names `()` for them: `Wire`, `Delta`,
  `EventWire` and `Entity` are implemented for the unit type.
  `ConnectConfig::with_dev_certificate` reads a dev server's `/cert-hash` pin,
  and `ControlPolicy::without_chat` builds a policy for a game with no chat.

#### Changed

- **Public API renames.** Old names keep deprecated aliases where the release
  could do so; the wire formats and recipe strings still accept the old values.

  | Old | New |
  | --- | --- |
  | `MaterialModule::textures: Vec<Texture>` | `Vec<ModuleTexture>` (`texture.into()`) |
  | `Look.team` | `Look.color` |
  | `Bar.shield` | `Bar.overlay` |
  | `PlateLayout` | `BarLayout` (deprecated alias kept) |
  | `Priority::Cast` | `Priority::Minor` (deprecated const kept) |
  | `Priority::Contact` | `Priority::Major` (deprecated const kept) |
  | `Priority::Ultimate` | `Priority::Critical` (deprecated const kept) |
  | `Order::Signature` | `Order::Default` (deprecated const kept) |
  | `Order::GameplayTelegraph` | `Order::Overlay` (deprecated const kept) |
  | `Anchor::Unit` | `Anchor::RigBody` |
  | `SpawnParams.team` | `SpawnParams.tint` |
  | recipe colour `team` | recipe colour `tint` |
  | `CursorReticle::CanCast` | `CursorReticle::Active` (deprecated const kept) |
  | `CursorReticle::OutOfRange` | `CursorReticle::Disabled` (deprecated const kept) |
  | `CursorImages { can_cast, out_of_range }` | `CursorImages { active, disabled }` |
  | feature `practice-window-only` | feature `example-window-only` |
  | `Z_CLIENT_SCREENSHOTS` | `AMPER_CLIENT_SCREENSHOTS` (old name a deprecated fallback) |

- **Neutral engine vocabulary.** Names that came from one game are gone from the
  engine: `amper_accounts` reserves no brand by default (`NamePolicy` lets a game
  add its own reserved names), `amper_update` region docs and tests are generic,
  and the built-in UI marker style is a pin (`DEFAULT_MARKER`; "ping" still finds
  it). `DEFAULT_BAR_SIZE` is public.
- **Browser warm-up is batched.** The WebGL renderer creates and warms material
  pipelines in steps behind the warm gate and draws them in one submission, so a
  software GPU no longer blocks the page's main thread for tens of seconds. The
  canvas reports progress through `data-amper-progress`.
- **Faster sRGB mip downsampling.** Mip generation looks up sRGB-to-linear for
  8-bit samples instead of calling `powf` per channel; output is bit-identical.
- **Zero-speed pose holds.** A `Play` with `speed: 0.0` (including `-0.0`) now
  holds its clip at `start` instead of playing it: the layer keeps sampling that
  pose and never advances, finishes or emits a later marker, so a game can freeze
  a pose without a near-zero speed. Negative and non-finite speeds still play at
  1x.

- **Crates.** `amper_tools` (the verification kit and `amper` CLI) reads fixtures
  from this repository and is not published; use it from a checkout.

#### Fixed

- Keep the IME candidate window at the caret in rotated UI text fields.
- Allow UI controls rotated into the viewport to receive focus.
- Reject non-finite pixel lengths in HUD box dimensions.
- Clip rotated UI text and selection highlights at the turned text box edges.

- Native WebTransport clients preserve server close codes when the session close
  arrives late after a stream failure.
- Native match clients preserve server close codes during compatibility refusal
  and shutdown, with bounded close exchanges on WebTransport and WebSocket.
- **GL UI images.** On the GL backend a UI image atlas with one page sampled
  whatever array was bound on its texture unit (often the glyph atlas). The
  image atlas now allocates at least two layers on GL, with no change to the
  logical page count.
- **Held surface texture at shutdown.** The held `SurfaceTexture` is released
  before the surface, so closing a window no longer panics inside wgpu-hal.
- **Browser WebTransport keyframe streams.** Both clients share the same
  `KEYFRAME_STREAMS` cap and hold back further streams instead of closing the
  session with code 3 when a stalled or hidden tab falls behind.
- **Updater file permissions.** A replaced file keeps its permissions, so an
  executable stays executable after an update.

## [0.1.0]

Internal releases; not published.
