//! Settings of the WAIZOWL OGM PRO V2 on its 2.4 GHz receiver (1915:0728) and its USB cable
//! (1915:07A0), read from the public Owlnest web configurator (owlnest.waizowl.com); every setting
//! offered here was written, read back and restored on an OGM PRO V2, both ways. Frames as in [`crate::drivers::waizowl_ogm`]: 64 bytes on
//! FF0A:0001, the last one a checksum, replies included. Byte 2 is 0x80 + the length of the data.
//!
//!   01 00 81 01   the receiver itself: byte 4 bit 3 = the mouse is awake, bytes 11..15 = its model
//!   44 00 81 01   the settings: 44 00 A5 01 and 37 bytes. The same block with byte 3 = 2 writes them.
//!   4A 00 81 01   keep them in the mouse's memory, sent after every confirmed change
//!
//! On the cable the mouse answers itself: 04 and 0A instead of 44 and 4A, and its model is in
//! bytes 4..8 of the reply to 00 00 81 00. It refuses more than 1000 Hz there.
//!
//!   4      flags: 40 high speed, 20 Motion Sync, 10 ripple control, 02 competitive, 01 angle snapping
//!   5      polling rate, 0..=6 = 125, 250, 500, 1000, 2000, 4000, 8000 Hz
//!   6, 7   DPI levels in use (one bit each, five places), place of the active one
//!   8..28  five places of X and Y DPI, u16 LE
//!   28     lift-off distance, 1 or 2 mm
//!   35     seconds until the mouse sleeps, u16 LE
//!   39     click debounce, ms
//!
//! Bits and bytes not listed are written back as they were read. The receiver also serves other OGM
//! and Cloud mice, and some of them keep a longer block with the last four rows elsewhere: a model
//! that is not in [`MODELS`] is never written to, and keeps its battery level only.
use super::*;
use crate::device::DeviceStatus;
use crate::drivers::openmouse::bytech::advanced::{Edit, Settings, WorkMode};
use crate::drivers::waizowl_ogm::request;

pub const RECEIVER: (u16, u16) = (0x1915, 0x0728);
pub const CABLE: (u16, u16) = (0x1915, 0x07A0);
pub const FAMILY: &str = "waizowl-ogm";
/// Longest click debounce Owlnest offers, in ms.
pub const DEBOUNCE_MAX: u8 = 20;
/// The mouse has no fourth mode; the last one is Owlnest's "Compete".
pub const MODES: [WorkMode; 3] = [WorkMode::Normal, WorkMode::HighSpeed, WorkMode::Gaming];

/// Model ids, both sold as OGM PRO V2.
const MODELS: [[u8; 4]; 2] = [[0xF3, 0x07, 0, 0], [0xF5, 0x07, 0, 0]];
const MODEL_NAME: &str = "WAIZOWL OGM PRO V2";

const STATUS: [u8; 4] = [0x01, 0x00, 0x81, 0x01];
const VERSION: [u8; 4] = [0x00, 0x00, 0x81, 0x00];
const SETTINGS: u8 = 0x04;
const SAVE: u8 = 0x0A;

const PLACES: usize = 5;
const DPI: (u16, u16, u16) = (100, 30_000, 50);
/// (Hz, byte 5). Owlnest leaves 250 Hz out, but the button of the mouse stops there too. The first four
/// also on the cable.
const RATES: [(u16, u8); 7] = [(125, 0), (250, 1), (500, 2), (1000, 3), (2000, 4), (4000, 5), (8000, 6)];
/// (level of the Mouse tab, mm)
const LIFT_OFF: [(u16, u8); 2] = [(1, 1), (3, 2)];
/// 1 to 15 minutes, as in Owlnest.
const SLEEP: [u16; 15] = [60, 120, 180, 240, 300, 360, 420, 480, 540, 600, 660, 720, 780, 840, 900];

const HIGH_SPEED: u8 = 0x40;
const MOTION: u8 = 0x20;
const RIPPLE: u8 = 0x10;
const COMPETE: u8 = 0x02;
const ANGLE: u8 = 0x01;

/// How the mouse is connected.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Way {
    Receiver,
    Cable,
}

