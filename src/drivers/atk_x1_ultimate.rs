//! DPI stages of the ATK X1 Ultimate 2.0 on the "Wireless mouse 8k dongle-L" (373B:11D9, and the
//! same mouse on its USB cable 373B:11B6; cid/mid 1,10; PAW3950 Ultra). Its battery level is read
//! by compx_extra.rs on the CompX report-8 frame; this file adds the DPI stages ATK HUB keeps in
//! the mouse's EEPROM, on the same frame (ATK HUB's mouse controller class `K`):
//!
//!   request  08 cmd 00 <addr hi> <addr lo> <len> <data 10> SS   SS = 0x55 - sum(bytes 0..15)
//!   cmd 08 (GetEEPROM): reply status 00, the address and length echoed, `len` bytes from report byte 6
//!   cmd 07 (SetEEPROM): the same frame with `len` bytes of data (the caller reads back to verify)
//!
//!   address 2  (len 2)  stage count in use            (value, crc)
//!   address 4  (len 2)  stage in use, 0-based         (value, crc)
//!   addresses 12, 20, 28, 36 (len 8)  two stages each: xDpi, yDpi, dpiEx, crc (0x55 - their sum)
//!
//! A stage triplet is decoded and encoded as ATK HUB does for a PAW3950 Ultra (`ka` / `Ia`): the
//! dpiEx byte holds the high bits and the 10 / 50 / doubled-step switches. Switching a stage
//! rewrites the 10-byte config block at address 0 (report rate, stage count, stage in use, bhop,
//! button mode, each with its crc); changing a stage's value rewrites its 8-byte block.
use crate::device::DpiState;
use crate::drivers::compx::checksum;
use crate::hid::{self, HidDev};
use crate::util::Deadline;

const LEN: usize = 17;
const REPLY_MS: u64 = 300;
/// The highest DPI the Modify DPI box allows for this mouse (what the triplet holds).
pub const MAX_DPI: u16 = 42000;

/// EEPROM commands on the same report-8 frame (ATK HUB's mouse controller): 08 reads, 07 writes.
const CMD_SET_EEPROM: u8 = 0x07;
const CMD_GET_EEPROM: u8 = 0x08;
/// EEPROM addresses of the DPI settings (ATK HUB `Address`): stage count, stage in use (0-based),
/// and the four 8-byte blocks of two stages each: xDpi, yDpi, dpiEx, crc (0x55 - their sum).
const ADDR_DPI_TOTAL: u16 = 2;
const ADDR_DPI_LEVEL: u16 = 4;
const ADDR_DPI_BLOCKS: [u16; 4] = [12, 20, 28, 36];
/// The "Wireless mouse 8k dongle-L" and its USB cable: ATK X1 Ultimate 2.0 (cid/mid 1,10) with a
/// PAW3950 Ultra, whose DPI triplets use ATK HUB's `ka` decoding. Only these ids are asked for DPI.
const DPI_PRODUCTS: [(u16, u16); 2] = [(0x373B, 0x11D9), (0x373B, 0x11B6)];

/// Builds an EEPROM frame: report 08, command, address (big endian) at bytes 3..5, data length at
/// byte 5, data from byte 6, checksum at 16. `data` must be as long as `len`.
fn eeprom_frame(cmd: u8, addr: u16, len: u8, data: &[u8]) -> Option<[u8; LEN]> {
    if usize::from(len) > 10 || data.len() != usize::from(len) {
        return None;
    }
    let mut r = [0u8; LEN];
    r[0] = 0x08;
    r[1] = cmd;
    r[3] = (addr >> 8) as u8;
    r[4] = addr as u8;
    r[5] = len;
    r[6..6 + data.len()].copy_from_slice(data);
    r[16] = checksum(&r);
    Some(r)
}

/// The answer to a GetEEPROM: success status, the echoed address and length, a valid checksum,
/// and `len` data bytes from report byte 6 on.
fn parse_eeprom(r: &[u8], addr: u16, len: u8) -> Option<Vec<u8>> {
    if r.len() < LEN || r[0] != 0x08 || r[1] != CMD_GET_EEPROM || r[2] != 0 {
        return None;
    }
    if r[3] != (addr >> 8) as u8 || r[4] != addr as u8 || r[5] != len || r[16] != checksum(r) {
        return None;
    }
    let n = usize::from(len);
    (n <= 10 && r.len() >= 6 + n).then(|| r[6..6 + n].to_vec())
}

