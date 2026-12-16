// Orchard Audio: a Core Audio server plug-in that gives macOS a microphone and speakers backed
// by the host PC.
//
// QEMU's emulated sound cards have no macOS driver, so a guest without this plug-in has no
// audio devices at all. This user-space plug-in (no kernel extension, SIP unchanged) adds one
// device, "Orchard Audio", with a mono input and a stereo output at 48 kHz. It connects to
// orchard-agent on the loopback interface, which relays the audio to and from wsmd on the
// host. wsmd opens the host microphone only while a macOS app is recording.
//
// Wire format (both directions, little-endian): an 8-byte header {u8 type, u8[3] zero,
// u32 payload length} followed by the payload.
//   1 OUT_PCM  plug-in -> host   float32 interleaved stereo, 48 kHz
//   2 IN_PCM   host -> plug-in   float32 mono, 48 kHz
//   3 STATE    plug-in -> host   1 byte: bit 0 = an app is recording, bit 1 = output is running
//
// Build: clang -bundle -arch x86_64 -O2 -framework CoreAudio -framework CoreFoundation \
//          -o OrchardAudio OrchardAudio.c

#include <CoreAudio/AudioServerPlugIn.h>
#include <arpa/inet.h>
#include <errno.h>
#include <fcntl.h>
#include <mach/mach_time.h>
#include <netinet/in.h>
#include <netinet/tcp.h>
#include <poll.h>
#include <pthread.h>
#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <unistd.h>

#define kPlugInBundleID "dev.orchard.audio"
#define kResourcesDir "/Library/Audio/Plug-Ins/HAL/OrchardAudio.driver/Contents/Resources/"
#define kDefaultAgentPort 47901

enum {
    kObj_PlugIn = kAudioObjectPlugInObject,
    kObj_Device = 2,
    kObj_InStream = 3,
    kObj_OutStream = 4,
};

#define kSampleRate 48000.0
#define kInChannels 1
#define kOutChannels 2
#define kZeroTimeStampPeriod 16384
#define kLatencyFrames 0
#define kSafetyOffsetFrames 0

enum { kMsgOutPcm = 1, kMsgInPcm = 2, kMsgState = 3 };

// MARK: - Lock-free single-producer single-consumer float ring

typedef struct {
    float* buf;
    uint32_t cap;  // samples, power of two
    _Atomic uint64_t w;
    _Atomic uint64_t r;
} Ring;

static void ring_init(Ring* rb, uint32_t cap) {
    rb->buf = calloc(cap, sizeof(float));
    rb->cap = cap;
    atomic_init(&rb->w, 0);
    atomic_init(&rb->r, 0);
}

static uint64_t ring_avail(Ring* rb) {
    return atomic_load_explicit(&rb->w, memory_order_acquire) - atomic_load_explicit(&rb->r, memory_order_acquire);
}

// Producer side. Drops what does not fit (never blocks).
static void ring_write(Ring* rb, const float* src, uint32_t n) {
    uint64_t w = atomic_load_explicit(&rb->w, memory_order_relaxed);
    uint64_t r = atomic_load_explicit(&rb->r, memory_order_acquire);
    uint64_t space = rb->cap - (w - r);
    if (n > space) n = (uint32_t)space;
    for (uint32_t i = 0; i < n; i++) rb->buf[(w + i) & (rb->cap - 1)] = src[i];
    atomic_store_explicit(&rb->w, w + n, memory_order_release);
}

// Consumer side. Returns the number of samples copied.
static uint32_t ring_read(Ring* rb, float* dst, uint32_t n) {
    uint64_t r = atomic_load_explicit(&rb->r, memory_order_relaxed);
    uint64_t w = atomic_load_explicit(&rb->w, memory_order_acquire);
    uint64_t avail = w - r;
    if (n > avail) n = (uint32_t)avail;
    for (uint32_t i = 0; i < n; i++) dst[i] = rb->buf[(r + i) & (rb->cap - 1)];
    atomic_store_explicit(&rb->r, r + n, memory_order_release);
    return n;
}

// Consumer side: discard the oldest samples so that at most `keep` remain.
static void ring_trim(Ring* rb, uint64_t keep) {
    uint64_t r = atomic_load_explicit(&rb->r, memory_order_relaxed);
    uint64_t w = atomic_load_explicit(&rb->w, memory_order_acquire);
    if (w - r > keep) atomic_store_explicit(&rb->r, w - keep, memory_order_release);
}

// MARK: - State

static AudioServerPlugInHostRef gHost = NULL;
static _Atomic uint32_t gRefCount = 0;
static pthread_mutex_t gStateMutex = PTHREAD_MUTEX_INITIALIZER;
static UInt32 gIORunning = 0;
static UInt64 gAnchorHostTime = 0;
static UInt64 gTimeStampCount = 0;
static Float64 gHostTicksPerFrame = 0;
static UInt32 gInStreamActive = 1;
static UInt32 gOutStreamActive = 1;

static Ring gMicRing;  // host microphone, mono
static Ring gOutRing;  // macOS output, stereo interleaved
static _Atomic uint64_t gLastInputRead = 0;
static _Atomic uint64_t gLastOutputWrite = 0;
static _Atomic int gMicPrimed = 0;

// Input jitter buffer: start playing after 30 ms, never hold more than 120 ms.
#define kMicPrimeSamples (48 * 30)
#define kMicMaxSamples (48 * 120)

// MARK: - Interface declarations

