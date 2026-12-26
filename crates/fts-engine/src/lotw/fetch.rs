// SPDX-License-Identifier: GPL-3.0-only
//! Algorithm from UaHam Bridge `src/lotw/report.rs` (MIT).
//!
//! LoTW's own list, over HTTPS: one request with the parameters `fts_core::lotw::report` composes,
//! and the answer as it came. The password is one of the parameters, so the address that is asked
//! is never logged or shown, and neither is an error that could quote it: a failure is one of
//! [`Network`]'s kinds and nothing else.

// The narrowing casts, allowed in the DSP, are watched where numbers come from outside.
#![warn(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_possible_wrap
)]

use std::io::{self, Read};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::Duration;

use fts_core::lotw::report::{self, MAX_BYTES, Network, Query, TIMEOUT_SECONDS, Unfetched};

use super::secret::Password;

/// Ask LoTW at `endpoint`, and wait for its answer no longer than `halted` allows: it is looked at
/// some ten times a second.
///
/// Where LoTW answers with a page and not with a list, the password is cut out of the answer
/// ([`without`]): a page may quote what it was asked with. A list is left as it came: a short
/// password may be a word of one.
pub(crate) fn fetch(
    endpoint: &str,
    query: Query,
    password: &Password,
    halted: &dyn Fn() -> bool,
) -> Result<String, Unfetched> {
    let limits = Limits {
        time: Duration::from_secs(TIMEOUT_SECONDS),
        bytes: MAX_BYTES,
    };
    fetch_within(endpoint, query, password, halted, limits)
}

/// How long an answer may take, and how long it may be.
#[derive(Clone, Copy, Debug)]
struct Limits {
    time: Duration,
    bytes: u64,
}

fn fetch_within(
    endpoint: &str,
    query: Query,
    password: &Password,
    halted: &dyn Fn() -> bool,
    limits: Limits,
) -> Result<String, Unfetched> {
    // The request is made on a thread of its own, so that a stop is seen while it waits for the
    // connection or for LoTW's first byte. A request given up is left to end by itself.
    let given_up = Arc::new(AtomicBool::new(false));
    let (tx, rx) = mpsc::channel();
    let (endpoint, flag) = (endpoint.to_string(), given_up.clone());
    let asking = std::thread::Builder::new()
        .name("lotw-report".into())
        .spawn(move || {
            let _ = tx.send(request(&endpoint, &query, limits, &flag));
        });
    if asking.is_err() {
        return Err(Unfetched::Network(Network::Other));
    }
    let answer = loop {
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(answer) => break answer,
            Err(RecvTimeoutError::Timeout) if halted() => {
                given_up.store(true, Ordering::SeqCst);
                return Err(Unfetched::Stopped);
            }
            Err(RecvTimeoutError::Timeout) => {}
            // The thread ended without an answer.
            Err(RecvTimeoutError::Disconnected) => break Err(Network::Other),
        }
    };
    let mut answer = answer.map_err(Unfetched::Network)?;
    if !password.is_empty() && report::refusal(&answer).is_some() {
        answer = without(&answer, password.expose());
    }
    Ok(answer)
}

/// A page of LoTW's without the password. A page may quote what it was asked with, so the
/// password goes in every spelling it could be quoted in: as it is, as an address carries it, as
/// HTML writes it. And so does whatever the page shows as the value of `password`, up to where a
/// value ends, for an address written in a way of the page's own.
fn without(page: &str, password: &str) -> String {
    if password.is_empty() {
        return page.to_string();
    }
    let mut spellings = vec![password.to_string()];
    for capitals in [true, false] {
        for plus in [true, false] {
            spellings.push(in_an_address(password, capitals, plus));
        }
    }
    for apostrophe in ["&#39;", "&#x27;", "&apos;"] {
        spellings.push(in_html(password, apostrophe));
    }
    // The longest first: a shorter spelling may be a part of a longer one.
    spellings.sort_by_key(|spelling| std::cmp::Reverse(spelling.len()));
    let mut page = page.to_string();
    for spelling in &spellings {
        page = page.replace(spelling.as_str(), "***");
    }

    const NAME: &str = "password=";
    // The same bytes at the same places, so that what is found in one is cut from the other.
    let lower = page.to_ascii_lowercase();
    let ends = |c: char| c.is_whitespace() || matches!(c, '&' | '<' | '>' | '"');
    let mut cut = String::with_capacity(page.len());
    let mut from = 0;
    while let Some(found) = lower.get(from..).and_then(|rest| rest.find(NAME)) {
        let value = from + found + NAME.len();
        let end = page
            .get(value..)
            .and_then(|rest| rest.find(ends))
            .map_or(page.len(), |length| value + length);
        cut.push_str(page.get(from..value).unwrap_or_default());
        if end > value {
            cut.push_str("***");
        }
        from = end;
    }
    cut.push_str(page.get(from..).unwrap_or_default());
    cut
}

