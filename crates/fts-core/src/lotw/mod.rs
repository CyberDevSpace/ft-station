// SPDX-License-Identifier: GPL-3.0-only
//! Algorithm from UaHam Bridge `src/lotw/mod.rs` (MIT).
//!
//! Logbook of The World for the personal logbook on the site: the part that reads no file, opens
//! no socket, starts no program and asks no clock.
//!
//! The site's page asks over its WebSocket for contacts to be sent to LoTW (`lotw_sync`). This
//! program compares them with LoTW's own list, has TQSL on this computer say what it would sign,
//! asks the operator, has TQSL sign and upload, and answers once (`lotw_result`). The password of
//! LoTW and the certificate stay on this computer: the site holds neither.
//!
//! - here: the page's request and one contact of it;
//! - [`report`]: LoTW's list, and which of its records is which contact;
//! - [`tqsl`]: TQSL's command line, the files it is given and what it writes back;
//! - [`run`]: a request worked through to its answer, against a trait for all that is outside;
//! - [`page`]: what goes back to the page.
//!
//! A record of the page never reaches TQSL as it came. It is read into the eight fields LoTW
//! tells one contact from another by, each is checked, and the record TQSL gets is written anew
//! from them: a file of ours holds nothing we did not put there.

// The narrowing casts, allowed in the DSP, are watched where numbers come from outside.
#![warn(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_possible_wrap
)]

use std::fmt::{self, Write as _};
use std::marker::PhantomData;

use serde::de::{DeserializeSeed, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Serialize};

use crate::adif::UtcTime;
use tags::{Tag, Tags};

pub mod page;
pub mod report;
pub mod run;
mod tags;
pub mod tqsl;

/// The `type` of the frame a page asks with.
pub const SYNC: &str = "lotw_sync";

/// More contacts than any logbook on the site holds: a request with more is refused whole.
pub const MAX_RECORDS: usize = 100_000;

/// The ADIF version the records are taken to be written in, when the request's header names none.
const ADIF_VERSION: &str = "3.1.7";

/// One callsign of the LoTW tab: the operator lets this program sign its contacts.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Station {
    pub callsign: String,
    /// The name of the Station Location in TQSL the contacts are signed with.
    pub location: String,
    /// "Do not ask again": a batch of up to [`run::QUIET_BATCH`] contacts goes unasked.
    pub quiet: bool,
}

impl Station {
    /// Whether this is the entry of a request's station callsign.
    fn is(&self, station: &str) -> bool {
        self.callsign.trim().eq_ignore_ascii_case(station)
    }

    /// The entry of a request's station callsign, the first of them.
    pub(crate) fn of<'a>(stations: &'a [Station], station: &str) -> Option<&'a Station> {
        stations.iter().find(|entry| entry.is(station))
    }
}

/// What this program has of a login to LoTW.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Login {
    /// None is saved: nothing is compared with LoTW's list.
    NotSaved,
    /// One is saved, and its password is not where it was kept. That is no "not saved": the
    /// operator set a comparison up and is told that it failed.
    NoPassword,
    /// A login with its password.
    Ready,
}

impl Login {
    /// What is had of a login: its name as the settings hold it, and whether its password could
    /// be read from where it is kept.
    pub fn of(login: &str, has_password: bool) -> Login {
        match (login.trim().is_empty(), has_password) {
            (true, _) => Login::NotSaved,
            (false, true) => Login::Ready,
            (false, false) => Login::NoPassword,
        }
    }
}

/// What a key of a frame is read into: the kind of value wanted there, and what a value of any
/// other kind is taken for.
///
/// A value of another kind is read past, and nothing of it is kept, however long it is. It does
/// not make the frame unreadable, for a request has to be read far enough to be answered by its
/// id; and a page must not have this program hold a list as long as a frame may be by putting
/// it where an id belongs.
///
/// What does make a frame unreadable is text that is no JSON to the reader: a number no float
/// holds, or half a character written as an escape, where a key this program knows is read.
/// Under a key it does not know the same is read past. So a frame may read as a [`Head`] and
/// not as a [`Sync`], and the engine answers such a one by the head's id
/// ([`Unreadable::Broken`]).
trait Wanted<'de>: Sized {
    /// What a value of another kind is taken for.
    fn other() -> Self;

    /// What `null` is taken for.
    fn null() -> Self {
        Self::other()
    }

    fn text(_: &str) -> Self {
        Self::other()
    }

    fn list<A: SeqAccess<'de>>(mut list: A) -> Result<Self, A::Error> {
        while list.next_element::<IgnoredAny>()?.is_some() {}
        Ok(Self::other())
    }

    fn object<A: MapAccess<'de>>(mut object: A) -> Result<Self, A::Error> {
        while object.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
        Ok(Self::other())
    }
}

/// Reads a value into what is [`Wanted`] of it.
struct Reader<T>(PhantomData<T>);

/// A value of a frame, read into what is wanted of it.
fn wanted<'de, D: Deserializer<'de>, T: Wanted<'de>>(from: D) -> Result<T, D::Error> {
    from.deserialize_any(Reader(PhantomData))
}

impl<'de, T: Wanted<'de>> DeserializeSeed<'de> for Reader<T> {
    type Value = T;

    fn deserialize<D: Deserializer<'de>>(self, from: D) -> Result<T, D::Error> {
        from.deserialize_any(self)
    }
}

impl<'de, T: Wanted<'de>> Visitor<'de> for Reader<T> {
    type Value = T;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a value of a frame")
    }

    fn visit_unit<E>(self) -> Result<T, E> {
        Ok(T::null())
    }

    fn visit_bool<E>(self, _: bool) -> Result<T, E> {
        Ok(T::other())
    }

    fn visit_i64<E>(self, _: i64) -> Result<T, E> {
        Ok(T::other())
    }

    fn visit_u64<E>(self, _: u64) -> Result<T, E> {
        Ok(T::other())
    }

    fn visit_f64<E>(self, _: f64) -> Result<T, E> {
        Ok(T::other())
    }

    fn visit_str<E>(self, text: &str) -> Result<T, E> {
        Ok(T::text(text))
    }

    fn visit_seq<A: SeqAccess<'de>>(self, list: A) -> Result<T, A::Error> {
        T::list(list)
    }

    fn visit_map<A: MapAccess<'de>>(self, object: A) -> Result<T, A::Error> {
        T::object(object)
    }
}

/// The longest text of a frame that is kept. The site's header and its records are a few
/// hundred bytes each.
const MAX_TEXT: usize = 4096;

/// A text, and `None` for anything else: a longer text than any the site writes is read past
/// like a value of another kind, not kept to be measured afterwards.
impl Wanted<'_> for Option<String> {
    fn other() -> Self {
        None
    }

    fn text(text: &str) -> Self {
        (text.len() <= MAX_TEXT).then(|| text.to_string())
    }
}

/// A key at the top of a frame.
#[derive(Deserialize)]
#[serde(field_identifier, rename_all = "lowercase")]
enum Place {
    Type,
    Id,
    Station,
    Header,
    Upload,
    Check,
    #[serde(other)]
    Other,
}

