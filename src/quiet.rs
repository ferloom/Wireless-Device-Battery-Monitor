//! Some devices answer a battery read on a HID collection Windows counts as input: a headset that
//! answers on its consumer-control channel makes every reply an input report, so each read resets
//! the idle timer and the display never turns off, nor does the PC sleep (#1244, #1404).
//!
//! Nothing in user mode can stop that report from counting. What the app can do is notice that the
//! only input Windows has seen for a while came from its own reads, and then leave the devices that
//! gave it alone until someone really touches the keyboard or the mouse. Which devices those are is
//! seen here: every request a battery read sends is noted (`asked`), and an input that follows one
//! within `REPLY` is put down to the product asked last before it.

use std::cell::Cell;
use std::collections::{BTreeSet, VecDeque};
use std::sync::Mutex;
use std::time::Duration;

/// (vendor id, product id)
pub type Product = (u16, u16);

/// How long after a request its answer may reset the idle timer: the request, the reply and the
/// few hundred milliseconds a receiver takes.
pub const REPLY: Duration = Duration::from_millis(1500);

/// Reads in a row that reset the idle timer before the PC counts as unattended. A quick read runs
/// every ten seconds, so this is about a minute: long enough that someone at the PC making no input
/// for a moment is not taken for being away.
pub const SETTLED_READS: u32 = 6;

/// How long requests are remembered: the idle timer is looked at every second, so this leaves room
/// for a busy moment.
const REMEMBERED: Duration = Duration::from_secs(10);

/// A request a battery read sent to a device.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Request {
    /// `GetTickCount` when it was sent.
    pub at: u64,
    pub product: Product,
}

static REQUESTS: Mutex<VecDeque<Request>> = Mutex::new(VecDeque::new());

thread_local! {
    static READING: Cell<bool> = const { Cell::new(false) };
}

/// Requests of this thread are noted while this lives. Those of settings pages and listeners are
/// not: they go on whether or not batteries are read, so leaving a device alone would not stop them.
pub struct BatteryRead(());

impl BatteryRead {
    pub fn start() -> Self {
        READING.set(true);
        Self(())
    }
}

impl Drop for BatteryRead {
    fn drop(&mut self) {
        READING.set(false);
    }
}

/// A request is about to go to `product`: called by the HID layer for each one.
pub fn asked(product: Product) {
    if READING.get() {
        let at = u64::from(unsafe { windows::Win32::System::SystemInformation::GetTickCount() });
        note(&mut REQUESTS.lock().unwrap_or_else(|e| e.into_inner()), Request { at, product });
    }
}

fn note(requests: &mut VecDeque<Request>, request: Request) {
    // The clock starts over after 49 days: a request "from the future" is as old as any.
    requests.retain(|r| request.at.checked_sub(r.at).is_some_and(|age| age <= REMEMBERED.as_millis() as u64));
    requests.push_back(request);
}

/// The requests of the last seconds, oldest first.
pub fn requests() -> Vec<Request> {
    REQUESTS.lock().unwrap_or_else(|e| e.into_inner()).iter().copied().collect()
}

/// Whose answer an input at `input` is: the product asked last before it, if that was just now.
fn answered_by(input: u64, requests: &[Request]) -> Option<Product> {
    let last = requests.iter().rev().find(|r| r.at <= input)?;
    (input - last.at <= REPLY.as_millis() as u64).then_some(last.product)
}

/// Tells apart the idle timer being reset by our own battery reads and by the user.
#[derive(Clone, Debug, Default)]
pub struct InputWatch {
    /// Set when a read starts, taken by the first input that is its answer: a read counts once,
    /// however many of its answers reset the idle timer.
    uncounted_read: bool,
    /// `GetLastInputInfo().dwTime` seen at the last look.
    last_input: Option<u64>,
    /// Reads in a row whose answers were the only input Windows saw.
    own_reads: u32,
    /// The products those answers came from.
    answering: BTreeSet<Product>,
    settled: bool,
}

impl InputWatch {
    /// A battery read is about to start.
    pub fn read_started(&mut self) {
        self.uncounted_read = true;
    }

    /// Looks at Windows' idle timer: `last_input` is `GetLastInputInfo().dwTime`, on the same
    /// `GetTickCount` clock as `requests`. Returns whether the PC counts as unattended, whose
    /// `answering` devices must be left alone.
    pub fn settle(&mut self, last_input: u64, requests: &[Request]) -> bool {
        // Only a change of the idle timer tells anything: an unchanged one means nothing was read
        // and nothing was touched.
        if self.last_input == Some(last_input) {
            return self.settled;
        }
        self.last_input = Some(last_input);
        // An answer lands right after its request. Anything further away is the user, even if it
        // came between two reads.
        let Some(product) = answered_by(last_input, requests) else {
            self.resume();
            return false;
        };
        self.answering.insert(product);
        if std::mem::take(&mut self.uncounted_read) {
            self.own_reads = self.own_reads.saturating_add(1);
        }
        self.settled |= self.own_reads >= SETTLED_READS;
        self.settled
    }

    /// Someone is at the PC (a menu click, a manual refresh): read again from now on.
    pub fn resume(&mut self) {
        self.own_reads = 0;
        self.answering.clear();
        self.settled = false;
    }

