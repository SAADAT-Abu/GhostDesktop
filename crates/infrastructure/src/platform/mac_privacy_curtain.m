//
//
// @author kongweiguang

#import <AppKit/AppKit.h>
#import <ApplicationServices/ApplicationServices.h>
#import <CoreGraphics/CoreGraphics.h>
#import <Foundation/Foundation.h>
#include <dlfcn.h>
#include <math.h>
#include <stdbool.h>
#include <stdint.h>
#include <unistd.h>

typedef void (*GhostDeskMacEmergencyHotkeyFn)(int32_t cleanup_status);
typedef void (*GhostDeskMacLayoutChangedFn)(uint64_t layout_epoch, const uint32_t *window_ids, size_t count);
typedef void (*GhostDeskMacGammaDowngradedFn)(void);
typedef bool (*GhostDeskMacPrivacyShouldProceedFn)(void *ctx);
typedef int32_t (*CGSDefaultConnectionFn)(void);
typedef int32_t (*CGSSetConnectionPropertyFn)(int32_t, int32_t, CFStringRef, CFTypeRef);

@class GhostDeskCurtainSlot;

static NSMutableArray<GhostDeskCurtainSlot *> *g_privacy_slots = nil;
static NSMutableArray<GhostDeskCurtainSlot *> *g_retiring_slots = nil;
static id g_screen_observer = nil;
static dispatch_source_t g_gamma_timer = nil;
static CFMachPortRef g_key_tap = NULL;
static CFRunLoopSourceRef g_key_tap_source = NULL;
static bool g_pointer_hidden = false;
static bool g_gamma_dark = false;
static bool g_gamma_applied = false;
static uint64_t g_layout_epoch = 0;
static bool g_layout_pending = false;
static bool g_curtain_revealed = false;
static bool g_eaten_p = false;
static bool g_show_notice = true;
static uint32_t g_our_virtual_vendor = 0x4E4E;
static GhostDeskMacEmergencyHotkeyFn g_on_hotkey_cb = NULL;
static GhostDeskMacLayoutChangedFn g_on_layout_cb = NULL;
static GhostDeskMacGammaDowngradedFn g_on_gamma_downgraded_cb = NULL;
static NSImage *g_artwork_image = nil;
static NSImage *g_brand_image = nil;

static const uint32_t kPlaceholderVendor = 0x756E6B6E;
static const uint32_t kPlaceholderModel = 0x76697274;
static const int64_t kVK_ANSI_P = 0x23;

static bool run_on_appkit_main_sync(void (^block)(void)) {
    if ([NSThread isMainThread]) {
        block();
        return true;
    }
    if (NSApp == nil) {
        return false;
    }
    dispatch_sync(dispatch_get_main_queue(), block);
    return true;
}

bool ghostdesk_mac_privacy_is_supported(void) {
    @autoreleasepool {
        return NSApp != nil || [NSThread isMainThread];
    }
}

void ghostdesk_mac_privacy_set_callbacks(
    GhostDeskMacEmergencyHotkeyFn on_hotkey,
    GhostDeskMacLayoutChangedFn on_layout,
    GhostDeskMacGammaDowngradedFn on_gamma_downgraded
) {
    g_on_hotkey_cb = on_hotkey;
    g_on_layout_cb = on_layout;
    g_on_gamma_downgraded_cb = on_gamma_downgraded;
}

static bool enable_background_cursor_control(void) {
    static bool s_checked = false;
    static bool s_ok = false;
    if (s_checked) {
        return s_ok;
    }
    s_checked = true;
    void *conn_sym = dlsym(RTLD_DEFAULT, "_CGSDefaultConnection");
    void *set_sym = dlsym(RTLD_DEFAULT, "CGSSetConnectionProperty");
    if (!conn_sym || !set_sym) {
        return false;
    }
    int32_t cid = ((CGSDefaultConnectionFn)conn_sym)();
    int32_t rc = ((CGSSetConnectionPropertyFn)set_sym)(
        cid, cid, CFSTR("SetsCursorInBackground"), kCFBooleanTrue
    );
    s_ok = (rc == 0);
    return s_ok;
}

static void apply_zero_gamma_on_real_displays(uint32_t *out_eligible, uint32_t *out_darkened) {
    const CGGammaValue zero[2] = {0.0f, 0.0f};
    CGDirectDisplayID ids[32];
    uint32_t count = 0;
    uint32_t eligible = 0;
    uint32_t darkened = 0;
    if (CGGetActiveDisplayList(32, ids, &count) == kCGErrorSuccess) {
        for (uint32_t i = 0; i < count; i++) {
            uint32_t vendor = CGDisplayVendorNumber(ids[i]);
            uint32_t model = CGDisplayModelNumber(ids[i]);
            if (vendor == g_our_virtual_vendor ||
                (vendor == kPlaceholderVendor && model == kPlaceholderModel)) {
                continue;
            }
            eligible++;
            if (CGSetDisplayTransferByTable(ids[i], 2, zero, zero, zero) == kCGErrorSuccess) {
                darkened++;
                g_gamma_applied = true;
            }
        }
    }
    if (out_eligible) {
        *out_eligible = eligible;
    }
    if (out_darkened) {
        *out_darkened = darkened;
    }
}

static void restore_colorsync_if_gamma_applied(void) {
    if (g_gamma_applied || g_gamma_dark) {
        CGDisplayRestoreColorSyncSettings();
    }
    g_gamma_applied = false;
    g_gamma_dark = false;
}

static void notify_gamma_downgraded(void) {
    if (g_on_gamma_downgraded_cb) {
        g_on_gamma_downgraded_cb();
    }
}

