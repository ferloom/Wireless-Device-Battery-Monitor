//! Classic taskbar reservation. Resize the task list, never Explorer's outer rebar.
//! A persistent window region also clips Explorer's intervening layout frames, before our
//! out-of-context WinEvent can arrive. Keep and restore the region that was there before us.
use super::*;
#[path = "native_recovery.rs"]
mod recovery;

pub(super) fn run_recovery() { recovery::run(); }

#[derive(Default)]
pub(super) struct Reservations(HashMap<isize, Reservation>);

impl Reservations {
    pub fn reserve(&mut self, bar: HWND, buttons: HWND, before: i32) -> bool {
        let key = bar.0 as isize;
        if self.0.get(&key).is_some_and(|r| !r.owns(bar, buttons)) {
            self.0.remove(&key);
        }
        if !self.0.contains_key(&key) {
            let Some(r) = Reservation::new(bar, buttons) else { return false };
            self.0.insert(key, r);
        }
        self.0.get_mut(&key).is_some_and(|r| r.reserve(before))
    }

    pub fn retain(&mut self, bars: &HashSet<isize>) {
        self.0.retain(|bar, _| bars.contains(bar));
    }

    // A changed position preference can leave the old image visible while its new location is
    // probed. Keep that image's existing space until it has actually moved out of the slot.
    pub fn covers(&self, bar: HWND, widget: RECT) -> bool {
        self.0.get(&(bar.0 as isize)).is_some_and(|r| unsafe {
            let Some(clip) = r.applied.as_ref() else { return false };
            let mut bounds = RECT::default();
            let mut window = RECT::default();
            GetRgnBox(clip.0, &mut bounds) != RGN_ERROR && GetWindowRect(r.buttons, &mut window).is_ok()
                && widget.right > window.left + bounds.right
        })
    }

    pub fn clear(&mut self) {
        self.0.clear();
    }

    #[cfg(test)]
    pub fn abandon_for_test(&mut self) {
        for r in self.0.values_mut() {
            r.applied = None;
            r.lease = None; // Simulate the owner's death: close the pipe without restoring.
        }
    }
}

struct Reservation {
    bar: HWND,
    buttons: HWND,
    parent: HWND,
    pid: u32,
    original: Option<Region>,
    applied: Option<Region>,
    alternate: Option<Region>,
    // Natural space to the parent's trailing edge, independent of the tray/monitor width.
    trailing: i32,
    last_rect: RECT,
    alternate_rect: Option<RECT>,
    lease: Option<recovery::Lease>,
}

fn client_rect(hwnd: HWND, parent: HWND) -> Option<RECT> {
    unsafe {
        let mut r = RECT::default();
        GetWindowRect(hwnd, &mut r).ok()?;
        let mut at = POINT { x: r.left, y: r.top };
        ScreenToClient(parent, &mut at).as_bool().then_some(RECT {
            left: at.x, top: at.y, right: at.x + r.right - r.left, bottom: at.y + r.bottom - r.top,
        })
    }
}

fn same_region(a: Option<&Region>, b: Option<&Region>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => unsafe { EqualRgn(a.0, b.0).as_bool() },
        (None, None) => true,
        _ => false,
    }
}

// On success Windows owns the passed HRGN. Retain our own independent copy for comparison.
pub(super) fn install_region(hwnd: HWND, region: Option<&Region>) -> bool {
    unsafe {
        let copy = region.map(|r| {
            let copy = Region(CreateRectRgn(0, 0, 0, 0));
            (CombineRgn(Some(copy.0), Some(r.0), None, RGN_COPY) != RGN_ERROR).then_some(copy)
        });
        let copy = match copy {
            Some(Some(copy)) => Some(copy),
            Some(None) => return false,
            None => None,
        };
        if SetWindowRgn(hwnd, copy.as_ref().map(|r| r.0), true) == 0 {
            return false;
        }
        if let Some(copy) = copy { std::mem::forget(copy); }
        same_region(window_region(hwnd).as_ref(), region)
    }
}

