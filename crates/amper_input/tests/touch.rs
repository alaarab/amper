//! Touch points, gestures and on-screen controls, driven through the same entry points a
//! window adapter and a scripted client use.

use amper_client_core::{DataPath, FrameTime, glam::Vec2};
use amper_input::{
    ControlAnchor, ControlArea, DRAG_SLOP, DeadZone, DeviceClass, Gesture, Handoff, Input,
    LONG_PRESS_SECONDS, ScreenEdge, TAP_MAX_SECONDS, TouchControls, TouchPhase,
};

fn actions() -> Input {
    let mut input = Input::default();
    input
        .load_actions(&DataPath::from_bytes(
            "touch.json",
            br#"{"contexts":{
                "match":{"actions":{
                    "jump":{"kind":"button"},
                    "move":{"kind":"axis2"},
                    "aim":{"kind":"axis2"},
                    "fire":{"kind":"button","bindings":[
                        {"device":"keyboard_mouse","control":"MouseLeft"}
                    ]}
                }},
                "menu":{"priority":10,"active":false,"actions":{
                    "pause":{"kind":"button"}
                }}
            }}"#
            .as_slice(),
            0,
        ))
        .unwrap();
    input
}

fn at(x: f32, y: f32) -> Vec2 {
    Vec2::new(x, y)
}

fn frame(input: &mut Input, now: f64) {
    input.sample(FrameTime {
        now,
        ..FrameTime::default()
    });
}

fn find(gestures: &[Gesture], mut test: impl FnMut(&Gesture) -> bool) -> Option<&Gesture> {
    gestures.iter().find(|gesture| test(gesture))
}

#[test]
fn two_fingers_are_tracked_independently() {
    let mut input = actions();
    // Touches are dated by the frame that last sampled them, so a finger's start time is
    // the last published frame, not the wall clock.
    frame(&mut input, 1.0);
    input.queue_touch(1, TouchPhase::Started, at(10.0, 20.0));
    input.queue_touch(2, TouchPhase::Started, at(110.0, 220.0));
    frame(&mut input, 1.1);

    assert_eq!(
        input.touches().map(|point| point.id).collect::<Vec<_>>(),
        [1, 2]
    );
    let first = *input.touch(1).unwrap();
    assert_eq!(first.position, at(10.0, 20.0));
    assert_eq!(first.start, at(10.0, 20.0));
    assert_eq!(first.start_logical, at(10.0, 20.0));
    assert_eq!(first.start_time, 1.0);
    assert_eq!(first.phase, TouchPhase::Started);
    assert_eq!(input.touches_started().len(), 2);

    input.queue_touch(2, TouchPhase::Moved, at(120.0, 240.0));
    frame(&mut input, 1.2);
    assert_eq!(input.touch(1).unwrap().position, at(10.0, 20.0));
    assert_eq!(input.touch(2).unwrap().position, at(120.0, 240.0));
    assert_eq!(input.touch(2).unwrap().phase, TouchPhase::Moved);
    assert!(input.touches_started().is_empty());

    input.queue_touch(1, TouchPhase::Ended, at(12.0, 20.0));
    frame(&mut input, 1.3);
    assert_eq!(input.touches().count(), 1);
    assert_eq!(input.touches_ended().len(), 1);
    assert_eq!(input.touches_ended()[0].id, 1);
    assert_eq!(input.touches_ended()[0].position, at(12.0, 20.0));
    assert_eq!(input.touches_ended()[0].phase, TouchPhase::Ended);
    assert_eq!(input.touch(2).unwrap().position, at(120.0, 240.0));
    assert_eq!(input.last_device(), DeviceClass::KeyboardMouse);
}

#[test]
fn logical_positions_follow_the_scale_factor() {
    let mut input = actions();
    input.set_scale_factor(2.0);
    assert_eq!(input.scale_factor(), 2.0);
    input.queue_touch(1, TouchPhase::Started, at(100.0, 40.0));
    frame(&mut input, 0.0);
    let point = *input.touch(1).unwrap();
    assert_eq!(point.position, at(100.0, 40.0));
    assert_eq!(point.logical, at(50.0, 20.0));
    assert_eq!(point.start_logical, at(50.0, 20.0));
}

