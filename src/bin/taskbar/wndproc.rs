//! Win32 window procedures for the hidden main window and taskbar strips.
use super::*;

thread_local! {
    static SETTINGS_CMDS: RefCell<VecDeque<String>> = const { RefCell::new(VecDeque::new()) };
    static RUNNING_SETTINGS_CMD: Cell<bool> = const { Cell::new(false) };
}

pub(super) extern "system" fn strip_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            // The context menu is owned by the strip with an auto-hiding taskbar (menu_owner).
            WM_MENUSELECT => {
                menu_session::selection_changed(hwnd, wp, lp);
                DefWindowProcW(hwnd, msg, wp, lp)
            }
            WM_INITMENUPOPUP => {
                menu_session::popup_opened(hwnd, wp);
                DefWindowProcW(hwnd, msg, wp, lp)
            }
            menu_session::WM_REFRESH_MENU => {
                menu_session::refresh_pending(hwnd);
                LRESULT(0)
            }
            WM_UNINITMENUPOPUP => {
                menu_session::popup_closed(hwnd, wp);
                DefWindowProcW(hwnd, msg, wp, lp)
            }
            WM_MENUCHAR => menu_session::select_row(hwnd, wp, lp).unwrap_or_else(|| DefWindowProcW(hwnd, msg, wp, lp)),
            WM_MEASUREITEM | WM_DRAWITEM => LRESULT(handle_menu_message(hwnd, msg, wp, lp) as isize),
            WM_MOUSEMOVE => {
                with_app(|a| {
                    if a.moving.is_some() {
                        a.move_step();
                    } else {
                        a.hover(hwnd, (lp.0 & 0xFFFF) as i16 as i32, ((lp.0 >> 16) & 0xFFFF) as i16 as i32);
                    }
                });
                LRESULT(0)
            }
            WM_MOUSELEAVE => {
                // Re-ordering or redrawing the strip can report a leave while the mouse is still
                // on it: then keep the card and track again, otherwise close it.
                let mut pt = POINT::default();
                let mut rc = RECT::default();
                let still_over = GetCursorPos(&mut pt).is_ok() && GetWindowRect(hwnd, &mut rc).is_ok() && PtInRect(&rc, pt).as_bool();
                if still_over {
                    with_app(|a| {
                        a.tracking = false;
                        let mut c = pt;
                        let _ = ScreenToClient(hwnd, &mut c);
                        a.tip_for = None;
                        a.hover(hwnd, c.x, c.y);
                    });
                } else {
                    with_app(|a| a.leave_strip());
                }
                LRESULT(0)
            }
            WM_RBUTTONUP => {
                // Right-click while moving: back to where it was.
                if with_app(|a| a.moving.is_some()).unwrap_or(false) {
                    with_app(|a| a.end_move(false));
                    return LRESULT(0);
                }
                with_app(|a| a.end_drag());
                show_menu(Some(hwnd));
                LRESULT(0)
            }
            WM_LBUTTONDOWN => {
                with_app(|a| {
                    if a.moving.is_some() {
                        a.end_move(true);
                        a.drag_moved = true; // placing the widget is not a click on a device
                    } else {
                        a.start_drag(hwnd, (lp.0 & 0xFFFF) as i16 as i32, ((lp.0 >> 16) & 0xFFFF) as i16 as i32);
                    }
                });
                LRESULT(0)
            }
            WM_LBUTTONUP => {
                let (x, y) = ((lp.0 & 0xFFFF) as i16 as i32, ((lp.0 >> 16) & 0xFFFF) as i16 as i32);
                with_app(|a| {
                    let moved = a.drag_moved;
                    a.end_drag();
                    if !moved {
                        a.click_device(hwnd, x, y);
                    }
                });
                LRESULT(0)
            }
            WM_CAPTURECHANGED => {
                with_app(|a| {
                    a.drag = None;
                    a.drag_moved = true;
                    a.end_move(true);
                });
                LRESULT(0)
            }
            WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}

