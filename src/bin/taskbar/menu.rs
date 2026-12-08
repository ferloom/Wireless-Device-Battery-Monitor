//! Right-click context menu construction, command dispatch, device actions and connection merging.
use super::*;

/// Window that owns the context menu. A right-click on the widget inside a taskbar gives the menu to
/// that widget (a child of the taskbar): the taskbar then is the active window and stays shown while
/// the menu is open, also when it hides itself automatically (it hid and took the menu along when our
/// own window owned it). A copy on another monitor (a window of its own) owns its menu only while the
/// taskbars hide automatically; everything else (tray icon, card) uses our hidden main window.
/// `from` is the window that was right-clicked; the cursor position alone missed the widget where its
/// pixels are transparent.
pub(super) unsafe fn menu_owner(main: HWND, from: Option<HWND>) -> HWND {
    unsafe {
        let hides = taskbar_autohides();
        let owner = match from {
            Some(h) if !h.0.is_null() && IsWindow(Some(h)).as_bool() => {
                if is_child(h) || hides { h } else { main }
            }
            _ => main,
        };
        dbg_log(&format!("menu: from {from:?} autohide {hides} owner {owner:?} main {main:?}"));
        owner
    }
}

/// Windows' colour dialog, starting at `current`; None when cancelled.
pub(super) unsafe fn choose_color(owner: HWND, current: Option<(u8, u8, u8)>) -> Option<(u8, u8, u8)> {
    use windows::Win32::UI::Controls::Dialogs::{CC_FULLOPEN, CC_RGBINIT, CHOOSECOLORW, ChooseColorW};
    static CUSTOM: std::sync::Mutex<[u32; 16]> = std::sync::Mutex::new([0x00FF_FFFF; 16]);
    let mut custom = CUSTOM.lock().unwrap_or_else(|e| e.into_inner()).map(COLORREF);
    let mut cc = CHOOSECOLORW {
        lStructSize: size_of::<CHOOSECOLORW>() as u32,
        hwndOwner: owner,
        rgbResult: current.map(|(r, g, b)| rgb(r, g, b)).unwrap_or(COLORREF(0x00FF_FFFF)),
        lpCustColors: custom.as_mut_ptr(),
        Flags: CC_FULLOPEN | CC_RGBINIT,
        ..Default::default()
    };
    let ok = unsafe { ChooseColorW(&mut cc) }.as_bool();
    *CUSTOM.lock().unwrap_or_else(|e| e.into_inner()) = custom.map(|c| c.0);
    let c = cc.rgbResult.0;
    ok.then_some(((c & 0xFF) as u8, (c >> 8 & 0xFF) as u8, (c >> 16 & 0xFF) as u8))
}

/// Windows' file dialog for a device's own icon (#476); None when cancelled.
pub(super) unsafe fn choose_icon(owner: HWND) -> Option<String> {
    use windows::core::{PCWSTR, PWSTR};
    use windows::Win32::UI::Controls::Dialogs::{
        OFN_EXPLORER, OFN_FILEMUSTEXIST, OFN_HIDEREADONLY, OFN_NOCHANGEDIR, OFN_PATHMUSTEXIST, OPENFILENAMEW, GetOpenFileNameW,
    };
    let filter: Vec<u16> = "Icon files\0*.ico;*.png;*.bmp;*.gif;*.jpg;*.jpeg\0All files\0*.*\0\0".encode_utf16().collect();
    let title: Vec<u16> = tr("Custom icon...").encode_utf16().chain(Some(0)).collect();
    let mut file = vec![0u16; 32768];
    let mut ofn = OPENFILENAMEW {
        lStructSize: size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: owner,
        lpstrFilter: PCWSTR::from_raw(filter.as_ptr()),
        lpstrFile: PWSTR::from_raw(file.as_mut_ptr()),
        nMaxFile: file.len() as u32,
        lpstrTitle: PCWSTR::from_raw(title.as_ptr()),
        Flags: OFN_EXPLORER | OFN_FILEMUSTEXIST | OFN_HIDEREADONLY | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR,
        ..Default::default()
    };
    if !unsafe { GetOpenFileNameW(&mut ofn) }.as_bool() {
        return None;
    }
    let n = file.iter().position(|&c| c == 0).unwrap_or(file.len());
    let path = String::from_utf16_lossy(&file[..n]);
    (!path.is_empty()).then_some(path)
}

/// Windows' file dialog for selecting a low-battery alert `.wav` file; None when cancelled.
pub(super) unsafe fn choose_sound(owner: HWND) -> Option<String> {
    use windows::core::{PCWSTR, PWSTR};
    use windows::Win32::UI::Controls::Dialogs::{
        GetOpenFileNameW, OFN_EXPLORER, OFN_FILEMUSTEXIST, OFN_HIDEREADONLY, OFN_NOCHANGEDIR, OFN_PATHMUSTEXIST, OPENFILENAMEW,
    };
    let filter: Vec<u16> = "Wave audio (*.wav)\0*.wav\0All files\0*.*\0\0".encode_utf16().collect();
    let title: Vec<u16> = tr("Import sound file (.wav)...").encode_utf16().chain(Some(0)).collect();
    let mut file = vec![0u16; 32768];
    let mut ofn = OPENFILENAMEW {
        lStructSize: size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: owner,
        lpstrFilter: PCWSTR::from_raw(filter.as_ptr()),
        lpstrFile: PWSTR::from_raw(file.as_mut_ptr()),
        nMaxFile: file.len() as u32,
        lpstrTitle: PCWSTR::from_raw(title.as_ptr()),
        Flags: OFN_EXPLORER | OFN_FILEMUSTEXIST | OFN_HIDEREADONLY | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR,
        ..Default::default()
    };
    if !unsafe { GetOpenFileNameW(&mut ofn) }.as_bool() {
        return None;
    }
    let n = file.iter().position(|&c| c == 0).unwrap_or(file.len());
    let path = String::from_utf16_lossy(&file[..n]);
    (!path.is_empty()).then_some(path)
}