/// A text as the query of an address carries it: every byte but a letter, a digit and `-._~` as
/// `%` and two hexadecimal digits, in capitals or not, and a space as `+` where a form is written.
fn in_an_address(text: &str, capitals: bool, plus: bool) -> String {
    let mut written = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            written.push(char::from(byte));
        } else if byte == b' ' && plus {
            written.push('+');
        } else {
            written.push('%');
            for half in [byte >> 4, byte & 15] {
                let digit = char::from_digit(u32::from(half), 16).unwrap_or('0');
                written.push(if capitals {
                    digit.to_ascii_uppercase()
                } else {
                    digit
                });
            }
        }
    }
    written
}

/// A text as HTML writes it, with the apostrophe in the given one of its spellings.
fn in_html(text: &str, apostrophe: &str) -> String {
    let mut written = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => written.push_str("&amp;"),
            '<' => written.push_str("&lt;"),
            '>' => written.push_str("&gt;"),
            '"' => written.push_str("&quot;"),
            '\'' => written.push_str(apostrophe),
            _ => written.push(c),
        }
    }
    written
}

/// The request itself. The body is read in pieces, and between two of them a request that was
/// given up ends.
fn request(
    endpoint: &str,
    query: &Query,
    limits: Limits,
    given_up: &AtomicBool,
) -> Result<String, Network> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(limits.time))
        // A redirection is not followed: the password is in what was asked.
        .max_redirects(0)
        .build()
        .into();
    let mut asking = agent.get(endpoint);
    for (name, value) in query.pairs() {
        asking = asking.query(name, value);
    }
    let mut response = asking.call().map_err(|e| network(&e))?;
    let status = response.status().as_u16();
    if status != 200 {
        return Err(Network::Status(status));
    }
    let mut reader = response
        .body_mut()
        .with_config()
        .limit(limits.bytes)
        .reader();
    let mut body = Vec::new();
    let mut piece = vec![0; 64 << 10];
    loop {
        if given_up.load(Ordering::SeqCst) {
            return Err(Network::Other);
        }
        match reader.read(&mut piece) {
            Ok(0) => break,
            Ok(n) => body.extend(piece.iter().take(n)),
            Err(e) => return Err(network(&ureq::Error::from(e))),
        }
    }
    Ok(String::from_utf8_lossy(&body).into_owned())
}

