use crate::{apple, auth::PROTOCOL, Config, Sample, SonyAuth, SonyChallenge};
use std::{
    env,
    io::{self, Read, Write},
    net::Shutdown,
    os::{
        fd::OwnedFd,
        unix::{fs::PermissionsExt, net::UnixStream},
    },
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

// stdin of the isolated SDK process is a bidirectional socket. SDK logging
// cannot corrupt this stream. Each request returns at most one latest JPEG.
const MAX_JPEG: usize = 16 * 1024 * 1024;
pub(crate) enum Error {
    Retry(String),
    Settings(String, Option<SonyChallenge>),
    Timeout,
}
impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        Self::Retry(format!(
            "Sony 헬퍼와 통신할 수 없습니다. 입력을 다시 열어 주세요. ({e})"
        ))
    }
}
impl From<String> for Error {
    fn from(s: String) -> Self {
        Self::Retry(s)
    }
}
impl From<&str> for Error {
    fn from(s: &str) -> Self {
        Self::Retry(s.into())
    }
}
// Legacy protocol 2 helpers used fixed English diagnostics, optionally
// followed by an SDK status code. New helpers supply display-ready Korean.
fn helper_message(message: &str, settings: bool) -> String {
    let operation = message.split(" (Sony SDK ").next().unwrap_or(message);
    let text = match operation {
        "Selected Sony IP camera unavailable" | "Enumerate cameras" => {
            "Sony 카메라를 찾지 못했습니다. 같은 Wi-Fi와 PC 원격 설정, 저장한 MAC을 확인하세요."
        }
        "Ambiguous Sony IP camera selection; configure its MAC" => {
            "Sony 카메라가 여러 대입니다. 장치 상세에서 사용할 MAC을 지정하세요."
        }
        "Sony SDK initialization failed" => {
            "Sony Wi-Fi 부품을 초기화하지 못했습니다. 지원 macOS 버전과 설치본을 확인하세요."
        }
        "Verify the fingerprint on the camera and supply Sony access credentials" => {
            "카메라 본체에서 지문을 확인한 뒤 Sony 카메라 인증을 누르세요."
        }
        "Sony SSH fingerprint mismatch; verify the camera" => {
            "Sony 카메라 지문이 달라졌습니다. 본체 지문을 다시 대조하세요."
        }
        "Sony user authentication failed"
        | "Check Sony access authentication and verify the camera fingerprint" => {
            "Sony 접근 인증에 실패했습니다. 본체의 지문과 계정을 확인한 뒤 다시 인증하세요."
        }
        "Camera does not advertise the expected SSH authentication mode"
        | "Invalid Sony SSH fingerprint"
        | "Get SSH fingerprint" => "Sony 접근 인증 설정과 지문을 확인하고 입력을 다시 여세요.",
        "Connect"
        | "Sony connection callback timed out"
        | "Sony connection refused or disconnected" => {
            "Sony 카메라 연결에 실패했습니다. PC 원격 설정과 다른 원격 앱의 연결을 확인하세요."
        }
        _ if message.chars().any(|c| ('가'..='힣').contains(&c)) => return message.into(),
        _ if settings => "Sony 연결 설정을 확인하고 입력을 다시 여세요.",
        _ => "Sony 영상 연결이 끊겼습니다. 카메라와 Wi-Fi를 확인하세요.",
    };
    format!("{text}{}", &message[operation.len()..])
}

fn settings(body: &[u8]) -> Error {
    let mut parts = body.splitn(3, |b| *b == b'\n');
    let id = parts
        .next()
        .and_then(|s| std::str::from_utf8(s).ok())
        .and_then(mac);
    let fp = parts
        .next()
        .and_then(|s| std::str::from_utf8(s).ok())
        .filter(|s| {
            !s.is_empty()
                && s.len() <= 128
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"+/=".contains(&b))
        });
    let message = parts
        .next()
        .and_then(|s| std::str::from_utf8(s).ok())
        .unwrap_or("Sony 카메라의 접근 인증 설정을 확인하세요.");
    Error::Settings(
        helper_message(message, true),
        id.zip(fp).map(|(mac, fp)| SonyChallenge {
            mac,
            fingerprint: fp.into(),
        }),
    )
}
pub(crate) struct Camera {
    socket: UnixStream,
    child: Child,
}

/// Check the same installation used by Camera::open without launching the SDK.
pub fn sony_connection_support(config: &Config) -> Result<(), String> {
    helper(config).map(|_| ()).map_err(String::from)
}

