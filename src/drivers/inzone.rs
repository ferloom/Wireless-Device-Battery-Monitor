//! Sony INZONE headsets on their 2.4 GHz dongles: H5 (054C:0EBF) and H9 II (054C:0FA8) on their
//! vendor HID collection, the first H9 / H7 (054C:0E53) on the dongle's USB serial port, and the
//! Buds (054C:0EC2).
//!
//! Protocol as documented by HeadsetControl (GPL-3.0, github.com/Sapd/HeadsetControl,
//! lib/devices/protocols/sony_inzone_protocol.hpp and sony_inzone_h5.hpp); implemented here from
//! those facts. The reporter of issue #328 read the battery this way on their own H5, where the
//! channel is the vendor collection FF04:0001 (HeadsetControl names FF04:0002), so both are asked.
//! Report 02, 64 bytes, a Sony vendor HCI command:
//!
//!   request  02 0C 01 00 FC 08 96 C3 41 04 01 TT TT CS        battery GET to the receiver
//!            TT = transaction id (LE), CS = sum of bytes 6..12
//!   reply    02 LL 04 FF .. 00 96 C3 1x 04 10|A0 TT TT CH PP .. CS
//!            CH = charger (non-zero: charging), PP = percent (FF: headset offline)
//!            CS = sum of bytes 5..LL (at byte LL + 1)
//!
//! The H9 / H7 dongle takes the same packets bare on its USB serial port at 460800 (#596, #799;
//! from the original C++ BatteryHub, GPL-3.0, src/drivers/sony_inzone.cpp, after INZONE Hub
//! 1.0.20). Beside the battery an H9 answers its settings there; the event ids, parameters and
//! ranges follow penguinwokrs/openinzone (docs/PROTOCOL.md, read off INZONE Hub and tried on an
//! INZONE H9):
//!
//!   0x21 headphone volume   [mute, value, percent]               value 0-30
//!   0x22 game/chat balance  [value]                              0-100
//!   0x23 sidetone           [value, percent]                     value 0-10
//!   0x24 microphone mute    [mute, value, percent]               mute 0 or 1 (the boom switch)
//!   0x41 ambient setting    [mode, level, percent, voice focus]
//!                           mode 0 off, 1 noise cancelling, 2 ambient sound; level 1-20
//!   0x81 auto power off     [minutes]                            0 (never), 5, 15, 30, 60, 180
//!
//! A change is a SET carrying the whole parameter; the dongle answers it with a NTFY, and the
//! headset applies it asynchronously, so a change is read back until it shows. Requests are made
//! one at a time on `settings`' worker; the exclusive port is shared with the battery poll through
//! `with_serial`.
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU16, Ordering};

use crate::device::{DeviceKind, DeviceStatus, PollContext};
use crate::drivers::atk_serial::{Serial, com_ports};
use crate::drivers::sony_mdr::Version;
use crate::drivers::sony_mdr::noise::{Caps, Mode, Reading};
use crate::hid::{HidColl, HidDev};
use crate::util::Deadline;

pub mod settings;

const VID: u16 = 0x054C;
const H5_PID: u16 = 0x0EBF;
const H9_II_PID: u16 = 0x0FA8;
const REPORT: u8 = 0x02;
const LEN: usize = 64;
const EID_BATTERY: u8 = 0x04;
const GET: u8 = 0x01;
const SET: u8 = 0x02;
const RET: u8 = 0x10;
const NTFY: u8 = 0x20;
const NTFY_ACTIVE: u8 = 0xA0;
const TO_RECEIVER: u8 = 0x41;
const REPLY_MS: u64 = 1500;

