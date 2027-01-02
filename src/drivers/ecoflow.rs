//! EcoFlow DELTA 2 Max power station. It says its battery level in every Bluetooth LE
//! advertisement (manufacturer data, company 0xB5B5), so it is only listened to: no pairing, no
//! connection and no account, and EcoFlow's own app keeps working.
//!
//!   [0] 13   [1..=16] serial number (ASCII, padded with 00)   [17] low 7 bits: level %   [18..] not used
//!
//! Layout as in ha-ecoflow-ble (npike) and ha-ef-ble (rabits); the level was checked against the
//! display of a DELTA 2 Max. Whether it is charging is not known from the broadcast.
//!
//! A station is not paired with this PC, so nothing tells the user's own from a neighbour's, and
//! listening makes every read longer: off unless the user turns it on (`VALUE`).
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use crate::ble;
use crate::device::{DeviceKind, DeviceStatus, PollContext};
use crate::util::{Deadline, sleep_ms};

/// Settings value (DWORD): 1 = listen for EcoFlow power stations.
pub const VALUE: &str = "EcoFlowBluetooth";
/// EcoFlow's company id in the manufacturer data.
pub const COMPANY: u16 = 0xB5B5;
/// How the serial numbers of the DELTA 2 Max start.
const SERIALS: [&[u8]; 2] = [b"R351", b"R354"];
/// How long a read waits for a broadcast (a station sends several a second).
const LISTEN_MS: u64 = 3000;

pub fn enabled() -> bool {
    crate::util::reg_get_dword(crate::install::TASKBAR.settings_key, VALUE) == Some(1)
}

#[derive(Clone, Copy)]
struct Heard {
    level: i32,
    at: Instant,
}

/// The stations heard, by Bluetooth address (a public one, so it stays the same).
fn heard() -> &'static Mutex<HashMap<u64, Heard>> {
    static M: OnceLock<Mutex<HashMap<u64, Heard>>> = OnceLock::new();
    M.get_or_init(Default::default)
}

/// The level in the manufacturer data of a DELTA 2 Max.
fn parse(d: &[u8]) -> Option<i32> {
    let serial = d.get(1..17)?;
    let level = i32::from(d.get(17)? & 0x7F);
    (SERIALS.iter().any(|s| serial.starts_with(s)) && level <= 100).then_some(level)
}

/// Called by the BLE watcher for every EcoFlow manufacturer-data blob.
pub fn on_advert(addr: u64, data: &[u8]) {
    let Some(level) = parse(data) else { return };
    if let Ok(mut m) = heard().lock() {
        ble::insert_bounded(&mut m, addr, Heard { level, at: Instant::now() }, |h| h.at, ble::KEEP_SECS, ble::MAX_ADDRESSES);
    }
}

/// Whether every station known so far was heard after `since` (false while none is known).
fn all_heard_since(since: Instant) -> bool {
    heard().lock().is_ok_and(|m| !m.is_empty() && m.values().all(|h| h.at >= since))
}

pub fn poll(ctx: &mut PollContext) {
    if !enabled() {
        return;
    }
    ble::ensure_watcher();
    let Some(since) = ble::listening_since() else { return };
    let end = Deadline::in_ms(LISTEN_MS);
    while !all_heard_since(since) && !end.passed() {
        sleep_ms(100);
    }
    let mut stations: Vec<(u64, Heard)> = match heard().lock() {
        Ok(m) => m.iter().filter(|(_, h)| h.at.elapsed().as_secs() < ble::KEEP_SECS).map(|(a, h)| (*a, *h)).collect(),
        Err(_) => return,
    };
    stations.sort_by_key(|s| s.0);
    for (addr, h) in stations {
        ctx.out.push(DeviceStatus {
            key: format!("ecoflow:{addr:012X}"),
            name: "EcoFlow DELTA 2 Max".into(),
            kind: DeviceKind::Other,
            via: "Bluetooth".into(),
            percent: h.level,
            measured_at: crate::device::measurement_time(h.at),
            grace_sec: 300,
            ..Default::default()
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A broadcast with a made-up serial number.
    fn advert(serial: &[u8; 16], level: u8) -> Vec<u8> {
        let mut d = vec![0x13];
        d.extend_from_slice(serial);
        d.extend_from_slice(&[level, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00]);
        d
    }

    #[test]
    fn level_of_a_delta_2_max() {
        assert_eq!(parse(&advert(b"R351AAAAAAAA0000", 81)), Some(81));
        assert_eq!(parse(&advert(b"R354AAAAAAAA0000", 0)), Some(0));
        assert_eq!(parse(&advert(b"R351AAAAAAAA0000", 100)), Some(100));
        // The top bit is a flag, not a part of the level.
        assert_eq!(parse(&advert(b"R351AAAAAAAA0000", 0x80 | 81)), Some(81));
    }

    #[test]
    fn anything_else_is_left_out() {
        assert_eq!(parse(&advert(b"R351AAAAAAAA0000", 101)), None);
        assert_eq!(parse(&advert(b"R611AAAAAAAA0000", 46)), None); // another EcoFlow model
        assert_eq!(parse(&advert(b"R351AAAAAAAA0000", 81)[..17]), None);
        assert_eq!(parse(&[]), None);
    }
}
