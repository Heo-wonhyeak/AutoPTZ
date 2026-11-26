use autoptz::bluetooth::Direction;
use autoptz::runtime::{Action, App, Jog, View};
use std::{
    ffi::{c_char, CStr, CString},
    fs::{self, OpenOptions},
    io,
    os::fd::AsRawFd,
    path::PathBuf,
    ptr,
    sync::Arc,
};

extern "C" {
    fn operator_run(app: *mut std::ffi::c_void);
    fn operator_error(message: *const c_char);
}
fn string(s: String) -> *mut c_char {
    CString::new(s.replace('\0', " ")).unwrap().into_raw()
}
#[no_mangle]
unsafe extern "C" fn ptz_free(s: *mut c_char) {
    if !s.is_null() {
        drop(CString::from_raw(s))
    }
}
#[no_mangle]
unsafe extern "C" fn ptz_view(app: *const App) -> *const View {
    Arc::into_raw((*app).view())
}
#[no_mangle]
unsafe extern "C" fn ptz_retain(v: *const View) {
    if !v.is_null() {
        Arc::increment_strong_count(v);
    }
}
#[no_mangle]
unsafe extern "C" fn ptz_release(v: *const View) {
    if !v.is_null() {
        drop(Arc::from_raw(v))
    }
}
#[no_mangle]
unsafe extern "C" fn ptz_json(v: *const View) -> *mut c_char {
    string((*v).data.to_string())
}
#[no_mangle]
unsafe extern "C" fn ptz_pixels(v: *const View, w: *mut u32, h: *mut u32) -> *const u8 {
    let Some(f) = &(*v).frame else {
        return ptr::null();
    };
    *w = f.image.width;
    *h = f.image.height;
    if f.image.bgra.is_empty() {
        ptr::null()
    } else {
        f.image.bgra.as_ptr()
    }
}
#[no_mangle]
unsafe extern "C" fn ptz_action(
    app: *const App,
    v: *const View,
    name: *const c_char,
    value: *const c_char,
    x: f64,
    y: f64,
    gesture_age: f64,
) -> *mut c_char {
    let entered = std::time::Instant::now();
    let name = CStr::from_ptr(name).to_string_lossy();
    let val = CStr::from_ptr(value).to_string_lossy();
    let result = (|| {
        let a = match name.as_ref() {
            "stop" => Action::Stop,
            "manual" => Action::Manual,
            "sleep" => Action::Sleep,
            "wake" => Action::Wake,
            "start" => Action::Start,
            "pan_left" | "pan_right" | "tilt_up" | "tilt_down" | "zoom_in" | "zoom_out" => {
                let dir = match name.as_ref() {
                    "pan_left" => Jog::Left,
                    "pan_right" => Jog::Right,
                    "tilt_up" => Jog::Up,
                    "tilt_down" => Jog::Down,
                    "zoom_in" => Jog::ZoomIn,
                    _ => Jog::ZoomOut,
                };
                match val.as_ref() {
                    "" => Action::Jog(dir),
                    "renew" => Action::Renew(dir),
                    _ => return Err("수동 조작 값 오류".into()),
                }
            }
            "end_manual" => Action::EndManual,
            "wifi" => Action::ReturnWifi,
            "reconnect" => Action::Reconnect,
            "ble_scan" => Action::ScanBle,
            "ble_connect" => Action::ConnectBle(val.into_owned()),
            "ble_disconnect" => Action::DisconnectBle,
            "ble_consent" => Action::ConsentBle,
            "ble_verify" => Action::VerifyBle,
            "ble_zoom_wide" | "ble_zoom_tele" => Action::CaptureBleZoom {
                channel: val
                    .parse::<u8>()
                    .ok()
                    .filter(|n| *n < 3)
                    .ok_or("모터 채널을 선택하세요.")?,
                wide: name == "ble_zoom_wide",
            },
            "ble_zoom_verify" => Action::VerifyBleZoom,
            "ble_zoom_clear" => Action::ClearBleZoom,
            "ble_nudge" => Action::NudgeBle(match val.as_ref() {
                "left" => Direction::Left,
                "right" => Direction::Right,
                "up" => Direction::Up,
                "down" => Direction::Down,
                _ => return Err("시험 방향을 확인하세요.".into()),
            }),
            "restart_video" => Action::RestartVideo,
            "verify_zoom" => Action::VerifyZoom,
            "environment" => Action::Environment(val == "sim"),
            "fault" => Action::Fault(val.into_owned()),
            "pick" if !v.is_null() => {
                Arc::increment_strong_count(v);
                Action::Pick(Arc::from_raw(v), [x as f32, y as f32])
            }
            "mode" => Action::Mode(
                serde_json::from_value(val.as_ref().into()).map_err(|e| format!("{e}"))?,
            ),
            "shot" => Action::Shot(
                serde_json::from_value(val.as_ref().into()).map_err(|e| format!("{e}"))?,
            ),
            "headroom" => Action::Headroom(x as f32),
            "headroom_mode" => Action::HeadroomMode(
                serde_json::from_value(val.as_ref().into()).map_err(|e| format!("{e}"))?,
            ),
            "scene" => Action::Scene(
                serde_json::from_value(val.as_ref().into()).map_err(|e| format!("{e}"))?,
            ),
            "settings" => Action::SettingsPatch(
                serde_json::from_str(&val).map_err(|e| format!("설정 형식 오류 · {e}"))?,
            ),
            _ => return Err("알 수 없는 동작".into()),
        };
        if a.needs_current_view() {
            if !(0.0..0.18).contains(&gesture_age) {
                return Err("운영 입력 만료".into());
            }
            (*app).action_at(
                a,
                v.as_ref().ok_or("현재 화면을 확인하세요.")?,
                entered - std::time::Duration::from_secs_f64(gesture_age),
            )
        } else {
            (*app).action(a)
        }
    })();
    result.err().map_or(ptr::null_mut(), string)
}
#[no_mangle]
unsafe extern "C" fn ptz_authenticate(
    app: *const App,
    mac: *const c_char,
    fingerprint: *const c_char,
    user: *const c_char,
    password: *const c_char,
) -> *mut c_char {
    let owned = |s| {
        CStr::from_ptr(s)
            .to_str()
            .map(str::to_owned)
            .map_err(|_| "Sony 인증 문자열 형식을 확인하세요.".to_string())
    };
    let result = (|| {
        let expected = autoptz_video::SonyChallenge {
            mac: owned(mac)?,
            fingerprint: owned(fingerprint)?,
        };
        let auth = autoptz_video::SonyAuth::new(
            owned(user)?,
            owned(password)?,
            expected.fingerprint.clone(),
        )
        .map_err(|_| "Sony 사용자 이름·암호·지문 형식을 확인하세요.".to_string())?;
        (*app).action(Action::Authenticate(expected, auth))
    })();
    result.err().map_or(ptr::null_mut(), string)
}
#[no_mangle]
unsafe extern "C" fn ptz_devices(app: *const App) -> *mut c_char {
    if app.is_null()
        || (*app).view().data["force_sim"] != false
        || (*app).view().data["settings"]["rehearsal"] != false
    {
        return string(r#"{"error":"격리 환경에서는 캡처 장치를 검색하지 않습니다."}"#.into());
    }
    let list = match autoptz_video::list_sdi() {
        Ok(d) => {
            serde_json::json!({"devices":d.iter().map(|d|serde_json::json!({"id":d.id,"name":d.name})).collect::<Vec<_>>() })
        }
        Err(e) => serde_json::json!({"error":e}),
    };
    string(list.to_string())
}
#[no_mangle]
unsafe extern "C" fn ptz_shutdown(app: *mut App) {
    (*app).shutdown();
}
fn run() -> io::Result<()> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let (dir, force) = match args.as_slice() {
        #[cfg(feature = "ble-fixture")]
        [flag, path] if flag == "--isolated-ble-fixture" || flag == "--isolated-ble-ui" => {
            (PathBuf::from(path), false)
        }
        [flag, path] if flag == "--isolated-rehearsal" => (PathBuf::from(path), true),
        [] => (
            PathBuf::from(
                std::env::var_os("HOME").ok_or_else(|| io::Error::other("사용자 홈 경로 없음"))?,
            )
            .join("Library/Application Support/AutoPTZ"),
            false,
        ),
        _ => {
            return Err(io::Error::other(
                "지원 인자 · --isolated-rehearsal <설정 폴더>",
            ))
        }
    };
    fs::create_dir_all(&dir)?;
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join("operator.lock"))?;
    if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return Err(io::Error::other(
            "이 운영 프로파일의 Auto PTZ가 이미 실행 중입니다.",
        ));
    }
    #[cfg(feature = "ble-fixture")]
    if args
        .first()
        .is_some_and(|arg| arg == "--isolated-ble-fixture" || arg == "--isolated-ble-ui")
    {
        let mut app = App::open_ble_fixture(dir)?;
        if args[0] == "--isolated-ble-ui" {
            unsafe extern "C" {
                fn operator_fixture_ui(app: *mut std::ffi::c_void) -> i32;
            }
            if unsafe { operator_fixture_ui((&mut app as *mut App).cast()) } != 1 {
                return Err(io::Error::other("격리 장비 패널 초기 상태 확인 실패"));
            }
            return Ok(());
        }
        return fixture_actions(&app);
    }
    let mut app = App::open(dir, force)?;
    unsafe { operator_run((&mut app as *mut App).cast()) };
    Ok(())
}
fn main() {
    if let Err(e) = run() {
        eprintln!("{e}");
        #[cfg(feature = "ble-fixture")]
        if std::env::args_os()
            .nth(1)
            .is_some_and(|arg| arg == "--isolated-ble-fixture" || arg == "--isolated-ble-ui")
        {
            std::process::exit(1);
        }
        let msg = CString::new(e.to_string()).unwrap();
        unsafe { operator_error(msg.as_ptr()) };
        std::process::exit(1)
    }
}

