use amper_nav::*;
fn floor() -> Geometry {
    Geometry::Collider {
        min: [0, -1, 0],
        max: [32, 0, 12],
        top: Some(Area::default()),
    }
}
fn wall(x: i32, z: i32, end: i32) -> Geometry {
    Geometry::Collider {
        min: [x, 0, z],
        max: [x + 1, 4, end],
        top: None,
    }
}
fn bake(g: &[Geometry]) -> NavigationRegion {
    let mut m = NavigationRegion::new(Settings::default());
    for key in [[0, 0], [1, 0]] {
        m.rebake(key, g)
    }
    m
}
#[test]
fn maze() {
    let m = bake(&[floor(), wall(4, 0, 10), wall(9, 2, 12), wall(15, 0, 10)]);
    let p = m.path([0, 0, 0], [20, 0, 0], 1).unwrap();
    assert_eq!(p.cost, 20 + 10 + 9 + 9 + 10);
    assert!(p.points.len() < 20);
    assert!(p.points.iter().filter(|q| q[2] >= 10).count() >= 2);
}
#[test]
fn moved_wall() {
    let mut m = bake(&[floor(), wall(5, 0, 12)]);
    let route = |m: &NavigationRegion| m.path([0, 0, 0], [31, 0, 0], 1);
    assert!(route(&m).is_none());
    let g = [floor(), wall(5, 1, 12)];
    m.rebake([0, 0], &g);
    assert_eq!(route(&m), route(&bake(&g)));
    assert_eq!(route(&m).unwrap().points.len(), 2);
}
#[test]
fn layers_links_and_mask() {
    let mut m = bake(&[floor(), wall(2, 0, 12)]);
    m.set_mask([0, 0, 0], 34, &[true; 34]);
    assert!(m.area([2, 0, 0]).is_none());
    assert!(m.area([33, 0, 0]).is_some());
    let from = [1, 0, 1];
    let to = [3, 0, 1];
    m.links.push(Link {
        from,
        to,
        layers: 2,
        cost: 4,
        id: 88,
        both: false,
    });
    assert!(m.path(from, to, 1).is_none());
    assert!(m.path(to, from, 3).is_none());
    assert_eq!(m.path([0, 0, 1], [6, 0, 1], 3).unwrap().links, [(1, 88)]);
}
#[test]
fn stacked_geometry_and_cost() {
    let a = Area {
        travel: 20,
        ..Default::default()
    };
    let g = [
        floor(),
        Geometry::Triangle([[0, 4, 0], [0, 4, 10], [10, 4, 0]], a),
        Geometry::Collider {
            min: [2, 0, 1],
            max: [3, 1, 2],
            top: Some(a),
        },
    ];
    let m = bake(&g);
    assert_eq!(m.area([1, 4, 1]), Some(a));
    assert_eq!(m.path([0, 0, 1], [4, 0, 1], 1).unwrap().cost, 6);
    let mut reverse = g;
    reverse.reverse();
    assert!(m.polygons().eq(bake(&reverse).polygons()));
}
#[test]
fn crowd_replay() {
    let mut agents: Vec<_> = (0..200)
        .map(|i| Agent {
            position: [(i % 2) * 100, i / 2 * 50],
            velocity: [0; 2],
            preferred: [if i % 2 == 0 { 4 } else { -4 }, 0],
            radius: 5,
            speed: 4,
            layers: 1,
        })
        .collect();
    let mut other = agents.clone();
    other.reverse();
    let mut changed = false;
    for _ in 0..32 {
        for group in [&mut agents, &mut other] {
            avoid(group, 10);
            for a in group {
                changed |= a.velocity != a.preferred;
                for k in 0..2 {
                    a.position[k] += a.velocity[k]
                }
            }
        }
        assert!(agents.iter().eq(other.iter().rev()));
        for pair in agents.as_chunks::<2>().0 {
            let [a, b] = [pair[0].position, pair[1].position];
            assert!((a[0] - b[0]).pow(2) + (a[1] - b[1]).pow(2) >= 100);
        }
    }
    assert!(changed);
    assert!(agents[0].position[0] > 90);
}
#[test]
fn erosion_across_tile_seam_and_headroom() {
    let mut m = NavigationRegion::new(Settings {
        radius: 1,
        ..Default::default()
    });
    let ceiling = Geometry::Collider {
        min: [16, 1, 5],
        max: [17, 2, 6],
        top: None,
    };
    m.rebake([0, 0], &[floor(), ceiling]);
    assert!(m.area([15, 0, 5]).is_none());
    assert!(m.area([15, 0, 3]).is_some());
    m.rebake([0, 0], &[floor()]);
    assert!(m.area([15, 0, 5]).is_some());
    assert!(m.area([0, 0, 0]).is_none());
}
#[test]
fn corner_supercover_and_area_layers() {
    let m = bake(&[floor(), wall(1, 0, 1)]);
    assert_eq!(m.path([0, 0, 0], [1, 0, 1], 1).unwrap().points.len(), 3);
    let m = bake(&[Geometry::Triangle(
        [[0, 0, 0], [0, 0, 12], [12, 0, 0]],
        Area {
            layers: 2,
            ..Default::default()
        },
    )]);
    assert!(m.path([0, 0, 0], [4, 0, 4], 1).is_none());
    assert_eq!(m.path([0, 0, 0], [4, 0, 4], 2).unwrap().points.len(), 2);
}
#[test]
fn negative_tiles_override_and_restore_masks() {
    let mut m = NavigationRegion::new(Settings::default());
    m.set_mask([-2, 0, -1], 3, &[true, false, true]);
    assert_eq!(m.nearest([-1, 0, -1], 1, 1), Some([-2, 0, -1]));
    m.rebake([-1, -1], &[]);
    assert_eq!(m.nearest([-1, 0, -1], 1, 1), Some([0, 0, -1]));
    m.unload([-1, -1]);
    assert_eq!(m.nearest([-1, 0, -1], 1, 1), Some([-2, 0, -1]));
}
#[test]
fn step_needs_shared_clearance_even_after_load() {
    let mut m = bake(&[
        floor(),
        Geometry::Collider {
            min: [15, 2, 0],
            max: [16, 3, 12],
            top: None,
        },
        Geometry::Collider {
            min: [16, 0, 0],
            max: [17, 1, 12],
            top: Some(Area::default()),
        },
    ]);
    for _ in 0..2 {
        assert!(m.area([15, 0, 1]).is_some());
        assert!(m.area([16, 1, 1]).is_some());
        assert!(m.path([15, 0, 1], [16, 1, 1], 1).is_none());
        let bytes = m.encode(125000).unwrap();
        (m, _) = NavigationRegion::decode(&bytes).unwrap();
        assert_eq!(m.encode(125000).unwrap(), bytes);
    }
}
#[test]
fn coincident_spawns_separate() {
    let mut pair = [Agent {
        position: [0, 0],
        velocity: [0, 0],
        preferred: [0, 0],
        radius: 4,
        speed: 2,
        layers: 1,
    }; 2];
    for _ in 0..5 {
        avoid(&mut pair, 8);
        for a in &mut pair {
            a.position[0] += a.velocity[0];
        }
    }
    assert!(pair[0].position[0].abs_diff(pair[1].position[0]) >= 8);
}
#[test]
fn triangle_clearance_and_winding() {
    let a = Area::default();
    let m = bake(&[
        floor(),
        Geometry::Triangle([[0, 3, 0], [8, 3, 0], [0, 3, 8]], a),
        Geometry::Triangle([[0, 0, 5], [10, 10, 5], [10, 9, 5]], a),
    ]);
    assert!(m.area([1, 3, 1]).is_none());
    assert!(m.area([0, 0, 5]).is_none());
    assert!(m.area([9, 0, 5]).is_some());
    let ramp = bake(&[Geometry::Triangle([[0, 0, 0], [0, 0, 8], [8, 4, 0]], a)]);
    assert!(ramp.path([0, 1, 0], [6, 4, 0], 1).is_some());
}
#[test]
fn no_corner_footing_and_radius_follows_slope() {
    let a = Area::default();
    let floor = bake(&[Geometry::Triangle([[0, 0, 0], [0, 0, 8], [8, 0, 0]], a)]);
    assert!(floor.area([4, 0, 4]).is_none());
    let mut ramp = NavigationRegion::new(Settings {
        radius: 2,
        ..Default::default()
    });
    ramp.rebake(
        [0, 0],
        &[Geometry::Triangle([[0, 0, 0], [0, 0, 16], [16, 16, 0]], a)],
    );
    assert!(ramp.path([2, 3, 2], [6, 7, 2], 1).is_some());
}
#[test]
fn stationary_obstacle_cannot_share_the_correction() {
    let mut pair = [Agent {
        position: [0, 0],
        velocity: [4, 0],
        preferred: [2, 0],
        radius: 2,
        speed: 4,
        layers: 1,
    }; 2];
    pair[1] = Agent {
        position: [5, 0],
        speed: 0,
        preferred: [0, 0],
        velocity: [0, 0],
        ..pair[1]
    };
    avoid(&mut pair, 1);
    let [x, z] = pair[0].velocity;
    assert!((5 - x).pow(2) + z * z >= 16);
}
#[test]
fn crossing_predictions_are_checked_together() {
    let mut pair = [Agent {
        position: [0, 0],
        velocity: [0, 0],
        preferred: [2, 2],
        speed: 3,
        radius: 1,
        layers: 1,
    }; 2];
    pair[1].position = [4, 0];
    pair[1].preferred = [-2, 2];
    avoid(&mut pair, 1);
    assert_ne!(pair[0].velocity[0] - pair[1].velocity[0], 4);
}
#[test]
fn overlapping_areas_combine_and_partial_roofs_block() {
    let a = Area {
        layers: 2,
        travel: 8,
        enter: 3,
    };
    let m = bake(&[
        floor(),
        Geometry::Triangle([[0, 0, 0], [0, 0, 8], [8, 0, 0]], a),
        Geometry::Triangle([[0, 1, 0], [0, 1, 8], [8, 1, 0]], a),
    ]);
    assert!(m.area([4, 0, 4]).is_none());
    assert!(m.area([4, 1, 4]).is_none());
    let m = bake(&[
        floor(),
        Geometry::Triangle([[0, 0, 0], [0, 0, 8], [8, 0, 0]], a),
    ]);
    assert_eq!(m.area([1, 0, 1]), Some(Area { layers: 3, ..a }));
}
#[test]
fn follower_replans_and_requests_a_jump() {
    let mut m = bake(&[floor()]);
    let mut group = [NavigationAgent::new([0, 0, 0], [4, 0, 0], 2, 8, 1)];
    navigate(&m, &mut group, 4);
    m.rebake([0, 0], &[floor(), wall(1, 0, 12)]);
    navigate(&m, &mut group, 4);
    assert_eq!(group[0].motion, Motion::Blocked);
    m.links.push(Link {
        from: [0, 0, 0],
        to: [2, 0, 0],
        both: false,
        cost: 1,
        id: 42,
        layers: 1,
    });
    navigate(&m, &mut group, 4);
    assert!(matches!(group[0].motion, Motion::Traverse { id: 42, .. }));
    group[0].body.speed = 0;
    navigate(&m, &mut group, 4);
    assert!(matches!(group[0].motion, Motion::Traverse { id: 42, .. }));
    assert!(group[0].complete_link_checked(&m));
    group[0].body.speed = 8;
    for _ in 0..10 {
        navigate(&m, &mut group, 4);
    }
    assert_eq!(group[0].motion, Motion::Arrived);
}

