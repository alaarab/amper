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
        /// The connected window scene and the winit windows, both on the main thread.
        static STAGE: RefCell<super::Stage<Retained<AnyObject>>> = RefCell::default();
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
                // Showing a window calls back into winit, so nothing stays borrowed.
                for window in STAGE.with_borrow_mut(|stage| stage.connected(scene.clone())) {
                    show(&window, &scene);
                }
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
        if std::env::var("AMPER_IOS_ORIENTATION").as_deref() == Ok("landscape") {
            request_landscape(scene);
        }
    }

    /// Asks the scene to turn to landscape, for a simulator run that checks the rotated
    /// layout. Needs iOS 16; earlier systems keep the launch orientation.
    fn request_landscape(scene: &AnyObject) {
        let Some(class) = objc2::runtime::AnyClass::get(c"UIWindowSceneGeometryPreferencesIOS")
        else {
            return;
        };
        // UIInterfaceOrientationMaskLandscape: landscape left and landscape right.
        const LANDSCAPE: usize = (1 << 3) | (1 << 4);
        // SAFETY: plain alloc and init of a UIKit value class on the main thread; a nil error
        // handler is allowed.
        unsafe {
            let prefs: objc2::rc::Allocated<AnyObject> = msg_send![class, alloc];
            let prefs: Retained<AnyObject> =
                msg_send![prefs, initWithInterfaceOrientations: LANDSCAPE];
            let _: () = msg_send![scene, requestGeometryUpdateWithPreferences: &*prefs,
                errorHandler: std::ptr::null::<AnyObject>()];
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
    pub(super) fn attach(view: *mut AnyObject, intro: bool) {
        if view.is_null() {
            return;
        }
        // SAFETY: `view` is winit's live UIView; `window` returns its UIWindow or nil.
        let window: Option<Retained<AnyObject>> = unsafe { msg_send![view, window] };
        let Some(window) = window else {
            eprintln!("amper: the winit view has no UIWindow to put in a scene");
            return;
        };
        if intro {
            // SAFETY: UIKit owns the live window and view, and the autoreleased UIColor
            // stays live throughout this main-thread call. A view's background colour also
            // sets its backing layer's, so the layer needs no CGColor of its own.
            unsafe {
                let color: *mut AnyObject = msg_send![objc2::class!(UIColor),
                colorWithRed: 18.0_f64 / 255.0, green: 15.0_f64 / 255.0,
                blue: 14.0_f64 / 255.0, alpha: 1.0_f64];
                let _: () = msg_send![&*window, setBackgroundColor: color];
                let _: () = msg_send![view, setBackgroundColor: color];
            }
        }
        if let Some(scene) = STAGE.with_borrow_mut(|stage| stage.created(window.clone())) {
            show(&window, &scene);
        }
    }
}

/// The window scene and the windows that belong in it, whichever comes first.
#[cfg(any(target_os = "ios", test))]
struct Stage<T> {
    scene: Option<T>,
    windows: Vec<T>,
}

#[cfg(any(target_os = "ios", test))]
impl<T> Default for Stage<T> {
    fn default() -> Self {
        Self {
            scene: None,
            windows: Vec::new(),
        }
    }
}

#[cfg(any(target_os = "ios", test))]
impl<T: Clone> Stage<T> {
    /// UIKit connected `scene`. Returns the windows to show in it: all, since it can drop the
    /// scene of an app in the background and connect another when the player comes back.
    fn connected(&mut self, scene: T) -> Vec<T> {
        self.scene = Some(scene);
        self.windows.clone()
    }

    /// The app made `window`. Returns the scene to show it in, if one is connected.
    fn created(&mut self, window: T) -> Option<T> {
        self.windows.push(window);
        self.scene.clone()
    }
}

/// CoreGraphics and UIKit geometry structs, for messages that pass them by value.
#[cfg(target_os = "ios")]
#[allow(unsafe_code)]
mod geom {
    use objc2::{Encode, Encoding};

    #[repr(C)]
    #[derive(Clone, Copy, Debug, PartialEq)]
    pub(super) struct Point {
        pub x: f64,
        pub y: f64,
    }
    #[repr(C)]
    #[derive(Clone, Copy, Debug, PartialEq)]
    pub(super) struct Size {
        pub width: f64,
        pub height: f64,
    }
    #[repr(C)]
    #[derive(Clone, Copy, Debug, PartialEq)]
    pub(super) struct Rect {
        pub origin: Point,
        pub size: Size,
    }
    #[repr(C)]
    #[derive(Clone, Copy, Debug, PartialEq)]
    pub(super) struct Insets {
        pub top: f64,
        pub left: f64,
        pub bottom: f64,
        pub right: f64,
    }
    // SAFETY: the layouts match CGPoint, CGSize, CGRect and UIEdgeInsets on 64-bit iOS, where
    // CGFloat is f64.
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
    // SAFETY: as above.
    unsafe impl Encode for Insets {
        const ENCODING: Encoding = Encoding::Struct(
            "UIEdgeInsets",
            &[f64::ENCODING, f64::ENCODING, f64::ENCODING, f64::ENCODING],
        );
    }
}

/// The Metal layers under winit's view. The renderer draws into a `CAMetalLayer` that the
/// graphics backend adds as a sublayer of the view's own layer.
#[cfg(target_os = "ios")]
#[allow(unsafe_code)]
mod layers {
    use super::geom::{Insets, Rect, Size};
    use objc2::{
        msg_send,
        rc::Retained,
        runtime::{AnyClass, AnyObject},
    };
    use std::fmt::Write as _;

    /// The UIView winit draws in.
    pub(super) fn view(window: &winit::window::Window) -> Option<Retained<AnyObject>> {
        use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
        let handle = window.window_handle().ok()?;
        let RawWindowHandle::UiKit(handle) = handle.as_raw() else {
            return None;
        };
        let view: *mut AnyObject = handle.ui_view.as_ptr().cast();
        // SAFETY: the handle names winit's live UIView; retaining it keeps it alive.
        unsafe { Retained::retain(view) }
    }

    /// The view's sublayers, oldest first.
    fn sublayers(layer: &AnyObject) -> Vec<Retained<AnyObject>> {
        // SAFETY: `sublayers` is an NSArray of CALayer or nil, read on the main thread.
        unsafe {
            let list: Option<Retained<AnyObject>> = msg_send![layer, sublayers];
            let Some(list) = list else { return Vec::new() };
            let count: usize = msg_send![&*list, count];
            (0..count)
                .map(|i| msg_send![&*list, objectAtIndex: i])
                .collect()
        }
    }

    fn is_metal(layer: &AnyObject) -> bool {
        let Some(class) = AnyClass::get(c"CAMetalLayer") else {
            return false;
        };
        // SAFETY: isKindOfClass: takes any class.
        unsafe { msg_send![layer, isKindOfClass: class] }
    }

    fn rect(r: Rect) -> String {
        format!(
            "{}x{}@{},{}",
            r.size.width, r.size.height, r.origin.x, r.origin.y
        )
    }

    /// Keeps one Metal layer under `view`, filling the view. The graphics backend adds a new
    /// `CAMetalLayer` sublayer for every surface it creates and never removes it, so a surface
    /// made again would leave the old layer, holding its last frame, behind the new one.
    /// The newest layer is the live one; the others go. Its frame is set to the view's
    /// bounds without the implicit animation Core Animation adds to a frame change.
    pub(super) fn fit(view: &AnyObject) {
        // SAFETY: Core Animation and UIKit calls on live objects, on the main thread.
        unsafe {
            let root: Retained<AnyObject> = msg_send![view, layer];
            let mut metal: Vec<_> = sublayers(&root)
                .into_iter()
                .filter(|layer| is_metal(layer))
                .collect();
            let Some(live) = metal.pop() else { return };
            let transaction = AnyClass::get(c"CATransaction");
            if let Some(class) = transaction {
                let _: () = msg_send![class, begin];
                let _: () = msg_send![class, setDisableActions: true];
            }
            for stale in metal {
                let _: () = msg_send![&*stale, removeFromSuperlayer];
            }
            let bounds: Rect = msg_send![&*root, bounds];
            let frame: Rect = msg_send![&*live, frame];
            if frame != bounds {
                let _: () = msg_send![&*live, setFrame: bounds];
            }
            let scale: f64 = msg_send![&*root, contentsScale];
            let live_scale: f64 = msg_send![&*live, contentsScale];
            if scale != live_scale {
                let _: () = msg_send![&*live, setContentsScale: scale];
            }
            if let Some(class) = transaction {
                let _: () = msg_send![class, commit];
            }
        }
    }

    /// The view's safe area insets in points, as UIKit has them now.
    pub(super) fn safe_insets(view: &AnyObject) -> Insets {
        // SAFETY: a UIView getter on a live view, on the main thread.
        unsafe { msg_send![view, safeAreaInsets] }
    }

    /// The view's size in points.
    pub(super) fn size(view: &AnyObject) -> [f64; 2] {
        // SAFETY: a UIView getter on a live view, on the main thread.
        let bounds: Rect = unsafe { msg_send![view, bounds] };
        [bounds.size.width, bounds.size.height]
    }

    /// Whether this is an iPhone and not an iPad.
    pub(super) fn is_phone() -> bool {
        // SAFETY: the device is a process-wide UIKit object; UIUserInterfaceIdiomPhone is 0.
        unsafe {
            let device: Option<Retained<AnyObject>> =
                msg_send![objc2::class!(UIDevice), currentDevice];
            device.is_some_and(|device| {
                let idiom: isize = msg_send![&*device, userInterfaceIdiom];
                idiom == 0
            })
        }
    }

    /// One line describing the window, view and layer geometry, in points.
    pub(super) fn describe(view: &AnyObject) -> String {
        let mut out = String::new();
        // SAFETY: plain UIKit and Core Animation getters on live objects, on the main thread.
        unsafe {
            let window: Option<Retained<AnyObject>> = msg_send![view, window];
            if let Some(window) = &window {
                let frame: Rect = msg_send![&**window, frame];
                let _ = write!(out, "window {}", rect(frame));
                let screen: Retained<AnyObject> = msg_send![&**window, screen];
                let bounds: Rect = msg_send![&*screen, bounds];
                let _ = write!(out, " screen {}", rect(bounds));
            }
            let bounds: Rect = msg_send![view, bounds];
            let insets: Insets = msg_send![view, safeAreaInsets];
            let _ = write!(
                out,
                " view {} safe t{} l{} b{} r{}",
                rect(bounds),
                insets.top,
                insets.left,
                insets.bottom,
                insets.right
            );
            let root: Retained<AnyObject> = msg_send![view, layer];
            let root_bounds: Rect = msg_send![&*root, bounds];
            let _ = write!(out, " layer {}", rect(root_bounds));
            for (i, sub) in sublayers(&root).iter().enumerate() {
                let frame: Rect = msg_send![&**sub, frame];
                let _ = write!(out, " | sub{i} {}", rect(frame));
                if is_metal(sub) {
                    let drawable: Size = msg_send![&**sub, drawableSize];
                    let scale: f64 = msg_send![&**sub, contentsScale];
                    let _ = write!(
                        out,
                        " metal drawable {}x{} scale {scale}",
                        drawable.width, drawable.height
                    );
                }
                let hidden: bool = msg_send![&**sub, isHidden];
                if hidden {
                    out.push_str(" hidden");
                }
            }
        }
        out
    }
}

/// Keeps the renderer's Metal layer alone under the window's view and the same size as the
/// view. The client calls it after it creates a surface and on every resize and resume.
#[cfg(target_os = "ios")]
pub fn fit_layers(window: &winit::window::Window) {
    if let Some(view) = layers::view(window) {
        layers::fit(&view);
    }
}

/// Prints the window, view and Metal layer geometry to stderr when the `AMPER_IOS_GEOMETRY`
/// environment variable is set, for a simulator run that checks the layout. `why` names the
/// event that prompted it.
#[cfg(target_os = "ios")]
pub fn log_geometry(window: &winit::window::Window, why: &str) {
    if std::env::var_os("AMPER_IOS_GEOMETRY").is_none() {
        return;
    }
    if let Some(view) = layers::view(window) {
        let [top, right, bottom, left] = safe_area(window);
        eprintln!(
            "amper ios geometry ({why}): {} | reported safe t{top} r{right} b{bottom} l{left} \
             outer {:?} inner {:?}",
            layers::describe(&view),
            window.outer_size(),
            window.inner_size()
        );
    }
}

#[cfg(target_os = "ios")]
#[allow(unsafe_code)]
mod alert {
    use objc2::{msg_send, rc::Retained, runtime::AnyObject};
    use objc2_foundation::NSString;

    /// Shows an alert without buttons over what `view`'s window shows.
    pub(super) fn show(view: &AnyObject, title: &str, message: &str) {
        /// `UIAlertControllerStyleAlert`.
        const ALERT: isize = 1;
        // SAFETY: UIKit calls on live objects, on the main thread. Both strings outlive the call
        // that copies them, and a nil completion handler is allowed.
        unsafe {
            let window: Option<Retained<AnyObject>> = msg_send![view, window];
            let Some(window) = window else { return };
            let root: Option<Retained<AnyObject>> = msg_send![&*window, rootViewController];
            let Some(mut top) = root else { return };
            // UIKit ignores an alert from a controller that already shows another.
            loop {
                let shown: Option<Retained<AnyObject>> = msg_send![&*top, presentedViewController];
                let Some(shown) = shown else { break };
                top = shown;
            }
            let title = NSString::from_str(title);
            let message = NSString::from_str(message);
            let alert: Retained<AnyObject> = msg_send![objc2::class!(UIAlertController),
                alertControllerWithTitle: &*title, message: &*message, preferredStyle: ALERT];
            let _: () = msg_send![&*top, presentViewController: &*alert, animated: true,
                completion: std::ptr::null::<AnyObject>()];
        }
    }
}

/// Tells the player that the game stopped on `error` and has to be opened again. iOS does not let
/// an app exit, so the client shows this over the last picture. Call it on the main thread.
#[cfg(target_os = "ios")]
pub fn show_stopped(window: &winit::window::Window, error: &str) {
    if let Some(view) = layers::view(window) {
        let message = format!("Close the app and open it again.\n\n{error}");
        alert::show(&view, "The game stopped", &message);
    }
}

#[cfg(target_os = "ios")]
#[allow(unsafe_code)]
mod keyboard {
    use super::geom::{Point, Rect, Size};
    use objc2::{
        MainThreadMarker, MainThreadOnly, define_class, msg_send,
        rc::Retained,
        runtime::{AnyObject, NSObject},
        sel,
    };
    use objc2_foundation::NSString;
    use std::cell::Cell;

    thread_local! {
        static KEYBOARD: Cell<super::Keyboard> = const {
            Cell::new(super::Keyboard {
                frame: None,
                hidden: false,
            })
        };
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
                    KEYBOARD.set(super::Keyboard {
                        frame: Some([
                            frame.origin.x,
                            frame.origin.y,
                            frame.size.width,
                            frame.size.height,
                        ]),
                        ..KEYBOARD.get()
                    });
                }
            }

            // SAFETY: as above. A notice of the frame can come before or after these two.
            #[unsafe(method(keyboardWillShow:))]
            fn shown(&self, _: &AnyObject) {
                hide(false);
            }

            // SAFETY: as above.
            #[unsafe(method(keyboardWillHide:))]
            fn hidden(&self, _: &AnyObject) {
                hide(true);
            }
        }
    );

    fn hide(hidden: bool) {
        KEYBOARD.set(super::Keyboard {
            hidden,
            ..KEYBOARD.get()
        });
    }

    /// Starts following the keyboard. Call once on the main thread.
    pub(super) fn register() {
        let Some(mtm) = MainThreadMarker::new() else {
            return;
        };
        // SAFETY: plain allocation and init of an NSObject subclass; the notification center
        // keeps a weak reference, so the observer is leaked to live as long as the app.
        unsafe {
            let observer: Retained<Observer> = msg_send![Observer::alloc(mtm), init];
            let center: Retained<AnyObject> =
                msg_send![objc2::class!(NSNotificationCenter), defaultCenter];
            for (selector, name) in [
                (
                    sel!(keyboardWillChangeFrame:),
                    "UIKeyboardWillChangeFrameNotification",
                ),
                (sel!(keyboardWillShow:), "UIKeyboardWillShowNotification"),
                (sel!(keyboardWillHide:), "UIKeyboardWillHideNotification"),
            ] {
                let name = NSString::from_str(name);
                let _: () = msg_send![&*center, addObserver: &*observer,
                    selector: selector, name: &*name, object: std::ptr::null::<AnyObject>()];
            }
            std::mem::forget(observer);
        }
    }

    /// How many points at the bottom of `view` the keyboard covers.
    pub(super) fn covered(view: &AnyObject) -> f32 {
        KEYBOARD.get().covered(super::layers::size(view), |frame| {
            let [x, y, width, height] = frame;
            let frame = Rect {
                origin: Point { x, y },
                size: Size { width, height },
            };
            // SAFETY: UIKit getters on live objects, on the main thread.
            unsafe {
                let window: Option<Retained<AnyObject>> = msg_send![view, window];
                let screen: Option<Retained<AnyObject>> =
                    window.and_then(|window| msg_send![&*window, screen]);
                let Some(screen) = screen else { return [0.; 4] };
                let space: Retained<AnyObject> = msg_send![&*screen, coordinateSpace];
                let frame: Rect = msg_send![view, convertRect: frame, fromCoordinateSpace: &*space];
                [
                    frame.origin.x,
                    frame.origin.y,
                    frame.size.width,
                    frame.size.height,
                ]
            }
        })
    }
}

