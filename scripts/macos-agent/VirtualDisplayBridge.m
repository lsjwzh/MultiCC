#import <Foundation/Foundation.h>
#import <CoreGraphics/CoreGraphics.h>
#import <objc/runtime.h>
#import <objc/message.h>
#import <string.h>
#import "VirtualDisplayBridge.h"

// Pure runtime reflection bridge for macOS CGVirtualDisplay (no private SDK headers).
// Every selector is checked via respondsToSelector: and invoked with exact typed
// objc_msgSend casts so it compiles cleanly for arm64 and x86_64 on macOS 11+.

@interface MCVirtualDisplayEntry : NSObject
@property (nonatomic, strong) id display;
@property (nonatomic, assign) uint32_t displayId;
@property (nonatomic, assign) int32_t width;
@property (nonatomic, assign) int32_t height;
@property (nonatomic, assign) int32_t ppi;
@property (nonatomic, copy) NSString *name;
@end

@implementation MCVirtualDisplayEntry
@end

static NSMutableArray<MCVirtualDisplayEntry *> *mcVirtualDisplays(void) {
  static NSMutableArray<MCVirtualDisplayEntry *> *list = nil;
  static dispatch_once_t onceToken;
  dispatch_once(&onceToken, ^{
    list = [NSMutableArray array];
  });
  return list;
}

static dispatch_queue_t mcVirtualDisplayQueue(void) {
  static dispatch_queue_t q = nil;
  static dispatch_once_t onceToken;
  dispatch_once(&onceToken, ^{
    q = dispatch_queue_create("com.multicc.agent.virtual-display", DISPATCH_QUEUE_SERIAL);
  });
  return q;
}

static BOOL mcResolveClasses(Class *descCls, Class *dispCls, Class *settingsCls, Class *modeCls) {
  Class d = NSClassFromString(@"CGVirtualDisplayDescriptor");
  Class v = NSClassFromString(@"CGVirtualDisplay");
  Class s = NSClassFromString(@"CGVirtualDisplaySettings");
  Class m = NSClassFromString(@"CGVirtualDisplayMode");
  if (!d || !v || !s || !m) return NO;
  if (descCls) *descCls = d;
  if (dispCls) *dispCls = v;
  if (settingsCls) *settingsCls = s;
  if (modeCls) *modeCls = m;
  return YES;
}

int MCVirtualDisplaySupported(void) {
  @autoreleasepool {
    return mcResolveClasses(NULL, NULL, NULL, NULL) ? 1 : 0;
  }
}

int vd_is_supported(void) {
  return MCVirtualDisplaySupported();
}

static void mcFillInfo(MCVirtualDisplayEntry *entry, MCVirtualDisplayInfo *outInfo) {
  if (!entry || !outInfo) return;
  memset(outInfo, 0, sizeof(*outInfo));
  outInfo->displayId = entry.displayId;
  outInfo->width = entry.width;
  outInfo->height = entry.height;
  outInfo->ppi = entry.ppi;
  const char *utf8 = entry.name.UTF8String;
  if (utf8) {
    strlcpy(outInfo->name, utf8, sizeof(outInfo->name));
  }
}

