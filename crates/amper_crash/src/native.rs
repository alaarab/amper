//! Ship the monitor binary alongside the game. Keep the returned guard alive.
use crate::{Inbox, queue::id};
use minidumper::{Client, LoopAction, Server, SocketName};
use std::{
    fs, io,
    path::{Path, PathBuf},
    process::{Child, Command},
    sync::atomic::AtomicBool,
    time::Duration,
};

struct Writer(PathBuf);
impl minidumper::ServerHandler for Writer {
    fn create_minidump_file(&self) -> io::Result<(fs::File, PathBuf)> {
        Ok((fs::File::create_new(&self.0)?, self.0.clone()))
    }
    fn on_minidump_created(
        &self,
        result: Result<minidumper::MinidumpBinary, minidumper::Error>,
    ) -> LoopAction {
        if let Ok(dump) = result
            && dump.file.sync_all().is_ok()
        {
            drop(dump);
            if let Err(error) = fs::rename(&self.0, self.0.with_extension("dmp")) {
                eprintln!("Cannot publish minidump: {error}");
            }
        } else {
            eprintln!("Cannot persist minidump")
        }
        LoopAction::Exit
    }
    fn on_message(&self, _: u32, _: Vec<u8>) {}
    fn on_client_disconnected(&self, _: usize) -> LoopAction {
        LoopAction::Exit
    }
}

/// Runs until a dump attempt or client disconnect. The helper logs failures to save or publish
/// the `.dmp` file, so success does not guarantee a dump is available.
///
/// # Errors
/// Reports invalid socket paths and server startup or loop failures.
pub fn monitor(socket: &Path, file: PathBuf) -> io::Result<()> {
    let mut server = Server::with_name(SocketName::path(
        socket.to_str().ok_or(io::ErrorKind::InvalidInput)?,
    ))
    .map_err(io::Error::other)?;
    server
        .run(Box::new(Writer(file)), &AtomicBool::new(false), None)
        .map_err(io::Error::other)
}

/// Keeps native crash capture active. Dropping it detaches the handler and stops the helper
/// process.
pub struct Guard {
    handler: Option<crash_handler::CrashHandler>,
    child: Child,
    socket: PathBuf,
    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    _socket_dir: tempfile::TempDir,
}
impl Drop for Guard {
    fn drop(&mut self) {
        self.handler.take();
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = fs::remove_file(&self.socket);
    }
}

/// Starts the monitor executable and installs a native crash handler for this inbox. Keep the
/// guard alive throughout capture.
///
/// # Errors
/// Fails if IPC setup, helper launch, status checks or handler registration fail,
/// or if the helper exits early or takes too long to connect.
pub fn attach(inbox: &Inbox, helper: &Path) -> io::Result<Guard> {
    let session = id();
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    let socket_dir = tempfile::Builder::new()
        .prefix("amper-")
        .permissions({
            use std::os::unix::fs::PermissionsExt;
            fs::Permissions::from_mode(0o700)
        })
        .tempdir_in("/tmp")?;
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    let socket = socket_dir.path().join("monitor");
    #[cfg(target_os = "windows")]
    let socket_dir = tempfile::Builder::new().prefix("amp").tempdir()?;
    #[cfg(target_os = "windows")]
    let socket = socket_dir.path().join("s");
    #[cfg(target_os = "android")]
    let socket = inbox.root.join(format!("s{}", std::process::id()));
    if socket.as_os_str().len() >= 108 {
        return Err(io::Error::other("monitor IPC path too long"));
    }
    let file = inbox
        .root
        .join(format!("{}-{session}.partial", inbox.build));
    let child = Command::new(helper).arg(&socket).arg(file).spawn()?;
    let mut guard = Guard {
        handler: None,
        child,
        socket,
        #[cfg(any(target_os = "linux", target_os = "macos", windows))]
        _socket_dir: socket_dir,
    };
    for _ in 0..100 {
        if let Ok(client) = Client::with_name(SocketName::path(
            guard.socket.to_str().ok_or(io::ErrorKind::InvalidInput)?,
        )) {
            // SAFETY: use only minidumper's crash-context IPC here. No engine locks or logging.
            #[allow(unsafe_code, reason = "register the platform crash IPC callback")]
            let event = unsafe {
                crash_handler::make_crash_event(move |context: &crash_handler::CrashContext| {
                    crash_handler::CrashEventResult::Handled(client.request_dump(context).is_ok())
                })
            };
            let handler = crash_handler::CrashHandler::attach(event).map_err(io::Error::other)?;
            #[cfg(any(target_os = "linux", target_os = "android"))]
            handler.set_ptracer(Some(guard.child.id()));
            guard.handler = Some(handler);
            return Ok(guard);
        }
        if guard.child.try_wait()?.is_some() {
            return Err(io::Error::other("monitor exited"));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    Err(io::ErrorKind::TimedOut.into())
}
