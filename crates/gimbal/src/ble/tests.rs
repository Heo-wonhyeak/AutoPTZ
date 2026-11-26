use super::*;
use crate::clock::Frozen;
use crate::protocol::reflected_crc;
use crate::{Limits, ZoomStep};

#[derive(Default)]
struct Device {
    scan_epochs: Vec<u64>,
    scan_stops: usize,
    selected: Vec<String>,
    closes: usize,
    blocked: bool,
    gone: bool,
    writes: Vec<Vec<u8>>,
    last_write_deadline: Option<Instant>,
}

impl Radio for Device {
    fn scan(&mut self, epoch: u64) {
        self.scan_epochs.push(epoch);
    }
    fn end_scan(&mut self) {
        self.scan_stops += 1;
    }
    fn connect(&mut self, id: &str) -> io::Result<()> {
        self.selected.push(id.to_owned());
        Ok(())
    }
    fn write(&mut self, bytes: &[u8], deadline: Option<Instant>) -> io::Result<bool> {
        self.last_write_deadline = deadline;
        if self.gone {
            return Err(io::Error::other("mock disconnected"));
        }
        if self.blocked || deadline.is_some_and(|end| clock::now() >= end) {
            return Ok(false);
        }
        self.writes.push(bytes.to_vec());
        Ok(true)
    }
    fn close(&mut self) {
        self.closes += 1;
    }
}

fn hex(s: &str) -> Vec<u8> {
    s.as_bytes()
        .chunks_exact(2)
        .map(|b| u8::from_str_radix(std::str::from_utf8(b).unwrap(), 16).unwrap())
        .collect()
}
fn seq(f: &[u8]) -> u16 {
    u16::from_le_bytes([f[6], f[7]])
}

// Upstream captured the 30-byte payload only. This envelope is a simulated peer reply.
fn version_reply(n: u16) -> Vec<u8> {
    let mut bytes =
        hex("552b040004020000800001000147423532000000000000000000000000020009074019020001000000");
    bytes[3] = reflected_crc(&bytes[..3], 0x8c, 0x77) as u8;
    bytes[6..8].copy_from_slice(&n.to_le_bytes());
    bytes.extend((reflected_crc(&bytes, 0x8408, 0x3692) as u16).to_le_bytes());
    bytes
}
fn discovered(id: &str) -> BleDevice {
    BleDevice {
        id: id.to_owned(),
        name: "DJI RS 3 Pro".into(),
    }
}
fn rates(n: i16) -> RawRates {
    RawRates { pan: n, tilt: -n }
}
fn open(c: &mut Control, d: &mut Device) {
    c.start_scan().unwrap();
    c.tick(d);
    c.discovered(c.epoch, discovered("first"));
    c.discovered(c.epoch, discovered("selected"));
    assert!(c.select("missing").is_err());
    assert!(c.status.selected.is_none());
    c.select("selected").unwrap();
    c.tick(d);
    assert_eq!(d.selected.last().unwrap(), "selected");
    c.subscribed(c.epoch);
    c.tick(d);
    assert_eq!(d.writes.last().unwrap()[8..11], [3, 0, 1]);
}
fn ready(c: &mut Control, d: &mut Device) {
    open(c, d);
    c.received(c.epoch, &version_reply(seq(d.writes.last().unwrap())));
    assert_eq!(c.status.version.as_deref(), Some("GB52 (7.9.0.2)"));
}

#[test]
fn laziness_selection_and_scan_window() {
    let mut idle = BleGimbal::new().unwrap();
    assert!(idle.pump.is_none() && idle.poll().state == BleState::Idle);
    assert!(idle.connect("unknown").is_err());
    let time = Frozen::start();
    let (mut c, mut d) = (Control::default(), Device::default());
    c.tick(&mut d);
    assert!(d.scan_epochs.is_empty());
    c.start_scan().unwrap();
    c.tick(&mut d);
    assert_eq!(d.scan_epochs, [c.epoch]);
    c.scan_until = Some(clock::now() + SCAN_WINDOW);
    c.discovered(c.epoch, discovered("a"));
    c.discovered(c.epoch, discovered("b"));
    c.discovered(c.epoch, discovered("b"));
    time.advance(SCAN_WINDOW);
    c.tick(&mut d);
    assert_eq!(c.status.state, BleState::Idle);
    assert_eq!(c.status.devices.len(), 2);
    assert_eq!(d.scan_stops, 1);
    assert!(d.selected.is_empty());
    c.select("b").unwrap();
    c.tick(&mut d);
    assert_eq!(d.selected, ["b"]);
    assert!(c.select("a").is_err());
}

