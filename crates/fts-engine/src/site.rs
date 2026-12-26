// SPDX-License-Identifier: GPL-3.0-only
//! Protocol of WSJT-X, UaHam fork, `UaHam/SiteServer.cpp` and `UaHam/QsoPayload.cpp` (GPL-3.0).
//!
//! The WebSocket endpoint uahamaward.com's log pages connect to, and the JSON of a QSO for it.
//!
//! It listens on 127.0.0.1 only, on the port asked for or the first free one of the 20 from it,
//! greets each page as it connects, before the page hears anything else, and sends a QSO to every
//! page connected, as the JSON of its ADIF record. The site reads them in
//! `frontend/src/hooks/useLocalBridge.ts` of UaHamAward. Objects go out with their keys in
//! alphabetical order.
//!
//! The frames of LoTW are this program's and the bridge's, not that protocol's: a page of the
//! site is told what LoTW can do here (`lotw` in its greeting, `lotw_status` when that changes)
//! and may ask for contacts to be signed and sent (`lotw_sync`, answered with `lotw_progress` and
//! one `lotw_result`, to the page that asked and to no other). Each of them is stamped with the
//! time, as the frames above are. Whether a page is the site's is settled once, by the `Origin`
//! its browser wrote as it connected, and holds for as long as it is connected. A page from
//! anywhere else hears nothing of LoTW, is refused what it asks of it, and is heard only up to a
//! short frame.

// The narrowing casts, allowed in the DSP, are watched where numbers come from outside.
#![warn(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_possible_wrap
)]

use std::io;
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, mpsc};
use std::thread::JoinHandle;
use std::time::Duration;

use serde_json::{Map, Value, json};
use tungstenite::Message;
use tungstenite::handshake::server::{ErrorResponse, Request, Response};
use tungstenite::protocol::WebSocketConfig;

use fts_core::lotw::page::{Offer, StatusFrame};
use fts_core::lotw::{Head, SYNC, Sync as LotwSync};

use crate::lotw::SITE_ORIGIN;

/// Ports tried, the one asked for included.
pub const PORT_SCAN_SPAN: u16 = 20;
/// What the greeting calls this program. Not a bare number, on purpose: the site compares a bare
/// number with the latest bridge's and would ask the operator to update a program that is not
/// the bridge.
pub const VERSION: &str = concat!("ft-station ", env!("CARGO_PKG_VERSION"));

/// The longest frame a page that is not the site's is heard to, in bytes: all it has to say is
/// a few words about a QSO. A longer one is refused as its length is read, before any of it is
/// taken in.
const STRANGER_LIMIT: usize = 16 << 10;

/// The longest frame the site's page is heard to: a request for a whole log, 100 000 contacts
/// (`fts_core::lotw::MAX_RECORDS`) at some 170 bytes each as the site writes them, with room for
/// records twice as long.
const SITE_LIMIT: usize = 32 << 20;

/// How long a page may take nothing of what it is sent before it is given up: a page that reads
/// nothing would otherwise hold its thread in a write, and with it whoever closes the endpoint,
/// which is the engine's thread. A write that got a part through waits this long again for the
/// rest, so a page is given up within a few times this.
const WRITE_PATIENCE: Duration = Duration::from_secs(2);

/// A page connected.
struct Page {
    id: u64,
    tx: mpsc::Sender<String>,
    /// It came from the site: it is told of LoTW, and may ask.
    site: bool,
}

type Clients = Arc<Mutex<Vec<Page>>>;

/// What a page asks of LoTW, as the engine hears it, and that a page has gone. A page is named
/// by a number that is its own for as long as the program runs.
pub(crate) enum Asked {
    /// A request of the site's page.
    Sync { page: u64, frame: Box<LotwSync> },
    /// A request of the site's page that does not read as one past its id.
    Unread { page: u64, id: String },
    /// A request of a page that is not the site's: nothing of it was read but its id.
    Stranger { page: u64, id: String },
    /// The page has gone.
    Gone { page: u64 },
}

/// The LoTW side of the endpoint.
#[derive(Default)]
struct Lotw {
    /// The origins of pages taken for the site's besides [`SITE_ORIGIN`].
    origins: Vec<String>,
    /// What the site's pages are told LoTW can do here; none while it is not offered.
    offer: Option<Offer>,
    /// Who hears what a page asks.
    asked: Option<Arc<dyn Fn(Asked) + Send + Sync>>,
}

/// The LoTW side under its lock. What a thread that panicked left there is still what the pages
/// were told.
fn lotw_of(lotw: &Mutex<Lotw>) -> MutexGuard<'_, Lotw> {
    lotw.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// The pages connected, under their lock.
#[expect(
    clippy::expect_used,
    reason = "the lock is poisoned only by a thread that panicked holding it, and the pages are not served past that"
)]
fn pages(clients: &Clients) -> MutexGuard<'_, Vec<Page>> {
    clients.lock().expect("no thread panics holding the pages")
}

