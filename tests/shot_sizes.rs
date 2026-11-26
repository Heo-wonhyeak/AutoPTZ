use autoptz::{
    rehearsal::{Rehearsal, Scene},
    settings::{nominal_focal_mm, HeadroomMode, InputMode, Settings, Shot, Viewport},
    tracking::{measured_size, size_goal, Demand, Framer, Match, Target, ZoomCheck},
};
use autoptz_video::Source;
use std::{
    fs,
    time::{Duration, Instant},
};

const ASPECT: f32 = 16. / 9.;

#[test]
fn settings_load_new_and_legacy_shots() {
    let dir = std::env::temp_dir().join(format!("autoptz-shot-load-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    assert_eq!(Settings::load(&dir).unwrap().shot, Shot::Current);
    for (json, shot, mode) in [
        (
            r#"{"shot":"Bust","headroom":0.15}"#,
            Shot::Bust,
            HeadroomMode::Fixed,
        ),
        (
            r#"{"shot":"Knee","headroom_mode":"Current"}"#,
            Shot::Knee,
            HeadroomMode::Current,
        ),
        (r#"{"headroom":0.13}"#, Shot::Bust, HeadroomMode::Fixed),
        ("{}", Shot::Current, HeadroomMode::Current),
    ] {
        fs::write(dir.join("settings.json"), json).unwrap();
        let cfg = Settings::load(&dir).unwrap();
        assert_eq!((cfg.shot, cfg.headroom_mode), (shot, mode));
    }
    for shot in [
        Shot::Current,
        Shot::Full,
        Shot::Knee,
        Shot::Waist,
        Shot::Bust,
    ] {
        let cfg = Settings {
            shot,
            ..Default::default()
        };
        cfg.save(&dir).unwrap();
        assert_eq!(Settings::load(&dir).unwrap(), cfg);
    }
    fs::remove_dir_all(dir).unwrap();
}

// Exercise the optical feedback loop using the painted figure's independent
// landmarks and the real target association on every successive frame.
#[test]
fn anatomical_bottoms_converge_in_16_by_9_and_stop_at_the_real_lens_end() {
    for (lens_index, scene) in [
        (0, Scene::Still),
        (1, Scene::Still),
        (0, Scene::Telephoto150),
        (0, Scene::Telephoto300),
    ] {
        for (shot, landmark, bottom) in [
            (Shot::Full, 450., 0.98),
            (Shot::Knee, 345., 1.),
            (Shot::Waist, 230., 1.),
            (Shot::Bust, 148., 1.),
        ] {
            let start = Instant::now();
            let cfg = Settings {
                lens_index,
                shot,
                ..Settings::default()
            };
            let mut sim = Rehearsal::new(start);
            sim.lens_index = lens_index;
            sim.scene(scene);
            let mut framer = Framer::default();
            let mut demand = Demand::default();
            let mut target = None;
            let mut last_move = 0;
            let steps = 600;
            for i in 0..steps {
                let at = start + Duration::from_millis(i * 50);
                sim.tick(at, demand, cfg.mode);
                let frame = sim.snapshot(Source::Sony, cfg.mode).frame.unwrap();
                let p = &frame.people[0];
                let tr = target.get_or_insert_with(|| Target::new(p, at).unwrap());
                assert_eq!(
                    tr.observe(&frame.people, at),
                    Match::Confirmed(0),
                    "{scene:?} {shot:?}, step {i}"
                );
                demand = framer.calculate_for_targets(
                    p,
                    &cfg,
                    Some(sim.zoom),
                    (ASPECT, Viewport::default()),
                    cfg.headroom,
                    None,
                    (at, at),
                );
                if demand.zoom.is_some() || demand.tilt != 0. {
                    last_move = i;
                }
                if i >= steps - 50 {
                    let fig = sim.figures(Source::Sony)[0];
                    assert!((fig.head - cfg.headroom).abs() < 0.009,
                        "{scene:?} {lens_index} {shot:?} step {i} head {} zoom {} demand {demand:?}", fig.head, sim.zoom);
                    let lower = fig.head + landmark * fig.size / 540.;
                    if lens_index == 1 && shot == Shot::Bust {
                        assert_eq!(sim.zoom, 1.);
                        assert_eq!(nominal_focal_mm(lens_index, sim.zoom), 180.);
                        assert!(lower < bottom - 0.04);
                    } else {
                        assert!(
                            (lower - bottom).abs() < 0.021,
                            "{scene:?} {i} {lens_index} {shot:?} bottom {lower}, z={} demand={demand:?}", sim.zoom
                        );
                    }
                    assert_eq!(demand.zoom, None);
                    assert_eq!(demand.tilt, 0.);
                    if i == steps - 1 {
                        println!("scene={scene:?} lens={lens_index} shot={shot:?} head={:.3} bottom={lower:.3} focal={:.1}mm last_motion={:.1}s", fig.head, nominal_focal_mm(lens_index, sim.zoom), last_move as f32 * 0.05);
                    }
                }
            }
        }
    }
}

#[test]
fn locked_size_survives_hand_occlusion_and_headroom_changes() {
    let start = Instant::now();
    let cfg = Settings::default();
    let mut sim = Rehearsal::new(start);
    sim.tick(start, Demand::default(), cfg.mode);
    let frame = sim.snapshot(Source::Sony, cfg.mode).frame.unwrap();
    // Both shoulders fit this crop. The raised hand extends above the crown and off the left edge.
    let vp = Viewport {
        x: 0.22,
        w: 0.34,
        ..Default::default()
    };
    let aspect = ASPECT * vp.w;
    let p = vp.project(&frame.people[0]).unwrap();
    let head = p.head_top.unwrap();
    let captured = measured_size(&p, aspect).unwrap();
    let mut target = Target::new(&p, start).unwrap();
    let mut framer = Framer::default();
    framer.capture_pose(&p, aspect);
    sim.scene(Scene::Hand);
    let mut at = start;
    let mut demand = Demand::default();
    let new_head = head + 0.06;
    let mut tilted = false;
    for i in 0..350 {
        at += Duration::from_millis(50);
        sim.tick(at, demand, cfg.mode);
        let frame = sim.snapshot(Source::Sony, cfg.mode).frame.unwrap();
        let hand = vp.project(&frame.people[0]).unwrap();
        let observed_head = hand.head_top.unwrap();
        assert!(hand.bounds[1] < observed_head && hand.bounds[0] == 0.);
        assert_eq!(measured_size(&hand, aspect), Some(captured));
        assert_eq!(
            target.observe(std::slice::from_ref(&hand), at),
            Match::Confirmed(0)
        );
        let goal = if i < 40 { head } else { new_head };
        demand = framer.calculate_for_targets(
            &hand,
            &cfg,
            Some(sim.zoom),
            (aspect, vp),
            goal,
            Some(captured),
            (at, at),
        );
        assert!(demand.zoom.is_none());
        if i < 40 {
            assert_eq!(demand.tilt, 0.);
        } else {
            tilted |= demand.tilt > 0.;
        }
        if i >= 330 {
            assert!((observed_head - new_head).abs() < 0.009);
            assert_eq!(demand.tilt, 0.);
        }
    }
    assert!(tilted);
    sim.scene(Scene::Hidden);
    at += Duration::from_millis(50);
    sim.tick(at, Demand::default(), cfg.mode);
    let hidden = sim.snapshot(Source::Sony, cfg.mode).frame.unwrap();
    let others: Vec<_> = hidden.people.iter().filter_map(|p| vp.project(p)).collect();
    assert_eq!(target.observe(&others, at), Match::Waiting);
    sim.scene(Scene::Still);
    // Perturb focal length while out of sight, staying within association range.
    sim.zoom -= 0.035;
    for i in 0..500 {
        at += Duration::from_millis(50);
        sim.tick(at, demand, cfg.mode);
        let f = sim.snapshot(Source::Sony, cfg.mode).frame.unwrap();
        let people: Vec<_> = f.people.iter().filter_map(|p| vp.project(p)).collect();
        if i < 2 {
            assert_eq!(target.observe(&people, at), Match::Waiting);
            continue;
        }
        assert_eq!(target.observe(&people, at), Match::Confirmed(0));
        demand = framer.calculate_for_targets(
            &people[0],
            &cfg,
            Some(sim.zoom),
            (aspect, vp),
            new_head,
            Some(captured),
            (at, at),
        );
        if i > 450 {
            assert!((measured_size(&people[0], aspect).unwrap() / captured - 1.).abs() < 0.013);
            assert!((people[0].head_top.unwrap() - new_head).abs() < 0.009);
            assert_eq!(demand.zoom, None);
        }
    }
    assert_eq!(
        size_goal(Shot::Current, head + 0.1, Some(captured)),
        Some(captured)
    );
    assert_eq!(size_goal(Shot::Current, head, None), None);
}

#[test]
fn invalid_or_cropped_measurements_do_not_drive_or_replace_the_lock() {
    let start = Instant::now();
    let cfg = Settings::default();
    let mut sim = Rehearsal::new(start);
    sim.tick(start, Demand::default(), cfg.mode);
    let frame = sim.snapshot(Source::Sony, cfg.mode).frame.unwrap();
    let p = &frame.people[0];
    let captured = measured_size(p, ASPECT).unwrap();
    let view = Viewport {
        x: 0.15,
        w: 0.75,
        h: 0.9,
        mirror: true,
        ..Default::default()
    };
    let projected = view.project(p).unwrap();
    assert!(
        (measured_size(&projected, ASPECT * view.w / view.h).unwrap() - captured / view.h).abs()
            < 1e-6
    );
    let crop = Viewport {
        x: p.torso[0] - 0.02,
        w: 0.5,
        ..Default::default()
    };
    let side = crop.project(p).unwrap();
    let mut head = p.clone();
    head.head_top = Some(0.);
    let mut unknown = p.clone();
    unknown.shoulders = None;
    let mut bad = p.clone();
    bad.shoulders = Some(f32::NAN);
    let mut invalid_torso = p.clone();
    invalid_torso.torso_height = Some(-0.2);
    let mut no_line = p.clone();
    no_line.shoulder_y = None;
    let mut line_above_head = p.clone();
    line_above_head.shoulder_y = p.head_top;
    let mut outside = p.clone();
    outside.shoulder_y = Some(1.01);
    for invalid in [
        &side,
        &head,
        &unknown,
        &bad,
        &invalid_torso,
        &no_line,
        &line_above_head,
        &outside,
    ] {
        assert_eq!(measured_size(invalid, ASPECT), None);
        let mut framer = Framer::default();
        framer.capture_pose(p, ASPECT);
        for i in 0..30 {
            let at = start + Duration::from_millis(i * 50);
            let demand = framer.calculate_for_targets(
                invalid,
                &cfg,
                Some(0.5),
                (ASPECT, Viewport::default()),
                p.head_top.unwrap(),
                Some(2. * captured),
                (at, at),
            );
            assert_eq!(demand.zoom, None);
        }
    }
}

#[test]
fn turning_to_the_board_withholds_size_and_zoom_until_facing_front_again() {
    for shot in [Shot::Current, Shot::Bust] {
        let start = Instant::now();
        let cfg = Settings {
            shot,
            ..Settings::default()
        };
        let mut sim = Rehearsal::new(start);
        sim.tick(start, Demand::default(), cfg.mode);
        let initial = sim.snapshot(Source::Sony, cfg.mode).frame.unwrap();
        let p = &initial.people[0];
        let head = p.head_top.unwrap();
        let captured = measured_size(p, ASPECT);
        let z = sim.zoom;
        let mut framer = Framer::default();
        framer.capture_pose(p, ASPECT);
        let mut demand = Demand::default();
        let mut forward_zoom = false;
        for i in 1..=80 {
            let at = start + Duration::from_millis(i * 50);
            sim.tick(at, demand, cfg.mode);
            let frame = sim.snapshot(Source::Sony, cfg.mode).frame.unwrap();
            let mut person = frame.people[0].clone();
            let turned = i <= 40;
            if turned {
                // A 60° turn halves the horizontal distance between the shoulder joints.
                // The crown and shoulder line stay fixed. Vision's bust shirt sample moves.
                let front_span = person.shoulders.unwrap();
                person.shoulders = Some(front_span * 0.5);
                if person.torso_height.is_none() {
                    person.torso[1] -= 0.32 * front_span * ASPECT * 0.5;
                }
            }
            demand = framer.calculate_for_targets(
                &person,
                &cfg,
                Some(sim.zoom),
                (ASPECT, cfg.wifi_view),
                head,
                captured,
                (at, at),
            );
            if turned {
                assert!(demand.zoom.is_none() && measured_size(&person, ASPECT).is_none());
                assert_eq!(sim.zoom, z);
            } else {
                assert!(measured_size(&person, ASPECT).is_some());
                if shot == Shot::Current {
                    assert_eq!(sim.zoom, z);
                    assert!(demand.zoom.is_none());
                }
                forward_zoom |= demand.zoom.is_some_and(|target| target > sim.zoom);
            }
        }
        assert_eq!(forward_zoom, shot == Shot::Bust);
    }
}

#[test]
fn current_shot_holds_on_turns_in_either_direction_and_tracks_distance() {
    let start = Instant::now();
    let cfg = Settings::default();
    let mut sim = Rehearsal::new(start);
    sim.tick(start, Demand::default(), cfg.mode);
    let frame = sim.snapshot(Source::Sony, cfg.mode).frame.unwrap();
    let front = &frame.people[0];
    // The hips are outside the picture, but both shoulder joints are measured.
    assert!(front.torso_height.is_none());
    assert!(front.shoulder_y.is_some());
    let head = front.head_top.unwrap();
    let pose = |span_factor: f32| {
        let mut p = front.clone();
        let span = p.shoulders.unwrap();
        p.shoulders = Some(span * span_factor);
        p.torso[1] += 0.32 * ASPECT * span * (span_factor - 1.);
        p
    };
    // A broader presenter at 45° also passes the existing absolute width floor.
    for (angle, build) in [(30_f32, 1.), (40., 1.), (45., 1.1)] {
        let straight = pose(build);
        let turned = pose(build * angle.to_radians().cos());
        for (first, after_turn) in [(&straight, &turned), (&turned, &straight)] {
            let mut framer = Framer::default();
            let goal = framer.measured_size(first, ASPECT, Shot::Current).unwrap();
            assert!(measured_size(after_turn, ASPECT).is_some());
            framer.capture_pose(first, ASPECT);
            let mut at = start;
            // The very first control frame can already have the changed pose.
            for i in 1..=30 {
                if i == 15 {
                    framer.reset_motion(); // temporary loss and reacquisition of this person
                }
                at += Duration::from_millis(50);
                assert_eq!(
                    framer.measured_size(after_turn, ASPECT, Shot::Current),
                    None
                );
                let demand = framer.calculate_for_targets(
                    after_turn,
                    &cfg,
                    Some(sim.zoom),
                    (ASPECT, cfg.wifi_view),
                    head,
                    Some(goal),
                    (at, at),
                );
                assert_eq!(demand.zoom, None);
            }
            // Back in the starting pose, a pure distance change scales both dimensions.
            for scale in [0.8, 1.2] {
                let mut moved = first.clone();
                moved.shoulders = moved.shoulders.map(|w| w * scale);
                moved.shoulder_y = moved.shoulder_y.map(|y| head + (y - head) * scale);
                moved.torso[1] = head + (moved.torso[1] - head) * scale;
                let width = framer.measured_size(&moved, ASPECT, Shot::Current).unwrap();
                assert!((width / goal - scale).abs() < 1e-5);
                let mut demand = Demand::default();
                for _ in 0..12 {
                    at += Duration::from_millis(50);
                    demand = framer.calculate_for_targets(
                        &moved,
                        &cfg,
                        Some(sim.zoom),
                        (ASPECT, cfg.wifi_view),
                        head,
                        Some(goal),
                        (at, at),
                    );
                }
                assert!((demand.zoom.unwrap() - sim.zoom) * (1. - scale) > 0.);
            }
        }
    }
}

#[test]
fn current_shot_tracks_distance_across_the_shirt_crop_and_holds_ambiguous_turns() {
    let start = Instant::now();
    let cfg = Settings::default();
    let mut sim = Rehearsal::new(start);
    sim.tick(start, Demand::default(), cfg.mode);
    let frame = sim.snapshot(Source::Sony, cfg.mode).frame.unwrap();
    let head = 0.10;
    let bust = |scale: f32, facing: f32| {
        let mut p = frame.people[0].clone();
        let unit = (1. - head) / 148. * scale;
        let width = 90. * unit * facing;
        let shoulder_y = head + 102. * unit;
        assert!(shoulder_y < 1.);
        p.head_top = Some(head);
        p.shoulders = Some(width / ASPECT);
        p.shoulder_y = Some(shoulder_y);
        p.torso_height = None;
        p.torso = [0.5, (shoulder_y + 0.32 * width).min(1.)];
        p
    };
    let visible = bust(1., 1.);
    let closer = bust(1.15, 1.);
    let closer_turned = bust(1.15, 0.85);
    let tight = bust(1.30, 1.);
    let turned = bust(1.30, 0.85);
    let near_edge = bust(148. / 132., 1.);
    let approaching = bust(1.40, 1.);
    assert!(visible.torso[1] < 1.);
    assert!(closer_turned.torso[1] < 1.);
    assert!((0.98..1.).contains(&near_edge.torso[1]));
    for p in [&closer, &tight, &turned, &approaching] {
        assert_eq!(p.torso[1], 1.);
        assert!(measured_size(p, ASPECT).is_some());
    }
    for (first, next, direction) in [
        (&visible, &closer, -1),        // approaching clips the sample; zoom out
        (&closer, &visible, 1),         // start clipped, then step away; zoom in
        (&near_edge, &approaching, -1), // start just above the edge, then approach
        (&closer, &approaching, -1),    // start clipped and move closer still
        (&closer_turned, &closer, 0),   // turning alone crosses the crop boundary
        (&closer, &closer_turned, 0),
        (&tight, &turned, 0), // shirt stays clipped throughout the turn
        (&turned, &tight, 0),
    ] {
        let mut framer = Framer::default();
        let goal = framer.measured_size(first, ASPECT, Shot::Current).unwrap();
        framer.capture_pose(first, ASPECT);
        assert_eq!(
            framer.measured_size(first, ASPECT, Shot::Current),
            Some(goal)
        );
        let expected_width = measured_size(next, ASPECT).filter(|_| direction != 0);
        assert_eq!(
            framer.measured_size(next, ASPECT, Shot::Current),
            expected_width
        );
        let mut demand = Demand::default();
        for i in 1..=16 {
            let at = start + Duration::from_millis(i * 50);
            demand = framer.calculate_for_targets(
                next,
                &cfg,
                Some(sim.zoom),
                (ASPECT, cfg.wifi_view),
                head,
                Some(goal),
                (at, at),
            );
            if direction == 0 {
                assert!(demand.zoom.is_none());
            }
        }
        if direction != 0 {
            assert!((demand.zoom.unwrap() - sim.zoom) * direction as f32 > 0.);
        }
    }

    // Keep the crown at its target and feed the applied focal length back into
    // both measured dimensions. Check the lens settles after each distance change.
    let start_focal = nominal_focal_mm(cfg.lens_index, sim.zoom);
    let mut framer = Framer::default();
    let goal = framer
        .measured_size(&closer, ASPECT, Shot::Current)
        .unwrap();
    framer.capture_pose(&closer, ASPECT);
    let mut at = start;
    let mut demand = Demand::default();
    for distance_scale in [1.0, 1.15, 1.40, 1.15] {
        for _ in 0..200 {
            at += Duration::from_millis(50);
            sim.tick(at, demand, cfg.mode);
            let mag = nominal_focal_mm(cfg.lens_index, sim.zoom) / start_focal;
            let observed = bust(distance_scale * mag, 1.);
            demand = framer.calculate_for_targets(
                &observed,
                &cfg,
                Some(sim.zoom),
                (ASPECT, cfg.wifi_view),
                head,
                Some(goal),
                (at, at),
            );
        }
        let mag = nominal_focal_mm(cfg.lens_index, sim.zoom) / start_focal;
        assert!(
            (mag / (1.15 / distance_scale) - 1.).abs() < 0.013,
            "distance scale={distance_scale}, lens magnification={mag}"
        );
        assert_eq!(demand.zoom, None);
    }
}

#[test]
fn bottom_clipped_shirt_cannot_supply_evidence_of_magnification() {
    let start = Instant::now();
    let mut sim = Rehearsal::new(start);
    sim.tick(start, Demand::default(), InputMode::Auto);
    let initial = sim.snapshot(Source::Sony, InputMode::Auto).frame.unwrap();
    let mut tight = initial.people[0].clone();
    tight.torso = [0.5, 1.];
    tight.shoulder_y = Some(0.92);
    tight.torso_height = None;
    tight.shoulders = Some(0.40);
    for view in [
        Viewport::default(),
        Viewport {
            y: 0.02,
            h: 0.980005,
            ..Viewport::default()
        },
    ] {
        let aspect = ASPECT * view.w / view.h;
        let mut sample = view.project(&tight).unwrap();
        if view.y > 0. {
            assert!(sample.torso[1] < 1. && sample.torso[1] > 0.9999);
        }
        let mut check = ZoomCheck::default();
        assert!(!check.inconsistent_in_view(&sample, aspect, 18., true));
        // Tilt translates crown and shoulders together while the shirt stays clipped.
        let dy = 0.055 - sample.head_top.unwrap();
        sample.shoulder_y = sample.shoulder_y.map(|y| y + dy);
        sample.head_top = Some(0.055);
        let framer = Framer::default();
        assert_eq!(
            framer.measured_size(&sample, aspect, Shot::Current),
            sample.shoulders.map(|span| span * aspect)
        );
        assert!(framer.measured_size(&sample, aspect, Shot::Bust).is_some());
        assert!(!check.inconsistent_in_view(&sample, aspect, 15., true));
        assert!(!check.inconsistent_in_view(&sample, aspect, 15., true));
        assert!(check.inconsistent_in_view(&sample, aspect, 15., true));
    }
    tight.shoulders = Some(0.17);
    assert!(measured_size(&tight, ASPECT).is_none());
}

#[test]
fn zoom_step_keeps_a_low_headroom_capture_inside_an_offset_crop() {
    let start = Instant::now();
    let cfg = Settings {
        wifi_view: Viewport {
            y: 0.1,
            h: 0.6,
            ..Default::default()
        },
        ..Settings::default()
    };
    let mut sim = Rehearsal::new(start);
    sim.tick(start, Demand::default(), cfg.mode);
    let frame = sim.snapshot(Source::Sony, cfg.mode).frame.unwrap();
    let mut p = cfg.wifi_view.project(&frame.people[0]).unwrap();
    let dy = 0.002 - p.head_top.unwrap();
    p.shoulder_y = p.shoulder_y.map(|y| y + dy);
    p.torso[1] += dy;
    p.head_top = Some(0.002);
    let aspect = ASPECT / cfg.wifi_view.h;
    let size = measured_size(&p, aspect).unwrap();
    let mut framer = Framer::default();
    framer.capture_pose(&p, aspect);
    let mut demand = Demand::default();
    for i in 0..20 {
        let at = start + Duration::from_millis(i * 50);
        demand = framer.calculate_for_targets(
            &p,
            &cfg,
            Some(0.1),
            (aspect, cfg.wifi_view),
            0.002,
            Some(1.2 * size),
            (at, at),
        );
    }
    let target = demand.zoom.unwrap();
    assert!(target > 0.1);
    let mag = nominal_focal_mm(0, target) / nominal_focal_mm(0, 0.1);
    let axis = (0.5 - cfg.wifi_view.y) / cfg.wifi_view.h;
    assert!(axis + (0.002 - axis) * mag > 0.);
}

#[test]
fn zoom_hold_cancels_only_the_tilt_paired_with_optical_motion() {
    let start = Instant::now();
    let cfg = Settings::default();
    let mut sim = Rehearsal::new(start);
    sim.tick(start, Demand::default(), cfg.mode);
    let initial = sim.snapshot(Source::Sony, cfg.mode).frame.unwrap();
    let p = &initial.people[0];
    let head = p.head_top.unwrap();
    let size = Some(measured_size(p, ASPECT).unwrap() * 1.2);
    let mut demand = Demand::default();
    let mut framer = Framer::default();
    let mut compensated = false;
    framer.capture_pose(p, ASPECT);
    for i in 1..=30 {
        let at = start + Duration::from_millis(i * 50);
        sim.tick(at, demand, cfg.mode);
        let frame = sim.snapshot(Source::Sony, cfg.mode).frame.unwrap();
        demand = framer.calculate_for_targets(
            &frame.people[0],
            &cfg,
            Some(sim.zoom),
            (ASPECT, cfg.wifi_view),
            head,
            size,
            (at, at),
        );
        if demand.zoom.is_some() && demand.tilt != 0. {
            framer.withhold_zoom(&mut demand);
            assert!(demand.zoom.is_none() && demand.tilt == 0.);
            compensated = true;
            break;
        }
    }
    assert!(compensated);
    let at = start + Duration::from_secs(2);
    demand = framer.calculate_for_targets(
        p,
        &cfg,
        Some(sim.zoom),
        (ASPECT, cfg.wifi_view),
        head + 0.04,
        size,
        (at, at),
    );
    framer.withhold_zoom(&mut demand);
    assert!(demand.zoom.is_none() && demand.tilt > 0.);
}

#[test]
fn offscreen_manual_axes_work_with_no_detected_person() {
    let start = Instant::now();
    let mut sim = Rehearsal::new(start);
    sim.scene(Scene::Offscreen);
    let mode = InputMode::Auto;
    sim.tick(start, Demand::default(), mode);
    assert!(sim
        .snapshot(Source::Sony, mode)
        .frame
        .unwrap()
        .people
        .is_empty());
    let before = sim.figures(Source::Sony)[0];
    for i in 1..=4 {
        sim.tick(
            start + Duration::from_millis(i * 50),
            Demand {
                pan: 2.,
                tilt: 1.,
                zoom: Some(0.1),
            },
            mode,
        );
        assert!(sim
            .snapshot(Source::Sony, mode)
            .frame
            .unwrap()
            .people
            .is_empty());
    }
    let moved = sim.figures(Source::Sony)[0];
    assert!(moved.x < before.x && moved.head > before.head && moved.size < before.size);
    for i in 5..=90 {
        sim.tick(
            start + Duration::from_millis(i * 50),
            Demand {
                pan: 1.,
                ..Default::default()
            },
            mode,
        );
    }
    let frame = sim.snapshot(Source::Sony, mode).frame.unwrap();
    assert!(Target::new(&frame.people[0], frame.received_at).is_some());
    assert!(measured_size(&frame.people[0], ASPECT).is_some());
}
