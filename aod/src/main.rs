mod power_state;
use power_state::{parse_power_state, PowerState};

use std::{
    fs::{self, File, OpenOptions},
    io::{BufRead, BufReader, Read, Write},
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicU32, AtomicU64, Ordering},
        Mutex,
    },
    thread,
    time::{Duration, Instant},
};

use base64::{engine::general_purpose::STANDARD, Engine};
use ed25519_dalek::{Signature, VerifyingKey};
use sha2::{Digest, Sha256};

const SYSTEM_PROP: &str = "/system/build.prop";
const AUTH_NAME: &str = "ro.nees.aod.auth";

const SENSOR_HAL: &str = "/vendor/lib64/hw/sensors.mt6899.so";
const AOD_DAEMON: &str = "/system/bin/nees_aodd";
const FOD_COMPAT: &str = "/vendor/lib64/librodin_fp_compat.so";

const BL: &str = "/sys/devices/virtual/mi_display/disp_feature/disp-DSI-0/backlight";

const AOD_BL: u32 = 28;
static DYNAMIC_AOD_BL: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(AOD_BL);

#[cfg(target_os = "android")]
#[cfg(target_os = "android")]
mod aod_als_oneshot {
    use super::{
        apply_panel_backlight, current_aod_bl, klog, lux_to_aod_bl, read_backlight,
        read_power_state, write_panel_raw, DYNAMIC_AOD_BL, FP_BL, PANEL_WRITE_GENERATION,
    };
    use std::ffi::{c_char, c_void};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Condvar, Mutex, OnceLock};
    use std::thread;
    use std::time::{Duration, Instant};

    const RTLD_NOW: i32 = 2;
    const ALOOPER_PREPARE_ALLOW_NON_CALLBACKS: i32 = 1;
    const OPLUS_AOD_LIGHT_TYPE: i32 = 65614;
    const SENSOR_TYPE_LIGHT: i32 = 5;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct ASensorEvent {
        version: i32,
        sensor: i32,
        sensor_type: i32,
        reserved0: i32,
        timestamp: i64,
        data: [f32; 16],
        flags: u32,
        reserved1: [i32; 3],
    }

    extern "C" {
        fn dlopen(filename: *const c_char, flag: i32) -> *mut c_void;
        fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
    }

    type FnGetMgr = unsafe extern "C" fn(*const c_char) -> *mut c_void;
    type FnGetDef = unsafe extern "C" fn(*mut c_void, i32) -> *mut c_void;
    type FnLooperPrep = unsafe extern "C" fn(i32) -> *mut c_void;
    type FnLooperPoll = unsafe extern "C" fn(i32, *mut i32, *mut i32, *mut *mut c_void) -> i32;
    type FnCreateQ = unsafe extern "C" fn(
        *mut c_void,
        *mut c_void,
        i32,
        *const c_void,
        *mut c_void,
    ) -> *mut c_void;
    type FnEnable = unsafe extern "C" fn(*mut c_void, *mut c_void) -> i32;
    type FnDisable = unsafe extern "C" fn(*mut c_void, *mut c_void) -> i32;
    type FnSetRate = unsafe extern "C" fn(*mut c_void, *mut c_void, i32) -> i32;
    type FnGetEv = unsafe extern "C" fn(*mut c_void, *mut ASensorEvent, usize) -> isize;

    struct Signal {
        req: Mutex<u64>,
        cv: Condvar,
        in_flight: AtomicBool,
    }

    static SIGNAL: OnceLock<Signal> = OnceLock::new();
    static LIVE_AOD_ACTIVE: AtomicBool = AtomicBool::new(false);

    unsafe fn load_sym<T>(lib: *mut c_void, name: &'static [u8]) -> Option<T> {
        let ptr = dlsym(lib, name.as_ptr() as *const c_char);
        if ptr.is_null() {
            None
        } else {
            Some(std::mem::transmute_copy(&ptr))
        }
    }

    fn smooth_adjust_live_doze(new_bl: u32) -> bool {
        if !LIVE_AOD_ACTIVE.load(Ordering::Acquire) || !read_power_state().permits_panel_override()
        {
            return false;
        }
        let Some(cur) = read_backlight() else {
            return false;
        };
        if cur == 0 || cur == FP_BL || (new_bl as i32 - cur as i32).abs() < 5 {
            return false;
        }
        let ticket = PANEL_WRITE_GENERATION.load(Ordering::Acquire);
        let steps = 20usize;
        let mut prev_written = cur;
        for i in 1..=steps {
            if PANEL_WRITE_GENERATION.load(Ordering::Acquire) != ticket
                || !LIVE_AOD_ACTIVE.load(Ordering::Acquire)
                || crate::fod_panel_busy()
                || crate::is_full_screen_aod_enabled()
            {
                return false;
            }
            // Smooth cubic ease-in-out curve (~420ms total) for comfortable eye adaptation
            let t = (i as f32) / (steps as f32);
            let ease = t * t * (3.0 - 2.0 * t);
            let val = ((cur as f32) + ((new_bl as f32) - (cur as f32)) * ease)
                .round()
                .max(1.0) as u32;
            if val != prev_written {
                if !write_panel_raw(val) {
                    return false;
                }
                prev_written = val;
            }
            if i < steps {
                thread::sleep(Duration::from_millis(21));
            }
        }
        klog(&format!(
            "AOD_SMOOTH_ADJUST: live DOZE glide {cur}->{new_bl} completed"
        ));
        true
    }

    fn worker_loop(sig: &'static Signal) {
        unsafe {
            let lib = dlopen(b"libandroid.so\0".as_ptr() as *const c_char, RTLD_NOW);
            if lib.is_null() {
                klog("AOD_ALS_ONESHOT: dlopen(libandroid.so) failed");
                return;
            }
            let (
                Some(get_mgr),
                Some(get_def),
                Some(looper_prep),
                Some(looper_poll),
                Some(create_q),
                Some(enable_s),
                Some(disable_s),
                Some(set_rate),
                Some(get_ev),
            ) = (
                load_sym::<FnGetMgr>(lib, b"ASensorManager_getInstanceForPackage\0"),
                load_sym::<FnGetDef>(lib, b"ASensorManager_getDefaultSensor\0"),
                load_sym::<FnLooperPrep>(lib, b"ALooper_prepare\0"),
                load_sym::<FnLooperPoll>(lib, b"ALooper_pollOnce\0"),
                load_sym::<FnCreateQ>(lib, b"ASensorManager_createEventQueue\0"),
                load_sym::<FnEnable>(lib, b"ASensorEventQueue_enableSensor\0"),
                load_sym::<FnDisable>(lib, b"ASensorEventQueue_disableSensor\0"),
                load_sym::<FnSetRate>(lib, b"ASensorEventQueue_setEventRate\0"),
                load_sym::<FnGetEv>(lib, b"ASensorEventQueue_getEvents\0"),
            )
            else {
                klog("AOD_ALS_ONESHOT: missing libandroid sensor symbols");
                return;
            };

            let mgr = get_mgr(b"nees_aodd\0".as_ptr() as *const c_char);
            if mgr.is_null() {
                klog("AOD_ALS_ONESHOT: ASensorManager unavailable");
                return;
            }
            let mut sensor = get_def(mgr, OPLUS_AOD_LIGHT_TYPE);
            let mut chosen_type = OPLUS_AOD_LIGHT_TYPE;
            if sensor.is_null() {
                sensor = get_def(mgr, SENSOR_TYPE_LIGHT);
                chosen_type = SENSOR_TYPE_LIGHT;
            }
            if sensor.is_null() {
                klog("AOD_ALS_ONESHOT: no light sensor found");
                return;
            }
            let looper = looper_prep(ALOOPER_PREPARE_ALLOW_NON_CALLBACKS);
            let queue = create_q(mgr, looper, 1, std::ptr::null(), std::ptr::null_mut());
            if queue.is_null() {
                klog("AOD_ALS_ONESHOT: createEventQueue failed");
                return;
            }
            klog(&format!(
                "AOD_ALS_ONESHOT: adaptive worker ready (sensor_type={chosen_type})"
            ));

            let mut last_seq = 0u64;
            let mut last_done: Option<Instant> = None;
            let mut steady_count: u32 = 0;

            loop {
                let mut periodic_due = false;
                {
                    let mut guard = sig.req.lock().unwrap_or_else(|e| e.into_inner());
                    loop {
                        if *guard != last_seq {
                            last_seq = *guard;
                            steady_count = 0;
                            break;
                        }
                        if !LIVE_AOD_ACTIVE.load(Ordering::Acquire) {
                            steady_count = 0;
                            guard = sig.cv.wait(guard).unwrap_or_else(|e| e.into_inner());
                            continue;
                        }
                        // While AOD is live, wake every 1.2s for zero-backlight rescue (no sensor
                        // power used), and run a 100ms 1-shot ALS refresh every 10s (or 20s when
                        // ambient light has been steady for 3 checks).
                        let target_interval = if steady_count >= 3 {
                            Duration::from_secs(25)
                        } else {
                            Duration::from_secs(10)
                        };
                        if let Some(prev) = last_done {
                            if prev.elapsed() >= target_interval {
                                periodic_due = true;
                                break;
                            }
                        }
                        let (g, _) = sig
                            .cv
                            .wait_timeout(guard, Duration::from_millis(3000))
                            .unwrap_or_else(|e| e.into_inner());
                        guard = g;

                        if *guard != last_seq {
                            last_seq = *guard;
                            steady_count = 0;
                            break;
                        }
                        if LIVE_AOD_ACTIVE.load(Ordering::Acquire)
                            && !crate::fod_panel_busy()
                            && read_power_state().permits_panel_override()
                            && read_backlight() == Some(0)
                        {
                            let ticket = PANEL_WRITE_GENERATION.load(Ordering::Acquire);
                            let bl = current_aod_bl();
                            if apply_panel_backlight(ticket, bl, true) {
                                klog(&format!(
                                    "AOD_ZERO_GUARD: rescued unexpected panel=0 during active DOZE (bl={bl})"
                                ));
                            }
                        }
                    }
                }

                // Coalesce burst triggers (Single-Flight + 1.5s cooldown)
                if !periodic_due {
                    if let Some(prev) = last_done {
                        if prev.elapsed() < Duration::from_millis(1500) {
                            sig.in_flight.store(false, Ordering::Release);
                            continue;
                        }
                    }
                }

                if enable_s(queue, sensor) != 0 {
                    sig.in_flight.store(false, Ordering::Release);
                    continue;
                }
                let _ = set_rate(queue, sensor, 50_000);

                let deadline = Instant::now() + Duration::from_millis(400);
                let mut got_lux: Option<f32> = None;
                let mut ev = ASensorEvent {
                    version: 0,
                    sensor: 0,
                    sensor_type: 0,
                    reserved0: 0,
                    timestamp: 0,
                    data: [0.0; 16],
                    flags: 0,
                    reserved1: [0; 3],
                };

                while Instant::now() < deadline {
                    let rem = deadline
                        .saturating_duration_since(Instant::now())
                        .as_millis()
                        .min(120) as i32;
                    let _ = looper_poll(
                        rem.max(10),
                        std::ptr::null_mut(),
                        std::ptr::null_mut(),
                        std::ptr::null_mut(),
                    );
                    while get_ev(queue, &mut ev as *mut ASensorEvent, 1) > 0 {
                        if ev.sensor_type == chosen_type || ev.sensor_type == SENSOR_TYPE_LIGHT {
                            got_lux = Some(ev.data[0].max(0.0));
                        }
                    }
                    if got_lux.is_some() {
                        break;
                    }
                }

                let _ = disable_s(queue, sensor);
                last_done = Some(Instant::now());

                if let Some(lux) = got_lux {
                    let new_bl = lux_to_aod_bl(lux);
                    let prev_bl = DYNAMIC_AOD_BL.swap(new_bl, Ordering::AcqRel);
                    let changed = (new_bl as i32 - prev_bl as i32).abs() >= 5;
                    if changed {
                        steady_count = 0;
                    } else if periodic_due {
                        steady_count = steady_count.saturating_add(1);
                    }
                    if !periodic_due || changed {
                        klog(&format!(
                            "AOD_ALS_ONESHOT: fresh lux={lux:.2} -> target_bl={new_bl} (periodic={periodic_due})"
                        ));
                    }
                    let _ = smooth_adjust_live_doze(current_aod_bl());
                } else {
                    klog("AOD_ALS_ONESHOT: timeout waiting for 1-shot lux sample");
                }
                sig.in_flight.store(false, Ordering::Release);
            }
        }
    }

    fn ensure_started() -> &'static Signal {
        let sig = SIGNAL.get_or_init(|| Signal {
            req: Mutex::new(0),
            cv: Condvar::new(),
            in_flight: AtomicBool::new(false),
        });
        static STARTED: OnceLock<()> = OnceLock::new();
        STARTED.get_or_init(|| {
            thread::spawn(|| worker_loop(sig));
        });
        sig
    }

    pub fn trigger() {
        let sig = ensure_started();
        if sig
            .in_flight
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return;
        }
        let mut guard = sig.req.lock().unwrap_or_else(|e| e.into_inner());
        *guard = guard.wrapping_add(1);
        sig.cv.notify_one();
    }

    pub fn set_live_aod(active: bool) {
        let sig = ensure_started();
        let prev = LIVE_AOD_ACTIVE.swap(active, Ordering::AcqRel);
        if active && !prev {
            sig.cv.notify_one();
        }
    }
}

