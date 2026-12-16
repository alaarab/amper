//! Fixed-tick 3D physics for Amper rules.
use rapier::{
    parry::query::{ShapeCastHit, ShapeCastOptions},
    prelude::*,
};
pub use rapier3d as rapier;
use serde::{Deserialize, Serialize};
use std::sync::Mutex;
pub mod character;
pub mod dim2;
pub mod scene;

#[derive(Default, Serialize, Deserialize)]
pub struct World {
    pub bodies: RigidBodySet,
    pub colliders: ColliderSet,
    pub joints: ImpulseJointSet,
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
    pub fn hash(&self) -> u64 {
        let mut h = amper_core::Hasher64::new();
        h.bytes(&self.0);
        h.finish()
    }
}

impl World {
    pub fn new() -> Self {
        Self {
            gravity: vector![0., -9.81, 0.],
            ..Self::default()
        }
    }
    pub fn tick(&self) -> amper_core::Tick {
        self.tick
    }
    pub fn snapshot(&self) -> Snapshot {
        Snapshot(postcard::to_allocvec(self).expect("serialize physics"))
    }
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

    pub fn remove_collider(&mut self, id: ColliderHandle) -> Option<Collider> {
        let collider = self
            .colliders
            .remove(id, &mut self.islands, &mut self.bodies, true)?;
        self.sync_queries();
        Some(collider)
    }

    pub fn attach(&mut self, parent: RigidBodyHandle, collider: ColliderBuilder) -> ColliderHandle {
        self.colliders.insert_with_parent(
            collider
                .active_collision_types(ActiveCollisionTypes::all())
                .active_events(ActiveEvents::COLLISION_EVENTS),
            parent,
            &mut self.bodies,
        )
    }
    /// Call after batched edits to query before the next step.
    pub fn sync_queries(&mut self) {
        self.bodies
            .propagate_modified_body_positions_to_colliders(&mut self.colliders);
        self.queries.update(&self.colliders)
    }
    /// Advance one 60 Hz Rules tick. Sensor events report trigger transitions.
    pub fn step(&mut self, out: &mut Vec<CollisionEvent>) {
        let events = Events::default();
        self.pipeline.step(
            &self.gravity,
            &IntegrationParameters {
                dt: 1. / 60.,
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
            &(),
            &events,
        );
        out.extend(events.0.into_inner().unwrap());
        self.tick = self.tick.wrapping_add(1);
    }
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
