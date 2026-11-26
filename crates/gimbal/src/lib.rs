//! Single-owner, nonblocking DJI RS camera control over a PEAK UDP gateway.
//! See API.md for wiring, polling deadlines, and the installation limits.
pub mod ble;
mod lens;
mod peak;
mod protocol;

pub use lens::{LensCalibration, LensPoint};
use peak::Peak;
use protocol::{packet, speed, ANGLE, FOCUS, QUERY, REPLY, SET, SPEED};
use std::hash::{BuildHasher, RandomState};
use std::io::{self, ErrorKind};
use std::net::SocketAddrV4;
use std::sync::{
    atomic::{AtomicU16, Ordering},
    OnceLock,
};
use std::time::{Duration, Instant, SystemTime};

#[cfg(not(test))]
mod clock {
    use super::{Instant, SystemTime};
    pub(super) fn now() -> Instant {
        Instant::now()
    }
    pub(super) fn wall() -> SystemTime {
        SystemTime::now()
    }
}
#[cfg(test)]
use tests::clock;

#[derive(Clone, Copy, Debug)]
pub struct GatewayConfig {
    pub local: SocketAddrV4,
    pub gateway: SocketAddrV4,
}

#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub max_pan_dps: f32,
    pub max_tilt_dps: f32,
    pub max_zoom_step: u16,
    pub zoom_tolerance: u16,
    pub zoom_step_timeout: Duration,
    pub command_ttl: Duration,
    pub feedback_ttl: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self::DEFAULT
    }
}

impl Limits {
    const DEFAULT: Self = Self {
        max_pan_dps: 8.0,
        max_tilt_dps: 6.0,
        max_zoom_step: 32,
        zoom_tolerance: 1,
        zoom_step_timeout: Duration::from_millis(750),
        command_ttl: Duration::from_millis(180),
        feedback_ttl: Duration::from_millis(300),
    };

    fn valid(&self) -> bool {
        [self.max_pan_dps, self.max_tilt_dps]
            .iter()
            .all(|&x| x > 0.0 && x <= 360.0)
            && (1..=128).contains(&self.max_zoom_step)
            && self.zoom_tolerance <= self.max_zoom_step
            && !self.zoom_step_timeout.is_zero()
            && (Duration::from_millis(20)..=Duration::from_millis(450)).contains(&self.command_ttl)
            && (Duration::from_millis(50)..=Duration::from_millis(500)).contains(&self.feedback_ttl)
    }