/// The right-click menu of one DPI chip: just "Modify DPI". True when it was chosen.
pub(super) unsafe fn show_dpi_menu(owner: HWND) -> bool {
    unsafe {
        let Ok(menu) = CreatePopupMenu() else { return false };
        let _ = AppendMenuW(menu, MF_STRING, ID_DPI_EDIT, &windows::core::HSTRING::from(tr("Modify DPI")));
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let cmd = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_LEFTBUTTON, pt.x, pt.y, None, owner, None);
        let _ = DestroyMenu(menu);
        cmd.0 as usize == ID_DPI_EDIT
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum MenuContinuation {
    Close,
    Restore,
    Update,
}

/// Decides whether the command can run inside the native menu loop or needs to end tracking.
pub(super) fn menu_continuation(id: usize, devices: &[DeviceStatus]) -> MenuContinuation {
    use MenuContinuation::{Close, Restore, Update};
    use settings::{DeviceAction, ProfileAction};
    if let Some((_, action)) = settings::decode_profile_menu_id(id) {
        return match action {
            ProfileAction::ChooseColor | ProfileAction::BatteryAlerts => Restore,
            _ => Update,
        };
    }
    if id >= settings::MERGE_ID_BASE {
        return Close;
    }
    if let Some((device_index, action)) = settings::decode_menu_id(id) {
        return match action {
            DeviceAction::CardOpen(_) | DeviceAction::CardDismiss(_) | DeviceAction::SaveProfile(_)
            | DeviceAction::ToggleCardChart | DeviceAction::ToggleCardTime | DeviceAction::ToggleGlow
            | DeviceAction::ToggleRedIcon | DeviceAction::ToggleRiseCharging | DeviceAction::IconColor(_)
            | DeviceAction::Threshold(_) | DeviceAction::Buds(_) | DeviceAction::ToggleShown
            | DeviceAction::ToggleSameNamePrompt | DeviceAction::ResetIcon => Update,
            DeviceAction::ToggleBatteryOnly
                if devices.get(device_index).is_some_and(|d| settings::battery_only(SETTINGS_KEY, &d.key)) => Update,
            DeviceAction::ToggleKeep | DeviceAction::ResetName => Restore,
            _ => Close,
        };
    }
    match id {
        ID_AUTO_UPDATE if auto_update() => Update,
        ID_SILENT_UPDATE if silent_install() => Update,
        ID_BACKGROUND | ID_COMPACT | ID_SHOW_EMPTY | ID_LOCK_ORDER | ID_CHARGE_ANIM
        | ID_RING | ID_CONNECTION_ICONS | ID_LEVEL_COLORS | ID_GREY_CARD | ID_SHOW_BAR | ID_SHOW_PERCENT
        | ID_CAPTIONS | ID_TEXT_BOLD | ID_AUTOSTART | ID_ON_CHANGE | ID_PAUSE_IN_GAMES | ID_MOUSE_DPI
        | ID_SOUND_TOGGLE | ID_SOUND_RESET | ID_TEMPERATURE_CELSIUS | ID_TEMPERATURE_FAHRENHEIT | ID_TEMPERATURE_TEXT => Update,
        id if (ID_TEXT_SIZE_FIRST..ID_TEXT_SIZE_FIRST + TEXT_SIZES.len()).contains(&id)
            || (ID_INTERVAL_BASE..ID_INTERVAL_BASE + INTERVALS.len()).contains(&id)
            || (ID_KEEP_LEVEL_BASE..ID_KEEP_LEVEL_BASE + KEEP_LEVEL_HOURS.len()).contains(&id)
            || (ID_HOT_FIRST..ID_HOT_FIRST + HOT_CHOICES.len()).contains(&id) => Update,
        ID_MIRRORING | ID_PS_BLUETOOTH | ID_SYSTEM_STATS | ID_GPU_TEMPERATURE | ID_NETWORK_SPEED
        | ID_POSITION_LEFT | ID_POSITION_RIGHT | ID_SIDE_LEFT | ID_SIDE_RIGHT | ID_SIDE_ICONS | ID_SIDE_BEFORE
        | ID_HEIGHT_UP | ID_HEIGHT_DOWN | ID_LANG_AUTO => Restore,
        id if (ID_HEIGHT_FIRST..ID_HEIGHT_FIRST + HEIGHT_OFFSETS.len()).contains(&id)
            || (ID_POSITION_FIRST..ID_POSITION_FIRST + POSITION_OFFSETS.len()).contains(&id)
            || (ID_LANG_FIRST..=ID_LANG_LAST).contains(&id) => Restore,
        _ => Close,
    }
}

pub(super) struct MenuEntries {
    pub(super) target: HWND,
    pub(super) look: Look,
    pub(super) mirroring: bool,
    pub(super) offset: u32,
    pub(super) offset_y: i32,
    pub(super) others: Vec<(String, String)>,
    pub(super) languages: Vec<(String, String)>,
    pub(super) default_previews: Vec<Option<settings::NewDeviceDefaults>>,
}

pub(super) unsafe fn show_menu(from: Option<HWND>) {
    // A menu keeps its owner in place across settings changes and restoration.
    let Some(guard) = MenuGuard::enter() else { return };
    let mut guard = Some(guard);
    let mut bookmark = None;
    let mut origin = POINT::default();
    let _ = unsafe { GetCursorPos(&mut origin) };
    loop {
        bookmark = unsafe { show_menu_once(from, &mut guard, origin, bookmark) };
        if bookmark.is_none() {
            break;
        }
    }
}

pub(super) unsafe fn show_menu_once(
    from: Option<HWND>,
    guard: &mut Option<MenuGuard>,
    origin: POINT,
    bookmark: Option<menu_session::Bookmark>,
) -> Option<menu_session::Bookmark> {
    unsafe {
        use std::rc::Rc;

        let (main, taskbar, devices) = with_app(|a| {
            a.hide_tip();
            a.menu_on = from.filter(|h| a.view(*h).is_some()).unwrap_or(a.strip);
            // The devices, then the sensors when the widget the menu is on shows them.
            let bar = a.bar_of(a.menu_on);
            let look = a.look_for_bar(bar);
            let mut devices = a.connected();
            if look.sources.any() {
                let order = a.sensor_layout(bar).order;
                let mut sensors: Vec<DeviceStatus> = a.sensors.iter().map(|s| &s.status).filter(|s| look.sensor_enabled(s)).cloned().collect();
                sensors.sort_by_key(|s| order.iter().position(|k| *k == s.key).unwrap_or(usize::MAX));
                devices.extend(sensors);
            }
            (a.main, a.taskbar, devices)
        })
        .unwrap_or_default();
        // Known connections that are off now: they can be joined too (#818).
        let off: Vec<DeviceStatus> = with_app(|a| {
            a.dashboard_devices().into_iter().map(|d| d.0).filter(|d| !d.connected && !a.devices.contains_key(&d.key)).collect()
        })
        .unwrap_or_default();
        let devices = Rc::new(devices);
        let off = Rc::new(off);
        let menu_devices = Rc::clone(&devices);
        let menu_off = Rc::clone(&off);
        let populate = Rc::new(move |menu: HMENU, icons: &mut ui::MenuIcons| {
            let devices = menu_devices.as_slice();
            let off = menu_off.as_slice();
            let (renamed, hidden, vertical, units) = with_app(|a| {
                let renamed = a.names.keys().cloned().collect();
                let hidden = a.look_for_bar(a.bar_of(a.menu_on)).hidden;
                (renamed, hidden, a.vertical, a.temperature_unit)
            }).unwrap_or_default();
            ui::MenuIcons::check_or_icon(menu);
            // The dashboard at once (it opens on the first device; the others are a click away).
            let has_any = devices.iter().any(|d| !d.is_system()) || with_app(|a| !a.dashboard_devices().is_empty()).unwrap_or(false);
            let _ = AppendMenuW(menu, MF_STRING | if has_any { MF_ENABLED } else { MF_GRAYED }, ID_DASHBOARD, &windows::core::HSTRING::from(tr("Dashboard...")));
            icons.set(menu, ID_DASHBOARD as u32, false, ui::glyph::DASHBOARD);
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, windows::core::PCWSTR::null());
            // One submenu per device: dashboard, history, statistics, rename and its warnings.
            let default_previews = settings::append_device_menus(menu, devices, off, SETTINGS_KEY, &renamed, &hidden, vertical, units, icons);
            if !devices.is_empty() {
                let _ = AppendMenuW(menu, MF_SEPARATOR, 0, windows::core::PCWSTR::null());
            }
            let _ = AppendMenuW(menu, MF_STRING, ID_REFRESH_DEVICES, &windows::core::HSTRING::from(tr("Refresh devices")));
            icons.set(menu, ID_REFRESH_DEVICES as u32, false, ui::glyph::SYNC);
            let _ = AppendMenuW(menu, MF_STRING, ID_REFRESH_LEVELS, &windows::core::HSTRING::from(tr("Refresh battery levels")));
            icons.set(menu, ID_REFRESH_LEVELS as u32, false, ui::glyph::REFRESH);
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, windows::core::PCWSTR::null());
            let check = |on: bool| if on { MF_CHECKED } else { MF_UNCHECKED };
            // Look of the widget: plate behind it, position, and which monitors show it.
            let (choice, icons_mode, hide_empty, vertical_bar, look, voice_enabled, text_size, text_bold) =
                with_app(|a| (a.choice.clone(), a.icons_mode, a.hide_empty, a.vertical, a.look_for_bar(a.bar_of(a.menu_on)), a.voice_enabled, a.text_size, a.text_bold)).unwrap_or_default();
            let (background, compact) = (look.background, look.compact);
            // The settings of the widget the menu was opened on (its own with "Mirror other widgets" off).
            let (target, lay, mirroring, lock_order) =
                with_app(|a| (a.menu_on, a.layout_of(a.menu_on), a.mirroring, a.lock_order)).unwrap_or_default();
            let (offset, offset_y, align_left) = (lay.offset, lay.offset_y, lay.side != SIDE_RIGHT);
            let others: Vec<(String, String)> =
                secondary_taskbars().into_iter().take(ID_MONITOR_GONE - ID_MONITOR_FIRST).map(|b| (monitor_id(b), monitor_label(b))).collect();
            let languages = batteryhub::i18n::available();
            // Widget: how and where the strip looks (#520).
            if let Ok(widget) = CreatePopupMenu() {
                ui::MenuIcons::check_or_icon(widget);
                let _ = AppendMenuW(
                    widget,
                    MF_STRING | check(!hide_empty),
                    ID_SHOW_EMPTY,
                    &windows::core::HSTRING::from(tr("Show the icon when no device is connected")),
                );
                icons.set(widget, ID_SHOW_EMPTY as u32, false, ui::glyph::NO_BATTERY);
                let _ = AppendMenuW(
                    widget,
                    MF_STRING | check(icons_mode),
                    ID_ICONS_MODE,
                    &windows::core::HSTRING::from(tr("Show as notification-area icons (Windows arranges them)")),
                );
                icons.set(widget, ID_ICONS_MODE as u32, false, ui::glyph::TRAY);
                let _ = AppendMenuW(
                    widget,
                    MF_STRING | check(background),
                    ID_BACKGROUND,
                    &windows::core::HSTRING::from(tr("Background behind taskbar text (for translucent taskbars)")),
                );
                icons.set(widget, ID_BACKGROUND as u32, false, ui::glyph::PICTURE);
                let grey_card = batteryhub::util::reg_get_dword(SETTINGS_KEY, "GreyCard").unwrap_or(0) != 0;
                let _ = AppendMenuW(
                    widget,
                    MF_STRING | check(grey_card),
                    ID_GREY_CARD,
                    &windows::core::HSTRING::from(tr("Grey hover card (instead of the taskbar's colour)")),
                );
                icons.set(widget, ID_GREY_CARD as u32, false, ui::glyph::PICTURE);
                // Widget position: next to the clock or next to the taskbar icons (horizontal taskbars).
                if let Ok(sub) = CreatePopupMenu() {
                    let _ = AppendMenuW(sub, MF_STRING, ID_SIDE_RIGHT, &windows::core::HSTRING::from(tr("Right")));
                    let left_ok = if vertical_bar { MF_GRAYED } else { MF_ENABLED };
                    let _ = AppendMenuW(sub, MF_STRING | left_ok, ID_SIDE_ICONS, &windows::core::HSTRING::from(tr("Next to the icons")));
                    let _ = AppendMenuW(sub, MF_STRING | left_ok, ID_SIDE_LEFT, &windows::core::HSTRING::from(tr("Left")));
                    // Right before the taskbar icons: only when they are centred.
                    let before_ok = if vertical_bar || !taskbar_centred() { MF_GRAYED } else { MF_ENABLED };
                    let _ = AppendMenuW(sub, MF_STRING | before_ok, ID_SIDE_BEFORE, &windows::core::HSTRING::from(tr("Before the icons")));
                    let on = match lay.side {
                        _ if vertical_bar => Some(ID_SIDE_RIGHT),
                        SIDE_LEFT => Some(ID_SIDE_LEFT),
                        SIDE_ICONS => Some(ID_SIDE_ICONS),
                        SIDE_BEFORE => Some(ID_SIDE_BEFORE),
                        SIDE_FREE => None,
                        _ => Some(ID_SIDE_RIGHT),
                    };
                    match on {
                        Some(on) => {
                            let _ = CheckMenuRadioItem(sub, ID_SIDE_RIGHT as u32, ID_SIDE_BEFORE as u32, on as u32, MF_BYCOMMAND.0);
                        }
                        None => {
                            // Put somewhere with the mouse ("Position on the taskbar > Change position").
                            let _ = AppendMenuW(sub, MF_STRING | MF_GRAYED | MF_CHECKED, 0, &windows::core::HSTRING::from(tr("Where you moved it")));
                        }
                    }
                    let n = GetMenuItemCount(Some(widget));
                    let _ = AppendMenuW(widget, MF_STRING | MF_POPUP, sub.0 as usize, &windows::core::HSTRING::from(tr("Widget position")));
                    icons.set(widget, n as u32, true, ui::glyph::SETTINGS);
                }
                let compact_usable = !look.ring && !look.show_bar && !look.percent_off && !vertical_bar;
                let _ = AppendMenuW(
                    widget,
                    MF_STRING | check(compact) | if compact_usable { MF_ENABLED } else { MF_GRAYED },
                    ID_COMPACT,
                    &windows::core::HSTRING::from(tr("Icons above percentages (narrower)")),
                );
                icons.set(widget, ID_COMPACT as u32, false, ui::glyph::SHRINK);
                let _ = AppendMenuW(widget, MF_STRING | check(look.sources.loads), ID_SYSTEM_STATS, &windows::core::HSTRING::from(tr("Show CPU, GPU and RAM")));
                icons.set(widget, ID_SYSTEM_STATS as u32, false, ui::glyph::CHIP);
                let _ = AppendMenuW(widget, MF_STRING | check(look.sources.net), ID_NETWORK_SPEED, &windows::core::HSTRING::from(tr("Show network speed")));
                icons.set(widget, ID_NETWORK_SPEED as u32, false, ui::glyph::WIFI);
                if let Ok(sub) = CreatePopupMenu() {
                    ui::MenuIcons::check_or_icon(sub);
                    for (id, label, on) in [
                        (ID_CPU_TEMPERATURE, CPU_TEMPERATURE_LABEL, look.sources.cpu_temp),
                        (ID_GPU_TEMPERATURE, GPU_TEMPERATURE_LABEL, look.sources.gpu_temp),
                    ] {
                        let _ = AppendMenuW(sub, MF_STRING | check(on), id, &windows::core::HSTRING::from(tr(label)));
                        icons.set(sub, id as u32, false, ui::glyph::CHIP);
                    }
                    if !batteryhub::cpuhelper::ready() && batteryhub::cputemp::read().is_none() {
                        let _ = AppendMenuW(sub, MF_STRING, ID_CPU_ADMIN, &windows::core::HSTRING::from(tr("CPU temperature: allow with administrator rights...")));
                    }
                    if batteryhub::cpuhelper::installed() {
                        let _ = AppendMenuW(sub, MF_STRING, ID_CPU_REMOVE, &windows::core::HSTRING::from(tr("Remove the CPU temperature driver...")));
                    }
                    let _ = AppendMenuW(sub, MF_SEPARATOR, 0, windows::core::PCWSTR::null());
                    let (text_off, hot_from, units) = with_app(|a| (a.temp_text_off, a.hot_from, a.temperature_unit)).unwrap_or_default();
                    let usable = if look.ring { MF_ENABLED } else { MF_GRAYED };
                    let _ = AppendMenuW(sub, MF_STRING | check(!text_off) | usable, ID_TEMPERATURE_TEXT, &windows::core::HSTRING::from(tr("Show the temperature beside the ring")));
                    if let Ok(levels) = CreatePopupMenu() {
                        let chosen = if hot_from == 0 { batteryhub::sysmon::HOT_C } else { hot_from };
                        for (n, t) in HOT_CHOICES.into_iter().enumerate() {
                            let label = if t < 0 { tr("Never") } else { units.display(f64::from(t)) };
                            let _ = AppendMenuW(levels, MF_STRING | check(t == chosen), ID_HOT_FIRST + n, &windows::core::HSTRING::from(label));
                        }
                        let _ = AppendMenuW(sub, MF_STRING | MF_POPUP, levels.0 as usize, &windows::core::HSTRING::from(tr("Turn red from")));
                    }
                    let _ = AppendMenuW(sub, MF_SEPARATOR, 0, windows::core::PCWSTR::null());
                    for (id, unit) in [(ID_TEMPERATURE_CELSIUS, TemperatureUnit::Celsius), (ID_TEMPERATURE_FAHRENHEIT, TemperatureUnit::Fahrenheit)] {
                        let _ = AppendMenuW(sub, MF_STRING, id, &windows::core::HSTRING::from(unit.symbol()));
                    }
                    let selected = if units == TemperatureUnit::Fahrenheit { ID_TEMPERATURE_FAHRENHEIT } else { ID_TEMPERATURE_CELSIUS };
                    let _ = CheckMenuRadioItem(sub, ID_TEMPERATURE_CELSIUS as u32, ID_TEMPERATURE_FAHRENHEIT as u32, selected as u32, MF_BYCOMMAND.0);
                    let n = GetMenuItemCount(Some(widget));
                    let _ = AppendMenuW(widget, MF_STRING | MF_POPUP, sub.0 as usize, &windows::core::HSTRING::from(tr("Temperature")));
                    icons.set(widget, n as u32, true, ui::glyph::CHIP);
                }
                if let Ok(sub) = CreatePopupMenu() {
                    let mut checked = ID_POSITION_CUSTOM;
                    for (i, px) in POSITION_OFFSETS.iter().enumerate() {
                        let label = if *px == 0 { tr("Next to the notification area") } else { trf("{px} px to the left", &[("px", &px.to_string())]) };
                        let grey = if align_left && !vertical_bar { MF_GRAYED } else { MF_ENABLED };
                        let _ = AppendMenuW(sub, MF_STRING | grey, ID_POSITION_FIRST + i, &windows::core::HSTRING::from(label));
                        if *px == offset {
                            checked = ID_POSITION_FIRST + i;
                        }
                    }
                    if checked == ID_POSITION_CUSTOM {
                        // Set with the 10 px steps (or by hand in the registry, TaskbarOffset).
                        let label = trf("Custom: {px} px to the left", &[("px", &offset.to_string())]);
                        let _ = AppendMenuW(sub, MF_STRING | MF_GRAYED, ID_POSITION_CUSTOM, &windows::core::HSTRING::from(label));
                    }
                    let _ = CheckMenuRadioItem(sub, ID_POSITION_FIRST as u32, ID_POSITION_CUSTOM as u32, checked as u32, MF_BYCOMMAND.0);
                    let _ = AppendMenuW(sub, MF_SEPARATOR, 0, windows::core::PCWSTR::null());
                    let step = |on: bool| if on && !(align_left && !vertical_bar) { MF_STRING } else { MF_STRING | MF_GRAYED };
                    let _ = AppendMenuW(sub, step(offset < POSITION_MAX), ID_POSITION_LEFT, &windows::core::HSTRING::from(tr("Move 10 px left")));
                    icons.set(sub, ID_POSITION_LEFT as u32, false, ui::glyph::LEFT);
                    let _ = AppendMenuW(sub, step(offset > 0), ID_POSITION_RIGHT, &windows::core::HSTRING::from(tr("Move 10 px right")));
                    icons.set(sub, ID_POSITION_RIGHT as u32, false, ui::glyph::RIGHT);
                    // Anywhere along the taskbar: the widget follows the mouse, a click puts it down.
                    let _ = AppendMenuW(sub, MF_SEPARATOR, 0, windows::core::PCWSTR::null());
                    let _ = AppendMenuW(
                        sub,
                        MF_STRING | if vertical_bar { MF_GRAYED } else { MF_ENABLED },
                        ID_POSITION_MOVE,
                        &windows::core::HSTRING::from(tr("Change position (move it, then click)")),
                    );
                    icons.set(sub, ID_POSITION_MOVE as u32, false, ui::glyph::SETTINGS);
                    let n = GetMenuItemCount(Some(widget));
                    let _ = AppendMenuW(widget, MF_STRING | MF_POPUP, sub.0 as usize, &windows::core::HSTRING::from(tr("Position on the taskbar")));
                    icons.set(widget, n as u32, true, ui::glyph::SETTINGS);
                }
                if let Ok(sub) = CreatePopupMenu() {
                    let mut checked = ID_HEIGHT_CUSTOM;
                    for (i, px) in HEIGHT_OFFSETS.iter().enumerate() {
                        let label = match *px {
                            0 => tr("Centred"),
                            p if p < 0 => trf("{px} px up", &[("px", &(-p).to_string())]),
                            p => trf("{px} px down", &[("px", &p.to_string())]),
                        };
                        let _ = AppendMenuW(sub, MF_STRING, ID_HEIGHT_FIRST + i, &windows::core::HSTRING::from(label));
                        if *px == offset_y {
                            checked = ID_HEIGHT_FIRST + i;
                        }
                    }
                    if checked == ID_HEIGHT_CUSTOM {
                        let label = if offset_y < 0 {
                            trf("Custom: {px} px up", &[("px", &(-offset_y).to_string())])
                        } else {
                            trf("Custom: {px} px down", &[("px", &offset_y.to_string())])
                        };
                        let _ = AppendMenuW(sub, MF_STRING | MF_GRAYED, ID_HEIGHT_CUSTOM, &windows::core::HSTRING::from(label));
                    }
                    let _ = CheckMenuRadioItem(sub, ID_HEIGHT_FIRST as u32, ID_HEIGHT_CUSTOM as u32, checked as u32, MF_BYCOMMAND.0);
                    let _ = AppendMenuW(sub, MF_SEPARATOR, 0, windows::core::PCWSTR::null());
                    let step = |on: bool| if on { MF_STRING } else { MF_STRING | MF_GRAYED };
                    let _ = AppendMenuW(sub, step(offset_y > -HEIGHT_MAX), ID_HEIGHT_UP, &windows::core::HSTRING::from(tr("Move 10 px up")));
                    icons.set(sub, ID_HEIGHT_UP as u32, false, ui::glyph::UP);
                    let _ = AppendMenuW(sub, step(offset_y < HEIGHT_MAX), ID_HEIGHT_DOWN, &windows::core::HSTRING::from(tr("Move 10 px down")));
                    icons.set(sub, ID_HEIGHT_DOWN as u32, false, ui::glyph::DOWN);
                    let n = GetMenuItemCount(Some(widget));
                    let _ = AppendMenuW(widget, MF_STRING | MF_POPUP, sub.0 as usize, &windows::core::HSTRING::from(tr("Height on the taskbar")));
                    icons.set(widget, n as u32, true, ui::glyph::SETTINGS);
                }
                // With more than one monitor: all of them, the main one only, or one other monitor only.
                if !others.is_empty()
                    && let Ok(sub) = CreatePopupMenu()
                {
                    let _ = AppendMenuW(sub, MF_STRING, ID_MONITOR_ALL, &windows::core::HSTRING::from(tr("All monitors")));
                    let _ = AppendMenuW(sub, MF_STRING, ID_MONITOR_MAIN, &windows::core::HSTRING::from(tr("Main monitor only")));
                    let ids: Vec<String> = others.iter().map(|o| o.0.clone()).collect();
                    let checked = match choice.as_str() {
                        "all" => ID_MONITOR_ALL,
                        "main" => ID_MONITOR_MAIN,
                        id => match find_monitor(&monitor_id(taskbar), &ids, id) {
                            Some(SelectedMonitor::Main) => ID_MONITOR_MAIN,
                            Some(SelectedMonitor::Other(i)) => ID_MONITOR_FIRST + i,
                            None => ID_MONITOR_GONE,
                        },
                    };
                    for (i, (_, label)) in others.iter().enumerate() {
                        let _ = AppendMenuW(sub, MF_STRING, ID_MONITOR_FIRST + i, &windows::core::HSTRING::from(trf("{monitor} only", &[("monitor", label)])));
                    }
                    if checked == ID_MONITOR_GONE {
                        let _ = AppendMenuW(
                            sub,
                            MF_STRING | MF_GRAYED,
                            ID_MONITOR_GONE,
                            &windows::core::HSTRING::from(tr("Chosen monitor (not connected, shown on main)")),
                        );
                    }
                    let _ = CheckMenuRadioItem(sub, ID_MONITOR_ALL as u32, ID_MONITOR_GONE as u32, checked as u32, MF_BYCOMMAND.0);
                    let n = GetMenuItemCount(Some(widget));
                    let _ = AppendMenuW(widget, MF_STRING | MF_POPUP, sub.0 as usize, &windows::core::HSTRING::from(tr("Show widget on")));
                    icons.set(widget, n as u32, true, ui::glyph::MONITOR);
                    let _ = AppendMenuW(widget, MF_STRING | check(mirroring), ID_MIRRORING, &windows::core::HSTRING::from(tr("Mirror other widgets")));
                    icons.set(widget, ID_MIRRORING as u32, false, ui::glyph::COPY);
                }
                let _ = AppendMenuW(widget, MF_STRING | check(lock_order), ID_LOCK_ORDER, &windows::core::HSTRING::from(tr("Lock device positions")));
                icons.set(widget, ID_LOCK_ORDER as u32, false, ui::glyph::LOCK);
                let (charge_anim, ring, connection_icons, show_bar, show_percent) = (look.charge_anim, look.ring, look.badges, look.show_bar, look.percent());
                let _ = AppendMenuW(widget, MF_SEPARATOR, 0, windows::core::PCWSTR::null());
                let _ = AppendMenuW(widget, MF_STRING | check(ring), ID_RING, &windows::core::HSTRING::from(tr("Ring style (icon inside a ring filled to the level)")));
                icons.set(widget, ID_RING as u32, false, ui::glyph::RING);
                let _ = AppendMenuW(widget, MF_STRING | check(show_bar), ID_SHOW_BAR, &windows::core::HSTRING::from(tr("Show battery bar")));
                icons.set(widget, ID_SHOW_BAR as u32, false, ui::glyph::STATISTICS);
                let _ = AppendMenuW(widget, MF_STRING | check(show_percent), ID_SHOW_PERCENT, &windows::core::HSTRING::from(tr("Show battery percentage")));
                icons.set(widget, ID_SHOW_PERCENT as u32, false, ui::glyph::VIEW);
                if let Ok(sub) = CreatePopupMenu() {
                    ui::MenuIcons::check_or_icon(sub);
                    let mut checked = None;
                    for (idx, (sz, label)) in TEXT_SIZES.iter().enumerate() {
                        let id = ID_TEXT_SIZE_FIRST + idx;
                        let _ = AppendMenuW(sub, MF_STRING, id, &windows::core::HSTRING::from(tr(label)));
                        if *sz == if text_size == 0 { TEXT_SIZE_DEFAULT } else { text_size } {
                            checked = Some(id as u32);
                        }
                    }
                    if let Some(id) = checked {
                        let _ = CheckMenuRadioItem(sub, ID_TEXT_SIZE_FIRST as u32, (ID_TEXT_SIZE_FIRST + TEXT_SIZES.len() - 1) as u32, id, MF_BYCOMMAND.0);
                    }
                    let _ = AppendMenuW(sub, MF_SEPARATOR, 0, windows::core::PCWSTR::null());
                    let _ = AppendMenuW(sub, MF_STRING | check(text_bold), ID_TEXT_BOLD, &windows::core::HSTRING::from(tr("Bold percentage text")));
                    let n = GetMenuItemCount(Some(widget));
                    let _ = AppendMenuW(widget, MF_STRING | MF_POPUP, sub.0 as usize, &windows::core::HSTRING::from(tr("Percentage text size")));
                    icons.set(widget, n as u32, true, ui::glyph::SETTINGS);
                }
                let _ = AppendMenuW(widget, MF_STRING | check(charge_anim), ID_CHARGE_ANIM, &windows::core::HSTRING::from(tr("Charging animation")));
                icons.set(widget, ID_CHARGE_ANIM as u32, false, ui::glyph::BOLT);
                let _ = AppendMenuW(widget, MF_STRING | check(look.level_colors), ID_LEVEL_COLORS, &windows::core::HSTRING::from(tr("Colour by level (green, yellow, red)")));
                icons.set(widget, ID_LEVEL_COLORS as u32, false, ui::glyph::COLOR);
                let _ = AppendMenuW(widget, MF_STRING | check(connection_icons), ID_CONNECTION_ICONS, &windows::core::HSTRING::from(tr("Show connection icons")));
                icons.set(widget, ID_CONNECTION_ICONS as u32, false, ui::glyph::WIFI);
                let captions = with_app(|a| !a.captions_off).unwrap_or(true);
                let _ = AppendMenuW(widget, MF_STRING | check(captions), ID_CAPTIONS, &windows::core::HSTRING::from(tr("Captions for devices of the same kind")));
                let n = GetMenuItemCount(Some(menu));
                let _ = AppendMenuW(menu, MF_STRING | MF_POPUP, widget.0 as usize, &windows::core::HSTRING::from(tr("Widget")));
                icons.set(menu, n as u32, true, ui::glyph::VIEW);
            }
            // Settings: reading, language, autostart and updates.
            if let Ok(settings_menu) = CreatePopupMenu() {
                ui::MenuIcons::check_or_icon(settings_menu);
                // How often the battery levels are read, and whether a device change triggers a read.
                if let Ok(sub) = CreatePopupMenu() {
                    let current = refresh_minutes();
                    for (j, (m, label)) in INTERVALS.iter().enumerate() {
                        let check = if *m == current { MF_CHECKED } else { MF_UNCHECKED };
                        let _ = AppendMenuW(sub, MF_STRING | check, ID_INTERVAL_BASE + j, &windows::core::HSTRING::from(tr(label)));
                    }
                    let n = GetMenuItemCount(Some(settings_menu));
                    let _ = AppendMenuW(settings_menu, MF_STRING | MF_POPUP, sub.0 as usize, &windows::core::HSTRING::from(tr("Refresh battery every")));
                    icons.set(settings_menu, n as u32, true, ui::glyph::HISTORY);
                }
                if let Ok(sub) = CreatePopupMenu() {
                    let current = keep_level_hours();
                    for (j, (hours, label)) in KEEP_LEVEL_HOURS.iter().enumerate() {
                        let check = if *hours == current { MF_CHECKED } else { MF_UNCHECKED };
                        let _ = AppendMenuW(sub, MF_STRING | check, ID_KEEP_LEVEL_BASE + j, &windows::core::HSTRING::from(tr(label)));
                    }
                    let n = GetMenuItemCount(Some(settings_menu));
                    let _ = AppendMenuW(settings_menu, MF_STRING | MF_POPUP, sub.0 as usize, &windows::core::HSTRING::from(tr("Keep last level for")));
                    icons.set(settings_menu, n as u32, true, ui::glyph::HISTORY);
                }
                let on_change = if refresh_on_change() { MF_CHECKED } else { MF_UNCHECKED };
                let _ = AppendMenuW(settings_menu, MF_STRING | on_change, ID_ON_CHANGE, &windows::core::HSTRING::from(tr("Refresh when a device connects or disconnects")));
                icons.set(settings_menu, ID_ON_CHANGE as u32, false, ui::glyph::USB);
                let _ = AppendMenuW(settings_menu, MF_STRING | check(pause_in_games()), ID_PAUSE_IN_GAMES, &windows::core::HSTRING::from(tr("Pause battery reads while a game is full screen")));
                icons.set(settings_menu, ID_PAUSE_IN_GAMES as u32, false, ui::glyph::SILENT);
                let _ = AppendMenuW(settings_menu, MF_STRING | check(batteryhub::drivers::razer::dpi_shown()), ID_MOUSE_DPI, &windows::core::HSTRING::from(tr("Mouse DPI on the hover card (Razer, Logitech)")));
                icons.set(settings_menu, ID_MOUSE_DPI as u32, false, ui::glyph::TOUCH);
                let _ = AppendMenuW(
                    settings_menu,
                    MF_STRING | check(ps_bluetooth()),
                    ID_PS_BLUETOOTH,
                    &windows::core::HSTRING::from(tr("PlayStation battery over Bluetooth (some games then ignore the controller)")),
                );
                icons.set(settings_menu, ID_PS_BLUETOOTH as u32, false, ui::glyph::WIFI);
                if let Ok(sub) = CreatePopupMenu() {
                    ui::MenuIcons::check_or_icon(sub);
                    let _ = AppendMenuW(sub, MF_STRING | check(voice_enabled), ID_SOUND_TOGGLE, &windows::core::HSTRING::from(tr("Enable (20% / 10%)")));
                    let _ = AppendMenuW(sub, MF_SEPARATOR, 0, windows::core::PCWSTR::null());
                    let data_dir = voice_data_dir();
                    let has_custom = alerts::custom_sound_path(&data_dir).is_file();
                    let current_label = if has_custom {
                        let name = batteryhub::util::reg_get_string(SETTINGS_KEY, "LowBatterySoundName")
                            .filter(|s| !s.is_empty())
                            .unwrap_or_else(|| "low-battery.wav".into());
                        trf("Current: {name}", &[("name", &name)])
                    } else {
                        tr("Current: Windows default sound")
                    };
                    let _ = AppendMenuW(sub, MF_STRING | MF_GRAYED, 0, &windows::core::HSTRING::from(current_label));
                    let _ = AppendMenuW(sub, MF_STRING, ID_SOUND_IMPORT, &windows::core::HSTRING::from(tr("Import sound file (.wav)...")));
                    let _ = AppendMenuW(sub, MF_STRING, ID_SOUND_TEST, &windows::core::HSTRING::from(tr("Test sound")));
                    let _ = AppendMenuW(sub, MF_STRING | if has_custom { MF_ENABLED } else { MF_GRAYED }, ID_SOUND_RESET, &windows::core::HSTRING::from(tr("Reset to Windows default")));
                    let n = GetMenuItemCount(Some(settings_menu));
                    let _ = AppendMenuW(settings_menu, MF_STRING | MF_POPUP, sub.0 as usize, &windows::core::HSTRING::from(tr("Low-battery sound")));
                    icons.set(settings_menu, n as u32, true, ui::glyph::BELL);
                }
                let _ = AppendMenuW(settings_menu, MF_SEPARATOR, 0, windows::core::PCWSTR::null());
                settings::append_device_profiles(settings_menu, SETTINGS_KEY, icons);
                let _ = AppendMenuW(settings_menu, MF_SEPARATOR, 0, windows::core::PCWSTR::null());
                // Language: Windows' language, every built-in and user language, and a new one.
                if let Ok(sub) = CreatePopupMenu() {
                    ui::MenuIcons::check_or_icon(sub);
                    let chosen = language_choice();
                    // Names the language it resolves to: Windows' display language, not its region format.
                    let codes: Vec<String> = languages.iter().map(|(c, _)| c.clone()).collect();
                    let auto = batteryhub::i18n::pick(&batteryhub::i18n::windows_language(), &codes);
                    let auto_name = languages.iter().find(|(c, _)| c.eq_ignore_ascii_case(&auto)).map_or(auto.as_str(), |(_, n)| n.as_str());
                    let auto_label = format!("{} ({auto_name})", tr("Windows language"));
                    let _ = AppendMenuW(sub, MF_STRING | check(chosen.is_empty()), ID_LANG_AUTO, &windows::core::HSTRING::from(auto_label));
                    let _ = AppendMenuW(sub, MF_SEPARATOR, 0, windows::core::PCWSTR::null());
                    for (i, (code, name)) in languages.iter().enumerate().take(ID_LANG_LAST - ID_LANG_FIRST + 1) {
                        let on = chosen.eq_ignore_ascii_case(code);
                        let _ = AppendMenuW(sub, MF_STRING | check(on), ID_LANG_FIRST + i, &windows::core::HSTRING::from(name.as_str()));
                    }
                    let _ = AppendMenuW(sub, MF_SEPARATOR, 0, windows::core::PCWSTR::null());
                    let _ = AppendMenuW(sub, MF_STRING, ID_LANG_NEW, &windows::core::HSTRING::from(tr("Create your own language...")));
                    icons.set(sub, ID_LANG_NEW as u32, false, ui::glyph::ADD);
                    let _ = AppendMenuW(sub, MF_STRING, ID_LANG_FOLDER, &windows::core::HSTRING::from(tr("Open the languages folder")));
                    icons.set(sub, ID_LANG_FOLDER as u32, false, ui::glyph::FOLDER);
                    let n = GetMenuItemCount(Some(settings_menu));
                    let _ = AppendMenuW(settings_menu, MF_STRING | MF_POPUP, sub.0 as usize, &windows::core::HSTRING::from(tr("Language")));
                    icons.set(settings_menu, n as u32, true, ui::glyph::LANGUAGE);
                }
                let _ = AppendMenuW(settings_menu, MF_SEPARATOR, 0, windows::core::PCWSTR::null());
                let _ = AppendMenuW(
                    settings_menu,
                    MF_STRING | check(ui::autostart_enabled(autostart_name())),
                    ID_AUTOSTART,
                    &windows::core::HSTRING::from(tr("Automatically start with Windows")),
                );
                icons.set(settings_menu, ID_AUTOSTART as u32, false, ui::glyph::POWER);
                let _ = AppendMenuW(settings_menu, MF_STRING | check(auto_update()), ID_AUTO_UPDATE, &windows::core::HSTRING::from(tr("Automatically check for updates")));
                icons.set(settings_menu, ID_AUTO_UPDATE as u32, false, ui::glyph::SYNC);
                let _ = AppendMenuW(
                    settings_menu,
                    MF_STRING
                        | check(silent_install())
                        | if auto_update() { MF_ENABLED } else { MF_GRAYED },
                    ID_SILENT_UPDATE,
                    &windows::core::HSTRING::from(tr("Install updates silently")),
                );
                icons.set(settings_menu, ID_SILENT_UPDATE as u32, false, ui::glyph::SILENT);
                let n = GetMenuItemCount(Some(menu));
                let _ = AppendMenuW(menu, MF_STRING | MF_POPUP, settings_menu.0 as usize, &windows::core::HSTRING::from(tr("Settings")));
                icons.set(menu, n as u32, true, ui::glyph::SETTINGS);
            }
            // Help: updates, other versions, device requests, the project's pages and the latest
            // releases (their pages; loaded in the background).
            if let Ok(sub) = CreatePopupMenu() {
                ui::MenuIcons::check_or_icon(sub);
                let busy = UPDATE_BUSY.load(std::sync::atomic::Ordering::Relaxed);
                let label = if busy { tr("Checking for updates...") } else { tr("Check for updates...") };
                let _ = AppendMenuW(sub, MF_STRING | if busy { MF_GRAYED } else { MF_ENABLED }, ID_CHECK_UPDATES, &windows::core::HSTRING::from(label));
                icons.set(sub, ID_CHECK_UPDATES as u32, false, ui::glyph::DOWNLOAD);
                let _ = AppendMenuW(sub, MF_STRING, ID_VERSIONS, &windows::core::HSTRING::from(tr("Install another version...")));
                icons.set(sub, ID_VERSIONS as u32, false, ui::glyph::HISTORY);
                let _ = AppendMenuW(sub, MF_STRING, ID_REQUEST, &windows::core::HSTRING::from(tr("Request support for a device...")));
                icons.set(sub, ID_REQUEST as u32, false, ui::glyph::MAIL);
                let _ = AppendMenuW(sub, MF_SEPARATOR, 0, windows::core::PCWSTR::null());
                let _ = AppendMenuW(sub, MF_STRING, ID_HELP_GITHUB, &windows::core::HSTRING::from(tr("Go to the GitHub page")));
                icons.set(sub, ID_HELP_GITHUB as u32, false, ui::glyph::INFO);
                let _ = AppendMenuW(sub, MF_STRING, ID_HELP_DISCORD, &windows::core::HSTRING::from(tr("Join the Discord server")));
                icons.set(sub, ID_HELP_DISCORD as u32, false, ui::glyph::CHAT);
                let _ = AppendMenuW(sub, MF_STRING, ID_HELP_FREE, &windows::core::HSTRING::from(format!("{}  ♥", tr("BatteryHub is free and will stay free"))));
                icons.set(sub, ID_HELP_FREE as u32, false, ui::glyph::HEART);
                let _ = AppendMenuW(sub, MF_SEPARATOR, 0, windows::core::PCWSTR::null());
                let _ = AppendMenuW(sub, MF_STRING | MF_GRAYED, 0, &windows::core::HSTRING::from(tr("Recent updates")));
                let releases = recent_releases();
                if releases.is_empty() {
                    let _ = AppendMenuW(sub, MF_STRING | MF_GRAYED, 0, &windows::core::HSTRING::from(tr("Loading...")));
                }
                for (i, (version, _)) in releases.iter().enumerate().take(HELP_RELEASES) {
                    let label = if *version == batteryhub::install::VERSION { format!("v{version}  ✓") } else { format!("v{version}") };
                    let _ = AppendMenuW(sub, MF_STRING, ID_HELP_RELEASE_FIRST + i, &windows::core::HSTRING::from(label));
                }
                let n = GetMenuItemCount(Some(menu));
                let _ = AppendMenuW(menu, MF_STRING | MF_POPUP, sub.0 as usize, &windows::core::HSTRING::from(tr("Help")));
                icons.set(menu, n as u32, true, ui::glyph::INFO);
            }
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, windows::core::PCWSTR::null());
            let _ = AppendMenuW(menu, MF_STRING, ID_EXIT, &windows::core::HSTRING::from(tr("Exit")));
            icons.set(menu, ID_EXIT as u32, false, ui::glyph::EXIT);
            MenuEntries { target, look, mirroring, offset, offset_y, others, languages, default_previews }
        });
        let command_devices = Rc::clone(&devices);
        let command_off = Rc::clone(&off);
        let run_command = Rc::new(move |cmd, entries: &MenuEntries| {
            let devices = command_devices.as_slice();
            let off = command_off.as_slice();
            let MenuEntries { target, look, mirroring, offset, offset_y, others, languages, default_previews } = entries;
            let (target, mirroring, offset, offset_y) = (*target, *mirroring, *offset, *offset_y);
            match cmd {
                ID_EXIT => {
                    let _ = DestroyWindow(main);
                }
                ID_REFRESH_DEVICES => {
                    with_app(|a| a.manual_refresh(true));
                }
                ID_DASHBOARD => {
                    if let Some((first, _)) = with_app(|a| a.dashboard_devices().into_iter().next()).flatten() {
                        device_action(&first, settings::DeviceAction::Dashboard(0), devices, None);
                    }
                }
                ID_REFRESH_LEVELS => {
                    with_app(|a| a.manual_refresh(false));
                }
                ID_CHECK_UPDATES => check_for_updates(main, false),
                ID_VERSIONS => open_version_list(main),
                ID_ICONS_MODE => {
                    let on = with_app(|a| {
                        a.icons_mode = !a.icons_mode;
                        save_dword("NotificationIcons", a.icons_mode as u32);
                        a.sync_sensor_thread();
                        if a.icons_mode {
                            a.set_fallback(true);
                        } else {
                            a.set_fallback(false);
                            a.tick();
                        }
                        a.icons_mode
                    })
                    .unwrap_or(false);
                    if on {
                        message(
                            main,
                            &tr(
                                "BatteryHub now shows one notification-area icon per device, with its level drawn in the icon.\n\nWindows places these icons like any other: drag them to reorder, or move them in or out of the hidden-icons area. If you don't see them, open Settings > Personalization > Taskbar > Other system tray icons and turn BatteryHub on.",
                            ),
                            MB_OK | MB_ICONINFORMATION,
                        );
                    }
                }
                ID_SIDE_RIGHT | ID_SIDE_LEFT | ID_SIDE_ICONS | ID_SIDE_BEFORE => {
                    let side = match cmd {
                        ID_SIDE_LEFT => SIDE_LEFT,
                        ID_SIDE_ICONS => SIDE_ICONS,
                        ID_SIDE_BEFORE => SIDE_BEFORE,
                        _ => SIDE_RIGHT,
                    };
                    with_app(|a| a.change_layout(target, true, |l| l.side = side));
                }
                ID_POSITION_MOVE => {
                    with_app(|a| a.begin_move(target));
                }
                ID_RING => {
                    with_app(|a| {
                        a.set_look(target, None, |l| l.ring = !l.ring);
                        a.pop_changed(target);
                    });
                }
                ID_SHOW_BAR => {
                    with_app(|a| {
                        a.set_look(target, None, |l| l.show_bar = !l.show_bar);
                        a.pop_changed(target);
                    });
                }
                ID_SHOW_PERCENT => {
                    with_app(|a| {
                        a.set_look(target, None, |l| if l.ring { l.ring_percent = !l.ring_percent } else { l.percent_off = !l.percent_off });
                        a.pop_changed(target);
                    });
                }
                id if (ID_TEXT_SIZE_FIRST..ID_TEXT_SIZE_FIRST + TEXT_SIZES.len()).contains(&id) => {
                    let sz = TEXT_SIZES[id - ID_TEXT_SIZE_FIRST].0;
                    with_app(|a| a.set_text_style(sz, a.text_bold));
                }
                ID_TEXT_BOLD => {
                    with_app(|a| a.set_text_style(a.text_size, !a.text_bold));
                }
                ID_CHARGE_ANIM => {
                    with_app(|a| a.set_look(target, None, |l| l.charge_anim = !l.charge_anim));
                }
                ID_CAPTIONS => {
                    with_app(|a| {
                        a.captions_off = !a.captions_off;
                        save_dword("HideCaptions", a.captions_off as u32);
                        a.paint();
                        a.tick();
                    });
                }
                ID_LEVEL_COLORS => {
                    with_app(|a| a.set_look(target, None, |l| l.level_colors = !l.level_colors));
                }
                ID_CONNECTION_ICONS => {
                    with_app(|a| {
                        let on = !a.look_for_bar(a.bar_of(target)).badges;
                        // Same pop in both directions: appearing and disappearing.
                        a.badge_at = Some((Instant::now(), on));
                        a.set_look(target, None, |l| l.badges = on);
                    });
                }
                ID_LOCK_ORDER => {
                    with_app(|a| {
                        a.lock_order = !a.lock_order;
                        save_dword("LockDeviceOrder", a.lock_order as u32);
                        settings::ORDER_LOCKED.store(a.lock_order, std::sync::atomic::Ordering::Relaxed);
                    });
                }
                ID_MIRRORING => {
                    let on = !mirroring;
                    message(
                        main,
                        &tr(if on { MIRROR_ON_TEXT } else { MIRROR_OFF_TEXT }),
                        MB_OK | MB_ICONINFORMATION,
                    );
                    with_app(|a| {
                        // Turning it off: every copy starts from the main widget's place and order.
                        if !on {
                            let lay = a.main_layout();
                            let bars: Vec<HWND> = a.mirrors.iter().chain(a.parked.iter()).map(|m| m.0).collect();
                            for bar in bars {
                                if load_layout(bar, &lay.look).is_none() {
                                    let key = widget_key(bar);
                                    save_layout(&key, &lay);
                                    settings::set_order(&key, &lay.order);
                                }
                            }
                        }
                        a.mirroring = on;
                        save_dword("MirrorWidgets", on as u32);
                        a.sensor_lays.borrow_mut().clear();
                        for v in a.views.values_mut() {
                            v.lay = None;
                            v.reordered = true;
                        }
                        a.last_place = Default::default();
                        a.paint();
                        a.sync_mirrors();
                    });
                }
                ID_SHOW_EMPTY => {
                    with_app(|a| {
                        a.hide_empty = !a.hide_empty;
                        save_dword("HideWhenEmpty", a.hide_empty as u32);
                        a.paint();
                        a.sync_app_icon();
                    });
                }
                ID_HELP_GITHUB => open_url(&format!("https://github.com/{}", batteryhub::update::REPO)),
                ID_HELP_DISCORD => open_url(DISCORD_URL),
                ID_HELP_FREE => open_url(SUPPORT_URL),
                id if (ID_HELP_RELEASE_FIRST..ID_HELP_RELEASE_FIRST + HELP_RELEASES).contains(&id) => {
                    if let Some((_, url)) = recent_releases().get(id - ID_HELP_RELEASE_FIRST) {
                        open_url(url);
                    }
                }
                ID_COMPACT => {
                    with_app(|a| {
                        a.set_look(target, None, |l| l.compact = !l.compact);
                        a.pop_changed(target);
                    });
                }
                ID_GREY_CARD => {
                    with_app(|a| {
                        a.grey_card = !a.grey_card;
                        save_dword("GreyCard", a.grey_card as u32);
                        a.card_cache.clear();
                    });
                }
                ID_BACKGROUND => {
                    with_app(|a| a.set_look(target, None, |l| l.background = !l.background));
                }
                ID_NETWORK_SPEED => {
                    with_app(|a| a.set_look(target, None, |l| l.sources.net = !l.sources.net));
                }
                ID_SYSTEM_STATS => {
                    with_app(|a| a.set_look(target, None, |l| l.sources.loads = !l.sources.loads));
                }
                ID_CPU_TEMPERATURE => {
                    // Switched on with nothing to read it from: administrator rights first.
                    let off = !look.sources.cpu_temp;
                    if off && !batteryhub::cpuhelper::ready() && batteryhub::cputemp::read().is_none() {
                        set_up_cpu_temperature(main, target);
                    } else {
                        with_app(|a| a.set_look(target, None, |l| l.sources.cpu_temp = !l.sources.cpu_temp));
                    }
                }
                ID_CPU_ADMIN => set_up_cpu_temperature(main, target),
                ID_CPU_REMOVE => remove_cpu_temperature(main, target),
                ID_GPU_TEMPERATURE => {
                    with_app(|a| a.set_look(target, None, |l| l.sources.gpu_temp = !l.sources.gpu_temp));
                }
                ID_TEMPERATURE_TEXT => {
                    with_app(|a| {
                        a.temp_text_off = !a.temp_text_off;
                        save_dword("HideTemperatureText", a.temp_text_off as u32);
                        a.repaint_temperatures();
                    });
                }
                id if (ID_HOT_FIRST..ID_HOT_FIRST + HOT_CHOICES.len()).contains(&id) => {
                    with_app(|a| {
                        a.hot_from = HOT_CHOICES[id - ID_HOT_FIRST];
                        save_dword("HotTemperature", a.hot_from as u32);
                        a.repaint_temperatures();
                    });
                }
                id @ (ID_TEMPERATURE_CELSIUS | ID_TEMPERATURE_FAHRENHEIT) => {
                    let unit = if id == ID_TEMPERATURE_FAHRENHEIT { TemperatureUnit::Fahrenheit } else { TemperatureUnit::Celsius };
                    with_app(|a| {
                        if a.temperature_unit != unit && settings::set_temperature_unit(SETTINGS_KEY, unit) {
                            a.temperature_unit = unit;
                            a.card_cache.clear();
                            a.paint_sensors();
                        }
                    });
                }
                id if (ID_POSITION_FIRST..ID_POSITION_FIRST + POSITION_OFFSETS.len()).contains(&id) => {
                    with_app(|a| a.change_layout(target, true, |l| l.offset = POSITION_OFFSETS[id - ID_POSITION_FIRST]));
                }
                ID_POSITION_LEFT => {
                    with_app(|a| a.change_layout(target, true, |l| l.offset = (offset + 10).min(POSITION_MAX)));
                }
                ID_POSITION_RIGHT => {
                    with_app(|a| a.change_layout(target, true, |l| l.offset = offset.saturating_sub(10)));
                }
                id if (ID_HEIGHT_FIRST..ID_HEIGHT_FIRST + HEIGHT_OFFSETS.len()).contains(&id) => {
                    with_app(|a| a.change_layout(target, true, |l| l.offset_y = HEIGHT_OFFSETS[id - ID_HEIGHT_FIRST]));
                }
                ID_HEIGHT_UP => {
                    with_app(|a| a.change_layout(target, true, |l| l.offset_y = (offset_y - 10).max(-HEIGHT_MAX)));
                }
                ID_HEIGHT_DOWN => {
                    with_app(|a| a.change_layout(target, true, |l| l.offset_y = (offset_y + 10).min(HEIGHT_MAX)));
                }
                id if id == ID_MONITOR_ALL || id == ID_MONITOR_MAIN || (ID_MONITOR_FIRST..ID_MONITOR_FIRST + others.len()).contains(&id) => {
                    let v = match id {
                        ID_MONITOR_ALL => "all".to_string(),
                        ID_MONITOR_MAIN => "main".to_string(),
                        i => others[i - ID_MONITOR_FIRST].0.clone(),
                    };
                    batteryhub::util::reg_set_string(SETTINGS_KEY, "WidgetMonitor", &v);
                    with_app(|a| {
                        a.choice = v;
                        a.sync_mirrors();
                    });
                }
                ID_AUTO_UPDATE => {
                    let on = !auto_update();
                    save_dword("AutoCheckUpdates", on as u32);
                    if on {
                        message(
                            main,
                            &tr(
                                "Automatic update check is on.\n\nBatteryHub looks for a new version only when it starts (at sign-in or when you start it), not while it runs. When there is one, it asks you whether to update (or, with \"Install updates silently\", installs it in the background).",
                            ),
                            MB_OK | MB_ICONINFORMATION,
                        );
                    }
                }
                ID_SILENT_UPDATE => {
                    let on = !silent_install();
                    save_dword("SilentUpdates", on as u32);
                    if on {
                        message(
                            main,
                            &tr(
                                "Silent updates are on.\n\nWhen BatteryHub starts and finds a new version, it downloads it from GitHub, checks its SHA-256 checksum and installs it in the background, without asking and without showing anything. Your settings and autostart are kept.",
                            ),
                            MB_OK | MB_ICONINFORMATION,
                        );
                    }
                }
                ID_REQUEST => batteryhub::report_window::show(),
                ID_LANG_AUTO => set_language(""),
                id if (ID_LANG_FIRST..=ID_LANG_LAST).contains(&id) => {
                    if let Some((code, _)) = languages.get(id - ID_LANG_FIRST) {
                        set_language(code);
                    }
                }
                ID_LANG_NEW => match batteryhub::i18n::create_template() {
                    Ok(path) => {
                        let _ = std::process::Command::new("notepad.exe").arg(&path).spawn();
                        message(
                            main,
                            &trf(
                                "A new language file was created:\n{path}\n\nIt lists every text of BatteryHub. Write the translation after the equals sign on each line, set @code and @name at the top, save it, and then pick it in the Language menu. Texts you leave out stay in English.",
                                &[("path", &path.display().to_string())],
                            ),
                            MB_OK | MB_ICONINFORMATION,
                        );
                    }
                    Err(e) => {
                        message(main, &trf("Could not create the language file:\n{error}", &[("error", &e.to_string())]), MB_OK | MB_ICONWARNING);
                    }
                },
                ID_LANG_FOLDER => {
                    let dir = batteryhub::i18n::user_dir();
                    let _ = std::fs::create_dir_all(&dir);
                    let _ = std::process::Command::new("explorer.exe").arg(&dir).spawn();
                }
                ID_AUTOSTART => {
                    let on = !ui::autostart_enabled(autostart_name());
                    ui::set_autostart(autostart_name(), on);
                    if on {
                        // A "disabled" state left in Task Manager would keep it from starting.
                        batteryhub::util::reg_delete_value(batteryhub::install::STARTUP_APPROVED_KEY, autostart_name());
                    }
                }
                ID_ON_CHANGE => {
                    save_dword("RefreshOnDeviceChange", !refresh_on_change() as u32);
                    ON_CHANGE.store(2, std::sync::atomic::Ordering::Relaxed);
                }
                ID_PAUSE_IN_GAMES => save_dword("PauseInGames", !pause_in_games() as u32),
                ID_MOUSE_DPI => {
                    let on = !batteryhub::drivers::razer::dpi_shown();
                    save_dword(batteryhub::drivers::razer::DPI_VALUE, on as u32);
                    with_app(|a| {
                        if !on {
                            a.devices.values_mut().for_each(|t| t.status.dpi = None);
                        }
                        a.start_poll();
                    });
                }
                ID_PS_BLUETOOTH => {
                    save_dword(batteryhub::drivers::playstation::BT_FULL_VALUE, !ps_bluetooth() as u32);
                    with_app(|a| a.start_poll());
                }
                ID_SOUND_TOGGLE => {
                    let on = with_app(|a| {
                        a.voice_enabled = !a.voice_enabled;
                        if !a.voice_enabled {
                            a.voice_alerts = alerts::VoiceAlerts::default();
                        }
                        a.voice_enabled
                    })
                    .unwrap_or(false);
                    save_dword("LowBatterySound", on as u32);
                }
                ID_SOUND_IMPORT => {
                    if let Some(path) = choose_sound(main) {
                        match alerts::import_low_battery_sound(std::path::Path::new(&path), &voice_data_dir()) {
                            Ok(name) => {
                                batteryhub::util::reg_set_string(SETTINGS_KEY, "LowBatterySoundName", &name);
                                alerts::play_low_battery_sound(&voice_data_dir());
                            }
                            Err(_) => {
                                let msg = windows::core::HSTRING::from(tr("Could not import the sound file. Choose a valid .wav file."));
                                let cap = windows::core::HSTRING::from(tr("Low-battery sound"));
                                let _ = MessageBoxW(Some(main), &msg, &cap, MB_OK | MB_ICONWARNING);
                            }
                        }
                    }
                }
                ID_SOUND_TEST => {
                    alerts::play_low_battery_sound(&voice_data_dir());
                }
                ID_SOUND_RESET => {
                    if alerts::reset_low_battery_sound(&voice_data_dir()).is_ok() {
                        batteryhub::util::reg_delete_value(SETTINGS_KEY, "LowBatterySoundName");
                    }
                }
                id if (ID_INTERVAL_BASE..ID_INTERVAL_BASE + INTERVALS.len()).contains(&id) => {
                    let minutes = INTERVALS[id - ID_INTERVAL_BASE].0;
                    save_dword("RefreshMinutes", minutes);
                    SetTimer(Some(main), TIMER_POLL, minutes * 60_000, None);
                }
                id if (ID_KEEP_LEVEL_BASE..ID_KEEP_LEVEL_BASE + KEEP_LEVEL_HOURS.len()).contains(&id) => {
                    let hours = KEEP_LEVEL_HOURS[id - ID_KEEP_LEVEL_BASE].0;
                    save_dword("KeepLastLevelHours", hours);
                    with_app(|a| a.keep_hours = hours);
                }
                id if settings::decode_profile_menu_id(id).is_some() => {
                    if let Some((profile, action)) = settings::decode_profile_menu_id(id) {
                        edit_device_profile(main, profile, action);
                    }
                }
                id if id >= settings::MERGE_ID_BASE => {
                    if let Some((dev, target)) = settings::decode_merge_id(id)
                        && let (Some(a), Some(b)) = (devices.get(dev), devices.iter().chain(off.iter()).nth(target))
                    {
                        // The menu hides Join on joined devices; a stale command must not rejoin
                        // them either. Only Separate is offered until they are apart again.
                        let merged = settings::merged_targets(SETTINGS_KEY);
                        if !settings::is_merged(&merged, &a.key) && !settings::is_merged(&merged, &b.key) {
                            join_devices(a, b);
                        }
                    }
                }
                id => {
                    if let Some((dev, action)) = settings::decode_menu_id(id)
                        && let Some(d) = devices.get(dev)
                    {
                        device_action(d, action, devices, default_previews[dev]);
                    }
                }
            }
        });
        let dark = !ui::taskbar_is_light();
        let mut icons = ui::MenuIcons::new(main, dark);
        if let Ok(menu) = CreatePopupMenu() {
            let entries = Rc::new(RefCell::new(populate(menu, &mut icons)));
            // With an auto-hiding taskbar the menu belongs to the strip under the cursor (a child of
            // the taskbar): the taskbar then stays the active window and stays shown while the menu
            // is open. Owned by our own window instead, the taskbar hid as soon as the mouse left it
            // for the menu, and took the menu with it.
            let mut owner = menu_owner(main, from);
            // The window to activate: the taskbar itself for the strip inside it (a child window can't
            // be the foreground window). With nothing active, StartAllBack's auto-hide hid the
            // taskbar as soon as the mouse left it for the menu and activated its own edge window,
            // which closed the menu.
            let root = GetAncestor(owner, GA_ROOT);
            let active = if root.0.is_null() { owner } else { root };
            let _ = SetForegroundWindow(active);
            if active != main && GetForegroundWindow() != active {
                // Not allowed to activate the taskbar: our own window then, so the menu stays open
                // even if the taskbar hides.
                owner = main;
                let _ = SetForegroundWindow(main);
            }
            dbg_log(&format!("menu: active {active:?} foreground {:?} owner {owner:?}", GetForegroundWindow()));
            // Menu colours follow the taskbar: dark on a dark taskbar, light on a light one.
            ui::set_menu_theme(owner, dark);
            // Drawn like Windows 11's own context menus (rows, icons, highlight, chevrons).
            let modern = Rc::new(ui::ModernMenu::apply(menu, &icons, owner, dark));
            let update = Rc::new({
                let (devices, populate, run_command, entries, modern) =
                    (Rc::clone(&devices), Rc::clone(&populate), Rc::clone(&run_command), Rc::clone(&entries), Rc::clone(&modern));
                move |command: Option<usize>, ancestors: &[HMENU]| {
                    if command.is_some_and(|id| menu_continuation(id, &devices) != MenuContinuation::Update) {
                        return None;
                    }
                    let fresh = CreatePopupMenu().ok()?;
                    if let Some(id) = command {
                        run_command(id, &entries.borrow());
                    }
                    let mut glyphs = ui::MenuIcons::owner_drawn();
                    entries.replace(populate(fresh, &mut glyphs));
                    let refreshed = modern.refresh(menu, fresh, &glyphs, ancestors);
                    let _ = DestroyMenu(fresh);
                    Some(refreshed)
                }
            });
            let (cmd, reopen) = menu_session::track(menu, owner, origin, bookmark, update);
            let bookmark = reopen.or_else(|| {
                (!matches!(cmd, ID_AUTO_UPDATE | ID_SILENT_UPDATE) && menu_continuation(cmd, &devices) != MenuContinuation::Close)
                    .then(|| menu_session::Bookmark::for_submenu(menu, cmd)).flatten()
            });
            drop(modern);
            let _ = PostMessageW(Some(main), WM_NULL, WPARAM(0), LPARAM(0));
            let _ = DestroyMenu(menu);
            if bookmark.is_none() {
                drop(guard.take());
                with_app(|a| {
                    a.hide_tip();
                    a.after_menu();
                });
            }
            run_command(cmd, &entries.borrow());
            return bookmark;
        }
        None
    }
}

