//! RustyFiles has one system window, but each display has its own Dock windows.
//! Explorer's secondary taskbars can be hidden or absent on all of them.
use super::*;
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};

// During a game RustyFiles can park windows outside the entire desktop.
// Resolve the saved screen itself, without snapping to a neighbouring display.
pub(super) fn info(screen: RECT) -> Option<MONITORINFOEXW> {
    unsafe {
        let mon = MonitorFromRect(&screen, MONITOR_DEFAULTTONULL);
        let mut mi = MONITORINFOEXW::default();
        mi.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
        (GetMonitorInfoW(mon, &mut mi.monitorInfo).as_bool() && mi.monitorInfo.rcMonitor == screen).then_some(mi)
    }
}

// Small margins can extend across the seam. Assign an island to only one
// display even when the monitors share a bottom edge at different scales.
pub(super) fn near(screen: RECT, dpi: u32, r: RECT) -> bool {
    let dp = |n| px(n, dpi);
    (screen.bottom - dp(32)..=screen.bottom + dp(12)).contains(&r.bottom)
        && (dp(20)..=dp(180)).contains(&(r.bottom - r.top))
        && r.right - r.left >= dp(28)
        && r.left >= screen.left - dp(24)
        && r.right <= screen.right + dp(24)
        && (screen.left..screen.right).contains(&(r.left + (r.right - r.left) / 2))
        && (screen.top..screen.bottom).contains(&(r.top + (r.bottom - r.top) / 2))
}

fn monitors() -> Vec<(MONITORINFO, u32)> {
    unsafe extern "system" fn one(mon: HMONITOR, _: HDC, _: *mut RECT, data: LPARAM) -> windows::core::BOOL {
        let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        unsafe {
            if GetMonitorInfoW(mon, &mut mi).as_bool() {
                let (mut x, mut y) = (96, 96);
                let _ = GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut x, &mut y);
                (&mut *(data.0 as *mut Vec<(MONITORINFO, u32)>)).push((mi, x.max(96)));
            }
        }
        true.into()
    }
    let mut out: Vec<(MONITORINFO, u32)> = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(one), LPARAM(&mut out as *mut _ as isize));
    }
    out
}

// A secondary strip needs a stable key while apps move and the Z order
// changes. Prefer the clock island, which survives a Start layout change.
fn secondary(dock: Dock, windows: &[(HWND, RECT)], old: Option<Dock>) -> Option<Dock> {
    if !dock.shown {
        return old.map(|last| Dock { shown: false, ..last });
    }
    let islands = windows.iter().copied().filter(|&(_, r)| near(dock.screen, dock.dpi, r));
    if let Some(last) = old
        && islands.clone().any(|(h, _)| h == last.bar)
    {
        return Some(Dock { bar: last.bar, ..dock });
    }
    // A lone popup (e.g. a tooltip near the bottom) is insufficient. Look
    // for multiple islands or the full-width glass of a merged Dock.
    let wide = |r: RECT| r.right - r.left > (dock.screen.right - dock.screen.left) * 3 / 4;
    let (bar, rect) = islands.clone().max_by_key(|(h, r)| (!wide(*r), r.left, h.0 as usize))?;
    if !wide(rect) && islands.count() == 1 {
        return old.map(|last| Dock { shown: false, ..last });
    }
    Some(Dock { bar, ..dock })
}

// The primary Dock can be hidden for a game before BatteryHub starts. An
// active secondary Dock still needs the normal renderer and its own menu.
fn primary(dock: Dock, old: Option<Dock>, reserved: bool, explorer_visible: bool, another_shown: bool) -> Option<Dock> {
    if dock.shown {
        return Some(dock);
    }
    if !another_shown && (explorer_visible || (old.is_none() && !reserved)) {
        return None;
    }
    Some(Dock { bar: dock.bar, shown: false, ..old.unwrap_or(dock) })
}

