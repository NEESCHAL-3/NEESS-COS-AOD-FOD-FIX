# Changelog

## 2026-12-09 - Reproducible Android AOD hook build

- Compile and embed the SystemUI hook and injector during the Cargo Android
  build instead of linking a missing local `libnees_inject.a` archive.
- Link the embedded hook's C++ runtime statically and configure NDK C++ and
  archive tools in the build script. Refresh the bundled AOD daemon.

## 2026-11-30 - Lock transition guard, vendor FOD properties, and `system/my_product` layout

- Skip `WAKEUP_TIME` broadcasts in `request_coloros_aod_show()` (`aod/src/main.rs`) while the display is still `ON` during lock transitions to prevent clock and battery overlap in Seamless and Full-Screen AOD (`557060f`).
- Move `my_product` FOD feature configuration into `system/my_product/etc/extension/com.oplus.oplus-feature.rodin_fod.xml` and remove the duplicate feature XML file (`557060f`).
- Document `persist.sys.block.fingerprint=false`, `persist.oplus.display.FingerprintHideAOD.disable=1`, `persist.vendor.fingerprint.optical.iconsize=196`, and `persist.vendor.fingerprint.optical.iconlocation=278` under `Vendor Properties` in `INSTALLATION.md` (`557060f`).

## 2026-11-30 - AOD brightness stabilization, panel glide serialization, and HBM/DT2W fixes

- Stabilize Seamless and Full-Screen AOD dynamic brightness using a multi-sample ALS filter and startup race fix (`26ebf37`).
- Serialize panel glides and rescues with `PANEL_GLIDE_LOCK` to eliminate AOD transition flickering (`26ebf37`).
- Add HBM sync, fix service `211` response handling, and add proximity hide/resume handling with `WAKEUP_TIME` rescue and `ITouchFeature` DT2W (mode `14`) restore (`26ebf37`).
- Smooth `OFF -> DOZE` fade-in and fade-out curves synced with `SystemUI` animations, clean compiler warnings in `nees-rodin-aodd`, and update `librodin_fp_compat.so` (`26ebf37`).

## 2026-11-23 to 2026-11-27 - Dynamic ALS AOD, SystemUI hook, chop/DT2W, and Seamless AOD fixes

- Add Seamless AOD dynamic brightness via cached `Setting_Aod_ShowWallpaper` and move `fingerprint_disable_dimlayer` feature config (`4e93cc4`).
- Embed `memfd` SystemUI hook, add kernel `fod_press_status` lock, fix Full-Screen AOD flicker, and disable FOD DimLayer (`10552ba`).
- Refine alternating Chop detector, adaptive smooth AOD ALS, and power usage (`72a0a59`).
- Add DOZE-safe AOD light, chop wakeup, Oplus step bridge, and dynamic AOD brightness (`fdb70ec`).
- Add dynamic ALS-driven AOD brightness and smooth `210ms` `OFF -> DOZE` fade-in (`5b5520b`, `30bd764`).
- Scope FOD hint backlight to `fp_only_phase`, speed up `DOZE` recovery, and complete AOD notifications, Edge Lighting, FOD tap hooks, and blind unlock (`bc0532b`, `4c2ed75`).

## 2026-11-07 to 2026-11-08 - Brightness, FOD, and DT2W proximity recovery fixes

- Recover DT2W proximity lock on screen wake (`83486f8`).
- Stabilize AOD, FOD, and fingerprint brightness (`0394f8c`).
- Revert stale AOD brightness write cancellation after fingerprint and wake events (`b6881fa`).

## 2026-11-05 - Fingerprint completion and ROM signing

- Keep fingerprint capture disarmed after successful authentication across Goodix/Jiiov sensors and Goodix/FocalTech touch variants until a new lock or biometric operation.
- Remove the synthetic post-success press and delayed finger-up timer; forward physical lift events immediately.
- Prepare capture before dispatching the real HAL operation, so an immediate success callback cannot be followed by a stale re-arm.
- Check the native Xiaomi extension reply status when changing capture conditions.
- Align the bundled verifier with the maintained signing key. Re-sign the final installed components after updating either binary.

