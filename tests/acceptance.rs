use autoptz::{
    rehearsal::{Rehearsal, Scene, PREVIEW_AGE},
    runtime::{Action, App, Jog, Tilt, View},
    session::Routing,
    settings::{HeadroomMode, InputMode, Settings, Shot, Viewport},
    tracking::{hit, Demand, Framer, Match, Target, CONTROL_AGE},
};
use autoptz_video::{Person, Source};
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::PathBuf,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
    thread,
    time::{Duration, Instant},
};

// Build the loopback responder with the same PEAK/R SDK codecs as the driver.
use autoptz_gimbal::GatewayConfig;
#[allow(dead_code)]
#[path = "../crates/gimbal/src/peak.rs"]
mod peak;
#[allow(dead_code)]
#[path = "../crates/gimbal/src/protocol.rs"]
mod protocol;

struct Sandbox(PathBuf);
impl Sandbox {
    fn new() -> Self {
        static ID: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "autoptz-test-{}-{}",
            std::process::id(),
            ID.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
    fn app(&self) -> App {
        App::open(self.0.clone(), true).unwrap()
    }
    fn sony_fixture(&self) -> PathBuf {
        let helper = self.0.join("sony-fixture");
        fs::copy("crates/video/tests/socket_fixture.py", &helper).unwrap();
        fs::set_permissions(&helper, fs::Permissions::from_mode(0o700)).unwrap();
        helper
    }
}
impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
fn wait(app: &App, p: impl Fn(&View) -> bool) -> Arc<View> {
    let end = Instant::now() + Duration::from_secs(3);
    loop {
        let v = app.view();
        if p(&v) {
            return v;
        }
        assert!(Instant::now() < end, "{}", v.data);
        thread::sleep(Duration::from_millis(8));
    }
}
fn select_and_start(app: &App) {
    let v = wait(app, |v| !v.people.is_empty());
    let xy = v.people[0].torso;
    app.action(Action::Pick(v, xy)).unwrap();
    wait(app, |v| v.data["can_start"] == true);
    app.action(Action::Start).unwrap();
    wait(app, |v| v.data["armed"] == true);
}
fn stopped(v: &View) {
    assert_eq!(v.data["armed"], false);
    assert_eq!(v.data["target"], false);
    assert_eq!(v.data["pan"], 0.0);
    assert_eq!(v.data["tilt"], 0.0);
}
fn speaker() -> Person {
    Person {
        bounds: [0.38, 0.08, 0.62, 0.9],
        head_top: Some(0.08),
        torso: [0.5, 0.43],
        shoulders: Some(0.25),
        shoulder_y: Some(0.27),
        torso_height: Some(0.32),
        appearance: Some([0.2, 0.6, 0.5]),
        confidence: 0.98,
    }
}

#[test]
fn auto_start_fallback_and_operator_return_even_after_both_inputs_fail() {
    let mut route = Routing::default();
    let auto = InputMode::Auto;
    route.update(auto, false, true, false);
    assert_eq!(route.active, Some(Source::Sdi));
    route.update(auto, false, false, false);
    assert_eq!(route.active, None);
    route.update(auto, true, false, false);
    assert_eq!(route.active, None);
    assert!(route.can_return(auto, true));
    route.update(auto, true, true, false);
    assert_eq!(route.active, Some(Source::Sdi));
    route.update(auto, true, true, true);
    assert_eq!(route.active, Some(Source::Sony));
}
#[test]
fn frame_click_is_bound_to_age_and_input_epoch() {
    let dir = Sandbox::new();
    let app = dir.app();
    let old = wait(&app, |v| v.frame.is_some());
    thread::sleep(CONTROL_AGE);
    app.action(Action::Pick(old.clone(), old.people[0].torso))
        .unwrap();
    assert_eq!(app.view().data["armed"], false);
    wait(&app, |v| v.data["can_start"] == true);
    let expired = app.view();
    thread::sleep(PREVIEW_AGE);
    assert!(app.action_from(Action::Start, &expired).is_err());
    assert!(app
        .action(Action::Pick(expired.clone(), expired.people[0].torso))
        .is_err());
    let old = app.view();
    app.action(Action::Mode(InputMode::Sdi)).unwrap();
    assert!(app
        .action(Action::Pick(old.clone(), old.people[0].torso))
        .is_err());
    stopped(&app.view());
}
#[test]
fn wifi_connecting_grace_is_only_for_startup() {
    use autoptz_video::Signal;
    let mut route = Routing::default();
    let t = Instant::now();
    route.update_signal(InputMode::Auto, Signal::Connecting, true, false, t);
    assert_eq!(route.active, None);
    route.update_signal(
        InputMode::Auto,
        Signal::Live,
        true,
        false,
        t + Duration::from_secs(1),
    );
    assert_eq!(route.active, Some(Source::Sony));
    route.update_signal(
        InputMode::Auto,
        Signal::Connecting,
        true,
        false,
        t + Duration::from_secs(2),
    );
    assert_eq!(route.active, Some(Source::Sdi));
    let mut route = Routing::default();
    route.update_signal(
        InputMode::Auto,
        Signal::Connecting,
        true,
        false,
        t + Duration::from_secs(4),
    );
    assert_eq!(route.active, Some(Source::Sdi));
    route.update_signal(
        InputMode::Auto,
        Signal::Live,
        true,
        false,
        t + Duration::from_secs(5),
    );
    assert!(route.can_return(InputMode::Auto, true));
}
#[test]
fn delayed_click_cannot_bridge_a_hidden_presenter() {
    let dir = Sandbox::new();
    let app = dir.app();
    let view = wait(&app, |v| v.people.len() == 2);
    app.action(Action::Scene(Scene::Hidden)).unwrap();
    wait(&app, |v| v.people.len() == 1);
    app.action(Action::Scene(Scene::Still)).unwrap();
    wait(&app, |v| v.people.len() == 2);
    assert!(app
        .action(Action::Pick(view.clone(), view.people[0].torso))
        .is_err());
    stopped(&app.view());
}
#[test]
fn hand_occlusion_appearance_and_crossing_gate_identity() {
    let now = Instant::now();
    let p = speaker();
    let mut tr = Target::new(&p, now).unwrap();
    let mut raised = p.clone();
    raised.bounds[1] = 0.;
    assert_eq!(
        tr.observe(&[raised], now + Duration::from_millis(40)),
        Match::Confirmed(0)
    );
    let mut other = p.clone();
    other.appearance = Some([0.9, 0.32, 0.11]);
    assert_eq!(
        tr.observe(
            std::slice::from_ref(&other),
            now + Duration::from_millis(80)
        ),
        Match::Waiting
    );
    for i in 3..5 {
        assert_eq!(
            tr.observe(
                std::slice::from_ref(&p),
                now + Duration::from_millis(i * 40)
            ),
            Match::Waiting
        );
    }
    assert_eq!(
        tr.observe(std::slice::from_ref(&p), now + Duration::from_millis(200)),
        Match::Confirmed(0)
    );
    assert_eq!(
        tr.observe(
            &[other.clone(), p.clone()],
            now + Duration::from_millis(240)
        ),
        Match::Reselect
    );
    assert!(hit(&[other, p.clone()], p.torso).is_none());
    let mut weak = p;
    weak.head_top = None;
    assert!(Target::new(&weak, now).is_none());
}
#[test]
fn headroom_precedes_zoom_presets_endpoints_and_telephoto_gain() {
    let t = Instant::now();
    let compute = |shot: Shot, z: Option<f32>, p: &Person| {
        let cfg = Settings {
            shot,
            ..Default::default()
        };
        let mut f = Framer::default();
        let mut demand = Demand::default();
        for i in 0..40 {
            demand = f.calculate(p, &cfg, z, 16. / 9., t + Duration::from_millis(40 * i))
        }
        demand
    };
    let mut p = speaker();
    let b = compute(Shot::Bust, Some(0.5), &p);
    let k = compute(Shot::Knee, Some(0.5), &p);
    assert!(b.zoom.unwrap() > 0.5 && k.zoom.unwrap() < 0.5);
    assert!(compute(Shot::Bust, Some(1.), &p).zoom.is_none());
    assert!(compute(Shot::Knee, Some(0.), &p).zoom.is_none());
    p.torso[0] = 0.72;
    p.head_top = Some(0.17);
    let wide = compute(Shot::Bust, Some(0.), &p);
    let tele = compute(Shot::Bust, Some(1.), &p);
    assert!(wide.zoom.is_none() && wide.tilt < 0. && wide.pan > tele.pan && tele.pan > 0.);
    assert!(compute(Shot::Bust, None, &p).zoom.is_none());
}
#[test]
fn cropped_mirrored_input_projects_head_body_and_hit_test_together() {
    let mut p = speaker();
    p.torso[0] = 0.4;
    p.head_top = Some(0.14);
    let view = Viewport {
        x: 0.1,
        y: 0.1,
        w: 0.8,
        h: 0.8,
        mirror: true,
    };
    let q = view.project(&p).unwrap();
    assert!((q.torso[0] - 0.625).abs() < 0.001);
    assert!((q.head_top.unwrap() - 0.05).abs() < 0.001);
    assert!((q.shoulder_y.unwrap() - 0.2125).abs() < 0.00001);
    assert!(hit(std::slice::from_ref(&q), q.torso).is_some());
    for shoulder_y in [None, Some(0.05), Some(0.95)] {
        p.shoulder_y = shoulder_y;
        let q = view.project(&p).unwrap();
        assert_eq!(q.shoulder_y, None);
        assert!(hit(std::slice::from_ref(&q), q.torso).is_some());
    }
}

#[test]
#[ignore = "requires AUTOPTZ_TEST_PERSON_JPEG with one presenter and both shoulders visible"]
fn vision_shoulder_line_reaches_the_operator_view() {
    let dir = Sandbox::new();
    fs::copy(
        std::env::var_os("AUTOPTZ_TEST_PERSON_JPEG").unwrap(),
        dir.0.join("test.jpg"),
    )
    .unwrap();
    let crop = Viewport {
        y: 0.0625,
        h: 0.9375,
        mirror: true,
        ..Viewport::default()
    };
    let cfg = Settings {
        rehearsal: false,
        mode: InputMode::Wifi,
        transport: autoptz::settings::Transport::Peak,
        sony_helper: dir.sony_fixture().to_string_lossy().into_owned(),
        sony_notice_v1_accepted: true,
        wifi_view: crop,
        ..Settings::default()
    };
    cfg.save(&dir.0).unwrap();
    let app = App::open(dir.0.clone(), false).unwrap();
    let view = wait(&app, |v| !v.people.is_empty());
    let frame = view.frame.as_ref().unwrap();
    assert_eq!(frame.source, Source::Sony);
    assert_eq!(frame.people.len(), 1);
    let raw = &frame.people[0];
    let y = raw.shoulder_y.unwrap();
    assert!((0.0..=1.).contains(&y));
    let projected = view.people[0].shoulder_y.unwrap();
    assert!((projected - (y - crop.y) / crop.h).abs() < 0.00001);
    assert_eq!(view.people[0].appearance, raw.appearance);
    println!(
        "Vision shoulder_y={y:.5}, projected={projected:.5}, shirt_y={:.5}",
        raw.torso[1]
    );
}
#[test]
fn telephoto_rehearsal_corrects_headroom_without_reversing_or_zooming() {
    let start = Instant::now();
    let mut sim = Rehearsal::new(start);
    sim.scene(Scene::Telephoto);
    let mut framer = Framer::default();
    let mut demand = Demand::default();
    let cfg = Settings::default();
    for i in 0..150 {
        let now = start + Duration::from_millis(50 * i);
        sim.tick(now, demand, cfg.mode);
        let frame = sim.snapshot(Source::Sony, cfg.mode).frame.unwrap();
        let head = frame.people[0].head_top.unwrap();
        demand = framer.calculate(&frame.people[0], &cfg, Some(sim.zoom), 16. / 9., now);
        assert_eq!(sim.zoom, 0.85);
        assert!(demand.zoom.is_none() && demand.tilt >= 0.);
        if i == 0 {
            assert!((head - 0.058).abs() < 0.00001);
            assert!(demand.tilt >= 0.1);
        }
        if i >= 145 {
            assert!((head - cfg.headroom).abs() <= 0.0035);
            assert_eq!(demand.tilt, 0.);
        }
    }
    let mut p = speaker();
    for (i, head) in [0.074, 0.086, 0.073, 0.087].into_iter().enumerate() {
        p.head_top = Some(head);
        let now = start + Duration::from_secs(8) + Duration::from_millis(50 * i as u64);
        assert_eq!(
            framer.calculate(&p, &cfg, Some(0.85), 16. / 9., now).tilt,
            0.
        );
    }
}
#[test]
fn rehearsal_zoom_moves_visible_head_about_the_optical_center() {
    let now = Instant::now();
    let mut sim = Rehearsal::new(now);
    let torso_and_head = |sim: &Rehearsal| {
        let frame = sim.snapshot(Source::Sony, InputMode::Auto).frame.unwrap();
        let p = &frame.people[0];
        (p.torso[0], p.head_top.unwrap(), p.shoulders.unwrap())
    };
    sim.tick(now, Demand::default(), InputMode::Auto);
    let (x, y, width) = torso_and_head(&sim);
    sim.tick(
        now + Duration::from_millis(50),
        Demand {
            zoom: Some(0.7),
            ..Demand::default()
        },
        InputMode::Auto,
    );
    let (xx, yy, ww) = torso_and_head(&sim);
    assert!(yy < y && ww > width);
    for (before, after) in [(x, xx), (y, yy)] {
        assert!(((after - 0.5) / (before - 0.5) - ww / width).abs() < 0.00001);
    }
}
#[test]
fn delayed_telephoto_converges_in_both_directions_after_quantization() {
    for scene in [Scene::Telephoto, Scene::Telephoto150, Scene::Telephoto300] {
        for goal in [0.03, 0.08, 0.17] {
            let start = Instant::now();
            let mut sim = Rehearsal::new(start);
            sim.scene(scene);
            let mut framer = Framer::default();
            let cfg = Settings {
                headroom: goal,
                auto_zoom: false,
                ..Settings::default()
            };
            let mut demand = Demand::default();
            let sign = (goal - 0.058).signum();
            let mut last_motion = 0;
            let mut end_head = 0.;
            for i in 0..500 {
                let now = start + Duration::from_millis(i * 50);
                sim.tick(now, demand, cfg.mode);
                let f = sim.snapshot(Source::Sony, cfg.mode).frame.unwrap();
                end_head = f.people[0].head_top.unwrap();
                demand = framer.calculate(&f.people[0], &cfg, Some(sim.zoom), 16. / 9., now);
                assert!(
                    demand.tilt * sign >= 0.,
                    "{scene:?} goal={goal}, head={end_head}, step {i} reversed"
                );
                if demand.tilt != 0. {
                    last_motion = i;
                }
                if i >= 300 {
                    assert!(
                        (end_head - goal).abs() <= 0.005 && demand.tilt == 0.,
                        "{scene:?} {goal} {end_head}"
                    );
                }
            }
            assert!(last_motion > 0);
            println!(
                "{scene:?} goal={:.1}% final={:.2}% last_tilt_s={:.2} stable_samples=200 reverse=0",
                goal * 100.,
                end_head * 100.,
                last_motion as f32 * 0.05
            );
        }
    }
}
#[test]
fn calibrated_350mm_servo_tolerates_pre_capture_delay_and_frame_age() {
    use autoptz::settings::Lens;
    let mut cfg = Settings {
        rehearsal: false,
        auto_zoom: false,
        ..Default::default()
    };
    cfg.lenses[0] = Lens {
        calibrated: true,
        positions: [100, 700, 2000],
        fov: [18.9, 6.35, 3.81],
    };
    let start = Instant::now();
    let mut framer = Framer::default();
    let mut observed = vec![0.058f32; 9];
    let mut actual = 0.058;
    let mut p = speaker();
    let mut last = 0.;
    // 50ms cadence, 300ms of unobservable video delay + 100ms inference.
    for i in 0..420 {
        actual += (last * 0.05f32).to_radians().tan() * 350. / (23.3 * 9. / 16.);
        observed.push(actual);
        p.head_top = Some(observed[observed.len() - 9]);
        let capture = start + Duration::from_millis(i * 50);
        let demand = framer.calculate_in_view(
            &p,
            &cfg,
            Some(1.),
            (16. / 9., 1.),
            capture,
            capture + Duration::from_millis(100),
        );
        last = demand.tilt;
        assert!(last >= 0.);
        if i >= 220 {
            assert!((actual - 0.08).abs() <= 0.005 && last == 0.);
        }
    }
}
#[test]
fn only_framing_preferences_and_unchanged_saves_preserve_armed_target() {
    let dir = Sandbox::new();
    let app = dir.app();
    app.action(Action::HeadroomMode(HeadroomMode::Fixed))
        .unwrap();
    select_and_start(&app);
    let epoch = app.view().epoch;
    app.action(Action::Headroom(0.145)).unwrap();
    app.action(Action::Shot(Shot::Knee)).unwrap();
    let cfg: Settings = serde_json::from_value(app.view().data["settings"].clone()).unwrap();
    assert_eq!(Settings::load(&dir.0).unwrap(), cfg);
    app.action(Action::Settings(Box::new(cfg.clone()))).unwrap();
    let view = app.view();
    assert_eq!(view.epoch, epoch);
    assert!(view.data["armed"] == true && view.data["head"].is_number());
    assert!(app.action(Action::Headroom(0.26)).is_err());
    assert_eq!(app.view().epoch, epoch);
    let mut device = cfg;
    device.aux_camera = "CAM 3".into();
    app.action(Action::Settings(Box::new(device))).unwrap();
    stopped(&app.view());
    drop(app);
    let app = dir.app();
    let view = wait(&app, |v| v.frame.is_some());
    stopped(&view);
    assert!(view.data["head"].is_null());
    assert_eq!(view.data["settings"]["shot"], "Knee");
    assert_eq!(Settings::load(&dir.0).unwrap().headroom, 0.145);
}
#[test]
fn settings_and_three_modes_survive_restart_without_target_or_drive() {
    let dir = Sandbox::new();
    for m in [InputMode::Wifi, InputMode::Auto, InputMode::Sdi] {
        let app = dir.app();
        app.action(Action::Mode(m)).unwrap();
        app.action(Action::Shot(Shot::Knee)).unwrap();
        select_and_start(&app);
        drop(app);
        let app = dir.app();
        let v = wait(&app, |v| v.frame.is_some());
        stopped(&v);
        assert_eq!(v.data["settings"]["mode"], serde_json::to_value(m).unwrap());
        assert_eq!(v.data["settings"]["shot"], "Knee");
    }
}

#[test]
fn manual_steps_before_and_after_pick_capture_once_and_release_on_stop() {
    let dir = Sandbox::new();
    let app = dir.app();
    app.action(Action::Scene(Scene::Telephoto300)).unwrap();
    let first = wait(&app, |v| v.data["can_jog"] == true);
    assert_eq!(first.data["settings"]["headroom_mode"], "Current");
    assert!(first.data["goal"].is_null());
    let initial = first.people[0].head_top.unwrap();
    app.action_from(Action::Jog(Tilt::Up), &first).unwrap();
    assert!(app.action_from(Action::Jog(Tilt::Up), &first).is_err());
    let moved = wait(&app, |v| {
        v.data["can_jog"] == true && v.data["jogging"] == false
    });
    assert!(moved.people[0].head_top.unwrap() > initial);
    let xy = moved.people[0].torso;
    app.action(Action::Pick(moved, xy)).unwrap();
    let selected = wait(&app, |v| v.data["can_start"] == true);
    app.action(Action::Jog(Tilt::Down)).unwrap();
    assert_eq!(app.view().data["reason"], "수동 구도 조절 중");
    assert!(app.action(Action::Start).is_err());
    let settling = wait(&app, |v| {
        v.data["reason"] == "수동 조작 정지 · 화면 안정 대기"
    });
    assert_eq!(settling.data["target"], true);
    assert_eq!(settling.data["can_start"], false);
    let settled = wait(&app, |v| v.data["can_start"] == true);
    assert!(settled.people[0].head_top < selected.people[0].head_top);
    assert!(app.action_from(Action::Start, &selected).is_err());
    app.action(Action::Start).unwrap();
    let goal = app.view().data["goal"].clone();
    assert_eq!(settled.data["head"], goal);
    assert!(app.action(Action::Jog(Tilt::Up)).is_err());
    assert!(app.action(Action::Start).is_err());
    assert!(app.action(Action::Headroom(0.08)).is_err());
    let initial_zoom = settled.data["zoom"].as_f64().unwrap();
    let initial_size = settled.data["size"].as_f64().unwrap();
    app.action(Action::Shot(Shot::Knee)).unwrap();
    let correcting = wait(&app, |v| {
        v.data["zoom"].as_f64().is_some_and(|z| z < initial_zoom)
            && v.data["size"].as_f64().is_some_and(|s| s < initial_size)
            && v.data["tilt"].as_f64().is_some_and(|t| t < 0.)
    });
    assert_eq!(correcting.data["goal"], goal);
    app.action(Action::Scene(Scene::Hidden)).unwrap();
    let hidden = wait(&app, |v| v.data["armed"] == false);
    assert_eq!(hidden.data["goal"], goal);
    assert!(hidden.data["head"].is_null());
    assert!(app.action(Action::Jog(Tilt::Down)).is_err());
    app.action(Action::Scene(Scene::Still)).unwrap();
    assert_eq!(wait(&app, |v| v.data["armed"] == true).data["goal"], goal);
    app.action(Action::Shot(Shot::Current)).unwrap();
    assert_eq!(app.view().data["size_goal"], settled.data["size"]);
    app.action(Action::Shot(Shot::Knee)).unwrap();
    app.action(Action::Manual).unwrap();
    assert!(app.view().data["goal"].is_null());
    drop(app);
    let app = dir.app();
    let reopened = wait(&app, |v| v.frame.is_some());
    stopped(&reopened);
    assert!(reopened.data["goal"].is_null());
    assert_eq!(reopened.data["settings"]["shot"], "Knee");
}

#[test]
fn operator_recovers_an_offscreen_presenter_then_captures_the_selected_composition() {
    let dir = Sandbox::new();
    let app = dir.app();
    app.action(Action::Scene(Scene::Offscreen)).unwrap();
    wait(&app, |v| v.people.is_empty() && v.data["can_jog"] == true);
    for dir in [Jog::Left, Jog::Up, Jog::Down, Jog::ZoomIn, Jog::ZoomOut] {
        let before = wait(&app, |v| {
            v.data["can_jog"] == true && v.data["can_zoom"] == true
        });
        let coord = |v: &View| match dir {
            Jog::Left => v.data["figures"][0]["x"].as_f64().unwrap(),
            Jog::Up | Jog::Down => v.data["figures"][0]["head"].as_f64().unwrap(),
            _ => v.data["zoom"].as_f64().unwrap(),
        };
        let value = coord(&before);
        app.action(Action::Jog(dir)).unwrap();
        for _ in 0..3 {
            thread::sleep(Duration::from_millis(40));
            app.action(Action::Renew(dir)).unwrap();
        }
        app.action(Action::EndManual).unwrap();
        let sign = if matches!(dir, Jog::Down | Jog::ZoomOut) {
            -1.
        } else {
            1.
        };
        let after = app.view();
        assert!((coord(&after) - value) * sign > 0.);
        assert!(after.data["target"] == false && after.data["jogging"] == false);
        assert!(app.action(Action::Renew(dir)).is_err());
    }
    wait(&app, |v| v.data["can_jog"] == true);
    app.action(Action::Jog(Jog::Right)).unwrap();
    let deadline = Instant::now() + Duration::from_secs(8);
    while !app
        .view()
        .people
        .iter()
        .any(|p| p.appearance.is_some() && p.torso[0] < 0.85)
    {
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(40));
        app.action(Action::Renew(Jog::Right)).unwrap();
    }
    app.action(Action::EndManual).unwrap();
    app.action(Action::HeadroomMode(HeadroomMode::Fixed))
        .unwrap();
    select_and_start(&app);
    let current = app.view();
    assert_eq!(current.data["size_goal"], current.data["size"]);
    assert_eq!(current.data["goal"], current.data["head"]);
    assert_ne!(current.data["goal"], current.data["settings"]["headroom"]);
    for shot in [
        Shot::Full,
        Shot::Knee,
        Shot::Waist,
        Shot::Bust,
        Shot::Current,
    ] {
        app.action(Action::Shot(shot)).unwrap();
        let view = app.view();
        assert!(view.data["target"] == true && view.data["armed"] == true);
        if shot == Shot::Current {
            assert_eq!(view.data["size_goal"], current.data["size_goal"]);
            assert_eq!(view.data["goal"], current.data["goal"]);
        } else {
            assert_eq!(view.data["goal"], view.data["settings"]["headroom"]);
        }
    }
    app.action(Action::Stop).unwrap();
    assert!(app.view().data["size_goal"].is_null());
}

