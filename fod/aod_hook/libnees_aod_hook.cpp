#include <jni.h>
#include <dlfcn.h>
#include <unistd.h>
#include <string.h>
#include <pthread.h>
#include <time.h>
#include <android/log.h>
#include <sys/system_properties.h>
#include "handler_dex.h"

#define TAG "NeesAodHook"
#define LOGI(...) __android_log_print(ANDROID_LOG_INFO, TAG, __VA_ARGS__)
#define LOGE(...) __android_log_print(ANDROID_LOG_ERROR, TAG, __VA_ARGS__)

typedef jint (*GetVMs_t)(JavaVM**, jsize, jsize*);

static JavaVM* getVm() {
    const char* libs[] = {"libnativehelper.so", "libart.so", "libandroid_runtime.so"};
    for (const char* n : libs) {
        void* h = dlopen(n, RTLD_NOW | RTLD_GLOBAL);
        if (!h) continue;
        auto f = (GetVMs_t)dlsym(h, "JNI_GetCreatedJavaVMs");
        if (!f) continue;
        JavaVM* vm = nullptr;
        jsize count = 0;
        if (f(&vm, 1, &count) == JNI_OK && count > 0 && vm) return vm;
    }
    return nullptr;
}

static jclass loadAppClass(JNIEnv* env, jobject cl, jmethodID mLoadClass, const char* name) {
    jstring s = env->NewStringUTF(name);
    jobject cls = env->CallObjectMethod(cl, mLoadClass, s);
    env->DeleteLocalRef(s);
    if (env->ExceptionCheck()) {
        env->ExceptionClear();
        return nullptr;
    }
    return (jclass)cls;
}

static void tryWrapDreamPolicy(
    JNIEnv* env,
    jobject gClassLoader,
    jclass gDreamHelper,
    jmethodID mGetInstance,
    jfieldID fDreamPolicy,
    jclass gIDreamPolicy,
    jclass gHandler,
    jmethodID mHandlerCtor,
    jclass gProxy,
    jmethodID mIsProxyClass,
    jmethodID mNewProxyInstance,
    jclass gClassCls
) {
    jobject helper = env->CallStaticObjectMethod(gDreamHelper, mGetInstance);
    if (env->ExceptionCheck()) { env->ExceptionClear(); return; }
    if (!helper) return;

    jobject policy = env->GetObjectField(helper, fDreamPolicy);
    if (env->ExceptionCheck()) { env->ExceptionClear(); env->DeleteLocalRef(helper); return; }
    if (!policy) { env->DeleteLocalRef(helper); return; }

    jclass policyCls = env->GetObjectClass(policy);
    jboolean isProxy = env->CallStaticBooleanMethod(gProxy, mIsProxyClass, policyCls);
    env->DeleteLocalRef(policyCls);
    if (env->ExceptionCheck()) { env->ExceptionClear(); env->DeleteLocalRef(policy); env->DeleteLocalRef(helper); return; }

    if (!isProxy) {
        jobject handler = env->NewObject(gHandler, mHandlerCtor, policy);
        if (env->ExceptionCheck() || !handler) {
            env->ExceptionClear();
            env->DeleteLocalRef(policy);
            env->DeleteLocalRef(helper);
            return;
        }
        jobjectArray ifaces = env->NewObjectArray(1, gClassCls, gIDreamPolicy);
        jobject proxy = env->CallStaticObjectMethod(gProxy, mNewProxyInstance, gClassLoader, ifaces, handler);
        env->DeleteLocalRef(ifaces);
        env->DeleteLocalRef(handler);
        if (env->ExceptionCheck() || !proxy) {
            env->ExceptionClear();
            env->DeleteLocalRef(policy);
            env->DeleteLocalRef(helper);
            return;
        }
        env->SetObjectField(helper, fDreamPolicy, proxy);
        if (env->ExceptionCheck()) {
            env->ExceptionClear();
        } else {
            LOGI("Wrapped DreamHelper.mDreamPolicy -> Classic/Seamless AOD stays visible on SOFOD touch");
        }
        env->DeleteLocalRef(proxy);
    }

    env->DeleteLocalRef(policy);
    env->DeleteLocalRef(helper);
}


static void forceLazyBooleanTrue(JNIEnv* env, jclass kfoCls, const char* fname) {
    jfieldID fid = env->GetStaticFieldID(kfoCls, fname, "Lkotlin/Lazy;");
    if (env->ExceptionCheck() || !fid) { env->ExceptionClear(); return; }
    jobject lazyObj = env->GetStaticObjectField(kfoCls, fid);
    if (env->ExceptionCheck() || !lazyObj) { env->ExceptionClear(); return; }

    jclass lazyCls = env->GetObjectClass(lazyObj);
    jmethodID mGetVal = env->GetMethodID(lazyCls, "getValue", "()Ljava/lang/Object;");
    jclass boolCls = env->FindClass("java/lang/Boolean");
    jfieldID fTrue = boolCls ? env->GetStaticFieldID(boolCls, "TRUE", "Ljava/lang/Boolean;") : nullptr;
    jmethodID mBoolVal = boolCls ? env->GetMethodID(boolCls, "booleanValue", "()Z") : nullptr;
    jclass clsCls = env->FindClass("java/lang/Class");
    jmethodID mGetFields = clsCls ? env->GetMethodID(clsCls, "getDeclaredFields", "()[Ljava/lang/reflect/Field;") : nullptr;
    jclass fldCls = env->FindClass("java/lang/reflect/Field");
    jmethodID mSetAcc = fldCls ? env->GetMethodID(fldCls, "setAccessible", "(Z)V") : nullptr;
    jmethodID mGet = fldCls ? env->GetMethodID(fldCls, "get", "(Ljava/lang/Object;)Ljava/lang/Object;") : nullptr;
    jmethodID mSet = fldCls ? env->GetMethodID(fldCls, "set", "(Ljava/lang/Object;Ljava/lang/Object;)V") : nullptr;

    if (mGetVal && boolCls && fTrue && mBoolVal && mGetFields && mSetAcc && mGet && mSet) {
        jobject beforeObj = env->CallObjectMethod(lazyObj, mGetVal);
        if (env->ExceptionCheck()) {
            env->ExceptionClear();
        } else {
            bool beforeVal = (beforeObj && env->IsInstanceOf(beforeObj, boolCls))
                                 ? (env->CallBooleanMethod(beforeObj, mBoolVal) != JNI_FALSE)
                                 : false;
            if (beforeObj) env->DeleteLocalRef(beforeObj);

            if (!beforeVal) {
                jobject boolTrue = env->GetStaticObjectField(boolCls, fTrue);
                jobjectArray fields = (jobjectArray)env->CallObjectMethod(lazyCls, mGetFields);
                if (!env->ExceptionCheck() && fields) {
                    jsize n = env->GetArrayLength(fields);
                    for (jsize i = 0; i < n; ++i) {
                        jobject f = env->GetObjectArrayElement(fields, i);
                        if (!f) continue;
                        env->CallVoidMethod(f, mSetAcc, JNI_TRUE);
                        if (env->ExceptionCheck()) { env->ExceptionClear(); env->DeleteLocalRef(f); continue; }
                        jobject cur = env->CallObjectMethod(f, mGet, lazyObj);
                        if (env->ExceptionCheck()) { env->ExceptionClear(); env->DeleteLocalRef(f); continue; }
                        if (cur && env->IsInstanceOf(cur, boolCls)) {
                            env->CallVoidMethod(f, mSet, lazyObj, boolTrue);
                            if (env->ExceptionCheck()) env->ExceptionClear();
                            env->DeleteLocalRef(cur);
                            env->DeleteLocalRef(f);
                            break;
                        }
                        if (cur) env->DeleteLocalRef(cur);
                        env->DeleteLocalRef(f);
                    }
                    env->DeleteLocalRef(fields);
                } else {
                    env->ExceptionClear();
                }
                if (boolTrue) env->DeleteLocalRef(boolTrue);
            }

            jobject afterObj = env->CallObjectMethod(lazyObj, mGetVal);
            if (env->ExceptionCheck()) { env->ExceptionClear(); }
            bool afterVal = (afterObj && env->IsInstanceOf(afterObj, boolCls))
                                ? (env->CallBooleanMethod(afterObj, mBoolVal) != JNI_FALSE)
                                : false;
            if (afterObj) env->DeleteLocalRef(afterObj);
            __android_log_print(ANDROID_LOG_INFO, "NeesAodHook",
                                "KeyguardFeatureOption.%s: %s -> %s",
                                fname, beforeVal ? "true" : "false", afterVal ? "true" : "false");
        }
    } else {
        env->ExceptionClear();
    }

    if (fldCls) env->DeleteLocalRef(fldCls);
    if (clsCls) env->DeleteLocalRef(clsCls);
    if (boolCls) env->DeleteLocalRef(boolCls);
    if (lazyCls) env->DeleteLocalRef(lazyCls);
    env->DeleteLocalRef(lazyObj);
}

