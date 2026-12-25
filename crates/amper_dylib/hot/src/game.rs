use super::api::*;
use amper_physics::{
    World,
    rapier::{control::KinematicCharacterController, prelude::*},
};
use std::{
    collections::{BTreeMap as Map, VecDeque},
    ops::Bound::*,
    sync::atomic::{AtomicU64, Ordering},
};

#[derive(Default, Clone)]
struct Entity {
    members: Vec<Id>,
    // Scene attachments follow motion without taking gameplay group ownership.
    attached: Vec<Id>,
    inherited_rotation: bool,
    // A copied scene attachment remains a rotating edge even when it becomes
    // an owned member of a gameplay prefab.
    follows_rotation: bool,
    animation_parent: Option<Id>,
    source: std::sync::Arc<Map<Id, Vec<u8>>>,
    pos: V,
    facing: Option<[f32; 4]>,
    parts: Map<Id, Vec<u8>>,
    visual: Option<(V, V)>,
    body: Option<(u32, V)>,
    imported: Option<std::sync::Arc<(RigidBody, Vec<ColliderBuilder>)>>,
    captured_rotation: Option<Rotation<f32>>,
    // Gameplay boxes normally supply a rotation delta. Bound attachments
    // instead carry the full world orientation, including after detaching.
    absolute_body_rotation: bool,
    handle: Option<RigidBodyHandle>,
    animation: Animation,
    rig: RigState,
}
#[derive(Clone, Default)]
struct Animation {
    clip: Id,
    phase: f32,
    from: V,
    time: f32,
    duration: f32,
    params: Map<Id, f32>,
    offset: V,
}
impl Animation {
    fn advance(&mut self, dt: f32, clips: &Map<Id, (V, f32)>) {
        let Some(&(distance, hz)) = clips.get(&self.clip) else {
            return;
        };
        self.phase = (self.phase + dt * hz * self.params.get(&RATE).unwrap_or(&1.)).rem_euclid(1.);
        let gain =
            (self.phase * std::f32::consts::TAU).sin() * self.params.get(&WEIGHT).unwrap_or(&1.);
        self.time += dt;
        let t = if self.duration > 0. {
            (self.time / self.duration).min(1.)
        } else {
            1.
        };
        self.offset = std::array::from_fn(|i| self.from[i] * (1. - t) + distance[i] * gain * t);
    }
}
#[derive(Default, Clone)]
struct Simulation {
    entities: Map<Id, Entity>,
    prefabs: Map<Id, Vec<Entity>>,
    labels: std::sync::Arc<Map<(Id, usize), String>>,
    layouts: Map<Id, (u32, usize)>,
    clips: Map<Id, (V, f32)>,
    events: VecDeque<(Id, Vec<u8>)>,
    sounds: Vec<Id>,
    authored: Map<Id, (Id, V)>,

