#include <stdlib.h>
#include <gccore.h>
#include <wiiuse/wpad.h>
#include "ui.h"

// WPAD normally persists active controller slots to SYSCONF on connection.
s32 __wrap_CONF_SaveChanges(void) { return 0; }

static volatile uint32_t *const exi = (void *)0xcd006800;

static uint32_t ticks(void) {
    uint32_t t;
    __asm__ volatile("mftb %0" : "=r"(t));
    return t;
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

static uint32_t pad(uint32_t *pointer) {
    static int anchor_x, anchor_y, hidden;
    int x = -1, y = -1;
    PAD_ScanPads();
    WPAD_ScanPads();
    uint32_t buttons = PAD_ButtonsHeld(0);
    for (int i = WPAD_CHAN_0; i <= WPAD_CHAN_3; i++) {
        if (WPAD_Probe(i, NULL) != WPAD_ERR_NONE)
            continue;
        const ir_t *ir = &WPAD_Data(i)->ir;
        if (x < 0 && ir->valid && ir->x >= 0 && ir->x < 640 && ir->y >= 0 && ir->y < 480) {
            x = (int)ir->x;
            y = (int)ir->y;
        }
        uint32_t remote = WPAD_ButtonsHeld(i);
        if (remote & WPAD_BUTTON_LEFT) buttons |= PAD_BUTTON_LEFT;
        if (remote & WPAD_BUTTON_RIGHT) buttons |= PAD_BUTTON_RIGHT;
        if (remote & WPAD_BUTTON_UP) buttons |= PAD_BUTTON_UP;
        if (remote & WPAD_BUTTON_DOWN) buttons |= PAD_BUTTON_DOWN;
        if (remote & WPAD_BUTTON_A) buttons |= PAD_BUTTON_A;
        if (remote & WPAD_BUTTON_MINUS) buttons |= PAD_TRIGGER_L;
        if (remote & WPAD_BUTTON_PLUS) buttons |= PAD_TRIGGER_R;
    }
    // A resting Remote must not steal focus back from the D-pad.
    if (x < 0 || abs(x - anchor_x) > 16 || abs(y - anchor_y) > 16)
        hidden = 0;
    if (buttons & 15) {
        anchor_x = x;
        anchor_y = y;
        hidden = x >= 0;
    }
    *pointer = x < 0 || hidden ? 0 : 0x80000000u | (uint32_t)x << 16 | (uint32_t)y;
    return buttons;
}

static uint32_t checksum(const uint32_t *words) {
    uint32_t check = ~0u;
    for (int i = 0; i < 7; i++)
        check ^= words[i];
    return check;
}

_Alignas(32) static uint32_t frame[MAX_FRAME / 4];

int main(void) {
    VIDEO_Init();
    screen = MEM_K0_TO_K1(SYS_AllocateFramebuffer(&TVNtsc480IntDf));
    box(0, 0, 640, 480, 0xde85de79);
    VIDEO_Configure(&TVNtsc480IntDf);
    VIDEO_SetNextFramebuffer((void *)screen);
    VIDEO_SetBlack(false);
    VIDEO_Flush();
    PAD_Init();
    if (WPAD_Init() == WPAD_ERR_NONE) {
        WPAD_SetVRes(WPAD_CHAN_ALL, 640, 480);
        WPAD_SetDataFormat(WPAD_CHAN_ALL, WPAD_FMT_BTNS_ACC_IR);
    }
    if (select_exi(0xb4000000)) {
        exi[4] = 0xd8000000;
        transfer(5);
    }
    release_exi();
    _Alignas(32) uint32_t report[8], reply[8];
    uint32_t session = ticks() | 1, displayed = 0;
    for (;;) {
        report[0] = 0x4e445632; // NDV2
        report[1] = session;
        report[2] = pad(&report[5]);
        report[3] = displayed;
        report[4] = ticks();
        report[6] = 0;
        report[7] = checksum(report);
        ram(0, report, 32, 1);
        cursor(report[5], 0);
        VIDEO_WaitVSync();
        cursor(report[5], 1);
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
