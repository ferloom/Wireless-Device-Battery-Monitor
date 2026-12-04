//! Checked, container-scoped HID discovery. This does not read or send reports.
//! A snapshot is evidence from an interval, not a lock against subsequent hotplug.
use std::collections::HashSet;

use super::{HidColl, open_raw};
use crate::manual_discovery::{Identity, Interface, Snapshot};
use windows::Win32::Devices::DeviceAndDriverInstallation::*;
use windows::Win32::Devices::HumanInterfaceDevice::*;
use windows::Win32::Devices::Properties::{DEVPKEY_Device_ContainerId, DEVPROP_TYPE_GUID, DEVPROPTYPE};
use windows::Win32::Foundation::{CloseHandle, ERROR_INSUFFICIENT_BUFFER, ERROR_NO_MORE_ITEMS};
use windows::core::{GUID, PCWSTR};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiscoveryError {
    Setup(i32), Enumeration(i32), Detail(i32), InvalidDetail,
    Container { path: String, code: Option<i32> },
    Metadata { path: String, stage: &'static str },
    DuplicatePath, MissingSelection, IdentityChanged, ChangedDuringScan, InvalidSelection,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Entry { path: String, container: String }

trait Backend {
    fn entries(&mut self) -> Result<Vec<Entry>, DiscoveryError>;
    fn metadata(&mut self, path: &str) -> Result<HidColl, DiscoveryError>;
}

/// A verified scan of the selected physical container. Never cached across reconnects.
pub struct ScopedSnapshot { snapshot: Snapshot }
impl ScopedSnapshot {
    pub(crate) fn into_snapshot(self) -> Snapshot { self.snapshot }
    /// Use with the existing manual safety gate. Re-scan immediately before every use;
    /// device topology may change after this method returns.
    pub fn snapshot(&self) -> &Snapshot { &self.snapshot }
}

/// Enumerate all present HID interfaces, resolve membership, and inspect only the selected
/// container's HID metadata. A missing container on any interface is uncertain membership.
/// No HID feature/input reports or vendor commands are issued.
pub fn enumerate_selected(id: &Identity) -> Result<ScopedSnapshot, DiscoveryError> {
    collect(&mut WindowsBackend, id)
}

/// Present interface paths and container IDs without opening any HID collection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Candidate { pub path: String, pub container: String }

pub fn enumerate_candidates() -> Result<Vec<Candidate>, DiscoveryError> {
    candidates(&mut WindowsBackend)
}

fn candidates(backend: &mut impl Backend) -> Result<Vec<Candidate>, DiscoveryError> {
    let entries = checked_entries(backend.entries()?)?;
    if entries != checked_entries(backend.entries()?)? { return Err(DiscoveryError::ChangedDuringScan); }
    Ok(entries.into_iter().map(|e| Candidate { path: e.path, container: e.container }).collect())
}

/// Open metadata only after the user has selected an interface.
pub fn identify_candidate(candidate: &Candidate) -> Result<Identity, DiscoveryError> {
    identify(&mut WindowsBackend, candidate)
}

fn identify(backend: &mut impl Backend, candidate: &Candidate) -> Result<Identity, DiscoveryError> {
    let first = checked_entries(backend.entries()?)?;
    if !first.iter().any(|e| e.path.eq_ignore_ascii_case(&candidate.path) && e.container.eq_ignore_ascii_case(&candidate.container)) {
        return Err(DiscoveryError::MissingSelection);
    }
    let c = backend.metadata(&candidate.path)?;
    if !c.path.eq_ignore_ascii_case(&candidate.path) { return Err(DiscoveryError::IdentityChanged); }
    if first != checked_entries(backend.entries()?)? { return Err(DiscoveryError::ChangedDuringScan); }
    Ok(Identity { path: c.path, container: candidate.container.clone(), vid: c.vid, pid: c.pid, iface: c.iface, usage_page: c.usage_page, usage_id: c.usage_id })
}

fn collect(backend: &mut impl Backend, id: &Identity) -> Result<ScopedSnapshot, DiscoveryError> {
    if id.path.is_empty() || id.container.is_empty() || id.vid == 0 || id.pid == 0 { return Err(DiscoveryError::InvalidSelection); }
    let first = checked_entries(backend.entries()?)?;
    let selected = first.iter().find(|e| e.path.eq_ignore_ascii_case(&id.path)).ok_or(DiscoveryError::MissingSelection)?;
    if !selected.container.eq_ignore_ascii_case(&id.container) { return Err(DiscoveryError::IdentityChanged); }
    let mut interfaces = Vec::new();
    for entry in first.iter().filter(|e| e.container.eq_ignore_ascii_case(&id.container)) {
        let c = backend.metadata(&entry.path)?;
        if !c.path.eq_ignore_ascii_case(&entry.path) { return Err(DiscoveryError::IdentityChanged); }
        if entry.path.eq_ignore_ascii_case(&id.path) && (c.vid, c.pid, c.iface, c.usage_page, c.usage_id) != (id.vid, id.pid, id.iface, id.usage_page, id.usage_id) {
            return Err(DiscoveryError::IdentityChanged);
        }
        interfaces.push(Interface { collection: c, container: Some(entry.container.clone()) });
    }
    let second = checked_entries(backend.entries()?)?;
    if first != second { return Err(DiscoveryError::ChangedDuringScan); }
    Ok(ScopedSnapshot { snapshot: Snapshot { complete: true, interfaces } })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manual_discovery::{Choice, Selection, TestResult};
    use std::collections::{HashMap, VecDeque};

    struct Mock { scans: VecDeque<Result<Vec<Entry>, DiscoveryError>>, data: HashMap<String, Result<HidColl, DiscoveryError>>, calls: Vec<String> }
    impl Backend for Mock {
        fn entries(&mut self) -> Result<Vec<Entry>, DiscoveryError> { self.scans.pop_front().unwrap() }
        fn metadata(&mut self, path: &str) -> Result<HidColl, DiscoveryError> { self.calls.push(path.into()); self.data[path].clone() }
    }
    fn entry(path: &str, container: &str) -> Entry { Entry { path: path.into(), container: container.into() } }
    fn coll(path: &str, page: u16) -> HidColl { HidColl { path: path.into(), vid: 1, pid: 2, iface: 1, usage_page: page, usage_id: 2, n_input_value_caps: 1, ..Default::default() } }
    fn id() -> Identity { Identity { path: "a".into(), container: "one".into(), vid: 1, pid: 2, iface: 1, usage_page: 1, usage_id: 2 } }
    fn mock(first: Vec<Entry>, second: Vec<Entry>) -> Mock {
        Mock { scans: [Ok(first), Ok(second)].into(), data: [("a".into(), Ok(coll("a", 1))), ("b".into(), Ok(coll("b", 0x0d))), ("c".into(), Ok(coll("c", 1)))].into(), calls: vec![] }
    }
    #[test]
    fn scoped_identical_vid_pid_and_tablet() {
        let entries = vec![entry("a", "one"), entry("b", "two")];
        let mut backend = mock(entries.clone(), entries);
        let snap = collect(&mut backend, &id()).unwrap();
        assert_eq!(backend.calls, ["a"]);
        let mut selection = Selection::default();
        selection.select_device(Some(id())); selection.select_choice(Some(Choice::Generic));
        assert_eq!(selection.test(snap.snapshot(), |_| Some(55)), TestResult::Reading(55));
        let entries = vec![entry("a", "one"), entry("b", "one")];
        let snap = collect(&mut mock(entries.clone(), entries), &id()).unwrap();
        assert_eq!(selection.test(snap.snapshot(), |_| panic!("tablet must fail closed")), TestResult::NotSupported);
    }
    #[test]
    fn enumeration_errors_and_unknown_membership_fail_closed() {
        assert_eq!(enumeration_end(ERROR_NO_MORE_ITEMS.to_hresult().0), Ok(true));
        assert_eq!(enumeration_end(123), Err(DiscoveryError::Enumeration(123)));
        for error in [DiscoveryError::Setup(1), DiscoveryError::Enumeration(2), DiscoveryError::Detail(3), DiscoveryError::InvalidDetail, DiscoveryError::Container { path: "b".into(), code: Some(4) }] {
            let mut backend = mock(vec![], vec![]); backend.scans = [Err(error.clone())].into();
            assert!(matches!(collect(&mut backend, &id()), Err(e) if e == error));
        }
        let entries = vec![entry("a", "one")];
        let mut backend = mock(entries.clone(), entries);
        backend.data.insert("a".into(), Err(DiscoveryError::Metadata { path: "a".into(), stage: "capabilities" }));
        assert!(matches!(collect(&mut backend, &id()), Err(DiscoveryError::Metadata { .. })));
        assert!(matches!(collect(&mut mock(vec![entry("a", "one"), entry("A", "one")], vec![]), &id()), Err(DiscoveryError::DuplicatePath)));
    }
    #[test]
    fn hotplug_reconnect_identity_and_candidates() {
        let entries = vec![entry("a", "one"), entry("c", "two")];
        let mut backend = mock(entries.clone(), entries.clone());
        let ids = candidates(&mut backend).unwrap();
        assert!(backend.calls.is_empty());
        assert_eq!(ids[0].path, "a"); assert_eq!(ids[1].container, "two");
        let mut backend = mock(entries.clone(), entries.clone());
        assert_eq!(identify(&mut backend, &ids[0]).unwrap(), id());
        assert_eq!(backend.calls, ["a"]);
        assert!(matches!(collect(&mut mock(entries.clone(), vec![entry("a", "one")]), &id()), Err(DiscoveryError::ChangedDuringScan)));
        assert!(matches!(collect(&mut mock(vec![], vec![]), &id()), Err(DiscoveryError::MissingSelection)));
        assert!(matches!(collect(&mut mock(vec![entry("a", "other")], vec![]), &id()), Err(DiscoveryError::IdentityChanged)));
        let mut backend = mock(vec![entry("a", "one")], vec![]); backend.data.get_mut("a").unwrap().as_mut().unwrap().pid = 3;
        assert!(matches!(collect(&mut backend, &id()), Err(DiscoveryError::IdentityChanged)));
        let mut s = Selection::default(); s.select_device(Some(id())); s.select_choice(Some(Choice::Generic));
        let snap = collect(&mut mock(vec![entry("a", "one")], vec![entry("a", "one")]), &id()).unwrap();
        assert_eq!(s.test(snap.snapshot(), |_| Some(50)), TestResult::Reading(50));
        let changed = collect(&mut mock(vec![entry("a", "one"), entry("c", "one")], vec![entry("a", "one"), entry("c", "one")]), &id()).unwrap();
        assert!(s.confirm(changed.snapshot()).is_none());
    }
}

fn checked_entries(mut entries: Vec<Entry>) -> Result<Vec<Entry>, DiscoveryError> {
    let mut paths = HashSet::new();
    for e in &mut entries {
        if e.path.is_empty() || e.container.is_empty() { return Err(DiscoveryError::InvalidDetail); }
        e.path.make_ascii_lowercase();
        e.container.make_ascii_lowercase();
        if !paths.insert(e.path.clone()) { return Err(DiscoveryError::DuplicatePath); }
    }
    entries.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(entries)
}

struct WindowsBackend;
struct Set(HDEVINFO);
impl Drop for Set { fn drop(&mut self) { unsafe { let _ = SetupDiDestroyDeviceInfoList(self.0); } } }
fn code(e: windows::core::Error) -> i32 { e.code().0 }
fn enumeration_end(error: i32) -> Result<bool, DiscoveryError> {
    if error == ERROR_NO_MORE_ITEMS.to_hresult().0 { Ok(true) } else { Err(DiscoveryError::Enumeration(error)) }
}

impl Backend for WindowsBackend {
    fn entries(&mut self) -> Result<Vec<Entry>, DiscoveryError> {
        unsafe {
            let guid = HidD_GetHidGuid();
            let set = Set(SetupDiGetClassDevsW(Some(&guid), PCWSTR::null(), None, DIGCF_PRESENT | DIGCF_DEVICEINTERFACE).map_err(|e| DiscoveryError::Setup(code(e)))?);
            let mut result = Vec::new();
            let mut i = 0;
            loop {
                let mut data = SP_DEVICE_INTERFACE_DATA { cbSize: size_of::<SP_DEVICE_INTERFACE_DATA>() as u32, ..Default::default() };
                if let Err(e) = SetupDiEnumDeviceInterfaces(set.0, None, &guid, i, &mut data) {
                    if enumeration_end(code(e))? { break; }
                }
                i += 1;
                let mut need = 0;
                let probe = SetupDiGetDeviceInterfaceDetailW(set.0, &data, None, 0, Some(&mut need), None);
                match probe { Err(e) if e.code() == ERROR_INSUFFICIENT_BUFFER.to_hresult() => {}, Err(e) => return Err(DiscoveryError::Detail(code(e))), Ok(()) => return Err(DiscoveryError::InvalidDetail) }
                if need < size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32 || need > 1024 * 1024 { return Err(DiscoveryError::InvalidDetail); }
                let mut buffer = vec![0u32; (need as usize).div_ceil(4)];
                let detail = buffer.as_mut_ptr().cast::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>();
                (*detail).cbSize = size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32;
                let mut node = SP_DEVINFO_DATA { cbSize: size_of::<SP_DEVINFO_DATA>() as u32, ..Default::default() };
                SetupDiGetDeviceInterfaceDetailW(set.0, &data, Some(detail), need, None, Some(&mut node)).map_err(|e| DiscoveryError::Detail(code(e)))?;
                // DevicePath starts at byte offset 4 even when cbSize is 8 on 64-bit Windows.
                let chars = std::slice::from_raw_parts(buffer.as_ptr().cast::<u8>().add(4).cast::<u16>(), (need as usize - 4) / 2);
                let end = chars.iter().position(|c| *c == 0).ok_or(DiscoveryError::InvalidDetail)?;
                let path = String::from_utf16(&chars[..end]).map_err(|_| DiscoveryError::InvalidDetail)?;
                if path.is_empty() { return Err(DiscoveryError::InvalidDetail); }
                let mut property_type = DEVPROPTYPE::default();
                let mut bytes = [0u8; 16];
                let mut size = 0;
                SetupDiGetDevicePropertyW(set.0, &node, &DEVPKEY_Device_ContainerId, &mut property_type, Some(&mut bytes), Some(&mut size), 0)
                    .map_err(|e| DiscoveryError::Container { path: path.clone(), code: Some(code(e)) })?;
                if property_type != DEVPROP_TYPE_GUID || size != 16 { return Err(DiscoveryError::Container { path, code: None }); }
                let container = std::ptr::read_unaligned(bytes.as_ptr().cast::<GUID>());
                if container == GUID::zeroed() { return Err(DiscoveryError::Container { path, code: None }); }
                result.push(Entry { path, container: crate::drivers::sdi::guid_string(&container) });
            }
            Ok(result)
        }
    }

    fn metadata(&mut self, path: &str) -> Result<HidColl, DiscoveryError> {
        let fail = |stage| DiscoveryError::Metadata { path: path.to_owned(), stage };
        let h = open_raw(path, 0, false).ok_or_else(|| fail("open"))?;
        let result = unsafe {
            let mut attr = HIDD_ATTRIBUTES { Size: size_of::<HIDD_ATTRIBUTES>() as u32, ..Default::default() };
            if !HidD_GetAttributes(h, &mut attr) { Err(fail("attributes")) } else {
                let mut pp = PHIDP_PREPARSED_DATA::default();
                if !HidD_GetPreparsedData(h, &mut pp) { Err(fail("preparsed data")) } else {
                    let mut caps = HIDP_CAPS::default();
                    let status = HidP_GetCaps(pp, &mut caps);
                    let _ = HidD_FreePreparsedData(pp);
                    if status != HIDP_STATUS_SUCCESS || attr.VendorID == 0 || attr.ProductID == 0 || caps.UsagePage == 0 { Err(fail("capabilities")) } else {
                        let lower = path.to_ascii_lowercase();
                        let iface = lower.find("&mi_").and_then(|i| i32::from_str_radix(&lower[i+4..].chars().take_while(|c| c.is_ascii_hexdigit()).collect::<String>(), 16).ok()).unwrap_or(-1);
                        Ok(HidColl { path: path.to_owned(), vid: attr.VendorID, pid: attr.ProductID, iface, usage_page: caps.UsagePage, usage_id: caps.Usage, input_len: caps.InputReportByteLength, output_len: caps.OutputReportByteLength, feature_len: caps.FeatureReportByteLength, n_input_value_caps: caps.NumberInputValueCaps, n_feature_value_caps: caps.NumberFeatureValueCaps })
                    }
                }
            }
        };
        unsafe { let _ = CloseHandle(h); }
        result
    }
}