/// The endpoint, listening until dropped.
pub struct SiteServer {
    addr: SocketAddr,
    clients: Clients,
    lotw: Arc<Mutex<Lotw>>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl SiteServer {
    /// Listen on 127.0.0.1 at `preferred` or the first free port of the [`PORT_SCAN_SPAN`] from
    /// it; port 0 takes whatever the system has spare. `on_clients` hears the number of pages
    /// connected whenever it changes.
    pub fn start(
        preferred: u16,
        on_clients: impl Fn(usize) + Send + Sync + 'static,
    ) -> io::Result<SiteServer> {
        let last = if preferred == 0 {
            0
        } else {
            preferred.saturating_add(PORT_SCAN_SPAN - 1)
        };
        let mut error = None;
        let mut listener = None;
        for port in preferred..=last {
            match TcpListener::bind((Ipv4Addr::LOCALHOST, port)) {
                Ok(l) => {
                    listener = Some(l);
                    break;
                }
                Err(e) => error = Some(e),
            }
        }
        let Some(listener) = listener else {
            return Err(error.unwrap_or_else(|| io::Error::other("no port")));
        };
        let addr = listener.local_addr()?;
        let clients: Clients = Arc::default();
        let stop = Arc::new(AtomicBool::new(false));
        let on_clients: Arc<dyn Fn(usize) + Send + Sync> = Arc::new(on_clients);
        let lotw: Arc<Mutex<Lotw>> = Arc::default();
        let (c, s, l) = (clients.clone(), stop.clone(), lotw.clone());
        let thread = std::thread::Builder::new()
            .name("site".into())
            .spawn(move || accept(listener, addr.port(), c, s, on_clients, l))?;
        Ok(SiteServer {
            addr,
            clients,
            lotw,
            stop,
            thread: Some(thread),
        })
    }

    pub fn port(&self) -> u16 {
        self.addr.port()
    }

    pub fn clients(&self) -> usize {
        pages(&self.clients).len()
    }

    /// Send a QSO to every page connected: how many it went to.
    pub fn publish_qso(&self, payload: &Map<String, Value>, now_iso: &str) -> usize {
        if payload.is_empty() {
            return 0;
        }
        let message = json!({"type": "qso_logged", "payload": payload, "timestamp": now_iso});
        let text = message.to_string();
        let clients = pages(&self.clients);
        for page in clients.iter() {
            let _ = page.tx.send(text.clone());
        }
        clients.len()
    }

    /// The LoTW side of the endpoint, set as it starts: `origins` are the origins of pages
    /// taken for the site's besides [`SITE_ORIGIN`], and `asked` hears what a page asks of LoTW
    /// and that a page has gone. A page that connected before this is not the site's.
    pub(crate) fn serve_lotw(
        &self,
        origins: Vec<String>,
        asked: impl Fn(Asked) + Send + Sync + 'static,
    ) {
        let mut lotw = lotw_of(&self.lotw);
        lotw.origins = origins;
        lotw.asked = Some(Arc::new(asked));
    }

    /// What the site's pages are told LoTW can do here, from now on; `None` while it is not
    /// offered. A page that connects reads it in its greeting, and the pages connected hear of a
    /// change.
    pub(crate) fn offer(&self, offer: Option<Offer>) {
        let status = {
            let mut lotw = lotw_of(&self.lotw);
            if lotw.offer == offer {
                return;
            }
            lotw.offer = offer;
            status(lotw.offer.as_ref(), &now_iso())
        };
        for page in pages(&self.clients).iter().filter(|page| page.site) {
            let _ = page.tx.send(status.clone());
        }
    }

    /// Send a frame to one page and to no other: `false` when the page has gone.
    pub(crate) fn tell(&self, page: u64, text: String) -> bool {
        pages(&self.clients)
            .iter()
            .find(|connected| connected.id == page)
            .is_some_and(|connected| connected.tx.send(text).is_ok())
    }
}

impl Drop for SiteServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        // Wake the accept.
        let _ = TcpStream::connect_timeout(&self.addr, Duration::from_millis(200));
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

#[expect(
    clippy::needless_pass_by_value,
    reason = "a thread's body: what it is given is its own, and goes when it ends"
)]
fn accept(
    listener: TcpListener,
    port: u16,
    clients: Clients,
    stop: Arc<AtomicBool>,
    on_clients: Arc<dyn Fn(usize) + Send + Sync>,
    lotw: Arc<Mutex<Lotw>>,
) {
    // A page's number is its own for as long as the program runs: an endpoint started anew
    // does not give it to another page, which would then be sent the first one's answers.
    static IDS: AtomicU64 = AtomicU64::new(0);
    let mut threads = Vec::new();
    for stream in listener.incoming() {
        if stop.load(Ordering::SeqCst) {
            break;
        }
        let Ok(stream) = stream else { continue };
        let id = IDS.fetch_add(1, Ordering::Relaxed);
        let (clients, stop, on_clients) = (clients.clone(), stop.clone(), on_clients.clone());
        let lotw = lotw.clone();
        threads.retain(|t: &JoinHandle<()>| !t.is_finished());
        if let Ok(t) = std::thread::Builder::new()
            .name("site-client".into())
            .spawn(move || serve(stream, id, port, clients, stop, on_clients, lotw))
        {
            threads.push(t);
        }
    }
    for t in threads {
        let _ = t.join();
    }
}

