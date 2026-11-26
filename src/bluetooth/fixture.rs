//! Isolated application acceptance transport. Compiled only for the fixture binary.
use super::{Operation, Port};
use crate::tracking::CONTROL_AGE;
use autoptz_gimbal::{
    ble::{BleDevice, BleMotorSample, BleState, BleStatus, RawRates, MAX_RAW_RATE},
    Limits, ZoomStep,
};
use serde_json::{json, Value};
use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

pub(crate) const DEVICE: &str = "4a960000-0000-4000-8000-000000000001";
pub(crate) fn inject_video_fault(
    dir: &Path,
    frame: &mut Option<std::sync::Arc<autoptz_video::Frame>>,
    previous: Option<(u64, Instant)>,
) {
    let (Some(f), Some((seq, at))) = (frame.as_ref(), previous) else {
        return;
    };
    let Ok(fault) = fs::read_to_string(dir.join("fixture-video-fault")) else {
        return;
    };
    let (seq, received_at) = match fault.as_str() {
        "turn" => (f.seq, f.received_at),
        "freeze" => (seq, at),
        "duplicate" => (seq, at + std::time::Duration::from_micros(1)),
        "reverse" => (seq.saturating_sub(1), f.received_at),
        "time-reversed" => (seq + 1, at),
        "future" => (seq + 1, Instant::now() + std::time::Duration::from_secs(1)),
        _ => return,
    };
    let mut people = f.people.clone();
    if fault == "turn" {
        if let Some(width) = people.first_mut().and_then(|p| p.shoulders.as_mut()) {
            *width *= 0.86;
        }
    }
    *frame = Some(std::sync::Arc::new(autoptz_video::Frame {
        source: f.source,
        seq,
        received_at,
        image: f.image.clone(),
        people,
    }));
}
pub(crate) struct Fixture {
    dir: PathBuf,
    state: BleStatus,
    start: Instant,
    raw: RawRates,
    motion_until: Option<Instant>,
    last_frame: Option<Instant>,
    stop_since: Option<Instant>,
    positions: [u16; 3],
    ring_input: String,
    queued_zoom: Option<(i16, Instant)>,
    last_zoom_sent: Option<Instant>,
    pending_distance: u16,
}
impl Fixture {
    pub(super) fn new(dir: &Path) -> Self {
        Self {
            dir: dir.into(),
            state: BleStatus::default(),
            start: Instant::now(),
            raw: RawRates::default(),
            motion_until: None,
            last_frame: None,
            stop_since: None,
            positions: [300, 2350, 700],
            ring_input: String::new(),
            queued_zoom: None,
            last_zoom_sent: None,
            pending_distance: 0,
        }
    }
    fn record(&self, event: &str, data: Value) -> io::Result<()> {
        let mut log = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.dir.join("fixture.jsonl"))?;
        let mut line =
            json!({"event":event,"data":data, "us": self.start.elapsed().as_micros() as u64})
                .to_string();
        line.push('\n');
        log.write_all(line.as_bytes())
    }
    fn disconnect(&mut self, error: Option<String>) {
        self.motion_until = None;
        self.last_frame = None;
        self.stop_since = None;
        self.raw = RawRates::default();
        self.queued_zoom = None;
        self.last_zoom_sent = None;
        self.state = BleStatus {
            state: BleState::Disconnected,
            error,
            ..BleStatus::default()
        };
    }
    fn stop(&mut self, at: Instant) {
        self.queued_zoom = None;
        if self.motion_until.take().is_some() {
            self.stop_since.get_or_insert(at);
        }
        self.last_frame = None;
        if self.state.state == BleState::Armed {
            self.state.state = BleState::Ready;
        }
    }
    fn advance(&mut self, at: Instant) -> io::Result<()> {
        if matches!(self.state.state, BleState::Ready | BleState::Armed) {
            // The fixture ring and optical coupling belong to the simulated hardware.
            // Neither a calibrated range nor the requested target is a position report.
            if let Ok(input) = fs::read_to_string(self.dir.join("fixture-ring")) {
                if self.ring_input != input {
                    let (_, positions): (u64, [u16; 3]) = serde_json::from_str(&input)?;
                    self.positions = positions;
                    self.ring_input = input;
                }
            }
            self.state.zoom.writable = !self.dir.join("fixture-no-zoom-write").exists();
            let feedback = !self.dir.join("fixture-no-zoom-feedback").exists()
                && (self.state.zoom.step == ZoomStep::Idle
                    || !self.dir.join("fixture-drop-step-reply").exists());
            if let ZoomStep::Pending { target, sent_at } = self.state.zoom.step {
                let reply_delay = if self.dir.join("fixture-stale-zoom-poll").exists() {
                    140
                } else {
                    40
                };
                if at.duration_since(sent_at) >= Limits::default().zoom_step_timeout {
                    self.state.zoom.step = ZoomStep::TimedOut { target };
                } else if feedback
                    && at.duration_since(sent_at) >= Duration::from_millis(reply_delay)
                {
                    if let Some(cal) = self.state.zoom.calibration {
                        let channel = usize::from(cal.channel);
                        let from = self.positions[channel];
                        // Model a ring that stops one encoder count before the requested
                        // target. An unchanged position must never complete a one-count move.
                        let offset = self.dir.join("fixture-short-settle").exists();
                        let measured = if offset && target < from {
                            target + 1
                        } else if offset && target > from {
                            target - 1
                        } else {
                            target
                        };
                        let tolerance = Limits::default()
                            .zoom_tolerance
                            .min(self.pending_distance.saturating_sub(1));
                        if measured.abs_diff(target) <= tolerance {
                            self.positions[channel] = measured;
                            self.state.zoom.step = ZoomStep::Idle;
                            self.record(
                                "zoom_feedback",
                                json!({"channel":cal.channel,"position":measured,"target":target}),
                            )?;
                        }
                    }
                }
            }
            self.state.zoom.samples = self.positions.map(|position| {
                feedback.then_some(BleMotorSample {
                    position,
                    a: 1,
                    b: 4095,
                    received_at: at,
                })
            });
        }
        if self.motion_until.is_some_and(|until| at >= until) {
            let was_armed = self.state.state == BleState::Armed;
            self.stop(at);
            if was_armed {
                self.record("watchdog_release", Value::Null)?;
            }
        }
        if let Some(since) = self.stop_since {
            let age = at.saturating_duration_since(since);
            if age >= CONTROL_AGE {
                self.disconnect(Some("BLE zero-speed write was backpressured".into()));
                self.record("zero_expired", Value::Null)?;
            } else if age >= Duration::from_millis(20)
                && !self.dir.join("fixture-hold-zero").exists()
            {
                self.raw = RawRates::default();
                self.stop_since = None;
                self.record("zero_submitted", Value::Null)?;
            }
        }
        self.transmit_zoom(at)
    }
    fn require_ready(&self, consent: bool) -> io::Result<()> {
        if self.state.state == BleState::Ready
            && self.stop_since.is_none()
            && self.motion_until.is_none()
            && (!consent || self.state.motion_confirmed)
        {
            Ok(())
        } else {
            Err(io::Error::other(
                "fresh idle BLE session and operator confirmation required",
            ))
        }
    }
    fn validate(raw: RawRates) -> io::Result<()> {
        if [raw.pan, raw.tilt]
            .iter()
            .all(|v| (-MAX_RAW_RATE..=MAX_RAW_RATE).contains(v))
        {
            Ok(())
        } else {
            Err(io::Error::other("BLE raw rate outside -20..20"))
        }
    }
    fn zoom_target(&self, step: i16) -> io::Result<(u8, u16, u16)> {
        let z = &self.state.zoom;
        if z.step != ZoomStep::Idle {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "zoom step outstanding or timed out",
            ));
        }
        let cal = z
            .calibration
            .ok_or_else(|| io::Error::other("missing zoom calibration"))?;
        let sample = z.samples[usize::from(cal.channel)].ok_or_else(|| {
            io::Error::new(io::ErrorKind::WouldBlock, "fresh motor feedback required")
        })?;
        let bounds = cal.wide.min(cal.tele)..=cal.wide.max(cal.tele);
        if !z.writable || !bounds.contains(&sample.position) || step.unsigned_abs() > 32 {
            return Err(io::Error::other("invalid motor step or range"));
        }
        let sign = if cal.tele > cal.wide { 1 } else { -1 };
        let target = (i32::from(sample.position) + sign * i32::from(step))
            .clamp(i32::from(*bounds.start()), i32::from(*bounds.end()))
            as u16;
        Ok((cal.channel, sample.position, target))
    }
    fn queue_zoom(&mut self, step: i16, until: Instant) -> io::Result<()> {
        if let Err(e) = self.zoom_target(step) {
            if e.kind() == io::ErrorKind::WouldBlock {
                self.record("zoom_busy", json!(e.to_string()))?;
            }
            return Err(e);
        }
        self.queued_zoom = Some((step, until));
        Ok(())
    }
    fn transmit_zoom(&mut self, at: Instant) -> io::Result<()> {
        let Some((step, until)) = self.queued_zoom else {
            return Ok(());
        };
        if at >= until {
            self.queued_zoom = None;
            return Ok(());
        }
        if self
            .last_zoom_sent
            .is_some_and(|prev| at.duration_since(prev) < Duration::from_millis(100))
        {
            return Ok(());
        }
        self.queued_zoom = None;
        if let Ok((channel, from, target)) = self.zoom_target(step) {
            if from != target {
                self.state.zoom.step = ZoomStep::Pending {
                    target,
                    sent_at: at,
                };
                self.pending_distance = from.abs_diff(target);
                self.last_zoom_sent = Some(at);
                self.record(
                    "zoom_write",
                    json!({"channel":channel,"from":from,"target":target,"step":step,
                    "sent_us":at.duration_since(self.start).as_micros() as u64}),
                )?;
            }
        }
        Ok(())
    }
}
impl Port for Fixture {
    fn fixture_optical_zoom(&self) -> Option<f32> {
        // Only channel 1 is mechanically coupled to this fixture's zoom ring.
        Some(((2700.0 - f32::from(self.positions[1])) / 1000.).clamp(0., 1.))
    }
    fn fixture_rates(&self) -> RawRates {
        RawRates {
            pan: if self.dir.join("fixture-pan-reversed").exists() {
                -self.raw.pan
            } else {
                self.raw.pan
            },
            tilt: self.raw.tilt,
        }
    }
    fn perform(&mut self, op: Operation<'_>) -> io::Result<()> {
        let now = Instant::now();
        self.advance(now)?;
        let motion = |raw: RawRates| json!({"pan":raw.pan,"tilt":raw.tilt});
        match op {
            Operation::Scan => {
                if !matches!(
                    self.state.state,
                    BleState::Idle | BleState::Scanning | BleState::Disconnected
                ) {
                    return Err(io::Error::other("disconnect before scanning"));
                }
                self.state = BleStatus {
                    state: BleState::Scanning,
                    devices: vec![BleDevice {
                        id: DEVICE.into(),
                        name: "모의 RS 3 Pro".into(),
                    }],
                    ..BleStatus::default()
                };
                self.record("scan", Value::Null)
            }
            Operation::Connect(id)
                if matches!(self.state.state, BleState::Scanning | BleState::Idle)
                    && self.state.devices.iter().any(|d| d.id == id) =>
            {
                self.state.selected = Some(id.into());
                self.state.state = BleState::Ready;
                self.record("connect", json!(id))
            }
            Operation::Disconnect => {
                self.disconnect(None);
                self.record("disconnect", Value::Null)
            }
            Operation::Consent => {
                self.require_ready(false)?;
                self.state.motion_confirmed = true;
                self.record("consent", Value::Null)
            }
            Operation::Nudge(raw, until) => {
                self.require_ready(true)?;
                Self::validate(raw)?;
                if until <= now {
                    return Err(io::Error::other("BLE nudge deadline passed"));
                }
                self.motion_until = Some(until.min(now + Duration::from_millis(100)));
                self.raw = raw;
                self.record("nudge", motion(raw))
            }
            Operation::Hold(raw, until) => {
                if self.motion_until.is_none() {
                    self.require_ready(true)?;
                } else if self.state.state != BleState::Ready || self.raw != raw {
                    return Err(io::Error::other("manual direction changed"));
                }
                Self::validate(raw)?;
                if until <= now {
                    return Err(io::Error::other("BLE nudge deadline passed"));
                }
                self.motion_until = Some(until.min(now + Duration::from_millis(100)));
                self.raw = raw;
                self.record("hold", motion(raw))
            }
            Operation::ConfirmZoom(cal) => {
                if let Some(cal) = cal {
                    self.require_ready(true)?;
                    if cal.channel > 2
                        || cal.wide == cal.tele
                        || !(1..=4095).contains(&cal.wide)
                        || !(1..=4095).contains(&cal.tele)
                        || self.queued_zoom.is_some()
                        || matches!(self.state.zoom.step, ZoomStep::Pending { .. })
                        || self.state.zoom.samples[usize::from(cal.channel)].is_none()
                        || !self.state.zoom.writable
                    {
                        return Err(io::Error::other("zoom calibration unavailable"));
                    }
                    self.state.zoom.step = ZoomStep::Idle;
                }
                self.queued_zoom = None;
                self.state.zoom.calibration = cal;
                Ok(())
            }
            Operation::ManualZoom(step, until) => {
                self.require_ready(true)?;
                if until <= now {
                    return Err(io::Error::other("BLE nudge deadline passed"));
                }
                self.queue_zoom(step, until.min(now + Duration::from_millis(100)))
            }
            Operation::AutoZoom(at, step) => {
                if self.state.state != BleState::Armed
                    || self.last_frame != Some(at)
                    || at.elapsed() >= CONTROL_AGE
                {
                    return Err(io::Error::other("old, duplicate or future frame"));
                }
                if self.dir.join("fixture-expired-zoom-input").exists() {
                    self.record("zoom_input_expired", Value::Null)?;
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "zoom input expired",
                    ));
                }
                if self.dir.join("fixture-auto-zoom-reject").exists() {
                    self.record("zoom_rejected", Value::Null)?;
                    return Err(io::Error::new(
                        io::ErrorKind::Unsupported,
                        "verified BLE motor route unavailable",
                    ));
                }
                self.queue_zoom(step, at + CONTROL_AGE)
            }
            Operation::Arm => {
                // Model a stop queued by the independent transport between UI poll and arm.
                if self.dir.join("fixture-stop-at-arm").exists() {
                    self.stop_since.get_or_insert(now);
                }
                self.require_ready(true)?;
                self.state.state = BleState::Armed;
                self.last_frame = Some(now);
                self.motion_until = Some(now + CONTROL_AGE);
                self.record("arm", Value::Null)
            }
            Operation::Command(at, raw) => {
                if self.dir.join("fixture-command-error").exists() {
                    return Err(io::Error::other("BLE write path unavailable"));
                }
                if self.state.state != BleState::Armed {
                    return Err(io::Error::other("BLE is disarmed"));
                }
                if at > now
                    || now.duration_since(at) >= CONTROL_AGE
                    || self.last_frame.is_some_and(|last| at <= last)
                {
                    return Err(io::Error::other("old, duplicate or future frame"));
                }
                if let Err(e) = Self::validate(raw) {
                    self.stop(now);
                    return Err(e);
                }
                self.last_frame = Some(at);
                // An accepted new frame supersedes any unsent optical step.
                self.queued_zoom = None;
                self.motion_until = Some(at + CONTROL_AGE);
                self.raw = raw;
                self.record("command",json!({"rates":motion(raw),"rx_us":at.saturating_duration_since(self.start).as_micros() as u64}))
            }
            Operation::Stop => {
                self.stop(now);
                self.record("stop", Value::Null)
            }
            Operation::Connect(_) => Err(io::Error::other("select a UUID from this scan")),
        }
    }
    fn poll(&mut self) -> BleStatus {
        if let Ok(reason) = fs::read_to_string(self.dir.join("fixture-link-loss")) {
            self.disconnect(Some(reason));
        } else if let Err(e) = self.advance(Instant::now()) {
            self.disconnect(Some(e.to_string()));
        }
        let mut reported = self.state.clone();
        if matches!(reported.zoom.step, ZoomStep::Pending { .. })
            && self.dir.join("fixture-stale-zoom-poll").exists()
        {
            // Reproduce polling Idle just before the independent radio pump submits
            // its accepted step. Commands still see the true Pending interlock.
            reported.zoom.step = ZoomStep::Idle;
        }
        reported
    }
    fn stop_pending(&mut self) -> bool {
        self.stop_since.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixture_enforces_motion_lease_and_pending_stop_before_rearm() {
        let dir =
            std::env::temp_dir().join(format!("autoptz-fixture-lease-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let mut port = Fixture::new(&dir);
        let raw = RawRates { pan: 1, tilt: 0 };
        assert!(port.perform(Operation::Consent).is_err());
        port.perform(Operation::Scan).unwrap();
        port.perform(Operation::Connect(DEVICE)).unwrap();
        assert!(port.perform(Operation::Arm).is_err());
        assert!(port
            .perform(Operation::Nudge(raw, Instant::now() + CONTROL_AGE))
            .is_err());
        port.perform(Operation::Consent).unwrap();
        assert!(port
            .perform(Operation::Command(Instant::now(), raw))
            .is_err());
        assert!(port
            .perform(Operation::Nudge(
                RawRates {
                    pan: i16::MIN,
                    tilt: 0
                },
                Instant::now() + CONTROL_AGE
            ))
            .is_err());
        assert!(port.perform(Operation::Nudge(raw, Instant::now())).is_err());
        port.perform(Operation::Nudge(
            raw,
            Instant::now() + Duration::from_secs(1),
        ))
        .unwrap();
        let expires = port.motion_until.unwrap();
        assert!(expires <= Instant::now() + Duration::from_millis(100));
        assert!(port.perform(Operation::Arm).is_err());
        port.advance(expires).unwrap();
        assert!(port.stop_pending());
        assert!(port.perform(Operation::Arm).is_err());
        port.advance(expires + Duration::from_millis(20)).unwrap();
        port.perform(Operation::Arm).unwrap();
        let at = Instant::now();
        assert!(port
            .perform(Operation::Command(at - CONTROL_AGE, raw))
            .is_err());
        assert!(port
            .perform(Operation::Command(at + CONTROL_AGE, raw))
            .is_err());
        port.perform(Operation::Command(at, raw)).unwrap();
        assert!(port.perform(Operation::Command(at, raw)).is_err());
        assert!(port
            .perform(Operation::Command(at - Duration::from_micros(1), raw))
            .is_err());
        port.advance(at + CONTROL_AGE).unwrap();
        assert_eq!(port.state.state, BleState::Ready);
        assert!(port.stop_pending());
        fs::remove_dir_all(dir).unwrap();
    }
}
