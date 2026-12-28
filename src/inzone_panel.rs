//! The H9's settings on the sound page, beside the noise control: headphone volume, game/chat
//! balance, sidetone (off while the boom microphone is muted), the microphone's own state and
//! auto power off; at the end the sound page's Diagnostics block (the first-generation H9 / H7
//! dongle, see drivers::inzone).
//!
//! The controls are the settings pages' own (see mouse_panel.rs): segment rows, sliders, a list
//! button and the Diagnostics bar. A click asks the taskbar program (the dongle's channel) or
//! the dongle itself when it does not run, and only what the headset answers is shown.
use super::*;
use crate::drivers::inzone::settings::{self, Answer, Ask, Request, State};
use crate::drivers::sony_mdr::noise::{Error, Mode};

/// The ids of the page's controls: the three sliders, the diagnostics' copy button and the
/// auto power off list button. Well clear of the preferences (11_000-20_000, which
/// `settings_click` takes) and of the keyboard's own (20_000 up).
pub(super) const VOLUME: u32 = 40_000;
pub(super) const BALANCE: u32 = 40_001;
pub(super) const SIDETONE: u32 = 40_002;
const COPY_DIAGNOSTICS: u32 = 40_003;
pub(super) const AUTO_OFF: u32 = 40_010;
pub(super) const ACTIONS: std::ops::RangeInclusive<u32> = VOLUME..=AUTO_OFF;
/// TIMER of the page: an answer that has not come by then is lost.
pub(super) const TIMER: usize = 10;
const LOST_MS: u32 = 25_000;

/// The settings page of one dongle: what it said, and the ask on its way.
#[derive(Default)]
pub(super) struct Panel {
    /// The dongle the settings shown belong to.
    key: String,
    /// The settings last read as a whole.
    pub state: Option<State>,
    /// The request on its way: its ticket and what it asked.
    pub pending: Option<(u32, Ask)>,
    pub error: Option<Error>,
    /// When the ask on its way was clicked (timing::now_us), 0 for a reading.
    pub clicked_us: u64,
    ticket: u32,
}

impl Panel {
    /// Starts a request: its ticket. None while another one is on its way.
    fn request(&mut self, ask: Ask) -> Option<u32> {
        if self.pending.is_some() {
            return None;
        }
        self.ticket = self.ticket.wrapping_add(1).max(1);
        self.pending = Some((self.ticket, ask));
        Some(self.ticket)
    }

    /// The page shows another device: nothing of the one before stays.
    pub(super) fn place(&mut self, key: &str) {
        if self.key != key {
            *self = Self { key: key.to_string(), ..Default::default() };
        }
    }

    /// What an answer changes: `All` replaces the settings, a change sets the one asked.
    fn learn(&mut self, ask: Ask, got: State) {
        let state = self.state.get_or_insert_with(State::default);
        match ask {
            Ask::All => *state = got,
            Ask::Volume(_) => (state.volume, state.mute) = (got.volume, got.mute),
            Ask::Balance(_) => state.balance = got.balance,
            Ask::Sidetone(_) => state.sidetone = got.sidetone,
            Ask::AutoOff(_) => state.auto_off = got.auto_off,
        }
    }
}

/// The value at `x` on a bar of `max` (the ambient level's `ambient_level`, for the other bars).
fn value_at(track: RECT, x: i32, max: u8) -> u8 {
    let width = (track.right - track.left - 1).max(1);
    (((x - track.left).clamp(0, width) * i32::from(max) + width / 2) / width) as u8
}

/// What an auto power off choice reads as: "Never" or its minutes.
fn auto_off_label(minutes: u8) -> String {
    if minutes == 0 {
        tr("Never")
    } else {
        format!("{minutes} {}", tr("min"))
    }
}

impl Dash {
    /// The settings follow the sound page: read as a whole when it opens or is refreshed.
    pub(super) fn sync_inzone(&mut self, refresh: bool) {
        if !self.sound_tab_active() || !crate::drivers::inzone::owns(&self.status.key) {
            return;
        }
        self.sound.inzone.place(&self.status.key);
        if !self.sound_live() || self.hwnd.0.is_null() || self.sound.inzone.pending.is_some() {
            return;
        }
        let p = &self.sound.inzone;
        if (p.state.is_none() && p.error.is_none()) || refresh {
            self.begin_inzone(Ask::All, 0);
        }
    }

