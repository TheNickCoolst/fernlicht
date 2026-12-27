// Client window: an IOSurface as layer contents (no extra copy or render pass)
// and raw mouse/keyboard events handed to Rust.

#import <Carbon/Carbon.h>
#import <CoreVideo/CoreVideo.h>
#import <IOSurface/IOSurface.h>
#import <Network/Network.h>
#import <QuartzCore/QuartzCore.h>
#import <mach/mach_time.h>
#import <mach/thread_policy.h>
#import <os/lock.h>
#import <pthread.h>

#import "shim.h"

typedef void (*sr_input_cb)(void *ctx, int kind, int code, int down, double a, double b);
// The display takes a new picture at `at` and shows it for `lasts` seconds. This is
// called as long before as it can be, and not on the main thread.
typedef void (*sr_refresh_cb)(void *screen, double at, double lasts);

enum {
    SR_MOVE = 1, SR_BUTTON = 2, SR_SCROLL = 3, SR_KEY = 4, SR_RELEASE = 5, SR_MOVE_REL = 6,
    SR_QUALITY = 7,  // see sr_quality; code 1 if the user has chosen, 0 for another screen
    SR_TICK = 8,     // once a second
    SR_END = 9,      // the program ends as soon as this has been handled
};

static NSInteger sr_setting(NSString *key) {
    static dispatch_once_t once;
    dispatch_once(&once, ^{
        // Until something else is chosen. All the others begin with 0.
        [NSUserDefaults.standardUserDefaults registerDefaults:@{ @"smooth" : @1 }];
    });
    return [NSUserDefaults.standardUserDefaults integerForKey:key];
}

// What the data costs that this Mac takes: 0 nothing, 1 there is only so much of it, as
// with the hotspot of a phone, 2 the user has told macOS to save what it can ("Low Data
// Mode"). It takes a moment to find out: until then, it is 0. Any thread.
int sr_cost(void) {
    static _Atomic int cost;
    static nw_path_monitor_t monitor;
    static dispatch_once_t once;
    dispatch_once(&once, ^{
        monitor = nw_path_monitor_create();
        nw_path_monitor_set_queue(
            monitor, dispatch_queue_create("de.fernlicht.path", DISPATCH_QUEUE_SERIAL));
        nw_path_monitor_set_update_handler(monitor, ^(nw_path_t path) {
            cost = nw_path_is_constrained(path) ? 2 : nw_path_is_expensive(path) ? 1 : 0;
        });
        nw_path_monitor_start(monitor);
    });
    return cost;
}

// How much data to take is one number as well: Mbit/s, or below 0 one of the levels. See
// `Quality::taking` in sr-viewer.
static NSString *sr_level(NSInteger number) {
    switch (number) {
        case -1: return @"Sparsam";
        case -2: return @"Ultrasparsam";
        case -3: return @"Extrem sparsam";
        case -4: return @"Ausgewogen";
        case -6: return @"VPN-Sparmodus (bis 360p, 8 Hz)";
        default: return @"Qualität";
    }
}

// How many times louder to play the sound; 0 as it is.
int sr_boost(void) { return (int)sr_setting(@"boost"); }

// Whether to play more bass than there is.
int sr_bass(void) { return sr_setting(@"bass") != 0; }

// Whether to draw pictures between those of the stream.
int sr_smooth(void) { return sr_setting(@"smooth") != 0; }

// By the clock of the display's refreshes, CACurrentMediaTime.
void sr_wait_until(double at) { mach_wait_until((uint64_t)(at * CVGetHostClockFrequency())); }

// This thread has a little to do every so many seconds, and at once when it wakes up. Like
// the one of the display's refreshes.
void sr_punctual(double every) {
    double second = CVGetHostClockFrequency();
    thread_time_constraint_policy_data_t policy = {
        .period = (uint32_t)(every * second),
        .computation = (uint32_t)(0.0005 * second),
        .constraint = (uint32_t)(0.001 * second),
        .preemptible = true,
    };
    thread_policy_set(pthread_mach_thread_np(pthread_self()), THREAD_TIME_CONSTRAINT_POLICY,
                      (thread_policy_t)&policy, THREAD_TIME_CONSTRAINT_POLICY_COUNT);
}

void sr_stop_app(void) {
    [NSApp stop:nil];
    // stop: only takes effect once another event has been handled.
    [NSApp postEvent:[NSEvent otherEventWithType:NSEventTypeApplicationDefined
                                        location:NSZeroPoint
                                   modifierFlags:0
                                       timestamp:0
                                    windowNumber:0
                                         context:nil
                                         subtype:0
                                           data1:0
                                           data2:0]
             atStart:YES];
}

// macOS leaves out windows that block the app (modal ones) unless told otherwise.
void sr_list_window(NSWindow *window) {
    window.collectionBehavior |=
        NSWindowCollectionBehaviorManaged | NSWindowCollectionBehaviorParticipatesInCycle;
}

// CADisplayLink would be the modern way, but on the main thread it comes 120
// times a second at most, whatever the display can do, and from another thread
// only every second picture reached the screen.
#pragma clang diagnostic push
#pragma clang diagnostic ignored "-Wdeprecated-declarations"
static CVDisplayLinkRef gLink;
// Guards the three below, which its thread uses while the window is open.
static os_unfair_lock gLock = OS_UNFAIR_LOCK_INIT;
static void *gScreen;
static sr_refresh_cb gRefresh;
static CALayer *gPicture;

