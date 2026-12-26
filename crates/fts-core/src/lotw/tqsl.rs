// SPDX-License-Identifier: GPL-3.0-only
//! Algorithm from UaHam Bridge `src/lotw/tqsl.rs` (MIT).
//!
//! TQSL as text and bytes: what it is asked on its command line, the file it is given, and what
//! it writes back. Starting it, and its files on the disk, are the engine's.
//!
//! TQSL is ARRL's program. It holds the operator's certificate and is the only thing that signs
//! with it. It is driven in batch mode (`-x`): no window, its messages on stderr, the outcome in
//! its exit code.
//!
//! Nothing here reads TQSL's sentences to learn what became of a contact: they are translated
//! into fifteen languages, and on Windows written in the code page of the one TQSL runs in.
//! Instead TQSL is asked twice to test sign (`-z`, TQSL 2.8 and later): it signs into a file,
//! sends nothing and records nothing, and the file lists exactly the contacts it signed:
//!
//! - with `-a compliant`, those that are valid and were not signed before: what an upload sends;
//! - with `-a all` over the rest, the valid ones whatever was signed before. Those were signed
//!   before, and what is in neither file TQSL does not sign.
//!
//! Only then comes the upload, `-u`, over the first set alone. TQSL records contacts as sent only
//! when LoTW took their file, so an upload that failed can simply be made again.
//!
//! What TQSL prints is used for three things, all read by shape and never by wording: the reason
//! it gives for a record it does not sign, passed on as TQSL wrote it; a safety net in the
//! upload, where a record TQSL names did not go, whatever the test said a moment before; and
//! whether TQSL got to the records at all. It names every record it leaves out, and it ends with
//! the same exit code 8 for a log of which it signs nothing and for a callsign it has no valid
//! certificate for (TQSL 2.8.7, `apps/tqsl.cpp`: `SignLogFile` returns before the first record,
//! and its callers turn that into "no QSOs"). So 8 with no record of the file named is a failure
//! of TQSL, and no contact is said to be refused.

// The narrowing casts, allowed in the DSP, are watched where numbers come from outside.
#![warn(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_possible_wrap
)]

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use super::Contact;
use super::tags::{self, Records, Tags};

/// The first TQSL that can test sign. An older one is not used at all: signing into a file
/// without `-z` records the contacts as sent.
pub const MIN_VERSION: (u32, u32) = (2, 8);

/// Contacts in one file for TQSL. It gives a log up when over 40 000 of more than 50 000 contacts
/// in it were signed before, which is what a first run over an old logbook looks like.
pub const CHUNK: usize = 20_000;

/// How much of what TQSL prints the engine keeps, in bytes: a record TQSL does not sign is some
/// 150 of them.
pub const MAX_OUTPUT: u64 = 32 << 20;

/// How long one run of TQSL may take, in seconds. A file of [`CHUNK`] contacts is signed in under
/// a minute; the rest is for the operator, whom TQSL asks for the passphrase of a key in a window
/// of its own.
pub const RUN_LIMIT_SECONDS: u64 = 30 * 60;

/// The log TQSL is given, by its name in the folder TQSL is started in. On Windows TQSL reads
/// its command line in the system's code page: a path with letters outside ASCII does not reach
/// it, a plain name in its working folder does.
pub const LOG: &str = "log.adi";

/// The file a test signing writes, in the same folder.
pub const SIGNED: &str = "signed.tq7";

/// What TQSL is started with to say its version. It prints `TQSL Version 2.8.7 [v2.8.7]` on
/// stderr and exits with -1. (`-h` opens a window, and is never used.)
pub const VERSION_ARGUMENTS: [&str; 1] = ["-v"];

/// What `reg.exe` is started with on Windows to say where TQSL was installed, once for each view
/// of the registry: the 32-bit build writes into the 32-bit one.
pub const REGISTRY_QUERIES: [[&str; 5]; 2] = [
    [
        "query",
        r"HKLM\SOFTWARE\TrustedQSL",
        "/v",
        "InstallPath",
        "/reg:32",
    ],
    [
        "query",
        r"HKLM\SOFTWARE\TrustedQSL",
        "/v",
        "InstallPath",
        "/reg:64",
    ],
];

/// A Station Location of TQSL: the callsign and the place contacts are signed for.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Location {
    pub name: String,
    /// Upper case.
    pub call: String,
    pub choice: Choice,
}

/// How TQSL is told which Station Location to sign with.
///
/// On Windows a name with letters outside ASCII arrives garbled and is "not found". Asked without
/// a name, TQSL uses the location if there is exactly one, and otherwise opens a window to ask,
/// even in batch mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Choice {
    /// By its name, `-l`.
    Named,
    /// By saying nothing: it is the only one.
    Only,
    /// Not at all, until it is renamed in TQSL.
    Unnameable,
}

/// TQSL as found on this computer.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Install {
    /// Its version as it prints it, `2.8.7`; `None` when it was not found or did not say.
    pub version: Option<String>,
    pub locations: Vec<Location>,
}

impl Install {
    /// TQSL from what the engine read: what `tqsl -v` printed on stderr (nothing when no TQSL was
    /// found), the contents of its `station_data` file, and whether this is Windows.
    pub fn read(said: &[u8], station_data: &str, windows: bool) -> Install {
        Install {
            version: version_in(said),
            locations: locations(station_data, windows),
        }
    }

    /// Whether this TQSL can be driven: found, and new enough to test sign.
    pub fn usable(&self) -> bool {
        self.version.as_deref().is_some_and(is_supported)
    }

    /// The version to tell the page: none for a TQSL that cannot be used.
    pub fn offered_version(&self) -> Option<&str> {
        self.version.as_deref().filter(|_| self.usable())
    }

    /// The Station Location of this name for this callsign, if TQSL has it and can be told to use
    /// it.
    pub fn location(&self, call: &str, name: &str) -> Option<&Location> {
        self.locations.iter().find(|location| {
            location.call == call
                && location.name == name.trim()
                && location.choice != Choice::Unnameable
        })
    }
}

/// The folder in what `reg query … /v InstallPath` prints:
/// `    InstallPath    REG_SZ    C:\Program Files (x86)\TrustedQSL\`.
pub fn registry_value(output: &str) -> Option<&str> {
    output.lines().find_map(|line| {
        let (name, value) = line.trim().split_once("REG_SZ")?;
        let value = value.trim();
        (name.trim().eq_ignore_ascii_case("InstallPath") && !value.is_empty()).then_some(value)
    })
}

/// The version in what `tqsl -v` prints.
pub fn version_in(said: &[u8]) -> Option<String> {
    const BEFORE: &[u8] = b"TQSL Version ";
    let at = said
        .windows(BEFORE.len())
        .position(|window| window == BEFORE)?;
    let version: String = said
        .get(at + BEFORE.len()..)?
        .iter()
        .take_while(|byte| byte.is_ascii_digit() || **byte == b'.')
        .map(|byte| char::from(*byte))
        .collect();
    let version = version.trim_matches('.');
    (!version.is_empty() && version.len() <= 16).then(|| version.to_string())
}

/// Whether a version can test sign: [`MIN_VERSION`] or newer.
pub fn is_supported(version: &str) -> bool {
    let mut parts = version
        .split('.')
        .map(|part| part.parse::<u32>().unwrap_or(0));
    let have = (parts.next().unwrap_or(0), parts.next().unwrap_or(0));
    have >= MIN_VERSION
}

/// The Station Locations in TQSL's `station_data`: an XML file whose root holds `StationData`
/// elements, each with a `name` attribute and a `CALL` child. One without a callsign is left out:
/// TQSL keeps a location named `.empty` for its own use. A file that is not well formed, as far
/// as it is looked at, gives none.
///
/// `windows` says whose command line the names have to pass: there, one with letters outside
/// ASCII cannot be named, and is chosen by saying nothing only when it is the file's only one.
pub fn locations(station_data: &str, windows: bool) -> Vec<Location> {
    let Some(all) = station_data_of(station_data) else {
        return Vec::new();
    };
    let alone = all.len() == 1;
    let mut found: Vec<Location> = all
        .into_iter()
        .filter_map(|(name, call)| {
            let name = name?.trim().to_string();
            let call = call?.trim().to_ascii_uppercase();
            (!name.is_empty() && !call.is_empty() && call != "[NONE]").then(|| Location {
                choice: match (windows && !name.is_ascii(), alone) {
                    (false, _) => Choice::Named,
                    (true, true) => Choice::Only,
                    (true, false) => Choice::Unnameable,
                },
                name,
                call,
            })
        })
        .collect();
    found.sort_by(|a, b| a.call.cmp(&b.call).then_with(|| a.name.cmp(&b.name)));
    found
}

/// The file is not XML this reader follows.
struct Malformed;

/// One piece of an XML text.
enum Piece<'a> {
    /// `<name …>`, or `<name …/>` when `empty`: the name, and what stands after it in the tag.
    Open {
        name: &'a str,
        attributes: &'a str,
        empty: bool,
    },
    /// `</name>`.
    Close(&'a str),
    /// What stands between tags; `literal` in a CDATA section, where `&` is itself.
    Text { text: &'a str, literal: bool },
}

/// The pieces of an XML text in their order. Comments, processing instructions and declarations
/// are passed over.
struct Pieces<'a> {
    rest: &'a str,
}

impl<'a> Pieces<'a> {
    /// The text is not XML this reader follows: nothing more of it is read.
    fn broken(&mut self) -> Malformed {
        self.rest = "";
        Malformed
    }

