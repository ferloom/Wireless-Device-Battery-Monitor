//! Exact Windows Bluetooth device-node battery properties; no HID reports are sent.
use crate::drivers::sdi::{DevSet, BT_BATTERY, IS_CONNECTED};
use windows::Win32::Devices::Properties::{DEVPKEY_Device_FriendlyName, DEVPKEY_Device_DeviceDesc};
use crate::device::DeviceStatus;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Node { pub instance: String, pub container: String, pub name: String, pub percent: Option<u8> }

/// Registry of explicitly implemented manual profiles. More profiles require their own identity gates.
pub const WINDOWS_PROFILE: &str = "windows-bt-property-v1";
pub const MCHOSE_PROFILE: &str = "mchose-g3-mouse-8k"; // Stable on-disk profile ID.
pub const PROFILES: &[(&str, &str)] = &[(WINDOWS_PROFILE, "Windows Bluetooth (standard battery property)"), (MCHOSE_PROFILE, "MCHOSE (compatible mice)")];
pub fn profile_at(index: isize) -> Option<&'static str> {
    usize::try_from(index).ok().and_then(|i| PROFILES.get(i)).map(|&(id, _)| id)
}

pub fn snapshot() -> Result<Vec<Node>, String> {
    let mut out = Vec::new();
    for enumerator in ["BTHENUM", "BTHLE", "BTHLEDEVICE"] {
        let set = DevSet::present(Some(enumerator)).ok_or("Bluetooth enumeration failed")?;
        let (nodes, complete) = set.nodes_with_status();
        if !complete { return Err("incomplete Bluetooth enumeration".into()); }
        for n in nodes {
            let Some(container) = n.container() else { continue };
            if container == "{00000000-0000-0000-0000-000000000000}" || n.instance_id.is_empty() { continue; }
            let name = n.string(&DEVPKEY_Device_FriendlyName).or_else(|| n.string(&DEVPKEY_Device_DeviceDesc)).unwrap_or_else(|| "Bluetooth device".into());
            out.push(Node { instance: n.instance_id.clone(), container, name, percent: None });
        }
    }
    Ok(out)
}

fn select_index(nodes: &[Node], selected: &Node) -> Option<usize> {
    if selected.instance.is_empty() || selected.container.is_empty() { return None; }
    let mut matches = nodes.iter().enumerate().filter(|(_, n)| n.instance.eq_ignore_ascii_case(&selected.instance));
    let (index, node) = matches.next()?;
    if matches.next().is_some() || !node.container.eq_ignore_ascii_case(&selected.container) { return None; }
    Some(index)
}
fn exact<'a>(nodes: &'a [Node], selected: &Node) -> Option<&'a Node> {
    let node = &nodes[select_index(nodes, selected)?];
    node.percent.filter(|v| *v <= 100)?;
    Some(node)
}

