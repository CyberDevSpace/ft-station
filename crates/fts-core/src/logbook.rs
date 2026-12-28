// SPDX-License-Identifier: GPL-3.0-only
//! The log as the operator looks through it: its QSOs found by a callsign, a country or a
//! square, by time, band and mode, put in order, and counted.
//!
//! It shows what is in the log and keeps nothing out of it: the QSOs with the stations of an
//! excluded country too, which are made already. The operator may put a QSO right or take it out:
//! that is a change of the log file alone, one record of it.

// The narrowing casts, allowed in the DSP, are watched where numbers come from outside.
#![warn(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_possible_wrap
)]

use std::cmp::Ordering;
use std::collections::HashSet;

use serde::{Deserialize, Serialize};

use crate::Mode;
use crate::adif::{Record, UtcTime, band_of, band_order, whole_hz};
use crate::cty::Cty;
use crate::flags;
use crate::grid::{self, Grid};
use crate::lotw::instant;
use crate::marks::country_name;
use crate::message::is_callsign;

/// The QSOs an answer has unless more are asked for.
pub const ROWS: usize = 500;
const DAY_S: i64 = 86_400;

/// A QSO of the log, as a line of the list.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    /// What a change names it by: no other QSO has it, before or after the log is read again.
    pub id: u64,
    /// When it started, seconds since 1970 UTC; `None` where the record has no such moment.
    pub time_s: Option<i64>,
    pub call: String,
    /// The country, its name shortened as after a decode, and its flag ([`crate::flags`]).
    pub country: Option<String>,
    pub flag: Option<String>,
    /// `20m`, `FT8`; empty where the record does not say.
    pub band: String,
    pub mode: String,
    /// MHz, as logged.
    pub freq: String,
    pub rst_sent: String,
    pub rst_rcvd: String,
    /// The other station's locator, as logged.
    pub grid: String,
    /// Kilometres between the two locators of the record.
    pub km: Option<u32>,
    pub comment: String,
    /// It waits for a page of the site to connect. The engine says so, the log does not know.
    pub waiting: bool,
}

/// How far back to look.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Span {
    #[default]
    All,
    /// The UTC day now going.
    Today,
    /// The last 7, 30 and 365 days.
    Week,
    Month,
    Year,
}

impl Span {
    /// The first moment in it, seconds since 1970 UTC.
    fn since(self, now_s: i64) -> Option<i64> {
        match self {
            Span::All => None,
            Span::Today => Some(now_s - now_s.rem_euclid(DAY_S)),
            Span::Week => Some(now_s - 7 * DAY_S),
            Span::Month => Some(now_s - 30 * DAY_S),
            Span::Year => Some(now_s - 365 * DAY_S),
        }
    }
}

/// What the list is in the order of.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Column {
    #[default]
    Time,
    Call,
    Country,
    Band,
    Mode,
    Sent,
    Received,
    Grid,
    Distance,
}

/// What to show of the log.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Query {
    /// Whose question it is: every interface hears every answer and takes its own.
    pub asker: String,
    /// Part of a callsign or of a country's name, or the start of a locator, in either case.
    pub find: String,
    pub span: Span,
    /// `None` for every band, and every mode.
    pub band: Option<String>,
    pub mode: Option<String>,
    pub sort: Column,
    pub ascending: bool,
    /// The most QSOs to answer with; what is counted is all that was found.
    pub rows: usize,
}

impl Default for Query {
    /// The whole log, the newest first.
    fn default() -> Self {
        Query {
            asker: String::new(),
            find: String::new(),
            span: Span::All,
            band: None,
            mode: None,
            sort: Column::Time,
            ascending: false,
            rows: ROWS,
        }
    }
}

/// The answer to a [`Query`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Found {
    pub query: Query,
    /// The first [`Query::rows`] of what was found.
    pub entries: Vec<Entry>,
    /// Of all that was found: the QSOs, and the different callsigns, countries and squares.
    pub qsos: usize,
    pub calls: usize,
    pub countries: usize,
    pub squares: usize,
    /// The bands and the modes the whole log has, to choose from: the longest wave first.
    pub bands: Vec<String>,
    pub modes: Vec<String>,
}