#[test]
fn real_rs3_frames_streamed_across_every_boundary() {
    let a = hex("550e046604026b0d00041c3d3713");
    let b = hex("551204c704026b0d0004270000000000f29e");
    let motion = hex("5514046d0204000403040cc80000000000808794");
    assert_eq!(duml::speed(0x400, RawRates { pan: 200, tilt: 0 }), motion);
    let mut bad = a.clone();
    bad[11] ^= 4;
    let joined = [&[0xff, 0x55, 0, 0, 0][..], &bad, &a, &b].concat();
    for boundary in 0..=joined.len() {
        let mut stream = duml::Decoder::default();
        let mut frames = Vec::new();
        stream.push(&joined[..boundary], |f| frames.push(f.to_vec()));
        stream.push(&joined[boundary..], |f| frames.push(f.to_vec()));
        assert_eq!(frames, [a.clone(), b.clone()]);
    }
}

#[test]
fn only_fresh_matching_version_unblocks_motion() {
    let time = Frozen::start();
    let (mut c, mut d) = (Control::default(), Device::default());
    open(&mut c, &mut d);
    let n = seq(&d.writes[0]);
    c.received(c.epoch, &version_reply(n.wrapping_add(1)));
    c.received(c.epoch, &hex("550e046604026b0d00041c3d3713"));
    assert!(c.arm().is_err() && c.status.last_rx.is_none());
    let reply = version_reply(n);
    c.received(c.epoch, &reply[..9]);
    assert_eq!(c.status.state, BleState::Probing);
    c.received(c.epoch, &reply[9..]);
    assert!(
        c.nudge_until(rates(1), clock::now() + MOTION_INTERVAL)
            .is_err()
            && c.arm().is_err()
    );
    c.require_ready(false).unwrap();
    c.status.motion_confirmed = true;
    assert!(c
        .nudge_until(rates(21), clock::now() + MOTION_INTERVAL)
        .is_err());
    time.advance(PROBE_INTERVAL);
    c.tick(&mut d);
    assert_eq!(d.writes.len(), 2);
    let second = seq(&d.writes[1]);
    c.received(c.epoch, &reply); // duplicate notification cannot renew first evidence
    time.advance(LINK_TTL - PROBE_INTERVAL);
    c.received(c.epoch, &version_reply(second));
    assert_eq!(c.status.state, BleState::Disconnected);
    assert!(c.status.version.is_none() && c.status.last_rx.is_none() && !c.status.motion_confirmed);
}

#[test]
fn lost_version_reply_is_retried_without_extending_the_lease() {
    let time = Frozen::start();
    let (mut c, mut d) = (Control::default(), Device::default());
    open(&mut c, &mut d);
    // Drop the initial reply, then recover while still probing.
    time.advance(PROBE_INTERVAL);
    c.tick(&mut d);
    assert_eq!(d.writes.len(), 2);
    c.received(c.epoch, &version_reply(seq(&d.writes[0])));
    assert_eq!(c.status.state, BleState::Probing);
    c.received(c.epoch, &version_reply(seq(&d.writes[1])));
    assert_eq!(c.status.state, BleState::Ready);
    let first = c.status.last_rx;
    time.advance(PROBE_INTERVAL);
    c.tick(&mut d); // lose the first periodic response as well
    time.advance(PROBE_INTERVAL);
    c.tick(&mut d);
    assert_eq!(d.writes.len(), 4);
    c.received(c.epoch, &version_reply(seq(&d.writes[2])));
    assert_eq!(c.status.last_rx, first);
    c.received(c.epoch, &version_reply(seq(&d.writes[3])));
    assert_eq!(c.status.last_rx, Some(clock::now()));
    assert_eq!(c.status.state, BleState::Ready);

    // Even three successfully submitted retries cannot renew the last reply.
    for _ in 0..3 {
        time.advance(PROBE_INTERVAL);
        c.tick(&mut d);
        assert_eq!(c.status.state, BleState::Ready);
    }
    assert_eq!(d.writes.len(), 7);
    time.advance(LINK_TTL - 3 * PROBE_INTERVAL);
    c.tick(&mut d);
    assert_eq!(c.status.state, BleState::Disconnected);
    assert!(c.status.last_rx.is_none());
}

#[test]
fn delayed_clock_sampling_does_not_look_like_sleep() {
    let mut c = Control::default();
    assert!(!c.slept((100_000_000, 100_000_100)));
    // Descheduling during either uptime read only widens the sample.
    assert!(!c.slept((20_000_000, 180_000_000)));
    assert!(!c.slept((99_999_900, 100_000_200)));
    assert!(c.slept((150_000_000, 150_000_100)));
}

#[test]
fn interrupted_controller_discards_pending_motion_on_lock_recovery() {
    let _time = Frozen::start();
    let mut g = BleGimbal::new().unwrap();
    let mut d = Device::default();
    {
        let mut c = lock_control(&g.control);
        ready(&mut c, &mut d);
        c.status.motion_confirmed = true;
        c.nudge_until(rates(4), clock::now() + MOTION_INTERVAL)
            .unwrap();
    }
    let result = std::panic::catch_unwind(|| {
        let _guard = lock_control(&g.control);
        panic!("injected interruption while holding the controller");
    });
    assert!(result.is_err());
    assert_eq!(g.poll().state, BleState::Disconnected);
    assert!(!g.control.is_poisoned());
    lock_control(&g.control).tick(&mut d);
    assert_eq!(d.closes, 1);
    assert_eq!(d.writes.len(), 2);
    assert_eq!(d.writes[1][11..17], [0; 6]);
    assert!(g.arm().is_err());
}

