//! Hover card & tooltip rendering, chart scrubbing, DPI chips and dismissal hooks.
use super::*;

/// The time picked on the card's chart for a mouse at `t`: the nearest whole hour (local time)
/// within 12 hours of now, or now itself.
pub(super) fn snap_hour(t: f64, now: u64) -> u64 {
    let l = batteryhub::dashboard::local(now);
    let base = now - (l.minute as u64 * 60 + l.second as u64);
    let (lo, hi) = (now.saturating_sub(12 * 3600), now + 12 * 3600);
    (-13i64..=13)
        .map(|k| (base as i64 + k * 3600) as u64)
        .filter(|h| (lo..=hi).contains(h))
        .chain(std::iter::once(now))
        .min_by(|a, b| (*a as f64 - t).abs().total_cmp(&(*b as f64 - t).abs()))
        .unwrap_or(now)
}

/// A change of level for the card: "−2%", "+5%", "−0.4%" (tenths below 1 %, with the language's
/// decimal separator), "±0%".
pub(super) fn fmt_change(d: f64) -> String {
    let a = d.abs();
    if a < 0.05 {
        return "±0%".into(); // rounds to 0.0
    }
    let num = if a < 0.95 { batteryhub::i18n::decimal(a, 1) } else { format!("{a:.0}") };
    if d < 0.0 { format!("−{num}%") } else { format!("+{num}%") }
}


impl App {
    /// Card colours: background, border. The background is the colour of `bar` as it is on screen
    /// (accent colour, transparency), when that suits the theme (#806).
    pub(super) fn card_colors(&self, bar: HWND) -> (COLORREF, COLORREF) {
        match (!self.grey_card).then(|| taskbar_tone(&bar_pixels(bar), self.light)).flatten() {
            Some(bg) => (bg, mix_color(bg, if self.light { rgb(0, 0, 0) } else { rgb(255, 255, 255) }, 0.14)),
            None if self.light => (rgb(249, 249, 249), rgb(214, 214, 214)),
            None => (rgb(44, 44, 44), rgb(70, 70, 70)),
        }
    }

    /// What the card of `d` shows: when this changes, the card is drawn again. The minute is part
    /// of it, so the chart's time axis moves on while the mouse rests on a device.
    pub(super) fn card_signature(&self, d: &DeviceStatus, now: u64, age: Option<&str>) -> u64 {
        let h = self.history.points(&d.key);
        let last = self.history.latest(&d.key).map(|p| (p.t, p.level, p.flags));
        let text = format!(
            "{:?}|{}|{}|{}|{}|{}|{}|{}|{}|{}|{}|{:?}|{:?}|{}|{:?}|{:?}|{:?}|{:?}|{:?}|{:?}",
            card_opts(&d.key),
            d.key,
            d.name,
            d.percent,
            d.level_text,
            d.charging,
            d.full,
            d.asleep,
            d.via,
            self.light,
            self.scale().to_bits(),
            last,
            h.len(),
            now / 60,
            self.card_scrub.as_ref().filter(|(k, _)| *k == d.key).map(|(_, t)| t),
            d.buds,
            d.dock_percent,
            // The buds' own charts.
            ["#L", "#R"].map(|side| self.history.latest(&format!("{}{side}", d.key)).map(|p| (p.t, p.level, p.flags))),
            d.dpi,
            self.card_dpi_hover
        );
        let reading = if d.is_system() { self.sensor_seq } else { 0 };
        let temperature = d.temp.map(|celsius| (celsius, self.temperature_unit));
        batteryhub::util::fnv1a(&format!("{text}|{reading}|{age:?}|{temperature:?}|{}|{}", d.is_charging_estimated(), d.awaiting_report)) as u64
    }

    /// The card's content for `d`: from the cache when nothing changed, else drawn again.
    pub(super) fn card_content(&mut self, d: &DeviceStatus) -> (Rc<CardContent>, Option<u32>) {
        let now = batteryhub::history::now_secs();
        let measured = d.measured_at.map(|at| card_measurement_age(at, now));
        let age = measured.as_ref().map(|(label, _)| label.as_str());
        let next = measured.as_ref().map(|(_, next)| *next);
        let sig = self.card_signature(d, now, age);
        if let Some(c) = self.card_cache.iter().find(|c| c.key == d.key && c.sig == sig) {
            return (c.clone(), next);
        }
        let t0 = Instant::now();
        let (w, h, px) = self.render_card(d, now, age);
        prof::add(&prof::RENDERS, 1);
        prof::add(&prof::RENDER_US, t0.elapsed().as_micros() as u64);
        let c = Rc::new(CardContent {
            sig,
            key: d.key.clone(),
            w,
            h,
            px,
            half: std::cell::OnceCell::new(),
            dpi_hits: std::mem::take(&mut self.render_dpi_hits),
        });
        self.card_cache.retain(|o| o.key != d.key);
        self.card_cache.insert(0, c.clone());
        self.card_cache.truncate(2);
        (c, next)
    }

    /// A sensor's card with the current reading and the last five minutes.
    pub(super) fn render_sensor_card(&mut self, d: &DeviceStatus) -> (i32, i32, Vec<u32>) {
        let s = self.scale();
        let px = |v: f32| (v * s).round() as i32;
        let light = self.light;
        let fg = if light { rgb(0, 0, 0) } else { rgb(255, 255, 255) };
        let dim = if light { rgb(96, 96, 96) } else { rgb(170, 170, 170) };
        let grid = if light { rgb(200, 200, 200) } else { rgb(84, 84, 84) };
        let line_c = if light { rgb(0, 95, 184) } else { rgb(96, 205, 255) };
        let Some(f) = self.fonts.as_ref() else { return (1, 1, vec![0]) };
        let (icon_f, name_f, big_f, small_f) = (f.card_icon, f.card_name, f.card_big, f.card_small);
        let (w, pad) = (px(300.0), px(16.0));
        let tall = px(384.0);
        let mut cv = Canvas { w, h: tall, px: vec![0; (w * tall) as usize] };
        let mut y = pad;
        let glyph = device_icon(d, icon_f, light);
        cv.draw(&glyph, pad, y + px(2.0), fg, 255);
        cv.draw(&mask(&d.name, name_f, light), pad + px(26.0), y, fg, 255);
        y += px(34.0);
        let mut reading_x = pad;
        if d.percent >= 0 {
            let load = mask(&format!("{}%", d.percent), big_f, light);
            cv.draw(&load, reading_x, y, fg, 255);
            reading_x += load.w + px(12.0);
        }
        if let Some(celsius) = d.temp {
            let temperature = mask(&self.temperature_unit.display(f64::from(celsius)), big_f, light);
            let color = if self.hot(celsius) { ui::low_color(light) } else { fg };
            cv.draw(&temperature, reading_x, y, color, 255);
        }
        y += px(40.0);
        if let Some((used, total)) = self.sensors.iter().find(|x| x.status.key == d.key).and_then(|x| x.memory) {
            let gb = |bytes: u64| format!("{} GB", batteryhub::i18n::decimal(bytes as f64 / (1u64 << 30) as f64, 1));
            for text in [
                trf("Used: {size}", &[("size", &gb(used))]),
                trf("Available: {size}", &[("size", &gb(total.saturating_sub(used)))]),
                trf("Total: {size}", &[("size", &gb(total))]),
            ] {
                cv.draw(&mask(&text, small_f, light), pad, y, fg, 255);
                y += px(20.0);
            }
            y += px(4.0);
        }
        cv.draw(&mask(&tr("Last 5 minutes"), small_f, light), pad, y, dim, 255);
        y += px(22.0);
        let combined = d.percent >= 0 && d.temp.is_some();
        let empty = VecDeque::new();
        let mut chart = |top: i32, key: &str, units: Option<TemperatureUnit>| {
            let log = self.sensor_log.get(key).unwrap_or(&empty);
            let (min, max) = if units.is_some() {
                (log.iter().copied().min().unwrap_or(0).min(0), log.iter().copied().max().unwrap_or(120).max(120))
            } else {
                (0, 100)
            };
            // Keep the plot in its source units. Fahrenheit changes the labels by a linear conversion.
            let levels = [min, (min + max) / 2, max];
            let labels = (combined || units.is_some()).then(|| {
                levels.map(|value| {
                    let label = units.map_or_else(|| format!("{value}%"), |unit| unit.display(f64::from(value)));
                    mask(&label, small_f, light)
                })
            });
            // Reserve room for either temperature unit so the graph never shifts when the unit changes.
            let label_width = if units.is_some() {
                levels.iter().flat_map(|&v| [TemperatureUnit::Celsius, TemperatureUnit::Fahrenheit].map(|unit| unit.display(f64::from(v))))
                    .map(|label| mask(&label, small_f, light).w).max().unwrap_or(0)
            } else {
                labels.as_ref().map_or(0, |masks| masks.iter().map(|m| m.w).max().unwrap_or(0))
            };
            let (x0, x1, chart_h) = (pad, w - pad - if label_width > 0 { label_width + px(8.0) } else { 0 }, px(60.0));
            let span = i64::from(max) - i64::from(min);
            let at_y = |value: i32| top + chart_h - (i64::from(chart_h) * (i64::from(value) - i64::from(min)) / span) as i32;
            for (i, value) in levels.into_iter().enumerate() {
                let y = at_y(value);
                cv.line(x0, y, x1, y, 1, grid);
                if let Some(masks) = &labels {
                    let label = &masks[i];
                    cv.draw(label, w - pad - label.w, y - label.h / 2, dim, 255);
                }
            }
            // Newest at the right end; a full log spans the width.
            let at_x = |i: usize| x1 - (x1 - x0) * (log.len() - 1 - i) as i32 / (batteryhub::sysmon::LOG_LEN as i32 - 1);
            let values: Vec<i32> = log.iter().copied().collect();
            let smooth = smooth3(&values);
            let lw = px(2.0).max(1);
            for (i, (&a, &b)) in smooth.iter().zip(smooth.iter().skip(1)).enumerate() {
                cv.line(at_x(i), at_y(a), at_x(i + 1), at_y(b), lw, line_c);
            }
            let summary_y = top + chart_h + px(10.0);
            if let Some(&max) = log.iter().max() {
                let sum = log.iter().map(|&v| i64::from(v)).sum::<i64>();
                let text = if let Some(unit) = units {
                    let avg = sum as f64 / log.len() as f64;
                    trf("Average {level} · highest {max}", &[("level", &unit.display(avg)), ("max", &unit.display(f64::from(max)))])
                } else {
                    let avg = sum / log.len() as i64;
                    trf("Average {level}% · highest {max}%", &[("level", &avg.to_string()), ("max", &max.to_string())])
                };
                cv.draw(&mask(&text, small_f, light), pad, summary_y, dim, 255);
            }
            summary_y + px(14.0)
        };
        if d.percent >= 0 {
            y = chart(y, &d.key, None);
        }
        if let Some(key) = batteryhub::sysmon::temperature_key(d.kind).filter(|_| d.temp.is_some()) {
            if combined {
                y += px(16.0);
            }
            y = chart(y, key, Some(self.temperature_unit));
        }
        let h = (y + pad).min(tall);
        cv.px.truncate((w * h) as usize);
        (w, h, cv.px)
    }

