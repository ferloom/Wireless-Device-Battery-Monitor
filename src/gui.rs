//! Small drawing toolkit for BatteryHub's own windows (dashboard, rename dialog, setup): a Windows
//! 11 colour palette, a back buffer with anti-aliased shapes and GDI text, a font cache, hit
//! areas and easing. Windows paint from a back buffer only when something changed, and animate
//! with a timer only while an animation runs.
use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::c_void;
use std::rc::Rc;
use std::time::Instant;

use windows::Win32::Foundation::{COLORREF, HWND, RECT, SIZE};
use windows::Win32::Graphics::Dwm::{DWMWINDOWATTRIBUTE, DwmExtendFrameIntoClientArea, DwmSetWindowAttribute};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::Controls::MARGINS;
use windows::core::HSTRING;

use crate::ui::{rgb, split};

// ---- colours -----------------------------------------------------------------------------------

/// Windows 11 colours (dark or light, following the apps setting).
#[derive(Clone, Copy, Debug)]
pub struct Theme {
    pub dark: bool,
    /// Window background (Mica-like solid).
    pub bg: COLORREF,
    /// Card background and its 1 px stroke.
    pub card: COLORREF,
    pub card_hover: COLORREF,
    pub stroke: COLORREF,
    pub text: COLORREF,
    pub dim: COLORREF,
    pub faint: COLORREF,
    pub accent: COLORREF,
    /// Text on an accent-coloured button.
    pub on_accent: COLORREF,
    pub green: COLORREF,
    pub red: COLORREF,
    pub orange: COLORREF,
    pub blue: COLORREF,
    pub track: COLORREF,
    pub button: COLORREF,
    pub button_hover: COLORREF,
}

impl Theme {
    pub fn current() -> Self {
        if crate::ui::apps_are_light() { Self::light() } else { Self::dark() }
    }

    pub fn dark() -> Self {
        Theme {
            dark: true,
            bg: rgb(32, 32, 32),
            card: rgb(43, 43, 43),
            card_hover: rgb(50, 50, 50),
            stroke: rgb(58, 58, 58),
            text: rgb(255, 255, 255),
            dim: rgb(200, 200, 200),
            faint: rgb(140, 140, 140),
            accent: rgb(76, 194, 255),
            on_accent: rgb(0, 0, 0),
            green: rgb(108, 203, 95),
            red: rgb(255, 99, 99),
            orange: rgb(252, 185, 0),
            blue: rgb(96, 205, 255),
            track: rgb(70, 70, 70),
            button: rgb(55, 55, 55),
            button_hover: rgb(62, 62, 62),
        }
    }

    pub fn light() -> Self {
        Theme {
            dark: false,
            bg: rgb(243, 243, 243),
            card: rgb(251, 251, 251),
            card_hover: rgb(246, 246, 246),
            stroke: rgb(229, 229, 229),
            text: rgb(26, 26, 26),
            dim: rgb(96, 96, 96),
            faint: rgb(140, 140, 140),
            accent: rgb(0, 95, 184),
            on_accent: rgb(255, 255, 255),
            green: rgb(15, 123, 15),
            red: rgb(196, 43, 28),
            orange: rgb(157, 93, 0),
            blue: rgb(0, 95, 184),
            track: rgb(214, 214, 214),
            button: rgb(253, 253, 253),
            button_hover: rgb(246, 246, 246),
        }
    }
}

/// `a` mixed towards `b` by `t` (0..1).
pub fn mix(a: COLORREF, b: COLORREF, t: f32) -> COLORREF {
    let (ar, ag, ab) = split(a);
    let (br, bg, bb) = split(b);
    let m = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t.clamp(0.0, 1.0)).round() as u8;
    rgb(m(ar, br), m(ag, bg), m(ab, bb))
}

// ---- easing ------------------------------------------------------------------------------------

pub fn ease_out(t: f32) -> f32 {
    1.0 - (1.0 - t.clamp(0.0, 1.0)).powi(3)
}

pub fn ease_in_out(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    if t < 0.5 { 4.0 * t * t * t } else { 1.0 - (-2.0 * t + 2.0).powi(3) / 2.0 }
}

/// A value moving from `from` to `to` over `ms` milliseconds.
#[derive(Clone, Copy, Debug)]
pub struct Tween {
    pub from: f32,
    pub to: f32,
    pub start: Instant,
    pub ms: f32,
}

impl Tween {
    pub fn new(v: f32) -> Self {
        Tween { from: v, to: v, start: Instant::now(), ms: 1.0 }
    }
    /// Starts moving from where it is now.
    pub fn go(&mut self, to: f32, ms: f32) {
        if (to - self.to).abs() < f32::EPSILON {
            return;
        }
        self.from = self.value();
        self.to = to;
        self.start = Instant::now();
        self.ms = ms.max(1.0);
    }
    pub fn progress(&self) -> f32 {
        (self.start.elapsed().as_secs_f32() * 1000.0 / self.ms).min(1.0)
    }
    pub fn value(&self) -> f32 {
        self.from + (self.to - self.from) * ease_out(self.progress())
    }
    pub fn running(&self) -> bool {
        self.progress() < 1.0
    }
}

// ---- fonts -------------------------------------------------------------------------------------

/// The body font face (Segoe UI Variable on Windows 11, else Segoe UI).
pub fn text_face(display: bool) -> &'static str {
    static HAS_VARIABLE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let has = *HAS_VARIABLE.get_or_init(|| face_exists("Segoe UI Variable Text"));
    match (has, display) {
        (true, true) => "Segoe UI Variable Display",
        (true, false) => "Segoe UI Variable Text",
        _ => "Segoe UI",
    }
}

fn face_exists(face: &str) -> bool {
    unsafe {
        let f = crate::ui::font(12, 400, face);
        let dc = CreateCompatibleDC(None);
        let old = SelectObject(dc, HGDIOBJ(f.0));
        let mut got = [0u16; 64];
        GetTextFaceW(dc, Some(&mut got));
        SelectObject(dc, old);
        let _ = DeleteDC(dc);
        let _ = DeleteObject(HGDIOBJ(f.0));
        crate::util::from_wide(&got).eq_ignore_ascii_case(face)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Face {
    Text,
    Display,
    Icons,
}

/// Fonts by (size in px, weight, face), created once per window and DPI.
#[derive(Default)]
pub struct Fonts {
    list: Vec<((i32, i32, Face), HFONT)>,
}

impl Fonts {
    pub fn get(&mut self, px: i32, weight: i32, face: Face) -> HFONT {
        if let Some((_, f)) = self.list.iter().find(|(k, _)| *k == (px, weight, face)) {
            return *f;
        }
        let name = match face {
            Face::Text => text_face(false),
            Face::Display => text_face(true),
            Face::Icons => crate::ui::icon_font_face(),
        };
        let f = unsafe {
            CreateFontW(
                -px,
                0,
                0,
                0,
                weight,
                0,
                0,
                0,
                DEFAULT_CHARSET,
                OUT_DEFAULT_PRECIS,
                CLIP_DEFAULT_PRECIS,
                if face == Face::Icons { ANTIALIASED_QUALITY } else { CLEARTYPE_QUALITY },
                0,
                &HSTRING::from(name),
            )
        };
        self.list.push(((px, weight, face), f));
        f
    }

    /// Frees every font (after a DPI change, or on close).
    pub fn clear(&mut self) {
        clear_text_cache();
        for (_, f) in self.list.drain(..) {
            unsafe {
                let _ = DeleteObject(HGDIOBJ(f.0));
            }
        }
    }
}

impl Drop for Fonts {
    fn drop(&mut self) {
        self.clear();
    }
}

// ---- back buffer -------------------------------------------------------------------------------

struct TextScratch {
    dc: HDC,
    bmp: HBITMAP,
    old: HGDIOBJ,
    bits: *mut u32,
    w: i32,
    h: i32,
}

impl TextScratch {
    fn new(w: i32, h: i32) -> Option<Self> {
        let (w, h) = (w.max(64), h.max(32));
        let pixel_len = (w as usize).checked_mul(h as usize)?;
        let byte_len = pixel_len.checked_mul(size_of::<u32>())?;
        let image_size = u32::try_from(byte_len).ok()?;
        unsafe {
            let dc = CreateCompatibleDC(None);
            if dc.is_invalid() {
                return None;
            }
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w,
                    biHeight: -h,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    biSizeImage: image_size,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits: *mut c_void = std::ptr::null_mut();
            let Ok(bmp) = CreateDIBSection(Some(dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) else {
                let _ = DeleteDC(dc);
                return None;
            };
            if bits.is_null() {
                let _ = DeleteObject(HGDIOBJ(bmp.0));
                let _ = DeleteDC(dc);
                return None;
            }
            let old = SelectObject(dc, HGDIOBJ(bmp.0));
            if old.is_invalid() {
                let _ = DeleteObject(HGDIOBJ(bmp.0));
                let _ = DeleteDC(dc);
                return None;
            }
            SetBkMode(dc, TRANSPARENT);
            SetTextColor(dc, rgb(255, 255, 255));
            Some(Self { dc, bmp, old, bits: bits.cast::<u32>(), w, h })
        }
    }
}

impl Drop for TextScratch {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.old);
            let _ = DeleteObject(HGDIOBJ(self.bmp.0));
            let _ = DeleteDC(self.dc);
        }
    }
}

