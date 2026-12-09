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
static LAST_ALS_COMMIT_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

static CACHED_DT2W_ENABLED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(true);
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
static LAST_PRE_FOD_BL: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

#[cfg_attr(not(target_os = "android"), allow(dead_code))]
static PANEL_GLIDE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[allow(dead_code)]
#[cfg(target_os = "android")]
fn screen_state_is_off() -> bool {
    extern "C" {
        fn __system_property_get(name: *const u8, value: *mut u8) -> i32;
    }
    let mut buf = [0u8; 92];
    let n = unsafe {
        __system_property_get(b"debug.tracing.screen_state\0".as_ptr(), buf.as_mut_ptr())
    };
    n > 0 && String::from_utf8_lossy(&buf[..n as usize]).trim() == "1"
}

#[allow(dead_code)]
#[cfg(not(target_os = "android"))]
fn screen_state_is_off() -> bool {
    false
}

#[cfg_attr(not(target_os = "android"), allow(dead_code))]
fn refresh_dt2w_setting() -> bool {
    if let Some(open_type) = settings_get("oplus_customize_gesture_open_type") {
        if open_type.trim() == "0" {
            CACHED_DT2W_ENABLED.store(false, Ordering::Release);
            return false;
        }
    }
    if let Some(dt) = settings_get("oplus_customize_gesture_double_touch") {
        let v = dt.trim();
        if v == "0" || v == "1" {
            let enabled = v == "1";
            CACHED_DT2W_ENABLED.store(enabled, Ordering::Release);
            return enabled;
        }
    }
    if let Some(dt2w) = settings_get("double_tap_to_wake") {
        let v = dt2w.trim();
        if v == "0" || v == "1" {
            let enabled = v == "1";
            CACHED_DT2W_ENABLED.store(enabled, Ordering::Release);
            return enabled;
        }
    }
    CACHED_DT2W_ENABLED.load(Ordering::Acquire)
}

#[cfg_attr(not(target_os = "android"), allow(dead_code))]
fn is_dt2w_setting_enabled() -> bool {
    CACHED_DT2W_ENABLED.load(Ordering::Acquire)
}

#[cfg(target_os = "android")]
fn sync_doze_bl_prop(panel_bl: u32) {
    // Map panel backlight (38..1550 on 2047 normal scale) -> oplusBrightness (0..8191).
    // Hardware-calibrated against Rodin HWC silky-brightness points (2718->196, 2938->231 => gamma 2.127).
    let norm = ((panel_bl as f32) / 2047.0).clamp(0.01, 1.0);
    let oplus_bl = (norm.powf(1.0 / 2.127) * 8191.0).round().clamp(1.0, 8191.0) as u32;
    let _ = Command::new("/system/bin/setprop")
        .args(["debug.nees.aod.doze_bl", &oplus_bl.to_string()])
        .status();
}

#[cfg(not(target_os = "android"))]
#[allow(dead_code)]
fn sync_doze_bl_prop(_panel_bl: u32) {}

#[cfg(target_os = "android")]
fn is_live_aod_active() -> bool {
    aod_als_oneshot::LIVE_AOD_ACTIVE.load(std::sync::atomic::Ordering::Acquire)
}

#[cfg(not(target_os = "android"))]
fn is_live_aod_active() -> bool {
    false
}

#[cfg(target_os = "android")]
#[cfg(target_os = "android")]
mod aod_als_oneshot {
    use super::{
        current_aod_bl, klog, lux_to_aod_bl, read_backlight, read_power_state, write_panel_raw,
        DYNAMIC_AOD_BL, FP_BL, PANEL_WRITE_GENERATION,
    };
    use std::ffi::{c_char, c_int, c_void};
    use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
    use std::sync::{Condvar, Mutex, OnceLock};
    use std::thread;
    use std::time::{Duration, Instant};

    const CLOCK_BOOTTIME: c_int = 7;
    const CLOCK_BOOTTIME_ALARM: c_int = 9;
    const TFD_CLOEXEC: c_int = 0o2000000;
    const EFD_CLOEXEC: c_int = 0o2000000;
    const EFD_NONBLOCK: c_int = 0o4000;
    const BACKOFF_SECS: [i64; 5] = [10, 25, 60, 150, 300];

    #[repr(C)]
    struct Timespec {
        tv_sec: i64,
        tv_nsec: i64,
    }

    #[repr(C)]
    struct Itimerspec {
        it_interval: Timespec,
        it_value: Timespec,
    }

    #[repr(C)]
    struct PollFd {
        fd: c_int,
        events: i16,
        revents: i16,
    }

    extern "C" {
        fn timerfd_create(clockid: c_int, flags: c_int) -> c_int;
        fn timerfd_settime(
            fd: c_int,
            flags: c_int,
            new_value: *const Itimerspec,
            old_value: *mut Itimerspec,
        ) -> c_int;
        fn eventfd(initval: u32, flags: c_int) -> c_int;
        fn poll(fds: *mut PollFd, nfds: usize, timeout: c_int) -> c_int;
        fn read(fd: c_int, buf: *mut c_void, count: usize) -> isize;
        fn write(fd: c_int, buf: *const c_void, count: usize) -> isize;
    }

    static WAKE_EVENTFD: AtomicI32 = AtomicI32::new(-1);
    static RESET_TIMER: AtomicBool = AtomicBool::new(false);

    pub fn notify_state_change() {
        let efd = WAKE_EVENTFD.load(Ordering::Acquire);
        if efd >= 0 {
            let one: u64 = 1;
            unsafe {
                let _ = write(efd, &one as *const u64 as *const c_void, 8);
            }
        }
    }

    pub fn reset_backoff_timer() {
        let _ = ensure_started();
        RESET_TIMER.store(true, Ordering::Release);
        notify_state_change();
    }

    fn arm_timer(tfd: c_int, secs: i64) {
        if tfd < 0 {
            return;
        }
        let spec = Itimerspec {
            it_interval: Timespec {
                tv_sec: 0,
                tv_nsec: 0,
            },
            it_value: Timespec {
                tv_sec: secs.max(0),
                tv_nsec: 0,
            },
        };
        unsafe {
            let _ = timerfd_settime(tfd, 0, &spec, std::ptr::null_mut());
        }
    }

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
    pub(crate) static LIVE_AOD_ACTIVE: AtomicBool = AtomicBool::new(false);

    unsafe fn load_sym<T>(lib: *mut c_void, name: &'static [u8]) -> Option<T> {
        let ptr = dlsym(lib, name.as_ptr() as *const c_char);
        if ptr.is_null() {
            None
        } else {
            Some(std::mem::transmute_copy(&ptr))
        }
    }

