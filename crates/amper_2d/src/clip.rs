//! Sprite animation with a duration and an event for each frame.
use crate::Sprite2D;
use serde::{Deserialize, Serialize};

/// One step of a [`SpriteClip2D`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ClipFrame2D {
    /// Cell of the sheet, counted from zero along the rows. Cells can repeat and come in any order.
    pub cell: u32,
    /// Display duration in milliseconds.
    pub ms: u32,
    /// Name that [`SpriteClip2D::events`] reports when this frame starts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event: Option<String>,
}

/// Plays cells of a sprite sheet, each for its own time. Use [`AnimatedSprite2D`](crate::AnimatedSprite2D) for a
/// steady frame rate.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SpriteClip2D {
    /// First cell of the sheet and drawing settings shared across frames.
    pub sprite: Sprite2D,
    /// Cells per row, treating zero as one.
    pub columns: u32,
    /// Frames in playback order. The clip draws the first cell of the sheet when this is empty.
    pub frames: Vec<ClipFrame2D>,
    /// Start again after the last frame instead of holding it.
    pub looping: bool,
}
impl SpriteClip2D {
    fn period(&self) -> u64 {
        self.frames.iter().map(|f| u64::from(f.ms)).sum()
    }
    /// Length of one pass in seconds.
    pub fn duration(&self) -> f32 {
        seconds_at(self.period() as f64)
    }
    /// Selects the sprite at elapsed seconds, treating negative time as zero.
    pub fn at(&self, seconds: f32) -> Sprite2D {
        let period = self.period();
        let mut time = milliseconds(seconds);
        if self.looping && period > 0 {
            time %= period as f64;
        }
        let frame = self
            .frames
            .iter()
            .find(|frame| {
                let current = time < f64::from(frame.ms);
                time -= f64::from(frame.ms);
                current
            })
            .or(self.frames.last());
        self.sprite
            .sheet_cell(frame.map_or(0, |f| f.cell), self.columns)
    }
    /// Events of the frames that start at or after `from` and before `to`, in playback order. Pass the elapsed
    /// seconds of the previous and the current update. Each start is then reported once, also in every loop
    /// of a long step.
    pub fn events(&self, from: f32, to: f32) -> impl Iterator<Item = &str> {
        let (from, to) = (milliseconds(from), milliseconds(to));
        let period = self.period();
        let loops = if from >= to || period == 0 {
            0..0
        } else if self.looping {
            (from / period as f64) as u64..(to / period as f64) as u64 + 1
        } else {
            0..1
        };
        loops.flat_map(move |pass| {
            self.frames
                .iter()
                .scan(pass * period, |start, frame| {
                    let at = *start as f64;
                    *start += u64::from(frame.ms);
                    Some((at, frame))
                })
                .filter(move |(at, _)| (from..to).contains(at))
                .filter_map(|(_, frame)| frame.event.as_deref())
        })
    }
}
fn seconds_at(ms: f64) -> f32 {
    (ms / 1000.) as f32
}

fn milliseconds(seconds: f32) -> f64 {
    let ms = f64::from(if seconds > 0. { seconds } else { 0. }) * 1000.;
    let boundary = ms.round();
    // Snap only the f32 representing the boundary. Its neighbours stay on their own sides.
    if seconds_at(boundary) == seconds {
        boundary
    } else {
        ms
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Vec2;

    fn swing(looping: bool) -> SpriteClip2D {
        serde_json::from_value(serde_json::json!({
            "sprite": {
                "region": [[8, 0], [8, 8]], "size": [8, 8], "pivot": [0.5, 0.5],
                "tint": [1, 1, 1, 1], "normals": false
            },
            "columns": 2,
            "frames": [
                {"cell": 0, "ms": 500},
                {"cell": 3, "ms": 125, "event": "hit"},
                {"cell": 1, "ms": 375, "event": "step"}
            ],
            "looping": looping
        }))
        .unwrap()
    }
    #[test]
    fn frames_keep_their_own_time() {
        let origin = |clip: &SpriteClip2D, t| clip.at(t).region[0];
        for looping in [false, true] {
            let clip = swing(looping);
            assert_eq!(clip.duration(), 1.);
            assert_eq!(origin(&clip, -1.), Vec2::new(8., 0.));
            assert_eq!(origin(&clip, 0.49), Vec2::new(8., 0.));
            assert_eq!(origin(&clip, 0.5), Vec2::new(16., 8.));
            assert_eq!(origin(&clip, 0.625), Vec2::new(16., 0.));
        }
        assert_eq!(origin(&swing(false), 1.5), Vec2::new(16., 0.));
        assert_eq!(origin(&swing(true), 1.5), Vec2::new(16., 8.));
    }
    #[test]
    fn millisecond_boundaries_agree_for_frames_and_events() {
        for period in [30, 100] {
            let mut clip = swing(true);
            clip.frames[0].ms = 10;
            clip.frames[0].event = Some("start".into());
            clip.frames[1].ms = 10;
            clip.frames[2].ms = period - 20;
            let end = clip.duration();
            assert_ne!(clip.at(end.next_down()).region, clip.at(0.).region);
            assert_eq!(clip.at(end).region, clip.at(0.).region);
            assert_eq!(clip.at(0.01).region[0], Vec2::new(16., 8.));
            assert_eq!(
                clip.events(0., end).collect::<Vec<_>>(),
                ["start", "hit", "step"]
            );
            assert_eq!(
                clip.events(end, end.next_up()).collect::<Vec<_>>(),
                ["start"]
            );
            assert!(clip.events(end.next_down(), end).next().is_none());
        }
    }
    #[test]
    fn events_fire_once_per_pass() {
        let events = |looping, from, to| {
            let clip = swing(looping);
            clip.events(from, to).map(str::to_owned).collect::<Vec<_>>()
        };
        assert!(events(true, 0., 0.5).is_empty());
        assert_eq!(events(true, 0.5, 0.5625), ["hit"]);
        assert!(events(true, 0.5625, 0.5625).is_empty());
        assert_eq!(events(true, 0.5, 2.), ["hit", "step", "hit", "step"]);
        assert_eq!(events(true, 0.625, 1.5625), ["step", "hit"]);
        assert_eq!(events(false, 0., 9.), ["hit", "step"]);
        assert!(events(false, 1., 9.).is_empty());
    }
}