    elapsed: f32,
}
impl Simulation {
    // Evaluate visual motion without baking clip offsets into physical poses.
    fn offset(&self, e: &Entity) -> V {
        let mut value = e.animation.offset;
        let mut parent = e.animation_parent;
        for _ in 0..self.entities.len() {
            let Some(p) = parent.and_then(|id| self.entities.get(&id)) else {
                break;
            };
            value = std::array::from_fn(|i| value[i] + p.animation.offset[i]);
            parent = p.animation_parent;
        }
        value
    }
}
pub(crate) struct Gameplay {
    log: Journal,
    sim: Simulation,
    world: World,
    input: Map<Id, [f32; 5]>,
}
impl Default for Gameplay {
    fn default() -> Self {
        Self {
            log: Journal::default(),
            sim: Simulation::default(),
            world: World::new(),
            input: Map::new(),
        }
    }
}
impl Clone for Gameplay {
    fn clone(&self) -> Self {
        Self {
            log: Journal::default(),
            sim: self.sim.clone(),
            world: World::restore(&self.world.snapshot()),
            input: self.input.clone(),
        }
    }
}
#[derive(Clone, Default)]
pub struct RigState {
    pub clip: String,
    pub speed: f32,
    pub blend: f32,
    pub params: Map<String, f32>,
    pub token: (Id, u64),
}
pub struct Visual {
    pub position: V,
    pub rotation: [f32; 4],
    pub scale: V,
    pub color: V,
}
impl super::Reload {
    /// Named playback or parameter writes require a real host binding.
    pub fn validate_rigs(&self, bindings: impl IntoIterator<Item = Id>) -> Result<(), String> {
        let sim = &self.game.sim;
        let bound: std::collections::BTreeSet<_> = bindings
            .into_iter()
            .filter_map(|hash| sim.authored.get(&hash).map(|(id, _)| *id))
            .collect();
        for (id, entity) in &sim.entities {
            if (!entity.rig.clip.is_empty() || !entity.rig.params.is_empty()) && !bound.contains(id)
            {
                return Err(format!(
                    "Missing rig for entity {id}. Check rigs.json or use a translation clip."
                ));
            }
        }
        Ok(())
    }
    pub fn rig(&self, hash: Id) -> Option<&RigState> {
        let id = self.game.sim.authored.get(&hash)?.0;
        Some(&self.game.sim.entities.get(&id)?.rig)
    }
    fn orientation(&self, e: &Entity) -> Option<[f32; 4]> {
        let q = self.game.world.bodies.get(e.handle?)?.rotation();
        Some([q.i, q.j, q.k, q.w])
    }
    /// Imported poses are absolute. Gameplay boxes start upright, so their
    /// orientation is a delta relative to the authored mesh or rig facing.
    pub fn rotation(&self, hash: Id) -> Option<[f32; 4]> {
        let id = self.game.sim.authored.get(&hash)?.0;
        self.effective_rotation(self.game.sim.entities.get(&id)?)
    }
    fn effective_rotation(&self, entity: &Entity) -> Option<[f32; 4]> {
        let Some(rotation) = self.orientation(entity) else {
            return entity.facing.filter(|_| entity.inherited_rotation);
        };
        if entity.imported.is_some() || entity.absolute_body_rotation {
            return Some(rotation);
        }
        let [x, y, z, w] = rotation;
        let [a, b, c, d] = entity.facing.unwrap_or([0., 0., 0., 1.]);
        use amper_physics::rapier::na::Quaternion;
        let q = Quaternion::new(w, x, y, z) * Quaternion::new(d, a, b, c);
        Some([q.i, q.j, q.k, q.w])
    }
    pub fn visuals(&self) -> impl Iterator<Item = Visual> + '_ {
        self.game.sim.entities.values().filter_map(|e| {
            let (scale, color) = e.visual?;
            let offset = self.game.sim.offset(e);
            Some(Visual {
                position: std::array::from_fn(|i| e.pos[i] + offset[i]),
                rotation: self
                    .effective_rotation(e)
                    .or(e
                        .facing
                        .filter(|_| e.follows_rotation || e.inherited_rotation))
                    .unwrap_or([0., 0., 0., 1.]),
                scale,
                color,
            })
        })
    }
    pub fn sounds(&mut self) -> impl Iterator<Item = Id> + '_ {
        self.game.sim.sounds.drain(..)
    }
    pub fn action(&mut self, key: Id, value: f32) {
        if value.is_finite() {
            self.actions.insert(key, [value, 0., 0., 0., 0.]);
        }
    }
    pub fn binding(&mut self, key: Id, held: bool, axis: [f32; 2], pressed: u32, released: u32) {
        if axis.iter().all(|x| x.is_finite()) {
            self.actions.insert(
                key,
                [
                    f32::from(held),
                    axis[0],
                    axis[1],
                    pressed as f32,
                    released as f32,
                ],
            );
        }
    }
    pub fn hidden(&self, hash: Id) -> bool {
        self.game
            .sim
            .authored
            .get(&hash)
            .is_some_and(|(id, _)| !self.game.sim.entities.contains_key(id))
    }
}
pub(super) unsafe extern "C" fn dispatch(
    ctx: *mut std::ffi::c_void,
    op: u32,
    p: *mut Packet,
) -> bool {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // SAFETY: Reload lends these two exclusive pointers for one synchronous request.
        unsafe { (&mut *ctx.cast::<Gameplay>()).apply(op, &mut *p) }.is_some()
    }))
    .unwrap_or(false)
}
impl Gameplay {
    pub fn sync(&mut self, items: &[super::Instance]) {
        let live: std::collections::BTreeSet<_> = items.iter().map(|i| i.id_hash).collect();
        let removed: Vec<_> = self
            .sim
            .authored
            .keys()
            .filter(|k| !live.contains(k))
            .copied()
            .collect();
        for k in removed {
            self.forget(k);
        }
        for i in items {
            if let Some((id, old)) = self.sim.authored.get_mut(&i.id_hash) {
                let id = *id;
                let delta: V = std::array::from_fn(|j| i.position[j] - old[j]);
                *old = i.position;
                if delta != [0.; 3]
                    && let Some(e) = self.sim.entities.get(&id)
                {
                    // Each authored position already includes the parent delta.
                    self.place_one(id, std::array::from_fn(|j| e.pos[j] + delta[j]));
                }
            } else {
                let id = self.spawn(Entity {
                    pos: i.position,
                    ..Default::default()
                });
                self.sim.authored.insert(i.id_hash, (id, i.position));
            }
        }
    }
    pub fn forget(&mut self, k: Id) {
        if let Some((id, _)) = self.sim.authored.remove(&k) {
            self.remove(id);
        }
    }
    pub fn begin(&mut self, actions: &Map<Id, [f32; 5]>, input: i32, migrating: bool) {
        self.log = Journal {
            migrating,
            labels: self.sim.labels.clone(),
            layouts: self.sim.layouts.clone(),
            clips: self.sim.clips.clone(),
            events: self.sim.events.clone(),
            sound_count: self.sim.sounds.len(),
            ..Default::default()
        };
        self.input.clone_from(actions);
        for bit in 0..5 {
            self.input.insert(
                1 << bit,
                [f32::from(input & (1 << bit) != 0), 0., 0., 0., 0.],
            );
        }
    }
    pub fn validate(&self, items: &[super::Instance]) -> Result<(), String> {
        let valid = |x: f32| x.is_finite() && x.abs() <= 1.0e12;
        if !items.iter().flat_map(|i| i.position).all(valid)
            || !self.sim.entities.values().flat_map(|e| e.pos).all(valid)
        {
            return Err("Invalid game transform".into());
        }
        Ok(())
    }
    pub fn finish(&mut self, dt: f32, items: &mut [super::Instance]) {
        let log = std::mem::take(&mut self.log);
        if log.migrating {
            self.sim.sounds.truncate(log.sound_count);
            self.sim.events = log.events;
        }
        for (h, impulse) in log.impulses {
            if let Some(rb) = self.world.bodies.get_mut(h) {
                rb.apply_impulse(impulse, true);
            }
        }
        // Keep the pre-step frame for each body that carries scene children.
        let frames: Map<_, _> = self
            .sim
            .entities
            .iter()
            .filter_map(|(id, e)| {
                if e.attached.is_empty() && e.members.is_empty() {
                    return None;
                }
                Some((
                    *id,
                    (
                        Vector::from(e.pos),
                        *self.world.bodies.get(e.handle?)?.rotation(),
                    ),
                ))
            })
            .collect();
        self.sim.elapsed += dt.min(0.25);
        for _ in 0..16 {
            if self.sim.elapsed < 1. / 60. {
                break;
            }
            self.sim.elapsed -= 1. / 60.;
            self.world.step(&mut vec![]);
        }
        for e in self.sim.entities.values_mut() {
            if let Some(h) = e.handle {
                let rb = &mut self.world.bodies[h];
                // Constrain the solver to the same finite domain accepted at entry.
                if rb
                    .translation()
                    .iter()
                    .all(|x| x.is_finite() && x.abs() <= 1.0e12)
                {
                    e.pos = (*rb.translation()).into();
                } else {
                    rb.set_translation(e.pos.into(), true);
                    rb.set_linvel(Vector::zeros(), true);
                }
                rb.reset_forces(false);
            }
            e.animation.advance(dt, &self.sim.clips);
        }
        if !frames.is_empty() {
            // A body carries each direct child once. Measure its final motion only
            // after the parent has carried the body's own solver displacement.
            let nested: std::collections::BTreeSet<_> = self
                .sim
                .entities
                .values()
                .flat_map(|e| e.members.iter().chain(&e.attached))
                .copied()
                .collect();
            let mut pending: Vec<_> = self
                .sim
                .entities
                .iter()
                .filter(|(id, e)| {
                    (!e.members.is_empty() || !e.attached.is_empty()) && !nested.contains(id)
                })
                .map(|(&id, e)| (id, Vector::from(e.pos), Rotation::identity()))
                .collect();
            while let Some((id, origin, inherited)) = pending.pop() {
                let e = &self.sim.entities[&id];
                let to = Vector::from(e.pos);
                let (from, turn) = if let Some((before, old)) = frames.get(&id) {
                    let rotation = self.world.bodies[e.handle.unwrap()].rotation();
                    (
                        *before,
                        if rotation == old {
                            Rotation::identity()
                        } else {
                            rotation * old.inverse()
                        },
                    )
                } else {
                    (origin, inherited)
                };
                let children: Vec<_> = e.members.iter().chain(&e.attached).copied().collect();
                for child in children {
                    let Some(e) = self.sim.entities.get(&child) else {
                        continue;
                    };
                    let pos = Vector::from(e.pos);
                    let rotation = if e.follows_rotation {
                        turn
                    } else {
                        Rotation::identity()
                    };
                    if !e.attached.is_empty() || !e.members.is_empty() {
                        pending.push((child, pos, rotation));
                    }
                    if rotation != Rotation::identity() {
                        self.rotate_child(child, rotation);
                    }
                    if from != to || rotation != Rotation::identity() {
                        self.place_one(child, (to + rotation * (pos - from)).into());
                    }
                }
            }
        }
        for i in items {
            if let Some((id, _)) = self.sim.authored.get(&i.id_hash)
                && let Some(e) = self.sim.entities.get(id)
            {
                let offset = self.sim.offset(e);
                i.offset = std::array::from_fn(|j| e.pos[j] - i.position[j] + offset[j]);
            }
        }
    }
    fn spawn(&mut self, mut e: Entity) -> Id {
        static NEXT_ID: AtomicU64 = AtomicU64::new(1);
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        e.handle = None;
        self.sim.entities.insert(id, e);
        self.log.touched.insert(id, None);
        self.attach(id);
        id
    }
    fn attach(&mut self, id: Id) {
        let e = self.sim.entities.get_mut(&id).unwrap();
        if let Some(spec) = &e.imported {
            let mut body = spec.0.clone();
            if let Some(rotation) = e.captured_rotation {
                body.set_rotation(rotation, false);
            }
            body.user_data = id.into();
            body.set_translation(e.pos.into(), true);
            let h = self.world.bodies.insert(body);
            for c in &spec.1 {
                self.world.attach(h, c.clone());
            }
            e.handle = Some(h);
            self.world.sync_queries();
            return;
        }
        let Some((kind, [x, y, z])) = e.body else {
            return;
        };
        let builder = match kind {
            FIXED => RigidBodyBuilder::fixed(),
            DYNAMIC => RigidBodyBuilder::dynamic(),
            _ => RigidBodyBuilder::kinematic_position_based(),
        };
        let h = self.world.bodies.insert(
            builder
                .position(Isometry::from_parts(
                    e.pos.into(),
                    e.captured_rotation.unwrap_or_default(),
                ))
                .user_data(id.into())
                .build(),
        );
        self.world.attach(h, ColliderBuilder::cuboid(x, y, z));
        e.handle = Some(h);
        self.world.sync_queries();
    }
    fn remove(&mut self, id: Id) -> Option<()> {
        if let Some(h) = self.sim.entities.remove(&id)?.handle {
            self.world.remove_body(h);
        }
        Some(())
    }
    // Group ownership is a tree by construction. Instancing always allocates fresh IDs.
    fn descendants(&self, id: Id) -> Option<Vec<Id>> {
        let mut ids = self.sim.entities.get(&id)?.members.clone();
        let mut cursor = 0;
        while cursor < ids.len() {
            if let Some(e) = self.sim.entities.get(&ids[cursor]) {
                ids.extend_from_slice(&e.members);
            }
            cursor += 1;
        }
        ids.retain(|child| self.sim.entities.contains_key(child));
        Some(ids)
    }
    fn rotate_child(&mut self, id: Id, turn: Rotation<f32>) {
        let e = self.sim.entities.get_mut(&id).unwrap();
        if let Some(h) = e.handle {
            let rb = &mut self.world.bodies[h];
            rb.set_rotation(turn * rb.rotation(), true);
        } else {
            let [x, y, z, w] = e.facing.unwrap_or([0., 0., 0., 1.]);
            let q = turn.into_inner() * amper_physics::rapier::na::Quaternion::new(w, x, y, z);
            e.facing = Some([q.i, q.j, q.k, q.w]);
            e.inherited_rotation = true;
        }
    }
    fn moving_children(&self, id: Id) -> Option<Vec<Id>> {
        let mut ids = self.descendants(id)?;
        ids.extend_from_slice(&self.sim.entities.get(&id)?.attached);
        let mut cursor = 0;
        while cursor < ids.len() {
            if let Some(e) = self.sim.entities.get(&ids[cursor]) {
                ids.extend_from_slice(&e.attached);
            }
            cursor += 1;
        }
        ids.retain(|id| self.sim.entities.contains_key(id));
        Some(ids)
    }
    fn place(&mut self, id: Id, pos: V) -> Option<()> {
        let e = self.sim.entities.get(&id)?;
        if e.members.is_empty() && e.attached.is_empty() {
            return self.place_one(id, pos);
        }
        self.transform_group(id, pos, [0.; 3], [1.; 3])
    }
    fn transform_group(&mut self, id: Id, pos: V, angles: V, scale: V) -> Option<()> {
        let origin = Vector::from(self.sim.entities.get(&id)?.pos);
        let rotation = Rotation::from_euler_angles(angles[0], angles[1], angles[2]);
        let mut updates = Vec::new();
        for child in self.moving_children(id)? {
            let offset = Vector::from(self.sim.entities[&child].pos) - origin;
            let point = Vector::from(pos) + rotation * offset.component_mul(&Vector::from(scale));
            if point.iter().any(|x| !x.is_finite() || x.abs() > 1e8) {
                return None;
            }
            updates.push((child, point.into()));
        }
        let mut moved_body = false;
        for (child, point) in updates {
            self.remember(TELEPORT, child, 0);
            if angles != [0.; 3] && self.sim.entities[&child].follows_rotation {
                self.rotate_child(child, rotation);
            }
            moved_body |= self.write_position(child, point)?;
        }
        moved_body |= self.write_position(id, pos)?;
        if moved_body {
            self.sync_positions();
        }
        Some(())
    }
    fn place_one(&mut self, id: Id, pos: V) -> Option<()> {
        if self.write_position(id, pos)? {
            self.sync_positions();
        }
        Some(())
    }
    // Return whether the caller needs to refresh spatial queries.
    fn write_position(&mut self, id: Id, pos: V) -> Option<bool> {
        let e = self.sim.entities.get_mut(&id)?;
        e.pos = pos;
        if let Some(h) = e.handle {
            self.world.bodies[h].set_translation(pos.into(), true);
        }
        Some(e.handle.is_some())
    }
    fn sync_positions(&mut self) {
        #[cfg(test)]
        {
            self.log.pose_syncs += 1;
        }
        self.world.sync_queries();
    }
    fn apply(&mut self, op: u32, p: &mut Packet) -> Option<()> {
        let (id, k, n) = (p.entity, p.key, p.len as usize);
        if n > 256
            || !p
                .a
                .into_iter()
                .chain(p.b)
                .chain([p.value])
                .all(|x| x.is_finite() && x.abs() <= 1.0e8)
        {
            return None;
        }
        if op == BODY
            && let Some(e) = self.sim.entities.get(&id)
            && e.body == Some((k as u32, p.a))
            && k <= 2
        {
            return Some(());
        }
        self.remember(op, id, k);
        let s = &mut self.sim;
        match op {
            REGISTER if k != 0 && n > 0 && p.version > 0 => {
                if let Some(&(v, size)) = s.layouts.get(&k) {
                    if (v, size) == (p.version, n) {
                        return Some(());
                    }
                    if p.version <= v {
                        return None;
                    }
                    for (id, e) in &s.entities {
                        if e.parts.contains_key(&k) {
                            self.log
                                .touched
                                .entry(*id)
                                .or_insert_with(|| Some(e.clone()));
                        }
                    }
                    for (key, group) in &s.prefabs {
                        if group.iter().any(|e| e.parts.contains_key(&k)) {
                            self.log
                                .templates
                                .entry(*key)
                                .or_insert_with(|| Some(group.clone()));
                        }
                    }
                    let mut columns: Vec<_> = s
                        .entities
                        .values_mut()
                        .chain(s.prefabs.values_mut().flatten())
                        .filter_map(|e| e.parts.get_mut(&k))
                        .collect();
                    resize_columns(&mut columns, n);
                    std::sync::Arc::make_mut(&mut s.labels).retain(|(kind, _), _| *kind != k);
                }
                s.layouts.insert(k, (p.version, n));
            }
            FIELD if self.log.migrating => {
                let offset = usize::try_from(id).ok()?;
                let label = std::str::from_utf8(p.payload()).ok()?.trim();
                if offset >= s.layouts.get(&k)?.1
                    || label.is_empty()
                    || label.chars().any(char::is_control)
                {
                    return None;
                }
                std::sync::Arc::make_mut(&mut s.labels).insert((k, offset), label.to_owned());
            }
            ADD | SET => {
                let &(version, size) = s.layouts.get(&k)?;
                let e = s.entities.get_mut(&id)?;
                if e.source.contains_key(&k) {
                    return None;
                }
                let parts = &mut e.parts;
                if n != size || p.version != version || parts.contains_key(&k) != (op == SET) {
                    return None;
                }
                parts.insert(k, p.payload().to_vec());
            }
            GET => {
                let e = s.entities.get(&id)?;
                if let Some(bytes) = e.source.get(&k) {
                    let chunk = bytes.chunks(256).nth(p.version as usize)?;
                    p.version = 1;
                    p.value = bytes.len() as f32;
                    *p = p.bytes(chunk)?;
                    return Some(());
                }
                let bytes = e.parts.get(&k)?;
                p.version = s.layouts.get(&k)?.0;
                *p = p.bytes(bytes)?;
            }
            REMOVE => {
                s.entities.get_mut(&id)?.parts.remove(&k)?;
            }
            NEXT => {
                p.entity = *s
                    .entities
                    .range((Excluded(id), Unbounded))
                    .find(|(_, e)| k == 0 || e.parts.contains_key(&k) || e.source.contains_key(&k))?
                    .0
            }
            VALID => {
                s.entities.get(&id)?;
            }
            SCENE => {
                p.entity = s.authored.get(&k)?.0;
                s.entities.get(&p.entity)?;
            }
            SPAWN => {
                p.entity = self.spawn(Entity {
                    pos: p.a,
                    ..Default::default()
                })
            }
            DESPAWN => {
                let members = self.descendants(id)?;
                for child in members {
                    self.remember(DESPAWN, child, 0);
                    self.remove(child);
                }
                self.remove(id)?;
            }
            PREFAB | PREFAB_MEMBER => {
                let mut ids = vec![id];
                ids.extend(self.moving_children(id)?);
                let s = &mut self.sim;
                let group = if op == PREFAB {
                    s.prefabs.entry(k).or_default()
                } else {
                    s.prefabs.get_mut(&k)?
                };
                if op == PREFAB {
                    group.clear();
                } else {
                    let index = group.len() as Id;
                    group[0].members.push(index);
                }
                let indices: Map<_, _> = ids
                    .iter()
                    .enumerate()
                    .map(|(i, id)| (*id, (group.len() + i) as Id))
                    .collect();
                for source in ids {
                    let mut template = s.entities[&source].clone();
                    template.captured_rotation = template
                        .handle
                        .take()
                        .map(|h| *self.world.bodies[h].rotation());
                    template.rig = RigState::default();
                    // Scene links become owned children in an independent template.
                    template.members = template
                        .members
                        .iter()
                        .chain(&template.attached)
                        .filter_map(|member| indices.get(member).copied())
                        .collect();
                    template.attached.clear();
                    template.animation_parent = None;
                    group.push(template);
                }
            }
            INSTANCE => {
                let mut group = s.prefabs.get(&k)?.clone();
                let origin = group.first()?.pos;
                for e in &mut group {
                    // Captures retain world orientation and scale. Rebase only
                    // the origin when instantiating the captured group.
                    let at = |pos: V| amper_edit::Transform::at(pos.into());
                    e.pos = at(e.pos)
                        .relative_to(at(origin))
                        .in_frame(Some(at(p.a)), None)
                        .translation
                        .to_array();
                    if e.pos.iter().any(|x| x.abs() > 1e8) {
                        return None;
                    }
                }
                let mut ids = vec![0; group.len()];
                for (index, mut e) in group.into_iter().enumerate().rev() {
                    for child in &mut e.members {
                        *child = ids[*child as usize];
                    }
                    let members = e.members.clone();
                    ids[index] = self.spawn(e);
                    for child in members {
                        if let Some(e) = self.sim.entities.get_mut(&child)
                            && e.follows_rotation
                        {
                            e.animation_parent = Some(ids[index]);
                        }
                    }
                }
                p.entity = ids[0];
            }
            MEMBER => {
                let child = *s.entities.get(&id)?.members.get(usize::try_from(k).ok()?)?;
                s.entities.get(&child)?;
                p.entity = child;
            }
            POSITION => p.a = s.entities.get(&id)?.pos,
            TELEPORT => self.place(id, p.a)?,
            GROUP_OFFSETS if p.b.iter().all(|v| *v > 0.) => {
                let pos = s.entities.get(&id)?.pos;
                self.transform_group(id, pos, p.a, p.b)?;
            }
            VISUAL if p.a.iter().all(|x| *x > 0.) => {
                s.entities.get_mut(&id)?.visual = Some((p.a, p.b))
            }
            BODY if k <= 2 && p.a.iter().all(|x| *x > 0.) => {
                let e = s.entities.get_mut(&id)?;
                let absolute = e
                    .handle
                    .take()
                    .and_then(|h| self.world.remove_body(h))
                    .filter(|_| e.absolute_body_rotation)
                    .map(|body| *body.rotation());
                e.imported = None;
                e.body = Some((k as u32, p.a));
                e.absolute_body_rotation =
                    absolute.is_some() || e.follows_rotation || e.inherited_rotation;
                e.captured_rotation = absolute.or_else(|| {
                    e.facing
                        .filter(|_| e.absolute_body_rotation)
                        .map(|[x, y, z, w]| {
                            Rotation::new_normalize(amper_physics::rapier::na::Quaternion::new(
                                w, x, y, z,
                            ))
                        })
                });
                self.attach(id);
            }
            FORCE => {
                let h = s.entities.get(&id)?.handle?;
                let rb = self.world.bodies.get(h)?;
                if !rb.is_dynamic() {
                    return None;
                }
                self.log.impulses.push((h, Vector::from(p.a) * p.value));
            }
            MOVE => {
                let e = s.entities.get(&id)?;
                let (CHARACTER, [x, y, z]) = e.body? else {
                    return None;
                };
                let h = e.handle?;
                let rb = &self.world.bodies[h];
                let motion = KinematicCharacterController::default().move_shape(
                    p.value.max(0.0001),
                    &self.world.bodies,
                    &self.world.colliders,
                    self.world.queries(),
                    &Cuboid::new(vector![x, y, z]),
                    rb.position(),
                    p.a.into(),
                    QueryFilter::default()
                        .exclude_rigid_body(h)
                        .exclude_sensors()
                        .groups(self.world.colliders[*rb.colliders().first()?].collision_groups()),
                    |_| {},
                );
                p.a = (rb.translation() + motion.translation).into();
                p.value = f32::from(motion.grounded);
                self.place(id, p.a)?;
            }
            RAY if p.value > 0. => {
                let mut filter = QueryFilter::default();
                if id != 0 {
                    filter = filter.exclude_rigid_body(s.entities.get(&id)?.handle?);
                }
                let dir = Vector::from(p.b).try_normalize(0.00001)?;
                let ray = Ray::new(p.a.into(), dir);
                let (c, hit) = self.world.raycast(&ray, p.value, filter)?;
                p.entity = self.world.bodies[self.world.colliders[c].parent()?].user_data as Id;
                p.value = hit.time_of_impact;
                p.a = ray.point_at(p.value).into();
                p.b = hit.normal.into();
            }
            ACTION => {
                let [held, x, y, pressed, released] = *self.input.get(&k)?;
                p.value = held;
                p.a = [x, y, 0.];
                p.b = [pressed, released, 0.];
            }
            CLIP if k != 0 => {
                s.clips.insert(k, (p.a, p.value));
            }
            PLAY | BLEND | PARAM if n > 0 => {
                let name = std::str::from_utf8(p.payload()).ok()?.to_owned();
                let rig = &mut s.entities.get_mut(&id)?.rig;
                if op == PARAM {
                    rig.params.insert(name, p.value);
                } else {
                    rig.clip = name;
                    rig.speed = p.a[0];
                    rig.blend = if op == PLAY { 0. } else { p.value.max(0.) };
                    rig.token = (id, rig.token.1.wrapping_add(1));
                }
            }
            PLAY | BLEND => {
                s.clips.get(&k)?;
                let a = &mut s.entities.get_mut(&id)?.animation;
                a.from = a.offset;
                a.time = 0.;
                a.phase = 0.;
                a.clip = k;
                a.duration = if op == PLAY { 0. } else { p.value };
            }
            PARAM if matches!(k, RATE | WEIGHT) => {
                s.entities.get_mut(&id)?.animation.params.insert(k, p.value);
            }
            SOUND if s.sounds.len() < 256 => s.sounds.push(k),
            SEND if s.events.len() < 4096 => s.events.push_back((k, p.payload().to_vec())),
            RECEIVE => {
                let index = s.events.iter().position(|(topic, _)| *topic == k)?;
                *p = p.bytes(&s.events.remove(index)?.1)?;
            }
            _ => return None,
        }
        Some(())
    }
}
#[derive(Default)]
struct Journal {
    #[cfg(test)]
    pose_syncs: usize,
    touched: Map<Id, Option<Entity>>,
    templates: Map<Id, Option<Vec<Entity>>>,
    labels: std::sync::Arc<Map<(Id, usize), String>>,
    layouts: Map<Id, (u32, usize)>,
    clips: Map<Id, (V, f32)>,
    events: VecDeque<(Id, Vec<u8>)>,
    sound_count: usize,
    physics: Option<amper_physics::Snapshot>,
    impulses: Vec<(RigidBodyHandle, Vector<f32>)>,
    migrating: bool,
}
impl Gameplay {
    fn remember(&mut self, op: u32, id: Id, key: Id) {
        let s = &self.sim;
        let log = &mut self.log;
        match op {
            ADD | SET | REMOVE | DESPAWN | BODY | TELEPORT | MOVE | VISUAL | PLAY | BLEND
            | PARAM => {
                log.touched
                    .entry(id)
                    .or_insert_with(|| s.entities.get(&id).cloned());
            }
            PREFAB | PREFAB_MEMBER => {
                log.templates
                    .entry(key)
                    .or_insert_with(|| s.prefabs.get(&key).cloned());
            }
            _ => {}
        }
        // Pose writes also change activation, pending poses and query state.
        // Capture once, before the first body or group member is touched.
        let changes_physics = match op {
            BODY => true,
            DESPAWN | TELEPORT | MOVE | GROUP_OFFSETS => {
                s.entities.get(&id).is_some_and(|e| e.handle.is_some())
            }
            INSTANCE => s.prefabs.get(&key).is_some_and(|group| {
                group
                    .iter()
                    .any(|e| e.body.is_some() || e.imported.is_some())
            }),
            _ => false,
        };
        if changes_physics && log.physics.is_none() {
            log.physics = Some(self.world.snapshot());
        }
    }
    pub fn abort(&mut self) {
        let log = std::mem::take(&mut self.log);
        if let Some(snapshot) = log.physics {
            self.world = World::restore(&snapshot);
        }
        self.sim.labels = log.labels;
        self.sim.layouts = log.layouts;
        self.sim.clips = log.clips;
        self.sim.events = log.events;
        self.sim.sounds.truncate(log.sound_count);
        for (key, old) in log.templates {
            if let Some(e) = old {
                self.sim.prefabs.insert(key, e);
            } else {
                self.sim.prefabs.remove(&key);
            }
        }
        for (id, old) in log.touched {
            if let Some(e) = old {
                self.sim.entities.insert(id, e);
            } else {
                self.sim.entities.remove(&id);
            }
        }
    }
}

