//! Slide across the floes to collect three parcels and stop at the post office.
pub mod field;
use amper_client::{Error, app::PresentCx};
use field::*;

fn main() -> Result<(), Error> {
    run::<Mail>()
}

const LIMIT: u8 = 12;
const ICE: [&[u8; 9]; 6] = [
    b"...#.....",
    b".#...#...",
    b".......#.",
    b"...#.#...",
    b".#.....#.",
    b"....#....",
];
const PARCELS: [(i32, i32); 3] = [(8, 0), (2, 2), (0, 4)];
const EXIT: (i32, i32) = (8, 5);

#[derive(Default)]
struct Mail {
    cell: (i32, i32),
    direction: (i32, i32),
    progress: u8,
    collected: [bool; 3],
    slides: u8,
}

impl Mail {
    fn next(&self) -> Option<(i32, i32)> {
        let x = self.cell.0 + self.direction.0;
        let y = self.cell.1 + self.direction.1;
        (*ICE.get(y as usize)?.get(x as usize)? != b'#').then_some((x, y))
    }
}

impl Play for Mail {
    const TITLE: &str = "ICE MAIL";
    const GOAL: &str = "Collect all three parcels and stop on the mint pad";
    const HELP: &str = "Arrow keys  Slide until blocked";
    const DEMO: &[(u64, Key, u64)] = &[
        (4, Down, 1),
        (34, Up, 1),
        (64, Right, 1),
        (94, Down, 1),
        (124, Right, 1),
        (154, Up, 1),
        (184, Right, 1),
        (214, Up, 1),
        (244, Right, 1),
        (274, Down, 1),
    ];

    fn tick(&mut self, k: &Keys) -> Option<&'static str> {
        if self.direction == (0, 0) {
            self.direction = if k.tap(Left) {
                (-1, 0)
            } else if k.tap(Right) {
                (1, 0)
            } else if k.tap(Up) {
                (0, -1)
            } else if k.tap(Down) {
                (0, 1)
            } else {
                return None;
            };
            if self.next().is_none() {
                self.direction = (0, 0);
                return None;
            }
            self.slides += 1;
        }
        self.progress += 1;
        if self.progress == 3 {
            self.progress = 0;
            self.cell = self.next().unwrap();
            for (i, parcel) in PARCELS.iter().enumerate() {
                self.collected[i] |= self.cell == *parcel;
            }
            if self.next().is_none() {
                self.direction = (0, 0);
                if self.cell == EXIT && self.collected == [true; 3] {
                    return Some("Mail delivered!");
                }
                if self.slides == LIMIT {
                    return Some("Out of slides");
                }
            }
        }
        None
    }

    fn score(&self) -> String {
        format!(
            "{} / 3 parcels      {} slides left",
            self.collected.iter().filter(|&&b| b).count(),
            LIMIT - self.slides
        )
    }

    fn draw(&self, cx: &mut PresentCx<'_>) {
        camera(cx, [0., 18., 9.], 8.6, 10.);
        block(cx, [0., -0.55, 0.], [9.3, 0.3, 6.3], INK);
        for (j, row) in ICE.iter().enumerate() {
            for (i, &tile) in row.iter().enumerate() {
                let (x, z) = (i as f32 - 4., j as f32 - 2.5);
                let color = if (i + j) % 2 == 0 {
                    [0.29, 0.61, 0.79]
                } else {
                    [0.35, 0.68, 0.86]
                };
                block(cx, [x, -0.25, z], [0.96, 0.25, 0.96], color);
                if tile == b'#' {
                    block(cx, [x, 0., z], [0.96, 0.46, 0.96], INK);
                    block(cx, [x, 0.46, z], [0.85, 0.08, 0.85], WHITE);
                }
            }
        }
        block(cx, [4., 0., 2.5], [0.95, 0.05, 0.95], MINT);
        block(cx, [4., 0.05, 2.5], [0.62, 0.02, 0.62], INK);
        for (i, (x, y)) in PARCELS.into_iter().enumerate() {
            if !self.collected[i] {
                let p = [x as f32 - 4., 0., y as f32 - 2.5];
                block(cx, p, [0.56, 0.46, 0.5], GOLD);
                block(cx, p, [0.12, 0.48, 0.52], CORAL);
                block(cx, p, [0.58, 0.47, 0.12], CORAL);
            }
        }
        let t = self.progress as f32 / 3.;
        let x = self.cell.0 as f32 - 4. + self.direction.0 as f32 * t;
        let z = self.cell.1 as f32 - 2.5 + self.direction.1 as f32 * t;
        ball(cx, [x, 0.06, z], 0.78, CORAL);
        block(cx, [x, 0.63, z + 0.19], [0.57, 0.15, 0.25], INK);
        for dx in [-0.13, 0.13] {
            ball(cx, [x + dx, 0.77, z + 0.23], 0.09, WHITE);
        }
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[test]
fn deliveries() {
    check_round::<Mail>(Mail::DEMO, 310, "Mail delivered!");
    let shuttle: Vec<_> = (0..12)
        .map(|i| (4 + i * 30, if i % 2 == 0 { Right } else { Left }, 1))
        .collect();
    check_round::<Mail>(&shuttle, 360, "Out of slides");
}
