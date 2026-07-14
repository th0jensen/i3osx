#include "bar.h"

extern struct event_loop g_event_loop;
extern struct bar_manager g_bar_manager;

static POWER_CALLBACK(power_handler)
{
    struct event *event = event_create(&g_event_loop, BAR_REFRESH, NULL);
    event_loop_post(&g_event_loop, event);
}

static TIMER_CALLBACK(timer_handler)
{
    struct event *event = event_create(&g_event_loop, BAR_REFRESH, NULL);
    event_loop_post(&g_event_loop, event);
}

static SHELL_TIMER_CALLBACK(shell_timer_handler)
{
    struct event *event = event_create(&g_event_loop, SHELL_REFRESH, NULL);
    event_loop_post(&g_event_loop, event);
}



static CTFontRef bar_create_font(char *cstring)
{
    float size = 10.0f;
    char font_properties[2][255] = { {}, {} };
    sscanf(cstring, "%254[^:]:%254[^:]:%f", font_properties[0], font_properties[1], &size);
    CFStringRef font_family_name = CFStringCreateWithCString(NULL, font_properties[0], kCFStringEncodingUTF8);
    CFStringRef font_style_name = CFStringCreateWithCString(NULL, font_properties[1], kCFStringEncodingUTF8);
    CFNumberRef font_size = CFNumberCreate(NULL, kCFNumberFloat32Type, &size);

    const void *keys[] = { kCTFontFamilyNameAttribute, kCTFontStyleNameAttribute, kCTFontSizeAttribute };
    const void *values[] = { font_family_name, font_style_name, font_size };
    CFDictionaryRef attributes = CFDictionaryCreate(NULL, keys, values, array_count(keys), &kCFTypeDictionaryKeyCallBacks, &kCFTypeDictionaryValueCallBacks);
    CTFontDescriptorRef descriptor = CTFontDescriptorCreateWithAttributes(attributes);
    CTFontRef font = CTFontCreateWithFontDescriptor(descriptor, 0.0, NULL);

    CFRelease(descriptor);
    CFRelease(attributes);
    CFRelease(font_size);
    CFRelease(font_style_name);
    CFRelease(font_family_name);

    return font;
}

static CGPoint bar_align_line(struct bar *bar, struct bar_line line, int align_x, int align_y)
{
    float x = 0, y = 0;

    if (align_x == ALIGN_NONE) {
        x = CGContextGetTextPosition(bar->context).x;
    } else if (align_x == ALIGN_LEFT) {
        x = 20;
    } else if (align_x == ALIGN_CENTER) {
        x = (bar->frame.size.width / 2) - (line.bounds.size.width  / 2);
    } else if (align_x == ALIGN_RIGHT) {
        x = bar->frame.size.width - line.bounds.size.width - 20;
    }

    if (align_y == ALIGN_NONE) {
        y = CGContextGetTextPosition(bar->context).y;
    } else if (align_y == ALIGN_TOP) {
        y = bar->frame.size.height;
    } else if (align_y == ALIGN_CENTER) {
        y = (bar->frame.size.height / 2) - ((line.ascent - line.descent) / 2);
    } else if (align_y == ALIGN_BOTTOM) {
        y = line.descent;
    }

    return (CGPoint) { x, y };
}

static void bar_destroy_line(struct bar_line line);
static struct bar_line bar_prepare_line(CTFontRef font, char *cstring, struct rgba_color color);

static void bar_draw_line(struct bar *bar, struct bar_line line, float x, float y)
{
    CGContextSetRGBFillColor(bar->context, line.color.r, line.color.g, line.color.b, line.color.a);
    CGContextSetTextPosition(bar->context, x, y);
    CTLineDraw(line.line, bar->context);
}

