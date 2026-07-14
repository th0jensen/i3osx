#ifndef STATUS_H
#define STATUS_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#define SPACEBAR_EMBEDDED_STATUS_IPV4_CAPACITY 16

struct spacebar_embedded_status
{
    uint8_t cpu_temperature_available;
    uint8_t local_ipv4_available;
    uint8_t root_disk_available;
    uint8_t load_average_available;
    uint8_t battery_present;
    uint8_t battery_charging;
    uint8_t battery_percent;
    uint8_t reserved;
    double cpu_temperature_celsius;
    uint64_t root_disk_available_bytes;
    double load_average_1m;
    char local_ipv4[SPACEBAR_EMBEDDED_STATUS_IPV4_CAPACITY];
    uint32_t battery_current_capacity_mah;
    uint32_t battery_design_capacity_mah;
};

bool status_cpu_temperature(double *temperature);
bool status_local_ip(char *buffer, size_t buffer_size);
bool status_load_average(double *load);
bool status_disk_available(uint64_t *available_bytes);
bool status_battery(uint32_t *current_capacity_mah,
                    uint32_t *design_capacity_mah,
                    bool *charging);

bool spacebar_embedded_begin_headless(void);
bool spacebar_embedded_status_snapshot(struct spacebar_embedded_status *snapshot);

#endif
