use super::*;
use amper_input::{GamepadGlyph, Input};
use std::{
    cell::{Cell, RefCell},
    path::Path,
};

#[derive(Default)]
struct FakeSteam {
    controllers: Vec<u64>,
    manifest_ready: bool,
    firing: Vec<u64>,
    frames: Cell<u32>,
    activated: RefCell<BTreeMap<u64, u64>>,
}

impl ActionApi for FakeSteam {
    fn run_frame(&self) {
        self.frames.set(self.frames.get() + 1);
    }

    fn controllers(&self) -> impl Iterator<Item = u64> {
        self.controllers.iter().copied()
    }

    fn set_handle(&self, name: &str) -> u64 {
        match (self.manifest_ready, name) {
            (true, "match") => 10,
            (true, "menu") => 20,
            _ => 0,
        }
    }

    fn action_handle(&self, name: &str, kind: ActionKind) -> u64 {
        match (name, kind) {
            ("fire", ActionKind::Button) => 11,
            ("move", ActionKind::Axis2) => 12,
            ("throttle", ActionKind::Axis1) => 13,
            ("confirm", ActionKind::Button) => 21,
            _ => 0,
        }
    }

    fn activate(&self, controller: u64, set: u64) {
        self.activated.borrow_mut().insert(controller, set);
    }

    fn sample(&self, controller: u64, action: u64, kind: ActionKind) -> Option<[f32; 2]> {
        let set = self.activated.borrow().get(&controller).copied();
        match (set, action, kind) {
            (Some(10), 11, ActionKind::Button) => {
                Some([f32::from(self.firing.contains(&controller)), 0.0])
            }
            (Some(10), 12, ActionKind::Axis2) => Some([0.3, -0.4]),
            (Some(10), 13, ActionKind::Axis1) => Some([0.6, 0.0]),
            (Some(20), 21, ActionKind::Button) => Some([1.0, 0.0]),
            _ => None,
        }
    }

    fn origin(&self, controller: u64, set: u64, action: u64, _: ActionKind) -> Option<u32> {
        (self.activated.borrow().get(&controller) == Some(&set))
            .then_some((100 * controller + action) as u32)
    }

    fn glyph_path(&self, origin: u32) -> Option<Arc<Path>> {
        (origin == 711).then(|| Arc::from(Path::new("steam/fire.png")))
    }
}

fn poll(input: &mut Input, mapping: &mut ActionMapping, steam: &FakeSteam) {
    input.poll_gamepads_with(true, |set, frame| mapping.poll(steam, set, frame));
    input.sample(Default::default());
}

#[test]
fn mapped_sets_publish_actions_and_glyphs_from_the_selected_controller() {
    let mut input = Input::default();
    input
        .load_actions(&amper_client_core::DataPath::from_bytes(
            "steam-actions.json",
            br#"{"contexts":{
                "match":{"actions":{
                    "fire":{"kind":"button","bindings":[{"device":"gamepad","control":"RightTrigger2"}]},
                    "move":{"kind":"axis2"},
                    "throttle":{"kind":"axis1"},
                    "keyboard_only":{"kind":"button"}
                }},
                "menu":{"active":false,"priority":1,"actions":{"confirm":{"kind":"button"}}}
            }}"#.as_slice(),
            0,
        ))
        .unwrap();
    let fire = input.action("fire");
    let movement = input.action("move");
    let throttle = input.action("throttle");
    let confirm = input.action("confirm");
    let menu = input.context("menu").unwrap();

    let mut mapping = ActionMapping::default();
    let mut steam = FakeSteam {
        controllers: vec![7, 9],
        ..Default::default()
    };
    poll(&mut input, &mut mapping, &steam);
    assert!(steam.activated.borrow().is_empty());
    assert_eq!(
        input.gamepad_glyph(fire),
        Some(GamepadGlyph::Generic("RightTrigger2"))
    );

    steam.manifest_ready = true;
    steam.firing.push(7);
    poll(&mut input, &mut mapping, &steam);
    assert_eq!(input.state().pressed(fire), 1);
    assert_eq!(input.state().axis(movement).to_array(), [0.3, -0.4]);
    assert_eq!(input.state().axis(throttle).to_array(), [0.6, 0.0]);
    assert_eq!(
        input.gamepad_glyph(fire),
        Some(GamepadGlyph::Platform {
            origin: 711,
            path: Some(Path::new("steam/fire.png"))
        })
    );

    steam.controllers.swap(0, 1);
    poll(&mut input, &mut mapping, &steam);
    assert_eq!(input.state().pressed(fire), 0);
    assert_eq!(input.state().released(fire), 0);
    assert_eq!(
        input.gamepad_glyph(fire),
        Some(GamepadGlyph::Platform {
            origin: 711,
            path: Some(Path::new("steam/fire.png")),
        })
    );

    // Another controller becomes active even while the first is holding the
    // same action. Its new press is distinct from the old controller's release.
    steam.firing.push(9);
    poll(&mut input, &mut mapping, &steam);
    assert_eq!(input.state().pressed(fire), 1);
    assert_eq!(input.state().released(fire), 1);
    assert_eq!(
        input.gamepad_glyph(fire),
        Some(GamepadGlyph::Platform {
            origin: 911,
            path: None,
        })
    );
    let tick = input.tick_latch().consume();
    assert_eq!(tick.get(fire).pressed, 2);
    assert_eq!(tick.get(fire).released, 1);

    input.set_context(menu, true);
    steam.controllers.retain(|&controller| controller != 9);
    poll(&mut input, &mut mapping, &steam);
    assert!(input.state().held(confirm));
    assert!(!input.state().held(movement));
    assert_eq!(input.gamepad_glyph(fire), None);
    assert_eq!(
        input.gamepad_glyph(confirm),
        Some(GamepadGlyph::Platform {
            origin: 721,
            path: None
        })
    );

    steam.controllers.clear();
    poll(&mut input, &mut mapping, &steam);
    assert_eq!(input.state().released(confirm), 1);
    assert_eq!(
        input.gamepad_glyph(fire),
        Some(GamepadGlyph::Generic("RightTrigger2"))
    );
    assert_eq!(steam.frames.get(), 6);
}
