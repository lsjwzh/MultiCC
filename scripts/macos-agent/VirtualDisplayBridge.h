#ifndef MULTICC_VIRTUAL_DISPLAY_BRIDGE_H
#define MULTICC_VIRTUAL_DISPLAY_BRIDGE_H

#include <stdint.h>

typedef struct {
  uint32_t displayId;
  int32_t width;
  int32_t height;
  int32_t ppi;
  char name[128];
} MCVirtualDisplayInfo;

// Returns 1 when CGVirtualDisplay runtime classes are present on this macOS, 0 otherwise.
int MCVirtualDisplaySupported(void);
int vd_is_supported(void);

// Creates and retains an off-screen virtual display.
// Returns 0 on success, -1 if unsupported, -2 if creation or mode apply failed.
int MCVirtualDisplayCreate(int32_t width, int32_t height, int32_t ppi,
                           const char *name, MCVirtualDisplayInfo *outInfo);

// Copies up to maxCount agent-owned virtual displays into outList; returns count written.
int MCVirtualDisplayList(MCVirtualDisplayInfo *outList, int maxCount);

// Destroys one agent-owned virtual display (displayId > 0) or all (displayId == 0).
// Returns the number of destroyed virtual displays.
int MCVirtualDisplayDestroy(uint32_t displayId);

#endif
