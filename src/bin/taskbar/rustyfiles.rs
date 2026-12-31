//! Use the regular strip renderer over the gap beside RustyFiles' Start
//! group. No foreign parent, hooks into other processes or edits to the Dock.
use super::*;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetCapture, SetCapture};

#[path = "dock_displays.rs"]
mod displays;

// The island HWND is only a routing key for the existing mirror renderer.
// Keep placement by monitor identity, even when RustyFiles recreates the island.
pub(super) struct Display {
    dock: Dock,
    id: String,
    layout: Layout,
}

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

    pub(super) fn contains(self, x: i32, y: i32) -> bool {
        (self.screen.left..self.screen.right).contains(&x) && (self.left.top..self.screen.bottom).contains(&y)
    }

    fn layout(screen: RECT, work: RECT, dpi: u32, windows: &[(HWND, RECT)]) -> Self {
        let width = screen.right - screen.left;
        let middle = screen.left + width / 2;
        let edge = screen.bottom;
        let dp = |n| px(n, dpi);
        let rects = || windows.iter().map(|w| w.1).filter(|&r| displays::near(screen, dpi, r));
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

    pub(super) fn target(self, lay: &Layout) -> Target {
        let h = self.left.bottom - self.left.top;
        Target { s: self.dpi as f32 / 96.0, extent: h.clamp(px(24, self.dpi), px(48, self.dpi)), vertical: false, shift_y: lay.offset_y as f32 }
    }

    fn origin(self, size: SIZE, lay: &Layout) -> Option<POINT> {
        if !self.shown || size.cx <= 1 || size.cy <= 0 {
            return None;
        }
        let gap = px(8, self.dpi);
        let room = |l: i32, r: i32| {
            let (min, max) = (l.max(self.screen.left) + gap, r.min(self.screen.right) - gap - size.cx);
            (min <= max).then_some((min, max))
        };
        let before = room(self.left.right, self.first_app);
        let after = room(self.last_app, self.tray);
        // If a group grows, borrow the other gap only until the preferred one fits again.
        // A large offset must never move the strip through the application buttons.
        let x = match lay.side {
            SIDE_LEFT => before.or(after)?.0,
            SIDE_BEFORE => before.map(|b| b.1).or_else(|| after.map(|a| a.0))?,
            SIDE_ICONS => after.map(|a| a.0).or_else(|| before.map(|b| b.1))?,
            SIDE_FREE => {
                let end = self.screen.right - self.screen.left;
                let wanted = self.screen.left + hand_x(lay.free_x.clamp(-32000, 32000), size.cx, end, self.dpi as f32 / 96.0);
                [before, after].into_iter().flatten().map(|(l, r)| wanted.clamp(l, r)).min_by_key(|x| x.abs_diff(wanted))?
            }
            _ => {
                let (min, max) = after.or(before)?;
                (max - px(lay.offset.min(POSITION_MAX) as i32, self.dpi)).max(min)
            }
        };
        Some(POINT { x, y: (self.left.top + self.left.bottom - size.cy).div_euclid(2) })
    }

    // The arrows in the dashboard advance to the next distinct available position.
    pub(super) fn step(self, size: SIZE, lay: &Layout, step: isize) -> Option<u32> {
        let x = self.origin(size, lay)?.x;
        let mut candidate = lay.clone();
        candidate.offset = 0;
        [SIDE_LEFT, SIDE_BEFORE, SIDE_ICONS, SIDE_RIGHT]
            .into_iter()
            .filter_map(|side| {
                candidate.side = side;
                let next = self.origin(size, &candidate)?.x;
                ((next - x).signum() as isize == step).then_some((next.abs_diff(x), side))
            })
            .min_by_key(|pair| pair.0)
            .map(|pair| pair.1)
    }
}

fn layout_key() -> String {
    format!(r"{SETTINGS_KEY}\RustyFiles")
}

fn display_key(id: &str) -> String {
    format!(r"{}\Widgets\{}", layout_key(), id.replace(['\\', '/'], "#"))
}