#[test]
fn one_nudge_zero_and_no_implicit_repeat() {
    let time = Frozen::start();
    let (mut c, mut d) = (Control::default(), Device::default());
    ready(&mut c, &mut d);
    c.status.motion_confirmed = true;
    c.nudge_until(rates(2), clock::now() + MOTION_INTERVAL)
        .unwrap();
    assert!(
        c.arm().is_err()
            && c.nudge_until(rates(4), clock::now() + MOTION_INTERVAL)
                .is_err()
    );
    c.tick(&mut d);
    c.tick(&mut d);
    time.advance(MOTION_INTERVAL);
    c.tick(&mut d);
    c.tick(&mut d);
    assert_eq!(d.writes.len(), 3);
    assert_eq!(&d.writes[1][11..18], &[2, 0, 0, 0, 254, 255, 128]);
    assert_eq!(&d.writes[2][11..18], &[0, 0, 0, 0, 0, 0, 128]);
    assert_eq!(c.status.state, BleState::Ready);
    c.arm().unwrap();
}

#[test]
fn nudge_keeps_original_deadline_through_transport_pressure() {
    let time = Frozen::start();
    let (mut c, mut d) = (Control::default(), Device::default());
    ready(&mut c, &mut d);
    c.status.motion_confirmed = true;
    assert_eq!(
        c.nudge_until(rates(2), clock::now()).unwrap_err().kind(),
        ErrorKind::TimedOut
    );
    let end = clock::now() + Duration::from_millis(8);
    c.nudge_until(rates(2), end).unwrap();
    d.blocked = true;
    c.tick(&mut d);
    assert_eq!(d.last_write_deadline, Some(end));
    time.advance(Duration::from_millis(8));
    d.blocked = false;
    c.tick(&mut d);
    assert_eq!(&d.writes[1][11..17], &[0; 6]);
    c.nudge_until(rates(3), clock::now() + Duration::from_secs(1))
        .unwrap();
    c.tick(&mut d);
    assert_eq!(d.last_write_deadline, Some(clock::now() + MOTION_INTERVAL));
}

#[test]
fn latest_only_with_backpressure_stop_barrier_and_ttl() {
    let time = Frozen::start();
    let (mut c, mut d) = (Control::default(), Device::default());
    ready(&mut c, &mut d);
    c.status.motion_confirmed = true;
    c.arm().unwrap();
    assert!(c.command(clock::now(), rates(1)).is_err());
    assert!(c.command(clock::now() + COMMAND_TTL, rates(1)).is_err());
    d.blocked = true;
    for n in 1..=12 {
        time.advance(Duration::from_millis(1));
        c.command(clock::now(), rates(n)).unwrap();
        c.tick(&mut d);
    }
    assert_eq!(d.writes.len(), 1);
    d.blocked = false;
    c.tick(&mut d);
    assert_eq!(d.writes[1][11], 12);
    assert!(c.command(clock::now(), rates(4)).is_err());
    time.advance(Duration::from_millis(1));
    c.command(clock::now(), rates(7)).unwrap();
    c.tick(&mut d);
    assert_eq!(d.writes.len(), 2); // 100ms cadence
    c.stop();
    d.blocked = true;
    c.tick(&mut d);
    assert!(c.arm().is_err() && c.command(clock::now(), rates(3)).is_err());
    d.blocked = false;
    c.tick(&mut d);
    assert_eq!(d.writes[2][11..17], [0; 6]);
    c.arm().unwrap();
    time.advance(Duration::from_millis(1));
    c.command(clock::now(), rates(6)).unwrap();
    d.blocked = true;
    c.tick(&mut d);
    time.advance(COMMAND_TTL);
    assert!(c.command(clock::now(), rates(1)).is_err()); // no revival after a missed deadline
    d.blocked = false;
    c.tick(&mut d);
    assert_eq!(d.writes.len(), 4);
    assert_eq!(d.writes[3][11..17], [0; 6]);
}