/// The device key of the first-generation H9 / H7 dongle: the sound page and the noise channel
/// are its.
pub const KEY: &str = "sony:inzone-0e53";
/// The settings of the H9 / H7 dongle; their parameters are in the module comment.
pub const EID_VOLUME: u8 = 0x21;
pub const EID_BALANCE: u8 = 0x22;
pub const EID_SIDETONE: u8 = 0x23;
/// The microphone: the mute flag of the boom (flipped up: muted). The dongle pushes a change
/// (type 0xA0, tid 1) when the boom is flipped.
pub const EID_MIC: u8 = 0x24;
pub const EID_AMBIENT: u8 = 0x41;
pub const EID_AUTO_OFF: u8 = 0x81;
/// The noise control's type: the HCI event the ambient setting is read and set with (`0x41`).
/// The sound page carries the dongle's headset as a V2 `Caps` of this kind (`caps()`), so the
/// noise control that serves Sony's Bluetooth pairs serves this one too; the packets live here.
/// The V2 is only what a `Caps` can carry: `Caps::encode` reads "V2,65,1", the prefix the
/// dashboard knows a Sony headset with noise control by.
pub const KIND: u8 = EID_AMBIENT;

static TID: AtomicU16 = AtomicU16::new(2);

/// The next transaction id; 0 and 1 are skipped (the dongle's own pushes carry 1).
fn next_tid() -> u16 {
    let t = TID.fetch_add(1, Ordering::Relaxed);
    if t <= 1 {
        TID.store(3, Ordering::Relaxed);
        2
    } else {
        t
    }
}

pub fn request(tid: u16) -> [u8; LEN] {
    let mut b = [0u8; LEN];
    b[..11].copy_from_slice(&[REPORT, 12, 0x01, 0x00, 0xFC, 8, 0x96, 0xC3, TO_RECEIVER, EID_BATTERY, GET]);
    b[11] = tid as u8;
    b[12] = (tid >> 8) as u8;
    b[13] = b[6..=12].iter().fold(0u8, |a, &x| a.wrapping_add(x));
    b
}

/// (percent, charging) from the battery reply to `tid`; Some(None) when the headset is offline.
pub fn parse(b: &[u8], tid: u16) -> Option<Option<(i32, bool)>> {
    if b.len() < 16 || b[0] != REPORT || b[2] != 0x04 || b[3] != 0xFF || b[5] != 0 || b[6..8] != [0x96, 0xC3] || b[8] >> 4 != 1 {
        return None;
    }
    let n = b[1] as usize;
    if !(12..=LEN - 2).contains(&n) || n + 1 >= b.len() {
        return None;
    }
    if b[5..=n].iter().fold(0u8, |a, &x| a.wrapping_add(x)) != b[n + 1] {
        return None;
    }
    if b[9] != EID_BATTERY || (b[10] != RET && b[10] != NTFY_ACTIVE) || u16::from_le_bytes([b[11], b[12]]) != tid || n < 14 {
        return None;
    }
    let (charger, percent) = (b[13], b[14]);
    match percent {
        0xFF => Some(None),
        p if p <= 100 => Some(Some((p as i32, charger != 0))),
        _ => None,
    }
}

fn read(c: &HidColl) -> Option<Option<(i32, bool)>> {
    let d = HidDev::open(c)?;
    d.flush();
    let tid = next_tid();
    if !d.write(&request(tid)) {
        return None;
    }
    let end = Deadline::in_ms(REPLY_MS);
    while !end.passed() {
        if let Some(v) = d.read(end.left_ms()).and_then(|r| parse(&r, tid)) {
            return Some(v);
        }
    }
    None
}

/// The first-generation H9 / H7 dongle: the same packets, bare, on its USB serial port at 460800
/// (#596, #799). INZONE Hub keeps the port while it runs. From the original C++ BatteryHub
/// (GPL-3.0, src/drivers/sony_inzone.cpp, after INZONE Hub 1.0.20); not tried on hardware here.
const SERIAL_PID: u16 = 0x0E53;
const SERIAL_BAUD: u32 = 460_800;
/// INZONE Buds: three `status, percent` pairs (left, right, case); FF = that bud is in the case.
const BUDS_PID: u16 = 0x0EC2;

