//! Update checks, version switcher, CPU temperature helper setup, memory trimming and global settings.
use super::*;

// ---- check for updates ---------------------------------------------------------------------

/// A check or download is running (the menu item is greyed out meanwhile).
pub(super) static UPDATE_BUSY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
pub(super) const UPDATE_TITLE: &str = "BatteryHub - Check for updates";

/// The running check was started automatically: only "a new update is available" is shown.
pub(super) static UPDATE_SILENT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// The running download is a silent install: no message boxes, the setup runs without a window.
pub(super) static UPDATE_QUIET: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub(super) fn check_for_updates(main: HWND, silent: bool) {
    if UPDATE_BUSY.swap(true, std::sync::atomic::Ordering::Relaxed) {
        return;
    }
    UPDATE_SILENT.store(silent, std::sync::atomic::Ordering::Relaxed);
    batteryhub::window_results::spawn(main, WM_UPDATE_CHECKED, batteryhub::update::check);
}

pub(super) fn retry_auto_update(main: HWND) {
    if AUTO_UPDATE_TRIES.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < AUTO_UPDATE_RETRIES {
        unsafe {
            SetTimer(Some(main), TIMER_AUTO_UPDATE, AUTO_UPDATE_RETRY_MS, None);
        }
    }
}

/// The exit code of `--update-check`: 0 nothing newer, 2 a newer version, 1 no answer.
pub(super) fn update_check_code(check: &batteryhub::update::Check) -> i32 {
    use batteryhub::update::Check;
    match check {
        Check::UpToDate { .. } => 0,
        Check::Available(_) => 2,
        Check::Failed(_) => 1,
    }
}

/// The automatic check, asked by a process of its own: the network libraries load into this one only
/// when there is a version to download.
pub(super) fn auto_check(main: HWND) {
    batteryhub::window_results::spawn(main, WM_AUTO_CHECKED, || {
        let exe = std::env::current_exe().ok()?;
        std::process::Command::new(exe).arg("--update-check").status().ok()?.code()
    });
}

/// Asks for administrator rights for the processor temperature (see `cpuhelper.rs`); it is switched
/// on only once that is set up.
pub(super) fn set_up_cpu_temperature(main: HWND, strip: HWND) {
    static BUSY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if BUSY.swap(true, std::sync::atomic::Ordering::Relaxed) {
        return;
    }
    let ask = tr("Reading the processor temperature needs administrator rights. BatteryHub will install the PawnIO driver (pawnio.eu) with winget and a small helper that only reads the temperature. Uninstalling BatteryHub removes them. Continue?");
    if message(main, &ask, MB_YESNO | MB_ICONINFORMATION) != IDYES {
        BUSY.store(false, std::sync::atomic::Ordering::Relaxed);
        return;
    }
    let strip = strip.0 as usize;
    batteryhub::window_results::spawn(main, WM_CPU_SET_UP, move || {
        let code = std::env::current_exe().ok().and_then(|exe| batteryhub::cpuhelper::run_elevated(&exe, batteryhub::cpuhelper::SETUP_ARG));
        BUSY.store(false, std::sync::atomic::Ordering::Relaxed);
        (code, strip)
    });
}

/// Takes the processor temperature's helper and driver away again; the administrator prompt is the
/// confirmation.
pub(super) fn remove_cpu_temperature(main: HWND, strip: HWND) {
    let strip = strip.0 as usize;
    batteryhub::window_results::spawn(main, WM_CPU_REMOVED, move || {
        let helper = batteryhub::cpuhelper::helper_exe();
        // This program does the removing, so the folder holds nothing that runs.
        let exe = std::env::current_exe().unwrap_or(helper);
        (batteryhub::cpuhelper::run_elevated(&exe, batteryhub::cpuhelper::REMOVE_ARG), strip)
    });
}

pub(super) fn message(owner: HWND, text: &str, style: MESSAGEBOX_STYLE) -> MESSAGEBOX_RESULT {
    unsafe {
        let _ = SetForegroundWindow(owner);
        MessageBoxW(Some(owner), &windows::core::HSTRING::from(text), &windows::core::HSTRING::from(tr(UPDATE_TITLE)), style | MB_SETFOREGROUND | MB_TOPMOST)
    }
}