impl Way {
    fn of(hw: (u16, u16)) -> Option<Self> {
        match hw {
            RECEIVER => Some(Self::Receiver),
            CABLE => Some(Self::Cable),
            _ => None,
        }
    }

    /// The command as this connection takes it: the receiver passes on those with bit 40.
    fn command(self, code: u8) -> u8 {
        if self == Self::Receiver { code | 0x40 } else { code }
    }

    fn rates(self) -> &'static [(u16, u8)] {
        if self == Self::Receiver { &RATES } else { &RATES[..4] }
    }
}

/// Whether this is a mouse whose settings are known, and awake.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Link {
    way: Way,
    pub awake: bool,
    /// The settings of this model are known.
    pub known: bool,
}

pub(crate) fn intact(r: &[u8]) -> bool {
    r.len() == 64 && r[..] == request(&r[..63])[1..]
}

fn ask(io: &dyn HidIo, frame: &[u8], accept: impl Fn(&[u8]) -> bool) -> Option<Vec<u8>> {
    // Every program that has the receiver open gets every reply, so other ones may come first.
    (0..3).find_map(|_| ask_matching(io, &request(frame), 300, 12, |r| intact(r) && accept(r)))
}

/// From the receiver's status.
pub(crate) fn awake(r: &[u8]) -> bool {
    r[4] & 8 != 0
}

/// The receiver knows both without asking the mouse; None for other hardware or no answer.
pub(crate) fn link(io: &dyn HidIo, hw: (u16, u16)) -> Option<Link> {
    let way = Way::of(hw)?;
    let (awake, model) = match way {
        Way::Receiver => {
            let r = ask(io, &STATUS, |r| r[0] == STATUS[0] && r[2] == 0x8C && r[3] == 1)?;
            (awake(&r), r[11..15].to_vec())
        }
        Way::Cable => (true, ask(io, &VERSION, |r| r[0] == VERSION[0] && r[2] == 0x9A && r[3] == 0)?[4..8].to_vec()),
    };
    Some(Link { way, awake, known: MODELS.iter().any(|m| model == *m) })
}

/// The settings as the mouse keeps them: a whole reply.
#[derive(Clone, PartialEq, Eq, Debug)]
struct Block([u8; 64]);

impl Block {
    /// The first four bytes and the checksum aside: those differ between reading and writing.
    fn data(&self) -> &[u8] {
        &self.0[4..63]
    }

    fn word(&self, at: usize) -> u16 {
        u16::from_le_bytes([self.0[at], self.0[at + 1]])
    }

    fn set_word(&mut self, at: usize, value: u16) {
        self.0[at..at + 2].copy_from_slice(&value.to_le_bytes());
    }

    /// The places in use, in the mouse's order.
    fn places(&self) -> Vec<usize> {
        (0..PLACES).filter(|p| self.0[6] & (1 << p) != 0).collect()
    }

    fn dpi(&self) -> Option<DpiState> {
        let places = self.places();
        let active = places.iter().position(|p| *p == usize::from(self.0[7]))?;
        make_dpi_state(&places.iter().map(|p| self.word(8 + 4 * p)).collect::<Vec<_>>(), active)
    }

    /// Both axes: BatteryHub has one value for a level.
    fn set_dpi(&mut self, place: usize, value: u16) {
        self.set_word(8 + 4 * place, value);
        self.set_word(10 + 4 * place, value);
    }

    fn change_dpi(&mut self, change: StageChange) -> Option<()> {
        let places = self.places();
        let valid = |v: u16| (DPI.0..=DPI.1).contains(&v) && v.is_multiple_of(DPI.2);
        match change {
            StageChange::Set { slot, dpi } if valid(dpi) => self.set_dpi(*places.get(slot)?, dpi),
            StageChange::Add(dpi) if valid(dpi) => {
                let free = (0..PLACES).find(|p| !places.contains(p))?;
                self.0[6] |= 1 << free;
                self.set_dpi(free, dpi);
            }
            StageChange::Remove(slot) if places.len() > 1 => {
                let gone = *places.get(slot)?;
                self.0[6] &= !(1 << gone);
                if usize::from(self.0[7]) == gone {
                    let left = self.places();
                    self.0[7] = *left.iter().find(|p| **p > gone).or(left.first())? as u8;
                }
            }
            StageChange::Select(slot) => self.0[7] = *places.get(slot)? as u8,
            _ => return None,
        }
        Some(())
    }

