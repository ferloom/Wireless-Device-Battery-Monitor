//! Akko / ROYALAXE (DeviceYZW) keyboards on the ODM 2.4 GHz receiver `05AC:024F` (Apple's vendor id
//! reused) with the product string "2.4G Wireless Device" or "Gaming keyboard". This is the same
//! receiver layout and protocol as `25A7:2420` in `requested.rs` (which keeps its own row there);
//! here the full read also shows the kept level dimmed (`asleep`) while the keyboard is idle.
//!
//! Protocol facts: original C++ BatteryHub `src/drivers/akko_keyboard.cpp` and
//! `docs/akko_keyboard_receiver.md` (GPL-3.0; Akko's web driver web.akkogear.com device type
//! "DeviceYZW", class ZF; s0ng1v/Octans' `yc300` `0x83` read). Verified on hardware on `05AC:024F`:
//! `FD` -> `AA 55 01`, `FB` -> `00 5A 01 00` (90 %, asleep/away) and `0x83` -> all zeros. Verified on
//! an FL ESPORTS Q75 (腹灵 Q75), the model this machine's receiver belongs to; other brands share the
//! ODM id and layout. (An earlier second `05AC:024F` interface named "Gaming keyboard" on this machine
//! only echoed feature buffers, which the non-echo check and the `FD` link gate reject.)
//!
//! The receiver's `FB` frame is `[can read][level][0 = online, 1 = not][can write]` and carries
//! **no charging flag** (Akko's web driver DeviceYZW class ZF; battery-hub table.js says so
//! explicitly). The keyboard MCU itself *does* report charging through command `0x83`, read two ways
//! (both verified on FL ESPORTS Q75 with changing sentinel bytes 2..3 overwritten by the reply):
//!  1. Over pure 2.4G through the receiver: Akko `ZF` `readMsg` handshake (`FB` flow control, `0x83`
//!     query, then `FC` read notice + `GetFeature`) returns `00 83 LL CC ..` with `LL` = level % and
//!     `CC` = charge state (`0` = not charging, non-zero = on power/charging). Works even when the
//!     keyboard charges from a wall adapter or stays in 2.4G mode with no USB data interface.
//!  2. Directly on the keyboard's own USB collection "Gaming keyboard" when that USB data interface
//!     is enumerated (no `FC` notice needed there).
//! Both are merged with the receiver into one device entry. Only when neither `0x83` reply is
//! available is charging *estimated* from rising live levels on `FB`.
//!
//! Read-only feature reports on the keyboard collection (0001:0006, interface 0, 65-byte feature
//! report). Windows keeps keyboard collections for itself, so the handle is opened without
//! read/write access (`open_feature_only`): no key report is ever read, and nothing else is sent.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::device::{DeviceKind, DeviceStatus, PollContext};
use crate::hid::{self, HidColl, HidDev};
use crate::util::{hex4, sleep_ms};

const IDS: [(u16, u16); 1] = [(0x05AC, 0x024F)];
const LEN: usize = 65;
const CMD_STATUS: u8 = 0x83;
const CMD_LINK: u8 = 0xFD;
const CMD_BATTERY: u8 = 0xFB;
/// Akko `ZF` `noticeReadByFC`: tells the receiver to hand over the keyboard's command reply.
const CMD_READ_NOTICE: u8 = 0xFC;
const READS: u32 = 4;
const READ_WAIT_MS: u64 = 20;

/// FD / FB answered for this family: skip the 0x83 query until FD stops linking.
static AKKO_READS: AtomicBool = AtomicBool::new(false);
/// Level can climb slowly (1 % steps minutes apart on a large keyboard battery); keep the estimate
/// alive this long after the last observed rise.
const CHARGE_WINDOW: Duration = Duration::from_secs(10 * 60);
static CHARGE: Mutex<ChargeEstimate> = Mutex::new(ChargeEstimate { last: None, estimated_at: None });

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Reading {
    /// Level 1..=100, or -1 when unknown right now.
    percent: i32,
    charging: bool,
    asleep: bool,
}

