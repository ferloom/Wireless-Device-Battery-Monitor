//! WAIZOWL OGM mice (OGM PRO V2 and its colour variants): on the Nordic-based 2.4 GHz receiver
//! (VID 1915, PID 0728) and on the USB cable (PID 07A0). The Owlnest web driver lists more 1915 ids
//! of the OGM / Cloud family with the same frames; only these two were checked on hardware here,
//! so only they are asked.
//!
//! Protocol read from the public Owlnest web configurator (owlnest.waizowl.com) and checked on an
//! OGM PRO V2. Vendor collection FF0A:0001, no report ID, 64-byte payload: the command, zero
//! padding to 63 bytes and a checksum byte at index 63, `(0xA1 - sum(bytes 0..63)) mod 256`. A frame
//! without the checksum is answered with `1F 00 81 01 ...` and ignored.
//!
//!   receiver  host  41 00 81 01 ... CK   reply  41 00 8C 01 00 00 LL 00 00 04 06 ...
//!   cable     host  01 00 81 01 ... CK   reply  01 00 8C 01 00 01 LL 00 00 03 03 ...
//!             LL = level in percent (byte 6). Nothing else is written.
//!
//! The Keychron M3 4K's receiver 3434:D038 takes the same frame, checksum included, on the same
//! collection: in a USBPcap capture from its owner it replied `41 00 8C 01 00 00 49` (73 %) and
//! `41 00 8C 01 00 01 49` once the mouse was put on external power.
//!
//! The settings of the OGM PRO V2 (DPI, polling rate and the rest) are in `openmouse::waizowl`; the
//! receiver's reply that names the model there also says whether the mouse is awake.
//!
//! Byte 5 is 0 on the receiver and 1 on the cable; it is taken as the charging flag (seen on the
//! cable only, not separated yet from "charged": the mouse read 100 on the cable).
//!
//! The mouse sends the same reply by itself when one of its buttons changes the DPI level (byte 8, its
//! place) or the polling rate (byte 9, as in the settings). The receiver sends its status by itself when
//! the mouse falls asleep, is switched off or comes back. [`listen`] waits for both and writes nothing.
//!
//! While the mouse sleeps the receiver gives no level at all, but still says that it sleeps (seen
//! on an OGM PRO V2). So it is asked that first, and a sleeping mouse keeps its last level.
use crate::device::{DeviceKind, DeviceStatus, PollContext};
use crate::drivers::openmouse::{RealHidIo, bytech, waizowl};
use crate::hid::{HidColl, HidDev};
use crate::util::{Deadline, sleep_ms};
use std::sync::Mutex;
use std::time::{Duration, Instant};

const LISTEN_MS: u32 = 2000;
const LISTEN_FAILS: u32 = 10;
/// A listener ends when its mouse was in no read for this long.
const LISTEN_STALE: Duration = Duration::from_secs(900);

type Notify = Box<dyn Fn((u16, u16)) + Send + Sync>;
static CHANGED: Mutex<Option<Notify>> = Mutex::new(None);
/// Collections with a listener, and when their mouse was last read.
static LISTENERS: Mutex<Vec<(String, Instant)>> = Mutex::new(Vec::new());

/// Registers what to call, with the ids of its connection, when a mouse was changed with its own
/// buttons, fell asleep or woke up.
pub fn on_change(f: impl Fn((u16, u16)) + Send + Sync + 'static) {
    *CHANGED.lock().unwrap_or_else(|e| e.into_inner()) = Some(Box::new(f));
}

/// One way a mouse shows up: ids, battery command (its first byte also starts the reply) and the
/// name and connection on the card.
struct Mode {
    vid: u16,
    pid: u16,
    cmd: [u8; 4],
    name: &'static str,
    via: &'static str,
}

