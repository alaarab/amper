//! `amper art` end to end on the sample unit in `tests/art/bobbin`.
//!
//! The Blender steps need Blender, which CI does not have: those tests say they skipped and
//! pass when the tool cannot find one. So CI never runs the Python. Every other test runs on
//! the checked-in export in `tests/art/bobbin/export/`, and the Blender test is what ties
//! that export to `build.py` and the scripts: where Blender exists it fails when a fresh
//! export measures differently. After changing either, regenerate the export into an empty
//! folder and copy it in (docs/art-pipeline.md has the same commands):
//!
//! ```text
//! amper art build tests/art/bobbin --out /tmp/bobbin
//! amper art export tests/art/bobbin --out /tmp/bobbin
//! cp /tmp/bobbin/export/bobbin.glb /tmp/bobbin/export/bobbin.anim.json tests/art/bobbin/export/
//! ```
//!
//! The gameview tests need only the `golden` feature and a software GPU.

use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};

fn sample() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/art/bobbin")
}

fn art(step: &str, out: &Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_amper"))
        .args(["art", step])
        .arg(sample())
        .arg("--out")
        .arg(out)
        .env_remove("AMPER_ART_PYTHON")
        .output()
        .unwrap()
}

fn assert_ran(step: &str, output: &Output) {
    assert!(
        output.status.success(),
        "amper art {step} failed:\n{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn fresh(name: &str) -> PathBuf {
    let out = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    if out.exists() {
        fs::remove_dir_all(&out).unwrap();
    }
    out
}

/// The file that marks a folder as `amper art` output (docs/art-pipeline.md).
const MARKER: &str = ".amper-art-out";

/// A fresh output folder, marked as the tool's, holding a copy of the checked-in export.
fn seeded(name: &str) -> PathBuf {
    let out = fresh(name);
    fs::create_dir_all(out.join("export")).unwrap();
    fs::write(out.join(MARKER), "").unwrap();
    for file in ["bobbin.glb", "bobbin.anim.json"] {
        fs::copy(
            sample().join("export").join(file),
            out.join("export").join(file),
        )
        .unwrap();
    }
    out
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

/// Builds a unit, or says the test skipped when this machine has no Blender.
fn build_or_skip(unit: &Path, out: &Path) -> bool {
    let build = run_art("build", unit, out);
    if stderr(&build).contains("Blender not found") {
        eprintln!("skipped: Blender not found; set AMPER_BLENDER to run the Blender steps");
        return false;
    }
    assert_ran("build", &build);
    true
}

fn run_art(step: &str, unit: &Path, out: &Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_amper"))
        .args(["art", step])
        .arg(unit)
        .arg("--out")
        .arg(out)
        .env_remove("AMPER_ART_PYTHON")
        .output()
        .unwrap()
}

/// What an export holds, as the engine reads it: level-0 triangles, joints, each clip's
/// frames (from the animation and from the sidecar) and loop flag, and each texture's size
/// (by name).
#[derive(Debug, PartialEq)]
struct Measured {
    triangles: usize,
    joints: usize,
    clips: Vec<(String, u32, u32, bool)>,
    textures: Vec<(String, u32, u32)>,
}

fn measure(export: &Path) -> Measured {
    use amper_assets::read_model;
    use amper_client_core::DataPath;
    let model = read_model(
        &DataPath::new(export.join("bobbin.glb")),
        Some(&DataPath::new(export.join("bobbin.anim.json"))),
    )
    .unwrap();
    let mut measured = Measured {
        triangles: model
            .meshes
            .iter()
            .filter(|mesh| mesh.lod == 0)
            .flat_map(|mesh| &mesh.primitives)
            .map(|primitive| primitive.indices.len() / 3)
            .sum(),
        joints: model.skin.as_ref().map_or(0, |skin| skin.joints.len()),
        clips: model
            .clips
            .iter()
            .map(|clip| {
                let markers = &model.sidecar.clips[&clip.name];
                (
                    clip.name.clone(),
                    clip.sample_count - 1,
                    markers.frames,
                    markers.looped,
                )
            })
            .collect(),
        textures: model
            .textures
            .iter()
            .map(|texture| {
                (
                    texture.name.clone(),
                    texture.mips[0].width,
                    texture.mips[0].height,
                )
            })
            .collect(),
    };
    // The exporter's material order is not part of what the export means.
    measured.textures.sort();
    measured
}

#[test]
fn the_sample_unit_goes_through_every_blender_step() {
    let out = fresh("art-bobbin-blender");
    if !build_or_skip(&sample(), &out) {
        return;
    }
    for step in ["export", "check", "review", "critique", "pack"] {
        assert_ran(step, &art(step, &out));
    }
    let check: serde_json::Value =
        serde_json::from_slice(&fs::read(out.join("check.json")).unwrap()).unwrap();
    assert_eq!(check["passed"], true);
    // The checked-in export every CI test runs on must still be what build.py and the
    // scripts make. Blender may order a mesh's triangles differently, so not its bytes.
    let made = measure(&out.join("export"));
    assert_eq!(
        made,
        measure(&sample().join("export")),
        "the checked-in export is stale; regenerate it (see the top of this file)"
    );
    assert_eq!(made.clips, [("idle".to_owned(), 24, 24, true)]);
    let export = |root: &Path| {
        fs::read_to_string(root.join("export/bobbin.anim.json"))
            .unwrap()
            .replace("\r\n", "\n")
    };
    assert_eq!(export(&out), export(&sample()));
    let mut packet: Vec<_> = fs::read_dir(out.join("critique"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    packet.sort();
    assert_eq!(
        packet,
        ["packet.json", "prompt.md", "reference-1.png", "sheet.png"]
    );
    assert!(fs::metadata(out.join("review/sheet.png")).unwrap().len() > 10_000);
    let bytes = fs::read(out.join("pack/bobbin.zpak")).unwrap();
    let packed = amper_assets::read_zpak(&bytes).unwrap();
    let events = packed.sidecar.clip_events("idle", 60, 1.0).unwrap();
    assert_eq!((events[0].name, events[0].tick), ("bob_low", 36));
}

/// A build that leaves a helper armature beside the unit's rig (named in `export.armature`),
/// and a clip whose name is not a file name: build, export and review all work, and every
/// review frame stays in `review/frames`.
#[test]
fn a_helper_armature_and_a_clip_name_with_slashes_build_export_and_review() {
    let base = fresh("art-bobbin-variant");
    let unit = base.join("unit");
    let out = base.join("out");
    fs::create_dir_all(&unit).unwrap();
    fs::copy(sample().join("reference.png"), unit.join("reference.png")).unwrap();
    let clip = "Idle/../../../escape";
    let mut script = fs::read_to_string(sample().join("build.py")).unwrap();
    script.push_str(&format!(
        "\n# Test variant: a helper armature beside the unit rig, and a clip name with slashes.\n\
         helper = bpy.data.objects.new(\"Helper\", bpy.data.armatures.new(\"Helper\"))\n\
         bpy.context.scene.collection.objects.link(helper)\n\
         bpy.data.actions[\"idle\"].name = {clip:?}\n"
    ));
    fs::write(unit.join("build.py"), script).unwrap();
    let mut config: serde_json::Value =
        serde_json::from_slice(&fs::read(sample().join("art.json")).unwrap()).unwrap();
    config["clips"][0]["name"] = clip.into();
    config["clips"][0]["events"] = serde_json::json!([{"name":"hit","frame":1.5}]);
    config["export"] = serde_json::json!({"armature": "Bobbin"});
    fs::write(unit.join("art.json"), serde_json::to_vec(&config).unwrap()).unwrap();

    if !build_or_skip(&unit, &out) {
        return;
    }
    let built: serde_json::Value =
        serde_json::from_slice(&fs::read(out.join(".work/build.json")).unwrap()).unwrap();
    assert_eq!(built["armature"], "Bobbin");
    assert_eq!(built["bones"], 5);
    assert_ran("export", &run_art("export", &unit, &out));
    let bytes = fs::read(out.join("export/bobbin.anim.json")).unwrap();
    let sidecar = amper_assets::AnimSidecar::from_json(&bytes).unwrap();
    let events = sidecar.clip_events(clip, 60, 1.0).unwrap();
    assert_eq!((events[0].name, events[0].tick), ("hit", 3));
    assert_eq!((events[1].name, events[1].tick), ("bob_low", 36));
    assert_ran("review", &run_art("review", &unit, &out));
    let mut stray = Vec::new();
    let mut folders = vec![base.clone()];
    while let Some(folder) = folders.pop() {
        for entry in fs::read_dir(&folder).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                folders.push(path);
            } else if path.to_string_lossy().contains("escape") {
                stray.push(path);
            }
        }
    }
    assert!(stray.is_empty(), "frames written by clip name: {stray:?}");
}

/// `--out` naming a folder the tool did not make: refused before any step, and nothing in it
/// is touched (critique used to empty `OUT/critique`).
#[test]
fn an_out_folder_the_tool_did_not_make_is_left_alone() {
    let out = fresh("art-foreign-out");
    fs::create_dir_all(out.join("review")).unwrap();
    fs::create_dir_all(out.join("critique")).unwrap();
    fs::copy(sample().join("reference.png"), out.join("review/sheet.png")).unwrap();
    fs::write(out.join("critique/notes.txt"), "mine").unwrap();
    let output = art("critique", &out);
    assert!(
        !output.status.success(),
        "critique wrote into a folder it did not make"
    );
    assert!(
        stderr(&output).contains("was not made by amper art"),
        "{}",
        stderr(&output)
    );
    assert_eq!(
        fs::read_to_string(out.join("critique/notes.txt")).unwrap(),
        "mine"
    );
    assert!(!out.join(MARKER).exists());
}

/// A new output folder is made and marked, and a marked one is used again.
#[test]
fn a_new_out_folder_is_marked_and_used_again() {
    let out = fresh("art-new-out");
    let output = art("pack", &out);
    assert!(
        stderr(&output).contains("run `amper art export"),
        "{}",
        stderr(&output)
    );
    assert!(out.join(MARKER).is_file(), "the new folder was not marked");
    fs::create_dir_all(out.join("export")).unwrap();
    for file in ["bobbin.glb", "bobbin.anim.json"] {
        fs::copy(
            sample().join("export").join(file),
            out.join("export").join(file),
        )
        .unwrap();
    }
    assert_ran("pack", &art("pack", &out));
    assert_ran("pack", &art("pack", &out));
}

/// A bad `--backend` fails at once, before any step runs, with or without `golden`.
#[test]
fn an_unknown_backend_is_refused_before_any_step_runs() {
    let out = fresh("art-backend");
    let output = Command::new(env!("CARGO_BIN_EXE_amper"))
        .args(["art", "check"])
        .arg(sample())
        .args(["--backend", "vulkan", "--out"])
        .arg(&out)
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(
        stderr(&output).contains("unknown backend vulkan"),
        "{}",
        stderr(&output)
    );
    assert!(!out.exists(), "a step ran before the backend was checked");
}

/// A Blender step with `/usr/bin/true` standing in for Blender: it starts, prints nothing and
/// exits, so the step fails after the launch. Enough to see what happens before it. It locks
/// its own file (`AMPER_ART_LOCK`), so it never waits on a real Blender run on the machine.
#[cfg(unix)]
fn build_with_stand_in(out: &Path, env: &[(&str, &str)]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_amper"));
    command
        .args(["art", "build"])
        .arg(sample())
        .arg("--out")
        .arg(out)
        .env("AMPER_BLENDER", "/usr/bin/true")
        .env("AMPER_ART_LOCK", out.with_extension("lock"))
        .env_remove("AMPER_ART_PYTHON")
        .env_remove("AMPER_ART_MAX_LOAD")
        .env_remove("AMPER_ART_MAX_WAIT");
    for (key, value) in env {
        command.env(key, value);
    }
    command.output().unwrap()
}

/// A load limit that is not a number above 0 is an error, not a wait that never ends or
/// never starts.
#[cfg(unix)]
#[test]
fn a_load_limit_that_is_not_above_zero_is_refused() {
    for limit in ["NaN", "inf", "0", "-3", "lots"] {
        let out = fresh("art-load-limit");
        let output = build_with_stand_in(&out, &[("AMPER_ART_MAX_LOAD", limit)]);
        assert!(
            stderr(&output).contains("AMPER_ART_MAX_LOAD"),
            "{limit}: {}",
            stderr(&output)
        );
    }
}

/// `AMPER_ART_PYTHON` replaces the compiled scripts, and says so.
#[cfg(unix)]
#[test]
fn edited_scripts_in_place_of_the_compiled_ones_are_announced() {
    let out = fresh("art-python-override");
    let scripts = out.with_extension("scripts");
    fs::create_dir_all(&scripts).unwrap();
    let output = build_with_stand_in(
        &out,
        &[
            ("AMPER_ART_PYTHON", scripts.to_str().unwrap()),
            ("AMPER_ART_MAX_LOAD", "100000"),
        ],
    );
    assert!(
        stderr(&output).contains("AMPER_ART_PYTHON"),
        "{}",
        stderr(&output)
    );
}

/// A check that cannot read the export replaces an earlier pass with a failure.
#[test]
fn a_failed_check_leaves_no_old_pass_behind() {
    let out = seeded("art-stale-check");
    fs::write(out.join("export/bobbin.glb"), b"not a glb").unwrap();
    fs::write(out.join("check.json"), r#"{"passed": true}"#).unwrap();
    let output = art("check", &out);
    assert!(!output.status.success());
    let check: serde_json::Value =
        serde_json::from_slice(&fs::read(out.join("check.json")).unwrap()).unwrap();
    assert_eq!(check["passed"], false, "{check}");
    assert!(check["error"].is_string(), "{check}");
}

/// The checked-in export, packed and drawn by the engine: the model shows up in every tile.
#[cfg(feature = "golden")]
#[test]
fn the_sample_pack_is_drawn_by_the_engine() {
    let out = seeded("art-bobbin-gameview");
    assert_ran("pack", &art("pack", &out));
    assert_ran("gameview", &art("gameview", &out));
    let sheet = Sheet::read(&out.join("gameview/gameview.png"), 2);
    for row in 0..2 {
        for column in 0..4 {
            assert!(
                orange(&sheet.tile(column, row)) > 2_000,
                "the model is missing from row {row}, tile {column}"
            );
        }
    }
}

/// Two rigs of one model, each tile posed by the engine with its own clip at its clip time:
/// the idle (24 frames, looping) and "nod", the idle's second half (frames 12 to 24) played
/// once. So nod's frame f is the idle's frame 12 + f, and a tile posed with the wrong clip,
/// on the wrong rig or at the wrong time draws a different pose. The one-shot's last tile is
/// the pose at its final time (the idle's frame 24, which is its frame 0), not its first.
#[cfg(feature = "golden")]
#[test]
fn the_engine_poses_every_tile_at_its_clip_time() {
    use amper_assets::{ClipMarkers, TexturePacking, Track, read_model, write_zpak};
    use amper_client_core::DataPath;

    let base = fresh("art-bobbin-two-clips");
    let unit = base.join("unit");
    let out = base.join("out");
    fs::create_dir_all(&unit).unwrap();
    fs::create_dir_all(out.join("pack")).unwrap();
    fs::write(out.join(MARKER), "").unwrap();
    for file in ["build.py", "reference.png"] {
        fs::copy(sample().join(file), unit.join(file)).unwrap();
    }
    let mut config: serde_json::Value =
        serde_json::from_slice(&fs::read(sample().join("art.json")).unwrap()).unwrap();
    config["clips"]
        .as_array_mut()
        .unwrap()
        .push(serde_json::json!({"name": "nod", "loop": false}));
    fs::write(unit.join("art.json"), serde_json::to_vec(&config).unwrap()).unwrap();

    let export = sample().join("export");
    let mut model = read_model(
        &DataPath::new(export.join("bobbin.glb")),
        Some(&DataPath::new(export.join("bobbin.anim.json"))),
    )
    .unwrap();
    let mut nod = model.clips[0].clone();
    assert_eq!(nod.sample_count, 25, "the sample idle is 24 frames");
    nod.name = "nod".into();
    nod.sample_count = 13;
    nod.duration = 12.0 / 30.0;
    for track in &mut nod.tracks {
        if let Some(Track::Samples(samples)) = &mut track.rotation {
            samples.drain(..12);
        }
        if let Some(Track::Samples(samples)) = &mut track.translation {
            samples.drain(..12);
        }
    }
    model.clips.push(nod);
    let markers = ClipMarkers {
        frames: 12,
        looped: false,
        ..ClipMarkers::default()
    };
    model.sidecar.clips.insert("nod".into(), markers);
    let bytes = write_zpak(&model, 256, &TexturePacking::Bc7).unwrap();
    fs::write(out.join("pack/bobbin.zpak"), bytes).unwrap();

    assert_ran("gameview", &run_art("gameview", &unit, &out));
    let sheet = Sheet::read(&out.join("gameview/gameview.png"), 3);
    // Row 1 is the idle at frames 0, 6, 12 and 18; row 2 is nod at 0, 4, 8 and 12, which
    // are the idle's frames 12, 16, 20 and 24 (= 0).
    let (idle_0, idle_12) = (sheet.tile(0, 1), sheet.tile(2, 1));
    let (nod_0, nod_12) = (sheet.tile(0, 2), sheet.tile(3, 2));
    assert!(orange(&nod_12) > 2_000, "the one-shot row is empty");
    assert!(
        differing(&idle_0, &idle_12) > 500,
        "the idle's frames 0 and 12 drew alike"
    );
    assert!(
        differing(&nod_0, &idle_12) <= 20,
        "nod's frame 0 is not the idle's frame 12 ({} pixels differ): not posed with its own clip",
        differing(&nod_0, &idle_12)
    );
    assert!(
        differing(&nod_0, &idle_0) > 500,
        "nod's frame 0 drew like the idle's frame 0: posed with the idle"
    );
    assert!(
        differing(&nod_12, &idle_0) <= 20,
        "nod's last tile is not the pose at 0.4 s ({} pixels differ from the idle's frame 0)",
        differing(&nod_12, &idle_0)
    );
}

/// Pixels whose channels differ by more than 2 between two tiles.
#[cfg(feature = "golden")]
fn differing(a: &[[u8; 3]], b: &[[u8; 3]]) -> usize {
    a.iter()
        .zip(b)
        .filter(|(a, b)| a.iter().zip(*b).any(|(a, b)| a.abs_diff(*b) > 2))
        .count()
}

/// The shell's orange pixels in a tile: red well above blue. Nothing in the backdrop or
/// ground is.
#[cfg(feature = "golden")]
fn orange(pixels: &[[u8; 3]]) -> usize {
    pixels
        .iter()
        .filter(|p| p[0] > 120 && u16::from(p[0]) > u16::from(p[2]) + 60)
        .count()
}

/// A gameview sheet at the sample's 256 px tiles, four to a row.
#[cfg(feature = "golden")]
struct Sheet {
    width: u32,
    rgb: Vec<u8>,
}

#[cfg(feature = "golden")]
impl Sheet {
    const TILE: u32 = 256;
    const LEFT: u32 = 12;
    const TOP: u32 = 12 + 34 + 22;

    fn read(path: &Path, rows: u32) -> Self {
        let decoder = png::Decoder::new(std::io::BufReader::new(fs::File::open(path).unwrap()));
        let mut reader = decoder.read_info().unwrap();
        let mut rgb = vec![0; reader.output_buffer_size().unwrap()];
        let info = reader.next_frame(&mut rgb).unwrap();
        assert_eq!(info.color_type, png::ColorType::Rgb);
        rgb.truncate(info.buffer_size());
        assert_eq!(info.width, Self::LEFT + 4 * Self::TILE + 3 * 4 + 12);
        assert_eq!(
            info.height,
            Self::TOP + rows * (Self::TILE + 4 + 22) - 4 - 22 + 12
        );
        Self {
            width: info.width,
            rgb,
        }
    }

    /// A tile's pixels above its caption.
    fn tile(&self, column: u32, row: u32) -> Vec<[u8; 3]> {
        let y0 = Self::TOP + row * (Self::TILE + 4 + 22);
        let x0 = Self::LEFT + column * (Self::TILE + 4);
        (y0..y0 + Self::TILE - 30)
            .flat_map(|y| (x0..x0 + Self::TILE).map(move |x| (x, y)))
            .map(|(x, y)| {
                let i = ((y * self.width + x) * 3) as usize;
                [self.rgb[i], self.rgb[i + 1], self.rgb[i + 2]]
            })
            .collect()
    }
}

fn portrait_unit(out: &Path, entries: serde_json::Value) -> PathBuf {
    let unit = out.join("unit");
    fs::create_dir_all(&unit).unwrap();
    for file in ["build.py", "reference.png"] {
        fs::copy(sample().join(file), unit.join(file)).unwrap();
    }
    let mut config: serde_json::Value =
        serde_json::from_slice(&fs::read(sample().join("art.json")).unwrap()).unwrap();
    config["portraits"] = entries;
    fs::write(unit.join("art.json"), config.to_string()).unwrap();
    unit
}

#[test]
fn portrait_without_entries_writes_nothing() {
    let out = fresh("portrait-empty");
    assert_ran("portrait", &art("portrait", &out));
    assert!(!out.exists());
}

#[test]
fn portrait_errors_identify_entry_and_field() {
    use serde_json::json;
    let out = seeded("portrait-errors");
    for (key, value) in [
        ("name", json!("../icon")),
        ("size", json!([15, 1025])),
        ("seconds", json!(-1)),
        ("clip", json!("missing")),
        ("pitch", json!("high")),
        ("yaw", json!(null)),
        ("margin", json!(0.5)),
        ("frame", json!("feet")),
        ("background", json!([256, 0, 0])),
        ("bone", json!("body")),
        ("radius", json!(0)),
        ("typo", json!(1)),
    ] {
        let mut entry = json!({"name":"icon","size":[48,48]});
        entry[key] = value;
        let unit = portrait_unit(&out, json!([entry]));
        let result = run_art("portrait", &unit, &out);
        let error = stderr(&result);
        assert!(
            !result.status.success() && error.contains("icon") && error.contains(key),
            "{key}: {error}"
        );
    }
}

#[test]
fn draft_is_not_a_final_sheet() {
    let out = seeded("draft-only");
    fs::create_dir(out.join("review")).unwrap();
    fs::write(out.join("review/draft.png"), "draft").unwrap();
    let result = art("critique", &out);
    assert!(!result.status.success());
    assert!(stderr(&result).contains("without --draft"));
}

#[test]
fn draft_render_preserves_final_sheet() {
    let out = fresh("art-draft-render");
    fs::create_dir_all(&out).unwrap();
    fs::write(out.join(MARKER), "").unwrap();
    fs::create_dir_all(out.join("review")).unwrap();
    let final_sheet = out.join("review/sheet.png");
    fs::write(&final_sheet, "final").unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_amper"))
        .args(["art", "all"])
        .arg(sample())
        .arg("--out")
        .arg(&out)
        .args(["--draft", "--json"])
        .env_remove("AMPER_ART_PYTHON")
        .output()
        .unwrap();
    if stderr(&result).contains("Blender not found") {
        eprintln!("skipped: Blender not found");
        return;
    }
    assert_ran("all", &result);
    assert!(stderr(&result).contains("skipped: critique"));
    assert!(!out.join("critique").exists());
    let data: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
    let steps = data["steps"].as_array().unwrap();
    assert_eq!(
        steps.iter().find(|s| s["step"] == "critique").unwrap()["status"],
        "skipped"
    );
    assert!(data["measured"]["triangles"].is_number());
    assert!(out.join("pack/bobbin.zpak").is_file());
    assert!(
        data["artifacts"]["draft"]
            .as_str()
            .unwrap()
            .ends_with("draft.png")
    );
    assert!(data["artifacts"].get("sheet").is_none());
    assert!(fs::metadata(out.join("review/draft.png")).unwrap().len() > 1000);
    assert_eq!(fs::read(final_sheet).unwrap(), b"final");
}

fn options(step: &str, unit: &Path, out: &Path, flags: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_amper"))
        .args(["art", step])
        .arg(unit)
        .arg("--out")
        .arg(out)
        .args(flags)
        .env("AMPER_BLENDER", std::env::current_exe().unwrap())
        .output()
        .unwrap()
}

#[test]
fn doctor_checks_setup_without_writing() {
    let out = fresh("doctor-out");
    let good = options("doctor", &sample(), &out, &[]);
    let lines = String::from_utf8_lossy(&good.stdout);
    assert!(
        lines.contains("ok: art.json") && lines.contains("golden"),
        "{lines}"
    );
    assert_eq!(good.status.success(), cfg!(feature = "golden"));
    assert!(!out.exists());
    let unit = fresh("doctor-unit");
    fs::create_dir(&unit).unwrap();
    let mut config: serde_json::Value =
        serde_json::from_slice(&fs::read(sample().join("art.json")).unwrap()).unwrap();
    config["build"] = serde_json::json!({"python_path":["missing-lib"]});
    fs::write(unit.join("art.json"), config.to_string()).unwrap();
    let missing = options("doctor", &unit, &unit, &[]);
    assert_eq!(missing.status.code(), Some(1));
    let lines = String::from_utf8_lossy(&missing.stdout);
    for label in [
        "build.py",
        "missing-lib",
        "reference.png",
        "not made by amper art",
    ] {
        assert!(lines.contains(label), "{lines}");
    }
    assert!(!unit.join(MARKER).exists());
    fs::write(unit.join("art.json"), "{").unwrap();
    let bad = options("doctor", &unit, &out, &[]);
    assert_eq!(bad.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&bad.stdout).contains("problem: art.json"));
}

fn summary(step: &str, unit: &Path, out: &Path, status: &str) -> serde_json::Value {
    let result = options(step, unit, out, &["--json"]);
    let data: serde_json::Value = serde_json::from_slice(&result.stdout)
        .unwrap_or_else(|e| panic!("{e}: {}", stderr(&result)));
    assert_eq!(result.status.success(), status != "failed");
    assert_eq!(data["name"], "bobbin");
    assert_eq!(data["steps"][0]["step"], step);
    assert_eq!(data["steps"][0]["status"], status);
    assert!(data["steps"][0]["elapsed_ms"].is_u64());
    assert_eq!(data["steps"][0]["wait_ms"], 0);
    assert_eq!(data["error"].is_string(), status == "failed");
    data
}

#[test]
fn json_check_passes() {
    let out = seeded("json-pass");
    let data = summary("check", &sample(), &out, "ok");
    assert_eq!(data["budgets"]["triangles"], 1500);
    assert!(data["measured"]["triangles"].as_u64().unwrap() > 0);
    assert_eq!(data["problems"], serde_json::json!([]));
    assert_eq!(
        data["artifacts"]["check"],
        out.join("check.json").to_str().unwrap()
    );
}

#[test]
fn json_check_fails() {
    let out = seeded("json-fail");
    for file in ["build.py", "reference.png"] {
        fs::copy(sample().join(file), out.join(file)).unwrap();
    }
    let mut config: serde_json::Value =
        serde_json::from_slice(&fs::read(sample().join("art.json")).unwrap()).unwrap();
    config["budgets"]["triangles"] = 1.into();
    fs::write(out.join("art.json"), config.to_string()).unwrap();
    let data = summary("check", &out, &out, "failed");
    assert!(data["problems"][0].as_str().unwrap().contains("triangles"));
    assert_eq!(data["budgets"]["triangles"], 1);
}

#[cfg(not(feature = "golden"))]
#[test]
fn portrait_explains_missing_feature() {
    let out = seeded("portrait-skip");
    let unit = portrait_unit(
        &out,
        serde_json::json!([{"name":"Icon-1","size":[16,1024]}]),
    );
    let result = run_art("portrait", &unit, &out);
    assert_ran("portrait", &result);
    assert!(String::from_utf8_lossy(&result.stdout).contains("golden"));
    assert!(!out.join("portrait").exists());
}

#[cfg(feature = "golden")]
#[test]
fn portrait_renders_the_pack() {
    use serde_json::json;
    let out = seeded("portrait-render");
    assert_ran("pack", &art("pack", &out));
    let entries = json!([
        {"name":"full","size":[48,48],"frame":"full","pitch":0,"yaw":0},
        {"name":"head","size":[48,48],"frame":"head","pitch":0,"yaw":0},
        {"name":"feet","size":[80,64],"bone":"root","radius":0.35,"pitch":0,"yaw":0,"clip":"idle","seconds":0.25},
        {"name":"card","size":[96,128],"background":[7,13,29]}
    ]);
    let unit = portrait_unit(&out, entries.clone());
    let render = || assert_ran("portrait", &run_art("portrait", &unit, &out));
    render();
    let dir = out.join("portrait");
    let snapshot = || {
        fs::read_dir(&dir)
            .unwrap()
            .map(|f| {
                let f = f.unwrap();
                (f.file_name(), fs::read(f.path()).unwrap())
            })
            .collect::<std::collections::BTreeMap<_, _>>()
    };
    let first = snapshot();
    assert_eq!(first.len(), 6);
    assert!(dir.join("sheet.png").is_file());
    let manifest: serde_json::Value =
        serde_json::from_slice(&fs::read(dir.join("portraits.json")).unwrap()).unwrap();
    let mut heights = Vec::new();
    for (i, e) in entries.as_array().unwrap().iter().enumerate() {
        let name = e["name"].as_str().unwrap();
        let file = format!("{name}.png");
        assert_eq!(
            manifest[i],
            json!({"name":name,"size":e["size"],"file":file})
        );
        let mut reader = png::Decoder::new(std::io::BufReader::new(
            fs::File::open(dir.join(file)).unwrap(),
        ))
        .read_info()
        .unwrap();
        let mut pixels = vec![0; reader.output_buffer_size().unwrap()];
        let info = reader.next_frame(&mut pixels).unwrap();
        assert_eq!(json!([info.width, info.height]), e["size"]);
        assert_eq!(info.color_type, png::ColorType::Rgba);
        let rows: Vec<_> = pixels
            .chunks_exact(info.width as usize * 4)
            .enumerate()
            .filter_map(|(y, row)| row.as_chunks::<4>().0.iter().any(|p| p[3] > 0).then_some(y))
            .collect();
        heights.push(rows.len());
        match name {
            "full" => {
                for n in [0, 47, 48 * 47, 48 * 48 - 1] {
                    assert_eq!(pixels[4 * n + 3], 0);
                }
                assert_eq!(pixels[4 * (24 * 48 + 24) + 3], 255);
                assert!(
                    pixels
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .any(|p| matches!(p[3], 1..=254))
                );
            }
            // The root is at ground level, so the feet end at the centre line.
            "feet" => assert!((30..=33).contains(rows.last().unwrap()), "{rows:?}"),
            "card" => {
                assert!(pixels.as_chunks::<4>().0.iter().all(|p| p[3] == 255));
                assert!(pixels.as_chunks::<4>().0.contains(&[7, 13, 29, 255]));
            }
            _ => (),
        }
    }
    assert!(heights[1] < heights[0], "{heights:?}");
    render();
    assert!(first == snapshot());
    let unit = portrait_unit(
        &out,
        json!([{"name":"target","size":[32,32],"bone":"absent","radius":1}]),
    );
    let error = stderr(&run_art("portrait", &unit, &out));
    assert!(
        error.contains("target") && error.contains("bone"),
        "{error}"
    );
}

#[test]
fn all_without_portraits_skips_the_step_silently() {
    let out = fresh("art-all-no-portrait");
    let result = art("all", &out);
    if stderr(&result).contains("Blender not found") {
        return;
    }
    assert_ran("all", &result);
    assert!(!String::from_utf8_lossy(&result.stdout).contains("== portrait"));
    assert!(!out.join("portrait").exists());
}

#[cfg(feature = "golden")]
#[test]
fn portrait_full_follows_a_raised_body() {
    use amper_assets::{TexturePacking, Track, read_zpak, write_zpak};
    let out = seeded("portrait-raised");
    assert_ran("pack", &art("pack", &out));
    let path = out.join("pack/bobbin.zpak");
    let mut model = read_zpak(&fs::read(&path).unwrap()).unwrap();
    let body = model
        .skin
        .as_ref()
        .unwrap()
        .bones
        .iter()
        .position(|b| b.name == "body")
        .unwrap();
    let clip = &mut model.clips[0];
    let track = clip
        .tracks
        .iter_mut()
        .find(|t| t.bone as usize == body)
        .unwrap();
    let Some(Track::Samples(samples)) = &mut track.translation else {
        panic!("expected animated body")
    };
    // Lift the shell far above its legs for one frame, beyond the bind bounds.
    samples[6].y += 1.;
    let seconds = 6. / f32::from(clip.fps);
    fs::write(
        &path,
        write_zpak(&model, 256, &TexturePacking::Bc7).unwrap(),
    )
    .unwrap();
    let unit = portrait_unit(
        &out,
        serde_json::json!([{"name":"lift","frame":"full","size":[128,128],"seconds":seconds,"yaw":0,"pitch":0}]),
    );
    assert_ran("portrait", &run_art("portrait", &unit, &out));
    let file = fs::File::open(out.join("portrait/lift.png")).unwrap();
    let mut reader = png::Decoder::new(std::io::BufReader::new(file))
        .read_info()
        .unwrap();
    let mut pixels = vec![0; reader.output_buffer_size().unwrap()];
    reader.next_frame(&mut pixels).unwrap();
    let covered: Vec<_> = pixels
        .as_chunks::<512>()
        .0
        .iter()
        .map(|row| row.as_chunks::<4>().0.iter().any(|p| p[3] > 0))
        .collect();
    assert!(covered[..9].iter().all(|&v| !v) && covered[119..].iter().all(|&v| !v));
    assert!(covered[9..15].contains(&true) && covered[113..119].contains(&true));
    assert!(
        covered[60..80].iter().all(|&v| !v),
        "expected a gap between the raised shell and legs"
    );
}

#[cfg(not(feature = "golden"))]
#[test]
fn json_gameview_skips() {
    let data = summary("gameview", &sample(), &fresh("json-gameview"), "skipped");
    assert_eq!(data["artifacts"], serde_json::json!({}));
}

#[test]
fn json_setup_errors_and_failed_checks_do_not_reuse_results() {
    let out = seeded("json-missing");
    fs::remove_file(out.join("export/bobbin.glb")).unwrap();
    fs::write(out.join("check.json"), "stale").unwrap();
    let data = summary("check", &sample(), &out, "failed");
    assert!(data["measured"].is_null());
    assert!(data["artifacts"]["check"].is_string());
    let bad = options("doctor", &out, &out, &["--json"]);
    assert_eq!(bad.status.code(), Some(1));
    let data: serde_json::Value = serde_json::from_slice(&bad.stdout).unwrap();
    assert_eq!(data["steps"][0]["status"], "failed");
    assert!(stderr(&bad).contains("problem: art.json"));
}

#[test]
fn doctor_exit_code_is_independent_of_option_order() {
    let out = fresh("doctor-options");
    let result = Command::new(env!("CARGO_BIN_EXE_amper"))
        .args(["art", "--json", "doctor"])
        .arg(&out)
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(1));
    let data: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(data["steps"][0]["step"], "doctor");
}

#[test]
fn json_portrait_tracks_configured_files() {
    let out = seeded("json-portrait");
    assert_ran("pack", &art("pack", &out));
    let unit = portrait_unit(&out, serde_json::json!([{"name":"icon","size":[48,48]}]));
    let golden = cfg!(feature = "golden");
    let data = summary(
        "portrait",
        &unit,
        &out,
        if golden { "ok" } else { "skipped" },
    );
    if golden {
        for (key, file) in [
            ("portrait:icon", "icon.png"),
            ("portrait_sheet", "sheet.png"),
            ("portraits", "portraits.json"),
        ] {
            let path = out.join("portrait").join(file);
            assert_eq!(data["artifacts"][key], path.to_str().unwrap());
            assert!(path.is_file());
        }
    } else {
        assert_eq!(data["artifacts"], serde_json::json!({}));
    }
}

#[test]
fn lod_targets_survive_import_and_pack() {
    for dense in [false, true] {
        let unit = fresh(&format!("lod-{dense}"));
        fs::create_dir_all(&unit).unwrap();
        let out = unit.join("out");
        let mut script = fs::read_to_string(sample().join("build.py")).unwrap();
        if dense {
            script = script.replace("sphere(20, 10,", "sphere(160, 80,");
        }
        fs::write(unit.join("build.py"), script).unwrap();
        let mut cfg: serde_json::Value =
            serde_json::from_slice(&fs::read(sample().join("art.json")).unwrap()).unwrap();
        cfg["references"] = serde_json::json!([]);
        cfg["export"] = serde_json::json!({"lods":[900,500,300]});
        cfg["budgets"]["triangles"] = 900.into();
        cfg["budgets"]["lod_triangles"] = serde_json::json!([500, 300]);
        fs::write(unit.join("art.json"), cfg.to_string()).unwrap();
        if !build_or_skip(&unit, &out) {
            return;
        }
        for step in ["export", "check"] {
            assert_ran(step, &run_art(step, &unit, &out));
        }
    }
}

#[test]
fn two_materials_bake_to_a_lit_atlas() {
    use amper_client_core::DataPath;
    let unit = fresh("baked-atlas");
    fs::create_dir_all(&unit).unwrap();
    let out = unit.join("out");
    let script = fs::read_to_string(sample().join("build.py")).unwrap();
    fs::write(unit.join("build.py"),format!("{script}\nfor obj in scene.objects:\n    if obj.type == 'MESH' and obj.data.materials[0] != SHELL:\n        obj.data.materials[0] = SKIN\nshader = SKIN.node_tree.nodes['Principled BSDF']\nshader.inputs['Emission Color'].default_value = (0.1, 0, 0, 1)\nshader.inputs['Emission Strength'].default_value = 2\n")).unwrap();
    let mut cfg: serde_json::Value =
        serde_json::from_slice(&fs::read(sample().join("art.json")).unwrap()).unwrap();
    cfg["references"] = serde_json::json!([]);
    cfg["budgets"]["texture_bytes"] = 500000.into();
    cfg["budgets"]["packed_bytes"] = 500000.into();
    cfg["export"] = serde_json::json!({"lods":[1000,600],"bake":{"size":256,"team_material":"Shell","team_channel":"alpha","preview_tint":[0.1,0.3,1.0]}});
    fs::write(unit.join("art.json"), cfg.to_string()).unwrap();
    if !build_or_skip(&unit, &out) {
        return;
    }
    for step in ["export", "check", "pack"] {
        assert_ran(step, &run_art(step, &unit, &out));
    }
    let model = amper_assets::read_model(
        &DataPath::new(out.join("export/bobbin.glb")),
        Some(&DataPath::new(out.join("export/bobbin.anim.json"))),
    )
    .unwrap();
    assert_eq!(model.materials.len(), 1);
    let mat = &model.materials[0];
    assert!(mat.name.ends_with("#team_alpha"));
    let packed = amper_assets::read_zpak(&fs::read(out.join("pack/bobbin.zpak")).unwrap()).unwrap();
    assert_eq!(packed.materials[0].name, mat.name);
    let pixels = |t: amper_assets::TextureRef| {
        model.textures[t.texture as usize].mips[0]
            .bytes
            .as_chunks::<4>()
            .0
            .iter()
    };
    let base = mat.base_color_texture.unwrap();
    assert!(pixels(base).any(|p| p[3] > 250 && p[0] > 40));
    assert!(pixels(base).any(|p| p[3] == 128 && p[0] > 20));
    assert!(pixels(mat.emissive_texture.unwrap()).any(|p| p[0] > 80 && p[1] == 0));
    #[cfg(feature = "golden")]
    {
        assert_ran("gameview", &run_art("gameview", &unit, &out));
        let sheet = Sheet::read(&out.join("gameview/gameview.png"), 2);
        assert!(
            sheet
                .tile(0, 0)
                .iter()
                .filter(|p| p[2] > 35 && p[2] > p[0].saturating_add(15))
                .count()
                > 500
        );
    }
}

#[test]
fn changed_reuses_only_verified_pack_bytes() {
    let out = seeded("changed-pack");
    let run = |step| {
        let result = options(step, &sample(), &out, &["--changed", "--json"]);
        assert_ran(step, &result);
        result
    };
    run("check");
    let checked = out.join(".work/checked.zpak");
    let bytes = fs::read(&checked).unwrap();
    assert!(stderr(&run("pack")).contains("reusing checked bytes"));
    assert!(stderr(&run("pack")).contains("pack unchanged"));
    let pack = out.join("pack/bobbin.zpak");
    fs::write(&pack, b"broken").unwrap();
    assert!(stderr(&run("pack")).contains("reusing checked bytes"));
    assert_eq!(fs::read(&pack).unwrap(), bytes);
    fs::write(&checked, b"wrong").unwrap();
    fs::remove_file(&pack).unwrap();
    assert!(!stderr(&run("pack")).contains("reusing checked bytes"));
    assert_eq!(fs::read(&pack).unwrap(), bytes);
    assert!(!stderr(&run("check")).contains("check unchanged"));
    assert_eq!(fs::read(&checked).unwrap(), bytes);
    let sidecar = out.join("export/bobbin.anim.json");
    fs::write(&sidecar, b"broken").unwrap();
    let failed = options("check", &sample(), &out, &["--changed"]);
    assert!(!failed.status.success());
    assert!(!out.join(".work/changed-check.json").exists());
}

#[test]
fn changed_all_only_rebuilds_the_packet_for_style_edits() {
    let unit = fresh("changed-all");
    fs::create_dir_all(&unit).unwrap();
    for file in ["art.json", "build.py", "reference.png"] {
        fs::copy(sample().join(file), unit.join(file)).unwrap();
    }
    let path = unit.join("art.json");
    let mut cfg: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    cfg["review"] =
        serde_json::json!({"engine":"workbench","turntable":4,"tile":128,"poses":2,"samples":1});
    fs::write(&path, cfg.to_string()).unwrap();
    let run = || {
        Command::new(env!("CARGO_BIN_EXE_amper"))
            .args(["art", "all", "--changed", "--json"])
            .arg(&unit)
            .output()
            .unwrap()
    };
    let first = run();
    if stderr(&first).contains("Blender not found") {
        return;
    }
    assert_ran("all", &first);
    let ran = || {
        let result = run();
        assert_ran("all", &result);
        let data: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
        data["steps"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|s| s["status"] == "ok")
            .map(|s| s["step"].as_str().unwrap().to_owned())
            .collect::<Vec<_>>()
    };
    assert!(ran().is_empty());
    cfg["style"] = "New colours".into();
    fs::write(&path, cfg.to_string()).unwrap();
    assert_eq!(ran(), ["critique"]);
    cfg["budgets"]["triangles"] = 2000.into();
    fs::write(&path, cfg.to_string()).unwrap();
    assert_eq!(ran(), ["check"]);
    fs::remove_file(unit.join("out/pack/bobbin.zpak")).unwrap();
    assert_eq!(ran(), ["pack"]);
}

#[test]
fn ci_does_not_reuse_a_local_check_without_the_validator() {
    let out = seeded("changed-validator");
    let check = |ci: &str| {
        Command::new(env!("CARGO_BIN_EXE_amper"))
            .args(["art", "check", "--changed"])
            .arg(sample())
            .arg("--out")
            .arg(&out)
            .env("CI", ci)
            .env("PATH", &out)
            .output()
            .unwrap()
    };
    assert_ran("check", &check("false"));
    let strict = check("true");
    assert!(!strict.status.success());
    assert!(stderr(&strict).contains("gltf_validator"));
}

#[test]
fn changed_check_replaces_a_stale_pass_when_the_export_is_missing() {
    let out = seeded("changed-missing");
    fs::remove_file(out.join("export/bobbin.glb")).unwrap();
    let report = out.join("check.json");
    fs::write(&report, r#"{"passed":true}"#).unwrap();
    let result = options("check", &sample(), &out, &["--changed", "--json"]);
    assert!(!result.status.success());
    let data: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(data["steps"][0]["status"], "failed");
    assert_eq!(data["artifacts"]["check"], report.to_str().unwrap());
    let saved: serde_json::Value = serde_json::from_slice(&fs::read(report).unwrap()).unwrap();
    assert_eq!(saved["passed"], false);
    assert!(
        saved["error"]
            .as_str()
            .unwrap()
            .contains("amper art export")
    );
}

#[test]
fn changed_critique_explains_how_to_replace_a_draft() {
    let out = seeded("changed-draft");
    fs::create_dir(out.join("review")).unwrap();
    fs::write(out.join("review/draft.png"), []).unwrap();
    let result = options("critique", &sample(), &out, &["--changed"]);
    assert!(!result.status.success());
    assert!(stderr(&result).contains("without --draft"));
}
