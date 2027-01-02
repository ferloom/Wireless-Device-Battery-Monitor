use super::*;

#[test]
fn press_posts_immediately_without_mouse_move_and_preserves_screen_position() {
    let _serial = MENU_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    unsafe {
        // Only the test's own hidden window receives these messages.
        let strip = CreateWindowExW(WS_EX_TOOLWINDOW, w!("STATIC"), None, WS_POPUP, 407, 1387, 229, 48, None, None, None, None).unwrap();
        let screen = RECT { left: 0, top: 0, right: 2560, bottom: 1440 };
        let group = RECT { left: 0, top: 1382, right: 399, bottom: 1440 };
        let dock = Dock::layout(screen, screen, 96, &[(strip, group)]);
        with_app(|a| {
            a.strip = strip;
            a.rusty = Some(dock);
        });
        let mut msg = MSG::default();
        let button = |kind, x: i32| strip_proc(strip, kind, WPARAM(0), LPARAM((x | 19 << 16) as isize));
        let posted = |msg: &mut MSG| PeekMessageW(msg, Some(strip), OPEN_MENU, OPEN_MENU, PM_REMOVE).as_bool();
        button(WM_RBUTTONDOWN, 93);
        assert!(posted(&mut msg), "press alone posts a menu request");
        assert!(waiting_for_menu(strip));
        // Move only our hidden test window. The point must have been
        // converted before the move, without sampling the real pointer.
        SetWindowPos(strip, None, 600, 1300, 0, 0, SWP_NOACTIVATE | SWP_NOZORDER | SWP_NOSIZE).unwrap();
        let click = take_press(strip).unwrap();
        assert_eq!(click.origin, POINT { x: 500, y: 1406 });
        button(WM_RBUTTONUP, 180);
        assert!(!posted(&mut msg) && !pending_for(strip));
        button(WM_RBUTTONDOWN, 13);
        button(WM_RBUTTONDOWN, 37);
        assert!(posted(&mut msg) && !posted(&mut msg));
        assert_eq!(take_press(strip).unwrap().origin, POINT { x: 637, y: 1319 });
        assert_eq!(mouse_point(0xfffe_fff9), POINT { x: -7, y: -2 });
        with_app(|a| {
            a.strip = HWND::default();
            a.rusty = None;
        });
        DestroyWindow(strip).unwrap();
    }
}

#[test]
fn a_secondary_press_uses_its_monitor_and_is_cancelled_when_the_copy_retires() {
    let _serial = MENU_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    unsafe {
        let strip = CreateWindowExW(WS_EX_TOOLWINDOW, w!("STATIC"), None, WS_POPUP, -1100, -55, 240, 48, None, None, None, None).unwrap();
        let screen = RECT { left: -1920, top: -1080, right: 0, bottom: 0 };
        let island = HWND(1 as *mut _);
        let band = RECT { top: -58, ..screen };
        let dock = Dock { bar: island, ..Dock::layout(screen, screen, 96, &[(island, band)]) };
        with_app(|a| {
            a.rusty = Some(Dock::layout(RECT::default(), RECT::default(), 96, &[]));
            a.mirroring = true;
            a.update_displays([(dock, "secondary".into())]);
            a.mirrors.push((island, strip));
            assert_eq!(a.dock_for(strip).unwrap().menu_bounds(strip).1, screen);
        });
        let button = |kind| strip_proc(strip, kind, WPARAM(0), LPARAM(37 | 19 << 16));
        let mut msg = MSG::default();
        button(WM_RBUTTONDOWN);
        assert!(PeekMessageW(&mut msg, Some(strip), OPEN_MENU, OPEN_MENU, PM_REMOVE).as_bool());
        assert_eq!(take_press(strip).unwrap().origin, POINT { x: -1063, y: -36 });
        button(WM_RBUTTONUP);
        assert!(!pending_for(strip));
        button(WM_RBUTTONDOWN);
        assert!(pending_for(strip));
        with_app(|a| {
            a.retire_dock_copy(strip);
            a.mirrors.clear();
            a.rusty_others.clear();
            a.rusty = None;
            a.mirroring = false;
        });
        assert!(!pending_for(strip));
        DestroyWindow(strip).unwrap();
    }
}

#[test]
fn queued_dock_press_survives_an_open_menu_and_uses_last_click() {
    let _serial = MENU_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    unsafe {
        let strip = CreateWindowExW(WS_EX_TOOLWINDOW, w!("STATIC"), None, WS_POPUP, 407, 1387, 229, 48, None, None, None, None).unwrap();
        let guard = MenuGuard::enter().unwrap();
        request_menu(strip, LPARAM(4 | 20 << 16));
        request_menu(strip, LPARAM(92 | 24 << 16));
        assert!(pending_for(strip));
        drop(guard);
        menu_wanted_now();
        let mut msg = MSG::default();
        assert!(PeekMessageW(&mut msg, Some(strip), WM_OPEN_QUEUED_MENU, WM_OPEN_QUEUED_MENU, PM_REMOVE).as_bool());
        MENU_REOPEN_POSTED.store(false, std::sync::atomic::Ordering::SeqCst);
        assert_eq!(take_press(strip).unwrap().origin, POINT { x: 499, y: 1411 });
        assert!(!pending_for(strip));
        DestroyWindow(strip).unwrap();
    }
}

