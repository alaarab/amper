//! Dispatch capture requests to a game adapter or the built-in cube scene.

use amper_tools::capture::{self, Request, clip::Clip};
use std::{io, path::Path, process::Command};

const HELP: &str = "amper capture status
amper capture serve --socket PATH [--game-cmd EXE]
amper capture request --socket PATH --json JSON [--game-cmd EXE]
amper capture clip --json JSON [--game-cmd EXE]
Add --expect-rev REV to require a matching build and HEAD.
Without EXE the golden feature supplies the cube scene.";

/// Dispatch `status`, `serve`, `request` and `clip`. Rendering the built-in cube without a game
/// adapter requires the `golden` feature.
///
/// # Errors
///
/// Reports invalid options, revision mismatches and adapter, rendering or communication
/// failures.
pub fn run(args: &[String]) -> io::Result<()> {
    if let [action] = args {
        match action.as_str() {
            "status" => print!("{}", capture::status()?),
            "--help" | "-h" => println!("{HELP}"),
            _ => return Err(io::Error::other(HELP)),
        }
        return Ok(());
    }
    let mut expected = None;
    let args = if let [flag, rev, rest @ ..] = args
        && flag == "--expect-rev"
    {
        expected = Some(rev.as_str());
        rest
    } else {
        args
    };
    let mut args = args.iter().map(String::as_str);
    let action = args.next();
    let (mut socket, mut json, mut game) = (None, None, None);
    while let Some(flag) = args.next() {
        let value = args.next().ok_or_else(|| io::Error::other(HELP))?;
        match flag {
            "--expect-rev" if expected.is_none() => expected = Some(value),
            "--socket" if socket.is_none() => socket = Some(Path::new(value)),
            "--json" if json.is_none() => json = Some(value),
            "--game-cmd" if game.is_none() => game = Some(value),
            _ => return Err(io::Error::other(HELP)),
        }
    }
    let game = game
        .map(|s| amper_provenance::resolve(Path::new(s)))
        .transpose()?;
    let adapter = game.as_deref();
    if action == Some("clip") && socket.is_none() {
        let clip: Clip = serde_json::from_str(json.ok_or_else(|| io::Error::other(HELP))?)?;
        clip.frame_count()?;
        let provenance = capture::Provenance::capture(adapter, expected, &clip)?;
        if let Some(exe) = adapter {
            let output = Command::new(exe)
                .stderr(std::process::Stdio::inherit())
                .arg("capture-clip")
                .arg(serde_json::to_string(&clip)?)
                .output()?;
            let status = output.status;
            if !status.success() {
                return Err(io::Error::other(format!("clip adapter: {status}")));
            }
            provenance.write(clip.output.parent().unwrap())?;
            return clip_receipt(&output.stdout, &provenance);
        }
        #[cfg(feature = "golden")]
        return cube::film(clip);
        #[cfg(not(feature = "golden"))]
        return Err(io::Error::other(
            "clip requires --game-cmd or the golden feature",
        ));
    }
    let socket = socket.ok_or_else(|| io::Error::other(HELP))?;
    match (action, json) {
        (Some("serve"), None) => {
            capture::Provenance::capture(adapter, expected, &())?;
            if let Some(exe) = adapter {
                use std::os::unix::process::CommandExt;
                return Err(Command::new(exe).arg("capture-serve").arg(socket).exec());
            }
            #[cfg(feature = "golden")]
            return capture::serve(socket, cube::renderer());
            #[cfg(not(feature = "golden"))]
            Err(io::Error::other(HELP))
        }
        (Some("request"), Some(json)) => {
            let req: Request = serde_json::from_str(json)?;
            let reply = capture::request_checked(socket, &req, adapter, expected, |req| {
                if let Some(exe) = adapter {
                    let status = Command::new(exe)
                        .arg("capture-cold")
                        .arg(serde_json::to_string(req)?)
                        .stdout(std::process::Stdio::null())
                        .status()?;
                    return if status.success() {
                        Ok(())
                    } else {
                        Err(io::Error::other(format!("cold adapter: {status}")))
                    };
                }
                #[cfg(feature = "golden")]
                return cube::renderer()(req);
                #[cfg(not(feature = "golden"))]
                Err(io::Error::other(HELP))
            })?;
            println!("{}", serde_json::to_string(&reply)?);
            Ok(())
        }
        _ => Err(io::Error::other(HELP)),
    }
}

// Preserve the frame-array format consumed by existing comparison tools.
fn clip_receipt(bytes: &[u8], provenance: &capture::Provenance) -> io::Result<()> {
    use std::io::Write;
    if let Ok(mut json) = serde_json::from_slice::<serde_json::Value>(bytes) {
        let receipt = match &mut json {
            serde_json::Value::Array(frames) => {
                frames.first_mut().and_then(|frame| frame.as_object_mut())
            }
            value => value.as_object_mut(),
        };
        if let Some(receipt) = receipt {
            receipt.insert("provenance".into(), serde_json::to_value(provenance)?);
            println!("{}", json);
            return Ok(());
        }
    }
    io::stdout().write_all(bytes)
}

#[cfg(feature = "golden")]
mod cube {
    use super::*;
    use amper_client::{
        app::{Game, PresentCx, SimCx, UiCx},
        glam::{Affine3A, Vec3, camera::rh},
        headless::{Gpu, Headless, HeadlessConfig},
        render::{Look, ModelId, primitives},
    };