#[test]
fn separated_floors_and_persistent_occupancy() {
    let mut map = NavigationRegion::new(Settings::default());
    for floor in [0, 10] {
        map.set_mask([0, floor, 0], 5, &[true; 5]);
    }
    let mut group = [
        NavigationAgent::new([0, 0, 0], [4, 0, 0], 12, 8, 1),
        NavigationAgent::new([1, 10, 0], [1, 10, 0], 12, 8, 1),
    ];
    navigate(&map, &mut group, 10);
    assert_eq!(group[0].body.velocity, [8, 0]);
    for _ in 0..20 {
        navigate(&map, &mut group, 10);
    }
    assert_eq!(group[0].motion, Motion::Arrived);
    group[0] = NavigationAgent::new([0, 0, 0], [4, 0, 0], 12, 8, 1);
    group[1].floor = 0;
    group[1].goal = [1, 0, 0];
    for tick in 0..600 {
        if tick % 60 == 0 {
            map.rebake([10, 10], &[]);
        }
        map.set_mask([0, 0, 0], 5, &[true; 5]);
        navigate(&map, &mut group, 10);
        if tick >= 122 {
            assert_eq!(group[0].motion, Motion::Blocked);
        }
    }
    assert_eq!(group[0].motion, Motion::Blocked);
    group[0].replan();
    for _ in 0..24 {
        navigate(&map, &mut group[..1], 10);
    }
    assert_eq!(group[0].motion, Motion::Arrived);
}

