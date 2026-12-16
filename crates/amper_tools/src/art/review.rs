//! `amper art review`: a contact sheet of the unit from several fixed angles and in key poses
//! of each clip, with its reference images beside the renders. Blender renders the tiles
//! (`blender/render_review.py`); the frames to show and the sheet are worked out here.

use std::{collections::BTreeMap, path::Path};

use serde::{Deserialize, Serialize};

use super::{
    Result, Unit, UnitConfig,
    blender::{Blender, read_json},
    config::{Engine, Review},
    sheet::{self, Image},
};

#[derive(Serialize)]
struct Job<'a> {
    frames_dir: String,
    draft: bool,
    armature: Option<&'a str>,
    tile: u32,
    engine: super::config::Engine,
    samples: u32,
    turntable: Vec<u32>,
    turntable_files: Vec<String>,
    turntable_clip: Option<&'a str>,
    rows: Vec<JobRow<'a>>,
    references: Vec<String>,
}

#[derive(Serialize)]
struct JobRow<'a> {
    action: &'a str,
    clip: &'a str,
    #[serde(rename = "loop")]
    looped: bool,
    frames: Vec<u32>,
    /// Where each frame is rendered, inside the frames folder.
    files: Vec<String>,
}

#[derive(Deserialize)]
struct Manifest {
    turntable: Vec<Turn>,
    rows: Vec<ManifestRow>,
    references: Vec<String>,
}

#[derive(Deserialize)]
struct Turn {
    azimuth: u32,
}

#[derive(Deserialize)]
struct ManifestRow {
    clip: String,
    #[serde(rename = "loop")]
    looped: bool,
    frames: Vec<Shown>,
}

#[derive(Deserialize)]
struct Shown {
    frame: u32,
}

/// What `amper art build` recorded about the saved scene.
#[derive(Deserialize)]
struct Built {
    actions: BTreeMap<String, u32>,
}

fn draft_review() -> Review {
    Review {
        engine: Engine::Workbench,
        turntable: 4,
        poses: 2,
        tile: 192,
        samples: 1,
    }
}

/// Render turntable and clip poses in Blender and assemble a draft or final sheet with
/// references.
///
/// # Errors
///
/// Reports input, Blender, image processing and file failures.
pub fn run(unit: &Unit, draft: bool, summary: &mut super::Summary) -> Result<()> {
    unit.require(&unit.blend(), "build")?;
    let built: Built = read_json(&unit.work_dir().join("build.json"))?;
    let mut config = unit.config.clone();
    if draft {
        config.review = draft_review();
    }
    let config = &config;
    let review = &config.review;
    let rows = job_rows(config, &built.actions)?;
    // Size the sheet before rendering, taking each reference as square (its tallest).
    let mut counts = vec![review.turntable as usize];
    counts.extend(rows.iter().map(|row| row.frames.len()));
    sheet::layout(review.tile, &counts, &vec![[1, 1]; config.references.len()])?;
    let blender = Blender::find()?;
    let frames_dir = unit
        .review_dir()
        .join(if draft { "draft-frames" } else { "frames" });
    let job = Job {
        draft,
        frames_dir: blender.path(&frames_dir)?,
        armature: config.export.armature.as_deref(),
        tile: review.tile,
        engine: review.engine,
        samples: review.samples,
        turntable: azimuths(review.turntable),
        turntable_files: (0..review.turntable as usize).map(turn_file).collect(),
        turntable_clip: config.clips.first().map(|clip| clip.name.as_str()),
        rows,
        references: unit
            .references()
            .iter()
            .map(|path| blender.path(path))
            .collect::<Result<_>>()?,
    };
    let done = blender.run_script(
        unit,
        "review",
        Some(&unit.blend()),
        "render_review.py",
        &job,
        summary,
    )?;
    summary.say(format_args!("{done}"));
    let path = if draft { unit.draft() } else { unit.sheet() };
    compose(unit, &frames_dir, review.tile, &path)?;
    summary.say(format_args!("{}", path.display()));
    summary.artifact(if draft { "draft" } else { "sheet" }, &path);
    Ok(())
}