    /// The network card: both speeds on one line and a five-minute curve per direction. Its
    /// readings are bytes per second instead of percent or degrees, so it keeps its own layout.
    pub(super) fn render_network_card(&mut self, d: &DeviceStatus) -> (i32, i32, Vec<u32>) {
        let s = self.scale();
        let px = |v: f32| (v * s).round() as i32;
        let light = self.light;
        let fg = if light { rgb(0, 0, 0) } else { rgb(255, 255, 255) };
        let dim = if light { rgb(96, 96, 96) } else { rgb(170, 170, 170) };
        let grid = if light { rgb(200, 200, 200) } else { rgb(84, 84, 84) };
        let line_c = if light { rgb(0, 95, 184) } else { rgb(96, 205, 255) };
        let Some(f) = self.fonts.as_ref() else { return (1, 1, vec![0]) };
        let (icon_f, name_f, big_f, small_f) = (f.card_icon, f.card_name, f.card_big, f.card_small);
        let (w, pad) = (px(300.0), px(16.0));
        let tall = px(344.0);
        let mut cv = Canvas { w, h: tall, px: vec![0; (w * tall) as usize] };
        let mut y = pad;
        let glyph = device_icon(d, icon_f, light);
        cv.draw(&glyph, pad, y + px(2.0), fg, 255);
        cv.draw(&mask(&d.name, name_f, light), pad + px(26.0), y, fg, 255);
        y += px(34.0);
        // Both speeds on one line, each behind its own drawn arrow.
        let (down, up) = speed_values(&d.level_text);
        let n = mask(&DeviceKind::Mouse.glyph().to_string(), icon_f, light).h.max(8);
        let mut x = pad;
        for (value, is_up) in [(down, false), (up, true)] {
            let icon = Mask { w: n, h: n, a: batteryhub::sysmon::arrow(is_up, n) };
            let text = mask(value, big_f, light);
            cv.draw(&icon, x, y + (text.h - icon.h) / 2, fg, 255);
            x += icon.w + px(5.0);
            cv.draw(&text, x, y, fg, 255);
            x += text.w + px(14.0);
        }
        y += px(44.0);
        cv.draw(&mask(&tr("Last 5 minutes"), small_f, light), pad, y, dim, 255);
        y += px(22.0);
        if let Some((down, up)) = self.net_log.total() {
            let size = format!("↓ {}  ·  ↑ {}", batteryhub::sysmon::traffic_text(down), batteryhub::sysmon::traffic_text(up));
            cv.draw(&mask(&trf("Total: {size}", &[("size", &size)]), small_f, light), pad, y, fg, 255);
            y += px(22.0);
        }
        // Download and upload each get their own curve; the arrow names it.
        let (down, up): (Vec<u64>, Vec<u64>) = self.net_log.rates().unzip();
        let up_c = if light { rgb(0, 128, 64) } else { rgb(96, 220, 140) };
        let mut rate_chart = |top: i32, series: &[u64], color: COLORREF, is_up: bool| -> i32 {
            let max = series.iter().copied().max().unwrap_or(0).max(1024);
            let levels = [0, max / 2, max];
            let labels: Vec<Mask> = levels.iter().map(|&v| mask(&batteryhub::sysmon::speed_text(v), small_f, light)).collect();
            let label_w = labels.iter().map(|m| m.w).max().unwrap_or(0);
            let (x0, x1) = (pad, w - pad - label_w - px(8.0));
            let chart_h = px(56.0);
            let at_y = |v: u64| top + chart_h - (chart_h as f64 * v as f64 / max as f64).round() as i32;
            for (i, &level) in levels.iter().enumerate() {
                let ly = at_y(level);
                cv.line(x0, ly, x1, ly, 1, grid);
                cv.draw(&labels[i], w - pad - labels[i].w, ly - labels[i].h / 2, dim, 255);
            }
            let at_x = |i: usize| x1 - (x1 - x0) * (series.len() - 1 - i) as i32 / (batteryhub::sysmon::LOG_LEN as i32 - 1);
            // A light 1-2-1 average: network rates are spiky.
            let smooth = smooth3(series);
            let lw = px(2.0).max(1);
            for (i, (&a, &b)) in smooth.iter().zip(smooth.iter().skip(1)).enumerate() {
                cv.line(at_x(i), at_y(a), at_x(i + 1), at_y(b), lw, color);
            }
            let summary_y = top + chart_h + px(10.0);
            // The arrow names the curve on the summary line, so it needs no heading of its own.
            let n = px(13.0);
            let icon = Mask { w: n, h: n, a: batteryhub::sysmon::arrow(is_up, n) };
            if let Some(&peak) = series.iter().max() {
                let avg = series.iter().sum::<u64>() / series.len().max(1) as u64;
                let text = trf("Average {level} · highest {max}", &[("level", &batteryhub::sysmon::speed_text(avg)), ("max", &batteryhub::sysmon::speed_text(peak))]);
                let label = mask(&text, small_f, light);
                cv.draw(&icon, pad, summary_y + (label.h - n).max(0) / 2, color, 255);
                cv.draw(&label, pad + n + px(4.0), summary_y, dim, 255);
            } else {
                cv.draw(&icon, pad, summary_y, color, 255);
            }
            summary_y + px(14.0)
        };
        y = rate_chart(y, &down, line_c, false);
        y += px(10.0);
        y = rate_chart(y, &up, up_c, true);
        let h = (y + pad).clamp(1, tall);
        cv.px.truncate((w * h) as usize);
        (w, h, cv.px)
    }

