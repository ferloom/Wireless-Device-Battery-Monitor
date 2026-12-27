//! The official SoundSwap add-on for BatteryHub: switches Windows playback and recording
//! devices from the taskbar (double-click or hotkey) and offers a macOS-style device manager.
//!
//! BatteryHub loads this DLL and calls `bh_addon_run` on a thread of its own; settings live in
//! `Addons\soundswap\settings.ini` through `shared`, and all UI text that BatteryHub shows comes
//! from `bh_addon_words` (`words.rs` + `lang/*.txt`). The manager window is a custom-drawn GDI
//! canvas (`apple_ui.rs`).
#[path = "../../shared.rs"]
mod shared;
#[path = "../../words.rs"]
mod words;

mod apple_ui;
mod audio;
mod double_click;
mod lang;
mod logic;
mod policy_config;

use apple_ui::FilterTab;
use audio::{AudioEvent, TopologyWatcher};
use double_click::DoubleClickWatcher;
use logic::{
    AudioDevice, ClickAction, ClickGate, Flow, Settings, format_menu_json, format_widget_json, next_device,
};
use shared::{Got, Host};
use std::ffi::c_void;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};
use windows::Win32::Globalization::GetUserDefaultUILanguage;
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};

/// What BatteryHub's page and menus show of this add-on (see src/addons/widget.rs).
const MANIFEST: &str = r#"{
 "name":"SoundSwap",
 "description":"Switch audio playback and recording devices by double-click or hotkey",
 "icon":"E7F5",
 "offers":{"settings":true,"shortcuts":true,"scroll":false,"show":true,"position":true,"lock":true,"hover":true,"click":true,"network":false},
 "actions":[
  {"command":"switch_output","name":"Switch playback device"},
  {"command":"switch_input","name":"Switch recording device"},
  {"command":"switch_both","name":"Switch playback and recording"},
  {"command":"open_config","name":"Configure audio devices"}],
 "settings":[
  {"kind":"toggle","key":"OpenManager","glyph":"E713","name":"Open audio device manager","default":0},
  {"kind":"toggle","key":"EnableOutput","glyph":"E7F5","name":"Enable playback switching","default":1},
  {"kind":"toggle","key":"EnableInput","glyph":"E720","name":"Enable recording switching","default":0},
  {"kind":"cycle","key":"ClickMode","glyph":"E962","name":"Taskbar click","values":[0,1,2,3],"names":["Single-click","Double-click","Open device manager","Disabled"],"default":1},
  {"kind":"cycle","key":"SwitchRole","glyph":"E717","name":"Audio role","values":[0,1],"names":["Default and communications","Default only"],"default":0}],
 "widgets":[{"key":"soundswap","name":"SoundSwap","glyph":"E7F5","device":"addon:soundswap"}],
 "note":"Switch on \"Open audio device manager\" (or right-click the taskbar icon) to manage devices. Changes apply live; reinstalling keeps your settings automatically."
}"#;

enum Event {
    Audio(AudioEvent),
    FastDoubleClick,
    ManagerClosed,
}

fn default_is_zh() -> bool {
    (unsafe { GetUserDefaultUILanguage() } & 0x03FF) == 0x04
}

fn log_msg(msg: &str) {
    shared::log("soundswap", msg);
}

fn keep_if_changed(key: &str, value: &str) {
    if shared::setting(key) != value {
        shared::keep(key, value);
    }
}

struct State<'a> {
    host: &'a Host,
    outputs: Vec<AudioDevice>,
    inputs: Vec<AudioDevice>,
    current_out: Option<String>,
    current_in: Option<String>,
    last_widget: String,
    last_menu: String,
    click_gate: ClickGate,
    dbl_watcher: DoubleClickWatcher,
    closed_tx: Sender<()>,
    zh: bool,
}

impl<'a> State<'a> {
    fn new(host: &'a Host, dbl_tx: Sender<()>, closed_tx: Sender<()>) -> Self {
        Self {
            host,
            outputs: Vec::new(),
            inputs: Vec::new(),
            current_out: None,
            current_in: None,
            last_widget: String::new(),
            last_menu: String::new(),
            click_gate: ClickGate::new(),
            dbl_watcher: DoubleClickWatcher::new(dbl_tx),
            closed_tx,
            zh: default_is_zh(),
        }
    }

