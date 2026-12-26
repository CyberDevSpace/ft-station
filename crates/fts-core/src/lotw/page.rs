// SPDX-License-Identifier: GPL-3.0-only
//! Protocol of UaHam Bridge `src/lotw/mod.rs` (MIT).
//!
//! What goes back to the site's page: `lotw_progress` and `lotw_result`, what the greeting and
//! `lotw_status` say this program can do about LoTW, and the sentences of an answer.
//!
//! The program's own interfaces are given a request's course as data ([`super::run`]) and put it
//! into words themselves, in every language they speak. The page shows a sentence as it comes, so
//! it is sent one: Ukrainian where the program speaks Ukrainian, English anywhere else. What TQSL
//! says about a record it does not sign is passed on in TQSL's words.
//!
//! The page reads no more of a text than the protocol gives it room for, counted as JavaScript
//! counts, in UTF-16 units. Nothing longer is sent.

use serde::{Deserialize, Serialize};

use super::report;
use super::run::{Ending, Note};
use super::tqsl::{self, Exit, Install};
use super::{Flaw, Login, Station, Unreadable, is_callsign};

/// The longest `message` of a result the page reads, in UTF-16 units.
const MAX_MESSAGE: usize = 500;
/// The longest `message` of one contact.
const MAX_QSO_MESSAGE: usize = 300;
/// The longest `at` of one contact.
const MAX_AT: usize = 40;
/// How many callsigns of an offer the page reads.
const MAX_STATIONS: usize = 50;

/// The language of the sentences a page gets.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Lang {
    #[default]
    En,
    Uk,
}

impl Lang {
    fn t(self, uk: &'static str, en: &'static str) -> &'static str {
        match self {
            Lang::Uk => uk,
            Lang::En => en,
        }
    }
}

/// The start of a text that is no longer than `max` UTF-16 units, cut between two characters.
fn clip(text: &str, max: usize) -> &str {
    let mut units = 0;
    for (at, c) in text.char_indices() {
        units += c.len_utf16();
        if units > max {
            return &text[..at];
        }
    }
    text
}

/// What became of one contact of a request.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QsoState {
    /// Signed and handed to LoTW now, with `at`; or signed by this TQSL before and taken as
    /// sent, without.
    Uploaded,
    /// LoTW holds it.
    Present,
    /// LoTW holds it, and the other station's record has confirmed it.
    Confirmed,
    /// Sent before, and not in LoTW's list yet.
    Absent,
    /// TQSL or this program refused it.
    Rejected,
}

/// The answer about one contact.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QsoResult {
    /// The site's id of the contact.
    pub id: String,
    pub state: QsoState,
    /// When: of an upload, the moment it was made; of what LoTW holds, when LoTW received it or
    /// when it was confirmed.
    pub at: Option<String>,
    /// Why, for a contact that was rejected.
    pub message: Option<String>,
}

impl QsoResult {
    pub(crate) fn new(id: &str, state: QsoState) -> QsoResult {
        QsoResult {
            id: id.to_string(),
            state,
            at: None,
            message: None,
        }
    }

    pub(crate) fn rejected(id: &str, why: &str) -> QsoResult {
        QsoResult {
            message: Some(why.to_string()),
            ..QsoResult::new(id, QsoState::Rejected)
        }
    }
}

/// How a request ended, as the page tells one ending from another.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Done,
    /// By the operator, or by the page going away. The page shows no message for it.
    Cancelled,
    /// The page stops asking for its other callsigns.
    Failed,
}

/// Where a request has got to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    /// LoTW's list is being read.
    Report,
    /// TQSL is test signing: nothing is sent.
    Sign,
    /// The operator is being asked.
    Confirm,
    /// TQSL is signing and sending.
    Upload,
}

/// A `lotw_progress` frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct ProgressFrame<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    id: &'a str,
    stage: Stage,
    done: usize,
    total: usize,
}

impl<'a> ProgressFrame<'a> {
    /// For the request of this id.
    pub fn new(id: &'a str, stage: Stage, done: usize, total: usize) -> Self {
        ProgressFrame {
            kind: "lotw_progress",
            id,
            stage,
            done,
            total,
        }
    }
}

/// A `lotw_result` frame: the one answer to a request. Made by
/// [`Outcome::frame`](super::run::Outcome::frame).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ResultFrame<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    id: &'a str,
    status: Status,
    message: &'a str,
    qsos: Vec<QsoFrame<'a>>,
}

/// One contact of a `lotw_result`. A key with nothing to say is left out.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
struct QsoFrame<'a> {
    id: &'a str,
    state: QsoState,
    #[serde(skip_serializing_if = "Option::is_none")]
    at: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    message: Option<&'a str>,
}

