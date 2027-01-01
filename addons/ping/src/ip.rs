//! The address this PC has on the internet, with the country it belongs to: what changes when a VPN
//! is switched on. Asked of Cloudflare, only when the user wants it on the hover card and only while
//! that card is open. The request carries nothing, and the answer is only shown.
use std::net::IpAddr;
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};
use windows::Foundation::Uri;
use windows::Web::Http::HttpClient;
use windows::core::HSTRING;

const ASKED: &str = "https://www.cloudflare.com/cdn-cgi/trace";
/// A slower answer is no answer.
const PATIENCE: Duration = Duration::from_secs(8);
/// While the card stays open it is asked again after this; an older answer is not shown any more.
const AGAIN: Duration = Duration::from_secs(20);
const OLD: Duration = Duration::from_secs(40);
/// After no answer.
const RETRY: Duration = Duration::from_secs(5);

#[derive(Default)]
struct State {
    /// The last answer (None: there was none) and when it came.
    got: Option<(Option<String>, Instant)>,
    asking: bool,
    /// An answer came that the card has not shown yet.
    news: bool,
}

static STATE: Mutex<State> = Mutex::new(State { got: None, asking: false, news: false });

fn state() -> MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

impl State {
    fn due(&self) -> bool {
        !self.asking && self.got.as_ref().is_none_or(|(ip, at)| at.elapsed() >= if ip.is_some() { AGAIN } else { RETRY })
    }

    /// "…" until there is an answer, "—" without one.
    fn text(&self) -> String {
        match &self.got {
            Some((Some(ip), at)) if at.elapsed() < OLD => ip.clone(),
            Some((None, _)) => "\u{2014}".into(),
            _ => "\u{2026}".into(),
        }
    }
}

/// The card is drawn: what it shows. Asks again when the answer is not a new one.
pub fn look() -> String {
    let mut s = state();
    if s.due() {
        s.asking = std::thread::Builder::new()
            .name("ip".into())
            .spawn(|| {
                let ip = ask().as_deref().and_then(parse);
                let mut s = state();
                *s = State { got: Some((ip, Instant::now())), asking: false, news: true };
            })
            .is_ok();
    }
    s.news = false;
    s.text()
}

/// Whether an answer came since the card was drawn.
pub fn news() -> bool {
    state().news
}

fn ask() -> Option<String> {
    let client = HttpClient::new().ok()?;
    let headers = client.DefaultRequestHeaders().ok()?;
    let _ = headers.UserAgent().and_then(|u| u.TryParseAdd(&HSTRING::from("BatteryHub-Ping-Addon")));
    // A connection of its own each time: one kept from before a VPN was switched on is not the way out now.
    let _ = headers.Connection().and_then(|c| c.TryParseAdd(&HSTRING::from("close")));
    let op = client.GetStringAsync(&Uri::CreateUri(&HSTRING::from(ASKED)).ok()?).ok()?;
    let began = Instant::now();
    while op.Status().ok()?.0 == 0 {
        if began.elapsed() > PATIENCE {
            let _ = op.Cancel();
            return None;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    op.GetResults().ok().map(|said| said.to_string())
}

/// "203.0.113.7 · DE" from the lines `ip=` and `loc=`.
fn parse(said: &str) -> Option<String> {
    let line = |key: &str| said.lines().find_map(|l| l.strip_prefix(key)).map(str::trim);
    let ip: IpAddr = line("ip=")?.parse().ok()?;
    // XX: not known, T1: Tor.
    let country = line("loc=").filter(|c| c.len() == 2 && *c != "XX" && c.bytes().all(|b| b.is_ascii_uppercase()));
    Some(country.map_or(ip.to_string(), |c| format!("{ip} \u{b7} {c}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_address_is_taken_from_the_answer() {
        let said = |ip: &str, loc: &str| format!("fl=1f1\nh=www.cloudflare.com\nip={ip}\nts=1.2\nvisit_scheme=https\nloc={loc}\ntls=TLSv1.3\n");
        assert_eq!(parse(&said("203.0.113.7", "DE")).as_deref(), Some("203.0.113.7 · DE"));
        assert_eq!(parse(&said("2001:db8::7", "XX")).as_deref(), Some("2001:db8::7"));
        assert_eq!(parse(&said("203.0.113.7", "<b>")).as_deref(), Some("203.0.113.7"));
        // Another page in its place, as in a hotel's network.
        assert_eq!(parse(&said("log in here", "DE")), None);
        assert_eq!(parse("<html>ip=203.0.113.7</html>"), None);
    }

    #[test]
    fn an_old_answer_is_not_shown_as_the_address_now() {
        let of = |ip: Option<&str>, age: u64| State { got: Instant::now().checked_sub(Duration::from_secs(age)).map(|at| (ip.map(str::to_owned), at)), ..Default::default() };
        assert_eq!((State::default().text().as_str(), State::default().due()), ("…", true));
        for (ip, age, text, due) in [(Some("a"), 1, "a", false), (Some("a"), 25, "a", true), (Some("a"), 60, "…", true), (None, 1, "—", false), (None, 6, "—", true)] {
            let s = of(ip, age);
            assert_eq!((s.text().as_str(), s.due()), (text, due), "{ip:?} {age}");
        }
        assert!(!State { asking: true, ..Default::default() }.due());
    }

    /// By hand: asks for real.
    #[test]
    #[ignore]
    fn this_pc_has_an_address() {
        assert!(ask().as_deref().and_then(parse).is_some());
    }
}
