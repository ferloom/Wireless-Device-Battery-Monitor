//! MCHOSE wireless mice (K7 / K7 Ultra, L7, M7, A7 families) on their 2.4 GHz receiver or USB cable
//! (VID 5253; several models share a receiver PID, so the name comes from the product string).
//!
//! Protocol as documented by mchose-linux (github.com/alexfrih/mchose-linux, PROTOCOL.md, recovered
//! from MCHOSE's M HUB driver) and the original C++ BatteryHub (GPL-3.0, src/drivers/mchose.cpp,
//! verified on an L7 Ultra 5253:1020); implemented here from those facts. On the vendor collection
//! (usage page FF01, usage 0001, 65-byte feature report 12) every payload byte is inverted (^ FF),
//! padding included:
//!
//!   request  set feature  12 F9 FF FF ...         (command 06 = status)
//!   reply    get feature  12 F9 <payload ^ FF>
//!            payload: vid u16 LE (5253), model u16, firmware u32, flags u8 (09 receiver,
//!            00 cable), level u8 (0..100), charging u8
//!
//! While the mouse sleeps the receiver echoes the command with an all-zero payload: the mouse is
//! then reported asleep (the app keeps its last level) and asked again after ASLEEP_QUERY_EVERY.
//! The request has to be sent again for every read attempt.
//!
//! Some receivers answer on the family's short report 11 instead of 12 (same bytes): HaloBattery (MIT,
//! github.com/HeyOkay/HaloBattery, providers/mchose.py, M7 Ultra on 5253:1020) and MouseDock (MIT,
//! github.com/late-autumn-gif/mousedock, docs/A7-ULTRA-M2-V5-HE.md, A7 Ultra on 5253:1020) read it
//! there, so 11 is asked when 12 gives nothing (L7 Ultra+, issue #192).
//!
//! The same protocol runs on MCHOSE's Realtek ODM receivers with VID 3837 (original C++ BatteryHub,
//! mchose.cpp: A5 V2 Ultra 3837:100C verified there, K7 Ultra 3837:1001, A7 V2 Ultra+ 3837:100B,
//! 100A, 1012). Only those product ids are asked: other 3837 products (G3 V2, keyboards, headsets)
//! speak other protocols. Their vid field is 41E4 (100C) or 3837 (1001).
//!
//! The A5 V2 Ultra's cable 41E4:1101 and its other 4K receiver 41E4:1102 take the same exchange
//! (BrimDeck, Apache-2.0, after MCHOSE-Tray-Indicator, MIT, measured on the cable; vigil-watt, MIT;
//! requested in issue #1038).
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::device::{DeviceKind, DeviceStatus, DpiState, PollContext};
use crate::hid::{self, HidColl, HidDev};
use crate::util::{hex4, sleep_ms};

const VID: u16 = 0x5253;
const VID_REALTEK: u16 = 0x3837;
const REALTEK_PIDS: [u16; 5] = [0x100C, 0x100B, 0x100A, 0x1001, 0x1012];
const REALTEK_FIELDS: [u16; 2] = [0x41E4, VID_REALTEK];
/// The A5 V2 Ultra under MCHOSE's other vendor id: its cable and its second receiver.
const A5_V2_ULTRA: [(u16, u16); 2] = [(0x41E4, 0x1101), (0x41E4, 0x1102)];
/// A 5253 receiver may name either of MCHOSE's vendor ids (myfinder-device-battery,
/// engine/providers/mchose.py, MCHOSE_VIDS).
const MCHOSE_FIELDS: [u16; 2] = [VID, VID_REALTEK];
/// MCHOSE A5 Ultra on Realtek's own vendor id, asked only when the product string names it (M HUB's
/// V2 read 11 06; battery-hub, src/main/hid/drivers/mchose-mouse.js, and myfinder's capture).
const A5_ULTRA: (u16, u16) = (0x0BDA, 0x4762);
/// "g3 mouse 8k" is the G3 Ultra Dual 8K, read with the same frame by its owner (#985).
const A5_ULTRA_NAMES: [&str; 3] = ["a5 ultra", "mchose a5 ultra", "g3 mouse 8k"];
const A5_ULTRA_FIELDS: [u16; 2] = [0x0001, 0x0BDA];
/// The AX5 Pro Max's receiver on the same shared id, by its product string (#918).
const AX5_NAME: &str = "ax5 promax";
/// Feature reports, in the order they are tried.
const REPORTS: [u8; 2] = [0x12, 0x11];
const CMD_STATUS: u8 = 0x06;
const CMD_CONFIG_READ: u8 = 0x67;
const CMD_CONFIG_WRITE: u8 = 0x57;
const CONFIG_LEN: usize = 63;
const DPI_STAGES: usize = 6;
pub const DPI_MIN: u16 = 50;
pub const DPI_MAX: u16 = 42_000;
const DPI_STEP: u16 = 50;
const ATTEMPTS: usize = 5;
const CONFIG_ATTEMPTS: usize = 6;
const MIN_GAP: Duration = Duration::from_millis(30);
const ASLEEP_QUERY_EVERY: Duration = Duration::from_secs(60);