#[test]
fn fixed_headroom_can_start_while_current_is_still_measuring() {
    let dir = Sandbox::new();
    let app = dir.app();
    app.action(Action::Shot(Shot::Knee)).unwrap();
    let frame = wait(&app, |v| !v.people.is_empty());
    let xy = frame.people[0].torso;
    app.action(Action::Pick(frame, xy)).unwrap();
    let measuring = wait(&app, |v| {
        v.data["reason"]
            .as_str()
            .is_some_and(|s| s.contains("현재 구도 측정 중"))
    });
    assert_eq!(measuring.data["can_start"], false);
    app.action(Action::HeadroomMode(HeadroomMode::Fixed))
        .unwrap();
    assert_eq!(app.view().data["can_start"], true);
    app.action(Action::Start).unwrap();
    assert_eq!(app.view().data["tracking"], true);
}

#[test]
fn stale_display_and_pre_interrupt_jogs_never_run_on_the_new_epoch() {
    let dir = Sandbox::new();
    let app = dir.app();
    let old = wait(&app, |v| v.data["can_jog"] == true);
    thread::sleep(CONTROL_AGE);
    assert!(app.action_from(Action::Jog(Tilt::Up), &old).is_err());
    for interrupt in [
        Action::EndManual,
        Action::Stop,
        Action::Sleep,
        Action::Fault("link".into()),
        Action::Fault("wifi".into()),
    ] {
        let before = wait(&app, |v| v.data["can_jog"] == true);
        app.action(Action::Jog(Tilt::Down)).unwrap();
        let pressed = app.view();
        assert_eq!(pressed.data["jogging"], true);
        app.action(interrupt).unwrap();
        wait(&app, |v| v.data["jogging"] == false);
        assert!(app.action_from(Action::Jog(Tilt::Down), &before).is_err());
        assert!(app.action_from(Action::Jog(Tilt::Down), &pressed).is_err());
        app.action(Action::Wake).unwrap();
        app.action(Action::Reconnect).unwrap();
        let ready = wait(&app, |v| v.data["can_jog"] == true);
        stopped(&ready);
        assert!(!ready.data["jogging"].as_bool().unwrap());
    }
}

