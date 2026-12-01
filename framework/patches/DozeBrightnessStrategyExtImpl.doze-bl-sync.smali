# Target: classes.dex -> com/android/server/display/brightness/strategy/DozeBrightnessStrategyExtImpl.smali
# Sync ColorOS DOZE brightness with nees_aodd's live ALS target via debug.nees.aod.doze_bl
# (0..8191 Oplus scale) so Seamless AOD does not latch backlight=231 (2937.712) in HWC/kernel.
.method public updateBrightness(F)F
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
.end method