struct TextMask {
    w: i32,
    h: i32,
    a: Vec<u8>,
}

#[derive(Default)]
struct TextCache {
    scratch: Option<TextScratch>,
    masks: HashMap<(isize, bool), HashMap<String, Rc<TextMask>>>,
    total_masks: usize,
}

thread_local! {
    static TEXT_CACHE: RefCell<TextCache> = RefCell::new(TextCache::default());
}

fn clear_text_cache() {
    TEXT_CACHE.with(|c| {
        let mut cache = c.borrow_mut();
        cache.masks.clear();
        cache.total_masks = 0;
    });
}

fn is_dark_color(c: COLORREF) -> bool {
    let (r, g, b) = split(c);
    (u32::from(r) * 77 + u32::from(g) * 150 + u32::from(b) * 29) < 128 * 256
}

fn rasterize_text(font: HFONT, text: &str, dark_ink: bool) -> Option<Rc<TextMask>> {
    let fkey = (font.0 as isize, dark_ink);
    TEXT_CACHE.with(|cell| {
        let mut cache = cell.borrow_mut();
        if let Some(m) = cache.masks.get(&fkey).and_then(|by_text| by_text.get(text)) {
            return Some(Rc::clone(m));
        }
        if cache.total_masks >= 1024 {
            cache.masks.clear();
            cache.total_masks = 0;
        }
        if cache.scratch.is_none() {
            cache.scratch = TextScratch::new(512, 64);
        }
        let wide: Vec<u16> = text.encode_utf16().collect();
        let mut sz = SIZE::default();
        unsafe {
            let sc = cache.scratch.as_ref()?;
            let old = SelectObject(sc.dc, HGDIOBJ(font.0));
            let _ = GetTextExtentPoint32W(sc.dc, &wide, &mut sz);
            SelectObject(sc.dc, old);
        }
        let rw = (sz.cx + 2).max(1);
        let th = (sz.cy + 2).max(1);
        if cache.scratch.as_ref().is_none_or(|s| s.w < rw || s.h < th) {
            let nw = (cache.scratch.as_ref().map_or(rw, |s| s.w.max(rw)).max(64) as u32).next_power_of_two().min(4096) as i32;
            let nh = (cache.scratch.as_ref().map_or(th, |s| s.h.max(th)).max(32) as u32).next_power_of_two().min(512) as i32;
            cache.scratch = TextScratch::new(nw.max(rw), nh.max(th));
        }
        let sc = cache.scratch.as_mut()?;
        let s_stride = sc.w as usize;
        let mut mask = vec![0u8; (rw * th) as usize];
        let bg_fill = if dark_ink { 0x00FF_FFFF } else { 0 };
        let fg_col = if dark_ink { rgb(0, 0, 0) } else { rgb(255, 255, 255) };
        unsafe {
            for sy in 0..th as usize {
                std::slice::from_raw_parts_mut(sc.bits.add(sy * s_stride), rw as usize).fill(bg_fill);
            }
            let mut wbuf = wide;
            let mut local = RECT { left: 0, top: 0, right: rw, bottom: th };
            let old = SelectObject(sc.dc, HGDIOBJ(font.0));
            SetTextColor(sc.dc, fg_col);
            DrawTextW(sc.dc, &mut wbuf, &mut local, DT_LEFT | DT_SINGLELINE | DT_NOPREFIX);
            SelectObject(sc.dc, old);
            let _ = GdiFlush();
            for sy in 0..th as usize {
                let s_row = std::slice::from_raw_parts(sc.bits.add(sy * s_stride), rw as usize);
                let d_row = &mut mask[sy * rw as usize..(sy + 1) * rw as usize];
                for sx in 0..rw as usize {
                    let p = s_row[sx] & 0x00FF_FFFF;
                    if p != bg_fill {
                        let r = (p >> 16) & 0xFF;
                        let g = (p >> 8) & 0xFF;
                        let b = p & 0xFF;
                        let avg = (r + g + b + 1) / 3;
                        d_row[sx] = if dark_ink { 255 - avg } else { avg } as u8;
                    }
                }
            }
        }
        let rc = Rc::new(TextMask { w: rw, h: th, a: mask });
        cache.masks.entry(fkey).or_default().insert(text.to_string(), Rc::clone(&rc));
        cache.total_masks += 1;
        Some(rc)
    })
}

/// A 32-bit bitmap selected into a memory DC: shapes are written straight into its pixels, text
/// is drawn with GDI. Opaque (the window shows it with BitBlt), or premultiplied ARGB in alpha mode.
///
/// ```compile_fail,E0616
/// use batteryhub::gui::Buffer;
/// let mut buffer = Buffer::new(2, 2).unwrap();
/// buffer.w = 3;
/// ```
pub struct Buffer {
    pub(crate) dc: HDC,
    bmp: HBITMAP,
    old: HGDIOBJ,
    bits: *mut u32,
    pixel_len: usize,
    w: i32,
    h: i32,
    cap_w: i32,
    cap_h: i32,
    alpha_mode: bool,
    gdi_dirty: bool,
    clip: Option<RECT>,
}

impl Buffer {
    pub fn new(w: i32, h: i32) -> Option<Self> {
        let (w, h) = (w.max(1), h.max(1));
        Self::new_with_capacity(w, h, w, h)
    }

