//! One newline-delimited JSON exchange per Unix connection. The render
//! callback stays on the caller thread so it can retain a non-Send client.
#![allow(clippy::disallowed_methods)]

pub mod clip;
mod slots;
pub use slots::{Slot, acquire, status};

pub use amper_provenance::Provenance;
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File, Permissions},
    io::{self, BufRead, BufReader, Read, Write},
    os::unix::{
        fs::{FileTypeExt, MetadataExt, PermissionsExt},
        net::{UnixListener, UnixStream},
    },
    path::{Path, PathBuf},
    sync::mpsc,
    time::{Duration, Instant},
};

/// One render job. Provide a nonempty scene or screen name, or both. Unknown JSON fields are
/// rejected.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    #[serde(default)]
    /// Scene selector, absent by default.
    pub scene: Option<String>,
    #[serde(default)]
    /// UI screen selector, absent by default.
    pub screen: Option<String>,
    #[serde(default)]
    /// Application-defined camera settings, default JSON null.
    pub camera: serde_json::Value,
    #[serde(default)]
    /// Application-defined initial state, default JSON null.
    pub fixture: serde_json::Value,
    /// Output width and height in pixels, each 1–8192.
    pub size: [u32; 2],
    /// Frames to render before saving, 1–10,000 inclusive.
    pub frames: u32,
    /// Absolute destination path ending in lowercase `.png`.
    pub png: PathBuf,
}

impl Request {
    /// Check the selectors, dimensions, frame count and path without opening the destination.
    ///
    /// ```
    /// use amper_tools::capture::Request;
    /// let job: Request = serde_json::from_str(r#"{
    ///     "screen":"menu", "size":[1280,720], "frames":2, "png":"/tmp/menu.png"
    /// }"#).unwrap();
    /// job.validate().unwrap();
    /// assert!(job.camera.is_null());
    /// ```
    pub fn validate(&self) -> io::Result<()> {
        if ![&self.scene, &self.screen]
            .into_iter()
            .flatten()
            .any(|s| !s.is_empty())
            || !self.size.iter().all(|v| (1..=8192).contains(v))
            || !(1..=10000).contains(&self.frames)
            || !self.png.is_absolute()
            || self.png.extension().is_none_or(|s| s != "png")
        {
            return Err(io::Error::other(
                "expected scene or screen, size 1..8192, frames 1..10000 and absolute .png path",
            ));
        }
        Ok(())
    }
}

/// Successful capture and elapsed wall times.
#[derive(Debug, Serialize, Deserialize)]
pub struct Reply {
    /// Build and request identity for a server or fallback capture. It excludes the output path and
    /// rendered PNG contents.
    pub provenance: Box<Provenance>,
    /// Requested output path.
    pub png: PathBuf,
    /// True for local fallback, false for a server render even on its first job.
    pub cold: bool,
    /// Microseconds from acceptance or fallback start to slot acquisition.
    pub queue_us: u64,
    /// Microseconds spent in the render callback and returning its output path.
    pub capture_us: u64,
}

#[derive(Serialize, Deserialize)]
#[serde(untagged)]
enum Response {
    Success(Reply),
    Failure { error: String },
}

fn execute(
    req: &Request,
    ticket: slots::Ticket,
    start: Instant,
    adapter: Option<&Path>,
    expected: Option<&str>,
    cold: bool,
    render: impl FnOnce(&Request) -> io::Result<()>,
) -> io::Result<Reply> {
    let _slot = ticket.acquire()?;
    let ready = Instant::now();
    let provenance = Box::new(Provenance::capture(adapter, expected, req)?);
    render(req)?;
    provenance.write(req.png.parent().unwrap())?;
    Ok(Reply {
        provenance,
        png: req.png.clone(),
        cold,
        queue_us: ready.duration_since(start).as_micros() as u64,
        capture_us: ready.elapsed().as_micros() as u64,
    })
}

fn read<T: serde::de::DeserializeOwned>(stream: &UnixStream) -> io::Result<T> {
    let mut bytes = Vec::new();
    BufReader::new(stream.take(65536)).read_until(b'\n', &mut bytes)?;
    if bytes.last() != Some(&b'\n') {
        return Err(io::Error::other("expected JSON line up to 64 KiB"));
    }
    Ok(serde_json::from_slice(&bytes)?)
}