/// What a key at the top of a frame was found to hold.
enum Written<T> {
    Never,
    Once(T),
    /// Which of the two was meant is not guessed, and the two readers of a frame do not take
    /// one each.
    Twice,
}

impl<T> Written<T> {
    fn put(&mut self, value: T) {
        *self = match self {
            Written::Never => Written::Once(value),
            Written::Once(_) | Written::Twice => Written::Twice,
        };
    }
}

impl Written<Option<String>> {
    /// The text of a key written once.
    fn text(self) -> Option<String> {
        match self {
            Written::Once(text) => text,
            Written::Never | Written::Twice => None,
        }
    }
}

impl Written<List> {
    /// The list of a key: none for a key that is not there, and no list for one written twice.
    fn list(self) -> List {
        match self {
            Written::Never => List::default(),
            Written::Once(list) => list,
            Written::Twice => List::malformed(),
        }
    }
}

/// Reads the text under a key of a frame.
fn text_of<'de, A: MapAccess<'de>>(object: &mut A) -> Result<Option<String>, A::Error> {
    object.next_value_seed(Reader(PhantomData))
}

/// A text of a frame without the blanks around it, when there is one of `max` bytes at most.
fn short(text: Option<&String>, max: usize) -> Option<&str> {
    let text = text?.trim();
    (!text.is_empty() && text.len() <= max).then_some(text)
}

/// The longest id a request or a contact is told by.
const MAX_ID: usize = 64;

/// The start of any frame a page sends: what it is, and the id it is answered by. Read before the
/// rest, so that a page LoTW is not offered to is refused by the id alone and the records it sent
/// are never read.
#[derive(Debug, Default)]
pub struct Head {
    kind: Option<String>,
    id: Option<String>,
}

/// A frame is an object. Anything else, a list of the same values included, is a frame with
/// nothing in it.
impl<'de> Wanted<'de> for Head {
    fn other() -> Self {
        Head::default()
    }

    fn object<A: MapAccess<'de>>(mut object: A) -> Result<Self, A::Error> {
        let (mut kind, mut id) = (Written::Never, Written::Never);
        while let Some(place) = object.next_key()? {
            match place {
                Place::Type => kind.put(text_of(&mut object)?),
                Place::Id => id.put(text_of(&mut object)?),
                Place::Station | Place::Header | Place::Upload | Place::Check | Place::Other => {
                    object.next_value::<IgnoredAny>()?;
                }
            }
        }
        Ok(Head {
            kind: kind.text(),
            id: id.text(),
        })
    }
}

impl<'de> Deserialize<'de> for Head {
    fn deserialize<D: Deserializer<'de>>(from: D) -> Result<Self, D::Error> {
        wanted(from)
    }
}

impl Head {
    /// The frame's `type`.
    pub fn kind(&self) -> Option<&str> {
        self.kind.as_deref()
    }

    /// The id a request is answered by, if the frame has one.
    pub fn id(&self) -> Option<&str> {
        short(self.id.as_ref(), MAX_ID)
    }
}

/// A `lotw_sync` frame as the page sent it, not yet looked into: [`run::perform`] reads it.
#[derive(Debug, Default)]
pub struct Sync {
    id: Option<String>,
    station: Option<String>,
    header: Option<String>,
    upload: List,
    check: List,
}

impl<'de> Wanted<'de> for Sync {
    fn other() -> Self {
        Sync::default()
    }

    fn object<A: MapAccess<'de>>(mut object: A) -> Result<Self, A::Error> {
        let (mut id, mut station, mut header) = (Written::Never, Written::Never, Written::Never);
        let (mut upload, mut check) = (Written::Never, Written::Never);
        while let Some(place) = object.next_key()? {
            match place {
                Place::Id => id.put(text_of(&mut object)?),
                Place::Station => station.put(text_of(&mut object)?),
                Place::Header => header.put(text_of(&mut object)?),
                Place::Upload => upload.put(object.next_value()?),
                Place::Check => check.put(object.next_value()?),
                Place::Type | Place::Other => {
                    object.next_value::<IgnoredAny>()?;
                }
            }
        }
        Ok(Sync {
            id: id.text(),
            station: station.text(),
            header: header.text(),
            upload: upload.list(),
            check: check.list(),
        })
    }
}

impl<'de> Deserialize<'de> for Sync {
    fn deserialize<D: Deserializer<'de>>(from: D) -> Result<Self, D::Error> {
        wanted(from)
    }
}

impl Sync {
    /// The id the request is answered by. A frame without one cannot be answered at all.
    pub fn id(&self) -> Option<&str> {
        short(self.id.as_ref(), MAX_ID)
    }

    /// The callsign the request is for, in capitals, or why the frame names none.
    fn named(&self) -> Result<String, Unreadable> {
        let station = short(self.station.as_ref(), 20)
            .ok_or(Unreadable::NoStation)?
            .to_ascii_uppercase();
        if is_callsign(&station) {
            Ok(station)
        } else {
            Err(Unreadable::StationNotCallsign)
        }
    }

    /// The callsign the request is for, as its run names it, for whoever shows a request before
    /// it is read. `None` for a frame that names none: its run ends as it begins.
    pub fn station(&self) -> Option<String> {
        self.named().ok()
    }
}

/// One contact of a request: the site's id for it and its ADIF record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Item {
    pub(crate) id: String,
    pub(crate) adif: String,
}

/// An entry of `upload` or `check`: an item, or `None` for what is not `{id, adif}`.
struct Entry(Option<Item>);

/// A key of an entry.
#[derive(Deserialize)]
#[serde(field_identifier, rename_all = "lowercase")]
enum Key {
    Id,
    Adif,
    #[serde(other)]
    Other,
}

impl<'de> Wanted<'de> for Entry {
    fn other() -> Self {
        Entry(None)
    }

    fn object<A: MapAccess<'de>>(mut object: A) -> Result<Self, A::Error> {
        let (mut id, mut adif) = (None, None);
        // A key that is no text, or is written twice, makes the entry none.
        let mut sound = true;
        while let Some(key) = object.next_key()? {
            let place = match key {
                Key::Id => &mut id,
                Key::Adif => &mut adif,
                Key::Other => {
                    object.next_value::<IgnoredAny>()?;
                    continue;
                }
            };
            let text = object.next_value_seed(Reader::<Option<String>>(PhantomData))?;
            sound &= place.is_none() && text.is_some();
            *place = text;
        }
        let item = |id: String, adif| {
            Some(Item {
                id: short(Some(&id), MAX_ID)?.to_string(),
                adif,
            })
        };
        Ok(Entry(match (sound, id, adif) {
            (true, Some(id), Some(adif)) => item(id, adif),
            _ => None,
        }))
    }
}

impl<'de> Deserialize<'de> for Entry {
    fn deserialize<D: Deserializer<'de>>(from: D) -> Result<Self, D::Error> {
        wanted(from)
    }
}