#[cfg(any(target_os = "ios", test))]
const RETRY: std::time::Duration = std::time::Duration::from_millis(500);
/// The longest time between two tries to get the session back.
#[cfg(any(target_os = "ios", test))]
const LONGEST_WAIT: std::time::Duration = std::time::Duration::from_secs(8);

// Session activation and a running audio unit are separate acknowledgements.
#[cfg(any(target_os = "ios", test))]
#[derive(Clone, Copy, Default)]
enum Recovery {
    #[default]
    Idle,
    Interrupted,
    /// Sound should resume, since the interruption ended or the player came back, but iOS did not give the session.
    Refused {
        /// When to ask again, once a frame has set it.
        next: Option<std::time::Instant>,
        wait: std::time::Duration,
    },
    Activated,
    Waiting {
        callbacks: u32,
        next: std::time::Instant,
        retries: u8,
    },
}

#[cfg(any(target_os = "ios", test))]
#[derive(Default)]
struct Outstanding(std::cell::Cell<Recovery>);

#[cfg(any(target_os = "ios", test))]
impl Outstanding {
    // An end without "should resume" leaves this true until the player leaves the app and comes back.
    fn interrupted(&self) -> bool {
        matches!(
            self.0.get(),
            Recovery::Interrupted | Recovery::Refused { .. }
        )
    }

