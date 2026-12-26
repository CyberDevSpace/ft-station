// SPDX-License-Identifier: GPL-3.0-only
//! Algorithm from UaHam Bridge `src/lotw/report.rs` (MIT), data from TQSL `config.xml` V11.36
//! (BSD-like).
//!
//! What LoTW already holds for a callsign, as LoTW itself lists it, and which of its records is
//! which contact of a request.
//!
//! LoTW answers a query with an ADIF file of the account's contacts. `qso_qsl=no` asks for the
//! contacts it has accepted, confirmed or not (its default is confirmations only), and with it
//! `qso_qsorxsince` has to be given, or LoTW answers from where the last query stopped. A query
//! it refuses is answered with a page of HTML, told from a list by having no `<EOH>`.
//!
//! The login and the password travel in the address, as LoTW's interface has it. The engine
//! sends the query. Here its parameters are a type that cannot be printed ([`Query`]), and a
//! request that failed is a kind ([`Network`]) and never the words of an HTTP client, which may
//! quote the address.

// The narrowing casts, allowed in the DSP, are watched where numbers come from outside.
#![warn(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_possible_wrap
)]

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use super::page::{QsoResult, QsoState};
use super::tags::{self, Records};
use super::{Contact, Identity, instant};
use crate::adif::UtcTime;

/// Where LoTW is asked.
pub const ENDPOINT: &str = "https://lotw.arrl.org/lotwuser/lotwreport.adi";

/// How long the engine waits for LoTW's answer, in seconds: LoTW takes its time over a long list.
pub const TIMEOUT_SECONDS: u64 = 300;

/// The longest answer the engine reads, in bytes: a logbook of 100 000 contacts is some 30 MB.
pub const MAX_BYTES: u64 = 128 << 20;

/// Two descriptions of one contact may differ in time: one program logs the start, another the
/// end, a third drops the seconds. LoTW itself matches two operators' records whose times are
/// within 30 minutes of each other, so a record that near is this contact already as far as a
/// confirmation goes, and sending it again would only add a second record nobody can remove.
pub const SAME_CONTACT_SECONDS: i64 = 30 * 60;

/// A record with the same station this close to a contact LoTW does not have is worth the
/// operator's look before the contact goes: a day covers a clock kept on local time and a date
/// off by one. Further off it is another contact with the station, which every log is full of.
pub const NEAR_SECONDS: i64 = 24 * 60 * 60;

/// Why a request to LoTW brought no answer: a kind, and never the words of an HTTP client.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Network {
    /// No answer in [`TIMEOUT_SECONDS`].
    TimedOut,
    /// LoTW could not be reached: no network, no such host, no secure connection.
    NoConnection,
    /// LoTW answered with an HTTP status that is no success.
    Status(u16),
    /// The answer is longer than [`MAX_BYTES`].
    TooLong,
    /// Anything else.
    Other,
}

/// Why LoTW's answer is not in hand: the engine's answer where there is none.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unfetched {
    /// The wait for it was ended.
    Stopped,
    Network(Network),
}

/// Why a request could not be compared with what LoTW holds.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Failure {
    Network(Network),
    /// LoTW answered with something other than a list: most often a wrong login or password.
    /// With what its page said.
    Refused(String),
    /// The list stopped before its end: what is missing from it would be taken for missing from
    /// LoTW.
    CutShort,
    /// A login is saved, and its password is not where it was kept.
    NoPassword,
}

/// What LoTW is asked for: the contacts of one station callsign over the days a request's
/// contacts span, a day wider on each side. The days are whole: LoTW gives the records with a
/// QSO date "on or after" the first and "on or before" the last
/// (`lotw.arrl.org/lotw-help/developer-query-qsos-qsls/`, read 2026-12-26).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Days {
    pub station: String,
    /// `2026-12-19`.
    pub from: String,
    pub to: String,
}

impl Days {
    /// The days of these contacts; `None` when there are none.
    pub(crate) fn of(station: &str, contacts: &[&Contact]) -> Option<Days> {
        let first = contacts.iter().map(|contact| contact.at).min()?;
        let last = contacts.iter().map(|contact| contact.at).max()?;
        Some(Days {
            station: station.to_string(),
            from: day_of(UtcTime::from_unix(first.to_unix() - 86_400)),
            to: day_of(UtcTime::from_unix(last.to_unix() + 86_400)),
        })
    }
}

/// `2026-12-20`.
fn day_of(at: UtcTime) -> String {
    format!("{:04}-{:02}-{:02}", at.year, at.month, at.day)
}

/// The parameters of a query to LoTW, in the order its interface lists them.
///
/// One of them is the password. So this type has neither `Debug` nor `Display`, nothing of it
/// goes into an error, and the engine hands the pairs to its HTTP client and to nothing else.
pub struct Query {
    pairs: Vec<(&'static str, String)>,
}

impl Query {
    /// Everything LoTW holds for a station callsign over these days.
    pub fn held(login: &str, password: &str, days: &Days) -> Query {
        let mut query = Query::since(login, password, "1900-01-01");
        query.pairs.extend([
            ("qso_owncall", days.station.clone()),
            ("qso_startdate", days.from.clone()),
            ("qso_enddate", days.to.clone()),
        ]);
        query
    }

    /// Whether LoTW takes a login: what it received since today is a short list, and a page in
    /// place of a list is its "no" ([`refusal`]).
    pub fn login_check(login: &str, password: &str, today: UtcTime) -> Query {
        Query::since(login, password, &day_of(today))
    }

    fn since(login: &str, password: &str, day: &str) -> Query {
        Query {
            pairs: vec![
                ("login", login.to_string()),
                ("password", password.to_string()),
                ("qso_query", "1".to_string()),
                ("qso_qsl", "no".to_string()),
                ("qso_qsorxsince", day.to_string()),
            ],
        }
    }

    /// The parameters as names and values, not yet encoded for an address.
    pub fn pairs(&self) -> impl Iterator<Item = (&str, &str)> {
        self.pairs
            .iter()
            .map(|(name, value)| (*name, value.as_str()))
    }
}

/// What LoTW's page said, when it answered a query with a page and not with a list; `None` for
/// a list, however short.
pub fn refusal(answer: &str) -> Option<String> {
    tags::header(answer, COUNT)
        .is_none()
        .then(|| visible_text(answer))
}

/// The field of the header that says how many records the list holds.
const COUNT: &str = "APP_LoTW_NUMREC";

/// A contact as LoTW has it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Held {
    pub(crate) band: String,
    pub(crate) mode: String,
    pub(crate) at: UtcTime,
    /// When LoTW received it: `2026-12-20T10:20:00Z`.
    received: Option<String>,
    /// When the other station's record confirmed it, if it has: empty when LoTW gave no date.
    confirmed: Option<String>,
}

impl Held {
    /// What the page is told about a contact found as this record.
    pub(crate) fn result(&self, id: &str) -> QsoResult {
        match &self.confirmed {
            Some(at) => QsoResult {
                at: Some(at.clone()).filter(|at| !at.is_empty()),
                ..QsoResult::new(id, QsoState::Confirmed)
            },
            None => QsoResult {
                at: self.received.clone(),
                ..QsoResult::new(id, QsoState::Present)
            },
        }
    }
}

