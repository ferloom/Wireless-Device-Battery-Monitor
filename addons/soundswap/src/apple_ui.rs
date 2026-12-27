//! Apple / macOS System Settings style custom-drawn audio device manager for SoundSwap.
//!
//! Architecture notes:
//! - Single offscreen 32-bit BGRA `DIBSection` rendered with pure-Rust anti-aliased SDF rounded
//!   cards, Apple capsule toggle switches, hairline dividers, and ClearType GDI text, blitted
//!   atomically in `WM_PAINT` (zero flicker, full Light & Dark mode, HiDPI-aware).
//! - ZERO `RefCell` / global mutable locks: window state is owned exclusively by the UI thread via
//!   `GWLP_USERDATA` and never borrowed across re-entrant Win32 calls — structurally crash-proof.
use crate::audio;
use crate::logic::{DeviceKindOverride, Flow, FormKind, Settings, clean_device_name, infer_form_from_text};
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::mpsc::Sender;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE, DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
use windows::Win32::UI::HiDpi::{AdjustWindowRectExForDpi, GetDpiForWindow};
use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{HSTRING, PCWSTR, w};

const CLASS: PCWSTR = w!("BatteryHub.SoundSwap.AppleManager");
const STYLE: WINDOW_STYLE = WINDOW_STYLE(WS_CAPTION.0 | WS_SYSMENU.0 | WS_CLIPCHILDREN.0);
const WM_SET_FILTER: u32 = WM_APP + 10;
const ID_INLINE_EDIT: usize = 9001;
const ES_AUTOHSCROLL_STYLE: u32 = 0x0080;

/// BatteryHub's version: this add-on ships with it and has no version of its own.
const VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FilterTab {
    All = 0,
    Output = 1,
    Input = 2,
}

static OPEN: AtomicBool = AtomicBool::new(false);
static WINDOW: AtomicIsize = AtomicIsize::new(0);

#[derive(Clone)]
struct DevItem {
    id: String,
    sys_name: String,
    note: String,
    flow: Flow,
    detected_form: FormKind,
    kind_override: DeviceKindOverride,
    selected: bool,
    is_current: bool,
    unplugged: bool,
}

impl DevItem {
    fn display_title(&self) -> &str {
        if !self.note.trim().is_empty() {
            self.note.trim()
        } else {
            &self.sys_name
        }
    }

    fn effective_form(&self) -> FormKind {
        if self.flow == Flow::Input {
            return FormKind::Microphone;
        }
        match self.kind_override {
            DeviceKindOverride::Speaker => FormKind::Speaker,
            DeviceKindOverride::Headphone => FormKind::Headphone,
            DeviceKindOverride::Monitor => FormKind::Monitor,
            DeviceKindOverride::Auto => {
                if !self.note.trim().is_empty()
                    && let Some(f) = infer_form_from_text(&self.note)
                {
                    return f;
                }
                self.detected_form
            }
        }
    }

