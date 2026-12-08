//! BatteryHub Taskbar. Runs in the background (the installer can add it to autostart)
//! and draws "🎧 25%  🖱 32%" straight onto the taskbar, left of the notification area, so no
//! hovering is needed. Levels reload every minute. Left click does nothing; right click opens the
//! menu (warning levels, refresh options, exit). When the taskbar cannot host the strip (vertical
//! taskbar, unknown Explorer layout) it falls back to one notification-area icon per device.
#![windows_subsystem = "windows"]


#[path = "taskbar/card.rs"]
mod card;
#[path = "taskbar/menu.rs"]
mod menu;
#[path = "taskbar/menu_session.rs"]
mod menu_session;
#[path = "taskbar/placement.rs"]
mod placement;
#[path = "taskbar/poll.rs"]
mod poll;
#[path = "taskbar/render.rs"]
mod render;
#[path = "taskbar/tray_space.rs"]
mod tray_space;
#[path = "taskbar/updater.rs"]
mod updater;
#[path = "taskbar/wndproc.rs"]
mod wndproc;

use card::*;
use menu::*;
use placement::*;
use poll::*;
use render::*;
use updater::*;
use wndproc::*;

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::ffi::c_void;
use std::rc::Rc;
use std::time::Instant;

use batteryhub::alerts::{self, PlaybackError};
use batteryhub::cardfx::{BlurScratch, CardBg, CardContent, DpiHit, Layer, circle_coverage, compose_card, rounded_corner_coverage};
use batteryhub::device::{AWAITING_REPORT_LABEL, DpiState, Missing, TemperatureUnit};
use batteryhub::i18n::{n_, tr, trf};
use batteryhub::settings;
use batteryhub::stats::fmt_hours;
use batteryhub::sysmon::{NetworkHistory, Sensor, Sources};
use batteryhub::ui::{self, rgb, split};
use batteryhub::{DeviceKind, DeviceStatus};
use windows::Win32::Foundation::{COLORREF, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX2};
use windows::Win32::System::Threading::{CreateMutexW, GetCurrentProcess, SetProcessWorkingSetSize};
use windows::Win32::UI::Controls::{
    TOOLTIPS_CLASSW, TTF_ABSOLUTE, TTF_TRACK, TTM_ADDTOOLW, TTM_GETBUBBLESIZE, TTM_SETMAXTIPWIDTH, TTM_TRACKACTIVATE, TTM_TRACKPOSITION, TTM_UPDATETIPTEXTW, TTS_ALWAYSTIP, TTS_NOPREFIX, TTTOOLINFOW,
};
use windows::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForWindow, SetProcessDpiAwarenessContext};
use windows::Win32::UI::Input::KeyboardAndMouse::{TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent};
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_SHOWTIP, NIF_TIP, NIIF_INFO, NIIF_WARNING, NIM_ADD, NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW, Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::w;

const WM_POLL_DONE: u32 = WM_APP + 2;
const WM_TRAY: u32 = WM_APP + 3;
const WM_QUICK_DONE: u32 = WM_APP + 4;
const WM_UPDATE_CHECKED: u32 = WM_APP + 5;
const WM_UPDATE_DOWNLOADED: u32 = WM_APP + 6;
/// The automatic check's own process ended: its exit code (see update_check_code).
const WM_AUTO_CHECKED: u32 = WM_APP + 11;
const WM_CPU_SET_UP: u32 = WM_APP + 12;
const WM_CPU_REMOVED: u32 = WM_APP + 13;
const WM_SHOW_UPDATED: u32 = WM_APP + 7;
/// tray_probe found where a secondary taskbar's notification area begins.
const WM_TRAY_PROBED: u32 = WM_APP + 8;
/// A pair of same-named connections was found: ask once whether to join them.
const WM_SAME_NAME_PROMPT: u32 = WM_APP + 10;

/// How often a popup widget is drawn again in case Windows lost its image.
const REDRAW_EVERY: std::time::Duration = std::time::Duration::from_millis(2_900);
/// A widget drawn as rings for lack of room stays so at least this long.
const REGROW_AFTER: std::time::Duration = std::time::Duration::from_secs(3);

/// Opens the menu a notification-area icon asked for (see WM_TRAY).
const WM_TRAY_MENU: u32 = WM_APP + 32;
const WM_SYS_DONE: u32 = WM_APP + 30;
/// A widget changed between its own style and rings for lack of room: draw it again.
const WM_RESQUEEZE: u32 = WM_APP + 31;
/// Another window came to the front: copies over a full-screen window step aside at once.
const WM_FOREGROUND: u32 = WM_APP + 20;
/// A background write of the history finished (wparam: 1 = written).
const WM_HISTORY_SAVED: u32 = WM_APP + 9;
/// A background DPI write (switch a stage, or change its value) finished.
const WM_DPI_DONE: u32 = WM_APP + 33;
/// Deferred command queued from `WM_COPYDATA` (`COPY_CMD`) so modal dialogs never block IPC.
const WM_SETTINGS_CMD: u32 = WM_APP + 35;
// Not exported by the windows crate's WindowsAndMessaging module.
const WM_MOUSELEAVE: u32 = 0x02A3;
const TIMER_POLL: usize = 1;
const TIMER_PLACE: usize = 2;
const TIMER_DEVCHANGE: usize = 3;
const TIMER_BTWATCH: usize = 4;
const TIMER_QUICK: usize = 5;
const TIMER_AUTO_UPDATE: usize = 6;
/// "Update finished" message shortly after the first start of an updated version.
const TIMER_UPDATED: usize = 7;
/// Frames of the hover card's fade / slide (~60 per second while it runs).
const TIMER_CARD: usize = 20;
/// Removes the low-battery notification's temporary icon.
const TIMER_NOTIFY: usize = 21;
/// While the mouse is off the strip with the card open: is it on the card, or gone?
const TIMER_AWAY: usize = 22;
/// Devices sliding to their new places on the strip.
const TIMER_SLIDE: usize = 23;
/// Frames of a strip popping in as it appears on a monitor, or out as it leaves one.
const TIMER_MIRROR_IN: usize = 24;
/// Frames of the widget gliding to a new place or height (GLIDE_MS).
const TIMER_GLIDE: usize = 25;
/// The taskbar's items checked again soon after a window opens or closes (its task button comes
/// or goes): LEFT_PROBES times beside the icons, once next to the clock.
const TIMER_LEFT_PROBE: usize = 26;
/// Frames of the charging animation (green light passing over charging devices).
const TIMER_CHARGE: usize = 27;
const TIMER_BADGE: usize = 28;
/// Frames of the ring's charging plug / unplug animation.
const TIMER_RING_CHARGE: usize = 29;
const TIMER_VIBRATION: usize = 30;
/// The hover card's relative measurement time is about to change.
const TIMER_CARD_AGE: usize = 32;
/// Private memory the widget may keep resident; more is handed back to Windows at the next look.
const KEEP_RESIDENT: usize = 1536 * 1024;
/// Not more often: memory handed back and used again at once costs page faults and CPU spikes
/// (every 10 ms about 12,000 faults a second). With this and `KEEP_RESIDENT` the figure stays
/// around 1 MB, with short peaks near 3 MB.
const MEMORY_LOOK: std::time::Duration = std::time::Duration::from_millis(250);
const CHARGE_FRAME_MS: u32 = 40;
/// Length of the show / hide animation of the connection badges.
const BADGE_MS: f32 = 220.0;
/// How long the top of the ring moves aside for the charging bolt (and back on unplug).
const RING_CHARGE_MS: f32 = 1000.0;
/// Fraction of the ring removed at the top while it is on power.
const RING_GAP: f32 = 0.2;
/// One pass of the charging animation over a device.
const CHARGE_SWEEP_MS: f32 = 1800.0;
const LEFT_PROBES: u8 = 4;
/// Checks of the taskbar's items after its icons were aligned anew: Explorer moves them (and the
/// weather button) over a second or two.
const ALIGN_PROBES: u8 = 12;
/// How old the taskbar's items may be when checking room for the widget: next to the icons they
/// move all the time; next to the clock only a window opening or closing changes the room (the
/// shell hook marks the answer stale then), so this is only a fallback.
const ROOM_LEFT_AGE: std::time::Duration = std::time::Duration::from_secs(2);
const ROOM_AGE: std::time::Duration = std::time::Duration::from_secs(60);
/// Length of that glide.
const GLIDE_MS: f32 = 260.0;
/// Length of that pop-in.
const MIRROR_IN_MS: f32 = 320.0;
/// How long a device takes to slide to its new place (ms).
const SLIDE_MS: f32 = 220.0;
/// An item appearing on the strip first opens its space (the others move aside), then pops in;
/// one leaving pops out, then its space closes. Durations in ms.
const SPACE_MS: f32 = 200.0;
const POP_MS: f32 = 260.0;
/// Items appearing together pop in one after another, this far apart (ms).
const STAGGER_MS: u64 = 70;
/// Key of the "no devices found" glyph on the strip.
const NONE_KEY: &str = "\u{0}none";
/// "Rising level means charging": a phone whose level stays the same this long is not charging.
const RISE_FLAT: std::time::Duration = std::time::Duration::from_secs(10 * 60);
/// The refresh glyph's item while a refresh started from the menu runs.
const REFRESH_KEY: &str = "\u{0}refresh";

/// An item appearing on or leaving the strip.
struct Presence {
    leaving: bool,
    /// When it started (later than now while it waits for its turn).
    at: Instant,
}

impl Presence {
    /// (share of its width it takes 0-1, how far it has popped in 0-1, finished).
    fn frame(&self) -> (f32, f32, bool) {
        let t = self.at.elapsed().as_secs_f32() * 1000.0;
        let ease = |v: f32| {
            let v = v.clamp(0.0, 1.0);
            v * v * (3.0 - 2.0 * v)
        };
        if self.leaving {
            (1.0 - ease((t - POP_MS) / SPACE_MS), 1.0 - (t / POP_MS).clamp(0.0, 1.0), t >= POP_MS + SPACE_MS)
        } else {
            (ease(t / SPACE_MS), ((t - SPACE_MS) / POP_MS).clamp(0.0, 1.0), t >= SPACE_MS + POP_MS)
        }
    }

    /// Turns around halfway (a device that comes back while leaving, or goes while appearing),
    /// from about where it is now.
    fn turn(&mut self, leaving: bool) {
        if self.leaving == leaving {
            return;
        }
        let (f, p, _) = self.frame();
        let t = match (leaving, p > 0.0) {
            (true, true) => POP_MS * (1.0 - p),
            (true, false) => POP_MS + SPACE_MS * (1.0 - f),
            (false, true) => SPACE_MS + POP_MS * p,
            (false, false) => SPACE_MS * f,
        };
        self.leaving = leaving;
        self.at = Instant::now().checked_sub(std::time::Duration::from_secs_f32(t / 1000.0)).unwrap_or_else(Instant::now);
    }
}

/// How long a level on a widget takes to reach a new value (ms).
const LEVEL_MS: f32 = 450.0;

/// A value shown on the widgets and the one before it, since `at`.
struct Change<T> {
    from: T,
    to: T,
    /// It went up.
    up: bool,
    at: Instant,
}

impl<T: PartialEq> Change<T> {
    /// How far it has got, eased (0 to 1).
    fn progress(&self, now: Instant) -> f32 {
        let p = (now.saturating_duration_since(self.at).as_secs_f32() * 1000.0 / LEVEL_MS).min(1.0);
        p * p * (3.0 - 2.0 * p)
    }

    fn going(&self, now: Instant) -> bool {
        self.from != self.to && self.progress(now) < 1.0
    }
}

/// No device's value is moving, or stopped so lately that its last frame may still be to draw.
fn only_sensors_move<T: PartialEq>(changes: &HashMap<String, Change<T>>, now: Instant) -> bool {
    changes.iter().all(|(key, c)| {
        key.starts_with(batteryhub::sysmon::SYS_PREFIX) || c.from == c.to || now.saturating_duration_since(c.at).as_secs_f32() * 1000.0 > LEVEL_MS + 100.0
    })
}

/// The ring's filled share on its way to `level` (0 to 1): it grows or shrinks to a new value.
fn ring_step(rings: &mut HashMap<String, Change<f32>>, key: &str, level: f32, now: Instant) -> f32 {
    let c = rings.entry(key.to_string()).or_insert(Change { from: level, to: level, up: false, at: now });
    if c.to != level {
        // From where it is now, also part-way through the last change.
        c.from += (c.to - c.from) * c.progress(now);
        c.to = level;
        c.at = now;
    }
    c.from + (c.to - c.from) * c.progress(now)
}

/// One item on the strip this frame.
#[derive(Clone)]
struct Item {
    key: String,
    /// The device (None for the "no devices found" glyph).
    dev: Option<DeviceStatus>,
    /// Its place among the visible devices (hit-testing); None while it leaves.
    vis: Option<usize>,
    /// Share of its width it takes, and how far it has popped in.
    f: f32,
    p: f32,
}
/// Notification-area id of the low-battery notification (device icons use hashes of their keys).
// Temporary notification icons use the high bit, outside the device icon ID range.
const NOTIFY_UID: u32 = 0x8000_0000;
/// The app's own notification-area icon, shown while no device is and the empty-strip icon is off.
const APP_UID: u32 = 0x5BA8;
const CARD_SHOW_MS: f32 = 160.0;
const CARD_HIDE_MS: f32 = 110.0;
/// How long the mouse may be off both the strip and the card before the card closes.
const CARD_AWAY_MS: u128 = 300;
/// Old and new card blending when the mouse moves to another device (like the taskbar's previews).
const CARD_CROSS_MS: f32 = 130.0;
/// Strongest blur of the card's content during its animations (px at 100 % scaling).
const BLUR_MAX: f32 = 6.0;
/// Automatic update check this long after start-up; when the network is not up yet (e.g. right
/// at sign-in) it is tried again every AUTO_UPDATE_RETRY_MS, at most AUTO_UPDATE_RETRIES times.
const AUTO_UPDATE_DELAY_MS: u32 = 2_000;
const AUTO_UPDATE_RETRY_MS: u32 = 15_000;
const AUTO_UPDATE_RETRIES: u32 = 8;
/// The right-click menu is open or being built: the strip shows no hover card, and — more
/// importantly — must not pop out, hide or move while it owns the menu. A transient "no room"
/// answer used to hide the owner, which dismissed the menu and left the widget seemingly dead
/// until the next placement tick put it back.
static MENU_OPEN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Guards `MENU_OPEN` for the whole life of one menu: ignores a second right-click while a menu is
/// already up (nested menus also confused the owner-drawn menu style) and always clears the flag,
/// even if opening the menu returns early.
struct MenuGuard;

impl MenuGuard {
    fn enter() -> Option<Self> {
        (!MENU_OPEN.swap(true, std::sync::atomic::Ordering::SeqCst)).then_some(Self)
    }
}

impl Drop for MenuGuard {
    fn drop(&mut self) {
        MENU_OPEN.store(false, std::sync::atomic::Ordering::SeqCst);
    }
}

