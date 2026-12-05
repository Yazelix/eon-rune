//! A launch by Launch Services (the Dock, Finder, `open`): checking for a window server
//! session before AppKit starts, and the scheduling role the task holds while it launches.
//!
//! `NSApplication.shared` owns the process's WindowServer / Launch Services check-in on the
//! main thread. Pre-AppKit background threads calling CoreGraphics (`CGSessionCopyCurrentDictionary`),
//! AppKit (`NSImage`), or CoreText (`CTFontCreateUIFontForLanguage`) can open an off-main
//! SkyLight connection or initialize AppKit subsystems concurrently with `NSApplication.shared`,
//! causing Launch Services / CPS registration to fail so the app never becomes active.
//! `begin` therefore spawns no background threads and verifies the window server session
//! synchronously on the main thread before `NSApplication.shared`.
//!
//! macOS keeps an app Launch Services started in the role "default" (not known to be in
//! front) until AppKit has registered it as the front app, some 30,000 µs into
//! `NSApplication.shared`: until then its threads run on efficiency cores, and the performance
//! cores then start from their lowest clock. An app that takes activation at launch asks for the
//! foreground role itself as it starts, and gives it back if it isn't the active app once it
//! has launched (`open -g`, `open -j`, another app clicked meanwhile).

#![allow(unsafe_code)]

use std::ffi::c_void;
use std::sync::atomic::{AtomicI32, Ordering};
use std::time::Duration;

/// `task_role_t` of `<mach/task_policy.h>`.
pub(super) const TASK_FOREGROUND_APPLICATION: i32 = 1;
pub(super) const TASK_DEFAULT_APPLICATION: i32 = 7;
const TASK_CATEGORY_POLICY: u32 = 1;
/// `AU_SESSION_FLAG_HAS_GRAPHIC_ACCESS` of `<bsm/audit_session.h>`.
const HAS_GRAPHIC_ACCESS: u64 = 0x0010;
const NO_SESSION: &str = "event loop: no window server session (no one is logged in to this Mac)";

const UNRAISED: i32 = i32::MIN;
/// The role the task had before `begin` raised it; `UNRAISED` when it didn't, or gave it back.
static RAISED_FROM: AtomicI32 = AtomicI32::new(UNRAISED);

/// `struct auditinfo_addr` of `<bsm/audit.h>`.
#[repr(C)]
struct AuditInfo { auid: u32, mask: [u32; 2], port: i32, kind: u32, addr: [u32; 4], asid: i32, flags: u64 }

unsafe extern "C" {
    static mach_task_self_: u32;
    fn task_policy_set(task: u32, flavor: u32, info: *const i32, count: u32) -> i32;
    fn task_policy_get(task: u32, flavor: u32, info: *mut i32, count: *mut u32, get_default: *mut i32) -> i32;
    fn getaudit_addr(info: *mut AuditInfo, length: i32) -> i32;
}
#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGSessionCopyCurrentDictionary() -> *const c_void;
}
#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRelease(cf: *const c_void);
}

/// What `begin` found before `NSApplication.shared` starts.
pub(crate) struct Beside {
    role: Option<i32>,
}

impl Beside {
    /// Whether the first window is made in `applicationWillFinishLaunching:` (`early_window`).
    pub(crate) fn window_before_launch(&self) -> bool {
        early_window(self.role, std::env::var_os("RUNE_WINDOW_AFTER_LAUNCH").is_some())
    }
}

/// As the event loop starts, before `NSApplication.shared`. `Err` when there is no window
/// server session to launch in. `takes_activation`: the app comes to the front as it launches
/// (not an accessory app, not a tool's inactive launch). `RUNE_LAUNCH_PLAIN` leaves the task's
/// scheduling role alone while still checking the window server session synchronously.
pub(crate) fn begin(takes_activation: bool) -> Result<Beside, String> {
    begin_with(
        takes_activation,
        std::env::var_os("RUNE_LAUNCH_PLAIN").is_some(),
        graphic_session(),
        role(),
        window_server_session,
        || {
            if set_role(TASK_FOREGROUND_APPLICATION) {
                RAISED_FROM.store(TASK_DEFAULT_APPLICATION, Ordering::Release);
            }
        },
    )
}

/// Pure, injectable core of [`begin`]: checks the window server session synchronously on the
/// calling thread, fails with [`NO_SESSION`] without raising the role when unavailable, and
/// elevates the role only when `!plain && graphic && raises(initial, takes_activation)`.
pub(super) fn begin_with(
    takes_activation: bool,
    plain: bool,
    graphic: bool,
    initial: Option<i32>,
    check_session: impl FnOnce() -> bool,
    raise_role: impl FnOnce(),
) -> Result<Beside, String> {
    if !check_session() {
        return Err(NO_SESSION.into());
    }
    if !plain && graphic && raises(initial, takes_activation) {
        raise_role();
    }
    Ok(Beside { role: initial })
}

