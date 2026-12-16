//! `amper art critique`: a packet for an independent critic. It holds the review sheet, the
//! reference images and a prompt asking for a scored review against them and the style notes.
//! It never holds the build code or the export: the critic judges what the unit looks like,
//! not how it was made. The tool only writes the packet; it calls no model.

use std::{fmt::Write as _, fs, path::Path};

use serde::Serialize;

use super::{Result, Unit, blender::write_json, review};

/// Markdown filename for the packet's review instructions.
pub const PROMPT: &str = "prompt.md";
/// PNG filename of the final review sheet inside the packet.
pub const SHEET: &str = "sheet.png";

/// The scored criteria, in the order the critic answers them.
pub const CRITERIA: [(&str, &str); 6] = [
    (
        "likeness",
        "Shape, proportions and silhouette against the reference images.",
    ),
    ("style", "How well it follows the style notes."),
    (
        "colour",
        "Colours, materials and value contrast: do the parts read apart?",
    ),
    (
        "readability",
        "Does it read from every turntable angle and at small size?",
    ),
    (
        "motion",
        "The key poses: clear, weighted, and each looping clip starting and ending alike.",
    ),
    (
        "defects",
        "No holes, floating or buried parts, intersections or stretched skin (10 = none seen).",
    ),
];

#[derive(Serialize)]
struct Packet<'a> {
    unit: &'a str,
    files: Vec<String>,
    criteria: Vec<&'static str>,
}

pub(super) fn require_sheet(unit: &Unit) -> Result<()> {
    if !unit.sheet().is_file() && unit.draft().is_file() {
        return Err(format!(
            "only draft.png exists. Critique needs the final sheet.png. Run `amper art review {}` without --draft",
            unit.dir.display()
        ));
    }
    unit.require(&unit.sheet(), "review")
}

/// Assemble the final sheet, references and prompt for independent review without contacting a
/// model.
///
/// # Errors
///
/// Reports missing inputs and packet creation failures.
pub fn run(unit: &Unit, summary: &mut super::Summary) -> Result<()> {
    require_sheet(unit)?;
    let folder = unit.critique_dir();
    write_packet(unit, &folder)?;
    summary.say(format_args!("{}", folder.join(PROMPT).display()));
    summary.artifact("critique", &folder);
    Ok(())
}

/// Writes the packet into `folder`, emptying it first so nothing else rides along.
pub fn write_packet(unit: &Unit, folder: &Path) -> Result<()> {
    let fail = |path: &Path, error: std::io::Error| format!("{}: {error}", path.display());
    if folder.exists() {
        fs::remove_dir_all(folder).map_err(|error| fail(folder, error))?;
    }
    fs::create_dir_all(folder).map_err(|error| fail(folder, error))?;
    let mut files = vec![SHEET.to_owned()];
    fs::copy(unit.sheet(), folder.join(SHEET)).map_err(|error| fail(&unit.sheet(), error))?;
    for (index, reference) in unit.references().iter().enumerate() {
        let extension = reference.extension().map_or(String::new(), |ext| {
            format!(".{}", ext.to_string_lossy().to_lowercase())
        });
        let name = format!("reference-{}{extension}", index + 1);
        fs::copy(reference, folder.join(&name)).map_err(|error| fail(reference, error))?;
        files.push(name);
    }
    let prompt = prompt(unit, &files[1..]);
    fs::write(folder.join(PROMPT), prompt).map_err(|error| fail(&folder.join(PROMPT), error))?;
    files.push(PROMPT.into());
    write_json(
        &folder.join("packet.json"),
        &Packet {
            unit: unit.name(),
            files,
            criteria: CRITERIA.iter().map(|(name, _)| *name).collect(),
        },
    )
}

