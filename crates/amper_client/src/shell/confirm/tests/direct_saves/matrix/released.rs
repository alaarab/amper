//! Frozen outputs from v0.3.2 (efa0d929), after a second Settings::save.
//! Only the fields changed by the scripted game actions vary. No current
//! defaults, settings encoder or JSON serializer participate in the oracle.
use super::*;

const FILE: &str = r#"{
  "accessibility": {
    "flash_intensity": 1.0,
    "reduce_motion": false,
    "screen_shake": 1.0
  },
  "audio": {
    "master": 0.375,
    "music": 1.0,
    "mute_unfocused": true,
    "sfx": 1.0,
    "ui": 1.0,
    "voice": 1.0
  },
  "disable_pipeline_cache": false,
  "display": {
    "backend": "auto",
    "cap_unfocused": true,
    "frame_cap": @frame_cap@,
    "frame_latency": @frame_latency@,
    "monitor": null,
    "monitor_name": null,
    "present_mode": @present_mode@,
    "preset": @preset@,
    "quality": @quality@,
    "render_scale": null,
    "resolution": @resolution@,
    "window_mode": @window_mode@
  },
  "game": {},
  "input": {
    "bindings": [],
    "overrides": null,
    "stick_inner": 0.15,
    "stick_outer": 0.95
  },
  "ui": {
    "language": "en",
    "scale": 1.0
  }
}"#;
const HIGH_BYTES: &str = r#"{
      "ao": null,
      "bloom": true,
      "hdr": true,
      "msaa": 4,
      "particles": 32768,
      "point_lights": 32,
      "scale_range": [
        0.6,
        1.0
      ],
      "shadow_filter": 3,
      "shadow_size": 2048,
      "ssgi": false
    }"#;
const LOW_BYTES: &str = r#"{
      "ao": null,
      "bloom": false,
      "hdr": false,
      "msaa": 1,
      "particles": 8192,
      "point_lights": 8,
      "scale_range": [
        0.5,
        1.0
      ],
      "shadow_filter": 2,
      "shadow_size": 1024,
      "ssgi": false
    }"#;
const MOBILE_BYTES: &str = r#"{
      "ao": null,
      "bloom": false,
      "hdr": false,
      "msaa": 1,
      "particles": 4096,
      "point_lights": 4,
      "scale_range": [
        0.5,
        1.0
      ],
      "shadow_filter": 1,
      "shadow_size": 512,
      "ssgi": false
    }"#;

pub(super) fn bytes(d: &DisplaySettings) -> String {
    let preset = match d.preset {
        QualityPreset::High => r#""high""#,
        QualityPreset::Low => r#""low""#,
        QualityPreset::Mobile => r#""mobile""#,
        QualityPreset::Medium | QualityPreset::Ultra => unreachable!(),
    };
    let base = match d.quality.shadow_size {
        2048 => HIGH_BYTES,
        1024 => LOW_BYTES,
        512 => MOBILE_BYTES,
        _ => unreachable!(),
    };
    let quality = if d.quality.point_lights == 6 {
        base.replace(r#""point_lights": 32,"#, r#""point_lights": 6,"#)
            .replace(r#""point_lights": 4,"#, r#""point_lights": 6,"#)
    } else {
        base.to_owned()
    };
    let resolution = match d.resolution.map(|r| (r.width, r.height)) {
        None => "null",
        Some((1280, 720)) => {
            r#"{
      "height": 720,
      "refresh_millihz": null,
      "width": 1280
    }"#
        }
        Some((1200, 700)) => {
            r#"{
      "height": 700,
      "refresh_millihz": null,
      "width": 1200
    }"#
        }
        Some((1920, 1080)) => {
            r#"{
      "height": 1080,
      "refresh_millihz": null,
      "width": 1920
    }"#
        }

        _ => unreachable!(),
    };
    FILE.replace("@quality@", &quality)
        .replace("@preset@", preset)
        .replace("@resolution@", resolution)
        .replace(
            "@frame_cap@",
            match d.frame_cap {
                None => "null",
                Some(60) => "60",
                Some(90) => "90",
                _ => unreachable!(),
            },
        )
        .replace(
            "@frame_latency@",
            if d.frame_latency == 1 { "1" } else { "2" },
        )
        .replace(
            "@present_mode@",
            if d.present_mode == PresentMode::Immediate {
                r#""immediate""#
            } else {
                r#""fifo""#
            },
        )
        .replace(
            "@window_mode@",
            if d.window_mode == WindowMode::Windowed {
                r#""windowed""#
            } else {
                r#""borderless""#
            },
        )
}