impl Reservation {
    fn new(bar: HWND, buttons: HWND) -> Option<Self> {
        unsafe {
            let parent = GetParent(buttons).ok()?;
            let r = client_rect(buttons, parent)?;
            let mut p = RECT::default();
            GetClientRect(parent, &mut p).ok()?;
            let mut pid = 0;
            GetWindowThreadProcessId(buttons, Some(&mut pid));
            Some(Self { bar, buttons, parent, pid, original: window_region(buttons), applied: None, alternate: None,
                trailing: p.right - r.right, last_rect: r, alternate_rect: None, lease: None })
        }
    }

    fn owns(&self, bar: HWND, buttons: HWND) -> bool {
        self.bar == bar && self.buttons == buttons && native_task_buttons(bar) == Some(buttons)
            && unsafe {
                let mut pid = 0;
                GetWindowThreadProcessId(buttons, Some(&mut pid));
                pid == self.pid && GetParent(buttons).is_ok_and(|p| p == self.parent)
            }
    }

    fn reserve(&mut self, before: i32) -> bool {
        unsafe {
            let Some(r) = client_rect(self.buttons, self.parent) else { return false };
            let mut parent = RECT::default();
            let mut edge = POINT { x: before, y: 0 };
            if GetClientRect(self.parent, &mut parent).is_err() || !ScreenToClient(self.parent, &mut edge).as_bool()
                || edge.x <= r.left || r.bottom <= r.top
            {
                return false;
            }
            // An Explorer layout is a new natural size. Our own repeated reserve must not
            // subtract the widget width again, or retain an ever-growing blank gap.
            if r.left != self.last_rect.left || r.right != self.last_rect.right {
                self.trailing = parent.right - r.right;
            }
            let current = window_region(self.buttons);
            if self.applied.is_some() && !same_region(current.as_ref(), self.applied.as_ref()) {
                self.original = current;
            }
            // Leave the vertical axis unbounded so a taskbar height change is not clipped.
            let clip = Region(CreateRectRgn(0, -0x03ff_ffff, edge.x - r.left, 0x03ff_ffff));
            if clip.0.0.is_null() || self.original.as_ref().is_some_and(|original|
                CombineRgn(Some(clip.0), Some(clip.0), Some(original.0), RGN_AND) == RGN_ERROR)
            {
                return false;
            }
            let width = (edge.x.min(parent.right - self.trailing) - r.left).max(1);
            let target = RECT { right: r.left + width, ..r };
            let Some(data) = recovery::record(self, &clip, target) else { return false };
            if !self.lease.as_mut().is_some_and(|l| l.save(&data)) {
                self.lease = recovery::Lease::new();
                if !self.lease.as_mut().is_some_and(|l| l.save(&data)) { return false; }
            }
            if !same_region(window_region(self.buttons).as_ref(), Some(&clip)) && !install_region(self.buttons, Some(&clip)) {
                return false;
            }
            self.applied = Some(clip);
            if r.right - r.left != width && MoveWindow(self.buttons, r.left, r.top, width, r.bottom - r.top, true).is_err() {
                return false;
            }
            let Some(actual) = client_rect(self.buttons, self.parent) else { return false };
            self.last_rect = actual;
            actual.right <= edge.x && same_region(window_region(self.buttons).as_ref(), self.applied.as_ref())
        }
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        if !self.owns(self.bar, self.buttons) { return; }
        unsafe {
            // Respect a region subsequently installed by Explorer or another taskbar component.
            let current = window_region(self.buttons);
            if !(self.applied.is_some() && same_region(current.as_ref(), self.applied.as_ref())
                || self.alternate.is_some() && same_region(current.as_ref(), self.alternate.as_ref())) { return; }
            if !install_region(self.buttons, self.original.as_ref()) { return; }
            if let Some(r) = client_rect(self.buttons, self.parent)
                && (r == self.last_rect || self.alternate_rect == Some(r)) {
                let mut p = RECT::default();
                if GetClientRect(self.parent, &mut p).is_ok() {
                    let width = (p.right - self.trailing - r.left).max(1);
                    if width != r.right - r.left {
                        let _ = MoveWindow(self.buttons, r.left, r.top, width, r.bottom - r.top, true);
                    }
                }
            }
        }
    }
}