pub(super) fn on_update_checked(main: HWND, check: batteryhub::update::Check) {
    use batteryhub::install::{label_of, version_label};
    use batteryhub::update::Check;
    let silent = UPDATE_SILENT.swap(false, std::sync::atomic::Ordering::Relaxed);
    if silent && !matches!(check, Check::Available(_)) {
        UPDATE_BUSY.store(false, std::sync::atomic::Ordering::Relaxed);
        if matches!(check, Check::Failed(_)) {
            retry_auto_update(main);
        }
        return;
    }
    match check {
        Check::UpToDate { latest } => {
            UPDATE_BUSY.store(false, std::sync::atomic::Ordering::Relaxed);
            message(
                main,
                &trf(
                    "No new updates.\n\nYou have the latest version ({current}).\nLatest release on GitHub: {latest}.",
                    &[("current", &version_label()), ("latest", &label_of(&latest))],
                ),
                MB_OK | MB_ICONINFORMATION,
            );
        }
        Check::Failed(e) => {
            UPDATE_BUSY.store(false, std::sync::atomic::Ordering::Relaxed);
            message(
                main,
                &trf(
                    "Could not check for updates:\n{error}\n\nNew versions are also on GitHub:\n{url}",
                    &[("error", &e.to_string()), ("url", &format!("https://github.com/{}/releases", batteryhub::update::REPO))],
                ),
                MB_OK | MB_ICONWARNING,
            );
        }
        // Automatic check with "Install updates silently": download and install, show nothing.
        Check::Available(r) if silent && silent_install() => {
            UPDATE_QUIET.store(true, std::sync::atomic::Ordering::Relaxed);
            batteryhub::window_results::spawn(main, WM_UPDATE_DOWNLOADED, move || batteryhub::update::download(&r));
        }
        Check::Available(r) => {
            let text = trf(
                "A new update is available:\n\n        {current}  ->  {new}\n\nDo you want to update now?\n\nThe setup is downloaded from GitHub, checked against the release's SHA-256 checksum and started; it keeps your settings and autostart.",
                &[("current", &version_label()), ("new", &label_of(&r.version))],
            );
            if message(main, &text, MB_YESNO | MB_ICONQUESTION) == IDYES {
                batteryhub::window_results::spawn(main, WM_UPDATE_DOWNLOADED, move || batteryhub::update::download(&r));
            } else {
                UPDATE_BUSY.store(false, std::sync::atomic::Ordering::Relaxed);
            }
        }
    }
}

pub(super) fn on_update_downloaded(main: HWND, result: Result<batteryhub::update::Verified, String>) {
    UPDATE_BUSY.store(false, std::sync::atomic::Ordering::Relaxed);
    if UPDATE_QUIET.swap(false, std::sync::atomic::Ordering::Relaxed) {
        // No console window and no "Update finished" box afterwards. A failed download or start
        // is not shown either; the next start tries again.
        if let Ok(setup) = result {
            let _ = setup.start(&["/update", "/S", "/nonotify"], true);
        }
        return;
    }
    match result {
        // The setup closes this program (and starts the new version) itself.
        Ok(setup) => {
            let path = setup.path().to_path_buf();
            if let Err(e) = setup.start(&["/update"], false) {
                message(
                    main,
                    &trf("Could not start the setup:\n{error}\n\n{path}", &[("error", &e.to_string()), ("path", &path.display().to_string())]),
                    MB_OK | MB_ICONWARNING,
                );
            }
        }
        Err(e) => {
            message(
                main,
                &trf("The update could not be downloaded:\n{error}", &[("error", &e.to_string())]),
                MB_OK | MB_ICONWARNING,
            );
        }
    }
}

/// "Install another version...": the setup kept next to the program opens on its version list
/// (any release, also an older one; verified like an update).
/// Opens an approved public page in the default browser.
pub(super) fn open_url(url: &str) {
    if !url.starts_with("https://github.com/") && url != DISCORD_URL && url != SUPPORT_URL && url != SPEED_TEST_URL {
        return;
    }
    unsafe {
        let _ = windows::Win32::UI::Shell::ShellExecuteW(None, w!("open"), &windows::core::HSTRING::from(url), None, None, SW_SHOWNORMAL);
    }
}

/// The Help menu's list of releases in the settings: "version page" per line, newest first.
pub(super) const RELEASES_VALUE: &str = "RecentReleases";

/// `--releases`: asks GitHub for the latest releases and stores them.
pub(super) fn fetch_releases() {
    match batteryhub::update::list_releases() {
        Ok(found) => {
            let lines: Vec<String> =
                found.into_iter().filter(|r| !r.prerelease).take(HELP_RELEASES).map(|r| format!("{} {}", r.version, r.page_url)).collect();
            dbg_log(&format!("recent releases: {} loaded", lines.len()));
            batteryhub::util::reg_set_string(SETTINGS_KEY, RELEASES_VALUE, &lines.join("\n"));
        }
        Err(e) => dbg_log(&format!("recent releases: {e}")),
    }
}