#[test]
fn a_short_still_touch_taps_and_a_moving_one_drags() {
    let mut input = actions();
    input.queue_touch(1, TouchPhase::Started, at(100.0, 100.0));
    frame(&mut input, 0.0);
    input.queue_touch(1, TouchPhase::Moved, at(104.0, 102.0));
    input.queue_touch(1, TouchPhase::Ended, at(104.0, 102.0));
    frame(&mut input, 0.1);
    assert_eq!(
        find(input.gestures(), |g| matches!(g, Gesture::Tap { .. })),
        Some(&Gesture::Tap {
            id: 1,
            position: at(104.0, 102.0)
        })
    );
    assert!(!input.touches_ended()[0].dragged);

    // A touch that slides past the slop is a drag every frame, and never a tap.
    input.queue_touch(2, TouchPhase::Started, at(100.0, 100.0));
    frame(&mut input, 0.2);
    let moved = at(100.0 + DRAG_SLOP + 1.0, 100.0);
    input.queue_touch(2, TouchPhase::Moved, moved);
    frame(&mut input, 0.3);
    assert_eq!(
        find(input.gestures(), |g| matches!(g, Gesture::Drag { .. })),
        Some(&Gesture::Drag {
            id: 2,
            start: at(100.0, 100.0),
            current: moved,
            delta: at(DRAG_SLOP + 1.0, 0.0)
        })
    );
    assert!(input.touch(2).unwrap().dragged);
    input.queue_touch(2, TouchPhase::Ended, moved);
    frame(&mut input, 0.4);
    assert!(find(input.gestures(), |g| matches!(g, Gesture::Tap { .. })).is_none());

    // A motionless press slower than a tap is neither a tap nor a drag.
    input.queue_touch(3, TouchPhase::Started, at(10.0, 10.0));
    frame(&mut input, 0.5);
    input.queue_touch(3, TouchPhase::Ended, at(10.0, 10.0));
    frame(&mut input, 0.5 + TAP_MAX_SECONDS + 0.1);
    assert!(
        find(input.gestures(), |g| matches!(g, Gesture::Tap { .. })).is_none(),
        "a slow press tapped"
    );
}

#[test]
fn a_still_finger_long_presses_once() {
    let mut input = actions();
    input.queue_touch(1, TouchPhase::Started, at(50.0, 60.0));
    frame(&mut input, 0.0);
    assert!(find(input.gestures(), |g| matches!(g, Gesture::LongPress { .. })).is_none());
    frame(&mut input, LONG_PRESS_SECONDS - 0.1);
    assert!(find(input.gestures(), |g| matches!(g, Gesture::LongPress { .. })).is_none());
    frame(&mut input, LONG_PRESS_SECONDS);
    assert_eq!(
        find(input.gestures(), |g| matches!(g, Gesture::LongPress { .. })),
        Some(&Gesture::LongPress {
            id: 1,
            position: at(50.0, 60.0)
        })
    );
    frame(&mut input, LONG_PRESS_SECONDS + 0.5);
    assert!(find(input.gestures(), |g| matches!(g, Gesture::LongPress { .. })).is_none());
}

#[test]
fn a_pinch_reports_its_scale_and_centre_from_two_fingers() {
    let mut input = actions();
    input.queue_touch(1, TouchPhase::Started, at(100.0, 100.0));
    input.queue_touch(2, TouchPhase::Started, at(200.0, 100.0));
    frame(&mut input, 0.0);
    assert_eq!(
        find(input.gestures(), |g| matches!(g, Gesture::Pinch { .. })),
        Some(&Gesture::Pinch {
            scale: 1.0,
            centre: at(150.0, 100.0)
        })
    );

    input.queue_touch(1, TouchPhase::Moved, at(50.0, 100.0));
    input.queue_touch(2, TouchPhase::Moved, at(250.0, 100.0));
    frame(&mut input, 0.1);
    assert_eq!(
        find(input.gestures(), |g| matches!(g, Gesture::Pinch { .. })),
        Some(&Gesture::Pinch {
            scale: 2.0,
            centre: at(150.0, 100.0)
        })
    );

    // One finger lifts: the pinch ends with the second finger.
    input.queue_touch(1, TouchPhase::Ended, at(50.0, 100.0));
    frame(&mut input, 0.2);
    assert!(find(input.gestures(), |g| matches!(g, Gesture::Pinch { .. })).is_none());
}