#[test]
fn avoidance_filters_priority_and_boundaries() {
    let a = Agent {
        position: [0, 0],
        preferred: [4, 0],
        speed: 4,
        radius: 2,
        layers: 16,
        velocity: [0, 0],
    };
    let b = Agent {
        position: [6, 0],
        preferred: [-4, 0],
        ..a
    };
    let low = Avoidance::default();
    for high in [
        Avoidance { priority: 2, ..low },
        Avoidance { mask: 0, ..low },
    ] {
        let mut agents = [a, b];
        avoid_with(&mut agents, &[high, low], &[], 4);
        assert_eq!(agents[0].velocity, [4, 0]);
        assert_ne!(agents[1].velocity, [-4, 0]);
    }
    for obs in [
        NavigationObstacle3D::Disc {
            position: [7, 0],
            radius: 2,
            velocity: [-2, 0],
            layers: 1,
        },
        NavigationObstacle3D::Boundary {
            vertices: vec![[4, -8], [4, 8]],
            layers: 1,
        },
    ] {
        let mut group = [a, a];
        avoid_with(
            &mut group,
            &[
                low,
                Avoidance {
                    mask: 0,
                    layers: 2,
                    ..low
                },
            ],
            &[obs],
            2,
        );
        assert_ne!(group[0].velocity, [4, 0]);
        assert_eq!(group[1].velocity, [4, 0]);
    }
    let mut group = [a];
    avoid_with(
        &mut group,
        &[Avoidance {
            smoothing: 4,
            ..low
        }],
        &[],
        2,
    );
    assert_eq!(group[0].velocity, [2, 0]);
}
#[test]
fn signals_are_edges_and_report_applied_motion() {
    let mut m = bake(&[floor(), wall(1, 0, 12)]);
    m.links.push(Link {
        from: [0; 3],
        to: [2, 0, 0],
        id: 33,
        layers: 1,
        cost: 1,
        both: false,
    });
    let mut group = [NavigationAgent::new([0; 3], [3, 0, 0], 1, 8, 1)];
    let mut events = vec![];
    for t in 0..10 {
        if t == 2 {
            group[0].complete_link();
        }
        let before = group[0].body.position;
        navigate(&m, &mut group, 4);
        assert_eq!(
            group[0].signals[0],
            Signal::VelocityComputed(std::array::from_fn(
                |i| group[0].body.position[i] - before[i]
            ))
        );
        events.extend_from_slice(&group[0].signals[1..]);
    }
    assert_eq!(
        events,
        [
            Signal::LinkReached {
                id: 33,
                to: [2, 0, 0]
            },
            Signal::TargetReached([3, 0, 0])
        ]
    );
}

