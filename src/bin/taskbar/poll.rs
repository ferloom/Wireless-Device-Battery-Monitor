//! Device polling, quick reads, history persistence, alerts orchestration and settings reload.
use super::*;

impl App {
    /// Records the levels of this read in the 7-day history (one point per change of level or
    /// charging state, or every 10 minutes), drops what is older than 7 days, and saves it on a
    /// worker thread at most every 10 minutes (right away while a dashboard shows it).
    pub(super) fn record_history(&mut self, fresh: &[DeviceStatus]) {
        let now = batteryhub::history::now_secs();
        let gap = batteryhub::history::gap_limit(refresh_minutes());
        for s in fresh {
            if s.has_live_state() && s.percent >= 0 && self.seen_saved.contains_key(&s.key) && !settings::battery_only(SETTINGS_KEY, &s.key) {
                self.history.record(&s.key, now, s.percent, s.charging, s.is_full(), gap);
                if let Some(b) = s.buds {
                    for (side, level, charging) in [("L", b.left, b.left_charging), ("R", b.right, b.right_charging)] {
                        if level >= 0 {
                            self.history.record(&format!("{}#{side}", s.key), now, level, charging, false, gap);
                        }
                    }
                }
            }
        }
        if self.history_pruned.is_none_or(|last| last.elapsed().as_secs() >= 60) {
            self.history.prune(now);
            self.history_pruned = Some(Instant::now());
        }
        self.finish_history_save();
        let live = dashboard_open();
        if live {
            // The dashboard reads the file: give it the latest reading too.
            self.history.flush();
        }
        let due = self.history_saved.is_none_or(|t| t.elapsed().as_secs() >= batteryhub::history::STEP_SECS);
        if self.history.is_dirty() && (due || live) {
            let main = self.main.0 as usize;
            let started = self.history_writer.start(&mut self.history, history_path(), move || unsafe {
                let _ = PostMessageW(Some(HWND(main as *mut c_void)), WM_HISTORY_SAVED, WPARAM(0), LPARAM(0));
            });
            if started {
                self.history_saved = Some(Instant::now());
            }
        }
    }

    /// Stores what is kept in memory and writes the history now (exit, sign-out, sleep).
    pub(super) fn save_history_now(&mut self) {
        if let Err(e) = self.history_writer.save_now(&mut self.history, &history_path()) {
            self.history_saved = None;
            dbg_log(&format!("cannot save battery history: {e}"));
        }
    }

    pub(super) fn finish_history_save(&mut self) {
        if let Some(result) = self.history_writer.finish_ready(&mut self.history) {
            match result {
                Ok(()) => batteryhub::dashboard::notify_history_changed(),
                Err(e) => {
                    self.history_saved = None;
                    dbg_log(&format!("cannot save battery history: {e}"));
                }
            }
        }
    }

    // ---- polling -------------------------------------------------------------------------------

    pub(super) fn start_poll(&mut self) {
        if self.polling {
            // A read (full or quick) is running: if this one is for a device change, do it right
            // after, instead of losing it.
            if self.devchange || self.forget {
                self.pending_change = true;
            }
            return;
        }
        self.polling = true;
        self.poll_alerts_valid = !self.alerts_suspended;
        // Enumerate the devices again only when something may have changed; a periodic read
        // reuses the device list (and still notices added / removed HID devices).
        let rescan = !self.scanned || self.devchange || self.forget;
        self.scanned = true;
        dbg_log(&format!("poll started (device change: {}, rescan: {rescan}, interval: {} min)", self.devchange, refresh_minutes()));
        ui::poll_async(self.main, WM_POLL_DONE, rescan);
    }

    /// True when the caller must not start a read now: a game is full screen (#1036), or it just
    /// left and the one full read that makes up for the skipped ones starts here.
    pub(super) fn game_pause(&mut self, paused: bool) -> bool {
        if paused {
            self.poll_skipped = true;
            return true;
        }
        let skipped = std::mem::take(&mut self.poll_skipped);
        if skipped && self.polling {
            self.pending_change = true;
        } else if skipped {
            self.start_poll();
        }
        skipped
    }

    /// Hardware whose state can change without a Windows device notification.
    pub(super) fn quick_hardware(&self) -> HashSet<(u16, u16)> {
        let mut ids = self.offline_hw.clone();
        ids.extend(self.devices.values().filter_map(|t| {
            let s = &t.status;
            let hw = s.hw?;
            (s.asleep
                || s.awaiting_report
                || matches!(s.kind, DeviceKind::Headset | DeviceKind::Earbuds)
                || batteryhub::drivers::mchose_modern::is_receiver(hw.0, hw.1))
                .then_some(hw)
        }));
        ids
    }

    /// Quick read of headsets, sleeping devices and MCHOSE receiver charging states.
    pub(super) fn start_quick(&mut self) {
        if self.polling || !refresh_on_change() {
            return;
        }
        // MCHOSE mice keep using their receiver on a charging dock. Ask for status here too,
        // instead of waiting for the full battery refresh interval (one minute by default).
        let ids = self.quick_hardware();
        // AirPods only broadcast their state: listen for a moment so a bud taken out of the case
        // (or put back) shows within seconds.
        let airpods = self.devices.keys().any(|k| k.starts_with("airpods:"));
        if ids.is_empty() && !airpods {
            return;
        }
        self.polling = true;
        self.poll_alerts_valid = !self.alerts_suspended;
        let ids: Vec<(u16, u16)> = ids.into_iter().collect();
        dbg_log(&format!("quick read of {ids:04X?}{}", if airpods { " + AirPods" } else { "" }));
        let ids2 = ids.clone();
        QUICK_IDS.with(|q| *q.borrow_mut() = ids);
        ui::run_async(self.main, WM_QUICK_DONE, move || {
            let mut out = if ids2.is_empty() { Vec::new() } else { batteryhub::device::poll_hardware(&ids2) };
            if airpods {
                out.extend(batteryhub::device::poll_airpods());
            }
            out
        });
    }

