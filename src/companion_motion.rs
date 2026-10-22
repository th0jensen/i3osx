//! Translation-only WindowServer path. No AppKit objects or foreign writes here.
//! The registry lock serializes moves against removal before a panel is destroyed.
use crate::model::Frame;
use crate::native::SLSMainConnectionID;
use cocoa::foundation::NSPoint;
use core_foundation::base::{CFRelease, CFTypeRef};
use libc::c_void;
use std::collections::HashMap;
use std::sync::{LazyLock, Mutex, OnceLock};

type Create = unsafe extern "C" fn(i32) -> CFTypeRef;
type Move = unsafe extern "C" fn(CFTypeRef, u32, NSPoint);
type Commit = unsafe extern "C" fn(CFTypeRef, i32);

struct Api {
    create: Create,
    move_window: Move,
    commit: Commit,
}

#[derive(Clone, Copy)]
pub(crate) struct Surface {
    pub(crate) id: u32,
    pub(crate) dx: f64,
    pub(crate) dy: f64,
}

struct Motion {
    frame: Frame,
    ring: Surface,
    title: Option<Surface>,
    moved: bool,
}

static WINDOWS: LazyLock<Mutex<HashMap<u32, Motion>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

unsafe fn api() -> Option<&'static Api> {
    static API: OnceLock<Option<Api>> = OnceLock::new();
    API.get_or_init(|| {
        let create = libc::dlsym(libc::RTLD_DEFAULT, c"SLSTransactionCreate".as_ptr());
        let move_window = libc::dlsym(
            libc::RTLD_DEFAULT,
            c"SLSTransactionMoveWindowWithGroup".as_ptr(),
        );
        let commit = libc::dlsym(libc::RTLD_DEFAULT, c"SLSTransactionCommit".as_ptr());
        if create.is_null() || move_window.is_null() || commit.is_null() {
            eprintln!("i3osx: direct companion transactions unavailable; using AppKit tracking");
            return None;
        }
        Some(Api {
            create: std::mem::transmute::<*mut c_void, Create>(create),
            move_window: std::mem::transmute::<*mut c_void, Move>(move_window),
            commit: std::mem::transmute::<*mut c_void, Commit>(commit),
        })
    })
    .as_ref()
}

/// Only IDs obtained from our own NSPanel.windowNumber are registered as surfaces.
pub(crate) unsafe fn register(owner: u32, frame: Frame, ring: Surface, title: Option<Surface>) {
    if owner == 0
        || ring.id == 0
        || owner == ring.id
        || title.is_some_and(|s| s.id == owner || s.id == 0)
        || api().is_none()
    {
        return;
    }
    WINDOWS.lock().unwrap().insert(
        owner,
        Motion {
            frame,
            ring,
            title,
            moved: false,
        },
    );
}

pub(crate) fn remove(owner: u32, ring: u32) -> Option<Frame> {
    let mut windows = WINDOWS.lock().unwrap();
    if windows.get(&owner).is_some_and(|m| m.ring.id == ring) {
        let motion = windows.remove(&owner).unwrap();
        return motion.moved.then_some(motion.frame);
    }
    None
}

pub(crate) fn suspend(owner: u32) {
    if let Ok(mut windows) = WINDOWS.try_lock() {
        windows.remove(&owner);
    }
}

/// Safe from a server callback thread: read actual owner bounds, then move only
/// our registered surfaces in one transaction. Resizes fall back to main/AppKit.
pub(crate) unsafe fn follow(owner: u32) -> bool {
    let Ok(mut windows) = WINDOWS.try_lock() else {
        return false;
    };
    let Some(motion) = windows.get_mut(&owner) else {
        return false;
    };
    let Some(frame) = crate::window_events::live_bounds(owner) else {
        return false;
    };
    if !translation_only(motion.frame, frame) {
        return false;
    }
    if (motion.frame.x - frame.x).abs() <= 0.01 && (motion.frame.y - frame.y).abs() <= 0.01 {
        return true;
    }
    if !move_surfaces(frame, motion.ring, motion.title, false) {
        return false;
    }
    motion.frame = frame;
    motion.moved = true;
    true
}

unsafe fn move_surfaces(
    frame: Frame,
    ring: Surface,
    title: Option<Surface>,
    synchronous: bool,
) -> bool {
    let Some(api) = api() else {
        return false;
    };
    let transaction = (api.create)(SLSMainConnectionID());
    if transaction.is_null() {
        return false;
    }
    for surface in Some(ring).into_iter().chain(title) {
        (api.move_window)(
            transaction,
            surface.id,
            NSPoint::new(frame.x + surface.dx, frame.y + surface.dy),
        );
    }
    (api.commit)(transaction, i32::from(synchronous));
    CFRelease(transaction);
    true
}