#[test]
fn reusing_a_pinch_contact_between_frames_starts_a_fresh_scale() {
    for phase in [TouchPhase::Ended, TouchPhase::Cancelled] {
        let mut input = actions();
        input.queue_touch(1, TouchPhase::Started, Vec2::ZERO);
        input.queue_touch(2, TouchPhase::Started, at(100., 0.));
        frame(&mut input, 0.);
        input.queue_touch(2, phase, at(100., 0.));
        input.queue_touch(2, TouchPhase::Started, at(300., 0.));
        frame(&mut input, 0.1);
        assert!(input.gestures().contains(&Gesture::Pinch {
            scale: 1.,
            centre: at(150., 0.),
        }));
        // An unrelated finger ending must leave the new baseline intact.
        input.queue_touch(3, TouchPhase::Started, at(80., 50.));
        input.queue_touch(3, phase, at(80., 50.));
        input.queue_touch(2, TouchPhase::Moved, at(450., 0.));
        frame(&mut input, 0.2);
        assert!(input.gestures().contains(&Gesture::Pinch {
            scale: 1.5,
            centre: at(225., 0.),
        }));
    }
}

#[test]
fn a_button_control_presses_and_releases_its_action() {
    let mut input = actions();
    let jump = input.action("jump");
    let mut controls = TouchControls::new();
    let button = controls.button(jump, ControlArea::circle(at(100.0, 100.0), 40.0));
    input.set_touch_controls(Some(controls));

    input.queue_touch(1, TouchPhase::Started, at(100.0, 100.0));
    frame(&mut input, 0.0);
    assert_eq!(input.state().pressed(jump), 1);
    assert!(input.state().held(jump));
    assert_eq!(input.touch(1).unwrap().control, Some(button));
    let controls = input.touch_controls().unwrap();
    assert_eq!(controls.state(button).unwrap().touch, Some(1));
    assert!(controls.state(button).unwrap().active);

    // Another finger outside the control falls through to the touch list.
    input.queue_touch(2, TouchPhase::Started, at(400.0, 400.0));
    frame(&mut input, 0.1);
    assert_eq!(input.touch(2).unwrap().control, None);
    assert_eq!(input.state().pressed(jump), 0);
    assert!(input.state().held(jump));

    input.queue_touch(1, TouchPhase::Ended, at(100.0, 100.0));
    frame(&mut input, 0.2);
    assert_eq!(input.state().released(jump), 1);
    assert!(!input.state().held(jump));
    assert_eq!(
        input.touch_controls().unwrap().state(button).unwrap().touch,
        None
    );
}

#[test]
fn removing_touch_controls_releases_once_and_leaves_gestures_working() {
    let mut input = actions();
    let jump = input.action("jump");
    let mut controls = TouchControls::new();
    let point = at(100.0, 100.0);
    controls.button(jump, ControlArea::circle(point, 40.0));
    input.set_touch_controls(Some(controls));
    input.queue_touch(1, TouchPhase::Started, point);
    frame(&mut input, 0.0);
    assert!(input.state().held(jump));

    input.set_touch_controls(None);
    frame(&mut input, 0.1);
    assert_eq!(input.state().released(jump), 1);
    input.queue_touch(1, TouchPhase::Ended, point);
    input.queue_touch(2, TouchPhase::Started, point);
    input.queue_touch(2, TouchPhase::Ended, point);
    frame(&mut input, 0.2);
    assert_eq!(input.state().released(jump), 0);
    assert!(matches!(input.gestures(), [Gesture::Tap { id: 2, .. }]));
}

