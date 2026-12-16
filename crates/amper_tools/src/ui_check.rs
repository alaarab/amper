//! Text fit checks across window sizes.

use amper_client_core::DataPath;
use amper_ui::{Kind, Ui, UiScale};
const USAGE: &str =
    "amper ui-check SCREEN WIDTHxHEIGHT... [--auto] [--font [ROLE=]FILE] [--model FILE]";
fn size(s: &str) -> Result<[u32; 2], String> {
    let parse = |s: &str| s.parse::<u32>().ok().filter(|&n| n > 0);
    s.split_once('x')
        .and_then(|(w, h)| Some([parse(w)?, parse(h)?]))
        .ok_or_else(|| format!("invalid window size {s}"))
}

/// Compose a screen at each positive pixel width and height and print text fit violations by
/// size.
///
/// # Errors
///
/// Reports invalid inputs, asset loading errors or any detected violations.
pub fn run(args: &[String]) -> Result<(), String> {
    let mut args = args.iter().map(String::as_str);
    let path = args.next().ok_or(USAGE)?;
    if path == "--help" {
        println!("{USAGE}");
        return Ok(());
    }
    let mut ui = Ui::default();
    let mut sizes = Vec::new();
    let mut custom = false;
    while let Some(arg) = args.next() {
        match arg {
            "--auto" => ui.set_scale_policy(UiScale::Auto),
            "--font" => {
                let font = args.next().ok_or(USAGE)?;
                if let Some((role, path)) = font.split_once('=') {
                    ui.load_font_as(role, &DataPath::new(path))
                        .map_err(|e| e.to_string())?;
                } else {
                    ui.load_font(&DataPath::new(font))
                        .map_err(|e| e.to_string())?;
                }
                custom = true;
            }
            "--model" => {
                let values: serde_json::Map<String, serde_json::Value> =
                    DataPath::new(args.next().ok_or(USAGE)?)
                        .json()
                        .map_err(|e| e.to_string())?;
                let m = ui.model();
                for (key, v) in values {
                    if let Some(t) = v.as_str() {
                        let id = m.declare(&key, Kind::Text);
                        m.set_text(id, t);
                    } else if let Some(b) = v.as_bool() {
                        let id = m.declare(&key, Kind::Bool);
                        m.set_bool(id, b);
                    } else if let Some(n) = v.as_i64() {
                        let id = m.declare(&key, Kind::Int);
                        m.set_i64(id, n);
                    } else if let Some(n) = v.as_f64() {
                        let id = m.declare(&key, Kind::Float);
                        m.set_f32(id, n as f32);
                    } else {
                        return Err(format!("{key} needs a scalar sample"));
                    }
                }
            }
            _ => {
                for item in arg.split(',') {
                    sizes.push(size(item)?);
                }
            }
        }
    }
    if sizes.is_empty() {
        return Err(USAGE.into());
    }
    if !custom {
        ui.load_font(&DataPath::from_bytes(
            "Inter-Regular.ttf",
            &include_bytes!("../../../tests/golden/ui-kit/fonts/Inter-Regular.ttf")[..],
            0,
        ))
        .map_err(|e| e.to_string())?;
    }
    let screen = ui
        .load_screen(&DataPath::new(path))
        .map_err(|e| e.to_string())?;
    ui.push(screen);
    let mut count = 0;
    for [w, h] in sizes {
        ui.compose([w, h], Default::default());
        for issue in ui.text_violations() {
            println!("{w}x{h} {issue}");
            count += 1;
        }
    }
    if count > 0 {
        return Err(format!("{count} text fit violations"));
    }
    Ok(())
}

#[test]
fn positive_dimensions() {
    assert_eq!(size("390x844"), Ok([390, 844]));
    assert!(size("0x720").is_err());
    assert!(size("720").is_err());
}
