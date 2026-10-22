#import <Cocoa/Cocoa.h>
#import <QuartzCore/QuartzCore.h>
#include <dlfcn.h>
#include <stdio.h>
#include <stdlib.h>
static double us(void) { return CACurrentMediaTime()*1e6; }
static int compare(const void*a,const void*b) { double x=*(double*)a,y=*(double*)b;return(x>y)-(x<y); }
static CGRect publicBounds(uint32_t wid) {
 CFArrayRef list=CGWindowListCopyWindowInfo(kCGWindowListOptionIncludingWindow,wid);CGRect r=CGRectZero;
 if(list&&CFArrayGetCount(list))CGRectMakeWithDictionaryRepresentation(CFDictionaryGetValue(CFArrayGetValueAtIndex(list,0),kCGWindowBounds),&r);
 if(list)CFRelease(list);return r;
}
int main(void) { @autoreleasepool {
 [NSApplication sharedApplication];[NSApp setActivationPolicy:NSApplicationActivationPolicyAccessory];
 NSPanel *panels[2];
 for(int i=0;i<2;i++) {
  panels[i]=[[NSPanel alloc] initWithContentRect:NSMakeRect(20,50,30,30) styleMask:NSWindowStyleMaskBorderless|NSWindowStyleMaskNonactivatingPanel backing:NSBackingStoreBuffered defer:NO];
  [panels[i] setBackgroundColor:NSColor.clearColor];[panels[i] setOpaque:NO];[panels[i] setHasShadow:NO];[panels[i] setIgnoresMouseEvents:YES];[panels[i] orderFront:nil];
 }
 [NSApp updateWindows];[[NSRunLoop currentRunLoop] runUntilDate:[NSDate dateWithTimeIntervalSinceNow:.1]];
 int(*cid)(void)=dlsym(RTLD_DEFAULT,"SLSMainConnectionID");
 CFTypeRef(*create)(int)=dlsym(RTLD_DEFAULT,"SLSTransactionCreate");
 void(*move)(CFTypeRef,uint32_t,CGPoint)=dlsym(RTLD_DEFAULT,"SLSTransactionMoveWindowWithGroup");
 void(*commit)(CFTypeRef,int)=dlsym(RTLD_DEFAULT,"SLSTransactionCommit");
 int(*bounds)(int,uint32_t,CGRect*)=dlsym(RTLD_DEFAULT,"SLSGetWindowBounds");
 int(*level)(int,uint32_t,int*)=dlsym(RTLD_DEFAULT,"SLSGetWindowLevel");
 if(!cid||!create||!move||!commit||!bounds)return 2;
 for(int mode=0;mode<2;mode++) {
  double commits[128],direct[128],public[128],levels[128],settle[128];int directCorrect=0,publicCorrect=0,levelCorrect=0;
  for(int step=0;step<128;step++) { @autoreleasepool {
   CGPoint target=CGPointMake(30+(step%2)*100,80+(step%5)*20);
   CFTypeRef tx=create(cid());for(int i=0;i<2;i++)move(tx,panels[i].windowNumber,target);
   double start=us();commit(tx,mode);commits[step]=us()-start;CFRelease(tx);
   CGRect r;start=us();bounds(cid(),panels[0].windowNumber,&r);direct[step]=us()-start;
   directCorrect+=(fabs(r.origin.x-target.x)<.1&&fabs(r.origin.y-target.y)<.1);
   start=us();CGRect p=publicBounds(panels[0].windowNumber);public[step]=us()-start;
   publicCorrect+=(fabs(p.origin.x-target.x)<.1&&fabs(p.origin.y-target.y)<.1);
   int l=-1;start=us();if(level&&level(cid(),panels[0].windowNumber,&l)==0&&l==0)levelCorrect++;levels[step]=us()-start;
   start=us();do { bounds(cid(),panels[1].windowNumber,&r); if(fabs(r.origin.x-target.x)<.1&&fabs(r.origin.y-target.y)<.1)break;usleep(100); }while(us()-start<250000);settle[step]=us()-start;
  }}
  double *samples[5]={commits,direct,public,levels,settle};const char *names[5]={"commit","direct_bounds","public_bounds","level","post_read_settlement"};
  printf("mode=%d direct_on_return=%d/128 public_on_return=%d/128 level_valid=%d/128\n",mode,directCorrect,publicCorrect,levelCorrect);
  for(int i=0;i<5;i++){qsort(samples[i],128,sizeof(double),compare);printf(" %s_us p50=%.1f p95=%.1f max=%.1f\n",names[i],samples[i][64],samples[i][121],samples[i][127]);}fflush(stdout);
 }
 for(int i=0;i<2;i++){[panels[i] orderOut:nil];[panels[i] release];}
}}