fn is_channel(c: &HidColl) -> bool {
    c.iface == 0 && c.page() == 0x0001 && c.usage() == 0x0006 && c.feat_len() == LEN as u16
}

fn status_request() -> [u8; LEN] {
    let mut r = [0u8; LEN];
    r[1] = CMD_STATUS;
    r[8] = !CMD_STATUS; // 7C = ~83
    r
}

fn link_request() -> [u8; LEN] {
    let mut r = [0u8; LEN];
    r[1] = CMD_LINK;
    r
}

fn battery_request() -> [u8; LEN] {
    let mut r = [0u8; LEN];
    r[1] = CMD_BATTERY;
    r
}

/// `0x83` query with sentinel bytes where the Q75 MCU writes its reply. Bytes 4..8 and the checksum
/// are left untouched by the reply, so a reply is proven real by byte 1 (`83`) staying in place while
/// bytes 2..3 change from the sentinels and bytes 4..9 stay identical (pure echo rejected).
fn cable_status_request() -> [u8; LEN] {
    let mut r = [0u8; LEN];
    r[1] = CMD_STATUS;
    r[2..8].copy_from_slice(&[0x22, 0x33, 0x44, 0x55, 0x66, 0x77]);
    r[8] = 255u8.wrapping_sub(r[1..8].iter().fold(0u8, |s, &x| s.wrapping_add(x)));
    r
}

fn parse_cable_status(r: &[u8], req: &[u8; LEN]) -> Option<Reading> {
    if r.len() != LEN || r[1] != CMD_STATUS || r[4..9] != req[4..9] || r[2..4] == req[2..4] || !(1..=100).contains(&r[2]) {
        return None;
    }
    Some(Reading { percent: i32::from(r[2]), charging: r[3] != 0, asleep: false })
}

fn read_cable_status(c: &HidColl) -> Option<Reading> {
    let d = HidDev::open_feature_only(c)?;
    let req = cable_status_request();
    match exchange(&d, &req) {
        Exchange::Answered(r) => parse_cable_status(&r, &req),
        _ => None,
    }
}

/// A reply is real only when it is neither all zeros after the report id nor an echo of the request
/// payload. Receivers that do not speak the command leave the feature buffer holding our own write.
fn is_answer(r: &[u8], req: &[u8; LEN]) -> bool {
    r.len() == LEN && r[1..].iter().any(|&b| b != 0) && r[1..] != req[1..]
}

/// `0x83` reply (65 bytes, report id 0 at index 0): `00 00 LL CC 01 00 01` while linked, or
/// `00 00 LL 00 00 00 00` offline/asleep. `None` for any other shape; `read` then stops instead of
/// falling through to FD/FB, because `0x83` already drew a real answer.
fn parse_status(r: &[u8]) -> Option<Reading> {
    if r.len() != LEN {
        return None;
    }
    let level = r[2] as i32;
    if !(1..=100).contains(&level) {
        return None;
    }
    if r[4..7] == [1, 0, 1] {
        return Some(Reading { percent: level, charging: r[3] != 0, asleep: false });
    }
    if r[1] == 0 && r[4..7] == [0, 0, 0] {
        return Some(Reading { percent: -1, charging: false, asleep: true });
    }
    None
}

fn parse_link(r: &[u8]) -> bool {
    r.len() == LEN && r[1] == 0xAA && r[2] == 0x55
}

/// `FB` reply after the report id: `[can read][level][link: 0 = online/awake, 1 = not][can write]`.
/// Byte 1 is only the receiver's flow-control `can read` flag (it can momentarily read 0 on a busy
/// link, e.g. `00 LL 00 00`); link state is byte 3 (`asleep = r[3] != 0`), which is also Akko's own
/// `ZF` definition `isOnline = (i[2] === 0)` and Octans's `buf[3] != 0 -> asleep`.
fn parse_battery(r: &[u8]) -> Option<Reading> {
    if r.len() != LEN || r[1] > 1 || r[3] > 1 || r[4] > 1 || !(1..=100).contains(&r[2]) {
        return None;
    }
    Some(Reading { percent: i32::from(r[2]), charging: false, asleep: r[3] != 0 })
}