#[test]
fn another_window_supersedes_a_queued_dock_press_without_blocking_the_next_one() {
    let _serial = MENU_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    unsafe {
        let window = || CreateWindowExW(WS_EX_TOOLWINDOW, w!("STATIC"), None, WS_POPUP, 0, 0, 100, 48, None, None, None, None).unwrap();
        let (strip, other) = (window(), window());
        let guard = MenuGuard::enter().unwrap();
        request_menu(strip, LPARAM(4 | 20 << 16));
        assert!(pending_for(strip));
        menu_later(other);
        drop(guard);
        menu_wanted_now();
        let mut msg = MSG::default();
        let queued = PeekMessageW(&mut msg, Some(other), WM_OPEN_QUEUED_MENU, WM_OPEN_QUEUED_MENU, PM_REMOVE).as_bool();
        MENU_REOPEN_POSTED.store(false, std::sync::atomic::Ordering::SeqCst);
        assert!(queued && !pending_for(strip));

        request_menu(strip, LPARAM(60 | 24 << 16));
        assert!(PeekMessageW(&mut msg, Some(strip), OPEN_MENU, OPEN_MENU, PM_REMOVE).as_bool());
        assert_eq!(take_press(strip).unwrap().origin, POINT { x: 60, y: 24 });
        DestroyWindow(other).unwrap();
        DestroyWindow(strip).unwrap();
    }
}

#[test]
fn retries_only_an_unpainted_instant_close_without_input() {
    let short = Duration::from_millis(3);
    assert!(retry_needed(false, 0, false, short, false));
    assert!(!retry_needed(true, 0, false, short, false));
    assert!(!retry_needed(false, 0, true, short, false));
    assert!(!retry_needed(false, 1, false, short, false));
    assert!(!retry_needed(false, 0, false, short, true));
    assert!(!retry_needed(false, 0, false, Duration::from_secs(1), false));
}

#[derive(Debug, PartialEq)]
struct Row {
    label: String,
    command: Option<u32>,
    state: u32,
    glyph: Option<char>,
    children: Vec<Row>,
}

fn snapshot(menu: HMENU, icons: &ui::MenuIcons) -> Vec<Row> {
    let count = unsafe { GetMenuItemCount(Some(menu)) };
    assert!(count >= 0);
    (0..count as u32)
        .map(|pos| {
            let mut buf = [0u16; 512];
            let item = ui::ModernMenu::menu_row(menu, pos, &mut buf).unwrap();
            let leaf = item.hSubMenu.0.is_null();
            // A popup's wID can be its process-local HMENU, not a command.
            Row {
                label: String::from_utf16_lossy(&buf[..item.cch as usize]),
                command: leaf.then_some(item.wID),
                state: item.fState.0,
                glyph: icons.glyph_of(menu, pos, item.wID),
                children: if leaf { Vec::new() } else { snapshot(item.hSubMenu, icons) },
            }
        })
        .collect()
}

#[test]
fn dock_menu_matches_original_shortcuts() {
    let devices =
        [("Mouse", DeviceKind::Mouse, 100), ("Keyboard", DeviceKind::Keyboard, 96), ("Headset", DeviceKind::Headset, -1), ("CPU", DeviceKind::Reading, 32)]
            .map(|(name, kind, percent)| DeviceStatus { key: format!("dock-test:{name}"), name: name.into(), kind, percent, ..Default::default() });
    let key = r"Software\BatteryHubTests\DockMenu";
    let hidden = HashSet::from([devices[1].key.clone()]);
    let build = |quick: bool| unsafe {
        let menu = CreatePopupMenu().unwrap();
        let widgets = CreatePopupMenu().unwrap();
        let mut icons = if quick { ui::MenuIcons::owner_drawn() } else { ui::MenuIcons::new(HWND::default(), true) };
        if quick {
            settings::append_quick_device_menus(menu, widgets, &devices, key, &hidden, &mut icons, panel_settings::DEVICE_LINKS);
        } else {
            settings::append_device_menus(menu, widgets, &devices, &[], key, &HashSet::new(), &hidden, false, &mut icons);
            panel_settings::quick_actions(menu, &mut icons);
            panel_settings::quick_actions(widgets, &mut icons);
        }
        let rows = [snapshot(menu, &icons), snapshot(widgets, &icons)];
        DestroyMenu(menu).unwrap();
        DestroyMenu(widgets).unwrap();
        rows
    };
    let original = build(false);
    let quick = build(true);
    assert_eq!(quick, original);
    let [batteries, widgets] = quick;
    assert_eq!(batteries.len(), 3);
    assert!(batteries[1].label.contains(tr("hidden").as_str()));
    assert_eq!(widgets.len(), 1);
    assert!(widgets[0].label.contains("32%"));
    assert_eq!(widgets[0].children.len(), 1);
    // Readings have a separate submenu but share the device list's indices.
    for (i, row) in batteries.iter().chain(&widgets).enumerate() {
        assert_eq!(row.children.last().unwrap().command, Some((panel_settings::DEVICE_LINKS.start + i) as u32));
    }
}