impl<'a> ResultFrame<'a> {
    pub(crate) fn new(
        id: &'a str,
        status: Status,
        message: &'a str,
        qsos: &'a [QsoResult],
    ) -> Self {
        ResultFrame {
            kind: "lotw_result",
            id,
            status,
            message: clip(message, MAX_MESSAGE),
            qsos: qsos
                .iter()
                .map(|qso| QsoFrame {
                    id: &qso.id,
                    state: qso.state,
                    at: qso.at.as_deref().map(|at| clip(at, MAX_AT)),
                    message: qso
                        .message
                        .as_deref()
                        .map(|message| clip(message, MAX_QSO_MESSAGE)),
                })
                .collect(),
        }
    }
}

/// What this program can do about LoTW: the `lotw` of a greeting's `info` and of `lotw_status`.
/// Only a page of the site is told, and only by a program that has an interface to ask the
/// operator in; whether to tell is the engine's to decide.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Offer {
    /// The version of a TQSL that can be used; `null` when none was found or it is older
    /// than 2.8.
    pub tqsl: Option<String>,
    /// The callsigns this program can sign for right now: ticked on the LoTW tab, with a TQSL
    /// that can be used and a Station Location it can be told to sign with.
    pub stations: Vec<String>,
    /// A login to LoTW is saved with its password: a request is compared with LoTW's list.
    pub login: bool,
}

impl Offer {
    pub fn new(install: &Install, stations: &[Station], login: Login) -> Offer {
        let mut seen: Vec<String> = Vec::new();
        let mut offered = Vec::new();
        for entry in stations {
            let callsign = entry.callsign.trim().to_ascii_uppercase();
            // Of two entries for a callsign a request is signed with the first.
            if !is_callsign(&callsign) || seen.contains(&callsign) {
                continue;
            }
            if install.usable()
                && install.location(&callsign, &entry.location).is_some()
                && offered.len() < MAX_STATIONS
            {
                offered.push(callsign.clone());
            }
            seen.push(callsign);
        }
        Offer {
            tqsl: install.offered_version().map(str::to_string),
            stations: offered,
            login: login == Login::Ready,
        }
    }
}

/// A `lotw_status` frame: what the pages are told when what this program offers has changed
/// while they are open. With `None`, that LoTW is no longer offered at all: the page reads
/// `null` as a greeting without the key.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct StatusFrame<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    lotw: Option<&'a Offer>,
}

impl<'a> StatusFrame<'a> {
    pub fn new(offer: Option<&'a Offer>) -> Self {
        StatusFrame {
            kind: "lotw_status",
            lotw: offer,
        }
    }
}

/// What is wrong with a record the page sent.
pub(crate) fn flaw_text(lang: Lang, flaw: Flaw) -> &'static str {
    match flaw {
        Flaw::Call => lang.t(
            "у записі немає позивного кореспондента",
            "the record names no callsign",
        ),
        Flaw::Station => lang.t(
            "у записі немає позивного станції (STATION_CALLSIGN)",
            "the record names no station callsign (STATION_CALLSIGN)",
        ),
        Flaw::Band => lang.t(
            "у записі немає діапазону або він записаний не так, як в ADIF (20M, 70CM)",
            "the record has no band, or not one as ADIF writes them (20M, 70CM)",
        ),
        Flaw::Mode => lang.t(
            "у записі немає виду зв'язку або він записаний не так, як в ADIF",
            "the record has no mode, or not one as ADIF writes them",
        ),
        Flaw::When => lang.t(
            "дата чи час запису не читаються",
            "the record's date or time cannot be read",
        ),
        Flaw::OtherStation => lang.t(
            "запис належить іншому позивному станції, ніж запит",
            "the record is another station callsign's than the request names",
        ),
    }
}

/// For a record TQSL does not sign and gave no reason for that can be shown.
pub(crate) fn not_signed_text(lang: Lang) -> &'static str {
    lang.t(
        "TQSL не підписує цей запис",
        "TQSL does not sign this record",
    )
}

/// For a contact a test run stopped short of sending.
pub(crate) fn held_back_text(lang: Lang) -> &'static str {
    lang.t(
        "пробний запуск: TQSL підписав би цей зв'язок, у LoTW нічого не надіслано",
        "test run: TQSL would sign this contact; nothing was sent to LoTW",
    )
}