    /// Draws the content of the card for one device (name, level, bar, connection, last 24
    /// hours) on a transparent canvas; the rounded background is drawn per frame, so it can
    /// glide and stretch from one device's card to the next.
    pub(super) fn render_card(&mut self, d: &DeviceStatus, now: u64, age: Option<&str>) -> (i32, i32, Vec<u32>) {
        self.ensure_fonts();
        if d.is_system() {
            return if d.kind == DeviceKind::Network {
                self.render_network_card(d)
            } else {
                self.render_sensor_card(d)
            };
        }
        let s = self.scale();
        let px = |v: f32| (v * s).round() as i32;
        self.render_dpi_hits.clear();
        let light = self.light;
        let fg = if light { rgb(0, 0, 0) } else { rgb(255, 255, 255) };
        let dim = if light { rgb(96, 96, 96) } else { rgb(170, 170, 170) };
        let track = if light { rgb(214, 214, 214) } else { rgb(80, 80, 80) };
        let grid = if light { rgb(200, 200, 200) } else { rgb(84, 84, 84) };
        let th = settings::threshold(SETTINGS_KEY, &d.key);
        let low = d.percent >= 0 && d.percent <= th && !d.charging && !d.awaiting_report;
        let accent = if d.awaiting_report {
            dim
        } else if low {
            ui::low_color(light)
        } else if light {
            rgb(16, 124, 16)
        } else {
            rgb(108, 203, 95)
        };
        let charge_c = if light { rgb(0, 95, 184) } else { rgb(96, 205, 255) };
        // The chart: green above the red-warning level, red at or below it (charging stays blue).
        let (ok_c, low_c) = (if light { rgb(16, 124, 16) } else { rgb(108, 203, 95) }, ui::low_color(light));
        let level_c = move |level: f64, charging: bool| {
            if charging {
                charge_c
            } else if level <= th as f64 {
                low_c
            } else {
                ok_c
            }
        };
        let Some(f) = self.fonts.as_ref() else { return (1, 1, vec![0]) };
        let (icon_f, name_f, big_f, small_f) = (f.card_icon, f.card_name, f.card_big, f.card_small);

        // As wide as the name needs, 300 to 400 px; longer names end in "…". Earbuds show their
        // case's level after the name, when they report it (the buds' levels are the big text).
        let pad = px(16.0);
        let buds = d
            .buds
            .filter(|_| d.connected && !d.asleep)
            .and_then(|b| b.case)
            .map(|(level, chg)| mask(&format!("{}{}", trf("Case {level}", &[("level", &format!("{level}%"))]), if chg { "⚡" } else { "" }), small_f, light));
        let buds_w = buds.as_ref().map_or(0, |m| m.w + px(10.0));
        let room = px(400.0) - 2 * pad - px(26.0) - buds_w;
        let mut name_text = d.name.clone();
        let mut name = mask(&name_text, name_f, light);
        let mut chars: Vec<char> = d.name.chars().collect();
        while name.w > room && chars.len() > 4 {
            chars.pop();
            name_text = format!("{}…", chars.iter().collect::<String>().trim_end());
            name = mask(&name_text, name_f, light);
        }
        let w = (name.w + buds_w + 2 * pad + px(26.0)).clamp(px(300.0), px(400.0));
        let chart_h = px(80.0);
        // Drawn on a tall canvas, then cut to the content's height plus the bottom margin.
        let tall = px(420.0);
        let mut cv = Canvas { w, h: tall, px: vec![0; (w * tall) as usize] };

        // Header: device glyph and name.
        let mut y = pad;
        let glyph = device_icon(d, icon_f, light);
        cv.draw(&glyph, pad, y + px(2.0), fg, 255);
        cv.draw(&name, pad + px(26.0), y, fg, 255);
        if let Some(b) = &buds {
            cv.draw(b, pad + px(26.0) + name.w + px(10.0), y + (name.h - b.h) / 2 + px(1.0), dim, 255);
        }
        y += px(34.0);

        // Big level (or the device's own word for it), the time left under it, then the bar.
        let big_text = if let Some(b) = d.buds.filter(|b| d.percent >= 0 && b.left >= 0 && b.right >= 0) {
            // Earbuds: each bud, labelled.
            format!("{}: {}%  {}: {}%", tr("L"), b.left, tr("R"), b.right)
        } else if d.percent >= 0 {
            format!("{}%", d.percent)
        } else if !d.level_text.is_empty() {
            d.level_text.clone()
        } else {
            "?".into()
        };
        let big = mask(&big_text, big_f, light);
        // Too long for the card at the big size (both buds): the name's size, on the same line.
        let (big, dy) = if big.w > w - 2 * pad {
            let small = mask(&big_text, name_f, light);
            let dy = (big.h - small.h) / 2;
            (small, dy)
        } else {
            (big, 0)
        };
        cv.draw(&big, pad, y + dy, if low || d.awaiting_report { accent } else { fg }, 255);
        let age_x = pad + big.w + px(12.0);
        if let Some(label) = age.and_then(|text| card_age_mask(text, small_f, light, w - pad - age_x)) {
            cv.draw(&label, age_x, y + dy + (big.h - label.h) / 2, dim, 255);
        }
        y += px(40.0);
        let series = self.history.series(&d.key);
        let read_now = d.has_live_state() && d.percent >= 0;
        let st = batteryhub::stats::compute(&series, read_now.then_some((d.percent, d.charging)));
        // Rate of the forecast: down on battery, up while charging (none when full or not read).
        let est = if !read_now || d.is_full() {
            None
        } else if d.charging {
            st.charge_estimate()
        } else {
            st.discharge_estimate()
        };
        let (show_chart, show_time) = card_opts(&d.key);
        let left_text = if !read_now || d.is_full() || !show_time {
            String::new()
        } else {
            match st.time_left(d.percent, d.charging) {
                Some((h, _)) if d.charging => trf("full in about {time}", &[("time", &fmt_hours(h))]),
                Some((h, _)) => trf("about {time} left", &[("time", &fmt_hours(h))]),
                None => tr("Time left: not enough data yet"),
            }
        };
        if !left_text.is_empty() {
            let left = mask(&left_text, small_f, light);
            cv.draw(&left, pad, y, if est.is_some() { fg } else { dim }, 255);
        }
        if show_time {
            y += px(22.0); // same layout for every device, so cards share one height
        } else {
            y -= px(4.0); // no time-left line: the bar moves up under the level
        }
        cv.fill_rrect(pad, y, w - pad, y + px(6.0), px(3.0), track, 255);
        if d.percent > 0 {
            let fill = pad + (w - 2 * pad) * d.percent.min(100) / 100;
            cv.fill_rrect(pad, y, fill.max(pad + px(6.0)), y + px(6.0), px(3.0), accent, 255);
        }
        y += px(18.0);

        // Connection and state.
        let mut line = tr(&d.via);
        if !d.awaiting_report {
            if d.charging {
                line.push_str(&format!(" · {}", if d.full { tr("Full") } else { tr("Charging") }));
            } else if d.asleep {
                line.push_str(&format!(" · {}", tr("Asleep")));
            } else if d.is_charging_estimated() {
                line.push_str(&format!(" · {}", if d.shows_full() { tr("Full") } else { tr("Charging") }));
            }
        }
        let via = mask(&line, small_f, light);
        cv.draw(&via, pad, y, dim, 255);
        // Whatever comes under the connection line starts below the text's real height, not
        // at a fixed offset: the small font is taller than the old line pitch at some scales.
        let mut below = y + via.h;
        if d.awaiting_report {
            let state = mask(&tr(AWAITING_REPORT_LABEL), small_f, light);
            y = below + px(2.0);
            cv.draw(&state, pad, y, dim, 255);
            below = y + state.h;
        }
        // The spare battery in the headset's dock, when there is one.
        if let Some(dock) = d.dock_text() {
            let t = mask(&trf("Dock battery: {dock}", &[("dock", &dock)]), small_f, light);
            y = below + px(2.0);
            cv.draw(&t, pad, y, dim, 255);
            below = y + t.h;
        }
        // The DPI stages the mouse keeps on board: one chip per stage, the stage in use
        // highlighted. A left click switches to that stage, a right click changes its DPI.
        if let Some(dpi) = d.dpi.as_ref().filter(|dpi| d.has_live_state() && !dpi.stages.is_empty()) {
            let chip_h = px(26.0);
            y = below + px(8.0);
            let label = mask(&tr("DPI"), small_f, light);
            cv.draw(&label, pad, y + (chip_h - label.h) / 2, dim, 255);
            let first = pad + label.w + px(10.0);
            let n = dpi.stages.len() as i32;
            let gap = px(4.0);
            let chip_w = ((w - pad - first - gap * (n - 1)) / n).clamp(px(30.0), px(56.0));
            let mut x = first;
            for (i, (_, v)) in dpi.stages.iter().enumerate() {
                let active = i == dpi.active;
                let hovered = !active && self.card_dpi_hover == Some(i);
                let (bg, tx) = if active {
                    (accent, if light { rgb(255, 255, 255) } else { rgb(24, 24, 24) })
                } else if hovered {
                    (if light { rgb(228, 228, 228) } else { rgb(64, 64, 64) }, fg)
                } else {
                    (track, fg)
                };
                cv.fill_rrect(x, y, x + chip_w, y + chip_h, px(5.0), bg, 255);
                let t = mask(&v.to_string(), small_f, light);
                cv.draw(&t, x + (chip_w - t.w) / 2, y + (chip_h - t.h) / 2, tx, 255);
                self.render_dpi_hits.push(DpiHit { x0: x, x1: x + chip_w, y0: y, y1: y + chip_h, stage: i });
                x += chip_w + gap;
            }
            y += chip_h + px(10.0);
        }
        if !show_chart {
            // No chart: the card ends under the connection line.
            self.card_chart_y = (i32::MIN / 2, i32::MIN / 2);
            let h = (y + px(18.0) + pad).min(tall);
            cv.px.truncate((w * h) as usize);
            return (w, h, cv.px);
        }
        // The chip row brings its own trailing gap, so the chart only needs the rest of the
        // usual distance to sit as close under it as under any other line.
        y += if self.render_dpi_hits.is_empty() { px(30.0) } else { px(6.0) };

        // The last 12 hours, now in the middle, and the next 12 hours as a forecast at the current
        // rate. Earbuds get one chart per bud, the left one over the right one. With the mouse on
        // the chart, the hour under it (level and change) replaces the title.
        let (from, to) = (now.saturating_sub(12 * 3600), now + 12 * 3600);
        let title_y = y;
        y += px(22.0);
        // (history key, side label, level now, charging now)
        let lanes: Vec<(String, Option<String>, i32, bool)> = match d.buds.filter(|_| d.connected) {
            Some(b) => vec![
                (format!("{}#L", d.key), Some(tr("L")), if read_now { b.left } else { -1 }, b.left_charging),
                (format!("{}#R", d.key), Some(tr("R")), if read_now { b.right } else { -1 }, b.right_charging),
            ],
            None => vec![(d.key.clone(), None, if read_now { d.percent } else { -1 }, d.charging)],
        };
        let lane_h = if lanes.len() > 1 { px(56.0) } else { chart_h };
        let lane_gap = px(12.0);
        let (x0, x1) = (pad, w - pad);
        let lw = px(2.0).max(2);
        let to_x = |t: u64| x0 + ((x1 - x0) as f32 * (t.saturating_sub(from) as f32 / (to - from) as f32).min(1.0)) as i32;
        let xm = to_x(now);
        let scrub = self.card_scrub.as_ref().filter(|(k, _)| *k == d.key).map(|(_, t)| *t);
        let first_top = y;
        let mut scrub_texts: Vec<(Option<String>, Option<f64>, Option<f64>)> = Vec::new();
        for (li, (key, label, level, charging)) in lanes.iter().enumerate() {
            let (top, bottom) = (y, y + lane_h);
            if li > 0 {
                // Solid line between the two buds' charts.
                let mid = top - lane_gap / 2;
                for x in x0..x1 {
                    cv.blend(x, mid, grid, 200);
                }
            }
            for gy in [top, (top + bottom) / 2, bottom] {
                let mut x = x0;
                while x < x1 {
                    cv.blend(x, gy, grid, 255);
                    x += px(4.0).max(2);
                }
            }
            let to_yf = |l: f64| bottom - ((bottom - top) as f64 * l.clamp(0.0, 100.0) / 100.0).round() as i32;
            let to_y = |l: u8| to_yf(l as f64);
            let lane_now = *level >= 0;
            let series = if label.is_none() { series.clone() } else { self.history.series(key) };
            let lane_est = if label.is_none() {
                est
            } else {
                let st = batteryhub::stats::compute(&series, lane_now.then_some((*level, *charging)));
                if !lane_now || *level >= 100 {
                    None
                } else if *charging {
                    st.charge_estimate()
                } else {
                    st.discharge_estimate()
                }
            };
            let segs = batteryhub::history::segments(&series, from, now);
            let curves: Vec<Vec<(batteryhub::history::Point, f64)>> = segs.iter().map(|s| batteryhub::history::curve(s)).collect();
            for line in &curves {
                for pair in line.windows(2) {
                    let ((a, ya), (b, yb)) = (pair[0], pair[1]);
                    // A smooth curve like the sensor charts'; each piece takes the colour of the
                    // reading it leads to.
                    cv.line(to_x(a.t), to_yf(ya), to_x(b.t), to_yf(yb), lw, level_c(b.level as f64, b.charging()));
                }
            }
            // Dotted "now" line in the middle.
            let mut yy = top;
            while yy < bottom {
                cv.blend(xm, yy, grid, 255);
                yy += px(4.0).max(2);
            }
            // Forecast: dashed, from the current level until empty (or full), then level.
            let level_now = (*level).clamp(0, 100) as f64;
            if let Some(e) = lane_est {
                let room = if *charging { 100.0 - level_now } else { level_now };
                let reach = now + ((room / e.rate) * 3600.0).min((to - now) as f64) as u64;
                let end_level = batteryhub::stats::project(level_now, e.rate, *charging, reach - now);
                // On battery the forecast turns red where it reaches the red-warning level.
                let th_f = th as f64;
                let cross = (!*charging && level_now > th_f && end_level < th_f)
                    .then(|| now + ((level_now - th_f) / e.rate * 3600.0) as u64)
                    .filter(|&t| t > now && t < reach);
                match cross {
                    Some(t) => {
                        cv.dashed(xm, to_yf(level_now), to_x(t), to_yf(th_f), lw, ok_c, px(5.0));
                        cv.dashed(to_x(t), to_yf(th_f), to_x(reach), to_yf(end_level), lw, low_c, px(5.0));
                    }
                    None => cv.dashed(xm, to_yf(level_now), to_x(reach), to_yf(end_level), lw, level_c(level_now, *charging), px(5.0)),
                }
                if reach < to {
                    cv.dashed(to_x(reach), to_yf(end_level), x1, to_yf(end_level), lw, level_c(end_level, *charging), px(5.0));
                }
            }
            if let Some(last) = segs.last().and_then(|s| s.last()) {
                cv.disc(to_x(last.t), to_y(last.level), px(3.5), level_c(last.level as f64, last.charging()));
            }
            if let Some(l) = label {
                let m = mask(l, small_f, light);
                cv.draw(&m, x0 + px(3.0), top + px(2.0), if lane_now { fg } else { dim }, 255);
            }
            // The hour under the mouse.
            if let Some(t) = scrub {
                let open_until = if lane_now { now } else { 0 };
                let value_at = |t: u64| -> Option<f64> {
                    if t <= now {
                        batteryhub::stats::level_at(&series, t, open_until).map(|p| p.level as f64)
                    } else {
                        lane_est.map(|e| batteryhub::stats::project(level_now, e.rate, *charging, t - now))
                    }
                };
                let sx = to_x(t);
                for yy in top..=bottom {
                    cv.blend(sx, yy, dim, 255);
                }
                let v = if t.abs_diff(now) < 90 && lane_now { Some(level_now) } else { value_at(t) };
                if let Some(v) = v {
                    // On the past side the dot sits on the curve; the title keeps the reading.
                    let y = curves.iter().find_map(|line| batteryhub::history::curve_at(line, t)).filter(|_| t <= now).unwrap_or(v);
                    cv.disc(sx, to_yf(y), px(3.5), level_c(v, *charging && t >= now));
                }
                scrub_texts.push((label.clone(), v, value_at(t.saturating_sub(3600))));
            }
            y = bottom + lane_gap;
        }
        let bottom = y - lane_gap;
        self.card_chart_y = (first_top, bottom);
        let title_text = match scrub {
            Some(t) => {
                let clock = if t.abs_diff(now) < 90 {
                    tr("Now")
                } else {
                    let l = batteryhub::dashboard::local(t);
                    format!("{:02}:{:02}", l.hour, l.minute)
                };
                let approx = if t > now { "≈ " } else { "" };
                let parts: Vec<String> = scrub_texts
                    .iter()
                    .map(|(label, v, before)| {
                        let side = label.as_ref().map(|l| format!("{l} ")).unwrap_or_default();
                        match v {
                            // One chart: the level and its change over the hour before.
                            Some(v) if label.is_none() => {
                                let change = before.map(|p| format!("   {} / 1 h", fmt_change(v - p))).unwrap_or_default();
                                format!("{approx}{}%{change}", v.round())
                            }
                            Some(v) => format!("{side}{approx}{}%", v.round()),
                            None if label.is_none() => tr("no reading"),
                            None => format!("{side}-"),
                        }
                    })
                    .collect();
                let forecast = if t > now && scrub_texts.iter().any(|p| p.1.is_some()) { format!("   ({})", tr("forecast")) } else { String::new() };
                format!("{clock}   {}{forecast}", parts.join("   "))
            }
            None => tr("Last 12 hours and the next 12 (forecast)"),
        };
        let title = mask(&title_text, small_f, light);
        cv.draw(&title, pad, title_y, if scrub.is_some() { fg } else { dim }, 255);
        y = bottom + px(10.0);
        let ago = mask(&tr("12h ago"), small_f, light);
        cv.draw(&ago, x0, y, dim, 255);
        let nowm = mask(&tr("Now"), small_f, light);
        cv.draw(&nowm, xm - nowm.w / 2, y, dim, 255);
        let ahead = mask(&tr("in 12h"), small_f, light);
        cv.draw(&ahead, x1 - ahead.w, y, dim, 255);
        // As much room under the bottom labels as above the header.
        let h = (y + px(14.0) + px(18.0)).min(tall);
        cv.px.truncate((w * h) as usize);
        (w, h, cv.px)
    }

