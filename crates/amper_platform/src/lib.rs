//! Platform services: Steam, the browser and a plain desktop fallback.
//!
//! One [`Platform`] object covers achievements, stats, rich presence, the overlay, invites,
//! join requests, Web API tickets and optional controller actions. A game calls it without
//! caring which host it runs on; unsupported calls are no-ops with safe defaults. The shell
//! chooses the implementation once at startup with [`default_platform`].
//!
//! # Main types
//!
//! - [`Platform`]: the service trait. Every method has a default, so a host implements only
//!   what it supports.
//! - [`default_platform`]: picks Steam when its feature is on and the client is running under
//!   Steam, otherwise the browser or desktop implementation.
//! - [`PlatformKind`]: Steam, Web or Desktop.
//! - `Steam` and [`Web`]: the host implementations.
//! - [`Desktop`]: the fallback used by a native build without Steam.
//! - [`UserInfo`]: the signed-in user's id and display name.
//! - [`PlatformEvent`]: overlay, visibility and join-request notifications.
//! - [`OverlayPage`]: which page to open in the platform overlay.
//! - [`AuthError`] and [`TicketRequestId`]: asynchronous Web API ticket requests.
//!
//! # Features
//!
//! - `steam`: links `steamworks` and enables `Steam` and Steam Input on native. Off by
//!   default, so a build or test without the Steam SDK still links.
//!
//! # Platform notes
//!
//! A `wasm32` build always uses [`Web`]. A native build uses Steam when the feature is on
//! and initialization succeeds, and [`Desktop`] otherwise. Steam presence and invites are
//! meaningful only on Windows, Linux and Steam Deck.
//!
//! # Example
//!
//! ```
//! use amper_platform::{PlatformKind, default_platform};
//!
//! let platform = default_platform(None).expect("platform services are available");
//! assert_eq!(platform.kind(), PlatformKind::Desktop);
//! ```
#![allow(clippy::disallowed_methods)]

#[cfg(any(target_os = "android", test))]
pub mod android;
#[cfg(any(target_os = "ios", test))]
pub mod ios;
#[cfg(target_os = "ios")]
pub mod ios_text;
#[cfg(all(not(target_arch = "wasm32"), any(feature = "steam", test)))]
mod join_requests;
#[cfg(all(feature = "steam", not(target_arch = "wasm32")))]
mod steam;
#[cfg(all(feature = "steam", not(target_arch = "wasm32")))]
mod steam_input;
mod web;

#[cfg(all(feature = "steam", not(target_arch = "wasm32")))]
pub use steam::Steam;
pub use web::Web;

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
/// Service backend selected at startup.
pub enum PlatformKind {
    /// Native services backed by a running Steam client.
    Steam,
    /// Browser services including document visibility notifications.
    Web,
    /// Native fallback with no Steam session.
    Desktop,
}

/// The signed-in platform user. `id` is host-defined; `name` is for display only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserInfo {
    /// Host-specific account identifier, such as a Steam ID.
    pub id: String,
    /// Display label for UI, which can change independently of the identifier.
    pub name: String,
}

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
/// Destination requested through [`Platform::open_overlay`].
pub enum OverlayPage {
    /// Show the user's friends list.
    Friends,
    /// Show progress on the game's achievements.
    Achievements,
    /// Open the platform's settings panel.
    Settings,
    /// Open the store listing for the running application.
    Store,
}

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
/// Host notification appended by [`Platform::poll`].
pub enum PlatformEvent {
    /// The platform overlay changed state.
    Overlay(
        /// True when the overlay opened, false when it closed.
        bool,
    ),
    /// Reports browser visibility changes and an initially hidden document on the first poll.
    Visibility(
        /// True when visible, false when hidden.
        bool,
    ),
    /// Emitted on each poll while requests are ready for [`Platform::take_join_request`].
    JoinRequested,
}

