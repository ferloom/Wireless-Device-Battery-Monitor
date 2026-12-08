//! Taskbar widget placement, multi-monitor mirrors, room/squeeze checks, drag-move and tray fallback.
use super::*;

impl App {
    /// The widget of `strip` (the main taskbar's or a copy's).
    pub(super) fn view(&self, strip: HWND) -> Option<&View> {
        if strip == self.strip { Some(&self.mv) } else { self.views.get(&(strip.0 as isize)) }
    }

    pub(super) fn view_mut(&mut self, strip: HWND) -> Option<&mut View> {
        if strip == self.strip { Some(&mut self.mv) } else { self.views.get_mut(&(strip.0 as isize)) }
    }

    /// Whether `strip` is drawn for a vertical taskbar.
    pub(super) fn strip_vertical(&self, strip: HWND) -> bool {
        self.view(strip).map_or(self.vertical, |v| v.vertical)
    }

    /// The main widget's place and order (every widget's with "Mirror other widgets" on).
    pub(super) fn main_layout(&self) -> Layout {
        Layout { side: self.side, offset: self.offset, offset_y: self.offset_y, free_x: self.free_x, dock: 0, order: self.saved_order.clone(), look: self.main_look() }
    }

    pub(super) fn main_look(&self) -> Look {
        Look {
            ring: self.ring,
            compact: self.compact,
            background: self.background,
            badges: self.connection_icons,
            charge_anim: self.charge_anim,
            sources: self.sensor_sources,
            level_colors: self.level_colors,
            percent_off: self.percent_off,
            ring_percent: self.ring_percent,
            show_bar: self.show_bar,
            hidden: self.hidden.clone(),
        }
    }

    /// Whether the widgets of `bar` keep settings of their own.
    pub(super) fn own_bar(&self, bar: HWND) -> bool {
        !self.mirroring && bar != self.taskbar
    }

    /// The device widget (a copy) on the taskbar `bar` of another monitor.
    pub(super) fn widget_strip(&self, bar: HWND) -> Option<HWND> {
        self.mirrors.iter().chain(self.parked.iter()).find(|m| m.0 == bar).map(|m| m.1)
    }

    /// The look of the widgets on the taskbar `bar`.
    pub(super) fn look_for_bar(&self, bar: HWND) -> Look {
        match self.widget_strip(bar) {
            Some(w) if self.own_bar(bar) => self.layout_of(w).look,
            _ => self.main_look(),
        }
    }

    /// Changes the look of the widget the menu was opened on (every widget's while they mirror
    /// the main one). `device` is the one whose "Show on the taskbar" changes, if any.
    pub(super) fn set_look(&mut self, strip: HWND, device: Option<&str>, f: impl FnOnce(&mut Look)) {
        let bar = self.bar_of(strip);
        let also: HashSet<String> = self.hidden.iter().cloned().chain(device.map(str::to_string)).collect();
        match self.widget_strip(bar) {
            Some(w) if self.own_bar(bar) => {
                let mut lay = self.layout_of(w);
                f(&mut lay.look);
                save_layout(&widget_key(bar), &lay);
                settings::set_order(&widget_key(bar), &lay.order);
                save_look(&widget_key(bar), &lay.look, &also);
                if let Some(v) = self.view_mut(w) {
                    v.lay = Some(lay);
                }
            }
            _ => {
                // The other widgets keep what they show: written down before the main one changes.
                if !self.mirroring {
                    let copies: Vec<(HWND, HWND)> = self.mirrors.iter().chain(self.parked.iter()).copied().collect();
                    for (bar, w) in copies {
                        let lay = self.layout_of(w);
                        save_layout(&widget_key(bar), &lay);
                        settings::set_order(&widget_key(bar), &lay.order);
                        save_look(&widget_key(bar), &lay.look, &also);
                        if let Some(v) = self.view_mut(w) {
                            v.lay = Some(lay);
                        }
                    }
                }
                let mut look = self.main_look();
                f(&mut look);
                for (name, (on, was)) in LOOK_VALUES.iter().zip(look.switches().into_iter().zip(self.main_look().switches())) {
                    if on != was {
                        save_dword(name, on as u32);
                    }
                }
                if let Some(device) = device {
                    settings::set_hidden(SETTINGS_KEY, device, look.hidden.contains(device));
                }
                self.apply_look(&look);
                self.hidden = look.hidden;
            }
        }
        self.card_cache.clear();
        self.sync_sensor_thread();
        self.last_place = Default::default();
        self.paint();
        self.tick();
    }

    /// A new style pops in on every widget it changed (the menu was opened on `strip`): all of
    /// them while they mirror the main one, else those of its taskbar.
    pub(super) fn pop_changed(&mut self, strip: HWND) {
        let bar = self.bar_of(strip);
        let widgets: Vec<(HWND, HWND)> =
            std::iter::once((self.taskbar, self.strip)).chain(self.mirrors.iter().chain(&self.sensor_strips).copied()).collect();
        for (b, w) in widgets {
            if (self.mirroring || b == bar) && !w.0.is_null() && unsafe { IsWindowVisible(w).as_bool() } {
                self.start_pop(w, false);
            }
        }
    }

    pub(super) fn apply_look(&mut self, look: &Look) {
        self.ring = look.ring;
        self.compact = look.compact;
        self.background = look.background;
        self.connection_icons = look.badges;
        self.charge_anim = look.charge_anim;
        self.level_colors = look.level_colors;
        self.sensor_sources = look.sources;
        self.percent_off = look.percent_off;
        self.ring_percent = look.ring_percent;
        self.show_bar = look.show_bar;
    }

    /// Draws with the look of one widget, the main one's put back afterwards.
    pub(super) fn with_look<T>(&mut self, look: &Look, draw: impl FnOnce(&mut App) -> T) -> T {
        let main = self.main_look();
        self.apply_look(look);
        let result = draw(self);
        self.apply_look(&main);
        result
    }

    /// A temperature drawn in the warning colour ("Turn red from").
    pub(super) fn hot(&self, celsius: i32) -> bool {
        let from = if self.hot_from == 0 { batteryhub::sysmon::HOT_C } else { self.hot_from };
        from > 0 && celsius >= from
    }

    pub(super) fn repaint_temperatures(&mut self) {
        self.card_cache = Default::default();
        self.paint();
        self.tick();
    }

    pub(super) fn set_text_style(&mut self, size: u32, bold: bool) {
        self.text_size = size;
        self.text_bold = bold;
        save_dword("TextSize", size);
        save_dword("TextBold", bold as u32);
        self.fonts = None;
        self.fonts_more.clear();
        self.last_place = Default::default();
        self.paint();
        self.tick();
    }

    /// `strip` is a sensors' widget.
    pub(super) fn is_sensor(&self, strip: HWND) -> bool {
        self.sensor_strips.iter().any(|m| m.1 == strip)
    }

    /// Registry key of the place of the sensors' widget on `bar`.
    pub(super) fn sensor_key(&self, bar: HWND) -> String {
        if self.own_bar(bar) { format!("{}\\Sensors", widget_key(bar)) } else { format!("{SETTINGS_KEY}\\Sensors") }
    }

    /// Place and order of the sensors' widget on `bar` (next to the clock until moved).
    pub(super) fn sensor_layout(&self, bar: HWND) -> Layout {
        let key = self.sensor_key(bar);
        if let Some(lay) = self.sensor_lays.borrow().get(&key) {
            return lay.clone();
        }
        let lay = load_layout_at(&key, &self.main_look()).unwrap_or_default();
        self.sensor_lays.borrow_mut().insert(key, lay.clone());
        lay
    }

    /// `strip` is a copy with its own place and order ("Mirror other widgets" off).
    pub(super) fn own_layout(&self, strip: HWND) -> bool {
        !self.mirroring && strip != self.strip && self.mirrors.iter().chain(self.parked.iter()).any(|m| m.1 == strip)
    }

    /// Place and order of the widget in `strip`.
    pub(super) fn layout_of(&self, strip: HWND) -> Layout {
        if self.is_sensor(strip) {
            return self.sensor_layout(self.bar_of(strip));
        }
        if self.own_layout(strip)
            && let Some(lay) = self.view(strip).and_then(|v| v.lay.clone())
        {
            return lay;
        }
        if self.own_layout(strip) {
            return load_layout(self.bar_of(strip), &self.main_look()).unwrap_or_else(|| self.main_layout());
        }
        self.main_layout()
    }

    /// Taskbar of `strip` (the main one for the main strip or an unknown window).
    pub(super) fn bar_of(&self, strip: HWND) -> HWND {
        self.mirrors.iter().chain(self.parked.iter()).chain(self.sensor_strips.iter()).find(|m| m.1 == strip).map_or(self.taskbar, |m| m.0)
    }

    /// Changes the place and order of the widget in `strip` (every widget's while they mirror the
    /// main one), saved when `save`, and moves the widgets there.
    pub(super) fn change_layout(&mut self, strip: HWND, save: bool, f: impl FnOnce(&mut Layout)) {
        let before = self.layout_of(strip);
        let mut lay = before.clone();
        f(&mut lay);
        if self.is_sensor(strip) {
            let key = self.sensor_key(self.bar_of(strip));
            if save {
                save_layout(&key, &lay);
                settings::set_order(&key, &lay.order);
            }
            let reorder = lay.order != before.order;
            self.sensor_lays.borrow_mut().insert(key, lay.clone());
            if let Some(v) = self.view_mut(strip) {
                v.reordered |= reorder;
            }
        } else if self.own_layout(strip) {
            let bar = self.bar_of(strip);
            if save {
                save_layout(&widget_key(bar), &lay);
                settings::set_order(&widget_key(bar), &lay.order);
            }
            let reorder = lay.order != before.order;
            if let Some(v) = self.view_mut(strip) {
                v.lay = Some(lay.clone());
                v.reordered |= reorder;
            }
        } else {
            if save {
                save_dword("WidgetLeft", lay.side);
                save_dword("WidgetFreeX", lay.free_x as u32);
                for (name, v) in [("TaskbarOffset", lay.offset), ("TaskbarOffsetY", lay.offset_y as u32)] {
                    if v == 0 {
                        batteryhub::util::reg_delete_value(SETTINGS_KEY, name);
                    } else {
                        save_dword(name, v);
                    }
                }
            }
            if lay.offset_y != self.offset_y {
                self.y_glide = Some((self.shown_offset_y(), Instant::now()));
                unsafe {
                    SetTimer(Some(self.main), TIMER_GLIDE, 15, None);
                }
            }
            self.side = lay.side;
            self.align_left = lay.side != SIDE_RIGHT;
            self.after_icons = lay.side == SIDE_ICONS;
            self.offset = lay.offset;
            self.offset_y = lay.offset_y;
            self.free_x = lay.free_x;
        }
        if lay.side != before.side {
            // A new place: the taskbar's items are checked again at once (not a minute-old answer).
            batteryhub::tray_probe::left_refresh_soon();
        }
        self.last_place = Default::default();
        self.paint();
        self.place();
        self.sync_mirrors();
    }

    /// "Change position": the widget in `strip` follows the mouse along its taskbar until a click.
    pub(super) fn begin_move(&mut self, strip: HWND) {
        let strip = if self.view(strip).is_some() { strip } else { self.strip };
        if strip.0.is_null() || self.strip_vertical(strip) {
            return;
        }
        let before = self.layout_of(strip);
        let (mut rc, mut pt) = (RECT::default(), POINT::default());
        unsafe {
            let _ = GetWindowRect(strip, &mut rc);
            let _ = GetCursorPos(&mut pt);
        }
        // Held where the mouse is on it, or by its middle (the menu was elsewhere).
        let grab = if pt.x >= rc.left && pt.x < rc.right { pt.x - rc.left } else { (rc.right - rc.left) / 2 };
        self.moving = Some((strip, grab, before));
        self.hide_tip();
        unsafe {
            windows::Win32::UI::Input::KeyboardAndMouse::SetCapture(strip);
        }
        self.move_step();
    }

    /// While moving: the widget's left edge follows the mouse (within its taskbar).
    pub(super) fn move_step(&mut self) {
        let Some((strip, grab, _)) = self.moving.clone() else { return };
        let bar = self.bar_of(strip);
        let s = self.view(strip).map_or(1.0, |v| v.scale);
        let mut pt = POINT::default();
        unsafe {
            let _ = GetCursorPos(&mut pt);
        }
        let mut p = POINT { x: pt.x - grab, y: pt.y };
        unsafe {
            let _ = ScreenToClient(bar, &mut p);
        }
        let x = (p.x.max(0) as f32 / s).round() as i32;
        if self.layout_of(strip).side == SIDE_FREE && self.layout_of(strip).free_x == x {
            return;
        }
        self.change_layout(strip, false, |l| {
            l.side = SIDE_FREE;
            l.free_x = x;
            l.dock = 0;
        });
    }

