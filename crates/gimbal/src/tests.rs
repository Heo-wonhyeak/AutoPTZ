use super::*;
use std::net::{Ipv4Addr, SocketAddr, UdpSocket};
use std::thread;

const LOOPBACK: SocketAddrV4 = SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0);

pub(super) mod clock {
    use std::{
        cell::Cell,
        time::{Duration, Instant, SystemTime},
    };
    thread_local! { static FIXED: Cell<Option<(Instant, SystemTime)>> = const { Cell::new(None) }; }
    pub(crate) fn now() -> Instant {
        FIXED.get().map_or_else(Instant::now, |time| time.0)
    }
    pub(crate) fn wall() -> SystemTime {
        FIXED.get().map_or_else(SystemTime::now, |time| time.1)
    }
    pub(crate) struct Frozen;
    impl Frozen {
        pub(crate) fn start() -> Self {
            FIXED.set(Some((Instant::now(), SystemTime::now())));
            Self
        }
        pub(crate) fn advance(&self, dt: Duration) {
            let (t, w) = FIXED.get().unwrap();
            FIXED.set(Some((t + dt, w + dt)));
        }
    }
    impl Drop for Frozen {
        fn drop(&mut self) {
            FIXED.set(None);
        }
    }
}

// A test peer on a real loopback socket. It never runs in the application.
// Tests control exactly when, in which order, and to which session replies arrive.
struct VirtualGateway {
    socket: UdpSocket,
    host: Option<SocketAddr>,
}

impl VirtualGateway {
    fn open(limits: Limits) -> (Self, Gimbal) {
        let socket = UdpSocket::bind(LOOPBACK).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_millis(250)))
            .unwrap();
        let SocketAddr::V4(gateway) = socket.local_addr().unwrap() else {
            unreachable!()
        };
        let g = Gimbal::open(
            GatewayConfig {
                local: LOOPBACK,
                gateway,
            },
            limits,
            Some(lens()),
        )
        .unwrap();
        (Self { socket, host: None }, g)
    }

    fn read(&mut self) -> Vec<Vec<u8>> {
        self.recv().unwrap()
    }

    fn recv(&mut self) -> io::Result<Vec<Vec<u8>>> {
        let mut buf = [0; 1024];
        let (n, peer) = self.socket.recv_from(&mut buf)?;
        assert!(peer.ip().is_loopback());
        self.host = Some(peer);
        // Inspect outgoing PEAK records independently of the host receiver.
        assert_eq!(n % 36, 0);
        let mut bytes = Vec::new();
        for r in buf[..n].chunks_exact(36) {
            assert_eq!(&r[..4], &[0, 36, 0, 0x80]);
            assert_eq!(&r[22..28], &[0, 0, 0, 0, 2, 0x23]);
            assert!((1..=8).contains(&r[21]));
            bytes.extend_from_slice(&r[28..28 + usize::from(r[21])]);
        }
        let mut packets = Vec::new();
        while !bytes.is_empty() {
            assert_eq!(bytes[0], 0xaa);
            let len = u16::from_le_bytes([bytes[1], bytes[2]]) as usize;
            assert!((18..=bytes.len()).contains(&len));
            packets.push(bytes.drain(..len).collect());
        }
        Ok(packets)
    }

    fn drain(&mut self) -> Vec<Vec<u8>> {
        self.socket.set_nonblocking(true).unwrap();
        let mut packets = Vec::new();
        loop {
            match self.recv() {
                Ok(batch) => packets.extend(batch),
                Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                Err(e) => panic!("loopback gateway receive: {e}"),
            }
        }
        self.socket.set_nonblocking(false).unwrap();
        packets
    }

    fn quiet(&self) {
        self.socket.set_nonblocking(true).unwrap();
        let mut buf = [0; 1024];
        assert_eq!(
            self.socket.recv_from(&mut buf).unwrap_err().kind(),
            ErrorKind::WouldBlock
        );
        self.socket.set_nonblocking(false).unwrap();
    }

    fn emit(&self, bytes: &[u8]) {
        self.socket.send_to(bytes, self.host.unwrap()).unwrap();
    }

    fn reply(&self, request: &[u8], payload: &[u8]) {
        let mut wire = Vec::new();
        peak::records(
            peak::RX,
            &packet(seq(request), REPLY, request[13], payload),
            &mut wire,
        );
        self.emit(&wire);
    }

    fn answer_query(&self, request: &[u8], position: u16) {
        match body(request) {
            [SET, ANGLE, 1] => self.reply(request, &[0, 1, 0, 0, 0, 0, 0, 0]),
            [SET, FOCUS, 0x15, 0] => self.reply(request, &motor_data(3, position.into())),
            other => panic!("unexpected query: {other:?}"),
        }
    }

    fn read_control(&mut self, position: u16) -> Vec<Vec<u8>> {
        loop {
            let batch = self.read();
            if !batch.iter().all(|p| p[3] == QUERY) {
                return batch;
            }
            for p in batch {
                self.answer_query(&p, position);
            }
        }
    }

    fn ready(&mut self, g: &mut Gimbal, position: u16) {
        let requests = self.read();
        assert_eq!(requests.len(), 2);
        assert_eq!(body(&requests[0]), &[SET, ANGLE, 1]);
        assert_eq!(body(&requests[1]), &[SET, FOCUS, 0x15, 0]);
        self.reply(&requests[1], &motor_data(3, position.into()));
        self.reply(&requests[0], &[0, 1, 0x85, 0xff, 1, 0, 32, 0]);
        let state = poll_until(g, |s| s.state == LinkState::Ready && s.motor.is_some());
        assert_eq!(state.state, LinkState::Ready);
        assert_eq!(
            state.attitude.unwrap().value,
            Attitude {
                pan_deg: -12.3,
                roll_deg: 0.1,
                tilt_deg: 3.2
            }
        );
        assert_eq!(state.motor.unwrap().value.position, position);
    }
}

