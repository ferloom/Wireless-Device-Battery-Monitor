//! State model for a future manual-device dialog. This module performs no HID I/O.
use crate::manual_discovery::Identity;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status { Idle, Testing, Reading(u8), Unsupported, Failed, Saving, Saved, Cancelled, RetestRequired }

/// The generation invalidates late worker replies after selection changes or cancellation.
pub struct Dialog<T> {
    pub device: Option<Identity>,
    pub brand: Option<String>,
    pub status: Status,
    generation: u64,
    token: Option<T>,
}
impl<T> Default for Dialog<T> {
    fn default() -> Self { Self { device: None, brand: None, status: Status::Idle, generation: 0, token: None } }
}
impl<T> Dialog<T> {
    fn invalidate(&mut self) { self.generation = self.generation.wrapping_add(1); self.token = None; }
    pub fn select_device(&mut self, device: Option<Identity>) { self.invalidate(); self.device = device; self.status = Status::Idle; }
    pub fn select_brand(&mut self, brand: Option<String>) { self.invalidate(); self.brand = brand; self.status = Status::Idle; }
    pub fn cancel(&mut self) { self.invalidate(); self.status = Status::Cancelled; }
    pub fn disconnected(&mut self) { self.invalidate(); self.status = Status::RetestRequired; }
    pub fn begin_test(&mut self) -> Option<u64> {
        self.invalidate();
        if self.device.is_none() || !crate::manual_standard::PROFILES.iter().any(|(id, _)| Some(*id) == self.brand.as_deref()) {
            self.status = Status::Unsupported; return None;
        }
        self.status = Status::Testing; Some(self.generation)
    }
    pub fn finish_test(&mut self, generation: u64, result: Result<(u8, T), Status>) {
        if generation != self.generation || self.status != Status::Testing { return; }
        match result {
            Ok((percent, token)) if percent <= 100 => { self.token = Some(token); self.status = Status::Reading(percent); }
            _ => { self.token = None; self.status = Status::Failed; }
        }
    }
    pub fn begin_save(&mut self) -> Option<(u64, T)> {
        if !matches!(self.status, Status::Reading(_)) { return None; }
        let token = self.token.take()?; self.status = Status::Saving; Some((self.generation, token))
    }
    pub fn finish_save(&mut self, generation: u64, success: bool) {
        if generation == self.generation && self.status == Status::Saving {
            self.status = if success { Status::Saved } else { Status::RetestRequired };
        }
    }
    pub fn can_confirm(&self) -> bool { matches!(self.status, Status::Reading(_)) && self.token.is_some() }
}

/// Parse only the exact v1 format. A parsed record is display data, never authorization.
pub fn parse_record(bytes: &[u8]) -> Option<Identity> {
    if bytes.len() > 16384 { return None; }
    let s = std::str::from_utf8(bytes).ok()?;
    let mut lines = s.split_terminator('\n');
    if !s.ends_with('\n') || lines.next()? != "batteryhub-manual-v1" || lines.next()? != "brand=mchose-g3-mouse-8k" { return None; }
    fn decode(s: &str) -> Option<String> {
        if s.is_empty() || s.len() % 2 != 0 || !s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) { return None; }
        let bytes: Option<Vec<u8>> = s.as_bytes().chunks_exact(2).map(|c| u8::from_str_radix(std::str::from_utf8(c).ok()?, 16).ok()).collect();
        let value = String::from_utf8(bytes?).ok()?;
        if value.chars().any(char::is_control) { return None; } Some(value)
    }
    let path = decode(lines.next()?.strip_prefix("path_utf8_hex=")?)?;
    let container = decode(lines.next()?.strip_prefix("container_utf8_hex=")?)?;
    fn id_field(line: &str, key: &str) -> Option<u16> {
        let raw = line.strip_prefix(key)?;
        let number = u16::from_str_radix(raw, 16).ok()?;
        (raw == format!("{number:04x}")).then_some(number)
    }
    let vid = id_field(lines.next()?, "vid=")?;
    let pid = id_field(lines.next()?, "pid=")?;
    if !crate::manual_mchose::supports_receiver(vid, pid) { return None; }
    let raw = lines.next()?.strip_prefix("interface=")?;
    let iface: i32 = raw.parse().ok()?;
    if iface < 0 || iface.to_string() != raw || lines.next()? != "usage=ff01:0001" || lines.next().is_some() { return None; }
    Some(Identity { path, container, vid, pid, iface, usage_page: 0xff01, usage_id: 1 })
}

#[cfg(test)]
mod tests {
    use super::*;
    fn id(path: &str) -> Identity { Identity { path: path.into(), container: "container".into(), vid: 0x0bda, pid: 0x4762, iface: 2, usage_page: 0xff01, usage_id: 1 } }
    fn ready() -> Dialog<()> { let mut d = Dialog::default(); d.select_device(Some(id("a"))); d.select_brand(Some("mchose-g3-mouse-8k".into())); d }
    #[test] fn changes_and_late_replies_revoke_confirmation() {
        let mut d = ready(); let g = d.begin_test().unwrap(); d.select_device(Some(id("b"))); d.finish_test(g, Ok((50, ()))); assert!(!d.can_confirm());
        let g = d.begin_test().unwrap(); d.finish_test(g, Ok((50, ()))); assert!(d.can_confirm()); d.select_brand(Some("other".into())); assert!(!d.can_confirm()); assert!(d.begin_test().is_none());
    }
    #[test] fn failure_cancel_disconnect_and_save_failure_require_retest() {
        let mut d = ready(); let g = d.begin_test().unwrap(); d.finish_test(g, Ok((20, ()))); let g = d.begin_test().unwrap(); d.finish_test(g, Err(Status::Failed)); assert!(!d.can_confirm());
        let g = d.begin_test().unwrap(); d.cancel(); d.finish_test(g, Ok((20, ()))); assert!(!d.can_confirm());
        let g = d.begin_test().unwrap(); d.finish_test(g, Ok((20, ()))); d.disconnected(); assert!(!d.can_confirm());
        let g = d.begin_test().unwrap(); d.finish_test(g, Ok((20, ()))); let (g, _) = d.begin_save().unwrap(); d.finish_save(g, false); assert_eq!(d.status, Status::RetestRequired); assert!(d.begin_save().is_none());
    }
    #[test] fn record_is_strict_and_does_not_confirm_same_vid_pid() {
        let record = b"batteryhub-manual-v1\nbrand=mchose-g3-mouse-8k\npath_utf8_hex=61\ncontainer_utf8_hex=636f6e7461696e6572\nvid=0bda\npid=4762\ninterface=2\nusage=ff01:0001\n";
        assert_eq!(parse_record(record), Some(id("a"))); let mut d: Dialog<()> = Dialog::default(); d.select_device(parse_record(record)); assert!(!d.can_confirm());
        for bad in [record[..record.len()-1].to_vec(), [record.as_slice(), b"extra=x\n"].concat(), String::from_utf8_lossy(record).replace("interface=2", "interface=02").into_bytes(), String::from_utf8_lossy(record).replace("path_utf8_hex=61", "path_utf8_hex=6A").into_bytes()] { assert!(parse_record(&bad).is_none()); }
        d.select_device(Some(id("b"))); assert!(!d.can_confirm());
    }
}
