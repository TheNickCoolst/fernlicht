// The start window: a card for each PC, which says whether it answers and connects to it.
// It stays open for as long as somebody chooses, changes the list, or waits for a PC.

#import "shim.h"

enum { SR_QUIT = 0, SR_CONNECT = 1, SR_ADD = 2, SR_EDIT = 3, SR_REMOVE = 4 };

static const CGFloat WIDE = 620, HIGH = 480, EDGE = 24, HEAD = 122, FOOT = 60;
static const CGFloat CARD = 78, APART = 10;

static NSColor *sr_rgb(uint32_t hex, CGFloat alpha) {
    return [NSColor colorWithSRGBRed:(hex >> 16 & 255) / 255.0
                               green:(hex >> 8 & 255) / 255.0
                                blue:(hex & 255) / 255.0
                               alpha:alpha];
}

static NSColor *sr_white(CGFloat alpha) { return [NSColor colorWithSRGBRed:1 green:1 blue:1 alpha:alpha]; }

static NSDictionary *sr_ink(CGFloat size, NSFontWeight weight, NSColor *color, BOOL wraps) {
    NSMutableParagraphStyle *style = [NSMutableParagraphStyle new];
    style.lineBreakMode = wraps ? NSLineBreakByWordWrapping : NSLineBreakByTruncatingTail;
    return @{
        NSFontAttributeName : [NSFont systemFontOfSize:size weight:weight],
        NSForegroundColorAttributeName : color,
        NSParagraphStyleAttributeName : style,
    };
}

static void sr_centred(NSString *text, CGFloat y, NSRect bounds, NSDictionary *ink) {
    NSSize size = [text sizeWithAttributes:ink];
    [text drawAtPoint:NSMakePoint(NSMidX(bounds) - size.width / 2, y) withAttributes:ink];
}

// A symbol of the system in one colour, in the middle of `area`.
static void sr_symbol(NSString *name, CGFloat size, NSColor *color, NSRect area) {
    NSImageSymbolConfiguration *how =
        [NSImageSymbolConfiguration configurationWithPointSize:size weight:NSFontWeightMedium];
    how = [how configurationByApplyingConfiguration:
                   [NSImageSymbolConfiguration configurationWithHierarchicalColor:color]];
    NSImage *image = [[NSImage imageWithSystemSymbolName:name accessibilityDescription:nil]
        imageWithSymbolConfiguration:how];
    NSSize s = image.size;
    NSRect to = NSMakeRect(NSMidX(area) - s.width / 2, NSMidY(area) - s.height / 2, s.width, s.height);
    [image drawInRect:to fromRect:NSZeroRect operation:NSCompositingOperationSourceOver
             fraction:1 respectFlipped:YES hints:nil];
}

// MARK: Buttons

// Says on its own whether the mouse is over it.
@interface SRHover : NSButton
@property(nonatomic) BOOL over;
@end

@implementation SRHover
- (void)updateTrackingAreas {
    [super updateTrackingAreas];
    for (NSTrackingArea *a in self.trackingAreas) if (a.owner == self) [self removeTrackingArea:a];
    NSTrackingAreaOptions options = NSTrackingMouseEnteredAndExited | NSTrackingActiveInKeyWindow |
                                    NSTrackingInVisibleRect;
    [self addTrackingArea:[[NSTrackingArea alloc] initWithRect:NSZeroRect options:options
                                                         owner:self userInfo:nil]];
}
- (void)mouseEntered:(NSEvent *)e { self.over = YES; self.needsDisplay = YES; }
- (void)mouseExited:(NSEvent *)e { self.over = NO; self.needsDisplay = YES; }
// One click is enough, even if another app was in front.
- (BOOL)acceptsFirstMouse:(NSEvent *)e { return YES; }
- (NSRect)focusRingMaskBounds { return self.bounds; }
- (void)drawFocusRingMask {
    CGFloat r = NSHeight(self.bounds) / 2;
    [[NSBezierPath bezierPathWithRoundedRect:self.bounds xRadius:r yRadius:r] fill];
}
@end

// A round one: filled if it is what somebody most likely wants.
@interface SRPill : SRHover
@property(nonatomic) BOOL strong;
@end