/// The battery answer to `tid` in a serial byte stream: Some(None) = headset off.
pub fn find_serial(buf: &[u8], tid: u16) -> Option<Option<(i32, bool)>> {
    for at in 0..buf.len() {
        if buf[at..].first() != Some(&0x04) {
            continue;
        }
        let Some(&len) = buf.get(at + 2) else { break };
        let Some(f) = buf.get(at..at + 3 + len as usize) else { continue };
        let n = f.len();
        if n < 14 || f[1] != 0xFF || f[3] != 0 || f[4..6] != [0x96, 0xC3] || f[6] >> 4 != 1 {
            continue;
        }
        if f[3..n - 1].iter().fold(0u8, |a, &x| a.wrapping_add(x)) != f[n - 1] {
            continue;
        }
        if f[7] != EID_BATTERY || (f[8] != RET && f[8] != NTFY_ACTIVE) || u16::from_le_bytes([f[9], f[10]]) != tid {
            continue;
        }
        return match f[12] {
            0xFF => Some(None),
            p if p <= 100 => Some(Some((i32::from(p), f[11] != 0))),
            _ => None,
        };
    }
    None
}

/// One command packet as the serial dongle takes it (no report framing): the HCI command and its
/// checksum. `kind` GET (0x01) carries an empty parameter, SET (0x02) the value.
pub fn command(eid: u8, kind: u8, tid: u16, param: &[u8]) -> Vec<u8> {
    let mut p = vec![0x01, 0x00, 0xFC, 8 + param.len() as u8, 0x96, 0xC3, TO_RECEIVER, eid, kind];
    p.extend_from_slice(&tid.to_le_bytes());
    p.extend_from_slice(param);
    let sum = p[4..].iter().fold(0u8, |a, &x| a.wrapping_add(x));
    p.push(sum);
    p
}

/// (event id, type, parameter) of the answer to `tid` in a serial byte stream: the reply to a
/// query (RET), the notification a change comes back as (NTFY).
pub fn find_event(buf: &[u8], tid: u16) -> Option<(u8, u8, &[u8])> {
    for at in 0..buf.len() {
        if buf[at..].first() != Some(&0x04) {
            continue;
        }
        let Some(&len) = buf.get(at + 2) else { break };
        let Some(f) = buf.get(at..at + 3 + len as usize) else { continue };
        let n = f.len();
        if n < 12 || f[1] != 0xFF || f[3] != 0 || f[4..6] != [0x96, 0xC3] || f[6] >> 4 != 1 {
            continue;
        }
        if f[3..n - 1].iter().fold(0u8, |a, &x| a.wrapping_add(x)) != f[n - 1] {
            continue;
        }
        if f[8] != RET && f[8] != NTFY {
            continue;
        }
        if u16::from_le_bytes([f[9], f[10]]) != tid {
            continue;
        }
        return Some((f[7], f[8], &f[11..n - 1]));
    }
    None
}

/// One exchange on the dongle's serial port at a time: the battery poll and the settings share it.
static PORT: Mutex<()> = Mutex::new(());

/// Opens the dongle's serial port, in turn, and runs `f` on it. None: no port could be opened,
/// or `f` said none.
pub(crate) fn with_serial<T>(f: impl Fn(&Serial) -> Option<T>) -> Option<T> {
    let _guard = PORT.lock().unwrap_or_else(|e| e.into_inner());
    for p in com_ports(VID, SERIAL_PID) {
        if let Some(s) = Serial::open_at(&p, SERIAL_BAUD)
            && let Some(out) = f(&s)
        {
            return Some(out);
        }
    }
    None
}

/// Sends one command on an open dongle port and waits for the answer carrying its id.
pub(crate) fn ask(s: &Serial, eid: u8, kind: u8, param: &[u8]) -> Option<(u8, Vec<u8>)> {
    let tid = next_tid();
    if !s.write_all(&command(eid, kind, tid, param)) {
        return None;
    }
    let mut buf = Vec::new();
    let end = Deadline::in_ms(REPLY_MS);
    while !end.passed() && buf.len() < 4096 {
        buf.extend(s.read_some()?);
        if let Some((got, ty, p)) = find_event(&buf, tid)
            && got == eid
        {
            return Some((ty, p.to_vec()));
        }
    }
    None
}

/// The battery answer on an open port: Some(None) = headset off.
fn read_battery(s: &Serial) -> Option<Option<(i32, bool)>> {
    let tid = next_tid();
    if !s.write_all(&command(EID_BATTERY, GET, tid, &[])) {
        return None;
    }
    let mut buf = Vec::new();
    let end = Deadline::in_ms(REPLY_MS);
    while !end.passed() && buf.len() < 4096 {
        buf.extend(s.read_some()?);
        if let Some(v) = find_serial(&buf, tid) {
            return Some(v);
        }
    }
    None
}