/// A QSO as the operator put it right. What is as it was stays in the record as it was written.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Edit {
    pub id: u64,
    pub call: String,
    pub time_s: Option<i64>,
    pub mode: String,
    /// MHz: the band is of it. Empty for a record with a band alone.
    pub freq: String,
    pub rst_sent: String,
    pub rst_rcvd: String,
    pub grid: String,
    pub comment: String,
}

/// What of an [`Edit`] is not to be written into a log.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Flaw {
    Call,
    Time,
    Mode,
    Frequency,
    Grid,
}

/// A QSO and what it is looked for and counted by.
#[derive(Clone, Debug)]
struct Row {
    entry: Entry,
    record: Record,
    /// The primary prefix of the entity.
    entity: Option<String>,
    /// The name of the entity in full, in capitals, and as it is shown.
    names: [String; 2],
}

/// The log, read.
#[derive(Clone, Debug, Default)]
pub struct Logbook {
    rows: Vec<Row>,
    /// The [`Entry::id`] of the next QSO.
    next: u64,
}

impl Logbook {
    /// An empty log, its QSOs to be numbered from `first`.
    pub fn new(first: u64) -> Self {
        Logbook {
            rows: Vec::new(),
            next: first,
        }
    }

    /// The log read again: the QSOs of its `records` in place of those here, the countries by
    /// `cty`.
    pub fn read(&mut self, records: &[Record], cty: &Cty) {
        self.rows.clear();
        for r in records {
            self.add(r, cty);
        }
    }

    /// The record of the QSO `id`.
    pub fn record(&self, id: u64) -> Option<&Record> {
        let row = self.rows.iter().find(|r| r.entry.id == id);
        row.map(|r| &r.record)
    }

    /// The record of the QSO `edit` names with what the operator changed in it, the rest as it
    /// was; `None` when there is no such QSO.
    pub fn edited(&self, edit: &Edit) -> Option<Result<Record, Flaw>> {
        let row = self.rows.iter().find(|r| r.entry.id == edit.id)?;
        Some(edited(row, edit))
    }

    /// Add a record. One without a callsign is passed over.
    pub fn add(&mut self, r: &Record, cty: &Cty) {
        let text = |name: &str| r.get(name).map(str::trim).unwrap_or_default().to_string();
        let call = text("call").to_ascii_uppercase();
        if call.is_empty() {
            return;
        }
        let place = cty.lookup(&call).map(|p| p.entity);
        let country = place.map(|e| country_name(&e.name));
        let grid = text("gridsquare");
        let km = locator(&text("my_gridsquare"))
            .zip(locator(&grid))
            .map(|(mine, theirs)| whole_km(grid::path(mine, theirs).km));
        // `HHMM` where the program that wrote the record has no seconds.
        let mut time = text("time_on");
        if time.len() == 4 {
            time.push_str("00");
        }
        let id = self.next;
        self.next += 1;
        self.rows.push(Row {
            record: r.clone(),
            entity: place.map(|e| e.primary_prefix.clone()),
            names: [
                place.map(|e| e.name.to_uppercase()).unwrap_or_default(),
                country.as_deref().unwrap_or_default().to_uppercase(),
            ],
            entry: Entry {
                id,
                time_s: instant(&text("qso_date"), &time).map(|t| t.to_unix()),
                call,
                flag: place
                    .and_then(|e| flags::flag(&e.primary_prefix))
                    .map(str::to_string),
                country,
                band: r.band().unwrap_or_default(),
                mode: r.mode().unwrap_or_default(),
                freq: text("freq"),
                rst_sent: text("rst_sent"),
                rst_rcvd: text("rst_rcvd"),
                grid,
                km,
                comment: text("comment"),
                waiting: false,
            },
        });
    }

    /// Whether it has the QSO `e`: one with the same station that started at the same moment.
    pub fn has(&self, e: &Entry) -> bool {
        self.rows
            .iter()
            .any(|r| r.entry.call == e.call && r.entry.time_s == e.time_s)
    }

