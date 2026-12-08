//! Dedicated Settings window: replaces the deeply nested right-click submenus (Widget, Temperature,
//! per-device options, New-device defaults, Low-battery sound, Language, Updates) with a Windows 11
//! sidebar settings window built on `crate::gui`.
//!
//! Runs as its own short-lived process (`batteryhub-taskbar.exe --settings [section] [device]`),
//! identical in lifecycle to `--dashboard` and `--rename`: the resident taskbar process keeps its
//! sub-1.5 MB footprint and has nothing to free once the Settings window closes. Every change is
//! sent to `BatteryHub.Taskbar.Main` over `WM_COPYDATA` so the resident process applies it with its
//! single source of truth (animations, per-monitor layouts, timers, UAC helpers) and pushes back a
//! fresh state snapshot.
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::time::Instant;

use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{
    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CreateWaitableTimerExW, CreateWaitableTimerW, SetWaitableTimer, TIMER_ALL_ACCESS,
};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    ReleaseCapture, SetCapture, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, VK_DOWN, VK_ESCAPE, VK_RETURN, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{HSTRING, PCWSTR, w};

use crate::dashboard::{decode_status, encode_status};
use crate::device::{DeviceKind, DeviceStatus, TemperatureUnit};
use crate::gui::{self, Buffer, Face, Fonts, Hits, Theme, rect};
use crate::i18n::{n_, tr, trf};
use crate::settings::{self, BudsStyle, CardDismiss, CardOpen, DeviceProfile, IconColor};
use crate::ui::{glyph, rgb};

pub const CLASS: PCWSTR = w!("BatteryHub.Settings");
const TASKBAR_CLASS: PCWSTR = w!("BatteryHub.Taskbar.Main");
const SETTINGS_KEY: &str = crate::install::TASKBAR.settings_key;

/// Settings window -> taskbar: opened (or refreshed), send back a fresh `COPY_SNAPSHOT`.
pub const COPY_HELLO: usize = 100;
/// Taskbar -> settings window: full serialized `Snapshot` of live settings, devices and monitors.
pub const COPY_SNAPSHOT: usize = 101;
/// Settings window -> taskbar: execute a settings command and reply with a fresh `COPY_SNAPSHOT`.
pub const COPY_CMD: usize = 102;
/// Taskbar -> existing settings window: bring to front and switch to `<section>\t<device_key>`.
pub const COPY_FOCUS: usize = 103;
/// Deferred internal request to ask the resident taskbar for a fresh snapshot (avoids `COPY_FOCUS` re-entry deadlock).
const WM_REQUEST_SNAPSHOT: u32 = WM_APP + 1;
/// Startup handshake retry timer in case `--settings` starts before `BatteryHub.Taskbar.Main` finishes initializing.
const TIMER_HELLO_RETRY: usize = 2;

const SIDE_RIGHT: u32 = 0;
const SIDE_LEFT: u32 = 1;
const SIDE_ICONS: u32 = 2;
const SIDE_BEFORE: u32 = 3;
const SIDE_FREE: u32 = 4;

const POSITION_MAX: u32 = 1000;
const HEIGHT_MAX: i32 = 40;
const TEXT_SIZE_DEFAULT: u32 = 13;

const INTERVALS: [(u32, &str); 5] = [
    (1, n_("1 minute")),
    (5, n_("5 minutes")),
    (10, n_("10 minutes")),
    (30, n_("30 minutes")),
    (60, n_("1 hour")),
];
const KEEP_LEVEL_HOURS: [(u32, &str); 6] = [
    (0, n_("Driver default")),
    (1, n_("1 hour")),
    (6, n_("6 hours")),
    (24, n_("24 hours")),
    (48, n_("48 hours")),
    (168, n_("7 days")),
];
const TEXT_SIZES: [(u32, &str); 5] = [
    (12, n_("Small (12 px)")),
    (13, n_("Normal (13 px)")),
    (14, n_("Medium (14 px)")),
    (15, n_("Large (15 px)")),
    (16, n_("Extra large (16 px)")),
];
const HOT_CHOICES: [i32; 8] = [-1, 60, 65, 70, 75, 80, 85, 90];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Section {
    Widget = 0,
    Sensors = 1,
    Devices = 2,
    Defaults = 3,
    General = 4,
    Help = 5,
}

impl Section {
    const ALL: [Self; 6] = [Self::Widget, Self::Sensors, Self::Devices, Self::Defaults, Self::General, Self::Help];

    pub fn slug(self) -> &'static str {
        match self {
            Self::Widget => "widget",
            Self::Sensors => "sensors",
            Self::Devices => "devices",
            Self::Defaults => "defaults",
            Self::General => "general",
            Self::Help => "help",
        }
    }

    pub fn from_slug(s: &str) -> Self {
        match s {
            "sensors" | "temperature" => Self::Sensors,
            "devices" => Self::Devices,
            "defaults" => Self::Defaults,
            "general" | "settings" => Self::General,
            "help" => Self::Help,
            _ => Self::Widget,
        }
    }

    fn label(self) -> String {
        match self {
            Self::Widget => tr("Widget"),
            Self::Sensors => tr("System monitor"),
            Self::Devices => tr("Devices"),
            Self::Defaults => tr(settings::NEW_DEVICE_PROFILES),
            Self::General => tr("Settings"),
            Self::Help => tr("Help"),
        }
    }

    fn icon(self) -> char {
        match self {
            Self::Widget => glyph::VIEW,
            Self::Sensors => glyph::CHIP,
            Self::Devices => DeviceKind::Mouse.glyph(),
            Self::Defaults => glyph::COPY,
            Self::General => glyph::SETTINGS,
            Self::Help => glyph::INFO,
        }
    }
}

/// Complete live state pushed from `BatteryHub.Taskbar.Main` to the Settings window.
#[derive(Clone, Debug, Default)]
pub struct Snapshot {
    // Widget & placement (for the taskbar strip where the menu was opened)
    pub hide_empty: bool,
    pub icons_mode: bool,
    pub background: bool,
    pub grey_card: bool,
    pub compact: bool,
    pub side: u32,
    pub offset: u32,
    pub offset_y: i32,
    pub vertical: bool,
    pub centred: bool,
    pub choice: String,
    pub primary_monitor_id: String,
    pub mirroring: bool,
    pub lock_order: bool,
    pub ring: bool,
    pub show_bar: bool,
    pub show_percent: bool,
    pub text_size: u32,
    pub text_bold: bool,
    pub charge_anim: bool,
    pub level_colors: bool,
    pub badges: bool,
    pub captions: bool,
    // Sensors & temperature
    pub loads: bool,
    pub net: bool,
    pub cpu_temp: bool,
    pub gpu_temp: bool,
    pub temp_text: bool,
    pub hot_from: i32,
    pub temp_unit_f: bool,
    pub cpu_ready: bool,
    pub cpu_installed: bool,
    // General & alerts
    pub refresh_minutes: u32,
    pub keep_hours: u32,
    pub on_change: bool,
    pub pause_in_games: bool,
    pub mouse_dpi: bool,
    pub ps_bt: bool,
    pub voice_enabled: bool,
    pub has_custom_sound: bool,
    pub sound_name: String,
    pub same_name_prompt: bool,
    pub lang: String,
    pub autostart: bool,
    pub auto_update: bool,
    pub silent_update: bool,
    pub update_busy: bool,
    // Lists
    pub monitors: Vec<(String, String)>,
    pub devices: Vec<(DeviceStatus, String)>,
    pub off: Vec<DeviceStatus>,
    pub hidden: HashSet<String>,
    pub renamed: HashSet<String>,
    pub releases: Vec<(String, String)>,
}

const FIELD_SEP: char = '\u{1E}';

fn clean(s: &str) -> String {
    s.replace(['\r', '\n', FIELD_SEP], " ")
}

impl Snapshot {
    pub fn encode(&self) -> String {
        let mut out = String::with_capacity(2048);
        let mut kv = |k: &str, v: &str| {
            out.push_str(k);
            out.push('=');
            out.push_str(&clean(v));
            out.push('\n');
        };
        let b = |v: bool| if v { "1" } else { "0" };
        kv("hide_empty", b(self.hide_empty));
        kv("icons_mode", b(self.icons_mode));
        kv("background", b(self.background));
        kv("grey_card", b(self.grey_card));
        kv("compact", b(self.compact));
        kv("side", &self.side.to_string());
        kv("offset", &self.offset.to_string());
        kv("offset_y", &self.offset_y.to_string());
        kv("vertical", b(self.vertical));
        kv("centred", b(self.centred));
        kv("choice", &self.choice);
        kv("primary_monitor_id", &self.primary_monitor_id);
        kv("mirroring", b(self.mirroring));
        kv("lock_order", b(self.lock_order));
        kv("ring", b(self.ring));
        kv("show_bar", b(self.show_bar));
        kv("show_percent", b(self.show_percent));
        kv("text_size", &self.text_size.to_string());
        kv("text_bold", b(self.text_bold));
        kv("charge_anim", b(self.charge_anim));
        kv("level_colors", b(self.level_colors));
        kv("badges", b(self.badges));
        kv("captions", b(self.captions));
        kv("loads", b(self.loads));
        kv("net", b(self.net));
        kv("cpu_temp", b(self.cpu_temp));
        kv("gpu_temp", b(self.gpu_temp));
        kv("temp_text", b(self.temp_text));
        kv("hot_from", &self.hot_from.to_string());
        kv("temp_unit_f", b(self.temp_unit_f));
        kv("cpu_ready", b(self.cpu_ready));
        kv("cpu_installed", b(self.cpu_installed));
        kv("refresh_minutes", &self.refresh_minutes.to_string());
        kv("keep_hours", &self.keep_hours.to_string());
        kv("on_change", b(self.on_change));
        kv("pause_in_games", b(self.pause_in_games));
        kv("mouse_dpi", b(self.mouse_dpi));
        kv("ps_bt", b(self.ps_bt));
        kv("voice_enabled", b(self.voice_enabled));
        kv("has_custom_sound", b(self.has_custom_sound));
        kv("sound_name", &self.sound_name);
        kv("same_name_prompt", b(self.same_name_prompt));
        kv("lang", &self.lang);
        kv("autostart", b(self.autostart));
        kv("auto_update", b(self.auto_update));
        kv("silent_update", b(self.silent_update));
        kv("update_busy", b(self.update_busy));
        for (id, label) in &self.monitors {
            out.push_str(&format!("MON={}{FIELD_SEP}{}\n", clean(id), clean(label)));
        }
        for (dev, rep) in &self.devices {
            out.push_str(&format!("DEV={}\n", encode_status(dev, rep)));
        }
        for dev in &self.off {
            out.push_str(&format!("OFF={}\n", encode_status(dev, "")));
        }
        for k in &self.hidden {
            out.push_str(&format!("HID={}\n", clean(k)));
        }
        for k in &self.renamed {
            out.push_str(&format!("REN={}\n", clean(k)));
        }
        for (ver, url) in &self.releases {
            out.push_str(&format!("REL={}{FIELD_SEP}{}\n", clean(ver), clean(url)));
        }
        out
    }

    pub fn decode(src: &str) -> Self {
        let mut s = Self { text_size: TEXT_SIZE_DEFAULT, refresh_minutes: 1, captions: true, mirroring: true, temp_text: true, ..Default::default() };
        for line in src.lines() {
            let Some((k, v)) = line.split_once('=') else { continue };
            let flag = || v == "1";
            match k {
                "hide_empty" => s.hide_empty = flag(),
                "icons_mode" => s.icons_mode = flag(),
                "background" => s.background = flag(),
                "grey_card" => s.grey_card = flag(),
                "compact" => s.compact = flag(),
                "side" => s.side = v.parse().unwrap_or(0),
                "offset" => s.offset = v.parse().unwrap_or(0),
                "offset_y" => s.offset_y = v.parse().unwrap_or(0),
                "vertical" => s.vertical = flag(),
                "centred" => s.centred = flag(),
                "choice" => s.choice = v.to_string(),
                "primary_monitor_id" => s.primary_monitor_id = v.to_string(),
                "mirroring" => s.mirroring = flag(),
                "lock_order" => s.lock_order = flag(),
                "ring" => s.ring = flag(),
                "show_bar" => s.show_bar = flag(),
                "show_percent" => s.show_percent = flag(),
                "text_size" => s.text_size = v.parse().unwrap_or(TEXT_SIZE_DEFAULT),
                "text_bold" => s.text_bold = flag(),
                "charge_anim" => s.charge_anim = flag(),
                "level_colors" => s.level_colors = flag(),
                "badges" => s.badges = flag(),
                "captions" => s.captions = flag(),
                "loads" => s.loads = flag(),
                "net" => s.net = flag(),
                "cpu_temp" => s.cpu_temp = flag(),
                "gpu_temp" => s.gpu_temp = flag(),
                "temp_text" => s.temp_text = flag(),
                "hot_from" => s.hot_from = v.parse().unwrap_or(0),
                "temp_unit_f" => s.temp_unit_f = flag(),
                "cpu_ready" => s.cpu_ready = flag(),
                "cpu_installed" => s.cpu_installed = flag(),
                "refresh_minutes" => s.refresh_minutes = v.parse().unwrap_or(1),
                "keep_hours" => s.keep_hours = v.parse().unwrap_or(0),
                "on_change" => s.on_change = flag(),
                "pause_in_games" => s.pause_in_games = flag(),
                "mouse_dpi" => s.mouse_dpi = flag(),
                "ps_bt" => s.ps_bt = flag(),
                "voice_enabled" => s.voice_enabled = flag(),
                "has_custom_sound" => s.has_custom_sound = flag(),
                "sound_name" => s.sound_name = v.to_string(),
                "same_name_prompt" => s.same_name_prompt = flag(),
                "lang" => s.lang = v.to_string(),
                "autostart" => s.autostart = flag(),
                "auto_update" => s.auto_update = flag(),
                "silent_update" => s.silent_update = flag(),
                "update_busy" => s.update_busy = flag(),
                "MON" => {
                    if let Some((id, label)) = v.split_once(FIELD_SEP) {
                        s.monitors.push((id.to_string(), label.to_string()));
                    }
                }
                "DEV" => {
                    if let Some(d) = decode_status(v) {
                        s.devices.push(d);
                    }
                }
                "OFF" => {
                    if let Some((d, _)) = decode_status(v) {
                        s.off.push(d);
                    }
                }
                "HID" => {
                    s.hidden.insert(v.to_string());
                }
                "REN" => {
                    s.renamed.insert(v.to_string());
                }
                "REL" => {
                    if let Some((ver, url)) = v.split_once(FIELD_SEP) {
                        s.releases.push((ver.to_string(), url.to_string()));
                    }
                }
                _ => {}
            }
        }
        s
    }

    fn units(&self) -> TemperatureUnit {
        if self.temp_unit_f { TemperatureUnit::Fahrenheit } else { TemperatureUnit::Celsius }
    }
}