    fn new_with_capacity(w: i32, h: i32, cap_w: i32, cap_h: i32) -> Option<Self> {
        let (w, h) = (w.max(1), h.max(1));
        let (cap_w, cap_h) = (cap_w.max(w), cap_h.max(h));
        let pixel_len = (cap_w as usize).checked_mul(cap_h as usize)?;
        let byte_len = pixel_len.checked_mul(size_of::<u32>())?;
        if byte_len > isize::MAX as usize {
            return None;
        }
        let image_size = u32::try_from(byte_len).ok()?;
        unsafe {
            let dc = CreateCompatibleDC(None);
            if dc.is_invalid() {
                return None;
            }
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: cap_w,
                    biHeight: -cap_h,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    biSizeImage: image_size,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits: *mut c_void = std::ptr::null_mut();
            let Ok(bmp) = CreateDIBSection(Some(dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) else {
                let _ = DeleteDC(dc);
                return None;
            };
            if bits.is_null() {
                let _ = DeleteObject(HGDIOBJ(bmp.0));
                let _ = DeleteDC(dc);
                return None;
            }
            let old = SelectObject(dc, HGDIOBJ(bmp.0));
            if old.is_invalid() {
                let _ = DeleteObject(HGDIOBJ(bmp.0));
                let _ = DeleteDC(dc);
                return None;
            }
            SetBkMode(dc, TRANSPARENT);
            let bits = bits.cast::<u32>();
            bits.write_bytes(0, pixel_len);
            Some(Buffer { dc, bmp, old, bits, pixel_len, w, h, cap_w, cap_h, alpha_mode: false, gdi_dirty: false, clip: None })
        }
    }

    /// Reuses an existing DIB buffer across resizes by allocating capacity in 256 px chunks,
    /// eliminating per-pixel `CreateDIBSection` allocations during live window resizing.
    pub fn resize_or_new(slot: &mut Option<Buffer>, w: i32, h: i32) -> Option<&mut Buffer> {
        let (w, h) = (w.max(1), h.max(1));
        let reuse = slot.as_ref().is_some_and(|b| w <= b.cap_w && h <= b.cap_h && b.cap_w <= w * 2 + 512 && b.cap_h <= h * 2 + 512);
        if !reuse {
            let alpha_mode = slot.as_ref().is_some_and(|b| b.alpha_mode);
            let cap_w = ((w + 255) & !255).max(256);
            let cap_h = ((h + 255) & !255).max(256);
            let mut nb = Self::new_with_capacity(w, h, cap_w, cap_h)?;
            nb.alpha_mode = alpha_mode;
            *slot = Some(nb);
        }
        let b = slot.as_mut()?;
        b.w = w;
        b.h = h;
        Some(b)
    }

    /// Enables premultiplied ARGB compositing for DWM Mica / translucent windows.
    pub fn set_alpha_mode(&mut self, on: bool) {
        self.alpha_mode = on;
    }

    /// Restricts subsequent pixel & text draws to `clip` (None removes clipping).
    pub fn set_clip(&mut self, clip: Option<RECT>) {
        self.clip = clip;
    }

    /// Clears the visible `(w, h)` area to transparent (`0x0000_0000`) so DWM Mica shows through.
    pub fn clear_transparent(&mut self) {
        let (w, h, stride) = (self.w as usize, self.h as usize, self.cap_w as usize);
        let px = self.px();
        if stride == w {
            px[..w * h].fill(0);
        } else {
            for yy in 0..h {
                px[yy * stride..yy * stride + w].fill(0);
            }
        }
    }

    pub fn size(&self) -> (i32, i32) {
        (self.w, self.h)
    }

    pub fn px(&mut self) -> &mut [u32] {
        unsafe {
            if self.gdi_dirty {
                let _ = GdiFlush();
                self.gdi_dirty = false;
            }
            std::slice::from_raw_parts_mut(self.bits, self.pixel_len)
        }
    }

    /// Draws a user-chosen icon: premultiplied ARGB pixels (`custom_icon::Sprite`), source-over,
    /// with an optional extra fade. The dashboard uses it for the device bar and the header.
    pub fn rgba(&mut self, px: &[u32], w: i32, x: i32, y: i32, alpha: f32) {
        if w <= 0 || alpha <= 0.0 {
            return;
        }
        let (bw, bh, stride) = (self.w, self.h, self.cap_w as usize);
        let a = (alpha.clamp(0.0, 1.0) * 255.0).round() as u32;
        if a == 0 {
            return;
        }
        let h = (px.len() / w as usize) as i32;
        let dst = self.px();
        for yy in 0..h {
            for xx in 0..w {
                let (dx, dy) = (x + xx, y + yy);
                if dx < 0 || dy < 0 || dx >= bw || dy >= bh {
                    continue;
                }
                let s = px[(yy * w + xx) as usize];
                let sa = ((s >> 24) & 0xFF) * a / 255;
                if sa == 0 {
                    continue;
                }
                let d = &mut dst[dy as usize * stride + dx as usize];
                let inv = 255 - sa;
                let ch = |shift: u32| (((s >> shift) & 0xFF) * a / 255 + ((*d >> shift) & 0xFF) * inv / 255).min(255);
                let na = (sa + ((*d >> 24) & 0xFF) * inv / 255).min(255);
                *d = na << 24 | ch(16) << 16 | ch(8) << 8 | ch(0);
            }
        }
    }

    /// Copies all visible pixels of `other` (same size) into this buffer.
    pub fn copy_from(&mut self, other: &mut Buffer) {
        if other.w == self.w && other.h == self.h {
            let (w, h) = (self.w as usize, self.h as usize);
            let (ds, ss) = (self.cap_w as usize, other.cap_w as usize);
            let src = other.px();
            let mut copy = vec![0u32; w * h];
            for yy in 0..h {
                copy[yy * w..(yy + 1) * w].copy_from_slice(&src[yy * ss..yy * ss + w]);
            }
            let dst = self.px();
            for yy in 0..h {
                dst[yy * ds..yy * ds + w].copy_from_slice(&copy[yy * w..(yy + 1) * w]);
            }
        }
    }

    /// Shows the buffer in `hdc` at (0, 0).
    pub fn blit(&self, hdc: HDC) {
        unsafe {
            let _ = BitBlt(hdc, 0, 0, self.w, self.h, Some(self.dc), 0, 0, SRCCOPY);
        }
    }

    // -- shapes (coordinates in px) --

    #[inline(always)]
    fn clip_bounds(&self) -> (i32, i32, i32, i32) {
        match self.clip {
            Some(r) => (r.left.max(0), r.top.max(0), r.right.min(self.w), r.bottom.min(self.h)),
            None => (0, 0, self.w, self.h),
        }
    }

    #[inline(always)]
    fn blend_pixel(d: &mut u32, c: u32, ai: u32, alpha_mode: bool) {
        if ai == 0 {
            return;
        }
        if ai >= 255 {
            *d = 0xFF00_0000 | (c & 0x00FF_FFFF);
            return;
        }
        let inv = 255 - ai;
        let dst = *d;
        let sr = (c >> 16) & 0xFF;
        let sg = (c >> 8) & 0xFF;
        let sb = c & 0xFF;
        let dr = (dst >> 16) & 0xFF;
        let dg = (dst >> 8) & 0xFF;
        let db = dst & 0xFF;
        if alpha_mode {
            let da = (dst >> 24) & 0xFF;
            let oa = (ai + ((da * inv + 127) / 255)).min(255);
            let or = (((sr * ai + 127) / 255) + ((dr * inv + 127) / 255)).min(255);
            let og = (((sg * ai + 127) / 255) + ((dg * inv + 127) / 255)).min(255);
            let ob = (((sb * ai + 127) / 255) + ((db * inv + 127) / 255)).min(255);
            *d = oa << 24 | or << 16 | og << 8 | ob;
        } else {
            let or = (sr * ai + dr * inv + 127) / 255;
            let og = (sg * ai + dg * inv + 127) / 255;
            let ob = (sb * ai + db * inv + 127) / 255;
            *d = 0xFF00_0000 | or << 16 | og << 8 | ob;
        }
    }

    #[inline(always)]
    fn put(&mut self, x: i32, y: i32, c: u32, a: f32) {
        let (cx0, cy0, cx1, cy1) = self.clip_bounds();
        if x < cx0 || y < cy0 || x >= cx1 || y >= cy1 || a <= 0.0 {
            return;
        }
        let i = (y as usize) * (self.cap_w as usize) + (x as usize);
        let d = unsafe { &mut *self.bits.add(i) };
        let ai = (a.min(1.0) * 255.0 + 0.5) as u32;
        Self::blend_pixel(d, c, ai, self.alpha_mode);
    }

    pub fn clear(&mut self, c: COLORREF) {
        let v = pixel(c);
        let (w, h, stride) = (self.w as usize, self.h as usize, self.cap_w as usize);
        let px = self.px();
        if stride == w {
            px[..w * h].fill(v);
        } else {
            for yy in 0..h {
                px[yy * stride..yy * stride + w].fill(v);
            }
        }
    }

    pub fn fill(&mut self, x: i32, y: i32, w: i32, h: i32, c: COLORREF) {
        let v = pixel(c);
        let (cx0, cy0, cx1, cy1) = self.clip_bounds();
        let (x0, x1) = (x.max(cx0), (x + w).min(cx1));
        let (y0, y1) = (y.max(cy0), (y + h).min(cy1));
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        let stride = self.cap_w as usize;
        let px = self.px();
        for yy in y0..y1 {
            px[yy as usize * stride + x0 as usize..yy as usize * stride + x1 as usize].fill(v);
        }
    }

    /// Translucent axis-aligned fill (premultiplied when `alpha_mode` is enabled).
    pub fn fill_alpha(&mut self, x: i32, y: i32, w: i32, h: i32, c: COLORREF, alpha: f32) {
        if alpha <= 0.0 {
            return;
        }
        if alpha >= 1.0 {
            self.fill(x, y, w, h, c);
            return;
        }
        let v = pixel(c);
        let ai = (alpha * 255.0 + 0.5) as u32;
        let (cx0, cy0, cx1, cy1) = self.clip_bounds();
        let (x0, x1) = (x.max(cx0), (x + w).min(cx1));
        let (y0, y1) = (y.max(cy0), (y + h).min(cy1));
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        let stride = self.cap_w as usize;
        let alpha_mode = self.alpha_mode;
        let px = self.px();
        for yy in y0..y1 {
            let row = &mut px[yy as usize * stride + x0 as usize..yy as usize * stride + x1 as usize];
            for d in row {
                Self::blend_pixel(d, v, ai, alpha_mode);
            }
        }
    }

    /// Filled rounded rectangle with anti-aliased corners, at opacity `alpha` (0..1).
    /// Interior horizontal spans use fast slice fills; SDF `sqrt` runs only on the four corner boxes.
    #[allow(clippy::too_many_arguments)]
    pub fn rrect(&mut self, x: f32, y: f32, w: f32, h: f32, r: f32, c: COLORREF, alpha: f32) {
        if w <= 0.0 || h <= 0.0 || alpha <= 0.0 {
            return;
        }
        let v = pixel(c);
        let r = r.min(w / 2.0).min(h / 2.0).max(0.0);
        let (cx0, cy0, cx1, cy1) = self.clip_bounds();
        let x0 = (x.floor() as i32).max(cx0);
        let x1 = ((x + w).ceil() as i32).min(cx1);
        let y0 = (y.floor() as i32).max(cy0);
        let y1 = ((y + h).ceil() as i32).min(cy1);
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        let _ = self.px();
        let stride = self.cap_w as usize;
        let alpha_mode = self.alpha_mode;
        let full_ai = (alpha.min(1.0) * 255.0 + 0.5) as u32;
        // Safe interior bounds where coverage is guaranteed 1.0 (no edge or corner anti-aliasing needed).
        let sx0 = (x + 0.5).ceil() as i32;
        let sx1 = (x + w - 0.5).floor() as i32;
        let ix0 = (x + r + 0.5).ceil() as i32;
        let ix1 = (x + w - r - 0.5).floor() as i32;
        let iy0 = (y + r + 0.5).ceil() as i32;
        let iy1 = (y + h - r - 0.5).floor() as i32;
        let mx = x + w * 0.5;
        let my = y + h * 0.5;
        let hw = w * 0.5 - r;
        let hh = h * 0.5 - r;

        let fill_span = |bits: *mut u32, yy: i32, from: i32, to: i32| {
            let a = from.max(x0);
            let b = to.min(x1);
            if a >= b {
                return;
            }
            let row = unsafe { std::slice::from_raw_parts_mut(bits.add(yy as usize * stride + a as usize), (b - a) as usize) };
            if full_ai >= 255 {
                row.fill(v);
            } else if alpha_mode {
                let pr = (((v >> 16) & 0xFF) * full_ai + 127) / 255;
                let pg = (((v >> 8) & 0xFF) * full_ai + 127) / 255;
                let pb = ((v & 0xFF) * full_ai + 127) / 255;
                let premul = full_ai << 24 | pr << 16 | pg << 8 | pb;
                let inv = 255 - full_ai;
                for d in row {
                    let dst = *d;
                    if dst == 0 {
                        *d = premul;
                    } else {
                        let oa = (full_ai + (((dst >> 24) & 0xFF) * inv + 127) / 255).min(255);
                        let or = (pr + (((dst >> 16) & 0xFF) * inv + 127) / 255).min(255);
                        let og = (pg + (((dst >> 8) & 0xFF) * inv + 127) / 255).min(255);
                        let ob = (pb + ((dst & 0xFF) * inv + 127) / 255).min(255);
                        *d = oa << 24 | or << 16 | og << 8 | ob;
                    }
                }
            } else {
                for d in row {
                    Self::blend_pixel(d, v, full_ai, false);
                }
            }
        };

        let sdf_pixel = |bits: *mut u32, xx: i32, yy: i32| {
            let qx = (xx as f32 + 0.5 - mx).abs() - hw;
            let qy = (yy as f32 + 0.5 - my).abs() - hh;
            let outside = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt() + qx.max(qy).min(0.0) - r;
            let cov = (0.5 - outside).clamp(0.0, 1.0);
            if cov > 0.0 {
                let ai = (cov * alpha.min(1.0) * 255.0 + 0.5) as u32;
                let d = unsafe { &mut *bits.add(yy as usize * stride + xx as usize) };
                Self::blend_pixel(d, v, ai, alpha_mode);
            }
        };

        for yy in y0..y1 {
            if yy >= iy0 && yy < iy1 && sx0 < sx1 {
                for xx in x0..sx0.min(x1) {
                    sdf_pixel(self.bits, xx, yy);
                }
                fill_span(self.bits, yy, sx0, sx1);
                for xx in sx1.max(x0)..x1 {
                    sdf_pixel(self.bits, xx, yy);
                }
            } else if ix0 < ix1 && (yy as f32 + 0.5) >= y + 0.5 && (yy as f32 + 0.5) <= y + h - 0.5 {
                for xx in x0..ix0.min(x1) {
                    sdf_pixel(self.bits, xx, yy);
                }
                fill_span(self.bits, yy, ix0, ix1);
                for xx in ix1.max(x0)..x1 {
                    sdf_pixel(self.bits, xx, yy);
                }
            } else {
                for xx in x0..x1 {
                    sdf_pixel(self.bits, xx, yy);
                }
            }
        }
    }

    /// 1 px anti-aliased rounded outline (used for translucent Mica cards without double-filling).
    /// Straight edges use fast integer fills; SDF runs only on the four corner boxes.
    #[allow(clippy::too_many_arguments)]
    pub fn rrect_stroke(&mut self, x: f32, y: f32, w: f32, h: f32, r: f32, c: COLORREF, alpha: f32) {
        if w <= 1.0 || h <= 1.0 || alpha <= 0.0 {
            return;
        }
        let v = pixel(c);
        let r = r.min(w / 2.0).min(h / 2.0).max(0.0);
        let (cx0, cy0, cx1, cy1) = self.clip_bounds();
        let x0 = (x.floor() as i32).max(cx0);
        let x1 = ((x + w).ceil() as i32).min(cx1);
        let y0 = (y.floor() as i32).max(cy0);
        let y1 = ((y + h).ceil() as i32).min(cy1);
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        let _ = self.px();
        let stride = self.cap_w as usize;
        let alpha_mode = self.alpha_mode;
        let edge_ai = (alpha.min(1.0) * 255.0 + 0.5) as u32;
        let ix0 = (x + r + 1.0).ceil() as i32;
        let ix1 = (x + w - r - 1.0).floor() as i32;
        let iy0 = (y + r + 1.0).ceil() as i32;
        let iy1 = (y + h - r - 1.0).floor() as i32;
        let top_y = y.round() as i32;
        let bot_y = (y + h - 1.0).round() as i32;
        let left_x = x.round() as i32;
        let right_x = (x + w - 1.0).round() as i32;

        // Top & bottom straight 1 px edges (zero sqrt).
        if ix0 < ix1 {
            let a = ix0.max(x0);
            let b = ix1.min(x1);
            if a < b {
                for yy in [top_y, bot_y] {
                    if yy >= cy0 && yy < cy1 {
                        let row = unsafe { std::slice::from_raw_parts_mut(self.bits.add(yy as usize * stride + a as usize), (b - a) as usize) };
                        for d in row {
                            Self::blend_pixel(d, v, edge_ai, alpha_mode);
                        }
                    }
                }
            }
        }
        // Left & right straight 1 px edges (zero sqrt).
        if iy0 < iy1 {
            let a = iy0.max(y0);
            let b = iy1.min(y1);
            for xx in [left_x, right_x] {
                if xx >= cx0 && xx < cx1 {
                    for yy in a..b {
                        let d = unsafe { &mut *self.bits.add(yy as usize * stride + xx as usize) };
                        Self::blend_pixel(d, v, edge_ai, alpha_mode);
                    }
                }
            }
        }
        // Only the four small corner boxes run the SDF ring formula.
        let mx = x + w * 0.5;
        let my = y + h * 0.5;
        let hw = w * 0.5 - r;
        let hh = h * 0.5 - r;
        let corner_box = |bx0: i32, by0: i32, bx1: i32, by1: i32| {
            let ax0 = bx0.max(x0);
            let ax1 = bx1.min(x1);
            let ay0 = by0.max(y0);
            let ay1 = by1.min(y1);
            for yy in ay0..ay1 {
                let qy = (yy as f32 + 0.5 - my).abs() - hh;
                for xx in ax0..ax1 {
                    let qx = (xx as f32 + 0.5 - mx).abs() - hw;
                    let sd = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt() + qx.max(qy).min(0.0) - r;
                    let cov = ((0.5 - sd).clamp(0.0, 1.0) - (-0.5 - sd).clamp(0.0, 1.0)).clamp(0.0, 1.0);
                    if cov > 0.0 {
                        let ai = (cov * alpha.min(1.0) * 255.0 + 0.5) as u32;
                        let d = unsafe { &mut *self.bits.add(yy as usize * stride + xx as usize) };
                        Self::blend_pixel(d, v, ai, alpha_mode);
                    }
                }
            }
        };
        corner_box(x0, y0, ix0, iy0);
        corner_box(ix1, y0, x1, iy0);
        corner_box(x0, iy1, ix0, y1);
        corner_box(ix1, iy1, x1, y1);
    }

    /// Card: 1 px stroke and fill, like Windows 11 cards.
    #[allow(clippy::too_many_arguments)]
    pub fn card(&mut self, x: f32, y: f32, w: f32, h: f32, r: f32, fill: COLORREF, stroke: COLORREF) {
        self.rrect(x, y, w, h, r, stroke, 1.0);
        self.rrect(x + 1.0, y + 1.0, w - 2.0, h - 2.0, (r - 1.0).max(0.0), fill, 1.0);
    }

    /// Translucent Windows 11 card over Mica glass (avoids opaque border bleeding behind fill).
    #[allow(clippy::too_many_arguments)]
    pub fn card_glass(&mut self, x: f32, y: f32, w: f32, h: f32, r: f32, fill: COLORREF, fill_a: f32, stroke: COLORREF, stroke_a: f32) {
        self.rrect(x + 0.5, y + 0.5, w - 1.0, h - 1.0, (r - 0.5).max(0.0), fill, fill_a);
        self.rrect_stroke(x, y, w, h, r, stroke, stroke_a);
    }

    /// Anti-aliased ring of thickness `t` around (cx, cy): the arc runs clockwise from the top over
    /// `frac` (0..1) of the circle, with round ends; `frac` >= 1 draws the whole ring.
    #[allow(clippy::too_many_arguments)]
    pub fn arc(&mut self, cx: f32, cy: f32, r: f32, t: f32, frac: f32, c: COLORREF, alpha: f32) {
        if frac <= 0.0 {
            return;
        }
        let v = pixel(c);
        let _ = self.px();
        let tau = std::f32::consts::TAU;
        let sweep = frac.min(1.0) * tau;
        // The two ends, for the round caps.
        let end = |a: f32| (cx + r * a.sin(), cy - r * a.cos());
        let (s0, s1) = (end(0.0), end(sweep));
        let reach = r + t;
        for yy in (cy - reach).floor() as i32..=(cy + reach).ceil() as i32 {
            for xx in (cx - reach).floor() as i32..=(cx + reach).ceil() as i32 {
                let (x, y) = (xx as f32 + 0.5, yy as f32 + 0.5);
                let (dx, dy) = (x - cx, y - cy);
                // Angle clockwise from the top, 0..TAU.
                let mut a = dx.atan2(-dy);
                if a < 0.0 {
                    a += tau;
                }
                let sd = if frac >= 1.0 || a <= sweep {
                    (dx.hypot(dy) - r).abs() - t / 2.0
                } else {
                    (x - s0.0).hypot(y - s0.1).min((x - s1.0).hypot(y - s1.1)) - t / 2.0
                };
                let cov = (0.5 - sd).clamp(0.0, 1.0);
                if cov > 0.0 {
                    self.put(xx, yy, v, cov * alpha);
                }
            }
        }
    }

    /// Draws a size x size coverage mask (0-255) at (x, y) in colour `c`.
    pub fn mask(&mut self, x: i32, y: i32, size: i32, a: &[u8], c: COLORREF) {
        let v = pixel(c);
        let _ = self.px();
        for yy in 0..size {
            for xx in 0..size {
                let cov = a[(yy * size + xx) as usize];
                if cov > 0 {
                    self.put(x + xx, y + yy, v, cov as f32 / 255.0);
                }
            }
        }
    }

    pub fn circle(&mut self, cx: f32, cy: f32, r: f32, c: COLORREF, alpha: f32) {
        self.rrect(cx - r, cy - r, 2.0 * r, 2.0 * r, r, c, alpha);
    }

    /// Anti-aliased line of width `t`.
    #[allow(clippy::too_many_arguments)]
    pub fn line(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, t: f32, c: COLORREF, alpha: f32) {
        let v = pixel(c);
        let _ = self.px();
        let (dx, dy) = (x1 - x0, y1 - y0);
        let len2 = (dx * dx + dy * dy).max(1e-6);
        let half = t / 2.0;
        let (bx0, bx1) = ((x0.min(x1) - half - 1.0).floor() as i32, (x0.max(x1) + half + 1.0).ceil() as i32);
        let (by0, by1) = ((y0.min(y1) - half - 1.0).floor() as i32, (y0.max(y1) + half + 1.0).ceil() as i32);
        for yy in by0.max(0)..by1.min(self.h) {
            for xx in bx0.max(0)..bx1.min(self.w) {
                let (px, py) = (xx as f32 + 0.5, yy as f32 + 0.5);
                let u = (((px - x0) * dx + (py - y0) * dy) / len2).clamp(0.0, 1.0);
                let (ex, ey) = (x0 + u * dx - px, y0 + u * dy - py);
                let d = (ex * ex + ey * ey).sqrt();
                let cov = (half + 0.5 - d).clamp(0.0, 1.0);
                if cov > 0.0 {
                    self.put(xx, yy, v, cov * alpha);
                }
            }
        }
    }

    /// Vertical gradient fill from the line down to `bottom` (the area under a chart line):
    /// column `x` gets `top_alpha` at `y` fading to 0 at `bottom`.
    pub fn column_fade(&mut self, x: i32, y: f32, bottom: f32, c: COLORREF, top_alpha: f32) {
        let v = pixel(c);
        let _ = self.px();
        let (y0, y1) = (y.ceil() as i32, bottom as i32);
        let span = (bottom - y).max(1.0);
        for yy in y0.max(0)..y1.min(self.h) {
            let a = top_alpha * (1.0 - (yy as f32 - y) / span);
            self.put(x, yy, v, a);
        }
    }

    // -- text --

    /// Draws `text` into `rc` (px) with GDI's DrawTextW and the given flags.
    /// In `alpha_mode`, uses cached tight coverage masks for zero-GDI-overhead compositing over Mica.
    pub fn text(&mut self, text: &str, font: HFONT, c: COLORREF, rc: RECT, flags: DRAW_TEXT_FORMAT) {
        let rw = rc.right - rc.left;
        let rh = rc.bottom - rc.top;
        if rw <= 0 || rh <= 0 || text.is_empty() {
            return;
        }
        let (cx0, cy0, cx1, cy1) = self.clip_bounds();
        if rc.right <= cx0 || rc.left >= cx1 || rc.bottom <= cy0 || rc.top >= cy1 {
            return;
        }
        if !self.alpha_mode && self.clip.is_none() {
            let mut w: Vec<u16> = text.encode_utf16().collect();
            let mut rc = rc;
            unsafe {
                let old = SelectObject(self.dc, HGDIOBJ(font.0));
                SetTextColor(self.dc, c);
                DrawTextW(self.dc, &mut w, &mut rc, flags | DT_NOPREFIX);
                SelectObject(self.dc, old);
            }
            self.gdi_dirty = true;
            return;
        }
        let dark_ink = is_dark_color(c);
        let mask = match rasterize_text(font, text, dark_ink) {
            Some(m) => m,
            None => return,
        };
        let needs_ellipsis = (flags.0 & DT_END_ELLIPSIS.0) != 0 && mask.w > rw;
        let draw_mask = if needs_ellipsis {
            let ell_w = rasterize_text(font, "\u{2026}", dark_ink).map_or(0, |e| e.w);
            if ell_w > 0 && ell_w < rw {
                let budget = rw - ell_w;
                let boundaries: Vec<usize> = text.char_indices().map(|(i, _)| i).collect();
                let mut lo = 0usize;
                let mut hi = boundaries.len();
                unsafe {
                    let old = SelectObject(self.dc, HGDIOBJ(font.0));
                    while lo < hi {
                        let mid = (lo + hi).div_ceil(2);
                        let end = if mid == boundaries.len() { text.len() } else { boundaries[mid] };
                        let w: Vec<u16> = text[..end].encode_utf16().collect();
                        let mut sz = SIZE::default();
                        let _ = GetTextExtentPoint32W(self.dc, &w, &mut sz);
                        if sz.cx + 2 <= budget {
                            lo = mid;
                        } else {
                            hi = mid - 1;
                        }
                    }
                    SelectObject(self.dc, old);
                }
                let mut chosen = None;
                let mut k = lo;
                loop {
                    let end = if k == boundaries.len() { text.len() } else { boundaries[k] };
                    let prefix = text[..end].trim_end();
                    let candidate = format!("{prefix}\u{2026}");
                    if let Some(m) = rasterize_text(font, &candidate, dark_ink)
                        && (m.w <= rw || k == 0)
                    {
                        chosen = Some(m);
                        break;
                    }
                    if k == 0 {
                        break;
                    }
                    k -= 1;
                }
                chosen.unwrap_or(mask)
            } else {
                mask
            }
        } else {
            mask
        };
        let ox = if needs_ellipsis {
            rc.left
        } else if (flags.0 & DT_CENTER.0) != 0 {
            rc.left + (rw - draw_mask.w) / 2
        } else if (flags.0 & DT_RIGHT.0) != 0 {
            rc.right - draw_mask.w
        } else {
            rc.left
        };
        let oy = if (flags.0 & DT_VCENTER.0) != 0 {
            rc.top + (rh - draw_mask.h) / 2
        } else {
            rc.top
        };
        let _ = self.px();
        let v = pixel(c);
        let d_stride = self.cap_w as usize;
        let alpha_mode = self.alpha_mode;
        let x0 = cx0.max(rc.left).max(ox);
        let x1 = cx1.min(rc.right).min(ox + draw_mask.w);
        let y0 = cy0.max(rc.top).max(oy);
        let y1 = cy1.min(rc.bottom).min(oy + draw_mask.h);
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        let m_stride = draw_mask.w as usize;
        for yy in y0..y1 {
            let sy = (yy - oy) as usize;
            let m_row = &draw_mask.a[sy * m_stride..];
            let dy = yy as usize * d_stride;
            for xx in x0..x1 {
                let cov = m_row[(xx - ox) as usize] as u32;
                if cov > 0 {
                    let d = unsafe { &mut *self.bits.add(dy + xx as usize) };
                    Self::blend_pixel(d, v, cov, alpha_mode);
                }
            }
        }
    }

    /// Single line at (x, y) top-left; returns its width.
    pub fn text_at(&mut self, text: &str, font: HFONT, c: COLORREF, x: i32, y: i32) -> i32 {
        let sz = self.measure(text, font);
        self.text(text, font, c, RECT { left: x, top: y, right: x + sz.cx + 2, bottom: y + sz.cy }, DT_LEFT | DT_SINGLELINE);
        sz.cx
    }

    pub fn measure(&mut self, text: &str, font: HFONT) -> SIZE {
        if (self.alpha_mode || self.clip.is_some())
            && let Some(m) = rasterize_text(font, text, false)
        {
            return SIZE { cx: (m.w - 2).max(0), cy: (m.h - 2).max(0) };
        }
        let w: Vec<u16> = text.encode_utf16().collect();
        let mut sz = SIZE::default();
        unsafe {
            let old = SelectObject(self.dc, HGDIOBJ(font.0));
            let _ = GetTextExtentPoint32W(self.dc, &w, &mut sz);
            SelectObject(self.dc, old);
        }
        sz
    }
}

impl Drop for Buffer {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.old);
            let _ = DeleteObject(HGDIOBJ(self.bmp.0));
            let _ = DeleteDC(self.dc);
        }
    }
}