    /// Reads of joined connections become one logical device under the canonical key (#644).
    /// One reading wins; levels are never averaged, and only one point per poll reaches the history.
    pub(super) fn canonicalize(&self, fresh: &mut Vec<DeviceStatus>) {
        if self.merged.is_empty() {
            return;
        }
        let roots: HashSet<String> = self.merged.values().cloned().collect();
        for s in fresh.iter_mut() {
            s.key = settings::resolve_merged(&self.merged, &s.key);
        }
        // Prefer a live reading with a level, then power, over an asleep / unknown one.
        let rank = |s: &DeviceStatus| -> (u8, u8) {
            let live = if s.has_live_state() && s.percent >= 0 { 2 } else if s.connected { 1 } else { 0 };
            (live, u8::from(s.charging || s.full))
        };
        let mut best: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
        for (i, s) in fresh.iter().enumerate() {
            if !roots.contains(&s.key) {
                continue;
            }
            match best.get(&s.key) {
                Some(&j) if rank(&fresh[j]) >= rank(s) => {}
                _ => {
                    best.insert(s.key.clone(), i);
                }
            }
        }
        if best.is_empty() {
            return;
        }
        let keep: HashSet<usize> = best.into_values().collect();
        let mut out = Vec::with_capacity(keep.len());
        for (i, s) in std::mem::take(fresh).into_iter().enumerate() {
            if !roots.contains(&s.key) || keep.contains(&i) {
                out.push(s);
            }
        }
        *fresh = out;
    }

    /// A quick read sees only some connections of a joined device (#644): one that is off, asleep
    /// or without a level must not replace a connection it did not read. When the connection shown
    /// goes off itself, a full read looks for the others right after.
    pub(super) fn keep_other_connections(&mut self, fresh: &mut Vec<DeviceStatus>) {
        let mut lost = false;
        fresh.retain(|s| {
            if !self.merged.values().any(|t| *t == s.key) {
                return true;
            }
            let Some(shown) = self.devices.get(&s.key).map(|t| &t.status) else { return true };
            if shown.hw == s.hw {
                lost |= !s.connected;
                return true;
            }
            s.has_live_state() && s.percent >= 0
        });
        self.pending_change |= lost;
    }

    /// Merges a quick read: only devices behind the receivers in `ids` are updated or removed.
    pub(super) fn on_quick_result(&mut self, mut fresh: Vec<DeviceStatus>, ids: &[(u16, u16)]) {
        self.polling = false;
        apply_legacy_receiver_keys(&mut fresh);
        self.canonicalize(&mut fresh);
        self.keep_other_connections(&mut fresh);
        let keys: HashSet<String> = fresh.iter().map(|s| s.key.clone()).collect();
        self.devices.retain(|k, t| {
            if self.merged.contains_key(k) {
                return false; // a joined connection is now part of its target (#644)
            }
            let Some(hw) = t.status.hw else { return true };
            if !ids.contains(&hw) || keys.contains(k) {
                return true;
            }
            let present = batteryhub::device::hid_device_present(&t.status);
            t.keep_after_missed_read(present, self.kept.contains(k), self.keep_hours)
        });
        for id in ids {
            self.offline_hw.remove(id);
        }
        self.merge(fresh);
        if std::mem::take(&mut self.pending_change) {
            self.devchange = true;
            self.start_poll();
        }
    }

    /// Adds / updates the devices of a read; devices reporting "off" are removed and their
    /// receiver is remembered for quick checks.
    pub(super) fn merge(&mut self, mut fresh: Vec<DeviceStatus>) {
        self.doubt_zero(&mut fresh);
        self.remember_devices(&fresh);
        self.record_history(&fresh);
        let now = Instant::now();
        let check_alerts = self.poll_alerts_valid && !self.alerts_suspended;
        for mut s in fresh {
            if !self.order.contains(&s.key) {
                self.order.push(s.key.clone());
                settings::apply_order(&mut self.order, &self.saved_order);
                self.reordered = true;
            }
            if !s.connected {
                if let Some(hw) = s.hw {
                    self.offline_hw.insert(hw);
                }
                match self.devices.get_mut(&s.key) {
                    // Kept on the taskbar or within the retention time: dimmed, with the level it had.
                    Some(t)
                        if self.kept.contains(&s.key)
                            || retain_asleep_on_disconnect(
                                t.status.hw,
                                t.status.hw.is_none_or(|_| batteryhub::device::hid_device_present(&t.status)),
                                t.seen.elapsed().as_secs(),
                                self.keep_hours,
                                t.status.is_system(),
                                s.key.starts_with("demo:"),
                            ) =>
                    {
                        t.status.asleep = true;
                        t.status.awaiting_report = false;
                    }
                    _ => {
                        self.devices.remove(&s.key);
                    }
                }
                continue;
            }
            if s.asleep && s.measured_at.is_none() {
                s.measured_at = self.devices.get(&s.key).and_then(|t| t.status.measured_at);
            }
            let reported = std::mem::take(&mut s.name);
            s.name = self.names.get(&s.key).cloned().unwrap_or_else(|| reported.clone());
            // Ring style: a change of power state animates the bolt colour too — green -> blue at
            // 100%, and blue -> the normal icon colour on unplug (never a detour back through green).
            if self.ring || self.views.values().any(|v| v.lay.as_ref().is_some_and(|l| l.look.ring)) {
                self.track_ring_power(&s, now);
            }
            if check_alerts {
                let prefs = settings::battery_alerts(SETTINGS_KEY, &s.key);
                if self.low_battery.check(&s, prefs) && !self.low_queue.contains(&s.key) {
                    self.low_queue.push_back(s.key.clone());
                }
                if self.voice_enabled && self.voice_alerts.observe(&s).is_some() {
                    alerts::play_low_battery_sound(&voice_data_dir());
                }
                self.vibrations.read(&s, prefs, now);
            }
            self.devices.insert(s.key.clone(), Tracked { status: s, seen: now, reported });
        }
        self.order.retain(|k| self.devices.contains_key(k));
        self.vibrations.retain_live(|key| {
            let s = &self.devices.get(key)?.status;
            if s.connected && !s.asleep { s.vibration_product() } else { None }
        });
        self.schedule_vibration_poll();
        self.show_next_low();
        self.paint();
        self.refresh_open_card(false);
        self.send_to_dashboards();
    }