/// "Reset measurements": asks first, then deletes the device's history.
pub(super) const SHORT_ROOM_TEXT: &str = n_(
    "The widget is hidden on that taskbar until there is room again. You can also move it: right-click it → Widget position."
);
pub(super) const MIRROR_ON_TEXT: &str = n_("Mirror other widgets is on.\n\nThe widgets on all your taskbars now look and behave the same: moving the widget, changing its position or height, or dragging a device to another place on one taskbar changes every taskbar alike. Each widget is still drawn for its own monitor (its own scaling and resolution).");
pub(super) const MIRROR_OFF_TEXT: &str = n_("Mirror other widgets is off.\n\nEach taskbar's widget is now on its own: right-click the widget on a monitor to change its position and height there, and drag its devices into an order of its own. What you set on one taskbar no longer changes the others. Each widget starts where it is now.");

pub(super) const BATTERY_ONLY_QUESTION: &str = n_(
    "Use Battery only for {name}?\n\nIts battery history and statistics are deleted, and from now on nothing is recorded or worked out for it: only its level is shown. This cannot be undone."
);

/// Stage explicit edits until the complete history is available and the writer has saved them.
pub(super) fn commit_history_edit(
    history: &mut batteryhub::history::History,
    writer: &mut batteryhub::history::HistoryWriter,
    path: &std::path::Path,
    edit: impl FnOnce(&mut batteryhub::history::History),
) -> std::io::Result<()> {
    history.recover(path)?;
    let mut updated = history.clone();
    edit(&mut updated);
    writer.save_now(&mut updated, path)?;
    *history = updated;
    Ok(())
}