fn poll_until(g: &mut Gimbal, condition: impl Fn(&Status) -> bool) -> Status {
    let deadline = Instant::now() + Duration::from_millis(200);
    loop {
        let status = g.poll().unwrap();
        if condition(&status) {
            return status;
        }
        assert!(
            Instant::now() < deadline,
            "loopback reply timeout: {status:?}"
        );
        thread::sleep(Duration::from_millis(1));
    }
}

fn motor_data(cal: u8, position: u32) -> Vec<u8> {
    let mut data = vec![0, 0x15, 0, cal];
    data.extend(position.to_le_bytes());
    data
}
fn lens() -> LensCalibration {
    LensCalibration {
        wide: LensPoint {
            position: 100,
            horizontal_fov_deg: 20.0,
        },
        mid: LensPoint {
            position: 600,
            horizontal_fov_deg: 8.0,
        },
        tele: LensPoint {
            position: 1000,
            horizontal_fov_deg: 4.0,
        },
    }
}
fn seq(bytes: &[u8]) -> u16 {
    u16::from_le_bytes([bytes[8], bytes[9]])
}
fn body(bytes: &[u8]) -> &[u8] {
    &bytes[12..bytes.len() - 4]
}
fn motion() -> Motion {
    Motion {
        captured_at: clock::now(),
        pan_dps: 5.0,
        tilt_dps: 1.0,
        zoom: None,
    }
}
fn assert_stop(packets: &[Vec<u8>]) {
    assert_eq!(packets.len(), 2);
    assert_eq!(body(&packets[0]), &[SET, SPEED, 0, 0, 0, 0, 0, 0, 0x88]);
    assert_eq!(body(&packets[1]), &[SET, SPEED, 0, 0, 0, 0, 0, 0, 0]);
}

#[test]
fn official_dji_figure_41_and_crc_resynchronization() {
    let example = [
        0xaa, 0x1a, 0, 3, 0, 0, 0, 0, 0x22, 0x11, 0xa2, 0x42, 0x0e, 0, 0x20, 0, 0x30, 0, 0x40, 0,
        1, 0x14, 0x7b, 0x40, 0x97, 0xbe,
    ];
    assert_eq!(packet(0x1122, 3, 0, &example[14..22]), example);
    let mut decoder = protocol::Decoder::default();
    let mut accepted = Vec::new();
    let mut bad_header = example;
    bad_header[1] = 0xff;
    let mut bad_body = example;
    bad_body[14] ^= 1;
    for chunk in [bad_header, bad_body, example].concat().chunks(7) {
        decoder.push(chunk, |p| accepted.push(p.to_vec()));
    }
    assert_eq!(accepted, [example]);
}