/// (value, mute) of a volume answer `[mute, value, percent]`; value 0-30.
pub fn parse_volume(p: &[u8]) -> Option<(u8, bool)> {
    let (&mute, &value) = (p.first()?, p.get(1)?);
    (mute <= 1 && value <= 30).then_some((value, mute == 1))
}

/// The parameter of a volume change: the mute flag as it is, the level asked for.
pub fn volume_param(value: u8, mute: bool) -> [u8; 3] {
    [u8::from(mute), value, 0xFF]
}

/// The game/chat balance of an answer: 0 (all game) to 100 (all chat).
pub fn parse_balance(p: &[u8]) -> Option<u8> {
    let &value = p.first()?;
    (value <= 100).then_some(value)
}

/// The sidetone of an answer `[value, percent]`: 0-10.
pub fn parse_sidetone(p: &[u8]) -> Option<u8> {
    let &value = p.first()?;
    (value <= 10).then_some(value)
}

/// Whether the microphone reads muted from an answer `[mute, value, percent]`: the boom mic's
/// switch. On the H9 only the mute flag is reported; the other two bytes are 0xFF.
pub fn parse_mic(p: &[u8]) -> Option<bool> {
    let &mute = p.first()?;
    (mute <= 1).then_some(mute == 1)
}

/// The minutes auto power off offers: never, and 5 to 180 minutes.
pub const AUTO_OFF: [u8; 6] = [0, 5, 15, 30, 60, 180];

/// The auto power off of an answer `[minutes]`: one of `AUTO_OFF`.
pub fn parse_auto_off(p: &[u8]) -> Option<u8> {
    let &minutes = p.first()?;
    AUTO_OFF.contains(&minutes).then_some(minutes)
}

/// The ambient setting `[mode, level, percent, voice focus]` as the noise control's reading:
/// mode 0 off, 1 noise cancelling, 2 ambient sound; level 1-20; voice focus 0 or 1.
pub fn parse_ambient(p: &[u8]) -> Option<Reading> {
    if p.len() < 4 {
        return None;
    }
    let (mode, level, voice) = (p[0], p[1], p[3]);
    if voice > 1 || level > 20 {
        return None;
    }
    let mode = match mode {
        0 => Mode::Off,
        1 => Mode::Cancel,
        2 if level >= 1 => Mode::Ambient { level, voice: voice == 1 },
        _ => return None,
    };
    let ambient = (level > 0 || matches!(mode, Mode::Ambient { .. })).then_some((level, voice == 1));
    Some(Reading { mode, ambient, confirmed: true })
}

/// The four bytes that set the ambient setting: its mode (0 off, 1 noise cancelling, 2 ambient
/// sound), the ambient sound level 1-20 and whether voice focus is on.
pub fn ambient_param(mode: Mode, level: u8, voice: bool) -> [u8; 4] {
    let kind = match mode {
        Mode::Off => 0,
        Mode::Cancel => 1,
        Mode::Ambient { .. } => 2,
    };
    [kind, level.clamp(1, 20), 0xFF, u8::from(voice)]
}

/// Whether the headset answered the ambient setting: what tells an H9 (noise control) from an
/// H7 on the same dongle.
static AMBIENT: AtomicBool = AtomicBool::new(false);
/// The ambient setting last read without being asked, to tell the listeners when it changes.
static LAST_AMBIENT: Mutex<Option<Reading>> = Mutex::new(None);

/// The headset answered the ambient setting: noise control is there. A different mode than the
/// last one heard without a request is told to the listeners (the card, dashboards).
pub(crate) fn learned_ambient(reading: Option<Reading>) {
    let Some(reading) = reading else { return };
    AMBIENT.store(true, Ordering::Relaxed);
    let mut last = LAST_AMBIENT.lock().unwrap_or_else(|e| e.into_inner());
    if *last != Some(reading) {
        *last = Some(reading);
        drop(last);
        crate::drivers::sony_mdr::owner::notify(KEY, &reading);
    }
}

