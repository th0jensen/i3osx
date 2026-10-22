#import <Cocoa/Cocoa.h>
#include <dlfcn.h>
#include <stdio.h>

static void settle(void) {
    [NSApp updateWindows];
    [[NSRunLoop currentRunLoop] runUntilDate:[NSDate dateWithTimeIntervalSinceNow:0.02]];
}
static NSPanel *panel(void) {
    NSPanel *p = [[NSPanel alloc] initWithContentRect:NSMakeRect(-10000,-10000,400,300) styleMask:NSWindowStyleMaskBorderless|NSWindowStyleMaskNonactivatingPanel backing:NSBackingStoreBuffered defer:NO];
    [p setHasShadow:NO];
    [p orderFront:nil];
    settle();
    return p;
}
static CGRect bounds(uint32_t wid) {
    CFArrayRef a = CGWindowListCopyWindowInfo(kCGWindowListOptionIncludingWindow,wid);
    CGRect r = CGRectZero;
    if (a && CFArrayGetCount(a)) CGRectMakeWithDictionaryRepresentation(CFDictionaryGetValue(CFArrayGetValueAtIndex(a,0),kCGWindowBounds),&r);
    if (a) CFRelease(a);
    return r;
}
static NSString *line(NSFileHandle *h) {
    NSMutableData *data = [NSMutableData data];
    for (;;) { NSData *next=[h readDataOfLength:1]; if (!next.length || ((char*)next.bytes)[0]=='\n') break; [data appendData:next]; }
    return [[NSString alloc] initWithData:data encoding:NSUTF8StringEncoding];
}
int main(int argc, const char **argv) {
    @autoreleasepool {
        [NSApplication sharedApplication];
        [NSApp setActivationPolicy:NSApplicationActivationPolicyAccessory];
        if (argc>1) {
            NSPanel *owner=panel();
            printf("%ld\n",(long)owner.windowNumber); fflush(stdout);
            char cmd[64];
            while(fgets(cmd,sizeof cmd,stdin)) {
                if(cmd[0]=='q') break;
                [owner setFrameOrigin:NSMakePoint(owner.frame.origin.x+200,owner.frame.origin.y+200)]; settle();
                printf("moved\n"); fflush(stdout);
            }
            [owner orderOut:nil];
            return 0;
        }
        NSTask *process=[NSTask new];
        process.executableURL=[NSURL fileURLWithPath:[NSString stringWithUTF8String:argv[0]]];
        process.arguments=@[@"--owner"];
        NSPipe *input=[NSPipe pipe], *output=[NSPipe pipe];
        process.standardInput=input; process.standardOutput=output;
        [process launchAndReturnError:nil];
        uint32_t owner=(uint32_t)[line(output.fileHandleForReading) intValue];
        NSPanel *child=panel();
        int (*cid)(void)=dlsym(RTLD_DEFAULT,"SLSMainConnectionID");
        int (*add)(int,uint32_t,uint32_t)=dlsym(RTLD_DEFAULT,"SLSAddWindowToWindowMovementGroup");
        int (*remove)(int,uint32_t,uint32_t)=dlsym(RTLD_DEFAULT,"SLSRemoveWindowFromWindowMovementGroup");
        CGRect before=bounds(child.windowNumber), ownerBefore=bounds(owner);
        int result=add(cid(),owner,(uint32_t)child.windowNumber);
        [input.fileHandleForWriting writeData:[@"move\n" dataUsingEncoding:NSUTF8StringEncoding]];
        line(output.fileHandleForReading); settle();
        CGRect after=bounds(child.windowNumber), ownerAfter=bounds(owner);
        printf("cross-process add=%d owner delta=(%.1f,%.1f) child delta=(%.1f,%.1f) AppKit child origin=(%.1f,%.1f)\n",result,ownerAfter.origin.x-ownerBefore.origin.x,ownerAfter.origin.y-ownerBefore.origin.y,after.origin.x-before.origin.x,after.origin.y-before.origin.y,child.frame.origin.x,child.frame.origin.y);
        [child setFrameOrigin:NSMakePoint(-9800,-9800)]; settle();
        CGRect manualChild=bounds(child.windowNumber), manualOwner=bounds(owner);
        printf("after companion cache sync: child delta=(%.1f,%.1f) owner extra delta=(%.1f,%.1f)\n",manualChild.origin.x-before.origin.x,manualChild.origin.y-before.origin.y,manualOwner.origin.x-ownerAfter.origin.x,manualOwner.origin.y-ownerAfter.origin.y);
        printf("remove=%d\n",remove(cid(),owner,(uint32_t)child.windowNumber));
        [input.fileHandleForWriting writeData:[@"move\n" dataUsingEncoding:NSUTF8StringEncoding]];
        line(output.fileHandleForReading); settle();
        CGRect detached=bounds(child.windowNumber);
        printf("after detach child extra delta=(%.1f,%.1f)\n",detached.origin.x-manualChild.origin.x,detached.origin.y-manualChild.origin.y);
        CFTypeRef (*create)(int)=dlsym(RTLD_DEFAULT,"SLSTransactionCreate");
        void (*relative)(CFTypeRef,uint32_t,uint32_t,double,double,uint32_t)=dlsym(RTLD_DEFAULT,"SLSTransactionSetWindowOriginRelativeToWindow");
        void (*commit)(CFTypeRef,int)=dlsym(RTLD_DEFAULT,"SLSTransactionCommit");
        CFTypeRef tx=create(cid());
        relative(tx,owner,(uint32_t)child.windowNumber,-2.0,-22.0,0);
        commit(tx,1);
        CFRelease(tx); settle();
        CGRect relativeChild=bounds(child.windowNumber), relativeOwner=bounds(owner);
        printf("server relative child=(%.1f,%.1f), expected=(-2,-22)\n",relativeChild.origin.x-relativeOwner.origin.x,relativeChild.origin.y-relativeOwner.origin.y);
        int (*directRelative)(int,uint32_t,uint32_t,double,double,uint32_t)=dlsym(RTLD_DEFAULT,"SLSSetWindowOriginRelativeToWindow");
        printf("direct relative result=%d\n",directRelative(cid(),owner,(uint32_t)child.windowNumber,-2.0,-22.0,0));
        relativeChild=bounds(child.windowNumber); relativeOwner=bounds(owner);
        printf("direct relative child=(%.1f,%.1f)\n",relativeChild.origin.x-relativeOwner.origin.x,relativeChild.origin.y-relativeOwner.origin.y);
        void (*move)(CFTypeRef,uint32_t,CGPoint)=dlsym(RTLD_DEFAULT,"SLSTransactionMoveWindowWithGroup");
        tx=create(cid());
        CGPoint target=CGPointMake(relativeOwner.origin.x-2.0,relativeOwner.origin.y-22.0);
        move(tx,(uint32_t)child.windowNumber,target); commit(tx,1); CFRelease(tx); settle();
        CGRect directChild=bounds(child.windowNumber);
        printf("own direct transaction position error=(%.1f,%.1f)\n",directChild.origin.x-target.x,directChild.origin.y-target.y);
        [input.fileHandleForWriting writeData:[@"move\n" dataUsingEncoding:NSUTF8StringEncoding]];
        line(output.fileHandleForReading); settle();
        CGRect relativeFollow=bounds(child.windowNumber), relativeMovedOwner=bounds(owner);
        printf("after relative owner move: owner delta=(%.1f,%.1f) child delta=(%.1f,%.1f)\n",relativeMovedOwner.origin.x-relativeOwner.origin.x,relativeMovedOwner.origin.y-relativeOwner.origin.y,relativeFollow.origin.x-relativeChild.origin.x,relativeFollow.origin.y-relativeChild.origin.y);
        [input.fileHandleForWriting writeData:[@"quit\n" dataUsingEncoding:NSUTF8StringEncoding]];
        [process waitUntilExit];
        [child orderOut:nil];
    }
    return 0;
}
