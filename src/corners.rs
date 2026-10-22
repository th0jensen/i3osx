//! An explicitly enabled global preference experiment, independent of overlays.
//! Preserve the original property-list type, including absence, before any write.
use crate::config::{CornerMode, app_support_dir};
use cocoa::base::{id, nil};
use cocoa::foundation::{NSString, NSUInteger};
use core_foundation::base::{CFRelease, CFTypeRef};
use core_foundation::string::CFStringRef;
use objc::{class, msg_send, sel, sel_impl};
use serde::{Deserialize, Serialize};
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};

#[derive(Debug, Serialize, Deserialize)]
struct Journal {
    version: u8,
    original: Option<Vec<u8>>,
    applied: Vec<u8>,
}

pub(crate) struct CornerPreference {
    path: PathBuf,
    lock: Option<File>,
    active: bool,
    applied: Option<Vec<u8>>,
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    static kCFPreferencesAnyApplication: CFStringRef;
    static kCFPreferencesCurrentUser: CFStringRef;
    static kCFPreferencesAnyHost: CFStringRef;
    fn CFPreferencesCopyValue(
        key: CFStringRef,
        app: CFStringRef,
        user: CFStringRef,
        host: CFStringRef,
    ) -> CFTypeRef;
    fn CFPreferencesSetValue(
        key: CFStringRef,
        value: CFTypeRef,
        app: CFStringRef,
        user: CFStringRef,
        host: CFStringRef,
    );
    fn CFPreferencesSynchronize(app: CFStringRef, user: CFStringRef, host: CFStringRef) -> u8;
}

impl CornerPreference {
    pub(crate) fn new() -> Self {
        Self {
            path: app_support_dir().join("corner-preference-journal.json"),
            lock: None,
            active: false,
            applied: None,
        }
    }

    fn acquire(&mut self) -> Result<(), String> {
        if self.lock.is_some() {
            return Ok(());
        }
        fs::create_dir_all(self.path.parent().unwrap()).map_err(|e| e.to_string())?;
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(self.path.with_extension("lock"))
            .map_err(|e| e.to_string())?;
        if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            return Err("another i3osx instance owns the corner preference".into());
        }
        self.lock = Some(lock);
        Ok(())
    }

    pub(crate) unsafe fn reconcile(&mut self, mode: CornerMode, radius: f64) {
        let result = (|| {
            self.acquire()?;
            if !self.active {
                self.restore_owned()?;
            }
            if mode == CornerMode::Native {
                self.restore_owned()?;
                self.active = false;
                return Ok(());
            }
            let number: id = msg_send![class!(NSNumber), numberWithDouble: radius];
            let applied = encode(number)?;
            if self.active && self.applied.as_deref() == Some(applied.as_slice()) {
                return Ok(());
            }
            if self.active {
                self.restore_owned()?;
            }
            let original = read_value()?;
            // Preserve even a pre-existing matching value; it belongs to the user.
            let journal = Journal {
                version: 1,
                original,
                applied: applied.clone(),
            };
            write_journal(&self.path, &journal)?;
            write_value(Some(&applied))?;
            self.active = true;
            self.applied = Some(applied);
            eprintln!(
                "i3osx: experimental corner radius {radius} enabled globally; applications pick it up when reopened; no applications were restarted"
            );
            Ok::<_, String>(())
        })();
        if let Err(error) = result {
            eprintln!("i3osx: corner preference: {error}");
        }
    }

    unsafe fn restore_owned(&mut self) -> Result<(), String> {
        let contents = match fs::read(&self.path) {
            Ok(contents) => contents,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e.to_string()),
        };
        let journal: Journal = serde_json::from_slice(&contents)
            .map_err(|e| format!("invalid journal retained: {e}"))?;
        if journal.version != 1 {
            return Err("unknown journal version retained".into());
        }
        let current = read_value()?;
        if !restoration_allowed(current.as_deref(), &journal.applied) {
            return Err(format!(
                "global corner preference changed externally; leaving it untouched and retaining {}",
                self.path.display()
            ));
        }
        write_value(journal.original.as_deref())?;
        fs::remove_file(&self.path).map_err(|e| e.to_string())?;
        self.active = false;
        self.applied = None;
        eprintln!(
            "i3osx: restored the original global corner preference; existing windows may need their app reopened"
        );
        Ok(())
    }

    pub(crate) unsafe fn restore(&mut self) {
        if self.lock.is_none() {
            return;
        }
        if let Err(error) = self.restore_owned() {
            eprintln!("i3osx: corner restore: {error}");
        }
        self.active = false;
        self.lock = None;
    }
}

impl Drop for CornerPreference {
    fn drop(&mut self) {
        unsafe {
            self.restore();
        }
    }
}

fn restoration_allowed(current: Option<&[u8]>, applied: &[u8]) -> bool {
    current == Some(applied)
}

