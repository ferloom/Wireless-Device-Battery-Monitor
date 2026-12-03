//! SONiX keyboards on their 2.4 GHz dongle: AULA F108 Pro and AJAZZ AK820 MAX (05AC:024F, Apple's
//! vendor id reused), AJAZZ AK980 V2 (0C45:FEFE), AJAZZ AK820 Pro (0C45:FDFD or 0C45:FEFE).
//!
//! Protocol as documented by sonix-keyboard-studio (github.com/donglover69/sonix-keyboard-studio,
//! README "2.4G dongles"), ak820-rs (github.com/deddroid/ak820-rs) and ak820-studio
//! (github.com/usharik/ak820-studio), as used by the original C++ BatteryHub (GPL-3.0,
//! src/drivers/sonix.cpp, tested on an AK820 MAX and an EPOMAKER EA75); implemented here from those
//! facts. The dongle's vendor collection on interface 3 (usage page FF60, usage 0061, 33-byte input
//! and output reports: report id 0 + 32 bytes):
//!
//!   request  20 01 00 ... SS      SS (byte 31) = sum of bytes 0..30
//!   reply    20 01 00 LL ...      LL = level in percent; 0 = keyboard off, out of range or not in 2.4G mode
//!
//! The reply is recognised by its echoed first three bytes. Read-only; no charging indication. Other
//! keyboards on 05AC:024F (no FF60 collection on interface 3) are not touched.
//!
//! When 20 01 gets no answer on 0C45:FEFE, the device-info read is asked there (HaloBattery, MIT,
//! docs/protocols.md "GANSS GS3075T"; BrimDeck, github.com/MoFeng2223/BrimDeck, SonixQuery.cs, from
//! AJAZZ's web driver):
//!
//!   request  AA 10 18 00 ...
//!   reply    55 10 18 00 00 ... [25] = level %, [26] = 1 full on the cable, 2 charging
//!
//! That is the first third of the vendors' 56-byte transfer. All of it is sent, as BatteryMonitor
//! does (github.com/JKWTCN/BatteryMonitor, MIT, AulaHidProvider.cpp, tested there on an F87 Pro V2):
//! `AA 10 18 18`, then `AA 10 08 30 00 00 01` (the last one flagged). It is also asked when 20 01
//! says 0, and once it has answered it is asked first. Both are for an F87 Pro V2 that BatteryHub
//! saw only now and then (Discord, 2026-11-29); not yet confirmed on that keyboard.
//!
//! Receivers that only know the device-info read (AJAZZ / EWEADN / Vega 108 receivers, the Epomaker
//! TH65's): 0C45:FEF9 / FEFA / FEFD / 8012, from BrimDeck's table (SonixQuery.cs, from the vendors'
//! web drivers). With 65-byte reports one request asks for all of it: `AA 10 38 00 00 00 01`. Not
//! tried on hardware here: listed only once they answer.
use std::collections::BTreeMap;
use std::sync::Mutex;

use crate::device::{DeviceKind, DeviceStatus, PollContext};
use crate::hid::{self, HidColl, HidDev};
use crate::util::{Deadline, hex4};

