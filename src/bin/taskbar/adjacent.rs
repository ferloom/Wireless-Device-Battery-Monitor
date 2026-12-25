//! Share only the drawing of the icon. Never remove a sensor window or its hit target.
use super::*;

#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub(super) enum Role {
    #[default]
    Single,
    Left,
    Right,
}

// Sorted by physical x, not the order of readings or the settings list.
fn pairs(row: &[(&str, i32, i32, i32)], snap: i32, partners: impl Fn(&str, &str) -> bool) -> Vec<Role> {
    let mut roles = vec![Role::Single; row.len()];
    for (i, pair) in row.windows(2).enumerate() {
        let (a, _, end, y) = pair[0];
        let (b, start, _, next_y) = pair[1];
        if roles[i] == Role::Single && partners(a, b) && (-1..=snap).contains(&(start-end)) && (y-next_y).abs() <= snap {
            roles[i] = Role::Left;
            roles[i+1] = Role::Right;
        }
    }
    roles
}

impl App {
    pub(super) fn adjacent_icons(&self) -> HashMap<isize,Role> {
        let mut roles = HashMap::new();
        if !drawn::share_adjacent() { return roles; }
        for bar in std::iter::once(self.taskbar).chain(self.mirrors.iter().map(|m| m.0)) {
            let widgets = self.widgets_on(bar);
            let live = self.sensor_list(bar).iter().map(drawn::slot_of).collect::<Vec<_>>();
            let row = widgets.iter().map(|&(h,x,w)| {
                let slot = self.sensor_kinds.get(&(h.0 as isize)).copied().unwrap_or("");
                let visible = live.contains(&slot) && !self.leaving(h) && !float::is_out(self,h);
                let y = self.widget_rect(bar,h).map_or(0, |r| (r.1+r.3)/2);
                (if visible {slot} else {""}, x, x+w, y)
            }).collect::<Vec<_>>();
            for ((h,_,_), role) in widgets.into_iter().zip(pairs(&row, (SNAP * bar_scale(bar)) as i32, drawn::partners)) {
                if role != Role::Single { roles.insert(h.0 as isize,role); }
            }
        }
        roles
    }
}

pub(super) fn plate(row: &[&str], partners: impl Fn(&str, &str) -> bool) -> Vec<Role> {
    pairs(&row.iter().enumerate().map(|(i,k)| (*k,i as i32,i as i32+1,0)).collect::<Vec<_>>(), 0, partners)
}

#[cfg(test)]
mod tests {
    use super::*;
    use Role::*;
    fn matching(a: &str, b: &str) -> bool {
        a.strip_suffix("-temp") == Some(b) || b.strip_suffix("-temp") == Some(a)
    }
    fn plate(row: &[&str]) -> Vec<Role> { super::plate(row, matching) }
    #[test]
    fn adjacent_order_is_physical_and_only_matches_siblings() {
        assert_eq!(plate(&["first-temp","first","second","second-temp"]), [Left,Right,Left,Right]);
        assert_eq!(plate(&["first","first-temp","second-temp","second"]), [Left,Right,Left,Right]);
        assert_eq!(plate(&["first","mem","first-temp","second","net","second-temp"]),[Single;6]);
        assert_eq!(plate(&["first"]),[Single]);
    }
    #[test]
    fn separated_overlapping_and_other_rows_stay_independent() {
        let check = |x,y| pairs(&[("second",10,60,20),("second-temp",x,x+50,y)],10, matching);
        assert_eq!(check(64,20),[Left,Right]);
        assert_eq!(check(71,20),[Single;2]);
        assert_eq!(check(60,60),[Single;2]);
        assert_eq!(check(40,20),[Single;2]);
    }
}