static void bar_draw_right_status(struct bar *bar, char *text, struct rgba_color color,
                                  int *right_x, bool *has_right_item)
{
    if (*has_right_item) {
        const CGFloat separator_margin = 7.0;
        struct bar_line separator = bar_prepare_line(
            g_bar_manager.t_font, "|", rgba_color_from_hex(0xff666666));
        *right_x -= separator_margin;
        CGPoint separator_position = bar_align_line(bar, separator, ALIGN_RIGHT, ALIGN_CENTER);
        separator_position.x = *right_x - separator.bounds.size.width;
        bar_draw_line(bar, separator, separator_position.x, separator_position.y);
        *right_x = separator_position.x - separator_margin;
        bar_destroy_line(separator);
    }

    struct bar_line line = bar_prepare_line(g_bar_manager.t_font, text, color);
    CGPoint position = bar_align_line(bar, line, ALIGN_RIGHT, ALIGN_CENTER);
    position.x = *right_x - line.bounds.size.width;
    bar_draw_line(bar, line, position.x, position.y);
    *right_x = position.x;
    *has_right_item = true;
    bar_destroy_line(line);
}

static CGFloat bar_draw_space(struct bar *bar, struct bar_line space_line, CGFloat x,
                              bool focused)
{
    const CGFloat horizontal_padding = 10.0;
    CGFloat width = ceil(space_line.bounds.size.width) + horizontal_padding * 2.0;
    struct rgba_color background = rgba_color_from_hex(focused ? 0xff285577 : 0xff222222);
    struct rgba_color border = rgba_color_from_hex(focused ? 0xff4c7899 : 0xff333333);
    CGRect box = CGRectMake(x, 0, width, bar->frame.size.height);

    CGContextSetRGBFillColor(bar->context, background.r, background.g, background.b, background.a);
    CGContextFillRect(bar->context, box);
    CGContextSetRGBStrokeColor(bar->context, border.r, border.g, border.b, border.a);
    CGContextSetLineWidth(bar->context, 1.0);
    CGContextStrokeRect(bar->context, CGRectInset(box, 0.5, 0.5));

    if (focused) space_line.color = rgba_color_from_hex(0xffffffff);
    CGPoint text_position = bar_align_line(bar, space_line, ALIGN_NONE, ALIGN_CENTER);
    bar_draw_line(bar, space_line, x + horizontal_padding, text_position.y);
    return width;
}

static void bar_destroy_line(struct bar_line line)
{
    CFRelease(line.line);
}

static struct bar_line bar_prepare_line(CTFontRef font, char *cstring, struct rgba_color color)
{
    const void *keys[] = { kCTFontAttributeName, kCTForegroundColorFromContextAttributeName };
    const void *values[] = { font, kCFBooleanTrue };
    CFDictionaryRef attributes = CFDictionaryCreate(NULL, keys, values, array_count(keys), &kCFTypeDictionaryKeyCallBacks, &kCFTypeDictionaryValueCallBacks);
    CFStringRef string = CFStringCreateWithCString(NULL, cstring, kCFStringEncodingUTF8);
    CFAttributedStringRef attr_string = CFAttributedStringCreate(NULL, string, attributes);
    CTLineRef line = CTLineCreateWithAttributedString(attr_string);

    CGFloat ascent, descent;
    CTLineGetTypographicBounds(line, &ascent, &descent, NULL);
    CGRect bounds = CTLineGetBoundsWithOptions(line, kCTLineBoundsUseGlyphPathBounds);

    CFRelease(string);
    CFRelease(attributes);
    CFRelease(attr_string);

    return (struct bar_line) {
        .line = line,
        .ascent = ascent,
        .descent = descent,
        .bounds = bounds,
        .color = color
    };
}

#pragma clang diagnostic push
#pragma clang diagnostic ignored "-Wdeprecated-declarations"
static char * focused_window_title()
{
    ProcessSerialNumber psn = {};
    _SLPSGetFrontProcess(&psn);

    pid_t pid;
    GetProcessPID(&psn, &pid);

    AXUIElementRef application_ref = AXUIElementCreateApplication(pid);
    if (!application_ref)
        return NULL;

    CFTypeRef window_ref = NULL;
    AXUIElementCopyAttributeValue(application_ref, kAXFocusedWindowAttribute, &window_ref);
    if (!window_ref) {
        CFRelease(application_ref);
        return NULL;
    }

    char *title = NULL;
    CFTypeRef value = NULL;
    AXUIElementCopyAttributeValue(window_ref, kAXTitleAttribute, &value);
    if (value) {
        title = cfstring_copy(value);
        CFRelease(value);
    }

    CFRelease(window_ref);
    CFRelease(application_ref);

    return title;
}
#pragma clang diagnostic pop