fn send(mut stream: &UnixStream, value: &impl Serialize) -> io::Result<()> {
    let mut bytes = serde_json::to_vec(value)?;
    bytes.push(b'\n');
    stream.write_all(&bytes)
}

/// Send one JSON line to the Unix socket. Only a missing or refused socket runs `cold`. Both
/// render paths already hold a capture slot. Acquiring another can deadlock.
/// Only fail over before sending anything. Retrying a broken exchange can
/// render twice and race the original writer.
pub fn request(
    socket: &Path,
    req: &Request,
    cold: impl FnOnce(&Request) -> io::Result<()>,
) -> io::Result<Reply> {
    request_checked(socket, req, None, None, cold)
}

/// Check the serving process or, on fallback, the supplied adapter.
pub fn request_checked(
    socket: &Path,
    req: &Request,
    adapter: Option<&Path>,
    expected: Option<&str>,
    cold: impl FnOnce(&Request) -> io::Result<()>,
) -> io::Result<Reply> {
    req.validate()?;
    let stream = match UnixStream::connect(socket) {
        Ok(s) => s,
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
            ) =>
        {
            match socket.symlink_metadata() {
                Ok(meta) if !meta.file_type().is_socket() => {
                    return Err(io::Error::other(format!(
                        "{} is not a capture socket",
                        socket.display()
                    )));
                }
                Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
                _ => {}
            }
            let start = Instant::now();
            return execute(
                req,
                slots::Ticket::new("cold")?,
                start,
                adapter,
                expected,
                true,
                cold,
            );
        }
        Err(e) => return Err(e),
    };
    let mut job = serde_json::to_value(req)?;
    // Earlier servers deny unknown fields. Refuse before rendering an
    // unverifiable result, even for a request without a revision guard.
    job["require_provenance"] = true.into();
    if let Some(rev) = expected {
        job["expect_rev"] = rev.into();
    }
    send(&stream, &job)?;
    match read(&stream)? {
        Response::Success(reply) => Ok(reply),
        Response::Failure { error }
            if error.contains("unknown field")
                && (error.contains("require_provenance") || error.contains("expect_rev")) =>
        {
            Err(io::Error::other(
                "capture server lacks provenance support. Rebuild and restart it",
            ))
        }
        Response::Failure { error } => Err(io::Error::other(error)),
    }
}

fn handle(
    stream: &UnixStream,
    start: Instant,
    ticket: slots::Ticket,
    render: &mut impl FnMut(&Request) -> io::Result<()>,
) -> io::Result<Reply> {
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    let mut job: serde_json::Value = read(stream)?;
    if let Some(flag) = job
        .as_object_mut()
        .and_then(|obj| obj.remove("require_provenance"))
        && flag != true
    {
        return Err(io::Error::other("expected require_provenance=true"));
    }
    let expected = job
        .as_object_mut()
        .and_then(|obj| obj.remove("expect_rev"))
        .map(serde_json::from_value::<String>)
        .transpose()?;
    let req: Request = serde_json::from_value(job)?;
    req.validate()?;
    execute(
        &req,
        ticket,
        start,
        None,
        expected.as_deref(),
        false,
        render,
    )
}

struct BoundSocket<'a> {
    path: &'a Path,
    metadata: fs::Metadata,
}

impl Drop for BoundSocket<'_> {
    fn drop(&mut self) {
        if let Ok(current) = self.path.symlink_metadata()
            && current.dev() == self.metadata.dev()
            && current.ino() == self.metadata.ino()
        {
            let _ = fs::remove_file(self.path);
        }
    }
}

/// Serve requests sequentially on the calling thread. Each connection carries one JSON request
/// and reply. The reader accepts up to 65,536 bytes including the newline.
/// Use one stable socket per game in a private directory. Initialize GPU
/// resources lazily inside the first callback, under the machine lock.
pub fn serve(socket: &Path, mut render: impl FnMut(&Request) -> io::Result<()>) -> io::Result<()> {
    let mut name = socket.as_os_str().to_owned();
    name.push(".lock");
    let owner = File::options()
        .write(true)
        .create(true)
        .truncate(false)
        .open(name)?;
    owner.try_lock().map_err(|e| match e {
        fs::TryLockError::WouldBlock => io::Error::other("capture server already running"),
        fs::TryLockError::Error(error) => error,
    })?;
    if let Ok(meta) = socket.symlink_metadata()
        && meta.file_type().is_socket()
        && UnixStream::connect(socket).is_err_and(|e| e.kind() == io::ErrorKind::ConnectionRefused)
    {
        fs::remove_file(socket)?;
    }
    let listener = UnixListener::bind(socket)?;
    let _bound = BoundSocket {
        path: socket,
        metadata: socket.symlink_metadata()?,
    };
    fs::set_permissions(socket, Permissions::from_mode(0o600))?;
    run(
        listener,
        socket.display().to_string(),
        &mut render,
        usize::MAX,
    )
}