/// Identifies a Web API ticket request on the platform instance that started it.
#[derive(Debug, Copy, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TicketRequestId(
    /// Local sequence number scoped to the issuing platform instance.
    pub u64,
);

/// A failure to start or complete a Web API ticket request.
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum AuthError {
    /// This backend cannot issue Web API tickets.
    Unavailable,
    /// The Steam user must sign in before requesting a ticket.
    NotLoggedOn,
    /// The request was still pending when Amper polled it at or after its ten-second deadline.
    TimedOut,
    /// A numeric Steam EResult code. An invalid handle at request start maps to
    /// Steam's generic failure code.
    Steam(
        /// Steam result code from the callback or assigned locally for invalid request or response data.
        i32,
    ),
}

#[cfg(all(not(target_arch = "wasm32"), any(feature = "steam", test)))]
type TicketResult = Result<Vec<u8>, AuthError>;

use amper_input::{GamepadActionFrame, GamepadActionSet};

/// The host services a client may use. Implementations are chosen once at startup; defaults
/// make every unsupported feature a safe no-op.
pub trait Platform {
    /// Backend selected for the current session.
    fn kind(&self) -> PlatformKind;
    /// Collect controller-originated actions once per interactive input frame.
    /// Return false to use the system gamepad backend for this frame.
    fn poll_gamepad_actions(
        &mut self,
        _set: Option<GamepadActionSet<'_>>,
        _frame: &mut GamepadActionFrame,
    ) -> bool {
        false
    }
    /// Whether the platform currently reports an open overlay over the game.
    fn overlay_active(&self) -> bool {
        false
    }
    /// Requests an achievement unlock on supported hosts. Steam ignores invalid names and may
    /// reject requests, so call [`Platform::store_stats`] to flush accepted changes.
    fn unlock(&mut self, _achievement: &str) {}
    /// Requests that the named achievement be locked again. Unsupported backends ignore the
    /// request.
    fn clear_achievement(&mut self, _achievement: &str) {}
    /// Unlock state for an achievement API name, or `None` if the host cannot read it.
    fn achievement(&self, _achievement: &str) -> Option<bool> {
        None
    }
    /// Requests an integer statistic update on supported hosts. Call [`Platform::store_stats`]
    /// to flush updates Steam accepts, as it ignores invalid names and may reject writes.
    fn set_stat(&mut self, _stat: &str, _value: i32) {}
    /// Current signed integer statistic, or `None` for unsupported or unreadable names.
    fn stat(&self, _stat: &str) -> Option<i32> {
        None
    }
    /// Flush pending Steam changes at a lifecycle boundary such as match end.
    fn store_stats(&mut self) {}
    /// An empty value clears the key.
    fn set_presence(&mut self, _key: &str, _value: &str) {}
    /// Host profile, if available. Steam can return a cached profile while offline.
    fn user(&self) -> Option<&UserInfo> {
        None
    }
    /// Whether the host detects Steam Deck hardware, false when detection is unavailable.
    fn is_steam_deck(&self) -> bool {
        false
    }
    /// Requests the specified host panel if overlay support is available.
    fn open_overlay(&mut self, _page: OverlayPage) {}
    /// Publish the current room's connect string or clear it with `None`.
    /// Returns whether the platform accepted the change.
    ///
    /// Steam wraps the string as a single `+connect` argument. Use a nonempty
    /// UTF-8 string without quotes, backslashes or control characters. Its
    /// first character must not be `+` or `-`. Steam's rich presence value
    /// limit applies to the wrapped string.
    fn set_join_connect(&mut self, _connect: Option<&str>) -> bool {
        false
    }
    /// Open the invite overlay for the given room. Use the same connect string
    /// as [`Platform::set_join_connect`].
    fn open_invite_overlay(&mut self, _connect: &str) {}
    /// Take the oldest pending request once, including a cold-launch request.
    /// Poll first, then drain requests until this returns `None`.
    /// In the client runtime, take requests through `UiCx::platform` in the
    /// game's UI callback, which runs after the platform poll.
    ///
    /// Cold launches accept separate `+connect <string>` arguments, including
    /// a quoted value when the OS passes it as one argument. Combined forms
    /// and `+connect_lobby` are ignored. Rooms and routing belong to the game.
    fn take_join_request(&mut self) -> Option<String> {
        None
    }
    /// Start an asynchronous ticket request for the verifying service's identity.
    /// Call [`Platform::take_web_api_ticket`] after the frame's platform poll.
    ///
    /// Hex-encode the returned bytes for Steam's `AuthenticateUserTicket` Web
    /// API. The lobby server performs verification and holds the publisher key.
    /// Keep the publisher key out of the client.
    fn request_web_api_ticket(&mut self, _identity: &str) -> Result<TicketRequestId, AuthError> {
        Err(AuthError::Unavailable)
    }
    /// Take the result once. Returns `None` while pending or if no result remains.
    /// Steam requests still pending at the 10-second deadline return
    /// [`AuthError::TimedOut`] when polled.
    fn take_web_api_ticket(&mut self, _id: TicketRequestId) -> Option<Result<Vec<u8>, AuthError>> {
        None
    }
    /// Discard a pending result or invalidate an issued ticket, even after its
    /// bytes have been taken. Call this when done using a successful ticket.
    fn cancel_web_api_ticket(&mut self, _id: TicketRequestId) {}
    /// Pump platform callbacks once per frame and append state changes.
    fn poll(&mut self, _events: &mut Vec<PlatformEvent>) {}
}