static void forceLocalHbmFeatures(JNIEnv* env, jobject classLoader) {
    if (!env || !classLoader) return;
    jclass clCls = env->FindClass("java/lang/ClassLoader");
    if (!clCls) { env->ExceptionClear(); return; }
    jmethodID mLoad = env->GetMethodID(clCls, "loadClass", "(Ljava/lang/String;)Ljava/lang/Class;");
    if (!mLoad) { env->ExceptionClear(); env->DeleteLocalRef(clCls); return; }

    jstring clsName = env->NewStringUTF("com.oplusos.systemui.common.feature.KeyguardFeatureOption");
    jclass kfoCls = (jclass)env->CallObjectMethod(classLoader, mLoad, clsName);
    env->DeleteLocalRef(clsName);
    env->DeleteLocalRef(clCls);
    if (env->ExceptionCheck() || !kfoCls) { env->ExceptionClear(); return; }

    forceLazyBooleanTrue(env, kfoCls, "isLocalHBM$delegate");
    forceLazyBooleanTrue(env, kfoCls, "isDisableAppDimLayer$delegate");
    env->DeleteLocalRef(kfoCls);

    // Also clear CommonUtils.setHasDimLayer(false) so OnScreenFingerprintUiMech skips dim layer
    jclass clCls2 = env->FindClass("java/lang/ClassLoader");
    if (clCls2) {
        jmethodID mLoad2 = env->GetMethodID(clCls2, "loadClass", "(Ljava/lang/String;)Ljava/lang/Class;");
        if (mLoad2) {
            jstring cuName = env->NewStringUTF("com.oplus.systemui.aod.aodclock.util.CommonUtils");
            jclass cuCls = (jclass)env->CallObjectMethod(classLoader, mLoad2, cuName);
            env->DeleteLocalRef(cuName);
            if (!env->ExceptionCheck() && cuCls) {
                jmethodID mSetDim = env->GetStaticMethodID(cuCls, "setHasDimLayer", "(Z)V");
                if (!env->ExceptionCheck() && mSetDim) {
                    env->CallStaticVoidMethod(cuCls, mSetDim, JNI_FALSE);
                    if (env->ExceptionCheck()) env->ExceptionClear();
                    else __android_log_print(ANDROID_LOG_INFO, "NeesAodHook", "Called CommonUtils.setHasDimLayer(false)");
                } else {
                    env->ExceptionClear();
                }
                env->DeleteLocalRef(cuCls);
            } else {
                env->ExceptionClear();
            }
        }
        env->DeleteLocalRef(clCls2);
    }
}


static void clearJniExc(JNIEnv* env, const char* where) {
    if (!env || !env->ExceptionCheck()) return;
    jthrowable ex = env->ExceptionOccurred();
    env->ExceptionClear();
    if (!ex) return;
    jclass cls = env->GetObjectClass(ex);
    jmethodID mToStr = cls ? env->GetMethodID(cls, "toString", "()Ljava/lang/String;") : nullptr;
    jstring jstr = mToStr ? (jstring)env->CallObjectMethod(ex, mToStr) : nullptr;
    if (env->ExceptionCheck()) { env->ExceptionClear(); jstr = nullptr; }
    if (jstr) {
        const char* s = env->GetStringUTFChars(jstr, nullptr);
        LOGE("%s exc: %s", where, s ? s : "?");
        if (s) env->ReleaseStringUTFChars(jstr, s);
        env->DeleteLocalRef(jstr);
    } else {
        LOGE("%s exc (unknown)", where);
    }
    if (cls) env->DeleteLocalRef(cls);
    env->DeleteLocalRef(ex);
}

