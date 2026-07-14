#include "status.h"

#include <arpa/inet.h>
#include <ifaddrs.h>
#include <net/if.h>
#include <sys/mount.h>
#include <IOKit/IOKitLib.h>
#include <IOKit/hidsystem/IOHIDEventSystemClient.h>
#include <IOKit/ps/IOPowerSources.h>
#include <IOKit/ps/IOPSKeys.h>

#define IOHIDEventFieldBase(type)  (type << 16)
#define kIOHIDEventTypeTemperature 15

typedef struct __IOHIDEvent *IOHIDEventRef;
typedef struct __IOHIDServiceClient *IOHIDServiceClientRef;
#ifdef __LP64__
typedef double IOHIDFloat;
#else
typedef float IOHIDFloat;
#endif

extern IOHIDEventSystemClientRef IOHIDEventSystemClientCreate(CFAllocatorRef allocator);
extern int IOHIDEventSystemClientSetMatching(IOHIDEventSystemClientRef client, CFDictionaryRef matching);
extern IOHIDEventRef IOHIDServiceClientCopyEvent(IOHIDServiceClientRef service, int64_t type, int32_t options, int64_t timestamp);
extern CFTypeRef IOHIDServiceClientCopyProperty(IOHIDServiceClientRef service, CFStringRef property);
extern IOHIDFloat IOHIDEventGetFloatValue(IOHIDEventRef event, int32_t field);

bool status_cpu_temperature(double *temperature)
{
    if (!temperature) return false;

    int32_t page = 0xff00;
    int32_t usage = 0x0005;
    CFNumberRef page_number = CFNumberCreate(NULL, kCFNumberSInt32Type, &page);
    CFNumberRef usage_number = CFNumberCreate(NULL, kCFNumberSInt32Type, &usage);
    const void *keys[] = { CFSTR("PrimaryUsagePage"), CFSTR("PrimaryUsage") };
    const void *values[] = { page_number, usage_number };
    CFDictionaryRef matching = NULL;
    IOHIDEventSystemClientRef client = NULL;
    CFArrayRef services = NULL;
    if (page_number && usage_number) {
        matching = CFDictionaryCreate(NULL, keys, values, 2, &kCFTypeDictionaryKeyCallBacks, &kCFTypeDictionaryValueCallBacks);
    }
    if (matching) client = IOHIDEventSystemClientCreate(kCFAllocatorDefault);
    if (client) {
        IOHIDEventSystemClientSetMatching(client, matching);
        services = IOHIDEventSystemClientCopyServices(client);
    }

    double cpu_total = 0.0;
    double fallback_total = 0.0;
    int cpu_count = 0;
    int fallback_count = 0;

    if (services) {
        for (CFIndex index = 0; index < CFArrayGetCount(services); ++index) {
            IOHIDServiceClientRef service = (IOHIDServiceClientRef) CFArrayGetValueAtIndex(services, index);
            IOHIDEventRef event = IOHIDServiceClientCopyEvent(service, kIOHIDEventTypeTemperature, 0, 0);
            if (!event) continue;

            double value = IOHIDEventGetFloatValue(event, IOHIDEventFieldBase(kIOHIDEventTypeTemperature));
            if (value >= 10.0 && value <= 120.0) {
                fallback_total += value;
                fallback_count += 1;

                CFStringRef product = IOHIDServiceClientCopyProperty(service, CFSTR("Product"));
                char name[256] = {};
                if (product && CFStringGetCString(product, name, sizeof(name), kCFStringEncodingUTF8) &&
                    (strstr(name, "pACC") || strstr(name, "eACC") || strstr(name, "CPU"))) {
                    cpu_total += value;
                    cpu_count += 1;
                }
                if (product) CFRelease(product);
            }
            CFRelease(event);
        }
        CFRelease(services);
    }

    if (client) CFRelease(client);
    if (matching) CFRelease(matching);
    if (page_number) CFRelease(page_number);
    if (usage_number) CFRelease(usage_number);

    if (cpu_count > 0) {
        *temperature = cpu_total / cpu_count;
        return true;
    }
    if (fallback_count > 0) {
        *temperature = fallback_total / fallback_count;
        return true;
    }
    return false;
}

bool status_local_ip(char *buffer, size_t buffer_size)
{
    if (!buffer || buffer_size == 0) return false;
    buffer[0] = '\0';

    struct ifaddrs *interfaces = NULL;
    if (getifaddrs(&interfaces) != 0) return false;

    bool found = false;
    for (struct ifaddrs *interface = interfaces; interface; interface = interface->ifa_next) {
        if (!interface->ifa_addr || interface->ifa_addr->sa_family != AF_INET) continue;
        if (!(interface->ifa_flags & IFF_UP) || (interface->ifa_flags & IFF_LOOPBACK)) continue;
        if (strncmp(interface->ifa_name, "en", 2) != 0) continue;

        struct sockaddr_in *address = (struct sockaddr_in *) interface->ifa_addr;
        if (inet_ntop(AF_INET, &address->sin_addr, buffer, (socklen_t) buffer_size)) {
            found = true;
            if (strcmp(interface->ifa_name, "en0") == 0) break;
        }
    }

    freeifaddrs(interfaces);
    return found;
}



