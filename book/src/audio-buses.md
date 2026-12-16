# Mix audio buses

1. Open a scene with `amper editor examples/editor/project.json studio.json`.
   Choose **Audio** beside **Assets**. Select a strip by its name.
   **Test tone** cycles through audio files under the project folder.
   The file picker scans up to five folders deep and lists up to 128 clips.
   Use **Loop** before **Listen** to repeat a sound. Use **Stop** to finish.
2. Click **Listen** to play a short tone on that bus. Watch the left and right
   peak meters. Drag the fader to change decibels. Click the value to reset it.
   **S** solos a bus and its children. **M** mutes it. **Bypass** bypasses the chain.
3. Choose **+ Effect** on a strip. Pick an effect below the strips.
   Select its name to edit it. Drag across a parameter to change it.
   **Wet** blends the processed signal with the original. Start near 0.3 for
   delay or reverb. Set it to 1 for a fully processed signal.
4. Use **Up** and **Down** to change the processing order. For example, put
   distortion before a low pass to soften the extra harmonics. Click **On**
   to disable one effect. **Undo** and **Redo** step through edits.
5. Click **+ Bus** to append a bus. Click its selected name to rename it. Press Enter.
   Only custom strips can be renamed or deleted. Update bank references too.
   Click the send below the fader to cycle
   through buses to its left. This keeps feedback loops out of the graph.
   The master strip feeds the device.
6. Click **Save**. The editor writes `audio-buses.json` beside the project file.
   **Copy** saves the current mix as a numbered layout. **Layout** cycles
   through saved mixes. Copy switches to the new file. Save or undo your edits before clicking **Reload** to read the file again. If a file is malformed, repair it and reload.
   Commit the chosen file with the project. Load it before the sound bank. Keep the
   built-in strips first and use the strip names in the bank.

```rust,ignore
let mut audio = amper_audio::Audio::default();
audio.enable_output()?;
let bytes = std::fs::read("audio-buses.json")?;
let layout: amper_audio::BusLayout = serde_json::from_slice(&bytes)?;
audio.apply_layout(&layout)?;
audio.load_bank(&amper_client_core::DataPath::new("sounds.json"))?;
```

7. For a moving sound, set the defaults before playing it. Update its position
   before each spatial update. Use metres and pass the real frame delta.
   A rig emitter follows its root automatically. Use `set_occlusion` to
   return a transmission between zero and one from a listener-to-source ray.

```rust,ignore
use amper_audio::{AudioArea, DistanceModel, Emit};
let sound = audio.sound("engine").unwrap();
audio.spatial_defaults(DistanceModel::InverseSquare, true);
let voice = audio.play_loop(sound, Emit::World(position), &Default::default()).unwrap();
// Repeat these two calls each frame. Set time.real_dt in seconds.
audio.move_source(voice, next_position);
audio.update(time, listener_position, &[]);
```

8. For a room, add reverb to a bus called `bus1`. Set the effect fully wet.
   Select an object at the room centre. With the reverb strip selected,
   click **Area**, then **+ Area**. Drag X, Y and Z to move the centre.
   W, H and D set the box dimensions in metres. Mix sets the send amount.
   In Area mode, **Listen** places the listener and sound at the centre.
   It splits dry master audio to the selected return. Solo the return to
   check its output. Choose a separate strip for the return.
   Rank sets priority. Click the box number to cycle through areas.
   Save the layout to load its boxes with the mix.
   You can also replace the boxes in code.
   The highest priority wins. An amount of 1 replaces the normal bus.

```rust,ignore
audio.set_audio_areas(vec![AudioArea {
    min: room_min,
    max: room_max,
    priority: 1,
    bus: audio.bus("bus1").unwrap(),
    amount: 0.35,
}])?;
```

9. Watch the master peak as you tune the mix. Zero dB is full scale.
   Reduce strip gains if the meter reaches red. The master safety limiter
   follows these meters. A strip sends its processed output to the strip
   named below its fader. A soloed strip keeps its route to master open.
   An area splits the source before its inserts. Source mute and fader
   apply to the room feed. Keep room returns separate from the dry signal.
   The layout controls bus ancestry for quotas and bank declarations.
   Use matching parents in the bank. Live games keep stable bus handles.
   Restart the mixer after deleting or renaming a registered bus.

10. On the web, prefetch the layout, bank and clips as bytes. Deserialize
    the layout as above. Pass the bank to `load_bank_with` with a callback
    that returns the prefetched clip for each path. Keep calling
    `begin_frame` and unlock again from a gesture if playback is suspended.

The browser uses the same Rust processors through Web Audio. Call
`audio.unlock()?` in a user gesture. Apply layout changes on the game thread.
The renderer swaps graphs at the next block boundary.
