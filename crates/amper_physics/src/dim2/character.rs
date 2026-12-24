//! Kinematic movement and moving platform support.
use super::*;
use amper_core::det::{max, min};
use rapier::{
    control::CharacterCollision,
    parry::query::{NonlinearRigidMotion, cast_shapes, cast_shapes_nonlinear, contact},
};

/// Controls how a departing character inherits platform motion.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum PlatformOnLeave {
    /// Carry both components of the platform velocity into the character’s motion.
    #[default]
    AddVelocity,
    /// Keep horizontal and upward motion but discard downward velocity.
    AddUpwardVelocity,
    /// Leave the character’s own velocity unchanged on departure.
    DoNothing,
}

/// How a move reads time and direction. The default is 60 ticks a second with negative Y up.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MoveOptions {
    /// Ticks per second. Step the world with [`World::step_at`] at the same rate.
    pub tick_rate: Real,
    /// Direction away from the floor, of any length above zero. A one-way surface keeps its own:
    /// it holds on the collider's local negative Y side.
    pub up: Vector<Real>,
}
impl Default for MoveOptions {
    fn default() -> Self {
        Self {
            tick_rate: 60.,
            up: vector![0., -1.],
        }
    }
}

/// Turns vectors so that the floor lies towards positive Y. Holds that direction in the world,
/// or nothing when it already is positive Y and vectors must pass through bit for bit.
#[derive(Clone, Copy)]
struct Upright(Option<Vector<Real>>);
impl Upright {
    fn new(up: Vector<Real>) -> Option<Self> {
        let down = -up.try_normalize(1e-6)?;
        Some(Self((down != Vector::y()).then_some(down)))
    }
    fn local(self, v: Vector<Real>) -> Vector<Real> {
        self.0
            .map_or(v, |down| vector![down.y * v.x - down.x * v.y, down.dot(&v)])
    }
    fn world(self, v: Vector<Real>) -> Vector<Real> {
        self.0
            .map_or(v, |down| vector![down.y, -down.x] * v.x + down * v.y)
    }
}

/// Where a body will be after the next step.
fn target_pose(body: &RigidBody, rate: Real) -> Isometry<Real> {
    if body.body_type() == RigidBodyType::KinematicPositionBased {
        *body.next_position()
    } else {
        body.predict_position_using_velocity(1. / rate)
    }
}

