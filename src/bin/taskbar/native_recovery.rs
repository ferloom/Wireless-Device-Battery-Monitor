//! A small, headless instance keeps a copy of the original Explorer window region. Closing
//! the writer pipe (including a crash/TerminateProcess) restores it. No files or registry state.
use super::*;
use std::io::{Read, Write};
use std::os::windows::process::CommandExt;
use std::process::{Child, ChildStdin, Command, Stdio};

const MAX_RECORD: usize = 256 * 1024;

pub(super) struct Lease {
    input: ChildStdin,
    process: Child,
}

impl Lease {
    pub fn new() -> Option<Self> {
        let mut cmd = Command::new(std::env::current_exe().ok()?);
        #[cfg(not(test))]
        cmd.arg("--restore-taskbar-space");
        #[cfg(test)]
        cmd.args(["--ignored", "--exact", "tests::taskbar_region_recovery_worker", "--nocapture"]);
        let mut process = cmd.stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null())
            .creation_flags(0x0800_0000).spawn().ok()?; // CREATE_NO_WINDOW
        Some(Self { input: process.stdin.take()?, process })
    }

    pub fn save(&mut self, data: &[u8]) -> bool {
        matches!(self.process.try_wait(), Ok(None))
            && self.input.write_all(&(data.len() as u32).to_le_bytes()).is_ok()
            && self.input.write_all(data).is_ok()
    }
}

fn region_data(out: &mut Vec<u8>, region: Option<&Region>) -> Option<()> {
    unsafe {
        if let Some(r) = region {
            let size = GetRegionData(r.0, 0, None) as usize;
            if size == 0 || size > MAX_RECORD / 4 { return None; }
            out.extend_from_slice(&(size as u32).to_le_bytes());
            let at = out.len();
            out.resize(at + size, 0);
            if GetRegionData(r.0, size as u32, Some(out.as_mut_ptr().add(at).cast())) != size as u32 { return None; }
        } else {
            out.extend_from_slice(&0u32.to_le_bytes());
        }
        Some(())
    }
}

pub(super) fn record(r: &Reservation, next: &Region, target: RECT) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    for h in [r.bar, r.buttons, r.parent] { out.extend_from_slice(&(h.0 as u64).to_le_bytes()); }
    out.extend_from_slice(&r.pid.to_le_bytes());
    out.extend_from_slice(&r.trailing.to_le_bytes());
    for rect in [r.last_rect, target] {
        for x in [rect.left, rect.top, rect.right, rect.bottom] { out.extend_from_slice(&x.to_le_bytes()); }
    }
    region_data(&mut out, r.original.as_ref())?;
    region_data(&mut out, r.applied.as_ref())?;
    region_data(&mut out, Some(next))?;
    (out.len() <= MAX_RECORD).then_some(out)
}

fn take<const N: usize>(input: &mut &[u8]) -> Option<[u8; N]> {
    if input.len() < N { return None; }
    let (head, rest) = input.split_at(N);
    *input = rest;
    head.try_into().ok()
}

fn read_region(input: &mut &[u8]) -> Option<Option<Region>> {
    let size = u32::from_le_bytes(take(input)?) as usize;
    if size == 0 { return Some(None); }
    if size > MAX_RECORD / 4 || size > input.len() { return None; }
    let (data, rest) = input.split_at(size);
    *input = rest;
    let r = Region(unsafe { ExtCreateRegion(None, size as u32, data.as_ptr().cast()) });
    (!r.0.0.is_null()).then_some(Some(r))
}

fn restore(mut input: &[u8]) {
    let decoded = (|| {
        let bar = HWND(u64::from_le_bytes(take(&mut input)?) as *mut c_void);
        let buttons = HWND(u64::from_le_bytes(take(&mut input)?) as *mut c_void);
        let parent = HWND(u64::from_le_bytes(take(&mut input)?) as *mut c_void);
        let pid = u32::from_le_bytes(take(&mut input)?);
        let trailing = i32::from_le_bytes(take(&mut input)?);
        let mut rects = [RECT::default(); 2];
        for rect in &mut rects {
            rect.left = i32::from_le_bytes(take(&mut input)?);
            rect.top = i32::from_le_bytes(take(&mut input)?);
            rect.right = i32::from_le_bytes(take(&mut input)?);
            rect.bottom = i32::from_le_bytes(take(&mut input)?);
        }
        let original = read_region(&mut input)?;
        let alternate = read_region(&mut input)?;
        let applied = read_region(&mut input)?;
        if !input.is_empty() || applied.is_none() { return None; }
        Some(Reservation { bar, buttons, parent, pid, original, applied, alternate,
            trailing, last_rect: rects[1], alternate_rect: Some(rects[0]), lease: None })
    })();
    // The same ownership, region and geometry checks as normal cleanup. Both sides of an
    // interrupted SetWindowRgn/MoveWindow transition are accepted; other owners are left alone.
    drop(decoded);
}

pub(super) fn run() {
    let mut input = std::io::stdin().lock();
    let mut last = None;
    loop {
        let mut len = [0; 4];
        if input.read_exact(&mut len).is_err() { break; }
        let size = u32::from_le_bytes(len) as usize;
        if size == 0 || size > MAX_RECORD { break; }
        let mut data = vec![0; size];
        if input.read_exact(&mut data).is_err() { break; }
        last = Some(data);
    }
    if let Some(data) = last { restore(&data); }
}