static CVReturn sr_refresh(__unused CVDisplayLinkRef link, __unused const CVTimeStamp *now,
                           const CVTimeStamp *output, __unused CVOptionFlags in,
                           __unused CVOptionFlags *out, __unused void *ctx) {
    double lasts = (double)output->videoRefreshPeriod / output->videoTimeScale;
    // `output` is the refresh after the next one. Whatever is handed over before the
    // next one is shown then. A millisecond before it is enough, measured: with 0.7 a
    // few come too late.
    double at = output->hostTime / CVGetHostClockFrequency() - lasts - 0.001;
    @autoreleasepool {
        os_unfair_lock_lock(&gLock);
        if (gScreen) gRefresh(gScreen, at, lasts);
        os_unfair_lock_unlock(&gLock);
    }
    return kCVReturnSuccess;
}

static void sr_start_refresh(void *screen, sr_refresh_cb refresh, CALayer *picture) {
    os_unfair_lock_lock(&gLock);
    gScreen = screen;
    gRefresh = refresh;
    gPicture = picture;
    os_unfair_lock_unlock(&gLock);
    if (CVDisplayLinkCreateWithActiveCGDisplays(&gLink) != kCVReturnSuccess) {
        NSLog(@"no display to show pictures on");
        return;
    }
    CVDisplayLinkSetOutputCallback(gLink, sr_refresh, NULL);
    CVDisplayLinkStart(gLink);
}

static void sr_follow_display(NSScreen *screen) {
    NSNumber *display = screen.deviceDescription[@"NSScreenNumber"];
    if (display && gLink) CVDisplayLinkSetCurrentCGDisplay(gLink, display.unsignedIntValue);
}

// Afterwards the screen is no longer used.
static void sr_stop_refresh(void) {
    os_unfair_lock_lock(&gLock);
    gScreen = NULL;
    gPicture = nil;
    os_unfair_lock_unlock(&gLock);
    if (gLink) CVDisplayLinkStop(gLink);
    CVDisplayLinkRelease(gLink);
    gLink = NULL;
}
#pragma clang diagnostic pop

// The PC's mouse pointer, where this Mac draws it. Main thread.
static struct {
    BOOL apart;      // it is not in the picture
    BOOL elsewhere;  // it is at `at` and not where the Mac's mouse is
    CGPoint at;      // in the picture, 0..1
    CGSize display;  // the PC's, in pixels
    CGSize size;     // the shape's, in the same pixels
    CGPoint hot;     // the one that points at something
} gPointer;
// What it looks like; NULL while it is hidden.
static CGImageRef gShape;

@interface SRView : NSView <NSWindowDelegate>
@property(nonatomic) CGSize video;
@property(nonatomic) sr_input_cb cb;
@property(nonatomic) void *ctx;
@property(nonatomic) int64_t ignoreTag;
// Buttons that went down inside the picture.
@property(nonatomic) unsigned held;
// Keys that had been pressed on this Mac when Cmd went down.
@property(nonatomic) uint32_t pressed;
// Mouse mode for games: hidden, locked cursor, movement sent as deltas.
@property(nonatomic) BOOL relative;
// Where the mouse was in the picture when that was sent last, 0..1.
@property(nonatomic) CGPoint sent;
@property(nonatomic, copy) NSString *baseTitle;
@property(nonatomic, strong) CATextLayer *message;
@property(nonatomic, strong) CATextLayer *numbers;
// The PC's pointer where the Mac's own cannot stand in for it.
@property(nonatomic, strong) CALayer *pointer;
// The Mac's pointer over the picture.
@property(nonatomic, strong) NSCursor *cursor;
@end

// White text on a dark plate, on top of the picture.
static CATextLayer *sr_text_layer(CGFloat size) {
    CATextLayer *text = [CATextLayer layer];
    text.font = (__bridge CFTypeRef)[NSFont monospacedDigitSystemFontOfSize:size
                                                                     weight:NSFontWeightMedium];
    text.fontSize = size;
    text.alignmentMode = kCAAlignmentCenter;
    text.foregroundColor = CGColorGetConstantColor(kCGColorWhite);
    text.backgroundColor = [NSColor colorWithWhite:0 alpha:0.6].CGColor;
    text.cornerRadius = 8;
    text.hidden = YES;
    return text;
}

@implementation SRView
- (BOOL)isFlipped { return YES; }
- (BOOL)acceptsFirstResponder { return YES; }

// The picture's size on screen; it is always in the middle.
- (CGSize)shown {
    CGSize v = self.video;
    NSSize b = self.bounds.size;
    if (v.width <= 0 || v.height <= 0) return CGSizeZero;
    if (sr_setting(@"fill")) return b;
    CGFloat scale = MIN(b.width / v.width, b.height / v.height);
    return CGSizeMake(v.width * scale, v.height * scale);
}

// Where it is.
- (NSRect)picture {
    NSSize b = self.bounds.size;
    CGSize shown = self.shown;
    return NSMakeRect((b.width - shown.width) / 2, (b.height - shown.height) / 2, shown.width,
                      shown.height);
}

