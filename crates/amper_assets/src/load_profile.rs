//! Browser startup timing. All values are milliseconds on the page clock.

/// Cumulative work since shell startup. Concurrent fetch waits can overlap.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct LoadProfile {
    /// Fetch waits in milliseconds, initially zero.
    pub fetch_ms: f64,
    /// Decompression time in milliseconds, initially zero.
    pub decompress_ms: f64,
    /// Decode time excluding nested decompression, in milliseconds, initially zero.
    pub decode_ms: f64,
    /// Upload time in milliseconds, initially zero.
    pub upload_ms: f64,
    /// Pipeline creation time in milliseconds, initially zero.
    pub pipeline_creation_ms: f64,
    /// Milliseconds to the first successful presentation, absent until then.
    pub first_frame_ms: Option<f64>,
}

/// Asset loading work timed on the browser's page clock.
#[derive(Clone, Copy)]
#[doc(hidden)]
pub enum Stage {
    /// Time waiting for asset bytes.
    Fetch,
    /// Time spent decompressing asset data.
    Decompress,
    /// Time spent decoding assets, excluding nested decompression.
    Decode,
    /// Time spent uploading assets to the GPU.
    Upload,
}

impl LoadProfile {
    fn record(&mut self, stage: Stage, ms: f64) {
        match stage {
            Stage::Fetch => self.fetch_ms += ms,
            Stage::Decompress => self.decompress_ms += ms,
            Stage::Decode => self.decode_ms += ms,
            Stage::Upload => self.upload_ms += ms,
        }
    }

    fn present(&mut self, elapsed: f64, creation: f64) {
        self.first_frame_ms.get_or_insert(elapsed);
        self.pipeline_creation_ms = creation;
    }
}

#[cfg(target_arch = "wasm32")]
pub use browser::*;

#[cfg(target_arch = "wasm32")]
mod browser {
    use super::*;
    use std::cell::Cell;

    thread_local! {
        static START: Cell<f64> = const { Cell::new(0.) };
        static PROFILE: Cell<LoadProfile> = Cell::default();
    }

    fn now() -> f64 {
        web_sys::window()
            .and_then(|w| w.performance())
            .map_or(0., |p| p.now())
    }

    /// Snapshot including assets streamed after the first successful present.
    pub fn load_profile() -> LoadProfile {
        PROFILE.get()
    }

    /// Resets this thread's profile and starts the clock for the first frame.
    #[doc(hidden)]
    pub fn start() {
        START.set(now());
        PROFILE.set(LoadProfile::default());
    }

    /// Records elapsed milliseconds on the first presentation and updates the
    /// cumulative pipeline creation time in milliseconds on every call.
    #[doc(hidden)]
    pub fn present(creation: f64) {
        let mut profile = load_profile();
        profile.present(now() - START.get(), creation);
        PROFILE.set(profile);
    }

    /// Adds the stage's elapsed milliseconds to the profile when dropped.
    #[doc(hidden)]
    #[must_use]
    pub struct Timer(Stage, f64, f64);

    impl Stage {
        /// Starts timing this stage until the returned guard is dropped.
        pub fn time(self) -> Timer {
            Timer(self, now(), load_profile().decompress_ms)
        }
    }

    impl Drop for Timer {
        fn drop(&mut self) {
            let mut profile = load_profile();
            let elapsed = now() - self.1;
            let nested = profile.decompress_ms - self.2;
            profile.record(self.0, exclusive(self.0, elapsed, nested));
            PROFILE.set(profile);
        }
    }
}

fn exclusive(stage: Stage, elapsed: f64, nested: f64) -> f64 {
    if matches!(stage, Stage::Decode) {
        (elapsed - nested).max(0.)
    } else {
        elapsed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn streaming_matches_the_original_reader() {
        let bytes = crate::write_zpak(
            &crate::Model::default(),
            4,
            &crate::TexturePacking::default(),
        )
        .unwrap();
        let original = crate::read_zpak(&bytes).unwrap();
        let mut stream = crate::ZpakStream::default();
        let mut profile = LoadProfile::default();
        for byte in bytes {
            profile.record(Stage::Fetch, 1.);
            stream.push(&[byte]).unwrap();
            loop {
                let step = stream.advance().unwrap();
                profile.record(Stage::Decode, 1.);
                if matches!(step, crate::PackStep::NeedBytes | crate::PackStep::Complete) {
                    break;
                }
            }
        }
        let streamed = stream.finish().unwrap();
        profile.record(Stage::Upload, 1.);
        assert!(profile.fetch_ms > 0.);
        assert_eq!(original, streamed);
    }

    #[test]
    fn nested_work_and_first_present() {
        let mut profile = LoadProfile::default();
        assert_eq!(profile.first_frame_ms, None);
        profile.record(Stage::Decompress, 3.);
        profile.record(Stage::Decode, exclusive(Stage::Decode, 8., 3.));
        profile.present(20., 4.);
        profile.present(40., 6.);
        assert_eq!(profile.first_frame_ms, Some(20.));
        assert_eq!(profile.pipeline_creation_ms, 6.);
        assert_eq!(profile.decode_ms, 5.);
        assert_eq!(profile.decompress_ms, 3.);
    }
}
