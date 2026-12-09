#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <inttypes.h>
#include <math.h>
#include <pthread.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
#include <android/log.h>

#define LOG_TAG "RodinSensorCompat"
#define LOGI(...) __android_log_print(ANDROID_LOG_INFO,  LOG_TAG, __VA_ARGS__)
#define LOGE(...) __android_log_print(ANDROID_LOG_ERROR, LOG_TAG, __VA_ARGS__)
#define LOGW(...) __android_log_print(ANDROID_LOG_WARN,  LOG_TAG, __VA_ARGS__)

#define REAL_HAL_PATH "/vendor/lib64/hw/sensors.mediatek.V2.0.so"

#define HW_MODULE_TAG 0x48574d54u

#define XIAOMI_PICKUP_TYPE    33171036
#define XIAOMI_FOD_TYPE       33171030
#define XIAOMI_AOD_TYPE       33171029
#define XIAOMI_IMU_HAND_TYPE  33171120
#define XIAOMI_ALS_RAW_TYPE   33171111
#define SENSOR_TYPE_LIGHT     5
#define MTK_TILT_TYPE         22
#define MTK_SMD_TYPE          17
#define OPLUS_TILT_TYPE       65611
#define OPLUS_TILT_HANDLE     0x6f11
#define OPLUS_AOD_LIGHT_TYPE  0x1004e
#define OPLUS_AOD_LIGHT_HANDLE 0x6f14
#define XIAOMI_ALS_FACTORY_TYPE 33171007

/* Oplus HealthService's preferred extended step-counter sensor. */
#define OPLUS_STEP_COUNTER_TYPE   33171034
#define OPLUS_STEP_COUNTER_HANDLE 0x6f13
#define ANDROID_STEP_COUNTER_TYPE 19

/* RODIN_CHOP_INTEGRATION */
#define RODIN_CHOP_TYPE       33171085
#define RODIN_CHOP_HANDLE     0x6f12
#define CHOP_ACCEL_TYPE       1
#define CHOP_GYRO_TYPE        4
#define CHOP_INTERNAL_NS      20000000LL
#define CHOP_BATCH_LATENCY_NS 100000000LL
#define CHOP_DEFAULT_NS       20000000LL
/* Balanced Chop tuning: slightly easier intentional activation, while keeping
 * a direction-coherence gate to reject unstructured impact/shake bursts. */
#define CHOP_GYRO_TRIGGER_RAD_S       5.5f
#define CHOP_GYRO_REARM_RAD_S         3.5f
#define CHOP_ACCEL_TRIGGER_M_S2       11.0f
#define CHOP_ACCEL_FREEFALL_M_S2      3.5f
#define CHOP_FREEFALL_MIN_NS          80000000LL
#define CHOP_REVERSAL_DOT_MAX        -0.25f

typedef struct hw_module_t hw_module_t;
typedef struct hw_device_t hw_device_t;
typedef struct sensors_module_t sensors_module_t;
typedef struct sensor_dev_prefix sensor_dev_prefix;

typedef struct {
    int (*open)(const hw_module_t *,
                const char *,
                hw_device_t **);
} hw_module_methods_t;

struct hw_module_t {
    uint32_t tag;
    uint16_t module_api_version;
    uint16_t hal_api_version;

    const char *id;
    const char *name;
    const char *author;

    hw_module_methods_t *methods;
    void *dso;

    uint64_t reserved[25];
};

struct hw_device_t {
    uint32_t tag;
    uint32_t version;

    hw_module_t *module;

    uint64_t reserved[12];

    int (*close)(hw_device_t *);
};

typedef struct {
    const char *name;
    const char *vendor;

    int32_t version;
    int32_t handle;
    int32_t type;

    float maxRange;
    float resolution;
    float power;

    int32_t minDelay;

    uint32_t fifoReservedEventCount;
    uint32_t fifoMaxEventCount;

    const char *stringType;
    const char *requiredPermission;

    int64_t maxDelay;
    uint32_t flags;

    void *reserved[2];
} sensor_t;

typedef struct {
    int32_t version;
    int32_t sensor;
    int32_t type;
    int32_t reserved0;

    int64_t timestamp;

    /* Android TYPE_STEP_COUNTER payload is a uint64_t in the same ABI slot
     * as the float data array. Keep both views so the bridge can decode it. */
    union {
        float data[16];
        union {
            uint64_t data[8];
            uint64_t step_counter;
        } u64;
    };

    uint32_t flags;
    uint32_t reserved1[3];
} sensors_event_t;

typedef int (*activate_fn)(
    sensor_dev_prefix *, int, int);

typedef int (*setdelay_fn)(
    sensor_dev_prefix *, int, int64_t);

typedef int (*poll_fn)(
    sensor_dev_prefix *,
    sensors_event_t *,
    int);

typedef int (*batch_fn)(
    sensor_dev_prefix *,
    int,
    int,
    int64_t,
    int64_t);

typedef int (*flush_fn)(
    sensor_dev_prefix *,
    int);

typedef int (*inject_fn)(
    sensor_dev_prefix *,
    const sensors_event_t *);

struct sensor_dev_prefix {
    hw_device_t common;

    activate_fn activate;
    setdelay_fn setDelay;
    poll_fn poll;

    batch_fn batch;
    flush_fn flush;
    inject_fn inject_sensor_data;
};

struct sensors_module_t {
    hw_module_t common;

    int (*get_sensors_list)(
        sensors_module_t *,
        const sensor_t **);

    int (*set_operation_mode)(
        unsigned int);
};

_Static_assert(sizeof(hw_module_t) == 248,
               "hw_module_t ABI mismatch");

_Static_assert(sizeof(sensors_module_t) == 264,
               "sensors_module_t ABI mismatch");

_Static_assert(offsetof(hw_device_t, close) == 0x70,
               "close offset mismatch");

_Static_assert(offsetof(sensor_dev_prefix, activate) == 0x78,
               "activate offset mismatch");

_Static_assert(offsetof(sensor_dev_prefix, setDelay) == 0x80,
               "setDelay offset mismatch");

_Static_assert(offsetof(sensor_dev_prefix, poll) == 0x88,
               "poll offset mismatch");

_Static_assert(offsetof(sensor_dev_prefix, batch) == 0x90,
               "batch offset mismatch");

_Static_assert(offsetof(sensor_dev_prefix, flush) == 0x98,
               "flush offset mismatch");

_Static_assert(offsetof(sensor_dev_prefix, inject_sensor_data) == 0xa0,
               "inject offset mismatch");

_Static_assert(sizeof(sensor_t) == 104,
               "sensor_t ABI mismatch");

_Static_assert(sizeof(sensors_event_t) == 104,
               "sensors_event_t ABI mismatch");

static void *g_real_dso;
static sensors_module_t *g_real_module;

static pthread_once_t g_real_once =
    PTHREAD_ONCE_INIT;

static pthread_mutex_t g_lock =
    PTHREAD_MUTEX_INITIALIZER;

static int g_real_opened;

static sensor_t *g_list;
static int g_list_count;

static int g_pickup_handle = -1;
static int g_tilt_handle = -1;
static int g_fod_handle = -1;
static int g_aod_handle = -1;
static int g_smd_handle = -1;
static int g_hand_handle = -1;
static int g_als_handle = 5;
static int g_als_raw_handle = 0x5e;
static int g_synth_handle = OPLUS_TILT_HANDLE;
static int g_chop_handle = RODIN_CHOP_HANDLE;
static int g_oplus_step_handle = OPLUS_STEP_COUNTER_HANDLE;
static int g_step_count_handle = -1;
static int g_oplus_step_enabled;
static int g_native_step_enabled;
static unsigned g_step_bridge_events;
static int g_accel_handle = -1;
static int g_gyro_handle = -1;
static int g_chop_enabled;
static int g_accel_external_enabled;
static int g_gyro_external_enabled;
static int64_t g_accel_external_ns = CHOP_DEFAULT_NS;
static int64_t g_gyro_external_ns = CHOP_DEFAULT_NS;
static float g_chop_accel_mag;
static int64_t g_chop_accel_ts;
static int g_chop_gyro_armed = 1;
static int64_t g_chop_pulses[3];
static float g_chop_pulse_dirs[3][3];
static unsigned g_chop_pulse_count;
static int64_t g_chop_last_trigger_ts;
static int64_t g_chop_veto_until_ts;
static int64_t g_chop_freefall_start_ts;

static sensor_dev_prefix *g_dev;

static int (*g_orig_close)(hw_device_t *);
static activate_fn g_orig_activate;
static setdelay_fn g_orig_setDelay;
static poll_fn g_orig_poll;
static batch_fn g_orig_batch;
static flush_fn g_orig_flush;
static inject_fn g_orig_inject;