    /// Sends an ask for the settings (a reading when nothing is changed).
    pub(super) fn begin_inzone(&mut self, ask: Ask, at_us: u64) {
        if !self.sound_tab_active() || !self.sound_live() || !crate::drivers::inzone::owns(&self.status.key) || self.hwnd.0.is_null() {
            return;
        }
        let Some(ticket) = self.sound.inzone.request(ask) else { return };
        self.sound.inzone.clicked_us = at_us;
        unsafe {
            SetTimer(Some(self.hwnd), TIMER, LOST_MS, None);
        }
        if unsafe { PostMessageW(Some(self.hwnd), WM_DASH_INZONE_SEND, WPARAM(ticket as usize), LPARAM(0)) }.is_err() {
            self.finish_inzone(ticket, Answer { ask, result: Err(Error::Unavailable), confirmed: false });
        }
        self.invalidate();
    }

    pub(super) fn finish_inzone(&mut self, ticket: u32, answer: Answer) {
        if self.sound.inzone.pending.map(|p| p.0) != Some(ticket) {
            return;
        }
        self.sound.inzone.pending = None;
        if !self.hwnd.0.is_null() {
            unsafe {
                let _ = KillTimer(Some(self.hwnd), TIMER);
            }
        }
        match answer.result {
            Ok(state) => {
                self.sound.inzone.learn(answer.ask, state);
                self.sound.inzone.error = (!answer.confirmed).then_some(Error::Unconfirmed);
            }
            Err(error) => self.sound.inzone.error = Some(error),
        }
        self.invalidate();
    }

    /// TIMER: no answer came. It is not asked for again by itself.
    pub(super) fn lose_inzone(&mut self) {
        if let Some((ticket, ask)) = self.sound.inzone.pending {
            self.finish_inzone(ticket, Answer { ask, result: Err(Error::Unavailable), confirmed: false });
        }
    }

    pub(super) fn inzone_click(&mut self, id: u32, x: i32) {
        if id == AUTO_OFF {
            self.open_inzone_auto_off();
            return;
        }
        if id == COPY_DIAGNOSTICS {
            self.copy_inzone_diagnostics();
            return;
        }
        if !crate::drivers::inzone::owns(&self.status.key) || !self.sound_live() || self.sound.inzone.pending.is_some() {
            return;
        }
        let Some(state) = self.sound.inzone.state else { return };
        let ask = match id {
            VOLUME => {
                let Some(track) = self.hits.rect_of(VOLUME) else { return };
                let value = value_at(track, x, 30);
                if value == state.volume {
                    return;
                }
                Ask::Volume(value)
            }
            BALANCE => {
                let Some(track) = self.hits.rect_of(BALANCE) else { return };
                let value = crate::drivers::inzone::settings::snap_balance(value_at(track, x, 100));
                if value == state.balance {
                    return;
                }
                Ask::Balance(value)
            }
            SIDETONE => {
                let Some(track) = self.hits.rect_of(SIDETONE) else { return };
                let value = value_at(track, x, 10);
                if value == state.sidetone {
                    return;
                }
                Ask::Sidetone(value)
            }
            _ => return,
        };
        self.begin_inzone(ask, crate::drivers::sony_mdr::timing::now_us());
    }

    /// The auto power off list: the button opens it, the rows are the dongle's choices.
    fn open_inzone_auto_off(&mut self) {
        if !crate::drivers::inzone::owns(&self.status.key) || !self.sound_live() || self.sound.inzone.pending.is_some() {
            return;
        }
        let Some(state) = self.sound.inzone.state else { return };
        let items: Vec<(String, Option<COLORREF>)> = crate::drivers::inzone::AUTO_OFF.iter().map(|&m| (auto_off_label(m), None)).collect();
        let current = crate::drivers::inzone::AUTO_OFF.iter().position(|&m| m == state.auto_off);
        self.open_choice(choices::Chosen::InzoneAutoOff, AUTO_OFF, items, current);
    }

    /// Row `i` of that list was taken: asks for its minutes, unless the dongle already has them.
    pub(super) fn choose_inzone_auto_off(&mut self, i: usize) {
        let Some(&minutes) = crate::drivers::inzone::AUTO_OFF.get(i) else { return };
        if !self.sound_live() || self.sound.inzone.pending.is_some() {
            return;
        }
        let Some(state) = self.sound.inzone.state else { return };
        if minutes != state.auto_off {
            self.begin_inzone(Ask::AutoOff(minutes), crate::drivers::sony_mdr::timing::now_us());
        }
    }