static int mission_control_index(uint64_t sid)
{
    uint64_t result = 0;
    int desktop_cnt = 1;

    CFArrayRef display_spaces_ref = SLSCopyManagedDisplaySpaces(g_connection);
    int display_spaces_count = CFArrayGetCount(display_spaces_ref);

    for (int i = 0; i < display_spaces_count; ++i) {
        CFDictionaryRef display_ref = CFArrayGetValueAtIndex(display_spaces_ref, i);
        CFArrayRef spaces_ref = CFDictionaryGetValue(display_ref, CFSTR("Spaces"));
        int spaces_count = CFArrayGetCount(spaces_ref);

        for (int j = 0; j < spaces_count; ++j) {
            CFDictionaryRef space_ref = CFArrayGetValueAtIndex(spaces_ref, j);
            CFNumberRef sid_ref = CFDictionaryGetValue(space_ref, CFSTR("id64"));
            CFNumberGetValue(sid_ref, CFNumberGetType(sid_ref), &result);
            if (sid == result) goto out;

            ++desktop_cnt;
        }
    }

    desktop_cnt = 0;
    out:
    CFRelease(display_spaces_ref);
    return desktop_cnt;
}

void bar_refresh(struct bar *bar)
{
    if (!bar || !bar->context) return;
    SLSDisableUpdate(g_connection);
    CGContextClearRect(bar->context, bar->frame);
    CGContextSetRGBFillColor(bar->context, g_bar_manager.background_color.r, g_bar_manager.background_color.g, g_bar_manager.background_color.b, g_bar_manager.background_color.a);
    CGContextFillRect(bar->context, bar->frame);
    CGContextStrokePath(bar->context);

    //
    // BAR LEFT
    //

    int bar_left_final_item_x = g_bar_manager.padding_left;
    if (g_bar_manager.spaces) {
      int space_count;

      if (g_bar_manager.spaces_for_all_displays) {
	uint32_t display_count = display_manager_active_display_count();
	for (uint32_t d_index = 1; d_index <= display_count; d_index++)
	  {
	    uint32_t did = display_manager_arrangement_display_id(d_index);
	    uint64_t *space_list = display_space_list(did, &space_count);

	    uint64_t sid = display_space_id(did);

	    for (int i = 0; i < space_count; ++i) {
	      int index = mission_control_index(space_list[i]) - 1;

	      struct bar_line space_line = index >= buf_len(g_bar_manager.space_icon_strip)
		? g_bar_manager.space_icon
		: g_bar_manager.space_icon_strip[index];
	      bar_left_final_item_x += bar_draw_space(
		bar, space_line, bar_left_final_item_x, sid == space_list[i]);
	    }

	    if ((d_index < display_count) && g_bar_manager.display_separator) {
	      struct bar_line display_separator_icon = g_bar_manager.display_separator_icon;
	      CGPoint s_pos = bar_align_line(bar, display_separator_icon, 0, ALIGN_CENTER);
	      s_pos.x = bar_left_final_item_x;
	      bar_left_final_item_x = s_pos.x + g_bar_manager.spacing_left;
	      bar_draw_line(bar, display_separator_icon, s_pos.x, s_pos.y);
	    }

	    free(space_list);
	  }
      } else {
	uint64_t *space_list = display_space_list(bar->did, &space_count);
	if (space_list) {
	  uint64_t sid = display_space_id(bar->did);

	  for (int i = 0; i < space_count; ++i) {
	    int index = mission_control_index(space_list[i]) - 1;

	    struct bar_line space_line = index >= buf_len(g_bar_manager.space_icon_strip)
	      ? g_bar_manager.space_icon
	      : g_bar_manager.space_icon_strip[index];
	    bar_left_final_item_x += bar_draw_space(
	      bar, space_line, bar_left_final_item_x, sid == space_list[i]);
	  }

	  free(space_list);
	}
      }

    }

    if(g_bar_manager.left_shell_on) {
      struct bar_line lso_icon = g_bar_manager.left_shell_icon;
      lso_icon.color = g_bar_manager.left_shell_icon_color;
      CGPoint li_pos = bar_align_line(bar, lso_icon, 0, ALIGN_CENTER);
      li_pos.x = bar_left_final_item_x;
      bar_draw_line(bar, lso_icon, li_pos.x, li_pos.y);

      struct bar_line left_shell_line = bar_prepare_line(g_bar_manager.t_font, g_bar_manager.left_shell_output, g_bar_manager.foreground_color);
      CGPoint lso_pos = bar_align_line(bar, left_shell_line, ALIGN_LEFT, ALIGN_CENTER);
      lso_pos.x = li_pos.x + lso_icon.bounds.size.width + 5;

      bar_left_final_item_x = lso_pos.x + left_shell_line.bounds.size.width + g_bar_manager.spacing_left;
      bar_draw_line(bar, left_shell_line, lso_pos.x, lso_pos.y);
    }

    //
    // BAR RIGHT
    //

    // This is used to calculate overlap for the cetner bar.
    // It is updated to represent the X position of the first item, depending on what's displayed.
    int bar_right_first_item_x = bar->frame.size.width - g_bar_manager.padding_right;
    bool has_right_status = false;
    struct rgba_color normal = rgba_color_from_hex(0xffffffff);
    struct rgba_color good = rgba_color_from_hex(0xff00ff00);
    struct rgba_color bad = rgba_color_from_hex(0xffff0000);

    if (g_bar_manager.clock) {
      time_t rawtime;
      time(&rawtime);
      struct tm *timeinfo = localtime(&rawtime);
      if (timeinfo) {
        char time[255];
        strftime(time, sizeof(time), g_bar_manager._clock_format, timeinfo);
        bar_draw_right_status(bar, time, rgba_color_from_hex(0xffffffff),
                              &bar_right_first_item_x, &has_right_status);
      }
    }

    if (g_bar_manager.load) {
      double load = 0.0;
      char load_text[64];
      struct rgba_color load_color = bad;
      if (status_load_average(&load)) {
        load_color = load < 5.0 ? normal : bad;
        snprintf(load_text, sizeof(load_text), "Hot Loads: %.2f", load);
      } else {
        snprintf(load_text, sizeof(load_text), "Hot Loads: n/a");
      }
      bar_draw_right_status(bar, load_text, load_color,
                            &bar_right_first_item_x, &has_right_status);
    }

    if (g_bar_manager.power) {
      bool charging = false;
      uint32_t current_capacity_mah = 0;
      uint32_t design_capacity_mah = 0;
      if (status_battery(&current_capacity_mah, &design_capacity_mah, &charging)) {
        char batt[255];
        unsigned int percent = (unsigned int) ((double) current_capacity_mah /
                                                (double) design_capacity_mah * 100.0);
        if (percent > 100) percent = 100;
        struct rgba_color battery_color = charging ? good : (percent > 30 ? normal : bad);
        snprintf(batt, sizeof(batt), "Fairy Dust: %u%% %s", percent, charging ? "AC" : "BAT");
        bar_draw_right_status(bar, batt, battery_color,
                              &bar_right_first_item_x, &has_right_status);
      }
    }

    if (g_bar_manager.network) {
      char address[INET_ADDRSTRLEN];
      char network_text[128];
      bool connected = status_local_ip(address, sizeof(address));
      if (connected) {
        snprintf(network_text, sizeof(network_text), "Leaked IP: %s", address);
      } else {
        snprintf(network_text, sizeof(network_text), "Internet: down");
      }
      bar_draw_right_status(bar, network_text, connected ? good : bad,
                            &bar_right_first_item_x, &has_right_status);
    }

    if (g_bar_manager.disk) {
      uint64_t available_bytes = 0;
      char disk_text[96];
      bool available = status_disk_available(&available_bytes);
      if (available) {
        double available_gib = (double) available_bytes / (1024.0 * 1024.0 * 1024.0);
        snprintf(disk_text, sizeof(disk_text), "Homework Folder: %.1f GiB", available_gib);
      } else {
        snprintf(disk_text, sizeof(disk_text), "Homework Folder: n/a");
      }
      bar_draw_right_status(bar, disk_text, available ? normal : bad,
                            &bar_right_first_item_x, &has_right_status);
    }

    if (g_bar_manager.cpu_temperature) {
      double temperature = 0.0;
      char temperature_text[64];
      struct rgba_color temperature_color = bad;
      if (status_cpu_temperature(&temperature)) {
        temperature_color = temperature < 75.0 ? normal : bad;
        snprintf(temperature_text, sizeof(temperature_text), "Coffee: %.0f °C", temperature);
      } else {
        snprintf(temperature_text, sizeof(temperature_text), "Coffee: n/a");
      }
      bar_draw_right_status(bar, temperature_text, temperature_color,
                            &bar_right_first_item_x, &has_right_status);
    }

    if (g_bar_manager.dnd) {
      bool dnd = getDoNotDisturb();
      if (dnd) {
	struct bar_line dnd_icon = g_bar_manager.dnd_icon;
	dnd_icon.color = g_bar_manager.dnd_icon_color;
	CGPoint di_pos = bar_align_line(bar, dnd_icon, 0, ALIGN_CENTER);
	di_pos.x = bar_right_first_item_x - dnd_icon.bounds.size.width;
	bar_right_first_item_x = di_pos.x - g_bar_manager.spacing_right;

	bar_draw_line(bar, dnd_icon, di_pos.x, di_pos.y);
      }
    }

    if(g_bar_manager.right_shell_on) {
      struct bar_line right_shell_line = bar_prepare_line(g_bar_manager.t_font, g_bar_manager.right_shell_output, g_bar_manager.foreground_color);
      CGPoint rso_pos = bar_align_line(bar, right_shell_line, ALIGN_RIGHT, ALIGN_CENTER);
      rso_pos.x = bar_right_first_item_x - right_shell_line.bounds.size.width;
      bar_draw_line(bar, right_shell_line, rso_pos.x, rso_pos.y);

      struct bar_line rso_icon = g_bar_manager.right_shell_icon;
      rso_icon.color = g_bar_manager.right_shell_icon_color;
      CGPoint ri_pos = bar_align_line(bar, rso_icon, 0, ALIGN_CENTER);
      ri_pos.x = rso_pos.x - rso_icon.bounds.size.width - 5;
      bar_right_first_item_x = ri_pos.x - g_bar_manager.spacing_right;

      bar_draw_line(bar, rso_icon, ri_pos.x, ri_pos.y);
    }


    // BAR CENTER
    if (g_bar_manager.title) {
      char *title = focused_window_title();
      if (title) {
        int overlap_right = 0;

        struct bar_line title_line = bar_prepare_line(g_bar_manager.t_font, title, g_bar_manager.foreground_color);
        CGPoint pos = bar_align_line(bar, title_line, ALIGN_CENTER, ALIGN_CENTER);

        if (bar_left_final_item_x >= pos.x) {
	  pos.x = bar_left_final_item_x + 100;
	}

        if (bar_right_first_item_x <= (pos.x + title_line.bounds.size.width)) {
	  overlap_right = (pos.x + title_line.bounds.size.width) - bar_right_first_item_x;
	}

	if (overlap_right > 0) {
	  int truncated_width = (int)title_line.bounds.size.width - (overlap_right + 100);
	  if (truncated_width > 0) {
	    CTLineRef truncated_line = CTLineCreateTruncatedLine(title_line.line, truncated_width, kCTLineTruncationEnd, NULL);
	    CFRelease(title_line.line);
	    title_line.line = truncated_line;
	  } else {
	    goto free_title;
	  }
	}

	bar_draw_line(bar, title_line, pos.x, pos.y);
      free_title:
	bar_destroy_line(title_line);
	free(title);
      }
    }


    if (g_bar_manager.center_shell_on) {
        int overlap_right = 0;

	struct bar_line center_shell_line = bar_prepare_line(g_bar_manager.t_font, g_bar_manager.center_shell_output, g_bar_manager.foreground_color);
	CGPoint pos = bar_align_line(bar, center_shell_line, ALIGN_CENTER, ALIGN_CENTER);

        if (bar_left_final_item_x >= pos.x) {
	  pos.x = bar_left_final_item_x + 100;
	}

        if (bar_right_first_item_x <= (pos.x + center_shell_line.bounds.size.width)) {
	  overlap_right = (pos.x + center_shell_line.bounds.size.width) - bar_right_first_item_x;
	}

	if (overlap_right > 0) {
	  int truncated_width = (int)center_shell_line.bounds.size.width - (overlap_right + 100);
	  if (truncated_width > 0) {
	    CTLineRef truncated_line = CTLineCreateTruncatedLine(center_shell_line.line, truncated_width, kCTLineTruncationEnd, NULL);
	    CFRelease(center_shell_line.line);
	    center_shell_line.line = truncated_line;
	  } else {
	    goto destroy_center;
	  }
	}

	bar_draw_line(bar, center_shell_line, pos.x, pos.y);
    destroy_center:
	bar_destroy_line(center_shell_line);
    }


    CGContextFlush(bar->context);
    SLSReenableUpdate(g_connection);
}