@implementation SRPill
- (void)drawRect:(NSRect)dirty {
    CGFloat r = NSHeight(self.bounds) / 2;
    NSBezierPath *shape = [NSBezierPath bezierPathWithRoundedRect:self.bounds xRadius:r yRadius:r];
    if (self.strong) {
        uint32_t top = self.over ? 0x5C94FF : 0x4682FF, low = self.over ? 0x3769F2 : 0x2858E0;
        [[[NSGradient alloc] initWithStartingColor:sr_rgb(top, 1) endingColor:sr_rgb(low, 1)]
            drawInBezierPath:shape angle:self.isFlipped ? 90 : -90];
    } else {
        [sr_white(self.over ? 0.18 : 0.11) setFill];
        [shape fill];
    }
    if (self.isHighlighted) {
        [[NSColor colorWithWhite:0 alpha:0.25] setFill];
        [shape fill];
    }
    NSDictionary *ink = sr_ink(13, NSFontWeightSemibold, sr_white(self.isEnabled ? 1 : 0.4), NO);
    sr_centred(self.title, NSMidY(self.bounds) - [self.title sizeWithAttributes:ink].height / 2,
               self.bounds, ink);
}
@end

// Only a symbol, or a symbol and words.
@interface SRQuiet : SRHover
@property(nonatomic, copy) NSString *symbol;
@end

@implementation SRQuiet
- (void)drawRect:(NSRect)dirty {
    NSColor *color = sr_white(!self.isEnabled ? 0.25 : self.over || self.isHighlighted ? 1 : 0.7);
    CGFloat side = NSHeight(self.bounds);
    if (self.over && !self.title.length) {
        [sr_white(0.12) setFill];
        [[NSBezierPath bezierPathWithOvalInRect:self.bounds] fill];
    }
    sr_symbol(self.symbol, 14, color, NSMakeRect(0, 0, side, side));
    if (!self.title.length) return;
    NSDictionary *ink = sr_ink(13, NSFontWeightMedium, color, NO);
    CGFloat y = NSMidY(self.bounds) - [self.title sizeWithAttributes:ink].height / 2;
    [self.title drawAtPoint:NSMakePoint(side, y) withAttributes:ink];
}
@end

// MARK: A PC

@class SRPicker;

@interface SRCard : NSView
@property(nonatomic, copy) NSString *name, *address, *status;
@property(nonatomic) BOOL chosen, over, busy;
@property(nonatomic, strong) SRPill *go;
@property(nonatomic, strong) SRQuiet *more;
@property(nonatomic, strong) NSProgressIndicator *wheel;
@property(nonatomic, weak) SRPicker *picker;
@end

@interface SRPicker : NSView <NSWindowDelegate>
@property(nonatomic, strong) NSWindow *window_;
@property(nonatomic, strong) NSScrollView *scroll;
@property(nonatomic, strong) SRQuiet *add;
@property(nonatomic, strong) SRPill *addFirst;
@property(nonatomic, strong) NSMutableArray<SRCard *> *cards;
@property(nonatomic, copy) NSString *message;
@property(nonatomic) int action;
@property(nonatomic) BOOL searched, busy;
// It takes longer, and the message says why.
@property(nonatomic) BOOL patient;
@property(nonatomic) uint64_t waits;
- (void)choose:(SRCard *)card;
- (void)finish:(int)action;
- (NSMenu *)menuFor:(SRCard *)card;
@end

@implementation SRCard
- (instancetype)initWithName:(NSString *)name address:(NSString *)address picker:(SRPicker *)picker {
    self = [super initWithFrame:NSMakeRect(0, 0, WIDE - 2 * EDGE, CARD)];
    self.name = name;
    self.address = address;
    self.picker = picker;
    self.go = [[SRPill alloc] initWithFrame:NSMakeRect(NSWidth(self.bounds) - 166, 21, 116, 36)];
    self.go.target = self;
    self.go.action = @selector(press:);
    self.more = [[SRQuiet alloc] initWithFrame:NSMakeRect(NSWidth(self.bounds) - 42, 24, 30, 30)];
    self.more.title = @"";
    self.more.symbol = @"ellipsis";
    self.more.target = self;
    self.more.action = @selector(open:);
    self.more.accessibilityLabel = [NSString stringWithFormat:@"Mehr zu %@", name];
    self.more.toolTip = @"Bearbeiten oder entfernen";
    self.wheel = [[NSProgressIndicator alloc] initWithFrame:NSMakeRect(75, 44, 14, 14)];
    self.wheel.style = NSProgressIndicatorStyleSpinning;
    self.wheel.controlSize = NSControlSizeMini;
    self.wheel.displayedWhenStopped = NO;
    for (NSView *v in @[ self.go, self.more, self.wheel ]) [self addSubview:v];
    self.accessibilityElement = YES;
    self.accessibilityRole = NSAccessibilityGroupRole;
    return self;
}

