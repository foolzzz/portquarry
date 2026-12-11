#ifndef PORTQUARRY_MACOS_BRIDGE_H
#define PORTQUARRY_MACOS_BRIDGE_H

#include "../mobile/PortQuarryMobile.h"

bool pq_diagnostics_start(const char *path);
void pq_diagnostics_stop(void);
int32_t pq_macos_jit_self_test(void);

#endif
