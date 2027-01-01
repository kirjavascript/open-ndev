#include <stdint.h>
#include "ui.h"

__asm__(".section .text.start,\"ax\"\n"
        ".globl _start\n_start:\n lis 1,0x8030\n stwu 1,-32(1)\n b main\n.text");

static volatile uint32_t *const exi = (void *)0xcd006800;
static volatile uint32_t *const si = (void *)0xcd006400;

static uint32_t ticks(void) {
    uint32_t t;
    __asm__ volatile("mftb %0" : "=r"(t));
    return t;
}

static void delay(void) {
    uint32_t start = ticks();
    while (ticks() - start < 1000000) {
    }
}

static int transfer(uint32_t control) {
    exi[3] = control;
    uint32_t start = ticks();
    while (exi[3] & 1) {
        if (ticks() - start > 600000)
            return 0;
    }
    return 1;
}

static int select_exi(uint32_t command) {
    exi[0] = (exi[0] & 0x2000) | 0x140;
    exi[4] = command;
    return transfer(0x35);
}

static void release_exi(void) { exi[0] = exi[0] & 0x2000; }

// MrEXI shared RAM addresses occupy bits 6..29. DMA requires whole cache lines.
static int ram(uint32_t offset, void *data, uint32_t len, int write) {
    for (uint32_t i = 0; i < len; i += 32) {
        void *line = (uint8_t *)data + i;
        if (write)
            __asm__ volatile("dcbf 0,%0" ::"r"(line) : "memory");
        else
            __asm__ volatile("dcbi 0,%0" ::"r"(line) : "memory");
    }
    __asm__ volatile("sync" ::: "memory");
    int ok = select_exi((write ? 0xb4400000 : 0x34400000) + (offset << 6));
    if (ok) {
        exi[1] = (uint32_t)data & 0x1fffffff;
        exi[2] = len;
        ok = transfer(write ? 7 : 3);
    }
    release_exi();
    __asm__ volatile("sync" ::: "memory");
    return ok;
}

static uint32_t pad(void) {
    si[14] = 0x0f000000;
    si[32] = 0x40030000;
    si[13] = 0x80030801;
    uint32_t start = ticks();
    while (si[13] & 1) {
        if (ticks() - start > 600000)
            return 0;
    }
    if (si[13] & 0x20000000)
        return 0;
    uint32_t value = si[32];
    return (value >> 16) & 0x1f7f;
}

static void video(void) {
    volatile uint16_t *vi = (void *)0xcc002000;
    vi[14] = 0x40;
    vi[18] = 0x40;
    vi[15] = 0;
    vi[19] = 0x500;
    vi[54] = 0;
    vi[36] = 0x2850;
    vi[37] = 0x100;
    vi[6] = 3;
    vi[7] = 24;
    vi[8] = 2;
    vi[9] = 25;
    vi[0] = 0xf06;
    vi[1] = 1;
    __asm__ volatile("eieio" ::: "memory");
}

static uint32_t checksum(const uint32_t *words) {
    uint32_t check = ~0u;
    for (int i = 0; i < 7; i++)
        check ^= words[i];
    return check;
}

_Alignas(32) static uint32_t frame[MAX_FRAME / 4];

int main(void) {
    video();
    box(0, 0, 640, 480, 0xde85de79);
    if (select_exi(0xb4000000)) {
        exi[4] = 0xd8000000;
        transfer(5);
    }
    release_exi();
    si[12] = 0;
    _Alignas(32) uint32_t report[8], reply[8];
    uint32_t session = ticks() | 1, displayed = 0;
    for (;;) {
        report[0] = 0x4e445632; // NDV2
        report[1] = session;
        report[2] = pad();
        report[3] = displayed;
        report[4] = ticks();
        report[5] = report[6] = 0;
        report[7] = checksum(report);
        ram(0, report, 32, 1);
        delay();
        if (!ram(32, reply, 32, 0) || reply[0] != 0x484f5332 || reply[1] != session ||
            reply[7] != checksum(reply) || reply[2] == displayed)
            continue;
        unsigned bytes = reply[3];
        if (!bytes || bytes > sizeof(frame) || !ram(64, frame, (bytes + 31) & ~31u, 0))
            continue;
        uint32_t hash = 0;
        for (unsigned i = 0; i < bytes; i++)
            hash = hash * 31 + ((uint8_t *)frame)[i];
        if (hash == reply[4] && render(frame, bytes))
            displayed = reply[2];
    }
}
