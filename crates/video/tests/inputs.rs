use autoptz_video::{
    detect, list_sdi, sony_connection_support, Config, Image, Inputs, Mode, Signal, Snapshot,
    SonyAuth, Source,
};
use std::{
    env, fs,
    os::unix::fs::PermissionsExt,
    path::PathBuf,
    process::Command,
    sync::atomic::{AtomicUsize, Ordering},
    thread,
    time::{Duration, Instant},
};

struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        static COUNT: AtomicUsize = AtomicUsize::new(0);
        let path = env::temp_dir().join(format!(
            "autoptz-input-{}-{}",
            std::process::id(),
            COUNT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
    fn setup(&self) -> Config {
        let helper = self.0.join("fixture-helper");
        fs::write(&helper, include_str!("socket_fixture.py")).unwrap();
        fs::set_permissions(&helper, fs::Permissions::from_mode(0o700)).unwrap();
        Config {
            mode: Mode::WifiPreferred,
            sdi_id: Some("autoptz-test-missing-device-5fec".into()),
            sony_id: None,
            sony_helper: Some(helper),
        }
    }
    fn synthetic_jpeg(&self) {
        let mut ppm = b"P6\n160 120\n255\n".to_vec();
        for i in 0..160 * 120 {
            ppm.extend_from_slice(if i < 160 * 60 {
                &[240, 0, 0]
            } else {
                &[0, 0, 240]
            });
        }
        fs::write(self.0.join("input.ppm"), ppm).unwrap();
        let output = Command::new("/usr/bin/sips")
            .current_dir(&self.0)
            .args(["-s", "format", "jpeg", "input.ppm", "--out", "test.jpg"])
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
fn until(inputs: &Inputs, source: Source, signal: Signal) -> Snapshot {
    let until = Instant::now() + Duration::from_secs(20);
    loop {
        let s = inputs.snapshot(source);
        if s.signal == signal {
            return s;
        }
        assert!(
            Instant::now() < until,
            "expected {signal:?}, got {:?} {:?}",
            s.signal,
            s.error
        );
        thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn sdi_retries_and_restart_never_spawn_sony() {
    let f = Fixture::new();
    let mut config = f.setup();
    config.mode = Mode::SdiOnly;
    let devices = list_sdi().unwrap();
    assert!(devices.iter().all(|d| !d.id.is_empty()));
    for _ in 0..2 {
        let mut inputs = Inputs::start(config.clone()).unwrap();
        let s = until(&inputs, Source::Sdi, Signal::Lost);
        assert!(s.error.unwrap().contains("unavailable") && s.frame.is_none());
        thread::sleep(Duration::from_millis(1100)); // allow the real retry timer to fire
        assert_eq!(inputs.snapshot(Source::Sony).signal, Signal::Disabled);
        inputs.stop();
        assert_eq!(inputs.snapshot(Source::Sdi).signal, Signal::Stopped);
    }
    assert!(!f.0.join("attempts").exists());
}

#[test]
fn sdk_absent_and_invalid_pixels() {
    let f = Fixture::new();
    let mut config = f.setup();
    config.mode = Mode::WifiOnly;
    assert!(sony_connection_support(&config).is_ok());
    assert!(!f.0.join("attempts").exists());
    config.sony_helper = Some(f.0.join("missing"));
    let action = sony_connection_support(&config).unwrap_err();
    assert!(action.contains("유선 캡처 전용") && action.contains("앱 기본 연결"));
    let inputs = Inputs::start(config).unwrap();
    assert_eq!(
        until(&inputs, Source::Sony, Signal::Lost).error,
        Some(action)
    );
    assert_eq!(inputs.snapshot(Source::Sdi).signal, Signal::Disabled);
    assert!(detect(&Image {
        width: u32::MAX,
        height: 0,
        bgra: vec![]
    })
    .is_err());
    assert!(detect(&Image {
        width: 320,
        height: 240,
        bgra: vec![0; 32]
    })
    .is_err());
}

#[test]
fn relocated_app_preflights_bundled_and_legacy_installations() {
    // Run the real API in an app layout without changing HOME or working
    // directory for other tests in this process.
    let exe = env::current_exe().unwrap();
    if exe.file_name().unwrap() != "sony-support-probe" {
        let f = Fixture::new();
        let macos = f.0.join("한글 이동 경로/TEST Auto PTZ.app/Contents/MacOS");
        fs::create_dir_all(&macos).unwrap();
        let child = macos.join("sony-support-probe");
        fs::copy(&exe, &child).unwrap();
        let result = Command::new(child)
            .env_clear()
            .env("HOME", &f.0)
            .args([
                "--exact",
                "relocated_app_preflights_bundled_and_legacy_installations",
            ])
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stdout)
        );
        return;
    }
    let config = Config {
        mode: Mode::WifiOnly,
        sdi_id: None,
        sony_id: None,
        sony_helper: None,
    };
    let macos = exe.parent().unwrap();
    let contents = macos.parent().unwrap();
    let home = PathBuf::from(env::var_os("HOME").unwrap());
    assert!(sony_connection_support(&config)
        .unwrap_err()
        .contains("부품이 없습니다"));
    let legacy = home.join("Library/Application Support/AutoPTZ/Sony");
    fs::create_dir_all(&legacy).unwrap();
    // A hard link to this test binary is enough to pass the executable check.
    // A probe that tried to actually start it would not speak the SDK protocol.
    fs::hard_link(&exe, legacy.join("autoptz-sony")).unwrap();
    assert!(sony_connection_support(&config).is_ok());
    fs::create_dir_all(contents.join("Resources/Sony-Licenses")).unwrap();
    assert!(sony_connection_support(&config)
        .unwrap_err()
        .contains("헬퍼가 누락"));
    fs::hard_link(&exe, macos.join("autoptz-sony")).unwrap();
    assert!(sony_connection_support(&config)
        .unwrap_err()
        .contains("라이브러리가 누락"));
    let frameworks = contents.join("Frameworks");
    fs::create_dir_all(frameworks.join("CrAdapter")).unwrap();
    fs::write(frameworks.join("libCr_Core.dylib"), []).unwrap();
    assert!(sony_connection_support(&config)
        .unwrap_err()
        .contains("어댑터가 누락"));
    fs::write(frameworks.join("CrAdapter/libCr_PTP_IP.dylib"), []).unwrap();
    assert!(sony_connection_support(&config).is_ok());
}

#[test]
fn slow_first_handshake_retries_but_exited_helper_waits_for_repair() {
    let delayed = Fixture::new();
    let mut config = delayed.setup();
    config.mode = Mode::WifiOnly;
    delayed.synthetic_jpeg();
    fs::write(delayed.0.join("delay-first-version"), []).unwrap();
    let inputs = Inputs::start(config).unwrap();
    assert!(until(&inputs, Source::Sony, Signal::Lost)
        .error
        .unwrap()
        .contains("시작이 지연"));
    until(&inputs, Source::Sony, Signal::Live);
    assert_eq!(
        fs::read_to_string(delayed.0.join("attempts"))
            .unwrap()
            .lines()
            .count(),
        2
    );
    drop(inputs);

    let exited = Fixture::new();
    let mut config = exited.setup();
    config.mode = Mode::WifiOnly;
    fs::write(exited.0.join("exit-before-version"), []).unwrap();
    let inputs = Inputs::start(config).unwrap();
    assert!(until(&inputs, Source::Sony, Signal::Lost)
        .error
        .unwrap()
        .contains("다시 설치"));
    thread::sleep(Duration::from_millis(1250));
    assert_eq!(
        fs::read_to_string(exited.0.join("attempts"))
            .unwrap()
            .lines()
            .count(),
        1
    );
}

#[test]
fn jpeg_latest_frame_reconnect_and_helper_reap() {
    let f = Fixture::new();
    f.synthetic_jpeg();
    let mut inputs = Inputs::start(f.setup()).unwrap();
    let first = until(&inputs, Source::Sony, Signal::Live).frame.unwrap();
    assert_eq!(
        inputs.last_device_id(Source::Sony).as_deref(),
        Some("0123456789ab")
    );
    assert_eq!(inputs.last_device_id(Source::Sdi), None);
    fs::write(f.0.join("corrupt"), []).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let snapshot = inputs.snapshot(Source::Sony);
        assert_eq!(snapshot.signal, Signal::Live);
        if f.0.join("skipped").exists() && snapshot.frame.unwrap().seq > first.seq + 2 {
            break;
        }
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(fs::read_to_string(f.0.join("attempts")).unwrap(), "\n");
    assert_eq!((first.image.width, first.image.height), (160, 120));
    assert!(first.people.is_empty());
    assert!(first.image.bgra[2] > 200 && first.image.bgra[0] < 30);
    let last_pixel = first.image.bgra.len() - 4;
    assert!(first.image.bgra[last_pixel] > 200 && first.image.bgra[last_pixel + 2] < 30);
    assert_eq!(
        until(&inputs, Source::Sdi, Signal::Lost).frame.is_none(),
        true
    );
    fs::write(f.0.join("cut"), []).unwrap();
    let lost = until(&inputs, Source::Sony, Signal::Lost);
    assert!(lost.error.unwrap().contains("Sony 영상 연결이 끊겼습니다") && lost.frame.is_none());
    fs::remove_file(f.0.join("cut")).unwrap();
    let next = until(&inputs, Source::Sony, Signal::Live).frame.unwrap();
    assert!(next.seq > first.seq && next.received_at > first.received_at);
    assert_eq!(
        fs::read_to_string(f.0.join("attempts")).unwrap(),
        "\n0123456789ab\n"
    );
    fs::write(f.0.join("stall"), []).unwrap();
    let deadline = Instant::now() + Duration::from_secs(3);
    while !f.0.join("stalled").exists() {
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(10));
    }
    let start = Instant::now();
    inputs.stop();
    assert!(start.elapsed() < Duration::from_secs(5));
    assert_eq!(inputs.snapshot(Source::Sony).signal, Signal::Stopped);
    let pid = fs::read_to_string(f.0.join("stalled")).unwrap();
    assert!(!Command::new("/bin/ps")
        .args(["-p", &pid])
        .output()
        .unwrap()
        .status
        .success());
}

#[test]
fn auth_settings_error_parks_sony_and_exposes_challenge() {
    let f = Fixture::new();
    fs::write(f.0.join("auth-case"), []).unwrap();
    let inputs = Inputs::start_with_sony_auth(
        f.setup(),
        SonyAuth::new(
            "fixture-user".into(),
            "fixture-password".into(),
            "RkFLRQ==".into(),
        )
        .unwrap(),
    )
    .unwrap();
    let message = until(&inputs, Source::Sony, Signal::Lost).error.unwrap();
    assert!(message.contains("접근 인증에 실패"));
    let challenge = inputs.sony_challenge().unwrap();
    assert_eq!(
        (challenge.mac.as_str(), challenge.fingerprint.as_str()),
        ("0123456789ab", "RkFLRQ==")
    );
    assert_eq!(inputs.last_device_id(Source::Sony), None);
    thread::sleep(Duration::from_millis(1250));
    assert_eq!(fs::read_to_string(f.0.join("attempts")).unwrap(), "\n");
}

#[test]
fn slow_normal_sdk_cleanup_is_allowed_to_finish() {
    let f = Fixture::new();
    f.synthetic_jpeg();
    fs::write(f.0.join("slow-release"), []).unwrap();
    let mut inputs = Inputs::start(f.setup()).unwrap();
    until(&inputs, Source::Sony, Signal::Live);
    inputs.stop();
    assert!(f.0.join("released").exists());
}

#[test]
#[ignore = "requires AUTOPTZ_TEST_PERSON_JPEG pointing to a test photo with a visible presenter"]
fn person_photo_through_live_view_decoder_and_vision() {
    let f = Fixture::new();
    fs::copy(
        env::var_os("AUTOPTZ_TEST_PERSON_JPEG").unwrap(),
        f.0.join("test.jpg"),
    )
    .unwrap();
    let mut config = f.setup();
    config.mode = Mode::WifiOnly;
    let inputs = Inputs::start(config).unwrap();
    let frame = until(&inputs, Source::Sony, Signal::Live).frame.unwrap();
    let p = frame
        .people
        .iter()
        .find(|p| p.head_top.is_some() && p.appearance.is_some())
        .expect("head contour and torso appearance");
    assert!(p.head_top.unwrap() < p.torso[1] && p.confidence >= 0.35);
    eprintln!(
        "Vision {}x{} people={} head={:?} torso={:?} shoulders={:?} appearance={:?}",
        frame.image.width,
        frame.image.height,
        frame.people.len(),
        p.head_top,
        p.torso,
        p.shoulders,
        p.appearance
    );
}
