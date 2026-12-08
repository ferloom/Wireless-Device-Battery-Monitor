//! Taskbar strip raster rendering: Canvas, masks, icons, rings, animations and font caches.
use super::*;

/// The render `px` on the taskbar's hover plate: a rounded, slightly lighter (dark taskbar) or
/// darker (light taskbar) rectangle behind the content, like the taskbar's own buttons.
pub(super) fn lit_pixels(view: &View, item: Option<usize>, light: bool) -> Vec<u32> {
    let Some(&(start, end, _)) = view.hits.iter().find(|h| Some(h.2) == item) else { return Vec::new() };
    let stride = view.size.cx;
    let limit = if view.vertical { view.size.cy } else { stride };
    let start = start.clamp(0, limit);
    let extent = end.clamp(start, limit) - start;
    if extent == 0 { return Vec::new() }
    let (w, h) = if view.vertical { (stride, extent) } else { (extent, view.size.cy) };
    if w <= 0 || h <= 0 { return Vec::new() }
    let s = view.scale;
    let mut plate = Canvas { w, h, px: vec![0; (w * h).max(0) as usize] };
    let (color, alpha) = if light { (rgb(0, 0, 0), 14) } else { (rgb(255, 255, 255), 21) };
    plate.round_rect((4.0 * s).round() as i32, (4.0 * s).round() as i32, color, alpha);
    let mut pixels = view.px.clone();
    for (y, row) in plate.px.chunks_exact(w as usize).enumerate() {
        let offset = if view.vertical { (start as usize + y) * stride as usize } else { y * stride as usize + start as usize };
        for (dest, &p) in pixels[offset..offset + row.len()].iter_mut().zip(row) {
            let c = *dest;
            // Content over the plate, both premultiplied.
            let inv = 255 - (c >> 24);
            let ch = |sh: u32| (((c >> sh) & 0xFF) + ((p >> sh) & 0xFF) * inv / 255).min(255);
            *dest = ch(24) << 24 | ch(16) << 16 | ch(8) << 8 | ch(0);
        }
    }
    pixels
}

// ---- drawing -----------------------------------------------------------------------------------

/// Premultiplied BGRA canvas.
pub(super) struct Canvas {
    pub(super) w: i32,
    pub(super) h: i32,
    pub(super) px: Vec<u32>,
}

impl Canvas {
    /// Filled rounded rectangle [x0, x1) x [y0, y1) with anti-aliased corners.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn fill_rrect(&mut self, x0: i32, y0: i32, x1: i32, y1: i32, radius: i32, c: COLORREF, a: u32) {
        let r = radius.max(0).min((x1 - x0) / 2).min((y1 - y0) / 2);
        for y in y0..y1 {
            let edge_y = (y - y0).min(y1 - 1 - y);
            for x in x0..x1 {
                let edge_x = (x - x0).min(x1 - 1 - x);
                let coverage = rounded_corner_coverage(edge_x, edge_y, r);
                self.blend(x, y, c, a * coverage / 256);
            }
        }
    }

    /// Filled circle with an anti-aliased edge.
    pub(super) fn disc(&mut self, cx: i32, cy: i32, r: i32, c: COLORREF) {
        let r = r.max(1);
        for y in cy - r..=cy + r {
            for x in cx - r..=cx + r {
                let coverage = circle_coverage((x - cx) as f32, (y - cy) as f32, r as f32);
                self.blend(x, y, c, 255 * coverage / 256);
            }
        }
    }

    /// Straight line of thickness `t` (horizontal and vertical lines are what the chart needs).
    pub(super) fn line(&mut self, x0: i32, y0: i32, x1: i32, y1: i32, t: i32, c: COLORREF) {
        let steps = (x1 - x0).abs().max((y1 - y0).abs()).max(1);
        let half = (t / 2).max(0);
        for i in 0..=steps {
            let x = x0 + (x1 - x0) * i / steps;
            let y = y0 + (y1 - y0) * i / steps;
            for oy in -half..t - half {
                for ox in -half..t - half {
                    self.blend(x + ox, y + oy, c, 255);
                }
            }
        }
    }

    /// Dashed straight line (the card's forecast): dashes and gaps of `dash` px along it.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn dashed(&mut self, x0: i32, y0: i32, x1: i32, y1: i32, t: i32, c: COLORREF, dash: i32) {
        let steps = (x1 - x0).abs().max((y1 - y0).abs()).max(1);
        let dash = dash.max(2);
        let half = (t / 2).max(0);
        for i in 0..=steps {
            if (i / dash) % 2 == 1 {
                continue;
            }
            let x = x0 + (x1 - x0) * i / steps;
            let y = y0 + (y1 - y0) * i / steps;
            for oy in -half..t - half {
                for ox in -half..t - half {
                    self.blend(x + ox, y + oy, c, 255);
                }
            }
        }
    }

    /// Text mask at (x, y).
    pub(super) fn draw(&mut self, m: &Mask, x: i32, y: i32, c: COLORREF, alpha: u32) {
        for yy in 0..m.h {
            for xx in 0..m.w {
                let a = m.a[(yy * m.w + xx) as usize] as u32 * alpha / 255;
                self.blend(x + xx, y + yy, c, a);
            }
        }
    }

    /// Fills the canvas with a rounded rectangle, `inset` from the top and bottom edge.
    pub(super) fn round_rect(&mut self, inset: i32, radius: i32, c: COLORREF, a: u32) {
        let (w, h, r) = (self.w, self.h, radius.max(1));
        for y in inset..h - inset {
            for x in 0..w {
                let dx = if x < r {
                    r - x
                } else if x >= w - r {
                    x - (w - r - 1)
                } else {
                    0
                };
                let dy = if y < inset + r {
                    inset + r - y
                } else if y >= h - inset - r {
                    y - (h - inset - r - 1)
                } else {
                    0
                };
                if dx * dx + dy * dy <= r * r {
                    self.blend(x, y, c, a);
                }
            }
        }
    }

    /// Draws a user's full-colour icon: premultiplied ARGB pixels, source-over with `alpha`.
    pub(super) fn draw_rgba(&mut self, px: &[u32], w: i32, x: i32, y: i32, alpha: u32) {
        if w <= 0 || alpha == 0 {
            return;
        }
        let h = (px.len() / w as usize) as i32;
        for yy in 0..h {
            for xx in 0..w {
                let s = px[(yy * w + xx) as usize];
                let sa = ((s >> 24) & 0xFF) * alpha / 255;
                if sa == 0 {
                    continue;
                }
                let (dx, dy) = (x + xx, y + yy);
                if dx < 0 || dy < 0 || dx >= self.w || dy >= self.h {
                    continue;
                }
                let d = &mut self.px[(dy * self.w + dx) as usize];
                let inv = 255 - sa;
                let ch = |shift: u32| ((s >> shift) & 0xFF) as u32 * alpha / 255;
                let (r, g, b) = (
                    ch(16) + ((*d >> 16) & 0xFF) * inv / 255,
                    ch(8) + ((*d >> 8) & 0xFF) * inv / 255,
                    ch(0) + (*d & 0xFF) * inv / 255,
                );
                let na = sa + ((*d >> 24) & 0xFF) * inv / 255;
                *d = na << 24 | r << 16 | g << 8 | b;
            }
        }
    }

    pub(super) fn blend(&mut self, x: i32, y: i32, c: COLORREF, a: u32) {
        if x < 0 || y < 0 || x >= self.w || y >= self.h || a == 0 {
            return;
        }
        let (r, g, b) = split(c);
        let d = &mut self.px[(y * self.w + x) as usize];
        let inv = 255 - a;
        let ch = |src: u8, shift: u32| ((src as u32 * a + ((*d >> shift) & 0xFF) * inv) / 255) & 0xFF;
        let na = (a + ((*d >> 24) & 0xFF) * inv / 255).min(255);
        *d = na << 24 | ch(r, 16) << 16 | ch(g, 8) << 8 | ch(b, 0);
    }
}

/// Ink coverage of `text`, cropped to the drawn pixels. Same technique as the original widget:
/// ClearType text, white on black (black on white for a light taskbar), coverage = RGB average.
#[derive(Clone)]
pub(super) struct Mask {
    pub(super) w: i32,
    pub(super) h: i32,
    pub(super) a: Vec<u8>,
}

/// Reserve the width of the digits currently displayed, keeping the text against the icon.
pub(super) fn sensor_mask(m: Mask, label: &str, font: HFONT, light: bool) -> Mask {
    let sample: String = label.chars().map(|c| if c.is_ascii_digit() { '8' } else { c }).collect();
    let template = mask(&sample, font, light);
    let (w, h) = (m.w.max(template.w), m.h.max(template.h));
    if (w, h) == (m.w, m.h) {
        return m;
    }
    let mut a = vec![0; (w * h) as usize];
    let y = (h - m.h) / 2;
    for row in 0..m.h {
        let from = (row * m.w) as usize;
        let to = ((y + row) * w) as usize;
        a[to..to + m.w as usize].copy_from_slice(&m.a[from..from + m.w as usize]);
    }
    Mask { w, h, a }
}

/// A level's text on its way to a new one, `p` (0 to 1) of the way: the columns that change slide
/// out (up when the value went up) while the new ones come in from the other side; the rest stays.
/// Both are aligned on their right end, where the "%" is.
pub(super) fn slide_mask(old: &Mask, new: &Mask, up: bool, p: f32) -> Mask {
    let (w, h) = (new.w, new.h);
    let at = |m: &Mask, x: i32, y: i32| {
        let x = x - (w - m.w);
        if (0..m.w).contains(&x) && (0..m.h).contains(&y) { m.a[(y * m.w + x) as usize] } else { 0 }
    };
    let p = p.clamp(0.0, 1.0);
    let gone = (p * h as f32).round() as i32;
    let dir = if up { 1 } else { -1 };
    let mut a = vec![0u8; (w * h).max(0) as usize];
    for x in 0..w {
        let same = (0..h).all(|y| at(old, x, y) == at(new, x, y));
        for y in 0..h {
            a[(y * w + x) as usize] = if same {
                at(new, x, y)
            } else {
                let out = at(old, x, y + dir * gone) as f32 * (1.0 - p);
                let in_ = at(new, x, y - dir * (h - gone)) as f32 * p;
                (out + in_).round().min(255.0) as u8
            };
        }
    }
    Mask { w, h, a }
}

thread_local! {
    /// Drawn texts and sensor icons by (font, dark, text), and their size in bytes: an animation
    /// draws the same ones frame after frame. Emptied when fonts are deleted (Windows hands their
    /// handles out again) and when full.
    pub(super) static MASKS: RefCell<(HashMap<(isize, bool, String), Mask>, usize)> = RefCell::default();
}

pub(super) const MASK_CACHE_BYTES: usize = 64 * 1024;

pub(super) fn cached_mask(key: (isize, bool, String), draw: impl FnOnce() -> Mask) -> Mask {
    if let Some(m) = MASKS.with(|c| c.borrow().0.get(&key).cloned()) {
        return m;
    }
    let m = draw();
    // Large ones (the card's big texts) are drawn rarely: not kept.
    if !m.a.is_empty() && m.a.len() <= MASK_CACHE_BYTES / 16 {
        MASKS.with(|c| {
            let c = &mut *c.borrow_mut();
            if c.1 + m.a.len() > MASK_CACHE_BYTES {
                *c = Default::default();
            }
            c.1 += m.a.len();
            c.0.insert(key, m.clone());
        });
    }
    m
}

pub(super) fn forget_masks() {
    // Not there any more while the thread ends.
    let _ = MASKS.try_with(|c| *c.borrow_mut() = Default::default());
}

/// `text` in `font` as coverage values.
pub(super) fn mask(text: &str, font: HFONT, dark_on_light: bool) -> Mask {
    cached_mask((font.0 as isize, dark_on_light, text.into()), || draw_mask(text, font, dark_on_light))
}

pub(super) fn card_age_mask(text: &str, font: HFONT, light: bool, room: i32) -> Option<Mask> {
    if room <= 0 {
        return None;
    }
    let full = mask(text, font, light);
    if full.w <= room {
        return Some(full);
    }
    text.char_indices().rev().find_map(|(end, _)| {
        let clipped = mask(&format!("{}…", text[..end].trim_end()), font, light);
        (clipped.w <= room).then_some(clipped)
    })
}

