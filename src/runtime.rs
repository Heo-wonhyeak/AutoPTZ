use crate::{
    bluetooth::{rates, tracking_rates, Bluetooth, Direction, Progress},
    rehearsal::{Rehearsal, Scene, PREVIEW_AGE},
    session::Routing,
    settings::{HeadroomMode, InputMode, Settings, Shot, Transport, Viewport},
    tracking::{hit, size_goal, Demand, Framer, Match, Target, CONTROL_AGE},
};
use crate::{settings::ZoomHold, tracking::ZoomCheck};
use autoptz_gimbal::{Gimbal, Limits, LinkState, Motion, Status, ZoomStep};
use autoptz_video::{Frame, Inputs, Person, Signal, Snapshot, SonyAuth, SonyChallenge, Source};
use serde_json::{json, Value};
use std::{
    collections::VecDeque,
    fs::{self, File, OpenOptions},
    io::{self, BufWriter, Write},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        mpsc::{self, SyncSender},
        Arc, Mutex,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const JOG_DURATION: Duration = Duration::from_millis(100);
const SETTLE: Duration = Duration::from_millis(350);
const JOG_DPS: f32 = 0.6;
// The RS replies in tenths of a degree. Admit adjacent readings, never two steps.
const TILT_STILL_SPAN_DEG: f32 = 0.15;
// The Vision fixture spans 1.042 percentage points under small pixel shifts.
const HEAD_STILL_SPAN: f32 = 0.011;
const JOGGING: &str = "수동 구도 조절 중";
const AFTER_JOG: &str = "수동 조작 정지 · 화면 안정 대기";

#[derive(Default)]
struct StableRange {
    since: Option<Instant>,
    last: Option<Instant>,
    low: f32,
    high: f32,
}
impl StableRange {
    fn observe(&mut self, at: Instant, value: f32, max_span: f32) {
        let low = self.low.min(value);
        let high = self.high.max(value);
        if self
            .last
            .is_none_or(|last| at.saturating_duration_since(last) >= CONTROL_AGE)
            || high - low > max_span
        {
            self.since = Some(at);
            self.low = value;
            self.high = value;
        } else {
            self.low = low;
            self.high = high;
        }
        self.last = Some(at);
    }
    fn settled_at(&self, frame_at: Instant) -> bool {
        self.since
            .is_some_and(|since| frame_at.saturating_duration_since(since) >= SETTLE)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Jog {
    Left,
    Right,
    Up,
    Down,
    ZoomIn,
    ZoomOut,
}
pub use Jog as Tilt;
impl Jog {
    fn zoom(self) -> bool {
        matches!(self, Self::ZoomIn | Self::ZoomOut)
    }
}

struct Log {
    send: Option<SyncSender<Value>>,
    writer: Option<JoinHandle<()>>,
    start: Instant,
}
impl Log {
    fn open(dir: &Path) -> io::Result<Self> {
        let path = dir.join("operation.jsonl");
        let file = OpenOptions::new().create(true).append(true).open(&path)?;
        let (send, recv) = mpsc::sync_channel::<Value>(512);
        let writer = thread::Builder::new()
            .name("operation-log".into())
            .spawn(move || {
                let mut size = file.metadata().map_or(0, |m| m.len());
                let mut out = BufWriter::new(file);
                while let Ok(entry) = recv.recv() {
                    if size >= 4 * 1024 * 1024 {
                        let _ = out.flush();
                        if fs::rename(&path, path.with_extension("previous.jsonl")).is_ok() {
                            let Ok(next) = File::create(&path) else { break };
                            out = BufWriter::new(next);
                            size = 0;
                        }
                    }
                    let line = entry.to_string();
                    size += line.len() as u64 + 1;
                    if writeln!(out, "{line}").and_then(|_| out.flush()).is_err() {
                        break;
                    }
                }
            })?;
        Ok(Self {
            send: Some(send),
            writer: Some(writer),
            start: Instant::now(),
        })
    }
    fn time(&self, at: Instant) -> u64 {
        at.saturating_duration_since(self.start).as_micros() as u64
    }
    fn write(&self, event: &str, data: Value) {
        let utc_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;
        if let Some(send) = &self.send {
            let _ = send.try_send(
                json!({"utc_ms":utc_ms,"us":self.time(Instant::now()),"event":event,"data":data}),
            );
        }
    }
}
impl Drop for Log {
    fn drop(&mut self) {
        self.send.take();
        if let Some(t) = self.writer.take() {
            let _ = t.join();
        }
    }
}

#[derive(Clone)]
pub struct View {
    pub data: Value,
    pub frame: Option<Arc<Frame>>,
    pub people: Vec<Person>,
    pub epoch: u64,
}
pub enum Action {
    Stop,
    Manual,
    Sleep,
    Wake,
    Start,
    Jog(Jog),
    Renew(Jog),
    ScanBle,
    ConnectBle(String),
    DisconnectBle,
    ConsentBle,
    NudgeBle(Direction),
    VerifyBle,
    CaptureBleZoom { channel: u8, wide: bool },
    VerifyBleZoom,
    ClearBleZoom,
    EndManual,
    ReturnWifi,
    Reconnect,
    VerifyZoom,
    RestartVideo,
    Authenticate(SonyChallenge, SonyAuth),
    Shutdown,
    Pick(Arc<View>, [f32; 2]),
    Mode(InputMode),
    Shot(Shot),
    HeadroomMode(HeadroomMode),
    Headroom(f32),
    Environment(bool),
    Settings(Box<Settings>),
    SettingsPatch(serde_json::Map<String, Value>),
    Scene(Scene),
    Fault(String),
}
impl Action {
    pub fn needs_current_view(&self) -> bool {
        matches!(
            self,
            Self::Start
                | Self::Jog(_)
                | Self::Renew(_)
                | Self::NudgeBle(_)
                | Self::VerifyBle
                | Self::ConsentBle
                | Self::CaptureBleZoom { .. }
                | Self::VerifyBleZoom
        )
    }
}
struct Request {
    action: Action,
    epoch: u64,
    displayed_at: Option<Instant>,
    requested_at: Instant,
    interrupt: u64,
    answer: mpsc::Sender<Result<(), String>>,
}
pub struct App {
    interrupt: Arc<AtomicU64>,
    latest: Arc<Mutex<Arc<View>>>,
    send: mpsc::Sender<Request>,
    thread: Option<JoinHandle<()>>,
}
impl App {
    pub fn open(dir: PathBuf, force_sim: bool) -> io::Result<Self> {
        Self::open_inner(dir, force_sim, false)
    }
    #[cfg(feature = "ble-fixture")]
    pub fn open_ble_fixture(dir: PathBuf) -> io::Result<Self> {
        Self::open_inner(dir, false, true)
    }
    fn open_inner(dir: PathBuf, force_sim: bool, fixture: bool) -> io::Result<Self> {
        fs::create_dir_all(&dir)?;
        let (mut settings, warning) = match Settings::load(&dir) {
            Ok(s) => (s, None),
            Err(e) => {
                let stamp = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_nanos();
                let backup = format!("settings.invalid-{stamp}.json");
                let path = dir.join("settings.json");
                if !fs::symlink_metadata(&path)?.is_file() {
                    return Err(io::Error::other(
                        "설정 경로가 일반 파일이 아닙니다. 원본을 확인하세요.",
                    ));
                }
                // save() atomically replaces settings.json. Keep its original inode,
                // and fail closed if the backup cannot be created without overwriting.
                fs::hard_link(&path, dir.join(&backup))
                    .map_err(|err| io::Error::other(format!("원본 설정 보존 실패 · {err}")))?;
                (
                    Settings::default(),
                    Some(format!("설정 복구 · 원본 {backup} 보존 ({e})")),
                )
            }
        };
        if force_sim {
            settings.rehearsal = true
        }
        if fixture {
            settings.rehearsal = false;
            settings.transport = Transport::Bluetooth;
        }
        let log = Log::open(&dir)?;
        let initial = Arc::new(View {
            data: json!({"settings":settings,"reason":"입력 준비 중"}),
            epoch: 0,
            frame: None,
            people: vec![],
        });
        let latest = Arc::new(Mutex::new(initial));
        let output = latest.clone();
        let (send, recv) = mpsc::channel::<Request>();
        let interrupt = Arc::new(AtomicU64::new(0));
        let interrupted = interrupt.clone();
        let thread = thread::Builder::new()
            .name("framing-control".into())
            .spawn(move || {
                let mut engine = Engine::new(settings, dir, log, force_sim, fixture);
                if let Some(w) = warning {
                    engine.log.write("settings_recovery", json!(&w));
                    engine.settings_warning = Some(w)
                }
                loop {
                    *output.lock().unwrap() = Arc::new(engine.tick());
                    match recv.recv_timeout(Duration::from_millis(16)) {
                        Ok(r) => {
                            let done = matches!(r.action, Action::Shutdown);
                            let guarded = r.action.needs_current_view();
                            if guarded {
                                // Refresh input routing, observation and equipment feedback at the
                                // hand-off, including changes since the operator's last display.
                                engine.tick();
                            }
                            let obsolete = r.epoch != engine.epoch
                                || r.interrupt != interrupted.load(Ordering::SeqCst)
                                || r.displayed_at.is_none_or(|at| at.elapsed() >= CONTROL_AGE);
                            let result = if guarded && obsolete {
                                Err("화면 또는 제어 상태가 바뀌었습니다. 현재 화면에서 다시 누르세요.".into())
                            } else {
                                engine.action(r.action, r.requested_at)
                            };
                            if let Err(e) = &result {
                                engine.log.write("operator_error", json!(e))
                            }
                            *output.lock().unwrap() = Arc::new(engine.tick());
                            let _ = r.answer.send(result);
                            if done {
                                break;
                            }
                        }
                        Err(mpsc::RecvTimeoutError::Timeout) => {}
                        Err(_) => break,
                    }
                }
            })?;
        Ok(Self {
            interrupt,
            latest,
            send,
            thread: Some(thread),
        })
    }
    pub fn view(&self) -> Arc<View> {
        self.latest.lock().unwrap().clone()
    }
    pub fn action(&self, action: Action) -> Result<(), String> {
        self.action_from(action, &self.view())
    }
    pub fn action_from(&self, action: Action, view: &View) -> Result<(), String> {
        self.action_at(action, view, Instant::now())
    }
    pub fn action_at(
        &self,
        action: Action,
        view: &View,
        requested_at: Instant,
    ) -> Result<(), String> {
        if requested_at > Instant::now() || requested_at.elapsed() >= CONTROL_AGE {
            return Err("운영 입력이 만료되었습니다. 다시 누르세요.".into());
        }
        let enabled = match &action {
            Action::Start => Some("can_start"),
            Action::Jog(dir) | Action::Renew(dir) => {
                Some(if dir.zoom() { "can_zoom" } else { "can_jog" })
            }
            Action::NudgeBle(_) => Some("can_trial"),
            _ => None,
        };
        if enabled.is_some_and(|key| view.data[key] != true) {
            return Err("화면 및 제어 준비를 확인한 뒤 다시 누르세요.".into());
        }
        if matches!(
            action,
            Action::Stop
                | Action::Manual
                | Action::EndManual
                | Action::Sleep
                | Action::Wake
                | Action::Shutdown
                | Action::Reconnect
                | Action::ScanBle
                | Action::ConnectBle(_)
                | Action::DisconnectBle
                | Action::RestartVideo
                | Action::ReturnWifi
        ) {
            self.interrupt.fetch_add(1, Ordering::SeqCst);
        }
        let interrupt = self.interrupt.load(Ordering::SeqCst);
        let (answer, rx) = mpsc::channel();
        self.send
            .send(Request {
                action,
                epoch: view.epoch,
                displayed_at: view.frame.as_ref().map(|f| f.received_at),
                requested_at,
                interrupt,
                answer,
            })
            .map_err(|_| "제어 작업이 종료됐습니다.".to_string())?;
        rx.recv()
            .map_err(|_| "제어 작업이 응답하지 않습니다.".to_string())?
    }
    pub fn shutdown(&mut self) {
        if let Some(t) = self.thread.take() {
            let _ = self.action(Action::Shutdown);
            let _ = t.join();
        }
    }
}
impl Drop for App {
    fn drop(&mut self) {
        self.shutdown();
    }
}
struct Engine {
    cfg: Settings,
    // A CAN encoder/FOV calibration cannot describe the BLE motor's captured range.
    ble_framing: Option<Settings>,
    dir: PathBuf,
    log: Log,
    force_sim: bool,
    fixture: bool,
    ble: Bluetooth,
    progress: Progress,
    inputs: Option<Inputs>,
    sim: Option<Rehearsal>,
    rig: Option<Gimbal>,
    input_error: String,
    sony_support_error: Option<String>,
    link_error: String,
    route: Routing,
    epoch: u64,
    last_seq: Option<u64>,
    last_frame_at: Option<Instant>,
    last_tick: Instant,
    frame: Option<Arc<Frame>>,
    people: Vec<Person>,
    observations: VecDeque<(u64, Instant, Vec<Person>)>,
    target: Option<Target>,
    matched: Option<usize>,
    intent: bool,
    armed: bool,
    armed_at: Option<Instant>,
    captured_head: Option<f32>,
    captured_size: Option<f32>,
    size_stable: StableRange,
    head_stable: StableRange,
    tilt_stable: StableRange,
    jog_until: Option<Instant>,
    jog_direction: Option<Jog>,
    settled_after: Option<Instant>,
    asleep: bool,
    framer: Framer,
    demand: Demand,
    reason: String,
    settings_warning: Option<String>,
    last_signals: String,
    last_feedback: Option<Instant>,
    last_sent: Option<Instant>,
    queued_frame: Option<(Source, u64, u64)>,
    zoom_check: ZoomCheck,
    sim_hold: Option<ZoomHold>,
    last_device_ids: [Option<String>; 2],
}
impl Engine {
    fn ble_framing(cfg: &Settings) -> Option<Settings> {
        (!cfg.rehearsal && cfg.transport == Transport::Bluetooth && cfg.calibration().is_some())
            .then(|| {
                let mut nominal = cfg.clone();
                nominal.lenses[nominal.lens_index].calibrated = false;
                nominal
            })
    }
    fn new(cfg: Settings, dir: PathBuf, log: Log, force_sim: bool, fixture: bool) -> Self {
        let mut e = Self {
            ble_framing: Self::ble_framing(&cfg),
            cfg,
            dir,
            log,
            force_sim,
            fixture,
            ble: Bluetooth::default(),
            progress: Progress::default(),
            inputs: None,
            sim: None,
            rig: None,
            input_error: String::new(),
            sony_support_error: None,
            link_error: String::new(),
            route: Routing::default(),
            epoch: 0,
            last_seq: None,
            last_frame_at: None,
            last_tick: Instant::now(),
            frame: None,
            people: vec![],
            observations: VecDeque::new(),
            target: None,
            matched: None,
            intent: false,
            armed: false,
            armed_at: None,
            captured_head: None,
            captured_size: None,
            size_stable: StableRange::default(),
            head_stable: StableRange::default(),
            tilt_stable: StableRange::default(),
            jog_until: None,
            jog_direction: None,
            settled_after: None,
            asleep: false,
            framer: Framer::default(),
            demand: Demand::default(),
            reason: String::new(),
            settings_warning: None,
            last_signals: String::new(),
            last_feedback: None,
            last_sent: None,
            queued_frame: None,
            zoom_check: ZoomCheck::default(),
            sim_hold: None,
            last_device_ids: [None, None],
        };
        e.setup();
        e
    }
    fn halt_motion(&mut self) {
        self.release_motion(false);
    }
    fn release_motion(&mut self, completed_jog: bool) {
        let jogging = self.jog_until.take().is_some();
        self.jog_direction = None;
        let mut release_sent = false;
        if self.ble_mode() && (self.armed || jogging || self.ble.armed()) {
            if let Err(e) = self.ble.stop(completed_jog) {
                self.link_error = e;
            }
        }
        if let Some(r) = self.rig.as_mut() {
            if self.armed || r.status().state == LinkState::Armed {
                if let Err(e) = r.stop() {
                    self.link_error = e.to_string()
                } else {
                    release_sent = true;
                }
            }
        }
        if jogging {
            self.epoch += 1;
            self.settled_after = Some(Instant::now() + SETTLE);
            self.log.write(
                "jog_stop",
                json!({
                    "epoch": self.epoch, "release_sent": self.rig.as_ref().map(|_| release_sent),
                }),
            );
        }
        self.armed = false;
        self.armed_at = None;
        self.demand = Demand::default();
        self.queued_frame = None;
        self.framer.reset_motion();
        self.progress = Progress::default();
        self.zoom_check = ZoomCheck::default();
    }
    fn stop(&mut self, why: &str) {
        self.halt_motion();
        self.framer = Framer::default();
        self.target = None;
        self.matched = None;
        self.observations.clear();
        self.intent = false;
        self.captured_head = None;
        self.captured_size = None;
        self.size_stable = StableRange::default();
        self.head_stable = StableRange::default();
        self.reason = why.into();
        self.epoch += 1;
        self.log.write("stop", json!(why));
    }
    fn setup(&mut self) {
        self.stop("미리보기에서 발표자를 클릭하세요");
        self.close_ble();
        self.ble = Bluetooth::default();
        #[cfg(feature = "ble-fixture")]
        if self.fixture {
            self.ble = Bluetooth::fixture(&self.dir);
        }
        self.rig = None;
        self.link_error.clear();
        let _ = self.open_video(None);
        if self.sim.is_none() {
            self.open_rig();
        }
        self.route = Routing::default();
    }
    fn open_video(&mut self, auth: Option<SonyAuth>) -> Result<(), String> {
        self.last_seq = None;
        self.last_frame_at = None;
        self.frame = None;
        self.people.clear();
        self.inputs = None;
        self.last_device_ids = [None, None];
        self.input_error.clear();
        let mut cfg = self.cfg.video();
        // Recheck on open/retry. Snapshots and the settings sheet share this
        // result without probing the filesystem on the control thread's ticks.
        self.sony_support_error = autoptz_video::sony_connection_support(&cfg).err();
        self.sim = (self.cfg.rehearsal || self.fixture).then(|| {
            let mut sim = Rehearsal::new(Instant::now());
            sim.lens_index = self.cfg.lens_index;
            sim
        });
        if self.sim.is_none() {
            // Gate the receiver itself, including startup, wake and retries.
            // A saved Auto profile can still receive its selected wired input.
            if !self.cfg.sony_notice_v1_accepted || self.sony_support_error.is_some() {
                if self.cfg.mode == InputMode::Wifi {
                    return Ok(());
                }
                cfg.mode = autoptz_video::Mode::SdiOnly;
            }
            let opened = match auth {
                Some(a) => Inputs::start_with_sony_auth(cfg, a),
                None => Inputs::start(cfg),
            };
            self.inputs = Some(opened.map_err(|e| {
                self.input_error = e.to_string();
                format!("입력 작업 시작 실패 · {e}")
            })?);
        }
        Ok(())
    }
    fn open_rig(&mut self) {
        self.tilt_stable = StableRange::default();
        self.link_error.clear();
        if self.ble_mode() || self.fixture {
            return;
        }
        match self.cfg.endpoints() {
            Ok(Some(config)) => {
                match Gimbal::open(config, Limits::default(), self.cfg.calibration()) {
                    Ok(r) => self.rig = Some(r),
                    Err(e) => self.link_error = e.to_string(),
                }
            }
            Ok(None) => self.link_error = "게이트웨이 주소 미설정".into(),
            Err(e) => self.link_error = e,
        }
    }
    fn save(&mut self, mut cfg: Settings) -> Result<(), String> {
        cfg.zoom_holds = self.cfg.zoom_holds;
        cfg.validate()?;
        if self.intent
            && cfg.shot == Shot::Current
            && self.cfg.shot != cfg.shot
            && self.captured_size.is_none()
        {
            return Err(
                "시작 당시 안정된 어깨폭 기록이 없습니다. 정지 후 현재 구도로 다시 시작하세요."
                    .into(),
            );
        }
        if self.fixture && (cfg.transport != Transport::Bluetooth || cfg.rehearsal) {
            return Err("격리 Bluetooth 시험 중입니다.".into());
        }
        if self.force_sim && !cfg.rehearsal {
            return Err("격리 리허설 실행 중입니다.".into());
        }
        // Only framing preferences may change on an armed session. Future config
        // fields default to the safe stop-and-reopen path.
        let framing = Settings {
            shot: cfg.shot,
            headroom: cfg.headroom,
            headroom_mode: cfg.headroom_mode,
            ..self.cfg.clone()
        };
        let reopen = cfg != framing;
        if self.intent && cfg.headroom_mode != self.cfg.headroom_mode {
            return Err("여백 방식을 바꾸려면 수동 전환 후 다시 시작하세요.".into());
        }
        if reopen {
            self.stop("장치 설정 변경 · 다시 지정하세요");
        } else if self.jog_until.is_some() {
            self.halt_motion();
        }
        cfg.save(&self.dir)
            .map_err(|e| format!("설정 저장 실패 · {e}"))?;
        if cfg.headroom_mode != self.cfg.headroom_mode {
            self.epoch += 1;
        }
        if cfg.headroom != self.cfg.headroom {
            self.progress = Progress::default();
        }
        let keep_ble = self.ble_mode()
            && self.cfg.same_ble_mapping(&cfg)
            && self.cfg.lens_index == cfg.lens_index
            && self.cfg.lenses == cfg.lenses;
        self.ble_framing = Self::ble_framing(&cfg);
        self.cfg = cfg;
        if reopen {
            if keep_ble {
                let result = self.restart_video(None);
                self.route = Routing::default();
                result?;
            } else {
                self.setup()
            }
        }
        Ok(())
    }
    fn fresh_frame(&self) -> Option<&Frame> {
        self.frame.as_deref().filter(|f| {
            Some(f.source) == self.route.active
                && Some(f.seq) == self.last_seq
                && f.image.width > 0
                && f.image.height > 0
                && f.received_at.elapsed() < CONTROL_AGE
        })
    }
    fn can_jog(&self) -> bool {
        self.manual_available() && (!self.ble_mode() || self.ble.verified())
    }
    fn can_zoom_setup(&self) -> bool {
        self.ble_mode() && self.manual_ready() && self.ble.can_nudge()
    }
    fn ble_mode(&self) -> bool {
        !self.cfg.rehearsal && self.cfg.transport == Transport::Bluetooth
    }
    fn close_ble(&mut self) {
        if let Err(e) = self.ble.disconnect() {
            self.link_error = e;
        }
    }
    fn manual_ready(&self) -> bool {
        self.manual_available() && self.jog_until.is_none()
    }
    fn manual_available(&self) -> bool {
        !self.asleep
            && !self.intent
            && !self.armed
            && self.ready()
            && self.fresh_frame().is_some()
            && (self.jog_direction.is_some()
                || self.jog_until.is_none()
                    && self.settled_after.is_none_or(|at| Instant::now() >= at))
    }
    fn can_zoom(&self) -> bool {
        self.manual_available()
            && !self.zoom_held()
            && match self.zoom_step() {
                ZoomStep::Idle => self.zoom().is_some(),
                ZoomStep::Pending { .. } => self.jog_direction.is_some_and(Jog::zoom),
                ZoomStep::TimedOut { .. } => false,
            }
    }
    fn zoom_step(&self) -> ZoomStep {
        if self.ble_mode() {
            self.ble.zoom_step()
        } else {
            self.rig
                .as_ref()
                .map_or(ZoomStep::Idle, |r| r.status().zoom_step)
        }
    }
    fn jog(&mut self, direction: Jog, until: Instant, renew: bool) -> Result<(), String> {
        let permitted = if direction.zoom() {
            self.can_zoom()
        } else {
            self.can_jog()
        };
        if !permitted
            || Instant::now() >= until
            || self.jog_until.is_some() != renew
            || renew && self.jog_direction != Some(direction)
            || self
                .jog_until
                .is_some_and(|old| Instant::now() >= old || until <= old)
        {
            return Err("수동 입력 만료 또는 방향 변경 · 버튼에서 손을 떼고 다시 누르세요.".into());
        }
        let (pan, tilt) = match direction {
            Jog::Left => Direction::Left.demand(),
            Jog::Right => Direction::Right.demand(),
            Jog::Up => Direction::Up.demand(),
            Jog::Down => Direction::Down.demand(),
            Jog::ZoomIn | Jog::ZoomOut => (0., 0.),
        };
        let pan = if self.cfg.invert_pan { -pan } else { pan };
        let tilt = if self.cfg.invert_tilt { -tilt } else { tilt };
        let zoom_step = if direction == Jog::ZoomIn {
            0.025
        } else {
            -0.025
        };
        let zoom = if direction.zoom() {
            self.zoom().map(|z| (z + zoom_step).clamp(0., 1.))
        } else {
            None
        };
        self.jog_until = Some(until);
        self.jog_direction = Some(direction);
        if !renew {
            self.epoch += 1;
            self.head_stable = StableRange::default();
            self.size_stable = StableRange::default();
        }
        let motion = Demand {
            pan: pan * JOG_DPS,
            tilt: tilt * JOG_DPS,
            zoom,
        };
        let result = if self.ble_mode() {
            if direction.zoom() {
                self.ble.manual_zoom(direction == Jog::ZoomIn, until)
            } else {
                self.ble.hold(rates(pan, tilt), until)
            }
        } else if let Some(r) = &mut self.rig {
            (|| -> io::Result<()> {
                if !renew {
                    r.arm()?;
                }
                let issued = Instant::now();
                if issued >= until {
                    return Err(io::Error::other("수동 명령 만료"));
                }
                r.command(Motion {
                    captured_at: issued,
                    pan_dps: motion.pan,
                    tilt_dps: motion.tilt,
                    zoom,
                })?;
                let status = r.poll()?;
                if !renew && status.last_motion_sent_at.is_none_or(|sent| sent < issued) {
                    return Err(io::Error::other("수동 명령 전송 대기 만료"));
                }
                Ok(())
            })()
            .map_err(|e| e.to_string())
        } else {
            Ok(())
        };
        if let Err(error) = result {
            self.stop("수동 구동 중단 · 입력 및 장비 상태를 확인하세요");
            return Err(error);
        }
        if Instant::now() >= until {
            self.stop("수동 명령 만료");
            return Err(self.reason.clone());
        }
        self.demand = motion;
        self.log.write("jog", json!({"epoch":self.epoch,"direction":format!("{direction:?}"),"pan":motion.pan,"tilt":motion.tilt,"zoom":zoom,"renew":renew,"until_us":self.log.time(until),"rehearsal":self.cfg.rehearsal}));
        self.reason = JOGGING.into();
        Ok(())
    }
    fn nudge_ble(&mut self, direction: Direction, until: Instant) -> Result<(), String> {
        if !self.ble_mode()
            || !self.manual_ready()
            || !self.ble.can_nudge()
            || Instant::now() >= until
        {
            return Err("시운전 동의, 신선한 영상 및 정지 상태를 확인하세요.".into());
        }
        let (pan, tilt) = direction.demand();
        let raw = rates(
            if self.cfg.invert_pan { -pan } else { pan },
            if self.cfg.invert_tilt { -tilt } else { tilt },
        );
        self.epoch += 1;
        self.head_stable = StableRange::default();
        self.jog_until = Some(until);
        if let Err(e) = self.ble.nudge(direction, raw, until) {
            self.stop("Bluetooth 저속 시험 실패");
            return Err(e);
        }
        if Instant::now() >= until {
            self.stop("시운전 입력 만료");
            return Err(self.reason.clone());
        }
        self.log.write(
            "ble_nudge",
            json!({"direction":format!("{direction:?}"),"until_us": self.log.time(until)}),
        );
        self.reason = "Bluetooth 단발 저속 시험 중".into();
        Ok(())
    }
    fn finish_jog(&mut self) {
        self.release_motion(true);
        self.reason = if self.target.is_some() {
            AFTER_JOG
        } else {
            "수동 조작 정지 · 미리보기에서 발표자를 지정하세요"
        }
        .into();
    }
    fn measured_head(&self) -> Option<f32> {
        self.matched
            .and_then(|i| self.people.get(i))
            .and_then(|p| p.head_top)
            .filter(|h| *h > 0. && *h < 1.)
    }
    fn subject_aspect(&self) -> Option<f32> {
        let f = self.fresh_frame()?;
        let vp = self.cfg.viewport(f.source);
        Some(f.image.width as f32 * vp.w / (f.image.height as f32 * vp.h))
    }
    fn measured_size(&self, shot: Shot) -> Option<f32> {
        self.framer.measured_size(
            self.people.get(self.matched?)?,
            self.subject_aspect()?,
            shot,
        )
    }
    fn current_head(&self) -> bool {
        self.cfg.shot == Shot::Current || self.cfg.headroom_mode == HeadroomMode::Current
    }
    fn start_head(&self) -> Result<f32, &'static str> {
        if self.asleep || self.intent || !self.ready() {
            return Err("추적 정지 및 제어 연결을 확인하세요.");
        }
        if self.jog_until.is_some() {
            return Err(JOGGING);
        }
        if self.ble_mode() && !self.ble.verified() {
            return Err("BLE 연결·시험에서 네 방향과 해제 시 정지를 확인하세요.");
        }
        let frame = self
            .fresh_frame()
            .ok_or("현재 입력의 신선한 영상이 필요합니다.")?;
        let head = self
            .measured_head()
            .ok_or("화면 안에서 머리 윗선이 보이는 발표자를 지정하세요.")?;
        if self.settled_after.is_some_and(|at| frame.received_at < at) {
            return Err(AFTER_JOG);
        }
        if let Some(rig) = &self.rig {
            if !self.tilt_stable.settled_at(frame.received_at)
                || rig
                    .status()
                    .attitude
                    .is_none_or(|s| s.requested_at.elapsed() >= CONTROL_AGE)
            {
                return Err("조이스틱에서 손을 떼고 짐벌 자세가 안정될 때까지 기다리세요.");
            }
        }
        if (self.current_head() || self.ble_mode())
            && !self.head_stable.settled_at(frame.received_at)
        {
            return Err(
                "현재 구도 측정 중 · 발표자의 머리 높이가 잠시 일정해질 때까지 기다리세요.",
            );
        }
        if self.cfg.shot == Shot::Current
            && (self.measured_size(Shot::Current).is_none()
                || !self.size_stable.settled_at(frame.received_at))
        {
            return Err(
                "현재 구도 측정 중 · 양 어깨와 상체가 보이도록 구도를 맞추고 잠시 기다리세요.",
            );
        }
        Ok(head)
    }
    fn goal(&self) -> Option<f32> {
        if self.current_head() {
            self.captured_head
        } else {
            Some(self.cfg.headroom)
        }
    }
    fn arm_tracking(&mut self) -> Result<(), String> {
        if self.ble_mode() {
            self.ble.arm()?;
        }
        if let Some(r) = &mut self.rig {
            r.arm().map_err(|e| format!("구동 승인 실패 · {e}"))?;
        }
        self.armed = true;
        self.armed_at = Some(Instant::now());
        self.reason = "자동 추적 중".into();
        Ok(())
    }
    fn action(&mut self, a: Action, requested_at: Instant) -> Result<(), String> {
        match a {
            Action::Stop => self.stop("긴급 정지 · 다시 지정하세요"),
            Action::Manual => self.stop("수동 운용 · 제어권 해제"),
            Action::ScanBle | Action::ConnectBle(_) | Action::DisconnectBle => {
                if !self.ble_mode() || self.asleep {
                    return Err("Bluetooth 실장비 환경에서 사용할 수 있습니다.".into());
                }
                self.stop("Bluetooth 연결 변경 · 추적 정지");
                self.link_error.clear();
                match a {
                    Action::ScanBle => {
                        self.ble.disconnect()?;
                        self.ble.scan()?;
                    }
                    Action::ConnectBle(id) => self.ble.connect(&id)?,
                    _ => self.ble.disconnect()?,
                }
            }
            Action::ConsentBle | Action::VerifyBle => {
                if !self.ble_mode() || !self.manual_ready() {
                    return Err("정지 후 영상 및 선택한 Bluetooth 장치를 확인하세요.".into());
                }
                if matches!(a, Action::ConsentBle) {
                    self.ble.consent()?;
                } else {
                    self.ble.verify()?;
                }
                self.epoch += 1;
            }
            Action::NudgeBle(dir) => self.nudge_ble(dir, requested_at + JOG_DURATION)?,
            Action::Jog(dir) => self.jog(dir, requested_at + JOG_DURATION, false)?,
            Action::Renew(dir) => self.jog(dir, requested_at + JOG_DURATION, true)?,
            Action::ClearBleZoom if self.ble_mode() => {
                self.stop("줌 범위 초기화 · 새 범위를 확인하세요");
                self.ble.clear_zoom()?;
            }
            Action::ClearBleZoom => return Err("Bluetooth 줌 연결을 확인하세요.".into()),
            Action::CaptureBleZoom { .. } | Action::VerifyBleZoom => {
                if !self.can_zoom_setup() {
                    return Err("Bluetooth 시운전 동의 후 수동 조작을 정지하세요.".into());
                }
                if let Action::CaptureBleZoom { channel, wide } = a {
                    self.ble.capture_zoom(channel, wide)?;
                } else {
                    self.ble.verify_zoom()?;
                }
                self.epoch += 1;
            }
            Action::EndManual => {
                if self.jog_until.is_some() {
                    self.finish_jog();
                }
                self.epoch += 1;
            }
            Action::Sleep => {
                self.asleep = true;
                self.stop("잠자기 · 제어권 해제");
                self.close_ble();
            }
            Action::Wake => {
                self.stop("잠자기 복귀 · 다시 지정하세요");
                self.asleep = false
            }
            Action::Shutdown => {
                self.asleep = true;
                self.stop("종료 · 제어권 해제");
                if let Err(e) = self.ble.drain_stop() {
                    self.log.write("ble_shutdown_error", json!(e));
                }
                self.close_ble();
            }
            Action::Pick(view, xy) => {
                let f = view.frame.as_ref().ok_or("현재 입력 영상이 없습니다.")?;
                let age = f.received_at.elapsed();
                if self.asleep
                    || self.epoch != view.epoch
                    || self.route.active != Some(f.source)
                    || age >= PREVIEW_AGE
                {
                    self.log.write("pick",json!({"source":source_name(f.source),"seq":f.seq,"age_ms":age.as_millis(),"accepted":false}));
                    return Err("화면이 변경되었습니다. 현재 영상에서 다시 지정하세요.".into());
                }
                let selection = self.selection(&view, xy, f);
                self.log.write("pick",json!({"source":source_name(f.source),"seq":f.seq,"age_ms":age.as_millis(),"accepted":selection.is_ok()}));
                self.stop("대상 지정 대기");
                self.target = Some(selection?);
                self.reason = "대상 지정 · 새 영상 확인 중".into();
            }
            Action::Start => {
                let head = self.start_head()?;
                let aspect = self
                    .subject_aspect()
                    .ok_or("현재 입력의 신선한 영상이 필요합니다.")?;
                let size = self.measured_size(Shot::Current).filter(|_| {
                    self.size_stable
                        .settled_at(self.frame.as_ref().unwrap().received_at)
                });
                self.arm_tracking()?;
                self.framer
                    .capture_pose(&self.people[self.matched.unwrap()], aspect);
                self.captured_head = Some(head);
                self.captured_size = size;
                self.intent = true;
                self.epoch += 1;
                let f = self.frame.as_ref().unwrap();
                self.log.write("tracking_start",json!({"source":source_name(f.source),"seq":f.seq,"rx_us":self.log.time(f.received_at),"age_ms":f.received_at.elapsed().as_millis(),"mode":self.cfg.headroom_mode,"shot":self.cfg.shot,"head":head,"head_goal":self.goal(),"size":size}));
            }
            Action::ReturnWifi => {
                let wifi = self.snapshot(Source::Sony);
                if !self.route.can_return(self.cfg.mode, Self::live(&wifi)) {
                    return Err("복귀할 Wi-Fi 영상이 준비되지 않았습니다.".into());
                }
                self.stop("Wi-Fi 복귀 · 새 화면에서 지정하세요");
                self.last_seq = None;
                self.route.update(self.cfg.mode, true, false, true);
            }
            Action::Reconnect => {
                self.stop("제어 재연결 · 다시 지정하세요");
                if self.ble_mode() {
                    return Err("BLE 연결·시험에서 재검색하고 본인의 장치를 선택하세요.".into());
                } else if let Some(s) = &mut self.sim {
                    s.control = true
                } else {
                    self.rig = None;
                    self.open_rig()
                }
            }
            Action::RestartVideo => {
                if self.cfg.rehearsal {
                    return Err("실장비 환경에서 사용할 수 있습니다.".into());
                }
                self.restart_video(None)?;
            }
            Action::Authenticate(expected, auth) => {
                if self.sony_challenge().as_ref() != Some(&expected)
                    || self.cfg.mode == InputMode::Sdi
                {
                    return Err("카메라 인증 요청이 변경되었습니다. 장치를 다시 확인하세요.".into());
                }
                self.stop("Sony 인증 · 구동 정지");
                let mut cfg = self.cfg.clone();
                if self.ble_mode() && !self.cfg.same_sony_camera(&expected.mac) {
                    self.close_ble();
                }
                cfg.sony_id = expected.mac;
                cfg.save(&self.dir).map_err(|e| e.to_string())?;
                self.cfg = cfg;
                self.restart_video(Some(auth))?;
            }
            Action::VerifyZoom => {
                if self.ble_mode()
                    || self.intent
                    || self.jog_until.is_some()
                    || self.armed
                    || self.zoom().is_none()
                    || !self.ready()
                {
                    return Err("정지 후 기어·렌즈 보정과 현재 위치 응답을 확인하세요.".into());
                }
                if self.sim.is_some() {
                    self.sim_hold = None
                } else {
                    let calibration = self.cfg.calibration();
                    self.rig
                        .as_mut()
                        .ok_or("짐벌 미연결")?
                        .set_lens(calibration)
                        .map_err(|e| e.to_string())?;
                    let mut next = self.cfg.clone();
                    next.zoom_holds[next.lens_index] = None;
                    next.save(&self.dir).map_err(|e| e.to_string())?;
                    self.cfg = next;
                }
                self.zoom_check = ZoomCheck::default();
                self.log.write("zoom_verified", json!(self.cfg.lens_index));
            }
            Action::Mode(m) => {
                let mut cfg = self.cfg.clone();
                cfg.mode = m;
                self.save(cfg)?
            }
            Action::Shot(s) => {
                let mut cfg = self.cfg.clone();
                cfg.shot = s;
                self.save(cfg)?
            }
            Action::HeadroomMode(mode) => {
                let mut cfg = self.cfg.clone();
                cfg.headroom_mode = mode;
                self.save(cfg)?
            }
            Action::Headroom(headroom) => {
                if self.cfg.headroom_mode != HeadroomMode::Fixed {
                    return Err("고정 여백을 선택한 뒤 목표값을 조절하세요.".into());
                }
                let mut cfg = self.cfg.clone();
                cfg.headroom = headroom;
                self.save(cfg)?
            }
            Action::Environment(sim) => {
                let mut cfg = self.cfg.clone();
                cfg.rehearsal = sim;
                self.save(cfg)?
            }
            Action::Settings(cfg) => self.save(*cfg)?,
            Action::SettingsPatch(patch) => {
                let mut current = json!(self.cfg);
                current.as_object_mut().unwrap().extend(patch);
                self.save(serde_json::from_value(current).map_err(|e| e.to_string())?)?;
            }
            Action::Scene(scene) => {
                let sim = self.sim.as_mut().ok_or("리허설에서 사용할 수 있습니다.")?;
                sim.scene(scene);
                if scene.telephoto() || scene == Scene::Offscreen {
                    self.stop("리허설 구도 변경 · 발표자를 지정하세요");
                }
            }
            Action::Fault(name) => {
                let sim = self.sim.as_mut().ok_or("리허설에서 사용할 수 있습니다.")?;
                match name.as_str() {
                    "wifi" => sim.wifi = !sim.wifi,
                    "sdi" => sim.sdi = !sim.sdi,
                    "zoom" => self.sim_hold = Some(ZoomHold::Motor((4095. * sim.zoom) as u16)),
                    "link" => {
                        sim.control = !sim.control;
                        if !sim.control {
                            self.stop("제어선 단절 · 명령 폐기")
                        }
                    }
                    _ => return Err("알 수 없는 리허설 동작".into()),
                }
            }
        }
        Ok(())
    }
    fn ready(&self) -> bool {
        if self.ble_mode() {
            return self.ble.ready();
        }
        self.sim.as_ref().map_or_else(
            || {
                self.rig.as_ref().is_some_and(|r| {
                    matches!(r.status().state, LinkState::Ready | LinkState::Armed)
                })
            },
            |s| s.control,
        )
    }
    fn selection(&self, view: &View, xy: [f32; 2], frame: &Frame) -> Result<Target, String> {
        let person = hit(&view.people, xy).ok_or("겹치지 않은 한 사람의 몸통을 클릭하세요.")?;
        let mut target = Target::new(person, frame.received_at).ok_or("머리와 동일인 확인 필요")?;
        if Some(frame.seq) != self.last_seq {
            let Some(start) = self
                .observations
                .iter()
                .position(|(seq, t, _)| *seq == frame.seq && *t == frame.received_at)
            else {
                return Err("화면이 변경되었습니다. 다시 지정하세요.".into());
            };
            let mut previous = frame.received_at;
            for (_, at, people) in self.observations.iter().skip(start + 1) {
                if at.saturating_duration_since(previous) >= CONTROL_AGE
                    || !matches!(target.observe(people, *at), Match::Confirmed(_))
                {
                    return Err("클릭 뒤 동일인 확인 불가 · 다시 지정하세요".into());
                }
                previous = *at;
            }
        }
        Ok(target)
    }
    fn restart_video(&mut self, auth: Option<SonyAuth>) -> Result<(), String> {
        self.stop("입력 다시 열기 · 구동 정지");
        // Helper shutdown may take seconds. Leave no live feedback deadline
        // across that pause. A previously disconnected rig stays disconnected.
        let reprobe = self
            .rig
            .as_ref()
            .is_some_and(|r| r.status().state != LinkState::Disconnected);
        if reprobe {
            self.rig = None;
        }
        let result = self.open_video(auth);
        if reprobe {
            self.open_rig();
            self.reason = "입력 재시작 · 짐벌 상태 재조회 후 다시 지정하세요".into();
        }
        result
    }
    fn snapshot(&self, source: Source) -> Snapshot {
        if let Some(s) = &self.sim {
            return s.snapshot(source, self.cfg.mode);
        }
        if let Some(i) = &self.inputs {
            return i.snapshot(source);
        }
        Snapshot {
            signal: if self.input_error.is_empty() {
                Signal::Disabled
            } else {
                Signal::Lost
            },
            error: Some(self.input_error.clone()),
            frame: None,
        }
    }
    fn sony_challenge(&self) -> Option<SonyChallenge> {
        if self.cfg.rehearsal
            || self.cfg.mode == InputMode::Sdi
            || !self.cfg.sony_notice_v1_accepted
        {
            return None;
        }
        #[cfg(feature = "ble-fixture")]
        if self.fixture {
            return fs::read_to_string(self.dir.join("fixture-camera-challenge"))
                .ok()
                .map(|mac| SonyChallenge {
                    mac,
                    fingerprint: "Zml4dHVyZQ==".into(),
                });
        }
        self.inputs.as_ref().and_then(Inputs::sony_challenge)
    }
    fn live(s: &Snapshot) -> bool {
        s.signal == Signal::Live
            && s.frame
                .as_ref()
                .is_some_and(|f| f.received_at.elapsed() < PREVIEW_AGE)
    }
    fn zoom(&self) -> Option<f32> {
        if self.ble_mode() {
            return self.ble.zoom();
        }
        if let Some(s) = &self.sim {
            return Some(s.zoom);
        }
        let motor = self.rig.as_ref()?.status().motor?.value;
        if !motor.calibrated {
            return None;
        }
        self.cfg.calibration()?.fraction(motor.position)
    }
    fn zoom_held(&self) -> bool {
        if self.ble_mode() {
            self.ble.zoom_held()
        } else {
            self.lens_hold().is_some()
        }
    }
    fn lens_hold(&self) -> Option<ZoomHold> {
        if self.sim.is_some() {
            self.sim_hold
        } else {
            self.cfg.zoom_holds[self.cfg.lens_index]
        }
    }
    fn hold_zoom(&mut self, hold: ZoomHold) {
        if self.zoom_held() {
            return;
        }
        if self.ble_mode() {
            self.ble.hold_zoom(hold.message());
            self.log.write("ble_zoom_hold", json!(hold.message()));
            return;
        }
        self.cfg.zoom_holds[self.cfg.lens_index] = Some(hold);
        self.log.write("zoom_hold", json!(hold.message()));
        if let Err(e) = self.cfg.save(&self.dir) {
            self.stop("줌 보류 설정 저장 실패");
            self.reason = format!("줌 보류 설정 저장 실패 · {e}")
        }
    }
    fn zoom_message(&self) -> String {
        if self.ble_mode() {
            return self.ble.zoom_message(self.cfg.auto_zoom);
        }
        if let Some(hold) = self.lens_hold() {
            if let Some(motor) = self.rig.as_ref().and_then(|r| r.status().motor) {
                return format!("{} · 현재 {}", hold.message(), motor.value.position);
            }
            return hold.message();
        }
        if !self.cfg.auto_zoom {
            return "자동 줌 꺼짐".into();
        }
        if self.sim.is_some() {
            return "가상 광학 줌".into();
        }
        if self.cfg.calibration().is_none() {
            return "줌 보류 · 렌즈 보정 필요".into();
        }
        if let Some(ZoomStep::Pending { target, .. }) =
            self.rig.as_ref().map(|r| r.status().zoom_step)
        {
            return format!("줌 위치 {target} 응답 대기");
        }
        if self.zoom().is_none() {
            return "줌 보류 · 보정 범위 내 위치 응답 필요".into();
        }
        "광학 줌 준비".into()
    }
    fn process_frame(&mut self, f: &Frame, vp: Viewport) {
        let Some(target) = &mut self.target else {
            return;
        };
        let i = match target.observe(&self.people, f.received_at) {
            Match::Waiting | Match::Reselect if self.jog_direction.is_some() => {
                // The operator can keep searching even when a previously selected person leaves.
                self.target = None;
                self.matched = None;
                self.head_stable = StableRange::default();
                self.size_stable = StableRange::default();
                return;
            }
            Match::Reselect => {
                self.stop("동일인 확인 불가 · 다시 지정하세요");
                return;
            }
            Match::Waiting => {
                if self.ble_mode() {
                    self.stop("발표자 가림·관측 공백 · 다시 지정하고 시작하세요");
                    return;
                }
                self.matched = None;
                self.head_stable = StableRange::default();
                self.size_stable = StableRange::default();
                self.halt_motion();
                self.reason = "대상 확인 중 · 구동 정지".into();
                return;
            }
            Match::Confirmed(i) => i,
        };
        self.matched = Some(i);
        if !self.intent {
            if let Some(size) = self.measured_size(Shot::Current) {
                self.size_stable.observe(f.received_at, size, 0.015);
            } else {
                self.size_stable = StableRange::default();
            }
            self.head_stable.observe(
                f.received_at,
                self.people[i].head_top.unwrap(),
                HEAD_STILL_SPAN,
            );
            return;
        }
        if !self.ready() {
            self.stop("제어 연결 확인 필요 · 다시 시작하세요");
            return;
        }
        if !self.armed {
            if self.ble_mode() {
                self.stop("Bluetooth 추적 승인 만료 · 다시 지정하세요");
                return;
            }
            if let Err(e) = self.arm_tracking() {
                self.stop(&e);
            }
            return;
        }
        if self.armed_at.is_some_and(|t| f.received_at <= t) {
            return;
        }
        let aspect = (f.image.width as f32 * vp.w) / (f.image.height as f32 * vp.h);
        let zoom = self.zoom();
        let Some(goal) = self.goal() else {
            self.stop("구도 목표를 다시 측정하세요");
            return;
        };
        let framing = self.ble_framing.as_ref().unwrap_or(&self.cfg);
        self.demand = self.framer.calculate_for_targets(
            &self.people[i],
            framing,
            zoom,
            (aspect, vp),
            goal,
            self.captured_size,
            (f.received_at, Instant::now()),
        );
        if self.cfg.shot == Shot::Current
            && self
                .framer
                .measured_size(&self.people[i], aspect, Shot::Current)
                .is_none()
        {
            self.zoom_check = ZoomCheck::default();
        } else if (self.sim.is_none() || self.ble_mode()) && !self.zoom_held() && zoom.is_some() {
            let fov = framing.horizontal_fov(zoom);
            if self.zoom_check.inconsistent_in_view(
                &self.people[i],
                aspect,
                fov,
                self.demand.zoom.is_some(),
            ) {
                self.hold_zoom(ZoomHold::Framing);
                if !self.armed {
                    return;
                }
            }
        }
        if self.zoom_held() {
            self.framer.withhold_zoom(&mut self.demand);
        }
        if self.ble_mode() {
            // Axis rates are accepted before the separate motor step. Keep the axes
            // on observed headroom feedback even when the motor refuses or defers it.
            let optical_target = self.demand.zoom;
            self.framer.withhold_zoom(&mut self.demand);
            let raw = tracking_rates(self.demand);
            let error = [
                self.people[i].torso[0] - 0.5,
                goal - self.people[i].head_top.unwrap(),
            ];
            if self.progress.stalled(raw, error, f.received_at) {
                self.stop("영상 오차 정체 · 구동 정지. 방향·실물 반응을 확인하고 다시 지정하세요");
                return;
            }
            let (pan, tilt) = (raw.pan, raw.tilt);
            if let Err(e) = self.ble.command(f.received_at, raw) {
                self.link_error = e;
                self.stop("Bluetooth 명령 만료 또는 실패 · 다시 지정하세요");
                return;
            }
            if let (Some(target), Some(z)) = (optical_target, zoom) {
                if let Err(e) = self.ble.auto_zoom(f.received_at, target, z) {
                    self.log.write("ble_zoom_hold", json!(&e));
                    self.ble.hold_zoom(format!("자동 줌 명령 보류 · {e}"));
                }
            }
            self.log.write(
                "ble_command",
                json!({"source":source_name(f.source),"seq":f.seq,
                "rx_us":self.log.time(f.received_at),"pan_raw":pan,"tilt_raw":tilt,
                "head":self.people[i].head_top,"head_goal":goal}),
            );
            self.reason = "자동 추적 중 · Bluetooth".into();
            return;
        }
        if let Some(r) = &mut self.rig {
            let cmd = Motion {
                captured_at: f.received_at,
                pan_dps: self.demand.pan,
                tilt_dps: self.demand.tilt,
                zoom: self.demand.zoom,
            };
            if let Err(e) = r.command(cmd) {
                self.link_error = e.to_string();
                self.stop("제어 명령 만료 또는 실패");
                return;
            }
            self.queued_frame = Some((f.source, f.seq, self.log.time(f.received_at)));
        }
        self.reason = "자동 추적 중".into();
        self.log.write("command",json!({
            "rehearsal":self.cfg.rehearsal, "source":source_name(f.source), "seq":f.seq,
            "rx_us":self.log.time(f.received_at), "head":self.people[i].head_top,
            "head_goal":goal,"pan":self.demand.pan,"tilt":self.demand.tilt,"zoom":self.demand.zoom,
            "zoom_position":zoom
        }));
    }
    fn poll(&mut self) {
        if self
            .rig
            .as_ref()
            .is_none_or(|r| r.status().state == LinkState::Disconnected)
        {
            return;
        }
        let result = self.rig.as_mut().unwrap().poll();
        match result {
            Err(e) => {
                self.link_error = e.to_string();
                self.stop("제어선 단절 · 명령 폐기")
            }
            Ok(Status {
                state,
                attitude,
                motor,
                last_motion_sent_at,
                zoom_step,
                ..
            }) => {
                if let ZoomStep::TimedOut { target } = zoom_step {
                    self.hold_zoom(ZoomHold::Motor(target))
                }
                if (self.armed || self.jog_until.is_some()) && state != LinkState::Armed {
                    self.stop("제어 갱신 만료 · 다시 지정하세요")
                }
                if let Some(t) = last_motion_sent_at.filter(|t| Some(*t) != self.last_sent) {
                    self.last_sent = Some(t);
                    if let Some((source, seq, rx)) = self.queued_frame.take() {
                        self.log.write("sent", json!({"source":source_name(source),"seq":seq,"rx_us":rx,"sent_us":self.log.time(t)}))
                    }
                }
                if let Some(a) = attitude.filter(|a| Some(a.received_at) != self.last_feedback) {
                    self.tilt_stable
                        .observe(a.received_at, a.value.tilt_deg, TILT_STILL_SPAN_DEG);
                    self.last_feedback = Some(a.received_at);
                    self.log.write("feedback",json!({"query_us":self.log.time(a.requested_at),"reply_us":self.log.time(a.received_at),"pan":a.value.pan_deg,"tilt":a.value.tilt_deg,"motor":motor.map(|s|s.value.position)}));
                }
            }
        }
    }
    fn tick(&mut self) -> View {
        let now = Instant::now();
        if self.ble_mode() {
            let was_ready = self.ble.ready();
            self.ble.poll();
            if let ZoomStep::TimedOut { target } = self.ble.zoom_step() {
                self.hold_zoom(ZoomHold::Motor(target));
                if self.jog_direction.is_some_and(Jog::zoom) {
                    self.finish_jog();
                }
            }
            if (was_ready && !self.ble.ready()) || (self.armed && !self.ble.armed()) {
                self.stop("Bluetooth 단절 또는 명령 만료 · 다시 지정하세요");
            }
        }
        if (self.intent || self.target.is_some() || self.jog_until.is_some())
            && now.duration_since(self.last_tick) >= CONTROL_AGE
        {
            self.stop("처리 지연 · 다시 지정하세요")
        }
        self.last_tick = now;
        if self.jog_until.is_some_and(|end| now >= end) {
            self.finish_jog();
        }
        if let Some(sim) = &mut self.sim {
            let simulated_motion = self.demand;
            #[cfg(feature = "ble-fixture")]
            let simulated_motion = if self.fixture {
                // Only the fixture converts accepted raw writes into synthetic camera motion.
                let raw = self.ble.fixture_rates();
                if let Some(position) = self.ble.fixture_optical_zoom() {
                    sim.zoom = position;
                }
                Demand {
                    pan: f32::from(raw.pan) * 0.6,
                    tilt: f32::from(raw.tilt) * 0.6,
                    zoom: None,
                }
            } else {
                simulated_motion
            };
            sim.tick(now, simulated_motion, self.cfg.mode)
        }
        let wifi = self.snapshot(Source::Sony);
        let sdi = self.snapshot(Source::Sdi);
        let challenge = self.sony_challenge();
        if let Some(inputs) = &self.inputs {
            let ids = [
                inputs.last_device_id(Source::Sony),
                inputs.last_device_id(Source::Sdi),
            ];
            if ids != self.last_device_ids {
                self.log
                    .write("opened_devices", json!({"sony_mac":ids[0],"sdi_id":ids[1]}));
                if let Some(mac) = ids[0].as_ref().filter(|_| self.cfg.sony_id.is_empty()) {
                    if self.ble_mode() && self.ble.ready() {
                        self.stop("새 Sony 카메라 · 영상 방향을 다시 확인하세요");
                        self.close_ble();
                    }
                    self.cfg.sony_id = mac.clone();
                    if let Err(e) = self.cfg.save(&self.dir) {
                        self.reason = format!("연결 MAC 저장 실패 · {e}")
                    }
                }
                self.last_device_ids = ids;
            }
        }
        let w = Self::live(&wifi);
        let s = Self::live(&sdi);
        let wifi_signal = if wifi.signal == Signal::Live && !w {
            Signal::Lost
        } else {
            wifi.signal
        };
        if self
            .route
            .update_signal(self.cfg.mode, wifi_signal, s, false, now)
        {
            self.stop("입력 변경 · 현재 화면에서 발표자를 클릭하세요");
            self.last_seq = None;
        }
        let active = self.route.active;
        let vp = active.map_or_else(Viewport::default, |a| self.cfg.viewport(a));
        self.frame = match active {
            Some(Source::Sony) => wifi.frame.clone(),
            Some(Source::Sdi) => sdi.frame.clone(),
            None => None,
        };
        #[cfg(feature = "ble-fixture")]
        if self.fixture {
            crate::bluetooth::fixture::inject_video_fault(
                &self.dir,
                &mut self.frame,
                self.last_seq.zip(self.last_frame_at),
            );
        }
        if let Some(f) = self.frame.clone() {
            let invalid_ble_frame = self.ble_mode()
                && (f.received_at > Instant::now()
                    || self
                        .last_seq
                        .zip(self.last_frame_at)
                        .is_some_and(|(seq, at)| {
                            f.seq < seq
                                || (f.seq == seq && f.received_at != at)
                                || (f.seq > seq && f.received_at <= at)
                        }));
            if invalid_ble_frame {
                if self.intent || self.target.is_some() || self.jog_until.is_some() {
                    self.stop("Bluetooth 영상 순번·시각 역전 · 다시 지정하세요");
                }
                self.frame = None;
                self.people.clear();
            } else if self.last_seq != Some(f.seq) {
                if self.ble_mode()
                    && (self.intent || self.target.is_some() || self.jog_until.is_some())
                    && self.last_seq.is_some()
                    && self.last_frame_at.is_some_and(|at| {
                        f.received_at.saturating_duration_since(at) >= CONTROL_AGE
                    })
                {
                    self.stop("영상 관측 공백 · 다시 지정하세요");
                }
                self.last_frame_at = Some(f.received_at);
                self.people = f.people.iter().filter_map(|p| vp.project(p)).collect();
                self.observations
                    .retain(|(_, t, _)| now.saturating_duration_since(*t) < PREVIEW_AGE);
                self.observations
                    .push_back((f.seq, f.received_at, self.people.clone()));
                self.last_seq = Some(f.seq);
                if !self.asleep && f.received_at.elapsed() < CONTROL_AGE {
                    self.process_frame(&f, vp)
                }
            }
            if f.received_at.elapsed() >= CONTROL_AGE
                && (self.intent || self.target.is_some() || self.jog_until.is_some())
            {
                self.stop("영상 지연 · 다시 지정하세요")
            }
        } else {
            self.people.clear()
        }
        if !self.asleep {
            self.poll()
        }
        let mut ble_status = self.ble.message();
        let link = if self.ble_mode() {
            if !self.link_error.is_empty() {
                ble_status.push_str(" · 직전 동작 오류 · ");
                ble_status.push_str(&self.link_error);
            }
            &ble_status
        } else if self.ready() {
            "연결됨"
        } else if !self.link_error.is_empty() {
            self.link_error.as_str()
        } else if self.sim.is_some() {
            "단절"
        } else {
            "응답 대기"
        };
        let ws = if self.sim.is_none() && self.cfg.mode != InputMode::Sdi {
            self.sony_support_error.as_deref().or_else(|| {
                (!self.cfg.sony_notice_v1_accepted)
                    .then_some("처음 사용하려면 ‘Sony Wi-Fi 사용 안내’를 열고 동의하세요.")
            })
        } else {
            None
        };
        let ws = ws.unwrap_or_else(|| input_status(Source::Sony, &wifi));
        let ss = input_status(Source::Sdi, &sdi);
        // Keep SDK free-form messages on screen only. Log typed signal states.
        let signals = format!("{:?} / {:?} / {link} / {active:?}", wifi.signal, sdi.signal);
        if signals != self.last_signals {
            self.log.write("inputs", json!(signals));
            self.last_signals = signals
        }
        let boxes = self
            .people
            .iter()
            .enumerate()
            .map(|(i, p)| json!({"bounds":p.bounds,"selected":Some(i)==self.matched}))
            .collect::<Vec<_>>();
        let raw = self
            .sim
            .as_ref()
            .zip(self.frame.as_ref())
            .map(|(sim, f)| sim.figures(f.source));
        let measured_head = self.measured_head();
        let start = self.start_head();
        let reason = if self.matched.is_some() && !self.intent {
            match start {
                Ok(head) if self.current_head() && head < 0.01 => {
                    "여백이 1% 미만이라 머리가 잘릴 수 있습니다 · 넓히거나 이대로 시작하세요"
                }
                Ok(_) => "대상 지정 · 추적 시작을 누르세요",
                Err(s) => s,
            }
        } else {
            &self.reason
        };
        let mut data = json!({"settings":self.cfg,"head":measured_head,"goal":self.goal(),"tracking":self.intent,"jogging":self.jog_until.is_some(),"can_jog":self.can_jog(),"active":active.map(source_name),"wifi":ws,"sdi":ss,"link":link,"epoch":self.epoch,
            "ble":self.ble_mode().then(|| self.ble.view()), "can_trial":self.ble_mode() && self.manual_ready() && self.ble.can_nudge(),
            "zoom_state":self.zoom_message(),"zoom_hold":self.zoom_held(),"can_verify_zoom":!self.ble_mode()&&self.zoom_held()&&self.ready()&&!self.intent&&self.jog_until.is_none()&&self.zoom().is_some(),
            "sony_device":self.last_device_ids[0],"sdi_device":self.last_device_ids[1],
            "sony_support_error":self.sony_support_error,
            "challenge":challenge.map(|c|json!({"mac":c.mac,"fingerprint":c.fingerprint})),
            "ready":self.ready(),"target":self.matched.is_some(),"armed":self.armed,"reason":reason,"settings_warning":self.settings_warning,"return_wifi":self.route.can_return(self.cfg.mode,w),
            "viewport":vp,"boxes":boxes,"figures":raw,"scene":self.sim.as_ref().map(|s|s.scene),"pan":self.demand.pan,"tilt":self.demand.tilt,"zoom":self.zoom(),
            "motor":if self.ble_mode() { self.ble.position() } else { self.rig.as_ref().and_then(|r|r.status().motor.map(|m|m.value.position)) },
            "seq":self.frame.as_ref().map(|f|f.seq),"age_ms":self.frame.as_ref().map(|f|f.received_at.elapsed().as_millis() as u64),
            "can_start":start.is_ok(),"force_sim":self.force_sim || self.fixture});
        data["can_zoom"] = json!(self.can_zoom());
        data["can_zoom_setup"] = json!(self.can_zoom_setup());
        let size = self.measured_size(self.cfg.shot);
        data["size"] = json!(size);
        data["measured_size"] = json!(size);
        data["size_goal"] = json!(self.goal().or(measured_head).and_then(|h| size_goal(
            self.cfg.shot,
            h,
            self.captured_size
        )));
        View {
            data,
            frame: self.frame.clone(),
            people: self.people.clone(),
            epoch: self.epoch,
        }
    }
}
fn source_name(s: Source) -> &'static str {
    match s {
        Source::Sony => "Wi-Fi",
        Source::Sdi => "AUX SDI",
    }
}

fn input_status(source: Source, snap: &Snapshot) -> &str {
    let error = snap.error.as_deref().unwrap_or("");
    match snap.signal {
        Signal::Disabled => "꺼짐",
        Signal::Connecting if source == Source::Sony => "카메라 검색 중",
        Signal::Connecting => "캡처 연결 중",
        Signal::Live if Engine::live(snap) => "수신 중",
        Signal::Live => "영상 지연",
        Signal::Stopped => "정지",
        Signal::Lost if error.is_empty() => "신호 없음",
        Signal::Lost if source == Source::Sony => error,
        Signal::Lost => match error {
            "Select an SDI capture device" => "장비 설정에서 캡처 장치를 찾아 선택하세요.",
            e if e.contains("permission") => {
                "시스템 설정의 개인정보 보호 및 보안에서 카메라 접근을 허용하세요."
            }
            e if e.contains("unavailable") || e.contains("disconnected") => {
                "선택한 캡처가 없습니다. USB 연결과 선택한 장치를 확인하세요."
            }
            _ => "신호 없음 · 캡처 연결과 ATEM AUX 출력을 확인하세요.",
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ble_partial_range_does_not_use_another_motors_can_fov_anchors() {
        let mut cfg = Settings {
            rehearsal: false,
            ..Settings::default()
        };
        cfg.lenses[0].calibrated = true;
        cfg.lenses[0].positions = [10, 100, 300];
        cfg.lenses[0].fov = [59., 36., 13.];
        let nominal = Engine::ble_framing(&cfg).unwrap();
        assert_eq!(
            nominal.horizontal_fov(Some(0.5)),
            Settings::default().horizontal_fov(Some(0.5))
        );
        assert_eq!(cfg.horizontal_fov(Some(0.5)), 36.);
        cfg.transport = Transport::Peak;
        assert!(Engine::ble_framing(&cfg).is_none());
    }

    #[test]
    fn adjacent_attitude_readings_settle_but_drift_and_feedback_gaps_restart_the_window() {
        let start = Instant::now();
        let at = |step: u64| start + Duration::from_millis(50 * step);
        let mut range = StableRange::default();
        for step in 0..=8 {
            let angle = if step % 2 == 0 { 12.3 } else { 12.4 };
            range.observe(at(step), angle, TILT_STILL_SPAN_DEG);
        }
        assert!(range.settled_at(at(8)));
        range.observe(at(9), 12.5, TILT_STILL_SPAN_DEG);
        assert!(!range.settled_at(at(9)));
        for step in 10..=17 {
            range.observe(at(step), 12.5, TILT_STILL_SPAN_DEG);
        }
        assert!(range.settled_at(at(17)));
        range.observe(at(22), 12.5, TILT_STILL_SPAN_DEG);
        assert!(!range.settled_at(at(22)));
    }
}
