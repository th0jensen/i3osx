#import <Foundation/Foundation.h>
#import <ApplicationServices/ApplicationServices.h>
int main(void){@autoreleasepool{
    NSMutableArray *results=[NSMutableArray new];
    for(NSString *domain in @[@"com.apple.finder",@"com.apple.Safari",@"com.apple.systempreferences",@"NSGlobalDomain"]){
        for(NSNumber *currentHost in @[@NO,@YES]){
            CFStringRef app=[domain isEqual:@"NSGlobalDomain"]?kCFPreferencesAnyApplication:(__bridge CFStringRef)domain;
            CFStringRef host=currentHost.boolValue?kCFPreferencesCurrentHost:kCFPreferencesAnyHost;
            NSDictionary *prefs=CFBridgingRelease(CFPreferencesCopyMultiple(NULL,app,kCFPreferencesCurrentUser,host));
            NSMutableArray *keys=[NSMutableArray new];
            for(NSString *key in prefs){
                if([key rangeOfString:@"toolbar" options:NSCaseInsensitiveSearch].location==NSNotFound && [key rangeOfString:@"titlebar" options:NSCaseInsensitiveSearch].location==NSNotFound)continue;
                id value=prefs[key];
                NSMutableDictionary *entry=[@{@"key":key,@"type":NSStringFromClass([value class])} mutableCopy];
                if([value isKindOfClass:[NSDictionary class]]){
                    NSMutableArray *fields=[NSMutableArray new];
                    for(NSString *field in value){
                        NSMutableDictionary *f=[@{@"name":field,@"type":NSStringFromClass([value[field] class])} mutableCopy];
                        if(([field rangeOfString:@"shown" options:NSCaseInsensitiveSearch].location!=NSNotFound || [field rangeOfString:@"visible" options:NSCaseInsensitiveSearch].location!=NSNotFound) && [value[field] isKindOfClass:[NSNumber class]]) f[@"value"]=value[field];
                        [fields addObject:f];
                    }
                    entry[@"fields"]=fields;
                }else if([value isKindOfClass:[NSNumber class]])entry[@"value"]=value;
                [keys addObject:entry];
            }
            [keys sortUsingComparator:^NSComparisonResult(NSDictionary *a,NSDictionary *b){return [a[@"key"] compare:b[@"key"]];}];
            [results addObject:@{@"domain":domain,@"host":currentHost.boolValue?@"current":@"any",@"toolbarRelatedKeys":keys}];
        }
    }
    NSDictionary *output=@{@"scope":@"Read-only CFPreferencesCopyMultiple of explicit app/global domains, current-user any/current host. Retains toolbar/titlebar-related key names, types, dictionary field names and numeric visibility fields only. No values written, app launch, Apple Events or UI actions.",@"domains":results};
    NSData *data=[NSJSONSerialization dataWithJSONObject:output options:NSJSONWritingPrettyPrinted error:NULL];fwrite(data.bytes,1,data.length,stdout);putchar('\n');
}}