const MODES: [Mode; 4] = [
    Mode { vid: 0x1915, pid: 0x0728, cmd: [0x41, 0x00, 0x81, 0x01], name: "WAIZOWL OGM mouse", via: "2.4 GHz receiver" },
    Mode { vid: 0x1915, pid: 0x07A0, cmd: [0x01, 0x00, 0x81, 0x01], name: "WAIZOWL OGM mouse", via: "USB cable" },
    Mode { vid: 0x3434, pid: 0xD038, cmd: [0x41, 0x00, 0x81, 0x01], name: "Keychron M3 4K", via: "2.4 GHz receiver" },
    Mode { vid: 0x1915, pid: 0x0727, cmd: [0x41, 0x00, 0x81, 0x01], name: "WAIZOWL OGM Wireless", via: "2.4 GHz receiver" },
];

/// The 64-byte payload for `cmd`, preceded by the report ID 0 that Windows needs.
pub fn request(cmd: &[u8]) -> [u8; 65] {
    let mut r = [0u8; 65];
    r[1..1 + cmd.len()].copy_from_slice(cmd);
    let sum: u32 = r[1..64].iter().map(|&b| u32::from(b)).sum();
    r[64] = (0xA1u32.wrapping_sub(sum) & 0xFF) as u8;
    r
}

/// Level and charging flag of one input report (report ID already stripped): the reply to `cmd`.
pub fn decode(r: &[u8], cmd: &[u8; 4]) -> Option<(i32, bool)> {
    if r.len() < 7 || r[0] != cmd[0] || r[1] != 0x00 || r[2] != 0x8C {
        return None;
    }
    let level = i32::from(r[6]);
    (1..=100).contains(&level).then_some((level, r[5] == 1))
}

/// Place of the active DPI level and the polling rate, as they stand in the reply with the level.
fn chosen(r: &[u8], cmd: &[u8; 4]) -> Option<[u8; 2]> {
    decode(r, cmd).filter(|_| waizowl::intact(r)).map(|_| [r[8], r[9]])
}

/// What a listener heard last.
#[derive(Default)]
struct Heard {
    chosen: Option<[u8; 2]>,
    awake: Option<bool>,
}

impl Heard {
    /// Whether this report tells of a change. The first one may do so as well: what was before is not
    /// known. `cmd` is the request with the level: 41 on the receiver, whose own status starts with 01.
    fn is_news(&mut self, r: &[u8], cmd: &[u8; 4]) -> bool {
        if let Some(now) = chosen(r, cmd) {
            return self.chosen.replace(now) != Some(now);
        }
        let status = cmd[0] == 0x41 && waizowl::intact(r) && r[..4] == [0x01, 0x00, 0x8C, 0x01];
        status && {
            let now = waizowl::awake(r);
            self.awake.replace(now) != Some(now)
        }
    }
}

fn listen(c: &HidColl, cmd: [u8; 4]) {
    let wanted = || LISTENERS.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|(path, seen)| *path == c.path && seen.elapsed() < LISTEN_STALE);
    if let Some(d) = HidDev::open_read_only(c) {
        let (mut fails, mut heard) = (0, Heard::default());
        while fails < LISTEN_FAILS && wanted() {
            let started = Instant::now();
            match d.read(LISTEN_MS) {
                Some(r) => {
                    fails = 0;
                    if heard.is_news(&r, &cmd)
                        && let Some(f) = CHANGED.lock().unwrap_or_else(|e| e.into_inner()).as_ref()
                    {
                        f((c.vid, c.pid));
                    }
                }
                None if started.elapsed() < Duration::from_millis(u64::from(LISTEN_MS) / 2) => {
                    fails += 1;
                    sleep_ms(500);
                }
                None => fails = 0,
            }
        }
    }
    LISTENERS.lock().unwrap_or_else(|e| e.into_inner()).retain(|(path, _)| *path != c.path);
}

/// Listens to this mouse from now on, in the program that asked to be told ([`on_change`]).
fn keep_listening(c: &HidColl, cmd: [u8; 4]) {
    if CHANGED.lock().unwrap_or_else(|e| e.into_inner()).is_none() {
        return;
    }
    let mut all = LISTENERS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, seen)) = all.iter_mut().find(|(path, _)| *path == c.path) {
        *seen = Instant::now();
        return;
    }
    let own = c.clone();
    if std::thread::Builder::new().name("waizowl listener".into()).stack_size(64 * 1024).spawn(move || listen(&own, cmd)).is_ok() {
        all.push((c.path.clone(), Instant::now()));
    }
}

