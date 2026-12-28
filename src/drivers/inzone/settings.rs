//! The settings of the INZONE H9 / H7 dongle (054C:0E53) beside the noise control: headphone
//! volume, game/chat balance, sidetone and auto power off, read and changed on the serial port.
//!
//! Everything runs on one worker thread, one request at a time: each takes the port (through
//! `with_serial`, which the battery poll shares), reads what it needs, writes a change and reads
//! it back until the headset shows it. The event ids, parameters and ranges are in `inzone.rs`.
use super::{
    AUTO_OFF, EID_AMBIENT, EID_AUTO_OFF, EID_BALANCE, EID_MIC, EID_SIDETONE, EID_VOLUME, GET, SET, ambient_param, ask,
    parse_ambient, parse_auto_off, parse_balance, parse_mic, parse_sidetone, parse_volume, volume_param, with_serial,
};
use crate::drivers::atk_serial::Serial;
use crate::drivers::sony_mdr::noise::{Caps, Error, Mode, Reading};
use crate::drivers::sony_mdr::owner::Reply;
use crate::util::Deadline;
use std::sync::mpsc::{self, Receiver, SendError, Sender};
use std::sync::Mutex;

/// How long a change may take to show in what the headset reads back.
const SETTLE_MS: u64 = 1200;
/// How long to wait between two read backs.
const PAUSE_MS: u64 = 60;

/// The settings of the H9 as the sound page shows them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct State {
    pub volume: u8,
    pub mute: bool,
    pub balance: u8,
    pub sidetone: u8,
    /// Minutes, 0-180: one of `inzone::AUTO_OFF`.
    pub auto_off: u8,
    /// The boom microphone is muted (its switch: flipped up against the earcup).
    pub mic_muted: bool,
}

/// What the page asks the H9: every setting it shows, or one setting to change.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ask {
    All,
    Volume(u8),
    Balance(u8),
    Sidetone(u8),
    AutoOff(u8),
}

impl Ask {
    /// The kind and its value, as they ride in a request and an answer.
    fn parts(self) -> (u8, u8) {
        match self {
            Self::All => (0, 0),
            Self::Volume(v) => (1, v),
            Self::Balance(v) => (2, v),
            Self::Sidetone(v) => (3, v),
            Self::AutoOff(v) => (4, v),
        }
    }

    fn from_parts(kind: u8, value: u8) -> Option<Self> {
        Some(match kind {
            0 => Self::All,
            1 => Self::Volume(value),
            2 => Self::Balance(value),
            3 => Self::Sidetone(value),
            4 => Self::AutoOff(value),
            _ => return None,
        })
    }
}

/// The answer to an `Ask`: for `All` every setting; for one change only the setting asked is
/// meaningful. `confirmed` false: a change was heard but not read back as asked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Answer {
    pub ask: Ask,
    pub result: Result<State, Error>,
    pub confirmed: bool,
}

impl Answer {
    /// Packed into the 64 bits a window message carries: from the lowest, the ask 3 bits, the
    /// error 3, confirmed 1, volume 5, mute 1, balance 7, sidetone 4, auto power off 8 and the
    /// microphone's mute flag.
    pub fn pack(&self) -> u64 {
        let (kind, _) = self.ask.parts();
        let error: u32 = match self.result {
            Ok(_) => 0,
            Err(Error::Disconnected) => 1,
            Err(Error::Unavailable) => 2,
            Err(Error::Unconfirmed) => 3,
            Err(Error::Unsupported) => 4,
        };
        let s = self.result.unwrap_or_default();
        u64::from(kind)
            | u64::from(error) << 3
            | u64::from(self.confirmed) << 6
            | u64::from(s.volume & 31) << 7
            | u64::from(s.mute) << 12
            | u64::from(s.balance & 127) << 13
            | u64::from(s.sidetone & 15) << 20
            | u64::from(s.auto_off) << 24
            | u64::from(s.mic_muted) << 32
    }

