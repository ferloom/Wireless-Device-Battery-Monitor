//! Experimental safety gate for manual discovery. This is not connected to a hardware reader.
//!
//! A caller must provide a complete, current snapshot of the selected physical container.
//! `hid::scoped::enumerate_selected` supplies a checked snapshot; `hid::enum_hid` does not.
//! The existing generic reader is not suitable for this feature. This model must not be used to
//! enable testing, saving, or automatic polling of real devices without a suitable reader.

use crate::hid::HidColl;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Choice {
    Generic,
    Brand(String),
}

/// Identity of one particular collection. VID/PID alone do not identify a physical device.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Identity {
    pub path: String,
    pub container: String,
    pub vid: u16,
    pub pid: u16,
    pub iface: i32,
    pub usage_page: u16,
    pub usage_id: u16,
}

#[derive(Clone, Debug)]
pub struct Interface {
    pub collection: HidColl,
    pub container: Option<String>,
}

pub struct Snapshot {
    /// True only if enumeration and all properties of the selected container are complete.
    /// The caller must establish membership independently; unresolved potential members are errors.
    pub complete: bool,
    pub interfaces: Vec<Interface>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Confirmed {
    pub identity: Identity,
    pub choice: Choice,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TestResult {
    NotSupported,
    NoReading,
    Reading(u8),
}

fn same(a: &str, b: &str) -> bool {
    a.eq_ignore_ascii_case(b)
}

/// Return the exact eligible collection. Unknown or inconsistent membership fails closed.
fn eligible<'a>(snapshot: &'a Snapshot, id: &Identity) -> Option<&'a HidColl> {
    if !snapshot.complete || id.path.is_empty() || id.container.is_empty() || id.vid == 0 || id.pid == 0 {
        return None;
    }
    let mut matches = snapshot.interfaces.iter().filter(|i| same(&i.collection.path, &id.path));
    let selected = matches.next()?;
    if matches.next().is_some() || !same(selected.container.as_deref()?, &id.container) {
        return None;
    }
    let c = &selected.collection;
    if (c.vid, c.pid, c.iface, c.usage_page, c.usage_id) != (id.vid, id.pid, id.iface, id.usage_page, id.usage_id)
        || c.iface < 0
        // Only common input device collections are even candidates. Vendor and power pages are not.
        || !matches!((c.usage_page, c.usage_id), (1, 2 | 4 | 5 | 6) | (0x0c, 1))
        || (c.n_feature_value_caps == 0 && c.n_input_value_caps == 0)
    {
        return None;
    }
    // A tablet or power device can expose multiple collections. Never read any member of such
    // a container, including when it shares a VID/PID with an unrelated physical device.
    if snapshot.interfaces.iter().any(|i| {
        same(i.container.as_deref().unwrap_or_default(), &id.container)
            && matches!(i.collection.usage_page, 0 | 0x0d | 0x84 | 0x85)
    }) {
        return None;
    }
    Some(c)
}

#[derive(Default)]
pub struct Selection {
    identity: Option<Identity>,
    choice: Option<Choice>,
    confirmed: Option<Confirmed>,
    tested_members: Option<Vec<(String, u16, u16, i32, u16, u16, u16, u16)>>,
}

fn members(snapshot: &Snapshot, id: &Identity) -> Vec<(String, u16, u16, i32, u16, u16, u16, u16)> {
    let mut members: Vec<_> = snapshot.interfaces.iter()
        .filter(|i| i.container.as_deref().is_some_and(|c| same(c, &id.container)))
        .map(|i| {
            let c = &i.collection;
            (c.path.to_ascii_lowercase(), c.vid, c.pid, c.iface, c.usage_page, c.usage_id,
             c.n_feature_value_caps, c.n_input_value_caps)
        }).collect();
    members.sort();
    members
}

impl Selection {
    pub fn select_device(&mut self, identity: Option<Identity>) {
        self.identity = identity;
        self.confirmed = None;
        self.tested_members = None;
    }

    pub fn select_choice(&mut self, choice: Option<Choice>) {
        self.choice = choice;
        self.confirmed = None;
        self.tested_members = None;
    }

    /// The callback is a mock until a separately reviewed, exact-interface standard reader exists.
    pub fn test(&mut self, snapshot: &Snapshot, mut read: impl FnMut(&HidColl) -> Option<i32>) -> TestResult {
        self.confirmed = None;
        self.tested_members = None;
        let (Some(id), Some(Choice::Generic)) = (&self.identity, &self.choice) else { return TestResult::NotSupported };
        let Some(c) = eligible(snapshot, id) else { return TestResult::NotSupported };
        let Some(percent) = read(c).filter(|p| (0..=100).contains(p)) else { return TestResult::NoReading };
        self.confirmed = Some(Confirmed { identity: id.clone(), choice: Choice::Generic });
        self.tested_members = Some(members(snapshot, id));
        TestResult::Reading(percent as u8)
    }