    fn rate(&self) -> Option<u16> {
        RATES.iter().find(|r| r.1 == self.0[5]).map(|r| r.0)
    }

    fn set_rate(&mut self, hz: u16, way: Way) -> Option<()> {
        self.0[5] = way.rates().iter().find(|r| r.0 == hz)?.1;
        if hz >= 2000 {
            self.0[4] |= HIGH_SPEED; // Owlnest turns it on for these rates too
        }
        Some(())
    }

    fn settings(&self) -> Settings {
        let on = |mask: u8| self.0[4] & mask != 0;
        Settings {
            mode: if on(COMPETE) {
                WorkMode::Gaming
            } else if on(HIGH_SPEED) {
                WorkMode::HighSpeed
            } else {
                WorkMode::Normal
            },
            debounce: self.0[39],
            motion: on(MOTION),
            smoothing: on(RIPPLE),
            angle: on(ANGLE),
        }
    }

    fn edit(&mut self, edit: Edit) -> Option<()> {
        let (mask, bits) = match edit {
            Edit::Debounce(ms) if ms <= DEBOUNCE_MAX => {
                self.0[39] = ms;
                return Some(());
            }
            Edit::Debounce(_) => return None,
            // "Compete" includes high speed; without high speed there is no "Compete".
            Edit::Mode(WorkMode::Normal) => (HIGH_SPEED | COMPETE, 0),
            Edit::Mode(WorkMode::HighSpeed) => (HIGH_SPEED | COMPETE, HIGH_SPEED),
            Edit::Mode(WorkMode::Gaming) => (HIGH_SPEED | COMPETE, HIGH_SPEED | COMPETE),
            Edit::Mode(WorkMode::Berserk) => return None,
            Edit::Motion(on) => (MOTION, if on { MOTION } else { 0 }),
            Edit::Smoothing(on) => (RIPPLE, if on { RIPPLE } else { 0 }),
            Edit::Angle(on) => (ANGLE, if on { ANGLE } else { 0 }),
        };
        self.0[4] = self.0[4] & !mask | bits;
        Some(())
    }
}

fn read(io: &dyn HidIo, way: Way) -> Option<Block> {
    let code = way.command(SETTINGS);
    let r = ask(io, &[code, 0, 0x81, 1], |r| r[..4] == [code, 0, 0xA5, 1])?;
    r.try_into().ok().map(Block).filter(|b| !b.places().is_empty())
}

/// What to do to the settings; None: the mouse does not offer that.
type Change<'a> = &'a dyn Fn(&mut Block) -> Option<()>;

/// Reads the settings, or changes them. The change counts once the mouse reports it itself.
fn exchange(io: &dyn HidIo, hw: (u16, u16), change: Option<Change>) -> Option<Block> {
    let Link { way, known, .. } = link(io, hw)?;
    if !known {
        return None;
    }
    let before = read(io, way)?;
    let Some(change) = change else { return Some(before) };
    let mut wanted = before.clone();
    change(&mut wanted)?;
    if wanted == before {
        return Some(before);
    }
    wanted.0[3] = 2;
    // Whole values, no steps: writing them again after a lost answer changes nothing more.
    let _ = ask(io, &wanted.0[..63], |r| r[..4] == wanted.0[..4]);
    let after = read(io, way)?;
    if after.data() != wanted.data() {
        return None;
    }
    let save = way.command(SAVE);
    let _ = ask(io, &[save, 0, 0x81, 1], |r| r[0] == save && r[2] != 0x81);
    Some(after)
}