    /// A click ends "Change position": the place is kept (`keep`) or the old one restored.
    pub(super) fn end_move(&mut self, keep: bool) {
        let Some((strip, _, before)) = self.moving.take() else { return };
        unsafe {
            let _ = windows::Win32::UI::Input::KeyboardAndMouse::ReleaseCapture();
        }
        let mut now = self.layout_of(strip);
        let bar = self.bar_of(strip);
        if keep
            && self.is_sensor(strip)
            && let Some((from, _, to, _)) = self.device_widget_on(bar)
        {
            let mut r = RECT::default();
            let mut at = POINT::default();
            unsafe {
                let _ = GetWindowRect(strip, &mut r);
                at.x = r.left;
                at.y = r.top;
                let _ = ScreenToClient(bar, &mut at);
            }
            let s = self.view(strip).map_or(1.0, |v| v.scale);
            now.dock = dock_at((at.x, at.x + r.right - r.left), (from, to), (DOCK_NEAR * s) as i32);
        }
        self.change_layout(strip, true, |l| *l = if keep { now } else { before });
    }

    /// Left edge (client x of `bar`) of a widget `w` wide on the horizontal taskbar `bar` (screen
    /// rectangle `br`, notification area from screen x `right`) with layout `lay`. None while
    /// the taskbar's items are not known yet (WM_TRAY_PROBED places it once they are).
    #[allow(clippy::too_many_arguments)]
    pub(super) fn widget_left(&self, bar: HWND, br: RECT, right: i32, w: i32, s: f32, lay: &Layout) -> Option<i32> {
        let to_client = |x: i32| {
            let mut p = POINT { x, y: br.top };
            unsafe {
                let _ = ScreenToClient(bar, &mut p);
            }
            p.x
        };
        let gap = (6.0 * s) as i32;
        // Before the icons needs centred icons: at the left end otherwise.
        let side = if lay.side == SIDE_BEFORE && !taskbar_centred() { SIDE_LEFT } else { lay.side };
        let exclude = || screen_spans(bar, &foreign_widgets(bar));
        use batteryhub::tray_probe as tp;
        Some(match side {
            SIDE_LEFT => to_client(tp::left_content_end(bar, br, self.main, WM_TRAY_PROBED)?) + gap,
            SIDE_ICONS => to_client(tp::icons_end(bar, br, right, &exclude(), self.main, WM_TRAY_PROBED)?) + gap,
            SIDE_BEFORE => (to_client(tp::icons_start(bar, br, right, &exclude(), self.main, WM_TRAY_PROBED)?) - w - gap).max(0),
            SIDE_FREE => ((lay.free_x as f32 * s).round() as i32).clamp(0, (to_client(right) - w - (2.0 * s) as i32).max(0)),
            _ => {
                let mut left = to_client(right) - w - (2.0 * s) as i32;
                // Optional extra gap (DPI-independent px), e.g. to sit next to another taskbar widget.
                if lay.offset > 0 {
                    left -= (lay.offset as f32 * s) as i32;
                }
                // Other programs' widgets in the taskbar, and the taskbar's own items next to the
                // notification area (the weather button when the icons are on the left): sit left
                // of them instead of on top, but never over the task buttons.
                let pad = (4.0 * s) as i32;
                let mut others = foreign_widgets(bar);
                let mut floor = 0;
                if let Some((items, end)) = tp::items_and_buttons_end(bar, br, self.main, WM_TRAY_PROBED, ROOM_AGE, taskbar_centred()) {
                    others.extend(items.iter().map(|&(a, b)| (to_client(a), to_client(b))));
                    floor = to_client(end) + pad;
                }
                clear_spot(left, w, pad, &others, floor)
            }
        })
    }

    /// Where the widget in `strip` goes on `bar` when it is `w` wide: widget_left, and the
    /// sensors' widget clear of the devices' one (beside it, away from the end it is placed from).
    #[allow(clippy::too_many_arguments)]
    pub(super) fn spot_left(&self, strip: HWND, bar: HWND, br: RECT, right: i32, w: i32, s: f32, lay: &Layout) -> Option<i32> {
        let left = self.widget_left(bar, br, right, w, s, lay)?;
        if self.is_sensor(strip)
            && let Some((from, _, to, _)) = self.device_widget_on(bar)
        {
            let mut end = POINT { x: right, y: br.top };
            unsafe {
                let _ = ScreenToClient(bar, &mut end);
            }
            return Some(clear_of_devices(left, w, (from, to), (4.0 * s) as i32, lay, end.x));
        }
        Some(left)
    }

    /// Some widget has a device sliding to a new place.
    pub(super) fn sliding(&self) -> bool {
        !self.mv.slides.is_empty() || self.views.values().any(|v| !v.slides.is_empty())
    }

    /// TIMER_SLIDE runs while devices slide, appear or leave on any widget.
    pub(super) fn sync_slide_timer(&self) {
        unsafe {
            if !self.sliding() && self.presence.is_empty() && !self.appearing() {
                let _ = KillTimer(Some(self.main), TIMER_SLIDE);
            } else {
                SetTimer(Some(self.main), TIMER_SLIDE, 15, None);
            }
        }
    }

    /// Shows or removes the hover plate when the mouse enters or leaves a strip.
    pub(super) fn set_hovered(&mut self, on: HWND, item: Option<usize>) {
        if on == self.hovered && item == self.hover_item {
            return;
        }
        self.hover_item = item;
        let old = std::mem::replace(&mut self.hovered, on);
        let light = self.light;
        if !on.0.is_null()
            && let Some(v) = self.view_mut(on)
        {
            v.lit = lit_pixels(v, item, light);
        }
        for strip in [old, on] {
            if !strip.0.is_null() && is_our_strip(strip) {
                self.push(strip);
            }
        }
    }

    /// push(), with the compositor made to draw the window again: sent a step fainter first, so the
    /// image differs from what it holds.
    pub(super) fn refresh(&self, strip: HWND) {
        let Some(v) = self.view(strip) else { return };
        let px = if strip == self.hovered && v.lit.len() == v.px.len() { &v.lit } else { &v.px };
        self.push_alpha(strip, px, v.size, None, 254);
        self.push(strip);
    }

    /// Hands the last render to a strip window (the main strip or a mirror).
    pub(super) fn push(&self, strip: HWND) {
        let Some(v) = self.view(strip) else { return };
        let px = if strip == self.hovered && v.lit.len() == v.px.len() { &v.lit } else { &v.px };
        self.push_px_at(strip, px, v.size, None);
    }



    /// Like push_px, and moves the window to `at` (screen) in the same step: a copy that changes
    /// size and place shows the new image in the new place at once, never for a frame in between.
    pub(super) fn push_px_at(&self, strip: HWND, px: &[u32], size: SIZE, at: Option<POINT>) {
        self.push_alpha(strip, px, size, at, 255);
    }

    /// push_px_at at the window opacity `alpha`.
    pub(super) fn push_alpha(&self, strip: HWND, px: &[u32], size: SIZE, at: Option<POINT>, alpha: u8) {
        let (w, h) = (size.cx, size.cy);
        if strip.0.is_null() || px.len() != (w * h) as usize {
            return;
        }
        unsafe {
            let screen = GetDC(None);
            let mem = CreateCompatibleDC(Some(screen));
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w,
                    biHeight: -h,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits: *mut c_void = std::ptr::null_mut();
            if let Ok(bmp) = CreateDIBSection(Some(mem), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) {
                std::ptr::copy_nonoverlapping(px.as_ptr(), bits as *mut u32, px.len());
                let ob = SelectObject(mem, HGDIOBJ(bmp.0));
                let src = POINT::default();
                let bf = BLENDFUNCTION { BlendOp: AC_SRC_OVER as u8, BlendFlags: 0, SourceConstantAlpha: alpha, AlphaFormat: AC_SRC_ALPHA as u8 };
                let _ = UpdateLayeredWindow(strip, Some(screen), at.as_ref().map(|p| p as *const POINT), Some(&size), Some(mem), Some(&src), COLORREF(0), Some(&bf), ULW_ALPHA);
                SelectObject(mem, ob);
                let _ = DeleteObject(HGDIOBJ(bmp.0));
            }
            let _ = DeleteDC(mem);
            ReleaseDC(None, screen);
        }
    }

    // ---- taskbar placement ---------------------------------------------------------------------

    /// What the strip has to be rendered for right now: taskbar height, DPI and theme.
    pub(super) fn render_target(&self) -> (i32, u32, bool) {
        let mut client = RECT::default();
        unsafe {
            let _ = GetClientRect(self.taskbar, &mut client);
            ((client.right - client.left) << 12 | (client.bottom - client.top), GetDpiForWindow(self.taskbar), self.light)
        }
    }

    /// Creates the strip as a child of the taskbar (again, after Explorer restarted). Returns false
    /// when the taskbar cannot host it right now: no taskbar / notification area (Explorer is
    /// restarting or uses an unknown layout), or a vertical taskbar.
    pub(super) fn ensure_strip(&mut self) -> bool {
        unsafe {
            // The strip is only valid while it still is a window and a child of a live taskbar; a
            // handle that outlived Explorer can be reused by an unrelated window.
            let alive = !self.strip.0.is_null()
                && IsWindow(Some(self.strip)).as_bool()
                && IsWindow(Some(self.taskbar)).as_bool()
                && has_sdtaskbar(self.taskbar) == self.strip_popup
                && if self.strip_popup {
                    GetWindow(self.strip, GW_OWNER).is_ok_and(|p| p == self.taskbar)
                } else {
                    GetParent(self.strip).is_ok_and(|p| p == self.taskbar)
                };
            if alive && MENU_OPEN.load(std::sync::atomic::Ordering::Relaxed) {
                // Don't tear down the menu's owner because of a momentary layout change.
                return true;
            }
            if !alive {
                if is_our_strip(self.strip) {
                    let _ = DestroyWindow(self.strip);
                }
                self.strip = HWND::default();
                self.strip_popup = false;
                let Ok(taskbar) = FindWindowW(w!("Shell_TrayWnd"), None) else {
                    dbg_log("no Shell_TrayWnd");
                    return false;
                };
                if FindWindowExW(Some(taskbar), None, w!("TrayNotifyWnd"), None).is_err() {
                    dbg_log("no TrayNotifyWnd");
                    return false;
                }
                self.taskbar = taskbar;
            }
            let mut bar = RECT::default();
            let _ = GetWindowRect(self.taskbar, &mut bar);
            let vertical = bar.bottom - bar.top > bar.right - bar.left;
            if vertical != self.vertical {
                // Turned between horizontal and vertical: lay the strip out again.
                self.vertical = vertical;
                self.painted_for = Default::default();
                self.last_place = Default::default();
            }
            if alive {
                return true;
            }
            let popup = has_sdtaskbar(self.taskbar);
            let Some(strip) = (if popup { create_copy(self.taskbar) } else { create_strip(self.taskbar) }) else {
                return false;
            };
            dbg_log(&format!("strip created {:?} parent {:?} popup {}", strip, self.taskbar, popup));
            self.strip = strip;
            self.strip_popup = popup;
            self.last_place = Default::default();
            // Shown only on another monitor: the new main strip stays hidden from the start (no
            // flash on the main taskbar before the first sync hides it).
            self.primary_hidden = self.chosen_bars().1;
        }
        if !self.fallback {
            self.paint();
        }
        true
    }

    /// Destroys any other strip window of this process on the taskbar (only `self.strip` may exist).
    pub(super) fn remove_orphan_strips(&self) {
        unsafe {
            let mut after: Option<HWND> = None;
            while let Ok(h) = FindWindowExW(Some(self.taskbar), after, STRIP_CLASS, None) {
                if h.0.is_null() {
                    break;
                }
                after = Some(h);
                if h != self.strip && !self.is_sensor(h) && is_our_strip(h) {
                    dbg_log(&format!("removing orphaned strip {h:?}"));
                    let _ = DestroyWindow(h);
                }
            }
        }
    }

    /// Switches between the taskbar strip and notification-area icons.
    pub(super) fn set_fallback(&mut self, on: bool) {
        if self.fallback == on {
            return;
        }
        dbg_log(&format!("fallback to notification-area icons: {on}"));
        self.fallback = on;
        // Recomputed by the next tick (sync_crowded) once the strip is back.
        self.crowded = false;
        self.crowded_ticks = 0;
        self.short_ticks.clear();
        if on {
            self.hide_tip();
            self.drop_mirrors();
            if !self.strip.0.is_null() {
                unsafe {
                    let _ = ShowWindow(self.strip, SW_HIDE);
                }
            }
            self.sync_tray();
        } else {
            self.remove_tray();
            self.last_place = Default::default();
            self.paint();
        }
    }

    /// One tick of the 1 s placement timer: keep the strip in place, or fall back.
    pub(super) fn tick(&mut self) {
        if !self.use_tray_space || self.icons_mode || self.primary_hidden || self.vertical {
            self.tray_space.clear(self.main);
        }
        if std::env::var_os("BH_FORCE_FALLBACK").is_some() {
            return;
        }
        // Icons aligned anew: the weather button and the task buttons move with no window opening
        // or closing, so look at the taskbar's items again while they move.
        if alignment_changed(&mut self.centred, taskbar_centred()) && !self.vertical && !self.fallback {
            batteryhub::tray_probe::left_refresh_soon();
            self.left_probes = ALIGN_PROBES;
            unsafe {
                SetTimer(Some(self.main), TIMER_LEFT_PROBE, 200, None);
            }
        }
        if self.icons_mode {
            // Notification-area icons by choice: Windows owns their place and order.
            if !self.fallback {
                self.set_fallback(true);
            }
            return;
        }
        if self.ensure_strip() {
            self.remove_orphan_strips();
            self.fail_ticks = 0;
            if self.fallback {
                self.set_fallback(false);
            }
            // Re-render when the taskbar changed height, DPI or theme since the last render
            // (e.g. after leaving a full-screen game).
            if self.render_target() != self.painted_for {
                self.paint();
            } else {
                self.place();
            }
            self.sync_mirrors();
            self.sync_crowded();
            self.sync_app_icon();
            self.keep_reveal_edges();
        } else {
            self.fail_ticks += 1;
            if self.fail_ticks >= FALLBACK_AFTER_TICKS {
                self.set_fallback(true);
            }
        }
    }