/// (vid, pid, interface); -1 = the FF60:0061 collection on any interface. The first three are the
/// documented dongles; the others are the list of the original C++ BatteryHub 1.1.1 (GPL-3.0,
/// src/drivers/sonix.cpp), most of them marked there as untested on hardware. 342D:E411 is not here:
/// gsky.rs reads it.
const DONGLES: [(u16, u16, i32); 40] = [
    (0x05AC, 0x024F, 3),
    (0x0C45, 0xFEFE, 3),
    (0x0C45, 0xFDFD, 3),
    (0x342D, 0xE479, -1), // EPOMAKER P75
    (0x342D, 0xE489, 2),  // EPOMAKER Galaxy100
    (0x342D, 0xE485, -1), // Royal Kludge R75
    (0x342D, 0xE4BC, -1), // Redragon Arlokks K742B
    (0x342D, 0xE4C2, -1), // M1 V5 VIA
    (0x342D, 0xE407, -1), // Lucky65V2
    (0x388D, 0x0003, -1), // Lofree Flow2
    (0x0DB0, 0x0CA0, -1), // MSI FORGE TKL W
    (0x36B0, 0x30BD, -1), // Essential75
    (0x342D, 0xE51A, -1), // NUT65
    (0x342D, 0xE487, -1), // RK 2.4G Dongle
    (0x342D, 0xE537, -1), // WEIKAV MAX102
    (0x19F5, 0x3245, -1), // NuPhy Air75 V2
    (0x362D, 0xD028, -1), // SKN Qinglong
    (0x362D, 0xD030, -1), // Lemokey Link
    (0x362D, 0xD101, -1), // Wireless Link
    (0x342D, 0xE49F, -1), // Spade65
    (0x0DB0, 0x8A8F, -1), // MSI FORGE GK600 TKL
    (0x373B, 0x111F, -1), // ATK A87 Pro
    (0x55D4, 0x0664, -1), // W-SOFLE
    (0xFFFE, 0x003D, -1), // CM81 Zeno
    (0xFFFE, 0x0047, -1), // Vortex NS75
    (0x373B, 0x1053, -1), // MAD60
    (0x6D66, 0x8888, -1), // Zoom75 (#42)
    (0x373B, 0x1151, -1), // ATK A98 Pro
    (0x373B, 0x1193, -1), // REKT Hiro 60
    (0x373B, 0x11FF, -1), // ATK YOGO 75 PRO
    (0x6D66, 0x8572, -1), // Meletrix Zoom64
    (0x36B0, 0x3122, -1), // CIDOO QK104 PRO
    (0x342D, 0xE4C5, -1), // M1 V5 VIA 2.4G
    (0x342D, 0xE471, -1), // EPOMAKER TIDE 75
    (0x19F5, 0x32F5, -1), // NuPhy Halo75 V2
    (0x36B0, 0x3035, -1), // CIDOO QK61
    (0x36B0, 0x3005, -1), // Linky87, "RS 8" (#135)
    (0x342D, 0xEA80, -1), // IO Custom 68 (#658)
    (0x36B0, 0x2003, -1), // wireless 2.4G dongle
    (0x362D, 0xD107, -1), // JZM5
];
const LEN: usize = 32;
const REPLY_MS: u64 = 800;
/// Only this receiver also gets the second read below.
const INFO_DONGLE: (u16, u16) = (0x0C45, 0xFEFE);
/// Keep protocol selection per receiver: FEFE is shared by several unrelated keyboards.
static READ_MODES: Mutex<BTreeMap<String, ReadMode>> = Mutex::new(BTreeMap::new());

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReadMode {
    Basic,
    Info,
    X87,
}
/// The Huafenda X87 identifies itself inside the shared FEFE receiver.
const X87_MODEL: (u16, u16) = (2, 5);
const X87_BATTERY_BYTES: usize = 87 * 2 + 1;

/// The output report, report id 0 first.
pub fn request() -> [u8; LEN + 1] {
    let mut r = [0u8; LEN + 1];
    r[1] = 0x20;
    r[2] = 0x01;
    r[LEN] = r[1..LEN].iter().fold(0u8, |a, &b| a.wrapping_add(b));
    r
}

/// The level byte of a reply (report id 0 already stripped by the reader).
pub fn parse(r: &[u8]) -> Option<u8> {
    (r.len() >= 4 && r[..3] == [0x20, 0x01, 0x00]).then(|| r[3])
}