static void reapply_gamma_for_current_layout(bool notify_on_downgrade) {
    bool was_dark = g_gamma_dark;
    uint32_t eligible = 0;
    uint32_t darkened = 0;
    apply_zero_gamma_on_real_displays(&eligible, &darkened);
    if (eligible > 0 && darkened == eligible) {
        g_gamma_dark = true;
        g_gamma_applied = true;
        return;
    }
    restore_colorsync_if_gamma_applied();
    if (notify_on_downgrade && was_dark) {
        notify_gamma_downgraded();
    }
}

static void stop_gamma_timer_and_restore_colorsync(void) {
    if (g_gamma_timer) {
        dispatch_source_cancel(g_gamma_timer);
        g_gamma_timer = nil;
    }
    restore_colorsync_if_gamma_applied();
}

void ghostdesk_mac_restore_gamma_and_cursor(void) {
    CGDisplayRestoreColorSyncSettings();
    g_gamma_applied = false;
    g_gamma_dark = false;
    if (CGDisplayShowCursor(CGMainDisplayID()) != kCGErrorSuccess) {
        return;
    }
    g_pointer_hidden = false;
}

static NSColor *srgb_color_a(CGFloat r, CGFloat g, CGFloat b, CGFloat a) {
    return [NSColor colorWithSRGBRed:r / 255.0 green:g / 255.0 blue:b / 255.0 alpha:a];
}

static NSColor *srgb_color(CGFloat r, CGFloat g, CGFloat b) {
    return srgb_color_a(r, g, b, 1.0);
}

static NSFont *curtain_font(CGFloat size, NSFontWeight weight) {
    return [NSFont systemFontOfSize:size weight:weight];
}

static void draw_radial_glow(NSRect rect, CGFloat r, CGFloat g, CGFloat b, CGFloat alpha) {
    if (rect.size.width <= 0.0 || rect.size.height <= 0.0 || alpha <= 0.0) {
        return;
    }
    CGContextRef ctx = [[NSGraphicsContext currentContext] CGContext];
    if (!ctx) {
        return;
    }
    CGColorSpaceRef space = CGColorSpaceCreateWithName(kCGColorSpaceSRGB);
    if (!space) {
        return;
    }
    CGFloat comps[8] = {
        r / 255.0, g / 255.0, b / 255.0, alpha,
        r / 255.0, g / 255.0, b / 255.0, 0.0
    };
    CGFloat locations[2] = {0.0, 1.0};
    CGGradientRef gradient = CGGradientCreateWithColorComponents(space, comps, locations, 2);
    if (gradient) {
        CGPoint center = CGPointMake(NSMidX(rect), NSMidY(rect));
        CGFloat radius = MIN(rect.size.width, rect.size.height) * 0.5;
        CGContextSaveGState(ctx);
        CGContextDrawRadialGradient(ctx, gradient, center, 0.0, center, radius, 0);
        CGContextRestoreGState(ctx);
        CGGradientRelease(gradient);
    }
    CGColorSpaceRelease(space);
}

static NSDictionary *text_attributes(NSFont *font, NSColor *color, CGFloat kern) {
    NSMutableParagraphStyle *style = [[NSMutableParagraphStyle alloc] init];
    style.alignment = NSTextAlignmentCenter;
    return @{
        NSFontAttributeName: font,
        NSForegroundColorAttributeName: color,
        NSParagraphStyleAttributeName: style,
        NSKernAttributeName: @(kern),
    };
}

static NSSize measure_text(NSString *text, NSDictionary *attrs) {
    return [text sizeWithAttributes:attrs];
}

static void draw_centered_text(NSString *text, NSRect rect, NSDictionary *attrs) {
    NSSize size = measure_text(text, attrs);
    CGFloat x = rect.origin.x + (rect.size.width - size.width) * 0.5;
    CGFloat y = rect.origin.y + (rect.size.height - size.height) * 0.5;
    [text drawInRect:NSMakeRect(x, y, size.width, size.height) withAttributes:attrs];
}

static void draw_rounded_rect(NSRect rect, CGFloat radius, NSColor *fill, NSColor *border, CGFloat border_width) {
    NSBezierPath *path = [NSBezierPath bezierPathWithRoundedRect:rect xRadius:radius yRadius:radius];
    [fill setFill];
    [path fill];
    if (border) {
        [border setStroke];
        [path setLineWidth:border_width];
        [path stroke];
    }
}

@interface GhostDeskPrivacyCurtainView : NSView
@end

@implementation GhostDeskPrivacyCurtainView

- (BOOL)isFlipped {
    return YES;
}