fn set_body_rotation(body: &mut RigidBody, [x, y, z, w]: [f32; 4]) {
    body.set_rotation(
        Rotation::new_normalize(amper_physics::rapier::na::Quaternion::new(w, x, y, z)),
        true,
    );
}

impl super::Reload {
    /// Mirror authored fields and colliders. Preserve simulation between editor changes.
    pub fn document(&mut self, doc: amper_edit::Document) -> Result<(), String> {
        if self.document == doc && self.removed.is_empty() {
            self.frame_edits.clear();
            return Ok(());
        }
        // Changes are rare. Keep the last good scene until the full edit validates.
        let original = (
            self.instances.clone(),
            self.game.clone(),
            self.physical.clone(),
        );
        // Keep the accepted physics document intact for comparison. Removing a
        // target can invalidate a joint on an otherwise unchanged body.
        for name in &self.removed {
            if let Some(item) = self.instances.remove(name) {
                self.game.forget(item.id_hash);
            }
        }
        if let Err(e) = self.install_document(doc) {
            (self.instances, self.game, self.physical) = original;
            return Err(e);
        }
        self.frame_edits.clear();
        self.removed.clear();
        Ok(())
    }
    fn install_document(&mut self, doc: amper_edit::Document) -> Result<(), String> {
        use amper_physics::scene::{self, PhysicsComponent};
        // A conversion records the exact resolved destination, including
        // rounding. A later document edit invalidates that promise.
        let mut toggled = Map::new();
        let mut replaced = std::collections::BTreeSet::new();
        let mut resolved = Map::new();
        for (name, item) in &doc {
            if item.local {
                let t = amper_edit::tree::world(name, item, |p| {
                    doc.get(p).map(|e| (e.local, e.transform))
                });
                resolved.insert(name.as_str(), t);
                if !t.valid() {
                    return Err(format!("Invalid inherited transform on {name}"));
                }
            }
            if !self.removed.contains(name)
                && self
                    .document
                    .get(name)
                    .is_some_and(|old| old.local != item.local)
            {
                let pose = resolved.get(name.as_str()).unwrap_or(&item.transform);
                if self.frame_edits.get(name) == Some(pose)
                    && let Some(live) = self.live_frame(name)
                {
                    toggled.insert(name.as_str(), live);
                } else {
                    replaced.insert(name.as_str());
                }
            }
        }
        // Sample before sync moves either endpoint. Only explicitly edited
        // axes override the simulation on an existing attachment.
        let mut live_local = Map::new();
        for &name in resolved.keys() {
            if self.removed.contains(name) || !self.document.get(name).is_some_and(|e| e.local) {
                continue;
            }
            let old_parent = amper_edit::tree::parent(name, |p| self.document.contains_key(p));
            if old_parent != amper_edit::tree::parent(name, |p| doc.contains_key(p))
                || old_parent.is_some_and(|p| self.removed.contains(p))
            {
                continue;
            }
            if let (Some(frame), Some(parent)) = (self.live_frame(name), self.live_parent(name)) {
                live_local.insert(name, frame.relative_to(parent));
            }
        }
        self.scene(doc.iter().map(|(name, e)| {
            (
                name.clone(),
                resolved
                    .get(name.as_str())
                    .unwrap_or(&e.transform)
                    .translation
                    .to_array(),
            )
        }));
        // A frame replacement starts at the new authored pose. A toggle
        // keeps the live position exactly, even across rounding in sync.
        for &name in &replaced {
            let pose = resolved.get(name).unwrap_or(&doc[name].transform);
            let id = self.game.sim.authored[&key(name)].0;
            self.game.place_one(id, pose.translation.to_array());
        }
        for (&name, live) in &toggled {
            let id = self.game.sim.authored[&key(name)].0;
            self.game.place_one(id, live.translation.to_array());
        }
        let sim = &mut self.game.sim;
        let mut bodies = amper_edit::Document::new();

        for (id, _) in sim.authored.values() {
            if let Some(e) = sim.entities.get_mut(id) {
                e.attached.clear();
                e.animation_parent = None;
                e.follows_rotation = false;
            }
        }
        for (name, item) in &doc {
            let pose = resolved.get(name.as_str()).unwrap_or(&item.transform);
            if item.local
                && let Some(p) = amper_edit::tree::parent(name, |p| doc.contains_key(p))
            {
                let child = sim.authored[&key(name)].0;
                let parent = sim.authored[&key(p)].0;

                if let Some(e) = sim.entities.get_mut(&child) {
                    e.follows_rotation = true;
                    e.animation_parent = Some(parent);
                }
                if let Some(e) = sim.entities.get_mut(&parent) {
                    e.attached.push(child);
                }
            }
            let id = sim.authored[&key(name)].0;
            let Some(e) = sim.entities.get_mut(&id) else {
                continue;
            };
            // Detaching stops future motion but keeps the last simulated facing.
            // A subsequent authored rotation still replaces that facing.
            let changed_rotation = !item.local
                && !toggled.contains_key(name.as_str())
                && self
                    .document
                    .get(name)
                    .is_some_and(|old| old.local || old.transform.rotation != pose.rotation);
            if !item.local
                && self.document.get(name).is_some_and(|old| old.local)
                && e.handle.is_none()
            {
                e.inherited_rotation = true;
            }
            if let Some(live) = toggled.get(name.as_str()) {
                e.facing = Some(live.rotation.to_array());
            } else if changed_rotation || !e.inherited_rotation {
                // Detached visuals still consume facing after a World edit.
                e.facing = Some(pose.rotation.to_array());
            }
            // A detached gameplay body keeps its absolute live quaternion.
            // Replace that quaternion on the next authored World rotation.
            // A replaced frame also resets an imported body here, because an
            // unchanged physical definition keeps its handle below.
            let reset = if e.imported.is_some() {
                replaced.contains(name.as_str())
            } else {
                changed_rotation && e.absolute_body_rotation
            };
            if reset && let Some(h) = e.handle {
                set_body_rotation(&mut self.game.world.bodies[h], pose.rotation.to_array());
                self.game.world.sync_queries();
            }
            let mut source = Map::new();
            for (component, fields) in &item.components {
                source.insert(
                    key(component),
                    serde_json::to_vec(fields).map_err(|e| e.to_string())?,
                );
                for (field, value) in fields {
                    source.insert(
                        key(&format!("{component}.{field}")),
                        serde_json::to_vec(&value.value).map_err(|e| e.to_string())?,
                    );
                }
            }
            if source.keys().any(|k| e.parts.contains_key(k)) {
                return Err(format!("Component key collision on {name}"));
            }
            e.source = std::sync::Arc::new(source);
            let mut physical = item.clone();
            physical.transform = *pose;
            physical.local = false;
            physical.components.retain(|n, _| {
                matches!(n.as_str(), "RigidBody" | "Collider" | "Joint")
                    || n.starts_with("Collider:")
            });
            if !physical.components.is_empty() {
                bodies.insert(name.clone(), physical);
            }
        }
        // A same-name replacement also needs a fresh handle and attached joints.
        if self.physical != bodies
            || self
                .removed
                .iter()
                .any(|name| self.physical.contains_key(name))
        {
            // Validate all shapes, poses and joint targets before replacing any live handles.
            let (checked, handles) = scene::load(&bodies)?;
            let world = &mut self.game.world;
            // Keep unchanged handles and their contact and joint solver state.
            // These bodies skip every pose write in this block. A frame change
            // can resolve to the same definition, so `replaced` rows were
            // reset above and Local rows are rebound below. A verified toggle
            // keeps its simulated pose.
            let mut bound = Map::new();
            let mut previous = Map::new();
            for (name, old) in &self.physical {
                if let Some((id, _)) = sim.authored.get(&key(name))
                    && let Some(e) = sim.entities.get_mut(id)
                    && let Some(h) = e.handle
                {
                    if bodies.get(name) == Some(old) && e.imported.is_some() {
                        bound.insert(name.clone(), h);
                        continue;
                    }
                    e.handle = None;
                    e.imported = None;
                    if let Some(body) = world.remove_body(h) {
                        previous.insert(name, body);
                    }
                }
            }
            let unchanged: std::collections::BTreeSet<_> = bound.keys().cloned().collect();
            for (name, h) in handles {
                if unchanged.contains(&name) {
                    continue;
                }
                let id = sim.authored[&key(&name)].0;
                let e = sim.entities.get_mut(&id).unwrap();
                if let Some(old) = e.handle.take() {
                    world.remove_body(old);
                }
                let mut shapes = Vec::new();
                let mut body = checked.bodies[h].clone();
                body.user_data = id.into();
                body.set_translation(e.pos.into(), true);
                if e.inherited_rotation
                    && let Some([x, y, z, w]) = e.facing
                {
                    body.set_rotation(
                        Rotation::new_normalize(amper_physics::rapier::na::Quaternion::new(
                            w, x, y, z,
                        )),
                        false,
                    );
                }
                if let Some(old) = previous.get(&name)
                    && old.body_type() == body.body_type()
                {
                    if toggled.contains_key(name.as_str())
                        || (!replaced.contains(name.as_str())
                            && self.physical[&name].transform.rotation
                                == bodies[&name].transform.rotation)
                    {
                        body.set_rotation(*old.rotation(), false);
                    }
                    body.set_linvel(*old.linvel(), false);
                    body.set_angvel(*old.angvel(), false);
                }
                let handle = world.bodies.insert(body);
                for (component, fields) in &bodies[&name].components {
                    if component == "Collider" || component.starts_with("Collider:") {
                        let collider = scene::Collider::read(fields)?.builder()?;
                        world.attach(handle, collider.clone());
                        shapes.push(collider);
                    }
                }
                e.body = None;
                e.imported = Some(std::sync::Arc::new((checked.bodies[h].clone(), shapes)));
                e.handle = Some(handle);
                bound.insert(name, handle);
            }
            for (name, item) in &bodies {
                if let Some(fields) = item.components.get("Joint") {
                    let joint = scene::Joint::read(fields)?;
                    if unchanged.contains(name) && unchanged.contains(&joint.target) {
                        continue;
                    }
                    world
                        .joints
                        .insert(bound[name], bound[&joint.target], joint.build()?, true);
                }
            }
            world.sync_queries();
            self.physical = bodies;
        }
        // Sync applies authored deltas. Rebind changed local poses in parent-first
        // order against the live frame, including bodies retained on hot reload.
        // World replacements skip the Local loop but reset the live parent.
        let mut rebound = replaced.clone();
        for (name, pose) in &resolved {
            let item = &doc[*name];
            let previous = self.document.get(*name);
            let old_pose = previous.map(|old| {
                amper_edit::tree::world(name, old, |p| {
                    self.document.get(p).map(|e| (e.local, e.transform))
                })
            });
            let parent_id = amper_edit::tree::parent(name, |p| doc.contains_key(p));
            let same_edge =
                amper_edit::tree::parent(name, |p| self.document.contains_key(p)) == parent_id;
            let switching = toggled.contains_key(*name) && parent_id.is_some();
            // World gameplay bodies store a delta. Bake their effective
            // facing before the pose-preserving toggle skips the rebind.
            if switching {
                let rotation = toggled[*name].rotation.to_array();
                let id = self.game.sim.authored[&key(name)].0;
                if let Some(e) = self.game.sim.entities.get_mut(&id)
                    && e.imported.is_none()
                    && !e.absolute_body_rotation
                    && let Some(h) = e.handle
                {
                    set_body_rotation(&mut self.game.world.bodies[h], rotation);
                    e.absolute_body_rotation = true;
                    self.game.world.sync_queries();
                }
            }
            if !self.removed.contains(*name)
                && !parent_id.is_some_and(|p| rebound.contains(p) || self.removed.contains(p))
                && (switching
                    || (same_edge
                        && old_pose.as_ref() == Some(pose)
                        && previous
                            .is_some_and(|old| old.local && old.transform == item.transform)))
            {
                continue;
            }
            rebound.insert(*name);
            let world = if replaced.contains(*name) {
                *pose
            } else {
                let Some(parent) = self.live_parent_in(name, &doc) else {
                    continue;
                };
                let mut local = item.transform;
                if let Some(live) = live_local.get(name) {
                    if local.rotation == self.document[*name].transform.rotation {
                        local.rotation = live.rotation;
                    }
                    for axis in 0..3 {
                        if local.translation[axis]
                            == self.document[*name].transform.translation[axis]
                        {
                            local.translation[axis] = live.translation[axis];
                        }
                    }
                }
                parent.compose(local)
            };
            if !world.valid() {
                return Err(format!("Invalid live pose on {name}"));
            }
            let id = self.game.sim.authored[&key(name)].0;
            if let Some(e) = self.game.sim.entities.get_mut(&id) {
                e.facing = Some(world.rotation.to_array());
                e.inherited_rotation = world.rotation != pose.rotation;
                if let Some(h) = e.handle {
                    e.absolute_body_rotation = true;
                    set_body_rotation(&mut self.game.world.bodies[h], world.rotation.to_array());
                }
                self.game.place_one(id, world.translation.to_array());
                self.instances.get_mut(*name).unwrap().offset =
                    (world.translation - pose.translation).to_array();
            }
        }
        self.document = doc;
        Ok(())
    }
}