/// How a contact was found in LoTW's list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Found<'a> {
    No,
    /// LoTW does not have it, and holds another record with this station within
    /// [`NEAR_SECONDS`] that is no contact of the request's: on another band, in another mode,
    /// or at a time further off than counts as the same. Should that be this contact after all,
    /// a band keyed wrong or a clock on local time, sending it makes a second record of it.
    Near(&'a Held),
    /// At the same time, to the second.
    Same(&'a Held),
    /// The same station, band and mode at another time within [`SAME_CONTACT_SECONDS`].
    OtherTime(&'a Held),
}

/// LoTW's list for one station callsign.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Report {
    by_call: BTreeMap<String, Vec<Held>>,
    /// The list arrived to its end: LoTW closes it with `<APP_LoTW_EOF>`, and says in its header
    /// how many records it holds. The tag is to be replaced one day, so the count is taken as
    /// well.
    whole: bool,
}

impl Report {
    /// Reads LoTW's answer, or says what its page said in place of a list.
    pub(crate) fn read(answer: &str) -> Result<Report, String> {
        let Some((announced, tags)) = tags::header(answer, COUNT) else {
            return Err(visible_text(answer));
        };
        let announced = announced.and_then(|count| count.parse::<usize>().ok());
        let mut by_call: BTreeMap<String, Vec<Held>> = BTreeMap::new();
        // Every record an `<EOR>` closes: one that broke off is not in the count.
        let mut count = 0usize;
        for record in Records::of(tags) {
            count += 1;
            let get = |wanted: &str| tags::field(&record, wanted).filter(|value| !value.is_empty());
            let (Some(call), Some(band), Some(date), Some(time)) =
                (get("CALL"), get("BAND"), get("QSO_DATE"), get("TIME_ON"))
            else {
                continue;
            };
            let at = if time.len() == 4 {
                instant(date, &format!("{time}00"))
            } else {
                instant(date, time)
            };
            let Some(at) = at else {
                continue;
            };
            // LoTW says MODE may go one day; APP_LoTW_MODE is the same name under its own tag.
            let mode = get("MODE").or(get("APP_LoTW_MODE")).unwrap_or("");
            let confirmed = get("QSL_RCVD")
                .is_some_and(|flag| flag.eq_ignore_ascii_case("Y"))
                .then(|| {
                    get("APP_LoTW_RXQSL")
                        .and_then(moment)
                        .or(get("QSLRDATE").and_then(day))
                        .unwrap_or_default()
                });
            by_call
                .entry(call.to_ascii_uppercase())
                .or_default()
                .push(Held {
                    band: band.to_ascii_uppercase(),
                    mode: mode.to_ascii_uppercase(),
                    at,
                    received: get("APP_LoTW_RXQSO").and_then(moment),
                    confirmed,
                });
        }
        Ok(Report {
            by_call,
            whole: ends_with_eof(answer) || announced == Some(count),
        })
    }

    /// Whether the list arrived to its end. One that did not is no ground for saying what LoTW
    /// lacks.
    pub(crate) fn whole(&self) -> bool {
        self.whole
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.by_call.is_empty()
    }

    /// Finds the contacts of a request among what LoTW holds, all of them together: one record
    /// answers for one contact.
    ///
    /// Looked up one at a time, two contacts with a station on one band within half an hour of
    /// each other would both be answered by the one record LoTW has, and the second would never
    /// be sent. So every contact and every record of the same station and band that may be one
    /// another are paired, and the pairs are taken nearest in time first, each record and each
    /// contact once.
    ///
    /// Records of a request that are one contact (the same callsign, band, mode and second) are
    /// one record to LoTW and share one answer.
    ///
    /// Two things this does not do. Nearest first is not the pairing that answers the most
    /// contacts: of two contacts twenty minutes apart, and two records a quarter of an hour
    /// after each, the later contact takes the earlier record and the earlier one is left with
    /// none, though each could have had one. It is then shown beside the record left over
    /// ([`Found::Near`]), and the operator is asked. And a record answers for one contact among
    /// those given here: one that is a contact the page did not send, which it has as confirmed
    /// already, is taken by another contact with the station within half an hour of it.
    pub(crate) fn find_all(&self, contacts: &[&Contact]) -> Vec<Found<'_>> {
        let mut found = vec![Found::No; contacts.len()];
        // The first of the records that are one contact stands for the rest.
        let mut first: BTreeMap<Identity<'_>, usize> = BTreeMap::new();
        let mut stands_for: Vec<usize> = Vec::with_capacity(contacts.len());
        let mut by_call: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
        for (index, contact) in contacts.iter().enumerate() {
            let lead = *first.entry(contact.identity()).or_insert(index);
            stands_for.push(lead);
            if lead == index {
                by_call.entry(&contact.call).or_default().push(index);
            }
        }
        for (call, members) in by_call {
            let Some(held) = self.by_call.get(call) else {
                continue;
            };
            // Seconds apart, how the modes agree, the contact, the record.
            let mut pairs: Vec<(i64, u8, usize, usize)> = Vec::new();
            for &index in &members {
                let contact = contacts[index];
                for (place, record) in held.iter().enumerate() {
                    if record.band != contact.band {
                        continue;
                    }
                    let apart = apart(record, contact);
                    if let Some(kin) = kinship(record, contact, apart) {
                        pairs.push((apart, kin, index, place));
                    }
                }
            }
            pairs.sort_unstable();
            let mut taken = vec![false; held.len()];
            for (apart, _, index, place) in pairs {
                if taken[place] || found[index] != Found::No {
                    continue;
                }
                taken[place] = true;
                found[index] = if apart == 0 {
                    Found::Same(&held[place])
                } else {
                    Found::OtherTime(&held[place])
                };
            }
            // What is left over on both sides: a contact LoTW does not have, and a record with
            // the same station, close to it in time, that is nobody's. One record for one
            // contact here too, the nearest in time first.
            let mut left: Vec<(i64, usize, usize)> = Vec::new();
            for &index in members.iter().filter(|&&index| found[index] == Found::No) {
                for (place, record) in held.iter().enumerate() {
                    let apart = apart(record, contacts[index]);
                    if !taken[place] && apart <= NEAR_SECONDS {
                        left.push((apart, index, place));
                    }
                }
            }
            left.sort_unstable();
            for (_, index, place) in left {
                if taken[place] || found[index] != Found::No {
                    continue;
                }
                taken[place] = true;
                found[index] = Found::Near(&held[place]);
            }
        }
        for (index, &lead) in stands_for.iter().enumerate() {
            found[index] = found[lead];
        }
        found
    }
}

/// The seconds between a record of LoTW and a contact.
fn apart(record: &Held, contact: &Contact) -> i64 {
    (record.at.to_unix() - contact.at.to_unix()).abs()
}

/// Whether a record of LoTW on the contact's band, `apart` seconds from it, may be that
/// contact, and how sure the modes make it: less is surer.
///
/// LoTW holds one name for a mode: the one TQSL signed the contact with. An FT8 contact is
/// `FT8` there, `FT4` sent as a submode of `MFSK` is `FT4`, `BPSK31` is `PSK31`, and a mode LoTW
/// has no name for is its group (`DATA`, `PHONE`, `IMAGE`). So a record is the contact's under
/// the mode's or the submode's own name, or under the name TQSL signs the two with
/// ([`signed_as`]), and under no other: `DATA` is also what LoTW calls somebody's contact in a
/// mode it does not name, ten minutes from an FT8 one with the same station. A mode this TQSL
/// does not sign at all may have gone from another program, and is looked for under its group.
///
/// At the same second the mode is not asked about: the callsign, the band and the second are
/// the contact. That is all a record LoTW gives no mode for can be found by; no name is not a
/// name, though a contact with no submode has none there either.
fn kinship(record: &Held, contact: &Contact, apart: i64) -> Option<u8> {
    if apart > SAME_CONTACT_SECONDS {
        return None;
    }
    if !record.mode.is_empty() {
        if record.mode == contact.mode || record.mode == contact.submode {
            return Some(0);
        }
        let signed = signed_as(&contact.mode, &contact.submode);
        if record.mode == signed.unwrap_or_else(|| group(&contact.mode)) {
            return Some(1);
        }
    }
    (apart == 0).then_some(2)
}

/// Whether an answer ends with the tag LoTW closes a list with.
fn ends_with_eof(answer: &str) -> bool {
    const TAG: &[u8] = b"<APP_LoTW_EOF>";
    answer
        .trim_end()
        .as_bytes()
        .last_chunk::<{ TAG.len() }>()
        .is_some_and(|end| end.eq_ignore_ascii_case(TAG))
}

/// The modes LoTW has a name for, sorted. A contact in one of them is in LoTW under that name
/// and under no other.
const LOTW_MODES: [&str; 62] = [
    "AM",
    "AMTOR",
    "ARDOP",
    "ATV",
    "C4FM",
    "CHIP",
    "CLOVER",
    "CONTESTI",
    "CW",
    "DATA",
    "DIGITALVOICE",
    "DOMINO",
    "DSTAR",
    "FAX",
    "FM",
    "FSK31",
    "FSK441",
    "FST4",
    "FT4",
    "FT8",
    "GTOR",
    "HELL",
    "HFSK",
    "IMAGE",
    "ISCAT",
    "JT4",
    "JT65",
    "JT6M",
    "JT9",
    "MFSK16",
    "MFSK8",
    "MINIRTTY",
    "MSK144",
    "MT63",
    "OLIVIA",
    "OPERA",
    "PACKET",
    "PACTOR",
    "PAX",
    "PHONE",
    "PSK10",
    "PSK125",
    "PSK2K",
    "PSK31",
    "PSK63",
    "PSK63F",
    "PSKAM",
    "PSKFEC31",
    "Q15",
    "Q65",
    "QRA64",
    "ROS",
    "RTTY",
    "RTTYM",
    "SSB",
    "SSTV",
    "T10",
    "THOR",
    "THROB",
    "VOI",
    "WINMOR",
    "WSPR",
];