#[test]
fn a_tap_on_a_button_control_presses_and_releases_within_one_frame() {
    let mut input = actions();
    let jump = input.action("jump");
    let mut controls = TouchControls::new();
    controls.button(jump, ControlArea::rect(at(100.0, 100.0), at(80.0, 80.0)));
    input.set_touch_controls(Some(controls));

    input.queue_touch(7, TouchPhase::Started, at(100.0, 100.0));
    input.queue_touch(7, TouchPhase::Ended, at(100.0, 100.0));
    frame(&mut input, 0.0);
    let value = input.state().get(jump);
    assert_eq!((value.edges.pressed, value.edges.released), (1, 1));
    assert!(!value.held);
}

#[test]
fn a_stick_clamps_and_applies_its_dead_zone() {
    let mut input = actions();
    let movement = input.action("move");
    // Movement goes on after its context was off. Without this it would wait for a new touch.
    input.set_handoff(movement, Handoff::Carry).unwrap();
    let mut controls = TouchControls::new();
    let stick = controls.stick(
        movement,
        ControlArea::circle(at(200.0, 200.0), 180.0),
        100.0,
        DeadZone {
            inner: 0.2,
            outer: 1.0,
        },
    );
    input.set_touch_controls(Some(controls));

    // Inside the dead zone the action stays neutral.
    input.queue_touch(1, TouchPhase::Started, at(205.0, 200.0));
    frame(&mut input, 0.0);
    assert_eq!(input.state().axis(movement), Vec2::ZERO);
    assert!(!input.state().held(movement));

    // Half deflection, with the dead zone taken off: 0.6 becomes 0.5.
    input.queue_touch(1, TouchPhase::Moved, at(260.0, 200.0));
    frame(&mut input, 0.1);
    assert!(input.state().axis(movement).abs_diff_eq(at(0.5, 0.0), 1e-6));
    assert!(input.state().held(movement));
    let state = input.touch_controls().unwrap().state(stick).unwrap();
    assert_eq!(state.value, at(60.0, 0.0));
    assert!(state.axis.abs_diff_eq(at(0.5, 0.0), 1e-6));

    // Past the radius the touch still belongs to the stick, and its value clamps.
    input.queue_touch(1, TouchPhase::Moved, at(500.0, 200.0));
    frame(&mut input, 0.2);
    assert_eq!(input.state().axis(movement), Vec2::X);

    // A control drives nothing while its context is off.
    let context = input.context("match").unwrap();
    input.set_context(context, false);
    frame(&mut input, 0.3);
    assert!(!input.state().held(movement));
    assert_eq!(input.state().axis(movement), Vec2::ZERO);
    input.set_context(context, true);
    frame(&mut input, 0.4);
    assert_eq!(input.state().axis(movement), Vec2::X);

    input.queue_touch(1, TouchPhase::Ended, at(500.0, 200.0));
    frame(&mut input, 0.5);
    assert!(!input.state().held(movement));
    assert_eq!(input.state().released(movement), 1);
}

#[test]
fn an_off_centre_touch_starts_a_drag_pad_without_edges() {
    let mut input = actions();
    let aim = input.action("aim");
    let mut controls = TouchControls::new();
    controls.drag_pad(aim, ControlArea::circle(at(200., 200.), 100.), 100.);
    input.set_touch_controls(Some(controls));

    input.queue_touch(1, TouchPhase::Started, at(250., 200.));
    frame(&mut input, 0.);
    let tick = input.tick_latch().consume();
    for state in [input.state(), tick.state()] {
        assert_eq!(state.axis(aim), Vec2::ZERO);
        assert_eq!((state.pressed(aim), state.released(aim)), (0, 0));
    }
    input.queue_touch(1, TouchPhase::Moved, at(225., 200.));
    frame(&mut input, 0.1);
    assert_eq!(input.state().axis(aim), at(-0.25, 0.));
    assert_eq!(input.state().pressed(aim), 1);
}