fn run(
    listener: UnixListener,
    label: String,
    render: &mut impl FnMut(&Request) -> io::Result<()>,
    limit: usize,
) -> io::Result<()> {
    // Let the acceptor stop even if the callback unwinds with no more clients.
    listener.set_nonblocking(true)?;
    std::thread::scope(|scope| {
        let (tx, rx) = mpsc::sync_channel(128);
        let (_stop, stopped) = mpsc::channel::<()>();
        scope.spawn(move || {
            let mut remaining = limit;
            while remaining > 0 {
                let connection = match listener.accept() {
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                        if !matches!(
                            stopped.recv_timeout(Duration::from_millis(10)),
                            Err(mpsc::RecvTimeoutError::Timeout)
                        ) {
                            break;
                        }
                        continue;
                    }
                    other => other,
                };
                let job = connection.and_then(|(stream, _)| {
                    stream.set_nonblocking(false)?;
                    Ok((stream, Instant::now(), slots::Ticket::new(&label)?))
                });
                let failed = job.is_err();
                if tx.send(job).is_err() || failed {
                    break;
                }
                remaining -= 1;
            }
        });
        for job in rx {
            let (stream, start, ticket) = job?;
            let response = match handle(&stream, start, ticket, render) {
                Ok(reply) => Response::Success(reply),
                Err(e) => Response::Failure {
                    error: e.to_string(),
                },
            };
            let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
            let _ = send(&stream, &response);
        }
        Ok(())
    })
}