- (void)drawRect:(NSRect)dirtyRect {
    (void)dirtyRect;
    NSRect bounds = self.bounds;
    [[NSColor blackColor] setFill];
    NSRectFill(bounds);
    if (!g_show_notice) {
        return;
    }
    if (g_artwork_image && g_artwork_image.size.width > 0 && g_artwork_image.size.height > 0) {
        NSSize src = g_artwork_image.size;
        CGFloat dst_aspect = bounds.size.width / MAX(bounds.size.height, 1.0);
        CGFloat src_aspect = src.width / src.height;
        NSRect from;
        if (src_aspect > dst_aspect) {
            CGFloat crop_w = src.height * dst_aspect;
            from = NSMakeRect((src.width - crop_w) * 0.5, 0, crop_w, src.height);
        } else {
            CGFloat crop_h = src.width / dst_aspect;
            from = NSMakeRect(0, (src.height - crop_h) * 0.5, src.width, crop_h);
        }
        [g_artwork_image drawInRect:bounds
                           fromRect:from
                          operation:NSCompositingOperationCopy
                           fraction:1.0
                    respectFlipped:YES
                             hints:nil];
    } else {
        [srgb_color(6, 13, 27) setFill];
        NSRectFill(bounds);
    }

    CGFloat w = bounds.size.width;
    CGFloat h = bounds.size.height;
    CGFloat avail_w = MAX(w - 32.0, 1.0);
    CGFloat avail_h = MAX(h - 32.0, 1.0);
    NSString *brand_text = @"GhostDesk";
    NSString *title_text = @"Privacy mode is on";
    NSString *subtitle_text = @"This screen is under remote security protection";
    NSString *prefix_text = @"Press";
    NSString *action_text = @"to exit privacy mode";
    NSString *ctrl_text = @"⌃ Control";
    NSString *alt_text = @"⌥ Option";
    NSString *p_text = @"P";
    NSString *plus_text = @"+";
    NSColor *brand_color = srgb_color(157, 184, 223);
    NSColor *title_color = srgb_color(241, 246, 255);
    NSColor *subtitle_color = srgb_color(180, 197, 220);
    NSColor *hint_color = srgb_color(159, 182, 212);
    NSColor *keycap_color = srgb_color(230, 240, 255);
    NSColor *plus_color = srgb_color(126, 151, 184);
    NSColor *action_color = srgb_color(214, 228, 247);

    NSFont *brand_font = nil;
    NSFont *title_font = nil;
    NSFont *subtitle_font = nil;
    NSFont *hint_font = nil;
    NSFont *keycap_font = nil;
    NSDictionary *brand_attrs = nil;
    NSDictionary *title_attrs = nil;
    NSDictionary *subtitle_attrs = nil;
    NSDictionary *hint_attrs = nil;
    NSDictionary *keycap_attrs = nil;
    NSDictionary *plus_attrs = nil;
    NSDictionary *action_attrs = nil;
    NSSize brand_size = NSZeroSize;
    NSSize title_size = NSZeroSize;
    NSSize subtitle_size = NSZeroSize;
    NSSize prefix_size = NSZeroSize;
    NSSize ctrl_size = NSZeroSize;
    NSSize alt_size = NSZeroSize;
    NSSize p_size = NSZeroSize;
    NSSize plus_size = NSZeroSize;
    NSSize action_size = NSZeroSize;
    CGFloat glow = 0.0;
    CGFloat gap_glow_brand = 0.0;
    CGFloat gap_brand_title = 0.0;
    CGFloat gap_title_subtitle = 0.0;
    CGFloat gap_subtitle_hint = 0.0;
    CGFloat brand_h = 0.0;
    CGFloat title_h = 0.0;
    CGFloat subtitle_h = 0.0;
    CGFloat keycap_h = 0.0;
    CGFloat line_h = 0.0;
    CGFloat prefix_w = 0.0;
    CGFloat action_w = 0.0;
    CGFloat plus_w = 0.0;
    CGFloat ctrl_w = 0.0;
    CGFloat alt_w = 0.0;
    CGFloat p_w = 0.0;
    CGFloat key_row_w = 0.0;
    CGFloat hint_w = 0.0;
    CGFloat hint_h = 0.0;
    CGFloat content_w = 0.0;
    CGFloat total_h = 0.0;
    BOOL stacked = NO;

    CGFloat u = 1.0;
    for (int pass = 0; pass < 6; pass++) {
        brand_font = curtain_font(14.0 * u, NSFontWeightSemibold);
        title_font = curtain_font(30.0 * u, NSFontWeightSemibold);
        subtitle_font = curtain_font(15.0 * u, NSFontWeightRegular);
        hint_font = curtain_font(13.0 * u, NSFontWeightRegular);
        keycap_font = curtain_font(12.5 * u, NSFontWeightSemibold);
        brand_attrs = text_attributes(brand_font, brand_color, 0.0);
        title_attrs = text_attributes(title_font, title_color, 0.0);
        subtitle_attrs = text_attributes(subtitle_font, subtitle_color, 0.0);
        hint_attrs = text_attributes(hint_font, hint_color, 0.0);
        keycap_attrs = text_attributes(keycap_font, keycap_color, 0.0);
        plus_attrs = text_attributes(hint_font, plus_color, 0.0);
        action_attrs = text_attributes(hint_font, action_color, 0.0);

        brand_size = measure_text(brand_text, brand_attrs);
        title_size = measure_text(title_text, title_attrs);
        subtitle_size = measure_text(subtitle_text, subtitle_attrs);
        prefix_size = measure_text(prefix_text, hint_attrs);
        ctrl_size = measure_text(ctrl_text, keycap_attrs);
        alt_size = measure_text(alt_text, keycap_attrs);
        p_size = measure_text(p_text, keycap_attrs);
        plus_size = measure_text(plus_text, plus_attrs);
        action_size = measure_text(action_text, action_attrs);

        glow = 104.0 * u;
        gap_glow_brand = 10.0 * u;
        gap_brand_title = 14.0 * u;
        gap_title_subtitle = 6.0 * u;
        gap_subtitle_hint = 24.0 * u;
        brand_h = ceil(brand_size.height) + 4.0 * u + 2.0;
        title_h = ceil(title_size.height) + 4.0 * u + 2.0;
        subtitle_h = ceil(subtitle_size.height) + 4.0 * u + 2.0;
        keycap_h = MAX(26.0 * u,
                       ceil(MAX(ctrl_size.height, MAX(alt_size.height, p_size.height))) + 4.0 * u + 2.0);
        line_h = MAX(keycap_h,
                     ceil(MAX(prefix_size.height, MAX(action_size.height, plus_size.height))) + 4.0 * u + 2.0);
        prefix_w = ceil(prefix_size.width) + ceil(6.0 * u) + 2.0;
        action_w = ceil(action_size.width) + ceil(6.0 * u) + 2.0;
        plus_w = ceil(plus_size.width) + ceil(6.0 * u) + 2.0;
        ctrl_w = ceil(ctrl_size.width) + 2.0 * ceil(10.0 * u) + 2.0;
        alt_w = ceil(alt_size.width) + 2.0 * ceil(10.0 * u) + 2.0;
        p_w = ceil(p_size.width) + 2.0 * ceil(10.0 * u) + 2.0;
        key_row_w = prefix_w + 8.0 * u + ctrl_w + 5.0 * u + plus_w + 5.0 * u +
                    alt_w + 5.0 * u + plus_w + 5.0 * u + p_w;
        CGFloat single_inner_w = key_row_w + 10.0 * u + action_w;
        CGFloat single_hint_w = single_inner_w + 32.0 * u;
        stacked = (w < h) || (single_hint_w > avail_w);
        CGFloat inner_w = stacked ? MAX(key_row_w, action_w) : single_inner_w;
        hint_w = inner_w + 32.0 * u;
        hint_h = stacked ? (10.0 * u + line_h + 6.0 * u + line_h + 10.0 * u)
                         : MAX(46.0 * u, line_h + 16.0 * u);
        content_w = MAX(glow, MAX(hint_w, MAX(ceil(title_size.width) + 8.0 * u,
                    MAX(ceil(subtitle_size.width) + 8.0 * u, ceil(brand_size.width) + 8.0 * u))));
        total_h = glow + gap_glow_brand + brand_h + gap_brand_title + title_h +
                  gap_title_subtitle + subtitle_h + gap_subtitle_hint + hint_h;
        if (content_w <= avail_w && total_h <= avail_h) {
            break;
        }
        CGFloat ratio = MIN(avail_w / MAX(content_w, 1.0), avail_h / MAX(total_h, 1.0));
        u = MAX(0.05, u * ratio * 0.998);
    }

    CGFloat cx = NSMidX(bounds);
    CGFloat y = MAX((h - total_h) * 0.5, 0.0);
    NSRect glow_rect = NSMakeRect(cx - glow * 0.5, y, glow, glow);
    draw_radial_glow(glow_rect, 59.0, 130.0, 246.0, 0.22);
    CGFloat icon = 68.0 * u;
    NSRect icon_rect = NSMakeRect(cx - icon * 0.5, y + (glow - icon) * 0.5, icon, icon);
    if (g_brand_image && g_brand_image.size.width > 0) {
        [g_brand_image drawInRect:icon_rect
                         fromRect:NSZeroRect
                        operation:NSCompositingOperationSourceOver
                         fraction:1.0
                  respectFlipped:YES
                           hints:nil];
    } else {
        draw_centered_text(@"N", icon_rect,
            text_attributes(curtain_font(30.0 * u, NSFontWeightSemibold),
                            srgb_color(157, 200, 255), 0.0));
    }
    y += glow + gap_glow_brand;

    draw_centered_text(brand_text, NSMakeRect(0.0, y, w, brand_h), brand_attrs);
    y += brand_h + gap_brand_title;
    draw_centered_text(title_text, NSMakeRect(0.0, y, w, title_h), title_attrs);
    y += title_h + gap_title_subtitle;
    draw_centered_text(subtitle_text, NSMakeRect(0.0, y, w, subtitle_h), subtitle_attrs);
    y += subtitle_h + gap_subtitle_hint;

    NSRect hint_rect = NSMakeRect(cx - hint_w * 0.5, y, hint_w, hint_h);
    draw_rounded_rect(hint_rect, hint_h * 0.5,
                      srgb_color_a(12, 24, 46, 188.0 / 255.0),
                      srgb_color_a(96, 165, 250, 76.0 / 255.0),
                      MAX(1.0, u));

    CGFloat text_y = stacked ? (hint_rect.origin.y + 10.0 * u)
                            : (hint_rect.origin.y + (hint_h - line_h) * 0.5);
    CGFloat key_y = stacked ? text_y
                            : (hint_rect.origin.y + (hint_h - keycap_h) * 0.5);
    CGFloat row_content_w = stacked ? key_row_w : (key_row_w + 10.0 * u + action_w);
    CGFloat x = hint_rect.origin.x + MAX((hint_w - row_content_w) * 0.5, 0.0);

    draw_centered_text(prefix_text, NSMakeRect(x, text_y, prefix_w, line_h), hint_attrs);
    x += prefix_w + 8.0 * u;
    NSRect ctrl_rect = NSMakeRect(x, key_y, ctrl_w, keycap_h);
    draw_rounded_rect(ctrl_rect, 6.0 * u,
                      srgb_color_a(26, 48, 86, 210.0 / 255.0),
                      srgb_color_a(125, 190, 255, 105.0 / 255.0),
                      MAX(1.0, u));
    draw_centered_text(ctrl_text, ctrl_rect, keycap_attrs);
    x += ctrl_w + 5.0 * u;
    draw_centered_text(plus_text, NSMakeRect(x, text_y, plus_w, line_h), plus_attrs);
    x += plus_w + 5.0 * u;
    NSRect alt_rect = NSMakeRect(x, key_y, alt_w, keycap_h);
    draw_rounded_rect(alt_rect, 6.0 * u,
                      srgb_color_a(26, 48, 86, 210.0 / 255.0),
                      srgb_color_a(125, 190, 255, 105.0 / 255.0),
                      MAX(1.0, u));
    draw_centered_text(alt_text, alt_rect, keycap_attrs);
    x += alt_w + 5.0 * u;
    draw_centered_text(plus_text, NSMakeRect(x, text_y, plus_w, line_h), plus_attrs);
    x += plus_w + 5.0 * u;
    NSRect p_rect = NSMakeRect(x, key_y, p_w, keycap_h);
    draw_rounded_rect(p_rect, 6.0 * u,
                      srgb_color_a(26, 48, 86, 210.0 / 255.0),
                      srgb_color_a(125, 190, 255, 105.0 / 255.0),
                      MAX(1.0, u));
    draw_centered_text(p_text, p_rect, keycap_attrs);
    if (stacked) {
        CGFloat action_y = text_y + line_h + 6.0 * u;
        CGFloat action_x = hint_rect.origin.x + MAX((hint_w - action_w) * 0.5, 0.0);
        draw_centered_text(action_text, NSMakeRect(action_x, action_y, action_w, line_h), action_attrs);
    } else {
        x += p_w + 10.0 * u;
        draw_centered_text(action_text, NSMakeRect(x, text_y, action_w, line_h), action_attrs);
    }
}