static CGPoint bar_create_frame(struct bar *bar, CFTypeRef *frame_region)
{
    CGRect bounds = display_bounds(bar->did);
    CGPoint origin = bounds.origin;

    if (!display_manager_menu_bar_hidden()) {
      CGRect menu = display_manager_menu_bar_rect(bar->did);
      origin.y   += menu.size.height;
    }

    char *btm = "bottom";
    CGFloat display_bottom = CGRectGetMaxY(bounds);
    if (strcmp(g_bar_manager.position, btm) == 0) {
      origin.y = display_bottom - g_bar_manager.height;
    }

    bar->frame = (CGRect) {{0, 0},{bounds.size.width, g_bar_manager.height}};
    CGSNewRegionWithRect(&bar->frame, frame_region);

    return origin;
}

void bar_set_visible(struct bar *bar, bool visible)
{
    if (visible) {
        bar_resize(bar);
        SLSSetWindowAlpha(g_connection, bar->id, 1.0f);
        SLSOrderWindow(g_connection, bar->id, 1, bar->id);
        return;
    }

    CGRect empty_frame = CGRectZero;
    CFTypeRef empty_region;
    CGSNewRegionWithRect(&empty_frame, &empty_region);
    SLSSetWindowAlpha(g_connection, bar->id, 0.0f);
    SLSOrderWindow(g_connection, bar->id, -1, 0);
    SLSSetWindowShape(g_connection, bar->id, 0, 0, empty_region);
    CFRelease(empty_region);
}