/// The `message` of a result: how the request ended, for the page to show.
pub(crate) fn ending_text(lang: Lang, ending: &Ending, station: &str) -> String {
    let said = match ending {
        Ending::Done { note } => {
            return note
                .as_ref()
                .map(|note| note_text(lang, note, station))
                .unwrap_or_default();
        }
        Ending::Tested { note } => {
            let said = lang.t(
                "Пробний запуск: у LoTW нічого не надіслано.",
                "Test run: nothing was sent to LoTW.",
            );
            return match note {
                Some(note) => format!("{said} {}", note_text(lang, note, station)),
                None => said.to_string(),
            };
        }
        Ending::Stopped => lang.t(
            "зупинено до надсилання: у LoTW нічого не пішло",
            "stopped before sending: nothing went to LoTW",
        ),
        Ending::Declined => lang.t("скасовано у програмі", "cancelled in the program"),
        Ending::StoppedSending => lang.t(
            "зупинено під час надсилання: що LoTW встиг прийняти, покаже наступна синхронізація",
            "stopped while sending: the next sync will show what LoTW had taken",
        ),
        Ending::Unreadable(why) => {
            let why = match why {
                Unreadable::NoId => "no id",
                Unreadable::Broken => "the frame's JSON is broken",
                Unreadable::NoStation => "no station",
                Unreadable::StationNotCallsign => "station is not a callsign",
                Unreadable::ListsMalformed => "upload and check must be lists of {id, adif}",
                Unreadable::TooMany => "too many contacts in one request",
            };
            return format!(
                "{}: {why}",
                lang.t(
                    "запит сторінки не читається",
                    "the page's request cannot be read"
                )
            );
        }
        Ending::NotOffered => lang.t(
            "ця програма не надсилає в LoTW для цієї сторінки",
            "this program does not send to LoTW for this page",
        ),
        Ending::Updating => lang.t(
            "програма саме оновлюється: спробуйте за хвилину",
            "the program is being updated: try again in a minute",
        ),
        Ending::Busy => lang.t(
            "уже надсилаю інший запит: дочекайтесь його кінця",
            "another request is being sent: wait for it to end",
        ),
        Ending::Fault => lang.t(
            "програма спіткнулась на цьому запиті; що LoTW встиг прийняти, покаже наступна \
             синхронізація",
            "the program tripped over this request; the next sync will show what LoTW had taken",
        ),
        Ending::NotChosen => lang.t(
            "цей позивний не обрано в налаштуваннях програми, на вкладці LoTW",
            "this callsign is not chosen in the program's settings, on the LoTW tab",
        ),
        Ending::NoTqsl => lang.t(
            "TQSL не знайдено, або він старший за 2.8",
            "TQSL was not found, or is older than 2.8",
        ),
        Ending::NoLocation { name } => {
            return format!(
                "{} «{name}» ({station})",
                lang.t(
                    "у TQSL немає Station Location",
                    "TQSL has no Station Location"
                )
            );
        }
        Ending::NotCompared(failure) => {
            return format!(
                "{}: {}",
                lang.t("не вдалося звірити з LoTW", "could not compare with LoTW"),
                report_failure_text(lang, failure)
            );
        }
        Ending::NoLogin => lang.t(
            "у програмі не збережено логін LoTW: звірити нема з чим",
            "no LoTW login is saved in this program: there is nothing to compare with",
        ),
        Ending::Tqsl(failure) => return tqsl_failure_text(lang, failure),
    };
    said.to_string()
}

/// What a comparison that did not go as it should leaves to be said at the end of a request
/// that went well otherwise.
fn note_text(lang: Lang, note: &Note, station: &str) -> String {
    match (note, lang) {
        (Note::Failed(failure), _) => format!(
            "{}: {}.",
            lang.t(
                "Звірка з LoTW не вдалась",
                "The comparison with LoTW failed"
            ),
            report_failure_text(lang, failure)
        ),
        (Note::NothingHeld, Lang::Uk) => format!(
            "LoTW не показав жодного зв'язку {station} за ці дні. Якщо ви їх туди надсилали, то \
             LoTW ще не опрацював надіслане або логін LoTW — не того облікового запису, де \
             сертифікат цього позивного."
        ),
        (Note::NothingHeld, Lang::En) => format!(
            "LoTW listed no contact of {station} for these days. If you did send them there, \
             LoTW has not processed them yet, or the LoTW login is not the account that holds \
             this callsign's certificate."
        ),
    }
}

/// Why a request could not be compared with what LoTW holds.
fn report_failure_text(lang: Lang, failure: &report::Failure) -> String {
    let said = match failure {
        report::Failure::Network(report::Network::TimedOut) => lang.t(
            "LoTW не відповів за п'ять хвилин",
            "LoTW did not answer in five minutes",
        ),
        report::Failure::Network(report::Network::NoConnection) => lang.t(
            "LoTW не відповів: немає зв'язку",
            "LoTW did not answer: no connection",
        ),
        report::Failure::Network(report::Network::Status(code)) => {
            return format!(
                "{}: HTTP {code}",
                lang.t("LoTW не відповів", "LoTW did not answer")
            );
        }
        report::Failure::Network(report::Network::TooLong) => lang.t(
            "список LoTW довший, ніж програма читає",
            "LoTW's list is longer than this program reads",
        ),
        report::Failure::Network(report::Network::Other) => {
            lang.t("LoTW не відповів", "LoTW did not answer")
        }
        report::Failure::Refused(said) => {
            let text = lang.t(
                "LoTW не дав списку — найчастіше це неправильний логін чи пароль",
                "LoTW gave no list — most often a wrong login or password",
            );
            return if said.is_empty() {
                text.to_string()
            } else {
                format!("{text} (LoTW: {said})")
            };
        }
        report::Failure::CutShort => lang.t(
            "список LoTW надійшов не весь",
            "LoTW's list did not arrive whole",
        ),
        report::Failure::NoPassword => lang.t(
            "логін LoTW збережено, але його пароля програма не має — введіть пароль на вкладці \
             LoTW",
            "a LoTW login is saved, but this program does not have its password — enter it on \
             the LoTW tab",
        ),
    };
    said.to_string()
}