- (BOOL)isFlipped { return YES; }
- (BOOL)acceptsFirstMouse:(NSEvent *)e { return YES; }
- (BOOL)mouseDownCanMoveWindow { return NO; }
- (BOOL)online { return [self.status isEqualToString:@"online"]; }
- (BOOL)fresh { return [self.status isEqualToString:@"neu gefunden"]; }
- (BOOL)searching { return [self.status hasPrefix:@"suche"]; }
// Another device is connected to it.
- (BOOL)taken { return [self.status isEqualToString:@"besetzt"]; }
// It is on, but the host there does not answer.
- (BOOL)mute { return [self.status isEqualToString:@"antwortet nicht"]; }

- (NSString *)said {
    if (self.busy) return self.picker.patient ? @"Wartet auf den PC …" : @"Verbinde …";
    if (self.online) return @"Bereit";
    if (self.taken) return @"Anderes Gerät verbunden";
    if (self.fresh) return @"Neu im Netzwerk";
    if (self.mute) return @"An, aber antwortet nicht";
    return self.searching ? @"Suche …" : @"Nicht erreichbar";
}

- (NSColor *)light {
    if (self.online) return sr_rgb(0x3BDB84, 1);
    if (self.taken) return sr_rgb(0xB79CFF, 1);
    if (self.fresh) return sr_rgb(0x7FB2FF, 1);
    return self.mute ? sr_rgb(0xF2A65A, 1) : sr_white(0.38);
}

// How it is now. `resting` while another one is connected to.
- (void)refreshResting:(BOOL)resting {
    self.go.title = self.busy ? @"Abbrechen" : self.taken ? @"Übernehmen"
                                             : self.fresh ? @"Verbinden …" : @"Verbinden";
    self.go.strong = !self.busy && (self.online || self.fresh || self.taken);
    self.go.enabled = self.more.enabled = !resting;
    self.more.hidden = self.busy;
    self.alphaValue = resting ? 0.45 : 1;
    NSString *what = self.taken ? @"%@ übernehmen" : @"Mit %@ verbinden";
    self.go.accessibilityLabel = self.busy ? @"Abbrechen" : [NSString stringWithFormat:what, self.name];
    self.accessibilityLabel = [NSString stringWithFormat:@"%@, %@", self.name, self.said];
    if (self.busy || self.searching) [self.wheel startAnimation:nil];
    else [self.wheel stopAnimation:nil];
    self.go.needsDisplay = self.needsDisplay = YES;
}

- (void)updateTrackingAreas {
    [super updateTrackingAreas];
    for (NSTrackingArea *a in self.trackingAreas) if (a.owner == self) [self removeTrackingArea:a];
    NSTrackingAreaOptions options = NSTrackingMouseEnteredAndExited | NSTrackingActiveInKeyWindow |
                                    NSTrackingInVisibleRect;
    [self addTrackingArea:[[NSTrackingArea alloc] initWithRect:NSZeroRect options:options
                                                         owner:self userInfo:nil]];
}
- (void)mouseEntered:(NSEvent *)e { self.over = YES; self.needsDisplay = YES; }
- (void)mouseExited:(NSEvent *)e { self.over = NO; self.needsDisplay = YES; }

- (void)mouseDown:(NSEvent *)e {
    if (self.picker.busy) return;
    [self.picker choose:self];
    if (e.clickCount == 2) [self.picker finish:SR_CONNECT];
}

- (void)press:(id)sender {
    [self.picker choose:self];
    [self.picker finish:self.busy ? SR_QUIT : SR_CONNECT];
}

- (void)open:(NSView *)button {
    [self.picker choose:self];
    [[self.picker menuFor:self] popUpMenuPositioningItem:nil atLocation:NSMakePoint(0, 34) inView:button];
}

- (NSMenu *)menuForEvent:(NSEvent *)e {
    if (self.picker.busy) return nil;
    [self.picker choose:self];
    return [self.picker menuFor:self];
}

