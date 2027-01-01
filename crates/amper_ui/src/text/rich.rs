use super::*;
use crate::draw::Images;
use std::sync::Arc;

#[derive(Clone, Default)]
struct Ink {
    bold: bool,
    italic: bool,
    size: Option<u16>,
    colour: Option<Rgba>,
    url: Option<Arc<str>>,
    image: Option<Arc<str>>,
    wave: bool,
    shake: bool,
}
#[derive(Default)]
struct Layout {
    inks: Vec<Ink>,
    glyphs: Vec<Item>,
    size: Vec2,
}
struct Item {
    key: CacheKey,
    at: Vec2,
    bounds: Rect,
    phase: usize,
    span: usize,
}
impl Layout {
    fn offset(&self, index: usize, time: f32) -> Vec2 {
        let ink = &self.inks[self.glyphs[index].span];
        let index = self.glyphs[index].phase;
        let mut v = Vec2::ZERO;
        if ink.wave {
            v.y = 3. * (time * 5. + index as f32 * 0.55).sin();
        }
        if ink.shake {
            let phase = index as f32 * 73. + (time * 24.).floor() * 37.;
            v += Vec2::new(phase.sin(), (phase * 1.7).cos()) * 1.5;
        }
        v
    }
}

/// Where the lines of a paragraph sit in its rectangle. Start is the left edge for text that reads left to
/// right and the right edge for Arabic or Hebrew.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TextAlign {
    /// At the edge where reading starts.
    #[default]
    Start,
    /// In the middle.
    Center,
    /// At the edge where reading ends.
    End,
}

/// A reusable paragraph. Keep it across frames, including while its effects animate.
#[derive(Default)]
pub struct RichText {
    pub(crate) reduced: bool,
    source: String,
    font: String,
    fallbacks: Vec<String>,
    features: cosmic_text::FontFeatures,
    pixels: u16,
    width: f32,
    /// Where the rectangle of the last frame starts.
    min: Vec2,
    owner: std::sync::Weak<()>,
    scroll: f32,
    height: f32,
    revision: u64,
    layout: Arc<Layout>,
    align: TextAlign,
    /// Added to the normal line height, as a fraction of it.
    leading: f32,
}
impl RichText {
    pub fn new(markup: impl Into<String>, font: impl Into<String>, pixels: u16) -> Self {
        Self {
            source: markup.into(),
            font: font.into(),
            pixels: pixels.clamp(1, 512),
            ..Default::default()
        }
    }
    /// Resolve complete grapheme clusters in this alias order before automatic fallback.
    pub fn set_fallbacks(&mut self, aliases: Vec<String>) {
        self.fallbacks = aliases;
        self.revision = 0;
    }
    /// Use the same OpenType tag map as a screen style.
    pub fn set_features(&mut self, map: &serde_json::Value) -> Result<(), String> {
        self.features = crate::data::font_features(Some(map))?;
        self.revision = 0;
        Ok(())
    }
    /// Align every line inside the width of the rectangle.
    pub fn set_align(&mut self, align: TextAlign) {
        if self.align != align {
            self.align = align;
            self.revision = 0;
        }
    }
    /// Multiply the distance between lines. The normal spacing is 1 and the range is 0.8 to 3.
    pub fn set_line_spacing(&mut self, factor: f32) {
        let leading = if factor.is_finite() {
            factor.clamp(0.8, 3.) - 1.
        } else {
            0.
        };
        if self.leading != leading {
            self.leading = leading;
            self.revision = 0;
        }
    }
    pub fn set_markup(&mut self, text: &str) {
        if self.source != text {
            self.source.clear();
            self.source.push_str(text);
            self.revision = 0;
        }
    }
    /// Vertical offset in pixels. Positive infinity follows the last line.
    pub fn set_scroll(&mut self, pixels: f32) {
        self.scroll = pixels.max(0.);
    }
    fn top(&self) -> f32 {
        self.scroll.min((self.layout.size.y - self.height).max(0.))
    }
    /// Look up metadata in paragraph-local pixels using the same clock as draw.
    pub fn link_at(&self, point: Vec2, time: f32) -> Option<&str> {
        if !Rect::new(Vec2::ZERO, Vec2::new(self.width, self.height)).contains(point) {
            return None;
        }
        let point = point + self.min - origin(self.min, self.top());
        let glyphs = &self.layout.glyphs;
        let start = glyphs.partition_point(|g| g.bounds.max().y + 5. < point.y);
        let end = glyphs.partition_point(|g| g.bounds.min.y - 5. <= point.y);
        glyphs[..end]
            .iter()
            .enumerate()
            .skip(start)
            .rev()
            .find_map(|(i, g)| {
                if g.bounds.contains(
                    point
                        - if self.reduced {
                            Vec2::ZERO
                        } else {
                            self.layout.offset(i, time)
                        },
                ) {
                    self.layout.inks[g.span].url.as_deref()
                } else {
                    None
                }
            })
    }
}
/// The top left of a paragraph scrolled by `top`. The glyphs are pictures for whole pixels.
fn origin(min: Vec2, top: f32) -> Vec2 {
    (min - Vec2::Y * top).round()
}

