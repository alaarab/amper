//! NativeActivity library for the desktop hello_window example.

#[cfg(target_os = "android")]
#[path = "../hello_window.rs"]
mod hello_window;

#[cfg(target_os = "android")]
#[expect(
    unsafe_code,
    reason = "NativeActivity glue requires this exact exported symbol"
)]
#[unsafe(no_mangle)]
pub fn android_main(activity: amper_client::app::AndroidApp) {
    if let Err(error) = hello_window::run_android(activity) {
        eprintln!("Hello, Amper: {error}");
    }
}