    /// Every device keeps its place: one seen for the first time goes to the far left (saved).
    /// Devices are dated as seen (at most hourly), and those not seen for 7 days are forgotten.
    pub(super) fn remember_devices(&mut self, fresh: &[DeviceStatus]) {
        let now = batteryhub::history::now_secs();
        let mut connected: Vec<_> = fresh.iter().filter(|s| s.connected && !s.key.starts_with("demo:")).collect();
        connected.retain(|s| {
            if self.seen_saved.contains_key(&s.key) {
                return true;
            }
            if settings::register_device(SETTINGS_KEY, &s.key, s.kind, now, self.history.latest(&s.key).is_some()) {
                self.seen_saved.insert(s.key.clone(), now);
                return true;
            }
            false
        });
        let new: Vec<String> = connected.iter().filter(|s| !self.saved_order.contains(&s.key)).map(|s| s.key.clone()).collect();
        if !new.is_empty() {
            self.saved_order = settings::with_new_first(&self.saved_order, &new);
            settings::set_order(SETTINGS_KEY, &self.saved_order);
            dbg_log(&format!("new devices placed first: {new:?}"));
        }
        // The dashboard lists every device with saved history, also the ones not here now.
        for &s in &connected {
            let reported = self.devices.get(&s.key).map(|t| t.reported.clone()).unwrap_or_else(|| s.name.clone());
            let saved = DeviceStatus { connected: false, percent: -1, measured_at: None, awaiting_report: false, ..s.clone() };
            let line = batteryhub::dashboard::encode_status(&saved, &reported);
            let sig = (s.name.clone(), s.kind as u8, s.via.clone());
            if self.known_saved.get(&s.key) != Some(&sig) && settings::set_known(SETTINGS_KEY, &s.key, &line) {
                self.known_saved.insert(s.key.clone(), sig);
            }
        }
        let due: Vec<String> = connected.into_iter().filter(|s| now.saturating_sub(self.seen_saved[&s.key]) >= 3600).map(|s| s.key.clone()).collect();
        if !due.is_empty() && settings::mark_seen(SETTINGS_KEY, &due, now) {
            for k in due {
                self.seen_saved.insert(k, now);
            }
        }
        if now.saturating_sub(self.forgot_at) >= 3600 {
            self.forgot_at = now;
            if self.history.recover(&history_path()).is_err() {
                return;
            }
            let gone = settings::forget_unseen(SETTINGS_KEY, now);
            if !gone.is_empty() {
                dbg_log(&format!("forgot devices not seen for 7 days: {gone:?}"));
                for k in &gone {
                    self.known_saved.remove(k);
                    self.seen_saved.remove(k);
                    self.history.remove(k);
                    self.low_battery.forget(k);
                    self.vibrations.forget(k);
                }
                self.history.mark_dirty();
                self.saved_order = settings::order(SETTINGS_KEY);
                self.names = settings::names(SETTINGS_KEY);
                self.merged = settings::merged_targets(SETTINGS_KEY);
                self.hidden = settings::hidden(SETTINGS_KEY);
            }
        }
    }

    /// Two devices swap places on the strip (and in the menu); the order is saved.
    pub(super) fn swap_devices(&mut self, a: &str, b: &str) {
        if a == b || self.lock_order {
            return;
        }
        if a.starts_with(batteryhub::sysmon::SYS_PREFIX) {
            let bar = self.bar_of(self.menu_on);
            if let Some(strip) = self.sensor_strips.iter().find(|m| m.0 == bar).map(|m| m.1) {
                let keys: Vec<String> = self.sensor_list(bar).into_iter().map(|s| s.key).collect();
                let order = settings::swapped(&keys, &self.layout_of(strip).order, a, b);
                self.change_layout(strip, true, |l| l.order = order);
            }
            return;
        }
        if self.own_layout(self.menu_on) {
            let mut cur = self.order.clone();
            let lay = self.layout_of(self.menu_on);
            settings::apply_order(&mut cur, &lay.order);
            let order = settings::swapped(&cur, &lay.order, a, b);
            self.change_layout(self.menu_on, true, |l| l.order = order);
            return;
        }
        self.saved_order = settings::swapped(&self.order, &self.saved_order, a, b);
        settings::set_order(SETTINGS_KEY, &self.saved_order);
        settings::apply_order(&mut self.order, &self.saved_order);
        self.reordered = true;
        self.card_cache.clear();
        self.paint();
    }

    /// While dragging: `a` takes the place of `b`, the devices between shift by one (saved).
    pub(super) fn move_device(&mut self, a: &str, b: &str) {
        if self.is_sensor(self.drag_on) {
            let keys: Vec<String> = self.sensor_list(self.bar_of(self.drag_on)).into_iter().map(|s| s.key).collect();
            let order = settings::moved(&keys, &self.layout_of(self.drag_on).order, a, b);
            self.change_layout(self.drag_on, true, |l| l.order = order);
            return;
        }
        if self.own_layout(self.drag_on) {
            let mut cur = self.order.clone();
            let lay = self.layout_of(self.drag_on);
            settings::apply_order(&mut cur, &lay.order);
            let order = settings::moved(&cur, &lay.order, a, b);
            self.change_layout(self.drag_on, true, |l| l.order = order);
            return;
        }
        self.saved_order = settings::moved(&self.order, &self.saved_order, a, b);
        settings::set_order(SETTINGS_KEY, &self.saved_order);
        settings::apply_order(&mut self.order, &self.saved_order);
        self.reordered = true;
        self.card_cache.clear();
        self.paint();
    }

    /// The items on the strip this frame, in order: the visible devices, the "no devices found"
    /// glyph once the first read found none (nothing before the first read), and the items that
    /// are leaving, at their old place. Starts the appear / leave animations.
    pub(super) fn strip_items(&mut self, devices: &[DeviceStatus]) -> Vec<Item> {
        let mut want: Vec<(String, Option<DeviceStatus>)> = devices.iter().map(|d| (d.key.clone(), Some(d.clone()))).collect();
        if self.loaded && devices.is_empty() && !self.hide_empty {
            want.push((NONE_KEY.into(), None));
        }
        if self.manual && self.polling {
            want.push((REFRESH_KEY.into(), None));
        }
        arrive_and_leave(&mut self.shown, &mut self.presence, want)
    }

