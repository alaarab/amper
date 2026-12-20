//! UIKit glue for the winit Metal drawable: the scene life cycle, safe-area geometry and the
//! audio session. Touch locations are relative to the full view. Winit 0.30's inner rectangle
//! excludes the unsafe edges.
//!
//! An app built with a current iOS SDK must adopt the UIScene life cycle or UIKit refuses to
//! launch it. Winit 0.30 creates its window without a scene, so the app's Info.plist names
//! [`SCENE_DELEGATE_CLASS`] as its scene delegate in `UIApplicationSceneManifest` (as
//! `scripts/ios-app` and `amper export ios` write it), the client
//! registers that class with [`register_scene_delegate`] before UIKit starts, and
//! [`attach_window`] hands each winit window to the scene once both exist. Winit still hears
//! about backgrounding and activation through UIKit's application notifications, which a
//! scene-based app keeps posting.
//!
//! The on-screen keyboard counts as unsafe area: while it is up, [`safe_area`] grows the bottom
//! inset by the part of the window it covers, so a screen laid out in the safe rectangle moves
//! its fields above the keys.

/// The Objective-C class name of the scene delegate, as the Info.plist names it.
pub const SCENE_DELEGATE_CLASS: &str = "AmperSceneDelegate";

#[cfg(target_os = "ios")]
#[allow(unsafe_code)]
mod scene {
    use objc2::{
        MainThreadOnly, define_class, msg_send,
        rc::Retained,
        runtime::{AnyObject, NSObject},
    };
    use std::cell::RefCell;

    thread_local! {
        /// The connected window scene, once UIKit has connected it.
        static SCENE: RefCell<Option<Retained<AnyObject>>> = const { RefCell::new(None) };
        /// Winit windows created before the scene connected.
        static WAITING: RefCell<Vec<Retained<AnyObject>>> = const { RefCell::new(Vec::new()) };
    }

    define_class!(
        // SAFETY: NSObject has no subclassing requirements, and the class adds no ivars.
        #[unsafe(super(NSObject))]
        #[name = "AmperSceneDelegate"]
        #[thread_kind = MainThreadOnly]
        pub(super) struct SceneDelegate;

        impl SceneDelegate {
            // SAFETY: UIKit calls `scene:willConnectToSession:options:` on the main thread with
            // a UIWindowScene, its session and its connection options.
            #[unsafe(method(scene:willConnectToSession:options:))]
            fn will_connect(&self, scene: &AnyObject, _session: &AnyObject, _options: &AnyObject) {
                // SAFETY: `scene` is a live object UIKit passed in; retaining it keeps it alive.
                let Some(scene) = (unsafe { Retained::retain(scene as *const _ as *mut AnyObject) })
                else {
                    return;
                };
                for window in WAITING.with_borrow_mut(std::mem::take) {
                    show(&window, &scene);
                }
                SCENE.with_borrow_mut(|slot| *slot = Some(scene));
            }
        }
    );

    /// Puts `window` in `scene` and makes it the key window.
    fn show(window: &AnyObject, scene: &AnyObject) {
        // SAFETY: `window` is a UIWindow and `scene` a UIWindowScene, both on the main thread.
        unsafe {
            let _: () = msg_send![window, setWindowScene: scene];
            let _: () = msg_send![window, makeKeyAndVisible];
        }
    }

    /// Registers the class and declares it a UIWindowSceneDelegate: UIKit refuses a scene
    /// delegate class that does not conform. The protocols come from UIKit at run time.
    pub(super) fn register() {
        let class = <SceneDelegate as objc2::ClassType>::class();
        for name in [c"UISceneDelegate", c"UIWindowSceneDelegate"] {
            match objc2::runtime::AnyProtocol::get(name) {
                // SAFETY: both pointers name live runtime objects; adding a protocol the class
                // already has is a no-op.
                Some(protocol) => unsafe {
                    objc2::ffi::class_addProtocol(
                        (class as *const objc2::runtime::AnyClass).cast_mut(),
                        protocol,
                    );
                },
                None => eprintln!("amper: UIKit has no {name:?} protocol"),
            }
        }
    }

