//! CPU geometry and lighting generated from sampled effect layers.
use std::f32::consts::TAU;

use amper_render::{PointLight, Preset};
use glam::{FloatExt, Vec2, Vec3, Vec4};

use crate::{
    Anchored, BeamLength, Instance, LayerFrame, Quad, QuadTiming, Shape, Telegraph,
    batch::{Batch, View},
    recipe::{AtlasAlpha, Blend, Count, Flipbook, Layer, Placement, QuadLayer},
};

const ATLAS: f32 = 0.0;
const CORE: f32 = 1.0;
const RING: f32 = 2.0;
const SPARK: f32 = 3.0;
const DUST: f32 = 4.0;
const SHARD: f32 = 5.0;
const RIBBON: f32 = 6.0;
const GLYPH: f32 = 7.0;
const CROSS: f32 = 8.0;

pub(crate) struct Draw<'a> {
    pub recipe: &'a crate::recipe::Recipe,
    pub batch: &'a mut Batch,
    pub view: &'a View,
    pub at: Anchored,
    pub instance: &'a Instance,
    pub preset: Preset,
}

impl Draw<'_> {
    /// Emits CPU quad geometry for a layer, leaving meshes, explicit lights and shake to other
    /// passes.
    pub fn layer(&mut self, layer: &Layer, frame: LayerFrame, index: usize) {
        match layer {
            Layer::Mesh(_) | Layer::Shake(_) => {}
            Layer::Light(layer) if layer.intensity.is_none() => self.glow(layer, frame),
            Layer::Light(_) => {}
            Layer::Flipbook(layer) => self.flipbook(layer, frame),
            Layer::Telegraph(layer) => self.indicator(layer, frame),
            Layer::Decal(layer) => self.decal(layer, frame),
            Layer::Trail(layer) => self.trail(layer, frame, index),
            Layer::Beam(layer) => self.beam(layer, frame, index),
            Layer::Quad(layer) => self.glow(layer, frame),
            Layer::Burst(layer) => self.scatter(layer, frame, false, index),
            Layer::Emitter(layer) => match layer.volume {
                Some(half_extents) => self.drift(layer, frame, Vec3::from_array(half_extents)),
                None => self.scatter(layer, frame, true, index),
            },
        }
    }

    fn timing(&self, frame: LayerFrame) -> QuadTiming {
        QuadTiming {
            age: frame.age,
            progress: frame.progress,
            seed: self.instance.spawn.seed,
        }
    }

    fn quad(&self, layer: &QuadLayer, f: LayerFrame, shape: f32) -> Quad {
        let mut q = Quad {
            origin: self.at.position
                + self.at.forward() * layer.forward.unwrap_or(0.0)
                + Vec3::Y * layer.height.unwrap_or(0.0),
            tint: f.tint,
            shape: [shape, 1.0, 0.0, 1.0],
            data: layer.data,
            timing: self.timing(f),
            queue: f.queue,
            ..Quad::default()
        };
        q.tint[3] *= f.release * layer.opacity.unwrap_or(1.0);
        if layer.blend == Blend::Alpha {
            q.additive = false;
            q.shape[3] = 0.0;
        }
        if let Some((id, _)) = layer
            .texture
            .as_deref()
            .and_then(|name| self.batch.texture(name))
        {
            q.texture = id;
            q.shape[0] = ATLAS;
        }
        if let Some(id) = layer
            .shader
            .as_deref()
            .and_then(|name| self.batch.shader(name))
        {
            q.shader = id;
        }
        q
    }

    fn size(&self, layer: &QuadLayer, progress: f32) -> f32 {
        layer
            .size
            .as_ref()
            .map_or(self.instance.live.size, |s| s.sample(progress))
    }

    fn glow(&mut self, layer: &QuadLayer, f: LayerFrame) {
        let mut q = self.quad(layer, f, runtime_shape(layer, CORE));
        let size = self.size(layer, f.progress).max(0.02) * (0.7 + 0.3 * f.progress);
        q.right = self.view.right * layer.width.unwrap_or(size) * 0.5;
        q.up = self.view.up * layer.length.unwrap_or(size) * 0.5;
        q.tint[3] *= 1.0 - f.progress * 0.85;
        self.batch.push(q, self.view);
    }

    fn decal(&mut self, layer: &QuadLayer, f: LayerFrame) {
        let mut q = self.quad(layer, f, runtime_shape(layer, GLYPH));
        let size = self
            .at
            .radius
            .map_or_else(|| self.size(layer, f.progress), |r| r * 2.0);
        q.origin.y = layer.height.unwrap_or(0.0);
        let forward = self.at.forward().with_y(0.0).normalize_or(Vec3::NEG_Z);
        q.right = forward.cross(Vec3::Y) * layer.width.unwrap_or(size) * 0.5;
        q.up = forward * layer.length.unwrap_or(size) * 0.5;
        q.projection_height = layer.projection_height.unwrap_or(0.45);
        q.tint[3] *= 1.0
            - f.progress
                * if self.recipe.decal_limit.is_some() {
                    1.
                } else {
                    0.9
                };
        q.data[0] += f.age * 2.0;
        self.batch.push(q, self.view);
    }

    fn indicator(&mut self, layer: &QuadLayer, f: LayerFrame) {
        let size = self.size(layer, f.progress);
        let simulation = layer.dimensions.as_deref() == Some("simulation_footprint");
        let radius = if simulation { self.at.radius } else { None }
            .or(layer.radius)
            .unwrap_or(size);
        let length = if simulation { self.at.length } else { None }
            .or(layer.length)
            .unwrap_or(size);
        let half_width = layer
            .half_width
            .or(layer.width.map(|w| 0.5 * w))
            .unwrap_or(size * 0.5);
        let shape = match layer.shape.as_deref() {
            Some("ring") => Shape::Ring {
                radius,
                width: layer.width.unwrap_or(0.13),
            },
            Some("cone") => Shape::Cone {
                range: layer.range.unwrap_or(length),
                arc: layer.arc.unwrap_or(65.0).to_radians(),
            },
            Some("line") => Shape::Line { length, half_width },
            Some("dash") => Shape::Dash { length, half_width },
            Some("rect") => Shape::Rect { length, half_width },
            _ => Shape::Circle { radius },
        };
        let [r, g, b, a] = f.tint;
        let tint = self.quad(layer, f, 0.0);
        if let Some(mut quad) = telegraph_quad(
            Telegraph {
                shape,
                origin: Vec2::new(tint.origin.x, tint.origin.z),
                direction: Vec2::new(self.at.forward().x, self.at.forward().z),
                fill: self.instance.live.progress,
                outline: layer.outline.unwrap_or(0.04),
                color: [r, g, b],
                opacity: a * f.release * layer.opacity.unwrap_or(1.0),
            },
            if f.explicit_queue {
                f.queue
            } else {
                f.queue.max(crate::OVERLAY_QUEUE)
            },
            layer.projection_height.unwrap_or(0.45),
        ) {
            quad.origin.y += layer.height.unwrap_or(0.0);
            quad.shader = tint.shader;
            quad.timing = tint.timing;
            quad.texture = tint.texture;
            quad.data[1..].copy_from_slice(&tint.data[1..]);
            self.batch.push(quad, self.view);
        }
    }

    fn flipbook(&mut self, layer: &Flipbook, f: LayerFrame) {
        let load = |atlas: &crate::recipe::Atlas| self.batch.texture(&atlas.atlas);
        let atlas = if self.preset.reduced() {
            layer
                .low_res
                .as_ref()
                .filter(|atlas| load(atlas).is_some())
                .unwrap_or(&layer.atlas)
        } else {
            &layer.atlas
        };
        let Some((texture, image_size)) = load(atlas) else {
            return;
        };
        let [cols, rows] = atlas.grid;
        let count = cols * rows;
        let start = (random(self.instance.spawn.seed, 0)
            * layer.random_start.clamp(0.0, 1.0)
            * count as f32)
            .floor()
            .min((count - 1) as f32);
        let frame = (f.age * atlas.fps).floor() + start;
        let frame = if layer.looped {
            (frame % count as f32) as u32
        } else {
            (frame as u32).min(count - 1)
        };
        let cell = Vec2::new(1.0 / cols as f32, 1.0 / rows as f32);
        let min = cell * Vec2::new((frame % cols) as f32, (frame / cols) as f32);
        let inset =
            (Vec2::new(0.5 / image_size[0] as f32, 0.5 / image_size[1] as f32)).min(cell * 0.5);
        let min_inset = min + inset;
        let max_inset = min + cell - inset;
        let accent = Vec3::from_array(self.instance.spawn.accent[0]) * f.overlap_gain;
        let mut tint = Vec4::from_array(f.tint);
        let rgb = tint.truncate().lerp(accent, 0.66);
        tint = rgb.extend(tint.w * f.release);
        let additive = layer.blend != Blend::Alpha;
        let q = Quad {
            origin: self.at.position,
            tint: tint.to_array(),
            texture,
            additive,
            timing: self.timing(f),
            uv_rect: [min_inset.x, min_inset.y, max_inset.x, max_inset.y],
            shape: [
                ATLAS,
                layer.intensity,
                f32::from(matches!(layer.alpha, AtlasAlpha::Premultiplied)),
                f32::from(additive),
            ],
            queue: f.queue
                - i32::from(!f.explicit_queue && !additive && f.queue == crate::BASE_QUEUE),
            ..Quad::default()
        };
        let size = self
            .at
            .radius
            .filter(|_| matches!(layer.placement, Placement::Ground))
            .map_or(layer.size, |r| r * 2.0 * layer.radius_scale);
        match layer.placement {
            Placement::Billboard => self.batch.push(
                Quad {
                    right: self.view.right * size * 0.5,
                    up: self.view.up * size * 0.5,
                    ..q
                },
                self.view,
            ),
            Placement::Ground => self.batch.push(
                Quad {
                    origin: q.origin + Vec3::Y * 0.005,
                    right: Vec3::X * size * 0.5,
                    up: Vec3::NEG_Z * size * 0.5,
                    ..q
                },
                self.view,
            ),
            Placement::Strip => {
                let length = self
                    .instance
                    .beam_length
                    .map(BeamLength::current)
                    .or(self.at.length)
                    .unwrap_or(size);
                self.strip(q, length, size, layer.tile_meters);
            }
        }
    }

    fn strip(&mut self, q: Quad, length: f32, width: f32, tile: Option<f32>) {
        if length <= 0.0 || width <= 0.0 {
            return;
        }
        let forward = self.at.forward();
        let up = self.view.normal().cross(forward).normalize_or(self.view.up);
        let tile = tile.filter(|t| *t > 0.0).unwrap_or(length);
        let count = (length / tile).ceil().min(128.0) as usize;
        for i in 0..count {
            let start = i as f32 * tile;
            let segment = tile.min(length - start);
            let [u, v, u2, v2] = q.uv_rect;
            self.batch.push(
                Quad {
                    origin: q.origin + forward * (start + segment * 0.5),
                    right: forward * segment * 0.5,
                    up: up * width * 0.5,
                    uv_rect: [u, v, u.lerp(u2, segment / tile), v2],
                    ..q
                },
                self.view,
            );
        }
    }

    fn beam(&mut self, layer: &QuadLayer, f: LayerFrame, index: usize) {
        let mut q = self.quad(layer, f, RIBBON);
        q.tint[3] *= 0.84 + 0.16 * (f.age * 25.0).cos();
        let length = self.instance.beam_lengths[index]
            .map(BeamLength::current)
            .or(self.at.length)
            .or(layer.length)
            .or(layer.reach)
            .unwrap_or(2.0);
        let width = layer
            .width
            .or(layer.span)
            .unwrap_or_else(|| self.size(layer, f.progress))
            .max(0.013);
        self.strip(q, length, width, layer.tile_meters);
    }

    fn trail(&mut self, layer: &QuadLayer, f: LayerFrame, index: usize) {
        let mut q = self.quad(layer, f, RIBBON);
        let envelope = layer.common.seconds.unwrap_or(crate::DEFAULT_TRAIL_SECONDS);
        let width = layer
            .width
            .or(layer.span)
            .unwrap_or_else(|| self.size(layer, f.progress) * 0.2);
        let age = self.instance.layer_ages[index];
        let mut prev = None::<(Vec3, f32)>;
        let mut last_tip = None;
        let mut samples = 0;
        let trail = self.instance.trails.iter().find(|t| t.layer == index);
        for p in trail.into_iter().flat_map(|trail| trail.iter()) {
            let time = p.age;
            if let Some((a, previous_time)) = prev {
                if time <= previous_time {
                    continue;
                }
                let fade = (1.0 - (age - time) / envelope).clamp(0.0, 1.0);
                let d = p.position - a;
                if let (Some(from), Some(to)) = (last_tip, p.tip) {
                    let mut segment = q;
                    segment.tint[3] *= fade;
                    self.batch
                        .ribbon(segment, self.view, [a, from, p.position, to]);
                } else if fade > 0.0
                    && let Some(axis) = d.try_normalize()
                {
                    let up = self.view.normal().cross(axis).normalize_or(self.view.up);
                    let mut tint = q.tint;
                    tint[3] *= fade;
                    self.batch.push(
                        Quad {
                            origin: (a + p.position) * 0.5,
                            right: d * 0.5,
                            up: up * width * (0.25 + 0.25 * fade),
                            tint,
                            ..q
                        },
                        self.view,
                    );
                }
            }
            last_tip = p.tip;
            prev = Some((p.position, time));
            samples += 1;
        }
        if samples <= 1 && self.recipe.tip_socket.is_none() {
            // An authored streak can be drawn immediately at a stationary anchor.
            q.origin -= self.at.forward() * layer.length.or(layer.reach).unwrap_or(0.65);
            q.tint[3] *= 1.0 - f.progress;
            self.strip(q, layer.length.or(layer.reach).unwrap_or(0.65), width, None);
        }
    }

    fn scatter(&mut self, layer: &QuadLayer, f: LayerFrame, looped: bool, index: usize) {
        let path = crate::gpu::Path::for_layer(&self.instance.paths, index, layer);
        let template = self.quad(
            layer,
            f,
            runtime_shape(layer, if looped { DUST } else { CORE }),
        );
        let seed = self.instance.spawn.seed;
        let count = particle_count(layer, seed, if looped { 6 } else { 1 }).min(64);
        let lifespan = layer.life.unwrap_or([self.instance.life; 2]);
        let speed = layer
            .speed
            .unwrap_or(if count > 1 { [0.35, 1.8] } else { [0.0; 2] });
        let cone = layer.cone.unwrap_or(360.0).to_radians();
        for i in 0..count {
            let salt = i * 5 + 1;
            let u = random(seed, salt);
            let life = lifespan[0].lerp(lifespan[1], u).max(0.001);
            let age = if looped {
                (f.age + u * life) % life
            } else {
                f.age
            };
            if age >= life {
                continue;
            }
            let progress = age / life;
            let speed = speed[0].lerp(speed[1], random(seed, salt + 1));
            let motion = layer.motion.as_deref();
            let turn = if motion == Some("swirl") {
                progress * 2.2
            } else {
                0.0
            };
            let angle = (u - 0.5) * cone + turn;
            let (origin, rotation) = path.map_or((template.origin, self.at.rotation), |path| {
                path.sample(layer, self.instance.layer_ages[index], age)
            });
            let dir =
                rotation * Vec3::new(angle.sin(), random(seed, salt + 2) * 0.45, -angle.cos());
            let drag = layer.drag.unwrap_or(0.0);
            let travel = if drag > 0.0 {
                (1.0 - (-drag * age).exp()) / drag
            } else {
                age
            };
            let mut q = template;
            let area = if looped {
                self.at.radius.unwrap_or(0.0) * random(seed, salt + 3)
            } else {
                0.0
            };
            q.origin = origin + dir * (speed * travel + area);
            q.origin.y += 0.5
                * layer
                    .gravity
                    .unwrap_or(if motion == Some("drip") { -7.0 } else { 0.0 })
                * age
                * age;
            let size = self.size(layer, progress);
            let size = if count > 1 && layer.size.is_none() {
                size * 0.36
            } else {
                size
            };
            let pulse = if motion == Some("pulse") {
                0.75 + 0.25 * (progress * TAU).cos()
            } else {
                1.0
            };
            q.right = self.view.right * (size * pulse * 0.5);
            q.up = self.view.up * (size * pulse * 0.5);
            if q.shape[0] == SPARK || q.shape[0] == SHARD {
                let spin = u * TAU;
                let (sin, cos) = spin.sin_cos();
                q.right = (self.view.right * cos + self.view.up * sin) * size;
                q.up = (self.view.up * cos - self.view.right * sin) * (size * 0.35);
            }
            if i % 2 == 1
                && let Some(secondary) = layer.secondary
            {
                q.tint = crate::scale_rgb(self.instance.color(secondary), f.overlap_gain);
                q.tint[3] *= template.tint[3];
            }
            q.tint[3] *= (1.0 - progress).sqrt();
            // One layer's particles sort as one, from where they were emitted: blended
            // ones then share a draw instead of taking one each.
            self.batch.push_particle(q, self.view, template.origin);
        }
    }

    /// Fills a box around the anchor with particles that drift through it and wrap at its
    /// faces, each in closed form from the layer's age: falling snow, fog motes, ash.
    fn drift(&mut self, layer: &QuadLayer, f: LayerFrame, half_extents: Vec3) {
        let template = self.quad(layer, f, runtime_shape(layer, DUST));
        let seed = self.instance.spawn.seed;
        let count = particle_count(layer, seed, 64).min(VOLUME_PARTICLES);
        let extent = half_extents.abs() * 2.0;
        let velocity = Vec3::from_array(layer.velocity.unwrap_or([0.0; 3]));
        let pace = layer.speed.unwrap_or([1.0; 2]);
        let [sway, sway_hz] = layer.sway.unwrap_or([0.0; 2]);
        for i in 0..count {
            let salt = i * 7 + 1;
            let start = Vec3::new(
                random(seed, salt),
                random(seed, salt + 1),
                random(seed, salt + 2),
            );
            let travelled = velocity * (pace[0].lerp(pace[1], random(seed, salt + 3)) * f.age);
            let mut local = Vec3::ZERO;
            let mut fade = 1.0_f32;
            for axis in 0..3 {
                // A box with no depth on an axis is a sheet: nothing moves or fades along it.
                if extent[axis] > f32::EPSILON {
                    let cell = (start[axis] + travelled[axis] / extent[axis]).rem_euclid(1.0);
                    local[axis] = (cell - 0.5) * extent[axis];
                    // Fade out towards a face, so wrapping to the opposite one never pops.
                    fade = fade.min(cell.min(1.0 - cell) / VOLUME_FADE);
                }
            }
            let wave = f.age * sway_hz * TAU + random(seed, salt + 4) * TAU;
            local += Vec3::new(wave.sin(), 0.0, (wave * 0.73).cos()) * sway;
            let size = self.size(layer, random(seed, salt + 5));
            let mut q = template;
            q.origin += self.at.rotation * local;
            q.right = self.view.right * (size * 0.5);
            q.up = self.view.up * (size * 0.5);
            if i % 2 == 1
                && let Some(secondary) = layer.secondary
            {
                q.tint = crate::scale_rgb(self.instance.color(secondary), f.overlap_gain);
                q.tint[3] *= template.tint[3];
            }
            q.tint[3] *= fade.clamp(0.0, 1.0);
            self.batch.push_particle(q, self.view, template.origin);
        }
    }
}

