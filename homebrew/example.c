#include <gccore.h>
#include <stdio.h>
#include "telemetry.h"

int main(void) {
    VIDEO_Init();
    GXRModeObj *mode = VIDEO_GetPreferredMode(NULL);
    void *fb = SYS_AllocateFramebuffer(mode);
    if (!fb)
        return 1;
    fb = MEM_K0_TO_K1(fb);
    console_init(fb, 20, 20, mode->fbWidth, mode->xfbHeight, mode->fbWidth * VI_DISPLAY_PIX_SZ);
    VIDEO_Configure(mode);
    VIDEO_SetNextFramebuffer(fb);
    VIDEO_SetBlack(false);
    VIDEO_Flush();
    VIDEO_WaitVSync();

    printf("NDEV telemetry: %s\n", telemetry_init() ? "enabled" : "off");
    telemetry_log("Example started");
    unsigned frames = 0;
    while (SYS_MainLoop()) {
        VIDEO_WaitVSync();
        if (++frames % 60 == 0) {
            printf("Frames: %u\n", frames);
            telemetry_metric("frames", frames);
            telemetry_heartbeat();
        }
    }
    return 0;
}
