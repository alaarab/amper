use amper_client_core::{DataPath, FrameTime, glam::Vec2};
use amper_input::{
    ActionEdges, Binding, BindingSettings, BindingWarning, Conflict, DeadZone, DeadZones,
    DeviceClass, Handoff, Input, PadControl, PadEvent, PadId, PadSide, PadSnapshot,
};
use winit::{
    dpi::PhysicalPosition,
    event::{MouseScrollDelta, WindowEvent},
    keyboard::KeyCode,
};

fn mapped() -> Input {
    let mut input = Input::default();
    input
        .load_actions(&DataPath::from_bytes(
            "input.json",
            br#"{
                "contexts": {
                    "match": {
                        "actions": {
                            "move": {"kind":"axis2","bindings":[
                                {"device":"keyboard_mouse","control":"KeyW:-y"},
                                {"device":"keyboard_mouse","control":"KeyD:+x"}
                            ]},
                            "dash": {"kind":"button","bindings":[
                                {"device":"keyboard_mouse","control":"KeyE"},
                                {"device":"keyboard_mouse","control":"Space"}
                            ]}
                        }
                    },
                    "menu": {
                        "priority": 10,
                        "active": false,
                        "actions": {
                            "up": {"kind":"button","bindings":[
                                {"device":"keyboard_mouse","control":"KeyW"}
                            ]}
                        }
                    }
                }
            }"#
            .as_slice(),
            0,
        ))
        .unwrap();
    input
}

fn key(control: &str) -> Binding {
    Binding {
        device: DeviceClass::KeyboardMouse,
        control: control.into(),
    }
}

fn tabs() -> Input {
    let mut input = Input::default();
    input
        .load_actions(&DataPath::from_bytes(
            "tabs.json",
            br#"{"contexts":{
                "game":{"actions":{
                    "scoreboard":{"kind":"button","bindings":[
                        {"device":"keyboard_mouse","control":"Shift+KeyQ"}
                    ]},
                    "chat":{"kind":"button","bindings":[
                        {"device":"keyboard_mouse","control":"Control+Tab"}
                    ]}
                }},
                "menu":{"priority":10,"actions":{
                    "next":{"kind":"button","bindings":[{"device":"keyboard_mouse","control":"Tab"}]},
                    "prev":{"kind":"button","bindings":[
                        {"device":"keyboard_mouse","control":"Shift+Tab"}
                    ]}
                }}
            }}"#
            .as_slice(),
            0,
        ))
        .unwrap();
    input
}

/// Feed key transitions, sample a frame, and return each action's (pressed, released).
fn frame<const N: usize>(
    input: &mut Input,
    keys: &[(KeyCode, bool)],
    actions: [&str; N],
) -> [(u32, u32); N] {
    for &(key, held) in keys {
        input.queue_key(key, held);
    }
    input.sample(FrameTime::default());
    actions.map(|name| {
        let edges = input.state().get(input.action(name)).edges;
        (edges.pressed, edges.released)
    })
}

#[test]
fn tab_and_shift_tab_reach_separate_actions_in_every_press_order() {
    use KeyCode::{ShiftLeft, ShiftRight, Tab};
    let mut input = tabs();
    let tabs = ["next", "prev"];
    let none = [(0, 0); 2];

    // Shift first: only the chord fires, and the plain binding stays quiet.
    let shifted = [(ShiftLeft, true), (Tab, true)];
    assert_eq!(frame(&mut input, &shifted, tabs), [(0, 0), (1, 0)]);
    assert_eq!(frame(&mut input, &[(Tab, false)], tabs), [(0, 0), (0, 1)]);
    assert_eq!(frame(&mut input, &[(ShiftLeft, false)], tabs), none);

    // Tab first: Shift arriving later does not hand the key-down to the chord.
    assert_eq!(frame(&mut input, &[(Tab, true)], tabs), [(1, 0), (0, 0)]);
    assert_eq!(frame(&mut input, &[(ShiftRight, true)], tabs), none);
    assert_eq!(frame(&mut input, &[(Tab, false)], tabs), [(0, 1), (0, 0)]);
    assert_eq!(frame(&mut input, &[(ShiftRight, false)], tabs), none);
    input.tick_latch().consume();

    // Modifier released first: one release edge, and no phantom plain press until Tab
    // goes down again.
    let shifted = [(ShiftRight, true), (Tab, true)];
    assert_eq!(frame(&mut input, &shifted, tabs), [(0, 0), (1, 0)]);
    assert_eq!(
        frame(&mut input, &[(ShiftRight, false)], tabs),
        [(0, 0), (0, 1)]
    );
    assert_eq!(frame(&mut input, &[(Tab, false)], tabs), none);
    let tick = input.tick_latch().consume();
    assert_eq!(tick.get(input.action("next")), ActionEdges::default());
    assert_eq!(
        tick.get(input.action("prev")),
        ActionEdges {
            pressed: 1,
            released: 1
        }
    );
    assert_eq!(frame(&mut input, &[(Tab, true)], tabs), [(1, 0), (0, 0)]);
    assert_eq!(frame(&mut input, &[(Tab, false)], tabs), [(0, 1), (0, 0)]);

    // Either Shift key holds the modifier until both are up.
    let both = [(ShiftLeft, true), (ShiftRight, true), (Tab, true)];
    assert_eq!(frame(&mut input, &both, tabs), [(0, 0), (1, 0)]);
    assert_eq!(frame(&mut input, &[(ShiftLeft, false)], tabs), none);
    assert_eq!(
        frame(&mut input, &[(ShiftRight, false)], tabs),
        [(0, 0), (0, 1)]
    );

    // Losing focus forgets held modifiers.
    input.queue_key(ShiftLeft, true);
    input.set_focused(false);
    input.set_focused(true);
    assert_eq!(frame(&mut input, &[(Tab, true)], tabs), [(1, 0), (0, 0)]);
}

#[test]
fn plain_bindings_ignore_modifiers_and_chords_need_all_of_theirs() {
    use KeyCode::{ControlLeft, KeyQ, ShiftLeft, Space};
    let mut input = mapped();
    let dash = ["dash"];
    assert_eq!(
        frame(&mut input, &[(ShiftLeft, true), (Space, true)], dash),
        [(1, 0)]
    );
    assert_eq!(frame(&mut input, &[(Space, false)], dash), [(0, 1)]);

    let mut input = tabs();
    let scoreboard = ["scoreboard"];
    assert_eq!(frame(&mut input, &[(KeyQ, true)], scoreboard), [(0, 0)]);
    assert_eq!(frame(&mut input, &[(KeyQ, false)], scoreboard), [(0, 0)]);
    let held = [(ControlLeft, true), (ShiftLeft, true), (KeyQ, true)];
    assert_eq!(frame(&mut input, &held, scoreboard), [(1, 0)]);
}

