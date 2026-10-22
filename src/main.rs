#![allow(non_snake_case, deprecated, unexpected_cfgs, unsafe_op_in_unsafe_fn)]

use cocoa::appkit::{NSApplication, NSApplicationActivationPolicyAccessory};
use cocoa::base::nil;
use cocoa::foundation::NSAutoreleasePool;

mod companion_motion;
mod companion_presentation;
mod config;
mod corners;
mod decoration;
mod events;
mod layout;
mod manager;
mod mission_control;
mod model;
mod native;
mod overlay;
mod smoke;
mod spacebar;
mod window_events;
use events::{
    MANAGER, install_hotkeys, install_refresh_monitors, install_safety_refresh_timer,
    install_status_item, with_manager,
};
use manager::WindowManager;
use native::{request_accessibility_trust, show_accessibility_alert};

fn main() {
    unsafe {
        // i3osx is an event-driven UI service: its main thread does little work while idle,
        // but focus and layout events must preempt CPU-bound background work. Without an
        // explicit QoS, macOS can starve tab feedback for seconds on a saturated machine.
        let qos_result =
            libc::pthread_set_qos_class_self_np(libc::qos_class_t::QOS_CLASS_USER_INTERACTIVE, 0);
        if qos_result != 0 {
            eprintln!("i3osx: could not set main-thread user-interactive QoS ({qos_result})");
        }

        let _pool = NSAutoreleasePool::new(nil);
        let app = NSApplication::sharedApplication(nil);
        app.setActivationPolicy_(NSApplicationActivationPolicyAccessory);
        if std::env::args().any(|arg| arg == "--render-smoke") {
            let owner = model::ManagedWindow {
                pid: std::process::id() as libc::pid_t,
                bundle_id: Some("com.th0jensen.i3osx".into()),
                window_id: None,
                title: "i3osx render smoke".into(),
                frame: model::Frame {
                    width: 400.0,
                    height: 300.0,
                    ..Default::default()
                },
                element: native::AXUIElementCreateApplication(std::process::id() as libc::pid_t),
                manager_index: 0,
                decoration_only: false,
            };
            match decoration::smoke_render(&owner)
                .and_then(|_| decoration::smoke_server_motion(&owner))
            {
                Ok(()) => {
                    println!(
                        "smoke: offscreen title drawing, transparent server motion (64/64), main-blocked layer hierarchy (16/16; 8 inline + 8 idle), inactive culling, bounded overview fade/transform (or unavailable-API safe hide), interruption/exit restoration and ordering selector verified"
                    );
                    return;
                }
                Err(error) => {
                    eprintln!("i3osx: render smoke failed: {error}");
                    std::process::exit(1);
                }
            }
        }
        if std::env::args().any(|arg| {
            matches!(
                arg.as_str(),
                "--smoke-check" | "--inspect-titlebars" | "--inspect-client-windows"
            )
        }) {
            match smoke::run() {
                Ok(()) => return,
                Err(error) => {
                    eprintln!("i3osx: smoke check failed: {error}");
                    std::process::exit(1);
                }
            }
        }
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

        install_refresh_monitors();
        with_manager(|manager| {
            manager.refresh();
            eprintln!(
                "i3osx: initial scan found {} windows",
                manager.windows.len()
            );
        });
        install_status_item();
        install_hotkeys();
        install_safety_refresh_timer();
        eprintln!(
            "i3osx: running; use Hyper-Left/Right, Hyper-V/H/T, Hyper-Enter, Hyper-F, or click tabs"
        );

        app.run();
    }
}
