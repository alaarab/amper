//! The game-agnostic client shell and the facade most games build on.
//!
//! `amper_client` owns the window, the frame loop, the GPU device and every presentation
//! subsystem. A game implements [`app::Game`] and hands it to `app::run` (`app::run_android` on Android); the shell then
//! calls `simulate`, `present`, `after_anim` and `ui` in a fixed order each frame and returns
//! the input, settings and platform events the game needs. Games normally depend on this crate
//! only: it re-exports animation, assets, audio, input, platform, rendering, UI and VFX as
//! [`anim`], [`assets`], [`audio`], [`input`], [`platform`], [`render`], [`ui`] and [`vfx`].
//!
//! # Frame order
//!
//! A frame polls platform callbacks and assets, samples input, runs [`app::Game::simulate`]
//! then `present`; animation and palettes update, `after_anim` runs, and `ui` composes before
//! the frame is encoded and presented.
//!
//! # Main types
//!
//! - `app::run` or `app::run_android`: create the window, device and shell, then run an [`app::Game`].
//! - [`app::AppConfig`]: title, data roots, settings key, Steam app id and clock.
//! - [`app::Game`]: the simulation and presentation hooks a game implements.
//! - [`app::InitCx`], [`app::SimCx`], [`app::PresentCx`], [`app::AfterAnimCx`], [`app::UiCx`] and [`app::ShellCx`]: what each hook may read and change.
//! - [`app::Game::suspended`] and [`app::Game::resumed`]: the background hooks the window shell calls when the
//!   host suspends the app (Android, iOS, a browser page entering the back/forward cache; a hidden tab is not a suspend: it keeps its connection and recovers as before) and brings it back.
//! - `net::MatchLink`, `net::Presenter` and `net::MatchView`: networked play, with `net`.
//! - [`headless::Headless`]: run a game without a window, for tests and captures.
//! - [`settings::Settings`]: persisted display, audio, input and accessibility settings.
//! - [`shell::WindowMode`] and [`shell::PresentMode`]: display choices.
//!
//! # Features
//!
//! - `net`: enables the `net` module, the `amper_net` and `amper_core` integration.
//! - `net-server`: adds the loopback match server used by practice and the browser check.
//! - `webgpu`: the browser WebGPU backend. Select it for the WebGPU web build.
//! - `webgl2`: the browser WebGL2 fallback instead. Select exactly one on `wasm32`.
//! - `steam`: links Steam through `amper_platform`.
//! - `capture`: offline frame capture and trace recording on native.
//! - `dev`: asset hot reload on native.
//! - `heap-scopes`: allocation tags for heap reports.
//! - `dynamic`: reserved by the build for a dynamically linked client; it changes no code.
//! - `example-window-only`: builds the practice example without its benchmark and capture CLI.
//!
//! # Platform notes
//!
//! Native builds own a window and device through winit and wgpu. A `wasm32` build renders to
//! a canvas, chooses WebGPU or WebGL2, and must unlock audio on a user gesture. Steam-specific
//! services exist only with `steam` on a native build.
//!
//! A backgrounded app stops without losing its device, renderer or game state: the surface is
//! released and rebuilt on resume, audio is silenced, the clock is paused, and the game hears
//! about it through [`app::Game::suspended`] and [`app::Game::resumed`]. The automatic backend is
//! Vulkan (with a DX12 fallback) on Windows, Metal on macOS and iOS, Vulkan (with a GL fallback) on
//! Android, and Vulkan on other native targets; the browser picks WebGPU or WebGL2 at build time.
//!
//! # Example
//!
//! ```no_run
//! use amper_client::{
//!     Error,
//!     app::{self, AppConfig, Game, PresentCx, SimCx, UiCx},
//! };
//! struct MyGame;
//! impl Game for MyGame {
//!     fn simulate(&mut self, _cx: &mut SimCx<'_>) {}
//!     fn present(&mut self, _cx: &mut PresentCx<'_>) {}
//!     fn ui(&mut self, _cx: &mut UiCx<'_>) {}
//! }
//! # #[cfg(not(target_os = "android"))]
//! app::run(
//!     AppConfig {
//!         title: "My Game",
//!         ..AppConfig::default()
//!     },
//!     |_cx| Ok::<_, Error>(MyGame),
//! );
//! ```
#![allow(clippy::disallowed_methods)]

pub use amper_anim as anim;
pub use amper_assets as assets;
#[cfg(all(target_arch = "wasm32", feature = "load-profile"))]
pub use amper_assets::load_profile::{LoadProfile, load_profile};
pub use amper_audio as audio;
pub use amper_client_core as core;
pub use amper_client_core::{Capacities, DataPath, DataRoot, Error, glam};
pub use amper_debug as debug;
pub use amper_input as input;
pub use amper_platform as platform;
pub use amper_render as render;
pub use amper_ui as ui;
pub use amper_vfx as vfx;