#[test]
fn a_context_that_binds_a_key_claims_it_with_every_modifier() {
    use KeyCode::{ControlLeft, Tab};
    let mut input = tabs();
    let actions = ["next", "chat"];
    let control_tab = [(ControlLeft, true), (Tab, true)];
    assert_eq!(frame(&mut input, &control_tab, actions), [(1, 0), (0, 0)]);
    input.queue_key(Tab, false);

    input.set_context(input.context("menu").unwrap(), false);
    assert_eq!(frame(&mut input, &[(Tab, true)], actions), [(0, 1), (1, 0)]);
}

#[test]
fn a_higher_priority_context_claims_only_overlapping_controls() {
    let mut input = mapped();
    let movement = input.action("move");
    let up = input.action("up");
    let menu = input.context("menu").unwrap();

    input.queue_key(KeyCode::KeyW, true);
    input.queue_key(KeyCode::KeyD, true);
    input.sample(FrameTime::default());
    assert!(
        input
            .state()
            .axis(movement)
            .abs_diff_eq(Vec2::new(1.0, -1.0).normalize(), 1e-6)
    );
    assert!(!input.state().held(up));

    input.set_context(menu, true);
    input.sample(FrameTime::default());
    assert_eq!(input.state().axis(movement), Vec2::X);
    assert_eq!(input.state().axis(up), Vec2::ZERO);
    assert_eq!(input.state().pressed(up), 0);
    assert_eq!(input.tick_latch().consume().get(up), ActionEdges::default());

    input.queue_key(KeyCode::KeyW, true); // Key repeat does not release the latch.
    input.sample(FrameTime::default());
    assert_eq!(input.state().pressed(up), 0);

    input.queue_key(KeyCode::KeyW, false);
    input.queue_key(KeyCode::KeyW, true);
    input.sample(FrameTime::default());
    assert_eq!(input.state().pressed(up), 1);

    input.set_context(menu, false);
    input.queue_key(KeyCode::KeyD, false);
    input.sample(FrameTime::default());
    assert_eq!(input.state().released(up), 1);
    assert_eq!(input.state().released(movement), 1);
    let tick = input.tick_latch().consume();
    assert_eq!(
        tick.get(up),
        ActionEdges {
            pressed: 1,
            released: 1
        }
    );
    assert_eq!(input.state().axis(movement), Vec2::ZERO);
    input.queue_key(KeyCode::KeyW, false);
    input.queue_key(KeyCode::KeyW, true);
    input.sample(FrameTime::default());
    assert_eq!(input.state().axis(movement), Vec2::NEG_Y);
    assert_eq!(input.state().pressed(movement), 1);
}

#[test]
fn rebind_detects_physical_conflicts_and_round_trips_overrides() {
    let mut input = mapped();
    let movement = input.action("move");
    let dash = input.action("dash");
    assert_eq!(
        input.rebind(movement, 0, key("KeyE:-y")),
        Err(Conflict::AlreadyBound(dash))
    );
    assert_eq!(
        input.rebind(dash, 0, key("KeyW")),
        Err(Conflict::AlreadyBound(movement))
    );
    assert_eq!(
        input.rebind(dash, 0, key("Space")),
        Err(Conflict::AlreadyBound(dash))
    );
    assert!(matches!(
        input.rebind(dash, 0, key("NotAKey")),
        Err(Conflict::InvalidBinding(_))
    ));
    let shifted_pad = Binding {
        device: DeviceClass::Gamepad,
        control: "Shift+South".into(),
    };
    for binding in [
        shifted_pad,
        key("Shift+Shift+KeyW"),
        key("shift+KeyW"),
        key("+KeyW"),
        key("Shift+"),
    ] {
        assert!(matches!(
            input.rebind(dash, 0, binding),
            Err(Conflict::InvalidBinding(_))
        ));
    }
    assert_eq!(input.bindings(dash).unwrap(), [key("KeyE"), key("Space")]);

    input.rebind(dash, 1, key("KeyQ")).unwrap();
    input.unbind(dash, 0).unwrap();
    // A different modifier set on the same key is a distinct control; the same set, in
    // any order, is not.
    input.rebind(dash, 1, key("Shift+KeyW")).unwrap();
    assert_eq!(
        input.rebind(movement, 0, key("Shift+KeyW:-y")),
        Err(Conflict::AlreadyBound(dash))
    );
    input
        .rebind(movement, 0, key("Control+Shift+KeyW:-y"))
        .unwrap();
    assert_eq!(
        input.rebind(dash, 2, key("Shift+Control+KeyW")),
        Err(Conflict::AlreadyBound(movement))
    );
    input.rebind(movement, 0, key("KeyW:-y")).unwrap();
    let mut stored = None;
    input
        .save_settings(|settings| {
            stored = Some(settings.clone());
            Ok(())
        })
        .unwrap();
    input.reset_defaults();
    assert_eq!(input.bindings(dash).unwrap(), [key("KeyE"), key("Space")]);

    let mut reopened = mapped();
    assert_eq!(reopened.load_settings(|| Ok(stored)).unwrap(), []);
    assert_eq!(
        reopened.bindings(dash).unwrap(),
        [key("KeyQ"), key("Shift+KeyW")]
    );
    let dash_move = ["dash", "move"];
    assert_eq!(
        frame(&mut reopened, &[(KeyCode::Space, true)], dash_move),
        [(0, 0); 2]
    );
    assert_eq!(
        frame(&mut reopened, &[(KeyCode::KeyQ, true)], dash_move),
        [(1, 0), (0, 0)]
    );
    assert_eq!(
        frame(&mut reopened, &[(KeyCode::KeyW, true)], dash_move),
        [(0, 0), (1, 0)]
    );
    let shifted = [
        (KeyCode::KeyQ, false),
        (KeyCode::KeyW, false),
        (KeyCode::ShiftLeft, true),
        (KeyCode::KeyW, true),
    ];
    assert_eq!(frame(&mut reopened, &shifted, dash_move), [(1, 1), (0, 1)]);
    assert!(reopened.state().held(dash));
}

#[test]
fn saved_chord_overrides_round_trip_unchanged() {
    use KeyCode::{ShiftLeft, Tab};
    let saved: BindingSettings = DataPath::from_bytes(
        "settings.json",
        br#"{"bindings":{
            "next":[{"device":"keyboard_mouse","control":"Shift+Tab"}],
            "prev":[{"device":"keyboard_mouse","control":"Alt+Shift+Tab"}]
        }}"#
        .as_slice(),
        0,
    )
    .json()
    .unwrap();
    let mut input = tabs();
    let next = input.action("next");
    assert_eq!(input.load_settings(|| Ok(Some(saved.clone()))).unwrap(), []);
    assert_eq!(input.bindings(next).unwrap(), [key("Shift+Tab")]);
    let mut stored = None;
    input
        .save_settings(|settings| {
            stored = Some(settings.clone());
            Ok(())
        })
        .unwrap();
    assert_eq!(stored, Some(saved));
    let shift_tab = [(ShiftLeft, true), (Tab, true)];
    assert_eq!(
        frame(&mut input, &shift_tab, ["next", "prev"]),
        [(1, 0), (0, 0)]
    );
}

