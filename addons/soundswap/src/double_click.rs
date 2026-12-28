//! Native Windows fast double-click watcher for taskbar icon clicks.
//!
//! BatteryHub enforces a 300 ms `CLICK_REST` cooldown on add-on widget clicks, which drops the
//! second click of any normal-speed double-click (< 300 ms). When BatteryHub delivers the first
//! click (on `WM_LBUTTONUP`), we arm a short-lived watcher (<= 650 ms, zero global hooks, zero
//! idle CPU) that watches the primary mouse button near the click position via `GetAsyncKeyState`
//! and fires immediately when the second click completes at any speed (even 80-250 ms).
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::POINT;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, GetDoubleClickTime, VK_LBUTTON, VK_RBUTTON,
};
use windows::Win32::UI::WindowsAndMessaging::{GetCursorPos, GetSystemMetrics, SM_SWAPBUTTON};

const MAX_DRIFT_PX: i32 = 28;
const POLL_MS: u64 = 6;
const RELEASE_WAIT_MS: u64 = 300;

pub struct DoubleClickWatcher {
    epoch: Arc<AtomicU64>,
    armed: Arc<AtomicBool>,
    tx: Sender<()>,
}

struct DisarmGuard {
    epoch: Arc<AtomicU64>,
    armed: Arc<AtomicBool>,
    token: u64,
}

impl Drop for DisarmGuard {
    fn drop(&mut self) {
        if self.epoch.load(Ordering::Acquire) == self.token {
            self.armed.store(false, Ordering::Release);
        }
    }
}

impl DoubleClickWatcher {
    pub fn new(tx: Sender<()>) -> Self {
        Self { epoch: Arc::new(AtomicU64::new(0)), armed: Arc::new(AtomicBool::new(false)), tx }
    }

    /// Whether a short-lived double-click watch is currently active.
    pub fn is_armed(&self) -> bool {
        self.armed.load(Ordering::Acquire)
    }

    /// Cancels any currently armed double-click watch.
    pub fn cancel(&self) {
        self.epoch.fetch_add(1, Ordering::AcqRel);
        self.armed.store(false, Ordering::Release);
    }

    /// Arms a one-shot watch right after BatteryHub delivers click #1 (`WM_LBUTTONUP`).
    pub fn arm(&self) {
        let token = self.epoch.fetch_add(1, Ordering::AcqRel) + 1;
        self.armed.store(true, Ordering::Release);
        let epoch = Arc::clone(&self.epoch);
        let armed = Arc::clone(&self.armed);
        let tx = self.tx.clone();

        let mut origin = POINT::default();
        let has_origin = unsafe { GetCursorPos(&mut origin) }.is_ok();
        let sys_dbl = unsafe { GetDoubleClickTime() } as u64;
        let window_ms = sys_dbl.clamp(450, 750);
        let swapped = unsafe { GetSystemMetrics(SM_SWAPBUTTON) } != 0;
        let vk = if swapped { VK_RBUTTON.0 as i32 } else { VK_LBUTTON.0 as i32 };

        std::thread::spawn(move || {
            let _disarm = DisarmGuard { epoch: Arc::clone(&epoch), armed, token };
            let start = Instant::now();
            let window = Duration::from_millis(window_ms);

            // Phase 1: wait for the second press within the double-click window near the icon.
            // BatteryHub emits "click" on WM_LBUTTONUP, so if the button is already down right
            // now (ultra-fast clicker), that IS click #2 pressing down.
            let mut saw_second_down = false;
            while start.elapsed() < window {
                if epoch.load(Ordering::Acquire) != token {
                    return;
                }
                if has_origin && !cursor_near(origin) {
                    return;
                }
                if is_key_down(vk) {
                    saw_second_down = true;
                    break;
                }
                std::thread::sleep(Duration::from_millis(POLL_MS));
            }
            if !saw_second_down {
                return;
            }

            // Phase 2: wait for click #2 release while cursor stays near the icon (ignores drags).
            let press_at = Instant::now();
            let release_limit = Duration::from_millis(RELEASE_WAIT_MS);
            while press_at.elapsed() < release_limit {
                if epoch.load(Ordering::Acquire) != token {
                    return;
                }
                if has_origin && !cursor_near(origin) {
                    return;
                }
                if !is_key_down(vk) {
                    if epoch.load(Ordering::Acquire) == token {
                        let _ = tx.send(());
                    }
                    return;
                }
                std::thread::sleep(Duration::from_millis(POLL_MS));
            }
        });
    }
}

fn is_key_down(vk: i32) -> bool {
    ((unsafe { GetAsyncKeyState(vk) } as u16) & 0x8000) != 0
}

fn cursor_near(origin: POINT) -> bool {
    let mut pt = POINT::default();
    if unsafe { GetCursorPos(&mut pt) }.is_err() {
        return true;
    }
    (pt.x - origin.x).abs() <= MAX_DRIFT_PX && (pt.y - origin.y).abs() <= MAX_DRIFT_PX
}
