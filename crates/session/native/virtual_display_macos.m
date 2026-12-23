#import <CoreGraphics/CoreGraphics.h>
#import <Foundation/Foundation.h>
#import <dispatch/dispatch.h>
#import <objc/message.h>
#import <objc/runtime.h>
#include <stdint.h>

// Runtime-resolved CoreGraphics CGVirtualDisplay wrapper.
// Looks up the private CoreGraphics Obj-C classes via NSClassFromString so the
// binary never links private symbols and degrades cleanly if Apple ever removes
// or renames the SPI.

typedef struct {
    void *display; // retained CGVirtualDisplay*
    uint32_t display_id;
} RmdVirtualDisplay;

static dispatch_queue_t rmd_vdisplay_queue(void) {
    static dispatch_queue_t q = NULL;
    static dispatch_once_t onceToken;
    dispatch_once(&onceToken, ^{
        q = dispatch_queue_create("dev.rtci.access.vdisplay", DISPATCH_QUEUE_SERIAL);
    });
    return q;
}

static BOOL rmd_vdisplay_apply_mode(id display, uint32_t width, uint32_t height, int hidpi, double refresh_hz) {
    Class modeCls = NSClassFromString(@"CGVirtualDisplayMode");
    Class settingsCls = NSClassFromString(@"CGVirtualDisplaySettings");
    if (!modeCls || !settingsCls || !display) {
        return NO;
    }

    double rate = refresh_hz > 0.0 ? refresh_hz : 60.0;
    SEL initModeSel = NSSelectorFromString(@"initWithWidth:height:refreshRate:");
    SEL setModesSel = NSSelectorFromString(@"setModes:");
    SEL setHiDpiSel = NSSelectorFromString(@"setHiDPI:");
    SEL applySel = NSSelectorFromString(@"applySettings:");

    if (![modeCls instancesRespondToSelector:initModeSel] ||
        ![settingsCls instancesRespondToSelector:setModesSel] ||
        ![display respondsToSelector:applySel]) {
        return NO;
    }

    NSMutableArray *modes = [NSMutableArray arrayWithCapacity:2];
    // On Apple Silicon macOS, WindowServer requires hiDPI=1 for CGVirtualDisplay
    // to come online reliably in ScreenCaptureKit; expose 2x physical backing
    // pixels (giving exact logical width x height at crisp Retina density) plus
    // a 1x fallback mode.
    (void)hidpi;
    id mode2x = ((id (*)(id, SEL, NSUInteger, NSUInteger, CGFloat))objc_msgSend)(
        [modeCls alloc], initModeSel, (NSUInteger)width * 2, (NSUInteger)height * 2, (CGFloat)rate);
    if (mode2x) {
        [modes addObject:mode2x];
    }
    id mode1x = ((id (*)(id, SEL, NSUInteger, NSUInteger, CGFloat))objc_msgSend)(
        [modeCls alloc], initModeSel, (NSUInteger)width, (NSUInteger)height, (CGFloat)rate);
    if (mode1x) {
        [modes addObject:mode1x];
    }
    if (modes.count == 0) {
        return NO;
    }

    id settings = [[settingsCls alloc] init];
    if (!settings) {
        return NO;
    }
    ((void (*)(id, SEL, id))objc_msgSend)(settings, setModesSel, modes);
    if ([settings respondsToSelector:setHiDpiSel]) {
        ((void (*)(id, SEL, unsigned int))objc_msgSend)(settings, setHiDpiSel, 1u);
    }

    return ((BOOL (*)(id, SEL, id))objc_msgSend)(display, applySel, settings);
}

int rmd_vdisplay_is_available(void) {
    @autoreleasepool {
        return (NSClassFromString(@"CGVirtualDisplay") != Nil &&
                NSClassFromString(@"CGVirtualDisplayDescriptor") != Nil &&
                NSClassFromString(@"CGVirtualDisplayMode") != Nil &&
                NSClassFromString(@"CGVirtualDisplaySettings") != Nil)
                   ? 1
                   : 0;
    }
}