    fn began(&self) {
        self.0.set(Recovery::Interrupted);
    }

    fn ended(&self, should_resume: bool, activate: impl FnOnce() -> bool) {
        if !self.interrupted() {
            return;
        }
        if !should_resume {
            self.began();
        } else if activate() {
            self.0.set(Recovery::Activated);
        } else if matches!(self.0.get(), Recovery::Interrupted) {
            self.refused();
        }
    }

    fn refused(&self) {
        self.0.set(Recovery::Refused {
            next: None,
            wait: RETRY,
        });
    }

    fn recover(&self, activate: impl FnOnce() -> bool, post: impl FnOnce()) {
        match self.0.get() {
            Recovery::Interrupted | Recovery::Refused { .. } => {
                if activate() {
                    self.0.set(Recovery::Activated);
                    post();
                } else {
                    // A call can still hold the session, and iOS may not say when it ends.
                    self.refused();
                }
            }
            // A new foreground transition gives a stalled unit another chance.
            Recovery::Waiting {
                callbacks, next, ..
            } => {
                self.0.set(Recovery::Waiting {
                    callbacks,
                    next,
                    retries: 0,
                });
            }
            _ => {}
        }
    }

    fn poll(&self, callbacks: u32, now: std::time::Instant, retry: impl FnOnce()) {
        match self.0.get() {
            Recovery::Refused { next: None, wait } => {
                self.0.set(Recovery::Refused {
                    next: Some(now + wait),
                    wait,
                });
            }
            Recovery::Refused {
                next: Some(next),
                wait,
            } if now >= next => {
                let wait = (wait * 2).min(LONGEST_WAIT);
                self.0.set(Recovery::Refused {
                    next: Some(now + wait),
                    wait,
                });
                retry();
            }
            Recovery::Activated => {
                self.0.set(Recovery::Waiting {
                    callbacks,
                    next: now + RETRY,
                    retries: 0,
                });
            }
            Recovery::Waiting {
                callbacks: previous,
                next,
                retries,
            } => {
                if callbacks != previous {
                    self.0.set(Recovery::Idle);
                } else if retries < 3 && now >= next {
                    // Posting is synchronous. Our own observer must not reset the budget.
                    self.0.set(Recovery::Waiting {
                        callbacks,
                        next: now + RETRY,
                        retries: retries + 1,
                    });
                    retry();
                }
            }
            _ => {}
        }
    }
}

