//! Directional lighting and shadow cascade fitting.

use glam::{Mat4, Vec3, Vec4};
use serde::{Deserialize, Deserializer, de::Error};

use crate::Preset;

/// Distant light with parallel rays across the scene.
#[derive(Clone, Copy, Debug, Deserialize)]
pub struct DirectionalLight {
    /// World-space direction toward the light, opposite the direction light travels.
    pub direction: Vec3,
    /// Linear RGB radiance including light intensity.
    pub color: Vec3,
}

impl Default for DirectionalLight {
    fn default() -> Self {
        Self {
            direction: Vec3::Y,
            color: Vec3::ZERO,
        }
    }
}

/// Directional lights and spherical harmonic ambient lighting for one view.
#[derive(Clone, Copy, Debug, Default, Deserialize)]
pub struct LightingFrame {
    /// Primary directional light used to fit shadow cascades.
    pub sun: DirectionalLight,
    /// Up to four fill lights, with zero colour for unused slots.
    #[serde(default, deserialize_with = "bounded_array")]
    pub additional: [DirectionalLight; 4],
    /// RGB coefficients for [1, y, z, x, xy, yz, 3z²−1, xz, x²−y²].
    pub sh: [Vec3; 9],
}

impl LightingFrame {
    /// Expands the packed polynomial into the renderer basis, reflecting the source Z axis.
    pub fn unpack_sh(a: [[f32; 4]; 3], b: [[f32; 4]; 3], c: [f32; 3]) -> [Vec3; 9] {
        std::array::from_fn(|term| {
            Vec3::from_array(std::array::from_fn(|channel| {
                let a = a[channel];
                let b = b[channel];
                let c = c[channel];
                match term {
                    0 => a[3] + b[2] / 3.0,
                    1 => a[1],
                    2 => -a[2],
                    3 => a[0],
                    4 => b[0],
                    5 => -b[1],
                    6 => b[2] / 3.0,
                    7 => -b[3],
                    _ => c,
                }
            }))
        })
    }

    /// The old name of `LightingFrame::unpack_sh`.
    #[doc(hidden)]
    #[deprecated(note = "renamed to LightingFrame::unpack_sh")]
    pub fn unity_sh(a: [[f32; 4]; 3], b: [[f32; 4]; 3], c: [f32; 3]) -> [Vec3; 9] {
        Self::unpack_sh(a, b, c)
    }
}

/// Controls how directional shadows cover the view and fade with distance.
#[derive(Clone, Copy, Debug)]
pub struct ShadowSettings {
    /// Number of view splits, clamped to 1 through 4. A fixed world box uses one.
    pub count: usize,
    /// Requested atlas edge length in pixels.
    pub atlas_size: u32,
    /// Maximum view distance for shadows in metres when fitting to the camera.
    pub distance: f32,
    /// Ratio between successive split distances from the near plane.
    pub split: f32,
    /// Fraction of each split sphere used to cross-fade to the next tile.
    pub blend: f32,
    /// Fraction of the shadow distance used for the final fade, clamped to 0 through 1.
    pub border: f32,
    /// Shadow contribution from 0 (disabled) to 1 (full).
    pub strength: f32,
    /// Caster offset along the light axis scaled by cascade texel size and filtering.
    pub depth_bias: f32,
    /// Caster offset along the surface normal scaled by cascade texel size and filtering.
    pub normal_bias: f32,
    /// Constant rasterizer depth bias for shadow casters, in depth-buffer units.
    /// Each unit covers more world space as the cascade's depth range grows.
    pub raster_depth_bias: i32,
    /// Slope-scaled rasterizer depth bias for shadow casters.
    pub raster_slope_bias: f32,
    /// Filter the atlas. Independent of screen-space contacts.
    pub soft: bool,
    /// Weigh the shadow map evenly so that its squares do not show along shadow edges. Costs
    /// nine lookups instead of four with [`soft`](Self::soft), and four instead of one without.
    /// A positive [`sun_radius`](Self::sun_radius) has its own filter. Off by default.
    pub round_edges: bool,
    /// Tangent of the sun's angular radius. Zero selects fixed-width PCF.
    pub sun_radius: f32,
    /// Length in metres of the screen-space ray towards the sun. Zero disables it.
    pub contact_length: f32,
    /// Opposite corners of a world box to fit the shadow map to, instead of to the view out
    /// to `distance`. For a camera that always shows the same ground (a fixed, top-down or
    /// orthographic one): give the box of everything that casts or receives, and the whole
    /// atlas covers it in one cascade however far the camera stands. `count`, `distance`,
    /// `split` and `border` are then unused, and shadows do not fade with distance.
    pub world_box: Option<[Vec3; 2]>,
    /// Fits the map to the part of [`world_box`](Self::world_box) the camera sees, so a zoomed
    /// camera gets finer shadows from the same map. Off by default, when the map always covers
    /// the whole box. Ground outside the view then has no shadow: leave this off if reflections
    /// or baked light need one there. Without a box it does nothing.
    pub world_box_in_view: bool,
}

impl ShadowSettings {
    /// Builds the tier’s default atlas, cascade splits, filtering and bias settings.
    pub fn for_preset(preset: Preset) -> Self {
        Self {
            count: match preset {
                Preset::High => 2,
                Preset::Medium | Preset::Mobile => 1,
            },
            atlas_size: match preset {
                Preset::High => 2048,
                Preset::Medium => 1024,
                Preset::Mobile => 512,
            },
            distance: match preset {
                Preset::High => 38.0,
                Preset::Medium => 28.0,
                Preset::Mobile => 20.0,
            },
            split: 0.68,
            blend: 0.12,
            border: 0.2,
            strength: 0.8,
            depth_bias: 0.42,
            normal_bias: 0.34,
            raster_depth_bias: 1,
            raster_slope_bias: 2.5,
            soft: preset != Preset::Mobile,
            round_edges: false,
            sun_radius: 0.0,
            contact_length: 0.0,
            world_box: None,
            world_box_in_view: false,
        }
    }

    /// Brings every value into the range the atlas, the fit and the shader can use.
    pub(crate) fn clamped(mut self, preset: Preset, max_texture_dimension: u32) -> Self {
        let or = |value: f32, fallback: f32| if value.is_finite() { value } else { fallback };
        let preset = Self::for_preset(if preset == Preset::Mobile {
            Preset::Mobile
        } else {
            Preset::Medium
        });
        // A box that is not one is no box: fit to the view as usual.
        self.world_box = self.world_box.filter(|[a, b]| {
            let size = (*b - *a).abs();
            a.is_finite() && b.is_finite() && size.max_element() > 0.0
        });
        // A box takes the whole atlas as one cascade.
        self.count = if self.world_box.is_some() {
            1
        } else {
            self.count.clamp(1, 4)
        };
        let count = self.count as u32;
        // The fit pads each tile by two texels, so a tile needs more than that.
        self.atlas_size = (self.atlas_size.min(max_texture_dimension) / count).max(4) * count;
        self.sun_radius = or(self.sun_radius, 0.0).clamp(0.0, 0.25);
        self.contact_length = or(self.contact_length, 0.0).clamp(0.0, 1.0);
        self.distance = or(self.distance, preset.distance).max(0.01);
        self.split = or(self.split, preset.split).clamp(0.01, 0.99);
        self.blend = or(self.blend, preset.blend).clamp(0.0, 0.5);
        self.border = or(self.border, preset.border).clamp(0.0, 1.0);
        self.strength = or(self.strength, preset.strength).clamp(0.0, 1.0);
        self.depth_bias = or(self.depth_bias, preset.depth_bias);
        self.normal_bias = or(self.normal_bias, preset.normal_bias);
        self.raster_slope_bias = or(self.raster_slope_bias, preset.raster_slope_bias);
        self
    }

    pub(crate) fn select_filter(&mut self, preset: Preset, webgl: bool) {
        if webgl || preset == Preset::Mobile {
            self.contact_length = 0.0;
            self.sun_radius = 0.0;
        }
        if !self.soft {
            self.sun_radius = 0.0;
        }
    }

    fn blend_start_squared(self) -> f32 {
        (1.0 - self.blend).powi(2)
    }

    pub(crate) fn filter_parameters(self) -> [f32; 4] {
        [
            self.blend_start_squared(),
            f32::from(self.round_edges),
            0.0,
            0.0,
        ]
    }

    pub(crate) fn shader_parameters(self) -> [f32; 4] {
        if self.world_box.is_some() {
            // The box bounds the shadows, wherever the eye is: no fade with distance.
            return [self.strength, f32::from(self.soft), 0.0, 0.0];
        }
        // The cascade border applies to the squared shadow distance.
        let end = self.distance * self.distance;
        let start = (1.0 - self.border).powi(2) * end;
        let range = (end - start).max(0.001);
        [
            self.strength,
            f32::from(self.soft),
            range.recip(),
            -start / range,
        ]
    }