static AUTO_UPDATE_TRIES: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
/// How often receivers whose device is off or asleep are checked again.
const QUICK_MS: u32 = 10_000;
const WM_DEVICECHANGE_MSG: u32 = 0x0219;
const DBT_DEVNODES_CHANGED: usize = 0x0007;
const DBT_DEVICEARRIVAL: usize = 0x8000;
const DBT_DEVICEREMOVECOMPLETE: usize = 0x8004;
/// Seconds the strip may be impossible to place before falling back to notification-area icons.
const FALLBACK_AFTER_TICKS: u32 = 3;
/// Ticks with room again before the notification-area icons go back to the widget.
const CROWDED_CONFIRM_TICKS: u32 = 3;
/// Ticks without room before the widget gives way to notification-area icons: Windows' own tray
/// indicators come and go for several seconds, which must not switch modes and back (#609).
const CROWDED_ENTER_TICKS: u32 = 15;
/// A shown widget without room stays that long (following the notification area) before it hides.
const NO_ROOM_GRACE: std::time::Duration = std::time::Duration::from_secs(10);
/// Seconds without room before a notification says so: Windows' own indicators (microphone,
/// location) take the space for a short while.
const ROOM_SAID_TICKS: u32 = 30;
const PBT_APMRESUMEAUTOMATIC: usize = 0x0012;
const PBT_APMSUSPEND: usize = 0x0004;
/// Battery refresh intervals offered in the menu, in minutes.
const INTERVALS: [(u32, &str); 5] = [(1, n_("1 minute")), (5, n_("5 minutes")), (10, n_("10 minutes")), (30, n_("30 minutes")), (60, n_("1 hour"))];
/// 30..34: menu ids 10 / 11 belong to ID_ICONS_MODE / ID_VERSIONS (issue #171).
const ID_INTERVAL_BASE: usize = 30;
const ID_ON_CHANGE: usize = 20;
const MIN_GRACE_SEC: u64 = 150;
const ID_EXIT: usize = 1;
const ID_REFRESH_DEVICES: usize = 2;
const ID_REFRESH_LEVELS: usize = 3;
const ID_CHECK_UPDATES: usize = 4;
const ID_REQUEST: usize = 5;
const ID_AUTOSTART: usize = 6;
const ID_AUTO_UPDATE: usize = 7;
const ID_BACKGROUND: usize = 8;
const ID_SILENT_UPDATE: usize = 9;
const ID_ICONS_MODE: usize = 10;
const ID_VERSIONS: usize = 11;
const ID_DASHBOARD: usize = 12;
const ID_COMPACT: usize = 13;
const ID_SYSTEM_STATS: usize = 14;
const ID_CPU_TEMPERATURE: usize = 15;
const ID_GPU_TEMPERATURE: usize = 16;
const ID_TEMPERATURE_CELSIUS: usize = 17;
const ID_TEMPERATURE_FAHRENHEIT: usize = 18;
const ID_SETTINGS: usize = 19;
const _: () = assert!(ID_INTERVAL_BASE > ID_ON_CHANGE && ID_INTERVAL_BASE + INTERVALS.len() <= ID_MONITOR_ALL, "menu ids overlap");
/// "Show widget on": all monitors, main monitor only, or ID_MONITOR_FIRST + i for one other monitor.
const ID_MONITOR_ALL: usize = 40;
const ID_MONITOR_MAIN: usize = 41;
const ID_MONITOR_FIRST: usize = 42;
const ID_MONITOR_GONE: usize = 73;
/// "Position on the taskbar": ID_POSITION_FIRST + i for POSITION_OFFSETS[i].
const ID_POSITION_FIRST: usize = 80;
/// 10 px further left / right (any value, not only the listed ones).
const ID_POSITION_LEFT: usize = 96;
const ID_POSITION_RIGHT: usize = 97;
/// "Widget position": next to the clock (right) or next to the taskbar icons (left).
const ID_SIDE_RIGHT: usize = 98;
const ID_SIDE_LEFT: usize = 99;
/// "Widget position: next to the icons": right after the task buttons, wherever they are.
const ID_SIDE_ICONS: usize = 118;
/// "Widget position: Before the icons" (centred taskbar icons only).
const ID_SIDE_BEFORE: usize = 119;
/// "Position on the taskbar: Change position": the widget follows the mouse until a click.
const ID_POSITION_MOVE: usize = 211;
/// "Mirror other widgets": every taskbar's widget alike, or each with its own place and order.
const ID_MIRRORING: usize = 212;
/// "Lock device positions": no dragging or moving the devices on the strip.
const ID_LOCK_ORDER: usize = 213;
/// "Charging animation" and "Ring style".
const ID_CHARGE_ANIM: usize = 214;
const ID_RING: usize = 215;
/// "Show connection icons": a small dongle / Bluetooth / Wi-Fi badge next to each device.
const ID_CONNECTION_ICONS: usize = 216;
/// "Colour by level": levels and ring arcs green / yellow / red.
const ID_LEVEL_COLORS: usize = 218;
/// "PlayStation battery over Bluetooth": off unless chosen (drivers/playstation.rs, #906).
const ID_PS_BLUETOOTH: usize = 219;
const ID_SOUND_TOGGLE: usize = 220;
const ID_SOUND_IMPORT: usize = 221;
const ID_SOUND_TEST: usize = 222;
const ID_SOUND_RESET: usize = 223;
const ID_SHOW_BAR: usize = 224;
const ID_SHOW_PERCENT: usize = 225;
const ID_CAPTIONS: usize = 226;
const ID_NETWORK_SPEED: usize = 227;
const ID_CPU_ADMIN: usize = 229;
const ID_TEMPERATURE_TEXT: usize = 228;
/// "Turn red from": the temperatures offered (°C), -1 = never. Menu ids from ID_HOT_FIRST on.
const HOT_CHOICES: [i32; 8] = [-1, 60, 65, 70, 75, 80, 85, 90];
const ID_HOT_FIRST: usize = 240;
const TEXT_SIZES: [(u32, &str); 5] = [
    (12, n_("Small (12 px)")),
    (13, n_("Normal (13 px)")),
    (14, n_("Medium (14 px)")),
    (15, n_("Large (15 px)")),
    (16, n_("Extra large (16 px)")),
];
const TEXT_SIZE_DEFAULT: u32 = 13;
const ID_TEXT_SIZE_FIRST: usize = 230;
const ID_TEXT_BOLD: usize = 236;
const ID_PAUSE_IN_GAMES: usize = 250;
const ID_CPU_REMOVE: usize = 251;
/// "Mouse DPI on the hover card".
const ID_MOUSE_DPI: usize = 252;
/// How long to keep the last known battery level of a sleeping/disconnected device, in hours (0 = driver default).
const KEEP_LEVEL_HOURS: [(u32, &str); 6] = [
    (0, n_("Driver default")),
    (1, n_("1 hour")),
    (6, n_("6 hours")),
    (24, n_("24 hours")),
    (48, n_("48 hours")),
    (168, n_("7 days")),
];
const KEEP_LEVEL_DEFAULT_HOURS: u32 = 0;
const ID_KEEP_LEVEL_BASE: usize = 260;

/// Widget positions (registry WidgetLeft): next to the clock, at the left end, right after the
/// taskbar icons, right before them (centred icons), or where it was put with the mouse.
const SIDE_RIGHT: u32 = 0;
const SIDE_LEFT: u32 = 1;
const SIDE_ICONS: u32 = 2;
const SIDE_BEFORE: u32 = 3;
const SIDE_FREE: u32 = 4;
/// "Help": the GitHub page and ID_HELP_RELEASE_FIRST + i for the latest releases.
const ID_HELP_GITHUB: usize = 200;
const ID_HELP_RELEASE_FIRST: usize = 201;
const HELP_RELEASES: usize = 5;
const ID_HELP_DISCORD: usize = 207;
/// The project's Discord server (a permanent invite).
const DISCORD_URL: &str = "https://discord.gg/aVp2E7a9tb";
/// "BatteryHub is free and will stay free": opens the page for a tip.
const ID_HELP_FREE: usize = 208;
const SUPPORT_URL: &str = "https://revolut.me/p2ps";
const SPEED_TEST_URL: &str = "https://speed.cloudflare.com/";
/// "Show the icon when no device is connected".
const ID_SHOW_EMPTY: usize = 210;
/// "Grey hover card": the card keeps its own grey instead of taking the taskbar's colour (#850).
const ID_GREY_CARD: usize = 217;
const POSITION_MAX: u32 = 1000;
const POSITION_OFFSETS: [u32; 11] = [0, 20, 40, 60, 80, 100, 120, 140, 160, 180, 200];
/// "Height on the taskbar": ID_HEIGHT_FIRST + i for HEIGHT_OFFSETS[i] (px, + = down).
const ID_HEIGHT_FIRST: usize = 100;
const ID_HEIGHT_CUSTOM: usize = 115;
const ID_HEIGHT_UP: usize = 116;
const ID_HEIGHT_DOWN: usize = 117;
const HEIGHT_MAX: i32 = 40;
const HEIGHT_OFFSETS: [i32; 7] = [-15, -10, -5, 0, 5, 10, 15];
/// "Language": Windows' language, create a new one, open the folder, or ID_LANG_FIRST + i.
const ID_LANG_AUTO: usize = 120;
/// The "Modify DPI" item of a DPI chip's right-click menu.
const ID_DPI_EDIT: usize = 119;
const ID_LANG_NEW: usize = 121;
const ID_LANG_FOLDER: usize = 122;
const ID_LANG_FIRST: usize = 130;
const ID_LANG_LAST: usize = 199;
const _: () = assert!(
    ID_POSITION_RIGHT < ID_HEIGHT_FIRST && ID_HEIGHT_DOWN < ID_DPI_EDIT && ID_DPI_EDIT < ID_LANG_AUTO && ID_HEIGHT_CUSTOM < ID_LANG_AUTO && ID_LANG_LAST < settings::MENU_BASE,
    "menu ids overlap"
);

pub const MAIN_CLASS: windows::core::PCWSTR = w!("BatteryHub.Taskbar.Main");
const STRIP_CLASS: windows::core::PCWSTR = w!("BatteryHub.Taskbar.Strip");
const SETTINGS_KEY: &str = batteryhub::install::TASKBAR.settings_key;
const OVERFLOW_NOTICE_SHOWN: &str = "TaskbarOverflowNoticeShown";
/// Folder name of this edition's data (%LOCALAPPDATA%\BatteryHub\Taskbar).
const EDITION: &str = batteryhub::install::TASKBAR.short;

/// BH_PROFILE (measurements only): time spent on the hover card, written to the debug log
/// (%TEMP%h2.log, with BH_DEBUG) each time the card closes.
mod prof {
    use std::sync::atomic::{AtomicU64, Ordering};
    pub static FRAMES: AtomicU64 = AtomicU64::new(0);
    pub static COMPOSE_US: AtomicU64 = AtomicU64::new(0);
    pub static PRESENT_US: AtomicU64 = AtomicU64::new(0);
    pub static RENDERS: AtomicU64 = AtomicU64::new(0);
    pub static RENDER_US: AtomicU64 = AtomicU64::new(0);
    pub fn add(c: &AtomicU64, v: u64) {
        c.fetch_add(v, Ordering::Relaxed);
    }
    pub fn report() {
        if std::env::var_os("BH_PROFILE").is_none() {
            return;
        }
        let g = |c: &AtomicU64| c.load(Ordering::Relaxed);
        let f = g(&FRAMES).max(1);
        super::dbg_log(&format!(
            "card profile: {} frames, compose {} us/frame, present {} us/frame, {} renders ({} us each)",
            g(&FRAMES),
            g(&COMPOSE_US) / f,
            g(&PRESENT_US) / f,
            g(&RENDERS),
            g(&RENDER_US) / g(&RENDERS).max(1)
        ));
    }
}

/// BH_DEMO (diagnostics and measurements only): two made-up devices on the strip, so the hover
/// card can be tried and measured without devices at hand. They are never written to the history.
fn demo_devices() -> Vec<DeviceStatus> {
    if std::env::var_os("BH_DEMO").is_none() {
        return Vec::new();
    }
    let dev = |key: &str, name: &str, kind: DeviceKind, percent: i32, charging: bool| DeviceStatus {
        key: key.into(),
        name: name.into(),
        via: "Demo (BH_DEMO)".into(),
        kind,
        percent,
        charging,
        ..Default::default()
    };
    vec![dev("demo:headset", "Demo headset", DeviceKind::Headset, 38, true), dev("demo:mouse", "Demo mouse with a longer name", DeviceKind::Mouse, 64, false)]
}

/// A dashboard window is open (it shows the history file, so that is kept current).
fn dashboard_open() -> bool {
    batteryhub::dashboard::any_open()
}

fn history_path() -> std::path::PathBuf {
    batteryhub::history::History::path(EDITION)
}

fn voice_data_dir() -> std::path::PathBuf {
    batteryhub::util::data_dir(EDITION)
}

/// A notification-area icon to show: device key, text in the icon, colour, level, tooltip.
type TrayIcon = (String, String, COLORREF, i32, String);

struct Tracked {
    status: DeviceStatus,
    seen: Instant,
    /// The name the device reports (status.name is the user's name for it, if it has one).
    reported: String,
}

impl Tracked {
    fn keep_after_missed_read(&mut self, present: bool, kept: bool, keep_hours: u32) -> bool {
        let age = self.seen.elapsed().as_secs();
        let status = &mut self.status;
        let missing = batteryhub::device::missing_device(status.hw, present, status.grace_sec, age, MIN_GRACE_SEC);
        let retained = retain_asleep_on_disconnect(status.hw, present, age, keep_hours, status.is_system(), status.key.starts_with("demo:"));
        status.awaiting_report = missing == Missing::Asleep && status.retry_on_silent_read && !status.asleep;
        if status.awaiting_report {
            return true;
        }
        match missing {
            Missing::Remove if !kept && !retained => false,
            Missing::Remove | Missing::Asleep => {
                status.asleep = true;
                true
            }
            Missing::Keep => true,
        }
    }
}

/// Ring power states, in the order the bolt colour moves through them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RingPower {
    Off,
    Charging,
    Full,
}

/// One ring animation: the state it came from, the state it is going to, and when it started.
#[derive(Clone, Copy)]
struct RingAnim {
    at: Instant,
    from: RingPower,
    to: RingPower,
}

/// Blend two COLORREFs (stored as 0x00BBGGRR) channel by channel.
fn mix_color(a: COLORREF, b: COLORREF, t: f32) -> COLORREF {
    let (ar, ag, ab) = split(a);
    let (br, bg, bb) = split(b);
    let mix = |x: u8, y: u8| -> u8 { (x as f32 + (y as f32 - x as f32) * t).round().clamp(0.0, 255.0) as u8 };
    rgb(mix(ar, br), mix(ag, bg), mix(ab, bb))
}