static HRESULT Orchard_QueryInterface(void* inDriver, REFIID inUUID, LPVOID* outInterface);
static ULONG Orchard_AddRef(void* inDriver);
static ULONG Orchard_Release(void* inDriver);
static OSStatus Orchard_Initialize(AudioServerPlugInDriverRef inDriver, AudioServerPlugInHostRef inHost);
static OSStatus Orchard_CreateDevice(AudioServerPlugInDriverRef, CFDictionaryRef, const AudioServerPlugInClientInfo*, AudioObjectID*);
static OSStatus Orchard_DestroyDevice(AudioServerPlugInDriverRef, AudioObjectID);
static OSStatus Orchard_AddDeviceClient(AudioServerPlugInDriverRef, AudioObjectID, const AudioServerPlugInClientInfo*);
static OSStatus Orchard_RemoveDeviceClient(AudioServerPlugInDriverRef, AudioObjectID, const AudioServerPlugInClientInfo*);
static OSStatus Orchard_PerformDeviceConfigurationChange(AudioServerPlugInDriverRef, AudioObjectID, UInt64, void*);
static OSStatus Orchard_AbortDeviceConfigurationChange(AudioServerPlugInDriverRef, AudioObjectID, UInt64, void*);
static Boolean Orchard_HasProperty(AudioServerPlugInDriverRef, AudioObjectID, pid_t, const AudioObjectPropertyAddress*);
static OSStatus Orchard_IsPropertySettable(AudioServerPlugInDriverRef, AudioObjectID, pid_t, const AudioObjectPropertyAddress*, Boolean*);
static OSStatus Orchard_GetPropertyDataSize(AudioServerPlugInDriverRef, AudioObjectID, pid_t, const AudioObjectPropertyAddress*, UInt32, const void*, UInt32*);
static OSStatus Orchard_GetPropertyData(AudioServerPlugInDriverRef, AudioObjectID, pid_t, const AudioObjectPropertyAddress*, UInt32, const void*, UInt32, UInt32*, void*);
static OSStatus Orchard_SetPropertyData(AudioServerPlugInDriverRef, AudioObjectID, pid_t, const AudioObjectPropertyAddress*, UInt32, const void*, UInt32, const void*);
static OSStatus Orchard_StartIO(AudioServerPlugInDriverRef, AudioObjectID, UInt32);
static OSStatus Orchard_StopIO(AudioServerPlugInDriverRef, AudioObjectID, UInt32);
static OSStatus Orchard_GetZeroTimeStamp(AudioServerPlugInDriverRef, AudioObjectID, UInt32, Float64*, UInt64*, UInt64*);
static OSStatus Orchard_WillDoIOOperation(AudioServerPlugInDriverRef, AudioObjectID, UInt32, UInt32, Boolean*, Boolean*);
static OSStatus Orchard_BeginIOOperation(AudioServerPlugInDriverRef, AudioObjectID, UInt32, UInt32, UInt32, const AudioServerPlugInIOCycleInfo*);
static OSStatus Orchard_DoIOOperation(AudioServerPlugInDriverRef, AudioObjectID, AudioObjectID, UInt32, UInt32, UInt32, const AudioServerPlugInIOCycleInfo*, void*, void*);
static OSStatus Orchard_EndIOOperation(AudioServerPlugInDriverRef, AudioObjectID, UInt32, UInt32, UInt32, const AudioServerPlugInIOCycleInfo*);

static AudioServerPlugInDriverInterface gInterface = {
    NULL,
    Orchard_QueryInterface,
    Orchard_AddRef,
    Orchard_Release,
    Orchard_Initialize,
    Orchard_CreateDevice,
    Orchard_DestroyDevice,
    Orchard_AddDeviceClient,
    Orchard_RemoveDeviceClient,
    Orchard_PerformDeviceConfigurationChange,
    Orchard_AbortDeviceConfigurationChange,
    Orchard_HasProperty,
    Orchard_IsPropertySettable,
    Orchard_GetPropertyDataSize,
    Orchard_GetPropertyData,
    Orchard_SetPropertyData,
    Orchard_StartIO,
    Orchard_StopIO,
    Orchard_GetZeroTimeStamp,
    Orchard_WillDoIOOperation,
    Orchard_BeginIOOperation,
    Orchard_DoIOOperation,
    Orchard_EndIOOperation,
};
static AudioServerPlugInDriverInterface* gInterfacePtr = &gInterface;
static AudioServerPlugInDriverRef gDriverRef = &gInterfacePtr;

// MARK: - Factory and IUnknown

__attribute__((visibility("default"))) void* OrchardAudio_Create(CFAllocatorRef inAllocator, CFUUIDRef inRequestedTypeUUID) {
    (void)inAllocator;
    if (CFEqual(inRequestedTypeUUID, kAudioServerPlugInTypeUUID)) return gDriverRef;
    return NULL;
}

static HRESULT Orchard_QueryInterface(void* inDriver, REFIID inUUID, LPVOID* outInterface) {
    if (inDriver != gDriverRef || outInterface == NULL) return kAudioHardwareBadObjectError;
    CFUUIDRef requested = CFUUIDCreateFromUUIDBytes(NULL, inUUID);
    HRESULT result = E_NOINTERFACE;
    if (CFEqual(requested, IUnknownUUID) || CFEqual(requested, kAudioServerPlugInDriverInterfaceUUID)) {
        atomic_fetch_add(&gRefCount, 1);
        *outInterface = gDriverRef;
        result = S_OK;
    }
    CFRelease(requested);
    return result;
}

static ULONG Orchard_AddRef(void* inDriver) {
    if (inDriver != gDriverRef) return 0;
    return atomic_fetch_add(&gRefCount, 1) + 1;
}

