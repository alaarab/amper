//! A two-bone character swings its arm. The hit marker flashes at the hand.
use std::io::{self, IsTerminal, Write};

use amper_anim::{Anim, RigConfig};
use amper_assets::{AnimSidecar, Bone, BoneTrack, Clip, Model, ModelId, Skin, Track, Trs};
use amper_client_core::{AnimEvent, Error, FrameTime, PaletteArena, Timelines};
use glam::{Quat, Vec3};

fn character() -> Result<Model, Error> {
    let bone = |name: &str, parent| Bone {
        name: name.into(),
        parent,
        rest: Trs {
            translation: Vec3::ZERO,
            rotation: Quat::IDENTITY,
            scale: Vec3::ONE,
        },
    };
    let bones = vec![bone("body", None), bone("arm", Some(0))];
    let angles = [1.4, 1.9, 2.0, 1.6, 1.0, 0.45, 0.0, -0.5, -0.7, -0.4, 1.4];
    Ok(Model {
        skin: Some(Skin {
            joints: Skin::inverse_binds_from_bones(&bones),
            bones,
            sockets: Vec::new(),
        }),
        clips: vec![Clip {
            name: "swing".into(),
            duration: 1.0,
            fps: 10,
            sample_count: angles.len() as u32,
            tracks: vec![BoneTrack {
                bone: 1,
                translation: None,
                rotation: Some(Track::Samples(angles.map(Quat::from_rotation_z).to_vec())),
            }],
        }],
        sidecar: AnimSidecar::from_json(
            br#"{"version":1,"fps":10,"clips":{"swing":{
            "frames":10,"loop":true,"events":[{"name":"hit","frame":6}]}}}"#,
        )?,
        ..Model::default()
    })
}

fn draw(arm: Quat, flash: bool) -> io::Result<()> {
    let mut pixels = [[' '; 25]; 13];
    for (y, row) in [" O ", "/| ", " | ", "/ \\"].iter().enumerate() {
        for (x, c) in row.chars().enumerate() {
            pixels[y + 5][x + 10] = c;
        }
    }
    let hand = arm * Vec3::X;
    for i in 1..=8 {
        let x = (11.0 + hand.x * i as f32).round_ties_even() as usize;
        let y = (6.0 - hand.y * i as f32 * 0.5).round_ties_even() as usize;
        pixels[y][x] = if i == 8 { 'o' } else { '.' };
        if i == 8 && flash {
            pixels[y][x] = '*';
            pixels[y - 1][x] = '|';
            pixels[y + 1][x] = '|';
            pixels[y][x + 1] = '-';
            pixels[y][x - 1] = '-';
        }
    }
    let mut out = io::stdout().lock();
    if out.is_terminal() {
        write!(out, "\x1b[2J\x1b[H")?;
    }
    for row in pixels {
        writeln!(out, "{}", row.iter().collect::<String>())?;
    }
    out.flush()
}

fn main() -> Result<(), Error> {
    let model = character()?;
    let mut anim = Anim::with_capacity(1);
    anim.register_model(ModelId(0), &model)?;
    let graph = anim.single_clip_graph("swing");
    let rig = anim.add_rig(ModelId(0), graph, &RigConfig::default());
    let hit = anim.marker("hit").ok_or("missing hit")?;
    let timelines = Timelines::new(1);
    let mut palettes = PaletteArena::new(1, 2);
    let mut flash = 0;
    for index in 0..=60 {
        let time = FrameTime {
            index,
            now: index as f64 / 30.0,
            dt: 1.0 / 30.0,
            real_dt: 1.0 / 30.0,
            fixed: true,
        };
        anim.update(time, &timelines, &mut palettes);
        for event in anim.events() {
            if matches!(event, AnimEvent::Marker { rig: actor, name, .. } if *actor == rig && *name == hit)
            {
                flash = 3;
            }
        }
        draw(anim.pose(rig).unwrap().rotations[1], flash > 0)?;
        flash -= 1;
        if io::stdout().is_terminal() {
            std::thread::sleep(std::time::Duration::from_secs_f32(time.dt));
        }
    }
    Ok(())
}