void bar_resize(struct bar *bar)
{
    CFTypeRef frame_region;
    CGPoint origin = bar_create_frame(bar, &frame_region);

    SLSSetWindowShape(g_connection, bar->id, origin.x, origin.y, frame_region);
    bar_refresh(bar);
    CFRelease(frame_region);
}

struct bar *bar_create(uint32_t did)
{
    struct bar *bar = malloc(sizeof(struct bar));
    memset(bar, 0, sizeof(struct bar));
    bar->did = did;
    bar->visible = false;

    uint32_t set_tags[2] = {
        kCGSStickyTagBit |
        kCGSModalWindowTagBit |
        kCGSDisableShadowTagBit |
        kCGSHighQualityResamplingTagBit |
        kCGSIgnoreForExposeTagBit
    };
    // workaround: `kCGSDisableShadowTagBit` makes spacebar only show on one space on macOS 12, so we remove it
    if (__builtin_available(macOS 12.0, *)) {
      set_tags[0] =
        kCGSStickyTagBit |
        kCGSModalWindowTagBit |
        kCGSHighQualityResamplingTagBit |
        kCGSIgnoreForExposeTagBit;
    }

    uint32_t clear_tags[2] = { 0, 0 };
    *((int8_t *)(clear_tags) + 0x5) = 0x20;