#[test]
fn stop_pending_tracks_pressure_submission_and_expiry() {
    let time = Frozen::start();
    let mut g = BleGimbal::new().unwrap();
    let mut d = Device::default();
    ready(&mut lock_control(&g.control), &mut d);
    g.confirm_motion().unwrap();
    assert!(!g.stop_pending());

    g.arm().unwrap();
    g.stop().unwrap();
    d.blocked = true;
    lock_control(&g.control).tick(&mut d);
    assert!(g.stop_pending());

    d.blocked = false;
    lock_control(&g.control).tick(&mut d);
    assert_eq!(d.writes.last().unwrap()[11..17], [0; 6]);
    assert!(!g.stop_pending());
    assert_eq!(g.poll().state, BleState::Ready);

    g.arm().unwrap();
    g.stop().unwrap();
    d.blocked = true;
    lock_control(&g.control).tick(&mut d);
    assert!(g.stop_pending());
    time.advance(STOP_TIMEOUT);
    assert!(!g.stop_pending());
    let status = g.poll();
    assert_eq!(status.state, BleState::Disconnected);
    assert!(status.error.is_some());
}

#[test]
fn stop_pending_clears_on_transport_loss() {
    let _time = Frozen::start();
    let mut g = BleGimbal::new().unwrap();
    let mut d = Device::default();
    ready(&mut lock_control(&g.control), &mut d);
    g.confirm_motion().unwrap();
    g.arm().unwrap();
    g.stop().unwrap();
    assert!(g.stop_pending());

    d.gone = true;
    lock_control(&g.control).tick(&mut d);
    assert!(!g.stop_pending());
    let status = g.poll();
    assert_eq!(status.state, BleState::Disconnected);
    assert_eq!(status.error.as_deref(), Some("mock disconnected"));
}

#[test]
fn persistent_stop_pressure_disconnects_and_rejects_old_session() {
    let time = Frozen::start();
    let (mut c, mut d) = (Control::default(), Device::default());
    ready(&mut c, &mut d);
    let old = c.epoch;
    c.status.motion_confirmed = true;
    c.nudge_until(rates(1), clock::now() + MOTION_INTERVAL)
        .unwrap();
    c.tick(&mut d);
    c.stop();
    d.blocked = true;
    c.tick(&mut d);
    time.advance(STOP_TIMEOUT);
    c.stop(); // repeated stop cannot renew deadline
    c.tick(&mut d);
    assert_eq!(c.status.state, BleState::Disconnected);
    assert_eq!(d.closes, 1);
    assert!(c.status.error.is_some() && c.status.devices.is_empty());
    assert!(c.select("selected").is_err());
    c.tick(&mut d);
    assert_eq!(d.scan_epochs.len(), 1);
    d.blocked = false;
    open(&mut c, &mut d);
    let reply = version_reply(seq(d.writes.last().unwrap()));
    c.discovered(old, discovered("stale"));
    c.subscribed(old);
    c.received(old, &reply);
    assert_eq!(c.status.state, BleState::Probing);
    assert_eq!(c.status.devices.len(), 2);
    c.received(c.epoch, &reply);
    assert!(!c.status.motion_confirmed && c.arm().is_err());
}

#[test]
fn disconnect_discards_queued_motion_and_rotates_before_manual_scan() {
    let time = Frozen::start();
    let (mut c, mut d) = (Control::default(), Device::default());
    ready(&mut c, &mut d);
    c.status.motion_confirmed = true;
    c.arm().unwrap();
    time.advance(Duration::from_millis(1));
    c.command(clock::now(), rates(4)).unwrap();
    c.tick(&mut d);
    time.advance(Duration::from_millis(1));
    c.command(clock::now(), rates(5)).unwrap();
    c.disconnect(None);
    c.start_scan().unwrap();
    c.tick(&mut d);
    assert_eq!(d.closes, 1);
    assert_eq!(d.writes.len(), 3);
    assert_eq!(d.writes.last().unwrap()[11..17], [0; 6]);
    assert_eq!(d.scan_epochs.len(), 2);
    assert_eq!(d.selected.len(), 1);
    assert!(!c.status.motion_confirmed && c.status.last_rx.is_none());
}

#[test]
fn transport_loss_and_connect_timeout_are_terminal() {
    let time = Frozen::start();
    let (mut c, mut d) = (Control::default(), Device::default());
    ready(&mut c, &mut d);
    c.status.motion_confirmed = true;
    c.nudge_until(rates(2), clock::now() + MOTION_INTERVAL)
        .unwrap();
    d.gone = true;
    c.tick(&mut d);
    c.tick(&mut d);
    assert_eq!(c.status.state, BleState::Disconnected);
    assert!(c.latest.is_none() && c.probe.is_none());
    assert_eq!(d.writes.len(), 1);
    c.start_scan().unwrap();
    c.tick(&mut d);
    c.discovered(c.epoch, discovered("new"));
    c.select("new").unwrap();
    c.tick(&mut d);
    time.advance(CONNECT_TIMEOUT);
    c.subscribed(c.epoch);
    assert_eq!(c.status.state, BleState::Disconnected);
}