    /// WM_DASH_INZONE_MIC: the dongle's microphone switch flipped (the poll heard it change).
    pub(super) fn inzone_mic_seen(&mut self, id: usize, muted: bool) {
        if (crate::util::fnv1a(&self.status.key) as usize | 1) != id {
            return;
        }
        if let Some(state) = &mut self.sound.inzone.state
            && state.mic_muted != muted
        {
            state.mic_muted = muted;
            self.invalidate();
        }
    }

    /// The diagnostics' report: what the dongle is and what it answered (the lines the block
    /// below the settings shows, as text for the clipboard).
    fn copy_inzone_diagnostics(&mut self) {
        let mut text = format!("BatteryHub \u{00B7} {}\n", tr("Diagnostics"));
        for row in self.inzone_diagnostic_rows() {
            text.push_str(&format!("{}: {}\n", row.label, row.value));
        }
        let copied = gui::copy_to_clipboard(self.hwnd, &text);
        self.diagnostics_copied = Some(copied);
        if copied && !self.hwnd.0.is_null() {
            unsafe {
                SetTimer(Some(self.hwnd), TIMER_COPIED, COPIED_MS, None);
            }
        }
        self.invalidate();
    }

    /// The settings below the noise control on the sound page, from `y` down. Returns where the
    /// part ended. Laid out as the settings pages (see mouse_panel.rs): a name line with its value
    /// on the right, the slider under it; the auto power off choice as segments.
    pub(super) fn draw_inzone(&mut self, b: &mut Buffer, pad: i32, y: i32, w: i32) -> i32 {
        let t = self.theme;
        let s = self.s;
        let name = self.fonts.get(self.px(13.0), 600, Face::Text);
        let value_f = self.fonts.get(self.px(14.0), 600, Face::Text);
        let body = self.fonts.get(self.px(12.0), 400, Face::Text);
        let line = DT_VCENTER | DT_SINGLELINE;
        let left = pad;
        let right = w - pad;
        let width = (right - left).max(1);
        let state = self.sound.inzone.state;
        let live = self.sound_live();
        let ready = live && state.is_some() && self.sound.inzone.pending.is_none();
        // The boom microphone muted (its switch, read with the settings): sidetone is not
        // available then, as in INZONE Hub.
        let mic_muted = state.is_some_and(|s| s.mic_muted);
        let row_h = self.px(30.0);
        let bar_h = self.px(28.0);
        let mut top = y;

        // Volume, game/chat balance and sidetone: the value on the right, the slider below.
        for (id, title, max, value) in [
            (VOLUME, "Headphone volume", 30u8, state.map(|s| s.volume)),
            (BALANCE, "Game / chat", 100, state.map(|s| s.balance)),
            (SIDETONE, "Sidetone", 10, state.map(|s| s.sidetone)),
        ] {
            let off = id == SIDETONE && mic_muted;
            let row_ready = ready && !off;
            let row = rect(left, top, width, row_h);
            let track = rect(left, top + row_h, width, bar_h);
            let hover = self.mouse.filter(|_| row_ready && self.hover == Some(id)).map(|pt| {
                let v = value_at(track, pt.x, max);
                if id == BALANCE {
                    settings::snap_balance(v)
                } else {
                    v
                }
            });
            let shown = hover.or(value);
            b.text(&tr(title), name, if off { t.faint } else { t.text }, row, DT_LEFT | line);
            let text = match shown {
                Some(v) => format!("{v} / {max}"),
                None => "—".to_string(),
            };
            b.text(&text, value_f, if off { t.faint } else { t.accent }, row, DT_RIGHT | line);
            let at = shown.unwrap_or(0);
            let cy = (track.top + track.bottom) as f32 / 2.0;
            let (from, to) = (track.left, track.right);
            let knob = from as f32 + (to - from) as f32 * f32::from(at) / f32::from(max);
            controls::slider(b, &t, s, (from, to), cy, knob, row_ready && self.hover == Some(id), row_ready);
            if row_ready {
                self.hits.add(track, id);
            }
            top = track.bottom + self.px(12.0);
        }

        // The boom microphone: on while flipped down, off (muted) against the earcup.
        let row = rect(left, top, width, row_h);
        // The kind's own name (DeviceKind::Microphone), as the taskbar names what it measures.
        b.text(&DeviceKind::Microphone.label(), name, t.text, row, DT_LEFT | line);
        let mic_text = match state {
            Some(s) if s.mic_muted => tr("Off"),
            Some(_) => tr("On"),
            None => "—".to_string(),
        };
        b.text(&mic_text, value_f, if mic_muted { t.dim } else { t.accent }, row, DT_RIGHT | line);
        top += row_h;

        // Auto power off: the reading in a list button on the right, as the mouse's settings have it.
        b.fill(left, top, width, 1, t.stroke);
        top += self.px(14.0);
        let height = self.px(54.0);
        let text_f = self.fonts.get(self.px(13.0), 400, Face::Text);
        let shown = match state.map(|s| s.auto_off) {
            Some(m) => auto_off_label(m),
            None => "—".to_string(),
        };
        let bw = (b.measure(&shown, text_f).cx + self.px(50.0)).max(self.px(99.0));
        b.text(&tr("Auto power off"), name, t.text, rect(left, top, width - bw - self.px(14.0), height), DT_LEFT | line);
        let r = rect(right - bw, top + (height - self.px(33.0)) / 2, bw, self.px(33.0));
        let open = self.choice.as_ref().is_some_and(|c| c.chosen == choices::Chosen::InzoneAutoOff);
        self.list_box(b, r, AUTO_OFF, &shown, open, ready);
        top += height;

        // What is happening, in the noise control's words.
        let message = if !live {
            Some((tr("Disconnected"), t.dim))
        } else if self.sound.inzone.pending.is_some() && state.is_none() {
            Some((tr("Loading..."), t.dim))
        } else if let Some(err) = self.sound.inzone.error {
            let text = if err == Error::Unconfirmed {
                tr("Change not confirmed. Refresh to check.")
            } else {
                tr("No response. Close INZONE Hub and refresh.")
            };
            Some((text, t.orange))
        } else {
            None
        };
        if let Some((label, color)) = message {
            top += self.px(6.0);
            b.text(&label, body, color, rect(left, top, width, self.px(22.0)), DT_LEFT | line);
            top += self.px(22.0);
        }
        top += self.px(10.0);
        self.draw_inzone_diagnostics(b, pad, top, w)
    }