fn read(d: &HidDev, cmd: &[u8; 4]) -> Option<(i32, bool)> {
    d.flush();
    for _ in 0..2 {
        if !d.write_timeout(&request(cmd), 150) {
            continue;
        }
        let end = Deadline::in_ms(500);
        while !end.passed() {
            if let Some(v) = d.read(end.left_ms().min(100)).and_then(|r| decode(&r, cmd)) {
                return Some(v);
            }
        }
    }
    None
}

/// The receiver gives no level while its mouse sleeps: the app shows the last one it had.
pub fn sleeps_without_level(vid: u16, pid: u16) -> bool {
    (vid, pid) == waizowl::RECEIVER
}

fn status(base: DeviceStatus, level: Option<(i32, bool)>, asleep: bool) -> DeviceStatus {
    match level {
        Some((percent, charging)) => DeviceStatus { percent, charging, ..base },
        None if asleep => DeviceStatus { asleep: true, ..base },
        None => DeviceStatus { connected: false, ..base },
    }
}

pub fn poll(ctx: &mut PollContext) {
    for m in &MODES {
        if ctx.is_claimed(m.vid, m.pid) {
            continue;
        }
        let colls = ctx.find(m.vid, m.pid, |c| c.page() == 0xFF0A && c.usage() == 1);
        let Some(c) = colls.first() else { continue };
        let base = DeviceStatus {
            key: format!("waizowl_ogm:{:04x}:{:04x}", m.vid, m.pid),
            name: m.name.into(),
            kind: DeviceKind::Mouse,
            via: m.via.into(),
            hw: Some((m.vid, m.pid)),
            grace_sec: 1800,
            ..Default::default()
        };
        // The page changes settings through a handle of its own: one exchange at a time.
        let Some(_guard) = bytech::lock((m.vid, m.pid)) else { continue };
        let dev = HidDev::open(c);
        let link = dev.as_ref().and_then(|d| waizowl::link(&RealHidIo(d), (m.vid, m.pid)));
        let asleep = link.is_some_and(|l| !l.awake);
        let level = dev.as_ref().filter(|_| !asleep).and_then(|d| read(d, &m.cmd));
        let mut s = status(base, level, asleep);
        if let (Some(d), Some(link)) = (dev.as_ref().filter(|_| s.connected), link) {
            waizowl::attach(&mut s, c, &RealHidIo(d), link);
            if link.known {
                keep_listening(c, m.cmd);
            }
        }
        ctx.add(s, m.vid, m.pid);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_is_checksummed() {
        let r = request(&MODES[0].cmd);
        assert_eq!(r[0], 0);
        assert_eq!(r[1..5], MODES[0].cmd);
        let sum: u32 = r[1..64].iter().map(|&b| u32::from(b)).sum();
        assert_eq!((sum + u32::from(r[64])) % 256, 0xA1);
        // Measured on the mouse: 41 00 81 01 -> checksum 0xDE.
        assert_eq!(r[64], 0xDE);
    }

    #[test]
    fn the_buttons_of_the_mouse_are_heard() {
        let frame = |hex: &str| request(&hex.split(' ').map(|b| u8::from_str_radix(b, 16).unwrap()).collect::<Vec<_>>())[1..].to_vec();
        // Heard on the mouse, nothing was asked: its rate button to 500 and 1000 Hz, its DPI button to
        // the second level.
        let mut heard = Heard { awake: Some(true), ..Default::default() };
        let mut news = |hex: &str| heard.is_news(&frame(hex), &MODES[0].cmd);
        assert!(news("41 00 8C 01 00 00 59 00 00 02 06"));
        assert!(news("41 00 8C 01 00 00 59 00 00 03 06"));
        assert!(news("41 00 8C 01 00 00 59 00 01 03 06"));
        // The reply to our own read, also with another level; the receiver's status; the settings.
        assert!(!news("41 00 8C 01 00 00 59 00 01 03 06"));
        assert!(!news("41 00 8C 01 00 00 58 00 01 03 06"));
        assert!(!news("01 00 8C 01 0A 15 19 28 07 06 01 F3 07"));
        assert!(!news("44 00 A5 01 60 03 07 01 90 01 90 01 20 03 20 03"));
        assert_eq!(heard.chosen, Some([1, 3]));
        let mut torn = frame("41 00 8C 01 00 00 59 00 02 03 06");
        torn[20] = 1;
        assert!(!heard.is_news(&torn, &MODES[0].cmd), "its checksum is wrong");
        assert_eq!(chosen(&frame("01 00 8C 01 00 01 64 00 00 03 03"), &MODES[1].cmd), Some([0, 3]));
    }

    #[test]
    fn falling_asleep_and_waking_up_are_heard() {
        let frame = |hex: &str| request(&hex.split(' ').map(|b| u8::from_str_radix(b, 16).unwrap()).collect::<Vec<_>>())[1..].to_vec();
        let (awake, asleep) = (frame("01 00 8C 01 0A 15 19 28 07 06 01 F3 07"), frame("01 00 8C 01 02 15 19 28 07 06 01 F3 07"));
        let mut heard = Heard::default();
        let mut news = |r: &[u8]| heard.is_news(r, &MODES[0].cmd);
        assert!(news(&awake), "the first one: it may have just woken up");
        assert!(!news(&awake));
        // Sent by the receiver on its own; the second one is the reply to our read.
        assert!(news(&asleep) && !news(&asleep));
        assert!(news(&awake) && !news(&awake));
        // On the cable the same bytes begin the reply with the level.
        let mut cable = Heard::default();
        assert!(cable.is_news(&frame("01 00 8C 01 00 01 64 00 00 03 03"), &MODES[1].cmd));
        assert_eq!(cable.awake, None);
    }

    #[test]
    fn a_sleeping_mouse_is_not_a_missing_one() {
        let base = || DeviceStatus { grace_sec: 1800, ..Default::default() };
        let s = status(base(), None, true);
        assert!(s.connected && s.asleep && s.percent == -1);
        let s = status(base(), None, false);
        assert!(!s.connected && !s.asleep);
        let s = status(base(), Some((89, false)), false);
        assert!(s.has_live_state() && s.percent == 89);
    }

    #[test]
    fn keychron_m3_4k_capture() {
        assert_eq!(decode(&[0x41, 0x00, 0x8C, 0x01, 0x00, 0x00, 0x49, 0x00, 0x02, 0x03, 0x05], &MODES[2].cmd), Some((73, false)));
        assert_eq!(decode(&[0x41, 0x00, 0x8C, 0x01, 0x00, 0x01, 0x49, 0x00, 0x02, 0x03, 0x05], &MODES[2].cmd), Some((73, true)));
    }

    #[test]
    fn decodes_the_measured_replies() {
        let receiver = [0x41, 0x00, 0x8C, 0x01, 0x00, 0x00, 0x63, 0x00, 0x00, 0x04, 0x06];
        assert_eq!(decode(&receiver, &MODES[0].cmd), Some((99, false)));
        let cable = [0x01, 0x00, 0x8C, 0x01, 0x00, 0x01, 0x64, 0x00, 0x00, 0x03, 0x03];
        assert_eq!(decode(&cable, &MODES[1].cmd), Some((100, true)));
        // The refusal for a frame without checksum, a reply to another command and a zero level.
        assert_eq!(decode(&[0x1F, 0x00, 0x81, 0x01, 0, 0, 0], &MODES[0].cmd), None);
        assert_eq!(decode(&cable, &MODES[0].cmd), None);
        assert_eq!(decode(&[0x41, 0x00, 0x8C, 0x01, 0, 0, 0x00], &MODES[0].cmd), None);
    }
}