@end

@interface GhostDeskCurtainSlot : NSObject
@property (nonatomic, strong) NSWindow *window;
@property (nonatomic, assign) uint32_t displayId;
@property (nonatomic, assign) NSRect screenFrame;
@end

@implementation GhostDeskCurtainSlot
@end

static NSView *build_curtain_view(NSSize size, bool show_notice) {
    (void)show_notice;
    return [[GhostDeskPrivacyCurtainView alloc] initWithFrame:NSMakeRect(0, 0, size.width, size.height)];
}

static uint32_t screen_display_id(NSScreen *screen) {
    id num = screen.deviceDescription[@"NSScreenNumber"];
    if ([num isKindOfClass:[NSNumber class]]) {
        return (uint32_t)[(NSNumber *)num unsignedIntValue];
    }
    return 0;
}

static bool slots_cover_all_current_screens(NSArray<GhostDeskCurtainSlot *> *slots) {
    NSCAssert([NSThread isMainThread], @"slots_cover_all_current_screens must run on main thread");
    NSArray<NSScreen *> *screens = [NSScreen screens];
    if (screens.count == 0 || !slots || slots.count == 0) {
        return false;
    }
    for (NSScreen *screen in screens) {
        uint32_t did = screen_display_id(screen);
        NSRect target = screen.frame;
        bool covered = false;
        for (GhostDeskCurtainSlot *slot in slots) {
            bool id_matches = (did == 0) || (slot.displayId == 0) || (slot.displayId == did);
            if (id_matches &&
                (NSEqualRects(slot.screenFrame, target) || NSContainsRect(slot.window.frame, target))) {
                covered = true;
                break;
            }
        }
        if (!covered) {
            return false;
        }
    }
    return true;
}