void *rmd_vdisplay_create(
    const char *name_utf8,
    uint32_t width,
    uint32_t height,
    int hidpi,
    double refresh_hz,
    uint32_t *out_display_id
) {
    @autoreleasepool {
        Class descCls = NSClassFromString(@"CGVirtualDisplayDescriptor");
        Class dispCls = NSClassFromString(@"CGVirtualDisplay");
        if (!descCls || !dispCls) {
            return NULL;
        }

        id desc = [[descCls alloc] init];
        if (!desc) {
            return NULL;
        }

        SEL setQueueSel = NSSelectorFromString(@"setDispatchQueue:");
        SEL setNameSel = NSSelectorFromString(@"setName:");
        SEL setMaxWSel = NSSelectorFromString(@"setMaxPixelsWide:");
        SEL setMaxHSel = NSSelectorFromString(@"setMaxPixelsHigh:");
        SEL setVendorSel = NSSelectorFromString(@"setVendorID:");
        SEL setProductSel = NSSelectorFromString(@"setProductID:");
        SEL setSerialSel = NSSelectorFromString(@"setSerialNum:");
        SEL setSizeSel = NSSelectorFromString(@"setSizeInMillimeters:");
        SEL initDispSel = NSSelectorFromString(@"initWithDescriptor:");
        SEL dispIdSel = NSSelectorFromString(@"displayID");

        if (![dispCls instancesRespondToSelector:initDispSel] ||
            ![dispCls instancesRespondToSelector:dispIdSel]) {
            return NULL;
        }

        if ([desc respondsToSelector:setQueueSel]) {
            ((void (*)(id, SEL, dispatch_queue_t))objc_msgSend)(desc, setQueueSel, rmd_vdisplay_queue());
        }
        NSString *name = name_utf8 ? [NSString stringWithUTF8String:name_utf8] : @"RTCI Virtual Display";
        if ([desc respondsToSelector:setNameSel]) {
            ((void (*)(id, SEL, id))objc_msgSend)(desc, setNameSel, name);
        }
        if ([desc respondsToSelector:setMaxWSel]) {
            ((void (*)(id, SEL, uint32_t))objc_msgSend)(desc, setMaxWSel, 8192u);
        }
        if ([desc respondsToSelector:setMaxHSel]) {
            ((void (*)(id, SEL, uint32_t))objc_msgSend)(desc, setMaxHSel, 8192u);
        }
        if ([desc respondsToSelector:setVendorSel]) {
            ((void (*)(id, SEL, uint32_t))objc_msgSend)(desc, setVendorSel, 0x5254u);
        }
        if ([desc respondsToSelector:setProductSel]) {
            ((void (*)(id, SEL, uint32_t))objc_msgSend)(desc, setProductSel, 0x4349u);
        }
        if ([desc respondsToSelector:setSerialSel]) {
            ((void (*)(id, SEL, uint32_t))objc_msgSend)(desc, setSerialSel, 1u);
        }
        if ([desc respondsToSelector:setSizeSel]) {
            // 16:10 physical dimensions so macOS calculates realistic DPI.
            double aspect = height > 0 ? ((double)width / (double)height) : (16.0 / 10.0);
            CGSize mm = CGSizeMake(340.0 * aspect, 340.0);
            ((void (*)(id, SEL, CGSize))objc_msgSend)(desc, setSizeSel, mm);
        }

        id display = ((id (*)(id, SEL, id))objc_msgSend)([dispCls alloc], initDispSel, desc);
        if (!display) {
            return NULL;
        }

        if (!rmd_vdisplay_apply_mode(display, width, height, hidpi, refresh_hz)) {
            return NULL;
        }

        uint32_t did = ((uint32_t (*)(id, SEL))objc_msgSend)(display, dispIdSel);
        if (did == 0) {
            return NULL;
        }

        RmdVirtualDisplay *handle = (RmdVirtualDisplay *)calloc(1, sizeof(RmdVirtualDisplay));
        if (!handle) {
            return NULL;
        }
        handle->display = (__bridge_retained void *)display;
        handle->display_id = did;
        if (out_display_id) {
            *out_display_id = did;
        }
        return handle;
    }
}

int rmd_vdisplay_resize(void *raw_handle, uint32_t width, uint32_t height, int hidpi, double refresh_hz) {
    if (!raw_handle) {
        return 0;
    }
    @autoreleasepool {
        RmdVirtualDisplay *handle = (RmdVirtualDisplay *)raw_handle;
        id display = (__bridge id)handle->display;
        return rmd_vdisplay_apply_mode(display, width, height, hidpi, refresh_hz) ? 1 : 0;
    }
}

void rmd_vdisplay_destroy(void *raw_handle) {
    if (!raw_handle) {
        return;
    }
    @autoreleasepool {
        RmdVirtualDisplay *handle = (RmdVirtualDisplay *)raw_handle;
        if (handle->display) {
            id display = (__bridge_transfer id)handle->display;
            handle->display = NULL;
            (void)display; // released on scope exit, removing the virtual display
        }
        free(handle);
    }
}
