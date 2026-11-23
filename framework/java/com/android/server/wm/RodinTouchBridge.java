package com.android.server.wm;

import android.os.IBinder;
import android.os.Parcel;
import android.util.Log;
import android.hardware.Sensor;
import android.hardware.SensorEvent;
import android.hardware.SensorEventListener;
import android.hardware.SensorManager;
import android.hardware.display.DisplayManager;
import android.view.Display;
import android.os.PowerManager;
import android.os.HandlerThread;
import android.content.Context;
import android.content.BroadcastReceiver;
import android.content.Intent;
import android.content.IntentFilter;
import android.database.ContentObserver;
import android.os.Handler;
import android.os.Looper;
import android.provider.Settings;

/** Routes the existing ColorOS double-tap node request to Rodin's touch HAL. */
public final class RodinTouchBridge {
    public static final int UNHANDLED = Integer.MIN_VALUE;
    private static final String SERVICE = "vendor.xiaomi.hw.touchfeature.ITouchFeature/default";
    private static final String DESCRIPTOR = "vendor.xiaomi.hw.touchfeature.ITouchFeature";
    private static final String PREFERENCE = "oplus_customize_gesture_double_touch";
    private static Context sContext;
    private static SensorManager sSensors;
    private static Sensor sProximity;
    private static DisplayManager sDisplayManager;
    private static PowerManager sPowerManager;
    private static Handler sRecoveryHandler;
    private static volatile boolean sScreenOff;
    private static boolean sProximityListening;
    private static final Runnable APPLY_SELECTED_MODE = RodinTouchBridge::applySelectedMode;
    private static final SensorEventListener PROXIMITY_RECOVERY = new SensorEventListener() {
        @Override public void onAccuracyChanged(Sensor sensor, int accuracy) {}
        @Override public void onSensorChanged(SensorEvent event) {
            if (!sScreenOff || !selected() || event == null || event.values.length == 0) return;
            float distance = event.values[0];
            float threshold = Math.min(event.sensor.getMaximumRange(), 5.0f);
            boolean far = Float.isFinite(distance) && threshold > 0.0f && distance >= threshold;
            Log.i("RodinTouchBridge", "DT2W proximity recovery far=" + far + " distance=" + distance);
            Handler handler = sRecoveryHandler;
            if (handler == null) return;
            handler.removeCallbacks(APPLY_SELECTED_MODE);
            if (far) {
                // ColorOS releases its proximity lock asynchronously. Recheck
                // after its own callback has completed; never bypass that lock.
                handler.postDelayed(APPLY_SELECTED_MODE, 150);
                handler.postDelayed(APPLY_SELECTED_MODE, 500);
                handler.postDelayed(APPLY_SELECTED_MODE, 1200);
                handler.postDelayed(APPLY_SELECTED_MODE, 2200);
                handler.postDelayed(APPLY_SELECTED_MODE, 4000);
                handler.postDelayed(APPLY_SELECTED_MODE, 6000);
            } else {
                handler.post(APPLY_SELECTED_MODE);
            }
        }
    };
    private RodinTouchBridge() {}

    public static synchronized void initialize(Context context) {
        if (context == null || sContext != null) return;
        sContext = context;
        sSensors = context.getSystemService(SensorManager.class);
        sDisplayManager = context.getSystemService(DisplayManager.class);
        sPowerManager = context.getSystemService(PowerManager.class);
        if (sSensors != null) {
            sProximity = sSensors.getDefaultSensor(Sensor.TYPE_PROXIMITY, true);
            if (sProximity == null) {
                sProximity = sSensors.getDefaultSensor(Sensor.TYPE_PROXIMITY);
                Log.w("RodinTouchBridge", "No wake-up proximity sensor; using the normal proximity sensor for recovery");
            }
        }
        HandlerThread recoveryThread = new HandlerThread("RodinTouchRecovery");
        recoveryThread.start();
        sRecoveryHandler = new Handler(recoveryThread.getLooper());
        Handler handler = new Handler(Looper.getMainLooper());
        ContentObserver observer = new ContentObserver(handler) {
            @Override public void onChange(boolean selfChange) {
                Handler recovery = sRecoveryHandler;
                if (recovery != null) recovery.post(APPLY_SELECTED_MODE);
                else applySelectedMode();
            }
        };
        context.getContentResolver().registerContentObserver(
                Settings.Secure.getUriFor(PREFERENCE), false, observer);
        IntentFilter filter = new IntentFilter(Intent.ACTION_BOOT_COMPLETED);
        filter.addAction(Intent.ACTION_SCREEN_ON);
        filter.addAction(Intent.ACTION_SCREEN_OFF);
        context.registerReceiver(new BroadcastReceiver() {
            @Override public void onReceive(Context context, Intent intent) {
                String action = intent != null ? intent.getAction() : null;
                if (Intent.ACTION_SCREEN_ON.equals(action)) {
                    sScreenOff = false;
                    stopProximityRecovery();
                    applyScreenOnRequest();
                    scheduleSelectedModeRecheck();
                } else {
                    sScreenOff = Intent.ACTION_SCREEN_OFF.equals(action);
                    if (sScreenOff) startProximityRecovery();
                    applySelectedMode();
                    if (sScreenOff) scheduleSelectedModeRecheck();
                }
            }
        }, filter, Context.RECEIVER_NOT_EXPORTED);
        if (sDisplayManager != null) {
            sDisplayManager.registerDisplayListener(new DisplayManager.DisplayListener() {
                @Override public void onDisplayAdded(int displayId) { }
                @Override public void onDisplayRemoved(int displayId) { }
                @Override public void onDisplayChanged(int displayId) {
                    if (displayId == Display.DEFAULT_DISPLAY) syncScreenStateFromDisplay();
                }
            }, sRecoveryHandler);
            sRecoveryHandler.post(RodinTouchBridge::syncScreenStateFromDisplay);
        }
        handler.post(RodinTouchBridge::applySelectedMode);
        Log.i("RodinTouchBridge", "Watching the ColorOS double-tap preference and display DOZE transitions");
        RodinAodTapBridge.initialize(context);
    }