pub(super) fn menu_history_edit(edit: impl FnOnce(&mut App) -> std::io::Result<()>) -> bool {
    let Some((main, result)) = with_app(|a| (a.main, edit(a))) else { return false };
    if let Err(error) = result {
        batteryhub::dashboard::show_history_error(main, &error);
        return false;
    }
    true
}

pub(super) fn edit_device_profile(owner: HWND, profile: settings::DeviceProfile, action: settings::ProfileAction) {
    use settings::ProfileAction;
    let action = match action {
        ProfileAction::ChooseColor => {
            let current = profile.current(SETTINGS_KEY).custom_rgb();
            let Some((r, g, b)) = (unsafe { choose_color(owner, current) }) else { return };
            ProfileAction::SetColor(settings::IconColor::Rgb(r, g, b))
        }
        ProfileAction::BatteryAlerts => {
            let prefs = profile.current(SETTINGS_KEY).notifications();
            batteryhub::alerts_dialog::edit_notifications(owner, &profile.label(), prefs, &|prefs| {
                profile.set_notifications(SETTINGS_KEY, prefs)
            });
            return;
        }
        action => action,
    };
    if !profile.edit(SETTINGS_KEY, action) {
        show_profile_write_error(owner);
    }
}

pub(super) fn show_profile_write_error(owner: HWND) {
    let error = std::io::Error::from_raw_os_error(windows::Win32::Foundation::ERROR_CANTWRITE.0 as i32);
    unsafe {
        MessageBoxW(
            Some(owner),
            &windows::core::HSTRING::from(error.to_string()),
            &windows::core::HSTRING::from(tr(settings::NEW_DEVICE_PROFILES)),
            MB_OK | MB_ICONERROR,
        )
    };
}
pub(super) fn confirm_reset(main: HWND, d: &DeviceStatus) {
    let text = batteryhub::dashboard::reset_question(&d.name);
    let answer = unsafe {
        MessageBoxW(
            Some(main),
            &windows::core::HSTRING::from(text),
            &windows::core::HSTRING::from(tr("Reset measurements")),
            MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2 | MB_SETFOREGROUND,
        )
    };
    if answer == IDYES {
        menu_history_edit(|a| a.reset_history(&d.key));
    }
}

