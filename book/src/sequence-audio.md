# Keep sounds in time during a hitch

On the web, `play_at` and `play_window` decode a deferred cue immediately if
its turn has yet to come. Unlock audio before starting the timeline.

1. Put a ten-tick sound at the start of a child sequence. Place the child at tick 10. Set its offset to 4 and its length to 3.
2. Advance the parent from tick 9 to tick 14 with `Player::advance`. Look in `Frame::sounds`. The sound starts at tick 10 with source offset 4 and duration 3. Queue it once even though the playhead has passed its end.
3. Try advancing to tick 10 instead. Call `Sequence::sounds_at(10)` for sounds still playing. At tick 11 the same call gives offset 5 and duration 2. Use this remaining window when starting from a seek. Keep a handle for each active clip so you start it only once.
4. For either path, divide the offset and duration by the sequence frame rate to fill `CueWindow` in seconds. Start with the other fields at their defaults.
5. For each entry in `SoundStart::dissolves`, append a `CueFade` to `CueWindow::fades`. Divide `start` and `length` by the frame rate to get `start` and `duration`. Copy `incoming`. Keep negative starts so fades resume at the right level.
6. Call `Audio::play_window` with weight 1. Leave the voice gain alone. The mixer multiplies the fades and stops at the trim even when the next frame arrives late.
7. Check the result with a two-tick sound at the start of an eight-tick incoming dissolve. At 120 fps, the gain should reach one eighth after one tick. After two ticks the output should be silent.
