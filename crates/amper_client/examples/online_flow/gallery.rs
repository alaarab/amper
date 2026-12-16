use amper_client::{
    DataPath, Error,
    app::{Game, PresentCx, SimCx, UiCx},
    headless::{Gpu, Headless, HeadlessConfig},
    ui::{LayerName, UiScale, online::*},
};
use amper_net::flow::{Failure, PlayerLoad, Progress, State};
use std::path::Path;

struct Gallery {
    screens: Screens,
    connection: Progress,
    loading: Vec<PlayerLoad>,
    next: Option<(Page, bool)>,
}
impl Game for Gallery {
    fn simulate(&mut self, _: &mut SimCx<'_>) {}
    fn present(&mut self, _: &mut PresentCx<'_>) {}
    fn ui(&mut self, cx: &mut UiCx<'_>) {
        let Some((page, countdown)) = self.next.take() else {
            return;
        };
        let ui = &mut *cx.ui;
        let kit = &self.screens;
        ui.pop(LayerName::Modal);
        ui.pop(LayerName::Menu);
        let party = super::party();
        let names: Vec<_> = party.members.iter().map(|m| m.name.as_str()).collect();
        if page == Page::Social {
            use amper_net::lobby::{Contact, List, Snapshot, SocialReply, Status};
            let list = List {
                code: "#71C98D54AC".into(),
                contacts: vec![
                    Contact {
                        account: 3,
                        name: "Sol".into(),
                        game: Some("Arena".into()),
                        status: Status::Friends,
                    },
                    Contact {
                        account: 4,
                        name: "Noor".into(),
                        game: None,
                        status: Status::Incoming,
                    },
                ],
                error: None,
            };
            let snapshot = Snapshot {
                friends: vec![],
                requests: vec![],
                party: None,
                invites: vec![],
            };
            amper_client::net::friends::Friends::default().show(
                kit,
                ui,
                "Garden",
                SocialReply::FriendsV1(list, snapshot),
            );
        }
        kit.party(ui, &names, 4);
        ui.model().set_text(kit.code, "K7M2");
        ui.model()
            .set_text(kit.invitation, "Sol invited you to a party.");
        ui.model().set_text(
            kit.notice,
            if countdown {
                "Kai is now party leader."
            } else {
                "Select + to invite a friend."
            },
        );
        ui.model().set_bool(kit.can_share, true);
        let lobby = super::lobby();
        let mut rows: Vec<_> = lobby
            .slots
            .iter()
            .map(|slot| LobbyRow {
                team: &slot.team,
                name: &slot.player.as_ref().unwrap().name,
                faction: &slot.faction,
                ready: slot.ready,
            })
            .collect();
        if !countdown {
            rows[1].ready = false;
            for team in ["A", "B"] {
                rows.push(LobbyRow {
                    team,
                    name: "Open",
                    faction: "Any",
                    ready: false,
                });
            }
        }
        kit.lobby(ui, &rows, true, true, false);
        match page {
            Page::ReadyCheck => kit.ready_time(ui, 12),
            Page::Queue => kit.queue_time(ui, 83),
            Page::Lobby => ui.model().set_text(
                kit.timer,
                if countdown {
                    "Starting in 3s"
                } else {
                    "Waiting for players…"
                },
            ),
            Page::Invite => ui.push(kit.screen(Page::Hub)),
            _ => {}
        }
        let loads: Vec<_> = self
            .loading
            .iter()
            .map(|row| {
                let p = row.progress.as_ref().unwrap();
                LoadRow {
                    name: &row.player.name,
                    task: if row.ready { "Ready" } else { &p.task },
                    done: p.done,
                    total: p.total,
                }
            })
            .collect();
        kit.loading(ui, &loads);
        let progress = &self.connection;
        kit.progress(ui, &progress.task, progress.done, progress.total);
        let (message, action) = Failure::Timeout.advice();
        ui.model().set_text(kit.message, message);
        ui.model().set_fmt(kit.recovery, format_args!("{action:?}"));
        ui.push(kit.screen(page));
        kit.tick(ui, page, 0.88);
    }
}

pub(super) fn capture(dir: &Path, history: &[State]) -> Result<(), Error> {
    let connection = history
        .iter()
        .find_map(|s| match s {
            State::Connecting(p) if p.done == 1 => Some(p),
            _ => None,
        })
        .expect("seat milestone");
    let loading = history
        .iter()
        .find_map(|s| match s {
            State::Loading(p)
                if p[0].ready && p[1].progress.as_ref().is_some_and(|v| v.done == 1) =>
            {
                Some(p)
            }
            _ => None,
        })
        .expect("font milestone");
    std::fs::create_dir_all(dir)?;
    for (name, theme) in [("dusk", DUSK), ("clay", CLAY)] {
        for size in [[1280, 720], [390, 844]] {
            let mut app = Headless::new(
                HeadlessConfig {
                    gpu: Gpu::Any,
                    size,
                    ..Default::default()
                },
                |cx| {
                    let font: &[u8] = include_bytes!("../assets/Inter-Regular.ttf");
                    cx.ui
                        .load_font(&DataPath::from_bytes("Inter.ttf", font, 0))?;
                    cx.ui.set_scale_policy(UiScale::Auto);
                    Ok(Gallery {
                        screens: Screens::load_shared(cx.ui, theme)?,
                        connection: connection.clone(),
                        loading: loading.clone(),
                        next: None,
                    })
                },
            )?;
            let pages = PAGES
                .into_iter()
                .map(|p| (p, false, format!("{p:?}")))
                .chain([
                    (Page::Lobby, true, "Countdown".into()),
                    (Page::Hub, true, "Handoff".into()),
                ]);
            for (page, countdown, label) in pages {
                if std::env::args()
                    .nth(2)
                    .is_some_and(|wanted| wanted != label)
                {
                    continue;
                }
                app.game().next = Some((page, countdown));
                app.step(4);
                let file = format!("{name}-{}x{}-{label}.png", size[0], size[1]);
                app.try_screenshot()?.save_png(dir.join(file))?;
            }
        }
    }
    Ok(())
}

#[test]
#[ignore = "requires an offscreen GPU"]
fn dormant_kit_preserves_existing_frame() -> Result<(), Error> {
    struct Legacy {
        load: bool,
    }
    impl Game for Legacy {
        fn simulate(&mut self, _: &mut SimCx<'_>) {}
        fn present(&mut self, _: &mut PresentCx<'_>) {}
        fn ui(&mut self, cx: &mut UiCx<'_>) {
            if std::mem::take(&mut self.load) {
                Screens::load(cx.ui, DUSK).unwrap();
            }
        }
    }
    let mut app = Headless::new(
        HeadlessConfig {
            gpu: Gpu::Any,
            size: [1280, 720],
            ..Default::default()
        },
        |cx| {
            let font: &[u8] = include_bytes!("../assets/Inter-Regular.ttf");
            cx.ui
                .load_font(&DataPath::from_bytes("Inter.ttf", font, 0))?;
            let screen=cx.ui.load_screen(&DataPath::from_bytes("legacy.json",br#"{
            "screen":"legacy","layer":"menu","default_focus":"begin",
            "root":{"button":{"id":"begin","label":"Start","style":{"size":[400,120],"background":[0.25,0.15,0.75],"font_size":48}}}
        }"#.to_vec(),0))?;
            cx.ui.push(screen);
            Ok(Legacy { load: false })
        },
    )?;
    app.step(4);
    let before = app.try_screenshot()?;
    app.game().load = true;
    app.step(4);
    assert!(before == app.try_screenshot()?);
    Ok(())
}