    /// Every widget leaves an auto-hiding taskbar's screen edge to the taskbar.
    pub(super) fn keep_reveal_edges(&self) {
        let hides = taskbar_autohides();
        for &(bar, strip) in std::iter::once(&(self.taskbar, self.strip)).chain(&self.mirrors).chain(&self.parked).chain(&self.sensor_strips) {
            if !strip.0.is_null() {
                keep_reveal_edge(bar, strip, hides);
            }
        }
    }

    /// Drops the last room answer for `bar`. A placement that could not be decided (UI Automation
    /// still pending, taskbar hidden by a game, copy not rendered yet...) must not leave an old
    /// "no room" behind for this tick to announce.
    pub(super) fn forget_room(&self, bar: HWND) {
        self.rooms.borrow_mut().remove(&(bar.0 as isize));
    }

    /// No taskbar the widget is shown on has room beside its task buttons: the levels move to
    /// notification-area icons (said once in a notification) until one has room again.
    pub(super) fn sync_crowded(&mut self) {
        // A mode switch while the menu is up would hide the strip that owns it (#609, menu).
        if MENU_OPEN.load(std::sync::atomic::Ordering::Relaxed) {
            return;
        }
        let mut bars: Vec<isize> = self.mirrors.iter().map(|m| m.0.0 as isize).collect();
        if !self.primary_hidden {
            bars.push(self.taskbar.0 as isize);
        }
        let crowded = {
            let rooms = self.rooms.borrow();
            !bars.is_empty() && bars.iter().all(|b| rooms.get(b) == Some(&false))
        };
        if let Some(bar) = self.overflow_notice_due(&bars) {
            if crowded {
                self.notify_overflow(&tr("Not enough room on the taskbar"), &tr("The battery levels are shown as notification-area icons until there is room again. You can also move the widget: right-click it → Widget position."));
            } else {
                let label = monitor_label(HWND(bar as *mut c_void));
                dbg_log(&format!("not enough room on {label}"));
                self.notify_overflow(&trf("Not enough room on the taskbar of {monitor}", &[("monitor", &label)]), &tr(SHORT_ROOM_TEXT));
            }
        }
        if crowded == self.crowded {
            self.crowded_ticks = 0;
            return;
        }
        self.crowded_ticks += 1;
        if self.crowded_ticks < if crowded { CROWDED_ENTER_TICKS } else { CROWDED_CONFIRM_TICKS } {
            return;
        }
        self.crowded_ticks = 0;
        self.crowded = crowded;
        dbg_log(&format!("not enough room on the taskbar: {crowded}"));
        if crowded {
            self.sync_tray();
        } else if !self.fallback {
            self.remove_tray();
        }
    }

    pub(super) fn overflow_notice_due(&mut self, bars: &[isize]) -> Option<isize> {
        if self.overflow_notice_shown {
            return None;
        }
        let rooms = self.rooms.borrow();
        let short: HashSet<isize> = bars.iter().filter(|b| rooms.get(b) == Some(&false)).copied().collect();
        self.short_ticks.retain(|b, _| short.contains(b));
        short.iter().filter_map(|b| {
            let n = self.short_ticks.entry(*b).or_insert(0);
            *n += 1;
            (*n == ROOM_SAID_TICKS).then_some(*b)
        }).min()
    }

    // ---- other monitors ("Show widget on") -----------------------------------------------------

    /// Keeps one copy of the strip on the taskbar of each extra monitor the user chose (left to
    /// right), next to that taskbar's clock. Taskbars of other monitors exist only when Windows
    /// shows the taskbar on all displays.
    pub(super) fn sync_mirrors(&mut self) {
        // A menu opened on a copy owns that strip too: keep the copies as they are until it closes.
        if MENU_OPEN.load(std::sync::atomic::Ordering::Relaxed) {
            return;
        }
        if self.fallback || self.strip.0.is_null() {
            self.drop_mirrors();
            self.mirrors_ready = true;
            return;
        }
        let (bars, hide_primary) = self.chosen_bars();
        self.set_primary_hidden(hide_primary);
        // The notification bell or a longer date moves every taskbar's clock: check the Windows 11
        // secondary taskbars again when the main taskbar's notification area changes.
        if !bars.is_empty() {
            unsafe {
                if let Ok(tray) = FindWindowExW(Some(self.taskbar), None, w!("TrayNotifyWnd"), None) {
                    let mut tr = RECT::default();
                    let _ = GetWindowRect(tray, &mut tr);
                    if tr != self.main_tray {
                        self.main_tray = tr;
                        batteryhub::tray_probe::taskbars_changed();
                    }
                }
            }
        }
        // Drop copies whose taskbar is gone or no longer wanted.
        let sensors = self.sensor_strips.clone();
        let all_bars = secondary_taskbars();
        // A taskbar that hides itself moves its children with its animation; a popup over it came up
        // late and lingered (#901, PR #902).
        let hides = taskbar_autohides();
        let child = |bar: HWND| hides && !segmented(bar);
        let usable = |bar: HWND, strip: HWND| strip_on(bar, strip, child(bar)) || (strip_on(bar, strip, true) && slid_away(bar));
        let create = |bar: HWND| if child(bar) { create_strip(bar) } else { create_copy(bar) };
        let mut keep = Vec::new();
        for (bar, strip) in std::mem::take(&mut self.mirrors) {
            if bars.contains(&bar) && usable(bar, strip) {
                keep.push((bar, strip));
            } else if all_bars.contains(&bar) && usable(bar, strip) {
                // No longer wanted on that monitor: pops out, then waits hidden for its return.
                if unsafe { IsWindowVisible(strip).as_bool() } {
                    self.start_pop(strip, true);
                }
                self.parked.push((bar, strip));
            } else if is_our_strip(strip) {
                unsafe {
                    let _ = DestroyWindow(strip);
                }
            }
        }
        self.mirrors = keep;
        // Parked copies whose taskbar is gone go too.
        for (bar, strip) in std::mem::take(&mut self.parked) {
            if all_bars.contains(&bar) && usable(bar, strip) {
                self.parked.push((bar, strip));
            } else if is_our_strip(strip) {
                self.mirror_in.retain(|(h, _, _)| *h != strip);
                unsafe {
                    let _ = DestroyWindow(strip);
                }
            }
        }
        let mut added = false;
        for bar in bars {
            if self.mirrors.iter().any(|m| m.0 == bar) {
                continue;
            }
            // A parked copy comes back (it pops in when place_mirror_at shows it).
            let strip = match self.parked.iter().position(|m| m.0 == bar) {
                Some(i) => self.parked.remove(i).1,
                None => {
                    let Some(strip) = create(bar) else { continue };
                    dbg_log(&format!("mirror strip {strip:?} on {bar:?}"));
                    strip
                }
            };
            self.mirrors.push((bar, strip));
            added = true;
        }
        // Every other taskbar gets a hidden copy ready, so the widget can appear there smoothly.
        for bar in all_bars {
            if self.mirrors.iter().any(|m| m.0 == bar) || self.parked.iter().any(|m| m.0 == bar) {
                continue;
            }
            if let Some(strip) = create(bar) {
                dbg_log(&format!("parked strip {strip:?} on {bar:?}"));
                self.parked.push((bar, strip));
                added = true;
            }
        }
        if added {
            self.paint(); // their own render, for their own taskbars
        }
        // Stray copies (e.g. left by an Explorer restart): our popups not in either list.
        {
            unsafe {
                let mut after: Option<HWND> = None;
                while let Ok(h) = FindWindowExW(None, after, STRIP_CLASS, None) {
                    if h.0.is_null() {
                        break;
                    }
                    after = Some(h);
                    if h != self.strip
                        && !self.mirrors.iter().any(|m| m.1 == h)
                        && !self.parked.iter().any(|m| m.1 == h)
                        && !sensors.iter().any(|m| m.1 == h)
                        && !self.sensor_strips.iter().any(|m| m.1 == h)
                        && !self.popping(h)
                        && is_our_strip(h)
                    {
                        let _ = DestroyWindow(h);
                    }
                }
            }
        }
        let mut pending = false;
        for i in 0..self.mirrors.len() {
            pending |= self.place_mirror_at(i);
        }
        self.sync_sensor_strips();
        // The main strip waits for the copies, so all taskbars show the widget at the same moment.
        let was_ready = self.mirrors_ready;
        self.mirrors_ready = !pending;
        if self.mirrors_ready && !was_ready {
            self.last_place = Default::default();
            self.place();
        }
    }

    /// Taskbars of other monitors that show a copy of the widget, and whether the main taskbar's
    /// strip is hidden (the widget is shown only on one other monitor that is connected).
    pub(super) fn chosen_bars(&self) -> (Vec<HWND>, bool) {
        let others = secondary_taskbars();
        match self.choice.as_str() {
            "all" => (others, false),
            "main" => (Vec::new(), false),
            id => {
                let ids: Vec<String> = others.iter().map(|b| monitor_id(*b)).collect();
                match find_monitor(&monitor_id(self.taskbar), &ids, id) {
                    Some(SelectedMonitor::Other(i)) => (vec![others[i]], true),
                    Some(SelectedMonitor::Main) | None => (Vec::new(), false),
                }
            }
        }
    }

    /// Hides the main taskbar's strip while the widget is shown only on another monitor.
    pub(super) fn set_primary_hidden(&mut self, hide: bool) {
        if self.strip.0.is_null() {
            self.primary_hidden = hide;
            return;
        }
        unsafe {
            if hide {
                if IsWindowVisible(self.strip).as_bool() && !self.primary_hidden {
                    // Leaving the main taskbar for another monitor: pops out, then hides.
                    self.start_pop(self.strip, true);
                } else if IsWindowVisible(self.strip).as_bool() && !self.popping(self.strip) {
                    let _ = ShowWindow(self.strip, SW_HIDE);
                }
                if !self.primary_hidden {
                    self.hide_tip();
                    // Windows 10 layout: give the task buttons their full width back.
                    if let (Ok(rebar), Ok(tray)) =
                        (FindWindowExW(Some(self.taskbar), None, w!("ReBarWindow32"), None), FindWindowExW(Some(self.taskbar), None, w!("TrayNotifyWnd"), None))
                    {
                        let (mut rr, mut tr) = (RECT::default(), RECT::default());
                        let _ = GetWindowRect(rebar, &mut rr);
                        let _ = GetWindowRect(tray, &mut tr);
                        let mut tl = POINT { x: rr.left, y: rr.top };
                        let mut tp = POINT { x: tray_start(self.taskbar, tr.left), y: tr.top };
                        let _ = ScreenToClient(self.taskbar, &mut tl);
                        let _ = ScreenToClient(self.taskbar, &mut tp);
                        if tp.x > tl.x {
                            let _ = MoveWindow(rebar, tl.x, tl.y, tp.x - tl.x, rr.bottom - rr.top, true);
                        }
                    }
                }
            } else if self.primary_hidden {
                self.last_place = Default::default();
                self.primary_hidden = false;
                let was = IsWindowVisible(self.strip).as_bool() && !self.popping(self.strip);
                self.place();
                if !was && IsWindowVisible(self.strip).as_bool() {
                    self.start_pop(self.strip, false);
                }
            }
        }
        self.primary_hidden = hide;
    }

    pub(super) fn drop_mirrors(&mut self) {
        for (_, strip) in std::mem::take(&mut self.sensor_strips) {
            self.drop_sensor_strip(strip);
        }
        self.set_primary_hidden(false);
        self.mirror_in.retain(|(h, _, _)| *h == self.strip);
        let mut all = std::mem::take(&mut self.mirrors);
        all.append(&mut self.parked);
        for (_, strip) in all {
            if is_our_strip(strip) {
                unsafe {
                    let _ = DestroyWindow(strip);
                }
            }
        }
    }

    /// Places copy `i`; when that shows it (new, or hidden until now) it pops in with fresh content.
    pub(super) fn place_mirror_at(&mut self, i: usize) -> bool {
        let (bar, strip) = self.mirrors[i];
        self.place_widget(bar, strip)
    }

