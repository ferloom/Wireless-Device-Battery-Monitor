//! Use the regular strip renderer over the gap beside RustyFiles' Start
//! group. No foreign parent, hooks into other processes or edits to the Dock.
use super::*;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Dock {
    system: HWND,
    pid: u32,
    bar: HWND,
    dpi: u32,
    screen: RECT,
    left: RECT,
    first_app: i32,
    last_app: i32,
    tray: i32,
    shown: bool,
}

fn owner(hwnd: HWND) -> u32 {
    let mut pid = 0;
    if !hwnd.0.is_null() {
        unsafe {
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
        }
    }
    pid
}

fn px(n: i32, dpi: u32) -> i32 {
    (n as f64 * dpi as f64 / 96.0).round() as i32
}

// RustyFiles can also publish a hidden Shell_TrayWnd with a TrayNotifyWnd.
// Prefer Explorer for metrics only. Never use either tray as the popup owner.
fn explorer_bar(system: HWND, pid: u32) -> HWND {
    let mut after = None;
    unsafe {
        while let Ok(bar) = FindWindowExW(None, after, w!("Shell_TrayWnd"), None) {
            if bar.0.is_null() {
                break;
            }
            if owner(bar) != pid && FindWindowExW(Some(bar), None, w!("TrayNotifyWnd"), None).is_ok() {
                return bar;
            }
            after = Some(bar);
        }
    }
    system
}

struct Parts {
    pid: u32,
    rects: Vec<(HWND, RECT)>,
}

// The Dock window is larger than the glass it displays, particularly when
// icons can magnify. RustyFiles clips each island with a Win32 window region.
fn glass_bounds(hwnd: HWND) -> Option<RECT> {
    unsafe {
        let (mut r, mut region) = (RECT::default(), RECT::default());
        GetWindowRect(hwnd, &mut r).ok()?;
        let kind = GetWindowRgnBox(hwnd, &mut region);
        if kind == NULLREGION {
            return None;
        }
        if kind != RGN_ERROR {
            r = RECT { left: r.left + region.left, top: r.top + region.top, right: r.left + region.right, bottom: r.top + region.bottom };
        }
        Some(r)
    }
}

unsafe extern "system" fn collect(hwnd: HWND, data: LPARAM) -> windows::core::BOOL {
    unsafe {
        let parts = &mut *(data.0 as *mut Parts);
        if owner(hwnd) != parts.pid || !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
            return true.into();
        }
        if let Some(r) = glass_bounds(hwnd) {
            parts.rects.push((hwnd, r));
        }
    }
    true.into()
}

impl Dock {
    // Explorer is often hidden and its rectangle can extend into the Dock.
    // Leave a small gap between the bottom of the menu and the glass.
    pub(super) fn menu_bounds(self, strip: HWND) -> (RECT, RECT) {
        let mut rect = RECT::default();
        let mut top = self.left.top;
        if unsafe { GetWindowRect(strip, &mut rect) }.is_ok() && rect.bottom > rect.top {
            top = top.min(rect.top);
        }
        (RECT { top: (top - px(4, self.dpi)).max(self.screen.top), ..self.screen }, self.screen)
    }