/// Create a client on the first request, whenever the pixel dimensions change and after a request
/// that failed before its screenshot was taken. Run setup on every request.
/// Build a lazy capture callback. The factory owns pack loading. The setup
/// hook should restore presentation state, including input and fixture data.
/// The headless clock continues between captures at the same resolution.
#[cfg(feature = "golden")]
pub fn headless<G: amper_client::app::Game>(
    mut create: impl FnMut(&Request) -> io::Result<amper_client::headless::Headless<G>>,
    mut setup: impl FnMut(&mut amper_client::headless::Headless<G>, &Request) -> io::Result<()>,
) -> impl FnMut(&Request) -> io::Result<()> {
    let mut cache = None;
    move |req| {
        req.validate()?;
        let mut client = match cache.take() {
            Some((size, client)) if size == req.size => client,
            other => {
                drop(other);
                create(req)?
            }
        };
        // A setup that stopped halfway may have sent keys or pointer events to the interface. They
        // wait for the next step, and `Headless` cannot drop them, so its client goes too.
        setup(&mut client, req)?;
        for _ in 0..req.frames {
            client
                .try_step()
                .map_err(|e| io::Error::other(e.to_string()))?;
        }
        let image = client
            .try_screenshot()
            .map_err(|e| io::Error::other(e.to_string()))?;
        // A client that failed above is not kept: its graphics device may be gone.
        cache = Some((req.size, client));
        image
            .save_png(&req.png)
            .map_err(|e| io::Error::other(e.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Request {
        serde_json::from_str(r#"{"screen":"inventory","size":[320,200],"frames":2,"png":"/tmp/test.png","fixture":{"items":3}}"#).unwrap()
    }

    #[cfg(feature = "golden")]
    #[test]
    fn a_failed_client_is_replaced_for_the_next_request() {
        use amper_client::{app, headless};

        struct Empty;
        impl app::Game for Empty {
            fn simulate(&mut self, _: &mut app::SimCx<'_>) {}
            fn present(&mut self, _: &mut app::PresentCx<'_>) {}
            fn ui(&mut self, _: &mut app::UiCx<'_>) {}
        }

        let created = std::cell::Cell::new(0);
        let mut render = headless(
            |_| {
                created.set(created.get() + 1);
                headless::Headless::new(headless::HeadlessConfig::default(), |_| Ok(Empty))
                    .map_err(|e| io::Error::other(e.to_string()))
            },
            |_, _| Ok(()),
        );
        // Without a GPU the frames run and the screenshot fails.
        for requests in 1..=2 {
            assert!(render(&sample()).is_err());
            assert_eq!(created.get(), requests);
        }

        // Keys of a setup that stopped halfway must not reach the next request.
        created.set(0);
        let mut render = headless(
            |_| {
                created.set(created.get() + 1);
                headless::Headless::new(headless::HeadlessConfig::default(), |_| Ok(Empty))
                    .map_err(|e| io::Error::other(e.to_string()))
            },
            |client, _| {
                client.type_text("a");
                Err(io::Error::other("unknown screen"))
            },
        );
        for requests in 1..=2 {
            let error = render(&sample()).unwrap_err();
            assert_eq!(error.to_string(), "unknown screen");
            assert_eq!(created.get(), requests);
        }
    }

    #[test]
    fn regular_file_is_not_a_missing_server() {
        let path = std::env::temp_dir().join(format!("capture-file-{}", std::process::id()));
        fs::write(&path, "keep").unwrap();
        let result = request(&path, &sample(), |_| Ok(()));
        fs::remove_file(path).unwrap();
        assert!(result.is_err());
    }

    #[test]
    fn render_panic_releases_socket_and_slot() {
        let path = PathBuf::from(format!("/tmp/amper-panic-{}", std::process::id()));
        drop(UnixListener::bind(&path).unwrap());
        let socket = path.clone();
        let server = std::thread::spawn(move || serve(&socket, |_| panic!("render failed")));
        let stream = (0..6000)
            .find_map(|_| {
                // wall-clock: poll backoff until the stale socket has been replaced.
                std::thread::sleep(Duration::from_millis(10));
                UnixStream::connect(&path).ok()
            })
            .expect("server did not replace stale socket");
        assert_eq!(path.metadata().unwrap().permissions().mode() & 0o777, 0o600);
        send(&stream, &sample()).unwrap();
        assert!(server.join().is_err());
        assert!(!status().unwrap().contains(path.to_str().unwrap()));
        assert!(!path.exists());
        fs::remove_file(path.with_extension("lock")).unwrap();
    }

    #[test]
    fn missing_server_falls_back_once() {
        let dir = tempfile::tempdir().unwrap();
        let mut req = sample();
        req.png = dir.path().join("image.png");
        assert!(
            request_checked(
                &dir.path().join("socket"),
                &req,
                None,
                Some("bad-revision"),
                |_| panic!()
            )
            .is_err()
        );
        let reply = request(
            &std::env::temp_dir().join(format!("amper-missing-{}", std::process::id())),
            &req,
            |r| {
                assert_eq!(r.fixture["items"], 3);
                Ok(())
            },
        )
        .unwrap();
        assert!(reply.cold);
        let saved: Provenance =
            serde_json::from_slice(&fs::read(dir.path().join("provenance.json")).unwrap()).unwrap();
        assert_eq!(saved.sha256, reply.provenance.sha256);
        assert_eq!(saved.sha256.len(), 64);
    }

    #[test]
    fn bad_setup_is_rejected_before_fallback() {
        let mut req = sample();
        req.frames = 0;
        assert!(request(Path::new("unused"), &req, |_| panic!()).is_err());
        req.frames = 1;
        req.size[1] = 0;
        assert!(req.validate().is_err());
        req.size[1] = 1;
        req.png = "relative.png".into();
        assert!(req.validate().is_err());
    }

    #[test]
    fn serve_preserves_an_existing_regular_file() -> io::Result<()> {
        let path = std::env::temp_dir().join(format!("amper-file-{}.sock", std::process::id()));
        File::create_new(&path)?.write_all(b"keep")?;
        assert!(serve(&path, |_| panic!()).is_err());
        assert_eq!(fs::read(&path)?, b"keep");
        fs::remove_file(path.with_extension("sock.lock"))?;
        fs::remove_file(path)
    }

    #[test]
    fn status_shows_a_queued_request_while_the_first_is_rendering() -> io::Result<()> {
        let label = format!("amper-queue-{}", std::process::id());
        let socket = std::env::temp_dir().join(format!("{label}.sock"));
        let listener = UnixListener::bind(&socket)?;
        let (started, rendering) = mpsc::channel();
        let (release, resume) = mpsc::channel();
        let server_label = label.clone();
        let server = std::thread::spawn(move || {
            run(
                listener,
                server_label,
                &mut |req| {
                    if req.frames == 1 {
                        started.send(()).unwrap();
                        resume.recv().unwrap();
                    }
                    Ok(())
                },
                2,
            )
        });
        let submit = |frames| {
            let dir = tempfile::tempdir().unwrap();
            let socket = socket.clone();
            std::thread::spawn(move || {
                let mut req = sample();
                req.png = dir.path().join("sample.png");
                req.frames = frames;
                request(&socket, &req, |_| panic!("unexpected cold capture"))
            })
        };
        let first = submit(1);
        rendering.recv().unwrap();
        let second = submit(2);
        // wall-clock: hang guard
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            let report = status()?;
            let mut jobs = report.lines().filter(|line| line.contains(&label));
            if jobs.clone().any(|job| job.starts_with("queued ")) {
                assert!(jobs.any(|job| job.starts_with("slot=")));
                break;
            }
            // wall-clock: hang guard
            assert!(Instant::now() < deadline, "{report}");
            // wall-clock: poll backoff, status has no blocking wait
            std::thread::sleep(Duration::from_millis(5));
        }
        release.send(()).unwrap();
        for job in [first, second] {
            assert!(!job.join().unwrap()?.cold);
        }
        server.join().unwrap()?;
        assert!(!status()?.contains(&label));
        fs::remove_file(socket)
    }

    #[test]
    fn fifo_keeps_renderer_state_and_does_not_retry_errors() {
        let socket = std::env::temp_dir().join(format!("amper-test-{}.sock", std::process::id()));
        let listener = UnixListener::bind(&socket).unwrap();
        let server = std::thread::spawn(move || {
            let mut seen = Vec::new();
            run(
                listener,
                "fifo-test".into(),
                &mut |req| {
                    seen.push(req.frames);
                    if req.frames == 3 {
                        return Err(io::Error::other("unknown fixture"));
                    }
                    Ok(())
                },
                4,
            )
            .unwrap();
            seen
        });
        let first = UnixStream::connect(&socket).unwrap();
        let second = UnixStream::connect(&socket).unwrap();
        let mut req = sample();
        let dir = tempfile::tempdir().unwrap();
        req.png = dir.path().join("fifo.png");
        send(&second, &req).unwrap();
        req.frames = 1;
        send(&first, &req).unwrap();
        for stream in [first, second] {
            assert!(matches!(
                read::<Response>(&stream).unwrap(),
                Response::Success(_)
            ));
        }
        req.frames = 3;
        let error = request(&socket, &req, |_| panic!()).unwrap_err();
        assert_eq!(error.to_string(), "unknown fixture");
        req.frames = 4;
        assert!(!request(&socket, &req, |_| panic!()).unwrap().cold);
        assert_eq!(server.join().unwrap(), [1, 2, 3, 4]);
        fs::remove_file(socket).unwrap();
    }
}

#[cfg(test)]
mod protocol_tests {
    use super::*;
    #[test]
    fn warm_revision_and_legacy_checks_precede_render() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let socket = dir.path().join("capture.sock");
        let listener = UnixListener::bind(&socket)?;
        let req: Request = serde_json::from_value(
            serde_json::json!({"scene":"room","size":[2,2],"frames":1,"png":dir.path().join("out.png")}),
        )?;
        let server = std::thread::spawn(move || {
            for _ in 0..2 {
                let (stream, _) = listener.accept().unwrap();
                let job: serde_json::Value = read(&stream).unwrap();
                assert_eq!(job["require_provenance"], true);
                let error = serde_json::from_value::<Request>(job)
                    .unwrap_err()
                    .to_string();
                send(&stream, &Response::Failure { error }).unwrap();
            }
            run(
                listener,
                "warm-check".into(),
                &mut |_| panic!("unexpected render"),
                1,
            )
        });
        for expected in [None, Some("bad")] {
            let err = request_checked(&socket, &req, None, expected, |_| panic!()).unwrap_err();
            assert!(err.to_string().contains("restart"));
        }
        let err = request_checked(&socket, &req, None, Some("bad"), |_| panic!()).unwrap_err();
        assert!(err.to_string().contains("binary built from"));
        server.join().unwrap()
    }
}