    fn refresh(&mut self) {
        self.outputs = audio::enumerate(Flow::Output).unwrap_or_default();
        self.inputs = audio::enumerate(Flow::Input).unwrap_or_default();
        self.current_out = audio::default_device_id(Flow::Output);
        self.current_in = audio::default_device_id(Flow::Input);
        self.publish();
    }

    fn publish(&mut self) {
        let settings = Settings::default();
        let cur_out = self.current_out.as_deref().and_then(|id| self.outputs.iter().find(|d| d.id == id));
        let widget = format_widget_json(cur_out, &settings);
        if widget != self.last_widget {
            let _ = self.host.say(&widget);
            self.last_widget = widget;
        }
        let menu = format_menu_json(
            &self.outputs,
            self.current_out.as_deref(),
            &self.inputs,
            self.current_in.as_deref(),
            &settings,
        );
        if menu != self.last_menu {
            let _ = self.host.say(&menu);
            self.last_menu = menu;
        }
    }

    /// Opens the manager and mirrors it on the add-on page switch (`OpenManager`).
    fn open_manager(&mut self, filter: FilterTab) {
        keep_if_changed("OpenManager", "1");
        apple_ui::open(self.zh, filter, Some(self.closed_tx.clone()));
    }

    /// Keeps the window in step with the add-on page switch: ON opens, OFF closes.
    fn sync_manager(&mut self) {
        let want = shared::flag("OpenManager", false);
        let open = apple_ui::is_open();
        if want && !open {
            apple_ui::open(self.zh, FilterTab::All, Some(self.closed_tx.clone()));
        } else if !want && open {
            apple_ui::close_manager();
        }
    }

    fn on_manager_closed(&mut self) {
        keep_if_changed("OpenManager", "");
    }

    fn cycle(&mut self, flow: Flow) {
        let settings = Settings::default();
        let enabled = match flow {
            Flow::Output => settings.enable_output(),
            Flow::Input => settings.enable_input(),
        };
        if !enabled {
            log_msg(&format!("cycle {:?}: disabled in settings", flow));
            return;
        }
        let selected = settings.selected_for(flow);
        let target = match flow {
            Flow::Output => next_device(&self.outputs, &selected, self.current_out.as_deref()).cloned(),
            Flow::Input => next_device(&self.inputs, &selected, self.current_in.as_deref()).cloned(),
        };
        let Some(dev) = target else {
            log_msg(&format!("cycle {:?}: need at least 2 active devices (or another selected device)", flow));
            return;
        };
        if let Err(err) = audio::switch_to(&dev.id, settings.switch_role()) {
            log_msg(&format!("failed to switch to {}: {err}", dev.name));
        } else {
            log_msg(&format!("switched {:?} to {}", flow, settings.display_name(&dev)));
            self.refresh();
        }
    }

    fn select_by_index(&mut self, flow: Flow, idx: usize) {
        let dev = match flow {
            Flow::Output => self.outputs.get(idx).cloned(),
            Flow::Input => self.inputs.get(idx).cloned(),
        };
        let Some(dev) = dev else { return };
        let settings = Settings::default();
        if let Err(err) = audio::switch_to(&dev.id, settings.switch_role()) {
            log_msg(&format!("failed to switch to {}: {err}", dev.name));
        } else {
            log_msg(&format!("selected {:?}: {}", flow, settings.display_name(&dev)));
            self.refresh();
        }
    }

    fn on_fast_double_click(&mut self) {
        self.click_gate.suppress_for(Instant::now(), Duration::from_millis(180));
        self.cycle(Flow::Output);
    }