    // The glass can be click-through, so WindowFromPoint can report the
    // battery strip even when the Dock paints over it. Inspect Z order instead.
    // Clip away the invisible edge of the Start group before testing overlap.
    fn covered(self, strip: HWND, rect: RECT) -> bool {
        unsafe {
            let topmost = |h| GetWindowLongW(h, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST.0 != 0;
            if !topmost(strip) {
                return true;
            }
            let mut cursor = strip;
            // Bound the walk in case another thread is rearranging windows.
            for _ in 0..96 {
                let Ok(above) = GetWindow(cursor, GW_HWNDPREV) else { break };
                if above.0.is_null() || above == strip || !topmost(above) {
                    break;
                }
                cursor = above;
                if owner(above) != self.pid || !IsWindowVisible(above).as_bool() || IsIconic(above).as_bool() {
                    continue;
                }
                if let Some(r) = glass_bounds(above)
                    && r.bottom - r.top <= px(240, self.dpi)
                    && r.top < rect.bottom
                    && r.bottom > rect.top
                    && r.left < rect.right
                    && r.right > rect.left
                {
                    return true;
                }
            }
            false
        }
    }

    pub(super) fn keep_above(self, strip: HWND) {
        unsafe {
            let mut rect = RECT::default();
            if self.shown
                && !strip.0.is_null()
                && IsWindowVisible(strip).as_bool()
                && GetWindowRect(strip, &mut rect).is_ok()
                && self.covered(strip, rect)
                && float::menu_over(&rect).is_none()
            {
                // Do not show, move, resize or activate anything from a modal menu.
                let _ = SetWindowPos(strip, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE | SWP_NOOWNERZORDER);
            }
        }
    }

    fn detect(previous: Option<Self>) -> Option<Self> {
        unsafe {
            let system = FindWindowW(w!("RustyfilesDockSystem"), None).ok()?;
            let pid = owner(system);
            if pid == 0 {
                return None;
            }
            let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
            if !GetMonitorInfoW(MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTOPRIMARY), &mut mi).as_bool() {
                return None;
            }
            let bar = explorer_bar(system, pid);
            let mut parts = Parts { pid, rects: Vec::new() };
            let _ = EnumWindows(Some(collect), LPARAM(&mut parts as *mut _ as isize));
            let dpi = GetDpiForWindow(bar).max(96);
            let old = previous.filter(|p| p.system == system && p.pid == pid && p.screen == mi.rcMonitor);
            let mut dock = Self::layout(mi.rcMonitor, mi.rcWork, dpi, &parts.rects);
            if !dock.shown {
                // The Dock slides away for a game. Don't draw in its absence.
                // If Explorer has returned, restore the original child strip.
                if bar != system && IsWindowVisible(bar).as_bool() && !slid_away(bar) {
                    return None;
                }
                if let Some(last) = old {
                    dock = Self { shown: false, ..last };
                } else if mi.rcWork.bottom == mi.rcMonitor.bottom {
                    return None;
                }
            }
            Some(Self { system, pid, bar, ..dock })
        }
    }

    fn layout(screen: RECT, work: RECT, dpi: u32, windows: &[(HWND, RECT)]) -> Self {
        let width = screen.right - screen.left;
        let middle = screen.left + width / 2;
        let edge = screen.bottom;
        let dp = |n| px(n, dpi);
        let near = |r: RECT| {
            (edge - dp(32)..=edge + dp(12)).contains(&r.bottom)
                && (dp(20)..=dp(180)).contains(&(r.bottom - r.top))
                && r.right - r.left >= dp(28)
                && r.left >= screen.left - dp(24)
                && r.right <= screen.right + dp(24)
        };
        let rects = || windows.iter().map(|w| w.1).filter(|&r| near(r));
        let start = rects().filter(|r| r.left <= screen.left + dp(80) && r.right < middle).max_by_key(|r| r.right);
        let reserve = edge - work.bottom;
        let height = if (dp(30)..=dp(76)).contains(&reserve) { reserve } else { dp(58) };
        // Fallback for a merged glass bar without individual regions. Measured
        // for the Large Start + search field + one folder configuration.
        let left = start.unwrap_or(RECT { left: screen.left, top: edge - height, right: screen.left + dp(392).min(width / 3), bottom: edge });
        let tray =
            rects().filter(|r| r.right >= screen.right - dp(80) && r.left > middle).map(|r| r.left).min().unwrap_or(screen.right - dp(350).min(width / 3));
        // RustyFiles can align apps beside Start or split the buttons across
        // islands. Reserve their entire span, excluding the full-width glass.
        let apps = rects()
            .filter(|r| r.right > left.right && r.left < tray)
            .filter(|r| r.left > screen.left + dp(80) || r.right < screen.right - dp(80))
            .map(|r| (r.left, r.right))
            .reduce(|(l, r), (x, y)| (l.min(x), r.max(y)));
        let half = dp(206).min(width / 6);
        let (first_app, last_app) = apps.unwrap_or((middle - half, middle + half));
        // A lone off-centre popup is not enough to identify a visible Dock.
        let shown = start.is_some()
            || rects().any(|r| {
                r.right - r.left > width * 3 / 4
                    || (r.left > screen.left + dp(80) && r.right < screen.right - dp(80) && r.left < middle + dp(100) && r.right > middle - dp(100))
            });
        Self { system: HWND::default(), pid: 0, bar: HWND::default(), dpi, screen, left, first_app, last_app, tray, shown }
    }