static int g_pickup_enabled;
static int g_synth_enabled;
static int g_tilt_enabled;
static int g_als_enabled;
static int g_als_factory_handle = -1;
static int g_als_factory_external_enabled;
static int g_aod_als_handle = OPLUS_AOD_LIGHT_HANDLE;
static int g_aod_als_enabled;
static int g_aod_first_sample_pending;
static float g_last_aod_lux = -1.0f;
static int64_t g_last_aod_lux_ts;
static float g_last_lux = -1.0f;
static int64_t g_last_lux_report_ts;

/* Front ALS smoothing & anti-drop filter state */
#define ALS_MEDIAN_WIN 5
static float g_als_win[ALS_MEDIAN_WIN];
static int g_als_win_count;
static int g_als_win_idx;
static float g_als_ema_lux = -1.0f;
static int g_als_dark_streak;

static float als_median_push(float v) {
    g_als_win[g_als_win_idx] = v;
    g_als_win_idx = (g_als_win_idx + 1) % ALS_MEDIAN_WIN;
    if (g_als_win_count < ALS_MEDIAN_WIN) g_als_win_count++;

    float tmp[ALS_MEDIAN_WIN];
    int n = g_als_win_count;
    for (int i = 0; i < n; ++i) tmp[i] = g_als_win[i];
    for (int i = 1; i < n; ++i) {
        float key = tmp[i];
        int j = i - 1;
        while (j >= 0 && tmp[j] > key) {
            tmp[j + 1] = tmp[j];
            --j;
        }
        tmp[j + 1] = key;
    }
    return tmp[n / 2];
}

static void als_filter_reset(void) {
    g_last_lux = -1.0f;
    g_last_lux_report_ts = 0;
    g_als_win_count = 0;
    g_als_win_idx = 0;
    g_als_ema_lux = -1.0f;
    g_als_dark_streak = 0;
}

static sensors_event_t *g_scratch;
static size_t g_scratch_cap;

#define PENDING_MAX 64

static sensors_event_t g_pending[PENDING_MAX];
static unsigned g_pending_head;
static unsigned g_pending_count;

static void load_real_once(void)
{
    g_real_dso =
        dlopen(REAL_HAL_PATH,
               RTLD_NOW | RTLD_LOCAL);

    if (!g_real_dso) {
        LOGE("dlopen real HAL failed: %s",
             dlerror());
        return;
    }

    g_real_module =
        (sensors_module_t *)
        dlsym(g_real_dso, "HMI");

    if (!g_real_module) {
        LOGE("real HMI not found: %s",
             dlerror());
        return;
    }

    LOGI("real HAL loaded tag=0x%08x moduleApi=%u halApi=%u",
         g_real_module->common.tag,
         g_real_module->common.module_api_version,
         g_real_module->common.hal_api_version);
}

static int ensure_real(void)
{
    pthread_once(&g_real_once,
                 load_real_once);

    return g_real_module != NULL;
}

static int handle_exists(
    const sensor_t *list,
    int count,
    int handle)
{
    for (int i = 0; i < count; ++i) {
        if (list[i].handle == handle)
            return 1;
    }

    return 0;
}

/*
 * HealthService 17.1.1 prefers sensor type 33171034.  Its fallback path
 * registers TYPE_STEP_COUNTER (19) with an empty listener.  Expose a
 * separate descriptor backed by the original step counter so the service
 * selects its real Oplus event-processing path without replacing type 19.
 */
static int append_oplus_aod_light_locked(
    const sensor_t *real_list,
    int real_count)
{
    if (g_als_handle < 0)
        return 0;

    const sensor_t *src = NULL;
    for (int i = 0; i < real_count; ++i) {
        if (real_list[i].handle == g_als_handle) {
            src = &real_list[i];
            break;
        }
    }
    if (!src)
        return 0;

    while (handle_exists(real_list, real_count, g_aod_als_handle) ||
           g_aod_als_handle == g_synth_handle ||
           g_aod_als_handle == g_chop_handle ||
           g_aod_als_handle == g_oplus_step_handle) {
        ++g_aod_als_handle;
    }

    sensor_t *dst = &g_list[g_list_count++];
    *dst = *src;
    dst->name = "Rodin Oplus AOD Light";
    dst->vendor = "RodinCompat";
    dst->version = 1;
    dst->handle = g_aod_als_handle;
    dst->type = OPLUS_AOD_LIGHT_TYPE;
    dst->stringType = "oplus.sensor.aod_light";
    /* On-change non-wake-up light sensor matching OplusAODLightController */
    dst->flags = (src->flags & ~0x1u) | 0x2u;

    LOGI("added Oplus AOD light descriptor type=0x%x (%d) handle=%d backed_by=%d flags=0x%x",
         dst->type, dst->type, dst->handle, g_als_handle, dst->flags);
    return 1;
}

static int append_oplus_step_counter_locked(
    const sensor_t *real_list,
    int real_count)
{
    if (g_step_count_handle < 0)
        return 0;

    const sensor_t *src = NULL;
    for (int i = 0; i < real_count; ++i) {
        if (real_list[i].handle == g_step_count_handle) {
            src = &real_list[i];
            break;
        }
    }

    if (!src) {
        LOGW("cannot expose Oplus step counter: native handle %d not found",
             g_step_count_handle);
        return 0;
    }

    /*
     * SensorService exposes descriptors in handle order on this device (as
     * observed in dumpsys sensorservice). The native elevator sensor is also
     * type 33171034, handle 0x43, so merely moving the bridge earlier in the
     * HAL array is not sufficient. Give the bridge the closest free handle
     * below that native collision, while preserving all native handles.
     */
    int native_type_collision_handle = -1;
    for (int i = 0; i < real_count; ++i) {
        if (real_list[i].type == OPLUS_STEP_COUNTER_TYPE) {
            native_type_collision_handle = real_list[i].handle;
            break;
        }
    }

    int chosen_handle = -1;
    if (native_type_collision_handle > 1) {
        for (int candidate = native_type_collision_handle - 1;
             candidate > 0; --candidate) {
            if (!handle_exists(real_list, real_count, candidate) &&
                candidate != g_synth_handle &&
                candidate != g_chop_handle) {
                chosen_handle = candidate;
                break;
            }
        }
    }

    if (chosen_handle >= 0) {
        g_oplus_step_handle = chosen_handle;
    } else {
        g_oplus_step_handle = OPLUS_STEP_COUNTER_HANDLE;
        while (handle_exists(real_list, real_count, g_oplus_step_handle) ||
               g_oplus_step_handle == g_synth_handle ||
               g_oplus_step_handle == g_chop_handle) {
            ++g_oplus_step_handle;
        }
    }

    sensor_t *dst = &g_list[g_list_count++];
    *dst = *src;
    dst->name = "Rodin Oplus Step Counter";
    dst->vendor = "RodinCompat";
    dst->version = 1;
    dst->handle = g_oplus_step_handle;
    dst->type = OPLUS_STEP_COUNTER_TYPE;
    dst->stringType = "oplus.sensor.step_counter";

    /*
     * HealthService calls getDefaultSensor(33171034, true), so this
     * descriptor must advertise the wake-up bit (0x1). The physical backing
     * step_count sensor itself remains unchanged and non-wake-up; see test
     * notes for the screen-off limitation of this synthetic bridge.
     */
    dst->flags = src->flags | 0x1u;

    /* Also prioritize in the HAL list for implementations preserving order. */
    if (native_type_collision_handle >= 0) {
        for (int i = 0; i < g_list_count - 1; ++i) {
            if (g_list[i].handle == native_type_collision_handle) {
                sensor_t bridge = *dst;
                size_t move_count = (size_t)(g_list_count - i - 1);
                memmove(&g_list[i + 1], &g_list[i],
                        move_count * sizeof(sensor_t));
                g_list[i] = bridge;
                dst = &g_list[i];
                break;
            }
        }
    }

    LOGI("added Oplus step-counter descriptor type=%d handle=%d backed_by=%d flags=0x%x native_collision=%d",
         dst->type, dst->handle, g_step_count_handle, dst->flags,
         native_type_collision_handle);
    return 1;
}