    fn zoom_tolerance_for(&self, distance: u16) -> u16 {
        self.zoom_tolerance.min(distance.saturating_sub(1))
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Motion {
    pub captured_at: Instant,
    pub pan_dps: f32,
    pub tilt_dps: f32,
    pub zoom: Option<f32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkState {
    Probing,
    Ready,
    Armed,
    Disconnected,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Attitude {
    pub pan_deg: f32,
    pub roll_deg: f32,
    pub tilt_deg: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Motor {
    pub position: u16,
    pub calibrated: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ZoomStep {
    Idle,
    Pending { target: u16, sent_at: Instant },
    TimedOut { target: u16 },
}

impl ZoomStep {
    fn expire(&mut self, now: Instant, timeout: Duration) {
        if let Self::Pending { target, sent_at } = *self {
            if now.duration_since(sent_at) >= timeout {
                *self = Self::TimedOut { target };
            }
        }
    }

    fn confirm_position(
        &mut self,
        tolerance: u16,
        feedback_after: impl FnOnce(Instant) -> Option<u16>,
    ) {
        if let Self::Pending { target, sent_at } = *self {
            if feedback_after(sent_at).is_some_and(|p| p.abs_diff(target) <= tolerance) {
                *self = Self::Idle;
            }
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Sample<T> {
    pub value: T,
    pub requested_at: Instant,
    pub received_at: Instant,
}

#[derive(Clone, Copy, Debug)]
pub struct Status {
    pub state: LinkState,
    pub attitude: Option<Sample<Attitude>>,
    pub motor: Option<Sample<Motor>>,
    pub zoom_step: ZoomStep,
    pub last_motion_sent_at: Option<Instant>,
}

fn next_seq() -> u16 {
    // Reopen must not restart at the same sequence. A randomized process seed
    // also reduces collisions with packets remaining after an app restart.
    static SEQUENCE: OnceLock<AtomicU16> = OnceLock::new();
    SEQUENCE
        .get_or_init(|| AtomicU16::new(RandomState::new().hash_one(()) as u16))
        .fetch_add(1, Ordering::Relaxed)
}

fn speed_packet(pan: i16, tilt: i16, take: bool) -> Vec<u8> {
    packet(next_seq(), 0, SPEED, &speed(pan, tilt, take))
}

#[derive(Clone, Copy)]
struct Request {
    seq: u16,
    at: Instant,
}

struct Query<T> {
    pending: Option<Request>,
    sample: Option<Sample<T>>,
}

impl<T> Default for Query<T> {
    fn default() -> Self {
        Self {
            pending: None,
            sample: None,
        }
    }
}

impl<T: Copy> Query<T> {
    fn fresh(&self, now: Instant, ttl: Duration) -> Option<Sample<T>> {
        self.sample
            .filter(|s| now.duration_since(s.requested_at) < ttl)
    }

    fn issue(&mut self, now: Instant, ttl: Duration, id: u8, data: &[u8]) -> Option<Vec<u8>> {
        let interval = (ttl / 3).min(Duration::from_millis(50));
        if let Some(pending) = self.pending {
            if now.duration_since(pending.at) < ttl / 2 {
                return None;
            }
        } else if self
            .sample
            .is_some_and(|s| now.duration_since(s.requested_at) < interval)
        {
            return None;
        }
        let seq = next_seq();
        self.pending = Some(Request { seq, at: now });
        Some(packet(seq, QUERY, id, data))
    }

    fn reply(&mut self, seq: u16, now: Instant, ttl: Duration, value: Option<T>) {
        if let Some(request) = self.pending.filter(|r| r.seq == seq) {
            self.pending = None;
            self.sample = value
                .filter(|_| now.duration_since(request.at) < ttl)
                .map(|value| Sample {
                    value,
                    requested_at: request.at,
                    received_at: now,
                });
        }
    }

    fn not_ready(&mut self, seq: u16) {
        if self.pending.is_some_and(|r| r.seq == seq) {
            self.pending = None;
            // Neither replace the last valid sample nor refresh its original age.
        }
    }
}

#[derive(Default)]
struct Feedback {
    angle: Query<Attitude>,
    motor: Query<Motor>,
}

impl Feedback {
    fn accept(&mut self, bytes: &[u8], now: Instant, ttl: Duration) {
        if bytes[3] & REPLY == 0 || bytes[12] != SET {
            return;
        }
        let seq = u16::from_le_bytes([bytes[8], bytes[9]]);
        let data = &bytes[14..bytes.len() - 4];
        match bytes[13] {
            ANGLE => {
                let value = match data {
                    [0, 0] | [0, 0, _, _, _, _, _, _] => {
                        self.angle.not_ready(seq);
                        return;
                    }
                    [0, 1, y0, y1, r0, r1, p0, p1] => {
                        let deg = |a, b| f32::from(i16::from_le_bytes([a, b])) / 10.0;
                        Some(Attitude {
                            pan_deg: deg(*y0, *y1),
                            roll_deg: deg(*r0, *r1),
                            tilt_deg: deg(*p0, *p1),
                        })
                    }
                    _ => None,
                };
                self.angle.reply(seq, now, ttl, value);
            }
            FOCUS => {
                let value = match data {
                    [0, 0x15, 0, cal @ 1..=3, a, b, c, d] => {
                        let pos = u32::from_le_bytes([*a, *b, *c, *d]);
                        (pos <= 4095).then_some(Motor {
                            position: pos as u16,
                            calibrated: *cal == 3,
                        })
                    }
                    _ => None,
                };
                self.motor.reply(seq, now, ttl, value);
            }
            _ => (),
        }
    }
}

pub struct Gimbal {
    config: GatewayConfig,
    limits: Limits,
    lens: Option<LensCalibration>,
    link: Option<Peak>,
    state: LinkState,
    opened_at: Instant,
    last_service: SystemTime,
    armed_at: Option<Instant>,
    last_frame: Option<Instant>,
    pending_motion: Option<Motion>,
    last_motion_sent_at: Option<Instant>,
    zoom_step: ZoomStep,
    feedback: Feedback,
}

impl Gimbal {
    pub fn open(
        config: GatewayConfig,
        limits: Limits,
        lens: Option<LensCalibration>,
    ) -> io::Result<Self> {
        if !limits.valid() || lens.is_some_and(|l| !l.is_valid()) {
            return Err(io::Error::new(
                ErrorKind::InvalidInput,
                "invalid motion limits or lens anchors",
            ));
        }
        if config.gateway.port() == 0
            || config.gateway.ip().is_unspecified()
            || config.gateway.ip().is_multicast()
            || config.gateway.ip().is_broadcast()
        {
            return Err(io::Error::new(
                ErrorKind::InvalidInput,
                "a unicast gateway endpoint is required",
            ));
        }
        if config.local.port() == 0
            && !(config.local.ip().is_loopback() && config.gateway.ip().is_loopback())
        {
            return Err(io::Error::new(
                ErrorKind::InvalidInput,
                "fixed local UDP feedback port required",
            ));
        }
        let link = Peak::open(config)?;
        let mut session = Self {
            config,
            limits,
            lens,
            link: Some(link),
            state: LinkState::Probing,
            opened_at: clock::now(),
            armed_at: None,
            last_frame: None,
            zoom_step: ZoomStep::Idle,
            last_service: clock::wall(),
            pending_motion: None,
            last_motion_sent_at: None,
            feedback: Feedback::default(),
        };
        session.poll()?;
        Ok(session)
    }

    fn socket(&self) -> io::Result<&Peak> {
        self.link
            .as_ref()
            .ok_or_else(|| io::Error::new(ErrorKind::NotConnected, "reconnect required"))
    }

    fn send_zero_release(&self) -> io::Result<()> {
        self.socket()?
            .send(&[speed_packet(0, 0, true), speed_packet(0, 0, false)])
    }

    fn disconnect(&mut self) {
        if self.armed_at.is_some() {
            let _ = self.send_zero_release();
        }
        self.link = None;
        self.state = LinkState::Disconnected;
        self.armed_at = None;
        self.last_frame = None;
        self.pending_motion = None;
        self.last_motion_sent_at = None;
        self.cancel_pending_zoom();
        self.feedback = Feedback::default();
    }

    fn send(&mut self, packets: &[Vec<u8>]) -> io::Result<()> {
        let result = self.socket()?.send(packets);
        if result.is_err() {
            self.disconnect();
        }
        result
    }

    fn cancel_pending_zoom(&mut self) {
        if matches!(self.zoom_step, ZoomStep::Pending { .. }) {
            self.zoom_step = ZoomStep::Idle;
        }
    }

    fn update_zoom_step(&mut self, now: Instant) {
        self.zoom_step.expire(now, self.limits.zoom_step_timeout);
        let tolerance = self.limits.zoom_tolerance_for(self.limits.max_zoom_step);
        self.zoom_step.confirm_position(tolerance, |sent_at| {
            self.feedback
                .motor
                .fresh(now, self.limits.feedback_ttl)
                .filter(|s| s.value.calibrated && s.requested_at >= sent_at)
                .map(|s| s.value.position)
        });
    }

    fn deadlines(&mut self, now: Instant) -> io::Result<()> {
        self.socket()?;
        // Darwin uptime clocks can omit sleep. Also require continuous service
        // on the wall clock; a backward adjustment is a safe disconnect.
        let wall = clock::wall();
        let gap = wall
            .duration_since(self.last_service)
            .unwrap_or(Duration::MAX);
        self.last_service = wall;
        if gap >= self.limits.feedback_ttl {
            self.disconnect();
            return Err(io::Error::new(
                ErrorKind::TimedOut,
                "wall clock discontinuity; reconnect required",
            ));
        }
        let last_contact = self
            .feedback
            .angle
            .sample
            .map_or(self.opened_at, |s| s.requested_at);
        if now.duration_since(last_contact) >= self.limits.feedback_ttl {
            self.disconnect();
            return Err(io::Error::new(
                ErrorKind::TimedOut,
                "no fresh RS attitude reply",
            ));
        }
        if self.last_frame.or(self.armed_at).is_some_and(|t| {
            now.duration_since(t) >= self.limits.command_ttl || gap >= self.limits.command_ttl
        }) {
            self.stop()?;
        }
        Ok(())
    }

    pub fn poll(&mut self) -> io::Result<Status> {
        let now = clock::now();
        self.deadlines(now)?;
        let ttl = self.limits.feedback_ttl;
        let result = self
            .link
            .as_mut()
            .unwrap()
            .receive(|p| self.feedback.accept(p, now, ttl));
        if let Err(e) = result {
            self.disconnect();
            return Err(e);
        }
        if self.feedback.angle.fresh(now, ttl).is_some() {
            if self.state == LinkState::Probing {
                self.state = LinkState::Ready;
            }
        } else if self.state != LinkState::Probing {
            self.disconnect();
            return Err(io::Error::new(
                ErrorKind::InvalidData,
                "RS attitude unavailable",
            ));
        }
        self.update_zoom_step(now);
        if self
            .last_motion_sent_at
            .is_none_or(|t| now.duration_since(t) >= Duration::from_millis(20))
        {
            if let Some(cmd) = self.pending_motion.take() {
                self.transmit_motion(cmd, clock::now())?;
            }
        }
        let requested_at = clock::now();
        let angle = self.feedback.angle.issue(requested_at, ttl, ANGLE, &[1]);
        let motor = self
            .feedback
            .motor
            .issue(requested_at, ttl, FOCUS, &[0x15, 0]);
        let packets: Vec<_> = angle.into_iter().chain(motor).collect();
        if !packets.is_empty() {
            self.send(&packets)?;
        }
        Ok(self.status())
    }

    pub fn status(&self) -> Status {
        let now = clock::now();
        let ttl = self.limits.feedback_ttl;
        Status {
            state: self.state,
            attitude: self.feedback.angle.fresh(now, ttl),
            motor: self.feedback.motor.fresh(now, ttl),
            zoom_step: self.zoom_step,
            last_motion_sent_at: self.last_motion_sent_at,
        }
    }

    pub fn arm(&mut self) -> io::Result<()> {
        let now = clock::now();
        self.deadlines(now)?;
        if self.state != LinkState::Ready
            || self
                .feedback
                .angle
                .fresh(now, self.limits.feedback_ttl)
                .is_none()
        {
            return Err(io::Error::new(
                ErrorKind::PermissionDenied,
                "fresh attitude and explicit start required",
            ));
        }
        self.state = LinkState::Armed;
        self.armed_at = Some(now);
        Ok(())
    }

    pub fn command(&mut self, cmd: Motion) -> io::Result<()> {
        let now = clock::now();
        self.deadlines(now)?;
        let armed = self
            .armed_at
            .ok_or_else(|| io::Error::new(ErrorKind::PermissionDenied, "gimbal is disarmed"))?;
        if cmd.captured_at <= self.last_frame.unwrap_or(armed)
            || cmd.captured_at > now
            || now.duration_since(cmd.captured_at) >= self.limits.command_ttl
        {
            return Err(io::Error::new(
                ErrorKind::InvalidInput,
                "old, duplicate, or future frame",
            ));
        }
        if !cmd.pan_dps.is_finite()
            || !cmd.tilt_dps.is_finite()
            || cmd.zoom.is_some_and(|z| !z.is_finite())
        {
            self.stop()?;
            return Err(io::Error::new(ErrorKind::InvalidInput, "nonfinite motion"));
        }
        self.last_frame = Some(cmd.captured_at);
        self.pending_motion = Some(cmd);
        Ok(())
    }

    fn transmit_motion(&mut self, cmd: Motion, now: Instant) -> io::Result<()> {
        self.deadlines(now)?;
        if self.state != LinkState::Armed {
            return Ok(());
        }
        let quantize = |dps: f32, max: f32| {
            let bound = (max * 10.0).floor() as i16;
            ((dps.clamp(-max, max) * 10.0).round() as i16).clamp(-bound, bound)
        };
        let pan = quantize(cmd.pan_dps, self.limits.max_pan_dps);
        let tilt = quantize(cmd.tilt_dps, self.limits.max_tilt_dps);
        let mut packets = vec![speed_packet(pan, tilt, true)];
        let mut target = None;
        if let (ZoomStep::Idle, Some(z), Some(lens), Some(m)) = (
            self.zoom_step,
            cmd.zoom,
            self.lens,
            self.feedback.motor.fresh(now, self.limits.feedback_ttl),
        ) {
            if m.value.calibrated {
                target = lens
                    .step(m.value.position, z, self.limits.max_zoom_step)
                    .filter(|p| {
                        p.abs_diff(m.value.position)
                            > self.limits.zoom_tolerance_for(self.limits.max_zoom_step)
                    });
            }
        }
        if let Some(pos) = target {
            let [lo, hi] = pos.to_le_bytes();
            packets.push(packet(next_seq(), 0, FOCUS, &[1, 0, 2, lo, hi]));
        }
        self.send(&packets)?;
        self.last_motion_sent_at = Some(now);
        if let Some(target) = target {
            self.zoom_step = ZoomStep::Pending {
                target,
                sent_at: now,
            };
            // Invalidate any query made before the absolute move was sent.
            self.feedback.motor = Query::default();
        }
        Ok(())
    }

    pub fn stop(&mut self) -> io::Result<()> {
        if self.armed_at.is_none() {
            return Ok(());
        }
        let result = self.send_zero_release();
        self.armed_at = None;
        if let Err(e) = result {
            self.disconnect();
            return Err(e);
        }
        self.state = LinkState::Ready;
        self.last_frame = None;
        self.pending_motion = None;
        self.last_motion_sent_at = None;
        self.cancel_pending_zoom();
        self.feedback.motor = Query::default();
        Ok(())
    }

    /// Install the three manually measured, margin-trimmed anchor points.
    pub fn set_lens(&mut self, lens: Option<LensCalibration>) -> io::Result<()> {
        if self.armed_at.is_some() {
            return Err(io::Error::new(
                ErrorKind::PermissionDenied,
                "stop before changing lens",
            ));
        }
        if lens.is_some_and(|l| !l.is_valid()) {
            return Err(io::Error::new(
                ErrorKind::InvalidInput,
                "invalid lens anchors",
            ));
        }
        self.lens = lens;
        self.zoom_step = ZoomStep::Idle;
        self.feedback.motor = Query::default();
        Ok(())
    }

    pub fn reconnect(&mut self) -> io::Result<()> {
        self.stop()?;
        self.disconnect();
        self.link = Some(Peak::open(self.config)?);
        self.state = LinkState::Probing;
        self.opened_at = clock::now();
        self.last_service = clock::wall();
        self.poll().map(|_| ())
    }

    pub fn shutdown(mut self) -> io::Result<()> {
        let result = self.stop();
        self.disconnect();
        result
    }
}

impl Drop for Gimbal {
    fn drop(&mut self) {
        self.disconnect();
    }
}

#[cfg(test)]
mod tests;