/// Reads `len` 1..=10 EEPROM bytes at `addr` (cmd 08).
fn eeprom_read(d: &HidDev, addr: u16, len: u8) -> Option<Vec<u8>> {
    let frame = eeprom_frame(CMD_GET_EEPROM, addr, len, &vec![0u8; usize::from(len)])?;
    d.flush();
    if !d.write(&frame) {
        return None;
    }
    let end = Deadline::in_ms(REPLY_MS);
    while !end.passed() {
        if let Some(v) = d.read(end.left_ms()).and_then(|r| parse_eeprom(&r, addr, len)) {
            return Some(v);
        }
    }
    None
}

/// Writes 1..=10 EEPROM bytes at `addr` (cmd 07). The caller reads the state back to verify.
fn eeprom_write(d: &HidDev, addr: u16, data: &[u8]) -> bool {
    let Ok(len) = u8::try_from(data.len()) else { return false };
    if len == 0 || len > 10 {
        return false;
    }
    let Some(frame) = eeprom_frame(CMD_SET_EEPROM, addr, len, data) else { return false };
    d.flush();
    d.write(&frame)
}

/// Whether this product's DPI stages are read and written (see `DPI_PRODUCTS`).
pub fn has_dpi(vid: u16, pid: u16) -> bool {
    DPI_PRODUCTS.contains(&(vid, pid))
}

/// Decodes one on-board DPI triplet of a PAW3950 Ultra as ATK HUB's `ka` does, into (X, Y) DPI.
/// The high bits of each value sit in the dpiEx byte (bits 2..4 for X, 6..8 for Y); the rest
/// select the 10 DPI / 50 DPI base and the doubled step.
fn decode_dpi(x: u8, y: u8, ex: u8) -> Option<(u16, u16)> {
    let axis = |raw: u8, hi: u32, wide: bool, double: bool| -> u32 {
        let v = u32::from(raw) | (((u32::from(ex) >> hi) & 0x03) << 8);
        let v = if wide { v * 50 + 10050 } else { (v + 1) * 10 };
        if double { v * 2 } else { v }
    };
    let fx = axis(x, 2, ex & 0x02 != 0, ex & 0x01 != 0);
    let fy = axis(y, 6, ex & 0x20 != 0, ex & 0x10 != 0);
    ((100..=60000).contains(&fx) && (100..=60000).contains(&fy)).then(|| (fx as u16, fy as u16))
}

/// The inverse of `decode_dpi` for one value (X = Y), matching ATK HUB's `Ba` (`Ia`) encoding.
fn encode_dpi(value: u16) -> (u8, u8, u8) {
    let v = i64::from(value);
    let high = v > 10000;
    let base = if !high {
        v / 10 - 1
    } else if v <= 30000 {
        (v - 10050) / 50
    } else {
        (v / 2 - 10050) / 50
    };
    let base = base.max(0) as u32;
    let byte = (base & 0xFF) as u8;
    let hi = ((base >> 8) & 0x03) as u8;
    let mut ex = (hi << 2) | (hi << 6);
    if high {
        ex |= 0x02 | 0x20;
        if v > 30000 {
            ex |= 0x01 | 0x10;
        }
    }
    (byte, byte, ex)
}

/// Rounds a requested DPI to a value the PAW3950 Ultra triplet can hold (multiple of 10 below
/// 10 000, of 50 up to 30 000 and of 100 above).
fn snap_dpi(value: u16) -> u16 {
    let v = i64::from(value);
    let (base, step) = if v <= 10000 {
        (0, 10)
    } else if v <= 30000 {
        (10050, 50)
    } else {
        (20100, 100)
    };
    let n = (v - base + step / 2).div_euclid(step);
    (base + n * step).clamp(100, 42000) as u16
}

/// Turns the raw replies into the stages: `total` and `level` are (value, crc) pairs; `blocks`
/// are the four 8-byte blocks of two (x, y, ex, crc) triplets each.
fn parse_dpi(total: &[u8], level: &[u8], blocks: &[Vec<u8>; 4]) -> Option<DpiState> {
    if total.len() < 2 || level.len() < 2 {
        return None;
    }
    if total[1] != 0x55u8.wrapping_sub(total[0]) || level[1] != 0x55u8.wrapping_sub(level[0]) {
        return None;
    }
    let count = usize::from(total[0]);
    let active = usize::from(level[0]);
    if count == 0 || count > 8 || active >= count {
        return None;
    }
    let mut stages = Vec::with_capacity(8);
    for b in blocks {
        if b.len() != 8 {
            return None;
        }
        for c in b.chunks_exact(4) {
            let (x, y, ex, crc) = (c[0], c[1], c[2], c[3]);
            if crc != 0x55u8.wrapping_sub(x).wrapping_sub(y).wrapping_sub(ex) {
                return None;
            }
            let (dx, _dy) = decode_dpi(x, y, ex)?;
            stages.push((0, dx));
        }
    }
    stages.truncate(count);
    Some(DpiState { active, stages })
}