static bool screen_covered_by_revealed_slots(
    NSArray<GhostDeskCurtainSlot *> *slots,
    NSScreen *screen
) {
    if (!slots || slots.count == 0 || !screen) {
        return false;
    }
    uint32_t did = screen_display_id(screen);
    NSRect target = screen.frame;
    for (GhostDeskCurtainSlot *slot in slots) {
        if (!slot.window || slot.window.alphaValue < 0.99) {
            continue;
        }
        bool id_matches = (did == 0) || (slot.displayId == 0) || (slot.displayId == did);
        if (id_matches &&
            (NSEqualRects(slot.screenFrame, target) || NSContainsRect(slot.window.frame, target))) {
            return true;
        }
    }
    return false;
}

static NSMutableArray<GhostDeskCurtainSlot *> *build_curtain_slots_for_screens(
    NSArray<GhostDeskCurtainSlot *> *previous_slots,
    bool curtain_revealed
) {
    NSCAssert([NSThread isMainThread], @"build_curtain_slots_for_screens must run on main thread");
    NSMutableArray<GhostDeskCurtainSlot *> *fresh = [[NSMutableArray alloc] init];
    NSInteger shield_level = (NSInteger)CGShieldingWindowLevel();
    for (NSScreen *screen in [NSScreen screens]) {
        bool already_covered = curtain_revealed &&
            screen_covered_by_revealed_slots(previous_slots, screen);
        CGFloat initial_alpha = (curtain_revealed && !already_covered) ? 1.0 : 0.0;
        NSWindow *w = [[NSWindow alloc] initWithContentRect:screen.frame
                                                  styleMask:NSWindowStyleMaskBorderless
                                                    backing:NSBackingStoreBuffered
                                                      defer:NO];
        [w setReleasedWhenClosed:NO];
        w.backgroundColor = [NSColor blackColor];
        w.opaque = YES;
        w.hasShadow = NO;
        w.ignoresMouseEvents = YES;
        w.level = shield_level;
        w.collectionBehavior = NSWindowCollectionBehaviorCanJoinAllSpaces |
                               NSWindowCollectionBehaviorFullScreenAuxiliary |
                               NSWindowCollectionBehaviorStationary |
                               NSWindowCollectionBehaviorIgnoresCycle;
        w.sharingType = NSWindowSharingNone;
        w.alphaValue = initial_alpha;
        w.contentView = build_curtain_view(screen.frame.size, g_show_notice);
        [w setFrame:screen.frame display:NO];
        [w orderFrontRegardless];
        GhostDeskCurtainSlot *slot = [[GhostDeskCurtainSlot alloc] init];
        slot.window = w;
        slot.displayId = screen_display_id(screen);
        slot.screenFrame = screen.frame;
        [fresh addObject:slot];
    }
    return fresh;
}

static int32_t commit_layout_on_main(uint64_t layout_epoch) {
    NSCAssert([NSThread isMainThread], @"commit_layout_on_main must run on main thread");
    if (layout_epoch == 0 || layout_epoch != __atomic_load_n(&g_layout_epoch, __ATOMIC_ACQUIRE)) {
        return -3;
    }
    if (!slots_cover_all_current_screens(g_privacy_slots)) {
        return -4;
    }
    if (!g_layout_pending) {
        for (GhostDeskCurtainSlot *slot in g_privacy_slots) {
            slot.window.alphaValue = 1.0;
        }
        g_curtain_revealed = true;
        return 0;
    }
    g_layout_pending = false;
    if (!g_retiring_slots || g_retiring_slots.count == 0) {
        for (GhostDeskCurtainSlot *slot in g_privacy_slots) {
            slot.window.alphaValue = 1.0;
        }
        g_curtain_revealed = true;
        return 0;
    }
    for (GhostDeskCurtainSlot *slot in g_privacy_slots) {
        slot.window.alphaValue = 1.0;
    }
    g_curtain_revealed = true;
    for (GhostDeskCurtainSlot *slot in g_retiring_slots) {
        [slot.window orderOut:nil];
    }
    [g_retiring_slots removeAllObjects];
    g_retiring_slots = nil;
    return 0;
}

