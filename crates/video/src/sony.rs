use crate::{apple, auth::PROTOCOL, Config, Sample, SonyAuth, SonyChallenge};
use std::{
    env,
    io::{self, Read, Write},
    net::Shutdown,
    os::{fd::OwnedFd, unix::net::UnixStream},
    path::PathBuf,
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
        .unwrap_or("Check Sony authentication settings");
    Error::Settings(
        message.into(),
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
impl Camera {
    pub fn open(
        config: &mut Config,
        auth: Option<&SonyAuth>,
        stop: &dyn Fn() -> bool,
    ) -> Result<Self, Error> {
        let path = match &config.sony_helper {
            Some(p) => p.clone(),
            None => PathBuf::from(env::var_os("HOME").ok_or("Sony helper path required")?)
                .join("Library/Application Support/AutoPTZ/Sony/autoptz-sony"),
        };
        if !path.is_absolute() {
            return Err("Sony helper needs an absolute path".into());
        }
        let id = config.sony_id.as_deref().unwrap_or("");
        if !id.is_empty() && mac(id).is_none() {
            return Err("Invalid Sony MAC address".into());
        }
        let (socket, peer) = UnixStream::pair().map_err(|e| e.to_string())?;
        socket
            .set_read_timeout(Some(Duration::from_millis(75)))
            .map_err(|e| e.to_string())?;
        socket
            .set_write_timeout(Some(Duration::from_millis(100)))
            .map_err(|e| e.to_string())?;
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
            .current_dir(path.parent().ok_or("Missing helper directory")?)
            .stdin(Stdio::from(OwnedFd::from(peer)))
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("Sony SDK helper {}: {e}", path.display()))?;
        let mut camera = Self { socket, child };
        let (tag, version) = camera.packet(stop, Duration::from_secs(4)).map_err(|_| {
            Error::Settings(
                "Could not start Sony helper protocol 2; verify the installed helper and SDK"
                    .into(),
                None,
            )
        })?;
        if tag != b'V' || version != PROTOCOL {
            return Err(Error::Settings(
                "Update the Sony helper to protocol 2".into(),
                None,
            ));
        }
        match auth {
            Some(a) => a.send(&mut camera.socket),
            None => SonyAuth::empty().send(&mut camera.socket),
        }
        .map_err(|e| e.to_string())?;
        let (tag, body) = camera.packet(stop, Duration::from_secs(15))?;
        let selected = std::str::from_utf8(&body).ok().and_then(mac);
        if tag != b'I' || selected.is_none() || (!id.is_empty() && mac(id) != selected) {
            return Err("Sony helper returned an unexpected camera identity".into());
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
    ) -> Result<(), String> {
        while !buf.is_empty() {
            if stop() {
                return Err("Sony capture stopped".into());
            }
            if Instant::now() >= deadline {
                return Err("Sony SDK reply timed out".into());
            }
            match self.socket.read(buf) {
                Ok(0) => return Err("Sony helper closed its connection".into()),
                Ok(n) => buf = &mut buf[n..],
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::TimedOut
                            | io::ErrorKind::WouldBlock
                            | io::ErrorKind::Interrupted
                    ) => {}
                Err(e) => return Err(e.to_string()),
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
            _ => return Err("Invalid Sony helper packet".into()),
        };
        if len > limit {
            return Err("Oversized Sony helper packet".into());
        }
        let mut body = vec![0; len];
        self.read(&mut body, stop, deadline)?;
        if header[0] == b'E' {
            return Err(String::from_utf8_lossy(&body).into_owned().into());
        }
        if header[0] == b'C' {
            return Err(settings(&body));
        }
        Ok((header[0], body))
    }
    pub fn poll(&mut self, stop: &dyn Fn() -> bool) -> Result<Option<Sample>, Error> {
        let received_at = Instant::now();
        self.socket.write_all(b"F").map_err(|e| e.to_string())?;
        match self.packet(stop, Duration::from_secs(2))? {
            (b'N', _) => Ok(None),
            (b'J', data) => Ok(apple::decode(&data)
                .ok()
                .map(|image| Sample { image, received_at })),
            _ => Err("Expected Sony live view JPEG".into()),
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
