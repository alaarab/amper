use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

fn read(path: impl AsRef<Path>) -> Value {
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}
fn write(path: impl AsRef<Path>, value: Value) {
    fs::write(path, value.to_string()).unwrap();
}
fn unit(test: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(test);
    if dir.exists() {
        fs::remove_dir_all(&dir).unwrap();
    }
    fs::create_dir_all(&dir).unwrap();
    for file in ["art.json", "build.py", "reference.png"] {
        fs::copy(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../tests/art/bobbin")
                .join(file),
            dir.join(file),
        )
        .unwrap();
    }
    dir
}
fn art(dir: &Path, step: &str) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_amper"));
    cmd.args(["art", step])
        .arg(dir)
        .env_remove("AMPER_ART_KIT_ROOTS")
        .env_remove("AMPER_ART_PYTHON");
    cmd
}
fn fails(cmd: &mut Command) -> String {
    let result = cmd.output().unwrap();
    assert!(!result.status.success());
    String::from_utf8(result.stderr).unwrap()
}
#[test]
fn profile_merges_keys_replaces_lists_and_guards_output() {
    let dir = unit("profile-output");
    let profile = dir.join("Blue_2-x.json");
    write(
        &profile,
        json!({"budgets":{"bones":8},"clips":[{"name":"rest","action":"idle","loop":true}],"palette":{"eye":1}}),
    );
    let err = fails(art(&dir, "export").arg("--profile").arg(&profile));
    let out = dir.join("out-Blue_2-x");
    assert!(
        out.join(".amper-art-out").exists() && err.contains("bobbin.blend"),
        "{err}"
    );
    for other in [None, Some("green.json")] {
        let mut cmd = art(&dir, "check");
        if let Some(file) = other {
            write(dir.join(file), json!({}));
            cmd.arg("--profile").arg(dir.join(file));
        }
        let err = fails(cmd.arg("--out").arg(&out));
        assert!(err.contains("Blue_2-x"), "{err}");
    }
    let err = fails(
        art(&dir, "export")
            .arg("--profile")
            .arg(profile)
            .arg("--out")
            .arg(dir.join("out")),
    );
    assert!(err.contains("bobbin.blend"), "{err}");
    let err = fails(art(&dir, "export").arg("--out").arg(dir.join("out")));
    assert!(err.contains("Blue_2-x"), "{err}");
}
#[test]
fn profile_lists_bad_fields() {
    let dir = unit("profile-errors");
    for file in ["bad name.json", "bad.json"] {
        let path = dir.join(file);
        write(
            &path,
            json!({"name":"x","build":{},"typo":1,"review":{"oops":2,"tile":1},"fps":0,"clips":[{"name":"a","action":"","loop":true}]}),
        );
        let err = fails(art(&dir, "check").arg("--profile").arg(path));
        assert!(err.contains(file), "{err}");
        if file == "bad.json" {
            for field in [
                "name",
                "build",
                "typo",
                "review.oops",
                "review.tile",
                "fps",
                "action",
            ] {
                assert!(err.contains(field), "{err}");
            }
        }
    }
}

fn add_kit(dir: &Path) {
    let file = dir.join("art.json");
    let mut cfg = read(&file);
    cfg["build"] =
        json!({"kits":[{"name":"paint","version":"1"}],"python_path":["local"],"inputs":["local"]});
    cfg["palette"] = json!({"eye":"blue"});
    write(file, cfg);
    fs::create_dir(dir.join("local")).unwrap();
}
#[test]
fn kit_errors_name_kit_and_roots() {
    let dir = unit("kit-errors");
    add_kit(&dir);
    let root = dir.join("kits");
    let kit = root.join("paint");
    let manifest = kit.join("kit.json");
    let err = fails(&mut art(&dir, "build"));
    assert!(
        err.contains("paint") && err.contains("AMPER_ART_KIT_ROOTS"),
        "{err}"
    );
    let check = |reason: &str| {
        let err = fails(art(&dir, "build").env("AMPER_ART_KIT_ROOTS", &root));
        for word in ["paint", root.to_str().unwrap(), reason] {
            assert!(err.contains(word), "{err}");
        }
    };
    check("not found");
    fs::create_dir_all(&kit).unwrap();
    check("kit.json");
    fs::create_dir(&manifest).unwrap();
    check("kit.json");
    fs::remove_dir(&manifest).unwrap();
    write(&manifest, json!({"name":"other","version":"1"}));
    check("other");
    write(&manifest, json!({"name":"paint","version":"2"}));
    check("version");
    fs::create_dir(dir.join("paint")).unwrap();
    let err = fails(art(&dir, "build").env(
        "AMPER_ART_KIT_ROOTS",
        std::env::join_paths([&root, &dir]).unwrap(),
    ));
    assert!(
        err.contains("paint") && err.contains("multiple") && err.contains(root.to_str().unwrap()),
        "{err}"
    );
}