- (void)layout {
    [super layout];
    [self placeTexts];
    [self pointerChanged];
}

- (void)placeTexts {
    [CATransaction begin];
    [CATransaction setDisableActions:YES];
    self.layer.contentsGravity = sr_setting(@"fill") ? kCAGravityResize : kCAGravityResizeAspect;
    NSSize b = self.bounds.size;
    for (CATextLayer *text in @[ self.message, self.numbers ]) {
        text.contentsScale = self.window.backingScaleFactor ?: 2;
        CGSize size = [text preferredFrameSize];
        CGFloat w = ceil(size.width) + 24, h = ceil(size.height) + 2;
        CGFloat top = 10;
        if (text == self.message) {
            text.frame = CGRectMake((b.width - w) / 2, (b.height - h) / 2, w, h);
        } else {
            CGFloat y = self.layer.contentsAreFlipped ? top : b.height - h - top;
            text.frame = CGRectMake(10, y, w, h);
        }
    }
    [CATransaction commit];
}

- (void)setText:(NSString *)string of:(CATextLayer *)text {
    if ([text.string isEqual:string]) return;
    [CATransaction begin];
    [CATransaction setDisableActions:YES];
    text.string = string;
    text.hidden = string.length == 0;
    [CATransaction commit];
    [self placeTexts];
}

// The picture has this size from now on.
- (void)fit:(CGSize)size {
    if (CGSizeEqualToSize(self.video, size) || size.width <= 0 || size.height <= 0) return;
    self.video = size;
    NSWindow *window = self.window;
    [window invalidateCursorRectsForView:self];
    [self pointerChanged];
    if (window.styleMask & NSWindowStyleMaskFullScreen) return;
    NSRect area = window.screen.visibleFrame;
    CGFloat k = MIN(NSWidth(area) * 0.8 / size.width, NSHeight(area) * 0.8 / size.height);
    window.contentAspectRatio = size;
    [window setContentSize:NSMakeSize(size.width * k, size.height * k)];
    [window center];
}

- (void)tick:(NSTimer *)timer { self.cb(self.ctx, SR_TICK, 0, 0, 0, 0); }

// ---------- menu "Bild und Ton" ----------

- (void)choose:(NSMenuItem *)item {
    [NSUserDefaults.standardUserDefaults setInteger:item.tag forKey:item.representedObject];
    self.cb(self.ctx, SR_QUALITY, 1, 0, 0, 0);
}

- (void)toggle:(NSMenuItem *)item {
    NSString *key = item.representedObject;
    [NSUserDefaults.standardUserDefaults setInteger:!sr_setting(key) forKey:key];
    if (!sr_setting(@"numbers")) [self setText:@"" of:self.numbers];
    [self placeTexts];
    [self.window invalidateCursorRectsForView:self];
    [self pointerChanged];
    self.cb(self.ctx, SR_TICK, 0, 0, 0, 0);
}

// Something that the other side of this has to know.
- (void)toggleChoice:(NSMenuItem *)item {
    NSString *key = item.representedObject;
    [NSUserDefaults.standardUserDefaults setInteger:!sr_setting(key) forKey:key];
    self.cb(self.ctx, SR_QUALITY, 1, 0, 0, 0);
}

- (void)togglePointer:(id)sender {
    [NSUserDefaults.standardUserDefaults setInteger:!sr_setting(@"pcpointer") forKey:@"pcpointer"];
    self.cb(self.ctx, SR_QUALITY, 1, 0, 0, 0);
}

- (void)toggleGameMode:(id)sender { [self setRelativeMode:!self.relative]; }
- (void)disconnect:(id)sender { [self.window close]; }

- (BOOL)validateMenuItem:(NSMenuItem *)item {
    BOOL on = NO;
    if (item.action == @selector(choose:)) {
        on = sr_setting(item.representedObject) == item.tag;
    } else if (item.action == @selector(toggle:) || item.action == @selector(toggleChoice:)) {
        on = sr_setting(item.representedObject) != 0;
    } else if (item.action == @selector(toggleGameMode:)) {
        on = self.relative;
    } else if (item.action == @selector(togglePointer:)) {
        on = !sr_setting(@"pcpointer");
        item.title = on && !gPointer.apart
                         ? @"Mauszeiger ohne Verzögerung (braucht den neuen Host am PC)"
                         : @"Mauszeiger ohne Verzögerung";
    }
    item.state = on ? NSControlStateValueOn : NSControlStateValueOff;
    return YES;
}

- (NSMenuItem *)item:(NSString *)title action:(SEL)action key:(NSString *)key in:(NSMenu *)menu {
    NSMenuItem *item = [menu addItemWithTitle:title action:action keyEquivalent:@""];
    item.target = self;
    item.representedObject = key;
    return item;
}