static ULONG Orchard_Release(void* inDriver) {
    if (inDriver != gDriverRef) return 0;
    uint32_t old = atomic_load(&gRefCount);
    while (old > 0 && !atomic_compare_exchange_weak(&gRefCount, &old, old - 1)) {
    }
    return old > 0 ? old - 1 : 0;
}

// MARK: - Relay connection

static uint64_t ms_to_ticks(uint64_t ms) {
    mach_timebase_info_data_t tb;
    mach_timebase_info(&tb);
    return ms * 1000000ull * tb.denom / tb.numer;
}

static int read_small_file(const char* name, char* out, size_t cap) {
    char path[512];
    snprintf(path, sizeof path, "%s%s", kResourcesDir, name);
    int fd = open(path, O_RDONLY | O_CLOEXEC);
    if (fd < 0) return -1;
    ssize_t n = read(fd, out, cap - 1);
    close(fd);
    if (n < 0) return -1;
    out[n] = 0;
    while (n > 0 && (out[n - 1] == '\n' || out[n - 1] == '\r' || out[n - 1] == ' ')) out[--n] = 0;
    return (int)n;
}

static int send_all(int fd, const void* data, size_t len) {
    const uint8_t* p = data;
    while (len > 0) {
        ssize_t n = send(fd, p, len, 0);
        if (n < 0 && errno == EINTR) continue;
        if (n <= 0) return -1;
        p += n;
        len -= (size_t)n;
    }
    return 0;
}

static int send_frame(int fd, uint8_t type, const void* payload, uint32_t len) {
    uint8_t hdr[8] = {type, 0, 0, 0, (uint8_t)len, (uint8_t)(len >> 8), (uint8_t)(len >> 16), (uint8_t)(len >> 24)};
    if (send_all(fd, hdr, sizeof hdr) != 0) return -1;
    return len ? send_all(fd, payload, len) : 0;
}

static int connect_agent(void) {
    char token[256] = {0};
    char port_text[16] = {0};
    if (read_small_file("agent-token", token, sizeof token) <= 0) return -1;
    int port = kDefaultAgentPort;
    if (read_small_file("agent-port", port_text, sizeof port_text) > 0) {
        int p = atoi(port_text);
        if (p > 0 && p < 65536) port = p;
    }
    int fd = socket(AF_INET, SOCK_STREAM, 0);
    if (fd < 0) return -1;
    int on = 1;
    setsockopt(fd, SOL_SOCKET, SO_NOSIGPIPE, &on, sizeof on);
    setsockopt(fd, IPPROTO_TCP, TCP_NODELAY, &on, sizeof on);
    struct timeval tv = {2, 0};
    setsockopt(fd, SOL_SOCKET, SO_SNDTIMEO, &tv, sizeof tv);
    struct sockaddr_in addr = {0};
    addr.sin_len = sizeof addr;
    addr.sin_family = AF_INET;
    addr.sin_port = htons((uint16_t)port);
    addr.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
    if (connect(fd, (struct sockaddr*)&addr, sizeof addr) != 0) {
        close(fd);
        return -1;
    }
    char hello[400];
    int n = snprintf(hello, sizeof hello, "{\"cmd\":\"audio_device\",\"token\":\"%s\"}\n", token);
    if (n <= 0 || send_all(fd, hello, (size_t)n) != 0) {
        close(fd);
        return -1;
    }
    // The agent answers with one JSON line before the binary stream starts.
    char line[256];
    size_t got = 0;
    while (got < sizeof line - 1) {
        struct pollfd pfd = {fd, POLLIN, 0};
        if (poll(&pfd, 1, 3000) <= 0) break;
        ssize_t r = recv(fd, line + got, 1, 0);
        if (r <= 0) break;
        if (line[got] == '\n') {
            line[got] = 0;
            if (strstr(line, "\"ok\":true") != NULL) return fd;
            break;
        }
        got++;
    }
    close(fd);
    return -1;
}

static void* relay_thread(void* arg) {
    (void)arg;
    const uint64_t active_window = ms_to_ticks(300);
    const uint64_t heartbeat = ms_to_ticks(1000);
    float out_chunk[2048];
    uint8_t rx[16384];
    size_t rx_len = 0;
    for (;;) {
        int fd = connect_agent();
        if (fd < 0) {
            // Keep the output ring from holding stale audio while disconnected.
            float sink[4096];
            while (ring_read(&gOutRing, sink, 4096) > 0) {
            }
            sleep(2);
            continue;
        }
        rx_len = 0;
        int last_state = -1;
        uint64_t last_state_sent = 0;
        for (;;) {
            uint64_t now = mach_absolute_time();
            int recording = now - atomic_load(&gLastInputRead) < active_window;
            int playing = now - atomic_load(&gLastOutputWrite) < active_window;
            int state = (recording ? 1 : 0) | (playing ? 2 : 0);
            if (state != last_state || now - last_state_sent > heartbeat) {
                uint8_t s = (uint8_t)state;
                if (send_frame(fd, kMsgState, &s, 1) != 0) break;
                last_state = state;
                last_state_sent = now;
            }
            int failed = 0;
            for (;;) {
                uint32_t n = ring_read(&gOutRing, out_chunk, 2048);
                if (n == 0) break;
                if (playing && send_frame(fd, kMsgOutPcm, out_chunk, n * sizeof(float)) != 0) {
                    failed = 1;
                    break;
                }
            }
            if (failed) break;

            struct pollfd pfd = {fd, POLLIN, 0};
            int timeout = (gIORunning > 0) ? 5 : 250;
            int pr = poll(&pfd, 1, timeout);
            if (pr < 0 && errno != EINTR) break;
            if (pr > 0) {
                ssize_t r = recv(fd, rx + rx_len, sizeof rx - rx_len, 0);
                if (r <= 0) break;
                rx_len += (size_t)r;
                size_t off = 0;
                while (rx_len - off >= 8) {
                    uint8_t type = rx[off];
                    uint32_t len = (uint32_t)rx[off + 4] | ((uint32_t)rx[off + 5] << 8) | ((uint32_t)rx[off + 6] << 16) |
                                   ((uint32_t)rx[off + 7] << 24);
                    if (len > sizeof rx - 8) {
                        failed = 1;
                        break;
                    }
                    if (rx_len - off < 8 + len) break;
                    if (type == kMsgInPcm && recording) {
                        ring_write(&gMicRing, (const float*)(rx + off + 8), len / sizeof(float));
                    }
                    off += 8 + len;
                }
                if (failed) break;
                memmove(rx, rx + off, rx_len - off);
                rx_len -= off;
            }
        }
        close(fd);
    }
    return NULL;
}

