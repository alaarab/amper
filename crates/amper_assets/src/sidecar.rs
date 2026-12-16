//! Animation sidecar data and validation for model clips.

use std::collections::BTreeMap;

use amper_client_core::Error;
use amper_client_core::glam::Vec3;
use serde::{Deserialize, Serialize};

/// Animation metadata shared by the clips in one model.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AnimSidecar {
    /// Schema version, either 1 or 2. JSON import requires version 2 for property tracks.
    pub version: u16,
    /// Sample rate in frames per second, from 1 through 240.
    pub fps: u16,
    /// Left and right foot bone names, in that order.
    #[serde(default)]
    pub feet: Option<[String; 2]>,
    /// Left and right toe bone names, in that order.
    #[serde(default)]
    pub toes: Option<[String; 2]>,
    /// Clip metadata keyed by nonempty clip name.
    pub clips: BTreeMap<String, ClipMarkers>,
}

impl Default for AnimSidecar {
    fn default() -> Self {
        Self {
            version: 2,
            fps: 30,
            feet: None,
            toes: None,
            clips: BTreeMap::new(),
        }
    }
}

/// Motion, events and property tracks for one clip in the sidecar's time base.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ClipMarkers {
    /// Clip duration in frames. Frame positions range from zero through this value.
    pub frames: u32,
    /// Property tracks, with at most one track per target.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tracks: Vec<crate::tracks::ValueTrack>,
    /// Whether playback repeats at the end of the clip.
    #[serde(rename = "loop")]
    pub looped: bool,
    /// Root displacement over the clip in metres.
    pub root_travel: Option<Vec3>,
    /// Nonnegative ground speed in metres per second at normal playback.
    pub cycle_speed: Option<f32>,
    /// Contact intervals by bone name, each given as ordered start and end frames.
    pub contacts: BTreeMap<String, Vec<[f32; 2]>>,
    /// Named events at possibly fractional frames in the clip.
    pub events: Vec<Marker>,
    /// Start and end frames of the strike window, in ascending order or equal.
    pub strike: Option<[f32; 2]>,
    /// Phase of the destination run cycle, when supplied by the exporter.
    pub run_phase: Option<f32>,
}

/// A named event at a single point in a clip.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Marker {
    /// Nonblank event name, unique at this frame within the clip.
    pub name: String,
    /// Zero-based, fractional frames are allowed.
    pub frame: f32,
}

impl AnimSidecar {
    pub(crate) fn heap_bytes(&self) -> usize {
        use amper_client_core::vec_bytes;

        self.feet
            .iter()
            .chain(&self.toes)
            .flatten()
            .map(String::capacity)
            .sum::<usize>()
            + self
                .clips
                .iter()
                .map(|(name, clip)| {
                    size_of::<(String, ClipMarkers)>()
                        + name.capacity()
                        + vec_bytes(&clip.events)
                        + vec_bytes(&clip.tracks)
                        + clip
                            .tracks
                            .iter()
                            .map(|t| {
                                t.target.node.capacity()
                                    + t.target.property.capacity()
                                    + t.target.component.as_ref().map_or(0, String::capacity)
                                    + vec_bytes(&t.keys)
                                    + t.keys
                                        .iter()
                                        .map(|k| vec_bytes(&k.values) + vec_bytes(&k.handles))
                                        .sum::<usize>()
                            })
                            .sum::<usize>()
                        + clip
                            .events
                            .iter()
                            .map(|marker| marker.name.capacity())
                            .sum::<usize>()
                        + clip
                            .contacts
                            .iter()
                            .map(|(name, spans)| {
                                size_of::<(String, Vec<[f32; 2]>)>()
                                    + name.capacity()
                                    + vec_bytes(spans)
                            })
                            .sum::<usize>()
                })
                .sum::<usize>()
    }

    /// Parses and validates a JSON sidecar, upgrading version 1 to version 2.
    ///
    /// # Errors
    ///
    /// Returns an error for malformed JSON, unsupported versions or rates,
    /// invalid clip metadata or tracks, or tracks in version 1.
    pub fn from_json(bytes: &[u8]) -> Result<Self, Error> {
        amper_client_core::heap_scope!(Assets);
        let mut sidecar: Self = serde_json::from_slice(bytes)?;
        // Version one omitted tracks. Serde supplies the empty list.
        if sidecar.version == 1 {
            if sidecar.clips.values().any(|clip| !clip.tracks.is_empty()) {
                return Err("Property tracks require version 2".into());
            }
            sidecar.version = 2;
        }
        sidecar.validate()?;
        Ok(sidecar)
    }

    pub(crate) fn validate(&self) -> Result<(), Error> {
        if !matches!(self.version, 1 | 2) || !(1..=240).contains(&self.fps) {
            return Err("unsupported animation sidecar version or sample rate".into());
        }
        for (name, clip) in &self.clips {
            let frame = |frame: f32| (0.0..=clip.frames as f32).contains(&frame);
            let interval = |span: &[f32; 2]| frame(span[0]) && frame(span[1]) && span[0] <= span[1];
            clip.checked_events(name, clip.frames as f32)?;
            let mut targets = std::collections::BTreeSet::new();
            if clip
                .tracks
                .iter()
                .any(|t| !targets.insert(&t.target) || !t.valid(clip.frames))
            {
                return Err(format!("invalid property tracks for {name}").into());
            }
            if name.is_empty()
                || clip.strike.as_ref().is_some_and(|span| !interval(span))
                || clip.contacts.values().flatten().any(|span| !interval(span))
                || clip.cycle_speed.is_some_and(|v| !v.is_finite() || v < 0.0)
                || clip.root_travel.is_some_and(|v| !v.is_finite())
                || clip.run_phase.is_some_and(|v| !(0.0..=1.0).contains(&v))
            {
                return Err(format!("invalid animation markers for {name}").into());
            }
        }
        Ok(())
    }

