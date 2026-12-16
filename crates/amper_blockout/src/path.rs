use super::*;
#[derive(Clone, Copy, Serialize, Deserialize)]
pub struct Point {
    pub position: Vec3,
    pub incoming: Vec3,
    pub outgoing: Vec3,
}
#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Curve3D(pub Vec<Point>);
#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Path3D {
    pub curve: Curve3D,
    pub origin: Vec3,
}
#[derive(Default)]
pub struct BakedPath {
    pub(crate) frames: Vec<(Vec3, Quat)>,
    pub(crate) samples: Vec<(f32, Vec3)>,
}
impl Path3D {
    pub fn bake(&self, steps: u16) -> BakedPath {
        let mut samples = Vec::new();
        if let Some(p) = self.curve.0.first() {
            samples.push((0., p.position + self.origin))
        }
        let steps = steps.max(1);
        for pair in self.curve.0.windows(2) {
            let [a, b] = [pair[0], pair[1]];
            for i in 1..=steps {
                let t = f32::from(i) / f32::from(steps);
                let u = 1. - t;
                let p = self.origin
                    + a.position * (u * u * u)
                    + (a.position + a.outgoing) * (3. * u * u * t)
                    + (b.position + b.incoming) * (3. * u * t * t)
                    + b.position * (t * t * t);
                let &(d, last) = samples.last().unwrap();
                let len = p.distance(last);
                if len > 0. {
                    samples.push((d + len, p))
                }
            }
        }
        // Parallel transport preserves roll. On a loop the remaining rotation
        // is pure twist about local Z because both ends share a tangent.
        let mut frames = Vec::with_capacity(samples.len());
        let last = samples.len().saturating_sub(1);
        let closed = last > 1 && samples[0].1 == samples[last].1;
        let mut rotation = Quat::IDENTITY;
        for (i, &(_, p)) in samples.iter().enumerate() {
            let prev = if closed && i == 0 {
                last - 1
            } else {
                i.saturating_sub(1)
            };
            let next = if closed && i == last {
                1
            } else {
                (i + 1).min(last)
            };
            if let Some(dir) = (samples[next].1 - samples[prev].1).try_normalize() {
                rotation =
                    (Quat::from_rotation_arc(rotation * Vec3::Z, dir) * rotation).normalize();
            }
            frames.push((p, rotation));
        }
        if closed {
            let delta = rotation.inverse() * frames[0].1;
            let twist = Quat::from_xyzw(0., 0., delta.z, delta.w).normalize();
            for ((_, r), (distance, _)) in frames.iter_mut().zip(&samples) {
                *r = (*r * Quat::IDENTITY.slerp(twist, distance / samples[last].0)).normalize();
            }
            frames[last] = frames[0];
        }
        BakedPath { samples, frames }
    }
}
impl BakedPath {
    pub fn length(&self) -> f32 {
        self.samples.last().map_or(0., |p| p.0)
    }
    pub fn sample(&self, d: f32) -> Option<Vec3> {
        let i = self.samples.partition_point(|s| s.0 < d);
        if i == 0 {
            return self.samples.first().map(|s| s.1);
        }
        let (l, a) = self.samples[i - 1];
        Some(match self.samples.get(i) {
            Some(&(r, b)) => a.lerp(b, (d - l) / (r - l)),
            None => a,
        })
    }
}
#[derive(Clone, Copy, Default, Serialize, Deserialize)]
pub struct PathFollow {
    pub distance: f32,
    pub looping: bool,
}
impl PathFollow {
    pub fn pose(self, path: &BakedPath) -> Option<(Vec3, Quat)> {
        let len = path.length();
        let d = if self.looping && len > 0. {
            self.distance.rem_euclid(len)
        } else {
            amper_core::det::clamp(self.distance, 0., len)
        };
        let p = path.sample(d)?;
        let i = path.samples.partition_point(|s| s.0 < d);
        let r = if i == 0 {
            path.frames[0].1
        } else if i == path.frames.len() {
            path.frames[i - 1].1
        } else {
            let start = path.samples[i - 1].0;
            path.frames[i - 1]
                .1
                .slerp(path.frames[i].1, (d - start) / (path.samples[i].0 - start))
        };
        Some((p, r))
    }
}