/// COLORREF (0x00BBGGRR) as an opaque DIB pixel (0xFFRRGGBB).
pub fn pixel(c: COLORREF) -> u32 {
    let (r, g, b) = split(c);
    0xFF00_0000 | (r as u32) << 16 | (g as u32) << 8 | b as u32
}

pub fn rect(x: i32, y: i32, w: i32, h: i32) -> RECT {
    RECT { left: x, top: y, right: x + w, bottom: y + h }
}

// ---- hit areas ---------------------------------------------------------------------------------

/// Clickable areas registered while painting.
#[derive(Default)]
pub struct Hits {
    list: Vec<(RECT, u32)>,
}

impl Hits {
    pub fn clear(&mut self) {
        self.list.clear();
    }
    pub fn add(&mut self, r: RECT, id: u32) {
        self.list.push((r, id));
    }
    pub fn at(&self, x: i32, y: i32) -> Option<u32> {
        self.list.iter().rev().find(|(r, _)| x >= r.left && x < r.right && y >= r.top && y < r.bottom).map(|(_, id)| *id)
    }
    pub fn rect_of(&self, id: u32) -> Option<RECT> {
        self.list.iter().find(|(_, i)| *i == id).map(|(r, _)| *r)
    }
}

// ---- window frame ------------------------------------------------------------------------------

