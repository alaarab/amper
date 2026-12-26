//! NativeActivity assets and safe-area insets.

use std::{
    fs,
    io::{self, Read, Write},
    path::{Component, Path, PathBuf},
    sync::{Arc, Mutex},
};

#[cfg(target_os = "android")]
fn open_asset(
    app: &android_activity::AndroidApp,
    path: &str,
) -> io::Result<android_activity::ndk::asset::Asset> {
    let name = std::ffi::CString::new(path)?;
    app.asset_manager()
        .open(&name)
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, path.to_owned()))
}

/// Read a file relative to the exported asset directory, e.g. `models/tree.zpak`.
#[cfg(target_os = "android")]
pub fn read_asset(app: &android_activity::AndroidApp, path: &str) -> io::Result<Vec<u8>> {
    let mut asset = open_asset(app, path)?;
    let mut bytes = vec![0; asset.length()];
    asset.read_exact(&mut bytes)?;
    Ok(bytes)
}

/// Copies a packaged file to the app's private storage, once for each installed version, and
/// returns where it is. The first call after an install or update copies, and deletes the copies
/// of the version before. Later calls only look. The files are not part of the user's backup.
///
/// Threads and processes of the app may call it at the same time.
///
/// # Errors
///
/// Fails for a file that is not packaged, a path that leaves the asset directory, and when the
/// storage is full. An unfinished copy is deleted, and the next call starts again.
#[cfg(target_os = "android")]
pub fn unpack_asset(app: &android_activity::AndroidApp, path: &str) -> io::Result<PathBuf> {
    let files = app
        .internal_data_path()
        .ok_or_else(|| io::Error::other("the app has no private storage"))?;
    // What `Context.getNoBackupFilesDir` names.
    let dir = files.with_file_name("no_backup").join("amper-assets");
    let installed = package::installed(app).map_err(|error| io::Error::other(error.to_string()))?;
    copy_or_again(|| {
        let mut asset = open_asset(app, path)?;
        let len = asset.length() as u64;
        copy_once(&dir, installed, path, len, &mut asset)
    })
}

/// A process that was suspended for long can find its unfinished copy deleted by another one. Then
/// it copies once more, or finds that the other one is done.
fn copy_or_again(mut copy: impl FnMut() -> io::Result<PathBuf>) -> io::Result<PathBuf> {
    match copy() {
        Err(error) if error.kind() == io::ErrorKind::NotFound => copy(),
        done => done,
    }
}

/// Where this process writes a file before it gets its name, apart from the finished ones, which
/// can have any name.
fn part_of(dir: &Path) -> PathBuf {
    dir.join("copying").join(std::process::id().to_string())
}

/// A copy that nothing was written to for this long belongs to a process that is gone.
const ABANDONED: std::time::Duration = std::time::Duration::from_secs(600);

fn abandoned(file: &fs::DirEntry) -> bool {
    file.metadata()
        .and_then(|file| file.modified())
        // wall-clock: the age of a file on disk
        .is_ok_and(|written| written.elapsed().is_ok_and(|age| age > ABANDONED))
}

/// Copies `source` to `dir/version/path` unless it is there, and deletes older versions.
fn copy_once(
    dir: &Path,
    version: i64,
    path: &str,
    len: u64,
    source: &mut impl Read,
) -> io::Result<PathBuf> {
    // The threads of a process share one unfinished file.
    static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());
    let _one = ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);

    let inside = Path::new(path)
        .components()
        .all(|part| matches!(part, Component::Normal(_)));
    if !inside || path.is_empty() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, path.to_owned()));
    }
    // First, so that an update finds the room its copies take.
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        let name = entry.file_name();
        // Only names as this function writes them. "001" is somebody else's.
        let older = name.to_str().is_some_and(|name| {
            let number = name.parse::<i64>();
            number.is_ok_and(|number| number < version && number.to_string() == name)
        });
        if older {
            // A version that stays costs storage, not the game.
            let _ = fs::remove_dir_all(entry.path());
        }
    }
    let part = part_of(dir);
    let parts = part.parent().expect("inside dir");
    for entry in fs::read_dir(parts).into_iter().flatten().flatten() {
        if abandoned(&entry) {
            let _ = fs::remove_file(entry.path());
        }
    }
    let copy = dir.join(version.to_string()).join(path);
    if fs::metadata(&copy).is_ok_and(|file| file.is_file() && file.len() == len) {
        return Ok(copy);
    }
    fs::create_dir_all(parts)?;
    fs::create_dir_all(copy.parent().expect("inside dir"))?;
    // The name appears only once every byte is stored, so a copy that was cut off is never read.
    let copied = write_all(&part, len, source).and_then(|()| fs::rename(&part, &copy));
    if let Err(error) = copied {
        let _ = fs::remove_file(&part);
        return Err(error);
    }
    Ok(copy)
}