/// Reads the stage count, the stage in use and the stage table: six GetEEPROM frames.
pub fn read_dpi(d: &HidDev) -> Option<DpiState> {
    let total = eeprom_read(d, ADDR_DPI_TOTAL, 2)?;
    let level = eeprom_read(d, ADDR_DPI_LEVEL, 2)?;
    let mut blocks = Vec::with_capacity(4);
    for addr in ADDR_DPI_BLOCKS {
        blocks.push(eeprom_read(d, addr, 8)?);
    }
    let blocks: [Vec<u8>; 4] = blocks.try_into().ok()?;
    parse_dpi(&total, &level, &blocks)
}

/// Finds the report-8 collection of `vid:pid` and opens it (the cable's is on another interface).
fn open_dpi(vid: u16, pid: u16) -> Option<HidDev> {
    for c in hid::enum_hid() {
        let is_report_8 = usize::from(c.in_len()) == LEN && usize::from(c.out_len()) == LEN;
        if c.vid == vid && c.pid == pid && c.page() == 0xFF02 && c.usage() == 0x0002 && is_report_8 {
            if let Some(d) = HidDev::open(&c) {
                return Some(d);
            }
        }
    }
    None
}

/// Switches to `slot` (left click on the card's chip): rewrites the 10-byte config block at
/// address 0 with the active stage changed, then returns the state read back.
pub fn set_dpi_stage(vid: u16, pid: u16, slot: usize) -> Option<DpiState> {
    if !has_dpi(vid, pid) || slot > 7 {
        return None;
    }
    let d = open_dpi(vid, pid)?;
    let mut cfg = eeprom_read(&d, 0, 10)?;
    let count_ok = cfg.len() == 10 && cfg[3] == 0x55u8.wrapping_sub(cfg[2]);
    if !count_ok || slot >= usize::from(cfg[2]) {
        return None;
    }
    cfg[4] = slot as u8;
    cfg[5] = 0x55u8.wrapping_sub(cfg[4]);
    eeprom_write(&d, 0, &cfg);
    let st = read_dpi(&d)?;
    (st.active == slot).then_some(st)
}