fn translation_only(old: Frame, new: Frame) -> bool {
    (old.width - new.width).abs() <= 0.01 && (old.height - new.height).abs() <= 0.01
}

/// Exercise the production transaction path off main, using only offscreen panels
/// created by the smoke process. Public server snapshots check both surface IDs.
pub(crate) unsafe fn smoke_pair(
    base: Frame,
    ring: Surface,
    title: Surface,
) -> Result<Frame, String> {
    std::thread::spawn(move || unsafe {
        let _pool = crate::native::AutoreleasePoolGuard::new();
        let mut last = base;
        for step in 0..64 {
            let frame = Frame {
                x: base.x + if step % 2 == 0 { 1200.0 } else { -800.0 },
                y: base.y + (step % 5) as f64 * 50.0,
                ..base
            };
            if !move_surfaces(frame, ring, Some(title), true) {
                return Err("direct companion transaction unavailable".into());
            }
            for surface in [ring, title] {
                let actual =
                    own_server_origin(surface.id).ok_or("offscreen server panel missing")?;
                if (actual.0 - frame.x - surface.dx).abs() > 0.51
                    || (actual.1 - frame.y - surface.dy).abs() > 0.51
                {
                    return Err(format!("direct companion position diverged at step {step}: actual=({:.2},{:.2}) expected=({:.2},{:.2})", actual.0, actual.1, frame.x + surface.dx, frame.y + surface.dy));
                }
            }
            last = frame;
        }
        Ok(last)
    })
    .join()
    .map_err(|_| "offscreen motion worker panicked".to_string())?
}

pub(crate) unsafe fn smoke_position(
    frame: Frame,
    ring: Surface,
    title: Surface,
) -> Result<(), String> {
    for surface in [ring, title] {
        let actual = own_server_origin(surface.id).ok_or("offscreen server panel missing")?;
        if (actual.0 - frame.x - surface.dx).abs() > 0.51
            || (actual.1 - frame.y - surface.dy).abs() > 0.51
        {
            return Err("AppKit did not reconcile the last direct server position".into());
        }
    }
    Ok(())
}

unsafe fn own_server_origin(window: u32) -> Option<(f64, f64)> {
    use cocoa::base::{id, nil};
    use cocoa::foundation::NSString;
    use objc::{msg_send, sel, sel_impl};
    let list = crate::native::CGWindowListCopyWindowInfo(1 << 3, window);
    if list.is_null() {
        return None;
    }
    let result = if crate::native::CFArrayGetCount(list) > 0 {
        let info = crate::native::CFArrayGetValueAtIndex(list, 0) as id;
        let key = NSString::alloc(nil).init_str("kCGWindowBounds");
        let bounds: id = msg_send![info, objectForKey: key];
        let _: () = msg_send![key, release];
        if bounds == nil {
            None
        } else {
            let coordinate = |name| {
                let key = NSString::alloc(nil).init_str(name);
                let value: id = msg_send![bounds, objectForKey: key];
                let _: () = msg_send![key, release];
                if value == nil {
                    None
                } else {
                    Some(msg_send![value, doubleValue])
                }
            };
            coordinate("X").zip(coordinate("Y"))
        }
    } else {
        None
    };
    CFRelease(list as CFTypeRef);
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn stale_panel_removal_preserves_its_replacement_and_last_server_frame() {
        let owner = u32::MAX - 10;
        let frame = Frame {
            x: 2000.0,
            y: -500.0,
            width: 700.0,
            height: 400.0,
        };
        WINDOWS.lock().unwrap().insert(
            owner,
            Motion {
                frame,
                ring: Surface {
                    id: 42,
                    dx: -2.0,
                    dy: -24.0,
                },
                title: None,
                moved: true,
            },
        );
        assert!(remove(owner, 41).is_none());
        assert!(WINDOWS.lock().unwrap().contains_key(&owner));
        let last = remove(owner, 42).unwrap();
        assert_eq!((last.x, last.y), (frame.x, frame.y));
        assert!(!WINDOWS.lock().unwrap().contains_key(&owner));
    }
    #[test]
    fn translations_allow_large_reversals_but_resizes_require_appkit() {
        let old = Frame {
            x: -1000.0,
            y: 200.0,
            width: 700.0,
            height: 400.0,
        };
        assert!(translation_only(
            old,
            Frame {
                x: 2500.0,
                y: -500.0,
                ..old
            }
        ));
        assert!(!translation_only(
            old,
            Frame {
                width: 701.0,
                ..old
            }
        ));
        assert!(!translation_only(
            old,
            Frame {
                height: 400.5,
                ..old
            }
        ));
    }
}
