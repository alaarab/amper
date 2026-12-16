use super::*;

impl Shared {
    pub(in crate::editor) fn upload(&self, cx: &mut UiCx<'_>) {
        let mut state = self.0.borrow_mut();
        let Some(p) = &mut state.panel else {
            return;
        };
        if p.uploaded {
            return;
        }
        // One 64 × 64 texture and one diffuse sphere per layer, at most 1 MiB.
        for (i, tile) in p.field.layers().iter().enumerate() {
            let mip = &tile.mips[0];
            for lit in [false, true] {
                let mut pixels = Vec::with_capacity(64 * 64 * 4);
                for y in 0..64 {
                    for x in 0..64 {
                        let uv = (Vec2::new(x as f32, y as f32) + Vec2::splat(0.5)) / 64.;
                        let xy = uv * 2. - Vec2::ONE;
                        let z = 1. - xy.length_squared();
                        if lit && z < 0. {
                            pixels.extend([0; 4]);
                            continue;
                        }
                        let n = xy.extend(z.max(0.).sqrt());
                        let light = if lit {
                            0.19 + 0.95 * n.dot(Vec3::new(-0.42, -0.65, 0.63)).max(0.)
                        } else {
                            1.
                        };
                        let offset = 4
                            * ((uv.y * mip.height as f32) as usize * mip.width as usize
                                + (uv.x * mip.width as f32) as usize);
                        for &c in &mip.bytes[offset..offset + 3] {
                            pixels.push((c as f32 * light.sqrt()) as u8);
                        }
                        pixels.push(255);
                    }
                }
                if let Err(e) =
                    cx.ui
                        .register_image(&format!("terrain/{i}/{lit}"), [64, 64], &pixels)
                {
                    p.status = e.to_string();
                    return;
                }
            }
        }
        p.uploaded = true;
    }
}
impl TerrainPanel {
    pub(super) fn palette(
        &mut self,
        cx: &mut PanelCx<'_>,
        origin: Vec2,
        mouse: Option<Vec2>,
        width: f32,
    ) {
        let count = ((width - 548.) / 80.) as usize;
        let len = self.manifest.layers.len();
        let max = len.saturating_sub(count);
        if mouse.is_some_and(|p| p.x >= 536. && (34. ..154.).contains(&p.y)) && cx.wheel != 0. {
            self.first = self
                .first
                .saturating_add_signed(-cx.wheel.signum() as isize);
        }
        self.first = self.first.min(max);
        for i in self.first..len.min(self.first + count) {
            let p = Vec2::new(540. + 80. * (i - self.first) as f32, 38.);
            let over = mouse.is_some_and(|m| {
                (m - p).min_element() >= 0. && m.x < p.x + 76. && m.y < p.y + 112.
            });
            if over && cx.pressed {
                self.layer = i;
                self.brush.tool = Tool::Paint(i);
            }
            let color = if i == self.layer {
                [0.22, 0.88, 1., 1.]
            } else if over {
                [1.; 4]
            } else {
                [0.61, 0.7, 0.8, 1.]
            };
            for (lit, offset, size) in [(false, Vec2::ZERO, 62.), (true, Vec2::new(33., 38.), 42.)]
            {
                cx.frame.images.push((
                    Rect::new(origin + p + offset, Vec2::splat(size)),
                    format!("terrain/{i}/{lit}"),
                ));
            }
            let path = Path::new(&self.manifest.layers[i]);
            let label = path
                .file_stem()
                .unwrap_or_default()
                .to_string_lossy()
                .chars()
                .take(9)
                .collect();
            cx.frame
                .labels
                .push((origin + p + Vec2::Y * 84., label, color));
            cx.frame.lines.push((
                origin + p + Vec2::Y * 108.,
                origin + p + Vec2::new(68., 108.),
                if i == self.layer { 3. } else { 1. },
                color,
            ));
        }
    }
}