    CFTypeRef frame_region;
    CGPoint origin = bar_create_frame(bar, &frame_region);

    SLSNewWindow(g_connection, 2, origin.x, origin.y, frame_region, &bar->id);
    CFRelease(frame_region);

    SLSSetWindowResolution(g_connection, bar->id, 2.0f);
    SLSSetWindowTags(g_connection, bar->id, set_tags, 64);
    SLSClearWindowTags(g_connection, bar->id, clear_tags, 64);
    SLSSetWindowOpacity(g_connection, bar->id, 0);
    SLSSetWindowAlpha(g_connection, bar->id, 0.0f);
    SLSSetMouseEventEnableFlags(g_connection, bar->id, false);
    SLSSetWindowLevel(g_connection, bar->id, CGWindowLevelForKey(9));
    bar->context = SLWindowContextCreate(g_connection, bar->id, 0);

    // workaround: disable shadow on macOS 12
    if (__builtin_available(macOS 12.0, *)) {
      CFIndex shadow_density = 0;
      CFNumberRef shadow_density_cf = CFNumberCreate(kCFAllocatorDefault, kCFNumberCFIndexType, &shadow_density);
      const void *keys[1] = { CFSTR("com.apple.WindowShadowDensity") };
      const void *values[1] = {  shadow_density_cf };
      CFDictionaryRef shadow_props_cf = CFDictionaryCreate(NULL, keys, values, 1, &kCFTypeDictionaryKeyCallBacks, &kCFTypeDictionaryValueCallBacks);
      CGSWindowSetShadowProperties(bar->id, shadow_props_cf);
      CFRelease(shadow_density_cf);
      CFRelease(shadow_props_cf);
    }

