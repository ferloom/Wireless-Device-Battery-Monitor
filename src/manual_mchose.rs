//! Explicitly confirmed G3 sessions retain their original handle; records alone never authorize I/O.
use crate::drivers::mchose::{self, Status};
use crate::hid::{self, HidColl, HidDev};
use crate::manual_discovery::{Identity, Snapshot};

#[derive(Debug, PartialEq, Eq)]
pub enum Outcome { Unsupported, Rejected(&'static str), Cancelled, Unavailable, InvalidReply, Asleep, Reading { percent: u8, charging: bool, cable: bool } }

/// The dedicated MCHOSE vendor id does not use a product-name allowlist in the automatic driver.
/// The shared Realtek receiver still has to pass its additional same-handle product check.
pub(crate) fn supports_receiver(vid: u16, pid: u16) -> bool {
    (vid == 0x5253 && pid != 0) || (vid, pid) == (0x0bda, 0x4762)
}

fn decode_for_receiver(id: &Identity, payload: &[u8]) -> Option<Status> {
    if payload.first() != Some(&0x11) || !supports_receiver(id.vid, id.pid) { return None; }
    if id.vid == 0x5253 { mchose::decode(payload) } else { mchose::decode_a5_ultra(payload) }
}

type Member = (String, u16, u16, i32, u16, u16, u16, u16, u16, u16, u16);
fn topology(snapshot: &Snapshot, id: &Identity) -> Option<(HidColl, Vec<Member>)> {
    if !snapshot.complete || id.path.is_empty() || id.container.is_empty() || id.iface < 0
        || !supports_receiver(id.vid, id.pid) || (id.usage_page, id.usage_id) != (0xff01, 1) { return None; }
    let mut found = None;
    let mut members = Vec::new();
    for i in &snapshot.interfaces {
        let c = &i.collection;
        if !i.container.as_deref().is_some_and(|x| x.eq_ignore_ascii_case(&id.container))
            || c.path.is_empty() || matches!(c.usage_page, 0 | 0x0d | 0x84 | 0x85) { return None; }
        if c.path.eq_ignore_ascii_case(&id.path) {
            if found.is_some() || (c.vid, c.pid, c.iface, c.usage_page, c.usage_id) != (id.vid, id.pid, id.iface, id.usage_page, id.usage_id)
                || c.feature_len < 65 { return None; }
            found = Some(c.clone());
        }
        members.push((c.path.to_ascii_lowercase(), c.vid, c.pid, c.iface, c.usage_page, c.usage_id, c.input_len, c.output_len, c.feature_len, c.n_input_value_caps, c.n_feature_value_caps));
    }
    members.sort();
    if members.windows(2).any(|w| w[0].0 == w[1].0) { return None; }
    Some((found?, members))
}

trait Io {
    type Handle;
    fn scan(&mut self, id: &Identity) -> Option<Snapshot>;
    fn open_verified(&mut self, c: &HidColl) -> Result<Self::Handle, &'static str>;
    fn still_verified(&mut self, handle: &Self::Handle) -> bool;
    fn exchange(&mut self, handle: &Self::Handle, len: usize) -> Option<Vec<u8>>;
}
struct WindowsIo;
impl Io for WindowsIo {
    type Handle = HidDev;
    fn scan(&mut self, id: &Identity) -> Option<Snapshot> { Some(hid::scoped::enumerate_selected(id).ok()?.into_snapshot()) }
    fn open_verified(&mut self, c: &HidColl) -> Result<HidDev, &'static str> {
        // Only the already documented G3 Mouse 8K identity is eligible. The
        // collection length is the Windows API buffer size, not protocol proof.
        if !supports_receiver(c.vid, c.pid) || (c.usage_page, c.usage_id) != (0xff01, 1)
            || !(65..=1024).contains(&c.feature_len) {
            return Err("接口不符合已知协议");
        }
        let h = HidDev::open_feature_only(c).ok_or("无法打开所选接口")?;
        h.validate_manual_mchose_handle()?;
        Ok(h)
    }
    fn still_verified(&mut self, h: &HidDev) -> bool { h.validate_manual_mchose_handle().is_ok() }
    fn exchange(&mut self, h: &HidDev, len: usize) -> Option<Vec<u8>> {
        if !h.set_feature(&mchose::request(0x11, len)) { return None; }
        crate::util::sleep_ms(120);
        h.get_feature(0x11)
    }
}

/// Confirmation token is only constructed by a successful reading and is bound to topology.
struct TestedInner<H> { id: Identity, members: Vec<Member>, handle: H }
pub struct Tested(TestedInner<HidDev>);
#[cfg(test)]
fn test_with<I: Io>(io: &mut I, id: &Identity, confirmed: bool) -> (Outcome, Option<TestedInner<I::Handle>>) {
    test_with_gate(io, id, confirmed, &std::sync::Mutex::new(false))
}
fn test_with_gate<I: Io>(io: &mut I, id: &Identity, confirmed: bool, cancelled: &std::sync::Mutex<bool>) -> (Outcome, Option<TestedInner<I::Handle>>) {
    if !confirmed || *cancelled.lock().unwrap_or_else(|e| e.into_inner()) { return (Outcome::Cancelled, None); }
    let Some(first) = io.scan(id) else { return (Outcome::Unavailable, None) };
    if !supports_receiver(id.vid, id.pid) { return (Outcome::Rejected("Receiver is not supported by this profile."), None); }
    if (id.usage_page, id.usage_id) != (0xff01, 1) { return (Outcome::Rejected("usage 不匹配"), None); }
    if first.interfaces.iter().any(|i| i.collection.path.eq_ignore_ascii_case(&id.path) && i.collection.feature_len < 65) { return (Outcome::Rejected("feature 长度不匹配"), None); }
    let Some((c, members)) = topology(&first, id) else { return (Outcome::Rejected("所选接口或容器拓扑不匹配"), None) };
    let h = match io.open_verified(&c) { Ok(h) => h, Err(reason) => return (Outcome::Rejected(reason), None) };
    let Some(second) = io.scan(id) else { return (Outcome::Unavailable, None) };
    if topology(&second, id).is_none_or(|(_, m)| m != members) || !io.still_verified(&h) { return (Outcome::Unavailable, None); }
    // Reserve the exchange under the close gate, but never hold it across a
    // driver call. Once reserved, closing cannot revoke this operation: the
    // worker may enter the driver just after the window has closed.
    let guard = cancelled.lock().unwrap_or_else(|e| e.into_inner());
    if *guard { return (Outcome::Cancelled, None); }
    drop(guard);
    let reply = io.exchange(&h, c.feature_len as usize);
    if *cancelled.lock().unwrap_or_else(|e| e.into_inner()) { return (Outcome::Cancelled, None); }
    let Some(reply) = reply else { return (Outcome::Unavailable, None) };
    // Decoder accepts any nonzero charge byte; this bounded adapter requires a known boolean.
    if reply.len() != c.feature_len as usize || reply.len() < 13 || (reply[12] ^ 0xff) > 1 { return (Outcome::InvalidReply, None); }
    let outcome = match decode_for_receiver(id, &reply) {
        Some(Status::Reading(level, charging, cable)) => Outcome::Reading { percent: level as u8, charging, cable },
        Some(Status::Asleep) => Outcome::Asleep,
        None => Outcome::InvalidReply,
    };
    if !matches!(outcome, Outcome::Reading { .. }) { return (outcome, None); }
    let Some(last) = io.scan(id) else { return (Outcome::Unavailable, None) };
    if topology(&last, id).is_none_or(|(_, m)| m != members) || !io.still_verified(&h) { return (Outcome::Unavailable, None); }
    (outcome, Some(TestedInner { id: id.clone(), members, handle: h }))
}
static DEVICE_IO: std::sync::Mutex<()> = std::sync::Mutex::new(());
pub fn test(id: &Identity) -> (Outcome, Option<Tested>) {
    use windows::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_YESNO, MB_DEFBUTTON2, MB_ICONWARNING, IDYES};
    let message = format!("接口: {}\n容器: {}\nVID:PID {:04X}:{:04X}, interface {}, usage {:04X}:{:04X}\n协议: G3 Mouse 8K。将执行一次 SetFeature（11 F9 后填充 FF，长度为接口 feature 缓冲长度），等待后执行一次 GetFeature(11)。已提交的调用无法撤回。继续？", id.path, id.container, id.vid, id.pid, id.iface, id.usage_page, id.usage_id);
    let confirmed = unsafe { MessageBoxW(None, &windows::core::HSTRING::from(message), &windows::core::HSTRING::from("确认设备测试"), MB_YESNO | MB_DEFBUTTON2 | MB_ICONWARNING) == IDYES };
    test_confirmed(id, confirmed, &std::sync::Mutex::new(false))
}