// MARK: - Basic operations

static OSStatus Orchard_Initialize(AudioServerPlugInDriverRef inDriver, AudioServerPlugInHostRef inHost) {
    if (inDriver != gDriverRef) return kAudioHardwareBadObjectError;
    gHost = inHost;
    mach_timebase_info_data_t tb;
    mach_timebase_info(&tb);
    Float64 ticks_per_second = 1.0e9 * (Float64)tb.denom / (Float64)tb.numer;
    gHostTicksPerFrame = ticks_per_second / kSampleRate;
    ring_init(&gMicRing, 1 << 15);
    ring_init(&gOutRing, 1 << 16);
    pthread_t t;
    pthread_attr_t attr;
    pthread_attr_init(&attr);
    pthread_attr_setdetachstate(&attr, PTHREAD_CREATE_DETACHED);
    pthread_create(&t, &attr, relay_thread, NULL);
    pthread_attr_destroy(&attr);
    return noErr;
}

static OSStatus Orchard_CreateDevice(AudioServerPlugInDriverRef d, CFDictionaryRef desc, const AudioServerPlugInClientInfo* c, AudioObjectID* out) {
    (void)d; (void)desc; (void)c; (void)out;
    return kAudioHardwareUnsupportedOperationError;
}
static OSStatus Orchard_DestroyDevice(AudioServerPlugInDriverRef d, AudioObjectID id) {
    (void)d; (void)id;
    return kAudioHardwareUnsupportedOperationError;
}
static OSStatus Orchard_AddDeviceClient(AudioServerPlugInDriverRef d, AudioObjectID id, const AudioServerPlugInClientInfo* c) {
    (void)d; (void)c;
    return id == kObj_Device ? noErr : kAudioHardwareBadObjectError;
}
static OSStatus Orchard_RemoveDeviceClient(AudioServerPlugInDriverRef d, AudioObjectID id, const AudioServerPlugInClientInfo* c) {
    (void)d; (void)c;
    return id == kObj_Device ? noErr : kAudioHardwareBadObjectError;
}
static OSStatus Orchard_PerformDeviceConfigurationChange(AudioServerPlugInDriverRef d, AudioObjectID id, UInt64 a, void* i) {
    (void)d; (void)a; (void)i;
    return id == kObj_Device ? noErr : kAudioHardwareBadObjectError;
}
static OSStatus Orchard_AbortDeviceConfigurationChange(AudioServerPlugInDriverRef d, AudioObjectID id, UInt64 a, void* i) {
    (void)d; (void)a; (void)i;
    return id == kObj_Device ? noErr : kAudioHardwareBadObjectError;
}

// MARK: - Property helpers

static AudioStreamBasicDescription stream_format(AudioObjectID stream) {
    UInt32 ch = stream == kObj_InStream ? kInChannels : kOutChannels;
    AudioStreamBasicDescription f = {0};
    f.mSampleRate = kSampleRate;
    f.mFormatID = kAudioFormatLinearPCM;
    f.mFormatFlags = kAudioFormatFlagIsFloat | kAudioFormatFlagsNativeEndian | kAudioFormatFlagIsPacked;
    f.mBytesPerPacket = 4 * ch;
    f.mFramesPerPacket = 1;
    f.mBytesPerFrame = 4 * ch;
    f.mChannelsPerFrame = ch;
    f.mBitsPerChannel = 32;
    return f;
}

#define RETURN_VALUE(type, value)                                          \
    do {                                                                   \
        if (inDataSize < sizeof(type)) return kAudioHardwareBadPropertySizeError; \
        *(type*)outData = (value);                                         \
        *outDataSize = sizeof(type);                                       \
        return noErr;                                                      \
    } while (0)

#define RETURN_CFSTRING(literal) RETURN_VALUE(CFStringRef, CFSTR(literal))

