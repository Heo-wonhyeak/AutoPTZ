//! Optional SDK executable. The app owns the other end of the stdin socket.
mod auth;
use std::{
    env,
    ffi::{c_char, c_void, CStr, CString},
    io::{self, Read, Write},
    os::{fd::FromRawFd, unix::net::UnixStream},
    ptr, slice,
};
extern "C" {
    fn ap_sony_open(
        wanted: *const c_char,
        user: *const c_char,
        password: *const c_char,
        pin: *const c_char,
        selected: *mut c_char,
        fingerprint: *mut c_char,
        configuration: *mut i32,
        error: *mut c_char,
    ) -> *mut c_void;
    fn ap_sony_next(
        cam: *mut c_void,
        jpeg: *mut *const u8,
        len: *mut usize,
        error: *mut c_char,
    ) -> i32;
    fn ap_sony_close(cam: *mut c_void);
}
struct Session(*mut c_void);
impl Drop for Session {
    fn drop(&mut self) {
        unsafe { ap_sony_close(self.0) }
    }
}
fn packet(s: &mut UnixStream, tag: u8, body: &[u8]) -> io::Result<()> {
    s.write_all(&[tag])?;
    s.write_all(&(body.len() as u32).to_be_bytes())?;
    s.write_all(body)
}
fn settings_packet(
    s: &mut UnixStream,
    mac: &[c_char; 13],
    fp: &[c_char; 129],
    message: &[c_char; 512],
) -> io::Result<()> {
    let fields = [mac.as_ptr(), fp.as_ptr(), message.as_ptr()]
        .map(|p| unsafe { CStr::from_ptr(p) }.to_bytes());
    packet(s, b'C', &fields.join(&b'\n'))
}
fn main() -> io::Result<()> {
    let mut s = unsafe { UnixStream::from_raw_fd(0) };
    s.peer_addr()?; // Reject direct invocation before any SDK initialization.
    let mut args = env::args().skip(1);
    if args.next().as_deref() != Some("--autoptz-video-v2") {
        return Err(io::Error::other(
            "Update the AutoPTZ video client and Sony helper together",
        ));
    }
    packet(&mut s, b'V', auth::PROTOCOL)?;
    let auth = auth::SonyAuth::receive(&mut s)?;
    let [user, password, pin] = auth.fields();
    let wanted = args
        .next()
        .unwrap_or_default()
        .replace([':', '-'], "")
        .to_ascii_lowercase();
    let wanted = CString::new(wanted).map_err(io::Error::other)?;
    let mut selected = [0; 13];
    let mut error = [0; 512];
    let mut fp = [0; 129];
    let mut configuration = 0;
    let handle = unsafe {
        ap_sony_open(
            wanted.as_ptr(),
            user.as_ptr().cast(),
            password.as_ptr().cast(),
            pin.as_ptr().cast(),
            selected.as_mut_ptr(),
            fp.as_mut_ptr(),
            &mut configuration,
            error.as_mut_ptr(),
        )
    };
    drop(auth);
    if handle.is_null() {
        if configuration != 0 {
            return settings_packet(&mut s, &selected, &fp, &error);
        }
        return packet(
            &mut s,
            b'E',
            unsafe { CStr::from_ptr(error.as_ptr()) }.to_bytes(),
        );
    }
    let cam = Session(handle);
    packet(
        &mut s,
        b'I',
        unsafe { CStr::from_ptr(selected.as_ptr()) }.to_bytes(),
    )?;
    let mut command = [0];
    while s.read_exact(&mut command).is_ok() && command == *b"F" {
        let mut data = ptr::null();
        let mut len = 0;
        match unsafe { ap_sony_next(cam.0, &mut data, &mut len, error.as_mut_ptr()) } {
            1 => packet(&mut s, b'J', unsafe { slice::from_raw_parts(data, len) })?,
            0 => packet(&mut s, b'N', &[])?,
            -2 => {
                settings_packet(&mut s, &selected, &fp, &error)?;
                break;
            }
            _ => {
                packet(
                    &mut s,
                    b'E',
                    unsafe { CStr::from_ptr(error.as_ptr()) }.to_bytes(),
                )?;
                break;
            }
        }
    }
    Ok(())
}