    /// What the Diagnostics block lists: what the dongle is and what it answered.
    fn inzone_diagnostic_rows(&self) -> Vec<DiagnosticRow> {
        let d = &self.status;
        let unknown = || tr("Unknown");
        let model = diagnostic_label(&self.reported).map(str::to_owned).unwrap_or_else(|| tr("Unknown device"));
        let hw = d.hw_text().unwrap_or_else(unknown);
        let connection = diagnostic_label(&d.via).map(tr).unwrap_or_else(unknown);
        let caps = match d.noise {
            Some(c) => format!("0x{:02X} \u{00B7} {}", c.kind, c.version.name()),
            None => tr("Not supported by this profile"),
        };
        let mode = match self.sound.control.current {
            Some(Mode::Ambient { level, voice }) => format!(
                "{} \u{00B7} {level} / 20 \u{00B7} {} {}",
                tr("Ambient sound"),
                tr("Focus on voice"),
                if voice { tr("On") } else { tr("Off") }
            ),
            Some(Mode::Cancel) => tr("Noise cancelling"),
            Some(Mode::Off) => tr("Off"),
            None => tr("Could not read"),
        };
        let state = self.sound.inzone.state;
        let reading = self.sound.inzone.pending.is_some();
        let unconfirmed = self.sound.inzone.error == Some(Error::Unconfirmed);
        let auto_off = state.map(|s| auto_off_label(s.auto_off));
        vec![
            DiagnosticRow::info(tr("Model"), model),
            DiagnosticRow::info("VID/PID".into(), hw),
            DiagnosticRow::info(tr("Connection"), connection),
            DiagnosticRow::info(tr("Build version"), crate::install::build_text()),
            DiagnosticRow::info(tr("Noise control"), caps),
            DiagnosticRow::info(tr("Noise mode"), mode),
            DiagnosticRow::info(DeviceKind::Microphone.label(), state.map(|s| if s.mic_muted { tr("Off") } else { tr("On") }).unwrap_or_else(|| tr("Could not read"))),
            DiagnosticRow::setting(tr("Headphone volume"), true, state.map(|s| format!("{} / 30", s.volume)), reading, unconfirmed),
            DiagnosticRow::setting(tr("Game / chat"), true, state.map(|s| format!("{} / 100", s.balance)), reading, unconfirmed),
            DiagnosticRow::setting(tr("Sidetone"), true, state.map(|s| format!("{} / 10", s.sidetone)), reading, unconfirmed),
            DiagnosticRow::setting(tr("Auto power off"), true, auto_off, reading, unconfirmed),
        ]
    }