/// The name LoTW gives a contact in a mode it has no name for: the mode's group.
fn group(mode: &str) -> &'static str {
    match mode {
        "CW" => "CW",
        "AM" | "C4FM" | "DIGITALVOICE" | "DSTAR" | "FM" | "PHONE" | "SSB" => "PHONE",
        "ATV" | "FAX" | "IMAGE" | "SSTV" => "IMAGE",
        _ => "DATA",
    }
}

/// The name TQSL signs a contact with, and so the one LoTW has it under; `None` for a mode TQSL
/// does not sign.
///
/// TQSL looks the mode and the submode up together, then the submode alone, then the mode
/// (`src/tqslconvert.cpp`), in a table where a name alone means the last row that has it as a
/// mode or as a submode (`init_adif_map` in `src/location.cpp`). No row of [`SIGNED_AS`] gives
/// a submode another name than the submode alone has, which the tests hold it to, so the first
/// two are one question here. What is in no row is signed under its own name, if LoTW has it.
fn signed_as(mode: &str, submode: &str) -> Option<&'static str> {
    let alone = |name: &str| {
        SIGNED_AS
            .iter()
            .rev()
            .find(|(mode, submode, _)| !name.is_empty() && (*mode == name || *submode == name))
            .map(|(_, _, signed)| *signed)
    };
    alone(submode)
        .or_else(|| alone(mode))
        .or_else(|| LOTW_MODES.iter().find(|name| **name == mode).copied())
}

/// What TQSL signs each mode and submode of ADIF as: the `<adifmap>` of its `config.xml`, every
/// row of it in its order, as the ADIF mode, the submode and LoTW's name.
const SIGNED_AS: [(&str, &str, &str); 150] = [
    ("AM", "", "AM"),
    ("ARDOP", "", "ARDOP"),
    ("ATV", "", "ATV"),
    ("C4FM", "", "C4FM"),
    ("CHIP", "CHIP128", "CHIP"),
    ("CHIP", "CHIP64", "CHIP"),
    ("CHIP", "", "CHIP"),
    ("CLO", "", "CLOVER"),
    ("CONTESTI", "", "CONTESTI"),
    ("CW", "PCW", "CW"),
    ("CW", "", "CW"),
    ("DIGITALVOICE", "", "DIGITALVOICE"),
    ("DOMINO", "DOMINOEX", "DOMINO"),
    ("DOMINO", "DOMINOF", "DOMINO"),
    ("DOMINO", "", "DOMINO"),
    ("DSTAR", "", "DSTAR"),
    ("FAX", "", "FAX"),
    ("FM", "", "FM"),
    ("FSK441", "", "FSK441"),
    ("FT8", "", "FT8"),
    ("HELL", "FMHELL", "HELL"),
    ("HELL", "FSKHELL", "HELL"),
    ("HELL", "HELL80", "HELL"),
    ("HELL", "HFSK", "HFSK"),
    ("HELL", "PSKHELL", "HELL"),
    ("HELL", "", "HELL"),
    ("ISCAT", "ISCAT-A", "ISCAT"),
    ("ISCAT", "ISCAT-B", "ISCAT"),
    ("ISCAT", "", "ISCAT"),
    ("JT4", "JT4A", "JT4"),
    ("JT4", "JT4B", "JT4"),
    ("JT4", "JT4C", "JT4"),
    ("JT4", "JT4D", "JT4"),
    ("JT4", "JT4E", "JT4"),
    ("JT4", "JT4F", "JT4"),
    ("JT4", "JT4G", "JT4"),
    ("JT4", "", "JT4"),
    ("JT65", "JT65A", "JT65"),
    ("JT65", "JT65B", "JT65"),
    ("JT65", "JT65B2", "JT65"),
    ("JT65", "JT65C", "JT65"),
    ("JT65", "JT65C2", "JT65"),
    ("JT65", "", "JT65"),
    ("JT6M", "", "JT6M"),
    ("JT9", "JT9-1", "JT9"),
    ("JT9", "JT9-10", "JT9"),
    ("JT9", "JT9-2", "JT9"),
    ("JT9", "JT9-30", "JT9"),
    ("JT9", "JT9-5", "JT9"),
    ("JT9", "JT9A", "JT9"),
    ("JT9", "JT9B", "JT9"),
    ("JT9", "JT9C", "JT9"),
    ("JT9", "JT9D", "JT9"),
    ("JT9", "JT9E", "JT9"),
    ("JT9", "JT9E FAST", "JT9"),
    ("JT9", "JT9F", "JT9"),
    ("JT9", "JT9F FAST", "JT9"),
    ("JT9", "JT9G", "JT9"),
    ("JT9", "JT9G FAST", "JT9"),
    ("JT9", "JT9H", "JT9"),
    ("JT9", "JT9H FAST", "JT9"),
    ("JT9", "", "JT9"),
    ("MFSK", "FSQCALL", "DATA"),
    ("MFSK", "FST4", "FST4"),
    ("MFSK", "FT4", "FT4"),
    ("MFSK", "JS8", "DATA"),
    ("MFSK", "MFSK11", "DATA"),
    ("MFSK", "MFSK128", "DATA"),
    ("MFSK", "MFSK16", "MFSK16"),
    ("MFSK", "MFSK22", "DATA"),
    ("MFSK", "MFSK31", "DATA"),
    ("MFSK", "MFSK32", "DATA"),
    ("MFSK", "MFSK4", "DATA"),
    ("MFSK", "MFSK64", "DATA"),
    ("MFSK", "MFSK8", "MFSK8"),
    ("MFSK", "Q65", "Q65"),
    ("MFSK", "", "DATA"),
    ("MSK144", "", "MSK144"),
    ("MT63", "", "MT63"),
    ("OLIVIA", "OLIVIA 16/1000", "OLIVIA"),
    ("OLIVIA", "OLIVIA 16/500", "OLIVIA"),
    ("OLIVIA", "OLIVIA 32/1000", "OLIVIA"),
    ("OLIVIA", "OLIVIA 4/125", "OLIVIA"),
    ("OLIVIA", "OLIVIA 4/250", "OLIVIA"),
    ("OLIVIA", "OLIVIA 8/250", "OLIVIA"),
    ("OLIVIA", "OLIVIA 8/500", "OLIVIA"),
    ("OLIVIA", "", "OLIVIA"),
    ("OPERA", "OPERA-BEACON", "OPERA"),
    ("OPERA", "OPERA-QSO", "OPERA"),
    ("OPERA", "", "OPERA"),
    ("PAC", "PAC2", "PACTOR"),
    ("PAC", "PAC3", "PACTOR"),
    ("PAC", "PAC4", "PACTOR"),
    ("PAC", "", "PACTOR"),
    ("PAX", "PAX2", "PAX"),
    ("PAX", "", "PAX"),
    ("PKT", "", "PACKET"),
    ("PSK", "BPSK125", "PSK125"),
    ("PSK", "BPSK31", "PSK31"),
    ("PSK", "BPSK63", "PSK63"),
    ("PSK", "FSK31", "FSK31"),
    ("PSK", "PSK10", "PSK10"),
    ("PSK", "PSK1000", "DATA"),
    ("PSK", "PSK125", "PSK125"),
    ("PSK", "PSK250", "DATA"),
    ("PSK", "PSK31", "PSK31"),
    ("PSK", "PSK500", "DATA"),
    ("PSK", "PSK63", "PSK63"),
    ("PSK", "PSK63F", "PSK63F"),
    ("PSK", "PSKAM10", "PSKAM"),
    ("PSK", "PSKAM31", "PSKAM"),
    ("PSK", "PSKAM50", "PSKAM"),
    ("PSK", "PSKFEC31", "PSKFEC31"),
    ("PSK", "QPSK125", "PSK125"),
    ("PSK", "QPSK250", "DATA"),
    ("PSK", "QPSK31", "PSK31"),
    ("PSK", "QPSK500", "DATA"),
    ("PSK", "QPSK63", "PSK63"),
    ("PSK", "SIM31", "DATA"),
    ("PSK", "", "DATA"),
    ("PSK2K", "PSK2K", "PSK2K"),
    ("Q15", "", "Q15"),
    ("QRA64", "QRA64A", "QRA64"),
    ("QRA64", "QRA64B", "QRA64"),
    ("QRA64", "QRA64C", "QRA64"),
    ("QRA64", "QRA64D", "QRA64"),
    ("QRA64", "QRA64E", "QRA64"),
    ("QRA64", "", "QRA64"),
    ("ROS", "ROS-EME", "ROS"),
    ("ROS", "ROS-HF", "ROS"),
    ("ROS", "ROS-MF", "ROS"),
    ("ROS", "", "ROS"),
    ("RTTY", "ASCI", "RTTY"),
    ("RTTY", "", "RTTY"),
    ("RTTYM", "", "RTTYM"),
    ("SSB", "LSB", "SSB"),
    ("SSB", "USB", "SSB"),
    ("SSB", "", "SSB"),
    ("SSTV", "", "SSTV"),
    ("T10", "", "T10"),
    ("THOR", "", "THOR"),
    ("THRB", "THRBX", "THROB"),
    ("THRB", "", "THROB"),
    ("TOR", "AMTORFEC", "AMTOR"),
    ("TOR", "GTOR", "GTOR"),
    ("TOR", "", "AMTOR"),
    ("V4", "", "DATA"),
    ("VOI", "", "VOI"),
    ("WINMOR", "", "WINMOR"),
    ("WSPR", "", "WSPR"),
];