    private static void syncScreenStateFromDisplay() {
        DisplayManager displays = sDisplayManager;
        PowerManager power = sPowerManager;
        if (displays == null || power == null) return;
        Display display = displays.getDisplay(Display.DEFAULT_DISPLAY);
        if (display == null) return;

        int state = display.getState();
        boolean dozingOrOff = state == Display.STATE_OFF
                || state == Display.STATE_DOZE
                || state == Display.STATE_DOZE_SUSPEND;
        if (dozingOrOff && !sScreenOff) {
            sScreenOff = true;
            startProximityRecovery();
            applySelectedMode();
            scheduleSelectedModeRecheck();
            Log.i("RodinTouchBridge", "Display returned to OFF/DOZE state=" + state
                    + "; DT2W recovery armed after fingerprint/display transition");
        } else if (state == Display.STATE_ON && power.isInteractive() && sScreenOff) {
            sScreenOff = false;
            stopProximityRecovery();
            applyScreenOnRequest();
            scheduleSelectedModeRecheck();
            Log.i("RodinTouchBridge", "Display became interactive; proximity recovery stopped");
        }
    }

    private static void scheduleSelectedModeRecheck() {
        Handler handler = sRecoveryHandler;
        if (handler == null) return;
        handler.removeCallbacks(APPLY_SELECTED_MODE);
        // Fingerprint failure can release ColorOS' proximity lock later than the
        // normal screen-off callback. Retry for a bounded 8.5 seconds; each retry
        // still checks skipNodeFileWrite() before enabling Xiaomi mode 14.
        handler.postDelayed(APPLY_SELECTED_MODE, 200);
        handler.postDelayed(APPLY_SELECTED_MODE, 500);
        handler.postDelayed(APPLY_SELECTED_MODE, 1000);
        handler.postDelayed(APPLY_SELECTED_MODE, 1800);
        handler.postDelayed(APPLY_SELECTED_MODE, 3000);
        handler.postDelayed(APPLY_SELECTED_MODE, 4500);
        handler.postDelayed(APPLY_SELECTED_MODE, 6500);
        handler.postDelayed(APPLY_SELECTED_MODE, 8500);
    }

    private static void startProximityRecovery() {
        if (sSensors == null || sProximity == null || sProximityListening) return;
        sProximityListening = sSensors.registerListener(
                PROXIMITY_RECOVERY, sProximity, SensorManager.SENSOR_DELAY_NORMAL, sRecoveryHandler);
        Log.i("RodinTouchBridge", "DT2W proximity recovery listener registered=" + sProximityListening
                + " wakeUpSensor=" + sProximity.isWakeUpSensor());
    }

    private static void stopProximityRecovery() {
        if (sSensors != null && sProximityListening) {
            sSensors.unregisterListener(PROXIMITY_RECOVERY);
        }
        sProximityListening = false;
        Handler handler = sRecoveryHandler;
        if (handler != null) handler.removeCallbacks(APPLY_SELECTED_MODE);
    }

    private static boolean selected() {
        return sContext != null && Settings.Secure.getInt(
                sContext.getContentResolver(), PREFERENCE, 0) != 0;
    }

    private static boolean isColorOsProximityLocked() throws Exception {
        Class<?> cls = Class.forName(
                "com.android.server.input.ColorTouchNodeController");
        Object controller = cls.getMethod("getInstance").invoke(null);
        return (Boolean) cls.getMethod(
                "skipNodeFileWrite", int.class, String.class)
                .invoke(controller, 1, "1");
    }