// Start with the user's taskbar choice. An existing manually placed Dock
// strip keeps its position until a new side is chosen in Settings.
fn initial_layout(mut native: Layout, previous_x: Option<u32>) -> Layout {
    native.side = side_of(&native);
    native.dock = 0;
    if let Some(x) = previous_x {
        native.side = SIDE_FREE;
        native.free_x = x.min(32000) as i32;
    }
    native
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
    pub(super) fn other_bars(&self) -> Vec<HWND> {
        if self.rusty.is_some() { self.rusty_others.iter().map(|d| d.dock.bar).collect() } else { secondary_taskbars() }
    }

    pub(super) fn monitor_for(&self, bar: HWND) -> String {
        if let Some(other) = self.rusty_others.iter().find(|d| d.dock.bar == bar) {
            return other.id.clone();
        }
        if let Some(dock) = self.rusty.filter(|_| bar == self.taskbar)
            && let Some(mi) = displays::info(dock.screen)
        {
            return batteryhub::util::monitor_id(&batteryhub::util::from_wide(&mi.szDevice));
        }
        monitor_id(bar)
    }

    pub(super) fn other_monitors(&self) -> Vec<(String, String)> {
        self.other_bars()
            .into_iter()
            .take(ID_MONITOR_GONE - ID_MONITOR_FIRST)
            .map(|b| {
                let screen = self.rusty_others.iter().find(|d| d.dock.bar == b).and_then(|d| displays::info(d.dock.screen));
                (self.monitor_for(b), label_for(screen.or_else(|| monitor_info(b))))
            })
            .collect()
    }

    // An open settings panel can still point to a parked window after a
    // monitor change. Address the chosen copy, including during menu rebuild.
    pub(super) fn settings_strip(&self, requested: HWND) -> HWND {
        if self.rusty.is_none() || self.is_sensor(requested) {
            return requested;
        }
        let (bars, hide) = self.chosen_bars();
        if hide {
            return bars.first().and_then(|b| self.widget_strip(*b)).unwrap_or(self.strip);
        }
        if bars.contains(&self.bar_of(requested)) { requested } else { self.strip }
    }

    pub(super) fn dock_on(&self, bar: HWND) -> Option<Dock> {
        if bar == self.taskbar { self.rusty } else { self.rusty_others.iter().find(|d| d.dock.bar == bar).map(|d| d.dock) }
    }

    pub(super) fn dock_for(&self, strip: HWND) -> Option<Dock> {
        if strip == self.strip {
            return self.rusty;
        }
        self.rusty?;
        let &(bar, _) = self.mirrors.iter().chain(&self.parked).find(|m| m.1 == strip)?;
        self.dock_on(bar)
    }

    pub(super) fn on_dock(&self, strip: HWND) -> bool {
        self.dock_for(strip).is_some()
    }

    fn own_dock(&self, strip: HWND) -> Option<usize> {
        if self.mirroring || strip == self.strip {
            return None;
        }
        let bar = self.bar_of(strip);
        self.rusty_others.iter().position(|d| d.dock.bar == bar)
    }

    pub(super) fn dock_layout(&self, strip: HWND) -> &Layout {
        self.own_dock(strip).map_or(&self.rusty_layout, |i| &self.rusty_others[i].layout)
    }

    // The settings panel and its commands must refer to the same placement.
    // Explorer's free positions and its rules for closing gaps stay independent.
    pub(super) fn position_of(&self, strip: HWND) -> Layout {
        if self.on_dock(strip) { self.dock_layout(strip).clone() } else { self.layout_of(strip) }
    }

    pub(super) fn note_dock_layout(&mut self, strip: HWND, save: bool, change: impl FnOnce(&mut Layout)) {
        if let Some(i) = self.own_dock(strip) {
            change(&mut self.rusty_others[i].layout);
        } else {
            change(&mut self.rusty_layout);
        }
        if save {
            self.save_dock_layout(strip);
        }
    }

    fn save_dock_layout(&self, strip: HWND) {
        let key = self.own_dock(strip).map_or_else(layout_key, |i| display_key(&self.rusty_others[i].id));
        save_layout(&key, self.dock_layout(strip));
    }

    pub(super) fn unmirror_docks(&mut self) {
        for other in &mut self.rusty_others {
            let key = display_key(&other.id);
            if load_layout_at(&key, &self.rusty_layout.look).is_none() {
                other.layout = self.rusty_layout.clone();
                save_layout(&key, &other.layout);
            }
        }
    }

    pub(super) fn keep_dock_visible(&self) {
        if let Some(dock) = self.rusty {
            dock.keep_above(self.strip);
            for &(bar, strip) in &self.mirrors {
                if let Some(other) = self.dock_on(bar) {
                    other.keep_above(strip);
                }
            }
        }
    }

    pub(super) fn retire_dock_copy(&mut self, strip: HWND) {
        take_press(strip);
        self.mirror_in.retain(|m| m.0 != strip);
        self.glides.borrow_mut().retain(|g| g.strip != strip);
        if self.tip_on == strip || self.hovered == strip || self.card_pinned.as_ref().is_some_and(|p| p.1 == strip) {
            self.hide_tip();
        }
    }

    pub(super) fn sync_rustyfiles(&mut self) {
        if MENU_OPEN.load(std::sync::atomic::Ordering::Relaxed) || self.pull.is_some() || self.moving.is_some() || self.drag.is_some() {
            return;
        }
        let previous: Vec<_> = self.rusty_others.iter().map(|d| d.dock).collect();
        let (next, others) = if self.icons_mode { Default::default() } else { displays::detect(self.rusty, &previous) };
        self.change_dock(next);
        // A monitor can be replaced at the same coordinates. Use the same
        // stable IDs as the native picker, even while an island is offscreen.
        let found = others.into_iter().filter_map(|dock| {
            let mi = displays::info(dock.screen)?;
            let id = batteryhub::util::monitor_id(&batteryhub::util::from_wide(&mi.szDevice));
            (!id.is_empty()).then_some((dock, id))
        });
        self.update_displays(found);
    }

    fn update_displays(&mut self, found: impl IntoIterator<Item = (Dock, String)>) {
        let mut old = std::mem::take(&mut self.rusty_others);
        for (dock, id) in found {
            let layout = if let Some(i) = old.iter().position(|d| d.id == id) {
                let before = old.swap_remove(i);
                if before.dock != dock {
                    self.painted_for = Default::default();
                }
                before.layout
            } else {
                self.painted_for = Default::default();
                let key = display_key(&id);
                load_layout_at(&key, &self.rusty_layout.look).unwrap_or_else(|| {
                    if !self.mirroring {
                        save_layout(&key, &self.rusty_layout);
                    }
                    self.rusty_layout.clone()
                })
            };
            self.rusty_others.push(Display { dock, id, layout });
        }
        if !old.is_empty() {
            self.painted_for = Default::default();
        }
    }

    fn change_dock(&mut self, next: Option<Dock>) {
        let old = self.rusty;
        if old == next {
            return;
        }
        self.painted_for = Default::default();
        if old.is_some() == next.is_some() {
            self.rusty = next;
            return;
        }
        self.primary_hidden = false;
        self.drop_mirrors();
        self.rusty_others.clear();
        self.rusty = next;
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
        if next.is_some() {
            self.rusty_layout = load_layout_at(&layout_key(), &self.main_look()).unwrap_or_else(|| {
                let mut native = self.main_layout();
                if native.side == SIDE_RIGHT && native.offset == 0 && batteryhub::util::reg_get_dword(SETTINGS_KEY, "WidgetLeft").is_none() {
                    native.side = SIDE_LEFT;
                }
                initial_layout(native, batteryhub::util::reg_get_dword(SETTINGS_KEY, "RustyFilesX"))
            });
        }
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

    pub(super) fn place_rusty_strip(&self, strip: HWND, dock: Dock) {
        if strip.0.is_null() {
            return;
        }
        let Some(view) = self.view(strip) else { return };
        let size = view.size;
        let front = unsafe { GetForegroundWindow() };
        // New copies start at (0, 0), even if their Dock is on the left.
        let here = if strip == self.strip { strip } else { dock.bar };
        let fullscreen = owner(front) != dock.pid && float::fullscreen_there(here);
        let hidden = if strip == self.strip { self.primary_hidden } else { float::is_out(self, strip) };
        let eligible = dock.shown && !hidden && !fullscreen && !self.fallback && size.cx > 1 && size.cy > 0;
        let pos = dock.origin(size, self.dock_layout(strip)).filter(|_| eligible);
        // Only a real shortage of space should trigger the original temporary
        // fallback. A hidden Dock, e.g. during a game, needs no tray icons.
        self.rooms.borrow_mut().insert(dock.bar.0 as isize, !eligible || pos.is_some());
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
                let px = if strip == self.hovered && view.lit.len() == view.px.len() { &view.lit } else { &view.px };
                self.push_px_at(strip, px, size, Some(pos));
            }
            if !visible {
                let _ = SetWindowPos(strip, Some(HWND_TOPMOST), pos.x, pos.y, size.cx, size.cy, SWP_NOACTIVATE | SWP_SHOWWINDOW);
            } else {
                dock.keep_above(strip);
            }
        }
    }

    pub(super) fn press_dock_strip(&mut self, strip: HWND, lp: LPARAM) {
        self.drag_moved = false;
        if self.lock_order || !ctrl_down() {
            return;
        }
        self.hide_tip();
        let mut pt = mouse_point(lp.0);
        unsafe {
            if ClientToScreen(strip, &mut pt).as_bool() {
                SetCapture(strip);
                if GetCapture() == strip {
                    self.pull = Some((strip, pt.x));
                }
            }
        }
    }

    pub(super) fn begin_dock_move(&mut self, strip: HWND, pt: POINT) {
        let mut r = RECT::default();
        if self.lock_order || unsafe { !IsWindowVisible(strip).as_bool() || GetWindowRect(strip, &mut r).is_err() } {
            return;
        }
        // A Ctrl-drag keeps its original grip. A move from the settings
        // panel starts with the middle of the strip under the pointer.
        let grab = self.pull.map_or((r.right - r.left) / 2, |(_, start)| start - r.left);
        self.hide_tip();
        unsafe {
            if self.pull.is_none() {
                let _ = SetForegroundWindow(strip);
            }
            SetCapture(strip);
            if GetCapture() != strip {
                self.pull = None;
                return;
            }
        }
        self.moving = Some((strip, grab, self.dock_layout(strip).clone()));
        self.move_dock_strip(strip, pt.x - grab, false);
    }

    // The last mouse move may still be waiting for TIMER_MOVE when the click arrives.
    pub(super) fn finish_dock_step(&mut self, strip: HWND, lp: LPARAM) {
        if let Some((moving, grab, _)) = self.moving
            && moving == strip
            && self.on_dock(strip)
        {
            let mut pt = mouse_point(lp.0);
            if unsafe { ClientToScreen(strip, &mut pt) }.as_bool() {
                self.move_dock_strip(strip, pt.x - grab, false);
            }
        }
    }

    pub(super) fn move_dock_strip(&mut self, strip: HWND, left: i32, save: bool) {
        let Some(dock) = self.dock_for(strip) else { return };
        let Some(size) = self.view(strip).map(|v| v.size) else { return };
        let free = |x| hand_free_x(x - dock.screen.left, size.cx, dock.screen.right - dock.screen.left, dock.dpi as f32 / 96.0);
        self.note_dock_layout(strip, save, |lay| {
            lay.side = SIDE_FREE;
            lay.free_x = free(left);
            // Remember the visible position, not a point underneath a Dock button.
            if let Some(p) = dock.origin(size, lay) {
                lay.free_x = free(p.x);
            }
        });
        self.place_rusty_strip(strip, dock);
    }

    pub(super) fn end_dock_move(&mut self, strip: HWND, before: Layout, keep: bool) {
        self.pull = None;
        self.moved_at = None;
        if keep && !self.lock_order {
            self.save_dock_layout(strip);
            batteryhub::dashboard::preferences::changed();
        } else {
            self.note_dock_layout(strip, false, |l| *l = before);
        }
        for h in std::iter::once(self.strip).chain(self.mirrors.iter().map(|m| m.1)) {
            if (self.mirroring || h == strip)
                && let Some(dock) = self.dock_for(h)
            {
                self.place_rusty_strip(h, dock);
            }
        }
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

    fn side(side: u32) -> Layout {
        Layout { side, ..Default::default() }
    }

    fn free(free_x: i32) -> Layout {
        Layout { free_x, ..side(SIDE_FREE) }
    }

    #[test]
    fn display_selection_survives_reordering_hiding_and_reconnecting() {
        let _serial = MENU_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let home = r(0, 0, 1920, 1080);
        let left = r(-2560, -360, 0, 1080);
        let right = r(1920, 0, 3840, 1080);
        let make = |screen: RECT, dpi, bar: usize| {
            let band = RECT { top: screen.bottom - px(58, dpi), ..screen };
            let bar = HWND(bar as *mut _);
            Dock { bar, ..Dock::layout(screen, screen, dpi, &[(bar, band)]) }
        };
        let (a, b, c) = (make(home, 96, 1), make(left, 144, 2), make(right, 96, 3));
        let h = |n: usize| HWND(n as *mut _);
        let mut app = App { taskbar: a.bar, strip: h(4), rusty: Some(a), rusty_layout: side(SIDE_ICONS), mirroring: true, ..Default::default() };
        app.update_displays([(b, "left".into()), (c, "right".into())]);
        app.parked = vec![(b.bar, h(5)), (c.bar, h(6))];
        app.choice = "main".into();
        assert_eq!(app.chosen_bars(), (vec![], false));
        assert_eq!(app.settings_strip(h(5)), h(4));
        app.choice = "all".into();
        assert_eq!(app.chosen_bars(), (vec![b.bar, c.bar], false));
        assert_eq!(app.settings_strip(h(5)), h(5));
        app.choice = "left".into();
        assert_eq!(app.settings_strip(h(4)), h(5));
        assert_eq!(app.chosen_bars(), (vec![b.bar], true));
        app.update_displays([(c, "right".into()), (Dock { shown: false, ..b }, "left".into())]);
        assert_eq!(app.chosen_bars(), (vec![b.bar], true));
        assert!(!app.dock_for(h(5)).unwrap().shown);
        assert_eq!(app.dock_for(h(6)), Some(c));
        assert!(app.dock_for(h(7)).is_none());
        app.update_displays([(c, "right".into())]);
        assert_eq!(app.chosen_bars(), (vec![], false));
        assert_eq!(app.settings_strip(h(5)), app.strip);
        app.update_displays([(c, "right".into()), (make(left, 120, 8), "left".into())]);
        assert_eq!(app.chosen_bars(), (vec![h(8)], true));
        assert_eq!(app.dock_on(h(8)).unwrap().dpi, 120);
    }

    #[test]
    fn copies_share_or_restore_their_own_positions_without_changing_explorer() {
        let _serial = MENU_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let screen = r(-2880, -540, 0, 1080);
        let bar = HWND(2 as *mut _);
        let other = Dock { bar, ..Dock::layout(screen, screen, 144, &[(bar, r(-2880, 993, 0, 1080))]) };
        let main = HWND(3 as *mut _);
        let copy = HWND(4 as *mut _);
        let mut app = App {
            strip: main,
            rusty: Some(Dock::layout(r(0, 0, 1920, 1080), RECT::default(), 96, &[])),
            rusty_layout: side(SIDE_LEFT),
            mirroring: true,
            mirrors: vec![(bar, copy)],
            ..Default::default()
        };
        let native = app.main_layout();
        let id = r"\\?\DISPLAY#mock#2";
        app.update_displays([(other, id.into())]);
        app.note_layout(copy, false, |l| l.side = SIDE_BEFORE);
        assert_eq!(app.position_of(main).side, SIDE_BEFORE);
        app.unmirror_docks();
        app.mirroring = false;
        app.note_layout(copy, true, |l| (l.side, l.offset, l.offset_y) = (SIDE_RIGHT, 30, -5));
        assert_eq!(app.position_of(main).side, SIDE_BEFORE);
        let size = SIZE { cx: 300, cy: 72 };
        let x = |app: &App| other.origin(size, app.dock_layout(copy)).unwrap().x;
        assert_eq!(x(&app), other.tray - 300 - px(38, 144));
        assert_eq!(other.target(app.dock_layout(copy)).shift_y, -5.0);
        app.mirroring = true;
        assert_eq!(x(&app), other.first_app - 312);
        app.update_displays([]);
        app.update_displays([(other, id.into())]);
        app.unmirror_docks();
        app.mirroring = false;
        assert_eq!(x(&app), other.tray - 300 - px(38, 144));
        assert_eq!(app.position_of(copy).offset_y, -5);
        assert!(app.main_layout() == native);
        assert!(batteryhub::install::delete_tree(batteryhub::install::HKCU, &display_key(id)));
    }

    #[test]
    fn follows_the_icons_and_returns_to_the_selected_gap_after_it_was_full() {
        let size = SIZE { cx: 200, cy: 48 };
        let screen = r(0, 0, 1920, 1080);
        let layout = |first, last| {
            let island = |l, r1| (HWND::default(), r(l, 1022, r1, 1080));
            Dock::layout(screen, screen, 96, &[island(0, 390), island(first, last), island(1590, 1920)])
        };
        let (before, after) = (side(SIDE_BEFORE), side(SIDE_ICONS));
        let original = layout(800, 1100);
        assert_eq!(original.origin(size, &before).unwrap().x, 592);
        assert_eq!(original.origin(size, &after).unwrap().x, 1108);
        assert_eq!(layout(720, 1280).origin(size, &before).unwrap().x, 512);
        assert_eq!(layout(720, 1280).origin(size, &after).unwrap().x, 1288);
        assert_eq!(layout(550, 1200).origin(size, &before).unwrap().x, 1208);
        assert_eq!(layout(800, 1500).origin(size, &after).unwrap().x, 592);
        assert!(layout(550, 1500).origin(size, &before).is_none());
        assert_eq!(original.origin(size, &before).unwrap().x, 592);
        for [left, right] in [[SIDE_LEFT, SIDE_BEFORE], [SIDE_BEFORE, SIDE_ICONS], [SIDE_ICONS, SIDE_RIGHT]] {
            assert_eq!(original.step(size, &side(left), 1), Some(right));
            assert_eq!(original.step(size, &side(right), -1), Some(left));
        }
    }

    #[test]
    fn settings_survive_dock_restart_without_repositioning_explorer() {
        let _serial = MENU_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let screen = r(0, 0, 1920, 1080);
        let dock = Dock::layout(screen, screen, 96, &[(HWND::default(), r(0, 1022, 1920, 1080))]);
        let mut app = App { side: SIDE_ICONS, offset: 20, offset_y: -5, ..Default::default() };
        let native = app.main_layout();
        assert_eq!(initial_layout(native.clone(), None).side, SIDE_ICONS);
        let old = initial_layout(native.clone(), Some(540));
        assert_eq!((old.side, old.free_x), (SIDE_FREE, 540));
        app.change_dock(Some(dock));
        app.rusty_layout = old;
        let strip = app.strip;
        app.note_layout(strip, true, |l| l.side = SIDE_BEFORE);
        assert_eq!(app.position_of(strip).side, SIDE_BEFORE);
        assert_eq!(dock.origin(SIZE { cx: 200, cy: 48 }, &app.rusty_layout).unwrap().x, dock.first_app - 208);
        app.note_layout(strip, true, |l| (l.side, l.offset, l.offset_y) = (SIDE_RIGHT, 70, 10));
        app.change_dock(None);
        assert!(app.main_layout() == native);
        app.change_dock(Some(dock));
        let restored = app.position_of(app.strip);
        assert_eq!((restored.side, restored.offset, restored.offset_y), (SIDE_RIGHT, 70, 10));
        assert_eq!(dock.target(&restored).shift_y, 10.0);
        app.change_dock(None);
        assert!(app.main_layout() == native);
        assert!(batteryhub::install::delete_tree(batteryhub::install::HKCU, &layout_key()));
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
                let size = SIZE { cx: px(229, dpi), cy: dock.target(&side(SIDE_LEFT)).extent };
                let p = dock.origin(size, &side(SIDE_LEFT)).unwrap();
                assert_eq!(p.x, px(400, dpi));
                assert!((p.y * 2 + size.cy - left.top - left.bottom).abs() <= 1);
                assert!(p.x + size.cx < dock.first_app);
                assert_eq!(dock.origin(size, &free(540)).unwrap().x, px(540, dpi));
                assert_eq!(dock.origin(size, &free(0)), Some(p));
                let gap = px(8, dpi);
                let at = |lay: Layout| dock.origin(size, &lay).unwrap().x;
                assert_eq!(at(side(SIDE_BEFORE)) + size.cx + gap, px(1082, dpi));
                assert_eq!(at(side(SIDE_ICONS)), px(1480, dpi) + gap);
                let right = px(2210, dpi) - size.cx - gap;
                assert_eq!(at(side(SIDE_RIGHT)), right);
                assert_eq!(at(Layout { offset: 30, ..side(SIDE_RIGHT) }), right - px(30, dpi));
                assert_eq!(at(Layout { offset: POSITION_MAX, ..side(SIDE_RIGHT) }), px(1480, dpi) + gap);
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
        for wanted in [side(SIDE_LEFT), side(SIDE_BEFORE), free(400), free(540)] {
            assert_eq!(dock.origin(size, &wanted).unwrap().x, 788);
        }
        windows.push(island(810, 1100));
        let dock = Dock::layout(screen, work, 96, &windows);
        assert_eq!(dock.origin(size, &free(410)).unwrap().x, 1108);
        windows.push(island(1240, 1400));
        assert!(Dock::layout(screen, work, 96, &windows).origin(size, &side(SIDE_LEFT)).is_none());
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
        let p = dock.origin(size, &side(SIDE_LEFT)).unwrap();
        assert_eq!(p.x, 1108);
        assert!(dock.origin(size, &free(5000)).unwrap().x + size.cx < 1570);
        assert!(make(1400).origin(size, &side(SIDE_LEFT)).is_none());
        let hidden = Dock::layout(screen, work, 96, &[]);
        assert!(hidden.origin(size, &side(SIDE_LEFT)).is_none());
        let merged = Dock::layout(screen, work, 96, &[(HWND::default(), r(0, 1022, 1920, 1080))]);
        assert_eq!(merged.origin(size, &side(SIDE_LEFT)), Some(POINT { x: 400, y: 1027 }));
    }

    #[test]
    fn a_secondary_popup_uses_its_own_view_and_returns_after_a_game() {
        let _serial = MENU_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        unsafe {
            let hinst = GetModuleHandleW(None).unwrap();
            RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(strip_proc), hInstance: hinst.into(), lpszClassName: STRIP_CLASS, ..Default::default() });
            let hidden = || CreateWindowExW(WS_EX_TOOLWINDOW, w!("STATIC"), None, WS_POPUP, 0, 0, 1, 1, None, None, None, None).unwrap();
            let (main, island) = (hidden(), hidden());
            let screen = r(0, 0, 1920, 1080);
            let left = r(-2880, -540, 0, 1080);
            // The synthetic Dock controls visibility, independently of any
            // application in front. Start after the first icon has animated in.
            let pid = owner(GetForegroundWindow());
            let home = Dock { bar: main, pid, ..Dock::layout(screen, screen, 96, &[(main, r(0, 1022, 1920, 1080))]) };
            let dock = Dock { bar: island, pid, ..Dock::layout(left, left, 144, &[(island, r(-2880, 993, 0, 1080))]) };
            let mut app =
                App { main, loaded: true, shown: vec![(NONE_KEY.into(), None)], background: true, mirroring: true, choice: "all".into(), ..Default::default() };
            app.change_dock(Some(home));
            app.rusty_layout = side(SIDE_LEFT);
            app.update_displays([(dock, "left".into())]);
            assert!(app.ensure_strip());
            app.sync_mirrors();
            let copy = app.widget_strip(island).unwrap();
            let visible = |h| IsWindowVisible(h).as_bool();
            assert!(strip_on(main, copy, false));
            assert!(visible(copy) && visible(app.strip) && !visible(island));
            assert_eq!((app.mv.scale, app.view(copy).unwrap().scale), (1.0, 1.5));
            assert!(app.background);
            let bounds = || {
                let mut rect = RECT::default();
                GetWindowRect(copy, &mut rect).unwrap();
                rect
            };
            let original = bounds();
            assert!(original.left < 0 && original.right < 0);
            assert_eq!(original.bottom - original.top, 72);
            assert_eq!(dock.menu_bounds(copy).1, left);
            app.choice = "main".into();
            app.sync_mirrors();
            assert!(!visible(copy) && visible(app.strip));
            app.choice = "left".into();
            app.sync_mirrors();
            assert!(visible(copy) && !visible(app.strip));
            assert_eq!(app.settings_strip(app.strip), copy);
            let before = app.position_of(copy);
            app.move_dock_strip(copy, original.left + 90, false);
            assert_eq!(bounds().left, original.left + 90);
            app.end_dock_move(copy, before, false);
            assert_eq!(bounds(), original);
            app.update_displays([(Dock { shown: false, ..dock }, "left".into())]);
            app.sync_mirrors();
            assert!(!visible(copy) && !visible(app.strip));
            assert_eq!(app.rooms.borrow().get(&(island.0 as isize)), Some(&true));
            app.update_displays([(dock, "left".into())]);
            app.sync_mirrors();
            assert!(visible(copy) && !visible(app.strip));
            app.update_displays([]);
            app.sync_mirrors();
            assert!(!IsWindow(Some(copy)).as_bool() && visible(app.strip));
            assert_eq!(app.choice, "left");
            app.change_dock(None);
            DestroyWindow(island).unwrap();
            DestroyWindow(main).unwrap();
        }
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
            app.rusty_layout = side(SIDE_LEFT);
            assert!(app.ensure_strip());
            let strip = app.strip;
            assert!(is_our_strip(strip) && !is_child(strip));
            assert_eq!(GetWindow(strip, GW_OWNER).unwrap(), marker);
            // Use almost transparent pixels for this short-lived test.
            app.mv.size = SIZE { cx: 200, cy: 48 };
            app.mv.px = vec![0x01000000; 200 * 48];
            app.place_rusty_strip(strip, dock);
            let mut placed = RECT::default();
            GetWindowRect(strip, &mut placed).unwrap();
            assert!(IsWindowVisible(strip).as_bool() && !IsWindowVisible(marker).as_bool());
            assert_eq!(placed, r(400, 613, 600, 661));
            assert!(app.ensure_strip() && app.strip == strip && app.background);
            // The last click can arrive before the next throttled mouse move.
            // Use a synthetic grab so this test never captures the user's mouse.
            app.lock_order = true;
            app.begin_dock_move(strip, POINT { x: 520, y: 620 });
            assert!(app.moving.is_none());
            app.lock_order = false;
            app.moving = Some((strip, 30, app.rusty_layout.clone()));
            app.finish_dock_step(strip, LPARAM(150));
            GetWindowRect(strip, &mut placed).unwrap();
            assert_eq!(placed.left, 520);
            assert_eq!(app.position_of(strip).side, SIDE_FREE);
            let (_, _, before) = app.moving.take().unwrap();
            app.end_dock_move(strip, before, false);
            GetWindowRect(strip, &mut placed).unwrap();
            assert_eq!(placed.left, 400);
            assert_eq!(app.position_of(strip).side, SIDE_LEFT);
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
            app.place_rusty_strip(strip, Dock { shown: false, ..dock });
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
        let screen = RECT { left: 0, top: 0, right: 1920, bottom: 1080 };
        let dock = Dock::layout(screen, screen, 96, &[]);
        let target = |offset_y| dock.target(&Layout { offset_y, ..Default::default() });
        app.render(&mut v, items.clone(), target(0), HWND(usize::MAX as *mut _));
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
        let top = |v: &View| v.px.iter().position(|&p| p >> 24 > 32).unwrap() / w;
        let centre = top(&v);
        for shift in [-5, 5, 0] {
            app.render(&mut v, items.clone(), target(shift), HWND(usize::MAX as *mut _));
            assert_eq!(top(&v) as i32, centre as i32 + shift);
            assert_eq!(v.size.cy, 48);
        }
    }
}
