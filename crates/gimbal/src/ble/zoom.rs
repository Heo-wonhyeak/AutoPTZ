//! Focus Motor positions are encoder counts in the mounted direction. A step is
//! always relative to feedback from the operator's selected motor on this link.
use super::*;
use crate::lens::position_range;
use crate::{Limits, ZoomStep};

pub const MAX_ZOOM_STEP: i16 = Limits::DEFAULT.max_zoom_step as i16;
pub const ZOOM_FEEDBACK_TTL: Duration = Limits::DEFAULT.feedback_ttl;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BleMotorSample {
    pub position: u16,
    /// Ronin uses zero to indicate an unset A or B point.
    pub a: u16,
    pub b: u16,
    pub received_at: Instant,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BleZoomCalibration {
    pub channel: u8,
    pub wide: u16,
    pub tele: u16,
}

impl BleZoomCalibration {
    fn supports(self, m: BleMotorSample) -> bool {
        if self.wide == self.tele || !position_range(self.wide, self.tele).contains(&m.position) {
            return false;
        }
        let endpoints = match (m.a, m.b) {
            (0, 0) => 1..=4095,
            (0, _) | (_, 0) => return false,
            (a, b) => position_range(a, b),
        };
        endpoints.contains(&self.wide) && endpoints.contains(&self.tele)
    }

    fn target(self, position: u16, delta: i16) -> u16 {
        let direction = if self.tele > self.wide { 1 } else { -1 };
        (i32::from(position) + direction * i32::from(delta)).clamp(
            self.wide.min(self.tele).into(),
            self.wide.max(self.tele).into(),
        ) as u16
    }
}

#[derive(Clone, Debug)]
pub struct BleZoomStatus {
    /// Only fresh, calibrated positions from the selected session.
    pub samples: [Option<BleMotorSample>; 3],
    pub calibration: Option<BleZoomCalibration>,
    pub step: ZoomStep,
    /// A supported motor route was observed. Operator approval is separate.
    pub writable: bool,
    pub issue: Option<BleZoomIssue>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BleZoomIssue {
    AwaitingPlainMotorReport,
    UnsupportedEncoding,
    ConflictingMotorAddress,
    MotorUncalibrated,
    OutsideSafeRange,
}
impl Default for BleZoomStatus {
    fn default() -> Self {
        Self {
            samples: [None; 3],
            calibration: None,
            step: ZoomStep::Idle,
            writable: false,
            issue: None,
        }
    }
}

#[derive(Default)]
pub(super) struct ZoomControl {
    /// Pin the accessory's DUML address independently of its logical F/I/Z channel.
    sender: Option<u8>,
    last_seq: [Option<u16>; 3],
    pub(super) queued: Option<(i16, Instant)>,
    pub(super) last_auto_frame: Option<Instant>,
    last_sent: Option<Instant>,
    pending_tolerance: u16,
}

impl ZoomControl {
    fn invalidate(&mut self, status: &mut BleZoomStatus) {
        self.queued = None;
        status.calibration = None;
    }

    // Inspect the untransformed envelope before trying to read a motor payload.
    // The control endpoint's reply flags do not identify the accessory's mode.
    pub(super) fn receive(
        &mut self,
        status: &mut BleZoomStatus,
        frame: &[u8],
        at: Instant,
        accept_position: bool,
    ) {
        use BleZoomIssue::*;
        if matches!(
            status.issue,
            Some(UnsupportedEncoding | ConflictingMotorAddress)
        ) || frame[5] != 2
        {
            return;
        }
        if frame[8] & 0x0f != 0 {
            if self.sender == Some(frame[4]) {
                self.disable(status, UnsupportedEncoding);
            } else {
                // No motor proof since this indication. Keep the confirmed
                // mounting, but never release a queued write using older samples.
                self.queued = None;
                status.writable = false;
                status.samples.fill(None);
                status.issue.get_or_insert(AwaitingPlainMotorReport);
            }
            return;
        }
        if frame[9..11] == [0, 0xcc] {
            self.disable(status, UnsupportedEncoding);
            return;
        }
        if !accept_position
            || frame[4] & 31 != 31
            || frame[8..12] != [0, 4, 0x2f, 9]
            || frame.len() != 28
        {
            return;
        }
        let channel = usize::from(frame[12]);
        if channel >= status.samples.len() {
            return;
        }
        if self.sender.is_some_and(|sender| sender != frame[4]) {
            self.disable(status, ConflictingMotorAddress);
            return;
        }
        self.sender = Some(frame[4]);
        let seq = u16::from_le_bytes([frame[6], frame[7]]);
        if self.last_seq[channel].is_some_and(|prev| !(1..0x8000).contains(&seq.wrapping_sub(prev)))
        {
            return;
        }
        self.last_seq[channel] = Some(seq);
        let raw = u32::from_le_bytes(frame[14..18].try_into().unwrap());
        let a = u16::from_le_bytes([frame[22], frame[23]]);
        let b = u16::from_le_bytes([frame[24], frame[25]]);
        let sample = (frame[13] == 3 && (1..=4095).contains(&raw) && a <= 4095 && b <= 4095)
            .then_some(BleMotorSample {
                position: raw as u16,
                a,
                b,
                received_at: at,
            });
        status.samples[channel] = sample;
        status.writable = true;
        if status.issue == Some(AwaitingPlainMotorReport) {
            status.issue = None;
        }
        if let Some(cal) = status
            .calibration
            .filter(|c| usize::from(c.channel) == channel)
        {
            let Some(m) = sample.filter(|&m| cal.supports(m)) else {
                self.invalidate(status);
                status.issue = Some(if frame[13] == 3 {
                    OutsideSafeRange
                } else {
                    MotorUncalibrated
                });
                return;
            };
            status
                .step
                .confirm_position(self.pending_tolerance, |sent_at| {
                    (at > sent_at).then_some(m.position)
                });
        }
    }

    fn disable(&mut self, status: &mut BleZoomStatus, reason: BleZoomIssue) {
        status.issue = Some(reason);
        self.invalidate(status);
        status.samples.fill(None);
        status.writable = false;
    }

    pub(super) fn expire(&mut self, status: &mut BleZoomStatus, now: Instant) {
        for m in &mut status.samples {
            if m.is_some_and(|m| now.saturating_duration_since(m.received_at) >= ZOOM_FEEDBACK_TTL)
            {
                *m = None;
            }
        }
        if self.queued.is_some_and(|(_, until)| now >= until)
            || status
                .calibration
                .is_some_and(|c| status.samples[usize::from(c.channel)].is_none())
        {
            self.queued = None;
        }
        status.step.expire(now, Limits::DEFAULT.zoom_step_timeout);
    }

    pub(super) fn stop(&mut self) {
        self.queued = None;
        self.last_auto_frame = None;
        // Already submitted position commands cannot be recalled. Keep the
        // pending/timeout interlock until feedback or explicit reinspection.
    }
}

impl Control {
    pub(super) fn confirm_zoom(&mut self, profile: Option<BleZoomCalibration>) -> io::Result<()> {
        let Some(profile) = profile else {
            self.zoom.invalidate(&mut self.status.zoom);
            return Ok(());
        };
        self.require_ready(true)?;
        let status = &mut self.status.zoom;
        if matches!(status.step, ZoomStep::Pending { .. }) || self.zoom.queued.is_some() {
            return Err(io::Error::new(
                ErrorKind::WouldBlock,
                "zoom step outstanding",
            ));
        }
        if !status.writable {
            return Err(io::Error::new(
                ErrorKind::Unsupported,
                "verified BLE motor route unavailable",
            ));
        }
        let sample = status
            .samples
            .get(usize::from(profile.channel))
            .copied()
            .flatten();
        if !(1..=4095).contains(&profile.wide)
            || !(1..=4095).contains(&profile.tele)
            || !sample.is_some_and(|m| profile.supports(m))
        {
            return Err(io::Error::new(
                ErrorKind::InvalidInput,
                "fresh calibrated motor and verified wide/tele limits required",
            ));
        }
        status.calibration = Some(profile);
        status.issue = None;
        status.step = ZoomStep::Idle;
        Ok(())
    }

    pub(super) fn manual_zoom_until(&mut self, delta: i16, until: Instant) -> io::Result<()> {
        self.require_ready(true)?;
        self.queue_zoom(delta, until.min(clock::now() + MOTION_INTERVAL))
    }

    pub(super) fn auto_zoom_step(&mut self, at: Instant, delta: i16) -> io::Result<()> {
        self.deadlines();
        if self.status.state != BleState::Armed
            || self.last_frame != Some(at)
            || self.zoom.last_auto_frame == Some(at)
        {
            return Err(io::Error::new(
                ErrorKind::PermissionDenied,
                "accepted fresh BLE tracking frame required",
            ));
        }
        self.zoom.last_auto_frame = Some(at);
        self.queue_zoom(delta, at + COMMAND_TTL)
    }

    fn queue_zoom(&mut self, delta: i16, until: Instant) -> io::Result<()> {
        let now = clock::now();
        if until <= now {
            return Err(io::Error::new(ErrorKind::TimedOut, "zoom input expired"));
        }
        if delta.unsigned_abs() > MAX_ZOOM_STEP as u16 {
            self.zoom.queued = None;
            return Err(io::Error::new(
                ErrorKind::InvalidInput,
                "zoom step outside -32..32",
            ));
        }
        if delta == 0 {
            self.zoom.queued = None;
            return Ok(());
        }
        self.zoom_target(delta)?;
        self.zoom.queued = Some((delta, until));
        Ok(())
    }

    fn zoom_target(&self, delta: i16) -> io::Result<(u8, u8, BleMotorSample, u16)> {
        let z = &self.status.zoom;
        if z.issue == Some(BleZoomIssue::AwaitingPlainMotorReport) {
            return Err(io::Error::new(
                ErrorKind::WouldBlock,
                "fresh plain motor report required",
            ));
        }
        let sender = self.zoom.sender.filter(|_| z.writable).ok_or_else(|| {
            io::Error::new(
                ErrorKind::Unsupported,
                "verified BLE motor route unavailable",
            )
        })?;
        if z.step != ZoomStep::Idle {
            return Err(io::Error::new(
                ErrorKind::WouldBlock,
                "zoom step outstanding or timed out",
            ));
        }
        let cal = z.calibration.ok_or_else(|| {
            io::Error::new(
                ErrorKind::PermissionDenied,
                "confirm zoom channel and limits",
            )
        })?;
        let sample = z.samples[usize::from(cal.channel)]
            .filter(|&m| cal.supports(m))
            .ok_or_else(|| {
                io::Error::new(ErrorKind::WouldBlock, "fresh motor feedback required")
            })?;
        Ok((
            sender,
            cal.channel,
            sample,
            cal.target(sample.position, delta),
        ))
    }

    pub(super) fn transmit_zoom(&mut self, radio: &mut impl Radio, now: Instant) -> io::Result<()> {
        let Some((delta, until)) = self.zoom.queued else {
            return Ok(());
        };
        let Ok((sender, channel, sample, target)) = self.zoom_target(delta) else {
            self.zoom.queued = None;
            return Ok(());
        };
        let deadline = until
            .min(sample.received_at + ZOOM_FEEDBACK_TTL)
            .min(self.link_deadline.unwrap_or(now));
        if now >= deadline || target == sample.position {
            self.zoom.queued = None;
        } else if self
            .zoom
            .last_sent
            .is_none_or(|last| now - last >= MOTION_INTERVAL)
            && radio.write(
                &duml::motor_target(next_seq(), sender, channel, target),
                Some(deadline),
            )?
        {
            let sent_at = clock::now();
            self.zoom.pending_tolerance =
                Limits::DEFAULT.zoom_tolerance_for(target.abs_diff(sample.position));
            self.status.zoom.step = ZoomStep::Pending { target, sent_at };
            self.zoom.last_sent = Some(sent_at);
            self.zoom.queued = None;
        }
        Ok(())
    }
}