/// The bodies that can move, sorted along X by the space each crosses in one tick, so a sweep
/// looks only at those near it. Every character sees the ones moved before it.
struct Crowd {
    /// Bounds with the index in [`World::mobile`].
    entries: Vec<(Aabb, usize)>,
    /// The left edge of each collider's entry, or `None` for one in `always`.
    left: Vec<Option<Real>>,
    /// Turning bodies can hit from outside any straight path.
    always: Vec<usize>,
    index: std::collections::BTreeMap<(u32, u32), usize>,
    width: Real,
}
impl Crowd {
    fn new(world: &World, rate: Real) -> Self {
        let mut crowd = Self {
            entries: Vec::with_capacity(world.mobile.len()),
            left: vec![None; world.mobile.len()],
            always: Vec::new(),
            index: std::collections::BTreeMap::new(),
            width: 0.,
        };
        for (i, &h) in world.mobile.iter().enumerate() {
            crowd.index.insert(h.into_raw_parts(), i);
            match Self::bounds(world, h, rate) {
                Some(bounds) => {
                    crowd.left[i] = Some(bounds.mins.x);
                    crowd.width = max(crowd.width, bounds.maxs.x - bounds.mins.x);
                    crowd.entries.push((bounds, i));
                }
                None => crowd.always.push(i),
            }
        }
        crowd
            .entries
            .sort_by(|(a, i), (b, j)| a.mins.x.total_cmp(&b.mins.x).then(i.cmp(j)));
        crowd
    }
    /// Never smaller than the space the exact test sweeps. `None` if the body turns.
    fn bounds(world: &World, h: ColliderHandle, rate: Real) -> Option<Aabb> {
        let c = world.colliders.get(h)?;
        let body = world.bodies.get(c.parent()?)?;
        let end = target_pose(body, rate);
        let change = end * body.position().inverse();
        let target = change * c.position() * c.position().inverse() * body.position();
        if body.rotation().angle_to(&target.rotation) != 0. {
            return None;
        }
        let mut moved = *c.position();
        moved.translation.vector += end.translation.vector - body.translation();
        let swept = c.shape().compute_swept_aabb(c.position(), &moved);
        let far = max(swept.mins.coords.amax(), swept.maxs.coords.amax());
        far.is_finite().then(|| swept.loosened(0.01 + far * 1e-5))
    }
    fn slot(&self, left: Real, i: usize) -> usize {
        self.entries
            .partition_point(|(b, j)| b.mins.x.total_cmp(&left).then(j.cmp(&i)).is_lt())
    }
    /// Takes over where the body of `h` goes now.
    fn update(&mut self, world: &World, h: ColliderHandle, rate: Real) {
        let Some(body) = world.colliders.get(h).and_then(Collider::parent) else {
            return;
        };
        for h in world.bodies[body].colliders() {
            let Some(&i) = self.index.get(&h.into_raw_parts()) else {
                continue;
            };
            if let Some(left) = self.left[i].take() {
                self.entries.remove(self.slot(left, i));
            } else {
                self.always.retain(|j| *j != i);
            }
            if let Some(bounds) = Self::bounds(world, *h, rate) {
                self.left[i] = Some(bounds.mins.x);
                self.width = max(self.width, bounds.maxs.x - bounds.mins.x);
                self.entries
                    .insert(self.slot(bounds.mins.x, i), (bounds, i));
            } else {
                self.always.push(i);
            }
        }
    }
    /// Colliders that may cross `reach`, in the order of [`World::mobile`].
    fn near(&self, reach: &Aabb) -> Vec<usize> {
        let from = reach.mins.x - self.width;
        let start = self.entries.partition_point(|(b, _)| b.mins.x < from);
        let mut near: Vec<_> = self.entries[start..]
            .iter()
            .take_while(|(b, _)| b.mins.x <= reach.maxs.x)
            .filter(|(b, _)| b.intersects(reach))
            .map(|(_, i)| *i)
            .chain(self.always.iter().copied())
            .collect();
        near.sort_unstable();
        near
    }
}

/// Controller state for a position-based kinematic body. Call [`Self::move_and_slide`] before stepping the world.
#[derive(Clone, Copy, Serialize, Deserialize)]
pub struct CharacterBody2D {
    /// Shape used to sweep the character and identify its parent body.
    pub collider: ColliderHandle,
    /// Requested motion in metres per second, adjusted by collisions and platform departures.
    pub velocity: Vector<Real>,
    /// Target separation in metres for linear sweeps, clamped to at least 0.00001. Sweeps against
    /// rotating platforms can reach contact.
    pub safe_margin: Real,
    /// Limits the sliding loop to six iterations by default. Floor and obstruction probes run separately.
    pub max_slides: usize,
    /// Supporting collider carried over to account for its motion on the next move.
    pub platform: Option<ColliderHandle>,
    /// Policy for inheriting platform velocity when support is lost, defaulting to [`PlatformOnLeave::AddVelocity`].
    pub platform_on_leave: PlatformOnLeave,
    /// Linear plus tangential velocity at the floor contact, in metres per second.
    pub platform_velocity: Vector<Real>,
    /// Extra downward reach in metres after floor contact, skipped for upward motion. Zero retains only the margin probe.
    pub floor_snap: Real,
    /// Maximum walkable slope in radians from horizontal, defaulting to π/4.
    pub floor_angle: Real,
    /// Surface normal of the supporting floor, or `None` when airborne.
    pub floor_normal: Option<Vector<Real>>,
    /// Ignore one-way surfaces while this flag stays set.
    pub drop_through: bool,
    /// Whether the last successful move encountered a wall.
    pub on_wall: bool,
    /// Whether the last successful move encountered an overhead surface.
    pub on_ceiling: bool,
}

impl CharacterBody2D {
    /// Starts at rest with no contacts and a 0.1 metre floor snap distance.
    pub fn new(collider: ColliderHandle) -> Self {
        Self {
            collider,
            velocity: Vector::zeros(),
            safe_margin: 0.001,
            max_slides: 6,
            platform: None,
            platform_on_leave: PlatformOnLeave::default(),
            platform_velocity: Vector::zeros(),
            floor_snap: 0.1,
            floor_angle: std::f32::consts::FRAC_PI_4,
            floor_normal: None,
            drop_through: false,
            on_wall: false,
            on_ceiling: false,
        }
    }

