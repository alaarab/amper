//! Runtime property playback. Bind node and field names in the game's scene
//! adapter. The callback receives all channels together in inspector units.
use amper_assets::{ClipMarkers, tracks::Target};
use amper_client_core::Error;

/// Sample a whole pose at a fractional frame. A game can stage the writes
/// and publish them together after all its bindings have succeeded.
pub fn sample(
    clip: &ClipMarkers,
    frame: f32,
    mut bind: impl FnMut(&Target, &[f64]) -> Result<(), Error>,
) -> Result<(), Error> {
    if !frame.is_finite() {
        return Err("Invalid property playhead".into());
    }
    for track in &clip.tracks {
        let n = track
            .keys
            .first()
            .ok_or("Empty property track")?
            .values
            .len();
        let mut values = [0.; 4];
        let channels = values.get_mut(..n).ok_or("Invalid property width")?;
        for (i, v) in channels.iter_mut().enumerate() {
            *v = track
                .sample(frame, i)
                .filter(|v| v.is_finite())
                .ok_or("Invalid property sample")?;
        }
        bind(&track.target, channels)?;
    }
    Ok(())
}

/// Advance a scene clock in seconds. A non-looping clip holds its final key.
pub fn advance(clip: &ClipMarkers, fps: u16, frame: f32, dt: f32) -> f32 {
    let end = clip.frames as f32;
    let next = (frame + dt * f32::from(fps)).max(0.);
    if clip.looped && next > end && end > 0. {
        next % end
    } else {
        next.min(end)
    }
}

#[test]
fn game_can_bind_a_property_without_the_editor() -> Result<(), Error> {
    let data=amper_assets::AnimSidecar::from_json(br#"{"fps":30,"version":2,"clips":{"run":{"frames":30,"tracks":[{"node":"lamp","component":"Light","property":"power","mode":"Linear","keys":[{"frame":0,"values":[0],"ease":1},{"frame":30,"values":[1],"ease":1}]}]}}}"#)?;
    let clip = &data.clips["run"];
    let mut power = 0.;
    sample(clip, advance(clip, data.fps, 0., 0.5), |binding, values| {
        assert_eq!(binding.property, "power");
        power = values[0];
        Ok(())
    })?;
    assert_eq!(power, 0.5);
    assert_eq!(advance(clip, data.fps, 29., 1.), 30.);
    Ok(())
}