#[test]
fn a_drag_pad_reports_the_raw_pull_and_feeds_its_action() {
    let mut input = actions();
    let aim = input.action("aim");
    let mut controls = TouchControls::new();
    let pad = controls.drag_pad(aim, ControlArea::circle(at(200.0, 200.0), 150.0), 100.0);
    input.set_touch_controls(Some(controls));

    input.queue_touch(1, TouchPhase::Started, at(200.0, 200.0));
    frame(&mut input, 0.0);
    assert_eq!(input.state().axis(aim), Vec2::ZERO);
    input.queue_touch(1, TouchPhase::Moved, at(230.0, 180.0));
    frame(&mut input, 0.1);
    let state = input.touch_controls().unwrap().state(pad).unwrap();
    assert!(state.value.abs_diff_eq(at(30.0, -20.0), 1e-6));
    assert!(state.axis.abs_diff_eq(at(0.3, -0.2), 1e-6));
    assert!(input.state().axis(aim).abs_diff_eq(at(0.3, -0.2), 1e-6));

    // The raw pull is available even when the action value clamps.
    input.queue_touch(1, TouchPhase::Moved, at(400.0, 200.0));
    frame(&mut input, 0.2);
    let state = input.touch_controls().unwrap().state(pad).unwrap();
    assert_eq!(state.value, at(200.0, 0.0));
    assert_eq!(state.axis, Vec2::X);
    assert_eq!(input.state().axis(aim), Vec2::X);
}

#[test]
fn an_anchored_control_follows_the_screen_size() {
    let mut input = actions();
    let jump = input.action("jump");
    let mut controls = TouchControls::new();
    let button = controls.button(
        jump,
        ControlArea::circle_at(
            ControlAnchor::Edge {
                edge: ScreenEdge::Bottom,
                margin: 60.0,
                along: 700.0,
            },
            40.0,
        ),
    );
    controls.set_screen(at(800.0, 600.0));
    input.set_touch_controls(Some(controls));

    input.queue_touch(1, TouchPhase::Started, at(700.0, 540.0));
    frame(&mut input, 0.0);
    assert_eq!(input.touch(1).unwrap().control, Some(button));
    assert_eq!(input.state().pressed(jump), 1);

    // The same point misses once the screen grows: the control moved with the edge.
    input.queue_touch(1, TouchPhase::Ended, at(700.0, 540.0));
    frame(&mut input, 0.1);
    input
        .touch_controls_mut()
        .unwrap()
        .set_screen(at(800.0, 800.0));
    input.queue_touch(2, TouchPhase::Started, at(700.0, 540.0));
    frame(&mut input, 0.2);
    assert_eq!(input.touch(2).unwrap().control, None);
    assert_eq!(input.state().pressed(jump), 0);
    input.queue_touch(2, TouchPhase::Ended, at(700.0, 540.0));
    frame(&mut input, 0.3);
    input.queue_touch(3, TouchPhase::Started, at(700.0, 740.0));
    frame(&mut input, 0.4);
    assert_eq!(input.touch(3).unwrap().control, Some(button));
}

#[test]
fn a_touch_captured_by_a_control_does_not_click() {
    let mut input = actions();
    let fire = input.action("fire");
    let jump = input.action("jump");
    let mut controls = TouchControls::new();
    controls.button(jump, ControlArea::circle(at(100.0, 100.0), 40.0));
    input.set_touch_controls(Some(controls));

    input.queue_touch(1, TouchPhase::Started, at(100.0, 100.0));
    frame(&mut input, 0.0);
    assert!(input.state().held(jump));
    assert_eq!(input.cursor_pixels(), None);
    assert_eq!(input.state().pressed(fire), 0);

    input.queue_touch(1, TouchPhase::Moved, at(120.0, 140.0));
    frame(&mut input, 0.1);
    assert_eq!(input.cursor_pixels(), None);
    assert!(input.state().held(jump));

    input.queue_touch(1, TouchPhase::Ended, at(120.0, 140.0));
    frame(&mut input, 0.2);
    assert_eq!(input.state().released(fire), 0);
    assert_eq!(input.state().released(jump), 1);
}