/// An item of a device's submenu was chosen.
/// Drops a device's custom icon and redraws every widget (#476). Also used when the dashboard's
/// "Use the built-in icon" button asks for it over WM_COPYDATA.
pub(super) fn reset_icon(key: &str) {
    if let Some(old) = settings::icon_file(SETTINGS_KEY, key) {
        batteryhub::custom_icon::forget(&old);
    }
    settings::clear_icon_file(SETTINGS_KEY, key);
    with_app(|a| {
        a.card_cache.clear();
        a.paint();
    });
}

pub(super) fn device_action(
    d: &DeviceStatus,
    action: settings::DeviceAction,
    devices: &[DeviceStatus],
    defaults: Option<settings::NewDeviceDefaults>,
) {
    use settings::DeviceAction;
    let reported = with_app(|a| a.devices.get(&d.key).map(|t| t.reported.clone())).flatten().unwrap_or_else(|| d.name.clone());
    match action {
        DeviceAction::Dashboard(tab) => {
            // The dashboard reads the history file: write the latest readings first.
            with_app(|a| a.save_history_now());
            batteryhub::dashboard::open(d, &reported, tab);
        }
        DeviceAction::SpeedTest => open_url(SPEED_TEST_URL),
        DeviceAction::Rename => batteryhub::rename::open(d, &reported),
        DeviceAction::ResetName => {
            settings::set_name(SETTINGS_KEY, &d.key, None);
            with_app(|a| a.reload_names());
        }
        DeviceAction::ToggleShown => {
            with_app(|a| {
                a.hide_tip();
                let strip = a.menu_on;
                let hide = !a.look_for_bar(a.bar_of(strip)).hidden.contains(&d.key);
                a.set_look(strip, Some(&d.key), |l| {
                    if hide {
                        l.hidden.insert(d.key.clone());
                    } else {
                        l.hidden.remove(&d.key);
                    }
                });
            });
        }
        DeviceAction::ToggleKeep => {
            with_app(|a| {
                let keep = !a.kept.contains(&d.key);
                settings::set_kept(SETTINGS_KEY, &d.key, keep);
                a.kept = settings::kept(SETTINGS_KEY);
                if !keep {
                    // Read again: one that is not there leaves the strip.
                    a.manual_refresh(true);
                }
            });
        }
        DeviceAction::CardOpen(mode) => {
            settings::set_card_open(SETTINGS_KEY, &d.key, mode);
            with_app(|a| a.hide_tip());
        }
        DeviceAction::SaveProfile(profile) => {
            if let (Some(owner), Some(defaults)) = (with_app(|a| a.main), defaults)
                && !defaults.save(SETTINGS_KEY, profile)
            {
                show_profile_write_error(owner);
            }
        }
        DeviceAction::CardDismiss(mode) => {
            settings::set_card_dismiss(SETTINGS_KEY, &d.key, mode);
            dbg_log(&format!("menu: {} card_dismiss={mode:?}", d.key));
            with_app(|a| a.hide_tip());
        }
        DeviceAction::ToggleCardChart => {
            settings::set_card_chart(SETTINGS_KEY, &d.key, !settings::card_chart(SETTINGS_KEY, &d.key));
            with_app(|a| a.card_cache.clear());
        }
        DeviceAction::ToggleCardTime => {
            settings::set_card_time(SETTINGS_KEY, &d.key, !settings::card_time(SETTINGS_KEY, &d.key));
            with_app(|a| a.card_cache.clear());
        }
        DeviceAction::ToggleBatteryOnly => {
            let on = !settings::battery_only(SETTINGS_KEY, &d.key);
            // Turning it on deletes what was measured: asked first.
            if on {
                let Some(main) = with_app(|a| a.main) else { return };
                let answer = unsafe {
                    MessageBoxW(
                        Some(main),
                        &windows::core::HSTRING::from(trf(BATTERY_ONLY_QUESTION, &[("name", &d.name)])),
                        &windows::core::HSTRING::from(tr("Battery only")),
                        MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2 | MB_SETFOREGROUND,
                    )
                };
                if answer != IDYES || !menu_history_edit(|a| a.reset_history(&d.key)) {
                    return;
                }
            }
            settings::set_battery_only(SETTINGS_KEY, &d.key, on);
            with_app(|a| a.card_cache.clear());
        }
        DeviceAction::ToggleGlow => {
            settings::set_glow(SETTINGS_KEY, &d.key, !settings::glow(SETTINGS_KEY, &d.key));
            with_app(|a| a.paint());
        }
        DeviceAction::ToggleRiseCharging => {
            settings::set_rise_charging(SETTINGS_KEY, &d.key, !settings::rise_charging(SETTINGS_KEY, &d.key));
            with_app(|a| {
                a.rising.remove(&d.key);
                a.card_cache.clear();
            });
        }
        DeviceAction::BatteryAlerts => {
            let Some(main) = with_app(|a| a.main) else { return };
            let saved = batteryhub::alerts_dialog::show(main, d, SETTINGS_KEY, &|pattern| {
                with_app(|a| {
                    let product = d.vibration_product().ok_or(PlaybackError::Unmatched)?;
                    let live = a.devices.get(&d.key).is_some_and(|t| t.status.connected && !t.status.asleep && t.status.vibration_product() == Some(product));
                    if !live || a.alerts_suspended {
                        return Err(PlaybackError::Unmatched);
                    }
                    a.vibrations.start(&d.key, product, pattern, true)
                })
                .unwrap_or(Err(PlaybackError::Device))
            });
            with_app(|a| {
                a.vibrations.cancel_key(&d.key, true);
                if saved {
                    a.vibrations.cancel_key(&d.key, false);
                    a.pending_change |= a.polling;
                    a.start_poll();
                }
            });
        }
        DeviceAction::IconColor(c) => {
            settings::set_icon_color(SETTINGS_KEY, &d.key, c);
            with_app(|a| {
                a.card_cache.clear();
                a.paint();
            });
        }
        DeviceAction::CustomColor => {
            let Some(main) = with_app(|a| a.main) else { return };
            let current = settings::icon_rgb(settings::icon_color(SETTINGS_KEY, &d.key), d.vid);
            if let Some((r, g, b)) = unsafe { choose_color(main, current) } {
                settings::set_icon_color(SETTINGS_KEY, &d.key, settings::IconColor::Rgb(r, g, b));
                with_app(|a| {
                    a.card_cache.clear();
                    a.paint();
                });
            }
        }
        DeviceAction::Buds(style) => {
            settings::set_buds_style(SETTINGS_KEY, &d.key, style);
            with_app(|a| a.paint());
        }
        DeviceAction::ToggleRedIcon => {
            settings::set_red_icon(SETTINGS_KEY, &d.key, !settings::red_icon(SETTINGS_KEY, &d.key));
            with_app(|a| {
                a.card_cache.clear();
                a.paint();
            });
        }
        DeviceAction::Threshold(level) => {
            settings::set_threshold(SETTINGS_KEY, &d.key, level);
            with_app(|a| {
                a.card_cache.clear();
                a.paint();
            });
        }
        DeviceAction::Move(on) => {
            let Some(i) = devices.iter().position(|x| x.key == d.key) else { return };
            let j = if on { i + 1 } else { i.wrapping_sub(1) };
            if let Some(other) = devices.get(j) {
                with_app(|a| a.swap_devices(&d.key, &other.key));
            }
        }
        DeviceAction::Unmerge => separate_device(&d.key),
        DeviceAction::ToggleSameNamePrompt => {
            settings::set_same_name_prompt(SETTINGS_KEY, !settings::same_name_prompt(SETTINGS_KEY));
            with_app(|a| a.paint());
        }
        DeviceAction::CustomIcon => {
            let Some(main) = with_app(|a| a.main) else { return };
            let Some(path) = (unsafe { choose_icon(main) }) else { return };
            batteryhub::custom_icon::forget(&path); // the file may have changed since it failed
            if batteryhub::custom_icon::load(&path, 64).is_none() {
                message(main, &tr("The file could not be read as an image."), MB_ICONWARNING);
                return;
            }
            if let Some(old) = settings::icon_file(SETTINGS_KEY, &d.key) {
                batteryhub::custom_icon::forget(&old);
            }
            settings::set_icon_file(SETTINGS_KEY, &d.key, &path);
            with_app(|a| {
                a.card_cache.clear();
                a.paint();
            });
        }
        DeviceAction::ResetIcon => reset_icon(&d.key),
        DeviceAction::ResetHistory => {
            if let Some(main) = with_app(|a| a.main) {
                confirm_reset(main, d);
            }
        }
    }
}