pub fn test_with(nodes: &[Node], selected: &Node) -> Result<Node, String> {
    read_selected(nodes, selected, |i| nodes[i].percent)
}
fn read_selected(nodes: &[Node], selected: &Node, read: impl FnOnce(usize) -> Option<u8>) -> Result<Node, String> {
    let index = select_index(nodes, selected).ok_or("ambiguous or unavailable device identity")?;
    let percent = read(index).filter(|p| *p <= 100).ok_or("Windows has no battery value")?;
    let mut node = nodes[index].clone();
    node.percent = Some(percent);
    Ok(node)
}
pub fn test(selected: &Node) -> Result<Node, String> {
    let enumerator = selected.instance.split('\\').next().ok_or("invalid instance")?;
    if !["BTHENUM", "BTHLE", "BTHLEDEVICE"].iter().any(|e| enumerator.eq_ignore_ascii_case(e)) { return Err("invalid enumerator".into()); }
    let set = DevSet::present(Some(enumerator)).ok_or("Bluetooth enumeration failed")?;
    let (nodes, complete) = set.nodes_with_status();
    if !complete { return Err("incomplete Bluetooth enumeration".into()); }
    let identities: Vec<_> = nodes.iter().map(|n| Node { instance: n.instance_id.clone(), container: n.container().unwrap_or_default(), name: String::new(), percent: None }).collect();
    let chosen = read_selected(&identities, selected, |index| {
        let n = &nodes[index];
        if n.boolean(&IS_CONNECTED) == Some(false) { return None; }
        n.byte(&BT_BATTERY)
    })?;
    let index = select_index(&identities, selected).ok_or("device unavailable")?;
    let n = &nodes[index];
    let name = n.string(&DEVPKEY_Device_FriendlyName).or_else(|| n.string(&DEVPKEY_Device_DeviceDesc)).unwrap_or_else(|| "Bluetooth device".into());
    Ok(Node { name, ..chosen })
}
fn hex(s: &str) -> String { s.as_bytes().iter().map(|b| format!("{b:02x}")).collect() }
fn unhex(s: &str) -> Option<String> {
    if s.len() % 2 != 0 || s.len() > 4096 { return None; }
    String::from_utf8(s.as_bytes().chunks_exact(2).map(|c| u8::from_str_radix(std::str::from_utf8(c).ok()?, 16).ok()).collect::<Option<Vec<_>>>()?).ok()
}
fn encode(n: &Node) -> String { format!("batteryhub-windows-bt-v1\ninstance={}\ncontainer={}\n", hex(&n.instance), hex(&n.container)) }
fn decode(s: &str) -> Option<Node> {
    let mut l = s.lines();
    if l.next()? != "batteryhub-windows-bt-v1" { return None; }
    let instance = unhex(l.next()?.strip_prefix("instance=")?)?;
    let container = unhex(l.next()?.strip_prefix("container=")?)?;
    if l.next().is_some() || instance.is_empty() || container.is_empty() || !["BTHENUM\\", "BTHLE\\", "BTHLEDEVICE\\"].iter().any(|p| instance.to_ascii_uppercase().starts_with(p)) { return None; }
    Some(Node { instance, container, name: String::new(), percent: None })
}
fn dir() -> Option<std::path::PathBuf> { Some(std::path::PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("BatteryHub").join("manual-windows-bt")) }
pub fn save_to(n: &Node, dir: &std::path::Path) -> std::io::Result<std::path::PathBuf> {
    std::fs::create_dir_all(dir)?;
    // A collision is checked against the complete identity before reuse.
    let mut hash = 0xcbf29ce484222325u64;
    for b in n.instance.to_ascii_lowercase().bytes().chain([0]).chain(n.container.to_ascii_lowercase().bytes()) { hash = (hash ^ u64::from(b)).wrapping_mul(0x100000001b3); }
    let path = dir.join(format!("{hash:016x}.txt"));
    let data = encode(n);
    match crate::manual_mchose::atomic_create(&path, data.as_bytes()) {
        Ok(()) => {},
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            let old = std::fs::read_to_string(&path)?;
            let old = decode(&old).ok_or_else(|| std::io::Error::other("invalid existing record"))?;
            if !old.instance.eq_ignore_ascii_case(&n.instance) || !old.container.eq_ignore_ascii_case(&n.container) { return Err(std::io::Error::other("record collision")); }
        },
        Err(e) => return Err(e),
    }
    Ok(path)
}
pub fn save(n: &Node) -> Result<std::path::PathBuf, String> {
    save_with(n, &dir().ok_or("LOCALAPPDATA unavailable")?, test)
}
fn save_with(n: &Node, directory: &std::path::Path, read: impl FnOnce(&Node) -> Result<Node, String>) -> Result<std::path::PathBuf, String> {
    let current = read(n)?;
    if !current.instance.eq_ignore_ascii_case(&n.instance) || !current.container.eq_ignore_ascii_case(&n.container) || current.percent.is_none_or(|p| p > 100) { return Err("identity or reading changed".into()); }
    save_to(&current, directory).map_err(|e| e.to_string())
}
fn records(dir: &std::path::Path) -> Vec<Node> {
    std::fs::read_dir(dir).into_iter().flatten().flatten().filter_map(|entry| {
        let m = entry.metadata().ok()?;
        if !m.is_file() || m.len() > 16384 { return None; }
        decode(&std::fs::read_to_string(entry.path()).ok()?)
    }).collect()
}
fn append_with(out: &mut Vec<DeviceStatus>, bindings: &[Node], nodes: &[Node]) {
    for binding in bindings {
        let Some(node) = exact(nodes, binding) else { continue };
        // The automatic Bluetooth fallback groups nodes by container; it may have
        // chosen a different service node. Keep this exact-node reading separate.
        let key = format!("manual-bt:{}", hex(&node.instance.to_ascii_lowercase()));
        if out.iter().any(|d| d.key.eq_ignore_ascii_case(&key)) { continue; }
        out.push(DeviceStatus { key, name: node.name.clone(), via: "Windows Bluetooth property (cached)".into(), percent: node.percent.unwrap() as i32, ..Default::default() });
    }
}
pub fn append_saved(out: &mut Vec<DeviceStatus>) {
    let Some(dir) = dir() else { return };
    let bindings = records(&dir);
    if bindings.is_empty() { return; }
    for binding in &bindings {
        if let Ok(node) = test(binding) { append_with(out, std::slice::from_ref(binding), &[node]); }
    }
}

