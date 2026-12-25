//! Weave around reefs and pick up pearls on a twelve-gate slalom course.
pub mod field;
use amper_client::{Error, app::PresentCx};
use field::*;

fn main() -> Result<(), Error> {
    run::<Boat>()
}

// Each gate has a pearl lane and a reef lane. The third lane is clear.
const COURSE: [(i32, i32); 12] = [
    (1, 0),
    (0, 1),
    (-1, 0),
    (0, -1),
    (1, 0),
    (-1, 1),
    (0, -1),
    (1, 0),
    (0, 1),
    (-1, 0),
    (1, -1),
    (0, 1),
];

#[derive(Default)]
struct Boat {
    lane: i32,
    ticks: i32,
    pearls: u8,
    hits: u8,
}

impl Play for Boat {
    const TITLE: &str = "TIDAL DASH";
    const GOAL: &str = "Catch 8 gold pearls and avoid the red reefs";
    const HELP: &str = "Space  Start      /      Left, Right  Change lane";
    const DEMO: &[(u64, Key, u64)] = &[
        (4, Space, 1),
        (42, Right, 1),
        (110, Left, 1),
        (180, Left, 1),
        (250, Right, 1),
        (310, Right, 1),
        (355, Left, 1),
        (370, Left, 1),
        (420, Right, 1),
        (480, Right, 1),
        (540, Left, 1),
        (600, Left, 1),
        (655, Right, 1),
        (670, Right, 1),
        (735, Left, 1),
    ];

    fn tick(&mut self, k: &Keys) -> Option<&'static str> {
        if self.ticks == 0 && !k.tap(Space) {
            return None;
        }
        self.lane = (self.lane + i32::from(k.tap(Right)) - i32::from(k.tap(Left))).clamp(-1, 1);
        self.ticks += 1;
        // One gate crosses the bow every second after a 1.5 second lead-in.
        if self.ticks >= 90 && (self.ticks - 90) % 60 == 0 {
            let gate = ((self.ticks - 90) / 60) as usize;
            let (pearl, reef) = COURSE[gate];
            self.pearls += u8::from(self.lane == pearl);
            self.hits += u8::from(self.lane == reef);
            if self.hits == 3 {
                return Some("Hull breached");
            }
            if gate + 1 == COURSE.len() {
                return Some(if self.pearls >= 8 {
                    "Cargo secured!"
                } else {
                    "Too few pearls"
                });
            }
        }
        None
    }

    fn score(&self) -> String {
        format!(
            "Gates  {} / 12      Pearls  {}      Hull  {} / 3",
            (self.ticks - 30) / 60,
            self.pearls,
            3 - self.hits
        )
    }

    fn draw(&self, cx: &mut PresentCx<'_>) {
        camera(cx, [0., 14., 16.], 15., 12.);
        block(cx, [0., -0.4, 0.], [10., 0.4, 15.], [0.06, 0.34, 0.48]);
        for x in [-4.5, -1.5, 1.5, 4.5] {
            for j in 0..15 {
                let z = j as f32 - 7.5 + (self.ticks % 10) as f32 * 0.1;
                block(cx, [x, 0., z], [0.07, 0.05, 0.54], MINT);
            }
        }
        for (i, &(pearl, reef)) in COURSE.iter().enumerate() {
            let until = 90 + i as i32 * 60 - self.ticks;
            if !(0..=120).contains(&until) {
                continue;
            }
            let z = 5. - until as f32 * 0.1;
            ball(cx, [pearl as f32 * 3., 0.15, z], 0.96, GOLD);
            for (dx, h) in [(-0.55, 0.65), (0., 1.2), (0.55, 0.85)] {
                block(cx, [reef as f32 * 3. + dx, 0., z], [0.5, h, 0.86], CORAL);
            }
        }
        let x = self.lane as f32 * 3.;
        block(cx, [x, 0.06, 5.4], [1.38, 0.38, 1.34], WHITE);
        block(cx, [x, 0.06, 4.52], [0.85, 0.36, 0.5], WHITE);
        block(cx, [x, 0.44, 5.18], [0.9, 0.44, 0.64], INK);
        for dx in [-0.5, 0.5] {
            block(cx, [x + dx, 0.01, 6.64], [0.19, 0.08, 1.15], MINT);
        }
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[test]
fn slalom() {
    check_round::<Boat>(Boat::DEMO, 780, "Cargo secured!");
    check_round::<Boat>(&Boat::DEMO[..1], 340, "Hull breached");
    check_round::<Boat>(
        &[(4, Space, 1), (40, Left, 1), (660, Right, 1)],
        780,
        "Too few pearls",
    );
}
