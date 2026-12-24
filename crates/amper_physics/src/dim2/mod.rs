//! Fixed-tick 2D physics for Amper rules.
use rapier::{
    parry::query::{ShapeCastHit, ShapeCastOptions},
    prelude::*,
};
pub use rapier2d as rapier;
use serde::{Deserialize, Serialize};
use std::sync::Mutex;
mod character;
mod tilemap;
pub use character::*;
pub use tilemap::TileCollisions;
pub mod gizmo;
pub use gizmo::{Shape2D, canvas_transform, rigid_pose};
use std::collections::BTreeSet;

/// A fixed-tick simulation of bodies and colliders in metres, with positive Y pointing down.
#[derive(Default, Serialize, Deserialize)]
pub struct World {
    one_way: BTreeSet<(u32, u32)>,
    /// Rigid bodies indexed by the handles from [`World::spawn`].
    pub bodies: RigidBodySet,
    /// Collision and sensor shapes attached to bodies. Call [`World::sync_queries`] after direct edits before querying.
    pub colliders: ColliderSet,
    /// Impulse constraints connecting pairs of rigid bodies.
    pub joints: ImpulseJointSet,
    /// Acceleration in metres per second squared applied to dynamic bodies.
    pub gravity: Vector<Real>,
    tick: amper_core::Tick,
    islands: IslandManager,
    broad: BroadPhaseMultiSap,
    narrow: NarrowPhase,
    multi: MultibodyJointSet,
    ccd: CCDSolver,
    #[serde(skip)]
    pipeline: PhysicsPipeline,
    // Preserve traversal order for equal-distance picks across rollback.
    queries: QueryPipeline,
    mobile: Vec<ColliderHandle>,
}

#[derive(Default)]
struct Events(Mutex<Vec<CollisionEvent>>);
impl EventHandler for Events {
    fn handle_collision_event(
        &self,
        _: &RigidBodySet,
        _: &ColliderSet,
        event: CollisionEvent,
        _: Option<&ContactPair>,
    ) {
        self.0.lock().unwrap().push(event);
    }
    fn handle_contact_force_event(
        &self,
        _: Real,
        _: &RigidBodySet,
        _: &ColliderSet,
        _: &ContactPair,
        _: Real,
    ) {
    }
}

/// Trusted in-process rollback data for this engine revision.
#[derive(Clone, PartialEq, Eq)]
pub struct Snapshot(Vec<u8>);
impl Snapshot {
    /// Hashes the serialized rollback state for comparing simulations at the same tick.
    pub fn hash(&self) -> u64 {
        let mut h = amper_core::Hasher64::new();
        h.bytes(&self.0);
        h.finish()
    }
}

impl World {
    /// Starts an empty simulation with downward gravity of 9.81 metres per second squared.
    pub fn new() -> Self {
        Self {
            gravity: vector![0., 9.81],
            ..Self::default()
        }
    }
    /// Number of completed steps, wrapping at the tick counter’s limit.
    pub fn tick(&self) -> amper_core::Tick {
        self.tick
    }
    /// Captures simulation and query state for rollback.
    ///
    /// # Panics
    /// Panics if the world cannot be serialized.
    pub fn snapshot(&self) -> Snapshot {
        Snapshot(postcard::to_allocvec(self).expect("serialize physics"))
    }
    /// Reconstructs a world from a trusted snapshot.
    ///
    /// # Panics
    /// Panics if the snapshot cannot be decoded by this build.
    pub fn restore(snapshot: &Snapshot) -> Self {
        postcard::from_bytes(&snapshot.0).expect("valid physics snapshot")
    }
    /// Access contacts, solver impulses and sensor intersections from the last tick.
    pub fn contacts(&self) -> &NarrowPhase {
        &self.narrow
    }

    /// Advanced casts can choose solid rays and custom ShapeCastOptions.
    pub fn queries(&self) -> &QueryPipeline {
        &self.queries
    }