    fn cycle_kind(&mut self) {
        self.kind_override = match self.effective_form() {
            FormKind::Speaker => DeviceKindOverride::Headphone,
            FormKind::Headphone => DeviceKindOverride::Monitor,
            FormKind::Monitor | FormKind::Microphone => DeviceKindOverride::Speaker,
        };
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HitId {
    Tab(FilterTab),
    MasterOutput,
    MasterInput,
    RowToggle(bool, usize), // (is_input, index)
    RowKind(usize),         // output index
    RowNote(bool, usize),   // (is_input, index)
    ResetAll,
    Done,
}

#[derive(Clone, Copy)]
struct HitRect {
    rect: RECT,
    id: HitId,
}

#[derive(Clone, Copy)]
struct Palette {
    dark: bool,
    bg: [u8; 3],
    card: [u8; 3],
    card_border: [u8; 3],
    divider: [u8; 3],
    footer: [u8; 3],
    text: [u8; 3],
    subtext: [u8; 3],
    pill_bg: [u8; 3],
    pill_hover: [u8; 3],
    row_hover: [u8; 3],
    seg_bg: [u8; 3],
    seg_active: [u8; 3],
    switch_off: [u8; 3],
    switch_on: [u8; 3],
    blue: [u8; 3],
    blue_soft: [u8; 3],
    purple: [u8; 3],
    purple_soft: [u8; 3],
    tile_off: [u8; 3],
    tile_off_fg: [u8; 3],
}

impl Palette {
    fn for_theme(dark: bool) -> Self {
        if dark {
            Self {
                dark: true,
                bg: [24, 24, 27],
                card: [36, 36, 40],
                card_border: [56, 56, 60],
                divider: [50, 50, 54],
                footer: [28, 28, 31],
                text: [245, 245, 247],
                subtext: [158, 158, 166],
                pill_bg: [50, 50, 54],
                pill_hover: [66, 66, 70],
                row_hover: [46, 46, 50],
                seg_bg: [40, 40, 44],
                seg_active: [74, 74, 79],
                switch_off: [86, 86, 92],
                switch_on: [48, 209, 88],
                blue: [10, 132, 255],
                blue_soft: [22, 48, 82],
                purple: [191, 110, 245],
                purple_soft: [52, 32, 74],
                tile_off: [50, 50, 54],
                tile_off_fg: [140, 140, 148],
            }
        } else {
            Self {
                dark: false,
                bg: [245, 245, 247],
                card: [255, 255, 255],
                card_border: [228, 228, 232],
                divider: [236, 236, 240],
                footer: [250, 250, 252],
                text: [29, 29, 31],
                subtext: [110, 110, 117],
                pill_bg: [243, 243, 246],
                pill_hover: [231, 231, 236],
                row_hover: [244, 244, 247],
                seg_bg: [233, 233, 238],
                seg_active: [255, 255, 255],
                switch_off: [209, 209, 214],
                switch_on: [52, 199, 89],
                blue: [0, 122, 255],
                blue_soft: [228, 241, 255],
                purple: [175, 82, 222],
                purple_soft: [245, 235, 253],
                tile_off: [241, 241, 245],
                tile_off_fg: [142, 142, 150],
            }
        }
    }
}

struct Fonts {
    title: HFONT,
    heading: HFONT,
    section: HFONT,
    body_bold: HFONT,
    body: HFONT,
    small: HFONT,
    chip: HFONT,
    badge: HFONT,
    icon_lg: HFONT,
    icon_sm: HFONT,
    icon_xs: HFONT,
}

impl Fonts {
    fn create(s: f32) -> Self {
        let px = |v: f32| (v * s).round().max(9.0) as i32;
        Self {
            title: make_font("Microsoft YaHei UI", px(20.0), 600),
            heading: make_font("Microsoft YaHei UI", px(14.5), 600),
            section: make_font("Microsoft YaHei UI", px(12.5), 600),
            body_bold: make_font("Microsoft YaHei UI", px(13.0), 600),
            body: make_font("Microsoft YaHei UI", px(12.5), 400),
            small: make_font("Microsoft YaHei UI", px(11.5), 400),
            chip: make_font("Microsoft YaHei UI", px(11.0), 500),
            badge: make_font("Microsoft YaHei UI", px(10.5), 600),
            icon_lg: make_icon_font(px(16.0)),
            icon_sm: make_icon_font(px(12.0)),
            icon_xs: make_icon_font(px(10.0)),
        }
    }

    fn destroy(&self) {
        unsafe {
            for f in [
                self.title,
                self.heading,
                self.section,
                self.body_bold,
                self.body,
                self.small,
                self.chip,
                self.badge,
                self.icon_lg,
                self.icon_sm,
                self.icon_xs,
            ] {
                if !f.0.is_null() {
                    let _ = DeleteObject(HGDIOBJ(f.0));
                }
            }
        }
    }
}

struct Canvas {
    w: i32,
    h: i32,
    dc: HDC,
    bmp: HBITMAP,
    old_bmp: HGDIOBJ,
    bits: *mut u8,
}

impl Canvas {
    fn new(w: i32, h: i32) -> Option<Self> {
        unsafe {
            let screen = GetDC(None);
            let dc = CreateCompatibleDC(Some(screen));
            ReleaseDC(None, screen);
            if dc.0.is_null() {
                return None;
            }
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w,
                    biHeight: -h, // top-down DIB
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
            let bmp = CreateDIBSection(Some(dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0).ok()?;
            if bits.is_null() {
                let _ = DeleteObject(HGDIOBJ(bmp.0));
                let _ = DeleteDC(dc);
                return None;
            }
            let old_bmp = SelectObject(dc, HGDIOBJ(bmp.0));
            SetBkMode(dc, TRANSPARENT);
            Some(Self { w, h, dc, bmp, old_bmp, bits: bits.cast() })
        }
    }

    fn clear(&mut self, rgb: [u8; 3]) {
        let pixels = unsafe { std::slice::from_raw_parts_mut(self.bits, (self.w * self.h * 4) as usize) };
        for px in pixels.chunks_exact_mut(4) {
            px[0] = rgb[2];
            px[1] = rgb[1];
            px[2] = rgb[0];
            px[3] = 255;
        }
    }

    #[inline]
    fn blend_px(&mut self, x: i32, y: i32, rgb: [u8; 3], alpha: f32) {
        if x < 0 || y < 0 || x >= self.w || y >= self.h || alpha <= 0.001 {
            return;
        }
        let a = alpha.clamp(0.0, 1.0);
        let idx = ((y * self.w + x) * 4) as usize;
        unsafe {
            let p = self.bits.add(idx);
            let inv = 1.0 - a;
            *p = ((*p as f32) * inv + (rgb[2] as f32) * a).round() as u8;
            *p.add(1) = ((*p.add(1) as f32) * inv + (rgb[1] as f32) * a).round() as u8;
            *p.add(2) = ((*p.add(2) as f32) * inv + (rgb[0] as f32) * a).round() as u8;
            *p.add(3) = 255;
        }
    }

    fn fill_rect(&mut self, x: i32, y: i32, w: i32, h: i32, rgb: [u8; 3], alpha: f32) {
        let x0 = x.max(0);
        let y0 = y.max(0);
        let x1 = (x + w).min(self.w);
        let y1 = (y + h).min(self.h);
        for yy in y0..y1 {
            for xx in x0..x1 {
                self.blend_px(xx, yy, rgb, alpha);
            }
        }
    }

    fn rrect(&mut self, x: f32, y: f32, w: f32, h: f32, r: f32, fill: [u8; 3], alpha: f32, border: Option<([u8; 3], f32)>) {
        if w <= 0.0 || h <= 0.0 {
            return;
        }
        let r = r.min(w * 0.5).min(h * 0.5).max(0.0);
        let cx = x + w * 0.5;
        let cy = y + h * 0.5;
        let hx = w * 0.5 - r;
        let hy = h * 0.5 - r;
        let x0 = (x.floor() as i32 - 1).max(0);
        let y0 = (y.floor() as i32 - 1).max(0);
        let x1 = ((x + w).ceil() as i32 + 1).min(self.w);
        let y1 = ((y + h).ceil() as i32 + 1).min(self.h);

        for yy in y0..y1 {
            let py = (yy as f32 + 0.5 - cy).abs() - hy;
            let qy = py.max(0.0);
            for xx in x0..x1 {
                let px = (xx as f32 + 0.5 - cx).abs() - hx;
                let qx = px.max(0.0);
                let dist = (qx * qx + qy * qy).sqrt() + px.max(py).min(0.0) - r;
                let cov = (0.5 - dist).clamp(0.0, 1.0);
                if cov <= 0.0 {
                    continue;
                }
                if let Some((bc, bw)) = border {
                    let inner_cov = (0.5 - (dist + bw)).clamp(0.0, 1.0);
                    let border_cov = (cov - inner_cov).clamp(0.0, 1.0);
                    if inner_cov > 0.0 {
                        self.blend_px(xx, yy, fill, inner_cov * alpha);
                    }
                    if border_cov > 0.0 {
                        self.blend_px(xx, yy, bc, border_cov * alpha);
                    }
                } else {
                    self.blend_px(xx, yy, fill, cov * alpha);
                }
            }
        }
    }

    fn circle(&mut self, cx: f32, cy: f32, r: f32, rgb: [u8; 3], alpha: f32) {
        let x0 = ((cx - r).floor() as i32 - 1).max(0);
        let y0 = ((cy - r).floor() as i32 - 1).max(0);
        let x1 = ((cx + r).ceil() as i32 + 1).min(self.w);
        let y1 = ((cy + r).ceil() as i32 + 1).min(self.h);
        for yy in y0..y1 {
            let dy = yy as f32 + 0.5 - cy;
            for xx in x0..x1 {
                let dx = xx as f32 + 0.5 - cx;
                let dist = (dx * dx + dy * dy).sqrt() - r;
                let cov = (0.5 - dist).clamp(0.0, 1.0);
                if cov > 0.0 {
                    self.blend_px(xx, yy, rgb, cov * alpha);
                }
            }
        }
    }

    /// Draws an authentic Apple/iOS capsule toggle switch with soft knob shadow.
    fn draw_capsule_switch(&mut self, x: f32, y: f32, w: f32, h: f32, on: bool, hovered: bool, dim: bool, pal: &Palette) {
        let base = if on { pal.switch_on } else { pal.switch_off };
        let track = if dim { mix(base, pal.card, 0.55) } else { base };
        let track_col = if hovered && !dim { shade(track, if pal.dark { 1.08 } else { 0.94 }) } else { track };
        self.rrect(x, y, w, h, h * 0.5, track_col, 1.0, None);

        let pad = h * 0.085;
        let kr = h * 0.5 - pad;
        let kx = if on { x + w - pad - kr } else { x + pad + kr };
        let ky = y + h * 0.5;
        // Soft drop shadow under the white circular knob
        let shadow_a = if dim { 0.07 } else if pal.dark { 0.30 } else { 0.16 };
        self.circle(kx, ky + (h * 0.05).max(1.0), kr + 0.7, [0, 0, 0], shadow_a);
        self.circle(kx, ky, kr, if dim { mix([255, 255, 255], pal.card, 0.25) } else { [255, 255, 255] }, 1.0);
    }

    /// Layered soft shadow used beneath floating white cards.
    fn soft_shadow(&mut self, x: f32, y: f32, w: f32, h: f32, r: f32, dark: bool) {
        for (dy, grow, a) in [(1.0_f32, 0.0_f32, if dark { 0.16 } else { 0.030 }), (2.5, 0.0, if dark { 0.12 } else { 0.026 }), (1.0, 2.0, if dark { 0.08 } else { 0.022 })] {
            self.rrect(x - grow, y + dy, w + grow * 2.0, h + grow, r + grow, [0, 0, 0], a, None);
        }
    }

    fn measure_text_w(&self, text: &str, font: HFONT) -> i32 {
        let wide: Vec<u16> = text.encode_utf16().collect();
        let mut sz = windows::Win32::Foundation::SIZE::default();
        unsafe {
            let old = SelectObject(self.dc, HGDIOBJ(font.0));
            let _ = GetTextExtentPoint32W(self.dc, &wide, &mut sz);
            SelectObject(self.dc, old);
        }
        sz.cx
    }

    fn text(&mut self, text: &str, font: HFONT, rgb: [u8; 3], mut rc: RECT, flags: DRAW_TEXT_FORMAT) {
        let mut wide: Vec<u16> = text.encode_utf16().collect();
        unsafe {
            let old = SelectObject(self.dc, HGDIOBJ(font.0));
            SetTextColor(self.dc, COLORREF((rgb[0] as u32) | ((rgb[1] as u32) << 8) | ((rgb[2] as u32) << 16)));
            DrawTextW(self.dc, &mut wide, &mut rc, flags | DT_NOPREFIX);
            SelectObject(self.dc, old);
        }
    }

    fn blit_to(&self, target: HDC) {
        unsafe {
            let _ = BitBlt(target, 0, 0, self.w, self.h, Some(self.dc), 0, 0, SRCCOPY);
        }
    }

    /// Saves the current 32-bit BGRA canvas to a standard uncompressed BMP file (for visual testing).
    #[allow(dead_code)]
    fn save_bmp(&self, path: &std::path::Path) -> std::io::Result<()> {
        let row_bytes = (self.w * 4) as usize;
        let img_bytes = row_bytes * (self.h as usize);
        let file_size = 54 + img_bytes;
        let mut out = Vec::with_capacity(file_size);
        out.extend_from_slice(b"BM");
        out.extend_from_slice(&(file_size as u32).to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&54u32.to_le_bytes());
        out.extend_from_slice(&40u32.to_le_bytes());
        out.extend_from_slice(&(self.w as i32).to_le_bytes());
        out.extend_from_slice(&(-(self.h as i32)).to_le_bytes()); // top-down
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&32u16.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&(img_bytes as u32).to_le_bytes());
        out.extend_from_slice(&[0u8; 16]);
        let pixels = unsafe { std::slice::from_raw_parts(self.bits, img_bytes) };
        out.extend_from_slice(pixels);
        std::fs::write(path, out)
    }
}

impl Drop for Canvas {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.old_bmp);
            let _ = DeleteObject(HGDIOBJ(self.bmp.0));
            let _ = DeleteDC(self.dc);
        }
    }
}