#[test]
fn migrate_fixed_percentage_and_capture_unclamped_projected_head() {
    let dir = Sandbox::new();
    fs::write(
        dir.0.join("settings.json"),
        br#"{"shot":"Knee","headroom":0.175}"#,
    )
    .unwrap();
    let app = dir.app();
    select_and_start(&app);
    assert_eq!(app.view().data["settings"]["headroom_mode"], "Fixed");
    assert!((app.view().data["goal"].as_f64().unwrap() - 0.175).abs() < 0.00001);
    app.action(Action::Stop).unwrap();
    let mut cfg = Settings::load(&dir.0).unwrap();
    cfg.headroom_mode = HeadroomMode::Current;
    cfg.wifi_view = Viewport {
        y: 0.1375,
        h: 0.85,
        ..Default::default()
    };
    app.action(Action::Settings(Box::new(cfg))).unwrap();
    let frame = wait(&app, |v| !v.people.is_empty());
    let xy = frame.people[0].torso;
    app.action(Action::Pick(frame, xy)).unwrap();
    let ready = wait(&app, |v| v.data["can_start"] == true);
    assert!(ready.data["reason"].as_str().unwrap().contains("1% 미만"));
    app.action(Action::Start).unwrap();
    let head = app.view().data["goal"].as_f64().unwrap();
    assert!((head - (0.14 - 0.1375) / 0.85).abs() < 0.00001);
    assert_eq!(Settings::load(&dir.0).unwrap().headroom, 0.175);
    app.action(Action::Fault("wifi".into())).unwrap();
    let aux = wait(&app, |v| v.data["active"] == "AUX SDI");
    stopped(&aux);
    assert!(aux.data["goal"].is_null());
    assert!(app.action(Action::Start).is_err());
    let mut cfg = Settings::load(&dir.0).unwrap();
    cfg.mode = InputMode::Wifi;
    cfg.wifi_view.y = 0.18;
    cfg.wifi_view.h = 0.8;
    app.action(Action::Settings(Box::new(cfg))).unwrap();
    let clipped = wait(&app, |v| !v.people.is_empty());
    assert!(clipped.people[0].head_top.is_none());
    let xy = clipped.people[0].torso;
    assert!(app.action(Action::Pick(clipped, xy)).is_err());
    assert!(app.action(Action::Start).is_err());
    assert!(app.view().data["goal"].is_null());
}
#[test]
fn backend_frame_progresses_without_a_window_and_manual_stop_sleep_link_require_new_start() {
    let dir = Sandbox::new();
    let app = dir.app();
    for a in [
        Action::Stop,
        Action::Manual,
        Action::Sleep,
        Action::Fault("link".into()),
    ] {
        select_and_start(&app);
        let old = app.view().data["seq"].as_u64().unwrap();
        thread::sleep(Duration::from_millis(110));
        assert!(app.view().data["seq"].as_u64().unwrap() > old);
        app.action(a).unwrap();
        stopped(&app.view());
        assert!(app.action(Action::Start).is_err());
        app.action(Action::Wake).unwrap();
        app.action(Action::Reconnect).unwrap();
        stopped(&app.view());
    }
}
#[test]
fn fallback_while_moving_discards_selection_and_needs_fresh_click() {
    let dir = Sandbox::new();
    let app = dir.app();
    select_and_start(&app);
    app.action(Action::Fault("wifi".into())).unwrap();
    let aux = wait(&app, |v| v.data["active"] == "AUX SDI");
    stopped(&aux);
    app.action(Action::Fault("wifi".into())).unwrap();
    wait(&app, |v| v.data["return_wifi"] == true);
    select_and_start(&app);
    app.action(Action::ReturnWifi).unwrap();
    let wifi = wait(&app, |v| v.data["active"] == "Wi-Fi");
    stopped(&wifi);
}
#[test]
fn invisible_presenter_stops_then_expires_without_selecting_remaining_person() {
    let dir = Sandbox::new();
    let app = dir.app();
    select_and_start(&app);
    app.action(Action::Scene(Scene::Hidden)).unwrap();
    let hidden = wait(&app, |v| v.data["armed"] == false);
    assert!(hidden.data["head"].is_null());
    assert_eq!(hidden.data["tilt"], 0.);
    wait(&app, |v| {
        v.data["reason"]
            .as_str()
            .is_some_and(|s| s.contains("동일인"))
    });
    app.action(Action::Scene(Scene::Still)).unwrap();
    stopped(&wait(&app, |v| v.people.len() == 2));
}
#[test]
fn real_sdi_only_restart_never_invokes_sony_and_never_substitutes_simulation() {
    let dir = Sandbox::new();
    let helper = dir.0.join("sony-probe");
    let marker = dir.0.join("called");
    fs::write(
        &helper,
        format!("#!/bin/sh\ntouch '{}'\n", marker.display()),
    )
    .unwrap();
    fs::set_permissions(&helper, fs::Permissions::from_mode(0o700)).unwrap();
    let cfg = Settings {
        rehearsal: false,
        mode: InputMode::Sdi,
        sony_helper: helper.to_str().unwrap().into(),
        ..Default::default()
    };
    for accepted in [false, true] {
        Settings {
            sony_notice_v1_accepted: accepted,
            ..cfg.clone()
        }
        .save(&dir.0)
        .unwrap();
        let app = App::open(dir.0.clone(), false).unwrap();
        let v = wait(&app, |v| {
            v.data["sdi"]
                .as_str()
                .is_some_and(|s| s.contains("캡처 장치를 찾아 선택"))
        });
        assert_eq!(v.data["wifi"], "꺼짐");
        assert!(v.frame.is_none() && v.data["figures"].is_null());
        stopped(&v);
        thread::sleep(Duration::from_millis(1080));
        assert!(app.action(Action::Start).is_err());
    }
    assert!(!marker.exists());
}
#[test]
fn invalid_lens_profile_never_replaces_saved_settings() {
    let dir = Sandbox::new();
    let mut cfg = Settings::default();
    cfg.save(&dir.0).unwrap();
    cfg.lenses[0].calibrated = true;
    assert!(cfg.save(&dir.0).is_err());
    assert!(Settings::load(&dir.0).unwrap().calibration().is_none());
}
#[test]
fn invalid_settings_are_preserved_before_the_first_slider_save() {
    let dir = Sandbox::new();
    let original = b"{ broken lens calibration";
    fs::write(dir.0.join("settings.json"), original).unwrap();
    let app = dir.app();
    let v = wait(&app, |v| v.frame.is_some());
    stopped(&v);
    assert!(v.data["settings_warning"]
        .as_str()
        .unwrap()
        .contains("settings.invalid-"));
    app.action(Action::HeadroomMode(HeadroomMode::Fixed))
        .unwrap();
    app.action(Action::Headroom(0.125)).unwrap();
    let backup = fs::read_dir(&dir.0)
        .unwrap()
        .flatten()
        .find(|e| {
            e.file_name()
                .to_string_lossy()
                .starts_with("settings.invalid-")
        })
        .unwrap();
    assert_eq!(fs::read(backup.path()).unwrap(), original);
    assert_eq!(Settings::load(&dir.0).unwrap().headroom, 0.125);
}