// A menu with one of several numbers to choose, 0 for the automatic one. Among the
// `values`, that is a line.
- (void)number:(NSString *)title
           key:(NSString *)key
     automatic:(NSString *)automatic
          unit:(NSString *)unit
        values:(NSArray<NSNumber *> *)values
            in:(NSMenu *)menu {
    NSMenu *choices = [[NSMenu alloc] initWithTitle:title];
    [self item:automatic action:@selector(choose:) key:key in:choices];
    [choices addItem:[NSMenuItem separatorItem]];
    for (NSNumber *value in values) {
        NSInteger number = value.integerValue;
        if (number == 0) {
            [choices addItem:[NSMenuItem separatorItem]];
            continue;
        }
        NSString *name = number < 0 ? sr_level(number)
                                    : [NSString stringWithFormat:@"%@%@", value, unit];
        [self item:name action:@selector(choose:) key:key in:choices].tag = number;
    }
    NSMenuItem *item = [menu addItemWithTitle:title action:nil keyEquivalent:@""];
    item.submenu = choices;
}

- (NSMenuItem *)pictureMenu {
    NSMenu *menu = [[NSMenu alloc] initWithTitle:@"Bild und Ton"];
    [self number:@"Bilder pro Sekunde" key:@"fps" automatic:@"Automatisch" unit:@""
          values:@[ @30, @60, @90, @120, @144 ] in:menu];
    [self number:@"Auflösung" key:@"height" automatic:@"Wie am PC" unit:@"p"
          values:@[ @1440, @1080, @720 ] in:menu];
    [self number:@"Datenverbrauch" key:@"mbit"
       automatic:@"Automatisch (passt sich der Verbindung an)" unit:@" Mbit/s"
          values:@[ @-5, @-4, @-1, @-2, @-3, @-6, @0, @5, @10, @20, @40, @80, @150 ] in:menu];
    [self number:@"Ton lauter" key:@"boost" automatic:@"Normal" unit:@"-fach"
          values:@[ @2, @4, @8 ] in:menu];
    [self item:@"Mehr Bums (kräftiger Bass)" action:@selector(toggleChoice:) key:@"bass" in:menu];
    [menu addItem:[NSMenuItem separatorItem]];
    [self item:@"Messwerte im Bild" action:@selector(toggle:) key:@"numbers" in:menu];
    [self item:@"Bildschirm ausfüllen" action:@selector(toggle:) key:@"fill" in:menu];
    [menu addItem:[NSMenuItem separatorItem]];
    [self item:@"Extra flüssig (Zwischenbilder)" action:@selector(toggleChoice:) key:@"smooth"
            in:menu];
    [self item:@"Mauszeiger ohne Verzögerung" action:@selector(togglePointer:) key:nil in:menu];
    // Only shown here: these keys are caught in key:, all others go to the PC.
    [self item:@"Spielmodus für die Maus (Ctrl+Option+Cmd+M)" action:@selector(toggleGameMode:)
           key:nil in:menu];
    [self item:@"Verbindung trennen (Ctrl+Option+Cmd+Q)" action:@selector(disconnect:) key:nil
            in:menu];
    NSMenuItem *item = [NSMenuItem new];
    item.submenu = menu;
    return item;
}

// Our own host on this machine injects events; sending those back would loop.
- (BOOL)isInjected:(NSEvent *)e {
    CGEventRef cg = e.CGEvent;
    return cg && CGEventGetIntegerValueField(cg, kCGEventSourceUserData) == self.ignoreTag;
}

// Position in the picture as 0..1 (clamped). Returns whether it was inside.
- (BOOL)locate:(NSEvent *)e at:(CGPoint *)out {
    NSRect picture = self.picture;
    if (NSIsEmptyRect(picture)) return NO;
    NSPoint p = [self convertPoint:e.locationInWindow fromView:nil];
    CGFloat x = (p.x - NSMinX(picture)) / NSWidth(picture);
    CGFloat y = (p.y - NSMinY(picture)) / NSHeight(picture);
    out->x = MAX(0, MIN(1, x));
    out->y = MAX(0, MIN(1, y));
    return x >= 0 && x <= 1 && y >= 0 && y <= 1;
}

- (void)send:(CGPoint)p {
    self.sent = p;
    self.cb(self.ctx, SR_MOVE, 0, 0, p.x, p.y);
}

- (void)moved:(NSEvent *)e {
    CGPoint p = CGPointZero;
    if ([self isInjected:e]) return;
    if (self.relative) {
        self.cb(self.ctx, SR_MOVE_REL, 0, 0, e.deltaX, e.deltaY);
        return;
    }
    if ([self locate:e at:&p] || self.held) [self send:p];
}

- (void)button:(NSInteger)b down:(BOOL)down event:(NSEvent *)e {
    CGPoint p = CGPointZero;
    if ([self isInjected:e] || b < 0 || b > 4) return;
    BOOL inside = [self locate:e at:&p] || self.relative;
    if (down ? !inside : !(self.held & (1u << b))) return;
    self.held = down ? (self.held | (1u << b)) : (self.held & ~(1u << b));
    if (!self.relative) [self send:p];
    self.cb(self.ctx, SR_BUTTON, (int)b, down, 0, 0);
}

- (void)mouseMoved:(NSEvent *)e { [self moved:e]; }
- (void)mouseDragged:(NSEvent *)e { [self moved:e]; }
- (void)rightMouseDragged:(NSEvent *)e { [self moved:e]; }
- (void)otherMouseDragged:(NSEvent *)e { [self moved:e]; }
- (void)mouseDown:(NSEvent *)e { [self button:0 down:YES event:e]; }
- (void)mouseUp:(NSEvent *)e { [self button:0 down:NO event:e]; }
- (void)rightMouseDown:(NSEvent *)e { [self button:1 down:YES event:e]; }
- (void)rightMouseUp:(NSEvent *)e { [self button:1 down:NO event:e]; }
- (void)otherMouseDown:(NSEvent *)e { [self button:e.buttonNumber down:YES event:e]; }
- (void)otherMouseUp:(NSEvent *)e { [self button:e.buttonNumber down:NO event:e]; }