pub fn test_confirmed(id: &Identity, confirmed: bool, cancelled: &std::sync::Mutex<bool>) -> (Outcome, Option<Tested>) {
    let Ok(_io) = DEVICE_IO.try_lock() else { return (Outcome::Unavailable, None) };
    let (outcome, token) = test_with_gate(&mut WindowsIo, id, confirmed, cancelled);
    (outcome, token.map(Tested))
}

/// Revalidates after the user confirms. A saved binding never enables automatic polling.
pub fn save(tested: Tested, destination: &std::path::Path) -> std::io::Result<()> {
    save_with(&mut WindowsIo, tested.0, destination).map(|_| ())
}

fn save_with<I: Io>(io: &mut I, tested: TestedInner<I::Handle>, destination: &std::path::Path) -> std::io::Result<TestedInner<I::Handle>> {
    use std::io::{Error, ErrorKind};
    let snap = io.scan(&tested.id).ok_or_else(|| Error::new(ErrorKind::NotFound, "device unavailable"))?;
    let (_, members) = topology(&snap, &tested.id).ok_or_else(|| Error::new(ErrorKind::InvalidData, "identity changed"))?;
    if members != tested.members || !io.still_verified(&tested.handle) { return Err(Error::new(ErrorKind::InvalidData, "device changed")); }
    let snap = io.scan(&tested.id).ok_or_else(|| Error::new(ErrorKind::NotFound, "device unavailable"))?;
    if topology(&snap, &tested.id).is_none_or(|(_, m)| m != members) || !io.still_verified(&tested.handle) { return Err(Error::new(ErrorKind::InvalidData, "topology changed")); }
    // Hex encoding avoids ambiguous line delimiters in Windows device paths.
    let hex = |s: &str| s.as_bytes().iter().map(|b| format!("{b:02x}")).collect::<String>();
    let record = format!("batteryhub-manual-v1\nbrand=mchose-g3-mouse-8k\npath_utf8_hex={}\ncontainer_utf8_hex={}\nvid={:04x}\npid={:04x}\ninterface={}\nusage=ff01:0001\n", hex(&tested.id.path), hex(&tested.id.container), tested.id.vid, tested.id.pid, tested.id.iface);
    match atomic_create(destination, record.as_bytes()) {
        Ok(()) => {},
        Err(e) if e.kind() == ErrorKind::AlreadyExists && std::fs::metadata(destination).is_ok_and(|m| m.is_file() && m.len() <= 16384)
            && std::fs::read(destination).ok().and_then(|b| crate::manual_dialog::parse_record(&b)).as_ref().is_some_and(|id| same_identity(id, &tested.id)) => {},
        Err(e) => return Err(e),
    }
    Ok(tested)
}

