//! Settings for drawn characters. The shader is `stylised.wgsl`.

use crate::Rgb;
use glam::Vec3;

/// How a drawn material takes light. Set it with
/// [`RenderSetup::set_stylised`](crate::RenderSetup::set_stylised).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Stylised {
    /// Linear RGB that the base colour is multiplied by in shadow. Paint it warm or cold; grey
    /// looks dead.
    pub shadow: Rgb,
    /// Where light turns into shadow, as the cosine between normal and sun. Zero is halfway round.
    pub step: f32,
    /// Half the width of that edge, in the same unit.
    pub softness: f32,
    /// Shadow casters nearer than this many metres do not count, so that a fringe, a nose or a
    /// collar draws no ragged shadow.
    pub ignore_casters: f32,
    /// Linear RGB of the light along the silhouette on the sunny side.
    pub rim: Rgb,
    /// Width of that light in pixels. Zero turns it off.
    pub rim_pixels: f32,
    /// Linear RGB of the single highlight band on hair.
    pub band: Rgb,
    /// Half the width of the band from 0 (off) to 1.
    pub band_width: f32,
    /// Moves the band along the strands, −1 to 1.
    pub band_shift: f32,
    /// Linear RGB of the line where one form of the figure lies over another.
    pub ink: Rgb,
    /// Width of that line in pixels. Zero turns it off. It draws the model a second time.
    pub ink_pixels: f32,
    /// How many metres one form must stand above the other before a line is drawn.
    pub ink_gap: f32,
    /// Take the shadow of a face from a map instead of its normals.
    pub face: Option<FaceShadow>,
    /// Show the base colour as it is, without light, shadow or rim. For eyes and drawn lines.
    pub unlit: bool,
}

/// Which way a head looks. The face map is the occlusion texture of the material: linear, read
/// from red.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FaceShadow {
    /// Where the face looks, in the model's bind pose.
    pub forward: Vec3,
    /// The side the map is painted for, in the bind pose.
    pub right: Vec3,
    /// Index of the head joint in the skin. `None` turns the axes with the model only.
    pub joint: Option<u8>,
}

impl Default for Stylised {
    fn default() -> Self {
        Self {
            shadow: [0.58, 0.36, 0.34],
            step: 0.05,
            softness: 0.04,
            ignore_casters: 0.05,
            rim: [0.5, 0.45, 0.4],
            rim_pixels: 0.,
            band: [0.3, 0.27, 0.22],
            band_width: 0.,
            band_shift: 0.,
            ink: [0.05, 0.02, 0.02],
            ink_pixels: 0.,
            ink_gap: 0.01,
            face: None,
            unlit: false,
        }
    }
}

impl Default for FaceShadow {
    fn default() -> Self {
        Self {
            forward: Vec3::Z,
            right: Vec3::NEG_X,
            joint: None,
        }
    }
}

pub(crate) const VALUES: usize = 7;

impl Stylised {
    /// The fields that `FIELDS` adds to the material uniform, in the same order.
    pub(crate) fn values(&self) -> [[f32; 4]; VALUES] {
        let kind = match (self.unlit, self.face) {
            (true, _) => 2.,
            (_, Some(_)) => 1.,
            _ => 0.,
        };
        let face = self.face.unwrap_or_default();
        let joint = face.joint.map_or(-1., f32::from);
        let with = |[r, g, b]: Rgb, w| [r, g, b, w];
        [
            [
                self.step,
                self.softness.max(1e-3),
                self.ignore_casters.max(0.),
                kind,
            ],
            with(self.shadow, self.ink_gap),
            with(self.rim, self.rim_pixels.max(0.)),
            with(self.band, self.band_width.max(0.)),
            face.forward.extend(joint).to_array(),
            face.right.extend(self.band_shift).to_array(),
            with(self.ink, self.ink_pixels.max(0.)),
        ]
    }
}

/// The settings of one model.
#[derive(Clone, Debug, Default)]
pub(crate) struct StylisedModel {
    pub every: Stylised,
    pub named: Vec<(String, Stylised)>,
}

impl StylisedModel {
    /// Whether any part of this model needs the ink pass.
    pub fn inked(&self) -> bool {
        let mut styles = self.named.iter().map(|(_, style)| style);
        self.every.ink_pixels > 0. || styles.any(|style| style.ink_pixels > 0.)
    }

    /// Returns the named material’s style, or the model’s style when there is no match.
    pub fn of(&self, material: Option<&str>) -> &Stylised {
        self.named
            .iter()
            .find(|(name, _)| Some(name.as_str()) == material)
            .map_or(&self.every, |(_, style)| style)
    }
}

const FIELDS: &str = "toon: vec4<f32>, // step, half its width, skipped caster distance, kind
    toon_shadow: vec4<f32>, // colour, gap of the ink line
    toon_rim: vec4<f32>, // colour, pixels
    toon_band: vec4<f32>, // colour, half width
    face_forward: vec4<f32>, // axis, joint
    face_right: vec4<f32>, // axis, shift of the band
    toon_ink: vec4<f32>, // colour, pixels
";

/// Adds the uniform fields and the head axes to the shared geometry code of a stylised module.
pub(crate) fn geometry(source: &str) -> String {
    source
        .replace("/* stylised fields */", FIELDS)
        .replace(
            "/* graph fields */",
            "@location(10) face_forward: vec3<f32>,\n    @location(11) face_right: vec3<f32>,\n",
        )
        .replace(
            "/* graph values */",
            ", toon_axis(v, root, surface.face_forward), toon_axis(v, root, vec4(surface.face_right.xyz, surface.face_forward.w))",
        )
}