/// A row of the job for each clip in `art.json`, with the key frames it shows.
fn job_rows<'a>(
    config: &'a UnitConfig,
    actions: &BTreeMap<String, u32>,
) -> Result<Vec<JobRow<'a>>> {
    config
        .clips
        .iter()
        .enumerate()
        .map(|(row, clip)| {
            let frames = *actions.get(clip.action()).ok_or_else(|| {
                format!(
                    "clip {}: the saved scene has no action of that name",
                    clip.name
                )
            })?;
            let frames = key_frames(frames, clip.looped, config.review.poses);
            Ok(JobRow {
                clip: &clip.name,
                action: clip.action(),
                looped: clip.looped,
                files: (0..frames.len())
                    .map(|index| pose_file(row, index))
                    .collect(),
                frames,
            })
        })
        .collect()
}

/// Frame files are named by position, never by clip name: a clip name is free text, and may
/// hold a `/` or differ from another only in case.
fn turn_file(index: usize) -> String {
    format!("turn_{index:02}.png")
}

fn pose_file(row: usize, index: usize) -> String {
    format!("pose_{row:02}_{index:02}.png")
}

/// The frames a clip row shows: evenly spread, the end left out of a loop (it repeats the
/// start) and kept in a one-shot (where the motion lands).
pub fn key_frames(frames: u32, looped: bool, poses: u32) -> Vec<u32> {
    let poses = poses.max(1);
    let span = if looped || poses == 1 {
        poses
    } else {
        poses - 1
    };
    let mut picks: Vec<u32> = (0..poses)
        .map(|index| (index * frames + span / 2) / span)
        .collect();
    picks.dedup();
    picks
}

/// Turntable views in degrees from the front, turning toward the unit's left.
pub fn azimuths(views: u32) -> Vec<u32> {
    (0..views).map(|index| index * 360 / views).collect()
}

/// Label an azimuth in degrees with a cardinal view at 0, 90, 180 or 270 and decimal degrees
/// otherwise.
pub fn view_name(azimuth: u32) -> String {
    match azimuth {
        0 => "front".into(),
        90 => "left".into(),
        180 => "back".into(),
        270 => "right".into(),
        _ => format!("{azimuth}"),
    }
}