#[test]
fn loading_saved_conflicts_keeps_other_bindings_and_deadzones() {
    let mut input = mapped();
    let movement = input.action("move");
    let dash = input.action("dash");
    let up = input.action("up");
    let deadzones = DeadZones {
        left_stick: DeadZone {
            inner: 0.2,
            outer: 0.9,
        },
        ..DeadZones::default()
    };
    let settings = BindingSettings {
        bindings: [
            (
                "move".into(),
                vec![key("KeyE:-y"), key("KeyT:+x"), key("Shift+KeyQ:+x")],
            ),
            ("dash".into(), vec![key("KeyE"), key("KeyQ")]),
            ("up".into(), vec![key("KeyQ")]),
        ]
        .into_iter()
        .collect(),
        deadzones: Some(deadzones),
    };
    let warnings = input.load_settings(|| Ok(Some(settings))).unwrap();
    assert_eq!(
        warnings,
        [BindingWarning {
            action: "move".into(),
            binding: key("KeyE:-y"),
            conflict: Conflict::AlreadyBound(dash),
        }]
    );
    assert_eq!(
        input.bindings(movement).unwrap(),
        [key("KeyT:+x"), key("Shift+KeyQ:+x")]
    );
    assert_eq!(input.bindings(dash).unwrap(), [key("KeyE"), key("KeyQ")]);
    assert_eq!(input.bindings(up).unwrap(), [key("KeyQ")]);
    assert_eq!(input.deadzones(), deadzones);
}

#[test]
fn tick_latch_drains_edges_once_at_every_render_rate() {
    let transitions = [
        (1, true),
        (4, false),
        (5, true),
        (7, false),
        (17, true),
        (29, false),
    ];
    let expected = [(2, 2, false), (1, 0, true), (0, 1, false), (0, 0, false)];
    for frames_per_second in [60, 144, 240] {
        let mut input = mapped();
        let dash = input.action("dash");
        let mut transitions = transitions.into_iter().peekable();
        let mut ticks = expected.into_iter();
        let frame_step = 720 / frames_per_second;
        let mut tick_time = 12;
        for frame_time in (frame_step..=60).step_by(frame_step) {
            while transitions
                .peek()
                .is_some_and(|(time, _)| *time <= frame_time)
            {
                let (_, pressed) = transitions.next().unwrap();
                input.queue_key(KeyCode::Space, pressed);
            }
            input.sample(FrameTime::default());
            if frame_time >= tick_time {
                let Some((pressed, released, held)) = ticks.next() else {
                    break;
                };
                let tick = input.tick_latch().consume();
                assert_eq!(
                    tick.get(dash),
                    ActionEdges { pressed, released },
                    "{frames_per_second} Hz"
                );
                assert_eq!(tick.state().held(dash), held);
                if held {
                    let next_tick = input.tick_latch().consume();
                    assert_eq!(next_tick.get(dash), ActionEdges::default());
                    assert_eq!(next_tick.state().axis(dash), Vec2::X);
                }
                tick_time += 12;
            }
        }
        assert!(ticks.next().is_none());
    }
}

#[test]
fn losing_focus_releases_controls_and_cancels_holds_a_consumer_has_not_seen() {
    let mut input = mapped();
    let dash = input.action("dash");
    for _ in 0..300 {
        input.queue_key(KeyCode::Space, true);
        input.queue_key(KeyCode::Space, false);
    }
    input.queue_key(KeyCode::Space, true);
    input.queue_key(KeyCode::KeyE, true);
    input.queue_key(KeyCode::Space, false);
    input.sample(FrameTime::default());

    assert!(input.state().held(dash));
    assert_eq!(input.state().pressed(dash), 301);
    assert_eq!(input.state().released(dash), 300);
    assert!(input.cursor_state(true, false).confined);

    input.queue_window_event(&WindowEvent::Focused(false));
    input.queue_key(KeyCode::Space, true);
    input.sample(FrameTime::default());
    assert_eq!(input.state().released(dash), 1);
    assert!(!input.state().held(dash));
    assert!(!input.cursor_state(true, false).confined);
    // The frame saw the last hold, so it gets the release. The tick never saw it held:
    // it keeps the 300 complete taps and drops the press that blur would have released.
    assert_eq!(
        input.tick_latch().consume().get(dash),
        ActionEdges {
            pressed: 300,
            released: 300
        }
    );
}

#[test]
fn a_press_queued_just_before_blur_reaches_neither_frame_nor_tick() {
    let mut input = mapped();
    let dash = input.action("dash");
    input.queue_key(KeyCode::Space, true);
    input.set_focused(false);
    input.set_focused(true);
    input.sample(FrameTime::default());
    assert_eq!(input.state().get(dash).edges, ActionEdges::default());
    assert!(!input.state().held(dash));
    assert_eq!(
        input.tick_latch().consume().get(dash),
        ActionEdges::default()
    );

    input.queue_key(KeyCode::Space, true);
    input.sample(FrameTime::default());
    let one_press = ActionEdges {
        pressed: 1,
        released: 0,
    };
    assert_eq!(input.state().get(dash).edges, one_press);
    assert_eq!(input.tick_latch().consume().get(dash), one_press);
}

#[test]
fn wheel_travel_is_published_per_frame_and_dropped_on_blur() {
    let mut input = mapped();
    // Wheel toward the user (negative winit lines) scrolls content toward its end.
    input.queue_wheel(MouseScrollDelta::LineDelta(0.0, -1.0));
    input.queue_wheel(MouseScrollDelta::PixelDelta(PhysicalPosition::new(
        0.0, 12.0,
    )));
    input.sample(FrameTime::default());
    assert_eq!(input.wheel_pixels(), 48.0 - 12.0);
    input.sample(FrameTime::default());
    assert_eq!(input.wheel_pixels(), 0.0);

    input.queue_wheel(MouseScrollDelta::LineDelta(0.0, -2.0));
    input.set_focused(false);
    input.queue_wheel(MouseScrollDelta::LineDelta(0.0, -2.0));
    input.set_focused(true);
    input.sample(FrameTime::default());
    assert_eq!(input.wheel_pixels(), 0.0);
}

