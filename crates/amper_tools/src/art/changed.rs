//! Content-based receipts for successful steps. Each receipt binds both sides
//! of a step so a missing, replaced or partially written output is a miss.
use super::{Result, Unit, blender, kits, provenance};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{fs, path::PathBuf};

#[derive(Deserialize, Serialize)]
struct Receipt {
    inputs: String,
    outputs: String,
}

pub(super) struct Step {
    path: PathBuf,
    inputs: String,
    outputs: Vec<PathBuf>,
}

pub(super) fn checked(unit: &Unit) -> PathBuf {
    unit.work_dir().join("checked.zpak")
}

impl Step {
    /// Hash a pipeline step's inputs and identify its expected outputs for reuse checks.
    ///
    /// # Errors
    ///
    /// Reports input lookup, dependency resolution or hashing failures.
    ///
    /// # Panics
    ///
    /// Panics for a step outside the supported pipeline.
    pub fn new(unit: &Unit, step: &str, draft: bool, backend: &str) -> Result<Self> {
        let c = &unit.config;
        let work = unit.work_dir();
        let mut files = Vec::new();
        let mut outputs = Vec::new();
        let mut export = c.export.clone();
        let tint = export.bake.as_mut().and_then(|b| b.preview_tint.take());
        let channel = export.bake.as_ref().and_then(|b| b.team_channel.as_deref());
        if matches!(step, "build" | "review") || (step == "export" && export.script.is_none()) {
            files.extend(std::env::var_os("AMPER_ART_PYTHON").map(PathBuf::from));
        }
        let settings = match step {
            "build" => {
                files.push(unit.dir.join(&c.build.script));
                files.extend(
                    c.build
                        .inputs
                        .iter()
                        .chain(&c.build.python_path)
                        .map(|p| unit.dir.join(p)),
                );
                if let Some(texture) = unit.texture()?.filter(|path| path.starts_with(&unit.out)) {
                    outputs.push(texture);
                }
                let kits = kits::resolve(&c.build.kits)?;
                outputs.extend([
                    unit.blend(),
                    work.join("build.json"),
                    work.join("context.json"),
                    unit.out.join(provenance::FILE),
                ]);
                json!([
                    c.build,
                    c.palette,
                    c.clips,
                    c.fps,
                    c.export.armature,
                    unit.profile_name(),
                    provenance::kit_sources(&kits)?,
                    kits.iter().map(|k| &k.folder).collect::<Vec<_>>()
                ])
            }
            "export" => {
                unit.require(&unit.blend(), "build")?;
                files.push(unit.blend());
                if let Some(script) = &export.script {
                    files.push(unit.dir.join(script));
                    files.extend(c.build.inputs.iter().map(|p| unit.dir.join(p)));
                } else {
                    outputs.push(unit.export_dir().join("report.json"));
                    files.extend(unit.texture()?);
                }
                outputs.push(unit.glb());
                outputs.extend(unit.sidecar());
                json!([export, c.fps, c.clips, c.skeleton.feet, c.skeleton.toes])
            }
            "check" | "pack" => {
                unit.require(&unit.glb(), "export")?;
                let glb = unit.glb();
                files.extend(
                    amper_assets::glb_dependencies(&amper_client_core::DataPath::new(&glb))
                        .map_err(|e| format!("{}: {e}", glb.display()))?,
                );
                let sidecar = glb.with_extension("anim.json");
                if unit.sidecar().is_some() || sidecar.try_exists().map_err(|e| e.to_string())? {
                    files.push(sidecar);
                }
                files.push(glb);
                if step == "check" {
                    let record = unit.out.join(provenance::FILE);
                    if record.exists() {
                        files.push(record);
                    }
                    outputs.extend([unit.out.join("check.json"), checked(unit)]);
                    json!([
                        c.pack,
                        c.budgets,
                        c.skeleton,
                        c.clips,
                        c.fps,
                        c.build.kits,
                        amper_tools::in_ci(),
                        provenance::problems(unit)?
                    ])
                } else {
                    outputs.push(unit.zpak());
                    json!([c.pack, c.budgets.packed_bytes])
                }
            }
            "review" => {
                files.extend([unit.blend(), work.join("build.json")]);
                files.extend(unit.references());
                outputs.push(if draft { unit.draft() } else { unit.sheet() });
                outputs.push(
                    unit.review_dir()
                        .join(if draft { "draft-frames" } else { "frames" }),
                );
                json!([
                    draft,
                    (!draft).then_some(&c.review),
                    c.references,
                    c.clips,
                    c.export.armature
                ])
            }
            "critique" => {
                super::critique::require_sheet(unit)?;
                files.push(unit.sheet());
                files.extend(unit.references());
                outputs.push(unit.critique_dir());
                json!([c.style, c.review.turntable, c.references, c.clips])
            }
            "gameview" => {
                files.push(unit.zpak());
                outputs.push(unit.out.join("gameview/gameview.png"));
                json!([
                    backend,
                    c.review.tile,
                    c.review.poses,
                    c.clips,
                    tint,
                    channel
                ])
            }
            "portrait" => {
                files.push(unit.zpak());
                outputs.push(unit.out.join("portrait"));
                json!([backend, c.portraits, c.clips, tint, channel])
            }
            _ => unreachable!(),
        };
        let key = json!([
            env!("CARGO_PKG_VERSION"),
            // Keep locally rebuilt tools with changed Blender scripts distinct.
            blender::scripts_hash(),
            amper_assets::PACK_VERSION,
            unit.dir,
            unit.name(),
            step,
            settings,
            provenance::paths(&files)?
        ]);
        let name = if step == "review" && draft {
            "draft"
        } else {
            step
        };
        Ok(Self {
            path: work.join(format!("changed-{name}.json")),
            inputs: provenance::hex(&Sha256::digest(key.to_string())),
            outputs,
        })
    }