#[cfg(unix)]
#[test]
fn context_import_order_and_provenance() {
    use std::os::unix::fs::PermissionsExt;
    let dir = unit("kit-context");
    add_kit(&dir);
    let cfg = dir.join("art.json");
    let mut config = read(&cfg);
    config["build"]["kits"]
        .as_array_mut()
        .unwrap()
        .push(json!({"name":"brush"}));
    write(cfg, config);
    let kit = dir.join("paint");
    fs::create_dir_all(kit.join("python")).unwrap();
    fs::create_dir(dir.join("brush")).unwrap();
    write(
        kit.join("kit.json"),
        json!({"name":"paint","version":"1","python_path":["python"]}),
    );
    write(
        dir.join("brush/kit.json"),
        json!({"name":"brush","version":"2"}),
    );
    let profile = dir.join("blue.json");
    write(
        &profile,
        json!({"palette":{"shell":42},"clips":[{"name":"rest","loop":true,"action":"idle"}]}),
    );
    let standin = dir.join("fake");
    fs::write(&standin,"#!/bin/sh\nfor job do :; done\ntouch \"$(dirname \"$job\")/../bobbin.blend\"\necho AMPER_ART_DONE build\n").unwrap();
    fs::set_permissions(&standin, fs::Permissions::from_mode(0o755)).unwrap();
    let out = dir.join("out-blue");
    let build = || {
        let result = art(&dir, "build")
            .arg("--profile")
            .arg(&profile)
            .env("AMPER_ART_KIT_ROOTS", &dir)
            .env("AMPER_BLENDER", &standin)
            .env("AMPER_ART_LOCK", dir.join("lock"))
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        read(out.join("provenance.json"))
    };
    let first = build();
    let job = read(out.join(".work/build.job.json"));
    assert_eq!(
        job["python_path"],
        json!([
            dir,
            dir.join("local"),
            kit.join("python"),
            dir.join("brush")
        ])
    );
    let ctx = read(job["context"].as_str().unwrap());
    assert_eq!(ctx["unit"], "bobbin");
    assert_eq!(ctx["profile"], "blue");
    assert_eq!(ctx["palette"], json!({"eye":"blue","shell":42}));
    assert_eq!(ctx["clips"].as_array().unwrap().len(), 1);
    assert_eq!(ctx["clips"][0]["action"], "idle");
    assert_eq!(
        ctx["kits"][0],
        json!({"name":"paint","version":"1","folder":kit})
    );
    for ignored in [".git", "__pycache__"] {
        fs::create_dir(kit.join(ignored)).unwrap();
        fs::write(kit.join(ignored).join("x"), "junk").unwrap();
    }
    assert_eq!(first, build());
    assert_eq!(first["tool_version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(first["profile_sha256"].as_str().unwrap().len(), 64);
    fs::write(kit.join("python/a.py"), "1").unwrap();
    let second = build();
    assert_ne!(first["kits"][0]["sha256"], second["kits"][0]["sha256"]);
    fs::write(kit.join("python/a.py"), "2").unwrap();
    fs::write(dir.join("local/input"), "3").unwrap();
    let third = build();
    assert_ne!(second["kits"][0]["sha256"], third["kits"][0]["sha256"]);
    assert_ne!(second["unit_sha256"], third["unit_sha256"]);
    let result = art(&dir, "build")
        .env("AMPER_ART_KIT_ROOTS", &dir)
        .env("AMPER_BLENDER", &standin)
        .env("AMPER_ART_LOCK", dir.join("lock"))
        .output()
        .unwrap();
    assert!(result.status.success());
    let ctx = read(dir.join("out/.work/context.json"));
    assert!(ctx["profile"].is_null());
    assert_eq!(ctx["clips"][0]["action"], "idle");
    fs::create_dir(dir.join("out/export")).unwrap();
    for file in ["bobbin.glb", "bobbin.anim.json"] {
        fs::copy(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../tests/art/bobbin/export")
                .join(file),
            dir.join("out/export").join(file),
        )
        .unwrap();
    }
    write(
        dir.join("brush/kit.json"),
        json!({"name":"brush","version":"3"}),
    );
    let err = fails(art(&dir, "check").env("AMPER_ART_KIT_ROOTS", &dir));
    assert!(err.contains("brush") && err.contains("version"), "{err}");
}

#[test]
fn two_profiles_pack_different_pixels_and_clip_names() {
    let dir = unit("two-packs");
    add_kit(&dir);
    let script = dir.join("build.py");
    let source = fs::read_to_string(&script).unwrap();
    fs::write(
        script,
        format!(
            "import sys\nsys.dont_write_bytecode = True\nimport sample_paint\n{}",
            source.replace("(0.55, 0.16, 0.08)", "sample_paint.shell()")
        ),
    )
    .unwrap();
    for (name, color) in [("rest", [1, 0, 0]), ("wait", [0, 0, 1])] {
        let profile = dir.join(format!("{name}.json"));
        write(
            &profile,
            json!({"palette":{"shell":color},"clips":[{"name":name,"action":"idle","loop":true}],"pack":{"color_encoding":"rgba8"}}),
        );
        for step in ["build", "export", "pack"] {
            let output = art(&dir, step)
                .arg("--profile")
                .arg(&profile)
                .env(
                    "AMPER_ART_KIT_ROOTS",
                    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/art/kits"),
                )
                .output()
                .unwrap();
            let err = String::from_utf8_lossy(&output.stderr);
            if err.contains("Blender not found") {
                eprintln!("skipped: {err}");
                return;
            }
            assert!(output.status.success(), "{step}: {err}");
        }
        let model = amper_assets::read_zpak(
            &fs::read(dir.join(format!("out-{name}/pack/bobbin.zpak"))).unwrap(),
        )
        .unwrap();
        assert_eq!(model.clips.len(), 1);
        assert_eq!(model.clips[0].name, name);
        let rgb = color.map(|channel| channel as u8 * 255);
        assert!(model.textures.iter().any(|t| {
            t.mips[0]
                .bytes
                .as_chunks::<4>()
                .0
                .iter()
                .any(|pixel| pixel[..3] == rgb)
        }));
    }
}

#[test]
fn profile_names_each_invalid_clip_and_event_field() {
    let dir = unit("profile-clips");
    let profile = dir.join("clips.json");
    write(
        &profile,
        json!({"clips":[{"name":"rest","loop":"yes","action":42,"bad":1,"events":[{"name":true,"frame":"late","typo":0}]},{"name":"other","loop":true,"strike":[3,1]}]}),
    );
    let err = fails(art(&dir, "export").arg("--profile").arg(profile));
    for field in [
        "clips[0].loop",
        "clips[0].action",
        "clips[0].bad",
        "clips[0].events[0].name",
        "clips[0].events[0].frame",
        "clips[0].events[0].typo",
        "strike",
    ] {
        assert!(err.contains(field), "{err}");
    }
}

#[test]
fn draft_uses_profile_output_and_reports_build_inputs() {
    let dir = unit("profile-draft");
    add_kit(&dir);
    let profile = dir.join("blue.json");
    write(&profile, json!({}));
    let result = art(&dir, "all")
        .env(
            "AMPER_ART_KIT_ROOTS",
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/art/kits"),
        )
        .args(["--draft", "--json", "--profile"])
        .arg(profile)
        .output()
        .unwrap();
    let log = String::from_utf8_lossy(&result.stderr);
    if log.contains("Blender not found") {
        return;
    }
    assert!(result.status.success(), "{log}");
    let data: Value = serde_json::from_slice(&result.stdout).unwrap();
    let out = dir.join("out-blue");
    let draft = out.join("review/draft.png");
    assert!(draft.is_file() && !dir.join("out").exists());
    assert_eq!(data["artifacts"]["draft"], draft.to_str().unwrap());
    assert_eq!(data["profile"], "blue");
    assert_eq!(data["provenance"], read(out.join("provenance.json")));
    let kit = &data["provenance"]["kits"][0];
    assert_eq!(kit["name"], "paint");
    assert_eq!(kit["version"], "1");
    assert_eq!(kit["sha256"].as_str().unwrap().len(), 64);
}

#[test]
fn doctor_checks_profile_kits_and_slots() {
    let dir = unit("profile-doctor");
    add_kit(&dir);
    let file = dir.join("blue.json");
    write(&file, json!({"budgets":{"triangles":1800}}));
    let run = || {
        let result = art(&dir, "doctor")
            .arg("--profile")
            .arg(&file)
            .env("AMPER_ART_KIT_ROOTS", &dir)
            .env("AMPER_ART_SLOTS", "1")
            .env("AMPER_BLENDER", std::env::current_exe().unwrap())
            .output()
            .unwrap();
        String::from_utf8(result.stdout).unwrap()
    };
    let report = run();
    for label in [
        "slot 1:",
        "problem: build.kits",
        "paint",
        "ok: profile",
        "out-blue",
    ] {
        assert!(report.contains(label), "{report}");
    }
    fs::create_dir(dir.join("paint")).unwrap();
    let kit = dir.join("paint/kit.json");
    write(&kit, json!({"name":"paint","version":"2"}));
    assert!(run().contains("problem: build.kits"));
    write(&kit, json!({"name":"paint","version":"1"}));
    assert!(run().contains("ok: build.kits"));
    fs::write(&file, "{").unwrap();
    assert!(run().contains("problem: profile"));
    assert!(!dir.join("out-blue").exists());
}

#[test]
fn doctor_json_includes_profile_and_kit_hash() {
    let dir = unit("doctor-json-inputs");
    add_kit(&dir);
    let file = dir.join("blue.json");
    write(&file, json!({}));
    let result = art(&dir, "doctor")
        .args(["--json", "--profile"])
        .arg(file)
        .env(
            "AMPER_ART_KIT_ROOTS",
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/art/kits"),
        )
        .output()
        .unwrap();
    let data: Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(data["profile"], "blue");
    let source = &data["provenance"]["kits"][0];
    assert_eq!(source["name"], "paint");
    assert_eq!(source["version"], "1");
    assert_eq!(source["sha256"].as_str().unwrap().len(), 64);
}

/// Drive the actual command, using the checked-in export in place of Blender.
#[cfg(unix)]
#[test]
fn watch_rebuilds_for_external_kits_and_keeps_the_last_good_pack() {
    use std::{
        io::{BufRead, BufReader},
        os::unix::fs::PermissionsExt,
        process::{Child, Stdio},
        sync::mpsc,
        time::Duration,
    };
    struct Watch(Child);
    impl Drop for Watch {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let root = unit("art-watch");
    let dir = root.join("actor");
    fs::create_dir(&dir).unwrap();
    for file in ["art.json", "build.py", "reference.png"] {
        fs::rename(root.join(file), dir.join(file)).unwrap();
    }
    let kit = root.join("paint");
    fs::create_dir(&kit).unwrap();
    write(kit.join("kit.json"), json!({"name":"paint","version":"1"}));
    let config = dir.join("art.json");
    let mut doc = read(&config);
    doc["build"] = json!({"kits":[{"name":"paint"}]});
    write(&config, doc.clone());
    let fake = root.join("blender");
    fs::write(&fake,r#"#!/bin/sh
set -eu
case "$*" in
    *run_build.py*) touch "$OUT/bobbin.blend" "$OUT/.work/build.json"; echo build >> "$OUT/calls"; echo AMPER_ART_DONE build ;;
    *export_unit.py*) touch "$OUT/export/report.json"; cp "$SAMPLE/bobbin.glb" "$SAMPLE/bobbin.anim.json" "$OUT/export/"; echo AMPER_ART_DONE export ;;
    *) exit 1 ;;
esac
"#).unwrap();
    fs::set_permissions(&fake, fs::Permissions::from_mode(0o755)).unwrap();
    let mut command = art(&dir, "watch");
    command
        .env("AMPER_BLENDER", fake)
        .env("AMPER_ART_KIT_ROOTS", &root)
        .env("AMPER_ART_LOCK", root.join("fake.lock"))
        .env("AMPER_ART_SLOTS", "1")
        .env("AMPER_ART_MAX_LOAD", "100000")
        .env("OUT", dir.join("out"))
        .env(
            "SAMPLE",
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/art/bobbin/export"),
        )
        .stdout(Stdio::piped());
    let mut watch = Watch(command.spawn().unwrap());
    let output = watch.0.stdout.take().unwrap();
    let (send, receive) = mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(output).lines() {
            if send.send(line.unwrap()).is_err() {
                break;
            }
        }
    });
    let next = |suffix: &str| {
        // wall-clock: hang guard for a watcher that never publishes
        let line = receive.recv_timeout(Duration::from_secs(60)).unwrap();
        assert!(
            line.starts_with("art watch ") && line.contains(suffix),
            "{line}"
        );
    };
    next("bobbin.zpak");
    let pack = dir.join("out/pack/bobbin.zpak");
    let old = fs::read(&pack).unwrap();
    assert!(!old.is_empty());
    fs::remove_file(&pack).unwrap();
    fs::write(kit.join("helper.py"), "changed").unwrap();
    next("bobbin.zpak");
    assert!(pack.is_file());
    doc["budgets"]["triangles"] = json!(1);
    write(config, doc);
    next("failed: check");
    assert_eq!(fs::read(pack).unwrap(), old);
    assert_eq!(
        fs::read_to_string(dir.join("out/calls")).unwrap(),
        "build\nbuild\n"
    );
}