/// Serialises HID config/status transactions across background polling and interactive DPI writes.
static IO_LOCK: Mutex<()> = Mutex::new(());

/// The mouse stops answering if talked to too fast (mchose-linux PROTOCOL.md): keep a short floor
/// between feature transactions.
fn pace() {
    static LAST: Mutex<Option<Instant>> = Mutex::new(None);
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(at) = *last {
        let elapsed = at.elapsed();
        if elapsed < MIN_GAP {
            sleep_ms((MIN_GAP - elapsed).as_millis() as u64);
        }
    }
    *last = Some(Instant::now());
}

/// Whether `vid:pid` belongs to the MCHOSE feature-report (`0x12` config block) family that
/// supports on-board DPI stage reading and editing.
pub fn supports_dpi(vid: u16, pid: u16) -> bool {
    vid == VID || (vid == VID_REALTEK && REALTEK_PIDS.contains(&pid)) || A5_V2_ULTRA.contains(&(vid, pid))
}

/// Builds a `0x12` feature report for `cmd` and optional raw config `body`, with every payload byte
/// inverted (`^ 0xFF`).
pub fn config_request(cmd: u8, body: Option<&[u8]>, len: usize) -> Vec<u8> {
    let mut r = vec![0xFF; len.max(2 + CONFIG_LEN)];
    r[0] = 0x12;
    r[1] = cmd ^ 0xFF;
    if let Some(body) = body {
        for (dst, &src) in r[2..].iter_mut().zip(body.iter()) {
            *dst = src ^ 0xFF;
        }
    }
    r
}

/// Decodes a `0x12 0x67` full-config feature reply into its 63-byte raw body.
pub fn decode_config(r: &[u8]) -> Option<[u8; CONFIG_LEN]> {
    if r.len() < 2 + CONFIG_LEN || r[0] != 0x12 || r[1] != CMD_CONFIG_READ ^ 0xFF {
        return None;
    }
    let mut body = [0u8; CONFIG_LEN];
    let mut any_non_zero = false;
    for (dst, &src) in body.iter_mut().zip(&r[2..2 + CONFIG_LEN]) {
        let v = src ^ 0xFF;
        *dst = v;
        any_non_zero |= v != 0;
    }
    any_non_zero.then_some(body)
}

/// Extracts the on-board DPI stages and active stage from a 63-byte `0x12 0x67` config block.
/// Byte 1 low nibble = wired active stage, byte 2 low nibble = 2.4 GHz active stage,
/// bytes 4..16 = 6 X-axis DPI stages (u16 LE), byte 16 = enabled stage count.
pub fn parse_dpi(body: &[u8; CONFIG_LEN], cable: bool) -> Option<DpiState> {
    let count = body[16] as usize;
    if !(1..=DPI_STAGES).contains(&count) {
        return None;
    }
    let active = ((if cable { body[1] } else { body[2] }) & 0x0F) as usize;
    if active >= count {
        return None;
    }
    let mut stages = Vec::with_capacity(count);
    for i in 0..count {
        let off = 4 + i * 2;
        let v = u16::from_le_bytes([body[off], body[off + 1]]);
        if !(DPI_MIN..=DPI_MAX).contains(&v) {
            return None;
        }
        stages.push((i as u8, v));
    }
    Some(DpiState { active, stages })
}