pub(super) fn draw_mask(text: &str, font: HFONT, dark_on_light: bool) -> Mask {
    unsafe {
        let dc = CreateCompatibleDC(None);
        let old_f = SelectObject(dc, HGDIOBJ(font.0));
        let wtext: Vec<u16> = text.encode_utf16().collect();
        let mut sz = SIZE::default();
        let _ = GetTextExtentPoint32W(dc, &wtext, &mut sz);
        let (w, h) = (sz.cx + 8, sz.cy + 8);
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut c_void = std::ptr::null_mut();
        let mut out = Mask { w: 0, h: 0, a: Vec::new() };
        if let Ok(bmp) = CreateDIBSection(Some(dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) {
            let old_b = SelectObject(dc, HGDIOBJ(bmp.0));
            let px = std::slice::from_raw_parts_mut(bits as *mut u32, (w * h) as usize);
            px.fill(if dark_on_light { 0xFFFF_FFFF } else { 0 });
            SetBkMode(dc, TRANSPARENT);
            SetTextColor(dc, if dark_on_light { rgb(0, 0, 0) } else { rgb(255, 255, 255) });
            let _ = TextOutW(dc, 4, 4, &wtext);
            let _ = GdiFlush();
            let cover = |v: u32| -> u8 {
                let c = ((v & 0xFF) + ((v >> 8) & 0xFF) + ((v >> 16) & 0xFF)) / 3;
                (if dark_on_light { 255 - c } else { c }) as u8
            };
            let (mut x0, mut y0, mut x1, mut y1) = (w, h, -1, -1);
            for y in 0..h {
                for x in 0..w {
                    if cover(px[(y * w + x) as usize]) != 0 {
                        x0 = x0.min(x);
                        x1 = x1.max(x);
                        y0 = y0.min(y);
                        y1 = y1.max(y);
                    }
                }
            }
            if x1 >= 0 {
                out.w = x1 - x0 + 1;
                out.h = y1 - y0 + 1;
                out.a = Vec::with_capacity((out.w * out.h) as usize);
                for y in 0..out.h {
                    for x in 0..out.w {
                        out.a.push(cover(px[((y0 + y) * w + x0 + x) as usize]));
                    }
                }
            }
            SelectObject(dc, old_b);
            let _ = DeleteObject(HGDIOBJ(bmp.0));
        }
        SelectObject(dc, old_f);
        let _ = DeleteDC(dc);
        out
    }
}

/// Creates a ClearType font, falling back when the preferred face is not installed (GDI would
/// otherwise silently substitute another face).
pub(super) fn make_font(px: i32, weight: i32, face: &str, fallback: &str, fallback_px: i32) -> HFONT {
    for (f, size) in [(face, px), (fallback, if fallback_px > 0 { fallback_px } else { px })] {
        unsafe {
            let h = CreateFontW(
                -size,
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
                CLEARTYPE_QUALITY,
                0,
                &windows::core::HSTRING::from(f),
            );
            if f == fallback {
                return h;
            }
            let dc = CreateCompatibleDC(None);
            let o = SelectObject(dc, HGDIOBJ(h.0));
            let mut got = [0u16; 64];
            GetTextFaceW(dc, Some(&mut got));
            SelectObject(dc, o);
            let _ = DeleteDC(dc);
            if batteryhub::util::from_wide(&got).eq_ignore_ascii_case(f) {
                return h;
            }
            let _ = DeleteObject(HGDIOBJ(h.0));
        }
    }
    unreachable!()
}

/// Earbuds icon (drawn, no font has one): two buds outlined, `h` px tall. A bud that is not
/// reported (in its case, or off) is grey, like a sleeping device.
pub(super) fn buds_mask(h: i32, left_on: bool, right_on: bool) -> Mask {
    let n = h.max(8);
    Mask { w: n, h: n, a: batteryhub::gui::earbuds_icon(n, left_on, right_on) }
}

/// A premultiplied BGRA image (w x h) scaled by `k` around its centre, box-blurred with radius
/// `blur` (twice, close to a Gaussian) and faded to `fade`: one frame of a copy popping in.
pub(super) fn pop_pixels(src: &[u32], w: usize, h: usize, k: f32, blur: usize, fade: f32) -> Vec<u32> {
    if src.len() != w * h || w == 0 || h == 0 {
        return src.to_vec();
    }
    let ch = |p: u32, i: u32| ((p >> (8 * i)) & 0xFF) as f32;
    let (cx, cy) = (w as f32 / 2.0, h as f32 / 2.0);
    let at = |x: i32, y: i32| if x < 0 || y < 0 || x >= w as i32 || y >= h as i32 { 0 } else { src[y as usize * w + x as usize] };
    let mut img = vec![[0f32; 4]; w * h];
    for y in 0..h {
        let sy = cy + (y as f32 + 0.5 - cy) / k - 0.5;
        let (y0, fy) = (sy.floor() as i32, sy - sy.floor());
        for x in 0..w {
            let sx = cx + (x as f32 + 0.5 - cx) / k - 0.5;
            let (x0, fx) = (sx.floor() as i32, sx - sx.floor());
            let (a, b, c, d) = (at(x0, y0), at(x0 + 1, y0), at(x0, y0 + 1), at(x0 + 1, y0 + 1));
            let o = &mut img[y * w + x];
            for (i, v) in o.iter_mut().enumerate() {
                let i = i as u32;
                let top = ch(a, i) * (1.0 - fx) + ch(b, i) * fx;
                let bottom = ch(c, i) * (1.0 - fx) + ch(d, i) * fx;
                *v = top * (1.0 - fy) + bottom * fy;
            }
        }
    }
    if blur > 0 {
        let r = blur as i32;
        let mut tmp = vec![[0f32; 4]; w.max(h)];
        for horizontal in [true, false, true, false] {
            let (lines, len) = if horizontal { (h, w) } else { (w, h) };
            for line in 0..lines {
                let idx = |i: usize| if horizontal { line * w + i } else { i * w + line };
                for i in 0..len {
                    tmp[i] = img[idx(i)];
                }
                for i in 0..len as i32 {
                    let mut sum = [0f32; 4];
                    for j in (i - r).max(0)..=(i + r).min(len as i32 - 1) {
                        for (s, v) in sum.iter_mut().zip(tmp[j as usize]) {
                            *s += v;
                        }
                    }
                    img[idx(i as usize)] = sum.map(|v| v / (2 * r + 1) as f32);
                }
            }
        }
    }
    img.iter()
        .map(|p| {
            let c = |i: usize| ((p[i] * fade).round().clamp(0.0, 255.0) as u32) << (8 * i);
            c(0) | c(1) | c(2) | c(3)
        })
        .collect()
}

/// `top` over `bottom` with `gap` px between, both centred.
pub(super) fn stack_masks(top: &Mask, bottom: &Mask, gap: i32) -> Mask {
    let w = top.w.max(bottom.w);
    let h = top.h + gap + bottom.h;
    let mut a = vec![0u8; (w * h) as usize];
    for (m, y0) in [(top, 0), (bottom, top.h + gap)] {
        let x0 = (w - m.w) / 2;
        for y in 0..m.h {
            let src = &m.a[(y * m.w) as usize..((y + 1) * m.w) as usize];
            let at = ((y0 + y) * w + x0) as usize;
            a[at..at + m.w as usize].copy_from_slice(src);
        }
    }
    Mask { w, h, a }
}

/// Bilinear scaling of a mask by `k`.
pub(super) fn scale_mask(m: &Mask, k: f32) -> Mask {
    let w = ((m.w as f32 * k).round() as i32).max(1);
    let h = ((m.h as f32 * k).round() as i32).max(1);
    let at = |x: i32, y: i32| if x < 0 || y < 0 || x >= m.w || y >= m.h { 0.0 } else { m.a[(y * m.w + x) as usize] as f32 };
    let mut a = Vec::with_capacity((w * h) as usize);
    for y in 0..h {
        let sy = (y as f32 + 0.5) / k - 0.5;
        let (y0, fy) = (sy.floor() as i32, sy - sy.floor());
        for x in 0..w {
            let sx = (x as f32 + 0.5) / k - 0.5;
            let (x0, fx) = (sx.floor() as i32, sx - sx.floor());
            let top = at(x0, y0) * (1.0 - fx) + at(x0 + 1, y0) * fx;
            let bottom = at(x0, y0 + 1) * (1.0 - fx) + at(x0 + 1, y0 + 1) * fx;
            a.push((top * (1.0 - fy) + bottom * fy).round().clamp(0.0, 255.0) as u8);
        }
    }
    Mask { w, h, a }
}

/// A solid lightning bolt. The font glyph is only an outline and all but disappears at the size
/// of a taskbar badge, so the shape is drawn from a polygon instead (3x3 subsamples per pixel).
pub(super) fn bolt_mask(size: i32) -> Mask {
    let n = size.max(1);
    let pts: [(f32, f32); 7] = [(0.58, 0.0), (0.08, 0.56), (0.44, 0.56), (0.22, 1.0), (0.96, 0.40), (0.58, 0.40), (0.82, 0.0)];
    let inside = |px: f32, py: f32| {
        let mut hit = false;
        let mut j = pts.len() - 1;
        for i in 0..pts.len() {
            let ((xi, yi), (xj, yj)) = (pts[i], pts[j]);
            if (yi > py) != (yj > py) {
                let at = (xj - xi) * (py - yi) / (yj - yi) + xi;
                if px < at {
                    hit = !hit;
                }
            }
            j = i;
        }
        hit
    };
    let mut a = vec![0u8; (n * n) as usize];
    for y in 0..n {
        for x in 0..n {
            let mut hits = 0u32;
            for sy in 0..3 {
                for sx in 0..3 {
                    let px = (x as f32 + (sx as f32 + 0.5) / 3.0) / n as f32;
                    let py = (y as f32 + (sy as f32 + 0.5) / 3.0) / n as f32;
                    if inside(px, py) {
                        hits += 1;
                    }
                }
            }
            a[(y * n + x) as usize] = (hits * 255 / 9) as u8;
        }
    }
    Mask { w: n, h: n, a }
}

/// Draws a piece of an item popping in (`p` 0 to 1) or out (1 to 0): it grows from half its size
/// around the item's centre `c` with a small overshoot, fades in, and is blurred while it moves
/// (strongest at the start), like the strip's other motion.
#[allow(clippy::too_many_arguments)]
pub(super) fn draw_popping(cv: &mut Canvas, m: &Mask, at: (i32, i32), c: (f32, f32), p: f32, s: f32, color: COLORREF, alpha: u32) {
    if p <= 0.0 {
        return;
    }
    let (c1, c3) = (1.70158f32, 2.70158f32);
    let back = 1.0 + c3 * (p - 1.0).powi(3) + c1 * (p - 1.0).powi(2);
    let k = (0.5 + 0.5 * back).max(0.05);
    let sm = scale_mask(m, k);
    let blur = ((1.0 - p) * (1.0 - p) * 4.0 * s).round() as i32;
    let sm = if blur > 0 { blur_mask(&blur_mask(&sm, blur, true), blur, false) } else { sm };
    // Where the piece's centre goes, scaled towards the item's centre.
    let (mx, my) = (at.0 as f32 + m.w as f32 / 2.0, at.1 as f32 + m.h as f32 / 2.0);
    let (nx, ny) = (c.0 + (mx - c.0) * k, c.1 + (my - c.1) * k);
    let fade = p * p * (3.0 - 2.0 * p);
    cv.draw(&sm, (nx - sm.w as f32 / 2.0).round() as i32, (ny - sm.h as f32 / 2.0).round() as i32, color, (alpha as f32 * fade).round() as u32);
}

/// Box blur (twice, close to a Gaussian) of a mask along x or y; the result is 2 * r larger on
/// that axis.
pub(super) fn blur_mask(m: &Mask, r: i32, horizontal: bool) -> Mask {
    let (w, h) = if horizontal { (m.w + 2 * r, m.h) } else { (m.w, m.h + 2 * r) };
    let mut a = vec![0u32; (w * h) as usize];
    for y in 0..m.h {
        for x in 0..m.w {
            let (tx, ty) = if horizontal { (x + r, y) } else { (x, y + r) };
            a[(ty * w + tx) as usize] = m.a[(y * m.w + x) as usize] as u32;
        }
    }
    let (lines, len) = if horizontal { (h, w) } else { (w, h) };
    let at = |line: i32, i: i32| if horizontal { (line * w + i) as usize } else { (i * w + line) as usize };
    let mut tmp = vec![0u32; len as usize];
    for _ in 0..2 {
        for line in 0..lines {
            for i in 0..len {
                tmp[i as usize] = a[at(line, i)];
            }
            for i in 0..len {
                let (lo, hi) = ((i - r).max(0), (i + r).min(len - 1));
                let sum: u32 = (lo..=hi).map(|j| tmp[j as usize]).sum();
                a[at(line, i)] = sum / (2 * r + 1) as u32;
            }
        }
    }
    Mask { w, h, a: a.into_iter().map(|v| v.min(255) as u8).collect() }
}

/// Segoe Fluent Icons glyphs used for the small connection icons (E702 is the Bluetooth logo;
/// E71E would show a magnifying glass).
pub(super) const GLYPH_WIFI: char = '\u{E701}';
pub(super) const GLYPH_BLUETOOTH: char = '\u{E702}';
pub(super) const GLYPH_USB: char = '\u{E88E}';
pub(super) const GLYPH_HID: char = '\u{E772}';

/// Which single icon stands for the link. LIGHTSPEED is a Logitech transport rather than a Windows
/// connection: it gets the Wi-Fi icon with a small bolt on it. Cable and Bluetooth still win when
/// that is how the device is actually read.
pub(super) fn connection_badge(via: &str, name: &str, vid: Option<u16>) -> Option<(char, bool)> {
    let v = via.to_ascii_lowercase();
    let n = name.to_ascii_lowercase();
    let icon = if v.contains("bluetooth") {
        (GLYPH_BLUETOOTH, false)
    } else if v.contains("wi-fi") || v.contains("wifi") {
        (GLYPH_WIFI, false)
    } else if v.contains("usb") {
        (GLYPH_USB, false)
    } else if v.contains("hid") {
        (GLYPH_HID, false)
    } else if n.contains("lightspeed") || v.contains("logitech") || vid == Some(0x046D) {
        (GLYPH_WIFI, true)
    } else if v.contains("2.4") {
        (GLYPH_WIFI, false)
    } else {
        return None;
    };
    Some(icon)
}

/// One grey for every connection: the badge is a hint, not a second colour code.
pub(super) const BADGE_GRAY: COLORREF = rgb(150, 150, 150);

/// `top` over `base` at `(x, y)`, taking the stronger alpha of the two.
pub(super) fn overlay_mask(base: &Mask, top: &Mask, x: i32, y: i32) -> Mask {
    let mut a = base.a.clone();
    for yy in 0..top.h {
        for xx in 0..top.w {
            let (tx, ty) = (x + xx, y + yy);
            if tx < 0 || ty < 0 || tx >= base.w || ty >= base.h {
                continue;
            }
            let i = (ty * base.w + tx) as usize;
            a[i] = a[i].max(top.a[(yy * top.w + xx) as usize]);
        }
    }
    Mask { w: base.w, h: base.h, a }
}

/// The icon after the level: one grey glyph, no text, no plate or background.
pub(super) fn badge_piece(dev: Option<usize>, via: &str, name: &str, vid: Option<u16>, icon_font: HFONT, light: bool, alpha: u32, gap_after: i32) -> Option<Piece> {
    let (glyph, bolt) = connection_badge(via, name, vid)?;
    let mut m = mask(&glyph.to_string(), icon_font, light);
    if bolt {
        // Dim the Wi-Fi arcs so the solid bolt is unmistakably the foreground mark.
        for a in &mut m.a {
            *a = (*a as f32 * 0.45).round() as u8;
        }
        let b = bolt_mask((m.h as f32 * 0.95).round() as i32);
        m = overlay_mask(&m, &b, (m.w - b.w) / 2, (m.h - b.h) / 2);
    }
    if m.a.iter().all(|&a| a == 0) {
        return None;
    }
    let mut p = Piece::new(dev, m, BADGE_GRAY, alpha * 190 / 255, gap_after);
    p.glow = false;
    Some(p)
}

/// Opacity / pop of a badge `ms` after the toggle: eased, and mirrored when hiding.
pub(super) fn badge_progress(ms: f32, showing: bool) -> f32 {
    let p = (ms / BADGE_MS).clamp(0.0, 1.0);
    let eased = p * p * (3.0 - 2.0 * p);
    if showing { eased } else { 1.0 - eased }
}

/// A device's own ICO / PNG on the strip (#476), in place of the built-in glyph.
pub(super) fn custom_piece(dev: Option<usize>, path: Option<&str>, max: i32, color: COLORREF, alpha: u32, gap_after: i32) -> Option<Piece> {
    let sprite = batteryhub::custom_icon::load(path?, max.max(1) as u32)?;
    Some(rgba_piece(dev, sprite, color, alpha, gap_after))
}

/// A full-colour piece. Its mask is the image's shape and `color` the colour of its glow.
pub(super) fn rgba_piece(dev: Option<usize>, sprite: batteryhub::custom_icon::Sprite, color: COLORREF, alpha: u32, gap_after: i32) -> Piece {
    let m = Mask { w: sprite.w, h: sprite.h, a: sprite.px.iter().map(|&p| (p >> 24) as u8).collect() };
    let mut p = Piece::new(dev, m, color, alpha, gap_after);
    p.rgba = Some(sprite.px);
    p
}

/// Premultiplied ARGB pixels of a tinted mask, for composing a custom icon into a ring (#476).
pub(super) fn rgba_mask(m: &Mask, color: COLORREF, alpha: u32) -> Vec<u32> {
    let (r, g, b) = ((color.0 & 0xFF) as u32, ((color.0 >> 8) & 0xFF) as u32, ((color.0 >> 16) & 0xFF) as u32);
    m.a.iter()
        .map(|&a| {
            let a = a as u32 * alpha / 255;
            a << 24 | (r * a / 255) << 16 | (g * a / 255) << 8 | b * a / 255
        })
        .collect()
}

/// Source-over of premultiplied ARGB pixels at `(x, y)` into a `w`-wide canvas.
pub(super) fn overlay_rgba(base: &mut [u32], w: i32, src: &[u32], sw: i32, x: i32, y: i32) {
    if sw <= 0 {
        return;
    }
    let sh = (src.len() / sw as usize) as i32;
    for yy in 0..sh {
        for xx in 0..sw {
            let s = src[(yy * sw + xx) as usize];
            let sa = (s >> 24) & 0xFF;
            if sa == 0 {
                continue;
            }
            let (dx, dy) = (x + xx, y + yy);
            if dx < 0 || dy < 0 || dx >= w || dy * w + dx >= base.len() as i32 {
                continue;
            }
            let d = &mut base[(dy * w + dx) as usize];
            let inv = 255 - sa;
            let ch = |shift: u32| (s >> shift) & 0xFF;
            let (r, g, b) = (
                ch(16) + ((*d >> 16) & 0xFF) * inv / 255,
                ch(8) + ((*d >> 8) & 0xFF) * inv / 255,
                ch(0) + (*d & 0xFF) * inv / 255,
            );
            let na = sa + ((*d >> 24) & 0xFF) * inv / 255;
            *d = na << 24 | r << 16 | g << 8 | b;
        }
    }
}

/// The pixels of a ring with a user's icon in its middle, fully opaque: the piece's own alpha
/// dims them once (asleep devices).
pub(super) fn compose_ring(base: &Mask, arc: &Mask, sprite: &batteryhub::custom_icon::Sprite, base_color: COLORREF, arc_color: COLORREF) -> Vec<u32> {
    let d = base.w;
    let mut px = rgba_mask(base, base_color, 255);
    overlay_rgba(&mut px, d, &rgba_mask(arc, arc_color, 255), d, 0, 0);
    overlay_rgba(&mut px, d, &sprite.px, sprite.w, (d - sprite.w) / 2, (d - sprite.h) / 2);
    px
}

/// The middle of a ring around a user's icon: the icon's cell places the ring, and nothing of it is
/// painted, so the image's clear pixels stay clear (#967).
pub(super) fn ring_centre(w: i32, h: i32) -> Mask {
    Mask { w, h, a: vec![0; (w * h).max(0) as usize] }
}

/// A user's icon inside the battery ring (#476), composed into one full-colour piece.
pub(super) fn custom_ring_piece(dev: Option<usize>, path: Option<&str>, d: i32, thick: f32, frac: f32, gap: f32, base_mul: f32, bolt_open: f32, base_color: COLORREF, arc_color: COLORREF, alpha: u32, gap_after: i32) -> Option<Piece> {
    let sprite = batteryhub::custom_icon::load(path?, (d / 2).max(1) as u32)?;
    let center = ring_centre(sprite.w, sprite.h);
    let (base, mut arc) = ring_masks_with(&center, d, thick, frac, gap, base_mul);
    if bolt_open > 0.0 {
        let bolt = ring_bolt_mask(&center, d, thick, gap, bolt_open);
        for (v, a) in arc.a.iter_mut().zip(&bolt.a) {
            *v = (*v).max(*a);
        }
    }
    let px = compose_ring(&base, &arc, &sprite, base_color, arc_color);
    let m = Mask { w: d, h: d, a: vec![255; (d * d) as usize] };
    let mut p = Piece::new(dev, m, COLORREF(0), alpha, gap_after);
    p.rgba = Some(px);
    Some(p)
}

pub(super) fn device_icon(d: &DeviceStatus, font: HFONT, light: bool) -> Mask {
    // The system sensors have drawn icons (no font has all three), as tall as the mouse glyph.
    if d.is_system() {
        let n = mask(&DeviceKind::Mouse.glyph().to_string(), font, light).h.max(8);
        // No font handle is 0: the key cannot meet a text's.
        // A temperature of its own (not the load row that carries one beside its percent).
        let thermometer = d.temp.is_some() && d.percent < 0;
        return cached_mask((0, false, format!("{:?} {thermometer} {n}", d.kind)), || Mask { w: n, h: n, a: batteryhub::sysmon::icon(d.kind, thermometer, n) });
    }
    if d.kind != DeviceKind::Earbuds {
        return mask(&d.kind.glyph().to_string(), font, light);
    }
    let g = mask(&DeviceKind::Headset.glyph().to_string(), font, light);
    let (l, r) = d.buds.map(|b| (b.left >= 0, b.right >= 0)).unwrap_or((true, true));
    // Rows with ink in the headset glyph: the earbuds take the same top and bottom.
    let ink: Vec<i32> = (0..g.h).filter(|&y| (0..g.w).any(|x| g.a[(y * g.w + x) as usize] > 60)).collect();
    let (Some(&top), Some(&bottom)) = (ink.first(), ink.last()) else { return buds_mask(g.h, l, r) };
    let (ink_top, ink_bottom) = batteryhub::gui::EARBUDS_INK;
    let n = (((bottom - top + 1) as f32) / (ink_bottom - ink_top)).round() as i32;
    let b = buds_mask(n, l, r);
    let dy = top - (ink_top * n as f32).round() as i32;
    let mut a = vec![0u8; (b.w * g.h) as usize];
    for y in 0..b.h {
        let ty = y + dy;
        if (0..g.h).contains(&ty) {
            a[(ty * b.w) as usize..((ty + 1) * b.w) as usize].copy_from_slice(&b.a[(y * b.w) as usize..((y + 1) * b.w) as usize]);
        }
    }
    Mask { w: b.w, h: g.h, a }
}

pub(super) struct Piece {
    /// Index of the device this piece belongs to (for hover hit-testing), None for others.
    pub(super) dev: Option<usize>,
    pub(super) m: Mask,
    pub(super) color: COLORREF,
    pub(super) alpha: u32,
    pub(super) gap_after: i32,
    /// Part of the piece drawn in another colour (same size as `m`, drawn at the same place):
    /// earbuds whose two buds are coloured apart, or a ring's filled part.
    pub(super) second: Option<(Mask, COLORREF)>,
    /// Drawn with a soft glow in its colour ("Glowing icon").
    pub(super) glow: bool,
    /// A user-chosen full-colour icon instead of a tinted mask (#476).
    pub(super) rgba: Option<Vec<u32>>,
    /// A device drawn as one picture (an earbuds layout): the compact style leaves it as it is.
    pub(super) whole: bool,
}

/// A part of such a picture: mask, x, y (from the picture's middle line), colour, strength 0..255.
pub(super) type BudsLayer = (Mask, i32, i32, COLORREF, u32);

/// One bud of the drawn earbuds icon (they are mirror images, side by side), without the blank
/// columns around it.
/// Earbuds with both buds read, as a single battery at the lower of the two levels.
pub(super) fn lowest_bud(d: &DeviceStatus) -> Option<DeviceStatus> {
    let b = d.buds.filter(|b| d.kind == DeviceKind::Earbuds && b.left >= 0 && b.right >= 0)?;
    Some(DeviceStatus { percent: b.left.min(b.right), buds: None, ..d.clone() })
}

pub(super) fn half_mask(m: &Mask, right: bool) -> Mask {
    let (from, to) = if right { (m.w / 2, m.w) } else { (0, m.w / 2) };
    let inked = |x: i32| (0..m.h).any(|y| m.a[(y * m.w + x) as usize] > 0);
    let x0 = (from..to).find(|&x| inked(x)).unwrap_or(from);
    let x1 = (from..to).rev().find(|&x| inked(x)).map_or(to, |x| x + 1);
    let w = (x1 - x0).max(1);
    let a = (0..m.h).flat_map(|y| (x0..x0 + w).map(move |x| (x, y))).map(|(x, y)| m.a[(y * m.w + x.min(m.w - 1)) as usize]).collect();
    Mask { w, h: m.h, a }
}

/// The caption of every item whose kind another item shares (system sensors have none).
pub(super) fn item_captions(items: &[Item]) -> HashMap<usize, String> {
    let mut kinds: Vec<(DeviceKind, Vec<(usize, &str)>)> = Vec::new();
    for (i, d) in items.iter().enumerate().filter_map(|(i, it)| it.dev.as_ref().map(|d| (i, d))).filter(|(_, d)| !d.is_system()) {
        match kinds.iter_mut().find(|k| k.0 == d.kind) {
            Some(k) => k.1.push((i, &d.name)),
            None => kinds.push((d.kind, vec![(i, &d.name)])),
        }
    }
    kinds
        .iter()
        .filter(|k| k.1.len() > 1)
        .flat_map(|k| {
            let names: Vec<&str> = k.1.iter().map(|n| n.1).collect();
            k.1.iter().map(|n| n.0).zip(settings::captions(&names)).collect::<Vec<_>>()
        })
        .collect()
}

/// `text` in the lower right corner of `icon`, the icon cleared 1 px around it so both stay readable
/// on any taskbar. As tall as the icon; wider only for a caption wider than it.
pub(super) fn captioned(icon: &Mask, text: &Mask) -> Mask {
    let (w, h) = (icon.w.max(text.w), icon.h.max(text.h));
    let mut a = vec![0u8; (w * h) as usize];
    for y in 0..icon.h {
        let from = (y * icon.w) as usize;
        let to = (y * w) as usize;
        a[to..to + icon.w as usize].copy_from_slice(&icon.a[from..from + icon.w as usize]);
    }
    // Under the lowest drawn row of the icon, not of its font cell.
    let bottom = (0..icon.h).rev().find(|&y| (0..icon.w).any(|x| icon.a[(y * icon.w + x) as usize] > 60)).map_or(h, |y| y + 1);
    let (x0, y0) = (w - text.w, (bottom + 1).min(h) - text.h);
    let y0 = y0.max(0);
    for y in (y0 - 1).max(0)..(y0 + text.h + 1).min(h) {
        for x in (x0 - 1).max(0)..w {
            a[(y * w + x) as usize] = 0;
        }
    }
    for y in 0..text.h {
        for x in 0..text.w {
            a[((y0 + y) * w + x0 + x) as usize] = text.a[(y * text.w + x) as usize];
        }
    }
    Mask { w, h, a }
}

/// The two values of a reading ("↓ 1.2M/s  ↑ 300K/s"), the arrows removed.
pub(super) fn speed_values(reading: &str) -> (&str, &str) {
    let (down, up) = reading.split_once(batteryhub::sysmon::SPEED_GAP).unwrap_or((reading, ""));
    (speed_value(down), speed_value(up))
}

pub(super) fn speed_value(text: &str) -> &str {
    text.trim_start_matches(['\u{2193}', '\u{2191}', ' ']).trim()
}

/// One speed behind its own drawn arrow, the value right-aligned in `room` so the strip stays put
/// while the figures change.
pub(super) fn speed_row(value: &str, up: bool, icon_px: i32, text_font: HFONT, light: bool, room: i32) -> Mask {
    let icon = Mask { w: icon_px, h: icon_px, a: batteryhub::sysmon::arrow(up, icon_px) };
    let text = mask(value, text_font, light);
    let (gap, value_w) = (1, room.max(text.w));
    let (w, h) = (icon.w + gap + value_w, icon.h.max(text.h));
    let mut a = vec![0u8; (w * h) as usize];
    for (m, x0) in [(&icon, 0), (&text, icon.w + gap + value_w - text.w)] {
        let y0 = (h - m.h) / 2;
        for y in 0..m.h {
            let at = ((y0 + y) * w + x0) as usize;
            a[at..at + m.w as usize].copy_from_slice(&m.a[(y * m.w) as usize..((y + 1) * m.w) as usize]);
        }
    }
    Mask { w, h, a }
}

/// A 1-2-1 moving average over three samples, with the ends clamped to their neighbour. The
/// charts draw this instead of the raw readings so spikes stay readable; summaries keep the
/// original values.
pub(super) fn smooth3<T>(values: &[T]) -> Vec<T>
where
    T: Copy + From<u8> + core::ops::Add<Output = T> + core::ops::Div<Output = T>,
{
    if values.is_empty() {
        return Vec::new();
    }
    (0..values.len())
        .map(|i| (values[i.saturating_sub(1)] + values[i] + values[i] + values[(i + 1).min(values.len() - 1)]) / T::from(4))
        .collect()
}

/// The network sensor's two speeds, each behind its own drawn arrow, upload above download, both
/// centred as one block. Every part keeps a fixed place and width (room for the widest reading),
/// so changing speeds never move the strip or its neighbours. `height` = the height of the other
/// items in the compact style: the two lines are spaced out to fill it.
pub(super) fn speed_mask(reading: &str, text_font: HFONT, light: bool, height: Option<i32>) -> Mask {
    let (down, up) = speed_values(reading);
    // Room for three digits and the unit: half of the readings need no more.
    let room = mask("888M/s", text_font, light);
    let arrow = room.h.max(6);
    let (down, up) = (
        speed_row(down, false, arrow, text_font, light, room.w),
        speed_row(up, true, arrow, text_font, light, room.w),
    );
    let gap = height.map_or(2, |h| (h - up.h - down.h).max(2));
    stack_masks(&up, &down, gap)
}

/// The icon of a temperature on its own: a thermometer over "CPU" or "GPU", so the two are told
/// apart at a glance. As tall as the strip's glyphs.
pub(super) fn temperature_icon(kind: DeviceKind, font: HFONT, caption: HFONT, light: bool) -> Mask {
    let tall = mask(&DeviceKind::Mouse.glyph().to_string(), font, light).h.max(8);
    let name = mask(kind.label_en(), caption, light);
    let n = (tall + 4 - name.h).max(8);
    let thermometer = Mask { w: n, h: n, a: batteryhub::sysmon::icon(kind, true, n) };
    stack_masks(&thermometer, &name, 1)
}

/// A battery bar with rounded ends.
pub(super) fn bar_mask(w: i32, h: i32) -> Mask {
    let (w, h) = (w.max(1), h.max(1));
    let r = h as f32 / 2.0;
    let a = (0..h)
        .flat_map(|y| (0..w).map(move |x| (x, y)))
        .map(|(x, y)| {
            let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
            let dx = px - px.clamp(r, (w as f32 - r).max(r));
            ((r - dx.hypot(py - r) + 0.5).clamp(0.0, 1.0) * 255.0) as u8
        })
        .collect();
    Mask { w, h, a }
}

impl Piece {
    pub(super) fn new(dev: Option<usize>, m: Mask, color: COLORREF, alpha: u32, gap_after: i32) -> Self {
        Piece { dev, m, color, alpha, gap_after, second: None, glow: false, rgba: None, whole: false }
    }

    /// Several coloured masks as one picture.
    pub(super) fn block(dev: Option<usize>, layers: &[BudsLayer], alpha: u32, gap_after: i32) -> Self {
        let w = layers.iter().map(|l| l.1 + l.0.w).max().unwrap_or(1).max(1);
        let top = layers.iter().map(|l| l.2).min().unwrap_or(0);
        let h = (layers.iter().map(|l| l.2 + l.0.h).max().unwrap_or(1) - top).max(1);
        let mut cv = Canvas { w, h, px: vec![0; (w * h) as usize] };
        for (m, x, y, color, strength) in layers {
            cv.draw(m, *x, y - top, *color, *strength);
        }
        let a = cv.px.iter().map(|p| (p >> 24) as u8).collect();
        Piece { rgba: Some(cv.px), whole: true, ..Piece::new(dev, Mask { w, h, a }, COLORREF(0), alpha, gap_after) }
    }

    /// The piece's masks with their colours.
    pub(super) fn layers(&self) -> impl Iterator<Item = (&Mask, COLORREF)> {
        std::iter::once((&self.m, self.color)).chain(self.second.as_ref().map(|(m, c)| (m, *c)))
    }

    /// The same piece in two colours: `first` before column (or row) `at`, `second` from it on.
    pub(super) fn split(dev: Option<usize>, m: Mask, at: i32, rows: bool, colors: (COLORREF, COLORREF), alpha: u32, gap_after: i32) -> Self {
        if colors.0 == colors.1 {
            return Piece::new(dev, m, colors.0, alpha, gap_after);
        }
        let (a, b) = split_mask(&m, at, rows);
        Piece { dev, m: a, color: colors.0, alpha, gap_after, second: Some((b, colors.1)), glow: false, rgba: None, whole: false }
    }
}

/// Ring style: a `d` square with the ring (only the part above `percent`, faint) and `icon` in its
/// middle, and a second with the ring's part filled clockwise from the top up to `percent`.
#[cfg(test)]
pub(super) fn ring_masks(icon: &Mask, d: i32, thick: f32, percent: i32) -> (Mask, Mask) {
    ring_masks_with(icon, d, thick, percent.clamp(0, 100) as f32 / 100.0, 0.0, 1.0)
}

/// The icon stays on whole pixels (placed by its ink, since glyphs sit off-centre in their font
/// cell); the ring is centred on that same ink to a fraction of a pixel. Shared with the bolt so
/// both land on the same centre.
pub(super) fn ring_geometry(icon: &Mask, d: i32) -> (f32, f32, i32, i32) {
    let (mut x0, mut y0, mut x1, mut y1) = (icon.w, icon.h, -1, -1);
    for yy in 0..icon.h {
        for xx in 0..icon.w {
            if icon.a[(yy * icon.w + xx) as usize] > 8 {
                (x0, y0, x1, y1) = (x0.min(xx), y0.min(yy), x1.max(xx), y1.max(yy));
            }
        }
    }
    let half = d as f32 / 2.0;
    let (mx, my) = if x1 >= x0 { ((x0 + x1 + 1) as f32 / 2.0, (y0 + y1 + 1) as f32 / 2.0) } else { (icon.w as f32 / 2.0, icon.h as f32 / 2.0) };
    let (ox, oy) = ((half - mx).round() as i32, (half - my).round() as i32);
    (ox as f32 + mx, oy as f32 + my, ox, oy)
}

/// A card opened by hover always closes when the mouse leaves. A clicked card does too, unless its
/// setting asks for the Control Center behaviour (it then waits for a click elsewhere).
pub(super) fn closes_when_away(pinned: bool, mode: settings::CardDismiss) -> bool {
    !pinned || mode == settings::CardDismiss::Away
}

/// Map a battery level onto the part of the circle that is still visible after the top `gap` is
/// opened: 87% means 87% of the *remaining* ring, not 87% of the whole circle.
pub(super) fn ring_fill_fraction(level: f32, gap: f32) -> f32 {
    let gap = gap.clamp(0.0, 0.5);
    gap / 2.0 + level.clamp(0.0, 1.0) * (1.0 - gap)
}

/// The same ring, with `frac` of the circle filled and `gap` (a fraction of the circle, centred on
/// the top) removed. The ends of the *filled* arc get round caps, so opening it looks like the arc
/// is being pushed apart rather than cut off. `base_mul` fades the faint unfilled remainder out
/// while on power, so a 30% device does not keep looking like a whole circle.
pub(super) fn ring_masks_with(icon: &Mask, d: i32, thick: f32, frac: f32, gap: f32, base_mul: f32) -> (Mask, Mask) {
    let n = (d * d).max(0) as usize;
    let (mut base, mut arc) = (vec![0u8; n], vec![0u8; n]);
    let (cx, cy, ox, oy) = ring_geometry(icon, d);
    // Every ring the same size; half a pixel of room for its centre to move.
    let half = d as f32 / 2.0;
    let ro = half - 1.0;
    let ri = ro - thick;
    let frac = frac.clamp(0.0, 1.0);
    let gap = gap.clamp(0.0, 0.5);
    for y in 0..d {
        for x in 0..d {
            let (dx, dy) = (x as f32 + 0.5 - cx, y as f32 + 0.5 - cy);
            let r = (dx * dx + dy * dy).sqrt();
            let cover = (ro - r + 0.5).clamp(0.0, 1.0) * (r - ri + 0.5).clamp(0.0, 1.0);
            if cover <= 0.0 {
                continue;
            }
            // 0 at the top, growing clockwise.
            let mut turn = dx.atan2(-dy) / std::f32::consts::TAU;
            if turn < 0.0 {
                turn += 1.0;
            }
            if gap > 0.0 && (turn < gap / 2.0 || turn > 1.0 - gap / 2.0) {
                continue; // the top segment moves aside
            }
            let i = (y * d + x) as usize;
            if turn <= frac && frac > 0.0 {
                arc[i] = (cover * 255.0) as u8;
            } else {
                base[i] = (cover * 255.0 * 0.28 * base_mul.clamp(0.0, 1.0)) as u8;
            }
        }
    }
    if gap > 0.0 && frac > gap / 2.0 {
        // Round caps only where the filled arc actually begins and ends. A cap at the left end of
        // the gap would put bright pixels on the unfilled side of a 30% ring.
        let (rm, cap) = ((ro + ri) / 2.0, (thick / 2.0).max(0.5));
        let last = frac.min(1.0 - gap / 2.0);
        for turn in [gap / 2.0, last] {
            let a = turn * std::f32::consts::TAU;
            let (ex, ey) = (cx + a.sin() * rm, cy - a.cos() * rm);
            for y in 0..d {
                for x in 0..d {
                    let dist = ((x as f32 + 0.5 - ex).powi(2) + (y as f32 + 0.5 - ey).powi(2)).sqrt();
                    let cover = (cap - dist + 0.5).clamp(0.0, 1.0);
                    if cover > 0.0 {
                        let i = (y * d + x) as usize;
                        arc[i] = arc[i].max((cover * 255.0) as u8);
                    }
                }
            }
        }
    }
    for yy in 0..icon.h {
        for xx in 0..icon.w {
            let (tx, ty) = (ox + xx, oy + yy);
            if (0..d).contains(&tx) && (0..d).contains(&ty) {
                let i = (ty * d + tx) as usize;
                base[i] = base[i].max(icon.a[(yy * icon.w + xx) as usize]);
            }
        }
    }
    (Mask { w: d, h: d, a: base }, Mask { w: d, h: d, a: arc })
}

/// The solid charging bolt in the gap at the top of a ring. It uses the ring's own centre and the
/// same angle as the removed arc, so it lands exactly in the opening; `open` fades it in / out.
pub(super) fn ring_bolt_mask(icon: &Mask, d: i32, thick: f32, gap: f32, open: f32) -> Mask {
    let size = ((d as f32 * 0.30).round() as i32).max(5);
    let drawn = bolt_mask(size);
    // The bolt is slanted, so its font-free polygon is not centred in its cell. Crop to the ink
    // and centre *that*, otherwise it looks shifted to one side of the gap.
    let (mut bx0, mut by0, mut bx1, mut by1) = (size, size, -1, -1);
    for y in 0..size {
        for x in 0..size {
            if drawn.a[(y * size + x) as usize] > 8 {
                (bx0, by0, bx1, by1) = (bx0.min(x), by0.min(y), bx1.max(x), by1.max(y));
            }
        }
    }
    let raw = if bx1 >= bx0 {
        let (w, h) = (bx1 - bx0 + 1, by1 - by0 + 1);
        let mut a = Vec::with_capacity((w * h) as usize);
        for y in by0..=by1 {
            a.extend_from_slice(&drawn.a[(y * size + bx0) as usize..=(y * size + bx1) as usize]);
        }
        Mask { w, h, a }
    } else {
        return Mask { w: d, h: d, a: vec![0; (d * d).max(0) as usize] };
    };
    let mut a = vec![0u8; (d * d).max(0) as usize];
    let (cx, cy, _, _) = ring_geometry(icon, d);
    let rm = (d as f32 / 2.0 - 1.0) - thick / 2.0;
    // Middle of the removed segment, then centre the bolt's ink there on x and y.
    let gy = cy - rm * (gap * std::f32::consts::PI).cos() - (d as f32 * 0.07).round() - 1.0;
    let x0 = (cx - raw.w as f32 / 2.0).round() as i32;
    // One pixel above the cell is allowed: the top of the bolt is its thinnest tip, so clipping
    // that row is what actually lifts the visible bolt by 1 px at 100% DPI (where a plain 0 clamp
    // kept it pinned to the top edge).
    let y0 = (gy - raw.h as f32 / 2.0).round().clamp(-1.0, (d - raw.h) as f32) as i32;
    for yy in 0..raw.h {
        for xx in 0..raw.w {
            let (tx, ty) = (x0 + xx, y0 + yy);
            if tx < 0 || ty < 0 || tx >= d || ty >= d {
                continue;
            }
            a[(ty * d + tx) as usize] = (raw.a[(yy * raw.w + xx) as usize] as f32 * open).round().clamp(0.0, 255.0) as u8;
        }
    }
    Mask { w: d, h: d, a }
}

/// The soft glow around a piece ("Glowing icon"): `m` blurred both ways by `r` and made brighter.
/// It is `2 r` wider and higher than `m`.
pub(super) fn glow_mask(m: &Mask, r: i32) -> Mask {
    let g = blur_mask(&blur_mask(m, r, true), r, false);
    Mask { w: g.w, h: g.h, a: g.a.into_iter().map(|v| (v as u32 * 2).min(255) as u8).collect() }
}

/// Charging animation: a band of `color` light passing over `from..to` (along x, or y when
/// `vertical`) of what is drawn in `cv`, `t` (0 to 1) of the way.
pub(super) fn charge_sweep(cv: &mut Canvas, from: i32, to: i32, vertical: bool, color: COLORREF, t: f32) {
    let band = ((to - from) as f32 * 0.35).max(6.0);
    let pos = from as f32 - band + (to - from) as f32 * t + 2.0 * band * t;
    let (r, g, b) = split(color);
    let (w, h) = (cv.w, cv.h);
    for y in 0..h {
        for x in 0..w {
            let along = if vertical { y } else { x };
            if along < from || along >= to {
                continue;
            }
            let d = (along as f32 + 0.5 - pos) / band;
            let f = (-d * d).exp() * 0.85;
            if f < 0.02 {
                continue;
            }
            let p = &mut cv.px[(y * w + x) as usize];
            let a = (*p >> 24) & 0xFF;
            if a < 8 {
                continue;
            }
            let mix = |cur: u32, tint: u8| ((cur as f32) * (1.0 - f) + (tint as u32 * a / 255) as f32 * f).round().min(a as f32) as u32;
            *p = a << 24 | mix((*p >> 16) & 0xFF, r) << 16 | mix((*p >> 8) & 0xFF, g) << 8 | mix(*p & 0xFF, b);
        }
    }
}

/// Two masks of `m`'s size: the ink before column (or row) `at`, and the ink from it on.
pub(super) fn split_mask(m: &Mask, at: i32, rows: bool) -> (Mask, Mask) {
    let mut a = m.a.clone();
    let mut b = m.a.clone();
    for y in 0..m.h {
        for x in 0..m.w {
            let i = (y * m.w + x) as usize;
            if (if rows { y } else { x }) < at {
                b[i] = 0;
            } else {
                a[i] = 0;
            }
        }
    }
    (Mask { w: m.w, h: m.h, a }, Mask { w: m.w, h: m.h, a: b })
}

/// Every font the strip and the card draw with, for one DPI scale (creating a font and checking
/// its face costs a device context each time, so they are made once, not per render).
pub(super) struct Fonts {
    pub(super) scale: f32,
    pub(super) text_size: u32,
    pub(super) text_bold: bool,
    pub(super) icons: HFONT,
    pub(super) bolt: HFONT,
    pub(super) text: HFONT,
    /// The network speeds: the strip's text a little smaller, so the block stays in proportion.
    pub(super) speed: HFONT,
    pub(super) badge: HFONT,
    pub(super) caption: HFONT,
    pub(super) badge_icon: HFONT,
    pub(super) card_icon: HFONT,
    pub(super) card_name: HFONT,
    pub(super) card_big: HFONT,
    pub(super) card_small: HFONT,
}

impl Fonts {
    pub(super) fn new(s: f32, text_size: u32, text_bold: bool) -> Self {
        let px = |v: f32| (v * s).round() as i32;
        let size = if text_size == 0 { TEXT_SIZE_DEFAULT } else { text_size };
        let weight = if text_bold { 700 } else { 400 };
        let fallback_px = px(size.saturating_sub(1).max(8) as f32);
        Fonts {
            scale: s,
            text_size,
            text_bold,
            icons: make_font(px(16.0), 400, "Segoe Fluent Icons", "Segoe MDL2 Assets", 0),
            bolt: make_font(px(11.0), 400, "Segoe Fluent Icons", "Segoe MDL2 Assets", 0),
            text: make_font(px(size as f32), weight, "Segoe UI Variable Text", "Segoe UI", fallback_px),
            speed: make_font(px(size as f32 * 0.8), weight, "Segoe UI Variable Text", "Segoe UI", px(size as f32 * 0.8)),
            badge: make_font(px(9.0), 600, "Segoe UI Variable Text", "Segoe UI", px(8.0)),
            caption: make_font(px(8.0), 700, "Segoe UI Variable Small", "Segoe UI", px(8.0)),
            badge_icon: make_font(px(10.0), 400, "Segoe Fluent Icons", "Segoe MDL2 Assets", 0),
            card_icon: make_font(px(16.0), 400, "Segoe Fluent Icons", "Segoe MDL2 Assets", 0),
            card_name: make_font(px(15.0), 600, "Segoe UI Variable Text", "Segoe UI", 0),
            card_big: make_font(px(30.0), 600, "Segoe UI Variable Display", "Segoe UI", 0),
            card_small: make_font(px(12.0), 400, "Segoe UI Variable Text", "Segoe UI", 0),
        }
    }
}

impl Drop for Fonts {
    fn drop(&mut self) {
        forget_masks();
        for f in [self.icons, self.bolt, self.text, self.speed, self.badge, self.caption, self.badge_icon, self.card_icon, self.card_name, self.card_big, self.card_small] {
            unsafe {
                let _ = DeleteObject(HGDIOBJ(f.0));
            }
        }
    }
}


impl App {
    /// Creates the fonts for the current DPI scale when there are none yet or the scale changed.
    pub(super) fn ensure_fonts(&mut self) {
        let s = self.scale();
        if self.fonts.as_ref().map(|f| (f.scale, f.text_size, f.text_bold)) != Some((s, self.text_size, self.text_bold)) {
            self.fonts = Some(Fonts::new(s, self.text_size, self.text_bold));
        }
    }

    /// Device `i` of the strip (connected devices in strip order), without copying the list.
    pub(super) fn visible_at(&self, i: usize) -> Option<&DeviceStatus> {
        self.order.iter().filter_map(|k| self.devices.get(k)).map(|t| &t.status).filter(|s| s.connected && !self.pool_hidden.contains(&s.key)).nth(i)
    }

    pub(super) fn scale(&self) -> f32 {
        let dpi = unsafe { GetDpiForWindow(self.taskbar) };
        if dpi == 0 { 1.0 } else { dpi as f32 / 96.0 }
    }

    /// Connected devices shown on the taskbar ("Show on the taskbar" not turned off).
    pub(super) fn visible(&self) -> Vec<DeviceStatus> {
        self.connected().into_iter().filter(|s| !self.hidden.contains(&s.key)).collect()
    }

    /// Every connected device, hidden ones too (the right-click menu lists them all).
    pub(super) fn connected(&self) -> Vec<DeviceStatus> {
        self.order.iter().filter_map(|k| self.devices.get(k)).map(|t| t.status.clone()).filter(|s| s.connected).collect()
    }

    /// Renders the strip and hands it to the layered window.
    pub(super) fn paint(&mut self) {
        if self.badge_at.is_some_and(|(at, _)| at.elapsed().as_secs_f32() * 1000.0 >= BADGE_MS) {
            self.badge_at = None;
        }
        if self.crowded && !self.fallback {
            self.sync_tray();
        }
        if self.fallback {
            self.sync_tray();
            // Nothing is drawn: the animation frames stop once their time is up.
            self.sync_ring_charge_timer();
            return;
        }
        if self.strip.0.is_null() {
            return;
        }
        self.painted_for = self.render_target();
        // What no shown widget has is left out; each widget then leaves out its own hidden ones.
        let mut hidden = (!self.primary_hidden).then(|| self.hidden.clone());
        for (_, strip) in self.mirrors.clone() {
            let own = if self.own_layout(strip) { self.layout_of(strip).look.hidden } else { self.hidden.clone() };
            hidden = Some(match hidden {
                Some(h) => h.intersection(&own).cloned().collect(),
                None => own,
            });
        }
        self.pool_hidden = hidden.unwrap_or_else(|| self.hidden.clone());
        let devices: Vec<DeviceStatus> = self.connected().into_iter().filter(|s| !self.pool_hidden.contains(&s.key)).collect();
        let items = self.strip_items(&devices);
        if std::mem::take(&mut self.reordered) {
            self.mv.reordered = true;
            for v in self.views.values_mut() {
                v.reordered = true;
            }
        }
        // The main taskbar's widget.
        let target = self.bar_target(self.taskbar);
        let mut mv = std::mem::take(&mut self.mv);
        let before = mv.size;
        let list = self.widget_items(&items, &self.hidden);
        self.render(&mut mv, list, target, self.strip);
        let resized = before != mv.size;
        self.mv = mv;
        if !self.popping(self.strip) {
            self.push(self.strip);
        }
        // Every copy on another monitor: rendered for its own taskbar.
        let copies: Vec<(HWND, HWND)> = self.mirrors.iter().chain(self.parked.iter()).copied().collect();
        let sensors = self.sensor_strips.clone();
        self.views.retain(|k, _| copies.iter().chain(sensors.iter()).any(|c| c.1.0 as isize == *k));
        let mut grown = Vec::new();
        for (bar, strip) in copies {
            let key = strip.0 as isize;
            let own = self.own_layout(strip);
            let mut v = self.views.remove(&key).unwrap_or_default();
            let before = v.size;
            let mut target = self.bar_target(bar);
            if own {
                // Its own place and order ("Mirror other widgets" off).
                if v.lay.is_none() {
                    v.lay = Some(load_layout(bar, &self.main_look()).unwrap_or_else(|| self.main_layout()));
                }
                let lay = v.lay.clone().unwrap_or_default();
                target.shift_y = lay.offset_y as f32;
                let mut order = self.order.clone();
                settings::apply_order(&mut order, &lay.order);
                let mut list = self.widget_items(&items, &lay.look.hidden);
                list.sort_by_key(|it| order.iter().position(|k| *k == it.key).unwrap_or(usize::MAX));
                self.with_look(&lay.look, |a| a.render(&mut v, list, target, strip));
            } else {
                v.lay = None;
                let list = self.widget_items(&items, &self.hidden);
                self.render(&mut v, list, target, strip);
            }
            let resized = before != v.size;
            self.views.insert(key, v);
            // A new size: its placement below gives it the image together with its new place.
            if resized && self.mirrors.iter().any(|m| m.1 == strip) {
                grown.push(strip);
            } else if !self.popping(strip) {
                self.push(strip);
            }
        }
        self.paint_sensors();
        self.sync_slide_timer();
        self.sync_charge_timer();
        self.prune_ring_charge();
        self.sync_ring_charge_timer();
        self.sync_badge_timer();
        let animating = self.drag.is_some() || self.sliding() || !self.presence.is_empty() || self.y_glide.is_some() || self.charging_shown() || self.ring_charge_animating() || self.levels_changing() || self.appearing() || self.badge_at.is_some();
        if resized || !animating {
            self.last_place.2 = -1; // force a reposition with the new width
            self.place();
        }
        // The copies keep their left edge when their width changes: move them too, so their right
        // edge stays next to the clock (not only at the next timer tick).
        for i in 0..self.mirrors.len() {
            if !animating || grown.contains(&self.mirrors[i].1) {
                self.place_mirror_at(i);
            }
        }
        // A devices' widget that changed size moves the sensors' one beside it at once.
        if (resized || !grown.is_empty()) && self.drag.is_none() {
            for (bar, strip) in self.sensor_strips.clone() {
                self.place_widget(bar, strip);
            }
        }
    }

    /// The items of one widget: all but its hidden devices, and the "no devices found" glyph
    /// when that leaves none.
    pub(super) fn widget_items(&self, items: &[Item], hidden: &HashSet<String>) -> Vec<Item> {
        let mut list: Vec<Item> = items.iter().filter(|it| it.dev.is_none() || !hidden.contains(&it.key)).cloned().collect();
        if self.loaded && !self.hide_empty && list.iter().all(|it| it.dev.is_none() && it.key != NONE_KEY) {
            list.insert(0, Item { key: NONE_KEY.into(), dev: None, vis: None, f: 1.0, p: 1.0 });
        }
        list
    }

    /// The sensors the widget on `bar` shows, in its order.
    pub(super) fn sensor_list(&self, bar: HWND) -> Vec<DeviceStatus> {
        let look = self.look_for_bar(bar);
        let list = self.sensors.iter().map(|s| &s.status).filter(|s| look.sensor_enabled(s) && !look.hidden.contains(&s.key)).cloned().collect();
        sensor_rows(list, &self.sensor_layout(bar).order, look.ring)
    }

    /// Device `i` of the widget in `strip` (its hit ranges count that way).
    pub(super) fn strip_device(&self, strip: HWND, i: usize) -> Option<DeviceStatus> {
        if self.is_sensor(strip) { self.sensor_list(self.bar_of(strip)).into_iter().nth(i) } else { self.visible_at(i).cloned() }
    }

    /// Renders the sensors' widgets, each for its own taskbar and in that taskbar's look.
    pub(super) fn paint_sensors(&mut self) {
        for (bar, strip) in self.sensor_strips.clone() {
            let want = self.sensor_list(bar).into_iter().map(|d| (d.key.clone(), Some(d))).collect();
            let key = strip.0 as isize;
            let mut v = self.views.remove(&key).unwrap_or_default();
            let before = v.size;
            let items = arrive_and_leave(&mut v.shown, &mut v.presence, want);
            if items.is_empty() {
                // Turned off or all hidden: the last one has popped out.
                v.px.clear();
                v.hits.clear();
                v.size = SIZE::default();
                if unsafe { IsWindowVisible(strip).as_bool() } {
                    if self.tip_on == strip {
                        self.hide_tip();
                    }
                    unsafe {
                        let _ = ShowWindow(strip, SW_HIDE);
                    }
                }
            } else {
                let mut target = self.bar_target(bar);
                target.shift_y = self.sensor_layout(bar).offset_y as f32;
                let look = self.look_for_bar(bar);
                self.with_look(&look, |a| a.render(&mut v, items, target, strip));
            }
            let resized = before != v.size;
            self.views.insert(key, v);
            // A new size: its placement gives it the image together with its new place.
            if !resized && !self.popping(strip) {
                self.push(strip);
            } else if self.drag.is_none() {
                self.place_widget(bar, strip);
            }
        }
        self.sync_slide_timer();
        self.sync_ring_charge_timer();
    }

    /// Some sensor is appearing or leaving.
    pub(super) fn appearing(&self) -> bool {
        self.views.values().any(|v| !v.presence.is_empty())
    }

    pub(super) fn requested_sources(&self) -> Sources {
        if self.icons_mode {
            return Sources::default();
        }
        let mut sources = self.sensor_sources;
        if !self.mirroring {
            for &(bar, _) in self.mirrors.iter().chain(self.parked.iter()) {
                let other = self.look_for_bar(bar).sources;
                sources.loads |= other.loads;
                sources.cpu_temp |= other.cpu_temp;
                sources.gpu_temp |= other.gpu_temp;
                sources.net |= other.net;
            }
        }
        sources
    }

    /// Reads the sensors while some widget shows them.
    pub(super) fn sync_sensor_thread(&mut self) {
        let sources = self.requested_sources();
        batteryhub::sysmon::set_enabled(sources);
        if !sources.net {
            self.net_log.clear();
        }
        if !sources.any() {
            self.sensors.clear();
            self.sensor_log.clear();
        }
    }

    /// Keeps a sensors' widget on every taskbar that shows the sensors.
    pub(super) fn sync_sensor_strips(&mut self) {
        if MENU_OPEN.load(std::sync::atomic::Ordering::Relaxed) {
            return;
        }
        let mut bars: Vec<HWND> = Vec::new();
        if !self.fallback && !self.strip.0.is_null() {
            if !self.primary_hidden {
                bars.push(self.taskbar);
            }
            bars.extend(self.mirrors.iter().map(|m| m.0));
            // One turned off stays until its sensors have popped out.
            bars.retain(|&b| {
                self.look_for_bar(b).sources.any() || self.sensor_strips.iter().any(|m| m.0 == b && self.view(m.1).is_some_and(|v| !v.shown.is_empty()))
            });
        }
        // On the main taskbar a child of it, like the devices' widget: it goes behind a game with
        // the taskbar and comes back with it. As a window of its own it flashed over the game and
        // stayed away when the taskbar came up. A segmented taskbar would cut a child off. On the
        // others only while they hide themselves, like the devices' copies there.
        let (taskbar, popup, hides) = (self.taskbar, self.strip_popup, taskbar_autohides());
        let child = |bar: HWND| (if bar == taskbar { !popup } else { hides }) && !segmented(bar);
        for (bar, strip) in std::mem::take(&mut self.sensor_strips) {
            if bars.contains(&bar) && (strip_on(bar, strip, child(bar)) || (strip_on(bar, strip, true) && slid_away(bar))) {
                self.sensor_strips.push((bar, strip));
            } else {
                self.drop_sensor_strip(strip);
            }
        }
        let mut added = false;
        for bar in bars {
            if !self.sensor_strips.iter().any(|m| m.0 == bar)
                && let Some(strip) = (if child(bar) { create_strip(bar) } else { create_copy(bar) })
            {
                self.sensor_strips.push((bar, strip));
                added = true;
            }
        }
        self.sync_sensor_thread();
        if added {
            self.paint_sensors();
        }
        for (bar, strip) in self.sensor_strips.clone() {
            self.place_widget(bar, strip);
        }
    }

    pub(super) fn drop_sensor_strip(&mut self, strip: HWND) {
        if self.tip_on == strip || self.card_pinned.as_ref().is_some_and(|p| p.1 == strip) {
            self.hide_tip();
        }
        self.mirror_in.retain(|(h, _, _)| *h != strip);
        self.mirror_glides.borrow_mut().retain(|g| g.0 != strip);
        self.views.remove(&(strip.0 as isize));
        self.squeezed.borrow_mut().remove(&(strip.0 as isize));
        if is_our_strip(strip) {
            unsafe {
                let _ = DestroyWindow(strip);
            }
        }
    }

    /// DPI scale, orientation and size of the taskbar `bar` (what its widget is rendered for).
    pub(super) fn bar_target(&self, bar: HWND) -> Target {
        let dpi = unsafe { GetDpiForWindow(bar) };
        let s = if dpi == 0 { 1.0 } else { dpi as f32 / 96.0 };
        let mut c = RECT::default();
        unsafe {
            let _ = GetClientRect(bar, &mut c);
        }
        let (w, h) = (c.right - c.left, c.bottom - c.top);
        let vertical = if bar == self.taskbar { self.vertical } else { h > w };
        Target { s, vertical, extent: if vertical { w } else { h }, shift_y: self.shown_offset_y() }
    }

    /// The fonts of the strip (icons, bolt, text, connection icon, and the smaller speeds' text)
    /// for DPI scale `s`.
    pub(super) fn strip_fonts(&mut self, s: f32) -> (HFONT, HFONT, HFONT, HFONT, HFONT, HFONT) {
        let all = |f: &Fonts| (f.icons, f.bolt, f.text, f.badge_icon, f.caption, f.speed);
        if s == self.scale() {
            self.ensure_fonts();
            return self.fonts.as_ref().map(all).unwrap_or_default();
        }
        self.fonts_more.retain(|f| f.text_size == self.text_size && f.text_bold == self.text_bold);
        if !self.fonts_more.iter().any(|f| f.scale == s) {
            if self.fonts_more.len() >= 4 {
                self.fonts_more.remove(0);
            }
            self.fonts_more.push(Fonts::new(s, self.text_size, self.text_bold));
        }
        self.fonts_more.iter().find(|f| f.scale == s).map(all).unwrap_or_default()
    }

    /// Icon font of the ring style for DPI scale `s` (kept per scale).
    pub(super) fn ring_font(&mut self, s: f32) -> HFONT {
        if let Some(&(_, f)) = self.ring_fonts.iter().find(|(k, _)| *k == s) {
            return f;
        }
        let f = make_font((13.0 * s).round() as i32, 400, "Segoe Fluent Icons", "Segoe MDL2 Assets", 0);
        self.ring_fonts.push((s, f));
        f
    }

    /// The mask of the level `text` (of the value `value`), its changed digits sliding in.
    pub(super) fn level_mask(&mut self, id: &str, text: &str, value: i32, font: HFONT, light: bool) -> Mask {
        let now = Instant::now();
        let c = self.digits.entry(id.to_string()).or_insert_with(|| Change { from: text.into(), to: text.into(), up: false, at: now });
        // The value is kept beside the text: whether it went up.
        let last = self.digit_values.insert(id.to_string(), value).unwrap_or(value);
        if c.to != text {
            c.up = value >= last;
            c.from = std::mem::replace(&mut c.to, text.into());
            c.at = now;
        }
        let new = mask(text, font, light);
        if !c.going(now) {
            return new;
        }
        let (from, up, p) = (c.from.clone(), c.up, c.progress(now));
        slide_mask(&mask(&from, font, light), &new, up, p)
    }

    /// Some level is still on its way to a new value.
    pub(super) fn levels_changing(&self) -> bool {
        let now = Instant::now();
        self.digits.values().any(|c| c.going(now)) || self.rings.values().any(|c| c.going(now))
    }

    /// No device's level or ring is on its way.
    pub(super) fn only_sensors_moving(&self) -> bool {
        let now = Instant::now();
        self.ring_charge.is_empty() && only_sensors_move(&self.digits, now) && only_sensors_move(&self.rings, now)
    }

    /// One frame of levels on their way. The sensors change every two seconds: while only theirs
    /// are moving, only their widgets are drawn again.
    pub(super) fn paint_levels(&mut self) {
        self.level_frame = true;
        if self.only_sensors_moving() {
            self.paint_sensors();
        } else {
            self.paint();
        }
        self.level_frame = false;
    }

    pub(super) fn dev_look(&mut self, key: &str) -> DevLook {
        if self.level_frame
            && let Some(l) = self.dev_looks.get(key)
        {
            return l.clone();
        }
        let l = DevLook {
            threshold: settings::threshold(SETTINGS_KEY, key),
            red_icon: settings::red_icon(SETTINGS_KEY, key),
            glow: settings::glow(SETTINGS_KEY, key),
            color: settings::icon_color(SETTINGS_KEY, key),
            icon: settings::icon_file(SETTINGS_KEY, key),
            buds: settings::buds_style(SETTINGS_KEY, key),
        };
        self.dev_looks.insert(key.to_string(), l.clone());
        l
    }

    /// The pieces of every item (icon, level, bolt) drawn for DPI scale `s`.
    /// Earbuds with both buds out in a layout of the device menu: the layers of their one picture.
    /// `colors` = (normal, icon's own); `low` per bud. In ring style: a ring for each bud.
    pub(super) fn buds_layers(
        &mut self,
        d: &DeviceStatus,
        style: settings::BudsStyle,
        low: (bool, bool),
        band: [Option<COLORREF>; 2],
        own: COLORREF,
        s: f32,
    ) -> Vec<BudsLayer> {
        use settings::BudsStyle;
        let Some(b) = d.buds else { return Vec::new() };
        let px = |v: f32| (v * s).round() as i32;
        let light = self.light;
        let fg = if light { rgb(0, 0, 0) } else { rgb(255, 255, 255) };
        let red = ui::low_color(light);
        let (icons, _, text, _, _, _) = self.strip_fonts(s);
        // In ring style "apart" is a ring for each bud; the bar layouts look as they are named.
        let ring = self.ring && style == BudsStyle::Apart;
        let font = if ring { self.ring_font(s) } else { icons };
        let full = device_icon(d, font, light);
        let sides = [("L", b.left, b.left_charging, low.0), ("R", b.right, b.right_charging, low.1)];
        // "Colour by level" decides when it is on; otherwise red when low.
        let level_tint = |n: usize, low: bool, normal: COLORREF| band[n].unwrap_or(if low { red } else { normal });
        let bar_color = |n: usize, level: i32, low: bool| {
            if let Some(c) = band[n] {
                c
            } else if low {
                red
            } else if level <= 30 {
                if light { rgb(190, 130, 0) } else { rgb(255, 205, 60) }
            } else {
                ui::charging_color(light)
            }
        };
        let mut out: Vec<BudsLayer> = Vec::new();
        let mut x = 0;
        if ring {
            for (n, &(name, level, charging, low)) in sides.iter().enumerate() {
                let dpx = px(28.0);
                let fill = ring_step(&mut self.rings, &format!("{}/{name}", d.key), level as f32 / 100.0, Instant::now());
                let (base, arc) = ring_masks_with(&half_mask(&full, n == 1), dpx, (2.5 * s).max(2.0), ring_fill_fraction(fill, 0.0), 0.0, 1.0);
                let arc_color = if charging { ui::charging_color(light) } else { level_tint(n, low, own) };
                out.push((base, x, -dpx / 2, if low { red } else { own }, 255));
                out.push((arc, x, -dpx / 2, arc_color, 255));
                x += dpx + px(3.0);
                if self.ring_percent {
                    let m = self.level_mask(&format!("{}/{name}", d.key), &format!("{level}%"), level, text, light);
                    let w = m.w;
                    out.push((m.clone(), x, -m.h / 2, level_tint(n, low, fg), 255));
                    x += w + px(5.0);
                }
            }
            return out;
        }
        if style == BudsStyle::Lines {
            let icon_color = if low.0 || low.1 { red } else { own };
            out.push((full.clone(), 0, -full.h / 2, icon_color, 255));
            x = full.w + px(5.0);
            let letters = sides.map(|l| mask(&tr(l.0), text, light));
            let levels = sides.map(|l| self.level_mask(&format!("{}/{}n", d.key, l.0), &l.1.to_string(), l.1, text, light));
            let (letter_w, level_w) = (letters[0].w.max(letters[1].w), levels[0].w.max(levels[1].w));
            let row = letters.iter().chain(&levels).map(|m| m.h).max().unwrap_or(0);
            let (bar_x, bar_w, bar_h) = (x + letter_w + px(5.0), px(24.0), px(3.0).max(2));
            for (n, ((letter, level_text), &(_, level, _, low))) in letters.into_iter().zip(levels).zip(&sides).enumerate() {
                let middle = if n == 0 { -(row / 2 + px(1.0)) } else { row - row / 2 + px(1.0) };
                let level_x = bar_x + bar_w + px(5.0) + level_w - level_text.w;
                out.push((letter.clone(), x, middle - letter.h / 2, fg, 170));
                out.push((bar_mask(bar_w, bar_h), bar_x, middle - bar_h / 2, fg, 70));
                out.push((bar_mask((bar_w * level / 100).max(bar_h), bar_h), bar_x, middle - bar_h / 2, bar_color(n, level, low), 255));
                out.push((level_text.clone(), level_x, middle - level_text.h / 2, level_tint(n, low, fg), 255));
            }
            return out;
        }
        for (n, &(name, level, _, low)) in sides.iter().enumerate() {
            let icon = half_mask(&full, n == 1);
            let icon_w = icon.w;
            out.push((icon, x, -full.h / 2, if low { red } else { own }, 255));
            x += icon_w + px(3.0);
            let m = self.level_mask(&format!("{}/{name}", d.key), &format!("{level}%"), level, text, light);
            let (w, h) = (m.w, m.h);
            if style == BudsStyle::Bars {
                let (bar_h, gap) = (px(3.0).max(2), px(3.0));
                let top = -(h + gap + bar_h) / 2;
                out.push((m, x, top, level_tint(n, low, fg), 255));
                out.push((bar_mask(w, bar_h), x, top + h + gap, fg, 70));
                out.push((bar_mask((w * level / 100).max(bar_h), bar_h), x, top + h + gap, bar_color(n, level, low), 255));
            } else {
                out.push((m, x, -h / 2, level_tint(n, low, fg), 255));
            }
            x += w + px(8.0);
        }
        out
    }

    pub(super) fn pieces(&mut self, items: &[Item], s: f32, vertical: bool) -> Vec<Piece> {
        let px = |v: f32| (v * s).round() as i32;
        let light = self.light;
        // Same colours, fonts and spacing as the original C++ widget.
        let fg = if light { rgb(0, 0, 0) } else { rgb(255, 255, 255) };
        let red = ui::low_color(light);
        let (icons, bolt, text, badge_icon_font, caption_font, speed_font) = self.strip_fonts(s);
        // Two devices of one kind look alike: each gets a few letters of its name (#1026). Not in the
        // ring style, where there is no room inside the ring, nor on a vertical taskbar.
        let captions = if self.captions_off || self.ring || vertical { HashMap::new() } else { item_captions(items) };
        // The drops are drawn for a short while after the menu toggle even when they are being
        // turned off, so they fade out instead of vanishing in one frame. A fade never scales or
        // blurs the tiny mark (which made it disappear in earlier builds).
        let badge_step = self.badge_at.map(|(at, showing)| badge_progress(at.elapsed().as_secs_f32() * 1000.0, showing));
        let badge_fade = if self.connection_icons {
            badge_step.unwrap_or(1.0)
        } else {
            badge_step.unwrap_or(0.0)
        };
        // Ring style: the icon a size between the strip's icons and the bolt, to fit inside the ring.
        let ring_font = if self.ring { self.ring_font(s) } else { bolt };
        let mut pieces: Vec<Piece> = Vec::new();
        for (i, it) in items.iter().enumerate() {
            let Some(d) = &it.dev else {
                if it.key == REFRESH_KEY {
                    // Refresh started from the menu: a small refresh glyph until it finishes.
                    pieces.push(Piece::new(Some(i), mask("\u{E72C}", bolt, light), fg, 170, 0));
                } else {
                    // Battery-unknown glyph, so there is always something to right-click.
                    pieces.push(Piece::new(Some(i), mask("\u{E996}", icons, light), fg, 110, 0));
                }
                continue;
            };
            // "One percentage": earbuds are drawn as one device at the lower level (#881).
            let kept = self.dev_look(&d.key);
            let lowest = lowest_bud(d).filter(|_| kept.buds == settings::BudsStyle::Lowest);
            let d = lowest.as_ref().unwrap_or(d);
            let alpha = if d.asleep || d.awaiting_report { 120 } else { 255 };
            // Red at or below this device's own warning level (right-click menu, default 15%);
            // earbuds by each bud's own level. The icon too when the device's menu asks for it.
            // The system sensors have no battery: their percent is the load, never "low".
            let threshold = kept.threshold;
            let low = !d.is_system() && settings::is_low(d, threshold);
            let buds_low = settings::buds_low(d, threshold);
            let red_icon = kept.red_icon;
            let tint = |on: bool| if on { red } else { fg };
            // "Colour by level": a level (and a ring's arc) in its band's colour; the icon keeps its own.
            let bands = self.level_colors && !d.is_system();
            let band_tint = |band: Option<settings::LevelBand>, low: bool| match band.filter(|_| bands) {
                Some(b) => ui::band_color(b, light),
                None => tint(low),
            };
            // The icon in its own colour (menu: Icon colour), red over it when asked for.
            let own = settings::icon_rgb(kept.color, d.vid).map(|(r, g, b)| rgb(r, g, b)).unwrap_or(fg);
            let icon_tint = |on: bool| if red_icon && on { red } else { own };
            // Lightning bolt on power: green while charging, blue once it reached 100%.
            let bolt_color = ui::bolt_color(d, light);
            let mark = bolt_color.is_some();
            let glow = kept.glow;
            // Earbuds in a layout of their own (device menu). A vertical taskbar is too narrow.
            let style = if vertical || d.kind != DeviceKind::Earbuds { Default::default() } else { kept.buds };
            if style != settings::BudsStyle::Together && d.percent >= 0 && d.buds.is_some_and(|b| b.left >= 0 && b.right >= 0) {
                let (l, r) = settings::bud_bands(d, threshold).filter(|_| bands).unwrap_or_default();
                let band = [l, r].map(|b| b.map(|b| ui::band_color(b, light)));
                let layers = self.buds_layers(d, style, buds_low.unwrap_or((low, low)), band, own, s);
                let gap = if self.ring { px(4.0) } else if mark || badge_fade > 0.0 { px(2.0) } else { 0 };
                pieces.push(Piece::block(Some(i), &layers, alpha, gap));
                if badge_fade > 0.0 {
                    let a = (alpha as f32 * badge_fade).round() as u32;
                    if let Some(b) = badge_piece(Some(i), &d.via, &d.name, d.hw.map(|h| h.0), badge_icon_font, light, a, px(2.0)) {
                        pieces.push(b);
                    }
                }
                // In ring style a charging bud's ring is already green.
                if let Some(c) = bolt_color.filter(|_| !self.ring) {
                    pieces.push(Piece::new(Some(i), mask("\u{E945}", bolt, light), c, alpha, 0));
                }
                continue;
            }
            if d.kind == DeviceKind::Network {
                // Both speeds in one block, each behind its own arrow: upload above, download
                // below. It is one picture of its own, so the compact style leaves it as it is;
                // there the block is as tall as the other items' icon and level lines together.
                // A vertical taskbar has the compact style's two lines everywhere, so it reuses it.
                let compact = (vertical || self.compact) && !self.ring && !self.show_bar && !self.percent_off && items.len() > 1;
                let font = if compact { text } else { speed_font };
                let height = compact.then(|| {
                    let icon_h = mask(&DeviceKind::Mouse.glyph().to_string(), icons, light).h.max(8);
                    icon_h + 1 + mask("88%", text, light).h
                });
                // The arrows and the speed text share the icon colour, so "Icon colour" applies
                // to both of them at once.
                let mut piece = Piece::new(Some(i), speed_mask(&d.level_text, font, light, height), own, alpha, 0);
                piece.whole = true;
                pieces.push(piece);
                continue;
            }
            if self.ring && d.percent < 0 && let Some(celsius) = d.temp {
                // A temperature in ring style: a ring of its own, filled from 0 to 100 °C, and the
                // reading beside it (the load of the same processor has its own ring).
                let hot = self.hot(celsius);
                let color = if hot { red } else { own };
                let (dpx, thick) = (px(28.0), (2.5 * s).max(2.0));
                // "CPU"/"GPU" goes beside the ring: inside it the letters ran into the circle.
                let tall = mask(&DeviceKind::Mouse.glyph().to_string(), ring_font, light).h.max(8);
                let icon = Mask { w: tall, h: tall, a: batteryhub::sysmon::icon(d.kind, true, tall) };
                let name = mask(d.kind.label_en(), caption_font, light);
                let (base, arc) = ring_masks_with(&icon, dpx, thick, celsius.clamp(0, 100) as f32 / 100.0, 0.0, 1.0);
                let mut p = Piece::new(Some(i), base, icon_tint(hot), alpha, px(4.0));
                p.second = Some((arc, color));
                p.glow = glow;
                pieces.push(p);
                let beside = if self.temp_text_off {
                    name
                } else {
                    let label = self.temperature_unit.display(f64::from(celsius));
                    let reading = sensor_mask(self.level_mask(&d.key, &label, celsius, text, light), &label, text, light);
                    stack_masks(&reading, &name, px(2.0))
                };
                pieces.push(Piece::new(Some(i), beside, color, alpha, 0));
                continue;
            }
            if let Some(celsius) = d.temp {
                let mut icon_piece = match custom_piece(Some(i), kept.icon.as_deref(), px(24.0), icon_tint(low), alpha, px(5.0)) {
                    Some(p) => p,
                    None if d.percent < 0 => Piece::new(Some(i), temperature_icon(d.kind, icons, caption_font, light), icon_tint(low), alpha, px(5.0)),
                    None => Piece::new(Some(i), device_icon(d, icons, light), icon_tint(low), alpha, px(5.0)),
                };
                icon_piece.glow = glow;
                pieces.push(icon_piece);
                let key = format!("{}/T", d.key);
                let label = self.temperature_unit.display(f64::from(celsius));
                let temperature = sensor_mask(self.level_mask(&key, &label, celsius, text, light), &label, text, light);
                let color = tint(self.hot(celsius));
                if d.percent >= 0 {
                    let label = format!("{}%", d.percent);
                    let load = sensor_mask(self.level_mask(&d.key, &label, d.percent, text, light), &label, text, light);
                    if vertical {
                        let at = load.h;
                        pieces.push(Piece::split(Some(i), stack_masks(&load, &temperature, px(2.0)), at, true, (fg, color), alpha, 0));
                        continue;
                    }
                    let space = (mask("0 0", text, light).w - mask("00", text, light).w).max(1);
                    pieces.push(Piece::new(Some(i), load, fg, alpha, space));
                }
                pieces.push(Piece::new(Some(i), temperature, color, alpha, 0));
                continue;
            }
            let is_sys = d.is_system();
            let show_bar = self.show_bar && !is_sys;
            // A level that is unknown is said with its "?", never by an empty bar or ring alone.
            let show_pct = if self.ring { self.ring_percent } else { !self.percent_off || is_sys } || (d.percent < 0 && (self.ring || show_bar))
                // "One percentage" is a layout about the number: shown in ring style too.
                || lowest.is_some();
            let has_right = show_pct || show_bar;
            if self.ring && d.percent < 0 {
                // Ring style without a level: faint ring alone reads as 0%, so "?" (or bar) follows.
                let dpx = px(28.0);
                let thick = (2.5 * s).max(2.0);
                let ring_gap_after = if has_right || badge_fade > 0.0 { px(4.0) } else { 0 };
                let icon = device_icon(d, ring_font, light);
                let p = custom_ring_piece(Some(i), kept.icon.as_deref(), dpx, thick, 0.0, 0.0, 1.0, 0.0, own, own, alpha, ring_gap_after)
                    .unwrap_or_else(|| {
                        let (base, _) = ring_masks_with(&icon, dpx, thick, 0.0, 0.0, 1.0);
                        let mut p = Piece::new(Some(i), base, own, alpha, ring_gap_after);
                        p.glow = glow;
                        p
                    });
                pieces.push(p);
            } else if self.ring {
                // Ring style: the icon inside a ring filled clockwise to the level. On power the
                // top segment moves aside (with round ends), the unfilled remainder fades away and
                // a bolt takes the gap; unplugging plays the same animation backwards.
                let on_power = d.shows_charging() || d.shows_full();
                let now = Instant::now();
                let (open, fill, animating) = self.ring_charge_state(&d.key, on_power, d.percent, now);
                let base_color = match settings::level_band(d, threshold).filter(|_| bands) {
                    Some(b) => ui::band_color(b, light),
                    None if low => red,
                    None => own,
                };
                // Green while charging, blue at 100%, and a blue -> normal fade on unplug.
                let ring_color = self.ring_color(&d.key, d, light, base_color, now, animating);
                if !animating {
                    self.ring_charge.remove(&d.key);
                }
                let dpx = px(28.0);
                let thick = (2.5 * s).max(2.0);
                let gap = RING_GAP * open;
                let ring_gap_after = if has_right { px(if show_bar { 6.0 } else { 5.0 }) } else { px(4.0) };
                let fill = ring_step(&mut self.rings, &d.key, fill, now);
                let draw_frac = ring_fill_fraction(fill, gap);
                let icon = device_icon(d, ring_font, light);
                let p = custom_ring_piece(Some(i), kept.icon.as_deref(), dpx, thick, draw_frac, gap, 1.0, open, icon_tint(low), ring_color, alpha, ring_gap_after)
                    .unwrap_or_else(|| {
                        let (base, mut arc) = ring_masks_with(&icon, dpx, thick, draw_frac, gap, 1.0);
                        if open > 0.0 {
                            let bolt = ring_bolt_mask(&icon, dpx, thick, gap, open);
                            for (v, a) in arc.a.iter_mut().zip(&bolt.a) {
                                *v = (*v).max(*a);
                            }
                        }
                        let mut p = Piece::new(Some(i), base, icon_tint(low), alpha, ring_gap_after);
                        p.second = Some((arc, ring_color));
                        p.glow = glow;
                        p
                    });
                pieces.push(p);
            } else {
                let icon_gap = if has_right { px(if show_bar { 6.0 } else { 5.0 }) } else if mark || badge_fade > 0.0 { px(2.0) } else { 0 };
                let mut icon_piece = match custom_piece(Some(i), kept.icon.as_deref(), px(24.0), icon_tint(low), alpha, icon_gap) {
                    Some(p) => p,
                    None => {
                        let mut icon = device_icon(d, icons, light);
                        if let Some(c) = captions.get(&i) {
                            icon = captioned(&icon, &mask(c, caption_font, light));
                        }
                        match buds_low {
                            // Each bud of the drawn earbuds in its own colour (left bud in the left half).
                            Some((l, r)) if d.kind == DeviceKind::Earbuds => {
                                let half = icon.w / 2;
                                Piece::split(Some(i), icon, half, false, (icon_tint(l), icon_tint(r)), alpha, icon_gap)
                            }
                            _ => Piece::new(Some(i), icon, icon_tint(low), alpha, icon_gap),
                        }
                    }
                };
                icon_piece.glow = glow;
                pieces.push(icon_piece);
            }
            let trailing_bolt = bolt_color.filter(|_| !self.ring);
            let gap = if trailing_bolt.is_some() || badge_fade > 0.0 { px(2.0) } else { 0 };
            let both = d.buds.filter(|b| d.percent >= 0 && b.left >= 0 && b.right >= 0);
            let bar_color = if d.is_full() {
                ui::full_color(light)
            } else if d.is_charging() {
                ui::charging_color(light)
            } else {
                band_tint(settings::level_band(d, threshold), low)
            };
            if show_pct && show_bar {
                let (m, text_color) = match both {
                    Some(b) => {
                        let t = format!("{}% {}%", b.left, b.right);
                        let c = band_tint(settings::level_band(d, threshold), low);
                        (self.level_mask(&d.key, &t, b.left + b.right, text, light), c)
                    }
                    None => {
                        let t = d.level();
                        let c = band_tint(settings::level_band(d, threshold), low);
                        let m = if d.percent < 0 { mask(&t, text, light) } else { self.level_mask(&d.key, &t, d.percent, text, light) };
                        (m, c)
                    }
                };
                let bar_w = m.w.max(px(if vertical { 28.0 } else { 40.0 }));
                let bar_h = px(3.0).max(2);
                let vgap = px(if vertical { 3.0 } else { 6.0 }).max(3);
                let text_x = (bar_w - m.w) / 2;
                let bar_y = m.h + vgap;
                let mut layers = vec![(m, text_x, 0, text_color, 255), (bar_mask(bar_w, bar_h), 0, bar_y, fg, 75)];
                if d.percent > 0 {
                    let fill_w = (bar_w * d.percent.clamp(0, 100) / 100).max(bar_h);
                    layers.push((bar_mask(fill_w, bar_h), 0, bar_y, bar_color, 255));
                }
                pieces.push(Piece::block(Some(i), &layers, alpha, gap));
            } else if show_pct {
                let piece = match both {
                    // Earbuds with both buds out: each bud's own level, each red on its own. On a
                    // vertical taskbar the two don't fit side by side: left over right.
                    Some(b) => {
                        let (l, r) = buds_low.unwrap_or((low, low));
                        let (lb, rb) = settings::bud_bands(d, threshold).unwrap_or((None, None));
                        let colors = (band_tint(lb, l), band_tint(rb, r));
                        let ml = self.level_mask(&format!("{}/L", d.key), &format!("{}%", b.left), b.left, text, light);
                        let mr = self.level_mask(&format!("{}/R", d.key), &format!("{}%", b.right), b.right, text, light);
                        if vertical {
                            let at = ml.h;
                            Piece::split(Some(i), stack_masks(&ml, &mr, px(1.0)), at, true, colors, alpha, gap)
                        } else {
                            let m = self.level_mask(&d.key, &format!("{}% {}%", b.left, b.right), b.left + b.right, text, light);
                            let at = ml.w + (m.w - ml.w - mr.w).max(0) / 2;
                            Piece::split(Some(i), m, at, false, colors, alpha, gap)
                        }
                    }
                    None => {
                        let color = band_tint(settings::level_band(d, threshold), low);
                        let t = d.level();
                        let level = if d.percent < 0 { mask(&t, text, light) } else { self.level_mask(&d.key, &t, d.percent, text, light) };
                        Piece::new(Some(i), level, color, alpha, gap)
                    }
                };
                pieces.push(piece);
            } else if show_bar {
                let bar_w = px(if vertical { 28.0 } else { 38.0 });
                let bar_h = px(4.0).max(3);
                let mut layers = vec![(bar_mask(bar_w, bar_h), 0, 0, fg, 75)];
                if d.percent > 0 {
                    let fill_w = (bar_w * d.percent.clamp(0, 100) / 100).max(bar_h);
                    layers.push((bar_mask(fill_w, bar_h), 0, 0, bar_color, 255));
                }
                pieces.push(Piece::block(Some(i), &layers, alpha, gap));
            }
            if badge_fade > 0.0 {
                let a = (alpha as f32 * badge_fade).round() as u32;
                let badge_gap = if trailing_bolt.is_some() { px(2.0) } else { 0 };
                if let Some(b) = badge_piece(Some(i), &d.via, &d.name, d.hw.map(|h| h.0), badge_icon_font, light, a, badge_gap) {
                    pieces.push(b);
                }
            }
            if let Some(c) = trailing_bolt {
                pieces.push(Piece::new(Some(i), mask("\u{E945}", bolt, light), c, alpha, 0));
            }
        }
        pieces
    }

    /// Renders one widget for `t` into `v` (pixels, size, hit ranges, animations). `strip` is its
    /// window (the device held by the mouse is drawn there only).
    pub(super) fn render(&mut self, v: &mut View, items: Vec<Item>, t: Target, strip: HWND) {
        let drag_here = self.drag.is_some() && strip == self.drag_on;
        let key = strip.0 as isize;
        let (own_ring, own_ring_percent, own_show_bar) = (self.ring, self.ring_percent, self.show_bar);
        let known = self.level_frame && self.full_w.contains_key(&key) && self.levels_changing();
        if !(own_ring && !own_ring_percent && !own_show_bar) && !t.vertical && self.squeezed.borrow().contains_key(&key) {
            // How wide it would be as chosen (it goes back to that as soon as that fits).
            if !known {
                let pieces = self.pieces(&items, t.s, false);
                let full = self.render_row(None, &pieces, &items, t.extent, t.s, t.shift_y, false, self.row_padding(strip));
                self.full_w.insert(key, full);
            }
            self.ring = true;
            self.ring_percent = false;
            self.show_bar = false;
        }
        let pieces = self.pieces(&items, t.s, t.vertical);
        if t.vertical {
            let w = t.extent.clamp((32.0 * t.s).round() as i32, (160.0 * t.s).round() as i32);
            self.render_column(v, &pieces, &items, w, t.s, drag_here);
        } else {
            self.render_row(Some(v), &pieces, &items, t.extent, t.s, t.shift_y, drag_here, self.row_padding(strip));
        }
        self.ring = own_ring;
        self.ring_percent = own_ring_percent;
        self.show_bar = own_show_bar;
        v.scale = t.s;
        v.vertical = t.vertical;
        v.lit = if strip == self.hovered { lit_pixels(v, self.hover_item, self.light) } else { Vec::new() };
        v.items = items;
        v.ring_width = None;
    }

    /// Measure the rings for this frame before deciding whether to display them.
    pub(super) fn ring_width(&mut self, strip: HWND, bar: HWND, look: Look) -> Option<i32> {
        let view = self.view_mut(strip)?;
        if view.ring_width.is_some() {
            return view.ring_width;
        }
        let items = std::mem::take(&mut view.items);
        let t = self.bar_target(bar);
        let rings = Look { ring: true, ring_percent: false, show_bar: false, ..look };
        let width = self.with_look(&rings, |a| {
            let pieces = a.pieces(&items, t.s, false);
            a.render_row(None, &pieces, &items, t.extent, t.s, t.shift_y, false, a.row_padding(strip))
        });
        let view = self.view_mut(strip)?;
        view.items = items;
        view.ring_width = Some(width);
        Some(width)
    }

    /// Space at both ends of a horizontal strip.
    pub(super) fn row_padding(&self, strip: HWND) -> f32 {
        // Explorer already supplies space on either side of a centered notification-area strip.
        if self.use_tray_space && strip == self.strip { 4.0 } else { 8.0 }
    }

    /// Whether the widget fits at client `left`, `top` of `bar`, or is waiting for a room check.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn fits_at(&self, bar: HWND, br: RECT, left: i32, top: i32, w: i32, right: i32, lay: &Layout, shown: bool) -> Option<bool> {
        let mut x0 = POINT { x: left, y: top };
        unsafe {
            let _ = ClientToScreen(bar, &mut x0);
        }
        // Put there with the mouse: stays there.
        if lay.side == SIDE_FREE {
            return Some(true);
        }
        if x0.x + w > right {
            return Some(false);
        }
        let age = if lay.side != SIDE_RIGHT { ROOM_LEFT_AGE } else { ROOM_AGE };
        batteryhub::tray_probe::room(bar, br, x0.x, x0.x + w, self.main, WM_TRAY_PROBED, age, shown)
    }

    /// Whether the widget in `strip` fits in the user's style or as rings.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn room_or_squeeze(&mut self, strip: HWND, bar: HWND, br: RECT, left: i32, top: i32, w: i32, right: i32, s: f32, lay: &Layout) -> Option<bool> {
        let key = strip.0 as isize;
        let squeezed = self.squeezed.borrow().contains_key(&key);
        let shown = unsafe { IsWindowVisible(strip).as_bool() };
        let fits = self.fits_at(bar, br, left, top, w, right, lay, shown)?;
        let lk = self.look_for_bar(bar);
        let (now, room) = squeeze_step(!(lk.ring && !lk.ring_percent && !lk.show_bar), squeezed, fits, || {
            if !squeezed {
                if self.is_sensor(strip) {
                    return Some(true);
                }
                let width = self.ring_width(strip, bar, lk)?;
                let left = self.spot_left(strip, bar, br, right, width, s, lay)?;
                return self.fits_at(bar, br, left, top, width, right, lay, shown);
            }
            // Should "fits as rings" and "fits as chosen" ever disagree, it changes at most once in
            // REGROW_AFTER instead of redrawing itself in a loop.
            if self.squeezed.borrow().get(&key).is_some_and(|since| since.elapsed() < REGROW_AFTER) {
                return Some(false);
            }
            let &full = self.full_w.get(&key)?;
            // `shown` false: only a real answer lets it grow again.
            let left = self.spot_left(strip, bar, br, right, full, s, lay)?;
            self.fits_at(bar, br, left, top, full, right, lay, false)
        })?;
        if now != squeezed {
            dbg_log(&format!("widget {key:X}: drawn as rings for lack of room: {now}"));
            if now {
                self.squeezed.borrow_mut().insert(key, Instant::now());
            } else {
                self.squeezed.borrow_mut().remove(&key);
            }
            self.resqueezed.borrow_mut().push(strip);
            unsafe {
                let _ = PostMessageW(Some(self.main), WM_RESQUEEZE, WPARAM(0), LPARAM(0));
            }
        }
        Some(room)
    }

    /// Horizontal taskbar: the devices side by side, `bar_h` high.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn render_row(&mut self, v: Option<&mut View>, pieces: &[Piece], items: &[Item], bar_h: i32, s: f32, shift_y: f32, drag_here: bool, padding: f32) -> i32 {
        let px = |x: f32| (x * s).round() as i32;
        let light = self.light;
        let h = bar_h.clamp(px(24.0), px(64.0));
        // The padding comes and goes with the first item and the last one.
        let fmax = items.iter().map(|it| it.f).fold(0.0, f32::max);
        let pad = px(padding) as f32 * fmax;
        let dev_gap = px(14.0) as f32;
        // Lay out: each item at its full width, taking only its share of it (the ones after it
        // follow at once), so a device appearing makes room before it pops in.
        let n = items.len();
        let compact = self.compact && !self.ring && !self.show_bar && !self.percent_off && pieces.iter().all(|p| p.whole || p.m.h * 2 + px(1.0) <= h);
        let mut xs = vec![0i32; pieces.len()];
        let mut ys = vec![None; pieces.len()];
        let mut ranges: Vec<(i32, i32)> = vec![(0, 0); n];
        // Compact: icons and levels differ in height; every device gets the same two lines.
        let (icon_h, row_h) = compact_lines(&pieces.iter().map(|p| (p.dev, if p.whole { 0 } else { p.m.h })).collect::<Vec<_>>());
        let mut x = pad;
        let mut k = 0;
        for i in 0..n {
            if i > 0 {
                x += dev_gap * items[i - 1].f.min(items[i].f);
            }
            let start = x.round() as i32;
            let mut cx = 0;
            let first = k;
            while k < pieces.len() && pieces[k].dev == Some(i) {
                xs[k] = start + cx;
                cx += pieces[k].m.w + if pieces.get(k + 1).is_some_and(|q| q.dev == Some(i)) { pieces[k].gap_after } else { 0 };
                k += 1;
            }
            if compact && k > first + 1 && !pieces[first].whole {
                let icon = &pieces[first];
                let row_start = icon.m.w + icon.gap_after;
                let row_w = cx - row_start;
                // Compact layout puts the small pieces under the icon: keep a connection mark
                // clear of the ring there too.
                let gap = if self.ring { px(10.0) } else { px(1.0) };
                let y = (h - icon_h - gap - row_h) / 2;
                cx = icon.m.w.max(row_w);
                xs[first] = start + (cx - icon.m.w) / 2;
                ys[first] = Some(y + (icon_h - icon.m.h) / 2);
                for j in first + 1..k {
                    xs[j] += (cx - row_w) / 2 - row_start;
                    ys[j] = Some(y + icon_h + gap + (row_h - pieces[j].m.h) / 2);
                }
            }
            ranges[i] = (start, start + cx);
            x += cx as f32 * items[i].f;
        }
        for xk in xs.iter_mut().skip(k) {
            x += px(10.0) as f32 * fmax.min(if n > 0 { 1.0 } else { 0.0 });
            *xk = x.round() as i32;
            x += pieces[k].m.w as f32;
        }
        let w = ((x + pad).round() as i32).max(1);
        let Some(v) = v else { return w };
        // Alpha 1 everywhere: fully transparent pixels of a layered window let clicks fall through.
        let mut cv = Canvas { w, h, px: vec![0x0100_0000; (w * h) as usize] };
        if self.background {
            // Rounded plate in the taskbar's own colour: keeps the text readable on a transparent
            // or restyled taskbar (e.g. TranslucentTB, Windhawk's Taskbar Styler).
            let plate = if light { rgb(243, 243, 243) } else { rgb(32, 32, 32) };
            cv.round_rect(px(4.0), px(6.0), plate, 235);
        }
        // Each visible device owns its pieces plus half of the gap around them.
        v.hits.clear();
        for (i, it) in items.iter().enumerate() {
            if let Some(vi) = it.vis {
                let from = v.hits.last().map(|h| h.1).unwrap_or(0);
                v.hits.push((from, ranges[i].1 + (dev_gap / 2.0) as i32, vi));
            }
        }
        let keys: Vec<String> = items.iter().map(|it| it.key.clone()).collect();
        let moves = self.motion(v, &keys, &ranges, w, s, drag_here);
        // The dragged device last, over the others.
        let held = |p: &Piece| p.dev.is_some_and(|i| moves[i].2 < 255);
        for pass in [false, true] {
            for ((p, &x), &y) in pieces.iter().zip(&xs).zip(&ys) {
                if held(p) != pass {
                    continue;
                }
                let (off, blur, alpha) = p.dev.map(|i| moves[i]).unwrap_or((0, 0, 255));
                let y0 = (y.unwrap_or((h - p.m.h) / 2) + px(shift_y)).clamp(0, (h - p.m.h).max(0));
                if p.glow && p.dev.is_some_and(|i| items[i].p >= 1.0) {
                    let r = px(3.0).max(1);
                    cv.draw(&glow_mask(&p.m, r), x + off - r, y0 - r, p.color, p.alpha * alpha / 255);
                }
                if let Some(rgba) = &p.rgba {
                    cv.draw_rgba(rgba, p.m.w, x + off, y0, p.alpha * alpha / 255);
                    continue;
                }
                for (m, color) in p.layers() {
                    if let Some(i) = p.dev
                        && items[i].p < 1.0
                    {
                        let c = ((ranges[i].0 + ranges[i].1) as f32 / 2.0 + off as f32, h as f32 / 2.0);
                        draw_popping(&mut cv, m, (x + off, y0), c, items[i].p, s, color, p.alpha * alpha / 255);
                    } else if blur > 0 {
                        let b = blur_mask(m, blur, true);
                        cv.draw(&b, x + off - blur, y0, color, p.alpha * alpha / 255);
                    } else {
                        cv.draw(m, x + off, y0, color, p.alpha * alpha / 255);
                    }
                }
            }
        }
        if let Some(last) = v.hits.last_mut() {
            last.1 = w;
        }
        self.charge_light(&mut cv, items, &ranges, &moves, false);
        v.size = SIZE { cx: w, cy: h };
        v.px = cv.px;
        w
    }

    /// "Charging animation": the light passing over every charging device that is fully shown.
    pub(super) fn charge_light(&self, cv: &mut Canvas, items: &[Item], ranges: &[(i32, i32)], moves: &[(i32, i32, u32)], vertical: bool) {
        if !self.charge_anim {
            return;
        }
        let t = (self.charge_t0.elapsed().as_secs_f32() * 1000.0 % CHARGE_SWEEP_MS) / CHARGE_SWEEP_MS;
        for (i, it) in items.iter().enumerate() {
            if let Some(d) = &it.dev
                && d.shows_charging()
                && it.p >= 1.0
            {
                let off = moves.get(i).map_or(0, |m| m.0);
                charge_sweep(cv, ranges[i].0 + off, ranges[i].1 + off, vertical, ui::charging_color(self.light), t);
            }
        }
    }

    /// TIMER_BADGE runs for one pop of the connection badges, after the menu toggle.
    pub(super) fn sync_badge_timer(&self) {
        unsafe {
            if self.badge_at.is_some() {
                SetTimer(Some(self.main), TIMER_BADGE, 15, None);
            } else {
                let _ = KillTimer(Some(self.main), TIMER_BADGE);
            }
        }
    }

    /// Starts the ring's animation when the new read `s` changes the device's power state.
    pub(super) fn track_ring_power(&mut self, s: &DeviceStatus, now: Instant) {
        if s.percent < 0 {
            // No level, no gauge: nothing to animate.
            self.ring_charge.remove(&s.key);
            return;
        }
        let was = self.devices.get(&s.key).map(|t| Self::ring_power(&t.status)).unwrap_or(RingPower::Off);
        let now_power = Self::ring_power(s);
        if was != now_power {
            let from = self.ring_charge.get(&s.key).map(|a| a.to).unwrap_or(was);
            self.ring_charge.insert(s.key.clone(), RingAnim { at: now, from, to: now_power });
        }
    }

    /// Colour of the ring and the bolt in its gap while on power.
    pub(super) fn ring_power_color(d: &DeviceStatus, light: bool) -> COLORREF {
        ui::bolt_color(d, light).unwrap_or_else(|| ui::charging_color(light))
    }

    pub(super) fn ring_power(d: &DeviceStatus) -> RingPower {
        if d.shows_full() {
            RingPower::Full
        } else if d.shows_charging() {
            RingPower::Charging
        } else {
            RingPower::Off
        }
    }

    pub(super) fn ring_anim_color(state: RingPower, light: bool, base: COLORREF) -> COLORREF {
        match state {
            RingPower::Off => base,
            RingPower::Charging => ui::charging_color(light),
            RingPower::Full => ui::full_color(light),
        }
    }

    /// Ring colour during a transition. From 100% on unplug it goes straight from blue to the
    /// normal icon colour; charging green is only an endpoint when it actually was the start state.
    pub(super) fn ring_color(&self, key: &str, d: &DeviceStatus, light: bool, base: COLORREF, now: Instant, animating: bool) -> COLORREF {
        let Some(a) = self.ring_charge.get(key).filter(|_| animating) else {
            return if Self::ring_power(d) == RingPower::Off { base } else { Self::ring_power_color(d, light) };
        };
        let p = (now.saturating_duration_since(a.at).as_secs_f32() * 1000.0 / RING_CHARGE_MS).clamp(0.0, 1.0);
        let eased = p * p * (3.0 - 2.0 * p);
        mix_color(Self::ring_anim_color(a.from, light, base), Self::ring_anim_color(a.to, light, base), eased)
    }

    /// `(open, fill, animating)` for a ring: `open` 0..1 moves the top segment aside and fades in
    /// the bolt. `fill` is always the reported level — the gap does not turn 95% into 100%.
    pub(super) fn ring_charge_state(&self, key: &str, on_power: bool, percent: i32, now: Instant) -> (f32, f32, bool) {
        let actual = (percent.clamp(0, 100) as f32) / 100.0;
        match self.ring_charge.get(key) {
            None => (if on_power { 1.0 } else { 0.0 }, actual, false),
            Some(a) => {
                let p = (now.saturating_duration_since(a.at).as_secs_f32() * 1000.0 / RING_CHARGE_MS).clamp(0.0, 1.0);
                let eased = p * p * (3.0 - 2.0 * p);
                // Only plugging / unplugging moves the arc. Charging -> full is a colour-only fade.
                let open = match (a.from, a.to) {
                    (RingPower::Off, RingPower::Off) => 0.0,
                    (RingPower::Off, _) => eased,
                    (_, RingPower::Off) => 1.0 - eased,
                    _ => 1.0,
                };
                (open, actual, p < 1.0)
            }
        }
    }

    pub(super) fn prune_ring_charge(&mut self) {
        let now = Instant::now();
        self.ring_charge.retain(|_, a| now.saturating_duration_since(a.at).as_secs_f32() * 1000.0 < RING_CHARGE_MS);
    }

    pub(super) fn ring_charge_animating(&self) -> bool {
        let now = Instant::now();
        self.ring_charge.values().any(|a| now.saturating_duration_since(a.at).as_secs_f32() * 1000.0 < RING_CHARGE_MS)
    }

    pub(super) fn sync_ring_charge_timer(&self) {
        unsafe {
            if self.ring_charge_animating() || self.levels_changing() {
                // A third of the frames when only the sensors move: they do so every two seconds.
                let ms = if self.only_sensors_moving() { 45 } else { 15 };
                SetTimer(Some(self.main), TIMER_RING_CHARGE, ms, None);
            } else {
                let _ = KillTimer(Some(self.main), TIMER_RING_CHARGE);
            }
        }
    }

    /// The charging animation runs while it is on and some shown device is charging.
    pub(super) fn charging_shown(&self) -> bool {
        let anim = self.charge_anim || self.views.values().any(|v| v.lay.as_ref().is_some_and(|l| l.look.charge_anim));
        anim && !self.fallback && self.connected().iter().any(|d| !self.pool_hidden.contains(&d.key) && d.shows_charging())
    }

    pub(super) fn sync_charge_timer(&self) {
        unsafe {
            if self.charging_shown() {
                SetTimer(Some(self.main), TIMER_CHARGE, CHARGE_FRAME_MS, None);
            } else {
                let _ = KillTimer(Some(self.main), TIMER_CHARGE);
            }
        }
    }

    /// Vertical taskbar: each device as its icon over its level (the bolt beside the level when it
    /// fits), devices stacked, as wide as the taskbar. Hit ranges are rows (y).
    pub(super) fn render_column(&mut self, v: &mut View, pieces: &[Piece], items: &[Item], w: i32, s: f32, drag_here: bool) {
        let light = self.light;
        let px = |x: f32| (x * s).round() as i32;
        let sizes: Vec<(Option<usize>, i32, i32)> = pieces.iter().map(|p| (p.dev, p.m.w, p.m.h)).collect();
        let (pad, dev_gap) = (px(8.0), px(12.0));
        let (placed, full_h, rows) = column_layout(&sizes, w, pad, px(2.0), dev_gap, px(2.0));
        let n = items.len();
        let mut ranges: Vec<(i32, i32)> = vec![(i32::MAX, 0); n];
        for (p, &(_, y, show)) in pieces.iter().zip(&placed) {
            if let (Some(i), true) = (p.dev, show) {
                ranges[i] = (ranges[i].0.min(y), ranges[i].1.max(y + p.m.h));
            }
        }
        // What each item gives back of its height while it appears or leaves: the items below it
        // move up by what the ones above gave back (the column stays on the notification area).
        let fmax = items.iter().map(|it| it.f).fold(0.0, f32::max);
        let mut gone = (1.0 - fmax) * pad as f32;
        let mut shift = vec![0i32; n];
        for i in 0..n {
            shift[i] = gone.round() as i32;
            gone += (1.0 - items[i].f) * (ranges[i].1 - ranges[i].0).max(0) as f32;
            if i + 1 < n {
                gone += (1.0 - items[i].f.min(items[i + 1].f)) * dev_gap as f32;
            }
        }
        let tail = gone.round() as i32;
        let h = (full_h - tail - ((1.0 - fmax) * pad as f32).round() as i32).max(1);
        for (i, r) in ranges.iter_mut().enumerate() {
            *r = (r.0 - shift[i], r.1 - shift[i]);
        }
        let ys: Vec<i32> = pieces.iter().zip(&placed).map(|(p, &(_, y, _))| y - p.dev.map(|i| shift[i]).unwrap_or(tail)).collect();
        let mut hits: Vec<(i32, i32, usize)> = rows.iter().filter_map(|&(a, b, i)| items[i].vis.map(|vi| (a - shift[i], b - shift[i], vi))).collect();
        if let Some(first) = hits.first_mut() {
            first.0 = 0;
        }
        if let Some(last) = hits.last_mut() {
            last.1 = h;
        }
        let mut cv = Canvas { w, h, px: vec![0x0100_0000; (w * h) as usize] };
        if self.background {
            let plate = if light { rgb(243, 243, 243) } else { rgb(32, 32, 32) };
            cv.round_rect(0, px(6.0), plate, 235);
        }
        let keys: Vec<String> = items.iter().map(|it| it.key.clone()).collect();
        let moves = self.motion(v, &keys, &ranges, h, s, drag_here);
        let held = |p: &Piece| p.dev.is_some_and(|i| moves[i].2 < 255);
        for pass in [false, true] {
            for ((p, &(x, _, show)), &y) in pieces.iter().zip(&placed).zip(&ys) {
                if !show || held(p) != pass {
                    continue;
                }
                let (off, blur, alpha) = p.dev.map(|i| moves[i]).unwrap_or((0, 0, 255));
                if p.glow && p.dev.is_some_and(|i| items[i].p >= 1.0) {
                    let r = px(3.0).max(1);
                    cv.draw(&glow_mask(&p.m, r), x - r, y + off - r, p.color, p.alpha * alpha / 255);
                }
                if let Some(rgba) = &p.rgba {
                    cv.draw_rgba(rgba, p.m.w, x, y + off, p.alpha * alpha / 255);
                    continue;
                }
                for (m, color) in p.layers() {
                    if let Some(i) = p.dev
                        && items[i].p < 1.0
                    {
                        let c = (w as f32 / 2.0, (ranges[i].0 + ranges[i].1) as f32 / 2.0 + off as f32);
                        draw_popping(&mut cv, m, (x, y + off), c, items[i].p, s, color, p.alpha * alpha / 255);
                    } else if blur > 0 {
                        cv.draw(&blur_mask(m, blur, false), x, y + off - blur, color, p.alpha * alpha / 255);
                    } else {
                        cv.draw(m, x, y + off, color, p.alpha * alpha / 255);
                    }
                }
            }
        }
        self.charge_light(&mut cv, items, &ranges, &moves, true);
        v.hits = hits;
        v.size = SIZE { cx: w, cy: h };
        v.px = cv.px;
    }
}