    /// The tag that starts `after` its `<`.
    fn tag(&mut self, after: &'a str) -> Result<Piece<'a>, Malformed> {
        // It ends at the first `>` that is not inside a quoted value.
        let mut quote = None;
        let end = after.char_indices().find_map(|(at, c)| {
            match (quote, c) {
                (None, '>') => return Some(at),
                (None, '"' | '\'') => quote = Some(c),
                (Some(open), c) if c == open => quote = None,
                _ => {}
            }
            None
        });
        let Some((inside, rest)) = end.and_then(|end| after.split_at_checked(end)) else {
            return Err(self.broken());
        };
        self.rest = rest.strip_prefix('>').unwrap_or(rest);
        if let Some(name) = inside.strip_prefix('/') {
            return Ok(Piece::Close(name.trim_end()));
        }
        let (inside, empty) = match inside.strip_suffix('/') {
            Some(inside) => (inside, true),
            None => (inside, false),
        };
        let (name, attributes) =
            inside.split_at(inside.find(char::is_whitespace).unwrap_or(inside.len()));
        if name.is_empty() {
            return Err(self.broken());
        }
        Ok(Piece::Open {
            name,
            attributes,
            empty,
        })
    }
}

impl<'a> Iterator for Pieces<'a> {
    type Item = Result<Piece<'a>, Malformed>;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            if self.rest.is_empty() {
                return None;
            }
            let Some(after) = self.rest.strip_prefix('<') else {
                let (text, rest) = self
                    .rest
                    .split_at(self.rest.find('<').unwrap_or(self.rest.len()));
                self.rest = rest;
                return Some(Ok(Piece::Text {
                    text,
                    literal: false,
                }));
            };
            let passed = if let Some(comment) = after.strip_prefix("!--") {
                comment.split_once("-->")
            } else if let Some(section) = after.strip_prefix("![CDATA[") {
                let Some((text, rest)) = section.split_once("]]>") else {
                    return Some(Err(self.broken()));
                };
                self.rest = rest;
                return Some(Ok(Piece::Text {
                    text,
                    literal: true,
                }));
            } else if let Some(instruction) = after.strip_prefix('?') {
                instruction.split_once("?>")
            } else if let Some(declaration) = after.strip_prefix('!') {
                declaration.split_once('>')
            } else {
                return Some(self.tag(after));
            };
            match passed {
                Some((_, rest)) => self.rest = rest,
                None => return Some(Err(self.broken())),
            }
        }
    }
}

/// The value of the attribute `wanted` among a tag's attributes, as written.
fn attribute<'a>(attributes: &'a str, wanted: &str) -> Result<Option<&'a str>, Malformed> {
    let mut found = None;
    let mut rest = attributes.trim_start();
    while !rest.is_empty() {
        let (name, after) = rest.split_once('=').ok_or(Malformed)?;
        let after = after.trim_start();
        let (value, after) = ['"', '\'']
            .into_iter()
            .find_map(|quote| after.strip_prefix(quote)?.split_once(quote))
            .ok_or(Malformed)?;
        if found.is_none() && name.trim_end() == wanted {
            found = Some(value);
        }
        rest = after.trim_start();
    }
    Ok(found)
}

/// A text of the file with its character references put back.
fn unescaped(text: &str) -> Result<String, Malformed> {
    let mut plain = String::with_capacity(text.len());
    let mut rest = text;
    while let Some((before, after)) = rest.split_once('&') {
        plain.push_str(before);
        let (name, after) = after.split_once(';').ok_or(Malformed)?;
        plain.push(match name {
            "amp" => '&',
            "lt" => '<',
            "gt" => '>',
            "quot" => '"',
            "apos" => '\'',
            _ => {
                let code = match name.strip_prefix("#x") {
                    Some(hex) => u32::from_str_radix(hex, 16).ok(),
                    None => name.strip_prefix('#').and_then(|code| code.parse().ok()),
                };
                code.and_then(char::from_u32).ok_or(Malformed)?
            }
        });
        rest = after;
    }
    plain.push_str(rest);
    Ok(plain)
}

/// Every `StationData` of the file, as its name and its callsign where it has them; `None` for a
/// file whose tags do not close one another, or that has no single root.
fn station_data_of(file: &str) -> Option<Vec<(Option<String>, Option<String>)>> {
    let mut found: Vec<(Option<String>, Option<String>)> = Vec::new();
    // The elements open at this point, the root first.
    let mut open: Vec<&str> = Vec::new();
    let mut roots = 0;
    // Inside a `StationData` of the root, and inside the `CALL` of it that is being read.
    let (mut in_station, mut in_call) = (false, false);
    for piece in (Pieces {
        rest: file.trim_start_matches('\u{feff}'),
    }) {
        match piece.ok()? {
            Piece::Open {
                name,
                attributes,
                empty,
            } => {
                match open.len() {
                    0 => roots += 1,
                    1 if name.eq_ignore_ascii_case("StationData") => {
                        let name = match attribute(attributes, "name").ok()? {
                            Some(name) => Some(unescaped(name).ok()?),
                            None => None,
                        };
                        found.push((name, None));
                        in_station = !empty;
                    }
                    2 if in_station && name.eq_ignore_ascii_case("CALL") => {
                        // The first `CALL` is the location's.
                        if let Some((_, call @ None)) = found.last_mut() {
                            *call = Some(String::new());
                            in_call = !empty;
                        }
                    }
                    _ => {}
                }
                if !empty {
                    open.push(name);
                }
            }
            Piece::Close(name) => {
                if open.pop() != Some(name) {
                    return None;
                }
                in_call &= open.len() > 2;
                in_station &= open.len() > 1;
            }
            Piece::Text { text, literal } => {
                if in_call
                    && open.len() == 3
                    && let Some((_, Some(call))) = found.last_mut()
                {
                    if literal {
                        call.push_str(text);
                    } else {
                        call.push_str(&unescaped(text).ok()?);
                    }
                }
            }
        }
    }
    (open.is_empty() && roots == 1).then_some(found)
}

/// What TQSL makes of a contact, asked without sending anything.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Verdict {
    /// Valid and not signed before: an upload sends it.
    New,
    /// Valid, and this TQSL signed it before.
    SignedBefore,
    /// Not something TQSL signs; with its own sentence about why, when it gave one that can be
    /// shown.
    Refused(Option<String>),
}

/// What an upload did with a contact.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Sent {
    Uploaded,
    /// TQSL named it as not signed, against what the test said, or signed nothing of its file.
    Refused(Option<String>),
    /// The upload ended before its file, or without saying what became of it.
    NotReached,
}

/// Why a run of TQSL left nothing to read: the engine's answer where there is no [`Ran`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Unrun {
    /// The wait for TQSL was ended, and TQSL with it.
    Stopped,
    /// TQSL did not finish in [`RUN_LIMIT_SECONDS`] and was ended.
    TimedOut,
    /// TQSL could not be started, or its files not written; with the system's words for why.
    NotStarted(String),
}

/// Why TQSL did not do what it was asked.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Failure {
    /// It did not finish in [`RUN_LIMIT_SECONDS`] and was ended.
    TimedOut,
    /// It could not be started, or its files not written; with the system's words for why.
    NotStarted(String),
    /// It ended with an exit code that is no success ([`Exit::of`] says which); with the last
    /// lines it printed, when they can be shown.
    Ended { code: Option<i32>, said: String },
    /// Its exit code and the file it signed tell different stories, or the file names a contact
    /// TQSL was not given: a TQSL this program does not understand, and nothing is concluded
    /// from it.
    Mismatch,
}

/// What an exit code of TQSL that is no success means: the table behind its "Final Status".
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Exit {
    /// 1: cancelled in TQSL.
    Cancelled,
    /// 2: LoTW rejected the file.
    Rejected,
    /// 3: LoTW answered with something TQSL did not expect.
    UnexpectedAnswer,
    /// 5: an error of TQSL's own, most often the callsign certificate or the Station Location.
    Error,
    /// 6: TQSL could not read the log.
    LogUnreadable,
    /// 7: TQSL could not write its file.
    FileUnwritable,
    /// 8 with no record of the file named: TQSL signed nothing because it did not get to the
    /// records. It ends so for a callsign it has no valid certificate for, an expired one
    /// included, and an upload also while another TQSL is signing a log.
    NotBegun,
    /// 10: the command was not accepted, or names a Station Location TQSL does not have.
    Command,
    /// 11: no connection to LoTW.
    NoConnection,
    /// 13: TQSL is busy, another program is signing a log right now.
    Busy,
    /// Any other code.
    Other(i32),
    /// No code: the system ended TQSL.
    Abnormal,
}

impl Exit {
    pub fn of(code: Option<i32>) -> Exit {
        match code {
            Some(1) => Exit::Cancelled,
            Some(2) => Exit::Rejected,
            Some(3) => Exit::UnexpectedAnswer,
            Some(5) => Exit::Error,
            Some(6) => Exit::LogUnreadable,
            Some(7) => Exit::FileUnwritable,
            Some(8) => Exit::NotBegun,
            Some(10) => Exit::Command,
            Some(11) => Exit::NoConnection,
            Some(13) => Exit::Busy,
            Some(code) => Exit::Other(code),
            None => Exit::Abnormal,
        }
    }
}

