use crate::{
    observation::{observe, Joint, Mask, Pose},
    Device, Image, Person, Sample,
};
use std::{
    ffi::{c_char, c_int, c_void, CStr, CString},
    ptr::NonNull,
    slice,
    time::{Duration, Instant},
};

type Context = *mut c_void;
type PixelSink = unsafe extern "C" fn(Context, *const u8, usize, usize, usize, f64);
type PoseSink = unsafe extern "C" fn(Context, *const Joint, usize, *const u8, usize, usize, usize);
extern "C" {
    fn ap_devices(
        f: unsafe extern "C" fn(Context, *const c_char, *const c_char),
        ctx: Context,
        e: *mut c_char,
    ) -> c_int;
    fn ap_open(id: *const c_char, e: *mut c_char) -> Context;
    fn ap_close(handle: Context);
    fn ap_poll(handle: Context, f: PixelSink, ctx: Context, e: *mut c_char) -> c_int;
    fn ap_jpeg(data: *const u8, len: usize, f: PixelSink, ctx: Context, e: *mut c_char) -> c_int;
    fn ap_detect(
        data: *const u8,
        w: usize,
        h: usize,
        f: PoseSink,
        ctx: Context,
        e: *mut c_char,
    ) -> c_int;
}
fn message(err: &[c_char; 512]) -> String {
    unsafe { CStr::from_ptr(err.as_ptr()) }
        .to_string_lossy()
        .into_owned()
}

pub fn list_sdi() -> Result<Vec<Device>, String> {
    unsafe extern "C" fn device(ctx: Context, id: *const c_char, name: *const c_char) {
        if id.is_null() || name.is_null() {
            return;
        }
        let devices = &mut *ctx.cast::<Vec<Device>>();
        devices.push(Device {
            id: CStr::from_ptr(id).to_string_lossy().into_owned(),
            name: CStr::from_ptr(name).to_string_lossy().into_owned(),
        });
    }
    let mut devices = Vec::new();
    let mut err = [0; 512];
    let status = unsafe {
        ap_devices(
            device,
            (&mut devices as *mut Vec<Device>).cast(),
            err.as_mut_ptr(),
        )
    };
    if status < 0 {
        Err(message(&err))
    } else {
        Ok(devices)
    }
}

fn valid_size(w: usize, h: usize) -> bool {
    w > 0 && h > 0 && w <= 8192 && h <= 8192 && w * h <= 16_777_216
}

unsafe extern "C" fn pixels(
    ctx: Context,
    ptr: *const u8,
    w: usize,
    h: usize,
    stride: usize,
    age: f64,
) {
    if ptr.is_null() || !valid_size(w, h) || stride < 4 * w || stride > 65536 {
        return;
    }
    let output = &mut *ctx.cast::<Result<Option<Sample>, String>>();
    let Some(at) = Duration::try_from_secs_f64(age)
        .ok()
        .filter(|d| *d <= crate::stream::STALE)
        .and_then(|d| Instant::now().checked_sub(d))
    else {
        *output = Ok(None);
        return;
    };
    let mut bgra = Vec::with_capacity(w * h * 4);
    for y in 0..h {
        bgra.extend_from_slice(slice::from_raw_parts(ptr.add(y * stride), w * 4));
    }
    *output = Ok(Some(Sample {
        received_at: at,
        image: Image {
            width: w as u32,
            height: h as u32,
            bgra,
        },
    }));
}
fn read_pixels(
    call: impl FnOnce(PixelSink, Context, *mut c_char) -> c_int,
) -> Result<Option<Sample>, String> {
    let mut sample = Err("Invalid BGRA buffer layout".into());
    let mut err = [0; 512];
    match call(
        pixels,
        (&mut sample as *mut Result<Option<Sample>, String>).cast(),
        err.as_mut_ptr(),
    ) {
        0 => Ok(None),
        1 => sample,
        _ => Err(message(&err)),
    }
}
pub(crate) struct Capture(NonNull<c_void>);
impl Capture {
    pub fn open(id: Option<&str>) -> Result<Self, String> {
        let id = CString::new(
            id.filter(|id| !id.is_empty())
                .ok_or("Select an SDI capture device")?,
        )
        .map_err(|_| "Invalid device ID")?;
        let mut err = [0; 512];
        let ptr = unsafe { ap_open(id.as_ptr(), err.as_mut_ptr()) };
        NonNull::new(ptr).map(Self).ok_or_else(|| message(&err))
    }
    pub fn poll(&self) -> Result<Option<Sample>, String> {
        read_pixels(|f, c, e| unsafe { ap_poll(self.0.as_ptr(), f, c, e) })
    }
}
impl Drop for Capture {
    fn drop(&mut self) {
        unsafe { ap_close(self.0.as_ptr()) }
    }
}

#[cfg(test)]
mod timing_tests {
    use super::*;
    #[test]
    fn expired_or_unrepresentable_age_drops_valid_pixels_without_a_layout_error() {
        for age in [3.0, f64::INFINITY] {
            let sample = read_pixels(|sink, ctx, _| {
                let bytes = [0u8; 4];
                unsafe { sink(ctx, bytes.as_ptr(), 1, 1, 4, age) };
                1
            })
            .unwrap();
            assert!(sample.is_none());
        }
    }
}
pub(crate) fn decode(data: &[u8]) -> Result<Image, String> {
    read_pixels(|f, c, e| unsafe { ap_jpeg(data.as_ptr(), data.len(), f, c, e) })?
        .map(|s| s.image)
        .ok_or_else(|| "Missing JPEG pixels".into())
}

pub fn detect(image: &Image) -> Result<Vec<Person>, String> {
    let (w, h) = (image.width as usize, image.height as usize);
    if !valid_size(w, h) || image.bgra.len() != w * h * 4 {
        return Err("Invalid BGRA dimensions or length".into());
    }
    struct Output<'a> {
        image: &'a Image,
        people: Vec<Person>,
    }
    unsafe extern "C" fn pose(
        ctx: Context,
        points: *const Joint,
        count: usize,
        mask: *const u8,
        w: usize,
        h: usize,
        stride: usize,
    ) {
        let out = &mut *ctx.cast::<Output>();
        let mask = if !mask.is_null() && valid_size(w, h) && stride >= w && stride <= 65536 {
            Some(Mask {
                bytes: slice::from_raw_parts(mask, stride * h),
                w,
                h,
                stride,
            })
        } else {
            None
        };
        let poses = slice::from_raw_parts(points.cast::<Pose>(), count);
        for p in poses {
            if let Some(person) = observe(out.image, p, poses, mask.as_ref()) {
                out.people.push(person)
            }
        }
    }
    let mut out = Output {
        image,
        people: Vec::new(),
    };
    let mut err = [0; 512];
    let status = unsafe {
        ap_detect(
            image.bgra.as_ptr(),
            w,
            h,
            pose,
            (&mut out as *mut Output).cast(),
            err.as_mut_ptr(),
        )
    };
    if status < 0 {
        Err(message(&err))
    } else {
        Ok(out.people)
    }
}