fn shade(rgb: [u8; 3], factor: f32) -> [u8; 3] {
    [
        ((rgb[0] as f32) * factor).clamp(0.0, 255.0).round() as u8,
        ((rgb[1] as f32) * factor).clamp(0.0, 255.0).round() as u8,
        ((rgb[2] as f32) * factor).clamp(0.0, 255.0).round() as u8,
    ]
}

/// Blends `a` toward `b` by `t` (0.0 = a, 1.0 = b).
fn mix(a: [u8; 3], b: [u8; 3], t: f32) -> [u8; 3] {
    let t = t.clamp(0.0, 1.0);
    let inv = 1.0 - t;
    [
        ((a[0] as f32) * inv + (b[0] as f32) * t).round() as u8,
        ((a[1] as f32) * inv + (b[1] as f32) * t).round() as u8,
        ((a[2] as f32) * inv + (b[2] as f32) * t).round() as u8,
    ]
}

fn pt_in_rect(rc: RECT, x: i32, y: i32) -> bool {
    x >= rc.left && x < rc.right && y >= rc.top && y < rc.bottom
}

/// Makes `window` the foreground window even though this add-on was started in the background by
/// BatteryHub: attaches to the foreground thread's input for the call, so the first click on the
/// title-bar close button actually closes it instead of only activating an inactive window.
unsafe fn take_foreground(window: HWND) {
    use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
    unsafe {
        let front = GetWindowThreadProcessId(GetForegroundWindow(), None);
        let me = GetCurrentThreadId();
        let attached = front != 0 && front != me && AttachThreadInput(me, front, true).as_bool();
        let _ = SetForegroundWindow(window);
        if attached {
            let _ = AttachThreadInput(me, front, false);
        }
    }
}

fn is_dark_mode() -> bool {
    let mut val = 1u32;
    let mut size = 4u32;
    let ok = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize"),
            w!("AppsUseLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some((&mut val as *mut u32).cast()),
            Some(&mut size),
        )
    };
    ok.is_ok() && val == 0
}

fn make_font(face: &str, height: i32, weight: i32) -> HFONT {
    let mut lf = LOGFONTW {
        lfHeight: -height,
        lfWeight: weight,
        lfCharSet: DEFAULT_CHARSET,
        lfQuality: CLEARTYPE_QUALITY,
        ..Default::default()
    };
    let wide: Vec<u16> = face.encode_utf16().chain([0]).collect();
    let len = wide.len().min(lf.lfFaceName.len());
    lf.lfFaceName[..len].copy_from_slice(&wide[..len]);
    unsafe { CreateFontIndirectW(&lf) }
}

fn make_icon_font(height: i32) -> HFONT {
    let face = if std::path::Path::new(r"C:\Windows\Fonts\SegoeIcons.ttf").exists() {
        "Segoe Fluent Icons"
    } else {
        "Segoe MDL2 Assets"
    };
    make_font(face, height, 400)
}

struct Panel {
    zh: bool,
    scale: f32,
    w: i32,
    h: i32,
    pal: Palette,
    fonts: Fonts,
    filter: FilterTab,
    enable_output: bool,
    enable_input: bool,
    outputs: Vec<DevItem>,
    inputs: Vec<DevItem>,
    scroll_y: i32,
    max_scroll: i32,
    hover: Option<HitId>,
    hits: Vec<HitRect>,
    // Inline remark editing overlay (optional native EDIT child shown only while editing)
    edit_hwnd: Option<HWND>,
    edit_target: Option<(bool, usize)>,
    edit_brush: HBRUSH,
    canvas: Option<Canvas>,
}

impl Panel {
    fn px(&self, v: f32) -> i32 {
        (v * self.scale).round() as i32
    }

    fn pxf(&self, v: f32) -> f32 {
        v * self.scale
    }

    fn selected_count(&self, flow: Flow) -> usize {
        let list = match flow {
            Flow::Output => &self.outputs,
            Flow::Input => &self.inputs,
        };
        list.iter().filter(|d| d.selected && !d.unplugged).count()
    }