#[test]
fn an_unconsumed_first_finger_still_emulates_the_mouse() {
    let mut input = actions();
    let fire = input.action("fire");
    let jump = input.action("jump");
    let mut controls = TouchControls::new();
    controls.button(jump, ControlArea::circle(at(100.0, 100.0), 40.0));
    input.set_touch_controls(Some(controls));

    input.queue_touch(1, TouchPhase::Started, at(400.0, 400.0));
    frame(&mut input, 0.0);
    assert_eq!(input.state().pressed(fire), 1);
    assert_eq!(input.cursor_pixels(), Some(at(400.0, 400.0)));
    input.queue_touch(1, TouchPhase::Moved, at(420.0, 410.0));
    frame(&mut input, 0.1);
    assert_eq!(input.cursor_pixels(), Some(at(420.0, 410.0)));
    input.queue_touch(1, TouchPhase::Ended, at(420.0, 410.0));
    frame(&mut input, 0.2);
    assert_eq!(input.state().released(fire), 1);

    // The first finger that a control captured is skipped: the next free one points.
    input.queue_touch(1, TouchPhase::Started, at(100.0, 100.0));
    frame(&mut input, 0.3);
    input.queue_touch(2, TouchPhase::Started, at(400.0, 400.0));
    frame(&mut input, 0.4);
    assert_eq!(input.cursor_pixels(), Some(at(400.0, 400.0)));
    assert_eq!(input.state().pressed(fire), 1);
}

#[test]
fn touch_mouse_emulation_can_be_turned_off() {
    let mut input = actions();
    let fire = input.action("fire");
    assert!(input.touch_mouse_emulation());
    input.set_touch_mouse_emulation(false);
    assert!(!input.touch_mouse_emulation());
    input.queue_touch(1, TouchPhase::Started, at(400.0, 400.0));
    frame(&mut input, 0.0);
    assert_eq!(input.touches().count(), 1);
    assert_eq!(input.state().pressed(fire), 0);
    assert_eq!(input.cursor_pixels(), None);
    input.queue_touch(1, TouchPhase::Ended, at(400.0, 400.0));
    frame(&mut input, 0.1);
    assert_eq!(input.state().released(fire), 0);

    // Turning it off mid-touch lets go of the button the pointer held.
    input.set_touch_mouse_emulation(true);
    input.queue_touch(2, TouchPhase::Started, at(400.0, 400.0));
    frame(&mut input, 0.2);
    assert_eq!(input.state().pressed(fire), 1);
    input.set_touch_mouse_emulation(false);
    frame(&mut input, 0.3);
    assert_eq!(input.state().released(fire), 1);
    assert!(!input.state().held(fire));
}

#[test]
fn a_cancelled_touch_releases_its_control_and_its_captured_actions() {
    let mut input = actions();
    let movement = input.action("move");
    let fire = input.action("fire");
    let mut controls = TouchControls::new();
    let stick = controls.stick(
        movement,
        ControlArea::circle(at(200.0, 200.0), 180.0),
        100.0,
        DeadZone {
            inner: 0.2,
            outer: 1.0,
        },
    );
    input.set_touch_controls(Some(controls));

    input.queue_touch(1, TouchPhase::Started, at(300.0, 200.0));
    frame(&mut input, 0.0);
    assert!(input.state().held(movement));
    input.queue_touch(1, TouchPhase::Cancelled, at(300.0, 200.0));
    frame(&mut input, 0.1);
    assert!(!input.state().held(movement));
    assert_eq!(input.state().released(movement), 1);
    assert_eq!(input.state().axis(movement), Vec2::ZERO);
    assert!(input.touches().next().is_none());
    assert_eq!(
        input.touch_controls().unwrap().state(stick).unwrap().touch,
        None
    );
    assert_eq!(input.cursor_pixels(), None);

    // A cancelled pointer releases the button without moving the cursor onto anything.
    input.queue_touch(2, TouchPhase::Started, at(400.0, 400.0));
    frame(&mut input, 0.2);
    assert!(input.state().held(fire));
    input.queue_touch(2, TouchPhase::Cancelled, at(400.0, 400.0));
    frame(&mut input, 0.3);
    assert!(!input.state().held(fire));
    assert_eq!(input.state().released(fire), 1);
    assert_eq!(input.cursor_pixels(), None);
    assert_eq!(input.touches_ended()[0].phase, TouchPhase::Cancelled);
}