/// Opens the Settings window (bringing an existing one to the front and switching section/device).
pub fn open(section: Section, device_key: Option<&str>) {
    unsafe {
        if let Ok(h) = FindWindowW(CLASS, None)
            && !h.0.is_null()
        {
            let mut pid = 0u32;
            GetWindowThreadProcessId(h, Some(&mut pid));
            let _ = AllowSetForegroundWindow(pid);
            if IsIconic(h).as_bool() {
                let _ = ShowWindow(h, SW_RESTORE);
            } else {
                let _ = ShowWindow(h, SW_SHOW);
            }
            let _ = SetForegroundWindow(h);
            let payload = format!("{}\t{}", section.slug(), device_key.unwrap_or(""));
            let cds = COPYDATASTRUCT { dwData: COPY_FOCUS, cbData: payload.len() as u32, lpData: payload.as_ptr() as *mut c_void };
            let _ = SendMessageTimeoutW(h, WM_COPYDATA, WPARAM(0), LPARAM(&cds as *const _ as isize), SMTO_ABORTIFHUNG, 1000, None);
            return;
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        let mut cmd = std::process::Command::new(exe);
        cmd.arg("--settings").arg(section.slug());
        if let Some(key) = device_key {
            cmd.arg(key);
        }
        let _ = cmd.spawn();
    }
}

struct SnapshotDelivery {
    running: bool,
    latest: Option<String>,
}

static SNAPSHOT_DELIVERY: std::sync::Mutex<SnapshotDelivery> = std::sync::Mutex::new(SnapshotDelivery { running: false, latest: None });

/// Queues the latest `Snapshot` for any currently open Settings window without blocking or re-entering.
pub fn send_snapshot(snap: &Snapshot) {
    let bytes = snap.encode();
    let mut delivery = SNAPSHOT_DELIVERY.lock().unwrap_or_else(|e| e.into_inner());
    delivery.latest = Some(bytes);
    if delivery.running {
        return;
    }
    delivery.running = true;
    std::thread::spawn(|| loop {
        let bytes = {
            let mut delivery = SNAPSHOT_DELIVERY.lock().unwrap_or_else(|e| e.into_inner());
            let Some(bytes) = delivery.latest.take() else {
                delivery.running = false;
                return;
            };
            bytes
        };
        unsafe {
            let Ok(h) = FindWindowW(CLASS, None) else { continue };
            if h.0.is_null() {
                continue;
            }
            let cds = COPYDATASTRUCT { dwData: COPY_SNAPSHOT, cbData: bytes.len() as u32, lpData: bytes.as_ptr() as *mut c_void };
            let _ = SendMessageTimeoutW(h, WM_COPYDATA, WPARAM(0), LPARAM(&cds as *const _ as isize), SMTO_ABORTIFHUNG, 1000, None);
        }
    });
}

fn send_to_taskbar(from: HWND, kind: usize, data: &[u8]) -> bool {
    unsafe {
        let Ok(main) = FindWindowW(TASKBAR_CLASS, None) else { return false };
        if main.0.is_null() {
            return false;
        }
        if kind == COPY_CMD {
            let mut pid = 0u32;
            let _ = GetWindowThreadProcessId(main, Some(&mut pid));
            if pid != 0 {
                let _ = AllowSetForegroundWindow(pid);
            }
        }
        let cds = COPYDATASTRUCT { dwData: kind, cbData: data.len() as u32, lpData: data.as_ptr() as *mut c_void };
        let mut result = 0;
        SendMessageTimeoutW(main, WM_COPYDATA, WPARAM(from.0 as usize), LPARAM(&cds as *const _ as isize), SMTO_ABORTIFHUNG, 4000, Some(&mut result)).0 != 0
    }
}

// ---- Hit IDs -----------------------------------------------------------------------------------

const ID_NAV_BASE: u32 = 10; // + Section index (0..6)

// Widget section
const ID_SHOW_EMPTY: u32 = 100;
const ID_ICONS_MODE: u32 = 101;
const ID_BACKGROUND: u32 = 102;
const ID_GREY_CARD: u32 = 103;
const ID_COMPACT: u32 = 104;
const ID_SIDE_BASE: u32 = 110; // + 0..4
const ID_OFFSET_DEC: u32 = 120;
const ID_OFFSET_INC: u32 = 121;
const ID_OFFSET_DROP: u32 = 122;
const ID_BEGIN_MOVE: u32 = 123;
const ID_HEIGHT_DEC: u32 = 124;
const ID_HEIGHT_INC: u32 = 125;
const ID_HEIGHT_DROP: u32 = 126;
const ID_MONITOR_DROP: u32 = 127;
const ID_MIRRORING: u32 = 128;
const ID_LOCK_ORDER: u32 = 129;
const ID_RING: u32 = 130;
const ID_SHOW_BAR: u32 = 131;
const ID_SHOW_PERCENT: u32 = 132;
const ID_TEXT_SIZE_DROP: u32 = 133;
const ID_TEXT_BOLD: u32 = 134;
const ID_CHARGE_ANIM: u32 = 135;
const ID_LEVEL_COLORS: u32 = 136;
const ID_BADGES: u32 = 137;
const ID_CAPTIONS: u32 = 138;

// Sensors & Temperature section
const ID_LOADS: u32 = 200;
const ID_NET: u32 = 201;
const ID_CPU_TEMP: u32 = 202;
const ID_GPU_TEMP: u32 = 203;
const ID_CPU_ADMIN: u32 = 204;
const ID_CPU_REMOVE: u32 = 205;
const ID_TEMP_TEXT: u32 = 206;
const ID_HOT_DROP: u32 = 207;
const ID_UNIT_C: u32 = 208;
const ID_UNIT_F: u32 = 209;
const ID_SENS_TAB_OVERVIEW: u32 = 220;
const ID_SENS_TAB_ITEMS: u32 = 221;
const ID_SENS_PICK_DEFAULT: u32 = 222;
const ID_SENS_DEF_CARD_OPEN_DROP: u32 = 223;
const ID_SENS_DEF_CARD_DISMISS_DROP: u32 = 224;
const ID_SENS_DEF_COLOR_DROP: u32 = 225;
const ID_SENS_DEF_GLOW: u32 = 226;
const ID_SENS_FOLLOW: u32 = 227;

// Devices section
const ID_DEV_PICK_BASE: u32 = 300; // + index (0..64)
const ID_DEV_DASHBOARD: u32 = 370;
const ID_DEV_SPEED_TEST: u32 = 371;
const ID_DEV_RENAME: u32 = 372;
const ID_DEV_RESET_NAME: u32 = 373;
const ID_DEV_CUSTOM_ICON: u32 = 374;
const ID_DEV_RESET_ICON: u32 = 375;
const ID_DEV_BUDS_DROP: u32 = 376;
const ID_DEV_SHOW: u32 = 377;
const ID_DEV_KEEP: u32 = 378;
const ID_DEV_BATTERY_ONLY: u32 = 379;
const ID_DEV_RISE_CHARGING: u32 = 380;
const ID_DEV_MOVE_BACK: u32 = 381;
const ID_DEV_MOVE_ON: u32 = 382;
const ID_DEV_CARD_OPEN_DROP: u32 = 383;
const ID_DEV_CARD_DISMISS_DROP: u32 = 384;
const ID_DEV_CARD_CHART: u32 = 385;
const ID_DEV_CARD_TIME: u32 = 386;
const ID_DEV_COLOR_DROP: u32 = 387;
const ID_DEV_GLOW: u32 = 388;
const ID_DEV_THRESHOLD_DROP: u32 = 389;
const ID_DEV_RED_ICON: u32 = 390;
const ID_DEV_ALERTS: u32 = 391;
const ID_DEV_JOIN_DROP: u32 = 392;
const ID_DEV_UNMERGE: u32 = 393;
const ID_DEV_RESET_HISTORY: u32 = 394;
const ID_DEV_SAVE_PROFILE_DROP: u32 = 395;

// New-device defaults section
const ID_PROF_TAB_BASE: u32 = 400; // + 0..4
const ID_PROF_FOLLOW: u32 = 410;
const ID_PROF_CARD_OPEN_DROP: u32 = 411;
const ID_PROF_CARD_CHART: u32 = 412;
const ID_PROF_CARD_TIME: u32 = 413;
const ID_PROF_COLOR_DROP: u32 = 414;
const ID_PROF_GLOW: u32 = 415;
const ID_PROF_THRESHOLD_DROP: u32 = 416;
const ID_PROF_RED_ICON: u32 = 417;
const ID_PROF_ALERTS: u32 = 418;

// General & Settings section
const ID_INTERVAL_DROP: u32 = 500;
const ID_KEEP_LEVEL_DROP: u32 = 501;
const ID_ON_CHANGE: u32 = 502;
const ID_PAUSE_IN_GAMES: u32 = 503;
const ID_MOUSE_DPI: u32 = 504;
const ID_PS_BT: u32 = 505;
const ID_SAME_NAME_PROMPT: u32 = 506;
const ID_SOUND_TOGGLE: u32 = 507;
const ID_SOUND_IMPORT: u32 = 508;
const ID_SOUND_TEST: u32 = 509;
const ID_SOUND_RESET: u32 = 510;
const ID_LANG_DROP: u32 = 511;
const ID_LANG_NEW: u32 = 512;
const ID_LANG_FOLDER: u32 = 513;
const ID_AUTOSTART: u32 = 514;
const ID_AUTO_UPDATE: u32 = 515;
const ID_SILENT_UPDATE: u32 = 516;

// Help section
const ID_CHECK_UPDATES: u32 = 600;
const ID_VERSIONS: u32 = 601;
const ID_REQUEST: u32 = 602;
const ID_HELP_GITHUB: u32 = 603;
const ID_HELP_DISCORD: u32 = 604;
const ID_HELP_FREE: u32 = 605;
const ID_RELEASE_BASE: u32 = 610; // + index (0..5)

struct CachedLangs {
    langs: Vec<(String, String)>,
    auto_name: String,
}

impl CachedLangs {
    fn load() -> Self {
        let langs = crate::i18n::available();
        let codes: Vec<String> = langs.iter().map(|(c, _)| c.clone()).collect();
        let auto = crate::i18n::pick(&crate::i18n::windows_language(), &codes);
        let auto_name = langs.iter().find(|(c, _)| c.eq_ignore_ascii_case(&auto)).map_or(auto, |(_, n)| n.clone());
        Self { langs, auto_name }
    }
}

struct CachedDevice {
    only: bool,
    is_kept: bool,
    has_custom_icon: bool,
    buds_style: BudsStyle,
    card_open: CardOpen,
    card_dismiss: CardDismiss,
    card_chart: bool,
    card_time: bool,
    icon_color: IconColor,
    glow: bool,
    threshold: i32,
    red_icon: bool,
    notify_threshold: u32,
    rise_charging: bool,
    is_merged: bool,
    was_separated: bool,
    has_join_targets: bool,
    sensor_overridden: bool,
}

impl CachedDevice {
    fn load(snap: &Snapshot, selected_key: Option<&str>, is_system: bool) -> Option<Self> {
        let sel_idx = if is_system {
            selected_key.and_then(|k| snap.devices.iter().position(|(d, _)| d.is_system() && d.key == k))?
        } else {
            selected_key
                .and_then(|k| snap.devices.iter().position(|(d, _)| !d.is_system() && d.key == k))
                .or_else(|| snap.devices.iter().position(|(d, _)| !d.is_system()))?
        };
        let (d, _) = &snap.devices[sel_idx];
        let sys = d.is_system();
        let merged = settings::merged_targets(SETTINGS_KEY);
        let is_merged = !sys && settings::is_merged(&merged, &d.key);
        let was_separated = is_merged && settings::was_separated(SETTINGS_KEY, &d.key);
        let has_join_targets = !sys
            && !is_merged
            && snap
                .devices
                .iter()
                .map(|(x, _)| x)
                .chain(snap.off.iter())
                .enumerate()
                .any(|(j, o)| j != sel_idx && !o.is_system() && !settings::is_merged(&merged, &o.key));
        Some(Self {
            only: settings::battery_only(SETTINGS_KEY, &d.key),
            is_kept: !sys && settings::kept(SETTINGS_KEY).contains(&d.key),
            has_custom_icon: settings::icon_file(SETTINGS_KEY, &d.key).is_some(),
            buds_style: settings::buds_style(SETTINGS_KEY, &d.key),
            card_open: settings::card_open(SETTINGS_KEY, &d.key),
            card_dismiss: settings::card_dismiss(SETTINGS_KEY, &d.key),
            card_chart: settings::card_chart(SETTINGS_KEY, &d.key),
            card_time: settings::card_time(SETTINGS_KEY, &d.key),
            icon_color: settings::icon_color(SETTINGS_KEY, &d.key),
            glow: settings::glow(SETTINGS_KEY, &d.key),
            threshold: settings::threshold(SETTINGS_KEY, &d.key),
            red_icon: settings::red_icon(SETTINGS_KEY, &d.key),
            notify_threshold: if sys { 0 } else { settings::battery_alerts(SETTINGS_KEY, &d.key).notify_threshold },
            rise_charging: d.kind == DeviceKind::Phone && settings::rise_charging(SETTINGS_KEY, &d.key),
            is_merged,
            was_separated,
            has_join_targets,
            sensor_overridden: sys && settings::sensor_has_overrides(SETTINGS_KEY, &d.key),
        })
    }
}

struct CachedProfile {
    values: settings::NewDeviceDefaults,
    following: bool,
}

impl CachedProfile {
    fn load(selected_profile: usize) -> Self {
        let p_idx = selected_profile.min(DeviceProfile::ALL.len() - 1);
        let profile = DeviceProfile::ALL[p_idx];
        Self {
            values: profile.current(SETTINGS_KEY),
            following: profile != DeviceProfile::Default && profile.stored(SETTINGS_KEY).is_none(),
        }
    }
}

enum ClickAction {
    None,
    SendCmd(String),
    OpenReport,
    Popup {
        anchor: RECT,
        items: Vec<(String, bool, bool)>,
        commands: Vec<String>,
    },
}

struct DropdownFlyout {
    id: u32,
    anchor: RECT,
    items: Vec<(String, bool, bool)>,
    commands: Vec<String>,
    hover_idx: Option<usize>,
    scroll_pos: f32,
    scroll_target: f32,
    open_anim: f32,
    closing: bool,
    sb_drag: Option<(i32, f32)>,
    panel_rect: RECT,
    list_rect: RECT,
    item_h: i32,
    max_scroll: f32,
    sb_track: RECT,
    sb_thumb: RECT,
    opens_up: bool,
}

impl DropdownFlyout {
    fn item_at(&self, x: i32, y: i32) -> Option<usize> {
        let right = if self.max_scroll > 0.5 { self.sb_track.left } else { self.list_rect.right };
        if x < self.list_rect.left || x >= right || y < self.list_rect.top || y >= self.list_rect.bottom || self.item_h <= 0 {
            return None;
        }
        let idx = ((y - self.list_rect.top) + self.scroll_pos.round() as i32) / self.item_h;
        if idx >= 0 && (idx as usize) < self.items.len() { Some(idx as usize) } else { None }
    }

    fn ensure_visible(&mut self, idx: usize) {
        if self.max_scroll <= 0.5 || self.item_h <= 0 {
            return;
        }
        let item_top = (idx as i32 * self.item_h) as f32;
        let item_bot = item_top + self.item_h as f32;
        let view_h = (self.list_rect.bottom - self.list_rect.top).max(self.item_h) as f32;
        if item_top < self.scroll_target {
            self.scroll_target = item_top.clamp(0.0, self.max_scroll);
        } else if item_bot > self.scroll_target + view_h {
            self.scroll_target = (item_bot - view_h).clamp(0.0, self.max_scroll);
        }
    }

    fn step_hover(&mut self, dir: i32) -> bool {
        let n = self.items.len();
        if n == 0 {
            return false;
        }
        let start = self
            .hover_idx
            .or_else(|| self.items.iter().position(|(_, checked, enabled)| *checked && *enabled));
        let mut cur = match start {
            Some(i) => i as i32,
            None => if dir > 0 { -1 } else { n as i32 },
        };
        for _ in 0..n {
            cur = (cur + dir).rem_euclid(n as i32);
            if self.items[cur as usize].2 {
                self.hover_idx = Some(cur as usize);
                self.ensure_visible(cur as usize);
                return true;
            }
        }
        false
    }
}

struct Win {
    hwnd: HWND,
    theme: Theme,
    mica: bool,
    s: f32,
    refresh_hz: u32,
    fonts: Fonts,
    buf: Option<Buffer>,
    dirty: bool,
    hits: Hits,
    hover: Option<u32>,
    tracking: bool,
    section: Section,
    sensor_tab: usize,
    selected_device: Option<String>,
    selected_sensor: Option<String>,
    selected_profile: usize,
    /// Smoothly animated scroll offset (px) and its target.
    scroll_pos: f32,
    scroll_target: f32,
    content_h: i32,
    /// Interactive overlay scrollbar geometry & state.
    sb_track: RECT,
    sb_thumb: RECT,
    sb_hover: bool,
    sb_expand: f32,
    sb_drag: Option<(i32, f32)>,
    /// Active Fluent dropdown flyout and click-dismiss guard.
    dropdown: Option<DropdownFlyout>,
    suppress_click: bool,
    /// Smooth micro-animations (sidebar accent pill, page slide-in, per-toggle progress).
    nav_bar_y: f32,
    nav_bar_target: f32,
    page_slide: f32,
    toggles: HashMap<u32, (f32, f32)>,
    anim_running: bool,
    last_frame: Instant,
    snap_received: bool,
    hello_retries: u8,
    snap: Snapshot,
    cached_langs: CachedLangs,
    cached_device: Option<CachedDevice>,
    cached_sensor: Option<CachedDevice>,
    cached_sensor_defaults: settings::SensorDefaults,
    cached_profile: CachedProfile,
}

thread_local! {
    static WIN: RefCell<Option<Win>> = const { RefCell::new(None) };
}

fn with<R>(f: impl FnOnce(&mut Win) -> R) -> Option<R> {
    WIN.with(|w| w.try_borrow_mut().ok().and_then(|mut w| w.as_mut().map(f)))
}

struct LayoutCtx<'a> {
    b: &'a mut Buffer,
    fonts: &'a mut Fonts,
    hits: &'a mut Hits,
    toggles: &'a mut HashMap<u32, (f32, f32)>,
    theme: Theme,
    mica: bool,
    s: f32,
    hover: Option<u32>,
    open_dropdown: Option<u32>,
    x: i32,
    w: i32,
    y: i32,
    view_top: i32,
    view_bottom: i32,
}

