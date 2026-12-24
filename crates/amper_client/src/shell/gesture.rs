//! Which browser events count as the player's press, for the things a page may do only then.

/// Whether a trusted event of the kind `event` is one that browsers let a page start sound in.
///
/// The HTML standard names keydown, pointerdown of a mouse, pointerup of anything else, and
/// touchend. Safari opens sound for the touch events and clicks and did so before it had pointer
/// events. A click made by a screen reader comes without any of the others.
///
/// `key` is the key of a keyboard event. `pointer` is the pointer type of a pointer event or a
/// click, `None` where the browser gives none.
pub(super) fn counts(event: &str, key: Option<&str>, pointer: Option<&str>) -> bool {
    match event {
        // Escape is trusted but does not grant transient user activation.
        // Keep the one-shot fullscreen request for the next real gesture.
        "keydown" => key != Some("Escape"),
        // Mouse activation starts on press. Touch and pen activation start on release.
        "pointerdown" => pointer == Some("mouse"),
        "pointerup" => pointer != Some("mouse"),
        "touchend" => true,
        // A mouse's press already counted. Its click ends the same gesture.
        "click" => pointer != Some("mouse"),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::counts;

    #[test]
    fn each_input_counts_at_the_events_browsers_accept() {
        let counted = |events: &[&'static str], pointer| -> Vec<&'static str> {
            events
                .iter()
                .copied()
                .filter(|event| counts(event, None, pointer))
                .collect()
        };
        let mouse = ["pointerdown", "pointerup", "click"];
        assert_eq!(counted(&mouse, Some("mouse")), ["pointerdown"]);
        let finger = ["pointerdown", "pointerup", "touchend", "click"];
        assert_eq!(
            counted(&finger, Some("touch")),
            ["pointerup", "touchend", "click"]
        );
        // A click without a pointer: an older Safari, or a screen reader.
        assert_eq!(counted(&["click"], None), ["click"]);
        assert_eq!(counted(&["click"], Some("")), ["click"]);
        assert!(counts("keydown", Some("Enter"), None));
        assert!(!counts("keydown", Some("Escape"), None));
        assert!(!counts("pointercancel", None, Some("touch")));
    }
}