/// The microphone's mute flag last read without being asked (the poll); a change is told to the
/// dashboards.
static LAST_MIC: Mutex<Option<bool>> = Mutex::new(None);

/// The microphone's mute flag as the poll read it: a different value than the last is told to the
/// dashboards (the sound page greys its sidetone out while the boom is muted).
pub(crate) fn learned_mic(muted: Option<bool>) {
    let Some(muted) = muted else { return };
    let mut last = LAST_MIC.lock().unwrap_or_else(|e| e.into_inner());
    if *last != Some(muted) {
        *last = Some(muted);
        drop(last);
        crate::dashboard::send_inzone_mic(KEY, muted);
    }
}

/// What the dongle's headset can do: noise cancelling, ambient sound, voice focus (see `KIND`).
pub fn caps() -> Caps {
    Caps { version: Version::V2, kind: KIND, write: true }
}

/// What the dongle's headset told about its noise control: the H9 answers type 0x41, an H7 does
/// not, so nothing is offered before that answer arrives.
pub fn noise_caps() -> Option<Caps> {
    AMBIENT.load(Ordering::Relaxed).then(caps)
}

/// The device key of the dongle: the sound page and the noise channel are its.
pub fn owns(key: &str) -> bool {
    key == KEY
}

/// The diagnostics text of the dongle, from memory only (this runs on the window thread; nothing
/// is asked here).
pub fn report() -> String {
    let mut out = format!(
        "BatteryHub {} | Sony INZONE (dongle)\nModel: INZONE H9 / H7 (054C:0E53, USB serial 460800)\n",
        crate::install::VERSION
    );
    match *LAST_AMBIENT.lock().unwrap_or_else(|e| e.into_inner()) {
        Some(r) => {
            use std::fmt::Write;
            let _ = writeln!(out, "Noise control type 0x41\nMode: {}", r.mode.name());
            if let Some((level, voice)) = r.ambient {
                let _ = writeln!(out, "Ambient level: {level} / 20, voice focus: {}", if voice { "on" } else { "off" });
            }
        }
        None => out.push_str("Noise control: no answer yet\n"),
    }
    match settings::last_state() {
        Some(s) => {
            use std::fmt::Write;
            let _ = writeln!(out, "Headphone volume: {} / 30{}", s.volume, if s.mute { " (muted)" } else { "" });
            let _ = writeln!(out, "Game/chat balance: {} / 100", s.balance);
            let _ = writeln!(out, "Sidetone: {} / 10", s.sidetone);
            let _ = writeln!(out, "Microphone: {}", if s.mic_muted { "muted" } else { "on" });
            let _ = writeln!(out, "Auto power off: {}", if s.auto_off == 0 { "never".to_string() } else { format!("{} min", s.auto_off) });
        }
        None => out.push_str("Settings: not read yet\n"),
    }
    out
}

fn poll_serial(ctx: &mut PollContext) {
    // The dongle's HID or audio side shows it is plugged in; only then are serial ports looked up.
    if ctx.is_claimed(VID, SERIAL_PID) || !ctx.products(VID).contains(&(VID, SERIAL_PID)) {
        return;
    }
    // In one opening of the port: the battery, and the ambient setting when the headset answers
    // it (that answer is what tells an H9 from an H7, see `noise_caps`).
    let Some((found, ambient, mic)) = with_serial(|s| {
        let found = read_battery(s)?;
        let ambient = ask(s, EID_AMBIENT, GET, &[]).and_then(|(_, p)| parse_ambient(&p));
        let mic = ask(s, EID_MIC, GET, &[]).and_then(|(_, p)| parse_mic(&p));
        Some((found, ambient, mic))
    }) else { return };
    learned_ambient(ambient);
    learned_mic(mic);
    let base = DeviceStatus {
        key: KEY.into(),
        name: "Sony INZONE H9 / H7".into(),
        kind: DeviceKind::Headset,
        via: "2.4 GHz receiver".into(),
        hw: Some((VID, SERIAL_PID)),
        grace_sec: 3600,
        noise: noise_caps(),
        ..Default::default()
    };
    let s = match found {
        Some((percent, charging)) => DeviceStatus { percent, charging, ..base },
        None => DeviceStatus { connected: false, ..base },
    };
    ctx.add(s, VID, SERIAL_PID);
}