    /// Shows the UIWindow holding `view` in the scene now, or when the scene connects.
    pub(super) fn attach(view: *mut AnyObject) {
        if view.is_null() {
            return;
        }
        // SAFETY: `view` is winit's live UIView; `window` returns its UIWindow or nil.
        let window: Option<Retained<AnyObject>> = unsafe { msg_send![view, window] };
        let Some(window) = window else {
            eprintln!("amper: the winit view has no UIWindow to put in a scene");
            return;
        };
        match SCENE.with_borrow(Clone::clone) {
            Some(scene) => show(&window, &scene),
            None => WAITING.with_borrow_mut(|waiting| waiting.push(window)),
        }
    }
}

#[cfg(target_os = "ios")]
#[allow(unsafe_code)]
mod keyboard {
    use objc2::{
        Encode, Encoding, MainThreadMarker, MainThreadOnly, define_class, msg_send,
        rc::Retained,
        runtime::{AnyObject, NSObject},
        sel,
    };
    use objc2_foundation::NSString;
    use std::cell::Cell;

    thread_local! {
        /// The top of the keyboard's last end frame, in points from the top of the screen.
        static TOP: Cell<Option<f64>> = const { Cell::new(None) };
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Point {
        x: f64,
        y: f64,
    }
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Size {
        width: f64,
        height: f64,
    }
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Rect {
        origin: Point,
        size: Size,
    }
    // SAFETY: the layouts match CGPoint, CGSize and CGRect on 64-bit iOS, where CGFloat is f64.
    unsafe impl Encode for Point {
        const ENCODING: Encoding = Encoding::Struct("CGPoint", &[f64::ENCODING, f64::ENCODING]);
    }
    // SAFETY: as above.
    unsafe impl Encode for Size {
        const ENCODING: Encoding = Encoding::Struct("CGSize", &[f64::ENCODING, f64::ENCODING]);
    }
    // SAFETY: as above.
    unsafe impl Encode for Rect {
        const ENCODING: Encoding = Encoding::Struct("CGRect", &[Point::ENCODING, Size::ENCODING]);
    }

    define_class!(
        // SAFETY: NSObject has no subclassing requirements, and the class adds no ivars.
        #[unsafe(super(NSObject))]
        #[name = "AmperKeyboardObserver"]
        #[thread_kind = MainThreadOnly]
        struct Observer;

        impl Observer {
            // SAFETY: the notification center calls this on the main thread (the observer was
            // added there with no queue) with an NSNotification.
            #[unsafe(method(keyboardWillChangeFrame:))]
            fn changed(&self, note: &AnyObject) {
                let key = NSString::from_str("UIKeyboardFrameEndUserInfoKey");
                // SAFETY: userInfo is an NSDictionary or nil; the value for this key is an
                // NSValue holding a CGRect.
                unsafe {
                    let info: Option<Retained<AnyObject>> = msg_send![note, userInfo];
                    let Some(info) = info else { return };
                    let value: Option<Retained<AnyObject>> = msg_send![&*info, objectForKey: &*key];
                    let Some(value) = value else { return };
                    let frame: Rect = msg_send![&*value, CGRectValue];
                    TOP.set(Some(frame.origin.y));
                }
            }
        }
    );

    /// Starts following the keyboard's frame. Call once on the main thread.
    pub(super) fn register() {
        let Some(mtm) = MainThreadMarker::new() else {
            return;
        };
        let name = NSString::from_str("UIKeyboardWillChangeFrameNotification");
        // SAFETY: plain allocation and init of an NSObject subclass; the notification center
        // keeps a weak reference, so the observer is leaked to live as long as the app.
        unsafe {
            let observer: Retained<Observer> = msg_send![Observer::alloc(mtm), init];
            let center: Retained<AnyObject> =
                msg_send![objc2::class!(NSNotificationCenter), defaultCenter];
            let _: () = msg_send![&*center, addObserver: &*observer,
                selector: sel!(keyboardWillChangeFrame:), name: &*name,
                object: std::ptr::null::<AnyObject>()];
            std::mem::forget(observer);
        }
    }

    /// How many points of a window `height` points tall the keyboard covers.
    pub(super) fn covered(height: f64) -> f32 {
        TOP.get().map_or(0., |top| (height - top).clamp(0., height)) as f32
    }
}

/// Registers the scene delegate class the Info.plist names. Call it on the main thread before
/// the event loop starts; the client's `app::run` does.
#[cfg(target_os = "ios")]
pub fn register_scene_delegate() {
    scene::register();
    keyboard::register();
}

/// Puts a winit window in the app's window scene, now or as soon as UIKit connects it. The
/// client calls it for every window it creates.
#[cfg(target_os = "ios")]
pub fn attach_window(window: &winit::window::Window) {
    use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    if let Ok(handle) = window.window_handle()
        && let RawWindowHandle::UiKit(handle) = handle.as_raw()
    {
        scene::attach(handle.ui_view.as_ptr().cast());
    }
}

/// Logical insets in top, right, bottom, left order, the bottom raised to clear the on-screen
/// keyboard while it is up. Query each frame since UIKit can change an inset, or show the
/// keyboard, without resizing the window.
#[cfg(target_os = "ios")]
pub fn safe_area(window: &winit::window::Window) -> [f32; 4] {
    let (Ok(inner), Ok(outer)) = (window.inner_position(), window.outer_position()) else {
        return [0.; 4];
    };
    let scale = window.scale_factor();
    let mut area = insets(
        window.outer_size().into(),
        window.inner_size().into(),
        [
            inner.x.saturating_sub(outer.x),
            inner.y.saturating_sub(outer.y),
        ],
        scale as f32,
    );
    area[2] = area[2].max(keyboard::covered(window.outer_size().height as f64 / scale));
    area
}

/// How the game's sound shares the phone with other apps.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AudioSession {
    /// The default. Mixes with music from other apps and goes quiet with the silent switch.
    #[default]
    Ambient,
    /// Stops other apps' audio and plays with the silent switch on, for a game whose sound
    /// carries the play.
    Playback,
}