#[test]
fn unrelated_edits_keep_spinning_bodies() {
    use amper_physics::scene::{self, PhysicsComponent, Shape};
    let (_dir, mut reload) = super::tests::fixture();
    let mut doc = reload.document.clone();
    for name in ["ball", "other"] {
        let e = doc.entry(name.into()).or_default();
        e.components
            .insert("RigidBody".into(), scene::RigidBody::Dynamic.fields());
        e.components.insert(
            "Collider".into(),
            scene::Collider::new(Shape::Sphere(0.2)).fields(),
        );
    }
    reload.document(doc.clone()).unwrap();
    let hash = key("ball");
    let id = reload.game.sim.authored[&hash].0;
    let handle = reload.game.sim.entities[&id].handle.unwrap();
    let body = &mut reload.game.world.bodies[handle];
    body.set_angvel(Vector::y(), true);
    body.set_linvel(Vector::x(), true);
    body.set_rotation(Rotation::from_scaled_axis(Vector::z()), true);
    let q = reload.rotation(hash).unwrap();
    assert!(q[2] > 0.4);
    doc.get_mut("other").unwrap().components.insert(
        "Collider".into(),
        scene::Collider::new(Shape::Sphere(0.4)).fields(),
    );
    reload.document(doc).unwrap();
    assert_eq!(reload.rotation(hash), Some(q));
    let body = &reload.game.world.bodies[handle];
    assert_eq!(body.linvel(), &Vector::x());
    assert_eq!(body.angvel(), &Vector::y());
}

#[test]
fn staged_joint_target_removal_is_transactional() {
    use amper_physics::scene::{Constraint, Joint, PhysicsComponent, RigidBody};
    let (_dir, mut reload) = super::tests::fixture();
    let mut pair = reload.document.clone();
    pair.entry("anchor".into())
        .or_default()
        .components
        .insert("RigidBody".into(), RigidBody::Static.fields());
    let block = &mut pair.entry("block".into()).or_default().components;
    block.insert("RigidBody".into(), RigidBody::Dynamic.fields());
    block.insert(
        "Joint".into(),
        Joint {
            target: "anchor".into(),
            local: [0.; 3],
            remote: [0.; 3],
            constraint: Constraint::Hinge([0., 0., 1.]),
        }
        .fields(),
    );
    let baseline = reload.game.world.joints.len();
    reload.document(pair.clone()).unwrap();
    let anchor = key("anchor");
    let original = reload.game.sim.authored[&anchor].0;
    let mut dangling = pair.clone();
    dangling.remove("anchor");
    reload.stage_removal("anchor");
    let error = reload.document(dangling.clone()).unwrap_err();
    assert!(error.contains("missing body anchor"), "{error}");
    assert_eq!(reload.game.sim.authored[&anchor].0, original);
    assert_eq!(reload.game.world.joints.len(), baseline + 1);
    assert!(reload.document(dangling.clone()).is_err());
    // Recreate with the same fields. The new body must be bound to the old joint owner.
    reload.document(pair.clone()).unwrap();
    let fresh = reload.game.sim.authored[&anchor].0;
    assert_ne!(fresh, original);
    let handle = reload.game.sim.entities[&fresh].handle.unwrap();
    assert_eq!(reload.game.world.joints.attached_joints(handle).count(), 1);
    reload.stage_removal("anchor");
    reload.stage_removal("block");
    dangling.remove("block");
    reload.document(dangling).unwrap();
    assert_eq!(reload.game.world.joints.len(), baseline);
    reload.document(pair).unwrap();
    assert_eq!(reload.game.world.joints.len(), baseline + 1);
}

impl super::Reload {
    /// Runtime-only rows are never included in the authored document.
    pub fn runtime_ids(&self) -> impl Iterator<Item = String> + '_ {
        let authored: std::collections::BTreeSet<_> =
            self.game.sim.authored.values().map(|v| v.0).collect();
        self.game
            .sim
            .entities
            .iter()
            .filter(move |(id, _)| !authored.contains(*id))
            .map(|(id, _)| format!("Runtime/{id}"))
    }
    pub(super) fn inspected(&self, name: &str) -> Option<Id> {
        let sim = &self.game.sim;
        if let Some(&(id, _)) = sim.authored.get(&key(name)) {
            return Some(id);
        }
        let id = name.strip_prefix("Runtime/")?.parse().ok()?;
        sim.entities.contains_key(&id).then_some(id)
    }
    fn live_parent(&self, name: &str) -> Option<amper_edit::Transform> {
        self.live_parent_in(name, &self.document)
    }
    fn live_parent_in(
        &self,
        name: &str,
        doc: &amper_edit::Document,
    ) -> Option<amper_edit::Transform> {
        let p = amper_edit::tree::parent(name, |p| doc.contains_key(p))?;
        self.frame_in(p, doc)
    }
    pub(super) fn live_frame(&self, id: &str) -> Option<amper_edit::Transform> {
        self.frame_in(id, &self.document)
    }
    fn frame_in(&self, p: &str, doc: &amper_edit::Document) -> Option<amper_edit::Transform> {
        let mut pose = amper_edit::tree::world(p, doc.get(p)?, |key| {
            doc.get(key).map(|e| (e.local, e.transform))
        });
        pose.translation = self.game.sim.entities.get(&self.inspected(p)?)?.pos.into();
        if let Some(q) = self.rotation(key(p)) {
            let r = &mut pose.rotation;
            [r.x, r.y, r.z, r.w] = q;
        }
        Some(pose)
    }
    pub fn inspect(
        &self,
        name: &str,
        base: Option<amper_edit::Entity>,
    ) -> Option<amper_edit::Entity> {
        let sim = &self.game.sim;
        let Some(e) = self.inspected(name).and_then(|id| sim.entities.get(&id)) else {
            return base;
        };
        let mut row = base.unwrap_or_default();
        // Pose animation must not invalidate a pending inspector edit.
        row.transform.translation = e.pos.into();
        if row.local
            && let Some(parent) = self.live_parent(name)
        {
            row.transform.translation = row.transform.relative_to(parent).translation;
        }
        for (k, bytes) in &e.parts {
            let label = format!("Live {k} v{}", sim.layouts[k].0);
            row.components.entry(label).or_insert_with(|| {
                bytes
                    .iter()
                    .enumerate()
                    .map(|(i, b)| {
                        (
                            sim.field(*k, i),
                            amper_edit::Field {
                                doc: Some("Live component byte. Reset with F4.".into()),
                                kind: "u8".to_owned().into(),
                                range: Some([0., 255.]),
                                value: amper_edit::Value::Number(f64::from(*b)),
                            },
                        )
                    })
                    .collect()
            });
        }
        Some(row)
    }
    /// Validate the whole edit before changing either the source or live bytes.
    pub fn apply_inspected(
        &mut self,
        scene: &mut dyn amper_edit::SceneAdapter,
        name: &str,
        mut row: amper_edit::Entity,
    ) -> std::io::Result<()> {
        use std::io::Error;
        let base = scene.read(name);
        let Some(id) = self.inspected(name) else {
            return scene.apply(name, row);
        };
        let Some(e) = self.game.sim.entities.get(&id) else {
            return scene.apply(name, row);
        };
        let mut parts = e.parts.clone();
        for (k, bytes) in &mut parts {
            let label = format!("Live {k} v{}", self.game.sim.layouts[k].0);
            if base
                .as_ref()
                .is_some_and(|b| b.components.contains_key(&label))
            {
                continue;
            }
            let fields = row
                .components
                .remove(&label)
                .ok_or_else(|| Error::other("Live layout changed"))?;
            for (i, b) in bytes.iter_mut().enumerate() {
                let Some(amper_edit::Value::Number(value)) =
                    fields.get(&self.game.sim.field(*k, i)).map(|f| &f.value)
                else {
                    return Err(Error::other("Missing live byte"));
                };
                if f64::from(*value as u8) != *value {
                    return Err(Error::other("Expected a byte"));
                }
                *b = *value as u8;
            }
        }
        let switching = base.as_ref().is_some_and(|b| b.local != row.local);
        let target = if switching {
            e.pos
        } else if row.local
            && let Some(parent) = self.live_parent(name)
        {
            parent.compose(row.transform).translation.to_array()
        } else {
            row.transform.translation.to_array()
        };
        let moved = target
            .iter()
            .zip(e.pos)
            .any(|(a, b)| (*a - b).abs() > 0.00001);
        if target.iter().any(|v| !v.is_finite() || v.abs() > 1e8) {
            return Err(Error::other("Invalid live position"));
        }
        // Toggle history already carries both exact authored poses.
        if !switching {
            row.transform.translation = base
                .as_ref()
                .map(|b| b.transform.translation)
                .unwrap_or_default();
        }
        if let Some(base) = base {
            if row
                .components
                .keys()
                .any(|k| k.starts_with("Live ") && !base.components.contains_key(k))
            {
                return Err(Error::other("Stale live component"));
            }
            if row != base {
                scene.apply(name, row)?;
            }
        } else if row != amper_edit::Entity::default() {
            return Err(Error::other("Only live fields are editable"));
        }
        if moved {
            self.game
                .place(id, target)
                .ok_or_else(|| Error::other("Missing live entity"))?;
        }
        self.game.sim.entities.get_mut(&id).unwrap().parts = parts;
        Ok(())
    }
}