/// Sound that comes back after something else took the audio session. The output stream stops
/// when an interruption begins and starts again only on a notice that it ended and the app
/// should resume. iOS does not always send one, and never does when it ended the session itself
/// because it suspended the app (iOS 15 and earlier). Or it says not to resume, which asks the app
/// to wait for the player. So when the player returns to an app whose sound has not resumed, the
/// app sends that notice for itself, once nothing else holds the session, such as a call.
#[cfg(target_os = "ios")]
#[allow(unsafe_code)]
mod interruption {
    use objc2::{
        MainThreadMarker, MainThreadOnly, define_class, msg_send,
        rc::Retained,
        runtime::{AnyObject, NSObject},
        sel,
    };
    use objc2_avf_audio::{
        AVAudioSession, AVAudioSessionInterruptionNotification,
        AVAudioSessionInterruptionOptionKey, AVAudioSessionInterruptionOptions,
        AVAudioSessionInterruptionType, AVAudioSessionInterruptionTypeKey,
    };
    use objc2_foundation::NSString;

    thread_local! {
        // Everything here runs on the main thread.
        static OUTSTANDING: super::Outstanding = super::Outstanding::default();
    }

    define_class!(
        // SAFETY: NSObject has no subclassing requirements, and the class adds no ivars.
        #[unsafe(super(NSObject))]
        #[name = "AmperInterruptionObserver"]
        #[thread_kind = MainThreadOnly]
        struct Observer;

        impl Observer {
            // SAFETY: the system posts this notification on the main thread with an
            // NSNotification.
            #[unsafe(method(interrupted:))]
            fn interrupted(&self, note: &AnyObject) {
                // SAFETY: userInfo is an NSDictionary or nil, and its values for these keys are
                // NSNumbers. The app lives as long as the observer, which is never freed.
                unsafe {
                    let info: Option<Retained<AnyObject>> = msg_send![note, userInfo];
                    let Some(info) = info else { return };
                    if let Some(key) = AVAudioSessionInterruptionTypeKey {
                        let kind: Option<Retained<AnyObject>> =
                            msg_send![&*info, objectForKey: key];
                        let kind: Option<usize> =
                            kind.map(|kind| msg_send![&*kind, unsignedIntegerValue]);
                        if kind == Some(AVAudioSessionInterruptionType::Began.0) {
                            OUTSTANDING.with(super::Outstanding::began);
                        } else if kind == Some(AVAudioSessionInterruptionType::Ended.0) {
                            let options: Option<Retained<AnyObject>> =
                                match AVAudioSessionInterruptionOptionKey {
                                    Some(key) => msg_send![&*info, objectForKey: key],
                                    None => None,
                                };
                            let options: usize = options
                                .map_or(0, |value| msg_send![&*value, unsignedIntegerValue]);
                            let resume = AVAudioSessionInterruptionOptions(options)
                                .contains(AVAudioSessionInterruptionOptions::ShouldResume);
                            OUTSTANDING.with(|state| state.ended(resume, activate));
                        }
                    }
                    // By name: these two exist only on some iOS versions.
                    let suspended = [
                        ("AVAudioSessionInterruptionWasSuspendedKey", 1_usize),
                        // AVAudioSessionInterruptionReasonAppWasSuspended
                        ("AVAudioSessionInterruptionReasonKey", 1),
                    ]
                    .into_iter()
                    .any(|(key, expected)| {
                        let key = NSString::from_str(key);
                        let value: Option<Retained<AnyObject>> =
                            msg_send![&*info, objectForKey: &*key];
                        value.is_some_and(|value| {
                            let value: usize = msg_send![&*value, unsignedIntegerValue];
                            value == expected
                        })
                    });
                    if suspended {
                        // It arrives once the app runs again, perhaps after the resume, and
                        // the stream may hear it after this. Answer on the next turn.
                        let _: () = msg_send![self, performSelector: sel!(resume),
                            withObject: std::ptr::null::<AnyObject>(), afterDelay: 0.0_f64];
                    }
                }
            }

            // SAFETY: a method without arguments or a result.
            #[unsafe(method(resume))]
            fn resume_now(&self) {
                resume();
            }
        }
    );

