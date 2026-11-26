//! Per-connection operator authorization above the gimbal transport's wire-level guards.
use crate::tracking::{Demand, PAN_LIMIT, TILT_LIMIT};
use autoptz_gimbal::{
    ble::{
        BleGimbal, BleState, BleStatus, BleZoomCalibration, BleZoomIssue, RawRates, MAX_RAW_RATE,
        MAX_ZOOM_STEP, ZOOM_FEEDBACK_TTL,
    },
    Limits, ZoomStep,
};
use serde_json::{json, Value};
use std::{
    io,
    time::{Duration, Instant},
};

#[cfg(feature = "ble-fixture")]
pub(crate) mod fixture;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Left,
    Right,
    Up,
    Down,
}
impl Direction {
    fn bit(self) -> u8 {
        1 << self as u8
    }
    pub(crate) fn demand(self) -> (f32, f32) {
        match self {
            Self::Left => (-1., 0.),
            Self::Right => (1., 0.),
            Self::Up => (0., 1.),
            Self::Down => (0., -1.),
        }
    }
}

// This is a fraction of the operator-tested raw limit, not an angle conversion.
pub(crate) fn rates(pan: f32, tilt: f32) -> RawRates {
    let step = |v: f32| {
        if v.is_finite() {
            (v.abs().min(1.) * f32::from(5.min(MAX_RAW_RATE))).ceil() as i16
                * ((v > 0.) as i16 - (v < 0.) as i16)
        } else {
            0
        }
    };
    RawRates {
        pan: step(pan),
        tilt: step(tilt),
    }
}
pub(crate) fn tracking_rates(demand: Demand) -> RawRates {
    rates(demand.pan / PAN_LIMIT, demand.tilt / TILT_LIMIT)
}

fn auto_zoom_delta(cal: BleZoomCalibration, position: u16, delta: f32) -> Option<i16> {
    let toward_tele = delta > 0.;
    let end = if toward_tele { cal.tele } else { cal.wide };
    let remaining = position.abs_diff(end);
    let tolerance = Limits::default().zoom_tolerance;
    if delta == 0. || remaining <= tolerance {
        return None;
    }
    // The fraction is rate-limited per video frame. A nonzero request must
    // still exceed the wire's acceptance tolerance to prove physical movement.
    let requested = (delta.abs() * f32::from(cal.wide.abs_diff(cal.tele))).round() as u16;
    let step = requested
        .clamp(tolerance + 1, MAX_ZOOM_STEP as u16)
        .min(remaining) as i16;
    Some(if toward_tele { step } else { -step })
}