/// As the event loop starts, before `NSApplication.shared`. AppKit keeps each window's state
/// for the next launch (Resume) and, when it finds any, holds every window of that launch off
/// the screen until its restorer has run, after `applicationDidFinishLaunching:`: a first
/// frame handed to the window server in `applicationWillFinishLaunching:` then reaches the
/// screen 50,000 to 65,000 µs later. AppKit can't restore a Rune window (it has no restoration
/// class), so the launch ignores that state, as `-ApplePersistenceIgnoreState YES` does. A
/// registered default: the user's own setting and that argument still win.
/// `RUNE_APPKIT_RESTORES` keeps AppKit's order.
pub(crate) fn ignore_saved_windows() {
    use objc2::msg_send;
    use objc2::rc::{Retained, autoreleasepool};
    use objc2::runtime::{AnyClass, AnyObject, Bool};
    use objc2_foundation::{NSString, NSUserDefaults};
    if !ignores_saved_windows() { return; }
    autoreleasepool(|_| {
        let (Some(number), Some(dictionary)) = (AnyClass::get(c"NSNumber"), AnyClass::get(c"NSDictionary")) else { return };
        let key = NSString::from_str(IGNORE_SAVED_WINDOWS);
        // SAFETY: Foundation class methods with an object and a key; `registerDefaults:` takes
        // the dictionary they make.
        unsafe {
            let yes: Option<Retained<AnyObject>> = msg_send![number, numberWithBool: Bool::YES];
            let Some(yes) = yes else { return };
            let values: Option<Retained<AnyObject>> = msg_send![dictionary, dictionaryWithObject: &*yes, forKey: &*key];
            let Some(values) = values else { return };
            let _: () = msg_send![&*NSUserDefaults::standardUserDefaults(), registerDefaults: &*values];
        }
    });
}

/// Whether Rune keeps AppKit's window restoration out of the app (not under `RUNE_APPKIT_RESTORES`).
pub(crate) fn ignores_saved_windows() -> bool {
    static IGNORES: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *IGNORES.get_or_init(|| std::env::var_os("RUNE_APPKIT_RESTORES").is_none())
}

/// The default AppKit reads before it looks for saved window state.
pub(super) const IGNORE_SAVED_WINDOWS: &str = "ApplePersistenceIgnoreState";

/// Each turn of the event loop. Once AppKit has launched the app, a role `begin` raised is
/// looked at again a second later, when AppKit knows whether the app is the active one.
pub(crate) fn settle() {
    if RAISED_FROM.load(Ordering::Relaxed) == UNRAISED || super::launching() { return; }
    let from = RAISED_FROM.swap(UNRAISED, Ordering::AcqRel);
    if from == UNRAISED { return; }
    std::thread::Builder::new().name("rune-launch-role".into()).spawn(move || {
        std::thread::sleep(Duration::from_secs(1));
        if let Some(role) = gives_back(from, active(), role()) { set_role(role); }
    }).ok();
}

/// Only a Launch Services launch (role default, a heuristic) makes its window during the launch:
/// in an exec'd process the window server may name it front before AppKit takes that activation.
pub(super) fn early_window(role: Option<i32>, after_launch: bool) -> bool { !after_launch && role == Some(TASK_DEFAULT_APPLICATION) }

/// Whether a launching task in `role` asks for the foreground role: only an app Launch
/// Services started that the system hasn't placed yet, and that comes to the front.
pub(super) fn raises(role: Option<i32>, takes_activation: bool) -> bool {
    takes_activation && role == Some(TASK_DEFAULT_APPLICATION)
}

/// The role to go back to after the launch, if any: the one the task had, when the app isn't
/// the active one and the system hasn't given the task another role since.
pub(super) fn gives_back(from: i32, active: bool, now: Option<i32>) -> Option<i32> {
    (!active && now == Some(TASK_FOREGROUND_APPLICATION)).then_some(from)
}

pub(super) fn role() -> Option<i32> {
    let (mut role, mut count, mut default) = (0i32, 1u32, 0i32);
    // SAFETY: this task's own port; one integer out, as `TASK_CATEGORY_POLICY_COUNT` says.
    let result = unsafe { task_policy_get(mach_task_self_, TASK_CATEGORY_POLICY, &mut role, &mut count, &mut default) };
    (result == 0).then_some(role)
}

pub(super) fn set_role(role: i32) -> bool {
    // SAFETY: this task's own port; one integer in. macOS lets a task set its own role.
    unsafe { task_policy_set(mach_task_self_, TASK_CATEGORY_POLICY, &role, 1) == 0 }
}

/// Whether the process is in a login session with a screen (the audit session's flag).
fn graphic_session() -> bool {
    let mut info = AuditInfo { auid: 0, mask: [0; 2], port: 0, kind: 0, addr: [0; 4], asid: 0, flags: 0 };
    // SAFETY: the kernel fills the struct, whose size is passed.
    unsafe { getaudit_addr(&mut info, std::mem::size_of::<AuditInfo>() as i32) == 0 && info.flags & HAS_GRAPHIC_ACCESS != 0 }
}

/// Whether this process can reach the window server. Over ssh to a Mac no one is logged in to,
/// AppKit starts but never finishes launching, so the app would wait forever.
fn window_server_session() -> bool {
    // SAFETY: a Copy-rule CF function; a non-null result is released exactly once.
    unsafe {
        let session = CGSessionCopyCurrentDictionary();
        if session.is_null() { return false; }
        CFRelease(session);
    }
    true
}

/// Whether the app is the active one. `NSRunningApplication` answers on any thread.
fn active() -> bool {
    use objc2::msg_send;
    use objc2::runtime::{AnyClass, AnyObject, Bool};
    // SAFETY: a class method and a property read.
    unsafe {
        let Some(running) = AnyClass::get(c"NSRunningApplication") else { return true };
        let current: *const AnyObject = msg_send![running, currentApplication];
        if current.is_null() { return true; }
        let active: Bool = msg_send![current, isActive];
        active.as_bool()
    }
}

#[cfg(test)]
test_group! { native =>
#[cfg(test)]
#[path = "launch_tests.rs"]
mod tests;
}