    pub(crate) fn smooth_adjust_live_doze(new_bl: u32) -> bool {
        let _glide_guard = crate::PANEL_GLIDE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if !LIVE_AOD_ACTIVE.load(Ordering::Acquire)
            || crate::read_screen_state() == "2"
            || !read_power_state().permits_panel_override()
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

            let efd = eventfd(0, EFD_CLOEXEC | EFD_NONBLOCK);
            WAKE_EVENTFD.store(efd, Ordering::Release);
            let mut tfd = timerfd_create(CLOCK_BOOTTIME_ALARM, TFD_CLOEXEC);
            let mut alarm_mode = "CLOCK_BOOTTIME_ALARM";
            if tfd < 0 {
                let err = std::io::Error::last_os_error();
                tfd = timerfd_create(CLOCK_BOOTTIME, TFD_CLOEXEC);
                alarm_mode = "CLOCK_BOOTTIME";
                klog(&format!(
                    "AOD_ALS_ONESHOT: CLOCK_BOOTTIME_ALARM unavailable ({err}), fell back to CLOCK_BOOTTIME"
                ));
            }
            klog(&format!(
                "AOD_ALS_ONESHOT: adaptive backoff timer ready ({alarm_mode}, schedule={BACKOFF_SECS:?}s)"
            ));

            let mut last_seq = 0u64;
            let mut last_done: Option<Instant> = None;
            let mut backoff_idx: usize = 0;
            let mut timer_armed = false;

            loop {
                let periodic_due: bool;
                loop {
                    let cur_seq = *sig.req.lock().unwrap_or_else(|e| e.into_inner());
                    if cur_seq != last_seq {
                        last_seq = cur_seq;
                        backoff_idx = 0;
                        RESET_TIMER.store(false, Ordering::Release);
                        periodic_due = false;
                        break;
                    }
                    let aod_live = LIVE_AOD_ACTIVE.load(Ordering::Acquire);
                    if !aod_live {
                        backoff_idx = 0;
                        RESET_TIMER.store(false, Ordering::Release);
                        if timer_armed {
                            arm_timer(tfd, 0);
                            timer_armed = false;
                        }
                    } else if RESET_TIMER.swap(false, Ordering::AcqRel) || !timer_armed {
                        backoff_idx = 0;
                        arm_timer(tfd, BACKOFF_SECS[0]);
                        timer_armed = true;
                    }
                    let mut pfds = [
                        PollFd {
                            fd: efd,
                            events: 0x0001,
                            revents: 0,
                        },
                        PollFd {
                            fd: if aod_live { tfd } else { -1 },
                            events: 0x0001,
                            revents: 0,
                        },
                    ];
                    let pr = poll(pfds.as_mut_ptr(), 2, -1);
                    if pr <= 0 {
                        continue;
                    }
                    if (pfds[0].revents & 0x0001) != 0 {
                        let mut drain: u64 = 0;
                        let _ = read(efd, &mut drain as *mut u64 as *mut c_void, 8);
                    }
                    if (pfds[1].revents & 0x0001) != 0 {
                        timer_armed = false;
                        if LIVE_AOD_ACTIVE.load(Ordering::Acquire) {
                            periodic_due = true;
                            break;
                        } else {
                            let mut exp: u64 = 0;
                            let _ = read(tfd, &mut exp as *mut u64 as *mut c_void, 8);
                        }
                    }
                }

                if !LIVE_AOD_ACTIVE.load(Ordering::Acquire) && periodic_due {
                    arm_timer(tfd, 0);
                    timer_armed = false;
                    sig.in_flight.store(false, Ordering::Release);
                    continue;
                }

                let mut can_override = LIVE_AOD_ACTIVE.load(Ordering::Acquire)
                    && read_power_state().permits_panel_override();
                if !can_override && !periodic_due && LIVE_AOD_ACTIVE.load(Ordering::Acquire) {
                    std::thread::sleep(Duration::from_millis(180));
                    can_override = LIVE_AOD_ACTIVE.load(Ordering::Acquire)
                        && read_power_state().permits_panel_override();
                }
                if !can_override {
                    if periodic_due {
                        let mut exp: u64 = 0;
                        let _ = read(tfd, &mut exp as *mut u64 as *mut c_void, 8);
                    }
                    if !LIVE_AOD_ACTIVE.load(Ordering::Acquire) {
                        arm_timer(tfd, 0);
                        timer_armed = false;
                    } else {
                        backoff_idx = 0;
                        arm_timer(tfd, BACKOFF_SECS[0]);
                        timer_armed = true;
                    }
                    sig.in_flight.store(false, Ordering::Release);
                    continue;
                }

                if crate::fod_panel_busy() {
                    if periodic_due {
                        let mut exp: u64 = 0;
                        let _ = read(tfd, &mut exp as *mut u64 as *mut c_void, 8);
                    }
                    if LIVE_AOD_ACTIVE.load(Ordering::Acquire) {
                        backoff_idx = 0;
                        arm_timer(tfd, BACKOFF_SECS[0]);
                        timer_armed = true;
                    }
                    sig.in_flight.store(false, Ordering::Release);
                    continue;
                }

                if !periodic_due {
                    if let Some(prev) = last_done {
                        if prev.elapsed() < Duration::from_millis(1000) {
                            if LIVE_AOD_ACTIVE.load(Ordering::Acquire) {
                                backoff_idx = 0;
                                arm_timer(tfd, BACKOFF_SECS[0]);
                                timer_armed = true;
                            }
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

                let deadline = Instant::now() + Duration::from_millis(450);
                let mut samples: [f32; 3] = [0.0; 3];
                let mut sample_count: usize = 0;
                let mut settle_deadline: Option<Instant> = None;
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
                    if let Some(sd) = settle_deadline {
                        if Instant::now() >= sd {
                            break;
                        }
                    }
                    let limit = match settle_deadline {
                        Some(sd) if sd < deadline => sd,
                        _ => deadline,
                    };
                    let rem = limit
                        .saturating_duration_since(Instant::now())
                        .as_millis()
                        .min(90) as i32;
                    let _ = looper_poll(
                        rem.max(10),
                        std::ptr::null_mut(),
                        std::ptr::null_mut(),
                        std::ptr::null_mut(),
                    );
                    while get_ev(queue, &mut ev as *mut ASensorEvent, 1) > 0 {
                        if (ev.sensor_type == chosen_type || ev.sensor_type == SENSOR_TYPE_LIGHT)
                            && ev.data[0].is_finite()
                        {
                            let v = ev.data[0].max(0.0);
                            if sample_count < samples.len() {
                                samples[sample_count] = v;
                                sample_count += 1;
                                if sample_count == 1 {
                                    settle_deadline =
                                        Some(Instant::now() + Duration::from_millis(200));
                                }
                            }
                            if sample_count >= 3 {
                                break;
                            }
                        }
                    }
                    if sample_count >= 3 {
                        break;
                    }
                }
                let got_lux: Option<f32> = match sample_count {
                    0 => None,
                    1 => Some(samples[0]),
                    2 => Some(samples[1]),
                    _ => {
                        let mut s3 = [samples[0], samples[1], samples[2]];
                        s3.sort_by(|a, b| a.total_cmp(b));
                        Some(s3[1])
                    }
                };

                let _ = disable_s(queue, sensor);
                last_done = Some(Instant::now());

                if let Some(lux) = got_lux {
                    let max_bl = if crate::is_full_screen_aod_enabled() {
                        1150
                    } else {
                        1550
                    };
                    let new_bl = lux_to_aod_bl(lux).clamp(38, max_bl);
                    let prev_target = DYNAMIC_AOD_BL.load(Ordering::Acquire).clamp(38, max_bl);
                    let panel_cur = read_backlight()
                        .filter(|&v| v > 0 && v != FP_BL)
                        .unwrap_or(prev_target);
                    let diff_panel = (new_bl as i32 - panel_cur as i32).abs() as u32;
                    let threshold = ((panel_cur as f32) * 0.14).round().max(12.0) as u32;
                    let changed = !periodic_due || diff_panel >= threshold;

                    if changed {
                        DYNAMIC_AOD_BL.store(new_bl, Ordering::Release);
                        crate::LAST_PRE_FOD_BL.store(new_bl.clamp(38, 1550), Ordering::Release);
                        crate::sync_doze_bl_prop(new_bl);
                        crate::LAST_ALS_COMMIT_MS.store(crate::monotonic_ms(), Ordering::Release);
                        backoff_idx = 0;
                        klog(&format!(
                            "AOD_ALS_ONESHOT: lux={lux:.1} -> target_bl={new_bl} (panel={panel_cur}, periodic={periodic_due}, next={}s)",
                            BACKOFF_SECS[backoff_idx]
                        ));
                        if !crate::fod_panel_busy() {
                            let now_ms = crate::monotonic_ms();
                            let doze_enter = crate::DOZE_ENTER_MS.load(Ordering::Acquire);
                            let doze_trig = crate::LAST_DOZE_TRIGGER_MS.load(Ordering::Acquire);
                            let fod_rel = crate::FOD_RELEASE_MS.load(Ordering::Acquire);
                            let recent_fod = fod_rel != 0 && now_ms.saturating_sub(fod_rel) < 2000;
                            let fs_settling = !recent_fod
                                && crate::is_full_screen_aod_enabled()
                                && doze_enter != 0
                                && now_ms.saturating_sub(doze_enter) < 1500;
                            let seamless_fade = !recent_fod
                                && !crate::is_full_screen_aod_enabled()
                                && doze_trig != 0
                                && now_ms.saturating_sub(doze_trig) < 380;
                            if fs_settling || seamless_fade {
                                let wait_ms = if fs_settling {
                                    1550u64.saturating_sub(now_ms.saturating_sub(doze_enter))
                                } else {
                                    400u64.saturating_sub(now_ms.saturating_sub(doze_trig))
                                };
                                std::thread::spawn(move || {
                                    std::thread::sleep(Duration::from_millis(wait_ms));
                                    if LIVE_AOD_ACTIVE.load(Ordering::Acquire)
                                        && !crate::fod_panel_busy()
                                    {
                                        let _ = smooth_adjust_live_doze(current_aod_bl());
                                    }
                                });
                            } else {
                                let _ = smooth_adjust_live_doze(current_aod_bl());
                            }
                        }
                    } else if periodic_due {
                        crate::LAST_ALS_COMMIT_MS.store(crate::monotonic_ms(), Ordering::Release);
                        backoff_idx = (backoff_idx + 1).min(BACKOFF_SECS.len() - 1);
                        klog(&format!(
                            "AOD_ALS_ONESHOT: steady lux={lux:.1} (panel={panel_cur}, next={}s)",
                            BACKOFF_SECS[backoff_idx]
                        ));
                    }
                } else {
                    klog("AOD_ALS_ONESHOT: timeout waiting for 1-shot lux sample");
                }
                // Drain alarm expiration ONLY after ALS read + smooth glide finish, then re-arm
                if periodic_due {
                    let mut exp: u64 = 0;
                    let _ = read(tfd, &mut exp as *mut u64 as *mut c_void, 8);
                }
                if LIVE_AOD_ACTIVE.load(Ordering::Acquire) {
                    arm_timer(tfd, BACKOFF_SECS[backoff_idx]);
                    timer_armed = true;
                } else {
                    arm_timer(tfd, 0);
                    timer_armed = false;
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
        notify_state_change();
    }

    pub fn set_live_aod(active: bool) {
        let sig = ensure_started();
        let prev = LIVE_AOD_ACTIVE.swap(active, Ordering::AcqRel);
        if active && !prev {
            sig.cv.notify_one();
        }
    }
}

fn read_screen_state() -> String {
    #[cfg(target_os = "android")]
    {
        direct_als::current_screen_state()
    }
    #[cfg(not(target_os = "android"))]
    {
        String::new()
    }
}

fn trigger_aod_als_oneshot() {
    #[cfg(target_os = "android")]
    aod_als_oneshot::trigger();
}

#[allow(unused_variables)]
fn set_live_aod_active(active: bool) {
    #[cfg(target_os = "android")]
    direct_als::notify_aod_state(active);
    #[cfg(target_os = "android")]
    aod_als_oneshot::set_live_aod(active);

    #[cfg(target_os = "android")]
    if active {
        aod_als_oneshot::reset_backoff_timer();
    } else {
        aod_als_oneshot::notify_state_change();
    }
}

fn current_aod_bl() -> u32 {
    let max_bl = if is_full_screen_aod_enabled() {
        1150
    } else {
        1550
    };
    DYNAMIC_AOD_BL.load(Ordering::Acquire).clamp(38, max_bl)
}

fn lux_to_aod_bl(lux: f32) -> u32 {
    let bl = if lux <= 2.0 {
        38.0
    } else if lux <= 15.0 {
        38.0 + (lux - 2.0) * (37.0 / 13.0)
    } else if lux <= 80.0 {
        75.0 + (lux - 15.0) * (90.0 / 65.0)
    } else if lux <= 350.0 {
        165.0 + (lux - 80.0) * (145.0 / 270.0)
    } else if lux <= 1500.0 {
        310.0 + (lux - 350.0) * (230.0 / 1150.0)
    } else if lux <= 8000.0 {
        540.0 + (lux - 1500.0) * (380.0 / 6500.0)
    } else if lux <= 30000.0 {
        920.0 + (lux - 8000.0) * (380.0 / 22000.0)
    } else {
        1300.0 + ((lux - 30000.0).min(20000.0)) * (250.0 / 20000.0)
    };
    (bl.round() as u32).clamp(38, 1550)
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
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
static DOZE_ENTER_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static FOD_TOUCH_ACTIVE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static FOD_RELEASE_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
static FOD_PRESS_START_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
static FOD_MODE2_HOLD_ACTIVE: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
static FOD_MODE2_HOLD_START_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
static FOD_AUTH_UNLOCKED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
static FOD_GUARD_WROTE_IN_MODE2: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
static PANORAMIC_NATIVE_BL: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
enum FodBlAction {
    None,
    HoldDip(u32),
    ClampSpike(u32),
    SmoothSettle(u32),
}

#[cfg_attr(not(target_os = "android"), allow(dead_code))]
fn evaluate_fod_bl_action(
    cur: u32,
    target: u32,
    in_mode2: bool,
    finger_down: bool,
    auth_unlocked: bool,
    since_press_ms: u64,
    post_lift_elapsed_ms: u64,
) -> FodBlAction {
    if auth_unlocked || target < 38 {
        return FodBlAction::None;
    }

    // Classic AOD / panel dip protection (e.g. HWC writes backlight=8 or 0 on mode:1->mode:2
    // or mode:2->mode:1). Threshold 12 avoids chasing tiny HWC rounding differences while
    // catching every real dip; safe during FOD capture because real unlock raises brightness.
    if cur == 0 || (cur < target && (target - cur) >= 12) {
        return FodBlAction::HoldDip(target);
    }

    // Seamless / cached-DOZE HWC spike protection (e.g. HWC replaying the initial DOZE
    // brightness or OplusWorkShopAODLightController 91 -> backlight=231 after ALS lowered AOD).
    if cur > target && (cur - target) >= 15 {
        if in_mode2 {
            // Clamp any cached DOZE HWC level (<= 400) back to the current on-screen AOD target
            // while the finger is down and before unlock can complete.
            if finger_down && since_press_ms <= 150 && cur <= 400 {
                return FodBlAction::ClampSpike(target);
            }
        } else {
            // Back in DOZE (screen_state 3/4): immediately clamp fast post-FOD spikes (e.g. 231),
            // or smoothly glide down if settled later.
            if finger_down || post_lift_elapsed_ms < 80 {
                return FodBlAction::ClampSpike(target);
            }
            return FodBlAction::SmoothSettle(target);
        }
    }

    FodBlAction::None
}

#[cfg_attr(not(target_os = "android"), allow(dead_code))]
fn fod_hold_target_bl() -> u32 {
    // Prefer the steady pre-FOD panel level latched before the user's hand approached
    // the sensor, preventing hand-shadow ALS dips from shifting brightness mid-touch.
    let saved = LAST_PRE_FOD_BL.load(Ordering::Acquire);
    if saved >= 38 {
        saved.clamp(38, 1550)
    } else {
        current_aod_bl()
    }
}

#[cfg_attr(not(target_os = "android"), allow(dead_code))]
fn is_fod_press_sysfs_down() -> bool {
    std::fs::read_to_string("/sys/class/touch/touch_dev/fod_press_status")
        .map(|v| {
            let t = v.trim();
            !t.is_empty() && t != "0"
        })
        .unwrap_or(false)
}

#[cfg(target_os = "android")]
extern "C" {
    fn nees_sysui_injector_run() -> i32;
}

static WALLPAPER_AOD_ACTIVE: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

fn refresh_wallpaper_aod_flag() -> bool {
    let show_wp = settings_get("Setting_Aod_ShowWallpaper")
        .map(|v| v == "1")
        .unwrap_or(false);
    let pano = settings_get("panoramic_aod_enable")
        .map(|v| v == "1")
        .unwrap_or(false);
    let enabled = show_wp || pano;
    WALLPAPER_AOD_ACTIVE.store(enabled, Ordering::Release);
    enabled
}

#[cfg(target_os = "android")]
mod direct_als {
    use std::ffi::{c_char, c_int, c_void};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Condvar, Mutex, OnceLock};
    use std::thread;
    use std::time::Duration;

    const RTLD_NOW: c_int = 2;
    const ALOOPER_PREPARE_ALLOW_NON_CALLBACKS: c_int = 1;
    const ASENSOR_TYPE_LIGHT: c_int = 5;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct ASensorEventRaw {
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
        fn dlopen(filename: *const c_char, flag: c_int) -> *mut c_void;
        fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
    }

    type FnLooperPrepare = unsafe extern "C" fn(c_int) -> *mut c_void;
    type FnLooperPollOnce =
        unsafe extern "C" fn(c_int, *mut c_int, *mut c_int, *mut *mut c_void) -> c_int;
    type FnLooperWake = unsafe extern "C" fn(*mut c_void);
    type FnMgrGetInstance = unsafe extern "C" fn() -> *mut c_void;
    type FnMgrGetDefaultSensor = unsafe extern "C" fn(*mut c_void, c_int) -> *const c_void;
    type FnMgrCreateQueue = unsafe extern "C" fn(
        *mut c_void,
        *mut c_void,
        c_int,
        *const c_void,
        *mut c_void,
    ) -> *mut c_void;
    type FnQueueEnable = unsafe extern "C" fn(*mut c_void, *const c_void) -> c_int;
    type FnQueueDisable = unsafe extern "C" fn(*mut c_void, *const c_void) -> c_int;
    type FnQueueSetRate = unsafe extern "C" fn(*mut c_void, *const c_void, i32) -> c_int;
    type FnQueueGetEvents = unsafe extern "C" fn(*mut c_void, *mut ASensorEventRaw, usize) -> isize;

    static AOD_SIGNAL: OnceLock<(Mutex<bool>, Condvar)> = OnceLock::new();
    static ALS_LOOPER_PTR: AtomicUsize = AtomicUsize::new(0);
    static ALS_WAKE_FN: AtomicUsize = AtomicUsize::new(0);

    fn aod_signal() -> &'static (Mutex<bool>, Condvar) {
        AOD_SIGNAL.get_or_init(|| (Mutex::new(false), Condvar::new()))
    }

    pub fn notify_aod_state(active: bool) {
        let (lock, cv) = aod_signal();
        if let Ok(mut g) = lock.lock() {
            *g = active;
            cv.notify_all();
        }
        let looper = ALS_LOOPER_PTR.load(Ordering::Acquire) as *mut c_void;
        let wake_fn = ALS_WAKE_FN.load(Ordering::Acquire);
        if !looper.is_null() && wake_fn != 0 {
            unsafe {
                let f: FnLooperWake = std::mem::transmute(wake_fn);
                f(looper);
            }
        }
    }

    pub fn wake_fod_bl_guard() {
        let (lock, cv) = aod_signal();
        let _g = lock.lock();
        cv.notify_all();
    }

    fn wait_until_aod_active() {
        let (lock, cv) = aod_signal();
        if let Ok(mut g) = lock.lock() {
            while !*g
                && !crate::aod_als_oneshot::LIVE_AOD_ACTIVE.load(Ordering::Acquire)
                && !crate::FOD_MODE2_HOLD_ACTIVE.load(Ordering::Acquire)
            {
                g = match cv.wait(g) {
                    Ok(v) => v,
                    Err(e) => e.into_inner(),
                };
            }
        }
    }

    fn smooth_apply_aod_bl(target: u32) {
        if crate::is_full_screen_aod_enabled()
            || crate::fod_panel_busy()
            || !crate::aod_als_oneshot::LIVE_AOD_ACTIVE.load(Ordering::Acquire)
            || !crate::read_power_state().permits_panel_override()
        {
            return;
        }
        let mut cur = crate::read_backlight().unwrap_or(0);
        if cur == 0 {
            for _ in 0..4 {
                thread::sleep(Duration::from_millis(90));
                if !crate::aod_als_oneshot::LIVE_AOD_ACTIVE.load(Ordering::Acquire)
                    || crate::fod_panel_busy()
                    || crate::is_full_screen_aod_enabled()
                {
                    return;
                }
                cur = crate::read_backlight().unwrap_or(0);
                if cur > 0 {
                    break;
                }
            }
        }
        if cur == 0 || (cur as i32 - target as i32).abs() < 6 {
            return;
        }
        let _glide_guard = crate::PANEL_GLIDE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let ticket = crate::PANEL_WRITE_GENERATION.load(Ordering::Acquire);
        let steps = 12u32;
        let mut prev = cur;
        for i in 1..=steps {
            if crate::PANEL_WRITE_GENERATION.load(Ordering::Acquire) != ticket
                || !crate::aod_als_oneshot::LIVE_AOD_ACTIVE.load(Ordering::Acquire)
                || crate::fod_panel_busy()
                || crate::is_full_screen_aod_enabled()
            {
                return;
            }
            let t = (i as f32) / (steps as f32);
            let ease = t * t * (3.0 - 2.0 * t);
            let val = ((cur as f32) + ((target as f32) - (cur as f32)) * ease)
                .round()
                .max(1.0) as u32;
            if val != prev {
                if !crate::write_panel_raw(val) {
                    return;
                }
                prev = val;
            }
            if i < steps {
                thread::sleep(Duration::from_millis(20));
            }
        }
    }

    pub(crate) fn current_screen_state() -> String {
        extern "C" {
            fn __system_property_get(name: *const u8, value: *mut u8) -> i32;
        }
        let mut buf = [0u8; 92];
        let n = unsafe {
            __system_property_get(b"debug.tracing.screen_state\0".as_ptr(), buf.as_mut_ptr())
        };
        if n > 0 {
            String::from_utf8_lossy(&buf[..n as usize])
                .trim()
                .to_string()
        } else {
            String::new()
        }
    }

    fn run_fod_bl_guard() {
        let mut was_busy = false;
        let mut aod_entry_checked = false;
        let mut zero_streak: u8 = 0;
        let mut last_down_logged: Option<(u32, bool)> = None;
        loop {
            let live_aod_now = crate::aod_als_oneshot::LIVE_AOD_ACTIVE.load(Ordering::Acquire);
            let mut mode2_hold = crate::FOD_MODE2_HOLD_ACTIVE.load(Ordering::Acquire);
            if mode2_hold && crate::FOD_AUTH_UNLOCKED.load(Ordering::Acquire) {
                crate::FOD_MODE2_HOLD_ACTIVE.store(false, Ordering::Release);
                mode2_hold = false;
            }
            if !live_aod_now && !mode2_hold {
                was_busy = false;
                aod_entry_checked = false;
                zero_streak = 0;
                last_down_logged = None;
                wait_until_aod_active();
                continue;
            }
            if live_aod_now && !aod_entry_checked {
                aod_entry_checked = true;
                let _ = crate::refresh_wallpaper_aod_flag();
                let _ = crate::refresh_dt2w_setting();
                let _ = crate::is_all_day_aod();
                let rel = crate::FOD_RELEASE_MS.load(Ordering::Acquire);
                if rel != 0 && crate::monotonic_ms().saturating_sub(rel) < 1500 {
                    was_busy = true;
                }
            }
            let _ = crate::is_full_screen_aod_enabled();
            let now_ms = crate::monotonic_ms();
            let raw_down = crate::is_fod_press_sysfs_down();
            let busy = raw_down || crate::FOD_TOUCH_ACTIVE.load(Ordering::Acquire);
            let st_now = current_screen_state();

            if mode2_hold {
                let hold_start = crate::FOD_MODE2_HOLD_START_MS.load(Ordering::Acquire);
                let rel = crate::FOD_RELEASE_MS.load(Ordering::Acquire);
                let timed_out_down =
                    st_now == "2" && hold_start != 0 && now_ms.saturating_sub(hold_start) > 2000;
                let timed_out_after_lift =
                    st_now == "2" && !busy && rel != 0 && now_ms.saturating_sub(rel) > 400;
                if st_now == "1"
                    || crate::FOD_AUTH_UNLOCKED.load(Ordering::Acquire)
                    || timed_out_down
                    || timed_out_after_lift
                {
                    crate::FOD_MODE2_HOLD_ACTIVE.store(false, Ordering::Release);
                    mode2_hold = false;
                }
            }

            if busy {
                if !was_busy {
                    let prev_start = crate::FOD_PRESS_START_MS.load(Ordering::Acquire);
                    if prev_start == 0 || now_ms.saturating_sub(prev_start) > 1500 {
                        crate::FOD_PRESS_START_MS.store(now_ms, Ordering::Release);
                    }
                    crate::FOD_GUARD_WROTE_IN_MODE2.store(false, Ordering::Release);
                    last_down_logged = None;
                }
                crate::FOD_RELEASE_MS.store(now_ms, Ordering::Release);
                zero_streak = 0;

                // Active FOD-down hold: counter Classic AOD dip (8) and Seamless AOD spike (231)
                // during mode:1->mode:2 without blocking on fod_panel_busy() or spamming writes.
                let unlocked = crate::FOD_AUTH_UNLOCKED.load(Ordering::Acquire);
                if !unlocked && st_now != "1" && (live_aod_now || mode2_hold) {
                    let target = crate::fod_hold_target_bl();
                    let in_mode2 = st_now == "2";
                    let press_start = crate::FOD_PRESS_START_MS.load(Ordering::Acquire);
                    let since_press_ms = if press_start != 0 {
                        now_ms.saturating_sub(press_start)
                    } else {
                        0
                    };
                    if let Some(cur) = crate::read_backlight() {
                        match crate::evaluate_fod_bl_action(
                            cur,
                            target,
                            in_mode2,
                            true,
                            unlocked,
                            since_press_ms,
                            0,
                        ) {
                            crate::FodBlAction::HoldDip(t) => {
                                if crate::write_panel_fod_guard(t) {
                                    if in_mode2 {
                                        crate::FOD_GUARD_WROTE_IN_MODE2
                                            .store(true, Ordering::Release);
                                    }
                                    if last_down_logged != Some((cur, in_mode2)) {
                                        crate::klog(&format!(
                                            "FOD_BL_GUARD: held FOD-down dip {cur}->{t} (+{since_press_ms}ms, st={st_now})"
                                        ));
                                        last_down_logged = Some((cur, in_mode2));
                                    }
                                }
                            }
                            crate::FodBlAction::ClampSpike(t) => {
                                if crate::write_panel_fod_guard(t) {
                                    if in_mode2 {
                                        crate::FOD_GUARD_WROTE_IN_MODE2
                                            .store(true, Ordering::Release);
                                    }
                                    if last_down_logged != Some((cur, in_mode2)) {
                                        crate::klog(&format!(
                                            "FOD_BL_GUARD: clamped FOD-down spike {cur}->{t} (+{since_press_ms}ms, st={st_now})"
                                        ));
                                        last_down_logged = Some((cur, in_mode2));
                                    }
                                }
                            }
                            crate::FodBlAction::SmoothSettle(_) | crate::FodBlAction::None => {}
                        }
                    }
                }
            } else if was_busy || mode2_hold {
                // Immediate post-SOFOD restore (no 120ms fod_panel_busy dead-zone)
                last_down_logged = None;
                let desired = crate::fod_hold_target_bl();
                let mut elapsed_ms: u64 = 0;
                let mut stable_hits: u8 = 0;
                let mut last_logged_cur: Option<u32> = None;
                for delay_ms in [
                    0u64, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 10, 10, 10, 10, 20, 30, 50, 80, 120,
                    180,
                ] {
                    if delay_ms > 0 {
                        thread::sleep(Duration::from_millis(delay_ms));
                        elapsed_ms += delay_ms;
                    }
                    let still_down = crate::is_fod_press_sysfs_down()
                        || crate::FOD_TOUCH_ACTIVE.load(Ordering::Acquire);
                    let unlocked = crate::FOD_AUTH_UNLOCKED.load(Ordering::Acquire);
                    let st = current_screen_state();
                    if unlocked || still_down || st == "1" {
                        if unlocked || st == "1" {
                            crate::FOD_MODE2_HOLD_ACTIVE.store(false, Ordering::Release);
                        }
                        break;
                    }
                    let in_mode2 = st == "2";
                    if in_mode2 {
                        let rel = crate::FOD_RELEASE_MS.load(Ordering::Acquire);
                        let within_grace =
                            rel != 0 && crate::monotonic_ms().saturating_sub(rel) <= 400;
                        if !crate::FOD_MODE2_HOLD_ACTIVE.load(Ordering::Acquire) || !within_grace {
                            crate::FOD_MODE2_HOLD_ACTIVE.store(false, Ordering::Release);
                            break;
                        }
                    } else if !crate::aod_als_oneshot::LIVE_AOD_ACTIVE.load(Ordering::Acquire)
                        && !crate::FOD_MODE2_HOLD_ACTIVE.load(Ordering::Acquire)
                    {
                        break;
                    }

                    let target = crate::fod_hold_target_bl().max(desired.min(38));
                    let press_start = crate::FOD_PRESS_START_MS.load(Ordering::Acquire);
                    let since_press_ms = if press_start != 0 {
                        crate::monotonic_ms().saturating_sub(press_start)
                    } else {
                        elapsed_ms
                    };
                    if let Some(cur) = crate::read_backlight() {
                        match crate::evaluate_fod_bl_action(
                            cur,
                            target,
                            in_mode2,
                            false,
                            unlocked,
                            since_press_ms,
                            elapsed_ms,
                        ) {
                            crate::FodBlAction::HoldDip(t) => {
                                stable_hits = 0;
                                if crate::write_panel_fod_guard(t) {
                                    if in_mode2 {
                                        crate::FOD_GUARD_WROTE_IN_MODE2
                                            .store(true, Ordering::Release);
                                    }
                                    if last_logged_cur != Some(cur) {
                                        crate::klog(&format!(
                                            "FOD_BL_GUARD: restored post-FOD dip {cur}->{t} (+{elapsed_ms}ms, st={st})"
                                        ));
                                        last_logged_cur = Some(cur);
                                    }
                                }
                            }
                            crate::FodBlAction::ClampSpike(t) => {
                                stable_hits = 0;
                                if crate::write_panel_fod_guard(t) {
                                    if in_mode2 {
                                        crate::FOD_GUARD_WROTE_IN_MODE2
                                            .store(true, Ordering::Release);
                                    }
                                    if last_logged_cur != Some(cur) {
                                        crate::klog(&format!(
                                            "FOD_BL_GUARD: clamped post-FOD spike {cur}->{t} (+{elapsed_ms}ms, st={st})"
                                        ));
                                        last_logged_cur = Some(cur);
                                    }
                                }
                            }
                            crate::FodBlAction::SmoothSettle(t) => {
                                stable_hits = 0;
                                if crate::fod_panel_busy() {
                                    if crate::write_panel_fod_guard(t)
                                        && last_logged_cur != Some(cur)
                                    {
                                        crate::klog(&format!(
                                            "FOD_BL_GUARD: clamped post-FOD {cur}->{t} (+{elapsed_ms}ms, st={st})"
                                        ));
                                        last_logged_cur = Some(cur);
                                    }
                                } else {
                                    smooth_apply_aod_bl(t);
                                    if last_logged_cur != Some(cur) {
                                        crate::klog(&format!(
                                            "FOD_BL_GUARD: settled post-FOD {cur}->{t} (+{elapsed_ms}ms, st={st})"
                                        ));
                                        last_logged_cur = Some(cur);
                                    }
                                }
                            }
                            crate::FodBlAction::None => {
                                if !in_mode2 && cur != crate::FP_BL {
                                    stable_hits = stable_hits.saturating_add(1);
                                    if elapsed_ms >= 350 && stable_hits >= 3 {
                                        crate::FOD_MODE2_HOLD_ACTIVE
                                            .store(false, Ordering::Release);
                                        break;
                                    }
                                }
                            }
                        }
                    }
                }
                let st_after = current_screen_state();
                if st_after != "2" {
                    crate::FOD_MODE2_HOLD_ACTIVE.store(false, Ordering::Release);
                }
                zero_streak = 0;
            } else {
                if let Some(cur) = crate::read_backlight() {
                    let st = st_now;
                    if cur == 0 && (st == "3" || st == "4") {
                        zero_streak = zero_streak.saturating_add(1);
                        let enter_ms = crate::DOZE_ENTER_MS.load(Ordering::Acquire);
                        let settled =
                            enter_ms == 0 || crate::monotonic_ms().saturating_sub(enter_ms) >= 550;
                        if settled
                            && zero_streak >= 3
                            && crate::read_power_state().permits_panel_override()
                        {
                            let target = crate::current_aod_bl();
                            if crate::write_panel_raw(target) {
                                crate::klog(&format!(
                                    "AOD_BLACK_RESCUE: confirmed stuck-0 restored 0->{target}"
                                ));
                            }
                            zero_streak = 0;
                            thread::sleep(Duration::from_millis(600));
                        }
                    } else {
                        zero_streak = 0;
                        if cur >= 38
                            && (st == "3" || st == "4")
                            && crate::PANEL_GLIDE_LOCK.try_lock().is_ok()
                        {
                            let clamped = cur.clamp(38, 1550);
                            let prev = crate::LAST_PRE_FOD_BL.swap(clamped, Ordering::AcqRel);
                            if prev != clamped {
                                crate::sync_doze_bl_prop(clamped);
                            }
                        }
                    }
                }
            }
            // Catch missed ultra-short SOFOD taps (<65ms) or late DPC drops to level 19 while settled in DOZE
            static IDLE_DIP_STREAK: std::sync::atomic::AtomicU8 =
                std::sync::atomic::AtomicU8::new(0);
            let live_aod = crate::aod_als_oneshot::LIVE_AOD_ACTIVE.load(Ordering::Acquire);
            let hold_still_active = crate::FOD_MODE2_HOLD_ACTIVE.load(Ordering::Acquire);
            if !busy
                && !was_busy
                && !hold_still_active
                && live_aod
                && current_screen_state() != "2"
                && crate::read_power_state().permits_panel_override()
            {
                let enter_ms = crate::DOZE_ENTER_MS.load(Ordering::Acquire);
                let settled =
                    enter_ms == 0 || crate::monotonic_ms().saturating_sub(enter_ms) >= 2200;
                if settled {
                    if crate::PANEL_GLIDE_LOCK.try_lock().is_ok() {
                        let target = crate::current_aod_bl();
                        if let Some(cur) = crate::read_backlight() {
                            if cur > 0 && cur <= 25 && target >= 45 {
                                let streak = IDLE_DIP_STREAK.fetch_add(1, Ordering::AcqRel) + 1;
                                if streak >= 3 {
                                    IDLE_DIP_STREAK.store(0, Ordering::Release);
                                    if crate::aod_als_oneshot::smooth_adjust_live_doze(target) {
                                        crate::klog(&format!(
                                            "FOD_BL_GUARD: smoothly restored missed-tap dip {cur}->{target}"
                                        ));
                                    }
                                }
                            } else {
                                IDLE_DIP_STREAK.store(0, Ordering::Release);
                            }
                        }
                    }
                }
            } else {
                IDLE_DIP_STREAK.store(0, Ordering::Release);
            }

            was_busy = busy;
            thread::sleep(Duration::from_millis(if busy || hold_still_active {
                4
            } else if live_aod {
                35
            } else {
                120
            }));
        }
    }

    fn wake_display_dt2w() {
        // Fast path: inject native EV_KEY KEY_WAKEUP (143) via /dev/uinput (<5ms)
        #[repr(C)]
        struct UinputUserDev {
            name: [u8; 80],
            bustype: u16,
            vendor: u16,
            product: u16,
            version: u16,
            ff_effects_max: u32,
            absmax: [i32; 64],
            absmin: [i32; 64],
            absfuzz: [i32; 64],
            absflat: [i32; 64],
        }
        #[repr(C)]
        struct InputEvent {
            tv_sec: i64,
            tv_usec: i64,
            ev_type: u16,
            code: u16,
            value: i32,
        }
        extern "C" {
            fn ioctl(fd: i32, req: u64, ...) -> i32;
        }
        const UI_SET_EVBIT: u64 = 0x4004_5564;
        const UI_SET_KEYBIT: u64 = 0x4004_5565;
        const UI_DEV_CREATE: u64 = 0x5501;
        const UI_DEV_DESTROY: u64 = 0x5502;

        let mut uinput_ok = false;
        if let Ok(mut f) = std::fs::OpenOptions::new().write(true).open("/dev/uinput") {
            use std::io::Write;
            use std::os::unix::io::AsRawFd;
            let fd = f.as_raw_fd();
            unsafe {
                let ok1 = ioctl(fd, UI_SET_EVBIT, 1i32) == 0; // EV_KEY
                let ok2 = ioctl(fd, UI_SET_KEYBIT, 143i32) == 0; // KEY_WAKEUP
                if ok1 && ok2 {
                    let mut udev: UinputUserDev = std::mem::zeroed();
                    let label = b"nees-aod-dt2w";
                    udev.name[..label.len()].copy_from_slice(label);
                    udev.bustype = 0x06; // BUS_VIRTUAL
                    let raw = std::slice::from_raw_parts(
                        (&udev as *const UinputUserDev) as *const u8,
                        std::mem::size_of::<UinputUserDev>(),
                    );
                    if f.write_all(raw).is_ok() && ioctl(fd, UI_DEV_CREATE) == 0 {
                        thread::sleep(Duration::from_millis(20));
                        let evs = [
                            InputEvent {
                                tv_sec: 0,
                                tv_usec: 0,
                                ev_type: 1,
                                code: 143,
                                value: 1,
                            },
                            InputEvent {
                                tv_sec: 0,
                                tv_usec: 0,
                                ev_type: 0,
                                code: 0,
                                value: 0,
                            },
                            InputEvent {
                                tv_sec: 0,
                                tv_usec: 0,
                                ev_type: 1,
                                code: 143,
                                value: 0,
                            },
                            InputEvent {
                                tv_sec: 0,
                                tv_usec: 0,
                                ev_type: 0,
                                code: 0,
                                value: 0,
                            },
                        ];
                        let bytes = std::slice::from_raw_parts(
                            evs.as_ptr() as *const u8,
                            std::mem::size_of_val(&evs),
                        );
                        uinput_ok = f.write_all(bytes).is_ok();
                        thread::sleep(Duration::from_millis(15));
                        let _ = ioctl(fd, UI_DEV_DESTROY);
                    }
                }
            }
        }
        if uinput_ok {
            crate::klog("AOD_DT2W: woke display via uinput KEY_WAKEUP");
        } else {
            let ok = std::process::Command::new("/system/bin/input")
                .args(["keyevent", "224"])
                .status()
                .map(|st| st.success())
                .unwrap_or(false);
            crate::klog(&format!(
                "AOD_DT2W: woke display via input keyevent 224 ok={ok}"
            ));
        }
    }

    fn run_aod_dt2w() {
        #[repr(C)]
        struct PollFd {
            fd: i32,
            events: i16,
            revents: i16,
        }
        #[repr(C)]
        struct InputEvent {
            tv_sec: i64,
            tv_usec: i64,
            ev_type: u16,
            code: u16,
            value: i32,
        }
        extern "C" {
            fn poll(fds: *mut PollFd, nfds: usize, timeout: i32) -> i32;
        }
        use std::io::Read;
        use std::os::unix::io::AsRawFd;

        fn send_rodin_gesture_socket(id_str: &'static str, name_str: &'static str) {
            use std::io::{Read, Write};
            use std::os::unix::io::FromRawFd;

            #[repr(C)]
            struct SockaddrUn {
                sun_family: u16,
                sun_path: [u8; 108],
            }
            extern "C" {
                fn socket(domain: i32, sock_type: i32, protocol: i32) -> i32;
                fn connect(fd: i32, addr: *const SockaddrUn, len: u32) -> i32;
                fn close(fd: i32) -> i32;
            }

            let try_send = |cmd: &str| -> Option<String> {
                let mut addr_bytes = [0u8; 108];
                addr_bytes[0] = 0;
                let name = b"rodin_gesture";
                addr_bytes[1..1 + name.len()].copy_from_slice(name);
                let addrlen = (2 + 1 + name.len()) as u32; // exact abstract socket len = 16
                unsafe {
                    let sfd = socket(1, 1, 0); // AF_UNIX, SOCK_STREAM
                    if sfd < 0 {
                        return None;
                    }
                    let sa = SockaddrUn {
                        sun_family: 1,
                        sun_path: addr_bytes,
                    };
                    if connect(sfd, &sa as *const SockaddrUn, addrlen) != 0 {
                        let _ = close(sfd);
                        return None;
                    }
                    let mut stream = std::fs::File::from_raw_fd(sfd);
                    let _ = stream.write_all(cmd.as_bytes());
                    let _ = stream.flush();
                    let mut resp = [0u8; 128];
                    let n = stream.read(&mut resp).unwrap_or(0);
                    Some(String::from_utf8_lossy(&resp[..n]).trim().to_string())
                }
            };

            let cmd_id = format!("{id_str}\n");
            match try_send(&cmd_id) {
                Some(reply) if reply.starts_with("OK") => {
                    crate::klog(&format!(
                        "AOD_GESTURE: injected {name_str} (id={id_str}) -> {reply}"
                    ));
                }
                Some(reply) if reply.contains("unknown") => {
                    let cmd_name = format!("{name_str}\n");
                    let reply2 =
                        try_send(&cmd_name).unwrap_or_else(|| "connect_failed".to_string());
                    crate::klog(&format!(
                        "AOD_GESTURE: id={id_str} ({reply}), fallback {name_str} -> {reply2}"
                    ));
                }
                Some(reply) => {
                    crate::klog(&format!(
                        "AOD_GESTURE: @rodin_gesture reply for {name_str}: {reply}"
                    ));
                }
                None => {
                    crate::klog(&format!(
                        "AOD_GESTURE: failed to connect @rodin_gesture for {name_str}"
                    ));
                }
            }
        }

        fn classify_aod_letter(pts: &[(i32, i32)]) -> Option<(&'static str, &'static str)> {
            if pts.len() < 8 {
                return None;
            }
            let min_x = pts.iter().map(|p| p.0).min().unwrap_or(0);
            let max_x = pts.iter().map(|p| p.0).max().unwrap_or(0);
            let min_y = pts.iter().map(|p| p.1).min().unwrap_or(0);
            let max_y = pts.iter().map(|p| p.1).max().unwrap_or(0);
            let span_x = max_x - min_x;
            let span_y = max_y - min_y;

            let (bot_idx, &(_, bot_y)) = pts.iter().enumerate().max_by_key(|(_, p)| p.1)?;
            let start = *pts.first()?;
            let end = *pts.last()?;

            // V gesture: goes down to a valley, then rises back up with horizontal spread
            if bot_idx > 1
                && bot_idx + 1 < pts.len()
                && (bot_y - start.1) > 85
                && (bot_y - end.1) > 70
                && (end.0 - start.0).abs() >= 45
                && span_x >= 60
                && span_y >= 85
            {
                return Some(("2", "Vee"));
            }

            // O gesture: broad 2D loop where start and end meet reasonably close
            let close_dx = (end.0 - start.0).abs();
            let close_dy = (end.1 - start.1).abs();
            if span_x >= 90
                && span_y >= 90
                && close_dx <= (span_x * 45) / 100
                && close_dy <= (span_y * 45) / 100
            {
                return Some(("6", "CircleO"));
            }
            None
        }

        struct PersistentWakeUinput {
            file: Option<std::fs::File>,
        }
        impl PersistentWakeUinput {
            fn new() -> Self {
                Self { file: None }
            }
            fn ensure_open(&mut self) -> Option<&mut std::fs::File> {
                if self.file.is_some() {
                    return self.file.as_mut();
                }
                use std::io::Write;
                use std::os::unix::io::AsRawFd;
                #[repr(C)]
                struct UinputUserDev {
                    name: [u8; 80],
                    bustype: u16,
                    vendor: u16,
                    product: u16,
                    version: u16,
                    ff_effects_max: u32,
                    absmax: [i32; 64],
                    absmin: [i32; 64],
                    absfuzz: [i32; 64],
                    absflat: [i32; 64],
                }
                extern "C" {
                    fn ioctl(fd: i32, req: u64, ...) -> i32;
                }
                const UI_SET_EVBIT: u64 = 0x4004_5564;
                const UI_SET_KEYBIT: u64 = 0x4004_5565;
                const UI_DEV_CREATE: u64 = 0x5501;

                let mut f = std::fs::OpenOptions::new()
                    .write(true)
                    .open("/dev/uinput")
                    .ok()?;
                let fd = f.as_raw_fd();
                unsafe {
                    if ioctl(fd, UI_SET_EVBIT, 1i32) != 0 || ioctl(fd, UI_SET_KEYBIT, 143i32) != 0 {
                        return None;
                    }
                    let mut udev: UinputUserDev = std::mem::zeroed();
                    let label = b"nees-aod-dt2w";
                    udev.name[..label.len()].copy_from_slice(label);
                    udev.bustype = 0x06;
                    let raw = std::slice::from_raw_parts(
                        (&udev as *const UinputUserDev) as *const u8,
                        std::mem::size_of::<UinputUserDev>(),
                    );
                    if f.write_all(raw).is_ok() && ioctl(fd, UI_DEV_CREATE) == 0 {
                        self.file = Some(f);
                        crate::klog("AOD_DT2W: persistent uinput device ready");
                        return self.file.as_mut();
                    }
                }
                None
            }
            fn wake(&mut self) {
                use std::io::Write;
                if let Some(f) = self.ensure_open() {
                    let evs = [
                        InputEvent {
                            tv_sec: 0,
                            tv_usec: 0,
                            ev_type: 1,
                            code: 143,
                            value: 1,
                        },
                        InputEvent {
                            tv_sec: 0,
                            tv_usec: 0,
                            ev_type: 0,
                            code: 0,
                            value: 0,
                        },
                        InputEvent {
                            tv_sec: 0,
                            tv_usec: 0,
                            ev_type: 1,
                            code: 143,
                            value: 0,
                        },
                        InputEvent {
                            tv_sec: 0,
                            tv_usec: 0,
                            ev_type: 0,
                            code: 0,
                            value: 0,
                        },
                    ];
                    let bytes = unsafe {
                        std::slice::from_raw_parts(
                            evs.as_ptr() as *const u8,
                            std::mem::size_of_val(&evs),
                        )
                    };
                    if f.write_all(bytes).is_ok() {
                        crate::klog("AOD_DT2W: woke display via persistent uinput KEY_WAKEUP");
                        return;
                    }
                    self.file = None;
                }
                thread::spawn(wake_display_dt2w);
            }
        }
        let mut wake_dev = PersistentWakeUinput::new();
        let _ = wake_dev.ensure_open();

        loop {
            if !crate::aod_als_oneshot::LIVE_AOD_ACTIVE.load(Ordering::Acquire) {
                wait_until_aod_active();
                continue;
            }
            let Ok(mut f) = std::fs::File::open("/dev/input/event3") else {
                crate::klog("AOD_DT2W: failed to open /dev/input/event3");
                thread::sleep(Duration::from_secs(2));
                continue;
            };
            let fd = f.as_raw_fd();
            #[repr(C)]
            struct InputAbsInfo {
                value: i32,
                minimum: i32,
                maximum: i32,
                fuzz: i32,
                flat: i32,
                resolution: i32,
            }
            extern "C" {
                fn ioctl(fd: i32, req: u64, ...) -> i32;
            }
            const EVIOCGABS_MT_X: u64 = 0x8018_4575; // ABS_MT_POSITION_X (53)
            const EVIOCGABS_MT_Y: u64 = 0x8018_4576; // ABS_MT_POSITION_Y (54)
            let mut abs_x = InputAbsInfo {
                value: 0,
                minimum: 0,
                maximum: 0,
                fuzz: 0,
                flat: 0,
                resolution: 0,
            };
            let mut abs_y = InputAbsInfo {
                value: 0,
                minimum: 0,
                maximum: 0,
                fuzz: 0,
                flat: 0,
                resolution: 0,
            };
            unsafe {
                let _ = ioctl(fd, EVIOCGABS_MT_X, &mut abs_x as *mut InputAbsInfo);
                let _ = ioctl(fd, EVIOCGABS_MT_Y, &mut abs_y as *mut InputAbsInfo);
            }
            let scale_x = if abs_x.maximum > 2440 {
                ((abs_x.maximum + 1) / 1220).max(1)
            } else {
                1
            };
            let scale_y = if abs_y.maximum > 5424 {
                ((abs_y.maximum + 1) / 2712).max(1)
            } else {
                1
            };
            let mut cur_x: i32 = 0;
            let mut cur_y: i32 = 0;
            let mut down_at: Option<std::time::Instant> = None;
            let mut last_tap: Option<(std::time::Instant, i32, i32)> = None;
            let mut cooldown_until = std::time::Instant::now();
            let mut stroke_pts: Vec<(i32, i32)> = Vec::new();
            let mut tracking_stroke = false;
            let mut buf = [0u8; 24 * 16];

            while crate::aod_als_oneshot::LIVE_AOD_ACTIVE.load(Ordering::Acquire) {
                let mut pfd = PollFd {
                    fd,
                    events: 0x0001,
                    revents: 0,
                }; // POLLIN
                let r = unsafe { poll(&mut pfd, 1, 250) };
                if r <= 0 || (pfd.revents & 0x0001) == 0 {
                    continue;
                }
                let Ok(n) = f.read(&mut buf) else {
                    break;
                };
                let count = n / std::mem::size_of::<InputEvent>();
                for i in 0..count {
                    let ev: InputEvent = unsafe {
                        std::ptr::read_unaligned(
                            buf.as_ptr().add(i * std::mem::size_of::<InputEvent>())
                                as *const InputEvent,
                        )
                    };
                    match (ev.ev_type, ev.code) {
                        // ABS_MT_POSITION_X (53) / ABS_X (0)
                        (3, 53) | (3, 0) => cur_x = ev.value / scale_x,
                        // ABS_MT_POSITION_Y (54) / ABS_Y (1)
                        (3, 54) | (3, 1) => cur_y = ev.value / scale_y,
                        // Hardware KEY_WAKEUP (143) already fired -> cancel software detection
                        (1, 143) => {
                            down_at = None;
                            last_tap = None;
                            cooldown_until = std::time::Instant::now() + Duration::from_millis(700);
                        }
                        // EV_SYN / SYN_REPORT (0, 0): record synchronized (x, y) stroke point
                        (0, 0) => {
                            if tracking_stroke && cur_x > 0 && cur_y > 0 {
                                if stroke_pts.last().copied() != Some((cur_x, cur_y)) {
                                    stroke_pts.push((cur_x, cur_y));
                                }
                            }
                        }
                        // BTN_TOUCH (330)
                        (1, 330) => {
                            let now = std::time::Instant::now();
                            if ev.value == 1 {
                                if now >= cooldown_until {
                                    down_at = Some(now);
                                    tracking_stroke = true;
                                    stroke_pts.clear();
                                } else {
                                    down_at = None;
                                    tracking_stroke = false;
                                    stroke_pts.clear();
                                }
                            } else if ev.value == 0 {
                                let mut gesture_fired = false;
                                if tracking_stroke && now >= cooldown_until {
                                    let min_x = stroke_pts.iter().map(|p| p.0).min().unwrap_or(0);
                                    let max_x = stroke_pts.iter().map(|p| p.0).max().unwrap_or(0);
                                    let min_y = stroke_pts.iter().map(|p| p.1).min().unwrap_or(0);
                                    let max_y = stroke_pts.iter().map(|p| p.1).max().unwrap_or(0);
                                    if stroke_pts.len() >= 6
                                        && ((max_x - min_x) >= 80 || (max_y - min_y) >= 80)
                                    {
                                        crate::klog(&format!(
                                            "AOD_GESTURE: stroke pts={} span={}x{} st={}",
                                            stroke_pts.len(),
                                            max_x - min_x,
                                            max_y - min_y,
                                            current_screen_state()
                                        ));
                                    }
                                    if let Some((gid, gname)) = classify_aod_letter(&stroke_pts) {
                                        let st = current_screen_state();
                                        if st == "3" || st == "4" {
                                            gesture_fired = true;
                                            last_tap = None;
                                            down_at = None;
                                            cooldown_until = now + Duration::from_millis(900);
                                            thread::spawn(move || {
                                                send_rodin_gesture_socket(gid, gname)
                                            });
                                        }
                                    }
                                }
                                tracking_stroke = false;
                                stroke_pts.clear();
                                if !gesture_fired {
                                    if let Some(t_down) = down_at.take() {
                                        let hold_ms = now.duration_since(t_down).as_millis();
                                        // Exact FOD icon circle from SurfaceFlinger {512,2336,708,2532}: center (610, 2434), r=108px
                                        let fdx = (cur_x - 610) as i64;
                                        let fdy = (cur_y - 2434) as i64;
                                        let in_fod_core = (fdx * fdx + fdy * fdy) <= 82 * 82;
                                        let allow_tap = if in_fod_core {
                                            hold_ms <= 220
                                        } else {
                                            hold_ms <= 380
                                        };
                                        if allow_tap {
                                            if let Some((prev_t, px, py)) = last_tap {
                                                let dt_ms = now.duration_since(prev_t).as_millis();
                                                let dx = (cur_x - px) as i64;
                                                let dy = (cur_y - py) as i64;
                                                if (15..=550).contains(&dt_ms)
                                                    && (dx * dx + dy * dy) <= 260 * 260
                                                {
                                                    last_tap = None;
                                                    cooldown_until =
                                                        now + Duration::from_millis(650);
                                                    let st = current_screen_state();
                                                    if st == "3"
                                                        || st == "4"
                                                        || (st == "2"
                                                            && crate::aod_als_oneshot::LIVE_AOD_ACTIVE
                                                                .load(Ordering::Acquire))
                                                    {
                                                        if !crate::is_dt2w_setting_enabled() {
                                                            last_tap = None;
                                                            continue;
                                                        }
                                                        wake_dev.wake();
                                                        thread::spawn(|| {
                                                            for delay_ms in [240u64, 280] {
                                                                thread::sleep(Duration::from_millis(delay_ms));
                                                                let st_after = current_screen_state();
                                                                if st_after == "3" || st_after == "4" {
                                                                    wake_display_dt2w();
                                                                    crate::klog(
                                                                        "AOD_DT2W_RETRY: resent KEY_WAKEUP after post-SOFOD DOZE race",
                                                                    );
                                                                    break;
                                                                }
                                                            }
                                                        });
                                                    } else {
                                                        crate::klog(&format!(
                                                            "AOD_DT2W_SKIP: st={st} dt={dt_ms}"
                                                        ));
                                                    }
                                                    continue;
                                                }
                                            }
                                            last_tap = Some((now, cur_x, cur_y));
                                            if !in_fod_core && !crate::fod_panel_busy() {
                                                crate::trigger_aod_als_oneshot();
                                            }
                                        } else {
                                            last_tap = None;
                                        }
                                    }
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
    }

    #[allow(dead_code)]
    fn run_direct_als() {
        unsafe {
            let lib = dlopen(b"libandroid.so\0".as_ptr() as *const c_char, RTLD_NOW);
            if lib.is_null() {
                crate::klog("DIRECT_ALS: failed to dlopen libandroid.so");
                return;
            }
            macro_rules! load_sym {
                ($name:expr, $ty:ty) => {{
                    let ptr = dlsym(lib, $name.as_ptr() as *const c_char);
                    if ptr.is_null() {
                        crate::klog(concat!("DIRECT_ALS: missing symbol ", stringify!($ty)));
                        return;
                    }
                    std::mem::transmute::<*mut c_void, $ty>(ptr)
                }};
            }
            let looper_prepare = load_sym!(b"ALooper_prepare\0", FnLooperPrepare);
            let looper_poll_once = load_sym!(b"ALooper_pollOnce\0", FnLooperPollOnce);
            let looper_wake_ptr = dlsym(lib, b"ALooper_wake\0".as_ptr() as *const c_char);
            let mgr_get = load_sym!(b"ASensorManager_getInstance\0", FnMgrGetInstance);
            let mgr_default =
                load_sym!(b"ASensorManager_getDefaultSensor\0", FnMgrGetDefaultSensor);
            let mgr_create_q = load_sym!(b"ASensorManager_createEventQueue\0", FnMgrCreateQueue);
            let q_enable = load_sym!(b"ASensorEventQueue_enableSensor\0", FnQueueEnable);
            let q_disable = load_sym!(b"ASensorEventQueue_disableSensor\0", FnQueueDisable);
            let q_set_rate = load_sym!(b"ASensorEventQueue_setEventRate\0", FnQueueSetRate);
            let q_get_events = load_sym!(b"ASensorEventQueue_getEvents\0", FnQueueGetEvents);

            let looper = looper_prepare(ALOOPER_PREPARE_ALLOW_NON_CALLBACKS);
            let mgr = mgr_get();
            if looper.is_null() || mgr.is_null() {
                crate::klog("DIRECT_ALS: ASensorManager/ALooper init failed");
                return;
            }
            ALS_LOOPER_PTR.store(looper as usize, Ordering::Release);
            ALS_WAKE_FN.store(looper_wake_ptr as usize, Ordering::Release);

            let sensor = mgr_default(mgr, ASENSOR_TYPE_LIGHT);
            if sensor.is_null() {
                crate::klog("DIRECT_ALS: ASENSOR_TYPE_LIGHT not found");
                return;
            }
            let queue = mgr_create_q(mgr, looper, 1, std::ptr::null(), std::ptr::null_mut());
            if queue.is_null() {
                crate::klog("DIRECT_ALS: createEventQueue failed");
                return;
            }
            crate::klog("DIRECT_ALS: TSL2522 event-driven reader ready (zero-wake)");

            let mut enabled = false;
            let mut buf = [ASensorEventRaw {
                version: 0,
                sensor: 0,
                sensor_type: 0,
                reserved0: 0,
                timestamp: 0,
                data: [0.0; 16],
                flags: 0,
                reserved1: [0; 3],
            }; 8];

            loop {
                if !crate::aod_als_oneshot::LIVE_AOD_ACTIVE.load(Ordering::Acquire) {
                    if enabled {
                        let _ = q_disable(queue, sensor);
                        enabled = false;
                    }
                    wait_until_aod_active();
                    continue;
                }
                if !enabled {
                    if q_enable(queue, sensor) == 0 {
                        let _ = q_set_rate(queue, sensor, 500_000);
                        enabled = true;
                    } else {
                        thread::sleep(Duration::from_millis(500));
                        continue;
                    }
                }
                let mut out_fd: c_int = 0;
                let mut out_ev: c_int = 0;
                let mut out_data: *mut c_void = std::ptr::null_mut();
                let _ = looper_poll_once(-1, &mut out_fd, &mut out_ev, &mut out_data);
                if !crate::aod_als_oneshot::LIVE_AOD_ACTIVE.load(Ordering::Acquire) {
                    continue;
                }
                let n = q_get_events(queue, buf.as_mut_ptr(), buf.len());
                if n > 0 {
                    let mut latest_lux: Option<f32> = None;
                    for ev in &buf[..(n as usize)] {
                        if ev.sensor_type == ASENSOR_TYPE_LIGHT
                            && ev.data[0].is_finite()
                            && ev.data[0] >= 0.0
                        {
                            latest_lux = Some(ev.data[0]);
                        }
                    }
                    if let Some(lux) = latest_lux {
                        let now_ms = crate::monotonic_ms();
                        let doze_enter = crate::DOZE_ENTER_MS.load(Ordering::Acquire);
                        let doze_settling =
                            doze_enter != 0 && now_ms.saturating_sub(doze_enter) < 1500;
                        if crate::fod_panel_busy() || doze_settling {
                            continue;
                        }
                        let max_bl = if crate::is_full_screen_aod_enabled() {
                            1150
                        } else {
                            1550
                        };
                        let target = crate::lux_to_aod_bl(lux).clamp(38, max_bl);
                        let prev = crate::DYNAMIC_AOD_BL
                            .load(Ordering::Acquire)
                            .clamp(38, max_bl);
                        let diff = (target as i32 - prev as i32).abs() as u32;
                        let threshold = ((prev as f32) * 0.18).round().max(18.0) as u32;
                        if diff >= threshold {
                            crate::DYNAMIC_AOD_BL.store(target, Ordering::Release);
                            let _ = crate::invalidate_panel_writes();
                            smooth_apply_aod_bl(target);
                            thread::sleep(Duration::from_millis(1400));
                        }
                    }
                }
            }
        }
    }

    pub fn start() {
        static STARTED: AtomicBool = AtomicBool::new(false);
        if !STARTED.swap(true, Ordering::AcqRel) {
            thread::spawn(run_fod_bl_guard);
            thread::spawn(run_aod_dt2w);
        }
    }
}

#[cfg_attr(not(target_os = "android"), allow(dead_code))]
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
    rel != 0 && monotonic_ms().saturating_sub(rel) < 120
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
    set_live_aod_active(true);
    trigger_aod_als_oneshot();
    klog(&format!(
        "AOD_DOZE_TRIGGER({source}): from_off={from_off} -> scheduling smooth dynamic brightness"
    ));
    schedule_dt2w_restore_if_enabled("doze_entry", 300);
    thread::spawn(move || {
        ensure_aod_backlight_settled(ticket, from_off);
    });
}

fn schedule_dt2w_restore_if_enabled(reason: &'static str, delay_ms: u64) {
    static LAST_DT2W_RESTORE_MS: std::sync::atomic::AtomicU64 =
        std::sync::atomic::AtomicU64::new(0);
    let now = monotonic_ms();
    let prev = LAST_DT2W_RESTORE_MS.load(Ordering::Acquire);
    if now.saturating_sub(prev) < 800 {
        return;
    }
    LAST_DT2W_RESTORE_MS.store(now, Ordering::Release);
    thread::spawn(move || {
        if delay_ms > 0 {
            thread::sleep(Duration::from_millis(delay_ms));
        }
        if !read_power_state().permits_panel_override() {
            return;
        }
        let dt2w_enabled = settings_get("oplus_customize_gesture_double_touch")
            .map(|v| v == "1")
            .unwrap_or(false)
            || settings_get("double_tap_to_wake")
                .map(|v| v == "1")
                .unwrap_or(false);
        if !dt2w_enabled {
            return;
        }
        let status = Command::new("/system/bin/service")
            .args([
                "call",
                "vendor.xiaomi.hw.touchfeature.ITouchFeature/default",
                "9",
                "i32",
                "0",
                "i32",
                "14",
                "i32",
                "1",
            ])
            .status();
        if status.map(|st| st.success()).unwrap_or(false) {
            klog(&format!(
                "DT2W_RESTORE({reason}): re-armed Touch_Doubletap_Mode=1"
            ));
        }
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
        let prop_name = b"debug.tracing.screen_state\0";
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
                        FOD_AUTH_UNLOCKED.store(false, Ordering::Release);
                        FOD_GUARD_WROTE_IN_MODE2.store(false, Ordering::Release);
                        DOZE_ENTER_MS.store(monotonic_ms(), Ordering::Release);
                        let _ = refresh_wallpaper_aod_flag();
                        let aod_master = is_aod_master_enabled();
                        if from_off && aod_master && FP_ONLY_STATE_ATOMIC.load(Ordering::Acquire) {
                            FP_ONLY_STATE_ATOMIC.store(false, Ordering::Release);
                        }
                        if !FP_ONLY_STATE_ATOMIC.load(Ordering::Acquire) && aod_master {
                            set_live_aod_active(true);
                            trigger_doze_entry_once(from_off, "prop:DOZE");
                        }
                    } else if cur == "4" {
                        FOD_AUTH_UNLOCKED.store(false, Ordering::Release);
                        FOD_GUARD_WROTE_IN_MODE2.store(false, Ordering::Release);
                        if !FP_ONLY_STATE_ATOMIC.load(Ordering::Acquire) && is_aod_master_enabled()
                        {
                            set_live_aod_active(true);
                            let ticket = PANEL_WRITE_GENERATION.load(Ordering::Acquire);
                            thread::spawn(move || {
                                let _ = refresh_wallpaper_aod_flag();
                                for delay_ms in [80u64, 240] {
                                    thread::sleep(Duration::from_millis(delay_ms));
                                    if PANEL_WRITE_GENERATION.load(Ordering::Acquire) != ticket
                                        || fod_panel_busy()
                                    {
                                        return;
                                    }
                                    if !read_power_state().permits_panel_override() {
                                        return;
                                    }
                                    if read_backlight() == Some(0) {
                                        let target = current_aod_bl();
                                        let _ = apply_panel_backlight(ticket, target, true);
                                    }
                                }
                            });
                        }
                    } else if cur == "1" {
                        FOD_AUTH_UNLOCKED.store(false, Ordering::Release);
                        FOD_MODE2_HOLD_ACTIVE.store(false, Ordering::Release);
                        FOD_GUARD_WROTE_IN_MODE2.store(false, Ordering::Release);
                        set_live_aod_active(false);
                        FOD_TOUCH_ACTIVE.store(false, Ordering::Release);
                    } else if cur == "2" {
                        let now = monotonic_ms();
                        let came_from_doze = prev_state == "3" || prev_state == "4";
                        let rel = FOD_RELEASE_MS.load(Ordering::Acquire);
                        let recent_fod = rel != 0 && now.saturating_sub(rel) < 250;
                        let fod_down =
                            is_fod_press_sysfs_down() || FOD_TOUCH_ACTIVE.load(Ordering::Acquire);
                        let sofod_mode2 = came_from_doze
                            && !FP_ONLY_STATE_ATOMIC.load(Ordering::Acquire)
                            && !FOD_AUTH_UNLOCKED.load(Ordering::Acquire)
                            && (fod_down || recent_fod);

                        if sofod_mode2 {
                            FOD_MODE2_HOLD_START_MS.store(now, Ordering::Release);
                            let prev_press = FOD_PRESS_START_MS.load(Ordering::Acquire);
                            if prev_press == 0 || now.saturating_sub(prev_press) > 1500 {
                                FOD_PRESS_START_MS.store(now, Ordering::Release);
                            }
                            FOD_MODE2_HOLD_ACTIVE.store(true, Ordering::Release);
                            // Pause background ALS/fade glides while keeping FOD_BL_GUARD active
                            set_live_aod_active(false);
                            let target = fod_hold_target_bl();
                            if let Some(cur_bl) = read_backlight() {
                                match evaluate_fod_bl_action(
                                    cur_bl, target, true, fod_down, false, 0, 0,
                                ) {
                                    FodBlAction::HoldDip(t) => {
                                        if write_panel_fod_guard(t) {
                                            FOD_GUARD_WROTE_IN_MODE2.store(true, Ordering::Release);
                                            klog(&format!(
                                                "FOD_BL_GUARD: instant mode2 dip hold {cur_bl}->{t}"
                                            ));
                                        }
                                    }
                                    FodBlAction::ClampSpike(t) => {
                                        if write_panel_fod_guard(t) {
                                            FOD_GUARD_WROTE_IN_MODE2.store(true, Ordering::Release);
                                            klog(&format!(
                                                "FOD_BL_GUARD: instant mode2 spike clamp {cur_bl}->{t}"
                                            ));
                                        }
                                    }
                                    FodBlAction::SmoothSettle(_) | FodBlAction::None => {}
                                }
                            }
                            direct_als::wake_fod_bl_guard();
                        } else {
                            FOD_MODE2_HOLD_ACTIVE.store(false, Ordering::Release);
                            set_live_aod_active(false);
                            PANORAMIC_NATIVE_BL.store(0, Ordering::Release);
                            WALLPAPER_AOD_ACTIVE.store(false, Ordering::Release);
                            FOD_TOUCH_ACTIVE.store(false, Ordering::Release);
                        }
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

#[cfg_attr(not(target_os = "android"), allow(dead_code))]
fn write_panel_fod_guard(value: u32) -> bool {
    if FOD_AUTH_UNLOCKED.load(Ordering::Acquire) {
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
        (
            &[0.88, 0.74, 0.60, 0.46, 0.34, 0.23, 0.14, 0.07, 0.02, 0.0],
            14,
        )
    } else {
        (
            &[
                0.92, 0.83, 0.74, 0.65, 0.56, 0.47, 0.39, 0.31, 0.24, 0.18, 0.13, 0.08, 0.05, 0.02,
                0.01, 0.0,
            ],
            24,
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
                // Full-Screen AOD is owned exclusively by AOD_ALS_ONESHOT & FOD_BL_GUARD (no dual-glide flicker)
                return;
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
    let entry_ms = monotonic_ms();
    let mut pstate = read_power_state();
    if matches!(pstate, PowerState::Unknown) {
        thread::sleep(Duration::from_millis(60));
        pstate = read_power_state();
    }
    if !pstate.permits_panel_override() {
        return;
    }

    let min_ready = Duration::from_millis(195);
    if let Some(remaining) = min_ready.checked_sub(start.elapsed()) {
        thread::sleep(remaining);
    }
    // Wait briefly (up to 420ms total) for the fresh 1-shot ALS sample so fade-in uses live lux
    let als_wait_deadline = start + Duration::from_millis(240);
    while Instant::now() < als_wait_deadline {
        if PANEL_WRITE_GENERATION.load(Ordering::Acquire) != ticket {
            return;
        }
        if LAST_ALS_COMMIT_MS.load(Ordering::Acquire) >= entry_ms.saturating_sub(150) {
            break;
        }
        thread::sleep(Duration::from_millis(15));
    }

    if PANEL_WRITE_GENERATION.load(Ordering::Acquire) != ticket {
        return;
    }
    let _fade_glide_guard = PANEL_GLIDE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let Some(start_bl) = read_backlight() else {
        return;
    };
    let _ = refresh_wallpaper_aod_flag();
    let mut target = current_aod_bl();

    if start_bl == 0 {
        const FRACTIONS: [f32; 12] = [
            0.03, 0.07, 0.13, 0.21, 0.31, 0.43, 0.56, 0.69, 0.81, 0.90, 0.96, 1.00,
        ];
        let mut prev_written = 0u32;
        for (idx, frac) in FRACTIONS.iter().enumerate() {
            if PANEL_WRITE_GENERATION.load(Ordering::Acquire) != ticket {
                return;
            }
            target = current_aod_bl();
            let step_bl = ((target as f32) * frac).round().max(1.0) as u32;
            if step_bl != prev_written {
                if !write_panel_raw(step_bl) {
                    break;
                }
                prev_written = step_bl;
            }
            if idx + 1 < FRACTIONS.len() {
                thread::sleep(Duration::from_millis(22));
            }
        }
        klog(&format!(
            "AOD_FADE_IN_COMMITTED: smooth OFF->DOZE dynamic ramp 1->{target} completed"
        ));
        LAST_PRE_FOD_BL.store(target.clamp(38, 1550), Ordering::Release);
        sync_doze_bl_prop(target);
        // Guard against late kernel panel_doze_enable (~470ms) zeroing the panel after fade-in
        thread::spawn(move || {
            thread::sleep(Duration::from_millis(380));
            if let Ok(_g) = PANEL_GLIDE_LOCK.try_lock() {
                if is_live_aod_active()
                    && !fod_panel_busy()
                    && read_backlight() == Some(0)
                    && read_power_state().permits_panel_override()
                {
                    let bl = current_aod_bl();
                    if write_panel_raw(bl) {
                        klog(&format!("AOD_POST_ENABLE_RESCUE: restored late 0->{bl}"));
                    }
                }
            }
        });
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

    drop(_fade_glide_guard);

    // Safety net: rescue late 0 or non-zero FOD/framework backlight overwrites during DOZE settle.
    for extra_ms in [140u64, 260, 420] {
        thread::sleep(Duration::from_millis(extra_ms));
        if PANEL_WRITE_GENERATION.load(Ordering::Acquire) != ticket {
            return;
        }
        if !read_power_state().permits_panel_override() {
            return;
        }
        if is_full_screen_aod_enabled() {
            if let Some(cur) = read_backlight() {
                if cur == 0 {
                    let target = current_aod_bl();
                    let _ = apply_panel_backlight(ticket, target, true);
                    klog(&format!("AOD_DOZE_LATE_RESCUE: panoramic 0->{target}"));
                }
            }
            continue;
        }
        let Ok(_rescue_guard) = PANEL_GLIDE_LOCK.try_lock() else {
            continue;
        };
        let target = current_aod_bl();
        if let Some(cur) = read_backlight() {
            if cur == 0 {
                let _ = apply_panel_backlight(ticket, target, true);
                klog(&format!("AOD_DOZE_LATE_RESCUE: restored 0->{target}"));
            } else if (cur as i32 - target as i32).abs() >= 10 {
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
                        .clamp(38.0, 1550.0) as u32;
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

static CACHED_ALL_DAY_AOD: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
static CACHED_ALL_DAY_INIT: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

fn is_all_day_aod() -> bool {
    if !is_aod_master_enabled() {
        return false;
    }
    if let Some(mode) = settings_get("aod_display_mode") {
        let m = mode.trim();
        if !m.is_empty() && m != "null" {
            let all_day = m == "2";
            CACHED_ALL_DAY_AOD.store(all_day, Ordering::Release);
            CACHED_ALL_DAY_INIT.store(true, Ordering::Release);
            return all_day;
        }
    }
    if let Some(energy) = settings_get("Setting_AodUserEnergySavingSet") {
        let e = energy.trim();
        if e == "0" || e == "1" {
            let sched = settings_get("Setting_AodUserSetTime").unwrap_or_default();
            let all_day = e == "0" && sched.trim() != "1";
            CACHED_ALL_DAY_AOD.store(all_day, Ordering::Release);
            CACHED_ALL_DAY_INIT.store(true, Ordering::Release);
            return all_day;
        }
    }
    // If settings binder timed out during DOZE_SUSPEND, trust last known-good state
    if CACHED_ALL_DAY_INIT.load(Ordering::Acquire) {
        return CACHED_ALL_DAY_AOD.load(Ordering::Acquire);
    }
    false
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
    if is_all_day_aod() {
        klog("COLOROS_AOD_SHOW_REQUEST: skipped WAKEUP_TIME (All-Day AOD enabled)");
        return true;
    }
    if read_screen_state() == "2" {
        klog("COLOROS_AOD_SHOW_REQUEST: skipped WAKEUP_TIME (display still ON / lock transition)");
        return true;
    }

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
                    direct_als::start();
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
            if line.contains("PHYSICAL FOD DOWN")
                || line.contains("setLocalHBM set local hbm:2")
                || line.contains("showUdfpsOverlay reason=8")
                || line.contains("ALG_A: finger down")
            {
                let was_active = FOD_TOUCH_ACTIVE.swap(true, Ordering::AcqRel);
                let now = monotonic_ms();
                if !was_active {
                    let prev_start = FOD_PRESS_START_MS.load(Ordering::Acquire);
                    if prev_start == 0 || now.saturating_sub(prev_start) > 1500 {
                        FOD_PRESS_START_MS.store(now, Ordering::Release);
                    }
                    FOD_GUARD_WROTE_IN_MODE2.store(false, Ordering::Release);
                }
                FOD_RELEASE_MS.store(now, Ordering::Release);
                let st = read_screen_state();
                if !fp_only_phase
                    && !FOD_AUTH_UNLOCKED.load(Ordering::Acquire)
                    && (st == "3" || st == "4" || is_live_aod_active())
                {
                    FOD_MODE2_HOLD_START_MS.store(now, Ordering::Release);
                    FOD_MODE2_HOLD_ACTIVE.store(true, Ordering::Release);
                    #[cfg(target_os = "android")]
                    direct_als::wake_fod_bl_guard();
                }
                let _ = invalidate_panel_writes();
            }
            if line.contains("PHYSICAL FOD UP")
                || line.contains("setLocalHBM set local hbm:0")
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

            // On a real successful fingerprint unlock, immediately release FOD_BL_GUARD
            // so ColorOS/HWC owns the unlock brightness ramp cleanly, then adopt the
            // native framework backlight.
            if line.contains("FingerprintAuthenticationClient")
                && line.contains("onAuthenticated(true)")
            {
                FOD_AUTH_UNLOCKED.store(true, Ordering::Release);
                FOD_MODE2_HOLD_ACTIVE.store(false, Ordering::Release);
                display_awake = true;
                let wrote_in_mode2 = FOD_GUARD_WROTE_IN_MODE2.swap(false, Ordering::AcqRel);
                thread::spawn(move || {
                    if wrote_in_mode2 {
                        thread::sleep(Duration::from_millis(180));
                        if matches!(read_power_state(), PowerState::Awake) {
                            let previous_override = LAST_PANEL_OVERRIDE.load(Ordering::Acquire);
                            let saved = LAST_FRAMEWORK_BACKLIGHT.load(Ordering::Acquire);
                            if should_restore_panel_backlight(
                                read_backlight(),
                                previous_override,
                                saved,
                            ) {
                                if let Ok(mut file) = OpenOptions::new().write(true).open(BL) {
                                    if write!(file, "{saved}").is_ok() {
                                        LAST_PANEL_OVERRIDE
                                            .store(NO_PANEL_OVERRIDE, Ordering::Release);
                                        klog(&format!("fingerprint success -> restored framework backlight={saved} after mode2 FOD hold={previous_override}"));
                                        return;
                                    }
                                }
                            }
                        }
                    }
                    thread::sleep(Duration::from_millis(if wrote_in_mode2 { 720 } else { 900 }));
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
                FOD_AUTH_UNLOCKED.store(false, Ordering::Release);
                FOD_GUARD_WROTE_IN_MODE2.store(false, Ordering::Release);
            }

            if line.contains("PowerManagerService: Going to sleep")
                || line.contains("onStartedGoingToSleep")
            {
                FOD_AUTH_UNLOCKED.store(false, Ordering::Release);
                FOD_GUARD_WROTE_IN_MODE2.store(false, Ordering::Release);
                if display_awake {
                    remember_framework_backlight();
                    // Sync debug.nees.aod.doze_bl right as the screen goes to sleep so the upcoming
                    // OFF->DOZE frame in oplus-services.jar uses fresh ambient brightness rather
                    // than a stale value from a previous AOD session (fixes Full-Screen AOD shift).
                    let sleep_bl = current_aod_bl();
                    thread::spawn(move || sync_doze_bl_prop(sleep_bl));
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
                let sofod_transition = !non_fingerprint_wake
                    && (is_fod_press_sysfs_down()
                        || FOD_TOUCH_ACTIVE.load(Ordering::Acquire)
                        || FOD_MODE2_HOLD_ACTIVE.load(Ordering::Acquire));
                if non_fingerprint_wake || !sofod_transition {
                    FOD_AUTH_UNLOCKED.store(true, Ordering::Release);
                    FOD_MODE2_HOLD_ACTIVE.store(false, Ordering::Release);
                    FOD_GUARD_WROTE_IN_MODE2.store(false, Ordering::Release);
                }
                let skip_panel_restore = fingerprint_wake_pending || sofod_transition;
                let restore_ticket = invalidate_panel_writes();
                NOTIFICATION_AOD_RETRY_GENERATION.fetch_add(1, Ordering::AcqRel);
                NOTIFICATION_AOD_RETRY_PENDING.store(0, Ordering::Release);
                NOTIFICATION_AOD_RETRY_POWER_STATE.store(0, Ordering::Release);
                NOTIFICATION_AOD_GENERATION.fetch_add(1, Ordering::AcqRel);
                NOTIFICATION_AOD_ACTIVE.store(0, Ordering::Release);
                NOTIFICATION_AOD_REHIDE.store(0, Ordering::Release);
                set_live_aod_active(false);
                if sofod_transition {
                    #[cfg(target_os = "android")]
                    direct_als::wake_fod_bl_guard();
                } else {
                    display_awake = true;
                }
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
                    FP_ONLY_STATE_ATOMIC.store(false, Ordering::Release);
                    pending_energy_hide = false;
                    energy_hide_active = false;
                    fp_panel_allowed = true;
                    let st_now = read_screen_state();
                    if st_now == "3" || st_now == "4" {
                        // Display is still in DOZE (e.g. post-fade-out at bl=0 before DOZE->OFF):
                        // no OFF->DOZE transition will fire, so ramp from 0 immediately.
                        set_live_aod_active(true);
                        trigger_doze_entry_once(true, "tap:in_doze");
                    }
                    thread::spawn(|| {
                        if request_coloros_aod_show() {
                            klog("HARDWARE_TAP_AOD_CONTENT_WAKE: requested stock WAKEUP_TIME after accepted hardware tap; user AOD switches unchanged");
                        }
                    });
                }
            }

            // Track ambient lux from RodinSensorCompat front/AOD/1-shot wake ALS only.
            // Do NOT parse ColorOS brightnessSensorListenerForPanoramicAOD (reports bogus 0.0 lux
            // in DOZE and fights aod_als_oneshot in Full-Screen AOD).
            let mut sampled_lux: Option<f32> = None;
            let is_aod_als_sample =
                line.contains("RodinSensorCompat") && line.contains("synthesized AOD ALS lux=");
            if line.contains("RodinSensorCompat")
                && (line.contains("synthesized front ALS lux=") || is_aod_als_sample)
            {
                sampled_lux = parse_f32_after(&line, "lux=");
            }
            if let Some(lux) = sampled_lux {
                if !fod_panel_busy() && !FOD_MODE2_HOLD_ACTIVE.load(Ordering::Acquire) {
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
                        let prev_bl = DYNAMIC_AOD_BL.swap(new_bl, Ordering::AcqRel);
                        if (new_bl as i32 - prev_bl as i32).abs() >= 6 {
                            thread::spawn(move || sync_doze_bl_prop(new_bl));
                        }
                    }
                }
            }

            // 1. DOZE ENTRY (Normal AOD clock start — debounced with prop watcher)
            if line.contains("setScreenState changed:") && line.contains("->DOZE") {
                let from_off = line.contains("OFF->DOZE");
                if from_off && fp_only_phase && !pending_energy_hide && is_aod_master_enabled() {
                    // System woke display from OFF->DOZE while AOD is enabled (e.g. Classic AOD
                    // after 10s energy hide): clear stale fp_only_phase so brightness ramps from 0.
                    energy_hide_active = false;
                    fp_only_phase = false;
                    FP_ONLY_STATE_ATOMIC.store(false, Ordering::Release);
                    klog("AOD_DOZE_RECOVERY: cleared stale fp_only_phase on OFF->DOZE");
                }
                if !fp_only_phase {
                    trigger_doze_entry_once(from_off, "logcat:DOZE");
                }
            }

            // 1B. POCKET / FACE-DOWN PROXIMITY HIDE & RESUME + DT2W RESTORE
            static PROX_HIDDEN: std::sync::atomic::AtomicBool =
                std::sync::atomic::AtomicBool::new(false);
            if display_awake {
                PROX_HIDDEN.store(false, Ordering::Release);
            }
            if line.contains("mProximityNear true") && !display_awake {
                PROX_HIDDEN.store(true, Ordering::Release);
                set_live_aod_active(false);
                klog("PROX_NEAR_HIDE: paused live AOD ALS/guards while covered");
            }
            let prox_was_hidden = PROX_HIDDEN.load(Ordering::Acquire);
            if (line.contains("mProximityNear false")
                || (prox_was_hidden && line.contains("setAodIsInShow: true")))
                && !display_awake
                && !fp_only_phase
                && read_screen_state() != "2"
            {
                static LAST_PROX_RESUME_MS: std::sync::atomic::AtomicU64 =
                    std::sync::atomic::AtomicU64::new(0);
                let now = monotonic_ms();
                if now.saturating_sub(LAST_PROX_RESUME_MS.load(Ordering::Acquire)) >= 400 {
                    PROX_HIDDEN.store(false, Ordering::Release);
                    LAST_PROX_RESUME_MS.store(now, Ordering::Release);
                    let ticket = PANEL_WRITE_GENERATION.load(Ordering::Acquire);
                    set_live_aod_active(true);
                    trigger_aod_als_oneshot();
                    schedule_dt2w_restore_if_enabled("prox_resume", 260);
                    klog("PROX_FAR_RESUME: re-enabled live AOD, triggered ALS, and queued DT2W restore");
                    thread::spawn(move || {
                        let mut nudged_wakeup = false;
                        for delay_ms in [220u64, 550, 950] {
                            thread::sleep(Duration::from_millis(delay_ms));
                            if PANEL_WRITE_GENERATION.load(Ordering::Acquire) != ticket
                                || !is_live_aod_active()
                                || fod_panel_busy()
                                || !read_power_state().permits_panel_override()
                            {
                                return;
                            }
                            let st = read_screen_state();
                            if st == "1"
                                && delay_ms >= 550
                                && !nudged_wakeup
                                && is_aod_master_enabled()
                            {
                                nudged_wakeup = true;
                                let _ = Command::new("/system/bin/am")
                                    .args([
                                        "broadcast",
                                        "-a",
                                        "com.android.systemui.aod.WAKEUP_TIME",
                                        "-p",
                                        "com.android.systemui",
                                        "-f",
                                        "0x00400000",
                                    ])
                                    .status();
                                klog("PROX_FAR_RESCUE: display stuck OFF after uncover -> sent WAKEUP_TIME");
                                continue;
                            }
                            if (st == "3" || st == "4") && read_backlight() == Some(0) {
                                if let Ok(_g) = PANEL_GLIDE_LOCK.try_lock() {
                                    if read_backlight() == Some(0) {
                                        let bl = current_aod_bl();
                                        if apply_panel_backlight(ticket, bl, true) {
                                            klog(&format!(
                                                "PROX_FAR_RESCUE: restored panel 0->{bl} (+{delay_ms}ms)"
                                            ));
                                        }
                                    }
                                }
                            }
                        }
                    });
                }
            }

            // 2. ALL-DAY AOD KEEPALIVE
            // ColorOS wakes into DOZE for time updates then requests DOZE_SUSPEND.
            // Check both immediately and after +120ms in case mi_display zeroes backlight on suspend.
            if !fp_only_phase {
                if line.contains("performAodUpdate") {
                    trigger_aod_als_oneshot();
                }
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
                            if let Ok(_g) = PANEL_GLIDE_LOCK.try_lock() {
                                if is_live_aod_active() && read_backlight() == Some(0) {
                                    let bl = current_aod_bl();
                                    if apply_panel_backlight(ticket, bl, true) {
                                        klog(&format!(
                                        "AOD keepalive -> rescued panel=0 with dynamic AOD brightness={bl}"
                                    ));
                                    }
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
                let allow_hide =
                    is_aod_master_enabled() && !is_all_day_aod() && !aod_scheduled_now();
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
                FP_ONLY_STATE_ATOMIC.store(false, Ordering::Release);
                pending_energy_hide = false;
                energy_hide_active = false;
                fp_panel_allowed = true;
                settings_put_async("rodin_aod_energy_hidden", "0");
                let st_now = read_screen_state();
                if st_now == "3" || st_now == "4" {
                    // Display stayed in DOZE at bl=0 after energy-saving fade-out:
                    // restore dynamic brightness immediately without waiting for OFF->DOZE.
                    set_live_aod_active(true);
                    trigger_doze_entry_once(true, "pickup:in_doze");
                }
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

    #[test]
    fn fod_bl_guard_holds_classic_aod_dip_in_mode2_and_doze() {
        use super::{evaluate_fod_bl_action, FodBlAction};
        // Classic AOD drop to 8 during mode:1->mode:2 while finger is down
        assert_eq!(
            evaluate_fod_bl_action(8, 151, true, true, false, 20, 0),
            FodBlAction::HoldDip(151)
        );
        // Dark room minimum AOD target (38) drop to 8
        assert_eq!(
            evaluate_fod_bl_action(8, 38, true, true, false, 20, 0),
            FodBlAction::HoldDip(38)
        );
        // Post-lift dip to 8 in DOZE
        assert_eq!(
            evaluate_fod_bl_action(8, 151, false, false, false, 200, 5),
            FodBlAction::HoldDip(151)
        );
    }

    #[test]
    fn fod_bl_guard_clamps_seamless_aod_231_spike_without_blocking_unlock() {
        use super::{evaluate_fod_bl_action, FodBlAction};
        // Seamless AOD HWC jump to 231 right at mode:1->mode:2 while finger is down
        assert_eq!(
            evaluate_fod_bl_action(231, 90, true, true, false, 30, 0),
            FodBlAction::ClampSpike(90)
        );
        // High normal screen-on brightness during mode:2 must never be clamped
        assert_eq!(
            evaluate_fod_bl_action(442, 90, true, true, false, 30, 0),
            FodBlAction::None
        );
        // After 150ms in mode:2 (auth completion window), do not clamp upward brightness
        assert_eq!(
            evaluate_fod_bl_action(231, 90, true, true, false, 180, 0),
            FodBlAction::None
        );
        // Once authenticated/unlocked, never intervene
        assert_eq!(
            evaluate_fod_bl_action(8, 151, true, true, true, 20, 0),
            FodBlAction::None
        );
        assert_eq!(
            evaluate_fod_bl_action(231, 90, true, true, true, 20, 0),
            FodBlAction::None
        );
        // Back in DOZE after lift: fast spike clamps immediately, later overshoot glides smoothly
        assert_eq!(
            evaluate_fod_bl_action(231, 90, false, false, false, 240, 15),
            FodBlAction::ClampSpike(90)
        );
        assert_eq!(
            evaluate_fod_bl_action(231, 90, false, false, false, 350, 120),
            FodBlAction::SmoothSettle(90)
        );
    }
}