/// `(left, right, case)` from the Buds' reply to `tid` (report id included).
pub fn parse_buds(b: &[u8], tid: u16) -> Option<[Option<i32>; 3]> {
    if b.len() < 3 || b[0] != REPORT {
        return None;
    }
    let n = b[1] as usize;
    if !(18..=b.len().saturating_sub(2)).contains(&n) || b[2] != 0x04 || b[3] != 0xFF || b[6..8] != [0x96, 0xC3] || b[8] >> 4 != 1 {
        return None;
    }
    if b[5..=n].iter().fold(0u8, |a, &x| a.wrapping_add(x)) != b[n + 1] {
        return None;
    }
    if b[9] != EID_BATTERY || (b[10] != RET && b[10] != NTFY_ACTIVE) || u16::from_le_bytes([b[11], b[12]]) != tid {
        return None;
    }
    Some([14, 16, 18].map(|i| (b[i] <= 100).then_some(i32::from(b[i]))))
}

fn poll_buds(ctx: &mut PollContext) {
    if ctx.is_claimed(VID, BUDS_PID) {
        return;
    }
    let colls = ctx.find(VID, BUDS_PID, |c| c.page() == 0xFF04 && c.in_len() as usize == LEN && c.out_len() as usize == LEN);
    if colls.is_empty() {
        return;
    }
    let found = colls.iter().find_map(|c| {
        let d = HidDev::open(c)?;
        let tid = next_tid();
        d.ask(&request(tid), REPLY_MS, |r| parse_buds(r, tid))
    });
    let base = DeviceStatus {
        key: "sony:inzone-buds".into(),
        name: "Sony INZONE Buds".into(),
        kind: DeviceKind::Earbuds,
        via: "2.4 GHz receiver".into(),
        hw: Some((VID, BUDS_PID)),
        grace_sec: 600,
        ..Default::default()
    };
    // No answer with both buds in the case.
    let s = match found {
        Some([left, right, case]) => match [left, right].into_iter().flatten().min() {
            Some(percent) => {
                let part = |label: &str, v: Option<i32>| v.map(|v| format!("{label} {v}%"));
                let detail = [part("L", left), part("R", right), part("case", case)].into_iter().flatten().collect::<Vec<_>>().join(", ");
                DeviceStatus { percent, detail, ..base }
            }
            None => DeviceStatus { connected: false, ..base },
        },
        None => DeviceStatus { connected: false, ..base },
    };
    ctx.add(s, VID, BUDS_PID);
}

pub fn poll(ctx: &mut PollContext) {
    poll_serial(ctx);
    poll_buds(ctx);
    poll_model(ctx, H5_PID, "sony:inzone-h5", "Sony INZONE H5");
    poll_model(ctx, H9_II_PID, "sony:inzone-h9-ii", "Sony INZONE H9 II");
}