/// The stored lines as (version, page); only pages of this repository's releases are taken.
pub(super) fn parse_releases(text: &str) -> Vec<(String, String)> {
    let pages = format!("https://github.com/{}/releases/", batteryhub::update::REPO);
    text.lines()
        .filter_map(|line| line.split_once(' '))
        .filter(|(_, page)| page.starts_with(&pages))
        .map(|(version, page)| (version.to_string(), page.to_string()))
        .collect()
}

/// The latest releases (version, page), newest first, for the Help menu: the stored list. It is
/// refreshed at start and at most once an hour (when the menu opens) by a short-lived process, so
/// the network libraries (about 1 MB of memory) are not loaded into this one for it.
pub(super) fn recent_releases() -> Vec<(String, String)> {
    static ASKED: std::sync::Mutex<Option<Instant>> = std::sync::Mutex::new(None);
    let list = parse_releases(&batteryhub::util::reg_get_string(SETTINGS_KEY, RELEASES_VALUE).unwrap_or_default());
    let again = std::time::Duration::from_secs(if list.is_empty() { 60 } else { 3600 });
    let mut asked = ASKED.lock().unwrap_or_else(|e| e.into_inner());
    if asked.is_none_or(|at| at.elapsed() > again) {
        *asked = Some(Instant::now());
        if let Ok(exe) = std::env::current_exe() {
            let _ = std::process::Command::new(exe).arg("--releases").spawn();
        }
    }
    list
}

pub(super) fn open_version_list(main: HWND) {
    let setup = std::env::current_exe().ok().and_then(|e| e.parent().map(|d| d.join("BatteryHub-Setup.exe")));
    match setup {
        Some(s) if s.exists() => {
            let _ = std::process::Command::new(s).arg("/versions").spawn();
        }
        _ => {
            message(
                main,
                &format!(
                    "The setup is not next to this program (it is kept there by an installation).

All versions are on GitHub:
https://github.com/{}/releases",
                    batteryhub::update::REPO
                ),
                MB_OK | MB_ICONINFORMATION,
            );
        }
    }
}

pub(super) fn trim_memory() {
    unsafe {
        let _ = SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX);
    }
}

/// The private memory resident now ("Memory" in Task Manager); None where Windows does not count it
/// (before Windows 11 and Windows 10 22H2).
pub(super) fn private_resident() -> Option<usize> {
    let mut m = PROCESS_MEMORY_COUNTERS_EX2 { cb: size_of::<PROCESS_MEMORY_COUNTERS_EX2>() as u32, ..Default::default() };
    unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), (&raw mut m).cast(), m.cb) }.as_bool().then_some(m.PrivateWorkingSetSize)
}

/// Keeps the memory in use low from the first moment, on a thread of its own so that it also does
/// while the others are busy: whatever a read, a redraw or the start needed goes back to Windows
/// within a moment (a page used again comes back from its standby list, without the disk). Where the
/// figure is not counted, everything is handed back every ten seconds.
pub(super) fn watch_memory() {
    let _ = std::thread::Builder::new().name("memory".into()).stack_size(64 * 1024).spawn(|| loop {
        match private_resident() {
            Some(bytes) => {
                if bytes > KEEP_RESIDENT {
                    trim_memory();
                }
                std::thread::sleep(MEMORY_LOOK);
            }
            None => {
                std::thread::sleep(std::time::Duration::from_secs(10));
                trim_memory();
            }
        }
    });
}

/// Battery refresh interval in minutes (menu choice, default 1 minute).
/// The language chosen in the menu: a language code, or "" for Windows' language.
pub(super) fn language_choice() -> String {
    batteryhub::util::reg_get_string(SETTINGS_KEY, "Language").unwrap_or_default()
}

/// Switches the language ("" = Windows' language), saves the choice and redraws.
pub(super) fn set_language(code: &str) {
    if code.is_empty() {
        batteryhub::util::reg_delete_value(SETTINGS_KEY, "Language");
    } else {
        batteryhub::util::reg_set_string(SETTINGS_KEY, "Language", code);
    }
    batteryhub::i18n::set_language(code);
    with_app(|a| {
        a.hide_tip();
        a.reload_names();
    });
}

pub(super) fn refresh_minutes() -> u32 {
    batteryhub::util::reg_get_dword(SETTINGS_KEY, "RefreshMinutes").filter(|m| INTERVALS.iter().any(|(v, _)| v == m)).unwrap_or(1)
}

pub(super) fn keep_level_hours() -> u32 {
    batteryhub::util::reg_get_dword(SETTINGS_KEY, "KeepLastLevelHours")
        .filter(|h| KEEP_LEVEL_HOURS.iter().any(|(v, _)| v == h))
        .unwrap_or(KEEP_LEVEL_DEFAULT_HOURS)
}