#[derive(Default)]
pub(crate) struct Progress {
    pan: Option<(Instant, f32)>,
    tilt: Option<(Instant, f32)>,
}
impl Progress {
    pub(crate) fn stalled(&mut self, raw: RawRates, error: [f32; 2], at: Instant) -> bool {
        fn stalled_axis(
            watch: &mut Option<(Instant, f32)>,
            raw: i16,
            error: f32,
            deadband: f32,
            at: Instant,
        ) -> bool {
            if error.abs() <= deadband {
                *watch = None;
            } else if let Some((since, baseline)) = *watch {
                if baseline.signum() != error.signum() || baseline.abs() - error.abs() >= 0.002 {
                    *watch = Some((at, error));
                } else if raw != 0 && at.saturating_duration_since(since) >= Duration::from_secs(2)
                {
                    return true;
                }
            } else if raw != 0 {
                *watch = Some((at, error));
            }
            false
        }
        stalled_axis(&mut self.pan, raw.pan, error[0], 0.035, at)
            || stalled_axis(&mut self.tilt, raw.tilt, error[1], 0.0035, at)
    }
}
pub(crate) enum Operation<'a> {
    Scan,
    Connect(&'a str),
    Disconnect,
    Consent,
    Nudge(RawRates, Instant),
    Hold(RawRates, Instant),
    ConfirmZoom(Option<BleZoomCalibration>),
    ManualZoom(i16, Instant),
    AutoZoom(Instant, i16),
    Arm,
    Command(Instant, RawRates),
    Stop,
}
pub(crate) trait Port {
    #[cfg(feature = "ble-fixture")]
    fn fixture_rates(&self) -> RawRates {
        RawRates::default()
    }
    #[cfg(feature = "ble-fixture")]
    fn fixture_optical_zoom(&self) -> Option<f32> {
        None
    }
    fn perform(&mut self, op: Operation<'_>) -> io::Result<()>;
    fn poll(&mut self) -> BleStatus;
    fn stop_pending(&mut self) -> bool;
}
impl Port for BleGimbal {
    fn perform(&mut self, op: Operation<'_>) -> io::Result<()> {
        match op {
            Operation::Scan => self.start_scan(),
            Operation::Connect(id) => self.connect(id),
            Operation::Disconnect => self.disconnect(),
            Operation::Consent => self.confirm_motion(),
            Operation::Nudge(rates, until) => self.nudge_until(rates, until),
            Operation::Hold(rates, until) => self.hold_until(rates, until),
            Operation::ConfirmZoom(cal) => self.confirm_zoom(cal),
            Operation::ManualZoom(step, until) => self.manual_zoom_until(step, until),
            Operation::AutoZoom(at, step) => self.auto_zoom_step(at, step),
            Operation::Arm => self.arm(),
            Operation::Command(at, rates) => self.command(at, rates),
            Operation::Stop => self.stop(),
        }
    }
    fn poll(&mut self) -> BleStatus {
        BleGimbal::poll(self)
    }
    fn stop_pending(&mut self) -> bool {
        BleGimbal::stop_pending(self)
    }
}
fn operator_error(detail: &str) -> String {
    let message = match detail {
        "Bluetooth permission denied" => "Bluetooth 권한 거부 · 시스템 설정에서 Auto PTZ의 Bluetooth 접근을 허용하고 재검색하세요.",
        "Bluetooth is off" => "맥의 Bluetooth를 켠 뒤 재검색하세요.",
        "Bluetooth LE unsupported" => "이 맥에서 Bluetooth LE를 사용할 수 없습니다.",
        "Bluetooth radio resetting" | "Bluetooth radio state lost" | "Bluetooth unavailable" | "failed to initialize BLE scheduler" =>
            "맥의 Bluetooth 상태를 확인한 뒤 재검색하세요.",
        "BLE connection or version response timed out" => "짐벌 연결 또는 버전 응답이 만료됐습니다. 전원·거리를 확인하고 재검색하세요.",
        "BLE zero-speed write was backpressured" => "정지 요청을 전송할 수 없었습니다. 현장에서 짐벌의 정지를 확인하세요.",
        "BLE session expired during system sleep" => "잠자기로 Bluetooth 연결이 만료됐습니다. 재검색 후 시운전하세요.",
        "fresh idle BLE session and operator confirmation required" => "직전 동작의 정지 처리가 끝난 뒤 연결과 시운전 동의를 확인하고 다시 누르세요.",
        "BLE nudge deadline passed" | "old, duplicate or future frame" => "입력 기한 또는 프레임 순서가 바뀌었습니다. 최신 화면에서 다시 시작하세요.",
        "BLE is disarmed" => "Bluetooth 구동 승인이 해제됐습니다. 다시 지정하고 시작하세요.",
        "verified BLE motor route unavailable" => "이 연결에서 줌 모터 쓰기 경로를 확인할 수 없습니다.",
        "fresh calibrated motor and verified wide/tele limits required" => "선택한 채널의 새 위치와 모터 A·B 제한 안의 광각·망원 기록을 확인하세요.",
        "zoom step outstanding" | "zoom step outstanding or timed out" => "직전 줌 목표의 도달 응답과 보류 상태를 확인하세요.",
        "fresh motor feedback required" => "줌 모터의 새 위치 응답을 기다리세요.",
        "BLE raw rate outside -20..20" => "요청한 속도가 짐벌 제어 범위를 벗어났습니다.",
        "disconnect before scanning" => "현재 연결을 해제한 뒤 다시 검색하세요.",
        "select a UUID from this scan" => "이번 검색 목록에서 본인의 짐벌을 다시 선택하세요.",
        "FFF0 service missing" | "FFF0 service invalidated" | "FFF4 subscription lost"
        | "FFF5 write-without-response / FFF4 notify or 20-byte write unavailable" =>
            "선택한 장치에서 필요한 제어 채널을 열 수 없습니다. 장치와 연결을 확인하세요.",
        "selected BLE peripheral is unavailable" | "BLE disconnected" | "BLE connection failed"
        | "BLE write path unavailable" | "BLE control interrupted" => "짐벌 제어 연결이 끊겼습니다. 현장에서 정지를 확인하고 재검색하세요.",
        _ => return format!("장치 연결과 현장 정지를 확인하세요 ({detail})"),
    };
    message.into()
}
#[derive(Default)]
pub(crate) struct Bluetooth {
    port: Option<Box<dyn Port>>,
    status: Option<BleStatus>,
    owner: Option<String>,
    consent: bool,
    completed: u8,
    pending: Option<Direction>,
    verified: bool,
    zoom_wide: Option<(u8, u16)>,
    zoom_tele: Option<u16>,
    zoom_fault: Option<String>,
}
impl Bluetooth {
    #[cfg(feature = "ble-fixture")]
    pub(crate) fn fixture_optical_zoom(&self) -> Option<f32> {
        self.port.as_ref()?.fixture_optical_zoom()
    }
    #[cfg(feature = "ble-fixture")]
    pub(crate) fn fixture_rates(&self) -> RawRates {
        self.port
            .as_ref()
            .map_or_else(RawRates::default, |p| p.fixture_rates())
    }
    #[cfg(feature = "ble-fixture")]
    pub(crate) fn fixture(dir: &std::path::Path) -> Self {
        Self {
            port: Some(Box::new(fixture::Fixture::new(dir))),
            ..Self::default()
        }
    }
    fn reset_trial(&mut self) {
        self.consent = false;
        self.completed = 0;
        self.pending = None;
        self.verified = false;
        self.zoom_wide = None;
        self.zoom_tele = None;
        self.zoom_fault = None;
    }
    fn perform(&mut self, op: Operation<'_>) -> Result<(), String> {
        let zoom_motion = matches!(op, Operation::ManualZoom(..) | Operation::AutoZoom(..));
        let auto_zoom = matches!(op, Operation::AutoZoom(..));
        let port = self
            .port
            .as_mut()
            .ok_or("Bluetooth 검색을 먼저 시작하세요.")?;
        match port.perform(op) {
            // The transport can consume the previous step after the engine's poll.
            // Only a new frame or an unexpired operator renewal may try again.
            Err(e) if zoom_motion && e.kind() == io::ErrorKind::WouldBlock => Ok(()),
            // queue_zoom reports TimedOut for the input deadline; the motor's
            // separate 750ms feedback timeout is represented by ZoomStep::TimedOut.
            Err(e) if auto_zoom && e.kind() == io::ErrorKind::TimedOut => Ok(()),
            result => result.map_err(|e| operator_error(&e.to_string())),
        }
    }
    pub(crate) fn scan(&mut self) -> Result<(), String> {
        self.reset_trial();
        self.owner = None;
        if self.port.is_none() {
            self.port = Some(Box::new(
                BleGimbal::new().map_err(|e| operator_error(&e.to_string()))?,
            ));
        }
        self.perform(Operation::Scan)
    }
    pub(crate) fn connect(&mut self, id: &str) -> Result<(), String> {
        if !self.selectable()
            || !self
                .status
                .as_ref()
                .is_some_and(|s| s.devices.iter().any(|d| d.id == id))
            || id.is_empty()
        {
            return Err("검색 목록에서 본인의 장치를 선택하세요.".into());
        }
        self.perform(Operation::Connect(id))?;
        self.reset_trial();
        self.owner = Some(id.to_owned());
        Ok(())
    }
    pub(crate) fn disconnect(&mut self) -> Result<(), String> {
        self.reset_trial();
        self.owner = None;
        if self.port.is_some() {
            self.perform(Operation::Disconnect)?;
        }
        Ok(())
    }
    pub(crate) fn drain_stop(&mut self) -> Result<(), String> {
        let Some(port) = self.port.as_mut() else {
            return Ok(());
        };
        let end = Instant::now() + Duration::from_millis(200);
        loop {
            let pending = port.stop_pending();
            let status = port.poll();
            if status.state == BleState::Disconnected {
                return status.error.map_or(Ok(()), |e| Err(operator_error(&e)));
            }
            if !pending {
                return Ok(());
            }
            let remaining = end.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err("종료 전 정지 쓰기 대기 기한 만료".into());
            }
            std::thread::sleep(remaining.min(Duration::from_millis(5)));
        }
    }
    pub(crate) fn ready(&self) -> bool {
        self.status.as_ref().is_some_and(|s| {
            matches!(s.state, BleState::Ready | BleState::Armed)
                && self.owner.is_some()
                && self.owner == s.selected
        })
    }
    fn selectable(&self) -> bool {
        self.status.as_ref().is_some_and(|s| {
            matches!(s.state, BleState::Scanning | BleState::Idle) && !s.devices.is_empty()
        })
    }
    pub(crate) fn armed(&self) -> bool {
        self.ready()
            && self
                .status
                .as_ref()
                .is_some_and(|s| s.state == BleState::Armed)
    }
    pub(crate) fn verified(&self) -> bool {
        self.ready() && self.consent && self.verified
    }
    pub(crate) fn consent(&mut self) -> Result<(), String> {
        if !self.ready() || self.armed() {
            return Err("선택한 짐벌의 연결 완료를 기다리세요.".into());
        }
        if self.zoom_wide.is_some() {
            self.clear_zoom()?;
        }
        self.reset_trial();
        self.perform(Operation::Consent)?;
        self.consent = true;
        Ok(())
    }
    pub(crate) fn can_nudge(&self) -> bool {
        self.ready() && self.consent && !self.armed()
    }
    pub(crate) fn hold(&mut self, rates: RawRates, until: Instant) -> Result<(), String> {
        if !self.verified() {
            return Err("팬·틸트 방향 확인이 필요합니다.".into());
        }
        self.perform(Operation::Hold(rates, until))
    }
    fn samples(&self) -> [Option<u16>; 3] {
        self.status
            .as_ref()
            .filter(|_| self.ready())
            .map_or([None; 3], |s| {
                s.zoom.samples.map(|s| {
                    s.filter(|p| p.received_at.elapsed() < ZOOM_FEEDBACK_TTL)
                        .map(|p| p.position)
                })
            })
    }
    pub(crate) fn capture_zoom(&mut self, channel: u8, wide: bool) -> Result<(), String> {
        let position = self
            .samples()
            .get(usize::from(channel))
            .copied()
            .flatten()
            .ok_or("선택한 모터의 새 위치 응답을 기다리세요.")?;
        if wide {
            self.clear_zoom()?;
            self.zoom_wide = Some((channel, position));
        } else {
            let (ch, start) = self.zoom_wide.ok_or("먼저 광각 위치를 기록하세요.")?;
            if ch != channel || start == position {
                return Err("같은 줌 모터를 망원으로 이동한 뒤 기록하세요.".into());
            }
            self.perform(Operation::ConfirmZoom(None))?;
            self.zoom_tele = Some(position);
            self.zoom_fault = None;
        }
        Ok(())
    }
    pub(crate) fn verify_zoom(&mut self) -> Result<(), String> {
        let (channel, wide) = self.zoom_wide.ok_or("광각 위치를 먼저 기록하세요.")?;
        let tele = self.zoom_tele.ok_or("망원 위치를 먼저 기록하세요.")?;
        if wide.abs_diff(tele) <= Limits::default().zoom_tolerance {
            return Err("모터 위치 허용오차보다 넓은 광각·망원 범위를 기록하세요.".into());
        }
        if self
            .position()
            .is_none_or(|p| !(wide.min(tele)..=wide.max(tele)).contains(&p))
        {
            return Err("기록 범위 내 새 모터 응답이 필요합니다.".into());
        }
        self.perform(Operation::ConfirmZoom(Some(BleZoomCalibration {
            channel,
            wide,
            tele,
        })))?;
        self.zoom_fault = None;
        Ok(())
    }
    pub(crate) fn clear_zoom(&mut self) -> Result<(), String> {
        self.perform(Operation::ConfirmZoom(None))?;
        self.zoom_wide = None;
        self.zoom_tele = None;
        self.zoom_fault = None;
        Ok(())
    }
    pub(crate) fn position(&self) -> Option<u16> {
        self.samples()[usize::from(self.zoom_wide?.0)]
    }
    fn calibration(&self) -> Option<BleZoomCalibration> {
        let cal = self.status.as_ref()?.zoom.calibration?;
        (self.consent
            && self.zoom_wide == Some((cal.channel, cal.wide))
            && self.zoom_tele == Some(cal.tele))
        .then_some(cal)
    }
    pub(crate) fn zoom(&self) -> Option<f32> {
        let cal = self.calibration()?;
        if !self.status.as_ref()?.zoom.writable || cal.wide == cal.tele {
            return None;
        }
        let z = (f32::from(self.position()?) - f32::from(cal.wide))
            / (f32::from(cal.tele) - f32::from(cal.wide));
        (0.0..=1.0).contains(&z).then_some(z)
    }
    pub(crate) fn zoom_held(&self) -> bool {
        self.zoom_fault.is_some()
    }
    pub(crate) fn hold_zoom(&mut self, reason: String) {
        self.zoom_fault = Some(reason);
    }
    pub(crate) fn zoom_step(&self) -> ZoomStep {
        self.status.as_ref().map_or(ZoomStep::Idle, |s| s.zoom.step)
    }
    pub(crate) fn manual_zoom(&mut self, toward_tele: bool, until: Instant) -> Result<(), String> {
        if matches!(self.zoom_step(), ZoomStep::Pending { .. }) {
            return Ok(());
        }
        let step = if toward_tele {
            MAX_ZOOM_STEP
        } else {
            -MAX_ZOOM_STEP
        };
        self.perform(Operation::ManualZoom(step, until))
    }
    pub(crate) fn auto_zoom(
        &mut self,
        at: Instant,
        target: f32,
        current: f32,
    ) -> Result<(), String> {
        let cal = self.calibration().ok_or("줌 모터 보정이 필요합니다.")?;
        if self.zoom_step() != ZoomStep::Idle || target == current {
            return Ok(());
        }
        if let Some(step) = self
            .position()
            .and_then(|p| auto_zoom_delta(cal, p, target - current))
        {
            self.perform(Operation::AutoZoom(at, step))?;
        }
        Ok(())
    }
    pub(crate) fn zoom_message(&self, automatic: bool) -> String {
        if let Some(reason) = &self.zoom_fault {
            return format!("팬·틸트만 · {reason} · 정지 후 BLE 시험에서 범위를 다시 확인하세요");
        }
        if !self.ready() {
            return "줌 대기 · Bluetooth 연결 필요".into();
        }
        if let Some(issue) = self.status.as_ref().and_then(|status| status.zoom.issue) {
            let detail = match issue {
                BleZoomIssue::AwaitingPlainMotorReport => "판독 가능한 새 모터 위치 응답 대기",
                BleZoomIssue::UnsupportedEncoding => "현재 BLE 모터의 통신 형식을 지원하지 않습니다",
                BleZoomIssue::ConflictingMotorAddress => "서로 다른 모터 주소가 감지됐습니다 · 장비를 확인하고 재연결하세요",
                BleZoomIssue::MotorUncalibrated => "선택한 모터를 보정한 후 광각·망원을 다시 확인하세요",
                BleZoomIssue::OutsideSafeRange => "모터 위치 또는 A·B 제한이 기록 범위와 맞지 않습니다 · 광각·망원을 다시 확인하세요",
            };
            return format!("팬·틸트만 · {detail}");
        }
        if !self.status.as_ref().is_some_and(|s| s.zoom.writable) {
            return "팬·틸트만 · 이 연결의 BLE 줌 쓰기 경로 미확인".into();
        }
        if self.calibration().is_none() {
            return "팬·틸트만 · BLE 줌 모터 채널·광각·망원 확인 필요".into();
        }
        if let ZoomStep::Pending { target, .. } = self.zoom_step() {
            return format!("줌 모터 {target} 도달 응답 대기");
        }
        if self.zoom().is_none() {
            return "팬·틸트만 · 보정 범위 내 새 줌 위치 응답 필요".into();
        }
        if automatic {
            "광학 줌 준비 · 위치 수신 · 화각 추정".into()
        } else {
            "수동 광학 줌 준비 · 자동 줌 꺼짐".into()
        }
    }
    pub(crate) fn nudge(
        &mut self,
        direction: Direction,
        raw: RawRates,
        until: Instant,
    ) -> Result<(), String> {
        if !self.can_nudge() {
            return Err("선택한 짐벌의 저속 시운전에 먼저 동의하세요.".into());
        }
        self.perform(Operation::Nudge(raw, until))?;
        self.pending = Some(direction);
        Ok(())
    }
    pub(crate) fn stop(&mut self, completed: bool) -> Result<(), String> {
        let direction = self.pending.take();
        if self.port.is_some() {
            if let Err(e) = self.perform(Operation::Stop) {
                self.reset_trial();
                return Err(e);
            }
            self.poll();
        }
        if completed && self.ready() {
            if let Some(d) = direction {
                self.completed |= d.bit();
            }
        }
        Ok(())
    }
    pub(crate) fn verify(&mut self) -> Result<(), String> {
        if !self.can_nudge() || self.pending.is_some() || self.completed != 15 {
            return Err("이번 연결에서 네 방향과 해제 시 정지를 직접 확인하세요.".into());
        }
        self.verified = true;
        Ok(())
    }
    pub(crate) fn arm(&mut self) -> Result<(), String> {
        if !self.verified() {
            return Err("이번 연결의 방향·정지 확인이 필요합니다.".into());
        }
        self.perform(Operation::Arm)
    }
    pub(crate) fn command(&mut self, at: Instant, raw: RawRates) -> Result<(), String> {
        if !self.verified() || !self.armed() {
            return Err("Bluetooth 제어 승인 만료".into());
        }
        self.perform(Operation::Command(at, raw))
    }
    pub(crate) fn poll(&mut self) {
        let Some(port) = &mut self.port else {
            return;
        };
        self.status = Some(port.poll());
        if self
            .status
            .as_ref()
            .is_some_and(|s| s.state == BleState::Disconnected)
        {
            self.owner = None;
        }
        if !self.ready() {
            self.reset_trial();
        }
    }
    pub(crate) fn message(&self) -> String {
        let Some(s) = &self.status else {
            return "Bluetooth · 검색 대기".into();
        };
        let state = match s.state {
            BleState::Idle if s.devices.is_empty() => {
                "발견된 장치 없음 · 전원·거리를 확인하고 재검색"
            }
            BleState::Idle => "검색 종료 · 목록에서 장치 선택",
            BleState::Scanning if s.devices.is_empty() => "검색 중 · 발견된 장치 없음",
            BleState::Scanning => "목록에서 장치 선택",
            BleState::Connecting => "연결 중",
            BleState::Probing => "응답 확인 중",
            BleState::Ready if self.verified() => "방향·정지 확인됨",
            BleState::Ready => "연결됨 · 현장 시운전",
            BleState::Armed => "추적 승인됨",
            BleState::Disconnected => "연결 끊김 · 재검색 필요",
        };
        match &s.error {
            Some(e) => format!("Bluetooth · {state} · {}", operator_error(e)),
            None => format!("Bluetooth · {state}"),
        }
    }
    pub(crate) fn view(&self) -> Value {
        let devices: Vec<_> = self
            .status
            .iter()
            .flat_map(|s| &s.devices)
            .map(|d| json!({"id":d.id,"name":d.name}))
            .collect();
        json!({"devices":devices, "selectable":self.selectable(), "selected":self.owner, "consent":self.consent,
            "completed": self.completed, "verified": self.verified(), "message":self.message(),
            "zoom_samples":self.samples(), "zoom_channel":self.zoom_wide.map(|p|p.0),
            "zoom_wide":self.zoom_wide.map(|p|p.1), "zoom_tele":self.zoom_tele,
            "zoom_verified":self.calibration().is_some() && !self.zoom_held(), "zoom_writable":self.status.as_ref().is_some_and(|s|s.zoom.writable)})
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_ble_range_converges_at_30_fps_with_one_count_settling_error() {
        use crate::settings::{Settings, Shot, Viewport};
        use crate::tracking::{size_goal, Framer};
        use autoptz_video::Person;

        let cal = BleZoomCalibration {
            channel: 1,
            wide: 2600,
            tele: 2100,
        };
        let span = f32::from(cal.wide - cal.tele);
        assert_eq!(auto_zoom_delta(cal, cal.tele + 1, 0.05), None);
        assert_eq!(auto_zoom_delta(cal, cal.wide - 1, -0.05), None);
        assert_eq!(auto_zoom_delta(cal, cal.tele + 3, 0.05), Some(3));
        let start = Instant::now();
        for head in [0.09, 0.12] {
            let cfg = Settings {
                shot: Shot::Waist,
                headroom: head,
                ..Settings::default()
            };
            let goal = size_goal(cfg.shot, head, None).unwrap();
            let mut framer = Framer::default();
            let mut position = 2350;
            let mut moves = 0;
            let mut sub_count = false;
            let mut last_move = 0;
            let width_at = |position: u16| 0.35 + (2350. - f32::from(position)) * 0.00058;
            for frame in 0..180 {
                let at = start + Duration::from_secs_f64(f64::from(frame) / 30.);
                let width = width_at(position);
                let aspect = 16. / 9.;
                let p = Person {
                    bounds: [0.32, head, 0.68, 0.99],
                    head_top: Some(head),
                    torso: [0.5, head + width * 1.13 + 0.10],
                    torso_height: Some(0.20),
                    shoulders: Some(width / aspect),
                    shoulder_y: Some(head + width * 1.13),
                    confidence: 1.,
                    appearance: Some([0.5; 3]),
                };
                let z = f32::from(cal.wide - position) / span;
                let mut demand = framer.calculate_for_targets(
                    &p,
                    &cfg,
                    Some(z),
                    (aspect, Viewport::default()),
                    head,
                    None,
                    (at, at),
                );
                let target = demand.zoom;
                framer.withhold_zoom(&mut demand);
                if let Some(target) = target.filter(|_| frame % 3 == 0) {
                    sub_count |= (target - z).abs() * span < 0.5;
                    let step = auto_zoom_delta(cal, position, target - z).unwrap();
                    assert!(step.abs() >= 2);
                    // The encoder decreases toward tele and settles one count short.
                    position = position.checked_add_signed(-step + step.signum()).unwrap();
                    moves += 1;
                    last_move = frame;
                }
            }
            let error = (goal / width_at(position) - 1.).abs();
            assert!(
                sub_count && moves > 0 && last_move < 150 && error <= 0.012,
                "head={head} moves={moves} last={last_move} sub_count={sub_count} error={error}"
            );
            println!(
                "30 fps, 500 counts, head={head}, writes={moves}, final error={:.3}%",
                error * 100.
            );
        }
    }

    #[test]
    fn stalled_image_stops_repeated_requests_even_with_zero_rate_intervals() {
        let t = Instant::now();
        let mut progress = Progress::default();
        let raw = rates(0., 0.2);
        assert!(!progress.stalled(raw, [0., 0.08], t));
        assert!(!progress.stalled(RawRates::default(), [0., 0.08], t + Duration::from_secs(1)));
        assert!(progress.stalled(raw, [0., 0.08], t + Duration::from_secs(2)));

        let mut progress = Progress::default();
        assert!(!progress.stalled(raw, [0., 0.08], t));
        assert!(!progress.stalled(raw, [0., 0.06], t + Duration::from_secs(2)));
        assert!(!progress.stalled(RawRates::default(), [0., 0.002], t + Duration::from_secs(4)));
        assert!(!progress.stalled(raw, [0., 0.08], t + Duration::from_secs(5)));
    }
}
