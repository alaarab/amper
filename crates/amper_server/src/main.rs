//! Two runners. Each client controls only its own movement.
use amper_core::{Hasher64, Rules, Tick, wire::WireCx};

use amper_net::{
    header::Protocol,
    replicate::{Recipient, Replicate, SequencedInput, SessionConfig, Source},
};
use serde::{Deserialize, Serialize};

#[derive(Default, PartialEq, Serialize, Deserialize)]
struct Race {
    #[cfg(all(test, target_os = "linux"))]
    pending_choice: Option<Option<u32>>,
    tick: Tick,
    position: [i16; 2],
    connected: [bool; 2],
}

mod input;
use input::{Input, Positions};

impl Rules for Race {
    type Config = ();
    type Input = Input;
    type Event = ();
    fn new(_: &(), _: u64) -> Self {
        Self::default()
    }
    fn step(&mut self, inputs: &[Input], _: &mut Vec<()>) {
        self.tick = self.tick.wrapping_add(1);
        #[cfg(all(test, target_os = "linux"))]
        if self.pending_choice.is_none() {
            self.pending_choice = Some(None);
            assert!(
                std::process::Command::new("/bin/kill")
                    .args(["-TERM", &std::process::id().to_string()])
                    .status()
                    .unwrap()
                    .success()
            );
        }
        for (x, input) in self.position.iter_mut().zip(inputs) {
            *x = x.saturating_add(i16::from(input.direction.clamp(-1, 1)));
        }
    }
    fn tick(&self) -> Tick {
        self.tick
    }
    fn hash(&self) -> u64 {
        let mut hash = Hasher64::new();
        hash.u32(self.tick);
        for x in self.position {
            hash.u32(x as u32);
        }
        for connected in self.connected {
            hash.u32(u32::from(connected));
        }
        hash.finish()
    }
}
struct Network;
impl Replicate<Race> for Network {
    type Fixed = Positions;
    type Unit = ();
    type Effect = ();
    type Input = Input;
    type Event = ();
    type Press = ();
    type Request = ();
    fn attached(&mut self, world: &mut Race, seat: u8) {
        world.connected[seat as usize] = true;
    }
    fn detached(&mut self, world: &mut Race, seat: u8, _: amper_net::server::Detach) {
        world.connected[seat as usize] = false;
    }
    // Publish every step, including the step that ends the race.
    fn snapshot_interval_ticks(&self, _: &Race, _: u8) -> u8 {
        1
    }
    fn ended(&self, world: &Race) -> bool {
        world.position.iter().any(|x| x.unsigned_abs() >= 1000)
    }
    fn fill(&mut self, world: &Race, _: Recipient, out: &mut Source<Race, Self>) {
        let [left, right] = world.position;
        out.fixed = Positions { left, right };
    }
    fn neutral(_: Input) -> Input {
        Input::default()
    }
    fn input(held: Input, _: Option<SequencedInput<()>>, _: &[SequencedInput<()>]) -> Input {
        held
    }
}
fn main() -> Result<(), amper_server::Error> {
    amper_server::serve::<_, _, 0, 0>(
        Race::default(),
        Network,
        2,
        SessionConfig::new(
            Protocol::new(amper_server::JOIN.version, 1),
            WireCx::default(),
        ),
    )
}

#[cfg(target_os = "linux")]
#[test]
fn lossy_handoff() {
    if std::env::var_os("LOSSY_CHILD").is_some() {
        let error = main().expect_err("published a lossy checkpoint");
        assert!(error.to_string().contains("round trip"), "{error}");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("match.json");
    let saved = r#"{"game":null,"generation":1,"owners":[null,null],"finished":false,"world":{"tick":42,"position":[0,0],"connected":[false,false],"pending_choice":null}}"#;
    std::fs::write(&path, saved).unwrap();
    let status = std::process::Command::new("/usr/bin/timeout")
        .arg("--kill-after=2s")
        .arg("15")
        .arg(std::env::current_exe().unwrap())
        .args(["--exact", "lossy_handoff", "--nocapture"])
        .env_clear()
        .env("LOSSY_CHILD", "1")
        .env("SERVER_BIND", "127.0.0.1:0")
        .env("SERVER_ADMIN", "127.0.0.1:0")
        .env("SERVER_HANDOFF", &path)
        .status()
        .unwrap();
    assert_eq!(std::fs::read_to_string(path).unwrap(), saved);
    assert!(
        status.success(),
        "child failed (124 means timeout): {status}"
    );
}