fn write_all(path: &Path, len: u64, source: &mut impl Read) -> io::Result<()> {
    let mut file = fs::File::create(path)?;
    let mut piece = vec![0; 256 * 1024];
    let mut left = len;
    while left > 0 {
        let next = piece.len().min(usize::try_from(left).unwrap_or(usize::MAX));
        source.read_exact(&mut piece[..next])?;
        file.write_all(&piece[..next])?;
        left -= next as u64;
    }
    file.sync_all()
}

#[cfg(target_os = "android")]
mod package {
    use android_activity::AndroidApp;
    use jni::{errors::Result, jni_sig, jni_str, objects::JObject, refs::Global};

    /// When this version of the app was installed. Unlike the version code it also changes when a
    /// developer installs a new build under the same number.
    #[allow(unsafe_code)]
    pub(super) fn installed(app: &AndroidApp) -> Result<i64> {
        // SAFETY: AndroidApp owns the VM handle and global Activity reference
        // throughout this callback. Neither JNI reference escapes the local frame.
        let vm = unsafe { jni::JavaVM::from_raw(app.vm_as_ptr().cast()) };
        vm.attach_current_thread(|env| -> Result<i64> {
            let raw = app.activity_as_ptr() as jni::sys::jobject;
            let activity = unsafe { env.as_cast_raw::<Global<JObject>>(&raw)? };
            let name = env
                .call_method(
                    activity.as_ref(),
                    jni_str!("getPackageName"),
                    jni_sig!("()Ljava/lang/String;"),
                    &[],
                )?
                .l()?;
            let manager = env
                .call_method(
                    activity.as_ref(),
                    jni_str!("getPackageManager"),
                    jni_sig!("()Landroid/content/pm/PackageManager;"),
                    &[],
                )?
                .l()?;
            let info = env
                .call_method(
                    &manager,
                    jni_str!("getPackageInfo"),
                    jni_sig!("(Ljava/lang/String;I)Landroid/content/pm/PackageInfo;"),
                    &[jni::JValue::Object(&name), jni::JValue::Int(0)],
                )?
                .l()?;
            env.get_field(&info, jni_str!("lastUpdateTime"), jni_sig!("J"))?
                .j()
        })
    }
}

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

#[cfg(test)]
mod copy_tests {
    use super::*;

    struct Dir(PathBuf);

    impl Dir {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("amper-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            Self(dir)
        }

        fn files(&self) -> Vec<PathBuf> {
            fn walk(dir: &Path, files: &mut Vec<PathBuf>) {
                for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
                    if entry.path().is_dir() {
                        walk(&entry.path(), files);
                    } else {
                        files.push(entry.path());
                    }
                }
            }
            let mut files = Vec::new();
            walk(&self.0, &mut files);
            files
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    const PATH: &str = "models/tree.zpak";

    #[test]
    fn a_packaged_file_is_copied_once_for_each_version() {
        let dir = Dir::new("copy-once");
        // More than one piece.
        let first = vec![3u8; 700_000];
        let len = first.len() as u64;
        let copy = copy_once(&dir.0, 1, PATH, len, &mut first.as_slice()).unwrap();
        assert!(copy.ends_with(PATH), "{}", copy.display());
        assert!(fs::read(&copy).unwrap() == first);
        // The second call reads nothing from the package.
        let again = copy_once(&dir.0, 1, PATH, len, &mut io::empty()).unwrap();
        assert_eq!(again, copy);
        let other = copy_once(&dir.0, 1, "map.zpak", 2, &mut &[1u8, 2][..]).unwrap();
        assert_eq!(dir.files().len(), 2, "one file does not push out another");

        // An update can hold a file of the same length. It takes the place of the old copies.
        let second = vec![4u8; first.len()];
        let new = copy_once(&dir.0, 2, PATH, len, &mut second.as_slice()).unwrap();
        assert!(fs::read(&new).unwrap() == second);
        assert_eq!(dir.files(), [new]);
        assert!(!copy.exists() && !other.exists());
    }