    /// A changed or incomplete snapshot revokes confirmation before any future save or read.
    pub fn confirm(&mut self, snapshot: &Snapshot) -> Option<&Confirmed> {
        let valid = self.confirmed.as_ref().is_some_and(|confirmed| {
            eligible(snapshot, &confirmed.identity).is_some()
                && self.tested_members.as_ref().is_some_and(|m| *m == members(snapshot, &confirmed.identity))
        });
        if !valid {
            self.confirmed = None;
            self.tested_members = None;
        }
        self.confirmed.as_ref()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn interface(path: &str, container: Option<&str>, page: u16) -> Interface {
        Interface { collection: HidColl { path: path.into(), vid: 1, pid: 2, iface: 1, usage_page: page, usage_id: 2, n_feature_value_caps: 1, ..Default::default() }, container: container.map(str::to_owned) }
    }
    fn id() -> Identity {
        Identity { path: "first".into(), container: "container-a".into(), vid: 1, pid: 2, iface: 1, usage_page: 1, usage_id: 2 }
    }
    fn snapshot(interfaces: Vec<Interface>) -> Snapshot { Snapshot { complete: true, interfaces } }
    fn selection() -> Selection {
        let mut s = Selection::default();
        s.select_device(Some(id()));
        s.select_choice(Some(Choice::Generic));
        s
    }
    fn no_read(_: &HidColl) -> Option<i32> { panic!("unsafe reader call") }

    #[test]
    fn tests_only_selected_interface_and_invalidates_confirmation() {
        let snap = snapshot(vec![interface("first", Some("container-a"), 1), interface("second", Some("container-b"), 1)]);
        let mut s = selection();
        assert!(s.confirm(&snap).is_none());
        assert_eq!(s.test(&snap, |c| { assert_eq!(c.path, "first"); Some(42) }), TestResult::Reading(42));
        assert_eq!(s.confirm(&snap).unwrap().identity, id());
        s.select_choice(Some(Choice::Brand("Example".into())));
        assert!(s.confirm(&snap).is_none());
        assert_eq!(s.test(&snap, no_read), TestResult::NotSupported);
        s.select_choice(Some(Choice::Generic));
        assert_eq!(s.test(&snap, |_| Some(101)), TestResult::NoReading);
        assert!(s.confirm(&snap).is_none());
    }

    #[test]
    fn ambiguous_incomplete_or_dangerous_snapshots_never_read() {
        let mut s = selection();
        let mut incomplete = snapshot(vec![interface("first", Some("container-a"), 1)]);
        incomplete.complete = false;
        assert_eq!(s.test(&incomplete, no_read), TestResult::NotSupported);
        for interfaces in [
            vec![interface("other", Some("container-a"), 1)],
            vec![interface("first", Some("container-a"), 1), interface("FIRST", Some("container-a"), 1)],
            vec![interface("first", None, 1)],
            vec![interface("first", Some("wrong-container"), 1)],
            vec![interface("first", Some("container-a"), 1), interface("tablet", Some("container-a"), 0x0d)],
            vec![interface("first", Some("container-a"), 1), interface("power", Some("container-a"), 0x85)],
        ] { assert_eq!(s.test(&snapshot(interfaces), no_read), TestResult::NotSupported); }
        // Another physical device with the same VID/PID does not identify this one as a tablet.
        let snap = snapshot(vec![interface("first", Some("container-a"), 1), interface("tablet", Some("container-b"), 0x0d)]);
        assert_eq!(s.test(&snap, |_| Some(9)), TestResult::Reading(9));
        let unrelated_unknown = snapshot(vec![interface("first", Some("container-a"), 1), interface("unknown", None, 1)]);
        assert_eq!(s.test(&unrelated_unknown, |_| Some(9)), TestResult::Reading(9));
        let new_member = snapshot(vec![interface("first", Some("container-a"), 1), interface("new", Some("container-a"), 1)]);
        assert!(s.confirm(&new_member).is_none());
        let changed = snapshot(vec![interface("first", Some("new-container"), 1)]);
        assert!(s.confirm(&changed).is_none());
    }

    #[test]
    fn identity_changes_and_forbidden_selected_pages_never_read() {
        let mut s = selection();
        for change in 0..7 {
            let mut candidate = interface("first", Some("container-a"), 1);
            match change {
                0 => candidate.collection.vid = 3,
                1 => candidate.collection.pid = 3,
                2 => candidate.collection.iface = 2,
                3 => candidate.collection.usage_id = 6,
                4 => candidate.collection.usage_page = 0x0d,
                5 => candidate.collection.usage_page = 0x84,
                _ => candidate.collection.usage_page = 0xff00,
            }
            assert_eq!(s.test(&snapshot(vec![candidate]), no_read), TestResult::NotSupported);
        }
        let snap = snapshot(vec![interface("first", Some("container-a"), 1)]);
        assert_eq!(s.test(&snap, |_| Some(50)), TestResult::Reading(50));
        assert!(s.confirm(&snapshot(vec![])).is_none());
        assert!(s.confirm(&snap).is_none(), "restoring a snapshot must not restore confirmation");
        s.select_device(None);
        assert!(s.confirm(&snap).is_none());
    }
}