    fn render(&mut self) {
        if self.canvas.as_ref().is_none_or(|c| c.w != self.w || c.h != self.h) {
            self.canvas = Canvas::new(self.w, self.h);
        }
        let Some(mut canvas) = self.canvas.take() else { return };
        self.hits.clear();

        let pal = self.pal;
        let pad = self.px(24.0);
        let header_h = self.px(76.0);
        let footer_h = self.px(60.0);
        let body_top = header_h;
        let body_bottom = self.h - footer_h;
        let content_w = self.w - pad * 2;

        canvas.clear(pal.bg);

        // --- Layout metrics (logical px, DPI-scaled) ---
        let sec_hdr_h = self.px(30.0);
        let hdr_gap = self.px(8.0);
        let row_h = self.px(64.0);
        let section_gap = self.px(18.0);
        let top_pad = self.px(6.0);
        let bottom_pad = self.px(10.0);
        let show_out = matches!(self.filter, FilterTab::All | FilterTab::Output);
        let show_in = matches!(self.filter, FilterTab::All | FilterTab::Input);

        let mut total_body_h = top_pad;
        if show_out {
            total_body_h += sec_hdr_h + hdr_gap + (self.outputs.len().max(1) as i32) * row_h;
            if show_in {
                total_body_h += section_gap;
            }
        }
        if show_in {
            total_body_h += sec_hdr_h + hdr_gap + (self.inputs.len().max(1) as i32) * row_h;
        }
        total_body_h += bottom_pad;

        let view_h = (body_bottom - body_top).max(1);
        self.max_scroll = (total_body_h - view_h).max(0);
        self.scroll_y = self.scroll_y.clamp(0, self.max_scroll);

        let mut tip: Option<(RECT, String)> = None;
        let mut y = body_top + top_pad - self.scroll_y;

        if show_out {
            y = self.draw_module(
                &mut canvas,
                Flow::Output,
                pad,
                y,
                content_w,
                sec_hdr_h,
                hdr_gap,
                row_h,
                body_top,
                body_bottom,
                &mut tip,
            );
            y += section_gap;
        }
        if show_in {
            let _ = self.draw_module(
                &mut canvas,
                Flow::Input,
                pad,
                y,
                content_w,
                sec_hdr_h,
                hdr_gap,
                row_h,
                body_top,
                body_bottom,
                &mut tip,
            );
        }

        // Slim scrollbar thumb when content overflows
        if self.max_scroll > 0 {
            let track_top = body_top + self.px(8.0);
            let track_h = (body_bottom - body_top - self.px(16.0)).max(20) as f32;
            let thumb_h = (track_h * (view_h as f32 / total_body_h as f32)).clamp(self.pxf(30.0), track_h);
            let ratio = self.scroll_y as f32 / self.max_scroll as f32;
            let thumb_y = track_top as f32 + ratio * (track_h - thumb_h);
            canvas.rrect(
                (self.w - self.px(8.0)) as f32,
                thumb_y,
                self.pxf(4.0),
                thumb_h,
                self.pxf(2.0),
                pal.subtext,
                0.38,
                None,
            );
        }

        // --- Pinned Header ---
        canvas.fill_rect(0, 0, self.w, body_top, pal.bg, 1.0);

        // Title + one-line caption
        let title = if self.zh { "音频设备" } else { "Audio Devices" };
        let sub = if self.zh {
            "开启开关的设备会参与点击与快捷键轮换"
        } else {
            "Devices switched on take part in click & hotkey rotation"
        };
        canvas.text(
            title,
            self.fonts.title,
            pal.text,
            RECT { left: pad, top: self.px(15.0), right: self.w - self.px(220.0), bottom: self.px(42.0) },
            DT_LEFT | DT_VCENTER | DT_SINGLELINE,
        );
        canvas.text(
            sub,
            self.fonts.small,
            pal.subtext,
            RECT { left: pad, top: self.px(44.0), right: self.w - pad, bottom: self.px(62.0) },
            DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
        );

        // Apple segmented control: 全部 | 输出 | 输入
        let seg_w = self.px(180.0);
        let seg_h = self.px(32.0);
        let seg_x = self.w - pad - seg_w;
        let seg_y = self.px(22.0);
        canvas.rrect(seg_x as f32, seg_y as f32, seg_w as f32, seg_h as f32, self.pxf(9.0), pal.seg_bg, 1.0, None);
        let segs = if self.zh {
            [(FilterTab::All, "全部"), (FilterTab::Output, "输出"), (FilterTab::Input, "输入")]
        } else {
            [(FilterTab::All, "All"), (FilterTab::Output, "Output"), (FilterTab::Input, "Input")]
        };
        let inset = self.px(2.0);
        let item_w = (seg_w - inset * 2) / 3;
        for (i, (tab, lbl)) in segs.iter().enumerate() {
            let ix = seg_x + inset + (i as i32) * item_w;
            let iy = seg_y + inset;
            let ih = seg_h - inset * 2;
            let rc = RECT { left: ix, top: iy, right: ix + item_w, bottom: iy + ih };
            let active = self.filter == *tab;
            if active {
                if !pal.dark {
                    canvas.rrect(ix as f32, (iy + 1) as f32, item_w as f32, ih as f32, self.pxf(7.0), [0, 0, 0], 0.10, None);
                }
                canvas.rrect(ix as f32, iy as f32, item_w as f32, ih as f32, self.pxf(7.0), pal.seg_active, 1.0, None);
            } else if self.hover == Some(HitId::Tab(*tab)) {
                canvas.rrect(ix as f32, iy as f32, item_w as f32, ih as f32, self.pxf(7.0), pal.pill_hover, 0.55, None);
            }
            canvas.text(
                lbl,
                if active { self.fonts.body_bold } else { self.fonts.body },
                if active { pal.text } else { pal.subtext },
                rc,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE,
            );
            self.hits.push(HitRect { rect: rc, id: HitId::Tab(*tab) });
        }

        // --- Pinned Bottom Footer ---
        canvas.fill_rect(0, body_bottom, self.w, footer_h, pal.footer, 1.0);
        canvas.fill_rect(0, body_bottom, self.w, 1, pal.divider, 1.0);

        let btn_h = self.px(32.0);
        let btn_y = body_bottom + (footer_h - btn_h) / 2;

        // Left: quiet text button "全部参与" (back to all-devices mode)
        let reset_lbl = if self.zh { "全部参与" } else { "Select all" };
        let reset_tw = canvas.measure_text_w(reset_lbl, self.fonts.body);
        let reset_w = reset_tw + self.px(22.0);
        let reset_rc = RECT {
            left: pad - self.px(11.0),
            top: btn_y,
            right: pad - self.px(11.0) + reset_w,
            bottom: btn_y + btn_h,
        };
        let reset_hover = self.hover == Some(HitId::ResetAll);
        if reset_hover {
            canvas.rrect(reset_rc.left as f32, reset_rc.top as f32, reset_w as f32, btn_h as f32, self.pxf(8.0), pal.pill_hover, 1.0, None);
        }
        canvas.text(
            reset_lbl,
            self.fonts.body,
            if reset_hover { pal.text } else { pal.subtext },
            reset_rc,
            DT_CENTER | DT_VCENTER | DT_SINGLELINE,
        );
        self.hits.push(HitRect { rect: reset_rc, id: HitId::ResetAll });

        // Version label (updates for an official add-on are handled on BatteryHub's Add-ons page)
        canvas.text(
            &format!("v{VERSION}"),
            self.fonts.chip,
            pal.subtext,
            RECT { left: reset_rc.right + self.px(12.0), top: btn_y, right: reset_rc.right + self.px(112.0), bottom: btn_y + btn_h },
            DT_LEFT | DT_VCENTER | DT_SINGLELINE,
        );

        // Right: single Apple-blue Done button (all toggles apply live immediately)
        let done_w = self.px(78.0);
        let done_rc = RECT { left: self.w - pad - done_w, top: btn_y, right: self.w - pad, bottom: btn_y + btn_h };
        let done_bg = if self.hover == Some(HitId::Done) { shade(pal.blue, 0.88) } else { pal.blue };
        canvas.rrect(done_rc.left as f32, done_rc.top as f32, done_w as f32, btn_h as f32, self.pxf(9.0), done_bg, 1.0, None);
        canvas.text(
            if self.zh { "完成" } else { "Done" },
            self.fonts.body_bold,
            [255, 255, 255],
            done_rc,
            DT_CENTER | DT_VCENTER | DT_SINGLELINE,
        );
        self.hits.push(HitRect { rect: done_rc, id: HitId::Done });

        // Hover tooltip floats above cards, header and footer
        if let Some((anchor, text)) = tip {
            let tw = canvas.measure_text_w(&text, self.fonts.badge);
            let pw = tw + self.px(16.0);
            let ph = self.px(24.0);
            let mut tx = anchor.left + (anchor.right - anchor.left) / 2 - pw / 2;
            tx = tx.clamp(pad, (self.w - pad - pw).max(pad));
            let mut ty = anchor.top - ph - self.px(6.0);
            if ty < header_h + self.px(4.0) {
                ty = anchor.bottom + self.px(6.0);
            }
            ty = ty.clamp(0, (self.h - ph - self.px(2.0)).max(0));
            let tip_bg = if pal.dark { [104, 104, 112] } else { [36, 36, 40] };
            canvas.rrect(tx as f32, ty as f32, pw as f32, ph as f32, self.pxf(6.0), tip_bg, 0.97, None);
            canvas.text(
                &text,
                self.fonts.badge,
                [250, 250, 252],
                RECT { left: tx, top: ty, right: tx + pw, bottom: ty + ph },
                DT_CENTER | DT_VCENTER | DT_SINGLELINE,
            );
        }

        self.canvas = Some(canvas);
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_module(
        &mut self,
        canvas: &mut Canvas,
        flow: Flow,
        pad: i32,
        mut y: i32,
        content_w: i32,
        sec_hdr_h: i32,
        hdr_gap: i32,
        row_h: i32,
        body_top: i32,
        body_bottom: i32,
        tip: &mut Option<(RECT, String)>,
    ) -> i32 {
        let pal = self.pal;
        let is_in = flow == Flow::Input;
        let enabled = if is_in { self.enable_input } else { self.enable_output };
        let accent = if is_in { pal.purple } else { pal.blue };
        let accent_soft = if is_in { pal.purple_soft } else { pal.blue_soft };
        let sel_count = self.selected_count(flow);
        let list_len = if is_in { self.inputs.len() } else { self.outputs.len() };
        let sw_w = self.pxf(42.0);
        let sw_h = self.pxf(24.0);

        // --- Section header (above the card) ---
        if y + sec_hdr_h > body_top && y < body_bottom {
            let bar_w = self.pxf(3.0);
            let bar_h = self.pxf(12.0);
            let bar_x = pad as f32 + self.pxf(1.0);
            let bar_y = y as f32 + (sec_hdr_h as f32 - bar_h) * 0.5;
            canvas.rrect(
                bar_x,
                bar_y,
                bar_w,
                bar_h,
                bar_w * 0.5,
                if enabled { accent } else { pal.subtext },
                if enabled { 1.0 } else { 0.55 },
                None,
            );

            let sec_title = match (is_in, self.zh) {
                (false, true) => "输出设备",
                (true, true) => "输入设备",
                (false, false) => "Output devices",
                (true, false) => "Input devices",
            };
            let title_x = pad + self.px(13.0);
            let title_w = canvas.measure_text_w(sec_title, self.fonts.section);
            canvas.text(
                sec_title,
                self.fonts.section,
                if enabled { pal.text } else { pal.subtext },
                RECT { left: title_x, top: y, right: title_x + title_w + self.px(2.0), bottom: y + sec_hdr_h },
                DT_LEFT | DT_VCENTER | DT_SINGLELINE,
            );

            // Count chip beside the title: 全部 3 个 / 已选 2 / 3 / 已停用
            let (count_txt, count_bg, count_fg) = if !enabled {
                ((if self.zh { "已停用" } else { "Off" }).to_owned(), pal.pill_bg, pal.subtext)
            } else if list_len > 0 && sel_count == list_len {
                (
                    if self.zh { format!("全部 {list_len} 个") } else { format!("All {list_len}") },
                    accent_soft,
                    accent,
                )
            } else {
                (
                    if self.zh { format!("已选 {sel_count} / {list_len}") } else { format!("{sel_count} of {list_len}") },
                    accent_soft,
                    accent,
                )
            };
            let cw = canvas.measure_text_w(&count_txt, self.fonts.badge) + self.px(14.0);
            let ch = self.px(20.0);
            let cx = title_x + title_w + self.px(8.0);
            let cy = y + (sec_hdr_h - ch) / 2;
            canvas.rrect(cx as f32, cy as f32, cw as f32, ch as f32, self.pxf(10.0), count_bg, 1.0, None);
            canvas.text(
                &count_txt,
                self.fonts.badge,
                count_fg,
                RECT { left: cx, top: cy, right: cx + cw, bottom: cy + ch },
                DT_CENTER | DT_VCENTER | DT_SINGLELINE,
            );

            // Right side: master enable label + capsule switch
            let sw_x = (pad + content_w) as f32 - sw_w;
            let sw_y = y as f32 + (sec_hdr_h as f32 - sw_h) * 0.5;
            let master_lbl = if self.zh { "启用" } else { "Enable" };
            canvas.text(
                master_lbl,
                self.fonts.small,
                pal.subtext,
                RECT { left: pad + content_w - self.px(150.0), top: y, right: sw_x as i32 - self.px(9.0), bottom: y + sec_hdr_h },
                DT_RIGHT | DT_VCENTER | DT_SINGLELINE,
            );
            let hit_id = if is_in { HitId::MasterInput } else { HitId::MasterOutput };
            canvas.draw_capsule_switch(sw_x, sw_y, sw_w, sw_h, enabled, self.hover == Some(hit_id), false, &pal);
            let hit_rc = RECT {
                left: sw_x as i32 - self.px(6.0),
                top: (sw_y as i32 - self.px(6.0)).max(body_top),
                right: (sw_x + sw_w) as i32 + self.px(6.0),
                bottom: ((sw_y + sw_h) as i32 + self.px(6.0)).min(body_bottom),
            };
            if hit_rc.bottom > hit_rc.top {
                self.hits.push(HitRect { rect: hit_rc, id: hit_id });
            }
        }
        y += sec_hdr_h + hdr_gap;

        // --- Elevated rounded module card ---
        let card_h = list_len.max(1) as i32 * row_h;
        let card_top = y;
        let card_left = pad;
        let card_right = pad + content_w;
        if card_top + card_h > body_top && card_top < body_bottom {
            canvas.soft_shadow(card_left as f32, card_top as f32, content_w as f32, card_h as f32, self.pxf(14.0), pal.dark);
            canvas.rrect(
                card_left as f32,
                card_top as f32,
                content_w as f32,
                card_h as f32,
                self.pxf(14.0),
                pal.card,
                1.0,
                Some((pal.card_border, 1.0)),
            );
        }

        if list_len == 0 {
            if y + row_h > body_top && y < body_bottom {
                let empty = match (is_in, self.zh) {
                    (false, true) => "未检测到可用的输出设备",
                    (true, true) => "未检测到可用的麦克风",
                    (false, false) => "No output devices found",
                    (true, false) => "No microphones found",
                };
                canvas.text(
                    empty,
                    self.fonts.body,
                    pal.subtext,
                    RECT { left: pad + self.px(18.0), top: y, right: pad + content_w - self.px(18.0), bottom: y + row_h },
                    DT_LEFT | DT_VCENTER | DT_SINGLELINE,
                );
            }
            return card_top + card_h;
        }

        let tile_s = self.px(36.0);
        let row_pad = self.px(14.0);
        let pencil_s = self.px(28.0);
        let kind_h = self.px(26.0);
        let right0 = card_right - self.px(15.0);
        let text_x = pad + row_pad + tile_s + self.px(12.0);

        for idx in 0..list_len {
            let ry = card_top + (idx as i32) * row_h;
            if ry + row_h <= body_top || ry >= body_bottom {
                continue;
            }

            // Inset hairline divider between rows, aligned with the title column
            if idx > 0 && ry > body_top {
                canvas.fill_rect(text_x, ry, right0 - text_x, 1, pal.divider, 0.9);
            }

            let item = if is_in { self.inputs[idx].clone() } else { self.outputs[idx].clone() };
            let form = item.effective_form();
            let row_id = HitId::RowToggle(is_in, idx);
            let kind_id = HitId::RowKind(idx);
            let note_id = HitId::RowNote(is_in, idx);
            let row_hovered = enabled
                && matches!(self.hover, Some(h) if h == row_id || h == note_id || (!is_in && h == kind_id));

            if row_hovered {
                canvas.rrect(
                    (card_left + self.px(4.0)) as f32,
                    (ry + self.px(2.0)) as f32,
                    (content_w - self.px(8.0)) as f32,
                    (row_h - self.px(4.0)) as f32,
                    self.pxf(10.0),
                    pal.row_hover,
                    1.0,
                    None,
                );
            }

            // Whole-row toggle hit area (pushed first so the small controls above win hit-testing)
            if enabled {
                let row_rc = RECT {
                    left: card_left,
                    top: ry.max(body_top),
                    right: card_right,
                    bottom: (ry + row_h).min(body_bottom),
                };
                self.hits.push(HitRect { rect: row_rc, id: row_id });
            }

            // Leading rounded-square icon tile
            let tile_x = pad + row_pad;
            let tile_y = ry + (row_h - tile_s) / 2;
            let (tile_bg, tile_fg) = if enabled && item.selected {
                (accent_soft, accent)
            } else {
                (pal.tile_off, pal.tile_off_fg)
            };
            canvas.rrect(tile_x as f32, tile_y as f32, tile_s as f32, tile_s as f32, self.pxf(10.0), tile_bg, 1.0, None);
            let glyph = match form {
                FormKind::Headphone => "\u{E7F6}",
                FormKind::Monitor => "\u{E7F4}",
                FormKind::Microphone => "\u{E720}",
                FormKind::Speaker => "\u{E7F5}",
            };
            canvas.text(
                glyph,
                self.fonts.icon_lg,
                tile_fg,
                RECT { left: tile_x, top: tile_y, right: tile_x + tile_s, bottom: tile_y + tile_s },
                DT_CENTER | DT_VCENTER | DT_SINGLELINE,
            );

            // Trailing capsule switch
            let sw_x = (right0 - sw_w as i32) as f32;
            let sw_y = ry as f32 + (row_h as f32 - sw_h) * 0.5;
            canvas.draw_capsule_switch(
                sw_x,
                sw_y,
                sw_w,
                sw_h,
                item.selected,
                row_hovered && self.hover == Some(row_id),
                !enabled,
                &pal,
            );
            let mut cursor_left = sw_x as i32 - self.px(10.0);

            // Pencil (rename / add note) — quiet icon button revealed with hover, accent when a note exists
            let pencil_rc = RECT {
                left: cursor_left - pencil_s,
                top: ry + (row_h - pencil_s) / 2,
                right: cursor_left,
                bottom: ry + (row_h + pencil_s) / 2,
            };
            let has_note = !item.note.trim().is_empty();
            if enabled {
                let hovered_note = self.hover == Some(note_id);
                if hovered_note {
                    canvas.rrect(
                        pencil_rc.left as f32,
                        pencil_rc.top as f32,
                        pencil_s as f32,
                        pencil_s as f32,
                        self.pxf(8.0),
                        pal.pill_hover,
                        1.0,
                        None,
                    );
                    *tip = Some((pencil_rc, if self.zh { "添加或修改备注".to_owned() } else { "Rename / add a note".to_owned() }));
                }
                canvas.text(
                    "\u{E70F}",
                    self.fonts.icon_sm,
                    if hovered_note || has_note { accent } else { pal.subtext },
                    pencil_rc,
                    DT_CENTER | DT_VCENTER | DT_SINGLELINE,
                );
                let clipped = RECT { top: pencil_rc.top.max(body_top), bottom: pencil_rc.bottom.min(body_bottom), ..pencil_rc };
                if clipped.bottom > clipped.top {
                    self.hits.push(HitRect { rect: clipped, id: note_id });
                }
            }
            cursor_left = pencil_rc.left - self.px(4.0);

            // Kind selector chip (outputs only): glyph + label + chevron
            if !is_in && enabled {
                let kind_lbl = match (form, self.zh) {
                    (FormKind::Headphone, true) => "耳机",
                    (FormKind::Monitor, true) => "显示器",
                    (FormKind::Speaker, true) | (FormKind::Microphone, true) => "音响",
                    (FormKind::Headphone, false) => "Headphone",
                    (FormKind::Monitor, false) => "Monitor",
                    (FormKind::Speaker, false) | (FormKind::Microphone, false) => "Speaker",
                };
                let icon_w = canvas.measure_text_w(glyph, self.fonts.icon_xs);
                let lbl_w = canvas.measure_text_w(kind_lbl, self.fonts.chip);
                let chev_w = canvas.measure_text_w("\u{E70D}", self.fonts.icon_xs).max(self.px(8.0));
                let gap = self.px(4.0);
                let inner = icon_w + gap + lbl_w + self.px(3.0) + chev_w;
                let kind_w = inner + self.px(16.0);
                let kind_rc = RECT {
                    left: cursor_left - kind_w,
                    top: ry + (row_h - kind_h) / 2,
                    right: cursor_left,
                    bottom: ry + (row_h + kind_h) / 2,
                };
                let hovered_kind = self.hover == Some(kind_id);
                canvas.rrect(
                    kind_rc.left as f32,
                    kind_rc.top as f32,
                    kind_w as f32,
                    kind_h as f32,
                    self.pxf(8.0),
                    if hovered_kind { pal.pill_hover } else { pal.pill_bg },
                    1.0,
                    None,
                );
                if hovered_kind {
                    *tip = Some((
                        kind_rc,
                        if self.zh {
                            "点击切换分类：音响 / 耳机 / 显示器".to_owned()
                        } else {
                            "Click to change type: Speaker / Headphone / Monitor".to_owned()
                        },
                    ));
                }
                let content_x = kind_rc.left + self.px(8.0);
                canvas.text(
                    glyph,
                    self.fonts.icon_xs,
                    if hovered_kind { accent } else { pal.subtext },
                    RECT { left: content_x, top: kind_rc.top, right: content_x + icon_w + self.px(2.0), bottom: kind_rc.bottom },
                    DT_CENTER | DT_VCENTER | DT_SINGLELINE,
                );
                canvas.text(
                    kind_lbl,
                    self.fonts.chip,
                    if hovered_kind { pal.text } else { pal.subtext },
                    RECT { left: content_x + icon_w + gap - self.px(1.0), top: kind_rc.top, right: content_x + icon_w + gap + lbl_w + self.px(1.0), bottom: kind_rc.bottom },
                    DT_LEFT | DT_VCENTER | DT_SINGLELINE,
                );
                canvas.text(
                    "\u{E70D}",
                    self.fonts.icon_xs,
                    pal.subtext,
                    RECT { left: kind_rc.right - self.px(7.0) - chev_w, top: kind_rc.top, right: kind_rc.right - self.px(7.0), bottom: kind_rc.bottom },
                    DT_CENTER | DT_VCENTER | DT_SINGLELINE,
                );
                let clipped = RECT { top: kind_rc.top.max(body_top), bottom: kind_rc.bottom.min(body_bottom), ..kind_rc };
                if clipped.bottom > clipped.top {
                    self.hits.push(HitRect { rect: clipped, id: kind_id });
                }
                cursor_left = kind_rc.left - self.px(10.0);
            }

            // Middle column: title + "使用中" badge + subtitle
            let text_right = cursor_left;
            let title_str = item.display_title().to_owned();
            let badge_info: Option<(&str, [u8; 3], [u8; 3])> = if item.is_current {
                let (b_bg, b_fg) = if enabled { (accent_soft, accent) } else { (pal.pill_bg, pal.subtext) };
                Some((if self.zh { "使用中" } else { "In use" }, b_bg, b_fg))
            } else if item.unplugged {
                Some((if self.zh { "未连接" } else { "Offline" }, pal.pill_bg, pal.subtext))
            } else {
                None
            };
            let mut title_right = text_right;
            let mut badge_geom: Option<(i32, i32, i32, i32, &str, [u8; 3], [u8; 3])> = None;
            if let Some((lbl, b_bg, b_fg)) = badge_info {
                let bw = canvas.measure_text_w(lbl, self.fonts.badge) + self.px(12.0);
                let bh = self.px(18.0);
                let avail = (text_right - text_x).max(0);
                let tw = canvas.measure_text_w(&title_str, self.fonts.body_bold).min(avail);
                let bx = text_x + tw + self.px(6.0);
                if bx + bw <= text_right {
                    title_right = bx - self.px(2.0);
                    badge_geom = Some((bx, ry + self.px(13.0), bw, bh, lbl, b_bg, b_fg));
                }
            }
            canvas.text(
                &title_str,
                self.fonts.body_bold,
                if enabled { pal.text } else { pal.subtext },
                RECT { left: text_x, top: ry + self.px(12.0), right: title_right, bottom: ry + self.px(33.0) },
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
            );
            if let Some((bx, by, bw, bh, lbl, b_bg, b_fg)) = badge_geom {
                canvas.rrect(bx as f32, by as f32, bw as f32, bh as f32, self.pxf(9.0), b_bg, 1.0, None);
                canvas.text(
                    lbl,
                    self.fonts.badge,
                    b_fg,
                    RECT { left: bx, top: by, right: bx + bw, bottom: by + bh },
                    DT_CENTER | DT_VCENTER | DT_SINGLELINE,
                );
            }
            let sub_text = if has_note {
                item.sys_name.clone()
            } else if is_in {
                (if self.zh { "麦克风输入" } else { "Microphone input" }).to_owned()
            } else {
                match (form, self.zh) {
                    (FormKind::Headphone, true) => "耳机输出",
                    (FormKind::Monitor, true) => "显示器音频",
                    (FormKind::Microphone, true) => "音频设备",
                    (_, true) => "音响输出",
                    (FormKind::Headphone, false) => "Headphone output",
                    (FormKind::Monitor, false) => "Monitor audio",
                    (FormKind::Microphone, false) => "Audio device",
                    (_, false) => "Speaker output",
                }
                .to_owned()
            };
            canvas.text(
                &sub_text,
                self.fonts.small,
                pal.subtext,
                RECT { left: text_x, top: ry + self.px(33.0), right: text_right, bottom: ry + self.px(51.0) },
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
            );
        }

        card_top + card_h
    }

    fn hit_test(&self, x: i32, y: i32) -> Option<HitId> {
        // Iterate in reverse so pinned header/footer hits win over scrolled body hits.
        self.hits.iter().rev().find(|h| pt_in_rect(h.rect, x, y)).map(|h| h.id)
    }

    fn save_to_disk(&self) {
        // Every setter writes through BatteryHub's `shared` settings file (Addons\soundswap\settings.ini).
        let mut settings = Settings::default();
        settings.set_enabled(Flow::Output, self.enable_output);
        settings.set_enabled(Flow::Input, self.enable_input);

        // "All devices selected" is stored as an empty list (the convention for "cycle every
        // active device"); any narrower selection is stored explicitly.
        let outs: Vec<String> = if self.outputs.iter().all(|d| d.selected) {
            Vec::new()
        } else {
            self.outputs.iter().filter(|d| d.selected).map(|d| d.id.clone()).collect()
        };
        let ins: Vec<String> = if self.inputs.iter().all(|d| d.selected) {
            Vec::new()
        } else {
            self.inputs.iter().filter(|d| d.selected).map(|d| d.id.clone()).collect()
        };
        settings.set_selected(Flow::Output, &outs);
        settings.set_selected(Flow::Input, &ins);

        for d in &self.outputs {
            settings.set_device_note(&d.id, &d.note);
            settings.set_kind_override(&d.id, d.kind_override);
        }
        for d in &self.inputs {
            settings.set_device_note(&d.id, &d.note);
        }
    }

    fn note_edit_rect(&self, is_in: bool, idx: usize) -> Option<RECT> {
        // Locate the pencil hit rect and place the inline editor across the title column.
        let note_hit = self.hits.iter().find(|h| h.id == HitId::RowNote(is_in, idx))?;
        let left = self.px(24.0) + self.px(14.0) + self.px(36.0) + self.px(12.0);
        let right = (note_hit.rect.left - self.px(12.0)).max(left + self.px(160.0));
        let h = self.px(30.0);
        let cy = (note_hit.rect.top + note_hit.rect.bottom) / 2;
        Some(RECT { left, top: cy - h / 2, right, bottom: cy + h / 2 })
    }
}

fn collect_items(flow: Flow, settings: &Settings) -> Vec<DevItem> {
    let devs = audio::enumerate(flow).unwrap_or_default();
    let cur = audio::default_device_id(flow);
    let selected = settings.selected_for(flow);
    // Empty selection in settings.ini means "all active devices participate". Show those
    // switches as ON so the UI never contradicts the actual cycling behavior.
    let all_mode = selected.is_empty();
    let mut items: Vec<DevItem> = devs
        .into_iter()
        .map(|d| {
            let is_current = cur.as_deref() == Some(d.id.as_str());
            let sel = all_mode || selected.contains(&d.id);
            DevItem {
                sys_name: clean_device_name(&d.name),
                note: settings.device_note(&d.id).unwrap_or_default().to_owned(),
                flow,
                detected_form: d.form,
                kind_override: settings.kind_override(&d.id),
                selected: sel,
                is_current,
                unplugged: false,
                id: d.id,
            }
        })
        .collect();

    for id in selected {
        if !items.iter().any(|x| x.id == id) {
            let name = audio::lookup_name_by_id(&id).unwrap_or_else(|| id.clone());
            items.push(DevItem {
                sys_name: clean_device_name(&name),
                note: settings.device_note(&id).unwrap_or_default().to_owned(),
                flow,
                detected_form: if flow == Flow::Input { FormKind::Microphone } else { FormKind::Speaker },
                kind_override: settings.kind_override(&id),
                selected: true,
                is_current: false,
                unplugged: true,
                id,
            });
        }
    }
    items
}

/// Opens the Apple-style audio device manager on a dedicated UI thread.
pub fn open(zh: bool, filter: FilterTab, on_closed: Option<Sender<()>>) {
    if OPEN.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire).is_err() {
        let raw = WINDOW.load(Ordering::Acquire);
        if raw != 0 {
            let hwnd = HWND(raw as *mut _);
            unsafe {
                if IsWindow(Some(hwnd)).as_bool() {
                    let _ = PostMessageW(Some(hwnd), WM_SET_FILTER, WPARAM(filter as usize), LPARAM(0));
                    let _ = ShowWindow(hwnd, SW_SHOW);
                    let _ = BringWindowToTop(hwnd);
                    let _ = SetForegroundWindow(hwnd);
                }
            }
        }
        return;
    }
    std::thread::spawn(move || {
        run_window(zh, filter);
        // OPEN falls first, then the page switch is told to return to OFF: a click that arrives
        // right after closing can open a fresh window instead of hitting a half-closed one.
        OPEN.store(false, Ordering::Release);
        if let Some(tx) = on_closed {
            let _ = tx.send(());
        }
    });
}