    /// Starts listening for interruptions. Call once on the main thread.
    pub(super) fn register() {
        let Some(mtm) = MainThreadMarker::new() else {
            return;
        };
        // SAFETY: plain allocation and init of an NSObject subclass; the notification center
        // keeps a weak reference, so the observer is leaked to live as long as the app.
        unsafe {
            let Some(name) = AVAudioSessionInterruptionNotification else {
                return;
            };
            let observer: Retained<Observer> = msg_send![Observer::alloc(mtm), init];
            let center: Retained<AnyObject> =
                msg_send![objc2::class!(NSNotificationCenter), defaultCenter];
            let _: () = msg_send![&*center, addObserver: &*observer,
                selector: sel!(interrupted:), name: name,
                object: std::ptr::null::<AnyObject>()];
            std::mem::forget(observer);
        }
    }

    /// Resumes sound that an interruption stopped, if nothing did yet.
    pub(super) fn resume() {
        OUTSTANDING.with(|state| state.recover(activate, post_end));
    }

    pub(super) fn interrupted() -> bool {
        OUTSTANDING.with(super::Outstanding::interrupted)
    }

    pub(super) fn poll(callbacks: u32) {
        OUTSTANDING.with(|state| {
            state.poll(callbacks, std::time::Instant::now(), || {
                if activate() {
                    post_end();
                }
            })
        });
    }

    /// Whether the app has the audio session again.
    fn activate() -> bool {
        // SAFETY: the shared session lives as long as the app.
        unsafe { AVAudioSession::sharedInstance().setActive_error(true) }.is_ok()
    }

    fn post_end() {
        // SAFETY: Foundation calls on live objects. The user info has the keys and NSNumber
        // values the system sends with this notification.
        unsafe {
            let (Some(name), Some(kind), Some(option)) = (
                AVAudioSessionInterruptionNotification,
                AVAudioSessionInterruptionTypeKey,
                AVAudioSessionInterruptionOptionKey,
            ) else {
                return;
            };
            let info: Retained<AnyObject> = msg_send![objc2::class!(NSMutableDictionary), new];
            for (key, value) in [
                (kind, AVAudioSessionInterruptionType::Ended.0),
                (option, AVAudioSessionInterruptionOptions::ShouldResume.0),
            ] {
                let value: Retained<AnyObject> =
                    msg_send![objc2::class!(NSNumber), numberWithUnsignedInteger: value];
                let _: () = msg_send![&*info, setObject: &*value, forKey: key];
            }
            let center: Retained<AnyObject> =
                msg_send![objc2::class!(NSNotificationCenter), defaultCenter];
            let _: () = msg_send![&*center, postNotificationName: name,
                object: &*AVAudioSession::sharedInstance(), userInfo: &*info];
        }
    }
}

/// Starts sound that an interruption stopped and that has not resumed since, if nothing holds the
/// audio session any more. The client calls it on the main thread when the app is active again.
/// Without such an interruption it does nothing.
#[cfg(target_os = "ios")]
pub fn resume_audio() {
    interruption::resume();
}