#[cfg(all(not(target_arch = "wasm32"), any(feature = "steam", test)))]
mod ticket_requests {
    use super::{AuthError, TicketRequestId, TicketResult};
    use std::{
        collections::BTreeMap,
        time::{Duration, Instant},
    };

    const TIMEOUT: Duration = Duration::from_secs(10);

    enum Request<H> {
        Pending { handle: H, deadline: Instant },
        Issued { handle: H, bytes: Option<Vec<u8>> },
        Failed(AuthError),
    }

    impl<H> Request<H> {
        fn active_handle(self) -> Option<H> {
            match self {
                Self::Pending { handle, .. } | Self::Issued { handle, .. } => Some(handle),
                Self::Failed(_) => None,
            }
        }
    }

    pub(super) struct TicketRequests<H> {
        next_id: u64,
        requests: BTreeMap<TicketRequestId, Request<H>>,
    }

    impl<H: Copy + Eq> TicketRequests<H> {
        pub(super) fn new() -> Self {
            Self {
                next_id: 0,
                requests: BTreeMap::new(),
            }
        }

        pub(super) fn start(&mut self, handle: H, now: Instant) -> TicketRequestId {
            let id = TicketRequestId(self.next_id);
            self.next_id += 1;
            self.requests.insert(
                id,
                Request::Pending {
                    handle,
                    deadline: now + TIMEOUT,
                },
            );
            id
        }

        pub(super) fn complete(&mut self, handle: H, result: TicketResult, cancel: impl FnOnce(H)) {
            if let Some(request) = self.requests.values_mut().find(|request| {
                matches!(request, Request::Pending { handle: pending, .. } if *pending == handle)
            }) {
                *request = match result {
                    Ok(bytes) => Request::Issued {
                        handle,
                        bytes: Some(bytes),
                    },
                    Err(error) => {
                        cancel(handle);
                        Request::Failed(error)
                    }
                };
            }
        }

        pub(super) fn expire(&mut self, now: Instant, mut cancel: impl FnMut(H)) {
            for request in self.requests.values_mut() {
                if let Request::Pending { handle, deadline } = *request
                    && now >= deadline
                {
                    *request = Request::Failed(AuthError::TimedOut);
                    cancel(handle);
                }
            }
        }