/// One contact of a file TQSL is given, by what TQSL writes back about it: the worked callsign,
/// the band, the date and the minute. Not the second: told to ignore seconds, TQSL signs every
/// time with none.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Slot {
    call: String,
    band: String,
    /// `YYYYMMDD`.
    date: String,
    /// `HHMM`.
    minute: String,
}

impl Slot {
    pub(crate) fn of(contact: &Contact) -> Slot {
        Slot {
            call: contact.call.clone(),
            band: contact.band.clone(),
            date: contact.at.adif_date(),
            minute: contact.at.adif_time().chars().take(4).collect(),
        }
    }
}

/// Splits contacts into the files TQSL is given: no more than [`CHUNK`] in each, and no two
/// contacts of one file in one [`Slot`], so that what TQSL writes back about a contact can only
/// be about that one. Each contact comes with its place in `contacts`.
pub(crate) fn files<'a>(contacts: &[&'a Contact]) -> Vec<Vec<(usize, &'a Contact)>> {
    split(contacts, CHUNK)
}

/// [`files`] of `chunk` contacts at most: a contact goes into the first file that has room and
/// does not hold its slot.
///
/// That file is told without looking through the files. A file takes a contact only when every
/// file before it is full or holds the contact's slot, so no file holds more than the one before
/// it, and the full ones are the first. And the files of a slot that are not full follow one
/// another, so its next file is the one after its last, or the first with room when that is
/// further on. Looked for file by file, the places of a hundred thousand contacts of one slot,
/// which are a file each, were minutes of work in which "Stop" stopped nothing.
fn split<'a>(contacts: &[&'a Contact], chunk: usize) -> Vec<Vec<(usize, &'a Contact)>> {
    let mut files: Vec<Vec<(usize, &'a Contact)>> = Vec::new();
    // The file each slot was last put in, and how many files at the front are full.
    let mut last: BTreeMap<Slot, usize> = BTreeMap::new();
    let mut full = 0;
    for (place, contact) in contacts.iter().enumerate() {
        let slot = Slot::of(contact);
        let after = last.get(&slot).map_or(0, |file| file + 1);
        let file = full.max(after);
        match files.get_mut(file) {
            Some(members) => members.push((place, contact)),
            None => files.push(vec![(place, contact)]),
        }
        last.insert(slot, file);
        while files
            .get(full)
            .is_some_and(|members| members.len() >= chunk)
        {
            full += 1;
        }
    }
    files
}

/// The ADIF file TQSL is given: a header on its first line and one record on each line after it,
/// so that a line TQSL names is one record of ours.
fn log_text(adif_version: &str, contacts: &[&Contact]) -> String {
    const PROGRAM: &str = "ft-station";
    let mut text = format!(
        "{PROGRAM} <ADIF_VER:{}>{adif_version}<PROGRAMID:{}>{PROGRAM}<EOH>\n",
        adif_version.len(),
        PROGRAM.len()
    );
    for contact in contacts {
        text.push_str(&contact.record());
        text.push('\n');
    }
    text
}

/// Which contacts a test signing signs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Pass {
    /// `-a compliant`: the valid ones that were not signed before.
    Fresh,
    /// `-a all`: the valid ones, signed before or not.
    Valid,
}

/// One run of TQSL for the engine to make: in a folder of the run's own, with [`LOG`] written
/// there first.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Job {
    /// The arguments, each one argument of the command line. They are never joined into one
    /// text: the name of a Station Location is the value of `-l` whatever it holds.
    pub arguments: Vec<String>,
    /// What [`LOG`] holds.
    pub log: String,
}

impl Job {
    fn new(
        location: &Location,
        action: &str,
        rest: &[&str],
        adif_version: &str,
        contacts: &[&Contact],
    ) -> Job {
        // -d: no question about a date range; -x: batch mode, no window. -f report: the Station
        // Location is used as it is, whatever the operator's TQSL is set to do with the station
        // details of a log. Set to update the location from them, and given no `-l`, it signs
        // with an empty location of its own in place of the operator's one (`apps/tqsl.cpp`,
        // `.empty`).
        let mut arguments: Vec<String> = ["-d", "-x", "-f", "report", "-a", action]
            .map(String::from)
            .to_vec();
        if location.choice != Choice::Only {
            arguments.extend(["-l".to_string(), location.name.clone()]);
        }
        arguments.extend(rest.iter().map(|argument| (*argument).to_string()));
        Job {
            arguments,
            log: log_text(adif_version, contacts),
        }
    }

    /// A test signing: TQSL signs into [`SIGNED`], sends nothing and records nothing.
    pub(crate) fn test_sign(
        location: &Location,
        pass: Pass,
        adif_version: &str,
        contacts: &[&Contact],
    ) -> Job {
        let action = match pass {
            Pass::Fresh => "compliant",
            Pass::Valid => "all",
        };
        let rest = ["-z", "-o", SIGNED, LOG];
        Job::new(location, action, &rest, adif_version, contacts)
    }

    /// The upload: TQSL signs the contacts and sends them to LoTW.
    pub(crate) fn upload(location: &Location, adif_version: &str, contacts: &[&Contact]) -> Job {
        Job::new(location, "compliant", &["-u", LOG], adif_version, contacts)
    }
}

/// How a run of TQSL ended.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Ran {
    /// Its exit code; `None` when the system ended it.
    pub code: Option<i32>,
    /// What it printed on stderr, the first [`MAX_OUTPUT`] bytes of it.
    pub said: Vec<u8>,
    /// What [`SIGNED`] holds after a test signing; nothing when TQSL left no file. The file is
    /// the engine's to remove before each run and after reading it: it is a signed log.
    pub signed: Vec<u8>,
}

/// The contacts in a file TQSL signed, in its order. Each is a `tCONTACT` record:
/// `<CALL:6>DL1ABC <BAND:3>20M <MODE:2>CW <QSO_DATE:10>2026-12-20 <QSO_TIME:9>12:04:00Z` and a
/// signature. The mode there is TQSL's name for it, not ours, and is not looked at.
fn signed(file: &str) -> Vec<Slot> {
    Records::of(Tags::of(file))
        .filter(|record| {
            tags::field(record, "REC_TYPE")
                .is_some_and(|kind| kind.eq_ignore_ascii_case("tCONTACT"))
        })
        .map(|record| {
            let get = |wanted: &str| tags::field(&record, wanted).unwrap_or("");
            let digits =
                |text: &str| -> String { text.chars().filter(char::is_ascii_digit).collect() };
            Slot {
                call: get("CALL").to_ascii_uppercase(),
                band: get("BAND").to_ascii_uppercase(),
                date: digits(get("QSO_DATE")),
                minute: digits(get("QSO_TIME")).chars().take(4).collect(),
            }
        })
        .collect()
}

/// Which of the contacts given are in a signed file. TQSL writes them in the order it read them,
/// so the file is walked once beside the list; `None` if it names something the list does not
/// hold.
fn among(contacts: &[&Contact], signed: &[Slot]) -> Option<Vec<bool>> {
    let slots: Vec<Slot> = contacts.iter().map(|contact| Slot::of(contact)).collect();
    let mut marks = vec![false; contacts.len()];
    let mut next = 0;
    for wanted in signed {
        let found = next + slots.get(next..)?.iter().position(|slot| slot == wanted)?;
        *marks.get_mut(found)? = true;
        next = found + 1;
    }
    Some(marks)
}

/// Which contacts of a file TQSL test signed, in their order.
pub(crate) fn tested(contacts: &[&Contact], ran: &Ran) -> Result<Vec<bool>, Failure> {
    let marks =
        among(contacts, &signed(&String::from_utf8_lossy(&ran.signed))).ok_or(Failure::Mismatch)?;
    // The exit code and the file have to tell one story: 0 is everything signed, 9 some of it,
    // 8 nothing, and then TQSL has removed the file it began.
    let count = marks.iter().filter(|mark| **mark).count();
    match ran.code {
        Some(0) if count == contacts.len() => {}
        Some(9) if count > 0 && count < contacts.len() => {}
        Some(8) if count == 0 && looked_at(contacts, &reasons(&ran.said)) => {}
        Some(8) if count == 0 => return Err(ended(ran)),
        Some(0 | 8 | 9) => return Err(Failure::Mismatch),
        _ => return Err(ended(ran)),
    }
    Ok(marks)
}

/// TQSL ended without doing what it was asked: its exit code and what it said last.
fn ended(ran: &Ran) -> Failure {
    Failure::Ended {
        code: ran.code,
        said: last_words(&ran.said),
    }
}

/// Whether TQSL, having signed nothing of a file, got as far as its records: it names every
/// record it leaves out, so it named one of these, or there was none to name.
fn looked_at(contacts: &[&Contact], named: &BTreeMap<Slot, Option<String>>) -> bool {
    contacts.is_empty()
        || contacts
            .iter()
            .any(|contact| named.contains_key(&Slot::of(contact)))
}

/// What an upload did with each contact of its file, in their order.
///
/// With `-u` the exit code is the upload's: 0 only when LoTW took the file, and only then has
/// TQSL recorded its contacts as sent, also when it left some of them out, which the records it
/// names tell. 8 comes back before anything is sent, for a file TQSL found nothing to sign in:
/// nothing went, and the request goes on. But only where TQSL named a record of the file: an
/// upload that did not get to the records ends with 8 too, for a callsign with no valid
/// certificate and while another TQSL is signing a log, and that is the upload's failure. So is
/// any other code, which says nothing about this file's contacts: 9, some of a file left out,
/// is a test signing's and never an upload's (`UploadLogFile` in `apps/tqsl.cpp`).
pub(crate) fn uploaded(contacts: &[&Contact], ran: &Ran) -> Result<Vec<Sent>, Failure> {
    let refused = reasons(&ran.said);
    let went = match ran.code {
        Some(0) => true,
        Some(8) if looked_at(contacts, &refused) => false,
        _ => return Err(ended(ran)),
    };
    Ok(contacts
        .iter()
        .map(|contact| match refused.get(&Slot::of(contact)) {
            Some(reason) => Sent::Refused(reason.clone()),
            None if went => Sent::Uploaded,
            None => Sent::Refused(None),
        })
        .collect())
}