#[test]
fn losing_focus_lets_go_of_every_touch_and_control() {
    let mut input = actions();
    let movement = input.action("move");
    let mut controls = TouchControls::new();
    controls.stick(
        movement,
        ControlArea::circle(at(200.0, 200.0), 180.0),
        100.0,
        DeadZone {
            inner: 0.2,
            outer: 1.0,
        },
    );
    input.set_touch_controls(Some(controls));
    input.queue_touch(1, TouchPhase::Started, at(300.0, 200.0));
    frame(&mut input, 0.0);
    assert!(input.state().held(movement));

    input.set_focused(false);
    frame(&mut input, 0.1);
    assert!(!input.state().held(movement));
    assert_eq!(input.state().axis(movement), Vec2::ZERO);
    assert!(input.touches().next().is_none());
    assert!(input.gestures().is_empty());
    input.set_focused(true);
    frame(&mut input, 0.2);
    assert!(!input.state().held(movement));
}

#[test]
fn the_finger_that_stands_in_for_the_mouse_reports_keyboard_and_mouse() {
    let mut input = actions();
    input.queue_touch(1, TouchPhase::Started, at(10.0, 20.0));
    frame(&mut input, 1.0);
    assert_eq!(input.last_device(), DeviceClass::KeyboardMouse);

    input.queue_touch(2, TouchPhase::Started, at(200.0, 20.0));
    frame(&mut input, 1.1);
    assert_eq!(
        input.last_device(),
        DeviceClass::Touch,
        "a second finger is touch"
    );

    input.queue_touch(2, TouchPhase::Ended, at(200.0, 20.0));
    input.queue_touch(1, TouchPhase::Ended, at(10.0, 20.0));
    frame(&mut input, 1.2);
    input.set_touch_mouse_emulation(false);
    input.queue_touch(3, TouchPhase::Started, at(10.0, 20.0));
    frame(&mut input, 1.3);
    assert_eq!(
        input.last_device(),
        DeviceClass::Touch,
        "without emulation every finger is touch"
    );
}
#[test]
fn capture_drains_gameplay_edges_and_retains_pointer() {
    let mut input = actions();
    let fire = input.action("fire");
    input.set_cursor_pixels(Some(Vec2::ONE));
    input.set_action(fire, true, Vec2::ZERO);
    assert_eq!(input.capture_actions().pressed(fire), 1);
    assert_eq!(input.cursor_pixels(), None);
    assert!(!input.state().held(fire));
    assert!(!input.tick_latch().consume().state().held(fire));
    frame(&mut input, 1.);
    let next = input.capture_actions();
    assert!(next.held(fire));
    assert_eq!(next.pressed(fire), 0);
    frame(&mut input, 2.);
    assert_eq!(input.tick_latch().consume().state().pressed(fire), 0);
}

#[test]
fn capture_drains_touch_and_cursor() {
    let mut input = actions();
    input.queue_touch(1, TouchPhase::Started, Vec2::ONE);
    frame(&mut input, 1.);
    assert!(input.touch(1).is_some());
    assert!(input.cursor_pixels().is_some());
    input.capture_actions();
    assert!(input.touches_started().is_empty());
    assert!(input.touch(1).is_none());
    assert_eq!(input.cursor_state(false, true).pixels, None);
    input.queue_touch(1, TouchPhase::Ended, Vec2::ONE);
    frame(&mut input, 1.1);
    input.capture_actions();
    assert!(input.touches_ended().is_empty());
    assert!(input.gestures().is_empty());
}