#[derive(Default)]
struct App {
    main: HWND,
    strip: HWND,
    taskbar: HWND,
    devices: BTreeMap<String, Tracked>,
    order: Vec<String>,
    polling: bool,
    loaded: bool,
    /// A refresh started from the menu: show the ↻ indicator until it finishes.
    manual: bool,
    /// "Refresh devices": forget every known device (no grace period) on the next result.
    forget: bool,
    /// Devices whose status line is saved for the dashboard this session: (name, kind, via).
    known_saved: HashMap<String, (String, u8, String)>,
    /// Whether the devices were enumerated at least once (the first read always enumerates).
    scanned: bool,
    /// The next poll was triggered by a device connecting / disconnecting: devices that are gone
    /// and have no sleep grace period disappear at once instead of after MIN_GRACE_SEC.
    devchange: bool,
    /// The main taskbar's widget: its render, hit ranges and animations.
    mv: View,
    /// The copies on other monitors (and the hidden ones kept ready), each rendered for its own
    /// taskbar: keyed by strip window.
    views: HashMap<isize, View>,
    /// Fonts for the other monitors' DPI scales (the main one's are `fonts`).
    fonts_more: Vec<Fonts>,
    /// Icon fonts of the ring style, per DPI scale.
    ring_fonts: Vec<(f32, HFONT)>,
    /// Strip the device being dragged belongs to.
    drag_on: HWND,
    /// Widget position (SIDE_*) and, for SIDE_FREE, its left edge (px at 100 %, from the
    /// taskbar's left end).
    side: u32,
    free_x: i32,
    /// "Mirror other widgets" (default on): every taskbar's widget has the main one's place and
    /// order. Off: each has its own (App.views[..].lay).
    mirroring: bool,
    /// "Lock device positions": the devices can't be dragged or moved.
    lock_order: bool,
    /// "Charging animation": a green light passes over charging devices (since charge_t0).
    charge_anim: bool,
    /// "Grey hover card" (#850).
    grey_card: bool,
    charge_t0: ChargeClock,
    /// "Colour by level": levels and ring arcs green / yellow / red (settings::LevelBand).
    level_colors: bool,
    /// "Ring style": each device as its icon inside a ring filled to its level.
    ring: bool,
    /// "Show battery percentage" turned off without the ring style.
    percent_off: bool,
    /// "Show battery percentage" turned on in the ring style.
    ring_percent: bool,
    /// Show battery level bar beside the icon/ring.
    show_bar: bool,
    /// "Captions for devices of the same kind" turned off.
    captions_off: bool,
    /// "Show the temperature beside the ring" turned off.
    temp_text_off: bool,
    /// "Turn red from" (°C): 0 = the usual `HOT_C`, -1 = never.
    hot_from: i32,
    /// Strip percentage text size in logical pixels; 0 = `TEXT_SIZE_DEFAULT`.
    text_size: u32,
    /// Bold strip percentage text.
    text_bold: bool,
    /// Ring power transitions: from which bolt colour to which, including 100% (blue) and unplug.
    ring_charge: HashMap<String, RingAnim>,
    /// Show a small connection badge (dongle, Bluetooth, Wi-Fi, cable) next to each device.
    connection_icons: bool,
    /// Toggling the badges: when it started and whether they are appearing (else disappearing).
    badge_at: Option<(Instant, bool)>,
    /// "Change position" running: (strip, where the mouse holds it, its layout before).
    moving: Option<(HWND, i32, Layout)>,
    /// Strip the right-click menu was opened on (its widget's settings are the ones changed).
    menu_on: HWND,
    /// Copies that lost their room during placement: they pop out (place_mirror_at).
    pop_out: RefCell<Vec<HWND>>,
    /// Consecutive ticks each taskbar has been short, before saying so (#609).
    short_ticks: HashMap<isize, u32>,
    overflow_notice_shown: bool,
    last_place: (RECT, RECT, i32),
    /// Main strip uses a topmost popup owned by `Shell_TrayWnd` (e.g. when Start11's SDTaskbar
    /// sits inside `Shell_TrayWnd` and fights child-window Z-order).
    strip_popup: bool,
    /// Main taskbar's notification area, to notice when it changes (see tray_probe).
    main_tray: RECT,
    /// Every copy on another monitor knows its place: the strips appear on all taskbars together.
    mirrors_ready: bool,
    /// Strips popping in or out (strip, start, leaving): copies on other monitors, and the main
    /// strip when the widget moves to or from another monitor. A copy that left is destroyed, the
    /// main strip hidden, once it has popped out.
    mirror_in: Vec<(HWND, Instant, bool)>,
    /// Hidden copies kept ready on taskbars that don't show the widget (taskbar, strip). A window
    /// created at the moment it is needed loses its first updates (its pop-in stalled, or it
    /// stayed blank), so a copy is made ahead of time and reused when the widget comes back.
    parked: Vec<(HWND, HWND)>,
    /// Hover tooltip (tracking tooltip owned by the main window) and what it shows right now.
    tip: HWND,
    /// Hover card (device, level, last 24 hours) and the levels it charts.
    card: HWND,
    card_anim: CardAnim,
    /// Rendered card contents of the last two devices shown (moving back and forth between two
    /// devices reuses them instead of drawing the text and chart again).
    card_cache: Vec<Rc<CardContent>>,
    /// The card's bitmap, kept while the card is open (one allocation, not one per frame).
    card_surface: Option<Surface>,
    /// Scratch buffers of the card's blur, kept while the card is open.
    blur_scratch: BlurScratch,
    /// Hour picked on the card's chart with the mouse (device key, time): its level and change
    /// are shown above the chart.
    card_scrub: Option<(String, u64)>,
    /// Top and bottom of the card's chart (card pixels), to map the mouse to a time.
    card_chart_y: (i32, i32),
    /// DPI chips of the card being rendered (taken into its CardContent), and the chip under the
    /// mouse (drawn highlighted).
    render_dpi_hits: Vec<DpiHit>,
    card_dpi_hover: Option<usize>,
    /// The chip menu or the in-place DPI editor is open: the card must not fade out then.
    card_menu: bool,
    /// Since when the mouse is on neither the strip nor the card: the card closes shortly after,
    /// so the mouse can move from the strip onto it.
    card_away: Option<Instant>,
    /// A card opened by a click: (device key, strip). Another click or the menu closes it; the
    /// mouse leaving both the strip and the card closes it only in the "Away" mode (#439).
    card_pinned: Option<(String, HWND)>,
    /// Which of the two ways above the pinned card uses (the default is "click elsewhere").
    card_dismiss: settings::CardDismiss,
    /// Mouse hook while a "click elsewhere" card is open.
    click_hook: Option<HHOOK>,
    /// The left button moved far enough to be a drag, not a click.
    drag_moved: bool,
    /// Fonts of the strip and the card for the current DPI scale.
    fonts: Option<Fonts>,
    history: batteryhub::history::History,
    history_writer: batteryhub::history::HistoryWriter,
    /// Last time the history was written.
    history_saved: Option<Instant>,
    history_pruned: Option<Instant>,
    tip_for: Option<usize>,
    tracking: bool,
    taskbar_created: u32,
    use_tray_space: bool,
    tray_space: tray_space::Reservation,
    /// (taskbar client height, DPI, light theme) the strip was last rendered for; a change (e.g.
    /// after leaving full screen, a DPI or theme change) triggers a fresh render.
    painted_for: (i32, u32, bool),
    /// Notification-area icons instead of the strip (the taskbar cannot host it right now).
    fallback: bool,
    /// The taskbar is on the left or right edge: the strip is a column (icon over level, devices
    /// stacked) above the notification area, and hit ranges are along y.
    vertical: bool,
    /// Consecutive seconds the strip could not be placed.
    fail_ticks: u32,
    /// Fallback icons: device key -> (icon id, icon handle).
    tray: BTreeMap<String, (u32, HICON)>,
    /// Last Bluetooth connection signature (connect / disconnect detection).
    bt_sig: u64,
    /// A device change arrived while a read was running: read again as soon as it finishes.
    pending_change: bool,
    /// A read was left out while a game was full screen: read once when it no longer is.
    poll_skipped: bool,
    /// Receivers / cables (vid, pid) whose device reported "off" in the last read.
    offline_hw: HashSet<(u16, u16)>,
    /// Light taskbar theme and the optional extra gap (TaskbarOffset), read once and again only
    /// when Windows reports a settings change - not from the registry every second.
    light: bool,
    offset: u32,
    /// Up / down shift of the widget in px (TaskbarOffsetY, + = down).
    offset_y: i32,
    /// The height shift gliding to offset_y: (shift it started from, when).
    y_glide: Option<(f32, Instant)>,
    /// The strip gliding to a new place (taskbar client coordinates): (from, to, when).
    glide: Option<(POINT, POINT, Instant)>,
    /// Copies on other monitors gliding to a new place (screen coordinates): (copy, from, to, when).
    mirror_glides: RefCell<Vec<(HWND, POINT, POINT, Instant)>>,
    /// Checks of the taskbar's left end left after a window opened or closed.
    left_probes: u8,
    /// The taskbar icons' alignment last seen (centred), to look at the items again when it changes.
    centred: Option<bool>,
    /// Per taskbar: whether the widget fits there without covering a task button (false: hidden
    /// there). Taskbars missing here have room as far as known.
    rooms: RefCell<HashMap<isize, bool>>,
    /// No taskbar the widget is shown on has room: the levels are notification-area icons.
    crowded: bool,
    /// Consecutive ticks with the opposite room answer, before switching modes (#609).
    crowded_ticks: u32,
    /// Since when the main widget has had no room.
    no_room_since: Option<Instant>,
    /// Devices whose last reading dropped to 0 % at once, not yet confirmed (see doubt_zero).
    zero_once: HashSet<String>,
    /// Phones with "Rising level means charging": (last level, charging as worked out, when the
    /// level last changed).
    rising: HashMap<String, (i32, bool, Instant)>,
    /// "SHELLHOOK" message: windows opening and closing.
    shell_msg: u32,
    /// Copies of the strip on the taskbars of other monitors ("Show widget on"): (taskbar, strip).
    mirrors: Vec<(HWND, HWND)>,
    /// Strip the tooltip belongs to (the main strip or a mirror).
    tip_on: HWND,
    /// Strip under the mouse: drawn with the taskbar's hover plate.
    hovered: HWND,
    hover_item: Option<usize>,
    /// "Show widget on": "all", "main" or the id of one other monitor (cached setting).
    choice: String,
    /// The widget is shown only on another monitor: the main taskbar's strip is hidden.
    primary_hidden: bool,
    /// Plate behind the widget for transparent taskbars (cached setting).
    background: bool,
    /// "Show as notification-area icons": Windows places and orders the icons (no strip).
    icons_mode: bool,
    /// "Widget position: left": next to the taskbar icons instead of the clock (horizontal taskbars).
    align_left: bool,
    /// With align_left: right after the last task button (also centred ones), not at the left end.
    after_icons: bool,
    /// "Show the icon when no device is connected" turned off: nothing on the strip then, and the
    /// app's own notification-area icon (APP_UID) holds the menu.
    hide_empty: bool,
    /// System readings enabled on the main taskbar (default off).
    sensor_sources: Sources,
    temperature_unit: TemperatureUnit,
    /// The latest sensor readings and their separate histories. Temperatures stay in °C.
    sensors: Vec<Sensor>,
    sensor_log: HashMap<String, VecDeque<i32>>,
    /// The network sensor's last five minutes of rates and byte counts.
    net_log: NetworkHistory,
    /// Counts the readings: an open sensor card is drawn again for each.
    sensor_seq: u64,
    /// Levels sliding to a new value: the digits (device -> text) and the rings (device -> share).
    digits: HashMap<String, Change<String>>,
    rings: HashMap<String, Change<f32>>,
    digit_values: HashMap<String, i32>,
    /// The sensors' widgets, one per taskbar that shows them: (taskbar, popup).
    sensor_strips: Vec<(HWND, HWND)>,
    /// Their places (registry key -> layout), read once.
    sensor_lays: RefCell<HashMap<String, Layout>>,
    /// Devices no shown widget has: left out of the strip's list altogether.
    pool_hidden: HashSet<String>,
    app_icon: Option<HICON>,
    compact: bool,
    /// Version the setup just updated from (shown once in "Update finished").
    updated_from: Option<String>,
    /// Names chosen with "Rename device" (device key -> name).
    names: std::collections::HashMap<String, String>,
    /// Connections joined into one device (#644): secondary key -> key that keeps the readings.
    merged: std::collections::HashMap<String, String>,
    /// Same-named pair found in the latest read, waiting for the one-time offer on the UI thread.
    duplicate_prompt: Option<(String, String)>,
    /// The devices' own settings as last read, and whether a frame of a level on its way is being
    /// drawn: only those frames use them as kept (nothing changes a setting in between).
    dev_looks: HashMap<String, DevLook>,
    level_frame: bool,
    /// When each popup widget was last drawn again just in case (see place_widget).
    redrawn: HashMap<isize, Instant>,
    /// Widgets drawn in the ring style (narrower) because their own style has no room, each with
    /// the moment it became so.
    squeezed: RefCell<HashMap<isize, Instant>>,
    /// Widgets that just changed between the two: they pop in once drawn (WM_RESQUEEZE).
    resqueezed: RefCell<Vec<HWND>>,
    /// Width a squeezed widget would have in the style the user chose.
    full_w: HashMap<isize, i32>,
    /// (strip's screen x, tries) to have a segmented taskbar take the strip in (#850).
    segment_tries: (i32, u32),
    /// Keys of the devices with "Keep on the taskbar when disconnected".
    kept: HashSet<String>,
    /// Hours to keep the last known battery level of a sleeping/disconnected device (0 = driver default).
    keep_hours: u32,
    /// Keys of the devices with "Show on the taskbar" turned off.
    hidden: HashSet<String>,
    /// Notification latch and the devices waiting for the shared tray notification icon.
    low_battery: alerts::Notifications,
    low_queue: VecDeque<String>,
    vibrations: alerts::Vibrations,
    voice_alerts: alerts::VoiceAlerts,
    voice_enabled: bool,
    alerts_suspended: bool,
    poll_alerts_valid: bool,
    /// Icon of the low-battery notification while it is shown.
    notify_icon: Option<HICON>,
    notify_uid: u32,
    /// Registered message: a device was renamed.
    names_msg: u32,
    /// Device order chosen by the user (dragged on the strip, or "Move left / right").
    saved_order: Vec<String>,
    /// Key of the device being dragged along the strip (left button held).
    drag: Option<String>,
    /// While dragging: the mouse along the strip, and where in the device it was grabbed.
    drag_at: i32,
    grab: i32,
    /// The order changed since the last render: devices slide from where they were drawn (handed
    /// to every widget at its next render).
    reordered: bool,
    /// When each device was last written as seen, and when unseen devices were last forgotten.
    seen_saved: std::collections::HashMap<String, u64>,
    forgot_at: u64,
    /// Items appearing on or leaving the strip, and the items of the last render (with the
    /// device as it was, so one that left can still pop out).
    presence: std::collections::HashMap<String, Presence>,
    shown: Vec<(String, Option<DeviceStatus>)>,
}

/// A device's own settings that drawing it needs (each a registry read).
#[derive(Clone)]
struct DevLook {
    threshold: i32,
    red_icon: bool,
    glow: bool,
    color: settings::IconColor,
    icon: Option<String>,
    buds: settings::BudsStyle,
}

/// One taskbar's widget: what it shows, where its devices are, and how they move. Every taskbar's
/// widget is rendered on its own, for that taskbar's DPI, height and orientation (a copy of the
/// main one's pixels came out at the wrong scale on a monitor with other scaling).
#[derive(Default)]
struct View {
    items: Vec<Item>,
    ring_width: Option<i32>,
    /// The last render (premultiplied), and the same on the hover plate.
    px: Vec<u32>,
    lit: Vec<u32>,
    size: SIZE,
    /// Ranges of the devices along the strip (x, or y on a vertical taskbar): (from, to, device index).
    hits: Vec<(i32, i32, usize)>,
    /// Where each device starts along the strip in the last render: its place, and where it was
    /// drawn (moving devices are drawn away from their place).
    starts: HashMap<String, i32>,
    drawn_at: HashMap<String, f32>,
    /// Devices sliding to a new place: distance still to go when it started, and when.
    slides: HashMap<String, (f32, Instant)>,
    /// The order changed since this widget's last render.
    reordered: bool,
    /// Length of the strip in the last render (width, or height on a vertical taskbar).
    strip_len: i32,
    /// DPI scale and orientation it was rendered for.
    scale: f32,
    vertical: bool,
    /// Its own place and order ("Mirror other widgets" off); None: the main widget's.
    lay: Option<Layout>,
    /// A sensors' widget: its items appearing or leaving, and those of its last render (the
    /// devices' widgets share the app's).
    shown: Vec<(String, Option<DeviceStatus>)>,
    presence: HashMap<String, Presence>,
}