/// Whether an interruption still holds the audio session. Read on the main thread.
#[cfg(target_os = "ios")]
pub fn audio_interrupted() -> bool {
    interruption::interrupted()
}

/// Check for mixer progress on an active frame. When the session came
/// back but output did not, give the interrupted stream a bounded retry.
#[cfg(target_os = "ios")]
pub fn poll_audio(callbacks: u32) {
    interruption::poll(callbacks);
}

/// Registers the scene delegate class the Info.plist names. Call it on the main thread before
/// the event loop starts; the client's `app::run` does.
#[cfg(target_os = "ios")]
pub fn register_scene_delegate() {
    scene::register();
    keyboard::register();
    interruption::register();
}

/// Puts a winit window in the app's window scene, now or as soon as UIKit connects it. The
/// client calls it for every window it creates.
#[cfg(target_os = "ios")]
pub fn attach_window(window: &winit::window::Window) {
    attach_startup_window(window, false);
}

/// Attach a window, matching its backing layers to coal only for the publisher intro.
#[cfg(target_os = "ios")]
pub fn attach_startup_window(window: &winit::window::Window, intro: bool) {
    use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    if let Ok(handle) = window.window_handle()
        && let RawWindowHandle::UiKit(handle) = handle.as_raw()
    {
        scene::attach(handle.ui_view.as_ptr().cast(), intro);
    }
}

/// Logical insets in top, right, bottom, left order, the bottom raised to clear the on-screen
/// keyboard while it is up. Query each frame since UIKit can change an inset, or show the
/// keyboard, without resizing the window.
#[cfg(target_os = "ios")]
pub fn safe_area(window: &winit::window::Window) -> [f32; 4] {
    // The view's own insets, read each time: winit's inner position and size lag behind a
    // rotation and keep the portrait insets in landscape.
    let view = layers::view(window);
    let mut area = match &view {
        Some(view) => {
            let i = layers::safe_insets(view);
            let area = [i.top, i.right, i.bottom, i.left].map(|v| v.max(0.) as f32);
            if layers::is_phone() {
                turned(area, layers::size(view))
            } else {
                area
            }
        }
        None => winit_safe_area(window),
    };
    if let Some(view) = &view {
        area[2] = area[2].max(keyboard::covered(view));
    }
    thread_local! {
        static LAST: std::cell::Cell<[f32; 4]> = const { std::cell::Cell::new([-1.; 4]) };
    }
    if LAST.replace(area) != area {
        log_geometry(window, "safe area");
    }
    area
}