- (void)scrollWheel:(NSEvent *)e {
    CGPoint p = CGPointZero;
    if ([self isInjected:e] || (![self locate:e at:&p] && !self.relative)) return;
    // 120 units per wheel detent; a detent is 10 points of precise scrolling.
    double k = e.hasPreciseScrollingDeltas ? 12 : 120;
    // AppKit counts leftwards as positive, the protocol rightwards.
    self.cb(self.ctx, SR_SCROLL, 0, 0, -e.scrollingDeltaX * k, e.scrollingDeltaY * k);
}

- (void)updateTrackingAreas {
    [super updateTrackingAreas];
    for (NSTrackingArea *a in self.trackingAreas) [self removeTrackingArea:a];
    NSTrackingAreaOptions options =
        NSTrackingMouseMoved | NSTrackingActiveInKeyWindow | NSTrackingInVisibleRect;
    [self addTrackingArea:[[NSTrackingArea alloc] initWithRect:NSZeroRect
                                                       options:options
                                                         owner:self
                                                      userInfo:nil]];
}

// Put the Mac's pointer at this place of the picture, 0..1.
- (void)warp:(CGPoint)to {
    NSRect r = self.picture;
    NSPoint p = NSMakePoint(NSMinX(r) + to.x * NSWidth(r), NSMinY(r) + to.y * NSHeight(r));
    p = [self.window convertPointToScreen:[self convertPoint:p toView:nil]];
    CGFloat top = NSMaxY(NSScreen.screens.firstObject.frame);
    CGWarpMouseCursorPosition(CGPointMake(p.x, top - p.y));
}

- (void)setRelativeMode:(BOOL)on {
    if (on == self.relative) return;
    self.relative = on;
    if (on) {
        // Put the cursor into the window so that events keep arriving here.
        [self warp:CGPointMake(0.5, 0.5)];
        CGAssociateMouseAndMouseCursorPosition(false);
        [NSCursor hide];
    } else {
        // It goes on from where the PC's pointer is, if that is known.
        if (gPointer.apart && gShape && gPointer.elsewhere) [self warp:gPointer.at];
        CGAssociateMouseAndMouseCursorPosition(true);
        [NSCursor unhide];
    }
    [self pointerChanged];
    self.window.title = on ? [self.baseTitle stringByAppendingString:
                                 @"  -  Spielmodus (Ctrl+Option+Cmd+M beendet ihn)"]
                           : self.baseTitle;
}

// Returns whether the event belongs to the host and must not act locally.
- (BOOL)key:(NSEvent *)e {
    if ([self isInjected:e]) return YES;
    int code = e.keyCode;
    NSEventModifierFlags flags = e.modifierFlags;
    // Apple ISO keyboards report the two keys next to Shift and 1 swapped.
    if ((code == 10 || code == 50) && KBGetLayoutType(LMGetKbdType()) == kKeyboardISO) {
        code = code == 10 ? 50 : 10;
    }
    if (e.type == NSEventTypeFlagsChanged) {
        if (code == 57) {  // caps lock reports only toggles
            self.cb(self.ctx, SR_KEY, code, 1, 0, 0);
            self.cb(self.ctx, SR_KEY, code, 0, 0, 0);
            return YES;
        }
        // Device-dependent bits tell left and right apart. Events made by
        // other programs (joycon2mouse) only carry the generic bit.
        NSUInteger bit, pair, generic;
        switch (code) {
            case 56: bit = 0x2; pair = 0x6; generic = NSEventModifierFlagShift; break;
            case 60: bit = 0x4; pair = 0x6; generic = NSEventModifierFlagShift; break;
            case 59: bit = 0x1; pair = 0x2001; generic = NSEventModifierFlagControl; break;
            case 62: bit = 0x2000; pair = 0x2001; generic = NSEventModifierFlagControl; break;
            case 58: bit = 0x20; pair = 0x60; generic = NSEventModifierFlagOption; break;
            case 61: bit = 0x40; pair = 0x60; generic = NSEventModifierFlagOption; break;
            case 55: bit = 0x8; pair = 0x18; generic = NSEventModifierFlagCommand; break;
            case 54: bit = 0x10; pair = 0x18; generic = NSEventModifierFlagCommand; break;
            default: return NO;
        }
        BOOL down = (flags & pair) ? (flags & bit) != 0 : (flags & generic) != 0;
        BOOL ours = NO;
        if (generic == NSEventModifierFlagCommand) {
            // macOS keeps its own shortcuts to itself, but it counts their keys.
            uint32_t pressed = CGEventSourceCounterForEventType(
                kCGEventSourceStateHIDSystemState, kCGEventKeyDown);
            ours = !down && pressed != self.pressed;
            self.pressed = pressed;
        }
        self.cb(self.ctx, SR_KEY, code, down, ours, 0);
        return YES;
    }
    NSEventModifierFlags quit = NSEventModifierFlagControl | NSEventModifierFlagOption |
                                NSEventModifierFlagCommand;
    if (e.type == NSEventTypeKeyDown && code == 12 && (flags & quit) == quit) {
        [self.window close];
        return YES;
    }
    if (code == 46 && (flags & quit) == quit) {  // the M key
        if (e.type == NSEventTypeKeyDown && !e.isARepeat) {
            // The chord's modifiers already went to the host: let go of them.
            self.cb(self.ctx, SR_RELEASE, 0, 0, 0, 0);
            [self setRelativeMode:!self.relative];
        }
        return YES;
    }
    self.cb(self.ctx, SR_KEY, code, e.type == NSEventTypeKeyDown, 0, 0);
    return YES;
}

