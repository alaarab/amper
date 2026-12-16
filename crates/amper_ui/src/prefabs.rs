//! Drop-in caption track and control picker.
use crate::{Kind, ScreenId, SlotId, Ui};
use amper_client_core::{DataPath, Error};
use amper_input::{ActionId, Binding, Conflict, Input};

pub struct Cue {
    pub start: f64,
    pub end: f64,
    pub speaker: String,
    pub text: String,
    /// Environmental sound, included only with closed captions enabled.
    pub sound: bool,
}
pub struct Captions {
    pub screen: ScreenId,
    text: SlotId,
    visible: SlotId,
    buffer: String,
}
impl Captions {
    pub fn load(ui: &mut Ui) -> Result<Self, Error> {
        let text = ui.model().declare("caption_text", Kind::Text);
        let visible = ui.model().declare("caption_visible", Kind::Bool);
        let screen = ui.load_screen(&DataPath::from_bytes(
            "captions.json",
            include_bytes!("captions.json").as_slice(),
            0,
        ))?;
        Ok(Self {
            screen,
            text,
            visible,
            buffer: String::new(),
        })
    }
    /// Use the media clock, so seeking and pausing also move the subtitles.
    pub fn update(&mut self, ui: &mut Ui, cues: &[Cue], seconds: f64, include_sounds: bool) {
        self.buffer.clear();
        for cue in cues
            .iter()
            .filter(|c| c.start <= seconds && seconds < c.end && (!c.sound || include_sounds))
        {
            if !self.buffer.is_empty() {
                self.buffer.push('\n')
            }
            if cue.sound {
                self.buffer.push('[')
            }
            if !cue.speaker.is_empty() {
                self.buffer.push_str(&cue.speaker);
                self.buffer.push_str(": ")
            }
            self.buffer.push_str(&cue.text);
            if cue.sound {
                self.buffer.push(']')
            }
        }
        ui.model().set_bool(self.visible, !self.buffer.is_empty());
        ui.model().set_text(self.text, &self.buffer);
    }
}

/// A modal picker for one action slot. Supply the allowed key and pad choices.
pub struct Remap {
    pub screen: ScreenId,
    action: ActionId,
    slot: u8,
    choices: Vec<Binding>,
}
impl Remap {
    pub fn load(
        ui: &mut Ui,
        title: &str,
        action: ActionId,
        slot: u8,
        choices: Vec<Binding>,
    ) -> Result<Self, Error> {
        use serde_json::json;
        let mut rows = vec![json!({"text":{"text":title,"style":{"font_size":26}}})];
        for (i, b) in choices.iter().enumerate() {
            rows.push(json!({"button":{"id":format!("binding_{i}"),"label":b.control,"on":{"activate":"choose_binding"},"style":{"size":[300,48],"background":[31,63,91]}}}));
        }
        rows.push(json!({"button":{"id":"cancel_binding","label":"Cancel","on":{"activate":"cancel_binding"},"style":{"size":[300,48],"background":[51,64,88]}}}));
        let doc = json!({"screen":format!("remap_{}_{}",action.0,slot),"layer":"modal","default_focus":"cancel_binding","on_back":"cancel_binding","root":{"box":{"style":{"size":["100%","100%"],"align":"center","justify":"center","background":[0,0,0,0.8]},"children":[{"scroll":{"style":{"size":[360,"80%"],"padding":20,"gap":8,"background":[12,19,34]},"children":rows}}]}}});
        let screen = ui.load_screen(&DataPath::from_bytes(
            format!("remap_{}_{}.json", action.0, slot),
            serde_json::to_vec(&doc).expect("JSON value"),
            0,
        ))?;
        Ok(Self {
            screen,
            action,
            slot,
            choices,
        })
    }
    /// Process before clearing UI actions. A conflict leaves the picker open.
    pub fn apply(&self, ui: &mut Ui, input: &mut Input) -> Result<bool, Conflict> {
        if ui.top(crate::LayerName::Modal) != Some(self.screen) {
            return Ok(false);
        }
        for event in ui.actions() {
            match ui.action_name(event.name) {
                Some("cancel_binding") => (),
                Some("choose_binding") => {
                    let Some(binding) = ui
                        .node_name(event.node)
                        .and_then(|s| s.strip_prefix("binding_"))
                        .and_then(|s| s.parse::<usize>().ok())
                        .and_then(|i| self.choices.get(i))
                    else {
                        continue;
                    };
                    input.rebind(self.action, self.slot, binding.clone())?;
                }
                _ => continue,
            }
            ui.pop(crate::LayerName::Modal);
            return Ok(true);
        }
        Ok(false)
    }
}