#[test]
fn os_pairing_has_time_before_the_short_version_deadline() {
    let time = Frozen::start();
    let (mut c, mut d) = (Control::default(), Device::default());
    c.start_scan().unwrap();
    c.tick(&mut d);
    c.discovered(c.epoch, discovered("selected"));
    c.select("selected").unwrap();
    c.tick(&mut d);
    time.advance(Duration::from_secs(30));
    c.tick(&mut d);
    assert_eq!(c.status.state, BleState::Connecting);
    assert!(d.writes.is_empty() && c.arm().is_err());
    c.subscribed(c.epoch);
    c.tick(&mut d);
    assert_eq!(c.status.state, BleState::Probing);
    time.advance(LINK_TTL);
    c.tick(&mut d);
    assert_eq!(c.status.state, BleState::Disconnected);
}

// Reconstructed Ronin 2.2.2 plain-DUML examples, not a device capture.
// This (flags 0, set 4, command 0x2f, sub 9) report is addressed to the app.
// Channel 2 is calibrated (3), at 1000 with A=100, B=2000. Bytes 7..10
// of the body are deliberately nonzero: they are not the A/B endpoints.
const MOTOR_PUSH: &str = "551c041bbf02341200042f090203e8030000112233446400d0071d11";

fn motor_report(seq: u16, position: u32, edit: impl FnOnce(&mut [u8])) -> Vec<u8> {
    let mut frame = hex(MOTOR_PUSH);
    frame[6..8].copy_from_slice(&seq.to_le_bytes());
    frame[14..18].copy_from_slice(&position.to_le_bytes());
    edit(&mut frame);
    let end = frame.len() - 2;
    let check = (reflected_crc(&frame[..end], 0x8408, 0x3692) as u16).to_le_bytes();
    frame[end..].copy_from_slice(&check);
    frame
}

fn motor_ready(g: &mut BleGimbal, d: &mut Device) -> BleZoomCalibration {
    let mut c = lock_control(&g.control);
    ready(&mut c, d);
    let epoch = c.epoch;
    c.received(epoch, &hex(MOTOR_PUSH));
    drop(c);
    g.confirm_motion().unwrap();
    let profile = BleZoomCalibration {
        channel: 2,
        wide: 110,
        tele: 1990,
    };
    g.confirm_zoom(Some(profile)).unwrap();
    profile
}

#[test]
fn installed_motor_layout_and_fixed_wire_fixtures() {
    assert_eq!(
        duml::motor_target(0x3456, 0xbf, 2, 1032),
        hex("551204c702bf563400042f01020208045cb0")
    );
    let _time = Frozen::start();
    let (mut c, mut d) = (Control::default(), Device::default());
    ready(&mut c, &mut d);
    for mutate in [
        (4, 4),
        (5, 4),
        (8, 0x80),
        (9, 3),
        (10, 0x2e),
        (11, 0x10),
        (12, 3),
    ] {
        c.received(c.epoch, &motor_report(3, 1000, |b| b[mutate.0] = mutate.1));
        assert!(!c.status.zoom.writable);
    }
    let mut bad_crc = hex(MOTOR_PUSH);
    bad_crc[14] ^= 1;
    c.received(c.epoch, &bad_crc);
    assert!(!c.status.zoom.writable);
    let frame = hex(MOTOR_PUSH);
    c.received(c.epoch, &frame[..20]); // longer than one default GATT notification
    assert!(!c.status.zoom.writable);
    c.received(c.epoch, &frame[20..]);
    assert_eq!(
        c.status.zoom.samples,
        [
            None,
            None,
            Some(BleMotorSample {
                position: 1000,
                a: 100,
                b: 2000,
                received_at: clock::now(),
            })
        ]
    );
    assert!(c.status.zoom.writable && c.status.zoom.calibration.is_none());
}

