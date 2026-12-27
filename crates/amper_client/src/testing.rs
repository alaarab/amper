//! Ordered presentation calls for tests that run without a renderer.

use crate::{
    anim::AnimCall, audio::AudioCall, camera::CameraCall, render::SceneCall, ui::WorldUiCall,
    vfx::VfxCall,
};
use amper_client_core::{HoldCall, Observer};
use std::{
    cell::{Ref, RefCell},
    rc::Rc,
};

#[derive(Clone, Copy, Debug, PartialEq)]
/// One observable presentation operation in submission order.
pub enum Call {
    /// An animation command.
    Anim(
        /// Command observed by the animation subsystem.
        AnimCall,
    ),
    /// A sound or mixer command.
    Audio(
        /// Operation observed by the audio subsystem.
        AudioCall,
    ),
    /// A target change or shake request.
    Camera(
        /// Camera request before shake clamping.
        CameraCall,
    ),
    /// A scene submission operation.
    Scene(
        /// Operation recorded by the scene.
        SceneCall,
    ),
    /// A visual effect command.
    Vfx(
        /// Effect operation observed by the VFX subsystem, including its result when applicable.
        VfxCall,
    ),
    /// An operation on world-anchored interface elements.
    WorldUi(
        /// Operation recorded during world UI submission.
        WorldUiCall,
    ),
    /// A timeline hold request and its outcome.
    Hold(
        /// Requested clock, slowdown and acceptance flag.
        HoldCall,
    ),
}

macro_rules! call_from {
    ($($variant:ident($inner:ty)),+ $(,)?) => {$(
        impl From<$inner> for Call {
            fn from(call: $inner) -> Self { Self::$variant(call) }
        }
    )+};
}
call_from!(
    Anim(AnimCall),
    Audio(AudioCall),
    Camera(CameraCall),
    Scene(SceneCall),
    Vfx(VfxCall),
    WorldUi(WorldUiCall),
    Hold(HoldCall)
);

#[derive(Clone, Copy, Debug, PartialEq)]
/// A presentation operation paired with its frame, if issued after initialization.
pub struct RecordedCall {
    /// None for calls made by the game factory.
    pub frame: Option<u64>,
    /// Operation observed at this point in the log.
    pub call: Call,
}

struct Log {
    frame: Option<u64>,
    calls: Vec<RecordedCall>,
    dropped: usize,
}

/// Bounded log shared by presentation observers during a test run. Once it is full it keeps what
/// it has and drops every later call: it prints a line, and [`dropped`](Self::dropped) counts
/// them. [`clear`](Self::clear) it before the frames a long test looks at.
pub struct Recorder(Rc<RefCell<Log>>);

impl Default for Recorder {
    fn default() -> Self {
        Self::with_capacity(4096)
    }
}

impl Recorder {
    /// Reserve space for the requested number of calls, dropping subsequent arrivals when full.
    ///
    /// # Panics
    ///
    /// Panics if the requested buffer exceeds the vector size limit.
    pub fn with_capacity(capacity: usize) -> Self {
        Self(Rc::new(RefCell::new(Log {
            frame: None,
            calls: Vec::with_capacity(capacity),
            dropped: 0,
        })))
    }