fn capabilities(way: Way, writable: bool) -> MouseCaps {
    MouseCaps {
        family: FAMILY.into(),
        model: MODEL_NAME.into(),
        connection: if way == Way::Receiver { "2.4 GHz receiver" } else { "USB cable" }.into(),
        dpi: Some(DPI),
        dpi_writable: writable,
        dpi_stages_max: PLACES as u8,
        polling_rates: way.rates().iter().map(|r| r.0).collect(),
        polling_writable: true,
        lift_off_levels: LIFT_OFF.iter().map(|l| l.0).collect(),
        auto_sleep_timeouts: SLEEP.to_vec(),
        ..Default::default()
    }
}

/// Called by the battery driver with the lock held. A mouse that misses one read keeps
/// its settings on the page.
pub(crate) fn attach(status: &mut DeviceStatus, coll: &HidColl, io: &dyn HidIo, link: Link) {
    if status.hw != Some((coll.vid, coll.pid)) || !DRIVER.matches(coll) || !link.known {
        return;
    }
    status.name = MODEL_NAME.into();
    let block = if link.awake { read(io, link.way) } else { None };
    status.dpi = block.as_ref().and_then(Block::dpi);
    status.polling_rate = block.as_ref().and_then(Block::rate);
    status.mouse = Some(capabilities(link.way, status.dpi.is_some()));
    super::remember_session(&status.key, FAMILY, coll);
}

/// Work mode, debounce and the sensor's filters, for the page's extra rows.
pub fn configure(hw: (u16, u16), edit: Option<Edit>) -> Option<Settings> {
    let _guard = bytech::lock(hw)?;
    let colls = crate::hid::enum_hid();
    let mut same = colls.iter().filter(|c| (c.vid, c.pid) == hw && DRIVER.matches(c));
    let coll = same.next()?;
    if same.next().is_some() {
        return None; // two of them: which mouse is meant is not known
    }
    let dev = HidDev::open(coll)?;
    tune(&RealHidIo(&dev), hw, edit)
}

fn tune(io: &dyn HidIo, hw: (u16, u16), edit: Option<Edit>) -> Option<Settings> {
    let block = match edit {
        Some(edit) => exchange(io, hw, Some(&|b: &mut Block| b.edit(edit))),
        None => exchange(io, hw, None),
    };
    block.map(|b| b.settings())
}

fn hw(coll: &HidColl) -> (u16, u16) {
    (coll.vid, coll.pid)
}

pub struct WaizowlDriver;
pub static DRIVER: WaizowlDriver = WaizowlDriver;