    private static void applyScreenOnRequest() {
        boolean preferenceEnabled = selected();
        try {
            Class<?> cls = Class.forName(
                    "com.android.server.input.ColorTouchNodeController");
            Object controller = cls.getMethod("getInstance").invoke(null);

            boolean lockedBefore = isColorOsProximityLocked();
            boolean accepted;
            if (preferenceEnabled && lockedBefore) {
                // Do not re-enable DT2W while ColorOS still owns the proximity lock.
                accepted = false;
                sendMode(0);
            } else {
                accepted = (Boolean) cls.getMethod(
                        "writeDoubleTapEnableNode", int.class, String.class)
                        .invoke(controller, 2, preferenceEnabled ? "1" : "0");
            }

            boolean lockedAfter = isColorOsProximityLocked();
            if (preferenceEnabled && lockedAfter) sendMode(0);

            int desired = preferenceEnabled ? 1 : 0;
            if (Settings.Secure.getInt(sContext.getContentResolver(),
                    "double_tap_to_wake", 0) != desired) {
                Settings.Secure.putInt(sContext.getContentResolver(),
                        "double_tap_to_wake", desired);
            }

            Log.i("RodinTouchBridge",
                    "SCREEN_ON_REQUEST forwarded: preference="
                    + preferenceEnabled
                    + " accepted=" + accepted
                    + " lockBefore=" + lockedBefore
                    + " lockAfter=" + lockedAfter);
        } catch (Exception error) {
            Log.e("RodinTouchBridge",
                    "Unable to forward ColorOS SCREEN_ON_REQUEST", error);
            applySelectedMode();
        }
    }

    private static void applySelectedMode() {
        boolean preferenceEnabled = selected();
        boolean enabled = preferenceEnabled;
        boolean proximityLocked = false;
        try {
            // Preserve the original ColorOS proximity lock.
            Class<?> cls = Class.forName("com.android.server.input.ColorTouchNodeController");
            Object controller = cls.getMethod("getInstance").invoke(null);

            if (enabled) {
                proximityLocked = isColorOsProximityLocked();
                if (proximityLocked) enabled = false;
            }

            // Keep Android's native preference aligned with the ColorOS preference.
            int desired = preferenceEnabled ? 1 : 0;
            if (Settings.Secure.getInt(sContext.getContentResolver(),
                    "double_tap_to_wake", 0) != desired) {
                Settings.Secure.putInt(sContext.getContentResolver(),
                        "double_tap_to_wake", desired);
            }

            Log.i("RodinTouchBridge",
                    "DT2W sync: preference=" + preferenceEnabled
                    + " proximityLocked=" + proximityLocked
                    + " mode14=" + (enabled ? 1 : 0));

            sendMode(enabled ? 1 : 0);
        } catch (Exception error) {
            Log.e("RodinTouchBridge", "Unable to apply the double-tap preference", error);
        }
    }

    public static int writeNodeFile(int deviceId, int nodeFlag, String info) {
        if (deviceId != 0 || nodeFlag != 1) return UNHANDLED;
        if (!"0".equals(info) && !"1".equals(info)) return -1;
        boolean enable = "1".equals(info) && selected();
        if (!enable) return sendMode(0);
        try {
            if (isColorOsProximityLocked()) {
                Log.i("RodinTouchBridge", "DT2W node enable deferred: ColorOS proximity lock is still active");
                return sendMode(0);
            }
            return sendMode(1);
        } catch (Exception error) {
            // If the lock state cannot be read, leave the ColorOS backend in
            // charge instead of forcing mode 14 on without its safety check.
            Log.w("RodinTouchBridge", "Unable to verify proximity lock; falling back to ColorOS node backend", error);
            return UNHANDLED;
        }
    }

    private static int sendMode(int enabled) { return sendNativeMode(14, enabled); }

    public static int sendNativeMode(int mode, int enabled) {
        Parcel request = Parcel.obtain();
        Parcel reply = Parcel.obtain();
        try {
            IBinder service = (IBinder) Class.forName("android.os.ServiceManager")
                    .getMethod("checkService", String.class).invoke(null, SERVICE);
            if (service == null || !DESCRIPTOR.equals(service.getInterfaceDescriptor())) {
                Log.e("RodinTouchBridge", "Xiaomi touch HAL is unavailable");
                return -1;
            }
            request.writeInterfaceToken(DESCRIPTOR);
            request.writeInt(0); // Primary touch controller.
            request.writeInt(mode); // Xiaomi native touch mode.
            request.writeInt(enabled);
            if (!service.transact(9, request, reply, 0)) return -1;
            reply.readException();
            int result = reply.readInt();
            Log.i("RodinTouchBridge", "Touch mode=" + mode + " enabled=" + enabled + " HAL result=" + result);
            return result;
        } catch (Exception error) {
            Log.e("RodinTouchBridge", "Double-tap HAL request failed", error);
            return -1;
        } finally {
            request.recycle();
            reply.recycle();
        }
    }
}
