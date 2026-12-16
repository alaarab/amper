//! Cache small, explicitly supplied project previews. Fall back to a starter illustration.
use super::*;
use eframe::egui::{self, Color32, ColorImage, TextureHandle, TextureOptions};
use std::collections::BTreeMap;

#[derive(Default)]
pub(super) struct Thumbnails(BTreeMap<PathBuf, TextureHandle>);

impl Thumbnails {
    pub fn draw(&mut self, painter: &egui::Painter, rect: egui::Rect, p: &Project) {
        let image = self.0.entry(p.root.clone()).or_insert_with(|| {
            let data = load(&p.root).unwrap_or_else(|| illustration(&p.template));
            painter
                .ctx()
                .load_texture(p.root.display().to_string(), data, TextureOptions::LINEAR)
        });
        painter.image(
            image.id(),
            rect,
            egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1., 1.)),
            Color32::WHITE,
        );
    }
}
fn load(root: &Path) -> Option<ColorImage> {
    let file = fs::File::open(root.join("thumbnail.png")).ok()?;
    if file.metadata().ok()?.len() > 1024 * 1024 {
        return None;
    }
    let mut decoder = png::Decoder::new(io::BufReader::new(file));
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = decoder.read_info().ok()?;
    if reader.info().width > 512 || reader.info().height > 512 {
        return None;
    }
    let mut bytes = vec![0; reader.output_buffer_size()?];
    let info = reader.next_frame(&mut bytes).ok()?;
    let size = [info.width as usize, info.height as usize];
    let pixels = &bytes[..info.buffer_size()];
    match info.color_type {
        png::ColorType::Rgb => Some(ColorImage::from_rgb(size, pixels)),
        png::ColorType::Rgba => Some(ColorImage::from_rgba_unmultiplied(size, pixels)),
        _ => None,
    }
}
fn illustration(kind: &str) -> ColorImage {
    let mut image = ColorImage::filled([64, 64], Color32::from_rgb(27, 44, 69));
    let cyan = Color32::from_rgb(78, 215, 238);
    let gold = Color32::from_rgb(255, 184, 78);
    let blue = Color32::from_rgb(54, 99, 151);
    for y in 0_i32..64 {
        for x in 0_i32..64 {
            let dx = (x - 32).abs();
            let dy = (y - 32).abs();
            let pixel = match kind {
                "platformer" if (15..24).contains(&x) && (26..38).contains(&y) => cyan,
                "platformer" if y > 48 - x / 16 * 7 => blue,
                "vr" if ((dx - 13).pow(2) + dy.pow(2)) < 48 => cyan,
                "vr" if dx < 25 && dy < 13 => blue,
                "multiplayer"
                    if (dx - 14).pow(2) + (y - 24).pow(2) < 35
                        || (dx - 14).abs() < 9 && (33..48).contains(&y) =>
                {
                    if x < 32 {
                        cyan
                    } else {
                        gold
                    }
                }
                "third-person" if dx < 6 && (28..48).contains(&y) => cyan,
                "third-person" if y > 23 && dx < y - 13 => blue,
                "top-down" if (x - 43).pow(2) + (y - 18).pow(2) < 28 => gold,
                "top-down" if (12..23).contains(&x) && (37..48).contains(&y) => cyan,
                "top-down" if x % 12 == 0 || y % 12 == 0 => blue,
                "blank" | "project" if dx < 21 && dy < 21 - dx / 2 => {
                    if y < 32 - dx / 2 {
                        cyan
                    } else if x < 32 {
                        blue
                    } else {
                        Color32::from_rgb(46, 143, 193)
                    }
                }
                _ => continue,
            };
            image[(x as usize, y as usize)] = pixel;
        }
    }
    image
}