// Fix 1: Keep ColorOS AodUpdateManager behaving properly in both All-Day and Power-Saving AOD
// without disabling proximity/orientation hide, native Power-Saving 5s timing, or native All-Day night mode.
static void fixAodUpdateTimers(
    JNIEnv* env,
    jobject gClassLoader,
    jmethodID mLoadClass,
    jobject gAppCtx,
    bool isDozeEntry,
    bool isSecondStage,
    bool isOffOnly = false,
    bool isScreenOn = false
) {
    if (!env || !gClassLoader || !mLoadClass || !gAppCtx) return;

    jclass cAodData = loadAppClass(env, gClassLoader, mLoadClass, "com.oplus.systemui.aod.aodclock.constant.AodData");
    jclass cAodUpdateMgr = loadAppClass(env, gClassLoader, mLoadClass, "com.oplus.systemui.aod.aodclock.off.AodUpdateManager");
    if (!cAodData || !cAodUpdateMgr) {
        if (cAodData) env->DeleteLocalRef(cAodData);
        if (cAodUpdateMgr) env->DeleteLocalRef(cAodUpdateMgr);
        return;
    }

    jmethodID mDataInst = env->GetStaticMethodID(
        cAodData, "getInstance",
        "(Landroid/content/Context;)Lcom/oplus/systemui/aod/aodclock/constant/AodData;");
    jmethodID mUpdInst = env->GetStaticMethodID(
        cAodUpdateMgr, "getInstance",
        "(Landroid/content/Context;)Lcom/oplus/systemui/aod/aodclock/off/AodUpdateManager;");
    if (env->ExceptionCheck() || !mDataInst || !mUpdInst) {
        clearJniExc(env, "fixAodUpdateTimers.getInstance");
        env->DeleteLocalRef(cAodData);
        env->DeleteLocalRef(cAodUpdateMgr);
        return;
    }

    jobject aodData = env->CallStaticObjectMethod(cAodData, mDataInst, gAppCtx);
    jobject updMgr = env->CallStaticObjectMethod(cAodUpdateMgr, mUpdInst, gAppCtx);
    if (env->ExceptionCheck() || !aodData || !updMgr) {
        clearJniExc(env, "fixAodUpdateTimers.inst");
        if (aodData) env->DeleteLocalRef(aodData);
        if (updMgr) env->DeleteLocalRef(updMgr);
        env->DeleteLocalRef(cAodData);
        env->DeleteLocalRef(cAodUpdateMgr);
        return;
    }

    bool isAllDay = false;
    jfieldID fOptMgr = env->GetFieldID(
        cAodData, "mAodOptionsMgr",
        "Lcom/oplus/systemui/aod/aodclock/constant/AodOptionsManager;");
    if (!env->ExceptionCheck() && fOptMgr) {
        jobject optMgr = env->GetObjectField(aodData, fOptMgr);
        if (!env->ExceptionCheck() && optMgr) {
            jclass cOptMgr = env->GetObjectClass(optMgr);
            jmethodID mIsAllDay = env->GetMethodID(cOptMgr, "isCurrentAodEnableImmediateOpen", "()Z");
            if (!env->ExceptionCheck() && mIsAllDay) {
                isAllDay = (env->CallBooleanMethod(optMgr, mIsAllDay) != JNI_FALSE);
            }
            if (env->ExceptionCheck()) env->ExceptionClear();
            env->DeleteLocalRef(cOptMgr);
            env->DeleteLocalRef(optMgr);
        } else {
            env->ExceptionClear();
        }
    } else {
        env->ExceptionClear();
    }

    jmethodID mSetSpecial = env->GetMethodID(cAodUpdateMgr, "setIsHideBySpecialRule", "(Z)V");
    if (env->ExceptionCheck()) { env->ExceptionClear(); mSetSpecial = nullptr; }
    jmethodID mResetCnt = env->GetMethodID(cAodUpdateMgr, "resetAllUpdateCounter", "()V");
    if (env->ExceptionCheck()) { env->ExceptionClear(); mResetCnt = nullptr; }
    jmethodID mCancelHide = env->GetMethodID(cAodUpdateMgr, "cancelHideAlarm", "()V");
    if (env->ExceptionCheck()) { env->ExceptionClear(); mCancelHide = nullptr; }
    jmethodID mSetHideTime = env->GetMethodID(cAodData, "setCurrentHideTime", "(J)V");
    if (env->ExceptionCheck()) { env->ExceptionClear(); mSetHideTime = nullptr; }
    jfieldID fHideFromReset = env->GetFieldID(cAodData, "mHideFromReset", "Z");
    if (env->ExceptionCheck()) { env->ExceptionClear(); fHideFromReset = nullptr; }
    jfieldID fForceDisappear = env->GetFieldID(cAodData, "mForceDisappearTime", "J");
    if (env->ExceptionCheck()) { env->ExceptionClear(); fForceDisappear = nullptr; }
    jfieldID fShowFromAwake = env->GetFieldID(cAodUpdateMgr, "mShowClockFromAwake", "Z");
    if (env->ExceptionCheck()) { env->ExceptionClear(); fShowFromAwake = nullptr; }

    if (isDozeEntry) {
        // Clear mHideFromReset, mForceDisappearTime, and stale counters so Power-Saving/All-Day AOD
        // never enters a stuck lockout. Only clear mIsHideBySpecialRule on screen ON or fresh DOZE
        // (never on OFF, so native All-Day night mode hideAodByDarkLight stays active in the dark).
        if (fHideFromReset) {
            env->SetBooleanField(aodData, fHideFromReset, JNI_FALSE);
            clearJniExc(env, "mHideFromReset");
        }
        if (fForceDisappear) {
            env->SetLongField(aodData, fForceDisappear, (jlong)0);
            clearJniExc(env, "mForceDisappearTime");
        }
        if ((isOffOnly || isScreenOn) && fShowFromAwake) {
            env->SetBooleanField(updMgr, fShowFromAwake, JNI_TRUE);
            clearJniExc(env, "mShowClockFromAwake");
        }
        if (mSetSpecial && !isOffOnly) {
            env->CallVoidMethod(updMgr, mSetSpecial, JNI_FALSE);
            clearJniExc(env, "setIsHideBySpecialRule");
        }
        if (mResetCnt) {
            env->CallVoidMethod(updMgr, mResetCnt);
            clearJniExc(env, "resetAllUpdateCounter");
        }
        if (mSetHideTime) {
            env->CallVoidMethod(aodData, mSetHideTime, (jlong)0);
            clearJniExc(env, "setCurrentHideTime");
        }
        if (isScreenOn) {
            // On ON (2), cancel any leftover hide alarm.
            if (mCancelHide) {
                env->CallVoidMethod(updMgr, mCancelHide);
                clearJniExc(env, "cancelHideAlarm(on)");
            }
        } else if (!isOffOnly && isAllDay && mCancelHide) {
            // In All-Day mode, cancel any premature 5s hide alarm from OplusWakeUpController,
            // while leaving mCurrentDisplayTime untouched so native night mode works naturally.
            env->CallVoidMethod(updMgr, mCancelHide);
            clearJniExc(env, "cancelHideAlarm(allDay)");
            LOGI("AOD timer fix: All-Day active -> cancelled premature hideAlarm (native night mode enabled)");
        }
    } else if (isSecondStage && isAllDay) {
        if (mCancelHide) {
            env->CallVoidMethod(updMgr, mCancelHide);
            clearJniExc(env, "cancelHide(2)");
        }
    }

    env->DeleteLocalRef(aodData);
    env->DeleteLocalRef(updMgr);
    env->DeleteLocalRef(cAodData);
    env->DeleteLocalRef(cAodUpdateMgr);
}