/// Dark or light title bar in the window's own background colour, rounded corners (Windows 11).
pub fn style_frame(hwnd: HWND, t: &Theme) {
    unsafe {
        let dark: i32 = t.dark as i32;
        let _ = DwmSetWindowAttribute(hwnd, DWMWINDOWATTRIBUTE(20), &dark as *const i32 as *const c_void, 4);
        let caption = t.bg.0;
        let _ = DwmSetWindowAttribute(hwnd, DWMWINDOWATTRIBUTE(35), &caption as *const u32 as *const c_void, 4);
        let round: i32 = 2; // DWMWCP_ROUND
        let _ = DwmSetWindowAttribute(hwnd, DWMWINDOWATTRIBUTE(33), &round as *const i32 as *const c_void, 4);
    }
}

/// Enables real Windows 11 Mica backdrop (`DWMWA_SYSTEMBACKDROP_TYPE = DWMSBT_MAINWINDOW`) and
/// extends the DWM glass frame across the entire client area. Falls back to `style_frame` and
/// returns `false` on Windows 10 or systems without Mica support.
pub fn enable_mica(hwnd: HWND, t: &Theme) -> bool {
    unsafe {
        let dark: i32 = t.dark as i32;
        let _ = DwmSetWindowAttribute(hwnd, DWMWINDOWATTRIBUTE(20), &dark as *const i32 as *const c_void, 4);
        let round: i32 = 2; // DWMWCP_ROUND
        let _ = DwmSetWindowAttribute(hwnd, DWMWINDOWATTRIBUTE(33), &round as *const i32 as *const c_void, 4);
        let backdrop: i32 = 2; // DWMSBT_MAINWINDOW (Mica)
        if DwmSetWindowAttribute(hwnd, DWMWINDOWATTRIBUTE(38), &backdrop as *const i32 as *const c_void, 4).is_ok() {
            let default_caption: u32 = 0xFFFF_FFFF; // DWMWA_COLOR_DEFAULT (transparent Mica title bar)
            let _ = DwmSetWindowAttribute(hwnd, DWMWINDOWATTRIBUTE(35), &default_caption as *const u32 as *const c_void, 4);
            let margins = MARGINS { cxLeftWidth: -1, cxRightWidth: -1, cyTopHeight: -1, cyBottomHeight: -1 };
            let _ = DwmExtendFrameIntoClientArea(hwnd, &margins);
            return true;
        }
    }
    style_frame(hwnd, t);
    false
}