fn trigger_aod_als_oneshot() {
    #[cfg(target_os = "android")]
    aod_als_oneshot::trigger();
}

#[allow(unused_variables)]
fn set_live_aod_active(active: bool) {
    #[cfg(target_os = "android")]
    aod_als_oneshot::set_live_aod(active);
}

fn current_aod_bl() -> u32 {
    DYNAMIC_AOD_BL.load(Ordering::Acquire).clamp(18, 450)
}

fn lux_to_aod_bl(lux: f32) -> u32 {
    let bl = if lux <= 1.0 {
        18.0
    } else if lux <= 10.0 {
        18.0 + (lux - 1.0) * (34.0 / 9.0)
    } else if lux <= 45.0 {
        52.0 + (lux - 10.0) * (68.0 / 35.0)
    } else if lux <= 200.0 {
        120.0 + (lux - 45.0) * (80.0 / 155.0)
    } else if lux <= 1200.0 {
        200.0 + (lux - 200.0) * (120.0 / 1000.0)
    } else if lux <= 5000.0 {
        320.0 + (lux - 1200.0) * (130.0 / 3800.0)
    } else {
        450.0
    };
    (bl.round() as u32).clamp(18, 450)
}

fn parse_f32_after(line: &str, key: &str) -> Option<f32> {
    let rest = line.split_once(key)?.1.trim_start();
    let token: String = rest
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '.')
        .collect();
    if token.is_empty() {
        None
    } else {
        token.parse::<f32>().ok()
    }
}

const FP_BL: u32 = 100;

static PANEL_WRITE_GENERATION: AtomicU64 = AtomicU64::new(0);
static PANEL_WRITE_MUTEX: Mutex<()> = Mutex::new(());
// Keep the last framework-owned brightness while the display is interactive.
// Screen-off AOD/FOD writes are temporary and must not become the next screen-ON level.
const NO_PANEL_OVERRIDE: u32 = u32::MAX;
static LAST_FRAMEWORK_BACKLIGHT: AtomicU32 = AtomicU32::new(0);
static LAST_PANEL_OVERRIDE: AtomicU32 = AtomicU32::new(NO_PANEL_OVERRIDE);
static FP_ONLY_STATE_ATOMIC: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
static LAST_DOZE_TRIGGER_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static FOD_TOUCH_ACTIVE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static FOD_RELEASE_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static PANORAMIC_NATIVE_BL: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

#[cfg(target_os = "android")]
extern "C" {
    fn nees_sysui_injector_run() -> i32;
}

static WALLPAPER_AOD_ACTIVE: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

fn refresh_wallpaper_aod_flag() -> bool {
    let enabled = Command::new("/system/bin/settings")
        .args(["get", "secure", "Setting_Aod_ShowWallpaper"])
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim() == "1")
        .unwrap_or(false);
    WALLPAPER_AOD_ACTIVE.store(enabled, Ordering::Release);
    enabled
}

fn is_full_screen_aod_enabled() -> bool {
    WALLPAPER_AOD_ACTIVE.load(Ordering::Acquire)
}

fn fod_panel_busy() -> bool {
    if let Ok(raw) = std::fs::read_to_string("/sys/class/touch/touch_dev/fod_press_status") {
        let t = raw.trim();
        if !t.is_empty() && t != "0" {
            FOD_RELEASE_MS.store(monotonic_ms(), Ordering::Release);
            return true;
        }
    }
    if FOD_TOUCH_ACTIVE.load(Ordering::Acquire) {
        return true;
    }
    let rel = FOD_RELEASE_MS.load(Ordering::Acquire);
    rel != 0 && monotonic_ms().saturating_sub(rel) < 450
}

fn monotonic_ms() -> u64 {
    static EPOCH: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    EPOCH.get_or_init(Instant::now).elapsed().as_millis() as u64
}

fn trigger_doze_entry_once(from_off: bool, source: &str) {
    let now = monotonic_ms();
    let prev = LAST_DOZE_TRIGGER_MS.load(Ordering::Acquire);
    if now.saturating_sub(prev) < 250 {
        return;
    }
    LAST_DOZE_TRIGGER_MS.store(now, Ordering::Release);
    let ticket = invalidate_panel_writes();
    if from_off {
        trigger_aod_als_oneshot();
    }
    klog(&format!(
        "AOD_DOZE_TRIGGER({source}): from_off={from_off} -> scheduling smooth dynamic brightness"
    ));
    thread::spawn(move || {
        set_live_aod_active(true);
        ensure_aod_backlight_settled(ticket, from_off);
    });
}

#[cfg(target_os = "android")]
fn spawn_screen_state_watcher() {
    use std::ffi::{c_char, c_int, c_void};

    extern "C" {
        fn __system_property_find(name: *const c_char) -> *const c_void;
        fn __system_property_wait(
            pi: *const c_void,
            old_serial: u32,
            new_serial_ptr: *mut u32,
            relative_timeout: *const c_void,
        ) -> bool;
        fn __system_property_get(name: *const c_char, value: *mut c_char) -> c_int;
    }

    thread::spawn(|| {
        let prop_name = b"debug.tracing.screen_state ";
        let mut pi: *const c_void = std::ptr::null();
        let mut serial: u32 = 0;
        let mut prev_state = String::new();

        klog("SCREEN_STATE_WATCHER: started (event-driven __system_property_wait, no logcat)");

        loop {
            unsafe {
                if pi.is_null() {
                    pi = __system_property_find(prop_name.as_ptr() as *const c_char);
                    if pi.is_null() {
                        thread::sleep(Duration::from_millis(500));
                        continue;
                    }
                    serial = 0;
                }
                let mut new_serial = serial;
                __system_property_wait(pi, serial, &mut new_serial, std::ptr::null());
                serial = new_serial;

                let mut buf = [0u8; 92];
                let len = __system_property_get(
                    prop_name.as_ptr() as *const c_char,
                    buf.as_mut_ptr() as *mut c_char,
                );
                let cur = if len > 0 {
                    String::from_utf8_lossy(&buf[..len as usize])
                        .trim()
                        .to_string()
                } else {
                    String::new()
                };

                if cur != prev_state {
                    let from_off = prev_state == "1" || prev_state.is_empty();
                    if cur == "3" {
                        if !FP_ONLY_STATE_ATOMIC.load(Ordering::Acquire) && is_aod_master_enabled()
                        {
                            trigger_doze_entry_once(from_off, "prop:DOZE");
                        }
                    } else if cur == "4" {
                        if !FP_ONLY_STATE_ATOMIC.load(Ordering::Acquire) && is_aod_master_enabled()
                        {
                            let ticket = PANEL_WRITE_GENERATION.load(Ordering::Acquire);
                            thread::spawn(move || {
                                let full_screen = refresh_wallpaper_aod_flag();
                                for delay_ms in [30u64, 150] {
                                    thread::sleep(Duration::from_millis(delay_ms));
                                    if PANEL_WRITE_GENERATION.load(Ordering::Acquire) != ticket
                                        || fod_panel_busy()
                                    {
                                        return;
                                    }
                                    if !read_power_state().permits_panel_override() {
                                        return;
                                    }
                                    let target = current_aod_bl();
                                    if let Some(cur_bl) = read_backlight() {
                                        let should_write = if full_screen {
                                            cur_bl == 0
                                        } else {
                                            cur_bl == 0
                                                || (cur_bl as i32 - target as i32).abs() >= 10
                                        };
                                        if should_write {
                                            let _ = apply_panel_backlight(ticket, target, true);
                                        }
                                    }
                                }
                            });
                        }
                    } else if cur == "2" {
                        set_live_aod_active(false);
                        PANORAMIC_NATIVE_BL.store(0, Ordering::Release);
                        WALLPAPER_AOD_ACTIVE.store(false, Ordering::Release);
                        FOD_TOUCH_ACTIVE.store(false, Ordering::Release);
                    }
                    prev_state = cur;
                }
            }
        }
    });
}