    pub fn settled(&self) -> bool {
        self.settled
    }

    /// The products whose answers were the only input since the user's last.
    pub fn answering(&self) -> &BTreeSet<Product> {
        &self.answering
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEADSET: Product = (0x35D8, 0x0133);
    const MOUSE: Product = (0x046D, 0xC092);

    fn request(at: u64, product: Product) -> Request {
        Request { at, product }
    }

    /// One read that asks `product`, answered 100 ms later; the answer resets the idle timer,
    /// nobody else does.
    fn read_then_answer(watch: &mut InputWatch, now: u64, product: Product) -> bool {
        watch.read_started();
        watch.settle(now + 100, &[request(now, product)])
    }

    /// A watch that has just settled on `HEADSET`, and the time of its last read.
    fn settled_watch() -> (InputWatch, u64) {
        let mut watch = InputWatch::default();
        let mut now = 0;
        for _ in 0..SETTLED_READS {
            now += 10_000;
            read_then_answer(&mut watch, now, HEADSET);
        }
        assert!(watch.settled());
        (watch, now)
    }

    #[test]
    fn a_read_every_tick_settles_after_the_settle_count() {
        let mut watch = InputWatch::default();
        let mut now = 0;
        for tick in 1..SETTLED_READS {
            now += 10_000;
            assert!(!read_then_answer(&mut watch, now, HEADSET), "settled after {tick} reads");
        }
        now += 10_000;
        assert!(read_then_answer(&mut watch, now, HEADSET));
        // Nothing changes while nothing is read: the PC stays unattended.
        assert!(watch.settle(now + 100, &[]));
        assert_eq!(*watch.answering(), [HEADSET].into());
    }

    #[test]
    fn an_input_between_reads_brings_the_reads_back() {
        let (mut watch, now) = settled_watch();
        // The mouse moves 3 s after the last request: not a reply of ours.
        assert!(!watch.settle(now + 3_000, &[request(now, HEADSET)]));
        assert!(watch.answering().is_empty());
        // And the next read alone does not settle it again.
        assert!(!read_then_answer(&mut watch, now + 10_000, HEADSET));
    }

    #[test]
    fn an_answer_late_in_a_long_read_is_still_ours() {
        // A full read asks one device after another: this one's turn came 6 s after the start.
        let mut watch = InputWatch::default();
        for read in 1..=u64::from(SETTLED_READS) {
            let start = read * 60_000;
            watch.read_started();
            watch.settle(start + 6_050, &[request(start, MOUSE), request(start + 6_000, HEADSET)]);
        }
        assert!(watch.settled());
        assert_eq!(*watch.answering(), [HEADSET].into());
    }

    #[test]
    fn several_answers_of_one_read_count_once() {
        let mut watch = InputWatch::default();
        watch.read_started();
        for i in 0..u64::from(SETTLED_READS) * 2 {
            let at = 10_000 + i * 1_000;
            assert!(!watch.settle(at + 50, &[request(at, HEADSET)]));
        }
    }

    #[test]
    fn a_second_device_that_answers_as_input_is_found_once_the_first_is_left_alone() {
        let (mut watch, now) = settled_watch();
        assert!(read_then_answer(&mut watch, now + 10_000, MOUSE));
        assert_eq!(*watch.answering(), [HEADSET, MOUSE].into());
    }

    #[test]
    fn an_input_belongs_to_the_product_asked_last_before_it() {
        let requests = [request(1_000, HEADSET), request(2_000, MOUSE), request(3_000, HEADSET)];
        assert_eq!(answered_by(2_100, &requests), Some(MOUSE));
        assert_eq!(answered_by(3_000, &requests), Some(HEADSET));
        assert_eq!(answered_by(999, &requests), None);
        assert_eq!(answered_by(3_000 + REPLY.as_millis() as u64 + 1, &requests), None);
    }

    #[test]
    fn resume_forgets_what_was_seen() {
        let (mut watch, now) = settled_watch();
        watch.resume();
        assert!(!watch.settled());
        assert!(watch.answering().is_empty());
        assert!(!read_then_answer(&mut watch, now + 10_000, HEADSET));
    }

    #[test]
    fn an_input_without_a_request_is_the_users() {
        let mut watch = InputWatch::default();
        assert!(!watch.settle(5_000, &[]));
        assert!(watch.answering().is_empty());
    }

    #[test]
    fn old_requests_are_forgotten() {
        let mut requests = VecDeque::new();
        note(&mut requests, request(1_000, HEADSET));
        note(&mut requests, request(5_000, MOUSE));
        note(&mut requests, request(12_000, HEADSET));
        assert_eq!(requests, [request(5_000, MOUSE), request(12_000, HEADSET)]);
        // The clock started over.
        note(&mut requests, request(10, MOUSE));
        assert_eq!(requests, [request(10, MOUSE)]);
    }

    #[test]
    fn only_a_battery_read_notes_its_requests() {
        const ID: Product = (0xFFFF, 0x1404);
        let noted = || requests().iter().filter(|r| r.product == ID).count();
        asked(ID);
        assert_eq!(noted(), 0);
        {
            let _read = BatteryRead::start();
            asked(ID);
        }
        asked(ID);
        assert_eq!(noted(), 1);
    }
}
