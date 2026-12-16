#![allow(clippy::disallowed_methods)] // Process and socket deadlines.
use std::{
    io::{self, BufRead, BufReader, ErrorKind, Read, Write},
    net::TcpListener,
    process::Command,
    time::{Duration, Instant},
};

pub fn run(args: &[String]) -> io::Result<()> {
    let usage = "amper profile GAME [--out FILE] [-- ARGS...]";
    let Some((game, mut rest)) = args.split_first() else {
        return Err(io::Error::other(usage));
    };
    if game == "--help" {
        println!("{usage}");
        return Ok(());
    }
    let mut path = "profile.ndjson";
    if let [flag, file, tail @ ..] = rest
        && flag == "--out"
    {
        path = file;
        rest = tail;
    }
    if !rest.is_empty() && rest[0] != "--" {
        return Err(io::Error::other(usage));
    }
    let listener = TcpListener::bind("127.0.0.1:0")?;
    listener.set_nonblocking(true)?;
    let mut output = std::fs::File::create_new(path)?;
    let mut child = Command::new(game)
        .args(rest.iter().skip(1))
        .env(
            "AMPER_DEBUG_PORT",
            listener.local_addr()?.port().to_string(),
        )
        .spawn()
        .inspect_err(|_| {
            let _ = std::fs::remove_file(path);
        })?;
    let result = (|| {
        let deadline = Instant::now() + Duration::from_secs(60);
        let socket = loop {
            match listener.accept() {
                Ok((socket, _)) => break socket,
                Err(e) if e.kind() == ErrorKind::WouldBlock => {}
                Err(e) => return Err(e),
            }
            if child.try_wait()?.is_some() {
                return Err(io::Error::other("game exited before connecting"));
            }
            if Instant::now() >= deadline {
                return Err(io::Error::other("game connection timed out"));
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        socket.set_read_timeout(Some(Duration::from_secs(60)))?;
        let mut count = 0;
        let mut reader = BufReader::new(socket);
        let mut ended = false;
        let mut lost = 0;
        loop {
            let mut line = String::new();
            if reader.by_ref().take(4 * 1024 * 1024).read_line(&mut line)? == 0 {
                break;
            }
            if !line.ends_with('\n') {
                return Err(io::Error::other("oversized or incomplete packet"));
            }
            let line = line.trim_end();
            let msg: serde_json::Value = serde_json::from_str(line)?;
            if msg["v"] != 1 {
                return Err(io::Error::other("unknown debug protocol"));
            }
            ended = msg["type"] == "end";
            lost = lost.max(msg["lost"].as_u64().unwrap_or(0));
            count += usize::from(msg["type"] == "frame");
            writeln!(output, "{line}")?;
        }
        if count == 0 {
            return Err(io::Error::other("no frames recorded"));
        }
        if !ended || lost > 0 {
            return Err(io::Error::other(format!(
                "incomplete recording (lost {lost} packets, end received {ended})"
            )));
        }
        eprintln!("Recorded {count} frames in {path}");
        Ok(())
    })();
    result?;
    let deadline = Instant::now() + Duration::from_secs(5);
    for _ in 0..500 {
        if let Some(status) = child.try_wait()? {
            return if status.success() {
                Ok(())
            } else {
                Err(io::Error::other(format!("game exited with {status}")))
            };
        }
        if Instant::now() >= deadline {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    Err(io::Error::other("game still running after disconnect"))
}

#[cfg(test)]
mod tests {
    #[test]
    fn record_child() {
        if std::env::var_os("AMPER_DEBUG_PORT").is_some() {
            let mut session = amper_debug::Session::connect().unwrap();
            session.begin(|_| unreachable!());
            session.finish(
                &[],
                amper_debug::Monitors {
                    draws: 17,
                    ..Default::default()
                },
            );
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("run.ndjson");
        let args = [
            std::env::current_exe().unwrap().to_str().unwrap().into(),
            "--out".into(),
            path.to_str().unwrap().into(),
            "--".into(),
            "--exact".into(),
            "profile::tests::record_child".into(),
        ];
        super::run(&args).unwrap();
        let text = std::fs::read_to_string(path).unwrap();
        let packet: serde_json::Value = serde_json::from_str(text.lines().next().unwrap()).unwrap();
        assert_eq!(packet["data"]["monitors"]["draws"], 17);
        assert!(super::run(&args).is_err());
    }
}
