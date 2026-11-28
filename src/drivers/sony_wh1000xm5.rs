//! Sony WH-1000XM5 battery reading over the headset's Classic Bluetooth MDR service.
//! Protocol reference: https://github.com/abhiinhii/sony-tray and its upstream
//! https://github.com/Plutoberth/SonyHeadphonesClient (MIT).
use std::time::{Duration, Instant};

use super::rfcomm::Socket;

const SERVICE: u128 = 0x956C7B26_D49A_4BA8_B03F_B17D393CB6E2;
const DATA: u8 = 0x0c;
const ACK: u8 = 0x01;
const START: u8 = 0x3e;
const END: u8 = 0x3c;
const ESC: u8 = 0x3d;
const TIMEOUT_MS: u32 = 1500;
const GET_BATTERY: [u8; 2] = [0x22, 0x00];

pub(super) fn matches(name: &str) -> bool {
    ["WH-1000XM5", "Sony WH-1000XM5"].iter().any(|model| name.eq_ignore_ascii_case(model))
}

fn checksum(bytes: &[u8]) -> u8 {
    bytes.iter().copied().fold(0, u8::wrapping_add)
}

fn frame(kind: u8, seq: u8, payload: &[u8]) -> Vec<u8> {
    let mut body = vec![kind, seq];
    body.extend((payload.len() as u32).to_be_bytes());
    body.extend(payload);
    body.push(checksum(&body));
    let mut packet = vec![START];
    for byte in body {
        match byte {
            END | ESC | START => packet.extend([ESC, byte - 0x10]),
            _ => packet.push(byte),
        }
    }
    packet.push(END);
    packet
}

#[derive(Default)]
struct Decoder {
    body: Vec<u8>,
    started: bool,
    escaped: bool,
}

impl Decoder {
    fn push(&mut self, byte: u8) -> Option<(u8, &[u8])> {
        if byte == START {
            self.body.clear();
            self.started = true;
            self.escaped = false;
        } else if !self.started {
            return None;
        } else if byte == END {
            self.started = false;
            let (&sum, body) = self.body.split_last()?;
            let (&[kind, seq, a, b, c, d], payload) = body.split_first_chunk::<6>()?;
            if !self.escaped && kind == DATA && seq <= 1 && u32::from_be_bytes([a, b, c, d]) as usize == payload.len()
                && checksum(body) == sum
            {
                return Some((seq, payload));
            }
        } else if self.body.len() == 128 {
            self.started = false;
        } else if self.escaped {
            self.escaped = false;
            if matches!(byte, 0x2c..=0x2e) {
                self.body.push(byte + 0x10);
            } else {
                self.started = false;
            }
        } else if byte == ESC {
            self.escaped = true;
        } else {
            self.body.push(byte);
        }
        None
    }
}

fn battery_reply(payload: &[u8]) -> Option<(u8, bool)> {
    match payload {
        [0x23 | 0x25, 0x00 | 0x08, percent @ 0..=100, charging, ..] => Some((*percent, *charging == 1)),
        _ => None,
    }
}

pub(super) fn read(addr: u64) -> Option<(u8, bool)> {
    let socket = Socket::connect(addr, SERVICE, TIMEOUT_MS, Some(TIMEOUT_MS))?;
    socket.write(&frame(DATA, 0, &GET_BATTERY))?;
    let (mut decoder, mut chunk) = (Decoder::default(), [0; 256]);
    let deadline = Instant::now() + Duration::from_millis(u64::from(TIMEOUT_MS));
    while Instant::now() < deadline {
        let n = socket.read(&mut chunk)?;
        for &byte in &chunk[..n] {
            if let Some((seq, payload)) = decoder.push(byte) {
                socket.write(&frame(ACK, seq ^ 1, &[]))?;
                if let Some(level) = battery_reply(payload) {
                    return Some(level);
                }
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_battery_request_and_ack() {
        assert_eq!(frame(DATA, 0, &GET_BATTERY), [0x3e, 0x0c, 0, 0, 0, 0, 2, 0x22, 0, 0x30, 0x3c]);
        assert_eq!(frame(0x01, 1, &[]), [0x3e, 1, 1, 0, 0, 0, 0, 2, 0x3c]);
    }

    #[test]
    fn decodes_battery_across_reads_and_unescapes_marker() {
        let mut decoder = Decoder::default();
        let reply = [0x3e, 0x0c, 0, 0, 0, 0, 4, 0x23, 0, 0x3d, 0x2e, 0, 0x71, 0x3c];
        let (last, reads) = reply.split_last().unwrap();
        for read in reads.chunks(10) {
            for &byte in read {
                assert!(decoder.push(byte).is_none());
            }
        }
        let (seq, payload) = decoder.push(*last).unwrap();
        assert_eq!(seq, 0);
        assert_eq!(battery_reply(payload), Some((62, false)));
    }

    #[test]
    fn drops_bad_checksum_and_invalid_levels() {
        let mut decoder = Decoder::default();
        let bad = [0x3e, 0x0c, 0, 0, 0, 0, 4, 0x23, 0, 55, 0, 0, 0x3c];
        assert!(bad.into_iter().all(|byte| decoder.push(byte).is_none()));
        assert_eq!(battery_reply(&[0x23, 0, 101, 0]), None);
    }

    #[test]
    fn reads_the_wh1000xm5_response_after_the_request_ack() {
        let mut decoder = Decoder::default();
        let ack = [0x3e, 1, 1, 0, 0, 0, 0, 2, 0x3c];
        assert!(ack.into_iter().all(|byte| decoder.push(byte).is_none()));
        let reply = [0x3e, 0x0c, 1, 0, 0, 0, 4, 0x23, 0, 0x0f, 0, 0x43, 0x3c];
        let (last, bytes) = reply.split_last().unwrap();
        assert!(bytes.iter().all(|&byte| decoder.push(byte).is_none()));
        let (seq, payload) = decoder.push(*last).unwrap();
        assert_eq!((seq, battery_reply(payload)), (1, Some((15, false))));
    }
}