/// Current monitor's display refresh rate in Hz (e.g. 60, 120, 144, 165, 240) for smooth animations.
pub fn monitor_refresh_hz(hwnd: HWND) -> u32 {
    unsafe {
        let mon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFOEXW::default();
        mi.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
        if GetMonitorInfoW(mon, &mut mi.monitorInfo as *mut MONITORINFO).as_bool() {
            let mut dm = DEVMODEW { dmSize: size_of::<DEVMODEW>() as u16, ..Default::default() };
            if EnumDisplaySettingsW(windows::core::PCWSTR(mi.szDevice.as_ptr()), ENUM_CURRENT_SETTINGS, &mut dm).as_bool()
                && dm.dmDisplayFrequency >= 30
                && dm.dmDisplayFrequency <= 480
            {
                return dm.dmDisplayFrequency;
            }
        }
    }
    60
}

/// Drawn button: rounded, accent (primary) or neutral, with a hover tint.
#[allow(clippy::too_many_arguments)]
pub fn button(b: &mut Buffer, fonts: &mut Fonts, t: &Theme, s: f32, r: RECT, label: &str, primary: bool, hover: f32, enabled: bool) {
    let (x, y, w, h) = (r.left as f32, r.top as f32, (r.right - r.left) as f32, (r.bottom - r.top) as f32);
    let (fill, fg) = if primary {
        (if t.dark { mix(t.accent, rgb(255, 255, 255), 0.12 * hover) } else { mix(t.accent, rgb(0, 0, 0), 0.12 * hover) }, t.on_accent)
    } else {
        (mix(t.button, t.button_hover, hover), t.text)
    };
    let (fill, fg) = if enabled { (fill, fg) } else { (mix(t.button, t.bg, 0.5), t.faint) };
    if primary && enabled {
        b.rrect(x, y, w, h, 4.0 * s, fill, 1.0);
    } else if b.alpha_mode {
        let (fa, sa) = if t.dark { (0.09 + 0.05 * hover, 0.14) } else { (0.72 + 0.12 * hover, 0.10) };
        let s_col = if t.dark { rgb(255, 255, 255) } else { rgb(0, 0, 0) };
        b.card_glass(x, y, w, h, 4.0 * s, rgb(255, 255, 255), if enabled { fa } else { fa * 0.5 }, s_col, sa);
    } else {
        b.card(x, y, w, h, 4.0 * s, fill, t.stroke);
    }
    let f = fonts.get((14.0 * s).round() as i32, 400, Face::Text);
    let pad = ((r.right - r.left) / 8).min((8.0 * s).round() as i32);
    let trc = RECT { left: r.left + pad, top: r.top, right: (r.right - pad).max(r.left + pad), bottom: r.bottom };
    b.text(label, f, fg, trc, DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS);
}