    /// Shows the card for device `i` above (or below) its part of `strip`.
    pub(super) fn show_card(&mut self, i: usize, strip: HWND, from: i32, to: i32) {
        let Some(d) = self.strip_device(strip, i) else { return };
        if self.card.0.is_null() {
            self.card = create_card(self.main);
        }
        if self.card.0.is_null() {
            return;
        }
        let (content, next) = self.card_content(&d);
        let (w, h) = (content.w, content.h);
        unsafe {
            if let Some(seconds) = next {
                SetTimer(Some(self.main), TIMER_CARD_AGE, seconds * 1000, None);
            } else {
                let _ = KillTimer(Some(self.main), TIMER_CARD_AGE);
            }
            let mut rc = RECT::default();
            let _ = GetWindowRect(strip, &mut rc);
            let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
            let _ = GetMonitorInfoW(MonitorFromWindow(strip, MONITOR_DEFAULTTONEAREST), &mut mi);
            let gap = (8.0 * self.scale()) as i32;
            let work = mi.rcWork;
            let vertical = self.strip_vertical(strip);
            let (x, y, slide) = if vertical {
                // Beside the taskbar, level with the hovered device (no slide: it fades in).
                let mid = (mi.rcMonitor.left + mi.rcMonitor.right) / 2;
                let x = if rc.left < mid { rc.right + gap } else { rc.left - w - gap };
                let y = (rc.top + (from + to) / 2 - h / 2).clamp(work.top + gap, (work.bottom - h - gap).max(work.top));
                // Slides 10 px sideways, away from the taskbar.
                (x, y, (10.0 * self.scale()) as i32 * if x > rc.left { -1 } else { 1 })
            } else {
                let x = (rc.left + (from + to) / 2 - w / 2).clamp(work.left + gap, (work.right - w - gap).max(work.left));
                let y = if rc.top - h - gap >= work.top { rc.top - h - gap } else { rc.bottom + gap };
                // Slides 10 px towards its place: up when above the taskbar, down when below it.
                (x, y, (10.0 * self.scale()) as i32 * if y < rc.top { 1 } else { -1 })
            };
            let was_shown = self.card_anim.visible && self.card_anim.showing;
            self.card_dpi_hover = None;
            let old_key = self.card_anim.content.as_ref().map(|c| c.key.clone());
            let same = was_shown && old_key.as_deref() == Some(d.key.as_str());
            let old = std::mem::take(&mut self.card_anim);
            // Already open on another device: blend the old card into the new one. A switch while
            // another is still running starts from what is on screen now (no jump back), and the
            // card that is more visible at that moment is the one that fades out.
            let prev = match (&old.content, was_shown && !same) {
                (Some(c), true) => {
                    let outgoing = match (&old.prev, old.at) {
                        (Some((_, _, p)), Some(at)) if at.elapsed().as_secs_f32() * 1000.0 < CARD_CROSS_MS * 0.5 => p.clone(),
                        _ => c.clone(),
                    };
                    let (dx, dw) = if old.drawn.1 > 0 { old.drawn } else { (old.x, c.w) };
                    Some((dx, dw, outgoing))
                }
                _ => None,
            };
            let crossing = prev.is_some();
            let prev_y = if old.drawn.1 > 0 { old.drawn_y } else { old.y };
            let prev_h = if old.drawn_h > 0 { old.drawn_h } else { old.content.as_ref().map_or(h, |c| c.h) };
            let (bg, border) = self.card_colors(self.bar_of(strip));
            let radius = (8.0 * self.scale()).round() as i32;
            let scale = self.scale();
            self.card_anim =
                CardAnim {
                at: old.at,
                showing: true,
                visible: true,
                x,
                y,
                slide,
                content: Some(content),
                prev,
                drawn: old.drawn,
                vertical,
                prev_y,
                drawn_y: old.drawn_y,
                prev_h,
                drawn_h: old.drawn_h,
                bg,
                border,
                radius,
                scale,
            };
            if crossing {
                self.card_anim.at = Some(Instant::now());
                SetTimer(Some(self.main), TIMER_CARD, 15, None);
            } else if same && self.card_anim.at.is_none() {
                // Same device, new values: swap the content at once.
                self.card_frame(1.0);
            } else if was_shown && !same {
                // Another device whose card has another height (e.g. earbuds with two charts):
                // no cross-fade between those, so the new card takes over at once. Before, it
                // kept showing the old device, or picked up the old card's half-done animation.
                self.card_anim.at = None;
                self.card_frame(1.0);
            } else {
                if !was_shown {
                    self.card_anim.at = Some(Instant::now());
                    self.card_frame(0.0);
                }
                SetTimer(Some(self.main), TIMER_CARD, 15, None);
            }
            let _ = SetWindowPos(self.card, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW);
        }
    }