/// The safe area from winit's inner and outer geometry, for when the view can't be read.
#[cfg(target_os = "ios")]
fn winit_safe_area(window: &winit::window::Window) -> [f32; 4] {
    let (Ok(inner), Ok(outer)) = (window.inner_position(), window.outer_position()) else {
        return [0.; 4];
    };
    insets(
        window.outer_size().into(),
        window.inner_size().into(),
        [
            inner.x.saturating_sub(outer.x),
            inner.y.saturating_sub(outer.y),
        ],
        window.scale_factor() as f32,
    )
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

/// Whether the game has chosen a session. Held while the system changes it.
#[cfg(target_os = "ios")]
static CHOSEN: std::sync::Mutex<bool> = std::sync::Mutex::new(false);

/// Sets the app's audio session category and activates it. Until a game calls this, it has
/// [`AudioSession::Ambient`]; one that wants [`AudioSession::Playback`] calls it from its init hook.
/// Waits for the system, and for the default if that is being set.
#[cfg(target_os = "ios")]
pub fn set_audio_session(session: AudioSession) -> Result<(), String> {
    let mut chosen = CHOSEN.lock().unwrap_or_else(|error| error.into_inner());
    activate_audio_session(session)?;
    *chosen = true;
    Ok(())
}

/// Sets the default session, unless the game has chosen one. The client calls this on the thread that opens the
/// sound device: the system can take seconds.
#[cfg(target_os = "ios")]
pub fn default_audio_session() -> Result<(), String> {
    let chosen = CHOSEN.lock().unwrap_or_else(|error| error.into_inner());
    if *chosen {
        return Ok(());
    }
    activate_audio_session(AudioSession::default())
}

#[cfg(target_os = "ios")]
#[allow(unsafe_code)]
fn activate_audio_session(session: AudioSession) -> Result<(), String> {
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

/// An iPhone's insets for the way its view is held. iOS 27.2 can keep those of the other
/// orientation: held sideways, winit's window has an upright phone's, with the camera's room at
/// the top. The camera is on a short edge, so held sideways both sides keep its room.
#[cfg(any(test, target_os = "ios"))]
fn turned([top, right, bottom, left]: [f32; 4], [width, height]: [f64; 2]) -> [f32; 4] {
    /// The smallest inset beside a camera. A status bar without one is lower.
    const CAMERA: f32 = 44.;
    /// The home indicator's inset, upright and sideways.
    const HOME: [f32; 2] = [34., 21.];
    let side = left.max(right);
    if width > height && top >= CAMERA && side == 0. {
        [0., top, bottom.min(HOME[1]), top]
    } else if width < height && side >= CAMERA && top < CAMERA {
        [side, 0., if bottom > 0. { HOME[0] } else { 0. }, 0.]
    } else {
        [top, right, bottom, left]
    }
}

/// How many points of a window `window` points tall a keyboard with this frame covers. Only one
/// at the bottom edge counts. While it floats on an iPad, and when it goes without its sliding
/// animation (Prefer Cross-Fade Transitions), UIKit reports an empty frame at the top instead.
#[cfg(any(test, target_os = "ios"))]
fn keyboard_cover(top: f64, height: f64, window: f64) -> f32 {
    if height <= 0. || top + height < window - 1. {
        return 0.;
    }
    (window - top).clamp(0., window) as f32
}

/// What the keyboard's notices said last.
#[cfg(any(test, target_os = "ios"))]
#[derive(Clone, Copy)]
struct Keyboard {
    /// Its end frame on the screen: left, top, width and height in points.
    frame: Option<[f64; 4]>,
    /// It is put away or floats. Its frame can lie inside the window after a rotation.
    hidden: bool,
}

#[cfg(any(test, target_os = "ios"))]
impl Keyboard {
    /// How many points at the bottom of a window of this size it covers. `convert` turns a frame on
    /// the screen into one in the window, which can move without a notice of the keyboard.
    fn covered(self, window: [f64; 2], convert: impl FnOnce([f64; 4]) -> [f64; 4]) -> f32 {
        let Some(frame) = self.frame.filter(|_| !self.hidden) else {
            return 0.;
        };
        let [left, top, width, height] = convert(frame);
        if left >= window[0] || left + width <= 0. {
            return 0.;
        }
        keyboard_cover(top, height, window[1])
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

/// Whether to restore text through the keyboard on the first write after focus.
#[derive(Default)]
pub(super) struct FirstInput(bool);

impl FirstInput {
    pub(super) fn focus(&mut self, took_keyboard: bool, masked: bool) {
        self.0 = took_keyboard && masked;
    }

    pub(super) fn changed(&mut self, partner: bool) {
        self.0 &= partner;
    }

    pub(super) fn insert(&self, partner: bool, empty: bool) -> bool {
        self.0 && !partner && !empty
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn masked_refocus_keeps_text_on_the_first_key() {
        let mut first = FirstInput::default();
        first.focus(false, true);
        assert!(!first.insert(false, false));
        first.focus(true, true);
        assert!(!first.insert(true, false));
        assert!(!first.insert(false, true));
        first.changed(true);
        // A secure field replaces its contents on the first insertion after focus.
        // Setting the value directly leaves that first insertion to the next key.
        let mut text = String::from("abc");
        if !first.insert(false, text.is_empty()) {
            text.clear();
        }
        text.push('d');
        assert_eq!(text, "abcd");
        first.changed(false);
        assert!(!first.insert(false, false));
        first.focus(true, false);
        assert!(!first.insert(false, false));
    }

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
    fn a_turned_iphone_never_keeps_the_other_orientations_insets() {
        let (upright, sideways) = ([440., 956.], [956., 440.]);
        let (top, sides) = ([62., 0., 34., 0.], [0., 62., 20., 62.]);
        assert_eq!(turned(top, upright), top);
        assert_eq!(turned(sides, sideways), sides);
        assert_eq!(turned(top, sideways), [0., 62., 21., 62.]);
        assert_eq!(turned(sides, upright), [62., 0., 34., 0.]);
        // A phone with a home button has only its status bar.
        let bar = [20., 0., 0., 0.];
        assert_eq!(turned(bar, sideways), bar);
        assert_eq!(turned([0.; 4], sideways), [0.; 4]);
    }

    #[test]
    fn only_a_keyboard_at_the_bottom_takes_room() {
        assert_eq!(keyboard_cover(620., 336., 956.), 336.);
        assert_eq!(keyboard_cover(956., 336., 956.), 0., "put away");
        // Without the sliding animation (Prefer Cross-Fade Transitions) and while it floats on an
        // iPad, UIKit reports an empty frame at the top.
        assert_eq!(keyboard_cover(0., 0., 956.), 0., "nothing is covered");
        assert_eq!(keyboard_cover(300., 250., 1024.), 0., "floating");
        // The bar over a hardware keyboard reaches below the screen.
        assert_eq!(keyboard_cover(969., 400., 1024.), 55.);
    }

    #[test]
    fn a_keyboard_put_away_before_a_rotation_takes_no_room_after_it() {
        // An iPad on its side, 1180 by 820 points. Turning it upright brings no new frame.
        let mut keyboard = Keyboard {
            frame: Some([0., 420., 1180., 400.]),
            hidden: false,
        };
        assert_eq!(keyboard.covered([1180., 820.], |frame| frame), 400.);
        keyboard.frame = Some([0., 820., 1180., 400.]);
        keyboard.hidden = true;
        assert_eq!(keyboard.covered([820., 1180.], |frame| frame), 0.);
    }

    #[test]
    fn a_keyboard_covers_the_part_of_a_window_that_lies_under_it() {
        // An iPad on its side with a window somewhere on it: left, top, width and height.
        let covered = |[x, y, width, height]: [f64; 4]| {
            let keyboard = Keyboard {
                frame: Some([0., 420., 1180., 400.]),
                hidden: false,
            };
            keyboard.covered([width, height], |[left, top, w, h]| {
                [left - x, top - y, w, h]
            })
        };
        assert_eq!(covered([0., 0., 1180., 820.]), 400.);
        assert_eq!(covered([200., 120., 600., 700.]), 400., "down to the edge");
        assert_eq!(covered([200., 100., 600., 500.]), 180., "above the edge");
        assert_eq!(covered([200., 0., 600., 400.]), 0., "above the keyboard");
        assert_eq!(covered([200., 500., 600., 300.]), 300., "all of it");
        assert_eq!(covered([1200., 0., 600., 820.]), 0., "beside it");
    }

    #[test]
    fn a_scene_connected_again_gets_the_window_back() {
        let mut stage = Stage::default();
        assert_eq!(stage.created("window"), None);
        assert_eq!(stage.connected("scene"), ["window"]);
        // UIKit drops the scene of an app in the background and connects another later.
        assert_eq!(stage.connected("next scene"), ["window"]);
        let mut stage = Stage::default();
        assert!(stage.connected("scene").is_empty());
        assert_eq!(stage.created("window"), Some("scene"));
        assert_eq!(stage.connected("next scene"), ["window"]);
    }

    #[test]
    fn the_player_returning_resumes_only_sound_that_is_still_interrupted() {
        let state = Outstanding::default();
        let recovers = |activates: bool| {
            let mut sent = false;
            state.recover(
                || activates,
                || {
                    sent = true;
                    // The observer hears the notice it sends.
                    state.ended(true, || true);
                },
            );
            sent
        };
        assert!(!recovers(true), "nothing was interrupted");

        state.began();
        assert!(!recovers(false), "a call still holds the session");
        assert!(state.interrupted());
        assert!(recovers(true), "iOS reported no end");
        assert!(!state.interrupted());
        assert!(!recovers(true), "sound is back");

        state.began();
        state.ended(false, || panic!("iOS said not to resume"));
        assert!(recovers(true), "the player came back");

        state.began();
        state.ended(true, || true);
        assert!(!recovers(true), "sound resumed at the end");

        state.began();
        state.ended(true, || false);
        assert!(recovers(true), "the session was out of reach at the end");
    }

    #[test]
    fn an_active_session_retries_a_stalled_unit_until_output_advances() {
        let state = Outstanding::default();
        // wall-clock: epoch for the injected retry clock
        let start = std::time::Instant::now();
        let attempts = std::cell::Cell::new(0);
        let poll = |ms, callbacks| {
            state.poll(
                callbacks,
                start + std::time::Duration::from_millis(ms),
                || {
                    attempts.set(attempts.get() + 1);
                    // The observer also sees its own retry notification.
                    state.ended(true, || true);
                },
            );
        };
        state.began();
        poll(0, 8);
        assert!(state.interrupted());
        state.ended(true, || true);
        assert!(!state.interrupted());
        poll(100, 8);
        poll(150, 8);
        assert_eq!(attempts.get(), 0);
        poll(1100, 8);
        assert_eq!(attempts.get(), 1);
        poll(2100, 9);
        poll(3100, 9);
        assert_eq!(attempts.get(), 1, "callbacks resumed");

        state.began();
        state.recover(|| true, || {});
        for second in 4..=12 {
            poll(second * 1000, 9);
        }
        assert_eq!(attempts.get(), 4, "at most three retries per activation");
        assert!(
            !state.interrupted(),
            "the session is active even if the unit stalled"
        );
        state.began();
        state.ended(false, || panic!("resume was not allowed"));
        poll(14000, 9);
        assert_eq!(attempts.get(), 4);
    }

    #[test]
    fn a_resume_that_ios_refuses_is_tried_again_until_the_session_is_free() {
        let state = Outstanding::default();
        // wall-clock: epoch for the injected retry clock
        let start = std::time::Instant::now();
        let tries = std::cell::Cell::new(0);
        let poll = |ms, free: bool| {
            state.poll(7, start + std::time::Duration::from_millis(ms), || {
                tries.set(tries.get() + 1);
                if free {
                    // The observer hears the notice that a retry sends.
                    state.ended(true, || true);
                }
            });
        };
        state.began();
        poll(0, true);
        assert_eq!(tries.get(), 0, "the call goes on");
        state.ended(true, || false);
        assert!(state.interrupted());
        for frame in 0..600 {
            poll(frame * 100, false);
        }
        assert!(state.interrupted());
        assert!((5..=15).contains(&tries.get()), "{} tries", tries.get());
        for frame in 600..700 {
            poll(frame * 100, true);
        }
        assert!(!state.interrupted(), "no sound for the rest of the game");

        // Another call, and an end that leaves the resume to the player.
        state.began();
        state.ended(true, || false);
        state.began();
        state.ended(false, || panic!("resume was not allowed"));
        let before = tries.get();
        for frame in 700..900 {
            poll(frame * 100, true);
        }
        assert_eq!(tries.get(), before);
    }

    #[test]
    fn sound_comes_back_when_ios_refuses_the_session_as_the_player_returns() {
        let state = Outstanding::default();
        // wall-clock: epoch for the injected retry clock
        let start = std::time::Instant::now();
        let poll = |ms, free: bool| {
            state.poll(7, start + std::time::Duration::from_millis(ms), || {
                if free {
                    state.ended(true, || true);
                }
            });
        };
        // iOS took the session when it suspended the app, or a call did. It says nothing of the end.
        state.began();
        state.recover(|| false, || panic!("the session is not free"));
        for frame in 0..50 {
            poll(frame * 100, false);
        }
        assert!(state.interrupted(), "sound during a call");
        for frame in 50..200 {
            poll(frame * 100, true);
        }
        assert!(
            !state.interrupted(),
            "no sound until the player leaves again"
        );

        // The end of the call asks to wait for the player.
        state.began();
        state.recover(|| false, || {});
        state.ended(false, || panic!("resume was not allowed"));
        for frame in 200..400 {
            poll(frame * 100, true);
        }
        assert!(state.interrupted());
    }

    #[test]
    fn stale_bounds_during_rotation_cannot_underflow() {
        assert_eq!(
            insets([100, 200], [101, 180], [-1, 30], 2.),
            [10., 0., 0., 0.]
        );
    }
}

/// Whether the device is hot or in Low Power Mode.
#[cfg(target_os = "ios")]
#[allow(unsafe_code)]
pub fn spare_power() -> bool {
    use objc2::{msg_send, rc::Retained, runtime::AnyObject};
    /// `NSProcessInfoThermalStateSerious`: the system already slows apps down.
    const SERIOUS: isize = 2;
    // SAFETY: `processInfo` returns the shared object, and both properties are plain values that
    // any thread may read.
    unsafe {
        let info: Retained<AnyObject> = msg_send![objc2::class!(NSProcessInfo), processInfo];
        let saver: bool = msg_send![&*info, isLowPowerModeEnabled];
        let heat: isize = msg_send![&*info, thermalState];
        saver || heat >= SERIOUS
    }
}