static int32_t rollback_layout_on_main(uint64_t layout_epoch) {
    NSCAssert([NSThread isMainThread], @"rollback_layout_on_main must run on main thread");
    if (layout_epoch == 0 || layout_epoch != __atomic_load_n(&g_layout_epoch, __ATOMIC_ACQUIRE)) {
        return -3;
    }
    g_layout_pending = false;
    __atomic_add_fetch(&g_layout_epoch, 1, __ATOMIC_ACQ_REL);
    if (!g_retiring_slots || g_retiring_slots.count == 0) {
        return 0;
    }
    if (slots_cover_all_current_screens(g_retiring_slots)) {
        NSMutableArray<GhostDeskCurtainSlot *> *fresh = g_privacy_slots;
        g_privacy_slots = g_retiring_slots;
        g_retiring_slots = nil;
        for (GhostDeskCurtainSlot *slot in g_privacy_slots) {
            slot.window.alphaValue = 1.0;
        }
        g_curtain_revealed = true;
        for (GhostDeskCurtainSlot *slot in fresh) {
            [slot.window orderOut:nil];
        }
        [fresh removeAllObjects];
        return 0;
    }
    if (!slots_cover_all_current_screens(g_privacy_slots)) {
        NSMutableArray<GhostDeskCurtainSlot *> *incomplete = g_privacy_slots;
        NSMutableArray<GhostDeskCurtainSlot *> *full = build_curtain_slots_for_screens(nil, true);
        for (GhostDeskCurtainSlot *slot in full) {
            slot.window.alphaValue = 1.0;
            [slot.window orderFrontRegardless];
        }
        g_privacy_slots = full;
        for (GhostDeskCurtainSlot *slot in incomplete) {
            [slot.window orderOut:nil];
        }
        [incomplete removeAllObjects];
    } else {
        for (GhostDeskCurtainSlot *slot in g_privacy_slots) {
            slot.window.alphaValue = 1.0;
            [slot.window orderFrontRegardless];
        }
    }
    g_curtain_revealed = true;
    for (GhostDeskCurtainSlot *slot in g_retiring_slots) {
        [slot.window orderOut:nil];
    }
    [g_retiring_slots removeAllObjects];
    g_retiring_slots = nil;
    return 1;
}

static uint64_t rebuild_transparent_windows_on_main(void) {
    NSCAssert([NSThread isMainThread], @"rebuild_transparent_windows_on_main must run on main thread");
    if (g_retiring_slots && g_retiring_slots.count > 0) {
        (void)rollback_layout_on_main(__atomic_load_n(&g_layout_epoch, __ATOMIC_ACQUIRE));
    }
    uint64_t next_epoch = __atomic_add_fetch(&g_layout_epoch, 1, __ATOMIC_ACQ_REL);
    g_layout_pending = true;
    NSMutableArray<GhostDeskCurtainSlot *> *previous = g_privacy_slots;
    NSMutableArray<GhostDeskCurtainSlot *> *fresh =
        build_curtain_slots_for_screens(previous, g_curtain_revealed);
    g_privacy_slots = fresh;
    if (previous.count > 0) {
        g_retiring_slots = previous;
    } else {
        g_retiring_slots = nil;
    }
    return next_epoch;
}

int32_t ghostdesk_mac_privacy_commit_layout(uint64_t layout_epoch) {
    __block int32_t status = 0;
    if (!run_on_appkit_main_sync(^{
            status = commit_layout_on_main(layout_epoch);
        })) {
        return -2;
    }
    return status;
}

int32_t ghostdesk_mac_privacy_rollback_layout_guarded(uint64_t layout_epoch) {
    __block int32_t status = 0;
    if (!run_on_appkit_main_sync(^{
            status = rollback_layout_on_main(layout_epoch);
        })) {
        return -2;
    }
    return status;
}

void ghostdesk_mac_privacy_rollback_layout(uint64_t layout_epoch) {
    (void)ghostdesk_mac_privacy_rollback_layout_guarded(layout_epoch);
}

size_t ghostdesk_mac_privacy_current_window_ids(uint32_t *out_window_ids, size_t max_window_ids) {
    if (!out_window_ids || max_window_ids == 0) {
        return 0;
    }
    __block size_t written = 0;
    (void)run_on_appkit_main_sync(^{
        size_t n = g_privacy_slots ? g_privacy_slots.count : 0;
        if (n > max_window_ids) {
            n = max_window_ids;
        }
        for (size_t i = 0; i < n; i++) {
            out_window_ids[i] = (uint32_t)g_privacy_slots[i].window.windowNumber;
        }
        written = n;
    });
    return written;
}

uint64_t ghostdesk_mac_privacy_layout_epoch(void) {
    return __atomic_load_n(&g_layout_epoch, __ATOMIC_ACQUIRE);
}

static int32_t hide_all_on_main(void);

