//! Native manual-device dialog. All discovery, HID operations and persistence run off the UI thread.
use std::cell::RefCell;
use std::sync::mpsc::{self, Receiver};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::*;
use crate::hid::scoped::{self, Candidate};
use crate::manual_dialog::Dialog;
use crate::manual_mchose::{self, Outcome, Tested};
use crate::manual_standard::{self, Node};

enum Token { G3(Tested), Standard(Node) }

const LIST: u16 = 101;
const BRAND: u16 = 102;
const SCAN: u16 = 103;
const TEST: u16 = 104;
const SAVE: u16 = 105;
const INFO: u16 = 106;
const CLOSE: u16 = 2;
const TIMER: usize = 1;

enum Reply {
    Candidates(Result<(Vec<Candidate>, Vec<(std::path::PathBuf, crate::manual_discovery::Identity)>), String>),
    Tested(u64, Result<(Outcome, Option<Tested>), String>),
    Saved(u64, Result<std::path::PathBuf, String>),
    StandardCandidates(Result<Vec<Node>, String>),
    StandardTested(u64, Result<Node, String>),
    StandardSaved(u64, Result<std::path::PathBuf, String>),
}
struct State {
    candidates: Vec<Candidate>,
    dialog: Dialog<Token>,
    pending: Option<Receiver<Reply>>,
    records: Vec<(std::path::PathBuf, crate::manual_discovery::Identity)>,
    tested_selection: Option<isize>,
    cancelled: std::sync::Arc<std::sync::Mutex<bool>>,
    standard: Vec<Node>,
}

pub fn show(owner: HWND) {
    let state = RefCell::new(State { candidates: Vec::new(), dialog: Dialog::default(), pending: None, records: Vec::new(), tested_selection: None, cancelled: Default::default(), standard: Vec::new() });
    let template = template();
    unsafe { DialogBoxIndirectParamW(GetModuleHandleW(None).ok().map(Into::into), template.as_ptr().cast(), Some(owner), Some(proc), LPARAM((&raw const state) as isize)); }
    // Dropping a tested HID handle may itself enter the driver.
    std::thread::spawn(move || drop(state.into_inner()));
}

unsafe fn text(hwnd: HWND, id: u16, value: &str) {
    unsafe { let _ = SetDlgItemTextW(hwnd, id.into(), &windows::core::HSTRING::from(value)); }
}
unsafe fn enabled(hwnd: HWND, id: u16, on: bool) {
    unsafe { if let Ok(h) = GetDlgItem(Some(hwnd), id.into()) { let _ = windows::Win32::UI::Input::KeyboardAndMouse::EnableWindow(h, on); } }
}
unsafe fn controls(hwnd: HWND, s: &State) {
    unsafe {
        let idle = s.pending.is_none();
        for id in [LIST, BRAND, SCAN] { enabled(hwnd, id, idle); }
        enabled(hwnd, CLOSE, true);
        let selected = SendDlgItemMessageW(hwnd, LIST.into(), LB_GETCURSEL, WPARAM(0), LPARAM(0)).0 >= 0;
        let brand = SendDlgItemMessageW(hwnd, BRAND.into(), CB_GETCURSEL, WPARAM(0), LPARAM(0)).0 >= 0;
        enabled(hwnd, TEST, idle && selected && brand);
        enabled(hwnd, SAVE, idle && s.dialog.can_confirm());
    }
}
fn spawn(s: &mut State, task: impl FnOnce() -> Reply + Send + 'static) {
    let (tx, rx) = mpsc::channel();
    s.pending = Some(rx);
    static BUSY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if BUSY.compare_exchange(false, true, std::sync::atomic::Ordering::AcqRel, std::sync::atomic::Ordering::Acquire).is_err() { return; }
    std::thread::spawn(move || {
        struct Release;
        impl Drop for Release { fn drop(&mut self) { BUSY.store(false, std::sync::atomic::Ordering::Release); } }
        let release = Release;
        let reply = task();
        drop(release);
        let _ = tx.send(reply);
    });
}
unsafe fn scan(hwnd: HWND, s: &mut State) {
    s.dialog.select_device(None);
    s.tested_selection = None;
    s.candidates.clear();
    unsafe { SendDlgItemMessageW(hwnd, LIST.into(), LB_RESETCONTENT, WPARAM(0), LPARAM(0)); text(hwnd, INFO, "正在扫描设备；不会发送设备报告。 / Scanning; no reports sent."); }
    s.standard.clear();
    if s.dialog.brand.as_deref() == Some(manual_standard::WINDOWS_PROFILE) {
        spawn(s, || Reply::StandardCandidates(manual_standard::snapshot()));
    } else {
        spawn(s, || Reply::Candidates(scoped::enumerate_candidates().map(|c| (c, manual_mchose::saved_records())).map_err(|e| format!("{e:?}"))));
    }
}
fn record_destination(dir: &std::path::Path, candidate: &Candidate, records: &[(std::path::PathBuf, crate::manual_discovery::Identity)]) -> Result<std::path::PathBuf, String> {
    let matches: Vec<_> = records.iter().filter(|(_, id)| id.path.eq_ignore_ascii_case(&candidate.path) && id.container.eq_ignore_ascii_case(&candidate.container)).collect();
    if matches.len() > 1 { return Err("duplicate saved records; resolve them before saving / 存在重复记录，请先处理".into()); }
    // Existing legacy names are reused; new names converge across simultaneous app instances.
    let mut hash = 0xcbf29ce484222325u64;
    for b in candidate.path.to_ascii_lowercase().bytes().chain([0]).chain(candidate.container.to_ascii_lowercase().bytes()) {
        hash = (hash ^ u64::from(b)).wrapping_mul(0x100000001b3);
    }
    Ok(matches.first().map(|(p, _)| p.clone()).unwrap_or_else(|| dir.join(format!("binding-{hash:016x}.txt"))))
}