/// `2026-12-20 10:20:00`, as LoTW writes a moment, as the page reads one.
fn moment(text: &str) -> Option<String> {
    let (date, time) = text.trim().split_once(' ')?;
    let shaped = |text: &str, shape: &str| {
        text.len() == shape.len()
            && text.bytes().zip(shape.bytes()).all(|(b, s)| {
                if s == b'0' {
                    b.is_ascii_digit()
                } else {
                    b == s
                }
            })
    };
    (shaped(date, "0000-00-00") && shaped(time, "00:00:00")).then(|| format!("{date}T{time}Z"))
}

/// `20261220` as `2026-12-20`.
fn day(text: &str) -> Option<String> {
    (text.len() == 8 && text.bytes().all(|b| b.is_ascii_digit()))
        .then(|| format!("{}-{}-{}", &text[..4], &text[4..6], &text[6..]))
}

/// What a person would read of a page: its words without the tags, a space between them, and
/// no more than the first 200 characters. The rest of the page is not gone through: an answer
/// may be [`MAX_BYTES`] long.
fn visible_text(html: &str) -> String {
    const SHOWN: usize = 200;
    let mut text = String::new();
    let mut shown = 0;
    let mut in_tag = false;
    // A tag or white space since the last character taken.
    let mut gap = false;
    for c in html.chars() {
        match c {
            '<' => in_tag = true,
            '>' => {
                in_tag = false;
                gap = true;
            }
            _ if in_tag => {}
            c if c.is_whitespace() => gap = true,
            c => {
                if gap && shown > 0 {
                    text.push(' ');
                    shown += 1;
                }
                gap = false;
                if shown < SHOWN {
                    text.push(c);
                    shown += 1;
                }
                if shown >= SHOWN {
                    break;
                }
            }
        }
    }
    text
}

#[cfg(test)]
pub(crate) mod tests {
    use std::fmt;
    use std::marker::PhantomData;

    use proptest::prelude::*;

    use super::super::tags::tests::adif_like;
    use super::super::tests::contact;
    use super::*;

    /// The shape of LoTW's answer, as its documentation gives it.
    const ANSWER: &str = "ARRL Logbook of the World Status Report\n\
        Generated at 2026-12-25 12:00:00\n\
        Query:\n   OWNCALL: UR3PKI\n\n\
        <PROGRAMID:4>LoTW\n<APP_LoTW_LASTQSORX:19>2026-12-24 20:00:00\n<APP_LoTW_NUMREC:1>4\n<eoh>\n\n\
        <APP_LoTW_OWNCALL:6>UR3PKI\n<STATION_CALLSIGN:6>UR3PKI\n<CALL:6>DL1ABC\n<BAND:3>20M\n<FREQ:8>14.02500\n\
        <MODE:2>CW\n<APP_LoTW_MODEGROUP:2>CW\n<QSO_DATE:8>20261220\n<APP_LoTW_RXQSO:19>2026-12-20 18:55:13\n\
        <TIME_ON:6>101500\n<APP_LoTW_QSO_TIMESTAMP:20>2026-12-20T10:15:00Z\n<QSL_RCVD:1>N\n<eor>\n\n\
        <CALL:6>SP9XYZ\n<BAND:3>40M\n<MODE:3>FT8\n<QSO_DATE:8>20261221\n<APP_LoTW_RXQSO:19>2026-12-21 09:00:00\n\
        <TIME_ON:6>081200\n<QSL_RCVD:1>Y\n<QSLRDATE:8>20261222\n<APP_LoTW_RXQSL:19>2026-12-22 07:30:00\n<eor>\n\n\
        <CALL:6>OK1DEF\n<BAND:3>20M\n<MODE:4>DATA\n<QSO_DATE:8>20261221\n<TIME_ON:4>0900\n<QSL_RCVD:1>N\n<eor>\n\n\
        <CALL:6>SP9XYZ\n<BAND:3>40M\n<MODE:3>FT4\n<QSO_DATE:8>20261221\n<TIME_ON:6>082000\n<QSL_RCVD:1>N\n<eor>\n\n\
        <APP_LoTW_EOF>\n";

    impl Report {
        /// One contact, looked up alone.
        fn find(&self, contact: &Contact) -> Found<'_> {
            self.find_all(&[contact])[0]
        }