    pub(super) fn point_in_window(hwnd: HWND, pt: POINT) -> bool {
        if hwnd.0.is_null() {
            return false;
        }
        unsafe {
            let mut rc = RECT::default();
            IsWindowVisible(hwnd).as_bool() && GetWindowRect(hwnd, &mut rc).is_ok() && PtInRect(&rc, pt).as_bool()
        }
    }

    pub(super) fn strip_windows(&self) -> impl Iterator<Item = HWND> + '_ {
        std::iter::once(self.strip)
            .chain(self.mirrors.iter().chain(&self.parked).chain(&self.sensor_strips).map(|m| m.1))
    }

    /// A low-level hook is only needed while a clicked card is waiting for an outside click. It is
    /// installed on this thread, which already has the message loop the hook call needs.
    pub(super) fn watch_outside_click(&mut self) {
        if self.click_hook.is_some() {
            return;
        }
        unsafe {
            if let Ok(hook) = SetWindowsHookExW(WH_MOUSE_LL, Some(click_hook_proc), None, 0) {
                self.click_hook = Some(hook);
            }
        }
    }

    pub(super) fn stop_watching_clicks(&mut self) {
        if let Some(hook) = self.click_hook.take() {
            unsafe {
                let _ = UnhookWindowsHookEx(hook);
            }
        }
    }

    /// A click outside the card (in another program, on the desktop, on another taskbar button)
    /// closes it, like Windows 11's Control Center. Clicks on the card (chart scrubbing, its menu)
    /// and on our strips (where click_device handles the toggle) are left alone.
    pub(super) fn outside_click(&mut self, pt: POINT) {
        if self.card_pinned.is_none() || self.card_dismiss != settings::CardDismiss::OutsideClick {
            return;
        }
        if Self::point_in_window(self.card, pt) || self.strip_windows().any(|s| Self::point_in_window(s, pt)) {
            return;
        }
        dbg_log("click outside the card");
        self.hide_tip();
    }

    /// The mouse left the strip. An open card stays while the mouse moves onto it (the gap
    /// between the two is crossed in a moment); TIMER_AWAY then watches where it is.
    pub(super) fn leave_strip(&mut self) {
        self.tracking = false;
        // The mouse is off the strip: drop the highlight. A hover card (and a clicked card in the
        // "mouse leaves" mode) gets the away timer; the default clicked card waits for a click.
        self.set_hovered(HWND::default(), None);
        if !self.card.0.is_null() && self.card_anim.visible && self.card_anim.showing {
            if closes_when_away(self.card_pinned.is_some(), self.card_dismiss) {
                self.card_away = Some(Instant::now());
                unsafe {
                    SetTimer(Some(self.main), TIMER_AWAY, 50, None);
                }
            }
        } else {
            self.hide_tip();
        }
    }

    /// TIMER_AWAY: keeps the card while the mouse is on it, and closes it once the mouse has been
    /// on neither the card nor the strip for a moment.
    pub(super) fn away_step(&mut self) {
        let mut pt = POINT::default();
        if unsafe { GetCursorPos(&mut pt) }.is_ok() {
            self.away_step_at(unsafe { WindowFromPoint(pt) }, Instant::now());
        }
    }

    pub(super) fn away_step_at(&mut self, under: HWND, now: Instant) {
        // A clicked card in the default mode is not bound to the mouse at all; a chip menu
        // or the in-place DPI editor keeps it open as well, wherever the mouse is.
        if !closes_when_away(self.card_pinned.is_some(), self.card_dismiss)
            || self.card_menu
            || batteryhub::dpi_inline::is_open()
        {
            self.card_away = None;
            return;
        }
        // WindowFromPoint skips hidden windows, including an auto-hidden strip.
        if self.card_anim.showing && !under.0.is_null()
            && (under == self.card || self.strip_windows().any(|strip| under == strip))
        {
            self.card_away = None;
            return;
        }
        self.set_card_scrub(None);
        let since = *self.card_away.get_or_insert(now);
        if now.duration_since(since).as_millis() >= CARD_AWAY_MS {
            self.hide_tip();
        }
    }

    /// Mouse on the card: the hour under it on the chart (whole hours, or now) is shown.
    pub(super) fn card_mouse(&mut self) {
        let Some(content) = self.card_anim.content.clone() else { return };
        if !self.card_anim.showing || self.card_anim.prev.is_some() {
            return;
        }
        self.card_away = None;
        // A sensor's chart has no hours to pick.
        if content.key.starts_with(batteryhub::sysmon::SYS_PREFIX) {
            return;
        }
        let (mut pt, mut rc) = (POINT::default(), RECT::default());
        unsafe {
            if GetCursorPos(&mut pt).is_err() || GetWindowRect(self.card, &mut rc).is_err() {
                return;
            }
        }
        let (cx, cy) = (pt.x - rc.left, pt.y - rc.top);
        // Over a DPI chip: highlight it, and leave the chart's hour alone.
        let slot = content.dpi_hits.iter().find(|h| cx >= h.x0 && cx <= h.x1 && cy >= h.y0 && cy <= h.y1).map(|h| h.stage);
        self.set_card_dpi_hover(slot);
        if slot.is_some() {
            return;
        }
        let pad = (16.0 * self.card_anim.scale).round() as i32;
        let (x0, x1) = (pad, content.w - pad);
        let (top, bottom) = self.card_chart_y;
        let on_chart = card_opts(&content.key).0 && cy >= top - pad && cy <= bottom + pad && cx >= x0 - pad / 2 && cx <= x1 + pad / 2;
        let pick = on_chart.then(|| {
            let now = batteryhub::history::now_secs();
            let f = ((cx - x0) as f64 / (x1 - x0).max(1) as f64).clamp(0.0, 1.0);
            (content.key.clone(), snap_hour(now.saturating_sub(12 * 3600) as f64 + f * 24.0 * 3600.0, now))
        });
        self.set_card_scrub(pick);
    }

    pub(super) fn set_card_scrub(&mut self, pick: Option<(String, u64)>) {
        if self.card_scrub == pick {
            return;
        }
        self.card_scrub = pick;
        // Draws the card again with (or without) the hour, in place.
        let Some(key) = self.card_anim.content.as_ref().map(|c| c.key.clone()) else { return };
        let Some(d) = self.devices.get(&key).map(|t| t.status.clone()) else { return };
        let (content, _) = self.card_content(&d);
        if self.card_anim.content.as_ref().is_some_and(|c| c.w == content.w && c.h == content.h) {
            self.card_anim.content = Some(content);
            if self.card_anim.at.is_none() {
                self.card_frame(1.0);
            }
        }
    }

    /// The DPI chip under the mouse changes: draws the card again with that chip highlighted.
    pub(super) fn set_card_dpi_hover(&mut self, hover: Option<usize>) {
        if self.card_dpi_hover == hover {
            return;
        }
        self.card_dpi_hover = hover;
        let Some(key) = self.card_anim.content.as_ref().map(|c| c.key.clone()) else { return };
        let Some(d) = self.devices.get(&key).map(|t| t.status.clone()) else { return };
        let (content, _) = self.card_content(&d);
        if self.card_anim.content.as_ref().is_some_and(|c| c.w == content.w && c.h == content.h) {
            self.card_anim.content = Some(content);
            if self.card_anim.at.is_none() {
                self.card_frame(1.0);
            }
        }
    }

    /// The DPI chip under the mouse right now (for the hand cursor).
    pub(super) fn card_dpi_cursor(&self) -> bool {
        let Some(content) = self.card_anim.content.clone() else { return false };
        if !self.card_anim.showing || content.dpi_hits.is_empty() {
            return false;
        }
        self.card_dpi_slot(&content).is_some()
    }

    /// The chip under the mouse: (stage, its DPI).
    pub(super) fn card_dpi_slot(&self, content: &CardContent) -> Option<(usize, u16)> {
        let (mut pt, mut rc) = (POINT::default(), RECT::default());
        unsafe {
            if GetCursorPos(&mut pt).is_err() || GetWindowRect(self.card, &mut rc).is_err() {
                return None;
            }
        }
        let (cx, cy) = (pt.x - rc.left, pt.y - rc.top);
        let stage = content.dpi_hits.iter().find(|h| cx >= h.x0 && cx <= h.x1 && cy >= h.y0 && cy <= h.y1)?.stage;
        let dpi = self.devices.get(&content.key)?.status.dpi.as_ref()?;
        let value = dpi.stages.get(stage)?.1;
        Some((stage, value))
    }

    /// Left click on a DPI chip: the mouse switches to that stage.
    pub(super) fn card_click(&mut self) {
        let Some(content) = self.card_anim.content.clone() else { return };
        let Some((slot, value)) = self.card_dpi_slot(&content) else { return };
        let Some(d) = self.devices.get(&content.key) else { return };
        if d.status.dpi.as_ref().map(|s| s.active) == Some(slot) {
            return;
        }
        let Some((vid, pid)) = d.status.hw else { return };
        if batteryhub::drivers::razer::BUSY.swap(true, std::sync::atomic::Ordering::Relaxed) {
            return;
        }
        let key = content.key.clone();
        let main = self.main;
        batteryhub::window_results::spawn(main, WM_DPI_DONE, move || {
            let dpi = if vid == 0x046D { batteryhub::drivers::logitech::set_dpi(&key, value) } else { batteryhub::drivers::razer::set_dpi_stage(vid, pid, slot) };
            batteryhub::drivers::razer::BUSY.store(false, std::sync::atomic::Ordering::Relaxed);
            (key, dpi)
        });
    }

    /// Right click on a DPI chip: its menu ("Modify DPI") opens at the cursor, and choosing it puts
    /// the in-place editor onto that chip. Returns false when the click was not on a chip (the
    /// window's own context menu opens then).
    pub(super) fn card_right_click(&mut self) -> bool {
        let Some(content) = self.card_anim.content.clone() else { return false };
        let Some((slot, value)) = self.card_dpi_slot(&content) else { return false };
        let Some(d) = self.devices.get(&content.key) else { return false };
        let Some((vid, pid)) = d.status.hw else { return false };
        let Some(hit) = content.dpi_hits.iter().find(|h| h.stage == slot) else { return false };
        let (mut pt, mut rc) = (POINT::default(), RECT::default());
        unsafe {
            if GetCursorPos(&mut pt).is_err() || GetWindowRect(self.card, &mut rc).is_err() {
                return false;
            }
        }
        let anchor = RECT { left: rc.left + hit.x0, top: rc.top + hit.y0, right: rc.left + hit.x1, bottom: rc.top + hit.y1 };
        // The card must stay while the menu is open and while the editor has the keyboard.
        self.card_menu = true;
        let chosen = unsafe { show_dpi_menu(self.card) };
        self.card_menu = false;
        if !chosen {
            return true;
        }
        batteryhub::dpi_inline::open(self.main, WM_DPI_DONE, vid, pid, slot, value, content.key.clone(), anchor);
        true
    }

    /// A DPI write finished: the device shows the stages the mouse reports now.
    pub(super) fn on_dpi_done(&mut self, key: String, dpi: Option<DpiState>) {
        let Some(t) = self.devices.get_mut(&key) else { return };
        if let Some(dpi) = dpi {
            t.status.dpi = Some(dpi);
        }
        if self.card_anim.content.as_ref().map(|c| c.key.as_str()) != Some(key.as_str()) {
            return;
        }
        let Some(d) = self.devices.get(&key).map(|t| t.status.clone()) else { return };
        let (content, _) = self.card_content(&d);
        if self.card_anim.content.as_ref().is_some_and(|c| c.w == content.w && c.h == content.h) {
            self.card_anim.content = Some(content);
            if self.card_anim.at.is_none() {
                self.card_frame(1.0);
            }
        }
    }

    /// Fades the card out (then hides it).
    pub(super) fn hide_card(&mut self) {
        // The in-place DPI editor sits on the card: it stays until that one is done.
        if batteryhub::dpi_inline::is_open() {
            return;
        }
        if self.card.0.is_null() || !self.card_anim.visible || !self.card_anim.showing {
            return;
        }
        // A switch that is still running ends where it is: the fade-out starts from that frame.
        if self.card_anim.prev.take().is_some() {
            self.card_frame(1.0);
        }
        self.card_dpi_hover = None;
        self.card_anim.showing = false;
        self.card_anim.at = Some(Instant::now());
        unsafe {
            let _ = KillTimer(Some(self.main), TIMER_CARD_AGE);
            SetTimer(Some(self.main), TIMER_CARD, 15, None);
        }
    }

    /// One animation frame: `t` 0..1 of the running fade-in (with a short rise), fade-out, or
    /// switch between devices (background glides and stretches, contents cross-fade). Drawn
    /// straight into the card's bitmap: no allocation per frame.
    pub(super) fn card_frame(&mut self, t: f32) {
        let Some(content) = self.card_anim.content.clone() else { return };
        if self.card.0.is_null() {
            return;
        }
        let t = t.clamp(0.0, 1.0);
        let a = &self.card_anim;
        let (bg, border, radius, scale) = (a.bg, a.border, a.radius, a.scale);
        let h = content.h;
        let (pos, size, bx, bw, layers, alpha): (POINT, SIZE, i32, i32, Vec<Layer>, u8);
        let (drawn_y, bh): (i32, i32);
        if let (true, Some((ox, ow, old))) = (a.showing, &a.prev) {
            // Ease in-out, like the taskbar's window previews moving between buttons.
            let e = if t < 0.5 { 4.0 * t * t * t } else { 1.0 - (-2.0 * t + 2.0).powi(3) / 2.0 };
            let lerp = |p: i32, q: i32| p + ((q - p) as f32 * e).round() as i32;
            let (cx, cw) = (lerp(*ox, a.x), lerp(*ow, content.w));
            // Old content blurs away while the new one comes into focus.
            let (ro, rn) = ((BLUR_MAX * e * scale).round() as i32, (BLUR_MAX * (1.0 - e) * scale).round() as i32);
            // Height and top glide together: above the taskbar the bottom edge stays put, beside
            // a vertical one the card stays centred on the device it moves to.
            let (cy, ch) = (lerp(a.prev_y, a.y), lerp(a.prev_h, h).max(1));
            if a.vertical {
                // Devices are above one another: the whole card glides to the new one.
                pos = POINT { x: cx, y: cy };
                size = SIZE { cx: cw, cy: ch };
                (bx, bw) = (0, cw);
            } else {
                let (ux0, ux1) = (a.x.min(*ox), (a.x + content.w).max(ox + ow));
                pos = POINT { x: ux0, y: cy };
                size = SIZE { cx: ux1 - ux0, cy: ch };
                (bx, bw) = (cx - ux0, cw);
            }
            (drawn_y, bh) = (cy, ch);
            layers = vec![(old.clone(), 1.0 - e, ro), (content.clone(), e, rn)];
            alpha = 255;
            self.card_anim.drawn = (cx, cw);
        } else {
            let ease = 1.0 - (1.0 - t).powi(3); // ease-out cubic, like Windows 11 flyouts
            let (fade, dy) = if a.showing { (ease, a.slide as f32 * (1.0 - ease)) } else { (1.0 - t, 0.0) };
            // Comes into focus while appearing, goes slightly out of focus while disappearing.
            let r = if a.showing { BLUR_MAX * (1.0 - ease) } else { BLUR_MAX * 0.6 * t };
            let d = dy.round() as i32;
            (drawn_y, bh) = (a.y, h);
            pos = if a.vertical { POINT { x: a.x + d, y: a.y } } else { POINT { x: a.x, y: a.y + d } };
            size = SIZE { cx: content.w, cy: h };
            (bx, bw) = (0, content.w);
            layers = vec![(content.clone(), 1.0, (r * scale).round() as i32)];
            alpha = (fade * 255.0).round() as u8;
            self.card_anim.drawn = (a.x, content.w);
        }
        self.card_anim.drawn_y = drawn_y;
        self.card_anim.drawn_h = bh;
        let surface = match self.card_surface.take() {
            Some(s) if s.w >= size.cx && s.h >= size.cy => Some(s),
            // A quarter more than needed now: switching between neighbouring devices (the usual
            // case) then reuses the bitmap.
            _ => Surface::new(size.cx + content.w / 4, size.cy),
        };
        let Some(mut surface) = surface else { return };
        let stride = surface.w as usize;
        let dst = surface.pixels();
        let bgc = CardBg { bx, bw, h: bh, radius, bg, border };
        let t0 = Instant::now();
        compose_card(dst, stride, size.cx, size.cy, &bgc, &layers, &mut self.blur_scratch);
        let t1 = Instant::now();
        surface.present(self.card, pos, size, alpha);
        prof::add(&prof::FRAMES, 1);
        prof::add(&prof::COMPOSE_US, (t1 - t0).as_micros() as u64);
        prof::add(&prof::PRESENT_US, t1.elapsed().as_micros() as u64);
        self.card_surface = Some(surface);
    }

    /// TIMER_CARD: advances the card's animation; stops the timer (and hides) when done.
    pub(super) fn card_step(&mut self) {
        let Some(at) = self.card_anim.at else {
            unsafe {
                let _ = KillTimer(Some(self.main), TIMER_CARD);
            }
            return;
        };
        let total = match (self.card_anim.showing, self.card_anim.prev.is_some()) {
            (true, true) => CARD_CROSS_MS,
            (true, false) => CARD_SHOW_MS,
            _ => CARD_HIDE_MS,
        };
        let t = at.elapsed().as_secs_f32() * 1000.0 / total;
        self.card_frame(t);
        if t >= 1.0 {
            self.card_anim.at = None;
            if self.card_anim.prev.take().is_some() {
                self.card_frame(1.0); // end of a cross-fade: only the new card, at its own size
            }
            unsafe {
                let _ = KillTimer(Some(self.main), TIMER_CARD);
                if !self.card_anim.showing {
                    let _ = ShowWindow(self.card, SW_HIDE);
                    prof::report();
                    // Closed: the bitmap, blur buffers and cached contents go back to Windows.
                    self.card_anim = CardAnim::default();
                    self.card_surface = None;
                    self.blur_scratch = BlurScratch::default();
                    self.card_cache.clear();
                }
            }
        }
    }

    // ---- hover tooltip -------------------------------------------------------------------------

    pub(super) fn create_tooltip(&mut self) {
        unsafe {
            let Ok(tip) = CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
                TOOLTIPS_CLASSW,
                None,
                WS_POPUP | WINDOW_STYLE(TTS_ALWAYSTIP | TTS_NOPREFIX),
                0,
                0,
                0,
                0,
                Some(self.main),
                None,
                GetModuleHandleW(None).ok().map(|m| m.into()),
                None,
            ) else {
                return;
            };
            let mut ti = tool_info(self.main, &mut [0u16]);
            SendMessageW(tip, TTM_ADDTOOLW, None, Some(LPARAM(&mut ti as *mut _ as isize)));
            SendMessageW(tip, TTM_SETMAXTIPWIDTH, None, Some(LPARAM(480)));
            self.tip = tip;
        }
    }

    /// The tooltip of notification-area icon `i`.
    pub(super) fn tip_text(&self, i: usize) -> String {
        self.visible().get(i).map_or_else(|| tr("BatteryHub: no devices found"), |d| tip_of(d, self.temperature_unit))
    }

    /// Mouse at (x, y) on a strip: the device under it (along x, or along y on a vertical taskbar).
    pub(super) fn hover(&mut self, on: HWND, x: i32, y: i32) {
        if MENU_OPEN.load(std::sync::atomic::Ordering::Relaxed) {
            return;
        }
        let vertical = self.strip_vertical(on);
        if self.drag.is_some() {
            self.drag_to(if vertical { y } else { x });
            return;
        }
        let x = if vertical { y } else { x };
        let hit = self.view(on).and_then(|v| v.hits.iter().find(|h| x >= h.0 && x < h.1).map(|h| (h.2, h.0, h.1)));
        let under = hit.and_then(|h| self.strip_device(on, h.0));
        let mode = under.as_ref().map_or(settings::CardOpen::HoverCard, |d| settings::card_open(SETTINGS_KEY, &d.key));
        self.card_away = None;
        // A clicked card in mouse-leave mode keeps its timer across strip visits. Auto-hide can
        // move the strip away without a corresponding WM_MOUSELEAVE.
        if self.card_pinned.is_some() {
            self.set_hovered(HWND::default(), None);
            return;
        }
        unsafe {
            let _ = KillTimer(Some(self.main), TIMER_AWAY);
        }
        // The hover highlight (like Windows' own taskbar buttons) in every mode, "Nothing" included.
        self.set_hovered(on, hit.map(|(index, _, _)| index));
        if self.tip.0.is_null() {
            return;
        }
        if on != self.tip_on {
            self.tip_on = on;
            self.tracking = false;
            self.tip_for = None;
        }
        unsafe {
            if !self.tracking {
                let mut tme = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: on, dwHoverTime: 0 };
                self.tracking = TrackMouseEvent(&mut tme).is_ok();
            }
            let key = hit.map(|h| h.0).unwrap_or(usize::MAX);
            if self.tip_for == Some(key) {
                return;
            }
            self.tip_for = Some(key);
            // The card (name, level, last 24 hours) above the hovered device, or the short
            // tooltip, or nothing (the device's "On hover" setting); nothing between devices.
            match (hit, mode) {
                (Some((i, from, to)), settings::CardOpen::HoverCard) => {
                    self.tooltip_off();
                    self.show_card(i, on, from, to)
                }
                (Some((i, from, to)), settings::CardOpen::HoverTip) => {
                    self.hide_card();
                    self.tooltip_on(i, on, from, to);
                }
                _ => {
                    self.tooltip_off();
                    self.hide_card()
                }
            }
        }
    }

    /// A click on a device with "Card on click": open its card and keep it there (#439).
    pub(super) fn click_device(&mut self, strip: HWND, x: i32, y: i32) {
        if MENU_OPEN.load(std::sync::atomic::Ordering::Relaxed) || self.moving.is_some() {
            return;
        }
        let pos = if self.strip_vertical(strip) { y } else { x };
        let hit = self.view(strip).and_then(|v| v.hits.iter().find(|h| pos >= h.0 && pos < h.1).map(|h| (h.2, h.0, h.1)));
        let Some((i, from, to)) = hit else {
            if self.card_pinned.is_some() {
                self.hide_tip();
            }
            return;
        };
        let Some(key) = self.strip_device(strip, i).map(|d| d.key) else { return };
        let on = settings::card_open(SETTINGS_KEY, &key) == settings::CardOpen::Click;
        dbg_log(&format!("click: {key} card_on_click={on}"));
        if !on {
            // Clicking a device that does not use a click card is still an interaction elsewhere.
            if self.card_pinned.is_some() {
                self.hide_tip();
            }
            return;
        }
        // By key: the device's place changes when others appear or leave.
        if self.card_pinned.as_ref().is_some_and(|(k, s)| *k == key && *s == strip) {
            self.hide_tip();
            return;
        }
        self.tooltip_off();
        self.show_card(i, strip, from, to);
        self.card_pinned = Some((key.clone(), strip));
        self.watch_card_dismissal(settings::card_dismiss(SETTINGS_KEY, &key));
        // The click card is independent of hover: no highlighted strip under the pinned card.
        self.set_hovered(HWND::default(), None);
    }

    pub(super) fn watch_card_dismissal(&mut self, mode: settings::CardDismiss) {
        self.card_dismiss = mode;
        self.card_away = None;
        if mode == settings::CardDismiss::OutsideClick {
            unsafe {
                let _ = KillTimer(Some(self.main), TIMER_AWAY);
            }
            self.watch_outside_click();
        } else {
            self.stop_watching_clicks();
            unsafe {
                SetTimer(Some(self.main), TIMER_AWAY, 50, None);
            }
        }
    }

    /// The short tooltip ("Mouse: 80% (charging)") above (or beside) device `i` of `strip`.
    pub(super) fn tooltip_on(&mut self, i: usize, strip: HWND, from: i32, to: i32) {
        unsafe {
            ui::set_tooltip_theme(self.tip, !self.light);
            let text = self.strip_device(strip, i).map_or_else(|| tr("BatteryHub: no devices found"), |d| tip_of(&d, self.temperature_unit));
            let mut text: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
            let mut ti = tool_info(self.main, &mut text);
            SendMessageW(self.tip, TTM_UPDATETIPTEXTW, None, Some(LPARAM(&mut ti as *mut _ as isize)));
            SendMessageW(self.tip, TTM_TRACKACTIVATE, Some(WPARAM(1)), Some(LPARAM(&mut ti as *mut _ as isize)));
            let size = SendMessageW(self.tip, TTM_GETBUBBLESIZE, None, Some(LPARAM(&mut ti as *mut _ as isize))).0;
            let (tw, th) = ((size & 0xFFFF) as i32, ((size >> 16) & 0xFFFF) as i32);
            let mut rc = RECT::default();
            let _ = GetWindowRect(strip, &mut rc);
            let gap = (4.0 * self.scale()) as i32;
            let (cx, cy) = if self.strip_vertical(strip) {
                let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
                let _ = GetMonitorInfoW(MonitorFromWindow(strip, MONITOR_DEFAULTTONEAREST), &mut mi);
                let left_side = rc.left < (mi.rcMonitor.left + mi.rcMonitor.right) / 2;
                (if left_side { rc.right + gap } else { rc.left - tw - gap }, rc.top + (from + to) / 2 - th / 2)
            } else {
                let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
                let _ = GetMonitorInfoW(MonitorFromWindow(strip, MONITOR_DEFAULTTONEAREST), &mut mi);
                let above = rc.top - th - gap >= mi.rcMonitor.top;
                (rc.left + (from + to) / 2 - tw / 2, if above { rc.top - th - gap } else { rc.bottom + gap })
            };
            let pos = ((cy as u32 & 0xFFFF) << 16) | (cx as u32 & 0xFFFF);
            SendMessageW(self.tip, TTM_TRACKPOSITION, None, Some(LPARAM(pos as isize)));
        }
    }

    pub(super) fn tooltip_off(&mut self) {
        if !self.tip.0.is_null() {
            unsafe {
                let mut ti = tool_info(self.main, &mut [0u16]);
                SendMessageW(self.tip, TTM_TRACKACTIVATE, Some(WPARAM(0)), Some(LPARAM(&mut ti as *mut _ as isize)));
            }
        }
    }

    pub(super) fn hide_tip(&mut self) {
        self.set_hovered(HWND::default(), None);
        self.card_pinned = None;
        self.card_away = None;
        self.card_scrub = None;
        self.stop_watching_clicks();
        unsafe {
            let _ = KillTimer(Some(self.main), TIMER_AWAY);
        }
        self.hide_card();
        self.tracking = false;
        self.tip_for = None;
        if !self.tip.0.is_null() {
            unsafe {
                let mut ti = tool_info(self.main, &mut [0u16]);
                SendMessageW(self.tip, TTM_TRACKACTIVATE, Some(WPARAM(0)), Some(LPARAM(&mut ti as *mut _ as isize)));
            }
        }
    }

    /// After a menu closes, re-arm the strip under the cursor. `hide_tip` clears tracking, and if
    /// the mouse has not moved since the right-click no MOUSEMOVE comes to do it: the widget then
    /// looks dead until the pointer is nudged.
    pub(super) fn after_menu(&mut self) {
        let mut pt = POINT::default();
        if !unsafe { GetCursorPos(&mut pt) }.is_ok() {
            return;
        }
        let strips: Vec<HWND> = std::iter::once(self.strip)
            .chain(self.mirrors.iter().chain(&self.parked).chain(&self.sensor_strips).map(|m| m.1))
            .collect();
        for strip in strips {
            if strip.0.is_null() || !unsafe { IsWindow(Some(strip)) }.as_bool() {
                continue;
            }
            let mut rc = RECT::default();
            if unsafe { GetWindowRect(strip, &mut rc) }.is_ok() && unsafe { PtInRect(&rc, pt) }.as_bool() {
                let mut at = pt;
                let _ = unsafe { ScreenToClient(strip, &mut at) };
                self.hover(strip, at.x, at.y);
                break;
            }
        }
    }
}

