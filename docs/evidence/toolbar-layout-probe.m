#import <AppKit/AppKit.h>

@interface ProbeWindow : NSWindow
@end
@implementation ProbeWindow
- (NSRect)constrainFrameRect:(NSRect)frameRect toScreen:(NSScreen *)screen { return frameRect; }
@end

@interface ProbeDelegate : NSObject <NSToolbarDelegate>
@end
@implementation ProbeDelegate
- (NSArray *)toolbarAllowedItemIdentifiers:(NSToolbar *)toolbar { return @[@"probe", NSToolbarFlexibleSpaceItemIdentifier]; }
- (NSArray *)toolbarDefaultItemIdentifiers:(NSToolbar *)toolbar { return @[@"probe"]; }
- (NSToolbarItem *)toolbar:(NSToolbar *)toolbar itemForItemIdentifier:(NSToolbarItemIdentifier)identifier willBeInsertedIntoToolbar:(BOOL)flag {
    NSToolbarItem *item = [[NSToolbarItem alloc] initWithItemIdentifier:identifier];
    item.label = @"Probe Item";
    item.image = [NSImage imageWithSystemSymbolName:@"folder" accessibilityDescription:@"Probe"];
    return item;
}
@end

static NSArray *ProbeRect(NSRect r) { return @[@(r.origin.x), @(r.origin.y), @(r.size.width), @(r.size.height)]; }
static NSDictionary *Snapshot(NSWindow *w, NSString *step) {
    [w.contentView layoutSubtreeIfNeeded];
    NSButton *close = [w standardWindowButton:NSWindowCloseButton];
    return @{@"step":step, @"frame":ProbeRect(w.frame), @"contentRectForFrame":ProbeRect([w contentRectForFrameRect:w.frame]),
        @"contentViewBounds":ProbeRect(w.contentView.bounds), @"contentLayoutRect":ProbeRect(w.contentLayoutRect),
        @"toolbarPresent":@(w.toolbar != nil), @"toolbarVisible":@(w.toolbar.isVisible), @"styleMask":@(w.styleMask),
        @"closeButtonPresent":@(close != nil), @"closeButtonHidden":@(close.hidden), @"closeButtonFrame":ProbeRect(close.frame),
        @"windowVisible":@(w.visible), @"key":@(w.keyWindow)};
}