/// `upload` or `check` as it came: its items, or that it is not a list of them.
#[derive(Debug, Default)]
struct List {
    items: Vec<Item>,
    /// Not a list, or an entry of it is not `{id, adif}`.
    malformed: bool,
    /// More entries than a whole request may hold.
    too_many: bool,
}

impl List {
    fn malformed() -> Self {
        List {
            malformed: true,
            ..List::default()
        }
    }
}

/// A list is read entry by entry, and no more of them are kept than a request may hold: what a
/// page sends is bounded by what this program is ready to keep, not by what the page chose to
/// send.
impl<'de> Wanted<'de> for List {
    fn other() -> Self {
        List::malformed()
    }

    // `null` is no contacts, as a missing key is.
    fn null() -> Self {
        List::default()
    }

    fn list<A: SeqAccess<'de>>(mut seq: A) -> Result<Self, A::Error> {
        let mut list = List::default();
        // Read to its end whatever it holds: an entry past the limit is dropped as it is read.
        while let Some(Entry(entry)) = seq.next_element()? {
            match entry {
                None => list.malformed = true,
                Some(_) if list.items.len() == MAX_RECORDS => list.too_many = true,
                Some(item) => list.items.push(item),
            }
        }
        Ok(list)
    }
}

impl<'de> Deserialize<'de> for List {
    fn deserialize<D: Deserializer<'de>>(from: D) -> Result<Self, D::Error> {
        wanted(from)
    }
}

/// Why a frame is not a request this program can work through.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Unreadable {
    /// No id: there is nothing to answer it by.
    NoId,
    /// The engine's: the frame's text is broken where the request is read, though its id could
    /// be read ([`Head`]).
    Broken,
    NoStation,
    StationNotCallsign,
    /// `upload` or `check` is not a list of `{id, adif}`.
    ListsMalformed,
    /// More than [`MAX_RECORDS`] contacts.
    TooMany,
}

/// A `lotw_sync` that can be worked through.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Request {
    pub(crate) id: String,
    /// The station callsign, upper case.
    pub(crate) station: String,
    /// The ADIF version the site's records are written in.
    pub(crate) adif_version: String,
    /// Not in LoTW yet, as far as the site knows.
    pub(crate) upload: Vec<Item>,
    /// Sent before and not confirmed yet, or only to be compared: looked up, never sent.
    pub(crate) check: Vec<Item>,
}

impl Request {
    /// The request in a frame, or why the frame is none.
    pub(crate) fn read(frame: Sync) -> Result<Request, Unreadable> {
        let id = frame.id().ok_or(Unreadable::NoId)?.to_string();
        let station = frame.named()?;
        if frame.upload.malformed || frame.check.malformed {
            return Err(Unreadable::ListsMalformed);
        }
        if frame.upload.too_many
            || frame.check.too_many
            || frame.upload.items.len() + frame.check.items.len() > MAX_RECORDS
        {
            return Err(Unreadable::TooMany);
        }
        // The version goes into the header of a file of ours: only what looks like one does.
        let adif_version = frame
            .header
            .as_deref()
            .and_then(|header| tags::header(header, "ADIF_VER"))
            .and_then(|(version, _)| version)
            .filter(|version| {
                !version.is_empty()
                    && version.len() <= 12
                    && version.bytes().all(|b| b.is_ascii_digit() || b == b'.')
            })
            .unwrap_or(ADIF_VERSION)
            .to_string();
        Ok(Request {
            id,
            station,
            adif_version,
            upload: frame.upload.items,
            check: frame.check.items,
        })
    }
}

/// Whether a text is a callsign as LoTW's side of things has one: capitals, digits and strokes,
/// with a letter and a digit among them. Looser than a callsign of an FT8 message, which a
/// station signing `/QRP` or from a third country is not.
pub(crate) fn is_callsign(text: &str) -> bool {
    (3..=20).contains(&text.len())
        && text
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'/')
        && text.bytes().any(|b| b.is_ascii_digit())
        && text.bytes().any(|b| b.is_ascii_uppercase())
}

/// The longest band that TQSL holds (`TQSL_BAND_MAX` in its `src/tqsllib.h`); every band of
/// ADIF fits. A longer field stops TQSL's reader in the middle of the record, so a record with
/// one never reaches it. TQSL 2.8.7 names a record with a band of eight without its band, three
/// times over, and signs nothing of it.
const MAX_BAND: usize = 6;

/// The longest mode or submode that TQSL holds (`TQSL_MODE_MAX`). TQSL 2.8.7 names a record with
/// a submode of seventeen and signs it all the same, without the submode. A callsign of twenty
/// and a frequency of ours fit what TQSL holds of them.
const MAX_MODE: usize = 16;

/// A band or a mode: one word of letters, digits, `.`, `-` and `_`.
fn is_word(text: &str, max: usize) -> bool {
    !text.is_empty()
        && text.len() <= max
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-' || b == b'_')
}

/// A frequency in MHz as the site writes one: digits, with one point at most.
fn is_frequency(text: &str) -> bool {
    text.len() <= 16
        && text.bytes().all(|b| b.is_ascii_digit() || b == b'.')
        && text.bytes().any(|b| b.is_ascii_digit())
        && text.bytes().filter(|b| *b == b'.').count() <= 1
}

/// The moment of an ADIF date and time, `YYYYMMDD` and `HHMMSS`; `None` for what is no moment,
/// the 30th of February or 24 o'clock, and for a year before 1900.
pub(crate) fn instant(date: &str, time: &str) -> Option<UtcTime> {
    let digits =
        |text: &str, len: usize| text.len() == len && text.bytes().all(|b| b.is_ascii_digit());
    if !digits(date, 8) || !digits(time, 6) {
        return None;
    }
    let at = UtcTime {
        year: date.get(..4)?.parse().ok()?,
        month: date.get(4..6)?.parse().ok()?,
        day: date.get(6..8)?.parse().ok()?,
        hour: time.get(..2)?.parse().ok()?,
        minute: time.get(2..4)?.parse().ok()?,
        second: time.get(4..6)?.parse().ok()?,
    };
    // What is no moment turns into another one and does not come back.
    (at.year >= 1900 && UtcTime::from_unix(at.to_unix()) == at).then_some(at)
}

/// `2026-12-20T10:15:00Z`: a moment as the page reads one.
pub(crate) fn iso(at: UtcTime) -> String {
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
        at.year, at.month, at.day, at.hour, at.minute, at.second
    )
}

/// What a contact is for LoTW: the fields it tells one record from another by. A record with
/// another callsign, station callsign, date, time, band or mode is a new contact there, and
/// nothing leaves LoTW.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Contact {
    pub(crate) call: String,
    pub(crate) station: String,
    /// Upper case: `20M`.
    pub(crate) band: String,
    pub(crate) mode: String,
    pub(crate) submode: String,
    /// MHz as the site wrote it, or empty.
    pub(crate) freq: String,
    pub(crate) at: UtcTime,
}

/// What makes two records one contact for LoTW: the frequency is no part of it.
pub(crate) type Identity<'a> = (&'a str, &'a str, &'a str, &'a str, UtcTime);