/// Joins two connections of one physical device into one logical device (#644). The second one
/// keeps its key, history and settings; the first one's readings and settings are moved under it.
pub(super) fn join_devices(from: &DeviceStatus, to: &DeviceStatus) {
    let Some(main) = with_app(|a| a.main) else { return };
    let mut question = trf(
        "Join \"{a}\" and \"{b}\" as one device?\n\nTheir battery history and settings are combined under \"{b}\". Both connections then show one device. They can be separated again from the device menu, which brings back their battery history from before the join.",
        &[("a", &from.name), ("b", &to.name)],
    );
    // A mouse joined into a keyboard by mistake was easy to do (#818).
    if from.kind != to.kind && ![from.kind, to.kind].contains(&DeviceKind::Other) {
        question = format!("{}\n\n{question}", tr("These are different kinds of device. Join them only if they are two connections of one device."));
    }
    let answer = unsafe {
        MessageBoxW(
            Some(main),
            &windows::core::HSTRING::from(question),
            &windows::core::HSTRING::from(tr("Join with another connection")),
            MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2 | MB_SETFOREGROUND,
        )
    };
    if answer == IDYES {
        if perform_join(from, to) && !to.connected {
            // Read again: the live connection now shows under the one that is off.
            with_app(|a| a.manual_refresh(true));
        }
    }
}