#[test]
fn motor_timeout_holds_only_zoom_and_requires_stopped_operator_confirmation() {
    let dir = Sandbox::new();
    let app = dir.app();
    select_and_start(&app);
    app.action(Action::Fault("zoom".into())).unwrap();
    let v = app.view();
    assert_eq!(v.data["armed"], true);
    assert_eq!(v.data["zoom_hold"], true);
    assert!(v.data["zoom_state"]
        .as_str()
        .unwrap()
        .contains("도달 시간 초과"));
    assert!(app.action(Action::VerifyZoom).is_err());
    app.action(Action::Stop).unwrap();
    assert_eq!(app.view().data["zoom_hold"], true);
    app.action(Action::VerifyZoom).unwrap();
    assert_eq!(app.view().data["zoom_hold"], false);
    stopped(&app.view());
}

#[test]
fn inconsistent_observed_scale_suspends_zoom_after_three_confirming_frames() {
    use autoptz::tracking::ZoomCheck;
    let mut check = ZoomCheck::default();
    let p = speaker();
    assert!(!check.inconsistent(&p, 18., true));
    assert!(!check.inconsistent(&p, 15., true));
    assert!(!check.inconsistent(&p, 15., true));
    assert!(check.inconsistent(&p, 15., true));
    let mut check = ZoomCheck::default();
    let mut closer = p.clone();
    closer.shoulders = Some(0.30);
    closer.torso_height = Some(0.39);
    let head = closer.head_top.unwrap();
    let shoulder_y = head + (p.shoulder_y.unwrap() - head) * 1.2;
    closer.shoulder_y = Some(shoulder_y);
    closer.torso[1] = shoulder_y + closer.torso_height.unwrap() / 2.;
    assert!(!check.inconsistent(&p, 18., true));
    for _ in 0..4 {
        assert!(!check.inconsistent(&closer, 15., true))
    }
}

