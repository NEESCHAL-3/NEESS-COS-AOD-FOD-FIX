.class public final Lnees/aod/NeesPowerBlockCallback;
.super Lcom/android/keyguard/KeyguardUpdateMonitorCallback;
.implements Ljava/lang/Runnable;

.field private final delegate:Lcom/android/keyguard/KeyguardUpdateMonitorCallback;
.field private final stc:Lcom/oplus/systemui/aod/display/SmoothTransitionController;
.field private final kum:Lcom/android/keyguard/KeyguardUpdateMonitor;
.field private final pbc:Lcom/oplus/keyguard/OplusPowerBlockController;

.method public constructor <init>(Lcom/android/keyguard/KeyguardUpdateMonitorCallback;Lcom/oplus/systemui/aod/display/SmoothTransitionController;Lcom/android/keyguard/KeyguardUpdateMonitor;Lcom/oplus/keyguard/OplusPowerBlockController;)V
    .registers 5
    invoke-direct {p0}, Lcom/android/keyguard/KeyguardUpdateMonitorCallback;-><init>()V
    iput-object p1, p0, Lnees/aod/NeesPowerBlockCallback;->delegate:Lcom/android/keyguard/KeyguardUpdateMonitorCallback;
    iput-object p2, p0, Lnees/aod/NeesPowerBlockCallback;->stc:Lcom/oplus/systemui/aod/display/SmoothTransitionController;
    iput-object p3, p0, Lnees/aod/NeesPowerBlockCallback;->kum:Lcom/android/keyguard/KeyguardUpdateMonitor;
    iput-object p4, p0, Lnees/aod/NeesPowerBlockCallback;->pbc:Lcom/oplus/keyguard/OplusPowerBlockController;
    return-void
.end method

.method public run()V
    .registers 3
    :try_start
    iget-object v0, p0, Lnees/aod/NeesPowerBlockCallback;->kum:Lcom/android/keyguard/KeyguardUpdateMonitor;
    iget-object v1, p0, Lnees/aod/NeesPowerBlockCallback;->delegate:Lcom/android/keyguard/KeyguardUpdateMonitorCallback;
    invoke-virtual {v0, v1}, Lcom/android/keyguard/KeyguardUpdateMonitor;->removeCallback(Lcom/android/keyguard/KeyguardUpdateMonitorCallback;)V
    invoke-virtual {v0, p0}, Lcom/android/keyguard/KeyguardUpdateMonitor;->registerCallback(Lcom/android/keyguard/KeyguardUpdateMonitorCallback;)V
    :try_end
    .catch Ljava/lang/Throwable; {:try_start .. :try_end} :catch_all
    :catch_all
    return-void
.end method

.method public onBiometricAcquired(Landroid/hardware/biometrics/BiometricSourceType;I)V
    .registers 4
    iget-object v0, p0, Lnees/aod/NeesPowerBlockCallback;->delegate:Lcom/android/keyguard/KeyguardUpdateMonitorCallback;
    invoke-virtual {v0, p1, p2}, Lcom/android/keyguard/KeyguardUpdateMonitorCallback;->onBiometricAcquired(Landroid/hardware/biometrics/BiometricSourceType;I)V
    return-void
.end method

.method public onBiometricAuthFailed(Landroid/hardware/biometrics/BiometricSourceType;)V
    .registers 3
    iget-object v0, p0, Lnees/aod/NeesPowerBlockCallback;->delegate:Lcom/android/keyguard/KeyguardUpdateMonitorCallback;
    invoke-virtual {v0, p1}, Lcom/android/keyguard/KeyguardUpdateMonitorCallback;->onBiometricAuthFailed(Landroid/hardware/biometrics/BiometricSourceType;)V
    return-void
.end method

.method public onBiometricError(ILjava/lang/String;Landroid/hardware/biometrics/BiometricSourceType;)V
    .registers 5
    iget-object v0, p0, Lnees/aod/NeesPowerBlockCallback;->delegate:Lcom/android/keyguard/KeyguardUpdateMonitorCallback;
    invoke-virtual {v0, p1, p2, p3}, Lcom/android/keyguard/KeyguardUpdateMonitorCallback;->onBiometricError(ILjava/lang/String;Landroid/hardware/biometrics/BiometricSourceType;)V
    return-void
.end method

.method public onDreamingStateChanged(Z)V
    .registers 3
    iget-object v0, p0, Lnees/aod/NeesPowerBlockCallback;->delegate:Lcom/android/keyguard/KeyguardUpdateMonitorCallback;
    invoke-virtual {v0, p1}, Lcom/android/keyguard/KeyguardUpdateMonitorCallback;->onDreamingStateChanged(Z)V
    return-void
.end method

.method public onKeyguardVisibilityChanged(Z)V
    .registers 3
    iget-object v0, p0, Lnees/aod/NeesPowerBlockCallback;->delegate:Lcom/android/keyguard/KeyguardUpdateMonitorCallback;
    invoke-virtual {v0, p1}, Lcom/android/keyguard/KeyguardUpdateMonitorCallback;->onKeyguardVisibilityChanged(Z)V
    return-void
.end method

.method public onUdfpsPointerDownOrUp(Z)V
    .registers 3
    if-eqz p1, :cond_forward
    iget-object v0, p0, Lnees/aod/NeesPowerBlockCallback;->stc:Lcom/oplus/systemui/aod/display/SmoothTransitionController;
    if-eqz v0, :cond_forward
    invoke-virtual {v0}, Lcom/oplus/systemui/aod/display/SmoothTransitionController;->isWorkShopAod()Z
    move-result v0
    if-eqz v0, :cond_forward
    return-void
    :cond_forward
    iget-object v0, p0, Lnees/aod/NeesPowerBlockCallback;->delegate:Lcom/android/keyguard/KeyguardUpdateMonitorCallback;
    invoke-virtual {v0, p1}, Lcom/android/keyguard/KeyguardUpdateMonitorCallback;->onUdfpsPointerDownOrUp(Z)V
    return-void
.end method
