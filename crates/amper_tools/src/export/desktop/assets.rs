use super::textures::{encode, glb};
use amper_assets::TextureUsage as Usage;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{self, Error},
    num::NonZeroU32,
    path::{Path, PathBuf},
};
#[derive(Default)]
pub(super) struct Options {
    pub(super) audio: Option<NonZeroU32>,
    pub(super) music: BTreeSet<PathBuf>,
    pub(super) dense: bool,
    pub(super) recompress: bool,
    pub(super) optimize_png: bool,
    pub(super) strip: bool,
    pub(super) embedded: bool,
    loose: BTreeMap<PathBuf, Usage>,
}

impl Options {
    pub(super) fn add(&mut self, value: &str) -> io::Result<()> {
        let Some((kind, path)) = value.split_once(':') else {
            return Err(Error::other("expected --texture color|normal|data:PATH"));
        };
        let usage = match kind {
            "color" => Usage::Color,
            "normal" => Usage::Normal,
            "data" => Usage::Data,
            _ => return Err(Error::other("unknown texture usage")),
        };
        if self.loose.insert(path.into(), usage).is_some() {
            return Err(Error::other("duplicate texture"));
        }
        Ok(())
    }
    pub(super) fn has_textures(&self) -> bool {
        self.embedded || !self.loose.is_empty()
    }
    pub(super) fn enabled(&self) -> bool {
        self.optimize_png
            || self.recompress
            || self.audio.is_some()
            || self.strip
            || self.has_textures()
    }
    pub(super) fn process(mut self, root: &Path) -> io::Result<()> {
        let mut report = super::report::Report::default();
        let mut paths = Vec::new();
        self.visit(root, root, &mut paths)?;
        if let Some(path) = self.music.first() {
            return Err(Error::other(format!("unmatched music {}", path.display())));
        }
        if let Some(path) = self.loose.keys().next() {
            return Err(Error::other(format!(
                "unmatched texture {}",
                path.display()
            )));
        }
        if self.optimize_png {
            report.png_saved = Some(super::png_opt::process(&paths)?);
        }
        for path in paths {
            report.record(root, &path)?;
        }
        report.print();
        Ok(())
    }
    fn visit(&mut self, root: &Path, dir: &Path, paths: &mut Vec<PathBuf>) -> io::Result<()> {
        for entry in fs::read_dir(dir)? {
            let path = entry?.path();
            if path.is_dir() {
                self.visit(root, &path, paths)?;
                continue;
            }
            self.convert(root, &path)?;
            paths.push(path);
        }
        Ok(())
    }
    fn convert(&mut self, root: &Path, path: &Path) -> io::Result<()> {
        let relative = path.strip_prefix(root).unwrap();
        let usage = self.loose.remove(relative);
        let music = self.music.remove(relative);
        if music
            && (!path
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("ogg"))
                || usage.is_some())
        {
            return Err(Error::other("--music expects a separate Ogg Vorbis path"));
        }
        let bytes = if let Some(usage) = usage {
            encode(&fs::read(path)?, usage, self.dense)
        } else if let Some(target) = self.audio
            && (music
                || path
                    .extension()
                    .is_some_and(|e| e.eq_ignore_ascii_case("wav")))
        {
            super::audio::compress(fs::read(path)?, target, music)
        } else if self.recompress
            && path
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("zpak") || e.eq_ignore_ascii_case("apak"))
        {
            let input = fs::read(path)?;
            match super::packs::smaller(&input) {
                Ok(out) if out.len() < input.len() => Ok(out),
                Ok(_) => return Ok(()),
                Err(e) => {
                    eprintln!("Keeping {} unchanged ({e})", path.display());
                    return Ok(());
                }
            }
        } else if (self.embedded || self.strip)
            && path
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("glb"))
        {
            glb(&fs::read(path)?, self.embedded, self.strip, self.dense)
        } else {
            return Ok(());
        };
        fs::write(
            path,
            bytes.map_err(|e| Error::other(format!("{}: {e}", path.display())))?,
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_recompress_when_requested() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("asset.apak");
        let source = include_bytes!("../../../../amper_assets/tests/fixtures/v3.zpak");
        fs::write(&path, source).unwrap();
        Options::default().process(dir.path()).unwrap();
        assert_eq!(fs::read(&path).unwrap(), source);
        Options {
            recompress: true,
            ..Options::default()
        }
        .process(dir.path())
        .unwrap();
        let out = fs::read(&path).unwrap();
        assert!(out.len() < source.len());
        amper_assets::read_zpak(&out).unwrap();
    }
}