fn same_identity(a: &Identity, b: &Identity) -> bool {
    a.path.eq_ignore_ascii_case(&b.path) && a.container.eq_ignore_ascii_case(&b.container)
        && (a.vid, a.pid, a.iface, a.usage_page, a.usage_id) == (b.vid, b.pid, b.iface, b.usage_page, b.usage_id)
}

// The poller owns at most one job and one worker. A stuck driver cannot block the
// main poll or create replacement threads; its handle remains owned until it returns.
struct PollState {
    sessions: Vec<TestedInner<HidDev>>,
    busy: bool,
    epoch: u64,
    ready: Option<(u64, std::time::Instant, Vec<crate::device::DeviceStatus>)>,
}
static ACTIVE: std::sync::Mutex<PollState> = std::sync::Mutex::new(PollState {
    sessions: Vec::new(), busy: false, epoch: 0, ready: None,
});
static SAVING: std::sync::Mutex<()> = std::sync::Mutex::new(());

pub fn save_and_activate(tested: Tested, destination: &std::path::Path, cancelled: &std::sync::Mutex<bool>) -> std::io::Result<()> {
    let _io = DEVICE_IO.try_lock().map_err(|_| std::io::Error::other("device reader busy; retest"))?;
    let _saving = SAVING.try_lock().map_err(|_| std::io::Error::other("another save is in progress"))?;
    if *cancelled.lock().unwrap_or_else(|e| e.into_inner()) { return Err(std::io::Error::other("cancelled")); }
    // All potentially blocking scans and file operations happen outside ACTIVE and the close gate.
    let tested = save_with(&mut WindowsIo, tested.0, destination)?;
    let mut active = ACTIVE.lock().unwrap_or_else(|e| e.into_inner());
    if active.busy { return Err(std::io::Error::other("record saved, but device reader busy; not activated; retest")); }
    let mut replaced = None;
    let mut tested = Some(tested);
    let result = publish_if_open(cancelled, || {
        active.epoch = active.epoch.wrapping_add(1);
        active.ready = None;
        replaced = replace_session(&mut active.sessions, tested.take().unwrap());
    });
    drop(active);
    drop(tested);
    drop(replaced); // close the old handle outside the shared state and close gate
    result
}

fn publish_if_open(cancelled: &std::sync::Mutex<bool>, publish: impl FnOnce()) -> std::io::Result<()> {
    let cancelled = cancelled.lock().unwrap_or_else(|e| e.into_inner());
    if *cancelled {
        drop(cancelled);
        return Err(std::io::Error::other("record saved, but window closed; not activated; retest"));
    }
    publish();
    Ok(())
}

fn replace_session<H>(active: &mut Vec<TestedInner<H>>, tested: TestedInner<H>) -> Option<TestedInner<H>> {
    let removed = active.iter().position(|x| x.id.path.eq_ignore_ascii_case(&tested.id.path) || x.id.container.eq_ignore_ascii_case(&tested.id.container)).map(|i| active.remove(i));
    active.push(tested);
    removed
}

fn read_active<I: Io>(io: &mut I, session: &TestedInner<I::Handle>) -> Option<(u8, bool, bool)> {
    let snap = io.scan(&session.id)?;
    let (c, members) = topology(&snap, &session.id)?;
    if members != session.members || !io.still_verified(&session.handle) { return None; }
    let reply = io.exchange(&session.handle, c.feature_len as usize)?;
    if reply.len() != c.feature_len as usize || reply.len() < 13 || (reply[12] ^ 0xff) > 1 { return None; }
    let Status::Reading(level, charging, cable) = decode_for_receiver(&session.id, &reply)? else { return None };
    let after = io.scan(&session.id)?;
    if topology(&after, &session.id).is_none_or(|(_, m)| m != session.members) || !io.still_verified(&session.handle) { return None; }
    Some((level as u8, charging, cable))
}

/// Records are untrusted display hints, never permission to open a device.
pub fn saved_records() -> Vec<(std::path::PathBuf, Identity)> {
    let Some(base) = std::env::var_os("LOCALAPPDATA") else { return Vec::new() };
    let dir = std::path::PathBuf::from(base).join("BatteryHub").join("manual-bindings");
    let Ok(entries) = std::fs::read_dir(dir) else { return Vec::new() };
    entries.take(256).flatten().filter(|entry| {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        name.starts_with("binding-") && name.ends_with(".txt")
    }).filter_map(|entry| {
        let path = entry.path();
        let meta = entry.metadata().ok()?;
        if !meta.is_file() || meta.len() > 16384 { return None; }
        let id = crate::manual_dialog::parse_record(&std::fs::read(&path).ok()?)?;
        Some((path, id))
    }).collect()
}