enum Exchange {
    Answered(Vec<u8>),
    Silent,
    Failed,
}

fn exchange(d: &HidDev, req: &[u8; LEN]) -> Exchange {
    if !d.set_feature(req) {
        return Exchange::Failed;
    }
    for _ in 0..READS {
        sleep_ms(READ_WAIT_MS);
        match d.get_feature(0) {
            Some(r) if r.len() == LEN => {
                if is_answer(&r, req) {
                    return Exchange::Answered(r);
                }
            }
            _ => return Exchange::Failed,
        }
    }
    Exchange::Silent
}

/// Receiver-side reading plus `has_reported_charging` (true when the level/charging flag came from
/// the keyboard's `0x83` reply rather than the charging-flag-less `FB` frame).
/// Royal Axe `0x83` status first, else `FD` link check, then tunneled `0x83` via the `FC` read
/// notice (works even when charging from a wall adapter on 2.4G with no USB data interface), and
/// only as a last resort the plain `FB` battery frame.
fn read_dongle(c: &HidColl) -> Option<(Reading, bool)> {
    let d = HidDev::open_feature_only(c)?;
    if !AKKO_READS.load(Ordering::Relaxed)
        && let Exchange::Answered(r) = exchange(&d, &status_request())
    {
        // A real non-echo answer to plain 0x83 ends the query chain either way on that receiver:
        // never poke such a device with FD/FB frames it did not expect.
        return parse_status(&r).map(|rd| (rd, true));
    }
    match exchange(&d, &link_request()) {
        Exchange::Answered(r) if parse_link(&r) => AKKO_READS.store(true, Ordering::Relaxed),
        _ => {
            AKKO_READS.store(false, Ordering::Relaxed);
            return None;
        }
    }
    if let Some(rd) = read_tunneled_status(&d) {
        LAST_FB.store(rd.percent, Ordering::Relaxed);
        return Some((rd, true));
    }
    read_fb(&d).map(|rd| (rd, false))
}

/// Read the keyboard's `0x83` status through the 2.4G receiver: send `0x83` (BIT7 checksum at byte 8),
/// then pull the keyboard's response buffer with `FC` (`noticeReadByFC` in Akko `ZF`) every ~40 ms (up to 14 tries)
/// until a reply arrives. Without `FC` the dongle returns all zeros to `0x83`, and `FB`'s `can read`
/// flag cannot be used to time this because `FB` itself marks that flag 1 while `0x83` is still in
/// flight. Verified on Q75 over pure 2.4G: 8/8 sentinel-distinct queries answered in 150–350 ms with
/// bytes 2..3 overwritten as `[level %][charge state]` (byte 4 zeroed and checksum recomputed).
fn read_tunneled_status(d: &HidDev) -> Option<Reading> {
    let req = cable_status_request();
    if !d.set_feature(&req) {
        return None;
    }
    sleep_ms(40);
    let mut notice = [0u8; LEN];
    notice[1] = CMD_READ_NOTICE;
    for _ in 0..14 {
        if !d.set_feature(&notice) {
            return None;
        }
        sleep_ms(20);
        if let Some(r) = d.get_feature(0)
            && let Some(rd) = parse_tunneled_status(&r, &req)
        {
            return Some(rd);
        }
        sleep_ms(20);
    }
    None
}

fn parse_tunneled_status(r: &[u8], req: &[u8; LEN]) -> Option<Reading> {
    if r.len() != LEN || r[1] != CMD_STATUS || r[2..4] == req[2..4] || !(1..=100).contains(&r[2]) {
        return None;
    }
    Some(Reading { percent: i32::from(r[2]), charging: r[3] != 0, asleep: false })
}

/// Last `FB` level that passed validation, kept so a momentarily busy receiver shows its kept level
/// instead of dropping to "?".
static LAST_FB: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(-1);

