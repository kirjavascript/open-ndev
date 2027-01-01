#include <stdint.h>

#define MAX_FRAME 6144

#ifdef PREVIEW
#include <endian.h>
static uint32_t screen[320 * 480];
#define WORD(x) be32toh(x)
#else
static volatile uint32_t *screen;
#define WORD(x) (x)
#endif

#ifndef PREVIEW
static void cursor(uint32_t point, int restore) {
    if (!point)
        return;
    // Save only the covered YCbYCr pairs, not a second framebuffer.
    static uint32_t under[28][10];
    static const uint8_t left[]  = {0,0,0,0,0,0,0,0,0,0,0,3,4,4};
    static const uint8_t right[] = {1,2,3,4,5,6,7,8,9,10,6,7,7,6};
    unsigned x = (point >> 16 & 0x7fff) / 2, y = point & 0xffff;
    for (unsigned row = 0; row < 28 && y + row < 480; row++) {
        unsigned i = row / 2;
        for (unsigned j = left[i]; j < right[i] && x + j < 320; j++) {
            volatile uint32_t *p = &screen[(y + row) * 320 + x + j];
            if (restore) {
                *p = under[row][j];
            } else {
                under[row][j] = *p;
                int edge = j == left[i] || j + 1 == right[i] || (i == 9 && j >= 5) || i == 13;
                *p = edge ? 0x36943670 : 0xeb80eb80;
            }
        }
    }
}
#endif

static void box(int x, int y, int w, int h, uint32_t color) {
    for (int row = y; row < y + h; row++) {
        volatile uint32_t *p = screen + row * 320 + x / 2;
        for (int i = 0; i < w / 2; i++)
            p[i] = color;
    }
}

static void round_box(int x, int y, int w, int h, int r, uint32_t color) {
    for (int i = 0; i < h; i++) {
        int d = i < h / 2 ? r - i : r - (h - 1 - i);
        int cut = 0;
        while (d > 0 && (r - cut) * (r - cut) + d * d > r * r)
            cut += 2;
        box(x + cut, y + i, w - 2 * cut, 1, color);
    }
}

// Commands use four big-endian words: opcode/argument, x/y, width/height, YCbYCr.
static int render(const uint32_t *data, unsigned bytes) {
    while (bytes >= 16) {
        unsigned op = WORD(data[0]) >> 16, arg = WORD(data[0]) & 0xffff;
        unsigned x = WORD(data[1]) >> 16, y = WORD(data[1]) & 0xffff;
        unsigned w = WORD(data[2]) >> 16, h = WORD(data[2]) & 0xffff;
        uint32_t color = WORD(data[3]);
        data += 4;
        bytes -= 16;
        if (x + w > 640 || y + h > 480 || (x | w) & 1)
            return 0;
        if (op == 1) {
            if ((arg & 1) || arg * 2 > w || arg * 2 > h)
                return 0;
            round_box(x, y, w, h, arg, color);
        } else if (op == 2) {
            if (!arg)
                return 0;
            for (unsigned i = 0; i < h; i += arg)
                box(x, y + i, w, 1, color);
        } else if (op == 3) {
            // One byte per pair of pixels, one bit per two scanlines.
            unsigned size = (w / 2 + 3) & ~3u;
            if (size > bytes || h > 16 || (h & 1))
                return 0;
            const uint8_t *columns = (const uint8_t *)data;
            for (unsigned i = 0; i < w / 2; i++)
                for (unsigned j = 0; j < h / 2; j++)
                    if (columns[i] & (1u << j))
                        box(x + 2 * i, y + 2 * j, 2, 2, color);
            data += size / 4;
            bytes -= size;
        } else
            return 0;
    }
    return bytes == 0;
}
