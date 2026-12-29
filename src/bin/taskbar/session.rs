//! Whether Windows is locked: battery reads wait until it is not (#1404).

use std::sync::atomic::{AtomicBool, Ordering};

use windows::Win32::Foundation::HWND;
use windows::Win32::System::RemoteDesktop::{
    NOTIFY_FOR_THIS_SESSION, WTS_CURRENT_SESSION, WTS_SESSIONSTATE_LOCK, WTSFreeMemory, WTSINFOEXW, WTSQuerySessionInformationW,
    WTSRegisterSessionNotification, WTSSessionInfoEx,
};
use windows::Win32::UI::WindowsAndMessaging::{WTS_SESSION_LOCK, WTS_SESSION_UNLOCK};
use windows::core::PWSTR;

static LOCKED: AtomicBool = AtomicBool::new(false);

pub(super) fn locked() -> bool {
    LOCKED.load(Ordering::Relaxed)
}

/// Has `WM_WTSSESSION_CHANGE` sent to `window` and notes whether Windows is locked already.
/// Without the messages it never counts as locked, as nothing would tell when the lock ends.
pub(super) fn watch(window: HWND) {
    match unsafe { WTSRegisterSessionNotification(window, NOTIFY_FOR_THIS_SESSION) } {
        Ok(()) => LOCKED.store(is_locked(), Ordering::Relaxed),
        Err(e) => batteryhub::applog::line(&format!("cannot tell when Windows is locked: {e}")),
    }
}

/// Notes what a `WM_WTSSESSION_CHANGE` says. False when it is not about the lock.
pub(super) fn note(event: usize) -> bool {
    let change = lock_change(event);
    if let Some(locked) = change {
        LOCKED.store(locked, Ordering::Relaxed);
    }
    change.is_some()
}

fn lock_change(event: usize) -> Option<bool> {
    match u32::try_from(event).ok()? {
        WTS_SESSION_LOCK => Some(true),
        WTS_SESSION_UNLOCK => Some(false),
        _ => None,
    }
}

fn is_locked() -> bool {
    let mut buffer = PWSTR::null();
    let mut bytes = 0;
    if unsafe { WTSQuerySessionInformationW(None, WTS_CURRENT_SESSION, WTSSessionInfoEx, &mut buffer, &mut bytes) }.is_err() || buffer.is_null() {
        return false;
    }
    let complete = bytes as usize >= size_of::<WTSINFOEXW>();
    // SAFETY: the buffer holds a whole WTSINFOEXW, and level 1 is the only one its union has.
    let locked = complete && unsafe {
        let info = buffer.0.cast::<WTSINFOEXW>().read_unaligned();
        info.Level == 1 && info.Data.WTSInfoExLevel1.SessionFlags == WTS_SESSIONSTATE_LOCK as i32
    };
    unsafe { WTSFreeMemory(buffer.0.cast()) };
    locked
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_lock_and_unlock_change_the_lock() {
        assert_eq!(lock_change(7), Some(true));
        assert_eq!(lock_change(8), Some(false));
        assert_eq!(lock_change(1), None); // connected to the console
    }
}