/// The reason TQSL printed for each record it named; of two blocks for one record the first.
pub(crate) fn reasons(said: &[u8]) -> BTreeMap<Slot, Option<String>> {
    let mut reasons = BTreeMap::new();
    for (slot, reason) in named(said) {
        reasons.entry(slot).or_insert(reason);
    }
    reasons
}

/// The records TQSL named on stderr, each with the line it put above it.
///
/// A record TQSL does not sign is printed as its reason, "on line N", then the record's fields
/// one on a line, `CALL: DL1ABC`, and an empty line. The reason and "on line" are translated;
/// the names of the fields are not, and `CALL` is the first field of every record of ours.
fn named(said: &[u8]) -> Vec<(Slot, Option<String>)> {
    let mut found = Vec::new();
    let mut lines = said
        .split(|byte| *byte == b'\n')
        .map(|line| line.strip_suffix(b"\r").unwrap_or(line));
    let mut above: &[u8] = b"";
    while let Some(line) = lines.next() {
        let Some(call) = line.strip_prefix(b"CALL: ") else {
            if !line.is_empty() {
                above = line;
            }
            continue;
        };
        let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).trim().to_string();
        let (mut band, mut date, mut minute) = (String::new(), String::new(), String::new());
        for field in lines.by_ref() {
            if field.is_empty() {
                break;
            }
            if let Some(value) = field.strip_prefix(b"BAND: ") {
                band = text(value).to_ascii_uppercase();
            } else if let Some(value) = field.strip_prefix(b"QSO_DATE: ") {
                date = text(value);
            } else if let Some(value) = field.strip_prefix(b"TIME_ON: ") {
                minute = text(value).chars().take(4).collect();
            }
        }
        let slot = Slot {
            call: text(call).to_ascii_uppercase(),
            band,
            date,
            minute,
        };
        found.push((slot, reason(above)));
        above = b"";
    }
    found
}

/// TQSL's sentence, if it is one that can be shown: text that is not UTF-8 is TQSL speaking
/// another language in a code page of Windows.
fn reason(line: &[u8]) -> Option<String> {
    let line = std::str::from_utf8(line).ok()?.trim();
    // "… on line 9" counts the lines of a file the operator never sees.
    let line = match line.rsplit_once(" on line ") {
        Some((before, number)) if number.bytes().all(|b| b.is_ascii_digit()) => before.trim_end(),
        _ => line,
    };
    (!line.is_empty() && line.len() <= 300).then(|| line.to_string())
}

/// The last few lines TQSL printed before its final status: why a run failed, in TQSL's words.
fn last_words(said: &[u8]) -> String {
    let Ok(text) = std::str::from_utf8(said) else {
        return String::new();
    };
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|line| {
            !line.is_empty()
                && !line.starts_with("Final Status:")
                && !line.starts_with("TQSL Version ")
        })
        .collect();
    let tail = lines
        .get(lines.len().saturating_sub(3)..)
        .unwrap_or_default()
        .join(" ");
    tail.chars().take(400).collect()
}

#[cfg(test)]
pub(crate) mod tests {
    use proptest::prelude::*;

    use super::super::tags::tests::adif_like;
    use super::super::tests::contact;
    use super::*;

    /// What TQSL 2.8.7 printed for [`odd_log`] with `-a compliant`, and the file it signed.
    const REFUSED: &str = include_str!("../../testdata/lotw/tqsl_refused.txt");
    const SIGNED_FILE: &str = include_str!("../../testdata/lotw/tqsl_signed.tq7");
    /// The same TQSL with `-a all`, over a log of which it had signed two contacts before.
    const SIGNED_BEFORE: &str = include_str!("../../testdata/lotw/tqsl_signed_before.txt");
    /// The same TQSL test signing for a Station Location whose callsign it has no certificate
    /// for.
    pub(crate) const NO_CERTIFICATE: &str =
        include_str!("../../testdata/lotw/tqsl_no_certificate.txt");

    /// The log the fixtures were made from.
    fn odd_log() -> Vec<Contact> {
        vec![
            contact("DL1ABC", "19900101", "120000", "20m", "CW", ""),
            contact("DL1ABC", "20261220", "120000", "20m", "MFSK", ""),
            contact("DL1ABC", "20261220", "120100", "20m", "FT2", ""),
            contact("DL1ABC", "20261220", "120217", "20m", "SSB", ""),
            contact("DL1ABC", "20261220", "120300", "70cm", "NOSUCHMOD", ""),
            contact("DL1ABC", "20261220", "120400", "20m", "CW", ""),
        ]
    }

    fn slot(call: &str, band: &str, date: &str, minute: &str) -> Slot {
        Slot {
            call: call.into(),
            band: band.into(),
            date: date.into(),
            minute: minute.into(),
        }
    }

    pub(crate) fn base() -> Location {
        Location {
            name: "Base".into(),
            call: "UR3PKI".into(),
            choice: Choice::Named,
        }
    }

    /// A file as TQSL signs one, holding these contacts.
    pub(crate) fn tq7(contacts: &[&Contact]) -> String {
        let mut file = String::from(
            "<TQSL_IDENT:56>TQSL V2.8.7 Lib: V2.8.7 Config: V11.36 AllowDupes: false\n\n\
             <Rec_Type:5>tCERT\n<CERT_UID:1>1\n<CERTIFICATE:4>AAAA\n<eor>\n\n\
             <Rec_Type:8>tSTATION\n<STATION_UID:1>1\n<CERT_UID:1>1\n<CALL:6>UR3PKI\n<eor>\n\n",
        );
        for contact in contacts {
            let (date, time) = (contact.at.adif_date(), contact.at.adif_time());
            file.push_str(&format!(
                "<Rec_Type:8>tCONTACT\n<STATION_UID:1>1\n<CALL:{}>{}\n<BAND:{}>{}\n<MODE:4>DATA\n\
                 <QSO_DATE:10>{}-{}-{}\n<QSO_TIME:9>{}:{}:{}Z\n<SIGN_LOTW_V2.0:4:6>AAAA\n<eor>\n\n",
                contact.call.len(),
                contact.call,
                contact.band.len(),
                contact.band,
                &date[..4],
                &date[4..6],
                &date[6..],
                &time[..2],
                &time[2..4],
                &time[4..],
            ));
        }
        file
    }

    /// A record as TQSL prints one it does not sign.
    pub(crate) fn fields(contact: &Contact) -> String {
        format!(
            "CALL: {}\nQSO_DATE: {}\nTIME_ON: {}\nBAND: {}\nMODE: {}\nSTATION_CALLSIGN: {}\n\n",
            contact.call,
            contact.at.adif_date(),
            contact.at.adif_time(),
            contact.band,
            contact.mode,
            contact.station
        )
    }

    /// What TQSL prints about a record it does not sign: its reason, and the record.
    pub(crate) fn block(reason: &str, line: usize, contact: &Contact) -> String {
        format!("{reason} on line {line}\n{}", fields(contact))
    }

    #[test]
    fn the_version_is_read_from_what_tqsl_prints() {
        assert_eq!(
            version_in(b"TQSL Version 2.8.7 [v2.8.7]\n").as_deref(),
            Some("2.8.7")
        );
        assert_eq!(version_in(REFUSED.as_bytes()).as_deref(), Some("2.8.7"));
        assert_eq!(version_in(b"tqsl: command not found"), None);
        assert_eq!(version_in(b"TQSL Version "), None);
        assert_eq!(version_in(b"TQSL Version ..."), None);
        assert_eq!(version_in(b"TQSL Version unknown"), None);
        assert_eq!(
            version_in(b"\xCE\xE1 TQSL Version .2.10.\xFF").as_deref(),
            Some("2.10")
        );
        assert_eq!(
            version_in(b"TQSL Version 1234567.12345678").as_deref(),
            Some("1234567.12345678")
        );
        assert_eq!(version_in(b"TQSL Version 12345678.12345678"), None);
        for (version, fine) in [
            ("2.8", true),
            ("2.8.7", true),
            ("2.10.1", true),
            ("3.0", true),
            ("3", true),
            ("2.7.5", false),
            ("2", false),
            ("1.14", false),
            ("nonsense", false),
            ("", false),
        ] {
            assert_eq!(is_supported(version), fine, "{version}");
        }

        let found = Install::read(b"TQSL Version 2.8.7 [v2.8.7]\n", "", false);
        assert!(found.usable());
        assert_eq!(found.offered_version(), Some("2.8.7"));
        let old = Install::read(b"TQSL Version 2.7.5\n", "", false);
        assert_eq!(old.version.as_deref(), Some("2.7.5"));
        assert!(!old.usable());
        assert_eq!(old.offered_version(), None, "a TQSL that cannot test sign");
        let none = Install::read(b"", "", false);
        assert_eq!((none.usable(), none.offered_version()), (false, None));
        assert_eq!(none, Install::default());
    }