#[test]
fn unavailable_wifi_shows_installer_guidance_without_masking_wired_or_rehearsal_input() {
    let dir = Sandbox::new();
    let helper = dir.0.join("restored-helper");
    let cfg = Settings {
        rehearsal: false,
        mode: InputMode::Auto,
        sony_helper: helper.to_string_lossy().into_owned(),
        ..Default::default()
    };
    cfg.save(&dir.0).unwrap();
    let missing = autoptz_video::sony_connection_support(&cfg.video()).unwrap_err();
    let app = App::open(dir.0.clone(), false).unwrap();
    let view = wait(&app, |v| {
        v.data["wifi"] == missing
            && v.data["sdi"]
                .as_str()
                .is_some_and(|s| s.contains("캡처 장치를 찾아 선택"))
    });
    assert_eq!(view.data["sony_support_error"], missing);
    assert_eq!(view.data["settings"]["sony_notice_v1_accepted"], false);
    app.action(Action::Mode(InputMode::Sdi)).unwrap();
    assert_eq!(app.view().data["wifi"], "꺼짐");
    app.action(Action::Environment(true)).unwrap();
    app.action(Action::Mode(InputMode::Auto)).unwrap();
    wait(&app, |v| {
        v.data["wifi"] == "수신 중" && v.data["active"] == "Wi-Fi"
    });
    app.action(Action::Environment(false)).unwrap();
    wait(&app, |v| v.data["wifi"] == missing);

    fs::copy(dir.sony_fixture(), &helper).unwrap();
    app.action(Action::RestartVideo).unwrap();
    let view = wait(&app, |v| {
        v.data["wifi"].as_str().is_some_and(|s| s.contains("동의"))
    });
    assert!(view.data["sony_support_error"].is_null() && !dir.0.join("attempts").exists());
    assert_eq!(Settings::load(&dir.0).unwrap().sony_helper, cfg.sony_helper);
}