/// Whether a manager window is open (or being created).
pub fn is_open() -> bool {
    OPEN.load(Ordering::Acquire)
}

/// Closes the manager window if it is open (its close callback fires as usual).
pub fn close_manager() {
    let raw = WINDOW.load(Ordering::Acquire);
    if raw != 0 {
        let hwnd = HWND(raw as *mut _);
        unsafe {
            if IsWindow(Some(hwnd)).as_bool() {
                let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
            }
        }
    }
}

/// Preferred client height (logical px) that fits every visible row without scrolling.
fn preferred_height_logical(filter: FilterTab, n_out: usize, n_in: usize) -> f32 {
    let show_out = matches!(filter, FilterTab::All | FilterTab::Output);
    let show_in = matches!(filter, FilterTab::All | FilterTab::Input);
    let mut h = 76.0 + 60.0 + 16.0;
    if show_out {
        h += 38.0 + (n_out.max(1) as f32) * 64.0;
        if show_in {
            h += 18.0;
        }
    }
    if show_in {
        h += 38.0 + (n_in.max(1) as f32) * 64.0;
    }
    h.clamp(260.0, 760.0)
}

/// Keeps the window top-left fixed while shrinking/growing the height to fit the active filter tab.
unsafe fn refit_window_height(hwnd: HWND, p: &mut Panel) {
    unsafe {
        let dpi = GetDpiForWindow(hwnd).max(96);
        let scale = dpi as f32 / 96.0;
        let new_h = (preferred_height_logical(p.filter, p.outputs.len(), p.inputs.len()) * scale).round() as i32;
        if new_h == p.h {
            return;
        }
        p.h = new_h;
        let mut rc = RECT { left: 0, top: 0, right: p.w, bottom: new_h };
        let _ = AdjustWindowRectExForDpi(&mut rc, STYLE, false, WINDOW_EX_STYLE(WS_EX_TOPMOST.0), dpi);
        let mut wr = RECT::default();
        let _ = GetWindowRect(hwnd, &mut wr);
        let _ = SetWindowPos(
            hwnd,
            None,
            wr.left,
            wr.top,
            rc.right - rc.left,
            rc.bottom - rc.top,
            SWP_NOZORDER | SWP_NOACTIVATE,
        );
    }
}