fn pads() -> Input {
    let mut input = Input::default();
    input
        .load_actions(&DataPath::from_bytes(
            "pads.json",
            br#"{"contexts":{"match":{"actions":{
                "jump":{"kind":"button","bindings":[{"device":"gamepad","control":"South"}]},
                "cast":{"kind":"button","bindings":[{"device":"gamepad","control":"East"}]},
                "fire":{"kind":"button","bindings":[{"device":"gamepad","control":"RightTrigger2"}]},
                "aim":{"kind":"button","bindings":[{"device":"gamepad","control":"LeftTrigger2"}]},
                "throttle":{"kind":"axis1","bindings":[
                    {"device":"gamepad","control":"LeftTriggerAxis"}
                ]},
                "move":{"kind":"axis2","bindings":[{"device":"gamepad","control":"LeftStick"}]}
            }}}}"#
                .as_slice(),
            0,
        ))
        .unwrap();
    input
}

#[test]
fn replayed_pad_events_drive_the_native_mapping_and_pad_handoffs() {
    use PadControl::{East, South};
    let mut input = pads();
    let (first, second) = (PadId(3), PadId(5));
    let button = |pad, control, pressed| PadEvent::Button {
        pad,
        control,
        pressed,
    };
    let actions = ["jump", "cast", "fire", "move", "throttle"];
    let replay = |input: &mut Input, events: &[PadEvent]| {
        input.replay_pad_events(events);
        frame(input, &[], actions)
    };
    let start = input.state().controller_generation();

    let pressed = replay(
        &mut input,
        &[PadEvent::Connected(first), button(first, South, true)],
    );
    assert_eq!(pressed[0], (1, 0));
    assert_eq!(input.last_device(), DeviceClass::Gamepad);
    let selected = input.state().controller_generation();
    assert_eq!(selected, start.wrapping_add(1));
    assert_eq!(
        replay(&mut input, &[button(first, South, false)])[0],
        (0, 1)
    );

    // Axis-only triggers press their button above 0.75 and release it below 0.65.
    for (value, edges) in [(0.7, (0, 0)), (0.8, (1, 0)), (0.7, (0, 0)), (0.6, (0, 1))] {
        let trigger = PadEvent::Trigger {
            pad: first,
            side: PadSide::Right,
            value,
        };
        assert_eq!(replay(&mut input, &[trigger])[2], edges, "{value}");
    }
    // Pressure from a pad that reports trigger buttons moves only the analog control.
    let pressure = PadEvent::TriggerPressure {
        pad: first,
        side: PadSide::Left,
        value: 0.9,
    };
    assert_eq!(replay(&mut input, &[pressure])[4], (1, 0));
    assert!(!input.state().held(input.action("aim")));

    // Pads report y up; actions use y down.
    let stick = |pad, x, y| PadEvent::Stick {
        pad,
        side: PadSide::Left,
        x,
        y,
    };
    assert_eq!(replay(&mut input, &[stick(first, 0.0, 1.0)])[3], (1, 0));
    let movement = input.action("move");
    assert!(input.state().axis(movement).abs_diff_eq(Vec2::NEG_Y, 1e-6));

    // Another pad's motion is ignored until it presses a button. That hands over control:
    // the old pad's holds release in the same frame and the generation advances once.
    let joined = [
        button(first, South, true),
        PadEvent::Connected(second),
        stick(second, 1.0, 0.0),
    ];
    assert_eq!(replay(&mut input, &joined)[0], (1, 0));
    assert!(input.state().axis(movement).abs_diff_eq(Vec2::NEG_Y, 1e-6));
    assert_eq!(input.state().controller_generation(), selected);
    let handoff = replay(&mut input, &[button(second, East, true)]);
    assert_eq!(handoff, [(0, 1), (1, 0), (0, 0), (0, 1), (0, 1)]);
    let generation = input.state().controller_generation();
    assert_eq!(generation, selected.wrapping_add(1));

    // Losing the selected pad falls back to the lowest connected id.
    let lost = [PadEvent::Disconnected(second), button(first, South, true)];
    assert_eq!(replay(&mut input, &lost)[..2], [(1, 0), (0, 1)]);
    assert_eq!(
        input.state().controller_generation(),
        generation.wrapping_add(1)
    );

    // Without focus, a press neither hands over control nor reaches an action.
    input.set_focused(false);
    let ignored = [PadEvent::Connected(second), button(second, East, true)];
    assert_eq!(replay(&mut input, &ignored)[1], (0, 0));
    assert_eq!(
        input.state().controller_generation(),
        generation.wrapping_add(1)
    );
}

#[test]
fn switching_gamepad_sources_does_not_block_a_new_pads_first_press() {
    let mut input = pads();
    let mut down = PadSnapshot::default();
    down.buttons[0] = true;
    input.intercept_gamepad_buttons(true);
    input.replay_pad_snapshots(&[Some(down)]);
    assert!(input.intercept_gamepad_buttons(false));

    // External routing starts its own set of pad IDs at zero.
    input.set_external_gamepads(true);
    input.replay_pad_snapshots(&[Some(down)]);
    assert_eq!(frame(&mut input, &[], ["jump"]), [(1, 0)]);
}

#[test]
fn replayed_browser_snapshots_drive_the_web_mapping_and_pad_handoffs() {
    let mut input = pads();
    let actions = ["jump", "cast", "move", "throttle", "aim"];
    let replay = |input: &mut Input, pads: &[Option<PadSnapshot>]| {
        input.replay_pad_snapshots(pads);
        frame(input, &[], actions)
    };
    let mut first = PadSnapshot::default();
    let start = input.state().controller_generation();
    assert_eq!(replay(&mut input, &[None, Some(first)]), [(0, 0); 5]);
    let selected = input.state().controller_generation();
    assert_eq!(selected, start.wrapping_add(1));

    // Browsers report y down, and trigger travel apart from the trigger button.
    first.buttons[0] = true;
    first.left_stick = Vec2::NEG_Y;
    first.triggers[0] = 0.9;
    assert_eq!(
        replay(&mut input, &[None, Some(first)]),
        [(1, 0), (0, 0), (1, 0), (1, 0), (0, 0)]
    );
    let movement = input.action("move");
    assert!(input.state().axis(movement).abs_diff_eq(Vec2::NEG_Y, 1e-6));

    // A pad appearing with a button down presses it and takes over in the same frame.
    let mut second = PadSnapshot::default();
    second.buttons[1] = true;
    assert_eq!(
        replay(&mut input, &[Some(second), Some(first)]),
        [(0, 1), (1, 0), (0, 1), (0, 1), (0, 0)]
    );
    let generation = input.state().controller_generation();
    assert_eq!(generation, selected.wrapping_add(1));

    // When it goes, the remaining pad's sticks and triggers apply at once, but its buttons
    // held from before do not press again.
    assert_eq!(
        replay(&mut input, &[None, Some(first)]),
        [(0, 0), (0, 1), (1, 0), (1, 0), (0, 0)]
    );
    assert_eq!(
        input.state().controller_generation(),
        generation.wrapping_add(1)
    );
}

