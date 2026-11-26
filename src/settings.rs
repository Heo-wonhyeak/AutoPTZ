use autoptz_gimbal::{GatewayConfig, LensCalibration, LensPoint};
use autoptz_video::{Config, Mode, Person, Source};
use serde::{Deserialize, Serialize};
use std::{
    fs, io,
    net::SocketAddrV4,
    path::{Path, PathBuf},
};

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub enum Transport {
    #[default]
    Bluetooth,
    Peak,
}
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub enum InputMode {
    Wifi,
    #[default]
    Auto,
    Sdi,
}
impl From<InputMode> for Mode {
    fn from(m: InputMode) -> Self {
        match m {
            InputMode::Wifi => Self::WifiOnly,
            InputMode::Auto => Self::WifiPreferred,
            InputMode::Sdi => Self::SdiOnly,
        }
    }
}
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub enum Shot {
    #[default]
    Current,
    Full,
    Knee,
    Waist,
    Bust,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum HeadroomMode {
    #[default]
    Current,
    Fixed,
}

/// Normalized upright sensor rectangle, followed by optional horizontal reflection.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Viewport {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub mirror: bool,
}
impl Default for Viewport {
    fn default() -> Self {
        Self {
            x: 0.,
            y: 0.,
            w: 1.,
            h: 1.,
            mirror: false,
        }
    }
}
impl Viewport {
    pub fn project(&self, p: &Person) -> Option<Person> {
        let x = |x: f32| {
            let u = (x - self.x) / self.w;
            if self.mirror {
                1. - u
            } else {
                u
            }
        };
        let y = |y: f32| (y - self.y) / self.h;
        let mut q = p.clone();
        q.torso = [x(p.torso[0]), y(p.torso[1])];
        if !q.torso.iter().all(|v| (0.0..=1.).contains(v)) {
            return None;
        }
        let left = x(p.bounds[0]);
        let right = x(p.bounds[2]);
        q.bounds = [
            left.min(right).max(0.),
            y(p.bounds[1]).max(0.),
            left.max(right).min(1.),
            y(p.bounds[3]).min(1.),
        ];
        let visible_y = |value: Option<f32>| value.map(y).filter(|v| (0.0..=1.).contains(v));
        q.head_top = visible_y(p.head_top);
        q.shoulder_y = visible_y(p.shoulder_y);
        q.shoulders = p.shoulders.map(|s| s / self.w);
        q.torso_height = p.torso_height.map(|s| s / self.h);
        Some(q)
    }
    fn valid(&self) -> bool {
        self.x >= 0.
            && self.y >= 0.
            && self.w >= 0.2
            && self.h >= 0.2
            && self.x + self.w <= 1.00001
            && self.y + self.h <= 1.00001
    }
}
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Lens {
    pub calibrated: bool,
    pub positions: [u16; 3],
    pub fov: [f32; 3],
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ZoomHold {
    Motor(u16),
    Framing,
}
impl ZoomHold {
    pub fn message(self) -> String {
        match self {
            Self::Motor(target) => format!("줌 보류 · 목표 {target} 도달 시간 초과"),
            Self::Framing => "줌 보류 · 모터 이동과 관측 화각 불일치".into(),
        }
    }
}
impl Lens {
    pub fn calibration(&self) -> Option<LensCalibration> {
        if !self.calibrated {
            return None;
        }
        let point = |i: usize| LensPoint {
            position: self.positions[i],
            horizontal_fov_deg: self.fov[i],
        };
        Some(LensCalibration {
            wide: point(0),
            mid: point(1),
            tele: point(2),
        })
    }
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub rehearsal: bool,
    pub transport: Transport,
    pub mode: InputMode,
    pub shot: Shot,
    pub headroom_mode: HeadroomMode,
    pub headroom: f32,
    pub camera: String,
    pub aux_camera: String,
    pub sdi_id: String,
    pub sony_id: String,
    pub sony_helper: String,
    pub sony_notice_v1_accepted: bool,
    pub local: String,
    pub gateway: String,
    pub wifi_view: Viewport,
    pub sdi_view: Viewport,
    pub lens_index: usize,
    pub lenses: [Lens; 2],
    pub zoom_holds: [Option<ZoomHold>; 2],
    pub auto_zoom: bool,
    pub invert_pan: bool,
    pub invert_tilt: bool,
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            rehearsal: true,
            transport: Transport::Bluetooth,
            mode: InputMode::Auto,
            shot: Shot::Current,
            headroom_mode: HeadroomMode::Current,
            headroom: 0.08,
            camera: "FX30".into(),
            aux_camera: String::new(),
            sdi_id: String::new(),
            sony_id: String::new(),
            sony_helper: String::new(),
            sony_notice_v1_accepted: false,
            local: String::new(),
            gateway: String::new(),
            wifi_view: Viewport::default(),
            sdi_view: Viewport::default(),
            lens_index: 0,
            lenses: Default::default(),
            zoom_holds: [None; 2],
            auto_zoom: true,
            invert_pan: false,
            invert_tilt: false,
        }
    }
}
pub fn nominal_focal_mm(lens_index: usize, zoom: f32) -> f32 {
    let tele = if lens_index == 0 { 350. } else { 180. };
    70. + (tele - 70.) * zoom.clamp(0., 1.)
}
impl Settings {
    pub(crate) fn same_sony_camera(&self, id: &str) -> bool {
        self.sony_id
            .replace([':', '-'], "")
            .eq_ignore_ascii_case(&id.replace([':', '-'], ""))
    }
    pub(crate) fn same_ble_mapping(&self, next: &Self) -> bool {
        self.rehearsal == next.rehearsal
            && self.transport == next.transport
            && self.invert_pan == next.invert_pan
            && self.invert_tilt == next.invert_tilt
            && self.wifi_view == next.wifi_view
            && self.sdi_view == next.sdi_view
            && self.same_sony_camera(&next.sony_id)
            && self.sdi_id == next.sdi_id
            && self.camera == next.camera
            && self.aux_camera == next.aux_camera
    }
    pub fn horizontal_fov(&self, zoom: Option<f32>) -> f32 {
        let z = zoom.unwrap_or(1.).clamp(0., 1.);
        if !self.rehearsal {
            if let Some(c) = self.calibration() {
                // The gimbal fraction already interpolates the measured mid point.
                return c.wide.horizontal_fov_deg
                    + z * (c.tele.horizontal_fov_deg - c.wide.horizontal_fov_deg);
            }
        }
        2. * (23.3 / (2. * nominal_focal_mm(self.lens_index, z)))
            .atan()
            .to_degrees()
    }
    pub fn viewport(&self, s: Source) -> Viewport {
        match s {
            Source::Sony => self.wifi_view,
            Source::Sdi => self.sdi_view,
        }
    }
    pub fn calibration(&self) -> Option<LensCalibration> {
        self.lenses[self.lens_index].calibration()
    }
    pub fn endpoints(&self) -> Result<Option<GatewayConfig>, String> {
        if self.local.is_empty() && self.gateway.is_empty() {
            return Ok(None);
        }
        let parse = |s: &str| -> Result<SocketAddrV4, String> {
            s.parse()
                .map_err(|_| "맥·게이트웨이의 IPv4 주소와 포트를 함께 입력하세요.".into())
        };
        let local = parse(&self.local)?;
        let gateway = parse(&self.gateway)?;
        if (local.port() == 0 && !(local.ip().is_loopback() && gateway.ip().is_loopback()))
            || gateway.port() == 0
            || [local.ip(), gateway.ip()]
                .iter()
                .any(|ip| ip.is_unspecified() || ip.is_multicast() || ip.is_broadcast())
        {
            return Err("제어망의 유효한 개별 주소와 포트가 필요합니다.".into());
        }
        Ok(Some(GatewayConfig { local, gateway }))
    }
    pub fn validate(&self) -> Result<(), String> {
        self.endpoints()?;
        if self.lens_index >= self.lenses.len()
            || self
                .lenses
                .iter()
                .filter_map(Lens::calibration)
                .any(|c| !c.is_valid())
        {
            return Err("렌즈 보정의 위치 및 화각 세 지점을 확인하세요.".into());
        }
        if !(0.03..=0.25).contains(&self.headroom)
            || ![self.sdi_view, self.wifi_view].iter().all(Viewport::valid)
        {
            return Err("헤드룸 3~25%와 유효 영상 영역을 확인하세요.".into());
        }
        if !self.sony_helper.is_empty() && !Path::new(&self.sony_helper).is_absolute() {
            return Err("Sony 헬퍼의 절대 경로를 입력하세요.".into());
        }
        if !self.sony_id.is_empty() {
            let mac = self.sony_id.replace([':', '-'], "");
            if mac.len() != 12 || !mac.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err("Sony 카메라의 MAC 주소를 확인하세요.".into());
            }
        }
        if self.camera.trim().is_empty() {
            return Err("카메라 프로파일 이름을 입력하세요.".into());
        }
        Ok(())
    }
    pub fn video(&self) -> Config {
        let value = |s: &str| (!s.is_empty()).then(|| s.to_owned());
        Config {
            mode: self.mode.into(),
            sdi_id: value(&self.sdi_id),
            sony_id: value(&self.sony_id),
            sony_helper: value(&self.sony_helper).map(PathBuf::from),
        }
    }
    pub fn load(dir: &Path) -> io::Result<Self> {
        let bytes = match fs::read(dir.join("settings.json")) {
            Ok(b) => b,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => return Err(e),
        };
        let mut record: serde_json::Value = serde_json::from_slice(&bytes)?;
        if record.get("transport").is_none()
            && ["gateway", "local"].iter().any(|key| {
                record
                    .get(key)
                    .and_then(|v| v.as_str())
                    .is_some_and(|s| !s.trim().is_empty())
            })
        {
            record["transport"] = serde_json::json!(Transport::Peak);
        }
        // Previously saved percentages were active control targets.
        if record.get("headroom").is_some() && record.get("shot").is_none() {
            record["shot"] = serde_json::json!(Shot::Bust);
        }
        if record.get("headroom").is_some() && record.get("headroom_mode").is_none() {
            record["headroom_mode"] = serde_json::json!(HeadroomMode::Fixed);
        }
        let s: Self = serde_json::from_value(record)?;
        s.validate().map_err(io::Error::other)?;
        Ok(s)
    }
    pub fn save(&self, dir: &Path) -> io::Result<()> {
        self.validate().map_err(io::Error::other)?;
        let tmp = dir.join("settings.json.tmp");
        fs::write(&tmp, serde_json::to_vec_pretty(self)?)?;
        fs::rename(tmp, dir.join("settings.json"))
    }
}