    fn handle_command(&mut self, line: &str) {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            return;
        }
        let (word, rest) = trimmed.split_once(' ').unwrap_or((trimmed, ""));
        match word {
            "lang" => {
                self.zh = rest.trim().to_ascii_lowercase().starts_with("zh");
            }
            "click" => match self.click_gate.on_click(Settings::default().click_mode(), Instant::now()) {
                ClickAction::None => {}
                ClickAction::SwitchOutput => self.cycle(Flow::Output),
                ClickAction::ArmDoubleClick => self.dbl_watcher.arm(),
                ClickAction::OpenConfig => self.open_manager(FilterTab::All),
            },
            "open_config" => self.open_manager(FilterTab::All),
            "switch_output" => self.cycle(Flow::Output),
            "switch_input" => self.cycle(Flow::Input),
            "switch_both" => {
                if Settings::default().enable_output() {
                    self.cycle(Flow::Output);
                }
                if Settings::default().enable_input() {
                    self.cycle(Flow::Input);
                }
            }
            _ if trimmed.starts_with("out:") => {
                if let Ok(idx) = trimmed[4..].parse::<usize>() {
                    self.select_by_index(Flow::Output, idx);
                }
            }
            _ if trimmed.starts_with("in:") => {
                if let Ok(idx) = trimmed[3..].parse::<usize>() {
                    self.select_by_index(Flow::Input, idx);
                }
            }
            _ => {}
        }
    }
}

fn pump(rx: &Receiver<Event>, state: &mut State) {
    while let Ok(ev) = rx.try_recv() {
        match ev {
            Event::Audio(AudioEvent::TopologyChanged) => state.refresh(),
            Event::FastDoubleClick => state.on_fast_double_click(),
            Event::ManagerClosed => state.on_manager_closed(),
        }
    }
}

fn run(host: &Host) {
    let (tx, rx) = mpsc::channel::<Event>();
    let (audio_tx, audio_rx) = mpsc::channel::<AudioEvent>();
    let (dbl_tx, dbl_rx) = mpsc::channel::<()>();
    let (closed_tx, closed_rx) = mpsc::channel::<()>();

    let tx_audio = tx.clone();
    std::thread::spawn(move || {
        while let Ok(ev) = audio_rx.recv() {
            if tx_audio.send(Event::Audio(ev)).is_err() {
                break;
            }
        }
    });
    let tx_dbl = tx.clone();
    std::thread::spawn(move || {
        while dbl_rx.recv().is_ok() {
            if tx_dbl.send(Event::FastDoubleClick).is_err() {
                break;
            }
        }
    });
    let tx_closed = tx.clone();
    std::thread::spawn(move || {
        while closed_rx.recv().is_ok() {
            if tx_closed.send(Event::ManagerClosed).is_err() {
                break;
            }
        }
    });

    // A fresh run never has the manager open: clear a leftover switch state.
    keep_if_changed("OpenManager", "");

    let _watcher = TopologyWatcher::start(audio_tx).ok();
    let mut state = State::new(host, dbl_tx, closed_tx);
    state.refresh();

    let mut last_refresh = Instant::now();
    let mut last_click_mode = Settings::default().click_mode();
    loop {
        // Changes of ClickMode arrive as `set` lines that `Host::wait` keeps in the file.
        let mode = Settings::default().click_mode();
        if mode != last_click_mode {
            last_click_mode = mode;
            state.dbl_watcher.cancel();
        }
        state.sync_manager();
        match host.wait(20) {
            Got::End => break,
            Got::Command(c) => state.handle_command(&c),
            Got::Nothing => {}
        }
        pump(&rx, &mut state);
        if last_refresh.elapsed() >= Duration::from_secs(15) {
            last_refresh = Instant::now();
            state.refresh();
        }
    }
    // Closing stdin (BatteryHub going away) ends the message loop; the window thread ends with
    // the process. Make sure the switch is not left ON for the next run.
    keep_if_changed("OpenManager", "");
    shared::log("soundswap", "stopped");
}

/// # Safety
/// Called by BatteryHub with a valid folder and callbacks (see shared.rs).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bh_addon_run(folder: *const u16, len: usize, ctx: *mut c_void, poll: shared::Poll, emit: shared::Emit) {
    let folder = unsafe { shared::folder(folder, len) };
    shared::init(&folder, &[]);
    let host = Host { ctx, poll, emit };
    shared::watch_panics("soundswap");
    shared::log("soundswap", "started");
    let com = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok();
    run(&host);
    if com {
        unsafe { CoUninitialize() };
    }
}

