//! The H9's settings on the sound page, beside the noise control: headphone volume, game/chat
//! balance, sidetone and auto power off (the first-generation H9 / H7 dongle, see drivers::inzone).
//!
//! The controls are the sound page's own: the same cards, sliders and buttons. A click asks the
//! taskbar program (the dongle's channel) or the dongle itself when it does not run, and only
//! what the headset answers is shown.
use super::*;
use crate::drivers::inzone::settings::{self, Answer, Ask, Request, State};
use crate::drivers::sony_mdr::noise::Error;

/// The ids of the page's controls: the three sliders, and one per auto power off choice (in the
/// order of `inzone::AUTO_OFF`). Well clear of the preferences (11_000-20_000, which
/// `settings_click` takes) and of the keyboard's own (20_000 up).
pub(super) const VOLUME: u32 = 40_000;
pub(super) const BALANCE: u32 = 40_001;
pub(super) const SIDETONE: u32 = 40_002;
pub(super) const AUTO_OFF: u32 = 40_010;
pub(super) const ACTIONS: std::ops::RangeInclusive<u32> = VOLUME..=(AUTO_OFF + 5);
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
            _ if (AUTO_OFF..=AUTO_OFF + 5).contains(&id) => {
                let minutes = crate::drivers::inzone::AUTO_OFF[(id - AUTO_OFF) as usize];
                if minutes == state.auto_off {
                    return;
                }
                Ask::AutoOff(minutes)
            }
            _ => return,
        };
        self.begin_inzone(ask, crate::drivers::sony_mdr::timing::now_us());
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
        let row_h = self.px(30.0);
        let bar_h = self.px(28.0);
        let mut top = y;

        // Volume, game/chat balance and sidetone: the value on the right, the slider below.
        for (id, title, max, value) in [
            (VOLUME, "Headphone volume", 30u8, state.map(|s| s.volume)),
            (BALANCE, "Game / chat", 100, state.map(|s| s.balance)),
            (SIDETONE, "Sidetone", 10, state.map(|s| s.sidetone)),
        ] {
            let row = rect(left, top, width, row_h);
            let track = rect(left, top + row_h, width, bar_h);
            let hover = self.mouse.filter(|_| ready && self.hover == Some(id)).map(|pt| {
                let v = value_at(track, pt.x, max);
                if id == BALANCE {
                    settings::snap_balance(v)
                } else {
                    v
                }
            });
            let shown = hover.or(value);
            b.text(&tr(title), name, t.text, row, DT_LEFT | line);
            let text = match shown {
                Some(v) => format!("{v} / {max}"),
                None => "—".to_string(),
            };
            b.text(&text, value_f, t.accent, row, DT_RIGHT | line);
            let at = shown.unwrap_or(0);
            let cy = (track.top + track.bottom) as f32 / 2.0;
            let (from, to) = (track.left, track.right);
            let knob = from as f32 + (to - from) as f32 * f32::from(at) / f32::from(max);
            controls::slider(b, &t, s, (from, to), cy, knob, ready && self.hover == Some(id), ready);
            if ready {
                self.hits.add(track, id);
            }
            top = track.bottom + self.px(12.0);
        }

        // Auto power off: its minutes on the right, the choices as segments.
        b.fill(left, top, width, 1, t.stroke);
        top += self.px(14.0);
        let row = rect(left, top, width, row_h);
        b.text(&tr("Auto power off"), name, t.text, row, DT_LEFT | line);
        let shown = match state.map(|s| s.auto_off) {
            Some(0) => tr("Never"),
            Some(m) => format!("{m} {}", tr("min")),
            None => "—".to_string(),
        };
        b.text(&shown, value_f, t.accent, row, DT_RIGHT | line);
        top += row_h;
        let labels: Vec<String> = crate::drivers::inzone::AUTO_OFF
            .iter()
            .map(|&m| if m == 0 { tr("Never") } else { format!("{m} {}", tr("min")) })
            .collect();
        let chosen = state.map(|s| s.auto_off).and_then(|m| crate::drivers::inzone::AUTO_OFF.iter().position(|&x| x == m));
        top = self.segments(b, (left, right), (top, self.px(6.0)), 0, AUTO_OFF, &labels, chosen, ready, 0.0);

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
        top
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
        let all = State { volume: 12, mute: false, balance: 50, sidetone: 4, auto_off: 15 };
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
