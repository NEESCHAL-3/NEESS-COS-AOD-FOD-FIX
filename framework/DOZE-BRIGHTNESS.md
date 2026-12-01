# Rodin DOZE Brightness Sync Patch (`oplus-services.jar`)

## Root Cause

On Xiaomi Rodin (`mediatek_drm` / `mi_display`) running ColorOS:

1. `nees_aodd` writes dynamic ALS-driven AOD brightness directly to `/sys/devices/virtual/mi_display/disp_feature/disp-DSI-0/backlight` while `DisplayPowerState` / `hwcomposer` still holds the framework's DOZE baseline:
   - **Classic AOD:** `OplusDisplayPowerControllerExtImpl.screenUpdateExt()` forces `AOD_BRIGHTNESS = 1.0` (`ro.oplus.display.aod.brightness`), which `hwcomposer` maps to `backlight=8`.
   - **Seamless AOD:** `OplusWorkShopAODLightController` passes `91 / 255.0f` (`2937.712`), which `hwcomposer` maps to `backlight=231`.
2. On `PHYSICAL FOD DOWN` (`mode:1 -> mode:2`), kernel `panel_doze_disable` executes `lcm_setbacklight_cmdq(bl_level)` and `panel_set_lhbm_fod` computes LHBM alpha using that cached `bl_level` (`8` or `231`), causing a visible 1–2 frame dip/flash before any userspace guard can rewrite sysfs.

## Framework Patch

`nees_aodd` already publishes its gamma-mapped Oplus brightness (`0..8191`) to system property `debug.nees.aod.doze_bl` via `sync_doze_bl_prop()`.

Patch two methods in `/system/framework/oplus-services.jar` (`classes.dex`):

1. `com/android/server/display/brightness/strategy/DozeBrightnessStrategyExtImpl.updateBrightness(F)F`  
   Reference: [DozeBrightnessStrategyExtImpl.doze-bl-sync.smali](patches/DozeBrightnessStrategyExtImpl.doze-bl-sync.smali)
2. `com/android/server/display/OplusDisplayPowerControllerExtImpl.screenUpdateExt(IFFFFI)Landroid/util/Pair;`  
   Reference: [OplusDisplayPowerControllerExtImpl.doze-bl-sync.smali](patches/OplusDisplayPowerControllerExtImpl.doze-bl-sync.smali)

Both methods read `SystemProperties.getInt("debug.nees.aod.doze_bl", 0)` and fall back to stock ColorOS behavior whenever the property is unset or `<= 0` (and `screenUpdateExt` only applies on primary `displayId == 0` in DOZE states).

## Applying the Patch

```bash
baksmali d classes.dex -o smali_c1
python3 framework/tools/patch_rodin_doze_bl.py smali_c1
smali a smali_c1 -o classes.dex
```

Repack `classes.dex` into `oplus-services.jar` keeping all `classes*.dex` entries **uncompressed (`ZIP_STORED`)** as required by ART.
