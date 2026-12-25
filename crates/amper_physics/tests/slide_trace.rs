//! Default 60 Hz movement, independent of the batch and single-move implementations.
use amper_physics::dim2::{Body2D, CharacterBody2D, World, rapier::prelude::*};
use std::fmt::Write;

const REFERENCE: &str = r#"
0 ([1032358025, 1012560910], [1032358025, 1052378835], [1082130432, 1061997773], None, None, [0, 0], false, false) []
1 ([1032358025, 1020949518], [1040746633, 1053273620], [1082130432, 1070386381], None, None, [0, 0], false, false) []
2 ([1032358025, 1022175400], [1045220558, 1054245022], [1082130432, 0], Some([0, 3212836864]), Some((0, 0)), [0, 3206125968], false, false) [((0, 0), [1044236298, 1054320520], 1065353216, 0, [1028980229, 1023383354], [1013992500, 1007693240], 1061662244, [0, 3212836864], [0, 1065353216], [1044415244, 1064886812], [993046144, 1057802930], Converged)]
3 ([1032358025, 3156411751], [1049135241, 1053911155], [1082130432, 0], Some([0, 3212836864]), Some((0, 0)), [0, 3206125968], false, false) [((0, 0), [1045237340, 1054245442], 1065353216, 0, [964893952, 928106537], [1032324460, 995730032], 997578336, [0, 3212836864], [0, 1065353216], [1045183692, 1064849271], [3125906944, 1057803422], Converged)]
4 ([1032358025, 3156465319], [1051372203, 1053575614], [1082130432, 0], Some([0, 3212836864]), Some((0, 0)), [0, 3206125968], false, false) [((0, 0), [1049135242, 1053911155], 1065353216, 0, [857735169, 822083609], [1032358020, 995783728], 890634240, [0, 3212836864], [0, 1065353216], [1049114072, 1064682128], [3123011584, 1057803446], PenetratingOrWithinTargetDist)]
5 ([1015012593, 3156465416], [1051896211, 1053240070], [0, 0], Some([3147581090, 3212836674]), Some((0, 0)), [0, 3206125968], true, false) [((0, 0), [1051372203, 1053575614], 1065353216, 0, [0, 0], [1032358025, 995783736], 0, [964297525, 3212836864], [3111781173, 1065353216], [1051371616, 1064514356], [3079749632, 1057803469], PenetratingOrWithinTargetDist), ((1, 0), [1051897888, 1053495083], 1065353216, 0, [1015043924, 3139258679], [1028711784, 3153767634], 1047569341, [3212836864, 2147483648], [1065353216, 0], [1058642329, 1050421668], [1048575997, 3183187488], Converged)]
6 ([3088056761, 3156465558], [1051895059, 1052904521], [0, 0], Some([0, 3212836864]), Some((0, 0)), [0, 3206126088], true, false) [((0, 0), [1051896753, 1053240097], 1065353216, 0, [931623221, 895005519], [1032355858, 995779757], 964555843, [0, 3212836864], [0, 1065353216], [1051867062, 1064346545], [3127094784, 1057803414], Converged), ((1, 0), [1051897889, 1053238249], 1065353216, 0, [944880906, 3093537234], [1032351313, 3156457482], 973417578, [3212836760, 996580529], [1065353112, 3144064177], [1058642329, 1050224254], [1048575997, 3182949336], Converged), ((0, 0), [1051895983, 1053173340], 1065353216, 0, [3068411769, 3137492283], [3085366164, 3154128360], 1045103730, [0, 3212836864], [0, 1065353216], [1051893320, 1064313220], [3097907200, 1057803468], Converged)]
7 ([3171453065, 3174137417], [1050776578, 1051450496], [3221225472, 3223742052], None, None, [0, 0], false, false) []
8 ([3171453065, 3170222731], [1049658097, 1050443863], [3221225472, 3219547746], None, None, [0, 0], false, false) []
9 ([3171453065, 3163064452], [1048503232, 1049884623], [3221225472, 3212836855], None, None, [0, 0], false, false) []
10 ([3171453065, 3143267302], [1046266270, 1049772775], [3221225472, 3192704168], None, None, [0, 0], false, false) []
11 ([3171453065, 1008981780], [1044029308, 1050108320], [3221225472, 1058642339], None, None, [0, 0], false, false) []
12 ([3171453065, 1019133099], [1041792346, 1050889579], [3221225472, 0], Some([0, 3212836864]), Some((0, 0)), [0, 3206125968], false, false) [((0, 0), [1041792347, 1050891257], 1065353216, 0, [3171453060, 1019159946], [2996830208, 845152256], 1065353207, [0, 3212836864], [0, 1065353216], [1041740628, 1063172179], [3125413888, 1057803432], Converged)]
13 ([3171453047, 3156411705], [1038923384, 1050555713], [3221225472, 0], Some([0, 3212836864]), Some((0, 0)), [0, 3206125968], false, false) [((0, 0), [1041783965, 1050889998], 1065353216, 0, [3103978752, 928090153], [3171419540, 995730096], 997559136, [0, 3212836864], [0, 1065353216], [1041788080, 1063171549], [947986432, 1057803466], Converged), ((0, 0), [1040355567, 1050674061], 1065353216, 0, [3165610839, 3151132549], [3158530934, 3144314290], 1059329271, [991631502, 3212836817], [3139115150, 1065353169], [3164753801, 1064742970], [3189168706, 1059482014], Converged)]
14 ([3171453051, 3156465368], [1034449466, 1050220170], [3221225472, 0], Some([0, 3212836864]), Some((0, 0)), [0, 3206125968], false, false) [((0, 0), [1038923381, 1050555713], 1065353216, 0, [2996830209, 822083609], [3171453060, 995783728], 890634240, [0, 3212836864], [0, 1065353216], [1038913912, 1063004406], [3096704000, 1057803468], PenetratingOrWithinTargetDist), ((0, 0), [1035787804, 1050318867], 1065353216, 0, [3166658925, 3152497516], [3156434762, 3141798884], 1060334419, [991169133, 3212836821], [3138652781, 1065353173], [3165974897, 1064563485], [3186235721, 1059480085], Converged)]
15 ([3171453065, 3156465498], [1028152299, 1049884623], [3221225472, 0], Some([0, 3212836864]), Some((0, 0)), [0, 3206125968], false, false) [((0, 0), [1034449466, 1050220170], 1065353216, 0, [0, 0], [3171453065, 995783736], 0, [955908408, 3212836864], [3103392056, 1065353216], [1034444216, 1062836634], [3089334272, 1057803468], PenetratingOrWithinTargetDist)]
"#;