impl Simulation {
    fn field(&self, k: Id, i: usize) -> String {
        self.labels
            .get(&(k, i))
            .map_or_else(|| format!("Byte {i:03}"), |label| format!("{label} [{i}]"))
    }
}

fn resize_columns(columns: &mut [&mut Vec<u8>], size: usize) {
    let resize = |chunk: &mut [&mut Vec<u8>]| {
        for bytes in chunk {
            bytes.resize(size, 0);
        }
    };
    if columns.len() < 4096 {
        return resize(columns);
    }
    // Keep the journal and plugin calls serial. Only independent buffers cross threads.
    let (left, right) = columns.split_at_mut(columns.len() / 2);
    std::thread::scope(|scope| {
        scope.spawn(|| resize(left));
        resize(right);
    });
}

#[test]
fn parallel_layout_preserves_prefixes() {
    let mut parts: Vec<_> = (0..4097).map(|i| vec![i as u8]).collect();
    resize_columns(&mut parts.iter_mut().collect::<Vec<_>>(), 3);
    for (i, bytes) in parts.iter().enumerate() {
        assert_eq!(bytes, &[i as u8, 0, 0]);
    }
}

#[test]
fn moving_a_group_refreshes_queries_once_before_the_next_raycast() {
    let mut game = Gameplay::default();
    let members: Vec<_> = (0..16)
        .map(|i| {
            game.spawn(Entity {
                body: Some((FIXED, [0.25; 3])),
                pos: [i as f32, 0., 0.],
                ..Default::default()
            })
        })
        .collect();
    let last = *members.last().unwrap();
    let root = game.spawn(Entity {
        members,
        ..Default::default()
    });
    game.begin(&Map::new(), 0, false);
    game.apply(TELEPORT, &mut request(root, 0).at([0., 4., 0.]))
        .unwrap();
    assert_eq!(game.log.pose_syncs, 1);
    let mut ray = request(0, 0)
        .at([15., 5., 0.])
        .with([0., -1., 0.])
        .scalar(2.);
    game.apply(RAY, &mut ray).unwrap();
    assert_eq!(ray.entity, last);
}

#[test]
fn fallback_after_rejected_group_motion_matches_an_uninterrupted_frame() {
    let (dir, mut reload) = super::tests::fixture();
    let child = reload.game.spawn(Entity {
        pos: [50., 0., 0.],
        body: Some((DYNAMIC, [0.5; 3])),
        ..Default::default()
    });
    let root = reload.game.spawn(Entity {
        members: vec![child],
        ..Default::default()
    });
    let body = reload.game.sim.entities[&child].handle.unwrap();
    reload.game.world.bodies[body].sleep();
    let source = super::tests::GAME.replace("if dt > 0. {", &format!(
        "if dt == 0.01 {{ g.call(TELEPORT, request({root}, 0).at([0., 10., 0.]))?; }} if dt > 0. {{"
    ));
    std::fs::write(dir.path().join("src/lib.rs"), source).unwrap();
    super::tests::wait(&mut reload);
    assert_eq!(reload.generation, 2);

    // Run the last good module directly from the committed state for comparison.
    let original = (
        reload.game.clone(),
        reload.state.clone(),
        reload.instances.clone(),
        reload.hud.clone(),
    );
    let backup = reload.backup.take().unwrap();
    reload.run(&backup.module, 0.01, 0, &|_| Ok(())).unwrap();
    let expected = reload.game.world.snapshot();
    (reload.game, reload.state, reload.instances, reload.hud) = original;
    reload.backup = Some(backup);

    let hit = |world: &World, y: f32| {
        let ray = Ray::new(point![50., y + 1., 0.], vector![0., -1., 0.]);
        world
            .raycast(&ray, 2., QueryFilter::default())
            .map(|(c, _)| world.colliders[c].parent().unwrap())
    };
    let attempts = std::cell::Cell::new(0);
    reload.frame_checked(0.01, 0, &|staged| {
        let world = &staged.game.world;
        attempts.set(attempts.get() + 1);
        if attempts.get() == 1 {
            assert_eq!(hit(world, 10.), Some(body));
            assert_eq!(hit(world, 0.), None);
            return Err("Reject the staged move".into());
        }
        assert!(world.bodies[body].is_sleeping());
        assert_eq!(hit(world, 0.), Some(body));
        assert_eq!(hit(world, 10.), None);
        Ok(())
    });
    assert_eq!(attempts.get(), 2);
    assert_eq!(reload.generation, 1);
    assert!(reload.game.world.snapshot() == expected);
}

#[test]
fn rejected_teleport_restores_the_sleeping_body_and_its_next_step() {
    let mut game = Gameplay::default();
    let id = game.spawn(Entity {
        body: Some((DYNAMIC, [0.5; 3])),
        ..Default::default()
    });
    let handle = game.sim.entities[&id].handle.unwrap();
    game.world.bodies[handle].sleep();
    let before = game.world.snapshot();
    game.begin(&Map::new(), 0, false);
    game.apply(TELEPORT, &mut request(id, 0).at([5., 0., 0.]))
        .unwrap();
    assert!(!game.world.bodies[handle].is_sleeping());
    game.abort();

    assert!(game.world.bodies[handle].is_sleeping());
    assert!(game.world.snapshot() == before);
    let mut expected = World::restore(&before);
    expected.step(&mut vec![]);
    game.world.step(&mut vec![]);
    assert!(game.world.snapshot() == expected.snapshot());
}

#[test]
fn character_crosses_triggers_and_filtered_colliders_before_hitting_a_wall() {
    let mut game = Gameplay::default();
    let id = game.spawn(Entity {
        body: Some((CHARACTER, [0.25; 3])),
        ..Default::default()
    });
    let body = game.sim.entities[&id].handle.unwrap();
    let collider = game.world.bodies[body].colliders()[0];
    let groups = InteractionGroups::new(Group::GROUP_1, Group::GROUP_1);
    game.world.colliders[collider].set_collision_groups(groups);
    for (x, sensor, group) in [
        (1., true, Group::GROUP_1),
        (2., false, Group::GROUP_2),
        (3., false, Group::GROUP_1),
    ] {
        game.world.colliders.insert(
            ColliderBuilder::cuboid(0.125, 2., 2.)
                .translation(vector![x, 0., 0.])
                .sensor(sensor)
                .collision_groups(InteractionGroups::new(group, group)),
        );
    }
    game.world.sync_queries();
    game.begin(&Map::new(), 0, false);
    let mut movement = request(id, 0).at([4., 0., 0.]).scalar(1. / 60.);
    game.apply(MOVE, &mut movement).unwrap();
    assert!((2.5..2.63).contains(&movement.a[0]), "{:?}", movement.a);
}

#[test]
fn attached_scene_child_follows_parent() {
    let (_dir, mut reload) = super::tests::fixture();
    let mut root = amper_edit::Entity::default();
    root.transform.translation.x = 5.;
    root.transform.scale.x = 2.;
    root.transform.rotation = serde_json::from_str("[0,0,1,0]").unwrap();
    let mut child = serde_json::to_value(amper_edit::Entity::default()).unwrap();
    child["local"] = true.into();
    child["transform"]["translation"] = serde_json::json!([1, 0, 0]);
    let doc =
        serde_json::from_value(serde_json::json!({"root":root,"root/folder/child":child})).unwrap();
    reload.document(doc).unwrap();
    let parent = reload.game.sim.authored[&key("root")].0;
    let child = reload.game.sim.authored[&key("root/folder/child")].0;
    assert_eq!(reload.game.sim.entities[&child].pos, [3., 0., 0.]);
    reload.game.place(parent, [9., 0., 0.]).unwrap();
    assert_eq!(reload.game.sim.entities[&child].pos, [7., 0., 0.]);
    let name = "root/folder/child";
    let inspected = reload
        .inspect(name, Some(reload.document[name].clone()))
        .unwrap();
    assert_eq!(inspected.transform.translation.x, 1.);
    let mut updated = reload.document.clone();
    updated.get_mut("root").unwrap().transform.translation.x += 1.;
    reload.document(updated).unwrap();
    assert_eq!(reload.game.sim.entities[&child].pos, [8., 0., 0.]);
}

#[test]
fn local_prefab_copy_has_independent_children() {
    let (_dir, mut r) = super::tests::fixture();
    let mut doc = amper_edit::Document::new();
    doc.entry("a".into()).or_default();
    doc.entry("a/c".into()).or_default().local = true;
    r.document(doc).unwrap();
    let root = r.game.sim.authored[&key("a")].0;
    let child = r.game.sim.authored[&key("a/c")].0;
    let mut p = request(root, 42);
    r.game.apply(PREFAB, &mut p).unwrap();
    r.game.apply(INSTANCE, &mut p).unwrap();
    r.game.place(p.entity, [5., 0., 0.]).unwrap();
    assert_eq!(r.game.sim.entities[&child].pos, [0.; 3]);
    assert_eq!(
        r.game.sim.entities[&r.game.sim.entities[&p.entity].members[0]].pos,
        [5., 0., 0.]
    );
}

#[test]
fn local_rotating_body_carries_child() {
    use amper_physics::scene::{self, PhysicsComponent, Shape};
    let (_dir, mut r) = super::tests::fixture();
    let mut doc = amper_edit::Document::new();
    let root = doc.entry("a".into()).or_default();
    root.components
        .insert("RigidBody".into(), scene::RigidBody::Dynamic.fields());
    root.components.insert(
        "Collider".into(),
        scene::Collider::new(Shape::Sphere(0.2)).fields(),
    );
    let child = doc.entry("a/c".into()).or_default();
    child.local = true;
    child.transform.translation.x = 1.;
    r.document(doc).unwrap();
    let root = r.game.sim.authored[&key("a")].0;
    let child = r.game.sim.authored[&key("a/c")].0;
    let h = r.game.sim.entities[&root].handle.unwrap();
    r.game.world.bodies[h].set_angvel(Vector::z() * 5., true);
    r.game.finish(1. / 60., &mut []);
    let expected = Vector::from(r.game.sim.entities[&root].pos)
        + r.game.world.bodies[h].rotation() * Vector::x();
    assert!((Vector::from(r.game.sim.entities[&child].pos) - expected).norm() < 0.00001);
    assert!(r.rotation(key("a/c")).unwrap()[2] > 0.);
    let before = r.rotation(key("a/c"));
    let mut doc = r.document.clone();
    doc.entry("unrelated".into()).or_default();
    r.document(doc).unwrap();
    assert_eq!(r.rotation(key("a/c")), before);
    let mut changed = r.document.clone();
    changed.get_mut("a/c").unwrap().transform.translation.x = 2.;
    let mut added = changed["a/c"].clone();
    added.transform.translation.x = 3.;
    changed.insert("a/new".into(), added);
    r.document(changed).unwrap();
    let origin = Vector::from(r.game.sim.entities[&root].pos);
    let axis = r.game.world.bodies[h].rotation() * Vector::x();
    let new = r.game.sim.authored[&key("a/new")].0;
    assert!((Vector::from(r.game.sim.entities[&new].pos) - origin - axis * 3.).norm() < 0.00001);
    let expected = origin + axis * 2.;
    assert!((Vector::from(r.game.sim.entities[&child].pos) - expected).norm() < 0.00001);
}