pub mod app;
pub mod intro;
pub use intro::Intro;
mod clipboard;
pub mod clock;
pub mod cues;
#[cfg(feature = "dev")]
pub mod editor;
pub mod feel;
pub mod gpu_memory;
pub mod headless;
#[cfg(target_os = "ios")]
mod ios_text;
pub mod mobile;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) mod pipeline_cache;
pub mod render_status;
pub mod settings;
#[cfg(any(windows, all(test, not(target_arch = "wasm32"))))]
mod shader_cache;
pub mod shell;
pub mod status;
pub mod testing;
#[cfg(all(debug_assertions, feature = "dev", not(target_arch = "wasm32")))]
pub mod time_controls;
pub mod video;

pub mod capture;

pub mod camera {
    //! Main view transforms, pointer projection and shake for the scene camera.
    mod feel;
    use crate::glam::{Mat3, Mat4, Vec2, Vec3};
    use amper_client_core::{FrameTime, Observer, Timelines};
    pub use feel::*;

    #[derive(Clone, Copy, Debug, PartialEq)]
    /// Camera operations observable by a test recorder.
    pub enum CameraCall {
        /// A change to the audio listener position.
        Target(
            /// Listener position in world coordinates.
            Vec3,
        ),
        /// A request to add shake trauma.
        Kick(
            /// Requested trauma before clamping.
            f32,
        ),
    }

    #[derive(Default)]
    /// Main scene transforms, audio listener target and camera shake state.
    pub struct Camera {
        target: Vec3,
        projection: Option<Mat4>,
        motion: feel::Motion,
        view_projection: Option<Mat4>,
        view: Option<Mat4>,
        pub(crate) capture_camera: Option<(Mat4, Mat4)>,
        /// Optional sink for target changes and shake requests.
        pub observer: Observer<CameraCall>,
    }

    impl Camera {
        /// Move the audio listener target in world space without changing the view matrix.
        pub fn set_target(&mut self, target: Vec3) {
            self.target = target;
            self.observer.emit(CameraCall::Target(target));
        }

        /// Add nonnegative trauma when shake is configured, saturating at one.
        pub fn kick(&mut self, trauma: f32) {
            self.add_trauma(trauma);
            self.observer.emit(CameraCall::Kick(trauma));
        }

        /// World position used for spatial audio, set by the last target change.
        pub fn listener(&self) -> Vec3 {
            self.target
        }
        /// Active world-to-clip transform, falling back to identity before setup.
        pub fn view_projection(&self) -> Mat4 {
            self.active_view_projection().unwrap_or(Mat4::IDENTITY)
        }

        /// Supply a world-to-clip transform and discard separate view and projection matrices.
        /// The renderer derives the view, but [`Self::view`] and [`Self::eye`] stay unknown.
        /// An orthographic matrix leaves the eye ambiguous. Without a view or eye override,
        /// the renderer assumes the world origin if it projects to the centre within the depth
        /// range, otherwise the centre of the near plane. Use [`Self::set_matrices`] for an exact eye.
        pub fn set_view_projection(&mut self, matrix: Mat4) {
            self.view_projection = Some(matrix);
            self.view = None;
            self.projection = None;
        }

        /// Sets the view and wgpu projection used by rendering and pointer projection.
        pub fn set_matrices(&mut self, view: Mat4, projection: Mat4) {
            self.view_projection = Some(projection * view);
            self.view = Some(view);
            self.projection = Some(projection);
        }

        /// Active world-to-camera transform including shake, if available. Capture overrides take
        /// precedence.
        pub fn view(&self) -> Option<Mat4> {
            self.capture_camera
                .map(|(view, _)| view)
                .or_else(|| self.view.map(|v| self.motion.offset.map_or(v, |m| m * v)))
        }

        /// World position derived from the inverse view, unavailable with only a combined matrix.
        pub fn eye(&self) -> Option<Vec3> {
            self.view().map(|view| view.inverse().w_axis.truncate())
        }

        fn active_view_projection(&self) -> Option<Mat4> {
            self.capture_camera
                .map(|(_, projection)| projection)
                .or_else(|| Some(self.projection? * (self.motion.offset? * self.view?)))
                .or(self.view_projection)
        }