fn poll_model(ctx: &mut PollContext, pid: u16, key: &str, name: &str) {
    if ctx.is_claimed(VID, pid) {
        return;
    }
    let colls = ctx.find(VID, pid, |c| c.page() == 0xFF04 && c.in_len() as usize == LEN && c.out_len() as usize == LEN);
    if colls.is_empty() {
        return;
    }
    let base = DeviceStatus {
        key: key.into(),
        name: name.into(),
        kind: DeviceKind::Headset,
        via: "2.4 GHz receiver".into(),
        hw: Some((VID, pid)),
        ..Default::default()
    };
    let s = match colls.iter().find_map(read) {
        Some(Some((level, charging))) => DeviceStatus { percent: level, charging, ..base },
        _ => DeviceStatus { connected: false, ..base },
    };
    ctx.add(s, VID, pid);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reply(tid: u16, charger: u8, percent: u8) -> Vec<u8> {
        let mut b = vec![0u8; LEN];
        let n = 14;
        b[..11].copy_from_slice(&[REPORT, n as u8, 0x04, 0xFF, 10, 0x00, 0x96, 0xC3, 0x14, EID_BATTERY, RET]);
        b[11] = tid as u8;
        b[12] = (tid >> 8) as u8;
        b[13] = charger;
        b[14] = percent;
        b[n + 1] = b[5..=n].iter().fold(0u8, |a, &x| a.wrapping_add(x));
        b
    }

    #[test]
    fn serial_stream() {
        let hid = reply(7, 0, 64);
        // The bare packet: 04 FF len 00 96 C3 .. as it appears on the port.
        let mut f = vec![0x04, 0xFF, 11, 0x00, 0x96, 0xC3, 0x14, hid[9], hid[10], 7, 0, 0, 64];
        f.push(f[3..].iter().fold(0u8, |a, &x| a.wrapping_add(x)));
        let mut stream = vec![0x01, 0x00];
        stream.extend_from_slice(&f);
        assert_eq!(find_serial(&stream, 7), Some(Some((64, false))));
        assert_eq!(find_serial(&stream, 8), None);
        assert_eq!(find_serial(&stream[..8], 7), None);
    }

    #[test]
    fn h9_ii_power_status() {
        // Power-status reply captured from a connected H9 II on FF04:0001.
        let reply = [0x02, 0x0E, 0x04, 0xFF, 0x0B, 0x00, 0x96, 0xC3, 0x14, 0x04, 0x10, 0x2A, 0x00, 0x00, 0x24, 0xCF];
        assert_eq!(parse(&reply, 42), Some(Some((36, false))));
    }

    #[test]
    fn frames() {
        let r = request(0x0102);
        assert_eq!(r[..14], [0x02, 0x0C, 0x01, 0x00, 0xFC, 0x08, 0x96, 0xC3, 0x41, 0x04, 0x01, 0x02, 0x01, 0xA2]);
        assert_eq!(parse(&reply(7, 0, 100), 7), Some(Some((100, false))));
        assert_eq!(parse(&reply(7, 1, 55), 7), Some(Some((55, true))));
        assert_eq!(parse(&reply(7, 0, 0xFF), 7), Some(None));
        // Another transaction, a broken checksum, our own request read back.
        assert_eq!(parse(&reply(7, 0, 50), 8), None);
        let mut bad = reply(7, 0, 50);
        bad[15] ^= 1;
        assert_eq!(parse(&bad, 7), None);
        assert_eq!(parse(&request(7), 7), None);
    }

    #[test]
    fn serial_commands_are_the_hid_packets_without_their_header() {
        // The bare battery GET is the HID report from its third byte on.
        assert_eq!(command(EID_BATTERY, GET, 0x0102, &[]), request(0x0102)[2..14]);
        // A GET of the ambient setting: 12 bytes, checksum over bytes 4..10.
        let get = command(EID_AMBIENT, GET, 0x0102, &[]);
        assert_eq!(get[..11], [0x01, 0x00, 0xFC, 0x08, 0x96, 0xC3, 0x41, 0x41, 0x01, 0x02, 0x01]);
        assert_eq!(get[11], get[4..11].iter().fold(0u8, |a, &x| a.wrapping_add(x)));
        // A SET of noise cancelling: the length covers the four parameter bytes.
        let set = command(EID_AMBIENT, SET, 0x0102, &ambient_param(Mode::Cancel, 20, false));
        assert_eq!(set.len(), 16);
        assert_eq!(set[..11], [0x01, 0x00, 0xFC, 0x0C, 0x96, 0xC3, 0x41, 0x41, 0x02, 0x02, 0x01]);
        assert_eq!(set[11..15], [0x01, 20, 0xFF, 0x00]);
        assert_eq!(set[15], set[4..15].iter().fold(0u8, |a, &x| a.wrapping_add(x)));
    }

    #[test]
    fn ambient_answers_and_changes() {
        // What an H9 answered for noise cancelling at level 20, read by openinzone.
        let r = parse_ambient(&[0x01, 0x14, 0xFF, 0x00]).unwrap();
        assert_eq!(r, Reading { mode: Mode::Cancel, ambient: Some((20, false)), confirmed: true });
        let r = parse_ambient(&[0x02, 0x07, 0xFF, 0x01]).unwrap();
        assert_eq!(r.mode, Mode::Ambient { level: 7, voice: true });
        let r = parse_ambient(&[0x00, 0x00, 0xFF, 0x00]).unwrap();
        assert_eq!((r.mode, r.ambient), (Mode::Off, None));
        assert_eq!(parse_ambient(&[0x03, 0x14, 0xFF, 0x00]), None);
        assert_eq!(parse_ambient(&[0x02, 0x00, 0xFF, 0x00]), None);
        assert_eq!(parse_ambient(&[0x01, 0x15, 0xFF, 0x00]), None);
        assert_eq!(parse_ambient(&[0x01, 0x14, 0xFF, 0x02]), None);
        assert_eq!(parse_ambient(&[0x01, 0x14, 0xFF]), None);
        // A change always carries all four bytes; the level never goes below 1.
        assert_eq!(ambient_param(Mode::Ambient { level: 0, voice: true }, 0, true), [0x02, 1, 0xFF, 0x01]);
        assert_eq!(ambient_param(Mode::Off, 14, false), [0x00, 14, 0xFF, 0x00]);
    }

    #[test]
    fn events_in_a_serial_stream() {
        // An ambient answer: 04 FF len 00 96 C3 14 41 10 TT TT mode level ff voice CS.
        let mut f = vec![0x04, 0xFF, 0x0D, 0x00, 0x96, 0xC3, 0x14, EID_AMBIENT, RET, 7, 0x00, 0x01, 0x14, 0xFF, 0x00];
        f.push(f[3..].iter().fold(0u8, |a, &x| a.wrapping_add(x)));
        let mut stream = vec![0x04, 0xFF, 0x02];
        stream.extend_from_slice(&f);
        assert_eq!(find_event(&stream, 7), Some((EID_AMBIENT, RET, &[0x01, 0x14, 0xFF, 0x00][..])));
        assert_eq!(find_event(&stream, 8), None);
        // A NTFY after a change is read the same.
        let mut n = f.clone();
        n[8] = NTFY;
        n.pop();
        n.push(n[3..].iter().fold(0u8, |a, &x| a.wrapping_add(x)));
        assert_eq!(find_event(&n, 7).map(|(e, t, _)| (e, t)), Some((EID_AMBIENT, NTFY)));
        // A wrong checksum is skipped.
        let mut bad = n.clone();
        *bad.last_mut().unwrap() ^= 1;
        assert_eq!(find_event(&bad, 7), None);
    }

    #[test]
    fn the_settings_ranges() {
        assert_eq!(parse_volume(&[0, 12, 0xFF]), Some((12, false)));
        assert_eq!(parse_volume(&[1, 30, 0xFF]), Some((30, true)));
        assert_eq!(parse_volume(&[2, 12, 0xFF]), None);
        assert_eq!(parse_volume(&[0, 31, 0xFF]), None);
        assert_eq!(parse_volume(&[0]), None);
        assert_eq!(volume_param(12, false), [0, 12, 0xFF]);
        assert_eq!(volume_param(30, true), [1, 30, 0xFF]);
        assert_eq!(parse_balance(&[0]), Some(0));
        assert_eq!(parse_balance(&[100]), Some(100));
        assert_eq!(parse_balance(&[101]), None);
        assert_eq!(parse_sidetone(&[10, 0xFF]), Some(10));
        assert_eq!(parse_sidetone(&[11, 0xFF]), None);
        assert_eq!(parse_auto_off(&[0]), Some(0));
        assert_eq!(parse_auto_off(&[15]), Some(15));
        assert_eq!(parse_auto_off(&[180]), Some(180));
        assert_eq!(parse_auto_off(&[7]), None);
        // The microphone's mute flag; the two bytes after it are the firmware's 0xFF.
        assert_eq!(parse_mic(&[0, 0xFF, 0xFF]), Some(false));
        assert_eq!(parse_mic(&[1, 0xFF, 0xFF]), Some(true));
        assert_eq!(parse_mic(&[2, 0xFF, 0xFF]), None);
        assert_eq!(parse_mic(&[]), None);
    }
}
