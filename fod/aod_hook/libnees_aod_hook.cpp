#include <jni.h>
#include <dlfcn.h>
#include <unistd.h>
#include <string.h>
#include <pthread.h>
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
        env->DeleteLocalRef(app);
        if (env->ExceptionCheck() || !cl) { env->ExceptionClear(); usleep(500 * 1000); continue; }

        jclass cCL = env->GetObjectClass(cl);
        mLoadClass = env->GetMethodID(cCL, "loadClass", "(Ljava/lang/String;)Ljava/lang/Class;");
        env->DeleteLocalRef(cCL);
        if (env->ExceptionCheck() || !mLoadClass) {
            env->ExceptionClear();
            env->DeleteLocalRef(cl);
            usleep(500 * 1000);
            continue;
        }
        gClassLoader = env->NewGlobalRef(cl);
        env->DeleteLocalRef(cl);
    }
    if (!gClassLoader) { LOGE("Failed to get SystemUI ClassLoader"); return nullptr; }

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
    env->DeleteLocalRef(memLoader);
    if (!cHandler) { LOGE("Failed to load NeesDreamPolicyHandler"); return nullptr; }
    auto gHandler = (jclass)env->NewGlobalRef(cHandler);
    env->DeleteLocalRef(cHandler);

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

    LOGI("Ready: watching debug.tracing.screen_state (0%% idle CPU)");

    // Wrap immediately if AOD is already active
    tryWrapDreamPolicy(env, gClassLoader, gDreamHelper, mGetInstance, fDreamPolicy,
                       gIDreamPolicy, gHandler, mHandlerCtor, gProxy, mIsProxyClass,
                       mNewProxyInstance, gClassCls);

    const prop_info* pi = __system_property_find("debug.tracing.screen_state");
    forceLocalHbmFeatures(env, gClassLoader);
    uint32_t serial = 0;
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
        // When entering OFF (1), DOZE (3), or DOZE_SUSPEND (4), DreamHelper.mDreamPolicy is assigned in startShow()
        if (strcmp(v, "1") == 0 || strcmp(v, "3") == 0 || strcmp(v, "4") == 0) {
            static bool sHbmLoggedOnDoze = false;
            if (!sHbmLoggedOnDoze) { forceLocalHbmFeatures(env, gClassLoader); sHbmLoggedOnDoze = true; }
            const int delays_ms[] = {0, 80, 200, 450, 900};
            for (int d : delays_ms) {
                if (d > 0) usleep(d * 1000);
                tryWrapDreamPolicy(env, gClassLoader, gDreamHelper, mGetInstance, fDreamPolicy,
                                   gIDreamPolicy, gHandler, mHandlerCtor, gProxy, mIsProxyClass,
                                   mNewProxyInstance, gClassCls);
            }
        }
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
