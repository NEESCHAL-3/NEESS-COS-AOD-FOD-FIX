#!/usr/bin/env python3
"""Sync ColorOS oplus-services.jar DOZE brightness with nees_aodd via debug.nees.aod.doze_bl.

Eliminates the Classic AOD dip (backlight=8) and Seamless AOD spike (backlight=231) that
mediatek_drm panel_doze_disable / panel_set_lhbm_fod otherwise restore on PHYSICAL FOD DOWN.
"""
import argparse
import os
from pathlib import Path
import re
import shutil

PROP = "debug.nees.aod.doze_bl"
DBS_CLASS = "com/android/server/display/brightness/strategy/DozeBrightnessStrategyExtImpl"
DPC_CLASS = "com/android/server/display/OplusDisplayPowerControllerExtImpl"

DBS_PATCH = """.method public updateBrightness(F)F
    .registers 4
    .param p1, "brightnessFloat"    # F

    const-string v0, "debug.nees.aod.doze_bl"

    const/4 v1, 0x0

    invoke-static {v0, v1}, Landroid/os/SystemProperties;->getInt(Ljava/lang/String;I)I

    move-result v0

    if-lez v0, :cond_default

    int-to-float v0, v0

    return v0

    :cond_default
    .line 38
    iget v0, p0, Lcom/android/server/display/brightness/strategy/DozeBrightnessStrategyExtImpl;->mScreenBrightnessNormalMaximum:F

    mul-float/2addr v0, p1

    .line 39
    .local v0, "oplusBrightness":F
    return v0
.end method"""


def patch_dbs(text: str, label: str) -> str:
    if PROP in text:
        return text
    pattern = re.compile(
        r"^\.method public updateBrightness\(F\)F\n.*?^\.end method",
        re.M | re.S,
    )
    matches = list(pattern.finditer(text))
    if len(matches) != 1:
        raise ValueError(f"{label}: expected 1 updateBrightness(F)F, found {len(matches)}")
    return pattern.sub(lambda _: DBS_PATCH, text, count=1)


def patch_dpc(text: str, label: str) -> str:
    if PROP in text:
        return text
    method_pat = re.compile(
        r"(^\.method public screenUpdateExt\(IFFFFI\)Landroid/util/Pair;\n)(.*?)(^\.end method)",
        re.M | re.S,
    )
    matches = list(method_pat.finditer(text))
    if len(matches) != 1:
        raise ValueError(f"{label}: expected 1 screenUpdateExt, found {len(matches)}")
    m = matches[0]
    body = m.group(2)

    # Locate the first shouldUseCurrentBrightness(I)Z call and the final log label (:goto_27)
    anchor = "invoke-direct {p0, p6}, Lcom/android/server/display/OplusDisplayPowerControllerExtImpl;->shouldUseCurrentBrightness(I)Z"
    if anchor not in body:
        raise ValueError(f"{label}: could not locate shouldUseCurrentBrightness anchor in screenUpdateExt")
    log_label_match = re.search(
        r"(:\S+)\s+iget-object v2, p0, Lcom/android/server/display/OplusDisplayPowerControllerExtImpl;->TAG:Ljava/lang/String;",
        body,
    )
    if not log_label_match:
        raise ValueError(f"{label}: could not locate TAG log label in screenUpdateExt")
    log_label = log_label_match.group(1)

    inject = (
        "if-nez p6, :cond_nees_skip\n\n"
        f'    const-string v0, "{PROP}"\n\n'
        "    const/4 v1, 0x0\n\n"
        "    invoke-static {v0, v1}, Landroid/os/SystemProperties;->getInt(Ljava/lang/String;I)I\n\n"
        "    move-result v0\n\n"
        "    if-lez v0, :cond_nees_skip\n\n"
        "    int-to-float v0, v0\n\n"
        "    move v1, v0\n\n"
        f"    goto {log_label}\n\n"
        "    :cond_nees_skip\n"
        f"    {anchor}"
    )
    new_body = body.replace(anchor, inject, 1)
    return text[: m.start(2)] + new_body + text[m.end(2) :]


def find_smali(root: Path, cls: str) -> Path:
    matches = [
        p
        for p in root.rglob(cls.rsplit("/", 1)[1] + ".smali")
        if p.as_posix().endswith(cls + ".smali")
    ]
    if len(matches) != 1:
        raise SystemExit(f"Expected exactly 1 {cls}.smali under {root}, found {len(matches)}")
    return matches[0]


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "smali_root",
        type=Path,
        help="Root containing the extracted oplus-services.jar smali directories",
    )
    parser.add_argument("--dry-run", action="store_true")
    args = parser.parse_args()

    targets = [
        (find_smali(args.smali_root, DBS_CLASS), patch_dbs),
        (find_smali(args.smali_root, DPC_CLASS), patch_dpc),
    ]
    planned = []
    for path, fn in targets:
        original = path.read_text()
        planned.append((path, original, fn(original, str(path))))

    for path, original, updated in planned:
        if original == updated:
            print(f"Already patched: {path}")
        elif args.dry_run:
            print(f"Would patch: {path}")
        else:
            backup = path.with_suffix(path.suffix + ".pre-rodin-doze-bl")
            if not backup.exists():
                shutil.copy2(path, backup)
            tmp = path.with_suffix(path.suffix + ".rodin-new")
            tmp.write_text(updated)
            shutil.copystat(path, tmp)
            os.replace(tmp, path)
            print(f"Patched: {path}")


if __name__ == "__main__":
    main()
