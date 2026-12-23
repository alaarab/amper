//! Whether the client runs on a phone or tablet, for quality and frame-cap defaults.
//!
//! The decision is made once per run, from [`DeviceHints`]. Native builds answer from their
//! target OS; a browser build reads the user agent, `navigator.userAgentData.mobile`, the
//! touch point count and the screen size. [`is_mobile`] takes the hints as plain values, so
//! the decision is unit-tested without a browser.

/// The shorter side of a touch screen, in CSS pixels, at or under which a touch device still
/// counts as mobile. It covers phones and tablets, including an iPad that reports a desktop
/// user agent; desktop Windows, X11 and ChromeOS user agents are excluded.
pub const TOUCH_SCREEN_SHORT_EDGE: f32 = 900.0;

/// The frame cap a phone or tablet starts with, in frames per second.
/// [`DisplaySettings::frame_cap_auto`](crate::settings::DisplaySettings::frame_cap_auto) lowers it
/// to [`MOBILE_LOW_FRAME_CAP`] when the device needs that.
pub const MOBILE_FRAME_CAP: u32 = 60;

/// The frame rate of a phone that is hot, saves battery or cannot hold its full rate.
pub const MOBILE_LOW_FRAME_CAP: u32 = 30;

/// What the host reports about itself. Plain values, so [`is_mobile`] stays testable.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct DeviceHints<'a> {
    /// The browser's user agent, or an empty string on a native build.
    pub user_agent: &'a str,
    /// `navigator.userAgentData.mobile` where the browser exposes it. iPadOS in its desktop
    /// mode reports `Some(false)`, so it is not the only signal.
    pub user_agent_mobile: Option<bool>,
    /// `navigator.maxTouchPoints`; zero on a machine without a touch screen.
    pub max_touch_points: u32,
    /// The shorter side of the screen, in CSS pixels.
    pub screen_short_edge: f32,
}

/// Lower-case user-agent markers of a phone or tablet.
const USER_AGENT_MARKERS: [&str; 10] = [
    "android",
    "iphone",
    "ipad",
    "ipod",
    "mobi",
    "windows phone",
    "webos",
    "blackberry",
    "opera mini",
    "silk",
];

/// Whether these hints describe a phone or tablet.
///
/// A mobile user-agent claim is enough. Otherwise any familiar mobile user-agent marker
/// counts, and a device that does not name itself still counts when it has a touch screen
/// whose shorter side is at most [`TOUCH_SCREEN_SHORT_EDGE`]: an iPad in desktop mode reports
/// a Mac user agent with five touch points.
pub fn is_mobile(hints: DeviceHints<'_>) -> bool {
    if hints.user_agent_mobile == Some(true) {
        return true;
    }
    let user_agent = hints.user_agent.to_ascii_lowercase();
    if USER_AGENT_MARKERS
        .iter()
        .any(|marker| user_agent.contains(marker))
    {
        return true;
    }
    !["windows nt", "x11", "cros"]
        .iter()
        .any(|marker| user_agent.contains(marker))
        && hints.max_touch_points > 0
        && hints.screen_short_edge > 0.0
        && hints.screen_short_edge <= TOUCH_SCREEN_SHORT_EDGE
}

/// Whether this build runs on a phone or tablet.
///
/// Native builds answer from their target OS. A browser build reads the page's navigator and
/// screen; a page that does not answer is treated as a desktop.
#[cfg(target_arch = "wasm32")]
pub fn detect() -> bool {
    let Some(window) = web_sys::window() else {
        return false;
    };
    let navigator = window.navigator();
    let user_agent = navigator.user_agent().unwrap_or_default();
    let screen_short_edge = window.screen().ok().map_or(0.0, |screen| {
        let width = screen.width().unwrap_or(0);
        let height = screen.height().unwrap_or(0);
        width.min(height) as f32
    });
    is_mobile(DeviceHints {
        user_agent: &user_agent,
        user_agent_mobile: user_agent_data_mobile(&navigator),
        max_touch_points: navigator.max_touch_points().max(0) as u32,
        screen_short_edge,
    })
}

/// Whether this build runs on a phone or tablet, from its native target OS.
#[cfg(not(target_arch = "wasm32"))]
pub fn detect() -> bool {
    cfg!(any(target_os = "ios", target_os = "android"))
}

/// `navigator.userAgentData.mobile` read through reflection: web-sys gates its typed accessor
/// behind `web_sys_unstable_apis`, and a browser without the field answers `None`.
#[cfg(target_arch = "wasm32")]
fn user_agent_data_mobile(navigator: &web_sys::Navigator) -> Option<bool> {
    use wasm_bindgen::JsValue;
    let data = js_sys::Reflect::get(navigator, &JsValue::from_str("userAgentData")).ok()?;
    if data.is_undefined() || data.is_null() {
        return None;
    }
    js_sys::Reflect::get(&data, &JsValue::from_str("mobile"))
        .ok()?
        .as_bool()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hints(user_agent: &str) -> DeviceHints<'_> {
        DeviceHints {
            user_agent,
            ..DeviceHints::default()
        }
    }

    #[test]
    fn a_mobile_user_agent_is_mobile() {
        assert!(is_mobile(hints(
            "Mozilla/5.0 (iPhone; CPU iPhone OS 18_0 like Mac OS X) AppleWebKit/605.1.15 \
             (KHTML, like Gecko) Version/18.0 Mobile/15E148 Safari/604.1"
        )));
        assert!(is_mobile(hints(
            "Mozilla/5.0 (Linux; Android 15; Pixel 9) AppleWebKit/537.36 (KHTML, like Gecko) \
             Chrome/140.0.0.0 Mobile Safari/537.36"
        )));
        assert!(is_mobile(hints(
            "Mozilla/5.0 (iPad; CPU OS 18_0 like Mac OS X) AppleWebKit/605.1.15"
        )));
    }

    #[test]
    fn the_user_agent_data_hint_is_enough_and_a_desktop_is_not_mobile() {
        let mobile = DeviceHints {
            user_agent_mobile: Some(true),
            ..hints("Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36")
        };
        assert!(is_mobile(mobile));
        let desktop = DeviceHints {
            user_agent_mobile: Some(false),
            max_touch_points: 0,
            screen_short_edge: 1440.0,
            ..hints("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36")
        };
        assert!(!is_mobile(desktop));
    }

    #[test]
    fn an_ipad_reporting_a_desktop_user_agent_is_found_by_its_touch_screen() {
        let ipad = DeviceHints {
            max_touch_points: 5,
            screen_short_edge: 820.0,
            ..hints("Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15")
        };
        assert!(is_mobile(ipad));
        // A compact touch laptop keeps its desktop user agent.
        let laptop = DeviceHints {
            max_touch_points: 10,
            screen_short_edge: 768.0,
            ..hints("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36")
        };
        assert!(!is_mobile(laptop));
    }

    #[test]
    fn a_missing_screen_or_touch_count_is_not_mobile() {
        assert!(!is_mobile(hints(
            "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36"
        )));
        let no_screen = DeviceHints {
            max_touch_points: 5,
            screen_short_edge: 0.0,
            ..hints("Mozilla/5.0 (X11; Linux x86_64)")
        };
        assert!(!is_mobile(no_screen));
    }

    #[test]
    fn the_host_build_answers_from_its_own_target() {
        // The tests run on a desktop host, where detection must stay off.
        assert_eq!(
            detect(),
            cfg!(any(target_os = "ios", target_os = "android"))
        );
    }
}