    /// Where each device is drawn along the strip this frame: (offset from its place, blur radius,
    /// opacity 0-255). The dragged device follows the mouse; devices that changed places slide
    /// from where they were drawn, blurred while they move, like the card's contents.
    pub(super) fn motion(&self, v: &mut View, keys: &[String], ranges: &[(i32, i32)], len: i32, s: f32, drag_here: bool) -> Vec<(i32, i32, u32)> {
        let now = Instant::now();
        let held = |k: &str| drag_here && self.drag.as_deref() == Some(k);
        if std::mem::take(&mut v.reordered) {
            for (k, r) in keys.iter().zip(ranges) {
                if held(k) {
                    continue;
                }
                if let Some(&was) = v.drawn_at.get(k) {
                    // Positions are kept from the end of the strip (it is anchored there).
                    let d = (len as f32 - was) - r.0 as f32;
                    if d.abs() >= 1.0 {
                        v.slides.insert(k.clone(), (d, now));
                    }
                }
            }
        }
        v.slides.retain(|_, (_, t0)| (t0.elapsed().as_secs_f32() * 1000.0) < SLIDE_MS);
        let mut out = Vec::with_capacity(keys.len());
        v.starts.clear();
        let before = std::mem::take(&mut v.drawn_at);
        v.strip_len = len;
        for (k, r) in keys.iter().zip(ranges) {
            let (off, blur, alpha) = if held(k) {
                // Held by the mouse, kept on the strip.
                let want = self.drag_at - self.grab;
                let at = want.clamp(0, (len - (r.1 - r.0)).max(0));
                (at - r.0, 0, 200)
            } else if let Some((d, t0)) = v.slides.get(k) {
                let p: f32 = (t0.elapsed().as_secs_f32() * 1000.0 / SLIDE_MS).clamp(0.0, 1.0);
                let left = (1.0f32 - p).powi(3); // ease-out: what is left of the way
                let off = (d * left).round() as i32;
                // Blur with the speed: strongest at the start, gone when it settles.
                let blur = ((1.0 - p) * (1.0 - p) * 3.0 * s).round() as i32;
                (off, blur.min((d.abs() / 4.0) as i32), 255)
            } else if !self.presence.is_empty()
                && let Some(&was) = before.get(k)
            {
                // Moved aside by a device appearing or leaving: blurred with its speed.
                let moved = (was - (len - r.0) as f32).abs();
                (0, ((moved / 2.0).round() as i32).min((3.0 * s).round() as i32), 255)
            } else {
                (0, 0, 255)
            };
            v.starts.insert(k.clone(), r.0);
            v.drawn_at.insert(k.clone(), (len - (r.0 + off)) as f32);
            out.push((off, blur, alpha));
        }
        out
    }

    /// Left button down on a strip: the device under the mouse can be dragged to another place.
    pub(super) fn start_drag(&mut self, strip: HWND, x: i32, y: i32) {
        self.drag_moved = false;
        if self.lock_order {
            return;
        }
        let Some(v) = self.view(strip) else { return };
        let x = if v.vertical { y } else { x };
        let Some(i) = v.hits.iter().find(|h| x >= h.0 && x < h.1).map(|h| h.2) else { return };
        let Some(key) = self.strip_device(strip, i).map(|d| d.key) else { return };
        let Some(v) = self.view(strip) else { return };
        let start = v.starts.get(&key).copied().unwrap_or(x);
        self.drag_at = x;
        self.grab = x - start;
        self.drag = Some(key);
        self.drag_on = strip;
        unsafe {
            windows::Win32::UI::Input::KeyboardAndMouse::SetCapture(strip);
        }
    }

    /// While dragging: the device moves to the place under the mouse.
    pub(super) fn drag_to(&mut self, x: i32) {
        let Some(key) = self.drag.clone() else { return };
        if x == self.drag_at {
            return;
        }
        self.drag_moved = true;
        self.drag_at = x;
        self.hide_tip();
        let hits = self.view(self.drag_on).map(|v| v.hits.clone()).unwrap_or_default();
        let hit = hits.iter().find(|h| x >= h.0 && x < h.1).copied();
        let on = self.drag_on;
        let mine = hits.iter().position(|h| self.strip_device(on, h.2).is_some_and(|d| d.key == key));
        if let (Some((from, to, i)), Some(j)) = (hit, mine)
            && let Some(other) = self.strip_device(on, i).map(|d| d.key)
            && other != key
        {
            // Past the middle of the other device: it makes room (no flicker between two of
            // different widths).
            let mid = (from + to) / 2;
            let k = hits.iter().position(|h| h.2 == i).unwrap_or(j);
            if (k > j && x >= mid) || (k < j && x <= mid) {
                self.move_device(&key, &other);
                return;
            }
        }
        self.paint();
    }

    pub(super) fn end_drag(&mut self) {
        if let Some(key) = self.drag.take() {
            unsafe {
                let _ = windows::Win32::UI::Input::KeyboardAndMouse::ReleaseCapture();
            }
            // Let go: the device slides into its place.
            let on = self.drag_on;
            if let Some(v) = self.view_mut(on)
                && let (Some(&from_end), Some(&place)) = (v.drawn_at.get(&key), v.starts.get(&key))
            {
                let d = (v.strip_len as f32 - from_end) - place as f32;
                if d.abs() >= 1.0 {
                    v.slides.insert(key, (d, Instant::now()));
                }
            }
            self.paint();
        }
    }

    pub(super) fn edit_history(&mut self, edit: impl FnOnce(&mut batteryhub::history::History)) -> std::io::Result<()> {
        commit_history_edit(&mut self.history, &mut self.history_writer, &history_path(), edit)
            .inspect_err(|e| dbg_log(&format!("cannot change battery history: {e}")))?;
        self.card_cache.clear();
        batteryhub::dashboard::notify_history_changed();
        Ok(())
    }

    /// Deletes every measurement of a device; it is measured again from the next reading.
    pub(super) fn reset_history(&mut self, key: &str) -> std::io::Result<()> {
        let connections = settings::connection_keys(&self.merged, key);
        self.edit_history(|h| { h.remove_connections(&connections); })
    }

    /// A level that drops to 0 % at once from more than a few percent is a misread more often than
    /// an empty battery (e.g. a headset's status report while it wakes up: 64 %, 0 %, 64 % three
    /// seconds later): it is shown and recorded only when the next reading says 0 % too; until then
    /// the level before it stays.
    pub(super) fn doubt_zero(&mut self, fresh: &mut [DeviceStatus]) {
        for s in fresh.iter_mut() {
            // Flydigi's bottom step is a valid 0% and can be a 20-point jump on the Vader.
            if !s.connected || s.percent != 0 || s.hw.is_some_and(|(vid, pid)| batteryhub::drivers::flydigi::supports(vid, pid)) {
                self.zero_once.remove(&s.key);
                continue;
            }
            let before = self.devices.get(&s.key).map(|t| t.status.percent).unwrap_or(-1);
            if before > 5 && self.zero_once.insert(s.key.clone()) {
                s.percent = before;
                s.measured_at = self.devices.get(&s.key).and_then(|t| t.status.measured_at);
            } else {
                self.zero_once.remove(&s.key);
            }
        }
    }

