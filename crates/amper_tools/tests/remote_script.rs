#![cfg(not(target_arch = "wasm32"))]
use amper_debug::{Action, Session};
use amper_edit::{Entity, JsonScene};
use amper_script::{Effect, Host, Runtime};
use std::{
    io::{BufRead, BufReader, Write},
    net::TcpListener,
    time::Duration,
};

struct Game;
impl Host for Game {
    fn input(&self, _: &str) -> i64 {
        0
    }
    fn effect(&mut self, _: &str, _: Effect) {}
}

#[test]
fn stop_and_step_in_running_game() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let mut session = Session::connect_to(listener.local_addr().unwrap().port()).unwrap();
    listener.set_nonblocking(true).unwrap();
    let (mut socket, _) = (0..2000)
        .find_map(|_| match listener.accept() {
            Ok(peer) => Some(peer),
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                // wall-clock: poll backoff until the loopback connection reaches accept.
                std::thread::sleep(Duration::from_millis(1));
                None
            }
            Err(e) => panic!("{e}"),
        })
        .expect("debugger accept timed out");
    socket
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    socket
        .set_write_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut runtime = Runtime::default();
    runtime
        .reload("export let score = 4;\nfn process(dt) {\n score += 1;\n score += 2;\n}")
        .unwrap();
    let mut actor = Entity::default();
    runtime.program().attach(&mut actor);
    let mut scene = JsonScene::new("scene.json".into(), [("runner".into(), actor)].into());
    socket
        .write_all(b"{\"op\":\"breakpoints\",\"points\":{\"\":[3]},\"conditions\":{\"\":{\"3\":\"score + 2\"}}}\n")
        .unwrap();
    socket
        .set_read_timeout(Some(Duration::from_millis(10)))
        .unwrap();
    assert!(
        (0..200).any(|_| {
            assert_eq!(session.begin(|_| unreachable!()), Action::Run);
            socket.peek(&mut [0; 1]).is_ok_and(|n| n > 0)
        }),
        "breakpoint acknowledgement timed out"
    );
    socket
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let editor = std::thread::spawn(move || {
        let mut reader = BufReader::new(socket);
        for (line, score, op) in [(3, "4", "step"), (4, "5", "resume")] {
            let mut packet = String::new();
            reader.read_line(&mut packet).unwrap();
            assert_eq!(
                serde_json::from_str::<serde_json::Value>(&packet).unwrap()["paused"],
                false
            );
            packet.clear();
            reader.read_line(&mut packet).unwrap();
            let stop: serde_json::Value = serde_json::from_str(&packet).unwrap();
            let stack = &stop["diagnostics"]["stack"];
            assert_eq!(stack[0]["source"], format!("scene:{line}"));
            assert_eq!(stack[0]["locals"]["score"], score);
            assert_eq!(stack[1]["name"], "process");
            if line == 3 {
                assert!(
                    stop["error"]
                        .as_str()
                        .unwrap()
                        .contains("Breakpoint condition")
                );
                for command in [
                    r#"{"op":"breakpoints","points":{}}"#,
                    r#"{"op":"evaluate","expression":"score * 2","frame":1}"#,
                ] {
                    writeln!(reader.get_mut(), "{command}").unwrap();
                    packet.clear();
                    reader.read_line(&mut packet).unwrap();
                    let reply: serde_json::Value = serde_json::from_str(&packet).unwrap();
                    assert_eq!(reply["paused"], true);
                    if command.contains("evaluate") {
                        assert_eq!(reply["diagnostics"]["stack"][1]["locals"]["$result"], "8");
                    }
                }
            }
            writeln!(reader.get_mut(), "{{\"op\":\"{op}\"}}").unwrap();
        }
    });
    runtime.tick(&mut scene, &mut Game).unwrap();
    editor.join().unwrap();
    assert!(matches!(
        scene.entities["runner"].components["Script"]["score"].value,
        amper_edit::Value::Int { value: 7, .. }
    ));
}