#[test]
fn an_axis_trigger_released_while_unfocused_presses_on_the_next_pull() {
    let mut input = pads();
    let pad = PadId(0);
    let pull = |value| PadEvent::Trigger {
        pad,
        side: PadSide::Right,
        value,
    };
    let fire = ["fire"];
    input.replay_pad_events(&[PadEvent::Connected(pad), pull(1.0)]);
    assert_eq!(frame(&mut input, &[], fire), [(1, 0)]);
    // Alt-tab with the trigger down, let go of it there, and come back.
    input.queue_window_event(&WindowEvent::Focused(false));
    input.replay_pad_events(&[pull(0.0)]);
    assert_eq!(frame(&mut input, &[], fire), [(0, 1)]);
    input.queue_window_event(&WindowEvent::Focused(true));
    input.replay_pad_events(&[pull(1.0)]);
    assert_eq!(frame(&mut input, &[], fire), [(1, 0)]);
    input.replay_pad_events(&[pull(0.0)]);
    assert_eq!(frame(&mut input, &[], fire), [(0, 1)]);
}

#[test]
fn the_match_lock_confines_the_cursor_only_during_a_match() {
    let mut input = mapped();
    assert!(input.cursor_state(false, true).confined);
    input.set_in_match(false);
    assert!(!input.cursor_state(false, true).confined, "a menu confined");
    assert!(input.cursor_state(true, true).confined, "fullscreen freed");
    input.set_in_match(true);
    assert!(input.cursor_state(false, true).confined);
    assert!(!input.cursor_state(false, false).confined);
}

#[test]
fn equally_specific_chords_on_one_axis_use_the_owners_binding_order() {
    use KeyCode::{ControlLeft, KeyQ, ShiftLeft};
    let mut input = Input::default();
    input.load_actions(&DataPath::from_bytes("axis.json", br#"{"contexts":{
        "menu":{"active":false,"actions":{
            "other":{"kind":"button","bindings":[{"device":"keyboard_mouse","control":"Shift+KeyQ"}]}
        }},
        "game":{"actions":{
            "turn":{"kind":"axis1","handoff":"carry","bindings":[
                {"device":"keyboard_mouse","control":"Control+KeyQ:+x"},
                {"device":"keyboard_mouse","control":"Shift+KeyQ:-x"}
            ]}
        }}
    }}"#.as_slice(), 0)).unwrap();
    let turn = input.action("turn");
    let held = [(ShiftLeft, true), (ControlLeft, true), (KeyQ, true)];
    assert_eq!(frame(&mut input, &held, ["turn"]), [(1, 0)]);
    assert_eq!(input.state().axis(turn), Vec2::X);

    let game = input.context("game").unwrap();
    input.set_context(game, false);
    frame(&mut input, &[], ["turn"]);
    input.set_context(game, true);
    frame(&mut input, &[], ["turn"]);
    assert_eq!(input.state().axis(turn), Vec2::X);
}

#[test]
fn two_satisfied_chords_that_do_not_nest_give_the_press_to_one() {
    use KeyCode::{ControlLeft, KeyQ, ShiftLeft};
    let mut input = Input::default();
    input
        .load_actions(&DataPath::from_bytes(
            "chords.json",
            br#"{"contexts":{"game":{"actions":{
                "plain":{"kind":"button","bindings":[{"device":"keyboard_mouse","control":"KeyQ"}]},
                "ping":{"kind":"button","bindings":[
                    {"device":"keyboard_mouse","control":"Control+KeyQ"}
                ]},
                "scoreboard":{"kind":"button","bindings":[
                    {"device":"keyboard_mouse","control":"Shift+KeyQ"}
                ]}
            }}}}"#
                .as_slice(),
            0,
        ))
        .unwrap();
    let actions = ["plain", "ping", "scoreboard"];
    // Both chords are satisfied and neither contains the other: the earlier action wins,
    // whichever modifier went down first.
    for modifiers in [[ShiftLeft, ControlLeft], [ControlLeft, ShiftLeft]] {
        let held = [(modifiers[0], true), (modifiers[1], true), (KeyQ, true)];
        assert_eq!(
            frame(&mut input, &held, actions),
            [(0, 0), (1, 0), (0, 0)],
            "{modifiers:?}"
        );
        let released = [(KeyQ, false), (ShiftLeft, false), (ControlLeft, false)];
        assert_eq!(
            frame(&mut input, &released, actions),
            [(0, 0), (0, 1), (0, 0)]
        );
    }
    // Each chord alone still takes its press, and the plain key takes the rest.
    for (modifier, pressed) in [
        (ShiftLeft, [(0, 0), (0, 0), (1, 0)]),
        (ControlLeft, [(0, 0), (1, 0), (0, 0)]),
    ] {
        assert_eq!(
            frame(&mut input, &[(modifier, true), (KeyQ, true)], actions),
            pressed
        );
        frame(&mut input, &[(KeyQ, false), (modifier, false)], actions);
    }
    assert_eq!(
        frame(&mut input, &[(KeyQ, true)], actions),
        [(1, 0), (0, 0), (0, 0)]
    );
}

/// A menu, and a match context that turns on later, as at "Lock In": `move` and
/// `sprint` carry holds across the switch, `cast` keeps the default release gate.
fn handoffs() -> Input {
    let mut input = Input::default();
    input
        .load_actions(&DataPath::from_bytes(
            "handoffs.json",
            br#"{"contexts":{
                "menu":{"actions":{
                    "accept":{"kind":"button","bindings":[
                        {"device":"keyboard_mouse","control":"Enter"}
                    ]},
                    "back":{"kind":"button","bindings":[
                        {"device":"keyboard_mouse","control":"Escape"}
                    ]}
                }},
                "match":{"priority":10,"active":false,"actions":{
                    "move":{"kind":"axis2","handoff":"carry","bindings":[
                        {"device":"keyboard_mouse","control":"KeyW:-y"},
                        {"device":"keyboard_mouse","control":"KeyD:+x"},
                        {"device":"gamepad","control":"LeftStick"}
                    ]},
                    "sprint":{"kind":"axis2","handoff":"carry","bindings":[
                        {"device":"keyboard_mouse","control":"Shift+KeyD:+x"}
                    ]},
                    "cast":{"kind":"button","bindings":[
                        {"device":"keyboard_mouse","control":"KeyQ"},
                        {"device":"gamepad","control":"South"}
                    ]}
                }}
            }}"#
            .as_slice(),
            0,
        ))
        .unwrap();
    input
}

fn set_match(input: &mut Input, active: bool) {
    input.set_context(input.context("match").unwrap(), active);
}