    pub(super) fn target(self) -> Target {
        let h = self.left.bottom - self.left.top;
        Target { s: self.dpi as f32 / 96.0, extent: h.clamp(px(24, self.dpi), px(48, self.dpi)), vertical: false, shift_y: 0.0 }
    }

    fn origin(self, size: SIZE, x: Option<i32>) -> Option<POINT> {
        if !self.shown || size.cx <= 1 || size.cy <= 0 {
            return None;
        }
        let gap = px(8, self.dpi);
        let wanted = x.map(|n| self.screen.left + px(n.clamp(0, 32000), self.dpi));
        // A battery must never make a Start, app or tray button unclickable.
        [(self.left.right, self.first_app), (self.last_app, self.tray)]
            .into_iter()
            .filter_map(|(l, r)| {
                let (min, max) = (l + gap, r - gap - size.cx);
                (min <= max).then(|| wanted.unwrap_or(min).clamp(min, max))
            })
            .min_by_key(|&v| (wanted.unwrap_or(self.screen.left) - v).abs())
            .map(|x| POINT { x, y: (self.left.top + self.left.bottom - size.cy).div_euclid(2) })
    }
}

// Remember the position *from the mouse message*. Moving the cursor while
// the application is handling a hover or closing another menu must not move
// the next menu, or select another device's add-on commands.
#[derive(Clone, Copy)]
pub(super) struct Press {
    pub strip: HWND,
    pub origin: POINT,
}

thread_local! {
    static PENDING: Cell<Option<Press>> = const { Cell::new(None) };
    static RESUME_HOVER: Cell<Option<Instant>> = const { Cell::new(None) };
}

pub(super) const OPEN_MENU: u32 = WM_APP + 83;

fn mouse_point(bits: isize) -> POINT {
    POINT { x: bits as i16 as i32, y: (bits >> 16) as i16 as i32 }
}

pub(super) fn request_menu(strip: HWND, lp: LPARAM) {
    unsafe {
        let mut origin = mouse_point(lp.0);
        if !ClientToScreen(strip, &mut origin).as_bool() {
            origin = mouse_point(GetMessagePos() as isize);
        }
        let was = PENDING.replace(Some(Press { strip, origin }));
        // The modal loop may dispatch another click. Let the existing
        // coalescing path finish that menu before opening its successor.
        if MENU_OPEN.load(std::sync::atomic::Ordering::SeqCst) {
            menu_later(strip);
        } else if !was.is_some_and(|p| p.strip == strip) && PostMessageW(Some(strip), OPEN_MENU, WPARAM(0), LPARAM(0)).is_err() {
            PENDING.set(None);
        }
    }
}

pub(super) fn take_press(strip: HWND) -> Option<Press> {
    if pending_for(strip) { PENDING.take() } else { None }
}

pub(super) fn pending_for(strip: HWND) -> bool {
    PENDING.get().is_some_and(|p| p.strip == strip)
}

pub(super) fn pause_card(main: HWND) {
    RESUME_HOVER.set(Some(Instant::now() + Duration::from_millis(160)));
    unsafe {
        SetTimer(Some(main), TIMER_RUSTY_HOVER, 170, None);
    }
}

pub(super) fn waiting_for_menu(strip: HWND) -> bool {
    pending_for(strip) || RESUME_HOVER.get().is_some_and(|until| Instant::now() < until)
}

pub(super) fn resume_card(a: &mut App) {
    unsafe {
        let _ = KillTimer(Some(a.main), TIMER_RUSTY_HOVER);
    }
    RESUME_HOVER.set(None);
    if a.rusty.is_some() && !MENU_OPEN.load(std::sync::atomic::Ordering::Relaxed) && PENDING.get().is_none() && a.moving.is_none() && a.drag.is_none() {
        a.after_menu();
    }
}

// A popup may be cancelled before its first draw when the foreground changes.
// The menu loop checks this once, before any retry.
thread_local! {
    static MENU_PAINTED: Cell<bool> = const { Cell::new(false) };
}

pub(super) fn menu_drawn() {
    MENU_PAINTED.set(true);
}

fn retry_needed(painted: bool, command: usize, input: bool, duration: Duration, pending: bool) -> bool {
    !painted && command == 0 && !input && !pending && duration < Duration::from_millis(180)
}

pub(super) struct MenuWatch {
    main: HWND,
    strip: HWND,
    dock: Dock,
}