    /// "Diagnostics": a bar that opens a report of what the dongle answered, with a button that
    /// copies it. The same bar as the mouse's settings page.
    fn draw_inzone_diagnostics(&mut self, b: &mut Buffer, pad: i32, y: i32, w: i32) -> i32 {
        let t = self.theme;
        let s = self.s;
        let width = w - 2 * pad;
        if width <= 0 {
            return y;
        }
        let line = DT_VCENTER | DT_SINGLELINE;
        let bar = rect(pad, y, width, self.px(38.0));
        let fill = if self.hover == Some(ID_DIAGNOSTICS) { t.button_hover } else { t.button };
        b.rrect(pad as f32, y as f32, width as f32, 38.0 * s, 10.0 * s, fill, 1.0);
        let icons = self.fonts.get(self.px(15.0), 400, Face::Icons);
        let strong = self.fonts.get(self.px(13.0), 600, Face::Text);
        b.text("\u{E9D9}", icons, t.accent, RECT { left: pad + self.px(13.0), right: pad + self.px(29.0), ..bar }, DT_CENTER | line);
        b.text(&tr("Diagnostics"), strong, t.text, RECT { left: pad + self.px(38.0), right: bar.right - self.px(34.0), ..bar }, DT_LEFT | DT_END_ELLIPSIS | line);
        let arrows = self.fonts.get(self.px(11.0), 400, Face::Icons);
        let arrow = if self.diagnostics_expanded { "\u{E70E}" } else { "\u{E70D}" };
        b.text(arrow, arrows, t.dim, RECT { left: bar.right - self.px(30.0), right: bar.right - self.px(12.0), ..bar }, DT_CENTER | line);
        self.hits.add(bar, ID_DIAGNOSTICS);
        if !self.diagnostics_expanded {
            return bar.bottom;
        }

        // Two columns: what it is, and what the dongle answered.
        let body = self.fonts.get(self.px(13.0), 400, Face::Text);
        let mut top = bar.bottom + self.px(12.0);
        let left = pad + self.px(10.0);
        let label_w = self.px(151.0).max((width - self.px(20.0)) * 3 / 10).min(width / 2);
        let value_x = left + label_w + self.px(14.0);
        let value_w = (pad + width - self.px(10.0) - value_x).max(1);
        let least = self.px(18.0);
        let read = format!("{} \u{00B7} ", tr("Read"));
        for row in self.inzone_diagnostic_rows() {
            let height = b.wrapped_height(&row.label, body, label_w).max(b.wrapped_height(&row.value, strong, value_w)).max(least);
            b.text(&row.label, body, t.dim, rect(left, top, label_w, height), DT_LEFT | DT_WORDBREAK);
            let c = if row.error { t.red } else { t.text };
            // "Read" steps back behind the value, as long as both stay on one line.
            match row.value.strip_prefix(&read).filter(|value| b.measure(&read, body).cx + b.measure(value, strong).cx <= value_w) {
                Some(value) => {
                    let read_w = b.text_at(&read, body, t.dim, value_x, top);
                    b.text(value, strong, c, rect(value_x + read_w, top, value_w - read_w, height), DT_LEFT | DT_SINGLELINE);
                }
                None => b.text(&row.value, strong, c, rect(value_x, top, value_w, height), DT_LEFT | DT_WORDBREAK),
            }
            top += height + self.px(7.0);
        }

        let small = self.fonts.get(self.px(12.0), 600, Face::Text);
        let label = tr("Copy diagnostics");
        let button = rect(pad, top + self.px(7.0), (b.measure(&label, small).cx + self.px(50.0)).min(width), self.px(33.0));
        let fill = if self.hover == Some(COPY_DIAGNOSTICS) { t.button_hover } else { t.button };
        b.rrect(pad as f32, button.top as f32, (button.right - button.left) as f32, 33.0 * s, 9.0 * s, fill, 1.0);
        b.text("\u{E8C8}", icons, t.text, RECT { left: pad + self.px(12.0), right: pad + self.px(28.0), ..button }, DT_CENTER | line);
        b.text(&label, small, t.text, RECT { left: pad + self.px(36.0), right: button.right - self.px(8.0), ..button }, DT_LEFT | DT_END_ELLIPSIS | line);
        self.hits.add(button, COPY_DIAGNOSTICS);
        if let Some(ok) = self.diagnostics_copied {
            let (text, c) = if ok { (tr("Diagnostics copied."), t.accent) } else { (tr("Could not copy diagnostics."), t.red) };
            let f = self.fonts.get(self.px(12.0), 400, Face::Text);
            let x = button.right + self.px(10.0);
            b.text(&text, f, c, RECT { left: x, right: (pad + width).max(x), ..button }, DT_LEFT | DT_END_ELLIPSIS | line);
        }
        button.bottom
    }
}

