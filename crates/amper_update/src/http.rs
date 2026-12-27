//! Downloads from a plain HTTPS host (feature `http`), such as a CDN bucket holding the same
//! release directory a game server serves.
//!
//! The host serves the release directory as-is: `<base>/manifest.json`, `<base>/regions.json`
//! and each file at `<base>/files/<path>`, by its manifest path rather than its hash. A signed
//! file beside the release is at `<base>/side/<name>` ([HttpSource::side_file]). The
//! manifest's signature covers the version and files, so it is checked with the game's release
//! keys exactly as a server's answer is; TLS only has to get the bytes there.
//!
//! A download the network cuts off continues where it stopped with an HTTP `Range` request, so
//! a large file is not fetched again from the start.

use crate::{
    FileEntry, MAX_MANIFEST, Manifest, PLATFORM, SideAnswer, SideCopy, SideFile, manifest::invalid,
};
use std::{
    io::{self, Read, Write},
    time::Duration,
};

/// Where Amperhall's games are published: `<DEFAULT_HOST>/<game>/<platform>/`.
pub const DEFAULT_HOST: &str = "https://dl.amperhall.com";

/// How many times one file's download is resumed after the connection drops.
const RESUMES: u32 = 5;

/// A release directory on an HTTPS host.
pub struct HttpSource {
    base: String,
    agent: ureq::Agent,
}

impl HttpSource {
    /// The release at `base`, e.g. `https://dl.amperhall.com/<game>/windows`.
    pub fn new(base: &str) -> Self {
        let agent = ureq::Agent::config_builder()
            .timeout_connect(Some(Duration::from_secs(10)))
            .timeout_recv_response(Some(Duration::from_secs(20)))
            .timeout_recv_body(Some(Duration::from_secs(60)))
            .http_status_as_error(false)
            .user_agent(concat!("amper_update/", env!("CARGO_PKG_VERSION")))
            .build()
            .into();
        Self {
            base: base.trim_end_matches('/').to_owned(),
            agent,
        }
    }

    /// This platform's release of `game` on [DEFAULT_HOST] ([PLATFORM]).
    pub fn for_game(game: &str) -> Self {
        Self::new(&format!("{DEFAULT_HOST}/{game}/{PLATFORM}"))
    }

    /// The release's base URL.
    pub fn base(&self) -> &str {
        &self.base
    }

    /// The manifest, its signature checked against `keys` ([Manifest::parse_signed]). The host
    /// has no certificate pins to add, so `pins` stays as published (usually empty); `regions`
    /// is filled from the host's `regions.json` when it has a valid one. A caller should keep its
    /// own pins and regions when these are empty.
    pub fn manifest(&self, keys: &[[u8; 32]]) -> io::Result<Manifest> {
        let bytes = self.get_small(&format!("{}/manifest.json", self.base))?;
        let mut manifest = Manifest::parse_signed(&bytes, keys)?;
        if manifest.regions.is_empty()
            && let Ok(json) = self.get_small(&format!("{}/regions.json", self.base))
            && let Ok(regions) = crate::parse_regions(&String::from_utf8_lossy(&json))
        {
            manifest.regions = regions;
        }
        Ok(manifest)
    }

    /// Fetches the release's side file `<base>/side/<name>` and checks it ([SideFile::fetch]).
    /// HTTP 404 and 410 are [SideAnswer::Missing]; any other status than 200 is
    /// [SideAnswer::Unreachable], also the 403 with which some storage hosts answer for a file
    /// they do not have. A redirect is not followed and counts as [SideAnswer::Unreachable]. It
    /// waits for the host, so call it off the game's main thread.
    pub fn side_file(
        &self,
        file: &SideFile,
        keys: &[[u8; 32]],
        accepted: Option<&SideCopy>,
    ) -> SideAnswer {
        file.fetch(keys, accepted, &mut |path, out| {
            let url = format!("{}/{path}", self.base);
            // The body of a redirect would be read to its end, past the bound of a side file.
            let request = self.agent.get(&url).config().max_redirects(0).build();
            let response = request.call().map_err(io::Error::other)?;
            match response.status().as_u16() {
                200 => {}
                404 | 410 => return Err(io::ErrorKind::NotFound.into()),
                status => return Err(invalid(format!("{url}: HTTP {status}"))),
            }
            io::copy(&mut response.into_body().into_reader(), out).map_err(io::Error::other)?;
            Ok(())
        })
    }

