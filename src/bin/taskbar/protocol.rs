//! Taskbar Widgets protocol (https://github.com/Tsprnay/taskbar-widgets-protocol): programs that
//! follow it share the room beside the clock. Each writes how wide it is to the registry, and all
//! work out the same places from that.
//!
//! The registry and the taskbar are read on a thread of their own: measuring waits for Explorer,
//! and Explorer can wait for our strip, a child of its taskbar.
use std::collections::HashMap;
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use taskbar_widgets::{Measurer, Place, Taskbar, Widget};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

pub(super) use taskbar_widgets::layout::MAX_WIDTH;

const ID: &str = "ferloom.batteryhub";

/// Explorer's buttons move without a change in the registry: look again after this long.
const TICK: Duration = Duration::from_secs(1);
/// How often to look for a new width of our own while waiting.
const LOOK: Duration = Duration::from_millis(200);

/// Where our widgets beside the clock of one taskbar go.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Spot {
    /// No place from the protocol (yet).
    #[default]
    Unknown,
    /// No room, or hidden by the user.
    Hidden,
    /// They end `gap` px left of the notification area. `whole`: there is room for the style the
    /// user chose, else only for rings.
    At { gap: i32, whole: bool },
}

/// Width in the chosen style and as rings (px at 100 %), by taskbar window.
pub(super) type Wants = HashMap<isize, (u32, u32)>;

#[derive(Default)]
struct State {
    /// Empty while we take no part.
    wants: Wants,
    spots: HashMap<isize, Spot>,
    stop: bool,
}

#[derive(Default)]
struct Shared {
    state: Mutex<State>,
    changed: Condvar,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

pub(super) struct Protocol {
    shared: Arc<Shared>,
    done: Receiver<()>,
}

impl Protocol {
    /// `notify` gets `msg` whenever a spot changes.
    pub fn start(notify: HWND, msg: u32) -> Protocol {
        let shared = Arc::new(Shared::default());
        let (tx, done) = sync_channel(1);
        let (worker, notify) = (shared.clone(), notify.0 as isize);
        std::thread::spawn(move || run(&worker, notify, msg, &tx));
        Protocol { shared, done }
    }

    pub fn set_wants(&self, wants: Wants) {
        let mut s = self.shared.lock();
        if s.wants != wants {
            s.spots.retain(|bar, _| wants.contains_key(bar));
            s.wants = wants;
            self.shared.changed.notify_one();
        }
    }

    pub fn spot(&self, bar: HWND) -> Spot {
        self.shared.lock().spots.get(&(bar.0 as isize)).copied().unwrap_or_default()
    }
}

impl Drop for Protocol {
    fn drop(&mut self) {
        self.shared.lock().stop = true;
        self.shared.changed.notify_one();
        // It may be waiting for Explorer. If it is late, the others see that this process is gone.
        let _ = self.done.recv_timeout(Duration::from_millis(1500));
    }
}

/// Px at `dpi` as px at 100 %, rounded up. Both ends of a place are rounded, which can take a px
/// off between whole scales.
pub(super) fn logical(px: i32, dpi: u32) -> u32 {
    (px.max(0) as u32 * 96).div_ceil(dpi.max(1)) + (dpi % 96 != 0) as u32
}

fn run(shared: &Shared, notify: isize, msg: u32, done: &SyncSender<()>) {
    loop {
        {
            let mut s = shared.lock();
            while s.wants.is_empty() && !s.stop {
                s = shared.changed.wait(s).unwrap_or_else(|e| e.into_inner());
            }
            if s.stop {
                break;
            }
        }
        // Unregistered, the widgets are placed as without the protocol.
        let Ok(widget) = Widget::register(ID) else { break };
        follow(shared, &widget, notify, msg);
    }
    let _ = done.send(());
}

/// Takes part until there is nothing beside the clock any more.
fn follow(shared: &Shared, widget: &Widget, notify: isize, msg: u32) {
    let mut joined: Vec<String> = Vec::new();
    let mut measurers: HashMap<isize, Measurer> = HashMap::new();
    loop {
        let wants = {
            let s = shared.lock();
            if s.stop { Wants::new() } else { s.wants.clone() }
        };
        let bars: Vec<(Taskbar, u32, u32)> =
            Taskbar::all().into_iter().filter_map(|t| wants.get(&(t.hwnd() as isize)).map(|&(want, min)| (t, want, min))).collect();
        joined.retain(|m| {
            let stays = bars.iter().any(|b| b.0.monitor() == m);
            if !stays {
                let _ = widget.remove_monitor(m);
            }
            stays
        });
        if wants.is_empty() {
            return;
        }
        for (bar, want, min) in &bars {
            let _ = widget.set_width(bar.monitor(), *want, *min);
            if !joined.iter().any(|m| m == bar.monitor()) {
                joined.push(bar.monitor().to_string());
            }
        }

        let snapshot = widget.snapshot();
        measurers.retain(|key, _| bars.iter().any(|b| b.0.hwnd() as isize == *key));
        let mut spots = HashMap::new();
        for (bar, want, _) in &bars {
            let key = bar.hwnd() as isize;
            let layout = snapshot.layout(bar.monitor());
            // The first widget from the clock measures the free room for all.
            if layout.is_leader(ID)
                && let Some(m) = measurers.entry(key).or_default().update(bar, &snapshot)
            {
                let _ = widget.set_space(bar.monitor(), m.space, m.reserved);
            }
            let spot = match layout.place(ID) {
                Place::Unknown => Spot::Unknown,
                Place::Hidden => Spot::Hidden,
                Place::At(slot) => Spot::At { gap: -bar.rect(0, &slot).right, whole: slot.width >= *want },
            };
            spots.insert(key, spot);
        }
        let changed = {
            let mut s = shared.lock();
            spots.retain(|bar, _| s.wants.contains_key(bar));
            let changed = s.spots != spots;
            s.spots = spots;
            changed
        };
        if changed {
            unsafe {
                let _ = PostMessageW(Some(HWND(notify as *mut _)), msg, WPARAM(0), LPARAM(0));
            }
        }
        let since = Instant::now();
        while since.elapsed() < TICK && !widget.wait(&snapshot, LOOK) {
            let s = shared.lock();
            if s.stop || s.wants != wants {
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn widths_are_rounded_up() {
        assert_eq!(logical(179, 96), 179);
        assert_eq!(logical(401, 192), 201);
        // 268 / 1.25 = 214.4, and a px to spare.
        assert_eq!(logical(268, 120), 216);
        assert_eq!(logical(-3, 96), 0);
    }
}
