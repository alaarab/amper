//! NativeActivity assets and safe-area insets.

#[cfg(target_os = "android")]
use std::{
    ffi::CString,
    io::{self, Read},
};

/// Read a file relative to the exported asset directory, e.g. `models/tree.zpak`.
#[cfg(target_os = "android")]
pub fn read_asset(app: &android_activity::AndroidApp, path: &str) -> io::Result<Vec<u8>> {
    let name = CString::new(path)?;
    let mut asset = app
        .asset_manager()
        .open(&name)
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, path.to_owned()))?;
    let mut bytes = vec![0; asset.length()];
    asset.read_exact(&mut bytes)?;
    Ok(bytes)
}

use std::sync::{Arc, Mutex};

#[derive(Default)]
struct Sample {
    insets: Insets,
    pending: bool,
}

/// Owned by one NativeActivity. An old UI callback cannot update its replacement.
#[derive(Default)]
pub struct InsetsCache(Arc<Mutex<Sample>>);

/// System bars and display cutout, in physical top, right, bottom, left order.
pub type Insets = ([i32; 4], [i32; 4]);

/// Deliver an attached decor view's insets on the Java main thread.
pub trait WindowInsets {
    /// Ask for the decor view's insets and call `complete` with them, or `None` when they aren't available.
    fn request_insets(&self, complete: impl FnOnce(Option<Insets>) + Send + 'static);
}

impl InsetsCache {
    /// Keep the previous sample while a request is pending or the decor view is detached.
    pub fn safe_area(&self, app: &impl WindowInsets, scale: f32) -> [f32; 4] {
        let pending = std::mem::replace(&mut self.0.lock().unwrap().pending, true);
        if !pending {
            let cache = Arc::clone(&self.0);
            app.request_insets(move |result| {
                let mut state = cache.lock().unwrap();
                if let Some(insets) = result {
                    state.insets = insets;
                }
                state.pending = false;
            });
        }
        let (bars, cutout) = self.0.lock().unwrap().insets;
        std::array::from_fn(|i| bars[i].max(cutout[i]).max(0) as f32 / scale)
    }
}

/// Whether the phone is hot or in battery saver. False when Android does not say.
#[cfg(target_os = "android")]
pub fn spare_power(app: &android_activity::AndroidApp) -> bool {
    power::read(app).unwrap_or(false)
}

#[cfg(target_os = "android")]
mod power {
    use android_activity::AndroidApp;
    use jni::{errors::Result, jni_sig, jni_str, objects::JObject, refs::Global};

    /// `PowerManager.THERMAL_STATUS_SEVERE`: the system already slows apps down.
    const SEVERE: i32 = 3;

    #[allow(unsafe_code)]
    pub(super) fn read(app: &AndroidApp) -> Result<bool> {
        // SAFETY: AndroidApp owns the VM handle and global Activity reference
        // throughout this callback. Neither JNI reference escapes the local frame.
        let vm = unsafe { jni::JavaVM::from_raw(app.vm_as_ptr().cast()) };
        vm.attach_current_thread(|env| -> Result<bool> {
            let raw = app.activity_as_ptr() as jni::sys::jobject;
            let activity = unsafe { env.as_cast_raw::<Global<JObject>>(&raw)? };
            let name = env.new_string("power")?;
            let manager = env
                .call_method(
                    activity.as_ref(),
                    jni_str!("getSystemService"),
                    jni_sig!("(Ljava/lang/String;)Ljava/lang/Object;"),
                    &[jni::JValue::Object(&name)],
                )?
                .l()?;
            if manager.is_null() {
                return Ok(false);
            }
            let saver = env
                .call_method(&manager, jni_str!("isPowerSaveMode"), jni_sig!("()Z"), &[])?
                .z()?;
            if saver || AndroidApp::sdk_version() < 29 {
                return Ok(saver);
            }
            let heat = env
                .call_method(
                    &manager,
                    jni_str!("getCurrentThermalStatus"),
                    jni_sig!("()I"),
                    &[],
                )?
                .i()?;
            Ok(heat >= SEVERE)
        })
    }
}

#[cfg(target_os = "android")]
mod window {
    use super::{Insets, WindowInsets};
    use android_activity::AndroidApp;
    use jni::{errors::Result, jni_sig, jni_str, objects::JObject, refs::Global};

    impl WindowInsets for AndroidApp {
        fn request_insets(&self, complete: impl FnOnce(Option<Insets>) + Send + 'static) {
            let activity = self.clone();
            self.run_on_java_main_thread(Box::new(move || {
                complete(read(&activity).ok().flatten())
            }));
        }
    }

