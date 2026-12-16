//! Displayed motion, sampled after the final procedural pose.

use std::io::{self, Write};

use glam::Vec3;

use crate::{ClipId, RigId};

/// Motion measured after a rig’s procedural pose edits.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Motion {
    /// Rig that produced the sample.
    pub rig: RigId,
    /// Root position in metres.
    pub root: Vec3,
    /// Root heading in radians around the Y axis.
    pub yaw: f32,
    /// Pelvis position in metres, falling back to the root without bound feet.
    pub hip: Vec3,
    /// The ankle and ball for each foot in world space.
    pub feet: [[Vec3; 2]; 2],
    /// Left and right foot lock strengths from 0 (free) to 1 (locked).
    pub lock_weights: [f32; 2],
    /// Selected base-layer clip, if any.
    pub clip: Option<ClipId>,
    /// Sample time within the base clip in seconds.
    pub clip_seconds: f32,
    /// Nonnegative movement speed in metres per second from the graph parameter or root velocity.
    pub speed: f32,
    /// Largest local joint rotation since the previous evaluation, in degrees from 0 to 180.
    pub bone_step_degrees: f32,
    /// Zero-based bone index for the largest rotation, or 0 if no rotation was measured.
    pub bone: usize,
    /// Distance the pelvis moved since the previous evaluation in metres, initially zero.
    pub hip_step: f32,
    /// Whether any layer is inside its clip’s strike interval.
    pub strike: bool,
}

/// CSV column names for rows written by `Motion::write_csv`.
pub const BONES_HEADER: &str = concat!(
    "time_s,move,clip,clip_s,speed_m_s,aim_deg,root_x,root_y,root_z,hip_x,hip_y,hip_z,",
    "ankle_l_x,ankle_l_y,ankle_l_z,ball_l_x,ball_l_y,ball_l_z,",
    "ankle_r_x,ankle_r_y,ankle_r_z,ball_r_x,ball_r_y,ball_r_z,",
    "lock_l,lock_r,slip_l,slip_r,max_bone,rotation_step_deg,hip_step_m"
);

impl Motion {
    /// Writes one row with time in seconds and left and right slip as ratios to reference
    /// speed. Missing ratios become `-1` and text fields are written without escaping.
    ///
    /// # Errors
    /// Returns the first error from the output writer.
    pub fn write_csv(
        &self,
        out: &mut impl Write,
        time: f64,
        movement: &str,
        clip: &str,
        bone: &str,
        slip: [Option<f32>; 2],
    ) -> io::Result<()> {
        write!(
            out,
            "{time:.6},{movement},{clip},{:.6},{:.6},{:.4}",
            self.clip_seconds,
            self.speed,
            self.yaw.to_degrees()
        )?;
        for v in [
            self.root,
            self.hip,
            self.feet[0][0],
            self.feet[0][1],
            self.feet[1][0],
            self.feet[1][1],
        ] {
            write!(out, ",{:.6},{:.6},{:.6}", v.x, v.y, v.z)?;
        }
        writeln!(
            out,
            ",{:.4},{:.4},{:.4},{:.4},{bone},{:.4},{:.6}",
            self.lock_weights[0],
            self.lock_weights[1],
            slip[0].unwrap_or(-1.0),
            slip[1].unwrap_or(-1.0),
            self.bone_step_degrees,
            self.hip_step
        )
    }
}

/// Drawn and simulated root positions for the same rig at a presentation sample.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct DrawnRoot {
    /// Sample time in seconds.
    pub time: f64,
    /// Rig being compared.
    pub rig: RigId,
    /// Displayed root position in world metres.
    pub drawn: Vec3,
    /// Simulation root position in world metres.
    pub simulated: Vec3,
    /// Simulation tick shown on screen, including any fractional tick.
    pub tick: f64,
    /// Whether hit stop slowed or paused the rig at this sample.
    pub hit_stop: bool,
}

impl DrawnRoot {
    /// CSV column names for rows written by `DrawnRoot::write_csv`.
    pub const HEADER: &str =
        "time_s,rig,drawn_x,drawn_y,drawn_z,sim_x,sim_y,sim_z,drawn_tick,hit_stop";

    /// Writes one line comparing the drawn and simulated roots.
    ///
    /// # Errors
    /// Returns the first error from the output writer.
    pub fn write_csv(&self, out: &mut impl Write) -> io::Result<()> {
        let Self {
            time,
            rig,
            drawn,
            simulated,
            tick,
            hit_stop,
        } = *self;
        writeln!(
            out,
            "{time:.6},{},{:.6},{:.6},{:.6},{:.6},{:.6},{:.6},{tick:.6},{hit_stop}",
            rig.0, drawn.x, drawn.y, drawn.z, simulated.x, simulated.y, simulated.z
        )
    }
}