    /// Writes one listed file's body to `out`, for [crate::download]. When the connection drops
    /// partway it asks for the rest with `Range` and carries on, up to a few times; the caller's
    /// size and hash check still decides whether the file is good.
    pub fn fetch(&self, entry: &FileEntry, out: &mut dyn Write) -> io::Result<()> {
        self.fetch_from(entry, 0, out)
    }

    /// [fetch](Self::fetch) from byte `offset` on, for [crate::download_resumable]. A host that
    /// cannot start partway sends the whole file, and the bytes before `offset` are dropped.
    pub fn fetch_from(
        &self,
        entry: &FileEntry,
        offset: u64,
        out: &mut dyn Write,
    ) -> io::Result<()> {
        let url = format!("{}/files/{}", self.base, encode_path(&entry.path));
        let mut written = offset;
        let mut resumes = 0;
        loop {
            match self.get_from(&url, written, entry.size, out) {
                Ok(()) => return Ok(()),
                Err(Fetch::Fatal(error)) => return Err(error),
                Err(Fetch::Cut(error, now)) => {
                    let progressed = now > written;
                    written = now;
                    if written >= entry.size || resumes >= RESUMES {
                        return Err(error);
                    }
                    // A try that moved forward earns another; one that got nothing counts.
                    if !progressed {
                        resumes += 1;
                        std::thread::sleep(Duration::from_secs(1 << resumes.min(4)));
                    }
                }
            }
        }
    }

    fn get_from(&self, url: &str, from: u64, size: u64, out: &mut dyn Write) -> Result<(), Fetch> {
        let mut request = self.agent.get(url);
        if from > 0 {
            request = request.header("Range", &format!("bytes={from}-"));
        }
        let response = request
            .call()
            .map_err(|e| Fetch::Cut(io::Error::other(e), from))?;
        let status = response.status().as_u16();
        // A host may ignore the range and send the whole file: then what is known is passed over.
        let mut at = match (from, status) {
            (_, 200) => 0,
            (1.., 206) => from,
            (_, 500..) | (_, 408) | (_, 429) => {
                return Err(Fetch::Cut(invalid(format!("{url}: HTTP {status}")), from));
            }
            _ => return Err(Fetch::Fatal(invalid(format!("{url}: HTTP {status}")))),
        };
        let mut body = response.into_body().into_reader().take(size - at);
        let mut buf = vec![0; 64 << 10];
        loop {
            match body.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    let known = from.saturating_sub(at).min(n as u64);
                    out.write_all(&buf[known as usize..n])
                        .map_err(Fetch::Fatal)?;
                    at += n as u64;
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => return Err(Fetch::Cut(error, at.max(from))),
            }
        }
        if at < size {
            return Err(Fetch::Cut(
                invalid(format!("{url}: body ended at {at} of {size} bytes")),
                at.max(from),
            ));
        }
        Ok(())
    }

    fn get_small(&self, url: &str) -> io::Result<Vec<u8>> {
        let response = self.agent.get(url).call().map_err(io::Error::other)?;
        let status = response.status().as_u16();
        if status != 200 {
            return Err(invalid(format!("{url}: HTTP {status}")));
        }
        let mut bytes = Vec::new();
        response
            .into_body()
            .into_reader()
            .take(MAX_MANIFEST + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() as u64 > MAX_MANIFEST {
            return Err(invalid(format!("{url}: too large")));
        }
        Ok(bytes)
    }
}

enum Fetch {
    /// Worth resuming from this many bytes.
    Cut(io::Error, u64),
    /// Not worth trying again (not found, forbidden, or the output failed).
    Fatal(io::Error),
}