#[test]
fn portals_keep_region_and_link_metadata_after_reload() {
    let mut m = NavigationRegion::new(Settings::default());
    let slab = |x, end| Geometry::Collider {
        min: [x, -1, 0],
        max: [end, 0, 8],
        top: Some(Area::default()),
    };
    m.rebake_regions(
        [0, 0],
        &[(11, slab(0, 4)), (22, slab(4, 8)), (33, slab(10, 16))],
    );
    m.links.push(Link {
        from: [7, 0, 2],
        to: [10, 0, 2],
        id: 42,
        layers: 1,
        cost: 1,
        both: true,
    });
    let (m, _) = NavigationRegion::decode(&m.encode(1000).unwrap()).unwrap();
    for mode in [Postprocess::CorridorFunnel, Postprocess::EdgeCentered] {
        let route = m.query([0, 0, 2], [15, 0, 2], 1, mode).unwrap();
        assert_eq!(
            route.segments,
            [
                Segment::Region(11),
                Segment::Region(22),
                Segment::Link(42),
                Segment::Region(33)
            ]
        );
        assert_eq!(
            route.points[1..4],
            [[128, 0, 128], [240, 0, 80], [336, 0, 80]]
        );
    }
}
#[test]
fn funnel_pivots_on_portals_and_edges_use_midpoints() {
    let m = bake(&[floor(), wall(4, 0, 10)]);
    let query = |mode| m.query([0, 0, 0], [20, 0, 0], 1, mode).unwrap();
    let a = query(Postprocess::CorridorFunnel);
    let b = query(Postprocess::EdgeCentered);
    assert!(a.points.len() < b.points.len(), "{a:?} {b:?}");
    assert!(a.points.iter().any(|p| p[2] >= 320));
    assert!(b.points.contains(&[128, 0, 352]));
    for pair in a.points.windows(2) {
        for t in 0..=1000 {
            let sample = |k: usize| (pair[0][k] * (1000 - t) + pair[1][k] * t) / 32000;
            assert!(m.area([sample(0), 0, sample(2)]).is_some(), "{a:?}");
        }
    }
}