#[test]
fn sheet_edits_preserve_a_newly_discovered_mac_and_allow_an_explicit_clear() {
    let dir = Sandbox::new();
    let helper = dir.sony_fixture();
    fs::write(dir.0.join("test.jpg"), b"invalid test frame").unwrap();
    let cfg = Settings {
        rehearsal: false,
        mode: InputMode::Wifi,
        sony_helper: helper.to_string_lossy().into_owned(),
        ..Default::default()
    };
    // The previous release had a helper path but no Sony notice field.
    let mut legacy = serde_json::json!(cfg);
    legacy
        .as_object_mut()
        .unwrap()
        .remove("sony_notice_v1_accepted");
    fs::write(dir.0.join("settings.json"), legacy.to_string()).unwrap();
    let app = App::open(dir.0.clone(), false).unwrap();
    let patch = |data: serde_json::Value| Action::SettingsPatch(data.as_object().unwrap().clone());
    for mode in [InputMode::Wifi, InputMode::Auto] {
        app.action(Action::Mode(mode)).unwrap();
        app.action(Action::RestartVideo).unwrap();
        let v = wait(&app, |v| {
            v.data["wifi"].as_str().is_some_and(|s| s.contains("동의"))
        });
        assert!(v.data["challenge"].is_null() && v.data["sony_device"].is_null());
        assert!(!dir.0.join("attempts").exists());
    }
    app.action(patch(serde_json::json!({"sony_notice_v1_accepted":true})))
        .unwrap();
    wait(&app, |v| v.data["sony_device"] == "0123456789ab");
    assert_eq!(Settings::load(&dir.0).unwrap().sony_helper, cfg.sony_helper);
    drop(app);
    let app = App::open(dir.0.clone(), false).unwrap();
    wait(&app, |v| v.data["sony_device"] == "0123456789ab");
    app.action(patch(serde_json::json!({"headroom":0.12})))
        .unwrap();
    assert_eq!(Settings::load(&dir.0).unwrap().sony_id, "0123456789ab");
    app.action(patch(serde_json::json!({"mode":"Sdi","sony_id":""})))
        .unwrap();
    assert!(Settings::load(&dir.0).unwrap().sony_id.is_empty());
}
#[test]
fn sony_challenge_authentication_pins_camera_and_keeps_fixture_secret_out_of_settings_and_log() {
    use autoptz_video::{SonyAuth, SonyChallenge};
    let dir = Sandbox::new();
    let helper = dir.0.join("camera-fixture");
    // This local SDK-helper fixture has no network or camera. Its stdin is the private socket.
    fs::write(
        &helper,
        r#"#!/usr/bin/python3
import socket, struct
s = socket.socket(fileno=0)
def packet(kind, body):
    s.sendall(kind + struct.pack(">I", len(body)) + body)
packet(b"V", b"autoptz-video/2")
record = bytearray()
while len(record) < 641:
    part = s.recv(641-len(record))
    if not part: raise SystemExit()
    record.extend(part)
if record[0] == 0:
    packet(b"C", b"020000000011\nQUJDRA==\nOperator verification required")
else:
    packet(b"I", b"020000000011")
    try:
        while s.recv(1):
            packet(b"N", b"")
    finally:
        import time
        time.sleep(0.40)
"#,
    )
    .unwrap();
    fs::set_permissions(&helper, fs::Permissions::from_mode(0o700)).unwrap();
    let peer = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    let cfg = Settings {
        rehearsal: false,
        mode: InputMode::Wifi,
        sony_helper: helper.to_string_lossy().into_owned(),
        sony_notice_v1_accepted: true,
        local: "127.0.0.1:0".into(),
        transport: autoptz::settings::Transport::Peak,
        gateway: peer.local_addr().unwrap().to_string(),
        ..Default::default()
    };
    cfg.save(&dir.0).unwrap();
    let app = App::open(dir.0.clone(), false).unwrap();
    let v = wait(&app, |v| v.data["challenge"].is_object());
    assert_eq!(v.data["challenge"]["mac"], "020000000011");
    let secret = "synthetic-test-only-password";
    let auth = || SonyAuth::new("synthetic".into(), secret.into(), "QUJDRA==".into()).unwrap();
    let challenge = SonyChallenge {
        mac: "020000000011".into(),
        fingerprint: "QUJDRA==".into(),
    };
    let mut changed = challenge.clone();
    changed.mac = "020000000099".into();
    assert!(app.action(Action::Authenticate(changed, auth())).is_err());
    app.action(Action::Authenticate(challenge, auth())).unwrap();
    let v = wait(&app, |v| v.data["sony_device"] == "020000000011");
    stopped(&v);
    assert!(v.data["sdi_device"].is_null());
    assert_eq!(Settings::load(&dir.0).unwrap().sony_id, "020000000011");
    // Sheet opened with a blank camera ID and saved unchanged after pinning.
    app.action(Action::SettingsPatch(Default::default()))
        .unwrap();
    assert_eq!(Settings::load(&dir.0).unwrap().sony_id, "020000000011");
    app.action(Action::Reconnect).unwrap();
    let t = Instant::now();
    app.action(Action::RestartVideo).unwrap();
    assert!(t.elapsed() >= Duration::from_millis(350));
    assert_eq!(app.view().data["link"], "응답 대기");
    wait(&app, |v| v.data["challenge"].is_object());
    drop(app);
    for name in ["settings.json", "operation.jsonl"] {
        assert!(!fs::read_to_string(dir.0.join(name))
            .unwrap()
            .contains(secret));
    }
}

