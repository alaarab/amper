# Client input

Load action data with `Input::load_actions` and cache the IDs returned by
`Input::action` and `Input::context`. Contexts default to active with priority
zero. When contexts share a control, the active context with the highest
priority receives it. Equal priorities use file order.

```json
{
  "deadzones": {
    "left_stick": {"inner": 0.15, "outer": 0.95}
  },
  "contexts": {
    "match": {
      "priority": 0,
      "actions": {
        "move": {"kind": "axis2", "bindings": [
          {"device": "keyboard_mouse", "control": "KeyW:-y"},
          {"device": "gamepad", "control": "LeftStick"}
        ]},
        "throttle": {"kind": "axis1", "bindings": [
          {"device": "gamepad", "control": "RightTriggerAxis"}
        ]}
      }
    }
  }
}
```

Use physical winit key names, `MouseLeft`, `MouseRight`, `MouseMiddle`,
`MouseBack`, `MouseForward`, or `MouseOther` followed by the button number.
Gamepad bindings use gilrs names such as `South` and `RightTrigger2`.
`LeftTriggerAxis` and `RightTriggerAxis` give analog travel. Both stick axes
use positive Y down, matching the keyboard directions in the practice demo.
The browser tracks the first connected standard-mapped controller. The native
backend reads gilrs devices, including controllers configured through Steam.

A control held when it changes owner (a context switch, a rebind, a new Steam
Input action set) waits for release under its new owner. An action with
`"handoff": "carry"` takes the hold at once instead, with no press edge: use it
for movement and other actions that read the held state, so a key held through
a menu closing moves on the first frame. `set_handoff` sets it from code.

Replace, append, or remove a slot with `rebind` and `unbind`. A physical control
can only have one owner within a context. Use `save_settings` and
`load_settings` with the shell's settings store. Their serializable
`BindingSettings` value contains complete slot lists for changed actions and
optional deadzones. Load after loading the action data. `reset_defaults`
restores the defaults from the action data.

Feed winit events through `queue_window_event`, poll gamepads, and call
`sample` once per frame. Optionally call `prepare_gamepads` during startup to
move discovery out of the first frame. Use `state` for frame actions and
`tick_latch().consume()` once per predicted tick. The returned tick snapshot
includes held and axis values. A tick can contain both press and release edges.
Browser gamepad input is sampled by the Gamepad API and can only latch
transitions observed in its snapshots.

After projecting the cursor with the previous camera, call `set_cursor_ground`.
Keep a `CursorPresenter` per window and pass its `apply` method precreated
`CursorImages` and `input.cursor_state(is_fullscreen, lock_in_match)`. Cursor
confinement uses the winit backend's confined mode where available. Call
`set_gameplay_suspended(platform.overlay_active())` after platform polling and
before input sampling. The overlay releases held actions, stops collecting
gameplay input, and shows the cursor. Keep rendering and ticking while the
overlay is active, using neutral gameplay commands.

## Touch

Every finger is tracked by its window id. `Input::touches` reads the fingers
down now, in physical and logical pixels with their start position and time;
`touches_started` and `touches_ended` list the frame's edges. `Input::gestures`
reports `Tap`, `LongPress`, `Drag` and `Pinch` each frame, measured in logical
pixels against `TAP_SLOP`, `DRAG_SLOP`, `TAP_MAX_SECONDS` and
`LONG_PRESS_SECONDS`. The window's scale factor keeps logical positions current;
a headless or scripted client calls `set_scale_factor`.

By default the first finger no control captured emulates the mouse pointer and
the left button, so keyboard-and-mouse UI keeps working on a phone. Turn it off
with `set_touch_mouse_emulation(false)` once the game handles touches itself.

`TouchControls` maps on-screen controls onto existing actions. Add buttons,
virtual sticks and drag pads in logical pixels, anchor them to a screen edge
with `ControlArea::circle_at(ControlAnchor::Edge { … })` and `set_screen`, then
install the set with `set_touch_controls`. A finger that goes down inside a
control is captured by it until it lifts; a captured finger does not also click
and reports no gestures. Control values reach the action map like a key or a
gamepad, so `state().held` and `state().axis` read them, and `state(id)` exposes
the raw logical-pixel travel of a stick or drag pad. A control only drives an
action while its context is active, and captures no new finger while it is off,
so a menu over the controls gets its taps. For a dialog in the same context,
remove the controls with `set_touch_controls(None)` or switch the context off.