impl MenuWatch {
    pub(super) fn start(main: HWND, strip: HWND, dock: Dock) -> Self {
        MENU_PAINTED.set(false);
        dock.keep_above(strip);
        unsafe {
            SetTimer(Some(main), TIMER_RUSTY_MENU, 50, None);
        }
        Self { main, strip, dock }
    }

    pub(super) fn retry(&self, command: usize, input: bool, duration: Duration) -> bool {
        let pending = MENU_WANTED.load(std::sync::atomic::Ordering::SeqCst) != 0 || PENDING.get().is_some();
        retry_needed(MENU_PAINTED.get(), command, input, duration, pending) && unsafe { IsWindowVisible(self.strip).as_bool() }
    }
}

impl Drop for MenuWatch {
    fn drop(&mut self) {
        unsafe {
            let _ = KillTimer(Some(self.main), TIMER_RUSTY_MENU);
        }
        self.dock.keep_above(self.strip);
    }
}

impl App {
    pub(super) fn keep_dock_visible(&self) {
        if let Some(dock) = self.rusty {
            dock.keep_above(self.strip);
        }
    }

    pub(super) fn sync_rustyfiles(&mut self) {
        if MENU_OPEN.load(std::sync::atomic::Ordering::Relaxed) || self.rusty_grab.is_some() || self.moving.is_some() || self.drag.is_some() {
            return;
        }
        let next = if self.icons_mode { None } else { Dock::detect(self.rusty) };
        self.change_dock(next);
    }

    fn change_dock(&mut self, next: Option<Dock>) {
        let old = self.rusty;
        if old == next {
            return;
        }
        self.rusty = next;
        self.painted_for = Default::default();
        if old.is_some() == next.is_some() {
            return;
        }
        take_press(self.strip);
        RESUME_HOVER.set(None);
        self.hide_tip();
        self.glides.borrow_mut().retain(|g| g.strip != self.strip);
        self.mirror_in.retain(|m| m.0 != self.strip);
        self.squeezed.borrow_mut().remove(&(self.strip.0 as isize));
        if is_our_strip(self.strip) {
            unsafe {
                let _ = DestroyWindow(self.strip);
            }
        }
        self.strip = HWND::default();
        self.strip_popup = false;
        self.last_place = Default::default();
        self.rooms.borrow_mut().clear();
        self.no_room_since = None;
        float::dock_mode(next.is_some());
        self.split_devices = next.is_none() && batteryhub::util::reg_get_dword(SETTINGS_KEY, "SplitDevices").unwrap_or(1) != 0;
        self.rusty_x = batteryhub::util::reg_get_dword(SETTINGS_KEY, "RustyFilesX").map(|x| x as i32);
    }

    pub(super) fn ensure_rusty_strip(&mut self, dock: Dock) -> bool {
        self.taskbar = dock.bar;
        self.vertical = false;
        if self.strip_popup && is_our_strip(self.strip) && unsafe { GetWindow(self.strip, GW_OWNER) }.is_ok_and(|p| p == self.main) {
            return true;
        }
        let Some(strip) = create_copy(self.main) else { return false };
        self.strip = strip;
        self.strip_popup = true;
        self.primary_hidden = self.chosen_bars().1;
        self.mirrors_ready = true;
        if !self.fallback {
            self.paint();
        }
        true
    }

    pub(super) fn place_rusty_strip(&mut self, dock: Dock) {
        if self.strip.0.is_null() {
            return;
        }
        let strip = self.strip;
        let size = self.mv.size;
        let front = unsafe { GetForegroundWindow() };
        let fullscreen = owner(front) != dock.pid && float::fullscreen_there(strip);
        let eligible = dock.shown && !self.primary_hidden && !fullscreen && !self.fallback && size.cx > 1 && size.cy > 0;
        let pos = dock.origin(size, self.rusty_x).filter(|_| eligible);
        // Only a real shortage of space should trigger the original temporary
        // fallback. A hidden Dock, e.g. during a game, needs no tray icons.
        self.rooms.borrow_mut().insert(self.taskbar.0 as isize, !eligible || pos.is_some());
        unsafe {
            let visible = IsWindowVisible(strip).as_bool();
            let Some(pos) = pos else {
                if visible {
                    let _ = ShowWindow(strip, SW_HIDE);
                }
                return;
            };
            let mut r = RECT::default();
            let _ = GetWindowRect(strip, &mut r);
            if !visible || r.left != pos.x || r.top != pos.y || r.right - r.left != size.cx || r.bottom - r.top != size.cy {
                let px = if strip == self.hovered && self.mv.lit.len() == self.mv.px.len() { &self.mv.lit } else { &self.mv.px };
                self.push_px_at(strip, px, size, Some(pos));
            }
            if !visible {
                let _ = SetWindowPos(strip, Some(HWND_TOPMOST), pos.x, pos.y, size.cx, size.cy, SWP_NOACTIVATE | SWP_SHOWWINDOW);
            } else {
                dock.keep_above(strip);
            }
        }
    }

