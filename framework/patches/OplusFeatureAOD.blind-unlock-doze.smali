# Target: classes2.dex -> com/android/server/power/OplusFeatureAOD.smali
# Allow Doze when mFingerprintUnlockswitch == 1 even if mFingerprintUnlock (show_fingerprint_when_screen_off) == 0,
# without touching SystemUI or modifying Setting_AodSwitchEnable.
.method public isShouldGoAod()Z
    .registers 4

    const/4 v0, 0x0

    iget v1, p0, Lcom/android/server/power/OplusFeatureAOD;->mAodUserSetEnable:I

    const/4 v2, 0x1

    if-eq v1, v2, :cond_11

    iget v1, p0, Lcom/android/server/power/OplusFeatureAOD;->mFingerprintUnlockswitch:I

    if-eq v1, v2, :cond_11

    iget v1, p0, Lcom/android/server/power/OplusFeatureAOD;->mZenAodUserSetEnable:I

    if-ne v1, v2, :cond_f

    goto :goto_11

    :cond_f
    const/4 v0, 0x0

    goto :goto_12

    :cond_11
    :goto_11
    const/4 v0, 0x1

    :goto_12
    return v0
.end method