/// The label and seconds until it changes. The units match the dashboard's relative times.
pub(super) fn card_measurement_age(at: u64, now: u64) -> (String, u32) {
    let elapsed = now.saturating_sub(at);
    if elapsed < 90 {
        return (tr("just now"), (90 - elapsed) as u32);
    }
    let (unit, step) = if elapsed < 3600 {
        (n_("min"), 60)
    } else if elapsed < 48 * 3600 {
        (n_("h"), 3600)
    } else {
        (n_("d"), 86_400)
    };
    let age = trf("{time} ago", &[("time", &format!("{} {}", elapsed / step, tr(unit)))]);
    (trf("measured {age}", &[("age", &age)]), (step - elapsed % step) as u32)
}

/// What the card of a device holds: (battery chart, time left). "Battery only" turns both off.
pub(super) fn card_opts(key: &str) -> (bool, bool) {
    if settings::battery_only(SETTINGS_KEY, key) {
        return (false, false);
    }
    (settings::card_chart(SETTINGS_KEY, key), settings::card_time(SETTINGS_KEY, key))
}

pub(super) fn tool_info(owner: HWND, text: &mut [u16]) -> TTTOOLINFOW {
    TTTOOLINFOW {
        cbSize: size_of::<TTTOOLINFOW>() as u32,
        uFlags: TTF_TRACK | TTF_ABSOLUTE,
        hwnd: owner,
        uId: 1,
        lpszText: windows::core::PWSTR(text.as_mut_ptr()),
        ..Default::default()
    }
}

