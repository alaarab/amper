//! Collect the gold cubes. Change SPEED and save while playing.
mod api;
use api::*;
use std::slice;
const SPEED: f32 = 2.5;
const VERSION: u8 = 1;
const SPEED_PERCENT: Id = 102;
const PICKUP: Id = 100;
const COLLECTED: Id = 101;
const FLOAT: Id = 1;
const WALK: Id = 2;
const IDLE: Id = 3;

fn bind_player(g: &mut Game) -> Option<Id> {
    let hash = key("stage/mini");
    let player = if let Some(p) = g.call(SCENE, request(0, hash)) {
        g.call(PLAY, request(p.entity, 0).bytes(b"idle")?.at([1., 0., 0.]))?;
        p.entity
    } else {
        let id = g.call(SPAWN, request(0, 0).at([-0.1, 0., 1.]))?.entity;
        g.call(VISUAL, request(id, 0).at([0.3; 3]).with([0., 0.8, 1.]))?;
        id
    };
    g.call(
        ADD,
        request(player, SPEED_PERCENT).layout(1, 1).bytes(&[100])?,
    )?;
    g.call(BODY, request(player, CHARACTER.into()).at([0.15; 3]))?;
    g.call(PLAY, request(player, IDLE))?;

    Some(player)
}
fn start(g: &mut Game) -> Option<Id> {
    let player = bind_player(g)?;
    if g.query(key("Collider")).is_empty() {
        for (point, size) in [
            ([0., 0., -1.55], [2.6, 1., 0.05]),
            ([0., 0., 1.55], [2.6, 1., 0.05]),
            ([-2.55, 0., 0.], [0.05, 1., 1.6]),
            ([2.55, 0., 0.], [0.05, 1., 1.6]),
        ] {
            let wall = g.call(SPAWN, request(0, 0).at(point))?.entity;
            g.call(BODY, request(wall, FIXED.into()).at(size))?;
        }
    }
    coins(g)?;
    Some(player)
}
fn coins(g: &mut Game) -> Option<()> {
    let first = g.call(SPAWN, request(0, 0).at([1., 0.24, 1.]))?.entity;
    g.call(ADD, request(first, PICKUP).layout(1, 1).bytes(&[1])?)?;
    g.call(
        VISUAL,
        request(first, 0).at([0.18; 3]).with([1., 0.68, 0.04]),
    )?;
    g.call(PLAY, request(first, FLOAT))?;
    g.call(PREFAB, request(first, PICKUP))?;
    for x in [-1.8, 0., 1.8] {
        g.call(INSTANCE, request(0, PICKUP).at([x, 0.24, -1.]))?;
    }
    Some(())
}
fn tick(g: &mut Game, dt: f32, old: &[u8], out: &mut [u8], hud: &mut [u8]) -> Option<i32> {
    g.call(REGISTER, request(0, SPEED_PERCENT).layout(1, 1))?;
    g.call(REGISTER, request(0, PICKUP).layout(1, 1))?;
    if dt == 0. {
        g.call(FIELD, request(0, SPEED_PERCENT).bytes(b"Speed %")?)?;
        g.call(FIELD, request(0, PICKUP).bytes(b"Points")?)?;
    }
    for (key, y, hz) in [(FLOAT, 0.08, 1.), (WALK, 0.07, 3.), (IDLE, 0.015, 0.7)] {
        g.call(CLIP, request(0, key).at([0., y, 0.]).scalar(hz))?;
    }
    let (mut player, mut score, mut walking) = match old {
        [] => (start(g)?, 0u32, false),
        [VERSION, rest @ ..] if rest.len() == 13 => (
            Id::from_le_bytes(rest[..8].try_into().ok()?),
            u32::from_le_bytes(rest[8..12].try_into().ok()?),
            rest[12] != 0,
        ),
        _ => return None,
    };
    if g.call(VALID, request(player, 0)).is_none() {
        player = bind_player(g)?;
        walking = false;
    }
    if dt > 0. {
        let mut action = |k| g.call(ACTION, request(0, k)).map(|p| p.value);
        let mut x = action(16)? - action(4)?;
        let mut z = action(8)? - action(2)?;
        let mut dash = action(1)? > 0.;
        if let Some(motion) = g.call(ACTION, request(0, key("move"))) {
            [x, z, _] = motion.a;
        }
        if let Some(button) = g.call(ACTION, request(0, key("dash"))) {
            dash = button.b[0] > 0.;
        }
        let rigged = g
            .call(SCENE, request(0, key("stage/mini")))
            .is_some_and(|p| p.entity == player);
        let moving = x != 0. || z != 0.;
        if walking != moving {
            walking = moving;
            if rigged {
                g.call(
                    BLEND,
                    request(player, 0)
                        .bytes(b"idle")?
                        .at([if walking { 2. } else { 1. }, 0., 0.])
                        .scalar(0.12),
                )?;
            }
            g.call(
                BLEND,
                request(player, if walking { WALK } else { IDLE }).scalar(0.12),
            )?;
        }
        g.call(PARAM, request(player, RATE).scalar(SPEED / 2.5))?;
        if rigged {
            g.call(
                PARAM,
                request(player, 0)
                    .bytes(b"alert")?
                    .scalar(f32::from(walking)),
            )?;
        }
        let percent = g.call(GET, request(player, SPEED_PERCENT))?.data[0];
        let step = (dt * SPEED * (percent as f32 / 100.) + if dash { 0.25 } else { 0. })
            / x.hypot(z).max(1.);
        let old_pos = g.call(POSITION, request(player, 0))?.a;
        let pickups = g.query(PICKUP);
        let next_round = pickups.is_empty() && dash;
        let pos = g
            .call(
                MOVE,
                request(player, 0).at([x * step, 0., z * step]).scalar(dt),
            )?
            .a;
        let dx = pos[0] - old_pos[0];
        let dz = pos[2] - old_pos[2];
        for coin in pickups {
            let at = g.call(POSITION, request(coin, 0))?.a;
            let x = at[0] - old_pos[0];
            let z = at[2] - old_pos[2];
            let t = ((x * dx + z * dz) / (dx * dx + dz * dz).max(f32::EPSILON)).clamp(0., 1.);
            if (x - dx * t).hypot(z - dz * t) < 0.32 {
                let points = g.call(GET, request(coin, PICKUP))?;
                g.call(SEND, request(0, COLLECTED).bytes(points.payload())?)?;
                g.call(DESPAWN, request(coin, 0))?;
            }
        }
        score_events(g, &mut score)?;
        if next_round {
            coins(g)?;
        }
    }
    let hint = if g.query(PICKUP).is_empty() {
        "Clear! Space for another round"
    } else {
        "WASD move   Space dash"
    };
    let text = format!("{hint}   Score {score}   Speed {SPEED}");
    hud.get_mut(..text.len())?.copy_from_slice(text.as_bytes());
    out[0] = VERSION;
    out[1..9].copy_from_slice(&player.to_le_bytes());
    out[9..13].copy_from_slice(&score.to_le_bytes());
    out[13] = walking.into();
    Some(14)
}
fn score_events(g: &mut Game, score: &mut u32) -> Option<()> {
    for _ in 0..4096 {
        let Some(event) = g.call(RECEIVE, request(0, COLLECTED)) else {
            break;
        };
        *score += u32::from(event.data[0]);
        g.call(SOUND, request(0, 1))?;
    }
    Some(())
}
/// # Safety
/// Host lends exclusive API access and disjoint, live buffers for this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn amper_step_v2(
    old: *const u8,
    len: usize,
    dt: f32,
    _input: i32,
    out: *mut u8,
    cap: usize,
    hud: *mut u8,
    width: usize,
    api: *mut Api,
) -> i32 {
    std::panic::catch_unwind(|| {
        // SAFETY: buffers and API are borrowed only for the duration of tick.
        unsafe {
            tick(
                &mut Game::enter(&mut *api),
                dt,
                slice::from_raw_parts(old, len),
                slice::from_raw_parts_mut(out, cap),
                slice::from_raw_parts_mut(hud, width),
            )
        }
    })
    .ok()
    .flatten()
    .unwrap_or(-1)
}

#[unsafe(no_mangle)]
pub extern "C" fn amper_abi_v2() -> u64 {
    descriptor()
}