#[test]
fn peak_classic_records_filter_and_fragment_boundaries() {
    let mut wire = Vec::new();
    let sdk = packet(1, REPLY, ANGLE, &[0, 1, 0, 0, 0, 0, 0, 0]);
    peak::records(peak::RX, &sdk, &mut wire);
    assert_eq!(wire.len(), 36 * 4);
    assert_eq!(
        &wire[..28],
        &[
            0, 36, 0, 128, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 8, 0, 0, 0, 0, 2,
            0x22
        ]
    );
    assert_eq!(wire[3 * 36 + 21], 2);
    let mut decoder = protocol::Decoder::default();
    let mut packets = Vec::new();
    for (offset, val) in [
        (3, 0x81),
        (3, 0x90),
        (21, 9),
        (23, 1),
        (23, 2),
        (24, 0x80),
        (27, 0x23),
    ] {
        let mut bad = wire.clone();
        for r in bad.chunks_exact_mut(36) {
            r[offset] = val;
        }
        peak::decode(&bad, peak::RX, &mut decoder, |p| packets.push(p.to_vec()));
    }
    peak::decode(&wire[..wire.len() - 1], peak::RX, &mut decoder, |p| {
        packets.push(p.to_vec())
    });
    for r in wire.chunks(36) {
        peak::decode(r, peak::RX, &mut decoder, |p| packets.push(p.to_vec()));
    }
    assert_eq!(packets, [sdk]);
}

#[test]
fn peak_mixed_fifteen_record_datagram_preserves_classic_reply() {
    let sdk = packet(9, REPLY, ANGLE, &[0, 1, 0, 0, 0, 0, 0, 0]);
    let mut classic = Vec::new();
    peak::records(peak::RX, &sdk, &mut classic);
    let mut fd_crc = [0; 96];
    fd_crc[..4].copy_from_slice(&[0, 96, 0, 0x91]);
    let mut wire = classic[..36].to_vec();
    for _ in 0..11 {
        wire.extend(fd_crc);
    }
    wire.extend(&classic[36..]);
    let mut packets = Vec::new();
    let mut decoder = protocol::Decoder::default();
    let mut oversized = wire.clone();
    oversized.extend([0, 4, 0xff, 0x01]); // sixteenth record
    peak::decode(&oversized, peak::RX, &mut decoder, |p| {
        packets.push(p.to_vec())
    });
    peak::decode(&wire[..wire.len() - 2], peak::RX, &mut decoder, |p| {
        packets.push(p.to_vec())
    });
    assert!(packets.is_empty());
    peak::decode(&wire, peak::RX, &mut decoder, |p| packets.push(p.to_vec()));
    assert_eq!(packets, [sdk]);
}

#[test]
fn reject_ephemeral_feedback_port_for_field_routes() {
    let config = GatewayConfig {
        local: SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0),
        gateway: SocketAddrV4::new(Ipv4Addr::LOCALHOST, 55000),
    };
    assert_eq!(
        Gimbal::open(config, Limits::default(), None)
            .err()
            .unwrap()
            .kind(),
        ErrorKind::InvalidInput
    );
}

#[test]
fn calibrated_fov_both_directions_and_safe_ranges() {
    for reverse in [false, true] {
        let mut l = lens();
        if reverse {
            for p in [&mut l.wide, &mut l.mid, &mut l.tele] {
                p.position = 4095 - p.position;
            }
        }
        assert!(l.is_valid());
        for (p, t) in [(l.wide, 0.0), (l.mid, 0.75), (l.tele, 1.0)] {
            assert_eq!(l.fraction(p.position), Some(t));
            assert_eq!(l.step(p.position, t, 32), None);
        }
        assert_eq!(l.step(l.wide.position, -1.0, 32), None);
        assert_eq!(l.step(l.tele.position, 2.0, 32), None);
        assert_eq!(
            l.step(l.mid.position, 1.0, 32)
                .unwrap()
                .abs_diff(l.mid.position),
            32
        );
        assert_eq!(l.step(0, 0.5, 32), None);
        l.mid.position = l.wide.position;
        assert!(!l.is_valid());
    }
    let mut l = lens();
    l.mid.horizontal_fov_deg = f32::NAN;
    assert!(!l.is_valid());
    assert!(!Limits {
        max_zoom_step: 4095,
        ..Limits::default()
    }
    .valid());
    assert!(!Limits {
        max_pan_dps: f32::INFINITY,
        ..Limits::default()
    }
    .valid());
}

