use super::*;
use serde_json::json;

pub(super) const GROUPS: [(&str, &str); 5] = [
    ("Input Map", "input"),
    ("Rendering", "rendering"),
    ("Physics Layers (metadata only)", "layers"),
    ("Autoloads (manual startup)", "autoloads"),
    ("Window & Display", "display"),
];
fn defaults(group: &str) -> Value {
    match group {
        "rendering" => json!({"quality":"high","vsync":"on"}),
        "display" => json!({"width":"1280","height":"720","mode":"windowed"}),
        _ => json!({}),
    }
}
pub(super) fn data(w: &Workspace, group: &str) -> Value {
    let mut result = defaults(group);
    if let Some(values) = w.settings[group].as_object() {
        for (key, v) in values {
            result[key] = v.clone();
        }
    }
    result
}
pub(super) fn rows(w: &Workspace) -> Vec<Row> {
    let mut rows = vec![];
    for (label, key) in GROUPS {
        rows.push(Row::new(
            label,
            if key != w.group {
                "Show"
            } else if matches!(key, "layers" | "autoloads") {
                "Apply in game code"
            } else {
                "Rebuild starter"
            },
            Op::Group(key),
        ));
    }
    rows.push(Row::new("Plugins", "Manage", Op::Panel("Plugins")));
    let group = w.group;
    let (help, example) = match group {
        "input" => ("Action = controls", "jump=Space,GamepadSouth"),
        "layers" => ("Layer number = name", "1=World"),
        "autoloads" => ("Singleton = path", "Music=scripts/music.lua"),
        "display" => ("Width, height or mode", "mode=fullscreen"),
        _ => ("Quality or vsync", "quality=medium"),
    };
    for (key, value) in data(w, group).as_object().unwrap() {
        let val = value.as_str().unwrap_or_default();
        rows.push(Row::new(key, val, Op::Edit(format!("{key}={val}"))));
    }
    rows.push(Row::new(help, example, Op::Edit(String::new())));
    rows
}
fn controls(value: &str) -> bool {
    let mut seen = BTreeSet::new();
    let mut bindings = vec![];
    for item in value.split(',').map(str::trim) {
        if item.is_empty() || !seen.insert(item) {
            return false;
        }
        let (device, control) = item
            .strip_prefix("Gamepad")
            .map_or(("keyboard_mouse", item), |name| ("gamepad", name));
        bindings.push(json!({"device":device,"control":control}));
    }
    let doc =
        json!({"contexts":{"game":{"actions":{"test":{"kind":"button","bindings":bindings}}}}});
    let bytes = doc.to_string();
    amper_client::input::Input::default()
        .load_actions(&DataPath::from_bytes("actions.json", bytes.into_bytes(), 0))
        .is_ok()
}
pub(super) fn apply(w: &mut Workspace, line: &str) -> Result<(), Error> {
    let (key, val) = line.split_once('=').ok_or("Use name=value")?;
    let (key, val) = (key.trim(), val.trim());
    if key.is_empty() {
        return Err("Enter a name".into());
    }
    let group = w.group;
    if !w.settings[group].is_null() && !w.settings[group].is_object() {
        return Err("Malformed settings group".into());
    }
    let ident = key.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
        && key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    let valid = match group {
        "layers" => key
            .parse::<u8>()
            .is_ok_and(|n| (1..=32).contains(&n) && key == n.to_string()),
        "display" => match key {
            "width" | "height" => val.parse::<u16>().is_ok_and(|v| v > 0),
            "mode" => matches!(val, "windowed" | "fullscreen" | "borderless"),
            _ => false,
        },
        "rendering" => match key {
            "quality" => matches!(val, "low" | "medium" | "high"),
            "vsync" => matches!(val, "on" | "off"),
            _ => false,
        },
        "autoloads" => {
            ident
                && (val.is_empty()
                    || (!Path::new(val).is_absolute()
                        && matches!(
                            files::ext(Path::new(val)),
                            "amp" | "lua" | "rhai" | "wasm" | "scene" | "rs"
                        )
                        && w.root()
                            .join(val)
                            .canonicalize()
                            .is_ok_and(|p| p.starts_with(w.root()) && p.is_file())))
        }
        _ => ident && (val.is_empty() || controls(val)),
    };
    if !valid {
        return Err("Invalid setting or missing file".into());
    }
    let mut map = w.settings[group].clone();
    if map.is_null() {
        map = json!({});
    }
    if let Some(old) = w
        .edit
        .as_ref()
        .and_then(|s| s.split_once('='))
        .map(|(k, _)| k)
        && old != key
        && map.get(old).is_some()
    {
        return Err("Remove the old entry before renaming".into());
    }
    if val.is_empty() {
        map.as_object_mut().unwrap().remove(key);
    } else {
        map[key] = json!(val);
    }
    w.store(group, map)
}
impl Workspace {
    pub(super) fn store(&mut self, key: &str, value: Value) -> Result<(), Error> {
        let bytes = amper_edit::patch_json(&self.source, &["editor_settings", key], value.clone())?;
        amper_edit::save_if_unchanged(&self.manifest, &self.source, &bytes)?;
        self.source = bytes;
        self.settings[key] = value;
        Ok(())
    }
}
