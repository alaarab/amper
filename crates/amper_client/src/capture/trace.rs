//! Bounded per-frame measurements and CSV/JSON export.

use crate::{
    Error,
    anim::AnimFrameStats,
    clock::Instant,
    render::pipeline_stats::{FrameStage, FrameStats},
};
use serde::Serialize;
use std::{io::Write, path::Path};

/// Number of timed phases stored per frame.
pub const PHASES: usize = 9;

pub(crate) const RENDER_STAGES: [(&str, FrameStage); 9] = [
    ("prep", FrameStage::Prep),
    ("shadow", FrameStage::Shadow),
    ("opaque", FrameStage::Opaque),
    ("transparent", FrameStage::Transparent),
    ("vfx", FrameStage::Vfx),
    ("ui", FrameStage::Ui),
    ("post", FrameStage::Post),
    ("finish", FrameStage::Finish),
    ("submit", FrameStage::Submit),
];

#[derive(Clone, Copy, Debug)]
/// Measurements for one retained frame, with wall-clock timestamps relative to the trace origin
/// and logical time from the frame clock.
pub struct FrameRow {
    /// Zero-based index from the presentation clock.
    pub frame: u64,
    /// Wall-clock time since trace origin when this redraw started.
    pub start_ms: f64,
    /// Logical frame-clock time (`FrameTime::now`) for this redraw.
    pub time_s: f64,
    /// Input timestamp in milliseconds since trace origin.
    pub input_ms: f64,
    /// Elapsed milliseconds for each successive frame phase.
    pub phase_ms: [f64; PHASES],
    /// Presentation timestamp in milliseconds since trace origin, if recorded.
    pub present_ms: Option<f64>,
    /// Draw calls reported by the renderer.
    pub draws: usize,
    /// Instance count in the main scene.
    pub instances: usize,
    /// Bytes of skinning palette data reported by rendering.
    pub palette_bytes: usize,
    /// Model uploads reported during rendering.
    pub model_uploads: usize,
    /// Active visual effect instances sampled during the frame.
    pub vfx_instances: usize,
    /// Interface quads counted for this frame.
    pub ui_quads: usize,
    /// Allocation counts per phase when a counter is installed.
    pub allocations: Option<[u64; PHASES]>,
    /// Scene resolution multiplier relative to the output size.
    pub render_scale: f32,
    /// Detailed renderer workload and stage measurements.
    pub render: FrameStats,
    /// Animation workload measured for this frame.
    pub anim: AnimFrameStats,
}

impl FrameRow {
    fn new() -> Self {
        Self {
            frame: 0,
            start_ms: 0.0,
            time_s: 0.0,
            input_ms: 0.0,
            phase_ms: [0.0; PHASES],
            present_ms: None,
            draws: 0,
            instances: 0,
            palette_bytes: 0,
            model_uploads: 0,
            vfx_instances: 0,
            ui_quads: 0,
            allocations: None,
            render_scale: 1.0,
            render: FrameStats::default(),
            anim: AnimFrameStats::default(),
        }
    }
}

#[derive(Default)]
/// Bounded frame log with pacing statistics and export support.
pub struct Traces {
    rows: Vec<FrameRow>,
    origin: Option<Instant>,
    dropped: u64,
    allocation_counter: Option<fn() -> u64>,
    adapter: Option<String>,
    backend: Option<String>,
    requested_present: Option<String>,
    effective_present: Option<String>,
    target_hz: Option<f64>,
    gpu_memory: Option<crate::gpu_memory::GpuMemory>,
}

impl Traces {
    /// Reserve storage for frame samples. Zero capacity disables collection.
    ///
    /// # Panics
    ///
    /// Panics if the requested storage exceeds the vector size limit.
    pub fn new(capacity: usize) -> Self {
        Self {
            rows: Vec::with_capacity(capacity),
            origin: (capacity > 0).then(Instant::now),
            ..Default::default()
        }
    }

    /// Completed samples in recording order, excluding refused frames.
    pub fn rows(&self) -> &[FrameRow] {
        &self.rows
    }
    /// Count of frames skipped after storage filled.
    pub fn dropped(&self) -> u64 {
        self.dropped
    }

    /// Install a monotonically increasing allocation count for the frame thread.
    /// The allocator remains the caller's, so typical clients need no global allocator.
    pub fn set_allocation_counter(&mut self, count: fn() -> u64) {
        self.allocation_counter = Some(count);
    }