    /// Despawn a body together with its colliders and connected joints.
    pub fn remove_body(&mut self, id: RigidBodyHandle) -> Option<RigidBody> {
        for h in self.bodies.get(id)?.colliders() {
            self.one_way.remove(&h.into_raw_parts());
        }
        let body = self.bodies.remove(
            id,
            &mut self.islands,
            &mut self.colliders,
            &mut self.joints,
            &mut self.multi,
            true,
        )?;
        self.sync_queries();
        Some(body)
    }

    /// Detaches the shape and refreshes queries, yielding `None` for a stale handle.
    pub fn remove_collider(&mut self, id: ColliderHandle) -> Option<Collider> {
        self.one_way.remove(&id.into_raw_parts());
        let collider = self
            .colliders
            .remove(id, &mut self.islands, &mut self.bodies, true)?;
        self.sync_queries();
        Some(collider)
    }

    /// Adds an event-producing collider to a body. Call [`World::sync_queries`] to query it before stepping.
    ///
    /// # Panics
    /// Panics if the parent handle is invalid.
    pub fn attach(&mut self, parent: RigidBodyHandle, collider: ColliderBuilder) -> ColliderHandle {
        let h = self.colliders.insert_with_parent(
            collider
                .active_collision_types(ActiveCollisionTypes::all())
                .active_events(ActiveEvents::COLLISION_EVENTS),
            parent,
            &mut self.bodies,
        );
        if !self.bodies[parent].is_fixed() {
            self.mobile.push(h);
        }
        h
    }
    /// Call after batched edits to query before the next step.
    pub fn sync_queries(&mut self) {
        self.bodies
            .propagate_modified_body_positions_to_colliders(&mut self.colliders);
        self.mobile.clear();
        self.mobile
            .extend(self.colliders.iter().filter_map(|(h, c)| {
                c.parent()
                    .filter(|&id| !self.bodies[id].is_fixed())
                    .map(|_| h)
            }));
        self.queries.update(&self.colliders)
    }
    /// Advance one 60 Hz Rules tick. Sensor events report trigger transitions.
    pub fn step(&mut self, out: &mut Vec<CollisionEvent>) {
        self.step_at(60., out);
    }
    /// Advance one tick of `1 / tick_rate` seconds. Use one rate for the whole life of a world,
    /// and give characters the same one in [`MoveOptions`].
    ///
    /// # Panics
    /// Panics if the rate is not a finite number above zero.
    pub fn step_at(&mut self, tick_rate: Real, out: &mut Vec<CollisionEvent>) {
        assert!(
            tick_rate.is_finite() && tick_rate > 0.,
            "invalid physics tick rate {tick_rate}"
        );
        let events = Events::default();
        self.pipeline.step(
            &self.gravity,
            &IntegrationParameters {
                dt: 1. / tick_rate,
                ..Default::default()
            },
            &mut self.islands,
            &mut self.broad,
            &mut self.narrow,
            &mut self.bodies,
            &mut self.colliders,
            &mut self.joints,
            &mut self.multi,
            &mut self.ccd,
            Some(&mut self.queries),
            &Platforms(&self.one_way),
            &events,
        );
        out.extend(events.0.into_inner().unwrap());
        self.tick = self.tick.wrapping_add(1);
    }
    /// Finds the nearest hit up to `max_t` (metres for a unit direction), or `None` on a miss. The filter controls sensor inclusion and a ray starting inside a matching solid hits immediately.
    pub fn raycast(
        &self,
        ray: &Ray,
        max_t: f32,
        filter: QueryFilter<'_>,
    ) -> Option<(ColliderHandle, RayIntersection)> {
        self.queries.cast_ray_and_get_normal(
            &self.bodies,
            &self.colliders,
            ray,
            max_t,
            true,
            filter,
        )
    }
    /// Sweep along a displacement over normalized time `[0, 1]`.
    pub fn shape_cast(
        &self,
        pose: &Isometry<Real>,
        delta: &Vector<Real>,
        shape: &dyn Shape,
        filter: QueryFilter<'_>,
    ) -> Option<(ColliderHandle, ShapeCastHit)> {
        self.queries.cast_shape(
            &self.bodies,
            &self.colliders,
            pose,
            delta,
            shape,
            ShapeCastOptions::with_max_time_of_impact(1.),
            filter,
        )
    }
    /// Lists filtered colliders intersecting the posed shape, sorted by raw handle parts.
    pub fn overlap(
        &self,
        pose: &Isometry<Real>,
        shape: &dyn Shape,
        filter: QueryFilter<'_>,
    ) -> Vec<ColliderHandle> {
        let mut hits = Vec::new();
        self.queries.intersections_with_shape(
            &self.bodies,
            &self.colliders,
            pose,
            shape,
            filter,
            |h| {
                hits.push(h);
                true
            },
        );
        hits.sort_by_key(|h| h.into_raw_parts());
        hits
    }
}