        pub(super) fn take(&mut self, id: TicketRequestId) -> Option<TicketResult> {
            match self.requests.get_mut(&id)? {
                Request::Pending { .. } => None,
                Request::Issued { bytes, .. } => bytes.take().map(Ok),
                Request::Failed(error) => {
                    let error = *error;
                    self.requests.remove(&id);
                    Some(Err(error))
                }
            }
        }

        pub(super) fn cancel(&mut self, id: TicketRequestId, cancel: impl FnOnce(H)) {
            if let Some(handle) = self.requests.remove(&id).and_then(Request::active_handle) {
                cancel(handle);
            }
        }

        pub(super) fn cancel_all(&mut self, mut cancel: impl FnMut(H)) {
            for request in std::mem::take(&mut self.requests).into_values() {
                if let Some(handle) = request.active_handle() {
                    cancel(handle);
                }
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn correlates_out_of_order_results_and_takes_each_once() {
            let mut requests = TicketRequests::new();
            // wall-clock: epoch, the base of the times passed to the requests
            let now = Instant::now();
            let first = requests.start(10, now);
            let second = requests.start(20, now);
            let mut cancelled = Vec::new();

            requests.complete(20, Ok(vec![2, 0]), |handle| cancelled.push(handle));
            assert_eq!(requests.take(first), None);
            assert_eq!(requests.take(second), Some(Ok(vec![2, 0])));
            requests.complete(20, Ok(vec![99]), |handle| cancelled.push(handle));
            assert_eq!(requests.take(second), None);

            requests.complete(10, Err(AuthError::Steam(2)), |handle| {
                cancelled.push(handle)
            });
            assert_eq!(requests.take(first), Some(Err(AuthError::Steam(2))));
            assert_eq!(requests.take(first), None);
            requests.cancel(second, |handle| cancelled.push(handle));
            assert_eq!(cancelled, [10, 20]);
        }

        #[test]
        fn cancellation_and_timeout_discard_late_callbacks() {
            let mut requests = TicketRequests::new();
            // wall-clock: epoch, the base of the times passed to the requests
            let now = Instant::now();
            let abandoned = requests.start(10, now);
            let timed_out = requests.start(20, now);
            let mut cancelled = Vec::new();
            requests.cancel(abandoned, |handle| cancelled.push(handle));
            requests.cancel(abandoned, |handle| cancelled.push(handle));

            requests.expire(now + Duration::from_secs(9), |handle| {
                cancelled.push(handle)
            });
            assert_eq!(requests.take(timed_out), None);
            requests.expire(now + Duration::from_secs(10), |handle| {
                cancelled.push(handle)
            });
            requests.complete(10, Ok(vec![1]), |handle| cancelled.push(handle));
            requests.complete(20, Ok(vec![2]), |handle| cancelled.push(handle));

            assert_eq!(requests.take(abandoned), None);
            assert_eq!(requests.take(timed_out), Some(Err(AuthError::TimedOut)));
            assert_eq!(requests.take(timed_out), None);
            assert_eq!(cancelled, [10, 20]);
        }

        #[test]
        fn shutdown_cancels_outstanding_and_issued_tickets() {
            let mut requests = TicketRequests::new();
            // wall-clock: epoch, the base of the times passed to the requests
            let now = Instant::now();
            let pending = requests.start(10, now);
            let ready = requests.start(20, now);
            let taken = requests.start(30, now);
            for handle in [20, 30] {
                requests.complete(handle, Ok(vec![42]), |_| panic!("cancelled before use"));
            }
            assert_eq!(requests.take(taken), Some(Ok(vec![42])));

            let mut cancelled = Vec::new();
            requests.cancel_all(|handle| cancelled.push(handle));
            cancelled.sort_unstable();
            assert_eq!(cancelled, [10, 20, 30]);
            for id in [pending, ready, taken] {
                assert_eq!(requests.take(id), None);
            }
        }
    }
}

/// Native services without a store front: no overlay, achievements or presence, but the
/// window, filesystem and platform detection still work.
pub struct Desktop;

impl Platform for Desktop {
    fn kind(&self) -> PlatformKind {
        PlatformKind::Desktop
    }