unsafe fn close_dialog(hwnd: HWND, s: &State) {
    *s.cancelled.lock().unwrap_or_else(|e| e.into_inner()) = true;
    unsafe {
        let _ = KillTimer(Some(hwnd), TIMER);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        let _ = EndDialog(hwnd, 0);
    }
}
unsafe extern "system" fn proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> isize {
    unsafe {
        if msg == WM_INITDIALOG { SetWindowLongPtrW(hwnd, GWLP_USERDATA, lp.0); }
        let Some(cell) = (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const RefCell<State>).as_ref() else { return 0 };
        let Ok(mut s) = cell.try_borrow_mut() else { return 0 };
        match msg {
            WM_INITDIALOG => {
                for &(_, title) in manual_standard::PROFILES {
                    let label = windows::core::HSTRING::from(title);
                    SendDlgItemMessageW(hwnd, BRAND.into(), CB_ADDSTRING, WPARAM(0), LPARAM(label.as_ptr() as isize));
                }
                SendDlgItemMessageW(hwnd, BRAND.into(), CB_SETCURSEL, WPARAM(0), LPARAM(0));
                s.dialog.select_brand(Some(manual_standard::WINDOWS_PROFILE.into()));
                SetTimer(Some(hwnd), TIMER, 100, None);
                scan(hwnd, &mut s);
            }
            WM_COMMAND => {
                let id = (wp.0 & 0xffff) as u16;
                let notification = (wp.0 >> 16) as u16;
                if s.pending.is_some() && id != CLOSE { return 1; }
                match id {
                    LIST if notification == LBN_SELCHANGE as u16 => {
                        s.dialog.select_device(None);
                        s.tested_selection = None;
                        text(hwnd, INFO, "请选择设备并测试。Windows 电量可能是缓存。 / Select a device and test; Windows values may be cached.");
                    }
                    BRAND if notification == CBN_SELCHANGE as u16 => {
                        s.tested_selection = None;
                        let index = SendDlgItemMessageW(hwnd, BRAND.into(), CB_GETCURSEL, WPARAM(0), LPARAM(0)).0;
                        s.dialog.select_brand(manual_standard::profile_at(index).map(str::to_owned));
                        scan(hwnd, &mut s);
                    }
                    SCAN => scan(hwnd, &mut s),
                    TEST => {
                        let index = SendDlgItemMessageW(hwnd, LIST.into(), LB_GETCURSEL, WPARAM(0), LPARAM(0)).0 as usize;
                        if s.dialog.brand.as_deref() == Some(manual_standard::WINDOWS_PROFILE) {
                            if let Some(node) = s.standard.get(index).cloned() {
                                s.tested_selection = Some(index as isize);
                                s.dialog.select_device(Some(crate::manual_discovery::Identity { path: node.instance.clone(), container: node.container.clone(), vid: 0, pid: 0, iface: -1, usage_page: 0, usage_id: 0 }));
                                if let Some(g) = s.dialog.begin_test() { spawn(&mut s, move || Reply::StandardTested(g, manual_standard::test(&node))); }
                            }
                            controls(hwnd, &s); return 1;
                        }
                        if let Some(candidate) = s.candidates.get(index).cloned() {
                            let message = format!("所选接口: {}\n容器: {}\n协议: MCHOSE mouse battery, usage FF01:0001。仅在厂商、接口及协议签名通过验证后执行：一次 SetFeature（11 F9，余下 FF，长度为接口 feature 缓冲长度），等待后一次 GetFeature(11)。关闭无法撤回已开始或已安排的调用，驱动可能继续运行。继续测试？", candidate.path, candidate.container);
                            if MessageBoxW(Some(hwnd), &windows::core::HSTRING::from(message), &windows::core::HSTRING::from("确认测试"), MB_YESNO | MB_DEFBUTTON2 | MB_ICONWARNING) != IDYES { s.dialog.cancel(); controls(hwnd, &s); return 1; }
                            s.tested_selection = Some(index as isize);
                            // The identity is obtained in the worker; selections stay locked until it returns.
                            s.dialog.select_device(Some(crate::manual_discovery::Identity { path: candidate.path.clone(), container: candidate.container.clone(), vid: 0, pid: 0, iface: -1, usage_page: 0, usage_id: 0 }));
                            if let Some(g) = s.dialog.begin_test() {
                                text(hwnd, INFO, "正在检查和测试。关闭窗口不能中断驱动，已发出的请求可能继续。 / Closing cannot interrupt the driver.");
                                let cancelled = s.cancelled.clone();
                                spawn(&mut s, move || Reply::Tested(g, scoped::identify_candidate(&candidate).map(|id| manual_mchose::test_confirmed(&id, true, &cancelled)).map_err(|e| format!("{e:?}"))));
                            }
                        }
                    }
                    SAVE => {
                        let selected = SendDlgItemMessageW(hwnd, LIST.into(), LB_GETCURSEL, WPARAM(0), LPARAM(0)).0;
                        let mchose = s.dialog.brand.as_deref() == Some(manual_standard::MCHOSE_PROFILE);
                        if s.tested_selection != Some(selected) {
                            s.dialog.disconnected();
                            text(hwnd, INFO, "选择已变化，请重新测试。 / Selection changed; retest.");
                        } else if mchose && MessageBoxW(Some(hwnd), &windows::core::HSTRING::from("保存并激活后，本进程会周期性对已测试的同一接口重复 SetFeature 和 GetFeature，直到程序退出、设备断开或读取失败。重启后需重新测试；关闭此窗口不会停止已激活的轮询。是否同意保存并激活？"), &windows::core::HSTRING::from("确认周期性读取"), MB_YESNO | MB_DEFBUTTON2 | MB_ICONWARNING) != IDYES {
                            s.dialog.cancel();
                            text(hwnd, INFO, "未激活；请重新测试。 / Not activated; retest.");
                        } else if let Some((g, token)) = s.dialog.begin_save() {
                        if let Token::Standard(node) = token {
                            let cancelled = s.cancelled.clone();
                            text(hwnd, INFO, "正在复查并保存；关闭后已开始的保存可能仍会完成。 / A save already in progress may complete after closing.");
                            spawn(&mut s, move || {
                                if *cancelled.lock().unwrap_or_else(|e| e.into_inner()) { return Reply::StandardSaved(g, Err("cancelled".into())); }
                                Reply::StandardSaved(g, manual_standard::save(&node))
                            });
                            controls(hwnd, &s); return 1;
                        }
                        let Token::G3(token) = token else { unreachable!() };
                        let candidate = s.candidates.get(selected as usize).cloned();
                        let cancelled = s.cancelled.clone();
                        text(hwnd, INFO, "正在复查并保存。关闭会取消激活，已开始的保存可能完成。 / Closing cancels activation.");
                        spawn(&mut s, move || {
                            let result = (|| -> Result<std::path::PathBuf, String> {
                                let base = std::env::var_os("LOCALAPPDATA").ok_or("LOCALAPPDATA is unavailable")?;
                                let dir = std::path::PathBuf::from(base).join("BatteryHub").join("manual-bindings");
                                std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
                                let candidate = candidate.ok_or("selection missing")?;
                                let records = manual_mchose::saved_records_checked().map_err(|e| e.to_string())?;
                                let path = record_destination(&dir, &candidate, &records)?;
                                manual_mchose::save_and_activate(token, &path, &cancelled).map_err(|e| e.to_string())?;
                                Ok(path)
                            })();
                            Reply::Saved(g, result)
                        });
                    } },
                    CLOSE => { close_dialog(hwnd, &s); return 1; }
                    _ => {}
                }
            }
            WM_TIMER if wp.0 == TIMER => {
                let reply = s.pending.as_ref().map(|rx| rx.try_recv());
                match reply {
                    Some(Ok(reply)) => {
                        s.pending = None;
                        match reply {
                            Reply::Candidates(Ok((candidates, records))) => {
                                let mut extent = 0usize;
                                for (i, c) in candidates.iter().enumerate() {
                                    let saved = records.iter().any(|(_, id)| id.path.eq_ignore_ascii_case(&c.path) && id.container.eq_ignore_ascii_case(&c.container));
                                    let display = format!("{}: {} | {}{}", i + 1, c.path, c.container, if saved { " [已保存，需重新测试 / saved; retest]" } else { "" });
                                    extent = extent.max(display.encode_utf16().count().saturating_mul(10));
                                    let label = windows::core::HSTRING::from(display);
                                    SendDlgItemMessageW(hwnd, LIST.into(), LB_ADDSTRING, WPARAM(0), LPARAM(label.as_ptr() as isize));
                                }
                                SendDlgItemMessageW(hwnd, LIST.into(), LB_SETHORIZONTALEXTENT, WPARAM(extent), LPARAM(0));
                                let message = if candidates.is_empty() { "未找到 HID 接口。 / No HID interfaces found." } else { "请选择接口和 MCHOSE。保存记录不代表身份已验证；重启或重连后须重新测试。 / Saved records require retesting." };
                                s.candidates = candidates;
                                s.records = records;
                                text(hwnd, INFO, message);
                            }
                            Reply::Candidates(Err(e)) => text(hwnd, INFO, &format!("扫描失败 / Enumeration failed: {e}。如某个接口的容器归属无法确定（包括无关接口），为安全起见会拒绝扫描；请检查连接后重试。")),
                            Reply::Tested(g, result) => {
                                match result {
                                    Ok((Outcome::Reading { percent, charging, cable }, Some(token))) => {
                                        s.dialog.finish_test(g, Ok((percent, Token::G3(token))));
                                        text(hwnd, INFO, &format!("电量 / Battery: {percent}% | charging: {charging} | cable: {cable}。可保存并激活；测试结果不是实时读数。"));
                                    }
                                    other => {
                                        let reason = match other { Ok((Outcome::Asleep, _)) => "设备可能处于休眠状态，无法判断协议是否兼容".into(), Ok((Outcome::InvalidReply, _)) => "响应无效，无法判断协议是否兼容".into(), Ok((Outcome::Rejected(reason), _)) => reason.into(), Ok((outcome, _)) => format!("{outcome:?}"), Err(e) => e };
                                        s.dialog.finish_test(g, Err(crate::manual_dialog::Status::Failed));
                                        text(hwnd, INFO, &format!("测试失败 / Test failed: {reason}。容器归属无法确定也会导致拒绝，请检查连接后重试。"));
                                    }
                                }
                            }
                            Reply::Saved(g, result) => match result {
                                Ok(path) => { s.dialog.finish_save(g, true); text(hwnd, INFO, &format!("已保存至 {}。后续轮询使用活动句柄；重启、重连或读取失败须重新测试。同一接收器有自动读数时优先显示自动读数。", path.display())); }
                                Err(e) => { s.dialog.finish_save(g, false); text(hwnd, INFO, &format!("保存或激活未完成 / Save or activation incomplete: {e}。记录可能已经保存；请检查后重新测试。")); }
                            },
                            Reply::StandardCandidates(result) => match result {
                                Ok(nodes) => {
                                    for node in &nodes {
                                        let label = windows::core::HSTRING::from(format!("{} | {} | {}", node.name, node.instance, node.container));
                                        SendDlgItemMessageW(hwnd, LIST.into(), LB_ADDSTRING, WPARAM(0), LPARAM(label.as_ptr() as isize));
                                    }
                                    s.standard = nodes;
                                    text(hwnd, INFO, "选择 Windows 蓝牙电量节点并测试。系统值可能为缓存，也可能不可用；只读取所选节点。 / Windows property may be cached or unavailable.");
                                }
                                Err(e) => text(hwnd, INFO, &format!("扫描失败 / Scan failed: {e}")),
                            },
                            Reply::StandardTested(g, result) => match result {
                                Ok(node) => { let percent = node.percent.unwrap(); s.dialog.finish_test(g, Ok((percent, Token::Standard(node)))); text(hwnd, INFO, &format!("Windows 电量: {percent}%（可能是缓存）。可保存该节点。")); }
                                Err(e) => { s.dialog.finish_test(g, Err(crate::manual_dialog::Status::Failed)); text(hwnd, INFO, &format!("测试失败: {e}")); }
                            },
                            Reply::StandardSaved(g, result) => match result {
                                Ok(path) => { s.dialog.finish_save(g, true); text(hwnd, INFO, &format!("已保存 {}；后续仅匹配同一节点及容器，电量可能是缓存或不可用。", path.display())); }
                                Err(e) => { s.dialog.finish_save(g, false); text(hwnd, INFO, &format!("保存失败: {e}")); }
                            },
                        }
                    }
                    Some(Err(mpsc::TryRecvError::Disconnected)) => {
                        s.pending = None;
                        s.dialog.disconnected();
                        text(hwnd, INFO, "后台操作失败或仍被先前请求占用；请稍后重新测试。 / Background operation failed or is busy.");
                    }
                    _ => {}
                }
            }
            WM_CLOSE => { close_dialog(hwnd, &s); return 1; }
            WM_DESTROY => { let _ = KillTimer(Some(hwnd), TIMER); }
            _ => return 0,
        }
        controls(hwnd, &s);
        1
    }
}

