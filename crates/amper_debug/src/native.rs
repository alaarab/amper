use std::{
    io::{ErrorKind, Read, Write},
    net::TcpStream,
    time::Duration,
};
pub(super) struct Bridge {
    socket: TcpStream,
    input: Vec<u8>,
    output: Vec<u8>,
    dropped: u64,
    failed: bool,
}
impl Bridge {
    pub fn connect() -> Option<Self> {
        if !super::LINK {
            return None;
        }
        let port = std::env::var("AMPER_DEBUG_PORT")
            .ok()?
            .parse::<u16>()
            .ok()?;
        Self::dial(port)
    }
    pub fn dial(port: u16) -> Option<Self> {
        let socket =
            TcpStream::connect_timeout(&([127, 0, 0, 1], port).into(), Duration::from_secs(1))
                .ok()?;
        Self::new(socket)
    }
    pub(super) fn new(socket: TcpStream) -> Option<Self> {
        socket.set_nonblocking(true).ok()?;
        Some(Self {
            socket,
            input: vec![],
            output: vec![],
            dropped: 0,
            failed: false,
        })
    }
    pub(super) fn flush(&mut self) {
        if self.output.is_empty() {
            return;
        }
        match self.socket.write(&self.output) {
            Ok(0) => self.failed = true,
            Ok(n) => {
                self.output.drain(..n);
            }
            Err(e) if e.kind() == ErrorKind::WouldBlock => (),
            Err(_) => self.failed = true,
        }
    }
    pub fn poll(&mut self) -> Option<Vec<String>> {
        self.flush();
        if self.failed {
            return None;
        }
        let mut bytes = [0; 8192];
        match self.socket.read(&mut bytes) {
            Ok(0) => return None,
            Ok(n) => self.input.extend_from_slice(&bytes[..n]),
            Err(e) if e.kind() == ErrorKind::WouldBlock => (),
            Err(_) => return None,
        }
        if self.input.len() > 65536 {
            return None;
        }
        let mut lines = vec![];
        let mut start = 0;
        for (i, b) in self.input.iter().enumerate() {
            if *b == b'\n' {
                lines.push(String::from_utf8_lossy(&self.input[start..i]).into_owned());
                start = i + 1;
                if lines.len() == 32 {
                    break;
                }
            }
        }
        self.input.drain(..start);
        Some(lines)
    }
    pub fn ready(&self) -> bool {
        self.output.is_empty()
    }
    pub fn dropped(&self) -> u64 {
        self.dropped
    }
    pub fn send(&mut self, value: &impl serde::Serialize) {
        let mut packet = super::PacketWriter::default();
        if serde_json::to_writer(&mut packet, value).is_err()
            || self.output.len() + packet.0.len() + 1 > super::LIMIT
        {
            self.dropped += 1;
            return;
        }
        self.output.extend_from_slice(&packet.0);
        self.output.push(b'\n');
        self.flush();
    }
}
impl Drop for Bridge {
    fn drop(&mut self) {
        if !self.failed
            && !self.output.is_empty()
            && self
                .socket
                .set_write_timeout(Some(Duration::from_millis(100)))
                .is_ok()
            && self.socket.set_nonblocking(false).is_ok()
        {
            self.flush();
        }
    }
}

#[cfg(test)]
impl Bridge {
    pub(super) fn wait_for_input(&self, size: usize) {
        for _ in 0..2000 {
            match self.socket.peek(&mut [0; 8192]) {
                Ok(n) if n >= size => return,
                Ok(_) => (),
                Err(e) if e.kind() == ErrorKind::WouldBlock => (),
                Err(e) => panic!("{e}"),
            }
            // wall-clock: poll backoff until the whole command batch arrives.
            std::thread::sleep(Duration::from_millis(1));
        }
        panic!("timed out waiting for {size} command bytes");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn slow_reader_keeps_connection_and_bounds_pending_bytes() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let mut bridge = Bridge::dial(listener.local_addr().unwrap().port()).unwrap();
        // Keep the peer connected without reading from it.
        let payload = "p".repeat(256 * 1024);
        for _ in 0..64 {
            bridge.send(&payload);
            assert!(bridge.output.len() <= super::super::LIMIT);
        }
        assert!(bridge.dropped() > 0);
        assert!(bridge.poll().is_some());
    }
}