/// Percent-encodes a manifest path for a URL, keeping `/` between segments.
fn encode_path(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    for b in path.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~/".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{BufRead, BufReader},
        net::TcpListener,
        sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        },
    };

    /// Serves `body` at any path; the first answer stops after `cut` bytes. Returns the base
    /// URL and the Range header of each request.
    fn server(body: Vec<u8>, cut: usize) -> (String, Arc<std::sync::Mutex<Vec<Option<String>>>>) {
        serve(body, cut, true)
    }

    /// [server], or with `ranges` off a host that answers every request with the whole file.
    fn serve(
        body: Vec<u8>,
        cut: usize,
        ranges: bool,
    ) -> (String, Arc<std::sync::Mutex<Vec<Option<String>>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let log = seen.clone();
        let count = Arc::new(AtomicUsize::new(0));
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut range = None;
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    if line.trim().is_empty() {
                        break;
                    }
                    if let Some(v) = line.to_ascii_lowercase().strip_prefix("range: bytes=") {
                        range = Some(v.trim().trim_end_matches('-').to_owned());
                    }
                }
                log.lock().unwrap().push(range.clone());
                let from: usize = range
                    .as_deref()
                    .filter(|_| ranges)
                    .map_or(0, |r| r.parse().unwrap());
                let part = &body[from..];
                let head = if from > 0 {
                    format!(
                        "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {from}-{}/{}\r\nConnection: close\r\n\r\n",
                        part.len(),
                        body.len() - 1,
                        body.len()
                    )
                } else {
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        part.len()
                    )
                };
                stream.write_all(head.as_bytes()).unwrap();
                let first = count.fetch_add(1, Ordering::SeqCst) == 0;
                let send = if first {
                    &part[..cut.min(part.len())]
                } else {
                    part
                };
                let _ = stream.write_all(send);
                // Dropping the stream closes it: a short body on the first answer.
            }
        });
        (base, seen)
    }

    #[test]
    fn a_cut_download_resumes_with_range() {
        let body: Vec<u8> = (0..300_000u32).map(|i| (i * 7 % 251) as u8).collect();
        let (base, seen) = server(body.clone(), 100_000);
        let source = HttpSource::new(&base);
        let entry = FileEntry {
            path: "bin/game data.pak".into(),
            size: body.len() as u64,
            sha256: "0".repeat(64), // fetch writes the body; crate::download checks the hash
        };
        let mut out = Vec::new();
        source.fetch(&entry, &mut out).unwrap();
        assert_eq!(out, body);
        assert_eq!(*seen.lock().unwrap(), vec![None, Some("100000".into())]);

        let mut rest = Vec::new();
        source.fetch_from(&entry, 250_000, &mut rest).unwrap();
        assert_eq!(rest, body[250_000..]);
        assert_eq!(seen.lock().unwrap().last(), Some(&Some("250000".into())));
    }

    #[test]
    fn a_host_without_ranges_still_completes_a_cut_download() {
        let body: Vec<u8> = (0..300_000u32).map(|i| (i * 7 % 251) as u8).collect();
        let (base, seen) = serve(body.clone(), 100_000, false);
        let source = HttpSource::new(&base);
        let entry = FileEntry {
            path: "game.pak".into(),
            size: body.len() as u64,
            sha256: "0".repeat(64), // fetch writes the body; crate::download checks the hash
        };
        let mut out = Vec::new();
        source.fetch(&entry, &mut out).unwrap();
        assert_eq!(out, body);
        assert_eq!(*seen.lock().unwrap(), vec![None, Some("100000".into())]);

        let mut rest = Vec::new();
        source.fetch_from(&entry, 250_001, &mut rest).unwrap();
        assert_eq!(rest, body[250_001..]);
    }

    /// Answers one request with exactly these bytes. Returns the base URL and the request line.
    /// With `hold` the connection stays open until the client closes it.
    fn answer(raw: Vec<u8>, hold: bool) -> (String, std::thread::JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}/game/linux/", listener.local_addr().unwrap());
        listener.set_nonblocking(true).unwrap();
        let served = std::thread::spawn(move || {
            let mut tries = 0;
            let mut stream = loop {
                match listener.accept() {
                    Ok((stream, _)) => break stream,
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
                    Err(error) => panic!("{error}"),
                }
                tries += 1;
                assert!(tries < 10_000, "nobody asked");
                // wall-clock: poll backoff for a bounded nonblocking accept loop
                std::thread::sleep(Duration::from_millis(2));
            };
            stream.set_nonblocking(false).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(20)))
                .unwrap();
            stream
                .set_write_timeout(Some(Duration::from_secs(20)))
                .unwrap();
            let mut lines = BufReader::new(stream.try_clone().unwrap()).lines();
            let request = lines.next().unwrap().unwrap();
            while !lines.next().unwrap().unwrap().is_empty() {}
            // The client may hang up before it has read everything.
            let _ = stream.write_all(&raw);
            if hold {
                match stream.read(&mut [0]) {
                    Err(error)
                        if matches!(
                            error.kind(),
                            io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                        ) =>
                    {
                        panic!("the client went on reading")
                    }
                    // Closed or reset.
                    _ => {}
                }
            }
            request
        });
        (base, served)
    }

    /// A source that asks the test's own server also where the environment names a proxy.
    fn direct(base: &str) -> HttpSource {
        let mut source = HttpSource::new(base);
        source.agent = ureq::Agent::config_builder()
            .proxy(None)
            .timeout_global(Some(Duration::from_secs(60)))
            .http_status_as_error(false)
            .build()
            .into();
        source
    }

    #[test]
    fn a_side_file_over_http_is_good_missing_unreachable_or_refused() {
        use crate::SideRefusal;
        let seed = [7; 32];
        let keys = [Manifest::public_key(&seed)];
        let file = SideFile::new("game/linux", "servers.json").unwrap();
        let signed = file.sign(3, b"[1]", &seed).unwrap();
        let ask_held = |head: &str, body: &[u8], hold| {
            let (base, served) = answer([head.as_bytes(), b"\r\n\r\n", body].concat(), hold);
            let result = direct(&base).side_file(&file, &keys, None);
            let request = served.join().unwrap();
            assert_eq!(request, "GET /game/linux/side/servers.json HTTP/1.1");
            result
        };
        let ask = |head: &str, body: &[u8]| ask_held(head, body, false);
        let length = |n: usize| format!("HTTP/1.1 200 OK\r\nContent-Length: {n}");

        let SideAnswer::New(copy) = ask(&length(signed.len()), &signed) else {
            panic!("a good file is new");
        };
        assert_eq!((copy.content.as_slice(), copy.counter), (&b"[1]"[..], 3));

        // The body of an answer without 200 is never taken for the file.
        for status in ["404 Not Found", "410 Gone"] {
            let head = format!("HTTP/1.1 {status}\r\nContent-Length: {}", signed.len());
            assert!(matches!(ask(&head, &signed), SideAnswer::Missing));
        }
        for status in [
            "403 Forbidden",
            "500 Oops",
            "503 Busy",
            "206 Partial Content",
        ] {
            let head = format!("HTTP/1.1 {status}\r\nContent-Length: {}", signed.len());
            assert!(matches!(ask(&head, &signed), SideAnswer::Unreachable(_)));
        }
        let cut = ask(&length(signed.len()), &signed[..signed.len() - 1]);
        assert!(matches!(cut, SideAnswer::Unreachable(_)), "{cut:?}");

        // Without a length the body could go on for ever: the client hangs up just past the bound.
        let past = vec![b'x'; crate::MAX_SIDE_FILE as usize + 1];
        let endless = ask_held("HTTP/1.1 200 OK\r\nConnection: close", &past, true);
        assert!(matches!(
            endless,
            SideAnswer::Refused(SideRefusal::TooLarge)
        ));

        // Nor is the body of a redirect read, or its target asked.
        let moved = "HTTP/1.1 302 Found\r\nLocation: /gone\r\nContent-Length: 9000000";
        let moved = ask_held(moved, b"x", true);
        assert!(matches!(moved, SideAnswer::Unreachable(_)), "{moved:?}");

        let closed = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", closed.local_addr().unwrap());
        drop(closed);
        let gone = direct(&base).side_file(&file, &keys, None);
        assert!(matches!(gone, SideAnswer::Unreachable(_)), "{gone:?}");
    }

    #[test]
    fn paths_are_encoded_segment_by_segment() {
        assert_eq!(encode_path("bin/game data.pak"), "bin/game%20data.pak");
        assert_eq!(encode_path("a/ü#?.txt"), "a/%C3%BC%23%3F.txt");
    }
}