/// Reads `FB` for up to ~240 ms, skipping late `FD` replies (`AA 55 ...`) or other frames that arrive
/// first instead of giving up on the first non-echo packet.
fn read_fb(d: &HidDev) -> Option<Reading> {
    let req = battery_request();
    for _ in 0..12 {
        if !d.set_feature(&req) {
            return None;
        }
        sleep_ms(READ_WAIT_MS);
        if let Some(r) = d.get_feature(0)
            && let Some(rd) = parse_battery(&r)
        {
            LAST_FB.store(rd.percent, Ordering::Relaxed);
            return Some(rd);
        }
    }
    let last = LAST_FB.load(Ordering::Relaxed);
    Some(Reading { percent: if (1..=100).contains(&last) { last } else { -1 }, charging: false, asleep: true })
}

fn name(c: &HidColl) -> String {
    let n = hid::product_string(c);
    let n = n.trim();
    let generic = n.is_empty() || n.eq_ignore_ascii_case("gaming keyboard") || n.eq_ignore_ascii_case("2.4g wireless device");
    if generic { "Wireless keyboard".into() } else { n.to_string() }
}

/// Estimated charging from a rising level on live readings (`FB` has no charging flag). Kept levels
/// reported while asleep are never observed. A small 1 % dip can come from radio bursts, so only a
/// 2 % or larger drop clears the estimate immediately.
#[derive(Debug)]
struct ChargeEstimate {
    last: Option<(Instant, i32)>,
    estimated_at: Option<Instant>,
}

impl ChargeEstimate {
    fn observe(&mut self, now: Instant, rd: Reading) {
        if rd.asleep || !(1..=100).contains(&rd.percent) {
            return;
        }
        let prev = self.last.replace((now, rd.percent));
        let Some((before, prev_level)) = prev else { return };
        if now.saturating_duration_since(before) > CHARGE_WINDOW || rd.percent <= prev_level - 2 {
            self.estimated_at = None;
        } else if rd.percent > prev_level {
            self.estimated_at = Some(now);
        }
    }

    fn active(&self, now: Instant) -> bool {
        self.estimated_at.is_some_and(|at| now.saturating_duration_since(at) < CHARGE_WINDOW)
    }
}

