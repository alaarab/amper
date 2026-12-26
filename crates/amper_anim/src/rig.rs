use crate::AnimProfiler;
use amper_client_core::{AnimEvent, Error, FrameTime, TimelineId, Timelines};
use glam::{Affine3A, Mat4, Quat, Vec3};

use crate::{
    LayerId, LayerView, Pose, PoseEdit, PoseHooks, RigConfig, RigId,
    body::Body,
    feet::{Feet, FootLocks, Pivot, Step, flat, point},
    graph::{BoundGraph, Fallback, Graph, Timeline},
    layer::{Command, LayerState, LayerStep},
    model::Model,
    procedural::{self, Lean, Presets, Spring},
    trace::Motion,
};

pub(crate) struct Rig {
    pub body: Body,
    pub motion: Motion,
    layers: Vec<LayerState>,
    previous: Pose,
    overlay_times: Vec<Option<f32>>,
    terrain: [(f32, f32); 2], // last height and blend weight per foot
    locks: FootLocks,
    feet: Option<Feet>,
    springs: Vec<Spring>,
    lean: Option<Lean>,
    fallback_lean: Option<Lean>,
    use_look: bool,
    look_turn: Vec3,
    look_axes: Vec<Vec3>,
    /// The last measured velocity. A rig that was just put down has none.
    velocity: Option<Vec3>,
    initialized: bool,
}

pub(crate) struct Frame<'a> {
    pub id: RigId,
    pub model: &'a Model,
    pub graph: &'a BoundGraph,
    pub root: Affine3A,
    pub params: &'a [f32],
    pub commands: &'a mut [Option<Command>],
    pub aim: (Option<Vec3>, f32),
    pub ground: [Option<f32>; 2],
    pub foot_placement_enabled: bool,
    pub time: FrameTime,
    /// World and rig timeline seconds since the rig was last evaluated.
    pub world_dt: f32,
    pub rig_dt: f32,
    /// The rig was out of sight: where it stood then says nothing about its speed now.
    pub resumed: bool,
}

impl Rig {
    pub(crate) fn heap_bytes(&self) -> usize {
        use amper_client_core::vec_bytes;

        self.body.heap_bytes()
            + self.previous.heap_bytes()
            + vec_bytes(&self.layers)
            + self
                .layers
                .iter()
                .map(LayerState::heap_bytes)
                .sum::<usize>()
            + vec_bytes(&self.overlay_times)
            + vec_bytes(&self.springs)
            + vec_bytes(&self.look_axes)
    }

    /// A rig for one character. An error names the graph and the preset that did not bind.
    pub(crate) fn new(
        model: &Model,
        spec: &Graph,
        graph: &BoundGraph,
        config: &RigConfig,
        presets: &Presets,
    ) -> Result<Self, Error> {
        Self::build(model, spec, graph, config, presets)
            .map_err(|error| format!("graph {:?}: {error}", spec.name()).into())
    }