fn parse(source: &str) -> Vec<(&str, Ink)> {
    let mut spans = Vec::new();
    let mut stack = vec![("", Ink::default())];
    let mut rest = source;
    while !rest.is_empty() {
        let ink = &stack.last().unwrap().1;
        if !rest.starts_with('[') {
            let end = rest.find('[').unwrap_or(rest.len());
            spans.push((&rest[..end], ink.clone()));
            rest = &rest[end..];
            continue;
        }
        if rest.starts_with("[[") {
            spans.push(("[", ink.clone()));
            rest = &rest[2..];
            continue;
        }
        let Some(end) = rest.find(']') else {
            spans.push((rest, ink.clone()));
            break;
        };
        let tag = &rest[1..end];
        let literal = &rest[..=end];
        rest = &rest[end + 1..];
        if let Some(close) = tag.strip_prefix('/')
            && stack.len() > 1
            && close == stack.last().unwrap().0
        {
            stack.pop();
            continue;
        }
        let mut next = ink.clone();
        let (name, value) = tag.split_once('=').unwrap_or((tag, ""));
        match name {
            "b" if value.is_empty() => next.bold = true,
            "i" if value.is_empty() => next.italic = true,
            "wave" if value.is_empty() => next.wave = true,
            "shake" if value.is_empty() => next.shake = true,
            "url" if !value.is_empty() => next.url = Some(value.into()),
            "img" if !value.is_empty() => {
                next.image = Some(value.into());
                spans.push(("\u{2003}", next));
                continue;
            }
            "size" if matches!(value.parse::<u16>(), Ok(1..=512)) => next.size = value.parse().ok(),
            "color"
                if value.starts_with('#')
                    && value.len() == 7
                    && value[1..].bytes().all(|b| b.is_ascii_hexdigit()) =>
            {
                let [_, r, g, b] = u32::from_str_radix(&value[1..], 16).unwrap().to_be_bytes();
                next.colour = Some([r as f32 / 255., g as f32 / 255., b as f32 / 255., 1.]);
            }
            _ => {
                spans.push((literal, ink.clone()));
                continue;
            }
        }
        stack.push((name, next));
    }
    spans
}

