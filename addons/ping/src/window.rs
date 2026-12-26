//! The list of servers, to change it: a small window in Windows' light or dark theme, a line for
//! each of the eight there can be. What is typed is kept when a field is left and on closing; a
//! line without an address is no server.
use crate::draw::make_font;
use crate::ping;
use crate::words::tr;
use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
use windows::Win32::UI::HiDpi::{AdjustWindowRectExForDpi, GetDpiForWindow};
use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{HSTRING, PCWSTR, w};

const CLASS: PCWSTR = w!("BatteryHub.Ping.Servers");
const STYLE: WINDOW_STYLE = WINDOW_STYLE(WS_CAPTION.0 | WS_SYSMENU.0 | WS_CLIPCHILDREN.0);
const EM_LIMITTEXT: u32 = 0xC5;
const EM_SETSEL: u32 = 0xB1;
/// The two columns: where they begin and how wide they are, at 100 %.
const COLUMNS: [(f32, f32); 2] = [(16.0, 170.0), (192.0, 142.0)];
const WIDTH: f32 = 350.0;
const HEAD: f32 = 12.0;
const HEAD_H: f32 = 18.0;
const TOP: f32 = 36.0;
const STEP: f32 = 34.0;
const FIELD: f32 = 28.0;

struct State {
    s: f32,
    dark: bool,
    /// The address and the name of each line.
    edits: Vec<HWND>,
    text: HFONT,
    small: HFONT,
    ground: HBRUSH,
    field: HBRUSH,
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
}

fn with<R>(f: impl FnOnce(&mut State) -> R) -> Option<R> {
    STATE.with(|s| s.try_borrow_mut().ok().and_then(|mut s| s.as_mut().map(f)))
}

impl State {
    fn px(&self, v: f32) -> i32 {
        (v * self.s).round() as i32
    }

    fn field(&self, i: usize) -> RECT {
        let (x, w) = COLUMNS[i % 2];
        let top = self.px(TOP + STEP * (i / 2) as f32);
        RECT { left: self.px(x), top, right: self.px(x + w), bottom: top + self.px(FIELD) }
    }

    /// The colours of the text, dim text, the ground and a field.
    fn colors(&self) -> [COLORREF; 4] {
        if self.dark { [0xFFFFFF, 0xA5A5A5, 0x202020, 0x303030] } else { [0x1A1A1A, 0x606060, 0xF3F3F3, 0xFFFFFF] }.map(COLORREF)
    }

    /// For the DPI and the theme there are now.
    fn dress(&mut self, hwnd: HWND) {
        unsafe {
            self.drop_tools();
            self.s = GetDpiForWindow(hwnd).max(96) as f32 / 96.0;
            self.dark = dark();
            let on = self.dark as i32;
            let _ = DwmSetWindowAttribute(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, (&on as *const i32).cast(), 4);
            let font = |px: f32| make_font((px * self.s).round() as i32, 400, "Segoe UI Variable Text", "Segoe UI", 0);
            (self.text, self.small) = (font(13.0), font(11.5));
            let [_, _, ground, field] = self.colors();
            (self.ground, self.field) = (CreateSolidBrush(ground), CreateSolidBrush(field));
            for (i, &e) in self.edits.iter().enumerate() {
                let r = self.field(i);
                let (side, h) = (self.px(8.0), self.px(18.0));
                let _ = MoveWindow(e, r.left + side, r.top + (r.bottom - r.top - h) / 2, r.right - r.left - 2 * side, h, true);
                SendMessageW(e, WM_SETFONT, Some(WPARAM(self.text.0 as usize)), Some(LPARAM(1)));
            }
            let _ = InvalidateRect(Some(hwnd), None, true);
        }
    }

    fn drop_tools(&mut self) {
        for o in [self.text.0, self.small.0, self.ground.0, self.field.0] {
            if !o.is_null() {
                let _ = unsafe { DeleteObject(HGDIOBJ(o)) };
            }
        }
    }