/// Where a widget sits on its taskbar and in which order it shows the devices.
#[derive(Clone, Default, PartialEq)]
struct Layout {
    side: u32,
    /// Gap left of the notification area (px at 100 %), with SIDE_RIGHT.
    offset: u32,
    /// Up / down shift (px at 100 %, + = down).
    offset_y: i32,
    /// SIDE_FREE: left edge (px at 100 %) from the taskbar's left end.
    free_x: i32,
    /// The sensors' widget, dropped next to the devices' one (DOCK_*): it moves along with it.
    dock: u32,
    /// Saved device order.
    order: Vec<String>,
    /// Its own look, used with "Mirror other widgets" off.
    look: Look,
}

/// What a widget shows and how: the settings each taskbar has for itself with "Mirror other
/// widgets" off.
#[derive(Clone, Default, PartialEq, Debug)]
struct Look {
    ring: bool,
    compact: bool,
    background: bool,
    badges: bool,
    charge_anim: bool,
    sources: Sources,
    /// "Colour by level".
    level_colors: bool,
    percent_off: bool,
    ring_percent: bool,
    show_bar: bool,
    /// Devices and sensors with "Show on the taskbar" turned off.
    hidden: HashSet<String>,
}

/// The registry names of a look's switches.
const LOOK_VALUES: [&str; 13] = [
    "WidgetStyle", "CompactWidget", "WidgetBackground", "ConnectionIcons", "ChargingAnimation", "SystemStats", "LevelColors", "GpuTemperature",
    "HidePercent", "RingPercent", "ShowBar", "NetworkSpeed", "CpuTemperature",
];

impl Look {
    /// "Show battery percentage" as the style in use has it.
    fn percent(&self) -> bool {
        if self.ring { self.ring_percent } else { !self.percent_off }
    }

    fn switches(&self) -> [bool; 13] {
        [
            self.ring,
            self.compact,
            self.background,
            self.badges,
            self.charge_anim,
            self.sources.loads,
            self.level_colors,
            self.sources.gpu_temp,
            self.percent_off,
            self.ring_percent,
            self.show_bar,
            self.sources.net,
            self.sources.cpu_temp,
        ]
    }

    fn from_switches(
        [ring, compact, background, badges, charge_anim, loads, level_colors, gpu_temp, percent_off, ring_percent, show_bar, net, cpu_temp]: [bool; 13],
        hidden: HashSet<String>,
    ) -> Look {
        let sources = Sources { loads, cpu_temp, gpu_temp, net };
        Look { ring, compact, background, badges, charge_anim, sources, level_colors, percent_off, ring_percent, show_bar, hidden }
    }

    fn sensor_enabled(&self, status: &DeviceStatus) -> bool {
        match (status.kind, status.temp) {
            (DeviceKind::Cpu, Some(_)) => self.sources.cpu_temp,
            (DeviceKind::Gpu, Some(_)) => self.sources.gpu_temp,
            (DeviceKind::Network, _) => self.sources.net,
            _ => self.sources.loads,
        }
    }
}

/// The look saved for a widget under `key`; what it has not saved is the main widget's (`base`).
fn load_look(key: &str, base: &Look) -> Look {
    let main = base.switches();
    let switches = std::array::from_fn(|i| batteryhub::util::reg_get_dword(key, LOOK_VALUES[i]).map_or(main[i], |v| v != 0));
    let mut hidden = base.hidden.clone();
    for (device, hide) in settings::hidden_overrides(key) {
        if hide {
            hidden.insert(device);
        } else {
            hidden.remove(&device);
        }
    }
    Look::from_switches(switches, hidden)
}

/// Saves a widget's own look. Every device hidden in it or in the main widget (`also`) gets its
/// own value, so a later change of the main widget leaves this one as it is.
fn save_look(key: &str, look: &Look, also: &HashSet<String>) {
    if let Some(k) = batteryhub::install::create(batteryhub::install::HKCU, key) {
        for (name, on) in LOOK_VALUES.iter().zip(look.switches()) {
            k.set_dword(name, on as u32);
        }
    }
    for device in look.hidden.union(also) {
        settings::set_hidden_override(key, device, look.hidden.contains(device));
    }
}

/// Registry key of the widget on the monitor of taskbar `bar` (its own layout).
fn widget_key(bar: HWND) -> String {
    format!("{SETTINGS_KEY}\\Widgets\\{}", monitor_id(bar).replace(['\\', '/'], "#"))
}

/// The own layout saved for the widget on `bar`'s monitor, if there is one; `base` is the main
/// widget's look.
fn load_layout(bar: HWND, base: &Look) -> Option<Layout> {
    load_layout_at(&widget_key(bar), base)
}

/// The place and order saved under the registry key `key`.
fn load_layout_at(key: &str, base: &Look) -> Option<Layout> {
    let side = batteryhub::util::reg_get_dword(key, "WidgetLeft")?;
    Some(Layout {
        side,
        offset: batteryhub::util::reg_get_dword(key, "TaskbarOffset").unwrap_or(0),
        offset_y: batteryhub::util::reg_get_dword(key, "TaskbarOffsetY").unwrap_or(0) as i32,
        free_x: batteryhub::util::reg_get_dword(key, "WidgetFreeX").unwrap_or(0) as i32,
        dock: batteryhub::util::reg_get_dword(key, "WidgetDock").unwrap_or(0),
        order: settings::order(key),
        look: load_look(key, base),
    })
}

fn save_layout(key: &str, lay: &Layout) {
    if let Some(k) = batteryhub::install::create(batteryhub::install::HKCU, key) {
        k.set_dword("WidgetLeft", lay.side);
        k.set_dword("TaskbarOffset", lay.offset);
        k.set_dword("TaskbarOffsetY", lay.offset_y as u32);
        k.set_dword("WidgetFreeX", lay.free_x as u32);
        k.set_dword("WidgetDock", lay.dock);
    }
}

/// Windows 11 taskbar icons are centred (Settings > Personalization > Taskbar > Taskbar
/// behaviors > Taskbar alignment; centred unless set to left).
fn taskbar_centred() -> bool {
    thread_local!(static SEEN: LastSeen = const { Cell::new(None) });
    recently(&SEEN, || batteryhub::util::reg_get_dword(r"Software\Microsoft\Windows\CurrentVersion\Explorer\Advanced", "TaskbarAl").is_none_or(|v| v != 0))
}

/// A taskbar setting and when it was read.
type LastSeen = Cell<Option<(Instant, bool)>>;
/// Shorter than the placement tick, so every tick reads anew.
const SEEN_FRESH: std::time::Duration = std::time::Duration::from_millis(900);

/// The placement tick asks for the taskbar's settings several times over (a registry read, or a
/// question to Explorer): read once, then answered from `cell` for SEEN_FRESH.
fn recently(cell: &'static std::thread::LocalKey<LastSeen>, read: impl FnOnce() -> bool) -> bool {
    if let Some((at, value)) = cell.get()
        && at.elapsed() < SEEN_FRESH
    {
        return value;
    }
    let value = read();
    cell.set(Some((Instant::now(), value)));
    value
}

/// Start of the charging animation's clock.
struct ChargeClock(Instant);

impl Default for ChargeClock {
    fn default() -> Self {
        ChargeClock(Instant::now())
    }
}

impl std::ops::Deref for ChargeClock {
    type Target = Instant;
    fn deref(&self) -> &Instant {
        &self.0
    }
}

/// What a widget is rendered for: its taskbar's DPI scale, orientation, and height (horizontal)
/// or width (vertical).
#[derive(Clone, Copy)]
struct Target {
    s: f32,
    vertical: bool,
    extent: i32,
    /// Up / down shift drawn now (px at 100 %).
    shift_y: f32,
}

thread_local! {
    static APP: RefCell<App> = RefCell::new(App::default());
    /// Receivers being read by the running quick read.
    static QUICK_IDS: RefCell<Vec<(u16, u16)>> = const { RefCell::new(Vec::new()) };
}

fn with_app<R>(f: impl FnOnce(&mut App) -> R) -> Option<R> {
    APP.with(|a| a.try_borrow_mut().ok().map(|mut a| f(&mut a)))
}

