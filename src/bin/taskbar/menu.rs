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

        let (main, devices) = with_app(|a| {
            a.hide_tip();
            a.menu_on = from.filter(|h| a.view(*h).is_some()).unwrap_or(a.strip);
            (a.main, active_menu_devices(a))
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
        let populate = Rc::new(move |menu: HMENU, icons: &mut ui::MenuIcons| {
            let devices = menu_devices.as_slice();
            let (hidden, vertical, units) = with_app(|a| {
                let target = active_target(a);
                let hidden = a.look_for_bar(a.bar_of(target)).hidden;
                (hidden, a.vertical, a.temperature_unit)
            })
            .unwrap_or_default();
            ui::MenuIcons::check_or_icon(menu);
            // Quick top-level entries: Dashboard and the dedicated Settings window.
            let has_any = devices.iter().any(|d| !d.is_system()) || with_app(|a| !a.dashboard_devices().is_empty()).unwrap_or(false);
            let _ = AppendMenuW(menu, MF_STRING | if has_any { MF_ENABLED } else { MF_GRAYED }, ID_DASHBOARD, &windows::core::HSTRING::from(tr("Dashboard...")));
            icons.set(menu, ID_DASHBOARD as u32, false, ui::glyph::DASHBOARD);
            let _ = AppendMenuW(menu, MF_STRING, ID_SETTINGS, &windows::core::HSTRING::from(tr("Settings...")));
            icons.set(menu, ID_SETTINGS as u32, false, ui::glyph::SETTINGS);
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, windows::core::PCWSTR::null());
            // One compact 1-level submenu per device (full options live in the Settings window).
            settings::append_device_menus_compact(menu, devices, &hidden, vertical, units, icons);
            if !devices.is_empty() {
                let _ = AppendMenuW(menu, MF_SEPARATOR, 0, windows::core::PCWSTR::null());
            }
            let _ = AppendMenuW(menu, MF_STRING, ID_REFRESH_DEVICES, &windows::core::HSTRING::from(tr("Refresh devices")));
            icons.set(menu, ID_REFRESH_DEVICES as u32, false, ui::glyph::SYNC);
            let _ = AppendMenuW(menu, MF_STRING, ID_REFRESH_LEVELS, &windows::core::HSTRING::from(tr("Refresh battery levels")));
            icons.set(menu, ID_REFRESH_LEVELS as u32, false, ui::glyph::REFRESH);
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, windows::core::PCWSTR::null());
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
            build_menu_entries(devices)
        });
        let command_devices = Rc::clone(&devices);
        let command_off = Rc::clone(&off);
        let run_command = Rc::new(move |cmd, entries: &MenuEntries| {
            execute_menu_command(main, cmd, command_devices.as_slice(), command_off.as_slice(), entries);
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

fn active_target(a: &App) -> HWND {
    if a.view(a.menu_on).is_some() { a.menu_on } else { a.strip }
}

fn active_menu_devices(a: &App) -> Vec<DeviceStatus> {
    let target = active_target(a);
    let bar = a.bar_of(target);
    let look = a.look_for_bar(bar);
    let mut devices = a.connected();
    if look.sources.any() {
        let order = a.sensor_layout(bar).order;
        let mut sensors: Vec<DeviceStatus> = a.sensors.iter().map(|s| &s.status).filter(|s| look.sensor_enabled(s)).cloned().collect();
        sensors.sort_by_key(|s| order.iter().position(|k| *k == s.key).unwrap_or(usize::MAX));
        devices.extend(sensors);
    }
    devices
}

fn build_menu_entries(devices: &[DeviceStatus]) -> MenuEntries {
    let (target, look, lay, mirroring) = with_app(|a| {
        let target = active_target(a);
        (target, a.look_for_bar(a.bar_of(target)), a.layout_of(target), a.mirroring)
    })
    .unwrap_or_default();
    let others = secondary_taskbars().into_iter().take(ID_MONITOR_GONE - ID_MONITOR_FIRST).map(|b| (monitor_id(b), monitor_label(b))).collect();
    let languages = batteryhub::i18n::available();
    let default_previews = devices
        .iter()
        .map(|d| (!d.is_system()).then(|| settings::NewDeviceDefaults::from_device(SETTINGS_KEY, &d.key)))
        .collect();
    MenuEntries { target, look, mirroring, offset: lay.offset, offset_y: lay.offset_y, others, languages, default_previews }
}

pub(super) unsafe fn execute_menu_command(main: HWND, cmd: usize, devices: &[DeviceStatus], off: &[DeviceStatus], entries: &MenuEntries) {
    unsafe {
        let MenuEntries { target, look, mirroring, offset, offset_y, others, languages, default_previews } = entries;
        let (target, mirroring, offset, offset_y) = (*target, *mirroring, *offset, *offset_y);
        match cmd {
            ID_EXIT => {
                let _ = DestroyWindow(main);
            }
            ID_SETTINGS => {
                batteryhub::settings_window::open(batteryhub::settings_window::Section::Widget, None);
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
    }
}

/// Builds a live `settings_window::Snapshot` from the resident `App` and registry.
pub(super) fn build_settings_snapshot_from(a: &App) -> batteryhub::settings_window::Snapshot {
    use batteryhub::settings_window::Snapshot;
    let mut s = Snapshot::default();
    let target = active_target(a);
    let bar = a.bar_of(target);
    let look = a.look_for_bar(bar);
    let lay = a.layout_of(target);
    s.hide_empty = a.hide_empty;
    s.icons_mode = a.icons_mode;
    s.background = look.background;
    s.grey_card = batteryhub::util::reg_get_dword(SETTINGS_KEY, "GreyCard").unwrap_or(0) != 0;
    s.compact = look.compact;
    s.side = lay.side;
    s.offset = lay.offset;
    s.offset_y = lay.offset_y;
    s.vertical = a.vertical;
    s.centred = taskbar_centred();
    s.choice = a.choice.clone();
    s.primary_monitor_id = monitor_id(a.taskbar);
    s.mirroring = a.mirroring;
    s.lock_order = a.lock_order;
    s.ring = look.ring;
    s.show_bar = look.show_bar;
    s.show_percent = look.percent();
    s.text_size = a.text_size;
    s.text_bold = a.text_bold;
    s.charge_anim = look.charge_anim;
    s.level_colors = look.level_colors;
    s.badges = look.badges;
    s.captions = !a.captions_off;
    s.loads = look.sources.loads;
    s.net = look.sources.net;
    s.cpu_temp = look.sources.cpu_temp;
    s.gpu_temp = look.sources.gpu_temp;
    s.temp_text = !a.temp_text_off;
    s.hot_from = a.hot_from;
    s.temp_unit_f = a.temperature_unit == TemperatureUnit::Fahrenheit;
    s.voice_enabled = a.voice_enabled;
    s.hidden = look.hidden;
    s.renamed = a.names.keys().cloned().collect();
    let active = active_menu_devices(a);
    s.devices = active
        .into_iter()
        .map(|d| {
            let rep = a.devices.get(&d.key).map(|t| t.reported.clone()).unwrap_or_else(|| d.name.clone());
            (d, rep)
        })
        .collect();
    s.off = a
        .dashboard_devices()
        .into_iter()
        .map(|d| d.0)
        .filter(|d| !d.connected && !a.devices.contains_key(&d.key))
        .collect();
    s.cpu_ready = batteryhub::cpuhelper::ready() || batteryhub::cputemp::read().is_some();
    s.cpu_installed = batteryhub::cpuhelper::installed();
    s.refresh_minutes = refresh_minutes();
    s.keep_hours = keep_level_hours();
    s.on_change = refresh_on_change();
    s.pause_in_games = pause_in_games();
    s.mouse_dpi = batteryhub::drivers::razer::dpi_shown();
    s.ps_bt = ps_bluetooth();
    let data_dir = voice_data_dir();
    s.has_custom_sound = alerts::custom_sound_path(&data_dir).is_file();
    s.sound_name = batteryhub::util::reg_get_string(SETTINGS_KEY, "LowBatterySoundName").unwrap_or_default();
    s.same_name_prompt = settings::same_name_prompt(SETTINGS_KEY);
    s.lang = language_choice();
    s.autostart = ui::autostart_enabled(autostart_name());
    s.auto_update = auto_update();
    s.silent_update = silent_install();
    s.update_busy = UPDATE_BUSY.load(std::sync::atomic::Ordering::Relaxed);
    s.monitors = secondary_taskbars()
        .into_iter()
        .take(ID_MONITOR_GONE - ID_MONITOR_FIRST)
        .map(|b| (monitor_id(b), monitor_label(b)))
        .collect();
    s.releases = recent_releases();
    s
}

/// Pushes the latest snapshot to an open Settings window (no-op when closed).
pub(super) fn send_settings_snapshot_from(a: &App) {
    let open = unsafe { FindWindowW(batteryhub::settings_window::CLASS, None).is_ok_and(|h| !h.0.is_null()) };
    if open {
        batteryhub::settings_window::send_snapshot(&build_settings_snapshot_from(a));
    }
}

/// Pushes the latest snapshot to an open Settings window (no-op when closed).
pub(super) fn send_settings_snapshot() {
    let open = unsafe { FindWindowW(batteryhub::settings_window::CLASS, None).is_ok_and(|h| !h.0.is_null()) };
    if open {
        if let Some(snap) = with_app(|a| build_settings_snapshot_from(a)) {
            batteryhub::settings_window::send_snapshot(&snap);
        }
    }
}

/// Executes a command sent over `WM_COPYDATA` (`COPY_CMD`) from `--settings` and pushes back an
/// updated snapshot so the Settings window stays synchronized with the resident `App`.
pub(super) unsafe fn handle_settings_command(main: HWND, cmd: &str) {
    let (devices, off) = with_app(|a| {
        let devices = active_menu_devices(a);
        let off = a
            .dashboard_devices()
            .into_iter()
            .map(|d| d.0)
            .filter(|d| !d.connected && !a.devices.contains_key(&d.key))
            .collect::<Vec<_>>();
        (devices, off)
    })
    .unwrap_or_default();
    let entries = build_menu_entries(&devices);
    let run_id = |id: usize| unsafe { execute_menu_command(main, id, &devices, &off, &entries) };

    if let Some(rest) = cmd.strip_prefix("dev:") {
        let mut parts = rest.splitn(2, ':');
        if let (Some(idx_s), Some(act)) = (parts.next(), parts.next())
            && let Ok(idx) = idx_s.parse::<usize>()
            && let Some(d) = devices.get(idx)
        {
            use settings::{BudsStyle, CardDismiss, CardOpen, DeviceAction, DeviceProfile, IconColor};
            let defaults = entries.default_previews.get(idx).copied().flatten();
            let exec = |a: DeviceAction| device_action(d, a, &devices, defaults);
            match act {
                "dashboard" => exec(DeviceAction::Dashboard(0)),
                "speed_test" => exec(DeviceAction::SpeedTest),
                "rename" => exec(DeviceAction::Rename),
                "reset_name" => exec(DeviceAction::ResetName),
                "custom_icon" => exec(DeviceAction::CustomIcon),
                "reset_icon" => exec(DeviceAction::ResetIcon),
                "toggle_show" => exec(DeviceAction::ToggleShown),
                "toggle_keep" => exec(DeviceAction::ToggleKeep),
                "toggle_battery_only" => exec(DeviceAction::ToggleBatteryOnly),
                "toggle_rise_charging" => exec(DeviceAction::ToggleRiseCharging),
                "move_back" => exec(DeviceAction::Move(false)),
                "move_on" => exec(DeviceAction::Move(true)),
                "toggle_card_chart" => exec(DeviceAction::ToggleCardChart),
                "toggle_card_time" => exec(DeviceAction::ToggleCardTime),
                "toggle_glow" => exec(DeviceAction::ToggleGlow),
                "toggle_red_icon" => exec(DeviceAction::ToggleRedIcon),
                "alerts" => exec(DeviceAction::BatteryAlerts),
                "unmerge" => exec(DeviceAction::Unmerge),
                "reset_history" => exec(DeviceAction::ResetHistory),
                "toggle_sensor_follow" => {
                    if settings::sensor_has_overrides(SETTINGS_KEY, &d.key) {
                        if settings::reset_sensor_to_defaults(SETTINGS_KEY, &d.key) {
                            with_app(|a| {
                                a.hide_tip();
                                a.card_cache.clear();
                                a.paint();
                            });
                        }
                    } else {
                        settings::customize_sensor_from_defaults(SETTINGS_KEY, &d.key);
                    }
                }
                "card_dismiss:away" => exec(DeviceAction::CardDismiss(CardDismiss::Away)),
                "card_dismiss:click" => exec(DeviceAction::CardDismiss(CardDismiss::OutsideClick)),
                "color:taskbar" => exec(DeviceAction::IconColor(IconColor::Taskbar)),
                "color:brand" => exec(DeviceAction::IconColor(IconColor::Brand)),
                "color:custom" => exec(DeviceAction::CustomColor),
                s if s.starts_with("color:preset:") => {
                    if let Some(i) = s.strip_prefix("color:preset:").and_then(|v| v.parse::<usize>().ok())
                        && let Some((_, (r, g, b))) = settings::PRESETS.get(i)
                    {
                        exec(DeviceAction::IconColor(IconColor::Rgb(*r, *g, *b)));
                    }
                }
                s if s.starts_with("buds:") => {
                    if let Some(i) = s.strip_prefix("buds:").and_then(|v| v.parse::<usize>().ok())
                        && let Some((st, _)) = BudsStyle::ALL.get(i)
                    {
                        exec(DeviceAction::Buds(*st));
                    }
                }
                s if s.starts_with("card_open:") => {
                    if let Some(mode) = s.strip_prefix("card_open:").and_then(|v| v.parse::<u32>().ok()).and_then(CardOpen::from_value) {
                        exec(DeviceAction::CardOpen(mode));
                    }
                }
                s if s.starts_with("threshold:") => {
                    if let Some(level) = s.strip_prefix("threshold:").and_then(|v| v.parse::<i32>().ok()) {
                        exec(DeviceAction::Threshold(level));
                    }
                }
                s if s.starts_with("join:") => {
                    if let Some(t_idx) = s.strip_prefix("join:").and_then(|v| v.parse::<usize>().ok())
                        && let Some(b) = devices.iter().chain(off.iter()).nth(t_idx)
                    {
                        let merged = settings::merged_targets(SETTINGS_KEY);
                        if !settings::is_merged(&merged, &d.key) && !settings::is_merged(&merged, &b.key) {
                            join_devices(d, b);
                        }
                    }
                }
                s if s.starts_with("save_profile:") => {
                    if let Some(i) = s.strip_prefix("save_profile:").and_then(|v| v.parse::<usize>().ok())
                        && let Some(&p) = DeviceProfile::ALL.get(i)
                    {
                        exec(DeviceAction::SaveProfile(p));
                    }
                }
                _ => {}
            }
        }
        send_settings_snapshot();
        return;
    }

    if let Some(act) = cmd.strip_prefix("sens_def:") {
        use settings::{CardDismiss, CardOpen, IconColor};
        let mut def = settings::sensor_defaults(SETTINGS_KEY);
        let mut changed = false;
        let mut repaint = false;
        match act {
            "toggle_glow" => {
                def.glow = !def.glow;
                changed = true;
                repaint = true;
            }
            "card_dismiss:away" => {
                def.dismiss = CardDismiss::Away;
                changed = true;
            }
            "card_dismiss:click" => {
                def.dismiss = CardDismiss::OutsideClick;
                changed = true;
            }
            "color:taskbar" => {
                def.color = IconColor::Taskbar;
                changed = true;
                repaint = true;
            }
            "color:custom" => {
                if let Some((r, g, b)) = unsafe { choose_color(main, def.custom_rgb()) } {
                    def.color = IconColor::Rgb(r, g, b);
                    changed = true;
                    repaint = true;
                }
            }
            s if s.starts_with("color:preset:") => {
                if let Some(i) = s.strip_prefix("color:preset:").and_then(|v| v.parse::<usize>().ok())
                    && let Some((_, (r, g, b))) = settings::PRESETS.get(i)
                {
                    def.color = IconColor::Rgb(*r, *g, *b);
                    changed = true;
                    repaint = true;
                }
            }
            s if s.starts_with("card_open:") => {
                if let Some(mode) = s.strip_prefix("card_open:").and_then(|v| v.parse::<u32>().ok()).and_then(CardOpen::from_value) {
                    def.open = mode;
                    changed = true;
                }
            }
            _ => {}
        }
        if changed {
            settings::set_sensor_defaults(SETTINGS_KEY, def);
            with_app(|a| {
                a.hide_tip();
                if repaint {
                    a.card_cache.clear();
                    a.paint();
                }
            });
        }
        send_settings_snapshot();
        return;
    }

    if let Some(rest) = cmd.strip_prefix("profile:") {
        let mut parts = rest.splitn(2, ':');
        if let (Some(idx_s), Some(act)) = (parts.next(), parts.next())
            && let Ok(idx) = idx_s.parse::<usize>()
            && let Some(&profile) = settings::DeviceProfile::ALL.get(idx)
        {
            use settings::{CardOpen, IconColor, ProfileAction};
            let exec = |a: ProfileAction| edit_device_profile(main, profile, a);
            match act {
                "follow" => {
                    if profile != settings::DeviceProfile::Default && profile.stored(SETTINGS_KEY).is_none() {
                        if !profile.current(SETTINGS_KEY).save(SETTINGS_KEY, profile) {
                            show_profile_write_error(main);
                        }
                    } else {
                        exec(ProfileAction::FollowDefault);
                    }
                }
                "toggle_chart" => exec(ProfileAction::ToggleChart),
                "toggle_time" => exec(ProfileAction::ToggleTime),
                "toggle_glow" => exec(ProfileAction::ToggleGlow),
                "toggle_red" => exec(ProfileAction::ToggleRedIcon),
                "alerts" => exec(ProfileAction::BatteryAlerts),
                "color:taskbar" => exec(ProfileAction::SetColor(IconColor::Taskbar)),
                "color:brand" => exec(ProfileAction::SetColor(IconColor::Brand)),
                "color:custom" => exec(ProfileAction::ChooseColor),
                s if s.starts_with("color:preset:") => {
                    if let Some(i) = s.strip_prefix("color:preset:").and_then(|v| v.parse::<usize>().ok())
                        && let Some((_, (r, g, b))) = settings::PRESETS.get(i)
                    {
                        exec(ProfileAction::SetColor(IconColor::Rgb(*r, *g, *b)));
                    }
                }
                s if s.starts_with("card_open:") => {
                    if let Some(mode) = s.strip_prefix("card_open:").and_then(|v| v.parse::<u32>().ok()).and_then(CardOpen::from_value) {
                        exec(ProfileAction::Display(mode));
                    }
                }
                s if s.starts_with("threshold:") => {
                    if let Some(level) = s.strip_prefix("threshold:").and_then(|v| v.parse::<i32>().ok()) {
                        exec(ProfileAction::WarningThreshold(level));
                    }
                }
                _ => {}
            }
        }
        send_settings_snapshot();
        return;
    }

    match cmd {
        "toggle:show_empty" => run_id(ID_SHOW_EMPTY),
        "toggle:icons_mode" => run_id(ID_ICONS_MODE),
        "toggle:background" => run_id(ID_BACKGROUND),
        "toggle:grey_card" => run_id(ID_GREY_CARD),
        "toggle:compact" => run_id(ID_COMPACT),
        "toggle:mirroring" => run_id(ID_MIRRORING),
        "toggle:lock_order" => run_id(ID_LOCK_ORDER),
        "toggle:ring" => run_id(ID_RING),
        "toggle:show_bar" => run_id(ID_SHOW_BAR),
        "toggle:show_percent" => run_id(ID_SHOW_PERCENT),
        "toggle:text_bold" => run_id(ID_TEXT_BOLD),
        "toggle:charge_anim" => run_id(ID_CHARGE_ANIM),
        "toggle:level_colors" => run_id(ID_LEVEL_COLORS),
        "toggle:badges" => run_id(ID_CONNECTION_ICONS),
        "toggle:captions" => run_id(ID_CAPTIONS),
        "toggle:loads" => run_id(ID_SYSTEM_STATS),
        "toggle:net" => run_id(ID_NETWORK_SPEED),
        "toggle:cpu_temp" => run_id(ID_CPU_TEMPERATURE),
        "toggle:gpu_temp" => run_id(ID_GPU_TEMPERATURE),
        "toggle:temp_text" => run_id(ID_TEMPERATURE_TEXT),
        "toggle:on_change" => run_id(ID_ON_CHANGE),
        "toggle:pause_in_games" => run_id(ID_PAUSE_IN_GAMES),
        "toggle:mouse_dpi" => run_id(ID_MOUSE_DPI),
        "toggle:ps_bt" => run_id(ID_PS_BLUETOOTH),
        "toggle:same_name_prompt" => {
            settings::set_same_name_prompt(SETTINGS_KEY, !settings::same_name_prompt(SETTINGS_KEY));
        }
        "toggle:sound" => run_id(ID_SOUND_TOGGLE),
        "toggle:autostart" => run_id(ID_AUTOSTART),
        "toggle:auto_update" => run_id(ID_AUTO_UPDATE),
        "toggle:silent_update" => run_id(ID_SILENT_UPDATE),
        "action:offset_left" => run_id(ID_POSITION_LEFT),
        "action:offset_right" => run_id(ID_POSITION_RIGHT),
        "action:begin_move" => run_id(ID_POSITION_MOVE),
        "action:height_up" => run_id(ID_HEIGHT_UP),
        "action:height_down" => run_id(ID_HEIGHT_DOWN),
        "action:cpu_admin" => run_id(ID_CPU_ADMIN),
        "action:cpu_remove" => run_id(ID_CPU_REMOVE),
        "action:sound_import" => run_id(ID_SOUND_IMPORT),
        "action:sound_test" => run_id(ID_SOUND_TEST),
        "action:sound_reset" => run_id(ID_SOUND_RESET),
        "action:lang_new" => run_id(ID_LANG_NEW),
        "action:lang_folder" => run_id(ID_LANG_FOLDER),
        "action:check_updates" => run_id(ID_CHECK_UPDATES),
        "action:versions" => run_id(ID_VERSIONS),
        "action:help_github" => run_id(ID_HELP_GITHUB),
        "action:help_discord" => run_id(ID_HELP_DISCORD),
        "action:help_free" => run_id(ID_HELP_FREE),
        "set:temp_unit:c" => run_id(ID_TEMPERATURE_CELSIUS),
        "set:temp_unit:f" => run_id(ID_TEMPERATURE_FAHRENHEIT),
        s if s.starts_with("set:side:") => {
            if let Some(v) = s.strip_prefix("set:side:").and_then(|v| v.parse::<u32>().ok()) {
                let id = match v {
                    SIDE_LEFT => ID_SIDE_LEFT,
                    SIDE_ICONS => ID_SIDE_ICONS,
                    SIDE_BEFORE => ID_SIDE_BEFORE,
                    _ => ID_SIDE_RIGHT,
                };
                run_id(id);
            }
        }
        s if s.starts_with("set:offset:") => {
            if let Some(px) = s.strip_prefix("set:offset:").and_then(|v| v.parse::<u32>().ok()) {
                with_app(|a| a.change_layout(entries.target, true, |l| l.offset = px.min(POSITION_MAX)));
            }
        }
        s if s.starts_with("set:offset_y:") => {
            if let Some(px) = s.strip_prefix("set:offset_y:").and_then(|v| v.parse::<i32>().ok()) {
                with_app(|a| a.change_layout(entries.target, true, |l| l.offset_y = px.clamp(-HEIGHT_MAX, HEIGHT_MAX)));
            }
        }
        s if s.starts_with("set:monitor:") => {
            let v = s.strip_prefix("set:monitor:").unwrap_or("all").to_string();
            batteryhub::util::reg_set_string(SETTINGS_KEY, "WidgetMonitor", &v);
            with_app(|a| {
                a.choice = v;
                a.sync_mirrors();
            });
        }
        s if s.starts_with("set:text_size:") => {
            if let Some(sz) = s.strip_prefix("set:text_size:").and_then(|v| v.parse::<u32>().ok()) {
                with_app(|a| a.set_text_style(sz, a.text_bold));
            }
        }
        s if s.starts_with("set:hot_from:") => {
            if let Some(t) = s.strip_prefix("set:hot_from:").and_then(|v| v.parse::<i32>().ok()) {
                with_app(|a| {
                    a.hot_from = t;
                    save_dword("HotTemperature", a.hot_from as u32);
                    a.repaint_temperatures();
                });
            }
        }
        s if s.starts_with("set:interval:") => {
            if let Some(m) = s.strip_prefix("set:interval:").and_then(|v| v.parse::<u32>().ok()) {
                save_dword("RefreshMinutes", m);
                unsafe {
                    SetTimer(Some(main), TIMER_POLL, m * 60_000, None);
                }
            }
        }
        s if s.starts_with("set:keep_hours:") => {
            if let Some(h) = s.strip_prefix("set:keep_hours:").and_then(|v| v.parse::<u32>().ok()) {
                save_dword("KeepLastLevelHours", h);
                with_app(|a| a.keep_hours = h);
            }
        }
        s if s.starts_with("set:lang:") => {
            let code = s.strip_prefix("set:lang:").unwrap_or("");
            set_language(code);
        }
        s if s.starts_with("action:help_release:") => {
            if let Some(i) = s.strip_prefix("action:help_release:").and_then(|v| v.parse::<usize>().ok()) {
                run_id(ID_HELP_RELEASE_FIRST + i);
            }
        }
        _ => {}
    }
    send_settings_snapshot();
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
        DeviceAction::OpenSettings => {
            let section = if d.is_system() {
                batteryhub::settings_window::Section::Sensors
            } else {
                batteryhub::settings_window::Section::Devices
            };
            batteryhub::settings_window::open(section, Some(&d.key));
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