    #[test]
    fn the_install_folder_is_read_from_the_registry_answer() {
        let answer = "\r\nHKEY_LOCAL_MACHINE\\SOFTWARE\\TrustedQSL\r\n    InstallPath    REG_SZ    \
                      C:\\Program Files (x86)\\TrustedQSL\\\r\n\r\n";
        assert_eq!(
            registry_value(answer),
            Some("C:\\Program Files (x86)\\TrustedQSL\\")
        );
        assert_eq!(
            registry_value(
                "ERROR: The system was unable to find the specified registry key or value.\r\n"
            ),
            None
        );
        assert_eq!(
            registry_value("    installpath    REG_SZ    D:\\tqsl"),
            Some("D:\\tqsl")
        );
        assert_eq!(registry_value("    InstallPath    REG_SZ    \r\n"), None);
        assert_eq!(registry_value("    Other    REG_SZ    D:\\tqsl\r\n"), None);
        assert_eq!(
            registry_value("    Other    REG_SZ    D:\\a\r\n    InstallPath    REG_SZ    D:\\b"),
            Some("D:\\b")
        );
        for [.., view] in REGISTRY_QUERIES {
            assert!(view.starts_with("/reg:"));
        }
    }

    #[test]
    fn station_locations_are_read_from_tqsls_file() {
        let file = "\u{feff}<?xml version=\"1.0\" encoding=\"UTF-8\"?>
<!-- TQSL's own -->
<StationDataFile>
  <StationData name=\"Home &amp; shack &#34;A&#x22;\"><CALL>ur3pki</CALL><DXCC>288</DXCC><GRIDSQUARE>KO21fk</GRIDSQUARE></StationData>
  <StationData name = 'Base' other=\"a>b\"><DXCC>288</DXCC><CALL> UR3<![CDATA[PKI]]> </CALL><CALL>EM0KUA</CALL></StationData>
  <StationData name=\".empty\"><CALL>[None]</CALL></StationData>
  <stationdata name=\"Club\"><call>EM0KUA</call></stationdata>
  <StationData name=\"No call yet\"><DXCC>288</DXCC></StationData>
  <Other><CALL>UT7AAA</CALL></Other>
  <StationData name=\"Split\"><CALL>UT6<X>no</X>AAA</CALL></StationData>
  <StationData name=\"Nested\"><MORE><CALL>UT0ABC</CALL></MORE></StationData>
  <StationData name=\"Nothing in it\"/>
  <StationData name=\"An empty call\"><CALL/></StationData>
  <StationData><CALL>UT1AAA</CALL></StationData>
  <StationData name=\"\"><CALL>UT2AAA</CALL></StationData>
  <Other name=\"Not a location\"><CALL>UT3AAA</CALL></Other>
  <StationData id=\"7\" name=\"A &lt;b&gt; &apos;c&apos; &quot;d&quot;\"><CALL>UT4AAA</CALL></StationData>
  <StationData other=\"Not a name\"><CALL>UT5AAA</CALL></StationData>
</StationDataFile>\n";
        let names: Vec<(String, String)> = locations(file, false)
            .into_iter()
            .map(|location| (location.call, location.name))
            .collect();
        assert_eq!(
            names,
            [
                ("EM0KUA".to_string(), "Club".to_string()),
                ("UR3PKI".to_string(), "Base".to_string()),
                ("UR3PKI".to_string(), "Home & shack \"A\"".to_string()),
                ("UT4AAA".to_string(), "A <b> 'c' \"d\"".to_string()),
                ("UT6AAA".to_string(), "Split".to_string()),
            ],
            "a `CALL` outside a location is nobody's, and what a child of a `CALL` holds is no \
             part of the callsign"
        );
        // A file that is not XML this reader follows gives none, and not half of them.
        let good = "<Root><StationData name=\"Base\"><CALL>UR3PKI</CALL></StationData></Root>";
        assert_eq!(locations(good, false).len(), 1);
        for broken in [
            "not xml at all <",
            "",
            "plain words",
            &good.replace("</Root>", ""),
            &good.replace("</Root>", "</Other>"),
            &good.replace("</CALL>", ""),
            &good.replace("<Root>", ""),
            &good.replace("\"Base\"", "\"Base"),
            &good.replace("\"Base\"", "Base"),
            &good.replace("name=\"Base\"", "name"),
            &good.replace("Base", "Ba&se"),
            &good.replace("Base", "Ba&unknown;se"),
            &good.replace("Base", "Ba&#xD800;se"),
            &good.replace("Base", "Ba&#;se"),
            &good.replace("UR3PKI", "UR3&PKI"),
            &good.replace("<CALL>", "<CALL><!-- "),
            &good.replace("<CALL>", "<CALL><![CDATA["),
            &good.replace("<CALL>", "<CALL><?"),
            &good.replace("<CALL>", "<CALL><!"),
            &good.replace("<CALL>", "<CALL>< >"),
            &format!("{good}{good}"),
        ] {
            assert_eq!(locations(broken, false), Vec::new(), "{broken}");
        }
        // What the reader passes over may stand anywhere.
        let padded = good
            .replace("<CALL>", "<!-- <a> --><CALL><?pi <b> ?>")
            .replace("</Root>", "</Root >\n<!-- the end -->");
        assert_eq!(
            locations(&format!("<!DOCTYPE Root>{padded}"), false),
            [base()]
        );
        assert_eq!(
            locations(&good.replace("UR3PKI", "ur3&#80;k&#x49;"), true),
            [base()]
        );
    }

    #[test]
    fn a_location_tqsl_cannot_be_told_by_name_is_used_only_when_it_is_the_only_one() {
        let one = r#"<StationDataFile><StationData name="Дім"><CALL>UR3PKI</CALL></StationData></StationDataFile>"#;
        let two = r#"<StationDataFile>
            <StationData name="Дім"><CALL>UR3PKI</CALL></StationData>
            <StationData name="Home QTH"><CALL>UR3PKI</CALL></StationData>
            <StationData name=".empty"><CALL>[None]</CALL></StationData>
        </StationDataFile>"#;
        let choices = |file, windows| -> Vec<Choice> {
            locations(file, windows)
                .iter()
                .map(|location| location.choice)
                .collect()
        };
        // Windows: TQSL garbles the name on its command line.
        assert_eq!(choices(one, true), [Choice::Only]);
        assert_eq!(choices(two, true), [Choice::Named, Choice::Unnameable]);
        // Elsewhere the name arrives as it was typed.
        assert_eq!(choices(one, false), [Choice::Named]);
        assert_eq!(choices(two, false), [Choice::Named, Choice::Named]);

        let on_windows = Install::read(b"TQSL Version 2.8.7", two, true);
        assert_eq!(
            on_windows
                .location("UR3PKI", " Home QTH ")
                .map(|l| l.choice),
            Some(Choice::Named)
        );
        assert_eq!(
            on_windows.location("UR3PKI", "Дім"),
            None,
            "it cannot be told"
        );
        assert_eq!(on_windows.location("UR3PKI", "Elsewhere"), None);
        assert_eq!(on_windows.location("UT0ABC", "Home QTH"), None);
        let elsewhere = Install::read(b"TQSL Version 2.8.7", two, false);
        assert!(elsewhere.location("UR3PKI", "Дім").is_some());
    }

    #[test]
    fn tqsl_is_given_its_arguments_one_by_one() {
        let log = odd_log();
        let log: Vec<&Contact> = log.iter().collect();
        let named = base();
        assert_eq!(
            Job::test_sign(&named, Pass::Fresh, "3.1.7", &log).arguments,
            [
                "-d",
                "-x",
                "-f",
                "report",
                "-a",
                "compliant",
                "-l",
                "Base",
                "-z",
                "-o",
                "signed.tq7",
                "log.adi"
            ]
        );
        assert_eq!(
            Job::test_sign(&named, Pass::Valid, "3.1.7", &log).arguments,
            [
                "-d",
                "-x",
                "-f",
                "report",
                "-a",
                "all",
                "-l",
                "Base",
                "-z",
                "-o",
                "signed.tq7",
                "log.adi"
            ]
        );
        assert_eq!(
            Job::upload(&named, "3.1.7", &log).arguments,
            [
                "-d",
                "-x",
                "-f",
                "report",
                "-a",
                "compliant",
                "-l",
                "Base",
                "-u",
                "log.adi"
            ]
        );
        // The only location there is, with a name Windows would garble, is not named.
        let only = Location {
            name: "Дім".into(),
            choice: Choice::Only,
            ..base()
        };
        assert_eq!(
            Job::upload(&only, "3.1.7", &log).arguments,
            [
                "-d",
                "-x",
                "-f",
                "report",
                "-a",
                "compliant",
                "-u",
                "log.adi"
            ]
        );
        assert_eq!(
            Job::test_sign(&only, Pass::Fresh, "3.1.7", &log).arguments,
            [
                "-d",
                "-x",
                "-f",
                "report",
                "-a",
                "compliant",
                "-z",
                "-o",
                "signed.tq7",
                "log.adi"
            ]
        );
        // A name is one argument whatever it holds, and stays the value of `-l`.
        let odd = Location {
            name: "-u \"x\" & del".into(),
            ..base()
        };
        let arguments = Job::test_sign(&odd, Pass::Fresh, "3.1.7", &log).arguments;
        assert_eq!(arguments[6..8], ["-l", "-u \"x\" & del"]);
        assert_eq!(arguments.len(), 12);
        assert_eq!(VERSION_ARGUMENTS, ["-v"]);
    }