fn prompt(unit: &Unit, references: &[String]) -> String {
    let config = &unit.config;
    let mut text = String::new();
    let mut line = |line: &str| {
        text.push_str(line);
        text.push('\n');
    };
    line(&format!("# Art review: {}", unit.name()));
    line("");
    line(
        "You are an independent art critic for a game's 3D models. Judge only what you can see in the",
    );
    line(
        "images named below. You have not seen how the model was made, and you should not guess at it.",
    );
    line("");
    line("## What you are given");
    line("");
    line(&format!(
        "- `{SHEET}`: the contact sheet. Its first row is a turntable of {} views at a slight elevation, \
         starting at the front and turning toward the model's left ({}). Each following row is one \
         clip, shown at the frames printed under each tile, from one three-quarter camera.",
        config.review.turntable,
        review::azimuths(config.review.turntable)
            .into_iter()
            .map(review::view_name)
            .collect::<Vec<_>>()
            .join(", ")
    ));
    if references.is_empty() {
        line("- No reference image: judge likeness by the style notes alone.");
    } else {
        line(&format!(
            "- {}: the reference image{} the model should match. {} also shown at the left of the sheet.",
            references
                .iter()
                .map(|name| format!("`{name}`"))
                .collect::<Vec<_>>()
                .join(", "),
            if references.len() == 1 { "" } else { "s" },
            if references.len() == 1 {
                "It is"
            } else {
                "They are"
            },
        ));
    }
    line("");
    line("## The model");
    line("");
    line(&format!("Name: {}", unit.name()));
    if config.clips.is_empty() {
        line("Clips: none (a static model).");
    } else {
        let clips: Vec<_> = config
            .clips
            .iter()
            .map(|clip| {
                format!(
                    "{} ({})",
                    clip.name,
                    if clip.looped { "loops" } else { "plays once" }
                )
            })
            .collect();
        line(&format!("Clips: {}.", clips.join(", ")));
    }
    line("");
    line("Style notes:");
    line("");
    if config.style.trim().is_empty() {
        line("(none given)");
    } else {
        for style in config.style.lines() {
            line(&format!("> {style}"));
        }
    }
    line("");
    line("## What to return");
    line("");
    line(
        "Score each criterion from 1 (fails) to 10 (could ship), with one sentence of evidence that",
    );
    line("names where on the sheet you saw it (row and tile):");
    line("");
    for (name, description) in CRITERIA {
        line(&format!("- `{name}`: {description}"));
    }
    line("");
    line(
        "Then list at most five fixes, most important first. Each fix names the part, what is wrong",
    );
    line(
        "and what it should look like instead, in words a modeller can act on. Do not suggest code.",
    );
    line("");
    line("Answer with this JSON and nothing else:");
    line("");
    line("```json");
    let mut scores = String::new();
    for (index, (name, _)) in CRITERIA.iter().enumerate() {
        let _ = write!(
            scores,
            "{}\"{name}\": {{\"score\": 0, \"evidence\": \"\"}}",
            if index == 0 { "" } else { ", " }
        );
    }
    line(&format!("{{\"scores\": {{{scores}}},"));
    line(" \"overall\": 0, \"verdict\": \"pass or revise\", \"fixes\": [\"...\"]}");
    line("```");
    line("");
    line(
        "`overall` is your own judgement, not an average. Say `pass` only when every score is 7 or",
    );
    line("more; otherwise `revise`.");
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::art::sample_dir;

    fn packet(test: &str) -> (Unit, std::path::PathBuf) {
        let out = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/amper-art-test")
            .join(format!("{test}-{}", std::process::id()));
        let unit = Unit::load(&sample_dir(), Some(&out)).unwrap();
        // The checked-in reference stands in for a rendered sheet.
        fs::create_dir_all(unit.review_dir()).unwrap();
        fs::copy(unit.dir.join("reference.png"), unit.sheet()).unwrap();
        let folder = unit.critique_dir();
        write_packet(&unit, &folder).unwrap();
        (unit, folder)
    }

    #[test]
    fn the_packet_holds_the_sheet_references_and_prompt_and_no_code() {
        let (unit, folder) = packet("contents");
        let mut names: Vec<_> = fs::read_dir(&folder)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        assert_eq!(
            names,
            ["packet.json", "prompt.md", "reference-1.png", "sheet.png"]
        );
        let build = fs::read_to_string(unit.dir.join("build.py")).unwrap();
        for name in &names {
            let bytes = fs::read(folder.join(name)).unwrap();
            let text = String::from_utf8_lossy(&bytes);
            // No line of the build script appears anywhere in the packet.
            for code in build.lines().filter(|line| line.trim().len() > 24) {
                assert!(
                    !text.contains(code.trim()),
                    "{name} contains build code: {code}"
                );
            }
            assert!(
                !text.contains("build.py") && !text.contains("import bpy"),
                "{name} mentions the build"
            );
        }
        assert_eq!(
            fs::read(folder.join("reference-1.png")).unwrap(),
            fs::read(unit.dir.join("reference.png")).unwrap()
        );
        fs::remove_dir_all(&unit.out).unwrap();
    }

    #[test]
    fn the_prompt_asks_for_scores_against_the_reference_and_style() {
        let (unit, folder) = packet("prompt");
        let prompt = fs::read_to_string(folder.join(PROMPT)).unwrap();
        assert!(prompt.contains("`reference-1.png`: the reference image the model should match"));
        assert!(prompt.contains("Clips: idle (loops)."));
        for style in unit.config.style.lines() {
            assert!(
                prompt.contains(&format!("> {style}")),
                "style line {style:?}"
            );
        }
        for (name, _) in CRITERIA {
            assert!(
                prompt.contains(&format!("\"{name}\": {{\"score\": 0")),
                "criterion {name}"
            );
        }
        assert!(prompt.contains("front, 45, left, 135, back, 225, right, 315"));
        fs::remove_dir_all(&unit.out).unwrap();
    }

    #[test]
    fn a_stale_file_in_the_packet_folder_is_removed() {
        let (unit, folder) = packet("stale");
        fs::write(folder.join("build.py"), "import bpy").unwrap();
        write_packet(&unit, &folder).unwrap();
        assert!(!folder.join("build.py").exists());
        fs::remove_dir_all(&unit.out).unwrap();
    }
}