    fn build(
        model: &Model,
        spec: &Graph,
        graph: &BoundGraph,
        config: &RigConfig,
        presets: &Presets,
    ) -> Result<Self, Error> {
        let lean = config
            .lean
            .as_ref()
            .map(|name| {
                spec.lean(Some(name))
                    .ok_or_else(|| {
                        format!("lean preset {name:?} is in neither \"lean\" nor \"lean_fallback\"")
                    })
                    .and_then(|spec| {
                        spec.validate()
                            .map_err(|error| format!("lean preset {name:?}: {error}"))
                    })
            })
            .transpose()?;
        let fallback_lean = if lean.is_none() {
            spec.lean(None)
                .map(Lean::validate)
                .transpose()
                .map_err(|error| format!("lean_fallback preset \"default\": {error}"))?
        } else {
            None
        };
        let springs = config
            .springs
            .as_ref()
            .map(|name| {
                spec.springs
                    .get(name)
                    .ok_or_else(|| -> Error {
                        format!("spring preset {name:?} is not in \"springs\"").into()
                    })?
                    .bind(&model.skeleton)
                    .map_err(|error| -> Error { format!("spring preset {name:?}: {error}").into() })
            })
            .transpose()?
            .unwrap_or_default();
        Ok(Self {
            body: Body::new(&model.skeleton),
            previous: Pose::rest(&model.skeleton),
            overlay_times: if graph.layers.len() > 1 {
                vec![None; model.skeleton.bone_count()]
            } else {
                Vec::new()
            },
            motion: Motion::default(),
            layers: graph
                .layers
                .iter()
                .map(|layer| LayerState::new(model, layer))
                .collect(),
            terrain: Default::default(),
            locks: FootLocks::default(),
            feet: config
                .foot_placement
                .as_ref()
                .map_or(Ok(model.feet), |name| {
                    presets
                        .feet
                        .bind(name, &model.skeleton)
                        .map(Some)
                        .map_err(|error| format!("foot placement preset {name:?}: {error}"))
                })?,
            springs,
            lean,
            fallback_lean,
            use_look: config.look,
            look_turn: Vec3::ZERO,
            look_axes: Vec::with_capacity(graph.look.len()),
            velocity: None,
            initialized: false,
        })
    }

    /// The state a layer is in, whether or not a played clip covers it.
    pub(crate) fn state(&self, layer: usize) -> Option<usize> {
        self.layers.get(layer).map(|layer| layer.state)
    }

    pub(crate) fn take_motion(&mut self, layer: LayerId) -> Option<crate::RootMotion> {
        let motion = &mut self.layers.get_mut(layer.0 as usize)?.motion;
        if motion.applied {
            return None;
        }
        motion.applied = true;
        Some(motion.local.delta)
    }
    pub(crate) fn clear_motion(&mut self) {
        for layer in &mut self.layers {
            layer.motion.raw.delta = Default::default();
            layer.motion.local.delta = Default::default();
            layer.events.clear();
        }
    }

    pub(crate) fn reset_foot_placement(&mut self) {
        self.terrain = Default::default();
        self.locks = FootLocks::default();
    }

    /// Seeks every layer to `seconds` for the next update.
    pub(crate) fn seek(&mut self, seconds: f32) {
        for layer in &mut self.layers {
            layer.seek(seconds);
        }
    }

    pub(crate) fn planted(&self) -> Option<u8> {
        let feet = self.feet.as_ref()?;
        let globals = self.body.globals();
        let toe_heights = || feet.legs.map(|leg| point(globals[leg.toe]).y);
        Some(self.locks.planted(toe_heights) as u8)
    }

    pub(crate) fn initialized(&self) -> bool {
        self.initialized
    }