fn write_journal(path: &Path, journal: &Journal) -> Result<(), String> {
    let staging = path.with_extension("staging");
    let data = serde_json::to_vec_pretty(journal).map_err(|e| e.to_string())?;
    let mut file = File::create(&staging).map_err(|e| e.to_string())?;
    file.write_all(&data)
        .and_then(|_| file.sync_all())
        .map_err(|e| e.to_string())?;
    fs::rename(&staging, path).map_err(|e| e.to_string())?;
    File::open(path.parent().unwrap())
        .and_then(|dir| dir.sync_all())
        .map_err(|e| e.to_string())
}

unsafe fn encode(value: id) -> Result<Vec<u8>, String> {
    let data: id = msg_send![class!(NSPropertyListSerialization), dataWithPropertyList: value format: 100_u64 options: 0_u64 error: std::ptr::null_mut::<id>()];
    if data == nil {
        return Err("cannot serialize original corner preference".into());
    }
    let len: NSUInteger = msg_send![data, length];
    let bytes: *const u8 = msg_send![data, bytes];
    if bytes.is_null() {
        return Err("empty property list data".into());
    }
    Ok(std::slice::from_raw_parts(bytes, len as usize).to_vec())
}

unsafe fn read_value() -> Result<Option<Vec<u8>>, String> {
    let key = NSString::alloc(nil).init_str("NSConvolutionOverride1");
    let value = CFPreferencesCopyValue(
        key as CFStringRef,
        kCFPreferencesAnyApplication,
        kCFPreferencesCurrentUser,
        kCFPreferencesAnyHost,
    );
    let _: () = msg_send![key, release];
    if value.is_null() {
        return Ok(None);
    }
    let encoded = encode(value as id);
    CFRelease(value);
    encoded.map(Some)
}

pub(crate) unsafe fn smoke_status(mode: CornerMode, radius: f64) -> Result<String, String> {
    let path = app_support_dir().join("corner-preference-journal.json");
    if mode == CornerMode::Native {
        return Ok("native corner mode".into());
    }
    let journal: Journal = serde_json::from_slice(
        &fs::read(&path).map_err(|e| format!("corner ownership journal: {e}"))?,
    )
    .map_err(|e| e.to_string())?;
    let number: id = msg_send![class!(NSNumber), numberWithDouble:radius];
    if journal.applied != encode(number)? {
        return Err("corner journal does not match the configured radius".into());
    }
    if !restoration_allowed(read_value()?.as_deref(), &journal.applied) {
        return Err("current corner preference differs from the owned journal".into());
    }
    Ok(format!(
        "corner radius {radius} matches the durable ownership journal"
    ))
}

unsafe fn write_value(encoded: Option<&[u8]>) -> Result<(), String> {
    let value: id = if let Some(bytes) = encoded {
        let data: id = msg_send![class!(NSData), dataWithBytes: bytes.as_ptr() length: bytes.len()];
        let value: id = msg_send![class!(NSPropertyListSerialization), propertyListWithData: data options: 0_u64 format: std::ptr::null_mut::<u64>() error: std::ptr::null_mut::<id>()];
        if value == nil {
            return Err("cannot decode journal; original retained".into());
        }
        value
    } else {
        nil
    };
    let key = NSString::alloc(nil).init_str("NSConvolutionOverride1");
    CFPreferencesSetValue(
        key as CFStringRef,
        value as CFTypeRef,
        kCFPreferencesAnyApplication,
        kCFPreferencesCurrentUser,
        kCFPreferencesAnyHost,
    );
    let _: () = msg_send![key, release];
    if CFPreferencesSynchronize(
        kCFPreferencesAnyApplication,
        kCFPreferencesCurrentUser,
        kCFPreferencesAnyHost,
    ) == 0
    {
        return Err("cannot synchronize global corner preference; journal retained".into());
    }
    if read_value()?.as_deref() != encoded {
        return Err("corner preference verification failed; journal retained".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn restore_never_overwrites_an_external_edit_or_deletion() {
        assert!(restoration_allowed(Some(b"owned"), b"owned"));
        assert!(!restoration_allowed(Some(b"user"), b"owned"));
        assert!(!restoration_allowed(None, b"owned"));
    }
    #[test]
    fn journal_preserves_absence_and_original_bytes_even_if_already_square() {
        for original in [
            None,
            Some(b"float-0.5".to_vec()),
            Some(b"integer-2".to_vec()),
        ] {
            let journal = Journal {
                version: 1,
                original: original.clone(),
                applied: b"float-0.5".to_vec(),
            };
            let decoded: Journal =
                serde_json::from_slice(&serde_json::to_vec(&journal).unwrap()).unwrap();
            assert_eq!(decoded.original, original);
        }
    }
}