/// The most particles one `volume` emitter draws.
pub(crate) const VOLUME_PARTICLES: u32 = 1024;
/// The fraction of a volume's extent, from each face, over which its particles fade.
const VOLUME_FADE: f32 = 0.08;

fn runtime_shape(layer: &QuadLayer, default: f32) -> f32 {
    layer
        .primitive
        .as_deref()
        .or(layer.shape.as_deref())
        .and_then(silhouette)
        .unwrap_or(default)
}

pub(super) fn silhouette(name: &str) -> Option<f32> {
    Some(match name {
        "ring" | "ringTelegraph" | "rings" | "bubbles" | "outline" | "Arc" => RING,
        "spark" | "sparks" | "ribbons" | "chains" | "Glint" | "Streak" => SPARK,
        "dust" | "smoke" | "Motes" | "ashSwirl" | "aura" | "Step" => DUST,
        "shard" | "shards" | "Shards" | "splinters" | "paper" | "feathers" | "pane" => SHARD,
        "ribbon" | "Wake" | "Skid" | "lineTelegraph" | "trail" => RIBBON,
        "glyph" | "Glyph" | "stamp" => GLYPH,
        "cross" | "chalkCross" => CROSS,
        "core" | "glow" | "burst" | "Focus" => CORE,
        _ => return None,
    })
}