#[test]
fn motor_requires_fresh_calibrated_same_channel_and_safe_endpoints() {
    let time = Frozen::start();
    let mut g = BleGimbal::new().unwrap();
    let mut d = Device::default();
    let profile = motor_ready(&mut g, &mut d);
    g.confirm_zoom(None).unwrap();
    for p in [
        BleZoomCalibration {
            channel: 1,
            ..profile
        },
        BleZoomCalibration {
            channel: 255,
            ..profile
        },
        BleZoomCalibration { wide: 0, ..profile },
        BleZoomCalibration {
            tele: 2001,
            ..profile
        },
        BleZoomCalibration {
            wide: 1001,
            ..profile
        },
        BleZoomCalibration {
            wide: profile.tele,
            ..profile
        },
    ] {
        assert!(g.confirm_zoom(Some(p)).is_err());
    }
    g.confirm_zoom(Some(profile)).unwrap();
    let mut c = lock_control(&g.control);
    let epoch = c.epoch;
    c.received(epoch, &motor_report(0x1235, 1000, |b| b[13] = 1));
    assert!(c.status.zoom.samples[2].is_none() && c.status.zoom.calibration.is_none());
    assert_eq!(c.status.zoom.issue, Some(BleZoomIssue::MotorUncalibrated));
    c.received(epoch, &motor_report(0x1236, 0x10008, |_| {}));
    assert!(c.status.zoom.samples[2].is_none());
    c.received(epoch, &motor_report(0x1237, 1050, |_| {}));
    let arrival = clock::now();
    let report = motor_report(0x1238, 1080, |_| {});
    c.received(epoch, &report[..15]);
    time.advance(Duration::from_millis(200));
    c.received(epoch, &report[15..]);
    assert_eq!(c.status.zoom.samples[2].unwrap().received_at, arrival);
    c.received(epoch, &motor_report(0x1238, 1075, |_| {}));
    c.received(epoch, &motor_report(0x1237, 1010, |_| {}));
    assert_eq!(c.status.zoom.samples[2].unwrap().position, 1080);
    time.advance(Duration::from_millis(100));
    c.deadlines();
    assert!(c.status.zoom.samples[2].is_none());
    c.received(epoch, &report);
    assert!(c.status.zoom.samples[2].is_none());
    c.received(epoch, &motor_report(0x1239, 1080, |b| b[22..24].fill(0)));
    assert!(c.confirm_zoom(Some(profile)).is_err()); // one unset A/B endpoint
    c.received(epoch, &motor_report(0x123a, 1080, |b| b[22..26].fill(0)));
    c.confirm_zoom(Some(profile)).unwrap(); // two operator-measured limits still apply
    assert_eq!(c.status.zoom.issue, None);
    c.received(
        epoch,
        &motor_report(0x123b, u32::from(profile.tele) + 1, |_| {}),
    );
    assert_eq!(c.status.zoom.issue, Some(BleZoomIssue::OutsideSafeRange));
    assert!(c.status.zoom.calibration.is_none());
}

#[test]
fn gimbal_reply_flags_wait_for_fresh_motor_evidence_without_latching_zoom() {
    let _time = Frozen::start();
    let mut g = BleGimbal::new().unwrap();
    let mut d = Device::default();
    let mut c = lock_control(&g.control);
    open(&mut c, &mut d);
    // A synthetic clear version body with echoed low bits; the actual RS3 Pro
    // reply envelope is unmeasured. The motor push independently proves its mode.
    let mut reply = version_reply(seq(&d.writes[0]));
    reply[8] = 0x83;
    let end = reply.len() - 2;
    let crc = reflected_crc(&reply[..end], 0x8408, 0x3692) as u16;
    reply[end..].copy_from_slice(&crc.to_le_bytes());
    let epoch = c.epoch;
    c.received(epoch, &reply);
    assert_eq!(c.status.state, BleState::Ready);
    c.received(epoch, &hex(MOTOR_PUSH));
    assert!(c.status.zoom.writable);
    drop(c);
    g.confirm_motion().unwrap();
    let profile = BleZoomCalibration {
        channel: 2,
        wide: 110,
        tele: 1990,
    };
    g.confirm_zoom(Some(profile)).unwrap();
    let until = clock::now() + MOTION_INTERVAL;
    g.manual_zoom_until(8, until).unwrap();
    let mut c = lock_control(&g.control);
    c.received(epoch, &reply);
    assert_eq!(
        c.status.zoom.issue,
        Some(BleZoomIssue::AwaitingPlainMotorReport)
    );
    assert_eq!(
        c.manual_zoom_until(8, until).unwrap_err().kind(),
        ErrorKind::WouldBlock
    );
    c.received(epoch, &hex(MOTOR_PUSH)); // duplicate cannot renew evidence
    assert!(!c.status.zoom.writable);
    c.received(epoch, &motor_report(0x1235, 1001, |_| {}));
    assert_eq!(c.status.zoom.issue, None);
    assert_eq!(c.status.zoom.calibration, Some(profile));
    c.tick(&mut d);
    assert_eq!(d.writes.len(), 1);
    c.manual_zoom_until(8, until).unwrap();
    c.tick(&mut d);
    assert_eq!(d.writes[1][4..6], [2, 0xbf]);
}