#[test]
fn two_keys_of_one_axis_carry_together_and_end_one_at_a_time() {
    use KeyCode::{KeyD, KeyW};
    let mut input = handoffs();
    let movement = input.action("move");
    let diagonal = Vec2::new(1.0, -1.0).normalize();
    assert_eq!(
        frame(&mut input, &[(KeyW, true), (KeyD, true)], ["move"]),
        [(0, 0)]
    );
    set_match(&mut input, true);
    assert_eq!(frame(&mut input, &[], ["move"]), [(0, 0)]);
    assert!(input.state().axis(movement).abs_diff_eq(diagonal, 1e-6));
    let tick = input.tick_latch().consume();
    assert!(tick.state().axis(movement).abs_diff_eq(diagonal, 1e-6));
    assert_eq!(tick.get(movement), ActionEdges::default());
    assert_eq!(frame(&mut input, &[(KeyW, false)], ["move"]), [(0, 0)]);
    assert_eq!(input.state().axis(movement), Vec2::X);
    // A key of the same axis pressed after the switch joins the held action.
    assert_eq!(frame(&mut input, &[(KeyW, true)], ["move"]), [(0, 0)]);
    assert!(input.state().axis(movement).abs_diff_eq(diagonal, 1e-6));
    let released = [(KeyW, false), (KeyD, false)];
    assert_eq!(frame(&mut input, &released, ["move"]), [(0, 1)]);
    let tick = input.tick_latch().consume();
    assert_eq!(
        tick.get(movement),
        ActionEdges {
            pressed: 0,
            released: 1
        }
    );
}

#[test]
fn a_carried_key_goes_to_the_one_chord_a_press_would_take() {
    use KeyCode::{KeyD, ShiftLeft};
    let mut input = handoffs();
    let actions = ["move", "sprint"];
    frame(&mut input, &[(ShiftLeft, true), (KeyD, true)], actions);
    set_match(&mut input, true);
    assert_eq!(frame(&mut input, &[], actions), [(0, 0); 2]);
    assert!(!input.state().held(input.action("move")));
    assert_eq!(input.state().axis(input.action("sprint")), Vec2::X);
    // Letting go of the modifier ends the chord, and the plain key waits for a new press.
    assert_eq!(
        frame(&mut input, &[(ShiftLeft, false)], actions),
        [(0, 0), (0, 1)]
    );
    assert!(!input.state().held(input.action("move")));

    // Without the modifier, the hold goes to the plain binding only.
    frame(&mut input, &[(KeyD, false)], actions);
    set_match(&mut input, false);
    frame(&mut input, &[(KeyD, true)], actions);
    set_match(&mut input, true);
    assert_eq!(frame(&mut input, &[], actions), [(0, 0); 2]);
    assert_eq!(input.state().axis(input.action("move")), Vec2::X);
    assert!(!input.state().held(input.action("sprint")));
}

#[test]
fn a_stick_held_across_the_switch_carries_from_a_native_pad_and_a_platform_set() {
    let pad = PadId(0);
    let stick = |x| PadEvent::Stick {
        pad,
        side: PadSide::Left,
        x,
        y: 0.0,
    };
    let actions = ["move", "cast"];
    let mut input = handoffs();
    let movement = input.action("move");
    let south = PadEvent::Button {
        pad,
        control: PadControl::South,
        pressed: true,
    };
    input.replay_pad_events(&[PadEvent::Connected(pad), stick(1.0), south]);
    assert_eq!(frame(&mut input, &[], actions), [(0, 0); 2]);
    set_match(&mut input, true);
    assert_eq!(frame(&mut input, &[], actions), [(0, 0); 2]);
    assert_eq!(input.state().axis(movement), Vec2::X);
    assert!(!input.state().held(input.action("cast")));
    input.replay_pad_events(&[stick(0.55)]);
    assert_eq!(frame(&mut input, &[], actions), [(0, 0); 2]);
    assert!(
        input
            .state()
            .axis(movement)
            .abs_diff_eq(Vec2::X * 0.5, 1e-6)
    );
    input.replay_pad_events(&[stick(0.0)]);
    assert_eq!(frame(&mut input, &[], actions), [(0, 1), (0, 0)]);

    // A platform action set reports logical values: the first snapshot of the match set
    // carries the held move and holds back the held cast until it goes neutral.
    let mut input = handoffs();
    let (movement, cast) = (input.action("move"), input.action("cast"));
    let poll = |input: &mut Input, values: [f32; 2]| {
        input.poll_gamepads_with(true, |set, frame| {
            if set.is_some_and(|set| set.name() == "match") {
                frame.set(movement, [values[0], 0.0], None);
                frame.set(cast, [values[1], 0.0], None);
            }
            true
        });
        input.sample(FrameTime::default());
        actions.map(|name| {
            let edges = input.state().get(input.action(name)).edges;
            (edges.pressed, edges.released)
        })
    };
    assert_eq!(poll(&mut input, [1.0, 1.0]), [(0, 0); 2]);
    set_match(&mut input, true);
    for _ in 0..2 {
        assert_eq!(poll(&mut input, [1.0, 1.0]), [(0, 0); 2]);
        assert_eq!(input.state().axis(movement), Vec2::X);
        assert!(!input.state().held(cast));
    }
    assert_eq!(poll(&mut input, [1.0, 0.0]), [(0, 0); 2]);
    assert_eq!(poll(&mut input, [0.0, 1.0]), [(0, 1), (1, 0)]);
}

#[test]
fn a_carried_hold_that_ends_before_a_consumer_sees_it_leaves_that_consumer_no_edges() {
    use KeyCode::KeyD;
    let mut input = handoffs();
    let movement = input.action("move");
    let quiet = |input: &mut Input| {
        let tick = input.tick_latch().consume();
        assert_eq!(tick.get(movement), ActionEdges::default());
        assert!(!tick.state().held(movement));
    };

    // Released before the switch in the same frame: nothing to carry.
    frame(&mut input, &[(KeyD, true)], ["move"]);
    input.queue_key(KeyD, false);
    set_match(&mut input, true);
    assert_eq!(frame(&mut input, &[], ["move"]), [(0, 0)]);
    assert!(!input.state().held(movement));
    quiet(&mut input);

    // Released after the switch, before either consumer published the hold.
    set_match(&mut input, false);
    frame(&mut input, &[(KeyD, true)], ["move"]);
    input.tick_latch().consume();
    set_match(&mut input, true);
    assert_eq!(frame(&mut input, &[(KeyD, false)], ["move"]), [(0, 0)]);
    assert!(!input.state().held(movement));
    quiet(&mut input);

    // A tick published the hold before the release; the frame did not.
    set_match(&mut input, false);
    frame(&mut input, &[(KeyD, true)], ["move"]);
    input.tick_latch().consume();
    set_match(&mut input, true);
    let tick = input.tick_latch().consume();
    assert!(tick.state().held(movement));
    assert_eq!(tick.get(movement), ActionEdges::default());
    assert_eq!(frame(&mut input, &[(KeyD, false)], ["move"]), [(0, 0)]);
    assert_eq!(
        input.tick_latch().consume().get(movement),
        ActionEdges {
            pressed: 0,
            released: 1
        }
    );
}