## 2026-11-05 - Custom fingerprint icons

- Fix custom fingerprint icons saving in Settings but showing the default on the lock screen.
- Preserve saved images across reboot and assign native icon storage to each user’s SystemUI UID.
- Repair the conflicting performance init directory permission without making the directory world-writable.

## 2026-09-27 - Jiiov FOD idle-touch fix

- On Jiiov FOD, disarm idle screen-on fingerprint touch after unlock to prevent stray LHBM illumination; re-arm for screen-off use or a new biometric operation. Goodix FOD retains its previous behavior.
- Update the tracked Rodin FOD library to the tested build. Installed SHA-256: `b6f4f8cee751d122bd5fe04455584e629d497fcc8d7bc8ebefb9d29e29bc20d1`.
- Refresh the NEES4 signature for the current sensor HAL, AOD daemon, FOD library, and system property file on the installed ROM; verification passes after reboot.

## 2026-09-27 - Rodin AOD Doze overlay source

- Reconstructed the static framework RRO source from the installed `/vendor/overlay/RodinAodDozeOverlay.apk` and included the known-working APK in the ROM bake inputs.
- Bake the overlay into `/vendor/overlay/` and label it `vendor_overlay_file`.
- Confirmed `config_dozeComponent` and `config_displayLightSensorType` are mapped. The APK's `config_dozeAfterScreenOff` has no matching resource in the current framework, so it is not active.

## 2026-09-27 - Rodin FOD hardware compatibility

- Confirmed FOD operation on a Rodin unit with a Jiiov fingerprint sensor using the current build.
- Documented touchscreen controller and FOD sensor as separate hardware components: Goodix or FocalTech touch, and Goodix or Jiiov FOD. No Jiiov-specific source branch was required.

## 2026-09-27 - Rise to wake on Rodin ColorOS

- Route ColorOS tilt sensor requests to Xiaomi pickup with the required batch-before-activate sequence.
- Deliver pickup events as tilt value `0` so `ScreenOffGestureService` wakes the display on gentle lifts.
- Preserve native FOD, AOD, significant motion, and hand sensor requests and events, keeping the screen-off fingerprint hint functional.
- Update the tracked `vendor/lib64/hw/sensors.mt6899.so` used by `bake_into_rom.sh` to the tested build.
- Tested three consecutive gentle lock-and-lift cycles on the installed vendor HAL.
- Installed sensor HAL SHA-256: `f9e74b38b50cd06f1764e95fb4de79852a3e1301a61024d564111afbbca3d14f`.

## NEES4 V2 - final tested development state

### Added

- shared NEES4 signed authorization
- volatile `sys.nees4.authorized` handoff
- asynchronous DisplayPanelFeature registration
- unauthorized FOD pass-through behavior
- pending physical FOD DOWN replay
- physical UP cleanup while listener is disabled

### Fixed

- immediate-lock FOD dead state
- stale physical-down/session state
- post-unlock over-brightness
- all-day AOD capability negotiation
- startup failure caused by fork/exec verification inside `mfp-daemon`

### Tested hashes

```text
AOD_DAEMON_SHA256=3e48477816c5025027c5eace3e4e874ad81650aa105a4e4579ee3f6082329a1a
FOD_COMPAT_SHA256=e0e74932acc4eb79345343aa77f40c965a92606098e2f3b11229e4b348aeaffa
SENSOR_HAL_SHA256=4f21537899e0ad9bd6de3722d77172c63f82c0a1ce831f2f88468588b68f6cb8
SYSTEM_BUILD_PROP_SHA256=428572644483493dbacd16a278666a2b3e5be4e4756c80fbad4e07128706169e
```