    pub(super) fn drag_rusty_strip(&mut self) {
        let (Some(dock), Some(grab)) = (self.rusty, self.rusty_grab) else { return };
        let mut pt = POINT::default();
        if unsafe { GetCursorPos(&mut pt) }.is_err() {
            return;
        }
        let x = ((pt.x - dock.screen.left - grab) as f64 * 96.0 / dock.dpi as f64).round() as i32;
        self.rusty_x = Some(x.clamp(0, 32000));
        self.drag_moved = true;
        self.place_rusty_strip(dock);
    }
}

#[cfg(test)]
#[path = "dock_menu_tests.rs"]
mod dock_menu_tests;

#[cfg(test)]
mod dock_tests {
    use super::*;
    fn r(left: i32, top: i32, right: i32, bottom: i32) -> RECT {
        RECT { left, top, right, bottom }
    }

    #[test]
    fn centres_on_start_group_at_four_display_scales() {
        for dpi in [96, 120, 144, 192] {
            let rect = |l, t, r1, b| r(px(l, dpi), px(t, dpi), px(r1, dpi), px(b, dpi));
            let screen = rect(0, 0, 2560, 1440);
            let left = rect(14, 1382, 392, 1440);
            let ends = [left, rect(1082, 1354, 1480, 1440), rect(2210, 1382, 2546, 1440), rect(0, 1354, 2560, 1440)];
            let windows = ends.map(|area| (HWND::default(), area));
            for work_bottom in [1354, 1382] {
                let dock = Dock::layout(screen, rect(0, 0, 2560, work_bottom), dpi, &windows);
                let size = SIZE { cx: px(229, dpi), cy: dock.target().extent };
                let p = dock.origin(size, None).unwrap();
                assert_eq!(p.x, px(400, dpi));
                assert!((p.y * 2 + size.cy - left.top - left.bottom).abs() <= 1);
                assert!(p.x + size.cx < dock.first_app);
                assert_eq!(dock.origin(size, Some(540)).unwrap().x, px(540, dpi));
                assert_eq!(dock.origin(size, Some(0)), Some(p));
            }
        }
    }

    #[test]
    fn avoids_left_aligned_apps_and_other_islands_even_after_dragging() {
        let screen = r(0, 0, 1920, 1080);
        let work = r(0, 0, 1920, 1022);
        let size = SIZE { cx: 229, cy: 48 };
        let island = |l, r1| (HWND::default(), r(l, 1022, r1, 1080));
        let mut windows = vec![island(410, 780)];
        assert!(!Dock::layout(screen, work, 96, &windows).shown);
        windows.extend([island(14, 392), island(1570, 1910), island(0, 1920)]);
        let dock = Dock::layout(screen, work, 96, &windows);
        for wanted in [None, Some(400), Some(540)] {
            assert_eq!(dock.origin(size, wanted).unwrap().x, 788);
        }
        windows.push(island(810, 1100));
        let dock = Dock::layout(screen, work, 96, &windows);
        assert_eq!(dock.origin(size, Some(410)).unwrap().x, 1108);
        windows.push(island(1240, 1400));
        assert!(Dock::layout(screen, work, 96, &windows).origin(size, None).is_none());
    }

