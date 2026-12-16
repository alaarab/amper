//! Scheduling animation markers relative to clip entry.
use crate::{AnimSidecar, ClipMarkers};
use amper_client_core::Error;

/// An occurrence measured from clip entry, before any looping.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ClipEvent<'a> {
    /// Event name borrowed from the clip's sidecar marker.
    pub name: &'a str,
    /// Fraction of the authored frame span, inclusive of both endpoints.
    pub normalized: f32,
    /// First tick at or after this event. The entry sample is tick zero.
    pub tick: u64,
}

impl AnimSidecar {
    /// Schedule a forward play from frame zero. Equal frames keep author order.
    /// Fails for missing clips, invalid timing or ticks outside the u64 range.
    pub fn clip_events(&self, id: &str, hz: u32, speed: f32) -> Result<Vec<ClipEvent<'_>>, Error> {
        if hz == 0 || self.fps == 0 || !speed.is_finite() || speed <= 0.0 {
            return Err(
                "event timing requires positive tick rate, fps and finite positive speed".into(),
            );
        }
        let clip = self
            .clips
            .get(id)
            .ok_or_else(|| format!("missing clip {id}"))?;
        let events = clip.checked_events(id, clip.frames as f32)?;
        events
            .into_iter()
            .map(|event| {
                // Widen before arithmetic. Both targets use IEEE binary64 division and ceil.
                let tick = (f64::from(event.frame) * f64::from(hz)
                    / (f64::from(self.fps) * f64::from(speed)))
                .ceil();
                if tick >= u64::MAX as f64 {
                    return Err(format!("{id}: event tick overflow").into());
                }
                Ok(ClipEvent {
                    name: &event.name,
                    normalized: event.frame / clip.frames.max(1) as f32,
                    tick: tick as u64,
                })
            })
            .collect()
    }

    /// Check against the actual clip duration, which may end between samples.
    pub fn validate_events(&self, id: &str, duration: f32) -> Result<(), Error> {
        if let Some(clip) = self.clips.get(id) {
            let end = duration * f32::from(self.fps);
            // Round-trip authored frame boundaries through f32 seconds.
            let end = if end.round() / f32::from(self.fps) == duration {
                end.round()
            } else {
                end
            };
            clip.checked_events(id, end.min(clip.frames as f32))?;
        }
        Ok(())
    }
}

impl ClipMarkers {
    pub(crate) fn checked_events(&self, id: &str, end: f32) -> Result<Vec<&crate::Marker>, Error> {
        let mut events: Vec<_> = self.events.iter().collect();
        events.sort_by(|a, b| a.frame.total_cmp(&b.frame));
        let mut names = std::collections::BTreeSet::new();
        let mut previous = None;
        for event in &events {
            let crate::Marker { name, frame } = *event;
            if name.trim().is_empty() || !frame.is_finite() || *frame < 0.0 {
                return Err(format!("{id}: invalid event {name:?} at frame {frame}").into());
            }
            if *frame > end {
                return Err(
                    format!("{id}: event {name:?} at frame {frame} past clip end {end}").into(),
                );
            }
            if previous != Some(*frame) {
                names.clear();
                previous = Some(*frame);
            }
            if !names.insert(name) {
                return Err(format!("{id}: duplicate event {name:?} at frame {frame}").into());
            }
        }
        Ok(events)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fractional_frames_and_tick_boundaries() {
        let data = AnimSidecar::from_json(br#"{"version":1,"fps":30,"clips":{"swing":{"frames":30,"events":[
            {"name":"release","frame":30},{"name":"hit","frame":21},{"name":"cast_point","frame":0},
            {"name":"footstep","frame":1.25},{"name":"spark","frame":21},{"name":"footstep","frame":21.001}]}}}"#).unwrap();
        for (hz, speed, ticks) in [
            (60, 1.0, [0, 3, 42, 42, 43, 60]),
            (60, 1.5, [0, 2, 28, 28, 29, 40]),
            (25, 0.5, [0, 3, 35, 35, 36, 50]),
        ] {
            let events = data.clip_events("swing", hz, speed).unwrap();
            assert_eq!(events.iter().map(|e| e.tick).collect::<Vec<_>>(), ticks);
            assert_eq!(events[2].name, "hit");
            assert_eq!(events[2].normalized, 0.7);
            assert_eq!(events[5].normalized, 1.0);
        }
        for speed in [0.0, -1.0, f32::NAN, f32::INFINITY, f32::MIN_POSITIVE] {
            assert!(data.clip_events("swing", 60, speed).is_err());
        }
        assert!(data.clip_events("swing", 0, 1.0).is_err());
        assert!(data.clip_events("missing", 60, 1.0).is_err());
    }
}