    /// Reuse work only when the receipt matches both current inputs and output hashes. Missing
    /// or unreadable data counts as a miss.
    pub fn matches(&self) -> bool {
        blender::read_json::<Receipt>(&self.path).is_ok_and(|receipt| {
            receipt.inputs == self.inputs
                && provenance::paths(&self.outputs).is_ok_and(|hash| hash == receipt.outputs)
        })
    }

    /// Remove the prior receipt before rebuilding, tolerating an absent file.
    ///
    /// # Errors
    ///
    /// Reports failure to delete an existing receipt.
    pub fn invalidate(&self) -> Result<()> {
        if self.path.exists() {
            fs::remove_file(&self.path).map_err(|e| format!("{}: {e}", self.path.display()))?;
        }
        Ok(())
    }

    /// Hash completed outputs and atomically publish their receipt alongside the input hash.
    ///
    /// # Errors
    ///
    /// Reports output hashing, serialization and file replacement failures.
    pub fn save(self) -> Result<()> {
        let receipt = Receipt {
            inputs: self.inputs,
            outputs: provenance::paths(&self.outputs)?,
        };
        let bytes = serde_json::to_vec(&receipt).map_err(|e| e.to_string())?;
        super::pack::write_atomic(&self.path, &bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(name: &str) -> Unit {
        let out = std::env::temp_dir().join(format!("receipt-{name}-{}", std::process::id()));
        let unit = Unit::load(&super::super::sample_dir(), Some(&out)).unwrap();
        fs::create_dir_all(unit.work_dir()).unwrap();
        unit
    }

    #[test]
    fn check_and_pack_track_external_buffers_images_and_implicit_sidecars() {
        let mut unit = fixture("external");
        unit.config.clips.clear();
        let dir = unit.export_dir();
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            unit.glb(),
            json!({
                "asset": {"version": "2.0"},
                "buffers": [{"uri": "mesh.bin", "byteLength": 4}],
                "images": [{"uri": "paint%20map.png"}, {"uri": "unused.png"}],
                "textures": [{"source": 0}],
                "materials": [{"pbrMetallicRoughness": {"baseColorTexture": {"index": 0}}}]
            })
            .to_string(),
        )
        .unwrap();
        let image = dir.join("paint map.png");
        let buffer = dir.join("mesh.bin");
        fs::write(&image, "red").unwrap();
        fs::write(&buffer, "mesh").unwrap();
        for step in ["check", "pack"] {
            let key = || Step::new(&unit, step, false, "").unwrap().inputs;
            let before = key();
            fs::write(&image, "tan").unwrap();
            assert_ne!(before, key());
            fs::write(&image, "red").unwrap();
            fs::write(&buffer, "data").unwrap();
            assert_ne!(before, key());
            fs::write(&buffer, "mesh").unwrap();
            let sidecar = unit.glb().with_extension("anim.json");
            fs::write(&sidecar, "{}").unwrap();
            assert_ne!(before, key());
            fs::remove_file(sidecar).unwrap();
            assert_eq!(before, key());
        }
        fs::remove_dir_all(unit.out).unwrap();
    }

    #[test]
    fn changing_an_external_image_updates_the_published_pixels() {
        use super::super::{Summary, run_step};

        let mut unit = fixture("pixels");
        unit.config.clips.clear();
        unit.config.skeleton = Default::default();
        unit.config.budgets.bones = 0;
        unit.config.pack.color_encoding = "rgba8".into();
        fs::create_dir_all(unit.export_dir()).unwrap();
        // One textured triangle, with just the image outside the GLB.
        let mut json = json!({
            "asset": {"version": "2.0"},
            "scene": 0, "scenes": [{"nodes": [0]}], "nodes": [{"mesh": 0}],
            "buffers": [{"byteLength": 60}],
            "bufferViews": [{"buffer": 0, "byteLength": 36},
                {"buffer": 0, "byteOffset": 36, "byteLength": 24}],
            "accessors": [
                {"bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC3",
                 "min": [0,0,0], "max": [1,1,0]},
                {"bufferView": 1, "componentType": 5126, "count": 3, "type": "VEC2"}
            ],
            "meshes": [{"primitives": [{"attributes": {"POSITION": 0, "TEXCOORD_0": 1}, "material": 0}]}],
            "images": [{"uri": "paint.png"}], "textures": [{"source": 0}],
            "materials": [{"pbrMetallicRoughness": {"baseColorTexture": {"index": 0}}}]
        }).to_string().into_bytes();
        json.resize(json.len().next_multiple_of(4), b' ');
        let mut glb = b"glTF\x02\0\0\0".to_vec();
        glb.extend((28 + json.len() as u32 + 60).to_le_bytes());
        glb.extend((json.len() as u32).to_le_bytes());
        glb.extend(b"JSON");
        glb.extend(json);
        glb.extend(60u32.to_le_bytes());
        glb.extend(b"BIN\0");
        for value in [0f32, 0., 0., 1., 0., 0., 0., 1., 0., 0., 0., 1., 0., 0., 1.] {
            glb.extend(value.to_le_bytes());
        }
        fs::write(unit.glb(), glb).unwrap();

        let publish = |pixel: [u8; 4], check| {
            let mut image = Vec::new();
            let mut encoder = png::Encoder::new(&mut image, 1, 1);
            encoder.set_color(png::ColorType::Rgba);
            encoder
                .write_header()
                .unwrap()
                .write_image_data(&pixel)
                .unwrap();
            fs::write(unit.export_dir().join("paint.png"), image).unwrap();
            let run =
                |step| run_step(&unit, step, "any", false, true, &mut Summary::quiet()).unwrap();
            if check {
                run("check");
            }
            run("pack");
            let model = amper_assets::read_zpak(&fs::read(unit.zpak()).unwrap()).unwrap();
            assert_eq!(model.textures[0].mips[0].bytes, pixel);
        };
        publish([255, 0, 0, 255], true);
        // Both the published and checked packs now contain the old red pixel.
        publish([0, 255, 0, 255], false);
        publish([0, 0, 255, 255], true);
        fs::remove_dir_all(unit.out).unwrap();
    }

    #[test]
    fn build_tracks_generated_texture() {
        let mut unit = fixture("texture");
        unit.config.export.texture = Some("{out}/paint.png".into());
        let texture = unit.out.join("paint.png");
        let build = || Step::new(&unit, "build", false, "").unwrap();
        let step = build();
        for path in [
            unit.blend(),
            unit.work_dir().join("build.json"),
            unit.work_dir().join("context.json"),
            unit.out.join(provenance::FILE),
        ] {
            fs::write(path, "built").unwrap();
        }
        fs::write(&texture, "paint").unwrap();
        step.save().unwrap();
        assert!(build().matches());
        fs::write(texture, "other").unwrap();
        assert!(!build().matches());
        fs::remove_dir_all(unit.out).unwrap();
    }

    #[test]
    fn custom_export_tracks_declared_dependencies() {
        let mut unit = fixture("export");
        let input = unit.out.join("settings");
        unit.config.export.script = Some(unit.dir.join("build.py"));
        unit.dir = unit.out.clone();
        unit.config.build.inputs.push("settings".into());
        fs::write(unit.blend(), "blend").unwrap();
        let key = || Step::new(&unit, "export", false, "").unwrap().inputs;
        fs::write(&input, "first").unwrap();
        let before = key();
        fs::write(input, "other").unwrap();
        assert_ne!(before, key());
        fs::remove_dir_all(unit.out).unwrap();
    }
}