    /// Places the popup widget `strip` on `bar` (a copy, or the sensors' widget).
    pub(super) fn place_widget(&mut self, bar: HWND, strip: HWND) -> bool {
        let was = unsafe { IsWindowVisible(strip).as_bool() };
        if was && MENU_OPEN.load(std::sync::atomic::Ordering::Relaxed) {
            return true; // its menu is open: never pop it out now
        }
        // Shown on a taskbar that is hidden or sliding: it stays as it is (see slid_away).
        if is_child(strip) && unsafe { GetWindowLongW(strip, GWL_STYLE) as u32 & WS_VISIBLE.0 != 0 } && slid_away(bar) {
            return false;
        }
        let pending = self.place_mirror(bar, strip);
        let out = std::mem::take(&mut *self.pop_out.borrow_mut());
        if out.contains(&strip) {
            // No room on its taskbar any more: pops out, then hides.
            if !self.leaving(strip) {
                self.start_pop(strip, true);
            }
            return pending;
        }
        if pending {
            return true;
        }
        if self.leaving(strip) && unsafe { IsWindowVisible(strip).as_bool() } {
            // Room again while it was popping out: it turns around.
            self.start_pop(strip, false);
        } else if !was && unsafe { IsWindowVisible(strip).as_bool() } {
            self.start_pop(strip, false);
        } else if !self.popping(strip) && unsafe { IsWindowVisible(strip).as_bool() } {
            // A copy could stay invisible until the mouse went over it: its taskbar came to lie
            // above it, or what it showed got lost on the way to the screen (an unchanged image
            // sent again does not always help). Every tick it is put back on top, and every
            // REDRAW_EVERY redrawn.
            raise_over(bar, strip);
            if self.redrawn.get(&(strip.0 as isize)).is_none_or(|at| at.elapsed() >= REDRAW_EVERY) {
                self.redrawn.insert(strip.0 as isize, Instant::now());
                self.refresh(strip);
            }
        }
        pending
    }

    /// A strip is popping out.
    pub(super) fn leaving(&self, strip: HWND) -> bool {
        self.mirror_in.iter().any(|(h, _, l)| *h == strip && *l)
    }

    /// A strip is popping in or out (its frames come from TIMER_MIRROR_IN).
    pub(super) fn popping(&self, strip: HWND) -> bool {
        self.mirror_in.iter().any(|(h, _, _)| *h == strip)
    }

    /// Starts `strip` popping in, or out (`leaving`). A strip turning around part-way continues
    /// from where it is.
    pub(super) fn start_pop(&mut self, strip: HWND, leaving: bool) {
        let now = Instant::now();
        let t0 = match self.mirror_in.iter().position(|(h, _, _)| *h == strip) {
            Some(i) => {
                let (_, t, was_leaving) = self.mirror_in.remove(i);
                let done = (t.elapsed().as_secs_f32() * 1000.0 / MIRROR_IN_MS).min(1.0);
                if was_leaving == leaving {
                    t
                } else {
                    now - std::time::Duration::from_secs_f32((1.0 - done) * MIRROR_IN_MS / 1000.0)
                }
            }
            None => now,
        };
        self.mirror_in.push((strip, t0, leaving));
        let p = (t0.elapsed().as_secs_f32() * 1000.0 / MIRROR_IN_MS).min(1.0);
        self.mirror_in_frame(strip, if leaving { 1.0 - p } else { p });
        unsafe {
            SetTimer(Some(self.main), TIMER_MIRROR_IN, 15, None);
        }
    }

    /// One frame of a copy popping in (`p` 0 to 1): it grows from 60 % around its centre with a
    /// small overshoot, fades in and is blurred while it moves, like the devices on the strip.
    pub(super) fn mirror_in_frame(&self, strip: HWND, p: f32) {
        let Some(v) = self.view(strip) else { return };
        if p <= 0.0 {
            self.push_px_at(strip, &vec![0; v.px.len()], v.size, None);
            return;
        }
        if p >= 1.0 {
            self.push(strip);
            return;
        }
        let (c1, c3) = (1.70158f32, 2.70158f32);
        let back = 1.0 + c3 * (p - 1.0).powi(3) + c1 * (p - 1.0).powi(2);
        let k = (0.6 + 0.4 * back).max(0.05);
        let blur = ((1.0 - p) * (1.0 - p) * 4.0 * v.scale).round() as usize;
        let fade = p * p * (3.0 - 2.0 * p);
        let px = pop_pixels(&v.px, v.size.cx as usize, v.size.cy as usize, k, blur, fade);
        self.push_px_at(strip, &px, v.size, None);
    }

    /// TIMER_MIRROR_IN: advances the strips popping in or out; a copy that has popped out is
    /// destroyed, the main strip hidden. Stops when none is left.
    pub(super) fn mirror_in_step(&mut self) {
        let list = std::mem::take(&mut self.mirror_in);
        for (strip, t0, leaving) in list {
            let p = (t0.elapsed().as_secs_f32() * 1000.0 / MIRROR_IN_MS).min(1.0);
            self.mirror_in_frame(strip, if leaving { 1.0 - p } else { p });
            if p < 1.0 {
                self.mirror_in.push((strip, t0, leaving));
            } else if leaving {
                unsafe {
                    // The main strip, a parked copy and a copy hidden for lack of room wait hidden.
                    if strip == self.strip || self.parked.iter().chain(self.sensor_strips.iter()).any(|m| m.1 == strip) || self.mirrors.iter().any(|m| m.1 == strip) {
                        let _ = ShowWindow(strip, SW_HIDE);
                        self.push(strip); // full content again for its next appearance
                    } else if is_our_strip(strip) && !self.mirrors.iter().any(|m| m.1 == strip) {
                        let _ = DestroyWindow(strip);
                    }
                }
            }
        }
        if self.mirror_in.is_empty() {
            unsafe {
                let _ = KillTimer(Some(self.main), TIMER_MIRROR_IN);
            }
        }
    }

    /// Places a copy just left of the secondary taskbar's clock (Windows 10 / ExplorerPatcher
    /// layout), or, when there is no clock window (Windows 11 draws it itself), just left of the
    /// first notification-area item that UI Automation reports (see tray_probe).
    /// Returns true while waiting for a check of the copy's place or available room.
    pub(super) fn place_mirror(&mut self, bar: HWND, strip: HWND) -> bool {
        let sensor = self.is_sensor(strip);
        // The sensors' widget says nothing about the devices' room.
        let forget = |a: &Self| {
            if !sensor {
                a.forget_room(bar);
            }
        };
        unsafe {
            // A copy is a topmost window of its own: it must not stay over a full-screen game or
            // video on that monitor (the taskbar itself goes behind those).
            if !is_child(strip) && fullscreen_over(bar) {
                forget(self);
                if IsWindowVisible(strip).as_bool() {
                    let _ = ShowWindow(strip, SW_HIDE);
                }
                return false;
            }
            let mut br = RECT::default();
            let _ = GetWindowRect(bar, &mut br);
            let dpi = GetDpiForWindow(bar);
            let s = if dpi == 0 { 1.0 } else { dpi as f32 / 96.0 };
            // Its own render: its own size, for its own taskbar's orientation.
            let Some(size) = self.view(strip).filter(|v| v.size.cx > 0).map(|v| v.size) else {
                forget(self);
                return true;
            };
            if br.bottom - br.top > br.right - br.left {
                // A vertical taskbar (left / right): like the main one, just above its clock and
                // centred across its width.
                if !self.strip_vertical(strip) {
                    forget(self);
                    return true; // rendered for a horizontal one: drawn again first
                }
                dbg_log(&format!("mirror: vertical bar {bar:?} rect {},{},{},{} main vertical {}", br.left, br.top, br.right, br.bottom, self.vertical));
                let bottom = match FindWindowExW(Some(bar), None, w!("ClockButton"), None) {
                    Ok(clock) if !clock.0.is_null() && IsWindowVisible(clock).as_bool() => {
                        let mut cr = RECT::default();
                        let _ = GetWindowRect(clock, &mut cr);
                        cr.top
                    }
                    // Windows 11 (with a vertical-taskbar mod) draws the clock itself: ask UI
                    // Automation where its notification-area items start, as for horizontal ones.
                    _ => match batteryhub::tray_probe::tray_left(bar, br, self.main, WM_TRAY_PROBED) {
                        batteryhub::tray_probe::TrayEdge::Known(y) => y,
                        batteryhub::tray_probe::TrayEdge::Pending => {
                            forget(self);
                            return true;
                        }
                        batteryhub::tray_probe::TrayEdge::Unknown => br.bottom - (130.0 * s) as i32,
                    },
                };
                let mut p = POINT { x: br.left, y: bottom };
                let _ = ScreenToClient(bar, &mut p);
                let mut top = p.y - size.cy - (2.0 * s) as i32;
                // The sensors' widget goes above the devices' one.
                if sensor && let Some((_, above, _, _)) = self.device_widget_on(bar) {
                    top = top.min(above - size.cy - (4.0 * s) as i32);
                }
                let gap = self.layout_of(strip).offset;
                if gap > 0 {
                    top -= (gap as f32 * s) as i32;
                }
                let mut client = RECT::default();
                let _ = GetClientRect(bar, &mut client);
                let left = ((client.right - size.cx) / 2).max(0);
                forget(self);
                self.show_mirror_at(bar, strip, left, top.max(0), size);
                return false;
            }
            // StartAllBack draws its own notification area: the clock may not be a separate
            // child window there, but TrayNotifyWnd is (#612). Its left edge is where the tray
            // starts, so the widget must stay to the left of it.
            let mut tray_rect = RECT::default();
            let has_tray = FindWindowExW(Some(bar), None, w!("TrayNotifyWnd"), None).is_ok_and(|tray| {
                IsWindowVisible(tray).as_bool()
                    && GetWindowRect(tray, &mut tray_rect).is_ok()
                    && tray_rect.left > br.left
                    && tray_rect.left < br.right
                    && tray_rect.right > tray_rect.left
                    && tray_rect.top < br.bottom
                    && tray_rect.bottom > br.top
            });
            let right = if has_tray {
                tray_start(bar, tray_rect.left)
            } else {
                match FindWindowExW(Some(bar), None, w!("ClockButton"), None) {
                    Ok(clock) if !clock.0.is_null() && IsWindowVisible(clock).as_bool() => {
                        let mut cr = RECT::default();
                        let _ = GetWindowRect(clock, &mut cr);
                        cr.left
                    }
                    // Windows 11 draws this taskbar's clock itself: ask UI Automation where its
                    // notification-area items start (cached; an estimate until the first answer).
                    _ => match batteryhub::tray_probe::tray_left(bar, br, self.main, WM_TRAY_PROBED) {
                        batteryhub::tray_probe::TrayEdge::Known(x) => x,
                        // Not known yet (well under a second): stay hidden rather than show the copy in
                        // the wrong place; WM_TRAY_PROBED places it as soon as the answer is there.
                        batteryhub::tray_probe::TrayEdge::Pending => {
                            forget(self);
                            return true;
                        }
                        batteryhub::tray_probe::TrayEdge::Unknown => br.right - (130.0 * s) as i32,
                    },
                }
            };
            let lay = self.layout_of(strip);
            let Some(left) = self.spot_left(strip, bar, br, right, size.cx, s, &lay) else {
                forget(self);
                return true;
            };
            let mut client = RECT::default();
            let _ = GetClientRect(bar, &mut client);
            let top = ((client.bottom - size.cy) / 2).max(0);
            // Narrow the task buttons so they never slide under the copy.
            let buttons = if bar == self.taskbar { w!("ReBarWindow32") } else { w!("WorkerW") };
            if (bar != self.taskbar || lay.side == SIDE_RIGHT)
                && let Ok(worker) = FindWindowExW(Some(bar), None, buttons, None)
            {
                let mut wr = RECT::default();
                let _ = GetWindowRect(worker, &mut wr);
                let mut tl = POINT { x: wr.left, y: wr.top };
                let _ = ScreenToClient(bar, &mut tl);
                if tl.x + (wr.right - wr.left) > left && left > tl.x {
                    let _ = MoveWindow(worker, tl.x, tl.y, left - tl.x, wr.bottom - wr.top, true);
                }
            }
            // Not enough room beside this taskbar's task buttons: rings, else hidden (see tick).
            let Some(room) = self.room_or_squeeze(strip, bar, br, left, top, size.cx, right, s, &lay) else {
                return true;
            };
            if !sensor {
                self.rooms.borrow_mut().insert(bar.0 as isize, room);
            }
            if !room {
                self.mirror_glides.borrow_mut().retain(|g| g.0 != strip);
                // Pops out (place_mirror_at starts it), then hides.
                if IsWindowVisible(strip).as_bool() {
                    self.pop_out.borrow_mut().push(strip);
                }
                return false;
            }
            self.show_mirror_at(bar, strip, left, top, size);
        }
        false
    }