#[test]
fn loopback_latest_only_motion_fresh_zoom_and_manual_stop() {
    let time = clock::Frozen::start();
    let (mut gw, mut g) = VirtualGateway::open(Limits::default());
    assert!(g.arm().is_err());
    gw.ready(&mut g, 995);
    let before_arm = motion();
    g.arm().unwrap();
    assert!(g.command(before_arm).is_err());
    assert!(g.set_lens(None).is_err());
    time.advance(Duration::from_millis(1));
    g.command(Motion {
        pan_dps: 1.0,
        ..motion()
    })
    .unwrap();
    time.advance(Duration::from_millis(1));
    let latest = Motion {
        pan_dps: -300.0,
        tilt_dps: 200.0,
        zoom: Some(4.0),
        ..motion()
    };
    g.command(latest).unwrap();
    assert!(g.command(latest).is_err());
    gw.quiet();
    g.poll().unwrap();
    let sent = gw.read_control(995);
    assert_eq!(sent.len(), 2);
    assert_eq!(body(&sent[0]), &[SET, SPEED, 0xb0, 0xff, 0, 0, 60, 0, 0x88]);
    assert_eq!(body(&sent[1]), &[SET, FOCUS, 1, 0, 2, 0xe8, 3]); // capped at tele 1000
    assert_eq!(sent[1][3], 0); // motor set has no reply
    assert!(g.status().motor.is_none());
    let after_move = gw.read();
    let query = after_move.iter().find(|p| p[13] == FOCUS).unwrap();
    gw.reply(query, &motor_data(3, 997));
    poll_until(&mut g, |s| s.motor.is_some_and(|m| m.value.position == 997));
    // Deliberately queue both periodic feedback queries before the next speed packet.
    time.advance(Duration::from_millis(60));
    g.poll().unwrap();
    g.command(Motion {
        zoom: Some(0.0),
        ..motion()
    })
    .unwrap();
    g.poll().unwrap();
    let speed_only = gw.read_control(997);
    assert_eq!(speed_only.len(), 1); // previous step has not reached 1000
    assert_eq!(speed_only[0][13], SPEED);
    time.advance(Duration::from_millis(1));
    g.command(Motion {
        zoom: Some(0.0),
        ..motion()
    })
    .unwrap();
    g.stop().unwrap(); // discards unsent command
    assert_stop(&gw.read_control(997));
    assert!(g.command(motion()).is_err());
    assert_eq!(g.status().state, LinkState::Ready);
    g.shutdown().unwrap();
    gw.quiet();
}

#[test]
fn loopback_timeout_reconnect_rejects_old_session_and_requires_arm() {
    let (mut gw, mut g) = VirtualGateway::open(Limits {
        feedback_ttl: Duration::from_millis(100),
        ..Limits::default()
    });
    let old = gw.read();
    gw.reply(&old[0], &[0, 1, 0, 0, 0, 0, 0, 0]);
    poll_until(&mut g, |s| s.state == LinkState::Ready);
    g.arm().unwrap();
    let stale = motion();
    g.command(stale).unwrap();
    thread::sleep(Duration::from_millis(110));
    // Even a valid queued response cannot revive a paused service.
    gw.reply(&old[1], &motor_data(3, 500));
    assert_eq!(g.poll().unwrap_err().kind(), ErrorKind::TimedOut);
    assert_stop(&gw.read());
    assert_eq!(g.status().state, LinkState::Disconnected);
    assert!(g.status().motor.is_none());
    g.reconnect().unwrap();
    let new = gw.read();
    assert_ne!(seq(&old[0]), seq(&new[0]));
    gw.reply(&old[0], &[0, 1, 9, 0, 0, 0, 0, 0]);
    gw.reply(&old[1], &motor_data(3, 4000));
    assert_eq!(g.poll().unwrap().state, LinkState::Probing);
    assert!(g.arm().is_err());
    gw.reply(&new[0], &[0, 1, 10, 0, 0, 0, 0, 0]);
    let recovered = poll_until(&mut g, |s| s.state == LinkState::Ready);
    assert_eq!(recovered.attitude.unwrap().value.pan_deg, 1.0);
    assert!(recovered.motor.is_none());
    gw.quiet(); // recovery stays query-only while the operator owns the rig
    assert!(g.command(motion()).is_err());
    g.arm().unwrap();
    assert!(g.command(stale).is_err());
    g.shutdown().unwrap();
    assert_stop(&gw.read());
    gw.quiet();
}

