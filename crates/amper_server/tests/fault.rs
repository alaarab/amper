//! A fault in the match of a one-match server: players are told, the checkpoint stays whole.
#![cfg(target_os = "linux")]
use amper_core::{Rules, Tick, wire::WireCx};
use amper_net::{
    client::Join,
    header::Protocol,
    replicate::{Recipient, Replicate, SequencedInput, SessionConfig, Source},
    transport::*,
};
use amper_server::JOIN;
use serde::{Deserialize, Serialize};
use std::{
    io::{BufRead, BufReader},
    process::{Command, Stdio},
    time::Duration,
};

#[derive(Default, PartialEq, Serialize, Deserialize)]
struct Faulty(Tick);

impl Rules for Faulty {
    type Config = ();
    type Input = ();
    type Event = ();
    fn new(_: &(), _: u64) -> Self {
        Self::default()
    }
    fn step(&mut self, _: &[()], _: &mut Vec<()>) {
        self.0 += 1;
        assert!(self.0 < 30, "match broke on purpose");
    }
    fn tick(&self) -> Tick {
        self.0
    }
    fn hash(&self) -> u64 {
        self.0.into()
    }
}

struct Network;

impl Replicate<Faulty> for Network {
    type Fixed = u32;
    type Unit = ();
    type Effect = ();
    type Input = ();
    type Event = ();
    type Press = ();
    type Request = ();
    fn fill(&mut self, world: &Faulty, _: Recipient, out: &mut Source<Faulty, Self>) {
        out.fixed = world.0;
    }
    fn neutral((): ()) {}
    fn input((): (), _: Option<SequencedInput<()>>, _: &[SequencedInput<()>]) {}
}

#[test]
fn a_fault_tells_the_players_and_keeps_the_checkpoint() {
    if std::env::var_os("FAULT_CHILD").is_some() {
        let session = SessionConfig::new(Protocol::new(JOIN.version, 1), WireCx::default());
        let error = amper_server::serve::<_, _, 0, 0>(Faulty::default(), Network, 1, session)
            .expect_err("the match cannot go on");
        assert!(error.to_string().contains("match broke on purpose"));
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("match.json");
    let saved = r#"{"game":null,"generation":1,"owners":[null],"finished":false,"world":3}"#;
    std::fs::write(&path, saved).unwrap();
    let mut child = Command::new("/usr/bin/timeout")
        .args(["--kill-after=2s", "30"])
        .arg(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "a_fault_tells_the_players_and_keeps_the_checkpoint",
        ])
        .arg("--nocapture")
        .env_clear()
        .env("FAULT_CHILD", "1")
        .env("SERVER_BIND", "127.0.0.1:0")
        .env("SERVER_ADMIN", "127.0.0.1:0")
        .env("SERVER_HANDOFF", &path)
        .env("SERVER_WAIT_FOR_PLAYERS", "true")
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    // The test harness prints before the server does, without a line end of its own.
    let info: serde_json::Value = lines
        .find_map(|line| {
            let line = line.unwrap();
            serde_json::from_str(&line[line.find('{')?..]).ok()
        })
        .expect("the server starts");
    let mut dial = ConnectConfig::new(info["bind"].as_str().unwrap().to_owned());
    dial.cert_hash = serde_json::from_value(info["pin"].clone()).unwrap();

    let mut join = Join::new(Box::new(connect_websocket(&dial)), JOIN);
    assert_eq!(join.wait(Duration::from_secs(8)).unwrap(), 0);
    let mut client = join.ready().unwrap();
    let mut close = None;
    for _ in 0..4000 {
        client.poll(&mut |event| {
            if let Received::Closed(why) = event {
                close = Some(why);
            }
        });
        if close.is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(2)); // wall-clock: a real server process answers
    }
    assert!(close.expect("the player is told").is_room_failed());
    // Read to the end: the child still prints its result.
    let rest: Vec<_> = lines.map_while(Result::ok).collect();
    assert!(child.wait().unwrap().success(), "{rest:?}");
    assert_eq!(std::fs::read_to_string(path).unwrap(), saved);
}