impl LayoutCtx<'_> {
    fn px(&self, v: f32) -> i32 {
        (v * self.s).round() as i32
    }

    fn hit(&mut self, r: RECT, id: u32) {
        let clipped = RECT {
            left: r.left,
            top: r.top.max(self.view_top),
            right: r.right,
            bottom: r.bottom.min(self.view_bottom),
        };
        if clipped.bottom > clipped.top && clipped.right > clipped.left {
            self.hits.add(clipped, id);
        }
    }

    fn hover_f(&self, id: u32) -> f32 {
        if self.hover == Some(id) { 1.0 } else { 0.0 }
    }

    fn visible(&self, y: i32, h: i32) -> bool {
        y + h > self.view_top && y < self.view_bottom
    }

    fn section_heading(&mut self, text: &str) {
        let h = self.px(28.0);
        if self.visible(self.y, h) {
            let f = self.fonts.get(self.px(13.0), 600, Face::Text);
            self.b.text(text, f, self.theme.dim, rect(self.x + self.px(2.0), self.y + self.px(6.0), self.w, h), DT_LEFT | DT_SINGLELINE);
        }
        self.y += h + self.px(4.0);
    }

    fn card_frame(&mut self, h: i32) -> RECT {
        let r = rect(self.x, self.y, self.w, h);
        if self.visible(self.y, h) {
            if self.mica {
                let (fc, fa, sc, sa) = if self.theme.dark {
                    (rgb(255, 255, 255), 0.055, rgb(255, 255, 255), 0.08)
                } else {
                    (rgb(255, 255, 255), 0.72, rgb(0, 0, 0), 0.07)
                };
                self.b.card_glass(r.left as f32, r.top as f32, self.w as f32, h as f32, 6.0 * self.s, fc, fa, sc, sa);
            } else {
                self.b.card(r.left as f32, r.top as f32, self.w as f32, h as f32, 6.0 * self.s, self.theme.card, self.theme.stroke);
            }
        }
        self.y += h + self.px(6.0);
        r
    }

    fn toggle_row(&mut self, id: u32, label: &str, on: bool, enabled: bool) {
        let h = self.px(48.0);
        let r = self.card_frame(h);
        let target = if on { 1.0 } else { 0.0 };
        let prog = {
            let entry = self.toggles.entry(id).or_insert((target, target));
            entry.1 = target;
            entry.0
        };
        if !self.visible(r.top, h) {
            return;
        }
        let pad = self.px(16.0);
        let tw = self.px(46.0);
        let trc = rect(r.right - pad - tw, r.top + (h - self.px(28.0)) / 2, tw, self.px(28.0));
        let f = self.fonts.get(self.px(14.0), 400, Face::Text);
        let fg = if enabled { self.theme.text } else { self.theme.faint };
        self.b.text(label, f, fg, RECT { left: r.left + pad, top: r.top, right: trc.left - pad, bottom: r.bottom }, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS);
        let hv = if enabled { self.hover_f(id) } else { 0.0 };
        gui::toggle_animated(self.b, &self.theme, self.s, trc, prog, hv, enabled);
        if enabled {
            self.hit(r, id);
        }
    }

    fn dropdown_row(&mut self, id: u32, label: &str, current: &str, enabled: bool) {
        let h = self.px(50.0);
        let r = self.card_frame(h);
        if !self.visible(r.top, h) {
            return;
        }
        let pad = self.px(16.0);
        let display = strip_parenthetical(current);
        let df = self.fonts.get(self.px(13.0), 400, Face::Text);
        let min_dw = self.px(210.0).min(self.w / 2);
        let max_dw = ((self.w * 55) / 100).max(min_dw);
        let dw = (self.b.measure(&display, df).cx + self.px(42.0)).clamp(min_dw, max_dw);
        let dh = self.px(32.0);
        let drc = rect(r.right - pad - dw, r.top + (h - dh) / 2, dw, dh);
        let f = self.fonts.get(self.px(14.0), 400, Face::Text);
        let fg = if enabled { self.theme.text } else { self.theme.faint };
        self.b.text(label, f, fg, RECT { left: r.left + pad, top: r.top, right: drc.left - pad, bottom: r.bottom }, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS);
        let hv = if enabled { self.hover_f(id) } else { 0.0 };
        gui::dropdown(self.b, self.fonts, &self.theme, self.s, drc, &display, hv, self.open_dropdown == Some(id), enabled);
        if enabled {
            self.hit(drc, id);
        }
    }

    fn button_row(&mut self, id: u32, label: &str, btn_label: &str, primary: bool, enabled: bool) {
        let h = self.px(50.0);
        let r = self.card_frame(h);
        if !self.visible(r.top, h) {
            return;
        }
        let pad = self.px(16.0);
        let f = self.fonts.get(self.px(14.0), 400, Face::Text);
        let max_bw = (self.w - self.px(140.0)).max(self.px(160.0));
        let bw = (self.b.measure(btn_label, f).cx + self.px(28.0)).clamp(self.px(88.0), max_bw);
        let bh = self.px(32.0);
        let brc = rect(r.right - pad - bw, r.top + (h - bh) / 2, bw, bh);
        let fg = if enabled { self.theme.text } else { self.theme.faint };
        self.b.text(label, f, fg, RECT { left: r.left + pad, top: r.top, right: brc.left - pad, bottom: r.bottom }, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS);
        let hv = if enabled { self.hover_f(id) } else { 0.0 };
        gui::button(self.b, self.fonts, &self.theme, self.s, brc, btn_label, primary, hv, enabled);
        if enabled {
            self.hit(brc, id);
        }
    }

    fn action_buttons_row(&mut self, label: &str, buttons: &[(u32, &str, bool, bool)]) {
        let pad = self.px(16.0);
        let gap = self.px(8.0);
        let bh = self.px(32.0);
        let inner_w = (self.w - pad * 2).max(self.px(80.0));
        let f = self.fonts.get(self.px(14.0), 400, Face::Text);
        let widths: Vec<i32> = buttons.iter().map(|&(_, text, _, _)| (self.b.measure(text, f).cx + self.px(26.0)).clamp(self.px(72.0), inner_w)).collect();
        let total_w: i32 = widths.iter().sum::<i32>() + gap * widths.len().saturating_sub(1) as i32;
        let label_w = self.b.measure(label, f).cx;
        let fits_single = widths.is_empty() || label_w.min(self.px(150.0)) + self.px(16.0) + total_w <= inner_w;
        if fits_single {
            let h = self.px(50.0);
            let r = self.card_frame(h);
            if !self.visible(r.top, h) {
                return;
            }
            let mut right = r.right - pad;
            for (&(id, text, primary, enabled), &bw) in buttons.iter().zip(&widths).rev() {
                let brc = rect(right - bw, r.top + (h - bh) / 2, bw, bh);
                let hv = if enabled { self.hover_f(id) } else { 0.0 };
                gui::button(self.b, self.fonts, &self.theme, self.s, brc, text, primary, hv, enabled);
                if enabled {
                    self.hit(brc, id);
                }
                right = brc.left - gap;
            }
            self.b.text(label, f, self.theme.text, RECT { left: r.left + pad, top: r.top, right: right - self.px(8.0), bottom: r.bottom }, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS);
            return;
        }
        let rows = pack_wrapped_widths(&widths, gap, inner_w);
        let vgap = self.px(8.0);
        let top_h = self.px(38.0);
        let h = top_h + rows.len() as i32 * bh + rows.len().saturating_sub(1) as i32 * vgap + self.px(12.0);
        let r = self.card_frame(h);
        if !self.visible(r.top, h) {
            return;
        }
        self.b.text(
            label,
            f,
            self.theme.text,
            RECT { left: r.left + pad, top: r.top + self.px(10.0), right: r.right - pad, bottom: r.top + self.px(32.0) },
            DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
        );
        for (row_i, row) in rows.iter().enumerate() {
            let mut x = r.left + pad;
            let y = r.top + top_h + row_i as i32 * (bh + vgap);
            for &(idx, bw) in row {
                let (id, text, primary, enabled) = buttons[idx];
                let brc = rect(x, y, bw, bh);
                let hv = if enabled { self.hover_f(id) } else { 0.0 };
                gui::button(self.b, self.fonts, &self.theme, self.s, brc, text, primary, hv, enabled);
                if enabled {
                    self.hit(brc, id);
                }
                x += bw + gap;
            }
        }
    }

    fn stepper_dropdown_row(&mut self, label: &str, value_text: &str, id_drop: u32, dec: (u32, bool), inc: (u32, bool), enabled: bool) {
        let (id_dec, can_dec) = dec;
        let (id_inc, can_inc) = inc;
        let h = self.px(50.0);
        let r = self.card_frame(h);
        if !self.visible(r.top, h) {
            return;
        }
        let pad = self.px(16.0);
        let gap = self.px(6.0);
        let bh = self.px(32.0);
        let sq = self.px(32.0);
        let dw = self.px(160.0);
        let cy = r.top + (h - bh) / 2;
        let inc_r = rect(r.right - pad - sq, cy, sq, bh);
        let drop_r = rect(inc_r.left - gap - dw, cy, dw, bh);
        let dec_r = rect(drop_r.left - gap - sq, cy, sq, bh);
        let f = self.fonts.get(self.px(14.0), 400, Face::Text);
        let fg = if enabled { self.theme.text } else { self.theme.faint };
        self.b.text(label, f, fg, RECT { left: r.left + pad, top: r.top, right: dec_r.left - pad, bottom: r.bottom }, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS);
        gui::button(self.b, self.fonts, &self.theme, self.s, dec_r, "-", false, if enabled && can_dec { self.hover_f(id_dec) } else { 0.0 }, enabled && can_dec);
        gui::dropdown(self.b, self.fonts, &self.theme, self.s, drop_r, value_text, if enabled { self.hover_f(id_drop) } else { 0.0 }, self.open_dropdown == Some(id_drop), enabled);
        gui::button(self.b, self.fonts, &self.theme, self.s, inc_r, "+", false, if enabled && can_inc { self.hover_f(id_inc) } else { 0.0 }, enabled && can_inc);
        if enabled {
            if can_dec {
                self.hit(dec_r, id_dec);
            }
            self.hit(drop_r, id_drop);
            if can_inc {
                self.hit(inc_r, id_inc);
            }
        }
    }

    fn pills_row(&mut self, label: &str, items: &[(u32, String, bool, bool)]) {
        let pad = self.px(16.0);
        let gap = self.px(6.0);
        let ph = self.px(30.0);
        let inner_w = (self.w - pad * 2).max(self.px(80.0));
        let f = self.fonts.get(self.px(13.0), 400, Face::Text);
        let lf = self.fonts.get(self.px(14.0), 400, Face::Text);
        let widths: Vec<i32> = items.iter().map(|(_, text, _, _)| (self.b.measure(text, f).cx + self.px(20.0)).clamp(self.px(44.0), inner_w)).collect();
        let total_w: i32 = widths.iter().sum::<i32>() + gap * widths.len().saturating_sub(1) as i32;
        let label_w = self.b.measure(label, lf).cx;
        let fits_single = widths.is_empty() || label_w.min(self.px(150.0)) + self.px(16.0) + total_w <= inner_w;
        if fits_single {
            let h = self.px(50.0);
            let r = self.card_frame(h);
            if !self.visible(r.top, h) {
                return;
            }
            let mut right = r.right - pad;
            for ((id, text, active, enabled), &pw) in items.iter().zip(&widths).rev() {
                let prc = rect(right - pw, r.top + (h - ph) / 2, pw, ph);
                let hv = if *enabled { self.hover_f(*id) } else { 0.0 };
                gui::pill(self.b, self.fonts, &self.theme, self.s, prc, text, *active, hv, *enabled);
                if *enabled {
                    self.hit(prc, *id);
                }
                right = prc.left - gap;
            }
            self.b.text(label, lf, self.theme.text, RECT { left: r.left + pad, top: r.top, right: right - self.px(8.0), bottom: r.bottom }, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS);
            return;
        }
        let rows = pack_wrapped_widths(&widths, gap, inner_w);
        let vgap = self.px(6.0);
        let top_h = self.px(38.0);
        let h = top_h + rows.len() as i32 * ph + rows.len().saturating_sub(1) as i32 * vgap + self.px(12.0);
        let r = self.card_frame(h);
        if !self.visible(r.top, h) {
            return;
        }
        self.b.text(
            label,
            lf,
            self.theme.text,
            RECT { left: r.left + pad, top: r.top + self.px(10.0), right: r.right - pad, bottom: r.top + self.px(32.0) },
            DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
        );
        for (row_i, row) in rows.iter().enumerate() {
            let mut x = r.left + pad;
            let y = r.top + top_h + row_i as i32 * (ph + vgap);
            for &(idx, pw) in row {
                let (id, text, active, enabled) = &items[idx];
                let prc = rect(x, y, pw, ph);
                let hv = if *enabled { self.hover_f(*id) } else { 0.0 };
                gui::pill(self.b, self.fonts, &self.theme, self.s, prc, text, *active, hv, *enabled);
                if *enabled {
                    self.hit(prc, *id);
                }
                x += pw + gap;
            }
        }
    }

    fn info_row(&mut self, text: &str) {
        let h = self.px(42.0);
        let r = self.card_frame(h);
        if !self.visible(r.top, h) {
            return;
        }
        let pad = self.px(16.0);
        let f = self.fonts.get(self.px(13.0), 400, Face::Text);
        self.b.text(text, f, self.theme.dim, RECT { left: r.left + pad, top: r.top, right: r.right - pad, bottom: r.bottom }, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS);
    }
}

/// Packs item widths left-to-right into rows that each fit within `max_w`.
fn pack_wrapped_widths(widths: &[i32], gap: i32, max_w: i32) -> Vec<Vec<(usize, i32)>> {
    let mut rows: Vec<Vec<(usize, i32)>> = Vec::new();
    let mut cur_w = 0;
    for (idx, &w) in widths.iter().enumerate() {
        if rows.is_empty() || (cur_w > 0 && cur_w + gap + w > max_w) {
            rows.push(vec![(idx, w)]);
            cur_w = w;
        } else {
            cur_w += gap + w;
            rows.last_mut().unwrap().push((idx, w));
        }
    }
    rows
}

impl Win {
    fn new(hwnd: HWND, theme: Theme, mica: bool, s: f32, section: Section, device_key: Option<String>) -> Self {
        let nav_y = Self::nav_item_center_y(s, section);
        let refresh_hz = gui::monitor_refresh_hz(hwnd);
        let snap = Snapshot::default();
        let cached_langs = CachedLangs::load();
        let (selected_device, selected_sensor) = if section == Section::Sensors { (None, device_key) } else { (device_key, None) };
        let sensor_tab = if section == Section::Sensors && selected_sensor.is_some() { 1 } else { 0 };
        let cached_device = CachedDevice::load(&snap, selected_device.as_deref(), false);
        let cached_sensor = CachedDevice::load(&snap, selected_sensor.as_deref(), true);
        let cached_sensor_defaults = settings::sensor_defaults(SETTINGS_KEY);
        let cached_profile = CachedProfile::load(0);
        Self {
            hwnd,
            theme,
            mica,
            s,
            refresh_hz,
            fonts: Fonts::default(),
            buf: None,
            dirty: true,
            hits: Hits::default(),
            hover: None,
            tracking: false,
            section,
            sensor_tab,
            selected_device,
            selected_sensor,
            selected_profile: 0,
            scroll_pos: 0.0,
            scroll_target: 0.0,
            content_h: 0,
            sb_track: RECT::default(),
            sb_thumb: RECT::default(),
            sb_hover: false,
            sb_expand: 0.0,
            sb_drag: None,
            dropdown: None,
            suppress_click: false,
            nav_bar_y: nav_y,
            nav_bar_target: nav_y,
            page_slide: 0.0,
            toggles: HashMap::new(),
            anim_running: false,
            last_frame: Instant::now(),
            snap_received: false,
            hello_retries: 0,
            snap,
            cached_langs,
            cached_device,
            cached_sensor,
            cached_sensor_defaults,
            cached_profile,
        }
    }

    fn nav_item_center_y(s: f32, section: Section) -> f32 {
        let idx = Section::ALL.iter().position(|&x| x == section).unwrap_or(0) as f32;
        (70.0 + idx * (38.0 + 4.0) + 19.0) * s
    }

    fn px(&self, v: f32) -> i32 {
        (v * self.s).round() as i32
    }

