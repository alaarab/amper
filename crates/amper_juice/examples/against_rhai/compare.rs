//! Plays amper_script's examples/enemy.rhai and examples/guards in the same scene, compares every
//! position and effect at every tick, and times both.
#![allow(clippy::disallowed_methods, reason = "a benchmark")]
use amper_edit::{Component, Entity, JsonScene};
use amper_juice::Rules;
use amper_script::{Effect, Host, Runtime};
use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};

#[derive(Default)]
struct Log(Vec<(String, Effect)>);
impl Host for Log {
    fn input(&self, _: &str) -> i64 {
        0
    }
    fn effect(&mut self, id: &str, e: Effect) {
        self.0.push((id.into(), e));
    }
}

fn scene(count: usize, attach: impl Fn(&mut Entity)) -> JsonScene {
    let mut all = BTreeMap::new();
    for i in 0..4 {
        let mut e = Entity::default();
        e.transform.translation.x = i as f32 * 25.0 + 10.0;
        e.components.insert("Player".into(), Component::default());
        all.insert(format!("player{i}"), e);
    }
    for i in 0..count {
        let mut e = Entity::default();
        e.transform.translation.x = (i * 7919 % 1000) as f32 * 0.1;
        attach(&mut e);
        all.insert(format!("enemy{i:05}"), e);
    }
    JsonScene::new("game.json".into(), all)
}

pub fn main() {
    let folder = concat!(env!("CARGO_MANIFEST_DIR"), "/examples/guards");
    for (count, ticks) in [(1, 1000), (100, 400), (1000, 200), (10_000, 50)] {
        let mut rhai = Runtime::default();
        rhai.reload(amper_script::ENEMY).unwrap();
        let mut juice = Rules::open(folder).unwrap();
        let enemy = juice.component("Enemy", &["speed"]).unwrap();
        let mut a = scene(count, |e| rhai.program().attach(e));
        let mut b = scene(count, |e| {
            e.components.insert("Enemy".into(), enemy.clone());
        });
        let (mut la, mut lb) = (Log::default(), Log::default());
        let mut time = [Duration::ZERO; 2];
        // With any argument, Juice runs alone.
        let mut stopped = if std::env::args().count() > 1 {
            String::from("left out")
        } else {
            String::new()
        };
        for t in 0..ticks {
            if stopped.is_empty() {
                let s = Instant::now();
                if let Err(e) = rhai.tick(&mut a, &mut la) {
                    stopped = e.to_string();
                }
                time[0] += s.elapsed();
            }
            let s = Instant::now();
            juice.tick(&mut b, &mut lb).unwrap();
            time[1] += s.elapsed();
            if !stopped.is_empty() {
                continue;
            }
            for (id, e) in &a.entities {
                assert_eq!(e.transform, b.entities[id].transform, "{id} at tick {t}");
            }
            assert_eq!(la.0, lb.0, "effects at tick {t}");
        }
        // The same rules without a scene around them.
        let (s, ticks_alone) = (Instant::now(), 200);
        for _ in 0..ticks_alone {
            juice.tick_alone(&mut Log::default()).unwrap();
        }
        let alone = s.elapsed().as_secs_f64() * 1e6 / f64::from(ticks_alone);
        let us = |d: Duration| d.as_secs_f64() * 1e6 / f64::from(ticks);
        if stopped.is_empty() {
            println!(
                "{count} enemies, {ticks} ticks, {} effects, all the same: Rhai {:.1} us a tick, Juice {:.1} us, without a scene {alone:.1} us",
                la.0.len(),
                us(time[0]),
                us(time[1])
            );
        } else {
            println!(
                "{count} enemies: Rhai stops: {stopped},, Juice {:.1} us, without a scene {alone:.1} us",
                us(time[1])
            );
        }
    }
}