        fn len(&self) -> usize {
            self.by_call.values().map(Vec::len).sum()
        }
    }

    /// LoTW's answer with these records: callsign, band, mode, date, time, and whether it is
    /// confirmed.
    pub(crate) fn answer(records: &[(&str, &str, &str, &str, &str, bool)]) -> String {
        let mut answer = String::from("<PROGRAMID:4>LoTW\n<eoh>\n");
        for (call, band, mode, date, time, confirmed) in records {
            answer.push_str(&format!(
                "<CALL:{}>{call}<BAND:{}>{band}<MODE:{}>{mode}<QSO_DATE:8>{date}<TIME_ON:6>{time}\
                 <APP_LoTW_RXQSO:19>2026-12-21 08:00:00<QSL_RCVD:1>{}<eor>\n",
                call.len(),
                band.len(),
                mode.len(),
                if *confirmed {
                    "Y<QSLRDATE:8>20261222"
                } else {
                    "N"
                }
            ));
        }
        answer.push_str("<APP_LoTW_EOF>\n");
        answer
    }

    /// LoTW's list with these records of DL1ABC on 20 m on one day: mode, time, and whether it
    /// is confirmed.
    fn listing(records: &[(&str, &str, bool)]) -> Report {
        let records: Vec<_> = records
            .iter()
            .map(|(mode, time, confirmed)| ("DL1ABC", "20M", *mode, "20261220", *time, *confirmed))
            .collect();
        Report::read(&answer(&records)).unwrap()
    }

    fn present(id: &str, at: &str) -> QsoResult {
        QsoResult {
            at: Some(at.into()),
            ..QsoResult::new(id, QsoState::Present)
        }
    }

    #[test]
    fn lotws_list_is_read_and_a_contact_found_in_it() {
        let report = Report::read(ANSWER).unwrap();
        assert_eq!(report.len(), 4);
        assert!(!report.is_empty());
        assert!(Report::read("<eoh>").unwrap().is_empty());

        let Found::Same(held) =
            report.find(&contact("DL1ABC", "20261220", "101500", "20m", "CW", ""))
        else {
            panic!("not found");
        };
        assert_eq!(held.result("q1"), present("q1", "2026-12-20T18:55:13Z"));
        let Found::Same(held) =
            report.find(&contact("SP9XYZ", "20261221", "081200", "40m", "FT8", ""))
        else {
            panic!("not found");
        };
        assert_eq!(
            held.result("q2"),
            QsoResult {
                at: Some("2026-12-22T07:30:00Z".into()),
                ..QsoResult::new("q2", QsoState::Confirmed)
            }
        );
        // Another band, another station, another day: not this contact. Where LoTW has a record
        // with the station all the same, that is said.
        assert!(matches!(
            report.find(&contact("DL1ABC", "20261220", "101500", "40m", "CW", "")),
            Found::Near(_)
        ));
        assert_eq!(
            report.find(&contact("DL1XYZ", "20261220", "101500", "20m", "CW", "")),
            Found::No
        );
        assert!(matches!(
            report.find(&contact("DL1ABC", "20261221", "101500", "20m", "CW", "")),
            Found::Near(_)
        ));
        // Further off than a day it is simply another contact with the station.
        assert_eq!(
            report.find(&contact("DL1ABC", "20261221", "101501", "20m", "CW", "")),
            Found::No
        );
        assert_eq!(
            report.find(&contact("DL1ABC", "20261219", "101459", "20m", "CW", "")),
            Found::No
        );
        assert_eq!(report.find_all(&[]), []);
    }

    #[test]
    fn a_record_says_when_lotw_received_or_confirmed_it() {
        let record = |rest: &str| {
            let text = format!(
                "<eoh><call:6>dl1abc<band:3>20m<qso_date:8>20261220<time_on:6>101500{rest}<eor>"
            );
            let report = Report::read(&text).unwrap();
            let Found::Same(held) =
                report.find(&contact("DL1ABC", "20261220", "101500", "20m", "CW", ""))
            else {
                panic!("not found: {text}");
            };
            let result = held.result("q");
            (result.state, result.at, held.mode.clone())
        };
        let at = |text: &str| Some(text.to_string());
        // The mode may come under LoTW's own tag, or not at all.
        assert_eq!(record("<mode:2>cw"), (QsoState::Present, None, "CW".into()));
        assert_eq!(
            record("<APP_LoTW_MODE:4>data"),
            (QsoState::Present, None, "DATA".into())
        );
        assert_eq!(
            record("<mode:0><APP_LoTW_MODE:4>DATA").2,
            "DATA",
            "an empty field says nothing: the other tag is read"
        );
        assert_eq!(record(""), (QsoState::Present, None, String::new()));
        assert_eq!(
            record("<APP_LoTW_RXQSO:19>2026-12-20 18:55:13").1,
            at("2026-12-20T18:55:13Z")
        );
        for odd in [
            "2026-12-20",
            "2026-12-20  18:55:13",
            "2026-12-20 18:55",
            "2026/12/20 18:55:13",
        ] {
            assert_eq!(
                record(&format!("<APP_LoTW_RXQSO:{}>{odd}", odd.len())).1,
                None
            );
        }
        // Confirmed: the moment LoTW matched it, else the day of the QSL, else no date at all.
        let confirmed = "<qsl_rcvd:1>y<APP_LoTW_RXQSO:19>2026-12-20 18:55:13";
        assert_eq!(
            record(&format!(
                "{confirmed}<QSLRDATE:8>20261222<APP_LoTW_RXQSL:19>2026-12-22 07:30:00"
            )),
            (
                QsoState::Confirmed,
                at("2026-12-22T07:30:00Z"),
                String::new()
            )
        );
        assert_eq!(
            record(&format!("{confirmed}<QSLRDATE:8>20261222")).1,
            at("2026-12-22")
        );
        assert_eq!(
            record(&format!("{confirmed}<QSLRDATE:7>2026122")),
            (QsoState::Confirmed, None, String::new())
        );
        assert_eq!(
            record(&format!("{confirmed}<QSLRDATE:8>2026122x")),
            (QsoState::Confirmed, None, String::new())
        );
        assert_eq!(
            record(confirmed),
            (QsoState::Confirmed, None, String::new())
        );
        assert_eq!(
            record("<qsl_rcvd:1>n<QSLRDATE:8>20261222").0,
            QsoState::Present
        );
        // A record without what makes a contact, or with a time that is none, is passed over.
        for odd in [
            "<eoh><band:3>20m<qso_date:8>20261220<time_on:6>101500<eor>",
            "<eoh><call:6>dl1abc<qso_date:8>20261220<time_on:6>101500<eor>",
            "<eoh><call:6>dl1abc<band:3>20m<time_on:6>101500<eor>",
            "<eoh><call:6>dl1abc<band:3>20m<qso_date:8>20261220<eor>",
            "<eoh><call:6>dl1abc<band:3>20m<qso_date:8>20261220<time_on:6>251500<eor>",
            "<eoh><call:6>dl1abc<band:3>20m<qso_date:8>20261220<time_on:5>10150<eor>",
            "<eoh><call:0><band:3>20m<qso_date:8>20261220<time_on:6>101500<eor>",
        ] {
            assert_eq!(Report::read(odd).unwrap().len(), 0, "{odd}");
        }
    }

    #[test]
    fn at_the_same_second_the_mode_is_left_out() {
        // Sent as MFSK with a submode this TQSL does not know, LoTW calls it DATA.
        let report = Report::read(ANSWER).unwrap();
        let ft2 = contact("OK1DEF", "20261221", "090000", "20m", "MFSK", "FT2");
        assert!(matches!(report.find(&ft2), Found::Same(_)));
        // And so is a mode LoTW has a name for, under another name at that very second.
        let ssb = contact("OK1DEF", "20261221", "090000", "20m", "SSB", "");
        assert!(matches!(report.find(&ssb), Found::Same(_)));
    }

    #[test]
    fn a_record_at_another_time_is_this_contact_only_in_the_same_mode() {
        let report = Report::read(ANSWER).unwrap();
        // LoTW has it without seconds; the log has the second it ended.
        let late = contact("DL1ABC", "20261220", "101537", "20m", "CW", "");
        assert!(matches!(report.find(&late), Found::OtherTime(_)));
        let early = contact("DL1ABC", "20261220", "101459", "20m", "CW", "");
        assert!(matches!(report.find(&early), Found::OtherTime(_)));
        let edge = contact("DL1ABC", "20261220", "104500", "20m", "CW", "");
        assert!(matches!(report.find(&edge), Found::OtherTime(_)));
        let edge = contact("DL1ABC", "20261220", "094500", "20m", "CW", "");
        assert!(matches!(report.find(&edge), Found::OtherTime(_)));
        assert!(matches!(
            report.find(&contact("DL1ABC", "20261220", "104501", "20m", "CW", "")),
            Found::Near(_)
        ));
        assert!(matches!(
            report.find(&contact("DL1ABC", "20261220", "094459", "20m", "CW", "")),
            Found::Near(_)
        ));
        assert!(matches!(
            report.find(&contact("DL1ABC", "20261220", "101537", "20m", "SSB", "")),
            Found::Near(_)
        ));
        // FT4 as a submode of MFSK is LoTW's FT4, eight minutes from an FT8 contact with the
        // same station: the FT4 record is the one found.
        let ft4 = contact("SP9XYZ", "20261221", "082030", "40m", "MFSK", "FT4");
        let Found::OtherTime(held) = report.find(&ft4) else {
            panic!("not found");
        };
        assert_eq!(held.mode, "FT4");
        assert_eq!(held.result("q").state, QsoState::Present);
        // A mode TQSL has no name for went up as its group, DATA: the same contact a minute
        // later in the log is found, a voice contact is not.
        let ft2 = contact("OK1DEF", "20261221", "090100", "20m", "MFSK", "FT2");
        assert!(matches!(report.find(&ft2), Found::OtherTime(_)));
        assert!(matches!(
            report.find(&contact(
                "OK1DEF", "20261221", "090100", "20m", "SSB", "USB"
            )),
            Found::Near(_)
        ));
    }

    #[test]
    fn a_mode_without_a_name_in_lotw_is_found_under_its_group() {
        // A record of LoTW a minute from the contact, in this mode.
        let found = |held: &str, mode: &str, submode: &str| {
            let report = listing(&[(held, "100000", false)]);
            let logged = contact("DL1ABC", "20261220", "100100", "20m", mode, submode);
            matches!(report.find(&logged), Found::OtherTime(_))
        };
        assert!(found("DATA", "MFSK", "FT2"));
        assert!(found("DATA", "JS8", ""));
        assert!(!found("PHONE", "MFSK", "FT2"));
        assert!(!found("IMAGE", "MFSK", "FT2"));
        assert!(!found("CW", "MFSK", "FT2"));
        // A mode LoTW names is found under that name, the mode's or the submode's, and under
        // no group's.
        assert!(found("SSB", "SSB", "USB"));
        assert!(!found("PHONE", "SSB", "USB"));
        assert!(found("DIGITALVOICE", "DIGITALVOICE", "FREEDV"));
        assert!(!found("PHONE", "DIGITALVOICE", "FREEDV"));
        assert!(found("FT4", "MFSK", "FT4"));
        assert!(!found("DATA", "MFSK", "FT4"));
        assert!(!found("DATA", "RTTY", ""));
        assert!(!found("IMAGE", "SSTV", ""));

        assert_eq!(group("CW"), "CW");
        for voice in ["AM", "C4FM", "DIGITALVOICE", "DSTAR", "FM", "PHONE", "SSB"] {
            assert_eq!(group(voice), "PHONE");
        }
        for picture in ["ATV", "FAX", "IMAGE", "SSTV"] {
            assert_eq!(group(picture), "IMAGE");
        }
        for other in ["MFSK", "FT8", "RTTY", "JS8", ""] {
            assert_eq!(group(other), "DATA");
        }
    }

    #[test]
    fn a_mode_is_found_under_the_name_tqsl_signs_it_with() {
        // A record of LoTW a minute from the contact, in this mode.
        let found = |held: &str, mode: &str, submode: &str| {
            let report = listing(&[(held, "100000", false)]);
            let logged = contact("DL1ABC", "20261220", "100100", "20m", mode, submode);
            matches!(report.find(&logged), Found::OtherTime(_))
        };
        // TQSL has a name of its own for some of what a log says, and LoTW has the contact
        // under it.
        for (held, mode, submode) in [
            ("PSK31", "PSK", "QPSK31"),
            ("PSK31", "PSK", "BPSK31"),
            ("PSK63", "PSK", "QPSK63"),
            ("PSK125", "PSK", "BPSK125"),
            ("PSKAM", "PSK", "PSKAM31"),
            ("PACKET", "PKT", ""),
            ("PACTOR", "PAC", "PAC3"),
            ("AMTOR", "TOR", ""),
            ("AMTOR", "TOR", "AMTORFEC"),
            ("THROB", "THRB", "THRBX"),
            ("CLOVER", "CLO", ""),
            ("CW", "CW", "PCW"),
            ("SSB", "USB", ""),
        ] {
            assert!(found(held, mode, submode), "{held}: {mode} {submode}");
        }
        // Such a contact is under no group's name: `DATA` a minute off is somebody else's.
        for (mode, submode) in [("PSK", "QPSK31"), ("PKT", ""), ("TOR", "AMTORFEC")] {
            assert!(!found("DATA", mode, submode), "{mode} {submode}");
        }
        // What TQSL signs as a group is found under the group's name.
        for (mode, submode) in [
            ("PSK", ""),
            ("PSK", "PSK250"),
            ("V4", ""),
            ("MFSK", ""),
            ("MFSK", "MFSK32"),
        ] {
            assert!(found("DATA", mode, submode), "{mode} {submode}");
        }
        // A mode this TQSL does not sign at all may have gone from another program, as its
        // group.
        assert!(found("DATA", "FT2", ""));
        assert!(!found("PHONE", "FT2", ""));
    }

    #[test]
    fn a_mode_is_signed_as_tqsls_table_has_it() {
        // The submode first, then the mode.
        assert_eq!(signed_as("MFSK", "FT4"), Some("FT4"));
        assert_eq!(signed_as("PSK", "QPSK31"), Some("PSK31"));
        assert_eq!(signed_as("HELL", "HFSK"), Some("HFSK"));
        assert_eq!(signed_as("SSB", "USB"), Some("SSB"));
        assert_eq!(signed_as("MFSK", "FT2"), Some("DATA"));
        assert_eq!(signed_as("DIGITALVOICE", "FREEDV"), Some("DIGITALVOICE"));
        // A name alone is its last row: `PSK` is `DATA`, though its first row is `PSK125`.
        assert_eq!(signed_as("PSK", ""), Some("DATA"));
        assert_eq!(signed_as("MFSK", ""), Some("DATA"));
        assert_eq!(signed_as("FT8", ""), Some("FT8"));
        assert_eq!(signed_as("PKT", ""), Some("PACKET"));
        // What one log calls a submode another calls a mode.
        assert_eq!(signed_as("JS8", ""), Some("DATA"));
        assert_eq!(signed_as("USB", ""), Some("SSB"));
        // A name in no row is LoTW's own, or TQSL does not sign the record.
        assert_eq!(signed_as("MINIRTTY", ""), Some("MINIRTTY"));
        assert_eq!(signed_as("DATA", ""), Some("DATA"));
        assert_eq!(signed_as("PACKET", "X"), Some("PACKET"));
        assert_eq!(signed_as("FT2", ""), None);
        assert_eq!(signed_as("FT2", "X"), None);
        assert_eq!(signed_as("", ""), None);

        // What the lookup rests on in the table: every name in it is one LoTW has, no mode and
        // submode are there twice, and a submode alone is what its row says, which is why the
        // two are not looked up together. That the rows are TQSL's is not held here: they were
        // compared with its `config.xml` when they were written.
        for (index, (mode, submode, signed)) in SIGNED_AS.iter().enumerate() {
            assert!(!mode.is_empty());
            assert!(LOTW_MODES.contains(signed), "{mode} {submode}: {signed}");
            assert!(
                !SIGNED_AS[..index].contains(&(*mode, *submode, *signed)),
                "{mode} {submode}"
            );
            if !submode.is_empty() {
                assert_eq!(signed_as("", submode), Some(*signed), "{mode} {submode}");
            }
        }
    }

    #[test]
    fn a_record_without_a_mode_is_a_contact_only_at_its_second() {
        // No mode is no name: a contact with no submode has none there either, and the two
        // are not the same for it.
        let report = Report::read(
            "<eoh><call:6>DL1ABC<band:3>20M<qso_date:8>20261220<time_on:6>100000<eor>",
        )
        .unwrap();
        let at = |time: &str| contact("DL1ABC", "20261220", time, "20m", "CW", "");
        assert!(matches!(report.find(&at("100000")), Found::Same(_)));
        assert!(matches!(report.find(&at("100100")), Found::Near(_)));
    }

    #[test]
    fn one_record_answers_for_one_contact_and_the_nearest_in_time_has_it() {
        let first = contact("DL1ABC", "20261220", "100000", "20m", "CW", "");
        let second = contact("DL1ABC", "20261220", "102000", "20m", "CW", "");
        // LoTW has both, a minute off each, the earlier one confirmed: each contact is its own
        // record, and the confirmation is the first one's.
        let both = listing(&[("CW", "100100", true), ("CW", "102100", false)]);
        let found = both.find_all(&[&second, &first]);
        let (Found::OtherTime(for_second), Found::OtherTime(for_first)) = (found[0], found[1])
        else {
            panic!("{found:?}");
        };
        assert_eq!(for_first.result("a").state, QsoState::Confirmed);
        assert_eq!(for_first.result("a").at.as_deref(), Some("2026-12-22"));
        assert_eq!(for_second.result("b").state, QsoState::Present);

        // LoTW has one of the two: the other is not in it, and goes.
        let one = listing(&[("CW", "100100", true)]);
        let found = one.find_all(&[&second, &first]);
        assert_eq!(found[0], Found::No);
        assert!(matches!(found[1], Found::OtherTime(_)));
        // Alone, the later contact is within half an hour of that record and is taken for it:
        // LoTW itself would confirm the two as one.
        assert!(matches!(one.find(&second), Found::OtherTime(_)));
        // Nearest first is not the most contacts answered. LoTW has both a quarter of an hour
        // late: the later contact takes the earlier record, and the earlier one is shown the
        // record left over, which is further from it than counts as the same.
        let late = listing(&[("CW", "101500", false), ("CW", "103500", false)]);
        let found = late.find_all(&[&first, &second]);
        let (Found::Near(for_first), Found::OtherTime(for_second)) = (found[0], found[1]) else {
            panic!("{found:?}");
        };
        assert_eq!(for_first.at.adif_time(), "103500");
        assert_eq!(for_second.at.adif_time(), "101500");
        // Equally near, the record in the contact's own mode goes before one found only by its
        // group's name.
        let data = listing(&[("DATA", "100100", false), ("FT2", "095900", false)]);
        let ft2 = contact("DL1ABC", "20261220", "100000", "20m", "MFSK", "FT2");
        let Found::OtherTime(held) = data.find(&ft2) else {
            panic!("not found");
        };
        assert_eq!(held.mode, "FT2");
    }

    #[test]
    fn the_same_contact_twice_in_a_request_is_one_record() {
        let report = listing(&[("CW", "100000", false)]);
        let twin = contact("DL1ABC", "20261220", "100000", "20m", "CW", "");
        let later = contact("DL1ABC", "20261220", "100500", "20m", "CW", "");
        let found = report.find_all(&[&twin, &later, &twin]);
        assert!(matches!(found[0], Found::Same(_)));
        assert_eq!(found[0], found[2]);
        assert_eq!(found[1], Found::No, "the record is the twins'");
    }

    #[test]
    fn a_mode_lotw_names_is_not_found_under_its_groups_name() {
        // DATA at 10:00 is an FT2 contact as TQSL signs it. FT8 with the same station ten
        // minutes later is another contact, and has to go.
        let report = listing(&[("DATA", "100000", false)]);
        let ft2 = contact("DL1ABC", "20261220", "100000", "20m", "MFSK", "FT2");
        let ft8 = contact("DL1ABC", "20261220", "101000", "20m", "FT8", "");
        let ft4 = contact("DL1ABC", "20261220", "101000", "20m", "MFSK", "FT4");
        assert!(matches!(report.find(&ft8), Found::Near(_)));
        assert!(matches!(report.find(&ft4), Found::Near(_)));
        let found = report.find_all(&[&ft8, &ft2]);
        assert_eq!(found[0], Found::No);
        assert!(matches!(found[1], Found::Same(_)));
        // The FT2 contact logged a minute later by another program is still that record; so is
        // JS8, which LoTW has no name for either.
        let ft2_late = contact("DL1ABC", "20261220", "100100", "20m", "MFSK", "FT2");
        assert!(matches!(report.find(&ft2_late), Found::OtherTime(_)));
        let js8 = contact("DL1ABC", "20261220", "100100", "20m", "MFSK", "JS8");
        assert!(matches!(report.find(&js8), Found::OtherTime(_)));
        assert!(LOTW_MODES.is_sorted(), "it is searched as a sorted list");
        assert!(LOTW_MODES.windows(2).all(|pair| pair[0] != pair[1]));
    }

    #[test]
    fn a_record_of_the_station_that_is_nobodys_is_pointed_at() {
        // LoTW has DL1ABC on 20 m at 10:00 and at 14:00. The log has the first, and two more
        // contacts with the station which LoTW lacks.
        let report = listing(&[("CW", "100000", false), ("CW", "140000", false)]);
        let held = contact("DL1ABC", "20261220", "100000", "20m", "CW", "");
        let at_noon = contact("DL1ABC", "20261220", "120000", "20m", "CW", "");
        let at_three = contact("DL1ABC", "20261220", "150000", "20m", "CW", "");
        let other = contact("SP9XYZ", "20261220", "150000", "20m", "CW", "");
        let found = report.find_all(&[&at_noon, &held, &at_three, &other]);
        assert!(matches!(found[1], Found::Same(_)));
        // The one record left over is pointed at once, by the contact nearest to it: it can be
        // one contact at most.
        assert_eq!(found[0], Found::No);
        let Found::Near(record) = found[2] else {
            panic!("{found:?}");
        };
        assert_eq!(
            record.at.to_unix() - at_three.at.to_unix(),
            -3600,
            "the record of 14:00"
        );
        assert_eq!(found[3], Found::No, "LoTW has nothing with that station");
        // A record that answered for a contact is not pointed at by another.
        let only = listing(&[("CW", "100000", false)]);
        assert_eq!(only.find_all(&[&held, &at_noon])[1], Found::No);
        // A day off is near, a second more is not.
        let next_day = contact("DL1ABC", "20261221", "100000", "40m", "CW", "");
        assert!(matches!(only.find(&next_day), Found::Near(_)));
        let later = contact("DL1ABC", "20261221", "100001", "40m", "CW", "");
        assert_eq!(only.find(&later), Found::No);
    }

    #[test]
    fn a_list_that_did_not_arrive_whole_is_known_as_such() {
        assert!(Report::read(ANSWER).unwrap().whole());
        // Without LoTW's closing tag the count in the header has to hold.
        let untagged = ANSWER.replace("<APP_LoTW_EOF>\n", "");
        assert!(Report::read(&untagged).unwrap().whole());
        let cut = &untagged[..untagged.rfind("<CALL:6>SP9XYZ").unwrap()];
        let cut = Report::read(cut).unwrap();
        assert_eq!((cut.len(), cut.whole()), (3, false));
        // A record that broke off is not one of the count, though its callsign and time came.
        let inside = &untagged[..untagged.rfind("<QSL_RCVD:1>N").unwrap()];
        let inside = Report::read(inside).unwrap();
        assert_eq!((inside.len(), inside.whole()), (3, false));
        // Neither a tag nor a count: nothing says it is all there.
        assert!(
            !Report::read("<eoh>\n<CALL:6>DL1ABC<BAND:3>20M<eor>\n")
                .unwrap()
                .whole()
        );
        assert!(!Report::read("<APP_LoTW_NUMREC:1>x<eoh>\n").unwrap().whole());
        assert!(Report::read("<eoh>\n<app_lotw_eof>  \n").unwrap().whole());
        assert!(Report::read("<eoh>\n<APP_LoTW_EOF>").unwrap().whole());
        assert!(!Report::read("<eoh>\n<APP_LoTW_EOF").unwrap().whole());
        assert!(
            !Report::read("<eoh>\n<APP_LoTW_EOF>\n<CALL:6>DL1ABC")
                .unwrap()
                .whole()
        );
        assert!(Report::read("<APP_LoTW_NUMREC:1>0<eoh>").unwrap().whole());
        // A record that is no contact is still one of the count.
        assert!(
            Report::read("<app_lotw_numrec:1>1<eoh><CALL:6>DL1ABC<eor>")
                .unwrap()
                .whole()
        );
    }

    #[test]
    fn a_page_instead_of_a_list_is_lotws_refusal() {
        let page = "<HTML>\n<HEAD><TITLE>ARRL's Logbook of the World</TITLE></HEAD>\n<BODY>\n\
            <P>Username/password incorrect</P>\n</BODY></HTML>";
        let said = "ARRL's Logbook of the World Username/password incorrect";
        assert_eq!(Report::read(page).unwrap_err(), said);
        assert_eq!(refusal(page).as_deref(), Some(said));
        assert_eq!(refusal(ANSWER), None);
        assert_eq!(
            refusal("<eoh>"),
            None,
            "a list with nothing in it is a list"
        );
        assert_eq!(Report::read("<eoh>\n").unwrap().len(), 0);
        assert_eq!(refusal("").as_deref(), Some(""));
        assert_eq!(
            refusal(&format!("<p>{}</p>", "ж".repeat(300)))
                .unwrap()
                .chars()
                .count(),
            200
        );
        // Words, with one space between them whatever stood there.
        assert_eq!(visible_text(" <b>a</b>\n<i>b\tc</i> > d<"), "a b c d");
        assert_eq!(visible_text("a<b c"), "a");
        // The 200 characters may end between two words, and nothing after them is kept.
        let long = format!("{} {}", "a".repeat(199), "b".repeat(9));
        assert_eq!(visible_text(&long), format!("{} ", "a".repeat(199)));
        let long = format!("{} {}", "a".repeat(198), "b".repeat(9));
        assert_eq!(visible_text(&long), format!("{} b", "a".repeat(198)));
        assert_eq!(visible_text(&"a".repeat(200)), "a".repeat(200));
        assert_eq!(visible_text(&"a".repeat(201)), "a".repeat(200));
    }

    /// [`visible_text`] as it is said: the whole page's words, then the first 200 characters.
    fn words_of(html: &str) -> String {
        let mut text = String::new();
        let mut in_tag = false;
        for c in html.chars() {
            match c {
                '<' => in_tag = true,
                '>' => {
                    in_tag = false;
                    text.push(' ');
                }
                c if !in_tag => text.push(c),
                _ => {}
            }
        }
        let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
        text.chars().take(200).collect()
    }

    /// Whether a type can be printed: where it can, the constant of the type itself is the one
    /// read, and where it cannot, the trait's.
    struct Printed<T>(PhantomData<T>);

    trait NotPrinted {
        const DEBUG: bool = false;
        const DISPLAY: bool = false;
    }

    impl<T> NotPrinted for Printed<T> {}

    impl<T: fmt::Debug> Printed<T> {
        const DEBUG: bool = true;
    }

    impl<T: fmt::Display> Printed<T> {
        const DISPLAY: bool = true;
    }

    #[test]
    fn the_query_covers_the_days_of_the_contacts_and_cannot_be_printed() {
        let contacts = [
            contact("DL1ABC", "20261231", "235959", "20m", "CW", ""),
            contact("DL1ABC", "20260301", "000000", "20m", "CW", ""),
        ];
        let contacts: Vec<&Contact> = contacts.iter().collect();
        let days = Days::of("UR3PKI/P", &contacts).unwrap();
        assert_eq!(
            (days.from.as_str(), days.to.as_str(), days.station.as_str()),
            ("2026-02-28", "2027-01-01", "UR3PKI/P")
        );
        assert_eq!(Days::of("UR3PKI", &[]), None);

        let query = Query::held("ur3pki", "p&ss w=rd/+", &days);
        assert_eq!(
            query.pairs().collect::<Vec<_>>(),
            [
                ("login", "ur3pki"),
                ("password", "p&ss w=rd/+"),
                ("qso_query", "1"),
                ("qso_qsl", "no"),
                ("qso_qsorxsince", "1900-01-01"),
                ("qso_owncall", "UR3PKI/P"),
                ("qso_startdate", "2026-02-28"),
                ("qso_enddate", "2027-01-01"),
            ]
        );
        let today = instant("20261225", "101500").unwrap();
        assert_eq!(
            Query::login_check("ur3pki", "secret", today)
                .pairs()
                .collect::<Vec<_>>(),
            [
                ("login", "ur3pki"),
                ("password", "secret"),
                ("qso_query", "1"),
                ("qso_qsl", "no"),
                ("qso_qsorxsince", "2026-12-25"),
            ]
        );
        // The password is one of the pairs: the type that holds them has no way into a log
        // line, an event or an error's text.
        assert_eq!(
            [Printed::<Query>::DEBUG, Printed::<Query>::DISPLAY],
            [false, false]
        );
        assert_eq!(
            [Printed::<Days>::DEBUG, Printed::<String>::DISPLAY],
            [true, true],
            "the check itself works"
        );
    }

    /// A contact and a record of LoTW near each other: a station, a band, a mode, and the
    /// seconds from one moment.
    fn nearby() -> impl Strategy<Value = (usize, usize, usize, i64)> {
        (
            0usize..2,
            0usize..2,
            0usize..MODES.len(),
            prop_oneof![
                (-45i64..45).prop_map(|minutes| minutes * 60),
                -2700i64..2700,
                (-30i64..30).prop_map(|hours| hours * 3600),
            ],
        )
    }

    const CALLS: [&str; 2] = ["DL1ABC", "SP9XYZ"];
    const BANDS: [&str; 2] = ["20M", "40M"];
    /// The mode and submode of a contact, and what LoTW calls it.
    const MODES: [(&str, &str, &str); 6] = [
        ("CW", "", "CW"),
        ("FT8", "", "FT8"),
        ("MFSK", "FT4", "FT4"),
        ("MFSK", "FT2", "DATA"),
        ("SSB", "USB", "SSB"),
        ("PSK", "QPSK31", "PSK31"),
    ];

    proptest! {
        /// Whatever LoTW answers, it is a list or a page with something said.
        #[test]
        fn any_answer_is_a_list_or_a_refusal(answer in prop_oneof![adif_like(), "\\PC{0,64}"]) {
            let log = [
                contact("DL1ABC", "20261220", "101500", "20m", "CW", ""),
                contact("G7SIR", "20261220", "101500", "20m", "MFSK", "FT4"),
            ];
            let log: Vec<&Contact> = log.iter().collect();
            match Report::read(&answer) {
                Ok(report) => {
                    prop_assert_eq!(refusal(&answer), None);
                    prop_assert_eq!(report.find_all(&log).len(), log.len());
                    let records = report.len();
                    prop_assert!(records <= answer.len());
                    prop_assert_eq!(report.is_empty(), records == 0);
                }
                Err(said) => {
                    prop_assert!(said.chars().count() <= 200);
                    prop_assert!(!said.contains(['<', '>', '\n']));
                    prop_assert_eq!(refusal(&answer), Some(said));
                }
            }
        }

        /// Stopping at 200 characters shows what going through the whole page did.
        #[test]
        fn a_page_is_shown_as_its_first_words(
            html in prop_oneof![
                "\\PC{0,300}",
                prop::collection::vec(
                    prop_oneof!["[a-zж]{1,40}", " {1,3}", "\n", "<[a-z ]{0,6}>", "<", ">"],
                    0..120
                )
                .prop_map(|pieces| pieces.concat()),
            ]
        ) {
            prop_assert_eq!(visible_text(&html), words_of(&html));
        }

        /// However the contacts of a request and the records of LoTW lie, a record answers for
        /// one contact at most, the same contact twice has one answer, and what is found is as
        /// near as it is said to be.
        #[test]
        fn a_record_of_lotw_answers_for_one_contact(
            logged in prop::collection::vec(nearby(), 0..8),
            listed in prop::collection::vec(nearby(), 0..8),
        ) {
            let base = instant("20261220", "120000").unwrap().to_unix();
            let at = |offset: i64| UtcTime::from_unix(base + offset);
            let log: Vec<Contact> = logged
                .iter()
                .map(|&(call, band, mode, offset)| Contact {
                    call: CALLS[call].into(),
                    station: "UR3PKI".into(),
                    band: BANDS[band].into(),
                    mode: MODES[mode].0.into(),
                    submode: MODES[mode].1.into(),
                    freq: String::new(),
                    at: at(offset),
                })
                .collect();
            let log: Vec<&Contact> = log.iter().collect();
            let records: Vec<(&str, &str, &str, String, String, bool)> = listed
                .iter()
                .map(|&(call, band, mode, offset)| {
                    let at = at(offset);
                    (CALLS[call], BANDS[band], MODES[mode].2, at.adif_date(), at.adif_time(), false)
                })
                .collect();
            let records: Vec<_> = records
                .iter()
                .map(|(call, band, mode, date, time, confirmed)| {
                    (*call, *band, *mode, date.as_str(), time.as_str(), *confirmed)
                })
                .collect();
            let report = Report::read(&answer(&records)).unwrap();
            prop_assert!(report.whole());
            prop_assert_eq!(report.len(), records.len());

            let found = report.find_all(&log);
            prop_assert_eq!(found.len(), log.len());
            for (index, (contact, found_as)) in log.iter().zip(&found).enumerate() {
                let record = match found_as {
                    Found::No => continue,
                    Found::Near(record) | Found::Same(record) | Found::OtherTime(record) => record,
                };
                let apart = apart(record, contact);
                match found_as {
                    Found::Same(_) => prop_assert!(apart == 0 && record.band == contact.band),
                    Found::OtherTime(_) => {
                        prop_assert!(apart > 0 && apart <= SAME_CONTACT_SECONDS);
                        prop_assert!(record.band == contact.band);
                        // In the mode the contact is signed as, and in no other.
                        let signed = MODES
                            .iter()
                            .find(|(mode, submode, _)| {
                                *mode == contact.mode && *submode == contact.submode
                            })
                            .map(|(_, _, signed)| *signed);
                        prop_assert_eq!(Some(record.mode.as_str()), signed, "{:?}", contact);
                    }
                    _ => prop_assert!(apart <= NEAR_SECONDS),
                }
                for (other, other_as) in log.iter().zip(&found).skip(index + 1) {
                    let shared = match other_as {
                        Found::No => false,
                        Found::Near(held) | Found::Same(held) | Found::OtherTime(held) => {
                            std::ptr::eq(*held, *record)
                        }
                    };
                    if other.identity() == contact.identity() {
                        prop_assert_eq!(other_as, found_as);
                    } else {
                        prop_assert!(!shared, "one record for {contact:?} and {other:?}");
                    }
                }
            }
            // A contact LoTW has at its very second is always found as that.
            for (contact, found_as) in log.iter().zip(&found) {
                let exact = records.iter().any(|(call, band, _, date, time, _)| {
                    *call == contact.call
                        && *band == contact.band
                        && instant(date, time) == Some(contact.at)
                });
                let twins = log.iter().filter(|other| {
                    other.call == contact.call
                        && other.band == contact.band
                        && other.at == contact.at
                });
                if exact && twins.count() == 1 {
                    prop_assert!(matches!(found_as, Found::Same(_)), "{contact:?}: {found_as:?}");
                }
            }
        }
    }
}