static CGEventRef privacy_event_tap_cb(
    CGEventTapProxy proxy,
    CGEventType type,
    CGEventRef event,
    void *refcon
) {
    (void)proxy;
    (void)refcon;
    if (type == kCGEventTapDisabledByTimeout || type == kCGEventTapDisabledByUserInput) {
        if (g_key_tap) {
            CGEventTapEnable(g_key_tap, true);
        }
        return event;
    }
    if (CGEventGetIntegerValueField(event, kCGEventSourceUnixProcessID) == (int64_t)getpid() ||
        CGEventGetIntegerValueField(event, kCGEventSourceUserData) != 0) {
        return event;
    }
    if (CGEventGetIntegerValueField(event, kCGKeyboardEventKeycode) != kVK_ANSI_P) {
        return event;
    }
    if (type == kCGEventKeyUp && g_eaten_p) {
        g_eaten_p = false;
        return NULL;
    }
    CGEventFlags flags = CGEventGetFlags(event);
    bool ctrl = (flags & kCGEventFlagMaskControl) != 0;
    bool alt = (flags & kCGEventFlagMaskAlternate) != 0;
    bool cmd = (flags & kCGEventFlagMaskCommand) != 0;
    if (type == kCGEventKeyDown && ctrl && alt && !cmd) {
        if (!g_eaten_p && CGEventGetIntegerValueField(event, kCGKeyboardEventAutorepeat) == 0) {
            dispatch_async(dispatch_get_main_queue(), ^{
                int32_t cleanup_status = hide_all_on_main();
                if (g_on_hotkey_cb) {
                    g_on_hotkey_cb(cleanup_status);
                }
            });
        }
        g_eaten_p = true;
        return NULL;
    }
    return event;
}

static void install_hotkey_and_screen_observer_on_main(void) {
    if (!g_screen_observer) {
        g_screen_observer = [[NSNotificationCenter defaultCenter]
            addObserverForName:NSApplicationDidChangeScreenParametersNotification
                        object:nil
                         queue:[NSOperationQueue mainQueue]
                    usingBlock:^(NSNotification *note) {
                        (void)note;
                        if (g_privacy_slots.count == 0) {
                            return;
                        }
                        uint64_t layout_epoch = rebuild_transparent_windows_on_main();
                        if (g_gamma_dark) {
                            reapply_gamma_for_current_layout(true);
                        }
                        NSUInteger total = g_privacy_slots.count +
                            (g_retiring_slots ? g_retiring_slots.count : 0);
                        if (!g_on_layout_cb) {
                            (void)rollback_layout_on_main(layout_epoch);
                            return;
                        }
                        if (total > 0) {
                            NSMutableData *buf = [NSMutableData dataWithLength:total * sizeof(uint32_t)];
                            uint32_t *ids = (uint32_t *)buf.mutableBytes;
                            size_t n = 0;
                            for (GhostDeskCurtainSlot *slot in g_privacy_slots) {
                                ids[n++] = (uint32_t)slot.window.windowNumber;
                            }
                            for (GhostDeskCurtainSlot *slot in g_retiring_slots) {
                                ids[n++] = (uint32_t)slot.window.windowNumber;
                            }
                            GhostDeskMacLayoutChangedFn cb = g_on_layout_cb;
                            dispatch_async(dispatch_get_global_queue(QOS_CLASS_USER_INTERACTIVE, 0), ^{
                                cb(layout_epoch, (const uint32_t *)buf.bytes, n);
                            });
                        }
                    }];
    }
    if (!g_key_tap) {
        CGEventMask mask = ((CGEventMask)1 << kCGEventKeyDown) | ((CGEventMask)1 << kCGEventKeyUp);
        g_key_tap = CGEventTapCreate(
            kCGHIDEventTap, kCGHeadInsertEventTap, kCGEventTapOptionDefault, mask, privacy_event_tap_cb, NULL
        );
        if (g_key_tap) {
            g_key_tap_source = CFMachPortCreateRunLoopSource(kCFAllocatorDefault, g_key_tap, 0);
            if (g_key_tap_source) {
                CFRunLoopAddSource(CFRunLoopGetMain(), g_key_tap_source, kCFRunLoopCommonModes);
            }
            CGEventTapEnable(g_key_tap, true);
        }
    }
}

static int32_t hide_all_on_main(void) {
    NSCAssert([NSThread isMainThread], @"hide_all_on_main must run on main thread");
    stop_gamma_timer_and_restore_colorsync();
    g_layout_pending = false;
    g_curtain_revealed = false;
    __atomic_add_fetch(&g_layout_epoch, 1, __ATOMIC_ACQ_REL);
    g_eaten_p = false;
    int32_t cursor_status = 0;
    if (g_pointer_hidden) {
        if (CGDisplayShowCursor(CGMainDisplayID()) == kCGErrorSuccess) {
            g_pointer_hidden = false;
        } else {
            cursor_status = -6;
        }
    }
    if (g_key_tap) {
        CGEventTapEnable(g_key_tap, false);
        CFMachPortInvalidate(g_key_tap);
        CFRelease(g_key_tap);
        g_key_tap = NULL;
    }
    if (g_key_tap_source) {
        CFRunLoopRemoveSource(CFRunLoopGetMain(), g_key_tap_source, kCFRunLoopCommonModes);
        CFRelease(g_key_tap_source);
        g_key_tap_source = NULL;
    }
    if (g_screen_observer) {
        [[NSNotificationCenter defaultCenter] removeObserver:g_screen_observer];
        g_screen_observer = nil;
    }
    for (GhostDeskCurtainSlot *slot in g_privacy_slots) {
        [slot.window orderOut:nil];
    }
    [g_privacy_slots removeAllObjects];
    for (GhostDeskCurtainSlot *slot in g_retiring_slots) {
        [slot.window orderOut:nil];
    }
    [g_retiring_slots removeAllObjects];
    g_retiring_slots = nil;
    g_artwork_image = nil;
    g_brand_image = nil;
    return cursor_status;
}