#[test]
fn local_animation_offsets_accumulate() {
    let (_dir, mut r) = super::tests::fixture();
    let mut doc = amper_edit::Document::new();
    doc.entry("a".into()).or_default();
    for path in ["a/b", "a/b/c"] {
        doc.entry(path.into()).or_default().local = true;
    }
    r.document(doc).unwrap();
    for (path, clip, x) in [("a", 42, 3.), ("a/b", 43, 2.)] {
        let mut p = request(r.game.sim.authored[&key(path)].0, clip);
        p.a = [x, 0., 0.];
        p.value = 1.;
        r.game.apply(CLIP, &mut p).unwrap();
        r.game.apply(PLAY, &mut p).unwrap();
    }
    let mut items = r.instances.values().copied().collect::<Vec<_>>();
    r.game.finish(0.25, &mut items);
    assert_eq!(items[0].offset[0], 3.);
    assert_eq!(items[1].offset[0], 5.);
    assert_eq!(items[2].offset[0], 5.);
}

#[test]
fn local_visual_copies_inherit_animation_and_orientation() {
    let (_dir, mut r) = super::tests::fixture();
    r.reset();
    let mut doc = amper_edit::Document::new();
    doc.entry("a".into()).or_default().transform.rotation =
        serde_json::from_str("[0,0,1,0]").unwrap();
    doc.entry("a/c".into()).or_default().local = true;
    r.document(doc).unwrap();
    let root = r.game.sim.authored[&key("a")].0;
    let child = r.game.sim.authored[&key("a/c")].0;
    let mut p = request(root, 42);
    p.a = [2., 0., 0.];
    p.value = 1.;
    r.game.apply(CLIP, &mut p).unwrap();
    r.game.apply(PLAY, &mut p).unwrap();
    r.game
        .apply(VISUAL, &mut request(child, 0).at([1.; 3]))
        .unwrap();
    r.game.apply(PREFAB, &mut p).unwrap();
    p.a = [0.; 3];
    r.game.apply(INSTANCE, &mut p).unwrap();
    r.game.finish(0.25, &mut []);
    assert_eq!(r.visuals().count(), 2);
    for v in r.visuals() {
        assert_eq!(v.position, [2., 0., 0.]);
        assert_eq!(v.rotation, [0., 0., 1., 0.]);
    }
}

#[test]
fn local_live_toggle_reloads_and_undoes() {
    use amper_edit::{History, JsonScene, SceneAdapter};
    let (_dir, mut r) = super::tests::fixture();
    let mut doc = amper_edit::Document::new();
    doc.entry("a".into()).or_default().transform.translation.x = 10.;
    doc.entry("a/c".into()).or_default().transform.translation.x = 14.;
    let mut scene = JsonScene::new(Default::default(), doc);
    r.sync_scene(&scene).unwrap();
    let mut history = History::default();
    {
        let mut live = r.editor_scene(&mut scene, true);
        let mut e = live.read("a/c").unwrap();
        e.transform = e
            .transform
            .relative_to(live.world_entity("a").unwrap().transform);
        e.local = true;
        history
            .batch(&mut live, [("a/c".into(), Some(e))].into(), false)
            .unwrap();
    }
    assert_eq!(scene.entities["a/c"].transform.translation.x, 4.);
    r.sync_scene(&scene).unwrap();
    assert_eq!(r.instance("a/c").unwrap().position[0], 14.);
    history.undo(&mut r.editor_scene(&mut scene, true)).unwrap();
    assert!(!scene.entities["a/c"].local);
    assert_eq!(scene.entities["a/c"].transform.translation.x, 14.);
}

#[cfg(test)]
fn rotating_pair(local: bool) -> amper_edit::Document {
    use amper_physics::scene::{self, PhysicsComponent, Shape};
    let mut doc = amper_edit::Document::new();
    for name in ["a", "a/c"] {
        let e = doc.entry(name.into()).or_default();
        if name == "a/c" {
            e.local = local;
            e.transform.translation.x = 1.;
            if !local {
                continue;
            }
        }
        e.components
            .insert("RigidBody".into(), scene::RigidBody::Dynamic.fields());
        e.components.insert(
            "Collider".into(),
            scene::Collider::new(Shape::Sphere(0.2)).fields(),
        );
    }
    doc
}

#[test]
fn local_live_rotated_toggle() {
    use amper_edit::{History, JsonScene, SceneAdapter};
    let (_dir, mut r) = super::tests::fixture();
    let mut scene = JsonScene::new(Default::default(), rotating_pair(false));
    r.sync_scene(&scene).unwrap();
    let root = r.game.sim.authored[&key("a")].0;
    let h = r.game.sim.entities[&root].handle.unwrap();
    r.game.world.bodies[h].set_rotation(
        Rotation::from_axis_angle(&Vector::z_axis(), std::f32::consts::FRAC_PI_2),
        true,
    );
    let mut history = History::default();
    let mut live = r.editor_scene(&mut scene, true);
    let mut e = live.read("a/c").unwrap();
    e.transform = live.switched_transform("a/c").unwrap();
    e.local = true;
    history
        .batch(&mut live, [("a/c".into(), Some(e))].into(), false)
        .unwrap();
    drop(live);
    assert_eq!(
        scene.entities["a/c"].transform.translation.to_array(),
        [1., 0., 0.]
    );
    assert_eq!(
        r.game.sim.entities[&r.game.sim.authored[&key("a/c")].0].pos,
        [1., 0., 0.]
    );
    r.sync_scene(&scene).unwrap();
    assert_eq!(
        r.game.sim.entities[&r.game.sim.authored[&key("a/c")].0].pos,
        [1., 0., 0.]
    );
    {
        let live = r.editor_scene(&mut scene, true);
        let world = live.world_entity("a/c").unwrap();
        assert_eq!(
            live.display_transform("a/c", &live.read("a/c").unwrap())
                .rotation
                .to_array(),
            [0., 0., 0., 1.]
        );
        assert!((world.transform.translation.x - 1.).abs() < 1e-5);
        let mut edits = std::collections::BTreeMap::from([("a/c".into(), Some(world))]);
        amper_edit::tree::localize(&live, &mut edits);
        assert!((edits["a/c"].as_ref().unwrap().transform.translation.y + 1.).abs() < 1e-5);
    }
    history.undo(&mut r.editor_scene(&mut scene, true)).unwrap();
    assert!(!scene.entities["a/c"].local);
    assert_eq!(
        r.game.sim.entities[&r.game.sim.authored[&key("a/c")].0].pos,
        [1., 0., 0.]
    );
}

#[test]
fn local_capture_physical_orientation() {
    let (_dir, mut r) = super::tests::fixture();
    r.document(rotating_pair(true)).unwrap();
    let root = r.game.sim.authored[&key("a")].0;
    let child = r.game.sim.authored[&key("a/c")].0;
    let h = r.game.sim.entities[&root].handle.unwrap();
    r.game.world.bodies[h].set_angvel(Vector::z() * 5., true);
    r.game.finish(1. / 60., &mut []);
    let expected = r.rotation(key("a/c")).unwrap();
    assert!(expected[2] > 0.);
    r.game
        .apply(VISUAL, &mut request(child, 0).at([1.; 3]))
        .unwrap();
    let mut p = request(root, 42);
    r.game.apply(PREFAB, &mut p).unwrap();
    p.a = [10., 0., 0.];
    r.game.apply(INSTANCE, &mut p).unwrap();
    let copy = r.game.sim.entities[&p.entity].members[0];
    let body = &r.game.world.bodies[r.game.sim.entities[&copy].handle.unwrap()];
    let collider = &r.game.world.colliders[body.colliders()[0]];
    assert!((collider.rotation().angle() - 2. * expected[2].asin()).abs() < 1e-5);
    assert_eq!(
        r.visuals().find(|v| v.position[0] > 5.).unwrap().rotation,
        expected
    );
}

#[test]
fn local_nested_motion() {
    let (_dir, mut r) = super::tests::fixture();
    let mut doc = rotating_pair(true);
    let tip = doc.entry("a/c/tip".into()).or_default();
    tip.local = true;
    tip.transform.translation.x = 1.;
    r.document(doc).unwrap();
    let root = r.inspected("a").unwrap();
    let child = r.inspected("a/c").unwrap();
    let tip = r.inspected("a/c/tip").unwrap();
    let h = r.game.sim.entities[&root].handle.unwrap();
    let c = r.game.sim.entities[&child].handle.unwrap();
    r.game.world.bodies[h].set_angvel(Vector::z() * 5., true);
    r.game.world.bodies[c].set_linvel(Vector::x() * 3., true);
    r.game.world.bodies[c].set_angvel(Vector::z() * -3., true);
    r.game.finish(1. / 60., &mut []);
    let expected =
        r.game.world.bodies[c].translation() + r.game.world.bodies[c].rotation() * Vector::x();
    assert!((Vector::from(r.game.sim.entities[&tip].pos) - expected).norm() < 1e-5);
}

#[test]
fn local_new_nearest_parent_rebinds() {
    let (_dir, mut r) = super::tests::fixture();
    let mut doc = rotating_pair(false);
    let mut child = doc.remove("a/c").unwrap();
    child.local = true;
    doc.insert("a/b/c".into(), child);
    doc.insert("a/b/c/tip".into(), doc["a/b/c"].clone());
    r.document(doc.clone()).unwrap();
    r.game
        .place(r.inspected("a").unwrap(), [5., 0., 0.])
        .unwrap();
    let child = r.inspected("a/b/c").unwrap();
    assert_eq!(r.game.sim.entities[&child].pos[0], 6.);
    doc.entry("a/b".into()).or_default();
    r.document(doc).unwrap();
    assert_eq!(r.game.sim.entities[&child].pos[0], 1.);
    assert_eq!(
        r.game.sim.entities[&r.inspected("a/b/c/tip").unwrap()].pos[0],
        2.
    );
}

#[test]
fn local_detach_keeps_live_orientation() {
    use amper_edit::{History, JsonScene, SceneAdapter};
    let (_dir, mut r) = super::tests::fixture();
    r.reset();
    let mut doc = rotating_pair(false);
    doc.get_mut("a/c").unwrap().local = true;
    let mut scene = JsonScene::new(Default::default(), doc);
    r.sync_scene(&scene).unwrap();
    let child = r.inspected("a/c").unwrap();
    let root = r.inspected("a").unwrap();
    let h = r.game.sim.entities[&root].handle.unwrap();
    r.game
        .apply(VISUAL, &mut request(child, 0).at([1.; 3]))
        .unwrap();
    r.game.world.bodies[h].set_angvel(Vector::z() * 5., true);
    r.game.finish(1. / 60., &mut []);
    let expected = r.rotation(key("a/c")).unwrap();
    assert!(expected[2] > 0.);
    let mut history = History::default();
    for step in 0..3 {
        {
            let mut live = r.editor_scene(&mut scene, true);
            match step {
                0 => {
                    let mut e = live.read("a/c").unwrap();
                    e.transform = live.switched_transform("a/c").unwrap();
                    e.local = false;
                    history.set(&mut live, "a/c", Some(e)).unwrap();
                }
                1 => history.undo(&mut live).unwrap(),
                _ => history.redo(&mut live).unwrap(),
            }
        }
        r.sync_scene(&scene).unwrap();
        assert_eq!(r.rotation(key("a/c")), Some(expected));
        assert_eq!(r.visuals().next().unwrap().rotation, expected);
    }
    let mut doc = scene.entities.clone();
    doc.get_mut("a/c").unwrap().components = rotating_pair(true)["a/c"].components.clone();
    r.document(doc).unwrap();
    let actual = r.rotation(key("a/c")).unwrap();
    assert!(
        actual
            .iter()
            .zip(expected)
            .all(|(a, b)| (a - b).abs() < 1e-6)
    );
}

#[test]
fn local_review_gameplay_body() {
    let (_dir, mut r) = super::tests::fixture();
    r.reset();
    let mut doc = amper_edit::Document::new();
    doc.entry("a".into()).or_default().transform.rotation =
        serde_json::from_str("[0,0,0.70710677,0.70710677]").unwrap();
    doc.entry("a/c".into()).or_default().local = true;
    r.document(doc.clone()).unwrap();
    let child = r.inspected("a/c").unwrap();
    r.game
        .apply(BODY, &mut request(child, FIXED.into()).at([1.; 3]))
        .unwrap();
    r.game
        .apply(VISUAL, &mut request(child, 0).at([1.; 3]))
        .unwrap();
    doc.get_mut("a/c").unwrap().transform.translation.x = 3.;
    r.document(doc).unwrap();
    let expected = r.visuals().next().unwrap().rotation;
    assert!((expected[2] - std::f32::consts::FRAC_1_SQRT_2).abs() < 1e-5);
    assert_eq!(r.rotation(key("a/c")), Some(expected));
}

