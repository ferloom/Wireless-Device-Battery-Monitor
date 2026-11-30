//! AWPRO H Wireless Chat headset on its 2.4 GHz dongle (413C:A529).
//! Uses the vendor HID channel: FF13:0001, 62-byte HID report buffers.
use crate::device::{DeviceKind, DeviceStatus, PollContext};
use crate::hid::{HidColl, HidDev};
use crate::util::{Deadline, sleep_ms};

const VID: u16 = 0x413C;
const PID: u16 = 0xA529;
const ATTEMPTS: usize = 3;
const ATTEMPT_MS: u64 = 180;

/// `(level, charging)` from a valid reply.
pub fn parse(r: &[u8]) -> Option<(i32, bool)> {
    if r.len() < 12
        || r[..4] != [0x07, 0x00, 0x80, 0x0A]
        || r[6] == 0
        || r[6] > 100
        || (r[11] != 0 && r[11] != r[6])
    {
        return None;
    }
    Some((i32::from(r[6]), r[7] == 1))
}

fn read(c: &HidColl) -> Option<(i32, bool)> {
    let d = HidDev::open(c)?;
    let mut request = vec![0u8; c.out_len() as usize];
    if request.len() < 14 {
        return None;
    }
    request[..3].copy_from_slice(&[0x06, 0xC0, 0x0A]);
    for _ in 0..ATTEMPTS {
        if let Some(v) = d.set_output_and_read(&request, 20).and_then(|r| parse(&r)) {
            return Some(v);
        }
        let end = Deadline::in_ms(ATTEMPT_MS);
        while !end.passed() {
            sleep_ms(15);
            if let Some(v) = d.get_input_report(0x07).and_then(|r| parse(&r)) {
                return Some(v);
            }
            if let Some(v) = d.get_input_report(0x08).and_then(|r| parse(&r)) {
                return Some(v);
            }
        }
    }
    None
}

pub fn poll(ctx: &mut PollContext) {
    if ctx.is_claimed(VID, PID) {
        return;
    }
    let colls = ctx.find(VID, PID, |c| {
        c.page() == 0xFF13
            && c.usage() == 0x0001
            && c.in_len() >= 61
            && c.out_len() >= 61
    });
    if colls.is_empty() {
        return;
    }
    let Some((percent, charging)) = colls.iter().find_map(read) else {
        ctx.claim(VID, PID); // headset off: the app keeps the last level
        return;
    };
    let s = DeviceStatus {
        key: "awpro:h:a529".into(),
        name: "AWPRO H Wireless Chat".into(),
        kind: DeviceKind::Headset,
        via: "2.4 GHz dongle".into(),
        hw: Some((VID, PID)),
        grace_sec: 180,
        percent,
        charging,
        ..Default::default()
    };
    
    ctx.add(s, VID, PID);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn captured_reply() {
        let r = [0x07, 0x00, 0x80, 0x0A, 0x00, 0x00, 0x48, 0x00, 0x00, 0x48, 0x0F, 0x48];
        assert_eq!(parse(&r), Some((72, false)));
        let mut charged = r;
        charged[7] = 1;
        assert_eq!(parse(&charged), Some((72, true)));
        assert_eq!(parse(&[0x07, 0x00, 0x80, 0, 0, 0, 0, 0, 0, 0, 0, 0]), None);
        let mut mismatch = r;
        mismatch[11] = 50;
        assert_eq!(parse(&mismatch), None);
    }
}