    pub(crate) fn tile(self) -> u32 {
        self.atlas_size / self.count as u32
    }

    /// Atlas width and height in texels: the cascades sit side by side in one row of
    /// square tiles, so the atlas is `atlas_size` wide and one tile high.
    pub(crate) fn atlas_extent(self) -> [u32; 2] {
        [self.atlas_size, self.tile()]
    }
}

/// One fitted region of a directional shadow atlas.
#[derive(Clone, Copy, Debug, Deserialize)]
pub struct Cascade {
    /// World to wgpu clip coordinates for this atlas tile, including the depth convention.
    pub clip: Mat4,
    /// World-space bounding sphere with centre in XYZ and radius in W.
    pub sphere: Vec4,
    /// World distance covered by one texel in this cascade.
    pub texel_size: f32,
}

impl Cascade {
    /// Converts the source world-to-shadow (atlas UV) transform into tile clip coordinates.
    /// World axes must match those of the sidecar.
    pub fn from_source_atlas(
        world_to_shadow: Mat4,
        sphere: Vec4,
        texel_size: f32,
        tile: [u32; 2],
        tile_size: u32,
        atlas_size: u32,
        reversed_depth: bool,
    ) -> Self {
        let scale = 2.0 * atlas_size as f32 / tile_size as f32;
        let mut uv_to_clip = Mat4::from_scale(Vec3::new(scale, scale, 1.0));
        uv_to_clip.w_axis.x = -1.0 - 2.0 * tile[0] as f32;
        // Source shadow atlas UVs have their origin on the lower edge.
        uv_to_clip.w_axis.y = -1.0 - 2.0 * tile[1] as f32;
        if reversed_depth {
            uv_to_clip.z_axis.z = -1.0;
            uv_to_clip.w_axis.z = 1.0;
        }
        Self {
            clip: uv_to_clip * world_to_shadow,
            sphere,
            texel_size,
        }
    }

    /// The old name of `Cascade::from_source_atlas`.
    #[doc(hidden)]
    #[deprecated(note = "renamed to Cascade::from_source_atlas")]
    pub fn from_unity_atlas(
        world_to_shadow: Mat4,
        sphere: Vec4,
        texel_size: f32,
        tile: [u32; 2],
        tile_size: u32,
        atlas_size: u32,
        reversed_depth: bool,
    ) -> Self {
        Self::from_source_atlas(
            world_to_shadow,
            sphere,
            texel_size,
            tile,
            tile_size,
            atlas_size,
            reversed_depth,
        )
    }
}

impl Default for Cascade {
    fn default() -> Self {
        Self {
            clip: Mat4::IDENTITY,
            sphere: Vec4::ZERO,
            texel_size: 0.0,
        }
    }
}

/// Extra depth towards the sun in metres. Clamping just one corner of a large roof to the
/// near plane distorts its shadow. Scale the margin with the longer side of the tile in
/// world space so small fits keep fine depth steps as their caster bias shrinks.
pub(crate) fn caster_margin(width: f32) -> f32 {
    (12.0 * width).clamp(12.0, 1000.0)
}

/// Shadow fits supplied together for a single view.
#[derive(Clone, Copy, Debug, Default, Deserialize)]
pub struct ShadowFrame {
    /// Up to four atlas tiles in cascade order.
    #[serde(deserialize_with = "bounded_array")]
    pub cascades: [Cascade; 4],
}

impl ShadowFrame {
    /// Cascades with a split sphere, counted from the first.
    pub(crate) fn count(&self) -> usize {
        self.cascades
            .iter()
            .take_while(|cascade| cascade.sphere.w > 0.0)
            .count()
    }

    /// Fits one cascade to the world box with opposite corners `a` and `b`: the light's view
    /// of the box fills the tile, each way across it scaled on its own, so a long box wastes
    /// none of the map. The depth range extends 12 times the longer fitted side towards the
    /// sun, with a minimum extension of 12 m and a maximum of 1 km.
    /// The renderer does this itself when [`ShadowSettings::world_box`] is set; call it to move
    /// the box frame by frame through [`FrameInputs::shadows`](crate::FrameInputs::shadows).
    /// A box with no size, or one that is not finite, gives no shadows.
    pub fn fit_box(a: Vec3, b: Vec3, toward_sun: Vec3, settings: ShadowSettings) -> Self {
        Self::fit_box_to(a, b, toward_sun, settings, None)
    }

    /// [`Self::fit_box`] for the part of the box that `view_projection` shows. The renderer does
    /// this itself when [`ShadowSettings::world_box_in_view`] is set.
    ///
    /// The map moves by whole texels and its size changes in steps, so shadow edges hold still
    /// while the camera pans, except when the size steps. A view that shows none of the box gets the fit of the whole box.
    pub fn fit_box_in_view(
        a: Vec3,
        b: Vec3,
        toward_sun: Vec3,
        settings: ShadowSettings,
        view_projection: Mat4,
    ) -> Self {
        Self::fit_box_to(a, b, toward_sun, settings, Some(view_projection))
    }

    fn fit_box_to(
        a: Vec3,
        b: Vec3,
        toward_sun: Vec3,
        settings: ShadowSettings,
        view: Option<Mat4>,
    ) -> Self {
        let (min, max) = (a.min(b), a.max(b));
        let mut result = Self::default();
        if !(min.is_finite() && max.is_finite() && (max - min).max_element() > 0.0) {
            return result;
        }
        let light_view = light_view(toward_sun);
        let mut low = Vec3::splat(f32::INFINITY);
        let mut high = Vec3::splat(f32::NEG_INFINITY);
        for corner in 0..8 {
            let pick = |bit: usize, axis: usize| {
                if corner >> bit & 1 == 0 {
                    min[axis]
                } else {
                    max[axis]
                }
            };
            let local = light_view.transform_point3(Vec3::new(pick(0, 0), pick(1, 1), pick(2, 2)));
            low = low.min(local);
            high = high.max(local);
        }
        let mut center = (low + high) * 0.5;
        // Two texels of margin, as the view fit leaves, so the filter never reads past a tile.
        let tile = settings.tile() as f32;
        let margin = tile / (tile - 2.0).max(1.0);
        let mut half = ((high - low).truncate() * 0.5).max(glam::Vec2::splat(1e-3)) * margin;
        if let Some([seen_low, seen_high]) =
            view.and_then(|view| box_in_view(min, max, view, light_view))
        {
            // Fit each axis across the light separately. Keep the full depth of the box.
            for axis in 0..2 {
                // Two more texels, for the centre that snaps to the grid.
                let needed =
                    (seen_high[axis] - seen_low[axis]) * 0.5 * tile / (tile - 4.0).max(1.0);
                // Sizes in quarter octaves below the whole box, so the grid seldom changes.
                let steps = (4.0 * (half[axis] / needed.max(1e-3)).log2()).floor();
                if steps < 1.0 {
                    continue;
                }
                half[axis] *= (-0.25 * steps).exp2();
                let texel = 2.0 * half[axis] / tile;
                let middle = (seen_low[axis] + seen_high[axis]) * 0.5;
                center[axis] = (middle / texel).round() * texel;
            }
        }
        let width = 2.0 * half.max_element();
        let extra = caster_margin(width);
        let near = -high.z - extra;
        // A little past the far side, so the box's own far corner is inside the depth range.
        let range = (high.z - low.z) * 1.01 + 0.1 + extra;
        let clip = Mat4::from_scale_rotation_translation(
            Vec3::new(half.x.recip(), half.y.recip(), -range.recip()),
            glam::Quat::IDENTITY,
            Vec3::new(-center.x / half.x, -center.y / half.y, -near / range),
        ) * light_view;
        let middle = (min + max) * 0.5;
        result.cascades[0] = Cascade {
            clip,
            // The shader samples a cascade inside its sphere and then inside its clip box.
            sphere: middle.extend(middle.distance(max) * 1.001 + 1e-3),
            texel_size: width / tile,
        };
        result
    }

