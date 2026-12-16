//! Convex face fragments split by oriented boundary planes.
use super::*;
const EPS: f32 = 1e-5;
#[derive(Clone)]
pub(super) struct Face(pub Vec<Vec3>, pub u32);
impl Face {
    fn plane(&self) -> Option<(Vec3, f32)> {
        let a = self.0[0];
        self.0[1..].windows(2).find_map(|w| {
            (w[0] - a)
                .cross(w[1] - a)
                .try_normalize()
                .map(|n| (n, n.dot(a)))
        })
    }
    fn split(
        self,
        (n, w): (Vec3, f32),
        front: &mut Vec<Self>,
        back: &mut Vec<Self>,
        same: Option<&mut Vec<Self>>,
    ) {
        let distance = |p: Vec3| n.dot(p) - w;
        let pos = self.0.iter().any(|&p| distance(p) > EPS);
        let neg = self.0.iter().any(|&p| distance(p) < -EPS);
        match (pos, neg) {
            (false, false) => {
                if let Some(group) = same {
                    group.push(self)
                } else if self.plane().is_some_and(|(m, _)| m.dot(n) > 0.) {
                    front.push(self)
                } else {
                    back.push(self)
                }
            }
            (true, false) => front.push(self),
            (false, true) => back.push(self),
            _ => {
                let mut a = vec![];
                let mut b = vec![];
                for (i, &p) in self.0.iter().enumerate() {
                    let q = self.0[(i + 1) % self.0.len()];
                    let d = distance(p);
                    let e = distance(q);
                    if d >= -EPS {
                        a.push(p)
                    }
                    if d <= EPS {
                        b.push(p)
                    }
                    if (d > EPS && e < -EPS) || (d < -EPS && e > EPS) {
                        let mid = p.lerp(q, d / (d - e));
                        a.push(mid);
                        b.push(mid)
                    }
                }
                front.push(Self(a, self.1));
                back.push(Self(b, self.1))
            }
        }
    }
}
struct Tree {
    plane: (Vec3, f32),
    faces: Vec<Face>,
    children: [Option<Box<Tree>>; 2],
}
impl Tree {
    fn build(mut faces: Vec<Face>) -> Option<Box<Self>> {
        faces.retain(|f| f.plane().is_some());
        if faces.is_empty() {
            return None;
        }
        let pivot = faces.swap_remove(faces.len() / 2);
        let plane = pivot.plane()?;
        let (mut a, mut b, mut coplanar) = (vec![], vec![], vec![pivot]);
        for f in faces {
            f.split(plane, &mut a, &mut b, Some(&mut coplanar))
        }
        Some(Box::new(Self {
            plane,
            faces: coplanar,
            children: [Self::build(a), Self::build(b)],
        }))
    }
    fn invert(&mut self) {
        self.plane = (-self.plane.0, -self.plane.1);
        for f in &mut self.faces {
            f.0.reverse()
        }
        self.children.swap(0, 1);
        for child in self.children.iter_mut().flatten() {
            child.invert()
        }
    }
    fn outside(&self, faces: Vec<Face>) -> Vec<Face> {
        if faces.is_empty() {
            return faces;
        }
        let (mut a, mut b) = (vec![], vec![]);
        for f in faces {
            f.split(self.plane, &mut a, &mut b, None)
        }
        if let Some(c) = &self.children[0] {
            a = c.outside(a)
        }
        if let Some(c) = &self.children[1] {
            a.extend(c.outside(b))
        }
        a
    }
    fn clip(&mut self, other: &Self) {
        self.faces = other.outside(std::mem::take(&mut self.faces));
        for child in self.children.iter_mut().flatten() {
            child.clip(other)
        }
    }
    fn collect(&mut self, out: &mut Vec<Face>) {
        out.append(&mut self.faces);
        for child in self.children.iter_mut().flatten() {
            child.collect(out)
        }
    }
}
pub(super) fn combine(a: Vec<Face>, b: Vec<Face>, op: Operation) -> Vec<Face> {
    use Operation::*;
    if a.is_empty() {
        return if op == Union { b } else { a };
    }
    if b.is_empty() {
        return if op == Intersect { b } else { a };
    }
    let (Some(mut a), Some(mut b)) = (Tree::build(a), Tree::build(b)) else {
        return vec![];
    };
    // Intersection and difference via the union of complements.
    if op != Union {
        a.invert()
    }
    if op == Intersect {
        b.invert()
    }
    a.clip(&b);
    b.clip(&a);
    b.invert();
    b.clip(&a);
    b.invert();
    let mut out = vec![];
    a.collect(&mut out);
    b.collect(&mut out);
    if op != Union {
        for f in &mut out {
            f.0.reverse()
        }
    }
    out
}