    fn paint(&self, dc: HDC, all: RECT) {
        let [_, dim, ..] = self.colors();
        unsafe {
            FillRect(dc, &all, self.ground);
            SetBkMode(dc, TRANSPARENT);
            SetTextColor(dc, dim);
            let old = SelectObject(dc, HGDIOBJ(self.small.0));
            for ((x, w), text) in COLUMNS.into_iter().zip([tr("Address"), tr("Name")]) {
                let mut r = RECT { left: self.px(x), top: self.px(HEAD), right: self.px(x + w), bottom: self.px(HEAD + HEAD_H) };
                DrawTextW(dc, &mut text.encode_utf16().collect::<Vec<_>>(), &mut r, DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX | DT_END_ELLIPSIS);
            }
            SelectObject(dc, old);
            for i in 0..2 * ping::MOST {
                FillRect(dc, &self.field(i), self.field);
            }
        }
    }

    fn typed(&self) -> Vec<(String, String)> {
        let all: Vec<String> = self.edits.iter().map(|&e| text_of(e)).collect();
        all.chunks(2).map(|l| (l[0].clone(), l[1].clone())).collect()
    }
}

fn text_of(edit: HWND) -> String {
    let mut buf = [0u16; 300];
    let n = unsafe { GetWindowTextW(edit, &mut buf) }.max(0) as usize;
    String::from_utf16_lossy(&buf[..n])
}

fn dark() -> bool {
    let (mut light, mut size) = (1u32, 4u32);
    let key = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize");
    let _ = unsafe { RegGetValueW(HKEY_CURRENT_USER, key, w!("AppsUseLightTheme"), RRF_RT_REG_DWORD, None, Some((&mut light as *mut u32).cast()), Some(&mut size)) };
    light == 0
}

static OPEN: AtomicIsize = AtomicIsize::new(0);
static BUSY: AtomicBool = AtomicBool::new(false);

/// Opens the window on a thread of its own, or brings it to the front.
pub fn open() {
    let there = OPEN.load(Ordering::Relaxed);
    if there != 0 {
        let _ = unsafe { SetForegroundWindow(HWND(there as *mut _)) };
    } else if !BUSY.swap(true, Ordering::Relaxed) {
        std::thread::spawn(|| {
            if let Err(e) = live(true) {
                crate::shared::log("ping", &format!("the list of servers did not open: {e}"));
            }
            BUSY.store(false, Ordering::Relaxed);
        });
    }
}

/// The add-on ends: the window goes, too.
pub fn close() {
    let there = OPEN.load(Ordering::Relaxed);
    if there != 0 {
        let _ = unsafe { PostMessageW(Some(HWND(there as *mut _)), WM_CLOSE, WPARAM(0), LPARAM(0)) };
    }
}

fn live(show: bool) -> windows::core::Result<()> {
    unsafe {
        let module = GetModuleHandleW(None)?.into();
        // BatteryHub's own icon: the DLL is in its process.
        let icon = LoadIconW(Some(module), PCWSTR(std::ptr::without_provenance(1))).unwrap_or_default();
        let class = WNDCLASSW { lpfnWndProc: Some(proc_), hInstance: module, hCursor: LoadCursorW(None, IDC_ARROW)?, hIcon: icon, lpszClassName: CLASS, ..Default::default() };
        RegisterClassW(&class);
        let done = run(module, show);
        // Another file of this add-on may be loaded later: its window needs its own procedure.
        let _ = UnregisterClassW(CLASS, Some(module));
        done
    }
}