    int refresh_frequency = 5;
    int shell_refresh_frequency = 5;
    bar->power_source = IOPSNotificationCreateRunLoopSource(power_handler, NULL);
    bar->refresh_timer = CFRunLoopTimerCreate(NULL, CFAbsoluteTimeGetCurrent() + refresh_frequency, refresh_frequency, 0, 0, timer_handler, NULL);
    bar->shell_refresh_timer = CFRunLoopTimerCreate(NULL, CFAbsoluteTimeGetCurrent() + shell_refresh_frequency, shell_refresh_frequency, 0, 0, shell_timer_handler, NULL);

    CFRunLoopAddSource(CFRunLoopGetMain(), bar->power_source, kCFRunLoopCommonModes);
    CFRunLoopAddTimer(CFRunLoopGetMain(), bar->refresh_timer, kCFRunLoopCommonModes);
    CFRunLoopAddTimer(CFRunLoopGetMain(), bar->shell_refresh_timer, kCFRunLoopCommonModes);

    bar_refresh(bar);

    return bar;
}

void bar_destroy(struct bar *bar)
{
    CFRunLoopRemoveSource(CFRunLoopGetMain(), bar->power_source, kCFRunLoopCommonModes);
    CFRunLoopSourceInvalidate(bar->power_source);

    CFRunLoopRemoveTimer(CFRunLoopGetMain(), bar->refresh_timer, kCFRunLoopCommonModes);
    CFRunLoopTimerInvalidate(bar->refresh_timer);

    CFRunLoopRemoveTimer(CFRunLoopGetMain(), bar->shell_refresh_timer, kCFRunLoopCommonModes);
    CFRunLoopTimerInvalidate(bar->shell_refresh_timer);

    CGContextRelease(bar->context);
    SLSReleaseWindow(g_connection, bar->id);
    free(bar);
}