/// Sets the app's audio session category and activates it. The client calls this with
/// [`AudioSession::Ambient`] before it opens audio output; a game that wants
/// [`AudioSession::Playback`] calls it again from its init hook.
#[cfg(target_os = "ios")]
#[allow(unsafe_code)]
pub fn set_audio_session(session: AudioSession) -> Result<(), String> {
    use objc2_avf_audio::{
        AVAudioSession, AVAudioSessionCategoryAmbient, AVAudioSessionCategoryPlayback,
    };
    // SAFETY: the shared session and the category constants are process-wide UIKit
    // objects that live as long as the app; the calls take no other arguments.
    unsafe {
        let category = match session {
            AudioSession::Ambient => AVAudioSessionCategoryAmbient,
            AudioSession::Playback => AVAudioSessionCategoryPlayback,
        }
        .ok_or("this iOS has no such audio session category")?;
        let shared = AVAudioSession::sharedInstance();
        shared
            .setCategory_error(category)
            .and_then(|()| shared.setActive_error(true))
            .map_err(|error| error.localizedDescription().to_string())
    }
}

fn insets(full: [u32; 2], safe: [u32; 2], offset: [i32; 2], scale: f32) -> [f32; 4] {
    let axis = |i: usize| {
        let gap = full[i].saturating_sub(safe[i]);
        let start = (offset[i].max(0) as u32).min(gap);
        (start as f32 / scale, (gap - start) as f32 / scale)
    };
    let (left, right) = axis(0);
    let (top, bottom) = axis(1);
    [top, right, bottom, left]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn portrait_and_rotated_insets_are_in_points() {
        assert_eq!(
            insets([1170, 2532], [1170, 2289], [0, 141], 3.),
            [47., 0., 34., 0.]
        );
        assert_eq!(
            insets([1688, 780], [1500, 738], [94, 0], 2.),
            [0., 47., 21., 47.]
        );
    }

    #[test]
    fn stale_bounds_during_rotation_cannot_underflow() {
        assert_eq!(
            insets([100, 200], [101, 180], [-1, 30], 2.),
            [10., 0., 0., 0.]
        );
    }
}