    fn mark_dirty(&mut self) {
        self.dirty = true;
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    fn ensure_anim(&mut self) {
        if !self.anim_running {
            self.anim_running = true;
            self.last_frame = Instant::now();
            unsafe {
                let _ = PostMessageW(Some(self.hwnd), WM_NULL, WPARAM(0), LPARAM(0));
            }
        }
    }

    fn stop_anim(&mut self) {
        self.anim_running = false;
    }

    fn refresh_display_hz(&mut self) {
        self.refresh_hz = gui::monitor_refresh_hz(self.hwnd);
    }

    fn refresh_device_cache(&mut self) {
        self.cached_device = CachedDevice::load(&self.snap, self.selected_device.as_deref(), false);
        self.cached_sensor = CachedDevice::load(&self.snap, self.selected_sensor.as_deref(), true);
        self.cached_sensor_defaults = settings::sensor_defaults(SETTINGS_KEY);
    }

    fn refresh_profile_cache(&mut self) {
        self.cached_profile = CachedProfile::load(self.selected_profile);
    }

    fn step_anim(&mut self) {
        let now = Instant::now();
        let dt = now.saturating_duration_since(self.last_frame).as_secs_f32().clamp(0.001, 0.05);
        self.last_frame = now;
        let mut active = false;

        let old_scroll = self.scroll_pos.round() as i32;
        let old_nav = self.nav_bar_y.round() as i32;
        let old_slide = self.page_slide.round() as i32;
        let old_sb = (self.sb_expand * 100.0).round() as i32;
        let mut toggles_changed = false;

        // Smooth scroll inertia
        let k_scroll = 1.0 - (-dt * 20.0).exp();
        if (self.scroll_target - self.scroll_pos).abs() > 0.35 {
            self.scroll_pos += (self.scroll_target - self.scroll_pos) * k_scroll;
            active = true;
        } else {
            self.scroll_pos = self.scroll_target;
        }

        // Gliding Win11 sidebar accent bar
        let k_fast = 1.0 - (-dt * 24.0).exp();
        if (self.nav_bar_target - self.nav_bar_y).abs() > 0.3 {
            self.nav_bar_y += (self.nav_bar_target - self.nav_bar_y) * k_fast;
            active = true;
        } else {
            self.nav_bar_y = self.nav_bar_target;
        }

        // Section entrance slide
        if self.page_slide.abs() > 0.3 {
            self.page_slide *= (-dt * 22.0).exp();
            active = true;
        } else {
            self.page_slide = 0.0;
        }

        // Overlay scrollbar width expand/collapse
        let sb_target = if self.sb_hover || self.sb_drag.is_some() { 1.0 } else { 0.0 };
        if (sb_target - self.sb_expand).abs() > 0.01 {
            self.sb_expand += (sb_target - self.sb_expand) * k_fast;
            active = true;
        } else {
            self.sb_expand = sb_target;
        }

        // Toggle switch thumbs
        for (cur, target) in self.toggles.values_mut() {
            let prev = (*cur * 200.0).round() as i32;
            if (*target - *cur).abs() > 0.01 {
                *cur += (*target - *cur) * k_fast;
                active = true;
            } else {
                *cur = *target;
            }
            if (*cur * 200.0).round() as i32 != prev {
                toggles_changed = true;
            }
        }

        // Active Fluent dropdown flyout open/close & internal smooth scroll
        let mut drop_changed = false;
        let mut drop_finished = false;
        if let Some(d) = self.dropdown.as_mut() {
            let old_anim = (d.open_anim * 200.0).round() as i32;
            let target_anim = if d.closing { 0.0 } else { 1.0 };
            let speed = if d.closing { 32.0 } else { 28.0 };
            let k_drop = 1.0 - (-dt * speed).exp();
            if (target_anim - d.open_anim).abs() > 0.015 {
                d.open_anim += (target_anim - d.open_anim) * k_drop;
                active = true;
            } else {
                d.open_anim = target_anim;
                if d.closing {
                    drop_finished = true;
                    drop_changed = true;
                }
            }
            if (d.open_anim * 200.0).round() as i32 != old_anim {
                drop_changed = true;
            }
            let old_ds = d.scroll_pos.round() as i32;
            if (d.scroll_target - d.scroll_pos).abs() > 0.35 {
                d.scroll_pos += (d.scroll_target - d.scroll_pos) * k_scroll;
                active = true;
            } else {
                d.scroll_pos = d.scroll_target;
            }
            if d.scroll_pos.round() as i32 != old_ds {
                drop_changed = true;
            }
        }
        if drop_finished {
            self.dropdown = None;
        }

        if !active {
            self.stop_anim();
        }
        let changed = self.scroll_pos.round() as i32 != old_scroll
            || self.nav_bar_y.round() as i32 != old_nav
            || self.page_slide.round() as i32 != old_slide
            || (self.sb_expand * 100.0).round() as i32 != old_sb
            || toggles_changed
            || drop_changed;
        if changed {
            self.mark_dirty();
        }
    }

    fn close_dropdown(&mut self) -> bool {
        if let Some(d) = self.dropdown.as_mut()
            && !d.closing
        {
            d.closing = true;
            d.sb_drag = None;
            d.hover_idx = None;
            self.ensure_anim();
            self.mark_dirty();
            true
        } else {
            false
        }
    }

    fn open_dropdown(&mut self, id: u32, anchor: RECT, items: Vec<(String, bool, bool)>, commands: Vec<String>) {
        if self.dropdown.as_ref().is_some_and(|d| !d.closing && d.id == id) {
            self.close_dropdown();
            return;
        }
        if items.is_empty() {
            return;
        }
        let mut rc = RECT::default();
        unsafe {
            let _ = GetClientRect(self.hwnd, &mut rc);
        }
        let h = rc.bottom.max(1);
        let item_h = self.px(34.0).max(24);
        let pad_y = self.px(5.0);
        let gap = self.px(4.0);
        let margin = self.px(10.0);
        let max_h = self.px(320.0);
        let total_list_h = items.len() as i32 * item_h;
        let desired_h = (total_list_h + 2 * pad_y).min(max_h);
        let space_below = (h - margin - (anchor.bottom + gap)).max(0);
        let space_above = ((anchor.top - gap) - margin).max(0);
        let opens_up = space_below < desired_h && space_above > space_below;
        let avail = if opens_up { space_above } else { space_below };
        let panel_h = desired_h.min(avail.max(item_h + 2 * pad_y)).min((h - 2 * margin).max(item_h + 2 * pad_y));
        let list_h = (panel_h - 2 * pad_y).max(item_h);
        let max_scroll = (total_list_h - list_h).max(0) as f32;
        let checked_idx = items.iter().position(|(_, checked, _)| *checked);
        let init_scroll = checked_idx
            .map(|i| ((i as i32 * item_h) as f32 - (list_h - item_h) as f32 * 0.5).clamp(0.0, max_scroll))
            .unwrap_or(0.0);
        self.dropdown = Some(DropdownFlyout {
            id,
            anchor,
            items,
            commands,
            hover_idx: None,
            scroll_pos: init_scroll,
            scroll_target: init_scroll,
            open_anim: 0.0,
            closing: false,
            sb_drag: None,
            panel_rect: RECT::default(),
            list_rect: RECT::default(),
            item_h,
            max_scroll,
            sb_track: RECT::default(),
            sb_thumb: RECT::default(),
            opens_up,
        });
        self.ensure_anim();
        self.mark_dirty();
    }

    fn switch_section(&mut self, sec: Section) {
        self.dropdown = None;
        if self.section != sec {
            self.section = sec;
            self.scroll_pos = 0.0;
            self.scroll_target = 0.0;
            self.hover = None;
            self.sb_drag = None;
            self.nav_bar_target = Self::nav_item_center_y(self.s, sec);
            self.page_slide = 14.0 * self.s;
            self.ensure_anim();
            self.mark_dirty();
        }
    }

    fn apply_snapshot(&mut self, snap: Snapshot) {
        if !self.snap_received {
            self.snap_received = true;
            unsafe {
                let _ = KillTimer(Some(self.hwnd), TIMER_HELLO_RETRY);
            }
        }
        let lang_changed = self.snap.lang != snap.lang;
        self.snap = snap;
        if lang_changed {
            crate::i18n::set_language(&self.snap.lang);
            self.cached_langs = CachedLangs::load();
            unsafe {
                let _ = SetWindowTextW(self.hwnd, &HSTRING::from(format!("{} - BatteryHub", tr("Settings"))));
            }
        }
        if let Some(sel) = &self.selected_device {
            if !self.snap.devices.iter().any(|(d, _)| !d.is_system() && &d.key == sel) {
                self.selected_device = self.snap.devices.iter().find(|(d, _)| !d.is_system()).map(|(d, _)| d.key.clone());
            }
        } else {
            self.selected_device = self.snap.devices.iter().find(|(d, _)| !d.is_system()).map(|(d, _)| d.key.clone());
        }
        if let Some(sel) = &self.selected_sensor
            && !self.snap.devices.iter().any(|(d, _)| d.is_system() && &d.key == sel)
        {
            self.selected_sensor = None;
        }
        self.refresh_device_cache();
        self.refresh_profile_cache();
        self.mark_dirty();
    }

    fn current_device(&self) -> Option<(usize, &DeviceStatus)> {
        let is_system = self.section == Section::Sensors;
        let selected = if is_system { self.selected_sensor.as_deref() } else { self.selected_device.as_deref() };
        if let Some(key) = selected
            && let Some((i, (d, _))) = self.snap.devices.iter().enumerate().find(|(_, (d, _))| d.is_system() == is_system && d.key == key)
        {
            return Some((i, d));
        }
        if is_system {
            return None;
        }
        self.snap.devices.iter().enumerate().find(|(_, (d, _))| d.is_system() == is_system).map(|(i, (d, _))| (i, d))
    }

    fn max_scroll(&self, client_h: i32) -> f32 {
        let header_h = self.px(64.0);
        let view_h = (client_h - header_h - self.px(12.0)).max(1);
        (self.content_h - view_h).max(0) as f32
    }

    fn point_in_rect(r: RECT, x: i32, y: i32) -> bool {
        x >= r.left && x < r.right && y >= r.top && y < r.bottom
    }

    fn paint(&mut self, hdc: HDC) {
        let mut rc = RECT::default();
        unsafe {
            if IsIconic(self.hwnd).as_bool() {
                return;
            }
            let _ = GetClientRect(self.hwnd, &mut rc);
        }
        if rc.right <= 0 || rc.bottom <= 0 {
            return;
        }
        let (w, h) = (rc.right, rc.bottom);
        if !self.dirty
            && let Some(b) = self.buf.as_ref()
            && b.size() == (w, h)
        {
            b.blit(hdc);
            return;
        }
        if Buffer::resize_or_new(&mut self.buf, w, h).is_none() {
            return;
        }
        let Some(mut b) = self.buf.take() else { return };
        self.dirty = false;
        let t = self.theme;
        b.set_alpha_mode(self.mica);
        b.set_clip(None);
        self.hits.clear();
        if self.mica {
            b.clear_transparent();
        } else {
            b.clear(t.bg);
        }

        let nav_w = self.px(218.0);
        let header_h = self.px(64.0);
        let pad = self.px(24.0);
        let content_x = nav_w + pad;
        let content_w = (w - nav_w - 2 * pad - self.px(12.0)).max(self.px(260.0));
        let view_top = header_h;
        let view_bottom = h - self.px(10.0);

        let max_sc = self.max_scroll(h);
        self.scroll_target = self.scroll_target.clamp(0.0, max_sc);
        self.scroll_pos = self.scroll_pos.clamp(0.0, max_sc);

        // Clip scrolled content cleanly so transparent Mica header & bottom edge stay untouched.
        b.set_clip(Some(RECT { left: nav_w, top: view_top, right: w, bottom: view_bottom }));
        let start_y = view_top - self.scroll_pos.round() as i32 + self.page_slide.round() as i32;
        let open_drop_id = self.dropdown.as_ref().filter(|d| !d.closing).map(|d| d.id);
        let end_y = {
            let mut ctx = LayoutCtx {
                b: &mut b,
                fonts: &mut self.fonts,
                hits: &mut self.hits,
                toggles: &mut self.toggles,
                theme: t,
                mica: self.mica,
                s: self.s,
                hover: if open_drop_id.is_some() { None } else { self.hover },
                open_dropdown: open_drop_id,
                x: content_x,
                w: content_w,
                y: start_y,
                view_top,
                view_bottom,
            };
            match self.section {
                Section::Widget => paint_widget(&mut ctx, &self.snap),
                Section::Sensors => paint_sensors(&mut ctx, &self.snap, self.sensor_tab, self.selected_sensor.as_deref(), self.cached_sensor.as_ref(), self.cached_sensor_defaults),
                Section::Devices => paint_devices(&mut ctx, &self.snap, self.selected_device.as_deref(), self.cached_device.as_ref()),
                Section::Defaults => paint_defaults(&mut ctx, self.selected_profile, &self.cached_profile),
                Section::General => paint_general(&mut ctx, &self.snap, &self.cached_langs),
                Section::Help => paint_help(&mut ctx, &self.snap),
            }
            ctx.y + self.px(16.0)
        };
        b.set_clip(None);
        self.content_h = (end_y - start_y).max(0);
        let max_sc = self.max_scroll(h);
        if self.scroll_target > max_sc {
            self.scroll_target = max_sc;
        }
        if self.scroll_pos > max_sc {
            self.scroll_pos = max_sc;
        }
        // Kick animation timer if any toggle target changed from its displayed value.
        if self.toggles.values().any(|(cur, tar)| (*tar - *cur).abs() > 0.01) {
            self.ensure_anim();
        }

        // Fixed header title over seamless Mica backdrop
        let tf = self.fonts.get(self.px(22.0), 600, Face::Display);
        b.text(&self.section.label(), tf, t.text, rect(content_x, self.px(18.0), content_w, self.px(34.0)), DT_LEFT | DT_VCENTER | DT_SINGLELINE);

        // Interactive Windows 11 overlay scrollbar
        if max_sc > 0.5 && view_bottom > view_top {
            let track_h = (view_bottom - view_top) as f32;
            let min_thumb = (32.0 * self.s).min(track_h);
            let thumb_h = (track_h * track_h / self.content_h.max(1) as f32).clamp(min_thumb, track_h);
            let frac = (self.scroll_pos / max_sc).clamp(0.0, 1.0);
            let ty = view_top as f32 + frac * (track_h - thumb_h);
            let tw = (4.0 + 4.0 * self.sb_expand) * self.s;
            let margin_r = 6.0 * self.s;
            let tx = w as f32 - margin_r - tw;
            let hit_w = self.px(18.0);
            self.sb_track = RECT { left: w - hit_w, top: view_top, right: w, bottom: view_bottom };
            self.sb_thumb = RECT { left: w - hit_w, top: ty.floor() as i32, right: w, bottom: (ty + thumb_h).ceil() as i32 };
            if self.sb_expand > 0.05 {
                let track_col = if t.dark { rgb(255, 255, 255) } else { rgb(0, 0, 0) };
                b.rrect(tx - 1.0 * self.s, view_top as f32, tw + 2.0 * self.s, track_h, (tw + 2.0 * self.s) / 2.0, track_col, 0.05 * self.sb_expand);
            }
            let thumb_alpha = 0.45 + 0.30 * self.sb_expand;
            b.rrect(tx, ty, tw, thumb_h, tw / 2.0, t.dim, thumb_alpha);
        } else {
            self.sb_track = RECT::default();
            self.sb_thumb = RECT::default();
        }

        // Left sidebar (translucent Mica glass when enabled)
        if self.mica {
            let div_col = if t.dark { rgb(255, 255, 255) } else { rgb(0, 0, 0) };
            b.fill_alpha(nav_w - 1, 0, 1, h, div_col, 0.08);
        } else {
            b.fill(0, 0, nav_w, h, t.bg);
            b.fill(nav_w - 1, 0, 1, h, t.stroke);
        }
        let brand_f = self.fonts.get(self.px(16.0), 600, Face::Display);
        b.text("BatteryHub", brand_f, t.text, rect(self.px(18.0), self.px(18.0), nav_w - self.px(36.0), self.px(24.0)), DT_LEFT | DT_SINGLELINE);
        let ver_f = self.fonts.get(self.px(11.0), 400, Face::Text);
        b.text(&format!("v{}", crate::install::VERSION), ver_f, t.faint, rect(self.px(18.0), self.px(42.0), nav_w - self.px(36.0), self.px(16.0)), DT_LEFT | DT_SINGLELINE);

        let mut ny = self.px(70.0);
        let nh = self.px(38.0);
        for (i, sec) in Section::ALL.into_iter().enumerate() {
            let id = ID_NAV_BASE + i as u32;
            let nr = rect(self.px(10.0), ny, nav_w - self.px(20.0), nh);
            let hv = if self.hover == Some(id) { 1.0 } else { 0.0 };
            gui::nav_item(&mut b, &mut self.fonts, &t, self.s, nr, sec.icon(), &sec.label(), self.section == sec, hv, false);
            self.hits.add(nr, id);
            ny += nh + self.px(4.0);
        }
        // Gliding Win11 active accent pill
        let bar_h = 16.0 * self.s;
        b.rrect(self.px(10.0) as f32 + 1.0 * self.s, self.nav_bar_y - bar_h / 2.0, 3.0 * self.s, bar_h, 1.5 * self.s, t.accent, 1.0);

        // Windows 11 Fluent dropdown flyout (drawn above all page & chrome layers)
        if let Some(d) = self.dropdown.as_mut() {
            if let Some(fresh_anchor) = self.hits.rect_of(d.id) {
                d.anchor = fresh_anchor;
            }
            paint_dropdown(&mut b, &mut self.fonts, &t, self.s, w, h, d);
        }

        b.blit(hdc);
        self.buf = Some(b);
    }

    fn popup(&self, anchor: RECT, items: Vec<(String, bool, bool)>, commands: Vec<String>) -> ClickAction {
        ClickAction::Popup { anchor, items, commands }
    }

    fn prepare_click(&mut self, id: u32) -> ClickAction {
        let anchor = self.hits.rect_of(id).unwrap_or_default();
        let cmd = |s: &str| ClickAction::SendCmd(s.to_string());
        match id {
            id if (ID_NAV_BASE..ID_NAV_BASE + Section::ALL.len() as u32).contains(&id) => {
                let sec = Section::ALL[(id - ID_NAV_BASE) as usize];
                self.switch_section(sec);
                ClickAction::None
            }
            // Widget
            ID_SHOW_EMPTY => cmd("toggle:show_empty"),
            ID_ICONS_MODE => cmd("toggle:icons_mode"),
            ID_BACKGROUND => cmd("toggle:background"),
            ID_GREY_CARD => cmd("toggle:grey_card"),
            ID_COMPACT => cmd("toggle:compact"),
            id if (ID_SIDE_BASE..ID_SIDE_BASE + 4).contains(&id) => ClickAction::SendCmd(format!("set:side:{}", id - ID_SIDE_BASE)),
            ID_OFFSET_DEC => cmd("action:offset_right"),
            ID_OFFSET_INC => cmd("action:offset_left"),
            ID_OFFSET_DROP => {
                let presets: [u32; 11] = [0, 20, 40, 60, 80, 100, 120, 140, 160, 180, 200];
                let mut items = Vec::with_capacity(presets.len() + 2);
                let mut cmds = Vec::with_capacity(presets.len() + 2);
                for &px in &presets {
                    let lbl = if px == 0 { tr("Next to the notification area") } else { trf("{px} px to the left", &[("px", &px.to_string())]) };
                    items.push((lbl, px == self.snap.offset, true));
                    cmds.push(format!("set:offset:{px}"));
                }
                items.push((tr("Move 10 px left"), false, self.snap.offset < POSITION_MAX));
                cmds.push("action:offset_left".to_string());
                items.push((tr("Move 10 px right"), false, self.snap.offset > 0));
                cmds.push("action:offset_right".to_string());
                self.popup(anchor, items, cmds)
            }
            ID_BEGIN_MOVE => cmd("action:begin_move"),
            ID_HEIGHT_DEC => cmd("action:height_up"),
            ID_HEIGHT_INC => cmd("action:height_down"),
            ID_HEIGHT_DROP => {
                let presets: [i32; 7] = [-15, -10, -5, 0, 5, 10, 15];
                let mut items = Vec::with_capacity(presets.len() + 2);
                let mut cmds = Vec::with_capacity(presets.len() + 2);
                for &px in &presets {
                    items.push((height_label(px), px == self.snap.offset_y, true));
                    cmds.push(format!("set:offset_y:{px}"));
                }
                items.push((tr("Move 10 px up"), false, self.snap.offset_y > -HEIGHT_MAX));
                cmds.push("action:height_up".to_string());
                items.push((tr("Move 10 px down"), false, self.snap.offset_y < HEIGHT_MAX));
                cmds.push("action:height_down".to_string());
                self.popup(anchor, items, cmds)
            }
            ID_MONITOR_DROP => {
                let mut items = vec![
                    (tr("All monitors"), self.snap.choice == "all", true),
                    (tr("Main monitor only"), self.snap.choice == "main" || self.snap.choice == self.snap.primary_monitor_id, true),
                ];
                let mut cmds = vec!["set:monitor:all".to_string(), "set:monitor:main".to_string()];
                for (mid, label) in &self.snap.monitors {
                    items.push((trf("{monitor} only", &[("monitor", label)]), self.snap.choice == *mid, true));
                    cmds.push(format!("set:monitor:{mid}"));
                }
                self.popup(anchor, items, cmds)
            }
            ID_MIRRORING => cmd("toggle:mirroring"),
            ID_LOCK_ORDER => cmd("toggle:lock_order"),
            ID_RING => cmd("toggle:ring"),
            ID_SHOW_BAR => cmd("toggle:show_bar"),
            ID_SHOW_PERCENT => cmd("toggle:show_percent"),
            ID_TEXT_SIZE_DROP => {
                let cur = if self.snap.text_size == 0 { TEXT_SIZE_DEFAULT } else { self.snap.text_size };
                let items = TEXT_SIZES.iter().map(|(sz, lbl)| (tr(lbl), *sz == cur, true)).collect();
                let cmds = TEXT_SIZES.iter().map(|(sz, _)| format!("set:text_size:{sz}")).collect();
                self.popup(anchor, items, cmds)
            }
            ID_TEXT_BOLD => cmd("toggle:text_bold"),
            ID_CHARGE_ANIM => cmd("toggle:charge_anim"),
            ID_LEVEL_COLORS => cmd("toggle:level_colors"),
            ID_BADGES => cmd("toggle:badges"),
            ID_CAPTIONS => cmd("toggle:captions"),
            // Sensors & Temperature
            ID_LOADS => cmd("toggle:loads"),
            ID_NET => cmd("toggle:net"),
            ID_CPU_TEMP => cmd("toggle:cpu_temp"),
            ID_GPU_TEMP => cmd("toggle:gpu_temp"),
            ID_CPU_ADMIN => cmd("action:cpu_admin"),
            ID_CPU_REMOVE => cmd("action:cpu_remove"),
            ID_TEMP_TEXT => cmd("toggle:temp_text"),
            ID_HOT_DROP => {
                let chosen = if self.snap.hot_from == 0 { crate::sysmon::HOT_C } else { self.snap.hot_from };
                let units = self.snap.units();
                let items = HOT_CHOICES
                    .iter()
                    .map(|&t| (if t < 0 { tr("Never") } else { units.display(f64::from(t)) }, t == chosen, true))
                    .collect();
                let cmds = HOT_CHOICES.iter().map(|&t| format!("set:hot_from:{t}")).collect();
                self.popup(anchor, items, cmds)
            }
            ID_UNIT_C => cmd("set:temp_unit:c"),
            ID_UNIT_F => cmd("set:temp_unit:f"),
            ID_SENS_TAB_OVERVIEW | ID_SENS_TAB_ITEMS => {
                let next = if id == ID_SENS_TAB_ITEMS { 1 } else { 0 };
                if self.sensor_tab != next {
                    self.sensor_tab = next;
                    self.scroll_pos = 0.0;
                    self.scroll_target = 0.0;
                    self.dropdown = None;
                    self.page_slide = 10.0 * self.s;
                    self.ensure_anim();
                    self.mark_dirty();
                }
                ClickAction::None
            }
            ID_SENS_PICK_DEFAULT => {
                if self.selected_sensor.is_some() {
                    self.selected_sensor = None;
                    self.dropdown = None;
                    self.refresh_device_cache();
                    self.mark_dirty();
                }
                ClickAction::None
            }
            ID_SENS_DEF_CARD_OPEN_DROP | ID_SENS_DEF_CARD_DISMISS_DROP | ID_SENS_DEF_COLOR_DROP | ID_SENS_DEF_GLOW => {
                self.prepare_sensor_default_click(id, anchor)
            }
            // Devices & system sensors
            id if (ID_DEV_PICK_BASE..ID_DEV_PICK_BASE + 64).contains(&id) => {
                let idx = (id - ID_DEV_PICK_BASE) as usize;
                if let Some((d, _)) = self.snap.devices.get(idx) {
                    if d.is_system() {
                        self.selected_sensor = Some(d.key.clone());
                    } else {
                        self.selected_device = Some(d.key.clone());
                    }
                    self.dropdown = None;
                    self.refresh_device_cache();
                    self.mark_dirty();
                }
                ClickAction::None
            }
            ID_SENS_FOLLOW | ID_DEV_DASHBOARD | ID_DEV_SPEED_TEST | ID_DEV_RENAME | ID_DEV_RESET_NAME | ID_DEV_CUSTOM_ICON | ID_DEV_RESET_ICON | ID_DEV_BUDS_DROP | ID_DEV_SHOW | ID_DEV_KEEP
            | ID_DEV_BATTERY_ONLY | ID_DEV_RISE_CHARGING | ID_DEV_MOVE_BACK | ID_DEV_MOVE_ON | ID_DEV_CARD_OPEN_DROP | ID_DEV_CARD_DISMISS_DROP | ID_DEV_CARD_CHART
            | ID_DEV_CARD_TIME | ID_DEV_COLOR_DROP | ID_DEV_GLOW | ID_DEV_THRESHOLD_DROP | ID_DEV_RED_ICON | ID_DEV_ALERTS | ID_DEV_JOIN_DROP | ID_DEV_UNMERGE
            | ID_DEV_RESET_HISTORY | ID_DEV_SAVE_PROFILE_DROP => {
                let Some((idx, dev)) = self.current_device().map(|(i, d)| (i, d.clone())) else { return ClickAction::None };
                self.prepare_device_click(id, idx, &dev, anchor)
            }
            // New-device defaults
            id if (ID_PROF_TAB_BASE..ID_PROF_TAB_BASE + DeviceProfile::ALL.len() as u32).contains(&id) => {
                self.selected_profile = (id - ID_PROF_TAB_BASE) as usize;
                self.refresh_profile_cache();
                self.mark_dirty();
                ClickAction::None
            }
            ID_PROF_FOLLOW | ID_PROF_CARD_OPEN_DROP | ID_PROF_CARD_CHART | ID_PROF_CARD_TIME | ID_PROF_COLOR_DROP | ID_PROF_GLOW | ID_PROF_THRESHOLD_DROP | ID_PROF_RED_ICON
            | ID_PROF_ALERTS => self.prepare_profile_click(id, anchor),
            // General
            ID_INTERVAL_DROP => {
                let items = INTERVALS.iter().map(|(m, lbl)| (tr(lbl), *m == self.snap.refresh_minutes, true)).collect();
                let cmds = INTERVALS.iter().map(|(m, _)| format!("set:interval:{m}")).collect();
                self.popup(anchor, items, cmds)
            }
            ID_KEEP_LEVEL_DROP => {
                let items = KEEP_LEVEL_HOURS.iter().map(|(h, lbl)| (tr(lbl), *h == self.snap.keep_hours, true)).collect();
                let cmds = KEEP_LEVEL_HOURS.iter().map(|(h, _)| format!("set:keep_hours:{h}")).collect();
                self.popup(anchor, items, cmds)
            }
            ID_ON_CHANGE => cmd("toggle:on_change"),
            ID_PAUSE_IN_GAMES => cmd("toggle:pause_in_games"),
            ID_MOUSE_DPI => cmd("toggle:mouse_dpi"),
            ID_PS_BT => cmd("toggle:ps_bt"),
            ID_SAME_NAME_PROMPT => cmd("toggle:same_name_prompt"),
            ID_SOUND_TOGGLE => cmd("toggle:sound"),
            ID_SOUND_IMPORT => cmd("action:sound_import"),
            ID_SOUND_TEST => cmd("action:sound_test"),
            ID_SOUND_RESET => cmd("action:sound_reset"),
            ID_LANG_DROP => {
                self.cached_langs = CachedLangs::load();
                let mut items = vec![(format!("{} ({})", tr("Windows language"), self.cached_langs.auto_name), self.snap.lang.is_empty(), true)];
                let mut cmds = vec!["set:lang:".to_string()];
                for (code, name) in &self.cached_langs.langs {
                    items.push((name.clone(), self.snap.lang.eq_ignore_ascii_case(code), true));
                    cmds.push(format!("set:lang:{code}"));
                }
                self.popup(anchor, items, cmds)
            }
            ID_LANG_NEW => cmd("action:lang_new"),
            ID_LANG_FOLDER => cmd("action:lang_folder"),
            ID_AUTOSTART => cmd("toggle:autostart"),
            ID_AUTO_UPDATE => cmd("toggle:auto_update"),
            ID_SILENT_UPDATE => cmd("toggle:silent_update"),
            // Help
            ID_CHECK_UPDATES => cmd("action:check_updates"),
            ID_VERSIONS => cmd("action:versions"),
            ID_REQUEST => ClickAction::OpenReport,
            ID_HELP_GITHUB => cmd("action:help_github"),
            ID_HELP_DISCORD => cmd("action:help_discord"),
            ID_HELP_FREE => cmd("action:help_free"),
            id if (ID_RELEASE_BASE..ID_RELEASE_BASE + 5).contains(&id) => ClickAction::SendCmd(format!("action:help_release:{}", id - ID_RELEASE_BASE)),
            _ => ClickAction::None,
        }
    }

    fn prepare_device_click(&self, id: u32, idx: usize, d: &DeviceStatus, anchor: RECT) -> ClickAction {
        let key = &d.key;
        let cmd = |action: &str| ClickAction::SendCmd(format!("dev:{idx}:{action}"));
        match id {
            ID_SENS_FOLLOW => cmd("toggle_sensor_follow"),
            ID_DEV_DASHBOARD => cmd("dashboard"),
            ID_DEV_SPEED_TEST => cmd("speed_test"),
            ID_DEV_RENAME => cmd("rename"),
            ID_DEV_RESET_NAME => cmd("reset_name"),
            ID_DEV_CUSTOM_ICON => cmd("custom_icon"),
            ID_DEV_RESET_ICON => cmd("reset_icon"),
            ID_DEV_SHOW => cmd("toggle_show"),
            ID_DEV_KEEP => cmd("toggle_keep"),
            ID_DEV_BATTERY_ONLY => cmd("toggle_battery_only"),
            ID_DEV_RISE_CHARGING => cmd("toggle_rise_charging"),
            ID_DEV_MOVE_BACK => cmd("move_back"),
            ID_DEV_MOVE_ON => cmd("move_on"),
            ID_DEV_CARD_CHART => cmd("toggle_card_chart"),
            ID_DEV_CARD_TIME => cmd("toggle_card_time"),
            ID_DEV_GLOW => cmd("toggle_glow"),
            ID_DEV_RED_ICON => cmd("toggle_red_icon"),
            ID_DEV_ALERTS => cmd("alerts"),
            ID_DEV_UNMERGE => cmd("unmerge"),
            ID_DEV_RESET_HISTORY => cmd("reset_history"),
            ID_DEV_BUDS_DROP => {
                let cur = settings::buds_style(SETTINGS_KEY, key);
                let items = BudsStyle::ALL.iter().map(|(st, lbl)| (tr(lbl), *st == cur, true)).collect();
                let cmds = (0..BudsStyle::ALL.len()).map(|i| format!("dev:{idx}:buds:{i}")).collect();
                self.popup(anchor, items, cmds)
            }
            ID_DEV_CARD_OPEN_DROP => {
                let cur = settings::card_open(SETTINGS_KEY, key);
                let modes = [CardOpen::HoverCard, CardOpen::HoverTip, CardOpen::Click, CardOpen::Nothing];
                let items = modes.iter().map(|m| (card_open_label(*m), *m == cur, true)).collect();
                let cmds = modes.iter().map(|m| format!("dev:{idx}:card_open:{}", *m as u32)).collect();
                self.popup(anchor, items, cmds)
            }
            ID_DEV_CARD_DISMISS_DROP => {
                let cur = settings::card_dismiss(SETTINGS_KEY, key);
                let items = vec![
                    (tr("When the mouse leaves the card"), cur == CardDismiss::Away, true),
                    (tr("When I click elsewhere (like Control Center)"), cur == CardDismiss::OutsideClick, true),
                ];
                let cmds = vec![format!("dev:{idx}:card_dismiss:away"), format!("dev:{idx}:card_dismiss:click")];
                self.popup(anchor, items, cmds)
            }
            ID_DEV_COLOR_DROP => {
                let cur = settings::icon_color(SETTINGS_KEY, key);
                let brand_ok = settings::brand_rgb(d.vid).is_some();
                let mut items = vec![
                    (tr("Taskbar colour"), cur == IconColor::Taskbar, true),
                    (tr("Brand colour"), cur == IconColor::Brand && brand_ok, brand_ok),
                ];
                let mut cmds = vec![format!("dev:{idx}:color:taskbar"), format!("dev:{idx}:color:brand")];
                let mut preset = false;
                for (pi, (name, (r, g, b))) in settings::PRESETS.iter().enumerate() {
                    let on = cur == IconColor::Rgb(*r, *g, *b);
                    preset |= on;
                    items.push((tr(name), on, true));
                    cmds.push(format!("dev:{idx}:color:preset:{pi}"));
                }
                let own = matches!(cur, IconColor::Rgb(..)) && !preset;
                items.push((tr("Custom colour..."), own, true));
                cmds.push(format!("dev:{idx}:color:custom"));
                self.popup(anchor, items, cmds)
            }
            ID_DEV_THRESHOLD_DROP => {
                let cur = settings::threshold(SETTINGS_KEY, key);
                let items = settings::THRESHOLDS
                    .iter()
                    .map(|t| {
                        let def = if *t == settings::DEFAULT_THRESHOLD { format!("  ({})", tr("default")) } else { String::new() };
                        (format!("{t}%{def}"), *t == cur, true)
                    })
                    .collect();
                let cmds = settings::THRESHOLDS.iter().map(|t| format!("dev:{idx}:threshold:{t}")).collect();
                self.popup(anchor, items, cmds)
            }
            ID_DEV_JOIN_DROP => {
                let merged = settings::merged_targets(SETTINGS_KEY);
                let all: Vec<&DeviceStatus> = self.snap.devices.iter().map(|(x, _)| x).chain(self.snap.off.iter()).take(settings::MERGE_STRIDE).collect();
                let targets: Vec<usize> = (0..all.len()).filter(|&j| j != idx && !all[j].is_system() && !settings::is_merged(&merged, &all[j].key)).collect();
                let items = targets
                    .iter()
                    .map(|&j| {
                        let other = all[j];
                        let gone = if j < self.snap.devices.len() { String::new() } else { format!(", {}", tr("Disconnected")) };
                        (format!("{} ({}{gone})", other.name, other.via), false, true)
                    })
                    .collect();
                let cmds = targets.iter().map(|&j| format!("dev:{idx}:join:{j}")).collect();
                self.popup(anchor, items, cmds)
            }
            ID_DEV_SAVE_PROFILE_DROP => {
                let defaults = settings::NewDeviceDefaults::from_device(SETTINGS_KEY, key);
                let items = DeviceProfile::ALL.iter().map(|p| (p.label(), p.stored(SETTINGS_KEY) == Some(defaults), true)).collect();
                let cmds = (0..DeviceProfile::ALL.len()).map(|i| format!("dev:{idx}:save_profile:{i}")).collect();
                self.popup(anchor, items, cmds)
            }
            _ => ClickAction::None,
        }
    }

    fn prepare_sensor_default_click(&self, id: u32, anchor: RECT) -> ClickAction {
        let def = settings::sensor_defaults(SETTINGS_KEY);
        match id {
            ID_SENS_DEF_GLOW => ClickAction::SendCmd("sens_def:toggle_glow".to_string()),
            ID_SENS_DEF_CARD_OPEN_DROP => {
                let modes = [CardOpen::HoverCard, CardOpen::HoverTip, CardOpen::Click, CardOpen::Nothing];
                let items = modes.iter().map(|m| (card_open_label(*m), *m == def.open, true)).collect();
                let cmds = modes.iter().map(|m| format!("sens_def:card_open:{}", *m as u32)).collect();
                self.popup(anchor, items, cmds)
            }
            ID_SENS_DEF_CARD_DISMISS_DROP => {
                let items = vec![
                    (tr("When the mouse leaves the card"), def.dismiss == CardDismiss::Away, true),
                    (tr("When I click elsewhere (like Control Center)"), def.dismiss == CardDismiss::OutsideClick, true),
                ];
                let cmds = vec!["sens_def:card_dismiss:away".to_string(), "sens_def:card_dismiss:click".to_string()];
                self.popup(anchor, items, cmds)
            }
            ID_SENS_DEF_COLOR_DROP => {
                let cur = def.color;
                let mut items = vec![(tr("Taskbar colour"), cur == IconColor::Taskbar, true)];
                let mut cmds = vec!["sens_def:color:taskbar".to_string()];
                let mut preset = false;
                for (pi, (name, (r, g, b))) in settings::PRESETS.iter().enumerate() {
                    let on = cur == IconColor::Rgb(*r, *g, *b);
                    preset |= on;
                    items.push((tr(name), on, true));
                    cmds.push(format!("sens_def:color:preset:{pi}"));
                }
                let own = matches!(cur, IconColor::Rgb(..)) && !preset;
                items.push((tr("Custom colour..."), own, true));
                cmds.push("sens_def:color:custom".to_string());
                self.popup(anchor, items, cmds)
            }
            _ => ClickAction::None,
        }
    }

    fn prepare_profile_click(&self, id: u32, anchor: RECT) -> ClickAction {
        let p_idx = self.selected_profile.min(DeviceProfile::ALL.len() - 1);
        let profile = DeviceProfile::ALL[p_idx];
        let values = profile.current(SETTINGS_KEY);
        let cmd = |action: &str| ClickAction::SendCmd(format!("profile:{p_idx}:{action}"));
        match id {
            ID_PROF_FOLLOW => cmd("follow"),
            ID_PROF_CARD_CHART => cmd("toggle_chart"),
            ID_PROF_CARD_TIME => cmd("toggle_time"),
            ID_PROF_GLOW => cmd("toggle_glow"),
            ID_PROF_RED_ICON => cmd("toggle_red"),
            ID_PROF_ALERTS => cmd("alerts"),
            ID_PROF_CARD_OPEN_DROP => {
                let modes = [CardOpen::HoverCard, CardOpen::HoverTip, CardOpen::Click, CardOpen::Nothing];
                let items = modes.iter().map(|m| (card_open_label(*m), *m == values.open, true)).collect();
                let cmds = modes.iter().map(|m| format!("profile:{p_idx}:card_open:{}", *m as u32)).collect();
                self.popup(anchor, items, cmds)
            }
            ID_PROF_COLOR_DROP => {
                let cur = values.color;
                let mut items = vec![(tr("Taskbar colour"), cur == IconColor::Taskbar, true), (tr("Brand colour"), cur == IconColor::Brand, true)];
                let mut cmds = vec![format!("profile:{p_idx}:color:taskbar"), format!("profile:{p_idx}:color:brand")];
                let mut preset = false;
                for (pi, (name, (r, g, b))) in settings::PRESETS.iter().enumerate() {
                    let on = cur == IconColor::Rgb(*r, *g, *b);
                    preset |= on;
                    items.push((tr(name), on, true));
                    cmds.push(format!("profile:{p_idx}:color:preset:{pi}"));
                }
                let own = matches!(cur, IconColor::Rgb(..)) && !preset;
                items.push((tr("Custom colour..."), own, true));
                cmds.push(format!("profile:{p_idx}:color:custom"));
                self.popup(anchor, items, cmds)
            }
            ID_PROF_THRESHOLD_DROP => {
                let items = settings::THRESHOLDS
                    .iter()
                    .map(|t| {
                        let def = if *t == settings::DEFAULT_THRESHOLD { format!("  ({})", tr("default")) } else { String::new() };
                        (format!("{t}%{def}"), *t == values.threshold, true)
                    })
                    .collect();
                let cmds = settings::THRESHOLDS.iter().map(|t| format!("profile:{p_idx}:threshold:{t}")).collect();
                self.popup(anchor, items, cmds)
            }
            _ => ClickAction::None,
        }
    }
}

fn paint_dropdown(b: &mut Buffer, fonts: &mut Fonts, t: &Theme, s: f32, win_w: i32, win_h: i32, d: &mut DropdownFlyout) {
    let px = |v: f32| (v * s).round() as i32;
    let item_h = px(34.0).max(24);
    let pad_y = px(5.0);
    let pad_x = px(5.0);
    let gap = px(4.0);
    let margin = px(10.0);
    let max_h = px(320.0);
    let total_list_h = d.items.len() as i32 * item_h;
    let desired_h = (total_list_h + 2 * pad_y).min(max_h);
    let space_below = (win_h - margin - (d.anchor.bottom + gap)).max(0);
    let space_above = ((d.anchor.top - gap) - margin).max(0);
    let opens_up = space_below < desired_h && space_above > space_below;
    let avail = if opens_up { space_above } else { space_below };
    let full_h = desired_h.min(avail.max(item_h + 2 * pad_y)).min((win_h - 2 * margin).max(item_h + 2 * pad_y));
    let full_list_h = (full_h - 2 * pad_y).max(item_h);
    let max_scroll = (total_list_h - full_list_h).max(0) as f32;
    let needs_scroll = max_scroll > 0.5;

    let item_font = fonts.get(px(13.5), 400, Face::Text);
    let mut max_text_w = 0i32;
    for (label, _, _) in &d.items {
        max_text_w = max_text_w.max(b.measure(label, item_font).cx);
    }
    let anchor_w = (d.anchor.right - d.anchor.left).max(px(120.0));
    let extra_w = px(32.0) + if needs_scroll { px(12.0) } else { 0 };
    let panel_w = (max_text_w + extra_w).clamp(anchor_w, (win_w - 2 * margin).max(anchor_w));
    let mut panel_left = d.anchor.left;
    if panel_left + panel_w > win_w - margin {
        panel_left = d.anchor.right - panel_w;
    }
    panel_left = panel_left.clamp(margin, (win_w - margin - panel_w).max(margin));

    let full_top = if opens_up {
        (d.anchor.top - gap - full_h).max(margin)
    } else {
        (d.anchor.bottom + gap).min((win_h - margin - full_h).max(margin))
    };
    let full_bottom = full_top + full_h;

    let eased = d.open_anim.clamp(0.0, 1.0);
    let vis_h = (full_h as f32 * (0.25 + 0.75 * eased)).round() as i32;
    let slide = ((1.0 - eased) * 6.0 * s * if opens_up { 1.0 } else { -1.0 }).round() as i32;
    let vis_top = if opens_up { full_bottom - vis_h + slide } else { full_top + slide };
    let vis_bottom = vis_top + vis_h;

    d.item_h = item_h;
    d.opens_up = opens_up;
    d.max_scroll = max_scroll;
    d.scroll_target = d.scroll_target.clamp(0.0, max_scroll);
    d.scroll_pos = d.scroll_pos.clamp(0.0, max_scroll);
    d.panel_rect = RECT { left: panel_left, top: full_top, right: panel_left + panel_w, bottom: full_bottom };
    d.list_rect = RECT { left: panel_left + pad_x, top: full_top + pad_y, right: panel_left + panel_w - pad_x, bottom: full_bottom - pad_y };

    b.set_clip(None);
    let rad = 8.0 * s;

    // Elevated Win11 flyout surface + crisp 1 px border (no synthetic shadow bands)
    let panel_bg = if t.dark { rgb(44, 44, 44) } else { rgb(249, 249, 249) };
    let border_col = if t.dark { rgb(255, 255, 255) } else { rgb(0, 0, 0) };
    let panel_a = (eased * 1.4).min(1.0);
    let border_a = 0.14 * panel_a;
    b.rrect(panel_left as f32, vis_top as f32, panel_w as f32, vis_h as f32, rad, panel_bg, panel_a);
    b.rrect_stroke(panel_left as f32, vis_top as f32, panel_w as f32, vis_h as f32, rad, border_col, border_a);

    let clip_list = RECT {
        left: panel_left + 1,
        top: (vis_top + pad_y).max(vis_top + 1),
        right: panel_left + panel_w - 1,
        bottom: (vis_bottom - pad_y).min(vis_bottom - 1),
    };
    if clip_list.bottom <= clip_list.top {
        return;
    }

    let sb_reserve = if needs_scroll { px(12.0) } else { 0 };
    let item_left = panel_left + pad_x;
    let item_right = panel_left + panel_w - pad_x - sb_reserve;
    let scroll_px = d.scroll_pos.round() as i32;

    b.set_clip(Some(clip_list));
    for (i, (label, checked, enabled)) in d.items.iter().enumerate() {
        let iy = vis_top + pad_y + i as i32 * item_h - scroll_px;
        if iy + item_h <= clip_list.top || iy >= clip_list.bottom {
            continue;
        }
        let hovered = d.hover_idx == Some(i) && *enabled;
        let row_r = RECT { left: item_left, top: iy + px(2.0), right: item_right, bottom: iy + item_h - px(2.0) };
        if *checked || hovered {
            let hl_col = if t.dark { rgb(255, 255, 255) } else { rgb(0, 0, 0) };
            let hl_a = match (*checked, hovered) {
                (true, true) => if t.dark { 0.12 } else { 0.085 },
                (false, true) => if t.dark { 0.085 } else { 0.06 },
                (true, false) => if t.dark { 0.065 } else { 0.045 },
                (false, false) => 0.0,
            };
            b.rrect(row_r.left as f32, row_r.top as f32, (row_r.right - row_r.left) as f32, (row_r.bottom - row_r.top) as f32, 4.0 * s, hl_col, hl_a * panel_a);
        }
        if *checked {
            let bar_h = 16.0 * s;
            let bar_y = iy as f32 + (item_h as f32 - bar_h) * 0.5;
            b.rrect(row_r.left as f32 + 1.0 * s, bar_y, 3.0 * s, bar_h, 1.5 * s, t.accent, panel_a);
        }
        if panel_a >= 0.25 {
            let fg = if *enabled { t.text } else { t.faint };
            let text_r = RECT { left: row_r.left + px(11.0), top: iy, right: row_r.right - px(8.0), bottom: iy + item_h };
            b.text(label, item_font, fg, text_r, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS);
        }
    }
    b.set_clip(None);

    // Mini overlay scrollbar inside long flyouts (e.g. Language / Position)
    if needs_scroll {
        let track_top = clip_list.top + px(2.0);
        let track_bottom = clip_list.bottom - px(2.0);
        let track_h = (track_bottom - track_top).max(1) as f32;
        let min_thumb = (24.0 * s).min(track_h);
        let thumb_h = (track_h * full_list_h as f32 / total_list_h.max(1) as f32).clamp(min_thumb, track_h);
        let frac = (d.scroll_pos / max_scroll).clamp(0.0, 1.0);
        let ty = track_top as f32 + frac * (track_h - thumb_h);
        let tw = (if d.sb_drag.is_some() { 6.0 } else { 4.0 }) * s;
        let tx = (panel_left + panel_w) as f32 - 4.0 * s - tw;
        let hit_w = px(14.0);
        d.sb_track = RECT { left: panel_left + panel_w - hit_w, top: track_top, right: panel_left + panel_w, bottom: track_bottom };
        d.sb_thumb = RECT { left: panel_left + panel_w - hit_w, top: ty.floor() as i32, right: panel_left + panel_w, bottom: (ty + thumb_h).ceil() as i32 };
        b.rrect(tx, ty, tw, thumb_h, tw / 2.0, t.dim, (if d.sb_drag.is_some() { 0.78 } else { 0.50 }) * panel_a);
    } else {
        d.sb_track = RECT::default();
        d.sb_thumb = RECT::default();
    }
}

/// Strips trailing Win32 menu-dialog ellipses (`...` / `…`) so Settings buttons and labels
/// read cleanly without duplicating i18n keys.
fn clean_ellipsis(s: &str) -> &str {
    let t = s.trim_end();
    t.strip_suffix("...")
        .or_else(|| t.strip_suffix('\u{2026}'))
        .map_or(t, str::trim_end)
}

/// Removes parenthetical notes (`(...)` / `（...）`) for compact collapsed dropdown buttons;
/// the expanded flyout still shows the full descriptive labels.
fn strip_parenthetical(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut depth = 0u32;
    for ch in s.chars() {
        match ch {
            '(' | '（' => depth += 1,
            ')' | '）' => depth = depth.saturating_sub(1),
            _ if depth == 0 => out.push(ch),
            _ => {}
        }
    }
    let cleaned: String = out.split_whitespace().collect::<Vec<_>>().join(" ");
    if cleaned.is_empty() { s.to_string() } else { cleaned }
}

fn card_open_label(mode: CardOpen) -> String {
    match mode {
        CardOpen::HoverCard | CardOpen::HoverTip => format!("{} · {}", tr("On hover"), tr(mode.label())),
        _ => tr(mode.label()),
    }
}

fn offset_label(px: u32) -> String {
    if px == 0 {
        tr("Next to the notification area")
    } else if [20, 40, 60, 80, 100, 120, 140, 160, 180, 200].contains(&px) {
        trf("{px} px to the left", &[("px", &px.to_string())])
    } else {
        trf("Custom: {px} px to the left", &[("px", &px.to_string())])
    }
}

fn height_label(px: i32) -> String {
    match px {
        0 => tr("Centred"),
        p if [-15, -10, -5].contains(&p) => trf("{px} px up", &[("px", &(-p).to_string())]),
        p if [5, 10, 15].contains(&p) => trf("{px} px down", &[("px", &p.to_string())]),
        p if p < 0 => trf("Custom: {px} px up", &[("px", &(-p).to_string())]),
        p => trf("Custom: {px} px down", &[("px", &p.to_string())]),
    }
}

fn paint_widget(c: &mut LayoutCtx<'_>, s: &Snapshot) {
    // Style & appearance
    c.toggle_row(ID_RING, &tr("Ring style (icon inside a ring filled to the level)"), s.ring, true);
    c.toggle_row(ID_SHOW_BAR, &tr("Show battery bar"), s.show_bar, true);
    c.toggle_row(ID_SHOW_PERCENT, &tr("Show battery percentage"), s.show_percent, true);
    let compact_usable = !s.ring && !s.show_bar && s.show_percent && !s.vertical;
    c.toggle_row(ID_COMPACT, &tr("Icons above percentages (narrower)"), s.compact, compact_usable);
    let cur_sz = if s.text_size == 0 { TEXT_SIZE_DEFAULT } else { s.text_size };
    let sz_label = TEXT_SIZES.iter().find(|(sz, _)| *sz == cur_sz).map_or_else(|| format!("{cur_sz} px"), |(_, l)| tr(l));
    c.dropdown_row(ID_TEXT_SIZE_DROP, &tr("Percentage text size"), &sz_label, true);
    c.toggle_row(ID_TEXT_BOLD, &tr("Bold text"), s.text_bold, true);
    c.toggle_row(ID_CHARGE_ANIM, &tr("Charging animation"), s.charge_anim, true);
    c.toggle_row(ID_LEVEL_COLORS, &tr("Colour by level (green, yellow, red)"), s.level_colors, true);
    c.toggle_row(ID_BADGES, &tr("Show connection icons"), s.badges, true);
    c.toggle_row(ID_CAPTIONS, &tr("Captions for devices of the same kind"), s.captions, true);
    c.toggle_row(ID_BACKGROUND, &tr("Background behind taskbar text (for translucent taskbars)"), s.background, true);
    c.toggle_row(ID_GREY_CARD, &tr("Grey hover card (instead of the taskbar's colour)"), s.grey_card, true);

    c.section_heading(&tr("Widget position"));
    let left_ok = !s.vertical;
    let before_ok = !s.vertical && s.centred;
    let side = if s.vertical { SIDE_RIGHT } else { s.side };
    c.pills_row(
        &tr("Widget position"),
        &[
            (ID_SIDE_BASE + SIDE_RIGHT, tr("Right"), side == SIDE_RIGHT, true),
            (ID_SIDE_BASE + SIDE_ICONS, tr("Next to the icons"), side == SIDE_ICONS, left_ok),
            (ID_SIDE_BASE + SIDE_LEFT, tr("Left"), side == SIDE_LEFT, left_ok),
            (ID_SIDE_BASE + SIDE_BEFORE, tr("Before the icons"), side == SIDE_BEFORE, before_ok),
        ],
    );
    if side == SIDE_FREE {
        c.info_row(&tr("Where you moved it"));
    }
    let align_left = s.side != SIDE_RIGHT;
    let offset_ok = !align_left || s.vertical;
    c.stepper_dropdown_row(
        &tr("Position on the taskbar"),
        &offset_label(s.offset),
        ID_OFFSET_DROP,
        (ID_OFFSET_DEC, s.offset > 0),
        (ID_OFFSET_INC, s.offset < POSITION_MAX),
        offset_ok,
    );
    c.button_row(ID_BEGIN_MOVE, &tr("Change position (move it, then click)"), &tr("Position on the taskbar"), false, !s.vertical);
    c.stepper_dropdown_row(
        &tr("Height on the taskbar"),
        &height_label(s.offset_y),
        ID_HEIGHT_DROP,
        (ID_HEIGHT_DEC, s.offset_y > -HEIGHT_MAX),
        (ID_HEIGHT_INC, s.offset_y < HEIGHT_MAX),
        true,
    );

    if !s.monitors.is_empty() {
        let mon_label = match s.choice.as_str() {
            "all" => tr("All monitors"),
            "main" => tr("Main monitor only"),
            id if id == s.primary_monitor_id => tr("Main monitor only"),
            id => s
                .monitors
                .iter()
                .find(|(mid, _)| mid == id)
                .map_or_else(|| tr("Chosen monitor (not connected, shown on main)"), |(_, l)| trf("{monitor} only", &[("monitor", l)])),
        };
        c.dropdown_row(ID_MONITOR_DROP, &tr("Show widget on"), &mon_label, true);
        c.toggle_row(ID_MIRRORING, &tr("Mirror other widgets"), s.mirroring, true);
    }

    c.toggle_row(ID_SHOW_EMPTY, &tr("Show the icon when no device is connected"), !s.hide_empty, true);
    c.toggle_row(ID_ICONS_MODE, &tr("Show as notification-area icons (Windows arranges them)"), s.icons_mode, true);
    c.toggle_row(ID_LOCK_ORDER, &tr("Lock device positions"), s.lock_order, true);
}

fn paint_sensors(
    c: &mut LayoutCtx<'_>,
    s: &Snapshot,
    sensor_tab: usize,
    selected_key: Option<&str>,
    cached: Option<&CachedDevice>,
    sensor_defaults: settings::SensorDefaults,
) {
    let sensors: Vec<(usize, &DeviceStatus)> = s.devices.iter().enumerate().take(64).filter(|(_, (d, _))| d.is_system()).map(|(i, (d, _))| (i, d)).collect();
    let tab = sensor_tab.min(1);

    // Top sub-tabs: Overview (global switches + temperature) vs Customize (shared default + per-sensor)
    let tab_h = c.px(32.0);
    let tab_gap = c.px(8.0);
    let tf = c.fonts.get(c.px(13.0), 400, Face::Text);
    let overview_lbl = tr("Overview");
    let items_lbl = if sensors.is_empty() {
        tr("Customize")
    } else {
        format!("{}  ({})", tr("Customize"), sensors.len())
    };
    let mut tx = c.x;
    for (id, lbl, active) in [
        (ID_SENS_TAB_OVERVIEW, &overview_lbl, tab == 0),
        (ID_SENS_TAB_ITEMS, &items_lbl, tab == 1),
    ] {
        let tw = (c.b.measure(lbl, tf).cx + c.px(24.0)).max(c.px(84.0));
        let trc = rect(tx, c.y, tw, tab_h);
        if c.visible(trc.top, tab_h) {
            gui::pill(c.b, c.fonts, &c.theme, c.s, trc, lbl, active, c.hover_f(id), true);
            c.hit(trc, id);
        }
        tx += tw + tab_gap;
    }
    c.y += tab_h + c.px(14.0);

    if tab == 0 {
        c.toggle_row(ID_LOADS, &tr("Show CPU, GPU and RAM"), s.loads, true);
        c.toggle_row(ID_NET, &tr("Show network speed"), s.net, true);
        c.section_heading(&tr("Temperature"));
        c.toggle_row(ID_CPU_TEMP, &tr(crate::sysmon::CPU_TEMPERATURE_LABEL), s.cpu_temp, true);
        c.toggle_row(ID_GPU_TEMP, &tr(crate::sysmon::GPU_TEMPERATURE_LABEL), s.gpu_temp, true);
        if !s.cpu_ready {
            let lbl = tr("CPU temperature: allow with administrator rights...");
            c.button_row(ID_CPU_ADMIN, clean_ellipsis(&lbl), &tr("Temperature"), false, true);
        }
        if s.cpu_installed {
            let lbl = tr("Remove the CPU temperature driver...");
            let clean = clean_ellipsis(&lbl);
            c.button_row(ID_CPU_REMOVE, clean, clean, false, true);
        }
        c.toggle_row(ID_TEMP_TEXT, &tr("Show the temperature beside the ring"), s.temp_text, s.ring);
        let chosen = if s.hot_from == 0 { crate::sysmon::HOT_C } else { s.hot_from };
        let units = s.units();
        let hot_label = if chosen < 0 { tr("Never") } else { units.display(f64::from(chosen)) };
        c.dropdown_row(ID_HOT_DROP, &tr("Turn red from"), &hot_label, true);
        c.pills_row(
            &tr("Temperature"),
            &[
                (ID_UNIT_C, TemperatureUnit::Celsius.symbol().to_string(), !s.temp_unit_f, true),
                (ID_UNIT_F, TemperatureUnit::Fahrenheit.symbol().to_string(), s.temp_unit_f, true),
            ],
        );
        return;
    }

    // Selector bar: "Default" (applies to all non-overridden sensors) + each active sensor
    let mut cx = c.x;
    let ch = c.px(32.0);
    let gap = c.px(6.0);
    let f = c.fonts.get(c.px(13.0), 400, Face::Text);
    let sel_idx = selected_key.and_then(|k| sensors.iter().find(|(_, d)| d.key == k).map(|(i, _)| *i));
    let mut row_y = c.y;

    let def_lbl = tr("Default");
    let def_pw = (c.b.measure(&def_lbl, f).cx + c.px(22.0)).max(c.px(64.0)).min(c.w);
    let def_rc = rect(cx, row_y, def_pw, ch);
    if c.visible(def_rc.top, ch) {
        gui::pill(c.b, c.fonts, &c.theme, c.s, def_rc, &def_lbl, sel_idx.is_none(), c.hover_f(ID_SENS_PICK_DEFAULT), true);
        c.hit(def_rc, ID_SENS_PICK_DEFAULT);
    }
    cx += def_pw + gap;

    for &(i, d) in &sensors {
        let lbl = format!("{}  ({})", d.name, d.level_in(s.units()));
        let pw = (c.b.measure(&lbl, f).cx + c.px(20.0)).min(c.w);
        if cx > c.x && cx + pw > c.x + c.w {
            cx = c.x;
            row_y += ch + gap;
        }
        let id = ID_DEV_PICK_BASE + i as u32;
        let prc = rect(cx, row_y, pw, ch);
        if c.visible(prc.top, ch) {
            gui::pill(c.b, c.fonts, &c.theme, c.s, prc, &lbl, sel_idx == Some(i), c.hover_f(id), true);
            c.hit(prc, id);
        }
        cx += pw + gap;
    }
    c.y = row_y + ch + c.px(12.0);

    // Default customization: applies to every sensor that has not been overridden individually
    let Some(sel_idx) = sel_idx else {
        c.info_row(&tr("Applies to items without custom settings"));
        c.dropdown_row(ID_SENS_DEF_CARD_OPEN_DROP, &tr(settings::INFORMATION_DISPLAY), &card_open_label(sensor_defaults.open), true);
        if sensor_defaults.open == CardOpen::Click {
            let dismiss_lbl = if sensor_defaults.dismiss == CardDismiss::Away {
                tr("When the mouse leaves the card")
            } else {
                tr("When I click elsewhere (like Control Center)")
            };
            c.dropdown_row(ID_SENS_DEF_CARD_DISMISS_DROP, &tr("Close the card"), &dismiss_lbl, true);
        }
        c.dropdown_row(ID_SENS_DEF_COLOR_DROP, &tr("Icon colour"), &settings::icon_color_label(sensor_defaults.color), true);
        c.toggle_row(ID_SENS_DEF_GLOW, &tr("Glowing icon"), sensor_defaults.glow, true);
        return;
    };

    // Per-sensor display customization (CPU, GPU, RAM, temperatures, network)
    let Some(cd) = cached else { return };
    let (d, _) = &s.devices[sel_idx];
    let network = d.kind == DeviceKind::Network;

    let mut quick: Vec<(u32, String, bool, bool)> = Vec::new();
    if network {
        quick.push((ID_DEV_SPEED_TEST, clean_ellipsis(&tr("Internet speed test (browser)...")).to_string(), false, true));
    }
    quick.push((ID_DEV_RENAME, clean_ellipsis(&tr("Rename device...")).to_string(), false, true));
    if s.renamed.contains(&d.key) {
        quick.push((ID_DEV_RESET_NAME, tr("Use the device's own name"), false, true));
    }
    let refs: Vec<(u32, &str, bool, bool)> = quick.iter().map(|(id, l, p, e)| (*id, l.as_str(), *p, *e)).collect();
    c.action_buttons_row(&d.name, &refs);

    let shown = !s.hidden.contains(&d.key);
    c.toggle_row(ID_DEV_SHOW, &tr("Show on the taskbar"), shown, true);

    let free = !s.lock_order;
    let same = |j: usize| s.devices.get(j).is_some_and(|(o, _)| o.is_system());
    let (back_lbl, on_lbl) = if s.vertical { (tr("Move up"), tr("Move down")) } else { (tr("Move left"), tr("Move right")) };
    c.action_buttons_row(
        &tr("Position on the taskbar"),
        &[
            (ID_DEV_MOVE_BACK, &back_lbl, false, free && sel_idx > 0 && same(sel_idx - 1)),
            (ID_DEV_MOVE_ON, &on_lbl, false, free && same(sel_idx + 1)),
        ],
    );

    if !network {
        let custom_raw = tr("Custom icon...");
        let custom_lbl = clean_ellipsis(&custom_raw);
        let reset_lbl = tr("Use the built-in icon");
        c.action_buttons_row(
            custom_lbl,
            &[(ID_DEV_CUSTOM_ICON, custom_lbl, false, true), (ID_DEV_RESET_ICON, &reset_lbl, false, cd.has_custom_icon)],
        );
    }

    c.section_heading(&tr(settings::INFORMATION_DISPLAY));
    let following = !cd.sensor_overridden;
    c.toggle_row(ID_SENS_FOLLOW, &tr("Follow defaults"), following, true);
    let editable = !following;
    let mode = cd.card_open;
    c.dropdown_row(ID_DEV_CARD_OPEN_DROP, &tr(settings::INFORMATION_DISPLAY), &card_open_label(mode), editable);
    if mode == CardOpen::Click {
        let dismiss_lbl = if cd.card_dismiss == CardDismiss::Away {
            tr("When the mouse leaves the card")
        } else {
            tr("When I click elsewhere (like Control Center)")
        };
        c.dropdown_row(ID_DEV_CARD_DISMISS_DROP, &tr("Close the card"), &dismiss_lbl, editable);
    }
    c.dropdown_row(ID_DEV_COLOR_DROP, &tr("Icon colour"), &settings::icon_color_label(cd.icon_color), editable);
    if !network {
        c.toggle_row(ID_DEV_GLOW, &tr("Glowing icon"), cd.glow, editable);
    }
}

fn paint_devices(c: &mut LayoutCtx<'_>, s: &Snapshot, selected_key: Option<&str>, cached: Option<&CachedDevice>) {
    let devices: Vec<(usize, &DeviceStatus)> = s.devices.iter().enumerate().take(64).filter(|(_, (d, _))| !d.is_system()).map(|(i, (d, _))| (i, d)).collect();
    if devices.is_empty() {
        c.info_row(&tr("BatteryHub: no devices found"));
        return;
    }
    let Some(cd) = cached else { return };
    // Device selector chip bar (wireless / battery devices only)
    let mut cx = c.x;
    let cy = c.y;
    let ch = c.px(32.0);
    let gap = c.px(6.0);
    let f = c.fonts.get(c.px(13.0), 400, Face::Text);
    let sel_idx = selected_key
        .and_then(|k| devices.iter().find(|(_, d)| d.key == k).map(|(i, _)| *i))
        .unwrap_or(devices[0].0);
    let mut row_y = cy;
    for &(i, d) in &devices {
        let lbl = format!("{}  ({})", d.name, d.charge_text());
        let pw = (c.b.measure(&lbl, f).cx + c.px(20.0)).min(c.w);
        if cx > c.x && cx + pw > c.x + c.w {
            cx = c.x;
            row_y += ch + gap;
        }
        let id = ID_DEV_PICK_BASE + i as u32;
        let prc = rect(cx, row_y, pw, ch);
        if c.visible(prc.top, ch) {
            gui::pill(c.b, c.fonts, &c.theme, c.s, prc, &lbl, i == sel_idx, c.hover_f(id), true);
            c.hit(prc, id);
        }
        cx += pw + gap;
    }
    c.y = row_y + ch + c.px(12.0);

    let (d, _) = &s.devices[sel_idx];
    let only = cd.only;

    // Quick actions row
    let mut quick: Vec<(u32, String, bool, bool)> = vec![
        (ID_DEV_DASHBOARD, clean_ellipsis(&tr("Dashboard...")).to_string(), true, true),
        (ID_DEV_RENAME, clean_ellipsis(&tr("Rename device...")).to_string(), false, true),
    ];
    if s.renamed.contains(&d.key) {
        quick.push((ID_DEV_RESET_NAME, tr("Use the device's own name"), false, true));
    }
    let refs: Vec<(u32, &str, bool, bool)> = quick.iter().map(|(id, l, p, e)| (*id, l.as_str(), *p, *e)).collect();
    c.action_buttons_row(&d.name, &refs);

    let shown = !s.hidden.contains(&d.key);
    c.toggle_row(ID_DEV_SHOW, &tr("Show on the taskbar"), shown, true);
    c.toggle_row(ID_DEV_KEEP, &tr("Keep on the taskbar when disconnected"), cd.is_kept, true);

    // Order
    let free = !s.lock_order;
    let same = |j: usize| s.devices.get(j).is_some_and(|(o, _)| !o.is_system());
    let (back_lbl, on_lbl) = if s.vertical { (tr("Move up"), tr("Move down")) } else { (tr("Move left"), tr("Move right")) };
    c.action_buttons_row(
        &tr("Position on the taskbar"),
        &[
            (ID_DEV_MOVE_BACK, &back_lbl, false, free && sel_idx > 0 && same(sel_idx - 1)),
            (ID_DEV_MOVE_ON, &on_lbl, false, free && same(sel_idx + 1)),
        ],
    );

    // Custom icon & earbuds layout
    let custom_raw = tr("Custom icon...");
    let custom_lbl = clean_ellipsis(&custom_raw);
    let reset_lbl = tr("Use the built-in icon");
    c.action_buttons_row(
        custom_lbl,
        &[(ID_DEV_CUSTOM_ICON, custom_lbl, false, true), (ID_DEV_RESET_ICON, &reset_lbl, false, cd.has_custom_icon)],
    );
    if d.kind == DeviceKind::Earbuds && d.buds.is_some() {
        let cur_lbl = BudsStyle::ALL.iter().find(|(st, _)| *st == cd.buds_style).map_or_else(String::new, |(_, l)| tr(l));
        c.dropdown_row(ID_DEV_BUDS_DROP, &tr("Earbuds battery layout"), &cur_lbl, true);
    }

    // Inheritable appearance & card options
    c.section_heading(&tr(settings::INFORMATION_DISPLAY));
    let mode = cd.card_open;
    c.dropdown_row(ID_DEV_CARD_OPEN_DROP, &tr(settings::INFORMATION_DISPLAY), &card_open_label(mode), true);
    if mode == CardOpen::Click {
        let dismiss_lbl = if cd.card_dismiss == CardDismiss::Away {
            tr("When the mouse leaves the card")
        } else {
            tr("When I click elsewhere (like Control Center)")
        };
        c.dropdown_row(ID_DEV_CARD_DISMISS_DROP, &tr("Close the card"), &dismiss_lbl, true);
    }
    if mode.details() && !only {
        c.toggle_row(ID_DEV_CARD_CHART, &tr("Battery chart on the card"), cd.card_chart, true);
        c.toggle_row(ID_DEV_CARD_TIME, &tr("Time left on the card"), cd.card_time, true);
    }
    c.dropdown_row(ID_DEV_COLOR_DROP, &tr("Icon colour"), &settings::icon_color_label(cd.icon_color), true);
    c.toggle_row(ID_DEV_GLOW, &tr("Glowing icon"), cd.glow, true);

    let th = cd.threshold;
    c.dropdown_row(ID_DEV_THRESHOLD_DROP, &trf("Red warning at or below {level}%", &[("level", &th.to_string())]), &format!("{th}%"), true);
    c.toggle_row(ID_DEV_RED_ICON, &tr("Red icon at the warning level"), cd.red_icon, true);
    let alerts_raw = tr("Battery alerts...");
    let alerts_clean = clean_ellipsis(&alerts_raw);
    let alert_btn = format!("{alerts_clean}  ·  {}%", cd.notify_threshold);
    c.button_row(ID_DEV_ALERTS, alerts_clean, &alert_btn, false, true);
    c.toggle_row(ID_DEV_BATTERY_ONLY, &tr("Battery only (no history, statistics or forecast)"), only, true);
    if d.kind == DeviceKind::Phone {
        c.toggle_row(ID_DEV_RISE_CHARGING, &tr("Rising level means charging (experimental)"), cd.rise_charging, true);
    }

    // Connection merging
    if cd.is_merged && !cd.was_separated {
        c.button_row(ID_DEV_UNMERGE, &tr("Separate the connections again"), &tr("Separate the connections again"), false, true);
    } else if cd.has_join_targets {
        c.dropdown_row(ID_DEV_JOIN_DROP, &tr("Join with another connection"), &tr("Join with another connection"), true);
    }

    c.dropdown_row(ID_DEV_SAVE_PROFILE_DROP, &tr("Set as defaults for new devices"), &tr(settings::NEW_DEVICE_PROFILES), true);
    let reset_hist_raw = tr("Reset measurements...");
    let reset_hist = clean_ellipsis(&reset_hist_raw);
    c.button_row(ID_DEV_RESET_HISTORY, reset_hist, reset_hist, false, true);
}

fn paint_defaults(c: &mut LayoutCtx<'_>, selected_profile: usize, cached: &CachedProfile) {
    let p_idx = selected_profile.min(DeviceProfile::ALL.len() - 1);
    let profile = DeviceProfile::ALL[p_idx];
    let items: Vec<(u32, String, bool, bool)> = DeviceProfile::ALL
        .iter()
        .enumerate()
        .map(|(i, p)| (ID_PROF_TAB_BASE + i as u32, p.label(), i == p_idx, true))
        .collect();
    // Draw profile tabs wrapping nicely
    let mut cx = c.x;
    let ch = c.px(32.0);
    let gap = c.px(6.0);
    let f = c.fonts.get(c.px(13.0), 400, Face::Text);
    let mut row_y = c.y;
    for (id, lbl, active, _) in &items {
        let pw = (c.b.measure(lbl, f).cx + c.px(20.0)).min(c.w);
        if cx > c.x && cx + pw > c.x + c.w {
            cx = c.x;
            row_y += ch + gap;
        }
        let prc = rect(cx, row_y, pw, ch);
        if c.visible(prc.top, ch) {
            gui::pill(c.b, c.fonts, &c.theme, c.s, prc, lbl, *active, c.hover_f(*id), true);
            c.hit(prc, *id);
        }
        cx += pw + gap;
    }
    c.y = row_y + ch + c.px(12.0);

    let values = cached.values;
    let editable = profile == DeviceProfile::Default || !cached.following;
    if profile != DeviceProfile::Default {
        c.toggle_row(ID_PROF_FOLLOW, &tr("Follow the defaults for all new devices"), cached.following, true);
    }
    c.dropdown_row(ID_PROF_CARD_OPEN_DROP, &tr(settings::INFORMATION_DISPLAY), &card_open_label(values.open), editable);
    if values.open.details() {
        c.toggle_row(ID_PROF_CARD_CHART, &tr("Battery chart on the card"), values.chart, editable);
        c.toggle_row(ID_PROF_CARD_TIME, &tr("Time left on the card"), values.time, editable);
    }
    c.dropdown_row(ID_PROF_COLOR_DROP, &tr("Icon colour"), &settings::icon_color_label(values.color), editable);
    c.toggle_row(ID_PROF_GLOW, &tr("Glowing icon"), values.glow, editable);
    c.dropdown_row(
        ID_PROF_THRESHOLD_DROP,
        &trf("Red warning at or below {level}%", &[("level", &values.threshold.to_string())]),
        &format!("{}%", values.threshold),
        editable,
    );
    c.toggle_row(ID_PROF_RED_ICON, &tr("Red icon at the warning level"), values.red, editable);
    let alerts_raw = tr("Battery alerts...");
    let alerts_clean = clean_ellipsis(&alerts_raw);
    let alert_btn = format!("{alerts_clean}  ·  {}%", values.notify_threshold);
    c.button_row(ID_PROF_ALERTS, alerts_clean, &alert_btn, false, editable);
}

fn paint_general(c: &mut LayoutCtx<'_>, s: &Snapshot, cached_langs: &CachedLangs) {
    let iv_lbl = INTERVALS.iter().find(|(m, _)| *m == s.refresh_minutes).map_or_else(|| format!("{} min", s.refresh_minutes), |(_, l)| tr(l));
    c.dropdown_row(ID_INTERVAL_DROP, &tr("Refresh battery every"), &iv_lbl, true);
    let keep_lbl = KEEP_LEVEL_HOURS.iter().find(|(h, _)| *h == s.keep_hours).map_or_else(|| format!("{} h", s.keep_hours), |(_, l)| tr(l));
    c.dropdown_row(ID_KEEP_LEVEL_DROP, &tr("Keep last level for"), &keep_lbl, true);
    c.toggle_row(ID_ON_CHANGE, &tr("Refresh when a device connects or disconnects"), s.on_change, true);
    c.toggle_row(ID_PAUSE_IN_GAMES, &tr("Pause battery reads while a game is full screen"), s.pause_in_games, true);
    c.toggle_row(ID_MOUSE_DPI, &tr("Mouse DPI on the hover card (Razer, Logitech)"), s.mouse_dpi, true);
    c.toggle_row(ID_PS_BT, &tr("PlayStation battery over Bluetooth (some games then ignore the controller)"), s.ps_bt, true);
    c.toggle_row(ID_SAME_NAME_PROMPT, &tr("Ask to join devices with the same name"), s.same_name_prompt, true);

    c.section_heading(&tr("Low-battery sound"));
    c.toggle_row(ID_SOUND_TOGGLE, &tr("Enable (20% / 10%)"), s.voice_enabled, true);
    let sound_lbl = if s.has_custom_sound {
        let name = if s.sound_name.is_empty() { "low-battery.wav" } else { s.sound_name.as_str() };
        trf("Current: {name}", &[("name", name)])
    } else {
        tr("Current: Windows default sound")
    };
    let imp_raw = tr("Import sound file (.wav)...");
    let imp = clean_ellipsis(&imp_raw);
    let tst = tr("Test sound");
    let rst = tr("Reset to Windows default");
    c.action_buttons_row(&sound_lbl, &[(ID_SOUND_IMPORT, imp, false, true), (ID_SOUND_TEST, &tst, false, true), (ID_SOUND_RESET, &rst, false, s.has_custom_sound)]);

    c.section_heading(&tr("Language"));
    let cur_lang = if s.lang.is_empty() {
        format!("{} ({})", tr("Windows language"), cached_langs.auto_name)
    } else {
        cached_langs.langs.iter().find(|(c, _)| c.eq_ignore_ascii_case(&s.lang)).map_or_else(|| s.lang.clone(), |(_, n)| n.clone())
    };
    c.dropdown_row(ID_LANG_DROP, &tr("Language"), &cur_lang, true);
    let new_raw = tr("Create your own language...");
    let new_l = clean_ellipsis(&new_raw);
    let dir_l = tr("Open the languages folder");
    c.action_buttons_row(&tr("Language"), &[(ID_LANG_NEW, new_l, false, true), (ID_LANG_FOLDER, &dir_l, false, true)]);

    c.section_heading(&tr("Settings"));
    c.toggle_row(ID_AUTOSTART, &tr("Automatically start with Windows"), s.autostart, true);
    c.toggle_row(ID_AUTO_UPDATE, &tr("Automatically check for updates"), s.auto_update, true);
    c.toggle_row(ID_SILENT_UPDATE, &tr("Install updates silently"), s.silent_update, s.auto_update);
}

fn paint_help(c: &mut LayoutCtx<'_>, s: &Snapshot) {
    let upd_raw = if s.update_busy { tr("Checking for updates...") } else { tr("Check for updates...") };
    let upd_lbl = if s.update_busy { upd_raw.as_str() } else { clean_ellipsis(&upd_raw) };
    c.button_row(ID_CHECK_UPDATES, upd_lbl, upd_lbl, true, !s.update_busy);
    let ver_raw = tr("Install another version...");
    let ver_lbl = clean_ellipsis(&ver_raw);
    c.button_row(ID_VERSIONS, ver_lbl, ver_lbl, false, true);
    let req_raw = tr("Request support for a device...");
    let req_lbl = clean_ellipsis(&req_raw);
    c.button_row(ID_REQUEST, req_lbl, req_lbl, false, true);

    c.section_heading(&tr("Help"));
    c.button_row(ID_HELP_GITHUB, &tr("Go to the GitHub page"), "GitHub", false, true);
    c.button_row(ID_HELP_DISCORD, &tr("Join the Discord server"), "Discord", false, true);
    c.button_row(ID_HELP_FREE, &format!("{}  ♥", tr("BatteryHub is free and will stay free")), "♥", false, true);

    c.section_heading(&tr("Recent updates"));
    if s.releases.is_empty() {
        c.info_row(&tr("Loading..."));
    } else {
        for (i, (ver, _)) in s.releases.iter().enumerate().take(5) {
            let lbl = if *ver == crate::install::VERSION { format!("v{ver}  ✓") } else { format!("v{ver}") };
            c.button_row(ID_RELEASE_BASE + i as u32, &lbl, "GitHub", false, true);
        }
    }
}

extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let hdc = BeginPaint(hwnd, &mut ps);
                with(|w| w.paint(hdc));
                let _ = EndPaint(hwnd, &ps);
                LRESULT(0)
            }
            WM_ERASEBKGND => LRESULT(1),
            WM_GETMINMAXINFO => {
                let mmi = &mut *(lp.0 as *mut MINMAXINFO);
                let s = GetDpiForWindow(hwnd).max(96) as f32 / 96.0;
                mmi.ptMinTrackSize = POINT { x: (700.0 * s) as i32, y: (460.0 * s) as i32 };
                LRESULT(0)
            }
            WM_SIZE => {
                if wp.0 == SIZE_MINIMIZED as usize {
                    with(|w| {
                        w.dropdown = None;
                        w.stop_anim();
                    });
                } else {
                    with(|w| {
                        w.dropdown = None;
                        w.mark_dirty();
                    });
                }
                LRESULT(0)
            }
            WM_ACTIVATE => {
                if (wp.0 & 0xFFFF) as u32 == WA_INACTIVE {
                    with(|w| {
                        w.close_dropdown();
                    });
                }
                DefWindowProcW(hwnd, msg, wp, lp)
            }
            WM_DISPLAYCHANGE | WM_EXITSIZEMOVE => {
                with(|w| w.refresh_display_hz());
                LRESULT(0)
            }
            WM_DPICHANGED => {
                let dpi = (wp.0 & 0xFFFF) as u32;
                let rc = &*(lp.0 as *const RECT);
                let _ = SetWindowPos(hwnd, None, rc.left, rc.top, rc.right - rc.left, rc.bottom - rc.top, SWP_NOZORDER | SWP_NOACTIVATE);
                with(|w| {
                    w.dropdown = None;
                    w.s = dpi.max(96) as f32 / 96.0;
                    w.nav_bar_target = Win::nav_item_center_y(w.s, w.section);
                    w.nav_bar_y = w.nav_bar_target;
                    w.fonts.clear();
                    w.refresh_display_hz();
                    w.mark_dirty();
                });
                LRESULT(0)
            }
            WM_SETTINGCHANGE => {
                with(|w| {
                    let t = Theme::current();
                    if t.dark != w.theme.dark {
                        w.theme = t;
                        w.mica = gui::enable_mica(hwnd, &w.theme);
                        w.mark_dirty();
                    }
                });
                LRESULT(0)
            }
            WM_LBUTTONDOWN => {
                let x = (lp.0 & 0xFFFF) as i16 as i32;
                let y = ((lp.0 >> 16) & 0xFFFF) as i16 as i32;
                with(|w| {
                    w.suppress_click = false;
                    if let Some(d) = w.dropdown.as_mut().filter(|d| !d.closing) {
                        if d.max_scroll > 0.5 && Win::point_in_rect(d.sb_thumb, x, y) {
                            d.sb_drag = Some((y, d.scroll_pos));
                            d.scroll_target = d.scroll_pos;
                            SetCapture(hwnd);
                            w.mark_dirty();
                        } else if d.max_scroll > 0.5 && Win::point_in_rect(d.sb_track, x, y) {
                            let track_h = (d.sb_track.bottom - d.sb_track.top).max(1) as f32;
                            let thumb_h = (d.sb_thumb.bottom - d.sb_thumb.top).max(1) as f32;
                            let travel = (track_h - thumb_h).max(1.0);
                            let frac = ((y - d.sb_track.top) as f32 - thumb_h * 0.5) / travel;
                            let next = (frac.clamp(0.0, 1.0) * d.max_scroll).clamp(0.0, d.max_scroll);
                            d.scroll_pos = next;
                            d.scroll_target = next;
                            d.sb_drag = Some((y, next));
                            SetCapture(hwnd);
                            w.mark_dirty();
                        } else if Win::point_in_rect(d.panel_rect, x, y) {
                            // Selection happens cleanly on WM_LBUTTONUP.
                        } else {
                            // Clicking outside the flyout (including its trigger button) animates it closed without reopening.
                            w.close_dropdown();
                            w.suppress_click = true;
                            w.hover = w.hits.at(x, y);
                        }
                        return;
                    }
                    if Win::point_in_rect(w.sb_thumb, x, y) {
                        w.sb_drag = Some((y, w.scroll_pos));
                        w.scroll_target = w.scroll_pos;
                        SetCapture(hwnd);
                        w.ensure_anim();
                        w.mark_dirty();
                    } else if Win::point_in_rect(w.sb_track, x, y) {
                        let mut rc = RECT::default();
                        let _ = GetClientRect(hwnd, &mut rc);
                        let max_sc = w.max_scroll(rc.bottom);
                        let track_h = (w.sb_track.bottom - w.sb_track.top).max(1) as f32;
                        let thumb_h = (w.sb_thumb.bottom - w.sb_thumb.top).max(1) as f32;
                        let travel = (track_h - thumb_h).max(1.0);
                        let frac = ((y - w.sb_track.top) as f32 - thumb_h * 0.5) / travel;
                        let next = (frac.clamp(0.0, 1.0) * max_sc).clamp(0.0, max_sc);
                        w.scroll_target = next;
                        w.sb_drag = Some((y, next));
                        w.scroll_pos = next;
                        SetCapture(hwnd);
                        w.ensure_anim();
                        w.mark_dirty();
                    }
                });
                LRESULT(0)
            }
            WM_MOUSEMOVE => {
                let x = (lp.0 & 0xFFFF) as i16 as i32;
                let y = ((lp.0 >> 16) & 0xFFFF) as i16 as i32;
                with(|w| {
                    if !w.tracking {
                        let mut tme = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
                        let _ = TrackMouseEvent(&mut tme);
                        w.tracking = true;
                    }
                    if let Some(d) = w.dropdown.as_mut().filter(|d| !d.closing) {
                        if let Some((start_y, start_scroll)) = d.sb_drag {
                            let track_h = (d.sb_track.bottom - d.sb_track.top).max(1) as f32;
                            let thumb_h = (d.sb_thumb.bottom - d.sb_thumb.top).max(1) as f32;
                            let travel = (track_h - thumb_h).max(1.0);
                            let old_px = d.scroll_pos.round() as i32;
                            let next = (start_scroll + (y - start_y) as f32 * (d.max_scroll / travel)).clamp(0.0, d.max_scroll);
                            d.scroll_pos = next;
                            d.scroll_target = next;
                            if next.round() as i32 != old_px {
                                w.mark_dirty();
                            }
                            return;
                        }
                        let next = d.item_at(x, y).filter(|&i| d.items[i].2);
                        if next != d.hover_idx {
                            d.hover_idx = next;
                            w.mark_dirty();
                        }
                        return;
                    }
                    if let Some((start_y, start_scroll)) = w.sb_drag {
                        let mut rc = RECT::default();
                        let _ = GetClientRect(hwnd, &mut rc);
                        let max_sc = w.max_scroll(rc.bottom);
                        let track_h = (w.sb_track.bottom - w.sb_track.top).max(1) as f32;
                        let thumb_h = (w.sb_thumb.bottom - w.sb_thumb.top).max(1) as f32;
                        let travel = (track_h - thumb_h).max(1.0);
                        let old_px = w.scroll_pos.round() as i32;
                        let next = (start_scroll + (y - start_y) as f32 * (max_sc / travel)).clamp(0.0, max_sc);
                        w.scroll_pos = next;
                        w.scroll_target = next;
                        if next.round() as i32 != old_px {
                            w.mark_dirty();
                        }
                        return;
                    }
                    let over_sb = Win::point_in_rect(w.sb_track, x, y);
                    if over_sb != w.sb_hover {
                        w.sb_hover = over_sb;
                        w.ensure_anim();
                    }
                    let next = if over_sb { None } else { w.hits.at(x, y) };
                    if next != w.hover {
                        w.hover = next;
                        w.mark_dirty();
                    }
                });
                LRESULT(0)
            }
            0x02A3 /* WM_MOUSELEAVE */ => {
                with(|w| {
                    w.tracking = false;
                    let mut changed = w.hover.take().is_some();
                    if let Some(d) = w.dropdown.as_mut()
                        && d.hover_idx.take().is_some()
                    {
                        changed = true;
                    }
                    if w.sb_hover {
                        w.sb_hover = false;
                        w.ensure_anim();
                        changed = true;
                    }
                    if changed {
                        w.mark_dirty();
                    }
                });
                LRESULT(0)
            }
            WM_MOUSEWHEEL => {
                let delta = ((wp.0 >> 16) as i16) as f32;
                with(|w| {
                    if let Some(d) = w.dropdown.as_mut().filter(|d| !d.closing) {
                        if d.max_scroll > 0.5 {
                            let step = d.item_h.max(24) as f32 * 2.5;
                            let next = (d.scroll_target - (delta / 120.0) * step).clamp(0.0, d.max_scroll);
                            if (next - d.scroll_target).abs() > 0.1 {
                                d.scroll_target = next;
                                w.ensure_anim();
                            }
                        }
                        return;
                    }
                    let mut rc = RECT::default();
                    let _ = GetClientRect(hwnd, &mut rc);
                    let max_sc = w.max_scroll(rc.bottom);
                    let step = 76.0 * w.s;
                    let next = (w.scroll_target - (delta / 120.0) * step).clamp(0.0, max_sc);
                    if (next - w.scroll_target).abs() > 0.1 {
                        w.scroll_target = next;
                        w.ensure_anim();
                    }
                });
                LRESULT(0)
            }
            WM_LBUTTONUP => {
                let was_drop_drag = with(|w| w.dropdown.as_mut().and_then(|d| d.sb_drag.take()).is_some()).unwrap_or(false);
                if was_drop_drag {
                    let _ = ReleaseCapture();
                    with(|w| w.mark_dirty());
                    return LRESULT(0);
                }
                let was_drag = with(|w| w.sb_drag.take().is_some()).unwrap_or(false);
                if was_drag {
                    let _ = ReleaseCapture();
                    with(|w| {
                        w.ensure_anim();
                        w.mark_dirty();
                    });
                    return LRESULT(0);
                }
                let suppressed = with(|w| {
                    let s = w.suppress_click;
                    w.suppress_click = false;
                    s
                })
                .unwrap_or(false);
                if suppressed {
                    return LRESULT(0);
                }
                let x = (lp.0 & 0xFFFF) as i16 as i32;
                let y = ((lp.0 >> 16) & 0xFFFF) as i16 as i32;
                let action = with(|w| {
                    if let Some(d) = w.dropdown.as_ref().filter(|d| !d.closing) {
                        let picked = d.item_at(x, y).filter(|&i| d.items[i].2).and_then(|i| d.commands.get(i).cloned());
                        let outside = !Win::point_in_rect(d.panel_rect, x, y);
                        if let Some(cmd) = picked {
                            w.close_dropdown();
                            w.hover = w.hits.at(x, y);
                            return Some(ClickAction::SendCmd(cmd));
                        }
                        if outside {
                            w.close_dropdown();
                            w.hover = w.hits.at(x, y);
                        }
                        return Some(ClickAction::None);
                    }
                    let id = w.hits.at(x, y)?;
                    match w.prepare_click(id) {
                        ClickAction::Popup { anchor, items, commands } => {
                            w.open_dropdown(id, anchor, items, commands);
                            Some(ClickAction::None)
                        }
                        other => Some(other),
                    }
                })
                .flatten()
                .unwrap_or(ClickAction::None);
                // WIN borrow is dropped before cross-process SendMessageTimeoutW
                // so incoming WM_PAINT and COPY_SNAPSHOT messages are never blocked or dropped.
                match action {
                    ClickAction::None | ClickAction::Popup { .. } => {}
                    ClickAction::SendCmd(cmd) => {
                        let _ = send_to_taskbar(hwnd, COPY_CMD, cmd.as_bytes());
                    }
                    ClickAction::OpenReport => crate::report_window::show(),
                }
                LRESULT(0)
            }
            WM_CAPTURECHANGED => {
                with(|w| {
                    let mut changed = false;
                    if let Some(d) = w.dropdown.as_mut()
                        && d.sb_drag.take().is_some()
                    {
                        changed = true;
                    }
                    if w.sb_drag.take().is_some() {
                        w.ensure_anim();
                        changed = true;
                    }
                    if changed {
                        w.mark_dirty();
                    }
                });
                LRESULT(0)
            }
            WM_KEYDOWN => {
                let vk = wp.0 as u16;
                if vk == VK_ESCAPE.0 {
                    let closed = with(|w| w.close_dropdown()).unwrap_or(false);
                    if !closed {
                        let _ = DestroyWindow(hwnd);
                    }
                    return LRESULT(0);
                }
                if vk == VK_UP.0 || vk == VK_DOWN.0 {
                    let dir = if vk == VK_DOWN.0 { 1 } else { -1 };
                    let handled = with(|w| {
                        let Some(d) = w.dropdown.as_mut().filter(|d| !d.closing) else { return false };
                        if d.step_hover(dir) {
                            w.ensure_anim();
                            w.mark_dirty();
                        }
                        true
                    })
                    .unwrap_or(false);
                    if handled {
                        return LRESULT(0);
                    }
                }
                if vk == VK_RETURN.0 {
                    let cmd = with(|w| {
                        let d = w.dropdown.as_ref().filter(|d| !d.closing)?;
                        let idx = d
                            .hover_idx
                            .or_else(|| d.items.iter().position(|(_, checked, enabled)| *checked && *enabled))?;
                        if !d.items.get(idx).is_some_and(|(_, _, en)| *en) {
                            return None;
                        }
                        let c = d.commands.get(idx).cloned();
                        w.close_dropdown();
                        c
                    })
                    .flatten();
                    if let Some(cmd) = cmd {
                        let _ = send_to_taskbar(hwnd, COPY_CMD, cmd.as_bytes());
                        return LRESULT(0);
                    }
                }
                DefWindowProcW(hwnd, msg, wp, lp)
            }
            WM_COPYDATA => {
                let cds = &*(lp.0 as *const COPYDATASTRUCT);
                if cds.dwData == COPY_SNAPSHOT && !cds.lpData.is_null() {
                    let raw = String::from_utf8_lossy(std::slice::from_raw_parts(cds.lpData as *const u8, cds.cbData as usize)).to_string();
                    let snap = Snapshot::decode(&raw);
                    with(|w| w.apply_snapshot(snap));
                } else if cds.dwData == COPY_FOCUS && !cds.lpData.is_null() {
                    let raw = String::from_utf8_lossy(std::slice::from_raw_parts(cds.lpData as *const u8, cds.cbData as usize)).to_string();
                    let (sec, dev) = raw.split_once('\t').unwrap_or((raw.as_str(), ""));
                    if IsIconic(hwnd).as_bool() {
                        let _ = ShowWindow(hwnd, SW_RESTORE);
                    }
                    let _ = SetForegroundWindow(hwnd);
                    with(|w| {
                        let target_sec = Section::from_slug(sec);
                        w.switch_section(target_sec);
                        if !dev.is_empty() {
                            if target_sec == Section::Sensors {
                                w.selected_sensor = Some(dev.to_string());
                                w.sensor_tab = 1;
                            } else {
                                w.selected_device = Some(dev.to_string());
                            }
                            w.refresh_device_cache();
                        }
                        w.mark_dirty();
                    });
                    // Ask for a fresh snapshot asynchronously so we never deadlock the taskbar's SendMessageTimeoutW(COPY_FOCUS).
                    let _ = PostMessageW(Some(hwnd), WM_REQUEST_SNAPSHOT, WPARAM(0), LPARAM(0));
                }
                LRESULT(1)
            }
            WM_REQUEST_SNAPSHOT => {
                let _ = send_to_taskbar(hwnd, COPY_HELLO, &[]);
                LRESULT(0)
            }
            WM_TIMER if wp.0 == TIMER_HELLO_RETRY => {
                let should_try = with(|w| {
                    if w.snap_received || w.hello_retries >= 15 {
                        false
                    } else {
                        w.hello_retries += 1;
                        true
                    }
                })
                .unwrap_or(false);
                if should_try {
                    let _ = send_to_taskbar(hwnd, COPY_HELLO, &[]);
                } else {
                    let _ = KillTimer(Some(hwnd), TIMER_HELLO_RETRY);
                }
                LRESULT(0)
            }
            WM_DESTROY => {
                with(|w| w.stop_anim());
                WIN.with(|w| *w.borrow_mut() = None);
                PostQuitMessage(0);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}