fn main() {
    unsafe {
        // The processor temperature's helper and its setup (see `cpuhelper.rs`).
        match std::env::args().nth(1).as_deref() {
            Some(batteryhub::cpuhelper::HELPER_ARG) => std::process::exit(batteryhub::cpuhelper::serve()),
            Some(batteryhub::cpuhelper::SETUP_ARG) => std::process::exit(batteryhub::cpuhelper::setup()),
            Some(batteryhub::cpuhelper::REMOVE_ARG) => std::process::exit(batteryhub::cpuhelper::remove()),
            _ => {}
        }
        batteryhub::i18n::set_language(&language_choice());
        // `--report`: only the "Request support for a device" window (also while BatteryHub runs).
        if std::env::args().any(|a| a == "--report") {
            let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            batteryhub::report_window::run_standalone();
            return;
        }
        // `--releases`: the Help menu's list, fetched in a process that ends right after.
        if std::env::args().any(|a| a == "--releases") {
            fetch_releases();
            return;
        }
        // `--update-check`: the automatic check, in a process that ends right after.
        if std::env::args().any(|a| a == "--update-check") {
            std::process::exit(update_check_code(&batteryhub::update::check()));
        }
        // `--listen VID:PID`: diagnostic recording of a device's HID reports (see listen.rs).
        let args: Vec<String> = std::env::args().collect();
        // `--dashboard <tab> <device>` / `--rename <device>`: windows opened from the device menu,
        // each in its own short-lived process.
        if let Some(i) = args.iter().position(|a| a == "--dashboard") {
            let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            batteryhub::dashboard::run_standalone(&args[i + 1..]);
            return;
        }
        if let Some(i) = args.iter().position(|a| a == "--rename") {
            let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            batteryhub::rename::run_standalone(&args[i + 1..]);
            return;
        }
        if let Some(i) = args.iter().position(|a| a == "--settings") {
            let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            batteryhub::settings_window::run_standalone(&args[i + 1..]);
            return;
        }
        if let Some(i) = args.iter().position(|a| a == "--listen") {
            batteryhub::listen::run(args.get(i + 1).map(|s| s.as_str()));
            return;
        }
        // One instance only (diagnostic runs with BH_DEBUG may start a second one for testing).
        // GetLastError must be read right after CreateMutexW: reading an environment variable that
        // is not set overwrites it (ERROR_ENVVAR_NOT_FOUND), which used to let every copy start.
        let _mutex = CreateMutexW(None, true, w!("Local\\BatteryHub.Taskbar"));
        let already_running = GetLastError() == ERROR_ALREADY_EXISTS;
        let second_ok = std::env::var_os("BH_DEBUG").is_some() || std::env::var_os("BH_SECOND_INSTANCE").is_some();
        if already_running && !second_ok {
            return;
        }
        watch_memory();
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        // No text input anywhere: skip loading the IME / text services framework.
        let _ = windows::Win32::UI::Input::Ime::ImmDisableIME(u32::MAX);

        let hinst = GetModuleHandleW(None).unwrap_or_default();
        let arrow = LoadCursorW(None, IDC_ARROW).unwrap_or_default();
        for (class, proc_) in
            [(MAIN_CLASS, main_proc as unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT), (STRIP_CLASS, strip_proc), (CARD_CLASS, card_proc)]
        {
            let wc = WNDCLASSEXW {
                cbSize: size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(proc_),
                hInstance: hinst.into(),
                hCursor: arrow,
                lpszClassName: class,
                ..Default::default()
            };
            RegisterClassExW(&wc);
        }
        let Ok(main) = CreateWindowExW(WS_EX_TOOLWINDOW, MAIN_CLASS, w!("BatteryHub Taskbar"), WS_POPUP, 0, 0, 0, 0, None, None, Some(hinst.into()), None)
        else {
            return;
        };
        let taskbar_created = RegisterWindowMessageW(w!("TaskbarCreated"));
        // Arrival / removal of any HID device (USB receivers, cables, Bluetooth HID links) is
        // reported to this window even though it is hidden.
        let mut filter = DEV_BROADCAST_DEVICEINTERFACE_W {
            dbcc_size: size_of::<DEV_BROADCAST_DEVICEINTERFACE_W>() as u32,
            dbcc_devicetype: DBT_DEVTYP_DEVICEINTERFACE.0,
            dbcc_classguid: windows::Win32::Devices::HumanInterfaceDevice::HidD_GetHidGuid(),
            ..Default::default()
        };
        let _ = RegisterDeviceNotificationW(HANDLE(main.0), &mut filter as *mut _ as *const c_void, DEVICE_NOTIFY_WINDOW_HANDLE);
        with_app(|a| {
            a.main = main;
            a.taskbar_created = taskbar_created;
            if RegisterShellHookWindow(main).as_bool() {
                a.shell_msg = RegisterWindowMessageW(w!("SHELLHOOK"));
            }
            a.refresh_settings();
            a.create_tooltip();
            a.history = batteryhub::history::History::load(EDITION, SETTINGS_KEY);
            a.names = settings::names(SETTINGS_KEY);
            a.merged = settings::merged_targets(SETTINGS_KEY);
            a.hidden = settings::hidden(SETTINGS_KEY);
            a.saved_order = settings::order(SETTINGS_KEY);
            a.names_msg = batteryhub::rename::names_changed_message();
            a.kept = settings::kept(SETTINGS_KEY);
            a.seed_kept();
            // BH_FORCE_FALLBACK (diagnostics): start with notification-area icons. Otherwise the
            // fallback is decided by tick() after FALLBACK_AFTER_TICKS, so a taskbar that is not
            // ready yet at sign-in does not make icons flash up for a second.
            if std::env::var_os("BH_FORCE_FALLBACK").is_some() || a.icons_mode {
                a.set_fallback(true);
            } else if a.ensure_strip() {
                // Copies for other monitors right away (not at the first timer tick), so the
                // widget appears on all taskbars together as soon as their places are known.
                a.sync_mirrors();
            }
            a.bt_sig = batteryhub::drivers::bluetooth::connection_signature();
            a.start_poll();
            batteryhub::sysmon::init(main, WM_SYS_DONE);
            a.sync_sensor_thread();
        });
        SetTimer(Some(main), TIMER_POLL, refresh_minutes() * 60_000, None);
        SetTimer(Some(main), TIMER_PLACE, 1000, None);
        // Copies hide over full-screen windows at once, not only at the next placement tick.
        let _ = windows::Win32::UI::Accessibility::SetWinEventHook(
            EVENT_SYSTEM_FOREGROUND,
            EVENT_SYSTEM_FOREGROUND,
            None,
            Some(foreground_changed),
            0,
            0,
            WINEVENT_OUTOFCONTEXT,
        );
        SetTimer(Some(main), TIMER_BTWATCH, 3000, None);
        SetTimer(Some(main), TIMER_QUICK, QUICK_MS, None);
        if auto_update() {
            SetTimer(Some(main), TIMER_AUTO_UPDATE, AUTO_UPDATE_DELAY_MS, None);
        }
        // The Help menu's latest releases, asked for now, so they are there the first time the
        // menu opens (not "Loading...").
        let _ = recent_releases();
        // Started by the setup after a new installation: say once that BatteryHub is free (people
        // were found selling it). Its own thread, so the strip keeps working while it is open.
        if batteryhub::util::reg_get_string(SETTINGS_KEY, "FreeNotice").is_some() {
            batteryhub::util::reg_delete_value(SETTINGS_KEY, "FreeNotice");
            std::thread::spawn(free_notice);
        }
        // Started by the setup after an update: say so once.
        if let Some(old) = batteryhub::util::reg_get_string(SETTINGS_KEY, "UpdatedFrom") {
            batteryhub::util::reg_delete_value(SETTINGS_KEY, "UpdatedFrom");
            if batteryhub::install::label_of(&old) != batteryhub::install::version_label() {
                with_app(|a| a.updated_from = Some(old));
                SetTimer(Some(main), TIMER_UPDATED, 2000, None);
            }
        }

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            // Tab / Enter / Esc in the "Request support for a device" window.
            if batteryhub::report_window::pre_translate(&msg) {
                continue;
            }
            // Enter saves / Esc closes the in-place DPI editor.
            if batteryhub::dpi_inline::pre_translate(&msg) {
                continue;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        with_app(|a| a.stop_watching_clicks());
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_history_change_waits_for_the_original_file_and_a_successful_save() {
        use batteryhub::history::{History, HistoryWriter, gap_limit, now_secs};
        use std::{fs, os::windows::fs::OpenOptionsExt};

        let edition = format!("Test-history-edit-{}", std::process::id());
        let path = History::path(&edition);
        let now = now_secs();
        let mut original = History::default();
        original.record("mouse", now, 80, false, false, gap_limit(1));
        original.save_to(&path).unwrap();
        let lock = || fs::OpenOptions::new().read(true).share_mode(0).open(&path).unwrap();
        let guard = lock();
        let mut history = History::load(&edition, r"Software\BatteryHubTestUnused");
        let mut writer = HistoryWriter::default();
        assert!(super::commit_history_edit(&mut history, &mut writer, &path, |_| panic!("edit ran while original file was unavailable")).is_err());
        drop(guard);
        history.recover(&path).unwrap();

        let guard = lock();
        let remove = |h: &mut History| { h.remove("mouse"); };
        assert!(super::commit_history_edit(&mut history, &mut writer, &path, remove).is_err());
        assert_eq!(history.latest("mouse").unwrap().level, 80);
        drop(guard);
        super::commit_history_edit(&mut history, &mut writer, &path, remove).unwrap();
        let saved = History::decode(&fs::read(&path).unwrap());
        fs::remove_file(&path).unwrap();
        fs::remove_dir(path.parent().unwrap()).unwrap();
        assert!(history.latest("mouse").is_none() && saved.latest("mouse").is_none());
    }

    #[test]
    fn hover_plate_stays_in_the_device_hit_range() {
        for vertical in [false, true] {
            let (w, h) = if vertical { (24, 64) } else { (64, 24) };
            let view = View {
                size: SIZE { cx: w, cy: h },
                px: vec![0; (w * h) as usize],
                hits: vec![(0, 32, 0), (32, 64, 1)],
                scale: 1.0, vertical, ..Default::default()
            };
            for index in [0, 1] {
                let pixels = lit_pixels(&view, Some(index), false);
                assert!(pixels.iter().any(|&p| p != 0));
                for (i, &p) in pixels.iter().enumerate() {
                    let coordinate = if vertical { i / w as usize } else { i % w as usize };
                    if coordinate / 32 != index { assert_eq!(p, 0); }
                }
            }
            assert!(lit_pixels(&view, None, false).is_empty());
        }
    }

    #[test]
    fn only_a_window_that_covers_its_monitor_counts_as_full_screen() {
        let screen = super::RECT { left: 0, top: 0, right: 1920, bottom: 1080 };
        assert!(super::covers(screen, screen));
        assert!(super::covers(super::RECT { left: -8, top: -8, right: 1928, bottom: 1088 }, screen));
        assert!(!super::covers(super::RECT { bottom: 1032, ..screen }, screen));
    }

    use super::*;

    #[test]
    fn a_seen_overflow_hint_is_not_scheduled_on_another_monitor() {
        let mut app = App::default();
        app.rooms.borrow_mut().extend([(1, false), (2, false)]);
        app.short_ticks.insert(1, ROOM_SAID_TICKS - 1);
        assert_eq!(app.overflow_notice_due(&[1, 2]), Some(1));
        app.overflow_notice_shown = true;
        app.short_ticks.insert(2, ROOM_SAID_TICKS - 1);
        assert_eq!(app.overflow_notice_due(&[1, 2]), None);
    }

    #[test]
    fn smooth3_averages_three_neighbours_and_keeps_the_ends() {
        assert_eq!(smooth3(&[0u64, 100, 0]), [25, 50, 25]);
        assert_eq!(smooth3(&[0i32, -8, 0]), [-2, -4, -2]);
        assert!(smooth3::<u64>(&[]).is_empty());
    }

    #[test]
    fn stored_releases() {
        let page = format!("https://github.com/{}/releases/tag/v2.2", batteryhub::update::REPO);
        let text = format!("2.2 {page}\n2.1 https://example.com/x\nnonsense\n");
        assert_eq!(parse_releases(&text), [("2.2".to_string(), page)]);
        assert!(parse_releases("").is_empty());
    }

    #[test]
    fn monitor_choice_uses_stable_identity() {
        let ids = [r"\\?\DISPLAY#AUO7EAD#4&123456#0&0#{monitor}".to_string(), r"\\?\DISPLAY#GSM5C7A#5&abcdef#0&0#{monitor}".to_string()];
        let primary = r"\\.\DISPLAY1";
        assert_eq!(find_monitor(primary, &ids, &ids[1]), Some(SelectedMonitor::Other(1)));
        // A MUX switch can change the instance part while the laptop panel keeps its model.
        assert_eq!(find_monitor(primary, &ids, r"\\?\DISPLAY#AUO7EAD#9&new-instance#0&0#{monitor}"), Some(SelectedMonitor::Other(0)));
        assert_eq!(find_monitor(primary, &ids, r"\\?\DISPLAY#UNKNOWN#4&123456#0&0#{monitor}"), None);
        assert_eq!(find_monitor(primary, &ids, r"\\.\DISPLAY9"), None);

        let fallback = [r"\\.\DISPLAY2".to_string()];
        assert_eq!(find_monitor(primary, &fallback, r"\\.\DISPLAY2"), Some(SelectedMonitor::Other(0)));
        let twins = [ids[0].clone(), r"\\?\DISPLAY#AUO7EAD#8&another-panel#0&0#{monitor}".to_string()];
        assert_eq!(find_monitor(primary, &twins, r"\\?\DISPLAY#AUO7EAD#9&new-instance#0&0#{monitor}"), None);
    }

    #[test]
    fn monitor_choice_follows_the_selected_display_when_it_becomes_primary() {
        let selected = r"\\?\DISPLAY#AUO7EAD#1&panel#{monitor}";
        let twin = r"\\?\DISPLAY#AUO7EAD#2&panel#{monitor}".to_string();
        let stale = r"\\?\DISPLAY#AUO7EAD#old&panel#{monitor}";
        let others = [twin];
        assert_eq!(find_monitor(selected, &others, selected), Some(SelectedMonitor::Main));
        assert_eq!(find_monitor(selected, &others, &others[0]), Some(SelectedMonitor::Other(0)));
        assert_eq!(find_monitor(selected, &others, stale), None);
        assert_eq!(find_monitor(selected, &[], stale), Some(SelectedMonitor::Main));
    }

    #[test]
    fn a_hidden_taskbar_reaches_outside_its_monitor() {
        let r = |left, top, right, bottom| RECT { left, top, right, bottom };
        let screen = r(-1080, -441, 0, 1479);
        assert!(!off_screen(r(-1080, 1431, 0, 1479), screen)); // shown
        assert!(off_screen(r(-1080, 1450, 0, 1498), screen)); // sliding
        assert!(off_screen(r(-1080, 1477, 0, 1525), screen)); // hidden, 2 px left
    }

    #[test]
    fn hidden_taskbar_edge_is_left_free() {
        let r = |left, top, right, bottom| RECT { left, top, right, bottom };
        // A bottom taskbar, shown and tucked away: the same rows of a full-height widget go.
        for y in [1032, 1078] {
            assert_eq!(reveal_clip(r(1500, y, 1600, y + 48), r(0, y, 1920, y + 48), 4), Some(r(0, 4, 100, 44)));
        }
        // A widget clear of both edges stays whole.
        assert_eq!(reveal_clip(r(1500, 1040, 1600, 1072), r(0, 1032, 1920, 1080), 4), None);
        // A vertical taskbar: the columns at its sides.
        assert_eq!(reveal_clip(r(0, 900, 62, 950), r(0, 0, 62, 1080), 4), Some(r(4, 0, 58, 50)));
    }

    #[test]
    fn same_name_offer_is_made_once_per_pair() {
        let keys = vec!["b".to_string(), "a".to_string(), "c".to_string()];
        assert_eq!(first_unasked_pair(&keys, |_, _| false), Some(("a".into(), "b".into())));
        assert_eq!(
            first_unasked_pair(&keys, |a, b| a == "a" && b == "b"),
            Some(("b".into(), "c".into()))
        );
        assert_eq!(first_unasked_pair(&keys, |_, _| true), None);
        assert_eq!(first_unasked_pair(&keys[..1], |_, _| false), None);
    }

    #[test]
    fn a_moving_device_level_repaints_every_widget() {
        let t0 = Instant::now();
        let mut rings = HashMap::new();
        ring_step(&mut rings, "sys:cpu", 0.1, t0);
        ring_step(&mut rings, "sys:cpu", 0.5, t0);
        ring_step(&mut rings, "mouse", 0.9, t0);
        assert!(only_sensors_move(&rings, t0));
        ring_step(&mut rings, "mouse", 0.8, t0);
        assert!(!only_sensors_move(&rings, t0));
        assert!(only_sensors_move(&rings, t0 + std::time::Duration::from_secs(1)));
    }

    #[test]
    fn a_changing_level_slides_only_what_changed() {
        // Two columns, two rows: the first column stays, the second one changes.
        let old = Mask { w: 2, h: 2, a: vec![9, 0, 9, 200] };
        let new = Mask { w: 2, h: 2, a: vec![9, 100, 9, 0] };
        assert_eq!(slide_mask(&old, &new, true, 0.0).a, old.a);
        assert_eq!(slide_mask(&old, &new, true, 1.0).a, new.a);
        // Half-way up: the old ink a row higher, the new one coming from below.
        assert_eq!(slide_mask(&old, &new, true, 0.5).a, vec![9, 100, 9, 50]);
        assert_eq!(slide_mask(&old, &new, false, 0.5).a, vec![9, 0, 9, 0]);

        let (mut rings, t0) = (HashMap::new(), Instant::now());
        assert_eq!(ring_step(&mut rings, "a", 0.5, t0), 0.5);
        assert_eq!(ring_step(&mut rings, "a", 0.9, t0), 0.5);
        let done = t0 + std::time::Duration::from_secs(1);
        assert_eq!(ring_step(&mut rings, "a", 0.9, done), 0.9);
        assert!(!rings["a"].going(done));
    }

    #[test]
    fn a_docked_widget_follows_the_devices() {
        let free = |dock| Layout { side: SIDE_FREE, dock, ..Default::default() };
        assert_eq!(dock_at((100, 190), (200, 300), 24), DOCK_BEFORE);
        assert_eq!(dock_at((310, 400), (200, 300), 24), DOCK_AFTER);
        assert_eq!(dock_at((10, 100), (200, 300), 24), 0);
        // The devices' widget grew or shrank: the docked one stays next to it.
        assert_eq!(clear_of_devices(100, 90, (150, 300), 4, &free(DOCK_BEFORE), 500), 56);
        assert_eq!(clear_of_devices(100, 90, (250, 300), 4, &free(DOCK_BEFORE), 500), 156);
        assert_eq!(clear_of_devices(100, 90, (200, 260), 4, &free(DOCK_AFTER), 500), 264);
        assert_eq!(clear_of_devices(100, 90, (300, 480), 4, &free(DOCK_AFTER), 500), 206);
        // Put elsewhere: only moved out of the way.
        assert_eq!(clear_of_devices(10, 90, (200, 300), 4, &free(0), 500), 10);
        assert_eq!(clear_of_devices(150, 90, (200, 300), 4, &free(0), 500), 106);
        assert_eq!(clear_of_devices(280, 90, (200, 300), 4, &free(0), 500), 304);
    }

    #[test]
    fn sensors_keep_clear_of_the_devices() {
        // Right side: left of the device widget; left side: right of it; apart: unchanged.
        assert_eq!(beside(900, 100, (880, 1000), 4, true), 776);
        assert_eq!(beside(6, 100, (6, 200), 4, false), 204);
        assert_eq!(beside(500, 100, (880, 1000), 4, true), 500);
    }

    #[test]
    fn a_look_keeps_its_switches_in_order() {
        let look = Look { compact: true, sources: Sources { loads: true, ..Default::default() }, ..Default::default() };
        assert_eq!(look.switches(), [false, true, false, false, false, true, false, false, false, false, false, false, false]);
        assert_eq!(Look::from_switches(look.switches(), HashSet::new()), look);
        let look = Look { level_colors: true, show_bar: true, sources: Sources { gpu_temp: true, ..Default::default() }, ..Default::default() };
        assert_eq!(look.switches(), [false, false, false, false, false, false, true, true, false, false, true, false, false]);
        assert_eq!(Look::from_switches(look.switches(), HashSet::new()), look);
    }

    #[test]
    fn temperature_switches_are_independent_of_loads_and_each_other() {
        let gpu = DeviceStatus { kind: DeviceKind::Gpu, temp: Some(50), ..Default::default() };
        let load = DeviceStatus { kind: DeviceKind::Cpu, percent: 20, ..Default::default() };
        let mut look = Look::default();
        assert!(!look.sensor_enabled(&gpu) && !look.sensor_enabled(&load));
        look.sources.gpu_temp = true;
        assert!(look.sensor_enabled(&gpu) && !look.sensor_enabled(&load));
        look.sources.loads = true;
        assert!(look.sensor_enabled(&gpu) && look.sensor_enabled(&load));
    }

    #[test]
    fn processor_readings_share_a_taskbar_row_when_both_are_visible() {
        let cpu_load_again = || DeviceStatus { key: "sys:cpu".into(), kind: DeviceKind::Cpu, percent: 5, ..Default::default() };
        let cpu_load = DeviceStatus { key: "sys:cpu".into(), kind: DeviceKind::Cpu, percent: 5, ..Default::default() };
        let gpu_load = DeviceStatus { key: "sys:gpu".into(), kind: DeviceKind::Gpu, percent: 8, ..Default::default() };
        let ram = DeviceStatus { key: "sys:ram".into(), kind: DeviceKind::Memory, percent: 60, ..Default::default() };
        let cpu_temp = DeviceStatus { key: "sys:cpu-temp".into(), kind: DeviceKind::Cpu, temp: Some(88), ..Default::default() };
        let gpu_temp = DeviceStatus { key: "sys:gpu-temp".into(), kind: DeviceKind::Gpu, temp: Some(55), ..Default::default() };
        let rows = sensor_rows(vec![gpu_load, ram.clone(), cpu_load, gpu_temp.clone(), cpu_temp.clone()], &[], false);
        assert_eq!(rows.iter().map(|s| s.key.as_str()).collect::<Vec<_>>(), ["sys:cpu", "sys:ram", "sys:gpu"]);
        assert_eq!(rows.iter().map(DeviceStatus::level).collect::<Vec<_>>(), ["5% 88 °C", "60%", "8% 55 °C"]);

        // Ring style keeps the temperature apart: a ring of its own beside the load's.
        let rows = sensor_rows(vec![cpu_load_again(), cpu_temp.clone()], &[], true);
        assert_eq!(rows.iter().map(|s| s.key.as_str()).collect::<Vec<_>>(), ["sys:cpu", "sys:cpu-temp"]);

        let rows = sensor_rows(vec![ram, gpu_temp, cpu_temp], &[], false);
        assert_eq!(rows.iter().map(|s| s.key.as_str()).collect::<Vec<_>>(), ["sys:cpu-temp", "sys:ram", "sys:gpu-temp"]);
        assert_eq!(rows[2].level_in(TemperatureUnit::Fahrenheit), "131 °F");
    }

    #[test]
    fn temperature_converts_to_fahrenheit_for_display() {
        let f = TemperatureUnit::Fahrenheit;
        for (celsius, label) in [(-40.0, "-40 °F"), (0.0, "32 °F"), (36.5, "98 °F"), (55.0, "131 °F"), (100.0, "212 °F")] {
            assert_eq!(f.display(celsius), label);
        }
        assert_eq!(TemperatureUnit::Celsius.display(55.0), "55 °C");
    }

    #[test]
    fn combined_readings_keep_their_size_as_the_digits_change() {
        for scale in [1.0, 1.5, 2.0] {
            for vertical in [false, true] {
                let mut app = App { ring: true, light: true, ..Default::default() };
                let mut reading = |percent, celsius, units| {
                    app.temperature_unit = units;
                    let d = DeviceStatus { key: "sys:cpu".into(), kind: DeviceKind::Cpu, percent, temp: Some(celsius), ..Default::default() };
                    let item = Item { key: d.key.clone(), dev: Some(d), vis: Some(0), f: 1.0, p: 1.0 };
                    let items = [item];
                    let pieces = app.pieces(&items, scale, vertical);
                    let mut view = View::default();
                    let extent = (48.0 * scale).round() as i32;
                    if vertical {
                        app.render_column(&mut view, &pieces, &items, extent, scale, false);
                    } else {
                        app.render_row(Some(&mut view), &pieces, &items, extent, scale, 0.0, false, 8.0);
                    }
                    (pieces.len(), view.size, view.hits)
                };
                let c = TemperatureUnit::Celsius;
                let before = reading(4, 81, c);
                assert_eq!(before.0, if vertical { 2 } else { 3 });
                assert_eq!(before, reading(9, 99, c));
                let hundreds = reading(4, 100, c);
                assert_eq!(hundreds, reading(9, 101, c));
                if !vertical {
                    assert!(hundreds.1.cx > before.1.cx);
                }
                let f = TemperatureUnit::Fahrenheit;
                assert_eq!(reading(10, 82, f), reading(99, 100, f));
            }
        }
    }

    #[test]
    fn combined_card_keeps_both_plots_when_temperature_units_change() {
        let mut app = App::default();
        app.sensor_log.insert("sys:gpu".into(), VecDeque::from([5, 12, 8]));
        app.sensor_log.insert("sys:gpu-temp".into(), VecDeque::from([88, 95, 91]));
        let gpu = DeviceStatus { key: "sys:gpu".into(), name: "GPU".into(), kind: DeviceKind::Gpu, percent: 8, temp: Some(91), ..Default::default() };
        app.ensure_fonts();
        let (width, height, celsius) = app.render_sensor_card(&gpu);
        app.temperature_unit = TemperatureUnit::Fahrenheit;
        let (w, h, fahrenheit) = app.render_sensor_card(&gpu);
        assert_eq!((width, height), (w, h));
        assert!(celsius != fahrenheit);
        let curve = |pixels: &[u32]| pixels.iter().enumerate().filter_map(|(i, &p)| (p == 0xff60cdff).then_some(i)).collect::<Vec<_>>();
        let celsius_curve = curve(&celsius);
        assert!(!celsius_curve.is_empty());
        assert!(celsius_curve.last().unwrap() - celsius_curve[0] > (width * 60) as usize);
        assert_eq!(celsius_curve, curve(&fahrenheit));
        assert_eq!(app.sensor_log["sys:gpu-temp"], VecDeque::from([88, 95, 91]));
    }

    #[test]
    fn hover_card_progress_bar_and_dpi_chips_have_antialiased_edges() {
        let (w, color) = (56, rgb(16, 125, 16));
        for (h, radius) in [(6, 3), (26, 5), (9, 5), (39, 8)] {
            let mut canvas = Canvas { w, h, px: vec![0; (w * h) as usize] };
            canvas.fill_rrect(0, 0, w, h, radius, color, 255);
            assert!(canvas.px.iter().any(|p| (1..255).contains(&(p >> 24))), "size {w} x {h}");
            for row in canvas.px.chunks_exact(w as usize) {
                assert_eq!(row[w as usize / 2], batteryhub::cardfx::premul(color, 255));
                assert!(row.iter().eq(row.iter().rev()));
            }
        }
    }

    #[test]
    fn hover_card_history_marker_has_antialiased_edges() {
        let mut canvas = Canvas { w: 13, h: 13, px: vec![0; 13 * 13] };
        canvas.disc(6, 6, 4, rgb(0, 102, 179));
        assert!(canvas.px.iter().any(|p| (1..255).contains(&(p >> 24))));
        assert_eq!(canvas.px[6 * 13 + 6] >> 24, 255);
        assert!(canvas.px.iter().eq(canvas.px.iter().rev()));
    }

    #[test]
    fn rings_are_tried_before_giving_up() {
        let never = || panic!("not asked");
        // Fits as chosen; otherwise only switch to rings if their measured width fits.
        assert_eq!(squeeze_step(true, false, true, never), Some((false, true)));
        assert_eq!(squeeze_step(true, false, false, || Some(true)), Some((true, true)));
        assert_eq!(squeeze_step(true, false, false, || Some(false)), Some((false, false)));
        assert_eq!(squeeze_step(true, false, false, || None), None);
        // As rings: fits or not; back as chosen once that fits.
        assert_eq!(squeeze_step(true, true, true, || Some(false)), Some((true, true)));
        assert_eq!(squeeze_step(true, true, false, || Some(false)), Some((true, false)));
        assert_eq!(squeeze_step(true, true, true, || Some(true)), Some((false, true)));
        assert_eq!(squeeze_step(true, true, true, || None), Some((true, true)));
        // Ring style already chosen: nothing narrower to try.
        assert_eq!(squeeze_step(false, false, false, never), Some((false, false)));
    }

    #[test]
    fn compact_levels_share_one_line() {
        // A mouse (tall icon) and a charging keyboard (short icon, a bolt beside its level).
        let pieces = [(Some(0), 20), (Some(0), 9), (Some(1), 12), (Some(1), 9), (Some(1), 13), (None, 30)];
        assert_eq!(compact_lines(&pieces), (20, 13));
        assert_eq!(compact_lines(&[(Some(0), 28)]), (0, 0));
    }

    #[test]
    fn card_takes_the_taskbar_colour_only_when_readable() {
        // Mostly the taskbar's blue, a few bright icon pixels.
        let mut px = vec![0x0020_3048u32; 20];
        px.extend([0x00FF_FFFF; 5]);
        assert_eq!(taskbar_tone(&px, false), Some(rgb(0x20, 0x30, 0x48)));
        assert_eq!(taskbar_tone(&px, true), None);
        assert_eq!(taskbar_tone(&[0; 4], false), None);
        assert_eq!(taskbar_tone(&[], true), None);
    }

    #[test]
    fn card_measurement_age_advances_until_a_fresh_reading() {
        let captured = 1_795_300_000;
        for (elapsed, text, next) in [
            (0, "just now", 90),
            (89, "just now", 1),
            (90, "measured 1 min ago", 30),
            (4 * 60 + 5, "measured 4 min ago", 55),
            (3599, "measured 59 min ago", 1),
            (3600, "measured 1 h ago", 3600),
            (2 * 3600, "measured 2 h ago", 3600),
            (48 * 3600 - 1, "measured 47 h ago", 1),
            (48 * 3600, "measured 2 d ago", 86_400),
        ] {
            assert_eq!(card_measurement_age(captured, captured + elapsed), (text.into(), next));
        }
        let awake = captured + 3600;
        assert_eq!(card_measurement_age(awake, awake), ("just now".into(), 90));
        assert_eq!(card_measurement_age(captured, captured - 60), ("just now".into(), 90));
    }

    #[test]
    fn card_measurement_fits_the_free_space_beside_the_level() {
        for scale in [1.0, 1.5, 2.0] {
            let px = |v: f32| (v * scale).round() as i32;
            let f = Fonts::new(scale, TEXT_SIZE_DEFAULT, false);
            let level = mask("100%", f.card_big, true);
            let room = px(300.0) - 2 * px(16.0) - level.w - px(12.0);
            for text in ["измерено 59 мин назад", "vor 59 Min. gemessen"] {
                let full = mask(text, f.card_small, true);
                let shown = card_age_mask(text, f.card_small, true, room).unwrap();
                assert_eq!(shown.w, full.w);
                assert!(shown.w <= room);

                let narrow = room / 2;
                let shortened = card_age_mask(text, f.card_small, true, narrow).unwrap();
                assert!(shortened.w <= narrow);
                assert!(shortened.w < full.w);
            }
            assert!(card_age_mask("just now", f.card_small, true, 0).is_none());
        }
    }

    #[test]
    fn a_connection_that_is_off_pairs_only_with_another_kind() {
        let c = |live, via: &str| (live, via.to_string());
        assert!(same_device_pair(&c(true, "USB"), &c(true, "USB")));
        assert!(same_device_pair(&c(true, "Bluetooth"), &c(false, "2.4 GHz receiver")));
        assert!(!same_device_pair(&c(true, "Bluetooth"), &c(false, "Bluetooth")));
        assert!(!same_device_pair(&c(false, "Bluetooth"), &c(false, "USB")));
    }

    #[test]
    fn stale_room_answer_is_forgotten_when_placement_is_skipped() {
        let app = App::default();
        app.rooms.borrow_mut().insert(42, false);
        app.forget_room(HWND(42 as *mut _));
        assert!(app.rooms.borrow().is_empty());
    }

    #[test]
    fn clicked_card_waits_for_a_click_by_default() {
        use settings::CardDismiss::{Away, OutsideClick};
        assert!(closes_when_away(false, OutsideClick)); // a hover card always follows the mouse
        assert!(closes_when_away(true, Away));
        assert!(!closes_when_away(true, OutsideClick));
    }

    #[test]
    fn clicked_away_card_survives_strip_reentry_and_closes_without_a_leave_message() {
        use std::time::Duration;

        let owner = unsafe {
            CreateWindowExW(WINDOW_EX_STYLE(0), w!("STATIC"), None, WS_POPUP, 0, 0, 0, 0, None, None, None, None)
        }.unwrap();
        let mut app = App { main: owner, card: owner, ..Default::default() };
        let strip = HWND(1 as *mut _);
        app.strip = strip;
        app.card_pinned = Some(("test:clicked-card".into(), strip));
        app.card_anim.visible = true;
        app.card_anim.showing = true;
        app.watch_card_dismissal(settings::CardDismiss::Away);

        let now = Instant::now();
        let delay = Duration::from_millis(CARD_AWAY_MS as u64);
        let elsewhere = HWND::default();
        app.away_step_at(elsewhere, now);
        app.hover(strip, 0, 0);
        app.away_step_at(strip, now + delay);
        app.away_step_at(owner, now + delay * 2);
        let stayed_open = app.card_anim.showing && app.card_away.is_none();
        let timer_survived_reentry = unsafe { KillTimer(Some(owner), TIMER_AWAY) }.is_ok();
        // The taskbar may vanish without delivering WM_MOUSELEAVE to the strip.
        app.away_step_at(elsewhere, now + delay * 3);
        let stayed_open_during_grace = app.card_anim.showing;
        app.away_step_at(elsewhere, now + delay * 4);
        let dismissed = !app.card_anim.showing && app.card_pinned.is_none();
        unsafe { DestroyWindow(owner) }.unwrap();
        assert!(stayed_open);
        assert!(timer_survived_reentry);
        assert!(stayed_open_during_grace);
        assert!(dismissed);
    }

    #[test]
    fn ring_and_bolt_turn_blue_once_full() {
        let dev = |percent, charging, full| DeviceStatus { percent, charging, full, ..Default::default() };
        for light in [false, true] {
            assert_eq!(App::ring_power_color(&dev(62, true, false), light), ui::charging_color(light));
            assert_eq!(App::ring_power_color(&dev(100, true, false), light), ui::full_color(light));
            assert_eq!(App::ring_power_color(&dev(100, true, true), light), ui::full_color(light));
        }
    }

    #[test]
    fn ring_colour_animates_charging_to_full_and_full_straight_to_normal() {
        let light = false;
        let base = rgb(255, 255, 255);
        let t0 = Instant::now();
        let half = t0 + std::time::Duration::from_millis(500);
        let mut app = App::default();
        let d = DeviceStatus { connected: true, percent: 100, charging: false, ..Default::default() };

        // Unplug from 100%: blue -> white, with no green stop on the way.
        app.ring_charge.insert("k".into(), RingAnim { at: t0, from: RingPower::Full, to: RingPower::Off });
        assert_eq!(app.ring_color("k", &d, light, base, t0, true), ui::full_color(light));
        let mid = app.ring_color("k", &d, light, base, half, true);
        let (r, _, b) = split(mid);
        assert!(b > 200 && r > 100, "expected a blue-to-white blend, got {mid:?}");
        assert_ne!(mid, ui::charging_color(light));
        let (open, _, animating) = app.ring_charge_state("k", false, 100, half);
        assert!(animating && open > 0.0 && open < 1.0);

        // Reaching 100% while still on power only fades green -> blue; the arc stays open.
        app.ring_charge.insert("k".into(), RingAnim { at: t0, from: RingPower::Charging, to: RingPower::Full });
        let (open, _, animating) = app.ring_charge_state("k", true, 100, half);
        assert!(animating);
        assert_eq!(open, 1.0);
        let mid = app.ring_color("k", &d, light, base, half, true);
        let (_, g, b) = split(mid);
        assert!(g > 150 && b > 150);
    }

    #[test]
    fn vertical_taskbar_column() {
        // Two devices (icon, level, bolt) and one (icon, level) in a 48 px wide column.
        let pieces = [(Some(0), 16, 16), (Some(0), 26, 14), (Some(0), 8, 11), (Some(1), 16, 16), (Some(1), 30, 14)];
        let (pos, h, hits) = column_layout(&pieces, 48, 8, 2, 12, 2);
        assert_eq!(pos[0], (16, 8, true)); // icon centred on its own line
        assert_eq!(pos[1].1, 8 + 16 + 2); // level on the next line
        assert!(pos[2].2 && pos[2].0 >= pos[1].0 + 26); // bolt beside the level (fits)
        assert!(pos.iter().all(|p| p.0 >= 0 && p.0 < 48));
        assert_eq!(hits.len(), 2);
        assert_eq!((hits[0].0, hits[1].1), (0, h)); // the rows cover the whole column
        assert_eq!(hits[0].1, hits[1].0); // and touch each other
        assert!(pos[3].1 > pos[1].1 + 14); // second device below the first
        // Too narrow for the bolt: it is left out instead of overflowing.
        let (pos, _, _) = column_layout(&pieces[..3], 32, 8, 2, 12, 2);
        assert!(!pos[2].2);
        // The "no devices" glyph alone.
        let (pos, h, hits) = column_layout(&[(None, 16, 16)], 40, 8, 2, 12, 2);
        assert_eq!((pos[0], h, hits.len()), ((12, 8, true), 32, 0));
    }

    #[test]
    fn connection_badges_are_icons_only() {
        let mark = |via: &str, name: &str, vid: Option<u16>| connection_badge(via, name, vid);
        assert_eq!(mark("Bluetooth LE", "PRO 2 LIGHTSPEED", Some(0x046D)), Some((GLYPH_BLUETOOTH, false)));
        assert_eq!(mark("Wi-Fi (2.4 GHz)", "Headset", None), Some((GLYPH_WIFI, false)));
        assert_eq!(mark("2.4 GHz receiver", "Headset", None), Some((GLYPH_WIFI, false)));
        assert_eq!(mark("USB cable", "PRO 2 LIGHTSPEED", Some(0x046D)), Some((GLYPH_USB, false)));
        assert_eq!(mark("HID", "Controller", None), Some((GLYPH_HID, false)));
        assert_eq!(mark("2.4 GHz receiver", "PRO 2 LIGHTSPEED", Some(0x046D)), Some((GLYPH_WIFI, true)));
        assert_eq!(mark("2.4 GHz receiver", "My mouse", Some(0x046D)), Some((GLYPH_WIFI, true))); // renamed too
        assert_eq!(mark("Logitech receiver", "G Pro", None), Some((GLYPH_WIFI, true)));
        assert_eq!(mark("something else", "Headset", None), None);
        let icon_font = make_font(10, 400, "Segoe Fluent Icons", "Segoe MDL2 Assets", 0);
        if !icon_font.0.is_null() {
            let wifi = mask(&GLYPH_WIFI.to_string(), icon_font, false);
            let bolt = bolt_mask((wifi.h as f32 * 0.9).round() as i32);
            let m = overlay_mask(&wifi, &bolt, (wifi.w - bolt.w) / 2, (wifi.h - bolt.h) / 2);
            unsafe {
                let _ = DeleteObject(HGDIOBJ(icon_font.0));
            }
            assert_eq!((m.w, m.h), (wifi.w, wifi.h)); // one icon, no extra line of text
            assert!(m.a.iter().any(|&a| a >= 200));
        }
    }

    #[test]
    fn ring_gap_opens_with_round_caps() {
        let icon = Mask { w: 1, h: 1, a: vec![255] };
        let (_, closed) = ring_masks(&icon, 28, 2.5, 100);
        let (_, open) = ring_masks_with(&icon, 28, 2.5, 1.0, RING_GAP, 1.0);
        assert_eq!(open.a.len(), 28 * 28);
        assert!(closed.a[2 * 28 + 14] > 128); // the top of the ring is there when closed
        assert_eq!(open.a[2 * 28 + 14], 0); // and gone when open
        assert!(open.a[14 * 28 + 26] > 128); // the rest stays fully charged
        assert!(open.a[5 * 28 + 21] > 0); // the end of the arc is rounded into the gap
    }

    #[test]
    fn ring_bolt_sits_in_the_top_gap() {
        let icon = Mask { w: 1, h: 1, a: vec![255] };
        let (base, open) = ring_masks_with(&icon, 28, 2.5, ring_fill_fraction(0.95, RING_GAP), RING_GAP, 1.0);
        assert!(base.a.iter().any(|&a| a > 0 && a < 128)); // the unfilled remainder stays faint but visible
        let bolt = ring_bolt_mask(&icon, 28, 2.5, RING_GAP, 1.0);
        let (mut x0, mut y0, mut x1, mut y1) = (28i32, 28i32, -1i32, -1i32);
        for y in 0..28 {
            for x in 0..28 {
                if bolt.a[y * 28 + x] > 8 {
                    (x0, y0, x1, y1) = (x0.min(x as i32), y0.min(y as i32), x1.max(x as i32), y1.max(y as i32));
                }
            }
        }
        assert!(x1 >= x0 && y1 >= y0);
        assert!(((x0 + x1 + 1) - 28).abs() <= 1); // centred on the ring's vertical axis
        assert!(y1 <= 6); // lifted 1 px into the top gap; the thinnest tip is clipped
        assert!(y1 < 10); // up in the top gap, not over the device icon in the middle
        assert_eq!(open.a[2 * 28 + 14], 0); // the top arc is gone
        assert!(open.a[14 * 28 + 25] > 128); // 95% still fills the rest of the ring
    }

    #[test]
    fn ring_at_30_percent_has_no_stray_cap_on_the_left() {
        let icon = Mask { w: 1, h: 1, a: vec![255] };
        let (_, arc) = ring_masks_with(&icon, 28, 2.5, ring_fill_fraction(0.30, RING_GAP), RING_GAP, 1.0);
        assert_eq!(arc.a[5 * 28 + 8], 0); // no bright pixels on the unfilled, left side
        assert!(arc.a[5 * 28 + 21] > 128); // the filled arc starts with a round cap
        assert!(arc.a[21 * 28 + 24] > 0); // and ends at 30% of the visible ring
    }

    #[test]
    fn ring_level_is_spread_over_the_visible_arc() {
        // With a 20% gap at the top, only 80% of the circle remains. 87% must fill 87% of that,
        // not 87% of the whole circle (which would cover 96% of what can be seen).
        let f = ring_fill_fraction(0.87, RING_GAP);
        assert!((f - (0.1 + 0.87 * 0.8)).abs() < 0.001);
        assert!((ring_fill_fraction(1.0, RING_GAP) - 0.9).abs() < 0.001);
        assert!((ring_fill_fraction(0.0, RING_GAP) - 0.1).abs() < 0.001);
        let icon = Mask { w: 1, h: 1, a: vec![255] };
        let (_, arc) = ring_masks_with(&icon, 28, 2.5, f, RING_GAP, 1.0);
        assert!(arc.a[14 * 28 + 25] > 128); // right-hand side is filled
        assert_eq!(arc.a[6 * 28 + 7], 0); // the left end is not: it reads as 87%, not 100%
    }

    /// A speaker on the strip at `percent`.
    fn speaker(percent: i32) -> DeviceStatus {
        DeviceStatus { key: "test:speaker".into(), name: "Speaker".into(), via: "Bluetooth".into(), kind: DeviceKind::Speaker, percent, ..Default::default() }
    }

    /// The strip's pieces for one device at 100 % scale.
    fn pieces_of(app: &mut App, d: DeviceStatus) -> Vec<Piece> {
        let item = Item { key: d.key.clone(), dev: Some(d), vis: Some(0), f: 1.0, p: 1.0 };
        app.pieces(&[item], 1.0, false)
    }

    #[test]
    fn one_percentage_is_the_lower_bud() {
        let buds = batteryhub::device::Buds { left: 90, right: 20, ..Default::default() };
        let d = DeviceStatus { kind: DeviceKind::Earbuds, percent: 55, buds: Some(buds), ..Default::default() };
        let one = lowest_bud(&d).unwrap();
        assert_eq!((one.percent, one.buds), (20, None));
        assert!(lowest_bud(&DeviceStatus { buds: Some(batteryhub::device::Buds { right: -1, ..buds }), ..d.clone() }).is_none());
        assert!(lowest_bud(&DeviceStatus { kind: DeviceKind::Mouse, ..d }).is_none());
    }

    #[test]
    fn earbuds_layouts_are_one_picture_that_fits_the_taskbar() {
        use settings::BudsStyle;
        let buds = batteryhub::device::Buds { left: 90, right: 20, left_charging: false, right_charging: false, case: None };
        let d = DeviceStatus { key: "test:buds".into(), kind: DeviceKind::Earbuds, percent: 20, buds: Some(buds), ..Default::default() };
        for ring in [false, true] {
            let mut app = App { ring, ..Default::default() };
            for (style, _) in &BudsStyle::ALL[1..] {
                let layers = app.buds_layers(&d, *style, (false, true), [None; 2], rgb(255, 255, 255), 1.0);
                let p = Piece::block(Some(0), &layers, 255, 0);
                assert!(p.whole && p.m.w > p.m.h && p.m.h <= 40, "{style:?} ring {ring}: {}x{}", p.m.w, p.m.h);
                if ring && *style == BudsStyle::Apart {
                    assert_eq!((p.m.w, p.m.h), (28 + 3 + 28, 28));
                }
            }
        }
        // Every layout of the menu looks its own in ring style too.
        let mut app = App { ring: true, ..Default::default() };
        let mut seen: Vec<Vec<u8>> = Vec::new();
        for (style, _) in &BudsStyle::ALL[1..4] {
            let layers = app.buds_layers(&d, *style, (false, true), [None; 2], rgb(255, 255, 255), 1.0);
            let a = Piece::block(Some(0), &layers, 255, 0).m.a;
            assert!(!seen.contains(&a), "{style:?}");
            seen.push(a);
        }
        let bare = Piece::block(Some(0), &app.buds_layers(&d, BudsStyle::Apart, (false, true), [None; 2], rgb(255, 255, 255), 1.0), 255, 0).m.w;
        app.ring_percent = true;
        assert!(Piece::block(Some(0), &app.buds_layers(&d, BudsStyle::Apart, (false, true), [None; 2], rgb(255, 255, 255), 1.0), 255, 0).m.w > bare);
        let icon = buds_mask(32, true, true);
        let (l, r) = (half_mask(&icon, false), half_mask(&icon, true));
        assert!(l.w > 4 && l.w <= 16 && (l.w - r.w).abs() <= 1);
    }

    #[test]
    fn level_colours_paint_the_number() {
        use settings::LevelBand::*;
        let white = rgb(255, 255, 255);
        let mut app = App::default();
        // Off (the default): as before.
        assert_eq!(pieces_of(&mut app, speaker(50))[1].color, white);
        app.level_colors = true;
        assert_eq!(pieces_of(&mut app, speaker(50))[1].color, ui::band_color(High, false));
        assert_eq!(pieces_of(&mut app, speaker(25))[1].color, ui::band_color(Mid, false));
        assert_eq!(pieces_of(&mut app, speaker(10))[1].color, ui::band_color(Low, false));
        // The icon keeps its colour.
        assert_eq!(pieces_of(&mut app, speaker(25))[0].color, white);
        // On power: the normal colour, and the green bolt.
        let p = pieces_of(&mut app, DeviceStatus { charging: true, ..speaker(25) });
        assert_eq!(p[1].color, white);
        assert_eq!(p.last().unwrap().color, ui::charging_color(false));
    }

    #[test]
    fn level_colours_paint_the_ring_arc_only() {
        let mut app = App { ring: true, level_colors: true, ..Default::default() };
        let p = pieces_of(&mut app, speaker(25));
        assert_eq!(p[0].second.as_ref().unwrap().1, ui::band_color(settings::LevelBand::Mid, false));
        assert_eq!(p[0].color, rgb(255, 255, 255));
        // On power the arc stays green.
        let p = pieces_of(&mut app, DeviceStatus { charging: true, ..speaker(25) });
        assert_eq!(p[0].second.as_ref().unwrap().1, ui::charging_color(false));
    }

    #[test]
    fn level_colours_give_each_bud_its_own() {
        use settings::LevelBand::*;
        let mut app = App { level_colors: true, ..Default::default() };
        let buds = batteryhub::device::Buds { left: 50, right: 10, ..Default::default() };
        let d = DeviceStatus { kind: DeviceKind::Earbuds, buds: Some(buds), ..speaker(10) };
        let p = pieces_of(&mut app, d);
        assert_eq!(p[1].color, ui::band_color(High, false));
        assert_eq!(p[1].second.as_ref().unwrap().1, ui::band_color(Low, false));
    }

    #[test]
    fn level_colours_leave_the_sensors_alone() {
        let mut app = App { level_colors: true, ..Default::default() };
        let cpu = DeviceStatus { kind: DeviceKind::Cpu, ..speaker(90) };
        assert_eq!(pieces_of(&mut app, cpu)[1].color, rgb(255, 255, 255));
    }

    #[test]
    fn ring_style_marks_an_unknown_level() {
        let mut app = App { ring: true, ..Default::default() };
        // On power too: still no bolt, arc or power colour.
        let on_power = DeviceStatus { charging: true, ..speaker(-1) };
        for d in [speaker(-1), on_power] {
            let p = pieces_of(&mut app, d);
            assert_eq!(p.len(), 2); // the ring and the "?", no bolt
            assert_eq!((p[0].m.w, p[0].m.h), (28, 28));
            let top = p[0].m.a[2 * 28 + 14];
            assert!(top > 0 && top < 128); // a closed, faint ring
            assert!(p[0].second.is_none()); // with nothing filled
            assert_eq!(p[0].color, rgb(255, 255, 255));
            let (_, _, text, _, _, _) = app.strip_fonts(1.0);
            let q = mask("?", text, false);
            assert!(q.a.iter().any(|&a| a > 0));
            assert_eq!(p[1].m.a, q.a);
        }
        // A coarse level is shown instead of the "?".
        let p = pieces_of(&mut app, DeviceStatus { level_text: "Low".into(), ..speaker(-1) });
        let (_, _, text, _, _, _) = app.strip_fonts(1.0);
        assert_eq!(p[1].m.a, mask("Low", text, false).a);
        // The connection mark follows, as it follows a known level's ring.
        app.connection_icons = true;
        let p = pieces_of(&mut app, speaker(-1));
        assert_eq!(p.len(), 3);
        assert_eq!((p[2].color, p[2].gap_after), (BADGE_GRAY, 0));
    }

    #[test]
    fn ring_style_fills_a_speaker_with_a_level() {
        let mut app = App { ring: true, ..Default::default() };
        for percent in [60, 100] {
            let p = pieces_of(&mut app, speaker(percent));
            assert_eq!(p.len(), 1);
            let (arc, _) = p[0].second.as_ref().unwrap();
            assert!(arc.a[14 * 28 + 25] > 128);
        }
    }

    #[test]
    fn temperatures_of_cpu_and_gpu_look_apart_and_turn_red_where_chosen() {
        let mut app = App::default();
        app.ensure_fonts();
        let (icons, _, _, _, caption, _) = app.strip_fonts(1.0);
        assert!(temperature_icon(DeviceKind::Cpu, icons, caption, false).a != temperature_icon(DeviceKind::Gpu, icons, caption, false).a);
        assert!(app.hot(80) && !app.hot(79));
        app.hot_from = 60;
        assert!(app.hot(60) && !app.hot(59));
        app.hot_from = -1;
        assert!(!app.hot(120));
        let cpu = DeviceStatus { key: "sys:cpu-temp".into(), kind: DeviceKind::Cpu, percent: -1, temp: Some(70), ..Default::default() };
        app.ring = true;
        let with_reading = pieces_of(&mut app, cpu.clone())[1].m.h;
        // Without the reading, only "CPU" stays beside the ring.
        app.temp_text_off = true;
        assert!(pieces_of(&mut app, cpu)[1].m.h < with_reading);
    }

    #[test]
    fn only_devices_sharing_a_kind_get_a_caption() {
        let item = |d: DeviceStatus| Item { key: d.key.clone(), dev: Some(d), vis: Some(0), f: 1.0, p: 1.0 };
        let named = |name: &str, kind| DeviceStatus { name: name.into(), kind, ..speaker(50) };
        let items = [item(named("Viper V2", DeviceKind::Mouse)), item(named("Speaker", DeviceKind::Speaker)), item(named("Viper V3", DeviceKind::Mouse))];
        let c = item_captions(&items);
        assert_eq!((c.len(), c[&0].as_str(), c[&2].as_str()), (2, "V2", "V3"));
        let icon = Mask { w: 4, h: 4, a: vec![255; 16] };
        let m = captioned(&icon, &Mask { w: 2, h: 2, a: vec![9; 4] });
        assert_eq!((m.w, m.h, m.a[0], m.a[15], m.a[5]), (4, 4, 255, 9, 0));
    }

    #[test]
    fn ring_bar_and_percent_compose_all_combinations() {
        let charging = DeviceStatus { charging: true, ..speaker(55) };
        let cases = [
            (false, true, false, 2),
            (true, false, false, 1),
            (true, true, false, 2),
            (false, true, true, 2),
            (false, false, true, 2),
            (true, true, true, 2),
            (true, false, true, 2),
            (false, false, false, 1),
        ];
        for (ring, show_percent, show_bar, expected_non_charging) in cases {
            let mut app = App { ring, percent_off: !show_percent, ring_percent: show_percent, show_bar, ..Default::default() };
            let p = pieces_of(&mut app, speaker(55));
            assert_eq!(p.len(), expected_non_charging, "ring={ring} pct={show_percent} bar={show_bar}");
            let mut view = View::default();
            let item = Item { key: "test:speaker".into(), dev: Some(speaker(55)), vis: Some(0), f: 1.0, p: 1.0 };
            app.render_row(Some(&mut view), &p, &[item], 48, 1.0, 0.0, false, 8.0);
            assert!(view.size.cx > 0 && view.size.cy == 48);

            let pc = pieces_of(&mut app, charging.clone());
            let expected_charging = if ring { expected_non_charging } else { expected_non_charging + 1 };
            assert_eq!(pc.len(), expected_charging, "charging ring={ring} pct={show_percent} bar={show_bar}");
        }
        let mut stacked = App { show_bar: true, ..Default::default() };
        let mut plain = App::default();
        assert!(pieces_of(&mut stacked, speaker(55))[1].m.h > pieces_of(&mut plain, speaker(55))[1].m.h);
    }

    #[test]
    fn unknown_level_without_ring_style_is_icon_and_question_mark() {
        let mut app = App::default();
        let p = pieces_of(&mut app, speaker(-1));
        assert_eq!(p.len(), 2);
        let (icons, _, text, _, _, _) = app.strip_fonts(1.0);
        assert_eq!(p[0].m.a, device_icon(&speaker(-1), icons, false).a);
        assert_eq!(p[1].m.a, mask("?", text, false).a);
    }

    #[test]
    fn vibration_poll_waits_for_game_exit_and_manual_refresh_can_still_request_a_read() {
        // A read already in flight lets us observe follow-up requests without querying hardware.
        let mut app = App { polling: true, ..Default::default() };
        app.poll_for_vibration(true);
        assert!(app.poll_skipped);
        assert!(!app.pending_change);

        assert!(app.game_pause(false));
        assert!(std::mem::take(&mut app.pending_change));
        assert!(!app.game_pause(false));
        assert!(!app.pending_change);

        app.poll_for_vibration(true);
        app.manual_refresh(true);
        assert!(app.manual && app.forget && app.pending_change);
    }

    #[test]
    fn quick_reads_watch_mchose_dock_charging_without_polling_every_mouse() {
        let mut app = App::default();
        let mut add = |key: &str, kind, hw, asleep| {
            app.devices.insert(key.into(), Tracked {
                status: DeviceStatus { key: key.into(), kind, hw, asleep, percent: 72, ..Default::default() },
                seen: Instant::now(), reported: String::new(),
            });
        };
        add("a7", DeviceKind::Mouse, Some((0x3837, 0x1018)), false);
        add("other", DeviceKind::Mouse, Some((0x1234, 0x5678)), false);
        add("same-pid-other-vendor", DeviceKind::Mouse, Some((0x1234, 0x1018)), false);
        add("headset", DeviceKind::Headset, Some((0x0951, 0x173F)), false);
        add("sleeping", DeviceKind::Mouse, Some((0x1234, 0x0001)), true);
        add("bluetooth", DeviceKind::Mouse, None, false);
        app.offline_hw.insert((0x1234, 0x0002));
        let expected: HashSet<_> = [(0x3837, 0x1018), (0x0951, 0x173F), (0x1234, 0x0001), (0x1234, 0x0002)].into();
        assert_eq!(app.quick_hardware(), expected);
        // Plugging in and unplugging changes the same receiver's status, not its eligibility.
        app.devices.get_mut("a7").unwrap().status.charging = true;
        assert_eq!(app.quick_hardware(), expected);
    }

    #[test]
    fn a_missed_push_report_keeps_the_last_measurement_and_retries() {
        let mut app = App { forgot_at: batteryhub::history::now_secs(), ..Default::default() };
        let hw = (0x24AE, 0x1464);
        let key = "demo:rapoo";
        let seen = Instant::now();
        let reading = DeviceStatus {
            key: key.into(),
            kind: DeviceKind::Mouse,
            hw: Some(hw),
            percent: 74,
            measured_at: Some(42),
            grace_sec: 1800,
            retry_on_silent_read: true,
            ..Default::default()
        };
        app.devices.insert(key.into(), Tracked { status: reading.clone(), seen, reported: String::new() });
        assert!(app.quick_hardware().is_empty());

        let tracked = app.devices.get_mut(key).unwrap();
        assert!(tracked.keep_after_missed_read(true, false, 0));
        assert!(!tracked.status.asleep);
        assert!(tracked.status.awaiting_report);
        assert!(!tracked.status.has_live_state());
        assert_eq!((tracked.status.percent, tracked.status.measured_at, tracked.seen), (74, Some(42), seen));
        assert!(tip_of(&tracked.status, TemperatureUnit::default()).contains(&tr(AWAITING_REPORT_LABEL)));
        assert_eq!(app.quick_hardware(), HashSet::from([hw]));

        let next = DeviceStatus { percent: 73, measured_at: Some(43), ..reading };
        app.on_quick_result(vec![next], &[hw]);
        let tracked = app.devices.get_mut(key).unwrap();
        assert_eq!((tracked.status.percent, tracked.status.measured_at), (73, Some(43)));
        assert!(tracked.status.has_live_state());
        assert!(!tracked.keep_after_missed_read(false, false, 0));
        assert!(app.quick_hardware().is_empty());
    }

    #[test]
    fn a_quick_read_keeps_the_other_connection_of_a_joined_device() {
        let receiver = Some((1, 2));
        let reading = |hw, connected, percent| DeviceStatus { key: "bt".into(), hw, connected, percent, ..Default::default() };
        let mut app = App { merged: [("usb".to_string(), "bt".to_string())].into(), ..Default::default() };
        let show = |app: &mut App, s: DeviceStatus| {
            app.devices.insert("bt".into(), Tracked { status: s, seen: Instant::now(), reported: String::new() });
        };
        let quick = |app: &mut App, s: DeviceStatus| {
            let mut fresh = vec![s];
            app.keep_other_connections(&mut fresh);
            fresh.len()
        };
        // Shown over Bluetooth: the receiver that is off says nothing about it.
        show(&mut app, reading(None, true, 50));
        assert_eq!(quick(&mut app, reading(receiver, false, -1)), 0);
        assert_eq!(quick(&mut app, reading(receiver, true, -1)), 0);
        assert_eq!(quick(&mut app, reading(receiver, true, 60)), 1);
        assert!(!app.pending_change);
        // Shown through the receiver: it counts, and going off asks for a full read.
        show(&mut app, reading(receiver, true, 60));
        assert_eq!(quick(&mut app, reading(receiver, false, -1)), 1);
        assert!(app.pending_change);
    }

    #[test]
    fn a_custom_icon_keeps_its_shape_and_is_dimmed_once() {
        use batteryhub::custom_icon::Sprite;
        // One opaque pixel, one clear one.
        let sprite = Sprite { w: 2, h: 1, px: vec![0xFFFF_0000, 0] };
        let p = rgba_piece(None, sprite.clone(), rgb(255, 255, 255), 120, 0);
        assert_eq!(p.m.a, [255, 0]); // the glow follows the image, not its square
        assert_eq!((p.color, p.alpha), (rgb(255, 255, 255), 120));
        let (base, arc) = ring_masks_with(&ring_centre(2, 1), 28, 2.5, 1.0, 0.0, 1.0);
        let px = compose_ring(&base, &arc, &sprite, rgb(255, 255, 255), rgb(0, 255, 0));
        assert_eq!(px[14 * 28 + 25], 0xFF00_FF00); // the filled ring, fully opaque
        // The 2 x 1 image sits at (13, 13): its clear pixel shows nothing behind it (#967).
        assert_eq!((px[13 * 28 + 13], px[13 * 28 + 14]), (0xFFFF_0000, 0));
    }

    #[test]
    fn unknown_level_starts_no_ring_animation() {
        let mut app = App { ring: true, ..Default::default() };
        let charging = |percent| DeviceStatus { charging: true, ..speaker(percent) };
        app.track_ring_power(&charging(-1), Instant::now());
        assert!(app.ring_charge.is_empty());
        app.track_ring_power(&charging(50), Instant::now());
        assert_eq!(app.ring_charge.len(), 1);
        // The level gets lost while an animation runs: it is dropped.
        app.track_ring_power(&charging(-1), Instant::now());
        assert!(app.ring_charge.is_empty());
    }

    #[test]
    fn badge_toggle_animates_in_both_directions() {
        assert_eq!(badge_progress(0.0, true), 0.0);
        assert_eq!(badge_progress(BADGE_MS, true), 1.0);
        assert_eq!(badge_progress(0.0, false), 1.0);
        assert_eq!(badge_progress(BADGE_MS, false), 0.0);
        assert!((badge_progress(BADGE_MS / 2.0, true) - 0.5).abs() < 0.001);
        assert!((badge_progress(BADGE_MS / 2.0, false) - 0.5).abs() < 0.001);
        assert_eq!(badge_progress(BADGE_MS * 2.0, true), 1.0);
    }

    #[test]
    fn widgets_push_the_strip_left() {
        // Free spot: unchanged.
        assert_eq!(shift_left_of(1500, 100, 4, &[(1300, 1400)]), 1500);
        // Overlaps a meter at 1550..1650: moves left of it.
        assert_eq!(shift_left_of(1560, 100, 4, &[(1550, 1650)]), 1446);
        // Two widgets side by side: ends left of both.
        assert_eq!(shift_left_of(1560, 100, 4, &[(1550, 1650), (1400, 1500)]), 1296);
    }

    /// A Windows 11 taskbar with its icons on the left (Start, task view, 12 task buttons up to
    /// `buttons_end`) and the weather button next to the notification area, which starts at 1598:
    /// the items UI Automation reported on such a taskbar, the weather button's parts included.
    fn left_aligned_bar(buttons_end: i32) -> Vec<(i32, i32)> {
        let mut v: Vec<(i32, i32)> = (0..buttons_end / 44).map(|i| (i * 44, i * 44 + 44)).collect();
        v.extend([(1434, 1586), (1442, 1578), (1442, 1578), (1445, 1469), (1477, 1502), (1477, 1523)]);
        v
    }

    #[test]
    fn taskbar_items_push_the_strip_left_of_them() {
        // 179 px wide, 2 px from the notification area: over the weather button (1434..1586).
        // Plenty of room between the task buttons (to 616) and it: sits right left of it.
        assert_eq!(clear_spot(1417, 179, 4, &left_aligned_bar(616), 616 + 4), 1434 - 4 - 179);
    }

    #[test]
    fn a_free_spot_is_kept() {
        assert_eq!(clear_spot(1200, 179, 4, &left_aligned_bar(616), 616 + 4), 1200);
    }

    #[test]
    fn the_strip_never_jumps_over_the_task_buttons() {
        // The task buttons reach 1320: left of the weather button there are only 114 px. Moving
        // further would put it among or before the task buttons, so it stays (no room there).
        assert_eq!(clear_spot(1417, 179, 4, &left_aligned_bar(1320), 1320 + 4), 1417);
    }

    #[test]
    fn a_new_taskbar_alignment_is_noticed_once() {
        let mut last = None;
        // The first look only learns it.
        assert!(!alignment_changed(&mut last, true));
        assert!(!alignment_changed(&mut last, true));
        // Centred -> left, then left -> centred.
        assert!(alignment_changed(&mut last, false));
        assert!(!alignment_changed(&mut last, false));
        assert!(alignment_changed(&mut last, true));
    }

    #[test]
    fn the_strip_never_jumps_over_centred_task_buttons() {
        // Centred Windows 11 taskbar: the weather button at the left end, 22 centred items up to
        // 1440. The strip next to the clock (1417..1596) overlaps them: it stays (rings next).
        let mut items = vec![(12, 160)];
        items.extend((0..22).map(|i| (472 + i * 44, 516 + i * 44)));
        let floor = batteryhub::tray_probe::task_buttons_end(&items, 0, 48, true) + 4;
        assert_eq!(clear_spot(1417, 179, 4, &items, floor), 1417);
        // The rings (128 px, from 1468) are clear of them as they are.
        assert_eq!(clear_spot(1468, 128, 4, &items, floor), 1468);
    }

    #[test]
    fn the_narrower_ring_style_fits_where_the_full_one_does_not() {
        // Task buttons to 1276: the 158 px left of the weather button are too few for 179 px,
        // enough for the 128 px rings.
        assert_eq!(clear_spot(1417, 179, 4, &left_aligned_bar(1276), 1276 + 4), 1417);
        assert_eq!(clear_spot(1598 - 128 - 2, 128, 4, &left_aligned_bar(1276), 1276 + 4), 1434 - 4 - 128);
    }

    #[test]
    fn earbuds_icon_greys_the_bud_that_is_not_reported() {
        let both = buds_mask(32, true, true);
        let right_only = buds_mask(32, false, true);
        let sum = |m: &Mask, left: bool| -> u32 {
            (0..m.h).flat_map(|y| (0..m.w).map(move |x| (x, y))).filter(|(x, _)| (x * 2 < m.w) == left).map(|(x, y)| m.a[(y * m.w + x) as usize] as u32).sum()
        };
        assert!(sum(&both, true) > 1000 && sum(&both, false) > 1000);
        assert_eq!(sum(&right_only, false), sum(&both, false));
        assert!(sum(&right_only, true) * 2 < sum(&both, true));
        if let Some(path) = std::env::var_os("BH_DUMP_BUDS") {
            // Big preview for a look: both buds over the right one alone.
            let m = buds_mask(96, true, true);
            let r = buds_mask(96, false, true);
            let mut out = format!(
                "P2
{} {}
255
",
                m.w,
                m.h * 2
            );
            for a in m.a.iter().chain(r.a.iter()) {
                out.push_str(&format!("{} ", 255 - a));
            }
            std::fs::write(path, out).unwrap();
        }
    }

    #[test]
    fn drawn_texts_are_kept_until_the_fonts_go() {
        let fonts = Fonts::new(1.0, TEXT_SIZE_DEFAULT, false);
        let (mut drawn, key) = (0, (fonts.text.0 as isize, false, "42%".to_string()));
        for _ in 0..3 {
            let m = cached_mask(key.clone(), || {
                drawn += 1;
                draw_mask("42%", fonts.text, false)
            });
            assert_eq!(m.a, mask("42%", fonts.text, false).a);
        }
        assert_eq!(drawn, 1);
        // The cache never grows past its limit.
        for i in 0..2000 {
            mask(&format!("{i}%"), fonts.text, false);
        }
        MASKS.with(|c| assert!(c.borrow().1 <= MASK_CACHE_BYTES));
        drop(fonts);
        MASKS.with(|c| assert!(c.borrow().0.is_empty()));
    }

    #[test]
    fn keep_last_level_duration_covers_sleep_and_disconnects() {
        let rx = Some((0x373B, 0x11D9));
        // Sleeping 2.4 GHz mouse on a plugged receiver stays retained for 24h, expires at 24h.
        assert!(retain_asleep_on_disconnect(rx, true, 23 * 3600, 24, false, false));
        assert!(!retain_asleep_on_disconnect(rx, true, 24 * 3600, 24, false, false));
        // Unplugged USB receiver/cable is still removed immediately.
        assert!(!retain_asleep_on_disconnect(rx, false, 10, 24, false, false));
        // Bluetooth/BLE devices without a USB receiver stay retained for the configured duration.
        assert!(retain_asleep_on_disconnect(None, false, 47 * 3600, 48, false, false));
        assert!(retain_asleep_on_disconnect(None, false, 6 * 86_400, 168, false, false));
        // Driver default (0), system sensors, and demo devices are never retained here.
        assert!(!retain_asleep_on_disconnect(None, false, 10, 0, false, false));
        assert!(!retain_asleep_on_disconnect(None, false, 10, 24, true, false));
        assert!(!retain_asleep_on_disconnect(None, false, 10, 24, false, true));
    }
}