/// The kind of a failure. The HTTP client's own words are not kept: they may hold the address.
fn network(e: &ureq::Error) -> Network {
    match e {
        ureq::Error::StatusCode(code) => Network::Status(*code),
        ureq::Error::Timeout(_) => Network::TimedOut,
        ureq::Error::BodyExceedsLimit(_) => Network::TooLong,
        ureq::Error::Io(e)
            if matches!(
                e.kind(),
                io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
            ) =>
        {
            Network::TimedOut
        }
        ureq::Error::HostNotFound
        | ureq::Error::ConnectionFailed
        | ureq::Error::Io(_)
        | ureq::Error::Tls(_)
        | ureq::Error::Rustls(_) => Network::NoConnection,
        _ => Network::Other,
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::io::Write;
    use std::net::{Ipv4Addr, TcpListener, TcpStream};
    use std::sync::Mutex;
    use std::time::Instant;

    use fts_core::adif::UtcTime;
    use fts_core::lotw::report::Days;

    use super::*;

    /// What a stand-in for LoTW does with a request.
    #[derive(Clone, Debug)]
    pub(crate) enum Says {
        /// Answers with this status and body.
        Answer(u16, String),
        /// Sends the request on to another address.
        Elsewhere(String),
        /// Takes the request and says nothing.
        Nothing,
    }

    /// A stand-in for LoTW on a port of this computer.
    pub(crate) struct Lotw {
        /// The address to ask.
        pub(crate) endpoint: String,
        /// What was asked: the first line of every request.
        asked: Arc<Mutex<Vec<String>>>,
    }

    impl Lotw {
        /// A listener that answers the first request with the first of `says`, the second with
        /// the second, and every later one with the last.
        pub(crate) fn start(says: Vec<Says>) -> Lotw {
            let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
            let port = listener.local_addr().unwrap().port();
            let asked = Arc::new(Mutex::new(Vec::new()));
            let heard = asked.clone();
            std::thread::spawn(move || {
                let mut held = Vec::new();
                for (at, stream) in listener.incoming().enumerate() {
                    let Ok(mut stream) = stream else { break };
                    let says = says.get(at).or(says.last()).cloned();
                    let Some(line) = request_line(&mut stream) else {
                        continue;
                    };
                    heard.lock().unwrap().push(line);
                    let answer = match says {
                        Some(Says::Answer(status, body)) => format!(
                            "HTTP/1.1 {status} X\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        ),
                        Some(Says::Elsewhere(to)) => format!(
                            "HTTP/1.1 302 Found\r\nLocation: {to}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                        ),
                        // The connection is kept open, and silent.
                        Some(Says::Nothing) | None => {
                            held.push(stream);
                            continue;
                        }
                    };
                    let _ = stream.write_all(answer.as_bytes());
                }
                // Let go with the listener, and no sooner.
                drop(held);
            });
            Lotw {
                endpoint: format!("http://127.0.0.1:{port}/lotwuser/lotwreport.adi"),
                asked,
            }
        }

        /// The first line of every request so far.
        pub(crate) fn asked(&self) -> Vec<String> {
            self.asked.lock().unwrap().clone()
        }
    }

    /// The first line of a request, once its head is in.
    fn request_line(stream: &mut TcpStream) -> Option<String> {
        let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
        let mut head = Vec::new();
        let mut byte = [0];
        while !head.ends_with(b"\r\n\r\n") {
            if stream.read(&mut byte).ok()? == 0 {
                return None;
            }
            head.push(byte[0]);
        }
        Some(String::from_utf8_lossy(&head).lines().next()?.to_string())
    }

    /// A list as LoTW sends one, with these records.
    pub(crate) fn list(records: &[&str]) -> String {
        format!(
            "ARRL Logbook of the World Status Report\n<PROGRAMID:4>LoTW\n<APP_LoTW_NUMREC:{}>{}\n<eoh>\n\n{}<APP_LoTW_EOF>\n",
            records.len().to_string().len(),
            records.len(),
            records.concat()
        )
    }

    const LIMITS: Limits = Limits {
        time: Duration::from_secs(20),
        bytes: 1 << 20,
    };

    fn held(password: &str) -> Query {
        let days = Days {
            station: "UR3PKI".into(),
            from: "2026-12-19".into(),
            to: "2026-12-21".into(),
        };
        Query::held("ur3pki", password, &days)
    }

    #[test]
    fn a_list_comes_back_as_lotw_sent_it() {
        // The password is a word of the list: a list is not touched.
        let record = "<CALL:6>DL1ABC\n<BAND:3>20M\n<MODE:2>CW\n<QSO_DATE:8>20261220\n<eor>\n\n";
        let body = list(&[record]);
        let lotw = Lotw::start(vec![Says::Answer(200, body.clone())]);
        let answer = fetch_within(
            &lotw.endpoint,
            held("CW"),
            &Password::new("CW"),
            &|| false,
            LIMITS,
        );
        assert_eq!(answer, Ok(body));
        let asked = lotw.asked();
        assert_eq!(asked.len(), 1);
        assert!(
            asked[0].starts_with("GET /lotwuser/lotwreport.adi?login=ur3pki&password=CW&"),
            "{asked:?}"
        );
        assert!(asked[0].contains("&qso_owncall=UR3PKI&"), "{asked:?}");
        assert!(asked[0].contains("&qso_startdate=2026-12-19&"), "{asked:?}");
    }

    #[test]
    fn what_lotw_is_asked_with_is_escaped() {
        let lotw = Lotw::start(vec![Says::Answer(200, list(&[]))]);
        let password = Password::new("p&a=s s/пароль#?");
        let query = Query::login_check("ur3 pki", password.expose(), UtcTime::from_unix(0));
        assert!(fetch_within(&lotw.endpoint, query, &password, &|| false, LIMITS).is_ok());
        let asked = lotw.asked();
        assert!(
            asked[0].contains(
                "?login=ur3%20pki&password=p%26a%3Ds%20s%2F%D0%BF%D0%B0%D1%80%D0%BE%D0%BB%D1%8C%23%3F&"
            ),
            "{asked:?}"
        );
    }

    /// A page that quotes what it was asked with does not get the password any further.
    #[test]
    fn the_password_is_cut_out_of_a_page() {
        let page = "<html><body><h1>Error</h1>\
            <p>Bad request: login=ur3pki&amp;password=s3cret-пароль</p>\
            <p>s3cret-пароль is not the password of ur3pki</p></body></html>";
        let lotw = Lotw::start(vec![Says::Answer(200, page.into())]);
        let password = Password::new("s3cret-пароль");
        let answer = fetch_within(
            &lotw.endpoint,
            held(password.expose()),
            &password,
            &|| false,
            LIMITS,
        )
        .unwrap();
        assert!(!answer.contains("s3cret"), "{answer}");
        assert_eq!(answer.matches("***").count(), 2);
        assert!(answer.contains("login=ur3pki&amp;password=***<"));
        let said = report::refusal(&answer).unwrap();
        assert!(said.contains("*** is not the password of ur3pki"), "{said}");
    }

    /// A page may quote the password as the address carried it, or as HTML writes it: it is cut
    /// out in those spellings too, and so is whatever a page shows as the value of `password`.
    #[test]
    fn the_password_is_cut_out_of_a_page_however_it_is_spelled() {
        let password = Password::new("p&a=s <з>'x");
        let page = "<html><body><h1>Error</h1>\
            <p>one login=ur3pki&password=p%26a%3Ds+%3C%D0%B7%3E%27x&qso_query=1</p>\
            <p>two password=p%26a%3ds%20%3c%d0%b7%3e%27x</p>\
            <p>three p&amp;a=s &lt;з&gt;&#39;x is wrong</p>\
            <p>four p&amp;a=s &lt;з&gt;&apos;x and p&amp;a=s &lt;з&gt;&#x27;x</p>\
            <p>five PASSWORD=p%26a=s%20%3Cз%3E'x&amp;login=ur3pki</p>\
            <p>six p&a=s <з>'x</p></body></html>";
        let lotw = Lotw::start(vec![Says::Answer(200, page.into())]);
        let answer = fetch_within(
            &lotw.endpoint,
            held(password.expose()),
            &password,
            &|| false,
            LIMITS,
        )
        .unwrap();
        assert_eq!(
            answer,
            "<html><body><h1>Error</h1>\
            <p>one login=ur3pki&password=***&qso_query=1</p>\
            <p>two password=***</p>\
            <p>three *** is wrong</p>\
            <p>four *** and ***</p>\
            <p>five PASSWORD=***&amp;login=ur3pki</p>\
            <p>six ***</p></body></html>"
        );
        // A password of plain letters is cut once where it stands, not once per spelling.
        assert_eq!(
            without("is abc; Password=abc and", "abc"),
            "is ***; Password=*** and"
        );
        assert_eq!(without("password=abc", ""), "password=abc");
        assert_eq!(without("password=", "abc"), "password=");
    }

    #[test]
    fn a_failure_is_a_kind_and_never_the_clients_words() {
        let network = |e| Err(Unfetched::Network(e));
        let password = Password::new("s3cret");
        let ask = |endpoint: &str, limits| {
            fetch_within(endpoint, held("s3cret"), &password, &|| false, limits)
        };

        let lotw = Lotw::start(vec![Says::Answer(503, "<html>busy</html>".into())]);
        assert_eq!(ask(&lotw.endpoint, LIMITS), network(Network::Status(503)));
        let lotw = Lotw::start(vec![Says::Answer(404, String::new())]);
        assert_eq!(ask(&lotw.endpoint, LIMITS), network(Network::Status(404)));

        // Sent elsewhere, it does not go: the password would go with it.
        let other = Lotw::start(vec![Says::Answer(200, list(&[]))]);
        let lotw = Lotw::start(vec![Says::Elsewhere(other.endpoint.clone())]);
        assert_eq!(ask(&lotw.endpoint, LIMITS), network(Network::Status(302)));
        assert_eq!(lotw.asked().len(), 1);
        assert!(other.asked().is_empty());

        // Nobody listens there.
        let port = {
            let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
            listener.local_addr().unwrap().port()
        };
        let nowhere = format!("http://127.0.0.1:{port}/lotwuser/lotwreport.adi");
        assert_eq!(ask(&nowhere, LIMITS), network(Network::NoConnection));

        // An answer longer than is taken.
        let long = list(&["<CALL:6>DL1ABC<eor>\n".repeat(200).as_str()]);
        let lotw = Lotw::start(vec![Says::Answer(200, long.clone())]);
        let short = Limits {
            bytes: 1000,
            ..LIMITS
        };
        assert_eq!(ask(&lotw.endpoint, short), network(Network::TooLong));
        let enough = Limits {
            bytes: long.len() as u64,
            ..LIMITS
        };
        assert_eq!(ask(&lotw.endpoint, enough), Ok(long));

        // An answer that does not come.
        let lotw = Lotw::start(vec![Says::Nothing]);
        let brief = Limits {
            time: Duration::from_millis(300),
            ..LIMITS
        };
        assert_eq!(ask(&lotw.endpoint, brief), network(Network::TimedOut));
    }

    #[test]
    fn a_stop_ends_the_wait_for_lotw() {
        let lotw = Lotw::start(vec![Says::Nothing]);
        let started = Instant::now();
        let stopped = || started.elapsed() > Duration::from_millis(300);
        let answer = fetch_within(
            &lotw.endpoint,
            held("s3cret"),
            &Password::new("s3cret"),
            &stopped,
            LIMITS,
        );
        assert_eq!(answer, Err(Unfetched::Stopped));
        assert!(started.elapsed() < Duration::from_secs(10));
        assert_eq!(
            lotw.asked().len(),
            1,
            "it had been asked, and was waited for"
        );
    }

    #[test]
    fn the_kinds_of_failure() {
        let io = |kind| ureq::Error::Io(io::Error::new(kind, "x"));
        assert_eq!(network(&ureq::Error::StatusCode(500)), Network::Status(500));
        assert_eq!(network(&ureq::Error::HostNotFound), Network::NoConnection);
        assert_eq!(
            network(&ureq::Error::ConnectionFailed),
            Network::NoConnection
        );
        assert_eq!(
            network(&io(io::ErrorKind::ConnectionReset)),
            Network::NoConnection
        );
        assert_eq!(network(&io(io::ErrorKind::TimedOut)), Network::TimedOut);
        assert_eq!(network(&io(io::ErrorKind::WouldBlock)), Network::TimedOut);
        assert_eq!(network(&ureq::Error::Tls("x")), Network::NoConnection);
        assert_eq!(network(&ureq::Error::BodyExceedsLimit(1)), Network::TooLong);
        assert_eq!(network(&ureq::Error::TooManyRedirects), Network::Other);
        assert_eq!(network(&ureq::Error::BadUri("x".into())), Network::Other);
    }
}