impl FamilyDriver for WaizowlDriver {
    fn id(&self) -> &'static str {
        FAMILY
    }

    fn matches(&self, coll: &HidColl) -> bool {
        Way::of(hw(coll)).is_some() && (coll.usage_page, coll.usage_id) == (0xFF0A, 1) && coll.input_len == 65 && coll.output_len == 65
    }

    fn probe(&self, coll: &HidColl, io: &dyn HidIo, _product_name: &str) -> Option<OpenMouseState> {
        let way = Way::of(hw(coll))?;
        let dpi = exchange(io, hw(coll), None)?.dpi();
        Some(OpenMouseState { caps: capabilities(way, dpi.is_some()), dpi, battery: None })
    }

    fn change_dpi(&self, coll: &HidColl, io: &dyn HidIo, change: StageChange) -> Option<DpiState> {
        exchange(io, hw(coll), Some(&|b: &mut Block| b.change_dpi(change)))?.dpi()
    }

    fn select_dpi_stage(&self, coll: &HidColl, io: &dyn HidIo, slot: usize) -> Option<DpiState> {
        self.change_dpi(coll, io, StageChange::Select(slot))
    }

    fn polling_rate(&self, coll: &HidColl, io: &dyn HidIo, requested: Option<u16>) -> Option<u16> {
        let way = Way::of(hw(coll))?;
        match requested {
            Some(hz) => exchange(io, hw(coll), Some(&|b: &mut Block| b.set_rate(hz, way))),
            None => exchange(io, hw(coll), None),
        }?
        .rate()
    }

    fn lift_off(&self, coll: &HidColl, io: &dyn HidIo, requested: Option<u16>) -> Option<u16> {
        let block = match requested {
            Some(level) => {
                let mm = LIFT_OFF.iter().find(|l| l.0 == level)?.1;
                exchange(io, hw(coll), Some(&|b: &mut Block| {
                    b.0[28] = mm;
                    Some(())
                }))
            }
            None => exchange(io, hw(coll), None),
        }?;
        LIFT_OFF.iter().find(|l| l.1 == block.0[28]).map(|l| l.0)
    }

    fn auto_sleep(&self, coll: &HidColl, io: &dyn HidIo, requested: Option<u16>) -> Option<u16> {
        let block = match requested {
            Some(seconds) if SLEEP.contains(&seconds) => exchange(io, hw(coll), Some(&|b: &mut Block| {
                b.set_word(35, seconds);
                Some(())
            })),
            Some(_) => None,
            None => exchange(io, hw(coll), None),
        }?;
        Some(block.word(35))
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use super::*;
    use crate::drivers::openmouse::mock::{MockHid, coll};

    /// Replies recorded on the mouse, checksums included.
    const LINK: &str = "01 00 8C 01 0A 15 19 28 07 06 01 F3 07";
    const BLOCK: &str = "44 00 A5 01 60 04 01 00 20 03 20 03 30 75 30 75 40 06 40 06 80 0C 80 0C 80 0C 80 0C 01 00 02 00 00 00 00 2C 01 2C 01";

    /// The same mouse on its cable: who it is, and its settings.
    const CABLE_VERSION: &str = "00 00 9A 00 F3 07 00 00 19 01 9C C0 CC 31 A1";
    const CABLE_BLOCK: &str = "04 00 A5 01 60 03 01 00 20 03 20 03 30 75 30 75 40 06 40 06 80 0C 80 0C 80 0C 80 0C 01 00 02 00 00 00 00 2C 01 2C 01";

    fn frame(hex: &str) -> [u8; 64] {
        let bytes: Vec<u8> = hex.split(' ').map(|b| u8::from_str_radix(b, 16).unwrap()).collect();
        request(&bytes)[1..].try_into().unwrap()
    }

    fn receiver() -> HidColl {
        coll(RECEIVER.0, RECEIVER.1, 0xFF0A, 1, 65, 65, 0)
    }

    fn cable() -> HidColl {
        coll(CABLE.0, CABLE.1, 0xFF0A, 1, 65, 65, 0)
    }

    struct Sim {
        block: [u8; 64],
        saved: usize,
        /// Takes changes (false: answers, but keeps its settings).
        obeys: bool,
    }

    /// The mouse behind its receiver. Other programs' replies are mixed in.
    fn sim(link: &str, obeys: bool) -> (MockHid, Rc<RefCell<Sim>>) {
        // Known by its first byte: the receiver's status, or the mouse's version on the cable.
        let block = if link.starts_with("01") { BLOCK } else { CABLE_BLOCK };
        let state = Rc::new(RefCell::new(Sim { block: frame(block), saved: 0, obeys }));
        let (shared, link) = (state.clone(), frame(link));
        let io = MockHid::new().on_write(move |req, queue| {
            let mut s = shared.borrow_mut();
            assert_eq!(req.len(), 65);
            assert!(req[0] == 0 && intact(&req[1..]), "a frame without its checksum");
            queue.push_back(frame("41 00 8C 01 00 00 5A 00 00 04 06").to_vec());
            let (settings, save) = if link[0] == 1 { (0x44, 0x4A) } else { (0x04, 0x0A) };
            queue.push_back(match req[1..5] {
                [a, 0, 0x81, b] if (a, b) == (link[0], link[3]) => link.to_vec(),
                [a, 0, 0x81, 1] if a == settings => s.block.to_vec(),
                [a, 0, 0xA5, 2] if a == settings => {
                    // The cable carries 1000 Hz at most.
                    if s.obeys && (link[0] == 1 || req[6] <= 3) {
                        let mut kept = req[1..64].to_vec();
                        kept[3] = 1;
                        s.block = request(&kept)[1..].try_into().unwrap();
                    }
                    req[1..].to_vec()
                }
                [a, 0, 0x81, 1] if a == save => {
                    s.saved += 1;
                    let mut kept = s.block[..63].to_vec();
                    kept[0] = save;
                    request(&kept)[1..].to_vec()
                }
                _ => panic!("unknown command {:02X?}", &req[1..5]),
            });
        });
        (io, state)
    }

    #[test]
    fn recorded_replies_are_intact() {
        // The checksums the mouse sent with them.
        assert_eq!((frame(LINK)[63], frame(BLOCK)[63]), (0xAB, 0xA9));
        assert_eq!((frame(CABLE_VERSION)[63], frame(CABLE_BLOCK)[63]), (0xF9, 0xEA));
        let mut torn = frame(BLOCK);
        torn[8] ^= 1;
        assert!(intact(&frame(BLOCK)) && !intact(&torn) && !intact(&frame(BLOCK)[..63]));
    }

    #[test]
    fn the_page_shows_what_the_mouse_reported() {
        let (io, state) = sim(LINK, true);
        let mut status = DeviceStatus { key: "waizowl_ogm:1915:0728".into(), kind: DeviceKind::Mouse, connected: true, hw: Some(RECEIVER), ..Default::default() };
        let l = link(&io, RECEIVER).unwrap();
        assert_eq!(l, Link { way: Way::Receiver, awake: true, known: true });
        attach(&mut status, &receiver(), &io, l);
        assert_eq!(status.dpi, Some(DpiState { active: 0, stages: vec![(1, 800)] }));
        assert_eq!(status.polling_rate, Some(2000));
        assert_eq!(status.name, "WAIZOWL OGM PRO V2");
        let c = receiver();
        assert_eq!(DRIVER.polling_rate(&c, &io, None), Some(2000));
        assert_eq!(DRIVER.lift_off(&c, &io, None), Some(1));
        assert_eq!(DRIVER.auto_sleep(&c, &io, None), Some(300));
        let filters = Settings { mode: WorkMode::HighSpeed, debounce: 0, motion: true, smoothing: false, angle: false };
        assert_eq!(tune(&io, RECEIVER, None), Some(filters));
        assert!(io.sent_writes.borrow().iter().all(|w| w[4] == 1), "reading writes nothing");
        assert_eq!(state.borrow().saved, 0);
        let encoded = crate::drivers::mouse::encode_caps(status.mouse.as_ref().unwrap());
        assert_eq!(crate::drivers::mouse::decode_caps(&encoded), status.mouse);
    }

    #[test]
    fn one_setting_changes_and_everything_else_stays() {
        let (io, state) = sim(LINK, true);
        let c = receiver();
        let changed = |from: [u8; 64]| (4..63).filter(|i| state.borrow().block[*i] != from[*i]).collect::<Vec<_>>();
        let start = state.borrow().block;
        assert_eq!(DRIVER.auto_sleep(&c, &io, Some(360)), Some(360));
        assert_eq!(changed(start), [35]);
        assert_eq!(DRIVER.lift_off(&c, &io, Some(3)), Some(3));
        assert_eq!(changed(start), [28, 35]);
        assert_eq!(DRIVER.polling_rate(&c, &io, Some(1000)), Some(1000));
        assert_eq!(changed(start), [5, 28, 35]);
        assert_eq!(tune(&io, RECEIVER, Some(Edit::Debounce(4))).unwrap().debounce, 4);
        assert_eq!(changed(start), [5, 28, 35, 39]);
        assert_eq!(state.borrow().saved, 4, "each change is kept in the mouse once");
        // The value it already has: nothing is written.
        let sent = io.sent_writes.borrow().len();
        assert_eq!(DRIVER.lift_off(&c, &io, Some(3)), Some(3));
        assert!(io.sent_writes.borrow()[sent..].iter().all(|w| w[4] == 1));
        // Not offered by the mouse.
        assert_eq!(DRIVER.lift_off(&c, &io, Some(2)), None);
        assert_eq!(DRIVER.auto_sleep(&c, &io, Some(0)), None);
        assert_eq!(DRIVER.polling_rate(&c, &io, Some(300)), None);
        assert_eq!(tune(&io, RECEIVER, Some(Edit::Debounce(DEBOUNCE_MAX + 1))), None);
        assert_eq!(state.borrow().saved, 4);
    }

    #[test]
    fn modes_and_filters_keep_the_other_flags() {
        let (io, state) = sim(LINK, true);
        state.borrow_mut().block = {
            let mut b = frame(BLOCK);
            b[4] |= 0x8C; // bits Owlnest keeps as they are
            request(&b[..63])[1..].try_into().unwrap()
        };
        for (edit, flags) in [
            (Edit::Smoothing(true), 0xFC),
            (Edit::Mode(WorkMode::Gaming), 0xFE),
            (Edit::Angle(true), 0xFF),
            (Edit::Mode(WorkMode::Normal), 0xBD),
            (Edit::Motion(false), 0x9D),
            (Edit::Mode(WorkMode::HighSpeed), 0xDD),
            (Edit::Smoothing(false), 0xCD),
        ] {
            tune(&io, RECEIVER, Some(edit)).unwrap();
            assert_eq!(state.borrow().block[4], flags);
        }
        assert_eq!(tune(&io, RECEIVER, Some(Edit::Mode(WorkMode::Berserk))), None);
        // 1000 Hz leaves the mode alone, 2000 Hz and more need high speed.
        tune(&io, RECEIVER, Some(Edit::Mode(WorkMode::Normal))).unwrap();
        DRIVER.polling_rate(&receiver(), &io, Some(1000)).unwrap();
        assert_eq!(tune(&io, RECEIVER, None).unwrap().mode, WorkMode::Normal);
        DRIVER.polling_rate(&receiver(), &io, Some(4000)).unwrap();
        assert_eq!(tune(&io, RECEIVER, None).unwrap().mode, WorkMode::HighSpeed);
    }

    #[test]
    fn dpi_levels_are_added_changed_and_removed() {
        let (io, state) = sim(LINK, true);
        let c = receiver();
        let change = |change| DRIVER.change_dpi(&c, &io, change);
        let values = |s: DpiState| (s.active, s.stages.iter().map(|s| s.1).collect::<Vec<_>>());
        // The new level takes the first free place, not the value left there.
        assert_eq!(values(change(StageChange::Add(1600)).unwrap()), (0, vec![800, 1600]));
        assert_eq!(state.borrow().block[6..16], [3, 0, 0x20, 3, 0x20, 3, 0x40, 6, 0x40, 6]);
        assert_eq!(values(change(StageChange::Add(3200)).unwrap()), (0, vec![800, 1600, 3200]));
        assert_eq!(values(DRIVER.select_dpi_stage(&c, &io, 1).unwrap()), (1, vec![800, 1600, 3200]));
        assert_eq!(values(change(StageChange::Set { slot: 2, dpi: 30_000 }).unwrap()), (1, vec![800, 1600, 30_000]));
        // Without the active level the next one is used, and after the last one the first.
        assert_eq!(values(change(StageChange::Remove(1)).unwrap()), (1, vec![800, 30_000]));
        assert_eq!(state.borrow().block[6..8], [5, 2]);
        assert_eq!(values(change(StageChange::Set { slot: 1, dpi: 450 }).unwrap()), (1, vec![800, 450]));
        assert_eq!(values(change(StageChange::Remove(1)).unwrap()), (0, vec![800]));
        let saved = state.borrow().saved;
        assert!(change(StageChange::Remove(0)).is_none(), "one level stays");
        for wrong in [50, 801, 30_050] {
            assert!(change(StageChange::Set { slot: 0, dpi: wrong }).is_none() && change(StageChange::Add(wrong)).is_none());
        }
        assert!(change(StageChange::Select(1)).is_none());
        for dpi in [900, 1000, 1100, 1200] {
            change(StageChange::Add(dpi)).unwrap();
        }
        assert!(change(StageChange::Add(1300)).is_none(), "five places");
        assert_eq!(state.borrow().saved, saved + 4);
    }

    #[test]
    fn a_change_counts_only_when_the_mouse_reports_it() {
        let (io, state) = sim(LINK, false);
        let c = receiver();
        assert_eq!(DRIVER.polling_rate(&c, &io, Some(500)), None);
        assert_eq!(DRIVER.change_dpi(&c, &io, StageChange::Add(400)), None);
        assert_eq!(tune(&io, RECEIVER, Some(Edit::Angle(true))), None);
        assert_eq!((state.borrow().saved, state.borrow().block), (0, frame(BLOCK)));
    }

    #[test]
    fn another_model_on_the_same_receiver_is_never_written_to() {
        for model in ["F2", "F4", "F6", "B0"] {
            let (io, _) = sim(&LINK.replace("F3", model), true);
            let c = receiver();
            assert!(DRIVER.probe(&c, &io, "").is_none());
            assert_eq!(DRIVER.polling_rate(&c, &io, Some(1000)), None);
            assert_eq!(tune(&io, RECEIVER, Some(Edit::Motion(false))), None);
            let mut status = DeviceStatus { kind: DeviceKind::Mouse, connected: true, hw: Some(RECEIVER), ..Default::default() };
            attach(&mut status, &c, &io, link(&io, RECEIVER).unwrap());
            assert!(status.mouse.is_none() && status.dpi.is_none());
            assert!(io.sent_writes.borrow().iter().all(|w| w[1..5] == STATUS));
        }
        // Nor one that answers with a block of another length.
        let (io, state) = sim(LINK, true);
        state.borrow_mut().block = frame(&BLOCK.replace("A5", "AD"));
        assert_eq!(DRIVER.polling_rate(&receiver(), &io, Some(1000)), None);
        assert!(io.sent_writes.borrow().iter().all(|w| w[4] == 1));
    }

    #[test]
    fn a_sleeping_mouse_keeps_its_page_and_is_not_asked() {
        let (io, _) = sim(&LINK.replace("01 0A", "01 02"), true);
        let l = link(&io, RECEIVER).unwrap();
        assert_eq!(l, Link { way: Way::Receiver, awake: false, known: true });
        let sent = io.sent_writes.borrow().len();
        let mut status = DeviceStatus { kind: DeviceKind::Mouse, connected: true, asleep: true, hw: Some(RECEIVER), ..Default::default() };
        attach(&mut status, &receiver(), &io, l);
        assert!(status.dpi.is_none() && status.polling_rate.is_none() && !status.mouse.unwrap().dpi_writable);
        assert_eq!(io.sent_writes.borrow().len(), sent);
    }

    #[test]
    fn the_cable_has_its_own_commands_and_slower_rates() {
        let (io, state) = sim(CABLE_VERSION, true);
        let c = cable();
        let mut status = DeviceStatus { kind: DeviceKind::Mouse, connected: true, hw: Some(CABLE), ..Default::default() };
        attach(&mut status, &c, &io, link(&io, CABLE).unwrap());
        let caps = status.mouse.unwrap();
        assert_eq!((caps.connection.as_str(), &caps.polling_rates[..]), ("USB cable", &[125, 250, 500, 1000][..]));
        assert_eq!(status.dpi.unwrap().value(), Some(800));
        assert_eq!(DRIVER.polling_rate(&c, &io, None), Some(1000));
        assert_eq!(DRIVER.polling_rate(&c, &io, Some(500)), Some(500));
        assert_eq!(DRIVER.polling_rate(&c, &io, Some(2000)), None);
        assert_eq!(tune(&io, CABLE, Some(Edit::Debounce(4))).unwrap().debounce, 4);
        assert_eq!(DRIVER.change_dpi(&c, &io, StageChange::Add(1600)).unwrap().stages.len(), 2);
        assert_eq!(state.borrow().saved, 3);
        // Another model on the same cable id.
        let (io, _) = sim(&CABLE_VERSION.replace("F3", "F4"), true);
        assert_eq!(tune(&io, CABLE, Some(Edit::Angle(true))), None);
        assert!(io.sent_writes.borrow().iter().all(|w| w[1..5] == VERSION));
    }

    #[test]
    fn only_the_settings_interface() {
        assert!(DRIVER.matches(&receiver()) && DRIVER.matches(&cable()));
        for other in [coll(RECEIVER.0, RECEIVER.1, 1, 2, 8, 0, 0), coll(RECEIVER.0, 0x0727, 0xFF0A, 1, 65, 65, 0), coll(0x3434, 0xD038, 0xFF0A, 1, 65, 65, 0)] {
            assert!(!DRIVER.matches(&other));
        }
    }
}