#[expect(
    clippy::needless_pass_by_value,
    reason = "a thread's body: what it is given is its own, and goes when it ends"
)]
fn serve(
    stream: TcpStream,
    id: u64,
    port: u16,
    clients: Clients,
    stop: Arc<AtomicBool>,
    on_clients: Arc<dyn Fn(usize) + Send + Sync>,
    lotw: Arc<Mutex<Lotw>>,
) {
    let _ = stream.set_nodelay(true);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let _ = stream.set_write_timeout(Some(WRITE_PATIENCE));
    // Who is asking is read as the page connects, and until then nobody is the site's page.
    let mut origin = None;
    let noted = |request: &Request, response: Response| -> Result<Response, ErrorResponse> {
        origin = origin_of(request);
        Ok(response)
    };
    let limits = WebSocketConfig::default()
        .max_message_size(Some(STRANGER_LIMIT))
        .max_frame_size(Some(STRANGER_LIMIT));
    let Ok(mut ws) = tungstenite::accept_hdr_with_config(stream, noted, Some(limits)) else {
        return;
    };
    let site = origin
        .is_some_and(|origin| origin == SITE_ORIGIN || lotw_of(&lotw).origins.contains(&origin));
    if site {
        ws.set_config(|limits| {
            limits.max_message_size = Some(SITE_LIMIT);
            limits.max_frame_size = Some(SITE_LIMIT);
        });
    }
    let _ = ws
        .get_ref()
        .set_read_timeout(Some(Duration::from_millis(50)));
    // The greeting goes first, before the page can be sent a QSO.
    let greeted = if site {
        lotw_of(&lotw).offer.clone()
    } else {
        None
    };
    let hello = greeting_for(port, &now_iso(), greeted.as_ref());
    if ws.send(Message::text(hello)).is_err() {
        return;
    }
    let (tx, rx) = mpsc::channel();
    let count = {
        let mut c = pages(&clients);
        c.push(Page {
            id,
            tx: tx.clone(),
            site,
        });
        c.len()
    };
    // What the site's pages are told may have changed between this page's greeting and its
    // being one of them: it hears of that as the others did.
    if site {
        let offer = lotw_of(&lotw).offer.clone();
        if offer != greeted {
            let _ = tx.send(status(offer.as_ref(), &now_iso()));
        }
    }
    drop(tx);
    on_clients(count);
    loop {
        if stop.load(Ordering::SeqCst) {
            let _ = ws.close(None);
            let _ = ws.flush();
            break;
        }
        let mut gone = false;
        while let Ok(text) = rx.try_recv() {
            if ws.send(Message::text(text)).is_err() {
                gone = true;
                break;
            }
        }
        if gone {
            break;
        }
        match ws.read() {
            Ok(Message::Text(text)) => {
                let asked = lotw_of(&lotw).asked.clone();
                if let (Some(asked), Some(heard)) = (asked, heard(id, site, text.as_str())) {
                    asked(heard);
                }
            }
            Ok(_) => {}
            Err(tungstenite::Error::Io(e))
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) => {}
            Err(_) => break,
        }
    }
    let count = {
        let mut c = pages(&clients);
        c.retain(|page| page.id != id);
        c.len()
    };
    on_clients(count);
    let asked = lotw_of(&lotw).asked.clone();
    if let Some(asked) = asked {
        asked(Asked::Gone { page: id });
    }
}

/// The origin of the page that connects: what its browser wrote as `Origin`, when it wrote it
/// once. A program that is no browser writes none, and is nobody's page.
fn origin_of(request: &Request) -> Option<String> {
    let mut origins = request.headers().get_all("origin").iter();
    match (origins.next(), origins.next()) {
        (Some(origin), None) => origin.to_str().ok().map(str::to_string),
        _ => None,
    }
}

/// What a page said, as far as the engine is to hear of it: a request of LoTW. Anything else a
/// page says (`qso_result` of a QSO it was sent, a frame of a kind unknown here, text that is no
/// frame) is dropped without a word.
///
/// Of a page that is not the site's nothing is read but the kind and the id, and a frame longer
/// than such a page has any reason to send is not read at all.
fn heard(page: u64, site: bool, text: &str) -> Option<Asked> {
    if !site && text.len() > STRANGER_LIMIT {
        return None;
    }
    let head: Head = serde_json::from_str(text).ok()?;
    if head.kind() != Some(SYNC) {
        return None;
    }
    if !site {
        let id = head.id()?.to_string();
        return Some(Asked::Stranger { page, id });
    }
    if let Ok(frame) = serde_json::from_str::<LotwSync>(text) {
        return Some(Asked::Sync {
            page,
            frame: Box::new(frame),
        });
    }
    // Broken past its id: there is somebody to answer.
    let id = head.id()?.to_string();
    Some(Asked::Unread { page, id })
}

/// A frame of LoTW as the text a page is sent: what `fts_core::lotw` composed, and the time
/// under `timestamp`, which every frame of this endpoint carries. Its keys go out in
/// alphabetical order, as theirs do.
pub(crate) fn stamped(frame: &impl serde::Serialize, now_iso: &str) -> String {
    let mut frame = json!(frame);
    if let Some(keys) = frame.as_object_mut() {
        keys.insert("timestamp".into(), now_iso.into());
    }
    frame.to_string()
}

/// A `lotw_status` frame: what LoTW can do here now, or that it is not offered.
fn status(offer: Option<&Offer>, now_iso: &str) -> String {
    stamped(&StatusFrame::new(offer), now_iso)
}

/// The greeting: what the page shows as the bridge's version and ports.
pub fn greeting(ws_port: u16, now_iso: &str) -> String {
    greeting_for(ws_port, now_iso, None)
}

/// The greeting of one page. A page of the site reads in it what LoTW can do here, under `lotw`,
/// while that is offered; the rest of it is the same for every page.
fn greeting_for(ws_port: u16, now_iso: &str, lotw: Option<&Offer>) -> String {
    let mut info = json!({
        "version": VERSION,
        // The bridge's own UDP port; this program has none for the site.
        "udpPort": 0,
        "wsPort": ws_port,
        "source": "ft-station",
    });
    if let (Some(offer), Some(info)) = (lotw, info.as_object_mut()) {
        info.insert("lotw".into(), json!(offer));
    }
    json!({"type": "hello", "info": info, "timestamp": now_iso}).to_string()
}

/// Now, as an ISO time in UTC: `2026-12-04T10:15:30Z`.
pub fn now_iso() -> String {
    let ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_millis()).ok())
        .unwrap_or(0);
    iso(ms.div_euclid(1000))
}

pub fn iso(unix_seconds: i64) -> String {
    let t = fts_core::adif::UtcTime::from_unix(unix_seconds);
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
        t.year, t.month, t.day, t.hour, t.minute, t.second
    )
}

