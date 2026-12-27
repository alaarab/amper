//! Account menu using the online theme's stage, typography and control styles.
use crate::{
    Password,
    client::{AccountService, Error},
    ticket::Player,
};
use amper_client_core::DataPath;
use amper_ui::{Kind, LayerName, ScreenAssets, ScreenId, SlotId, Ui};
use serde_json::json;

pub struct AccountScreens {
    entry: ScreenId,
    login: ScreenId,
    create: ScreenId,
    badge: ScreenId,
    guest: ScreenId,
    username: SlotId,
    password: SlotId,
    message: SlotId,
    pending: bool,
    claim: bool,
}
/// Run the request on the game's async executor, then pass its result to finish.
pub enum Action {
    Resume,
    Guest,
    Login(String, Password),
    Create(String, Password),
    Claim(String, Password),
    SignOut,
}
impl Action {
    pub async fn run(self, client: &mut AccountService) -> Result<Option<Player>, Error> {
        Ok(Some(match self {
            Self::Resume => client.resume().await?,
            Self::Guest => client.guest().await?,
            Self::Login(u, p) => client.sign_in(u, p).await?,
            // After a resume that failed, the menu doesn't know that this device holds a guest.
            Self::Create(u, p) => {
                if client.restore_guest().await? {
                    client.claim(u, p).await?
                } else {
                    client.create(u, p).await?
                }
            }
            Self::Claim(u, p) => client.claim(u, p).await?,
            Self::SignOut => {
                client.sign_out().await?;
                return Ok(None);
            }
        }))
    }
}