    /// Queue motion before stepping. Returns None for a stale or non-kinematic parent.
    pub fn move_and_slide(
        &mut self,
        world: &mut World,
        hit: impl FnMut(CharacterCollision),
    ) -> Option<Vector<Real>> {
        self.move_and_slide_with(world, &MoveOptions::default(), hit)
    }

    /// Like [`Self::move_and_slide`] at another tick rate or with another direction up. Also
    /// returns `None` for a tick rate that is not above zero or a zero `up`.
    pub fn move_and_slide_with(
        &mut self,
        world: &mut World,
        options: &MoveOptions,
        hit: impl FnMut(CharacterCollision),
    ) -> Option<Vector<Real>> {
        self.slide(world, options, None, hit)
    }

    /// Moves many characters, each as [`Self::move_and_slide_with`] would in this order and with
    /// the same result. It looks at every moving body once instead of once per character.
    /// Call [`World::sync_queries`] first if a body was added or removed since the last step.
    /// `hit` also gets the index of the character.
    pub fn move_all(
        world: &mut World,
        characters: &mut [Self],
        options: &MoveOptions,
        mut hit: impl FnMut(usize, CharacterCollision),
    ) -> Vec<Option<Vector<Real>>> {
        let mut crowd = Crowd::new(world, options.tick_rate);
        characters
            .iter_mut()
            .enumerate()
            .map(|(i, character)| {
                let moved = character.slide(world, options, Some(&crowd), |c| hit(i, c));
                if moved.is_some() {
                    crowd.update(world, character.collider, options.tick_rate);
                }
                moved
            })
            .collect()
    }