pub(crate) struct Command {
    reduced: bool,
    layout: Arc<Layout>,
    rect: Rect,
    top: f32,
    time: f32,
}
impl Text {
    pub(crate) fn queue_rich(&mut self, paragraph: &mut RichText, rect: Rect, time: f32) -> Vec2 {
        if self.revision == 0 {
            return Vec2::ZERO;
        }
        let width = rect.size.x.max(1.);
        if paragraph.width != width
            || paragraph.revision != self.revision
            || !paragraph.owner.ptr_eq(&Arc::downgrade(&self.owner))
        {
            paragraph.owner = Arc::downgrade(&self.owner);
            let mut layout = Layout::default();
            let primary = attributes(self.fonts.db(), &self.aliases, &paragraph.font, None, None);
            let size = paragraph.pixels.max(1) as f32;
            let metrics = |px: f32| Metrics::new(px, px * 1.25 * (1. + paragraph.leading));
            self.shaping.set_metrics(metrics(size));
            self.shaping.set_size(Some(width), None);
            self.shaping.set_wrap(Wrap::WordOrGlyph);
            let mut spans = Vec::new();
            for (i, (s, ink)) in parse(&paragraph.source).into_iter().enumerate() {
                fallback_spans(
                    &mut self.fonts,
                    &self.aliases,
                    s,
                    &paragraph.font,
                    &paragraph.fallbacks,
                    |db, name| {
                        let mut attrs = attributes(
                            db,
                            &self.aliases,
                            name,
                            ink.bold.then_some(fontdb::Weight::BOLD),
                            ink.italic.then_some(fontdb::Style::Italic),
                        )
                        .metadata(i)
                        .font_features(paragraph.features.clone());
                        if let Some(px) = ink.size {
                            attrs = attrs.metrics(metrics(px as f32))
                        }
                        attrs
                    },
                    &mut spans,
                );
                layout.inks.push(ink);
            }
            let align = match paragraph.align {
                TextAlign::Start => None,
                TextAlign::Center => Some(cosmic_text::Align::Center),
                TextAlign::End => Some(cosmic_text::Align::End),
            };
            self.shaping
                .set_rich_text(spans, &primary, Shaping::Advanced, align);
            self.shaping.shape_until_scroll(&mut self.fonts, false);
            for line in self.shaping.layout_runs() {
                layout.size.x = layout.size.x.max(line.line_w);
                layout.size.y = line.line_top + line.line_height;
                let mut last = None;
                let mut phase = layout.glyphs.len();
                for g in line.glyphs {
                    if last != Some(g.start) {
                        phase = layout.glyphs.len();
                        last = Some(g.start);
                    }
                    let p = g.physical((0., line.line_y), 1.);
                    layout.glyphs.push(Item {
                        phase,
                        key: p.cache_key,
                        at: Vec2::new(p.x as f32, p.y as f32),
                        span: g.metadata,
                        bounds: Rect::new(
                            Vec2::new(g.x, line.line_top),
                            Vec2::new(g.w, line.line_height),
                        ),
                    });
                }
            }
            paragraph.layout = Arc::new(layout);
            paragraph.width = width;
            paragraph.revision = self.revision;
        }
        paragraph.height = rect.size.y;
        paragraph.min = rect.min;
        self.rich.push(Command {
            reduced: paragraph.reduced,
            layout: paragraph.layout.clone(),
            top: paragraph.top(),
            rect,
            time,
        });
        paragraph.layout.size
    }
    pub(crate) fn discard_rich(&mut self) {
        self.rich.clear();
    }

    pub(crate) fn flush_rich(&mut self, images: &Images, paint: &mut Paint) {
        let mut commands = std::mem::take(&mut self.rich);
        for Command {
            reduced,
            layout,
            rect,
            top,
            time,
        } in commands.drain(..)
        {
            let original = paint.clip;
            paint.clip = original.intersect(rect);
            let origin = origin(rect.min, top);
            // Layout lines are in vertical order even in RTL paragraphs.
            let start = layout
                .glyphs
                .partition_point(|g| origin.y + g.bounds.max().y + 5. < paint.clip.min.y);
            for (i, g) in layout.glyphs.iter().enumerate().skip(start) {
                if origin.y + g.bounds.min.y - 5. > paint.clip.max().y {
                    break;
                }
                let ink = &layout.inks[g.span];
                let shift = if reduced {
                    origin
                } else {
                    origin + layout.offset(i, time)
                };
                if let Some(image) = &ink.image {
                    let side = g.bounds.size.x;
                    images.draw(
                        image,
                        Rect::new(
                            shift + g.bounds.min + Vec2::Y * (g.bounds.size.y - side) * 0.5,
                            Vec2::splat(side),
                        ),
                        Default::default(),
                        [1.; 4],
                        paint,
                    );
                } else {
                    let tile = self.tile(g.key);
                    let colour = ink.colour.unwrap_or(if ink.url.is_some() {
                        [0.4, 0.8, 1., 1.]
                    } else {
                        [1.; 4]
                    });
                    self.draw_face(paint, g.key, tile, shift + g.at, 1., colour);
                }
            }
            paint.clip = original;
        }
        self.rich = commands;
    }
}

