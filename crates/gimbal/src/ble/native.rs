use super::*;

#[cfg(not(target_os = "macos"))]
pub(super) struct Pump;

#[cfg(not(target_os = "macos"))]
impl Pump {
    pub(super) fn start(_: &Arc<Mutex<Control>>) -> io::Result<Self> {
        Err(io::Error::new(
            ErrorKind::Unsupported,
            "CoreBluetooth requires macOS",
        ))
    }
}

#[cfg(target_os = "macos")]
pub(super) use apple::{sleep_bounds_ns, Pump};

#[cfg(not(target_os = "macos"))]
pub(super) fn sleep_bounds_ns() -> (u64, u64) {
    (0, 0) // This platform cannot open a BLE session.
}

#[cfg(target_os = "macos")]
mod apple {
    use super::*;
    use std::ffi::{c_char, c_void, CStr, CString};
    use std::ptr::NonNull;

    type Shared = Mutex<Control>;
    extern "C" {
        fn ap_ble_new(context: *const c_void) -> *mut c_void;
        fn ap_ble_cancel(driver: *mut c_void);
        fn ap_ble_scan(driver: *mut c_void, epoch: u64);
        fn ap_ble_end_scan(driver: *mut c_void);
        fn ap_ble_connect(driver: *mut c_void, uuid: *const c_char) -> bool;
        fn ap_ble_write(driver: *mut c_void, bytes: *const u8, len: usize, expires_ns: u64) -> i32;
        fn ap_ble_continuous_ns() -> u64;
        fn ap_ble_sleep_bounds_ns(lower: *mut u64, upper: *mut u64);
        fn ap_ble_close(driver: *mut c_void);
    }

    pub(in super::super) fn sleep_bounds_ns() -> (u64, u64) {
        let (mut lower, mut upper) = (0, 0);
        unsafe {
            ap_ble_sleep_bounds_ns(&mut lower, &mut upper);
        }
        (lower, upper)
    }

    pub(in super::super) struct Pump(NonNull<c_void>);
    // The only application-thread operation on this retained handle is cancellation,
    // which dispatches final cleanup onto its serial queue.
    unsafe impl Send for Pump {}

    impl Pump {
        pub(in super::super) fn start(shared: &Arc<Shared>) -> io::Result<Self> {
            let context = Arc::into_raw(Arc::clone(shared));
            if let Some(driver) = NonNull::new(unsafe { ap_ble_new(context.cast()) }) {
                Ok(Self(driver))
            } else {
                unsafe {
                    drop(Arc::from_raw(context));
                }
                Err(io::Error::other("failed to initialize BLE scheduler"))
            }
        }
    }

    impl Drop for Pump {
        fn drop(&mut self) {
            unsafe {
                ap_ble_cancel(self.0.as_ptr());
            }
        }
    }

    struct AppleRadio {
        driver: *mut c_void,
        tick_ns: u64,
        tick_at: Instant,
    }
    impl Radio for AppleRadio {
        fn scan(&mut self, epoch: u64) {
            unsafe {
                ap_ble_scan(self.driver, epoch);
            }
        }
        fn end_scan(&mut self) {
            unsafe {
                ap_ble_end_scan(self.driver);
            }
        }
        fn connect(&mut self, id: &str) -> io::Result<()> {
            let uuid = CString::new(id)?;
            if unsafe { ap_ble_connect(self.driver, uuid.as_ptr()) } {
                Ok(())
            } else {
                Err(io::Error::other("selected BLE peripheral is unavailable"))
            }
        }
        fn write(&mut self, bytes: &[u8], deadline: Option<Instant>) -> io::Result<bool> {
            // A continuous (includes sleep) deadline checked at the final native write.
            let end = deadline.map_or(u64::MAX, |end| {
                self.tick_ns
                    .saturating_add(end.saturating_duration_since(self.tick_at).as_nanos() as u64)
            });
            match unsafe { ap_ble_write(self.driver, bytes.as_ptr(), bytes.len(), end) } {
                1 => Ok(true),
                0 => Ok(false),
                _ => Err(io::Error::other("BLE write path unavailable")),
            }
        }
        fn close(&mut self) {
            unsafe {
                ap_ble_close(self.driver);
            }
        }
    }

    // Native guarantees the Arc stays owned until the serial cancel handler,
    // and all pointer arguments remain valid for the duration of each call.
    #[no_mangle]
    unsafe extern "C" fn ap_ble_tick(context: *const Shared, driver: *mut c_void) {
        // Anchor before taking the control lock or checking its deadlines. Sleep
        // between those checks and the SDK submission cannot extend a motion.
        let mut radio = AppleRadio {
            driver,
            tick_ns: ap_ble_continuous_ns(),
            tick_at: clock::now(),
        };
        lock_control(&*context).tick(&mut radio);
    }

    #[no_mangle]
    unsafe extern "C" fn ap_ble_release(context: *const Shared) {
        drop(Arc::from_raw(context));
    }

    #[no_mangle]
    unsafe extern "C" fn ap_ble_event(
        context: *const Shared,
        epoch: u64,
        kind: u32,
        id: *const c_char,
        message: *const c_char,
        bytes: *const u8,
        len: usize,
    ) {
        let arrived = clock::now();
        let mut c = lock_control(&*context);
        if c.epoch != epoch {
            return;
        }
        let string = |ptr| CStr::from_ptr(ptr).to_string_lossy().into_owned();
        match kind {
            1 if c.status.state == BleState::Scanning => {
                c.scan_until = Some(clock::now() + SCAN_WINDOW)
            }
            2 => c.discovered(
                epoch,
                BleDevice {
                    id: string(id),
                    name: string(message),
                },
            ),
            3 => c.subscribed(epoch),
            4 if len > 0 && len <= 4096 => {
                c.received_at(epoch, std::slice::from_raw_parts(bytes, len), arrived)
            }
            5 => c.disconnect(Some(string(message))),
            _ => {}
        }
    }
}