    /// Borrow retained operations in order. The last one is the newest only while
    /// [`dropped`](Self::dropped) is zero. Drop the borrow before stepping or clearing the
    /// recorder.
    pub fn calls(&self) -> Ref<'_, [RecordedCall]> {
        Ref::map(self.0.borrow(), |log| log.calls.as_slice())
    }

    /// Discard retained operations and reset the overflow count.
    ///
    /// # Panics
    ///
    /// Panics while the call slice is borrowed.
    pub fn clear(&self) {
        let mut log = self.0.borrow_mut();
        log.calls.clear();
        log.dropped = 0;
    }

    /// Number of operations refused since creation or the last clear.
    pub fn dropped(&self) -> usize {
        self.0.borrow().dropped
    }

    pub(crate) fn begin_frame(&self, frame: u64) {
        self.0.borrow_mut().frame = Some(frame);
    }

    pub(crate) fn observer<C: Into<Call> + 'static>(&self) -> Observer<C> {
        let log = Rc::clone(&self.0);
        Observer::new(move |call: C| {
            let mut log = log.borrow_mut();
            if log.calls.len() == log.calls.capacity() {
                if log.dropped == 0 {
                    let held = log.calls.len();
                    let calls = if held == 1 { "call" } else { "calls" };
                    // A test shows this line when it fails.
                    eprintln!(
                        "amper: the recorder is full. It holds {held} {calls} and drops every later one \
                         until clear(), so the last of calls() is an old one"
                    );
                }
                log.dropped += 1;
            } else {
                let frame = log.frame;
                log.calls.push(RecordedCall {
                    frame,
                    call: call.into(),
                });
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        app::{AfterAnimCx, Game, PresentCx, SimCx, UiCx},
        audio::{Emit, PlayParams, SoundId},
        core::{HitStop, TimelineId},
        glam::{Vec2, Vec3},
        headless::{Headless, HeadlessConfig, ScriptAction, ScriptFrame},
        input::ActionId,
        ui::Number,
        vfx::{Anchor, RecipeId, SpawnParams},
    };

    const FIRE: ActionId = ActionId(0);
    const IMPACT: RecipeId = RecipeId(3);
    const SOUND: SoundId = SoundId(2);
    const STOP: HitStop = HitStop {
        seconds: 0.05,
        scale: 0.0,
    };
    const NUMBER: Number = Number {
        value: 15,
        color: [1.0, 0.0, 0.0],
        scale: 1.0,
    };

    #[derive(Default)]
    struct ScriptedGame {
        contact: Option<Vec3>,
    }

    impl Game for ScriptedGame {
        fn simulate(&mut self, cx: &mut SimCx<'_>) {
            self.contact = if cx.input.tick_latch().consume().get(FIRE).pressed == 1 {
                cx.input.cursor_ground().map(|p| Vec3::new(p.x, 0.0, p.y))
            } else {
                None
            };
        }

        fn present(&mut self, cx: &mut PresentCx<'_>) {
            if let Some(at) = self.contact {
                cx.vfx
                    .spawn(IMPACT, Anchor::Point(at), &SpawnParams::default());
                cx.world_ui.number(at, &NUMBER);
            }
        }

        fn after_anim(&mut self, cx: &mut AfterAnimCx<'_>) {
            if let Some(at) = self.contact {
                cx.audio
                    .play(SOUND, Emit::World(at), &PlayParams::default());
                cx.timelines.hold(TimelineId::Camera, STOP);
                cx.camera.kick(0.25);
            }
        }

        fn ui(&mut self, _cx: &mut UiCx<'_>) {}
    }

    #[test]
    fn records_scripted_frame_in_phase_order() -> Result<(), crate::Error> {
        let mut client = Headless::new(
            HeadlessConfig {
                record: true,
                ..Default::default()
            },
            |_| Ok(ScriptedGame::default()),
        )?;
        let ground = Vec2::new(3.0, 7.0);
        client.input().set_frame(
            1,
            ScriptFrame {
                actions: vec![ScriptAction {
                    action: FIRE,
                    held: true,
                    axis: Vec2::ZERO,
                }],
                cursor_ground: Some(ground),
            },
        );
        client.step(3);

        let recorder = client.recorder().expect("recording enabled");
        let log = recorder.calls();
        let [spawn, number, sound, hold, kick] = &*log else {
            panic!("unexpected log {log:?}")
        };
        for entry in log.iter() {
            assert_eq!(entry.frame, Some(1));
        }
        let at = Vec3::new(3.0, 0.0, 7.0);
        assert!(
            matches!(spawn.call, Call::Vfx(VfxCall::Spawn(IMPACT, Anchor::Point(p), _, handle)) if p == at && handle.generation() > 0)
        );
        assert_eq!(number.call, Call::WorldUi(WorldUiCall::Number(at, NUMBER)));
        assert!(
            matches!(sound.call, Call::Audio(AudioCall::Play(SOUND, Emit::World(p), _, Some(_))) if p == at)
        );
        assert_eq!(
            hold.call,
            Call::Hold(HoldCall {
                timeline: TimelineId::Camera,
                hit_stop: STOP,
                accepted: true
            })
        );
        assert_eq!(kick.call, Call::Camera(CameraCall::Kick(0.25)));
        assert_eq!(recorder.dropped(), 0);
        Ok(())
    }

    #[test]
    fn a_full_recorder_says_so_once_until_it_is_cleared() {
        const CHILD: &str = "AMPER_FULL_RECORDER";
        if std::env::var_os(CHILD).is_some() {
            let recorder = Recorder::with_capacity(1);
            let observer = recorder.observer::<CameraCall>();
            for _ in 0..2 {
                observer.emit(CameraCall::Kick(0.25));
                eprintln!("kept");
                observer.emit(CameraCall::Kick(0.5));
                observer.emit(CameraCall::Kick(0.75));
                assert_eq!((recorder.calls().len(), recorder.dropped()), (1, 2));
                recorder.clear();
            }
            return;
        }
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["a_full_recorder_says_so", "--nocapture"])
            .env(CHILD, "1")
            .output()
            .unwrap();
        assert!(output.status.success());
        let said = String::from_utf8(output.stderr).unwrap();
        let said: Vec<_> = said
            .lines()
            .filter(|line| *line == "kept" || line.contains("recorder"))
            .collect();
        let [kept, full, again, twice] = said[..] else {
            panic!("{said:?}")
        };
        assert_eq!((kept, again), ("kept", "kept"));
        assert!(
            full.contains("holds 1 call") && full.contains("clear()"),
            "{full}"
        );
        assert_eq!(full, twice);
    }

    #[test]
    fn layer_stops_leave_fixed_simulation_identical() -> Result<(), crate::Error> {
        use crate::core::{FrameTime, PresentationLayer::*};
        #[derive(Default)]
        struct Run {
            stop: bool,
            ticks: Vec<FrameTime>,
            displayed: f32,
        }
        impl Game for Run {
            fn simulate(&mut self, cx: &mut SimCx<'_>) {
                assert!(cx.time.fixed);
                self.ticks.push(cx.time);
            }
            fn present(&mut self, cx: &mut PresentCx<'_>) {
                if self.stop && cx.time.index == 1 {
                    for layer in [Animation, Vfx, Simulation] {
                        assert!(cx.timelines.hold_layer(layer, STOP));
                    }
                }
                self.displayed += cx.timelines.layer_dt(Simulation, TimelineId::World);
            }
            fn ui(&mut self, _: &mut UiCx<'_>) {}
        }
        let mut normal = Headless::new(Default::default(), |_| Ok(Run::default()))?;
        let mut held = Headless::new(Default::default(), |_| {
            Ok(Run {
                stop: true,
                ..Default::default()
            })
        })?;
        normal.step(10);
        held.step(10);
        assert_eq!(normal.game().ticks.len(), 10);
        assert_eq!(normal.game().ticks, held.game().ticks);
        assert!((normal.game().displayed - held.game().displayed - STOP.seconds).abs() < 1e-6);
        Ok(())
    }
}