/// The JSON of one ADIF record (without its `<eor>`) for the site. An empty object when the
/// record has no callsign. `now_iso` is the time of a record that does not say when the QSO was.
pub fn qso_payload(record: &str, now_iso: &str) -> Map<String, Value> {
    let mut call = String::new();
    let mut band = String::new();
    let mut frequency = String::new();
    let mut mode = String::new();
    let mut submode = String::new();
    let mut rst_sent = String::new();
    let mut rst_rcvd = String::new();
    let mut grid = String::new();
    let mut station_callsign = String::new();
    let mut qso_date = String::new();
    let mut time_on = String::new();
    for (tag, value) in fields(record) {
        match tag.to_uppercase().as_str() {
            "CALL" => call = value,
            "BAND" => band = value.to_lowercase(),
            "FREQ" => frequency = mhz_to_khz(&value),
            "MODE" => mode = value.to_uppercase(),
            "SUBMODE" => submode = value.to_uppercase(),
            "RST_SENT" => rst_sent = value,
            "RST_RCVD" => rst_rcvd = value,
            "GRIDSQUARE" => grid = value,
            "STATION_CALLSIGN" => station_callsign = value,
            "QSO_DATE" => qso_date = value,
            "TIME_ON" => time_on = value,
            _ => {}
        }
    }
    let mut payload = Map::new();
    if call.is_empty() {
        return payload;
    }
    if !submode.is_empty() && mode == "MFSK" {
        mode = submode;
    }
    let worked_at = worked_at(&qso_date, &time_on).unwrap_or_else(|| now_iso.to_string());
    payload.insert("workedCallsign".into(), call.into());
    payload.insert("band".into(), band.into());
    if !frequency.is_empty() {
        payload.insert("frequency".into(), frequency.into());
    }
    payload.insert("mode".into(), mode.into());
    payload.insert("rstSent".into(), rst_sent.into());
    payload.insert("rstRecv".into(), rst_rcvd.into());
    payload.insert("workedGrid".into(), grid.into());
    payload.insert("workedAt".into(), worked_at.into());
    payload.insert("activatorCallsign".into(), station_callsign.into());
    payload.insert("rawAdif".into(), record.into());
    payload
}

/// The fields of a record as `<([^:>]+):(\d+)(?::[^>]+)?>([^<]*)` finds them, each value cut to
/// its declared length and trimmed.
fn fields(record: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let b = record.as_bytes();
    let mut i = 0;
    while let Some(off) = record[i..].find('<') {
        let start = i + off;
        i = start + 1;
        // The tag: one or more of anything but ':' and '>'.
        let mut j = start + 1;
        while j < b.len() && b[j] != b':' && b[j] != b'>' {
            j += 1;
        }
        if j == start + 1 || j >= b.len() || b[j] != b':' {
            continue;
        }
        let tag = &record[start + 1..j];
        // The length: one or more digits.
        let mut k = j + 1;
        while k < b.len() && b[k].is_ascii_digit() {
            k += 1;
        }
        if k == j + 1 || k >= b.len() {
            continue;
        }
        let declared: usize = record[j + 1..k].parse().unwrap_or(0);
        // An optional type: ':' and one or more of anything but '>'.
        if b[k] == b':' {
            let mut m = k + 1;
            while m < b.len() && b[m] != b'>' {
                m += 1;
            }
            if m == k + 1 || m >= b.len() {
                continue;
            }
            k = m;
        }
        if b[k] != b'>' {
            continue;
        }
        let value_start = k + 1;
        let value_end = record[value_start..]
            .find('<')
            .map_or(record.len(), |e| value_start + e);
        let value: String = record[value_start..value_end]
            .chars()
            .take(declared)
            .collect();
        out.push((tag.to_string(), value.trim().to_string()));
        i = value_end;
    }
    out
}

/// Megahertz to kilohertz by moving the decimal point: `14.074000` is `14074`, `14.0755` is
/// `14075.5`. Empty for what is not a positive number.
fn mhz_to_khz(value: &str) -> String {
    let Ok(mhz) = value.trim().parse::<f64>() else {
        return String::new();
    };
    if !(mhz > 0.0 && mhz.is_finite()) {
        return String::new();
    }
    let khz = format!("{:.3}", mhz * 1000.0);
    let khz = khz.trim_end_matches('0');
    khz.strip_suffix('.').unwrap_or(khz).to_string()
}