    /// Where the devices' widget shows on `bar`: (left, top, right, bottom), client coordinates.
    pub(super) fn device_widget_on(&self, bar: HWND) -> Option<(i32, i32, i32, i32)> {
        let strip = if bar == self.taskbar { self.strip } else { self.mirrors.iter().find(|m| m.0 == bar)?.1 };
        unsafe {
            if strip.0.is_null() || !IsWindowVisible(strip).as_bool() {
                return None;
            }
            let mut r = RECT::default();
            GetWindowRect(strip, &mut r).ok()?;
            let (mut a, mut b) = (POINT { x: r.left, y: r.top }, POINT { x: r.right, y: r.bottom });
            let _ = ScreenToClient(bar, &mut a);
            let _ = ScreenToClient(bar, &mut b);
            // Gliding somewhere: where it will be, so what keeps beside it moves along.
            let to = if strip == self.strip {
                self.glide.map(|g| g.1)
            } else {
                self.mirror_glides.borrow().iter().find(|g| g.0 == strip).map(|g| {
                    let mut to = g.2;
                    let _ = ScreenToClient(bar, &mut to);
                    to
                })
            };
            let (dx, dy) = to.map_or((0, 0), |to| (to.x - a.x, to.y - a.y));
            Some((a.x + dx, a.y + dy, b.x + dx, b.y + dy))
        }
    }

    /// Moves a copy to `left`, `top` (client coordinates of its taskbar) unless it is already there.
    /// Moving or resizing a layered child window can drop what it shows until its next update
    /// (it stayed blank until the mouse went over it), so it gets its image again after a move.
    pub(super) fn show_mirror_at(&self, bar: HWND, strip: HWND, left: i32, top: i32, size: SIZE) {
        unsafe {
            let mut cur = RECT::default();
            let _ = GetWindowRect(strip, &mut cur);
            let mut cp = POINT { x: cur.left, y: cur.top };
            let _ = ScreenToClient(bar, &mut cp);
            let hidden = !IsWindowVisible(strip).as_bool();
            let same = cp.x == left && cp.y == top && cur.right - cur.left == size.cx && cur.bottom - cur.top == size.cy;
            if is_child(strip) {
                if hidden || !same || covered_by_others(strip) {
                    let _ = SetWindowPos(strip, Some(HWND_TOP), left, top, size.cx, size.cy, SWP_NOACTIVATE | SWP_SHOWWINDOW);
                    if !self.popping(strip) {
                        self.push(strip);
                    }
                }
                return;
            }
            if hidden || !same {
                // A popup: screen coordinates, above the (topmost) taskbar.
                let mut sp = POINT { x: left, y: top };
                let _ = ClientToScreen(bar, &mut sp);
                // Shown, same size, only a new place: it glides there (glide_step), like the main strip.
                let same_size = cur.right - cur.left == size.cx && cur.bottom - cur.top == size.cy;
                let mut glides = self.mirror_glides.borrow_mut();
                if !hidden && same_size && !self.popping(strip) && self.moving.is_none() {
                    let from = POINT { x: cur.left, y: cur.top };
                    match glides.iter_mut().find(|g| g.0 == strip) {
                        Some(g) if g.2 == sp => {}
                        Some(g) => *g = (strip, from, sp, Instant::now()),
                        None => glides.push((strip, from, sp, Instant::now())),
                    }
                    SetTimer(Some(self.main), TIMER_GLIDE, 15, None);
                    return;
                }
                glides.retain(|g| g.0 != strip);
                drop(glides);
                if self.popping(strip) {
                    let _ = SetWindowPos(strip, Some(HWND_TOPMOST), sp.x, sp.y, size.cx, size.cy, SWP_NOACTIVATE | SWP_SHOWWINDOW);
                } else {
                    // New image, size and place in one step, then shown (on top) if it was hidden.
                    let Some(v) = self.view(strip) else { return };
                    let px = if strip == self.hovered && v.lit.len() == v.px.len() { &v.lit } else { &v.px };
                    self.push_px_at(strip, px, v.size, Some(sp));
                    if hidden {
                        let _ = SetWindowPos(strip, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW);
                    }
                }
            }
        }
    }

    // ---- notification-area fallback ------------------------------------------------------------

    pub(super) fn tray_data(&self, uid: u32) -> NOTIFYICONDATAW {
        NOTIFYICONDATAW { cbSize: size_of::<NOTIFYICONDATAW>() as u32, hWnd: self.main, uID: uid, ..Default::default() }
    }

    /// One icon per device with its level drawn in it; the tooltip is the same as on the strip.
    pub(super) fn sync_tray(&mut self) {
        let light = self.light;
        let normal = if light { rgb(20, 20, 20) } else { rgb(255, 255, 255) };
        let size = unsafe { windows::Win32::UI::HiDpi::GetSystemMetricsForDpi(SM_CXSMICON, windows::Win32::UI::HiDpi::GetDpiForSystem()) };
        let devices = self.visible();
        let mut wanted: Vec<TrayIcon> = devices
            .iter()
            .enumerate()
            .map(|(i, d)| {
                let th = settings::threshold(SETTINGS_KEY, &d.key);
                let text = if d.percent >= 0 { d.percent.to_string() } else { "?".into() };
                (d.key.clone(), text, ui::level_color(d, light, normal, th), d.percent, self.tip_text(i))
            })
            .collect();
        if wanted.is_empty() {
            wanted.push(("\u{0}none".into(), "-".into(), normal, -1, tr("BatteryHub: no devices found")));
        }
        let keep: HashSet<String> = wanted.iter().map(|w| w.0.clone()).collect();
        let stale: Vec<String> = self.tray.keys().filter(|k| !keep.contains(*k)).cloned().collect();
        for k in stale {
            self.remove_tray_icon(&k);
        }
        for (key, text, color, level, tip) in wanted {
            let Some(icon) = ui::number_icon(&text, color, level, size, light) else {
                continue;
            };
            // The id comes from the device key, so a device keeps its icon id across restarts and
            // Windows remembers per device whether it is shown on the taskbar or hidden.
            let uid = match self.tray.get(&key) {
                Some((u, _)) => *u,
                None => tray_uid(&key, self.tray.values().map(|v| v.0).collect()),
            };
            let mut d = self.tray_data(uid);
            d.uFlags = NIF_ICON | NIF_TIP | NIF_MESSAGE | NIF_SHOWTIP;
            d.uCallbackMessage = WM_TRAY;
            d.hIcon = icon;
            ui::fill_wide(&mut d.szTip, &tip);
            unsafe {
                let known = self.tray.contains_key(&key);
                if !known || !Shell_NotifyIconW(NIM_MODIFY, &d).as_bool() {
                    let _ = Shell_NotifyIconW(NIM_ADD, &d);
                }
            }
            if let Some((_, old)) = self.tray.insert(key, (uid, icon)) {
                unsafe {
                    let _ = DestroyIcon(old);
                }
            }
        }
    }

    pub(super) fn remove_tray_icon(&mut self, key: &str) {
        if let Some((uid, icon)) = self.tray.remove(key) {
            unsafe {
                let _ = Shell_NotifyIconW(NIM_DELETE, &self.tray_data(uid));
                let _ = DestroyIcon(icon);
            }
        }
    }

    /// The app's own notification-area icon: shown while the strip has nothing to show because the
    /// empty-strip icon is turned off, so the menu stays a right-click away.
    pub(super) fn sync_app_icon(&mut self) {
        let want = self.hide_empty && self.loaded && !self.fallback && self.visible().is_empty();
        unsafe {
            match (want, self.app_icon) {
                (true, None) => {
                    let size = windows::Win32::UI::HiDpi::GetSystemMetricsForDpi(SM_CXSMICON, windows::Win32::UI::HiDpi::GetDpiForSystem());
                    let hinst = GetModuleHandleW(None).unwrap_or_default();
                    let Ok(h) = LoadImageW(Some(hinst.into()), windows::core::PCWSTR(1 as _), IMAGE_ICON, size, size, LR_DEFAULTCOLOR) else { return };
                    let icon = HICON(h.0);
                    let mut d = self.tray_data(APP_UID);
                    d.uFlags = NIF_ICON | NIF_TIP | NIF_MESSAGE | NIF_SHOWTIP;
                    d.uCallbackMessage = WM_TRAY;
                    d.hIcon = icon;
                    ui::fill_wide(&mut d.szTip, &tr("BatteryHub: no devices found"));
                    if !Shell_NotifyIconW(NIM_MODIFY, &d).as_bool() {
                        let _ = Shell_NotifyIconW(NIM_ADD, &d);
                    }
                    self.app_icon = Some(icon);
                }
                (false, Some(icon)) => {
                    let _ = Shell_NotifyIconW(NIM_DELETE, &self.tray_data(APP_UID));
                    let _ = DestroyIcon(icon);
                    self.app_icon = None;
                }
                _ => {}
            }
        }
    }

    pub(super) fn remove_tray(&mut self) {
        let keys: Vec<String> = self.tray.keys().cloned().collect();
        for k in keys {
            self.remove_tray_icon(&k);
        }
    }

    /// Keeps the strip just left of the notification area (checked every second, like the original).
    pub(super) fn place(&mut self) {
        // The strip owns the open menu; hiding, popping or moving it now dismisses the menu and
        // leaves the widget apparently off until the next placement tick brings it back.
        if MENU_OPEN.load(std::sync::atomic::Ordering::Relaxed) {
            return;
        }
        // Waiting for the copies only before the widget first appears (so every taskbar shows it at
        // the same moment): a shown widget keeps following its place while a copy's is not known
        // yet (it moved only on the other monitor after a position change).
        if self.strip.0.is_null() || self.primary_hidden || (!self.mirrors_ready && unsafe { !IsWindowVisible(self.strip).as_bool() }) {
            self.forget_room(self.taskbar);
            return;
        }
        unsafe {
            if self.strip_popup && (fullscreen_over(self.taskbar) || !IsWindowVisible(self.taskbar).as_bool()) {
                self.forget_room(self.taskbar);
                if IsWindowVisible(self.strip).as_bool() {
                    let _ = ShowWindow(self.strip, SW_HIDE);
                }
                return;
            }
            let Ok(tray) = FindWindowExW(Some(self.taskbar), None, w!("TrayNotifyWnd"), None) else {
                self.forget_room(self.taskbar);
                return;
            };
            let (mut tr, mut bar) = (RECT::default(), RECT::default());
            let _ = GetWindowRect(tray, &mut tr);
            let _ = GetWindowRect(self.taskbar, &mut bar);
            // At sign-in Explorer may not have laid the notification area out yet: a 0x0 rectangle
            // at x = 0 put the strip off screen (#1107). Wait for the next tick.
            if tr.right <= tr.left || tr.bottom <= tr.top {
                self.forget_room(self.taskbar);
                return;
            }
            if self.vertical {
                // Above the notification area, centred across the taskbar's width.
                let mut p = POINT { x: bar.left, y: tr.top };
                let _ = ScreenToClient(self.taskbar, &mut p);
                let mut client = RECT::default();
                let _ = GetClientRect(self.taskbar, &mut client);
                let mut top = p.y - self.mv.size.cy - (2.0 * self.scale()) as i32;
                if self.offset > 0 {
                    top -= (self.offset as f32 * self.scale()) as i32;
                }
                let top = top.max(0);
                let left = ((client.right - self.mv.size.cx) / 2).max(0);
                self.forget_room(self.taskbar);
                self.place_strip_at(left, top, (tr, bar, top));
                return;
            }
            // Placed as soon as UI Automation has told where the taskbar's items are.
            let lay = self.main_layout();
            let dock = if self.use_tray_space && !self.icons_mode {
                self.tray_space.left(self.main, self.taskbar, tr, self.mv.size.cx)
            } else {
                None
            };
            let right = tray_start(self.taskbar, tr.left);
            let Some(left) = dock.or_else(|| self.widget_left(self.taskbar, bar, right, self.mv.size.cx, self.scale(), &lay)) else {
                self.forget_room(self.taskbar);
                return;
            };
            let mut client = RECT::default();
            let _ = GetClientRect(self.taskbar, &mut client);
            let top = ((client.bottom - self.mv.size.cy) / 2).max(0);

            // Windows 10 / ExplorerPatcher taskbar: narrow the task buttons so they never slide under us.
            if let Ok(rebar) = FindWindowExW(Some(self.taskbar), None, w!("ReBarWindow32"), None).map_err(|_| ()).and_then(|r| if self.align_left { Err(()) } else { Ok(r) }) {
                let mut rr = RECT::default();
                let _ = GetWindowRect(rebar, &mut rr);
                let mut tl = POINT { x: rr.left, y: rr.top };
                let _ = ScreenToClient(self.taskbar, &mut tl);
                if tl.x + (rr.right - rr.left) > left && left > tl.x {
                    let _ = MoveWindow(rebar, tl.x, tl.y, left - tl.x, rr.bottom - rr.top, true);
                }
            }
            // Not enough room beside the task buttons: rings, else hidden here (see tick).
            let room = if dock.is_some() {
                Some(true)
            } else {
                self.room_or_squeeze(self.strip, self.taskbar, bar, left, top, self.mv.size.cx, right, self.scale(), &lay)
            };
            let Some(room) = room else { return };
            self.rooms.borrow_mut().insert(self.taskbar.0 as isize, room);
            if room {
                self.no_room_since = None;
            } else {
                let since = *self.no_room_since.get_or_insert_with(Instant::now);
                let shown = IsWindowVisible(self.strip).as_bool() && !self.leaving(self.strip);
                if !(shown && since.elapsed() < NO_ROOM_GRACE) {
                    self.glide = None;
                    self.last_place = Default::default();
                    // Pops out (the same animation as everywhere else), then hides.
                    if shown {
                        self.hide_tip();
                        self.start_pop(self.strip, true);
                    }
                    return;
                }
            }
            // Room again: one popping out turns around; a hidden one pops in once shown.
            let strip = self.strip;
            if self.leaving(strip) {
                self.start_pop(strip, false);
            }
            let was = IsWindowVisible(strip).as_bool();
            self.place_strip_at(left, top, (tr, bar, left));
            self.refresh_segments();
            if !was && IsWindowVisible(strip).as_bool() && !self.popping(strip) {
                self.start_pop(strip, false);
            }
        }
    }