        /// Project a pixel from the top left onto the XZ plane at zero height. Yields `None` for
        /// empty viewports, missing matrices or no finite forward intersection.
        pub fn screen_to_ground(&self, position: Vec2, [width, height]: [u32; 2]) -> Option<Vec2> {
            if width == 0 || height == 0 {
                return None;
            }
            let matrix = self.active_view_projection()?;
            let inverse = matrix.inverse();
            let clip = position / Vec2::new(width as f32, height as f32) * Vec2::new(2.0, -2.0)
                + Vec2::new(-1.0, 1.0);
            let near = inverse.project_point3(clip.extend(0.0));
            let ray = if matrix.row(2).truncate() == matrix.row(3).truncate() {
                // At infinity world W is zero. Solve for clip X, Y and W without the
                // translation, which can swallow the offset of a pixel near the eye.
                let [x, y, w] = [0, 1, 3].map(|i| matrix.row(i).truncate());
                Mat3::from_cols(x, y, w).transpose().inverse() * clip.extend(1.0)
            } else {
                inverse.project_point3(clip.extend(1.0)) - near
            };
            let t = -near.y / ray.y;
            let ground = near + t * ray;
            (t >= 0.0 && ground.is_finite()).then_some(Vec2::new(ground.x, ground.z))
        }
        /// Advance camera shake in real time so slow motion cannot prolong it.
        pub fn update(&mut self, time: FrameTime, _timelines: &Timelines) {
            self.advance_shake(time.real_dt);
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use crate::glam::camera::rh;

        #[test]
        fn a_view_without_a_far_plane_finds_the_ground() {
            for i in 0..24 {
                let turn = i as f32 * 0.7;
                let eye = Vec3::new(i as f32 * 4.0 - 50.0, 9.0, 20.0);
                let ahead = Vec3::new(turn.sin(), -0.8, turn.cos());
                let view = rh::view::look_at_mat4(eye, eye + ahead, Vec3::Y);
                let ground = |projection: Mat4| {
                    let mut camera = Camera::default();
                    camera.set_matrices(view, projection);
                    camera.screen_to_ground(Vec2::new(500.0, 300.0), [800, 600])
                };
                let deep = ground(rh::proj::directx::perspective(0.8, 4.0 / 3.0, 0.1, 500.0));
                let endless = ground(rh::proj::directx::perspective_infinite(0.8, 4.0 / 3.0, 0.1));
                let (deep, endless) = (deep.unwrap(), endless.unwrap());
                assert!(deep.distance(endless) < 0.05, "{deep} {endless}");
            }
        }

        #[test]
        fn an_infinite_ray_keeps_the_pixel_offset_far_from_the_origin() {
            let eye = Vec3::new(8192.0, 2.0, 0.0);
            let mut projection = rh::proj::directx::perspective_infinite(1.0, 1.0, 1.0 / 32.0);
            projection.x_axis.x = 1.0;
            projection.y_axis.y = 1.0;
            let mut camera = Camera::default();
            camera.set_matrices(Mat4::from_translation(-eye), projection);
            assert_eq!(
                camera.screen_to_ground(Vec2::new(515.0, 544.0), [1024, 1024]),
                Some(Vec2::new(eye.x + 0.1875, -32.0))
            );
        }

        #[test]
        fn a_far_plane_keeps_the_ground_point_to_the_last_bit() {
            let size = Vec2::new(800.0, 600.0);
            for i in 0..48 {
                let step = i as f32;
                let eye = Vec3::new(step * 4.0 - 90.0, 9.0 + step, 20.0);
                let ahead = Vec3::new((step * 0.7).sin(), -0.8, (step * 0.7).cos());
                let view = rh::view::look_at_mat4(eye, eye + ahead, Vec3::Y);
                let projection = if i % 2 == 0 {
                    rh::proj::directx::perspective(0.8, 4.0 / 3.0, 0.1, 500.0)
                } else {
                    rh::proj::directx::orthographic(-8.0, 8.0, -6.0, 6.0, 0.1, 500.0)
                };
                let pixel = Vec2::new(step * 16.0, 300.0 + step);
                // The arithmetic from before views without a far plane.
                let inverse = (projection * view).inverse();
                let clip = pixel / size * Vec2::new(2.0, -2.0) + Vec2::new(-1.0, 1.0);
                let near = inverse.project_point3(clip.extend(0.0));
                let ray = inverse.project_point3(clip.extend(1.0)) - near;
                let point = near + -near.y / ray.y * ray;
                let mut camera = Camera::default();
                camera.set_matrices(view, projection);
                let found = camera.screen_to_ground(pixel, [800, 600]).unwrap();
                assert_eq!(
                    found.to_array().map(f32::to_bits),
                    [point.x, point.z].map(f32::to_bits),
                    "camera {i}"
                );
            }
        }
    }
}

#[cfg(feature = "net")]
pub mod net;