// ---------- the PC's mouse pointer ----------

// The PC's pointer instead of the Mac's, or nothing while it is in the picture
// already, somewhere else or hidden.
- (NSCursor *)wantedCursor {
    static NSCursor *none, *shaped;
    static CGImageRef shape;
    static CGSize size;
    if (!none) {
        NSImage *clear = [NSImage imageWithSize:NSMakeSize(16, 16)
                                        flipped:NO
                                 drawingHandler:^BOOL(__unused NSRect r) { return YES; }];
        none = [[NSCursor alloc] initWithImage:clear hotSpot:NSZeroPoint];
    }
    if (!gPointer.apart || !gShape || gPointer.elsewhere) return none;
    CGSize now = self.pointerSize;
    if (shape != gShape || !CGSizeEqualToSize(size, now)) {
        CGImageRelease(shape);
        shape = CGImageRetain(gShape);
        size = now;
        NSPoint hot = NSMakePoint(gPointer.hot.x * now.width / gPointer.size.width,
                                  gPointer.hot.y * now.height / gPointer.size.height);
        NSImage *image = [[NSImage alloc] initWithCGImage:shape size:now];
        shaped = [[NSCursor alloc] initWithImage:image hotSpot:hot];
    }
    return shaped;
}

// As large as it would be in the picture, but never too small to be seen. In
// points.
- (CGSize)pointerSize {
    CGSize shown = self.shown, display = gPointer.display;
    CGFloat scale = 1;
    if (shown.width > 0 && display.width > 0 && display.height > 0) {
        scale = MIN(shown.width / display.width, shown.height / display.height);
    }
    scale = MAX(scale, 0.6);
    return CGSizeMake(MAX(1, round(gPointer.size.width * scale)),
                      MAX(1, round(gPointer.size.height * scale)));
}

- (void)resetCursorRects {
    if (!NSIsEmptyRect(self.picture)) [self addCursorRect:self.picture cursor:self.wantedCursor];
}

// Something about the PC's pointer or its place on this screen has changed.
- (void)pointerChanged {
    [self placePointer];
    NSCursor *cursor = self.wantedCursor;
    if (cursor == self.cursor) return;
    self.cursor = cursor;
    [self.window invalidateCursorRectsForView:self];
    // That waits for the mouse, or for its button to be let go.
    if (self.underMouse) [cursor set];
}

// Whether the mouse is over the picture and nothing in between.
- (BOOL)underMouse {
    NSWindow *window = self.window;
    if (!window.isKeyWindow || self.relative) return NO;
    NSPoint p = NSEvent.mouseLocation;
    NSInteger top = [NSWindow windowNumberAtPoint:p belowWindowWithWindowNumber:0];
    p = [self convertPoint:[window convertPointFromScreen:p] fromView:nil];
    return top == window.windowNumber && NSPointInRect(p, self.picture);
}

// The PC's pointer is not at the Mac's mouse: a program there has moved it, or the
// Mac's is locked for a game.
- (void)placePointer {
    BOOL shown = gPointer.apart && gShape && (gPointer.elsewhere || self.relative);
    [CATransaction begin];
    [CATransaction setDisableActions:YES];
    self.pointer.hidden = !shown;
    if (shown) {
        CGPoint at = gPointer.elsewhere ? gPointer.at : self.sent;
        CGSize size = self.pointerSize;
        NSRect picture = self.picture;
        CGFloat x = NSMinX(picture) + at.x * NSWidth(picture);
        CGFloat y = NSMinY(picture) + at.y * NSHeight(picture);
        x -= gPointer.hot.x * size.width / gPointer.size.width;
        y -= gPointer.hot.y * size.height / gPointer.size.height;
        if (!self.layer.contentsAreFlipped) y = self.bounds.size.height - y - size.height;
        // Between two pixels it would be blurred.
        CGFloat fine = self.window.backingScaleFactor ?: 1;
        self.pointer.frame =
            CGRectMake(round(x * fine) / fine, round(y * fine) / fine, size.width, size.height);
        self.pointer.contents = (__bridge id)gShape;
    }
    [CATransaction commit];
}

- (void)releaseHeld {
    [self setRelativeMode:NO];
    self.held = 0;
    self.cb(self.ctx, SR_RELEASE, 0, 0, 0, 0);
}

// Another display may well have another rate.
- (void)followDisplay {
    sr_follow_display(self.window.screen);
    self.cb(self.ctx, SR_QUALITY, 0, 0, 0, 0);
}