    /// A taskbar split into segments (StartAllBack, "up to three segments") shows only its window
    /// region, worked out when its windows move; the strip moves after the notification area did,
    /// so its outer device stayed cut off (#850). While part of the strip is outside the region,
    /// the task buttons' window is resized by a pixel and back to have it worked out again.
    /// shortcut: relies on the taskbar redoing its segments then; if a version does not, the region
    /// itself would have to be widened.
    pub(super) fn refresh_segments(&mut self) {
        if self.strip_popup || !segmented(self.taskbar) {
            return;
        }
        let Some(region) = window_region(self.taskbar) else { return };
        unsafe {
            let (mut s, mut b) = (RECT::default(), RECT::default());
            let _ = GetWindowRect(self.strip, &mut s);
            let _ = GetWindowRect(self.taskbar, &mut b);
            let own = CreateRectRgn(s.left - b.left, s.top - b.top, s.right - b.left, s.bottom - b.top);
            let out = CombineRgn(Some(own), Some(own), Some(region.0), RGN_DIFF);
            let _ = DeleteObject(HGDIOBJ(own.0));
            // A few tries per place: a region that never takes the strip in is left alone.
            if out == NULLREGION {
                self.segment_tries = (s.left, 0);
                return;
            }
            if self.segment_tries.0 != s.left {
                self.segment_tries = (s.left, 0);
            }
            if self.segment_tries.1 >= 3 {
                return;
            }
            self.segment_tries.1 += 1;
            let Ok(rebar) = FindWindowExW(Some(self.taskbar), None, w!("ReBarWindow32"), None) else { return };
            let mut r = RECT::default();
            let _ = GetWindowRect(rebar, &mut r);
            let mut at = POINT { x: r.left, y: r.top };
            let _ = ScreenToClient(self.taskbar, &mut at);
            let (w, h) = (r.right - r.left, r.bottom - r.top);
            dbg_log("strip outside the taskbar's region: segments worked out again");
            let _ = MoveWindow(rebar, at.x, at.y, (w - 1).max(0), h, true);
            let _ = MoveWindow(rebar, at.x, at.y, w, h, true);
        }
    }

    pub(super) fn place_strip_at(&mut self, left: i32, top: i32, key: (RECT, RECT, i32)) {
        unsafe {
            if self.strip_popup {
                let mut sp = POINT { x: left, y: top };
                let _ = ClientToScreen(self.taskbar, &mut sp);
                let hidden = !IsWindowVisible(self.strip).as_bool();
                let mut cur = RECT::default();
                let _ = GetWindowRect(self.strip, &mut cur);
                let moved = cur.left != sp.x || cur.top != sp.y || cur.right - cur.left != self.mv.size.cx || cur.bottom - cur.top != self.mv.size.cy;
                if !hidden && !moved && self.last_place == key {
                    return;
                }
                self.last_place = key;
                if self.popping(self.strip) {
                    let _ = SetWindowPos(self.strip, Some(HWND_TOPMOST), sp.x, sp.y, self.mv.size.cx, self.mv.size.cy, SWP_NOACTIVATE | SWP_SHOWWINDOW);
                } else {
                    let px = if self.strip == self.hovered && self.mv.lit.len() == self.mv.px.len() { &self.mv.lit } else { &self.mv.px };
                    self.push_px_at(self.strip, px, self.mv.size, Some(sp));
                    if hidden {
                        let _ = SetWindowPos(self.strip, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW);
                    }
                }
                return;
            }
            let covered = covered_by_others(self.strip) || !IsWindowVisible(self.strip).as_bool();
            if !covered && self.last_place == key {
                return;
            }
            self.last_place = key;
            self.move_strip(left, top);
        }
    }

    /// Puts the strip at `left`, `top` (taskbar client coordinates), on top of the taskbar's own
    /// windows. A visible strip of the same size glides there (from where it is, also part-way
    /// through a glide) instead of jumping; a new size or a hidden strip is placed right away.
    pub(super) fn move_strip(&mut self, left: i32, top: i32) {
        let to = POINT { x: left, y: top };
        unsafe {
            let mut cur = RECT::default();
            let _ = GetWindowRect(self.strip, &mut cur);
            let mut from = POINT { x: cur.left, y: cur.top };
            let _ = ScreenToClient(self.taskbar, &mut from);
            let same_size = cur.right - cur.left == self.mv.size.cx && cur.bottom - cur.top == self.mv.size.cy;
            let visible = IsWindowVisible(self.strip).as_bool();
            let raise = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW;
            if visible && same_size && self.glide.is_some_and(|g| g.1 == to) {
                let _ = SetWindowPos(self.strip, Some(HWND_TOP), 0, 0, 0, 0, raise);
                return;
            }
            // A segmented taskbar: no glide, it looks at where the strip is when its windows move.
            if visible && same_size && from != to && self.moving.is_none() && !segmented(self.taskbar) {
                self.glide = Some((from, to, Instant::now()));
                let _ = SetWindowPos(self.strip, Some(HWND_TOP), 0, 0, 0, 0, raise);
                SetTimer(Some(self.main), TIMER_GLIDE, 15, None);
                return;
            }
            self.glide = None;
            let _ = SetWindowPos(self.strip, Some(HWND_TOP), left, top, self.mv.size.cx, self.mv.size.cy, SWP_NOACTIVATE | SWP_SHOWWINDOW);
        }
    }

    /// The height shift drawn now (px before scaling): offset_y, or on its way there.
    pub(super) fn shown_offset_y(&self) -> f32 {
        match self.y_glide {
            Some((from, t0)) => from + (self.offset_y as f32 - from) * glide_ease(t0),
            None => self.offset_y as f32,
        }
    }