/// Changes the DPI of `slot` (right click, Modify DPI): rewrites that stage's 8-byte block and
/// returns the state read back; None when the mouse does not report the value afterwards.
pub fn set_dpi_value(vid: u16, pid: u16, slot: usize, value: u16) -> Option<DpiState> {
    if !has_dpi(vid, pid) || slot > 7 {
        return None;
    }
    let value = snap_dpi(value);
    let d = open_dpi(vid, pid)?;
    let addr = *ADDR_DPI_BLOCKS.get(slot / 2)?;
    let mut block = eeprom_read(&d, addr, 8)?;
    if block.len() != 8 {
        return None;
    }
    let at = (slot % 2) * 4;
    let (x, y, ex) = encode_dpi(value);
    block[at] = x;
    block[at + 1] = y;
    block[at + 2] = ex;
    block[at + 3] = 0x55u8.wrapping_sub(x).wrapping_sub(y).wrapping_sub(ex);
    eeprom_write(&d, addr, &block);
    let st = read_dpi(&d)?;
    (st.stages.get(slot).map(|s| s.1) == Some(value)).then_some(st)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reply(bytes: &[u8]) -> Vec<u8> {
        let mut f = vec![0u8; 17];
        f[..bytes.len()].copy_from_slice(bytes);
        f[16] = checksum(&f);
        f
    }

    #[test]
    fn dpi_frames_replies() {
        // Frames measured on 373B:11D9 (ATK X1 Ultimate 2.0): GetEEPROM of the stage count.
        let r = eeprom_frame(CMD_GET_EEPROM, ADDR_DPI_TOTAL, 2, &[0, 0]).unwrap();
        assert_eq!(&r[..6], &[0x08, 0x08, 0, 0, 2, 2]);
        assert_eq!(r[16], 0x41);
        assert_eq!(eeprom_frame(CMD_GET_EEPROM, ADDR_DPI_LEVEL, 2, &[0, 0]).unwrap()[16], 0x3F);
        assert_eq!(eeprom_frame(CMD_GET_EEPROM, ADDR_DPI_BLOCKS[0], 8, &[0; 8]).unwrap()[16], 0x31);
        assert!(eeprom_frame(CMD_GET_EEPROM, 0, 11, &[0; 11]).is_none());
        assert!(eeprom_frame(CMD_GET_EEPROM, 0, 2, &[0; 1]).is_none());

        // Replies measured on the same mouse.
        let total = reply(&[0x08, 0x08, 0, 0, 2, 2, 0x02, 0x53]);
        assert_eq!(parse_eeprom(&total, ADDR_DPI_TOTAL, 2), Some(vec![0x02, 0x53]));
        let level = reply(&[0x08, 0x08, 0, 0, 4, 2, 0x01, 0x54]);
        assert_eq!(parse_eeprom(&level, ADDR_DPI_LEVEL, 2), Some(vec![0x01, 0x54]));
        // The same reply asked at another address, or with a bad checksum, is not an answer.
        assert_eq!(parse_eeprom(&level, ADDR_DPI_TOTAL, 2), None);
        let mut bad = reply(&[0x08, 0x08, 0, 0, 4, 2, 0x01, 0x54]);
        bad[16] ^= 1;
        assert_eq!(parse_eeprom(&bad, ADDR_DPI_LEVEL, 2), None);
        let block = reply(&[0x08, 0x08, 0, 0, 12, 8, 0x4f, 0x4f, 0x00, 0xb7, 0x9f, 0x9f, 0x00, 0x17]);
        assert_eq!(parse_eeprom(&block, ADDR_DPI_BLOCKS[0], 8).map(|b| b.len()), Some(8));
        assert_eq!(parse_eeprom(&block, ADDR_DPI_BLOCKS[0], 2), None); // length not echoed
    }

    #[test]
    fn dpi_decode_and_encode() {
        assert_eq!(decode_dpi(0x4f, 0x4f, 0x00), Some((800, 800)));
        assert_eq!(decode_dpi(0x9f, 0x9f, 0x00), Some((1600, 1600)));
        assert_eq!(decode_dpi(0x2b, 0x2b, 0x44), Some((3000, 3000)));
        assert_eq!(decode_dpi(0x27, 0x27, 0x00), Some((400, 400)));
        assert_eq!(decode_dpi(0x3f, 0x3f, 0x44), Some((3200, 3200)));
        assert_eq!(decode_dpi(0, 0, 0), None); // 10 DPI: below the range a mouse reports
        for v in [100u16, 400, 800, 1600, 3000, 3200, 10000, 16000, 30000, 42000] {
            let (x, y, ex) = encode_dpi(v);
            assert_eq!(decode_dpi(x, y, ex), Some((v, v)), "round trip {v}");
        }
        assert_eq!(snap_dpi(105), 110);
        assert_eq!(snap_dpi(16085), 16100);
        assert_eq!(snap_dpi(42050), 42000);
    }

    #[test]
    fn dpi_state_from_measured_replies() {
        // 4 blocks of two stages measured on the mouse: 800, 1600, 3000, 400, then 3200 x4; the
        // mouse says 2 stages in use with stage 1 (1600) active.
        let blocks: [Vec<u8>; 4] = [
            vec![0x4f, 0x4f, 0x00, 0xb7, 0x9f, 0x9f, 0x00, 0x17],
            vec![0x2b, 0x2b, 0x44, 0xbb, 0x27, 0x27, 0x00, 0x07],
            vec![0x3f, 0x3f, 0x44, 0x93, 0x3f, 0x3f, 0x44, 0x93],
            vec![0x3f, 0x3f, 0x44, 0x93, 0x3f, 0x3f, 0x44, 0x93],
        ];
        let st = parse_dpi(&[0x02, 0x53], &[0x01, 0x54], &blocks).unwrap();
        assert_eq!(st.active, 1);
        assert_eq!(st.stages, vec![(0, 800), (0, 1600)]);

        // A bad stage crc, a wrong count or a level outside it leaves no state.
        let mut bad = blocks.clone();
        bad[0][3] ^= 1;
        assert_eq!(parse_dpi(&[0x02, 0x53], &[0x01, 0x54], &bad), None);
        assert_eq!(parse_dpi(&[0x09, 0x4c], &[0x01, 0x54], &blocks), None);
        assert_eq!(parse_dpi(&[0x02, 0x53], &[0x02, 0x53], &blocks), None);
        assert_eq!(parse_dpi(&[0x02, 0x00], &[0x01, 0x54], &blocks), None);
        assert_eq!(parse_dpi(&[0x00, 0x55], &[0x00, 0x55], &blocks), None);
    }

    #[test]
    fn dpi_products_only_known_ids() {
        assert!(has_dpi(0x373B, 0x11D9));
        assert!(has_dpi(0x373B, 0x11B6));
        assert!(!has_dpi(0x373B, 0x111A));
        assert!(!has_dpi(0x3554, 0xF5F7));
    }
}