fn compose(unit: &Unit, frames: &Path, tile: u32, path: &Path) -> Result<()> {
    let manifest: Manifest = read_json(&frames.join("manifest.json"))?;
    let load = |name: &str| Image::read_png(&frames.join(name));
    // The frames folder holds PNG copies of the references; name the file art.json lists.
    let references = manifest
        .references
        .iter()
        .zip(&unit.config.references)
        .map(|(name, original)| {
            load(name).map_err(|error| format!("references: {}: {error}", original.display()))
        })
        .collect::<Result<Vec<_>>>()?;
    let mut counts = vec![manifest.turntable.len()];
    counts.extend(manifest.rows.iter().map(|row| row.frames.len()));
    let sizes: Vec<_> = references
        .iter()
        .map(|image| [image.width, image.height])
        .collect();
    let layout = sheet::layout(tile, &counts, &sizes)?;
    let mut canvas = Image::new(layout.width, layout.height, sheet::BACKGROUND)?;
    let clips = unit.config.clips.len();
    let title = format!(
        "{}: {} views, {} clip{}{}",
        unit.name(),
        manifest.turntable.len(),
        clips,
        if clips == 1 { "" } else { "s" },
        if references.is_empty() {
            ""
        } else {
            ", references at left"
        }
    );
    canvas.label(layout.title, &title, sheet::ACCENT);
    for (index, (reference, place)) in references.iter().zip(&layout.references).enumerate() {
        canvas.label(
            place.label,
            &format!("reference {}", index + 1),
            sheet::TEXT,
        );
        canvas.draw(reference, place.image);
    }
    let pose = unit
        .config
        .clips
        .first()
        .map_or("rest pose".to_owned(), |clip| {
            format!("{} frame 0", clip.name)
        });
    let mut rows = vec![(
        format!("turntable ({pose})"),
        manifest
            .turntable
            .iter()
            .enumerate()
            .map(|(index, turn)| (turn_file(index), view_name(turn.azimuth)))
            .collect::<Vec<_>>(),
    )];
    for (row, shown) in manifest.rows.iter().enumerate() {
        rows.push((
            format!(
                "{}{}",
                shown.clip,
                if shown.looped { " (loop)" } else { "" }
            ),
            shown
                .frames
                .iter()
                .enumerate()
                .map(|(index, frame)| (pose_file(row, index), format!("f{}", frame.frame)))
                .collect(),
        ));
    }
    for ((label, tiles), place) in rows.iter().zip(&layout.rows) {
        canvas.label(place.label, label, sheet::TEXT);
        for ((file, caption), rect) in tiles.iter().zip(&place.tiles) {
            canvas.fill(*rect, sheet::TILE_BACKGROUND);
            canvas.draw(&load(file)?, *rect);
            canvas.caption(*rect, caption);
        }
    }
    canvas.write_png(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_files_are_named_by_position_not_by_clip_name() {
        let config: UnitConfig = serde_json::from_str(
            r#"{"name":"u","budgets":{"triangles":1,"bones":1,"texture_bytes":1,"packed_bytes":1},
                "clips":[{"name":"Walk","loop":true},{"name":"walk","loop":true},
                         {"name":"a/../../b","loop":false}]}"#,
        )
        .unwrap();
        let actions = config
            .clips
            .iter()
            .map(|clip| (clip.name.clone(), 8))
            .collect();
        let rows = job_rows(&config, &actions).unwrap();
        let files: Vec<_> = rows.iter().flat_map(|row| &row.files).collect();
        assert_eq!(files.len(), 5 + 5 + 5);
        assert!(
            files.iter().all(|file| file.starts_with("pose_")
                && !file.contains(['/', '\\'])
                && !file.contains("..")),
            "{files:?}"
        );
        let unique: std::collections::BTreeSet<_> =
            files.iter().map(|file| file.to_lowercase()).collect();
        assert_eq!(unique.len(), files.len(), "{files:?}");
        assert_eq!(rows[2].files[0], "pose_02_00.png");
    }

    #[test]
    fn a_loop_leaves_out_its_last_frame() {
        assert_eq!(key_frames(24, true, 4), [0, 6, 12, 18]);
        assert_eq!(key_frames(24, true, 5), [0, 5, 10, 14, 19]);
    }

    #[test]
    fn a_one_shot_shows_where_it_lands() {
        assert_eq!(key_frames(30, false, 4), [0, 10, 20, 30]);
        assert_eq!(key_frames(30, false, 1), [0]);
    }

    #[test]
    fn short_clips_do_not_repeat_frames() {
        assert_eq!(key_frames(2, false, 5), [0, 1, 2]);
        assert_eq!(key_frames(0, true, 5), [0]);
    }

    #[test]
    fn the_turntable_turns_from_the_front() {
        assert_eq!(azimuths(8), [0, 45, 90, 135, 180, 225, 270, 315]);
        assert_eq!(azimuths(3), [0, 120, 240]);
        assert_eq!(view_name(0), "front");
        assert_eq!(view_name(90), "left");
        assert_eq!(view_name(45), "45");
    }
    #[test]
    fn draft_overrides_the_review_and_keeps_the_final_path() {
        let unit = Unit::load(&super::super::sample_dir(), None).unwrap();
        let draft = draft_review();
        let r = &draft;
        assert_eq!(r.engine, super::super::config::Engine::Workbench);
        assert_eq!((r.turntable, r.poses, r.tile, r.samples), (4, 2, 192, 1));
        assert!(unit.draft().ends_with("review/draft.png"));
        assert!(unit.sheet().ends_with("review/sheet.png"));
        assert_eq!(unit.config.review.tile, 256);
    }
}