pub(super) fn retain_asleep_on_disconnect(
    hw: Option<(u16, u16)>,
    hw_present: bool,
    age_sec: u64,
    keep_hours: u32,
    is_system: bool,
    is_demo: bool,
) -> bool {
    if keep_hours == 0 || is_system || is_demo || (hw.is_some() && !hw_present) {
        return false;
    }
    age_sec < u64::from(keep_hours) * 3600
}

/// Refresh when a device connects or disconnects (default on). Read from the registry once and
/// cached (it is checked every few seconds); the menu updates the cache when it is toggled.
pub(super) static ON_CHANGE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(2); // 2 = not read yet

pub(super) fn ps_bluetooth() -> bool {
    batteryhub::util::reg_get_dword(SETTINGS_KEY, batteryhub::drivers::playstation::BT_FULL_VALUE) == Some(1)
}

pub(super) fn refresh_on_change() -> bool {
    use std::sync::atomic::Ordering;
    match ON_CHANGE.load(Ordering::Relaxed) {
        2 => {
            let on = batteryhub::util::reg_get_dword(SETTINGS_KEY, "RefreshOnDeviceChange").unwrap_or(1) != 0;
            ON_CHANGE.store(on as u8, Ordering::Relaxed);
            on
        }
        v => v != 0,
    }
}

/// No battery reads while a full-screen game is in focus: they make some games stutter (#1036).
/// Off by default.
pub(super) fn pause_in_games() -> bool {
    batteryhub::util::reg_get_dword(SETTINGS_KEY, "PauseInGames").unwrap_or(0) != 0
}

pub(super) fn paused_for_game() -> bool {
    pause_in_games() && game_in_front()
}

/// The window in focus is full screen (exclusive or borderless): Windows says a full-screen program
/// is running, and the foreground window covers its whole monitor (so not while another window
/// has the focus, e.g. on a second monitor).
pub(super) fn game_in_front() -> bool {
    use windows::Win32::UI::Shell::{QUNS_BUSY, QUNS_RUNNING_D3D_FULL_SCREEN, SHQueryUserNotificationState};
    unsafe {
        if !SHQueryUserNotificationState().is_ok_and(|s| s == QUNS_BUSY || s == QUNS_RUNNING_D3D_FULL_SCREEN) {
            return false;
        }
        let front = GetForegroundWindow();
        let mut window = RECT::default();
        let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        GetWindowRect(front, &mut window).is_ok()
            && GetMonitorInfoW(MonitorFromWindow(front, MONITOR_DEFAULTTONEAREST), &mut info).as_bool()
            && covers(window, info.rcMonitor)
    }
}

/// `window` reaches every edge of `screen`.
pub(super) fn covers(window: RECT, screen: RECT) -> bool {
    window.left <= screen.left && window.top <= screen.top && window.right >= screen.right && window.bottom >= screen.bottom
}

/// Check for updates when BatteryHub starts (default off).
pub(super) fn auto_update() -> bool {
    batteryhub::util::reg_get_dword(SETTINGS_KEY, "AutoCheckUpdates").unwrap_or(0) != 0
}

/// With the automatic check: install a new version in the background without asking (default off).
pub(super) fn silent_install() -> bool {
    batteryhub::util::reg_get_dword(SETTINGS_KEY, "SilentUpdates").unwrap_or(0) != 0
}

pub(super) fn autostart_name() -> &'static str {
    batteryhub::install::TASKBAR.run_value.unwrap_or("BatteryHub Taskbar")
}

pub(super) fn save_dword(name: &str, value: u32) {
    if let Some(k) = batteryhub::install::create(batteryhub::install::HKCU, SETTINGS_KEY) {
        k.set_dword(name, value);
    }
}

/// "BatteryHub is free": shown once after a new installation.
pub(super) fn free_notice() {
    let text = tr(FREE_NOTICE);
    unsafe {
        MessageBoxW(
            None,
            &windows::core::HSTRING::from(text),
            &windows::core::HSTRING::from(tr("BatteryHub is free")),
            MB_OK | MB_ICONINFORMATION | MB_SETFOREGROUND | MB_TOPMOST,
        );
    }
}

pub(super) const FREE_NOTICE: &str = n_("BatteryHub is free and will always stay free.\n\nNobody should ever pay for it. If you paid someone for BatteryHub, you were scammed: ask them for a refund.\n\nThe only official place to get it is the GitHub page: github.com/ferloom/Wireless-Device-Battery-Monitor\n\nMade with love by ferloom.");

pub(super) fn dbg_log(msg: &str) {
    if std::env::var_os("BH_DEBUG").is_some() {
        use std::io::Write;
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(std::env::temp_dir().join("bh2.log")) {
            let _ = writeln!(f, "{msg}");
        }
    }
}