- (void)windowDidChangeScreen:(NSNotification *)n { [self followDisplay]; }

- (void)windowDidResignKey:(NSNotification *)n { [self releaseHeld]; }

// The next window opens as this one was left. Only on the full screen can every
// pixel of the picture have one of its own.
- (void)windowDidEnterFullScreen:(NSNotification *)n {
    [NSUserDefaults.standardUserDefaults setBool:YES forKey:@"fullscreen"];
}

- (void)windowDidExitFullScreen:(NSNotification *)n {
    [NSUserDefaults.standardUserDefaults setBool:NO forKey:@"fullscreen"];
}

- (void)windowWillClose:(NSNotification *)n {
    [self releaseHeld];
    sr_stop_app();
}
@end

static SRView *gView;

// The wanted picture; 0 where the PC may choose, and whether this Mac draws the
// mouse pointer. Main thread.
void sr_quality(int *height, int *fps, int *mbit, int *pointer) {
    NSInteger rate = sr_setting(@"fps");
    // As smooth as the display with the window, within reason.
    NSScreen *screen = gView.window.screen ?: NSScreen.mainScreen;
    if (rate == 0) rate = MAX(30, MIN(240, screen.maximumFramesPerSecond));
    *height = (int)sr_setting(@"height");
    *fps = (int)rate;
    *mbit = (int)sr_setting(@"mbit");
    *pointer = !sr_setting(@"pcpointer");
}

static void sr_ignore(__unused void *ctx, __unused int kind, __unused int code,
                      __unused int down, __unused double a, __unused double b) {}

void sr_app_setup(void) {
    [NSApplication sharedApplication];
    [NSApp setActivationPolicy:NSApplicationActivationPolicyRegular];
    if (NSApp.mainMenu) return;
    NSMenu *bar = [NSMenu new];
    NSMenu *app = [NSMenu new];
    [app addItemWithTitle:@"Fernlicht beenden" action:@selector(terminate:) keyEquivalent:@"q"];
    NSMenu *edit = [[NSMenu alloc] initWithTitle:@"Bearbeiten"];
    [edit addItemWithTitle:@"Ausschneiden" action:@selector(cut:) keyEquivalent:@"x"];
    [edit addItemWithTitle:@"Kopieren" action:@selector(copy:) keyEquivalent:@"c"];
    [edit addItemWithTitle:@"Einsetzen" action:@selector(paste:) keyEquivalent:@"v"];
    [edit addItemWithTitle:@"Alles auswählen" action:@selector(selectAll:) keyEquivalent:@"a"];
    for (NSMenu *menu in @[ app, edit ]) {
        NSMenuItem *item = [NSMenuItem new];
        item.submenu = menu;
        [bar addItem:item];
    }
    NSApp.mainMenu = bar;
}

// Runs on the main thread until the window closes.
void sr_win_run(const char *title, int fullscreen, int64_t ignore_tag, void *ctx,
                sr_input_cb cb, void *screen, sr_refresh_cb refresh) {
    @autoreleasepool {
        sr_app_setup();
        // Nothing is known about this PC's pointer yet.
        CGImageRelease(gShape);
        gShape = NULL;
        memset(&gPointer, 0, sizeof gPointer);

        NSSize area = NSScreen.mainScreen.visibleFrame.size;
        NSRect frame = NSMakeRect(0, 0, area.width * 0.8, area.height * 0.8);
        NSWindow *window = [[NSWindow alloc]
            initWithContentRect:frame
                      styleMask:NSWindowStyleMaskTitled | NSWindowStyleMaskClosable |
                                NSWindowStyleMaskMiniaturizable | NSWindowStyleMaskResizable
                        backing:NSBackingStoreBuffered
                          defer:NO];
        window.releasedWhenClosed = NO;
        window.title = @(title);

        SRView *view = [[SRView alloc] initWithFrame:frame];
        view.cb = cb;
        view.ctx = ctx;
        view.ignoreTag = ignore_tag;
        view.baseTitle = @(title);
        CALayer *layer = [CALayer layer];
        layer.backgroundColor = CGColorGetConstantColor(kCGColorBlack);
        layer.contentsGravity = kCAGravityResizeAspect;
        // Sharper than the usual one where the picture is enlarged. It is not
        // in the headers; a Core Animation without it takes the usual one.
        layer.magnificationFilter = @"cubic";
        view.layer = layer;
        view.wantsLayer = YES;
        view.message = sr_text_layer(16);
        view.numbers = sr_text_layer(12);
        view.pointer = [CALayer layer];
        view.pointer.hidden = YES;
        [layer addSublayer:view.pointer];
        [layer addSublayer:view.message];
        [layer addSublayer:view.numbers];
        window.contentView = view;
        window.delegate = view;
        [window center];
        [window makeKeyAndOrderFront:nil];
        [window makeFirstResponder:view];
        if (fullscreen || sr_setting(@"fullscreen")) [window toggleFullScreen:nil];

        // A monitor, not keyDown:, so that Cmd shortcuts and their releases
        // reach the host too.
        id monitor = [NSEvent
            addLocalMonitorForEventsMatchingMask:NSEventMaskKeyDown | NSEventMaskKeyUp |
                                                 NSEventMaskFlagsChanged
                                         handler:^NSEvent *(NSEvent *e) {
                                             if (e.window != window) return e;
                                             return [view key:e] ? nil : e;
                                         }];
        gView = view;
        NSMenuItem *menu = [view pictureMenu];
        [NSApp.mainMenu addItem:menu];
        NSTimer *timer = [NSTimer timerWithTimeInterval:1
                                                 target:view
                                               selector:@selector(tick:)
                                               userInfo:nil
                                                repeats:YES];
        [NSRunLoop.mainRunLoop addTimer:timer forMode:NSRunLoopCommonModes];
        sr_start_refresh(screen, refresh, layer);
        [view followDisplay];
        [NSApp activateIgnoringOtherApps:YES];
        // Watching without touching anything must not put the display to sleep.
        id<NSObject> awake = [NSProcessInfo.processInfo
            beginActivityWithOptions:NSActivityUserInitiated | NSActivityIdleDisplaySleepDisabled
                              reason:@"Streaming"];
        // Quitting (Dock, menu, logging out) ends the program without closing the
        // window, and the PC would go on for some seconds if nobody told it.
        id quitting = [NSNotificationCenter.defaultCenter
            addObserverForName:NSApplicationWillTerminateNotification
                        object:nil
                         queue:nil
                    usingBlock:^(__unused NSNotification *n) {
                        [view releaseHeld];
                        view.cb(view.ctx, SR_END, 0, 0, 0, 0);
                    }];
        [NSApp run];
        [NSNotificationCenter.defaultCenter removeObserver:quitting];
        [NSProcessInfo.processInfo endActivity:awake];
        [NSEvent removeMonitor:monitor];
        [timer invalidate];
        sr_stop_refresh();
        [NSApp.mainMenu removeItem:menu];
        gView = nil;
        // AppKit may keep the window for a moment (closing animation), but `ctx`
        // is gone once this function returns.
        window.delegate = nil;
        view.cb = sr_ignore;
        view.ctx = NULL;
    }
}

