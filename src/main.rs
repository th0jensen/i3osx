#![allow(non_snake_case, deprecated, unexpected_cfgs, unsafe_op_in_unsafe_fn)]

use cocoa::appkit::{NSApplication, NSApplicationActivationPolicyAccessory};
use cocoa::base::nil;
use cocoa::foundation::NSAutoreleasePool;

mod config;
mod events;
mod layout;
mod manager;
mod model;
mod native;
mod overlay;
mod screensaver;
mod spacebar;
use events::{
    MANAGER, install_hotkeys, install_refresh_monitors, install_safety_refresh_timer,
    install_status_item, schedule_refresh_after, with_manager,
};
use manager::WindowManager;
use native::{request_accessibility_trust, show_accessibility_alert};

fn main() {
    unsafe {
        let _pool = NSAutoreleasePool::new(nil);
        let app = NSApplication::sharedApplication(nil);
        app.setActivationPolicy_(NSApplicationActivationPolicyAccessory);
        eprintln!(
            "i3osx: launched pid={} using native Rust/Cocoa",
            std::process::id()
        );

        if !request_accessibility_trust() {
            eprintln!(
                "i3osx: Accessibility permission is not granted; macOS should show a permission prompt"
            );
            show_accessibility_alert();
            return;
        }
        eprintln!("i3osx: Accessibility permission granted");

        let bottom_padding = spacebar::start();
        MANAGER.with(|manager| {
            *manager.borrow_mut() = Some(WindowManager::new(bottom_padding));
        });

        with_manager(|manager| {
            manager.refresh();
            eprintln!(
                "i3osx: initial scan found {} windows",
                manager.windows.len()
            );
        });
        install_status_item();
        install_hotkeys();
        with_manager(|manager| {
            if manager.screensaver.configured() {
                screensaver::install_input_tap();
            }
        });
        screensaver::install_timer();
        install_refresh_monitors();
        install_safety_refresh_timer();
        schedule_refresh_after(0.25);
        schedule_refresh_after(1.0);
        schedule_refresh_after(3.0);
        eprintln!(
            "i3osx: running; use Hyper-Left/Right, Hyper-V/H/T, Hyper-Enter, Hyper-F, or click tabs"
        );

        app.run();
    }
}