#[test]
fn follower_uses_portals_and_reaches_departure_center_before_signalling() {
    let mut m = bake(&[floor(), wall(18, 0, 12)]);
    m.links.push(Link {
        from: [17, 0, 2],
        to: [20, 0, 2],
        id: 17,
        layers: 1,
        both: false,
        cost: 1,
    });
    for mode in [Postprocess::EdgeCentered, Postprocess::CorridorFunnel] {
        let mut a = [NavigationAgent::new([15, 0, 2], [21, 0, 2], 1, 1, 1)];
        a[0].postprocess = mode;
        a[0].avoidance.smoothing = 8;
        navigate(&m, &mut a, 3);
        let route = a[0].route().unwrap();
        assert_eq!(
            route.points.len(),
            if mode == Postprocess::EdgeCentered {
                5
            } else {
                4
            }
        );
        assert_eq!(a[0].current_segment(), Some(Segment::Region(0)));
        let mut traversals = 0;
        for _ in 0..600 {
            navigate(&m, &mut a, 3);
            if let Motion::Traverse { id: 17, .. } = a[0].motion {
                assert_eq!(a[0].body.position, [17 * 32 + 16, 2 * 32 + 16]);
                a[0].complete_link();
                traversals += 1;
            }
        }
        assert_eq!(traversals, 1);
        assert_eq!(a[0].motion, Motion::Arrived);
    }
}

#[test]
fn smoothing_cannot_pin_fast_agents_at_rest() {
    let mut map = NavigationRegion::new(Settings::default());
    map.set_mask([0; 3], 8, &[true; 8]);
    for speed in 1..=16 {
        for smoothing in [8, 32, 255] {
            let mut group = [NavigationAgent::new([0; 3], [5, 0, 0], 1, speed, 1)];
            group[0].avoidance.smoothing = smoothing;
            for _ in 0..200 {
                navigate(&map, &mut group, 3);
                if group[0].motion == Motion::Arrived {
                    break;
                }
                assert!(group[0].body.velocity[0] > 0, "{speed} {smoothing}");
            }
            assert_eq!(group[0].motion, Motion::Arrived, "{speed} {smoothing}");
        }
    }
}

#[test]
fn opposing_queues_pass_through_a_doorway() {
    let mut agents: Vec<_> = [-1, 1]
        .into_iter()
        .flat_map(|dir| {
            (0..8).map(move |i| Agent {
                position: [-dir * (40 + 20 * i), 0],
                velocity: [0, 0],
                preferred: [4 * dir, 0],
                radius: 6,
                speed: 4,
                layers: 1,
            })
        })
        .collect();
    let walls = [-1, 1].map(|side| NavigationObstacle3D::Boundary {
        vertices: vec![[0, side * 29], [0, side * 500]],
        layers: 1,
    });
    let profiles = vec![Avoidance::default(); agents.len()];
    for _ in 0..150 {
        avoid_with(&mut agents, &profiles, &walls, 1);
        for a in &mut agents {
            for k in 0..2 {
                a.position[k] += a.velocity[k];
            }
        }
        for (i, a) in agents.iter().enumerate() {
            if a.position[0].abs() <= 6 {
                assert!(a.position[1].abs() <= 23);
            }
            for b in &agents[..i] {
                assert!(
                    (a.position[0] - b.position[0]).pow(2) + (a.position[1] - b.position[1]).pow(2)
                        >= 144
                );
            }
        }
    }
    assert!(
        agents
            .iter()
            .all(|a| a.position[0] * a.preferred[0].signum() > 40),
        "{agents:?}"
    );
}