/// The hover card's animation: what it shows, where it ends up, and how far it slides.
#[derive(Default)]
pub(super) struct CardAnim {
    /// Start of the running fade, None when it is at rest.
    pub(super) at: Option<Instant>,
    /// Fading in (true) or out.
    pub(super) showing: bool,
    /// On screen (or fading out).
    pub(super) visible: bool,
    pub(super) x: i32,
    pub(super) y: i32,
    pub(super) slide: i32,
    pub(super) content: Option<Rc<CardContent>>,
    /// While switching devices: where the background started (x, width) and the previous card's
    /// content, fading out as the background glides to the new card.
    pub(super) prev: Option<(i32, i32, Rc<CardContent>)>,
    /// Background drawn in the last frame (screen x, width): the next switch starts there.
    pub(super) drawn: (i32, i32),
    /// Vertical taskbar: the card sits beside it, switches glide up / down (from `prev_y`, the
    /// screen y drawn when the switch started) and it slides in sideways.
    pub(super) vertical: bool,
    pub(super) prev_y: i32,
    pub(super) drawn_y: i32,
    /// Height drawn when the switch started, and in the last frame: cards of different height
    /// (earbuds have two charts) glide from one height to the other.
    pub(super) prev_h: i32,
    pub(super) drawn_h: i32,
    pub(super) bg: COLORREF,
    pub(super) border: COLORREF,
    pub(super) radius: i32,
    /// DPI scale of the monitor the card is on.
    pub(super) scale: f32,
}