- (void)drawRect:(NSRect)dirty {
    NSRect box = NSInsetRect(self.bounds, 1, 1);
    NSBezierPath *shape = [NSBezierPath bezierPathWithRoundedRect:box xRadius:16 yRadius:16];
    [sr_white(self.over ? 0.115 : 0.075) setFill];
    [shape fill];
    shape.lineWidth = self.chosen ? 1.5 : 1;
    [(self.chosen ? sr_rgb(0x7FB2FF, 0.9) : sr_white(0.09)) setStroke];
    [shape stroke];

    BOOL there = self.online || self.fresh || self.taken || self.busy;
    NSRect tile = NSMakeRect(15, 15, 48, 48);
    shape = [NSBezierPath bezierPathWithRoundedRect:tile xRadius:13 yRadius:13];
    NSColor *top = there ? sr_rgb(0x4E86FF, 1) : sr_white(0.14), *low = there ? sr_rgb(0x2443B8, 1) : sr_white(0.08);
    [[[NSGradient alloc] initWithStartingColor:top endingColor:low] drawInBezierPath:shape angle:90];
    sr_symbol(@"desktopcomputer", 21, sr_white(there ? 1 : 0.6), tile);

    CGFloat room = NSMinX(self.go.frame) - 76 - 14;
    [self.name drawInRect:NSMakeRect(76, 18, room, 21)
           withAttributes:sr_ink(15.5, NSFontWeightSemibold, sr_white(there ? 1 : 0.85), NO)];
    if (!self.busy && !self.searching) {
        [self.light setFill];
        [[NSBezierPath bezierPathWithOvalInRect:NSMakeRect(77, 47, 8, 8)] fill];
    }
    // The usual port is of no interest to anybody.
    NSString *address = [self.address hasSuffix:@":47989"]
                            ? [self.address substringToIndex:self.address.length - 6]
                            : self.address;
    NSString *said = [NSString stringWithFormat:@"%@  ·  %@", self.said, address];
    [said drawInRect:NSMakeRect(92, 42, room - 16, 18)
        withAttributes:sr_ink(12.5, NSFontWeightRegular, sr_white(0.68), NO)];
}
@end

// MARK: The window

// The night behind it all, with the lamp's light, what the app is called and what it has to
// say. When there is no PC, how to get one.
@interface SRSky : NSView
@property(nonatomic, weak) SRPicker *picker;
@end

@implementation SRSky
- (BOOL)isFlipped { return YES; }
- (BOOL)mouseDownCanMoveWindow { return YES; }

// Everybody was asked, and nobody answers.
- (BOOL)silent {
    for (SRCard *card in self.picker.cards) {
        if (card.busy || card.online || card.fresh || card.taken || card.searching) return NO;
    }
    return self.picker.cards.count > 0;
}

// What may be the matter with those who do not answer.
- (NSString *)hint {
    for (SRCard *card in self.picker.cards) {
        if (card.mute) return @"Ist noch ein anderes Gerät mit ihm verbunden? Es geht immer nur eines.";
    }
    return @"Ist der PC an, im selben Netzwerk, und läuft dort der Fernlicht-Host?";
}

- (NSString *)subtitle {
    NSUInteger there = 0, taken = 0, searching = !self.picker.searched;
    for (SRCard *card in self.picker.cards) {
        if (card.busy) {
            NSString *what = self.picker.patient ? @"Warte auf %@ …" : @"Verbinde mit %@ …";
            return [NSString stringWithFormat:what, card.name];
        }
        there += card.online || card.fresh;
        taken += card.taken;
        searching += card.searching;
    }
    if (there == 1) return @"Dein PC ist bereit.";
    if (there) return [NSString stringWithFormat:@"%lu PCs sind bereit.", (unsigned long)there];
    if (taken) return @"Mach hier weiter, wo du aufgehört hast.";
    if (self.silent) return @"Gerade antwortet kein PC.";
    return searching ? @"Suche im Netzwerk …" : @"Noch kein PC gefunden.";
}

+ (CGFloat)heightOf:(NSString *)message {
    if (!message.length) return 0;
    NSSize room = NSMakeSize(WIDE - 2 * EDGE - 58, 200);
    NSRect r = [message boundingRectWithSize:room
                                     options:NSStringDrawingUsesLineFragmentOrigin
                                  attributes:sr_ink(13, NSFontWeightRegular, sr_white(1), YES)];
    return ceil(NSHeight(r)) + 24;
}