/// Set `AMPER_LIVE_PACKAGE` to a published package on the live host, then run
/// `cargo test -p amper_update --features http -- --ignored live`.
#[cfg(test)]
#[test]
#[ignore = "network"]
fn live_dl_amperhall_com() {
    let key: [u8; 32] = (0..32)
        .map(|i| {
            u8::from_str_radix(
                &"f1b5ba0fee921c04ab8a835e09fe9398b22d06e27ee0d1800f6d72183b314efd"
                    [i * 2..i * 2 + 2],
                16,
            )
            .unwrap()
        })
        .collect::<Vec<_>>()
        .try_into()
        .unwrap();
    let package =
        std::env::var("AMPER_LIVE_PACKAGE").expect("set AMPER_LIVE_PACKAGE for the live test");
    let source = HttpSource::new(&format!("{DEFAULT_HOST}/{package}/windows"));
    let manifest = source.manifest(&[key]).unwrap();
    assert!(
        !manifest.regions.is_empty(),
        "regions.json fills the regions"
    );
    let dir = std::env::temp_dir().join(format!("amper-http-live-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut small = manifest.clone();
    small.files.sort_by_key(|f| f.size);
    small.files.truncate(3);
    let plan = crate::plan(&dir, &small).unwrap();
    crate::download(&dir, &plan, &mut |e, out| source.fetch(e, out), &mut |_| {}).unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
}