pub(crate) fn point_light(layer: &QuadLayer, at: Anchored, f: LayerFrame) -> Option<PointLight> {
    let intensity = layer.intensity.as_ref()?.sample(f.progress) * f.release * f.tint[3];
    let radius = layer.radius_meters.or(layer.radius).unwrap_or(2.0);
    (intensity > 0.0 && radius > 0.0).then_some(PointLight {
        position: at.position + Vec3::Y * layer.height.unwrap_or(0.15),
        color: [f.tint[0], f.tint[1], f.tint[2]],
        intensity,
        radius,
    })
}

pub(crate) fn telegraph_quad(t: Telegraph, queue: i32, projection_height: f32) -> Option<Quad> {
    let forward = Vec3::new(t.direction.x, 0.0, t.direction.y).normalize_or(Vec3::NEG_Z);
    let pos = Vec3::new(t.origin.x, 0.0, t.origin.y);
    let outline = t.outline.max(0.001);
    let [kind, span, mut parameter] = t.shape.profile().0;
    let mut data = [t.fill.clamp(0., 1.), 0., 0., 0.];
    let mut uv_rect = [0., 0., 1., 1.];
    let pad = if let Shape::Footprint { edge, .. } = t.shape {
        data[1..].copy_from_slice(&edge);
        // Untextured indicators use these channels for style, wash alpha and border grey.
        uv_rect = [1., 0.78, 0.008, 0.];
        2. * outline + 0.035
    } else {
        match t.shape {
            Shape::Ring { .. } => parameter = parameter.max(0.001),
            Shape::Cone { .. } => parameter = parameter.clamp(0.001, std::f32::consts::PI),
            _ => {}
        }
        outline + 0.035
    };
    let (half_extents, offset) = if kind >= 13. {
        (Vec2::new(parameter + pad, span * 0.5 + pad), span * 0.5)
    } else {
        (Vec2::splat(span + pad), 0.)
    };
    // A collapsed rules shape still has a stroke. Keep the legacy culling
    // behaviour for recipe indicators.
    let styled = matches!(t.shape, Shape::Footprint { .. });
    if !span.is_finite()
        || span < 0.0
        || (!styled && span == 0.)
        || !half_extents.is_finite()
        || half_extents.min_element() <= 0.0
        || (kind >= 13.0 && (parameter < 0.0 || (!styled && parameter == 0.)))
    {
        return None;
    }
    let [r, g, b] = t.color;
    Some(Quad {
        origin: pos + forward * offset + Vec3::Y * 0.006,
        right: forward.cross(Vec3::Y) * half_extents.x,
        up: forward * half_extents.y,
        tint: [r, g, b, t.opacity.clamp(0.0, 1.0)],
        shape: [kind, span, parameter, outline],
        data,
        uv_rect,
        queue,
        projection_height: projection_height.max(0.0),
        additive: false,
        ..Quad::default()
    })
}

/// How many particles a layer emits for this seed, before any cap.
fn particle_count(layer: &QuadLayer, seed: u32, default: u32) -> u32 {
    match layer.count.as_ref() {
        Some(Count::Fixed(count)) => *count,
        Some(Count::Range([lo, hi])) => {
            let n = hi.saturating_sub(*lo).saturating_add(1);
            lo.saturating_add((random(seed, 0) * n as f32) as u32)
        }
        None => default,
    }
}

pub(super) fn random(seed: u32, index: u32) -> f32 {
    let mut x = seed.wrapping_add(index.wrapping_mul(0x9e37_79b9));
    x = (x ^ (x >> 16)).wrapping_mul(0x7feb_352d);
    x = (x ^ (x >> 15)).wrapping_mul(0x846c_a68b);
    ((x ^ (x >> 16)) >> 8) as f32 / 16_777_216.0
}