#[cfg(test)] mod tests {
    use super::*;
    fn node(id: &str, container: &str, p: u8) -> Node { Node { instance: format!("BTHENUM\\{id}"), container: container.into(), name: id.into(), percent: Some(p) } }
    #[test] fn selected_node_and_restart_are_exact_and_fail_closed() {
        let a = node("samevid_A", "A", 30); let b = node("samevid_B", "B", 80);
        let selected = test_with(&[a.clone(), b.clone()], &a).unwrap();
        let record = decode(&encode(&selected)).unwrap();
        let mut out = vec![]; append_with(&mut out, &[record.clone()], &[b.clone()]); assert!(out.is_empty());
        append_with(&mut out, &[record.clone()], &[b.clone(), a.clone()]); assert_eq!(out[0].percent, 30);
        assert!(test_with(&[b.clone()], &a).is_err());
        assert!(test_with(&[a.clone(), a.clone()], &a).is_err());
        let mut changed = a.clone(); changed.container = "B".into(); assert!(test_with(&[changed], &a).is_err());
        let mut missing = a.clone(); missing.percent = None; assert!(test_with(&[missing], &a).is_err());
        let nodes = [b.clone(), a.clone()];
        assert_eq!(read_selected(&nodes, &a, |i| { assert_eq!(i, 1); Some(33) }).unwrap().percent, Some(33));
        assert!(read_selected(&[b], &a, |_| panic!("must not read an unrelated node")).is_err());
    }
    #[test] fn save_reload_and_reconnect_use_same_path() {
        let base = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".codex-test-target").join(format!("batteryhub-standard-test-{}", std::process::id()));
        std::fs::create_dir_all(&base).unwrap();
        let a = node("device", "container", 42);
        assert!(save_with(&a, &base, |_| Err("cancelled".into())).is_err());
        assert!(records(&base).is_empty());
        let path = save_with(&a, &base, |selected| test_with(&[a.clone()], selected)).unwrap();
        let bindings = records(&base);
        assert_eq!(bindings.len(), 1);
        let mut out = vec![];
        append_with(&mut out, &bindings, &[]); assert!(out.is_empty());
        let mut later = a.clone(); later.percent = Some(70);
        append_with(&mut out, &bindings, &[later]); assert_eq!(out[0].percent, 70);
        std::fs::remove_file(path).unwrap(); std::fs::remove_dir(base).unwrap();
    }
}

#[cfg(test)]
mod profile_selection_tests {
    use super::*;

    #[test]
    fn menu_and_test_dispatch_use_the_same_profile_ids() {
        assert_eq!(profile_at(0), Some(WINDOWS_PROFILE));
        assert_eq!(profile_at(1), Some(MCHOSE_PROFILE));
        assert_eq!(profile_at(-1), None);
        assert_eq!(profile_at(PROFILES.len() as isize), None);
    }
}