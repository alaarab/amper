//! Property channels use inspector units, including XYZ degrees for rotation.
//! Handle x is a fraction of the adjacent interval, y is a value offset.
use serde::{Deserialize, Serialize};

/// Identifies the node and property driven by a track.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Target {
    /// Nonempty identifier of the animated node.
    pub node: String,
    /// Component name, or `None` for the node's own transform.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub component: Option<String>,
    /// Property name, one of `Position`, `Rotation` or `Scale` for transforms.
    pub property: String,
}

/// How to sample a channel between successive keys.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Interpolation {
    /// Holds the preceding value until the next key.
    Nearest,
    /// Blends the two values linearly using the eased time fraction.
    #[default]
    Linear,
    /// Samples a cubic Bézier curve using the adjacent keys' handles and eased time.
    Cubic,
}

/// Keyframed values for a single property.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ValueTrack {
    /// Node and property to animate, optionally scoped to a named component.
    #[serde(flatten)]
    pub target: Target,
    /// Interpolation shared by all channels and intervals.
    pub mode: Interpolation,
    /// One or more keys in strictly increasing frame order with equal channel counts.
    pub keys: Vec<ValueKey>,
}

/// All channel values and curve controls at one frame.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ValueKey {
    /// Nonnegative fractional source frame. Sidecars bound it by clip duration, while
    /// trimmed sequence clips may retain keys outside their visible interval.
    pub frame: f32,
    /// Finite values in inspector units, three for transforms or one to four for components.
    pub values: Vec<f64>,
    /// Signed exponent with magnitude in `0.01..=100`. For interval fraction `t`, positive
    /// values use `t^ease` and negative values use `1 - (1 - t)^(-ease)`.
    pub ease: f64,
    /// Incoming and outgoing handles per channel, or empty for defaults.
    /// Each pair holds an interval fraction in `0..=1` and a finite value offset.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub handles: Vec<[[f64; 2]; 2]>,
}

impl ValueKey {
    /// Creates a key with an easing exponent of one and default handles.
    pub fn new(frame: f32, values: Vec<f64>) -> Self {
        Self {
            frame,
            values,
            ease: 1.,
            handles: vec![],
        }
    }
    /// Returns a channel's incoming (0) or outgoing (1) handle, defaulting to
    /// `[1/3, 0]` when the channel has no stored handles.
    ///
    /// # Panics
    ///
    /// Panics if the channel has stored handles and `side` exceeds 1.
    pub fn handle(&self, channel: usize, side: usize) -> [f64; 2] {
        self.handles.get(channel).map_or([1. / 3., 0.], |h| h[side])
    }
}

fn bezier(a: f64, b: f64, c: f64, d: f64, t: f64) -> f64 {
    let u = 1. - t;
    u * u * u * a + 3. * u * u * t * b + 3. * u * t * t * c + t * t * t * d
}
impl ValueTrack {
    pub(crate) fn valid(&self, frames: u32) -> bool {
        let Some(first) = self.keys.first() else {
            return false;
        };
        let n = first.values.len();
        !self.target.node.is_empty()
            && !self.target.property.is_empty()
            && match &self.target.component {
                None => {
                    n == 3
                        && matches!(
                            self.target.property.as_str(),
                            "Position" | "Rotation" | "Scale"
                        )
                }
                Some(component) => !component.is_empty() && (1..=4).contains(&n),
            }
            && self.keys.windows(2).all(|w| w[0].frame < w[1].frame)
            && self.keys.iter().all(|k| {
                (0.0..=frames as f32).contains(&k.frame)
                    && k.values.len() == n
                    && k.values.iter().all(|v| v.is_finite())
                    && (0.01..=100.).contains(&k.ease.abs())
                    && (k.handles.is_empty() || k.handles.len() == n)
                    && k.handles
                        .iter()
                        .flatten()
                        .all(|[x, y]| (0.0..=1.).contains(x) && y.is_finite())
            })
    }
    /// Inserts a key in frame order or replaces the key at the same frame.
    /// Returns its zero-based index.
    pub fn insert(&mut self, key: ValueKey) -> usize {
        let i = self.keys.partition_point(|k| k.frame < key.frame);
        if self.keys.get(i).is_some_and(|k| k.frame == key.frame) {
            self.keys[i] = key;
        } else {
            self.keys.insert(i, key);
        }
        i
    }
    /// Nearest holds the previous key until the next key's exact frame.
    pub fn sample(&self, frame: f32, channel: usize) -> Option<f64> {
        let i = self.keys.partition_point(|k| k.frame <= frame);
        let a = self.keys.get(i.saturating_sub(1))?;
        let v = *a.values.get(channel)?;
        if i == 0 || i == self.keys.len() || self.mode == Interpolation::Nearest {
            return Some(v);
        }
        let b = &self.keys[i];
        if frame == a.frame {
            return Some(v);
        }
        let w = *b.values.get(channel)?;
        let t = f64::from(frame - a.frame) / f64::from(b.frame - a.frame);
        let t = if a.ease < 0. {
            1. - (1. - t).powf(-a.ease)
        } else {
            t.powf(a.ease)
        };
        if self.mode == Interpolation::Linear {
            return Some((1. - t) * v + t * w);
        }
        let [x, y] = a.handle(channel, 1);
        let [r, s] = b.handle(channel, 0);
        let (mut lo, mut hi) = (0., 1.);
        for _ in 0..28 {
            let mid = (lo + hi) * 0.5;
            if bezier(0., x, 1. - r, 1., mid) < t {
                lo = mid
            } else {
                hi = mid
            }
        }
        Some(bezier(v, v + y, w + s, w, lo))
    }
}

#[test]
fn property_samples_and_migration() {
    use crate::AnimSidecar;
    let mut data =
        AnimSidecar::from_json(br#"{"version":1,"fps":30,"clips":{"a":{"frames":10}}}"#).unwrap();
    assert_eq!(data.version, 2);
    let mut t = ValueTrack {
        target: Target {
            node: "box".into(),
            component: None,
            property: "Position".into(),
        },
        mode: Interpolation::Nearest,
        keys: vec![],
    };
    for (f, v) in [(10., 9.), (0., 0.), (10., 8.)] {
        t.insert(ValueKey::new(f, vec![v, 0., 0.]));
    }
    assert_eq!(t.keys.len(), 2);
    assert_eq!(t.sample(9., 0), Some(0.));
    assert_eq!(t.sample(10., 0), Some(8.));
    t.mode = Interpolation::Linear;
    assert_eq!(t.sample(2.5, 0), Some(2.));
    t.keys[0].ease = 2.;
    assert_eq!(t.sample(5., 0), Some(2.));
    t.mode = Interpolation::Cubic;
    assert!((t.sample(5., 0).unwrap() - 1.25).abs() < 1e-6);
    t.keys[0].handles = vec![[[0.3, 2.]; 2]; 3];
    assert!(t.sample(5., 0).unwrap() > 1.25);
    data.clips.get_mut("a").unwrap().tracks.push(t);
    assert_eq!(
        AnimSidecar::from_json(&serde_json::to_vec(&data).unwrap()).unwrap(),
        data
    );
    data.clips.get_mut("a").unwrap().tracks[0].keys[0].frame = 10.;
    assert!(data.validate().is_err());
}