    fn slide(
        &mut self,
        world: &mut World,
        options: &MoveOptions,
        crowd: Option<&Crowd>,
        mut hit: impl FnMut(CharacterCollision),
    ) -> Option<Vector<Real>> {
        let rate = options.tick_rate;
        if !(rate.is_finite() && rate > 0.) {
            return None;
        }
        let upright = Upright::new(options.up)?;
        let c = world.colliders.get(self.collider)?;
        let body = c.parent()?;
        let b = world.bodies.get(body)?;
        if !c.is_enabled()
            || !b.is_enabled()
            || b.body_type() != RigidBodyType::KinematicPositionBased
        {
            return None;
        }
        let margin = max(self.safe_margin, 0.00001);
        let limit = amper_core::det::cos(self.floor_angle + 0.0001);
        let filter = QueryFilter::default()
            .exclude_sensors()
            .exclude_rigid_body(body)
            .groups(c.collision_groups());
        let mut pose = *c.position();
        let mut travel = Vector::zeros();
        let previous = self.platform.take();
        let mut remaining = self.velocity / rate;
        // Below, `own` and every other upright vector has the floor towards positive Y.
        let mut own = upright.local(self.velocity);
        let jumping = own.y < 0.;
        let rider = Point::from(*b.translation());
        // Position-driven platforms queue a target before the character tick.
        // Velocity-driven platforms integrate about their centre of mass.
        let motion = |other: &Collider| {
            let Some(p) = other.parent().and_then(|h| world.bodies.get(h)) else {
                return (Vector::zeros(), Vector::zeros(), *other.position());
            };
            let (end, velocity) = if p.body_type() == RigidBodyType::KinematicPositionBased {
                let end = *p.next_position();
                let omega = p.rotation().angle_to(&end.rotation) * rate;
                let r = rider.coords - p.translation();
                (
                    end,
                    (end.translation.vector - p.translation()) * rate + vector![-r.y, r.x] * omega,
                )
            } else {
                (target_pose(p, rate), p.velocity_at_point(&rider))
            };
            let change = end * p.position().inverse();
            (change * rider - rider, velocity, change * other.position())
        };
        let mut leave = Vector::zeros();
        self.platform_velocity = Vector::zeros();
        if let Some(h) = previous
            && let Some(p) = world.colliders.get(h)
            && p.is_enabled()
            && filter.test(&world.bodies, h, p)
            && !(self.drop_through && world.one_way.contains(&h.into_raw_parts()))
        {
            let (travel, velocity, _) = motion(p);
            remaining += travel;
            leave = velocity;
        }
        let snap = if self.floor_normal.take().is_some() {
            max(self.floor_snap, 0.)
        } else {
            0.
        };
        self.on_wall = false;
        self.on_ceiling = false;
        let drop = self.drop_through;
        let one_way = |h: ColliderHandle| world.one_way.contains(&h.into_raw_parts());
        // Resolve the deepest overlap first, with stable handle order for ties.
        for _ in 0..6 {
            let mut depth = 0.;
            let mut push = Vector::zeros();
            for h in world.overlap(&pose, c.shape(), filter) {
                let other = &world.colliders[h];
                if let Ok(Some(hit)) =
                    contact(other.position(), other.shape(), &pose, c.shape(), 0.)
                {
                    // A one-way surface is only solid on entry from its front.
                    // A jump that peaks inside the surface must finish passing through.
                    if one_way(h) {
                        continue;
                    }
                    if hit.dist < -depth {
                        depth = -hit.dist;
                        push = *hit.normal1 * (depth + margin);
                    }
                }
            }
            if depth == 0. {
                break;
            }
            let height = upright.local(push).y;
            self.on_wall |= height.abs() < limit * push.norm();
            self.on_ceiling |= height >= limit * push.norm();
            travel += push;
            pose.translation.vector += push;
        }
        let moving = |other: &Collider| {
            other
                .parent()
                .and_then(|id| world.bodies.get(id))
                .is_some_and(|p| {
                    !p.is_fixed()
                        && !p.is_sleeping()
                        && (motion(other).0 != Vector::zeros()
                            || p.angvel() != 0.
                            || p.rotation() != &p.next_position().rotation)
                })
        };
        let platform = |&h: &ColliderHandle| {
            let other = world.colliders.get(h)?;
            (other.is_enabled()
                && filter.test(&world.bodies, h, other)
                && (!drop || !one_way(h))
                && moving(other))
            .then_some((h, other))
        };
        let platforms: Vec<_> = if crowd.is_none() {
            world.mobile.iter().filter_map(platform).collect()
        } else {
            Vec::new()
        };
        let mut elapsed = 0.;
        // Solid shapes use the broad phase. Moving platforms may enter the sweep
        // from outside its AABB, so test them in relative coordinates.
        let sweep = |pose: &Isometry<Real>, delta: Vector<Real>, ground_only: bool, time: f32| {
            let options = ShapeCastOptions {
                max_time_of_impact: 1.,
                target_distance: margin,
                stop_at_penetration: false,
                ..Default::default()
            };
            let accepts = |h: ColliderHandle, other: &Collider| {
                if one_way(h) || moving(other) {
                    return false;
                }
                if !ground_only {
                    return true;
                }
                cast_shapes(
                    other.position(),
                    &Vector::zeros(),
                    other.shape(),
                    pose,
                    &delta,
                    c.shape(),
                    options,
                )
                .ok()
                .flatten()
                .is_some_and(|hit| -upright.local(*(other.rotation() * hit.normal1)).y >= limit)
            };
            let mut best = if delta.norm_squared() > 1e-12 {
                world
                    .queries
                    .cast_shape(
                        &world.bodies,
                        &world.colliders,
                        pose,
                        &delta,
                        c.shape(),
                        options,
                        filter.predicate(&accepts),
                    )
                    .map(|(h, hit)| (h, hit, Vector::zeros()))
            } else {
                None
            };
            // A stationary one-way tile can only affect a sweep inside its bounds.
            // Moving bodies can enter from outside and are tracked separately.
            let mut nearby = Vec::new();
            if !drop && !world.one_way.is_empty() {
                let mut end = *pose;
                end.translation.vector += delta;
                let bounds = c.shape().compute_swept_aabb(pose, &end).loosened(margin);
                world
                    .queries
                    .colliders_with_aabb_intersecting_aabb(&bounds, |&h| {
                        if one_way(h)
                            && let Some(other) = world.colliders.get(h)
                            && other.is_enabled()
                            && !moving(other)
                            && filter.test(&world.bodies, h, other)
                        {
                            nearby.push((h, other));
                        }
                        true
                    });
                nearby.sort_by_key(|(h, _)| h.into_raw_parts());
            }
            let mut arrival = *pose;
            arrival.translation.vector += delta;
            let reach = c
                .shape()
                .compute_swept_aabb(pose, &arrival)
                .loosened(margin + 0.01);
            let close: Vec<_> = crowd.map_or_else(Vec::new, |crowd| {
                let near = crowd.near(&reach);
                near.iter()
                    .filter_map(|&i| platform(&world.mobile[i]))
                    .collect()
            });
            for &(h, other) in platforms.iter().chain(&close).chain(&nearby) {
                let (shift, _, end) = motion(other);
                let mut path =
                    NonlinearRigidMotion::new(*other.position(), Point::origin(), shift, 0.);
                if let Some(body) = other.parent().and_then(|h| world.bodies.get(h))
                    && moving(other)
                {
                    path.local_center = other
                        .position()
                        .inverse_transform_point(&(*body.translation()).into());
                    let target = end * other.position().inverse() * body.position();
                    path.linvel = target.translation.vector - body.translation();
                    path.angvel = body.rotation().angle_to(&target.rotation);
                }
                let start = path.position_at_time(time);
                path.start = start;
                path.linvel *= 1. - time;
                path.angvel *= 1. - time;
                let movement = shift * (1. - time);
                let relative = delta - movement;
                if relative.norm_squared() < 1e-12 && path.angvel == 0. {
                    continue;
                }
                // Straight paths whose bounds stay apart cannot meet. This skips the exact test for
                // most of a crowd. A turning body always gets it.
                if path.angvel == 0. {
                    let mut end = start;
                    end.translation.vector += movement;
                    if !reach.intersects(&other.shape().compute_swept_aabb(&start, &end)) {
                        continue;
                    }
                }
                #[cfg(test)]
                tests::CASTS.set(tests::CASTS.get() + 1);
                let mut consider = |shape: &dyn Shape| {
                    let result = if path.angvel == 0. {
                        cast_shapes(&start, &movement, shape, pose, &delta, c.shape(), options)
                    } else {
                        let rider = NonlinearRigidMotion::new(*pose, Point::origin(), delta, 0.);
                        cast_shapes_nonlinear(&path, shape, &rider, c.shape(), 0., 1., false)
                    };
                    let Ok(Some(mut impact)) = result else {
                        return;
                    };
                    if one_way(h) && impact.normal1.y > -0.707 {
                        return;
                    }
                    let hit_pose = path.position_at_time(impact.time_of_impact);
                    let movement = if path.angvel != 0. && impact.time_of_impact < 0.99999 {
                        (path.position_at_time(1.) * impact.witness1 - hit_pose * impact.witness1)
                            / (1. - impact.time_of_impact)
                    } else {
                        movement
                    };
                    impact.normal1 = hit_pose.rotation * impact.normal1;
                    impact.witness1 = hit_pose * impact.witness1;
                    if (delta - movement).dot(&impact.normal1) >= 0.
                        || (ground_only && -upright.local(*impact.normal1).y < limit)
                    {
                        return;
                    }
                    if one_way(h)
                        && contact(other.position(), shape, c.position(), c.shape(), 0.)
                            .ok()
                            .flatten()
                            .is_some_and(|hit| hit.dist < 0.)
                    {
                        return;
                    }
                    if best
                        .as_ref()
                        .is_none_or(|(_, hit, _)| impact.time_of_impact < hit.time_of_impact)
                    {
                        best = Some((h, impact, movement));
                    }
                };
                if let Some(edges) = other.shape().as_polyline() {
                    // A back face or an initial overlap only excludes this edge.
                    for edge in edges.segments() {
                        consider(&edge);
                    }
                } else {
                    consider(other.shape());
                }
            }
            best
        };
        for _ in 0..self.max_slides {
            let Some((handle, impact, movement)) = sweep(&pose, remaining, false, elapsed) else {
                travel += remaining;
                pose.translation.vector += remaining;
                break;
            };
            elapsed += (1. - elapsed) * impact.time_of_impact;
            let step = remaining * impact.time_of_impact;
            travel += step;
            pose.translation.vector += step;
            remaining -= step;
            let carry = movement * (1. - impact.time_of_impact);
            hit(CharacterCollision {
                handle,
                character_pos: pose,
                translation_applied: travel,
                translation_remaining: remaining,
                hit: impact,
            });
            let n = *impact.normal1;
            let face = upright.local(n);
            remaining -= carry;
            let mut left = upright.local(remaining);
            if -face.y >= limit {
                self.floor_normal = Some(n);
                self.platform = Some(handle);
                // Horizontal input drives ascent. Gravity alone must not cause slope drift.
                if left.y > 0. {
                    left.y = 0.;
                }
                own.y = min(0., own.y);
            } else if face.y >= limit {
                self.on_ceiling = true;
                own.y = max(0., own.y);
            } else {
                self.on_wall = true;
                own.x = 0.;
                if face.y < 0. && left.y >= 0. {
                    left.x = 0.;
                }
            }
            remaining = upright.world(left);
            remaining -= n * min(0., remaining.dot(&n));
            remaining += carry;
            // Floor snap is vertical. Separate along the same axis to avoid
            // accumulating downhill motion while standing still.
            let separation = if -face.y >= limit && face.y < -0.001 {
                upright.world(Vector::y() / face.y)
            } else {
                n
            };
            let nudge = separation * (margin * 0.05);
            pose.translation.vector += nudge;
            travel += nudge;
        }
        self.floor_normal = None;
        self.platform = None;
        if !jumping {
            let below = Vector::y() * (snap + margin * 1.5);
            let probe = upright.world(below);
            if let Some((handle, floor, _)) = sweep(&pose, probe, true, 1.) {
                let distance = below.y * floor.time_of_impact;
                if distance <= snap + margin
                    && (distance <= margin
                        || sweep(&pose, probe, false, 1.).is_none_or(|(_, hit, _)| {
                            hit.time_of_impact >= floor.time_of_impact - 0.0001
                        }))
                {
                    // A near-zero cast can stop just inside the target margin.
                    // Restore separation before the next one-way entry test.
                    let other = &world.colliders[handle];
                    let mut settled = upright.local(travel);
                    if let Ok(Some(surface)) =
                        contact(&motion(other).2, other.shape(), &pose, c.shape(), margin)
                        && let face = upright.local(*surface.normal1)
                        && -face.y >= limit
                        && face.y < -0.001
                        && surface.dist < margin
                    {
                        settled.y += (margin - surface.dist) / face.y;
                    } else if snap > 0. {
                        settled.y += distance;
                    }
                    travel = upright.world(settled);
                    self.floor_normal = Some(*floor.normal1);
                    self.platform = Some(handle);
                    own.y = 0.;
                }
            }
        }
        if let Some(h) = self.platform {
            // Report velocity at the floor contact. Jump inheritance instead
            // uses the character origin at the beginning of the departure tick.
            let other = &world.colliders[h];
            let (_, velocity, end) = motion(other);
            self.platform_velocity = velocity;
            pose.translation.vector = c.translation() + travel;
            if let Some(p) = other.parent().and_then(|id| world.bodies.get(id))
                && let Ok(Some(hit)) = contact(&end, other.shape(), &pose, c.shape(), 2. * margin)
            {
                let (center, linear, omega) =
                    if p.body_type() == RigidBodyType::KinematicPositionBased {
                        let target = p.next_position();
                        (
                            target.translation.vector,
                            (target.translation.vector - p.translation()) * rate,
                            p.rotation().angle_to(&target.rotation) * rate,
                        )
                    } else {
                        (
                            p.center_of_mass().coords + p.linvel() / rate,
                            *p.linvel(),
                            p.angvel(),
                        )
                    };
                let r = hit.point1.coords - center;
                self.platform_velocity = linear + vector![-r.y, r.x] * omega;
            }
        } else {
            let mut leave = upright.local(leave);
            match self.platform_on_leave {
                PlatformOnLeave::DoNothing => leave = Vector::zeros(),
                PlatformOnLeave::AddUpwardVelocity => leave.y = min(leave.y, 0.),
                PlatformOnLeave::AddVelocity => {}
            }
            own += leave;
        }
        self.velocity = upright.world(own);
        let target = b.translation() + travel;
        world.bodies[body].set_next_kinematic_translation(target);
        Some(travel)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    std::thread_local! {
        /// Exact sweeps against tracked bodies and nearby one-way surfaces.
        pub static CASTS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    }

    #[test]
    fn a_crowd_moved_together_ends_where_single_moves_end() {
        let build = || {
            let mut world = World::new();
            world.spawn(
                Body2D::StaticBody2D,
                Isometry::translation(0., 1.1),
                ColliderBuilder::cuboid(200., 0.1),
            );
            // A lift under the first characters and a wheel that turns beside the last.
            let (lift, _) = world.spawn(
                Body2D::CharacterBody2D,
                Isometry::translation(1.5, 0.95),
                ColliderBuilder::cuboid(1.5, 0.05),
            );
            let wheel = world.bodies.insert(
                RigidBodyBuilder::kinematic_velocity_based()
                    .translation(vector![24., 0.])
                    .angvel(2.),
            );
            world.attach(wheel, ColliderBuilder::cuboid(1.2, 0.1));
            let players: Vec<_> = (0..16)
                .map(|i| {
                    let (_, collider) = world.spawn(
                        Body2D::CharacterBody2D,
                        Isometry::translation(i as f32 * 1.5, 0.3),
                        ColliderBuilder::capsule_y(0.3, 0.25),
                    );
                    CharacterBody2D::new(collider)
                })
                .collect();
            world.sync_queries();
            (world, players, lift)
        };
        let (mut a, mut one_by_one, lift) = build();
        let (mut b, mut together, _) = build();
        for tick in 0..120 {
            let y = 0.95 - 0.01 * (tick as f32).min(60.);
            for world in [&mut a, &mut b] {
                world.bodies[lift].set_next_kinematic_translation(vector![1.5, y]);
            }
            for players in [&mut one_by_one, &mut together] {
                for (i, player) in players.iter_mut().enumerate() {
                    player.velocity.x = if (i + tick / 20) % 2 == 0 { 4. } else { -4. };
                    player.velocity.y += if tick % 50 == 49 { -5. } else { 0.2 };
                }
            }
            CASTS.set(0);
            let mut hits = [0; 16];
            let single: Vec<_> = one_by_one
                .iter_mut()
                .zip(&mut hits)
                .map(|(player, hits)| player.move_and_slide(&mut a, |_| *hits += 1))
                .collect();
            let casts = CASTS.replace(0);
            let batch = CharacterBody2D::move_all(
                &mut b,
                &mut together,
                &MoveOptions::default(),
                |i, _| {
                    hits[i] -= 1;
                },
            );
            assert_eq!(single, batch, "tick {tick}");
            assert_eq!(hits, [0; 16], "tick {tick}");
            assert_eq!(casts, CASTS.get(), "tick {tick}");
            for world in [&mut a, &mut b] {
                world.step(&mut Vec::new());
            }
            assert!(a.snapshot() == b.snapshot(), "tick {tick}");
        }
    }

    #[test]
    fn distant_moving_bodies_are_not_swept_exactly() {
        let mut world = World::new();
        world.spawn(
            Body2D::StaticBody2D,
            Isometry::translation(0., 1.1),
            ColliderBuilder::cuboid(200., 0.1),
        );
        let mut players: Vec<_> = (0..40)
            .map(|i| {
                let (_, collider) = world.spawn(
                    Body2D::CharacterBody2D,
                    Isometry::translation(i as f32 * 1.5, 0.3),
                    ColliderBuilder::capsule_y(0.3, 0.25),
                );
                CharacterBody2D::new(collider)
            })
            .collect();
        world.sync_queries();
        CASTS.set(0);
        for tick in 0..60 {
            for (i, player) in players.iter_mut().enumerate() {
                let side = if (i + tick / 20) % 2 == 0 { 2. } else { -2. };
                player.velocity = vector![side, player.velocity.y + 0.2];
                player.move_and_slide(&mut world, |_| {}).unwrap();
            }
            world.step(&mut Vec::new());
        }
        assert!(players.iter().all(|p| p.floor_normal.is_some()));
        // Without the bounds check this takes 129,542 sweeps.
        assert_eq!(CASTS.get(), 451);
    }
}