// Nudge DisplayPowerController via DreamService.setDozeScreenBrightness(float) whenever
// nees_aodd updates debug.nees.aod.doze_bl during DOZE, so hwcomposer caches the latest
// on-screen brightness and touching SOFOD causes zero brightness shift.
static void nudgeDreamDozeBrightness(JNIEnv* env, bool isDozeSuspend) {
    if (!env) return;
    static bool sToggle = false;
    sToggle = !sToggle;
    jfloat nudgeVal = sToggle ? 0.11f : 0.12f;

    jclass cAT = env->FindClass("android/app/ActivityThread");
    if (!cAT || env->ExceptionCheck()) { clearJniExc(env, "nudge.AT"); return; }
    jmethodID mCurAT = env->GetStaticMethodID(cAT, "currentActivityThread", "()Landroid/app/ActivityThread;");
    jobject at = mCurAT ? env->CallStaticObjectMethod(cAT, mCurAT) : nullptr;
    if (!at || env->ExceptionCheck()) {
        clearJniExc(env, "nudge.curAT");
        env->DeleteLocalRef(cAT);
        return;
    }
    jfieldID fServices = env->GetFieldID(cAT, "mServices", "Landroid/util/ArrayMap;");
    jobject services = fServices ? env->GetObjectField(at, fServices) : nullptr;
    env->DeleteLocalRef(at);
    env->DeleteLocalRef(cAT);
    if (!services || env->ExceptionCheck()) { clearJniExc(env, "nudge.mServices"); return; }

    jclass cMap = env->GetObjectClass(services);
    jmethodID mSize = env->GetMethodID(cMap, "size", "()I");
    jmethodID mValAt = env->GetMethodID(cMap, "valueAt", "(I)Ljava/lang/Object;");
    jclass cDream = env->FindClass("android/service/dreams/DreamService");
    if (mSize && mValAt && cDream && !env->ExceptionCheck()) {
        jmethodID mSetFloat = env->GetMethodID(cDream, "setDozeScreenBrightness", "(F)V");
        if (env->ExceptionCheck()) { env->ExceptionClear(); mSetFloat = nullptr; }
        jmethodID mSetState = env->GetMethodID(cDream, "setDozeScreenState", "(I)V");
        if (env->ExceptionCheck()) { env->ExceptionClear(); mSetState = nullptr; }
        if (mSetFloat) {
            jint n = env->CallIntMethod(services, mSize);
            if (env->ExceptionCheck()) { env->ExceptionClear(); n = 0; }
            for (jint i = 0; i < n; ++i) {
                jobject svc = env->CallObjectMethod(services, mValAt, i);
                if (env->ExceptionCheck() || !svc) { env->ExceptionClear(); continue; }
                if (env->IsInstanceOf(svc, cDream)) {
                    // During DOZE_SUSPEND (4), DPC defers brightness updates until DOZE (3) resumes.
                    // Briefly step 4 -> 3 -> 4 (45ms) so DPC & hwcomposer immediately cache the new doze_bl.
                    if (isDozeSuspend && mSetState) {
                        env->CallVoidMethod(svc, mSetState, (jint)3);
                        clearJniExc(env, "nudge.setDozeState3");
                    }
                    env->CallVoidMethod(svc, mSetFloat, nudgeVal);
                    clearJniExc(env, "nudge.setDozeScreenBrightness");
                    if (isDozeSuspend && mSetState) {
                        usleep(45 * 1000);
                        char stNow[PROP_VALUE_MAX] = {0};
                        __system_property_get("debug.tracing.screen_state", stNow);
                        if (strcmp(stNow, "3") == 0 || strcmp(stNow, "4") == 0) {
                            env->CallVoidMethod(svc, mSetState, (jint)4);
                            clearJniExc(env, "nudge.setDozeState4");
                        }
                    }
                }
                env->DeleteLocalRef(svc);
            }
        }
    } else {
        env->ExceptionClear();
    }
    if (cDream) env->DeleteLocalRef(cDream);
    env->DeleteLocalRef(cMap);
    env->DeleteLocalRef(services);
}

static void* dozeBlWatcher(void* arg) {
    JavaVM* vm = (JavaVM*)arg;
    if (!vm) return nullptr;
    JNIEnv* env = nullptr;
    if (vm->AttachCurrentThread(&env, nullptr) != JNI_OK || !env) return nullptr;

    const prop_info* pi = nullptr;
    uint32_t serial = 0;
    char lastVal[PROP_VALUE_MAX] = {0};
    while (true) {
        if (!pi) {
            pi = __system_property_find("debug.nees.aod.doze_bl");
            if (!pi) { usleep(1000 * 1000); continue; }
            __system_property_get("debug.nees.aod.doze_bl", lastVal);
            serial = 0;
        }
        uint32_t ns = serial;
        __system_property_wait(pi, serial, &ns, nullptr);
        serial = ns;

        char curVal[PROP_VALUE_MAX] = {0};
        __system_property_get("debug.nees.aod.doze_bl", curVal);
        if (curVal[0] == '\0' || strcmp(curVal, "0") == 0 || strcmp(curVal, lastVal) == 0) {
            continue;
        }
        strncpy(lastVal, curVal, sizeof(lastVal) - 1);
        lastVal[sizeof(lastVal) - 1] = '\0';

        char st[PROP_VALUE_MAX] = {0};
        __system_property_get("debug.tracing.screen_state", st);
        if (strcmp(st, "3") == 0 || strcmp(st, "4") == 0) {
            bool isSusp = (strcmp(st, "4") == 0);
            nudgeDreamDozeBrightness(env, isSusp);
            LOGI("DOZE_BL sync: nudged DPC for debug.nees.aod.doze_bl=%s (susp=%d)", curVal, isSusp ? 1 : 0);
        }
    }
    return nullptr;
}

// Fix 2: Prevent OplusPowerBlockController.temporaryCovering from hiding ColorfulWallpaperService
// during SOFOD touch in Flux/Workshop AOD (WORKSHOP_AOD), and recover immediately if ever stuck.
static void fixWorkshopWallpaperCovering(
    JNIEnv* env,
    jobject gClassLoader,
    jmethodID mLoadClass,
    jobject gAppCtx,
    bool isStateOn
) {
    if (!env || !gClassLoader || !mLoadClass || !gAppCtx) return;

    jclass cSTC = loadAppClass(env, gClassLoader, mLoadClass, "com.oplus.systemui.aod.display.SmoothTransitionController");
    if (!cSTC) return;

    jobject stc = nullptr;
    // Kotlin Companion.getInstance(Context)
    jfieldID fComp = env->GetStaticFieldID(
        cSTC, "Companion",
        "Lcom/oplus/systemui/aod/display/SmoothTransitionController$Companion;");
    if (!env->ExceptionCheck() && fComp) {
        jobject comp = env->GetStaticObjectField(cSTC, fComp);
        if (!env->ExceptionCheck() && comp) {
            jclass cComp = env->GetObjectClass(comp);
            jmethodID mGetInst = env->GetMethodID(
                cComp, "getInstance",
                "(Landroid/content/Context;)Lcom/oplus/systemui/aod/display/SmoothTransitionController;");
            if (!env->ExceptionCheck() && mGetInst) {
                stc = env->CallObjectMethod(comp, mGetInst, gAppCtx);
            }
            if (env->ExceptionCheck()) { clearJniExc(env, "STC.Companion.getInstance"); stc = nullptr; }
            env->DeleteLocalRef(cComp);
            env->DeleteLocalRef(comp);
        } else {
            env->ExceptionClear();
        }
    } else {
        env->ExceptionClear();
    }

    if (!stc) {
        env->DeleteLocalRef(cSTC);
        return;
    }

    jmethodID mIsWorkshop = env->GetMethodID(cSTC, "isWorkShopAod", "()Z");
    bool isWorkshop = false;
    if (!env->ExceptionCheck() && mIsWorkshop) {
        isWorkshop = (env->CallBooleanMethod(stc, mIsWorkshop) != JNI_FALSE);
    }
    if (env->ExceptionCheck()) env->ExceptionClear();

    if (isWorkshop) {
        jmethodID mGetPBC = env->GetMethodID(cSTC, "getPowerBlockController", "()Lcom/oplus/keyguard/OplusPowerBlockController;");
        jobject pbc = (!env->ExceptionCheck() && mGetPBC) ? env->CallObjectMethod(stc, mGetPBC) : nullptr;
        if (env->ExceptionCheck()) { clearJniExc(env, "getPowerBlockController"); pbc = nullptr; }

        if (pbc) {
            jclass cPBC = env->GetObjectClass(pbc);
            jfieldID fTempCov = env->GetFieldID(cPBC, "temporaryCovering", "Z");
            jfieldID fFpOff = env->GetFieldID(cPBC, "mFpAuthInScreenOff", "Z");
            jfieldID fScreenOff = env->GetFieldID(cPBC, "mScreenTurnedOff", "Z");
            jfieldID fDispState = env->GetFieldID(cPBC, "mDeviceDisplayState", "I");
            jmethodID mUpdateCov = env->GetMethodID(cPBC, "updateTemporaryCovering", "()V");

            if (!env->ExceptionCheck() && fTempCov && fFpOff && fScreenOff && fDispState && mUpdateCov) {
                bool tempCov = (env->GetBooleanField(pbc, fTempCov) != JNI_FALSE);
                bool fpOff = (env->GetBooleanField(pbc, fFpOff) != JNI_FALSE);
                bool screenOff = (env->GetBooleanField(pbc, fScreenOff) != JNI_FALSE);

                // On hardware LHBM devices, SOFOD in WORKSHOP_AOD must NOT set temporaryCovering=true
                // (which clears FLAG_SHOW_WALLPAPER and hides ColorfulWallpaperService).
                // Only act when screenOff is true (SOFOD-in-DOZE) or when returning to DOZE with stuck covering.
                if ((isStateOn && screenOff && (tempCov || fpOff)) || (!isStateOn && (tempCov || fpOff))) {
                    env->SetBooleanField(pbc, fFpOff, JNI_FALSE);
                    if (tempCov) {
                        // Force temporaryCovering=false directly (bypasses hasResumeActivity=true)
                        // and post OplusPowerBlockController$mBlockTimeOut$1(1) on UI thread to
                        // immediately re-apply FLAG_SHOW_WALLPAPER on NotificationShadeWindowView.
                        env->SetBooleanField(pbc, fTempCov, JNI_FALSE);
                        jclass cTask = loadAppClass(env, gClassLoader, mLoadClass, "com.oplus.keyguard.OplusPowerBlockController$mBlockTimeOut$1");
                        jclass cUiUtil = loadAppClass(env, gClassLoader, mLoadClass, "com.oplusos.systemui.common.util.SystemUIThreadUtil");
                        if (cTask && cUiUtil) {
                            jmethodID mTaskCtor = env->GetMethodID(cTask, "<init>", "(I)V");
                            jfieldID fThis0 = env->GetFieldID(cTask, "this$0", "Lcom/oplus/keyguard/OplusPowerBlockController;");
                            jmethodID mRunUi = env->GetStaticMethodID(cUiUtil, "runOnUiThread", "(Ljava/lang/Runnable;)Z");
                            if (!env->ExceptionCheck() && mTaskCtor && fThis0 && mRunUi) {
                                jobject task = env->NewObject(cTask, mTaskCtor, (jint)1);
                                if (!env->ExceptionCheck() && task) {
                                    env->SetObjectField(task, fThis0, pbc);
                                    env->CallStaticBooleanMethod(cUiUtil, mRunUi, task);
                                    clearJniExc(env, "runOnUiThread(clearCovering)");
                                    env->DeleteLocalRef(task);
                                } else {
                                    env->ExceptionClear();
                                }
                            } else {
                                env->ExceptionClear();
                            }
                        }
                        if (cTask) env->DeleteLocalRef(cTask);
                        if (cUiUtil) env->DeleteLocalRef(cUiUtil);
                        LOGI("WORKSHOP_AOD wallpaper fix: forced temporaryCovering=false (stateOn=%d, fpOff=%d)",
                             isStateOn ? 1 : 0, fpOff ? 1 : 0);
                    }
                }
            } else {
                env->ExceptionClear();
            }
            env->DeleteLocalRef(cPBC);
            env->DeleteLocalRef(pbc);
        }
    }

    env->DeleteLocalRef(stc);
    env->DeleteLocalRef(cSTC);
}