fn run_window(zh: bool, filter: FilterTab) {
    let com = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok();
    let settings = Settings::default();
    let outputs = collect_items(Flow::Output, &settings);
    let inputs = collect_items(Flow::Input, &settings);

    unsafe {
        let hinst = GetModuleHandleW(None).unwrap_or_default();
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wnd_proc),
            hInstance: hinst.into(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: CLASS,
            ..Default::default()
        };
        let _ = RegisterClassExW(&wc);

        let title = if zh { "音频设备管理 · SoundSwap" } else { "Audio Devices · SoundSwap" };
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(WS_EX_TOPMOST.0),
            CLASS,
            &HSTRING::from(title),
            STYLE,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            620,
            560,
            None,
            None,
            Some(hinst.into()),
            None,
        )
        .unwrap_or_default();

        if hwnd.0.is_null() {
            if com {
                CoUninitialize();
            }
            return;
        }
        WINDOW.store(hwnd.0 as isize, Ordering::Release);

        let dpi = GetDpiForWindow(hwnd).max(96);
        let scale = dpi as f32 / 96.0;
        let dark = is_dark_mode();
        let dark_val = dark as i32;
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, (&dark_val as *const i32).cast(), 4);
        let corner_round: u32 = 2; // DWMWCP_ROUND on Windows 11
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, (&corner_round as *const u32).cast(), 4);

        // Adaptive height: fits all rows for the active filter, capped at 720 logical px
        let logical_h = preferred_height_logical(filter, outputs.len(), inputs.len());
        let w_client = (620.0 * scale).round() as i32;
        let h_client = (logical_h * scale).round() as i32;

        let mut rc = RECT { left: 0, top: 0, right: w_client, bottom: h_client };
        let _ = AdjustWindowRectExForDpi(&mut rc, STYLE, false, WINDOW_EX_STYLE(WS_EX_TOPMOST.0), dpi);
        let win_w = rc.right - rc.left;
        let win_h = rc.bottom - rc.top;
        let sw = GetSystemMetrics(SM_CXSCREEN);
        let sh = GetSystemMetrics(SM_CYSCREEN);
        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), (sw - win_w) / 2, (sh - win_h) / 2, win_w, win_h, SWP_NOACTIVATE);

        let pal = Palette::for_theme(dark);
        let edit_bg = COLORREF((pal.card[0] as u32) | ((pal.card[1] as u32) << 8) | ((pal.card[2] as u32) << 16));
        let edit_brush = CreateSolidBrush(edit_bg);

        let mut panel = Box::new(Panel {
            zh,
            scale,
            w: w_client,
            h: h_client,
            pal,
            fonts: Fonts::create(scale),
            filter,
            enable_output: settings.enable_output(),
            enable_input: settings.enable_input(),
            outputs,
            inputs,
            scroll_y: 0,
            max_scroll: 0,
            hover: None,
            hits: Vec::new(),
            edit_hwnd: None,
            edit_target: None,
            edit_brush,
            canvas: None,
        });
        panel.render();

        let ptr = Box::into_raw(panel);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, ptr as isize);

        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = BringWindowToTop(hwnd);
        take_foreground(hwnd);
        let _ = SetFocus(Some(hwnd));

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            // Handle Enter / Esc cleanly even when inline EDIT box has focus.
            if msg.message == WM_KEYDOWN {
                let vk = msg.wParam.0 as u32;
                let has_edit = get_panel(hwnd).is_some_and(|p| p.edit_hwnd.is_some());
                if vk == 0x0D {
                    // VK_RETURN
                    if has_edit {
                        commit_inline_edit(hwnd, true);
                        continue;
                    } else {
                        let _ = DestroyWindow(hwnd);
                        continue;
                    }
                } else if vk == 0x1B {
                    // VK_ESCAPE
                    if has_edit {
                        commit_inline_edit(hwnd, false);
                        continue;
                    } else {
                        let _ = DestroyWindow(hwnd);
                        continue;
                    }
                }
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        WINDOW.store(0, Ordering::Release);
        let raw = SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        if raw != 0 {
            let mut boxed = Box::from_raw(raw as *mut Panel);
            boxed.fonts.destroy();
            let _ = DeleteObject(HGDIOBJ(boxed.edit_brush.0));
            boxed.canvas = None;
        }
    }

    if com {
        unsafe { CoUninitialize() };
    }
}