/// Why TQSL did not do what it was asked.
fn tqsl_failure_text(lang: Lang, failure: &tqsl::Failure) -> String {
    match failure {
        tqsl::Failure::TimedOut => lang
            .t(
                "TQSL не закінчив за пів години і був зупинений",
                "TQSL did not finish in half an hour and was stopped",
            )
            .to_string(),
        tqsl::Failure::NotStarted(why) => format!(
            "{}: {why}",
            lang.t("не вдалося запустити TQSL", "TQSL could not be started")
        ),
        tqsl::Failure::Mismatch => lang
            .t(
                "TQSL відповів не так, як очікує програма: підписаний файл не збігається з \
                 журналом. Нічого не надіслано",
                "TQSL answered in a way this program does not expect: the signed file does not \
                 match the log. Nothing was sent",
            )
            .to_string(),
        tqsl::Failure::Ended { code, said } => {
            let text = exit_text(lang, Exit::of(*code));
            if said.is_empty() {
                text
            } else {
                format!("{text}. TQSL: {said}")
            }
        }
    }
}

/// What an exit code of TQSL that is no success means.
fn exit_text(lang: Lang, exit: Exit) -> String {
    let said = match exit {
        Exit::Cancelled => lang.t("скасовано в TQSL", "cancelled in TQSL"),
        Exit::Rejected => lang.t("LoTW відхилив файл", "LoTW rejected the file"),
        Exit::UnexpectedAnswer => lang.t(
            "LoTW відповів несподівано — можливо, сайт не працює",
            "LoTW gave an unexpected answer — the site may be down",
        ),
        Exit::Error => lang.t(
            "помилка TQSL: перевірте сертифікат позивного і Station Location",
            "TQSL error: check the callsign certificate and the Station Location",
        ),
        Exit::LogUnreadable => lang.t(
            "TQSL не зміг прочитати файл журналу",
            "TQSL could not read the log file",
        ),
        Exit::FileUnwritable => lang.t(
            "TQSL не зміг записати свій файл",
            "TQSL could not write its file",
        ),
        Exit::NotBegun => lang.t(
            "TQSL нічого не підписав і не назвав жодного запису: перевірте, що сертифікат \
             позивного чинний і що інший TQSL саме зараз не підписує журнал",
            "TQSL signed nothing and named no record: check that the callsign certificate is \
             valid and that no other TQSL is signing a log right now",
        ),
        Exit::Command => lang.t(
            "TQSL не прийняв команду: перевірте, що Station Location існує",
            "TQSL did not accept the command: check that the Station Location exists",
        ),
        Exit::NoConnection => lang.t("немає зв'язку з LoTW", "no connection to LoTW"),
        Exit::Busy => lang.t(
            "TQSL зайнятий: інша програма саме зараз підписує журнал",
            "TQSL is busy: another program is signing a log right now",
        ),
        Exit::Other(code) => {
            return format!(
                "{} {code}",
                lang.t("TQSL завершився з кодом", "TQSL ended with code")
            );
        }
        Exit::Abnormal => lang.t("TQSL завершився аварійно", "TQSL ended abnormally"),
    };
    said.to_string()
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;
    use serde_json::json;

    use super::super::tqsl::{Choice, Location};
    use super::*;

    fn install(version: &str, locations: &[(&str, &str, Choice)]) -> Install {
        Install {
            version: Some(version.to_string()).filter(|version| !version.is_empty()),
            locations: locations
                .iter()
                .map(|(call, name, choice)| Location {
                    name: (*name).to_string(),
                    call: (*call).to_string(),
                    choice: *choice,
                })
                .collect(),
        }
    }

    fn station(callsign: &str, location: &str) -> Station {
        Station {
            callsign: callsign.into(),
            location: location.into(),
            quiet: false,
        }
    }

    #[test]
    fn the_answer_is_the_frame_the_page_reads() {
        let qsos = [
            QsoResult {
                at: Some("2026-12-20T10:15:00Z".into()),
                ..QsoResult::new("q1", QsoState::Uploaded)
            },
            QsoResult::rejected("q2", "Invalid MODE (FT2)"),
        ];
        assert_eq!(
            serde_json::to_value(ResultFrame::new("r1", Status::Done, "", &qsos)).unwrap(),
            json!({
                "type": "lotw_result", "id": "r1", "status": "done", "message": "",
                "qsos": [
                    { "id": "q1", "state": "uploaded", "at": "2026-12-20T10:15:00Z" },
                    { "id": "q2", "state": "rejected", "message": "Invalid MODE (FT2)" },
                ],
            })
        );
        assert_eq!(
            serde_json::to_value(ResultFrame::new("r2", Status::Failed, "why", &[])).unwrap(),
            json!({
                "type": "lotw_result", "id": "r2", "status": "failed", "message": "why",
                "qsos": [],
            })
        );
        assert_eq!(
            serde_json::to_value(ProgressFrame::new("r1", Stage::Sign, 3, 10)).unwrap(),
            json!({ "type": "lotw_progress", "id": "r1", "stage": "sign", "done": 3, "total": 10 })
        );
        // The names the page tells states, endings and stages by.
        assert_eq!(
            json!([
                QsoState::Uploaded,
                QsoState::Present,
                QsoState::Confirmed,
                QsoState::Absent,
                QsoState::Rejected
            ]),
            json!(["uploaded", "present", "confirmed", "absent", "rejected"])
        );
        assert_eq!(
            json!([Status::Done, Status::Cancelled, Status::Failed]),
            json!(["done", "cancelled", "failed"])
        );
        assert_eq!(
            json!([Stage::Report, Stage::Sign, Stage::Confirm, Stage::Upload]),
            json!(["report", "sign", "confirm", "upload"])
        );
    }

    #[test]
    fn a_text_is_no_longer_than_the_page_reads() {
        assert_eq!(clip("", 0), "");
        assert_eq!(clip("abc", 3), "abc");
        assert_eq!(clip("abcd", 3), "abc");
        assert_eq!(clip("abc", 0), "");
        // A letter outside the basic plane is two units to the page, and is not cut in half.
        assert_eq!(clip("a𝄞b", 3), "a𝄞");
        assert_eq!(clip("a𝄞b", 2), "a");
        assert_eq!(clip("жжж", 2), "жж");

        let long = "ж".repeat(600);
        let qsos = [QsoResult {
            at: Some("1".repeat(41)),
            ..QsoResult::rejected("q1", &long)
        }];
        let frame =
            serde_json::to_value(ResultFrame::new("r1", Status::Failed, &long, &qsos)).unwrap();
        let units = |value: &serde_json::Value| value.as_str().unwrap().encode_utf16().count();
        assert_eq!(units(&frame["message"]), 500);
        assert_eq!(units(&frame["qsos"][0]["message"]), 300);
        assert_eq!(units(&frame["qsos"][0]["at"]), 40);
    }

    #[test]
    fn a_page_is_told_what_this_program_can_sign_for() {
        let found = install(
            "2.8.7",
            &[
                ("UR3PKI", "Base", Choice::Named),
                ("UR3PKI", "Дім", Choice::Unnameable),
                ("EM0KUA", "Клуб", Choice::Only),
                ("UT0ABC", "Portable", Choice::Named),
            ],
        );
        let stations = [
            station(" ur3pki ", " Base "),
            // The second entry of a callsign is not the one a request is signed with.
            station("UR3PKI", "Дім"),
            station("EM0KUA", "Клуб"),
            station("UT0ABC", "Elsewhere"),
            station("UT1AAA", "Base"),
            station("", "Base"),
            station("not a call", "Base"),
        ];
        let offer = Offer::new(&found, &stations, Login::Ready);
        assert_eq!(
            serde_json::to_value(&offer).unwrap(),
            json!({ "tqsl": "2.8.7", "stations": ["UR3PKI", "EM0KUA"], "login": true })
        );
        // A location TQSL cannot be told to use is no location to sign with; and the first entry
        // of a callsign stands, also where only the second could be signed with.
        let unnameable = [station("UR3PKI", "Дім"), station("UR3PKI", "Base")];
        assert_eq!(
            Offer::new(&found, &unnameable, Login::Ready).stations,
            Vec::<String>::new()
        );
        // A saved login without its password is no login to the page: it warns the operator too.
        for login in [Login::NotSaved, Login::NoPassword] {
            assert!(!Offer::new(&found, &stations, login).login);
        }
        // No TQSL, or one too old to test sign: nothing can be signed for.
        for version in ["", "2.7.5"] {
            let old = Install {
                version: Some(version.to_string()).filter(|version| !version.is_empty()),
                ..found.clone()
            };
            assert_eq!(
                serde_json::to_value(Offer::new(&old, &stations, Login::Ready)).unwrap(),
                json!({ "tqsl": null, "stations": [], "login": true })
            );
        }
        // The page reads fifty callsigns.
        let many: Vec<Station> = (0..60)
            .map(|n| station(&format!("UT{n}AAA"), "Base"))
            .collect();
        let locations: Vec<(String, &str, Choice)> = (0..60)
            .map(|n| (format!("UT{n}AAA"), "Base", Choice::Named))
            .collect();
        let locations: Vec<(&str, &str, Choice)> = locations
            .iter()
            .map(|(call, name, choice)| (call.as_str(), *name, *choice))
            .collect();
        let offered = Offer::new(&install("2.8.7", &locations), &many, Login::Ready).stations;
        assert_eq!(offered.len(), 50);
        assert_eq!(offered[49], "UT49AAA");
    }

    #[test]
    fn a_change_of_what_is_offered_is_a_frame_of_its_own() {
        let offer = Offer {
            tqsl: Some("2.8.7".into()),
            stations: vec!["UR3PKI".into()],
            login: false,
        };
        assert_eq!(
            serde_json::to_value(StatusFrame::new(Some(&offer))).unwrap(),
            json!({
                "type": "lotw_status",
                "lotw": { "tqsl": "2.8.7", "stations": ["UR3PKI"], "login": false },
            })
        );
        assert_eq!(
            serde_json::to_string(&StatusFrame::new(None)).unwrap(),
            r#"{"type":"lotw_status","lotw":null}"#
        );
    }

    /// Every ending a request may have, with the sentence the page shows for it.
    fn endings() -> Vec<(Ending, Status, &'static str, &'static str)> {
        let cut = || report::Failure::CutShort;
        vec![
            (Ending::Done { note: None }, Status::Done, "", ""),
            (
                Ending::Done {
                    note: Some(Note::Failed(cut())),
                },
                Status::Done,
                "The comparison with LoTW failed: LoTW's list did not arrive whole.",
                "Звірка з LoTW не вдалась: список LoTW надійшов не весь.",
            ),
            (
                Ending::Done {
                    note: Some(Note::NothingHeld),
                },
                Status::Done,
                "LoTW listed no contact of UR3PKI for these days. If you did send them there, \
                 LoTW has not processed them yet, or the LoTW login is not the account that \
                 holds this callsign's certificate.",
                "LoTW не показав жодного зв'язку UR3PKI за ці дні. Якщо ви їх туди надсилали, то \
                 LoTW ще не опрацював надіслане або логін LoTW — не того облікового запису, де \
                 сертифікат цього позивного.",
            ),
            (
                Ending::Tested { note: None },
                Status::Done,
                "Test run: nothing was sent to LoTW.",
                "Пробний запуск: у LoTW нічого не надіслано.",
            ),
            (
                Ending::Tested {
                    note: Some(Note::Failed(cut())),
                },
                Status::Done,
                "Test run: nothing was sent to LoTW. The comparison with LoTW failed: LoTW's \
                 list did not arrive whole.",
                "Пробний запуск: у LoTW нічого не надіслано. Звірка з LoTW не вдалась: список \
                 LoTW надійшов не весь.",
            ),
            (
                Ending::Stopped,
                Status::Cancelled,
                "stopped before sending: nothing went to LoTW",
                "зупинено до надсилання: у LoTW нічого не пішло",
            ),
            (
                Ending::Declined,
                Status::Cancelled,
                "cancelled in the program",
                "скасовано у програмі",
            ),
            (
                Ending::StoppedSending,
                Status::Cancelled,
                "stopped while sending: the next sync will show what LoTW had taken",
                "зупинено під час надсилання: що LoTW встиг прийняти, покаже наступна \
                 синхронізація",
            ),
            (
                Ending::Unreadable(Unreadable::NoId),
                Status::Failed,
                "the page's request cannot be read: no id",
                "запит сторінки не читається: no id",
            ),
            (
                Ending::Unreadable(Unreadable::Broken),
                Status::Failed,
                "the page's request cannot be read: the frame's JSON is broken",
                "запит сторінки не читається: the frame's JSON is broken",
            ),
            (
                Ending::Unreadable(Unreadable::NoStation),
                Status::Failed,
                "the page's request cannot be read: no station",
                "запит сторінки не читається: no station",
            ),
            (
                Ending::Unreadable(Unreadable::StationNotCallsign),
                Status::Failed,
                "the page's request cannot be read: station is not a callsign",
                "запит сторінки не читається: station is not a callsign",
            ),
            (
                Ending::Unreadable(Unreadable::ListsMalformed),
                Status::Failed,
                "the page's request cannot be read: upload and check must be lists of {id, adif}",
                "запит сторінки не читається: upload and check must be lists of {id, adif}",
            ),
            (
                Ending::Unreadable(Unreadable::TooMany),
                Status::Failed,
                "the page's request cannot be read: too many contacts in one request",
                "запит сторінки не читається: too many contacts in one request",
            ),
            (
                Ending::NotOffered,
                Status::Failed,
                "this program does not send to LoTW for this page",
                "ця програма не надсилає в LoTW для цієї сторінки",
            ),
            (
                Ending::Updating,
                Status::Failed,
                "the program is being updated: try again in a minute",
                "програма саме оновлюється: спробуйте за хвилину",
            ),
            (
                Ending::Busy,
                Status::Failed,
                "another request is being sent: wait for it to end",
                "уже надсилаю інший запит: дочекайтесь його кінця",
            ),
            (
                Ending::Fault,
                Status::Failed,
                "the program tripped over this request; the next sync will show what LoTW had \
                 taken",
                "програма спіткнулась на цьому запиті; що LoTW встиг прийняти, покаже наступна \
                 синхронізація",
            ),
            (
                Ending::NotChosen,
                Status::Failed,
                "this callsign is not chosen in the program's settings, on the LoTW tab",
                "цей позивний не обрано в налаштуваннях програми, на вкладці LoTW",
            ),
            (
                Ending::NoTqsl,
                Status::Failed,
                "TQSL was not found, or is older than 2.8",
                "TQSL не знайдено, або він старший за 2.8",
            ),
            (
                Ending::NoLocation {
                    name: "Base".into(),
                },
                Status::Failed,
                "TQSL has no Station Location «Base» (UR3PKI)",
                "у TQSL немає Station Location «Base» (UR3PKI)",
            ),
            (
                Ending::NotCompared(report::Failure::NoPassword),
                Status::Failed,
                "could not compare with LoTW: a LoTW login is saved, but this program does not \
                 have its password — enter it on the LoTW tab",
                "не вдалося звірити з LoTW: логін LoTW збережено, але його пароля програма не \
                 має — введіть пароль на вкладці LoTW",
            ),
            (
                Ending::NoLogin,
                Status::Failed,
                "no LoTW login is saved in this program: there is nothing to compare with",
                "у програмі не збережено логін LoTW: звірити нема з чим",
            ),
            (
                Ending::Tqsl(tqsl::Failure::TimedOut),
                Status::Failed,
                "TQSL did not finish in half an hour and was stopped",
                "TQSL не закінчив за пів години і був зупинений",
            ),
            (
                Ending::Tqsl(tqsl::Failure::NotStarted("No such file".into())),
                Status::Failed,
                "TQSL could not be started: No such file",
                "не вдалося запустити TQSL: No such file",
            ),
            (
                Ending::Tqsl(tqsl::Failure::Mismatch),
                Status::Failed,
                "TQSL answered in a way this program does not expect: the signed file does not \
                 match the log. Nothing was sent",
                "TQSL відповів не так, як очікує програма: підписаний файл не збігається з \
                 журналом. Нічого не надіслано",
            ),
            (
                Ending::Tqsl(tqsl::Failure::Ended {
                    code: Some(5),
                    said: "Callsign Certificate has expired".into(),
                }),
                Status::Failed,
                "TQSL error: check the callsign certificate and the Station Location. TQSL: \
                 Callsign Certificate has expired",
                "помилка TQSL: перевірте сертифікат позивного і Station Location. TQSL: Callsign \
                 Certificate has expired",
            ),
        ]
    }

    #[test]
    fn every_ending_has_its_sentence_for_the_page() {
        for (ending, status, en, uk) in endings() {
            assert_eq!(ending.status(), status, "{ending:?}");
            assert_eq!(ending_text(Lang::En, &ending, "UR3PKI"), en, "{ending:?}");
            assert_eq!(ending_text(Lang::Uk, &ending, "UR3PKI"), uk, "{ending:?}");
        }
        assert_eq!(Lang::default(), Lang::En);
    }

    #[test]
    fn a_failed_comparison_says_why() {
        let text = |failure| {
            (
                report_failure_text(Lang::En, &failure),
                report_failure_text(Lang::Uk, &failure),
            )
        };
        let both = |en: &str, uk: &str| (en.to_string(), uk.to_string());
        let network = |kind| text(report::Failure::Network(kind));
        assert_eq!(
            network(report::Network::TimedOut),
            both(
                "LoTW did not answer in five minutes",
                "LoTW не відповів за п'ять хвилин"
            )
        );
        assert_eq!(
            network(report::Network::NoConnection),
            both(
                "LoTW did not answer: no connection",
                "LoTW не відповів: немає зв'язку"
            )
        );
        assert_eq!(
            network(report::Network::Status(503)),
            both(
                "LoTW did not answer: HTTP 503",
                "LoTW не відповів: HTTP 503"
            )
        );
        assert_eq!(
            network(report::Network::TooLong),
            both(
                "LoTW's list is longer than this program reads",
                "список LoTW довший, ніж програма читає"
            )
        );
        assert_eq!(
            network(report::Network::Other),
            both("LoTW did not answer", "LoTW не відповів")
        );
        assert_eq!(
            text(report::Failure::Refused(
                "Username/password incorrect".into()
            )),
            both(
                "LoTW gave no list — most often a wrong login or password (LoTW: \
                 Username/password incorrect)",
                "LoTW не дав списку — найчастіше це неправильний логін чи пароль (LoTW: \
                 Username/password incorrect)"
            )
        );
        assert_eq!(
            text(report::Failure::Refused(String::new())),
            both(
                "LoTW gave no list — most often a wrong login or password",
                "LoTW не дав списку — найчастіше це неправильний логін чи пароль"
            )
        );
        assert_eq!(
            text(report::Failure::CutShort),
            both(
                "LoTW's list did not arrive whole",
                "список LoTW надійшов не весь"
            )
        );
    }

    #[test]
    fn an_exit_code_of_tqsl_is_put_into_words() {
        let text = |code| {
            let ended = tqsl::Failure::Ended {
                code,
                said: String::new(),
            };
            (
                tqsl_failure_text(Lang::En, &ended),
                tqsl_failure_text(Lang::Uk, &ended),
            )
        };
        let both = |en: &str, uk: &str| (en.to_string(), uk.to_string());
        assert_eq!(text(Some(1)), both("cancelled in TQSL", "скасовано в TQSL"));
        assert_eq!(
            text(Some(2)),
            both("LoTW rejected the file", "LoTW відхилив файл")
        );
        assert_eq!(
            text(Some(3)),
            both(
                "LoTW gave an unexpected answer — the site may be down",
                "LoTW відповів несподівано — можливо, сайт не працює"
            )
        );
        assert_eq!(
            text(Some(5)),
            both(
                "TQSL error: check the callsign certificate and the Station Location",
                "помилка TQSL: перевірте сертифікат позивного і Station Location"
            )
        );
        assert_eq!(
            text(Some(6)),
            both(
                "TQSL could not read the log file",
                "TQSL не зміг прочитати файл журналу"
            )
        );
        assert_eq!(
            text(Some(7)),
            both(
                "TQSL could not write its file",
                "TQSL не зміг записати свій файл"
            )
        );
        assert_eq!(
            text(Some(8)),
            both(
                "TQSL signed nothing and named no record: check that the callsign certificate \
                 is valid and that no other TQSL is signing a log right now",
                "TQSL нічого не підписав і не назвав жодного запису: перевірте, що сертифікат \
                 позивного чинний і що інший TQSL саме зараз не підписує журнал"
            )
        );
        assert_eq!(
            text(Some(10)),
            both(
                "TQSL did not accept the command: check that the Station Location exists",
                "TQSL не прийняв команду: перевірте, що Station Location існує"
            )
        );
        assert_eq!(
            text(Some(11)),
            both("no connection to LoTW", "немає зв'язку з LoTW")
        );
        assert_eq!(
            text(Some(13)),
            both(
                "TQSL is busy: another program is signing a log right now",
                "TQSL зайнятий: інша програма саме зараз підписує журнал"
            )
        );
        assert_eq!(
            text(Some(4)),
            both("TQSL ended with code 4", "TQSL завершився з кодом 4")
        );
        assert_eq!(
            text(None),
            both("TQSL ended abnormally", "TQSL завершився аварійно")
        );
    }

    #[test]
    fn a_record_that_does_not_go_says_why() {
        let flaws = [
            (
                Flaw::Call,
                "the record names no callsign",
                "у записі немає позивного кореспондента",
            ),
            (
                Flaw::Station,
                "the record names no station callsign (STATION_CALLSIGN)",
                "у записі немає позивного станції (STATION_CALLSIGN)",
            ),
            (
                Flaw::Band,
                "the record has no band, or not one as ADIF writes them (20M, 70CM)",
                "у записі немає діапазону або він записаний не так, як в ADIF (20M, 70CM)",
            ),
            (
                Flaw::Mode,
                "the record has no mode, or not one as ADIF writes them",
                "у записі немає виду зв'язку або він записаний не так, як в ADIF",
            ),
            (
                Flaw::When,
                "the record's date or time cannot be read",
                "дата чи час запису не читаються",
            ),
            (
                Flaw::OtherStation,
                "the record is another station callsign's than the request names",
                "запис належить іншому позивному станції, ніж запит",
            ),
        ];
        for (flaw, en, uk) in flaws {
            assert_eq!(flaw_text(Lang::En, flaw), en);
            assert_eq!(flaw_text(Lang::Uk, flaw), uk);
        }
        assert_eq!(not_signed_text(Lang::En), "TQSL does not sign this record");
        assert_eq!(not_signed_text(Lang::Uk), "TQSL не підписує цей запис");
        assert_eq!(
            held_back_text(Lang::En),
            "test run: TQSL would sign this contact; nothing was sent to LoTW"
        );
        assert_eq!(
            held_back_text(Lang::Uk),
            "пробний запуск: TQSL підписав би цей зв'язок, у LoTW нічого не надіслано"
        );
    }

    proptest! {
        /// Whatever a result holds, no text of its frame is longer than the page reads, and each
        /// is the start of what was to be said.
        #[test]
        fn no_text_of_a_frame_is_longer_than_the_page_reads(
            message in "\\PC{0,600}",
            why in "\\PC{0,400}",
            at in "\\PC{0,60}",
        ) {
            let qsos = [QsoResult { at: Some(at.clone()), ..QsoResult::rejected("q1", &why) }];
            let frame = ResultFrame::new("r1", Status::Failed, &message, &qsos);
            let units = |text: &str| text.encode_utf16().count();
            prop_assert!(units(frame.message) <= 500 && message.starts_with(frame.message));
            let qso = frame.qsos[0];
            let (said, when) = (qso.message.unwrap(), qso.at.unwrap());
            prop_assert!(units(said) <= 300 && why.starts_with(said));
            prop_assert!(units(when) <= 40 && at.starts_with(when));
            // Nothing is cut that fits.
            prop_assert!(units(&message) > 500 || frame.message == message);
            prop_assert!(serde_json::to_string(&frame).is_ok());
        }
    }
}
