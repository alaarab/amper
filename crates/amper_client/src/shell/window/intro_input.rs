//! Swallow gestures that began under the intro through their release.
use std::collections::BTreeSet;
use winit::{
    event::{Ime, MouseButton, TouchPhase, WindowEvent},
    keyboard::PhysicalKey,
};

#[derive(Default)]
pub(super) struct IntroInput {
    keys: BTreeSet<PhysicalKey>,
    buttons: BTreeSet<MouseButton>,
    touches: BTreeSet<u64>,
}

impl IntroInput {
    pub(super) fn editing_blocked(&self, covered: bool) -> bool {
        covered || !self.keys.is_empty()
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
            return (self.keys.remove(&key) || covered).then_some(false);
        }
        if covered {
            let fresh = self.keys.insert(key);
            return Some(fresh && !synthetic && !repeat);
        }
        self.keys.contains(&key).then_some(false)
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
                if state.is_pressed() {
                    if covered {
                        return Some(self.buttons.insert(*button));
                    }
                    self.buttons.contains(button).then_some(false)
                } else {
                    (self.buttons.remove(button) || covered).then_some(false)
                }
            }
            WindowEvent::Touch(t) => match t.phase {
                TouchPhase::Started if covered => Some(self.touches.insert(t.id)),
                TouchPhase::Ended | TouchPhase::Cancelled => {
                    (self.touches.remove(&t.id) || covered).then_some(false)
                }
                _ => (covered || self.touches.contains(&t.id)).then_some(false),
            },
            WindowEvent::Ime(Ime::Commit(_)) if self.editing_blocked(covered) => Some(false),
            WindowEvent::Ime(Ime::Preedit(text, _))
                if !text.is_empty() && self.editing_blocked(covered) =>
            {
                Some(false)
            }
            WindowEvent::Focused(false) => {
                self.keys.clear();
                self.buttons.clear();
                self.touches.clear();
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
