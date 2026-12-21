//! Swallow gestures that began under the intro through their release.
use std::collections::BTreeSet;
use winit::{
    event::{Ime, MouseButton, TouchPhase, WindowEvent},
    keyboard::PhysicalKey,
};

#[derive(Default)]
pub(super) struct IntroInput {
    held: Gestures,
    interrupted: Gestures,
}
#[derive(Default)]
struct Gestures {
    keys: BTreeSet<PhysicalKey>,
    buttons: BTreeSet<MouseButton>,
    touches: BTreeSet<u64>,
}

impl IntroInput {
    // Focus loss can synthesize releases or omit them entirely. Retain their
    // identities without keeping text input blocked indefinitely.
    pub(super) fn interrupt(&mut self) {
        self.interrupted.keys.append(&mut self.held.keys);
        self.interrupted.buttons.append(&mut self.held.buttons);
        self.interrupted.touches.append(&mut self.held.touches);
    }

    pub(super) fn editing_blocked(&self, covered: bool) -> bool {
        covered || !self.held.keys.is_empty()
    }

    fn key(
        &mut self,
        key: PhysicalKey,
        down: bool,
        repeat: bool,
        synthetic: bool,
        covered: bool,
    ) -> Option<bool> {
        if !down {
            let consumed = self.held.keys.remove(&key);
            if synthetic && consumed {
                self.interrupted.keys.insert(key);
            }
            let stale = if synthetic {
                self.interrupted.keys.contains(&key)
            } else {
                self.interrupted.keys.remove(&key)
            };
            return (consumed || stale || covered).then_some(false);
        }
        if self.interrupted.keys.remove(&key) && (repeat || synthetic) {
            self.held.keys.insert(key);
            return Some(false);
        }
        if covered {
            let fresh = self.held.keys.insert(key);
            return Some(fresh && !synthetic && !repeat);
        }
        self.held.keys.contains(&key).then_some(false)
    }

    // None passes through, Some(false) consumes without requesting a skip.
    pub(super) fn intercept(&mut self, event: &WindowEvent, covered: bool) -> Option<bool> {
        match event {
            WindowEvent::KeyboardInput {
                event,
                is_synthetic,
                ..
            } => self.key(
                event.physical_key,
                event.state.is_pressed(),
                event.repeat,
                *is_synthetic,
                covered,
            ),
            WindowEvent::MouseInput { state, button, .. } => {
                let interrupted = self.interrupted.buttons.remove(button);
                if state.is_pressed() {
                    if covered {
                        return Some(self.held.buttons.insert(*button));
                    }
                    self.held.buttons.contains(button).then_some(false)
                } else {
                    (self.held.buttons.remove(button) || interrupted || covered).then_some(false)
                }
            }
            WindowEvent::Touch(t) => match t.phase {
                TouchPhase::Started => {
                    self.interrupted.touches.remove(&t.id);
                    if covered {
                        Some(self.held.touches.insert(t.id))
                    } else {
                        None
                    }
                }
                TouchPhase::Ended | TouchPhase::Cancelled => {
                    let stale = self.interrupted.touches.remove(&t.id);
                    (self.held.touches.remove(&t.id) || stale || covered).then_some(false)
                }
                TouchPhase::Moved => (covered
                    || self.held.touches.contains(&t.id)
                    || self.interrupted.touches.contains(&t.id))
                .then_some(false),
            },
            WindowEvent::Ime(Ime::Commit(_)) if self.editing_blocked(covered) => Some(false),
            WindowEvent::Ime(Ime::Preedit(text, _))
                if !text.is_empty() && self.editing_blocked(covered) =>
            {
                Some(false)
            }
            WindowEvent::Focused(false) => {
                self.interrupt();
                None
            }
            _ => None,
        }
    }
}

#[test]
fn intro_key_and_composition_lifetimes() {
    use winit::keyboard::KeyCode;
    let mut input = IntroInput::default();
    let key = PhysicalKey::Code(KeyCode::KeyR);
    for (repeat, synthetic) in [(true, false), (false, true), (false, false)] {
        assert_eq!(
            input.key(key, true, repeat, synthetic, true),
            Some(!repeat && !synthetic)
        );
        assert_eq!(input.key(key, true, true, false, false), Some(false));
        assert_eq!(
            input.intercept(&WindowEvent::Ime(Ime::Commit("r".into())), false),
            Some(false)
        );
        assert_eq!(input.key(key, false, false, false, false), Some(false));
    }
    assert_eq!(input.key(key, true, false, false, false), None);
    assert_eq!(
        input.intercept(&WindowEvent::Ime(Ime::Preedit("r".into(), None)), true),
        Some(false)
    );
    assert_eq!(
        input.intercept(&WindowEvent::Ime(Ime::Disabled), true),
        None
    );
    assert_eq!(input.intercept(&WindowEvent::Focused(false), true), None);
}

#[test]
fn intro_blur_keeps_consumed_gestures_through_refocus() {
    use winit::{
        event::{DeviceId, ElementState, Touch},
        keyboard::KeyCode,
    };
    let mut input = IntroInput::default();
    let key = PhysicalKey::Code(KeyCode::KeyA);
    let mouse = |state| WindowEvent::MouseInput {
        device_id: DeviceId::dummy(),
        state,
        button: MouseButton::Left,
    };
    let touch = |phase| {
        WindowEvent::Touch(Touch {
            device_id: DeviceId::dummy(),
            phase,
            location: Default::default(),
            force: None,
            id: 4,
        })
    };
    assert_eq!(input.key(key, true, false, true, true), Some(false));
    assert_eq!(
        input.intercept(&mouse(ElementState::Pressed), true),
        Some(true)
    );
    assert_eq!(
        input.intercept(&touch(TouchPhase::Started), true),
        Some(true)
    );
    assert_eq!(input.intercept(&WindowEvent::Focused(false), true), None);
    assert_eq!(input.key(key, false, false, true, false), Some(false));
    assert_eq!(input.intercept(&WindowEvent::Focused(true), false), None);
    assert_eq!(input.key(key, true, false, true, false), Some(false));
    assert_eq!(input.key(key, true, true, false, false), Some(false));
    assert_eq!(input.key(key, false, false, false, false), Some(false));
    assert_eq!(input.key(key, true, false, false, false), None);
    assert_eq!(
        input.intercept(&mouse(ElementState::Released), false),
        Some(false)
    );
    assert_eq!(
        input.intercept(&touch(TouchPhase::Ended), false),
        Some(false)
    );
    assert_eq!(input.intercept(&mouse(ElementState::Pressed), false), None);
    assert_eq!(input.intercept(&touch(TouchPhase::Started), false), None);
    assert_eq!(input.key(key, true, false, false, true), Some(true));
    input.interrupt();
    assert_eq!(input.key(key, true, false, false, false), None);
}
