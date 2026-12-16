# Headless motion course

Supply the game's exported GLBs and animation sidecars, a course graph, and
the clip to play on its `upper` layer during hit-stop. The graph provides the
course controls and the sidecar names each rig's feet and toes.

```sh
amper motion --gate --assets "$UNITS" --graph "$COURSE_GRAPH" \
  --upper-clip "$UPPER_CLIP" --procedural-motion "$FOOT_PRESETS" \
  --out .scratch/motion
```

`--upper-clip` accepts a literal name or a template containing `{unit}`.
The course uses the sidecar's loop cycle speed for each unit. Use
`--cycle-clip` (also accepts `{unit}`) when a sidecar has several cycle speeds.
`--gates` selects the game's roster and thresholds. Set `required_units` to
the unit names that must be measured. Existing files can still use
`complete_heroes`. The default gates require the stand-in unit listed in
`gates.json`. Local runs can skip missing units with
`--allow-missing`; CI ignores the flag.

## The engine's own gate

`amper motion --gate --stand-in` needs no export. It runs the course on a unit
built in code (`crates/amper_tools/src/motion/stand_in.rs`) with the
`stand-in.json` graph and the thresholds in `stand-in-gates.json`. The
`stand_in_motion_gate_passes` test runs it on every train. It holds what the
engine owns: identical traces between runs, no allocation in the frame, no
root freeze, jump or doubled step through hit-stop, the drawn tick rate,
the dash and catch-up ratios and the pose-step limits. The unit is five
bones with no legs and one stride clip, so its feet ride with the body at
about 100% slip. `stand-in-gates.json` is `gates.json` with the slip limit
raised to 110%, which only catches a change. Slip on real locomotion is a
game gate.

CI can run the motion gate with `AMPER_MOTION_ASSETS`, `AMPER_MOTION_GRAPH`,
`AMPER_MOTION_UPPER_CLIP`, and `AMPER_MOTION_GATES`. The optional inputs are
`AMPER_MOTION_CYCLE_CLIP`, `AMPER_MOTION_PRESETS`, and
`AMPER_MOTION_BENCHMARK_UNIT`.

With `--out`, each unit has fixed 144 Hz traces at the top level and
subdirectories for the other fixed-rate and jitter/stall profiles.