/// Windows 11 pill toggle switch drawn centred inside `r`.
#[allow(clippy::too_many_arguments)]
pub fn toggle(b: &mut Buffer, t: &Theme, s: f32, r: RECT, on: bool, hover: f32, enabled: bool) {
    toggle_animated(b, t, s, r, if on { 1.0 } else { 0.0 }, hover, enabled);
}

/// Windows 11 pill toggle switch with smooth thumb & colour interpolation (`progress` in 0.0..=1.0).
#[allow(clippy::too_many_arguments)]
pub fn toggle_animated(b: &mut Buffer, t: &Theme, s: f32, r: RECT, progress: f32, hover: f32, enabled: bool) {
    let p = progress.clamp(0.0, 1.0);
    let tw = 40.0 * s;
    let th = 20.0 * s;
    let x = r.left as f32 + ((r.right - r.left) as f32 - tw) / 2.0;
    let y = r.top as f32 + ((r.bottom - r.top) as f32 - th) / 2.0;
    let rad = th / 2.0;
    let on_fill = if !enabled {
        mix(t.track, t.bg, 0.3)
    } else if t.dark {
        mix(t.accent, rgb(255, 255, 255), 0.12 * hover)
    } else {
        mix(t.accent, rgb(0, 0, 0), 0.12 * hover)
    };
    let off_border = if !enabled { t.stroke } else { mix(t.dim, t.text, 0.35 * hover) };
    let off_fill = if !enabled { t.bg } else { mix(t.card, t.card_hover, hover) };
    if p < 1.0 {
        b.rrect(x, y, tw, th, rad, off_border, 1.0 - p);
        b.rrect(x + 1.0, y + 1.0, tw - 2.0, th - 2.0, (rad - 1.0).max(0.0), off_fill, (1.0 - p) * if b.alpha_mode { 0.72 } else { 1.0 });
    }
    if p > 0.0 {
        b.rrect(x, y, tw, th, rad, on_fill, p);
    }
    let thumb_x = x + rad + p * (tw - 2.0 * rad);
    let kr = (5.5 + 0.5 * p + 0.6 * hover) * s;
    let thumb = if !enabled { t.faint } else { mix(off_border, t.on_accent, p) };
    b.circle(thumb_x, y + rad, kr, thumb, 1.0);
}

