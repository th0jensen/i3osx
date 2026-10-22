#import <Cocoa/Cocoa.h>
#import <ApplicationServices/ApplicationServices.h>
static id attribute(AXUIElementRef element, NSString *key) {
    CFTypeRef value = NULL;
    if (AXUIElementCopyAttributeValue(element, (__bridge CFStringRef)key, &value)) return nil;
    return CFBridgingRelease(value);
}
int main(void) {
 @autoreleasepool {
    NSMutableSet *seen = [NSMutableSet set];
    printf("read-only indicator inspection; AX trusted=%d\n", AXIsProcessTrusted());
    for (int tick=0; tick<2; tick++) {
      @autoreleasepool {
        NSArray *windows = CFBridgingRelease(CGWindowListCopyWindowInfo(kCGWindowListOptionOnScreenOnly|kCGWindowListExcludeDesktopElements, kCGNullWindowID));
        for (NSDictionary *window in windows) {
          CGRect frame; if (!CGRectMakeWithDictionaryRepresentation((__bridge CFDictionaryRef)window[(id)kCGWindowBounds],&frame)) continue;
          pid_t pid = [window[(id)kCGWindowOwnerPID] intValue];
          if (pid == getpid()) continue;
          NSString *owner = window[(id)kCGWindowOwnerName];
          BOOL helper = [owner containsString:@"CursorUI"] || [owner containsString:@"TextInput"] || [owner containsString:@"UIKit"];
          NSRunningApplication *current = [NSRunningApplication runningApplicationWithProcessIdentifier:pid];
          if (!helper && ![current.bundleIdentifier isEqualToString:@"dev.athas.browser"] && ![current.bundleIdentifier isEqualToString:@"com.apple.systempreferences"] && ![current.bundleIdentifier isEqualToString:@"com.mitchellh.ghostty"] && (frame.size.width>400 || frame.size.height>300)) continue;
          NSString *identity = [NSString stringWithFormat:@"%@-%@-%@",window[(id)kCGWindowNumber],window[(id)kCGWindowLayer],NSStringFromRect(NSRectFromCGRect(frame))];
          if ([seen containsObject:identity]) continue;
          [seen addObject:identity];
          NSRunningApplication *app = [NSRunningApplication runningApplicationWithProcessIdentifier:pid];
          printf("CG pid=%d bundle=%s owner=%s id=%u level=%d size=%.0fx%.0f policy=%ld\n",pid,app.bundleIdentifier.UTF8String,owner.UTF8String,[window[(id)kCGWindowNumber] unsignedIntValue],[window[(id)kCGWindowLayer] intValue],frame.size.width,frame.size.height,(long)app.activationPolicy);
          AXUIElementRef axapp = AXUIElementCreateApplication(pid);
          NSArray *axwindows = attribute(axapp,@"AXWindows");
          for (id object in axwindows) {
            AXUIElementRef element = (__bridge AXUIElementRef)object;
            printf(" AX role=%s sub=%s identifier=%s focused=%s main=%s modal=%s close=%d default=%d cancel=%d\n",[attribute(element,@"AXRole") description].UTF8String,[attribute(element,@"AXSubrole") description].UTF8String,[attribute(element,@"AXIdentifier") description].UTF8String,[attribute(element,@"AXFocused") description].UTF8String,[attribute(element,@"AXMain") description].UTF8String,[attribute(element,@"AXModal") description].UTF8String,attribute(element,@"AXCloseButton")!=nil,attribute(element,@"AXDefaultButton")!=nil,attribute(element,@"AXCancelButton")!=nil);
            for (NSString *key in @[@"AXFocused",@"AXMain",@"AXPosition",@"AXSize"]) { Boolean settable = false; AXUIElementIsAttributeSettable(element,(__bridge CFStringRef)key,&settable); printf("  %s-settable=%d\n",key.UTF8String,settable); }
          }
          CFRelease(axapp); fflush(stdout);
        }
      }
      [NSThread sleepForTimeInterval:.125];
    }
 }
}
