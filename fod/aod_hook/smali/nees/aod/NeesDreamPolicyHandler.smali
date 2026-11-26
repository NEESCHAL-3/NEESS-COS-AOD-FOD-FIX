.class public final Lnees/aod/NeesDreamPolicyHandler;
.super Ljava/lang/Object;
.implements Ljava/lang/reflect/InvocationHandler;

.field private final delegate:Ljava/lang/Object;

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
    if-eqz v1, :cond_call
    const/4 v0, 0x0
    return-object v0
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
