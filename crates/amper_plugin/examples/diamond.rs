#![allow(unsafe_code, reason = "This cdylib implements the v1 plugin C ABI")]
//! The helper handles one request per process. No Rust layout crosses the ABI.
use std::ffi::{CStr, CString, c_char};

fn respond(request: &str) -> Option<serde_json::Value> {
    if request.is_empty() {
        let package: serde_json::Value =
            serde_json::from_str(include_str!("../samples/diamond/plugin.json")).ok()?;
        let mut ext = package["extensions"].clone();
        ext["docks"] = serde_json::json!([{"title":"Scene","side":"Bottom","text":"Reading scene","on_selection":true,"buttons":["Center X"]}]);
        ext["gizmos"][0]["click"] = "Center X".into();
        ext["tools"] = serde_json::json!([{"label":"Center X","action":{"Native":"center_x"}}]);
        ext["tools"]
            .as_array_mut()?
            .push(serde_json::json!({"label":"Add point","action":{"Transaction":"add_point"}}));
        ext["widgets"] = serde_json::json!([{"name":"copies","side":"Right","extent":160,"property":["Appearance","copies"]}]);
        ext["import_options"] = true.into();
        ext["options"] = serde_json::json!({"axis":["Y up","Z up"]});
        ext["imports"] = serde_json::json!(["xyz"]);
        return Some(ext);
    }
    if let Some(path) = request.strip_prefix('@') {
        let input: serde_json::Value = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
        if input["event"] == "transaction" {
            let name = amper_edit::tree::available(
                &input["scene"]
                    .as_object()?
                    .keys()
                    .cloned()
                    .collect::<Vec<_>>(),
                None,
                "point",
            );
            return Some(
                serde_json::json!({"operations":[{"Create":[name,amper_edit::Entity::default()]}]}),
            );
        }
        if input["event"] == "import" {
            let source = std::path::Path::new(input["source"].as_str()?);
            let mut scene = respond(source.to_str()?)?;
            let mut xyz = serde_json::from_value::<[f32; 3]>(
                scene["point"]["transform"]["translation"].clone(),
            )
            .ok()?;
            let multiplier = source.with_extension("factor");
            let dependencies = vec![&multiplier];
            let mut scale = input["scale"].as_f64()? as f32;
            if multiplier.is_file() {
                scale *= std::fs::read_to_string(&multiplier)
                    .ok()?
                    .trim()
                    .parse::<f32>()
                    .ok()?;
            }
            if input["settings"]["axis"] == "Z up" {
                xyz.swap(1, 2)
            }
            scene["point"]["transform"]["translation"] = serde_json::json!(xyz.map(|v| v * scale));
            return Some(serde_json::json!({"scene":scene,"dependencies":dependencies}));
        }
        if input["event"] == "widget" {
            let events = input["events"].as_array()?;
            let color = &input["theme"]["accent"];
            let rgb = [color[0].clone(), color[1].clone(), color[2].clone()];
            let x = events.last()?["size"][0].as_f64()? - 30.;
            let mut value: amper_edit::Value = serde_json::from_value(
                input["selected"]["components"]["Appearance"]["copies"]["value"].clone(),
            )
            .ok()?;
            let amper_edit::Value::Int { value: count, .. } = &mut value else {
                return None;
            };
            let mut reply = serde_json::json!({"labels":[[[16,2],format!("Copies     {}",*count),color]],"quads":[[[x,4],[2,14],rgb],[[x-6.,10],[14,2],rgb],[[x-36.,10],[14,2],rgb]]});
            let mut edited = false;
            for event in events.iter().filter(|e| e["pressed"] == true) {
                let at = event["cursor"][0].as_f64()?;
                if at > x - 48. {
                    *count = count.saturating_add(if at > x - 15. { 1 } else { -1 });
                    edited = true;
                }
            }
            if edited {
                let operations = input["selection"]
                    .as_array()?
                    .iter()
                    .map(|id| serde_json::json!({"Set":[id,"Appearance","copies",value]}))
                    .collect::<Vec<_>>();
                reply["transaction"] = serde_json::json!({"operations":operations});
            }
            return Some(reply);
        }
        if input["event"] == "selection" {
            return Some(
                format!(
                    "{} selected of {}",
                    input["selected"].as_object()?.len(),
                    input["scene"].as_array()?.len()
                )
                .into(),
            );
        }
        if input["tool"] != "center_x" {
            return None;
        }
        let mut entity = input["entity"].clone();
        entity["transform"]["translation"][0] = 0.into();
        return Some(entity);
    }
    let coords: Vec<f32> = std::fs::read_to_string(request)
        .ok()?
        .split_whitespace()
        .map(str::parse)
        .collect::<Result<_, _>>()
        .ok()?;
    let mut point = amper_edit::Entity::default();
    point.transform.translation = glam::Vec3::from(<[f32; 3]>::try_from(coords).ok()?);
    Some(serde_json::json!({"point":point}))
}

/// # Safety
/// The host supplies a readable NUL-terminated request for the duration of this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn amper_plugin_v1(request: *const c_char) -> *const c_char {
    // SAFETY: the v1 host provides this string.
    let request = unsafe { CStr::from_ptr(request) };
    request
        .to_str()
        .ok()
        .and_then(respond)
        .and_then(|v| CString::new(v.to_string()).ok())
        .map_or(std::ptr::null(), |s| s.into_raw().cast_const())
}