int MCVirtualDisplayCreate(int32_t width, int32_t height, int32_t ppi,
                           const char *name, MCVirtualDisplayInfo *outInfo) {
  @autoreleasepool {
    @try {
      Class descCls = Nil, dispCls = Nil, settingsCls = Nil, modeCls = Nil;
      if (!mcResolveClasses(&descCls, &dispCls, &settingsCls, &modeCls)) {
        return -1;
      }
      if (width < 320) width = 320;
      if (width > 7680) width = 7680;
      if (height < 240) height = 240;
      if (height > 4320) height = 4320;
      if (ppi < 72) ppi = 72;
      if (ppi > 400) ppi = 400;

      NSString *displayName = (name && name[0] != '\0')
        ? [NSString stringWithUTF8String:name]
        : @"MultiCC Virtual";
      if (!displayName || displayName.length == 0) {
        displayName = @"MultiCC Virtual";
      }

      id desc = [[descCls alloc] init];
      if (!desc) return -2;

      static uint32_t serialCounter = 1;
      uint32_t serial = 0;
      @synchronized (mcVirtualDisplays()) {
        serial = serialCounter++;
      }

      BOOL hiDPI = (ppi >= 144);
      unsigned int maxW = (unsigned int)(hiDPI ? width * 2 : width);
      unsigned int maxH = (unsigned int)(hiDPI ? height * 2 : height);
      double mmW = ((double)width / (double)ppi) * 25.4;
      double mmH = ((double)height / (double)ppi) * 25.4;

      SEL selSetName = NSSelectorFromString(@"setName:");
      if ([desc respondsToSelector:selSetName]) {
        ((void (*)(id, SEL, id))objc_msgSend)(desc, selSetName, displayName);
      }
      SEL selSetMaxW = NSSelectorFromString(@"setMaxPixelsWide:");
      if ([desc respondsToSelector:selSetMaxW]) {
        ((void (*)(id, SEL, unsigned int))objc_msgSend)(desc, selSetMaxW, maxW);
      }
      SEL selSetMaxH = NSSelectorFromString(@"setMaxPixelsHigh:");
      if ([desc respondsToSelector:selSetMaxH]) {
        ((void (*)(id, SEL, unsigned int))objc_msgSend)(desc, selSetMaxH, maxH);
      }
      SEL selSetSizeMM = NSSelectorFromString(@"setSizeInMillimeters:");
      if ([desc respondsToSelector:selSetSizeMM]) {
        ((void (*)(id, SEL, CGSize))objc_msgSend)(desc, selSetSizeMM, CGSizeMake(mmW, mmH));
      }
      SEL selSetVendor = NSSelectorFromString(@"setVendorID:");
      if ([desc respondsToSelector:selSetVendor]) {
        ((void (*)(id, SEL, unsigned int))objc_msgSend)(desc, selSetVendor, 0x4D43u);
      }
      SEL selSetProduct = NSSelectorFromString(@"setProductID:");
      if ([desc respondsToSelector:selSetProduct]) {
        ((void (*)(id, SEL, unsigned int))objc_msgSend)(desc, selSetProduct, 0x0001u);
      }
      SEL selSetSerial = NSSelectorFromString(@"setSerialNum:");
      if ([desc respondsToSelector:selSetSerial]) {
        ((void (*)(id, SEL, unsigned int))objc_msgSend)(desc, selSetSerial, serial);
      }
      SEL selSetQueue = NSSelectorFromString(@"setQueue:");
      if ([desc respondsToSelector:selSetQueue]) {
        ((void (*)(id, SEL, dispatch_queue_t))objc_msgSend)(desc, selSetQueue, mcVirtualDisplayQueue());
      }
      // Standard sRGB chromaticity coordinates for clean color management.
      SEL selRed = NSSelectorFromString(@"setRedPrimary:");
      if ([desc respondsToSelector:selRed]) {
        ((void (*)(id, SEL, CGPoint))objc_msgSend)(desc, selRed, CGPointMake(0.64, 0.33));
      }
      SEL selGreen = NSSelectorFromString(@"setGreenPrimary:");
      if ([desc respondsToSelector:selGreen]) {
        ((void (*)(id, SEL, CGPoint))objc_msgSend)(desc, selGreen, CGPointMake(0.30, 0.60));
      }
      SEL selBlue = NSSelectorFromString(@"setBluePrimary:");
      if ([desc respondsToSelector:selBlue]) {
        ((void (*)(id, SEL, CGPoint))objc_msgSend)(desc, selBlue, CGPointMake(0.15, 0.06));
      }
      SEL selWhite = NSSelectorFromString(@"setWhitePoint:");
      if ([desc respondsToSelector:selWhite]) {
        ((void (*)(id, SEL, CGPoint))objc_msgSend)(desc, selWhite, CGPointMake(0.3127, 0.3290));
      }

      SEL selInitDesc = NSSelectorFromString(@"initWithDescriptor:");
      if (![dispCls instancesRespondToSelector:selInitDesc]) {
        return -1;
      }
      id display = ((id (*)(id, SEL, id))objc_msgSend)([dispCls alloc], selInitDesc, desc);
      if (!display) return -2;

      SEL selInitMode = NSSelectorFromString(@"initWithWidth:height:refreshRate:");
      if (![modeCls instancesRespondToSelector:selInitMode]) {
        return -1;
      }
      id mode = ((id (*)(id, SEL, unsigned int, unsigned int, double))objc_msgSend)(
        [modeCls alloc], selInitMode, (unsigned int)width, (unsigned int)height, 60.0);
      if (!mode) return -2;

      id settings = [[settingsCls alloc] init];
      if (!settings) return -2;

      SEL selSetHiDPI = NSSelectorFromString(@"setHiDPI:");
      if ([settings respondsToSelector:selSetHiDPI]) {
        ((void (*)(id, SEL, unsigned int))objc_msgSend)(settings, selSetHiDPI, hiDPI ? 1u : 0u);
      }
      SEL selSetModes = NSSelectorFromString(@"setModes:");
      if ([settings respondsToSelector:selSetModes]) {
        ((void (*)(id, SEL, id))objc_msgSend)(settings, selSetModes, @[mode]);
      }

      SEL selApply = NSSelectorFromString(@"applySettings:");
      if (![display respondsToSelector:selApply]) {
        return -1;
      }
      BOOL applied = ((BOOL (*)(id, SEL, id))objc_msgSend)(display, selApply, settings);
      if (!applied) return -2;

      SEL selDisplayID = NSSelectorFromString(@"displayID");
      if (![display respondsToSelector:selDisplayID]) {
        return -1;
      }
      uint32_t did = ((unsigned int (*)(id, SEL))objc_msgSend)(display, selDisplayID);
      if (did == 0) return -2;

      MCVirtualDisplayEntry *entry = [[MCVirtualDisplayEntry alloc] init];
      entry.display = display;
      entry.displayId = did;
      entry.width = width;
      entry.height = height;
      entry.ppi = ppi;
      entry.name = displayName;

      @synchronized (mcVirtualDisplays()) {
        [mcVirtualDisplays() addObject:entry];
      }
      mcFillInfo(entry, outInfo);
      return 0;
    } @catch (NSException *exception) {
      return -2;
    }
  }
}

int MCVirtualDisplayList(MCVirtualDisplayInfo *outList, int maxCount) {
  @autoreleasepool {
    if (!outList || maxCount <= 0) return 0;
    @synchronized (mcVirtualDisplays()) {
      NSArray<MCVirtualDisplayEntry *> *list = mcVirtualDisplays();
      int count = 0;
      for (MCVirtualDisplayEntry *entry in list) {
        if (count >= maxCount) break;
        mcFillInfo(entry, &outList[count]);
        count++;
      }
      return count;
    }
  }
}

int MCVirtualDisplayDestroy(uint32_t displayId) {
  @autoreleasepool {
    @synchronized (mcVirtualDisplays()) {
      NSMutableArray<MCVirtualDisplayEntry *> *list = mcVirtualDisplays();
      if (displayId == 0) {
        int count = (int)list.count;
        [list removeAllObjects];
        return count;
      }
      int removed = 0;
      for (NSInteger i = (NSInteger)list.count - 1; i >= 0; i--) {
        if (list[(NSUInteger)i].displayId == displayId) {
          [list removeObjectAtIndex:(NSUInteger)i];
          removed++;
        }
      }
      return removed;
    }
  }
}