#[test]
fn motor_arrival_tolerance_depends_on_the_submitted_distance() {
    let time = Frozen::start();
    let mut g = BleGimbal::new().unwrap();
    let mut d = Device::default();
    let profile = motor_ready(&mut g, &mut d);
    g.confirm_zoom(Some(BleZoomCalibration {
        tele: 1008,
        ..profile
    }))
    .unwrap();
    let mut c = lock_control(&g.control);
    let epoch = c.epoch;
    c.manual_zoom_until(32, clock::now() + MOTION_INTERVAL)
        .unwrap();
    c.tick(&mut d); // target clamped to 1008, initial position 1000
    time.advance(Duration::from_millis(5));
    c.received(epoch, &motor_report(0x1235, 1006, |_| {}));
    assert!(matches!(
        c.status.zoom.step,
        ZoomStep::Pending { target: 1008, .. }
    ));
    c.received(epoch, &motor_report(0x1236, 1007, |_| {}));
    assert_eq!(c.status.zoom.step, ZoomStep::Idle);
    time.advance(MOTION_INTERVAL);
    c.manual_zoom_until(32, clock::now() + MOTION_INTERVAL)
        .unwrap();
    c.tick(&mut d); // only one count remains; zero travel cannot satisfy this step
    time.advance(Duration::from_millis(1));
    c.received(epoch, &motor_report(0x1237, 1007, |_| {}));
    assert!(matches!(
        c.status.zoom.step,
        ZoomStep::Pending { target: 1008, .. }
    ));
    c.received(epoch, &motor_report(0x1238, 1008, |_| {}));
    assert_eq!(c.status.zoom.step, ZoomStep::Idle);
    time.advance(MOTION_INTERVAL);
    c.manual_zoom_until(-8, clock::now() + MOTION_INTERVAL)
        .unwrap();
    c.tick(&mut d);
    time.advance(Duration::from_millis(1));
    c.received(epoch, &motor_report(0x1239, 1001, |_| {}));
    assert_eq!(c.status.zoom.step, ZoomStep::Idle);
}

#[test]
fn bounded_manual_and_auto_steps_share_only_post_write_feedback() {
    let time = Frozen::start();
    let mut g = BleGimbal::new().unwrap();
    let mut d = Device::default();
    let profile = motor_ready(&mut g, &mut d);
    let reversed = BleZoomCalibration {
        wide: 1500,
        tele: 980,
        ..profile
    };
    g.confirm_zoom(Some(reversed)).unwrap();
    let deadline = clock::now() + Duration::from_millis(70);
    assert!(g.manual_zoom_until(33, deadline).is_err());
    g.manual_zoom_until(32, deadline).unwrap();
    let mut c = lock_control(&g.control);
    let epoch = c.epoch;
    let report = motor_report(0x1235, 980, |_| {});
    c.received(epoch, &report[..20]);
    c.tick(&mut d);
    assert_eq!(&d.writes[1][4..6], &[2, 0xbf]);
    assert_eq!(&d.writes[1][8..16], &[0, 4, 0x2f, 1, 2, 2, 0xd4, 3]);
    assert_eq!(d.last_write_deadline, Some(deadline));
    assert_eq!(c.status.zoom.samples[2].unwrap().position, 1000);
    time.advance(Duration::from_millis(10));
    c.received(epoch, &report[20..]); // first byte received before the write
    assert!(matches!(
        c.status.zoom.step,
        ZoomStep::Pending { target: 980, .. }
    ));
    c.received(epoch, &motor_report(0x1236, 980, |b| b[12] = 0));
    assert!(c.manual_zoom_until(3, deadline).is_err());
    c.received(epoch, &motor_report(0x1236, 980, |_| {}));
    assert_eq!(c.status.zoom.step, ZoomStep::Idle);
    c.arm().unwrap();
    assert!(c.auto_zoom_step(clock::now(), -5).is_err());
    time.advance(MOTION_INTERVAL);
    let at = clock::now();
    c.command(at, rates(2)).unwrap();
    c.auto_zoom_step(at, -16).unwrap();
    assert!(c.auto_zoom_step(at, -16).is_err());
    c.tick(&mut d);
    c.tick(&mut d);
    assert_eq!(d.writes.len(), 4);
    assert_eq!(&d.writes[3][11..16], &[1, 2, 2, 0xe4, 3]);
    assert_eq!(c.status.zoom.samples[2].unwrap().position, 980);
    c.stop();
    c.tick(&mut d);
    time.advance(Limits::default().zoom_step_timeout);
    c.received(epoch, &motor_report(0x1237, 996, |_| {}));
    assert_eq!(c.status.zoom.step, ZoomStep::TimedOut { target: 996 });
    assert!(c
        .manual_zoom_until(1, clock::now() + MOTION_INTERVAL)
        .is_err());
    c.confirm_zoom(Some(reversed)).unwrap();
    assert_eq!(c.status.zoom.step, ZoomStep::Idle);
}