    fn is_steam_deck(&self) -> bool {
        #[cfg(target_os = "linux")]
        return std::env::var_os("SteamDeck").is_some_and(|value| value == "1");
        #[cfg(not(target_os = "linux"))]
        false
    }
}

/// Choose a platform before creating the window or graphics device.
/// A failed Steam initialization falls back to desktop services. A return
/// value of `None` means Steam is relaunching the game and the caller must exit.
/// Pass the game's assigned Steam app ID, or `None` to disable Steam.
pub fn default_platform(steam_app_id: Option<u32>) -> Option<Box<dyn Platform>> {
    #[cfg(target_arch = "wasm32")]
    {
        let _ = steam_app_id;
        Some(Box::new(Web::default()))
    }

    #[cfg(all(not(target_arch = "wasm32"), not(feature = "steam")))]
    {
        let _ = steam_app_id;
        Some(Box::new(Desktop))
    }

    #[cfg(all(feature = "steam", not(target_arch = "wasm32")))]
    select_native_platform(steam_app_id, |id| {
        Steam::launch(id).map(|steam| steam.map(|steam| Box::new(steam) as Box<dyn Platform>))
    })
}

#[cfg(all(feature = "steam", not(target_arch = "wasm32")))]
fn select_native_platform(
    app_id: Option<u32>,
    launch: impl FnOnce(u32) -> Result<Option<Box<dyn Platform>>, steamworks::SteamAPIInitError>,
) -> Option<Box<dyn Platform>> {
    if let Some(id) = app_id.filter(|&id| id != 0) {
        match launch(id) {
            Ok(platform) => return platform,
            Err(error) => log::info!("Steam unavailable: {error:?}"),
        }
    }
    Some(Box::new(Desktop))
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;

    #[test]
    fn missing_or_zero_app_id_uses_desktop() {
        for id in [None, Some(0)] {
            let platform = default_platform(id).unwrap();
            assert_eq!(platform.kind(), PlatformKind::Desktop);
            assert!(platform.user().is_none());
        }
    }

    #[test]
    fn desktop_and_web_reject_ticket_requests_immediately() {
        let mut events = Vec::new();
        for platform in [&mut Desktop as &mut dyn Platform, &mut Web::new()] {
            assert_eq!(
                platform.request_web_api_ticket("lobby"),
                Err(AuthError::Unavailable)
            );
            platform.poll(&mut events);
            assert!(events.is_empty());
        }
    }

    #[test]
    fn desktop_and_web_have_no_join_requests() {
        for platform in [&mut Desktop as &mut dyn Platform, &mut Web::new()] {
            assert!(!platform.set_join_connect(Some("room")));
            platform.open_invite_overlay("room");
            assert!(!platform.set_join_connect(None));
            let mut events = Vec::new();
            platform.poll(&mut events);
            assert!(!events.contains(&PlatformEvent::JoinRequested));
            assert_eq!(platform.take_join_request(), None);
        }
    }

    #[cfg(not(feature = "steam"))]
    #[test]
    fn app_id_with_steam_feature_disabled_uses_desktop() {
        assert_eq!(
            default_platform(Some(1234)).unwrap().kind(),
            PlatformKind::Desktop
        );
    }

    #[cfg(feature = "steam")]
    #[test]
    fn configured_id_is_forwarded_and_sdk_controls_fallback_or_exit() {
        for id in [1234, 480] {
            let platform = select_native_platform(Some(id), |requested| {
                assert_eq!(requested, id);
                Err(steamworks::SteamAPIInitError::NoSteamClient(String::new()))
            });
            assert_eq!(platform.unwrap().kind(), PlatformKind::Desktop);
            assert!(
                select_native_platform(Some(id), |requested| {
                    assert_eq!(requested, id);
                    Ok(None)
                })
                .is_none()
            );
        }
        assert!(select_native_platform(None, |_| panic!("Steam must be disabled")).is_some());
    }
}