#[test]
fn doctor_reports_missing_source_texture_and_kit_import() {
    let dir = unit("doctor-sources");
    add_kit(&dir);
    fs::create_dir(dir.join("paint")).unwrap();
    write(
        dir.join("paint/kit.json"),
        json!({"name":"paint","version":"1","python_path":["missing-lib"]}),
    );
    let path = dir.join("art.json");
    let mut config = read(&path);
    config["export"] = json!({"texture":"{unit}/missing.png"});
    write(path, config);
    let result = art(&dir, "doctor")
        .env("AMPER_ART_KIT_ROOTS", &dir)
        .output()
        .unwrap();
    let report = String::from_utf8(result.stdout).unwrap();
    for source in ["missing-lib", "missing.png"] {
        assert!(
            report
                .lines()
                .any(|line| line.starts_with("problem:") && line.contains(source)),
            "{report}"
        );
    }
    assert!(!dir.join("out").exists());
}

#[cfg(unix)]
#[test]
fn changed_tracks_replacement_blender_scripts() {
    use std::os::unix::fs::PermissionsExt;
    let dir = unit("changed-scripts");
    let scripts = dir.join("scripts");
    fs::create_dir(&scripts).unwrap();
    let script = scripts.join("run_build.py");
    fs::write(&script, "first").unwrap();
    let fake = dir.join("fake");
    fs::write(
        &fake,
        r#"#!/bin/sh
touch "$OUT/bobbin.blend" "$OUT/.work/build.json"
echo AMPER_ART_DONE build
"#,
    )
    .unwrap();
    fs::set_permissions(&fake, fs::Permissions::from_mode(0o755)).unwrap();
    let build = || {
        let result = art(&dir, "build")
            .args(["--changed", "--json"])
            .env("AMPER_ART_PYTHON", &scripts)
            .env("AMPER_BLENDER", &fake)
            .env("AMPER_ART_LOCK", dir.join("lock"))
            .env("AMPER_ART_MAX_LOAD", "100000")
            .env("OUT", dir.join("out"))
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        serde_json::from_slice::<Value>(&result.stdout).unwrap()["steps"][0]["status"].clone()
    };
    assert_eq!(build(), "ok");
    assert_eq!(build(), "skipped");
    fs::write(script, "edited").unwrap();
    assert_eq!(build(), "ok");
}