/// Feed the operator's regular FFI actions and displayed snapshots from a pipe.
/// This entry point is absent from the packaged application.
#[cfg(feature = "ble-fixture")]
fn fixture_actions(app: &App) -> io::Result<()> {
    use serde_json::{json, Value};
    use std::io::{BufRead, Write};
    let mut saved = None;
    for line in io::stdin().lock().lines() {
        let request: Value = serde_json::from_str(&line?)?;
        let latest = app.view();
        let view = if request["saved"] == true {
            saved.as_ref().unwrap_or(&latest)
        } else {
            &latest
        };
        let name = request["action"].as_str().unwrap_or("view");
        let error = match name {
            "view" => None,
            "remember" => {
                saved = Some(latest.clone());
                None
            }
            "quit" => break,
            _ => {
                let action = CString::new(name)?;
                let value = CString::new(request["value"].as_str().unwrap_or(""))?;
                let xy = request["xy"].as_array();
                let coord = |i| {
                    xy.and_then(|a| a.get(i))
                        .and_then(Value::as_f64)
                        .unwrap_or(0.)
                };
                unsafe {
                    let error = if name == "authenticate" {
                        let fingerprint =
                            CString::new(request["fingerprint"].as_str().unwrap_or(""))?;
                        ptz_authenticate(
                            app,
                            value.as_ptr(),
                            fingerprint.as_ptr(),
                            c"fixture".as_ptr(),
                            c"fixture".as_ptr(),
                        )
                    } else {
                        ptz_action(
                            app,
                            Arc::as_ptr(view),
                            action.as_ptr(),
                            value.as_ptr(),
                            coord(0usize),
                            coord(1usize),
                            request["age_ms"].as_f64().unwrap_or(0.) / 1000.,
                        )
                    };
                    if error.is_null() {
                        None
                    } else {
                        Some(CString::from_raw(error).to_string_lossy().into_owned())
                    }
                }
            }
        };
        writeln!(
            io::stdout(),
            "{}",
            json!({"error":error,"view":app.view().data})
        )?;
        io::stdout().flush()?;
    }
    Ok(())
}
