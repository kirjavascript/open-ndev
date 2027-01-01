#define PREVIEW
#include "ui.h"
#include <stdio.h>

int main(void) {
    uint32_t frame[MAX_FRAME / 4];
    size_t len = fread(frame, 1, sizeof(frame), stdin);
    if (!len || ferror(stdin) || getchar() != EOF || !render(frame, len))
        return 1;
    for (unsigned i = 0; i < 320 * 480; i++)
        screen[i] = htobe32(screen[i]);
    return fwrite(screen, sizeof(screen), 1, stdout) != 1;
}