static int build_sensor_list_locked(void)
{
    if (g_list)
        return g_list_count;

    if (!g_real_opened) {
        LOGE("sensor list requested before real HAL open");
        return 0;
    }

    if (!g_real_module ||
        !g_real_module->get_sensors_list) {
        LOGE("real get_sensors_list missing");
        return 0;
    }

    const sensor_t *real_list = NULL;

    int real_count =
        g_real_module->get_sensors_list(
            g_real_module,
            &real_list);

    LOGI("real get_sensors_list count=%d list=%p",
         real_count, real_list);

    if (real_count > 0 && real_list) {
        for (int i = 0; i < real_count; ++i) {
            LOGI("real[%d] handle=%d type=%d name=%s",
                 i,
                 real_list[i].handle,
                 real_list[i].type,
                 real_list[i].name ?
                     real_list[i].name :
                     "(null)");
        }
    }

    if (real_count <= 0 ||
        !real_list) {
        LOGE("real sensor list invalid count=%d ptr=%p",
             real_count,
             real_list);
        return 0;
    }

    g_pickup_handle = -1;
    g_tilt_handle = -1;
    g_step_count_handle = -1;
    g_step_bridge_events = 0;
    g_fod_handle = -1;
    g_aod_handle = -1;
    g_smd_handle = -1;
    g_hand_handle = -1;
    g_als_factory_handle = -1;

    for (int i = 0;
         i < real_count;
         ++i) {

        if (real_list[i].type == CHOP_ACCEL_TYPE) {
            g_accel_handle = real_list[i].handle;
        } else if (real_list[i].type == CHOP_GYRO_TYPE) {
            g_gyro_handle = real_list[i].handle;
        }

        if (real_list[i].type == ANDROID_STEP_COUNTER_TYPE) {
            g_step_count_handle = real_list[i].handle;
            LOGI("found native step_count handle=%d flags=0x%x name=%s",
                 g_step_count_handle, real_list[i].flags,
                 real_list[i].name ? real_list[i].name : "(null)");
        }

        if (real_list[i].type ==
            XIAOMI_PICKUP_TYPE) {

            g_pickup_handle =
                real_list[i].handle;

            LOGI("found Xiaomi pickup handle=%d flags=0x%x name=%s",
                 g_pickup_handle,
                 real_list[i].flags,
                 real_list[i].name ?
                    real_list[i].name :
                    "(null)");
        } else if (real_list[i].type == MTK_TILT_TYPE) {
            g_tilt_handle =
                real_list[i].handle;

            LOGI("found MTK tilt handle=%d flags=0x%x name=%s",
                 g_tilt_handle,
                 real_list[i].flags,
                 real_list[i].name ?
                    real_list[i].name :
                    "(null)");
        } else if (real_list[i].type == XIAOMI_FOD_TYPE) {
            g_fod_handle =
                real_list[i].handle;

            LOGI("found Xiaomi FOD handle=%d flags=0x%x name=%s",
                 g_fod_handle,
                 real_list[i].flags,
                 real_list[i].name ?
                    real_list[i].name :
                    "(null)");
        } else if (real_list[i].type == XIAOMI_AOD_TYPE) {
            g_aod_handle =
                real_list[i].handle;

            LOGI("found Xiaomi AOD handle=%d flags=0x%x name=%s",
                 g_aod_handle,
                 real_list[i].flags,
                 real_list[i].name ?
                    real_list[i].name :
                    "(null)");
        } else if (real_list[i].type == MTK_SMD_TYPE) {
            g_smd_handle =
                real_list[i].handle;

            LOGI("found MTK SMD handle=%d flags=0x%x name=%s",
                 g_smd_handle,
                 real_list[i].flags,
                 real_list[i].name ?
                    real_list[i].name :
                    "(null)");
        } else if (real_list[i].type == XIAOMI_IMU_HAND_TYPE) {
            g_hand_handle =
                real_list[i].handle;

            LOGI("found Xiaomi IMU hand handle=%d flags=0x%x name=%s",
                 g_hand_handle,
                 real_list[i].flags,
                 real_list[i].name ?
                    real_list[i].name :
                    "(null)");
        } else if (real_list[i].type == SENSOR_TYPE_LIGHT) {
            g_als_handle =
                real_list[i].handle;

            LOGI("found front ALS handle=%d flags=0x%x name=%s",
                 g_als_handle,
                 real_list[i].flags,
                 real_list[i].name ?
                    real_list[i].name :
                    "(null)");
        } else if (real_list[i].type == XIAOMI_ALS_RAW_TYPE) {
            g_als_raw_handle =
                real_list[i].handle;

            LOGI("found front ALS raw handle=%d flags=0x%x name=%s",
                 g_als_raw_handle,
                 real_list[i].flags,
                 real_list[i].name ?
                    real_list[i].name :
                    "(null)");
        } else if (real_list[i].type == XIAOMI_ALS_FACTORY_TYPE) {
            g_als_factory_handle = real_list[i].handle;
            LOGI("found front ALS factory handle=%d flags=0x%x name=%s",
                 g_als_factory_handle,
                 real_list[i].flags,
                 real_list[i].name ? real_list[i].name : "(null)");
        }
    }

    if (g_pickup_handle < 0) {
        LOGW("Xiaomi pickup type %d not found; keeping native list and adding Chop if IMU exists",
             XIAOMI_PICKUP_TYPE);

        int add_chop = (g_accel_handle >= 0 && g_gyro_handle >= 0);
        int add_step = (g_step_count_handle >= 0);
        int add_aod_als = (g_als_handle >= 0);
        while (handle_exists(real_list, real_count, g_chop_handle) ||
               g_chop_handle == g_synth_handle)
            ++g_chop_handle;

        while (handle_exists(real_list, real_count, g_oplus_step_handle) ||
               g_oplus_step_handle == g_synth_handle ||
               g_oplus_step_handle == g_chop_handle)
            ++g_oplus_step_handle;

        g_list = calloc((size_t)real_count + (size_t)add_chop + (size_t)add_step + (size_t)add_aod_als,
                        sizeof(sensor_t));
        if (!g_list)
            return 0;
        memcpy(g_list, real_list, (size_t)real_count * sizeof(sensor_t));
        g_list_count = real_count;

        if (add_chop) {
            const sensor_t *accel = NULL;
            for (int i = 0; i < real_count; ++i)
                if (g_list[i].handle == g_accel_handle) { accel = &g_list[i]; break; }
            if (accel) {
                sensor_t *dst = &g_list[g_list_count++];
                *dst = *accel;
                dst->name = "Rodin Chop Wakeup";
                dst->vendor = "RodinCompat";
                dst->version = 1;
                dst->handle = g_chop_handle;
                dst->type = RODIN_CHOP_TYPE;
                dst->maxRange = 1.0f;
                dst->resolution = 1.0f;
                dst->power = 0.5f;
                dst->minDelay = 0;
                dst->fifoReservedEventCount = 0;
                dst->fifoMaxEventCount = 0;
                dst->stringType = "com.rodin.sensor.chop_wakeup";
                dst->requiredPermission = "";
                dst->maxDelay = 0;
                dst->flags = 0x7;
                LOGI("added Chop descriptor type=%d handle=%d flags=0x%x",
                     dst->type, dst->handle, dst->flags);
            }
        } else {
            LOGE("cannot expose Chop: accel=%d gyro=%d", g_accel_handle, g_gyro_handle);
        }

        if (add_step)
            append_oplus_step_counter_locked(real_list, real_count);
        else
            LOGW("Oplus step-counter bridge unavailable: native step_count not found");

        if (add_aod_als)
            append_oplus_aod_light_locked(real_list, real_count);

        return g_list_count;
    }

    while (handle_exists(
               real_list,
               real_count,
               g_synth_handle)) {

        ++g_synth_handle;
    }

    int add_chop = (g_accel_handle >= 0 && g_gyro_handle >= 0);
    int add_step = (g_step_count_handle >= 0);
    int add_aod_als = (g_als_handle >= 0);
    while (handle_exists(real_list, real_count, g_chop_handle) ||
           g_chop_handle == g_synth_handle)
        ++g_chop_handle;

    while (handle_exists(real_list, real_count, g_oplus_step_handle) ||
           g_oplus_step_handle == g_synth_handle ||
           g_oplus_step_handle == g_chop_handle)
        ++g_oplus_step_handle;

    g_list =
        calloc((size_t)real_count + 1 + (size_t)add_chop + (size_t)add_step + (size_t)add_aod_als,
               sizeof(sensor_t));

    if (!g_list) {
        LOGE("calloc sensor list failed");
        return 0;
    }

    memcpy(g_list,
           real_list,
           (size_t)real_count *
           sizeof(sensor_t));

    sensor_t *src = NULL;

    for (int i = 0;
         i < real_count;
         ++i) {

        if (real_list[i].handle ==
            g_pickup_handle) {

            src = &g_list[i];
            break;
        }
    }

    if (!src) {
        free(g_list);
        g_list = NULL;
        return 0;
    }

    sensor_t *dst =
        &g_list[real_count];

    *dst = *src;

    dst->name =
        "Oplus Tilt Detector Compat";

    dst->vendor =
        "RodinCompat";

    dst->handle =
        g_synth_handle;

    dst->type =
        OPLUS_TILT_TYPE;

    dst->stringType =
        "oplus.sensor.tilt_detector";

    g_list_count = real_count + 1;

    if (add_chop) {
        const sensor_t *accel = NULL;
        for (int i = 0; i < real_count; ++i)
            if (g_list[i].handle == g_accel_handle) { accel = &g_list[i]; break; }
        if (accel) {
            sensor_t *chop = &g_list[g_list_count++];
            *chop = *accel;
            chop->name = "Rodin Chop Wakeup";
            chop->vendor = "RodinCompat";
            chop->version = 1;
            chop->handle = g_chop_handle;
            chop->type = RODIN_CHOP_TYPE;
            chop->maxRange = 1.0f;
            chop->resolution = 1.0f;
            chop->power = 0.5f;
            chop->minDelay = 0;
            chop->fifoReservedEventCount = 0;
            chop->fifoMaxEventCount = 0;
            chop->stringType = "com.rodin.sensor.chop_wakeup";
            chop->requiredPermission = "";
            chop->maxDelay = 0;
            chop->flags = 0x7;
            LOGI("added Chop descriptor type=%d handle=%d flags=0x%x; original type retained",
                 chop->type, chop->handle, chop->flags);
        }
    } else {
        LOGE("cannot expose Chop: accel=%d gyro=%d", g_accel_handle, g_gyro_handle);
    }

    LOGI("added synthetic type=%d handle=%d from pickup=%d flags=0x%x",
         OPLUS_TILT_TYPE,
         g_synth_handle,
         g_pickup_handle,
         dst->flags);

    if (add_step)
        append_oplus_step_counter_locked(real_list, real_count);
    else
        LOGW("Oplus step-counter bridge unavailable: native step_count not found");

    if (add_aod_als)
        append_oplus_aod_light_locked(real_list, real_count);

    return g_list_count;
}