    /// Phones with "Rising level means charging" (experimental): a level above the last one marks
    /// the phone as charging until a level below the last one (e.g. 15 % saved, then 21 %:
    /// charging, until 82 % is followed by 81 %). A level that stays the same keeps it charging
    /// (Windows may just not report a new level), but not for longer than RISE_FLAT. The first
    /// level compared is the last one saved.
    pub(super) fn infer_charging(&mut self, fresh: &mut [DeviceStatus]) {
        for s in fresh.iter_mut() {
            if s.kind != DeviceKind::Phone || s.percent < 0 || !s.connected || !settings::rise_charging(SETTINGS_KEY, &s.key) {
                continue;
            }
            let saved = self.history.latest(&s.key).map(|p| p.level as i32);
            let st = self.rising.entry(s.key.clone()).or_insert((saved.unwrap_or(s.percent), false, Instant::now()));
            if s.percent > st.0 {
                st.1 = true;
                st.2 = Instant::now();
            } else if s.percent < st.0 {
                st.1 = false;
                st.2 = Instant::now();
            } else if st.2.elapsed() >= RISE_FLAT {
                st.1 = false;
            }
            st.0 = s.percent;
            if st.1 && !s.charging {
                s.charging = true;
                s.full = s.percent >= 100;
            }
        }
    }

    /// "Delete device" in the dashboard: forgets a disconnected device altogether (measurements,
    /// settings and its entry). A device that is connected right now is left alone.
    pub(super) fn delete_device(&mut self, key: &str) -> bool {
        let connections = settings::connection_keys(&self.merged, key);
        if connections.iter().any(|k| self.devices.get(k).is_some_and(|t| t.status.connected)) {
            return false;
        }
        if self.reset_history(key).is_err() {
            return false;
        }
        settings::forget_device(SETTINGS_KEY, key);
        self.order.retain(|k| !connections.contains(k));
        for k in &connections {
            self.devices.remove(k);
            self.kept.remove(k);
            self.known_saved.remove(k);
            self.seen_saved.remove(k);
            self.low_battery.forget(k);
            self.vibrations.forget(k);
        }
        self.saved_order = settings::order(SETTINGS_KEY);
        self.names = settings::names(SETTINGS_KEY);
        self.merged = settings::merged_targets(SETTINGS_KEY);
        self.hidden = settings::hidden(SETTINGS_KEY);
        self.paint();
        self.send_to_dashboards();
        dbg_log(&format!("device {key} deleted"));
        true
    }

    /// Devices kept on the taskbar that are not there at start-up: shown dimmed with their last
    /// saved level until they are read.
    pub(super) fn seed_kept(&mut self) {
        for (key, line) in settings::known(SETTINGS_KEY) {
            if !self.kept.contains(&key) || self.devices.contains_key(&key) || self.merged.contains_key(&key) {
                continue;
            }
            let Some((mut s, reported)) = batteryhub::dashboard::decode_status(&line) else { continue };
            s.key = key.clone();
            s.name = self.names.get(&key).cloned().unwrap_or_else(|| reported.clone());
            s.percent = self.history.latest(&key).map_or(-1, |p| p.level as i32);
            (s.connected, s.asleep, s.charging, s.full) = (true, true, false, false);
            self.order.push(key.clone());
            self.devices.insert(key, Tracked { status: s, seen: Instant::now(), reported });
        }
        settings::apply_order(&mut self.order, &self.saved_order);
    }

    /// Fresh readings for open dashboards (they show the live level and state).
    pub(super) fn send_to_dashboards(&self) {
        if batteryhub::dashboard::any_open() {
            batteryhub::dashboard::send_statuses(self.main, self.dashboard_devices());
        }
        send_settings_snapshot_from(self);
    }

    /// The devices the dashboard lists: the ones read now (in the strip's order), then every other
    /// device that has saved history, shown as not connected with its last saved level, and the
    /// connections separated again, which have none but can be joined once more (#818).
    pub(super) fn dashboard_devices(&self) -> Vec<(DeviceStatus, String)> {
        let mut list: Vec<(DeviceStatus, String)> =
            self.order.iter().filter_map(|k| self.devices.get(k)).map(|t| (t.status.clone(), t.reported.clone())).collect();
        for (key, line) in settings::known(SETTINGS_KEY) {
            if list.iter().any(|(s, _)| s.key == key) {
                continue;
            }
            let last = self.history.latest(&key);
            if last.is_none() && !settings::was_separated(SETTINGS_KEY, &key) {
                continue;
            }
            let Some((mut s, reported)) = batteryhub::dashboard::decode_status(&line) else { continue };
            s.key = key;
            if let Some(n) = self.names.get(&s.key) {
                s.name = n.clone();
            }
            s.connected = false;
            s.percent = last.map_or(-1, |p| p.level as i32);
            s.charging = false;
            list.push((s, reported));
        }
        list
    }

    /// Names chosen with "Rename device" were changed: show them everywhere.
    pub(super) fn reload_names(&mut self) {
        self.names = settings::names(SETTINGS_KEY);
        for (k, t) in self.devices.iter_mut() {
            t.status.name = self.names.get(k).cloned().unwrap_or_else(|| t.reported.clone());
        }
        for s in self.sensors.iter_mut() {
            s.status.name = self.names.get(&s.status.key).cloned().unwrap_or_else(|| s.default_name());
        }
        self.card_cache.clear();
        self.paint();
        self.send_to_dashboards();
    }

    /// At the repeat deadline, get a fresh reading even if the regular interval is longer.
    pub(super) fn schedule_vibration_poll(&self) {
        unsafe {
            let _ = KillTimer(Some(self.main), TIMER_VIBRATION);
            if let Some(due) = self.vibrations.next_deadline() {
                let ms = due.saturating_duration_since(Instant::now()).as_millis().clamp(1, u32::MAX as u128) as u32;
                SetTimer(Some(self.main), TIMER_VIBRATION, ms, None);
            }
        }
    }

    pub(super) fn poll_for_vibration(&mut self, paused: bool) {
        if self.game_pause(paused) {
            return;
        }
        unsafe {
            if self.polling {
                SetTimer(Some(self.main), TIMER_VIBRATION, 1000, None);
            } else {
                self.start_poll();
            }
        }
    }

    pub(super) fn stop_alerts(&mut self) {
        self.alerts_suspended = true;
        self.poll_alerts_valid = false;
        self.vibrations.shutdown();
        self.schedule_vibration_poll();
        for key in self.low_queue.drain(..) {
            self.low_battery.forget(&key);
        }
    }

    pub(super) fn notification_data(&mut self) -> NOTIFYICONDATAW {
        self.notify_uid = self.notify_uid.wrapping_add(1) | NOTIFY_UID;
        self.tray_data(self.notify_uid)
    }