unsafe fn get_panel<'a>(hwnd: HWND) -> Option<&'a mut Panel> {
    let raw = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) };
    if raw == 0 {
        None
    } else {
        Some(unsafe { &mut *(raw as *mut Panel) })
    }
}

unsafe fn commit_inline_edit(hwnd: HWND, save: bool) {
    let edit_info = unsafe {
        let Some(p) = get_panel(hwnd) else { return };
        let Some(edit) = p.edit_hwnd.take() else { return };
        let target = p.edit_target.take();
        (edit, target)
    };
    let (edit, target) = edit_info;
    if save && let Some((is_in, idx)) = target {
        let len = unsafe { GetWindowTextLengthW(edit) };
        let text = if len > 0 {
            let mut buf = vec![0u16; (len as usize) + 2];
            let got = unsafe { GetWindowTextW(edit, &mut buf) };
            String::from_utf16_lossy(&buf[..(got.max(0) as usize)])
        } else {
            String::new()
        };
        if let Some(p) = unsafe { get_panel(hwnd) } {
            let list = if is_in { &mut p.inputs } else { &mut p.outputs };
            if let Some(item) = list.get_mut(idx) {
                item.note = text.trim().to_owned();
            }
            p.save_to_disk();
        }
    }
    unsafe {
        let _ = DestroyWindow(edit);
        if let Some(p) = get_panel(hwnd) {
            p.render();
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
    }
}

unsafe fn open_inline_edit(hwnd: HWND, is_in: bool, idx: usize) {
    unsafe {
        commit_inline_edit(hwnd, true);
        let (rc, initial, font) = {
            let Some(p) = get_panel(hwnd) else { return };
            let Some(rc) = p.note_edit_rect(is_in, idx) else { return };
            let list = if is_in { &p.inputs } else { &p.outputs };
            let Some(item) = list.get(idx) else { return };
            (rc, item.note.clone(), p.fonts.body)
        };
        let edit = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("EDIT"),
            &HSTRING::from(initial),
            WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0 | WS_BORDER.0 | ES_AUTOHSCROLL_STYLE),
            rc.left,
            rc.top,
            rc.right - rc.left,
            rc.bottom - rc.top,
            Some(hwnd),
            Some(HMENU(ID_INLINE_EDIT as *mut _)),
            None,
            None,
        )
        .unwrap_or_default();
        if edit.0.is_null() {
            return;
        }
        SendMessageW(edit, WM_SETFONT, Some(WPARAM(font.0 as usize)), Some(LPARAM(1)));
        // Place caret at end of text
        SendMessageW(edit, 0x00B1 /* EM_SETSEL */, Some(WPARAM(0)), Some(LPARAM(-1)));
        if let Some(p) = get_panel(hwnd) {
            p.edit_hwnd = Some(edit);
            p.edit_target = Some((is_in, idx));
        }
        let _ = SetFocus(Some(edit));
    }
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_SET_FILTER => {
                if let Some(p) = get_panel(hwnd) {
                    p.filter = match wparam.0 {
                        1 => FilterTab::Output,
                        2 => FilterTab::Input,
                        _ => FilterTab::All,
                    };
                    p.scroll_y = 0;
                    refit_window_height(hwnd, p);
                    p.render();
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
                LRESULT(0)
            }
            WM_ERASEBKGND => LRESULT(1),
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let dc = BeginPaint(hwnd, &mut ps);
                if let Some(p) = get_panel(hwnd)
                    && let Some(canvas) = &p.canvas
                {
                    canvas.blit_to(dc);
                }
                let _ = EndPaint(hwnd, &ps);
                LRESULT(0)
            }
            WM_MOUSEMOVE => {
                let x = (lparam.0 & 0xFFFF) as i16 as i32;
                let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
                if let Some(p) = get_panel(hwnd) {
                    let hit = p.hit_test(x, y);
                    if hit != p.hover {
                        p.hover = hit;
                        p.render();
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                    let cursor = if hit.is_some() { IDC_HAND } else { IDC_ARROW };
                    SetCursor(Some(LoadCursorW(None, cursor).unwrap_or_default()));
                }
                LRESULT(0)
            }
            WM_MOUSEWHEEL => {
                commit_inline_edit(hwnd, true);
                let delta = ((wparam.0 >> 16) & 0xFFFF) as i16 as i32;
                if let Some(p) = get_panel(hwnd)
                    && p.max_scroll > 0
                {
                    let step = p.px(42.0);
                    p.scroll_y = (p.scroll_y - (delta / 120) * step).clamp(0, p.max_scroll);
                    p.render();
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
                LRESULT(0)
            }
            WM_LBUTTONUP => {
                let x = (lparam.0 & 0xFFFF) as i16 as i32;
                let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
                let had_edit = get_panel(hwnd).is_some_and(|p| p.edit_hwnd.is_some());
                if had_edit {
                    commit_inline_edit(hwnd, true);
                }
                let hit = get_panel(hwnd).and_then(|p| p.hit_test(x, y));
                let mut should_close = false;
                let mut open_note: Option<(bool, usize)> = None;
                if let Some(id) = hit
                    && let Some(p) = get_panel(hwnd)
                {
                    match id {
                        HitId::Tab(t) => {
                            p.filter = t;
                            p.scroll_y = 0;
                            refit_window_height(hwnd, p);
                        }
                        HitId::MasterOutput => {
                            p.enable_output = !p.enable_output;
                            p.save_to_disk();
                        }
                        HitId::MasterInput => {
                            p.enable_input = !p.enable_input;
                            p.save_to_disk();
                        }
                        HitId::RowToggle(is_in, idx) => {
                            let enabled = if is_in { p.enable_input } else { p.enable_output };
                            if enabled {
                                let list = if is_in { &mut p.inputs } else { &mut p.outputs };
                                let active_on = list.iter().filter(|d| d.selected && !d.unplugged).count();
                                if let Some(item) = list.get_mut(idx)
                                    && (!item.selected || active_on > 1)
                                {
                                    // Keep at least one device switched on: an empty selection
                                    // would silently mean "all devices", which contradicts the UI.
                                    item.selected = !item.selected;
                                }
                                p.save_to_disk();
                            }
                        }
                        HitId::RowKind(idx) => {
                            if p.enable_output {
                                if let Some(item) = p.outputs.get_mut(idx) {
                                    item.cycle_kind();
                                }
                                p.save_to_disk();
                            }
                        }
                        HitId::RowNote(is_in, idx) => {
                            let enabled = if is_in { p.enable_input } else { p.enable_output };
                            if enabled {
                                open_note = Some((is_in, idx));
                            }
                        }
                        HitId::ResetAll => {
                            // "全部参与" = all active devices on (empty selection list in settings.ini)
                            for d in &mut p.outputs {
                                d.selected = true;
                            }
                            for d in &mut p.inputs {
                                d.selected = true;
                            }
                            p.save_to_disk();
                        }
                        HitId::Done => should_close = true,
                    }
                    if !should_close {
                        p.render();
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                }
                if let Some((is_in, idx)) = open_note {
                    open_inline_edit(hwnd, is_in, idx);
                }
                if should_close {
                    let _ = DestroyWindow(hwnd);
                }
                LRESULT(0)
            }
            WM_COMMAND => {
                let id = wparam.0 & 0xFFFF;
                let notify = (wparam.0 >> 16) & 0xFFFF;
                // EN_KILLFOCUS = 0x0200
                if id == ID_INLINE_EDIT && notify == 0x0200 {
                    commit_inline_edit(hwnd, true);
                }
                LRESULT(0)
            }
            WM_CTLCOLOREDIT => {
                let dc = HDC(wparam.0 as *mut _);
                if let Some(p) = get_panel(hwnd) {
                    let pal = p.pal;
                    SetTextColor(dc, COLORREF((pal.text[0] as u32) | ((pal.text[1] as u32) << 8) | ((pal.text[2] as u32) << 16)));
                    SetBkColor(dc, COLORREF((pal.card[0] as u32) | ((pal.card[1] as u32) << 8) | ((pal.card[2] as u32) << 16)));
                    return LRESULT(p.edit_brush.0 as isize);
                }
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            WM_SETCURSOR => {
                if (lparam.0 & 0xFFFF) as u32 == HTCLIENT {
                    let mut pt = POINT::default();
                    if GetCursorPos(&mut pt).is_ok() && ScreenToClient(hwnd, &mut pt).as_bool() {
                        if let Some(p) = get_panel(hwnd) {
                            let cursor = if p.hit_test(pt.x, pt.y).is_some() { IDC_HAND } else { IDC_ARROW };
                            SetCursor(Some(LoadCursorW(None, cursor).unwrap_or_default()));
                            return LRESULT(1);
                        }
                    }
                }
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            WM_CLOSE => {
                let _ = DestroyWindow(hwnd);
                LRESULT(0)
            }
            WM_DESTROY => {
                PostQuitMessage(0);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
}