- (void)drawRect:(NSRect)dirty {
    NSRect all = self.bounds;
    [[[NSGradient alloc] initWithStartingColor:sr_rgb(0x1C2F78, 1) endingColor:sr_rgb(0x0A1029, 1)]
        drawInRect:all angle:90];
    // The lamp shines to the right.
    NSRect icon = NSMakeRect(EDGE - 2, 42, 64, 64);
    NSPoint lamp = NSMakePoint(NSMidX(icon), NSMidY(icon));
    [NSGraphicsContext saveGraphicsState];
    for (int i = 0; i < 3; i++) {
        CGFloat wide = 34 + 38 * i;
        NSBezierPath *beam = [NSBezierPath new];
        [beam moveToPoint:NSMakePoint(lamp.x, lamp.y - 18)];
        [beam lineToPoint:NSMakePoint(WIDE, lamp.y - 18 - wide)];
        [beam lineToPoint:NSMakePoint(WIDE, lamp.y + 18 + wide)];
        [beam lineToPoint:NSMakePoint(lamp.x, lamp.y + 18)];
        [beam closePath];
        [[[NSGradient alloc] initWithStartingColor:sr_rgb(0x8DBBFF, 0.13) endingColor:sr_rgb(0x8DBBFF, 0)]
            drawInBezierPath:beam angle:0];
    }
    [NSGraphicsContext restoreGraphicsState];
    [NSApp.applicationIconImage drawInRect:icon fromRect:NSZeroRect
                                 operation:NSCompositingOperationSourceOver fraction:1
                            respectFlipped:YES hints:nil];
    [@"Fernlicht" drawAtPoint:NSMakePoint(NSMaxX(icon) + 14, 47)
               withAttributes:sr_ink(24, NSFontWeightBold, sr_white(1), NO)];
    [self.subtitle drawAtPoint:NSMakePoint(NSMaxX(icon) + 15, 78)
                withAttributes:sr_ink(13.5, NSFontWeightRegular, sr_white(0.75), NO)];

    NSString *message = self.picker.message;
    CGFloat high = [SRSky heightOf:message];
    if (high > 0) {
        NSRect box = NSMakeRect(EDGE + 0.5, HEAD + 0.5, WIDE - 2 * EDGE - 1, high - 1);
        NSBezierPath *shape = [NSBezierPath bezierPathWithRoundedRect:box xRadius:12 yRadius:12];
        [sr_rgb(0xFF9A5A, 0.16) setFill];
        [shape fill];
        [sr_rgb(0xFFB37D, 0.45) setStroke];
        [shape stroke];
        sr_symbol(@"exclamationmark.triangle.fill", 15, sr_rgb(0xFFB37D, 1),
                  NSMakeRect(EDGE + 10, HEAD, 28, high));
        [message drawWithRect:NSMakeRect(EDGE + 44, HEAD + 12, WIDE - 2 * EDGE - 58, high - 24)
                      options:NSStringDrawingUsesLineFragmentOrigin
                   attributes:sr_ink(13, NSFontWeightRegular, sr_white(0.95), YES)
                      context:nil];
    }

    if (!self.picker.cards.count) {
        CGFloat y = 196 + high / 2;
        sr_symbol(@"desktopcomputer", 44, sr_white(0.4), NSMakeRect(0, y - 40, WIDE, 60));
        sr_centred(@"Starte auf deinem Windows-PC den Fernlicht-Host.", y + 38, all,
                   sr_ink(14.5, NSFontWeightSemibold, sr_white(0.95), NO));
        sr_centred(@"Er erscheint dann hier von selbst.", y + 60, all,
                   sr_ink(13, NSFontWeightRegular, sr_white(0.68), NO));
    }
    CGFloat y = NSMinY(self.picker.scroll.frame) + self.picker.cards.count * (CARD + APART);
    if (self.silent && y < HIGH - FOOT - 40) {
        sr_centred(self.hint, y + 14, all, sr_ink(13, NSFontWeightRegular, sr_white(0.68), NO));
    }
    NSString *version = [NSBundle.mainBundle objectForInfoDictionaryKey:@"CFBundleShortVersionString"];
    if (version) {
        NSDictionary *ink = sr_ink(12, NSFontWeightRegular, sr_white(0.45), NO);
        version = [@"Version " stringByAppendingString:version];
        [version drawAtPoint:NSMakePoint(WIDE - EDGE - [version sizeWithAttributes:ink].width, HIGH - 37)
              withAttributes:ink];
    }
}
@end

static SRPicker *gPicker;

