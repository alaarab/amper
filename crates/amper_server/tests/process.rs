#![cfg(target_os = "linux")]
use amper_net::{client::Join, transport::*};
use amper_server::JOIN;
#[path = "../src/input.rs"]
mod input;
use amper_core::wire::WireCx;
use amper_net::{
    client::input::InputPacket,
    header::{Ack, InputHeader, Protocol},
};

use std::{
    io::{BufRead, BufReader, Read, Write},
    net::TcpStream,
    path::Path,
    process::{Child, Command, Stdio},
    thread,
    time::Duration,
};

struct Server(Child);
impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
fn boot(dir: &Path) -> (Server, ConnectConfig, String, u32) {
    let mut s = Server(
        Command::new(env!("CARGO_BIN_EXE_amper_server"))
            .current_dir(dir)
            .env_clear()
            .env("SERVER_CONFIG", "config.json")
            .env("SERVER_BIND", "127.0.0.1:0")
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let stdout = s.0.stdout.take().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    thread::spawn(move || tx.send(BufReader::new(stdout).lines().next()).unwrap());
    let line = rx
        .recv_timeout(Duration::from_secs(10))
        .unwrap()
        .unwrap()
        .unwrap();
    let info: serde_json::Value = serde_json::from_str(&line).unwrap();
    let mut dial = ConnectConfig::new(info["bind"].as_str().unwrap().to_owned());
    dial.cert_hash = serde_json::from_value(info["pin"].clone()).unwrap();
    (
        s,
        dial,
        info["admin"].as_str().unwrap().to_owned(),
        info["tick"].as_u64().unwrap() as u32,
    )
}

fn get(admin: &str, path: &str) -> String {
    let mut s =
        TcpStream::connect_timeout(&admin.parse().unwrap(), Duration::from_secs(2)).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    write!(s, "GET /{path} HTTP/1.1\r\nHost: localhost\r\n\r\n").unwrap();
    let mut result = String::new();
    s.read_to_string(&mut result).unwrap();
    result
}

#[test]
fn two_clients_and_handoff() {
    run_match(0);
}

#[test]
fn handoff_crosses_24_bit_tick_boundary() {
    run_match((1 << 24) - 1);
}

fn run_match(start: u32) {
    use amper_accounts::ticket::{Player, Signer};
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().to_owned();
    let signer = Signer::new("test".into(), &[17; 32]).unwrap();
    std::fs::write(
        dir.join("keys.json"),
        serde_json::to_vec(&signer.keys()).unwrap(),
    )
    .unwrap();
    let ticket = |seat: usize| {
        #[allow(clippy::disallowed_methods)]
        // wall-clock: epoch shared with ticket verifier
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        signer
            .sign(
                Player {
                    account: seat as i64 + 1,
                    username: format!("Player{seat}"),
                    guest: false,
                },
                "race",
                now,
            )
            .unwrap()
    };
    std::fs::write(
        dir.join("config.json"),
        r#"{"bind":"0.0.0.0:1234","admin":"127.0.0.1:0","handoff":"match.json","keys":"keys.json","game":"race","wait_for_players":true}"#,
    )
    .unwrap();
    if start != 0 {
        let checkpoint = serde_json::json!({
            "game":"race", "generation":1, "owners":[null,null], "finished":false,
            "world":{"tick":start,"position":[0,0],"connected":[false,false]}
        });
        std::fs::write(dir.join("match.json"), checkpoint.to_string()).unwrap();
    }
    let (mut server, dial, admin, tick) = boot(&dir);
    assert_eq!(tick, start);
    assert!(get(&admin, "ready").contains("200 OK"));
    assert!(get(&admin, "health").ends_with("ok\n"));
    assert!(get(&admin, "missing").contains("404"));
    let mut clients = Vec::new();
    for (seat, transport) in [connect_webtransport(&dial), connect_websocket(&dial)]
        .into_iter()
        .enumerate()
    {
        let mut join = Join::new(Box::new(transport), JOIN).with_ticket(ticket(seat));
        assert_eq!(join.wait(Duration::from_secs(8)).unwrap() as usize, seat);
        clients.push(join.ready().unwrap());
    }
    let mut bases = [None, None];
    for _ in 0..6000 {
        for (i, c) in clients.iter_mut().enumerate() {
            c.poll(&mut |event| {
                if let Received::Frame(Channel::Keyframe, data) = event {
                    bases[i] = Some(
                        amper_net::frame::read_keyframe::<input::Positions, (), (), 0, 0>(
                            data,
                            JOIN.version,
                            &WireCx::default(),
                        )
                        .unwrap(),
                    );
                }
            });
        }
        if bases.iter().all(Option::is_some) {
            break;
        }
        // wall-clock: poll backoff for the child process under a bounded hang guard
        thread::sleep(Duration::from_millis(10));
    }
    assert!(
        bases.iter().all(Option::is_some),
        "timed out waiting for keyframes"
    );
    assert!(get(&admin, "metrics").contains("amper_players 2"));
    let metrics = get(&admin, "metrics");
    let tick: u32 = metrics
        .lines()
        .find_map(|l| l.strip_prefix("amper_match_tick "))
        .unwrap()
        .parse()
        .unwrap();
    let bases = bases.map(Option::unwrap);
    for (i, (c, direction)) in clients.iter_mut().zip([1, -1]).enumerate() {
        let packet = InputPacket::<_, (), ()> {
            header: InputHeader {
                seq: 1,
                ack: Ack {
                    seq: bases[i].0,
                    bits: 0,
                },
                tick: tick + 6,
                count: 1,
                stamp: None,
                sampled: true,
            },
            held: [input::Input { direction }].into_iter().collect(),
            presses: Default::default(),
            requests: Default::default(),
        };
        let mut bytes = [0; MAX_DATAGRAM];
        let len = packet
            .write(
                &mut bytes,
                Protocol::new(amper_server::JOIN.version, 1),
                &WireCx::default(),
            )
            .unwrap();
        c.send_datagram(&bytes[..len]).unwrap();
    }
    let mut seen = [false; 2];
    for _ in 0..600 {
        for (i, c) in clients.iter_mut().enumerate() {
            c.poll(&mut |event| {
                if let Received::Datagram(bytes) = event {
                    // The only acknowledged snapshot precedes movement. Its positions are zero.
                    let (_, body) =
                        amper_net::frame::read_snapshot::<input::Positions, (), (), (), 0, 0>(
                            bytes,
                            Protocol::new(amper_server::JOIN.version, 1),
                            bases[i].1,
                            &bases[i].2,
                            &WireCx::default(),
                        )
                        .unwrap();
                    let state = body.view.fixed;
                    seen[i] |= state.left > 0 && state.right < 0;
                }
            });
        }
        if seen == [true, true] {
            break;
        }
        // wall-clock: poll backoff for the authoritative simulation
        thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(
        seen,
        [true, true],
        "timed out waiting for replicated movement"
    );
    let status = std::fs::read_to_string(format!("/proc/{}/status", server.0.id())).unwrap();
    let rss = status
        .lines()
        .find(|l| l.starts_with("VmRSS:"))
        .unwrap()
        .split_whitespace()
        .nth(1)
        .unwrap()
        .parse::<usize>()
        .unwrap();
    eprintln!("one live two-client match, process RSS {rss} KiB");
    assert!((1..65536).contains(&rss));
    assert!(
        Command::new("kill")
            .arg("-TERM")
            .arg(server.0.id().to_string())
            .status()
            .unwrap()
            .success()
    );
    for _ in 0..6000 {
        if server.0.try_wait().unwrap().is_some() {
            break;
        }
        // wall-clock: poll backoff for the child process under a bounded hang guard
        thread::sleep(Duration::from_millis(10));
    }
    assert!(
        server
            .0
            .try_wait()
            .unwrap()
            .expect("shutdown timeout")
            .success()
    );
    let saved: serde_json::Value =
        serde_json::from_slice(&std::fs::read(dir.join("match.json")).unwrap()).unwrap();
    let (next, dial, admin, tick) = boot(&dir);
    assert!(tick > start);
    assert!(
        saved["world"]["position"][0].as_i64().unwrap() > 0,
        "{saved}"
    );
    assert!(
        saved["world"]["position"][1].as_i64().unwrap() < 0,
        "{saved}"
    );
    assert_eq!(saved["world"]["tick"], tick);
    assert_eq!(
        saved["world"]["connected"],
        serde_json::json!([false, false])
    );
    assert!(get(&admin, "ready").contains("503"));
    let mut rejoin = Join::new(Box::new(connect_webtransport(&dial)), JOIN).with_ticket(ticket(1));
    assert_eq!(rejoin.wait(Duration::from_secs(8)).unwrap(), 1);
    let _returning = rejoin.ready().unwrap();
    let mut duplicate = Join::new(Box::new(connect_websocket(&dial)), JOIN).with_ticket(ticket(1));
    assert!(duplicate.wait(Duration::from_secs(8)).is_err());
    drop(next);
    let mut finished = saved;
    finished["finished"] = true.into();
    std::fs::write(
        dir.join("match.json"),
        serde_json::to_vec(&finished).unwrap(),
    )
    .unwrap();
    let (_ended, _, admin, _) = boot(&dir);
    assert!(get(&admin, "ready").contains("503"));
}