static Boolean Orchard_HasProperty(AudioServerPlugInDriverRef inDriver, AudioObjectID obj, pid_t pid, const AudioObjectPropertyAddress* a) {
    (void)pid;
    if (inDriver != gDriverRef || a == NULL) return false;
    switch (obj) {
        case kObj_PlugIn:
            switch (a->mSelector) {
                case kAudioObjectPropertyBaseClass:
                case kAudioObjectPropertyClass:
                case kAudioObjectPropertyOwner:
                case kAudioObjectPropertyManufacturer:
                case kAudioObjectPropertyOwnedObjects:
                case kAudioPlugInPropertyBoxList:
                case kAudioPlugInPropertyDeviceList:
                case kAudioPlugInPropertyTranslateUIDToDevice:
                case kAudioPlugInPropertyResourceBundle:
                    return true;
            }
            return false;
        case kObj_Device:
            switch (a->mSelector) {
                case kAudioObjectPropertyBaseClass:
                case kAudioObjectPropertyClass:
                case kAudioObjectPropertyOwner:
                case kAudioObjectPropertyName:
                case kAudioObjectPropertyManufacturer:
                case kAudioObjectPropertyOwnedObjects:
                case kAudioObjectPropertyControlList:
                case kAudioDevicePropertyDeviceUID:
                case kAudioDevicePropertyModelUID:
                case kAudioDevicePropertyTransportType:
                case kAudioDevicePropertyRelatedDevices:
                case kAudioDevicePropertyClockDomain:
                case kAudioDevicePropertyDeviceIsAlive:
                case kAudioDevicePropertyDeviceIsRunning:
                case kAudioDevicePropertyDeviceCanBeDefaultDevice:
                case kAudioDevicePropertyDeviceCanBeDefaultSystemDevice:
                case kAudioDevicePropertyLatency:
                case kAudioDevicePropertyStreams:
                case kAudioDevicePropertySafetyOffset:
                case kAudioDevicePropertyNominalSampleRate:
                case kAudioDevicePropertyAvailableNominalSampleRates:
                case kAudioDevicePropertyIsHidden:
                case kAudioDevicePropertyZeroTimeStampPeriod:
                case kAudioDevicePropertyPreferredChannelsForStereo:
                    return true;
            }
            return false;
        case kObj_InStream:
        case kObj_OutStream:
            switch (a->mSelector) {
                case kAudioObjectPropertyBaseClass:
                case kAudioObjectPropertyClass:
                case kAudioObjectPropertyOwner:
                case kAudioObjectPropertyOwnedObjects:
                case kAudioObjectPropertyName:
                case kAudioStreamPropertyIsActive:
                case kAudioStreamPropertyDirection:
                case kAudioStreamPropertyTerminalType:
                case kAudioStreamPropertyStartingChannel:
                case kAudioStreamPropertyLatency:
                case kAudioStreamPropertyVirtualFormat:
                case kAudioStreamPropertyPhysicalFormat:
                case kAudioStreamPropertyAvailableVirtualFormats:
                case kAudioStreamPropertyAvailablePhysicalFormats:
                    return true;
            }
            return false;
    }
    return false;
}

static OSStatus Orchard_IsPropertySettable(AudioServerPlugInDriverRef inDriver, AudioObjectID obj, pid_t pid, const AudioObjectPropertyAddress* a, Boolean* out) {
    if (!Orchard_HasProperty(inDriver, obj, pid, a) || out == NULL) return kAudioHardwareUnknownPropertyError;
    *out = false;
    if ((obj == kObj_InStream || obj == kObj_OutStream) &&
        (a->mSelector == kAudioStreamPropertyIsActive || a->mSelector == kAudioStreamPropertyVirtualFormat ||
         a->mSelector == kAudioStreamPropertyPhysicalFormat)) {
        *out = true;
    }
    if (obj == kObj_Device && a->mSelector == kAudioDevicePropertyNominalSampleRate) *out = true;
    return noErr;
}

static UInt32 device_stream_count(AudioObjectPropertyScope scope) {
    if (scope == kAudioObjectPropertyScopeInput || scope == kAudioObjectPropertyScopeOutput) return 1;
    return 2;
}

static OSStatus Orchard_GetPropertyDataSize(AudioServerPlugInDriverRef inDriver, AudioObjectID obj, pid_t pid, const AudioObjectPropertyAddress* a,
                                            UInt32 qsize, const void* qdata, UInt32* outDataSize) {
    (void)qsize; (void)qdata;
    if (!Orchard_HasProperty(inDriver, obj, pid, a) || outDataSize == NULL) return kAudioHardwareUnknownPropertyError;
    switch (a->mSelector) {
        case kAudioObjectPropertyBaseClass:
        case kAudioObjectPropertyClass:
            *outDataSize = sizeof(AudioClassID);
            return noErr;
        case kAudioObjectPropertyOwner:
        case kAudioPlugInPropertyTranslateUIDToDevice:
            *outDataSize = sizeof(AudioObjectID);
            return noErr;
        case kAudioObjectPropertyName:
        case kAudioObjectPropertyManufacturer:
        case kAudioDevicePropertyDeviceUID:
        case kAudioDevicePropertyModelUID:
        case kAudioPlugInPropertyResourceBundle:
            *outDataSize = sizeof(CFStringRef);
            return noErr;
        case kAudioObjectPropertyOwnedObjects:
            if (obj == kObj_PlugIn) *outDataSize = sizeof(AudioObjectID);
            else if (obj == kObj_Device) *outDataSize = device_stream_count(a->mScope) * sizeof(AudioObjectID);
            else *outDataSize = 0;
            return noErr;
        case kAudioPlugInPropertyDeviceList:
            *outDataSize = sizeof(AudioObjectID);
            return noErr;
        case kAudioPlugInPropertyBoxList:
        case kAudioObjectPropertyControlList:
            *outDataSize = 0;
            return noErr;
        case kAudioDevicePropertyRelatedDevices:
            *outDataSize = sizeof(AudioObjectID);
            return noErr;
        case kAudioDevicePropertyStreams:
            *outDataSize = device_stream_count(a->mScope) * sizeof(AudioObjectID);
            return noErr;
        case kAudioDevicePropertyNominalSampleRate:
            *outDataSize = sizeof(Float64);
            return noErr;
        case kAudioDevicePropertyAvailableNominalSampleRates:
            *outDataSize = sizeof(AudioValueRange);
            return noErr;
        case kAudioDevicePropertyPreferredChannelsForStereo:
            *outDataSize = 2 * sizeof(UInt32);
            return noErr;
        case kAudioStreamPropertyVirtualFormat:
        case kAudioStreamPropertyPhysicalFormat:
            *outDataSize = sizeof(AudioStreamBasicDescription);
            return noErr;
        case kAudioStreamPropertyAvailableVirtualFormats:
        case kAudioStreamPropertyAvailablePhysicalFormats:
            *outDataSize = sizeof(AudioStreamRangedDescription);
            return noErr;
        default:
            *outDataSize = sizeof(UInt32);
            return noErr;
    }
}

