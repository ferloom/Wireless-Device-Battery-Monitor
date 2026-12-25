//! The battery devices an add-on reads (docs/ADDONS.md, "Support for a device"): it says their
//! levels, and they are devices like those BatteryHub reads itself, with a card, a history and
//! warnings. Nothing of any add-on is in here.
use super::*;
use std::sync::Mutex;
use windows::Data::Json::JsonObject;
use windows::core::HSTRING;

/// An add-on said other devices, or other levels.
pub(super) const WM_DEVICES: u32 = WM_APP + 42;

/// Their keys: `by-addon:<add-on>:<its key>`.
const PREFIX: &str = "by-addon:";
/// More than anyone has; what is over it is left out.
const MOST: u32 = 16;

static SAID: Mutex<Vec<(String, Vec<DeviceStatus>)>> = Mutex::new(Vec::new());

/// What a line of the add-on `id` says about devices; true when that is what it is about.
pub(super) fn take_in(id: &str, o: &JsonObject) -> bool {
    let Ok(list) = o.GetNamedArray(&HSTRING::from("devices")) else { return false };
    let mut now: Vec<DeviceStatus> = Vec::new();
    for d in (0..list.Size().unwrap_or(0).min(MOST)).filter_map(|i| device(id, &list.GetObjectAt(i).ok()?)) {
        if !now.iter().any(|n| n.key == d.key) {
            now.push(d);
        }
    }
    keep(id, now);
    true
}

/// The add-on ended: nobody reads its devices.
pub(super) fn gone(id: &str) {
    keep(id, Vec::new());
}

fn keep(id: &str, now: Vec<DeviceStatus>) {
    let mut all = SAID.lock().unwrap_or_else(|e| e.into_inner());
    let was = all.iter().position(|s| s.0 == id).map(|i| all.swap_remove(i).1).unwrap_or_default();
    let what = |l: &[DeviceStatus]| l.iter().map(|d| (d.key.clone(), d.name.clone(), d.via.clone(), d.kind, d.percent, d.charging, d.full, d.asleep, d.connected)).collect::<Vec<_>>();
    let other = what(&was) != what(&now);
    if !now.is_empty() {
        all.push((id.to_owned(), now));
    }
    drop(all);
    if other {
        drawn::post(WM_DEVICES);
    }
}

/// One of the `devices`; none without a key and a name.
fn device(id: &str, o: &JsonObject) -> Option<DeviceStatus> {
    // Another program says these: no line breaks (the keys are kept in lists), and only so long.
    let text = |k: &str| o.GetNamedString(&HSTRING::from(k)).map(|v| v.to_string().chars().filter(|c| !c.is_control()).take(48).collect::<String>().trim().to_owned()).unwrap_or_default();
    let flag = |k: &str, unsaid: bool| o.GetNamedBoolean(&HSTRING::from(k)).unwrap_or(unsaid);
    let key: String = text("key").chars().filter(|c| c.is_ascii_alphanumeric() || "-_.:".contains(*c)).collect();
    let name = text("name");
    if key.is_empty() || name.is_empty() {
        return None;
    }
    let percent = o.GetNamedNumber(&HSTRING::from("percent")).ok().filter(|p| (0.0..=100.0).contains(p)).map_or(-1, |p| p.round() as i32);
    let power = flag("charging", false);
    Some(DeviceStatus {
        key: format!("{PREFIX}{id}:{key}"),
        name,
        via: text("via"),
        kind: addon_host::kind_of(&text("kind")).unwrap_or_default(),
        percent,
        charging: power && percent < 100,
        full: power && percent == 100,
        asleep: flag("asleep", false),
        connected: flag("connected", true),
        ..Default::default()
    })
}

/// The devices the add-ons that run say there are.
pub(super) fn all() -> Vec<DeviceStatus> {
    SAID.lock().unwrap_or_else(|e| e.into_inner()).iter().flat_map(|s| s.1.clone()).collect()
}

impl App {
    /// The add-ons said something else: their devices are read anew, and one that is not said any
    /// more counts as switched off.
    pub(super) fn on_addon_devices(&mut self) {
        let mut fresh = all();
        let away: Vec<DeviceStatus> = self
            .devices
            .iter()
            .filter(|(k, _)| k.starts_with(PREFIX) && !fresh.iter().any(|d| d.key == **k))
            .map(|(_, t)| DeviceStatus { connected: false, ..t.status.clone() })
            .collect();
        fresh.extend(away);
        self.canonicalize(&mut fresh);
        self.keep_other_connections(&mut fresh);
        self.merge(fresh);
    }
}

#[cfg(test)]
#[test]
fn an_add_on_says_the_devices_it_reads() {
    let say = |s: &str| take_in("t", &JsonObject::Parse(&HSTRING::from(s)).unwrap());
    let mine = || all().into_iter().filter(|d| d.key.starts_with("by-addon:t:")).collect::<Vec<_>>();
    assert!(!say(r#"{"text":"23 ms"}"#));
    assert!(say(r#"{"devices":[{"key":"m 1\n","name":"My\nMouse","kind":"mouse","percent":55.4,"charging":true,"via":"2.4 GHz"},
        {"key":"m1","name":"Again"},{"key":"k","name":"Pad","kind":"Controller","percent":101},{"key":"","name":"None"},{"key":"x"}]}"#));
    let d = mine();
    assert_eq!(d.len(), 2);
    assert_eq!((d[0].key.as_str(), d[0].name.as_str(), d[0].kind, d[0].percent, d[0].charging, d[0].full, d[0].connected), ("by-addon:t:m1", "MyMouse", DeviceKind::Mouse, 55, true, false, true));
    assert_eq!((d[1].kind, d[1].percent), (DeviceKind::Gamepad, -1));
    // Not among what an add-on shows of itself: it has the settings of a device.
    assert!(!addon_host::is_device_key(&d[0].key) && !d[0].is_system());
    say(r#"{"devices":[{"key":"m1","name":"M","percent":100,"charging":true}]}"#);
    assert!(mine()[0].full && !mine()[0].charging && mine()[0].kind == DeviceKind::Other);
    gone("t");
    assert!(mine().is_empty());
}