#[cfg(not(target_os = "android"))]
fn spawn_screen_state_watcher() {}
// A notification may temporarily restore AOD content after the NEES 10-second
// energy-saving path has hidden it. A generation token coalesces bursts and
// prevents an older timeout from hiding a newer notification pulse.
static NOTIFICATION_AOD_GENERATION: AtomicU64 = AtomicU64::new(0);
static NOTIFICATION_AOD_ACTIVE: AtomicU32 = AtomicU32::new(0);
// Re-hide AOD after the temporary notification pulse only when NEES itself
// had hidden it. A notification must never turn off an AOD the user left on.
static NOTIFICATION_AOD_REHIDE: AtomicU32 = AtomicU32::new(0);
static NOTIFICATION_AOD_RETRY_GENERATION: AtomicU64 = AtomicU64::new(0);
// Retry workers only enqueue a request; the main log/state loop consumes it
// and updates its local AOD/FOD phase flags before opening a notification window.
static NOTIFICATION_AOD_RETRY_PENDING: AtomicU32 = AtomicU32::new(0);
static NOTIFICATION_AOD_RETRY_POWER_STATE: AtomicU32 = AtomicU32::new(0);

const PUBLIC_KEY: [u8; 32] = [
    0x2d, 0xef, 0x5c, 0x61, 0x16, 0x0a, 0xb2, 0x39, 0x53, 0xb5, 0x17, 0xc7, 0x02, 0x95, 0xe5, 0x2e,
    0x3f, 0x34, 0xe3, 0x5f, 0x2d, 0x77, 0x52, 0x8a, 0x4c, 0xd3, 0xe4, 0x12, 0x97, 0x90, 0x50, 0xc0,
];

fn klog(msg: &str) {
    let _ = Command::new("/system/bin/log")
        .args(["-t", "NeesAodD", msg])
        .status();

    println!("NeesAodD: {msg}");
}

fn sha256_bytes(data: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(data);
    format!("{:x}", h.finalize())
}

fn sha256_file(path: &str) -> Result<String, String> {
    let mut f = File::open(path).map_err(|e| format!("open {path}: {e}"))?;
    let mut h = Sha256::new();
    let mut buf = [0u8; 65536];

    loop {
        let n = f.read(&mut buf).map_err(|e| format!("read {path}: {e}"))?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }

    Ok(format!("{:x}", h.finalize()))
}

fn canonical_system_prop() -> Result<(String, String), String> {
    let raw =
        fs::read_to_string(SYSTEM_PROP).map_err(|e| format!("cannot read {SYSTEM_PROP}: {e}"))?;

    let auth = raw
        .lines()
        .find_map(|line| line.strip_prefix(&format!("{AUTH_NAME}=")))
        .ok_or_else(|| format!("{AUTH_NAME} missing from {SYSTEM_PROP}"))?
        .trim()
        .to_string();

    let mut canonical = String::new();

    for line in raw.lines() {
        if line.starts_with(&format!("{AUTH_NAME}=")) {
            continue;
        }

        canonical.push_str(line);
        canonical.push('\n');
    }

    Ok((auth, sha256_bytes(canonical.as_bytes())))
}

fn authorize() -> Result<(), String> {
    let (value, buildprop_hash) = canonical_system_prop()?;

    let mut parts = value.splitn(3, '.');

    let version = parts.next().ok_or("missing authorization version")?;
    let rom_id = parts.next().ok_or("missing ROM ID")?;
    let encoded_signature = parts.next().ok_or("missing signature")?;

    if version != "NEES4" {
        return Err("wrong authorization version".into());
    }

    if rom_id.len() != 64 || !rom_id.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("invalid ROM ID".into());
    }

    let hal_hash = sha256_file(SENSOR_HAL)?;
    let aod_hash = sha256_file(AOD_DAEMON)?;
    let fod_hash = sha256_file(FOD_COMPAT)?;

    let manifest = format!(
        "NEES_RODIN_SHARED_V4\n\
ROM_ID={}\n\
SYSTEM_BUILD_PROP_SHA256={}\n\
SENSOR_HAL_SHA256={}\n\
AOD_DAEMON_SHA256={}\n\
FOD_COMPAT_SHA256={}",
        rom_id, buildprop_hash, hal_hash, aod_hash, fod_hash
    );

    let decoded = STANDARD
        .decode(encoded_signature)
        .map_err(|_| "bad signature base64")?;

    let sig_bytes: [u8; 64] = decoded.try_into().map_err(|_| "wrong signature length")?;

    let key = VerifyingKey::from_bytes(&PUBLIC_KEY).map_err(|_| "bad embedded public key")?;

    let signature = Signature::from_bytes(&sig_bytes);

    key.verify_strict(manifest.as_bytes(), &signature)
        .map_err(|_| "ROM signature mismatch")?;

    Ok(())
}

fn set_prop(name: &str, value: &str) {
    let _ = Command::new("/system/bin/setprop")
        .args([name, value])
        .status();
}