static void queue_pending_locked(
    const sensors_event_t *ev)
{
    if (g_pending_count >=
        PENDING_MAX) {

        LOGW("pending queue full, dropping synthetic event");
        return;
    }

    unsigned slot =
        (g_pending_head +
         g_pending_count) %
        PENDING_MAX;

    g_pending[slot] = *ev;

    ++g_pending_count;
}

static int pop_pending_locked(
    sensors_event_t *out,
    int max)
{
    int n = 0;

    while (n < max &&
           g_pending_count) {

        out[n++] =
            g_pending[g_pending_head];

        g_pending_head =
            (g_pending_head + 1) %
            PENDING_MAX;

        --g_pending_count;
    }

    return n;
}


/* RODIN_CHOP_INTEGRATION: internal IMU subscriptions coexist with normal clients. */
static int chop_apply_physical_locked(sensor_dev_prefix *dev, int handle)
{
    int is_accel = (handle == g_accel_handle);
    int external = is_accel ? g_accel_external_enabled : g_gyro_external_enabled;
    int64_t external_ns = is_accel ? g_accel_external_ns : g_gyro_external_ns;
    int wanted = external || g_chop_enabled;
    int64_t period = g_chop_enabled ? CHOP_INTERNAL_NS : external_ns;
    int rc = 0;

    if (g_orig_batch) {
        int64_t latency = (g_chop_enabled && !external) ? CHOP_BATCH_LATENCY_NS : 0;
        rc = g_orig_batch(dev, handle, 0, period, latency);
    } else if (g_orig_setDelay) {
        rc = g_orig_setDelay(dev, handle, period);
    }
    if (rc != 0)
        return rc;
    return g_orig_activate ? g_orig_activate(dev, handle, wanted) : -EINVAL;
}

static int chop_feed_event_locked(const sensors_event_t *ev, int64_t *trigger_ts)
{
    if (ev->sensor == g_accel_handle || ev->type == CHOP_ACCEL_TYPE) {
        float amag = sqrtf(ev->data[0] * ev->data[0] +
                           ev->data[1] * ev->data[1] +
                           ev->data[2] * ev->data[2]);

        /* Keep rolling peak accel over 120ms so 100ms FIFO batch ordering never hides a flick. */
        if (g_chop_accel_ts <= 0 ||
            llabs(ev->timestamp - g_chop_accel_ts) > 120000000LL ||
            amag >= g_chop_accel_mag) {
            g_chop_accel_mag = amag;
            g_chop_accel_ts = ev->timestamp;
        }

        /* Sustained free-fall (< 3.5 m/s^2 for >= 80ms) indicates tossing/dropping the phone,
         * whereas brief turnaround dips during intentional wrist chops last < 40ms. */
        if (amag < CHOP_ACCEL_FREEFALL_M_S2) {
            if (g_chop_freefall_start_ts == 0) {
                g_chop_freefall_start_ts = ev->timestamp;
            } else if (ev->timestamp - g_chop_freefall_start_ts >= CHOP_FREEFALL_MIN_NS) {
                g_chop_veto_until_ts = ev->timestamp + 900000000LL;
                g_chop_pulse_count = 0;
            }
        } else {
            g_chop_freefall_start_ts = 0;
        }
        return 0;
    }

    if (ev->sensor != g_gyro_handle && ev->type != CHOP_GYRO_TYPE)
        return 0;

    float gyro = sqrtf(ev->data[0] * ev->data[0] +
                       ev->data[1] * ev->data[1] +
                       ev->data[2] * ev->data[2]);
    if (gyro < CHOP_GYRO_REARM_RAD_S) {
        g_chop_gyro_armed = 1;
        return 0;
    }
    if (gyro < CHOP_GYRO_TRIGGER_RAD_S)
        return 0;

    if (ev->timestamp < g_chop_veto_until_ts) {
        g_chop_gyro_armed = 0;
        g_chop_pulse_count = 0;
        return 0;
    }

    float ux = ev->data[0] / gyro;
    float uy = ev->data[1] / gyro;
    float uz = ev->data[2] / gyro;

    /* Allow immediate re-arm if wrist rotation clearly reversed direction after >= 70ms. */
    if (!g_chop_gyro_armed) {
        if (g_chop_pulse_count > 0) {
            int64_t dt_prev = ev->timestamp - g_chop_pulses[g_chop_pulse_count - 1];
            float dot_prev = ux * g_chop_pulse_dirs[g_chop_pulse_count - 1][0] +
                             uy * g_chop_pulse_dirs[g_chop_pulse_count - 1][1] +
                             uz * g_chop_pulse_dirs[g_chop_pulse_count - 1][2];
            if (dt_prev >= 70000000LL && dot_prev <= CHOP_REVERSAL_DOT_MAX) {
                g_chop_gyro_armed = 1;
            }
        }
        if (!g_chop_gyro_armed)
            return 0;
    }

    /* Require matching linear acceleration within 120ms (FIFO-batch safe). */
    if (g_chop_accel_ts <= 0 ||
        llabs(ev->timestamp - g_chop_accel_ts) > 120000000LL ||
        g_chop_accel_mag < CHOP_ACCEL_TRIGGER_M_S2)
        return 0;

    if (g_chop_last_trigger_ts > 0 &&
        ev->timestamp - g_chop_last_trigger_ts < 1500000000LL) {
        g_chop_gyro_armed = 0;
        return 0;
    }

    g_chop_gyro_armed = 0;

    if (g_chop_pulse_count > 0) {
        int64_t dt = ev->timestamp - g_chop_pulses[g_chop_pulse_count - 1];
        /* Reject bounce chatter (< 70ms) and slow walking arm swings (> 400ms). */
        if (dt < 70000000LL)
            return 0;
        if (dt > 400000000LL) {
            g_chop_pulse_count = 0;
        } else {
            float dot = ux * g_chop_pulse_dirs[g_chop_pulse_count - 1][0] +
                        uy * g_chop_pulse_dirs[g_chop_pulse_count - 1][1] +
                        uz * g_chop_pulse_dirs[g_chop_pulse_count - 1][2];
            if (dot > CHOP_REVERSAL_DOT_MAX) {
                LOGI("Chop pulse reset: non-reversing dot=%.2f (gyro=%.2f accel=%.2f)",
                     dot, gyro, g_chop_accel_mag);
                g_chop_pulse_count = 0;
            }
        }
    }

    unsigned slot = g_chop_pulse_count++;
    g_chop_pulses[slot] = ev->timestamp;
    g_chop_pulse_dirs[slot][0] = ux;
    g_chop_pulse_dirs[slot][1] = uy;
    g_chop_pulse_dirs[slot][2] = uz;

    if (g_chop_pulse_count < 3) {
        LOGI("Chop pulse #%u accepted (gyro=%.2f accel=%.2f)",
             g_chop_pulse_count, gyro, g_chop_accel_mag);
        return 0;
    }

    int64_t total_span = g_chop_pulses[2] - g_chop_pulses[0];
    if (total_span > 850000000LL) {
        g_chop_pulses[0] = g_chop_pulses[1];
        g_chop_pulses[1] = g_chop_pulses[2];
        memcpy(g_chop_pulse_dirs[0], g_chop_pulse_dirs[1], sizeof(g_chop_pulse_dirs[0]));
        memcpy(g_chop_pulse_dirs[1], g_chop_pulse_dirs[2], sizeof(g_chop_pulse_dirs[1]));
        g_chop_pulse_count = 2;
        return 0;
    }

    g_chop_pulse_count = 0;
    g_chop_last_trigger_ts = ev->timestamp;
    LOGI("Chop trigger (alternating double-chop) gyro=%.2f accel=%.2f span_ms=%" PRId64,
         gyro, g_chop_accel_mag, (int64_t)(total_span / 1000000LL));
    *trigger_ts = ev->timestamp;
    return 1;
}