    #[allow(unsafe_code)]
    fn read(app: &AndroidApp) -> Result<Option<Insets>> {
        let sdk = AndroidApp::sdk_version();
        if sdk < 23 {
            return Ok(None);
        }
        // SAFETY: AndroidApp owns the VM handle and global Activity reference
        // throughout this callback. Neither JNI reference escapes the local frame.
        let vm = unsafe { jni::JavaVM::from_raw(app.vm_as_ptr().cast()) };
        vm.attach_current_thread(|env| -> Result<_> {
            let raw = app.activity_as_ptr() as jni::sys::jobject;
            let activity = unsafe { env.as_cast_raw::<Global<JObject>>(&raw)? };
            let window = env
                .call_method(
                    activity.as_ref(),
                    jni_str!("getWindow"),
                    jni_sig!("()Landroid/view/Window;"),
                    &[],
                )?
                .l()?;
            let decor = env
                .call_method(
                    &window,
                    jni_str!("getDecorView"),
                    jni_sig!("()Landroid/view/View;"),
                    &[],
                )?
                .l()?;
            let root = env
                .call_method(
                    &decor,
                    jni_str!("getRootWindowInsets"),
                    jni_sig!("()Landroid/view/WindowInsets;"),
                    &[],
                )?
                .l()?;
            if root.is_null() {
                return Ok(None);
            }
            macro_rules! edges {
                ($obj:expr, $($name:literal),*) => {
                    [$(env.call_method(&$obj, jni_str!($name), jni_sig!("()I"), &[])?.i()?),*]
                };
            }
            let bars = if sdk >= 30 {
                let mask = env
                    .call_static_method(
                        jni_str!("android/view/WindowInsets$Type"),
                        jni_str!("systemBars"),
                        jni_sig!("()I"),
                        &[],
                    )?
                    .i()?;
                let insets = env
                    .call_method(
                        &root,
                        jni_str!("getInsets"),
                        jni_sig!("(I)Landroid/graphics/Insets;"),
                        &[jni::JValue::Int(mask)],
                    )?
                    .l()?;
                [
                    env.get_field(&insets, jni_str!("top"), jni_sig!("I"))?
                        .i()?,
                    env.get_field(&insets, jni_str!("right"), jni_sig!("I"))?
                        .i()?,
                    env.get_field(&insets, jni_str!("bottom"), jni_sig!("I"))?
                        .i()?,
                    env.get_field(&insets, jni_str!("left"), jni_sig!("I"))?
                        .i()?,
                ]
            } else {
                edges!(
                    root,
                    "getSystemWindowInsetTop",
                    "getSystemWindowInsetRight",
                    "getSystemWindowInsetBottom",
                    "getSystemWindowInsetLeft"
                )
            };
            let mut cutout = [0; 4];
            if sdk >= 28 {
                let display = env
                    .call_method(
                        &root,
                        jni_str!("getDisplayCutout"),
                        jni_sig!("()Landroid/view/DisplayCutout;"),
                        &[],
                    )?
                    .l()?;
                if !display.is_null() {
                    cutout = edges!(
                        display,
                        "getSafeInsetTop",
                        "getSafeInsetRight",
                        "getSafeInsetBottom",
                        "getSafeInsetLeft"
                    );
                }
            }
            Ok(Some((bars, cutout)))
        })
    }
}
#[test]
fn android_window_insets_rotate_and_scale() {
    struct Window(Option<Insets>);
    impl WindowInsets for Window {
        fn request_insets(&self, complete: impl FnOnce(Option<Insets>) + Send + 'static) {
            complete(self.0);
        }
    }
    let cache = InsetsCache::default();
    let portrait = Window(Some(([48, 0, 96, 0], [72, 0, 0, 0])));
    let landscape = Window(Some(([0, 90, 12, 0], [0, 0, 0, 72])));
    assert_eq!(cache.safe_area(&portrait, 3.), [24., 0., 32., 0.]);
    assert_eq!(cache.safe_area(&Window(None), 3.), [24., 0., 32., 0.]);
    assert_eq!(cache.safe_area(&landscape, 3.), [0., 30., 4., 24.]);
    assert_eq!(InsetsCache::default().safe_area(&Window(None), 3.), [0.; 4]);
}

#[test]
fn android_window_waits_for_one_ui_callback_without_blocking() {
    type Reply = Box<dyn FnOnce(Option<Insets>) + Send>;
    struct MainThread(std::cell::Cell<Option<Reply>>);
    impl WindowInsets for MainThread {
        fn request_insets(&self, complete: impl FnOnce(Option<Insets>) + Send + 'static) {
            assert!(self.0.replace(Some(Box::new(complete))).is_none());
        }
    }
    let ui = MainThread(Default::default());
    let cache = InsetsCache::default();
    assert_eq!(cache.safe_area(&ui, 2.), [0.; 4]);
    assert_eq!(cache.safe_area(&ui, 2.), [0.; 4]);
    ui.0.take().unwrap()(Some(([0, 0, 48, 0], [30, 0, 0, 0])));
    assert_eq!(cache.safe_area(&ui, 2.), [15., 0., 24., 0.]);
    let old = ui.0.take().unwrap();
    let replacement = InsetsCache::default();
    assert_eq!(replacement.safe_area(&ui, 2.), [0.; 4]);
    old(Some(([0, 0, 90, 0], [0; 4])));
    assert_eq!(replacement.safe_area(&ui, 2.), [0.; 4]);
}