impl AccountScreens {
    /// Load after the font. Accepts amper_ui::online::DUSK, CLAY or a game theme.
    pub fn load(ui: &mut Ui, theme: &str) -> Result<Self, amper_client_core::Error> {
        let mut assets = ScreenAssets::default();
        assets.load_theme(&DataPath::from_bytes(
            "accounts/theme.json",
            theme.as_bytes().to_vec(),
            0,
        ))?;
        let username = ui.model().declare("account.username", Kind::Text);
        let password = ui.model().declare("account.password", Kind::Text);
        let message = ui.model().declare("account.message", Kind::Text);
        let button = |id: &str, label: &str, primary: bool| json!({"button":{"id":id,"label":label,"style":if primary{"$primary"}else{"$button"},"on":{"activate":format!("account.{id}")}}});
        // The create form asks for a new password, so the platform can offer a strong one.
        let form = |id: &str, label: &str| {
            let autofill = if id == "register" {
                "new_password"
            } else {
                "password"
            };
            vec![
                json!({"text":{"text":"Username","style":"$line"}}),
                json!({"text_input":{"id":"username","bind":"account.username","autofill":"username","style":"$field"}}),
                json!({"text":{"text":"Password","style":"$line"}}),
                json!({"text_input":{"id":"password","bind":"account.password","password":true,"autofill":autofill,"style":"$field"}}),
                button(id, label, true),
                button("back", "Back", false),
            ]
        };
        let mut page = |name: &str, title: &str, focus: &str, controls: Vec<serde_json::Value>| {
            let height = if controls.len() > 3 {
                390
            } else {
                controls.len() * 74
            };
            let doc = json!({"screen":format!("account_{name}"),"layer":"menu","default_focus":focus,
            "size_classes":[{"name":"compact","max_width":950}],
            "root":{"box":{"style":"$stage","size_classes":{"compact":{"style":{"flex":"column","gap":12}}},"children":[
            {"box":{"style":"$orbit"}},{"box":{"style":"$crest"}},
            {"box":{"style":{"size":[420,212],"flex":"column","gap":8},"size_classes":{"compact":{"style":{"size":[340,190]}}},"children":[
            {"text":{"text":"PLAYER ACCOUNT","style":"$tag"}},
            {"text":{"text":title,"style":{"extends":"$title","font_size":46},"size_classes":{"compact":{"style":{"font_size":37,"size":["100%",56]}}}}},
            {"text":{"bind":"account.message","style":"$body"}}]}},
            {"box":{"style":{"size":[400,400],"flex":"column","justify":"center","gap":10},"size_classes":{"compact":{"style":{"size":[340,height]}}},"children":controls}}
            ]}}});
            ui.load_screen_with_assets(
                &DataPath::from_bytes(
                    format!("accounts/{name}.json"),
                    doc.to_string().into_bytes(),
                    0,
                ),
                &assets,
            )
        };
        let play = || button("continue", "Continue", true);
        let logout = || button("logout", "Sign out", false);
        Ok(Self {
            entry: page(
                "entry",
                "Welcome",
                "login",
                vec![
                    button("login", "Sign in", true),
                    button("create", "Create account", false),
                    button("guest", "Play as guest", false),
                ],
            )?,
            login: page("login", "Sign in", "username", form("submit", "Sign in"))?,
            create: page(
                "create",
                "Create account",
                "username",
                form("register", "Create account"),
            )?,
            badge: page("badge", "Signed in", "continue", vec![play(), logout()])?,
            guest: page(
                "guest",
                "Guest profile",
                "continue",
                vec![play(), button("create", "Claim account", false), logout()],
            )?,
            username,
            password,
            message,
            pending: false,
            claim: false,
        })
    }
    /// Push once. Run any returned resume action before accepting more input.
    pub fn push(&mut self, ui: &mut Ui, client: &AccountService) -> Option<Action> {
        ui.push(self.entry);
        self.claim = false;
        self.pending = client.remembered();
        ui.model().set_text(
            self.message,
            if self.pending {
                "Resuming your session…"
            } else {
                "Sign in to keep your progress across devices."
            },
        );
        self.pending.then_some(Action::Resume)
    }
    fn show(&self, ui: &mut Ui, page: ScreenId, message: &str) {
        ui.model().set_text(self.password, "");
        ui.model().set_text(self.message, message);
        ui.pop(LayerName::Menu);
        ui.push(page);
    }
    pub fn action(&mut self, ui: &mut Ui, name: &str) -> Option<Action> {
        if self.pending {
            return None;
        }
        let action = match name {
            "account.continue" => {
                ui.pop(LayerName::Menu);
                return None;
            }
            "account.login" => {
                self.show(ui, self.login, "Enter your account details.");
                return None;
            }
            "account.create" => {
                self.show(
                    ui,
                    self.create,
                    "Choose a password with at least 12 characters.",
                );
                return None;
            }
            "account.back" => {
                self.show(
                    ui,
                    if self.claim { self.guest } else { self.entry },
                    "Choose how to play.",
                );
                return None;
            }
            "account.guest" => Action::Guest,
            "account.logout" => Action::SignOut,
            "account.submit" | "account.register" => {
                let user = ui
                    .model()
                    .text(self.username)
                    .unwrap_or_default()
                    .to_owned();
                let pass = Password::new(
                    ui.model()
                        .text(self.password)
                        .unwrap_or_default()
                        .to_owned(),
                );
                ui.model().set_text(self.password, "");
                if name == "account.submit" {
                    Action::Login(user, pass)
                } else if self.claim {
                    Action::Claim(user, pass)
                } else {
                    Action::Create(user, pass)
                }
            }
            _ => return None,
        };
        self.pending = true;
        ui.model().set_text(self.message, "Please wait…");
        Some(action)
    }
    pub fn finish(&mut self, ui: &mut Ui, result: &Result<Option<Player>, Error>) {
        self.pending = false;
        match result {
            Ok(Some(p)) => {
                self.claim = p.guest;
                self.show(
                    ui,
                    if p.guest { self.guest } else { self.badge },
                    &p.username,
                )
            }
            Ok(None) => {
                self.claim = false;
                self.show(ui, self.entry, "Signed out.")
            }
            Err(Error::Refused(e)) if e.code == "SessionExpired" => {
                self.claim = false;
                self.show(ui, self.entry, &e.message)
            }
            Err(Error::Refused(e)) => ui.model().set_text(self.message, &e.message),
            Err(_) => ui
                .model()
                .set_text(self.message, "Could not finish signing in. Try again."),
        }
    }
}

#[test]
fn menu_actions_and_layout() {
    use amper_ui::{UiInput, UiScale, online};
    for theme in [online::DUSK, online::CLAY] {
        let mut ui = Ui::default();
        ui.set_scale_policy(UiScale::Auto);
        let mut kit = AccountScreens::load(&mut ui, theme).unwrap();
        for size in [[390, 844], [1280, 720]] {
            for (page, last) in [
                (kit.entry, "guest"),
                (kit.login, "back"),
                (kit.create, "back"),
                (kit.guest, "logout"),
                (kit.badge, "logout"),
            ] {
                ui.push(page);
                ui.layout(size);
                let rect = ui.node_rect(ui.node(page, last).unwrap()).unwrap();
                assert!(rect.size.y >= 44. && rect.min.x >= 0. && rect.max().y <= size[1] as f32);
                ui.pop(LayerName::Menu);
            }
        }
        ui.push(kit.entry);
        ui.layout([1280, 720]);
        ui.input(UiInput::Accept);
        assert_eq!(ui.action_name(ui.actions()[0].name), Some("account.login"));
        kit.action(&mut ui, "account.create");
        ui.model().set_text(kit.password, "secret");
        assert!(matches!(
            kit.action(&mut ui, "account.register"),
            Some(Action::Create(..))
        ));
        assert_eq!(ui.model().text(kit.password), Some(""));
    }
}