    /// Fits cascades to the view. Pass the renderer's own settings
    /// ([`Renderer::shadow_settings`](crate::Renderer::shadow_settings)), or leave
    /// [`FrameInputs::shadows`](crate::FrameInputs::shadows) unset and the renderer fits them.
    pub fn fit(
        view_projection: Mat4,
        view: Mat4,
        toward_sun: Vec3,
        settings: ShadowSettings,
    ) -> Self {
        let inverse = view_projection.inverse();
        let light_view = light_view(toward_sun);
        // Clip W at the end of the shadows, which stands in for a far plane at infinity.
        let endless = crate::is_endless(view_projection)
            .then(|| settings.distance * view_projection.row(3).truncate().length());
        let corners: [(Vec3, Vec3); 4] = std::array::from_fn(|i| {
            let x = [-1.0, 1.0][i % 2];
            let y = [-1.0, 1.0][i / 2];
            (
                inverse.project_point3(Vec3::new(x, y, 0.0)),
                match endless {
                    Some(w) => crate::point_at_w(view_projection, glam::Vec2::new(x, y), w),
                    None => inverse.project_point3(Vec3::new(x, y, 1.0)),
                },
            )
        });
        let near = -view.transform_point3(corners[0].0).z;
        let far = -view.transform_point3(corners[0].1).z;
        let end = far.min(settings.distance);
        if !inverse.is_finite() || !(end > near && far > near) {
            return Self::default();
        }
        let mut result = Self::default();
        let mut start = near;
        for (index, cascade) in result.cascades.iter_mut().take(settings.count).enumerate() {
            let stop = if index + 1 == settings.count {
                end
            } else {
                near + (end - near) * settings.split.powi((settings.count - index - 1) as i32)
            };
            let points: [Vec3; 8] = std::array::from_fn(|i| {
                let (a, b) = corners[i % 4];
                let depth = if i < 4 { start } else { stop };
                a.lerp(b, (depth - near) / (far - near))
            });
            // Find the smallest sphere centered on the frustum axis that contains both slice planes.
            let front = points[..4].iter().sum::<Vec3>() * 0.25;
            let back = points[4..].iter().sum::<Vec3>() * 0.25;
            let length = front.distance(back);
            let front_radius2 = front.distance_squared(points[0]);
            let back_radius2 = back.distance_squared(points[4]);
            let fraction = (0.5
                + (back_radius2 - front_radius2) / (2.0 * length * length).max(1e-12))
            .clamp(0.0, 1.0);
            let center = front.lerp(back, fraction);
            let radius = points
                .iter()
                .map(|point| center.distance(*point))
                .fold(0.0, f32::max);
            // Quantize before snapping so inverse-projection noise cannot move the grid.
            let radius = (radius * 4096.0).ceil().max(1.0) / 4096.0;
            let radius = radius * settings.tile() as f32 / (settings.tile() - 2) as f32;
            let texel = 2.0 * radius / settings.tile() as f32;
            let local = light_view.transform_point3(center);
            let x = (local.x / texel).round() * texel;
            let y = (local.y / texel).round() * texel;
            let extra = caster_margin(2.0 * radius);
            let light_near = -local.z - radius - extra;
            let range = 2.0 * radius + extra;
            let clip = Mat4::from_scale_rotation_translation(
                Vec3::new(radius.recip(), radius.recip(), -range.recip()),
                glam::Quat::IDENTITY,
                Vec3::new(-x / radius, -y / radius, -light_near / range),
            ) * light_view;
            *cascade = Cascade {
                clip,
                sphere: center.extend(radius),
                texel_size: texel,
            };
            // Include receivers on both sides of the split in the next map.
            start = (stop - radius * settings.blend).max(near);
        }
        result
    }
}

/// The bounds across the light of what a view shows of a box: the corners of the box's faces
/// clipped to the view, and those of the view's faces clipped to the box. `None` if the view
/// shows nothing of it or cannot be inverted.
fn box_in_view(min: Vec3, max: Vec3, view: Mat4, light_view: Mat4) -> Option<[glam::Vec2; 2]> {
    let inverse = view.inverse();
    if !inverse.is_finite() {
        return None;
    }
    let sides = [
        Vec3::X.extend(-min.x),
        Vec3::NEG_X.extend(max.x),
        Vec3::Y.extend(-min.y),
        Vec3::NEG_Y.extend(max.y),
        Vec3::Z.extend(-min.z),
        Vec3::NEG_Z.extend(max.z),
    ];
    // Bits 0, 1 and 2 of a corner are its X, Y and Z side. Each row walks around one face.
    const FACES: [[usize; 4]; 6] = [
        [0, 2, 6, 4],
        [1, 3, 7, 5],
        [0, 1, 5, 4],
        [2, 3, 7, 6],
        [0, 1, 3, 2],
        [4, 5, 7, 6],
    ];
    let corner = |i: usize| Vec3::new((i & 1) as f32, (i >> 1 & 1) as f32, (i >> 2) as f32);
    let of_box: [Vec3; 8] = std::array::from_fn(|i| min + (max - min) * corner(i));
    // Close an infinite view one metre beyond both the box and the near plane.
    let far = crate::is_endless(view).then(|| {
        let w = view.row(3);
        let last = Vec3::select(w.truncate().cmpge(Vec3::ZERO), max, min);
        let near = w.w - view.row(2).w;
        w.dot(last.extend(1.0)).max(near) + w.truncate().length()
    });
    let of_view: [Vec3; 8] = std::array::from_fn(|i| {
        let at = corner(i);
        if let Some(w) = far.filter(|_| i >= 4) {
            return crate::point_at_w(view, at.truncate() * 2.0 - glam::Vec2::ONE, w);
        }
        inverse.project_point3(Vec3::new(at.x * 2.0 - 1.0, at.y * 2.0 - 1.0, at.z))
    });
    if !of_view.iter().all(|point| point.is_finite()) {
        return None;
    }
    let mut low = glam::Vec2::INFINITY;
    let mut high = glam::Vec2::NEG_INFINITY;
    for (corners, planes) in [(of_box, frustum(view)), (of_view, sides)] {
        for face in FACES {
            let (points, count) = clip_face(face.map(|i| corners[i]), planes);
            for point in &points[..count] {
                let across = light_view.transform_point3(*point).truncate();
                low = low.min(across);
                high = high.max(across);
            }
        }
    }
    (low.is_finite() && high.is_finite()).then_some([low, high])
}

/// The part of a face on the inner side of every plane. Each plane adds at most one corner.
fn clip_face(face: [Vec3; 4], planes: [Vec4; 6]) -> ([Vec3; 10], usize) {
    let mut points = [Vec3::ZERO; 10];
    points[..4].copy_from_slice(&face);
    let mut count = 4;
    for plane in planes {
        let from = points;
        let before = std::mem::take(&mut count);
        for i in 0..before {
            let (a, b) = (from[i], from[(i + 1) % before]);
            let (da, db) = (plane.dot(a.extend(1.0)), plane.dot(b.extend(1.0)));
            // Rounding on a face that only touches a plane could add more than one corner.
            if da >= 0.0 && count < points.len() {
                points[count] = a;
                count += 1;
            }
            if (da >= 0.0) != (db >= 0.0) && count < points.len() {
                points[count] = a.lerp(b, da / (da - db));
                count += 1;
            }
        }
    }
    (points, count)
}

/// World to the light's space: X and Y across the light, Z towards the sun.
fn light_view(toward_sun: Vec3) -> Mat4 {
    let light = toward_sun.try_normalize().unwrap_or(Vec3::Y);
    let up = if light.y.abs() > 0.98 {
        Vec3::Z
    } else {
        Vec3::Y
    };
    let right = up.cross(light).normalize();
    Mat4::from_rows(
        right.extend(0.0),
        light.cross(right).extend(0.0),
        light.extend(0.0),
        Vec4::W,
    )
}

