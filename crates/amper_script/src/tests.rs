use super::*;
use amper_edit::JsonScene;
#[derive(Default)]
struct Player(Vec<Effect>);
impl Host for Player {
    fn input(&self, action: &str) -> i64 {
        i64::from(action == "right")
    }
    fn effect(&mut self, _: &str, e: Effect) {
        self.0.push(e)
    }
}
fn play(src: &str, ticks: usize) -> (JsonScene, Vec<Effect>) {
    let mut r = Runtime::default();
    r.reload(src).unwrap();
    let mut e = Entity::default();
    r.program().attach(&mut e);
    let mut s = JsonScene::new("game.json".into(), [("player".into(), e)].into());
    let mut host = Player::default();
    for _ in 0..ticks {
        r.tick(&mut s, &mut host).unwrap()
    }
    (s, host.0)
}
#[test]
fn race_replay() {
    let (s, fx) = play(SAMPLE, 60);
    let (second, events) = play(SAMPLE, 60);
    assert_eq!(s.encode().unwrap(), second.encode().unwrap());
    assert_eq!(events, fx);
    assert_eq!(
        get(&s.entities["player"].components["Script"], "distance"),
        Some(1000)
    );
    assert_eq!(
        fx.iter()
            .filter(|e| **e == Effect::Audio("victory".into()))
            .count(),
        1
    );
}
#[test]
fn bounded() {
    for src in [
        "loop {}",
        "import \"/etc/passwd\" as os;",
        "timestamp();",
        "eval(\"1\");",
    ] {
        assert!(Program::compile(src).is_err(), "{src}");
    }
}
fn get(c: &Component, k: &str) -> Option<i64> {
    dynamic(c.get(k)?).try_cast()
}
#[test]
fn enemy() {
    let (_, fx) = play(include_str!("../examples/enemy.rhai"), 2);
    assert_eq!(fx[0], Effect::Animate("patrol".into()));
}
#[test]
fn state_and_debugger() {
    let mut r = Runtime::default();
    r.reload("export let x = 0;\nlet n = 1;\nlet old = false;\nfn process(dt){\n n+=1;\n x=n;\n}")
        .unwrap();
    let mut e = Entity::default();
    r.program().attach(&mut e);
    let mut s = JsonScene::new("game.json".into(), [("a".into(), e)].into());
    let hits = Arc::new(Mutex::new(vec![]));
    let out = hits.clone();
    r.debugger(Some(Arc::new(move |_, line, _| {
        out.lock().unwrap().push(line.line)
    })));
    r.tick(&mut s, &mut Player::default()).unwrap();
    assert!(hits.lock().unwrap().contains(&5));
    r.reload("export let x = 0;\nlet n = 0;\nfn process(dt){ n+=1; x=n; }")
        .unwrap();
    assert_eq!(r.warnings.len(), 1);
    r.tick(&mut s, &mut Player::default()).unwrap();
    assert_eq!(get(&s.entities["a"].components["Script"], "x"), Some(3));
}
#[test]
fn bindings() {
    let src = r#"
 export let n = 0;
 fn ready(){
 let v=Quat(0.0,0.0,0.0,1.0)*Vec3(1.0,2.0,3.0);
 let c=Color(1.0,0.0,0.0,1.0)*0.5;
 let p=Vec2(1.0,1.0)+Vec2(1.0,2.0);
 let h=spawn("Box");
 despawn(h);
 connect("go","run");
 timer(1,"go");
 spatial("a",v); stop("a"); blend("b",0.5); scene("map");
 }
 fn run(){n+=1;}
 fn process(dt){ translate(Vec3(random(),0.0,0.0)); }
 "#;
    let (s, fx) = play(src, 4);
    assert_eq!(s.encode().unwrap(), play(src, 4).0.encode().unwrap());
    assert_eq!(fx.len(), 4);
    assert_eq!(
        get(&s.entities["player"].components["Script"], "n"),
        Some(1)
    );
}
#[test]
fn module_resource() {
    let mut r = Runtime::default();
    let source = "import \"math\" as m;\nexport let y = 0;\nfn ready(){y=m::double(3);}";
    let p = Program::modules(
        source,
        &[("math".into(), "fn double(x){x*2}".into())].into(),
    )
    .unwrap();
    r.install(source, p);
    let mut e = Entity::default();
    r.program().attach(&mut e);
    let mut s = JsonScene::new("test.json".into(), [("a".into(), e)].into());
    r.tick(&mut s, &mut Player::default()).unwrap();
    assert_eq!(get(&s.entities["a"].components["Script"], "y"), Some(6));
}