    /// TIMER_GLIDE: one frame of the strip moving and / or its height shift changing.
    pub(super) fn glide_step(&mut self) {
        if let Some((from, to, t0)) = self.glide {
            let e = glide_ease(t0);
            let x = from.x + ((to.x - from.x) as f32 * e).round() as i32;
            let y = from.y + ((to.y - from.y) as f32 * e).round() as i32;
            unsafe {
                let _ = SetWindowPos(self.strip, None, x, y, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
            }
            if e >= 1.0 {
                self.glide = None;
            }
        }
        let glides = std::mem::take(&mut *self.mirror_glides.borrow_mut());
        let mut going = Vec::new();
        for (strip, from, to, t0) in glides {
            if !self.mirrors.iter().chain(&self.sensor_strips).any(|m| m.1 == strip) || unsafe { !IsWindowVisible(strip).as_bool() } {
                continue;
            }
            let e = glide_ease(t0);
            let at = POINT { x: from.x + ((to.x - from.x) as f32 * e).round() as i32, y: from.y + ((to.y - from.y) as f32 * e).round() as i32 };
            if let Some(v) = self.view(strip) {
                let px = if strip == self.hovered && v.lit.len() == v.px.len() { &v.lit } else { &v.px };
                self.push_px_at(strip, px, v.size, Some(at));
            }
            if e < 1.0 {
                going.push((strip, from, to, t0));
            }
        }
        self.mirror_glides.borrow_mut().extend(going);
        if let Some((_, t0)) = self.y_glide {
            if glide_ease(t0) >= 1.0 {
                self.y_glide = None;
            }
            self.paint();
        }
        if self.glide.is_none() && self.y_glide.is_none() && self.mirror_glides.borrow().is_empty() {
            unsafe {
                let _ = KillTimer(Some(self.main), TIMER_GLIDE);
            }
        }
    }
}

/// A full-screen window (game, video) is in front on the monitor of taskbar `bar`. Explorer
/// itself decides that: it takes such a monitor's taskbar out of the topmost band (it goes behind
/// the game), so the copy follows the taskbar. Guessing from the window's size hid it wrongly for
/// borderless windows that cover a monitor without being full-screen apps (e.g. Wallpaper Engine).
pub(super) fn fullscreen_over(bar: HWND) -> bool {
    unsafe { GetWindowLongW(bar, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST.0 == 0 }
}

/// EVENT_SYSTEM_FOREGROUND: tells the main window, which places the copies again.
pub(super) unsafe extern "system" fn foreground_changed(
    _hook: windows::Win32::UI::Accessibility::HWINEVENTHOOK,
    _event: u32,
    _hwnd: HWND,
    _object: i32,
    _child: i32,
    _thread: u32,
    _time: u32,
) {
    unsafe {
        if let Ok(main) = FindWindowW(MAIN_CLASS, None) {
            let _ = PostMessageW(Some(main), WM_FOREGROUND, WPARAM(0), LPARAM(0));
        }
    }
}

/// `r` reaches outside `screen`.
pub(super) fn off_screen(r: RECT, screen: RECT) -> bool {
    r.left < screen.left || r.top < screen.top || r.right > screen.right || r.bottom > screen.bottom
}

/// A taskbar that hides itself is hidden or on its way: partly off its monitor. What looks wrong
/// about it then (its buttons, its region, its room) says nothing about where the widgets belong,
/// and its child widgets move with it by themselves. Acting on it took the copies on other monitors
/// away, so they came back after the taskbar had slid up (#901).
pub(super) fn slid_away(bar: HWND) -> bool {
    if !taskbar_autohides() {
        return false;
    }
    unsafe {
        let mut r = RECT::default();
        let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        GetWindowRect(bar, &mut r).is_ok() && GetMonitorInfoW(MonitorFromWindow(bar, MONITOR_DEFAULTTONEAREST), &mut mi).as_bool() && off_screen(r, mi.rcMonitor)
    }
}

/// `strip` is still a widget of ours on `bar`, of the wanted kind: a child of it, or a popup it owns.
pub(super) fn strip_on(bar: HWND, strip: HWND, child: bool) -> bool {
    // GetParent gives a child's parent and a popup's owner.
    is_our_strip(strip) && is_child(strip) == child && unsafe { GetParent(strip).is_ok_and(|p| p == bar) }
}

/// What an auto-hiding taskbar leaves at the screen's edge, with some to spare (px at 100 %).
pub(super) const REVEAL_EDGE: f32 = 4.0;

/// The part of a widget (`strip`) to keep on a taskbar that hides itself, in the widget's own
/// coordinates; None when it all stays. `k` px along both long edges of the taskbar `bar` are cut
/// off: one of them is all that stays on screen while it is hidden, and the pointer there must reach
/// the taskbar, or the widget showed its card and the taskbar did not come up (#905).
pub(super) fn reveal_clip(strip: RECT, bar: RECT, k: i32) -> Option<RECT> {
    let whole = RECT { left: 0, top: 0, right: strip.right - strip.left, bottom: strip.bottom - strip.top };
    let mut keep = whole;
    if bar.right - bar.left >= bar.bottom - bar.top {
        keep.top = (bar.top + k - strip.top).clamp(0, whole.bottom);
        keep.bottom = (bar.bottom - k - strip.top).clamp(keep.top, whole.bottom);
    } else {
        keep.left = (bar.left + k - strip.left).clamp(0, whole.right);
        keep.right = (bar.right - k - strip.left).clamp(keep.left, whole.right);
    }
    (keep != whole).then_some(keep)
}

/// Gives `strip` the window region reveal_clip asks for (none when the taskbar stays put).
pub(super) fn keep_reveal_edge(bar: HWND, strip: HWND, autohide: bool) {
    unsafe {
        let (mut s, mut b) = (RECT::default(), RECT::default());
        if GetWindowRect(strip, &mut s).is_err() || GetWindowRect(bar, &mut b).is_err() {
            return;
        }
        let dpi = GetDpiForWindow(bar);
        let scale = if dpi == 0 { 1.0 } else { dpi as f32 / 96.0 };
        let want = autohide.then(|| reveal_clip(s, b, (REVEAL_EDGE * scale).ceil() as i32)).flatten();
        let mut now = RECT::default();
        let have = (GetWindowRgnBox(strip, &mut now) != RGN_ERROR).then_some(now);
        if want != have {
            // The window owns the region from here on.
            let region = want.map(|r| CreateRectRgn(r.left, r.top, r.right, r.bottom));
            SetWindowRgn(strip, region, true);
        }
    }
}

/// `h` is a child window (a widget inside its taskbar), not a popup over it.
pub(super) fn is_child(h: HWND) -> bool {
    unsafe { GetWindowLongW(h, GWL_STYLE) as u32 & WS_CHILD.0 != 0 }
}

/// Some window of the taskbar lies above the child `strip` (our other widget there does not
/// count: the two would keep raising themselves over each other).
pub(super) fn covered_by_others(strip: HWND) -> bool {
    let mut at = strip;
    for _ in 0..50 {
        match unsafe { GetWindow(at, GW_HWNDPREV) } {
            Ok(above) if above.0.is_null() => return false,
            Ok(above) if is_our_strip(above) => at = above,
            Ok(_) => return true,
            Err(_) => return false,
        }
    }
    true
}

/// Puts the popup `strip` back on top when its taskbar `bar` lies above it.
pub(super) fn raise_over(bar: HWND, strip: HWND) {
    unsafe {
        let mut at = strip;
        // The windows above the strip (topmost windows only, so the walk is short).
        for _ in 0..200 {
            match GetWindow(at, GW_HWNDPREV) {
                Ok(above) if above == bar => {
                    let _ = SetWindowPos(strip, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
                    return;
                }
                Ok(above) if !above.0.is_null() => at = above,
                _ => return,
            }
        }
    }
}

/// Creates a (hidden) copy for another monitor's taskbar: a topmost popup owned by that taskbar,
/// not a child of it. Windows 11 composes child windows of the secondary taskbars late (their
/// animations stuttered, and a new copy could stay blank), top-level windows on time.
pub(super) fn create_copy(taskbar: HWND) -> Option<HWND> {
    unsafe {
        let hinst = GetModuleHandleW(None).unwrap_or_default();
        let r = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
            STRIP_CLASS,
            w!(""),
            WS_POPUP,
            0,
            0,
            1,
            1,
            Some(taskbar),
            None,
            Some(hinst.into()),
            None,
        );
        if r.is_err() {
            dbg_log(&format!("CreateWindowExW (copy) failed: {:?}", windows::Win32::Foundation::GetLastError()));
        }
        r.ok()
    }
}

/// Stardock Start11's enhanced taskbar sits inside `Shell_TrayWnd` as `SDTaskbar` and fights
/// child-window Z-order; a topmost popup owned by `Shell_TrayWnd` stays cleanly above it.
pub(super) fn has_sdtaskbar(bar: HWND) -> bool {
    unsafe {
        let mut after: Option<HWND> = None;
        while let Ok(h) = FindWindowExW(Some(bar), after, w!("#32770"), None) {
            if h.0.is_null() {
                break;
            }
            after = Some(h);
            let mut txt = [0u16; 32];
            let n = GetWindowTextW(h, &mut txt) as usize;
            if batteryhub::util::from_wide(&txt[..n]) == "SDTaskbar" {
                return true;
            }
        }
        false
    }
}

/// Creates a (hidden) strip window as a child of a taskbar.
pub(super) fn create_strip(taskbar: HWND) -> Option<HWND> {
    unsafe {
        let hinst = GetModuleHandleW(None).unwrap_or_default();
        let r = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_NOACTIVATE,
            STRIP_CLASS,
            w!(""),
            WS_CHILD | WS_CLIPSIBLINGS,
            0,
            0,
            1,
            1,
            Some(taskbar),
            None,
            Some(hinst.into()),
            None,
        );
        if r.is_err() {
            dbg_log(&format!("CreateWindowExW failed: {:?}", windows::Win32::Foundation::GetLastError()));
        }
        r.ok()
    }
}

/// Taskbars of the other monitors, left to right.
pub(super) fn secondary_taskbars() -> Vec<HWND> {
    let mut out: Vec<(i32, i32, HWND)> = Vec::new();
    unsafe {
        let mut after: Option<HWND> = None;
        while let Ok(h) = FindWindowExW(None, after, w!("Shell_SecondaryTrayWnd"), None) {
            if h.0.is_null() {
                break;
            }
            after = Some(h);
            if !IsWindowVisible(h).as_bool() && !slid_away(h) {
                continue;
            }
            let mut r = RECT::default();
            let _ = GetWindowRect(h, &mut r);
            out.push((r.left, r.top, h));
        }
    }
    out.sort_by_key(|o| (o.0, o.1));
    out.into_iter().map(|o| o.2).collect()
}

/// "Show widget on": "all", "main" (default) or the id of one other monitor. v1.2 stored a number
/// of monitors instead (1 = main only, more = all).
pub(super) fn widget_choice() -> String {
    if let Some(v) = batteryhub::util::reg_get_string(SETTINGS_KEY, "WidgetMonitor").filter(|v| !v.is_empty()) {
        return v;
    }
    match batteryhub::util::reg_get_dword(SETTINGS_KEY, "WidgetMonitors") {
        Some(n) if n >= 2 => "all".into(),
        _ => "main".into(),
    }
}

pub(super) fn monitor_info(bar: HWND) -> Option<MONITORINFOEXW> {
    unsafe {
        let mon = MonitorFromWindow(bar, MONITOR_DEFAULTTONULL);
        if mon.is_invalid() {
            return None;
        }
        let mut mi = MONITORINFOEXW::default();
        mi.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
        GetMonitorInfoW(mon, &mut mi.monitorInfo as *mut MONITORINFO).as_bool().then_some(mi)
    }
}

/// A monitor's lasting identity: its device interface name (survives reboots, Explorer restarts and
/// Windows renumbering the displays), else "\\.\DISPLAYn".
pub(super) fn monitor_id(bar: HWND) -> String {
    let Some(mi) = monitor_info(bar) else { return String::new() };
    let device = batteryhub::util::from_wide(&mi.szDevice);
    unsafe {
        // An output can list monitors that are no longer attached (a closed laptop panel) before the
        // active one: take the first that is attached, else the first (#1168).
        let name = windows::core::HSTRING::from(device.as_str());
        let mut first = String::new();
        for index in 0..8 {
            let mut dd = DISPLAY_DEVICEW { cb: size_of::<DISPLAY_DEVICEW>() as u32, ..Default::default() };
            if !EnumDisplayDevicesW(&name, index, &mut dd, 1 /* EDD_GET_DEVICE_INTERFACE_NAME */).as_bool() {
                break;
            }
            let id = batteryhub::util::from_wide(&dd.DeviceID);
            if id.is_empty() {
                continue;
            }
            if dd.StateFlags.0 & 1 /* DISPLAY_DEVICE_ACTIVE */ != 0 {
                return id;
            }
            if first.is_empty() {
                first = id;
            }
        }
        if !first.is_empty() {
            return first;
        }
    }
    device
}

/// "Display 2 (left)": the number Windows gives the display and where it is next to the main one.
pub(super) fn monitor_label(bar: HWND) -> String {
    let Some(mi) = monitor_info(bar) else { return tr("Other monitor") };
    let device = batteryhub::util::from_wide(&mi.szDevice);
    let mut label = match device.find("DISPLAY") {
        Some(i) => trf("Display {number}", &[("number", &device[i + 7..])]),
        None => tr("Other monitor"),
    };
    unsafe {
        let mon = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
        let mut pm = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        if GetMonitorInfoW(mon, &mut pm).as_bool() {
            let (m, p) = (mi.monitorInfo.rcMonitor, pm.rcMonitor);
            let dx = (m.left + m.right - p.left - p.right) / 2;
            let dy = (m.top + m.bottom - p.top - p.bottom) / 2;
            let side = if dx.abs() >= dy.abs() {
                if dx < 0 { n_("{display} (left)") } else { n_("{display} (right)") }
            } else if dy < 0 {
                n_("{display} (above)")
            } else {
                n_("{display} (below)")
            };
            label = trf(side, &[("display", &label)]);
        }
    }
    label
}

/// The model part of a monitor id ("AUO7EAD" in \\?\DISPLAY#AUO7EAD#4&...#{...}).
pub(super) fn monitor_model(id: &str) -> &str {
    let Some(a) = id.find("DISPLAY#").map(|a| a + 8) else { return "" };
    id[a..].find('#').map(|b| &id[a..a + b]).unwrap_or("")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SelectedMonitor {
    Main,
    Other(usize),
}

/// The chosen monitor, or None when it is not connected. A saved id that
/// matches none exactly still matches the only connected monitor of the same model (a laptop
/// panel's id changes when a MUX switch moves it to the other GPU).
pub(super) fn find_monitor(primary: &str, others: &[String], choice: &str) -> Option<SelectedMonitor> {
    let monitors = std::iter::once((SelectedMonitor::Main, primary))
        .chain(others.iter().enumerate().map(|(i, id)| (SelectedMonitor::Other(i), id.as_str())));
    if let Some((monitor, _)) = monitors.clone().find(|(_, id)| *id == choice) {
        return Some(monitor);
    }
    let model = monitor_model(choice);
    if model.is_empty() {
        return None;
    }
    let mut same = monitors.filter(|(_, id)| monitor_model(id) == model);
    let (monitor, _) = same.next()?;
    same.next().is_none().then_some(monitor)
}

/// A strip window created by this process (a handle that outlived Explorer may have been reused by
/// someone else's window, which must never be destroyed).
/// Notification-area icon id for a device: stable (from its key), never 0, and different from the
/// ids already in use (a hash clash moves to the next free id).
pub(super) fn tray_uid(key: &str, used: Vec<u32>) -> u32 {
    let mut uid = (batteryhub::util::fnv1a(key) & 0x7FFF_FFFF).max(1);
    while used.contains(&uid) {
        uid = uid.wrapping_add(1).max(1);
    }
    uid
}

pub(super) fn is_our_strip(h: HWND) -> bool {
    unsafe {
        if h.0.is_null() || !IsWindow(Some(h)).as_bool() {
            return false;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(h, Some(&mut pid));
        let mut class = [0u16; 64];
        let n = GetClassNameW(h, &mut class) as usize;
        pid == std::process::id() && String::from_utf16_lossy(&class[..n]) == "BatteryHub.Taskbar.Strip"
    }
}


/// The right-click menu (strip and fallback icons): per-device warning levels, refresh options, exit.
/// The taskbar is set to hide automatically.
pub(super) fn taskbar_autohides() -> bool {
    use windows::Win32::UI::Shell::{ABM_GETSTATE, APPBARDATA, SHAppBarMessage};
    thread_local!(static SEEN: LastSeen = const { Cell::new(None) });
    recently(&SEEN, || {
        let mut abd = APPBARDATA { cbSize: size_of::<APPBARDATA>() as u32, ..Default::default() };
        unsafe { SHAppBarMessage(ABM_GETSTATE, &mut abd) & 0x1 != 0 } // ABS_AUTOHIDE
    })
}

/// A copy of a window's region, deleted when dropped.
pub(super) struct Region(HRGN);

impl Drop for Region {
    fn drop(&mut self) {
        unsafe {
            let _ = DeleteObject(HGDIOBJ(self.0.0));
        }
    }
}

/// Parts of the window `h` are cut away by its region. An ordinary Windows 11 taskbar has a region
/// too, covering all of it.
pub(super) fn segmented(h: HWND) -> bool {
    let Some(region) = window_region(h) else { return false };
    unsafe {
        let mut r = RECT::default();
        let _ = GetWindowRect(h, &mut r);
        let whole = Region(CreateRectRgn(0, 0, r.right - r.left, r.bottom - r.top));
        CombineRgn(Some(whole.0), Some(whole.0), Some(region.0), RGN_DIFF) != NULLREGION
    }
}

/// The window region of `h`; None when it has none.
pub(super) fn window_region(h: HWND) -> Option<Region> {
    unsafe {
        let r = Region(CreateRectRgn(0, 0, 0, 0));
        (GetWindowRgn(h, r.0) != RGN_ERROR).then_some(r)
    }
}

/// One line of pixels (0x00RRGGBB) along the taskbar, just inside its top (left when vertical)
/// edge, where there are no icons; empty when it cannot be read.
pub(super) fn bar_pixels(bar: HWND) -> Vec<u32> {
    let mut out = Vec::new();
    unsafe {
        let mut r = RECT::default();
        if GetWindowRect(bar, &mut r).is_err() {
            return out;
        }
        let (bw, bh) = (r.right - r.left, r.bottom - r.top);
        let (x, y, w, h) = if bh > bw { (r.left + 3, r.top, 1, bh) } else { (r.left, r.top + 3, bw, 1) };
        if w <= 0 || h <= 0 {
            return out;
        }
        let screen = GetDC(None);
        let mem = CreateCompatibleDC(Some(screen));
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER { biSize: size_of::<BITMAPINFOHEADER>() as u32, biWidth: w, biHeight: -h, biPlanes: 1, biBitCount: 32, biCompression: BI_RGB.0, ..Default::default() },
            ..Default::default()
        };
        let mut bits: *mut c_void = std::ptr::null_mut();
        if let Ok(bmp) = CreateDIBSection(Some(mem), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) {
            let old = SelectObject(mem, HGDIOBJ(bmp.0));
            if BitBlt(mem, 0, 0, w, h, Some(screen), x, y, SRCCOPY).is_ok() {
                let _ = GdiFlush();
                out = std::slice::from_raw_parts(bits as *const u32, (w * h) as usize).to_vec();
            }
            SelectObject(mem, old);
            let _ = DeleteObject(HGDIOBJ(bmp.0));
        }
        let _ = DeleteDC(mem);
        ReleaseDC(None, screen);
    }
    out
}

/// The taskbar's colour from a line of its pixels: the median of each channel (icons and widgets
/// are a minority), only when the theme's text stays readable on it.
pub(super) fn taskbar_tone(px: &[u32], light: bool) -> Option<COLORREF> {
    if px.is_empty() {
        return None;
    }
    let median = |shift: u32| {
        let mut v: Vec<u8> = px.iter().map(|p| (p >> shift) as u8).collect();
        v.sort_unstable();
        v[v.len() / 2]
    };
    let (r, g, b) = (median(16), median(8), median(0));
    let luma = (299 * r as u32 + 587 * g as u32 + 114 * b as u32) / 1000;
    let readable = if light { luma >= 160 } else { luma <= 110 };
    // Pure black is what a failed or covered read gives.
    (readable && (r, g, b) != (0, 0, 0)).then(|| rgb(r, g, b))
}

/// Progress of a glide that started at `t0`, eased out (0 to 1).
pub(super) fn glide_ease(t0: Instant) -> f32 {
    let p = (t0.elapsed().as_secs_f32() * 1000.0 / GLIDE_MS).min(1.0);
    1.0 - (1.0 - p).powi(3)
}

// ---- window procedures -------------------------------------------------------------------------

/// Windows of the taskbar itself (Windows 10 / 11 / ExplorerPatcher), never treated as widgets.
pub(super) const TASKBAR_PARTS: [&str; 16] = [
    "Start",
    "TrayNotifyWnd",
    "ReBarWindow32",
    "MSTaskSwWClass",
    "MSTaskListWClass",
    "TrayDummySearchControl",
    "Windows.UI.Composition.DesktopWindowContentBridge",
    "Windows.UI.Core.CoreWindow",
    "Windows.UI.Input.InputSite.WindowClass",
    "WorkerW",
    "ClockButton",
    "TrayClockWClass",
    "TrayButton",
    "TrayShowDesktopButtonWClass",
    "SIBTrayButton",
    "BatteryHub.Taskbar.Strip",
];

/// Screen x where the room left of the notification area (from `tray_left`) ends: Windows 10 puts
/// "News and interests" there, in a window of its own (#962), whose class depends on the build
/// (DynamicContent1 is the search highlights button, elsewhere on the taskbar).
/// shortcut: the two classes other tools know of; not tried on Windows 10 here.
pub(super) fn tray_start(bar: HWND, tray_left: i32) -> i32 {
    for class in [w!("ShellFeedsTaskbarViewWindow"), w!("DynamicContent2")] {
        unsafe {
            let mut r = RECT::default();
            if let Ok(feeds) = FindWindowExW(Some(bar), None, class, None)
                && IsWindowVisible(feeds).as_bool()
                && GetWindowRect(feeds, &mut r).is_ok()
                && r.right > r.left
                && r.left < tray_left
            {
                return r.left;
            }
        }
    }
    tray_left
}

/// x ranges (client coordinates of `bar`) of other programs' windows embedded in the taskbar,
/// such as network or CPU meters: direct child windows that are not part of the taskbar.
/// Spans in `bar`'s client x as screen x.
pub(super) fn screen_spans(bar: HWND, spans: &[(i32, i32)]) -> Vec<(i32, i32)> {
    let mut p = POINT::default();
    unsafe {
        let _ = ClientToScreen(bar, &mut p);
    }
    spans.iter().map(|&(a, b)| (a + p.x, b + p.x)).collect()
}

pub(super) fn foreign_widgets(bar: HWND) -> Vec<(i32, i32)> {
    let mut out = Vec::new();
    unsafe {
        let mut br = RECT::default();
        let _ = GetClientRect(bar, &mut br);
        let mut after: Option<HWND> = None;
        while let Ok(h) = FindWindowExW(Some(bar), after, None, None) {
            if h.0.is_null() {
                break;
            }
            after = Some(h);
            if !IsWindowVisible(h).as_bool() {
                continue;
            }
            let mut cls = [0u16; 128];
            let n = GetClassNameW(h, &mut cls);
            let name = String::from_utf16_lossy(&cls[..n.max(0) as usize]);
            if TASKBAR_PARTS.contains(&name.as_str()) {
                continue;
            }
            let mut r = RECT::default();
            let _ = GetWindowRect(h, &mut r);
            let mut tl = POINT { x: r.left, y: r.top };
            let _ = ScreenToClient(bar, &mut tl);
            let w = r.right - r.left;
            // Skip empty and taskbar-wide windows (hosts, not widgets).
            if w <= 0 || r.bottom <= r.top || w * 2 > br.right - br.left {
                continue;
            }
            out.push((tl.x, tl.x + w));
        }
    }
    out
}

/// Compact widget, from the pieces (device, height): the tallest icon (a device's first piece)
/// and the tallest piece under one, over the devices that have both. Used by every device, so all
/// levels sit on one line (#845, #821).
pub(super) fn compact_lines(pieces: &[(Option<usize>, i32)]) -> (i32, i32) {
    let (mut icon, mut row) = (0, 0);
    for (k, &(dev, h)) in pieces.iter().enumerate() {
        if dev.is_none() {
            continue;
        }
        let first = k == 0 || pieces[k - 1].0 != dev;
        if !first {
            row = row.max(h);
        } else if pieces.get(k + 1).is_some_and(|q| q.0 == dev) {
            icon = icon.max(h);
        }
    }
    (icon, row)
}

/// A horizontal widget's room: `fits` as it is drawn now, `other_fits` in the other style.
/// Returns (drawn as rings from now on, there is room), or None while checking whether rings fit.
pub(super) fn squeeze_step(can_squeeze: bool, squeezed: bool, fits: bool, other_fits: impl FnOnce() -> Option<bool>) -> Option<(bool, bool)> {
    match (can_squeeze, squeezed) {
        (false, _) => Some((false, fits)),
        (true, false) if fits => Some((false, true)),
        (true, false) => {
            let rings_fit = other_fits()?;
            Some((rings_fit, rings_fit))
        }
        (true, true) if other_fits() == Some(true) => Some((false, true)),
        (true, true) => Some((true, fits)),
    }
}

/// Joins the visible readings for one processor. Each source keeps its own key and history. In ring
/// style they stay apart: the load has its ring, the temperature a ring of its own.
pub(super) fn sensor_rows(mut readings: Vec<DeviceStatus>, order: &[String], ring: bool) -> Vec<DeviceStatus> {
    for kind in [DeviceKind::Cpu, DeviceKind::Gpu].into_iter().filter(|_| !ring) {
        if let Some(load) = readings.iter().position(|s| s.kind == kind && s.percent >= 0)
            && let Some(temp) = readings.iter().position(|s| s.kind == kind && s.percent < 0 && s.temp.is_some())
        {
            readings[load].temp = readings[temp].temp;
            readings.remove(temp);
        }
    }
    readings.sort_by_key(|s| {
        let default = match s.kind {
            DeviceKind::Cpu => 0,
            DeviceKind::Memory => 1,
            DeviceKind::Network => 3,
            _ => 2,
        };
        order.iter().position(|key| *key == s.key).unwrap_or(order.len() + default)
    });
    readings
}

/// Text shown when hovering a device, short: "PRO 2 LIGHTSPEED: 96%" (+ charging / asleep).
pub(super) fn tip_of(d: &DeviceStatus, units: TemperatureUnit) -> String {
    let level = d.level_in(units);
    let numeric = level.ends_with('%');
    let state = if d.awaiting_report {
        format!(" ({})", tr(AWAITING_REPORT_LABEL))
    } else if d.asleep {
        format!(" ({})", tr("asleep"))
    } else if d.shows_full() && numeric {
        format!(" ({})", tr("full"))
    } else if (d.charging || d.is_charging_estimated()) && numeric {
        format!(" ({})", tr("charging"))
    } else {
        String::new()
    };
    format!("{}: {level}{state}", d.name)
}

/// `left` of a widget `w` wide moved clear of the span `other`: before it when widgets are placed
/// from the right end, else after it; unchanged when they don't overlap.
pub(super) fn beside(left: i32, w: i32, other: (i32, i32), gap: i32, from_right: bool) -> i32 {
    if left + w + gap <= other.0 || left >= other.1 + gap {
        left
    } else if from_right {
        (other.0 - gap - w).max(0)
    } else {
        other.1 + gap
    }
}

/// The sensors' widget dropped this close (px at 100 %) to the devices' one stays beside it.
pub(super) const DOCK_NEAR: f32 = 24.0;
/// Before the devices' widget (left of it), or after it.
pub(super) const DOCK_BEFORE: u32 = 1;
pub(super) const DOCK_AFTER: u32 = 2;

/// Where a widget spanning `own` was dropped, next to the devices' one spanning `devices`.
pub(super) fn dock_at(own: (i32, i32), devices: (i32, i32), near: i32) -> u32 {
    if (devices.0 - own.1).abs() <= near {
        DOCK_BEFORE
    } else if (own.0 - devices.1).abs() <= near {
        DOCK_AFTER
    } else {
        0
    }
}

/// `left` of the sensors' widget (`w` wide, placed by `lay`) with the devices' widget at
/// `devices`: beside it when docked there (before it when there is no room left of `end`, the
/// notification area), else only moved when they would overlap.
pub(super) fn clear_of_devices(left: i32, w: i32, devices: (i32, i32), gap: i32, lay: &Layout, end: i32) -> i32 {
    let before = (devices.0 - gap - w).max(0);
    match (lay.side == SIDE_FREE, lay.dock) {
        (true, DOCK_BEFORE) => before,
        (true, DOCK_AFTER) if devices.1 + gap + w <= end => devices.1 + gap,
        (true, DOCK_AFTER) => before,
        // Moved by hand: it gives way to the side it is on.
        (true, _) => beside(left, w, devices, gap, 2 * left + w < devices.0 + devices.1),
        (false, _) => beside(left, w, devices, gap, lay.side == SIDE_RIGHT),
    }
}

/// Placed pieces (x, y, shown), total height, device rows (from, to, device).
pub(super) type ColumnLayout = (Vec<(i32, i32, bool)>, i32, Vec<(i32, i32, usize)>);

/// Lays out strip pieces (device, width, height) as a column `w` wide: per device its first
/// piece (the icon) on one line and the rest (level, bolt) centred on the next; a piece that does
/// not fit beside the level is left out. Pieces of no device get a line of their own. Returns
/// (x, y, shown) per piece, the total height, and the y range of each device (from, to, device).
pub(super) fn column_layout(pieces: &[(Option<usize>, i32, i32)], w: i32, pad: i32, line_gap: i32, dev_gap: i32, piece_gap: i32) -> ColumnLayout {
    let mut out = vec![(0, 0, false); pieces.len()];
    let mut hits: Vec<(i32, i32, usize)> = Vec::new();
    let mut y = pad;
    let mut i = 0;
    while i < pieces.len() {
        let dev = pieces[i].0;
        let mut j = i + 1;
        while dev.is_some() && j < pieces.len() && pieces[j].0 == dev {
            j += 1;
        }
        let start = y;
        // First line: the icon.
        let (_, iw, ih) = pieces[i];
        out[i] = ((w - iw) / 2, y, true);
        y += ih;
        // Second line: the level and what fits beside it.
        if j > i + 1 {
            y += line_gap;
            let mut line_w = 0;
            let mut last = i + 1;
            #[allow(clippy::needless_range_loop)]
            for k in i + 1..j {
                let add = pieces[k].1 + if k > i + 1 { piece_gap } else { 0 };
                if k > i + 1 && line_w + add > w - 2 {
                    break;
                }
                line_w += add;
                last = k;
            }
            let line_h = (i + 1..=last).map(|k| pieces[k].2).max().unwrap_or(0);
            let mut x = (w - line_w) / 2;
            for k in i + 1..=last {
                out[k] = (x, y + (line_h - pieces[k].2) / 2, true);
                x += pieces[k].1 + piece_gap;
            }
            y += line_h;
        }
        if let Some(d) = dev {
            hits.push((start - dev_gap / 2, y + dev_gap / 2, d));
        }
        i = j;
        if i < pieces.len() {
            y += dev_gap;
        }
    }
    let h = y + pad;
    if let Some(first) = hits.first_mut() {
        first.0 = 0;
    }
    if let Some(last) = hits.last_mut() {
        last.1 = h;
    }
    (out, h, hits)
}

/// Whether the taskbar icons' alignment (`centred`) differs from the one seen before (`last`,
/// updated); the first look only learns it.
pub(super) fn alignment_changed(last: &mut Option<bool>, centred: bool) -> bool {
    let changed = last.is_some_and(|l| l != centred);
    *last = Some(centred);
    changed
}

/// Where a strip `w` wide that would start at `left` sits clear of `others` (`gap` px from them):
/// moved left past whatever is in its way, but never left of `floor` (the end of the task
/// buttons). When it would have to go further, it stays at `left` and the room check finds no room.
pub(super) fn clear_spot(left: i32, w: i32, gap: i32, others: &[(i32, i32)], floor: i32) -> i32 {
    let at = shift_left_of(left, w, gap, others);
    if at < floor { left } else { at }
}

/// Moves a strip of width `w` that would start at `left` further left until it overlaps none
/// of `others`, keeping `gap` px between them.
pub(super) fn shift_left_of(mut left: i32, w: i32, gap: i32, others: &[(i32, i32)]) -> i32 {
    for _ in 0..16 {
        match others.iter().filter(|(a, b)| *a < left + w && *b > left).map(|(a, _)| *a).min() {
            Some(a) => left = a - gap - w,
            None => break,
        }
    }
    left
}