#[test]
fn real_gateway_path_probes_loopback_and_requires_operator_after_feedback_timeout() {
    use std::net::UdpSocket;
    let dir = Sandbox::new();
    let peer = UdpSocket::bind("127.0.0.1:0").unwrap();
    peer.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    let cfg = Settings {
        rehearsal: false,
        mode: InputMode::Sdi,
        local: "127.0.0.1:0".into(),
        transport: autoptz::settings::Transport::Peak,
        gateway: peer.local_addr().unwrap().to_string(),
        ..Default::default()
    };
    cfg.save(&dir.0).unwrap();
    // A field profile written by the previous app has endpoints but no transport key.
    let path = dir.0.join("settings.json");
    let mut legacy = serde_json::to_value(&cfg).unwrap();
    legacy.as_object_mut().unwrap().remove("transport");
    fs::write(&path, serde_json::to_vec(&legacy).unwrap()).unwrap();
    let app = App::open(dir.0.clone(), false).unwrap();
    let mut buf = [0; 2048];
    let (n, from) = peer.recv_from(&mut buf).unwrap();
    assert!(n > 0 && from.ip().is_loopback());
    assert_eq!(app.view().data["settings"]["transport"], "Peak");
    stopped(&wait(&app, |v| {
        v.data["reason"]
            .as_str()
            .is_some_and(|s| s.contains("제어선 단절"))
    }));
    app.action(Action::Reconnect).unwrap();
    stopped(&app.view());
    assert!(app.action(Action::Start).is_err());
}