#[test]
fn losing_focus_ends_a_carried_hold_until_the_key_is_pressed_again() {
    use KeyCode::KeyD;
    let mut input = handoffs();
    let movement = input.action("move");
    frame(&mut input, &[(KeyD, true)], ["move"]);
    set_match(&mut input, true);
    assert_eq!(frame(&mut input, &[], ["move"]), [(0, 0)]);
    assert!(input.state().held(movement));
    input.queue_window_event(&WindowEvent::Focused(false));
    assert_eq!(frame(&mut input, &[], ["move"]), [(0, 1)]);
    assert_eq!(input.state().axis(movement), Vec2::ZERO);
    // The tick never consumed the hold, so it sees neither its start nor its end.
    let tick = input.tick_latch().consume();
    assert_eq!(tick.get(movement), ActionEdges::default());
    assert!(!tick.state().held(movement));
    input.queue_window_event(&WindowEvent::Focused(true));
    assert_eq!(frame(&mut input, &[], ["move"]), [(0, 0)]);
    assert!(!input.state().held(movement));
    assert_eq!(frame(&mut input, &[(KeyD, true)], ["move"]), [(1, 0)]);

    // Focus lost between the switch and the first frame: no edges at all.
    set_match(&mut input, false);
    frame(&mut input, &[], ["move"]);
    input.tick_latch().consume();
    set_match(&mut input, true);
    input.set_focused(false);
    assert_eq!(frame(&mut input, &[], ["move"]), [(0, 0)]);
    assert!(!input.state().held(movement));
}

#[test]
fn rebinding_while_held_follows_the_new_owners_handoff() {
    use KeyCode::{Enter, Escape, KeyD};
    let mut input = handoffs();
    set_match(&mut input, true);
    let (movement, cast) = (input.action("move"), input.action("cast"));
    let actions = ["move", "cast", "accept", "back"];
    assert_eq!(frame(&mut input, &[(KeyD, true)], actions)[0], (1, 0));

    // Rebinding another action leaves the hold alone.
    input.rebind(cast, 0, key("KeyE")).unwrap();
    assert_eq!(frame(&mut input, &[], actions), [(0, 0); 4]);
    assert_eq!(input.state().axis(movement), Vec2::X);
    // Moving the binding off the held key ends the hold.
    input.rebind(movement, 1, key("KeyL:+x")).unwrap();
    assert_eq!(frame(&mut input, &[], actions)[0], (0, 1));

    // A held key the match takes from the menu by a rebind carries into a carrying
    // action at once, and makes a discrete one wait for a new press.
    let held = [(Enter, true), (Escape, true)];
    assert_eq!(frame(&mut input, &held, actions)[2..], [(1, 0); 2]);
    input.rebind(movement, 1, key("Enter:+x")).unwrap();
    input.rebind(cast, 0, key("Escape")).unwrap();
    assert_eq!(
        frame(&mut input, &[], actions),
        [(0, 0), (0, 0), (0, 1), (0, 1)]
    );
    assert_eq!(input.state().axis(movement), Vec2::X);
    assert!(!input.state().held(cast));
    frame(&mut input, &[(Escape, false)], actions);
    assert_eq!(frame(&mut input, &[(Escape, true)], actions)[1], (1, 0));
}

#[test]
fn code_can_set_an_actions_handoff_as_the_data_does() {
    let mut input = handoffs();
    let cast = input.action("cast");
    assert_eq!(input.handoff(input.action("move")), Some(Handoff::Carry));
    assert_eq!(input.handoff(cast), Some(Handoff::Release));
    assert_eq!(
        input.set_handoff(amper_input::ActionId(u32::MAX), Handoff::Carry),
        Err(Conflict::UnknownAction)
    );
    input.set_handoff(cast, Handoff::Carry).unwrap();
    assert_eq!(input.handoff(cast), Some(Handoff::Carry));
    frame(&mut input, &[(KeyCode::KeyQ, true)], ["cast"]);
    set_match(&mut input, true);
    assert_eq!(frame(&mut input, &[], ["cast"]), [(0, 0)]);
    assert!(input.state().held(cast));
}

#[test]
fn trigger_axis_conflicts_with_digital_trigger_in_same_context() {
    let mut input = Input::default();
    input
        .load_actions(&DataPath::from_bytes(
            "triggers.json",
            br#"{"contexts":{"play":{"actions":{
 "fire":{"kind":"button","bindings":[{"device":"gamepad","control":"RightTrigger2"}]},
 "drive":{"kind":"axis1","bindings":[]}
 }}}}"#
                .as_slice(),
            0,
        ))
        .unwrap();
    let drive = input.action("drive");
    let fire = input.action("fire");
    let axis = Binding {
        device: DeviceClass::Gamepad,
        control: "RightTriggerAxis".into(),
    };
    assert_eq!(
        input.rebind(drive, 0, axis.clone()),
        Err(Conflict::AlreadyBound(fire))
    );
    let mut saved = BindingSettings::default();
    saved.bindings.insert("drive".into(), vec![axis]);
    let warnings = input.load_settings(|| Ok(Some(saved))).unwrap();
    assert_eq!(warnings[0].conflict, Conflict::AlreadyBound(fire));
}

#[test]
fn external_gamepads_skip_automatic_platform_poll() {
    let mut input = mapped();
    input.set_external_gamepads(true);
    input.poll_gamepads_with(true, |_, _| panic!("automatic poll during seat routing"));
    input.set_external_gamepads(false);
    let mut polled = false;
    input.poll_gamepads_with(true, |_, _| {
        polled = true;
        false
    });
    assert!(polled);
}