    /// Shows a Windows notification (a balloon of a temporary notification-area icon, which
    /// Windows 10 / 11 show as a toast). The icon is removed when the notification is gone.
    pub(super) fn notify_low(&mut self, name: &str, level: i32) -> bool {
        let size = unsafe { windows::Win32::UI::HiDpi::GetSystemMetricsForDpi(SM_CXSMICON, windows::Win32::UI::HiDpi::GetDpiForSystem()) };
        let Some(icon) = ui::number_icon(&level.to_string(), ui::low_color(self.light), level, size, self.light) else { return false };
        let mut d = self.notification_data();
        d.uFlags = NIF_ICON | NIF_TIP | NIF_MESSAGE | NIF_INFO;
        d.uCallbackMessage = WM_TRAY;
        d.hIcon = icon;
        d.dwInfoFlags = NIIF_WARNING;
        ui::fill_wide(&mut d.szTip, &format!("{name}: {level}%"));
        ui::fill_wide(&mut d.szInfoTitle, &trf("{name}: battery at {level}%", &[("name", name), ("level", &level.to_string())]));
        ui::fill_wide(&mut d.szInfo, &tr("Charge it soon. To change this warning, open Battery alerts in the device menu."));
        unsafe {
            if !Shell_NotifyIconW(NIM_ADD, &d).as_bool() {
                let _ = DestroyIcon(icon);
                return false;
            }
            self.notify_icon = Some(icon);
            SetTimer(Some(self.main), TIMER_NOTIFY, 60_000, None);
        }
        dbg_log(&format!("low-battery notification: {name} {level}%"));
        true
    }

    pub(super) fn show_next_low(&mut self) {
        if self.alerts_suspended || self.notify_icon.is_some() {
            return;
        }
        while let Some(key) = self.low_queue.pop_front() {
            let Some(t) = self.devices.get(&key) else {
                self.low_battery.forget(&key);
                continue;
            };
            let prefs = settings::battery_alerts(SETTINGS_KEY, &key);
            let s = &t.status;
            if !prefs.notify || s.asleep || !settings::is_low(s, prefs.notify_threshold as i32) {
                self.low_battery.forget(&key);
                continue;
            }
            let (name, percent) = (s.name.clone(), s.percent);
            if self.notify_low(&name, percent) {
                break;
            }
            self.low_battery.forget(&key);
        }
    }

    /// Shows the first overflow hint and remembers it after Windows accepts the notification.
    pub(super) fn notify_overflow(&mut self, title: &str, text: &str) {
        let size = unsafe { windows::Win32::UI::HiDpi::GetSystemMetricsForDpi(SM_CXSMICON, windows::Win32::UI::HiDpi::GetDpiForSystem()) };
        let icon = unsafe {
            let hinst = GetModuleHandleW(None).unwrap_or_default();
            let Ok(h) = LoadImageW(Some(hinst.into()), windows::core::PCWSTR(1 as _), IMAGE_ICON, size, size, LR_DEFAULTCOLOR) else { return };
            HICON(h.0)
        };
        self.end_notify();
        let mut d = self.notification_data();
        d.uFlags = NIF_ICON | NIF_TIP | NIF_MESSAGE | NIF_INFO;
        d.uCallbackMessage = WM_TRAY;
        d.hIcon = icon;
        d.dwInfoFlags = NIIF_INFO;
        ui::fill_wide(&mut d.szTip, "BatteryHub");
        ui::fill_wide(&mut d.szInfoTitle, title);
        ui::fill_wide(&mut d.szInfo, text);
        unsafe {
            if !Shell_NotifyIconW(NIM_ADD, &d).as_bool() {
                let _ = DestroyIcon(icon);
                self.show_next_low();
                return;
            }
            self.notify_icon = Some(icon);
            SetTimer(Some(self.main), TIMER_NOTIFY, 60_000, None);
        }
        self.overflow_notice_shown = true;
        self.short_ticks.clear();
        save_dword(OVERFLOW_NOTICE_SHOWN, 1);
    }

    /// Removes the temporary notification icon.
    pub(super) fn end_notify(&mut self) {
        if let Some(icon) = self.notify_icon.take() {
            unsafe {
                let _ = Shell_NotifyIconW(NIM_DELETE, &self.tray_data(self.notify_uid));
                let _ = DestroyIcon(icon);
                let _ = KillTimer(Some(self.main), TIMER_NOTIFY);
            }
        }
    }

    /// Menu refresh: `devices` = full rescan that drops devices that are gone right away;
    /// otherwise only the battery levels are read again (devices keep their grace period).
    pub(super) fn manual_refresh(&mut self, devices: bool) {
        self.forget |= devices;
        self.manual = true;
        self.start_poll();
        self.paint(); // shows the ↻ indicator
    }

    pub(super) fn on_result(&mut self, mut fresh: Vec<DeviceStatus>) {
        apply_legacy_receiver_keys(&mut fresh);
        fresh.extend(demo_devices());
        self.infer_charging(&mut fresh);
        self.canonicalize(&mut fresh);
        self.polling = false;
        self.loaded = true;
        self.manual = false;
        self.devchange = false;
        if std::mem::take(&mut self.forget) {
            self.devices.retain(|k, _| self.kept.contains(k));
            self.order.retain(|k| self.kept.contains(k));
        }
        let keys: HashSet<String> = fresh.iter().map(|s| s.key.clone()).collect();
        // A device missing from this read:
        //  * read through a receiver / cable that is gone (unplugged): removed at once;
        //  * read through hardware that is still there: keep the last value for its grace
        //    period. Silence can mean sleep or, for passive reports, a read to retry;
        //  * Bluetooth / BLE / XInput devices are only reported while connected, so missing
        //    means disconnected: removed at once.
        self.devices.retain(|k, t| {
            if self.merged.contains_key(k) {
                return false; // a joined connection is now part of its target (#644)
            }
            if keys.contains(k) {
                return true;
            }
            let present = batteryhub::device::hid_device_present(&t.status);
            t.keep_after_missed_read(present, self.kept.contains(k), self.keep_hours)
        });
        self.offline_hw.clear();
        self.vibrations.clear_deadlines();
        self.merge(fresh);
        let live: HashSet<String> = self.devices.keys().cloned().collect();
        self.ring_charge.retain(|k, _| live.contains(k));
        if std::mem::take(&mut self.pending_change) {
            self.devchange = true;
            self.start_poll();
        }
        if let Some(pair) = self.find_duplicate_pair() {
            self.duplicate_prompt = Some(pair);
            let _ = unsafe { PostMessageW(Some(self.main), WM_SAME_NAME_PROMPT, WPARAM(0), LPARAM(0)) };
        }
    }