fn template() -> Vec<u32> {
    let style = (WS_POPUP | WS_CAPTION | WS_SYSMENU).0 | (DS_CENTER | DS_MODALFRAME | DS_SETFONT) as u32;
    let mut data = vec![style as u16, (style >> 16) as u16, 0, 0, 0, 0, 0, 340, 230, 0, 0];
    data.extend("手动设备 / Manual devices".encode_utf16().chain([0, 9]));
    data.extend("Segoe UI".encode_utf16().chain([0]));
    let mut count = 0;
    let mut item = |class: u16, id: u16, style: u32, [x,y,w,h]: [u16;4], value: &str| {
        if data.len() % 2 != 0 { data.push(0); }
        let style = style | (WS_CHILD | WS_VISIBLE).0;
        data.extend([style as u16, (style >> 16) as u16, 0, 0, x, y, w, h, id, 0xffff, class]);
        data.extend(value.encode_utf16().chain([0,0])); count += 1;
    };
    item(0x82, 110, 0, [10, 7, 320, 12], "选择设备节点或 HID 接口 / Select device:");
    item(0x83, LIST, WS_TABSTOP.0 | WS_BORDER.0 | WS_VSCROLL.0 | WS_HSCROLL.0 | LBS_NOTIFY as u32, [10, 20, 320, 76], "");
    item(0x82, 111, 0, [10, 103, 45, 12], "协议 / Protocol:");
    item(0x85, BRAND, WS_TABSTOP.0 | WS_VSCROLL.0 | CBS_DROPDOWNLIST as u32, [55, 100, 275, 80], "");
    item(0x82, INFO, 0, [10, 122, 320, 65], "");
    item(0x80, SCAN, WS_TABSTOP.0, [10, 197, 65, 20], "刷新 / Refresh");
    item(0x80, TEST, WS_TABSTOP.0, [82, 197, 75, 20], "检查 / Test");
    item(0x80, SAVE, WS_TABSTOP.0, [164, 197, 75, 20], "保存 / Save");
    item(0x80, CLOSE, WS_TABSTOP.0, [265, 197, 65, 20], "关闭 / Close");
    data[4] = count;
    if data.len() % 2 != 0 { data.push(0); }
    data.chunks_exact(2).map(|v| u32::from(v[0]) | (u32::from(v[1]) << 16)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_reuse_legacy_refuse_duplicates_and_normalize_names() {
        use crate::manual_discovery::Identity;
        let dir = std::path::Path::new("records");
        let candidate = Candidate { path: "ABC".into(), container: "ONE".into() };
        let id = Identity { path: "abc".into(), container: "one".into(), vid: 0x0bda, pid: 0x4762, iface: 2, usage_page: 0xff01, usage_id: 1 };
        let lower = Candidate { path: "abc".into(), container: "one".into() };
        assert_eq!(record_destination(dir, &candidate, &[]), record_destination(dir, &lower, &[]));
        let records = vec![(dir.join("old.txt"), id.clone())];
        assert_eq!(record_destination(dir, &candidate, &records).unwrap(), dir.join("old.txt"));
        let mut duplicates = records; duplicates.push((dir.join("other.txt"), id));
        assert!(record_destination(dir, &candidate, &duplicates).is_err());
    }

    #[test]
    fn native_template_contains_manual_controls() {
        let data = template();
        unsafe {
            let hwnd = CreateDialogIndirectParamW(GetModuleHandleW(None).ok().map(Into::into), data.as_ptr().cast(), None, None, LPARAM(0)).unwrap();
            for id in [LIST, BRAND, SCAN, TEST, SAVE, INFO, CLOSE] {
                assert!(GetDlgItem(Some(hwnd), id.into()).is_ok());
            }
            DestroyWindow(hwnd).unwrap();
        }
    }
}