/// The one-time offer found by a poll. It is marked as made before the question, so a "No", a
/// closed dialog or a crash afterwards cannot bring it back. `join_devices` then asks the same
/// question a user gets from the menu, without a second confirmation.
pub(super) fn on_same_name_prompt() {
    let Some((a, b)) = with_app(|app| app.duplicate_prompt.take()).flatten() else {
        return;
    };
    settings::mark_duplicate_prompt_asked(SETTINGS_KEY, &a, &b);
    let Some(list) = with_app(|app| app.dashboard_devices()) else { return };
    let find = |key: &str| list.iter().find(|d| d.0.key == key).map(|d| d.0.clone());
    if let (Some(x), Some(y)) = (find(&a), find(&b)) {
        // The live connection is joined into the one that is off, whichever key sorts first.
        let (from, to) = if y.connected && !x.connected { (y, x) } else { (x, y) };
        join_devices(&from, &to);
    }
}

pub(super) fn perform_join(from: &DeviceStatus, to: &DeviceStatus) -> bool {
    let first_join = !settings::merged_targets(SETTINGS_KEY).values().any(|t| *t == to.key);
    if !menu_history_edit(|a| a.edit_history(|h| {
        // Both as they were, for a separation; the kept one from before its first join only.
        if first_join {
            h.keep_before_join(&to.key);
        }
        h.keep_before_join(&from.key);
        h.merge_series(&from.key, &to.key, batteryhub::history::gap_limit(refresh_minutes()));
    })) {
        return false;
    }
    settings::move_device_settings(SETTINGS_KEY, &from.key, &to.key);
    settings::set_merged(SETTINGS_KEY, &from.key, &to.key);
    settings::clear_separated(SETTINGS_KEY, &from.key);
    settings::clear_separated(SETTINGS_KEY, &to.key);
    reload_after_merge();
    true
}

