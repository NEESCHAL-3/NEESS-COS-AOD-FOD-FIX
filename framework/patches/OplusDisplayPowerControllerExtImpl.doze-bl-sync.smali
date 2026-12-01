# Target: classes.dex -> com/android/server/display/OplusDisplayPowerControllerExtImpl.smali
# Override the hardcoded DOZE baseline (1.0 -> backlight=8 in Classic AOD, 2937.712 -> backlight=231
# in Seamless AOD) on primary display (displayId == 0) using debug.nees.aod.doze_bl when set (> 0).
# Ensures HWC and kernel mediatek_drm (panel_doze_disable / panel_set_lhbm_fod) already hold the
# live dynamic AOD brightness before PHYSICAL FOD DOWN, eliminating the 1-2 frame FOD flash.
.method public screenUpdateExt(IFFFFI)Landroid/util/Pair;
    .registers 12
    .param p1, "screenState"    # I
    .param p2, "oriBrightnessState"    # F
    .param p3, "sdrBrightnessState"    # F
    .param p4, "screenBrightness"    # F
    .param p5, "colorFadeLevel"    # F
    .param p6, "displayId"    # I
    .annotation system Ldalvik/annotation/Signature;
        value = {
            "(IFFFFI)",
            "Landroid/util/Pair<",
            "Ljava/lang/Float;",
            "Ljava/lang/Float;",
            ">;"
        }
    .end annotation

    .line 1264
    invoke-direct {p0, p1}, Lcom/android/server/display/OplusDisplayPowerControllerExtImpl;->isDozeState(I)Z

    move-result v0

    if-eqz v0, :cond_4c

    invoke-static {}, Lcom/android/server/display/config/global/OplusDisplayGlobalConfig;->getInstance()Lcom/android/server/display/config/global/OplusDisplayGlobalConfig;

    move-result-object v0

    invoke-virtual {v0}, Lcom/android/server/display/config/global/OplusDisplayGlobalConfig;->isPanoramicAodSupport()Z

    move-result v0

    if-eqz v0, :cond_11

    goto :goto_4c

    .line 1268
    :cond_11
    if-nez p6, :cond_nees_skip

    const-string v0, "debug.nees.aod.doze_bl"

    const/4 v1, 0x0

    invoke-static {v0, v1}, Landroid/os/SystemProperties;->getInt(Ljava/lang/String;I)I

    move-result v0

    if-lez v0, :cond_nees_skip

    int-to-float v0, v0

    move v1, v0

    goto :goto_27

    :cond_nees_skip
    invoke-direct {p0, p6}, Lcom/android/server/display/OplusDisplayPowerControllerExtImpl;->shouldUseCurrentBrightness(I)Z

    move-result v0

    if-eqz v0, :cond_1a

    iget v0, p0, Lcom/android/server/display/OplusDisplayPowerControllerExtImpl;->mCurrentBrightness:F

    goto :goto_1c

    :cond_1a
    sget v0, Lcom/android/server/display/OplusDisplayPowerControllerExtImpl;->AOD_BRIGHTNESS:F

    .line 1269
    .local v0, "tmpBrightnessState":F
    :goto_1c
    invoke-direct {p0, p6}, Lcom/android/server/display/OplusDisplayPowerControllerExtImpl;->shouldUseCurrentBrightness(I)Z

    move-result v1

    if-eqz v1, :cond_25

    iget v1, p0, Lcom/android/server/display/OplusDisplayPowerControllerExtImpl;->mCurrentSdrBrightness:F

    goto :goto_27

    :cond_25
    sget v1, Lcom/android/server/display/OplusDisplayPowerControllerExtImpl;->AOD_BRIGHTNESS:F

    .line 1270
    .local v1, "tmpSdrBrightnessState":F
    :goto_27
    iget-object v2, p0, Lcom/android/server/display/OplusDisplayPowerControllerExtImpl;->TAG:Ljava/lang/String;

    new-instance v3, Ljava/lang/StringBuilder;

    invoke-direct {v3}, Ljava/lang/StringBuilder;-><init>()V

    const-string v4, "add for debug Aod brightness set "

    invoke-virtual {v3, v4}, Ljava/lang/StringBuilder;->append(Ljava/lang/String;)Ljava/lang/StringBuilder;

    move-result-object v3

    invoke-virtual {v3, v0}, Ljava/lang/StringBuilder;->append(F)Ljava/lang/StringBuilder;

    move-result-object v3

    invoke-virtual {v3}, Ljava/lang/StringBuilder;->toString()Ljava/lang/String;

    move-result-object v3

    invoke-static {v2, v3}, Lcom/android/server/display/feature/ambience/utils/AmbienceLog;->f(Ljava/lang/String;Ljava/lang/String;)V

    .line 1271
    invoke-static {v0}, Ljava/lang/Float;->valueOf(F)Ljava/lang/Float;

    move-result-object v2

    invoke-static {v1}, Ljava/lang/Float;->valueOf(F)Ljava/lang/Float;

    move-result-object v3

    invoke-static {v2, v3}, Landroid/util/Pair;->create(Ljava/lang/Object;Ljava/lang/Object;)Landroid/util/Pair;

    move-result-object v2

    return-object v2

    .line 1265
    .end local v0    # "tmpBrightnessState":F
    .end local v1    # "tmpSdrBrightnessState":F
    :cond_4c
    :goto_4c
    invoke-static {p2}, Ljava/lang/Float;->valueOf(F)Ljava/lang/Float;

    move-result-object v0

    invoke-static {p3}, Ljava/lang/Float;->valueOf(F)Ljava/lang/Float;

    move-result-object v1

    invoke-static {v0, v1}, Landroid/util/Pair;->create(Ljava/lang/Object;Ljava/lang/Object;)Landroid/util/Pair;

    move-result-object v0

    return-object v0
.end method