int32_t ghostdesk_mac_privacy_prepare_hidden(
    bool show_notice,
    uint32_t our_virtual_vendor,
    const uint8_t *artwork_bytes,
    size_t artwork_len,
    const uint8_t *brand_bytes,
    size_t brand_len,
    uint32_t *out_window_ids,
    size_t max_window_ids,
    size_t *out_count,
    uint64_t *out_layout_epoch
) {
    if (!out_window_ids || !out_count || max_window_ids == 0) {
        return -1;
    }
    __block size_t written = 0;
    bool ran = run_on_appkit_main_sync(^{
        g_show_notice = show_notice;
        g_our_virtual_vendor = our_virtual_vendor;
        if (show_notice && artwork_bytes && artwork_len > 0) {
            NSData *data = [NSData dataWithBytes:artwork_bytes length:artwork_len];
            g_artwork_image = [[NSImage alloc] initWithData:data];
        } else {
            g_artwork_image = nil;
        }
        if (show_notice && brand_bytes && brand_len > 0) {
            NSData *data = [NSData dataWithBytes:brand_bytes length:brand_len];
            g_brand_image = [[NSImage alloc] initWithData:data];
        } else {
            g_brand_image = nil;
        }
        uint64_t epoch = 0;
        if (g_privacy_slots.count == 0) {
            epoch = rebuild_transparent_windows_on_main();
        } else {
            if (g_retiring_slots && g_retiring_slots.count > 0) {
                (void)rollback_layout_on_main(__atomic_load_n(&g_layout_epoch, __ATOMIC_ACQUIRE));
            }
            if (!slots_cover_all_current_screens(g_privacy_slots)) {
                epoch = rebuild_transparent_windows_on_main();
            } else {
                for (GhostDeskCurtainSlot *slot in g_privacy_slots) {
                    slot.window.contentView = build_curtain_view(slot.window.frame.size, g_show_notice);
                }
                epoch = __atomic_load_n(&g_layout_epoch, __ATOMIC_ACQUIRE);
                g_layout_pending = true;
            }
        }
        install_hotkey_and_screen_observer_on_main();
        size_t n = 0;
        for (GhostDeskCurtainSlot *slot in g_privacy_slots) {
            if (n >= max_window_ids) {
                break;
            }
            out_window_ids[n++] = (uint32_t)slot.window.windowNumber;
        }
        for (GhostDeskCurtainSlot *slot in g_retiring_slots) {
            if (n >= max_window_ids) {
                break;
            }
            out_window_ids[n++] = (uint32_t)slot.window.windowNumber;
        }
        written = n;
        if (out_layout_epoch) {
            *out_layout_epoch = epoch;
        }
    });
    if (!ran) {
        return -2;
    }
    *out_count = written;
    return 0;
}

int32_t ghostdesk_mac_privacy_reveal(
    uint64_t layout_epoch,
    bool hide_cursor,
    bool enable_black_gamma,
    GhostDeskMacPrivacyShouldProceedFn should_proceed,
    void *should_proceed_ctx,
    bool *out_gamma_dark,
    bool *out_cursor_hidden
) {
    __block int32_t status = 0;
    bool ran = run_on_appkit_main_sync(^{
        if (layout_epoch == 0 ||
            layout_epoch != __atomic_load_n(&g_layout_epoch, __ATOMIC_ACQUIRE)) {
            status = -3;
            return;
        }
        if (g_privacy_slots.count == 0) {
            status = -3;
            return;
        }
        if (should_proceed && !should_proceed(should_proceed_ctx)) {
            status = -5;
            return;
        }
        int32_t committed = commit_layout_on_main(layout_epoch);
        if (committed != 0) {
            status = committed;
            return;
        }
        if (!slots_cover_all_current_screens(g_privacy_slots)) {
            status = -4;
            return;
        }
        for (GhostDeskCurtainSlot *slot in g_privacy_slots) {
            slot.window.alphaValue = 1.0;
        }
        g_curtain_revealed = true;
        if (hide_cursor && !g_pointer_hidden) {
            if (enable_background_cursor_control() &&
                CGDisplayHideCursor(CGMainDisplayID()) == kCGErrorSuccess) {
                g_pointer_hidden = true;
            }
        } else if (!hide_cursor && g_pointer_hidden) {
            if (CGDisplayShowCursor(CGMainDisplayID()) == kCGErrorSuccess) {
                g_pointer_hidden = false;
            }
        }

        if (enable_black_gamma) {
            uint32_t eligible = 0;
            uint32_t darkened = 0;
            apply_zero_gamma_on_real_displays(&eligible, &darkened);
            if (eligible > 0 && darkened == eligible) {
                g_gamma_dark = true;
                g_gamma_applied = true;
            } else {
                restore_colorsync_if_gamma_applied();
            }
            if (!g_gamma_timer && g_gamma_dark) {
                g_gamma_timer = dispatch_source_create(
                    DISPATCH_SOURCE_TYPE_TIMER, 0, 0, dispatch_get_main_queue()
                );
                dispatch_source_set_timer(
                    g_gamma_timer,
                    dispatch_time(DISPATCH_TIME_NOW, (int64_t)NSEC_PER_SEC),
                    NSEC_PER_SEC,
                    100 * NSEC_PER_MSEC
                );
                dispatch_source_set_event_handler(g_gamma_timer, ^{
                    if (g_gamma_dark) {
                        reapply_gamma_for_current_layout(true);
                    }
                });
                dispatch_resume(g_gamma_timer);
            }
        } else {
            stop_gamma_timer_and_restore_colorsync();
        }
        if (out_gamma_dark) {
            *out_gamma_dark = g_gamma_dark;
        }
        if (out_cursor_hidden) {
            *out_cursor_hidden = g_pointer_hidden;
        }
    });
    return ran ? status : -2;
}

int32_t ghostdesk_mac_privacy_hide_checked(void) {
    __block int32_t status = 0;
    if (!run_on_appkit_main_sync(^{
            status = hide_all_on_main();
        })) {
        ghostdesk_mac_restore_gamma_and_cursor();
        return -2;
    }
    return status;
}

void ghostdesk_mac_privacy_hide(void) {
    (void)ghostdesk_mac_privacy_hide_checked();
}
