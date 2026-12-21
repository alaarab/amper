//! Party menu screens. Opt into UiScale::Auto and load a font before use.
use crate::{Kind, ScreenAssets, ScreenId, SlotId, Ui};
use amper_client_core::{DataPath, Error};
use serde_json::{Value, json};

/// Dark violet theme JSON for [Screens::load].
pub const DUSK: &str = include_str!("dusk.json");
/// Light cream theme JSON for [Screens::load].
pub const CLAY: &str = include_str!("clay.json");

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
/// One screen in the party menu.
pub enum Page {
    /// Choose an account or guest session.
    Welcome,
    /// Enter account credentials.
    Credentials,
    /// Wait for account authentication.
    SigningIn,
    /// Wait for a guest session.
    Guest,
    /// Manage the party.
    Hub,
    /// Respond to an invitation.
    Invite,
    /// Show matchmaking time.
    Queue,
    /// Type a room code.
    EnterCode,
    /// Display a code for others to copy.
    ShareCode,
    /// Wait for a room.
    Joining,
    /// Review seats and readiness.
    Lobby,
    /// Accept or decline a match.
    ReadyCheck,
    /// Wait for other players after accepting.
    Accepted,
    /// Show connection progress.
    Connecting,
    /// Show each participant’s loading progress.
    Loading,
    /// Show the active match screen.
    Match,
    /// Offer to resume a match.
    Reconnect,
    /// Explain a failure and offer recovery.
    Error,
    /// Pick a friend to invite.
    Social,
}
/// All 19 screens in declaration and loading order.
pub const PAGES: [Page; 19] = [
    Page::Welcome,
    Page::Credentials,
    Page::SigningIn,
    Page::Guest,
    Page::Hub,
    Page::Invite,
    Page::Queue,
    Page::EnterCode,
    Page::ShareCode,
    Page::Joining,
    Page::Lobby,
    Page::ReadyCheck,
    Page::Accepted,
    Page::Connecting,
    Page::Loading,
    Page::Match,
    Page::Reconnect,
    Page::Error,
    Page::Social,
];

/// One friend in the social panel.
pub struct FriendRow<'a> {
    /// Stable identifier from the social provider.
    pub id: u64,
    /// Display name.
    pub name: &'a str,
    /// Short presence label.
    pub presence: &'a str,
}

/// Display values for one lobby seat.
pub struct LobbyRow<'a> {
    /// Team label.
    pub team: &'a str,
    /// Occupant or vacancy label.
    pub name: &'a str,
    /// Faction label.
    pub faction: &'a str,
    /// Show “Ready” when true and a dash otherwise.
    pub ready: bool,
}

/// Display values for one participant’s loading bar.
pub struct LoadRow<'a> {
    /// Participant label.
    pub name: &'a str,
    /// Current operation.
    pub task: &'a str,
    /// Completed work, capped at the total for display.
    pub done: u64,
    /// Expected work in the same units. Zero or absent hides the percentage.
    pub total: Option<u64>,
}

/// Screen IDs and model slots owned by the [Ui] passed to [Self::load].
pub struct Screens {
    ids: Vec<(ScreenId, String)>,
    /// Account name input.
    pub username: SlotId,
    /// Password input.
    pub password: SlotId,
    /// Room code text.
    pub code: SlotId,
    /// Failure description, initially “The connection was interrupted.”.
    pub message: SlotId,
    /// Recovery button label, initially “Retry”.
    pub recovery: SlotId,
    /// Party hint, initially “Select + to invite a friend.”.
    pub notice: SlotId,
    /// Invitation text, initially “You have a party invitation.”.
    pub invitation: SlotId,
    /// Whether the local player hosts, initially false.
    pub is_host: SlotId,
    /// Whether the host can start, initially false.
    pub can_start: SlotId,
    /// Whether sharing is available.
    pub can_share: SlotId,
    /// Timer label, initially “Waiting for players…”.
    pub timer: SlotId,
    friends: SlotId,
    social_hint: SlotId,
    party: SlotId,
    lobby: SlotId,
    loading: SlotId,
    ready: SlotId,
    task: SlotId,
    fraction: SlotId,
}

impl Screens {
    /// Register the model fields and load all pages from theme JSON such as [DUSK] or [CLAY].
    /// Starts with “You” in a four-seat party and an empty lobby.
    pub fn load(ui: &mut Ui, theme: &str) -> Result<Self, Error> {
        Self::build(ui, theme, false)
    }