impl Contact {
    /// The contact in an ADIF record of the page, or what is wrong with the record. Of a field
    /// written twice the later counts, and what follows the record's end is not looked at.
    pub(crate) fn read(record: &str) -> Result<Contact, Flaw> {
        let (mut call, mut station, mut band, mut mode) = ("", "", "", "");
        let (mut submode, mut freq, mut date, mut time) = ("", "", "", "");
        for tag in Tags::of(record) {
            let (name, value) = match tag {
                Tag::Field(name, value) => (name, value),
                Tag::EndOfRecord => break,
                Tag::EndOfHeader => continue,
            };
            match name.to_ascii_uppercase().as_str() {
                "CALL" => call = value,
                "STATION_CALLSIGN" => station = value,
                "BAND" => band = value,
                "MODE" => mode = value,
                "SUBMODE" => submode = value,
                "FREQ" => freq = value,
                "QSO_DATE" => date = value,
                "TIME_ON" => time = value,
                _ => {}
            }
        }
        let (call, station) = (call.to_ascii_uppercase(), station.to_ascii_uppercase());
        if !is_callsign(&call) {
            return Err(Flaw::Call);
        }
        if !is_callsign(&station) {
            return Err(Flaw::Station);
        }
        if !is_word(band, MAX_BAND) {
            return Err(Flaw::Band);
        }
        if !is_word(mode, MAX_MODE) || !(submode.is_empty() || is_word(submode, MAX_MODE)) {
            return Err(Flaw::Mode);
        }
        // Four digits are the start of a minute.
        let at = if time.len() == 4 {
            instant(date, &format!("{time}00"))
        } else {
            instant(date, time)
        };
        Ok(Contact {
            call,
            station,
            band: band.to_ascii_uppercase(),
            mode: mode.to_ascii_uppercase(),
            submode: submode.to_ascii_uppercase(),
            // A frequency that is none is left out: the band says enough.
            freq: if is_frequency(freq) {
                freq.to_string()
            } else {
                String::new()
            },
            at: at.ok_or(Flaw::When)?,
        })
    }

    /// The record TQSL is given: these fields and nothing else, on one line.
    pub(crate) fn record(&self) -> String {
        let mut line = String::new();
        let mut field = |name: &str, value: &str| {
            if !value.is_empty() {
                // Writing into a `String` does not fail.
                let _ = write!(line, "<{name}:{}>{value}", value.len());
            }
        };
        field("CALL", &self.call);
        field("QSO_DATE", &self.at.adif_date());
        field("TIME_ON", &self.at.adif_time());
        field("BAND", &self.band);
        field("MODE", &self.mode);
        field("SUBMODE", &self.submode);
        field("FREQ", &self.freq);
        field("STATION_CALLSIGN", &self.station);
        line.push_str("<EOR>");
        line
    }

    /// What the operator knows the mode as: `FT4`, where ADIF says `MFSK` with a submode.
    pub(crate) fn mode_name(&self) -> &str {
        if self.submode.is_empty() {
            &self.mode
        } else {
            &self.submode
        }
    }

    pub(crate) fn identity(&self) -> Identity<'_> {
        (&self.call, &self.band, &self.mode, &self.submode, self.at)
    }
}

/// What is wrong with a record the page sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Flaw {
    Call,
    Station,
    Band,
    Mode,
    When,
    /// The record is another station callsign's than the request names.
    OtherStation,
}

/// A time in the data the interfaces get, as the engine's events have theirs: seconds since 1970.
pub(crate) mod unix {
    use serde::{Deserialize, Deserializer, Serializer};

    use crate::adif::UtcTime;

    pub(crate) fn serialize<S: Serializer>(at: &UtcTime, to: S) -> Result<S::Ok, S::Error> {
        to.serialize_i64(at.to_unix())
    }