/// Validates and snaps a requested DPI value to the nearest 50-DPI sensor step.
pub fn snap_dpi(value: u16) -> Option<u16> {
    if !(DPI_MIN..=DPI_MAX).contains(&value) {
        return None;
    }
    let step = u32::from(DPI_STEP);
    let snapped = ((u32::from(value) + step / 2) / step) * step;
    Some((snapped as u16).clamp(DPI_MIN, DPI_MAX))
}

/// Whether `got` matches `wrote`, ignoring bytes owned by the mouse firmware:
/// byte 3 (flips between 0x00 and 0x02 on stage change) and bit 0 of byte 17 (`sensor`).
fn config_matches(wrote: &[u8; CONFIG_LEN], got: &[u8; CONFIG_LEN]) -> bool {
    for i in 0..CONFIG_LEN {
        if i == 3 {
            continue;
        }
        if i == 17 {
            if (wrote[i] & !0x01) != (got[i] & !0x01) {
                return false;
            }
            continue;
        }
        if wrote[i] != got[i] {
            return false;
        }
    }
    true
}

fn set_config_stage(body: &mut [u8; CONFIG_LEN], slot: usize) -> bool {
    let count = body[16] as usize;
    if slot >= count || slot >= DPI_STAGES {
        return false;
    }
    let s = (slot as u8) & 0x0F;
    body[1] = (body[1] & 0xF0) | s;
    body[2] = (body[2] & 0xF0) | s;
    true
}

fn set_config_dpi(body: &mut [u8; CONFIG_LEN], slot: usize, value: u16) -> bool {
    let count = body[16] as usize;
    if slot >= count || slot >= DPI_STAGES {
        return false;
    }
    let le = value.to_le_bytes();
    let x_off = 4 + slot * 2;
    let y_off = 51 + slot * 2;
    body[x_off..x_off + 2].copy_from_slice(&le);
    body[y_off..y_off + 2].copy_from_slice(&le);
    true
}

fn read_config(d: &HidDev, len: usize) -> Option<[u8; CONFIG_LEN]> {
    if len < 2 + CONFIG_LEN {
        return None;
    }
    let req = config_request(CMD_CONFIG_READ, None, len);
    for attempt in 0..CONFIG_ATTEMPTS {
        if attempt > 0 {
            sleep_ms(80 * attempt as u64);
        }
        pace();
        if !d.set_feature(&req) {
            return None;
        }
        sleep_ms(50);
        pace();
        if let Some(body) = d.get_feature(0x12).and_then(|r| decode_config(&r)) {
            return Some(body);
        }
    }
    None
}

fn write_config_and_confirm(d: &HidDev, len: usize, target: &[u8; CONFIG_LEN]) -> Option<[u8; CONFIG_LEN]> {
    let req = config_request(CMD_CONFIG_WRITE, Some(target), len);
    pace();
    if !d.set_feature(&req) {
        return None;
    }
    for attempt in 0..CONFIG_ATTEMPTS {
        sleep_ms(100 * (attempt as u64 + 1));
        if let Some(got) = read_config(d, len)
            && config_matches(target, &got)
        {
            return Some(got);
        }
    }
    None
}

fn open_dpi(vid: u16, pid: u16) -> Option<(HidDev, usize, [u8; CONFIG_LEN])> {
    if !supports_dpi(vid, pid) {
        return None;
    }
    for c in crate::device::colls_of(vid, pid) {
        if c.page() != 0xFF01 || c.usage() != 0x0001 || c.feat_len() < (2 + CONFIG_LEN) as u16 {
            continue;
        }
        let Some(d) = HidDev::open_feature_only(&c) else { continue };
        let len = c.feat_len() as usize;
        if let Some(body) = read_config(&d, len) {
            return Some((d, len, body));
        }
    }
    None
}

/// Switches the mouse's active DPI stage to `slot` (left-click on a hover-card chip).
pub fn set_dpi_stage(vid: u16, pid: u16, slot: usize) -> Option<DpiState> {
    let _guard = IO_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (d, len, mut body) = open_dpi(vid, pid)?;
    if !set_config_stage(&mut body, slot) {
        return None;
    }
    let confirmed = write_config_and_confirm(&d, len, &body)?;
    parse_dpi(&confirmed, false)
}