static int compat_activate(
    sensor_dev_prefix *dev,
    int handle,
    int enabled)
{
    if (!g_orig_activate)
        return -EINVAL;

    enabled = !!enabled;

    /* Keep native TYPE_STEP_COUNTER clients and Oplus bridge clients independent. */
    if (handle == g_step_count_handle || handle == g_oplus_step_handle) {
        if (g_step_count_handle < 0)
            return -EINVAL;

        pthread_mutex_lock(&g_lock);
        int old_oplus = g_oplus_step_enabled;
        int old_native = g_native_step_enabled;
        if (handle == g_oplus_step_handle)
            g_oplus_step_enabled = enabled;
        else
            g_native_step_enabled = enabled;

        int wanted = g_oplus_step_enabled || g_native_step_enabled;
        int rc = g_orig_activate(dev, g_step_count_handle, wanted);
        if (rc != 0) {
            g_oplus_step_enabled = old_oplus;
            g_native_step_enabled = old_native;
            g_orig_activate(dev, g_step_count_handle,
                            old_oplus || old_native);
        }
        LOGI("Oplus step bridge activate handle=%d enabled=%d native=%d bridge=%d physical=%d rc=%d",
             handle, enabled, g_native_step_enabled, g_oplus_step_enabled,
             wanted, rc);
        pthread_mutex_unlock(&g_lock);
        return rc;
    }

    if (handle == g_chop_handle) {
        pthread_mutex_lock(&g_lock);
        if (g_accel_handle < 0 || g_gyro_handle < 0) {
            pthread_mutex_unlock(&g_lock);
            return -EINVAL;
        }
        int old = g_chop_enabled;
        g_chop_enabled = enabled;
        if (enabled && !old) {
            g_chop_pulse_count = 0;
            memset(g_chop_pulses, 0, sizeof(g_chop_pulses));
            memset(g_chop_pulse_dirs, 0, sizeof(g_chop_pulse_dirs));
            g_chop_gyro_armed = 1;
            g_chop_accel_ts = 0;
            g_chop_veto_until_ts = 0;
            g_chop_freefall_start_ts = 0;
        }
        int ra = chop_apply_physical_locked(dev, g_accel_handle);
        int rg = chop_apply_physical_locked(dev, g_gyro_handle);
        if (ra != 0 || rg != 0) {
            g_chop_enabled = old;
            chop_apply_physical_locked(dev, g_accel_handle);
            chop_apply_physical_locked(dev, g_gyro_handle);
        }
        LOGI("Chop activate=%d accel_rc=%d gyro_rc=%d", enabled, ra, rg);
        pthread_mutex_unlock(&g_lock);
        return ra != 0 ? ra : rg;
    }

    if (handle == g_accel_handle || handle == g_gyro_handle) {
        pthread_mutex_lock(&g_lock);
        int *state = handle == g_accel_handle ? &g_accel_external_enabled : &g_gyro_external_enabled;
        int old = *state;
        *state = enabled;
        int rc = chop_apply_physical_locked(dev, handle);
        if (rc != 0) { *state = old; chop_apply_physical_locked(dev, handle); }
        pthread_mutex_unlock(&g_lock);
        return rc;
    }

    if ((g_aod_als_handle >= 0 && handle == g_aod_als_handle) ||
        (g_als_factory_handle >= 0 && handle == g_als_factory_handle)) {
        if (g_als_factory_handle < 0)
            return -EINVAL;
        pthread_mutex_lock(&g_lock);
        if (handle == g_aod_als_handle) {
            g_aod_als_enabled = enabled;
            if (enabled) {
                g_aod_first_sample_pending = 1;
                g_last_aod_lux = -1.0f;
            }
        } else {
            g_als_factory_external_enabled = enabled;
        }
        int wanted = g_aod_als_enabled || g_als_factory_external_enabled;
        if (wanted && g_orig_batch) {
            g_orig_batch(dev, g_als_factory_handle, 0, 50000000LL, 0);
        }
        int rc = g_orig_activate(dev, g_als_factory_handle, wanted);
        if (wanted && g_orig_setDelay) {
            g_orig_setDelay(dev, g_als_factory_handle, 50000000LL);
        }
        LOGI("activate AOD ALS handle=%d enabled=%d (aod=%d ext_factory=%d factory_handle=%d rc=%d)",
             handle, enabled, g_aod_als_enabled, g_als_factory_external_enabled,
             g_als_factory_handle, rc);
        pthread_mutex_unlock(&g_lock);
        return rc;
    }

    if (g_als_handle >= 0 && handle == g_als_handle) {
        pthread_mutex_lock(&g_lock);
        g_als_enabled = enabled;
        als_filter_reset();
        LOGI("activate front ALS handle=%d enabled=%d (raw_handle=%d)",
             g_als_handle, enabled, g_als_raw_handle);
        int r1 = g_orig_activate(dev, g_als_handle, enabled);
        int r2 = 0;
        if (g_als_raw_handle >= 0) {
            r2 = g_orig_activate(dev, g_als_raw_handle, enabled);
            if (enabled && g_orig_setDelay) {
                g_orig_setDelay(dev, g_als_raw_handle, 200000000LL);
            }
        }
        pthread_mutex_unlock(&g_lock);
        return (r1 == 0) ? r1 : r2;
    }

    if (handle != g_synth_handle &&
        handle != g_pickup_handle &&
        handle != g_tilt_handle) {

        return g_orig_activate(
            dev,
            handle,
            enabled);
    }

    pthread_mutex_lock(&g_lock);

    int old_pickup =
        g_pickup_enabled;

    int old_synth =
        g_synth_enabled;

    int old_tilt =
        g_tilt_enabled;

    int old_real =
        old_pickup ||
        old_synth ||
        old_tilt;

    int rc = 0;

    if (handle == g_synth_handle) {

        g_synth_enabled =
            enabled;
    } else if (handle == g_pickup_handle) {
        g_pickup_enabled =
            enabled;
    } else if (handle == g_tilt_handle) {
        g_tilt_enabled =
            enabled;
    }

    int new_real =
        g_pickup_enabled ||
        g_synth_enabled ||
        g_tilt_enabled;

    if (old_real != new_real) {
        if (g_pickup_handle >= 0) {
            int r = g_orig_activate(
                dev,
                g_pickup_handle,
                new_real);
            LOGI("activate pickup handle=%d -> rc=%d", g_pickup_handle, r);
            if (rc == 0) rc = r;
        }

        if (rc != 0 && g_pickup_handle >= 0) {
            g_pickup_enabled =
                old_pickup;

            g_synth_enabled =
                old_synth;

            g_tilt_enabled =
                old_tilt;

        }
    }

    LOGI("activate handle=%d enabled=%d pickupLogical=%d synthLogical=%d tiltLogical=%d real=%d rc=%d (tilt=%d fod=%d aod=%d smd=%d hand=%d)",
         handle,
         enabled,
         g_pickup_enabled,
         g_synth_enabled,
         g_tilt_enabled,
         new_real,
         rc,
         g_tilt_handle,
         g_fod_handle,
         g_aod_handle,
         g_smd_handle,
         g_hand_handle);

    pthread_mutex_unlock(&g_lock);

    return rc;
}

static int compat_setDelay(
    sensor_dev_prefix *dev,
    int handle,
    int64_t ns)
{
    if (!g_orig_setDelay)
        return -EINVAL;

    /* Oplus step counter is synthetic but uses the native step-counter device. */
    if (handle == g_oplus_step_handle) {
        if (g_step_count_handle < 0)
            return -EINVAL;
        return g_orig_setDelay(dev, g_step_count_handle, ns);
    }

    /* No physical HAL handle exists for the synthetic Chop sensor. */
    if (handle == g_chop_handle) {
        LOGI("Chop setDelay accepted period=%" PRId64, ns);
        return 0;
    }

    if (handle == g_accel_handle || handle == g_gyro_handle) {
        pthread_mutex_lock(&g_lock);
        if (handle == g_accel_handle) g_accel_external_ns = ns;
        else g_gyro_external_ns = ns;
        int64_t actual = g_chop_enabled && ns > CHOP_INTERNAL_NS ? CHOP_INTERNAL_NS : ns;
        int rc = g_orig_setDelay(dev, handle, actual);
        pthread_mutex_unlock(&g_lock);
        return rc;
    }
    if (g_aod_als_handle >= 0 && handle == g_aod_als_handle) {
        return g_als_factory_handle >= 0 ? g_orig_setDelay(dev, g_als_factory_handle, ns) : 0;
    }
    if (g_als_handle >= 0 && handle == g_als_handle) {
        if (g_als_raw_handle >= 0) {
            g_orig_setDelay(dev, g_als_raw_handle, ns);
        }
        return g_orig_setDelay(dev, handle, ns);
    }

    if (handle == g_synth_handle ||
        handle == g_tilt_handle) {

        handle =
            g_pickup_handle;
    }

    return g_orig_setDelay(
        dev,
        handle,
        ns);
}