    /// Set the target frames per second, clearing it for nonpositive or nonfinite values.
    pub fn set_target_hz(&mut self, hz: f64) {
        self.target_hz = (hz.is_finite() && hz > 0.0).then_some(hz);
    }

    pub(crate) fn set_adapter(&mut self, backend: String, adapter: String) {
        self.backend = Some(backend);
        self.adapter = Some(adapter);
    }

    /// Records what the GPU allocator held, for the summary. The shell reads it once, on exit.
    pub fn set_gpu_memory(&mut self, memory: Option<crate::gpu_memory::GpuMemory>) {
        self.gpu_memory = memory;
    }

    pub(crate) fn set_present(
        &mut self,
        requested: impl Into<String>,
        effective: impl Into<String>,
    ) {
        self.requested_present = Some(requested.into());
        self.effective_present = Some(effective.into());
    }

    pub(crate) fn start(&mut self) -> Option<FrameSpan> {
        let origin = self.origin?;
        if self.rows.len() == self.rows.capacity() {
            self.dropped += 1;
            return None;
        }
        let now = Instant::now();
        let mut row = FrameRow::new();
        row.start_ms = ms(now, origin);
        row.allocations = self.allocation_counter.map(|_| [0; PHASES]);
        Some(FrameSpan {
            origin,
            last: now,
            count: self.allocation_counter,
            last_count: self.allocation_counter.map_or(0, |count| count()),
            row,
        })
    }

    pub(crate) fn finish(&mut self, span: FrameSpan) {
        self.rows.push(span.row);
    }

    /// The buffered rows as CSV text, the same serializer as `frames.csv`.
    pub fn csv(&self) -> Result<String, Error> {
        let mut out = Vec::new();
        self.write_csv(&mut out)?;
        Ok(String::from_utf8_lossy(&out).into_owned())
    }

    /// Stream column headers and retained frame rows as CSV.
    ///
    /// # Errors
    ///
    /// Propagates output failures.
    pub fn write_csv(&self, mut out: impl Write) -> Result<(), Error> {
        write!(out, "frame,start_ms,time_s,input_ms")?;
        for i in 1..=PHASES {
            write!(out, ",phase_{i}_ms")?;
        }
        write!(
            out,
            ",present_ms,draws,instances,palette_bytes,model_uploads,vfx_instances,ui_quads"
        )?;
        for i in 1..=PHASES {
            write!(out, ",phase_{i}_allocations")?;
        }
        write!(
            out,
            ",render_scale,instanced_draws,pipeline_switches,bind_group_switches,state_calls,state_calls_forwarded,uniform_bytes,instance_bytes"
        )?;
        for (name, _) in RENDER_STAGES {
            write!(out, ",render_{name}_ms")?;
        }
        writeln!(
            out,
            ",anim_rigs,anim_sample_ms,anim_blend_ms,anim_ik_ms,anim_total_ms,model_upload_ms,pipelines,pipeline_ms"
        )?;
        for row in &self.rows {
            write!(
                out,
                "{},{:.6},{},{:.6}",
                row.frame, row.start_ms, row.time_s, row.input_ms
            )?;
            for phase in row.phase_ms {
                write!(out, ",{phase:.6}")?;
            }
            write!(out, ",")?;
            if let Some(time) = row.present_ms {
                write!(out, "{time:.6}")?;
            }
            write!(
                out,
                ",{},{},{},{},{},{}",
                row.draws,
                row.instances,
                row.palette_bytes,
                row.model_uploads,
                row.vfx_instances,
                row.ui_quads
            )?;
            for i in 0..PHASES {
                write!(out, ",")?;
                if let Some(allocations) = row.allocations {
                    write!(out, "{}", allocations[i])?;
                }
            }
            write!(
                out,
                ",{:.3},{},{},{},{},{},{},{}",
                row.render_scale,
                row.render.instanced_draws,
                row.render.pipeline_switches,
                row.render.bind_group_switches,
                row.render.state_calls,
                row.render.state_calls_forwarded,
                row.render.uploads.uniform_bytes,
                row.render.uploads.instance_bytes,
            )?;
            for (_, stage) in RENDER_STAGES {
                write!(out, ",{:.6}", row.render.cpu_ms(stage))?;
            }
            writeln!(
                out,
                ",{},{:.6},{:.6},{:.6},{:.6},{:.6},{},{:.6}",
                row.anim.rigs,
                row.anim.sample_ms,
                row.anim.blend_ms,
                row.anim.ik_ms,
                row.anim.total_ms,
                row.render.model_upload_ms,
                row.render.pipelines,
                row.render.pipeline_ms,
            )?;
        }
        Ok(())
    }