// Only while the refresh callback runs. The layer keeps the surface.
void sr_win_show(void *surface, uint32_t width, uint32_t height) {
    CGSize size = CGSizeMake(width, height);
    static CGSize last;
    if (!CGSizeEqualToSize(last, size) || !gPicture.contents) {
        last = size;
        dispatch_async(dispatch_get_main_queue(), ^{ [gView fit:size]; });
    }
    // The decoder gives every picture a whole colour profile, which Core
    // Animation would examine anew each time. The same is in the few numbers
    // that stay with the picture.
    IOSurfaceRemoveValue(surface, kIOSurfaceColorSpace);
    [CATransaction begin];
    [CATransaction setDisableActions:YES];
    gPicture.contents = (__bridge id)(IOSurfaceRef)surface;
    [CATransaction commit];
}

// What the PC's pointer looks like: RGBA, not premultiplied. NULL while it is hidden.
// Any thread.
void sr_win_shape(const uint8_t *rgba, uint32_t width, uint32_t height, uint32_t hot_x,
                  uint32_t hot_y) {
    CGImageRef shape = NULL;
    if (rgba) {
        CFDataRef data = CFDataCreate(NULL, rgba, (CFIndex)width * height * 4);
        CGDataProviderRef provider = CGDataProviderCreateWithCFData(data);
        CGColorSpaceRef colors = CGColorSpaceCreateWithName(kCGColorSpaceSRGB);
        shape = CGImageCreate(width, height, 8, 32, (size_t)width * 4, colors,
                              kCGBitmapByteOrderDefault | (CGBitmapInfo)kCGImageAlphaLast,
                              provider, NULL, true, kCGRenderingIntentDefault);
        CGColorSpaceRelease(colors);
        CGDataProviderRelease(provider);
        CFRelease(data);
    }
    dispatch_async(dispatch_get_main_queue(), ^{
        CGImageRelease(gShape);
        gShape = shape;
        if (!shape) return;
        gPointer.size = CGSizeMake(width, height);
        gPointer.hot = CGPointMake(hot_x, hot_y);
    });
}

// Whether this Mac draws the PC's pointer, and if it is not at the Mac's mouse, where
// it is in the picture (0..1). `across` and `down` are the size of the PC's display. A
// new shape has to be known before. Any thread.
void sr_win_pointer(int apart, int elsewhere, double x, double y, uint32_t across,
                    uint32_t down) {
    dispatch_async(dispatch_get_main_queue(), ^{
        gPointer.apart = apart != 0;
        gPointer.elsewhere = elsewhere != 0;
        gPointer.at = CGPointMake(x, y);
        gPointer.display = CGSizeMake(across, down);
        [gView pointerChanged];
    });
}

// A message in the middle or, with `numbers`, the line in the corner. An empty
// text takes it away. Any thread.
void sr_win_text(int numbers, const char *utf8) {
    NSString *text = @(utf8);
    dispatch_async(dispatch_get_main_queue(), ^{
        SRView *view = gView;
        if (!view || (numbers && text.length && !sr_setting(@"numbers"))) return;
        [view setText:text of:numbers ? view.numbers : view.message];
    });
}

// Any thread.
void sr_win_quit(void) {
    dispatch_async(dispatch_get_main_queue(), ^{
        [gView.window close];
    });
}