/// Changes the DPI of `slot` to `value` (snapped to the nearest 50 DPI step) and writes the config
/// block back, keeping X and Y axes equal.
pub fn set_dpi_value(vid: u16, pid: u16, slot: usize, value: u16) -> Option<DpiState> {
    let value = snap_dpi(value)?;
    let _guard = IO_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (d, len, mut body) = open_dpi(vid, pid)?;
    if !set_config_dpi(&mut body, slot, value) {
        return None;
    }
    let confirmed = write_config_and_confirm(&d, len, &body)?;
    parse_dpi(&confirmed, false)
}

#[derive(Debug, PartialEq, Eq)]
pub enum Status {
    /// level, charging, on the cable
    Reading(i32, bool, bool),
    Asleep,
}

pub fn request(report: u8, len: usize) -> Vec<u8> {
    let mut r = vec![0xFF; len.max(2)];
    r[0] = report;
    r[1] = CMD_STATUS ^ 0xFF;
    r
}

/// Decodes a feature report read back (report ID included).
pub fn decode(r: &[u8]) -> Option<Status> {
    decode_fields(r, &MCHOSE_FIELDS)
}

/// The A5 Ultra's reply: short report only, vid field 0001 or 0BDA, then its own pid; level 0 is
/// the receiver answering without its mouse.
pub fn decode_a5_ultra(r: &[u8]) -> Option<Status> {
    if r.first() != Some(&0x11) {
        return None;
    }
    let status = decode_fields(r, &A5_ULTRA_FIELDS)?;
    if status == Status::Asleep {
        return Some(status);
    }
    if u16::from_le_bytes([r[4] ^ 0xFF, r[5] ^ 0xFF]) != A5_ULTRA.1 {
        return None;
    }
    Some(if matches!(status, Status::Reading(0, ..)) { Status::Asleep } else { status })
}

/// The AX5 Pro Max's reply, taken as M HUB takes it on this id (battery-hub, mchose-mouse.js:
/// report 11, the echoed command, level and charge state). Its id fields are not known, so they are
/// not checked; level 0 is the receiver without its mouse. Not confirmed on hardware.
pub fn decode_ax5(r: &[u8]) -> Option<Status> {
    if r.len() < 13 || r[0] != 0x11 || r[1] != CMD_STATUS ^ 0xFF {
        return None;
    }
    let [flags, level, charge] = [r[10] ^ 0xFF, r[11] ^ 0xFF, r[12] ^ 0xFF];
    match level {
        0 => Some(Status::Asleep),
        1..=100 => Some(Status::Reading(level.into(), charge != 0, flags == 0 && charge != 0)),
        _ => None,
    }
}

/// Like decode, accepting any of `fields` as the payload's vid field.
pub fn decode_fields(r: &[u8], fields: &[u16]) -> Option<Status> {
    if r.len() < 13 || !REPORTS.contains(&r[0]) || r[1] != CMD_STATUS ^ 0xFF {
        return None;
    }
    let p: Vec<u8> = r[2..13].iter().map(|b| b ^ 0xFF).collect();
    if p.iter().all(|&b| b == 0) {
        return Some(Status::Asleep);
    }
    if !fields.contains(&u16::from_le_bytes([p[0], p[1]])) || p[9] > 100 {
        return None;
    }
    let charging = p[10] != 0;
    Some(Status::Reading(p[9] as i32, charging, p[8] == 0 && charging))
}

fn query(c: &HidColl, fields: &[u16]) -> Option<(Status, Option<DpiState>)> {
    let _guard = IO_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let d = HidDev::open_feature_only(c)?;
    let len = c.feat_len() as usize;
    if (c.vid, c.pid) == A5_ULTRA {
        let parse = if product(c) == AX5_NAME { decode_ax5 } else { decode_a5_ultra };
        return query_report(&d, 0x11, len, parse).map(|s| (s, None));
    }
    // The first A5 Ultra shares 3837:100C with the V2 but answers as on 0BDA:4762 (#1135).
    let first_gen = (c.vid, c.pid) == (VID_REALTEK, 0x100C) && product(c) == A5_ULTRA_NAMES[0];
    let status = REPORTS.iter().find_map(|&report| {
        query_report(&d, report, len, |r| decode_fields(r, fields).or_else(|| decode_a5_ultra(r).filter(|_| first_gen)))
    })?;
    let dpi = match status {
        Status::Reading(_, _, cable) if supports_dpi(c.vid, c.pid) && crate::drivers::razer::dpi_shown() => {
            read_config(&d, len).and_then(|body| parse_dpi(&body, cable))
        }
        _ => None,
    };
    Some((status, dpi))
}