    /// Finds two connections the user sees under the same name: both live, or one live and one of
    /// another kind that is off now (#818). One offer per pair is kept in
    /// the registry, so a declined (or accepted) offer never comes back after a restart.
    pub(super) fn find_duplicate_pair(&self) -> Option<(String, String)> {
        if !settings::same_name_prompt(SETTINGS_KEY) {
            return None;
        }
        // Name -> keys; key -> (live, kind of connection).
        let mut groups: BTreeMap<String, Vec<String>> = BTreeMap::new();
        let mut links: HashMap<String, (bool, String)> = HashMap::new();
        for (s, _) in self.dashboard_devices() {
            let live = s.connected && !s.asleep;
            if (s.connected && s.asleep) || s.key.starts_with("demo:") || settings::is_merged(&self.merged, &s.key) {
                continue;
            }
            let name = s.name.trim();
            if !name.is_empty() {
                groups.entry(name.to_lowercase()).or_default().push(s.key.clone());
                links.insert(s.key.clone(), (live, s.via.clone()));
            }
        }
        groups.values().find_map(|keys| {
            first_unasked_pair(keys, |a, b| {
                let receiver = |key: &str| self.devices.get(key).and_then(|t| t.status.receiver.as_ref());
                let same_receiver_family = receiver(a).zip(receiver(b)).is_some_and(|(a, b)| a.legacy_key == b.legacy_key);
                same_receiver_family || !same_device_pair(&links[a], &links[b]) || settings::duplicate_prompt_asked(SETTINGS_KEY, a, b)
            })
        })
    }
}

pub(super) fn apply_legacy_receiver_keys(fresh: &mut [DeviceStatus]) {
    for status in fresh {
        if let Some(receiver) = &status.receiver
            && settings::uses_legacy_receiver_key(SETTINGS_KEY, receiver.legacy_key, &status.key, receiver.only_receiver)
        {
            status.key = receiver.legacy_key.into();
        }
    }
}

/// The items of a widget that should show `want` and showed `shown` last time: what is new
/// appears, what is gone pops out where it was.
pub(super) fn arrive_and_leave(shown: &mut Vec<(String, Option<DeviceStatus>)>, presence: &mut HashMap<String, Presence>, want: Vec<(String, Option<DeviceStatus>)>) -> Vec<Item> {
    let old = std::mem::take(shown);
    // Gone since the last render: pops out.
    for (k, _) in &old {
        if !want.iter().any(|w| &w.0 == k) {
            presence.entry(k.clone()).or_insert(Presence { leaving: true, at: Instant::now() }).turn(true);
        }
    }
    // New: waits until what leaves has popped out, then appears, one after another.
    let wait = presence
        .values()
        .filter(|p| p.leaving)
        .map(|p| (POP_MS - p.at.elapsed().as_secs_f32() * 1000.0).max(0.0) as u64)
        .max()
        .unwrap_or(0);
    let mut n = 0;
    for (k, _) in &want {
        if let Some(p) = presence.get_mut(k) {
            p.turn(false);
        } else if !old.iter().any(|o| &o.0 == k) {
            let at = Instant::now() + std::time::Duration::from_millis(wait + n * STAGGER_MS);
            presence.insert(k.clone(), Presence { leaving: false, at });
            n += 1;
        }
    }
    // Leaving items stay where they were: after the item before them in the last render.
    let mut list: Vec<(String, Option<DeviceStatus>, bool)> = want.into_iter().map(|(k, d)| (k, d, true)).collect();
    for (j, (k, d)) in old.iter().enumerate() {
        if list.iter().any(|l| &l.0 == k) || !presence.get(k).is_some_and(|p| p.leaving) {
            continue;
        }
        let at = old[..j].iter().rev().find_map(|(before, _)| list.iter().position(|l| &l.0 == before)).map(|i| i + 1).unwrap_or(0);
        list.insert(at, (k.clone(), d.clone(), false));
    }
    let mut out = Vec::with_capacity(list.len());
    let mut vis = 0;
    for (key, dev, live) in list {
        let (f, p, done) = presence.get(&key).map(|p| p.frame()).unwrap_or((1.0, 1.0, false));
        if done {
            presence.remove(&key);
            if !live {
                continue;
            }
        }
        let v = (live && dev.is_some()).then(|| {
            vis += 1;
            vis - 1
        });
        shown.push((key.clone(), dev.clone()));
        out.push(Item { key, dev, vis: v, f: if done { 1.0 } else { f }, p: if done { 1.0 } else { p } });
    }
    out
}

/// Whether two same-named connections (live, kind of connection) can be one device worth asking
/// about: both live, or one live and the other of another kind (two units of the same model on
/// the same kind of connection, one of them off, are left alone).
pub(super) fn same_device_pair(a: &(bool, String), b: &(bool, String)) -> bool {
    (a.0 && b.0) || ((a.0 || b.0) && a.1 != b.1)
}

/// First pair of same-named connections whose offer has not been made yet (oldest keys first).
pub(super) fn first_unasked_pair(keys: &[String], asked: impl Fn(&str, &str) -> bool) -> Option<(String, String)> {
    for i in 0..keys.len() {
        for j in i + 1..keys.len() {
            let (a, b) = if keys[i] <= keys[j] { (&keys[i], &keys[j]) } else { (&keys[j], &keys[i]) };
            if !asked(a, b) {
                return Some((a.clone(), b.clone()));
            }
        }
    }
    None
}

impl App {
    /// The sensors' readings arrived (sysmon.rs): their widgets and an open sensor card are
    /// drawn again.
    pub(super) fn on_sys_result(&mut self, mut fresh: Vec<Sensor>) {
        let sources = self.requested_sources();
        if !sources.any() {
            return;
        }
        let first = self.sensors.is_empty() && !fresh.is_empty();
        let keys_changed = self.sensors.len() != fresh.len()
            || self.sensors.iter().zip(&fresh).any(|(a, b)| a.status.key != b.status.key);
        self.sensor_log.retain(|key, _| fresh.iter().any(|s| s.status.key == *key));
        for s in fresh.iter_mut() {
            s.status.name = self.names.get(&s.status.key).cloned().unwrap_or_else(|| s.default_name());
            let log = self.sensor_log.entry(s.status.key.clone()).or_default();
            if log.len() >= batteryhub::sysmon::LOG_LEN {
                log.pop_front();
            }
            log.push_back(s.status.temp.unwrap_or(s.status.percent));
        }
        if sources.net {
            if let Some(sample) = fresh.iter().find_map(|s| s.net) {
                self.net_log.record(sample);
            } else {
                self.net_log.expire(Instant::now());
            }
        }
        self.sensors = fresh;
        self.sensor_seq += 1;
        self.paint_sensors();
        if first {
            self.sync_sensor_strips();
        }
        if keys_changed {
            send_settings_snapshot_from(self);
        }
        self.refresh_open_card(true);
    }