static int compat_batch(
    sensor_dev_prefix *dev,
    int handle,
    int flags,
    int64_t sampling_ns,
    int64_t latency_ns)
{
    if (!g_orig_batch)
        return -EINVAL;

    /* Map Oplus step-counter batching to the original on-change counter. */
    if (handle == g_oplus_step_handle) {
        if (g_step_count_handle < 0)
            return -EINVAL;
        int rc = g_orig_batch(dev, g_step_count_handle, flags,
                              sampling_ns, latency_ns);
        LOGI("Oplus step bridge batch sampling=%" PRId64 " latency=%" PRId64 " rc=%d",
             sampling_ns, latency_ns, rc);
        return rc;
    }

    /* Chop is synthetic: its physical IMU batching is managed internally. */
    if (handle == g_chop_handle) {
        LOGI("Chop batch accepted sampling=%" PRId64 " latency=%" PRId64,
             sampling_ns, latency_ns);
        return 0;
    }

    if (handle == g_accel_handle || handle == g_gyro_handle) {
        pthread_mutex_lock(&g_lock);
        if (handle == g_accel_handle) g_accel_external_ns = sampling_ns;
        else g_gyro_external_ns = sampling_ns;
        int64_t actual = g_chop_enabled && sampling_ns > CHOP_INTERNAL_NS ? CHOP_INTERNAL_NS : sampling_ns;
        int64_t actual_latency = g_chop_enabled ? (latency_ns < CHOP_BATCH_LATENCY_NS ? latency_ns : CHOP_BATCH_LATENCY_NS) : latency_ns;
        int rc = g_orig_batch(dev, handle, flags, actual, actual_latency);
        pthread_mutex_unlock(&g_lock);
        return rc;
    }
    if (g_aod_als_handle >= 0 && handle == g_aod_als_handle) {
        return g_als_factory_handle >= 0
            ? g_orig_batch(dev, g_als_factory_handle, flags, sampling_ns, latency_ns)
            : 0;
    }
    if (g_als_handle >= 0 && handle == g_als_handle) {
        pthread_mutex_lock(&g_lock);
        g_last_lux = -1.0f;
        g_last_lux_report_ts = 0;
        pthread_mutex_unlock(&g_lock);
        if (g_als_raw_handle >= 0) {
            g_orig_batch(dev, g_als_raw_handle, flags, sampling_ns, latency_ns);
        }
        return g_orig_batch(dev, handle, flags, sampling_ns, latency_ns);
    }

    if (handle == g_synth_handle ||
        handle == g_tilt_handle) {

        handle =
            g_pickup_handle;
    }

    return g_orig_batch(
        dev,
        handle,
        flags,
        sampling_ns,
        latency_ns);
}

static int compat_flush(
    sensor_dev_prefix *dev,
    int handle)
{
    if (!g_orig_flush)
        return -EINVAL;

    /*
     * Avoid returning a flush-complete event
     * carrying the real Xiaomi handle for
     * the synthetic Oplus sensor.
     */
    if (handle == g_oplus_step_handle) {
        if (g_step_count_handle < 0)
            return -EINVAL;
        return g_orig_flush(dev, g_step_count_handle);
    }

    if (handle == g_aod_als_handle && g_als_factory_handle >= 0)
        return g_orig_flush(dev, g_als_factory_handle);

    if (handle == g_synth_handle || handle == g_chop_handle)
        return -EINVAL;

    return g_orig_flush(
        dev,
        handle);
}

static int compat_inject(
    sensor_dev_prefix *dev,
    const sensors_event_t *event)
{
    if (!g_orig_inject)
        return -EINVAL;

    if (event && (event->sensor == g_synth_handle ||
                  event->sensor == g_chop_handle ||
                  event->sensor == g_oplus_step_handle ||
                  event->sensor == g_aod_als_handle))
        return -EINVAL;

    return g_orig_inject(
        dev,
        event);
}

static int ensure_scratch(
    size_t count)
{
    if (count <=
        g_scratch_cap)
        return 1;

    sensors_event_t *p =
        realloc(
            g_scratch,
            count *
            sizeof(sensors_event_t));

    if (!p)
        return 0;

    g_scratch = p;
    g_scratch_cap = count;

    return 1;
}

struct cali_point {
    float bl;
    float clear;
    float ir;
};

static const struct cali_point k_cali[] = {
    { 0.0f,    0.0f,     0.0f },
    { 10.0f,   125.0f,   15.0f },
    { 50.0f,   547.0f,   71.0f },
    { 100.0f,  1071.0f,  137.0f },
    { 150.0f,  1573.0f,  198.0f },
    { 200.0f,  2108.0f,  269.0f },
    { 250.0f,  2619.0f,  331.0f },
    { 300.0f,  3151.0f,  400.0f },
    { 350.0f,  3520.0f,  446.0f },
    { 400.0f,  3914.0f,  497.0f },
    { 450.0f,  4333.0f,  549.0f },
    { 500.0f,  4779.0f,  605.0f },
    { 550.0f,  5294.0f,  670.0f },
    { 600.0f,  5833.0f,  739.0f },
    { 650.0f,  6422.0f,  814.0f },
    { 800.0f,  8297.0f,  1041.0f },
    { 950.0f,  9742.0f,  1224.0f },
    { 1100.0f, 11436.0f, 1433.0f },
    { 1250.0f, 13139.0f, 1651.0f },
    { 1400.0f, 14667.0f, 1838.0f },
    { 1550.0f, 16309.0f, 2045.0f },
    { 1700.0f, 18034.0f, 2259.0f },
    { 1850.0f, 19634.0f, 2457.0f },
    { 2047.0f, 21931.0f, 2740.0f },
    { 2300.0f, 25363.0f, 3171.0f },
    { 2600.0f, 30336.0f, 3766.0f },
};
#define CALI_LEN (sizeof(k_cali) / sizeof(k_cali[0]))

static int g_backlight_fd = -1;

static float get_current_backlight(void) {
    if (g_backlight_fd < 0) {
        g_backlight_fd = open("/sys/class/mi_display/disp-DSI-0/backlight", O_RDONLY | O_CLOEXEC);
        if (g_backlight_fd < 0) {
            g_backlight_fd = open("/sys/devices/virtual/mi_display/disp-DSI-0/backlight", O_RDONLY | O_CLOEXEC);
        }
    }
    if (g_backlight_fd >= 0) {
        char buf[32];
        ssize_t n = pread(g_backlight_fd, buf, sizeof(buf) - 1, 0);
        if (n > 0) {
            buf[n] = '\0';
            return (float)atoi(buf);
        }
    }
    return 0.0f;
}

static void get_display_leakage(float bl, float *out_clear, float *out_ir) {
    if (bl <= 0.0f) {
        *out_clear = 0.0f;
        *out_ir = 0.0f;
        return;
    }
    if (bl >= k_cali[CALI_LEN - 1].bl) {
        float d_bl = bl - k_cali[CALI_LEN - 1].bl;
        *out_clear = k_cali[CALI_LEN - 1].clear + 16.577f * d_bl;
        *out_ir = k_cali[CALI_LEN - 1].ir + 1.983f * d_bl;
        return;
    }
    for (size_t i = 1; i < CALI_LEN; ++i) {
        if (bl <= k_cali[i].bl) {
            float frac = (bl - k_cali[i-1].bl) / (k_cali[i].bl - k_cali[i-1].bl);
            *out_clear = k_cali[i-1].clear + frac * (k_cali[i].clear - k_cali[i-1].clear);
            *out_ir = k_cali[i-1].ir + frac * (k_cali[i].ir - k_cali[i-1].ir);
            return;
        }
    }
    *out_clear = k_cali[CALI_LEN - 1].clear;
    *out_ir = k_cali[CALI_LEN - 1].ir;
}

