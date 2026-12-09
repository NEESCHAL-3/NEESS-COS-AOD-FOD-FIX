.class public final Lnees/aod/NeesDreamPolicyHandler;
.super Ljava/lang/Object;
.implements Ljava/lang/reflect/InvocationHandler;

.field private final delegate:Ljava/lang/Object;

.method public static native onFpTouchNative(Z)V
.end method

.method public constructor <init>(Ljava/lang/Object;)V
    .registers 2
    invoke-direct {p0}, Ljava/lang/Object;-><init>()V
    iput-object p1, p0, Lnees/aod/NeesDreamPolicyHandler;->delegate:Ljava/lang/Object;
    return-void
.end method

.method public invoke(Ljava/lang/Object;Ljava/lang/reflect/Method;[Ljava/lang/Object;)Ljava/lang/Object;
    .registers 6
    invoke-virtual {p2}, Ljava/lang/reflect/Method;->getName()Ljava/lang/String;
    move-result-object v0
    const-string v1, "onFpTouchDown"
    invoke-virtual {v1, v0}, Ljava/lang/String;->equals(Ljava/lang/Object;)Z
    move-result v1
    if-eqz v1, :cond_check_up
    :try_down
    const/4 v1, 0x1
    invoke-static {v1}, Lnees/aod/NeesDreamPolicyHandler;->onFpTouchNative(Z)V
    :try_down_end
    .catch Ljava/lang/Throwable; {:try_down .. :try_down_end} :catch_down
    :catch_down
    const/4 v0, 0x0
    return-object v0
    :cond_check_up
    const-string v1, "onFpTouchUp"
    invoke-virtual {v1, v0}, Ljava/lang/String;->equals(Ljava/lang/Object;)Z
    move-result v1
    if-eqz v1, :cond_check_wake
    :try_up
    const/4 v1, 0x0
    invoke-static {v1}, Lnees/aod/NeesDreamPolicyHandler;->onFpTouchNative(Z)V
    :try_up_end
    .catch Ljava/lang/Throwable; {:try_up .. :try_up_end} :catch_up
    :catch_up
    goto :cond_call
    :cond_check_wake
    const-string v1, "onWakingUpAnimationStart"
    invoke-virtual {v1, v0}, Ljava/lang/String;->equals(Ljava/lang/Object;)Z
    move-result v1
    if-eqz v1, :cond_call
    :try_wake
    const/4 v1, 0x0
    sput-boolean v1, Lcom/oplus/systemui/aod/display/SmoothTransitionController;->isGoingToSleep:Z
    iget-object v1, p0, Lnees/aod/NeesDreamPolicyHandler;->delegate:Ljava/lang/Object;
    check-cast v1, Lcom/oplus/systemui/aod/common/IDreamPolicy;
    invoke-interface {v1}, Lcom/oplus/systemui/aod/common/IDreamPolicy;->hideAodClock()V
    :try_wake_end
    .catch Ljava/lang/Throwable; {:try_wake .. :try_wake_end} :catch_wake
    :catch_wake
    :cond_call
    :try_start
    iget-object v0, p0, Lnees/aod/NeesDreamPolicyHandler;->delegate:Ljava/lang/Object;
    invoke-virtual {p2, v0, p3}, Ljava/lang/reflect/Method;->invoke(Ljava/lang/Object;[Ljava/lang/Object;)Ljava/lang/Object;
    move-result-object v0
    return-object v0
    :try_end
    .catch Ljava/lang/reflect/InvocationTargetException; {:try_start .. :try_end} :catch_ite
    :catch_ite
    move-exception v0
    invoke-virtual {v0}, Ljava/lang/reflect/InvocationTargetException;->getTargetException()Ljava/lang/Throwable;
    move-result-object v1
    if-eqz v1, :cond_rethrow
    throw v1
    :cond_rethrow
    throw v0
.end method