    #[test]
    fn never_places_a_reading_across_the_app_or_tray_buttons() {
        let screen = r(0, 0, 1920, 1080);
        let work = r(0, 0, 1920, 1022);
        let size = SIZE { cx: 229, cy: 48 };
        let make = |end| {
            let parts = [r(14, 1022, 394, 1080), r(530, 1022, end, 1080), r(1570, 1022, 1910, 1080)];
            Dock::layout(screen, work, 96, &parts.map(|r| (HWND::default(), r)))
        };
        let dock = make(1100);
        let p = dock.origin(size, None).unwrap();
        assert_eq!(p.x, 1108);
        assert!(dock.origin(size, Some(5000)).unwrap().x + size.cx < 1570);
        assert!(make(1400).origin(size, None).is_none());
        let hidden = Dock::layout(screen, work, 96, &[]);
        assert!(hidden.origin(size, None).is_none());
        let merged = Dock::layout(screen, work, 96, &[(HWND::default(), r(0, 1022, 1920, 1080))]);
        assert_eq!(merged.origin(size, None), Some(POINT { x: 400, y: 1027 }));
    }

    #[test]
    fn region_is_measured_in_screen_pixels_and_strip_does_not_depend_on_a_visible_parent() {
        let _serial = MENU_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        unsafe {
            let hinst = GetModuleHandleW(None).unwrap();
            let wc = WNDCLASSW { lpfnWndProc: Some(strip_proc), hInstance: hinst.into(), lpszClassName: STRIP_CLASS, ..Default::default() };
            RegisterClassW(&wc);
            let window = |x, y, w, h| {
                CreateWindowExW(
                    WS_EX_NOACTIVATE | WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOOLWINDOW,
                    w!("STATIC"),
                    None,
                    WS_POPUP,
                    x,
                    y,
                    w,
                    h,
                    None,
                    None,
                    None,
                    None,
                )
                .unwrap()
            };
            let marker = window(0, 0, 0, 0);
            let group = window(6, 600, 406, 68);
            SetLayeredWindowAttributes(group, COLORREF(0), 0, LWA_ALPHA).unwrap();
            SetWindowRgn(group, Some(CreateRectRgn(8, 8, 386, 66)), false);
            let _ = ShowWindow(group, SW_SHOWNOACTIVATE);
            let mut parts = Parts { pid: std::process::id(), rects: vec![] };
            let _ = EnumWindows(Some(collect), LPARAM(&mut parts as *mut _ as isize));
            let found = parts.rects.into_iter().find(|t| t.0 == group).unwrap().1;
            assert_eq!(found, r(14, 608, 392, 666));
            let mut dock = Dock::layout(r(0, 0, 1920, 666), r(0, 0, 1920, 608), 96, &[(group, found)]);
            dock.pid = std::process::id();
            dock.system = group;
            dock.bar = marker;
            let mut app = App { main: marker, choice: "main".into(), background: true, ..Default::default() };
            app.change_dock(Some(dock));
            app.rusty_x = None;
            assert!(app.ensure_strip());
            let strip = app.strip;
            assert!(is_our_strip(strip) && !is_child(strip));
            assert_eq!(GetWindow(strip, GW_OWNER).unwrap(), marker);
            // Use almost transparent pixels for this short-lived test.
            app.mv.size = SIZE { cx: 200, cy: 48 };
            app.mv.px = vec![0x01000000; 200 * 48];
            app.place_rusty_strip(dock);
            let mut placed = RECT::default();
            GetWindowRect(strip, &mut placed).unwrap();
            assert!(IsWindowVisible(strip).as_bool() && !IsWindowVisible(marker).as_bool());
            assert_eq!(placed, r(400, 613, 600, 661));
            assert!(app.ensure_strip() && app.strip == strip && app.background);
            let (avoid, monitor) = dock.menu_bounds(strip);
            assert_eq!(monitor, dock.screen);
            assert_eq!(avoid, r(0, 604, 1920, 666));
            // A click-through backdrop can be put above us when the menu
            // takes focus. Simulate the change twice, including a re-entry.
            let glass = window(0, 608, 1920, 58);
            SetLayeredWindowAttributes(glass, COLORREF(0), 0, LWA_ALPHA).unwrap();
            let guard = MenuGuard::enter().unwrap();
            // The group's untrimmed rect ends at 412, over the first
            // 12 pixels of our strip. The visible region ends at 392.
            SetWindowPos(group, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE).unwrap();
            assert!(!dock.covered(strip, placed));
            for _ in 0..2 {
                SetWindowPos(glass, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW | SWP_NOACTIVATE).unwrap();
                assert!(dock.covered(strip, placed));
                assert!(MenuGuard::enter().is_none());
                assert!(MENU_OPEN.load(std::sync::atomic::Ordering::SeqCst));
                app.place();
                assert!(!dock.covered(strip, placed));
                assert!(IsWindowVisible(strip).as_bool());
                GetWindowRect(strip, &mut placed).unwrap();
                assert_eq!(placed, r(400, 613, 600, 661));
            }
            DestroyWindow(glass).unwrap();
            app.place_rusty_strip(Dock { shown: false, ..dock });
            app.place();
            assert!(!IsWindowVisible(strip).as_bool());
            drop(guard);
            assert!(!MENU_OPEN.load(std::sync::atomic::Ordering::SeqCst));
            app.change_dock(None);
            assert!(!IsWindow(Some(strip)).as_bool());
            DestroyWindow(group).unwrap();
            DestroyWindow(marker).unwrap();
        }
    }
}