#[test]
fn motor_backpressure_deadlines_stop_and_reconnect_discard_work() {
    let time = Frozen::start();
    let mut g = BleGimbal::new().unwrap();
    let mut d = Device::default();
    let _ = motor_ready(&mut g, &mut d);
    let mut c = lock_control(&g.control);
    let epoch = c.epoch;
    let end = clock::now() + Duration::from_millis(5);
    c.manual_zoom_until(1, end).unwrap();
    d.blocked = true;
    c.tick(&mut d);
    assert_eq!(d.last_write_deadline, Some(end));
    time.advance(Duration::from_millis(5));
    d.blocked = false;
    c.tick(&mut d);
    assert_eq!(d.writes.len(), 1);
    assert_eq!(c.status.zoom.step, ZoomStep::Idle);
    c.manual_zoom_until(-3, clock::now() + MOTION_INTERVAL)
        .unwrap();
    c.stop();
    c.tick(&mut d);
    assert_eq!(d.writes.len(), 1);
    time.advance(Duration::from_millis(285));
    let source_end = c.status.zoom.samples[2].unwrap().received_at + ZOOM_FEEDBACK_TTL;
    c.manual_zoom_until(8, clock::now() + MOTION_INTERVAL)
        .unwrap();
    d.blocked = true;
    c.tick(&mut d);
    assert_eq!(d.last_write_deadline, Some(source_end));
    time.advance(Duration::from_millis(10));
    d.blocked = false;
    c.tick(&mut d);
    c.received(epoch, &motor_report(0x1235, 1001, |_| {}));
    c.tick(&mut d);
    assert_eq!(d.writes.len(), 1); // fresh feedback does not revive an expired request
    c.manual_zoom_until(8, clock::now() + MOTION_INTERVAL)
        .unwrap();
    c.disconnect(None);
    ready(&mut c, &mut d);
    c.received(epoch, &hex(MOTOR_PUSH));
    assert!(!c.status.zoom.writable && c.status.zoom.calibration.is_none());
    assert_eq!(c.status.zoom.samples, [None; 3]);
    assert_eq!(d.writes.len(), 2); // new peer's version probe only
}

#[test]
fn incompatible_motor_route_or_encoding_revokes_session_and_drops_queued_step() {
    for edit in [(4, 0x3f), (8, 0x03), (10, 0xcc)] {
        let _time = Frozen::start();
        let mut g = BleGimbal::new().unwrap();
        let mut d = Device::default();
        motor_ready(&mut g, &mut d);
        g.manual_zoom_until(1, clock::now() + MOTION_INTERVAL)
            .unwrap();
        let mut c = lock_control(&g.control);
        let epoch = c.epoch;
        c.received(
            epoch,
            &motor_report(0x1235, 1100, |b| {
                b[edit.0] = edit.1;
                if edit == (10, 0xcc) {
                    b[9] = 0;
                }
            }),
        );
        c.received(epoch, &motor_report(0x1236, 1001, |_| {}));
        assert!(!c.status.zoom.writable && c.status.zoom.calibration.is_none());
        assert_eq!(
            c.status.zoom.issue,
            Some(if edit.0 == 4 {
                BleZoomIssue::ConflictingMotorAddress
            } else {
                BleZoomIssue::UnsupportedEncoding
            })
        );
        c.tick(&mut d);
        assert_eq!(d.writes.len(), 1);
        assert_eq!(c.status.state, BleState::Ready);
        c.disconnect(None);
        ready(&mut c, &mut d);
        let new_report = motor_report(1, 1200, |b| b[4] = 0x3f);
        c.received(epoch, &new_report);
        assert!(!c.status.zoom.writable);
        let new_epoch = c.epoch;
        c.received(new_epoch, &new_report);
        assert!(c.status.zoom.writable && c.status.zoom.issue.is_none());
        assert_eq!(c.status.zoom.samples[2].unwrap().position, 1200);
        assert!(c.status.zoom.calibration.is_none() && !c.status.motion_confirmed);
        drop(c);
        g.confirm_motion().unwrap();
        g.confirm_zoom(Some(BleZoomCalibration {
            channel: 2,
            wide: 1200,
            tele: 1800,
        }))
        .unwrap();
        g.manual_zoom_until(3, clock::now() + MOTION_INTERVAL)
            .unwrap();
        lock_control(&g.control).tick(&mut d);
        assert_eq!(d.writes.last().unwrap()[4..6], [2, 0x3f]);
    }
}

#[test]
fn held_input_renews_only_same_live_lease_and_releases_once() {
    let time = Frozen::start();
    let (mut c, mut d) = (Control::default(), Device::default());
    ready(&mut c, &mut d);
    c.status.motion_confirmed = true;
    let end = || clock::now() + MOTION_INTERVAL;
    c.hold_until(rates(2), end()).unwrap();
    assert_eq!(
        c.manual_zoom_until(0, end()).unwrap_err().kind(),
        ErrorKind::PermissionDenied
    );
    c.tick(&mut d);
    time.advance(MOTION_INTERVAL / 2);
    assert!(c.hold_until(rates(-2), end()).is_err());
    c.hold_until(rates(2), end()).unwrap();
    c.tick(&mut d);
    assert_eq!(d.writes.len(), 2);
    time.advance(MOTION_INTERVAL / 2);
    c.tick(&mut d);
    assert_eq!(d.writes.len(), 3);
    time.advance(MOTION_INTERVAL / 2);
    assert!(c.hold_until(rates(2), end()).is_err()); // expired before scheduler tick
    c.tick(&mut d);
    c.tick(&mut d);
    assert_eq!(d.writes.len(), 4);
    assert_eq!(&d.writes[3][11..17], &[0; 6]);
}