static jobject sGlobalCL = nullptr;
static jobject sGlobalAppCtx = nullptr;
static jmethodID sGlobalLoadClass = nullptr;

static void JNICALL jniOnFpTouchNative(JNIEnv* env, jclass /*cls*/, jboolean isDown) {
    if (sGlobalCL && sGlobalAppCtx && sGlobalLoadClass) {
        fixWorkshopWallpaperCovering(env, sGlobalCL, sGlobalLoadClass, sGlobalAppCtx, isDown != JNI_FALSE);
    }
}

static jclass sGlobalPbCbCls = nullptr;
static jmethodID sGlobalPbCbCtor = nullptr;

// Wrap OplusPowerBlockController.mUpdateMonitorCallback in KeyguardUpdateMonitor so
// onUdfpsPointerDownOrUp(true) never sets mFpAuthInScreenOff/temporaryCovering in WORKSHOP_AOD.
// Eliminates the 1ms UI-thread race that caused ColorfulWallpaperService to blink off on SOFOD touch.
static void tryWrapPowerBlockCallback(
    JNIEnv* env,
    jobject gClassLoader,
    jmethodID mLoadClass,
    jobject gAppCtx
) {
    if (!env || !gClassLoader || !mLoadClass || !gAppCtx || !sGlobalPbCbCls || !sGlobalPbCbCtor) return;

    jclass cSTC = loadAppClass(env, gClassLoader, mLoadClass, "com.oplus.systemui.aod.display.SmoothTransitionController");
    if (!cSTC) return;

    jobject stc = nullptr;
    jfieldID fComp = env->GetStaticFieldID(
        cSTC, "Companion",
        "Lcom/oplus/systemui/aod/display/SmoothTransitionController$Companion;");
    if (!env->ExceptionCheck() && fComp) {
        jobject comp = env->GetStaticObjectField(cSTC, fComp);
        if (!env->ExceptionCheck() && comp) {
            jclass cComp = env->GetObjectClass(comp);
            jmethodID mGetInst = env->GetMethodID(
                cComp, "getInstance",
                "(Landroid/content/Context;)Lcom/oplus/systemui/aod/display/SmoothTransitionController;");
            if (!env->ExceptionCheck() && mGetInst) {
                stc = env->CallObjectMethod(comp, mGetInst, gAppCtx);
            }
            if (env->ExceptionCheck()) { clearJniExc(env, "wrapPB.STC"); stc = nullptr; }
            env->DeleteLocalRef(cComp);
            env->DeleteLocalRef(comp);
        } else {
            env->ExceptionClear();
        }
    } else {
        env->ExceptionClear();
    }
    if (!stc) { env->DeleteLocalRef(cSTC); return; }

    jmethodID mGetPBC = env->GetMethodID(cSTC, "getPowerBlockController", "()Lcom/oplus/keyguard/OplusPowerBlockController;");
    jobject pbc = (!env->ExceptionCheck() && mGetPBC) ? env->CallObjectMethod(stc, mGetPBC) : nullptr;
    if (env->ExceptionCheck()) { clearJniExc(env, "wrapPB.getPBC"); pbc = nullptr; }

    if (pbc) {
        jclass cPBC = env->GetObjectClass(pbc);
        jfieldID fCb = env->GetFieldID(cPBC, "mUpdateMonitorCallback", "Lcom/android/keyguard/KeyguardUpdateMonitorCallback;");
        jfieldID fKumLazy = env->GetFieldID(cPBC, "keyguardUpdateMonitor", "Ldagger/Lazy;");
        if (!env->ExceptionCheck() && fCb && fKumLazy) {
            jobject origCb = env->GetObjectField(pbc, fCb);
            if (!env->ExceptionCheck() && origCb && !env->IsInstanceOf(origCb, sGlobalPbCbCls)) {
                jobject kumLazy = env->GetObjectField(pbc, fKumLazy);
                if (!env->ExceptionCheck() && kumLazy) {
                    jclass cLazy = env->GetObjectClass(kumLazy);
                    jmethodID mGet = env->GetMethodID(cLazy, "get", "()Ljava/lang/Object;");
                    jobject kum = (!env->ExceptionCheck() && mGet) ? env->CallObjectMethod(kumLazy, mGet) : nullptr;
                    if (!env->ExceptionCheck() && kum) {
                        jobject wrapper = env->NewObject(sGlobalPbCbCls, sGlobalPbCbCtor, origCb, stc, kum, pbc);
                        if (!env->ExceptionCheck() && wrapper) {
                            jclass cUiUtil = loadAppClass(env, gClassLoader, mLoadClass, "com.oplusos.systemui.common.util.SystemUIThreadUtil");
                            jmethodID mRunUi = cUiUtil ? env->GetStaticMethodID(cUiUtil, "runOnUiThread", "(Ljava/lang/Runnable;)Z") : nullptr;
                            if (!env->ExceptionCheck() && mRunUi) {
                                env->SetObjectField(pbc, fCb, wrapper);
                                clearJniExc(env, "wrapPB.setCb");
                                env->CallStaticBooleanMethod(cUiUtil, mRunUi, wrapper);
                                clearJniExc(env, "wrapPB.runOnUiThread");
                                LOGI("Wrapped OplusPowerBlockController.mUpdateMonitorCallback on UI thread -> WORKSHOP_AOD stays visible with 0ms blink");
                            } else {
                                clearJniExc(env, "wrapPB.uiUtil");
                            }
                            if (cUiUtil) env->DeleteLocalRef(cUiUtil);
                            env->DeleteLocalRef(wrapper);
                        } else {
                            clearJniExc(env, "wrapPB.newWrapper");
                        }
                        env->DeleteLocalRef(kum);
                    } else {
                        clearJniExc(env, "wrapPB.kumGet");
                    }
                    env->DeleteLocalRef(cLazy);
                    env->DeleteLocalRef(kumLazy);
                } else {
                    env->ExceptionClear();
                }
            } else if (env->ExceptionCheck()) {
                env->ExceptionClear();
            }
            if (origCb) env->DeleteLocalRef(origCb);
        } else {
            env->ExceptionClear();
        }
        env->DeleteLocalRef(cPBC);
        env->DeleteLocalRef(pbc);
    }

    env->DeleteLocalRef(stc);
    env->DeleteLocalRef(cSTC);
}

