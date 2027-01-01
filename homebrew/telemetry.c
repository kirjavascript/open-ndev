#include "telemetry.h"
#include <gccore.h>
#include <math.h>
#include <string.h>

#define ARM 0x1840u
#define SLOTS 8u

static volatile uint32_t *const exi = (void *)0xcd006800;
static bool enabled;
static uint32_t sequence;
_Alignas(32) static uint8_t arm[32];
_Alignas(32) static uint8_t packet[128];

static bool transfer(uint32_t control) {
    exi[3] = control;
    for (unsigned i = 0; i < 100000; i++) {
        if (!(exi[3] & 1))
            return true;
    }
    enabled = false;
    return false;
}

// Keep ROMDIS intact when selecting MrEXI (channel 0, device 1).
static bool command(uint32_t word) {
    exi[0] = (exi[0] & 0x2000) | 0x140;
    exi[4] = word;
    return transfer(0x35);
}

static void release(void) { exi[0] &= 0x2000; }

// MrEXI encodes shared RAM byte offsets in bits 6..29. DMA uses whole cache lines.
static bool ram(uint32_t offset, void *data, uint32_t len, bool write) {
    if (write)
        DCFlushRange(data, len);
    else
        DCInvalidateRange(data, len);
    __asm__ volatile("sync" ::: "memory");
    bool ok = command((write ? 0xb4400000 : 0x34400000) + (offset << 6));
    if (ok) {
        exi[1] = MEM_VIRTUAL_TO_PHYSICAL(data);
        exi[2] = len;
        ok = transfer(write ? 7 : 3);
    }
    release();
    __asm__ volatile("sync" ::: "memory");
    if (!write)
        DCInvalidateRange(data, len);
    return ok;
}

bool telemetry_init(void) {
    if (enabled || EXI_Lock(0, 1, NULL) <= 0)
        return enabled;
    bool ok = command(0xb4000000);
    if (ok) {
        exi[4] = 0xd8000000;
        ok = transfer(5);
    }
    release();
    if (ok && ram(ARM, arm, sizeof(arm), false) &&
        !memcmp(arm, "NTL1", 4) && !memcmp(arm, arm + 16, 16)) {
        memcpy(packet, arm, 16);
        memset(arm, 0, sizeof(arm));
        enabled = ram(ARM, arm, sizeof(arm), true);
    }
    EXI_Unlock(0);
    return enabled;
}

static bool send_event(uint8_t kind, uint8_t len) {
    uint32_t slot = sequence++ % SLOTS;
    if (EXI_Lock(0, 1, NULL) <= 0)
        return false;
    memcpy(packet + 16, &sequence, 4);
    packet[20] = kind;
    packet[21] = len;
    memset(packet + 24 + len, 0, 100 - len);
    uint32_t sum = 0;
    for (unsigned i = 0; i < 124; i++)
        sum = sum * 31 + packet[i];
    memcpy(packet + 124, &sum, 4);
    bool ok = ram(ARM + 32 + slot * sizeof(packet), packet, sizeof(packet), true);
    EXI_Unlock(0);
    return ok;
}

bool telemetry_log(const char *text) {
    if (!enabled || !text)
        return false;
    size_t len = strnlen(text, 101);
    if (!len || len > 100)
        return false;
    memcpy(packet + 24, text, len);
    return send_event(1, len);
}

bool telemetry_metric(const char *name, double value) {
    if (!enabled || !name || !isfinite(value))
        return false;
    size_t len = strnlen(name, 33);
    if (!len || len > 32)
        return false;
    memcpy(packet + 24, &value, 8);
    memcpy(packet + 32, name, len);
    return send_event(2, 8 + len);
}

bool telemetry_heartbeat(void) {
    return enabled && send_event(3, 0);
}