int main(void) { @autoreleasepool {
    [NSApplication sharedApplication];
    [NSApp setActivationPolicy:NSApplicationActivationPolicyProhibited];
    ProbeDelegate *delegate = [ProbeDelegate new];
    NSMutableArray *cases = [NSMutableArray new];
    NSArray *names = @[@"automatic", @"expanded", @"preference", @"unified", @"unifiedCompact"];
    for (NSInteger s=0; s<=4; s++) for (NSInteger full=0; full<=1; full++) {
        NSWindowStyleMask mask = NSWindowStyleMaskTitled | NSWindowStyleMaskClosable | NSWindowStyleMaskMiniaturizable | NSWindowStyleMaskResizable;
        if (full) mask |= NSWindowStyleMaskFullSizeContentView;
        NSWindow *w = [[ProbeWindow alloc] initWithContentRect:NSMakeRect(-20000,-20000,640,480) styleMask:mask backing:NSBackingStoreBuffered defer:NO];
        w.releasedWhenClosed = NO;
        w.ignoresMouseEvents = YES;
        w.title = @"Own hidden toolbar geometry probe";
        w.toolbarStyle = (NSWindowToolbarStyle)s;
        NSToolbar *t = [[NSToolbar alloc] initWithIdentifier:[NSString stringWithFormat:@"org.i3osx.ephemeral-toolbar.%@", NSUUID.UUID.UUIDString]];
        t.autosavesConfiguration = NO;
        t.allowsUserCustomization = NO;
        t.displayMode = NSToolbarDisplayModeIconAndLabel;
        t.delegate = delegate;
        w.toolbar = t;
        t.visible = YES;
        [w setFrameOrigin:NSMakePoint(-20000,-20000)];
        NSMutableArray *samples = [NSMutableArray arrayWithObject:Snapshot(w,@"toolbar-visible")];
        NSRect initialFrame = w.frame;
        NSSize initialContentBounds = w.contentView.bounds.size;
        t.visible = NO;
        [samples addObject:Snapshot(w,@"toolbar-hidden")];
        [NSRunLoop.currentRunLoop runUntilDate:[NSDate dateWithTimeIntervalSinceNow:0.1]];
        [samples addObject:Snapshot(w,@"toolbar-hidden-after-runloop")];
        t.visible = YES;
        [w setFrame:initialFrame display:NO];
        [samples addObject:Snapshot(w,@"toolbar-restored-frame-fixed")];
        w.toolbar = nil;
        [samples addObject:Snapshot(w,@"toolbar-nil")];
        w.toolbar = t;
        t.visible = YES;
        [w setFrame:initialFrame display:NO];
        t.visible = NO;
        [w setContentSize:initialContentBounds];
        [samples addObject:Snapshot(w,@"toolbar-hidden-explicit-content-size-preserved")];
        w.toolbar = t;
        t.visible = YES;
        [w setFrame:initialFrame display:NO];
        w.styleMask &= ~NSWindowStyleMaskTitled;
        [samples addObject:Snapshot(w,@"titled-style-removed")];
        w.styleMask = mask;
        w.toolbar = t;
        t.visible = YES;
        [w setFrame:initialFrame display:NO];
        w.titleVisibility = NSWindowTitleHidden;
        w.titlebarAppearsTransparent = YES;
        [samples addObject:Snapshot(w,@"title-hidden-transparent-toolbar-visible")];
        for (NSWindowButton kind=NSWindowCloseButton; kind<=NSWindowZoomButton; kind++) [w standardWindowButton:kind].hidden = YES;
        [samples addObject:Snapshot(w,@"traffic-lights-hidden-toolbar-visible")];
        t.visible = NO;
        [samples addObject:Snapshot(w,@"title-transparent-buttons-hidden-toolbar-hidden")];
        [cases addObject:@{@"toolbarStyle":names[s], @"fullSizeContentView":@(full), @"samples":samples}];
        [w close];
    }
    NSMutableArray *variants = [NSMutableArray new];
    for (NSString *variant in @[@"plain",@"transparent",@"titleHidden",@"buttonsHidden",@"all"]) {
        NSWindow *w = [[ProbeWindow alloc] initWithContentRect:NSMakeRect(-20000,-20000,640,480) styleMask:(NSWindowStyleMaskTitled|NSWindowStyleMaskClosable|NSWindowStyleMaskMiniaturizable|NSWindowStyleMaskResizable) backing:NSBackingStoreBuffered defer:NO];
        w.releasedWhenClosed = NO;
        w.ignoresMouseEvents = YES;
        w.title = @"Own hidden toolbar variant probe";
        w.toolbarStyle = NSWindowToolbarStyleExpanded;
        NSToolbar *t = [[NSToolbar alloc] initWithIdentifier:[NSString stringWithFormat:@"org.i3osx.ephemeral-toolbar.%@", NSUUID.UUID.UUIDString]];
        t.autosavesConfiguration = NO;
        t.allowsUserCustomization = NO;
        t.displayMode = NSToolbarDisplayModeIconAndLabel;
        t.delegate = delegate;
        w.toolbar = t;
        t.visible = YES;
        [w setFrameOrigin:NSMakePoint(-20000,-20000)];
        if ([variant isEqual:@"transparent"] || [variant isEqual:@"all"]) w.titlebarAppearsTransparent = YES;
        if ([variant isEqual:@"titleHidden"] || [variant isEqual:@"all"]) w.titleVisibility = NSWindowTitleHidden;
        if ([variant isEqual:@"buttonsHidden"] || [variant isEqual:@"all"]) for (NSWindowButton kind=NSWindowCloseButton;kind<=NSWindowZoomButton;kind++) [w standardWindowButton:kind].hidden = YES;
        NSDictionary *before = Snapshot(w,@"before-hide");
        t.visible = NO;
        NSDictionary *after = Snapshot(w,@"after-hide");
        [NSRunLoop.currentRunLoop runUntilDate:[NSDate dateWithTimeIntervalSinceNow:0.1]];
        [variants addObject:@{@"variant":variant, @"samples":@[before,after,Snapshot(w,@"after-hide-runloop")]}];
        [w close];
    }
    NSDictionary *out = @{@"method":@"Only own never-ordered offscreen NSWindows; prohibited activation; no preference writes; toolbar icon+label; 640x480 initial content rect. Geometry is AppKit model layout, not visible animation timing. ProbeWindow overrides frame constraint only to preserve offscreen location.", @"os":NSProcessInfo.processInfo.operatingSystemVersionString, @"cases":cases, @"expandedFreshVariants":variants};
    NSData *json = [NSJSONSerialization dataWithJSONObject:out options:NSJSONWritingPrettyPrinted error:nil];
    fwrite(json.bytes,1,json.length,stdout); putchar('\n');
} return 0; }