pub fn poll(ctx: &mut PollContext) {
    for (vid, pid) in IDS {
        if ctx.is_claimed(vid, pid) {
            continue;
        }
        let colls = ctx.find(vid, pid, is_channel);
        // 1. USB cable MCU interface ("Gaming keyboard"): exact live level and charging flag.
        let cable = colls.iter().find_map(|c| read_cable_status(c).map(|rd| (c, rd)));
        // 2. 2.4 GHz receiver interface ("2.4G Wireless Device"): tunneled 0x83, else FD/FB.
        // Skip the dongle read when the USB cable already answered so we do not block on 2.4G I/O.
        let dongle = if cable.is_some() {
            None
        } else {
            colls.iter().find_map(|c| read_dongle(c).map(|v| (c, v)))
        };
        let Some(ref_c) = cable.map(|(c, _)| c).or_else(|| dongle.map(|(c, _)| c)) else { continue };
        let now = Instant::now();
        let (percent, charging, charging_estimated, asleep) = if let Some((_, cr)) = cable {
            CHARGE.lock().unwrap_or_else(|e| e.into_inner()).estimated_at = None;
            (cr.percent, cr.charging, false, cr.asleep)
        } else if let Some((_, (dr, reported_power))) = dongle {
            let mut est = CHARGE.lock().unwrap_or_else(|e| e.into_inner());
            let estimated = if reported_power {
                // Real reported power state: never let level jitter imply charging on top of it.
                est.estimated_at = None;
                false
            } else {
                est.observe(now, dr);
                est.active(now)
            };
            (dr.percent, dr.charging, estimated, dr.asleep)
        } else {
            unreachable!()
        };
        let s = DeviceStatus {
            key: format!("akko:{}:{}", hex4(vid), hex4(pid)),
            name: name(ref_c),
            kind: DeviceKind::Keyboard,
            via: if cable.is_some() { "USB cable".into() } else { "2.4 GHz receiver".into() },
            hw: Some((vid, pid)),
            grace_sec: 1800,
            percent,
            charging,
            charging_estimated,
            asleep,
            ..Default::default()
        };
        ctx.add(s, vid, pid);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(start: &[u8]) -> Vec<u8> {
        let mut r = vec![0u8; LEN];
        r[..start.len()].copy_from_slice(start);
        r
    }

    #[test]
    fn requests_and_echo_rejection() {
        let r = status_request();
        assert_eq!(r.len(), 65);
        assert_eq!(&r[..9], &[0x00, 0x83, 0, 0, 0, 0, 0, 0, 0x7C]);
        assert!(r[9..].iter().all(|&b| b == 0));
        assert_eq!(link_request()[1], 0xFD);
        assert_eq!(battery_request()[1], 0xFB);

        // Exact echoes and all-zero buffers are never accepted as answers.
        assert!(!is_answer(&status_request(), &status_request()));
        assert!(!is_answer(&battery_request(), &battery_request()));
        assert!(!is_answer(&[0u8; LEN], &battery_request()));
        assert!(is_answer(&frame(&[0, 0xAA, 0x55, 1]), &link_request()));
    }

    #[test]
    fn status_frames() {
        assert_eq!(
            parse_status(&frame(&[0, 0, 88, 1, 1, 0, 1])),
            Some(Reading { percent: 88, charging: true, asleep: false })
        );
        assert_eq!(
            parse_status(&frame(&[0, 0, 64, 0, 1, 0, 1])),
            Some(Reading { percent: 64, charging: false, asleep: false })
        );
        assert_eq!(
            parse_status(&frame(&[0, 0, 55, 0, 0, 0, 0])),
            Some(Reading { percent: -1, charging: false, asleep: true })
        );
        // The echo-with-level shape seen on the non-receiver 05AC:024F interface is rejected.
        assert_eq!(parse_status(&frame(&[0, 0x83, 0x5A, 1, 0, 0, 0, 0, 0x7C])), None);
        assert_eq!(parse_status(&frame(&[0, 0, 0, 0, 1, 0, 1])), None);
        assert_eq!(parse_status(&frame(&[0, 0, 101, 0, 1, 0, 1])), None);
        assert_eq!(parse_status(&frame(&[0, 0, 88, 1, 1])), None); // short report
    }

    #[test]
    fn battery_frames() {
        assert!(parse_link(&frame(&[0, 0xAA, 0x55, 1])));
        assert!(!parse_link(&battery_request()));

        // Awake, live level.
        assert_eq!(
            parse_battery(&frame(&[0, 1, 0x3A, 0, 1])),
            Some(Reading { percent: 58, charging: false, asleep: false })
        );
        // Idle and asleep/away keep the level and are shown dimmed. The last one is this machine's.
        assert_eq!(
            parse_battery(&frame(&[0, 1, 0x3D, 1, 1])),
            Some(Reading { percent: 61, charging: false, asleep: true })
        );
        assert_eq!(
            parse_battery(&frame(&[0, 0, 0x5A, 1, 0])),
            Some(Reading { percent: 90, charging: false, asleep: true })
        );
        // Read-busy (can read = 0) while the 2.4G link is still online (byte 3 = 0): not asleep.
        assert_eq!(
            parse_battery(&frame(&[0, 0, 0x55, 0, 0])),
            Some(Reading { percent: 0x55, charging: false, asleep: false })
        );
        assert_eq!(parse_battery(&battery_request()), None);
        assert_eq!(parse_battery(&frame(&[0, 2, 60, 0, 1])), None);
        assert_eq!(parse_battery(&frame(&[0, 1, 0, 0, 1])), None);
        assert_eq!(parse_battery(&frame(&[0, 1, 101, 0, 1])), None);
    }

    #[test]
    fn estimated_charging_follows_live_level_rises_only() {
        let t0 = Instant::now();
        let mut est = ChargeEstimate { last: None, estimated_at: None };
        let live = |p| Reading { percent: p, charging: false, asleep: false };
        let asleep = |p| Reading { percent: p, charging: false, asleep: true };
        est.observe(t0, live(40));
        assert!(!est.active(t0)); // one sample alone does not prove charging
        est.observe(t0 + Duration::from_secs(60), live(41));
        assert!(est.active(t0 + Duration::from_secs(60))); // level rose: estimated charging
        assert!(est.active(t0 + Duration::from_secs(5 * 60)));
        // Kept asleep frames are ignored, even if their level differs.
        est.observe(t0 + Duration::from_secs(6 * 60), asleep(30));
        assert!(est.active(t0 + Duration::from_secs(6 * 60)));
        assert!(!est.active(t0 + Duration::from_secs(11 * 60))); // expired after the window
        // A real drop clears it right away, while a 1 % radio-burst dip does not.
        est.observe(t0 + Duration::from_secs(20 * 60), live(60));
        est.observe(t0 + Duration::from_secs(21 * 60), live(61));
        assert!(est.active(t0 + Duration::from_secs(21 * 60)));
        est.observe(t0 + Duration::from_secs(22 * 60), live(60));
        assert!(est.active(t0 + Duration::from_secs(22 * 60)));
        est.observe(t0 + Duration::from_secs(23 * 60), live(58));
        assert!(!est.active(t0 + Duration::from_secs(23 * 60)));
    }

    #[test]
    fn cable_status_reads_overwritten_bytes_only() {
        let req = cable_status_request();
        assert_eq!(&req[..9], &[0x00, 0x83, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0xB1]);

        // Verified on FL ESPORTS Q75's wired "Gaming keyboard" collection: 5A (90 %) and 01 (charging).
        let mut live = req;
        live[2] = 0x5A;
        live[3] = 0x01;
        assert_eq!(
            parse_cable_status(&live, &req),
            Some(Reading { percent: 90, charging: true, asleep: false })
        );
        live[3] = 0x00;
        assert_eq!(
            parse_cable_status(&live, &req),
            Some(Reading { percent: 90, charging: false, asleep: false })
        );

        // Pure echo (FD/FB/82 on that interface), all-zero feature buffer (dongle 0x83), bad level.
        assert_eq!(parse_cable_status(&req, &req), None);
        assert_eq!(parse_cable_status(&[0u8; LEN], &req), None);
        let mut too_high = live;
        too_high[2] = 101;
        assert_eq!(parse_cable_status(&too_high, &req), None);
        // A frame whose untouched tail was also modified is not this reply shape.
        let mut wrong_tail = live;
        wrong_tail[4] = 0x01;
        assert_eq!(parse_cable_status(&wrong_tail, &req), None);
    }

    #[test]
    fn tunneled_status_reads_fc_reply_not_echo() {
        let req = cable_status_request();
        // Recorded over 2.4G with FC notice: 100 % (64), charging (01), byte 4 kept, checksum updated.
        assert_eq!(
            parse_tunneled_status(&frame(&[0x00, 0x83, 0x64, 0x01, 0x44, 0x00, 0x00, 0x00, 0xE3]), &req),
            Some(Reading { percent: 100, charging: true, asleep: false })
        );
        assert_eq!(
            parse_tunneled_status(&frame(&[0x00, 0x83, 0x50, 0x00, 0xCC, 0x00, 0x00, 0x00, 0x4B]), &req),
            Some(Reading { percent: 80, charging: false, asleep: false })
        );
        // Pure echo, all-zero buffer and receiver AA55 frame are rejected.
        assert_eq!(parse_tunneled_status(&req, &req), None);
        assert_eq!(parse_tunneled_status(&[0u8; LEN], &req), None);
        assert_eq!(parse_tunneled_status(&frame(&[0x00, 0xAA, 0x55, 1]), &req), None);
    }

    #[test]
    fn channel_layout() {
        let good = HidColl { iface: 0, usage_page: 0x0001, usage_id: 0x0006, feature_len: 65, ..Default::default() };
        assert!(is_channel(&good));
        assert!(!is_channel(&HidColl { iface: 1, ..good.clone() }));
        assert!(!is_channel(&HidColl { feature_len: 0, ..good.clone() }));
        assert!(!is_channel(&HidColl { usage_page: 0xFF60, ..good }));
    }
}