/// The card's bitmap and memory DC, kept while the card is open.
pub(super) struct Surface {
    pub(super) dc: HDC,
    pub(super) bmp: HBITMAP,
    pub(super) old: HGDIOBJ,
    pub(super) bits: *mut u32,
    pub(super) w: i32,
    pub(super) h: i32,
}

impl Surface {
    pub(super) fn new(w: i32, h: i32) -> Option<Self> {
        unsafe {
            let dc = CreateCompatibleDC(None);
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
            match CreateDIBSection(Some(dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) {
                Ok(bmp) if !bits.is_null() => {
                    let old = SelectObject(dc, HGDIOBJ(bmp.0));
                    Some(Surface { dc, bmp, old, bits: bits.cast(), w, h })
                }
                _ => {
                    let _ = DeleteDC(dc);
                    None
                }
            }
        }
    }

    pub(super) fn pixels(&mut self) -> &mut [u32] {
        unsafe { std::slice::from_raw_parts_mut(self.bits, (self.w * self.h) as usize) }
    }

    /// Shows the top-left `size` of the bitmap at `pt` (screen coordinates) with opacity `alpha`.
    pub(super) fn present(&self, hwnd: HWND, pt: POINT, size: SIZE, alpha: u8) {
        unsafe {
            let _ = GdiFlush();
            let src = POINT::default();
            let bf = BLENDFUNCTION { BlendOp: AC_SRC_OVER as u8, BlendFlags: 0, SourceConstantAlpha: alpha, AlphaFormat: AC_SRC_ALPHA as u8 };
            let _ = UpdateLayeredWindow(hwnd, None, Some(&pt), Some(&size), Some(self.dc), Some(&src), COLORREF(0), Some(&bf), ULW_ALPHA);
        }
    }
}

impl Drop for Surface {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.old);
            let _ = DeleteObject(HGDIOBJ(self.bmp.0));
            let _ = DeleteDC(self.dc);
        }
    }
}

pub(super) const CARD_CLASS: windows::core::PCWSTR = w!("BatteryHub.Taskbar.Card");

/// The hover card: a layered, topmost popup owned by the main window. It takes the mouse (to pick
/// an hour on its chart) but is never activated.
pub(super) fn create_card(owner: HWND) -> HWND {
    unsafe {
        let hinst = GetModuleHandleW(None).unwrap_or_default();
        CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE,
            CARD_CLASS,
            w!(""),
            WS_POPUP,
            0,
            0,
            1,
            1,
            Some(owner),
            None,
            Some(hinst.into()),
            None,
        )
        .unwrap_or_default()
    }
}

pub(super) extern "system" fn card_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_MOUSEMOVE => {
                with_app(|a| a.card_mouse());
                LRESULT(0)
            }
            WM_LBUTTONUP => {
                // A click on the card ends an open in-place editor first (cancel), then a chip
                // switches the mouse to its stage.
                batteryhub::dpi_inline::close();
                with_app(|a| a.card_click());
                LRESULT(0)
            }
            WM_RBUTTONUP => {
                // On a DPI chip: its "Modify DPI" menu; anywhere else the window's menu.
                batteryhub::dpi_inline::close();
                let chip = with_app(|a| a.card_right_click());
                if !chip.unwrap_or(false) {
                    show_menu(None);
                }
                LRESULT(0)
            }
            WM_SETCURSOR if (lp.0 & 0xFFFF) as u32 == HTCLIENT => {
                let hand = with_app(|a| a.card_dpi_cursor()).unwrap_or(false);
                SetCursor(LoadCursorW(None, if hand { IDC_HAND } else { IDC_ARROW }).ok());
                LRESULT(1)
            }
            WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}

/// WH_MOUSE_LL runs on the thread that installed it, from its message loop, so it can safely use
/// `with_app`. It is installed only while a card is waiting for an outside click.
pub(super) extern "system" fn click_hook_proc(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        if code == HC_ACTION as i32 && (wp.0 as u32 == WM_LBUTTONDOWN || wp.0 as u32 == WM_RBUTTONDOWN) {
            let mut pt = POINT::default();
            if GetCursorPos(&mut pt).is_ok() {
                with_app(|a| a.outside_click(pt));
            }
        }
        CallNextHookEx(None, code, wp, lp)
    }
}