    #[test]
    fn the_file_for_tqsl_has_one_record_on_a_line() {
        let log = odd_log();
        let job = Job::upload(&base(), "3.1.6", &log.iter().collect::<Vec<_>>());
        let lines: Vec<&str> = job.log.lines().collect();
        assert_eq!(lines.len(), 7);
        assert_eq!(
            lines[0],
            "ft-station <ADIF_VER:5>3.1.6<PROGRAMID:10>ft-station<EOH>"
        );
        assert!(lines[4].starts_with(
            "<CALL:6>DL1ABC<QSO_DATE:8>20261220<TIME_ON:6>120217<BAND:3>20M<MODE:3>SSB"
        ));
        assert!(lines.iter().skip(1).all(|line| line.ends_with("<EOR>")));
        assert!(job.log.ends_with("<EOR>\n"));
        assert_eq!(
            Job::test_sign(&base(), Pass::Valid, "3.1.6", &[]).log,
            "ft-station <ADIF_VER:5>3.1.6<PROGRAMID:10>ft-station<EOH>\n"
        );
    }

    #[test]
    fn no_file_holds_two_contacts_tqsl_could_confuse() {
        let log = [
            contact("SP9XYZ", "20261220", "101510", "20m", "FT8", ""),
            contact("SP9XYZ", "20261220", "101540", "20m", "FT4", ""),
            contact("SP9XYZ", "20261220", "101510", "40m", "FT8", ""),
            contact("SP9XYZ", "20261220", "101559", "20m", "CW", ""),
            contact("SP9XYZ", "20261220", "101600", "20m", "CW", ""),
            contact("SP9XYZ", "20261221", "101500", "20m", "CW", ""),
            contact("SP9XYZA", "20261220", "101500", "20m", "CW", ""),
        ];
        let log: Vec<&Contact> = log.iter().collect();
        let places: Vec<Vec<usize>> = files(&log)
            .iter()
            .map(|file| file.iter().map(|(place, _)| *place).collect())
            .collect();
        assert_eq!(places, [vec![0, 2, 4, 5, 6], vec![1], vec![3]]);
        for file in files(&log) {
            for (place, contact) in file {
                assert!(std::ptr::eq(contact, log[place]));
            }
        }
        assert_eq!(files(&[]), Vec::<Vec<(usize, &Contact)>>::new());
    }

    /// The first file with room that does not hold the contact's slot, found by looking through
    /// the files for each contact: what [`split`] has to give.
    fn first_fit(slots: &[u8], chunk: usize) -> Vec<Vec<usize>> {
        let mut files: Vec<Vec<usize>> = Vec::new();
        for (place, slot) in slots.iter().enumerate() {
            let free = files
                .iter_mut()
                .find(|file| file.len() < chunk && file.iter().all(|other| slots[*other] != *slot));
            match free {
                Some(file) => file.push(place),
                None => files.push(vec![place]),
            }
        }
        files
    }

    #[test]
    fn contacts_of_one_slot_are_a_file_each_however_many_they_are() {
        // As many as a request may hold, all with one station on one band in one minute. Looked
        // for file by file, their places were minutes of work in which "Stop" stopped nothing.
        let one = contact("SP9XYZ", "20261220", "101500", "20m", "FT8", "");
        let log = vec![one; super::super::MAX_RECORDS];
        let log: Vec<&Contact> = log.iter().collect();
        let files = files(&log);
        assert_eq!(files.len(), log.len());
        for (place, file) in files.iter().enumerate() {
            assert_eq!(file.len(), 1);
            assert_eq!(file[0].0, place);
        }
    }

    #[test]
    fn a_file_for_tqsl_holds_no_more_than_it_takes() {
        let one = contact("SP9XYZ", "20261220", "101500", "20m", "FT8", "");
        let minutes = i64::try_from(CHUNK).unwrap();
        let log: Vec<Contact> = (0..=minutes)
            .map(|n| Contact {
                at: crate::adif::UtcTime::from_unix(one.at.to_unix() + 60 * n),
                ..one.clone()
            })
            .collect();
        let sizes: Vec<usize> = files(&log.iter().collect::<Vec<_>>())
            .iter()
            .map(Vec::len)
            .collect();
        assert_eq!(sizes, [CHUNK, 1]);
    }

    #[test]
    fn a_signed_file_says_which_contacts_tqsl_signed() {
        let log = odd_log();
        let log: Vec<&Contact> = log.iter().collect();
        let signed = signed(SIGNED_FILE);
        assert_eq!(
            signed,
            [
                slot("DL1ABC", "20M", "20261220", "1200"),
                slot("DL1ABC", "20M", "20261220", "1202"),
                slot("DL1ABC", "20M", "20261220", "1204"),
            ]
        );
        assert_eq!(
            among(&log, &signed),
            Some(vec![false, true, false, true, false, true])
        );
        // A file that names a contact TQSL was not given is not believed, nor one that names
        // them in another order than TQSL read them, or one of them twice.
        assert_eq!(
            among(&log, &[slot("SP9XYZ", "20M", "20261220", "1200")]),
            None
        );
        let backwards: Vec<Slot> = signed.iter().rev().cloned().collect();
        assert_eq!(among(&log, &backwards), None);
        assert_eq!(among(&log, &[signed[2].clone(), signed[2].clone()]), None);
        assert_eq!(among(&log, &[]), Some(vec![false; 6]));
        assert_eq!(among(&[], &[]), Some(Vec::new()));
        assert_eq!(among(&[], &signed), None);
        // The file TQSL writes is read as the one written here for the tests.
        assert_eq!(self::signed(&tq7(&[log[1], log[3], log[5]])), signed);
        assert_eq!(self::signed(&tq7(&[])), []);
    }

    #[test]
    fn the_exit_code_and_the_signed_file_have_to_tell_one_story() {
        let log = odd_log();
        let log: Vec<&Contact> = log.iter().collect();
        let ran = |code, signed: &str| Ran {
            code,
            said: REFUSED.into(),
            signed: signed.into(),
        };
        let all = tq7(&log);
        let some = SIGNED_FILE;
        // As TQSL 2.8.7 ended over this log: three of six signed, and it said 9.
        assert_eq!(
            tested(&log, &ran(Some(9), some)),
            Ok(vec![false, true, false, true, false, true])
        );
        assert_eq!(tested(&log, &ran(Some(0), &all)), Ok(vec![true; 6]));
        assert_eq!(tested(&log, &ran(Some(8), "")), Ok(vec![false; 6]));
        for (code, file) in [
            (0, some),
            (0, ""),
            (9, all.as_str()),
            (9, ""),
            (8, some),
            (8, all.as_str()),
        ] {
            assert_eq!(
                tested(&log, &ran(Some(code), file)),
                Err(Failure::Mismatch),
                "{code}"
            );
        }
        // Any other ending is TQSL's failure, with what it said last.
        let said = "C:\\Users\\User\\labtest\\lotw\\k.adi: wrote 3 records to \
                    C:\\Users\\User\\labtest\\lotw\\A.tq7 Note: TQSL has not recorded signing \
                    these QSOs. You can submit this log file to LoTW or discard it.";
        for code in [Some(5), Some(1), Some(-1), None] {
            assert_eq!(
                tested(&log, &ran(code, "")),
                Err(Failure::Ended {
                    code,
                    said: format!("STATION_CALLSIGN: UR3PKI {said}"),
                })
            );
        }
        // A file that names what TQSL was not given is believed in nothing, whatever the code.
        let other = contact("SP9XYZ", "20261220", "120000", "20m", "CW", "");
        for code in [Some(0), Some(9), Some(5)] {
            assert_eq!(
                tested(&log, &ran(code, &tq7(&[&other]))),
                Err(Failure::Mismatch)
            );
        }
        // A file that is no text at all holds no contact.
        let binary = Ran {
            code: Some(8),
            said: REFUSED.into(),
            signed: vec![0x1f, 0x8b, 0xff, 0x00],
        };
        assert_eq!(tested(&log, &binary), Ok(vec![false; 6]));
    }

