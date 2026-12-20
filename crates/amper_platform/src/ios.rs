//! UIKit geometry for the winit Metal drawable. Touch locations are relative
//! to the full view. Winit 0.30's inner rectangle excludes the unsafe edges.

/// Logical insets in top, right, bottom, left order. Query each frame since
/// UIKit can change an inset without resizing the window.
#[cfg(target_os = "ios")]
pub fn safe_area(window: &winit::window::Window) -> [f32; 4] {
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