static OSStatus Orchard_GetPropertyData(AudioServerPlugInDriverRef inDriver, AudioObjectID obj, pid_t pid, const AudioObjectPropertyAddress* a,
                                        UInt32 qsize, const void* qdata, UInt32 inDataSize, UInt32* outDataSize, void* outData) {
    if (!Orchard_HasProperty(inDriver, obj, pid, a) || outDataSize == NULL || outData == NULL) return kAudioHardwareUnknownPropertyError;
    switch (obj) {
        case kObj_PlugIn:
            switch (a->mSelector) {
                case kAudioObjectPropertyBaseClass: RETURN_VALUE(AudioClassID, kAudioObjectClassID);
                case kAudioObjectPropertyClass: RETURN_VALUE(AudioClassID, kAudioPlugInClassID);
                case kAudioObjectPropertyOwner: RETURN_VALUE(AudioObjectID, kAudioObjectUnknown);
                case kAudioObjectPropertyManufacturer: RETURN_CFSTRING("Orchard");
                case kAudioObjectPropertyOwnedObjects:
                case kAudioPlugInPropertyDeviceList:
                    if (inDataSize < sizeof(AudioObjectID)) {
                        *outDataSize = 0;
                        return noErr;
                    }
                    RETURN_VALUE(AudioObjectID, kObj_Device);
                case kAudioPlugInPropertyBoxList:
                    *outDataSize = 0;
                    return noErr;
                case kAudioPlugInPropertyTranslateUIDToDevice: {
                    AudioObjectID found = kAudioObjectUnknown;
                    if (qsize == sizeof(CFStringRef) && qdata != NULL &&
                        CFStringCompare(*(const CFStringRef*)qdata, CFSTR("OrchardAudio_UID"), 0) == kCFCompareEqualTo) {
                        found = kObj_Device;
                    }
                    RETURN_VALUE(AudioObjectID, found);
                }
                case kAudioPlugInPropertyResourceBundle: RETURN_CFSTRING("");
            }
            break;
        case kObj_Device:
            switch (a->mSelector) {
                case kAudioObjectPropertyBaseClass: RETURN_VALUE(AudioClassID, kAudioObjectClassID);
                case kAudioObjectPropertyClass: RETURN_VALUE(AudioClassID, kAudioDeviceClassID);
                case kAudioObjectPropertyOwner: RETURN_VALUE(AudioObjectID, kObj_PlugIn);
                case kAudioObjectPropertyName: RETURN_CFSTRING("Orchard Audio");
                case kAudioObjectPropertyManufacturer: RETURN_CFSTRING("Orchard");
                case kAudioDevicePropertyDeviceUID: RETURN_CFSTRING("OrchardAudio_UID");
                case kAudioDevicePropertyModelUID: RETURN_CFSTRING("OrchardAudio_ModelUID");
                case kAudioDevicePropertyTransportType: RETURN_VALUE(UInt32, kAudioDeviceTransportTypeVirtual);
                case kAudioDevicePropertyRelatedDevices: RETURN_VALUE(AudioObjectID, kObj_Device);
                case kAudioDevicePropertyClockDomain: RETURN_VALUE(UInt32, 0);
                case kAudioDevicePropertyDeviceIsAlive: RETURN_VALUE(UInt32, 1);
                case kAudioDevicePropertyDeviceIsRunning: RETURN_VALUE(UInt32, gIORunning > 0 ? 1 : 0);
                case kAudioDevicePropertyDeviceCanBeDefaultDevice: RETURN_VALUE(UInt32, 1);
                case kAudioDevicePropertyDeviceCanBeDefaultSystemDevice: RETURN_VALUE(UInt32, 1);
                case kAudioDevicePropertyLatency: RETURN_VALUE(UInt32, kLatencyFrames);
                case kAudioDevicePropertySafetyOffset: RETURN_VALUE(UInt32, kSafetyOffsetFrames);
                case kAudioDevicePropertyNominalSampleRate: RETURN_VALUE(Float64, kSampleRate);
                case kAudioDevicePropertyIsHidden: RETURN_VALUE(UInt32, 0);
                case kAudioDevicePropertyZeroTimeStampPeriod: RETURN_VALUE(UInt32, kZeroTimeStampPeriod);
                case kAudioObjectPropertyControlList:
                    *outDataSize = 0;
                    return noErr;
                case kAudioDevicePropertyAvailableNominalSampleRates: {
                    AudioValueRange r = {kSampleRate, kSampleRate};
                    if (inDataSize < sizeof r) {
                        *outDataSize = 0;
                        return noErr;
                    }
                    RETURN_VALUE(AudioValueRange, r);
                }
                case kAudioDevicePropertyPreferredChannelsForStereo: {
                    if (inDataSize < 2 * sizeof(UInt32)) return kAudioHardwareBadPropertySizeError;
                    ((UInt32*)outData)[0] = 1;
                    ((UInt32*)outData)[1] = 2;
                    *outDataSize = 2 * sizeof(UInt32);
                    return noErr;
                }
                case kAudioObjectPropertyOwnedObjects:
                case kAudioDevicePropertyStreams: {
                    AudioObjectID ids[2];
                    UInt32 n = 0;
                    if (a->mScope != kAudioObjectPropertyScopeOutput) ids[n++] = kObj_InStream;
                    if (a->mScope != kAudioObjectPropertyScopeInput) ids[n++] = kObj_OutStream;
                    UInt32 fit = inDataSize / sizeof(AudioObjectID);
                    if (n > fit) n = fit;
                    memcpy(outData, ids, n * sizeof(AudioObjectID));
                    *outDataSize = n * sizeof(AudioObjectID);
                    return noErr;
                }
            }
            break;
        case kObj_InStream:
        case kObj_OutStream: {
            Boolean input = obj == kObj_InStream;
            switch (a->mSelector) {
                case kAudioObjectPropertyBaseClass: RETURN_VALUE(AudioClassID, kAudioObjectClassID);
                case kAudioObjectPropertyClass: RETURN_VALUE(AudioClassID, kAudioStreamClassID);
                case kAudioObjectPropertyOwner: RETURN_VALUE(AudioObjectID, kObj_Device);
                case kAudioObjectPropertyOwnedObjects:
                    *outDataSize = 0;
                    return noErr;
                case kAudioObjectPropertyName:
                    if (input) RETURN_CFSTRING("Host Microphone");
                    RETURN_CFSTRING("Host Speakers");
                case kAudioStreamPropertyIsActive: {
                    pthread_mutex_lock(&gStateMutex);
                    UInt32 v = input ? gInStreamActive : gOutStreamActive;
                    pthread_mutex_unlock(&gStateMutex);
                    RETURN_VALUE(UInt32, v);
                }
                case kAudioStreamPropertyDirection: RETURN_VALUE(UInt32, input ? 1 : 0);
                case kAudioStreamPropertyTerminalType:
                    RETURN_VALUE(UInt32, input ? kAudioStreamTerminalTypeMicrophone : kAudioStreamTerminalTypeSpeaker);
                case kAudioStreamPropertyStartingChannel: RETURN_VALUE(UInt32, 1);
                case kAudioStreamPropertyLatency: RETURN_VALUE(UInt32, kLatencyFrames);
                case kAudioStreamPropertyVirtualFormat:
                case kAudioStreamPropertyPhysicalFormat:
                    RETURN_VALUE(AudioStreamBasicDescription, stream_format(obj));
                case kAudioStreamPropertyAvailableVirtualFormats:
                case kAudioStreamPropertyAvailablePhysicalFormats: {
                    if (inDataSize < sizeof(AudioStreamRangedDescription)) {
                        *outDataSize = 0;
                        return noErr;
                    }
                    AudioStreamRangedDescription d;
                    d.mFormat = stream_format(obj);
                    d.mSampleRateRange.mMinimum = kSampleRate;
                    d.mSampleRateRange.mMaximum = kSampleRate;
                    RETURN_VALUE(AudioStreamRangedDescription, d);
                }
            }
            break;
        }
    }
    return kAudioHardwareUnknownPropertyError;
}