bool status_load_average(double *load)
{
    return load && getloadavg(load, 1) == 1;
}

bool status_disk_available(uint64_t *available_bytes)
{
    if (!available_bytes) return false;

    struct statfs filesystem;
    if (statfs("/", &filesystem) != 0) return false;

    *available_bytes = (uint64_t) filesystem.f_bavail * (uint64_t) filesystem.f_bsize;
    return true;
}

static bool battery_dictionary_capacity(CFDictionaryRef battery_data,
                                        CFStringRef key,
                                        uint32_t *capacity_mah)
{
    CFTypeRef value = CFDictionaryGetValue(battery_data, key);
    if (!value || CFGetTypeID(value) != CFNumberGetTypeID()) return false;

    int64_t capacity = 0;
    bool available = CFNumberGetValue((CFNumberRef) value, kCFNumberSInt64Type, &capacity) &&
                     capacity >= 0 && capacity <= UINT32_MAX;
    if (available) *capacity_mah = (uint32_t) capacity;
    return available;
}

bool status_battery(uint32_t *current_capacity_mah,
                    uint32_t *design_capacity_mah,
                    bool *charging)
{
    if (!current_capacity_mah || !design_capacity_mah || !charging) return false;

    *current_capacity_mah = 0;
    *design_capacity_mah = 0;
    *charging = false;

    CFTypeRef power_sources_info = IOPSCopyPowerSourcesInfo();
    CFArrayRef power_sources = power_sources_info ? IOPSCopyPowerSourcesList(power_sources_info) : NULL;
    if (power_sources) {
        for (CFIndex index = 0; index < CFArrayGetCount(power_sources); ++index) {
            CFDictionaryRef description = IOPSGetPowerSourceDescription(
                power_sources_info, CFArrayGetValueAtIndex(power_sources, index));
            if (!description) continue;
            CFTypeRef type = CFDictionaryGetValue(description, CFSTR(kIOPSTypeKey));
            CFTypeRef state = CFDictionaryGetValue(description, CFSTR(kIOPSPowerSourceStateKey));
            if (type && state && CFEqual(type, CFSTR(kIOPSInternalBatteryType))) {
                *charging = !CFEqual(state, CFSTR(kIOPSBatteryPowerValue));
                break;
            }
        }
    }
    if (power_sources) CFRelease(power_sources);
    if (power_sources_info) CFRelease(power_sources_info);

    io_service_t battery = IOServiceGetMatchingService(
        kIOMasterPortDefault, IOServiceMatching("AppleSmartBattery"));
    if (!battery) return false;

    CFTypeRef battery_data = IORegistryEntryCreateCFProperty(
        battery, CFSTR("BatteryData"), kCFAllocatorDefault, 0);
    IOObjectRelease(battery);
    if (!battery_data || CFGetTypeID(battery_data) != CFDictionaryGetTypeID()) {
        if (battery_data) CFRelease(battery_data);
        return false;
    }

    bool current_available = battery_dictionary_capacity(
        (CFDictionaryRef) battery_data, CFSTR("RemainingCapacity"), current_capacity_mah);
    bool design_available = battery_dictionary_capacity(
        (CFDictionaryRef) battery_data, CFSTR("DesignCapacity"), design_capacity_mah);
    CFRelease(battery_data);
    return current_available && design_available && *design_capacity_mah > 0;
}

bool spacebar_embedded_status_snapshot(struct spacebar_embedded_status *snapshot)
{
    if (!snapshot) return false;

    memset(snapshot, 0, sizeof(*snapshot));

    bool charging = false;
    uint32_t current_capacity_mah = 0;
    uint32_t design_capacity_mah = 0;
    snapshot->cpu_temperature_available = status_cpu_temperature(
        &snapshot->cpu_temperature_celsius);
    snapshot->local_ipv4_available = status_local_ip(
        snapshot->local_ipv4, sizeof(snapshot->local_ipv4));
    snapshot->root_disk_available = status_disk_available(
        &snapshot->root_disk_available_bytes);
    snapshot->load_average_available = status_load_average(
        &snapshot->load_average_1m);
    snapshot->battery_present = status_battery(
        &current_capacity_mah, &design_capacity_mah, &charging);
    snapshot->battery_current_capacity_mah = current_capacity_mah;
    snapshot->battery_design_capacity_mah = design_capacity_mah;
    snapshot->battery_charging = snapshot->battery_present && charging;
    if (snapshot->battery_present) {
        double percent = (double) current_capacity_mah / (double) design_capacity_mah * 100.0;
        if (percent > 100.0) percent = 100.0;
        snapshot->battery_percent = (uint8_t) percent;
    }
    return true;
}
