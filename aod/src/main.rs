mod power_state;
use power_state::{parse_power_state, PowerState};

use std::{
    fs::{self, File, OpenOptions},
    io::{BufRead, BufReader, Read, Write},
    process::{Command, Stdio},
    sync::{atomic::{AtomicU32, AtomicU64, Ordering}, Mutex},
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
const FP_BL: u32 = 100;

static PANEL_WRITE_GENERATION: AtomicU64 = AtomicU64::new(0);
static PANEL_WRITE_MUTEX: Mutex<()> = Mutex::new(());
// Keep the last framework-owned brightness while the display is interactive.
// Screen-off AOD/FOD writes are temporary and must not become the next screen-ON level.
const NO_PANEL_OVERRIDE: u32 = u32::MAX;
static LAST_FRAMEWORK_BACKLIGHT: AtomicU32 = AtomicU32::new(0);
static LAST_PANEL_OVERRIDE: AtomicU32 = AtomicU32::new(NO_PANEL_OVERRIDE);

const PUBLIC_KEY: [u8; 32] = [
    0x2d,0xef,0x5c,0x61,0x16,0x0a,0xb2,0x39,
    0x53,0xb5,0x17,0xc7,0x02,0x95,0xe5,0x2e,
    0x3f,0x34,0xe3,0x5f,0x2d,0x77,0x52,0x8a,
    0x4c,0xd3,0xe4,0x12,0x97,0x90,0x50,0xc0,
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
    let raw = fs::read_to_string(SYSTEM_PROP)
        .map_err(|e| format!("cannot read {SYSTEM_PROP}: {e}"))?;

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

    let sig_bytes: [u8; 64] = decoded
        .try_into()
        .map_err(|_| "wrong signature length")?;

    let key = VerifyingKey::from_bytes(&PUBLIC_KEY)
        .map_err(|_| "bad embedded public key")?;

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
    PANEL_WRITE_GENERATION.fetch_add(1, Ordering::AcqRel).wrapping_add(1)
}

fn read_backlight() -> Option<u32> {
    fs::read_to_string(BL)
        .ok()?
        .trim()
        .parse::<u32>()
        .ok()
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
    let _writer = PANEL_WRITE_MUTEX.lock().unwrap_or_else(|error| error.into_inner());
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
    let _writer = PANEL_WRITE_MUTEX.lock().unwrap_or_else(|error| error.into_inner());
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
    let _ = apply_panel_backlight(ticket, AOD_BL, true);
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
    let energy = settings_get("Setting_AodUserEnergySavingSet").unwrap_or_default();
    let imm = settings_get("Setting_AodEnableImmediate").unwrap_or_default();
    energy == "0" && imm == "1"
}


// EVONIX_TEST6_SCHEDULED_AOD: Read active ColorOS scheduled-AOD window.
// This is evaluated only on a power-saving hide event, not continuously.
fn aod_schedule_minute(hour_key: &str, minute_key: &str) -> Option<u32> {
    let hour = settings_get(hour_key)?.parse::<u32>().ok()?;
    let minute = settings_get(minute_key)?.parse::<u32>().ok()?;
    if hour > 23 || minute > 59 {
        return None;
    }
    Some(hour * 60 + minute)
}

fn aod_scheduled_now() -> bool {
    if !is_aod_master_enabled()
        || settings_get("Setting_AodUserSetTime").as_deref() != Some("1")
        || settings_get("Setting_AodEnableImmediate").as_deref() != Some("0")
        || settings_get("Setting_AodUserEnergySavingSet").as_deref() != Some("0")
    {
        return false;
    }
    let Some(start) = aod_schedule_minute(
        "Setting_AodSetTimeBeginHour", "Setting_AodSetTimeBeginMin") else {
        return false;
    };
    let Some(end) = aod_schedule_minute(
        "Setting_AodSetTimeEndHour", "Setting_AodSetTimeEndMin") else {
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
    if start < end {
        start <= now && now < end
    } else {
        // Supports overnight intervals such as 23:00 -> 01:00.
        now >= start || now < end
    }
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
    let mut energy_hide_active = false;
    let mut fp_only_phase = !aod_enabled;
    let mut fp_panel_allowed = !aod_enabled;
    let mut tap_clock_active = false;

    loop {
        let mut child = match Command::new("/system/bin/logcat")
            .args(["-b", "all", "-v", "brief", "-T", "1"])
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

            // Sample the real panel node at a low rate while Android owns it.
            // This keeps manual and automatic brightness changes without polling dumpsys.
            if display_awake
                && last_brightness_sample.elapsed() >= Duration::from_millis(250)
            {
                remember_framework_backlight();
                last_brightness_sample = Instant::now();
            }

            if line.contains("PowerManagerService: Going to sleep")
                || line.contains("onStartedGoingToSleep")
            {
                if display_awake {
                    remember_framework_backlight();
                }
                // A new sleep cycle cancels any restore task left over from the prior wake.
                invalidate_panel_writes();
                display_awake = false;
            }

            if (line.contains("setScreenState changed:") && line.contains("->ON"))
                || line.contains("Waking up from")
            {
                let restore_ticket = invalidate_panel_writes();
                display_awake = true;
                settings_put_async("rodin_aod_energy_hidden", "0");
                thread::spawn(move || {
                    thread::sleep(Duration::from_millis(250));
                    restore_framework_backlight(restore_ticket);
                });
                fp_panel_allowed = false;
                pending_energy_hide = false;
                tap_clock_active = false;
            }

            // The framework restores clock content only for a real hardware tap
            // after checking the AOD preference, schedule and proximity. Carry
            // that confirmed state through DOZE entry instead of rereading two
            // settings processes while the native clock is being drawn.
            if line.contains("RodinAodTapBridge")
                && line.contains("AOD clock content restored for hardware tap")
            {
                tap_clock_active = true;
                fp_only_phase = false;
                pending_energy_hide = false;
                energy_hide_active = false;
                fp_panel_allowed = true;
            }

            // 1. DOZE ENTRY (Normal AOD clock start)
            if line.contains("setScreenState changed:")
                && line.contains("->DOZE")
                && !fp_only_phase
            {
                let ticket = invalidate_panel_writes();
                thread::spawn(move || {
                    thread::sleep(Duration::from_millis(150));
                    ensure_aod_backlight(ticket);
                });
            }

            // 2. ALL-DAY AOD KEEPALIVE
            // ColorOS wakes into DOZE for time updates then requests DOZE_SUSPEND.
            if !fp_only_phase {
                if line.contains("Final-state=DOZE_SUSPEND") || line.contains("performAodUpdate") {
                    if read_backlight() == Some(0) {
                        write_backlight(AOD_BL);
                        klog("AOD keepalive -> hold panel 28");
                    }
                }
            }

            // 3. POWER-SAVING (10s/smart) TIMEOUT HIDE
            if line.contains("WorkshopAodController-->onEnergySavingNotifyHide")
                // EVONIX_TEST6_SCHEDULED_AOD: a status message saying the
                // energy-saving mode is CLOSED must never be treated as an
                // instruction to disable the AOD switch.
                && !line.contains("energySaving mode is closed")
                && !fp_only_phase
            {
                if !is_aod_master_enabled() {
                    klog("power-saving AOD hide ignored: user AOD preference is disabled");
                } else if !is_all_day_aod() && !aod_scheduled_now() {
                    tap_clock_active = false;
                    pending_energy_hide = true;
                    energy_hide_active = true;
                    // This marker distinguishes our temporary hide from the user's AOD-off choice.
                    settings_put_sync("rodin_aod_energy_hidden", "1");
                    // CRITICAL: Immediately disable AOD switch in background!
                    // This ensures ColorOS enters Screen-Off Fingerprint (SOFOD) mode
                    // before the screen reaches OFF, eliminating any race condition on instant pickup.
                    settings_put_async("Setting_AodSwitchEnable", "0");
                    fp_only_phase = true;
                    fp_panel_allowed = true;
                    klog("power-saving AOD hide -> armed SOFOD (Setting_AodSwitchEnable=0)");
                } else {
                    klog("EVONIX_TEST6_SCHEDULED_AOD: ignore hide (all-day or scheduled window active)");
                }
            }

            // 4. TRANSITION TO OFF (Screen goes completely off)
            if line.contains("setScreenState changed:DOZE->OFF")
                && (pending_energy_hide || fp_only_phase)
            {
                pending_energy_hide = false;
                fp_only_phase = true;
                fp_panel_allowed = true;
                write_backlight(0);
                klog("entered FP-only phase (screen OFF, panel 0)");
            }

            // The user can change AOD mode without restarting this daemon.
            // Refresh the screen-off ownership only on real wake/display events.
            let hint_wake = line.contains("notifyWakeUpCallback")
                || line.contains("RodinSensorCompat: instant pickup trigger")
                || line.contains("RodinSensorCompat: pickup -> synthetic 65611");
            let screen_off_transition = line.contains("setScreenState changed:")
                && (line.contains("->DOZE") || line.contains("->OFF"));
            if screen_off_transition {
                if !(tap_clock_active && line.contains("->DOZE")) {
                    tap_clock_active = false;
                    let master = is_aod_master_enabled();
                    let content = settings_get("Setting_AodSwitchEnable")
                        .map(|value| value == "1").unwrap_or(master);
                    fp_only_phase = power_state::hint_only_mode(master, content);
                }
                fp_panel_allowed = true;
            }

            // No settings subprocesses on the pickup callback. The mode was
            // synchronized at screen-off, and write_backlight performs the
            // single fresh power-state check before changing the panel.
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
                    write_backlight(if fp_only_phase { 0 } else { AOD_BL });
                }
            }

            // 6. SCREEN WAKE TO ON (Device awake / interactive)
            if line.contains("setScreenState changed:")
                && line.contains("->ON")
            {
                fp_panel_allowed = false;
                klog("SCREEN ON -> release FP brightness control");

                pending_energy_hide = false;
                let was_energy_hidden = energy_hide_active;
                energy_hide_active = false;

                if was_energy_hidden {
                    fp_only_phase = false;

                    // Restore AOD switch for next sleep cycle in background only if
                    // daemon temporarily hid it for power-saving timeout
                    thread::spawn(|| {
                        thread::sleep(Duration::from_millis(500));
                        if display_really_awake() {
                            settings_put_sync("Setting_AodSwitchEnable", "1");
                            settings_put_sync("rodin_aod_energy_hidden", "0");
                            klog("real wake -> AOD content restored after temporary energy hide");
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
    use super::{should_restore_panel_backlight, NO_PANEL_OVERRIDE};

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
        assert!(!should_restore_panel_backlight(Some(100), NO_PANEL_OVERRIDE, 72));
    }
}