/// Saving must fail closed if the binding directory cannot be fully inspected.
pub fn saved_records_checked() -> std::io::Result<Vec<(std::path::PathBuf, Identity)>> {
    use std::io::{Error, ErrorKind};
    let base = std::env::var_os("LOCALAPPDATA").ok_or_else(|| Error::new(ErrorKind::NotFound, "LOCALAPPDATA unavailable"))?;
    let dir = std::path::PathBuf::from(base).join("BatteryHub").join("manual-bindings");
    let mut records = Vec::new();
    for (index, entry) in std::fs::read_dir(dir)?.enumerate() {
        if index >= 256 { return Err(Error::new(ErrorKind::InvalidData, "too many binding directory entries")); }
        let entry = entry?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if !name.starts_with("binding-") || !name.ends_with(".txt") { continue; }
        let path = entry.path();
        let meta = entry.metadata()?;
        if !meta.is_file() || meta.len() > 16384 { return Err(Error::new(ErrorKind::InvalidData, "invalid binding file")); }
        let id = crate::manual_dialog::parse_record(&std::fs::read(&path)?).ok_or_else(|| Error::new(ErrorKind::InvalidData, "invalid binding record"))?;
        records.push((path, id));
    }
    Ok(records)
}

/// The automatic driver must not query the shared ID while a manual job is in flight.
pub(crate) fn try_shared_auto() -> Option<std::sync::MutexGuard<'static, ()>> {
    if ACTIVE.lock().unwrap_or_else(|e| e.into_inner()).busy { return None; }
    DEVICE_IO.try_lock().ok()
}

fn automatic_containers(out: &[crate::device::DeviceStatus]) -> std::collections::BTreeSet<String> {
    out.iter().filter(|s| s.hw.is_some_and(|(vid, pid)| supports_receiver(vid, pid)) && s.percent >= 0)
        .filter_map(|s| s.manual_hid_container.as_deref())
        .map(str::to_ascii_lowercase).collect()
}

fn is_covered(automatic: &std::collections::BTreeSet<String>, container: &str) -> bool {
    automatic.contains(&container.to_ascii_lowercase())
}

/// The taskbar registers its window; the worker only posts a wake-up, never a reading pointer.
pub const WM_MANUAL_READY: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP + 34;
static NOTIFY_WINDOW: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);
pub fn set_notify_window(hwnd: windows::Win32::Foundation::HWND) {
    NOTIFY_WINDOW.store(hwnd.0 as isize, std::sync::atomic::Ordering::Release);
}
fn notify_ready() {
    use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
    let hwnd = NOTIFY_WINDOW.load(std::sync::atomic::Ordering::Acquire);
    if hwnd != 0 {
        let _ = unsafe { windows::Win32::UI::WindowsAndMessaging::PostMessageW(Some(HWND(hwnd as *mut std::ffi::c_void)), WM_MANUAL_READY, WPARAM(0), LPARAM(0)) };
    }
}

fn run_jobs<T>(rx: std::sync::mpsc::Receiver<T>, mut job: impl FnMut(T)) {
    while let Ok(value) = rx.recv() { job(value); }
}

fn publishable(job_epoch: u64, current_epoch: u64, age: std::time::Duration) -> bool {
    job_epoch == current_epoch && age <= std::time::Duration::from_secs(30)
}

// Only one outstanding job, including a blocked job; no queued duplicate poll.
fn submit_job<T>(busy: &mut bool, tx: &std::sync::mpsc::SyncSender<T>, job: T) -> Result<(), T> {
    if *busy { return Err(job); }
    *busy = true;
    match tx.try_send(job) {
        Ok(()) => Ok(()),
        Err(std::sync::mpsc::TrySendError::Full(job) | std::sync::mpsc::TrySendError::Disconnected(job)) => {
            *busy = false;
            Err(job)
        }
    }
}

type PollJob = (u64, Vec<TestedInner<HidDev>>, std::collections::BTreeSet<String>);
fn poll_worker(rx: std::sync::mpsc::Receiver<PollJob>) {
    run_jobs(rx, |(epoch, mut sessions, automatic)| {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let mut readings = Vec::new();
        let io = DEVICE_IO.try_lock();
        if io.is_ok() { sessions.retain(|session| {
            if is_covered(&automatic, &session.id.container) { return true; }
            let Some((percent, charging, cable)) = read_active(&mut WindowsIo, session) else { return false };
            let key = format!("manual:g3:{}", session.id.path.to_ascii_lowercase().as_bytes().iter().map(|b| format!("{b:02x}")).collect::<String>());
            let mut status = crate::device::DeviceStatus {
                key, name: "MCHOSE mouse (manual)".into(),
                kind: crate::device::DeviceKind::Mouse, percent: i32::from(percent), charging,
                manual_hid_container: Some(session.id.container.clone()),
                via: if cable { "USB cable" } else { "2.4 GHz receiver" }.into(),
                detail: "Confirmed for this session; reconnect requires a new test".into(),
                ..Default::default()
            };
            status.stamp_measurement();
            readings.push(status);
            true
        }); }
        drop(io);
        let mut state = ACTIVE.lock().unwrap_or_else(|e| e.into_inner());
        state.sessions = sessions;
        state.busy = false;
        let completed = std::time::Instant::now();
        let ready = publishable(epoch, state.epoch, std::time::Duration::ZERO);
        if ready { state.ready = Some((epoch, completed, readings)); }
        drop(state);
        if ready { notify_ready(); }
        }));
        if result.is_err() {
            let mut state = ACTIVE.lock().unwrap_or_else(|e| e.into_inner());
            state.busy = false;
            state.epoch = state.epoch.wrapping_add(1);
            state.ready = None;
            drop(state);
            notify_ready();
        }
    });
}

