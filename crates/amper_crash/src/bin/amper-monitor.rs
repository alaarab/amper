fn main() {
    #[cfg(any(
        target_os = "linux",
        target_os = "android",
        target_os = "macos",
        target_os = "windows"
    ))]
    {
        let mut args = std::env::args_os().skip(1);
        let socket = args.next().expect("socket");
        amper_crash::native::monitor(socket.as_ref(), args.next().expect("dump path").into())
            .expect("monitor failed");
    }
}