/// What BatteryHub lists of this add-on (see src/addons/widget.rs).
///
/// # Safety
/// `buf` has room for `cap` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bh_addon_manifest(buf: *mut u8, cap: usize) -> usize {
    let n = MANIFEST.len().min(cap);
    unsafe { std::ptr::copy_nonoverlapping(MANIFEST.as_ptr(), buf, n) };
    n
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pairs(text: &'static str) -> Vec<(&'static str, &'static str)> {
        text.lines().filter(|l| !l.starts_with('#')).filter_map(|l| l.split_once(" = ")).collect()
    }

    #[test]
    fn manifest_is_well_formed_for_an_official_text_addon() {
        assert!(MANIFEST.len() < 8192, "bh_addon_manifest buffer is 8 KiB");
        assert!(MANIFEST.contains(r#""name":"SoundSwap""#));
        assert!(MANIFEST.contains(r#""device":"addon:soundswap""#));
        assert!(MANIFEST.contains(r#""key":"OpenManager""#));
        assert!(!MANIFEST.contains("check_update"), "updates are BatteryHub's job on an official add-on");
        for q in ["settings", "shortcuts", "scroll", "show", "position", "lock", "hover", "click", "network"] {
            assert!(MANIFEST.contains(&format!("\"{q}\":")), "missing offers question: {q}");
        }
        for key in [
            "SoundSwap",
            "Switch audio playback and recording devices by double-click or hotkey",
            "Open audio device manager",
            "Enable playback switching",
            "Enable recording switching",
            "Taskbar click",
            "Single-click",
            "Double-click",
            "Open device manager",
            "Disabled",
            "Audio role",
            "Default and communications",
            "Default only",
            "Switch playback device",
            "Switch recording device",
            "Switch playback and recording",
            "Configure audio devices",
        ] {
            assert!(MANIFEST.contains(&format!("\"{key}\"")), "manifest is missing a text BatteryHub translates: {key}");
        }
    }

    #[test]
    fn every_language_has_every_key() {
        let english = pairs(lang::ALL.iter().find(|l| l.0 == "en").unwrap().1);
        assert!(english.len() >= 25);
        for (code, text) in lang::ALL {
            let here = pairs(text);
            assert_eq!(here.iter().map(|p| p.0).collect::<Vec<_>>(), english.iter().map(|p| p.0).collect::<Vec<_>>(), "{code}");
            for (key, said) in here {
                assert!(!said.trim().is_empty(), "{code}: {key}");
            }
        }
        // Every manifest text is in the English catalogue (BatteryHub translates manifest strings
        // through this add-on's words; a missing key would stay English in every language).
        for key in [
            "SoundSwap",
            "Switch audio playback and recording devices by double-click or hotkey",
            "Open audio device manager",
            "Enable playback switching",
            "Enable recording switching",
            "Taskbar click",
            "Single-click",
            "Double-click",
            "Open device manager",
            "Disabled",
            "Audio role",
            "Default and communications",
            "Default only",
            "Switch playback device",
            "Switch recording device",
            "Switch playback and recording",
            "Configure audio devices",
            "Configure devices...",
            "Speakers",
            "Headphones",
            "Monitor",
            "No audio device",
        ] {
            assert!(english.iter().any(|p| p.0 == key), "en.txt is missing: {key}");
        }
    }

    #[test]
    fn simplified_chinese_is_translated_where_it_differs_from_english() {
        let zh = pairs(lang::ALL.iter().find(|l| l.0 == "zh-CN").unwrap().1);
        let val = |key: &str| zh.iter().find(|p| p.0 == key).map(|p| p.1).unwrap_or("");
        assert_eq!(val("SoundSwap"), "音频切换");
        assert_eq!(val("Open audio device manager"), "打开音频设备管理面板");
        assert_eq!(val("Enable playback switching"), "启用声音（输出）切换");
        assert_ne!(val("Switch playback device"), "Switch playback device");
    }
}