    /// Compute phase distributions over all retained frames and pacing between consecutive
    /// recorded presentations.
    pub fn summary(&self) -> Summary<'_> {
        let interval = self.target_hz.map(|hz| 1_000.0 / hz);
        let mut present_intervals = self
            .rows
            .iter()
            .filter_map(|row| row.present_ms)
            .zip(self.rows.iter().filter_map(|row| row.present_ms).skip(1))
            .map(|(a, b)| b - a)
            .collect::<Vec<_>>();
        let mean = (!present_intervals.is_empty())
            .then(|| present_intervals.iter().sum::<f64>() / present_intervals.len() as f64);
        let intervals = Percentiles::of(&mut present_intervals);
        let per_phase = std::array::from_fn(|i| {
            let mut samples: Vec<_> = self.rows.iter().map(|row| row.phase_ms[i]).collect();
            Percentiles::of(&mut samples)
        });
        Summary {
            frames: self.rows.len(),
            dropped_frames: self.dropped,
            target_hz: self.target_hz,
            target_interval_ms: interval,
            mean_ms: mean,
            p50_ms: intervals.p50_ms,
            p99_ms: intervals.p99_ms,
            max_ms: present_intervals.last().copied(),
            startup_ms: self.rows.iter().find_map(|row| row.present_ms),
            startup_origin: "shell_entry",
            frames_over_1_5x_target: interval.map(|ms| {
                present_intervals
                    .iter()
                    .filter(|&&dt| dt > ms * 1.5)
                    .count()
            }),
            per_phase,
            wgpu_backend: self.backend.as_deref(),
            adapter: self.adapter.as_deref(),
            requested_present: self.requested_present.as_deref(),
            effective_present: self.effective_present.as_deref(),
            gpu_memory: self.gpu_memory.as_ref(),
        }
    }

    /// Create the directory and write `frames.csv` and `summary.json`, replacing previous
    /// exports.
    ///
    /// # Errors
    ///
    /// Propagates directory, file, serialization and flush failures.
    pub fn save(&self, directory: &Path) -> Result<(), Error> {
        use std::{
            fs::{File, create_dir_all},
            io::BufWriter,
        };
        create_dir_all(directory)?;
        let mut frames = BufWriter::new(File::create(directory.join("frames.csv"))?);
        self.write_csv(&mut frames)?;
        frames.flush()?;
        let mut summary = BufWriter::new(File::create(directory.join("summary.json"))?);
        serde_json::to_writer_pretty(&mut summary, &self.summary())?;
        summary.flush()?;
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Serialize)]
/// Median and tail duration measurements, absent for empty samples.
pub struct Percentiles {
    /// Median sample duration in milliseconds.
    pub p50_ms: Option<f64>,
    /// 99th percentile duration in milliseconds.
    pub p99_ms: Option<f64>,
}

impl Percentiles {
    fn of(samples: &mut [f64]) -> Self {
        samples.sort_unstable_by(f64::total_cmp);
        let percentile = |fraction: f64| {
            samples
                .get(((samples.len() as f64 * fraction).ceil() as usize).saturating_sub(1))
                .copied()
        };
        Self {
            p50_ms: percentile(0.50),
            p99_ms: percentile(0.99),
        }
    }
}