/// Entry point of `batteryhub-taskbar.exe --settings [section] [device_key]`.
pub fn run_standalone(args: &[String]) {
    let section = args.first().map(|s| Section::from_slug(s)).unwrap_or(Section::Widget);
    let device_key = args.get(1).filter(|s| !s.is_empty()).cloned();
    unsafe {
        if let Ok(existing) = FindWindowW(CLASS, None)
            && !existing.0.is_null()
        {
            open(section, device_key.as_deref());
            return;
        }
        let hinst = GetModuleHandleW(None).unwrap_or_default();
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wndproc),
            hInstance: hinst.into(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hIcon: LoadIconW(Some(hinst.into()), PCWSTR(std::ptr::without_provenance(1))).unwrap_or_default(),
            lpszClassName: CLASS,
            ..Default::default()
        };
        RegisterClassExW(&wc);

        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let mon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        let _ = GetMonitorInfoW(mon, &mut mi);
        let mut dpi_x = 96u32;
        let mut dpi_y = 96u32;
        let _ = windows::Win32::UI::HiDpi::GetDpiForMonitor(mon, windows::Win32::UI::HiDpi::MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y);
        let s = dpi_x.max(96) as f32 / 96.0;
        let work = mi.rcWork;
        let (w, h) = (((860.0 * s) as i32).min(work.right - work.left), ((620.0 * s) as i32).min(work.bottom - work.top));
        let (x, y) = (work.left + (work.right - work.left - w) / 2, work.top + (work.bottom - work.top - h) / 2);

        let Ok(hwnd) = CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            CLASS,
            &HSTRING::from(format!("{} - BatteryHub", tr("Settings"))),
            WS_OVERLAPPEDWINDOW,
            x,
            y,
            w,
            h,
            None,
            None,
            Some(hinst.into()),
            None,
        ) else {
            return;
        };
        let theme = Theme::current();
        let mica = gui::enable_mica(hwnd, &theme);
        let s = GetDpiForWindow(hwnd).max(96) as f32 / 96.0;
        WIN.with(|cell| *cell.borrow_mut() = Some(Win::new(hwnd, theme, mica, s, section, device_key)));
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
        let _ = send_to_taskbar(hwnd, COPY_HELLO, &[]);
        let _ = SetTimer(Some(hwnd), TIMER_HELLO_RETRY, 350, None);

        let timer: Option<HANDLE> = CreateWaitableTimerExW(None, None, CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS.0)
            .or_else(|_| CreateWaitableTimerW(None, false, None))
            .ok();
        let mut msg = MSG::default();
        let mut next_tick = Instant::now();
        let mut timer_armed = false;
        loop {
            let (animating, hz) = with(|w| (w.anim_running, w.refresh_hz)).unwrap_or((false, 60));
            if animating {
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    if msg.message == WM_QUIT {
                        if let Some(t) = timer {
                            let _ = CloseHandle(t);
                        }
                        return;
                    }
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
                let still_anim = with(|w| w.anim_running).unwrap_or(false);
                if !still_anim {
                    timer_armed = false;
                    continue;
                }
                let frame_dur = std::time::Duration::from_nanos(1_000_000_000u64 / u64::from(hz.clamp(60, 240)));
                let now = Instant::now();
                if !timer_armed || now >= next_tick {
                    with(|w| {
                        if w.anim_running {
                            w.step_anim();
                        }
                    });
                    next_tick = now + frame_dur;
                    timer_armed = true;
                    continue;
                }
                let wait = next_tick.saturating_duration_since(now);
                if let Some(t) = timer {
                    let due = -((wait.as_nanos() / 100).max(1) as i64);
                    let _ = SetWaitableTimer(t, &due, 0, None, None, false);
                    let handles = [t];
                    let _ = MsgWaitForMultipleObjects(Some(&handles), false, 50, QS_ALLINPUT);
                } else {
                    let ms = (wait.as_millis() as u32).clamp(1, 16);
                    let _ = MsgWaitForMultipleObjects(None, false, ms, QS_ALLINPUT);
                }
            } else {
                timer_armed = false;
                if !GetMessageW(&mut msg, None, 0, 0).as_bool() {
                    break;
                }
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        if let Some(t) = timer {
            let _ = CloseHandle(t);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshot_round_trips_all_fields() {
        let dev = DeviceStatus { key: "hid:mouse".into(), name: "PRO 2".into(), via: "Logitech receiver".into(), kind: DeviceKind::Mouse, percent: 84, connected: true, ..Default::default() };
        let off = DeviceStatus { key: "bt:mouse".into(), name: "PRO 2".into(), via: "Bluetooth".into(), kind: DeviceKind::Mouse, percent: 80, connected: false, ..Default::default() };
        let mut hidden = HashSet::new();
        hidden.insert("hid:mouse".into());
        let mut renamed = HashSet::new();
        renamed.insert("hid:mouse".into());
        let snap = Snapshot {
            hide_empty: true,
            icons_mode: false,
            background: true,
            grey_card: true,
            compact: false,
            side: SIDE_ICONS,
            offset: 40,
            offset_y: -5,
            vertical: false,
            centred: true,
            choice: "all".into(),
            primary_monitor_id: "mon-1".into(),
            mirroring: false,
            lock_order: true,
            ring: true,
            show_bar: true,
            show_percent: true,
            text_size: 14,
            text_bold: true,
            charge_anim: true,
            level_colors: true,
            badges: true,
            captions: false,
            loads: true,
            net: true,
            cpu_temp: true,
            gpu_temp: true,
            temp_text: false,
            hot_from: 75,
            temp_unit_f: true,
            cpu_ready: true,
            cpu_installed: true,
            refresh_minutes: 5,
            keep_hours: 24,
            on_change: true,
            pause_in_games: true,
            mouse_dpi: true,
            ps_bt: false,
            voice_enabled: true,
            has_custom_sound: true,
            sound_name: "alert.wav".into(),
            same_name_prompt: true,
            lang: "zh-CN".into(),
            autostart: true,
            auto_update: true,
            silent_update: true,
            update_busy: false,
            monitors: vec![("mon-2".into(), "Display 2".into())],
            devices: vec![(dev, "PRO 2".into())],
            off: vec![off],
            hidden,
            renamed,
            releases: vec![("2.8".into(), "https://example.com/2.8".into())],
        };
        let encoded = snap.encode();
        let decoded = Snapshot::decode(&encoded);
        assert_eq!(decoded.side, snap.side);
        assert_eq!(decoded.offset, snap.offset);
        assert_eq!(decoded.offset_y, snap.offset_y);
        assert_eq!(decoded.text_size, snap.text_size);
        assert_eq!(decoded.hot_from, snap.hot_from);
        assert_eq!(decoded.keep_hours, snap.keep_hours);
        assert_eq!(decoded.lang, snap.lang);
        assert_eq!(decoded.monitors, snap.monitors);
        assert_eq!(decoded.hidden, snap.hidden);
        assert_eq!(decoded.renamed, snap.renamed);
        assert_eq!(decoded.releases, snap.releases);
        assert_eq!(decoded.devices.len(), 1);
        assert_eq!(decoded.devices[0].0.key, "hid:mouse");
        assert_eq!(decoded.off.len(), 1);
        assert_eq!(decoded.off[0].key, "bt:mouse");
    }

    #[test]
    fn section_slugs_round_trip() {
        for s in Section::ALL {
            assert_eq!(Section::from_slug(s.slug()), s);
        }
    }

    #[test]
    fn button_and_dropdown_label_helpers() {
        assert_eq!(clean_ellipsis("仪表板..."), "仪表板");
        assert_eq!(clean_ellipsis("Internet speed test (browser)..."), "Internet speed test (browser)");
        assert_eq!(clean_ellipsis("Test…"), "Test");
        assert_eq!(clean_ellipsis("Normal"), "Normal");
        assert_eq!(strip_parenthetical("当我点击别处时（像快速设置）"), "当我点击别处时");
        assert_eq!(strip_parenthetical("When I click elsewhere (like Control Center)"), "When I click elsewhere");
        assert_eq!(strip_parenthetical("Windows 语言 (中文（简体）)"), "Windows 语言");
        assert_eq!(strip_parenthetical("任务栏颜色"), "任务栏颜色");
        assert_eq!(strip_parenthetical("(only)"), "(only)");
    }

    #[test]
    fn mica_widget_frame_renders_under_budget() {
        let mut buf = Buffer::new(1200, 800).unwrap();
        buf.set_alpha_mode(true);
        let mut fonts = Fonts::default();
        let mut hits = Hits::default();
        let mut toggles = HashMap::new();
        let snap = Snapshot {
            monitors: vec![("mon-2".into(), "Display 2".into())],
            ..Default::default()
        };
        let theme = Theme::dark();
        // Warm cache (frame 0)
        for frame in 0..21 {
            let t0 = Instant::now();
            buf.clear_transparent();
            hits.clear();
            buf.set_clip(Some(RECT { left: 218, top: 64, right: 1200, bottom: 790 }));
            let mut ctx = LayoutCtx {
                b: &mut buf,
                fonts: &mut fonts,
                hits: &mut hits,
                toggles: &mut toggles,
                theme,
                mica: true,
                s: 1.0,
                hover: None,
                open_dropdown: None,
                x: 242,
                w: 900,
                y: 64 - frame * 8,
                view_top: 64,
                view_bottom: 790,
            };
            paint_widget(&mut ctx, &snap);
            buf.set_clip(None);
            if frame == 1 {
                eprintln!("warm frame 1: {:.3} ms", t0.elapsed().as_secs_f64() * 1000.0);
            }
        }
        let t0 = Instant::now();
        for frame in 0..50 {
            buf.clear_transparent();
            hits.clear();
            buf.set_clip(Some(RECT { left: 218, top: 64, right: 1200, bottom: 790 }));
            let mut ctx = LayoutCtx {
                b: &mut buf,
                fonts: &mut fonts,
                hits: &mut hits,
                toggles: &mut toggles,
                theme,
                mica: true,
                s: 1.0,
                hover: None,
                open_dropdown: None,
                x: 242,
                w: 900,
                y: 64 - (frame % 30) * 10,
                view_top: 64,
                view_bottom: 790,
            };
            paint_widget(&mut ctx, &snap);
            buf.set_clip(None);
        }
        let avg_ms = t0.elapsed().as_secs_f64() * 1000.0 / 50.0;
        eprintln!("50-frame average (1200x800 Mica): {:.3} ms ({:.0} FPS ceiling)", avg_ms, 1000.0 / avg_ms);
        assert!(avg_ms < 50.0, "frame too slow: {avg_ms:.2} ms");
    }
}