/// Undoes a join (#644). The menu entry is on the kept device, so clear every connection joined into
/// it. Both connections get an invisible "already separated" mark, their settings come back, and so do
/// their measurements from before the join; those taken since are dropped (a chart spanning the
/// joined and separated readings is nonsense).
pub(super) fn separate_device(key: &str) {
    let map = settings::merged_targets(SETTINGS_KEY);
    let mut keys = settings::merged_members(&map, key);
    if keys.is_empty() {
        return; // the hidden mark already stopped a repeated separation
    }
    if !keys.iter().any(|k| k == key) {
        keys.push(key.to_string());
    }
    if !menu_history_edit(|a| a.edit_history(|h| {
        for key in &keys {
            h.back_to_before_join(key);
        }
    })) {
        return;
    }
    for member in &keys {
        settings::clear_merged(SETTINGS_KEY, member);
        if let Some(target) = map.get(member) {
            settings::restore_device_settings(SETTINGS_KEY, member, target);
        }
    }
    settings::mark_separated(SETTINGS_KEY, &keys);
    reload_after_merge();
    // The joined connection was removed from the strip while merged. Read again right away so both
    // devices appear at once instead of waiting for the next interval.
    with_app(|a| a.manual_refresh(true));
}

pub(super) fn reload_after_merge() {
    with_app(|a| {
        // Joining and separating change what is saved about a connection: write it again.
        a.known_saved.clear();
        a.merged = settings::merged_targets(SETTINGS_KEY);
        a.names = settings::names(SETTINGS_KEY);
        a.hidden = settings::hidden(SETTINGS_KEY);
        a.saved_order = settings::order(SETTINGS_KEY);
        a.card_cache.clear();
        a.paint();
        a.send_to_dashboards();
    });
}

/// Only for synchronous, same-thread owner-draw callbacks delivered by Win32.
///
/// # Safety
/// After the context checks, the caller relies on Win32 to supply an initialized structure
/// of the corresponding message type for the duration of the callback.
pub(super) unsafe fn handle_menu_message(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> bool {
    use windows::Win32::UI::Controls::{DRAWITEMSTRUCT, MEASUREITEMSTRUCT, ODT_MENU};
    if wp.0 != 0 || lp.0 == 0 || !ui::owns_modern_menu(hwnd) || unsafe { InSendMessageEx(None) } != ISMEX_NOSEND {
        return false;
    }
    match msg {
        WM_MEASUREITEM => {
            let ptr = lp.0 as *mut MEASUREITEMSTRUCT;
            if !ptr.is_aligned() {
                return false;
            }
            let data = unsafe { &mut *ptr };
            if data.CtlType != ODT_MENU {
                return false;
            }
            if let Some((width, height)) = ui::measure_menu_item(hwnd, data.itemData) {
                data.itemWidth = width;
                data.itemHeight = height;
                return true;
            }
            false
        }
        WM_DRAWITEM => {
            let ptr = lp.0 as *const DRAWITEMSTRUCT;
            if !ptr.is_aligned() {
                return false;
            }
            let item = unsafe { &*ptr };
            let opacity = menu_session::check_opacity(hwnd, HMENU(item.hwndItem.0), item.itemID);
            ui::draw_menu_item(hwnd, item, opacity)
        }
        _ => false,
    }
}