    /// What `query` asks for, `now_s` seconds since 1970 UTC being now.
    pub fn find(&self, query: &Query, now_s: i64) -> Found {
        let find = query.find.trim().to_uppercase();
        let since = query.span.since(now_s);
        let is = |wanted: &Option<String>, has: &str| {
            wanted.as_ref().is_none_or(|w| w.eq_ignore_ascii_case(has))
        };
        let mut found: Vec<&Row> = self
            .rows
            .iter()
            // The newest first among those the order does not tell apart: the log grows at its end.
            .rev()
            .filter(|r| {
                let e = &r.entry;
                since.is_none_or(|s| e.time_s.is_some_and(|t| t >= s))
                    && is(&query.band, &e.band)
                    && is(&query.mode, &e.mode)
                    && (e.call.contains(&find)
                        || r.names.iter().any(|n| n.contains(&find))
                        || e.grid.to_uppercase().starts_with(&find))
            })
            .collect();
        found.sort_by(|a, b| {
            let (x, y) = (&a.entry, &b.entry);
            let up = query.ascending;
            let time = |up| order(x.time_s, y.time_s, up);
            let by = match query.sort {
                Column::Time => time(up),
                Column::Call => order(some(&x.call), some(&y.call), up),
                Column::Country => order(x.country.as_ref(), y.country.as_ref(), up),
                Column::Band => order(band_order(&x.band), band_order(&y.band), up),
                Column::Mode => order(some(&x.mode), some(&y.mode), up),
                Column::Sent => order(report(&x.rst_sent), report(&y.rst_sent), up),
                Column::Received => order(report(&x.rst_rcvd), report(&y.rst_rcvd), up),
                Column::Grid => order(some(&x.grid), some(&y.grid), up),
                Column::Distance => order(x.km, y.km, up),
            };
            by.then_with(|| time(false))
        });
        let count = |of: &dyn Fn(&Row) -> Option<String>| {
            let different: HashSet<String> = found.iter().filter_map(|r| of(r)).collect();
            different.len()
        };
        let mut bands: Vec<String> = Vec::new();
        let mut modes: Vec<String> = Vec::new();
        for r in &self.rows {
            for (list, has) in [(&mut bands, &r.entry.band), (&mut modes, &r.entry.mode)] {
                if !has.is_empty() && !list.contains(has) {
                    list.push(has.clone());
                }
            }
        }
        bands.sort_by(|a, b| order(band_order(a), band_order(b), true).then_with(|| a.cmp(b)));
        modes.sort();
        Found {
            query: query.clone(),
            qsos: found.len(),
            calls: count(&|r| Some(r.entry.call.clone())),
            countries: count(&|r| r.entity.clone()),
            squares: count(&|r| locator(&r.entry.grid).map(|g| g.square().to_string())),
            entries: found
                .iter()
                .take(query.rows)
                .map(|r| r.entry.clone())
                .collect(),
            bands,
            modes,
        }
    }
}

fn edited(row: &Row, edit: &Edit) -> Result<Record, Flaw> {
    let was = &row.entry;
    let mut r = row.record.clone();
    // One line, whatever was typed or sent.
    let clean = |text: &str| text.replace(char::is_control, " ").trim().to_string();
    let call = clean(&edit.call).to_ascii_uppercase();
    if call != was.call {
        if !is_callsign(&call) {
            return Err(Flaw::Call);
        }
        r.set("call", &call);
    }
    if edit.time_s != was.time_s {
        let at = edit.time_s.ok_or(Flaw::Time)?;
        let start = UtcTime::from_unix(at);
        // A moment that ADIF writes, and that reads back.
        if at < 0 || start.year > 9999 {
            return Err(Flaw::Time);
        }
        let field = |r: &Record, name: &str| r.get(name).unwrap_or_default().trim().to_string();
        let (date, mut time) = (field(&r, "qso_date_off"), field(&r, "time_off"));
        if time.len() == 4 {
            // Without seconds: the last moment it may be.
            time.push_str("59");
        }
        let ends_before = |start: UtcTime| {
            let of_start = start.adif_date();
            let date = if date.is_empty() { &of_start } else { &date };
            instant(date, &time).is_some_and(|end| end < start)
        };
        // An end without a date that was before its start is of the next day.
        let next_day = date.is_empty()
            && was
                .time_s
                .is_some_and(|s| ends_before(UtcTime::from_unix(s)));
        r.set("qso_date", &start.adif_date());
        r.set("time_on", &start.adif_time());
        // A QSO ends no earlier than it starts.
        if ends_before(start) && !next_day {
            r.set("qso_date_off", &start.adif_date());
            r.set("time_off", &start.adif_time());
        }
    }
    let mode = clean(&edit.mode).to_ascii_uppercase();
    if mode != was.mode {
        let known = [Mode::Ft8, Mode::Ft4]
            .into_iter()
            .find(|m| m.name() == mode);
        let (mode, submode) = known.ok_or(Flaw::Mode)?.adif();
        r.set("mode", mode);
        r.set("submode", submode.unwrap_or_default());
    }
    let freq = clean(&edit.freq);
    if freq != was.freq {
        let mhz: Option<f64> = freq.parse().ok();
        let hz = mhz.and_then(|mhz| whole_hz(mhz * 1e6));
        let hz = hz.ok_or(Flaw::Frequency)?;
        r.set("band", band_of(hz).ok_or(Flaw::Frequency)?);
        r.set("freq", &format!("{:.6}", hz as f64 / 1e6));
    }
    let grid = clean(&edit.grid);
    if grid != was.grid {
        if !grid.is_empty() && Grid::parse(&grid).is_none() {
            return Err(Flaw::Grid);
        }
        let grid = Grid::parse(&grid).map(|g| g.to_string());
        r.set("gridsquare", &grid.unwrap_or_default());
    }
    for (name, new, old) in [
        ("rst_sent", &edit.rst_sent, &was.rst_sent),
        ("rst_rcvd", &edit.rst_rcvd, &was.rst_rcvd),
        ("comment", &edit.comment, &was.comment),
    ] {
        let new = clean(new);
        if new != *old {
            r.set(name, &new);
        }
    }
    Ok(r)
}

