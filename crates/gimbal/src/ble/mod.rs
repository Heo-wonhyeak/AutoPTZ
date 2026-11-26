//! Near-range, operator-selected Ronin BLE transport. See ../../API.md.
//! Each instance has a single application owner and one latest-motion slot.
mod duml;
mod native;
mod zoom;
pub use zoom::{
    BleMotorSample, BleZoomCalibration, BleZoomIssue, BleZoomStatus, MAX_ZOOM_STEP,
    ZOOM_FEEDBACK_TTL,
};

use crate::{clock, next_seq};
use std::io::{self, ErrorKind};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

pub const MAX_RAW_RATE: i16 = 20;
const COMMAND_TTL: Duration = Duration::from_millis(180);
const MOTION_INTERVAL: Duration = Duration::from_millis(100);
const STOP_TIMEOUT: Duration = Duration::from_millis(180);
const PROBE_INTERVAL: Duration = Duration::from_millis(600);
const LINK_TTL: Duration = Duration::from_secs(2);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(60);
const SCAN_WINDOW: Duration = Duration::from_secs(12);
const MAX_DEVICES: usize = 64;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RawRates {
    pub pan: i16,
    pub tilt: i16,
}

impl RawRates {
    fn validate(self) -> io::Result<()> {
        let allowed = -MAX_RAW_RATE..=MAX_RAW_RATE;
        if allowed.contains(&self.pan) && allowed.contains(&self.tilt) {
            Ok(())
        } else {
            Err(io::Error::new(
                ErrorKind::InvalidInput,
                "BLE raw rate outside -20..20",
            ))
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BleState {
    Idle,
    Scanning,
    Connecting,
    Probing,
    Ready,
    Armed,
    Disconnected,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BleDevice {
    pub id: String,
    pub name: String,
}

#[derive(Clone, Debug)]
pub struct BleStatus {
    pub state: BleState,
    pub devices: Vec<BleDevice>,
    pub selected: Option<String>,
    pub version: Option<String>,
    pub last_rx: Option<Instant>,
    pub motion_confirmed: bool,
    pub zoom: BleZoomStatus,
    pub error: Option<String>,
}

impl Default for BleStatus {
    fn default() -> Self {
        Self {
            state: BleState::Idle,
            devices: Vec::new(),
            selected: None,
            version: None,
            last_rx: None,
            motion_confirmed: false,
            zoom: BleZoomStatus::default(),
            error: None,
        }
    }
}

/// Constructing or polling an unused handle never initializes CoreBluetooth.
pub struct BleGimbal {
    control: Arc<Mutex<Control>>,
    pump: Option<native::Pump>,
}

impl BleGimbal {
    pub fn new() -> io::Result<Self> {
        Ok(Self {
            control: Arc::new(Mutex::new(Control::default())),
            pump: None,
        })
    }

    pub fn start_scan(&mut self) -> io::Result<()> {
        if self.pump.is_none() {
            self.pump = Some(native::Pump::start(&self.control)?);
        }
        lock_control(&self.control).start_scan()
    }

    pub fn connect(&mut self, id: &str) -> io::Result<()> {
        lock_control(&self.control).select(id)
    }

    pub fn disconnect(&mut self) -> io::Result<()> {
        lock_control(&self.control).disconnect(None);
        Ok(())
    }

    pub fn poll(&mut self) -> BleStatus {
        let mut c = lock_control(&self.control);
        c.deadlines();
        c.status.clone()
    }

    pub fn confirm_motion(&mut self) -> io::Result<()> {
        let mut c = lock_control(&self.control);
        c.require_ready(false)?;
        c.status.motion_confirmed = true;
        Ok(())
    }

    pub fn nudge(&mut self, rates: RawRates) -> io::Result<()> {
        self.nudge_until(rates, clock::now() + MOTION_INTERVAL)
    }

    pub fn nudge_until(&mut self, rates: RawRates, until: Instant) -> io::Result<()> {
        lock_control(&self.control).nudge_until(rates, until)
    }

    /// Renew the same held input only while its previous lease is still live.
    pub fn hold_until(&mut self, rates: RawRates, until: Instant) -> io::Result<()> {
        lock_control(&self.control).hold_until(rates, until)
    }

    pub fn confirm_zoom(&mut self, profile: Option<BleZoomCalibration>) -> io::Result<()> {
        lock_control(&self.control).confirm_zoom(profile)
    }

    /// Positive encoder steps go toward the confirmed tele endpoint.
    pub fn manual_zoom_until(&mut self, delta: i16, until: Instant) -> io::Result<()> {
        lock_control(&self.control).manual_zoom_until(delta, until)
    }

    pub fn auto_zoom_step(&mut self, captured_at: Instant, delta: i16) -> io::Result<()> {
        lock_control(&self.control).auto_zoom_step(captured_at, delta)
    }

    pub fn arm(&mut self) -> io::Result<()> {
        lock_control(&self.control).arm()
    }

    pub fn command(&mut self, captured_at: Instant, rates: RawRates) -> io::Result<()> {
        lock_control(&self.control).command(captured_at, rates)
    }

    pub fn stop(&mut self) -> io::Result<()> {
        lock_control(&self.control).stop();
        Ok(())
    }

    /// Whether a zero-speed write still awaits local submission.
    pub fn stop_pending(&self) -> bool {
        let mut c = lock_control(&self.control);
        c.deadlines();
        c.stop_until.is_some()
    }
}

impl Drop for BleGimbal {
    fn drop(&mut self) {
        lock_control(&self.control).disconnect(None);
    }
}

// A panic while mutating the controller can leave an incomplete transition. Every
// caller, including the C callbacks and Drop, invalidates that session on recovery.
fn lock_control(control: &Mutex<Control>) -> MutexGuard<'_, Control> {
    control.lock().unwrap_or_else(|poisoned| {
        let mut guard = poisoned.into_inner();
        guard.close_zero |= guard.status.motion_confirmed;
        guard.disconnect(Some("BLE control interrupted".into()));
        control.clear_poison();
        guard
    })
}

// All transport methods run on the CoreBluetooth delegate's serial queue.
// No queued OS write jobs. false means try again on a later timer tick.
trait Radio {
    fn scan(&mut self, epoch: u64);
    fn end_scan(&mut self);
    fn connect(&mut self, id: &str) -> io::Result<()>;
    fn write(&mut self, bytes: &[u8], deadline: Option<Instant>) -> io::Result<bool>;
    fn close(&mut self);
}

#[derive(Default)]
struct Control {
    status: BleStatus,
    epoch: u64,
    radio_epoch: Option<u64>,
    close_zero: bool,
    scan_until: Option<Instant>,
    select_pending: bool,
    link_deadline: Option<Instant>,
    probe: Option<(u16, Instant)>,
    next_probe: Option<Instant>,
    decoder: duml::Decoder,
    zoom: zoom::ZoomControl,
    held_rates: Option<RawRates>,
    latest: Option<RawRates>,
    last_frame: Option<Instant>,
    last_sent: Option<Instant>,
    motion_until: Option<Instant>,
    stop_until: Option<Instant>,
    sleep_upper_ns: Option<u64>,
}

impl Control {
    fn start_scan(&mut self) -> io::Result<()> {
        if !matches!(
            self.status.state,
            BleState::Idle | BleState::Disconnected | BleState::Scanning
        ) {
            return Err(io::Error::other("disconnect before scanning"));
        }
        self.reset(BleState::Scanning, None);
        Ok(())
    }

    fn reset(&mut self, state: BleState, error: Option<String>) {
        *self = Self {
            epoch: self.epoch.wrapping_add(1),
            radio_epoch: self.radio_epoch,
            close_zero: self.close_zero || self.last_sent.is_some() || self.stop_until.is_some(),
            status: BleStatus {
                state,
                error,
                ..BleStatus::default()
            },
            ..Self::default()
        };
    }

    fn disconnect(&mut self, error: Option<String>) {
        self.reset(BleState::Disconnected, error);
    }

    fn select(&mut self, id: &str) -> io::Result<()> {
        if !matches!(self.status.state, BleState::Idle | BleState::Scanning)
            || !self.status.devices.iter().any(|d| d.id == id)
        {
            return Err(io::Error::new(
                ErrorKind::InvalidInput,
                "select a UUID from this scan",
            ));
        }
        self.status.selected = Some(id.to_owned());
        self.status.state = BleState::Connecting;
        self.select_pending = true;
        self.scan_until = None;
        self.sleep_upper_ns = Some(native::sleep_bounds_ns().1);
        self.link_deadline = Some(clock::now() + CONNECT_TIMEOUT);
        Ok(())
    }

    fn require_ready(&mut self, confirmed: bool) -> io::Result<()> {
        self.deadlines();
        if self.status.state != BleState::Ready
            || self.stop_until.is_some()
            || self.motion_until.is_some()
            || (confirmed && !self.status.motion_confirmed)
        {
            return Err(io::Error::new(
                ErrorKind::PermissionDenied,
                "fresh idle BLE session and operator confirmation required",
            ));
        }
        Ok(())
    }

    fn arm(&mut self) -> io::Result<()> {
        self.require_ready(true)?;
        self.zoom.stop();
        let now = clock::now();
        self.status.state = BleState::Armed;
        self.last_frame = Some(now);
        self.zoom.last_auto_frame = Some(now);
        self.motion_until = Some(now + COMMAND_TTL);
        Ok(())
    }

    fn nudge_until(&mut self, rates: RawRates, until: Instant) -> io::Result<()> {
        self.require_ready(true)?;
        rates.validate()?;
        let now = clock::now();
        if until <= now {
            return Err(io::Error::new(
                ErrorKind::TimedOut,
                "BLE nudge deadline passed",
            ));
        }
        self.motion_until = Some(until.min(now + MOTION_INTERVAL));
        self.latest = Some(rates);
        Ok(())
    }

    fn hold_until(&mut self, rates: RawRates, until: Instant) -> io::Result<()> {
        self.deadlines();
        if self.held_rates.is_none() {
            self.nudge_until(rates, until)?;
            self.held_rates = Some(rates);
            return Ok(());
        }
        let now = clock::now();
        if self.held_rates != Some(rates) || until <= now {
            return Err(io::Error::new(
                ErrorKind::InvalidInput,
                "stop before changing a held BLE input",
            ));
        }
        self.motion_until = Some(until.min(now + MOTION_INTERVAL));
        self.latest = Some(rates);
        Ok(())
    }

    fn command(&mut self, at: Instant, rates: RawRates) -> io::Result<()> {
        self.deadlines();
        if self.status.state != BleState::Armed {
            return Err(io::Error::new(
                ErrorKind::PermissionDenied,
                "BLE is disarmed",
            ));
        }
        let now = clock::now();
        if at > now || self.last_frame.is_some_and(|prev| at <= prev) || now - at >= COMMAND_TTL {
            return Err(io::Error::new(
                ErrorKind::InvalidInput,
                "old, duplicate or future frame",
            ));
        }
        if let Err(e) = rates.validate() {
            self.stop();
            return Err(e);
        }
        self.last_frame = Some(at);
        self.zoom.queued = None; // A newer tracking frame supersedes unsent zoom intent too.
        self.motion_until = Some(at + COMMAND_TTL);
        self.latest = Some(rates);
        Ok(())
    }

    fn stop(&mut self) {
        self.zoom.stop();
        self.held_rates = None;
        if self.motion_until.take().is_some() {
            self.stop_until
                .get_or_insert_with(|| clock::now() + STOP_TIMEOUT);
        }
        self.latest = None;
        self.last_frame = None;
        if self.status.state == BleState::Armed {
            self.status.state = BleState::Ready;
        }
    }

    fn deadlines(&mut self) {
        let now = clock::now();
        self.zoom.expire(&mut self.status.zoom, now);
        if self.link_deadline.is_some_and(|end| now >= end) {
            self.disconnect(Some("BLE connection or version response timed out".into()));
        } else if self.link_deadline.is_some() && self.slept(native::sleep_bounds_ns()) {
            self.disconnect(Some("BLE session expired during system sleep".into()));
        } else if self.stop_until.is_some_and(|end| now >= end) {
            self.disconnect(Some("BLE zero-speed write was backpressured".into()));
        } else if self.motion_until.is_some_and(|end| now >= end) {
            self.stop();
        }
    }

    fn slept(&mut self, (lower, upper): (u64, u64)) -> bool {
        // A delayed clock read only widens the bounds. Compare the new lower
        // bound to the tightest earlier upper bound for this connection.
        let previous = self.sleep_upper_ns.get_or_insert(upper);
        let increase = lower.saturating_sub(*previous);
        *previous = (*previous).min(upper);
        increase >= 20_000_000
    }

    fn discovered(&mut self, epoch: u64, device: BleDevice) {
        if self.epoch == epoch
            && self.status.state == BleState::Scanning
            && self.status.devices.len() < MAX_DEVICES
            && !self.status.devices.iter().any(|d| d.id == device.id)
        {
            self.status.devices.push(device);
        }
    }

    fn subscribed(&mut self, epoch: u64) {
        self.deadlines();
        if self.epoch == epoch && self.status.state == BleState::Connecting && !self.select_pending
        {
            self.status.state = BleState::Probing;
            self.link_deadline = Some(clock::now() + LINK_TTL);
        }
    }

    #[cfg(test)]
    fn received(&mut self, epoch: u64, bytes: &[u8]) {
        self.received_at(epoch, bytes, clock::now());
    }

    fn received_at(&mut self, epoch: u64, bytes: &[u8], arrived: Instant) {
        self.deadlines();
        if self.epoch != epoch
            || !matches!(
                self.status.state,
                BleState::Probing | BleState::Ready | BleState::Armed
            )
        {
            return;
        }
        let now = clock::now();
        self.decoder.push_at(bytes, arrived, |frame, first| {
            let accept_position = matches!(self.status.state, BleState::Ready | BleState::Armed)
                && now.saturating_duration_since(first) < ZOOM_FEEDBACK_TTL;
            self.zoom
                .receive(&mut self.status.zoom, frame, first, accept_position);
            let Some((seq, issued)) = self.probe else {
                return;
            };
            if first < issued || now - issued >= LINK_TTL {
                return;
            }
            if let Some(version) = duml::version(frame, seq) {
                self.probe = None;
                self.status.version = Some(version);
                self.status.last_rx = Some(now);
                self.link_deadline = Some(issued + LINK_TTL);
                if self.status.state == BleState::Probing {
                    self.status.state = BleState::Ready;
                }
            }
        });
    }

    fn tick(&mut self, radio: &mut impl Radio) {
        self.deadlines();
        if self.radio_epoch != Some(self.epoch) {
            if self.radio_epoch.take().is_some() {
                if self.close_zero {
                    let _ = radio.write(&duml::speed(next_seq(), RawRates::default()), None);
                }
                radio.close();
            }
            self.close_zero = false;
            if self.status.state == BleState::Scanning {
                self.radio_epoch = Some(self.epoch);
                radio.scan(self.epoch);
            }
            return;
        }
        if self.select_pending {
            self.select_pending = false;
            radio.end_scan();
            if let Err(e) = radio.connect(self.status.selected.as_deref().unwrap()) {
                self.disconnect(Some(e.to_string()));
                return;
            }
        } else if self.scan_until.is_some_and(|end| clock::now() >= end) {
            radio.end_scan();
            self.scan_until = None;
            self.status.state = BleState::Idle;
        }
        if matches!(
            self.status.state,
            BleState::Probing | BleState::Ready | BleState::Armed
        ) {
            if let Err(e) = self.transmit(radio) {
                self.disconnect(Some(e.to_string()));
            }
        }
    }

    fn transmit(&mut self, radio: &mut impl Radio) -> io::Result<()> {
        let now = clock::now();
        if self.stop_until.is_some() {
            if radio.write(&duml::speed(next_seq(), RawRates::default()), None)? {
                self.stop_until = None;
                self.last_sent = None;
            }
            return Ok(());
        }
        if self.next_probe.is_none_or(|next| now >= next) {
            let seq = next_seq();
            if radio.write(&duml::probe(seq), self.link_deadline)? {
                self.probe = Some((seq, now));
                self.next_probe = Some(now + PROBE_INTERVAL);
            }
            return Ok(());
        }
        if let Some(rates) = self.latest {
            if self.motion_until.is_some_and(|end| now < end)
                && self
                    .last_sent
                    .is_none_or(|last| now - last >= MOTION_INTERVAL)
                && radio.write(
                    &duml::speed(next_seq(), rates),
                    self.motion_until.min(self.link_deadline),
                )?
            {
                self.latest = None;
                self.last_sent = Some(now);
                return Ok(());
            }
        }
        self.transmit_zoom(radio, now)
    }
}

#[cfg(test)]
mod tests;
