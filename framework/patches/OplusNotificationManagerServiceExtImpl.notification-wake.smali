# Target: classes.dex -> com/android/server/notification/OplusNotificationManagerServiceExtImpl.smali
# Unconditionally log onNotificationEnqueued so nees_aodd receives every enqueued notification
# for Seamless/Classic AOD wake and Edge Lighting without touching SystemUI.
.method public onNotificationEnqueued(Landroid/service/notification/StatusBarNotification;I)V
    .registers 4
    .param p1, "sbn"    # Landroid/service/notification/StatusBarNotification;
    .param p2, "userId"    # I

    .line 1669
    invoke-static {}, Lcom/android/server/safedetect/OplusSafeDetectNotificationDispatcher;->getInstance()Lcom/android/server/safedetect/OplusSafeDetectNotificationDispatcher;

    move-result-object v0

    invoke-virtual {v0, p1, p2}, Lcom/android/server/safedetect/OplusSafeDetectNotificationDispatcher;->onNotificationEnqueued(Landroid/service/notification/StatusBarNotification;I)V

    .line 1670
    invoke-static {}, Lcom/android/server/networkscene/OplusNetworkSceneNotificationManager;->getInstance()Lcom/android/server/networkscene/OplusNetworkSceneNotificationManager;

    move-result-object v0

    invoke-virtual {v0, p1}, Lcom/android/server/networkscene/OplusNetworkSceneNotificationManager;->onNotificationEnqueued(Landroid/service/notification/StatusBarNotification;)V

    .line 1671
    return-void
.end method
