//! The material picker uses the same cached bitmap and conversions as Tint.
use super::*;
pub(in crate::editor::browser::preview) struct Picker {
    color: [f32; 4],
    hsv: [f32; 3],
    emission: bool,
    original: Vec<u8>,
    edit: Option<(usize, String)>,
    channel: Option<usize>,
}
impl Picker {
    pub(super) fn new(color: [f32; 4], emission: bool, draft: &[u8]) -> Self {
        Self {
            color,
            hsv: inspector::hsv(color),
            emission,
            original: draft.to_vec(),
            edit: None,
            channel: None,
        }
    }
    fn set(&mut self, i: usize, text: &str) -> io::Result<()> {
        if i == 7 {
            let hex = format!("#{}", text.trim_start_matches('#'));
            self.color = inspector::parse_color(&hex)?;
            self.hsv = inspector::hsv(self.color);
        } else {
            let v = text
                .parse::<f32>()
                .ok()
                .filter(|v| v.is_finite())
                .ok_or_else(|| io::Error::other("Enter a finite number"))?;
            if i < 4 {
                self.color[i] = v.clamp(0., 1.);
                self.hsv = inspector::hsv(self.color);
            } else {
                self.hsv[i - 4] = (v / if i == 4 { 360. } else { 100. }).clamp(0., 1.);
                self.color = inspector::rgba(self.hsv, self.color[3]);
            }
        }
        if self.emission {
            self.color[3] = 1.;
        }
        Ok(())
    }
    pub(super) fn show(
        &mut self,
        cx: &mut PanelCx<'_>,
        r: Bounds,
        draft: &mut Vec<u8>,
        changed: &mut bool,
        history: &mut Option<Vec<u8>>,
        skip: &mut bool,
    ) -> io::Result<bool> {
        *skip = true;
        let base = Vec2::new(r.x, r.y);
        let q = cx.cursor.map(|p| p - base);
        let click = q.filter(|_| cx.pressed);
        let mut done = hit(click, 236., 16., 84.);
        let mut cancel = hit(click, 152., 16., 80.);
        let before = self.color;
        let h = (r.height - 234.).clamp(130., 264.);
        let point = q.map(|p| (p - Vec2::new(18., 62.)) * Vec2::new(1., 264. / h));
        if cx.pressed {
            self.channel = point.and_then(|p| match (p.x, p.y) {
                (0. ..232., 0. ..232.) => Some(0),
                (246. ..272., 0. ..232.) => Some(1),
                (0. ..300., 244. ..264.) if !self.emission => Some(2),
                _ => None,
            });
            if !cancel
                && let Some((id, text)) = self.edit.take()
                && !text.is_empty()
                && let Err(e) = self.set(id, &text)
            {
                self.edit = Some((id, text));
                cx.editor.status = e.to_string();
                return Ok(false);
            }
            self.edit = None;
        }
        if let (Some(p), Some(channel)) = (point, self.channel) {
            let t = (p.y / 231.).clamp(0., 1.);
            match channel {
                0 => {
                    self.hsv[1] = (p.x / 231.).clamp(0., 1.);
                    self.hsv[2] = 1. - t;
                }
                1 => self.hsv[0] = t,
                _ => self.color[3] = (p.x / 299.).clamp(0., 1.),
            }
            self.color = inspector::rgba(self.hsv, self.color[3]);
        }
        if !cx.held {
            self.channel = None;
        }
        for k in cx.keys.iter().filter(|k| k.pressed) {
            match k.physical {
                Code(Escape) => {
                    cancel = self.edit.take().is_none();
                }
                Code(Enter | NumpadEnter | Tab) => {
                    if let Some((i, text)) = self.edit.take() {
                        if !text.is_empty()
                            && let Err(e) = self.set(i, &text)
                        {
                            self.edit = Some((i, text));
                            cx.editor.status = e.to_string();
                            break;
                        }
                        if k.physical == Code(Tab) {
                            self.edit = Some((
                                if self.emission && i == 2 {
                                    4
                                } else {
                                    (i + 1) % 8
                                },
                                String::new(),
                            ));
                        }
                    } else {
                        done = true;
                    }
                }
                Code(Backspace) => {
                    if let Some((_, t)) = &mut self.edit {
                        t.pop();
                    }
                }
                _ => {
                    if let Some((i, t)) = &mut self.edit
                        && let Some(s) = &k.text
                    {
                        t.extend(
                            s.chars()
                                .filter(|c| {
                                    if *i == 7 {
                                        c.is_ascii_hexdigit() || *c == '#'
                                    } else {
                                        c.is_ascii_digit() || *c == '.'
                                    }
                                })
                                .take(9usize.saturating_sub(t.len())),
                        );
                    }
                }
            }
        }
        if cancel {
            draft.clone_from(&self.original);
            *changed = true;
            return Ok(true);
        }
        if before != self.color {
            let (key, value) = if self.emission {
                ("emissive", json!(&self.color.map(decimal)[..3]))
            } else {
                ("base_color", json!(self.color.map(decimal)))
            };
            *draft = patch_json(draft, &[key], value)?;
            *changed = true;
        }
        if done {
            *skip = false;
            *history = Some(self.original.clone());
            return Ok(true);
        }
        label(
            cx.frame,
            base + Vec2::new(18., 16.),
            if self.emission {
                "Emission"
            } else {
                "Base color"
            },
            false,
        );
        label(cx.frame, base + Vec2::new(156., 16.), "Cancel", false);
        label(cx.frame, base + Vec2::new(252., 16.), "Done", true);
        cx.editor.inspector.material_picker = Some((self.color, self.hsv[0]));
        let at = base + Vec2::new(18., 62.);
        cx.frame
            .images
            .push((Rect::new(at, Vec2::new(300., h)), "inspector/picker".into()));
        let [hue, s, v] = self.hsv;
        let center = at + Vec2::new(s * 231., (1. - v) * 231. * h / 264.);
        for d in [-5., 5.] {
            fill(cx.frame, center + Vec2::new(d, -5.), 2., 12., 0xffffffff);
            fill(cx.frame, center + Vec2::new(-5., d), 12., 2., 0xffffffff);
        }
        fill(
            cx.frame,
            at + Vec2::new(242., hue * 231. * h / 264.),
            34.,
            3.,
            0xffffffff,
        );
        if self.emission {
            fill(
                cx.frame,
                at + Vec2::Y * (244. * h / 264.),
                300.,
                20. * h / 264.,
                0x0c1015ff,
            );
        } else {
            fill(
                cx.frame,
                at + Vec2::new(self.color[3] * 299., 244. * h / 264.),
                3.,
                20. * h / 264.,
                0xffffffff,
            );
        }
        let y = h + 78.;
        swatch(cx.frame, base + Vec2::new(194., y + 99.), self.color);
        for (i, title) in ["R", "G", "B", "A", "H°", "S%", "V%", "Hex"]
            .iter()
            .enumerate()
        {
            if self.emission && i == 3 {
                continue;
            }
            let x = if i < 4 { 18. } else { 172. };
            let line = y + 33. * (i % 4) as f32;
            let (x, w) = if i == 7 {
                (18., 160.)
            } else if i == 3 {
                (172., 144.)
            } else {
                (x, 144.)
            };
            let line = if i == 3 { y + 132. } else { line };
            let pos = base + Vec2::new(x, line);
            if hit(click, x, line, w) {
                self.edit = Some((i, String::new()));
                *cx.focused = true;
            }
            let editing = self.edit.as_ref().filter(|(id, _)| *id == i);
            let value = editing.map_or_else(
                || match i {
                    0..=3 => format!("{:.3}", self.color[i]),
                    4 => format!("{:.1}", 360. * hue),
                    5 => format!("{:.1}", 100. * s),
                    6 => format!("{:.1}", 100. * v),
                    _ => inspector::hex(self.color),
                },
                |(_, text)| format!("{text}_"),
            );
            fill(
                cx.frame,
                pos,
                w,
                25.,
                if editing.is_some() {
                    0x314960ff
                } else {
                    0x1b2634ff
                },
            );
            label(cx.frame, pos + Vec2::new(6., 2.), *title, false);
            label(cx.frame, pos + Vec2::new(42., 2.), value, true);
        }
        Ok(false)
    }
}

#[test]
fn material_picker_hex_hsv_and_alpha() -> io::Result<()> {
    let mut p = Picker::new([0.; 4], false, &[]);
    p.set(7, "#ff000080")?;
    p.set(4, "120")?;
    assert_eq!(p.color, [0., 1., 0., 128. / 255.]);
    assert!(p.set(7, "#gggggg").is_err());
    p.set(3, "0.75")?;
    assert_eq!(inspector::hex(p.color), "#00ff00bf");
    Ok(())
}