/// A passive simulation can run directly in a rules driver. Games with commands
/// can own a World instead and call World::step after applying their inputs.
impl amper_core::Rules for World {
    type Config = Snapshot;
    type Input = ();
    type Event = CollisionEvent;

    fn new(initial: &Snapshot, _seed: u64) -> Self {
        Self::restore(initial)
    }

    fn step(&mut self, _inputs: &[()], events: &mut Vec<Self::Event>) {
        World::step(self, events);
    }

    fn tick(&self) -> amper_core::Tick {
        self.tick
    }

    fn hash(&self) -> u64 {
        self.snapshot().hash()
    }
}

/// Selects how [`World::spawn`] drives a body and whether it senses overlaps.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub enum Body2D {
    /// Fixed body for stationary geometry.
    StaticBody2D,
    /// Dynamic body driven by forces and contacts.
    RigidBody2D,
    /// Position-controlled kinematic body suitable for a sliding character.
    CharacterBody2D,
    /// Fixed sensor that reports overlaps without blocking movement.
    Area2D,
}

impl World {
    /// Inserts a body at the given metre-based pose with one collider and gives back both handles. Synchronize queries before casting in the same tick.
    pub fn spawn(
        &mut self,
        kind: Body2D,
        pose: Isometry<Real>,
        collider: ColliderBuilder,
    ) -> (RigidBodyHandle, ColliderHandle) {
        let builder = match kind {
            Body2D::StaticBody2D | Body2D::Area2D => RigidBodyBuilder::fixed(),
            Body2D::RigidBody2D => RigidBodyBuilder::dynamic(),
            Body2D::CharacterBody2D => RigidBodyBuilder::kinematic_position_based(),
        };
        let body = self.bodies.insert(builder.position(pose));
        let shape = self.attach(
            body,
            if matches!(kind, Body2D::Area2D) {
                collider.sensor(true)
            } else {
                collider
            },
        );
        (body, shape)
    }

    /// Allow landing on the collider's local negative Y side.
    pub fn set_one_way(&mut self, h: ColliderHandle, enabled: bool) {
        let collider = &mut self.colliders[h];
        let mut hooks = collider.active_hooks();
        hooks.set(ActiveHooks::MODIFY_SOLVER_CONTACTS, enabled);
        collider.set_active_hooks(hooks);
        if enabled {
            self.one_way.insert(h.into_raw_parts());
        } else {
            self.one_way.remove(&h.into_raw_parts());
        }
    }
}

struct Platforms<'a>(&'a BTreeSet<(u32, u32)>);
impl PhysicsHooks for Platforms<'_> {
    fn modify_solver_contacts(&self, ctx: &mut ContactModificationContext<'_>) {
        let up = -Vector::y();
        let normal = if self.0.contains(&ctx.collider1.into_raw_parts()) {
            up
        } else if self.0.contains(&ctx.collider2.into_raw_parts()) {
            ctx.colliders[ctx.collider1].rotation().inverse()
                * (ctx.colliders[ctx.collider2].rotation() * -up)
        } else {
            return;
        };
        ctx.update_as_oneway_platform(&normal, std::f32::consts::FRAC_PI_4);
    }
}