#[test]
fn tick_budget_rolls_back() {
    let mut runtime = Runtime::default();
    runtime
        .reload("fn process(dt){timer(1,\"alarm\");spawn(\"Test\");emit(\"event\");loop {}}")
        .unwrap();
    let mut e = Entity::default();
    runtime.program().attach(&mut e);
    let mut scene = JsonScene::new("game.json".into(), [("actor".into(), e)].into());
    let mut host = Player::default();
    let err = runtime.tick(&mut scene, &mut host).unwrap_err();
    assert!(err.message.contains("operations"), "{err}");
    assert_eq!(runtime.tick, 0);
    assert_eq!(scene.entities.len(), 1);
    assert!(runtime.program.bridge.lock().unwrap().timers.is_empty());
    assert!(host.0.is_empty());
}

#[test]
fn seeded_state_hashes() {
    fn replay(seed: u64) -> Vec<u64> {
        let mut runtime = Runtime {
            seed,
            ..Default::default()
        };
        runtime.reload("let points=[];\nexport let x=0.0;\nfn process(dt){x=random();points.push(x);translate(Vec3(x,0.0,0.0));}").unwrap();
        let mut e = Entity::default();
        runtime.program().attach(&mut e);
        let mut scene = JsonScene::new(
            "game.json".into(),
            [("a".into(), e.clone()), ("b".into(), e)].into(),
        );
        let mut host = Player::default();
        (0..20)
            .map(|_| {
                runtime.tick(&mut scene, &mut host).unwrap();
                let f = runtime.program.bridge.lock().unwrap();
                let bytes = format!(
                    "{:?} {:?} {:?} {:?} {:?} {:?} {:?} {:?} {:?}",
                    scene.encode().unwrap(),
                    runtime.states,
                    runtime.tick,
                    runtime.seed,
                    runtime.events,
                    f.serial,
                    f.connections,
                    f.timers,
                    host.0
                );
                bytes.bytes().fold(0xcbf29ce484222325u64, |h, b| {
                    (h ^ u64::from(b)).wrapping_mul(0x100000001b3)
                })
            })
            .collect()
    }
    assert_eq!(replay(42), replay(42));
    assert_ne!(replay(42), replay(43));
}

#[test]
fn enemy_attack_and_resources() {
    let mut runtime = Runtime::default();
    runtime.install(ENEMY, Program::compile(ENEMY).unwrap().named("enemy"));
    let mut enemy = Entity::default();
    runtime.program().attach(&mut enemy);
    let mut player = Entity::default();
    Program::compile(SAMPLE).unwrap().attach(&mut player);
    player
        .components
        .insert("Player".into(), Default::default());
    let mut scene = JsonScene::new(
        "game.json".into(),
        [("guard".into(), enemy), ("player".into(), player)].into(),
    );
    let mut host = Player::default();
    for _ in 0..31 {
        runtime.tick(&mut scene, &mut host).unwrap();
    }
    assert_eq!(
        host.0
            .iter()
            .filter(|e| **e == Effect::Signal("hit".into()))
            .count(),
        2
    );
    assert_eq!(
        get(&scene.entities["player"].components["Script"], "distance"),
        Some(0)
    );
    scene
        .entities
        .get_mut("player")
        .unwrap()
        .transform
        .translation
        .x = 3.;
    runtime.tick(&mut scene, &mut host).unwrap();
    assert_eq!(host.0.last(), Some(&Effect::Animate("chase".into())));
}