const RECORD: &str = r#"Missing slide trace. From the repository root, record on 663b28fd with:
mkdir -p target && d=$(mktemp -d target/slide.XXXXXXXX) && git archive 663b28fd | tar -x -C "$d" &&
cp crates/amper_physics/tests/slide_trace.rs "$d/crates/amper_physics/tests/" &&
(cd "$d" && cargo test --locked -p amper_physics --test slide_trace record_slide_trace -- --ignored --exact --nocapture)
Replace REFERENCE with the printed declaration."#;

fn bits(v: Vector<Real>) -> [u32; 2] {
    [v.x.to_bits(), v.y.to_bits()]
}

fn trace() -> String {
    let mut world = World::new();
    let (lift, _) = world.spawn(
        Body2D::CharacterBody2D,
        Isometry::translation(0., 1.1),
        ColliderBuilder::cuboid(2., 0.1),
    );
    world.spawn(
        Body2D::StaticBody2D,
        Isometry::translation(0.7, 0.),
        ColliderBuilder::cuboid(0.1, 1.),
    );
    let (body, collider) = world.spawn(
        Body2D::CharacterBody2D,
        Isometry::translation(0., 0.35),
        ColliderBuilder::capsule_y(0.3, 0.25),
    );
    world.sync_queries();
    let mut player = CharacterBody2D::new(collider);
    let mut trace = String::new();
    for tick in 0..16 {
        world.bodies[lift]
            .set_next_kinematic_translation(vector![0., 1.1 - 0.01 * (tick + 1) as f32]);
        player.velocity.x = if tick < 7 { 4. } else { -2. };
        player.velocity.y = if tick == 7 {
            -2.
        } else {
            player.velocity.y + 0.8
        };
        let mut hits = Vec::new();
        let travel = player
            .move_and_slide(&mut world, |collision| {
                let hit = collision.hit;
                hits.push((
                    collision.handle.into_raw_parts(),
                    bits(collision.character_pos.translation.vector),
                    collision.character_pos.rotation.cos_angle().to_bits(),
                    collision.character_pos.rotation.sin_angle().to_bits(),
                    bits(collision.translation_applied),
                    bits(collision.translation_remaining),
                    hit.time_of_impact.to_bits(),
                    bits(*hit.normal1),
                    bits(*hit.normal2),
                    bits(hit.witness1.coords),
                    bits(hit.witness2.coords),
                    hit.status,
                ));
            })
            .unwrap();
        world.step(&mut Vec::new());
        let state = (
            bits(travel),
            bits(*world.bodies[body].translation()),
            bits(player.velocity),
            player.floor_normal.map(bits),
            player.platform.map(|h| h.into_raw_parts()),
            bits(player.platform_velocity),
            player.on_wall,
            player.on_ceiling,
        );
        writeln!(trace, "{tick} {state:?} {hits:?}").unwrap();
    }
    trace
}

#[test]
fn default_slide_matches_frozen_trace() {
    assert!(!REFERENCE.trim().is_empty(), "{RECORD}");
    let actual = trace();
    let mut lines = REFERENCE.trim().lines();
    for (tick, line) in actual.lines().enumerate() {
        assert_eq!(lines.next(), Some(line), "tick {tick}");
    }
    assert_eq!(lines.next(), None, "trace ended early");
}

#[test]
#[ignore = "record only on 663b28fd"]
fn record_slide_trace() {
    println!("const REFERENCE: &str = r#\"\n{}\"#;", trace());
}