/// `a` against `b`, upwards or downwards; what is not there comes last either way.
fn order<T: Ord>(a: Option<T>, b: Option<T>, up: bool) -> Ordering {
    match (a, b) {
        (Some(a), Some(b)) if up => a.cmp(&b),
        (Some(a), Some(b)) => b.cmp(&a),
        (a, b) => a.is_none().cmp(&b.is_none()),
    }
}

fn some(text: &str) -> Option<&str> {
    (!text.is_empty()).then_some(text)
}

fn report(text: &str) -> Option<i32> {
    text.parse().ok()
}

/// The locator of a record: its first four characters where it is longer than a message's.
fn locator(text: &str) -> Option<Grid> {
    Grid::parse(text).or_else(|| Grid::parse(text.get(..4)?))
}

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "a distance on the Earth: from 0 to some 20 000 km"
)]
fn whole_km(km: f64) -> u32 {
    km.round() as u32
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adif;
    use crate::cty::tests::EXCERPT;
    use proptest::prelude::*;

    /// Five QSOs in the order they were logged, the last written by a program with other habits.
    const LOG: &str = "\
<call:5>K1ABC <gridsquare:4>FN42 <mode:3>FT8 <rst_sent:3>-10 <rst_rcvd:3>+05 <qso_date:8>20261220 <time_on:6>101500 <band:3>20m <my_gridsquare:4>KN29 <comment:5>first <eor>
<call:6>DL1ABC <gridsquare:4>JO62 <mode:4>MFSK <submode:3>FT4 <rst_sent:3>+02 <rst_rcvd:3>-15 <qso_date:8>20261227 <time_on:6>235900 <band:3>40m <my_gridsquare:4>KN29 <eor>
<call:6>DL2XYZ <mode:3>FT8 <rst_sent:3>-03 <rst_rcvd:3>-03 <qso_date:8>20261228 <time_on:6>000100 <band:3>40m <my_gridsquare:4>KN29 <eor>
<call:5>K1ABC <gridsquare:4>FN42 <mode:3>FT8 <rst_sent:3>-20 <rst_rcvd:3>-21 <qso_date:8>20261228 <time_on:6>120000 <band:3>80m <my_gridsquare:4>KN29 <eor>
<call:6>dl1abc <gridsquare:8>JO62QM11 <mode:2>CW <qso_date:8>20261001 <time_on:4>0915 <freq:6>14.025 <eor>
<comment:7>no call <eor>
";

    fn read(text: &str, cty: &Cty) -> Logbook {
        let mut book = Logbook::new(7);
        book.read(&adif::parse(text), cty);
        book
    }

    fn book() -> Logbook {
        let cty = Cty::parse(EXCERPT).unwrap();
        read(LOG, &cty)
    }

    /// 2026-12-28 18:00 UTC.
    fn now() -> i64 {
        UtcTime::parse_text("28/12/2026 18:00:00")
            .unwrap()
            .to_unix()
    }

    /// The callsign and the band of each QSO found.
    fn found(query: &Query) -> Vec<String> {
        let found = book().find(query, now());
        found
            .entries
            .iter()
            .map(|e| format!("{} {}", e.call, e.band))
            .collect()
    }

    #[test]
    fn the_whole_log_comes_with_the_newest_first() {
        let all = book().find(&Query::default(), now());
        let calls: Vec<&str> = all.entries.iter().map(|e| e.call.as_str()).collect();
        assert_eq!(calls, ["K1ABC", "DL2XYZ", "DL1ABC", "K1ABC", "DL1ABC"]);
        assert_eq!(
            (all.qsos, all.calls, all.countries, all.squares),
            (5, 3, 2, 2)
        );
        assert_eq!(all.bands, ["80m", "40m", "20m"], "the longest wave first");
        assert_eq!(all.modes, ["CW", "FT4", "FT8"]);
        let first = &all.entries[3];
        assert_eq!(
            *first,
            Entry {
                id: 7,
                time_s: Some(
                    UtcTime::parse_text("20/12/2026 10:15:00")
                        .unwrap()
                        .to_unix()
                ),
                call: "K1ABC".into(),
                country: Some("U.S.A.".into()),
                flag: Some("us".into()),
                band: "20m".into(),
                mode: "FT8".into(),
                freq: String::new(),
                rst_sent: "-10".into(),
                rst_rcvd: "+05".into(),
                grid: "FN42".into(),
                km: first.km,
                comment: "first".into(),
                waiting: false,
            }
        );
        assert!((6500..8000).contains(&first.km.unwrap()), "{:?}", first.km);
        // The other program's record: no seconds, no band but a frequency, a longer locator and
        // none of ours.
        let other = &all.entries[4];
        assert_eq!((other.band.as_str(), other.km), ("20m", None));
        assert!(other.time_s.is_some());
    }

    #[test]
    fn a_qso_is_found_by_callsign_country_or_square() {
        let find = |text: &str| {
            found(&Query {
                find: text.into(),
                ..Query::default()
            })
        };
        assert_eq!(
            find(" 1ab "),
            ["K1ABC 80m", "DL1ABC 40m", "K1ABC 20m", "DL1ABC 20m"]
        );
        assert_eq!(find("germany"), ["DL2XYZ 40m", "DL1ABC 40m", "DL1ABC 20m"]);
        assert_eq!(find("u.s.a"), ["K1ABC 80m", "K1ABC 20m"], "as it is shown");
        assert_eq!(find("united st"), ["K1ABC 80m", "K1ABC 20m"], "in full");
        assert_eq!(find("jo62"), ["DL1ABC 40m", "DL1ABC 20m"]);
        assert_eq!(find("o62"), [""; 0], "a locator from its start");
    }

    #[test]
    fn a_qso_is_found_by_time_band_and_mode() {
        let span = |span| {
            found(&Query {
                span,
                ..Query::default()
            })
        };
        assert_eq!(
            span(Span::Today),
            ["K1ABC 80m", "DL2XYZ 40m"],
            "from 00:00 UTC"
        );
        assert_eq!(span(Span::Week), ["K1ABC 80m", "DL2XYZ 40m", "DL1ABC 40m"]);
        assert_eq!(span(Span::Month).len(), 4);
        assert_eq!(span(Span::Year).len(), 5);
        let query = Query {
            band: Some("40m".into()),
            mode: Some("FT8".into()),
            ..Query::default()
        };
        assert_eq!(found(&query), ["DL2XYZ 40m"]);
        let answer = book().find(&query, now());
        assert_eq!((answer.qsos, answer.squares), (1, 0));
        assert_eq!(answer.bands.len(), 3, "every band stays to be chosen");
    }

    #[test]
    fn the_list_is_put_in_order_by_any_column() {
        let sorted = |sort, ascending| {
            found(&Query {
                sort,
                ascending,
                ..Query::default()
            })
        };
        assert_eq!(sorted(Column::Time, true)[0], "DL1ABC 20m");
        assert_eq!(
            sorted(Column::Call, true),
            [
                "DL1ABC 40m",
                "DL1ABC 20m",
                "DL2XYZ 40m",
                "K1ABC 80m",
                "K1ABC 20m"
            ],
            "the newest first with one callsign"
        );
        assert_eq!(sorted(Column::Country, false)[0], "K1ABC 80m");
        assert_eq!(sorted(Column::Band, true)[0], "K1ABC 80m");
        assert_eq!(sorted(Column::Mode, true)[0], "DL1ABC 20m");
        // By the number, not by the letters; a QSO with no report is last both ways.
        for (up, first) in [(true, "K1ABC 80m"), (false, "DL1ABC 40m")] {
            let by = sorted(Column::Sent, up);
            assert_eq!((by[0].as_str(), by[4].as_str()), (first, "DL1ABC 20m"));
        }
        assert_eq!(sorted(Column::Received, false)[0], "K1ABC 20m");
        assert_eq!(sorted(Column::Grid, true)[0], "K1ABC 80m");
        assert_eq!(
            sorted(Column::Distance, false)[..2],
            ["K1ABC 80m", "K1ABC 20m"]
        );
        assert_eq!(sorted(Column::Distance, true)[0], "DL1ABC 40m");
    }

    #[test]
    fn what_is_counted_is_all_that_was_found() {
        let query = Query {
            rows: 2,
            ..Query::default()
        };
        let answer = book().find(&query, now());
        assert_eq!((answer.entries.len(), answer.qsos), (2, 5));
    }

    /// The QSO `id` of the log as the window offers it to be changed.
    fn edit(book: &Logbook, id: u64) -> Edit {
        let all = book.find(&Query::default(), now()).entries;
        let e = all.into_iter().find(|e| e.id == id).unwrap();
        Edit {
            id,
            call: e.call,
            time_s: e.time_s,
            mode: e.mode,
            freq: e.freq,
            rst_sent: e.rst_sent,
            rst_rcvd: e.rst_rcvd,
            grid: e.grid,
            comment: e.comment,
        }
    }

    #[test]
    fn what_the_operator_changed_is_changed_and_no_more() {
        let book = book();
        let records = adif::parse(LOG);
        for (id, record) in (7..12).zip(&records) {
            let same = book.edited(&edit(&book, id));
            assert_eq!(same, Some(Ok(record.clone())));
            assert_eq!(book.record(id), Some(record));
        }
        assert_eq!(
            book.edited(&Edit {
                id: 99,
                ..edit(&book, 7)
            }),
            None
        );

        let new = Edit {
            call: " w1aw ".into(),
            time_s: Some(now()),
            mode: "FT4".into(),
            freq: "7.0745".into(),
            rst_sent: String::new(),
            grid: "fn31PR".into(),
            comment: "two\nlines".into(),
            ..edit(&book, 7)
        };
        assert_eq!(
            book.edited(&new).unwrap().unwrap().to_adif(),
            "<call:4>W1AW <gridsquare:6>FN31pr <mode:4>MFSK <rst_rcvd:3>+05 <qso_date:8>20261228 \
             <time_on:6>180000 <band:3>40m <my_gridsquare:4>KN29 <comment:9>two lines \
             <submode:3>FT4 <freq:8>7.074500 <eor>"
        );
        // Back to FT8, which has no submode.
        let new = Edit {
            mode: "FT8".into(),
            ..edit(&book, 8)
        };
        assert_eq!(book.edited(&new).unwrap().unwrap().get("submode"), None);
    }

    /// The end goes with a start put after it, and stays otherwise.
    #[test]
    fn a_changed_qso_ends_no_earlier_than_it_starts() {
        let log = "<call:5>K1ABC <qso_date:8>20261228 <time_on:6>101500 \
                   <qso_date_off:8>20261228 <time_off:6>101600 <eor>";
        let cty = Cty::parse(EXCERPT).unwrap();
        let book = read(log, &cty);
        let start = edit(&book, 7).time_s.unwrap();
        for (by, end) in [(-60, "101600"), (60, "101600"), (61, "101601")] {
            let new = Edit {
                time_s: Some(start + by),
                ..edit(&book, 7)
            };
            let record = book.edited(&new).unwrap().unwrap();
            assert_eq!(record.get("time_off"), Some(end), "{by}");
        }
    }

    /// As other programs write an end: without seconds, without a date.
    #[test]
    fn an_end_without_seconds_or_a_date_goes_with_the_start_too() {
        let cty = Cty::parse(EXCERPT).unwrap();
        for (on, off, by, end) in [
            ("1015", "1016", 3600, "111500"),
            ("1015", "1016", 60, "1016"),
            ("101530", "1015", 10, "1015"),
            ("101500", "101600", 61, "101601"),
            ("101500", "101600", 86_400, "101600"),
            // Over midnight.
            ("2359", "0001", -60, "0001"),
        ] {
            let log = format!(
                "<call:5>K1ABC <qso_date:8>20261228 <time_on:{}>{on} <time_off:{}>{off} <eor>",
                on.len(),
                off.len()
            );
            let book = read(&log, &cty);
            let was = edit(&book, 7);
            let new = Edit {
                time_s: was.time_s.map(|s| s + by),
                ..was
            };
            let record = book.edited(&new).unwrap().unwrap();
            assert_eq!(record.get("time_off"), Some(end), "{on} {off} {by}");
        }
    }

    #[test]
    fn what_is_no_qso_is_not_written() {
        let book = book();
        let good = edit(&book, 7);
        let bad = [
            (
                Edit {
                    call: "HELLO".into(),
                    ..good.clone()
                },
                Flaw::Call,
            ),
            (
                Edit {
                    time_s: None,
                    ..good.clone()
                },
                Flaw::Time,
            ),
            (
                Edit {
                    time_s: Some(i64::MAX / 2),
                    ..good.clone()
                },
                Flaw::Time,
            ),
            (
                Edit {
                    time_s: Some(-1),
                    ..good.clone()
                },
                Flaw::Time,
            ),
            (
                Edit {
                    mode: "CW".into(),
                    ..good.clone()
                },
                Flaw::Mode,
            ),
            (
                Edit {
                    freq: "13.9".into(),
                    ..good.clone()
                },
                Flaw::Frequency,
            ),
            (
                Edit {
                    freq: "x".into(),
                    ..good.clone()
                },
                Flaw::Frequency,
            ),
            (
                Edit {
                    grid: "ZZ99".into(),
                    ..good
                },
                Flaw::Grid,
            ),
        ];
        for (edit, flaw) in bad {
            assert_eq!(book.edited(&edit), Some(Err(flaw)));
        }
    }

    /// The first moment and the last year that a log is written with.
    #[test]
    fn a_qso_may_be_of_any_year_adif_writes() {
        let book = book();
        for (time_s, date) in [(0, "19700101"), (253_402_300_799, "99991231")] {
            let new = Edit {
                time_s: Some(time_s),
                ..edit(&book, 7)
            };
            let record = book.edited(&new).unwrap().unwrap();
            assert_eq!(record.get("qso_date"), Some(date));
        }
    }

    #[test]
    fn a_qso_is_known_by_its_station_and_its_start() {
        let book = book();
        let first = book.find(&Query::default(), now()).entries.remove(0);
        assert!(book.has(&first));
        let other = Entry {
            call: "N0CALL".into(),
            ..first.clone()
        };
        assert!(!book.has(&other));
        let later = Entry {
            time_s: first.time_s.map(|s| s + 1),
            ..first
        };
        assert!(!book.has(&later));
    }

    /// A window that is behind names a QSO that is there no more, never another one.
    #[test]
    fn a_log_read_again_has_new_numbers() {
        let mut book = book();
        let cty = Cty::parse(EXCERPT).unwrap();
        book.read(&adif::parse(LOG), &cty);
        assert_eq!(book.record(7), None);
        assert_eq!(book.record(12), Some(&adif::parse(LOG)[0]));
    }

    proptest! {
        /// Whatever a log file holds, it is read and looked through.
        #[test]
        fn any_log_is_looked_through(text in ".*", value in ".{0,12}", find in ".{0,4}") {
            let cty = Cty::parse(EXCERPT).unwrap();
            let n = value.chars().count();
            let fields = ["call", "gridsquare", "my_gridsquare", "qso_date", "time_on", "rst_sent"];
            let record: String = fields.iter().map(|f| format!("<{f}:{n}>{value}")).collect();
            for text in [text, record + "<eor>"] {
                let book = read(&text, &cty);
                for sort in [Column::Time, Column::Sent, Column::Distance] {
                    let query = Query { find: find.clone(), sort, ..Query::default() };
                    let found = book.find(&query, 0);
                    prop_assert_eq!(found.entries.len(), found.qsos.min(ROWS));
                }
            }
        }
    }
}