fn worker() -> &'static std::sync::mpsc::SyncSender<PollJob> {
    static WORKER: std::sync::OnceLock<std::sync::mpsc::SyncSender<PollJob>> = std::sync::OnceLock::new();
    WORKER.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        std::thread::spawn(move || poll_worker(rx));
        tx
    })
}

/// Prefer automatic results only for the exact same physical receiver.
/// Two devices sharing a USB product ID must not hide one another.
pub fn append_active(out: &mut Vec<crate::device::DeviceStatus>) {
    let automatic = automatic_containers(out);
    let mut state = ACTIVE.lock().unwrap_or_else(|e| e.into_inner());
    let completed = state.ready.is_some();
    if let Some((epoch, at, readings)) = state.ready.take() {
        if publishable(epoch, state.epoch, at.elapsed()) {
            out.extend(readings.into_iter().filter(|s| s.manual_hid_container.as_deref().is_some_and(|id| !is_covered(&automatic, id))));
        }
    }
    if !completed && !state.busy && state.sessions.iter().any(|s| !is_covered(&automatic, &s.id.container)) {
        let sessions = std::mem::take(&mut state.sessions);
        let epoch = state.epoch;
        if let Err((_, sessions, _)) = submit_job(&mut state.busy, worker(), (epoch, sessions, automatic)) {
            state.sessions = sessions;
        }
    }
}

// Publish only after the entire record has been written and flushed. A hard link is an
// atomic create-if-absent operation on the same volume; unsupported filesystems fail closed.
pub(crate) fn atomic_create(destination: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let parent = destination.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(std::path::Path::new("."));
    let (temp, mut file) = loop {
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = parent.join(format!(".batteryhub-manual-{}-{n}.tmp", std::process::id()));
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(file) => break (path, file),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    };
    let result = write_then_publish(&mut file, bytes, |f| f.sync_all(), || std::fs::hard_link(&temp, destination));
    drop(file);
    // A cleanup error can leave an unpublished or redundant temp file, never a partial binding.
    let _ = std::fs::remove_file(temp);
    result
}

fn write_then_publish<W: std::io::Write>(writer: &mut W, bytes: &[u8], sync: impl FnOnce(&mut W) -> std::io::Result<()>, publish: impl FnOnce() -> std::io::Result<()>) -> std::io::Result<()> {
    writer.write_all(bytes)?;
    sync(writer)?;
    publish()
}