#[cfg(test)]
mod render_tests {
    use super::*;

    #[test]
    fn dock_sample_has_transparent_spacing_and_three_clickable_readings() {
        let mut app = App {
            test_scale: Some(1.0),
            light: false,
            text_bold: true,
            text_size: 14,
            show_bar: true,
            level_colors: true,
            background: false,
            level_frame: true,
            ..Default::default()
        };
        // Seed the device look cache so the sample does not depend on user preferences.
        let samples = [("mouse", DeviceKind::Mouse, 100), ("keyboard", DeviceKind::Keyboard, 96), ("headset", DeviceKind::Headset, -1)];
        let mut items = Vec::new();
        for (i, (name, kind, percent)) in samples.into_iter().enumerate() {
            let key = format!("dock-test:{name}");
            app.dev_looks.insert(
                key.clone(),
                DevLook { threshold: 15, red_icon: false, glow: false, color: settings::IconColor::Taskbar, icon: None, buds: settings::BudsStyle::Together },
            );
            let d = DeviceStatus { key: key.clone(), name: name.into(), kind, percent, asleep: percent < 0, ..Default::default() };
            items.push(Item { key, dev: Some(d), vis: Some(i), f: 1.0, p: 1.0 });
        }
        let mut v = View::default();
        let target = Target { s: 1.0, vertical: false, extent: 48, shift_y: 0.0 };
        app.render(&mut v, items, target, HWND(usize::MAX as *mut _));
        let w = v.size.cx as usize;
        assert_eq!(v.size.cy, 48);
        assert!(w > 120);
        assert_eq!(v.px.len(), w * 48);

        // Alpha of one keeps gaps clickable. A visible plate or grip would paint this region.
        const EMPTY: u32 = 0x0100_0000;
        assert!(v.px.iter().all(|p| p >> 24 != 0));
        assert!(v.px.iter().filter(|&&p| p == EMPTY).count() > v.px.len() / 2);
        assert!(v.px.chunks_exact(w).all(|row| row[..6].iter().chain(&row[w - 6..]).all(|&p| p == EMPTY)));
        assert!(v.px[..8 * w].iter().chain(&v.px[40 * w..]).all(|&p| p == EMPTY));

        assert_eq!(v.hits.len(), 3);
        let mut end = 0;
        for (i, &(left, right, index)) in v.hits.iter().enumerate() {
            assert_eq!((left, index), (end, i));
            assert!(right - left > 40 && right <= v.size.cx);
            end = right;
            assert_eq!(v.items[index].dev.as_ref().unwrap().level(), ["100%", "96%", "?"][i]);
            let (l, r) = (left as usize, right as usize);
            let row = |y: usize| &v.px[y * w + l..y * w + r];
            let green = |p: u32| ((p >> 8) & 255) > ((p >> 16) & 255) + 15;
            // Icons are on the left, labels on the right and bars below them.
            let middle = (r - l) / 2;
            assert!((12..32).any(|y| row(y)[..middle].iter().any(|&p| p >> 24 > 32)));
            let label = (10..26).flat_map(|y| row(y)[middle..].iter().copied());
            if i < 2 {
                assert!(label.filter(|&p| green(p)).count() > 10);
                assert!((29..40).any(|y| row(y).iter().filter(|&&p| green(p)).count() >= 32));
            } else {
                assert!(label.filter(|&p| p >> 24 > 32).count() > 3);
                assert!((0..48).all(|y| row(y).iter().all(|&p| !green(p))));
            }
        }
        assert_eq!(end, v.size.cx);
    }
}