#[test]
fn an_action_that_loses_its_saved_key_to_a_new_default_gets_its_own_default_back() {
    let load = |saved: Vec<Binding>| {
        let mut input = Input::default();
        input
            .load_actions(&DataPath::from_bytes(
                "update.json",
                br#"{"contexts":{"match":{"actions":{
                    "jump":{"kind":"button","bindings":[
                        {"device":"keyboard_mouse","control":"Space"}
                    ]},
                    "dodge":{"kind":"button","bindings":[
                        {"device":"keyboard_mouse","control":"KeyC"}
                    ]}
                }}}}"#
                    .as_slice(),
                0,
            ))
            .unwrap();
        let settings = BindingSettings {
            bindings: [("jump".into(), saved)].into_iter().collect(),
            deadzones: None,
        };
        let warnings = input.load_settings(|| Ok(Some(settings))).unwrap();
        let jump = input.bindings(input.action("jump")).unwrap().to_vec();
        let dodge = input.bindings(input.action("dodge")).unwrap().to_vec();
        assert_eq!(dodge, [key("KeyC")]);
        (jump, warnings.len())
    };
    assert_eq!(load(vec![key("KeyC")]), (vec![key("Space")], 1));
    // A choice that survives is all the player asked for.
    assert_eq!(load(vec![key("KeyC"), key("KeyJ")]), (vec![key("KeyJ")], 1));
    // Emptied on purpose.
    assert_eq!(load(Vec::new()), (Vec::new(), 0));
}

#[test]
fn saved_bindings_recover_separately_for_keyboard_and_gamepad() {
    let pad = |name: &str| Binding {
        device: DeviceClass::Gamepad,
        control: name.into(),
    };
    let load = |saved: Vec<Binding>| {
        let mut input = Input::default();
        input
            .load_actions(&DataPath::from_bytes(
                "menu.json",
                br#"{"contexts":{"menu":{"actions":{
                    "accept":{"kind":"button","bindings":[
                        {"device":"keyboard_mouse","control":"Enter"},
                        {"device":"gamepad","control":"South"}
                    ]},
                    "cancel":{"kind":"button","bindings":[
                        {"device":"keyboard_mouse","control":"KeyC"},
                        {"device":"gamepad","control":"East"}
                    ]}
                }}}}"#
                    .as_slice(),
                0,
            ))
            .unwrap();
        let settings = BindingSettings {
            bindings: [("accept".into(), saved)].into_iter().collect(),
            deadzones: None,
        };
        let warnings = input.load_settings(|| Ok(Some(settings))).unwrap();
        assert_eq!(warnings.len(), 1);
        input.bindings(input.action("accept")).unwrap().to_vec()
    };
    assert_eq!(
        load(vec![key("KeyC"), pad("South")]),
        [key("Enter"), pad("South")]
    );
    assert_eq!(
        load(vec![key("KeyJ"), pad("East")]),
        [key("KeyJ"), pad("South")]
    );
    assert_eq!(load(vec![key("KeyC")]), [key("Enter")]);
    assert_eq!(load(vec![pad("East")]), [pad("South")]);
}

fn with_mouse_button() -> Input {
    let mut input = mapped();
    input
        .rebind(input.action("dash"), 0, key("MouseLeft"))
        .unwrap();
    input
}

fn assert_click_at(input: &mut Input, position: Option<Vec2>) {
    use winit::event::{DeviceId, ElementState, MouseButton};
    for state in [ElementState::Pressed, ElementState::Released] {
        input.queue_window_event(&WindowEvent::MouseInput {
            device_id: DeviceId::dummy(),
            button: MouseButton::Left,
            state,
        });
    }
    input.sample(FrameTime::default());
    let click = input.pointer_events();
    assert_eq!(click.len(), 2);
    for (event, down) in click.iter().zip([true, false]) {
        assert_eq!(event.button, Some((input.action("dash"), down)));
        assert_eq!(event.position, position);
        assert!(event.touch.is_none());
    }
}

#[test]
fn the_first_click_after_coming_back_is_where_the_mouse_rests() {
    // Leaving the window, and the platform's overlay.
    let ways: [fn(&mut Input, bool); 2] = [Input::set_focused, |input, here| {
        input.set_gameplay_suspended(!here);
    }];
    for leave in ways {
        let mut input = with_mouse_button();
        input.queue_cursor(Vec2::splat(10.0));
        leave(&mut input, false);
        input.sample(FrameTime::default());
        assert_eq!(input.cursor_pixels(), None);
        leave(&mut input, true);
        assert_click_at(&mut input, Some(Vec2::splat(10.0)));
        assert_eq!(input.cursor_pixels(), Some(Vec2::splat(10.0)));

        leave(&mut input, false);
        input.queue_cursor(Vec2::splat(20.0));
        assert_eq!(input.cursor_pixels(), None);
        leave(&mut input, true);
        assert_eq!(input.cursor_pixels(), Some(Vec2::splat(20.0)));
        assert_click_at(&mut input, Some(Vec2::splat(20.0)));

        // The mouse left the window meanwhile.
        leave(&mut input, false);
        input.queue_window_event(&WindowEvent::CursorLeft {
            device_id: winit::event::DeviceId::dummy(),
        });
        leave(&mut input, true);
        assert_eq!(input.cursor_pixels(), None);
        assert_click_at(&mut input, None);
    }
}

#[test]
fn a_resize_or_scale_change_invalidates_the_remembered_mouse_position() {
    let mut input = with_mouse_button();
    let mouse = Vec2::splat(100.0);
    input.queue_cursor(mouse);
    input.set_focused(false);
    input.set_scale_factor(2.0);
    input.set_focused(true);
    assert_click_at(&mut input, None);

    input.queue_cursor(mouse);
    input.set_focused(false);
    input.queue_window_event(&WindowEvent::Resized([800, 600].into()));
    input.set_focused(true);
    assert_click_at(&mut input, None);

    input.queue_cursor(mouse);
    input.set_focused(false);
    input.set_scale_factor(2.0);
    input.set_focused(true);
    assert_click_at(&mut input, Some(mouse));
}

#[test]
fn a_tap_preserves_the_mouse_position_for_the_first_click_back() {
    use amper_input::TouchPhase;
    let mut input = with_mouse_button();
    let mouse = Vec2::new(10.0, 20.0);
    let tap = Vec2::new(80.0, 90.0);
    input.queue_cursor(mouse);
    input.queue_touch(1, TouchPhase::Started, tap);
    input.queue_touch(1, TouchPhase::Ended, tap);
    input.sample(FrameTime::default());
    assert_eq!(input.cursor_pixels(), Some(tap));
    assert_eq!(input.state().pressed(input.action("dash")), 1);

    input.set_focused(false);
    input.set_focused(true);
    assert_click_at(&mut input, Some(mouse));
}

#[test]
fn a_window_in_the_background_shows_the_mouse_after_playing_with_a_pad() {
    let mut input = pads();
    let pad = PadId(0);
    input.replay_pad_events(&[
        PadEvent::Connected(pad),
        PadEvent::Button {
            pad,
            control: PadControl::South,
            pressed: true,
        },
    ]);
    assert_eq!(input.last_device(), DeviceClass::Gamepad);
    assert!(!input.cursor_state(false, false).visible);
    input.set_focused(false);
    assert!(input.cursor_state(false, false).visible);
    input.set_focused(true);
    assert!(!input.cursor_state(false, false).visible);
}
