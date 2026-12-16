# Cut a cinematic

1. Open a scene in the desktop editor. Use F8 to key any properties you want to animate. Close F8.
2. Press F9. A new sequence starts with two moving cameras, a subtitle and a copy of each F8 track. Later F8 edits leave the copy alone.
3. Drag the time ruler. Step with Left and Right. Use Space to play or pause. Press Escape to cancel a drag. Watch the shaded shot in the viewport. Click Camera to navigate freely with a depth-tested composition inset. Select a shot and frame the scene. Click Set start or Set end to store that view.
4. Drag a clip by its center. Drag its end to shorten it. Trimming the start advances the source offset. Pull the edge back to reveal trimmed material. All edits snap to frames.
5. Put two shots end to end for a cut. Overlap them for a linear dissolve between camera poses. Keep both ends in order. A third overlapping clip rolls the edit back.
6. Click Play or Skip. Scroll over the tracks to see more rows. Scroll on the ruler to zoom. Drag the bar below the tracks to pan. Press F9 to close or F8 to switch to tracks. If you have changes, press S to save, D to discard or Escape to cancel. The original scene stays unchanged.

## Build a track

1. Click **+ Track**. Pick a type. Type its value and press Enter. Camera uses the current editor view. For a property, type the F8 track number starting at 1. For a nested sequence, type a sibling file name without `.sequence.json`. The editor copies the child into this clip.
2. Choose Duration or FPS in the same panel to change the sequence length in ticks or its playback rate. Changing FPS keeps the existing tick numbers.
3. Select a clip. Use Insert to place another clip at the ruler position. Edit replaces the content. Scrub inside a clip and click Split to keep both halves. Duplicate puts a copy after the original. Leave room for it before the end.
4. For an animation, enter a node path, a space and a clip name from its model. For audio, enter a sibling bank and sound such as `music.json#theme`. Play shows crossed signals and events in the footer. Scrubbing is silent.
5. Use the shaded view to check animation timing. Overlapping character clips blend in local bone space. Resuming sound uses the clip offset and current time. The inset uses static mesh geometry. Check materials and animated characters in the shaded viewport.

## Add tracks in text

1. Close F9. Open the scene's sibling file ending in `.sequence.json`. Times use the file's `fps`. A clip includes its start and excludes its end.
2. Append rows to `tracks`. Each inner array is one track. For example, these rows start music, pose an actor and send a signal. Use names your game binds. Keep all clips inside `duration`.

```json
[
  [{"start":0,"length":90,"content":{"Audio":"music.json#intro"}}],
  [{"start":0,"length":90,"content":{"Animation":{"entity":"actor","clip":"wave"}}}],
  [{"start":30,"length":1,"content":{"Signal":"ready"}}]
]
```

3. Use `{"Event":"bell"}` for an event, `{"Subtitle":"Welcome"}` for a caption or `{"Activation":["lamp",false]}` to hide a node. For `Nested`, supply a complete child sequence with the same frame rate. The child must cover the requested source range.
4. Edit camera `from` and `to` arrays in target X, Y, Z, distance, yaw and pitch order. Angles use radians. The move takes `span` frames. Open F9 again to preview the changes.

## Play in a game

1. Deserialize the JSON into `amper_anim::sequence::Sequence`. Call `validate()` before use.
2. Create a default `Player` and call `play()`. For multiplayer, advance by the same integer ticks on each peer. For a real-time clock, accumulate seconds times fps and carry the fractional remainder.
3. Call `advance(&sequence, ticks)`. Apply the returned camera, properties, activation states and subtitles. Restore base values when a binding leaves the frame.
4. Bind each media entry to your mixer or rig. Use its local tick divided by fps for seconds and its weight for gain. Use `Media::pose` for a single rig layer. For animation overlaps call `SequencePose::sample` and apply the result in your pose hook. Stop voices when clips leave the frame. Audio and rig playback require game bindings.
5. Dispatch cues in returned order. Use `sounds` to catch short audio starts even when an update spans the entire clip. Use the [visible sound window](sequence-audio.md) for each crossed clip. Stop active voices when you skip. Use `pause()` to hold, `seek(tick)` to reposition silently or `skip(&sequence)` to hold the last visible pose without firing skipped cues. Use a fresh player to replay from the first cue.

## Check a nested audio fade

1. Put a sound at frame zero of a child sequence.
2. Overlap the child with the previous nested clip by four frames.
3. Play from before the overlap. The incoming sound starts silent and reaches full gain over four frames. If an update skips a whole short clip, you still hear it once.