static int compat_poll(
    sensor_dev_prefix *dev,
    sensors_event_t *out,
    int count)
{
    if (!g_orig_poll ||
        !out ||
        count <= 0) {

        return -EINVAL;
    }

    pthread_mutex_lock(&g_lock);

    int pending =
        pop_pending_locked(
            out,
            count);

    pthread_mutex_unlock(&g_lock);

    if (pending > 0)
        return pending;

    if (!ensure_scratch(
            (size_t)count)) {

        return -ENOMEM;
    }

    int n =
        g_orig_poll(
            dev,
            g_scratch,
            count);

    if (n <= 0)
        return n;

    pthread_mutex_lock(&g_lock);

    int pickup_logical =
        g_pickup_enabled;

    int synth_logical =
        g_synth_enabled;

    int tilt_logical =
        g_tilt_enabled;

    int written = 0;

    for (int i = 0;
         i < n;
         ++i) {

        sensors_event_t ev =
            g_scratch[i];

        /*
         * Translate the real Xiaomi/Android step counter into the six-value
         * event shape consumed by HealthService's Oplus StepDataPreHandler:
         *   [0] cumulative steps, [2] state, [3] minute delta,
         *   [4] cumulative run steps, [5] cumulative walk steps.
         * Le/c.a() defaults state to 6 when the array is short; explicitly
         * use that neutral state and zero minute/run/walk offsets here.
         */
        if (g_step_count_handle >= 0 &&
            ev.sensor == g_step_count_handle &&
            g_oplus_step_enabled) {
            sensors_event_t step_ev = ev;
            step_ev.version = sizeof(sensors_event_t);
            step_ev.sensor = g_oplus_step_handle;
            step_ev.type = OPLUS_STEP_COUNTER_TYPE;
            memset(step_ev.data, 0, sizeof(step_ev.data));
            /* TYPE_STEP_COUNTER is uint64_t, not float data[0]. */
            step_ev.data[0] = (float)ev.u64.step_counter;
            step_ev.data[2] = 6.0f;
            step_ev.data[3] = 0.0f;
            step_ev.data[4] = 0.0f;
            step_ev.data[5] = 0.0f;

            if (written < count)
                out[written++] = step_ev;
            else
                queue_pending_locked(&step_ev);

            ++g_step_bridge_events;
            if (g_step_bridge_events <= 5 ||
                (g_step_bridge_events % 100) == 0) {
                LOGI("Oplus step bridge event raw=%" PRIu64 " emitted_float=%.0f timestamp=%" PRId64 " emitted=%u",
                     ev.u64.step_counter, step_ev.data[0], ev.timestamp,
                     g_step_bridge_events);
            }

            /* Do not leak an unrequested native event to SensorService. */
            if (!g_native_step_enabled)
                continue;
        }

        if (g_chop_enabled) {
            int64_t chop_ts = 0;
            if (chop_feed_event_locked(&ev, &chop_ts)) {
                sensors_event_t chop_ev;
                memset(&chop_ev, 0, sizeof(chop_ev));
                chop_ev.version = sizeof(sensors_event_t);
                chop_ev.sensor = g_chop_handle;
                chop_ev.type = RODIN_CHOP_TYPE;
                chop_ev.timestamp = chop_ts;
                chop_ev.data[0] = 1.0f;
                if (written < count) out[written++] = chop_ev;
                else queue_pending_locked(&chop_ev);
            }
        }

        int is_als = (g_als_handle >= 0 && ev.sensor == g_als_handle);
        if (is_als) {
            /* Drop dummy/stale events from real HAL (e.g. boot-time 1.00) */
            continue;
        }

        int is_als_factory = ((g_als_factory_handle >= 0 && ev.sensor == g_als_factory_handle) ||
                              ev.type == XIAOMI_ALS_FACTORY_TYPE);
        if (is_als_factory) {
            if (g_aod_als_enabled && g_aod_als_handle >= 0) {
                /* als_factory_str stays alive in MTK SCP during OFF/DOZE.
                 * data[4] = raw clear, data[5] = raw IR; pixels above the top-bezel ALS
                 * are off in AOD/OFF so leakage = 0. */
                float c_net = ev.data[4];
                float ir_net = ev.data[5];
                if (c_net < 0.0f) c_net = 0.0f;
                if (ir_net < 0.0f) ir_net = 0.0f;

                float lux = 0.0f;
                if (c_net >= 80.0f) {
                    float ratio = ir_net / (c_net + 0.001f);
                    float scale = 79.832f / 6400.0f;
                    if (ratio < 4.9f) {
                        float l1 = (c_net - 0.265f * ir_net) * scale;
                        float l2 = (0.797f * c_net - 0.160f * ir_net) * scale;
                        lux = (l1 > l2) ? l1 : l2;
                    } else {
                        lux = (c_net * 0.10f) * scale;
                    }
                    if (lux < 0.0f) lux = 0.0f;
                }

                int64_t now_ts = ev.timestamp;
                float diff = fabsf(lux - g_last_aod_lux);
                if (g_aod_first_sample_pending || g_last_aod_lux < 0.0f || diff >= 1.0f ||
                    (diff / (g_last_aod_lux + 0.1f) >= 0.05f) ||
                    (lux == 0.0f && g_last_aod_lux > 0.0f) ||
                    (now_ts - g_last_aod_lux_ts >= 1000000000LL)) {

                    g_aod_first_sample_pending = 0;
                    g_last_aod_lux = lux;
                    g_last_aod_lux_ts = now_ts;

                    sensors_event_t aod_syn;
                    memset(&aod_syn, 0, sizeof(aod_syn));
                    aod_syn.version = sizeof(sensors_event_t);
                    aod_syn.sensor = g_aod_als_handle;
                    aod_syn.type = OPLUS_AOD_LIGHT_TYPE;
                    aod_syn.timestamp = now_ts;
                    aod_syn.data[0] = lux;

                    if (written < count) {
                        out[written++] = aod_syn;
                    } else {
                        queue_pending_locked(&aod_syn);
                    }

                    LOGI("synthesized AOD ALS lux=%.2f (c_raw=%.1f ir_raw=%.1f) -> handle=%d",
                         lux, c_net, ir_net, aod_syn.sensor);
                }
            }

            if (g_als_factory_external_enabled) {
                if (written < count)
                    out[written++] = ev;
                else
                    queue_pending_locked(&ev);
            }
            continue;
        }

        int is_als_raw = ((g_als_raw_handle >= 0 && ev.sensor == g_als_raw_handle) ||
                          ev.type == XIAOMI_ALS_RAW_TYPE);
        if (is_als_raw) {
            float clear = ev.data[0];
            float ir = ev.data[1];

            float bl = get_current_backlight();
            float leak_c = 0.0f, leak_ir = 0.0f;
            get_display_leakage(bl, &leak_c, &leak_ir);

            float c_net = clear - leak_c;
            float ir_net = ir - leak_ir;
            if (c_net < 0.0f) c_net = 0.0f;
            if (ir_net < 0.0f) ir_net = 0.0f;

            float lux = 0.0f;
            if (c_net >= 80.0f) {
                float ratio = ir_net / (c_net + 0.001f);
                float scale = 79.832f / 6400.0f;
                if (ratio < 4.9f) {
                    float l1 = (c_net - 0.265f * ir_net) * scale;
                    float l2 = (0.797f * c_net - 0.160f * ir_net) * scale;
                    lux = (l1 > l2) ? l1 : l2;
                } else {
                    lux = (c_net * 0.10f) * scale;
                }
                if (lux < 0.0f) lux = 0.0f;
            }

            if (written < count) {
                out[written++] = ev;
            } else {
                queue_pending_locked(&ev);
            }

            if (g_als_enabled) {
                int64_t now_ts = ev.timestamp;
                float med_lux = als_median_push(lux);
                float filtered_lux = med_lux;

                if (g_als_ema_lux < 0.0f) {
                    /* First sample after screen-on: respond immediately. */
                    g_als_ema_lux = med_lux;
                    g_als_dark_streak = 0;
                    filtered_lux = med_lux;
                } else {
                    /* Reject sudden deep drops (e.g. dark status bar or brief shadow over
                     * top-bezel ALS while backlight is high) unless sustained for >= 4 samples. */
                    int is_steep_drop = (g_als_ema_lux >= 8.0f && med_lux < g_als_ema_lux * 0.25f);
                    if (is_steep_drop && g_als_dark_streak < 4) {
                        g_als_dark_streak++;
                        filtered_lux = g_als_ema_lux;
                    } else {
                        if (!is_steep_drop) {
                            g_als_dark_streak = 0;
                        }
                        /* Smooth asymmetric EMA: gentle darkening, responsive brightening. */
                        float alpha = (med_lux > g_als_ema_lux) ? 0.22f : 0.10f;
                        g_als_ema_lux = g_als_ema_lux + alpha * (med_lux - g_als_ema_lux);
                        if (med_lux == 0.0f && g_als_ema_lux < 0.5f && g_als_dark_streak >= 4) {
                            g_als_ema_lux = 0.0f;
                        }
                        filtered_lux = g_als_ema_lux;
                    }
                }

                float diff = fabsf(filtered_lux - g_last_lux);
                int64_t dt_ns = now_ts - g_last_lux_report_ts;
                float min_rel = g_last_lux * 0.12f;
                float thresh = (min_rel > 2.0f) ? min_rel : 2.0f;

                if (g_last_lux < 0.0f ||
                    (dt_ns >= 400000000LL && diff >= thresh) ||
                    (filtered_lux == 0.0f && g_last_lux > 0.0f && g_als_dark_streak >= 4) ||
                    (dt_ns >= 2000000000LL && diff >= 0.5f) ||
                    (dt_ns >= 2500000000LL)) {

                    g_last_lux = filtered_lux;
                    g_last_lux_report_ts = now_ts;

                    sensors_event_t syn;
                    memset(&syn, 0, sizeof(syn));
                    syn.version = sizeof(sensors_event_t);
                    syn.sensor = g_als_handle >= 0 ? g_als_handle : 5;
                    syn.type = SENSOR_TYPE_LIGHT;
                    syn.timestamp = now_ts;
                    syn.data[0] = filtered_lux;

                    if (written < count) {
                        out[written++] = syn;
                    } else {
                        queue_pending_locked(&syn);
                    }

                    LOGI("synthesized front ALS lux=%.2f (raw=%.2f med=%.2f c_net=%.1f bl=%.0f) -> handle=%d",
                         filtered_lux, lux, med_lux, c_net, bl, syn.sensor);
                }
            }
            continue;
        }

        int is_pickup =
            (g_pickup_handle >= 0 &&
             ev.sensor ==
                g_pickup_handle);

        int is_tilt =
            (g_tilt_handle >= 0 &&
             ev.sensor ==
                g_tilt_handle);

        if (!is_pickup) {
            /* Oplus expects 0 for lift; the MTK tilt detector emits 1. */
            if (is_tilt && ev.data[0] > 0.0f)
                ev.data[0] = 0.0f;

            if (written < count)
                out[written++] = ev;

            continue;
        }

        /*
         * Preserve the real Xiaomi pickup event only
         * if some real client actually enabled
         * the Xiaomi pickup sensor.
         */
        if (is_pickup && pickup_logical &&
            written < count) {

            out[written++] = ev;
        }

        /* Xiaomi pickup fires on gentler motion than MTK tilt. */
        if (ev.data[0] == 1.0f && (synth_logical || tilt_logical)) {
                sensors_event_t syn =
                    ev;

                syn.sensor =
                    tilt_logical ? g_tilt_handle : g_synth_handle;

                syn.type =
                    tilt_logical ? MTK_TILT_TYPE : OPLUS_TILT_TYPE;

                memset(
                    syn.data,
                    0,
                    sizeof(syn.data));

                if (written < count) {
                    out[written++] =
                        syn;
                } else {
                    queue_pending_locked(
                        &syn);
                }

                LOGI("instant pickup trigger (handle=%d val=%.1f) -> tilt type=%d value=0 ts=%" PRId64,
                     ev.sensor,
                     ev.data[0],
                     syn.type,
                     syn.timestamp);

                if (tilt_logical && synth_logical) {
                    syn.sensor = g_synth_handle;
                    syn.type = OPLUS_TILT_TYPE;
                    if (written < count)
                        out[written++] = syn;
                    else
                        queue_pending_locked(&syn);
                }
        }
    }

    pthread_mutex_unlock(&g_lock);

    /*
     * It is possible that the real poll returned
     * only a suppressed Xiaomi pickup event with
     * no synthetic event (for example value=2).
     * Poll again rather than returning zero.
     */
    if (written == 0) {
        return compat_poll(
            dev,
            out,
            count);
    }

    return written;
}