    #[test]
    fn a_copy_that_was_cut_off_is_made_again() {
        let dir = Dir::new("copy-cut-off");
        let bytes = [7u8; 100];
        // The package ends early, as when reading it fails.
        assert!(copy_once(&dir.0, 1, PATH, 100, &mut &bytes[..60]).is_err());
        assert!(dir.files().is_empty(), "{:?}", dir.files());
        // The app was killed while it copied, and later gets the same process number.
        fs::write(part_of(&dir.0), [7; 200]).unwrap();
        let copy = copy_once(&dir.0, 1, PATH, 100, &mut &bytes[..]).unwrap();
        assert_eq!(fs::read(&copy).unwrap(), bytes);
        assert_eq!(dir.files(), [copy]);
    }

    #[test]
    fn a_copy_of_another_process_stays_until_it_is_abandoned() {
        let dir = Dir::new("copy-other-process");
        let theirs = dir.0.join("copying").join("other");
        fs::create_dir_all(theirs.parent().unwrap()).unwrap();
        fs::write(&theirs, "half").unwrap();
        let first = copy_once(&dir.0, 1, PATH, 1, &mut &[1u8][..]).unwrap();
        assert!(theirs.exists(), "still being written");

        let file = fs::File::options().write(true).open(&theirs).unwrap();
        file.set_modified(std::time::UNIX_EPOCH).unwrap();
        drop(file);
        let second = copy_once(&dir.0, 1, "map.zpak", 1, &mut &[2u8][..]).unwrap();
        assert!(!theirs.exists() && first.exists() && second.exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_copy_that_another_process_deleted_is_made_once_more() {
        /// Deletes the unfinished copy while it is written, so often.
        struct Suspended<'a>(&'a Dir, &'a mut usize);
        impl Read for Suspended<'_> {
            fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
                if *self.1 > 0 {
                    *self.1 -= 1;
                    fs::remove_file(part_of(&self.0.0))?;
                }
                bytes.fill(5);
                Ok(bytes.len())
            }
        }
        let dir = Dir::new("copy-deleted");
        for (mut deleted, works) in [(1, true), (2, false)] {
            let _ = fs::remove_dir_all(&dir.0);
            let copy =
                copy_or_again(|| copy_once(&dir.0, 1, PATH, 4, &mut Suspended(&dir, &mut deleted)));
            assert_eq!(copy.is_ok(), works);
            assert_eq!(dir.files().len(), usize::from(works));
        }
    }

    #[test]
    fn only_older_versions_are_deleted() {
        let dir = Dir::new("copy-versions");
        for name in ["1", "3", "001", "+1", "downloads"] {
            fs::create_dir_all(dir.0.join(name)).unwrap();
            fs::write(dir.0.join(name).join("file"), name).unwrap();
        }
        copy_once(&dir.0, 2, PATH, 1, &mut &[1u8][..]).unwrap();
        assert!(!dir.0.join("1").exists());
        for name in ["3", "001", "+1", "downloads"] {
            assert!(dir.0.join(name).join("file").exists(), "{name}");
        }
    }

    #[test]
    fn packaged_names_cannot_meet_an_unfinished_copy() {
        let dir = Dir::new("copy-names");
        let named = format!("{PATH}.part");
        let first = copy_once(&dir.0, 1, &named, 1, &mut &[1u8][..]).unwrap();
        let second = copy_once(&dir.0, 1, PATH, 1, &mut &[2u8][..]).unwrap();
        assert_eq!(fs::read(first).unwrap(), [1]);
        assert_eq!(fs::read(second).unwrap(), [2]);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_full_disk_is_an_error_and_leaves_nothing() {
        let dir = Dir::new("copy-full");
        let part = part_of(&dir.0);
        fs::create_dir_all(part.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink("/dev/full", &part).unwrap();
        let error = copy_once(&dir.0, 1, PATH, 4, &mut &[1u8; 4][..]).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::StorageFull);
        assert!(dir.files().is_empty());
        assert!(copy_once(&dir.0, 1, PATH, 4, &mut &[1u8; 4][..]).is_ok());
    }

    #[test]
    fn a_path_cannot_leave_the_directory() {
        let dir = Dir::new("copy-outside");
        for path in ["", "../secret", "/etc/hosts", "models/../../secret"] {
            let error = copy_once(&dir.0, 1, path, 1, &mut &[1u8][..]).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidInput, "{path}");
        }
        assert!(dir.files().is_empty());
    }
}
