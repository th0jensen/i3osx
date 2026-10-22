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
static NSDictionary *Snap(NSWindow *w, NSToolbar *t, NSString *step) {
    [w.contentView layoutSubtreeIfNeeded];
    return @{@"step":step, @"visible":@(t.visible), @"frameHeight":@(w.frame.size.height), @"contentHeight":@(w.contentView.bounds.size.height), @"windowVisible":@(w.visible), @"key":@(w.keyWindow), @"frameX":@(w.frame.origin.x), @"configuration":t.configurationDictionary ?: @{}};
}
static NSWindow *Window(void) {
    NSWindow *w = [[ProbeWindow alloc] initWithContentRect:NSMakeRect(-20000,-20000,640,480) styleMask:NSWindowStyleMaskTitled|NSWindowStyleMaskClosable|NSWindowStyleMaskResizable backing:NSBackingStoreBuffered defer:NO];
    w.releasedWhenClosed = NO; w.ignoresMouseEvents = YES; w.title=@"Own hidden autosave probe";
    w.toolbarStyle=NSWindowToolbarStyleExpanded;
    return w;
}
static NSToolbar *Toolbar(NSString *identifier, ProbeDelegate *delegate) {
    NSToolbar *t=[[NSToolbar alloc] initWithIdentifier:identifier];
    t.delegate=delegate; t.allowsUserCustomization=YES; t.displayMode=NSToolbarDisplayModeIconAndLabel;
    return t;
}
int main(void) { @autoreleasepool {
    [NSApplication sharedApplication];
    [NSApp setActivationPolicy:NSApplicationActivationPolicyProhibited];
    NSString *domain=NSBundle.mainBundle.bundleIdentifier;
    if (![domain hasPrefix:@"org.i3osx.toolbar-autosave-probe."]) { fprintf(stderr,"Own unique bundle required\n"); return 2; }
    NSUserDefaults *defaults=NSUserDefaults.standardUserDefaults;
    NSDictionary *existing=[defaults persistentDomainForName:domain];
    if (existing.count) { fprintf(stderr,"Own unique domain unexpectedly exists\n"); return 3; }
    ProbeDelegate *delegate=[ProbeDelegate new];
    NSMutableArray *samples=[NSMutableArray new];
    NSString *identifier=[@"toolbar-" stringByAppendingString:NSUUID.UUID.UUIDString];
    NSWindow *w=Window(); NSToolbar *t=Toolbar(identifier,delegate); w.toolbar=t;
    [w setFrameOrigin:NSMakePoint(-20000,-20000)];
    [samples addObject:Snap(w,t,@"initial-no-autosave-visible")];
    t.visible=NO;
    NSDictionary *hiddenConfig=t.configurationDictionary;
    [samples addObject:Snap(w,t,@"explicit-hidden-no-autosave")];
    t.visible=YES;
    [t setConfigurationFromDictionary:hiddenConfig];
    [samples addObject:Snap(w,t,@"setConfigurationFromDictionary-hidden")];
    t.autosavesConfiguration=YES;
    t.visible=YES; t.visible=NO;
    [NSRunLoop.currentRunLoop runUntilDate:[NSDate dateWithTimeIntervalSinceNow:.1]];
    [defaults synchronize];
    NSDictionary *generated=[defaults persistentDomainForName:domain] ?: @{};
    NSString *generatedKey=nil;
    for (NSString *key in generated) if ([key containsString:identifier]) generatedKey=key;
    [samples addObject:Snap(w,t,@"autosave-hidden")];
    t.autosavesConfiguration=NO;
    [w close];
    [defaults removePersistentDomainForName:domain];
    [defaults synchronize];
    NSMutableArray *fresh=[NSMutableArray new];
    if (generatedKey) {
        id generatedConfig=generated[generatedKey];
        NSString *registrationIdentifier=[@"registration-" stringByAppendingString:NSUUID.UUID.UUIDString];
        NSString *registrationKey=[generatedKey stringByReplacingOccurrencesOfString:identifier withString:registrationIdentifier];
        [defaults registerDefaults:@{registrationKey:generatedConfig}];
        for (NSNumber *autosave in @[@NO,@YES]) {
            NSWindow *fw=Window(); NSToolbar *ft=Toolbar(registrationIdentifier,delegate);
            ft.autosavesConfiguration=autosave.boolValue;
            fw.toolbar=ft; [fw setFrameOrigin:NSMakePoint(-20000,-20000)];
            NSMutableArray *s=[NSMutableArray arrayWithObject:Snap(fw,ft,@"fresh-from-registration")];
            if (autosave.boolValue) {
                NSMutableDictionary *visibleConfig=[generatedConfig mutableCopy];
                visibleConfig[@"TB Is Shown"]=@YES;
                [defaults registerDefaults:@{registrationKey:visibleConfig}];
                [NSRunLoop.currentRunLoop runUntilDate:[NSDate dateWithTimeIntervalSinceNow:.1]];
                [s addObject:Snap(fw,ft,@"registration-changed-to-shown-while-live")];
            }
            ft.visible=YES;
            [s addObject:Snap(fw,ft,@"app-forces-visible-true")];
            ft.autosavesConfiguration=NO;
            [fresh addObject:@{@"autosavesConfiguration":autosave,@"samples":s}];
            [fw close];
        }
    }
    [defaults removePersistentDomainForName:domain]; [defaults synchronize];
    NSDictionary *out=@{@"ownBundleDomain":domain,@"os":NSProcessInfo.processInfo.operatingSystemVersionString,@"samples":samples,@"generatedPersistentDomain":generated,@"generatedToolbarKey":generatedKey ?: NSNull.null,@"freshRegistrationCases":fresh,@"cleanupPersistentDomain":[defaults persistentDomainForName:domain] ?: @{}};
    NSData *data=[NSJSONSerialization dataWithJSONObject:out options:NSJSONWritingPrettyPrinted error:nil];
    fwrite(data.bytes,1,data.length,stdout); putchar('\n');
} return 0; }