@implementation SRPicker
- (instancetype)init {
    self = [super initWithFrame:NSMakeRect(0, 0, WIDE, 10)];
    self.cards = [NSMutableArray array];
    self.window_ = [[NSWindow alloc]
        initWithContentRect:NSMakeRect(0, 0, WIDE, HIGH)
                  styleMask:NSWindowStyleMaskTitled | NSWindowStyleMaskClosable |
                            NSWindowStyleMaskMiniaturizable | NSWindowStyleMaskFullSizeContentView
                    backing:NSBackingStoreBuffered
                      defer:NO];
    NSWindow *window = self.window_;
    window.releasedWhenClosed = NO;
    window.title = @"Fernlicht";
    window.titleVisibility = NSWindowTitleHidden;
    window.titlebarAppearsTransparent = YES;
    window.movableByWindowBackground = YES;
    window.appearance = [NSAppearance appearanceNamed:NSAppearanceNameDarkAqua];
    window.backgroundColor = sr_rgb(0x0A1029, 1);
    window.delegate = self;
    SRSky *sky = [[SRSky alloc] initWithFrame:NSMakeRect(0, 0, WIDE, HIGH)];
    sky.picker = self;
    window.contentView = sky;

    self.scroll = [[NSScrollView alloc] initWithFrame:NSZeroRect];
    self.scroll.drawsBackground = NO;
    self.scroll.hasVerticalScroller = YES;
    self.scroll.scrollerStyle = NSScrollerStyleOverlay;
    self.scroll.automaticallyAdjustsContentInsets = NO;
    self.scroll.documentView = self;
    [sky addSubview:self.scroll];

    self.add = [[SRQuiet alloc] initWithFrame:NSMakeRect(EDGE - 6, HIGH - 44, 210, 30)];
    self.add.symbol = @"plus.circle.fill";
    self.add.title = @"PC von Hand hinzufügen …";
    self.addFirst = [[SRPill alloc] initWithFrame:NSMakeRect(WIDE / 2 - 95, 0, 190, 36)];
    self.addFirst.title = @"Von Hand hinzufügen …";
    for (NSButton *b in @[ self.add, self.addFirst ]) {
        b.target = self;
        b.action = @selector(press:);
        b.tag = SR_ADD;
        [sky addSubview:b];
    }
    return self;
}

- (BOOL)isFlipped { return YES; }
- (BOOL)acceptsFirstResponder { return YES; }
- (BOOL)mouseDownCanMoveWindow { return YES; }

- (SRCard *)chosen {
    for (SRCard *card in self.cards) if (card.chosen) return card;
    return nil;
}

- (NSString *)selection {
    SRCard *card = self.chosen;
    return card ? [NSString stringWithFormat:@"%@\t%@", card.name, card.address] : nil;
}

- (void)choose:(SRCard *)chosen {
    for (SRCard *card in self.cards) {
        if (card.chosen == (card == chosen)) continue;
        card.chosen = card == chosen;
        card.needsDisplay = YES;
    }
    if (chosen) [self scrollRectToVisible:NSInsetRect(chosen.frame, 0, -APART)];
}

// Everything in its place, and what it says up to date.
- (void)arrange {
    CGFloat top = HEAD + [SRSky heightOf:self.message];
    if (top > HEAD) top += 12;
    self.scroll.frame = NSMakeRect(EDGE, top, WIDE - 2 * EDGE, HIGH - FOOT - top);
    CGFloat high = self.cards.count * (CARD + APART);
    [self setFrameSize:NSMakeSize(WIDE - 2 * EDGE, MAX(high, NSHeight(self.scroll.frame)))];
    [self.cards enumerateObjectsUsingBlock:^(SRCard *card, NSUInteger i, BOOL *stop) {
        [card setFrameOrigin:NSMakePoint(0, i * (CARD + APART))];
        [card refreshResting:self.busy && !card.busy];
    }];
    BOOL none = !self.cards.count;
    self.scroll.hidden = none;
    self.add.hidden = none;
    self.addFirst.hidden = !none;
    [self.addFirst setFrameOrigin:NSMakePoint(WIDE / 2 - 95, 292 + [SRSky heightOf:self.message] / 2)];
    self.add.enabled = !self.busy;
    self.window_.contentView.needsDisplay = YES;
}

// A PC on each line: name, address and status. The same one stays chosen.
- (void)setText:(NSString *)text {
    if (self.busy) return;
    NSMutableArray<SRCard *> *cards = [NSMutableArray array];
    for (NSString *line in [text componentsSeparatedByString:@"\n"]) {
        NSArray<NSString *> *parts = [line componentsSeparatedByString:@"\t"];
        if (parts.count != 3) continue;
        SRCard *card;
        for (SRCard *old in self.cards) {
            BOOL same = [old.name isEqualToString:parts[0]] && [old.address isEqualToString:parts[1]];
            if (same && ![cards containsObject:old]) card = old;
        }
        if (!card) card = [[SRCard alloc] initWithName:parts[0] address:parts[1] picker:self];
        card.status = parts[2];
        [cards addObject:card];
    }
    SRCard *chosen = self.chosen;
    if (![cards containsObject:chosen]) chosen = nil;
    // Until somebody has chosen, it is the first one that answers.
    for (SRCard *card in cards) if (!chosen && (card.online || card.fresh)) chosen = card;
    for (SRCard *card in cards) if (!chosen && card.taken) chosen = card;
    for (SRCard *old in self.cards) if (![cards containsObject:old]) [old removeFromSuperview];
    for (SRCard *card in cards) if (!card.superview) [self addSubview:card];
    self.cards = cards;
    [self choose:chosen ?: cards.firstObject];
    [self arrange];
}