    /// Redraws the open card at its current device's position after a read or a change in age.
    pub(super) fn refresh_open_card(&mut self, sensor: bool) {
        let Some(key) = self.card_anim.content.as_ref().map(|c| c.key.clone()) else { return };
        if !self.card_anim.visible || !self.card_anim.showing || sensor != key.starts_with(batteryhub::sysmon::SYS_PREFIX) {
            return;
        }
        let strip = self.card_pinned.as_ref().map_or(self.tip_on, |p| p.1);
        if self.is_sensor(strip) != sensor {
            return;
        }
        let hit = self.view(strip).and_then(|v| v.hits.iter().find(|h| self.strip_device(strip, h.2).is_some_and(|d| d.key == key)).copied());
        if let Some((from, to, i)) = hit {
            self.show_card(i, strip, from, to);
        } else if sensor && !self.sensors.iter().any(|s| s.status.key == key) {
            self.hide_tip();
        }
    }
}

impl App {
    /// Re-reads the taskbar theme and TaskbarOffset (start-up and WM_SETTINGCHANGE only).
    pub(super) fn refresh_settings(&mut self) {
        self.overflow_notice_shown |= batteryhub::util::reg_get_dword(SETTINGS_KEY, OVERFLOW_NOTICE_SHOWN) == Some(1);
        settings::forget_obsolete_merges(SETTINGS_KEY);
        self.light = ui::taskbar_is_light();
        self.offset = batteryhub::util::reg_get_dword(SETTINGS_KEY, "TaskbarOffset").unwrap_or(0);
        let side = batteryhub::util::reg_get_dword(SETTINGS_KEY, "WidgetLeft").unwrap_or(0);
        self.side = side.min(SIDE_FREE);
        self.align_left = side != SIDE_RIGHT;
        self.after_icons = side == SIDE_ICONS;
        self.free_x = batteryhub::util::reg_get_dword(SETTINGS_KEY, "WidgetFreeX").unwrap_or(0) as i32;
        self.mirroring = batteryhub::util::reg_get_dword(SETTINGS_KEY, "MirrorWidgets").is_none_or(|v| v != 0);
        self.lock_order = batteryhub::util::reg_get_dword(SETTINGS_KEY, "LockDeviceOrder").unwrap_or(0) != 0;
        self.charge_anim = batteryhub::util::reg_get_dword(SETTINGS_KEY, "ChargingAnimation").unwrap_or(0) != 0;
        self.grey_card = batteryhub::util::reg_get_dword(SETTINGS_KEY, "GreyCard").unwrap_or(0) != 0;
        self.captions_off = batteryhub::util::reg_get_dword(SETTINGS_KEY, "HideCaptions").unwrap_or(0) != 0;
        self.level_colors = batteryhub::util::reg_get_dword(SETTINGS_KEY, "LevelColors").unwrap_or(0) != 0;
        self.ring = batteryhub::util::reg_get_dword(SETTINGS_KEY, "WidgetStyle").unwrap_or(0) == 1;
        self.percent_off = batteryhub::util::reg_get_dword(SETTINGS_KEY, "HidePercent").unwrap_or(0) != 0;
        self.ring_percent = batteryhub::util::reg_get_dword(SETTINGS_KEY, "RingPercent").unwrap_or(0) != 0;
        self.show_bar = batteryhub::util::reg_get_dword(SETTINGS_KEY, "ShowBar").unwrap_or(0) != 0;
        self.text_size = batteryhub::util::reg_get_dword(SETTINGS_KEY, "TextSize").filter(|&v| (10..=20).contains(&v)).unwrap_or(TEXT_SIZE_DEFAULT);
        self.text_bold = batteryhub::util::reg_get_dword(SETTINGS_KEY, "TextBold").unwrap_or(0) != 0;
        self.connection_icons = batteryhub::util::reg_get_dword(SETTINGS_KEY, "ConnectionIcons").unwrap_or(0) != 0;
        self.voice_enabled = batteryhub::util::reg_get_dword(SETTINGS_KEY, "LowBatterySound").unwrap_or(0) != 0;
        self.keep_hours = keep_level_hours();
        settings::ORDER_LOCKED.store(self.lock_order, std::sync::atomic::Ordering::Relaxed);
        self.hide_empty = batteryhub::util::reg_get_dword(SETTINGS_KEY, "HideWhenEmpty").unwrap_or(0) != 0;
        let enabled = |name| batteryhub::util::reg_get_dword(SETTINGS_KEY, name).unwrap_or(0) != 0;
        self.sensor_sources = Sources { loads: enabled("SystemStats"), cpu_temp: enabled("CpuTemperature"), gpu_temp: enabled("GpuTemperature"), net: enabled("NetworkSpeed") };
        self.temp_text_off = batteryhub::util::reg_get_dword(SETTINGS_KEY, "HideTemperatureText").unwrap_or(0) != 0;
        self.hot_from = batteryhub::util::reg_get_dword(SETTINGS_KEY, "HotTemperature").map_or(0, |v| v as i32);
        self.temperature_unit = settings::temperature_unit(SETTINGS_KEY);
        self.offset_y = batteryhub::util::reg_get_dword(SETTINGS_KEY, "TaskbarOffsetY").unwrap_or(0) as i32;
        self.background = batteryhub::util::reg_get_dword(SETTINGS_KEY, "WidgetBackground").unwrap_or(0) != 0;
        self.icons_mode = batteryhub::util::reg_get_dword(SETTINGS_KEY, "NotificationIcons").unwrap_or(0) != 0;
        self.use_tray_space = batteryhub::util::reg_get_dword(SETTINGS_KEY, "WidgetInsideTray").unwrap_or(0) != 0;
        self.compact = batteryhub::util::reg_get_dword(SETTINGS_KEY, "CompactWidget").unwrap_or(0) != 0;
        self.choice = widget_choice();
    }
}