#[test]
fn local_round3_displacement() {
    for physical in [false, true] {
        let (_dir, mut r) = super::tests::fixture();
        r.reset();
        let mut doc = rotating_pair(true);
        if !physical {
            doc.get_mut("a/c").unwrap().components.clear();
        }
        r.document(doc.clone()).unwrap();
        let id = r.inspected("a/c").unwrap();
        r.game.place(id, [5., 0., 0.]).unwrap();
        doc.get_mut("a/c").unwrap().transform.rotation = serde_json::from_str("[0,0,1,0]").unwrap();
        r.document(doc.clone()).unwrap();
        assert_eq!(r.game.sim.entities[&id].pos, [5., 0., 0.]);
        doc.get_mut("a/c").unwrap().transform.scale.y = 2.;
        r.document(doc).unwrap();
        assert_eq!(r.game.sim.entities[&id].pos, [5., 0., 0.]);
    }
}

#[test]
fn local_round3_detached_body() {
    let (_dir, mut r) = super::tests::fixture();
    r.reset();
    let mut doc = amper_edit::Document::new();
    doc.entry("a".into()).or_default();
    doc.entry("a/c".into()).or_default().local = true;
    r.document(doc.clone()).unwrap();
    let id = r.inspected("a/c").unwrap();
    r.game
        .apply(BODY, &mut request(id, FIXED.into()).at([1.; 3]))
        .unwrap();
    doc.get_mut("a/c").unwrap().local = false;
    r.document(doc.clone()).unwrap();
    doc.get_mut("a/c").unwrap().transform.rotation = serde_json::from_str("[0,0,1,0]").unwrap();
    r.document(doc).unwrap();
    assert_eq!(r.rotation(key("a/c")), Some([0., 0., 1., 0.]));
    assert_eq!(
        r.game.world.bodies[r.game.sim.entities[&id].handle.unwrap()]
            .rotation()
            .k,
        1.
    );
    r.game
        .apply(VISUAL, &mut request(id, 0).at([1.; 3]))
        .unwrap();
    r.game
        .apply(BODY, &mut request(id, FIXED.into()).at([2.; 3]))
        .unwrap();
    let body = &r.game.world.bodies[r.game.sim.entities[&id].handle.unwrap()];
    let collider = &r.game.world.colliders[body.colliders()[0]];
    assert_eq!(collider.rotation().coords.as_slice(), &[0., 0., 1., 0.]);
    let expected = [0., 0., 1., 0.];
    assert_eq!(r.rotation(key("a/c")), Some(expected));
    assert_eq!(r.visuals().next().unwrap().rotation, expected);
}

#[test]
fn local_round3_frame_paths() -> std::io::Result<()> {
    use amper_edit::{Entity as Row, History, JsonScene, SceneAdapter, apply_to_prefab};
    let (dir, mut r) = super::tests::fixture();
    r.reset();
    let mut root = Row::default();
    root.transform.translation.x = 10.;
    root.transform.scale.x = 2.;
    root.transform.rotation = serde_json::from_str("[0,0,1,0]")?;
    let mut child = Row {
        local: true,
        ..Default::default()
    };
    child.transform.translation.x = 1.;
    std::fs::write(
        dir.path().join("base"),
        serde_json::to_vec(&serde_json::json!({"root":root,"children":{"c":child}}))?,
    )?;
    let mut scene = JsonScene::parse(
        dir.path().join("scene"),
        br#"{"a":{"prefab":"base","overrides":{}}}"#,
    )?;
    let mut history = History::default();
    let id = "a/c";
    for (step, x) in [
        ("load", 8.),
        ("sync", 6.),
        ("apply", 6.),
        ("override", 4.),
        ("revert", 6.),
        ("capture", 6.),
        ("detach", 6.),
        ("toggle", 6.),
        ("reload", 6.),
    ] {
        let mut row = scene.read(id).unwrap();
        match step {
            "load" => {}
            "sync" | "override" => {
                row.transform.translation.x += 1.;
                scene.apply(id, row)?;
            }
            "apply" => apply_to_prefab(&mut scene, &mut history, id, |source| {
                source.transform = row.transform;
                Ok(())
            })?,
            "revert" => {
                row.transform = row.prefab.as_ref().unwrap().base.transform;
                scene.apply(id, row)?;
            }
            "capture" => {
                let mut p = request(r.inspected("a").unwrap(), 42);
                r.game.apply(PREFAB, &mut p).unwrap();
                p.a = [20., 0., 0.];
                r.game.apply(INSTANCE, &mut p).unwrap();
                let copy = r.game.sim.entities[&p.entity].members[0];
                assert_eq!(r.game.sim.entities[&copy].pos, [16., 0., 0.]);
            }
            "toggle" | "detach" => {
                row.transform = scene.switched_transform(id)?;
                row.local = !row.local;
                history.set(&mut scene, id, Some(row))?;
            }
            "reload" => scene = JsonScene::parse(scene.path.clone(), &scene.encode()?)?,
            _ => unreachable!(),
        }
        r.sync_scene(&scene).unwrap();
        let mut expected = root.transform;
        expected.translation.x = x;
        assert_eq!(
            scene.world_entity(id).unwrap().transform,
            expected,
            "{step}"
        );
        assert_eq!(r.live_frame(id), Some(expected), "{step}");
    }
    Ok(())
}

#[test]
fn local_round3_simulated_rotation() {
    let (_dir, mut r) = super::tests::fixture();
    r.reset();
    let mut doc = rotating_pair(true);
    r.document(doc.clone()).unwrap();
    let id = r.inspected("a/c").unwrap();
    let handle = r.game.sim.entities[&id].handle.unwrap();
    r.game.world.bodies[handle].set_rotation(Rotation::from_euler_angles(0., 0., 0.7), true);
    let expected = r.rotation(key("a/c")).unwrap();
    for (name, scale) in [("a/c", true), ("a", false)] {
        let t = &mut doc.get_mut(name).unwrap().transform;
        if scale {
            t.scale.y = 2.;
        } else {
            t.translation.x = 3.;
        }
        r.document(doc.clone()).unwrap();
        assert!(
            r.rotation(key("a/c"))
                .unwrap()
                .into_iter()
                .zip(expected)
                .all(|(a, b)| (a - b).abs() < 1e-5)
        );
    }
}

#[test]
fn local_round3_detached_visual() {
    let (_dir, mut r) = super::tests::fixture();
    r.reset();
    let mut doc = amper_edit::Document::new();
    doc.entry("a".into()).or_default();
    doc.entry("a/c".into()).or_default().local = true;
    r.document(doc.clone()).unwrap();
    let id = r.inspected("a/c").unwrap();
    r.game
        .apply(VISUAL, &mut request(id, 0).at([1.; 3]))
        .unwrap();
    doc.get_mut("a/c").unwrap().local = false;
    r.document(doc.clone()).unwrap();
    doc.get_mut("a/c").unwrap().transform.rotation = serde_json::from_str("[0,0,1,0]").unwrap();
    r.document(doc).unwrap();
    assert_eq!(r.visuals().next().unwrap().rotation, [0., 0., 1., 0.]);
}

#[test]
fn local_round3_attach_existing_body() {
    let (_dir, mut r) = super::tests::fixture();
    r.reset();
    let mut doc = amper_edit::Document::new();
    doc.entry("a".into()).or_default();
    doc.entry("a/c".into()).or_default().transform.rotation =
        serde_json::from_str("[0,0,1,0]").unwrap();
    r.document(doc.clone()).unwrap();
    let id = r.inspected("a/c").unwrap();
    r.game
        .apply(BODY, &mut request(id, FIXED.into()).at([1.; 3]))
        .unwrap();
    r.game
        .apply(VISUAL, &mut request(id, 0).at([1.; 3]))
        .unwrap();
    assert_eq!(r.visuals().next().unwrap().rotation, [0., 0., 1., 0.]);
    for local in [true, false] {
        doc.get_mut("a/c").unwrap().local = local;
        r.document(doc.clone()).unwrap();
        assert_eq!(r.visuals().next().unwrap().rotation, [0., 0., 1., 0.]);
        assert_eq!(r.rotation(key("a/c")), Some([0., 0., 1., 0.]));
    }
}

#[test]
fn local_toggle_history_exact_pose() {
    use amper_edit::{History, JsonScene, SceneAdapter};
    let (_dir, mut r) = super::tests::fixture();
    r.reset();
    let mut doc = amper_edit::Document::new();
    let parent = &mut doc.entry("p".into()).or_default().transform;
    parent.rotation = serde_json::from_str("[0,0,0.70710677,0.70710677]").unwrap();
    parent.scale.x = 3.7;
    parent.translation.y = 0.67;
    let old = &mut doc.entry("p/c".into()).or_default().transform;
    old.translation.x = 3.123;
    old.scale.x = 0.81;
    let original = *old;
    let mut scene = JsonScene::new(Default::default(), doc);
    r.sync_scene(&scene).unwrap();
    let id = r.inspected("p/c").unwrap();
    r.game.place(id, [8., 2., 0.]).unwrap();
    let mut history = History::default();
    let mut live = r.editor_scene(&mut scene, true);
    let mut row = live.read("p/c").unwrap();
    row.transform = live.switched_transform("p/c").unwrap();
    row.local = true;
    history.set(&mut live, "p/c", Some(row)).unwrap();
    drop(live);
    let local = scene.entities["p/c"].transform;
    for undo in [true, false, true] {
        r.sync_scene(&scene).unwrap();
        let mut live = r.editor_scene(&mut scene, true);
        if undo {
            history.undo(&mut live).unwrap();
        } else {
            history.redo(&mut live).unwrap();
        }
        drop(live);
        assert_eq!(
            scene.entities["p/c"].transform,
            if undo { original } else { local }
        );
    }
}

#[test]
fn local_round4_imported_toggle() {
    use amper_edit::{History, JsonScene, SceneAdapter};
    let (_dir, mut r) = super::tests::fixture();
    r.reset();
    let mut doc = rotating_pair(true);
    doc.get_mut("a").unwrap().transform.rotation =
        serde_json::from_str("[0.2,0.4,0.4,0.8]").unwrap();
    let child = doc.get_mut("a/c").unwrap();
    child.local = false;
    child.transform.rotation = serde_json::from_str("[0,0,0.6,0.8]").unwrap();
    let mut scene = JsonScene::new(Default::default(), doc);
    r.sync_scene(&scene).unwrap();
    let id = r.inspected("a/c").unwrap();
    let h = r.game.sim.entities[&id].handle.unwrap();
    let spin = Rotation::from_euler_angles(0.3, 0.2, 0.7);
    r.game.world.bodies[h].set_rotation(spin, true);
    r.game.world.bodies[h].set_angvel(Vector::z(), true);
    let mut history = History::default();
    for undo in [false, true] {
        let mut live = r.editor_scene(&mut scene, true);
        if undo {
            history.undo(&mut live).unwrap();
        } else {
            let mut row = live.read("a/c").unwrap();
            row.transform = live.switched_transform("a/c").unwrap();
            row.local = true;
            history.set(&mut live, "a/c", Some(row)).unwrap();
        }
        drop(live);
        r.sync_scene(&scene).unwrap();
        let body = &r.game.world.bodies[r.game.sim.entities[&id].handle.unwrap()];
        assert_eq!(*body.rotation(), spin);
        assert_eq!(*body.angvel(), Vector::z());
    }
}

#[test]
fn live_instance_scale_under_spinning_parent() {
    use amper_edit::{History, JsonScene, Prefab, SceneAdapter};
    let (_dir, mut r) = super::tests::fixture();
    let mut doc = rotating_pair(false);
    for (name, child) in [("a/c", None), ("a/c/lid", Some("lid"))] {
        let row = doc.entry(name.into()).or_default();
        row.local = child.is_none();
        row.transform.translation.x = if row.local { 0. } else { 1. };
        row.prefab = Some(Prefab {
            file: "base".into(),
            child: child.map(String::from),
            base: Box::new(row.clone()),
            source_axes: [None; 3],
        });
    }
    let mut scene = JsonScene::new(Default::default(), doc);
    r.sync_scene(&scene).unwrap();
    let h = r.game.sim.entities[&r.inspected("a").unwrap()]
        .handle
        .unwrap();
    r.game.world.bodies[h].set_rotation(Rotation::from_euler_angles(0., 0., 1.), true);
    let mut live = r.editor_scene(&mut scene, true);
    let mut row = live.read("a/c").unwrap();
    row.transform.scale *= 2.;
    History::default().set(&mut live, "a/c", Some(row)).unwrap();
    let lid = live.read("a/c/lid").unwrap();
    assert!((lid.transform.translation.x - 2.).abs() < 1e-5, "{lid:?}");
}

#[test]
fn reload_frame_and_rotation_matches_fresh_load() {
    let (_dir, mut r) = super::tests::fixture();
    let mut doc = rotating_pair(true);
    r.document(doc.clone()).unwrap();
    let row = doc.get_mut("a/c").unwrap();
    row.local = false;
    row.transform.rotation = serde_json::from_str("[0,0,0.6,0.8]").unwrap();
    r.document(doc.clone()).unwrap();
    let actual = r.live_frame("a/c").unwrap();
    r.reset();
    r.document(doc).unwrap();
    assert_eq!(actual, r.live_frame("a/c").unwrap());
}