    #[test]
    fn nothing_signed_and_no_record_named_is_tqsl_not_getting_to_the_records() {
        let log = odd_log();
        let log: Vec<&Contact> = log.iter().collect();
        let ran = |said: &[u8]| Ran {
            code: Some(8),
            said: said.to_vec(),
            signed: Vec::new(),
        };
        let ended = |said: &str| Failure::Ended {
            code: Some(8),
            said: said.into(),
        };
        // TQSL 2.8.7 for a callsign it has no valid certificate for: the same 8 as over a log
        // of which it signs nothing, and not a word about a record. None of them was refused.
        let why = "There are no valid callsign certificates for callsign UR0TST in entity -NONE-. \
                   Signing aborted.";
        assert_eq!(
            tested(&log, &ran(NO_CERTIFICATE.as_bytes())),
            Err(ended(&format!("{why} No records output")))
        );
        // An upload ends the same way, by TQSL's source: also while another TQSL is signing a
        // log, which a test signing says with a code of its own.
        let upload = NO_CERTIFICATE.replace("No records output", "No QSOs to upload");
        assert_eq!(
            uploaded(&log, &ran(upload.as_bytes())),
            Err(ended(&format!("{why} No QSOs to upload")))
        );
        let busy = b"Signing using Callsign UR3PKI, DXCC Entity UKRAINE\n\nNo QSOs to upload\n";
        assert_eq!(
            uploaded(&log, &ran(busy)),
            Err(ended(
                "Signing using Callsign UR3PKI, DXCC Entity UKRAINE No QSOs to upload"
            ))
        );
        // A record named has to be one of the file's.
        let other = contact("SP9XYZ", "20261220", "120000", "20m", "CW", "");
        let stranger = block("Invalid MODE (FT2)", 2, &other);
        assert!(matches!(
            tested(&log, &ran(stranger.as_bytes())),
            Err(Failure::Ended { code: Some(8), .. })
        ));
        assert!(matches!(
            uploaded(&log, &ran(stranger.as_bytes())),
            Err(Failure::Ended { code: Some(8), .. })
        ));
        // One of them named is TQSL having read the file: nothing of it is signed, as TQSL says.
        let one = block("Invalid MODE (FT2)", 4, log[2]);
        assert_eq!(tested(&log, &ran(one.as_bytes())), Ok(vec![false; 6]));
        let sent = uploaded(&log, &ran(one.as_bytes())).unwrap();
        assert_eq!(sent[2], Sent::Refused(Some("Invalid MODE (FT2)".into())));
        assert_eq!(sent[0], Sent::Refused(None));
        // A file with nothing in it has nothing to name.
        assert_eq!(tested(&[], &ran(b"")), Ok(Vec::new()));
        assert_eq!(uploaded(&[], &ran(b"")), Ok(Vec::new()));
    }

    #[test]
    fn an_upload_says_what_went() {
        let log = odd_log();
        let log: Vec<&Contact> = log.iter().collect();
        let ran = |code, said: &[u8]| Ran {
            code,
            said: said.to_vec(),
            signed: Vec::new(),
        };
        // LoTW took the file.
        assert_eq!(
            uploaded(&log, &ran(Some(0), b"")),
            Ok(vec![Sent::Uploaded; 6])
        );
        // TQSL left two records out of it, against what the test said: those did not go. The
        // reason for the second is in a language of its own, and is not shown.
        let mut left_out = block("Invalid MODE (FT2)", 4, log[2]).into_bytes();
        left_out.extend_from_slice(b"\xCE\xE1\xED\xE0 6\n");
        left_out.extend_from_slice(fields(log[4]).as_bytes());
        assert_eq!(
            uploaded(&log, &ran(Some(0), &left_out)),
            Ok(vec![
                Sent::Uploaded,
                Sent::Uploaded,
                Sent::Refused(Some("Invalid MODE (FT2)".into())),
                Sent::Uploaded,
                Sent::Refused(None),
                Sent::Uploaded,
            ])
        );
        // 8 comes back before anything is sent: nothing of this file went, and the request goes
        // on.
        let sent = uploaded(&log, &ran(Some(8), &left_out)).unwrap();
        assert_eq!(sent[0], Sent::Refused(None));
        assert_eq!(sent[2], Sent::Refused(Some("Invalid MODE (FT2)".into())));
        assert!(!sent.contains(&Sent::Uploaded));
        // Anything else ends the upload with nothing said about this file's contacts: 9, which
        // a test signing ends with over a file it signs some of, is no ending of an upload.
        for code in [Some(2), Some(11), Some(1), Some(9), None] {
            assert_eq!(
                uploaded(&log, &ran(code, b"Something went wrong\n")),
                Err(Failure::Ended {
                    code,
                    said: "Something went wrong".into()
                })
            );
        }
        assert_eq!(uploaded(&[], &ran(Some(0), b"")), Ok(Vec::new()));
    }

    #[test]
    fn an_exit_code_has_its_meaning() {
        assert_eq!(Exit::of(Some(1)), Exit::Cancelled);
        assert_eq!(Exit::of(Some(2)), Exit::Rejected);
        assert_eq!(Exit::of(Some(3)), Exit::UnexpectedAnswer);
        assert_eq!(Exit::of(Some(4)), Exit::Other(4));
        assert_eq!(Exit::of(Some(5)), Exit::Error);
        assert_eq!(Exit::of(Some(6)), Exit::LogUnreadable);
        assert_eq!(Exit::of(Some(7)), Exit::FileUnwritable);
        assert_eq!(Exit::of(Some(8)), Exit::NotBegun);
        assert_eq!(Exit::of(Some(9)), Exit::Other(9));
        assert_eq!(Exit::of(Some(10)), Exit::Command);
        assert_eq!(Exit::of(Some(11)), Exit::NoConnection);
        assert_eq!(Exit::of(Some(13)), Exit::Busy);
        assert_eq!(Exit::of(Some(-1)), Exit::Other(-1));
        assert_eq!(Exit::of(None), Exit::Abnormal);
    }

    #[test]
    fn the_records_tqsl_names_are_read_by_shape_and_keep_its_reason() {
        let got = named(REFUSED.as_bytes());
        assert_eq!(
            got,
            [
                (
                    slot("DL1ABC", "20M", "19900101", "1200"),
                    Some(
                        "QSO date is not within the date range specified on your Callsign \
                         Certificate"
                            .to_string()
                    )
                ),
                (
                    slot("DL1ABC", "20M", "20261220", "1201"),
                    Some("Invalid MODE (FT2)".to_string())
                ),
                (
                    slot("DL1ABC", "70CM", "20261220", "1203"),
                    Some("Invalid MODE (NOSUCHMOD)".to_string())
                ),
            ]
        );
        // Each record named is a contact of the log, by the same four fields.
        let log = odd_log();
        let slots: Vec<Slot> = log.iter().map(Slot::of).collect();
        assert_eq!(
            got.iter()
                .map(|(slot, _)| slots.iter().position(|of| of == slot))
                .collect::<Vec<_>>(),
            [Some(0), Some(2), Some(4)]
        );
        assert_eq!(
            reasons(REFUSED.as_bytes())
                .get(&slots[2])
                .cloned()
                .flatten()
                .as_deref(),
            Some("Invalid MODE (FT2)")
        );
        // Windows ends its lines otherwise.
        assert_eq!(named(REFUSED.replace('\n', "\r\n").as_bytes()), got);
        assert_eq!(named(b""), []);
    }

    #[test]
    fn records_signed_before_are_named_once_though_tqsl_starts_over() {
        // `-a all`: TQSL names what was signed before, then signs everything again with them
        // allowed.
        let got = named(SIGNED_BEFORE.as_bytes());
        assert_eq!(
            got,
            [
                (
                    slot("SP9XYZ", "80M", "20261218", "2016"),
                    Some("Previously Signed QSO detected".to_string())
                ),
                (
                    slot("OK1DEF", "80M", "20261218", "2023"),
                    Some("Previously Signed QSO detected".to_string())
                ),
            ]
        );
    }

    #[test]
    fn a_reason_in_another_language_is_found_all_the_same() {
        // TQSL in another language on Windows: the sentence is in code page 1251, the record
        // under it is not translated.
        let mut said = b"TQSL Version 2.8.7 [v2.8.7]\r\n\r\n".to_vec();
        said.extend_from_slice(
            b"\xCE\xE1\xED\xE0\xF0\xF3\xE6\xE5\xED\xEE \xF0\xE0\xED\xE5\xE5 7\r\n",
        );
        said.extend_from_slice(
            b"CALL: SP9XYZ\r\nQSO_DATE: 20261220\r\nTIME_ON: 101500\r\nBAND: 20m\r\nMODE: CW\r\n\r\n",
        );
        said.extend_from_slice(
            "Bereits hochgeladene QSO gefunden in Zeile 8\nCALL: dl1abc\nQSO_DATE: 20261221\n\
             TIME_ON: 0915\nBAND: 40M\n\n"
                .as_bytes(),
        );
        // A record with nothing above it, at the very end and not closed by an empty line.
        said.extend_from_slice(b"CALL: OK1DEF\nBAND: 20M");
        let got = named(&said);
        assert_eq!(
            got,
            [
                (slot("SP9XYZ", "20M", "20261220", "1015"), None),
                (
                    slot("DL1ABC", "40M", "20261221", "0915"),
                    Some("Bereits hochgeladene QSO gefunden in Zeile 8".to_string())
                ),
                (slot("OK1DEF", "20M", "", ""), None),
            ]
        );
        // Of two blocks for one record the first counts.
        let again = contact("SP9XYZ", "20261220", "101500", "20m", "CW", "");
        let twice = block("First", 2, &again) + &block("Second", 2, &again);
        let reasons = reasons(twice.as_bytes());
        assert_eq!(reasons.len(), 1);
        assert_eq!(
            reasons.values().next().cloned().flatten().as_deref(),
            Some("First")
        );
    }

    #[test]
    fn a_reason_is_shown_only_when_it_can_be() {
        assert_eq!(
            reason(b"  Invalid MODE (FT2) on line 4 "),
            Some("Invalid MODE (FT2)".into())
        );
        assert_eq!(reason(b"on line 4"), Some("on line 4".into()));
        assert_eq!(reason(b"Two blanks  on line 4"), Some("Two blanks".into()));
        assert_eq!(
            reason(b"Kept on line four"),
            Some("Kept on line four".into())
        );
        assert_eq!(reason(b"Kept on line 12a"), Some("Kept on line 12a".into()));
        assert_eq!(
            reason(b"Both on line 3 on line 12"),
            Some("Both on line 3".into())
        );
        assert_eq!(reason(b""), None);
        assert_eq!(reason(b"\xCE\xE1 on line 4"), None);
        assert_eq!(reason("x".repeat(300).as_bytes()), Some("x".repeat(300)));
        assert_eq!(reason("x".repeat(301).as_bytes()), None);
        assert_eq!(
            reason(format!("{} on line 7", "x".repeat(300)).as_bytes()),
            Some("x".repeat(300))
        );
    }

