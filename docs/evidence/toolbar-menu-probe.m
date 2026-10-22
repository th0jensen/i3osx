#import <Cocoa/Cocoa.h>
#import <ApplicationServices/ApplicationServices.h>

static id attr(AXUIElementRef e, NSString *key) {
    CFTypeRef value=NULL;
    if (AXUIElementCopyAttributeValue(e,(__bridge CFStringRef)key,&value)) return nil;
    return CFBridgingRelease(value);
}
static NSDictionary *capability(AXUIElementRef e) {
    NSMutableDictionary *attributes=[NSMutableDictionary new];
    for(NSString *key in @[@"AXHidden",@"AXVisible",@"AXExpanded",@"AXChildren",@"AXPosition",@"AXSize",@"AXToolbarButton"]){
        Boolean writable=false;
        AXError err=AXUIElementIsAttributeSettable(e,(__bridge CFStringRef)key,&writable);
        attributes[key]=@{@"writable":@(writable),@"error":@(err)};
    }
    CFArrayRef actions=NULL;
    AXError error=AXUIElementCopyActionNames(e,&actions);
    NSArray *names=actions?CFBridgingRelease(actions):@[];
    return @{@"attributes":attributes,@"actions":names,@"actionsError":@(error)};
}
static BOOL isMatch(NSString *s){
    for(NSString *term in @[@"toolbar",@"tool bar",@"compact",@"sidebar",@"tab bar",@"full screen",@"title bar",@"verktøy",@"kompakt",@"sidepanel",@"fanerad",@"fullskjerm",@"symbolleiste",@"seitenleiste",@"vollbild"])
        if([s rangeOfString:term options:NSCaseInsensitiveSearch].location!=NSNotFound) return YES;
    return NO;
}
static NSArray *menuMatches(AXUIElementRef app,NSUInteger *count,BOOL *limited){
    id bar=attr(app,@"AXMenuBar");
    if(!bar)return @[];
    NSMutableArray *queue=[NSMutableArray new],*matches=[NSMutableArray new];
    for(id top in attr((__bridge AXUIElementRef)bar,@"AXChildren")){
        NSString *title=attr((__bridge AXUIElementRef)top,@"AXTitle");
        // Inspect only View/Window menus; omit user documents, browsing history and bookmarks.
        if([@[@"View",@"Window",@"Vis",@"Vindu",@"Oversikt",@"Darstellung",@"Fenster"] containsObject:title])
            [queue addObject:@{@"element":top,@"path":title,@"depth":@0}];
    }
    CFAbsoluteTime deadline=CFAbsoluteTimeGetCurrent()+3;
    NSUInteger index=0;
    while(index<queue.count && index<256 && CFAbsoluteTimeGetCurrent()<deadline){
        NSDictionary *entry=queue[index++]; AXUIElementRef e=(__bridge AXUIElementRef)entry[@"element"];
        NSString *title=attr(e,@"AXTitle")?:@"";
        if(isMatch(title)){
            id enabled=attr(e,@"AXEnabled")?:[NSNull null];
            NSString *mark=attr(e,@"AXMenuItemMarkChar")?:@"";
            [matches addObject:@{@"title":title,@"path":entry[@"path"],@"enabled":enabled,@"mark":mark,@"capability":capability(e)}];
        }
        if([entry[@"depth"] intValue]>=4)continue;
        for(id child in attr(e,@"AXChildren")){
            NSString *label=attr((__bridge AXUIElementRef)child,@"AXTitle")?:@"";
            // Do not expand user-specific browsing, tab groups or window lists.
            if([@[@"Tab Groups",@"Move Tab to Tab Group",@"Tabs",@"Recently Closed"] containsObject:label])continue;
            [queue addObject:@{@"element":child,@"path":[entry[@"path"] stringByAppendingFormat:@"/%@",label],@"depth":@([entry[@"depth"] intValue]+1)}];
        }
    }
    *count=index; *limited=index<queue.count;
    return matches;
}
static NSDictionary *windowCapabilities(AXUIElementRef e){
    NSMutableArray *queue=[NSMutableArray arrayWithObject:@{@"element":(__bridge id)e,@"depth":@0}];
    NSMutableArray *bars=[NSMutableArray new]; NSMutableDictionary *roles=[NSMutableDictionary new];
    CFAbsoluteTime deadline=CFAbsoluteTimeGetCurrent()+3; NSUInteger index=0;
    while(index<queue.count && index<512 && CFAbsoluteTimeGetCurrent()<deadline){
        NSDictionary *entry=queue[index++]; AXUIElementRef node=(__bridge AXUIElementRef)entry[@"element"];
        NSString *role=attr(node,@"AXRole")?:@"unknown";
        roles[role]=@([roles[role] unsignedIntegerValue]+1);
        if([role isEqual:@"AXToolbar"]){[bars addObject:capability(node)];continue;}
        if([entry[@"depth"] intValue]>=8 || [@[@"AXWebArea",@"AXOutline",@"AXTable",@"AXTextArea"] containsObject:role])continue;
        for(id child in attr(node,@"AXChildren")) [queue addObject:@{@"element":child,@"depth":@([entry[@"depth"] intValue]+1)}];
    }
    return @{@"role":attr(e,@"AXRole")?:@"unknown",@"window":capability(e),@"toolbarButtonPresent":@(attr(e,@"AXToolbarButton")!=nil),@"toolbars":bars,@"roles":roles,@"examinedNodes":@(index),@"limited":@(index<queue.count),@"omitted":@"web areas, outlines, tables, text areas; depth over8"};
}
int main(void){@autoreleasepool{
    NSMutableArray *results=[NSMutableArray new];
    NSArray *cg=CFBridgingRelease(CGWindowListCopyWindowInfo(kCGWindowListOptionOnScreenOnly|kCGWindowListExcludeDesktopElements,kCGNullWindowID));
    for(NSString *bundle in @[@"com.apple.finder",@"com.apple.Safari",@"com.apple.systempreferences"]){
        NSArray *apps=[NSRunningApplication runningApplicationsWithBundleIdentifier:bundle];
        if(!apps.count){[results addObject:@{@"bundle":bundle,@"running":@NO}];continue;}
        for(NSRunningApplication *app in apps){
            AXUIElementRef e=AXUIElementCreateApplication(app.processIdentifier); AXUIElementSetMessagingTimeout(e,.15);
            NSMutableArray *ids=[NSMutableArray new],*windows=[NSMutableArray new];
            for(NSDictionary *info in cg)if([info[(id)kCGWindowOwnerPID] intValue]==app.processIdentifier && [info[(id)kCGWindowLayer] intValue]==0)[ids addObject:info[(id)kCGWindowNumber]];
            for(id w in attr(e,@"AXWindows")){if(windows.count==3)break;[windows addObject:windowCapabilities((__bridge AXUIElementRef)w)];}
            NSUInteger count=0; BOOL limited=NO; NSArray *matches=menuMatches(e,&count,&limited);
            [results addObject:@{@"bundle":bundle,@"running":@YES,@"pid":@(app.processIdentifier),@"visibleNativeWindowIDs":ids,@"windows":windows,@"menus":matches,@"menuNodes":@(count),@"menuLimited":@(limited)}];
            CFRelease(e);
        }
    }
    NSDictionary *output=@{@"scope":@"Read-only AX metadata; no AX actions or attribute writes, Apple Events, preferences, app launches, input, focus or geometry changes. Up to3 AXWindows/app, 512 BFS nodes/window or3s, selected menus256 nodes or3s; no user text/title/content values retained.",@"trusted":@(AXIsProcessTrusted()),@"apps":results};
    NSData *data=[NSJSONSerialization dataWithJSONObject:output options:NSJSONWritingPrettyPrinted error:NULL];
    fwrite(data.bytes,1,data.length,stdout); putchar('\n');
}}