fn query_report(d: &HidDev, report: u8, len: usize, parse: impl Fn(&[u8]) -> Option<Status>) -> Option<Status> {
    let req = request(report, len);
    let mut best = None;
    for attempt in 0..ATTEMPTS {
        if attempt > 0 {
            sleep_ms(100);
        }
        pace();
        if !d.set_feature(&req) {
            break;
        }
        sleep_ms(120);
        pace();
        match d.get_feature(report).and_then(|r| parse(&r)) {
            Some(s @ Status::Reading(..)) => return Some(s),
            Some(Status::Asleep) => best = Some(Status::Asleep),
            None => {}
        }
    }
    best
}

static NEXT_TRY: Mutex<Option<HashMap<(u16, u16), Instant>>> = Mutex::new(None);

/// The product string as the shared id's names are written here.
fn product(c: &HidColl) -> String {
    hid::product_string(c).trim().to_lowercase()
}

fn known_on_shared_id(product: &str) -> bool {
    A5_ULTRA_NAMES.contains(&product) || product == AX5_NAME
}

pub fn poll(ctx: &mut PollContext) {
    let mut products: Vec<(u16, u16)> = ctx.products(VID);
    products.extend(REALTEK_PIDS.iter().map(|&p| (VID_REALTEK, p)).filter(|&(v, p)| !ctx.is_claimed(v, p)));
    products.extend((!ctx.is_claimed(A5_ULTRA.0, A5_ULTRA.1)).then_some(A5_ULTRA));
    products.extend(A5_V2_ULTRA.into_iter().filter(|&(v, p)| !ctx.is_claimed(v, p)));
    for (vid, pid) in products {
        let fields: &[u16] = if vid == VID_REALTEK || A5_V2_ULTRA.contains(&(vid, pid)) { &REALTEK_FIELDS } else { &MCHOSE_FIELDS };
        let colls = ctx.find(vid, pid, |c| c.page() == 0xFF01 && c.usage() == 0x0001 && c.feat_len() >= 65);
        if colls.is_empty() || (vid, pid) == A5_ULTRA && !known_on_shared_id(&product(&colls[0])) {
            continue;
        }
        let due = {
            let mut g = NEXT_TRY.lock().unwrap_or_else(|e| e.into_inner());
            g.get_or_insert_with(HashMap::new).get(&(vid, pid)).is_none_or(|t| Instant::now() >= *t)
        };
        if !due {
            continue; // asleep: the app keeps showing the last level
        }
        let Some((c, (status, dpi))) = colls.iter().find_map(|c| query(c, fields).map(|r| (c, r))) else { continue };
        {
            let mut g = NEXT_TRY.lock().unwrap_or_else(|e| e.into_inner());
            let m = g.get_or_insert_with(HashMap::new);
            if status == Status::Asleep {
                m.insert((vid, pid), Instant::now() + ASLEEP_QUERY_EVERY);
            } else {
                m.remove(&(vid, pid));
            }
        }
        let Status::Reading(level, charging, cable) = status else { continue };
        let name = hid::product_string(c);
        let name = name.trim();
        let s = DeviceStatus {
            key: if vid == VID { format!("mchose:{}", hex4(pid)) } else { format!("mchose:{}:{}", hex4(vid), hex4(pid)) },
            name: if name.is_empty() { "MCHOSE mouse".into() } else { name.to_string() },
            kind: DeviceKind::Mouse,
            via: if cable { "USB cable" } else { "2.4 GHz receiver" }.into(),
            percent: level,
            charging,
            hw: Some((vid, pid)),
            grace_sec: 1800,
            dpi,
            ..Default::default()
        };
        ctx.add(s, vid, pid);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reply(payload: &[u8]) -> Vec<u8> {
        let mut r = vec![REPORTS[0], 0xF9];
        r.extend(payload.iter().map(|b| b ^ 0xFF));
        r.resize(65, 0xFF);
        r
    }

    #[test]
    fn request_frame() {
        let r = request(0x12, 65);
        assert_eq!(r.len(), 65);
        assert_eq!(&r[..3], &[0x12, 0xF9, 0xFF]);
        assert!(r[2..].iter().all(|&b| b == 0xFF));
    }

    #[test]
    fn readings() {
        // vid 5253, model, firmware, flags 09 (receiver), level 72, not charging.
        let rx = [0x53, 0x52, 0x20, 0x10, 0x01, 0x02, 0x03, 0x04, 0x09, 72, 0];
        assert_eq!(decode(&reply(&rx)), Some(Status::Reading(72, false, false)));
        // On the cable: flags 00, charging.
        let cable = [0x53, 0x52, 0x20, 0x10, 0x01, 0x02, 0x03, 0x04, 0x00, 95, 1];
        assert_eq!(decode(&reply(&cable)), Some(Status::Reading(95, true, true)));
    }

    #[test]
    fn short_report() {
        assert_eq!(&request(0x11, 65)[..3], &[0x11, 0xF9, 0xFF]);
        let mut r = reply(&[0x53, 0x52, 0x11, 0x00, 0x01, 0x02, 0x03, 0x04, 0x09, 64, 0]);
        r[0] = 0x11;
        assert_eq!(decode(&r), Some(Status::Reading(64, false, false)));
    }

    #[test]
    fn asleep_and_invalid() {
        assert_eq!(decode(&reply(&[0; 11])), Some(Status::Asleep));
        // Wrong vid field, level out of range, the request read back, another report.
        assert_eq!(decode(&reply(&[0x34, 0x12, 0, 0, 0, 0, 0, 0, 0x09, 50, 0])), None);
        assert_eq!(decode(&reply(&[0x53, 0x52, 0, 0, 0, 0, 0, 0, 0x09, 150, 0])), None);
        assert_eq!(decode(&[0x13, 0xF9, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF]), None);
        assert_eq!(decode(&[0x12, 0xF9]), None);
    }

    #[test]
    fn realtek_receivers() {
        // 3837 receivers: vid field 3837 (K7 Ultra 1001) or 41E4 (A5 V2 Ultra 100C).
        let k7 = [0x37, 0x38, 0x01, 0x10, 0, 0, 0, 0, 0x09, 58, 0];
        assert_eq!(decode_fields(&reply(&k7), &REALTEK_FIELDS), Some(Status::Reading(58, false, false)));
        let a5 = [0xE4, 0x41, 0x0C, 0x10, 0, 0, 0, 0, 0x00, 80, 1];
        assert_eq!(decode_fields(&reply(&a5), &REALTEK_FIELDS), Some(Status::Reading(80, true, true)));
        assert_eq!(decode_fields(&reply(&[0; 11]), &REALTEK_FIELDS), Some(Status::Asleep));
        // A 5253 payload is not taken from a 3837 receiver; a 5253 receiver may name 3837.
        assert_eq!(decode_fields(&reply(&[0x53, 0x52, 0, 0, 0, 0, 0, 0, 0x09, 50, 0]), &REALTEK_FIELDS), None);
        assert_eq!(decode(&reply(&k7)), Some(Status::Reading(58, false, false)));
    }

    #[test]
    fn a5_ultra() {
        let short = |payload: &[u8]| {
            let mut r = reply(payload);
            r[0] = 0x11;
            r
        };
        let good = [0x01, 0x00, 0x62, 0x47, 0, 0, 0, 0, 0x09, 44, 0];
        assert_eq!(decode_a5_ultra(&short(&good)), Some(Status::Reading(44, false, false)));
        assert_eq!(decode_a5_ultra(&reply(&good)), None); // the long report is not its own
        // #1135: the first A5 Ultra on 3837:100C.
        let first_gen = [0x11, 0xF9, 0x25, 0xF4, 0x9D, 0xB8, 0xFF, 0xFD, 0xF5, 0xFC, 0xF6, 0xAA, 0xFF, 0xA6, 0xFF];
        assert_eq!(decode_a5_ultra(&first_gen), Some(Status::Reading(85, false, false)));
        assert_eq!(decode_fields(&first_gen, &REALTEK_FIELDS), None);
        assert_eq!(decode_a5_ultra(&short(&[0x01, 0x00, 0x00, 0x10, 0, 0, 0, 0, 0x09, 44, 0])), None); // another pid
        assert_eq!(decode_a5_ultra(&short(&[0x01, 0x00, 0x62, 0x47, 0, 0, 0, 0, 0x09, 0, 0])), Some(Status::Asleep));
        // The AX5 Pro Max: same frame, id fields not checked.
        assert_eq!(decode_ax5(&short(&[0x01, 0x00, 0x00, 0x10, 0, 0, 0, 0, 0x09, 44, 1])), Some(Status::Reading(44, true, false)));
        assert_eq!(decode_ax5(&short(&[0; 11])), Some(Status::Asleep));
        assert_eq!(decode_ax5(&short(&[0, 0, 0, 0, 0, 0, 0, 0, 0x09, 101, 0])), None);
        assert_eq!(decode_ax5(&reply(&good)), None);
        assert!(known_on_shared_id("ax5 promax") && known_on_shared_id("a5 ultra") && known_on_shared_id("g3 mouse 8k") && !known_on_shared_id("other"));
    }

    #[test]
    fn dpi_config_decode_edit_and_match() {
        // Real MCHOSE A7 Pro (5253:1021, FW 5.4.7.4) 0x12 0x67 payload:
        // 6 stages [400, 800, 1600, 3200, 6400, 26000], active stage 2 (1600 DPI).
        let mut body = [0u8; CONFIG_LEN];
        body[1] = 0x22;
        body[2] = 0x22;
        body[3] = 0x02;
        let stages = [400u16, 800, 1600, 3200, 6400, 26000];
        for (i, v) in stages.iter().enumerate() {
            body[4 + i * 2..6 + i * 2].copy_from_slice(&v.to_le_bytes());
            body[51 + i * 2..53 + i * 2].copy_from_slice(&v.to_le_bytes());
        }
        body[16] = 6;
        body[17] = 0x9E;

        let raw = config_request(CMD_CONFIG_READ, Some(&body), 65);
        assert_eq!(decode_config(&raw), Some(body));
        assert_eq!(decode_config(&config_request(CMD_CONFIG_READ, None, 65)), None);

        let dpi = parse_dpi(&body, false).unwrap();
        assert_eq!(dpi.active, 2);
        assert_eq!(dpi.stages, vec![(0, 400), (1, 800), (2, 1600), (3, 3200), (4, 6400), (5, 26000)]);

        let mut edited = body;
        assert!(set_config_stage(&mut edited, 1));
        assert_eq!(edited[1], 0x21);
        assert_eq!(edited[2], 0x21);
        assert!(set_config_dpi(&mut edited, 2, 1650));
        assert_eq!(u16::from_le_bytes([edited[8], edited[9]]), 1650);
        assert_eq!(u16::from_le_bytes([edited[55], edited[56]]), 1650);
        assert!(!set_config_stage(&mut edited, 6));
        assert!(!set_config_dpi(&mut edited, 6, 1600));

        // Firmware-owned bytes (offset 3 and sensor bit 0) are tolerated on read-back confirmation.
        let mut readback = edited;
        readback[3] = 0x00;
        readback[17] |= 0x01;
        assert!(config_matches(&edited, &readback));
        readback[8] ^= 1;
        assert!(!config_matches(&edited, &readback));

        assert_eq!(snap_dpi(49), None);
        assert_eq!(snap_dpi(50), Some(50));
        assert_eq!(snap_dpi(1624), Some(1600));
        assert_eq!(snap_dpi(1625), Some(1650));
        assert_eq!(snap_dpi(26000), Some(26000));
        assert_eq!(snap_dpi(42000), Some(42000));
        assert_eq!(snap_dpi(42001), None);

        assert!(supports_dpi(0x5253, 0x1021));
        assert!(supports_dpi(0x3837, 0x100C));
        assert!(supports_dpi(0x41E4, 0x1102));
        assert!(!supports_dpi(0x0BDA, 0x4762));
        assert!(!supports_dpi(0x1532, 0x007B));
    }
}