unsafe fn run(module: windows::Win32::Foundation::HINSTANCE, show: bool) -> windows::core::Result<()> {
    unsafe {
        let mut at = POINT::default();
        let _ = GetCursorPos(&mut at);
        let title = HSTRING::from(format!("BatteryHub \u{b7} {}", tr("Servers")));
        // On the monitor the mouse is on; its place and size follow when its DPI is known.
        let hwnd = CreateWindowExW(WS_EX_CONTROLPARENT, CLASS, &title, STYLE, at.x, at.y, 100, 100, None, None, Some(module), None)?;
        let list = ping::list();
        let mut edits = Vec::new();
        for i in 0..2 * ping::MOST {
            let text = list.get(i / 2).map(|s| if i % 2 == 0 { s.0.as_str() } else { s.1.as_str() }).unwrap_or_default();
            let style = WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE(ES_AUTOHSCROLL as u32);
            let e = CreateWindowExW(WINDOW_EX_STYLE(0), w!("EDIT"), &HSTRING::from(text), style, 0, 0, 10, 10, Some(hwnd), Some(HMENU((100 + i) as *mut _)), Some(module), None)?;
            SendMessageW(e, EM_LIMITTEXT, Some(WPARAM(if i % 2 == 0 { 250 } else { 40 })), None);
            edits.push(e);
        }
        let first = edits[0];
        let mut state = State { s: 1.0, dark: false, edits, text: HFONT::default(), small: HFONT::default(), ground: HBRUSH::default(), field: HBRUSH::default() };
        state.dress(hwnd);
        let mut r = RECT { left: 0, top: 0, right: state.px(WIDTH), bottom: state.px(TOP + STEP * ping::MOST as f32 + 10.0) };
        STATE.set(Some(state));
        let _ = AdjustWindowRectExForDpi(&mut r, STYLE, false, WS_EX_CONTROLPARENT, GetDpiForWindow(hwnd));
        let (w, h) = (r.right - r.left, r.bottom - r.top);
        let mut m = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        let _ = GetMonitorInfoW(MonitorFromPoint(at, MONITOR_DEFAULTTONEAREST), &mut m);
        let free = m.rcWork;
        let place = |at: i32, size: i32, from: i32, to: i32| (at - size / 2).min(to - size - 8).max(from + 8);
        let _ = SetWindowPos(hwnd, None, place(at.x, w, free.left, free.right), place(at.y, h, free.top, free.bottom), w, h, SWP_NOZORDER | SWP_NOACTIVATE);
        OPEN.store(hwnd.0 as isize, Ordering::Relaxed);
        if show {
            let _ = ShowWindow(hwnd, SW_SHOW);
            let _ = SetForegroundWindow(hwnd);
            let _ = SetFocus(Some(first));
        } else {
            let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            // Tab, Enter and Esc.
            if !IsDialogMessageW(hwnd, &msg).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        if let Some(mut s) = STATE.take() {
            s.drop_tools();
        }
        Ok(())
    }
}

/// Keeps what is typed now.
fn save() {
    if let Some(list) = with(|s| s.typed()) {
        ping::keep(&list);
    }
}

extern "system" fn proc_(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_COMMAND => {
                match ((wp.0 >> 16) as u32, (wp.0 & 0xFFFF) as i32) {
                    (EN_KILLFOCUS, 100..) => save(),
                    (0, id) if id == IDOK.0 || id == IDCANCEL.0 => _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)),
                    _ => {}
                }
                LRESULT(0)
            }
            WM_CTLCOLOREDIT => {
                let dc = HDC(wp.0 as *mut _);
                let brush = with(|s| {
                    let [text, _, _, field] = s.colors();
                    SetTextColor(dc, text);
                    SetBkColor(dc, field);
                    s.field
                });
                brush.map_or_else(|| DefWindowProcW(hwnd, msg, wp, lp), |b| LRESULT(b.0 as isize))
            }
            // Beside the text, but still on its field.
            WM_LBUTTONDOWN => {
                let at = POINT { x: (lp.0 & 0xFFFF) as i16 as i32, y: (lp.0 >> 16 & 0xFFFF) as i16 as i32 };
                let hit = with(|s| (0..s.edits.len()).find(|&i| PtInRect(&s.field(i), at).as_bool()).map(|i| s.edits[i])).flatten();
                if let Some(e) = hit {
                    let _ = SetFocus(Some(e));
                    SendMessageW(e, EM_SETSEL, Some(WPARAM(usize::MAX)), Some(LPARAM(-1)));
                }
                LRESULT(0)
            }
            WM_ERASEBKGND => LRESULT(1),
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let dc = BeginPaint(hwnd, &mut ps);
                let mut all = RECT::default();
                let _ = GetClientRect(hwnd, &mut all);
                with(|s| s.paint(dc, all));
                let _ = EndPaint(hwnd, &ps);
                LRESULT(0)
            }
            WM_DPICHANGED => {
                let r = &*(lp.0 as *const RECT);
                let _ = SetWindowPos(hwnd, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
                with(|s| s.dress(hwnd));
                LRESULT(0)
            }
            WM_SETTINGCHANGE => {
                with(|s| if s.dark != dark() { s.dress(hwnd) });
                LRESULT(0)
            }
            WM_CLOSE => {
                save();
                let _ = DestroyWindow(hwnd);
                LRESULT(0)
            }
            WM_DESTROY => {
                OPEN.store(0, Ordering::Relaxed);
                PostQuitMessage(0);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}

#[cfg(test)]
#[test]
fn the_window_opens_and_closes_again() {
    for _ in 0..2 {
        live(false).unwrap();
        assert_eq!(OPEN.load(Ordering::Relaxed), 0);
    }
}
