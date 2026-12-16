use amper_ui::{Ui, UiInput, UiScale, online::*};
#[test]
fn entry_focus_and_touch() {
    for size in [[390, 844], [1280, 720], [1920, 1080]] {
        let mut ui = Ui::default();
        ui.set_scale_policy(UiScale::Auto);
        let kit = Screens::load(&mut ui, DUSK).unwrap();
        let screen = kit.screen(Page::Welcome);
        ui.push(screen);
        ui.layout(size);
        ui.input(UiInput::Accept);
        assert_eq!(ui.action_name(ui.actions()[0].name), Some("online.sign_in"));
    }
}

#[test]
fn isolated_assets_and_input_paths() {
    use amper_client_core::DataPath;
    use amper_ui::{Direction, LayerName};
    for theme in [CLAY, DUSK] {
        let mut ui = Ui::default();
        let legacy=ui.load_screen(&DataPath::from_bytes("legacy.json",br#"{"screen":"legacy","default_focus":"original","layer":"menu","root":{"button":{"id":"original","label":"Start","style":{"size":[200,80]},"on":{"activate":"play"}}}}"#.to_vec(),0)).unwrap();
        ui.push(legacy);
        ui.layout([1280, 720]);
        let original = ui.node(legacy, "original").unwrap();
        let before = ui.node_rect(original).unwrap();
        let kit = Screens::load(&mut ui, theme).unwrap();
        ui.layout([1280, 720]);
        assert_eq!(ui.top(LayerName::Menu), Some(legacy));
        assert_eq!(ui.node_rect(original).unwrap().size, before.size);
        ui.input(UiInput::Accept);
        assert_eq!(ui.action_name(ui.actions()[0].name), Some("play"));
        ui.pop(LayerName::Menu);
        ui.set_scale_policy(UiScale::Auto);
        for size in [[390, 844], [1280, 720], [1920, 1080]] {
            for page in PAGES {
                let id = kit.screen(page);
                ui.push(id);
                kit.tick(&mut ui, page, 0.3);
                ui.layout(size);
                let target = match page {
                    Page::Welcome => "guest",
                    Page::Hub => "lobby",
                    Page::Match => "play",
                    Page::Lobby => "ready",
                    Page::EnterCode => "paste",
                    Page::Credentials => "submit",
                    Page::ShareCode => "copy",
                    Page::ReadyCheck | Page::Invite => "accept",
                    Page::Queue => "cancel",
                    Page::Reconnect => "reconnect",
                    Page::Error => "recover",
                    _ => "back",
                };
                let rect = ui.node_rect(ui.node(id, target).unwrap()).unwrap();
                assert!(
                    rect.size.y >= 44.
                        && rect.min.x >= 0.
                        && rect.min.y >= 0.
                        && rect.min.x + rect.size.x <= size[0] as f32
                        && rect.min.y + rect.size.y <= size[1] as f32,
                    "{page:?} {rect:?}"
                );
                ui.clear_actions();
                if page == Page::Hub && size[0] == 390 {
                    ui.input(UiInput::Move(Direction::Down));
                    ui.input(UiInput::Accept);
                } else {
                    ui.input(UiInput::Pointer(rect.center()));
                    ui.input(UiInput::Press);
                    ui.input(UiInput::Release);
                }
                assert!(
                    ui.actions().iter().any(
                        |a| ui.action_name(a.name) == Some(format!("online.{target}").as_str())
                    ),
                    "{page:?}"
                );
                ui.pop(if page == Page::Invite {
                    LayerName::Modal
                } else {
                    LayerName::Menu
                });
            }
        }
    }
}

#[test]
fn party_and_lobby_actions_carry_the_slot_and_respect_host_controls() {
    use amper_ui::LayerName;
    let mut ui = Ui::default();
    ui.set_scale_policy(UiScale::Auto);
    let kit = Screens::load(&mut ui, DUSK).unwrap();
    let hub = kit.screen(Page::Hub);
    ui.push(hub);
    kit.party(&mut ui, &["You", "Kai"], 5);
    ui.layout([390, 844]);
    let slot = ui.node_rect(ui.node(hub, "party_slot").unwrap()).unwrap();
    assert!(slot.size.x >= 44. && slot.size.y >= 44.);
    ui.push(kit.screen(Page::Invite));
    ui.layout([390, 844]);
    ui.input(UiInput::Accept);
    assert_eq!(ui.action_name(ui.actions()[0].name), Some("online.accept"));
    ui.clear_actions();
    ui.pop(LayerName::Modal);
    ui.layout([390, 844]);
    ui.input(UiInput::Accept);
    assert_eq!(ui.action_name(ui.actions()[0].name), Some("online.queue"));
    ui.pop(LayerName::Menu);
    let lobby = kit.screen(Page::Lobby);
    ui.push(lobby);
    let rows = [LobbyRow {
        team: "A",
        name: "Kai",
        faction: "Dawn",
        ready: true,
    }];
    kit.lobby(&mut ui, &rows, false, false, true);
    ui.layout([390, 844]);
    assert!(
        ui.node(lobby, "start")
            .and_then(|n| ui.node_rect(n))
            .is_none()
    );
    kit.lobby(&mut ui, &rows, false, true, true);
    ui.layout([390, 844]);
    for name in ["team", "faction", "fill", "start"] {
        ui.clear_actions();
        let rect = ui.node_rect(ui.node(lobby, name).unwrap()).unwrap();
        assert!(rect.size.x >= 44. && rect.size.y >= 44.);
        ui.input(UiInput::Pointer(rect.center()));
        ui.input(UiInput::Press);
        ui.input(UiInput::Release);
        let a = ui.actions().first().unwrap();
        assert_eq!(
            ui.action_name(a.name),
            Some(format!("online.{name}").as_str())
        );
        if matches!(name, "team" | "faction") {
            assert_eq!(a.index, Some(0));
        }
    }
}

#[test]
fn invite_uses_the_visible_friend_index() {
    let mut ui = Ui::default();
    ui.set_scale_policy(UiScale::Auto);
    let kit = Screens::load(&mut ui, CLAY).unwrap();
    let screen = kit.screen(Page::Social);
    ui.push(screen);
    kit.friends(
        &mut ui,
        &[FriendRow {
            id: 42,
            name: "Sol",
            presence: "Online",
        }],
    );
    ui.layout([390, 844]);
    let rect = ui.node_rect(ui.node(screen, "invite").unwrap()).unwrap();
    ui.input(UiInput::Pointer(rect.center()));
    ui.input(UiInput::Press);
    ui.input(UiInput::Release);
    let action = ui.actions().first().unwrap();
    assert_eq!(ui.action_name(action.name), Some("online.invite"));
    assert_eq!(action.index, Some(0));
    kit.friends(&mut ui, &[]);
    ui.layout([390, 844]);
    assert!(
        ui.node(screen, "invite")
            .and_then(|n| ui.node_rect(n))
            .is_none()
    );
}
