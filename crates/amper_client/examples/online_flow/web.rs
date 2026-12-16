use super::live::{Guests, social};
use amper_client::app::{self, AppConfig, Game, PresentCx, SimCx, UiCx};
use wasm_bindgen::prelude::*;

pub fn run() {
    app::run(
        AppConfig {
            title: "Online flow",
            settings_key: "online-flow",
            ..Default::default()
        },
        |_| Ok(Page(false)),
    );
}

struct Page(bool);

impl Game for Page {
    fn simulate(&mut self, _: &mut SimCx<'_>) {}
    fn present(&mut self, _: &mut PresentCx<'_>) {}
    fn ui(&mut self, _: &mut UiCx<'_>) {
        if !self.0 {
            self.0 = true;
            let document = web_sys::window().unwrap().document().unwrap();
            document
                .get_element_by_id("amper")
                .unwrap()
                .set_attribute("data-frame", "ready")
                .unwrap();
        }
    }
}

#[wasm_bindgen]
pub struct Guest(Guests);

#[wasm_bindgen]
impl Guest {
    pub fn connect() -> Self {
        let mut guests = Guests::new();
        guests.invite();
        Self(guests)
    }

    pub fn respond(&mut self, accept: bool) {
        self.0.respond(accept);
    }

    pub fn snapshot(&mut self) -> String {
        serde_json::to_string(&social(&mut self.0.kai)).unwrap()
    }
}