    pub fn unpack(v: u64) -> Self {
        let ask = Ask::from_parts((v & 7) as u8, 0).unwrap_or(Ask::All);
        let state = State {
            volume: ((v >> 7) & 31) as u8,
            mute: (v >> 12) & 1 == 1,
            balance: ((v >> 13) & 127) as u8,
            sidetone: ((v >> 20) & 15) as u8,
            auto_off: (v >> 24) as u8,
            mic_muted: (v >> 32) & 1 == 1,
        };
        let result = match (v >> 3) & 7 {
            0 => Ok(state),
            1 => Err(Error::Disconnected),
            3 => Err(Error::Unconfirmed),
            4 => Err(Error::Unsupported),
            _ => Err(Error::Unavailable),
        };
        Self { ask, result, confirmed: v >> 6 & 1 == 1 }
    }
}

/// A dashboard's request to the taskbar program: read or change the settings of the dongle `key`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Request<'a> {
    pub ticket: u32,
    pub ask: Ask,
    pub at_us: u64,
    pub key: &'a str,
}

impl<'a> Request<'a> {
    pub fn encode(&self) -> Vec<u8> {
        let (kind, value) = self.ask.parts();
        let mut data = self.ticket.to_le_bytes().to_vec();
        data.extend_from_slice(&[kind, value]);
        data.extend_from_slice(&self.at_us.to_le_bytes());
        data.extend_from_slice(self.key.as_bytes());
        data
    }

    pub fn decode(data: &'a [u8]) -> Option<Self> {
        let (head, key) = data.split_at_checked(14)?;
        let ask = Ask::from_parts(head[4], head[5])?;
        let ticket = u32::from_le_bytes(head[..4].try_into().ok()?);
        let key = std::str::from_utf8(key).ok()?;
        (ticket != 0 && !key.is_empty()).then_some(Self { ticket, ask, at_us: u64::from_le_bytes(head[6..14].try_into().ok()?), key })
    }
}

/// The settings last read as a whole (the diagnostics text); nothing is asked here.
pub fn last_state() -> Option<State> {
    *STATE.lock().unwrap_or_else(|e| e.into_inner())
}

static STATE: Mutex<Option<State>> = Mutex::new(None);

type DoneAnswer = Box<dyn FnOnce(Answer) + Send>;
type DoneReply = Box<dyn FnOnce(Reply) + Send>;

enum Job {
    Settings(Ask, DoneAnswer),
    Noise(Option<Mode>, DoneReply),
}

static WORKER: Mutex<Option<Sender<Job>>> = Mutex::new(None);

fn submit(job: Job) {
    let mut worker = WORKER.lock().unwrap_or_else(|e| e.into_inner());
    let job = match worker.as_ref() {
        Some(tx) => match tx.send(job) {
            Ok(()) => return,
            Err(SendError(job)) => job, // that worker is gone: a new one
        },
        None => job,
    };
    let (tx, rx) = mpsc::channel();
    let _ = tx.send(job);
    *worker = Some(tx);
    let _ = std::thread::Builder::new().name("inzone-settings".into()).spawn(move || serve(rx));
}

fn serve(rx: Receiver<Job>) {
    for job in rx {
        match job {
            Job::Settings(ask, done) => done(run(ask)),
            Job::Noise(wanted, done) => done(noise(wanted)),
        }
    }
}

/// Reads the settings the page shows (All), or changes one.
pub fn request(ask: Ask, done: impl FnOnce(Answer) + Send + 'static) {
    submit(Job::Settings(ask, Box::new(done)));
}

/// Reads the noise control (None) or changes it: the sound page's and the hover card's channel.
pub fn request_noise(wanted: Option<Mode>, done: impl FnOnce(Reply) + Send + 'static) {
    submit(Job::Noise(wanted, Box::new(done)));
}

fn run(ask: Ask) -> Answer {
    let Some(answer) = with_serial(|s| Some(apply(s, ask))) else {
        return refused(ask, Error::Unavailable);
    };
    if matches!(ask, Ask::All)
        && let Ok(state) = answer.result
    {
        *STATE.lock().unwrap_or_else(|e| e.into_inner()) = Some(state);
    }
    answer
}

fn refused(ask: Ask, error: Error) -> Answer {
    Answer { ask, result: Err(error), confirmed: false }
}