static int compat_close(
    hw_device_t *hw)
{
    sensor_dev_prefix *dev =
        (sensor_dev_prefix *)hw;

    pthread_mutex_lock(&g_lock);

    int (*orig_close)(
        hw_device_t *) =
        g_orig_close;

    /*
     * Restore the real MTK callback table before
     * handing the genuine object back to its close.
     */
    if (dev == g_dev) {
        dev->common.close =
            g_orig_close;

        dev->activate =
            g_orig_activate;

        dev->setDelay =
            g_orig_setDelay;

        dev->poll =
            g_orig_poll;

        dev->batch =
            g_orig_batch;

        dev->flush =
            g_orig_flush;

        dev->inject_sensor_data =
            g_orig_inject;

        g_dev = NULL;

        g_pickup_enabled = 0;
        g_synth_enabled = 0;
        g_tilt_enabled = 0;
        g_als_enabled = 0;
        g_chop_enabled = 0;
        g_oplus_step_enabled = 0;
        g_native_step_enabled = 0;
        g_step_bridge_events = 0;
        g_accel_external_enabled = 0;
        g_gyro_external_enabled = 0;
        g_chop_accel_mag = 0.0f;
        g_chop_accel_ts = 0;
        g_chop_gyro_armed = 1;
        g_chop_pulse_count = 0;
        memset(g_chop_pulses, 0, sizeof(g_chop_pulses));
        memset(g_chop_pulse_dirs, 0, sizeof(g_chop_pulse_dirs));
        g_chop_last_trigger_ts = 0;
        g_chop_veto_until_ts = 0;
            g_chop_freefall_start_ts = 0;
        g_last_lux = -1.0f;
        g_last_lux_report_ts = 0;

        if (g_backlight_fd >= 0) {
            close(g_backlight_fd);
            g_backlight_fd = -1;
        }

        g_pending_head = 0;
        g_pending_count = 0;
    }

    pthread_mutex_unlock(&g_lock);

    if (orig_close)
        return orig_close(hw);

    return 0;
}

static int compat_open(
    const hw_module_t *module,
    const char *id,
    hw_device_t **device)
{
    (void)module;

    if (!device)
        return -EINVAL;

    if (!ensure_real() ||
        !g_real_module->common.methods ||
        !g_real_module->common.methods->open) {

        LOGE("real module/open unavailable");
        return -ENODEV;
    }

    hw_device_t *real_hw =
        NULL;

    int rc =
        g_real_module->common.methods->open(
            &g_real_module->common,
            id,
            &real_hw);

    if (rc != 0 ||
        !real_hw) {

        LOGE("real open failed rc=%d dev=%p",
             rc,
             real_hw);

        return rc ?
            rc :
            -ENODEV;
    }

    sensor_dev_prefix *dev =
        (sensor_dev_prefix *)real_hw;

    pthread_mutex_lock(&g_lock);

    g_real_opened = 1;

    /*
     * IMPORTANT:
     * Do not query/cache the MTK sensor list here.
     * Let the multihal request it through
     * compat_get_sensors_list() at the normal time.
     */

    if (g_dev &&
        g_dev != dev) {

        LOGE("unexpected second sensor device %p existing=%p",
             dev,
             g_dev);

        pthread_mutex_unlock(
            &g_lock);

        if (real_hw->close)
            real_hw->close(
                real_hw);

        return -EBUSY;
    }

    if (!g_dev) {
        g_dev = dev;

        g_orig_close =
            dev->common.close;

        g_orig_activate =
            dev->activate;

        g_orig_setDelay =
            dev->setDelay;

        g_orig_poll =
            dev->poll;

        g_orig_batch =
            dev->batch;

        g_orig_flush =
            dev->flush;

        g_orig_inject =
            dev->inject_sensor_data;

        dev->common.close =
            compat_close;

        dev->activate =
            compat_activate;

        dev->setDelay =
            compat_setDelay;

        dev->poll =
            compat_poll;

        dev->batch =
            compat_batch;

        dev->flush =
            compat_flush;

        dev->inject_sensor_data =
            compat_inject;

        LOGI("patched real MTK device=%p pickupHandle=%d synthHandle=%d",
             dev,
             g_pickup_handle,
             g_synth_handle);
    }

    pthread_mutex_unlock(
        &g_lock);

    *device =
        real_hw;

    return 0;
}

static int compat_get_sensors_list(
    sensors_module_t *module,
    const sensor_t **list)
{
    (void)module;

    if (!list)
        return -EINVAL;

    if (!ensure_real())
        return 0;

    pthread_mutex_lock(&g_lock);

    int count =
        build_sensor_list_locked();

    *list =
        g_list;

    pthread_mutex_unlock(&g_lock);

    return count;
}

static int compat_set_operation_mode(
    unsigned int mode)
{
    if (!ensure_real() ||
        !g_real_module->set_operation_mode) {

        return -EINVAL;
    }

    return
        g_real_module->
        set_operation_mode(
            mode);
}

static hw_module_methods_t
g_methods = {
    .open = compat_open
};

__attribute__((visibility("default")))
sensors_module_t HMI = {
    .common = {
        .tag = HW_MODULE_TAG,
        .module_api_version = 1,
        .hal_api_version = 0,

        .id = "sensors",

        .name =
            "Rodin Oplus Sensor Compatibility HAL",

        .author =
            "RodinCompat",

        .methods =
            &g_methods,

        .dso =
            NULL,

        .reserved =
            {0}
    },

    .get_sensors_list =
        compat_get_sensors_list,

    .set_operation_mode =
        compat_set_operation_mode
};