/// `QSO_DATE` and `TIME_ON` as an ISO time, if they make one.
fn worked_at(date: &str, time: &str) -> Option<String> {
    if date.len() != 8 || time.len() < 4 {
        return None;
    }
    let time: String = if time.len() == 4 {
        format!("{time}00")
    } else {
        time.chars().take(6).collect()
    };
    let s = format!("{date}{time}");
    if s.len() != 14 || !s.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let n = |a: usize, b: usize| s[a..b].parse::<u32>().ok();
    let (year, month, day) = (n(0, 4)?, n(4, 6)?, n(6, 8)?);
    let (hour, minute, second) = (n(8, 10)?, n(10, 12)?, n(12, 14)?);
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let days = [
        31,
        if leap { 29 } else { 28 },
        31,
        30,
        31,
        30,
        31,
        31,
        30,
        31,
        30,
        31,
    ];
    if !(1..=12).contains(&month)
        || day == 0
        || day > days[month as usize - 1]
        || hour > 23
        || minute > 59
        || second > 59
    {
        return None;
    }
    Some(format!(
        "{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z"
    ))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use proptest::prelude::*;

    const NOW: &str = "2026-12-04T10:20:00Z";

    #[test]
    fn a_record_makes_the_payload_the_site_reads() {
        // A record with the type of a field and a padded value.
        let record = "<call:5>K1ABC <gridsquare:4>FN42 <mode:4>MFSK <submode:3>FT4 \
                      <rst_sent:3>-10 <rst_rcvd:3>+05 <qso_date:8:D>20261204 <time_on:4>1015 \
                      <qso_date_off:8>20261204 <time_off:6>101645 <band:3>20M \
                      <freq:9>14.081750 <station_callsign:6>UR3PKI <my_gridsquare:4>KN29 ";
        let payload = Value::Object(qso_payload(record, NOW));
        assert_eq!(
            payload.to_string(),
            json!({
                "activatorCallsign": "UR3PKI",
                "band": "20m",
                "frequency": "14081.75",
                "mode": "FT4",
                "rawAdif": record,
                "rstRecv": "+05",
                "rstSent": "-10",
                "workedAt": "2026-12-04T10:15:00Z",
                "workedCallsign": "K1ABC",
                "workedGrid": "FN42",
            })
            .to_string()
        );
        // Keys in alphabetical order.
        assert!(
            payload
                .to_string()
                .starts_with(r#"{"activatorCallsign":"UR3PKI","band":"20m""#)
        );
    }

    #[test]
    fn the_edges_of_qso_payload() {
        // A value longer than declared is cut; MODE stays when it is not MFSK; six digits of
        // time; a frequency of whole kilohertz.
        let p = qso_payload(
            "<CALL:3>UR3PKI<MODE:3>ft8<SUBMODE:3>FT4<TIME_ON:6>101530<QSO_DATE:8>20261204<FREQ:6>14.074",
            NOW,
        );
        assert_eq!(p["workedCallsign"], "UR3");
        assert_eq!(p["mode"], "FT8");
        assert_eq!(p["workedAt"], "2026-12-04T10:15:30Z");
        assert_eq!(p["frequency"], "14074");
        // No date: now. A frequency that is no number: no field.
        let p = qso_payload("<call:5>K1ABC<freq:3>abc", NOW);
        assert_eq!(p["workedAt"], NOW);
        assert!(!p.contains_key("frequency"));
        assert_eq!(p["band"], "");
        // A date that is no date: now.
        let p = qso_payload("<call:5>K1ABC<qso_date:8>20261332<time_on:4>1015", NOW);
        assert_eq!(p["workedAt"], NOW);
        // No callsign: nothing.
        assert!(qso_payload("<band:3>20m <mode:3>FT8", NOW).is_empty());
        assert_eq!(mhz_to_khz("7.0745"), "7074.5");
        assert_eq!(mhz_to_khz("0"), "");
    }

    #[test]
    fn a_page_is_greeted_and_then_hears_the_qsos() {
        let changes = Arc::new(Mutex::new(Vec::new()));
        let c = changes.clone();
        let server = SiteServer::start(0, move |n| c.lock().unwrap().push(n)).unwrap();
        // Rule 7: this machine alone.
        assert!(server.addr.ip().is_loopback());
        let port = server.port();
        let (mut ws, _) =
            tungstenite::connect(format!("ws://127.0.0.1:{port}/ws")).expect("connect");
        let hello: Value = serde_json::from_str(ws.read().unwrap().to_text().unwrap()).unwrap();
        assert_eq!(hello["type"], "hello");
        assert_eq!(hello["info"]["wsPort"], port);
        assert_eq!(hello["info"]["udpPort"], 0);
        assert_eq!(hello["info"]["version"], VERSION);
        for _ in 0..100 {
            if server.clients() == 1 {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(server.clients(), 1);
        let sent = server.publish_qso(&qso_payload("<call:5>K1ABC", NOW), NOW);
        assert_eq!(sent, 1);
        let qso: Value = serde_json::from_str(ws.read().unwrap().to_text().unwrap()).unwrap();
        assert_eq!(qso["type"], "qso_logged");
        assert_eq!(qso["payload"]["workedCallsign"], "K1ABC");
        assert_eq!(qso["timestamp"], NOW);
        ws.close(None).unwrap();
        for _ in 0..200 {
            if server.clients() == 0 {
                break;
            }
            let _ = ws.read();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(server.clients(), 0);
        drop(server);
        assert_eq!(changes.lock().unwrap().as_slice(), &[1, 0]);
    }

    /// Rule 7: the port asked for from the start is the one the site tries first, 8080.
    #[test]
    fn the_port_is_the_one_the_site_tries_first() {
        assert_eq!(crate::settings::Site::default().port, 8080);
    }

    #[test]
    fn a_busy_port_is_passed_over() {
        let busy = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = busy.local_addr().unwrap().port();
        let server = SiteServer::start(port, |_| {}).unwrap();
        assert!(server.port() > port && server.port() < port + PORT_SCAN_SPAN);
    }

    pub(crate) type Socket = tungstenite::WebSocket<tungstenite::stream::MaybeTlsStream<TcpStream>>;

    /// A page connected as a browser showing a page of this origin would: its socket, and the
    /// greeting it was sent.
    pub(crate) fn page(port: u16, origins: &[&str]) -> (Socket, Value) {
        use tungstenite::client::IntoClientRequest;
        let mut request = format!("ws://127.0.0.1:{port}/ws")
            .into_client_request()
            .unwrap();
        for origin in origins {
            request
                .headers_mut()
                .append("Origin", origin.parse().unwrap());
        }
        let (mut ws, _) = tungstenite::connect(request).expect("connect");
        if let tungstenite::stream::MaybeTlsStream::Plain(stream) = ws.get_mut() {
            stream
                .set_read_timeout(Some(Duration::from_secs(10)))
                .unwrap();
        }
        let hello = frame(&mut ws);
        assert_eq!(hello["type"], "hello");
        (ws, hello)
    }

    /// The next frame a page is sent.
    fn frame(ws: &mut Socket) -> Value {
        serde_json::from_str(ws.read().expect("a frame").to_text().unwrap()).unwrap()
    }

    /// A frame of LoTW without the time it was sent at, which each of them carries.
    pub(crate) fn unstamped(mut frame: Value) -> Value {
        let stamp = frame
            .as_object_mut()
            .and_then(|keys| keys.remove("timestamp"));
        let stamp = stamp.as_ref().and_then(Value::as_str).unwrap_or_default();
        assert!(
            stamp.len() == NOW.len() && stamp.ends_with('Z'),
            "{frame} at {stamp:?}"
        );
        frame
    }

    fn connected(server: &SiteServer, pages: usize) {
        for _ in 0..500 {
            if server.clients() == pages {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("{} pages, not {pages}", server.clients());
    }

    fn offer() -> Offer {
        Offer {
            tqsl: Some("2.8.7".into()),
            stations: vec!["UR3PKI".into()],
            login: true,
        }
    }

    /// An endpoint that takes `https://localhost:5173` for the site's too, and what the engine
    /// would hear from it, each thing in a word.
    fn with_lotw() -> (SiteServer, mpsc::Receiver<String>) {
        let server = SiteServer::start(0, |_| {}).unwrap();
        let (tx, rx) = mpsc::channel();
        let tx = Mutex::new(tx);
        server.serve_lotw(vec!["https://localhost:5173".into()], move |asked| {
            let word = match asked {
                Asked::Sync { page, frame } => format!("sync {page} {:?}", frame.id()),
                Asked::Unread { page, id } => format!("unread {page} {id}"),
                Asked::Stranger { page, id } => format!("stranger {page} {id}"),
                Asked::Gone { page } => format!("gone {page}"),
            };
            let _ = tx.lock().unwrap().send(word);
        });
        (server, rx)
    }

    fn told(rx: &mpsc::Receiver<String>) -> String {
        rx.recv_timeout(Duration::from_secs(10))
            .expect("the engine is told")
    }

    /// The number of the page that connected last, of those still connected: the engine's name
    /// for it.
    pub(crate) fn newest_page(server: &SiteServer) -> Option<u64> {
        pages(&server.clients).last().map(|page| page.id)
    }

    fn last_page(server: &SiteServer) -> u64 {
        newest_page(server).unwrap()
    }

    pub(crate) const SITE: &str = "https://uahamaward.com";

    /// A request with no contacts, made this many bytes long by a key nobody reads.
    fn padded(id: &str, bytes: usize) -> String {
        let frame =
            |pad: &str| format!(r#"{{"type":"lotw_sync","id":"{id}","upload":[],"pad":"{pad}"}}"#);
        let text = frame(&"x".repeat(bytes - frame("").len()));
        assert_eq!(text.len(), bytes);
        text
    }

    /// A page that is not the site's hears nothing of LoTW: not in its greeting, not afterwards.
    /// Whose page it is, is the whole origin its browser wrote: scheme, host and port.
    #[test]
    fn only_a_page_of_the_site_is_told_of_lotw() {
        let (server, _asked) = with_lotw();
        server.offer(Some(offer()));
        let port = server.port();
        let plain =
            json!({"version": VERSION, "udpPort": 0, "wsPort": port, "source": "ft-station"});
        let lotw = json!({"tqsl": "2.8.7", "stations": ["UR3PKI"], "login": true});

        let elsewhere: [&[&str]; 10] = [
            &[],
            &["https://evil.example"],
            &["null"],
            &["https://uahamaward.com.evil.example"],
            &["http://uahamaward.com"],
            &["https://uahamaward.com:8443"],
            &["https://uahamaward.com/"],
            &["https://localhost:5174"],
            &["http://localhost:5173"],
            // Two origins are nobody's.
            &[SITE, "https://evil.example"],
        ];
        let mut strangers = Vec::new();
        for origins in elsewhere {
            let (ws, hello) = page(port, origins);
            assert_eq!(hello["info"], plain, "{origins:?}");
            strangers.push(ws);
        }
        let mut ours = Vec::new();
        for origin in [SITE, "https://localhost:5173"] {
            let (ws, hello) = page(port, &[origin]);
            assert_eq!(hello["info"]["lotw"], lotw, "{origin}");
            // The rest of the greeting is the same for every page.
            let mut info = hello["info"].clone();
            info.as_object_mut().unwrap().remove("lotw");
            assert_eq!(info, plain);
            ours.push(ws);
        }
        connected(&server, 12);

        // What LoTW can do here changes: the site's pages hear of it, each change once.
        server.offer(None);
        server.offer(None);
        let mut changed = offer();
        changed.stations.clear();
        server.offer(Some(changed.clone()));
        server.offer(Some(changed));
        assert_eq!(
            server.publish_qso(&qso_payload("<call:5>K1ABC", NOW), NOW),
            12
        );
        for ws in &mut ours {
            assert_eq!(
                unstamped(frame(ws)),
                json!({"type": "lotw_status", "lotw": null})
            );
            assert_eq!(
                unstamped(frame(ws)),
                json!({"type": "lotw_status", "lotw": {"tqsl": "2.8.7", "stations": [], "login": true}})
            );
            assert_eq!(frame(ws)["type"], "qso_logged");
        }
        // And the others heard the QSO, and nothing before it.
        for ws in &mut strangers {
            assert_eq!(frame(ws)["type"], "qso_logged");
        }

        // While LoTW is not offered, the greeting of the site's page says nothing of it either.
        server.offer(None);
        let (_ws, hello) = page(port, &[SITE]);
        assert_eq!(hello["info"], plain);
    }

    /// A frame of LoTW goes out as the endpoint's other frames do: with the time it is sent
    /// at, and its keys in alphabetical order. Nothing else is added to what was composed.
    #[test]
    fn a_frame_of_lotw_is_stamped_as_every_frame_is() {
        use fts_core::lotw::page::{ProgressFrame, Stage};
        assert_eq!(
            status(None, NOW),
            format!(r#"{{"lotw":null,"timestamp":"{NOW}","type":"lotw_status"}}"#)
        );
        assert_eq!(
            status(Some(&offer()), NOW),
            format!(
                r#"{{"lotw":{{"login":true,"stations":["UR3PKI"],"tqsl":"2.8.7"}},"timestamp":"{NOW}","type":"lotw_status"}}"#
            )
        );
        assert_eq!(
            stamped(&ProgressFrame::new("r1", Stage::Sign, 3, 14), NOW),
            format!(
                r#"{{"done":3,"id":"r1","stage":"sign","timestamp":"{NOW}","total":14,"type":"lotw_progress"}}"#
            )
        );
    }

    /// The greeting without LoTW is what it was before LoTW: the same bytes.
    #[test]
    fn the_greeting_of_every_other_page_is_unchanged() {
        assert_eq!(
            greeting(8080, NOW),
            format!(
                r#"{{"info":{{"source":"ft-station","udpPort":0,"version":"{VERSION}","wsPort":8080}},"timestamp":"{NOW}","type":"hello"}}"#
            )
        );
        assert_eq!(greeting_for(8080, NOW, None), greeting(8080, NOW));
        assert_eq!(
            greeting_for(8080, NOW, Some(&offer())),
            format!(
                r#"{{"info":{{"lotw":{{"login":true,"stations":["UR3PKI"],"tqsl":"2.8.7"}},"source":"ft-station","udpPort":0,"version":"{VERSION}","wsPort":8080}},"timestamp":"{NOW}","type":"hello"}}"#
            )
        );
    }

    /// A request of the site's page reaches the engine; one of any other page reaches it as an
    /// id to refuse, with nothing else of it read; whatever else a page says is dropped. And an
    /// answer goes to the page it is for.
    #[test]
    fn what_a_page_asks_of_lotw_is_heard_by_who_asks() {
        use crate::lotw::tests::sync_text;
        let (server, asked) = with_lotw();
        server.offer(Some(offer()));
        let port = server.port();
        let (mut stranger, _) = page(port, &["https://evil.example"]);
        connected(&server, 1);
        let s = last_page(&server);
        let (mut ours, _) = page(port, &[SITE]);
        connected(&server, 2);
        let o = last_page(&server);
        assert_ne!(s, o);

        // Dropped without a word: an answer about a QSO, a kind unknown here, no frame at all,
        // a request nobody could be answered for.
        let dropped = [
            r#"{"type":"qso_result","id":"q1","status":"saved","message":""}"#,
            r#"{"type":"lotw_sync_v2","id":"r0"}"#,
            r#"{"type":"lotw_sync"}"#,
            r#"{"type":"lotw_sync","id":5}"#,
            r#"["lotw_sync","r0"]"#,
            "lotw_sync",
            "",
        ];
        for text in dropped {
            stranger.send(Message::text(text)).unwrap();
        }
        stranger
            .send(Message::text(sync_text("r1", &["DL1ABC"], &[])))
            .unwrap();
        assert_eq!(told(&asked), format!("stranger {s} r1"));
        // The longest frame such a page is heard to.
        stranger
            .send(Message::text(padded("r2", STRANGER_LIMIT)))
            .unwrap();
        assert_eq!(told(&asked), format!("stranger {s} r2"));

        for text in dropped {
            // The site's page asking without an id is the engine's to drop: it is a request.
            if text != r#"{"type":"lotw_sync"}"# && !text.contains(r#""id":5"#) {
                ours.send(Message::text(text)).unwrap();
            }
        }
        ours.send(Message::text(sync_text("r3", &["DL1ABC"], &["K1ABC"])))
            .unwrap();
        assert_eq!(told(&asked), format!("sync {o} Some(\"r3\")"));
        ours.send(Message::text(r#"{"type":"lotw_sync"}"#)).unwrap();
        assert_eq!(told(&asked), format!("sync {o} None"));
        // Broken past its id: a number no float holds, where the contacts are read.
        ours.send(Message::text(
            r#"{"type":"lotw_sync","id":"r4","station":"UR3PKI","upload":[1e999]}"#,
        ))
        .unwrap();
        assert_eq!(told(&asked), format!("unread {o} r4"));
        // A whole log is not too long for the site's page.
        let calls: Vec<String> = (0..8000).map(|n| format!("DL{}ABC", n % 10)).collect();
        let calls: Vec<&str> = calls.iter().map(String::as_str).collect();
        let whole = sync_text("r5", &calls, &[]);
        assert!(whole.len() > 1 << 20);
        ours.send(Message::text(whole)).unwrap();
        assert_eq!(told(&asked), format!("sync {o} Some(\"r5\")"));

        // An answer is for one page.
        assert!(server.tell(o, r#"{"type":"lotw_progress"}"#.into()));
        assert!(!server.tell(o + 1000, "nobody".into()));
        assert_eq!(
            server.publish_qso(&qso_payload("<call:5>K1ABC", NOW), NOW),
            2
        );
        assert_eq!(frame(&mut ours)["type"], "lotw_progress");
        assert_eq!(frame(&mut ours)["type"], "qso_logged");
        assert_eq!(frame(&mut stranger)["type"], "qso_logged");

        // The engine hears that a page has gone, whoever it was.
        ours.close(None).unwrap();
        let _ = ours.read();
        assert_eq!(told(&asked), format!("gone {o}"));
        assert!(!server.tell(o, "too late".into()));
        drop(stranger);
        assert_eq!(told(&asked), format!("gone {s}"));
    }

    /// A page from elsewhere that announces a long frame is let go as the length is read: the
    /// frame itself is not waited for, let alone kept. The other pages do not notice.
    #[test]
    fn a_long_frame_from_elsewhere_costs_nothing_and_breaks_nothing_for_the_others() {
        use std::io::{Read, Write};
        let (server, asked) = with_lotw();
        let port = server.port();
        let (mut ours, _) = page(port, &[SITE]);
        let (mut other, _) = page(port, &[]);
        connected(&server, 2);

        // A browser's handshake by hand, so that a frame can be announced and not sent.
        let mut raw = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
        raw.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        write!(
            raw,
            "GET /ws HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nOrigin: https://evil.example\r\n\
             Upgrade: websocket\r\nConnection: Upgrade\r\n\
             Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n"
        )
        .unwrap();
        connected(&server, 3);
        let long = last_page(&server);
        // A text frame of one byte more than such a page is heard to: its header, with the
        // length in eight bytes and the mask a browser adds, and not a byte of the frame.
        let mut header = vec![0x81, 0xFF];
        header.extend(((STRANGER_LIMIT + 1) as u64).to_be_bytes());
        header.extend([1, 2, 3, 4]);
        raw.write_all(&header).unwrap();
        assert_eq!(told(&asked), format!("gone {long}"));
        connected(&server, 2);
        // The connection is closed: everything sent on it has an end.
        let mut rest = Vec::new();
        raw.read_to_end(&mut rest).unwrap();
        assert!(String::from_utf8_lossy(&rest).contains("\"type\":\"hello\""));

        // The same length is heard from the site's page, which may send a whole log.
        let text = padded("r1", STRANGER_LIMIT + 1);
        ours.send(Message::text(text.clone())).unwrap();
        assert!(told(&asked).starts_with("sync "));
        // And sent whole by a page from elsewhere, it ends that page's connection unheard.
        let _ = other.send(Message::text(text));
        assert!(told(&asked).starts_with("gone "));
        connected(&server, 1);
        assert_eq!(
            server.publish_qso(&qso_payload("<call:5>K1ABC", NOW), NOW),
            1
        );
        assert_eq!(frame(&mut ours)["type"], "qso_logged");
    }

    /// A frame longer than a page from elsewhere may send is not read even where it gets as far
    /// as being looked at.
    /// A page that takes nothing of what it is sent is given up after a while, whoever it is:
    /// the endpoint still closes, and the engine's thread, which closes it, comes back.
    #[test]
    fn a_page_that_reads_nothing_does_not_hold_the_endpoint() {
        let (server, _asked) = with_lotw();
        let (silent, _) = page(server.port(), &["https://evil.example"]);
        connected(&server, 1);
        let id = last_page(&server);
        // More than the sockets between the two hold.
        let piece = "x".repeat(1 << 20);
        for _ in 0..32 {
            assert!(server.tell(id, piece.clone()));
        }
        // The page's thread looks at what it is to send some twenty times a second: by now it
        // is writing, and nobody reads.
        std::thread::sleep(Duration::from_millis(300));
        let (closed, waits) = mpsc::channel();
        std::thread::spawn(move || {
            drop(server);
            let _ = closed.send(());
        });
        waits
            .recv_timeout(WRITE_PATIENCE * 15)
            .expect("the endpoint closes");
        drop(silent);
    }

    #[test]
    fn what_a_page_says_is_read_as_far_as_who_says_it_allows() {
        let fits = padded("r1", STRANGER_LIMIT);
        assert!(
            matches!(heard(4, false, &fits), Some(Asked::Stranger { page: 4, id }) if id == "r1")
        );
        let long = padded("r1", STRANGER_LIMIT + 1);
        assert!(heard(4, false, &long).is_none());
        assert!(matches!(
            heard(4, true, &long),
            Some(Asked::Sync { page: 4, frame }) if frame.id() == Some("r1")
        ));
        // What is broken where the contacts are read is nothing to a page from elsewhere: its
        // contacts are not read.
        let broken = r#"{"type":"lotw_sync","id":"r1","upload":[1e999]}"#;
        assert!(matches!(
            heard(4, false, broken),
            Some(Asked::Stranger { .. })
        ));
        assert!(
            matches!(heard(4, true, broken), Some(Asked::Unread { page: 4, id }) if id == "r1")
        );
        // Broken where the id is read, there is nobody to answer.
        assert!(heard(4, true, r#"{"type":"lotw_sync","id":1e999}"#).is_none());
    }

    /// Something like a record of the log: fields of any length, and what else it may hold.
    fn record_like() -> impl Strategy<Value = String> {
        let piece = prop_oneof![
            "<(call|band|freq|mode|submode|qso_date|time_on|gridsquare|[A-Za-z_]{1,8}):[0-9]{0,20}(:[A-Za-z])?>[^<]{0,10}",
            "\\PC{0,10}",
            "[<>:0-9. ]{0,8}",
        ];
        prop::collection::vec(piece, 0..10).prop_map(|pieces| pieces.concat())
    }

    /// Something like a frame of a page: an object with the keys of a request and anything
    /// under them, or any text.
    fn frame_like() -> impl Strategy<Value = String> {
        let value = prop_oneof![
            Just("\"lotw_sync\"".to_string()),
            Just("\"r1\"".to_string()),
            Just("[]".to_string()),
            Just("[{\"id\":\"q0\",\"adif\":\"<CALL:6>DL1ABC<EOR>\"}]".to_string()),
            Just("1e999".to_string()),
            "\"\\PC{0,12}\"",
            "[0-9.e-]{1,8}",
            "(null|true|\\{\\}|\\[1,\\[2\\]\\])",
        ];
        let key = "(type|id|station|header|upload|check|[a-z]{1,4})";
        let object = prop::collection::vec((key, value), 0..7).prop_map(|pairs| {
            let inside: Vec<String> = pairs
                .iter()
                .map(|(key, value)| format!("\"{key}\":{value}"))
                .collect();
            format!("{{{}}}", inside.join(","))
        });
        prop_oneof![object, "\\PC{0,60}"]
    }

    proptest! {
        /// Whatever a page says, it is heard without a fault; and of a page from elsewhere the
        /// engine hears an id to refuse at the most.
        #[test]
        fn anything_a_page_says_is_heard_or_dropped(text in frame_like(), site: bool) {
            match heard(1, site, &text) {
                None => {}
                Some(Asked::Stranger { page, id }) => {
                    prop_assert!(!site && page == 1);
                    prop_assert!(!id.is_empty() && id.len() <= 64);
                }
                Some(Asked::Sync { page, .. }) => prop_assert!(site && page == 1),
                Some(Asked::Unread { page, id }) => {
                    prop_assert!(site && page == 1 && !id.is_empty());
                }
                Some(Asked::Gone { .. }) => prop_assert!(false, "a frame is not a page leaving"),
            }
        }

        /// A record holds what came off the air and what the operator typed: whatever it is, it
        /// makes a payload that carries it, or none.
        #[test]
        fn any_record_makes_a_payload_or_none(record in record_like()) {
            let payload = qso_payload(&record, NOW);
            prop_assert!(payload.is_empty() || payload["rawAdif"] == record.as_str());
        }
    }
}