#[test]
fn zoom_tolerance_stall_latch_and_operator_reset() {
    let time = clock::Frozen::start();
    let limits = Limits {
        zoom_step_timeout: Duration::from_millis(120),
        ..Limits::default()
    };
    let (mut gw, mut g) = VirtualGateway::open(limits);
    gw.ready(&mut g, 600);
    g.arm().unwrap();
    time.advance(Duration::from_millis(1));
    g.command(Motion {
        zoom: Some(1.0),
        ..motion()
    })
    .unwrap();
    let sent_at = clock::now();
    assert_eq!(
        g.poll().unwrap().zoom_step,
        ZoomStep::Pending {
            target: 632,
            sent_at
        }
    );
    assert_eq!(
        body(&gw.read_control(600)[1]),
        &[SET, FOCUS, 1, 0, 2, 0x78, 2]
    );
    for q in gw.read() {
        gw.answer_query(&q, 631);
    }
    let done = poll_until(&mut g, |s| s.zoom_step == ZoomStep::Idle);
    assert_eq!(done.motor.unwrap().value.position, 631);

    time.advance(Duration::from_millis(22));
    g.command(Motion {
        zoom: lens().fraction(632),
        ..motion()
    })
    .unwrap();
    g.poll().unwrap();
    assert_eq!(gw.read_control(631).len(), 1); // no repeated one-count correction
    time.advance(Duration::from_millis(22));
    g.command(Motion {
        zoom: Some(0.0),
        ..motion()
    })
    .unwrap();
    g.poll().unwrap();
    assert_eq!(
        body(&gw.read_control(631)[1]),
        &[SET, FOCUS, 1, 0, 2, 0x57, 2]
    ); // target 599
    let query = gw.read();
    for q in &query {
        gw.answer_query(q, 630);
    }
    assert!(matches!(
        poll_until(&mut g, |s| s.motor.is_some()).zoom_step,
        ZoomStep::Pending { target: 599, .. }
    ));
    time.advance(Duration::from_millis(120));
    g.command(Motion {
        zoom: Some(0.0),
        ..motion()
    })
    .unwrap();
    let stuck = g.poll().unwrap();
    assert_eq!(stuck.zoom_step, ZoomStep::TimedOut { target: 599 });
    assert_eq!(stuck.state, LinkState::Armed);
    let pan = gw.read_control(630);
    assert_eq!(pan.len(), 1);
    assert_eq!(body(&pan[0]), &[SET, SPEED, 50, 0, 0, 0, 10, 0, 0x88]);
    for q in gw.read() {
        gw.answer_query(&q, 599);
    }
    assert_eq!(
        poll_until(&mut g, |s| s.motor.is_some_and(|m| m.value.position == 599)).zoom_step,
        stuck.zoom_step
    );
    g.stop().unwrap();
    assert_eq!(g.status().zoom_step, stuck.zoom_step);
    g.set_lens(Some(lens())).unwrap();
    assert_eq!(g.status().zoom_step, ZoomStep::Idle);
}

#[test]
fn not_ready_angle_preserves_only_the_original_feedback_lease() {
    let time = clock::Frozen::start();
    let limits = Limits {
        feedback_ttl: Duration::from_millis(150),
        ..Limits::default()
    };
    let (mut gw, mut g) = VirtualGateway::open(limits);
    gw.ready(&mut g, 600);
    let last = g.status().attitude.unwrap();
    g.arm().unwrap();
    time.advance(Duration::from_millis(50));
    g.poll().unwrap();
    let qs = gw.read();
    let mut wire = Vec::new();
    for q in qs {
        let payload = if q[13] == ANGLE {
            vec![0, 0, 0, 0, 0, 0, 0, 0]
        } else {
            motor_data(3, 601)
        };
        peak::records(
            peak::RX,
            &packet(seq(&q), REPLY, q[13], &payload),
            &mut wire,
        );
    }
    gw.emit(&wire);
    let status = poll_until(&mut g, |s| s.motor.is_some_and(|m| m.value.position == 601));
    assert_eq!(status.state, LinkState::Armed);
    let retained = status.attitude.unwrap();
    assert_eq!(retained.requested_at, last.requested_at);
    assert_eq!(retained.received_at, last.received_at);
    time.advance(Duration::from_millis(100));
    assert_eq!(g.poll().unwrap_err().kind(), ErrorKind::TimedOut);
    assert_stop(&gw.read_control(601));
}

#[test]
fn loopback_motion_expiry_drop_and_no_buffered_replay() {
    let (mut gw, mut g) = VirtualGateway::open(Limits {
        command_ttl: Duration::from_millis(30),
        ..Limits::default()
    });
    gw.ready(&mut g, 500);
    g.arm().unwrap();
    g.command(motion()).unwrap();
    thread::sleep(Duration::from_millis(35));
    assert_eq!(g.poll().unwrap().state, LinkState::Ready);
    assert_stop(&gw.read());
    let post_stop = gw.read();
    assert!(post_stop
        .iter()
        .all(|p| matches!(body(p), [SET, ANGLE, 1] | [SET, FOCUS, 0x15, 0])));
    g.arm().unwrap();
    g.command(motion()).unwrap();
    drop(g);
    assert_stop(&gw.read());
    gw.quiet();
}