pub(super) fn detect(previous: Option<Dock>, others: &[Dock]) -> (Option<Dock>, Vec<Dock>) {
    let Ok(system) = (unsafe { FindWindowW(w!("RustyfilesDockSystem"), None) }) else { return Default::default() };
    let pid = owner(system);
    if pid == 0 {
        return Default::default();
    }
    let bar = explorer_bar(system, pid);
    let mut parts = Parts { pid, rects: Vec::new() };
    unsafe {
        let _ = EnumWindows(Some(collect), LPARAM(&mut parts as *mut _ as isize));
    }
    let mut home = None;
    let mut found = Vec::new();
    for (mi, dpi) in monitors() {
        let same = |p: &Dock| p.system == system && p.pid == pid && p.screen == mi.rcMonitor;
        let dock = Dock { system, pid, ..Dock::layout(mi.rcMonitor, mi.rcWork, dpi, &parts.rects) };
        if mi.dwFlags & MONITORINFOF_PRIMARY != 0 {
            home = Some((Dock { bar, ..dock }, previous.filter(same), mi.rcWork.bottom != mi.rcMonitor.bottom));
        } else {
            // A hidden island still belongs to RustyFiles. A closed one (e.g.
            // "show on all displays" turned off) must release the selection.
            let old =
                others.iter().copied().find(same).filter(|p| owner(p.bar) == pid && monitor_info(p.bar).is_none_or(|m| m.monitorInfo.rcMonitor == p.screen));
            if let Some(dock) = secondary(dock, &parts.rects, old) {
                found.push(dock);
            }
        }
    }
    let Some((dock, old, reserved)) = home else { return Default::default() };
    let visible = !dock.shown && bar != system && unsafe { IsWindowVisible(bar).as_bool() } && !slid_away(bar);
    let Some(home) = primary(dock, old, reserved, visible, found.iter().any(|d| d.shown)) else { return Default::default() };
    found.sort_by_key(|d| (d.screen.left, d.screen.top));
    (Some(home), found)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(left: i32, top: i32, right: i32, bottom: i32) -> RECT {
        RECT { left, top, right, bottom }
    }

    fn part(id: usize, rect: RECT) -> (HWND, RECT) {
        (HWND(id as *mut _), rect)
    }

    #[test]
    fn monitor_identity_can_be_read_without_a_visible_taskbar() {
        let screens = monitors();
        assert!(screens.iter().any(|(mi, _)| mi.dwFlags & MONITORINFOF_PRIMARY != 0));
        for (mi, dpi) in screens {
            let resolved = info(mi.rcMonitor).unwrap();
            assert_eq!(resolved.monitorInfo.rcMonitor, mi.rcMonitor);
            assert!(resolved.szDevice[0] != 0 && dpi >= 96);
            // Stale geometry after a resolution change must not adopt the
            // identity of a monitor that happens to overlap the old area.
            let old = RECT { left: mi.rcMonitor.left + 1, ..mi.rcMonitor };
            assert!(info(old).is_none());
        }
    }

    #[test]
    fn mixed_scale_docks_share_a_bottom_edge_without_sharing_islands() {
        let left = r(-2880, -540, 0, 1080);
        let home = r(0, 0, 1920, 1080);
        let mut parts = [
            part(1, r(0, 1022, 390, 1080)),
            part(2, r(840, 1022, 1080, 1080)),
            part(3, r(1590, 1022, 1920, 1080)),
            part(4, r(-2880, 993, -2430, 1080)),
            part(5, r(-1720, 993, -1150, 1080)),
            part(6, r(-210, 993, 0, 1080)),
            part(7, r(-2880, 993, 0, 1080)),
        ];
        let dock = Dock::layout(home, home, 96, &parts);
        assert_eq!((dock.first_app, dock.last_app, dock.tray), (840, 1080, 1590));
        let other = secondary(Dock::layout(left, left, 144, &parts), &parts, None).unwrap();
        assert_eq!(other.bar, parts[5].0);
        assert_eq!((other.first_app, other.last_app, other.tray), (-1720, -1150, -210));
        let lay = Layout { side: SIDE_BEFORE, ..Default::default() };
        let size = SIZE { cx: 300, cy: other.target(&lay).extent };
        assert_eq!(size.cy, 72);
        assert_eq!(other.origin(size, &lay).unwrap().x, -2032);
        parts.reverse();
        assert_eq!(secondary(Dock::layout(left, left, 144, &parts), &parts, Some(other)), Some(other));
        let seam = r(-15, 1022, 15, 1080);
        assert!(!near(left, 96, seam) && near(home, 96, seam));
    }

    #[test]
    fn a_hidden_dock_retains_its_monitor_but_a_missing_one_does_not() {
        let above = r(0, -1080, 1920, 0);
        let below = r(0, 0, 1920, 1080);
        let merged = [part(1, r(0, -58, 1920, 0))];
        let other = secondary(Dock::layout(above, above, 96, &merged), &merged, None).unwrap();
        let home = Dock::layout(below, below, 96, &merged);
        assert!(!home.shown);
        assert_eq!(primary(home, None, false, true, other.shown), Some(home));
        assert!(primary(home, None, false, true, false).is_none());
        let hidden = Dock::layout(above, above, 96, &[]);
        assert_eq!(secondary(hidden, &[], Some(other)), Some(Dock { shown: false, ..other }));
        assert_eq!(secondary(hidden, &[], None), None);
        let popup = [part(2, r(820, -48, 1100, 0))];
        assert!(secondary(Dock::layout(above, above, 96, &popup), &popup, None).is_none());
    }
}