    pub(crate) fn deserialize<'de, D: Deserializer<'de>>(from: D) -> Result<UtcTime, D::Error> {
        Ok(UtcTime::from_unix(i64::deserialize(from)?))
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::cell::RefCell;

    use proptest::prelude::*;
    use serde::de::{IntoDeserializer, value};
    use serde_json::{Value, json};

    use super::tags::tests::adif_like;
    use super::*;

    pub(crate) const CW: &str = "<CALL:6>DL1ABC<QSO_DATE:8>20261220<TIME_ON:6>101500<BAND:3>20m\
        <MODE:2>CW<FREQ:6>14.025<STATION_CALLSIGN:6>UR3PKI<EOR>";

    /// A contact of UR3PKI, as the site writes one.
    pub(crate) fn contact(
        call: &str,
        date: &str,
        time: &str,
        band: &str,
        mode: &str,
        submode: &str,
    ) -> Contact {
        let submode = if submode.is_empty() {
            String::new()
        } else {
            format!("<SUBMODE:{}>{submode}", submode.len())
        };
        Contact::read(&format!(
            "<CALL:{}>{call}<QSO_DATE:8>{date}<TIME_ON:6>{time}<BAND:{}>{band}<MODE:{}>{mode}\
             {submode}<STATION_CALLSIGN:6>UR3PKI<EOR>",
            call.len(),
            band.len(),
            mode.len()
        ))
        .unwrap()
    }

    pub(crate) fn frame(value: Value) -> Sync {
        serde_json::from_value(value).unwrap()
    }

    fn read(value: Value) -> Result<Request, Unreadable> {
        Request::read(frame(value))
    }

    /// The callsign of a frame can be had before the request is read: it is the one the run
    /// will name, and there is none where the run would refuse the frame for it.
    #[test]
    fn the_callsign_of_a_frame_is_the_one_its_run_names() {
        let station = |value: Value| frame(value).station();
        let named = json!({ "id": "x", "station": " ur3pki/p " });
        assert_eq!(station(named.clone()).as_deref(), Some("UR3PKI/P"));
        assert_eq!(station(named.clone()), read(named).ok().map(|r| r.station));
        // Whom to answer is another question.
        assert_eq!(
            station(json!({ "station": "UR3PKI" })).as_deref(),
            Some("UR3PKI")
        );
        for none in [
            json!({ "id": "x" }),
            json!({ "id": "x", "station": "" }),
            json!({ "id": "x", "station": ["UR3PKI"] }),
            json!({ "id": "x", "station": "not a call!" }),
            json!({ "id": "x", "station": "UR3PKI".repeat(4) }),
            json!(["UR3PKI"]),
        ] {
            assert_eq!(station(none.clone()), None, "{none}");
            assert!(none.get("id").is_none() || read(none).is_err());
        }
    }

    #[test]
    fn a_frame_from_the_page_is_read_or_refused() {
        let request = read(json!({
            "type": "lotw_sync", "id": " abc ", "station": "ur3pki",
            "header": "ADIF Export\n<ADIF_VER:5>3.1.6<PROGRAMID:10>UaHamAward<EOH>",
            "upload": [{ "id": "q1", "adif": CW, "more": 1 }],
            "check": null,
        }))
        .unwrap();
        assert_eq!(
            (request.id.as_str(), request.station.as_str()),
            ("abc", "UR3PKI")
        );
        assert_eq!(
            request.adif_version, "3.1.6",
            "the header's own, not the one this program would assume"
        );
        assert_eq!(
            request.upload,
            [Item {
                id: "q1".into(),
                adif: CW.into()
            }]
        );
        assert_eq!(request.check, []);

        assert_eq!(read(json!({ "station": "UR3PKI" })), Err(Unreadable::NoId));
        assert_eq!(
            read(json!({ "id": 7, "station": "UR3PKI" })),
            Err(Unreadable::NoId)
        );
        assert_eq!(
            read(json!({ "id": "x".repeat(65), "station": "UR3PKI" })),
            Err(Unreadable::NoId)
        );
        assert!(read(json!({ "id": "x".repeat(64), "station": "UR3PKI" })).is_ok());
        assert_eq!(read(json!({ "id": "x" })), Err(Unreadable::NoStation));
        assert_eq!(
            read(json!({ "id": "x", "station": ["UR3PKI"] })),
            Err(Unreadable::NoStation)
        );
        assert_eq!(
            read(json!({ "id": "x", "station": "not a call!" })),
            Err(Unreadable::StationNotCallsign)
        );
        for odd in [
            json!("everything"),
            json!({ "id": "q1", "adif": CW }),
            json!(7),
            json!(-7),
            json!(0.5),
            json!(true),
            json!([{ "id": "q1" }]),
            json!([{ "id": "", "adif": CW }]),
            json!([{ "id": "q1", "adif": CW }, "q2"]),
            json!([{ "id": "q1", "adif": 5 }]),
            json!([{ "id": ["q1"], "adif": CW }]),
            json!([{ "id": "q1", "adif": null }]),
            json!([[{ "id": "q1", "adif": CW }]]),
            json!([null]),
            json!([7]),
        ] {
            for key in ["upload", "check"] {
                assert_eq!(
                    read(json!({ "id": "x", "station": "UR3PKI", key: odd })),
                    Err(Unreadable::ListsMalformed),
                    "{key}: {odd}"
                );
            }
        }
        // A key of an entry written twice: which of the two was meant is not guessed.
        for twice in [
            r#"{"id":"q1","id":"q2","adif":""}"#,
            r#"{"id":"q1","adif":"","adif":""}"#,
        ] {
            let text = format!(r#"{{"id":"x","station":"UR3PKI","upload":[{twice}]}}"#);
            let frame: Sync = serde_json::from_str(&text).unwrap();
            assert_eq!(
                Request::read(frame),
                Err(Unreadable::ListsMalformed),
                "{twice}"
            );
        }
        // A header that is not ADIF, or a version that is not one, leaves the version this
        // program knows.
        for header in [
            json!("<ADIF_VER:9>../../etc"),
            json!("<ADIF_VER:9>../../etc<EOH>"),
            json!("<ADIF_VER:5>3.1.6"),
            json!("<EOH><ADIF_VER:5>3.1.6"),
            json!("<ADIF_VER:0><EOH>"),
            json!("<ADIF_VER:13>3.1.6.1.1.1.1<EOH>"),
            json!(316),
            json!(null),
        ] {
            let odd = read(json!({ "id": "x", "station": "UR3PKI", "header": header }));
            assert_eq!(odd.unwrap().adif_version, "3.1.7");
        }
        let long = read(json!({
            "id": "x", "station": "UR3PKI", "header": "<adif_ver:12>3.1.6.1.1.1.<eoh>",
        }));
        assert_eq!(long.unwrap().adif_version, "3.1.6.1.1.1.");
    }

    #[test]
    fn a_request_holds_no_more_contacts_than_it_may() {
        let entries = |count: usize| vec![r#"{"id":"q","adif":""}"#; count].join(",");
        let text = |upload: usize, check: usize| {
            format!(
                r#"{{"id":"x","station":"UR3PKI","upload":[{}],"check":[{}],"after":1}}"#,
                entries(upload),
                entries(check)
            )
        };
        let held = |upload, check| {
            let frame: Sync = serde_json::from_str(&text(upload, check)).unwrap();
            assert!(frame.upload.items.len() <= MAX_RECORDS);
            assert!(frame.check.items.len() <= MAX_RECORDS);
            Request::read(frame).map(|request| request.upload.len() + request.check.len())
        };
        assert_eq!(held(MAX_RECORDS, 0), Ok(MAX_RECORDS));
        assert_eq!(held(1, MAX_RECORDS - 1), Ok(MAX_RECORDS));
        assert_eq!(held(MAX_RECORDS + 1, 0), Err(Unreadable::TooMany));
        assert_eq!(held(0, MAX_RECORDS + 3), Err(Unreadable::TooMany));
        assert_eq!(held(1, MAX_RECORDS), Err(Unreadable::TooMany));
    }

    #[test]
    fn the_start_of_a_frame_says_what_it_is_and_whom_to_answer() {
        let head: Head = serde_json::from_value(json!({
            "type": "lotw_sync", "id": " r1 ", "station": 5, "upload": "not looked at",
        }))
        .unwrap();
        assert_eq!((head.kind(), head.id()), (Some(SYNC), Some("r1")));
        let odd: Head = serde_json::from_value(json!({ "type": 1, "id": { "a": 1 } })).unwrap();
        assert_eq!((odd.kind(), odd.id()), (None, None));
        let empty: Head = serde_json::from_value(json!({ "id": "  " })).unwrap();
        assert_eq!((empty.kind(), empty.id()), (None, None));
        assert_eq!(frame(json!({ "id": " r1 " })).id(), Some("r1"));
        assert_eq!(frame(json!({ "id": null })).id(), None);
    }

    #[test]
    fn a_frame_is_an_object_whose_keys_are_written_once() {
        let head = |text: &str| {
            let head: Head = serde_json::from_str(text).unwrap();
            (
                head.kind().map(str::to_string),
                head.id().map(str::to_string),
            )
        };
        let request = |text: &str| Request::read(serde_json::from_str::<Sync>(text).unwrap());
        let (sync, r1) = (Some(SYNC.to_string()), Some("r1".to_string()));
        assert_eq!(
            head(r#"{"type":"lotw_sync","id":"r1"}"#),
            (sync.clone(), r1.clone())
        );
        // A list of the same values is no frame, and neither is a value alone.
        for text in [
            r#"["lotw_sync","r1"]"#,
            r#"[{"type":"lotw_sync","id":"r1"}]"#,
            r#"["r1","UR3PKI",null,[{"id":"q1","adif":""}],[]]"#,
            r#""lotw_sync""#,
            "7",
            "null",
            "[]",
        ] {
            assert_eq!(head(text), (None, None), "{text}");
            assert_eq!(request(text), Err(Unreadable::NoId), "{text}");
        }
        // A key written twice holds nothing, to both readers alike.
        assert_eq!(
            head(r#"{"type":"lotw_sync","id":"r1","id":"r2"}"#),
            (sync, None)
        );
        assert_eq!(
            head(r#"{"type":"lotw_sync","type":"lotw_sync","id":"r1"}"#),
            (None, r1)
        );
        assert_eq!(
            request(r#"{"id":"r1","id":"r2","station":"UR3PKI"}"#),
            Err(Unreadable::NoId)
        );
        assert_eq!(
            request(r#"{"id":"r1","station":"UR3PKI","station":"UR3PKI"}"#),
            Err(Unreadable::NoStation)
        );
        for key in ["upload", "check"] {
            let text = format!(r#"{{"id":"r1","station":"UR3PKI","{key}":[],"{key}":[]}}"#);
            assert_eq!(request(&text), Err(Unreadable::ListsMalformed), "{key}");
        }
        let header = r#""header":"<ADIF_VER:5>3.1.6<EOH>""#;
        let once = request(&format!(r#"{{"id":"r1","station":"UR3PKI",{header}}}"#));
        assert_eq!(once.unwrap().adif_version, "3.1.6");
        let twice = request(&format!(
            r#"{{"id":"r1","station":"UR3PKI",{header},{header}}}"#
        ));
        assert_eq!(twice.unwrap().adif_version, "3.1.7");
        // A key this program does not read may stand there any number of times.
        let other = request(r#"{"id":"r1","station":"UR3PKI","x":1,"x":[2],"type":1,"type":2}"#);
        assert_eq!(other.map(|request| request.id), Ok("r1".to_string()));
    }

    #[test]
    fn a_frame_broken_where_the_request_is_read_still_says_whom_to_answer() {
        // A number no float holds, and half a character: no JSON to the reader where a key this
        // program knows is read, and read past under any other.
        for odd in ["1e999", r#""\ud800""#] {
            for key in ["station", "header", "upload", "check"] {
                let text = format!(r#"{{"type":"lotw_sync","id":"r1","{key}":{odd}}}"#);
                let head: Head = serde_json::from_str(&text).unwrap();
                assert_eq!((head.kind(), head.id()), (Some(SYNC), Some("r1")), "{text}");
                assert!(serde_json::from_str::<Sync>(&text).is_err(), "{text}");
            }
            for inside in [
                format!("[{odd}]"),
                format!(r#"[{{"id":{odd},"adif":""}}]"#),
                format!(r#"[{{"id":"q1","adif":{odd}}}]"#),
            ] {
                let text = format!(r#"{{"type":"lotw_sync","id":"r1","upload":{inside}}}"#);
                let head: Head = serde_json::from_str(&text).unwrap();
                assert_eq!(head.id(), Some("r1"), "{text}");
                assert!(serde_json::from_str::<Sync>(&text).is_err(), "{text}");
            }
            let text = format!(r#"{{"id":"r1","other":{odd},"station":"UR3PKI"}}"#);
            let read = Request::read(serde_json::from_str(&text).unwrap());
            assert_eq!(
                read.map(|request| request.id),
                Ok("r1".to_string()),
                "{text}"
            );
            // Broken where the id is read, the frame has nobody to answer.
            let text = format!(r#"{{"type":"lotw_sync","id":{odd}}}"#);
            assert!(serde_json::from_str::<Head>(&text).is_err(), "{text}");
        }
    }

    #[test]
    fn a_text_longer_than_the_site_writes_is_not_kept() {
        let (fits, long) = ("x".repeat(MAX_TEXT), "x".repeat(MAX_TEXT + 1));
        let head: Head = serde_json::from_value(json!({ "type": fits, "id": long })).unwrap();
        assert_eq!(head.kind.as_ref().map(String::len), Some(MAX_TEXT));
        assert_eq!(head.id, None);
        let frame = frame(json!({ "id": long, "station": long, "header": long }));
        assert_eq!((frame.id, frame.station, frame.header), (None, None, None));
        // A record that long is no record.
        let record = |adif: &str| {
            read(json!({
                "id": "x", "station": "UR3PKI", "upload": [{ "id": "q1", "adif": adif }],
            }))
            .map(|request| request.upload.len())
        };
        assert_eq!(record(&fits), Ok(1));
        assert_eq!(record(&long), Err(Unreadable::ListsMalformed));
    }

    /// A list of numbers that keeps what each of them was read into.
    struct Numbers<'a> {
        left: usize,
        read_into: &'a RefCell<Vec<&'static str>>,
    }

    impl<'de> SeqAccess<'de> for Numbers<'_> {
        type Error = value::Error;

        fn next_element_seed<T: DeserializeSeed<'de>>(
            &mut self,
            seed: T,
        ) -> Result<Option<T::Value>, Self::Error> {
            if self.left == 0 {
                return Ok(None);
            }
            self.left -= 1;
            self.read_into
                .borrow_mut()
                .push(std::any::type_name::<T::Value>());
            seed.deserialize(7_u8.into_deserializer()).map(Some)
        }
    }

    /// A frame of one key, whose value is a list of three numbers.
    struct ListUnder<'a> {
        key: Option<&'static str>,
        read_into: &'a RefCell<Vec<&'static str>>,
    }

    impl<'de> MapAccess<'de> for ListUnder<'_> {
        type Error = value::Error;

        fn next_key_seed<K: DeserializeSeed<'de>>(
            &mut self,
            seed: K,
        ) -> Result<Option<K::Value>, Self::Error> {
            let Some(key) = self.key.take() else {
                return Ok(None);
            };
            seed.deserialize(key.into_deserializer()).map(Some)
        }

        fn next_value_seed<V: DeserializeSeed<'de>>(
            &mut self,
            seed: V,
        ) -> Result<V::Value, Self::Error> {
            seed.deserialize(value::SeqAccessDeserializer::new(Numbers {
                left: 3,
                read_into: self.read_into,
            }))
        }
    }

    /// A value where another kind is expected is read past, not kept: a page cannot have this
    /// program hold a list as long as a frame may be by putting it where an id belongs.
    #[test]
    fn a_value_in_the_wrong_place_is_read_past_and_not_kept() {
        fn under<'a>(
            key: &'static str,
            read_into: &'a RefCell<Vec<&'static str>>,
        ) -> value::MapAccessDeserializer<ListUnder<'a>> {
            value::MapAccessDeserializer::new(ListUnder {
                key: Some(key),
                read_into,
            })
        }
        let nothing = [std::any::type_name::<IgnoredAny>(); 3];
        for key in ["type", "id"] {
            let read_into = RefCell::new(Vec::new());
            let head = Head::deserialize(under(key, &read_into)).unwrap();
            assert_eq!((head.kind(), head.id()), (None, None));
            assert_eq!(*read_into.borrow(), nothing, "{key}");
        }
        for key in ["id", "station", "header"] {
            let read_into = RefCell::new(Vec::new());
            let frame = Sync::deserialize(under(key, &read_into)).unwrap();
            assert_eq!(
                Request::read(frame).map(|request| request.id),
                Err(Unreadable::NoId)
            );
            assert_eq!(*read_into.borrow(), nothing, "{key}");
        }
        // An entry of a list that is itself a list, and an entry's own id that is one.
        let read_into = RefCell::new(Vec::new());
        let entry = Entry::deserialize(value::SeqAccessDeserializer::new(Numbers {
            left: 3,
            read_into: &read_into,
        }));
        assert!(entry.unwrap().0.is_none());
        assert_eq!(*read_into.borrow(), nothing);
        let read_into = RefCell::new(Vec::new());
        let entry = Entry::deserialize(under("id", &read_into)).unwrap();
        assert!(entry.0.is_none());
        assert_eq!(*read_into.borrow(), nothing);
    }

    #[test]
    fn a_callsign_of_the_tab_is_found_however_it_was_typed() {
        let stations = [
            Station {
                callsign: " ur3pki ".into(),
                location: "Base".into(),
                quiet: false,
            },
            Station {
                callsign: "UR3PKI".into(),
                location: "Second".into(),
                quiet: true,
            },
        ];
        assert_eq!(
            Station::of(&stations, "UR3PKI").map(|s| s.location.as_str()),
            Some("Base")
        );
        assert_eq!(Station::of(&stations, "UR3PKI/P"), None);
        assert_eq!(Station::of(&stations, ""), None);
        let saved: Station = serde_json::from_value(json!({ "callsign": "UR3PKI" })).unwrap();
        assert_eq!((saved.location.as_str(), saved.quiet), ("", false));
    }

    #[test]
    fn a_login_without_its_password_is_not_no_login() {
        assert_eq!(Login::of("ur3pki", true), Login::Ready);
        assert_eq!(Login::of("ur3pki", false), Login::NoPassword);
        // A password with no login to go with it is no login.
        assert_eq!(Login::of("", false), Login::NotSaved);
        assert_eq!(Login::of("  ", true), Login::NotSaved);
    }

    #[test]
    fn a_record_is_taken_apart_and_written_again() {
        let ft4 = Contact::read(
            "<call:6>dl1abc <qso_date:8>20261220 <time_on:4>1015 <band:3>20m <mode:4>MFSK \
             <submode:3>FT4 <freq:6>14.080 <station_callsign:6>ur3pki <my_gridsquare:6>JO00aa \
             <comment:22><CALL:4>EVIL<EOR> hello <EOH><EOR><call:5>G7SIR",
        )
        .unwrap();
        assert_eq!(
            ft4.at.adif_time(),
            "101500",
            "four digits are a minute's start"
        );
        assert_eq!(ft4.mode_name(), "FT4");
        assert_eq!(
            ft4.record(),
            "<CALL:6>DL1ABC<QSO_DATE:8>20261220<TIME_ON:6>101500<BAND:3>20M<MODE:4>MFSK\
             <SUBMODE:3>FT4<FREQ:6>14.080<STATION_CALLSIGN:6>UR3PKI<EOR>",
            "nothing but the eight fields, and nothing of a comment that looks like fields"
        );
        let plain = contact("DL1ABC", "20261220", "101500", "20m", "CW", "");
        assert_eq!(plain.mode_name(), "CW");
        assert_eq!(
            plain.record(),
            "<CALL:6>DL1ABC<QSO_DATE:8>20261220<TIME_ON:6>101500<BAND:3>20M<MODE:2>CW\
             <STATION_CALLSIGN:6>UR3PKI<EOR>",
            "a field with nothing in it is not written"
        );
        // Of a field written twice the later counts.
        let twice = Contact::read(&CW.replace("<BAND:3>20m", "<BAND:3>40m<band:3>15m")).unwrap();
        assert_eq!(twice.band, "15M");
        // A band may have a point in it, and a submode a dash.
        let odd = CW
            .replace("<BAND:3>20m", "<BAND:5>1.25m")
            .replace("<MODE:2>CW", "<MODE:3>JT9<SUBMODE:5>JT9-1");
        let odd = Contact::read(&odd).unwrap();
        assert_eq!((odd.band.as_str(), odd.mode_name()), ("1.25M", "JT9-1"));
        // A frequency that is none is left out, and the record is a contact all the same.
        for odd in ["14.0.25", ".", "14,025", "12345678901234567"] {
            let record = CW.replace("<FREQ:6>14.025", &format!("<FREQ:{}>{odd}", odd.len()));
            assert_eq!(Contact::read(&record).unwrap().freq, "", "{odd}");
        }
        for fine in ["14", "14.", ".5", "1234567890123456"] {
            let record = CW.replace("<FREQ:6>14.025", &format!("<FREQ:{}>{fine}", fine.len()));
            assert_eq!(Contact::read(&record).unwrap().freq, fine);
        }
    }

    #[test]
    fn a_record_that_is_not_a_contact_says_why() {
        let flaw = |record: &str| Contact::read(record).unwrap_err();
        assert_eq!(flaw("<band:3>20m<EOR>"), Flaw::Call);
        assert_eq!(flaw(""), Flaw::Call);
        assert_eq!(
            flaw("<call:6>DL1ABC<band:3>20m<mode:2>CW<qso_date:8>20261220<time_on:4>1015<EOR>"),
            Flaw::Station
        );
        // What stands after the record's end is another record's.
        assert_eq!(
            flaw("<call:6>DL1ABC<EOR><station_callsign:6>UR3PKI"),
            Flaw::Station
        );
        let with = |extra: &str| format!("<call:6>DL1ABC<station_callsign:6>UR3PKI{extra}<EOR>");
        let when = |date: &str, time: &str| {
            with(&format!(
                "<band:3>20m<mode:2>CW<qso_date:{}>{date}<time_on:{}>{time}",
                date.len(),
                time.len()
            ))
        };
        assert_eq!(
            flaw(&with("<mode:2>CW<qso_date:8>20261220<time_on:4>1015")),
            Flaw::Band
        );
        // No longer than TQSL's reader holds: a band of six, a mode and a submode of sixteen.
        let sized = |band: usize, mode: usize, submode: usize| {
            Contact::read(&with(&format!(
                "<band:{band}>{}<mode:{mode}>{}<submode:{submode}>{}<qso_date:8>20261220\
                 <time_on:4>1015",
                "1".repeat(band),
                "A".repeat(mode),
                "B".repeat(submode)
            )))
            .map(|contact| {
                (
                    contact.band.len(),
                    contact.mode.len(),
                    contact.submode.len(),
                )
            })
        };
        assert_eq!(sized(6, 16, 16), Ok((6, 16, 16)));
        assert_eq!(sized(7, 16, 16), Err(Flaw::Band));
        assert_eq!(sized(6, 17, 16), Err(Flaw::Mode));
        assert_eq!(sized(6, 16, 17), Err(Flaw::Mode));
        assert_eq!(
            flaw(&with(
                "<band:5>20m<x<mode:2>CW<qso_date:8>20261220<time_on:4>1015"
            )),
            Flaw::Band
        );
        assert_eq!(
            flaw(&with("<band:3>20m<qso_date:8>20261220<time_on:4>1015")),
            Flaw::Mode
        );
        assert_eq!(
            flaw(&with(
                "<band:3>20m<mode:2>CW<submode:3>A B<qso_date:8>20261220<time_on:4>1015"
            )),
            Flaw::Mode
        );
        for (date, time) in [
            ("20261320", "1015"),
            ("20260229", "1015"),
            ("20261220", "2460"),
            ("20261220", "10150"),
            ("20261220", "101560"),
            ("20261220", ""),
            ("2026122", "101500"),
            ("18991231", "235959"),
            ("2026122O", "101500"),
        ] {
            assert_eq!(flaw(&when(date, time)), Flaw::When, "{date} {time}");
        }
        assert!(Contact::read(&when("19000101", "000000")).is_ok());
        assert!(Contact::read(&when("20240229", "235959")).is_ok());
        // A callsign is capitals, digits and strokes, with a letter and a digit among them.
        for (call, fine) in [
            ("DL/UT0ABC/QRP", true),
            ("A1", false),
            ("A1B", true),
            ("ABC", false),
            ("123", false),
            ("12345678901234567890A", false),
            ("1234567890123456789A", true),
            ("UR3PKI!", false),
        ] {
            assert_eq!(is_callsign(call), fine, "{call}");
        }
    }

    #[test]
    fn moments_are_read_from_adif_dates_and_times() {
        let unix = |date, time| instant(date, time).map(UtcTime::to_unix);
        assert_eq!(unix("19700101", "000000"), Some(0));
        assert_eq!(unix("20000229", "120000"), Some(951_825_600));
        assert_eq!(unix("20261220", "101500"), Some(1_797_761_700));
        assert_eq!(unix("21000229", "000000"), None, "2100 is no leap year");
        // Eight digits and six, no more and no fewer.
        assert_eq!(unix("202612200", "101500"), None);
        assert_eq!(unix("20261220", "1015000"), None);
        assert_eq!(unix("2026122", "101500"), None);
        assert_eq!(unix("20261220", "10150"), None);
        // A sign is no digit, though a number may be written with one.
        assert_eq!(unix("2026+120", "101500"), None);
        assert_eq!(unix("20261220", "+11500"), None);
        assert_eq!(
            instant("20261220", "101507").map(iso).as_deref(),
            Some("2026-12-20T10:15:07Z")
        );
        assert_eq!(iso(UtcTime::from_unix(0)), "1970-01-01T00:00:00Z");
    }

    #[test]
    fn a_time_travels_to_the_interfaces_as_seconds() {
        #[derive(Debug, PartialEq, Serialize, Deserialize)]
        struct At(#[serde(with = "unix")] UtcTime);
        let at = At(instant("20261220", "101500").unwrap());
        let sent = serde_json::to_value(&at).unwrap();
        assert_eq!(sent, json!(1_797_761_700));
        assert_eq!(serde_json::from_value::<At>(sent).unwrap(), at);
    }

    /// Any JSON a page may send as a value.
    fn json_like() -> impl Strategy<Value = Value> {
        let leaf = prop_oneof![
            Just(Value::Null),
            any::<bool>().prop_map(Value::from),
            any::<i64>().prop_map(Value::from),
            any::<f64>().prop_map(Value::from),
            "\\PC{0,12}".prop_map(Value::from),
            adif_like().prop_map(Value::from),
            Just(Value::from("UR3PKI")),
        ];
        leaf.prop_recursive(3, 24, 6, |inner| {
            prop_oneof![
                prop::collection::vec(inner.clone(), 0..6).prop_map(Value::from),
                prop::collection::vec(
                    (
                        prop_oneof![
                            Just("id".to_string()),
                            Just("adif".to_string()),
                            Just("station".to_string()),
                            Just("header".to_string()),
                            Just("upload".to_string()),
                            Just("check".to_string()),
                            "[a-z]{1,6}",
                        ],
                        inner
                    ),
                    0..6
                )
                .prop_map(|entries| Value::Object(entries.into_iter().collect())),
            ]
        })
    }

    proptest! {
        /// Whatever a page sends as a frame, it is read or refused, and what is read holds what
        /// a request may hold.
        #[test]
        fn any_frame_is_read_or_refused(value in json_like()) {
            // Any value reads, as a value and as its text: what is no object is a frame with
            // nothing in it. The two readers of a frame take the same id.
            let text = value.to_string();
            let head: Head = serde_json::from_str(&text).unwrap();
            prop_assert!(head.id().is_none_or(|id| id.len() <= MAX_ID));
            let frame: Sync = serde_json::from_str(&text).unwrap();
            prop_assert_eq!(head.id(), frame.id());
            prop_assert!(value.is_object() || frame.id().is_none());
            let frame: Sync = serde_json::from_value(value).unwrap();
            prop_assert_eq!(head.id(), frame.id());
            let id = frame.id().map(str::to_string);
            match Request::read(frame) {
                Err(Unreadable::NoId) => prop_assert_eq!(id, None),
                Err(_) => prop_assert!(id.is_some()),
                Ok(request) => {
                    prop_assert_eq!(Some(&request.id), id.as_ref());
                    prop_assert!(is_callsign(&request.station));
                    prop_assert!(request.adif_version.len() <= 12);
                    for item in request.upload.iter().chain(&request.check) {
                        prop_assert!(!item.id.is_empty() && item.id.len() <= MAX_ID);
                        let _ = Contact::read(&item.adif);
                    }
                }
            }
        }

        /// Whatever a page sends as a record, it is a contact or has a flaw; and the record
        /// written from a contact is one line that reads back as the same contact.
        #[test]
        fn any_record_is_a_contact_or_has_a_flaw(record in adif_like()) {
            if let Ok(contact) = Contact::read(&record) {
                let written = contact.record();
                prop_assert!(written.is_ascii() && !written.contains(['\n', '\r']));
                prop_assert_eq!(written.matches('<').count(), written.matches('>').count());
                prop_assert_eq!(Contact::read(&written), Ok(contact));
            }
        }

        /// The same for a record of well-formed fields, most of which are contacts.
        #[test]
        fn a_contact_is_written_as_it_was_read(
            call in "[A-Z0-9/]{3,8}",
            band in "[0-9]{1,4}(m|cm|M)",
            mode in "[A-Z0-9]{2,6}",
            submode in "[A-Z0-9]{0,4}",
            freq in "[0-9]{0,3}(\\.[0-9]{0,4})?",
            at in 0i64..4_000_000_000,
        ) {
            let at = UtcTime::from_unix(at);
            let record = format!(
                "<CALL:{}>{call}<BAND:{}>{band}<MODE:{}>{mode}<SUBMODE:{}>{submode}<FREQ:{}>{freq}\
                 <QSO_DATE:8>{}<TIME_ON:6>{}<STATION_CALLSIGN:6>UR3PKI<EOR>",
                call.len(), band.len(), mode.len(), submode.len(), freq.len(),
                at.adif_date(), at.adif_time()
            );
            match Contact::read(&record) {
                Err(flaw) => prop_assert_eq!(flaw, Flaw::Call),
                Ok(contact) => {
                    prop_assert_eq!(contact.at, at);
                    prop_assert_eq!(contact.identity().4, at);
                    prop_assert_eq!(Contact::read(&contact.record()), Ok(contact));
                }
            }
        }
    }
}