- (NSMenu *)menuFor:(SRCard *)card {
    NSMenu *menu = [NSMenu new];
    NSMenuItem *(^item)(NSString *, int) = ^(NSString *title, int tag) {
        NSMenuItem *i = [menu addItemWithTitle:title action:@selector(press:) keyEquivalent:@""];
        i.target = self;
        i.tag = tag;
        return i;
    };
    item(card.taken ? @"Übernehmen" : @"Verbinden", SR_CONNECT);
    item(@"Bearbeiten …", SR_EDIT);
    if (!card.fresh) {
        [menu addItem:NSMenuItem.separatorItem];
        item(@"Entfernen …", SR_REMOVE);
    }
    return menu;
}

- (void)press:(id)sender { [self finish:(int)[sender tag]]; }

- (void)finish:(int)action {
    self.action = action;
    sr_stop_app();
}

- (void)keyDown:(NSEvent *)e {
    unichar key = e.charactersIgnoringModifiers.length ? [e.charactersIgnoringModifiers characterAtIndex:0] : 0;
    if (self.busy) {
        if (key == 27) [self finish:SR_QUIT];
        return;
    }
    NSUInteger at = [self.cards indexOfObject:self.chosen];
    if (key == NSDownArrowFunctionKey || key == NSUpArrowFunctionKey) {
        if (at == NSNotFound) return;
        at = key == NSDownArrowFunctionKey ? MIN(at + 1, self.cards.count - 1) : at ? at - 1 : 0;
        [self choose:self.cards[at]];
    } else if ((key == '\r' || key == 3) && at != NSNotFound) {
        [self finish:SR_CONNECT];
    } else if (key == NSDeleteCharacter && at != NSNotFound && !self.chosen.fresh) {
        [self finish:SR_REMOVE];
    } else {
        [super keyDown:e];
    }
}

- (BOOL)windowShouldClose:(NSWindow *)w {
    // While it waits for a PC, SR_QUIT only means to give up on that one.
    self.waits = 0;
    [self finish:SR_QUIT];
    return YES;
}

- (void)show {
    if (!self.window_.isVisible) {
        if (![self.window_ setFrameUsingName:@"Startfenster"]) [self.window_ center];
        self.window_.frameAutosaveName = @"Startfenster";
        [self.window_ makeKeyAndOrderFront:nil];
        [NSApp activateIgnoringOtherApps:YES];
    }
    [self.window_ makeFirstResponder:self];
}
@end

// Any thread. Does nothing when nobody is choosing.
void sr_picker_update(const char *rows) {
    NSString *text = @(rows);
    dispatch_async(dispatch_get_main_queue(), ^{
        gPicker.searched = YES;
        [gPicker setText:text];
    });
}

// Show the PCs until the user picks an action, and what went wrong, if it is not empty.
// `selected` receives "name<TAB>address" of the chosen one. The window stays. Main thread.
int sr_pick_host(const char *message, const char *rows, char *selected, size_t cap) {
    @autoreleasepool {
        sr_app_setup();
        if (!gPicker) gPicker = [SRPicker new];
        SRPicker *picker = gPicker;
        picker.message = @(message);
        [picker setText:@(rows)];
        [picker show];
        // Not modal: a modal window is missing from Mission Control, cannot be
        // minimised and blocks Cmd+Q.
        [NSApp run];
        strlcpy(selected, (picker.selection ?: @"").UTF8String, cap);
        return picker.action;
    }
}

// The chosen PC is being connected to. Returns 1 as soon as sr_picker_ready is called with
// the same number, 0 if the user gives up, and -1 if the window was closed. Main thread.
int sr_picker_wait(uint64_t number) {
    @autoreleasepool {
        SRPicker *picker = gPicker;
        picker.message = @"";
        picker.waits = number;
        picker.busy = picker.chosen.busy = YES;
        [picker arrange];
        [NSApp run];
        BOOL closed = !picker.waits;
        picker.busy = picker.patient = picker.chosen.busy = NO;
        picker.message = @"";
        picker.waits = 0;
        [picker arrange];
        return closed ? -1 : picker.action == SR_CONNECT;
    }
}