    #[test]
    fn what_tqsl_said_last_is_kept_for_a_failure() {
        let said = b"TQSL Version 2.8.7 [v2.8.7]\nSigning using Callsign UR3PKI, DXCC Entity UKRAINE\n\n\
            log.adi: Unable to upload - either your Internet connection is down or LoTW is unreachable.\n\
            Please try uploading the Log later.\nFinal Status: LoTW Connection Failed(11)\r\n";
        assert_eq!(
            last_words(said),
            "Signing using Callsign UR3PKI, DXCC Entity UKRAINE log.adi: Unable to upload - either \
             your Internet connection is down or LoTW is unreachable. Please try uploading the Log \
             later."
        );
        assert_eq!(last_words(b"\xCE\xE1\xED\xE0\n"), "");
        assert_eq!(last_words(b""), "");
        assert_eq!(last_words(b"one\n two \n"), "one two");
        assert_eq!(last_words(b"1\n2\n3\n4\n"), "2 3 4");
        assert_eq!(last_words(b"  Final Status: x\nTQSL Version 2.8.7\n"), "");
        let long = "ж".repeat(250);
        assert_eq!(
            last_words(format!("{long}\n{long}\n").as_bytes())
                .chars()
                .count(),
            400
        );
    }

    /// Something like what TQSL prints.
    fn said_like() -> impl Strategy<Value = Vec<u8>> {
        let line = prop_oneof![
            "(CALL|BAND|QSO_DATE|TIME_ON|MODE): [A-Za-z0-9/]{0,8}".prop_map(String::into_bytes),
            "[A-Za-z ]{0,20}( on line [0-9a-z]{0,3})?".prop_map(String::into_bytes),
            Just(Vec::new()),
            Just(b"Final Status: Success(0)".to_vec()),
            Just(b"TQSL Version 2.8.7 [v2.8.7]".to_vec()),
            prop::collection::vec(any::<u8>(), 0..24),
            "\\PC{0,12}".prop_map(String::into_bytes),
        ];
        prop::collection::vec(
            (line, prop_oneof![Just("\n"), Just("\r\n"), Just("")]),
            0..24,
        )
        .prop_map(|lines| {
            lines
                .into_iter()
                .flat_map(|(mut line, end)| {
                    line.extend_from_slice(end.as_bytes());
                    line
                })
                .collect()
        })
    }

    /// Something like TQSL's file of Station Locations.
    fn station_data_like() -> impl Strategy<Value = String> {
        let piece = prop_oneof![
            Just("<StationDataFile>".to_string()),
            Just("</StationDataFile>".to_string()),
            "<StationData( name ?= ?[\"'][A-Za-zіж &;#x0-9]{0,8}[\"'])?/?>",
            Just("</StationData>".to_string()),
            Just("<CALL>".to_string()),
            Just("</CALL>".to_string()),
            "[A-Za-z0-9/\\[\\] ]{0,8}",
            "&(amp|lt|gt|quot|apos|#[0-9]{1,8}|#x[0-9A-Fa-f]{1,8}|[a-z]{0,4});?",
            Just("<!--".to_string()),
            Just("-->".to_string()),
            Just("<![CDATA[".to_string()),
            Just("]]>".to_string()),
            Just("<?xml version=\"1.0\"?>".to_string()),
            "</?[A-Za-z]{0,6}/?>",
            "\\PC{0,8}",
            "[<>/!?\"'= &;\\[\\]-]{0,6}",
        ];
        prop::collection::vec(piece, 0..24).prop_map(|pieces| pieces.concat())
    }

    proptest! {
        /// The files are what looking through them for each contact gives: a contact is in the
        /// first file that has room and does not hold its slot.
        #[test]
        fn a_contact_goes_into_the_first_file_it_fits(
            slots in prop::collection::vec(0u8..6, 0..60),
            chunk in 1usize..6,
        ) {
            let one = contact("SP9XYZ", "20261220", "101500", "20m", "FT8", "");
            let log: Vec<Contact> = slots
                .iter()
                .map(|slot| Contact {
                    at: crate::adif::UtcTime::from_unix(one.at.to_unix() + 60 * i64::from(*slot)),
                    ..one.clone()
                })
                .collect();
            let log: Vec<&Contact> = log.iter().collect();
            let places: Vec<Vec<usize>> = split(&log, chunk)
                .iter()
                .map(|file| file.iter().map(|(place, _)| *place).collect())
                .collect();
            prop_assert_eq!(places, first_fit(&slots, chunk));
        }

        /// Whatever a signed file holds, it is read; and what is concluded from a run of TQSL
        /// speaks of every contact given, or of none.
        #[test]
        fn any_signed_file_is_read(
            file in prop_oneof![adif_like(), "\\PC{0,64}"],
            bytes in prop::collection::vec(any::<u8>(), 0..64),
            said in said_like(),
            code in prop_oneof![Just(None), (-2i32..16).prop_map(Some)],
            given in 0usize..4,
        ) {
            let log = odd_log();
            let log: Vec<&Contact> = log.iter().take(given).collect();
            for slot in signed(&file) {
                prop_assert!(slot.minute.len() <= 4);
                prop_assert!(slot.date.bytes().all(|b| b.is_ascii_digit()));
            }
            for signed in [file.into_bytes(), bytes] {
                let ran = Ran { code, said: said.clone(), signed };
                match tested(&log, &ran) {
                    Ok(marks) => {
                        prop_assert_eq!(marks.len(), log.len());
                        prop_assert!(matches!(code, Some(0 | 8 | 9)));
                    }
                    Err(Failure::Ended { code: ended, said }) => {
                        prop_assert_eq!(ended, code);
                        prop_assert!(said.chars().count() <= 400);
                    }
                    Err(failure) => prop_assert_eq!(failure, Failure::Mismatch),
                }
                if let Ok(sent) = uploaded(&log, &ran) {
                    prop_assert_eq!(sent.len(), log.len());
                    prop_assert!(!sent.contains(&Sent::NotReached));
                }
            }
        }

        /// Whatever TQSL prints, the records it names are read, and a reason is one that can
        /// be shown.
        #[test]
        fn anything_tqsl_prints_is_read(said in said_like()) {
            let named = named(&said);
            for (slot, reason) in &named {
                prop_assert!(slot.minute.chars().count() <= 4);
                if let Some(reason) = reason {
                    prop_assert!(!reason.is_empty() && reason.len() <= 300);
                    prop_assert_eq!(reason.trim(), reason);
                }
            }
            prop_assert!(reasons(&said).len() <= named.len());
            let last = last_words(&said);
            prop_assert!(last.chars().count() <= 400);
            prop_assert!(!last.contains('\n'));
        }

        /// Whatever `tqsl -v` prints, a version read from it is one.
        #[test]
        fn any_answer_about_the_version_is_read(
            said in prop_oneof![
                said_like(),
                "\\PC{0,8}TQSL Version [0-9.]{0,20}\\PC{0,8}".prop_map(String::into_bytes),
            ],
        ) {
            if let Some(version) = version_in(&said) {
                prop_assert!(!version.is_empty() && version.len() <= 16);
                prop_assert!(version.bytes().all(|b| b.is_ascii_digit() || b == b'.'));
                prop_assert!(version.starts_with(|c: char| c.is_ascii_digit()));
                prop_assert!(version.ends_with(|c: char| c.is_ascii_digit()));
                let _ = is_supported(&version);
            }
            let found = Install::read(&said, "", true);
            prop_assert_eq!(found.offered_version().is_some(), found.usable());
        }

        /// Whatever `reg query` prints, a folder read from it is a line's end.
        #[test]
        fn any_answer_of_the_registry_is_read(
            output in prop_oneof![
                "\\PC{0,40}",
                "([ \t]{0,4}(InstallPath|installpath|Other)?[ \t]{0,4}(REG_SZ|REG_DWORD)?[ \t]{0,4}[A-Za-z:\\\\ ]{0,12}\r?\n){0,4}",
            ],
        ) {
            if let Some(folder) = registry_value(&output) {
                prop_assert!(!folder.is_empty() && folder.trim() == folder);
                prop_assert!(output.contains(folder));
            }
        }

        /// Whatever `station_data` holds, the locations read from it are ones TQSL could have.
        #[test]
        fn any_station_data_is_read(
            file in prop_oneof![station_data_like(), "\\PC{0,48}"],
            windows in any::<bool>(),
        ) {
            let found = locations(&file, windows);
            for location in &found {
                prop_assert!(!location.name.is_empty() && location.name.trim() == location.name);
                prop_assert!(!location.call.is_empty() && location.call != "[NONE]");
                prop_assert_eq!(&location.call.to_ascii_uppercase(), &location.call);
                prop_assert!(windows || location.choice == Choice::Named);
                prop_assert!(
                    location.name.is_ascii() || location.choice != Choice::Named || !windows
                );
            }
            let sorted = found
                .windows(2)
                .all(|pair| (&pair[0].call, &pair[0].name) <= (&pair[1].call, &pair[1].name));
            prop_assert!(sorted);
            // The same file names the same locations on any system: only the choice differs.
            let elsewhere = locations(&file, !windows);
            prop_assert_eq!(found.len(), elsewhere.len());
        }
    }
}