fn settings_get(name: &str) -> Option<String> {
    let out = Command::new("/system/bin/settings")
        .args(["get", "secure", name])
        .output()
        .ok()?;

    Some(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

// ColorOS has used different Settings namespaces for adjacent AOD releases.
// Probe them for the new-notification toggle without changing the existing
// secure-only helpers used by the older AOD/FOD paths.
fn settings_get_namespace(namespace: &str, name: &str) -> Option<String> {
    let out = Command::new("/system/bin/settings")
        .args(["get", namespace, name])
        .output()
        .ok()?;
    let value = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if value.is_empty() || value == "null" {
        None
    } else {
        Some(value)
    }
}

fn settings_get_any(name: &str) -> Option<String> {
    ["secure", "system", "global"]
        .iter()
        .find_map(|namespace| settings_get_namespace(namespace, name))
}

fn settings_put_sync(name: &str, value: &str) {
    let _ = Command::new("/system/bin/settings")
        .args(["put", "secure", name, value])
        .status();
}

fn settings_put_async(name: &'static str, value: &'static str) {
    thread::spawn(move || {
        let _ = Command::new("/system/bin/settings")
            .args(["put", "secure", name, value])
            .status();
    });
}

fn invalidate_panel_writes() -> u64 {
    PANEL_WRITE_GENERATION
        .fetch_add(1, Ordering::AcqRel)
        .wrapping_add(1)
}

fn read_backlight() -> Option<u32> {
    fs::read_to_string(BL).ok()?.trim().parse::<u32>().ok()
}

fn remember_framework_backlight() {
    // Never sample our own AOD/FOD override as the normal screen brightness.
    if LAST_PANEL_OVERRIDE.load(Ordering::Acquire) != NO_PANEL_OVERRIDE {
        return;
    }
    if let Some(value) = read_backlight() {
        if value > 0 {
            LAST_FRAMEWORK_BACKLIGHT.store(value, Ordering::Release);
        }
    }
}

fn should_restore_panel_backlight(
    current: Option<u32>,
    override_value: u32,
    saved_framework_value: u32,
) -> bool {
    override_value != NO_PANEL_OVERRIDE
        && current == Some(override_value)
        && saved_framework_value > 0
}

fn restore_framework_backlight(ticket: u64) {
    let _writer = PANEL_WRITE_MUTEX
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    if PANEL_WRITE_GENERATION.load(Ordering::Acquire) != ticket {
        return;
    }
    // Wait briefly for PowerManager/DPC to finish the wake transition. A quick
    // second sleep invalidates this ticket and aborts the restore immediately.
    let mut awake = false;
    for _ in 0..10 {
        if PANEL_WRITE_GENERATION.load(Ordering::Acquire) != ticket {
            return;
        }
        if matches!(read_power_state(), PowerState::Awake) {
            awake = true;
            break;
        }
        thread::sleep(Duration::from_millis(100));
    }
    if !awake {
        klog("Wake brightness restore skipped: PowerManager did not report Awake");
        return;
    }

    let override_value = LAST_PANEL_OVERRIDE.load(Ordering::Acquire);
    if override_value == NO_PANEL_OVERRIDE {
        return;
    }
    let current = read_backlight();
    let saved = LAST_FRAMEWORK_BACKLIGHT.load(Ordering::Acquire);

    if !should_restore_panel_backlight(current, override_value, saved) {
        // If ColorOS/HWC already changed the node, trust the framework and do
        // not overwrite its newer brightness decision.
        if let Some(value) = current {
            if value > 0 && value != override_value {
                LAST_FRAMEWORK_BACKLIGHT.store(value, Ordering::Release);
            }
        }
        LAST_PANEL_OVERRIDE.store(NO_PANEL_OVERRIDE, Ordering::Release);
        klog("Wake brightness restore skipped: framework already changed panel backlight or no baseline was saved");
        return;
    }

    if PANEL_WRITE_GENERATION.load(Ordering::Acquire) != ticket {
        return;
    }
    match OpenOptions::new().write(true).open(BL) {
        Ok(mut file) => match write!(file, "{saved}") {
            Ok(()) => {
                LAST_PANEL_OVERRIDE.store(NO_PANEL_OVERRIDE, Ordering::Release);
                klog(&format!("SCREEN ON -> restored framework backlight={saved} after temporary AOD/FOD override={override_value}"));
            }
            Err(error) => klog(&format!("Wake brightness restore failed: {error}")),
        },
        Err(error) => klog(&format!("Wake brightness restore open failed: {error}")),
    }
}

fn apply_panel_backlight_with_state(
    ticket: u64,
    value: u32,
    only_if_zero: bool,
    power_state: PowerState,
) -> bool {
    let _writer = PANEL_WRITE_MUTEX
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    if PANEL_WRITE_GENERATION.load(Ordering::Acquire) != ticket {
        return false;
    }
    if only_if_zero && read_backlight() != Some(0) {
        return false;
    }
    if !power_state.permits_panel_override() {
        klog("Panel override skipped: display is interactive or state is unavailable");
        return false;
    }
    // A wake arriving during the power-state check invalidates this temporary write.
    if PANEL_WRITE_GENERATION.load(Ordering::Acquire) != ticket {
        klog("Panel override cancelled: newer display request arrived during power query");
        return false;
    }

    let applied = if read_backlight() == Some(value) {
        true
    } else {
        match OpenOptions::new().write(true).open(BL) {
            Ok(mut file) => match write!(file, "{value}") {
                Ok(()) => {
                    klog(&format!("Panel override committed value={value}"));
                    true
                }
                Err(error) => {
                    klog(&format!("Panel override failed: {error}"));
                    false
                }
            },
            Err(error) => {
                klog(&format!("Panel override open failed: {error}"));
                false
            }
        }
    };
    if applied {
        LAST_PANEL_OVERRIDE.store(value, Ordering::Release);
    }
    applied
}

fn apply_panel_backlight(ticket: u64, value: u32, only_if_zero: bool) -> bool {
    let power_state = read_power_state();
    apply_panel_backlight_with_state(ticket, value, only_if_zero, power_state)
}

fn write_backlight(value: u32) {
    // Read power once. A late icon callback while awake must not invalidate
    // a pending framework-brightness restore or claim the interactive panel.
    let power_state = read_power_state();
    if !power_state.permits_panel_override() {
        klog("Panel override request ignored: display is interactive or state is unavailable");
        return;
    }
    let ticket = invalidate_panel_writes();
    let _ = apply_panel_backlight_with_state(ticket, value, false, power_state);
}

fn ensure_aod_backlight(ticket: u64) {
    // Preserve the original fixed AOD panel level; ColorOS owns screen-on brightness.
    let _ = apply_panel_backlight(ticket, current_aod_bl(), true);
}

fn write_panel_raw(value: u32) -> bool {
    if fod_panel_busy() {
        return false;
    }
    if let Ok(mut f) = OpenOptions::new().write(true).open(BL) {
        if write!(f, "{value}").is_ok() {
            LAST_PANEL_OVERRIDE.store(value, Ordering::Release);
            return true;
        }
    }
    false
}

fn fade_out_aod_backlight(ticket: u64, is_workshop: bool) {
    let start_bl = match read_backlight() {
        Some(v) if v > 0 => v,
        _ => return,
    };

    // Seamless (Workshop) hides AodClockLayout ~114ms after onEnergySavingNotifyHide.
    // Panoramic (Full-Screen) and Classic stay visible for 500-850ms before DOZE->OFF.
    let (fractions, step_ms): (&[f32], u64) = if is_workshop {
        (&[0.68, 0.44, 0.26, 0.14, 0.06, 0.02, 0.0], 16)
    } else {
        (
            &[
                0.78, 0.58, 0.42, 0.29, 0.19, 0.12, 0.07, 0.04, 0.02, 0.01, 0.0,
            ],
            32,
        )
    };

    let mut prev_written = start_bl;
    for (idx, &frac) in fractions.iter().enumerate() {
        if PANEL_WRITE_GENERATION.load(Ordering::Acquire) != ticket {
            return;
        }
        let step_bl = if frac <= 0.0 {
            0
        } else {
            ((start_bl as f32) * frac).round().max(1.0) as u32
        };
        if step_bl != prev_written {
            if !write_panel_raw(step_bl) {
                break;
            }
            prev_written = step_bl;
        }
        if idx + 1 < fractions.len() {
            thread::sleep(Duration::from_millis(step_ms));
        }
    }
    klog(&format!(
        "AOD_FADE_OUT_COMMITTED: smooth energy-saving ramp {start_bl}->0 completed (workshop={is_workshop})"
    ));
}

fn ensure_aod_backlight_settled(ticket: u64, from_off: bool) {
    // ON->DOZE (e.g., after failed SOFOD): panel is already live; rescue 0 immediately
    // and smoothly glide down/up if HWC left brightness far from the dynamic AOD target.
    if !from_off {
        for delay_ms in [180u64, 380, 550] {
            thread::sleep(Duration::from_millis(delay_ms));
            if PANEL_WRITE_GENERATION.load(Ordering::Acquire) != ticket {
                return;
            }
            if fod_panel_busy() {
                continue;
            }
            if !read_power_state().permits_panel_override() {
                return;
            }
            if refresh_wallpaper_aod_flag() {
                if let Some(cur_now) = read_backlight() {
                    if cur_now > 0 {
                        PANORAMIC_NATIVE_BL.store(cur_now, Ordering::Release);
                        return;
                    }
                }
                if fod_panel_busy() {
                    return;
                }
            }
            let target = current_aod_bl();
            if let Some(cur) = read_backlight() {
                if cur == 0 {
                    let _ = apply_panel_backlight(ticket, target, true);
                } else if (cur as i32 - target as i32).abs() >= 12 {
                    let steps = 10usize;
                    let mut prev_written = cur;
                    for i in 1..=steps {
                        if PANEL_WRITE_GENERATION.load(Ordering::Acquire) != ticket {
                            return;
                        }
                        let t = (i as f32) / (steps as f32);
                        let ease = t * t * (3.0 - 2.0 * t);
                        let val = ((cur as f32) + ((target as f32) - (cur as f32)) * ease)
                            .round()
                            .max(1.0) as u32;
                        if val != prev_written {
                            if !write_panel_raw(val) {
                                return;
                            }
                            prev_written = val;
                        }
                        if i < steps {
                            thread::sleep(Duration::from_millis(18));
                        }
                    }
                    klog(&format!(
                        "AOD_ON_DOZE_SETTLE: smooth glide {cur}->{target} completed"
                    ));
                    return;
                }
            }
        }
        return;
    }

    // OFF->DOZE: overlap power-state check with DSI panel power-on, then sample the fresh
    // 1-shot wake ALS target and run a smooth ramp from current brightness (0 or HWC initial
    // value like 4/231) to the dynamic target without abrupt jumps.
    let start = Instant::now();
    if !read_power_state().permits_panel_override() {
        return;
    }

    let target_ready = Duration::from_millis(195);
    if let Some(remaining) = target_ready.checked_sub(start.elapsed()) {
        thread::sleep(remaining);
    }

    if PANEL_WRITE_GENERATION.load(Ordering::Acquire) != ticket {
        return;
    }
    let Some(start_bl) = read_backlight() else {
        return;
    };
    let target = current_aod_bl();

    if start_bl == 0 {
        const FRACTIONS: [f32; 8] = [0.05, 0.11, 0.20, 0.32, 0.47, 0.65, 0.84, 1.00];
        let mut prev_written = 0u32;
        for (idx, frac) in FRACTIONS.iter().enumerate() {
            if PANEL_WRITE_GENERATION.load(Ordering::Acquire) != ticket {
                return;
            }
            let step_bl = ((target as f32) * frac).round().max(1.0) as u32;
            if step_bl != prev_written {
                if !write_panel_raw(step_bl) {
                    break;
                }
                prev_written = step_bl;
            }
            if idx + 1 < FRACTIONS.len() {
                thread::sleep(Duration::from_millis(26));
            }
        }
        klog(&format!(
            "AOD_FADE_IN_COMMITTED: smooth OFF->DOZE dynamic ramp 1->{target} completed"
        ));
    } else if (start_bl as i32 - target as i32).abs() >= 8 {
        let steps = 10usize;
        let mut prev_written = start_bl;
        for i in 1..=steps {
            if PANEL_WRITE_GENERATION.load(Ordering::Acquire) != ticket {
                return;
            }
            let t = (i as f32) / (steps as f32);
            let ease = t * t * (3.0 - 2.0 * t);
            let step_bl = ((start_bl as f32) + ((target as f32) - (start_bl as f32)) * ease)
                .round()
                .max(1.0) as u32;
            if step_bl != prev_written {
                if !write_panel_raw(step_bl) {
                    break;
                }
                prev_written = step_bl;
            }
            if i < steps {
                thread::sleep(Duration::from_millis(18));
            }
        }
        klog(&format!(
            "AOD_FADE_IN_COMMITTED: smooth OFF->DOZE glide {start_bl}->{target} completed"
        ));
    }

    // Safety net: rescue late 0 or non-zero FOD/framework backlight overwrites during DOZE settle.
    for extra_ms in [120u64, 220, 350] {
        thread::sleep(Duration::from_millis(extra_ms));
        if PANEL_WRITE_GENERATION.load(Ordering::Acquire) != ticket {
            return;
        }
        if !read_power_state().permits_panel_override() {
            return;
        }
        let target = current_aod_bl();
        if let Some(cur) = read_backlight() {
            if cur == 0 {
                let _ = apply_panel_backlight(ticket, target, true);
                klog(&format!("AOD_DOZE_LATE_RESCUE: restored 0->{target}"));
            } else if (cur as i32 - target as i32).abs() >= 6 {
                let steps = 8usize;
                let mut prev_written = cur;
                for i in 1..=steps {
                    if PANEL_WRITE_GENERATION.load(Ordering::Acquire) != ticket {
                        return;
                    }
                    let t = (i as f32) / (steps as f32);
                    let ease = t * t * (3.0 - 2.0 * t);
                    let step_bl = ((cur as f32) + ((target as f32) - (cur as f32)) * ease)
                        .round()
                        .clamp(1.0, 255.0) as u32;
                    if step_bl != prev_written {
                        let _ = write_panel_raw(step_bl);
                        prev_written = step_bl;
                    }
                    if i < steps {
                        thread::sleep(Duration::from_millis(16));
                    }
                }
                klog(&format!(
                    "AOD_DOZE_LATE_RESCUE: smoothed late overwrite {cur}->{target}"
                ));
            }
        }
    }
}

fn read_power_state() -> PowerState {
    let output = match Command::new("/system/bin/timeout")
        .args(["2", "/system/bin/dumpsys", "-t", "1", "power"])
        .output()
    {
        Ok(output) if output.status.success() => output,
        _ => return PowerState::Unknown,
    };
    parse_power_state(&String::from_utf8_lossy(&output.stdout))
}

fn display_really_awake() -> bool {
    !read_power_state().permits_panel_override()
}

fn is_aod_master_enabled() -> bool {
    settings_get("Setting_AodSwitchEnable")
        .map(|v| v == "1")
        .unwrap_or(false)
}

fn is_all_day_aod() -> bool {
    if !is_aod_master_enabled() {
        return false;
    }
    let energy = settings_get_any("Setting_AodUserEnergySavingSet").unwrap_or_default();
    let imm = settings_get_any("Setting_AodEnableImmediate").unwrap_or_default();
    energy == "0" && imm == "1"
}

// EVONIX_TEST6_SCHEDULED_AOD: Read active ColorOS scheduled-AOD window.
// This is evaluated only on a power-saving hide event, not continuously.
fn aod_schedule_minute(hour_key: &str, minute_key: &str) -> Option<u32> {
    // ColorOS stores these schedule values in different namespaces across builds.
    let hour = settings_get_any(hour_key)?.parse::<u32>().ok()?;
    let minute = settings_get_any(minute_key)?.parse::<u32>().ok()?;
    if hour > 23 || minute > 59 {
        return None;
    }
    Some(hour * 60 + minute)
}

fn minute_in_schedule(now: u32, start: u32, end: u32) -> bool {
    if now >= 24 * 60 || start >= 24 * 60 || end >= 24 * 60 || start == end {
        return false;
    }
    if start < end {
        start <= now && now < end
    } else {
        // Supports overnight intervals such as 23:00 -> 01:00.
        now >= start || now < end
    }
}

fn aod_scheduled_now() -> bool {
    if !is_aod_master_enabled()
        || settings_get_any("Setting_AodUserSetTime").as_deref() != Some("1")
        || settings_get_any("Setting_AodEnableImmediate").as_deref() != Some("0")
        || settings_get_any("Setting_AodUserEnergySavingSet").as_deref() != Some("0")
    {
        return false;
    }
    let Some(start) =
        aod_schedule_minute("Setting_AodSetTimeBeginHour", "Setting_AodSetTimeBeginMin")
    else {
        return false;
    };
    let Some(end) = aod_schedule_minute("Setting_AodSetTimeEndHour", "Setting_AodSetTimeEndMin")
    else {
        return false;
    };
    // Do not reinterpret an equal start/end as a full-day schedule.
    if start == end {
        return false;
    }
    let output = match Command::new("/system/bin/date").arg("+%H:%M").output() {
        Ok(v) if v.status.success() => v,
        _ => return false,
    };
    let local_time = String::from_utf8_lossy(&output.stdout);
    let Some((hour, minute)) = local_time.trim().split_once(':') else {
        return false;
    };
    let (Ok(hour), Ok(minute)) = (hour.parse::<u32>(), minute.parse::<u32>()) else {
        return false;
    };
    if hour > 23 || minute > 59 {
        return false;
    }
    let now = hour * 60 + minute;
    minute_in_schedule(now, start, end)
}

// These are the actual ColorOS AOD notification controls on this build.
// AodSettingsValueProxy.getAodNewNotificationEnable() reads
// notification_wake_enabled with a default of 1; setAodNewNotificationEnable()
// writes the same key. It is NOT a generic-only screen wake preference.
// The edge-lighting notification option is stored in
// oplus_customize_aod_curved_display_notification_switch. SystemUI also has
// a separate message-display switch, which is accepted as an additional
// compatibility path. Any one enabled option may request a Seamless AOD pulse.
fn notification_trigger_enabled_values(
    new_notifications: Option<&str>,
    edge_lighting: Option<&str>,
    aod_message: Option<&str>,
) -> bool {
    // Match the default in AodSettingsValueProxy: missing means enabled.
    let new_enabled = match new_notifications {
        None | Some("1") => true,
        Some("0") => false,
        Some(_) => false,
    };
    let edge_enabled = edge_lighting == Some("1");
    let message_enabled = aod_message == Some("1");
    new_enabled || edge_enabled || message_enabled
}

fn edge_lighting_enabled_values(edge_switch: Option<&str>, edge_color: Option<&str>) -> bool {
    if edge_switch == Some("1") {
        return true;
    }
    match edge_color.map(|v| v.trim()) {
        Some(color) if !color.is_empty() && !color.eq_ignore_ascii_case("none") => true,
        _ => false,
    }
}

fn is_edge_lighting_enabled() -> bool {
    let edge_switch = settings_get_any("oplus_customize_aod_curved_display_notification_switch");
    let edge_color =
        settings_get_any("oplus_customize_comm_incallui_curved_display_notification_color");
    edge_lighting_enabled_values(edge_switch.as_deref(), edge_color.as_deref())
}

fn notification_trigger_enabled() -> bool {
    let new_notifications = settings_get_any("notification_wake_enabled");
    let edge_lighting = settings_get_any("oplus_customize_aod_curved_display_notification_switch");
    let edge_color =
        settings_get_any("oplus_customize_comm_incallui_curved_display_notification_color");
    let aod_message = settings_get_any("oplus_customize_aod_display_notification_msg_switch");
    let enabled =
        notification_trigger_enabled_values(
            new_notifications.as_deref(),
            edge_lighting.as_deref(),
            aod_message.as_deref(),
        ) || edge_lighting_enabled_values(edge_lighting.as_deref(), edge_color.as_deref());

    klog(&format!(
        "Notification trigger switches: notification_wake_enabled={:?} (AOD New notifications; default=1), oplus_customize_aod_curved_display_notification_switch={:?}, edge_color={:?}, oplus_customize_aod_display_notification_msg_switch={:?}, enabled={}",
        new_notifications, edge_lighting, edge_color, aod_message, enabled
    ));
    enabled
}

fn notification_aod_schedule_allowed() -> bool {
    if settings_get_any("Setting_AodUserSetTime").as_deref() != Some("1") {
        return true;
    }
    if settings_get_any("Setting_AodEnableImmediate").as_deref() != Some("0")
        || settings_get_any("Setting_AodUserEnergySavingSet").as_deref() != Some("0")
    {
        return false;
    }

    let Some(start) =
        aod_schedule_minute("Setting_AodSetTimeBeginHour", "Setting_AodSetTimeBeginMin")
    else {
        return false;
    };
    let Some(end) = aod_schedule_minute("Setting_AodSetTimeEndHour", "Setting_AodSetTimeEndMin")
    else {
        return false;
    };
    if start == end {
        return false;
    }
    let output = match Command::new("/system/bin/date").arg("+%H:%M").output() {
        Ok(v) if v.status.success() => v,
        _ => return false,
    };
    let local_time = String::from_utf8_lossy(&output.stdout);
    let Some((hour, minute)) = local_time.trim().split_once(':') else {
        return false;
    };
    let (Ok(hour), Ok(minute)) = (hour.parse::<u32>(), minute.parse::<u32>()) else {
        return false;
    };
    if hour > 23 || minute > 59 {
        return false;
    }
    let now = hour * 60 + minute;
    minute_in_schedule(now, start, end)
}

fn notification_aod_display_allowed() -> bool {
    let aod_master = settings_get_any("Setting_AodEnable");
    if aod_master.as_deref() != Some("1") || !is_aod_master_enabled() {
        klog(&format!(
            "AOD display rejected: Setting_AodEnable={:?}, Setting_AodSwitchEnable={:?} (user AOD switch is off)",
            aod_master, settings_get_any("Setting_AodSwitchEnable")
        ));
        return false;
    }
    if !notification_aod_schedule_allowed() {
        klog("AOD display rejected: the user's configured AOD schedule is inactive");
        return false;
    }
    true
}

fn notification_aod_user_allowed() -> bool {
    if !notification_aod_display_allowed() {
        return false;
    }
    if !notification_trigger_enabled() {
        klog("Notification AOD rejected: all supported notification trigger switches are OFF");
        return false;
    }
    true
}

fn request_coloros_aod_show() -> bool {
    let result = Command::new("/system/bin/am")
        .args([
            "broadcast",
            "--user",
            "current",
            "-a",
            "com.android.systemui.aod.WAKEUP_TIME",
            "-p",
            "com.android.systemui",
        ])
        .output();

    match result {
        Ok(output) if output.status.success() => {
            let response = String::from_utf8_lossy(&output.stdout).trim().to_string();
            klog(&format!(
                "COLOROS_AOD_SHOW_REQUEST: sent WAKEUP_TIME to SystemUI without changing the AOD switch ({response})"
            ));
            true
        }
        Ok(output) => {
            let error = String::from_utf8_lossy(&output.stderr).trim().to_string();
            klog(&format!(
                "COLOROS_AOD_SHOW_REQUEST_FAILED: am broadcast exit={} stderr={error}",
                output.status
            ));
            false
        }
        Err(error) => {
            klog(&format!(
                "COLOROS_AOD_SHOW_REQUEST_FAILED: unable to invoke am broadcast: {error}"
            ));
            false
        }
    }
}

fn retry_notification_when_power_state_settles() {
    let ticket = NOTIFICATION_AOD_RETRY_GENERATION
        .fetch_add(1, Ordering::AcqRel)
        .wrapping_add(1);
    thread::spawn(move || {
        // Bounded retries only. This worker never opens the AOD window itself:
        // it queues one request for the authoritative daemon event loop.
        for delay in [250u64, 650, 1200] {
            thread::sleep(Duration::from_millis(delay));
            if NOTIFICATION_AOD_RETRY_GENERATION.load(Ordering::Acquire) != ticket {
                return;
            }
            match read_power_state() {
                PowerState::Asleep => {
                    NOTIFICATION_AOD_RETRY_POWER_STATE.store(1, Ordering::Release);
                    NOTIFICATION_AOD_RETRY_PENDING.store(1, Ordering::Release);
                    klog("NOTIFICATION_AOD_RETRY_READY: asleep state settled; queued for main daemon loop");
                    return;
                }
                PowerState::Dozing => {
                    NOTIFICATION_AOD_RETRY_POWER_STATE.store(2, Ordering::Release);
                    NOTIFICATION_AOD_RETRY_PENDING.store(1, Ordering::Release);
                    klog("NOTIFICATION_AOD_RETRY_READY: dozing state settled; queued for main daemon loop");
                    return;
                }
                PowerState::Awake => {
                    klog("Notification AOD retry cancelled: display is awake");
                    return;
                }
                PowerState::Unknown => {}
            }
        }
        if NOTIFICATION_AOD_RETRY_GENERATION.load(Ordering::Acquire) == ticket {
            klog("Notification AOD retry expired: PowerManager state stayed unknown");
        }
    });
}

fn start_notification_aod_window(
    allow_power_retry: bool,
    settled_power_state: Option<PowerState>,
) -> bool {
    let observed_power_state = read_power_state();
    // The bounded retry worker just observed a stable screen-off state. If a
    // second dumpsys call transiently fails, retain that observation; the
    // 250ms window worker still revalidates PowerManager before showing AOD.
    let power_state = if observed_power_state == PowerState::Unknown {
        settled_power_state.unwrap_or(PowerState::Unknown)
    } else {
        observed_power_state
    };
    if !matches!(power_state, PowerState::Asleep | PowerState::Dozing) {
        klog(&format!(
            "Notification AOD rejected: display is not screen-off (power state={:?})",
            power_state
        ));
        if power_state == PowerState::Unknown && allow_power_retry {
            retry_notification_when_power_state_settles();
        } else if power_state == PowerState::Awake {
            NOTIFICATION_AOD_RETRY_GENERATION.fetch_add(1, Ordering::AcqRel);
            NOTIFICATION_AOD_RETRY_PENDING.store(0, Ordering::Release);
            NOTIFICATION_AOD_RETRY_POWER_STATE.store(0, Ordering::Release);
        }
        return false;
    }
    NOTIFICATION_AOD_RETRY_GENERATION.fetch_add(1, Ordering::AcqRel);
    NOTIFICATION_AOD_RETRY_PENDING.store(0, Ordering::Release);
    NOTIFICATION_AOD_RETRY_POWER_STATE.store(0, Ordering::Release);
    if !notification_aod_user_allowed() {
        return false;
    }

    let energy_hidden = settings_get_any("rodin_aod_energy_hidden").as_deref() == Some("1");
    let already_active = NOTIFICATION_AOD_ACTIVE.load(Ordering::Acquire) != 0;

    // The energy-hidden marker is NEES-internal bookkeeping only. The
    // Setting_AodSwitchEnable preference is never written by this daemon.
    if !already_active && !is_aod_master_enabled() {
        klog("Notification AOD ignored: the user's AOD switch is OFF");
        return false;
    }

    if !already_active {
        NOTIFICATION_AOD_REHIDE.store(energy_hidden as u32, Ordering::Release);
    }

    let ticket = NOTIFICATION_AOD_GENERATION
        .fetch_add(1, Ordering::AcqRel)
        .wrapping_add(1);
    NOTIFICATION_AOD_ACTIVE.store(1, Ordering::Release);

    // Let NotificationManagerService finish posting the record. ColorOS'
    // native AOD notification listener owns the actual show transition;
    // NEES only removes its private content-hidden marker temporarily.
    thread::spawn(move || {
        thread::sleep(Duration::from_millis(250));
        if NOTIFICATION_AOD_GENERATION.load(Ordering::Acquire) != ticket {
            return;
        }
        if !matches!(read_power_state(), PowerState::Asleep | PowerState::Dozing)
            || !notification_aod_user_allowed()
        {
            NOTIFICATION_AOD_ACTIVE.store(0, Ordering::Release);
            NOTIFICATION_AOD_REHIDE.store(0, Ordering::Release);
            klog("NOTIFICATION_AOD_WAKE_ABORTED: display state or user preference changed before AOD restore");
            return;
        }

        let rehide_after_window = NOTIFICATION_AOD_REHIDE.load(Ordering::Acquire) != 0;
        if rehide_after_window {
            settings_put_sync("rodin_aod_energy_hidden", "0");
        }

        // This is the stock SystemUI AOD wake receiver action. Its listener
        // calls OplusDozeServiceEx.startShow(true); it does not call
        // PowerManager.wakeUp() and does not change Setting_AodSwitchEnable.
        let sent = request_coloros_aod_show();
        if !sent {
            thread::sleep(Duration::from_millis(350));
            if matches!(read_power_state(), PowerState::Asleep | PowerState::Dozing)
                && notification_aod_user_allowed()
            {
                klog("Notification AOD retry: first WAKEUP_TIME broadcast failed");
                let _ = request_coloros_aod_show();
            }
        }
        klog("NEW_NOTIFICATION_AOD_WAKE: requested native SystemUI AOD show; user AOD switch unchanged");

        thread::sleep(Duration::from_millis(200));
        if NOTIFICATION_AOD_GENERATION.load(Ordering::Acquire) == ticket
            && matches!(read_power_state(), PowerState::Asleep | PowerState::Dozing)
        {
            let bl_ticket = invalidate_panel_writes();
            ensure_aod_backlight(bl_ticket);
        }

        thread::sleep(Duration::from_secs(8));
        if NOTIFICATION_AOD_GENERATION.load(Ordering::Acquire) != ticket {
            return;
        }
        if !matches!(read_power_state(), PowerState::Asleep | PowerState::Dozing) {
            NOTIFICATION_AOD_ACTIVE.store(0, Ordering::Release);
            NOTIFICATION_AOD_REHIDE.store(0, Ordering::Release);
            return;
        }

        let rehide_after_window = NOTIFICATION_AOD_REHIDE.load(Ordering::Acquire) != 0;
        let still_allowed = notification_aod_display_allowed();
        if !still_allowed {
            // Also signal the main loop when the user disables AOD during a
            // notification pulse that began while ordinary AOD was visible.
            // This path never writes Setting_AodSwitchEnable.
            if rehide_after_window {
                settings_put_sync("rodin_aod_energy_hidden", "0");
            }
            klog("NOTIFICATION_AOD_WINDOW_END_DISABLED: user AOD preference or schedule changed during the pulse");
        } else if rehide_after_window {
            settings_put_sync("rodin_aod_energy_hidden", "1");
            klog("NOTIFICATION_AOD_WINDOW_END_HIDDEN: restored NEES internal fingerprint-only marker; user AOD switch unchanged");
        } else {
            klog("NOTIFICATION_AOD_WINDOW_END_RESTORED: no AOD settings were changed");
        }
        NOTIFICATION_AOD_ACTIVE.store(0, Ordering::Release);
        NOTIFICATION_AOD_REHIDE.store(0, Ordering::Release);
    });

    true
}

fn main() {
    let verify_only = std::env::args().any(|arg| arg == "--verify-only");

    match authorize() {
        Ok(_) => {
            if verify_only {
                klog("V4 shared authorization OK (verify-only)");
                return;
            }
            klog("V4 shared authorization OK");
        }
        Err(e) => {
            klog(&format!("AUTH NOTICE: {e}"));
            if verify_only {
                std::process::exit(73);
            }
            klog("Continuing in shared daemon mode");
        }
    }

    set_prop("sys.nees4.authorized", "1");
    set_prop("ro.nees.fod.compat", "1");
    set_prop("persist.sys.rodin.aod_keep_doze", "1");

    while !std::path::Path::new(BL).exists() {
        thread::sleep(Duration::from_millis(500));
    }

    let mut display_awake = matches!(read_power_state(), PowerState::Awake);
    if display_awake {
        remember_framework_backlight();
    }
    let mut last_brightness_sample = Instant::now();

    let aod_enabled = is_aod_master_enabled();
    klog("started AOD=28 FP=100 (ready)");

    let mut pending_energy_hide = false;
    let mut energy_hide_permitted = aod_enabled && !is_all_day_aod() && !aod_scheduled_now();
    let mut consecutive_dark_lux: u8 = 0;
    let mut energy_hide_active = false;
    let mut fp_only_phase = !aod_enabled;
    FP_ONLY_STATE_ATOMIC.store(fp_only_phase, Ordering::Release);
    spawn_screen_state_watcher();
    let mut fp_panel_allowed = !aod_enabled;
    let mut tap_clock_active = false;
    let mut fingerprint_wake_pending = false;
    let mut edge_lighting_active = false;
    let mut last_hardware_tap_aod_show: Option<Instant> = None;
    let mut last_notification_wake: Option<Instant> = None;

    loop {
        #[cfg(target_os = "android")]
        {
            static INJECTOR_STARTED: std::sync::atomic::AtomicBool =
                std::sync::atomic::AtomicBool::new(false);
            if !INJECTOR_STARTED.swap(true, Ordering::AcqRel) {
                thread::spawn(|| {
                    klog("SYSUI_INJECTOR: starting embedded memfd injector thread");
                    let _ = unsafe { nees_sysui_injector_run() };
                });
            }
        }
        let mut child = match Command::new("/system/bin/logcat")
            .args(["-b", "main,system,events", "-v", "brief", "-T", "1"])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
        {
            Ok(c) => c,
            Err(e) => {
                klog(&format!("cannot start logcat: {e}"));
                thread::sleep(Duration::from_secs(1));
                continue;
            }
        };

        let stdout = match child.stdout.take() {
            Some(s) => s,
            None => {
                thread::sleep(Duration::from_secs(1));
                continue;
            }
        };

        for result in BufReader::new(stdout).lines() {
            let line = match result {
                Ok(v) => v,
                Err(_) => continue,
            };

            if NOTIFICATION_AOD_RETRY_PENDING.swap(0, Ordering::AcqRel) != 0 {
                let settled_power_state =
                    match NOTIFICATION_AOD_RETRY_POWER_STATE.swap(0, Ordering::AcqRel) {
                        1 => Some(PowerState::Asleep),
                        2 => Some(PowerState::Dozing),
                        _ => None,
                    };
                klog("NOTIFICATION_AOD_RETRY_CONSUMED: main daemon loop is applying the deferred notification request");
                if start_notification_aod_window(false, settled_power_state) {
                    fp_only_phase = false;
                    energy_hide_active = false;
                    pending_energy_hide = false;
                    tap_clock_active = false;
                    fp_panel_allowed = true;
                }
            }

            // Sample the real panel node at a low rate while Android owns it.
            // This keeps manual and automatic brightness changes without polling dumpsys.
            if display_awake && last_brightness_sample.elapsed() >= Duration::from_millis(250) {
                remember_framework_backlight();
                last_brightness_sample = Instant::now();
            }

            FP_ONLY_STATE_ATOMIC.store(fp_only_phase, Ordering::Release);
            if line.contains("setLocalHBM set local hbm:2")
                || line.contains("showUdfpsOverlay reason=8")
                || line.contains("ALG_A: finger down")
            {
                FOD_TOUCH_ACTIVE.store(true, Ordering::Release);
                let _ = invalidate_panel_writes();
            }
            if line.contains("setLocalHBM set local hbm:0")
                || line.contains("showUdfpsOverlay reason=9")
                || line.contains("ALG_A: finger up")
            {
                FOD_TOUCH_ACTIVE.store(false, Ordering::Release);
                FOD_RELEASE_MS.store(monotonic_ms(), Ordering::Release);
            }
            if line.contains("Waking up from")
                && line.contains("android.service.fingerprint:WAKEUP")
            {
                fingerprint_wake_pending = true;
                klog("fingerprint wake detected -> keep transient panel brightness under ColorOS/FOD control");
            }

            // A fast finger lift/authentication error is the exact failure path
            // seen in the device log. Cancel any delayed NEES panel restore before
            // PowerManager returns the display to DOZE.
            if line.contains("[onError] Up too fast.")
                || line.contains("FingerprintManager, onAuthenticationError")
                || line.contains("FingerprintManager, onAuthenticationFailed")
                || (line.contains("FingerprintAuthenticationClient")
                    && line.contains("onAuthenticated(false)"))
            {
                invalidate_panel_writes();
                let ticket = PANEL_WRITE_GENERATION.load(Ordering::Acquire);
                klog(
                    "fingerprint attempt failed/cancelled -> invalidated pending NEES panel writes; scheduling smooth AOD brightness restore",
                );
                thread::spawn(move || ensure_aod_backlight_settled(ticket, false));
            }

            // On a real successful fingerprint unlock, let FOD/HWC finish its
            // illumination release, then adopt the native framework backlight
            // without writing a value to the panel.
            if line.contains("FingerprintAuthenticationClient")
                && line.contains("onAuthenticated(true)")
            {
                thread::spawn(|| {
                    thread::sleep(Duration::from_millis(900));
                    if !matches!(read_power_state(), PowerState::Awake) {
                        return;
                    }
                    let Some(current) = read_backlight() else {
                        return;
                    };
                    let previous_override = LAST_PANEL_OVERRIDE.load(Ordering::Acquire);
                    if current > 0 && current != previous_override {
                        LAST_FRAMEWORK_BACKLIGHT.store(current, Ordering::Release);
                        LAST_PANEL_OVERRIDE.store(NO_PANEL_OVERRIDE, Ordering::Release);
                        klog(&format!("fingerprint success -> adopted ColorOS framework backlight={current} without panel write"));
                    }
                });
            }

            if line.contains("PowerManagerService: Going to sleep due to sleep_fingerprint") {
                fingerprint_wake_pending = false;
            }

            if line.contains("PowerManagerService: Going to sleep")
                || line.contains("onStartedGoingToSleep")
            {
                if display_awake {
                    remember_framework_backlight();
                    // Only the initial Awake -> Sleep transition cancels a prior wake restore.
                    // Late onStartedGoingToSleep logs after ON->DOZE must not cancel DOZE settle.
                    invalidate_panel_writes();
                    NOTIFICATION_AOD_RETRY_GENERATION.fetch_add(1, Ordering::AcqRel);
                    NOTIFICATION_AOD_RETRY_PENDING.store(0, Ordering::Release);
                    NOTIFICATION_AOD_RETRY_POWER_STATE.store(0, Ordering::Release);
                    energy_hide_active = false;
                    pending_energy_hide = false;
                    fp_only_phase = !is_aod_master_enabled();
                    display_awake = false;
                }
            }

            let screen_became_on =
                line.contains("setScreenState changed:") && line.contains("->ON");
            let non_fingerprint_wake = line.contains("Waking up from")
                && !line.contains("android.service.fingerprint:WAKEUP");
            if screen_became_on || non_fingerprint_wake {
                let skip_panel_restore = fingerprint_wake_pending;
                let restore_ticket = invalidate_panel_writes();
                NOTIFICATION_AOD_RETRY_GENERATION.fetch_add(1, Ordering::AcqRel);
                NOTIFICATION_AOD_RETRY_PENDING.store(0, Ordering::Release);
                NOTIFICATION_AOD_RETRY_POWER_STATE.store(0, Ordering::Release);
                NOTIFICATION_AOD_GENERATION.fetch_add(1, Ordering::AcqRel);
                NOTIFICATION_AOD_ACTIVE.store(0, Ordering::Release);
                NOTIFICATION_AOD_REHIDE.store(0, Ordering::Release);
                set_live_aod_active(false);
                display_awake = true;
                settings_put_async("rodin_aod_energy_hidden", "0");
                if skip_panel_restore {
                    klog("fingerprint wake -> skipped NEES brightness restore; ColorOS/FOD retains panel ownership");
                } else {
                    thread::spawn(move || {
                        thread::sleep(Duration::from_millis(250));
                        restore_framework_backlight(restore_ticket);
                    });
                }
                fingerprint_wake_pending = false;
                edge_lighting_active = false;
                fp_panel_allowed = false;
                pending_energy_hide = false;
                tap_clock_active = false;
            }

            // NotificationManagerService reports every non-null enqueued notification.
            // The JAR patch makes this log unconditional for clearable/non-clearable
            // notifications; do not wake the physical display, only restore the
            // temporary AOD content when both user switches and schedule permit it.
            if line.contains("NotificationService--OplusNotificationManagerServiceExtImpl")
                && line.contains("onNotificationEnqueued")
            {
                let now = Instant::now();
                let should_trigger = last_notification_wake
                    .map(|last| now.duration_since(last) >= Duration::from_millis(1500))
                    .unwrap_or(true);
                if should_trigger {
                    last_notification_wake = Some(now);
                    if start_notification_aod_window(true, None) {
                        trigger_aod_als_oneshot();
                        fp_only_phase = false;
                        energy_hide_active = false;
                        pending_energy_hide = false;
                        tap_clock_active = false;
                        fp_panel_allowed = true;
                    }
                }
            }

            if line.contains("CurvedDisplayManager-->addSideFlash") {
                if is_edge_lighting_enabled() {
                    edge_lighting_active = true;
                    fp_only_phase = false;
                    pending_energy_hide = false;
                    fp_panel_allowed = true;
                    let ticket = invalidate_panel_writes();
                    thread::spawn(move || {
                        thread::sleep(Duration::from_millis(120));
                        ensure_aod_backlight(ticket);
                    });
                    klog("EDGE_LIGHTING_ACTIVE: CurvedDisplayManager addSideFlash -> panel brightness=28");
                }
            }

            if line.contains("CurvedDisplayManager-->onAnimationEnd")
                || line.contains("WorkshopAodController-->removeCurvedDisplayView")
            {
                if edge_lighting_active {
                    edge_lighting_active = false;
                    if !is_aod_master_enabled()
                        && NOTIFICATION_AOD_ACTIVE.load(Ordering::Acquire) == 0
                    {
                        fp_only_phase = true;
                    }
                    klog("EDGE_LIGHTING_END: released temporary edge-lighting panel state");
                }
            }

            if line.contains("NOTIFICATION_AOD_WAKE_ABORTED") {
                NOTIFICATION_AOD_ACTIVE.store(0, Ordering::Release);
                NOTIFICATION_AOD_REHIDE.store(0, Ordering::Release);
                if !display_awake && (!is_aod_master_enabled() || energy_hide_active) {
                    fp_only_phase = true;
                    fp_panel_allowed = true;
                } else {
                    fp_only_phase = !is_aod_master_enabled();
                }
                pending_energy_hide = false;
                tap_clock_active = false;
            }

            if line.contains("NOTIFICATION_AOD_WINDOW_END_HIDDEN")
                || line.contains("NOTIFICATION_AOD_WINDOW_END_DISABLED")
            {
                if line.contains("NOTIFICATION_AOD_WINDOW_END_HIDDEN") {
                    energy_hide_active = true;
                } else {
                    energy_hide_active = false;
                }
                fp_only_phase = true;
                pending_energy_hide = false;
                tap_clock_active = false;
                fp_panel_allowed = true;
                write_backlight(0);
            }

            // The framework restores clock content only for a real hardware tap
            // after checking the AOD preference, schedule and proximity. Carry
            // that confirmed state through DOZE entry instead of rereading two
            // settings processes while the native clock is being drawn.
            if line.contains("RodinAodTapBridge")
                && line.contains("AOD clock content restored for hardware tap")
            {
                let now = Instant::now();
                let should_show = last_hardware_tap_aod_show
                    .map(|last| now.duration_since(last) >= Duration::from_millis(700))
                    .unwrap_or(true);
                if should_show {
                    last_hardware_tap_aod_show = Some(now);
                    trigger_aod_als_oneshot();
                    tap_clock_active = true;
                    fp_only_phase = false;
                    pending_energy_hide = false;
                    energy_hide_active = false;
                    fp_panel_allowed = true;
                    thread::spawn(|| {
                        if request_coloros_aod_show() {
                            klog("HARDWARE_TAP_AOD_CONTENT_WAKE: requested stock WAKEUP_TIME after accepted hardware tap; user AOD switches unchanged");
                        }
                    });
                }
            }

            // Track ambient lux (RodinSensorCompat front/AOD/1-shot wake ALS + ColorOS panoramic)
            // 1-shot wake samples are taken at bl=0 (no screen leakage) so they apply immediately.
            let mut sampled_lux: Option<f32> = None;
            let is_aod_als_sample =
                line.contains("RodinSensorCompat") && line.contains("synthesized AOD ALS lux=");
            if line.contains("RodinSensorCompat")
                && (line.contains("synthesized front ALS lux=") || is_aod_als_sample)
            {
                sampled_lux = parse_f32_after(&line, "lux=");
            } else if line
                .contains("OplusAODLightController-->brightnessSensorListenerForPanoramicAOD")
            {
                sampled_lux = parse_f32_after(&line, "sensor lightValue=");
            }
            if let Some(lux) = sampled_lux {
                let accept_sample = if is_aod_als_sample {
                    consecutive_dark_lux = if lux <= 1.0 { 2 } else { 0 };
                    true
                } else if lux <= 1.0 {
                    consecutive_dark_lux = consecutive_dark_lux.saturating_add(1);
                    consecutive_dark_lux >= 2
                } else {
                    consecutive_dark_lux = 0;
                    true
                };
                if accept_sample {
                    let new_bl = lux_to_aod_bl(lux);
                    DYNAMIC_AOD_BL.store(new_bl, Ordering::Release);
                }
            }

            // 1. DOZE ENTRY (Normal AOD clock start — debounced with prop watcher)
            if line.contains("setScreenState changed:") && line.contains("->DOZE") && !fp_only_phase
            {
                let from_off = line.contains("OFF->DOZE");
                trigger_doze_entry_once(from_off, "logcat:DOZE");
            }

            // 2. ALL-DAY AOD KEEPALIVE
            // ColorOS wakes into DOZE for time updates then requests DOZE_SUSPEND.
            // Check both immediately and after +120ms in case mi_display zeroes backlight on suspend.
            if !fp_only_phase {
                if line.contains("Final-state=DOZE_SUSPEND") || line.contains("performAodUpdate") {
                    let ticket = PANEL_WRITE_GENERATION.load(Ordering::Acquire);
                    thread::spawn(move || {
                        for delay_ms in [0u64, 120] {
                            if delay_ms > 0 {
                                thread::sleep(Duration::from_millis(delay_ms));
                            }
                            if PANEL_WRITE_GENERATION.load(Ordering::Acquire) != ticket {
                                return;
                            }
                            if read_backlight() == Some(0) {
                                let bl = current_aod_bl();
                                if apply_panel_backlight(ticket, bl, true) {
                                    klog(&format!(
                                        "AOD keepalive -> rescued panel=0 with dynamic AOD brightness={bl}"
                                    ));
                                }
                            }
                        }
                    });
                }
            }

            // 3. POWER-SAVING (10s/smart) TIMEOUT HIDE
            if line.contains("-->onEnergySavingNotifyHide")
                && !line.contains("energySaving mode is closed")
                && !display_awake
                && !fp_only_phase
                && NOTIFICATION_AOD_ACTIVE.load(Ordering::Acquire) == 0
                && !edge_lighting_active
            {
                let allow_hide = if energy_hide_permitted {
                    true
                } else {
                    is_aod_master_enabled() && !is_all_day_aod() && !aod_scheduled_now()
                };
                if allow_hide {
                    let is_workshop = line.contains("WorkshopAodController");
                    let ticket = invalidate_panel_writes();
                    thread::spawn(move || {
                        fade_out_aod_backlight(ticket, is_workshop);
                    });
                    tap_clock_active = false;
                    set_live_aod_active(false);
                    pending_energy_hide = true;
                    energy_hide_active = true;
                    fp_only_phase = true;
                    fp_panel_allowed = true;
                    // Write persistent marker asynchronously so fade-out runs with 0ms lag.
                    settings_put_async("rodin_aod_energy_hidden", "1");
                    klog("power-saving AOD hide -> smooth fade-out started & armed SOFOD; user AOD switch left unchanged");
                } else if !is_aod_master_enabled() {
                    klog("power-saving AOD hide ignored: user AOD preference is disabled");
                } else {
                    klog("EVONIX_TEST6_SCHEDULED_AOD: ignore hide (all-day or scheduled window active)");
                }
            }

            // 4. TRANSITION TO OFF (Screen goes completely off)
            if line.contains("setScreenState changed:DOZE->OFF")
                && (pending_energy_hide || fp_only_phase)
            {
                set_live_aod_active(false);
                pending_energy_hide = false;
                fp_only_phase = true;
                fp_panel_allowed = true;
                if read_backlight() != Some(0) {
                    write_backlight(0);
                }
                klog("entered FP-only phase (screen OFF, panel 0; AOD preference unchanged)");
            }

            // The user can change AOD mode without restarting this daemon.
            // Refresh the screen-off ownership only on real wake/display events.
            let hint_wake = line.contains("notifyWakeUpCallback")
                || line.contains("RodinSensorCompat: instant pickup trigger")
                || line.contains("RodinSensorCompat: pickup -> synthetic 65611");
            let screen_off_transition = line.contains("setScreenState changed:")
                && (line.contains("->DOZE") || line.contains("->OFF"));
            if screen_off_transition {
                let notif_active = NOTIFICATION_AOD_ACTIVE.load(Ordering::Acquire) != 0;
                if !((tap_clock_active || notif_active || edge_lighting_active)
                    && line.contains("->DOZE"))
                {
                    tap_clock_active = false;
                    let master = is_aod_master_enabled();
                    energy_hide_permitted = master && !is_all_day_aod() && !aod_scheduled_now();
                    let content = settings_get("Setting_AodSwitchEnable")
                        .map(|value| value == "1")
                        .unwrap_or(master);
                    let nees_energy_hidden = energy_hide_active;
                    fp_only_phase =
                        nees_energy_hidden || power_state::hint_only_mode(master, content);
                }
                fp_panel_allowed = true;
            }

            // No settings subprocesses on the pickup callback. The mode was
            // synchronized at screen-off, and write_backlight performs the
            // single fresh power-state check before changing the panel.
            // If AOD is enabled and was only hidden by the 10s energy-saving timeout,
            // Raise-to-Wake restores the native AOD clock rather than FP-only hint mode.
            if hint_wake && energy_hide_active {
                trigger_aod_als_oneshot();
                let _ = invalidate_panel_writes();
                tap_clock_active = true;
                fp_only_phase = false;
                pending_energy_hide = false;
                energy_hide_active = false;
                fp_panel_allowed = true;
                settings_put_async("rodin_aod_energy_hidden", "0");
                klog("PICKUP_AOD_CONTENT_WAKE: restored AOD phase on raise-to-wake; skipped FP_BL=100");
            }

            // Keep FP_BL=100 strictly for pure screen-off fingerprint hint mode
            if fp_only_phase {
                if hint_wake {
                    fp_panel_allowed = true;
                    write_backlight(FP_BL);
                    klog("Native screen-off wake -> hint brightness requested");
                }

                if line.contains("OnScreenFingerprintIcon") {
                    if line.contains("setVisibility VISIBLE") {
                        fp_panel_allowed = true;
                        write_backlight(FP_BL);
                    } else if line.contains("setVisibility INVISIBLE") && fp_panel_allowed {
                        write_backlight(0);
                    }
                }
            }

            // 6. SCREEN WAKE TO ON (Device awake / interactive)
            if line.contains("setScreenState changed:") && line.contains("->ON") {
                fp_panel_allowed = false;
                klog("SCREEN ON -> release FP brightness control");

                pending_energy_hide = false;
                let was_energy_hidden = energy_hide_active;
                energy_hide_active = false;

                if was_energy_hidden {
                    fp_only_phase = !is_aod_master_enabled();

                    // Clear only NEES' private marker. The user's AOD switch
                    // is never restored or rewritten by this daemon.
                    thread::spawn(|| {
                        thread::sleep(Duration::from_millis(500));
                        if display_really_awake() {
                            settings_put_sync("rodin_aod_energy_hidden", "0");
                            klog("real wake -> cleared NEES energy-hidden marker; user AOD switch unchanged");
                        }
                    });
                } else {
                    let aod_on = is_aod_master_enabled();
                    fp_only_phase = !aod_on;
                }
            }
        }

        klog("logcat stream ended, restarting in 500ms");
        thread::sleep(Duration::from_millis(500));
    }
}

#[cfg(test)]
mod panel_restore_tests {
    use super::{
        notification_trigger_enabled_values, should_restore_panel_backlight, NO_PANEL_OVERRIDE,
    };
    use crate::AOD_BL;

    #[test]
    fn schedule_window_handles_daytime_and_overnight_ranges() {
        use super::minute_in_schedule;
        assert!(minute_in_schedule(9 * 60, 8 * 60, 18 * 60));
        assert!(!minute_in_schedule(18 * 60, 8 * 60, 18 * 60));
        assert!(minute_in_schedule(23 * 60 + 30, 23 * 60, 60));
        assert!(minute_in_schedule(30, 23 * 60, 60));
        assert!(!minute_in_schedule(12 * 60, 23 * 60, 60));
        assert!(!minute_in_schedule(30, 60, 60));
    }

    #[test]
    fn schedule_window_rejects_out_of_range_minutes() {
        use super::minute_in_schedule;
        assert!(!minute_in_schedule(1440, 60, 120));
        assert!(!minute_in_schedule(60, 1440, 120));
        assert!(!minute_in_schedule(60, 60, 1440));
    }

    #[test]
    fn notification_wake_key_uses_the_aod_app_default_of_enabled() {
        assert!(notification_trigger_enabled_values(None, None, None));
        assert!(!notification_trigger_enabled_values(
            Some("0"),
            Some("0"),
            Some("0")
        ));
    }

    #[test]
    fn edge_lighting_alone_is_a_valid_aod_notification_trigger() {
        assert!(notification_trigger_enabled_values(
            Some("0"),
            Some("1"),
            None
        ));
    }

    #[test]
    fn new_notifications_alone_is_a_valid_aod_notification_trigger() {
        assert!(notification_trigger_enabled_values(
            Some("1"),
            Some("0"),
            None
        ));
    }

    #[test]
    fn aod_message_switch_is_supported_as_compatibility_trigger() {
        assert!(notification_trigger_enabled_values(
            Some("0"),
            Some("0"),
            Some("1")
        ));
    }

    #[test]
    fn aod_uses_original_fixed_brightness_level() {
        assert_eq!(AOD_BL, 28);
    }

    #[test]
    fn restores_saved_brightness_when_temporary_fod_value_remains() {
        assert!(should_restore_panel_backlight(Some(100), 100, 54));
        assert!(should_restore_panel_backlight(Some(28), 28, 72));
        assert!(should_restore_panel_backlight(Some(0), 0, 65));
    }

    #[test]
    fn does_not_overwrite_a_new_framework_brightness() {
        assert!(!should_restore_panel_backlight(Some(54), 100, 72));
        assert!(!should_restore_panel_backlight(Some(80), 28, 72));
    }

    #[test]
    fn does_not_restore_without_a_saved_baseline_or_active_override() {
        assert!(!should_restore_panel_backlight(Some(100), 100, 0));
        assert!(!should_restore_panel_backlight(
            Some(100),
            NO_PANEL_OVERRIDE,
            72
        ));
    }
}