    /// Converts Blender's one-based frame markers into the engine sidecar.
    pub fn from_export_report(bytes: &[u8]) -> Result<Self, Error> {
        amper_client_core::heap_scope!(Assets);
        let report: ExportReport = serde_json::from_slice(bytes)?;
        let mut sidecar = Self {
            feet: report.feet,
            toes: report.toes,
            ..Self::default()
        };
        for (name, exported) in report.clips {
            let mut clip = ClipMarkers {
                frames: exported.frames,
                looped: exported.looped,
                strike: exported.strike_frames.map(|span| span.map(export_frame)),
                root_travel: exported.root_travel,
                cycle_speed: exported.cycle_speed,
                run_phase: exported.run_phase,
                ..ClipMarkers::default()
            };
            let mut events = exported.locomotion_markers;
            for (event, frames) in [
                ("contact_l", exported.contact_l),
                ("contact_r", exported.contact_r),
                ("toe_off_l", exported.toe_off_l),
                ("toe_off_r", exported.toe_off_r),
            ] {
                if let Some(frames) = frames {
                    events.entry(event.into()).or_insert_with(|| match frames {
                        ExportFrames::One(frame) => vec![frame],
                        ExportFrames::Many(frames) => frames,
                    });
                }
            }
            for (event, frame) in [
                ("anticipation", exported.anticipation_frame),
                ("release", exported.release_frame),
                ("impact", exported.impact_frame),
                ("recovery", exported.recovery_frame),
                ("accent", exported.accent_frame),
                ("rebound", exported.rebound_frame),
                ("settle", exported.settle_frame),
                ("run_phase", exported.run_phase_frame),
                ("landing", exported.landing.or(exported.landing_frame)),
                ("idle_match", exported.idle_match),
            ] {
                if let Some(frame) = frame {
                    events.entry(event.into()).or_insert_with(|| vec![frame]);
                }
            }
            for (event, frames) in &events {
                clip.events.extend(frames.iter().map(|&frame| Marker {
                    name: event.clone(),
                    frame: export_frame(frame),
                }));
            }
            for (index, side) in ["l", "r"].into_iter().enumerate() {
                let mut transitions = Vec::new();
                for (event, planted) in [("contact", true), ("toe_off", false)] {
                    if let Some(frames) = events.get(&format!("{event}_{side}")) {
                        transitions
                            .extend(frames.iter().map(|&frame| (export_frame(frame), planted)));
                    }
                }
                clip.events
                    .extend(transitions.iter().filter(|(_, planted)| *planted).map(
                        |&(frame, _)| Marker {
                            name: format!("footstep_{side}"),
                            frame,
                        },
                    ));
                if let Some(feet) = &sidecar.feet
                    && let Some(intervals) = contact_intervals(&mut transitions, &clip)
                {
                    clip.contacts.insert(feet[index].clone(), intervals);
                }
            }
            clip.events.sort_by(|a, b| {
                a.frame
                    .total_cmp(&b.frame)
                    .then_with(|| a.name.cmp(&b.name))
            });
            clip.events.dedup();
            sidecar.clips.insert(name, clip);
        }
        sidecar.validate()?;
        Ok(sidecar)
    }
}

fn export_frame(frame: f32) -> f32 {
    frame - 1.0
}

fn contact_intervals(transitions: &mut [(f32, bool)], clip: &ClipMarkers) -> Option<Vec<[f32; 2]>> {
    transitions.sort_by(|a, b| a.0.total_cmp(&b.0));
    let first = transitions.first()?.1;
    let initially_planted = if clip.looped {
        transitions.last()?.1
    } else {
        !first
    };
    let mut start = initially_planted.then_some(0.0);
    let mut intervals = Vec::new();
    for &(frame, planted) in transitions.iter() {
        if planted {
            start.get_or_insert(frame);
        } else if let Some(start) = start.take() {
            intervals.push([start, frame]);
        }
    }
    if let Some(start) = start {
        intervals.push([start, clip.frames.saturating_sub(1) as f32]);
    }
    Some(intervals)
}

#[derive(Deserialize)]
struct ExportReport {
    feet: Option<[String; 2]>,
    toes: Option<[String; 2]>,
    clips: BTreeMap<String, ExportClip>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct ExportClip {
    frames: u32,
    #[serde(rename = "loop")]
    looped: bool,
    locomotion_markers: BTreeMap<String, Vec<f32>>,
    run_phase: Option<f32>,
    run_phase_frame: Option<f32>,
    contact_l: Option<ExportFrames>,
    contact_r: Option<ExportFrames>,
    toe_off_l: Option<ExportFrames>,
    toe_off_r: Option<ExportFrames>,
    landing: Option<f32>,
    landing_frame: Option<f32>,
    idle_match: Option<f32>,
    anticipation_frame: Option<f32>,
    release_frame: Option<f32>,
    impact_frame: Option<f32>,
    recovery_frame: Option<f32>,
    accent_frame: Option<f32>,
    rebound_frame: Option<f32>,
    settle_frame: Option<f32>,
    strike_frames: Option<[f32; 2]>,
    root_travel: Option<Vec3>,
    cycle_speed: Option<f32>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum ExportFrames {
    One(f32),
    Many(Vec<f32>),
}