fn executable(path: &Path) -> bool {
    path.metadata()
        .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

fn helper(config: &Config) -> Result<PathBuf, &'static str> {
    if let Some(path) = &config.sony_helper {
        if !path.is_absolute() || !executable(path) {
            return Err("지정한 Sony 헬퍼를 찾을 수 없습니다. 장치 상세에서 앱 기본 연결 사용을 선택하세요. 기본 연결이 없으면 Wi-Fi 내장판을 설치하거나 유선 캡처 전용을 선택하세요.");
        }
        return Ok(path.clone());
    }
    if let Ok(exe) = env::current_exe() {
        if let Some(macos) = exe.parent().filter(|p| p.ends_with("Contents/MacOS")) {
            let path = macos.join("autoptz-sony");
            let contents = macos.parent().unwrap();
            if executable(&path) {
                let frameworks = contents.join("Frameworks");
                if !frameworks.join("libCr_Core.dylib").is_file() {
                    return Err("앱에 Sony Wi-Fi 라이브러리가 누락됐습니다. Wi-Fi 내장판을 다시 설치하거나 유선 캡처 전용을 선택하세요.");
                }
                let adapter = frameworks.join("CrAdapter");
                if !["libCr_PTP_IP.dylib", "Cr_PTP_IP.dylib"]
                    .iter()
                    .any(|name| adapter.join(name).is_file())
                {
                    return Err("앱에 Sony Wi-Fi 어댑터가 누락됐습니다. Wi-Fi 내장판을 다시 설치하거나 유선 캡처 전용을 선택하세요.");
                }
                return Ok(path);
            }
            // A damaged Wi-Fi bundle must surface its error even on a Mac
            // with an older standalone installation.
            if path.exists() || contents.join("Resources/Sony-Licenses").exists() {
                return Err("앱의 Sony Wi-Fi 헬퍼가 누락됐거나 실행 권한이 없습니다. Wi-Fi 내장판을 다시 설치하거나 유선 캡처 전용을 선택하세요.");
            }
        }
    }
    if let Some(home) = env::var_os("HOME") {
        let dir = Path::new(&home).join("Library/Application Support/AutoPTZ/Sony");
        let path = dir.join("autoptz-sony");
        if executable(&path) {
            return Ok(path);
        }
    }
    Err("Sony Wi-Fi 부품이 없습니다. Wi-Fi 내장판을 설치하거나 유선 캡처 전용을 선택하세요.")
}