static OSStatus Orchard_SetPropertyData(AudioServerPlugInDriverRef inDriver, AudioObjectID obj, pid_t pid, const AudioObjectPropertyAddress* a,
                                        UInt32 qsize, const void* qdata, UInt32 inDataSize, const void* inData) {
    (void)qsize; (void)qdata;
    if (!Orchard_HasProperty(inDriver, obj, pid, a) || inData == NULL) return kAudioHardwareUnknownPropertyError;
    if ((obj == kObj_InStream || obj == kObj_OutStream) && a->mSelector == kAudioStreamPropertyIsActive) {
        if (inDataSize != sizeof(UInt32)) return kAudioHardwareBadPropertySizeError;
        pthread_mutex_lock(&gStateMutex);
        if (obj == kObj_InStream) gInStreamActive = *(const UInt32*)inData != 0;
        else gOutStreamActive = *(const UInt32*)inData != 0;
        pthread_mutex_unlock(&gStateMutex);
        return noErr;
    }
    if ((obj == kObj_InStream || obj == kObj_OutStream) &&
        (a->mSelector == kAudioStreamPropertyVirtualFormat || a->mSelector == kAudioStreamPropertyPhysicalFormat)) {
        if (inDataSize != sizeof(AudioStreamBasicDescription)) return kAudioHardwareBadPropertySizeError;
        const AudioStreamBasicDescription* f = inData;
        AudioStreamBasicDescription want = stream_format(obj);
        if (f->mSampleRate != want.mSampleRate || f->mChannelsPerFrame != want.mChannelsPerFrame ||
            f->mFormatID != want.mFormatID) {
            return kAudioDeviceUnsupportedFormatError;
        }
        return noErr;
    }
    if (obj == kObj_Device && a->mSelector == kAudioDevicePropertyNominalSampleRate) {
        if (inDataSize != sizeof(Float64)) return kAudioHardwareBadPropertySizeError;
        return *(const Float64*)inData == kSampleRate ? noErr : kAudioHardwareIllegalOperationError;
    }
    return kAudioHardwareUnknownPropertyError;
}