#[test]
fn resource_transaction() {
    let mut a = Runtime::default();
    let mut b = Runtime::default();
    let source = "fn ready(){emit(\"hit\");translate(Vec3(1.0,0.0,0.0));}";
    a.reload(source).unwrap();
    b.install(
        "bad",
        Program::compile("fn process(dt){throw 1;}")
            .unwrap()
            .named("enemy"),
    );
    let mut one = Entity::default();
    a.program().attach(&mut one);
    let mut two = Entity::default();
    b.program().attach(&mut two);
    let mut scene = JsonScene::new(
        "game.json".into(),
        [("a".into(), one), ("b".into(), two)].into(),
    );
    let mut host = Player::default();
    let before = scene.encode().unwrap();
    assert!(tick_group(&mut [&mut a, &mut b], &mut scene, &mut host).is_err());
    assert_eq!(scene.encode().unwrap(), before);
    assert_eq!(a.tick, 0);
    assert!(host.0.is_empty());
    b.reload("export let hits=0;\nfn on_hit(){hits+=1;}")
        .unwrap();
    for _ in 0..2 {
        tick_group(&mut [&mut b, &mut a], &mut scene, &mut host).unwrap();
    }
    assert_eq!(
        get(&scene.entities["b"].components["Script"], "hits"),
        Some(1)
    );
}

#[test]
fn shadowed_export_must_remain_writable() {
    let error = Program::compile("export let x = 1;\nconst x = 2;")
        .err()
        .unwrap();
    assert_eq!(error.line, 1);
    assert!(error.message.contains("constant"));
    assert!(Program::compile("const x = 2;\nexport let x = 1;").is_ok());
}

#[test]
fn captured_state_belongs_to_one_entity_and_one_successful_tick() {
    let mut a = Runtime::default();
    a.reload(
        r#"
        export let count = 0;
        let n = 0;
        let peek_count = || n;
        fn process(dt) { n += 1; count = peek_count.call(); }
    "#,
    )
    .unwrap();
    let mut entity = Entity::default();
    a.program().attach(&mut entity);
    let mut scene = JsonScene::new(
        "game.json".into(),
        [("a".into(), entity.clone()), ("b".into(), entity)].into(),
    );
    let mut host = Player::default();
    a.tick(&mut scene, &mut host).unwrap();
    for id in ["a", "b"] {
        assert_eq!(
            get(&scene.entities[id].components["Script"], "count"),
            Some(1)
        );
    }

    let mut b = Runtime::default();
    let bad = "fn process(dt) { throw 1; }";
    b.install(bad, Program::compile(bad).unwrap().named("other"));
    b.program()
        .attach(scene.entities.entry("c".into()).or_default());
    assert!(tick_group(&mut [&mut a, &mut b], &mut scene, &mut host).is_err());
    a.tick(&mut scene, &mut host).unwrap();
    for id in ["a", "b"] {
        assert_eq!(
            get(&scene.entities[id].components["Script"], "count"),
            Some(2)
        );
    }
}

#[test]
fn reload_refreshes_literal_connections_without_repeating_ready() {
    let mut runtime = Runtime::default();
    let initial = r#"
        export let hits = 0;
        fn ready() { play("spawn"); connect("hit", "old_handler"); }
        fn old_handler() { hits += 1; }
    "#;
    runtime.reload(initial).unwrap();
    let mut entity = Entity::default();
    runtime.program().attach(&mut entity);
    let mut scene = JsonScene::new("game.json".into(), [("a".into(), entity)].into());
    let mut host = Player::default();
    runtime.tick(&mut scene, &mut host).unwrap();
    let changed = initial
        .replace("old_handler", "new_handler")
        .replace("+= 1", "+= 2");
    runtime.signal("hit");
    runtime.reload(&changed).unwrap();
    runtime.tick(&mut scene, &mut host).unwrap();
    assert_eq!(
        get(&scene.entities["a"].components["Script"], "hits"),
        Some(2)
    );
    runtime
        .reload("export let hits = 0;\nfn on_hit(){ hits += 3; }")
        .unwrap();
    runtime.signal("hit");
    runtime.tick(&mut scene, &mut host).unwrap();
    assert_eq!(
        get(&scene.entities["a"].components["Script"], "hits"),
        Some(5)
    );
    assert_eq!(host.0, [Effect::Animate("spawn".into())]);
}
