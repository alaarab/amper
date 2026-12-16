use super::*;
use amper_physics::{
    World,
    character::Character,
    rapier::prelude::{ColliderHandle, QueryFilter, Ray},
};
use glam::{Quat, Vec2, Vec3, Vec4};
pub const API: &[&str] = &[
    "Vec2(x,y)",
    "Vec3(x,y,z)",
    "Color(r,g,b,a)",
    "Quat(x,y,z,w)",
    "actor.position",
    "actor.get(component,field)",
    "actor.set(component,field,value)",
    "input(action)",
    "translate(delta)",
    "query(component)",
    "spawn(component)",
    "despawn(entity)",
    "play(clip)",
    "blend(clip,seconds)",
    "audio(sound)",
    "spatial(sound,position)",
    "stop(sound)",
    "scene(path)",
    "emit(signal)",
    "connect(signal,handler)",
    "timer(ticks,signal)",
    "random()",
    "raycast(origin,direction,length)",
    "move_and_slide(velocity)",
    "impulse(axis,value)",
    "fn ready()",
    "fn process(dt)",
    "fn physics_process(dt)",
    "fn on_input(event)",
];
#[derive(Clone, Debug)]
pub struct Handle(pub String);
#[derive(Default)]
pub struct Frame {
    pub entities: BTreeMap<String, Entity>,
    pub id: String,
    pub effects: Vec<(String, Effect)>,
    pub input: BTreeMap<String, i64>,
    pub tick: u64,
    pub seed: u64,
    pub connections: BTreeMap<(String, String), String>,
    pub timers: BTreeSet<(u64, String, String)>,
    pub serial: u64,
    pub operations: Arc<std::sync::atomic::AtomicUsize>,
    pub checkpoint: Option<amper_physics::Snapshot>,
    pub physics: Option<Arc<Mutex<Physics>>>,
    pub debug: Option<DebugHook>,
}
pub struct Location<'a> {
    pub line: usize,
    pub module: Option<&'a str>,
    pub stack: Vec<String>,
}
pub type DebugHook = Arc<dyn Fn(&str, Location<'_>, &Scope<'_>) + Send + Sync>;
#[derive(Default)]
pub struct Physics {
    pub world: World,
    pub characters: BTreeMap<String, ColliderHandle>,
}
impl Frame {
    fn send(&mut self, e: Effect) {
        self.effects.push((self.id.clone(), e))
    }
}
#[allow(deprecated, reason = "Rhai marks its debugger hook volatile")]
pub fn engine(shared: Arc<Mutex<Frame>>) -> Engine {
    let mut e = Engine::new();
    // Rhai reserves spawn. Only map the token, leaving comments and strings intact.
    e.on_parse_token(|token, _, _| match token {
        rhai::Token::Reserved(s) if &*s == "spawn" => rhai::Token::Identifier(s),
        other => other,
    });
    let operations = shared.lock().unwrap().operations.clone();
    e.on_progress(move |_| {
        (operations.fetch_add(1, std::sync::atomic::Ordering::Relaxed) >= 131072)
            .then(|| "Tick operation budget exceeded".into())
    });
    e.set_module_resolver(rhai::module_resolvers::StaticModuleResolver::new())
        .disable_symbol("eval")
        .set_max_operations(32768)
        .set_max_call_levels(24)
        .set_max_expr_depths(48, 32)
        .set_max_variables(256)
        .set_max_functions(128)
        .set_max_modules(16)
        .set_max_array_size(1024)
        .set_max_map_size(256)
        .set_max_string_size(8192)
        .on_print(|_| {})
        .on_debug(|_, _, _| {});
    macro_rules! bind{($name:expr,|$f:ident $(,$arg:ident:$ty:ty)*|$body:expr)=>{{
 let frame=shared.clone();
 e.register_fn($name,move |$($arg:$ty),*|{let $f=&mut *frame.lock().unwrap();$body});
 }}}
    macro_rules! vector{($t:ty,$name:literal,$($x:ident),+)=>{{
 e.register_type_with_name::<$t>($name).register_fn($name,|$($x:f64),+|<$t>::new($($x as f32),+))
 .register_fn("+",|a:$t,b:$t|a+b).register_fn("-",|a:$t,b:$t|a-b).register_fn("*",|a:$t,b:f64|a*b as f32);
 $(e.register_get_set(stringify!($x),|v:&mut $t|v.$x as f64,|v:&mut $t,n:f64|v.$x=n as f32);)+
 }}}
    vector!(Vec2, "Vec2", x, y);
    vector!(Vec3, "Vec3", x, y, z);
    vector!(Vec4, "Color", x, y, z, w);
    e.register_type_with_name::<Quat>("Quat")
        .register_fn("Quat", |x: f64, y: f64, z: f64, w: f64| {
            Quat::from_xyzw(x as _, y as _, z as _, w as _)
        })
        .register_fn("*", |q: Quat, v: Vec3| q * v)
        .register_fn("*", |q: Quat, r: Quat| q * r);
    e.register_type_with_name::<Handle>("Entity");
    let data = shared.clone();
    e.register_get("position", move |h: &mut Handle| {
        data.lock()
            .unwrap()
            .entities
            .get(&h.0)
            .map_or(Vec3::ZERO, |e| e.transform.translation)
    });
    bind!("get", |f, h: &mut Handle, c: &str, k: &str| f
        .entities
        .get(&h.0)
        .and_then(|e| e.components.get(c)?.get(k))
        .map_or(Dynamic::UNIT, dynamic));
    bind!("set", |f, h: &mut Handle, c: &str, k: &str, v: Dynamic| {
        if c == "Script" || c == "ScriptResource" {
            return false;
        }
        if let Some(old) = f
            .entities
            .get_mut(&h.0)
            .and_then(|e| e.components.get_mut(c)?.get_mut(k))
            && dynamic(old).type_id() == v.type_id()
            && let Some(new) = field(v)
        {
            let before = std::mem::replace(&mut old.value, new.value);
            if !old.valid() {
                old.value = before;
                return false;
            }
            true
        } else {
            false
        }
    });
    bind!(
        "translate",
        |f, v: Vec3| if let Some(e) = f.entities.get_mut(&f.id) {
            e.transform.translation += v
        }
    );
    bind!("query", |f, c: &str| f
        .entities
        .iter()
        .filter(|(_, e)| e.components.contains_key(c))
        .take(1024)
        .map(|(k, _)| Dynamic::from(Handle(k.clone())))
        .collect::<rhai::Array>());
    bind!("spawn", |f, c: &str| {
        if f.entities.len() >= LIMIT || c == "Script" || c.is_empty() || c.len() > 64 {
            return Err::<Handle, Box<rhai::EvalAltResult>>(
                "Invalid spawn or entity limit exceeded".into(),
            );
        }
        for _ in 0..=f.entities.len() {
            f.serial = f.serial.wrapping_add(1);
            let id = format!("script-{}", f.serial);
            if !f.entities.contains_key(&id) {
                let mut e = Entity::default();
                e.components.insert(c.into(), Component::default());
                f.entities.insert(id.clone(), e);
                return Ok(Handle(id));
            }
        }
        Err("No free entity ID".into())
    });
    bind!("despawn", |f, h: Handle| f.entities.remove(&h.0).is_some());
    bind!("input", |f, k: &str| f
        .input
        .get(k)
        .copied()
        .unwrap_or_default());
    bind!("random", |f| {
        f.seed = f.seed.wrapping_mul(6364136223846793005).wrapping_add(1);
        (f.seed >> 11) as f64 / 9007199254740992.0
    });
    bind!("connect", |f, s: String, h: String| {
        if f.connections.len() < 4096 {
            f.connections.insert((f.id.clone(), s), h);
        }
    });
    bind!("timer", |f, t: i64, s: String| {
        if f.timers.len() < 4096 {
            f.timers
                .insert((f.tick.saturating_add(t.max(1) as u64), f.id.clone(), s));
        }
    });
    bind!("emit", |f, s: String| f.send(Effect::Signal(s)));
    bind!("play", |f, s: String| f.send(Effect::Animate(s)));
    bind!("blend", |f, s: String, v: f64| f.send(Effect::Blend(s, v)));
    bind!("audio", |f, s: String| f.send(Effect::Audio(s)));
    bind!("stop", |f, s: String| f.send(Effect::Stop(s)));
    bind!("spatial", |f, s: String, v: Vec3| f
        .send(Effect::Spatial(s, v)));
    bind!("scene", |f, s: String| f.send(Effect::Scene(s)));
    bind!("impulse", |f, i: i64, v: i64| if (0..3).contains(&i) {
        f.send(Effect::Impulse(i as usize, v))
    });
    bind!("raycast", |f, o: Vec3, d: Vec3, n: f64| {
        if !o.is_finite()
            || !d.is_finite()
            || d == Vec3::ZERO
            || !(0.0..=f32::MAX as f64).contains(&n)
        {
            return -1.0;
        }
        f.physics
            .as_ref()
            .and_then(|p| {
                p.lock().unwrap().world.raycast(
                    &Ray::new(o.to_array().into(), d.to_array().into()),
                    n as f32,
                    QueryFilter::default(),
                )
            })
            .map_or(-1.0, |(_, hit)| hit.time_of_impact as f64)
    });
    bind!("move_and_slide", |f, v: Vec3| {
        let Some(p) = &f.physics else {
            return Vec3::ZERO;
        };
        let mut p = p.lock().unwrap();
        let Some(&h) = p.characters.get(&f.id) else {
            return Vec3::ZERO;
        };
        if !v.is_finite()
            || !p
                .world
                .colliders
                .get(h)
                .and_then(|c| c.parent())
                .and_then(|b| p.world.bodies.get(b))
                .is_some_and(|b| {
                    b.body_type()
                        == amper_physics::rapier::prelude::RigidBodyType::KinematicPositionBased
                })
        {
            return Vec3::ZERO;
        }
        f.checkpoint.get_or_insert_with(|| p.world.snapshot());
        let motion = Character::default().move_and_slide(&mut p.world, h, v.to_array().into());
        Vec3::from_array(motion.translation.into())
    });
    // Keep the last scope at each active call depth. Rhai exposes call arguments
    // but only the innermost scope at a stop. A caller is suspended at its call site.
    #[cfg(all(feature = "client", not(target_arch = "wasm32")))]
    let scopes = Mutex::new(BTreeMap::<usize, Scope<'static>>::new());
    e.register_debugger(
        |_, d| d,
        move |ctx, _, node, module, pos| {
            let (id, debug) = {
                let f = shared.lock().unwrap();
                (f.id.clone(), f.debug.clone())
            };
            #[cfg(all(feature = "client", not(target_arch = "wasm32")))]
            if debug.is_none() && amper_client::debug::active() {
                let Some(line) = pos
                    .line()
                    .filter(|_| matches!(node, rhai::ASTNode::Stmt(_)))
                else {
                    return Ok(rhai::debugger::DebuggerCommand::StepInto);
                };
                use amper_client::debug::{ScriptFrame, inspect_statement};
                let resource = module.unwrap_or_default().trim_end_matches(".rhai");
                let depth = ctx.debugger().map_or(0, |d| d.call_stack().len());
                let mut saved = scopes.lock().unwrap();
                saved.retain(|level, _| *level < depth);
                let mut snapshot = Scope::new();
                for (key, _, value) in ctx.scope().iter().take(128) {
                    snapshot.push_dynamic(key.to_owned(), value);
                }
                saved.insert(depth, snapshot);
                let probe = Probe(Arc::downgrade(&shared));
                inspect_statement(
                    resource,
                    line,
                    depth,
                    || {
                        let mut frames = vec![ScriptFrame {
                            name: id.clone(),
                            source: format!(
                                "{}:{line}",
                                if resource.is_empty() {
                                    "scene"
                                } else {
                                    resource
                                }
                            ),
                            locals: ctx
                                .scope()
                                .iter()
                                .take(64)
                                .map(|(k, _, v)| {
                                    (k.to_owned(), v.to_string().chars().take(256).collect())
                                })
                                .collect(),
                        }];
                        if let Some(d) = ctx.debugger() {
                            for (i, frame) in d.call_stack().iter().rev().take(63).enumerate() {
                                frames.push(ScriptFrame {
                                    name: frame.fn_name.to_string(),
                                    source: format!(
                                        "{}:{}",
                                        frame.source.as_deref().unwrap_or("scene"),
                                        frame.pos.line().unwrap_or(0)
                                    ),
                                    locals: frame
                                        .args
                                        .iter()
                                        .take(32)
                                        .enumerate()
                                        .map(|(i, v)| {
                                            (
                                                format!("arg{i}"),
                                                v.to_string().chars().take(256).collect(),
                                            )
                                        })
                                        .collect(),
                                });
                                if let Some(scope) = saved.get(&(depth - i)) {
                                    let item = frames.last_mut().unwrap();
                                    for (key, _, v) in scope.iter().take(64) {
                                        item.locals.insert(
                                            key.to_owned(),
                                            v.to_string().chars().take(256).collect(),
                                        );
                                    }
                                }
                            }
                        }
                        frames
                    },
                    |frame, expr| {
                        if frame == 0 {
                            return probe.watch(expr, ctx.scope());
                        }
                        saved.get(&depth.saturating_sub(frame - 1)).map_or_else(
                            || "Scope unavailable".into(),
                            |scope| probe.watch(expr, scope),
                        )
                    },
                    |expr| {
                        probe
                            .condition(expr, ctx.scope())
                            .map_err(|e| e.to_string())
                    },
                );
                return Ok(rhai::debugger::DebuggerCommand::StepInto);
            }
            if let Some(cb) = debug {
                if matches!(node, rhai::ASTNode::Stmt(_))
                    && let Some(line) = pos.line()
                {
                    let stack = ctx
                        .debugger()
                        .map(|d| {
                            d.call_stack()
                                .iter()
                                .map(|frame| frame.fn_name.to_string())
                                .collect()
                        })
                        .unwrap_or_default();
                    cb(
                        &id,
                        Location {
                            line,
                            module,
                            stack,
                        },
                        ctx.scope(),
                    );
                }
                Ok(rhai::debugger::DebuggerCommand::StepInto)
            } else {
                Ok(rhai::debugger::DebuggerCommand::Continue)
            }
        },
    );
    e
}