// Clear stale OplusAODMaskAnimController.mAodMaskAnimSet when not running so
// getMaskOutAnim()/getMaskInAnim() never permanently deadlock AOD in state=OFF (1).
static void clearStaleMaskAnimSet(
    JNIEnv* env,
    jobject gClassLoader,
    jmethodID mLoadClass,
    jobject gAppCtx
) {
    if (!env || !gClassLoader || !mLoadClass || !gAppCtx) return;
    jclass cMask = loadAppClass(env, gClassLoader, mLoadClass, "com.oplus.systemui.aod.anim.OplusAODMaskAnimController");
    if (!cMask) return;

    jmethodID mGetInst = env->GetStaticMethodID(
        cMask, "getInstance",
        "(Landroid/content/Context;)Lcom/oplus/systemui/aod/anim/OplusAODMaskAnimController;");
    if (env->ExceptionCheck() || !mGetInst) {
        clearJniExc(env, "MaskAnim.getInstance");
        env->DeleteLocalRef(cMask);
        return;
    }
    jobject maskCtrl = env->CallStaticObjectMethod(cMask, mGetInst, gAppCtx);
    if (env->ExceptionCheck() || !maskCtrl) {
        clearJniExc(env, "MaskAnim.inst");
        if (maskCtrl) env->DeleteLocalRef(maskCtrl);
        env->DeleteLocalRef(cMask);
        return;
    }

    jfieldID fAnimSet = env->GetFieldID(cMask, "mAodMaskAnimSet", "Landroid/animation/AnimatorSet;");
    if (!env->ExceptionCheck() && fAnimSet) {
        jobject animSet = env->GetObjectField(maskCtrl, fAnimSet);
        if (!env->ExceptionCheck() && animSet) {
            jclass cAnim = env->GetObjectClass(animSet);
            jmethodID mIsRunning = env->GetMethodID(cAnim, "isRunning", "()Z");
            bool running = (!env->ExceptionCheck() && mIsRunning)
                ? (env->CallBooleanMethod(animSet, mIsRunning) != JNI_FALSE)
                : false;
            if (env->ExceptionCheck()) env->ExceptionClear();
            if (!running) {
                env->SetObjectField(maskCtrl, fAnimSet, nullptr);
                clearJniExc(env, "MaskAnim.clearNull");
                LOGI("AOD mask fix: cleared stale non-running OplusAODMaskAnimController.mAodMaskAnimSet");
            }
            env->DeleteLocalRef(cAnim);
            env->DeleteLocalRef(animSet);
        } else if (env->ExceptionCheck()) {
            env->ExceptionClear();
        }
    } else {
        env->ExceptionClear();
    }

    env->DeleteLocalRef(maskCtrl);
    env->DeleteLocalRef(cMask);
}

// Fix 3: When unlocking from WORKSHOP_AOD via SOFOD, SmoothTransitionController.isGoingToSleep
// can still be true when onKeyguardVisibilityChanged(false) fires, causing a mid-unlock bounce
// UNLOCK -> WORKSHOP_AOD -> UNLOCK (~150ms pause in the aodToDesktop frame).
// Clear isGoingToSleep=false as soon as screen turns ON while SmoothTransitionUiState == UNLOCK.
static void clearStaleGoingToSleepIfUnlocking(
    JNIEnv* env,
    jobject gClassLoader,
    jmethodID mLoadClass,
    jobject gAppCtx
) {
    if (!env || !gClassLoader || !mLoadClass || !gAppCtx) return;
    jclass cSTC = loadAppClass(env, gClassLoader, mLoadClass, "com.oplus.systemui.aod.display.SmoothTransitionController");
    if (!cSTC) return;

    jfieldID fGoingToSleep = env->GetStaticFieldID(cSTC, "isGoingToSleep", "Z");
    if (env->ExceptionCheck() || !fGoingToSleep) {
        env->ExceptionClear();
        env->DeleteLocalRef(cSTC);
        return;
    }
    if (env->GetStaticBooleanField(cSTC, fGoingToSleep) == JNI_FALSE) {
        env->DeleteLocalRef(cSTC);
        return;
    }

    jobject stc = nullptr;
    jfieldID fComp = env->GetStaticFieldID(
        cSTC, "Companion",
        "Lcom/oplus/systemui/aod/display/SmoothTransitionController$Companion;");
    if (!env->ExceptionCheck() && fComp) {
        jobject comp = env->GetStaticObjectField(cSTC, fComp);
        if (!env->ExceptionCheck() && comp) {
            jclass cComp = env->GetObjectClass(comp);
            jmethodID mGetInst = env->GetMethodID(
                cComp, "getInstance",
                "(Landroid/content/Context;)Lcom/oplus/systemui/aod/display/SmoothTransitionController;");
            if (!env->ExceptionCheck() && mGetInst) {
                stc = env->CallObjectMethod(comp, mGetInst, gAppCtx);
            }
            if (env->ExceptionCheck()) { env->ExceptionClear(); stc = nullptr; }
            env->DeleteLocalRef(cComp);
            env->DeleteLocalRef(comp);
        } else {
            env->ExceptionClear();
        }
    } else {
        env->ExceptionClear();
    }

    if (stc) {
        jmethodID mGetUi = env->GetMethodID(
            cSTC, "getUiState",
            "()Lcom/oplus/systemui/aod/display/SmoothTransitionController$SmoothTransitionUiState;");
        jobject uiState = (!env->ExceptionCheck() && mGetUi) ? env->CallObjectMethod(stc, mGetUi) : nullptr;
        if (!env->ExceptionCheck() && uiState) {
            jclass cEnum = env->GetObjectClass(uiState);
            jmethodID mName = env->GetMethodID(cEnum, "name", "()Ljava/lang/String;");
            jstring jname = (!env->ExceptionCheck() && mName) ? (jstring)env->CallObjectMethod(uiState, mName) : nullptr;
            if (!env->ExceptionCheck() && jname) {
                const char* s = env->GetStringUTFChars(jname, nullptr);
                if (s && strcmp(s, "UNLOCK") == 0) {
                    env->SetStaticBooleanField(cSTC, fGoingToSleep, JNI_FALSE);
                    if (env->ExceptionCheck()) env->ExceptionClear();
                    else LOGI("WORKSHOP_AOD unlock fix: cleared stale SmoothTransitionController.isGoingToSleep=false");
                }
                if (s) env->ReleaseStringUTFChars(jname, s);
                env->DeleteLocalRef(jname);
            } else {
                env->ExceptionClear();
            }
            env->DeleteLocalRef(cEnum);
            env->DeleteLocalRef(uiState);
        } else {
            env->ExceptionClear();
        }
        env->DeleteLocalRef(stc);
    }

    env->DeleteLocalRef(cSTC);
}

