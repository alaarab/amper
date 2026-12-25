//! A four-column strategy game against a tactical opponent.
pub mod field;
use amper_client::{Error, app::PresentCx};
use field::*;

fn main() -> Result<(), Error> {
    run::<Match>()
}

#[derive(Default, Clone, Copy)]
struct Board([[u8; 4]; 4]); // columns, bottom first
const YOU: u8 = 1;
const CPU: u8 = 2;

impl Board {
    fn put(&mut self, column: usize, player: u8) -> bool {
        if let Some(cell) = self.0[column].iter_mut().find(|v| **v == 0) {
            *cell = player;
            true
        } else {
            false
        }
    }

    fn line(&self, player: u8) -> bool {
        for x in 0..4 {
            for y in 0..4 {
                for (dx, dy) in [(1, 0), (0, 1), (1, 1), (1, -1)] {
                    if (0..3).all(|i| {
                        self.0
                            .get((x + i * dx) as usize)
                            .and_then(|col| col.get((y + i * dy) as usize))
                            == Some(&player)
                    }) {
                        return true;
                    }
                }
            }
        }
        false
    }

    fn reply(&self) -> usize {
        // Win if possible, block a single threat, otherwise prefer the centre.
        let mut open = [1, 2, 0, 3].into_iter().filter(|&x| self.0[x][3] == 0);
        for who in [CPU, YOU] {
            for x in open.clone() {
                let mut after = *self;
                after.put(x, who);
                if after.line(who) {
                    return x;
                }
            }
        }
        open.next()
            .expect("the player just filled an odd-numbered slot")
    }
}

#[derive(Default)]
struct Match {
    board: Board,
    column: usize,
    thinking: u8,
}

impl Play for Match {
    const TITLE: &str = "THREE HIGH";
    const GOAL: &str = "Line up three mint stones before coral does";
    const HELP: &str = "Left, Right  Choose column      /      Space  Drop";
    const DEMO: &[(u64, Key, u64)] = &[
        (6, Right, 1),
        (24, Space, 1),
        (84, Right, 1),
        (114, Space, 1),
        (175, Right, 1),
        (210, Space, 1),
    ];

    fn tick(&mut self, k: &Keys) -> Option<&'static str> {
        if self.thinking > 0 {
            self.thinking -= 1;
            if self.thinking == 0 {
                self.board.put(self.board.reply(), CPU);
                if self.board.line(CPU) {
                    return Some("Coral wins");
                }
                if self.board.0.iter().all(|col| col[3] != 0) {
                    return Some("Draw");
                }
            }
        } else {
            if k.tap(Left) {
                self.column = (self.column + 3) % 4;
            }
            if k.tap(Right) {
                self.column = (self.column + 1) % 4;
            }
            if k.tap(Space) && self.board.put(self.column, YOU) {
                if self.board.line(YOU) {
                    return Some("Mint wins!");
                }
                self.thinking = 30;
            }
        }
        None
    }

    fn score(&self) -> String {
        if self.thinking > 0 {
            "Coral is thinking".into()
        } else if self.board.0[self.column][3] != 0 {
            "Column full".into()
        } else {
            format!("Column  {}", self.column + 1)
        }
    }

    fn draw(&self, cx: &mut PresentCx<'_>) {
        camera(cx, [0., 3., 22.], 8., 7.);
        block(cx, [0., -2.62, -0.45], [5.4, 5., 0.32], INK);
        block(cx, [0., -2.7, 0.], [5.8, 0.18, 1.38], GOLD);
        for (i, col) in self.board.0.iter().enumerate() {
            let x = (i as f32 - 1.5) * 1.24;
            for (j, &v) in col.iter().enumerate() {
                let y = j as f32 * 1.2 - 2.42;
                block(cx, [x, y, -0.25], [1.12, 1.1, 0.16], [0.16, 0.24, 0.39]);
                match v {
                    YOU => ball(cx, [x, y + 0.06, 0.15], 0.98, MINT),
                    CPU => block(cx, [x, y + 0.12, 0.12], [0.86, 0.86, 0.64], CORAL),
                    _ => {}
                }
            }
            if i == self.column && self.thinking == 0 {
                block(cx, [x, 2.38, 0.], [1.12, 0.13, 0.35], MINT);
                ball(cx, [x, 2.53, 0.], 0.44, MINT);
            }
        }
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[test]
fn tactics() {
    check_round::<Match>(Match::DEMO, 260, "Mint wins!");
    for (columns, result) in [("020", "Coral wins"), ("10123320", "Draw")] {
        let mut moves = Vec::new();
        let mut column = 0;
        for (turn, digit) in columns.bytes().enumerate() {
            let frame = turn as u64 * 50 + 5;
            let next = digit - b'0';
            for step in 0..(next + 4 - column) % 4 {
                moves.push((frame + u64::from(step) * 3, Right, 1));
            }
            moves.push((frame + 10, Space, 1));
            column = next;
        }
        check_round::<Match>(&moves, columns.len() as u32 * 50, result);
    }
}