#[derive(Debug, Serialize)]
/// Aggregate frame pacing, startup and graphics diagnostics for retained rows.
pub struct Summary<'a> {
    /// Number of retained frame rows.
    pub frames: usize,
    /// Frames refused because the trace buffer was full.
    pub dropped_frames: u64,
    /// Configured presentation goal in frames per second.
    pub target_hz: Option<f64>,
    /// Milliseconds per frame at the configured target rate.
    pub target_interval_ms: Option<f64>,
    /// Average presentation interval in milliseconds.
    pub mean_ms: Option<f64>,
    /// Median presentation interval in milliseconds.
    pub p50_ms: Option<f64>,
    /// 99th percentile presentation interval in milliseconds.
    pub p99_ms: Option<f64>,
    /// Longest interval between successive presentations in milliseconds.
    pub max_ms: Option<f64>,
    /// Milliseconds from trace origin to the first recorded presentation.
    pub startup_ms: Option<f64>,
    /// Label identifying the reference point for startup timing.
    pub startup_origin: &'static str,
    /// Presentation intervals exceeding 150 percent of the target duration when configured.
    pub frames_over_1_5x_target: Option<usize>,
    /// Duration percentiles for each measured phase across retained frames.
    pub per_phase: [Percentiles; PHASES],
    /// Graphics API reported for the adapter.
    pub wgpu_backend: Option<&'a str>,
    /// Graphics adapter name if supplied by the host.
    pub adapter: Option<&'a str>,
    /// Presentation preference requested before surface negotiation.
    pub requested_present: Option<&'a str>,
    /// Presentation mode actually selected for the surface.
    pub effective_present: Option<&'a str>,
    /// What the GPU allocator held when the run ended, where the backend reports it.
    pub gpu_memory: Option<&'a crate::gpu_memory::GpuMemory>,
}

pub(crate) struct FrameSpan {
    origin: Instant,
    last: Instant,
    count: Option<fn() -> u64>,
    last_count: u64,
    pub row: FrameRow,
}

impl FrameSpan {
    /// Record the input timestamp relative to trace origin.
    pub fn input(&mut self) {
        self.row.input_ms = ms(Instant::now(), self.origin);
    }

    /// Record time and optional allocation deltas since the previous phase boundary.
    ///
    /// # Panics
    ///
    /// Panics for indices outside one through `PHASES` inclusive.
    pub fn phase(&mut self, index: usize) {
        let now = Instant::now();
        self.row.phase_ms[index - 1] = ms(now, self.last);
        self.last = now;
        if let (Some(count), Some(allocations)) = (self.count, &mut self.row.allocations) {
            let next = count();
            allocations[index - 1] = next.saturating_sub(self.last_count);
            self.last_count = next;
        }
    }

    /// Mark the time of presentation relative to trace origin.
    pub fn presented(&mut self) {
        self.row.present_ms = Some(ms(Instant::now(), self.origin));
    }
}

pub(crate) fn phase(span: &mut Option<FrameSpan>, index: usize) {
    if let Some(span) = span {
        span.phase(index);
    }
}

fn ms(now: Instant, origin: Instant) -> f64 {
    now.duration_since(origin).as_secs_f64() * 1_000.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn csv_serializes_buffered_rows_at_round_trip_precision() {
        let mut traces = Traces::new(2);
        for (frame, time) in [(0, 1e-7), (1, 2e-7)] {
            let mut span = traces.start().expect("trace room");
            span.row.frame = frame;
            span.row.time_s = time;
            span.row.render.instanced_draws = 3;
            span.row
                .render
                .record_cpu(FrameStage::Shadow, std::time::Duration::from_micros(125));
            span.row
                .render
                .record_cpu(FrameStage::Submit, std::time::Duration::from_micros(450));
            span.row.anim.rigs = 36;
            span.row.anim.blend_ms = 0.25;
            traces.finish(span);
        }
        let csv = traces.csv().expect("serialize trace");
        let lines: Vec<_> = csv.lines().collect();
        assert_eq!(lines.len(), 3);
        assert!(lines[0].starts_with("frame,start_ms,time_s,input_ms"));
        let columns = lines[0].split(',').collect::<Vec<_>>();
        let mut previous = None;
        for (line, time) in lines[1..].iter().zip([1e-7, 2e-7]) {
            let serialized: f64 = line.split(',').nth(2).unwrap().parse().unwrap();
            assert_eq!(serialized, time);
            assert_ne!(previous, Some(serialized));
            previous = Some(serialized);
            let fields = line.split(',').collect::<Vec<_>>();
            assert_eq!(fields.len(), columns.len());
            let value = |name| fields[columns.iter().position(|&column| column == name).unwrap()];
            assert_eq!(value("instanced_draws"), "3");
            assert_eq!(value("render_shadow_ms"), "0.125000");
            assert_eq!(value("render_finish_ms"), "0.000000");
            assert_eq!(value("render_submit_ms"), "0.450000");
            assert_eq!(value("anim_rigs"), "36");
            assert_eq!(value("anim_blend_ms"), "0.250000");
        }
    }
}