fn bounded_array<'de, D, T, const N: usize>(deserializer: D) -> Result<[T; N], D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de> + Default,
{
    let values = Vec::<T>::deserialize(deserializer)?;
    if values.len() > N {
        return Err(D::Error::invalid_length(
            values.len(),
            &"an array within the renderer limit",
        ));
    }
    let mut values = values.into_iter();
    Ok(std::array::from_fn(|_| values.next().unwrap_or_default()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A shadow sample's place in the tile, as the shader finds it: `None` where the
    /// shader leaves the point lit.
    fn sampled(frame: &ShadowFrame, world: Vec3) -> Option<Vec3> {
        let cascade = frame.cascades[0];
        let inside = world.distance(cascade.sphere.truncate()) < cascade.sphere.w;
        let clip = cascade.clip.project_point3(world);
        (inside && clip.x.abs() <= 1.0 && clip.y.abs() <= 1.0 && (0.0..=1.0).contains(&clip.z))
            .then_some(clip)
    }

    #[test]
    fn a_box_fit_covers_the_box_from_any_camera_and_wastes_little_of_the_map() {
        let (min, max) = (Vec3::new(-14.0, -1.0, -40.0), Vec3::new(14.0, 6.0, 8.0));
        let sun = Vec3::new(0.4, 0.8, 0.3);
        let settings = ShadowSettings {
            atlas_size: 2048,
            world_box: Some([min, max]),
            ..ShadowSettings::for_preset(Preset::High)
        }
        .clamped(Preset::High, 8192);
        // The whole atlas is one tile, and nothing fades with distance from the eye.
        assert_eq!((settings.count, settings.tile()), (1, 2048));
        assert_eq!(settings.shader_parameters()[2..], [0.0, 0.0]);

        let frame = ShadowFrame::fit_box(max, min, sun, settings);
        assert_eq!(frame.count(), 1);
        let mut low = Vec3::splat(f32::INFINITY);
        let mut high = Vec3::splat(f32::NEG_INFINITY);
        for corner in 0..8 {
            let at = Vec3::select(
                glam::BVec3::new(corner & 1 == 0, corner & 2 == 0, corner & 4 == 0),
                min,
                max,
            );
            let clip = sampled(&frame, at).unwrap_or_else(|| panic!("{at} is left lit"));
            low = low.min(clip);
            high = high.max(clip);
        }
        // The box reaches the tile's edges both ways, less the two-texel margin.
        let margin = 1.0 - 2046.0 / 2048.0;
        for extent in [low.x, low.y, -high.x, -high.y] {
            assert!((extent + 1.0 - margin).abs() < 1e-4, "{low} to {high}");
        }
        // The box ends just short of the far plane; a caster 10 m sunward of it is in range.
        assert!((0.98..1.0).contains(&high.z), "{high}");
        let above = frame.cascades[0]
            .clip
            .project_point3(Vec3::new(0.0, 6.0, 0.0) + sun.normalize() * 10.0);
        assert!((0.0..1.0).contains(&above.z));
        // A point outside the box is not shadowed by a stray sample.
        assert_eq!(sampled(&frame, Vec3::new(60.0, 0.0, 0.0)), None);
        // No texel is wider than the box's longest side spread over the tile.
        let texel = frame.cascades[0].texel_size;
        assert!(texel > 0.0 && texel < 56.0 / 2046.0, "{texel}");
    }

    #[test]
    fn a_box_fit_in_view_is_finer_and_covers_what_the_camera_sees() {
        use glam::camera::rh;
        let (min, max) = (Vec3::new(-2.0, -2.0, -2.0), Vec3::new(62.0, 4.0, 47.0));
        let sun = Vec3::new(-0.62, 0.62, 0.48);
        let settings = ShadowSettings {
            world_box: Some([min, max]),
            ..ShadowSettings::for_preset(Preset::Medium)
        };
        let whole = ShadowFrame::fit_box(min, max, sun, settings).cascades[0];
        let fit = |focus: Vec3, half: f32| {
            let eye = focus + Vec3::new(1.0, 1.2, 1.0).normalize() * 40.0;
            let view = rh::view::look_at_mat4(eye, focus, Vec3::Y);
            let side = half * 1.6;
            let projection = rh::proj::directx::orthographic(-side, side, -half, half, 0.1, 120.0);
            let view = projection * view;
            (
                view,
                ShadowFrame::fit_box_in_view(min, max, sun, settings, view),
            )
        };
        let (view, close) = fit(Vec3::new(30.0, 0.0, 20.0), 6.0);
        assert!(close.cascades[0].texel_size < 0.6 * whole.texel_size);
        let mut seen = 0;
        for x in -2..=62 {
            for z in -2..=47 {
                let at = Vec3::new(x as f32, 0.0, z as f32);
                let clip = view.project_point3(at);
                if clip.x.abs() < 1.0 && clip.y.abs() < 1.0 {
                    seen += 1;
                    assert!(sampled(&close, at).is_some(), "{at} is left lit");
                }
            }
        }
        assert!(seen > 20);
        // A view of everything, and one of nothing, get the whole box.
        for (focus, half) in [
            (Vec3::new(30.0, 0.0, 22.0), 60.0),
            (Vec3::splat(900.0), 6.0),
        ] {
            assert_eq!(fit(focus, half).1.cascades[0].clip, whole.clip);
        }
    }

    #[test]
    fn a_thin_slab_keeps_its_shadow_in_a_small_box() {
        let min = Vec3::new(-0.475, 0.0, -0.475);
        let max = Vec3::new(0.475, 0.001, 0.475);
        let settings = ShadowSettings {
            world_box: Some([min, max]),
            ..ShadowSettings::for_preset(Preset::High)
        }
        .clamped(Preset::High, 2048);
        let frame = ShadowFrame::fit_box(min, max, Vec3::Y, settings);
        // With the sun overhead only the soft filter's depth bias moves the slab.
        let bias = settings.depth_bias * 2.5 * frame.cascades[0].texel_size;
        let floor = sampled(&frame, Vec3::ZERO).unwrap().z;
        let slab = sampled(&frame, Vec3::Y * (0.0005 - bias)).unwrap().z;
        // Leave several depth steps for raster bias and rounding at the far end of the map.
        assert!(floor.to_bits() >= slab.to_bits() + 8, "{floor} {slab}");
    }

    #[test]
    fn a_wide_roof_lies_inside_the_depth_range() {
        use glam::camera::rh;
        // One quad, 200 m wide, 10 m above the ground, with the sun 30 degrees high. A corner
        // before the range would be moved, and the depth over the camera with it.
        let sun = Vec3::new(0.75_f32.sqrt(), 0.5, 0.0);
        let eye = Vec3::new(0.0, 2.0, 0.0);
        let view = rh::view::look_at_mat4(eye, eye + Vec3::NEG_Z, Vec3::Y);
        for preset in [Preset::High, Preset::Medium, Preset::Mobile] {
            let settings = ShadowSettings::for_preset(preset);
            let camera = rh::proj::directx::perspective(1.0, 1.6, 0.1, 200.0) * view;
            let seen = ShadowFrame::fit(camera, view, sun, settings);
            let (low, high) = (Vec3::new(-20.0, 0.0, -20.0), Vec3::new(20.0, 3.0, 20.0));
            let boxed = ShadowFrame::fit_box(low, high, sun, settings);
            assert_eq!(seen.count(), settings.count);
            for cascade in seen.cascades[..settings.count]
                .iter()
                .chain([&boxed.cascades[0]])
            {
                for (x, z) in [
                    (-100.0, -100.0),
                    (100.0, -100.0),
                    (100.0, 100.0),
                    (-100.0, 100.0),
                ] {
                    let corner = cascade.clip.project_point3(Vec3::new(x, 10.0, z));
                    assert!(corner.z >= 0.0, "{preset:?} {corner}");
                }
            }
        }
    }

    #[test]
    fn a_box_with_no_size_falls_back_to_the_view_fit() {
        let flat = ShadowSettings {
            world_box: Some([Vec3::ONE, Vec3::ONE]),
            count: 2,
            ..ShadowSettings::for_preset(Preset::High)
        }
        .clamped(Preset::High, 8192);
        assert_eq!((flat.world_box, flat.count), (None, 2));
        assert!(flat.shader_parameters()[2] > 0.0);
        let unset = ShadowSettings::for_preset(Preset::High);
        assert_eq!(
            ShadowFrame::fit_box(Vec3::ONE, Vec3::ONE, Vec3::Y, unset).count(),
            0
        );
        assert_eq!(
            ShadowFrame::fit_box(Vec3::NAN, Vec3::ONE, Vec3::Y, unset).count(),
            0
        );
    }

    #[test]
    fn atlas_is_one_row_of_cascade_tiles() {
        assert_eq!(
            ShadowSettings::for_preset(Preset::High).atlas_extent(),
            [2048, 1024]
        );
        assert_eq!(
            ShadowSettings::for_preset(Preset::Medium).atlas_extent(),
            [1024, 1024]
        );
        let mobile = ShadowSettings::for_preset(Preset::Mobile);
        assert_eq!(mobile.atlas_extent(), [512, 512]);
        assert_eq!(
            (mobile.count, mobile.distance, mobile.soft),
            (1, 20.0, false)
        );
    }

    #[test]
    fn four_slices_cover_the_frustum_and_overlap_at_each_split() {
        let settings = ShadowSettings {
            count: usize::MAX,
            atlas_size: 4097,
            blend: 0.2,
            split: 0.5,
            distance: 32.1,
            ..ShadowSettings::for_preset(Preset::High)
        }
        .clamped(Preset::High, 4096);
        assert_eq!((settings.count, settings.tile()), (4, 1024));
        let projection = glam::camera::rh::proj::directx::perspective(0.8, 1.5, 0.1, 64.0);
        let fit = ShadowFrame::fit(projection, Mat4::IDENTITY, Vec3::Y, settings);
        assert_eq!(fit.count(), 4);
        for (i, cascade) in fit.cascades.iter().enumerate() {
            let depth = 0.1 + (4 << i) as f32;
            let corner = Vec3::new(1.5 * 0.4_f32.tan(), 0.4_f32.tan(), -1.) * depth;
            let r2 = |c: Cascade| corner.distance_squared(c.sphere.truncate()) / c.sphere.w.powi(2);
            assert!((settings.filter_parameters()[0]..1.).contains(&r2(*cascade)));
            if i < 3 {
                assert!(r2(fit.cascades[i + 1]) < 1.);
            }
            let clip = cascade.clip.project_point3(corner);
            assert!(clip.truncate().abs().max_element() <= 1. && (0.0..=1.0).contains(&clip.z));
        }
    }

    #[test]
    fn snapped_projection_stays_fixed_for_sub_texel_translation() {
        let settings = ShadowSettings::for_preset(Preset::High);
        let projection = glam::camera::rh::proj::directx::orthographic(-2., 2., -2., 2., 0.1, 60.);
        let fit = |x| {
            let view = Mat4::from_translation(Vec3::X * x);
            ShadowFrame::fit(projection * view, view, Vec3::Y, settings).cascades[0]
        };
        let a = fit(0.);
        assert_eq!(a.clip, fit(a.texel_size * 0.4).clip);
        let step = (fit(a.texel_size * 0.6).clip.w_axis.x - a.clip.w_axis.x).abs();
        assert!((step - 2. / settings.tile() as f32).abs() < 1e-6);
    }

    #[test]
    fn a_combined_matrix_casts_the_shadows_of_the_two_it_was_made_of() {
        use glam::camera::rh;
        let settings = ShadowSettings::for_preset(Preset::High);
        let sun = Vec3::new(0.4, 0.8, 0.3);
        let projection = rh::proj::directx::perspective(1.0, 1.6, 0.1, 100.0);
        for ahead in [Vec3::X, Vec3::NEG_X, Vec3::Z, Vec3::NEG_Z] {
            let eye = Vec3::new(20.0, 10.0, -30.0);
            let view = rh::view::look_at_mat4(eye, eye + ahead - Vec3::Y * 0.4, Vec3::Y);
            let camera = projection * view;
            let given = ShadowFrame::fit(camera, view, sun, settings);
            let derived = ShadowFrame::fit(
                camera,
                crate::view_or_derived(None, camera, None),
                sun,
                settings,
            );
            assert_eq!((given.count(), derived.count()), (2, 2), "{ahead}");
            for (a, b) in given.cascades.iter().zip(&derived.cascades).take(2) {
                assert!(
                    a.sphere.distance(b.sphere) < 0.01,
                    "{ahead}: {} {}",
                    a.sphere,
                    b.sphere
                );
            }
        }
    }

    /// `ShadowFrame::fit` before it knew views without a far plane.
    fn fit_with_a_far_plane(
        view_projection: Mat4,
        view: Mat4,
        toward_sun: Vec3,
        settings: ShadowSettings,
    ) -> ShadowFrame {
        let inverse = view_projection.inverse();
        let light_view = light_view(toward_sun);
        let corners: [(Vec3, Vec3); 4] = std::array::from_fn(|i| {
            let x = [-1.0, 1.0][i % 2];
            let y = [-1.0, 1.0][i / 2];
            (
                inverse.project_point3(Vec3::new(x, y, 0.0)),
                inverse.project_point3(Vec3::new(x, y, 1.0)),
            )
        });
        let near = -view.transform_point3(corners[0].0).z;
        let far = -view.transform_point3(corners[0].1).z;
        let end = far.min(settings.distance);
        if !inverse.is_finite() || !(end > near && far > near) {
            return ShadowFrame::default();
        }
        let mut result = ShadowFrame::default();
        let mut start = near;
        for (index, cascade) in result.cascades.iter_mut().take(settings.count).enumerate() {
            let stop = if index + 1 == settings.count {
                end
            } else {
                near + (end - near) * settings.split.powi((settings.count - index - 1) as i32)
            };
            let points: [Vec3; 8] = std::array::from_fn(|i| {
                let (a, b) = corners[i % 4];
                let depth = if i < 4 { start } else { stop };
                a.lerp(b, (depth - near) / (far - near))
            });
            // Find the smallest sphere centered on the frustum axis that contains both slice planes.
            let front = points[..4].iter().sum::<Vec3>() * 0.25;
            let back = points[4..].iter().sum::<Vec3>() * 0.25;
            let length = front.distance(back);
            let front_radius2 = front.distance_squared(points[0]);
            let back_radius2 = back.distance_squared(points[4]);
            let fraction = (0.5
                + (back_radius2 - front_radius2) / (2.0 * length * length).max(1e-12))
            .clamp(0.0, 1.0);
            let center = front.lerp(back, fraction);
            let radius = points
                .iter()
                .map(|point| center.distance(*point))
                .fold(0.0, f32::max);
            // Quantize before snapping so inverse-projection noise cannot move the grid.
            let radius = (radius * 4096.0).ceil().max(1.0) / 4096.0;
            let radius = radius * settings.tile() as f32 / (settings.tile() - 2) as f32;
            let texel = 2.0 * radius / settings.tile() as f32;
            let local = light_view.transform_point3(center);
            let x = (local.x / texel).round() * texel;
            let y = (local.y / texel).round() * texel;
            let caster_margin = (24.0 * radius).clamp(12.0, 1000.0);
            let light_near = -local.z - radius - caster_margin;
            let range = 2.0 * radius + caster_margin;
            let clip = Mat4::from_scale_rotation_translation(
                Vec3::new(radius.recip(), radius.recip(), -range.recip()),
                glam::Quat::IDENTITY,
                Vec3::new(-x / radius, -y / radius, -light_near / range),
            ) * light_view;
            *cascade = Cascade {
                clip,
                sphere: center.extend(radius),
                texel_size: texel,
            };
            // Include receivers on both sides of the split in the next map.
            start = (stop - radius * settings.blend).max(near);
        }
        result
    }

    #[test]
    fn a_view_with_a_far_plane_keeps_its_fit_to_the_last_bit() {
        use glam::camera::rh;
        let bits = |frame: ShadowFrame| {
            frame.cascades.map(|cascade| {
                (
                    cascade.clip.to_cols_array().map(f32::to_bits),
                    cascade.sphere.to_array().map(f32::to_bits),
                    cascade.texel_size.to_bits(),
                )
            })
        };
        let mut fitted = 0;
        for i in 0..96 {
            let step = i as f32;
            let preset = [Preset::High, Preset::Medium, Preset::Mobile][i % 3];
            let settings = ShadowSettings {
                count: 1 + i % 4,
                ..ShadowSettings::for_preset(preset)
            }
            .clamped(preset, 8192);
            let eye = Vec3::new(3.0 * step - 100.0, 2.0 + step, 60.0 - step);
            let ahead = Vec3::new((step * 0.7).sin(), -0.1 - step * 0.01, (step * 0.7).cos());
            let view = rh::view::look_at_mat4(eye, eye + ahead, Vec3::Y);
            let far = [15.0, 60.0, 500.0, 2000.0][i / 4 % 4];
            let projection = if i % 2 == 0 {
                rh::proj::directx::perspective(0.4 + step * 0.01, 1.7, 0.1, far)
            } else {
                let half = 2.0 + step;
                rh::proj::directx::orthographic(-half * 1.7, half * 1.7, -half, half, 0.1, far)
            };
            let camera = projection * view;
            let sun = Vec3::new((step * 0.3).cos(), 0.2 + step * 0.02, (step * 0.3).sin());
            let now = ShadowFrame::fit(camera, view, sun, settings);
            let before = fit_with_a_far_plane(camera, view, sun, settings);
            assert_eq!(bits(now), bits(before), "camera {i}");
            fitted += usize::from(now.count() == settings.count);
        }
        assert_eq!(fitted, 96);
    }

    #[test]
    fn a_view_without_a_far_plane_casts_the_shadows_of_a_deep_one() {
        use glam::camera::rh;
        let settings = ShadowSettings::for_preset(Preset::High);
        let sun = Vec3::new(0.4, 0.8, 0.3);
        for i in 0..48 {
            let turn = i as f32 * 0.7;
            let eye = Vec3::new(3.0 * i as f32 - 70.0, 5.0, 40.0 - 2.0 * i as f32);
            let ahead = Vec3::new(turn.sin(), -0.4, turn.cos());
            let view = rh::view::look_at_mat4(eye, eye + ahead, Vec3::Y);
            let endless = rh::proj::directx::perspective_infinite(1.0, 1.6, 0.5) * view;
            let deep = rh::proj::directx::perspective(1.0, 1.6, 0.5, 200.0) * view;
            let endless = ShadowFrame::fit(endless, view, sun, settings);
            let deep = ShadowFrame::fit(deep, view, sun, settings);
            assert_eq!((endless.count(), deep.count()), (2, 2), "{ahead}");
            for (a, b) in endless.cascades.iter().zip(&deep.cascades).take(2) {
                assert!(
                    a.sphere.distance(b.sphere) < 0.05,
                    "{ahead}: {} {}",
                    a.sphere,
                    b.sphere
                );
            }
        }
    }

    #[test]
    fn a_box_fit_in_an_endless_view_covers_the_whole_box() {
        use glam::camera::rh;
        let (min, max) = (Vec3::new(-20.0, 0.0, -20.0), Vec3::new(20.0, 4.0, 20.0));
        let settings = ShadowSettings::for_preset(Preset::Medium);
        let eye = Vec3::new(3.0, 6.0, 9.0);
        let view = rh::view::look_at_mat4(eye, Vec3::ZERO, Vec3::Y);
        let camera = rh::proj::directx::perspective_infinite(0.3, 1.6, 0.1) * view;
        let seen = ShadowFrame::fit_box_in_view(min, max, Vec3::Y, settings, camera);
        let whole = ShadowFrame::fit_box(min, max, Vec3::Y, settings);
        let deep = rh::proj::directx::perspective(0.3, 1.6, 0.1, 64.0) * view;
        let finite = ShadowFrame::fit_box_in_view(min, max, Vec3::Y, settings, deep);
        assert_eq!(seen.cascades[0].clip, finite.cascades[0].clip);
        assert!(seen.cascades[0].texel_size < whole.cascades[0].texel_size);
        assert!(sampled(&seen, Vec3::ZERO).is_some());

        // When the camera looks away, the fallback still covers the whole box.
        let away = rh::view::look_at_mat4(eye, eye + Vec3::Y, Vec3::Z);
        let camera = rh::proj::directx::perspective_infinite(0.3, 1.6, 0.1) * away;
        let seen = ShadowFrame::fit_box_in_view(min, max, Vec3::Y, settings, camera);
        assert_eq!(seen.cascades[0].clip, whole.cascades[0].clip);
    }

    #[test]
    fn an_infinite_view_zooms_into_a_kilometre_box() {
        use glam::camera::rh;
        let (min, max) = (Vec3::new(-500.0, 0.0, -500.0), Vec3::new(500.0, 1.0, 500.0));
        let settings = ShadowSettings::for_preset(Preset::Medium);
        let view = rh::view::look_at_mat4(Vec3::Y * 10.0, Vec3::ZERO, Vec3::Z);
        let vp = rh::proj::directx::perspective_infinite(1.0, 1.0, 0.1) * view;
        let fit = ShadowFrame::fit_box_in_view(min, max, Vec3::Y, settings, vp);
        assert!(fit.cascades[0].texel_size < 0.02);
        for x in [-5.0, 5.0] {
            for z in [-5.0, 5.0] {
                assert!(sampled(&fit, Vec3::new(x, 0.0, z)).is_some());
            }
        }
    }

    #[test]
    fn blend_band_clamps_and_can_be_disabled() {
        for (blend, start) in [(-1., 1.), (2., 0.25), (f32::NAN, 0.88 * 0.88)] {
            let settings = ShadowSettings {
                blend,
                ..ShadowSettings::for_preset(Preset::High)
            }
            .clamped(Preset::High, 4096);
            assert!((settings.filter_parameters()[0] - start).abs() < 1e-6);
        }
    }

    #[test]
    fn blocker_search_and_contacts_are_opt_in_on_every_preset() {
        for preset in [Preset::High, Preset::Medium, Preset::Mobile] {
            let settings = ShadowSettings::for_preset(preset);
            assert_eq!((settings.sun_radius, settings.contact_length), (0.0, 0.0));
        }
        assert_eq!(ShadowSettings::for_preset(Preset::High).count, 2);
    }

    #[test]
    fn filter_selection_respects_backend_and_low_budget() {
        let mut settings = ShadowSettings {
            sun_radius: 1.0,
            contact_length: 10.0,
            ..ShadowSettings::for_preset(Preset::High)
        }
        .clamped(Preset::High, 4096);
        settings.select_filter(Preset::High, false);
        assert_eq!((settings.sun_radius, settings.contact_length), (0.25, 1.0));
        for (preset, gl) in [(Preset::Medium, true), (Preset::Mobile, false)] {
            let mut fallback = settings;
            fallback.select_filter(preset, gl);
            assert_eq!((fallback.sun_radius, fallback.contact_length), (0.0, 0.0));
        }
        let medium = ShadowSettings::for_preset(Preset::Medium);
        assert!(medium.soft && medium.sun_radius == 0.0);
        settings.soft = false;
        settings.select_filter(Preset::High, false);
        assert_eq!(settings.sun_radius, 0.0);
    }
}

// What a scene has room for before it grows. A view draws up to 32 of them.
pub(crate) const CANDIDATES: usize = 256;

/// A light's place in a view's order.
#[derive(Clone, Copy, Default)]
pub(crate) struct Ranked {
    /// Index in the scene's lights.
    pub index: usize,
    /// What the order goes by: `weight`, raised for a light that holds shadow tiles.
    priority: f32,
    /// What the view shows of the light, zero if nothing.
    weight: f32,
}

/// The start of a view's order: every light it may draw, and the first one left out.
pub(crate) struct Ranking {
    lights: [Ranked; 33],
    len: usize,
}

impl std::ops::Deref for Ranking {
    type Target = [Ranked];

    fn deref(&self) -> &[Ranked] {
        &self.lights[..self.len]
    }
}

pub(crate) fn rank_lights(
    scene: &crate::Scene,
    camera: Option<Mat4>,
    owners: &[Option<(u64, usize)>],
) -> Ranking {
    // Keep an incumbent through small intensity oscillations. Only spheres
    // intersecting the camera frustum can illuminate a visible receiver.
    let view = camera.map(|camera| (camera, frustum(camera)));
    // Rank the candidates before truncating to the preset. Otherwise
    // two near-tied lights can evict one another at the last list slot.
    let mut ranking = Ranking {
        lights: std::array::from_fn(|_| Default::default()),
        len: 0,
    };

    for (i, l) in scene.lights.iter().enumerate() {
        let resident = scene.shadow_ids[i].is_some_and(|id| owners.contains(&Some((id, 0))));
        let weight = if let Some((camera, planes)) = &view
            && planes
                .iter()
                .all(|p| p.dot(l.position.extend(1.)) >= -l.radius)
        {
            l.intensity * light_weight(l, planes, *camera)
        } else {
            0.
        };
        let priority = if resident { weight } else { weight / 1.1 };
        // Ties (and previews that fit every light) keep the old scene order:
        // brighter first, then smaller shadow ID, then submission order.
        let place = ranking.partition_point(|other| {
            let intensity = scene.lights[other.index].intensity;
            other.priority > priority
                || other.priority == priority
                    && (intensity > l.intensity
                        || intensity == l.intensity
                            && scene.shadow_ids[other.index] <= scene.shadow_ids[i])
        });
        if place < ranking.lights.len() {
            ranking.len = (ranking.len + 1).min(ranking.lights.len());
            let end = ranking.len;
            ranking.lights[place..end].rotate_right(1);
            ranking.lights[place] = Ranked {
                index: i,
                priority,
                weight,
            };
        }
    }
    ranking
}

/// How strongly each of the first `limit` lights shines, from 0 to 1. The last quarter of the
/// places fades towards the first light left out, so a light that takes a place or loses it
/// does so dark. Nothing fades when every light the view shows has a place, nor among lights
/// that rank exactly the same.
pub(crate) fn light_strengths(ranking: &[Ranked], limit: usize) -> [f32; 32] {
    let mut strengths = [1.; 32];
    let limit = limit.min(32);
    let (Some(out), true) = (ranking.get(limit), limit > 1) else {
        return strengths;
    };
    let cut = out.weight;
    let full = (1.25 * cut).min(ranking[limit - 1 - (limit / 4).max(1)].weight);
    if cut > 0. && full > cut {
        for (strength, light) in strengths.iter_mut().zip(&ranking[..limit]) {
            *strength = ((light.weight - cut) / (full - cut)).clamp(0., 1.);
        }
    }
    strengths
}

/// How much of a light a view shows, from 0 to 1: the share of the picture its sphere covers,
/// less as it leaves the view, and down to half between the middle of the picture and its edge.
/// So among equal lights, the ones that swap do it near the edge.
fn light_weight(light: &crate::PointLight, planes: &[Vec4; 6], camera: Mat4) -> f32 {
    let at = light.position.extend(1.);
    let inside = planes
        .iter()
        .map(|plane| (plane.dot(at) + light.radius) / light.radius)
        .fold(1., f32::min);
    let clip = camera * at;
    // The radius in half pictures. In an orthographic view W is one, and distance changes nothing.
    let across = camera
        .row(0)
        .truncate()
        .length()
        .max(camera.row(1).truncate().length());
    let size = (light.radius * across / clip.w.max(1e-6)).min(1.);
    let from_middle = if clip.w > 1e-6 {
        (clip.x.abs().max(clip.y.abs()) / clip.w).min(1.)
    } else {
        1.
    };
    inside.max(0.) * size * size * (1. - 0.5 * from_middle)
}

/// What a shadow tile shows, as 128 bits. Equal marks mean equal contents.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Mark([u64; 2]);

impl Default for Mark {
    fn default() -> Self {
        Self([0x243f_6a88_85a3_08d3, 0x1319_8a2e_0370_7344])
    }
}

impl std::hash::Hasher for Mark {
    fn finish(&self) -> u64 {
        self.0[0]
    }
    fn write(&mut self, bytes: &[u8]) {
        for part in bytes.chunks(8) {
            let mut word = [0; 8];
            word[..part.len()].copy_from_slice(part);
            self.write_u64(u64::from_le_bytes(word));
        }
    }
    fn write_u64(&mut self, word: u64) {
        let [a, b] = &mut self.0;
        *a = (*a ^ word).wrapping_mul(0x9e37_79b9_7f4a_7c15);
        *a ^= *a >> 32;
        *b = (b.rotate_left(23) ^ word).wrapping_mul(0xc2b2_ae3d_27d4_eb4f);
        *b ^= *b >> 29;
    }
}

impl Mark {
    /// Adds a caster. The order does not count: it changes with the camera, the depth does not.
    pub fn with(self, caster: Self) -> Self {
        Self(std::array::from_fn(|i| self.0[i].wrapping_add(caster.0[i])))
    }
}

/// Four columns, at most three rows. Reserve all six faces together so a
/// point never exposes half an update.
pub(crate) struct LocalAtlas {
    pub tile: u32,
    pub budget: usize,
    pub owners: [Option<(u64, usize)>; 12],
    pub clips: [Mat4; 12],
    /// Shadow tiles by index in the scene's lights.
    pub slots: Vec<u32>,
    pub selected: [usize; 32],
    /// See [`light_strengths`], in the order of `selected`.
    pub strengths: [f32; 32],
}
impl LocalAtlas {
    /// Sets tile size and light budget by tier, disabling local shadow tiles on GL and Mobile.
    pub fn new(preset: Preset, gl: bool) -> Self {
        let (tile, budget) = match (preset, gl) {
            (_, true) | (Preset::Mobile, _) => (0, 0),
            (Preset::Medium, false) => (256, 6),
            (Preset::High, false) => (512, 12),
        };
        Self {
            tile,
            budget,
            owners: [None; 12],
            clips: [Mat4::IDENTITY; 12],
            slots: vec![0; CANDIDATES],
            selected: std::array::from_fn(|i| i),
            strengths: [1.; 32],
        }
    }
    /// Atlas width and height in pixels, at least one pixel per axis even when disabled.
    pub fn extent(&self) -> [u32; 2] {
        [
            (4 * self.tile).max(1),
            (self.tile * (self.budget as u32).div_ceil(4)).max(1),
        ]
    }
    /// Ranks visible lights and assigns shadow tiles while favouring previous owners.
    pub fn update(&mut self, scene: &crate::Scene, limit: usize, camera: Mat4) {
        use glam::camera::rh;
        self.slots.fill(0);
        if self.slots.len() < scene.lights.len() {
            self.slots.resize(scene.lights.len(), 0);
        }
        // Even without shadow tiles, surfaces and particles need visible lights first.
        let mut chosen = [None; 12];
        let mut count = 0;
        let ranking = rank_lights(scene, Some(camera), &self.owners);
        self.strengths = light_strengths(&ranking, limit);
        for (dst, light) in ranking.iter().take(limit).enumerate() {
            let i = light.index;
            self.selected[dst] = i;
            let Some(id) = scene.shadow_ids[i] else {
                continue;
            };
            if light.priority == 0. {
                continue;
            }
            let faces = if scene.cones[i] == [0.; 4] || scene.cones[i][3] < 0.01 {
                6
            } else {
                1
            };
            if count + faces > self.budget
                || chosen[..count]
                    .iter()
                    .flatten()
                    .any(|&(_, key, _)| key == id)
            {
                continue;
            }
            for face in 0..faces {
                chosen[count] = Some((i, id, face));
                count += 1;
            }
        }
        for owner in &mut self.owners {
            if !chosen
                .iter()
                .flatten()
                .any(|&(_, id, f)| *owner == Some((id, f)))
            {
                *owner = None
            }
        }
        for &(i, id, f) in chosen.iter().flatten() {
            let key = Some((id, f));
            let slot = self
                .owners
                .iter()
                .position(|&v| v == key)
                .or_else(|| self.owners.iter().position(Option::is_none))
                .unwrap();
            self.owners[slot] = key;
            // Six one-based nibbles fit exactly into the unused float channel.
            self.slots[i] |= (slot as u32 + 1) << (4 * f);
            let light = scene.lights[i];
            let cone = scene.cones[i];
            let (axis, angle) = if cone[3] < 0.01 {
                (
                    [
                        Vec3::X,
                        Vec3::NEG_X,
                        Vec3::Y,
                        Vec3::NEG_Y,
                        Vec3::Z,
                        Vec3::NEG_Z,
                    ][f],
                    std::f32::consts::FRAC_PI_2,
                )
            } else {
                (Vec3::from_slice(&cone), 2. * cone[3].acos().max(0.005))
            };
            let up = if axis.y.abs() > 0.99 {
                Vec3::Z
            } else {
                Vec3::Y
            };
            let projection =
                rh::proj::directx::perspective(angle, 1., light.radius * 0.002, light.radius);
            self.clips[slot] = projection
                * rh::view::look_at_mat4(Vec3::ZERO, axis, up)
                * Mat4::from_translation(-light.position);
        }
    }
}

#[cfg(test)]
mod local_tests {
    use super::*;
    use crate::{PointLight, Scene};
    #[test]
    fn marks_count_casters_in_any_order() {
        use std::hash::Hasher;
        let caster = |x: f32| {
            let mut mark = Mark::default();
            mark.write(bytemuck::bytes_of(&[x, 0., 0.]));
            mark
        };
        let of =
            |places: &[f32]| (places.iter()).fold(Mark::default(), |mark, &x| mark.with(caster(x)));
        assert_eq!(of(&[1., 2., 3.]), of(&[3., 1., 2.]));
        for other in [
            &[1., 2.][..],
            &[1., 2., 4.],
            &[1., 2., 3., 3.],
            &[2., 2., 2.],
        ] {
            assert_ne!(of(&[1., 2., 3.]), of(other), "{other:?}");
        }
    }
    fn lamp(x: f32) -> PointLight {
        PointLight {
            position: Vec3::X * x,
            radius: 4.,
            color: [1.; 3],
            intensity: 1.,
        }
    }
    #[test]
    fn views_rank_many_lights_and_break_ties_stably() {
        let mut scene = Scene::default();
        for i in 1..=1024 {
            scene.light(PointLight {
                intensity: i as f32,
                ..lamp(100.)
            });
        }
        let ranked = rank_lights(&scene, Some(Mat4::IDENTITY), &[]);
        assert_eq!((ranked[0].index, ranked[32].index), (0, 32));

        scene.clear();
        scene.shadowed_point_light(9, lamp(0.));
        scene.light(lamp(0.));
        scene.shadowed_point_light(2, lamp(0.));
        scene.light(lamp(0.));
        scene.light(PointLight {
            intensity: 2.,
            ..lamp(1.)
        });
        for camera in [None, Some(Mat4::IDENTITY)] {
            let ranked = rank_lights(&scene, camera, &[]);
            assert_eq!(
                ranked.iter().map(|l| l.index).collect::<Vec<_>>(),
                [0, 1, 2, 3, 4]
            );
        }
    }
    #[test]
    fn crossing_points_keep_all_faces() {
        let mut scene = Scene::default();
        let mut atlas = LocalAtlas::new(Preset::High, false);
        scene.shadowed_point_light(1, lamp(-1.));
        scene.shadowed_point_light(2, lamp(1.));
        atlas.update(&scene, 32, Mat4::IDENTITY);
        let first = atlas.slots[0];
        assert_eq!(first, 0x654321);
        let owners = atlas.owners;
        scene.clear();
        scene.shadowed_point_light(
            2,
            PointLight {
                intensity: 2.,
                ..lamp(-1.)
            },
        );
        scene.shadowed_point_light(1, lamp(1.));
        atlas.update(&scene, 32, Mat4::IDENTITY);
        assert_eq!(atlas.owners, owners);
        assert_eq!(atlas.slots[1], first);
        for (i, axis) in [
            Vec3::X,
            Vec3::NEG_X,
            Vec3::Y,
            Vec3::NEG_Y,
            Vec3::Z,
            Vec3::NEG_Z,
        ]
        .into_iter()
        .enumerate()
        {
            let p = atlas.clips[i].project_point3(Vec3::X + axis);
            assert!(p.truncate().length() < 1e-5 && (0.0..1.).contains(&p.z));
        }
    }
    #[test]
    fn equal_lamps_are_chosen_for_the_view() {
        use glam::camera::rh;
        let mut scene = Scene::default();
        for i in 0..200 {
            scene.light(lamp(i as f32));
        }
        // The camera stands beside the lamp at 150, and later close to the one at 120.
        for middle in [150., 120.] {
            let eye = Vec3::new(middle, 0., 6.);
            let view = rh::view::look_at_mat4(eye, Vec3::X * middle, Vec3::Y);
            let camera = rh::proj::directx::perspective(1., 1., 0.1, 100.) * view;
            let mut atlas = LocalAtlas::new(Preset::Mobile, false);
            atlas.update(&scene, 4, camera);
            for &at in &atlas.selected[..4] {
                assert!((scene.lights[at].position.x - middle).abs() <= 2.);
            }
        }
    }
    #[test]
    fn bright_lights_out_of_view_leave_visible_ones_alone() {
        let mut scene = Scene::default();
        scene.shadowed_spot_light(7, lamp(0.), Vec3::X, 0.4);
        // More than the scene has room for at first, all brighter and none of them in the view.
        for i in 0..2 * CANDIDATES {
            scene.light(PointLight {
                intensity: 50.,
                ..lamp(100. + i as f32)
            });
        }
        let mut atlas = LocalAtlas::new(Preset::High, false);
        atlas.update(&scene, 32, Mat4::IDENTITY);
        let at = atlas.selected[0];
        assert_eq!(scene.lights[at], lamp(0.));
        assert_eq!(scene.cones[at][0], 1.);
        assert_eq!((atlas.strengths[0], atlas.slots[at]), (1., 1));
    }
    #[test]
    fn a_light_takes_or_loses_its_place_dark() {
        // An orthographic view moves along a row of lamps with room for eight.
        let mut scene = Scene::default();
        for i in 0..200 {
            scene.light(lamp(i as f32));
        }
        let mut atlas = LocalAtlas::new(Preset::Medium, false);
        let mut before = [0f32; 200];
        for step in 0..400 {
            let middle = 50.013 + step as f32 * 0.01;
            let camera = Mat4::from_scale(Vec3::new(0.1, 0.1, 0.01))
                * Mat4::from_translation(Vec3::new(-middle, 0., 50.));
            atlas.update(&scene, 8, camera);
            let mut now = [0f32; 200];
            for (&at, &strength) in atlas.selected[..8].iter().zip(&atlas.strengths) {
                now[scene.lights[at].position.x as usize] = strength;
            }
            if step > 0 {
                for (a, b) in before.iter().zip(&now) {
                    assert!((a - b).abs() < 0.2, "a lamp jumped from {a} to {b}");
                }
            }
            assert!(now.iter().filter(|&&strength| strength == 1.).count() >= 6);
            before = now;
        }
    }
    #[test]
    fn a_large_fire_outranks_a_small_bright_spark() {
        let mut scene = Scene::default();
        let fire = |x: f32, intensity: f32, radius: f32| PointLight {
            intensity,
            radius,
            ..lamp(x)
        };
        scene.light(fire(5., 26., 5.));
        scene.light(fire(-5., 20., 9.));
        let camera = Mat4::from_scale(Vec3::new(0.05, 0.05, 0.01));
        let mut atlas = LocalAtlas::new(Preset::Mobile, false);
        atlas.update(&scene, 1, camera);
        assert_eq!(scene.lights[atlas.selected[0]].radius, 9.);
    }
    #[test]
    fn eviction_preserves_other_tiles() {
        let mut atlas = LocalAtlas::new(Preset::Medium, false);
        for start in [1, 0] {
            let mut scene = Scene::default();
            for id in (start..8).rev() {
                scene.shadowed_spot_light(
                    id,
                    PointLight {
                        intensity: if id == 0 { 2. } else { 1. },
                        ..lamp(0.)
                    },
                    -Vec3::Y,
                    0.6,
                );
            }
            atlas.update(&scene, 32, Mat4::IDENTITY);
            assert_eq!(atlas.owners[5], Some((if start == 1 { 6 } else { 0 }, 0)));
            for (i, &owner) in atlas.owners.iter().take(5).enumerate() {
                assert_eq!(owner, Some((i as u64 + 1, 0)))
            }
            assert_eq!(atlas.owners.iter().flatten().count(), 6);
        }
    }
    #[test]
    fn near_ties_and_offscreen_lights_do_not_displace_the_resident() {
        let mut atlas = LocalAtlas::new(Preset::Medium, false);
        for intensity in [0.95, 1.05, 0.98, 1.08, 1.2] {
            let mut scene = Scene::default();
            scene.shadowed_point_light(1, lamp(0.));
            scene.shadowed_point_light(
                2,
                PointLight {
                    intensity,
                    ..lamp(0.)
                },
            );
            scene.shadowed_point_light(
                3,
                PointLight {
                    intensity: 10.,
                    ..lamp(100.)
                },
            );
            atlas.update(&scene, 8, Mat4::IDENTITY);
            assert_eq!(
                atlas.owners[0],
                Some((if intensity > 1.1 { 2 } else { 1 }, 0))
            );
        }
    }
    #[test]
    fn residency_survives_the_last_preset_slot() {
        for preset in [Preset::Medium, Preset::High] {
            let mut atlas = LocalAtlas::new(preset, false);
            let cap = preset.point_light_budget();
            for intensity in [0.99, 1.01, 0.99, 1.01, 1.2] {
                let mut scene = Scene::default();
                for _ in 1..cap {
                    scene.light(PointLight {
                        intensity: 2.,
                        ..lamp(0.)
                    });
                }
                scene.shadowed_point_light(1, lamp(0.));
                scene.shadowed_point_light(
                    2,
                    PointLight {
                        intensity,
                        ..lamp(0.)
                    },
                );
                atlas.update(&scene, cap, Mat4::IDENTITY);
                let expected = if intensity > 1.1 { 2 } else { 1 };
                let index = atlas.selected[cap - 1];
                assert_eq!(scene.shadow_ids[index], Some(expected));
                assert_eq!(atlas.slots[index], 0x654321);
                assert_eq!(atlas.owners[0], Some((expected, 0)));
            }
        }
    }
    #[test]
    fn gl_keeps_cones_without_shadow_views() {
        let mut scene = Scene::default();
        scene.shadowed_spot_light(1, lamp(0.), Vec3::X, 0.4);
        scene.light(PointLight {
            intensity: 10.,
            ..lamp(30.)
        });
        for mut atlas in [
            LocalAtlas::new(Preset::High, true),
            LocalAtlas::new(Preset::Mobile, false),
        ] {
            atlas.update(&scene, 1, Mat4::IDENTITY);
            assert_eq!(atlas.extent(), [1; 2]);
            assert_eq!(atlas.slots, [0; CANDIDATES]);
            assert_eq!(scene.cones[atlas.selected[0]][0], 1.);
        }
    }
    #[test]
    fn local_frame_budget() {
        for (preset, faces, bytes) in [(Preset::Medium, 6, 2 << 20), (Preset::High, 12, 12 << 20)] {
            let mut atlas = LocalAtlas::new(preset, false);
            let [w, h] = atlas.extent();
            assert_eq!(w * h * 4, bytes);
            let mut scene = Scene::default();
            for i in 0..32 {
                scene.shadowed_point_light(i, lamp(i as f32));
            }
            for _ in 0..100 {
                atlas.update(&scene, 32, Mat4::IDENTITY);
            }
            assert_eq!(atlas.owners.iter().flatten().count(), faces);
        }
    }
}

pub(crate) fn frustum(clip: Mat4) -> [Vec4; 6] {
    let (x, y, z, w) = (clip.row(0), clip.row(1), clip.row(2), clip.row(3));
    [w + x, w - x, w + y, w - y, z, w - z].map(|p| {
        let len = p.truncate().length();
        if len > 1e-8 { p / len } else { Vec4::W }
    })
}