// MARK: - IO

static OSStatus Orchard_StartIO(AudioServerPlugInDriverRef inDriver, AudioObjectID dev, UInt32 client) {
    (void)client;
    if (inDriver != gDriverRef) return kAudioHardwareBadObjectError;
    if (dev != kObj_Device) return kAudioHardwareBadObjectError;
    pthread_mutex_lock(&gStateMutex);
    if (gIORunning == 0) {
        gTimeStampCount = 0;
        gAnchorHostTime = mach_absolute_time();
    }
    gIORunning++;
    pthread_mutex_unlock(&gStateMutex);
    return noErr;
}

static OSStatus Orchard_StopIO(AudioServerPlugInDriverRef inDriver, AudioObjectID dev, UInt32 client) {
    (void)client;
    if (inDriver != gDriverRef) return kAudioHardwareBadObjectError;
    if (dev != kObj_Device) return kAudioHardwareBadObjectError;
    pthread_mutex_lock(&gStateMutex);
    if (gIORunning > 0) gIORunning--;
    pthread_mutex_unlock(&gStateMutex);
    return noErr;
}

static OSStatus Orchard_GetZeroTimeStamp(AudioServerPlugInDriverRef inDriver, AudioObjectID dev, UInt32 client, Float64* outSampleTime,
                                         UInt64* outHostTime, UInt64* outSeed) {
    (void)client;
    if (inDriver != gDriverRef || dev != kObj_Device) return kAudioHardwareBadObjectError;
    pthread_mutex_lock(&gStateMutex);
    UInt64 now = mach_absolute_time();
    Float64 ticks_per_period = gHostTicksPerFrame * kZeroTimeStampPeriod;
    UInt64 next = gAnchorHostTime + (UInt64)((Float64)(gTimeStampCount + 1) * ticks_per_period);
    if (next <= now) gTimeStampCount++;
    *outSampleTime = (Float64)(gTimeStampCount * kZeroTimeStampPeriod);
    *outHostTime = gAnchorHostTime + (UInt64)((Float64)gTimeStampCount * ticks_per_period);
    *outSeed = 1;
    pthread_mutex_unlock(&gStateMutex);
    return noErr;
}

static OSStatus Orchard_WillDoIOOperation(AudioServerPlugInDriverRef inDriver, AudioObjectID dev, UInt32 client, UInt32 op, Boolean* outWill,
                                          Boolean* outInPlace) {
    (void)client;
    if (inDriver != gDriverRef || dev != kObj_Device) return kAudioHardwareBadObjectError;
    Boolean will = op == kAudioServerPlugInIOOperationReadInput || op == kAudioServerPlugInIOOperationWriteMix;
    if (outWill) *outWill = will;
    if (outInPlace) *outInPlace = true;
    return noErr;
}

static OSStatus Orchard_BeginIOOperation(AudioServerPlugInDriverRef inDriver, AudioObjectID dev, UInt32 c, UInt32 op, UInt32 n,
                                         const AudioServerPlugInIOCycleInfo* info) {
    (void)c; (void)op; (void)n; (void)info;
    return (inDriver == gDriverRef && dev == kObj_Device) ? noErr : kAudioHardwareBadObjectError;
}

static OSStatus Orchard_EndIOOperation(AudioServerPlugInDriverRef inDriver, AudioObjectID dev, UInt32 c, UInt32 op, UInt32 n,
                                       const AudioServerPlugInIOCycleInfo* info) {
    (void)c; (void)op; (void)n; (void)info;
    return (inDriver == gDriverRef && dev == kObj_Device) ? noErr : kAudioHardwareBadObjectError;
}

static OSStatus Orchard_DoIOOperation(AudioServerPlugInDriverRef inDriver, AudioObjectID dev, AudioObjectID stream, UInt32 client, UInt32 op,
                                      UInt32 frames, const AudioServerPlugInIOCycleInfo* info, void* ioMain, void* ioSecondary) {
    (void)client; (void)info; (void)ioSecondary;
    if (inDriver != gDriverRef || dev != kObj_Device) return kAudioHardwareBadObjectError;
    if (op == kAudioServerPlugInIOOperationReadInput && stream == kObj_InStream && ioMain != NULL) {
        float* out = ioMain;
        uint32_t want = frames * kInChannels;
        uint64_t now = mach_absolute_time();
        uint64_t last = atomic_exchange(&gLastInputRead, now);
        // A new recording starts with a fresh jitter buffer instead of old audio.
        if (now - last > ms_to_ticks(500)) {
            ring_trim(&gMicRing, 0);
            atomic_store(&gMicPrimed, 0);
        }
        ring_trim(&gMicRing, kMicMaxSamples);
        if (!atomic_load(&gMicPrimed) && ring_avail(&gMicRing) >= kMicPrimeSamples) atomic_store(&gMicPrimed, 1);
        uint32_t got = atomic_load(&gMicPrimed) ? ring_read(&gMicRing, out, want) : 0;
        if (got < want) {
            memset(out + got, 0, (want - got) * sizeof(float));
            if (got == 0) atomic_store(&gMicPrimed, 0);
        }
        return noErr;
    }
    if (op == kAudioServerPlugInIOOperationWriteMix && stream == kObj_OutStream && ioMain != NULL) {
        atomic_store(&gLastOutputWrite, mach_absolute_time());
        ring_write(&gOutRing, ioMain, frames * kOutChannels);
        return noErr;
    }
    return noErr;
}
