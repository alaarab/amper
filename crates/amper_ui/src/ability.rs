//! Retained ability controls. Declare slots before compiling the parent screen.
use crate::{Kind, Model, SlotId, Ui};
use amper_core::{
    Tick,
    ability::{Charges, Cooldown, CooldownView},
};
use serde_json::{Value, json};

/// A float model slot shared by any number of radial and bar widgets.
pub struct CooldownBinding(SlotId);
impl CooldownBinding {
    pub fn declare(model: &mut Model, name: &str) -> Self {
        Self(model.declare(name, Kind::Float))
    }
    pub fn write(&self, model: &mut Model, view: CooldownView) {
        model.set_f32(self.0, view.fill);
    }
}

/// A 108 × 120 HUD tile. Use a unique prefix for each instance.
pub struct AbilitySlot {
    prefix: String,
    meter: CooldownBinding,
    seconds: SlotId,
    cooling: SlotId,
    pulse: SlotId,
    pips: SlotId,
    count: SlotId,
}
const MAX_PIPS: u32 = 6;
impl AbilitySlot {
    pub fn declare(ui: &mut Ui, prefix: &str) -> Self {
        let pips = format!("{prefix}.pips");
        ui.declare_item_field(&pips, "full", Kind::Bool);
        let m = ui.model();
        Self {
            prefix: prefix.into(),
            meter: CooldownBinding::declare(m, &format!("{prefix}.fill")),
            seconds: m.declare(&format!("{prefix}.seconds"), Kind::Text),
            cooling: m.declare(&format!("{prefix}.cooling"), Kind::Bool),
            pulse: m.declare(&format!("{prefix}.pulse"), Kind::Bool),
            pips: m.declare(&pips, Kind::List),
            count: m.declare(&format!("{prefix}.count"), Kind::Text),
        }
    }

    /// Embed this subtree in a screen. Register the icon image and load a font first.
    pub fn node(&self, icon: &str, key: &str) -> Value {
        let bind = |name: &str| format!("{}.{name}", self.prefix);
        json!({"box":{"id":self.prefix,"style":{"flex":"row","gap":3,"size":[108,120],"background":[15,24,35],"border":[71,100,118],"border_width":2,"radius":16},"children":[
            {"image":{"image":icon,"style":{"anchor":"top_left","left":17,"top":5,"size":[70,70]}}},
            {"radial":{"bind":bind("fill"),"visible":bind("cooling"),"style":{"anchor":"top_left","left":17,"top":5,"size":[70,70],"colour":[0.1,0.72,0.73,0.50]}}},
            {"box":{"visible":bind("cooling"),"style":{"anchor":"top_left","left":30,"top":21,"size":[44,38],"align":"center","justify":"center","radius":14,"background":[0.025,0.04,0.07,0.90]},"children":[
                {"text":{"bind":bind("seconds"),"style":{"font_size":26,"colour":[255,255,255]}}}]}},
            {"bar":{"bind":bind("fill"),"style":{"anchor":"top_left","left":10,"top":78,"size":[84,5],"colour":[88,233,207]}}},
            {"repeat":{"list":bind("pips"),"style":{"anchor":"top_left","left":39,"top":95,"size":[64,9]},"item":
                {"box":{"state_bind":"full","style":{"size":[7,8],"radius":2,"background":[59,72,92],"selected_background":[255,201,95]}}}}},
            {"text":{"bind":bind("count"),"style":{"anchor":"top_left","left":39,"top":87,"size":[64,24],"font_size":16,"colour":[255,201,95]}}},
            {"box":{"style":{"anchor":"top_left","left":9,"top":87,"size":[23,23],"radius":5,"background":[222,237,247],"align":"center","justify":"center"},"children":[
                {"text":{"text":key,"style":{"font_size":15,"colour":[15,24,35]}}}]}},
            {"box":{"visible":bind("pulse"),"style":{"anchor":"top_left","size":[104,116],"radius":15,"border":[153,255,232],"border_width":4}}}
        ]}})
    }
    /// Show recharge progress and flash the rim for the first quarter second
    /// after a nonempty cooldown. Larger charge pools use a numeric count.
    pub fn update(&self, m: &mut Model, cooldown: Cooldown, charges: Charges, now: Tick, hz: u32) {
        let view = cooldown.view(now, hz);
        self.meter.write(m, view);
        m.set_bool(self.cooling, !view.ready);
        m.set_bool(
            self.pulse,
            view.ready && cooldown.ready > cooldown.start && now - cooldown.ready < hz.div_ceil(4),
        );
        if view.ready {
            m.set_text(self.seconds, "")
        } else {
            m.set_fmt(self.seconds, format_args!("{}", view.seconds))
        }
        if charges.max > MAX_PIPS {
            m.set_len(self.pips, 0);
            m.set_fmt(
                self.count,
                format_args!("{}/{}", charges.current, charges.max),
            );
        } else {
            m.set_text(self.count, "");
            m.set_len(self.pips, charges.max as usize);
            for i in 0..charges.max {
                let mut row = m.item(self.pips, i as usize);
                let full = row.declare("full", Kind::Bool);
                row.set_bool(full, i < charges.current);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn slot_compiles_and_flashes_only_on_ready() {
        let mut ui = Ui::default();
        ui.load_font(&crate::test_font("Inter-Regular.ttf"))
            .unwrap();
        ui.register_image("circle", [2, 2], &[255; 16]).unwrap();
        let slot = AbilitySlot::declare(&mut ui, "ring");
        let doc = json!({"screen":"skills","layer":"hud","root":slot.node("circle","Q")});
        let screen = ui
            .load_screen(&amper_client_core::DataPath::from_bytes(
                "skills.json",
                doc.to_string().into_bytes(),
                0,
            ))
            .unwrap();
        ui.push(screen);
        let cooldown = Cooldown {
            start: 0,
            ready: 60,
        };
        let charges = Charges {
            current: 1,
            max: 3,
            next_ready: Some(60),
        };
        slot.update(ui.model(), cooldown, charges, 30, 60);
        ui.compose([1280, 720], glam::Mat4::IDENTITY);
        let m = ui.model();
        assert_eq!(m.f32(slot.meter.0), Some(0.5));
        assert_eq!(m.text(slot.seconds), Some("1"));
        assert_eq!(m.bool(slot.pulse), Some(false));
        for i in 0..3 {
            let mut row = m.item(slot.pips, i);
            let full = row.declare("full", Kind::Bool);
            assert_eq!(row.bool(full), Some(i == 0));
        }
        slot.update(m, cooldown, charges, 60, 60);
        assert_eq!(m.bool(slot.pulse), Some(true));
        assert_eq!(m.text(slot.seconds), Some(""));
        slot.update(m, cooldown, Charges { max: 9, ..charges }, 75, 60);
        assert_eq!(m.text(slot.count), Some("1/9"));
        assert_eq!(m.bool(slot.pulse), Some(false));
    }
}