    /// Load the account-backed Social page with a name or code field and per-row actions.
    pub fn load_shared(ui: &mut Ui, theme: &str) -> Result<Self, Error> {
        Self::build(ui, theme, true)
    }

    fn build(ui: &mut Ui, theme: &str, shared: bool) -> Result<Self, Error> {
        if shared {
            ui.model().declare("online.target", Kind::Text);
            for key in ["first", "second", "third"] {
                ui.declare_item_field("online.friends", key, Kind::Text);
                ui.declare_item_field("online.friends", &format!("show_{key}"), Kind::Bool);
            }
        }
        let mut assets = ScreenAssets::default();
        assets.load_theme(&DataPath::from_bytes(
            "online/theme.json",
            theme.as_bytes().to_vec(),
            0,
        ))?;
        assets.load_fragment("online_button",&DataPath::from_bytes("online/button.json",br#"{
            "params":{"id":null,"label":null,"skin":null},
            "root":{"button":{"id":"{id}","label":"{label}","style":"{skin}","on":{"activate":"online.{id}"}}}
        }"#.to_vec(),0))?;
        for (list, fields) in [
            ("online.friends", &["name", "presence"][..]),
            ("online.party", &["name"][..]),
            ("online.lobby", &["team", "name", "faction", "status"][..]),
            ("online.loading", &["name", "task"][..]),
        ] {
            for field in fields {
                ui.declare_item_field(list, field, Kind::Text);
            }
        }
        ui.declare_item_field("online.loading", "value", Kind::Float);

        let mut slot = |key| ui.model().declare(key, Kind::Text);
        let mut kit = Self {
            ids: vec![],
            username: slot("online.name"),
            password: slot("online.password"),
            code: slot("online.code"),
            message: slot("online.message"),
            recovery: slot("online.recovery"),
            notice: slot("online.notice"),
            invitation: slot("online.invitation"),
            timer: slot("online.timer"),
            ready: slot("online.ready_label"),
            task: slot("online.task"),
            social_hint: slot("online.social_hint"),
            friends: ui.model().declare("online.friends", Kind::List),
            party: ui.model().declare("online.party", Kind::List),
            lobby: ui.model().declare("online.lobby", Kind::List),
            loading: ui.model().declare("online.loading", Kind::List),
            is_host: ui.model().declare("online.host", Kind::Bool),
            can_start: ui.model().declare("online.can_start", Kind::Bool),
            can_share: ui.model().declare("online.can_share", Kind::Bool),
            fraction: ui.model().declare("online.fraction", Kind::Float),
        };
        kit.friends(ui, &[]);
        kit.party(ui, &["You"], 4);
        kit.lobby(ui, &[], false, false, false);
        ui.model().set_text(kit.timer, "Waiting for players…");
        ui.model()
            .set_text(kit.notice, "Select + to invite a friend.");
        ui.model()
            .set_text(kit.invitation, "You have a party invitation.");
        kit.progress(ui, "Preparing the match", 0, None);
        ui.model()
            .set_text(kit.message, "The connection was interrupted.");
        ui.model().set_text(kit.recovery, "Retry");
        for page in PAGES {
            let doc = document(page, shared);
            let path = DataPath::from_bytes(
                format!("online/{page:?}.json"),
                doc.to_string().into_bytes(),
                0,
            );
            kit.ids.push((
                ui.load_screen_with_assets(&path, &assets)?,
                doc["default_focus"].as_str().unwrap().to_owned(),
            ));
        }
        Ok(kit)
    }

    /// Return the loaded screen ID for this page.
    pub fn screen(&self, page: Page) -> ScreenId {
        self.ids[page as usize].0
    }

    /// Call after layout on entry, including when returning to a previously used screen.
    pub fn reset_focus(&self, ui: &mut Ui, page: Page) {
        let (screen, name) = &self.ids[page as usize];
        if let Some(node) = ui.node(*screen, name) {
            ui.focus(node);
        }
    }

    /// Supply friends in display order. Resolve online.invite by index against this slice.
    pub fn friends(&self, ui: &mut Ui, friends: &[FriendRow<'_>]) {
        let model = ui.model();
        model.set_text(
            self.social_hint,
            if friends.is_empty() {
                "No friends to show."
            } else {
                "Invite a friend to your party."
            },
        );
        model.set_len(self.friends, friends.len());
        for (i, friend) in friends.iter().enumerate() {
            let mut row = model.item(self.friends, i);
            row.set_key(friend.id);
            for (key, value) in [("name", friend.name), ("presence", friend.presence)] {
                let field = row.declare(key, Kind::Text);
                row.set_text(field, value);
            }
        }
    }

    /// Read the add field on a shared Social page.
    pub fn friend_target(&self, ui: &mut Ui) -> String {
        let model = ui.model();
        let id = model.declare("online.target", Kind::Text);
        model.text(id).unwrap_or_default().trim().to_owned()
    }

    /// Clear a successful add without changing the room code.
    pub fn clear_friend_target(&self, ui: &mut Ui) {
        let model = ui.model();
        let id = model.declare("online.target", Kind::Text);
        model.set_text(id, "");
    }

    /// Set the account code or feedback beside the Social title.
    pub fn social_message(&self, ui: &mut Ui, message: &str) {
        ui.model().set_text(self.social_hint, message);
    }

    /// Set up to three buttons for a shared row after calling [Self::friends].
    pub fn friend_buttons(&self, ui: &mut Ui, index: usize, labels: [&str; 3]) {
        let mut row = ui.model().item(self.friends, index);
        for (key, label) in ["first", "second", "third"].into_iter().zip(labels) {
            let field = row.declare(key, Kind::Text);
            row.set_text(field, label);
            let visible = row.declare(&format!("show_{key}"), Kind::Bool);
            row.set_bool(visible, !label.is_empty());
        }
    }

    /// Empty slots activate online.party_slot with the slot index.
    /// Show all names, padding to at least `capacity` seats with invite buttons.
    pub fn party(&self, ui: &mut Ui, names: &[&str], capacity: usize) {
        let count = names.len().max(capacity);
        ui.model().set_len(self.party, count);
        for i in 0..count {
            let mut row = ui.model().item(self.party, i);
            row.set_key(i as u64);
            let name = row.declare("name", Kind::Text);
            row.set_text(name, names.get(i).copied().unwrap_or("+"));
        }
    }

    /// Replace lobby rows and update ready controls. Starting requires both `host` and
    /// `can_start`.
    pub fn lobby(
        &self,
        ui: &mut Ui,
        slots: &[LobbyRow<'_>],
        local_ready: bool,
        host: bool,
        can_start: bool,
    ) {
        let model = ui.model();
        model.set_bool(self.is_host, host);
        model.set_bool(self.can_start, host && can_start);
        model.set_text(self.ready, if local_ready { "Undo ready" } else { "Ready" });
        model.set_len(self.lobby, slots.len());
        for (i, s) in slots.iter().enumerate() {
            let mut row = model.item(self.lobby, i);
            row.set_key(i as u64);
            for (key, value) in [
                ("team", s.team),
                ("name", s.name),
                ("faction", s.faction),
                ("status", if s.ready { "Ready" } else { "—" }),
            ] {
                let id = row.declare(key, Kind::Text);
                row.set_text(id, value);
            }
        }
    }

    /// Replace loading rows in slice order. Unknown totals show an empty bar and task label.
    pub fn loading(&self, ui: &mut Ui, players: &[LoadRow<'_>]) {
        ui.model().set_len(self.loading, players.len());
        for (i, p) in players.iter().enumerate() {
            let mut row = ui.model().item(self.loading, i);
            row.set_key(i as u64);
            let name = row.declare("name", Kind::Text);
            let task = row.declare("task", Kind::Text);
            let value = row.declare("value", Kind::Float);
            row.set_text(name, p.name);
            let fraction = p
                .total
                .filter(|t| *t > 0)
                .map(|t| p.done.min(t) as f32 / t as f32);
            row.set_f32(value, fraction.unwrap_or_default());
            if let Some(f) = fraction {
                row.set_fmt(task, format_args!("{:.0}%   {}", f * 100., p.task));
            } else {
                row.set_text(task, p.task);
            }
        }
    }

    /// Display elapsed whole seconds as minutes and two-digit seconds.
    pub fn queue_time(&self, ui: &mut Ui, seconds: u64) {
        ui.model().set_fmt(
            self.timer,
            format_args!("Searching   {:02}:{:02}", seconds / 60, seconds % 60),
        );
    }

    /// Display whole seconds remaining to accept.
    pub fn ready_time(&self, ui: &mut Ui, seconds: u64) {
        ui.model()
            .set_fmt(self.timer, format_args!("Accept in {seconds}s"));
    }

    /// Show completed work divided by total, capped at 100%. Zero or absent totals show only the
    /// task and an empty bar.
    pub fn progress(&self, ui: &mut Ui, task: &str, done: u64, total: Option<u64>) {
        let m = ui.model();
        let fraction = total
            .filter(|t| *t > 0)
            .map(|t| done.min(t) as f32 / t as f32);
        m.set_f32(self.fraction, fraction.unwrap_or_default());
        if let Some(f) = fraction {
            m.set_fmt(self.task, format_args!("{:.0}%   /   {task}", 100.0 * f));
        } else {
            m.set_text(self.task, task);
        }
    }

    /// Pass elapsed seconds for a rotation of 180 degrees per second.
    /// Animate only the activity marker. The progress bar always tracks work.
    pub fn tick(&self, ui: &mut Ui, page: Page, seconds: f32) {
        if let Some(node) = ui.node(self.screen(page), "activity") {
            ui.set_rotation(node, seconds * 180.0, glam::Vec2::splat(0.5).into());
        }
    }
}

fn button(id: &str, label: &str, primary: bool) -> Value {
    let skin = if primary { "$primary" } else { "$button" };
    json!({"fragment":"online_button","args":{"id":id,"label":label,"skin":skin}})
}

fn small(id: &str, label: &str, primary: bool) -> Value {
    let style = if primary { "$small_primary" } else { "$small" };
    json!({"button":{"id":id,"label":label,"style":style,"on":{"activate":format!("online.{id}")}}})
}

fn grid() -> Value {
    let cell = |key: &str, width: &str| {
        let style = json!({"extends":"$cell","size":[width,46]});
        match key {
            "team" | "faction" => {
                json!({"button":{"id":key,"bind":key,"style":style,"on":{"activate":format!("online.{key}")}}})
            }
            _ => {
                json!({"text":{"bind":key,"style":{"extends":"$line","size":[width,26],"font_size":17,"colour":if key=="status"{"$accent"}else{"$ink"}}}})
            }
        }
    };
    json!({"list":{"id":"slots","bind":"online.lobby","row_height":52,"style":{"size":["100%",208]},"item":{
        "box":{"style":{"size":["100%",52],"flex":"row","align":"center","gap":5},"children":[
            cell("team","18%"),cell("name","28%"),cell("faction","28%"),cell("status","21%")
        ]}
    }}})
}

fn document(page: Page, shared: bool) -> Value {
    use Page::*;
    let back = button("back", "Back", false);
    let code = json!({"text":{"bind":"online.code","style":"$code"}});
    let copy = button("copy", "Copy code", false);
    let meter = json!({"progress":{"bind":"online.fraction","style":"$meter"}});
    let task = json!({"text":{"bind":"online.task","style":"$line"}});
    let field = |id: &str, password: bool| json!({"text_input":{"id":id,"bind":format!("online.{id}"),"password":password,"autofill":match id {"name" => "username", "password" => "password", _ => "off"},"style":"$field"}});
    let label = |text: &str| json!({"text":{"text":text,"style":"$line"}});
    let bound = |id: &str, key: &str| json!({"button":{"id":id,"bind":key,"style":"$primary","on":{"activate":format!("online.{id}")}}});
    let timer = json!({"text":{"bind":"online.timer","style":"$timer"}});
    let party = json!({"scroll":{"style":{"size":["100%",118],"gap":7},"children":[
        {"repeat":{"list":"online.party","style":{"size":["100%","auto"],"columns":["1fr","1fr","1fr","1fr"],"gap":4},"item":{
            "button":{"id":"party_slot","bind":"name","style":"$seat","on":{"activate":"online.party_slot"}}
        }}}
    ]}});
    let (title, hint, focus, controls) = match page {
        Welcome => (
            "Play together",
            "Use your profile or play as a guest.",
            "sign_in",
            vec![
                button("sign_in", "Sign in", true),
                button("guest", "Continue as guest", false),
            ],
        ),
        Credentials => (
            "Sign in",
            "Use your account to play online.",
            "name",
            vec![
                label("Username"),
                field("name", false),
                label("Password"),
                field("password", true),
                button("submit", "Sign in", true),
                back,
            ],
        ),
        SigningIn => ("Signing in", "Checking your account…", "back", vec![back]),
        Guest => (
            "Guest play",
            "Setting up your guest profile…",
            "back",
            vec![back],
        ),
        Social if shared => {
            let buttons=["first","second","third"].map(|key| json!({"button":{
                "id":key,"bind":key,"visible":format!("show_{key}"),"style":{"extends":"$cell","size":["31%",44]},
                "on":{"activate":format!("online.{key}")}
            }}));
            (
                "Friends",
                "",
                "target",
                vec![
                    label("Display name or #code"),
                    json!({"box":{"style":{"size":["100%",52],"flex":"row","gap":8},"children":[
                        {"text_input":{"id":"target","bind":"online.target","style":{"extends":"$field","size":["70%",52],"font_size":18}}},
                        {"button":{"id":"add","label":"Add","style":{"extends":"$primary","size":["27%",52],"font_size":18},"on":{"activate":"online.add"}}}
                    ]}}),
                    json!({"list":{"id":"friends","bind":"online.friends","row_height":100,"style":{"size":["100%",200]},"item":{
                        "box":{"style":{"size":["100%",100],"flex":"column","gap":4},"children":[
                            {"box":{"style":{"size":["100%",36],"flex":"row","align":"center"},"children":[
                                {"text":{"bind":"name","style":{"extends":"$line","size":["48%",30],"font_size":18}}},
                                {"text":{"bind":"presence","style":{"extends":"$line","size":["52%",30],"font_size":16,"colour":"$accent"}}}
                            ]}},
                            {"box":{"style":{"size":["100%",44],"flex":"row","gap":8},"children":buttons}}
                        ]}
                    }}}),
                    back,
                ],
            )
        }
        Social => (
            "Friends",
            "",
            "back",
            vec![
                json!({"list":{"id":"friends","bind":"online.friends","row_height":76,"style":{"size":["100%",304]},"item":{
                    "box":{"style":{"size":["100%",76],"flex":"row","align":"center","gap":8},"children":[
                        {"box":{"style":{"size":["60%",62],"flex":"column"},"children":[
                            {"text":{"bind":"name","style":"$line"}},
                            {"text":{"bind":"presence","style":{"extends":"$line","font_size":16,"colour":"$accent"}}}
                        ]}},
                        {"button":{"id":"invite","label":"Invite","style":{"extends":"$cell","size":["36%",52]},"on":{"activate":"online.invite"}}}
                    ]}
                }}}),
                back,
            ],
        ),
        Hub => (
            "Your party",
            "",
            "queue",
            vec![
                party,
                button("queue", "Find match", true),
                button("lobby", "Create lobby", false),
                button("enter", "Join with code", false),
                button("sign_out", "Sign out", false),
            ],
        ),
        Invite => {
            return json!({"screen":"online_Invite","layer":"modal","default_focus":"accept",
            "root":{"box":{"style":{"size":["100%","100%"],"align":"center","justify":"end","flex":"column","padding":18},"children":[
                {"box":{"style":"$toast","children":[
                    {"text":{"text":"PARTY INVITE","style":"$tag"}},
                    {"text":{"bind":"online.invitation","style":"$line"}},
                    {"box":{"style":{"size":["100%",52],"flex":"row","gap":10},"children":[
                        small("accept","Accept",true),small("decline","Decline",false)
                    ]}}
                ]}}
            ]}}});
        }
        Queue => (
            "In queue",
            "Stay together while we find a match.",
            "cancel",
            vec![
                party,
                json!({"box":{"style":"$pill","children":[
                    {"text":{"bind":"online.timer","style":{"extends":"$line","size":["61%",32],"font_size":19,"tabular":true}}},
                    {"button":{"id":"cancel","label":"Cancel","style":"$cancel","on":{"activate":"online.cancel"}}}
                ]}}),
            ],
        ),
        EnterCode => (
            "Join with code",
            "Enter the 4 to 6 characters your friend shared.",
            "code",
            vec![
                label("Lobby code"),
                field("code", false),
                button("join", "Join lobby", true),
                button("paste", "Paste code", false),
                back,
            ],
        ),
        ShareCode => (
            "Lobby code",
            "Send this code to a friend who can’t use an invite.",
            "copy",
            vec![code, copy, back],
        ),
        Joining => (
            "Joining lobby",
            "Checking your invitation…",
            "back",
            vec![back],
        ),
        Lobby => (
            "Lobby",
            "Pick a team and faction, then mark yourself ready.",
            "ready",
            vec![
                json!({"text":{"bind":"online.timer","style":"$line"}}),
                grid(),
                bound("ready", "online.ready_label"),
                json!({"box":{"visible":"online.host","style":{"size":["100%",50],"flex":"row","gap":10},"children":[
                    small("fill","Fill with AI",false),
                    {"button":{"id":"start","label":"Start","enabled":"online.can_start","style":"$small_primary","on":{"activate":"online.start"}}}
                ]}}),
                json!({"box":{"style":{"size":["100%",50],"flex":"row","gap":10},"children":[
                    small("back","Leave",false),{"button":{"id":"share","visible":"online.can_share","label":"Share code","style":"$small","on":{"activate":"online.share"}}}
                ]}}),
            ],
        ),
        ReadyCheck => (
            "Match found",
            "Everyone must accept before time runs out.",
            "accept",
            vec![
                timer,
                button("accept", "Accept", true),
                button("decline", "Decline", false),
            ],
        ),
        Accepted => (
            "You’re ready",
            "Waiting for the other players…",
            "back",
            vec![back],
        ),
        Connecting => (
            "Connecting",
            "Joining the match server…",
            "back",
            vec![task, meter, back],
        ),
        Loading => (
            "Loading",
            "The match begins when everyone has loaded.",
            "back",
            vec![
                json!({"list":{"id":"players","bind":"online.loading","row_height":76,"style":{"size":["100%",304]},"item":{"box":{"style":{"size":["100%",76],"flex":"column","gap":6},"children":[
                    {"box":{"style":{"size":["100%",32],"flex":"row"},"children":[
                        {"text":{"bind":"name","style":{"extends":"$line","size":["38%",32],"font_size":19}}},
                        {"text":{"bind":"task","style":{"extends":"$line","size":["62%",32],"font_size":18,"colour":"$muted"}}}
                    ]}},
                    {"progress":{"bind":"value","style":"$meter"}}
                ]}}}}),
                back,
            ],
        ),
        Match => (
            "Match ready",
            "Your party is connected.",
            "play",
            vec![button("play", "Enter match", true)],
        ),
        Reconnect => (
            "Rejoin match",
            "Your match is still running.",
            "reconnect",
            vec![
                json!({"box":{"style":"$pill","children":[{"text":{"text":"Connection lost","style":{"extends":"$line","size":["100%",32]}}}]}}),
                button("reconnect", "Reconnect", true),
                button("back", "Return to hub", false),
            ],
        ),
        Error => (
            "Play paused",
            "",
            "recover",
            vec![bound("recover", "online.recovery"), back],
        ),
    };
    let description = if page == Social {
        json!({"bind":"online.social_hint","style":"$body"})
    } else if page == Hub {
        json!({"bind":"online.notice","style":"$body"})
    } else if page == Error {
        json!({"bind":"online.message","style":"$body"})
    } else {
        json!({"text":hint,"style":"$body"})
    };
    let emblem = if matches!(
        page,
        SigningIn | Guest | Queue | Joining | ReadyCheck | Accepted | Connecting | Loading
    ) {
        let dots = [
            (24, 0),
            (41, 7),
            (48, 24),
            (41, 41),
            (24, 48),
            (7, 41),
            (0, 24),
            (7, 7),
        ];
        let trail:Vec<_>=dots.into_iter().enumerate().map(|(i,(x,y))| {
            json!({"box":{"style":{"extends":"$dot","left":x,"top":y,"opacity":(i+1) as f32/8.0}}})
        }).collect();
        json!({"box":{"id":"activity","style":{"size":[58,58]},"children":trail}})
    } else {
        json!({"box":{"style":{"size":[90,61],"flex":"row","gap":10,"align":"center"},"children":[{"box":{"style":"$mark"}},{"box":{"style":"$echo"}}]}})
    };
    let compact_height = match page {
        Credentials | Hub => 420,
        Lobby => 452,
        Loading | Social => 400,
        Queue => 220,
        EnterCode => 365,
        _ => controls.len() * 78,
    };
    json!({"screen":format!("online_{page:?}"),"layer":"menu","default_focus":focus,
    "size_classes":[{"name":"compact","max_width":950}],
    "root":{"box":{"style":"$stage","size_classes":{"compact":{"style":{"flex":"column","gap":20}}},"children":[
        {"box":{"style":"$orbit"}},{"box":{"style":"$crest"}},
        {"box":{"style":{"size":[420,273],"flex":"column","gap":8},"size_classes":{"compact":{"style":{"size":[340,256]}}},"children":[
            emblem,
            {"text":{"text":"ONLINE   /   PARTY","style":"$tag"}},
            {"text":{"text":title,"style":"$title","size_classes":{"compact":{"style":{"font_size":42,"size":["100%",60]}}}}},
            {"text":description}
        ]}},
        {"box":{"style":{"size":[400,462],"flex":"column","justify":"center","gap":10},"size_classes":{"compact":{"style":{"size":[340,compact_height]}}},"children":controls}}
    ]}}})
}