    const CUBE: ModelId = ModelId(1);
    struct Cube {
        eye: Vec3,
        aspect: f32,
        shot: Option<(capture::clip::View, f32)>,
    }

    impl Game for Cube {
        fn simulate(&mut self, _: &mut SimCx<'_>) {}
        fn ui(&mut self, _: &mut UiCx<'_>) {}
        fn present(&mut self, cx: &mut PresentCx<'_>) {
            if let Some((view, x)) = self.shot {
                let eye = Vec3::from_array(view.eye);
                let target = Vec3::from_array(view.target);
                let up = if (eye - target).normalize().dot(Vec3::Y).abs() > 0.999 {
                    Vec3::Z
                } else {
                    Vec3::Y
                };
                cx.camera.set_matrices(
                    rh::view::look_at_mat4(eye, target, up),
                    rh::proj::directx::perspective(view.fov.to_radians(), self.aspect, 0.01, 100.),
                );
                // Two stationary end marks keep movement visible in a tracking shot.
                for mark in [-2., 2.] {
                    cx.scene.mesh(
                        CUBE,
                        Affine3A::from_translation(Vec3::X * mark)
                            * Affine3A::from_scale(Vec3::splat(0.2)),
                        &Look::default(),
                    );
                }
                cx.scene.mesh(
                    CUBE,
                    Affine3A::from_translation(Vec3::X * x),
                    &Look::default(),
                );
                return;
            }
            let w = 1.5 * self.aspect;
            cx.camera.set_matrices(
                rh::view::look_at_mat4(self.eye, Vec3::ZERO, Vec3::Y),
                rh::proj::directx::orthographic(-w, w, -1.5, 1.5, 0.01, 100.),
            );
            cx.scene.mesh(CUBE, Affine3A::IDENTITY, &Look::default());
        }
    }

    fn client(size: [u32; 2], step_seconds: f64) -> io::Result<Headless<Cube>> {
        Headless::new(
            HeadlessConfig {
                size,
                gpu: Gpu::Lavapipe,
                step_seconds,
                ..Default::default()
            },
            |cx| {
                cx.render.set_clear_color([0.1, 0.13, 0.17, 1.]);
                cx.render.register_model(CUBE, primitives::cuboid());
                cx.render.prewarm_models(&[CUBE]);
                Ok(Cube {
                    eye: Vec3::Z,
                    shot: None,
                    aspect: size[0] as f32 / size[1] as f32,
                })
            },
        )
        .map_err(|e| io::Error::other(e.to_string()))
    }

    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Replay {
        // Each pair sets a new horizontal destination at a pre-step tick.
        inputs: Vec<(u32, f32)>,
        response: f32,
    }

    /// Replay horizontal cube motion and emit a clip receipt with frame hashes. Entity 1 tracks
    /// the cube.
    ///
    /// # Errors
    ///
    /// Rejects invalid replay inputs and propagates camera, rendering, recording or receipt
    /// failures.
    pub fn film(clip: Clip) -> io::Result<()> {
        let replay: Replay = serde_json::from_value(clip.fixture.clone())?;
        if !(replay.response > 0. && replay.response <= 1.)
            || replay.inputs.windows(2).any(|pair| pair[0].0 >= pair[1].0)
            || replay.inputs.iter().any(|&(_, x)| !x.is_finite())
        {
            return Err(io::Error::other(
                "expected increasing input ticks, finite positions and 0 < response <= 1",
            ));
        }
        let mut recorder = capture::clip::Recorder::start(&clip)?;
        let mut client = client(clip.size, 1. / f64::from(clip.fps))?;
        let mut inputs = replay.inputs.into_iter().peekable();
        let (mut step, mut x, mut destination) = (0, 0., 0.);
        while let Some(tick) = recorder.next_tick() {
            while step < tick {
                if let Some((_, next)) = inputs.next_if(|&(t, _)| t == step) {
                    destination = next;
                }
                x += (destination - x) * replay.response;
                step += 1;
            }
            let view = clip
                .camera
                .resolve(|id| (id == 1).then_some([x, 0.5, 0.]))?;
            client.game().shot = Some((view, x));
            client
                .try_step()
                .map_err(|e| io::Error::other(e.to_string()))?;
            let image = client
                .try_screenshot()
                .map_err(|e| io::Error::other(e.to_string()))?;
            recorder.push(tick, &image.rgba)?;
        }
        let provenance = recorder.provenance().clone();
        clip_receipt(&serde_json::to_vec(&recorder.finish()?)?, &provenance)
    }

    /// Render scene `cube` headlessly with no screen and a null fixture. Use a null camera
    /// for the default view or supply a finite eye position at least 0.01 world units
    /// from the vertical axis.
    pub fn renderer() -> impl FnMut(&Request) -> io::Result<()> {
        capture::headless(
            |req| client(req.size, HeadlessConfig::default().step_seconds),
            |client, req| {
                if req.scene.as_deref() != Some("cube")
                    || req.screen.is_some()
                    || !req.fixture.is_null()
                {
                    return Err(io::Error::other(
                        "expected scene cube without screen or fixture",
                    ));
                }
                let eye = if req.camera.is_null() {
                    Vec3::new(3., 2., 4.)
                } else {
                    Vec3::from_array(serde_json::from_value(req.camera.clone())?)
                };
                if !eye.is_finite() || eye.cross(Vec3::Y).length_squared() < 0.0001 {
                    return Err(io::Error::other("invalid camera"));
                }
                client.game().eye = eye;
                Ok(())
            },
        )
    }
}