// Why the wait with this number takes so long. Any thread.
void sr_picker_say(uint64_t number, const char *message) {
    NSString *text = @(message);
    dispatch_async(dispatch_get_main_queue(), ^{
        if (!gPicker.busy || gPicker.waits != number) return;
        gPicker.patient = YES;
        gPicker.message = text;
        [gPicker arrange];
    });
}

// Any thread.
void sr_picker_ready(uint64_t number) {
    dispatch_async(dispatch_get_main_queue(), ^{
        if (gPicker.busy && gPicker.waits == number) [gPicker finish:SR_CONNECT];
    });
}

// Nobody has to choose any more. Main thread.
void sr_picker_close(void) {
    @autoreleasepool {
        gPicker.window_.delegate = nil;
        [gPicker.window_ orderOut:nil];
        gPicker = nil;
    }
}

// MARK: Questions

// On top of the start window, or alone.
static NSModalResponse sr_ask(NSAlert *alert) {
    NSWindow *window = gPicker.window_;
    sr_list_window(alert.window);
    if (!window.isVisible) {
        [NSApp activateIgnoringOtherApps:YES];
        return [alert runModal];
    }
    [alert beginSheetModalForWindow:window
                  completionHandler:^(NSModalResponse answer) { [NSApp stopModalWithCode:answer]; }];
    return [NSApp runModalForWindow:alert.window];
}

static NSTextField *sr_field(NSTextField *field, const char *value, NSString *hint, NSString *title, CGFloat y,
                             NSView *box) {
    NSTextField *label = [NSTextField labelWithString:title];
    label.frame = NSMakeRect(0, y + 3, 84, 18);
    label.alignment = NSTextAlignmentRight;
    label.textColor = NSColor.secondaryLabelColor;
    [box addSubview:label];
    field.frame = NSMakeRect(92, y, 248, 24);
    field.placeholderString = hint;
    field.stringValue = @(value);
    field.accessibilityLabel = title;
    [box addSubview:field];
    return field;
}

static void sr_copy(char *out, size_t cap, NSString *s) {
    NSString *trimmed = [s stringByTrimmingCharactersInSet:
                               [NSCharacterSet characterSetWithCharactersInString:@" \r\n"]];
    strlcpy(out, trimmed.UTF8String, cap);
}

// Name, address and key of one host. Returns 1 for OK, 0 for cancel.
int sr_host_form(const char *message, char *name, size_t name_cap, char *address,
                 size_t address_cap, char *key, size_t key_cap) {
    @autoreleasepool {
        sr_app_setup();
        NSAlert *alert = [NSAlert new];
        alert.messageText = @(message);
        alert.informativeText = @"Adresse und Schlüssel stehen auf dem PC im Fenster des Fernlicht-Hosts.";
        [alert addButtonWithTitle:@"OK"];
        [alert addButtonWithTitle:@"Abbrechen"];
        NSView *box = [[NSView alloc] initWithFrame:NSMakeRect(0, 0, 340, 96)];
        NSTextField *host = sr_field([NSTextField new], address, @"z. B. 192.168.1.20", @"Adresse", 68, box);
        NSTextField *secret = sr_field([NSSecureTextField new], key, @"", @"Schlüssel", 36, box);
        NSTextField *label = sr_field([NSTextField new], name, @"wie du willst", @"Name", 4, box);
        host.nextKeyView = secret;
        secret.nextKeyView = label;
        label.nextKeyView = host;
        alert.accessoryView = box;
        alert.window.initialFirstResponder = strlen(address) ? secret : host;
        if (sr_ask(alert) != NSAlertFirstButtonReturn) return 0;
        sr_copy(name, name_cap, label.stringValue);
        sr_copy(address, address_cap, host.stringValue);
        sr_copy(key, key_cap, secret.stringValue);
        return 1;
    }
}

int sr_confirm(const char *question, const char *yes, int grave) {
    @autoreleasepool {
        sr_app_setup();
        NSAlert *alert = [NSAlert new];
        alert.messageText = @(question);
        [alert addButtonWithTitle:@(yes)].hasDestructiveAction = grave != 0;
        [alert addButtonWithTitle:@"Abbrechen"];
        return sr_ask(alert) == NSAlertFirstButtonReturn;
    }
}