#[test]
fn feedback_requires_exact_query_type_crc_seq_calibration_and_range() {
    let (mut gw, mut g) = VirtualGateway::open(Limits::default());
    let req = gw.read();
    let att = &[0, 1, 0, 0, 0, 0, 0, 0];
    for (kind, id, seq_no) in [
        (0, ANGLE, seq(&req[0])),
        (REPLY, ANGLE, seq(&req[1])),
        (REPLY, 0x08, seq(&req[0])),
    ] {
        let mut wire = Vec::new();
        peak::records(peak::RX, &packet(seq_no, kind, id, att), &mut wire);
        gw.emit(&wire);
    }
    let mut wire = Vec::new();
    let mut damaged = packet(seq(&req[0]), REPLY, ANGLE, att);
    damaged[14] ^= 1;
    peak::records(peak::RX, &damaged, &mut wire);
    gw.emit(&wire);
    assert!(g.poll().unwrap().attitude.is_none());
    gw.reply(&req[1], &motor_data(3, 65536));
    gw.reply(&req[0], att);
    let s = poll_until(&mut g, |s| s.state == LinkState::Ready);
    assert_eq!(s.state, LinkState::Ready);
    assert!(s.motor.is_none());
    let next = gw.read();
    gw.reply(
        next.iter().find(|p| p[13] == FOCUS).unwrap(),
        &motor_data(2, 500),
    );
    assert!(
        !poll_until(&mut g, |s| s.motor.is_some())
            .motor
            .unwrap()
            .value
            .calibrated
    );
    g.arm().unwrap();
    g.command(Motion {
        zoom: Some(1.0),
        ..motion()
    })
    .unwrap();
    g.poll().unwrap();
    let sent = gw.read();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0][13], SPEED);
    g.command(Motion {
        pan_dps: f32::NAN,
        ..motion()
    })
    .unwrap_err();
    assert_stop(&gw.read());
}

#[test]
fn loopback_motor_loss_keeps_pan_and_new_feedback_allows_a_bounded_step() {
    let limits = Limits {
        feedback_ttl: Duration::from_millis(150),
        ..Limits::default()
    };
    let (mut gw, mut g) = VirtualGateway::open(limits);
    gw.ready(&mut g, 500);
    let mut motor_query = None;
    let deadline = Instant::now() + Duration::from_millis(350);
    // The RS keeps answering angle queries while its focus motor is offline.
    while g.poll().unwrap().motor.is_some() {
        for p in gw.drain() {
            match body(&p) {
                [SET, ANGLE, 1] => gw.reply(&p, &[0, 1, 0, 0, 0, 0, 0, 0]),
                [SET, FOCUS, 0x15, 0] => motor_query = Some(p),
                other => panic!("unexpected command: {other:?}"),
            }
        }
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(2));
    }
    assert!(g.status().attitude.is_some());
    g.arm().unwrap();
    g.command(Motion {
        zoom: Some(1.0),
        ..motion()
    })
    .unwrap();
    g.poll().unwrap();
    // Drain any due queries as well as the pan motion. No absolute move on stale data.
    let mut sent_speed = false;
    while !sent_speed {
        for p in gw.read() {
            match body(&p) {
                [SET, ANGLE, 1] => gw.reply(&p, &[0, 1, 0, 0, 0, 0, 0, 0]),
                [SET, FOCUS, 0x15, 0] => motor_query = Some(p),
                [SET, SPEED, ..] => sent_speed = true,
                other => panic!("unexpected motion: {other:?}"),
            }
        }
    }
    gw.reply(&motor_query.unwrap(), &motor_data(3, 600));
    poll_until(&mut g, |s| s.motor.is_some_and(|m| m.value.position == 600));
    thread::sleep(Duration::from_millis(22));
    g.command(Motion {
        zoom: Some(0.0),
        ..motion()
    })
    .unwrap();
    g.poll().unwrap();
    loop {
        let batch = gw.read();
        if let Some(step) = batch.iter().find(|p| body(p).starts_with(&[SET, FOCUS, 1])) {
            assert_eq!(body(step), &[SET, FOCUS, 1, 0, 2, 0x38, 2]); // 600 - 32
            break;
        }
    }
}