/// The second read on 0C45:FEFE, for keyboards that do not answer 20 01 (AULA F87 Pro V2, IO
/// Type 84 Pro): the vendors' web drivers' device info, first packet only.
pub fn info_requests() -> [[u8; LEN + 1]; 3] {
    // (length, offset, last one)
    [(24, 0, 0), (24, 24, 0), (8, 48, 1)].map(|(len, at, last)| {
        let mut r = [0u8; LEN + 1];
        r[1..5].copy_from_slice(&[0xAA, 0x10, len, at]);
        r[7] = last;
        r
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct DeviceInfo {
    manufacturer: u16,
    product: u16,
    level: u8,
    charging: bool,
}

/// The first 56-byte device-info transfer contains the model at payload 12/14, the battery at
/// payload 17 and the power state at payload 18. The raw response has an eight-byte header, hence
/// the offsets 20/22/25/26 below.
fn parse_info_details(r: &[u8]) -> Option<DeviceInfo> {
    (r.len() > 26 && r[..2] == [0x55, 0x10] && r[2] >= 19 && r[3..5] == [0, 0]).then(|| DeviceInfo {
        manufacturer: u16::from_le_bytes([r[20], r[21]]),
        product: u16::from_le_bytes([r[22], r[23]]),
        level: r[25],
        charging: matches!(r[26], 1 | 2),
    })
}

/// `(level, on external power)` from `55 10 18 00 00 ..`: byte 25 level, byte 26 1 / 2 on power.
pub fn parse_info(r: &[u8]) -> Option<(i32, bool)> {
    parse_info_details(r).filter(|info| (1..=100).contains(&info.level)).map(|info| (i32::from(info.level), info.charging))
}

fn is_x87(info: &DeviceInfo) -> bool {
    (info.manufacturer, info.product) == X87_MODEL
}

fn query(d: &HidDev) -> Option<u8> {
    d.flush();
    if !d.write(&request()) {
        return None;
    }
    let end = Deadline::in_ms(REPLY_MS);
    while !end.passed() {
        if let Some(l) = d.read(end.left_ms()).and_then(|r| parse(&r)) {
            return Some(l);
        }
    }
    None
}

/// The second read: the first reply contains the model and level, the other two requests end the
/// transfer.
fn read_info(d: &HidDev) -> Option<DeviceInfo> {
    let [first, rest @ ..] = info_requests();
    let head = d.ask(&first, REPLY_MS, parse_info_details).or_else(|| d.ask(&first, REPLY_MS, parse_info_details))?;
    for request in rest {
        d.ask(&request, REPLY_MS, |r| (r.len() >= 8 && r[..5] == [0x55, 0x10, request[3], request[4], request[5]]).then_some(()));
    }
    Some(head)
}

fn x87_battery_requests(report_len: usize) -> Option<Vec<Vec<u8>>> {
    // `report_len` includes report id 0; the X87 four-byte header follows it.
    let capacity = report_len.checked_sub(5)?;
    if capacity == 0 {
        return None;
    }
    let mut requests = Vec::new();
    for index in 0..X87_BATTERY_BYTES.div_ceil(capacity) {
        let mut request = vec![0u8; report_len];
        request[..5].copy_from_slice(&[0, 0xAA, 0x37, index as u8, 0]);
        requests.push(request);
    }
    Some(requests)
}

fn parse_x87_battery(r: &[u8]) -> Option<u8> {
    (r.len() > 3 && r[..2] == [0x55, 0x37]).then(|| r[3])
}

/// Sends the old X87 wireless battery transfer. It is the same seven zero-filled chunks used by
/// the reference X87 project: the receiver returns the battery percentage in byte 3 of the first
/// `55 37` response. Complete the transfer even if its first header contains a placeholder zero.
fn x87_battery_query(d: &HidDev) -> Option<u8> {
    let requests = x87_battery_requests(usize::from(d.coll().out_len()))?;
    x87_battery_transfer(&requests, |request| d.ask(request, REPLY_MS, parse_x87_battery))
}

fn x87_battery_transfer(requests: &[Vec<u8>], mut ask: impl FnMut(&[u8]) -> Option<u8>) -> Option<u8> {
    let mut first = None;
    for (index, request) in requests.iter().enumerate() {
        let Some(reply) = ask(request) else { break };
        if index == 0 {
            first = Some(reply);
        }
    }
    first.filter(|level| (1..=100).contains(level))
}

/// Once an X87 is identified, a timeout must not switch it back to the generic 20 01 source.
/// Unknown receivers are probed again until a model is available, even if 20 01 happened to answer.
fn read_fefe(
    mode: &mut Option<ReadMode>,
    mut info: impl FnMut() -> Option<DeviceInfo>,
    mut basic: impl FnMut() -> Option<u8>,
    mut x87: impl FnMut() -> Option<u8>,
) -> Option<(u8, bool)> {
    if *mode == Some(ReadMode::Basic) {
        return basic().map(|level| (level, false));
    }
    let model = info();
    if let Some(model) = model {
        if is_x87(&model) {
            *mode = Some(ReadMode::X87);
        } else if *mode == Some(ReadMode::X87) {
            // A different keyboard was paired to the receiver. Identify its protocol afresh.
            *mode = None;
        }
    }
    if *mode == Some(ReadMode::X87) {
        // Match the reference project's preference for the first RGB-read header, then device
        // info. Neither valid: preserve the device as temporarily unreadable / asleep.
        return x87()
            .map(|level| (level, model.is_some_and(|m| m.charging)))
            .or_else(|| model.filter(|m| (1..=100).contains(&m.level)).map(|m| (m.level, m.charging)));
    }
    if *mode == Some(ReadMode::Info) {
        return model.filter(|m| (1..=100).contains(&m.level)).map(|m| (m.level, m.charging));
    }
    let reading = basic();
    if reading.is_some_and(|level| (1..=100).contains(&level)) {
        if model.is_some() {
            *mode = Some(ReadMode::Basic);
        }
        return reading.map(|level| (level, false));
    }
    if let Some(model) = model.filter(|m| (1..=100).contains(&m.level)) {
        *mode = Some(ReadMode::Info);
        return Some((model.level, model.charging));
    }
    reading.map(|level| (level, false))
}

/// `(level, charging)`; level 0 = keyboard off, out of range or not in 2.4G mode.
fn read(c: &HidColl) -> Option<(u8, bool)> {
    let d = HidDev::open(c)?;
    if (c.vid, c.pid) != INFO_DONGLE {
        return query(&d).or_else(|| query(&d)).map(|level| (level, false));
    }
    let mut mode = READ_MODES.lock().unwrap_or_else(|e| e.into_inner()).get(&c.path).copied();
    let result = read_fefe(&mut mode, || read_info(&d), || query(&d).or_else(|| query(&d)), || x87_battery_query(&d));
    if let Some(mode) = mode {
        READ_MODES.lock().unwrap_or_else(|e| e.into_inner()).insert(c.path.clone(), mode);
    }
    result
}

fn name(c: &HidColl) -> String {
    let n = hid::product_string(c);
    let n = n.trim().trim_end_matches(" 2.4G").trim();
    if n.is_empty() || n.eq_ignore_ascii_case("usb dongle") || n.to_ascii_lowercase().ends_with("dongle") { "Wireless keyboard".into() } else { n.to_string() }
}

const INFO_ONLY: [u16; 4] = [0xFEF9, 0xFEFA, 0xFEFD, 0x8012];

/// The whole device info in one 65-byte report (report id 0 first).
fn info_request_long() -> [u8; 65] {
    let mut r = [0u8; 65];
    r[1..4].copy_from_slice(&[0xAA, 0x10, 0x38]);
    r[7] = 0x01;
    r
}

fn poll_info_only(ctx: &mut PollContext) {
    for pid in INFO_ONLY {
        if ctx.is_claimed(0x0C45, pid) {
            continue;
        }
        let colls =
            ctx.find(0x0C45, pid, |c| c.iface == 3 && c.page() == 0xFF60 && c.usage() == 0x0061 && matches!(c.out_len(), 33 | 65) && c.in_len() == c.out_len());
        let found = colls.iter().find_map(|c| {
            let d = HidDev::open(c)?;
            let reading = if c.out_len() == 33 {
                read_info(&d).filter(|m| (1..=100).contains(&m.level)).map(|m| (m.level, m.charging))
            } else {
                d.ask(&info_request_long(), REPLY_MS, parse_info).map(|(level, power)| (level as u8, power))
            };
            reading.map(|r| (c, r))
        });
        let Some((c, (level, charging))) = found else { continue };
        let s = DeviceStatus {
            key: format!("sonix:0c45:{}", hex4(pid)),
            name: name(c),
            kind: DeviceKind::Keyboard,
            via: "2.4 GHz receiver".into(),
            hw: Some((0x0C45, pid)),
            grace_sec: 1800,
            percent: i32::from(level),
            charging,
            ..Default::default()
        };
        ctx.add(s, 0x0C45, pid);
    }
}

pub fn poll(ctx: &mut PollContext) {
    poll_info_only(ctx);
    for (vid, pid, iface) in DONGLES {
        if ctx.is_claimed(vid, pid) {
            continue;
        }
        let colls = ctx.find(vid, pid, |c| {
            (iface < 0 || c.iface == iface) && c.page() == 0xFF60 && c.usage() == 0x0061 && c.out_len() as usize == LEN + 1 && c.in_len() as usize == LEN + 1
        });
        let Some((c, (level, charging))) = colls.iter().find_map(|c| read(c).map(|l| (c, l))) else { continue };
        let base = DeviceStatus {
            key: format!("sonix:{}:{}", hex4(vid), hex4(pid)),
            name: name(c),
            kind: DeviceKind::Keyboard,
            via: "2.4 GHz receiver".into(),
            hw: Some((vid, pid)),
            grace_sec: 1800,
            ..Default::default()
        };
        let s = if (1..=100).contains(&level) { DeviceStatus { percent: level as i32, charging, ..base } } else { DeviceStatus { connected: false, ..base } };
        ctx.add(s, vid, pid);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_frame() {
        let r = request();
        assert_eq!(r.len(), 33);
        assert_eq!(&r[..3], &[0x00, 0x20, 0x01]);
        assert_eq!(r[32], 0x21);
        assert!(r[3..32].iter().all(|&b| b == 0));
    }

    #[test]
    fn device_info() {
        let [first, second, last] = info_requests();
        assert_eq!(first[..8], [0x00, 0xAA, 0x10, 24, 0, 0, 0, 0]);
        assert_eq!(second[..8], [0x00, 0xAA, 0x10, 24, 24, 0, 0, 0]);
        assert_eq!(last[..8], [0x00, 0xAA, 0x10, 8, 48, 0, 0, 1]);
        let mut r = [0u8; 32];
        r[..3].copy_from_slice(&[0x55, 0x10, 0x18]);
        r[25] = 0x27; // the IO Type 84 Pro owner's 39 %
        assert_eq!(parse_info(&r), Some((39, false)));
        r[26] = 2;
        assert_eq!(parse_info(&r), Some((39, true)));
        r[25] = 0;
        assert_eq!(parse_info(&r), None);
        r[25] = 50;
        r[1] = 0x01; // the echo of 20 01 on this report
        assert_eq!(parse_info(&r), None);
        assert_eq!(parse_info(&r[..20]), None);
        assert_eq!(parse_info(&first[1..]), None);
    }

    fn model(manufacturer: u16, product: u16, level: u8) -> DeviceInfo {
        DeviceInfo { manufacturer, product, level, charging: false }
    }

    #[test]
    fn x87_identification_does_not_depend_on_a_valid_info_battery() {
        let mut r = [0u8; 32];
        r[..3].copy_from_slice(&[0x55, 0x10, 24]);
        r[20..24].copy_from_slice(&[2, 0, 5, 0]);
        for level in [0, 71, 100, 255] {
            r[25] = level;
            let info = parse_info_details(&r).unwrap();
            assert!(is_x87(&info));
            assert_eq!(info.level, level);
            assert_eq!(parse_info(&r).is_some(), (1..=100).contains(&level));
        }
        for (manufacturer, product) in [(2, 4), (1, 5), (258, 5), (2, 261)] {
            assert!(!is_x87(&model(manufacturer, product, 71)));
        }
        r[3] = 24; // a later packet of the same transfer is not the model header
        assert!(parse_info_details(&r).is_none());
        for size in 0..27 {
            assert!(parse_info_details(&r[..size]).is_none());
        }
    }

    #[test]
    fn x87_requests_cover_all_87_keys_in_seven_reports() {
        let requests = x87_battery_requests(33).unwrap();
        assert_eq!(requests.len(), 7);
        for (chunk, request) in requests.iter().enumerate() {
            assert_eq!(request.len(), 33);
            assert_eq!(&request[..5], &[0, 0xAA, 0x37, chunk as u8, 0]);
            assert!(request[5..].iter().all(|b| *b == 0));
        }
        assert!(6 * (33 - 5) < X87_BATTERY_BYTES);
        assert!(7 * (33 - 5) >= X87_BATTERY_BYTES);
        for size in 0..=5 {
            assert!(x87_battery_requests(size).is_none());
        }
    }

    #[test]
    fn x87_battery_is_from_the_first_header_and_finishes_the_request() {
        for r in [&[][..], &[0x55], &[0x55, 0x37], &[0x55, 0x37, 0], &[0x55, 0x10, 0, 71]] {
            assert_eq!(parse_x87_battery(r), None);
        }
        assert_eq!(parse_x87_battery(&[0x55, 0x37, 0, 71]), Some(71));
        let requests = x87_battery_requests(33).unwrap();
        for first in [0, 71, 100, 255] {
            let mut count = 0;
            let level = x87_battery_transfer(&requests, |_| {
                count += 1;
                Some(if count == 1 { first } else { 99 })
            });
            assert_eq!(count, 7);
            assert_eq!(level, (1..=100).contains(&first).then_some(first));
        }
        let mut count = 0;
        assert_eq!(
            x87_battery_transfer(&requests, |_| {
                count += 1;
                (count == 1).then_some(71)
            }),
            Some(71)
        );
        assert_eq!(count, 2); // a lost later fragment does not discard the first battery header
    }

    #[test]
    fn identified_x87_does_not_return_to_generic_battery_after_a_timeout() {
        let mut mode = None;
        // Until the shared receiver supplies a model, retain generic support and retry discovery.
        assert_eq!(read_fefe(&mut mode, || None, || Some(100), || panic!("unidentified X87")), Some((100, false)));
        assert_eq!(mode, None);
        assert_eq!(read_fefe(&mut mode, || Some(model(2, 5, 0)), || panic!("generic X87 read"), || Some(99)), Some((99, false)));
        assert_eq!(mode, Some(ReadMode::X87));
        assert_eq!(read_fefe(&mut mode, || None, || panic!("generic fallback after timeout"), || None), None);
        assert_eq!(mode, Some(ReadMode::X87));
        assert_eq!(read_fefe(&mut mode, || Some(model(2, 5, 100)), || panic!("generic X87 read"), || Some(99)), Some((99, false)));
        assert_eq!(read_fefe(&mut mode, || Some(model(2, 5, 64)), || panic!("generic X87 read"), || None), Some((64, false)));
    }

    #[test]
    fn other_fefe_keyboards_keep_their_basic_or_info_protocol() {
        let mut basic_mode = None;
        assert_eq!(read_fefe(&mut basic_mode, || Some(model(1, 5, 64)), || Some(71), || panic!("X87 query sent to another model")), Some((71, false)));
        assert_eq!(basic_mode, Some(ReadMode::Basic));
        assert_eq!(read_fefe(&mut basic_mode, || panic!("extra info probe"), || Some(0), || panic!("X87 query")), Some((0, false)));
        let mut info_mode = None;
        let info = DeviceInfo { charging: true, ..model(1, 5, 64) };
        assert_eq!(read_fefe(&mut info_mode, || Some(info), || Some(0), || panic!("X87 query")), Some((64, true)));
        assert_eq!(info_mode, Some(ReadMode::Info));
        assert_eq!(read_fefe(&mut info_mode, || Some(info), || panic!("switching battery sources"), || panic!("X87 query")), Some((64, true)));
    }

    #[test]
    fn replies() {
        let mut r = vec![0u8; 32];
        r[..4].copy_from_slice(&[0x20, 0x01, 0x00, 87]);
        assert_eq!(parse(&r), Some(87));
        r[3] = 0;
        assert_eq!(parse(&r), Some(0)); // keyboard off / not in 2.4G mode
        assert_eq!(parse(&[0x20, 0x02, 0x00, 50]), None);
        assert_eq!(parse(&[0x21, 0x01, 0x00, 50]), None);
        assert_eq!(parse(&[0x20, 0x01, 0x00]), None);
    }
}