/// Windows 11 dropdown button: rounded box, left-aligned current choice and right-aligned chevron.
#[allow(clippy::too_many_arguments)]
pub fn dropdown(b: &mut Buffer, fonts: &mut Fonts, t: &Theme, s: f32, r: RECT, label: &str, hover: f32, open: bool, enabled: bool) {
    let (x, y, w, h) = (r.left as f32, r.top as f32, (r.right - r.left) as f32, (r.bottom - r.top) as f32);
    let active_hv = if open { 1.0 } else { hover };
    let fill = if enabled { mix(t.button, t.button_hover, active_hv) } else { mix(t.button, t.bg, 0.5) };
    let fg = if enabled { t.text } else { t.faint };
    if b.alpha_mode {
        let (fa, sa) = if t.dark {
            (0.09 + 0.05 * active_hv, if open { 0.24 } else { 0.14 })
        } else {
            (0.72 + 0.14 * active_hv, if open { 0.18 } else { 0.10 })
        };
        let s_col = if t.dark { rgb(255, 255, 255) } else { rgb(0, 0, 0) };
        b.card_glass(x, y, w, h, 4.0 * s, rgb(255, 255, 255), if enabled { fa } else { fa * 0.5 }, s_col, sa);
    } else {
        b.card(x, y, w, h, 4.0 * s, fill, if open { t.accent } else { t.stroke });
    }
    if open && enabled {
        let bar_h = (2.0 * s).max(2.0);
        b.rrect(x + 1.0, y + h - bar_h, (w - 2.0).max(0.0), bar_h, 1.0, t.accent, 0.95);
    }
    let pad = (10.0 * s).round() as i32;
    let chev_w = (22.0 * s).round() as i32;
    let f = fonts.get((13.0 * s).round() as i32, 400, Face::Text);
    b.text(label, f, fg, RECT { left: r.left + pad, top: r.top, right: (r.right - chev_w).max(r.left + pad), bottom: r.bottom }, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS);
    let ic = fonts.get((10.0 * s).round() as i32, 400, Face::Icons);
    let chev_fg = if !enabled { t.faint } else if open { t.accent } else { t.dim };
    let chev = if open { "\u{E70E}" } else { "\u{E70D}" };
    b.text(chev, ic, chev_fg, RECT { left: r.right - chev_w, top: r.top, right: r.right - (4.0 * s).round() as i32, bottom: r.bottom }, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
}

/// Selectable chip / segmented pill option.
#[allow(clippy::too_many_arguments)]
pub fn pill(b: &mut Buffer, fonts: &mut Fonts, t: &Theme, s: f32, r: RECT, label: &str, active: bool, hover: f32, enabled: bool) {
    let (x, y, w, h) = (r.left as f32, r.top as f32, (r.right - r.left) as f32, (r.bottom - r.top) as f32);
    if active && enabled {
        let fill = if t.dark { mix(t.accent, rgb(255, 255, 255), 0.1 * hover) } else { mix(t.accent, rgb(0, 0, 0), 0.1 * hover) };
        b.rrect(x, y, w, h, 4.0 * s, fill, 1.0);
        let f = fonts.get((13.0 * s).round() as i32, 400, Face::Text);
        b.text(label, f, t.on_accent, r, DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS);
    } else {
        let fill = if enabled { mix(t.button, t.button_hover, hover) } else { mix(t.button, t.bg, 0.5) };
        let fg = if enabled { t.text } else { t.faint };
        if b.alpha_mode {
            let (fa, sa) = if t.dark { (0.08 + 0.05 * hover, 0.13) } else { (0.68 + 0.14 * hover, 0.10) };
            let s_col = if t.dark { rgb(255, 255, 255) } else { rgb(0, 0, 0) };
            b.card_glass(x, y, w, h, 4.0 * s, rgb(255, 255, 255), if enabled { fa } else { fa * 0.5 }, s_col, sa);
        } else {
            b.card(x, y, w, h, 4.0 * s, fill, t.stroke);
        }
        let f = fonts.get((13.0 * s).round() as i32, 400, Face::Text);
        b.text(label, f, fg, r, DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS);
    }
}

/// Windows 11 Settings sidebar navigation row with Fluent icon, label and optional active accent bar.
#[allow(clippy::too_many_arguments)]
pub fn nav_item(b: &mut Buffer, fonts: &mut Fonts, t: &Theme, s: f32, r: RECT, icon: char, label: &str, active: bool, hover: f32, draw_bar: bool) {
    let (x, y, w, h) = (r.left as f32, r.top as f32, (r.right - r.left) as f32, (r.bottom - r.top) as f32);
    if active || hover > 0.0 {
        if b.alpha_mode {
            let col = if t.dark { rgb(255, 255, 255) } else { rgb(0, 0, 0) };
            let base = if active { if t.dark { 0.08 } else { 0.06 } } else { 0.0 };
            let add = if t.dark { 0.05 } else { 0.04 } * hover;
            b.rrect(x, y, w, h, 5.0 * s, col, base + add);
        } else if active {
            b.rrect(x, y, w, h, 5.0 * s, mix(t.card, t.card_hover, hover), 1.0);
        } else {
            b.rrect(x, y, w, h, 5.0 * s, t.card, 0.65 * hover);
        }
    }
    if active && draw_bar {
        let bar_h = 16.0 * s;
        b.rrect(x + 1.0 * s, y + (h - bar_h) / 2.0, 3.0 * s, bar_h, 1.5 * s, t.accent, 1.0);
    }
    let ic = fonts.get((15.0 * s).round() as i32, 400, Face::Icons);
    let mut glyph_buf = [0u8; 4];
    let glyph_str = icon.encode_utf8(&mut glyph_buf);
    let ic_w = (36.0 * s).round() as i32;
    b.text(glyph_str, ic, if active { t.accent } else { t.dim }, RECT { left: r.left + (4.0 * s).round() as i32, top: r.top, right: r.left + ic_w, bottom: r.bottom }, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
    let f = fonts.get((14.0 * s).round() as i32, if active { 600 } else { 400 }, Face::Text);
    b.text(label, f, if active { t.text } else { t.dim }, RECT { left: r.left + ic_w, top: r.top, right: r.right - (8.0 * s).round() as i32, bottom: r.bottom }, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS);
}

// ---- the earbuds icon ----------------------------------------------------------------------------

/// Top and bottom of the earbuds' outline, as parts of the icon's size (for lining it up with glyphs).
pub const EARBUDS_INK: (f32, f32) = (0.13, 0.955);

/// Opacity of a bud that is not reporting (asleep or in the closed case).
const BUD_OFF: u32 = 110;

/// Coverage (0-255, size x size) of the earbuds icon in the outline style of the Fluent glyphs: two
/// buds with stems, the ear tips facing each other. A side that is off is drawn faint.
pub fn earbuds_icon(size: i32, left_on: bool, right_on: bool) -> Vec<u8> {
    let n = size.max(8);
    let s = n as f32;
    // Signed distances in units of the icon size (the right bud; the left one is its mirror).
    fn ellipse(x: f32, y: f32, cx: f32, cy: f32, rx: f32, ry: f32) -> f32 {
        (((x - cx) / rx).hypot((y - cy) / ry) - 1.0) * rx.min(ry)
    }
    fn capsule(x: f32, y: f32, (ax, ay): (f32, f32), (bx, by): (f32, f32), r: f32) -> f32 {
        let (px, py, dx, dy) = (x - ax, y - ay, bx - ax, by - ay);
        let h = ((px * dx + py * dy) / (dx * dx + dy * dy)).clamp(0.0, 1.0);
        (px - dx * h).hypot(py - dy * h) - r
    }
    fn smooth_min(a: f32, b: f32, k: f32) -> f32 {
        let h = (k - (a - b).abs()).max(0.0) / k;
        a.min(b) - h * h * k / 4.0
    }
    let body = |x: f32, y: f32| {
        let head = ellipse(x, y, 0.80, 0.31, 0.15, 0.145);
        smooth_min(head, capsule(x, y, (0.845, 0.38), (0.89, 0.86), 0.06), 0.06)
    };
    let tip = |x: f32, y: f32| ellipse(x, y, 0.635, 0.37, 0.05, 0.06);
    let stroke = (s / 14.0).max(1.0) / s;
    let ss = 4;
    let mut out = vec![0u8; (n * n) as usize];
    for py in 0..n {
        for px in 0..n {
            let left = px * 2 < n;
            let mut hits = 0;
            for sy in 0..ss {
                for sx in 0..ss {
                    let x = (px as f32 + (sx as f32 + 0.5) / ss as f32) / s;
                    let y = (py as f32 + (sy as f32 + 0.5) / ss as f32) / s;
                    let x = if left { 1.0 - x } else { x };
                    if body(x, y).abs() <= stroke / 2.0 || tip(x, y) <= stroke * 0.2 {
                        hits += 1;
                    }
                }
            }
            let cover = hits * 255 / (ss * ss) as u32;
            let on = if left { left_on } else { right_on };
            out[(py * n + px) as usize] = if on { cover } else { cover * BUD_OFF / 255 } as u8;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dib_pixels_match_the_allocated_size() {
        for (width, height, expected) in [(0, -1, (1, 1)), (7, 3, (7, 3)), (1920, 1080, (1920, 1080))] {
            let mut buffer = Buffer::new(width, height).unwrap();
            assert_eq!(buffer.size(), expected);
            let pixels = buffer.px();
            assert_eq!(pixels.len(), expected.0 as usize * expected.1 as usize);
            assert_eq!(*pixels.last().unwrap(), 0);
            *pixels.last_mut().unwrap() = u32::MAX;
        }
        assert!(Buffer::new(i32::MAX, i32::MAX).is_none());
    }

    #[test]
    fn tween_reaches_target() {
        let mut t = Tween::new(0.0);
        assert_eq!(t.value(), 0.0);
        t.go(10.0, 1.0);
        std::thread::sleep(std::time::Duration::from_millis(5));
        assert!(!t.running());
        assert!((t.value() - 10.0).abs() < 1e-4);
    }

    #[test]
    fn buffer_shapes() {
        let mut b = Buffer::new(40, 20).unwrap();
        b.clear(rgb(0, 0, 0));
        b.rrect(0.0, 0.0, 40.0, 20.0, 6.0, rgb(255, 255, 255), 1.0);
        let px = b.px();
        assert_eq!(px[10 * 40 + 20] & 0xFFFFFF, 0xFFFFFF); // centre filled
        assert_eq!(px[0] & 0xFFFFFF, 0); // rounded corner left out
        assert!(px[2] & 0xFF > 0 && px[2] & 0xFF < 255 || px[40 + 1] & 0xFF > 0); // anti-aliased edge
        let mut hits = Hits::default();
        hits.add(rect(0, 0, 10, 10), 1);
        hits.add(rect(5, 5, 10, 10), 2);
        assert_eq!(hits.at(6, 6), Some(2));
        assert_eq!(hits.at(1, 1), Some(1));
        assert_eq!(hits.at(30, 30), None);
    }

    #[test]
    fn colours_mix() {
        assert_eq!(mix(rgb(0, 0, 0), rgb(200, 100, 50), 0.5), rgb(100, 50, 25));
        assert_eq!(pixel(rgb(1, 2, 3)), 0xFF01_0203);
    }
}