/// One change: sends the parameter and reads it back until `ok` sees what was asked.
/// None: nothing was heard at all (headset off, or INZONE Hub holds the port).
fn change(s: &Serial, eid: u8, param: &[u8], ok: impl Fn(&[u8]) -> bool) -> Option<bool> {
    let mut heard = false;
    if let Some((_, p)) = ask(s, eid, SET, param) {
        heard = true;
        if ok(&p) {
            return Some(true);
        }
    }
    // The headset applies a change asynchronously: read it back while it does.
    let until = Deadline::in_ms(SETTLE_MS);
    while !until.passed() {
        if let Some((_, p)) = ask(s, eid, GET, &[]) {
            heard = true;
            if ok(&p) {
                return Some(true);
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(PAUSE_MS));
    }
    heard.then_some(false)
}

/// A change that was heard: confirmed means it read back as asked.
fn changed(ask: Ask, state: State, heard: Option<bool>) -> Answer {
    match heard {
        Some(true) => Answer { ask, result: Ok(state), confirmed: true },
        Some(false) => refused(ask, Error::Unconfirmed),
        None => refused(ask, Error::Unavailable),
    }
}

fn apply(s: &Serial, ask: Ask) -> Answer {
    match ask {
        Ask::All => read_all(s),
        Ask::Volume(v) => {
            if v > 30 {
                return refused(ask, Error::Unsupported);
            }
            // What the headset keeps of its own: the mute flag and the percent byte.
            let Some((_, p)) = ask_ret(s, EID_VOLUME) else { return refused(ask, Error::Unavailable) };
            let Some((_, mute)) = parse_volume(&p) else { return refused(ask, Error::Unsupported) };
            let state = State { volume: v, mute, ..Default::default() };
            let ok = |p: &[u8]| parse_volume(p).is_some_and(|(got, _)| got == v);
            let heard = change(s, EID_VOLUME, &volume_param(v, mute), ok);
            changed(ask, state, heard)
        }
        Ask::Balance(v) => {
            // The headset keeps the balance in steps of ten (it reads back 40 for 45): take the
            // nearest step and ask for that.
            let v = snap_balance(v);
            let state = State { balance: v, ..Default::default() };
            let ok = |p: &[u8]| parse_balance(p) == Some(v);
            let heard = change(s, EID_BALANCE, &[v], ok);
            changed(ask, state, heard)
        }
        Ask::Sidetone(v) => {
            if v > 10 {
                return refused(ask, Error::Unsupported);
            }
            let state = State { sidetone: v, ..Default::default() };
            let ok = |p: &[u8]| parse_sidetone(p) == Some(v);
            let heard = change(s, EID_SIDETONE, &[v, 0xFF], ok);
            changed(ask, state, heard)
        }
        Ask::AutoOff(v) => {
            if !AUTO_OFF.contains(&v) {
                return refused(ask, Error::Unsupported);
            }
            let state = State { auto_off: v, ..Default::default() };
            let ok = |p: &[u8]| parse_auto_off(p) == Some(v);
            let heard = change(s, EID_AUTO_OFF, &[v], ok);
            changed(ask, state, heard)
        }
    }
}

/// The game / chat balance the headset keeps nearest to `v`: it stores steps of ten (45 reads
/// back as 40), so both the page and the request round to one.
pub(crate) fn snap_balance(v: u8) -> u8 {
    (((u16::from(v.min(100)) + 5) / 10) * 10) as u8
}

/// One GET of `eid` whose answer is a parameter (type RET: a notification is not a reading).
fn ask_ret(s: &Serial, eid: u8) -> Option<(u8, Vec<u8>)> {
    ask(s, eid, GET, &[]).filter(|(ty, _)| *ty == super::RET)
}

fn read_all(s: &Serial) -> Answer {
    let read = || {
        let (volume, mute) = ask_ret(s, EID_VOLUME).and_then(|(_, p)| parse_volume(&p))?;
        let balance = ask_ret(s, EID_BALANCE).and_then(|(_, p)| parse_balance(&p))?;
        let sidetone = ask_ret(s, EID_SIDETONE).and_then(|(_, p)| parse_sidetone(&p))?;
        let auto_off = ask_ret(s, EID_AUTO_OFF).and_then(|(_, p)| parse_auto_off(&p))?;
        let mic_muted = ask_ret(s, EID_MIC).and_then(|(_, p)| parse_mic(&p))?;
        Some(State { volume, mute, balance, sidetone, auto_off, mic_muted })
    };
    match read() {
        Some(state) => Answer { ask: Ask::All, result: Ok(state), confirmed: true },
        None => refused(Ask::All, Error::Unavailable),
    }
}

fn noise(wanted: Option<Mode>) -> Reply {
    let caps = Some(Caps::inzone());
    let result = with_serial(|s| Some(noise_on(s, wanted))).unwrap_or(Err(Error::Unavailable));
    Reply { result, caps }
}

fn noise_on(s: &Serial, wanted: Option<Mode>) -> Result<Reading, Error> {
    let Some((_, p)) = ask_ret(s, EID_AMBIENT) else { return Err(Error::Unavailable) };
    let Some(current) = parse_ambient(&p) else { return Err(Error::Unsupported) };
    // The diagnostics report reads the last ambient setting heard; a read through the settings
    // channel (a dashboard working on its own) hears it as well as the battery poll does.
    super::learned_ambient(Some(current));
    let Some(want) = wanted else { return Ok(current) };
    // The level never goes below 1 on this headset: 0 is taken as 1.
    let want = match want {
        Mode::Ambient { level, voice } => Mode::Ambient { level: level.max(1), voice },
        other => other,
    };
    let (level, voice) = match want {
        Mode::Ambient { level, voice } => (level, voice),
        _ => current.ambient.unwrap_or((20, false)),
    };
    let param = ambient_param(want, level, voice);
    let ok = |p: &[u8]| parse_ambient(p).is_some_and(|r| r.mode == want);
    match change(s, EID_AMBIENT, &param, ok) {
        Some(true) => Ok(Reading { mode: want, ambient: Some((level, voice)), confirmed: true }),
        Some(false) => match ask_ret(s, EID_AMBIENT).and_then(|(_, p)| parse_ambient(&p)) {
            Some(now) => Ok(Reading { confirmed: now.mode == want, ..now }),
            None => Err(Error::Unavailable),
        },
        None => Err(Error::Unavailable),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn asks_and_answers_pack() {
        let state = State { volume: 23, mute: true, balance: 80, sidetone: 6, auto_off: 30, mic_muted: true };
        for ask in [Ask::All, Ask::Volume(12), Ask::Balance(50), Ask::Sidetone(4), Ask::AutoOff(180)] {
            let a = Answer { ask, result: Ok(state), confirmed: true };
            let b = Answer::unpack(a.pack());
            assert_eq!(b.result, Ok(state), "{ask:?}");
            assert!(b.confirmed);
            assert_eq!(b.ask.parts().0, ask.parts().0, "{ask:?}");
            for error in [Error::Disconnected, Error::Unavailable, Error::Unconfirmed, Error::Unsupported] {
                let a = Answer { ask, result: Err(error), confirmed: false };
                let b = Answer::unpack(a.pack());
                assert_eq!((b.result, b.confirmed), (Err(error), false), "{ask:?} {error:?}");
            }
        }
    }

    #[test]
    fn requests_round_trip() {
        for ask in [Ask::All, Ask::Volume(30), Ask::Balance(0), Ask::Sidetone(10), Ask::AutoOff(5)] {
            let r = Request { ticket: 9, ask, at_us: 1234567, key: "sony:inzone-0e53" };
            let data = r.encode();
            assert_eq!(Request::decode(&data), Some(Request { ticket: 9, ask, at_us: 1234567, key: "sony:inzone-0e53" }));
            assert_eq!(Request::decode(&data[..10]), None);
        }
        let bad = Request { ticket: 0, ask: Ask::All, at_us: 0, key: "k" };
        assert_eq!(Request::decode(&bad.encode()), None);
    }

    #[test]
    fn refused_changes_name_what_was_wrong() {
        for (ask, got) in [(Ask::Volume(31), Error::Unsupported), (Ask::Sidetone(11), Error::Unsupported), (Ask::AutoOff(7), Error::Unsupported)] {
            let a = Answer { ask, result: Err(got), confirmed: false };
            assert_eq!(Answer::unpack(a.pack()).result, Err(got));
        }
    }

    #[test]
    fn the_balance_keeps_its_steps_of_ten() {
        // Measured on an INZONE H9: sending 45 reads back 40, sending 12 reads back 10.
        for (asked, kept) in [(0, 0), (12, 10), (45, 50), (100, 100), (200, 100)] {
            assert_eq!(snap_balance(asked), kept, "{asked}");
        }
    }
}