#[cfg(test)]
mod tests {
    #[test]
    fn windows_manual_open_rejects_unsupported_before_open() {
        use super::Io;
        let result = super::WindowsIo.open_verified(&crate::hid::HidColl::default());
        assert!(matches!(result, Err("接口不符合已知协议")));
    }
    use super::*;
    use crate::manual_discovery::Interface;
    use std::collections::VecDeque;
    #[test]
    fn saved_identity_ignores_only_path_and_container_case() {
        let a = id();
        let mut b = id();
        b.path = b.path.to_ascii_uppercase();
        b.container = b.container.to_ascii_uppercase();
        assert!(same_identity(&a, &b));
        b.iface += 1;
        assert!(!same_identity(&a, &b));
    }
    fn id() -> Identity { Identity { path: "selected".into(), container: "one".into(), vid: 0x0bda, pid: 0x4762, iface: 2, usage_page: 0xff01, usage_id: 1 } }
    fn snap() -> Snapshot { let i = id(); Snapshot { complete: true, interfaces: vec![Interface { container: Some(i.container), collection: HidColl { path: i.path, vid: i.vid, pid: i.pid, iface: i.iface, usage_page: i.usage_page, usage_id: i.usage_id, feature_len: 65, ..Default::default() } }] } }
    fn reply() -> Vec<u8> { let mut r = vec![0x11, 0xf9]; r.extend([1, 0, 0x62, 0x47, 0, 0, 0, 0, 9, 70, 1].map(|v| v ^ 0xff)); r.resize(65, 0xff); r }
    struct Fake { scans: VecDeque<Option<Snapshot>>, verified: bool, checks: VecDeque<bool>, response: Option<Vec<u8>>, opened: Vec<String>, calls: usize }
    impl Io for Fake {
        type Handle = ();
        fn scan(&mut self, _: &Identity) -> Option<Snapshot> { self.scans.pop_front().flatten() }
        fn open_verified(&mut self, c: &HidColl) -> Result<(), &'static str> { self.opened.push(c.path.clone()); self.verified.then_some(()).ok_or("report ID 0x11 或句柄校验失败") }
        fn still_verified(&mut self, _: &()) -> bool { self.checks.pop_front().unwrap_or(self.verified) }
        fn exchange(&mut self, _: &(), _: usize) -> Option<Vec<u8>> { self.calls += 1; self.response.clone() }
    }
    fn fake() -> Fake { Fake { scans: [Some(snap()), Some(snap()), Some(snap())].into(), verified: true, checks: VecDeque::new(), response: Some(reply()), opened: vec![], calls: 0 } }
    #[test]
    fn blocked_worker_is_bounded_and_serial() {
        use std::sync::{Arc, atomic::{AtomicUsize, Ordering}, mpsc};
        use std::time::Duration;
        let (tx, rx) = mpsc::sync_channel(1);
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let count = Arc::new(AtomicUsize::new(0));
        let worker_count = count.clone();
        let thread = std::thread::spawn(move || run_jobs(rx, |n| {
            worker_count.fetch_add(1, Ordering::SeqCst);
            entered_tx.send(n).unwrap();
            if n == 1 { release_rx.recv_timeout(Duration::from_secs(5)).unwrap(); }
        }));
        let mut busy = false;
        submit_job(&mut busy, &tx, 1).unwrap();
        assert_eq!(entered_rx.recv_timeout(Duration::from_secs(2)).unwrap(), 1);
        for _ in 0..100 { assert_eq!(submit_job(&mut busy, &tx, 2), Err(2)); }
        assert_eq!(count.load(Ordering::SeqCst), 1);
        release_tx.send(()).unwrap();
        busy = false; // the actual worker clears this only after it returns
        submit_job(&mut busy, &tx, 2).unwrap();
        assert_eq!(entered_rx.recv_timeout(Duration::from_secs(2)).unwrap(), 2);
        drop(tx);
        thread.join().unwrap();
        assert_eq!(count.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn late_or_revoked_readings_are_discarded() {
        use std::time::Duration;
        assert!(publishable(4, 4, Duration::from_secs(30)));
        assert!(!publishable(4, 5, Duration::ZERO));
        assert!(!publishable(4, 4, Duration::from_secs(31)));
    }

    #[test]
    fn close_wins_before_publication_and_waits_for_publication_in_progress() {
        use std::sync::{Arc, Mutex, mpsc};
        let gate = Arc::new(Mutex::new(false));
        *gate.lock().unwrap() = true;
        assert!(publish_if_open(&gate, || panic!("published after close")).is_err());
        *gate.lock().unwrap() = false;
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let worker_gate = gate.clone();
        let worker = std::thread::spawn(move || publish_if_open(&worker_gate, || {
            entered_tx.send(()).unwrap(); release_rx.recv().unwrap();
        }).unwrap());
        entered_rx.recv().unwrap();
        assert!(gate.try_lock().is_err());
        release_tx.send(()).unwrap();
        worker.join().unwrap();
        *gate.lock().unwrap() = true;
        assert!(publish_if_open(&gate, || panic!("late publication")).is_err());
    }

    #[test]
    fn close_during_identification_or_before_exchange_prevents_send() {
        use std::sync::Mutex;
        struct CloseBeforeSend<'a> { fake: Fake, gate: &'a Mutex<bool> }
        impl Io for CloseBeforeSend<'_> {
            type Handle = ();
            fn scan(&mut self, id: &Identity) -> Option<Snapshot> { self.fake.scan(id) }
            fn open_verified(&mut self, c: &HidColl) -> Result<(), &'static str> { self.fake.open_verified(c) }
            fn still_verified(&mut self, _: &()) -> bool { *self.gate.lock().unwrap() = true; true }
            fn exchange(&mut self, _: &(), _: usize) -> Option<Vec<u8>> { panic!("exchange after close") }
        }
        let gate = Mutex::new(true);
        let mut f = fake();
        assert_eq!(test_with_gate(&mut f, &id(), true, &gate).0, Outcome::Cancelled);
        assert!(f.opened.is_empty());
        *gate.lock().unwrap() = false;
        let mut f = CloseBeforeSend { fake: fake(), gate: &gate };
        assert_eq!(test_with_gate(&mut f, &id(), true, &gate).0, Outcome::Cancelled);
        assert_eq!(f.fake.calls, 0);
    }