impl Camera {
    pub fn open(
        config: &mut Config,
        auth: Option<&SonyAuth>,
        stop: &dyn Fn() -> bool,
    ) -> Result<Self, Error> {
        let path = helper(config).map_err(|msg| Error::Settings(msg.into(), None))?;
        let id = config.sony_id.as_deref().unwrap_or("");
        if !id.is_empty() && mac(id).is_none() {
            return Err(Error::Settings(
                "장비 설정에서 Sony 카메라 MAC 주소를 확인하세요.".into(),
                None,
            ));
        }
        let (socket, peer) = UnixStream::pair()?;
        socket.set_read_timeout(Some(Duration::from_millis(75)))?;
        socket.set_write_timeout(Some(Duration::from_millis(100)))?;
        let mut command = Command::new(&path);
        command.env_clear();
        for key in ["HOME", "TMPDIR"] {
            if let Some(value) = env::var_os(key) {
                command.env(key, value);
            }
        }
        let child = command
            .arg("--autoptz-video-v2")
            .arg(id)
            .current_dir(path.parent().unwrap())
            .stdin(Stdio::from(OwnedFd::from(peer)))
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| Error::Settings(format!("Sony 헬퍼를 실행할 수 없습니다. 앱 설치 상태와 지정한 헬퍼의 실행 권한을 확인하세요. ({e})"), None))?;
        // Command owns a copy of the peer fd. Close it here so a helper that
        // exits before sending its version produces EOF on the app socket.
        drop(command);
        let mut camera = Self { socket, child };
        let (tag, version) = camera.packet(stop, Duration::from_secs(4)).map_err(|err| match err {
            Error::Timeout => Error::Retry("Sony 헬퍼 시작이 지연되고 있습니다. 잠시 후 자동으로 다시 연결합니다.".into()),
            _ => Error::Settings(
                "Sony Wi-Fi 부품을 불러올 수 없습니다. 앱의 지원 macOS 버전을 확인하고 Wi-Fi 내장판을 다시 설치하세요."
                    .into(),
                None,
            ),
        })?;
        if tag != b'V' || version != PROTOCOL {
            return Err(Error::Settings(
                "Sony 헬퍼 버전이 맞지 않습니다. 장치 상세에서 앱 기본 연결 사용을 선택하거나 Wi-Fi 내장판을 갱신하세요.".into(),
                None,
            ));
        }
        match auth {
            Some(a) => a.send(&mut camera.socket),
            None => SonyAuth::empty().send(&mut camera.socket),
        }?;
        let (tag, body) = camera.packet(stop, Duration::from_secs(15))?;
        let selected = std::str::from_utf8(&body).ok().and_then(mac);
        if tag != b'I' || selected.is_none() || (!id.is_empty() && mac(id) != selected) {
            return Err("예상한 Sony 카메라와 다릅니다. 장비 설정의 MAC 주소를 확인하세요.".into());
        }
        // Reconnect only to the initially selected network camera.
        config.sony_id = selected;
        Ok(camera)
    }
    fn read(
        &mut self,
        mut buf: &mut [u8],
        stop: &dyn Fn() -> bool,
        deadline: Instant,
    ) -> Result<(), Error> {
        while !buf.is_empty() {
            if stop() {
                return Err("Sony 영상 입력이 정지했습니다.".into());
            }
            if Instant::now() >= deadline {
                return Err(Error::Timeout);
            }
            match self.socket.read(buf) {
                Ok(0) => return Err("Sony 헬퍼 연결이 끊겼습니다. 입력을 다시 열어 주세요.".into()),
                Ok(n) => buf = &mut buf[n..],
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::TimedOut
                            | io::ErrorKind::WouldBlock
                            | io::ErrorKind::Interrupted
                    ) => {}
                Err(e) => return Err(e.into()),
            }
        }
        Ok(())
    }
    fn packet(
        &mut self,
        stop: &dyn Fn() -> bool,
        timeout: Duration,
    ) -> Result<(u8, Vec<u8>), Error> {
        let deadline = Instant::now() + timeout;
        let mut header = [0; 5];
        self.read(&mut header, stop, deadline)?;
        let len = u32::from_be_bytes(header[1..].try_into().unwrap()) as usize;
        let limit = match header[0] {
            b'I' => 32,
            b'J' => MAX_JPEG,
            b'N' => 0,
            b'E' => 512,
            b'V' => 32,
            b'C' => 680,
            _ => {
                return Err("Sony 헬퍼 응답 형식이 맞지 않습니다. 입력을 다시 열어 주세요.".into())
            }
        };
        if len > limit {
            return Err("Sony 헬퍼 응답 크기가 너무 큽니다. 입력을 다시 열어 주세요.".into());
        }
        let mut body = vec![0; len];
        self.read(&mut body, stop, deadline)?;
        if header[0] == b'E' {
            return Err(helper_message(&String::from_utf8_lossy(&body), false).into());
        }
        if header[0] == b'C' {
            return Err(settings(&body));
        }
        Ok((header[0], body))
    }
    pub fn poll(&mut self, stop: &dyn Fn() -> bool) -> Result<Option<Sample>, Error> {
        let received_at = Instant::now();
        self.socket.write_all(b"F")?;
        match self.packet(stop, Duration::from_secs(2))? {
            (b'N', _) => Ok(None),
            (b'J', data) => Ok(apple::decode(&data)
                .ok()
                .map(|image| Sample { image, received_at })),
            _ => Err(
                "Sony 라이브뷰 영상을 읽지 못했습니다. 촬영 모드와 원격 설정을 확인하세요.".into(),
            ),
        }
    }
}
fn mac(id: &str) -> Option<String> {
    let compact: String = id.chars().filter(|c| !matches!(c, ':' | '-')).collect();
    (compact.len() == 12 && compact.bytes().all(|b| b.is_ascii_hexdigit()))
        .then(|| compact.to_ascii_lowercase())
}
impl Drop for Camera {
    fn drop(&mut self) {
        let _ = self.socket.shutdown(Shutdown::Both);
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            match self.child.try_wait() {
                Ok(Some(_)) => return,
                Ok(None) => thread::sleep(Duration::from_millis(10)),
                Err(_) => break,
            }
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_packets_keep_distinct_actions_and_translate_legacy_sdk_messages() {
        for message in [
            "Sony Wi-Fi 부품이 없습니다. Wi-Fi 내장판을 설치하세요.",
            "앱에 Sony Wi-Fi 헬퍼가 누락됐습니다. Wi-Fi 내장판을 다시 설치하세요.",
            "Sony Wi-Fi 어댑터를 불러올 수 없습니다. Wi-Fi 내장판을 다시 설치하세요.",
            "Sony Wi-Fi 부품을 초기화하지 못했습니다. 지원 macOS를 확인하세요.",
        ] {
            let Error::Settings(action, None) = settings(format!("\n\n{message}").as_bytes())
            else {
                panic!("설치 오류에 카메라 인증 요청이 생겼습니다");
            };
            assert_eq!(action, message);
        }
        assert!(helper_message("Selected Sony IP camera unavailable", false).contains("같은 Wi-Fi"));
        let failed = helper_message("Connect (Sony SDK 0x00008201)", false);
        assert!(failed.contains("다른 원격 앱") && failed.ends_with("(Sony SDK 0x00008201)"));
    }
}