#[test]
fn randomized_frame_edits_match_fresh_load() -> std::io::Result<()> {
    use amper_edit::{Entity, History, JsonScene, SceneAdapter, apply_to_prefab};
    use amper_physics::scene::{Collider, PhysicsComponent, Shape};
    let (dir, mut runtime) = super::tests::fixture();
    let (_reference, mut fresh) = super::tests::fixture();
    let path = dir.path().join("scene");
    let id = "a/c";
    let mut seed = 0x5317_u32;
    let mut sample = || {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        seed as f32 / u32::MAX as f32
    };
    for case in 0..32 {
        for local in [true, false] {
            runtime.reset();
            moved_replacement(&mut runtime, local, sample() * 100. - 50.);
            let parent = random_pose(&mut sample);
            let angles = std::array::from_fn(|_| 0.3 + sample());
            spun_replacement(&mut runtime, &mut fresh, local, parent, angles);
        }
        new_nearest_parent(&mut runtime, &mut fresh, &mut sample);
        nested_step(&mut runtime, &mut sample);
        for op in [
            "toggle", "scale", "rotate", "apply", "revert", "reload", "detach", "rebuild",
        ] {
            runtime.reset();
            fresh.reset();
            let mut doc = rotating_pair(true);
            doc.entry("untouched".into())
                .or_default()
                .transform
                .translation
                .z = 7.;
            let parent = &mut doc.get_mut("a").unwrap().transform;
            for i in 0..3 {
                parent.scale[i] = 0.4 + 3. * sample();
            }
            let q = Rotation::from_euler_angles(sample() * 5., sample() * 5., sample() * 5.);
            parent.rotation = serde_json::from_value(serde_json::json!([q.i, q.j, q.k, q.w]))?;
            let row = doc.get_mut(id).unwrap();
            row.local = op == "detach" || sample() > 0.5;
            let was_local = row.local;
            if matches!(op, "apply" | "revert") {
                std::fs::write(dir.path().join("base"), serde_json::to_vec(row)?)?;
                *row = Entity::instance(&path, "base".into())?;
                row.transform.scale.x = 1.5;
            }
            let mut scene = JsonScene::new(path.clone(), doc);
            runtime.sync_scene(&scene).unwrap();
            let root = runtime.inspected("a").unwrap();
            let angles = [sample(), sample(), sample()];
            let turn = Rotation::from_euler_angles(angles[0], angles[1], angles[2]);
            runtime
                .game
                .transform_group(root, [0.; 3], angles, [1.; 3])
                .unwrap();
            runtime.game.rotate_child(root, turn);
            let parent_before = runtime.live_frame("a").unwrap();
            let other = runtime.live_frame("untouched").unwrap();
            let before = runtime.live_frame(id).unwrap();
            let mut history = History::default();
            let mut live = runtime.editor_scene(&mut scene, true);
            let mut row = live.read(id).unwrap();
            match op {
                "toggle" | "detach" | "reload" => {
                    row.transform = live.switched_transform(id)?;
                    row.local = !row.local;
                }
                "scale" => row.transform.scale.y *= 1.7,
                "rotate" => row.transform.rotation = serde_json::from_str("[0,0,0.6,0.8]")?,
                "apply" => apply_to_prefab(&mut live, &mut history, id, |source| {
                    source.transform.scale.x = row.transform.scale.x;
                    Ok(())
                })?,
                "revert" => row.transform.scale = row.prefab.as_ref().unwrap().base.transform.scale,
                "rebuild" => {
                    row.components.insert(
                        "Collider".into(),
                        Collider::new(Shape::Sphere(0.35)).fields(),
                    );
                }
                _ => unreachable!(),
            }
            if op == "apply" {
                history.undo(&mut live)?;
                history.redo(&mut live)?;
                assert_eq!(
                    live.read(id)
                        .unwrap()
                        .prefab
                        .unwrap()
                        .base
                        .transform
                        .scale
                        .x,
                    1.5
                );
            } else {
                history.set(&mut live, id, Some(row))?;
            }
            drop(live);
            if op == "reload" {
                // Invalidate a queued conversion before the next sync.
                scene.entities.get_mut(id).unwrap().transform.rotation =
                    serde_json::from_str("[0.6,0,0,0.8]")?;
            }
            runtime.document(scene.entities.clone()).unwrap();
            fresh.document(scene.entities.clone()).unwrap();
            let mut expected = fresh.live_frame(id).unwrap();
            // A fresh document has no simulation. Replay only the motion
            // inherited before the edit. A replacement starts from rest.
            if was_local && op != "reload" {
                let delta = amper_edit::Transform {
                    rotation: serde_json::from_value(serde_json::json!([
                        turn.i, turn.j, turn.k, turn.w
                    ]))?,
                    ..Default::default()
                };
                expected = delta.compose(expected);
            }
            let actual = runtime.live_frame(id).unwrap();
            for target in std::iter::once(expected)
                .chain(matches!(op, "toggle" | "detach" | "rebuild").then_some(before))
            {
                assert!(
                    actual.translation.abs_diff_eq(target.translation, 1e-4)
                        && actual.rotation.dot(target.rotation).abs() > 0.999999
                        && actual.scale.abs_diff_eq(target.scale, 1e-5),
                    "{case} {op} local={was_local}: {actual:?} vs {target:?}"
                );
            }
            assert_eq!(runtime.live_frame("a"), Some(parent_before));
            assert_eq!(runtime.live_frame("untouched"), Some(other));
        }
    }
    Ok(())
}

#[cfg(test)]
fn moved_replacement(r: &mut super::Reload, local: bool, shift: f32) {
    let mut doc = amper_edit::Document::new();
    doc.entry("a".into()).or_default();
    let branch = doc.entry("a/b".into()).or_default();
    branch.local = local;
    branch.transform.translation.x = 1.;
    let tip = doc.entry("a/b/c".into()).or_default();
    tip.local = true;
    tip.transform.translation.x = 2.;
    r.document(doc.clone()).unwrap();
    let id = r.inspected("a/b").unwrap();
    r.game
        .transform_group(id, [1. + shift, 0., 0.], [0.; 3], [1.; 3])
        .unwrap();
    assert!((r.live_frame("a/b/c").unwrap().translation.x - 3. - shift).abs() < 1e-4);
    doc.get_mut("a/b").unwrap().local = !local;
    r.document(doc).unwrap();
    assert_eq!(r.live_frame("a/b").unwrap().translation.x, 1.);
    assert_eq!(r.live_frame("a/b/c").unwrap().translation.x, 3.);
}

#[test]
fn round6_world_replacement() {
    let (_dir, mut r) = super::tests::fixture();
    moved_replacement(&mut r, true, 10.);
}

// Both documents resolve to the same world pose, so the physical definition is
// unchanged and the body keeps its handle.
#[cfg(test)]
fn spun_replacement(
    r: &mut super::Reload,
    fresh: &mut super::Reload,
    local: bool,
    parent: amper_edit::Transform,
    angles: V,
) {
    use amper_edit::{JsonScene, SceneAdapter};
    let id = "a/c";
    let mut doc = rotating_pair(true);
    doc.get_mut("a").unwrap().transform = parent;
    doc.insert("a/c/tip".into(), doc[id].clone());
    let authored = doc[id].transform;
    let switch = |doc: &mut amper_edit::Document, local: bool| {
        let row = doc.get_mut(id).unwrap();
        row.local = local;
        row.transform = if local {
            authored
        } else {
            parent.compose(authored)
        };
    };
    switch(&mut doc, local);
    let show = |r: &mut super::Reload| {
        for name in [id, "a/c/tip"] {
            let entity = r.inspected(name).unwrap();
            r.game
                .apply(VISUAL, &mut request(entity, 0).at([1.; 3]))
                .unwrap();
        }
    };
    r.reset();
    r.document(doc.clone()).unwrap();
    show(r);
    let before = r.live_frame(id).unwrap();
    let body = r.inspected(id).unwrap();
    let handle = r.game.sim.entities[&body].handle;
    r.game
        .transform_group(body, before.translation.to_array(), angles, [1.; 3])
        .unwrap();
    r.game.rotate_child(
        body,
        Rotation::from_euler_angles(angles[0], angles[1], angles[2]),
    );
    assert!(
        r.live_frame(id)
            .unwrap()
            .rotation
            .dot(before.rotation)
            .abs()
            < 0.999
    );
    switch(&mut doc, !local);
    r.document(doc.clone()).unwrap();
    assert_eq!(r.game.sim.entities[&body].handle, handle);
    // The reference loads the saved bytes, as a reopened project would.
    let bytes = JsonScene::new("scene".into(), doc).encode().unwrap();
    let saved = JsonScene::parse("scene".into(), &bytes).unwrap();
    assert_eq!(saved.entities[id].local, !local);
    fresh.reset();
    fresh.document(saved.entities).unwrap();
    show(fresh);
    assert_eq!(r.visuals().count(), 2);
    for (actual, expected) in r.visuals().zip(fresh.visuals()) {
        let dot: f32 = (0..4)
            .map(|i| actual.rotation[i] * expected.rotation[i])
            .sum();
        assert!(dot.abs() > 0.999999, "drawn rotation, local={local}");
        assert!((0..3).all(|i| (actual.position[i] - expected.position[i]).abs() < 1e-4));
    }
    for name in [id, "a/c/tip"] {
        let actual = r.live_frame(name).unwrap();
        let expected = fresh.live_frame(name).unwrap();
        assert!(
            actual.translation.abs_diff_eq(expected.translation, 1e-4)
                && actual.rotation.dot(expected.rotation).abs() > 0.999999,
            "{name} local={local}: {actual:?} vs {expected:?}"
        );
    }
}

#[test]
fn replaced_frame_resets_a_spun_body() {
    let (_dir, mut r) = super::tests::fixture();
    let (_reference, mut fresh) = super::tests::fixture();
    for local in [true, false] {
        spun_replacement(
            &mut r,
            &mut fresh,
            local,
            Default::default(),
            [0.3, 0.2, 0.7],
        );
    }
}

#[cfg(test)]
fn random_pose(sample: &mut impl FnMut() -> f32) -> amper_edit::Transform {
    let q = Rotation::from_euler_angles(sample() * 5., sample() * 5., sample() * 5.);
    let mut pose = amper_edit::Transform {
        rotation: serde_json::from_value(serde_json::json!([q.i, q.j, q.k, q.w])).unwrap(),
        ..Default::default()
    };
    for i in 0..3 {
        pose.translation[i] = sample() * 10. - 5.;
        pose.scale[i] = 0.4 + 3. * sample();
    }
    pose
}

// A row inserted between a body and its old parent takes over the whole branch.
#[cfg(test)]
fn new_nearest_parent(
    r: &mut super::Reload,
    fresh: &mut super::Reload,
    sample: &mut impl FnMut() -> f32,
) {
    let mut doc = rotating_pair(true);
    let mut child = doc.remove("a/c").unwrap();
    child.transform = random_pose(sample);
    doc.insert("a/b/c".into(), child.clone());
    child.components.clear();
    doc.insert("a/b/c/tip".into(), child);
    r.reset();
    r.document(doc.clone()).unwrap();
    let root = r.inspected("a").unwrap();
    r.game
        .place(root, [sample() * 9., sample() * 9., sample() * 9.])
        .unwrap();
    doc.entry("a/b".into()).or_default().transform = random_pose(sample);
    r.document(doc.clone()).unwrap();
    fresh.reset();
    fresh.document(doc).unwrap();
    for name in ["a/b/c", "a/b/c/tip"] {
        let actual = r.live_frame(name).unwrap();
        let expected = fresh.live_frame(name).unwrap();
        assert!(
            actual.translation.abs_diff_eq(expected.translation, 1e-3)
                && actual.rotation.dot(expected.rotation).abs() > 0.99999,
            "{name}: {actual:?} vs {expected:?}"
        );
    }
}

// Parent and child bodies both move in one step. The tip keeps its local pose.
#[cfg(test)]
fn nested_step(r: &mut super::Reload, sample: &mut impl FnMut() -> f32) {
    let mut doc = rotating_pair(true);
    doc.get_mut("a").unwrap().transform = random_pose(sample);
    let mut tip = doc["a/c"].clone();
    tip.components.clear();
    let local = tip.transform;
    doc.insert("a/c/tip".into(), tip);
    r.reset();
    r.document(doc).unwrap();
    let before = r.live_frame("a/c").unwrap();
    for name in ["a", "a/c"] {
        let id = r.inspected(name).unwrap();
        let body = &mut r.game.world.bodies[r.game.sim.entities[&id].handle.unwrap()];
        body.set_linvel(vector![sample(), sample(), sample()] * 3., true);
        body.set_angvel(vector![sample(), sample(), sample()] * 5., true);
    }
    r.game.finish(1. / 60., &mut []);
    let parent = r.live_frame("a/c").unwrap();
    assert_ne!(parent, before);
    let expected = parent.compose(local);
    let actual = r.live_frame("a/c/tip").unwrap();
    assert!(
        actual.translation.abs_diff_eq(expected.translation, 1e-4)
            && actual.rotation.dot(expected.rotation).abs() > 0.99999,
        "{actual:?} vs {expected:?}"
    );
}