#[test]
fn operator_manual_peak_sends_rates_motor_positions_and_zero_release() {
    use autoptz::settings::{Lens, Transport};
    use std::{net::UdpSocket, process::Command, sync::mpsc};
    let dir = Sandbox::new();
    let helper = dir.sony_fixture();
    let mut ppm = b"P6\n160 120\n255\n".to_vec();
    ppm.resize(ppm.len() + 160 * 120 * 3, 128);
    fs::write(dir.0.join("input.ppm"), ppm).unwrap();
    assert!(Command::new("/usr/bin/sips")
        .current_dir(&dir.0)
        .args(["-s", "format", "jpeg", "input.ppm", "--out", "test.jpg"])
        .output()
        .unwrap()
        .status
        .success());
    let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
    socket
        .set_read_timeout(Some(Duration::from_millis(400)))
        .unwrap();
    let mut cfg = Settings {
        rehearsal: false,
        transport: Transport::Peak,
        mode: InputMode::Wifi,
        local: "127.0.0.1:0".into(),
        gateway: socket.local_addr().unwrap().to_string(),
        sony_helper: helper.to_string_lossy().into_owned(),
        sony_notice_v1_accepted: true,
        ..Settings::default()
    };
    cfg.lenses[0] = Lens {
        calibrated: true,
        positions: [500, 1500, 2500],
        fov: [18., 10., 4.],
    };
    cfg.save(&dir.0).unwrap();
    let (tx, rx) = mpsc::channel();
    let peer = thread::spawn(move || {
        let mut decoder = protocol::Decoder::default();
        let mut buf = [0; 2048];
        let mut position = 1500u16;
        while let Ok((n, host)) = socket.recv_from(&mut buf) {
            let mut reply = vec![];
            peak::decode(&buf[..n], peak::TX, &mut decoder, |p| {
                let payload = &p[14..p.len() - 4];
                if p[3] == protocol::QUERY {
                    let data = match p[13] {
                        protocol::ANGLE => vec![0, 1, 0, 0, 0, 0, 0, 0],
                        protocol::FOCUS => {
                            let mut data = vec![0, 0x15, 0, 3];
                            data.extend(u32::from(position).to_le_bytes());
                            data
                        }
                        _ => return,
                    };
                    let seq = u16::from_le_bytes([p[8], p[9]]);
                    peak::records(
                        peak::RX,
                        &protocol::packet(seq, protocol::REPLY, p[13], &data),
                        &mut reply,
                    );
                } else {
                    if let (protocol::FOCUS, [1, 0, 2, lo, hi]) = (p[13], payload) {
                        position = u16::from_le_bytes([*lo, *hi]);
                    }
                    let _ = tx.send((p[13], payload.to_vec()));
                }
            });
            if !reply.is_empty() {
                socket.send_to(&reply, host).unwrap();
            }
        }
    });
    let app = App::open(dir.0.clone(), false).unwrap();
    for (direction, pan, tilt) in [
        (Jog::Left, -6, 0),
        (Jog::Right, 6, 0),
        (Jog::Up, 0, 6),
        (Jog::Down, 0, -6),
        (Jog::ZoomIn, 0, 0),
        (Jog::ZoomOut, 0, 0),
    ] {
        let v = wait(&app, |v| {
            v.data["can_zoom"] == true && v.data["can_jog"] == true
        });
        assert!(v.people.is_empty() && v.data["target"] == false);
        let before = v.data["motor"].as_u64().unwrap() as u16;
        app.action_from(Action::Jog(direction), &v).unwrap();
        thread::sleep(Duration::from_millis(40));
        app.action(Action::Renew(direction)).unwrap();
        if direction == Jog::Right {
            wait(&app, |v| v.data["jogging"] == false);
        } else {
            app.action(Action::EndManual).unwrap();
        }
        let mut speeds = Vec::new();
        let mut positions = Vec::new();
        loop {
            let (cmd, payload) = rx.recv_timeout(Duration::from_secs(1)).unwrap();
            if cmd == protocol::SPEED {
                speeds.push(payload);
                if speeds.last().unwrap() == &protocol::speed(0, 0, false) {
                    break;
                }
            } else if let (protocol::FOCUS, [1, 0, 2, lo, hi]) = (cmd, payload.as_slice()) {
                positions.push(u16::from_le_bytes([*lo, *hi]));
            }
        }
        assert_eq!(speeds[0], protocol::speed(pan, tilt, true));
        assert_eq!(speeds[1], protocol::speed(pan, tilt, true));
        assert!(
            speeds.len() >= 4
                && speeds.ends_with(&[
                    protocol::speed(0, 0, true).to_vec(),
                    protocol::speed(0, 0, false).to_vec()
                ])
        );
        match direction {
            Jog::ZoomIn | Jog::ZoomOut => {
                assert!(!positions.is_empty());
                assert!(positions.iter().all(|&p| if direction == Jog::ZoomIn {
                    p > before
                } else {
                    p < before
                }));
                let last = *positions.last().unwrap();
                wait(&app, |v| v.data["motor"] == u64::from(last));
            }
            _ => assert!(positions.is_empty()),
        }
    }
    drop(app);
    peer.join().unwrap();
}