    pub(crate) fn layer_view<'a>(
        &'a self,
        layer: LayerId,
        graph: &'a BoundGraph,
    ) -> Option<LayerView<'a>> {
        let index = layer.0 as usize;
        Some(LayerView::new(
            self.layers.get(index)?,
            graph.layers.get(index)?,
        ))
    }

    pub(crate) fn update(
        &mut self,
        frame: Frame<'_>,
        events: &mut Vec<AnimEvent>,
        hooks: &mut Option<&mut dyn PoseHooks>,
        profiler: &mut AnimProfiler,
    ) {
        let Frame {
            id,
            model,
            graph,
            root: root_xf,
            params,
            commands,
            aim,
            ground,
            foot_placement_enabled,
            time,
            world_dt,
            rig_dt,
            resumed,
        } = frame;
        let skeleton = &model.skeleton;
        let root = Mat4::from(root_xf);
        let position = point(root);
        // Its feet and its speed start anew where a rig was put down.
        let leaped = resumed
            || (self.initialized
                && self.feet.is_some()
                && is_leap(
                    position.distance(self.motion.root),
                    root.y_axis.truncate().length(),
                    world_dt,
                ));
        let tracked = self.initialized && !leaped;
        let root_rotation = root.to_scale_rotation_translation().1.normalize();
        let fwd = self.feet.as_ref().map_or(Vec3::Z, |feet| feet.forward);
        let facing = (root_rotation * fwd).normalize_or_zero();
        let yaw = facing.x.atan2(facing.z);
        let raw_velocity = if tracked && world_dt > 0.0 {
            flat(position - self.motion.root) / world_dt
        } else {
            Vec3::ZERO
        };
        let param = |index: Option<usize>| index.map(|i| params[i]);
        let speed = param(graph.speed).unwrap_or(raw_velocity.length()).max(0.0);
        let angle = param(graph.move_angle).map_or_else(
            || {
                if raw_velocity.length_squared() > 1e-6 {
                    crate::feet::angle_delta(yaw, raw_velocity.x.atan2(raw_velocity.z))
                } else {
                    0.0
                }
            },
            f32::to_radians,
        );
        let travel = Quat::from_rotation_y(yaw + angle) * Vec3::Z * speed;
        let planted = usize::from(self.planted().unwrap_or(0));
        let foot_ease = graph.foot_ease.map(|ease| {
            self.feet
                .and_then(|feet| feet.limits.release)
                .unwrap_or(ease)
        });
        let mut idle = self.layers[graph.locomotion].is_idle(&graph.layers[graph.locomotion]);
        // From here to `finish` the pose is written, and only `body` knows its transforms.
        let mut body = self.body.evaluate(skeleton, root);
        let pose = body.pose_mut();
        pose.copy_from(&skeleton.rest);
        for (i, (state, layer)) in self.layers.iter_mut().zip(&graph.layers).enumerate() {
            let dt = match layer.timeline {
                Timeline::World => world_dt,
                Timeline::Rig => rig_dt,
            };
            state.step(
                LayerStep {
                    model,
                    layer,
                    params,
                    speed,
                    feet: self.feet.as_ref(),
                    place_feet: i == graph.locomotion
                        && foot_placement_enabled
                        && self.feet.is_some()
                        && foot_ease.is_some(),
                    dt,
                    now: time.now,
                    planted,
                    idle,
                    command: commands[i].take(),
                    rig: id,
                    index: LayerId(i as u32),
                },
                events,
                match hooks {
                    Some(hooks) if i != graph.locomotion => {
                        Some((&mut **hooks, self.overlay_times.as_mut_slice()))
                    }
                    _ => None,
                },
                profiler,
            );
            if i == graph.locomotion {
                idle = state.is_idle(layer);
            }
            if state.weight > 0.0 {
                let start = profiler.start();
                if layer.additive {
                    pose.add(&state.pose, &layer.mask, state.weight);
                } else {
                    pose.blend(&state.pose, &layer.mask, state.weight);
                }
                AnimProfiler::record(&mut profiler.stats.blend_ms, start);
            }
        }

        let base = &self.layers[graph.locomotion];
        let base_layer = &graph.layers[graph.locomotion];
        let base_state = base_layer.states.get(base.state);
        let fallback = base.fallback();
        let pivot = (fallback == Some(Fallback::ProceduralPivot)).then(|| {
            let remaining = param(graph.turn_angle)
                .unwrap_or_else(|| angle.to_degrees())
                .to_radians();
            Pivot {
                aim: yaw + remaining,
                remaining: (remaining.abs() / 1080.0_f32.to_radians()).max(0.10),
            }
        });

        let acceleration = param(graph.acceleration).unwrap_or_else(|| match self.velocity {
            Some(last) if world_dt > 0.0 && tracked => {
                ((raw_velocity - last).dot(facing) / world_dt).clamp(-40.0, 40.0)
            }
            _ => 0.0,
        });
        // A frame without time measures nothing and leaves the last velocity.
        if world_dt > 0.0 || !tracked {
            self.velocity = tracked.then_some(raw_velocity);
        }
        // The bound per-unit preset, or the model's own legs when the rig names none.
        let feet = self.feet;
        if let Some(feet) = &feet {
            let lean = self
                .lean
                .or(self.fallback_lean.filter(|_| fallback.is_some()));
            if let Some(lean) = lean {
                let (reach, pitch) = match fallback {
                    Some(Fallback::ProceduralStart) => lean.reach(base.elapsed, false),
                    Some(Fallback::ProceduralStop) => lean.reach(base.elapsed, true),
                    _ => (0.0, 0.0),
                };
                let (offset, chest_pitch) = if self.lean.is_some() {
                    lean.motion(base.phase, speed, acceleration)
                } else {
                    (Vec3::ZERO, 0.0)
                };
                // The chest pitches about an axis of the pose before the pelvis moves.
                let chest = feet.torso;
                let chest_parent = (chest_pitch != 0.0).then(|| body.parent(chest));
                if offset != Vec3::ZERO || reach != 0.0 || pitch != 0.0 {
                    let turn = Quat::from_rotation_y(yaw);
                    let inverse = body.parent(feet.pelvis).inverse();
                    let moved = body.pose().translations[feet.pelvis]
                        + inverse.transform_vector3(turn * (offset + Vec3::Z * reach));
                    body.set_translation(feet.pelvis, moved);
                    let axis = inverse.transform_vector3(turn * Vec3::X).normalize();
                    let turned =
                        Quat::from_axis_angle(axis, pitch) * body.pose().rotations[feet.pelvis];
                    body.set_rotation(feet.pelvis, turned.normalize());
                }
                if let Some(parent) = chest_parent {
                    let axis = parent
                        .inverse()
                        .transform_vector3(Vec3::Y.cross(facing))
                        .normalize();
                    let turned =
                        Quat::from_axis_angle(axis, chest_pitch) * body.pose().rotations[chest];
                    body.set_rotation(chest, turned.normalize());
                }
            }
        }

        if let Some(hooks) = hooks {
            let mut edit = PoseEdit {
                rig: id,
                root: root_xf,
                rig_dt,
                world_dt,
                skeleton,
                pose: body.pose_mut(),
                layers: &self.layers,
                graph_layers: &graph.layers,
                edited: false,
            };
            amper_client_core::heap_scope!(Game, hooks.edit_pose(&mut edit));
            let (edited, pose) = (edit.edited, body.pose());
            debug_assert!(
                !edited
                    || pose.translations.iter().all(|t| t.is_finite())
                        && pose
                            .rotations
                            .iter()
                            .all(|q| q.is_finite() && q.is_normalized()),
                "PoseHooks::edit_pose wrote a non-finite translation or a non-unit rotation"
            );
        }

        let ik = profiler.start();
        if foot_placement_enabled && let Some((feet, ease)) = feet.as_ref().zip(foot_ease) {
            if leaped {
                self.locks.forget_place();
            }
            let reverse = base_state.is_some_and(|state| state.reverse);
            let stepped_yaw = base_state
                .and_then(|state| state.orient_warp)
                .filter(|_| speed > 0.3)
                .map(|(param, limit)| {
                    let angle = params[param].to_radians();
                    let angle = if reverse {
                        crate::feet::angle_delta(std::f32::consts::PI, angle)
                    } else {
                        angle
                    };
                    (angle, limit.min(feet.limits.yaw))
                });
            let warp = stepped_yaw.map_or(0.0, |(angle, limit)| angle.clamp(-limit, limit));
            let moving_cycle =
                base_state.is_some_and(|state| state.speed_warp) && base.pose_speed > 0.05;
            let stride_yaw = stepped_yaw.map(|(angle, _)| angle).filter(|_| moving_cycle);
            let old_contacts = self.locks.contacts();
            let cycle = base
                .playback
                .and_then(|selection| model.take(selection.clip))
                .filter(|take| {
                    moving_cycle
                        && take.clip.duration > 0.0
                        && base_state
                            .and_then(|state| state.looped)
                            .unwrap_or(take.looped)
                });
            let cycle_seconds = cycle.map(|take| take.clip.duration);
            let redirect = reverse || stride_yaw.is_some_and(|angle| angle.abs() > 0.9);
            let near_contact = cycle
                .filter(|_| redirect && base_state.is_some_and(|state| state.contacts))
                .map_or([false; 2], |take| {
                    // A redirected foot can reach the floor just before its
                    // marker. Look one source frame ahead in playback order.
                    let sign = if reverse { -1.0 } else { 1.0 };
                    let at =
                        (base.at + sign / f32::from(take.clip.fps)).rem_euclid(take.clip.duration);
                    let mirror = usize::from(base.playback.is_some_and(|s| s.mirrored));
                    std::array::from_fn(|side| {
                        crate::model::contains(take.contacts(Some(feet), side ^ mirror), at)
                    })
                });
            let mut ground = ground;
            let query = base_state.is_some_and(|state| state.terrain);
            for (side, (height, weight)) in self.terrain.iter_mut().enumerate() {
                let sample = if query && let Some(hook) = hooks {
                    let ball = point(body.global(feet.legs[side].toe));
                    amper_client_core::heap_scope!(Game, hook.ground_height(id, ball))
                } else {
                    None
                };
                let delta = world_dt / ease.max(0.001);
                if let Some(y) = sample.filter(|y| y.is_finite()) {
                    *height = y;
                    *weight = (*weight + delta).min(1.);
                } else if leaped {
                    *weight = 0.;
                } else {
                    *weight = (*weight - delta).max(0.);
                }
                if *weight > 0. {
                    let floor = ground[side]
                        .unwrap_or_else(|| root.transform_point3(Vec3::Y * base.floor[side]).y);
                    ground[side] = Some(floor + (*height - floor) * *weight);
                }
            }
            self.locks.apply(
                feet,
                &mut body,
                Step {
                    root,
                    yaw,
                    pivot,
                    velocity: travel,
                    pose_speed: base.pose_speed,
                    stationary_support: idle || fallback == Some(Fallback::ProceduralStop),
                    procedural_stop: fallback == Some(Fallback::ProceduralStop),
                    starting: moving_cycle && cycle_seconds.is_none() && speed > 0.3,
                    reverse_cycle: reverse
                        && cycle.is_some()
                        && base_state.is_some_and(|state| state.contacts),
                    warp,
                    stride_warp: moving_cycle,
                    stride_yaw,
                    ground: std::array::from_fn(|side| {
                        ground[side]
                            .unwrap_or_else(|| root.transform_point3(Vec3::Y * base.floor[side]).y)
                    }),
                    queried: self.terrain.map(|(_, weight)| weight > 0.),
                    terrain: ground,
                    contacts: base.contacts,
                    near_contact,
                    cycle_seconds,
                    dt: world_dt,
                    ease,
                },
            );
            for (side, active) in self.locks.contacts().into_iter().enumerate() {
                if active && !old_contacts[side] && !leaped {
                    events.push(AnimEvent::FootContact {
                        rig: id,
                        foot: side as u8,
                        speed,
                    });
                }
            }
        }
        self.look_axes.clear();
        if self.use_look
            && let Some(&(head, _)) = graph.look.last()
        {
            let (target, weight) = aim;
            let desired = target
                .filter(|_| weight > 0. && facing != Vec3::ZERO)
                .map(|target| (target - point(body.global(head))).normalize_or_zero())
                .filter(|direction| *direction != Vec3::ZERO)
                .map(|direction| {
                    Quat::from_rotation_arc(facing, direction)
                        .to_scaled_axis()
                        .clamp_length_max(graph.look_limit)
                        * weight
                });
            let turn = if graph.look_half_life > 0. {
                let factor = 1. - (-rig_dt / graph.look_half_life).exp2();
                self.look_turn = self.look_turn.lerp(desired.unwrap_or_default(), factor);
                if desired.is_none() && self.look_turn.length_squared() < 1e-12 {
                    self.look_turn = Vec3::ZERO;
                }
                (self.look_turn != Vec3::ZERO).then_some(self.look_turn)
            } else {
                desired
            };
            if let Some(turn) = turn {
                procedural::aim_axes(&mut body, &graph.look, turn, &mut self.look_axes);
            }
        }
        for spring in &mut self.springs {
            spring.drive(&mut body, fwd * acceleration, rig_dt);
        }
        procedural::aim(&mut body, &graph.look, &self.look_axes);
        body.finish();
        AnimProfiler::record(&mut profiler.stats.ik_ms, ik);
        let (bone, bone_step_degrees) = if self.initialized {
            let mut smallest = 1.0_f32;
            let mut bone = 0;
            for joint in &skeleton.skin.joints {
                let index = joint.bone as usize;
                let dot = self.body.pose().rotations[index]
                    .dot(self.previous.rotations[index])
                    .abs();
                if dot < smallest {
                    smallest = dot;
                    bone = index;
                }
            }
            (bone, (2.0 * smallest.clamp(0.0, 1.0).acos()).to_degrees())
        } else {
            (0, 0.0)
        };
        let hip = self
            .feet
            .as_ref()
            .map_or(position, |feet| point(self.body.globals()[feet.pelvis]));
        self.motion = Motion {
            rig: id,
            root: position,
            yaw,
            hip,
            clip: base.playback.map(|s| s.clip),
            clip_seconds: base.at,
            speed,
            feet: self.feet.as_ref().map_or([[position; 2]; 2], |feet| {
                let globals = self.body.globals();
                feet.legs
                    .map(|leg| [point(globals[leg.ankle]), point(globals[leg.toe])])
            }),
            lock_weights: self.locks.weights(),
            bone,
            bone_step_degrees,
            hip_step: if self.initialized {
                hip.distance(self.motion.hip)
            } else {
                0.0
            },
            strike: self.layers.iter().any(|layer| layer.strike),
        };
        self.previous.copy_from(self.body.pose());
        self.initialized = true;
    }
}