pub(super) extern "system" fn main_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_CREATE => {
                batteryhub::window_results::open(hwnd);
                LRESULT(0)
            }
            WM_POLL_DONE => {
                let Some(devices) = batteryhub::window_results::take(hwnd, msg, wp) else { return LRESULT(0) };
                with_app(|a| a.on_result(devices));
                LRESULT(0)
            }
            WM_SAME_NAME_PROMPT => {
                on_same_name_prompt();
                LRESULT(0)
            }
            WM_RESQUEEZE => {
                // To rings for lack of room, or back: pops in like the menu's switch.
                with_app(|a| {
                    a.paint();
                    let changed = std::mem::take(&mut *a.resqueezed.borrow_mut());
                    for strip in changed {
                        if IsWindowVisible(strip).as_bool() {
                            a.start_pop(strip, false);
                        }
                    }
                });
                LRESULT(0)
            }
            WM_SYS_DONE => {
                // The system sensors (CPU, GPU, RAM) read again: sysmon.rs's own thread.
                if let Some(sensors) = batteryhub::window_results::take(hwnd, msg, wp) {
                    with_app(|a| a.on_sys_result(sensors));
                }
                LRESULT(0)
            }
            WM_TIMER if wp.0 == TIMER_CARD => {
                with_app(|a| a.card_step());
                LRESULT(0)
            }
            WM_TIMER if wp.0 == TIMER_CARD_AGE => {
                let _ = KillTimer(Some(hwnd), TIMER_CARD_AGE);
                with_app(|a| a.refresh_open_card(false));
                LRESULT(0)
            }
            WM_TIMER => {
                with_app(|a| match wp.0 {
                    TIMER_POLL => {
                        if !a.game_pause(paused_for_game()) {
                            a.start_poll();
                        }
                    }
                    TIMER_DEVCHANGE => {
                        let _ = KillTimer(Some(hwnd), TIMER_DEVCHANGE);
                        a.devchange = true;
                        if !a.game_pause(paused_for_game()) {
                            a.start_poll();
                        }
                    }
                    TIMER_QUICK => {
                        if !a.game_pause(paused_for_game()) {
                            a.start_quick();
                        }
                    }
                    TIMER_VIBRATION => {
                        let _ = KillTimer(Some(hwnd), TIMER_VIBRATION);
                        if a.vibrations.next_deadline().is_some() {
                            a.poll_for_vibration(paused_for_game());
                        }
                    }
                    TIMER_NOTIFY => {
                        a.end_notify();
                        a.show_next_low();
                    }
                    TIMER_AWAY => a.away_step(),
                    TIMER_SLIDE | TIMER_CHARGE | TIMER_BADGE => a.paint(),
                    TIMER_RING_CHARGE => a.paint_levels(),
                    TIMER_MIRROR_IN => a.mirror_in_step(),
                    TIMER_GLIDE => a.glide_step(),
                    TIMER_LEFT_PROBE => {
                        a.left_probes = a.left_probes.saturating_sub(1);
                        if a.left_probes == 0 {
                            let _ = KillTimer(Some(hwnd), TIMER_LEFT_PROBE);
                        }
                        batteryhub::tray_probe::left_refresh_soon();
                        a.place();
                        for i in 0..a.mirrors.len() {
                            a.place_mirror_at(i);
                        }
                        for (bar, strip) in a.sensor_strips.clone() {
                            a.place_widget(bar, strip);
                        }
                    }
                    TIMER_UPDATED => {
                        let _ = KillTimer(Some(hwnd), TIMER_UPDATED);
                        if let Some(old) = a.updated_from.take() {
                            let text = trf(
                                "Update finished.\n\nBatteryHub was updated:  {old}  ->  {new}\n\nYour settings and autostart were kept.",
                                &[("old", &batteryhub::install::label_of(&old)), ("new", &batteryhub::install::version_label())],
                            );
                            batteryhub::window_results::spawn(hwnd, WM_SHOW_UPDATED, move || text);
                        }
                    }
                    TIMER_AUTO_UPDATE => {
                        let _ = KillTimer(Some(hwnd), TIMER_AUTO_UPDATE);
                        auto_check(hwnd);
                    }
                    TIMER_BTWATCH => {
                        // Bluetooth connect / disconnect does not add or remove device nodes, so
                        // Windows sends no device-change message for it: compare a signature.
                        if refresh_on_change() && !paused_for_game() {
                            let sig = batteryhub::drivers::bluetooth::connection_signature();
                            if sig != a.bt_sig {
                                a.bt_sig = sig;
                                SetTimer(Some(hwnd), TIMER_DEVCHANGE, 1500, None);
                            }
                        }
                    }
                    _ => a.tick(),
                });
                LRESULT(0)
            }
            // A device was plugged in / removed (USB receiver, cable, Bluetooth link) or the PC woke
            // up: read again once things settle, if the user left that option on.
            // A device was plugged in or removed (HID interface arrival / removal, or any device
            // node change): read again once things settle, if the user left that option on.
            WM_DEVICECHANGE_MSG if matches!(wp.0, DBT_DEVNODES_CHANGED | DBT_DEVICEARRIVAL | DBT_DEVICEREMOVECOMPLETE) => {
                if wp.0 == DBT_DEVICEREMOVECOMPLETE {
                    with_app(|a| a.vibrations.cancel_active());
                }
                batteryhub::drivers::bluetooth::forget_paired(); // paired devices are device nodes
                if refresh_on_change() {
                    SetTimer(Some(hwnd), TIMER_DEVCHANGE, 1500, None);
                }
                LRESULT(1)
            }
            WM_QUICK_DONE => {
                let Some(devices) = batteryhub::window_results::take(hwnd, msg, wp) else { return LRESULT(0) };
                let ids = QUICK_IDS.with(|q| std::mem::take(&mut *q.borrow_mut()));
                with_app(|a| a.on_quick_result(devices, &ids));
                LRESULT(0)
            }
            WM_DPI_DONE => {
                if let Some((key, dpi)) = batteryhub::window_results::take::<(String, Option<DpiState>)>(hwnd, msg, wp) {
                    with_app(|a| a.on_dpi_done(key, dpi));
                }
                LRESULT(0)
            }
            WM_FOREGROUND => {
                with_app(|a| {
                    if a.poll_skipped {
                        a.game_pause(paused_for_game());
                    }
                    if a.strip_popup {
                        a.place();
                    }
                    if !a.mirrors.is_empty() || !a.sensor_strips.is_empty() {
                        a.sync_mirrors();
                    }
                });
                LRESULT(0)
            }
            WM_TRAY_PROBED => {
                with_app(|a| {
                    if a.align_left {
                        a.place();
                    }
                    a.sync_mirrors();
                });
                LRESULT(0)
            }
            WM_SHOW_UPDATED => {
                // Shown outside the timer handler, so the app is not borrowed while the box is open.
                if let Some(text) = batteryhub::window_results::take::<String>(hwnd, msg, wp) {
                    message(hwnd, &text, MB_OK | MB_ICONINFORMATION);
                }
                LRESULT(0)
            }
            WM_CPU_REMOVED => {
                let Some((code, strip)) = batteryhub::window_results::take::<(Option<u32>, usize)>(hwnd, msg, wp) else { return LRESULT(0) };
                // None: the administrator prompt was declined.
                if let Some(code) = code {
                    with_app(|a| a.set_look(HWND(strip as *mut _), None, |l| l.sources.cpu_temp = false));
                    if code == 0 {
                        message(hwnd, &tr("The CPU temperature helper was removed. PawnIO stays if it was installed before BatteryHub."), MB_OK | MB_ICONINFORMATION);
                    } else {
                        message(hwnd, &tr("Removing the CPU temperature driver did not finish. Try again."), MB_OK | MB_ICONWARNING);
                    }
                    send_settings_snapshot();
                }
                LRESULT(0)
            }
            WM_CPU_SET_UP => {
                let Some((code, strip)) = batteryhub::window_results::take::<(Option<u32>, usize)>(hwnd, msg, wp) else { return LRESULT(0) };
                match code {
                    Some(0) => {
                        with_app(|a| a.set_look(HWND(strip as *mut _), None, |l| l.sources.cpu_temp = true));
                    }
                    // None: the administrator prompt was declined.
                    None => {}
                    Some(_) => {
                        message(hwnd, &tr("The processor temperature could not be set up. Check that winget works and try again."), MB_OK | MB_ICONWARNING);
                    }
                }
                send_settings_snapshot();
                LRESULT(0)
            }
            WM_AUTO_CHECKED => {
                let Some(code) = batteryhub::window_results::take::<Option<i32>>(hwnd, msg, wp) else { return LRESULT(0) };
                match code {
                    Some(0) => {}
                    Some(2) => check_for_updates(hwnd, true),
                    _ => retry_auto_update(hwnd),
                }
                LRESULT(0)
            }
            WM_UPDATE_CHECKED => {
                if let Some(check) = batteryhub::window_results::take(hwnd, msg, wp) {
                    on_update_checked(hwnd, check);
                    send_settings_snapshot();
                }
                LRESULT(0)
            }
            WM_UPDATE_DOWNLOADED => {
                if let Some(result) = batteryhub::window_results::take(hwnd, msg, wp) {
                    on_update_downloaded(hwnd, result);
                }
                LRESULT(0)
            }
            WM_TRAY if wp.0 as u32 & 0xF000_0000 == NOTIFY_UID => {
                // The low-battery notification closed or was clicked: its icon goes.
                const NIN_BALLOONHIDE: u32 = 0x403;
                const NIN_BALLOONTIMEOUT: u32 = 0x404;
                const NIN_BALLOONUSERCLICK: u32 = 0x405;
                if matches!((lp.0 & 0xFFFF) as u32, NIN_BALLOONHIDE | NIN_BALLOONTIMEOUT | NIN_BALLOONUSERCLICK) {
                    with_app(|a| {
                        if wp.0 as u32 == a.notify_uid {
                            a.end_notify();
                            a.show_next_low();
                        }
                    });
                }
                LRESULT(0)
            }
            WM_TRAY => {
                // Explorer *sends* this one. A menu opened inside it has its drawing messages
                // refused as sent ones (handle_menu_message) and comes up empty, so it is
                // opened once this message is done.
                if matches!((lp.0 & 0xFFFF) as u32, WM_RBUTTONUP | WM_CONTEXTMENU) {
                    let _ = PostMessageW(Some(hwnd), WM_TRAY_MENU, WPARAM(0), LPARAM(0));
                }
                LRESULT(0)
            }
            WM_TRAY_MENU => {
                show_menu(None);
                LRESULT(0)
            }
            WM_MENUSELECT => {
                menu_session::selection_changed(hwnd, wp, lp);
                DefWindowProcW(hwnd, msg, wp, lp)
            }
            WM_INITMENUPOPUP => {
                menu_session::popup_opened(hwnd, wp);
                DefWindowProcW(hwnd, msg, wp, lp)
            }
            menu_session::WM_REFRESH_MENU => {
                menu_session::refresh_pending(hwnd);
                LRESULT(0)
            }
            WM_UNINITMENUPOPUP => {
                menu_session::popup_closed(hwnd, wp);
                DefWindowProcW(hwnd, msg, wp, lp)
            }
            WM_MENUCHAR => menu_session::select_row(hwnd, wp, lp).unwrap_or_else(|| DefWindowProcW(hwnd, msg, wp, lp)),
            WM_MEASUREITEM | WM_DRAWITEM => LRESULT(handle_menu_message(hwnd, msg, wp, lp) as isize),
            WM_COPYDATA => {
                // From a dashboard: delete a device's measurements (it asked the user already).
                let cds = &*(lp.0 as *const windows::Win32::System::DataExchange::COPYDATASTRUCT);
                if cds.dwData == batteryhub::dashboard::COPY_RESET && !cds.lpData.is_null() {
                    let key = String::from_utf8_lossy(std::slice::from_raw_parts(cds.lpData as *const u8, cds.cbData as usize)).to_string();
                    let reset = with_app(|a| a.reset_history(&key).is_ok()).unwrap_or(false);
                    return LRESULT(reset as isize);
                } else if cds.dwData == batteryhub::dashboard::COPY_DELETE && !cds.lpData.is_null() {
                    let key = String::from_utf8_lossy(std::slice::from_raw_parts(cds.lpData as *const u8, cds.cbData as usize)).to_string();
                    let deleted = with_app(|a| a.delete_device(&key)).unwrap_or(false);
                    return LRESULT(if deleted { batteryhub::dashboard::COPY_DELETED as isize } else { 0 });
                } else if cds.dwData == batteryhub::dashboard::COPY_RESET_ICON && !cds.lpData.is_null() {
                    let key = String::from_utf8_lossy(std::slice::from_raw_parts(cds.lpData as *const u8, cds.cbData as usize)).to_string();
                    reset_icon(&key);
                } else if cds.dwData == batteryhub::dashboard::COPY_HELLO {
                    // A dashboard just opened: it gets every device right away (its device bar).
                    with_app(|a| a.send_to_dashboards());
                } else if cds.dwData == batteryhub::settings_window::COPY_HELLO {
                    send_settings_snapshot();
                } else if cds.dwData == batteryhub::settings_window::COPY_CMD && !cds.lpData.is_null() {
                    let cmd = String::from_utf8_lossy(std::slice::from_raw_parts(cds.lpData as *const u8, cds.cbData as usize)).to_string();
                    SETTINGS_CMDS.with(|q| q.borrow_mut().push_back(cmd));
                    let _ = PostMessageW(Some(hwnd), WM_SETTINGS_CMD, WPARAM(0), LPARAM(0));
                }
                LRESULT(1)
            }
            WM_SETTINGS_CMD => {
                if RUNNING_SETTINGS_CMD.with(|r| r.get()) {
                    return LRESULT(0);
                }
                let cmd = SETTINGS_CMDS.with(|q| q.borrow_mut().pop_front());
                if let Some(cmd) = cmd {
                    RUNNING_SETTINGS_CMD.with(|r| r.set(true));
                    handle_settings_command(hwnd, &cmd);
                    RUNNING_SETTINGS_CMD.with(|r| r.set(false));
                    let more = SETTINGS_CMDS.with(|q| !q.borrow().is_empty());
                    if more {
                        let _ = PostMessageW(Some(hwnd), WM_SETTINGS_CMD, WPARAM(0), LPARAM(0));
                    }
                }
                LRESULT(0)
            }
            WM_HISTORY_SAVED => {
                with_app(|a| a.finish_history_save());
                LRESULT(0)
            }
            // Sign-out, restart or shutdown: write the history before the process is ended.
            WM_ENDSESSION if wp.0 != 0 => {
                with_app(|a| {
                    a.stop_alerts();
                    a.save_history_now();
                });
                LRESULT(0)
            }
            WM_POWERBROADCAST if wp.0 == PBT_APMSUSPEND => {
                with_app(|a| {
                    a.stop_alerts();
                    a.save_history_now();
                });
                LRESULT(1)
            }
            WM_POWERBROADCAST if wp.0 == PBT_APMRESUMEAUTOMATIC => {
                with_app(|a| a.alerts_suspended = false);
                if refresh_on_change() {
                    SetTimer(Some(hwnd), TIMER_DEVCHANGE, 5000, None);
                }
                LRESULT(1)
            }
            WM_TIMECHANGE => {
                batteryhub::dashboard::time_zone_changed();
                with_app(|a| {
                    a.card_cache.clear();
                    a.refresh_open_card(false);
                });
                LRESULT(0)
            }
            WM_SETTINGCHANGE | WM_DISPLAYCHANGE => {
                with_app(|a| {
                    a.refresh_settings(); // light/dark taskbar
                    a.paint(); // or DPI changed
                });
                LRESULT(0)
            }
            WM_DESTROY => {
                if let Ok(h) = FindWindowW(batteryhub::settings_window::CLASS, None)
                    && !h.0.is_null()
                {
                    let _ = PostMessageW(Some(h), WM_CLOSE, WPARAM(0), LPARAM(0));
                }
                batteryhub::window_results::close(hwnd);
                batteryhub::sysmon::set_enabled(Sources::default());
                with_app(|a| {
                    a.stop_alerts();
                    a.save_history_now();
                    a.end_notify();
                    a.tray_space.clear(a.main);
                    if !a.strip.0.is_null() {
                        let _ = DestroyWindow(a.strip);
                    }
                    a.remove_tray();
                });
                PostQuitMessage(0);
                LRESULT(0)
            }
            _ => {
                let (tc, nm, sh) = with_app(|a| (a.taskbar_created, a.names_msg, a.shell_msg)).unwrap_or((0, 0, 0));
                if sh != 0 && msg == sh {
                    // A window opened or closed: its task button comes or goes, so with the widget
                    // next to the taskbar icons, look again soon (the button animates in).
                    let code = (wp.0 & 0x7FFF) as u32;
                    if code == HSHELL_WINDOWCREATED || code == HSHELL_WINDOWDESTROYED {
                        with_app(|a| {
                            if !a.vertical && !a.fallback {
                                // A widget beside the icons follows them, so it looks several
                                // times. Next to the clock the buttons matter only if they reach
                                // it: one look, once the new one has animated in.
                                let follows = std::iter::once(a.strip)
                                    .chain(a.mirrors.iter().chain(&a.sensor_strips).map(|m| m.1))
                                    .any(|strip| a.layout_of(strip).side != SIDE_RIGHT);
                                let (looks, every) = if follows { (LEFT_PROBES, 200) } else { (1, 900) };
                                a.left_probes = looks;
                                SetTimer(Some(hwnd), TIMER_LEFT_PROBE, every, None);
                            }
                        });
                    }
                    return LRESULT(0);
                }
                if nm != 0 && msg == nm {
                    with_app(|a| a.reload_names());
                    return LRESULT(0);
                }
                if tc != 0 && msg == tc {
                    // Explorer restarted. The 1 s timer may already have put a new strip on the new
                    // taskbar, so the strip is not thrown away blindly (that left a second, orphaned
                    // strip behind): tick() keeps a live one and recreates a dead one. Fallback
                    // icons have to be added again.
                    with_app(|a| {
                        a.last_place = Default::default();
                        a.painted_for = Default::default();
                        a.tray.clear();
                        a.tray_space = Default::default();
                        a.tick();
                        if a.fallback {
                            a.sync_tray();
                        }
                    });
                    return LRESULT(0);
                }
                DefWindowProcW(hwnd, msg, wp, lp)
            }
        }
    }
}