static void* hookWorker(void*) {
    usleep(500 * 1000);
    JavaVM* vm = getVm();
    if (!vm) { LOGE("JavaVM not found"); return nullptr; }

    JNIEnv* env = nullptr;
    if (vm->AttachCurrentThread(&env, nullptr) != JNI_OK || !env) {
        LOGE("AttachCurrentThread failed");
        return nullptr;
    }

    jobject gClassLoader = nullptr;
    jobject gAppCtx = nullptr;
    jmethodID mLoadClass = nullptr;
    for (int i = 0; i < 600 && !gClassLoader; ++i) {
        if (env->ExceptionCheck()) env->ExceptionClear();
        jclass cAT = env->FindClass("android/app/ActivityThread");
        if (!cAT) { env->ExceptionClear(); usleep(500 * 1000); continue; }
        jmethodID mCurApp = env->GetStaticMethodID(cAT, "currentApplication", "()Landroid/app/Application;");
        jobject app = mCurApp ? env->CallStaticObjectMethod(cAT, mCurApp) : nullptr;
        env->DeleteLocalRef(cAT);
        if (env->ExceptionCheck() || !app) { env->ExceptionClear(); usleep(500 * 1000); continue; }

        jclass cApp = env->GetObjectClass(app);
        jmethodID mGetCL = env->GetMethodID(cApp, "getClassLoader", "()Ljava/lang/ClassLoader;");
        jobject cl = mGetCL ? env->CallObjectMethod(app, mGetCL) : nullptr;
        env->DeleteLocalRef(cApp);
        if (env->ExceptionCheck() || !cl) {
            env->ExceptionClear();
            env->DeleteLocalRef(app);
            usleep(500 * 1000);
            continue;
        }

        jclass cCL = env->GetObjectClass(cl);
        mLoadClass = env->GetMethodID(cCL, "loadClass", "(Ljava/lang/String;)Ljava/lang/Class;");
        env->DeleteLocalRef(cCL);
        if (env->ExceptionCheck() || !mLoadClass) {
            env->ExceptionClear();
            env->DeleteLocalRef(cl);
            env->DeleteLocalRef(app);
            usleep(500 * 1000);
            continue;
        }
        gAppCtx = env->NewGlobalRef(app);
        gClassLoader = env->NewGlobalRef(cl);
        env->DeleteLocalRef(app);
        env->DeleteLocalRef(cl);
    }
    if (!gClassLoader || !gAppCtx) { LOGE("Failed to get SystemUI ClassLoader/AppCtx"); return nullptr; }

    jclass cDH = loadAppClass(env, gClassLoader, mLoadClass, "com.oplus.systemui.aod.common.DreamHelper");
    jclass cIDP = loadAppClass(env, gClassLoader, mLoadClass, "com.oplus.systemui.aod.common.IDreamPolicy");
    if (!cDH || !cIDP) { LOGE("Failed to load DreamHelper / IDreamPolicy"); return nullptr; }

    auto gDreamHelper = (jclass)env->NewGlobalRef(cDH);
    auto gIDreamPolicy = (jclass)env->NewGlobalRef(cIDP);
    env->DeleteLocalRef(cDH);
    env->DeleteLocalRef(cIDP);

    jmethodID mGetInstance = env->GetStaticMethodID(gDreamHelper, "getInstance", "()Lcom/oplus/systemui/aod/common/DreamHelper;");
    jfieldID fDreamPolicy = env->GetFieldID(gDreamHelper, "mDreamPolicy", "Lcom/oplus/systemui/aod/common/IDreamPolicy;");
    if (!mGetInstance || !fDreamPolicy) { LOGE("Failed to resolve DreamHelper members"); return nullptr; }

    // Load embedded NeesDreamPolicyHandler DEX in memory
    jobject dexBuf = env->NewDirectByteBuffer(kHandlerDex, sizeof(kHandlerDex));
    jclass cMemLoader = env->FindClass("dalvik/system/InMemoryDexClassLoader");
    jmethodID mMemCtor = env->GetMethodID(cMemLoader, "<init>", "(Ljava/nio/ByteBuffer;Ljava/lang/ClassLoader;)V");
    jobject memLoader = env->NewObject(cMemLoader, mMemCtor, dexBuf, gClassLoader);
    env->DeleteLocalRef(dexBuf);
    env->DeleteLocalRef(cMemLoader);
    if (env->ExceptionCheck() || !memLoader) { env->ExceptionClear(); LOGE("InMemoryDexClassLoader failed"); return nullptr; }

    jclass cHandler = loadAppClass(env, memLoader, mLoadClass, "nees.aod.NeesDreamPolicyHandler");
    jclass cPbCb = loadAppClass(env, memLoader, mLoadClass, "nees.aod.NeesPowerBlockCallback");
    env->DeleteLocalRef(memLoader);
    if (!cHandler) { LOGE("Failed to load NeesDreamPolicyHandler"); return nullptr; }
    auto gHandler = (jclass)env->NewGlobalRef(cHandler);
    env->DeleteLocalRef(cHandler);
    if (cPbCb) {
        sGlobalPbCbCls = (jclass)env->NewGlobalRef(cPbCb);
        sGlobalPbCbCtor = env->GetMethodID(
            sGlobalPbCbCls, "<init>",
            "(Lcom/android/keyguard/KeyguardUpdateMonitorCallback;Lcom/oplus/systemui/aod/display/SmoothTransitionController;Lcom/android/keyguard/KeyguardUpdateMonitor;Lcom/oplus/keyguard/OplusPowerBlockController;)V");
        if (env->ExceptionCheck()) { clearJniExc(env, "NeesPowerBlockCallback.<init>"); sGlobalPbCbCtor = nullptr; }
        env->DeleteLocalRef(cPbCb);
    }

    sGlobalCL = gClassLoader;
    sGlobalAppCtx = gAppCtx;
    sGlobalLoadClass = mLoadClass;
    JNINativeMethod nm = {"onFpTouchNative", "(Z)V", (void*)jniOnFpTouchNative};
    if (env->RegisterNatives(gHandler, &nm, 1) != JNI_OK) {
        clearJniExc(env, "RegisterNatives(onFpTouchNative)");
    }

    jmethodID mHandlerCtor = env->GetMethodID(gHandler, "<init>", "(Ljava/lang/Object;)V");
    jclass cProxy = env->FindClass("java/lang/reflect/Proxy");
    auto gProxy = (jclass)env->NewGlobalRef(cProxy);
    env->DeleteLocalRef(cProxy);
    jmethodID mIsProxyClass = env->GetStaticMethodID(gProxy, "isProxyClass", "(Ljava/lang/Class;)Z");
    jmethodID mNewProxyInstance = env->GetStaticMethodID(
        gProxy, "newProxyInstance",
        "(Ljava/lang/ClassLoader;[Ljava/lang/Class;Ljava/lang/reflect/InvocationHandler;)Ljava/lang/Object;"
    );
    jclass cClass = env->FindClass("java/lang/Class");
    auto gClassCls = (jclass)env->NewGlobalRef(cClass);
    env->DeleteLocalRef(cClass);

    LOGI("Ready: watching debug.tracing.screen_state & debug.nees.aod.doze_bl (0%% idle CPU)");

    pthread_t blTh;
    if (pthread_create(&blTh, nullptr, dozeBlWatcher, vm) == 0) {
        pthread_detach(blTh);
    }

    // Wrap immediately if AOD is already active
    tryWrapDreamPolicy(env, gClassLoader, gDreamHelper, mGetInstance, fDreamPolicy,
                       gIDreamPolicy, gHandler, mHandlerCtor, gProxy, mIsProxyClass,
                       mNewProxyInstance, gClassCls);

    const prop_info* pi = __system_property_find("debug.tracing.screen_state");
    forceLocalHbmFeatures(env, gClassLoader);
    uint32_t serial = 0;
    char prevState[PROP_VALUE_MAX] = {0};
    __system_property_get("debug.tracing.screen_state", prevState);

    while (true) {
        if (!pi) {
            usleep(1000 * 1000);
            pi = __system_property_find("debug.tracing.screen_state");
            serial = 0;
            continue;
        }
        uint32_t ns = serial;
        __system_property_wait(pi, serial, &ns, nullptr);
        serial = ns;

        char v[PROP_VALUE_MAX] = {0};
        __system_property_get("debug.tracing.screen_state", v);

        bool isDoze = (strcmp(v, "3") == 0 || strcmp(v, "4") == 0);
        bool wasDoze = (strcmp(prevState, "3") == 0 || strcmp(prevState, "4") == 0);
        bool isOff = (strcmp(v, "1") == 0);
        bool isOn = (strcmp(v, "2") == 0);

        if (isOff || isDoze) {
            static bool sHbmLoggedOnDoze = false;
            if (!sHbmLoggedOnDoze) { forceLocalHbmFeatures(env, gClassLoader); sHbmLoggedOnDoze = true; }

            if (isOff) {
                // Reset stale counters & cancel any leftover hide alarm on OFF (NEVER clear mIsHideBySpecialRule here).
                fixAodUpdateTimers(env, gClassLoader, mLoadClass, gAppCtx, true, false, true, false);
            } else if (isDoze && !wasDoze) {
                fixAodUpdateTimers(env, gClassLoader, mLoadClass, gAppCtx, true, false, false, false);
                fixWorkshopWallpaperCovering(env, gClassLoader, mLoadClass, gAppCtx, false);
            }

            const int delays_ms[] = {0, 40, 120, 300, 600};
            for (int d : delays_ms) {
                if (d > 0) usleep(d * 1000);
                if (isOff) {
                    // Abort OFF cleanup immediately if display already transitioned to DOZE or ON!
                    char curSt[PROP_VALUE_MAX] = {0};
                    __system_property_get("debug.tracing.screen_state", curSt);
                    if (strcmp(curSt, "1") != 0) break;
                }
                tryWrapDreamPolicy(env, gClassLoader, gDreamHelper, mGetInstance, fDreamPolicy,
                                   gIDreamPolicy, gHandler, mHandlerCtor, gProxy, mIsProxyClass,
                                   mNewProxyInstance, gClassCls);
                tryWrapPowerBlockCallback(env, gClassLoader, mLoadClass, gAppCtx);
                if (isDoze) {
                    fixWorkshopWallpaperCovering(env, gClassLoader, mLoadClass, gAppCtx, false);
                    if (d == 300) {
                        // Sync DPC/hwcomposer once on DOZE entry so WORKSHOP_AOD's initial 2937.712
                        // is immediately replaced by debug.nees.aod.doze_bl before the first SOFOD touch.
                        nudgeDreamDozeBrightness(env, false);
                    }
                } else if (isOff && (d == 120 || d == 600)) {
                    // Re-clear mHideFromReset & counters AFTER onEnergySavingNotifyHide finishes on OFF,
                    // and clear any stale non-running OplusAODMaskAnimController.mAodMaskAnimSet
                    // so getMaskOutAnim() never deadlocks the next AOD wake in state=OFF (1).
                    fixAodUpdateTimers(env, gClassLoader, mLoadClass, gAppCtx, true, false, true, false);
                    if (d == 600) {
                        clearStaleMaskAnimSet(env, gClassLoader, mLoadClass, gAppCtx);
                    }
                }
            }
            // In All-Day mode, cancel any premature hide alarm that OplusWakeUpController.addWakeUpCallback()
            // scheduled right after DOZE started.
            if (isDoze && !wasDoze) {
                fixAodUpdateTimers(env, gClassLoader, mLoadClass, gAppCtx, false, true, false, false);
            }
        } else if (isOn && wasDoze) {
            // DOZE -> ON (SOFOD touch or unlock): clear any stale isGoingToSleep if unlocking,
            // reset Power-Saving/night-mode lockout state, and check Workshop covering.
            clearStaleGoingToSleepIfUnlocking(env, gClassLoader, mLoadClass, gAppCtx);
            fixAodUpdateTimers(env, gClassLoader, mLoadClass, gAppCtx, true, false, false, true);
            const int on_delays_ms[] = {0, 15, 40};
            for (int d : on_delays_ms) {
                if (d > 0) usleep(d * 1000);
                clearStaleGoingToSleepIfUnlocking(env, gClassLoader, mLoadClass, gAppCtx);
                fixWorkshopWallpaperCovering(env, gClassLoader, mLoadClass, gAppCtx, true);
            }
        } else {
            // Screen turned ON from OFF (or any other active state): arm mShowClockFromAwake=true
            // and clear mHideFromReset/mForceDisappearTime/mIsHideBySpecialRule BEFORE the next lock!
            if (isOn) {
                fixAodUpdateTimers(env, gClassLoader, mLoadClass, gAppCtx, true, false, false, true);
                clearStaleMaskAnimSet(env, gClassLoader, mLoadClass, gAppCtx);
            }
        }

        strncpy(prevState, v, sizeof(prevState) - 1);
        prevState[sizeof(prevState) - 1] = '\0';
    }
    return nullptr;
}

__attribute__((constructor))
static void onLoad() {
    pthread_t th;
    if (pthread_create(&th, nullptr, hookWorker, nullptr) == 0) {
        pthread_detach(th);
    }
}