/// Whether a rig of this size was put somewhere else instead of moving there: half a metre
/// more than 40 m/s cover in the time.
fn is_leap(distance: f32, scale: f32, seconds: f32) -> bool {
    distance > 0.5 * scale + 40.0 * seconds
}

#[test]
fn runs_and_dashes_are_not_leaps() {
    // Every frame, at a quarter of the rate, and across a stall.
    for seconds in [1.0 / 240.0, 1.0 / 60.0, 4.0 / 60.0, 0.25] {
        for speed in [5.0, 12.0, 40.0] {
            assert!(!is_leap(speed * seconds, 1.0, seconds));
        }
        assert!(is_leap(20.0, 1.0, seconds));
    }
    assert!(is_leap(1.5, 1.0, 1.0 / 60.0));
}

pub(crate) fn dt(timelines: &Timelines, id: TimelineId, time: FrameTime) -> f32 {
    // Direct callers may use FrameTime alone without beginning shared timelines.
    let world = timelines.dt(TimelineId::World);
    if world == 0.0 && timelines.scale(TimelineId::World) == 1.0 {
        time.dt.max(0.0)
    } else {
        timelines
            .layer_dt(amper_client_core::PresentationLayer::Animation, id)
            .max(0.0)
    }
}

#[test]
fn animation_layer_scales_rig_delta() {
    use amper_client_core::{HitStop, PresentationLayer};
    let mut clocks = Timelines::default();
    let frame = FrameTime {
        dt: 0.02,
        ..Default::default()
    };
    clocks.begin(frame);
    let rig = TimelineId::Rig(amper_client_core::RigId(0));
    assert_eq!(dt(&clocks, rig, frame), frame.dt);
    assert!(clocks.hold_layer(
        PresentationLayer::Animation,
        HitStop {
            seconds: 0.05,
            scale: 0.25
        }
    ));
    assert_eq!(dt(&clocks, rig, frame), frame.dt * 0.25);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Anim, figure};
    use amper_assets::ModelId;
    use amper_client_core::{DataPath, PaletteArena};

    const MODEL: ModelId = ModelId(0);

    struct Nod;

    impl PoseHooks for Nod {
        fn ground_height(&mut self, _: RigId, _: Vec3) -> Option<f32> {
            Some(0.02)
        }
        fn edit_pose(&mut self, edit: &mut PoseEdit<'_>) {
            edit.rotations_mut()[4] = Quat::from_rotation_x(0.1);
        }
    }

    /// The most transforms one rig works out in a frame of standing, turning, running and stopping,
    /// and the bones it has. Every frame has to work out each bone at least once.
    fn most(parts: u32, config: &RigConfig, hook: bool) -> Result<(usize, usize), Error> {
        let mut anim = Anim::with_capacity(1);
        anim.register_model(MODEL, &figure::figure(0.0))?;
        let graph = anim.load_graph(
            &DataPath::from_bytes("figure.json", figure::graph(parts).into_bytes(), 0),
            &Default::default(),
        )?;
        let rig = anim.add_rig(MODEL, graph, config);
        assert_eq!(anim.binding_error(MODEL, graph), None);
        let params =
            ["speed", "accel", "move_angle", "turn_angle"].map(|name| anim.param(graph, name));
        let bones = anim.pose(rig).expect("a bound rig").rotations.len();
        let count = |anim: &mut Anim| {
            let mut rig = anim.rig(rig);
            let unit = rig.unit_mut().expect("a rig");
            unit.rig.as_mut().expect("a bound rig").body.take_count()
        };
        // Making the rig worked out a rest pose. That is no frame's work.
        count(&mut anim);
        let mut clocks = Timelines::new(1);
        let mut palettes = PaletteArena::new(1, bones);
        let mut nod = Nod;
        let mut most = 0;
        let mut z = 0.0;
        for frame in 0..160_u32 {
            let [speed, turn] =
                [[0.0, 0.0], [0.0, 80.0], [4.0, 0.0], [0.0, 0.0]][frame as usize / 40];
            for (param, value) in params.into_iter().zip([speed, 10.0, 50.0, turn]) {
                anim.rig(rig).set_param(param, value);
            }
            z += speed / 60.0;
            anim.rig(rig)
                .set_root(Affine3A::from_translation(Vec3::Z * z));
            anim.rig(rig).look_at(Some(Vec3::new(3.0, 1.0, z)), 1.0);
            let time = FrameTime {
                index: frame.into(),
                now: f64::from(frame) / 60.0,
                dt: 1.0 / 60.0,
                real_dt: 1.0 / 60.0,
                fixed: true,
            };
            clocks.begin(time);
            let hooks = hook.then_some(&mut nod as &mut dyn PoseHooks);
            anim.update_with_hooks(time, &clocks, &mut palettes, hooks);
            clocks.end_frame();
            let count = count(&mut anim);
            assert!(count >= bones, "frame {frame}: {count} for {bones} bones");
            most = most.max(count);
        }
        Ok((most, bones))
    }

    #[test]
    fn a_rig_works_out_its_transforms_about_once_a_frame() -> Result<(), Error> {
        let plain = RigConfig::default();
        let full = RigConfig {
            springs: Some("tail".into()),
            lean: Some("lean".into()),
            look: true,
            ..Default::default()
        };
        // Without foot placement and without edits, exactly one pass.
        let (count, bones) = most(0b10000, &plain, false)?;
        assert_eq!(count, bones);
        // Two passes before: the feet read the pelvis and the legs, then move them.
        let (count, bones) = most(0, &plain, false)?;
        assert!(
            (bones + 1..=bones + 9).contains(&count),
            "{count} for {bones} bones"
        );
        // Five passes before: lean, hook, a turned pelvis, feet, and springs with look. Worked out
        // again are the root and pelvis that the lean read before the hook (2), the pelvis and legs
        // for the turn (9) and for the feet (9), the torso once (1) and the look's chain (3). The
        // turn alone is more than the feet need without it.
        let (count, bones) = most(0b1101, &full, true)?;
        assert!(
            (bones + 10..=bones + 24).contains(&count),
            "{count} for {bones} bones"
        );
        Ok(())
    }
}