#[test]
fn a_finger_held_through_a_context_switch_follows_the_handoff() {
    // Off and on again within one frame, and with frames in between.
    for frames in [0, 2] {
        let mut input = actions();
        let (jump, movement) = (input.action("jump"), input.action("move"));
        input.set_handoff(movement, Handoff::Carry).unwrap();
        let mut controls = TouchControls::new();
        controls.button(jump, ControlArea::circle(at(100.0, 100.0), 40.0));
        controls.stick(
            movement,
            ControlArea::circle(at(400.0, 100.0), 80.0),
            100.0,
            DeadZone {
                inner: 0.2,
                outer: 1.0,
            },
        );
        input.set_touch_controls(Some(controls));
        input.queue_touch(1, TouchPhase::Started, at(100.0, 100.0));
        input.queue_touch(2, TouchPhase::Started, at(400.0, 100.0));
        input.queue_touch(2, TouchPhase::Moved, at(460.0, 100.0));
        frame(&mut input, 0.0);
        assert!(input.state().held(jump) && input.state().held(movement));

        let game = input.context("match").unwrap();
        input.set_context(game, false);
        for step in 0..frames {
            frame(&mut input, 0.1 + f64::from(step) * 0.1);
            assert!(!input.state().held(jump) && !input.state().held(movement));
        }
        input.set_context(game, true);
        frame(&mut input, 0.5);
        // The button waits for a new press. Movement goes on without one.
        assert!(!input.state().held(jump), "after {frames} frames");
        assert_eq!(input.state().pressed(jump), 0);
        assert!(input.state().held(movement));
        assert_eq!(input.state().pressed(movement), 0);

        input.queue_touch(1, TouchPhase::Ended, at(100.0, 100.0));
        frame(&mut input, 0.6);
        input.queue_touch(3, TouchPhase::Started, at(100.0, 100.0));
        frame(&mut input, 0.7);
        assert_eq!(input.state().pressed(jump), 1);
    }
}

#[test]
fn a_menu_over_a_control_gets_the_tap_while_the_controls_context_is_off() {
    let mut input = Input::default();
    input
        .load_actions(&DataPath::from_bytes(
            "menu.json",
            br#"{"contexts":{
                "match":{"actions":{"jump":{"kind":"button"}}},
                "menu":{"actions":{"ui_pointer":{"kind":"button","bindings":[
                    {"device":"keyboard_mouse","control":"MouseLeft"}
                ]}}}
            }}"#
            .as_slice(),
            0,
        ))
        .unwrap();
    let (jump, pointer) = (input.action("jump"), input.action("ui_pointer"));
    let mut controls = TouchControls::new();
    controls.button(jump, ControlArea::circle(at(100.0, 100.0), 40.0));
    input.set_touch_controls(Some(controls));
    let game = input.context("match").unwrap();
    for (step, playing) in [(0.0, false), (1.0, true)] {
        input.set_context(game, playing);
        input.queue_touch(1, TouchPhase::Started, at(100.0, 100.0));
        frame(&mut input, step);
        assert_eq!(input.state().pressed(jump), u32::from(playing));
        assert_eq!(input.state().pressed(pointer), u32::from(!playing));
        let place = (!playing).then_some(at(100.0, 100.0));
        assert_eq!(input.pointer_touch().map(|finger| finger.position), place);
        input.queue_touch(1, TouchPhase::Ended, at(100.0, 100.0));
        frame(&mut input, step + 0.1);
    }
}

#[test]
fn reinstalling_a_clone_starts_without_captures() {
    let mut input = actions();
    let jump = input.action("jump");
    let mut controls = TouchControls::new();
    let point = at(100.0, 100.0);
    let button = controls.button(jump, ControlArea::circle(point, 40.0));
    input.set_touch_controls(Some(controls));
    input.queue_touch(1, TouchPhase::Started, point);
    frame(&mut input, 0.0);
    assert!(input.state().held(jump));
    let copy = input.touch_controls().unwrap().clone();
    input.set_touch_controls(None);
    input.queue_touch(1, TouchPhase::Ended, point);
    frame(&mut input, 0.1);
    input.set_touch_controls(Some(copy));
    for time in [0.2, 0.3] {
        frame(&mut input, time);
        assert!(!input.state().held(jump));
    }
    input.queue_touch(2, TouchPhase::Started, point);
    frame(&mut input, 0.4);
    assert_eq!(
        input.touch_controls().unwrap().state(button).unwrap().touch,
        Some(2)
    );
}