/// WM_DASH_INZONE_SEND: `ticket`'s ask goes to the taskbar program (the dongle's channel), or to
/// the dongle itself when it does not run. Never twice: an owner that does not answer in time may
/// still have carried it out.
pub(super) fn send_inzone_request(hwnd: HWND, ticket: u32) {
    let request = with(|d| {
        let (_, ask) = d.sound.inzone.pending.filter(|p| p.0 == ticket)?;
        Some((d.status.key.clone(), ask, d.sound.inzone.clicked_us))
    });
    let Some((key, ask, at_us)) = request.flatten() else { return };
    if let Some(main) = taskbar_window() {
        let data = Request { ticket, ask, at_us, key: &key }.encode();
        if request_taskbar(main, hwnd, COPY_INZONE, &data) != Some(COPY_SOUND_STARTED) {
            with(|d| d.finish_inzone(ticket, Answer { ask, result: Err(Error::Unavailable), confirmed: false }));
        }
        return;
    }
    // No taskbar program: this process asks the dongle itself.
    let window = hwnd.0 as usize;
    let post = move |msg: u32, w: usize, l: isize| unsafe {
        let _ = PostMessageW(Some(HWND(window as *mut c_void)), msg, WPARAM(w), LPARAM(l));
    };
    settings::request(ask, move |answer| post(WM_DASH_INZONE_DONE, ticket as usize, answer.pack() as isize));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_slider_value_follows_the_track() {
        let track = rect(100, 50, 201, 34);
        assert_eq!(value_at(track, 0, 30), 0);
        assert_eq!(value_at(track, 100, 30), 0);
        assert_eq!(value_at(track, 200, 30), 15);
        assert_eq!(value_at(track, 300, 30), 30);
        assert_eq!(value_at(track, 999, 30), 30);
        assert_eq!(value_at(rect(100, 50, 101, 34), 100, 10), 0);
        assert_eq!(value_at(rect(100, 50, 101, 34), 200, 10), 10);
    }

    #[test]
    fn answers_merge_into_the_settings_shown() {
        let mut p = Panel::default();
        p.place("sony:inzone-0e53");
        let all = State { volume: 12, mute: false, balance: 50, sidetone: 4, auto_off: 15, mic_muted: false };
        p.learn(Ask::All, all);
        assert_eq!(p.state, Some(all));
        p.learn(Ask::Volume(20), State { volume: 20, mute: true, ..Default::default() });
        assert_eq!(p.state, Some(State { volume: 20, mute: true, ..all }));
        p.learn(Ask::AutoOff(180), State { auto_off: 180, ..Default::default() });
        assert_eq!(p.state.unwrap().auto_off, 180);
        // Another device starts over.
        p.place("sony:inzone-0e53");
        assert!(p.state.is_some());
        p.place("bt:abc");
        assert!(p.state.is_none() && p.pending.is_none());
    }

    #[test]
    fn a_request_waits_for_its_ticket_and_only_one_is_on_its_way() {
        let mut p = Panel::default();
        let ticket = p.request(Ask::All).unwrap();
        assert!(p.request(Ask::Sidetone(3)).is_none());
        assert_eq!(p.pending, Some((ticket, Ask::All)));
    }
}
