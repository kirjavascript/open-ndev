#pragma once

#include <stdbool.h>

bool telemetry_init(void);
bool telemetry_log(const char *text);
bool telemetry_metric(const char *name, double value);
bool telemetry_heartbeat(void);