    #[test]
    fn close_does_not_wait_for_started_exchange_and_discards_result() {
        use std::sync::{Arc, Mutex, mpsc};
        struct Blocking { fake: Fake, entered: mpsc::Sender<()>, release: mpsc::Receiver<()> }
        impl Io for Blocking {
            type Handle = ();
            fn scan(&mut self, id: &Identity) -> Option<Snapshot> { self.fake.scan(id) }
            fn open_verified(&mut self, c: &HidColl) -> Result<(), &'static str> { self.fake.open_verified(c) }
            fn still_verified(&mut self, h: &()) -> bool { self.fake.still_verified(h) }
            fn exchange(&mut self, h: &(), len: usize) -> Option<Vec<u8>> {
                self.entered.send(()).unwrap();
                self.release.recv().unwrap();
                self.fake.exchange(h, len)
            }
        }
        let gate = Arc::new(Mutex::new(false));
        let worker_gate = gate.clone();
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            let mut io = Blocking { fake: fake(), entered: entered_tx, release: release_rx };
            test_with_gate(&mut io, &id(), true, &worker_gate)
        });
        entered_rx.recv().unwrap();
        *gate.try_lock().expect("driver must not hold close gate") = true;
        release_tx.send(()).unwrap();
        assert_eq!(worker.join().unwrap().0, Outcome::Cancelled);
        let mut f = fake();
        assert_eq!(test_with_gate(&mut f, &id(), true, &gate).0, Outcome::Cancelled);
        assert_eq!(f.calls, 0);
    }

    #[test]
    fn confirmation_and_descriptor_gates_are_single_interface() {
        let mut f = fake();
        assert_eq!(test_with(&mut f, &id(), false).0, Outcome::Cancelled);
        assert_eq!(f.calls, 0); assert!(f.opened.is_empty());
        for n in 0..3 {
            let mut f = fake(); let mut chosen = id();
            match n { 0 => chosen.usage_id = 2, 1 => f.scans[0].as_mut().unwrap().interfaces[0].collection.feature_len = 64, _ => f.verified = false }
            assert!(test_with(&mut f, &chosen, true).1.is_none());
            assert_eq!(f.calls, 0); assert!(f.opened.len() <= 1);
        }
        // Product name is not an input to the manual verifier.
        let mut f = fake(); assert!(test_with(&mut f, &id(), true).1.is_some()); assert_eq!(f.calls, 1);
    }
    #[test]
    fn only_selected_and_validated() {
        let mut f = fake(); let (o, t) = test_with(&mut f, &id(), true);
        assert_eq!(o, Outcome::Reading { percent: 70, charging: true, cable: false }); assert!(t.is_some());
        assert_eq!(f.opened, ["selected"]); assert_eq!(f.calls, 1);
        for n in 0..3 { let mut f = fake(); let mut i = id(); match n { 0 => i.vid = 1, 1 => i.pid = 1, _ => f.verified = false }; assert!(test_with(&mut f, &i, true).1.is_none()); assert_eq!(f.calls, 0); }

    }
    #[test]
    fn bad_reply_and_disconnection_never_confirm() {
        for n in 0..6 { let mut f = fake(); match n { 0 => f.response = None, 1 => f.response = Some(vec![0x11]), 2 => f.response.as_mut().unwrap()[0] = 0x12, 3 => f.response.as_mut().unwrap()[12] = 0xfd, 4 => f.response.as_mut().unwrap()[11] = 101 ^ 0xff, _ => f.scans[0] = None }; assert!(test_with(&mut f, &id(), true).1.is_none()); }
    }
    #[test]
    fn topology_switches_and_same_vid_pid_fail_closed() {
        for step in 1..=2 { let mut f = fake(); f.scans[step].as_mut().unwrap().interfaces[0].collection.path = "replacement".into(); assert!(test_with(&mut f, &id(), true).1.is_none()); if step == 1 { assert_eq!(f.calls, 0); } }
        let mut f = fake(); f.scans[0].as_mut().unwrap().interfaces[0].container = Some("other".into()); assert!(test_with(&mut f, &id(), true).1.is_none()); assert_eq!(f.calls, 0);
        let mut f = fake(); let mut extra = snap().interfaces.remove(0); extra.collection.path = "same-vid-pid".into(); extra.container = Some("other".into()); f.scans[0].as_mut().unwrap().interfaces.push(extra); assert!(test_with(&mut f, &id(), true).1.is_none()); assert_eq!(f.calls, 0);
    }

    #[test]
    fn invalid_original_handle_revokes_test_before_or_after_exchange() {
        let mut f = fake();
        f.checks = [false].into();
        assert!(test_with(&mut f, &id(), true).1.is_none());
        assert_eq!(f.calls, 0);
        let mut f = fake();
        f.checks = [true, false].into();
        assert!(test_with(&mut f, &id(), true).1.is_none());
        assert_eq!(f.calls, 1);
    }

    #[test]
    fn shared_product_auto_result_takes_display_priority() {
        use crate::device::DeviceStatus;
        let same_id = Some((0x0bda, 0x4762));
        let automatic = automatic_containers(&[
            DeviceStatus { hw: same_id, percent: 60, manual_hid_container: Some("Receiver-A".into()), ..Default::default() },
            DeviceStatus { hw: same_id, percent: 75, ..Default::default() },
            DeviceStatus { hw: same_id, percent: -1, manual_hid_container: Some("receiver-B".into()), ..Default::default() },
            DeviceStatus { hw: Some((1, 2)), percent: 20, manual_hid_container: Some("receiver-B".into()), ..Default::default() },
        ]);
        assert!(is_covered(&automatic, "receiver-a"));
        assert!(!is_covered(&automatic, "receiver-b"));
        assert!(!is_covered(&automatic, "receiver-c"));
        assert!(automatic_containers(&[]).is_empty());
    }

    #[test]
    fn reactivation_replaces_only_same_path() {
        let session = |path: &str, handle| TestedInner { id: Identity { path: path.into(), container: path.into(), ..id() }, members: vec![], handle };
        let mut active = vec![session("A", 1), session("other", 2)];
        replace_session(&mut active, session("a", 3));
        assert_eq!(active.len(), 2);
        assert_eq!(active.iter().map(|s| s.handle).collect::<Vec<_>>(), [2, 3]);
    }

    #[test]
    fn live_session_rechecks_original_handle_and_discards_invalid_reads() {
        let mut f = fake();
        let token = test_with(&mut f, &id(), true).1.unwrap();
        f.scans = [Some(snap()), Some(snap())].into();
        assert_eq!(read_active(&mut f, &token), Some((70, true, false)));
        let calls = f.calls;
        f.scans = [Some(snap())].into();
        f.checks = [false].into();
        assert_eq!(read_active(&mut f, &token), None);
        assert_eq!(f.calls, calls, "invalid original handle must not send");
        let mut changed = snap();
        changed.interfaces[0].collection.path = "replacement".into();
        f.scans = [Some(changed)].into();
        assert_eq!(read_active(&mut f, &token), None);
        assert_eq!(f.calls, calls);
        f.scans = [Some(snap()), None].into();
        assert_eq!(read_active(&mut f, &token), None, "disconnect after reply must discard reading");
    }

    #[test]
    fn partial_write_or_sync_failure_never_publishes() {
        use std::io::{self, Write};
        struct Partial;
        impl Write for Partial {
            fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
                if bytes.len() > 2 { Ok(2) } else { Err(io::Error::other("disk full")) }
            }
            fn flush(&mut self) -> io::Result<()> { Ok(()) }
        }
        assert!(write_then_publish(&mut Partial, b"data", |_| Ok(()), || panic!("partial file published")).is_err());
        let mut buf = Vec::new();
        assert!(write_then_publish(&mut buf, b"data", |_| Err(io::Error::other("sync failed")), || panic!("unsynced file published")).is_err());
        let mut buf = Vec::new();
        let mut published = false;
        write_then_publish(&mut buf, b"data", |_| Ok(()), || { published = true; Ok(()) }).unwrap();
        assert!(published); assert_eq!(buf, b"data");
    }

    #[test]
    fn save_requires_original_handle_and_consumes_failed_confirmation() {
        let mut f = fake();
        let token = test_with(&mut f, &id(), true).1.unwrap();
        // Even if a replacement exposes the same topology, an invalidated original handle
        // must not be substituted with a freshly opened handle.
        f.scans = [Some(snap())].into();
        f.verified = false;
        let destination = std::path::Path::new("never-created-invalid-handle.binding");
        assert!(save_with(&mut f, token, destination).is_err());
        assert_eq!(f.opened, ["selected"]);

        let mut f = fake();
        let token = test_with(&mut f, &id(), true).1.unwrap();
        f.scans = [None].into();
        assert!(save_with(&mut f, token, destination).is_err());
    }

    #[test]
    fn atomic_create_publishes_complete_file_and_does_not_overwrite() {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(".codex-test-target")
            .join(format!("manual-atomic-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("binding");
        atomic_create(&path, b"complete record").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"complete record");
        assert!(atomic_create(&path, b"replacement").is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"complete record");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn simulated_test_and_save_revalidate_before_publication() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(".codex-test-target")
            .join(format!("manual-save-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("binding");
        let mut f = fake();
        let token = test_with(&mut f, &id(), true).1.unwrap();
        let mut changed = snap();
        changed.interfaces[0].collection.path = "replacement".into();
        f.scans = [Some(snap()), Some(changed)].into();
        assert!(save_with(&mut f, token, &path).is_err());
        assert!(!path.exists());

        let mut f = fake();
        let token = test_with(&mut f, &id(), true).1.unwrap();
        f.scans = [Some(snap()), Some(snap())].into();
        save_with(&mut f, token, &path).unwrap();
        let record = std::fs::read_to_string(&path).unwrap();
        assert!(record.starts_with("batteryhub-manual-v1\nbrand=mchose-g3-mouse-8k\n"));
        assert!(record.contains("path_utf8_hex=73656c6563746564\n"));
        assert_eq!(f.calls, 1, "save must not send another command");
        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }
}

#[cfg(test)]
mod profile_tests {
    use super::*;

    fn receiver(vid: u16, pid: u16) -> Identity {
        Identity { path: "chosen".into(), container: "physical".into(), vid, pid, iface: 2, usage_page: 0xff01, usage_id: 1 }
    }

    #[test]
    fn vendor_selection_uses_only_the_compatible_protocol_and_reply() {
        let mut reply = vec![0xff; 65];
        reply[..2].copy_from_slice(&[0x11, 0xf9]);
        reply[2] = !0x53;
        reply[3] = !0x52;
        reply[11] = !73;
        assert_eq!(decode_for_receiver(&receiver(0x5253, 0x9999), &reply), Some(Status::Reading(73, false, false)));
        assert_eq!(decode_for_receiver(&receiver(0x0bda, 0x4762), &reply), None);
        assert_eq!(decode_for_receiver(&receiver(0x5253, 0), &reply), None);
        assert_eq!(decode_for_receiver(&receiver(0x0bda, 0x4763), &reply), None);
        assert_eq!(decode_for_receiver(&receiver(0x3837, 0x4245), &reply), None);
        reply[0] = 0x12;
        assert_eq!(decode_for_receiver(&receiver(0x5253, 0x9999), &reply), None);
        assert!(mchose::uses_shared_a5_protocol("G3 Mouse 8K"));
        assert!(mchose::uses_shared_a5_protocol("MCHOSE A5 ULTRA"));
        assert!(!mchose::uses_shared_a5_protocol("AX5 ProMax"));
        assert!(!mchose::uses_shared_a5_protocol("Generic Receiver"));
    }
}