#[cfg(test)]
mod tests {
    #[test]
    #[ignore = "real time: run on an idle host"]
    fn chat_frame_budget() {
        let mut text = super::super::tests::inter();
        let mut p = RichText::new("[b]Ann[/b] Hello again!\n".repeat(2000), "display", 18);
        let rect = Rect::new(Vec2::ZERO, Vec2::splat(500.));
        let mut paint = Paint {
            clip: rect,
            ..Default::default()
        };
        let images = Images::default();
        // wall-clock: real time, measure initial shaping separately from scroll frames.
        let start = std::time::Instant::now();
        text.queue_rich(&mut p, rect, 0.);
        text.flush_rich(&images, &mut paint);
        let cold = start.elapsed();
        let bytes = text.cpu_atlas_bytes();
        for i in 0..120 {
            paint.instances.clear();
            p.set_scroll(i as f32 * 250.);
            text.queue_rich(&mut p, rect, i as f32 / 60.);
            text.flush_rich(&images, &mut paint);
            std::hint::black_box(p.link_at(Vec2::splat(100.), 0.));
        }
        let average = (start.elapsed() - cold) / 120;
        eprintln!("2000 lines: cold {cold:?}, scroll {average:?}/frame, {bytes} atlas bytes");
        assert_eq!(text.cpu_atlas_bytes(), bytes);
        assert!(average < std::time::Duration::from_millis(16));
    }
    #[test]
    fn rich_font_features_and_ordered_fallback() {
        let mut text = super::super::tests::inter();
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/text/fixtures");
        for (alias, file) in [("latin", "lato.ttf"), ("he", "notosanshebrew.ttf")] {
            text.load_font_as(alias, &DataPath::new(dir.join(file)))
                .unwrap();
        }
        let mut p = RichText::new("office [url=help]אבג[/url]", "latin", 22);
        p.set_fallbacks(vec!["he".into()]);
        let rect = Rect::new(Vec2::ZERO, Vec2::splat(400.));
        text.queue_rich(&mut p, rect, 0.);
        let count = p.layout.glyphs.len();
        assert_eq!(
            p.layout.glyphs.last().unwrap().key.font_id,
            text.aliases["he"].id
        );
        p.set_features(&serde_json::json!({"liga":0})).unwrap();
        text.queue_rich(&mut p, rect, 0.);
        assert!(p.layout.glyphs.len() > count);
    }
    use super::*;
    #[test]
    fn a_family_name_comes_before_its_fallbacks() {
        let mut text = super::super::tests::inter();
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/text/fixtures");
        text.load_font_as("latin", &DataPath::new(dir.join("lato.ttf")))
            .unwrap();
        // Both files have all of these letters. The default face is the one loaded first.
        for (font, fallback, expected) in [
            ("TestLigature", "display", "latin"),
            ("", "latin", "display"),
        ] {
            let mut p = RichText::new("office", font, 22);
            p.set_fallbacks(vec![fallback.into()]);
            text.queue_rich(&mut p, Rect::new(Vec2::ZERO, Vec2::splat(400.)), 0.);
            let id = text.aliases[expected].id;
            assert!(!p.layout.glyphs.is_empty());
            assert!(p.layout.glyphs.iter().all(|g| g.key.font_id == id));
        }
    }
    #[test]
    fn mixed_layout() {
        let mut text = super::super::tests::inter();
        let mut p = RichText::new(
            "[url=help][wave][b][i][color=#ff0000][size=36]Hi[/size][/color][/i][/b][/wave][/url] [img=a] [shake]more words[/shake]",
            "display",
            20,
        );
        let rect = Rect::new(Vec2::ZERO, Vec2::new(95., 500.));
        let size = text.queue_rich(&mut p, rect, 0.);
        assert!(size.y > 50.);
        let g = &p.layout.glyphs[0];
        assert_eq!(p.link_at(g.bounds.center(), 0.), Some("help"));
        assert_eq!(p.layout.inks[g.span].colour, Some([1., 0., 0., 1.]));
        assert_eq!(f32::from_bits(g.key.font_size_bits), 36.);
        assert!(
            p.layout
                .glyphs
                .iter()
                .any(|g| p.layout.inks[g.span].image.is_some() && g.bounds.size.x > 0.)
        );
        assert_ne!(p.layout.offset(0, 0.), p.layout.offset(0, 0.2));
        let near_top = Vec2::new(g.bounds.center().x, g.bounds.min.y + 0.5);
        assert_eq!(p.link_at(near_top, 0.2), None);
        p.reduced = true;
        text.queue_rich(&mut p, rect, 0.2);
        assert!(text.rich.last().unwrap().reduced);
        assert_eq!(p.link_at(near_top, 0.2), Some("help"));
        let mut paint = Paint {
            clip: rect,
            ..Default::default()
        };
        let mut images = Images::default();
        images.register("a", [2, 2], &[255; 16]).unwrap();
        text.flush_rich(&images, &mut paint);
        assert!(paint.instances.iter().any(|q| q.is_image()));
    }
    #[test]
    fn alignment_and_line_spacing() {
        let mut text = super::super::tests::inter();
        let mut p = RichText::new("[url=a]Hi[/url]\nlonger line", "display", 20);
        let rect = Rect::new(Vec2::ZERO, Vec2::new(300., 200.));
        let size = text.queue_rich(&mut p, rect, 0.);
        let edges = |p: &RichText| {
            let first = &p.layout.glyphs[0].bounds;
            let last = &p.layout.glyphs[1].bounds;
            (first.min.x, last.max().x)
        };
        assert_eq!(edges(&p).0, 0.);
        p.set_align(TextAlign::Center);
        assert_eq!(text.queue_rich(&mut p, rect, 0.), size);
        let (left, right) = edges(&p);
        assert!((left - (300. - right)).abs() < 0.1, "{left} {right}");
        assert_eq!(p.link_at(p.layout.glyphs[0].bounds.center(), 0.), Some("a"));
        p.set_align(TextAlign::End);
        text.queue_rich(&mut p, rect, 0.);
        assert!((edges(&p).1 - 300.).abs() < 0.1);
        p.set_line_spacing(2.);
        assert_eq!(text.queue_rich(&mut p, rect, 0.).y, size.y * 2.);
        // Hebrew starts at the right, so its end is the left edge.
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/text/fixtures");
        text.load_font_as("he", &DataPath::new(dir.join("notosanshebrew.ttf")))
            .unwrap();
        let mut p = RichText::new("אבג", "he", 20);
        p.set_align(TextAlign::End);
        text.queue_rich(&mut p, rect, 0.);
        let left = p.layout.glyphs.iter().map(|g| g.bounds.min.x);
        assert!(left.fold(f32::INFINITY, f32::min).abs() < 0.1);
    }
    #[test]
    fn letters_and_links_stay_on_whole_pixels() {
        let mut text = super::super::tests::inter();
        let mut p = RichText::new("[url=a]Hi[/url]\none\ntwo\nthree", "display", 20);
        let rect = Rect::new(Vec2::new(10.4, 20.5), Vec2::new(300., 60.7));
        for scroll in [3.3, f32::INFINITY] {
            p.set_scroll(scroll);
            text.queue_rich(&mut p, rect, 0.);
            let mut paint = Paint {
                clip: Rect::new(Vec2::ZERO, Vec2::splat(400.)),
                ..Default::default()
            };
            text.flush_rich(&Images::default(), &mut paint);
            assert!(!paint.instances.is_empty());
            for quad in &paint.instances {
                let [x, y, ..] = quad.bounds();
                assert_eq!([x, y], [x.round(), y.round()], "scroll {scroll}");
            }
        }
        p.set_scroll(3.3);
        text.queue_rich(&mut p, rect, 0.);
        // The paragraph is drawn from (10, 17), and its first line begins there.
        let line = p.layout.glyphs[0].bounds;
        let drawn = Vec2::new(10., 17.) + line.min;
        let inside = drawn + Vec2::new(1., line.size.y - 0.1) - rect.min;
        assert_eq!(p.link_at(inside, 0.), Some("a"));
        assert_eq!(p.link_at(inside + Vec2::Y * 0.2, 0.), None);
    }

    #[test]
    fn cached_chat() {
        let mut text = super::super::tests::inter();
        let mut p = RichText::new("[b]Ann[/b] Hello again!\n".repeat(2000), "display", 18);
        let rect = Rect::new(Vec2::ZERO, Vec2::splat(500.));
        text.queue_rich(&mut p, rect, 0.);
        let mut paint = Paint {
            clip: rect,
            ..Default::default()
        };
        let images = Images::default();
        text.flush_rich(&images, &mut paint);
        let cached = text.cpu_atlas_bytes();

        for i in 1..120 {
            p.set_scroll(i as f32 * 230.);
            text.queue_rich(&mut p, rect, i as f32);
            assert!(Arc::ptr_eq(&p.layout, &text.rich[0].layout));
            paint.instances.clear();
            text.flush_rich(&images, &mut paint);
            assert!((1..500).contains(&paint.instances.len()));
        }
        assert_eq!(cached, text.cpu_atlas_bytes());
    }
}
