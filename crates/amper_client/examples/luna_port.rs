//! Brake a falling lander over a narrow pad before the tanks run dry.
pub mod field;
use amper_client::{Error, app::PresentCx};
use field::*;

fn main() -> Result<(), Error> {
    run::<Lander>()
}

// Distances in tenths of a millimetre, speeds per 60 Hz tick, positive down.
struct Lander {
    flying: bool,
    x: i32,
    height: i32,
    speed: i32,
    fuel: u16,
    burning: bool,
}

impl Default for Lander {
    fn default() -> Self {
        Self {
            flying: false,
            x: -30000,
            height: 60000,
            speed: 0,
            fuel: 150,
            burning: false,
        }
    }
}

impl Play for Lander {
    const TITLE: &str = "LUNA PORT";
    const GOAL: &str = "Touch down on the mint strip at 1 m/s or less";
    const HELP: &str = "Space  Launch      /      Left, Right  Steer      /      Hold Up  Burn";
    const DEMO: &[(u64, Key, u64)] = &[(4, Space, 1), (4, Right, 167), (194, Up, 120)];

    fn tick(&mut self, k: &Keys) -> Option<&'static str> {
        self.flying |= k.tap(Space);
        if !self.flying {
            return None;
        }
        let steer = i32::from(k.down(Right)) - i32::from(k.down(Left));
        self.x = (self.x + 360 * steer).clamp(-60000, 60000);
        self.burning = k.down(Up) && self.fuel > 0;
        self.speed += 2;
        if self.burning {
            self.speed -= 5;
            self.fuel -= 1;
        }
        self.height -= self.speed;
        if self.height > 67000 {
            return Some("Lost in orbit");
        }
        if self.height <= 0 {
            self.height = 0;
            self.burning = false;
            return Some(if (self.x - 30000).abs() > 10000 {
                "Missed the pad"
            } else if self.speed * 60 > 10000 {
                "Hard landing"
            } else {
                "Docked safely!"
            });
        }
        None
    }

    fn score(&self) -> String {
        format!(
            "Fuel  {}%      Descent  {:.2} m/s",
            self.fuel * 100 / 150,
            self.speed as f32 * 0.006
        )
    }

    fn draw(&self, cx: &mut PresentCx<'_>) {
        camera(cx, [0., 0., 20.], 11.5, 14.);
        for i in 0..65 {
            let x = ((i * 113) % 157) as f32 / 10. - 7.8;
            let y = ((i * 37) % 79) as f32 / 10. - 3.4;
            ball(
                cx,
                [x, y, -4.],
                if i % 5 == 0 { 0.06 } else { 0.026 },
                WHITE,
            );
        }
        ball(cx, [4.8, 1.6, -3.], 1.9, [0.44, 0.31, 0.72]);
        for i in 0..31 {
            let h = ((i * i + 3 * i) % 13) as f32 * 0.065;
            block(
                cx,
                [i as f32 * 0.5 - 7.5, -3.9, -2.],
                [0.51, h + 0.5, 1.],
                INK,
            );
        }
        block(cx, [0., -4., 0.], [14., 0.8, 1.], [0.28, 0.32, 0.47]);
        block(cx, [3., -3.4, 0.6], [3., 0.2, 0.3], MINT);
        for x in [1.5, 4.5] {
            ball(cx, [x, -3.2, 0.], 0.14, GOLD);
        }
        let x = self.x as f32 / 10000.;
        let y = self.height as f32 / 10000. - 3.2;
        for dx in [-0.4, 0.4] {
            block(cx, [x + dx, y, 0.], [0.14, 0.45, 0.3], GOLD);
        }
        if self.burning {
            ball(cx, [x, y - 0.38, -0.2], 0.63, CORAL);
        }
        block(cx, [x, y + 0.22, 0.], [1., 0.31, 0.65], GOLD);
        ball(cx, [x, y + 0.31, 0.], 0.79, WHITE);
        ball(cx, [x, y + 0.52, 0.33], 0.38, MINT);
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[test]
fn landing() {
    check_round::<Lander>(Lander::DEMO, 350, "Docked safely!");
    check_round::<Lander>(&Lander::DEMO[..2], 260, "Hard landing");
    check_round::<Lander>(&Lander::DEMO[..1], 260, "Missed the pad");
    check_round::<Lander>(&[(4, Space, 1), (4, Up, 150)], 100, "Lost in orbit");
}
