// SPDX-License-Identifier: GPL-3.0-only
//! Algorithm from UaHam Bridge `src/lotw/mod.rs` (MIT).
//!
//! A request worked through to its one answer.
//!
//! [`perform`] is the whole of it, from the frame a page sent to what goes back. Everything that
//! reaches outside the program is behind [`Outside`]: LoTW, TQSL, the operator, the page, the
//! clock. The engine is that trait, and the order things happen in is this function's alone:
//!
//! - nothing is uploaded before the operator said yes, unless they said earlier that a small
//!   batch of this callsign goes unasked and the comparison with LoTW gave no reason to ask;
//! - nothing is uploaded in a test run;
//! - nothing is signed for a callsign that is not ticked on the LoTW tab, or whose Station
//!   Location TQSL cannot be told to use;
//! - "Stop" always stops: it is looked at before every run of TQSL, and every wait is told what
//!   may end it;
//! - the page going away ends a request until the operator has answered, and no longer after:
//!   an upload is better finished than cut;
//! - an answer is this request's only when it names it;
//! - a run of TQSL whose exit code and signed file tell different stories ends the request with
//!   nothing sent.
//!
//! What the program's own interfaces show of a request travels as data: where it has got to, the
//! [`Question`], and at the end a [`Summary`]. Sentences are made only for the page.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use super::page::{self, Lang, QsoResult, QsoState, ResultFrame, Stage, Status};
use super::report::{self, Found, Report};
use super::tqsl::{self, Job, Location, Pass, Sent, Slot, Verdict};
use super::{Contact, Flaw, Item, Login, Request, Station, Sync, Unreadable, iso, unix};
use crate::adif::UtcTime;

/// A batch this small goes unasked, once the operator said so for its callsign.
pub const QUIET_BATCH: usize = 100;

/// How many of the contacts LoTW may hold otherwise a question shows.
pub const NEAR_SHOWN: usize = 5;

/// How requests are run: the engine's settings, as far as a request needs them.
#[derive(Clone, Copy, Debug)]
pub struct Setup<'a> {
    /// The language of the sentences the page gets.
    pub lang: Lang,
    /// The callsigns of the LoTW tab: nothing is signed for one that is not among them.
    pub stations: &'a [Station],
    pub login: Login,
    /// Do everything but send.
    pub test_only: bool,
}

/// What may end a wait.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wait {
    /// Nothing has gone to LoTW yet: "Stop" ends the wait, and so does the page going away, for
    /// nobody is left to hear the answer.
    BeforeSending,
    /// TQSL is sending: only "Stop" ends it.
    Sending,
}

/// Whether a wait of this kind is over: the request was stopped, or its page has gone while
/// that still ends it. The engine looks at this while it waits, some ten times a second, and
/// the walk looks at it between its steps.
pub fn halted(outside: &dyn Outside, wait: Wait) -> bool {
    outside.stopped() || (wait == Wait::BeforeSending && outside.page_gone())
}

/// Everything a request needs from outside the program. The engine is this, and the tests stand
/// in for it.
///
/// A call that waits is told what may end the wait, and looks at [`halted`] while it does.
pub trait Outside {
    /// Whether the operator stopped the request.
    fn stopped(&self) -> bool;

    /// Whether the page that asked has gone.
    fn page_gone(&self) -> bool;

    /// This moment.
    fn now(&self) -> UtcTime;

    /// TQSL as it is on this computer now, looked for anew: it may have been updated, or a
    /// Station Location renamed, since the program started.
    fn tqsl(&mut self) -> tqsl::Install;

    /// Asks LoTW what it holds for a callsign over these days, with the saved login
    /// ([`report::Query::held`]), and gives its answer as it came. Called only with
    /// [`Login::Ready`].
    fn report(&mut self, days: &report::Days, wait: Wait) -> Result<String, report::Unfetched>;

    /// Runs TQSL to test sign: nothing is sent.
    fn test_sign(&mut self, job: &Job, wait: Wait) -> Result<tqsl::Ran, tqsl::Unrun>;

    /// Runs TQSL to sign and send to LoTW.
    fn upload(&mut self, job: &Job, wait: Wait) -> Result<tqsl::Ran, tqsl::Unrun>;

    /// Says where the request is: to the program's interfaces, and to the page that asked.
    fn progress(&mut self, stage: Stage, done: usize, total: usize);

    /// Puts the question to the operator and waits for an answer, however long that takes;
    /// `None` when the wait was ended.
    fn ask(&mut self, question: &Question, wait: Wait) -> Option<Reply>;
}

/// What the operator is asked before anything is sent.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Question {
    /// The request's id: an answer names the question it answers.
    pub request: String,
    pub station: String,
    /// The Station Location of TQSL the contacts are signed with.
    pub location: String,
    /// Contacts TQSL will sign and send.
    pub count: usize,
    /// The earliest and the latest of them: the interfaces show their days.
    #[serde(with = "unix")]
    pub first: UtcTime,
    #[serde(with = "unix")]
    pub last: UtcTime,
    /// Mode and how many, most first.
    pub modes: Vec<(String, usize)>,
    /// LoTW holds them already and they are not sent; `other_time` of them it holds under
    /// another time.
    pub in_lotw: usize,
    pub other_time: usize,
    /// This TQSL signed them before: not sent again.
    pub signed_before: usize,
    /// Refused by this program or by TQSL.
    pub refused: usize,
    /// Of `count`: contacts with stations LoTW holds another record of within a day, one that
    /// is no contact of the request's: on another band, in another mode, or at a time further
    /// off than counts as the same contact. Should one be the same contact after all, it goes
    /// as a second record, and nothing leaves LoTW. With the first [`NEAR_SHOWN`] of them, to
    /// look at.
    pub near: usize,
    pub near_shown: Vec<Near>,
    pub compared: Compared,
    /// Nothing will be sent: the run stops where TQSL would send.
    pub test_only: bool,
}

/// A contact LoTW does not have, beside the record with the same station that it does have and
/// that answered for no contact.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Near {
    pub call: String,
    /// As the request has it.
    pub logged: Seen,
    /// As LoTW has the other record.
    pub held: Seen,
}

/// As much of a contact as a question shows.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Seen {
    pub band: String,
    pub mode: String,
    #[serde(with = "unix")]
    pub at: UtcTime,
}

/// Whether the request could be compared with what LoTW holds.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Compared {
    /// No login is saved: there is nothing to compare with, and everything this TQSL has not
    /// signed before goes.
    NoLogin,
    Yes,
    /// LoTW answered with an empty list, though the site has contacts of these days as sent
    /// before: a login of another account than the callsign's is answered so.
    NothingHeld,
    /// LoTW did not answer, refused the login, or the password of the saved login is not to be
    /// had.
    Failed(report::Failure),
}

/// The operator's answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Answer {
    Send {
        /// Do not ask for this callsign again while the batch is small. The engine keeps it in
        /// the settings; the request under way does not look at it.
        quiet: bool,
    },
    Cancel,
}

/// An answer with the question it answers.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reply {
    /// The id of the request whose question was answered.
    pub request: String,
    pub answer: Answer,
}

/// What a comparison that did not go as it should leaves to be said at the end of a request
/// that went well otherwise. The operator may not have been asked anything.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Note {
    Failed(report::Failure),
    /// [`Compared::NothingHeld`].
    NothingHeld,
}

/// How a request ended.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Ending {
    /// Everything that was to be done is done.
    Done { note: Option<Note> },
    /// A test run: everything but the sending.
    Tested { note: Option<Note> },
    /// Stopped before anything was sent, by the operator or by the page going away.
    Stopped,
    /// The operator said no.
    Declined,
    /// Stopped while TQSL was sending: the next request will show what LoTW took.
    StoppedSending,
    /// The frame is no request.
    Unreadable(Unreadable),
    /// The engine's: the page is not one LoTW is offered to.
    NotOffered,
    /// The engine's: the program is being updated.
    Updating,
    /// The engine's: another request is under way. There is one TQSL and one operator.
    Busy,
    /// The engine's: the request's own thread failed.
    Fault,
    /// The callsign is not ticked on the LoTW tab.
    NotChosen,
    /// TQSL was not found, or is too old to test sign.
    NoTqsl,
    /// TQSL has no Station Location of this name for the callsign, or cannot be told to use it.
    NoLocation { name: String },
    /// Nothing was to be sent, and the contacts only asked about got no answer: LoTW could not
    /// be asked.
    NotCompared(report::Failure),
    /// The same, with no login saved to ask LoTW with.
    NoLogin,
    /// TQSL did not do what it was asked.
    Tqsl(tqsl::Failure),
}

impl Ending {
    /// What the page is told the request ended as.
    pub fn status(&self) -> Status {
        match self {
            Ending::Done { .. } | Ending::Tested { .. } => Status::Done,
            Ending::Stopped | Ending::Declined | Ending::StoppedSending => Status::Cancelled,
            Ending::Unreadable(_)
            | Ending::NotOffered
            | Ending::Updating
            | Ending::Busy
            | Ending::Fault
            | Ending::NotChosen
            | Ending::NoTqsl
            | Ending::NoLocation { .. }
            | Ending::NotCompared(_)
            | Ending::NoLogin
            | Ending::Tqsl(_) => Status::Failed,
        }
    }
}

/// The one answer to a request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Outcome {
    /// The request's id.
    pub request: String,
    /// The station callsign, where the request was read far enough to have one.
    pub station: Option<String>,
    pub ending: Ending,
    /// The ending as a sentence for the page: the `message` of the result.
    pub message: String,
    /// The contacts something is known of. One with no answer is asked about again by the
    /// page's next request.
    pub qsos: Vec<QsoResult>,
    /// In a test run: the contacts TQSL would have signed and sent, answered as rejected.
    pub held_back: usize,
}

impl Outcome {
    /// The answer to a request the engine turns away by its id alone: [`Ending::NotOffered`],
    /// [`Ending::Updating`], [`Ending::Busy`], [`Ending::Fault`].
    pub fn refused(id: &str, ending: Ending, lang: Lang) -> Outcome {
        Outcome {
            request: id.to_string(),
            station: None,
            message: page::ending_text(lang, &ending, ""),
            ending,
            qsos: Vec::new(),
            held_back: 0,
        }
    }

    /// For a request that was read, and ends before any of its contacts is looked at.
    fn failed(request: &Request, ending: Ending, lang: Lang) -> Outcome {
        Outcome {
            station: Some(request.station.clone()),
            message: page::ending_text(lang, &ending, &request.station),
            ..Outcome::refused(&request.id, ending, lang)
        }
    }

    pub fn status(&self) -> Status {
        self.ending.status()
    }

    /// The `lotw_result` frame for the page that asked.
    pub fn frame(&self) -> ResultFrame<'_> {
        ResultFrame::new(&self.request, self.status(), &self.message, &self.qsos)
    }

    /// How many contacts ended in a state.
    pub fn count(&self, state: QsoState) -> usize {
        self.qsos.iter().filter(|qso| qso.state == state).count()
    }

    /// The outcome in numbers, for the program's own interfaces.
    pub fn summary(&self) -> Summary {
        let sent_now = self
            .qsos
            .iter()
            .filter(|qso| qso.state == QsoState::Uploaded && qso.at.is_some())
            .count();
        let confirmed = self.count(QsoState::Confirmed);
        Summary {
            request: self.request.clone(),
            station: self.station.clone(),
            ending: self.ending.clone(),
            uploaded: sent_now,
            signed_before: self.count(QsoState::Uploaded) - sent_now,
            in_lotw: self.count(QsoState::Present) + confirmed,
            confirmed,
            absent: self.count(QsoState::Absent),
            rejected: self
                .count(QsoState::Rejected)
                .saturating_sub(self.held_back),
            held_back: self.held_back,
        }
    }
}

/// How a request ended, in numbers.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Summary {
    pub request: String,
    pub station: Option<String>,
    pub ending: Ending,
    /// Signed and handed to LoTW now.
    pub uploaded: usize,
    /// This TQSL signed them before: taken as sent.
    pub signed_before: usize,
    /// LoTW holds them; `confirmed` of them are confirmed.
    pub in_lotw: usize,
    pub confirmed: usize,
    /// Sent earlier and not in LoTW's list yet.
    pub absent: usize,
    /// Refused by this program or by TQSL.
    pub rejected: usize,
    /// In a test run: TQSL would have signed and sent them.
    pub held_back: usize,
}

/// A record that may be signed, with the site's contacts it stands for: the same contact logged
/// twice is one record to LoTW.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Candidate {
    ids: Vec<String>,
    contact: Contact,
    /// LoTW does not have it, and holds another record with its station that is no contact of
    /// the request's ([`Found::Near`]): that record.
    near: Option<Seen>,
}

/// A request being worked through: what is known of its contacts so far.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Run {
    lang: Lang,
    /// Final answers.
    settled: Vec<QsoResult>,
    /// The contacts to send that nothing has settled yet.
    open: Vec<Candidate>,
    /// The contacts only asked about.
    asked: Vec<Candidate>,
    compared: Compared,
    in_lotw: usize,
    other_time: usize,
    signed_before: usize,
    refused: usize,
    held_back: usize,
}

impl Run {
    /// Reads the request's records. One that is no contact, or is another station's, is refused
    /// here and goes no further.
    fn new(request: &Request, lang: Lang) -> Run {
        let mut run = Run {
            lang,
            settled: Vec::new(),
            open: Vec::new(),
            asked: Vec::new(),
            compared: Compared::NoLogin,
            in_lotw: 0,
            other_time: 0,
            signed_before: 0,
            refused: 0,
            held_back: 0,
        };
        let read = |item: &Item| match Contact::read(&item.adif) {
            Ok(contact) if contact.station != request.station => Err(Flaw::OtherStation),
            other => other,
        };
        // Where among `open` the record of a contact stands.
        let mut places: BTreeMap<(String, String, String, String, UtcTime), usize> =
            BTreeMap::new();
        for item in &request.upload {
            match read(item) {
                Err(flaw) => {
                    run.refused += 1;
                    run.settled
                        .push(QsoResult::rejected(&item.id, page::flaw_text(lang, flaw)));
                }
                Ok(contact) => {
                    let (call, band, mode, submode, at) = contact.identity();
                    let same = (
                        call.to_string(),
                        band.to_string(),
                        mode.to_string(),
                        submode.to_string(),
                        at,
                    );
                    let place = *places.entry(same).or_insert(run.open.len());
                    match run.open.get_mut(place) {
                        Some(twin) => twin.ids.push(item.id.clone()),
                        None => run.open.push(Candidate {
                            ids: vec![item.id.clone()],
                            contact,
                            near: None,
                        }),
                    }
                }
            }
        }
        // Sent once and unreadable now: nothing can be said about it.
        run.asked = request
            .check
            .iter()
            .filter_map(|item| {
                Some(Candidate {
                    ids: vec![item.id.clone()],
                    contact: read(item).ok()?,
                    near: None,
                })
            })
            .collect();
        run
    }

    /// Every contact of the request, for asking LoTW about the days they span.
    fn contacts(&self) -> Vec<&Contact> {
        self.open
            .iter()
            .chain(&self.asked)
            .map(|candidate| &candidate.contact)
            .collect()
    }

    /// Takes in what LoTW holds. What it holds is settled and not sent again.
    fn compare(&mut self, report: &Report) {
        self.compared = if report.is_empty() && !self.asked.is_empty() {
            Compared::NothingHeld
        } else {
            Compared::Yes
        };
        let open = std::mem::take(&mut self.open);
        let asked = std::mem::take(&mut self.asked);
        let contacts: Vec<&Contact> = open
            .iter()
            .chain(&asked)
            .map(|candidate| &candidate.contact)
            .collect();
        let mut found = report.find_all(&contacts).into_iter();
        for mut candidate in open {
            let held = match found.next().unwrap_or(Found::No) {
                Found::No => {
                    self.open.push(candidate);
                    continue;
                }
                Found::Near(held) => {
                    candidate.near = Some(Seen {
                        band: held.band.clone(),
                        mode: held.mode.clone(),
                        at: held.at,
                    });
                    self.open.push(candidate);
                    continue;
                }
                Found::Same(held) => held,
                Found::OtherTime(held) => {
                    self.other_time += candidate.ids.len();
                    held
                }
            };
            self.in_lotw += candidate.ids.len();
            self.settled
                .extend(candidate.ids.iter().map(|id| held.result(id)));
        }
        for candidate in asked {
            let found = found.next().unwrap_or(Found::No);
            self.settled
                .extend(candidate.ids.iter().map(|id| match found {
                    Found::Same(held) | Found::OtherTime(held) => held.result(id),
                    Found::No | Found::Near(_) => QsoResult::new(id, QsoState::Absent),
                }));
        }
    }

    /// The contacts TQSL is asked about, and then has to sign.
    fn pending(&self) -> Vec<&Contact> {
        self.open
            .iter()
            .map(|candidate| &candidate.contact)
            .collect()
    }

    /// The sentence for a record TQSL does not sign: its own, where it gave one.
    fn refusal(&self, reason: Option<String>) -> String {
        reason.unwrap_or_else(|| page::not_signed_text(self.lang).to_string())
    }

    /// Takes in what TQSL would do with each of [`pending`](Self::pending). What it signed
    /// before is taken as sent, and what it will not sign is refused in its words.
    fn checked(&mut self, verdicts: Vec<Verdict>) {
        for (candidate, verdict) in std::mem::take(&mut self.open).into_iter().zip(verdicts) {
            match verdict {
                Verdict::New => self.open.push(candidate),
                Verdict::SignedBefore => {
                    self.signed_before += candidate.ids.len();
                    self.settled.extend(
                        candidate
                            .ids
                            .iter()
                            .map(|id| QsoResult::new(id, QsoState::Uploaded)),
                    );
                }
                Verdict::Refused(reason) => {
                    self.refused += candidate.ids.len();
                    let why = self.refusal(reason);
                    self.settled
                        .extend(candidate.ids.iter().map(|id| QsoResult::rejected(id, &why)));
                }
            }
        }
    }

    /// What the operator is asked, or `None` when nothing is to be sent.
    fn question(&self, request: &Request, location: &str, test_only: bool) -> Option<Question> {
        let first = self.open.iter().map(|c| c.contact.at).min()?;
        let last = self.open.iter().map(|c| c.contact.at).max()?;
        let mut modes: Vec<(String, usize)> = Vec::new();
        for candidate in &self.open {
            let name = candidate.contact.mode_name();
            match modes.iter_mut().find(|(mode, _)| mode == name) {
                Some((_, count)) => *count += candidate.ids.len(),
                None => modes.push((name.to_string(), candidate.ids.len())),
            }
        }
        modes.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        let near = || self.open.iter().filter_map(|c| Some((c, c.near.as_ref()?)));
        let near_shown = near()
            .take(NEAR_SHOWN)
            .map(|(candidate, held)| Near {
                call: candidate.contact.call.clone(),
                logged: Seen {
                    band: candidate.contact.band.clone(),
                    mode: candidate.contact.mode_name().to_string(),
                    at: candidate.contact.at,
                },
                held: held.clone(),
            })
            .collect();
        Some(Question {
            request: request.id.clone(),
            station: request.station.clone(),
            location: location.to_string(),
            count: self.open.iter().map(|c| c.ids.len()).sum(),
            first,
            last,
            modes,
            in_lotw: self.in_lotw,
            other_time: self.other_time,
            signed_before: self.signed_before,
            refused: self.refused,
            near: near().map(|(c, _)| c.ids.len()).sum(),
            near_shown,
            compared: self.compared.clone(),
            test_only,
        })
    }

    /// Takes in what the upload did with each of [`pending`](Self::pending). A contact the
    /// upload did not reach stays without an answer.
    fn sent(&mut self, sent: Vec<Sent>, now: &str) {
        for (candidate, sent) in std::mem::take(&mut self.open).into_iter().zip(sent) {
            match sent {
                Sent::Uploaded => self
                    .settled
                    .extend(candidate.ids.iter().map(|id| QsoResult {
                        at: Some(now.to_string()),
                        ..QsoResult::new(id, QsoState::Uploaded)
                    })),
                Sent::Refused(reason) => {
                    let why = self.refusal(reason);
                    self.settled
                        .extend(candidate.ids.iter().map(|id| QsoResult::rejected(id, &why)));
                }
                Sent::NotReached => self.open.push(candidate),
            }
        }
    }

    /// A test run stops where the upload would begin: the contacts TQSL would sign are answered
    /// as not sent, with why.
    fn left_unsent(&mut self) {
        let why = page::held_back_text(self.lang);
        for candidate in std::mem::take(&mut self.open) {
            self.held_back += candidate.ids.len();
            self.settled
                .extend(candidate.ids.iter().map(|id| QsoResult::rejected(id, why)));
        }
    }

    /// Why the contacts only asked about were left without an answer, if they were: LoTW could
    /// not be asked, or there is no login to ask with.
    fn unanswered(&self) -> Option<Ending> {
        if self.asked.is_empty() {
            return None;
        }
        Some(match &self.compared {
            Compared::Failed(why) => Ending::NotCompared(why.clone()),
            Compared::NoLogin | Compared::Yes | Compared::NothingHeld => Ending::NoLogin,
        })
    }

    /// What the comparison leaves to be said at the end of a request that went well otherwise.
    fn note(&self) -> Option<Note> {
        match &self.compared {
            Compared::Failed(why) => Some(Note::Failed(why.clone())),
            Compared::NothingHeld => Some(Note::NothingHeld),
            Compared::NoLogin | Compared::Yes => None,
        }
    }

    /// The answer. What is known of the contacts goes with it however the request ended: a
    /// request that was cancelled may have found contacts in LoTW all the same.
    fn finish(self, request: &Request, ending: Ending) -> Outcome {
        Outcome {
            qsos: self.settled,
            held_back: self.held_back,
            ..Outcome::failed(request, ending, self.lang)
        }
    }
}

/// Why a run of TQSL left nothing to read, as the ending of the request it was made for.
fn unrun(why: tqsl::Unrun, stopped: Ending) -> Ending {
    match why {
        tqsl::Unrun::Stopped => stopped,
        tqsl::Unrun::TimedOut => Ending::Tqsl(tqsl::Failure::TimedOut),
        tqsl::Unrun::NotStarted(why) => Ending::Tqsl(tqsl::Failure::NotStarted(why)),
    }
}

/// Has TQSL test sign one file, and says which of its contacts were signed.
fn test_sign(
    members: &[&Contact],
    pass: Pass,
    request: &Request,
    location: &Location,
    outside: &mut dyn Outside,
) -> Result<(Vec<bool>, tqsl::Ran), Ending> {
    if halted(outside, Wait::BeforeSending) {
        return Err(Ending::Stopped);
    }
    let job = Job::test_sign(location, pass, &request.adif_version, members);
    let ran = outside
        .test_sign(&job, Wait::BeforeSending)
        .map_err(|why| unrun(why, Ending::Stopped))?;
    let marks = tqsl::tested(members, &ran).map_err(Ending::Tqsl)?;
    Ok((marks, ran))
}

/// Asks TQSL what it makes of each contact, in their order. Nothing is sent, and TQSL records
/// nothing.
fn check(
    contacts: &[&Contact],
    request: &Request,
    location: &Location,
    outside: &mut dyn Outside,
) -> Result<Vec<Verdict>, Ending> {
    let total = contacts.len();
    outside.progress(Stage::Sign, 0, total);
    let mut verdicts = vec![Verdict::Refused(None); total];
    let mut done = 0;
    for file in tqsl::files(contacts) {
        let members: Vec<&Contact> = file.iter().map(|(_, contact)| *contact).collect();
        // The valid ones that were not signed before: what an upload sends.
        let (fresh, _) = test_sign(&members, Pass::Fresh, request, location, outside)?;
        let mut rest = Vec::new();
        for (member, fresh) in file.iter().zip(fresh) {
            if !fresh {
                rest.push(*member);
            } else if let Some(verdict) = verdicts.get_mut(member.0) {
                *verdict = Verdict::New;
            }
        }
        if !rest.is_empty() {
            // Of the rest, the valid ones whatever was signed before.
            let others: Vec<&Contact> = rest.iter().map(|(_, contact)| *contact).collect();
            let (valid, ran) = test_sign(&others, Pass::Valid, request, location, outside)?;
            let reasons = tqsl::reasons(&ran.said);
            for ((place, contact), valid) in rest.into_iter().zip(valid) {
                if let Some(verdict) = verdicts.get_mut(place) {
                    *verdict = if valid {
                        Verdict::SignedBefore
                    } else {
                        Verdict::Refused(reasons.get(&Slot::of(contact)).cloned().flatten())
                    };
                }
            }
        }
        done += members.len();
        outside.progress(Stage::Sign, done, total);
    }
    Ok(verdicts)
}

/// Has TQSL sign the contacts and send them to LoTW, a file at a time. For each contact, what
/// became of it; and how the request ended, where the upload did not get to its end. What went
/// before that has gone.
fn upload(
    contacts: &[&Contact],
    request: &Request,
    location: &Location,
    outside: &mut dyn Outside,
) -> (Vec<Sent>, Option<Ending>) {
    let total = contacts.len();
    outside.progress(Stage::Upload, 0, total);
    let mut sent = vec![Sent::NotReached; total];
    let mut done = 0;
    for file in tqsl::files(contacts) {
        // The page going away ends nothing now.
        if outside.stopped() {
            let ending = if done == 0 {
                Ending::Stopped
            } else {
                Ending::StoppedSending
            };
            return (sent, Some(ending));
        }
        let members: Vec<&Contact> = file.iter().map(|(_, contact)| *contact).collect();
        let job = Job::upload(location, &request.adif_version, &members);
        let results = outside
            .upload(&job, Wait::Sending)
            .map_err(|why| unrun(why, Ending::StoppedSending))
            .and_then(|ran| tqsl::uploaded(&members, &ran).map_err(Ending::Tqsl));
        match results {
            Ok(results) => {
                for ((place, _), result) in file.iter().zip(results) {
                    if let Some(of) = sent.get_mut(*place) {
                        *of = result;
                    }
                }
            }
            Err(ending) => return (sent, Some(ending)),
        }
        done += members.len();
        outside.progress(Stage::Upload, done, total);
    }
    (sent, None)
}

/// Works a request through to its one answer; `None` for a frame with no id, which cannot be
/// answered at all.
pub fn perform(frame: Sync, setup: &Setup<'_>, outside: &mut dyn Outside) -> Option<Outcome> {
    let id = frame.id()?.to_string();
    let lang = setup.lang;
    let request = match Request::read(frame) {
        Ok(request) => request,
        Err(why) => return Some(Outcome::refused(&id, Ending::Unreadable(why), lang)),
    };
    let Some(entry) = Station::of(setup.stations, &request.station) else {
        return Some(Outcome::failed(&request, Ending::NotChosen, lang));
    };
    let install = outside.tqsl();
    if !install.usable() {
        return Some(Outcome::failed(&request, Ending::NoTqsl, lang));
    }
    let Some(location) = install.location(&request.station, &entry.location) else {
        let name = entry.location.trim().to_string();
        return Some(Outcome::failed(&request, Ending::NoLocation { name }, lang));
    };
    let mut run = Run::new(&request, lang);

    if let Some(days) = report::Days::of(&request.station, &run.contacts()) {
        match setup.login {
            Login::NotSaved => {}
            // A login that is saved is a comparison the operator counts on: its password
            // missing is that comparison failing, and not "no login".
            Login::NoPassword => run.compared = Compared::Failed(report::Failure::NoPassword),
            Login::Ready => {
                outside.progress(Stage::Report, 0, 0);
                match outside.report(&days, Wait::BeforeSending) {
                    Err(report::Unfetched::Stopped) => {
                        return Some(run.finish(&request, Ending::Stopped));
                    }
                    Err(report::Unfetched::Network(why)) => {
                        run.compared = Compared::Failed(report::Failure::Network(why));
                    }
                    Ok(answer) => match Report::read(&answer) {
                        Err(said) => {
                            run.compared = Compared::Failed(report::Failure::Refused(said));
                        }
                        // What a list cut short lacks would be taken for missing from LoTW.
                        Ok(report) if !report.whole() => {
                            run.compared = Compared::Failed(report::Failure::CutShort);
                        }
                        Ok(report) => run.compare(&report),
                    },
                }
            }
        }
    }
    if halted(outside, Wait::BeforeSending) {
        return Some(run.finish(&request, Ending::Stopped));
    }

    let pending = run.pending();
    if !pending.is_empty() {
        match check(&pending, &request, location, outside) {
            Ok(verdicts) => run.checked(verdicts),
            Err(ending) => return Some(run.finish(&request, ending)),
        }
    }

    let Some(question) = run.question(&request, &location.name, setup.test_only) else {
        // Nothing to send, so nobody is asked. Contacts the page only asked about, which nobody
        // could answer for, are then the request itself failing: "done, nothing changed" would
        // read as LoTW holding none of them.
        let ending = run
            .unanswered()
            .unwrap_or_else(|| Ending::Done { note: run.note() });
        return Some(run.finish(&request, ending));
    };
    // A comparison that failed, or that found LoTW empty where it should not be, is news the
    // operator has to see whatever was ticked before; and so is a contact that may be in LoTW
    // already under another band or time.
    let quiet = entry.quiet
        && question.count <= QUIET_BATCH
        && question.near == 0
        && !matches!(
            question.compared,
            Compared::Failed(_) | Compared::NothingHeld
        );
    if quiet {
        if halted(outside, Wait::BeforeSending) {
            return Some(run.finish(&request, Ending::Stopped));
        }
    } else {
        outside.progress(Stage::Confirm, 0, 0);
        loop {
            match outside.ask(&question, Wait::BeforeSending) {
                None => return Some(run.finish(&request, Ending::Stopped)),
                // An answer to another request's question is not this one's: the question
                // stands.
                Some(reply) if reply.request != question.request => {}
                Some(Reply {
                    answer: Answer::Cancel,
                    ..
                }) => return Some(run.finish(&request, Ending::Declined)),
                Some(Reply {
                    answer: Answer::Send { .. },
                    ..
                }) => break,
            }
        }
    }
    if setup.test_only {
        run.left_unsent();
        let note = run.note();
        return Some(run.finish(&request, Ending::Tested { note }));
    }

    let (sent, ended) = upload(&run.pending(), &request, location, outside);
    run.sent(sent, &iso(outside.now()));
    let ending = ended.unwrap_or_else(|| Ending::Done { note: run.note() });
    Some(run.finish(&request, ending))
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::collections::VecDeque;

    use proptest::prelude::*;
    use serde_json::json;

    use super::super::instant;
    use super::super::report::tests::answer;
    use super::super::tests::{CW, frame};
    use super::super::tqsl::tests::{NO_CERTIFICATE, base, block, fields, tq7};
    use super::super::tqsl::{Choice, Install};
    use super::*;

    const FT8: &str = "<CALL:6>SP9XYZ<QSO_DATE:8>20261221<TIME_ON:6>081200<BAND:3>40m<MODE:3>FT8\
        <STATION_CALLSIGN:6>UR3PKI<EOR>";
    const FT4: &str = "<CALL:6>OK1DEF<QSO_DATE:8>20261222<TIME_ON:6>070000<BAND:3>20m<MODE:4>MFSK\
        <SUBMODE:3>FT4<STATION_CALLSIGN:6>UR3PKI<EOR>";
    /// The world's clock.
    const NOW: &str = "2026-12-25T10:00:00Z";

    /// What a run of TQSL gives back in place of what an honest TQSL did: the number of the
    /// run, from 0, and the honest answer.
    type Meddle = Box<dyn FnMut(usize, tqsl::Ran) -> Result<tqsl::Ran, tqsl::Unrun>>;

    /// The world outside a request, scripted: a LoTW that answers with a text, a TQSL that
    /// decides by the worked callsign, an operator who answers what the test wrote down. It
    /// keeps what was asked of it, in order, and refuses what a request may never ask for: a
    /// run of TQSL after "Stop" or for a callsign that is not set up, and an upload in a test
    /// run or without the operator's yes.
    struct World {
        lang: Lang,
        stations: Vec<Station>,
        login: Login,
        test_only: bool,
        install: Install,
        /// LoTW's answer. With none, LoTW must not be asked.
        lotw: Option<Result<String, report::Network>>,
        /// What TQSL makes of a contact, by the worked callsign: new, where nothing is said.
        verdicts: Vec<(&'static str, Verdict)>,
        /// The operator's answers, in order.
        replies: VecDeque<Reply>,
        /// The step during which "Stop" is pressed, by the start of its name; then the one
        /// after which it is.
        stop_in: Option<&'static str>,
        stop_after: Option<&'static str>,
        /// The same for the page going away.
        gone_in: Option<&'static str>,
        gone_after: Option<&'static str>,
        meddle: Option<Meddle>,
        stopped: Cell<bool>,
        gone: Cell<bool>,
        /// The operator said yes to this request's question.
        yes: bool,
        /// How many times TQSL was looked for, and how many times it was run.
        looked: usize,
        runs: usize,
        steps: Vec<String>,
        days: Vec<report::Days>,
        progress: Vec<(Stage, usize, usize)>,
        questions: Vec<Question>,
    }

    /// A world where UR3PKI is ticked with its Station Location, no login is saved, and TQSL
    /// finds every contact new.
    fn world() -> World {
        World {
            lang: Lang::En,
            stations: vec![Station {
                callsign: "UR3PKI".into(),
                location: "Base".into(),
                quiet: false,
            }],
            login: Login::NotSaved,
            test_only: false,
            install: Install {
                version: Some("2.8.7".into()),
                locations: vec![base()],
            },
            lotw: None,
            verdicts: Vec::new(),
            replies: VecDeque::new(),
            stop_in: None,
            stop_after: None,
            gone_in: None,
            gone_after: None,
            meddle: None,
            stopped: Cell::new(false),
            gone: Cell::new(false),
            yes: false,
            looked: 0,
            runs: 0,
            steps: Vec::new(),
            days: Vec::new(),
            progress: Vec::new(),
            questions: Vec::new(),
        }
    }

    /// The same with a login saved, and LoTW answering with this.
    fn world_with_lotw(lotw: &str) -> World {
        World {
            login: Login::Ready,
            lotw: Some(Ok(lotw.to_string())),
            ..world()
        }
    }

    /// LoTW's list with one record.
    fn held(call: &str, band: &str, mode: &str, date: &str, time: &str, confirmed: bool) -> String {
        answer(&[(call, band, mode, date, time, confirmed)])
    }

    /// LoTW's list with nothing in it.
    const EMPTY: &str = "<eoh>\n<APP_LoTW_EOF>\n";

    fn yes() -> Reply {
        Reply {
            request: "r1".into(),
            answer: Answer::Send { quiet: false },
        }
    }

    fn no() -> Reply {
        Reply {
            answer: Answer::Cancel,
            ..yes()
        }
    }

    /// The frame of request `r1` for UR3PKI.
    fn sync(upload: &[(&str, &str)], check: &[(&str, &str)]) -> Sync {
        let items = |items: &[(&str, &str)]| -> Vec<serde_json::Value> {
            items
                .iter()
                .map(|(id, adif)| json!({ "id": id, "adif": adif }))
                .collect()
        };
        frame(json!({
            "type": "lotw_sync", "id": "r1", "station": "UR3PKI",
            "header": "<ADIF_VER:5>3.1.6<EOH>",
            "upload": items(upload), "check": items(check),
        }))
    }

    impl World {
        fn replying(mut self, replies: &[Reply]) -> World {
            self.replies = replies.iter().cloned().collect();
            self
        }

        fn perform(&mut self, frame: Sync) -> Outcome {
            let stations = self.stations.clone();
            let setup = Setup {
                lang: self.lang,
                stations: &stations,
                login: self.login,
                test_only: self.test_only,
            };
            perform(frame, &setup, self).unwrap()
        }

        /// A step begins, and what the test has happen during it happens.
        fn begin(&mut self, step: String) {
            if self.stop_in.is_some_and(|name| step.starts_with(name)) {
                self.stopped.set(true);
            }
            if self.gone_in.is_some_and(|name| step.starts_with(name)) {
                self.gone.set(true);
            }
            self.steps.push(step);
        }

        /// The step ends.
        fn end(&self) {
            let step = self.steps.last().unwrap();
            if self.stop_after.is_some_and(|name| step.starts_with(name)) {
                self.stopped.set(true);
            }
            if self.gone_after.is_some_and(|name| step.starts_with(name)) {
                self.gone.set(true);
            }
        }

        /// A run of TQSL is about to begin: whether its callsign is one whose small batches
        /// go unasked. There is none after "Stop", with a TQSL that cannot be driven, or for a
        /// callsign that is not ticked.
        fn starts(&self, log: &[Contact]) -> bool {
            assert!(!self.stopped.get(), "TQSL is run after \"Stop\"");
            assert!(self.install.usable());
            let station = &log.first().expect("TQSL is given a log").station;
            let entry = Station::of(&self.stations, station).expect("the callsign is ticked");
            entry.quiet
        }

        /// What a run of TQSL gives back.
        fn ran(&mut self, honest: tqsl::Ran) -> Result<tqsl::Ran, tqsl::Unrun> {
            let run = self.runs;
            self.runs += 1;
            match &mut self.meddle {
                Some(meddle) => meddle(run, honest),
                None => Ok(honest),
            }
        }

        fn fate(&self, contact: &Contact) -> Verdict {
            self.verdicts
                .iter()
                .find(|(call, _)| *call == contact.call)
                .map_or(Verdict::New, |(_, verdict)| verdict.clone())
        }

        /// A test signing, as TQSL does one: the file holds what it signed, the rest it names,
        /// and the exit code says how much of the log that was.
        fn test_signed(&self, action: &str, log: &[Contact]) -> tqsl::Ran {
            let mut signed = Vec::new();
            let mut said = b"TQSL Version 2.8.7 [v2.8.7]\n".to_vec();
            for (line, contact) in log.iter().enumerate() {
                match (self.fate(contact), action) {
                    (Verdict::New, _) | (Verdict::SignedBefore, "all") => signed.push(contact),
                    (Verdict::SignedBefore, _) => said.extend_from_slice(
                        block("Already uploaded QSO suppressed", line + 2, contact).as_bytes(),
                    ),
                    (Verdict::Refused(Some(reason)), _) => {
                        said.extend_from_slice(block(&reason, line + 2, contact).as_bytes());
                    }
                    // A reason in a language of its own, which cannot be shown.
                    (Verdict::Refused(None), _) => {
                        said.extend_from_slice(b"\xCE\xE1\xED\xE0 7\n");
                        said.extend_from_slice(fields(contact).as_bytes());
                    }
                }
            }
            let code = match signed.len() {
                0 => 8,
                all if all == log.len() => 0,
                _ => 9,
            };
            tqsl::Ran {
                code: Some(code),
                said,
                signed: if signed.is_empty() {
                    Vec::new()
                } else {
                    tq7(&signed).into_bytes()
                },
            }
        }
    }

    /// The contacts in the log a job gives TQSL.
    fn log_of(job: &Job) -> Vec<Contact> {
        let mut lines = job.log.lines();
        assert_eq!(
            lines.next(),
            Some("ft-station <ADIF_VER:5>3.1.6<PROGRAMID:10>ft-station<EOH>"),
            "the version is the request's"
        );
        lines.map(|line| Contact::read(line).unwrap()).collect()
    }

    fn has(job: &Job, argument: &str) -> bool {
        job.arguments.iter().any(|given| given == argument)
    }

    impl Outside for World {
        fn stopped(&self) -> bool {
            self.stopped.get()
        }

        fn page_gone(&self) -> bool {
            self.gone.get()
        }

        fn now(&self) -> UtcTime {
            instant("20261225", "100000").unwrap()
        }

        fn tqsl(&mut self) -> Install {
            self.looked += 1;
            self.install.clone()
        }

        fn report(&mut self, days: &report::Days, wait: Wait) -> Result<String, report::Unfetched> {
            let lotw = self
                .lotw
                .clone()
                .expect("LoTW is asked, and the test has no answer of it");
            self.days.push(days.clone());
            self.begin("report".into());
            // The engine waits for LoTW's answer and looks, while it does, whether to go on.
            let answer = if halted(&*self, wait) {
                Err(report::Unfetched::Stopped)
            } else {
                lotw.map_err(report::Unfetched::Network)
            };
            self.end();
            answer
        }

        fn test_sign(&mut self, job: &Job, wait: Wait) -> Result<tqsl::Ran, tqsl::Unrun> {
            assert!(has(job, "-z") && !has(job, "-u"), "{:?}", job.arguments);
            assert_eq!(job.arguments[6..8], ["-l", "Base"]);
            let action = job.arguments[5].clone();
            let log = log_of(job);
            self.starts(&log);
            // Nor is anything signed for a page that has gone.
            assert!(!self.gone.get());
            self.begin(format!("sign {action} {}", log.len()));
            let ran = if halted(&*self, wait) {
                Err(tqsl::Unrun::Stopped)
            } else {
                let honest = self.test_signed(&action, &log);
                self.ran(honest)
            };
            self.end();
            ran
        }

        fn upload(&mut self, job: &Job, wait: Wait) -> Result<tqsl::Ran, tqsl::Unrun> {
            assert!(has(job, "-u") && !has(job, "-z"), "{:?}", job.arguments);
            assert_eq!(job.arguments[4..8], ["-a", "compliant", "-l", "Base"]);
            let log = log_of(job);
            let unasked = self.starts(&log);
            // Nothing is sent in a test run, nor without the operator's yes where they were
            // asked. Where they were not, that was ticked, and the first file is not begun for
            // a page that has gone: after it, the page going away ends nothing.
            assert!(!self.test_only);
            if self.questions.is_empty() {
                let begun = self.steps.iter().any(|step| step.starts_with("upload"));
                assert!(unasked && (begun || !self.gone.get()));
            } else {
                assert!(self.yes);
            }
            let calls: Vec<String> = log.into_iter().map(|contact| contact.call).collect();
            self.begin(format!("upload {}", calls.join(" ")));
            let ran = if halted(&*self, wait) {
                Err(tqsl::Unrun::Stopped)
            } else {
                // LoTW takes the file.
                self.ran(tqsl::Ran {
                    code: Some(0),
                    said: b"TQSL Version 2.8.7 [v2.8.7]\n".to_vec(),
                    signed: Vec::new(),
                })
            };
            self.end();
            ran
        }

        fn progress(&mut self, stage: Stage, done: usize, total: usize) {
            self.progress.push((stage, done, total));
        }

        fn ask(&mut self, question: &Question, wait: Wait) -> Option<Reply> {
            self.questions.push(question.clone());
            self.begin(format!("ask {}", question.count));
            let reply = if halted(&*self, wait) {
                None
            } else {
                let reply = self
                    .replies
                    .pop_front()
                    .expect("the operator is asked, and the test has no answer of theirs");
                self.yes |= reply.request == question.request
                    && matches!(reply.answer, Answer::Send { .. });
                Some(reply)
            };
            self.end();
            reply
        }
    }

    fn states(outcome: &Outcome) -> Vec<(&str, QsoState)> {
        outcome
            .qsos
            .iter()
            .map(|qso| (qso.id.as_str(), qso.state))
            .collect()
    }

    fn of<'a>(outcome: &'a Outcome, id: &str) -> &'a QsoResult {
        outcome.qsos.iter().find(|qso| qso.id == id).unwrap()
    }

    #[test]
    fn without_a_login_tqsl_alone_says_what_is_new() {
        let other_station = CW.replace("<STATION_CALLSIGN:6>UR3PKI", "<STATION_CALLSIGN:6>UT0ABC");
        let request = sync(
            &[
                ("q1", CW),
                ("q2", &other_station),
                ("q3", "<band:3>20m<EOR>"),
                ("q4", FT8),
                ("q5", FT4),
            ],
            &[("q6", CW)],
        );
        let mut world = world().replying(&[yes()]);
        world.verdicts = vec![
            ("SP9XYZ", Verdict::SignedBefore),
            (
                "OK1DEF",
                Verdict::Refused(Some("Invalid MODE (FT4)".into())),
            ),
        ];
        let outcome = world.perform(request);

        // Three records reach TQSL; the two it did not take for new are asked about again.
        assert_eq!(
            world.steps,
            ["sign compliant 3", "sign all 2", "ask 1", "upload DL1ABC"]
        );
        assert_eq!(
            world.progress,
            [
                (Stage::Sign, 0, 3),
                (Stage::Sign, 3, 3),
                (Stage::Confirm, 0, 0),
                (Stage::Upload, 0, 1),
                (Stage::Upload, 1, 1),
            ]
        );
        let question = &world.questions[0];
        assert_eq!(question.compared, Compared::NoLogin);
        assert_eq!(
            (
                question.request.as_str(),
                question.station.as_str(),
                question.location.as_str()
            ),
            ("r1", "UR3PKI", "Base")
        );
        assert_eq!(
            (
                question.count,
                question.signed_before,
                question.refused,
                question.in_lotw,
                question.other_time,
                question.near,
            ),
            (1, 1, 3, 0, 0, 0)
        );
        let day = instant("20261220", "101500").unwrap();
        assert_eq!((question.first, question.last), (day, day));
        assert_eq!(question.modes, [("CW".to_string(), 1)]);
        assert!(!question.test_only && question.near_shown.is_empty());

        assert_eq!(
            (outcome.status(), outcome.message.as_str()),
            (Status::Done, "")
        );
        assert_eq!(outcome.ending, Ending::Done { note: None });
        assert_eq!(
            (outcome.request.as_str(), outcome.station.as_deref()),
            ("r1", Some("UR3PKI"))
        );
        assert_eq!(
            states(&outcome),
            [
                ("q2", QsoState::Rejected),
                ("q3", QsoState::Rejected),
                ("q4", QsoState::Uploaded),
                ("q5", QsoState::Rejected),
                ("q1", QsoState::Uploaded),
            ],
            "and nothing about q6: there is no login to ask LoTW with"
        );
        assert_eq!(of(&outcome, "q1").at.as_deref(), Some(NOW));
        assert_eq!(
            of(&outcome, "q2").message.as_deref(),
            Some("the record is another station callsign's than the request names")
        );
        assert_eq!(
            of(&outcome, "q3").message.as_deref(),
            Some("the record names no callsign")
        );
        assert_eq!(
            of(&outcome, "q4").at,
            None,
            "signed before: no moment of its own"
        );
        assert_eq!(
            of(&outcome, "q5").message.as_deref(),
            Some("Invalid MODE (FT4)"),
            "in TQSL's words"
        );
        assert_eq!(
            outcome.summary(),
            Summary {
                request: "r1".into(),
                station: Some("UR3PKI".into()),
                ending: Ending::Done { note: None },
                uploaded: 1,
                signed_before: 1,
                in_lotw: 0,
                confirmed: 0,
                absent: 0,
                rejected: 3,
                held_back: 0,
            }
        );
    }

    #[test]
    fn what_lotw_holds_is_not_sent_again() {
        // LoTW has the CW contact a minute earlier than the log, and confirmed.
        let mut world = world_with_lotw(&held("DL1ABC", "20M", "CW", "20261220", "101400", true))
            .replying(&[yes()]);
        let outcome = world.perform(sync(&[("q1", CW), ("q2", FT8)], &[("q3", FT4), ("q4", CW)]));

        assert_eq!(
            world.steps,
            ["report", "sign compliant 1", "ask 1", "upload SP9XYZ"]
        );
        assert_eq!(world.progress[0], (Stage::Report, 0, 0));
        assert_eq!(
            world.days,
            [report::Days {
                station: "UR3PKI".into(),
                from: "2026-12-19".into(),
                to: "2026-12-23".into(),
            }],
            "the days of every contact of the request, a day wider"
        );
        let question = &world.questions[0];
        assert_eq!(question.compared, Compared::Yes);
        assert_eq!(
            (question.count, question.in_lotw, question.other_time),
            (1, 1, 1)
        );
        assert_eq!(question.modes, [("FT8".to_string(), 1)]);
        assert_eq!(
            states(&outcome),
            [
                ("q1", QsoState::Confirmed),
                ("q3", QsoState::Absent),
                ("q4", QsoState::Confirmed),
                ("q2", QsoState::Uploaded),
            ]
        );
        assert_eq!(of(&outcome, "q1").at.as_deref(), Some("2026-12-22"));
        assert_eq!(outcome.ending, Ending::Done { note: None });
        let summary = outcome.summary();
        assert_eq!(
            (
                summary.uploaded,
                summary.signed_before,
                summary.in_lotw,
                summary.confirmed,
                summary.absent,
                summary.rejected
            ),
            (1, 0, 2, 2, 1, 0)
        );
        // Found at the very second, it is in LoTW and not "at another time".
        let mut world = world_with_lotw(&held("DL1ABC", "20M", "CW", "20261220", "101500", false))
            .replying(&[yes()]);
        let outcome = world.perform(sync(&[("q1", CW), ("q2", FT8)], &[]));
        let question = &world.questions[0];
        assert_eq!((question.in_lotw, question.other_time), (1, 0));
        assert_eq!(of(&outcome, "q1").state, QsoState::Present);
        assert_eq!(
            of(&outcome, "q1").at.as_deref(),
            Some("2026-12-21T08:00:00Z"),
            "when LoTW received it"
        );
        let summary = outcome.summary();
        assert_eq!((summary.in_lotw, summary.confirmed), (1, 0));
    }

    #[test]
    fn a_request_only_to_compare_says_when_lotw_could_not_be_asked() {
        let compare = || sync(&[], &[("q1", CW), ("q2", FT8)]);

        // A login whose password is gone: the comparison failed, and nothing was learnt.
        let mut world = world();
        world.login = Login::NoPassword;
        let outcome = world.perform(compare());
        assert_eq!(
            outcome.ending,
            Ending::NotCompared(report::Failure::NoPassword)
        );
        assert_eq!(outcome.status(), Status::Failed);
        assert!(
            outcome
                .message
                .starts_with("could not compare with LoTW: a LoTW login is saved"),
            "{}",
            outcome.message
        );
        assert_eq!(outcome.qsos, []);
        assert_eq!(
            world.steps,
            Vec::<String>::new(),
            "neither TQSL nor the operator"
        );

        // No login at all.
        let mut world = self::world();
        let outcome = world.perform(compare());
        assert_eq!(outcome.ending, Ending::NoLogin);
        assert_eq!(
            (outcome.status(), outcome.message.as_str()),
            (
                Status::Failed,
                "no LoTW login is saved in this program: there is nothing to compare with"
            )
        );
        assert_eq!(world.steps, Vec::<String>::new());

        // LoTW did not answer.
        let mut world = self::world();
        world.login = Login::Ready;
        world.lotw = Some(Err(report::Network::Status(503)));
        let outcome = world.perform(compare());
        assert_eq!(
            outcome.ending,
            Ending::NotCompared(report::Failure::Network(report::Network::Status(503)))
        );
        assert_eq!(
            outcome.message,
            "could not compare with LoTW: LoTW did not answer: HTTP 503"
        );
        assert_eq!(world.steps, ["report"]);

        // LoTW answered: every contact has its answer, and there is nothing to say.
        let mut world = world_with_lotw(&held("DL1ABC", "20M", "CW", "20261220", "101500", true));
        let outcome = world.perform(compare());
        assert_eq!(
            (outcome.status(), outcome.message.as_str()),
            (Status::Done, "")
        );
        assert_eq!(
            states(&outcome),
            [("q1", QsoState::Confirmed), ("q2", QsoState::Absent)]
        );
        assert_eq!(world.steps, ["report"]);
        assert_eq!(world.progress, [(Stage::Report, 0, 0)]);

        // LoTW answered with nothing: that is an answer, and one worth a word.
        let mut world = world_with_lotw(EMPTY);
        let outcome = world.perform(compare());
        assert_eq!(
            outcome.ending,
            Ending::Done {
                note: Some(Note::NothingHeld)
            }
        );
        assert!(
            outcome
                .message
                .starts_with("LoTW listed no contact of UR3PKI for these days"),
            "{}",
            outcome.message
        );
        assert_eq!(
            states(&outcome),
            [("q1", QsoState::Absent), ("q2", QsoState::Absent)]
        );
    }

    #[test]
    fn a_comparison_that_failed_is_said_at_the_end_of_a_run_that_went_on() {
        // A list with neither its closing tag nor a count: nothing says it is all there.
        let cut = "<eoh>\n<CALL:6>DL1ABC<BAND:3>20M<eor>\n";
        let failed = Some(Note::Failed(report::Failure::CutShort));

        let mut world = world_with_lotw(cut).replying(&[yes()]);
        let outcome = world.perform(sync(&[("q1", CW)], &[("q2", FT8)]));
        assert_eq!(
            world.questions[0].compared,
            Compared::Failed(report::Failure::CutShort)
        );
        assert_eq!(
            outcome.ending,
            Ending::Done {
                note: failed.clone()
            }
        );
        assert_eq!(
            outcome.message,
            "The comparison with LoTW failed: LoTW's list did not arrive whole."
        );
        assert_eq!(
            states(&outcome),
            [("q1", QsoState::Uploaded)],
            "and nothing about q2: a list cut short is no ground for calling it absent"
        );

        let mut world = world_with_lotw(cut).replying(&[yes()]);
        world.test_only = true;
        let outcome = world.perform(sync(&[("q1", CW)], &[("q2", FT8)]));
        assert_eq!(outcome.ending, Ending::Tested { note: failed });
        assert_eq!(
            outcome.message,
            "Test run: nothing was sent to LoTW. The comparison with LoTW failed: LoTW's list \
             did not arrive whole."
        );
    }

    #[test]
    fn nothing_to_send_asks_nobody() {
        let mut world = world_with_lotw(&held("DL1ABC", "20M", "CW", "20261220", "101500", false));
        let outcome = world.perform(sync(&[("q1", CW)], &[]));
        assert_eq!(world.steps, ["report"]);
        assert_eq!(outcome.ending, Ending::Done { note: None });
        assert_eq!(states(&outcome), [("q1", QsoState::Present)]);

        // Nothing that can be read: LoTW is not asked either.
        let mut world = self::world();
        world.login = Login::Ready;
        let outcome = world.perform(sync(&[("q1", "<band:3>20m<EOR>")], &[("q2", "")]));
        assert_eq!(world.steps, Vec::<String>::new());
        assert_eq!(world.progress, []);
        assert_eq!(outcome.ending, Ending::Done { note: None });
        assert_eq!(states(&outcome), [("q1", QsoState::Rejected)]);
        assert_eq!(outcome.summary().rejected, 1);

        // Everything this TQSL signed before: there is nothing new, and nobody is asked.
        let mut world = self::world();
        world.verdicts = vec![("DL1ABC", Verdict::SignedBefore)];
        let outcome = world.perform(sync(&[("q1", CW)], &[]));
        assert_eq!(world.steps, ["sign compliant 1", "sign all 1"]);
        assert_eq!(states(&outcome), [("q1", QsoState::Uploaded)]);
        assert_eq!(outcome.ending, Ending::Done { note: None });
    }

    #[test]
    fn the_operator_says_no_and_nothing_is_sent() {
        let mut world = world().replying(&[no()]);
        let outcome = world.perform(sync(&[("q1", CW)], &[]));
        assert_eq!(outcome.ending, Ending::Declined);
        assert_eq!(
            (outcome.status(), outcome.message.as_str()),
            (Status::Cancelled, "cancelled in the program")
        );
        assert_eq!(outcome.qsos, []);
        assert_eq!(world.steps, ["sign compliant 1", "ask 1"]);
    }

    #[test]
    fn an_answer_to_another_request_is_not_this_requests_answer() {
        let stale = Reply {
            request: "r0".into(),
            ..yes()
        };
        // "Send" pressed for a question that is gone, then "Cancel" for this one.
        let mut world = world().replying(&[stale.clone(), no()]);
        let outcome = world.perform(sync(&[("q1", CW)], &[]));
        assert_eq!(outcome.ending, Ending::Declined);
        assert_eq!(
            world.steps,
            ["sign compliant 1", "ask 1", "ask 1"],
            "the question stands until it is answered itself"
        );
        // And the other way about: this one's "Send" is the one that sends.
        let mut world = self::world().replying(&[stale, yes()]);
        let outcome = world.perform(sync(&[("q1", CW)], &[]));
        assert_eq!(outcome.ending, Ending::Done { note: None });
        assert_eq!(
            world.steps,
            ["sign compliant 1", "ask 1", "ask 1", "upload DL1ABC"]
        );
    }

    /// `count` contacts with DL1ABC, a minute apart.
    fn batch(count: usize) -> Vec<(String, String)> {
        (0..count)
            .map(|i| {
                let time = format!("{:02}{:02}00", 10 + i / 60, i % 60);
                (
                    format!("q{i}"),
                    CW.replace("<TIME_ON:6>101500", &format!("<TIME_ON:6>{time}")),
                )
            })
            .collect()
    }

    fn sync_of(upload: &[(String, String)], check: &[(&str, &str)]) -> Sync {
        let upload: Vec<(&str, &str)> = upload
            .iter()
            .map(|(id, adif)| (id.as_str(), adif.as_str()))
            .collect();
        sync(&upload, check)
    }

    #[test]
    fn a_small_batch_is_not_asked_about_once_the_operator_said_so() {
        let quiet = || {
            let mut world = world();
            world.stations[0].quiet = true;
            world
        };
        let mut world = quiet();
        let outcome = world.perform(sync(&[("q1", CW)], &[]));
        assert_eq!(world.steps, ["sign compliant 1", "upload DL1ABC"]);
        assert_eq!(
            world.progress,
            [
                (Stage::Sign, 0, 1),
                (Stage::Sign, 1, 1),
                (Stage::Upload, 0, 1),
                (Stage::Upload, 1, 1)
            ],
            "no waiting for the operator is announced"
        );
        assert_eq!(states(&outcome), [("q1", QsoState::Uploaded)]);

        // A hundred contacts are a small batch, a hundred and one are not.
        let mut world = quiet();
        world.perform(sync_of(&batch(QUIET_BATCH), &[]));
        assert_eq!(world.steps.len(), 2, "{:?}", world.steps);
        assert!(world.steps[1].starts_with("upload DL1ABC DL1ABC"));
        let mut world = quiet().replying(&[yes()]);
        world.perform(sync_of(&batch(QUIET_BATCH + 1), &[]));
        assert_eq!(world.steps[..2], ["sign compliant 101", "ask 101"]);
        // Twins count as the contacts they are, not as the one record.
        let mut twins = batch(QUIET_BATCH);
        twins.push(("twin".into(), CW.into()));
        let mut world = quiet().replying(&[yes()]);
        world.perform(sync_of(&twins, &[]));
        assert_eq!(world.steps[..2], ["sign compliant 100", "ask 101"]);

        // A login LoTW refused: that is a reason to ask, whatever was ticked.
        let page = "<HTML><BODY><P>Username/password incorrect</P></BODY></HTML>";
        let mut world = quiet().replying(&[yes()]);
        world.login = Login::Ready;
        world.lotw = Some(Ok(page.into()));
        world.perform(sync(&[("q1", CW)], &[]));
        assert_eq!(
            world.steps,
            ["report", "sign compliant 1", "ask 1", "upload DL1ABC"]
        );
        assert_eq!(
            world.questions[0].compared,
            Compared::Failed(report::Failure::Refused(
                "Username/password incorrect".into()
            ))
        );
        // And so is LoTW not answering at all.
        let mut world = quiet().replying(&[no()]);
        world.login = Login::Ready;
        world.lotw = Some(Err(report::Network::TimedOut));
        world.perform(sync(&[("q1", CW)], &[]));
        assert_eq!(
            world.questions[0].compared,
            Compared::Failed(report::Failure::Network(report::Network::TimedOut))
        );
        // A comparison that went well is none.
        let mut world = quiet();
        world.login = Login::Ready;
        world.lotw = Some(Ok(EMPTY.into()));
        world.perform(sync(&[("q1", CW)], &[]));
        assert_eq!(world.steps, ["report", "sign compliant 1", "upload DL1ABC"]);
        // Without the tick everything is asked about.
        let mut world = self::world().replying(&[yes()]);
        world.perform(sync(&[("q1", CW)], &[]));
        assert_eq!(world.steps[1], "ask 1");
    }

    #[test]
    fn a_saved_login_without_its_password_is_a_comparison_that_failed() {
        // Never "no login": the operator set a comparison up, and is told that it did not
        // happen, whatever was ticked.
        let mut world = world().replying(&[yes()]);
        world.stations[0].quiet = true;
        world.login = Login::NoPassword;
        let outcome = world.perform(sync(&[("q1", CW)], &[("q2", FT8)]));
        assert_eq!(
            world.steps,
            ["sign compliant 1", "ask 1", "upload DL1ABC"],
            "LoTW is not asked: there is nothing to ask it with"
        );
        let failed = report::Failure::NoPassword;
        assert_eq!(
            world.questions[0].compared,
            Compared::Failed(failed.clone())
        );
        assert_eq!(
            outcome.ending,
            Ending::Done {
                note: Some(Note::Failed(failed))
            }
        );
        assert_eq!(states(&outcome), [("q1", QsoState::Uploaded)]);
        // With no login saved the same request goes unasked, and has nothing to say.
        let mut world = self::world();
        world.stations[0].quiet = true;
        let outcome = world.perform(sync(&[("q1", CW)], &[("q2", FT8)]));
        assert_eq!(world.steps, ["sign compliant 1", "upload DL1ABC"]);
        assert_eq!(outcome.ending, Ending::Done { note: None });
    }

    #[test]
    fn a_contact_lotw_may_hold_under_another_band_or_time_is_always_asked_about() {
        // LoTW has DL1ABC at that very minute, on 40 m. The log says 20 m.
        let lotw = held("DL1ABC", "40M", "CW", "20261220", "101500", false);
        let quiet = |lotw: &str| {
            let mut world = world_with_lotw(lotw);
            world.stations[0].quiet = true;
            world
        };
        let mut world = quiet(&lotw).replying(&[no()]);
        let outcome = world.perform(sync(&[("q1", CW), ("q2", FT8)], &[]));
        assert_eq!(world.steps, ["report", "sign compliant 2", "ask 2"]);
        let question = &world.questions[0];
        assert_eq!(question.compared, Compared::Yes);
        assert_eq!(question.near, 1);
        let at = instant("20261220", "101500").unwrap();
        assert_eq!(
            question.near_shown,
            [Near {
                call: "DL1ABC".into(),
                logged: Seen {
                    band: "20M".into(),
                    mode: "CW".into(),
                    at,
                },
                held: Seen {
                    band: "40M".into(),
                    mode: "CW".into(),
                    at,
                },
            }]
        );
        assert_eq!(outcome.ending, Ending::Declined);

        // Once TQSL says it signed that contact before, there is nothing left to wonder about.
        let mut world = quiet(&lotw);
        world.verdicts = vec![("DL1ABC", Verdict::SignedBefore)];
        world.perform(sync(&[("q1", CW), ("q2", FT8)], &[]));
        assert_eq!(
            world.steps,
            ["report", "sign compliant 2", "sign all 1", "upload SP9XYZ"]
        );

        // Seven such contacts, one of them logged twice: all are counted, five are shown.
        let records: Vec<(String, String, String)> = (0..7)
            .map(|i| {
                let call = format!("DL{i}ABC");
                (
                    format!("q{i}"),
                    CW.replace("DL1ABC", &call)
                        .replace("<MODE:2>CW", "<MODE:4>MFSK<SUBMODE:3>FT4"),
                    call,
                )
            })
            .collect();
        let listed: Vec<(&str, &str, &str, &str, &str, bool)> = records
            .iter()
            .map(|(_, _, call)| (call.as_str(), "40M", "FT4", "20261220", "101500", false))
            .collect();
        let mut upload: Vec<(String, String)> = records
            .iter()
            .map(|(id, adif, _)| (id.clone(), adif.clone()))
            .collect();
        upload.push(("twin".into(), records[6].1.clone()));
        let mut world = quiet(&answer(&listed)).replying(&[no()]);
        world.perform(sync_of(&upload, &[]));
        let question = &world.questions[0];
        assert_eq!((question.count, question.near), (8, 8));
        assert_eq!(question.near_shown.len(), NEAR_SHOWN);
        assert_eq!(question.near_shown[4].call, "DL4ABC");
        assert_eq!(
            question.near_shown[0].logged.mode, "FT4",
            "as the operator knows it"
        );
        assert_eq!(question.modes, [("FT4".to_string(), 8)]);
    }

    #[test]
    fn an_empty_list_where_the_site_has_contacts_as_sent_is_always_asked_about() {
        let quiet = || {
            let mut world = world_with_lotw(EMPTY);
            world.stations[0].quiet = true;
            world
        };
        let mut world = quiet().replying(&[yes()]);
        let outcome = world.perform(sync(&[("q1", CW)], &[("q2", FT8)]));
        assert_eq!(
            world.steps,
            ["report", "sign compliant 1", "ask 1", "upload DL1ABC"]
        );
        assert_eq!(world.questions[0].compared, Compared::NothingHeld);
        assert_eq!(
            states(&outcome),
            [("q2", QsoState::Absent), ("q1", QsoState::Uploaded)]
        );
        assert_eq!(
            outcome.ending,
            Ending::Done {
                note: Some(Note::NothingHeld)
            }
        );
        // A first run has nothing sent before: an empty list is what LoTW should say.
        let mut world = quiet();
        let outcome = world.perform(sync(&[("q1", CW)], &[]));
        assert_eq!(world.steps, ["report", "sign compliant 1", "upload DL1ABC"]);
        assert_eq!(outcome.ending, Ending::Done { note: None });
        // A contact asked about that cannot be read is none the site has as sent.
        let mut world = quiet();
        world.perform(sync(&[("q1", CW)], &[("q2", "<band:3>20m<EOR>")]));
        assert_eq!(world.steps, ["report", "sign compliant 1", "upload DL1ABC"]);
    }

    #[test]
    fn the_same_contact_logged_twice_is_one_record_and_two_answers() {
        let again = CW.replace("<FREQ:6>14.025", "<FREQ:7>14.0251");
        let mut world = world().replying(&[yes()]);
        let outcome = world.perform(sync(&[("q1", CW), ("q2", &again), ("q3", FT8)], &[]));
        assert_eq!(
            world.steps,
            ["sign compliant 2", "ask 3", "upload DL1ABC SP9XYZ"]
        );
        assert_eq!(
            world.questions[0].modes,
            [("CW".to_string(), 2), ("FT8".to_string(), 1)],
            "most first"
        );
        assert_eq!(
            states(&outcome),
            [
                ("q1", QsoState::Uploaded),
                ("q2", QsoState::Uploaded),
                ("q3", QsoState::Uploaded)
            ]
        );
        // Of two modes as many, the one first by its name is first.
        let mut world = self::world().replying(&[no()]);
        world.perform(sync(&[("q3", FT8), ("q1", CW)], &[]));
        assert_eq!(
            world.questions[0].modes,
            [("CW".to_string(), 1), ("FT8".to_string(), 1)]
        );
        let (first, last) = (world.questions[0].first, world.questions[0].last);
        assert_eq!(first, instant("20261220", "101500").unwrap());
        assert_eq!(last, instant("20261221", "081200").unwrap());

        // Twins TQSL refuses, or signed before, are refused and taken as sent together.
        let mut world = self::world();
        world.verdicts = vec![
            ("DL1ABC", Verdict::Refused(None)),
            ("SP9XYZ", Verdict::SignedBefore),
        ];
        let ft8_again = FT8.replace("<BAND:3>40m", "<BAND:3>40m<FREQ:5>7.074");
        let outcome = world.perform(sync(
            &[("q1", CW), ("q2", &again), ("q3", FT8), ("q4", &ft8_again)],
            &[],
        ));
        assert_eq!(world.steps, ["sign compliant 2", "sign all 2"]);
        assert_eq!(
            states(&outcome),
            [
                ("q1", QsoState::Rejected),
                ("q2", QsoState::Rejected),
                ("q3", QsoState::Uploaded),
                ("q4", QsoState::Uploaded)
            ]
        );
        assert_eq!(
            of(&outcome, "q2").message.as_deref(),
            Some("TQSL does not sign this record"),
            "TQSL's reason is in a language that cannot be shown"
        );
        let summary = outcome.summary();
        assert_eq!(
            (summary.uploaded, summary.signed_before, summary.rejected),
            (0, 2, 2)
        );
        // Twins LoTW holds at another time are counted as the contacts they are.
        let mut world = world_with_lotw(&held("DL1ABC", "20M", "CW", "20261220", "101400", false))
            .replying(&[no()]);
        world.perform(sync(&[("q1", CW), ("q2", &again), ("q3", FT8)], &[]));
        let question = &world.questions[0];
        assert_eq!((question.in_lotw, question.other_time), (2, 2));
    }

    /// Two contacts with one station in one minute: TQSL is given them in two files.
    fn two_files() -> Sync {
        let later = CW.replace("<TIME_ON:6>101500", "<TIME_ON:6>101530");
        sync(&[("q1", CW), ("q2", &later)], &[])
    }

    #[test]
    fn a_record_tqsl_cannot_hold_is_refused_before_it() {
        // A band or a mode longer than TQSL's reader holds stops it in the middle of the record:
        // it names the record without the field, or signs what it had read of it. Such a record
        // is refused here, and the others go.
        let band = FT8.replace("<BAND:3>40m", "<BAND:8>160meter");
        let submode = FT4.replace("<SUBMODE:3>FT4", "<SUBMODE:17>ABCDEFGHIJKLMNOPQ");
        let mut world = world().replying(&[yes()]);
        let outcome = world.perform(sync(&[("q1", CW), ("q2", &band), ("q3", &submode)], &[]));
        assert_eq!(world.steps, ["sign compliant 1", "ask 1", "upload DL1ABC"]);
        assert_eq!(outcome.ending, Ending::Done { note: None });
        assert_eq!(
            states(&outcome),
            [
                ("q2", QsoState::Rejected),
                ("q3", QsoState::Rejected),
                ("q1", QsoState::Uploaded),
            ]
        );
        assert_eq!(
            of(&outcome, "q2").message.as_deref(),
            Some("the record has no band, or not one as ADIF writes them (20M, 70CM)")
        );
        assert_eq!(
            of(&outcome, "q3").message.as_deref(),
            Some("the record has no mode, or not one as ADIF writes them")
        );
    }

    #[test]
    fn a_failure_keeps_what_was_done_before_it() {
        // TQSL cannot test sign: nothing is known, and nobody is asked.
        let mut world = world();
        world.meddle = Some(Box::new(|_, _| {
            Ok(tqsl::Ran {
                code: Some(5),
                said: b"Callsign Certificate has expired\nFinal Status: Error(5)\n".to_vec(),
                signed: Vec::new(),
            })
        }));
        let outcome = world.perform(sync(&[("q1", CW)], &[]));
        assert_eq!(world.steps, ["sign compliant 1"]);
        assert_eq!(
            outcome.ending,
            Ending::Tqsl(tqsl::Failure::Ended {
                code: Some(5),
                said: "Callsign Certificate has expired".into()
            })
        );
        assert_eq!(
            (outcome.status(), outcome.message.as_str()),
            (
                Status::Failed,
                "TQSL error: check the callsign certificate and the Station Location. TQSL: \
                 Callsign Certificate has expired"
            )
        );
        assert_eq!(outcome.qsos, []);

        // Nor for a callsign TQSL has no valid certificate for, which it ends as it does over a
        // log with nothing to sign in: no contact is called refused.
        let mut world = self::world();
        world.meddle = Some(Box::new(|_, _| {
            Ok(tqsl::Ran {
                code: Some(8),
                said: NO_CERTIFICATE.into(),
                signed: Vec::new(),
            })
        }));
        let outcome = world.perform(sync(&[("q1", CW)], &[]));
        assert_eq!(world.steps, ["sign compliant 1"]);
        assert_eq!(
            (outcome.status(), outcome.message.as_str()),
            (
                Status::Failed,
                "TQSL signed nothing and named no record: check that the callsign certificate is \
                 valid and that no other TQSL is signing a log right now. TQSL: There are no \
                 valid callsign certificates for callsign UR0TST in entity -NONE-. Signing \
                 aborted. No records output"
            )
        );
        assert_eq!(outcome.qsos, []);

        // The connection drops between two files of the upload: the first has gone.
        let mut world = self::world().replying(&[yes()]);
        world.meddle = Some(Box::new(|run, honest| {
            Ok(if run == 3 {
                tqsl::Ran {
                    code: Some(11),
                    ..tqsl::Ran::default()
                }
            } else {
                honest
            })
        }));
        let outcome = world.perform(two_files());
        assert_eq!(
            world.steps,
            [
                "sign compliant 1",
                "sign compliant 1",
                "ask 2",
                "upload DL1ABC",
                "upload DL1ABC"
            ]
        );
        assert_eq!(
            world.progress,
            [
                (Stage::Sign, 0, 2),
                (Stage::Sign, 1, 2),
                (Stage::Sign, 2, 2),
                (Stage::Confirm, 0, 0),
                (Stage::Upload, 0, 2),
                (Stage::Upload, 1, 2),
            ]
        );
        assert_eq!(
            (outcome.status(), outcome.message.as_str()),
            (Status::Failed, "no connection to LoTW")
        );
        assert_eq!(
            states(&outcome),
            [("q1", QsoState::Uploaded)],
            "and nothing about q2: the page sends it again"
        );

        // TQSL that cannot be started, and one that does not end.
        for (unrun, failure) in [
            (
                tqsl::Unrun::NotStarted("No such file or directory".into()),
                tqsl::Failure::NotStarted("No such file or directory".into()),
            ),
            (tqsl::Unrun::TimedOut, tqsl::Failure::TimedOut),
        ] {
            // In a test signing.
            let mut world = self::world();
            let given = unrun.clone();
            world.meddle = Some(Box::new(move |_, _| Err(given.clone())));
            let outcome = world.perform(sync(&[("q1", CW)], &[]));
            assert_eq!(outcome.ending, Ending::Tqsl(failure.clone()));
            assert_eq!(world.steps, ["sign compliant 1"]);
            // In the upload's second file.
            let mut world = self::world().replying(&[yes()]);
            world.meddle = Some(Box::new(move |run, honest| {
                if run == 3 {
                    Err(unrun.clone())
                } else {
                    Ok(honest)
                }
            }));
            let outcome = world.perform(two_files());
            assert_eq!(outcome.ending, Ending::Tqsl(failure));
            assert_eq!(states(&outcome), [("q1", QsoState::Uploaded)]);
        }
    }

    #[test]
    fn an_upload_says_what_became_of_each_contact() {
        // TQSL signs nothing of the first file after all, names its record and says 8: nothing
        // of it went, and the request goes on to the next.
        let mut world = world().replying(&[yes()]);
        world.meddle = Some(Box::new(|run, honest| {
            Ok(if run == 2 {
                let left_out = Contact::read(CW).unwrap();
                tqsl::Ran {
                    code: Some(8),
                    said: block("Previously Signed QSO detected", 2, &left_out).into_bytes(),
                    ..honest
                }
            } else {
                honest
            })
        }));
        let outcome = world.perform(two_files());
        assert_eq!(world.steps.len(), 5, "{:?}", world.steps);
        assert_eq!(
            states(&outcome),
            [("q1", QsoState::Rejected), ("q2", QsoState::Uploaded)]
        );
        assert_eq!(
            of(&outcome, "q1").message.as_deref(),
            Some("Previously Signed QSO detected")
        );
        assert_eq!(outcome.ending, Ending::Done { note: None });
        assert_eq!(
            world.progress[4..],
            [
                (Stage::Upload, 0, 2),
                (Stage::Upload, 1, 2),
                (Stage::Upload, 2, 2)
            ]
        );

        // The same 8 with no record named is TQSL not getting to the records: another TQSL is
        // signing a log, or the certificate is valid no longer. The upload ends there, and no
        // contact is called refused: the page sends them again.
        let mut world = self::world().replying(&[yes()]);
        world.meddle = Some(Box::new(|run, honest| {
            Ok(if run == 2 {
                tqsl::Ran {
                    code: Some(8),
                    said: b"Signing using Callsign UR3PKI, DXCC Entity UKRAINE\n\n\
                            No QSOs to upload\nFinal Status: No QSOs to upload(8)\n"
                        .to_vec(),
                    ..honest
                }
            } else {
                honest
            })
        }));
        let outcome = world.perform(two_files());
        assert_eq!(world.steps.len(), 4, "{:?}", world.steps);
        assert_eq!(
            outcome.ending,
            Ending::Tqsl(tqsl::Failure::Ended {
                code: Some(8),
                said: "Signing using Callsign UR3PKI, DXCC Entity UKRAINE No QSOs to upload".into()
            })
        );
        assert_eq!(outcome.status(), Status::Failed);
        assert_eq!(outcome.qsos, []);

        // LoTW takes the file, and TQSL names a record it left out of it, against what its
        // test said a moment before: that one did not go.
        let mut world = self::world().replying(&[yes()]);
        world.meddle = Some(Box::new(|run, honest| {
            Ok(if run == 1 {
                let left_out = Contact::read(FT8).unwrap();
                tqsl::Ran {
                    said: block("Invalid BAND (40M)", 3, &left_out).into_bytes(),
                    ..honest
                }
            } else {
                honest
            })
        }));
        let outcome = world.perform(sync(&[("q1", CW), ("q2", FT8)], &[]));
        assert_eq!(
            states(&outcome),
            [("q1", QsoState::Uploaded), ("q2", QsoState::Rejected)]
        );
        assert_eq!(
            of(&outcome, "q2").message.as_deref(),
            Some("Invalid BAND (40M)")
        );
    }

    #[test]
    fn an_exit_code_and_a_signed_file_that_disagree_end_the_request_with_nothing_sent() {
        // TQSL signed both contacts and says it signed some; then signs one and says all; then
        // names a contact it was not given.
        let stranger = Contact::read(FT4).unwrap();
        let lies: [Box<dyn Fn(tqsl::Ran) -> tqsl::Ran>; 4] = [
            Box::new(|honest| tqsl::Ran {
                code: Some(9),
                ..honest
            }),
            Box::new(|honest| tqsl::Ran {
                signed: tq7(&[&Contact::read(CW).unwrap()]).into_bytes(),
                ..honest
            }),
            Box::new(|honest| tqsl::Ran {
                signed: Vec::new(),
                ..honest
            }),
            Box::new(move |honest| tqsl::Ran {
                signed: tq7(&[&stranger]).into_bytes(),
                ..honest
            }),
        ];
        for lie in lies {
            let mut world = world().replying(&[yes()]);
            world.stations[0].quiet = true;
            world.meddle = Some(Box::new(move |_, honest| Ok(lie(honest))));
            let outcome = world.perform(sync(&[("q1", CW), ("q2", FT8)], &[]));
            assert_eq!(outcome.ending, Ending::Tqsl(tqsl::Failure::Mismatch));
            assert_eq!(outcome.status(), Status::Failed);
            assert_eq!(
                world.steps,
                ["sign compliant 2"],
                "nobody is asked and nothing is sent"
            );
            assert_eq!(outcome.qsos, []);
        }
        // The second pass is held to the same.
        let mut world = world();
        world.verdicts = vec![("DL1ABC", Verdict::SignedBefore)];
        world.meddle = Some(Box::new(|run, honest| {
            Ok(if run == 1 {
                tqsl::Ran {
                    code: Some(9),
                    ..honest
                }
            } else {
                honest
            })
        }));
        let outcome = world.perform(sync(&[("q1", CW), ("q2", FT8)], &[]));
        assert_eq!(outcome.ending, Ending::Tqsl(tqsl::Failure::Mismatch));
        assert_eq!(world.steps, ["sign compliant 2", "sign all 1"]);
    }

    #[test]
    fn nothing_is_signed_for_a_callsign_that_is_not_set_up() {
        let request = || sync(&[("q1", CW)], &[("q2", FT8)]);
        // Not ticked on the LoTW tab: TQSL is not even looked for.
        let mut world = world();
        world.stations[0].callsign = "UT0ABC".into();
        let outcome = world.perform(request());
        assert_eq!(outcome.ending, Ending::NotChosen);
        assert_eq!(
            (outcome.status(), outcome.station.as_deref()),
            (Status::Failed, Some("UR3PKI"))
        );
        assert_eq!((world.looked, world.steps.len()), (0, 0));
        assert_eq!(outcome.qsos, []);
        let mut world = self::world();
        world.stations.clear();
        assert_eq!(world.perform(request()).ending, Ending::NotChosen);

        // No TQSL, or one too old to test sign.
        for version in [None, Some("2.7.5".to_string())] {
            let mut world = self::world();
            world.install.version = version;
            let outcome = world.perform(request());
            assert_eq!(outcome.ending, Ending::NoTqsl);
            assert_eq!((world.looked, world.steps.len()), (1, 0));
        }

        // The Station Location is not in TQSL any more, is another callsign's, or cannot be
        // named on TQSL's command line.
        let gone = |change: &dyn Fn(&mut World)| {
            let mut world = self::world().replying(&[yes()]);
            world.stations[0].quiet = true;
            change(&mut world);
            let outcome = world.perform(request());
            assert_eq!(world.steps, Vec::<String>::new());
            assert_eq!(outcome.qsos, []);
            (outcome.ending, outcome.message)
        };
        let no_location = |name: &str| Ending::NoLocation { name: name.into() };
        assert_eq!(
            gone(&|world| world.install.locations.clear()),
            (
                no_location("Base"),
                "TQSL has no Station Location «Base» (UR3PKI)".to_string()
            )
        );
        assert_eq!(
            gone(&|world| world.stations[0].location = " Home ".into()).0,
            no_location("Home")
        );
        assert_eq!(
            gone(&|world| world.install.locations[0].call = "UT0ABC".into()).0,
            no_location("Base")
        );
        assert_eq!(
            gone(&|world| world.install.locations[0].choice = Choice::Unnameable).0,
            no_location("Base")
        );
        // Of two entries for a callsign the first is the one that counts.
        assert_eq!(
            gone(&|world| {
                let second = world.stations[0].clone();
                world.stations[0].location = "Elsewhere".into();
                world.stations.push(second);
            })
            .0,
            no_location("Elsewhere")
        );
    }

    #[test]
    fn what_a_page_is_offered_is_what_a_request_is_taken_for() {
        let mut world = world();
        world.install.locations.push(Location {
            name: "Дім".into(),
            call: "UT0ABC".into(),
            choice: Choice::Unnameable,
        });
        world.stations = [("ur3pki ", "Base"), ("UT0ABC", "Дім"), ("UT1AAA", "Base")]
            .into_iter()
            .map(|(callsign, location)| Station {
                callsign: callsign.into(),
                location: location.into(),
                quiet: true,
            })
            .collect();
        let offer = page::Offer::new(&world.install, &world.stations, world.login);
        assert_eq!(offer.stations, ["UR3PKI"]);
        for station in ["UR3PKI", "UT0ABC", "UT1AAA", "UT2BBB"] {
            let outcome = world.perform(frame(json!({ "id": "r1", "station": station })));
            assert_eq!(
                outcome.ending == Ending::Done { note: None },
                offer.stations.iter().any(|offered| offered == station),
                "{station}: {:?}",
                outcome.ending
            );
        }
    }

    #[test]
    fn a_frame_that_is_no_request_is_answered_by_its_id_or_not_at_all() {
        let mut world = world();
        let stations = world.stations.clone();
        let setup = Setup {
            lang: Lang::Uk,
            stations: &stations,
            login: Login::NotSaved,
            test_only: false,
        };
        assert_eq!(
            perform(frame(json!({ "station": "UR3PKI" })), &setup, &mut world),
            None
        );
        let outcome = perform(
            frame(json!({ "id": "r7", "station": "UR3PKI", "upload": "all of them" })),
            &setup,
            &mut world,
        )
        .unwrap();
        assert_eq!(
            outcome.ending,
            Ending::Unreadable(Unreadable::ListsMalformed)
        );
        assert_eq!(
            (outcome.request.as_str(), outcome.station.as_deref()),
            ("r7", None)
        );
        assert_eq!(
            outcome.message,
            "запит сторінки не читається: upload and check must be lists of {id, adif}"
        );
        assert_eq!(world.looked, 0);
        assert_eq!(
            serde_json::to_value(outcome.frame()).unwrap(),
            json!({
                "type": "lotw_result", "id": "r7", "status": "failed", "qsos": [],
                "message": "запит сторінки не читається: upload and check must be lists of \
                            {id, adif}",
            })
        );
        // The page gets its sentences in the program's language, a contact's included.
        world.lang = Lang::Uk;
        world.replies.push_back(no());
        let outcome = world.perform(sync(&[("q1", CW), ("q2", "")], &[]));
        assert_eq!(outcome.message, "скасовано у програмі");
        assert_eq!(
            of(&outcome, "q2").message.as_deref(),
            Some("у записі немає позивного кореспондента")
        );
        assert_eq!(states(&outcome), [("q2", QsoState::Rejected)]);
    }

    #[test]
    fn the_engine_turns_a_request_away_by_its_id_alone() {
        let outcome = Outcome::refused("r1", Ending::Busy, Lang::En);
        assert_eq!(
            serde_json::to_value(outcome.frame()).unwrap(),
            json!({
                "type": "lotw_result", "id": "r1", "status": "failed", "qsos": [],
                "message": "another request is being sent: wait for it to end",
            })
        );
        assert_eq!(outcome.station, None);
        assert_eq!(
            Outcome::refused("r1", Ending::NotOffered, Lang::Uk).message,
            "ця програма не надсилає в LoTW для цієї сторінки"
        );
        let summary = outcome.summary();
        assert_eq!(
            (summary.request.as_str(), summary.ending, summary.rejected),
            ("r1", Ending::Busy, 0)
        );
    }

    #[test]
    fn stop_always_stops() {
        let stopped = "stopped before sending: nothing went to LoTW";
        let with_lotw =
            || world_with_lotw(&held("OK1DEF", "20M", "FT4", "20261222", "070000", true));
        let request = || sync(&[("q1", CW), ("q2", FT8)], &[("q3", FT4)]);

        // Before anything, with no LoTW to wait for.
        let mut world = world();
        world.stopped.set(true);
        let outcome = world.perform(request());
        assert_eq!(
            (outcome.ending.clone(), outcome.message.as_str()),
            (Ending::Stopped, stopped)
        );
        assert_eq!(outcome.status(), Status::Cancelled);
        assert_eq!(world.steps, Vec::<String>::new());

        // While LoTW is being waited for: the wait ends, and nothing else begins.
        let mut world = with_lotw();
        world.stop_in = Some("report");
        let outcome = world.perform(request());
        assert_eq!(outcome.ending, Ending::Stopped);
        assert_eq!(world.steps, ["report"]);
        assert_eq!(outcome.qsos, []);
        // Just as LoTW answered: what it said is kept, and nothing else begins.
        let mut world = with_lotw();
        world.stop_after = Some("report");
        let outcome = world.perform(request());
        assert_eq!(outcome.ending, Ending::Stopped);
        assert_eq!(world.steps, ["report"]);
        assert_eq!(
            states(&outcome),
            [("q3", QsoState::Confirmed)],
            "a request that was stopped found a contact in LoTW all the same"
        );
        // The same with nothing left to do but answer: stopped is what the request was.
        let mut world = with_lotw();
        world.stop_after = Some("report");
        let outcome = world.perform(sync(&[], &[("q3", FT4)]));
        assert_eq!(outcome.ending, Ending::Stopped);
        assert_eq!(states(&outcome), [("q3", QsoState::Confirmed)]);

        // While TQSL test signs, and between its two passes.
        let mut world = self::world();
        world.stop_in = Some("sign");
        assert_eq!(world.perform(request()).ending, Ending::Stopped);
        assert_eq!(world.steps, ["sign compliant 2"]);
        let mut world = self::world();
        world.verdicts = vec![("DL1ABC", Verdict::SignedBefore)];
        world.stop_after = Some("sign compliant");
        assert_eq!(world.perform(request()).ending, Ending::Stopped);
        assert_eq!(world.steps, ["sign compliant 2"]);
        let mut world = self::world();
        world.verdicts = vec![("DL1ABC", Verdict::SignedBefore)];
        world.stop_in = Some("sign all");
        assert_eq!(world.perform(request()).ending, Ending::Stopped);
        assert_eq!(world.steps, ["sign compliant 2", "sign all 1"]);

        // While the operator is asked.
        let mut world = self::world().replying(&[yes()]);
        world.stop_in = Some("ask");
        assert_eq!(world.perform(request()).ending, Ending::Stopped);
        assert_eq!(world.steps, ["sign compliant 2", "ask 2"]);

        // Right after "Send", before TQSL is started to send: nothing went.
        let mut world = self::world().replying(&[yes()]);
        world.stop_after = Some("ask");
        let outcome = world.perform(request());
        assert_eq!(outcome.ending, Ending::Stopped);
        assert_eq!(world.steps, ["sign compliant 2", "ask 2"]);
        assert_eq!(outcome.qsos, []);
        // The same where nobody is asked.
        let mut world = self::world();
        world.stations[0].quiet = true;
        world.stop_after = Some("sign");
        assert_eq!(world.perform(request()).ending, Ending::Stopped);
        assert_eq!(world.steps, ["sign compliant 2"]);

        // While TQSL is sending: it is ended, and what LoTW took by then nobody knows.
        let mut world = self::world().replying(&[yes()]);
        world.stop_in = Some("upload");
        let outcome = world.perform(request());
        assert_eq!(
            (outcome.ending.clone(), outcome.message.as_str()),
            (
                Ending::StoppedSending,
                "stopped while sending: the next sync will show what LoTW had taken"
            )
        );
        assert_eq!(outcome.status(), Status::Cancelled);
        assert_eq!(
            world.steps,
            ["sign compliant 2", "ask 2", "upload DL1ABC SP9XYZ"]
        );
        assert_eq!(outcome.qsos, []);
        // Between two files of an upload: the first has gone, the second is not begun.
        let mut world = self::world().replying(&[yes()]);
        world.stop_after = Some("upload");
        let outcome = world.perform(two_files());
        assert_eq!(outcome.ending, Ending::StoppedSending);
        assert_eq!(world.steps[3..], ["upload DL1ABC"]);
        assert_eq!(states(&outcome), [("q1", QsoState::Uploaded)]);
    }

    #[test]
    fn the_page_going_away_ends_a_request_until_the_operator_has_answered() {
        let request = || sync(&[("q1", CW)], &[]);
        let sent = [("q1", QsoState::Uploaded)];

        // While LoTW is waited for, while TQSL test signs, while the operator is asked.
        let mut world = world_with_lotw(EMPTY);
        world.gone_in = Some("report");
        assert_eq!(world.perform(request()).ending, Ending::Stopped);
        assert_eq!(world.steps, ["report"]);
        let mut world = self::world();
        world.gone_in = Some("sign");
        assert_eq!(world.perform(request()).ending, Ending::Stopped);
        assert_eq!(world.steps, ["sign compliant 1"]);
        let mut world = self::world().replying(&[yes()]);
        world.gone_in = Some("ask");
        let outcome = world.perform(request());
        assert_eq!(outcome.ending, Ending::Stopped);
        assert_eq!(world.steps, ["sign compliant 1", "ask 1"]);
        assert_eq!(outcome.qsos, []);
        // Where nobody is asked: before TQSL is started to send.
        let mut world = self::world();
        world.stations[0].quiet = true;
        world.gone_after = Some("sign");
        assert_eq!(world.perform(request()).ending, Ending::Stopped);
        assert_eq!(world.steps, ["sign compliant 1"]);

        // After the operator's "Send" the request goes to its end: an upload is better finished
        // than cut, and the next request will find the contacts signed before.
        let mut world = self::world().replying(&[yes()]);
        world.gone_after = Some("ask");
        let outcome = world.perform(request());
        assert_eq!(outcome.ending, Ending::Done { note: None });
        assert_eq!(states(&outcome), sent);
        let mut world = self::world().replying(&[yes()]);
        world.gone_in = Some("upload");
        let outcome = world.perform(request());
        assert_eq!(outcome.ending, Ending::Done { note: None });
        assert_eq!(states(&outcome), sent);
        // Between two files of an upload as well.
        let mut world = self::world().replying(&[yes()]);
        world.gone_after = Some("upload");
        let outcome = world.perform(two_files());
        assert_eq!(outcome.ending, Ending::Done { note: None });
        assert_eq!(world.steps[3..], ["upload DL1ABC", "upload DL1ABC"]);
    }

    #[test]
    fn a_test_run_does_everything_but_send() {
        let mut world = world().replying(&[yes()]);
        world.test_only = true;
        let outcome = world.perform(sync(&[("q1", CW), ("q2", "")], &[]));
        assert_eq!(world.steps, ["sign compliant 1", "ask 1"]);
        assert!(world.questions[0].test_only);
        assert_eq!(outcome.ending, Ending::Tested { note: None });
        assert_eq!(
            (outcome.status(), outcome.message.as_str()),
            (Status::Done, "Test run: nothing was sent to LoTW.")
        );
        assert_eq!(
            of(&outcome, "q1").message.as_deref(),
            Some("test run: TQSL would sign this contact; nothing was sent to LoTW")
        );
        assert_eq!(of(&outcome, "q1").state, QsoState::Rejected);
        assert_eq!(outcome.held_back, 1);
        let summary = outcome.summary();
        assert_eq!(
            (summary.rejected, summary.held_back, summary.uploaded),
            (1, 1, 0),
            "what was held back is not counted as refused"
        );
        // Nor where the operator is not asked.
        let mut world = self::world();
        world.test_only = true;
        world.stations[0].quiet = true;
        let again = CW.replace("<FREQ:6>14.025", "<FREQ:7>14.0251");
        let outcome = world.perform(sync(&[("q1", CW), ("q2", &again)], &[]));
        assert_eq!(world.steps, ["sign compliant 1"]);
        assert_eq!(outcome.held_back, 2);
        assert_eq!(outcome.ending, Ending::Tested { note: None });
        // The operator may still say no.
        let mut world = self::world().replying(&[no()]);
        world.test_only = true;
        assert_eq!(
            world.perform(sync(&[("q1", CW)], &[])).ending,
            Ending::Declined
        );
    }

    #[test]
    fn what_the_interfaces_are_shown_travels_as_data() {
        let mut world = world_with_lotw(&held("DL1ABC", "40M", "CW", "20261220", "101500", false))
            .replying(&[yes()]);
        let outcome = world.perform(sync(&[("q1", CW)], &[]));
        let question = serde_json::to_value(&world.questions[0]).unwrap();
        assert_eq!(
            question,
            json!({
                "request": "r1", "station": "UR3PKI", "location": "Base", "count": 1,
                "first": 1_797_761_700, "last": 1_797_761_700, "modes": [["CW", 1]],
                "in_lotw": 0, "other_time": 0, "signed_before": 0, "refused": 0, "near": 1,
                "near_shown": [{
                    "call": "DL1ABC",
                    "logged": { "band": "20M", "mode": "CW", "at": 1_797_761_700 },
                    "held": { "band": "40M", "mode": "CW", "at": 1_797_761_700 },
                }],
                "compared": "yes", "test_only": false,
            })
        );
        assert_eq!(
            serde_json::from_value::<Question>(question).unwrap(),
            world.questions[0]
        );
        let summary = serde_json::to_value(outcome.summary()).unwrap();
        assert_eq!(
            summary,
            json!({
                "request": "r1", "station": "UR3PKI", "ending": { "done": { "note": null } },
                "uploaded": 1, "signed_before": 0, "in_lotw": 0, "confirmed": 0, "absent": 0,
                "rejected": 0, "held_back": 0,
            })
        );
        assert_eq!(
            serde_json::from_value::<Summary>(summary).unwrap(),
            outcome.summary()
        );
        // An answer from an interface, and what a comparison may have come to.
        let reply: Reply = serde_json::from_value(
            json!({ "request": "r1", "answer": { "send": { "quiet": true } } }),
        )
        .unwrap();
        assert_eq!(reply.answer, Answer::Send { quiet: true });
        assert_eq!(
            serde_json::to_value(Answer::Cancel).unwrap(),
            json!("cancel")
        );
        assert_eq!(
            serde_json::to_value([
                Compared::NoLogin,
                Compared::NothingHeld,
                Compared::Failed(report::Failure::Network(report::Network::Status(503))),
                Compared::Failed(report::Failure::Refused("no".into())),
            ])
            .unwrap(),
            json!([
                "no_login",
                "nothing_held",
                { "failed": { "network": { "status": 503 } } },
                { "failed": { "refused": "no" } },
            ])
        );
        assert_eq!(
            serde_json::to_value(Ending::Tqsl(tqsl::Failure::Ended {
                code: Some(11),
                said: String::new()
            }))
            .unwrap(),
            json!({ "tqsl": { "ended": { "code": 11, "said": "" } } })
        );
    }

    proptest! {
        /// However a request goes, the world is asked for nothing it refuses, each contact is
        /// answered once at most, one that was to go is left without an answer only by a request
        /// that did not end well, and the numbers the interfaces show are those of the answers.
        #[test]
        fn however_a_request_goes_it_does_only_what_it_may(
            upload in proptest::collection::vec(0..8_usize, 0..7),
            check in proptest::collection::vec(0..8_usize, 0..4),
            verdicts in proptest::collection::vec(0..4_u8, 3),
            (login, lotw) in (0..3_usize, 0..6_u8),
            replies in proptest::collection::vec((any::<bool>(), any::<bool>()), 0..3),
            (quiet, test_only, set_up) in (any::<bool>(), any::<bool>(), 0..8_u8),
            stop in proptest::option::of((any::<bool>(), 0..4_usize)),
            gone in proptest::option::of((any::<bool>(), 0..4_usize)),
            meddled in proptest::option::of((0..4_usize, 0..4_u8)),
        ) {
            const STEPS: [&str; 4] = ["report", "sign", "ask", "upload"];
            let mut world = world();
            world.stations[0].quiet = quiet;
            world.test_only = test_only;
            // Mostly a callsign that is set up; or one that is not ticked, whose Station
            // Location TQSL does not have, or with a TQSL too old.
            match set_up {
                0 => world.stations.clear(),
                1 => world.stations[0].location = "Elsewhere".into(),
                2 => world.install.version = Some("2.7.5".into()),
                _ => {}
            }
            world.login = [Login::NotSaved, Login::NoPassword, Login::Ready][login];
            if world.login == Login::Ready {
                let cw = ("DL1ABC", "20M", "CW", "20261220", "101500", false);
                let ft8 = ("SP9XYZ", "40M", "FT8", "20261221", "081200", true);
                world.lotw = Some(match lotw {
                    0 => Ok(EMPTY.to_string()),
                    1 => Ok(answer(&[cw])),
                    2 => Ok(answer(&[cw, ft8])),
                    3 => Ok("<HTML><BODY>Username/password incorrect</BODY></HTML>".to_string()),
                    4 => Ok(answer(&[cw, ft8]).replace("<APP_LoTW_EOF>", "")),
                    _ => Err(report::Network::NoConnection),
                });
            }
            world.verdicts = ["DL1ABC", "SP9XYZ", "OK1DEF"]
                .into_iter()
                .zip(verdicts)
                .map(|(call, verdict)| {
                    let verdict = match verdict {
                        0 => Verdict::New,
                        1 => Verdict::SignedBefore,
                        2 => Verdict::Refused(Some("Invalid MODE".into())),
                        _ => Verdict::Refused(None),
                    };
                    (call, verdict)
                })
                .collect();
            // Answers to this request's question and to another's. The last is this one's.
            world.replies = replies
                .into_iter()
                .map(|(this, send)| Reply {
                    request: if this { "r1" } else { "r0" }.into(),
                    answer: if send {
                        Answer::Send { quiet: false }
                    } else {
                        Answer::Cancel
                    },
                })
                .chain([no()])
                .collect();
            let step = |(after, step): (bool, usize)| (after, STEPS[step]);
            match stop.map(step) {
                Some((true, step)) => world.stop_after = Some(step),
                Some((false, step)) => world.stop_in = Some(step),
                None => {}
            }
            match gone.map(step) {
                Some((true, step)) => world.gone_after = Some(step),
                Some((false, step)) => world.gone_in = Some(step),
                None => {}
            }
            // One run of TQSL that ends otherwise than an honest one.
            if let Some((run, how)) = meddled {
                world.meddle = Some(Box::new(move |number, honest: tqsl::Ran| match how {
                    _ if number != run => Ok(honest),
                    0 => Ok(tqsl::Ran {
                        code: Some(9),
                        ..honest
                    }),
                    1 => Ok(tqsl::Ran {
                        signed: Vec::new(),
                        ..honest
                    }),
                    2 => Ok(tqsl::Ran {
                        code: None,
                        ..honest
                    }),
                    _ => Err(tqsl::Unrun::TimedOut),
                }));
            }
            let record = |drawn: usize| match drawn {
                0 => CW.to_string(),
                1 => FT8.to_string(),
                2 => FT4.to_string(),
                // The first again: half a minute later, which is another file for TQSL, five
                // minutes later, and on another band.
                3 => CW.replace("<TIME_ON:6>101500", "<TIME_ON:6>101530"),
                4 => CW.replace("<TIME_ON:6>101500", "<TIME_ON:6>102000"),
                5 => CW
                    .replace("<BAND:3>20m", "<BAND:3>40m")
                    .replace("<FREQ:6>14.025", "<FREQ:5>7.025"),
                // Another station's, and no contact at all.
                6 => CW.replace("UR3PKI", "UT0ABC"),
                _ => "<band:3>20m<EOR>".to_string(),
            };
            let items = |prefix: &str, drawn: &[usize]| -> Vec<(String, String)> {
                drawn
                    .iter()
                    .enumerate()
                    .map(|(number, drawn)| (format!("{prefix}{number}"), record(*drawn)))
                    .collect()
            };
            let (upload, check) = (items("u", &upload), items("c", &check));
            let asked_about: Vec<(&str, &str)> = check
                .iter()
                .map(|(id, adif)| (id.as_str(), adif.as_str()))
                .collect();
            let outcome = world.perform(sync_of(&upload, &asked_about));

            let mut answered: Vec<&str> = outcome.qsos.iter().map(|qso| qso.id.as_str()).collect();
            answered.sort_unstable();
            prop_assert!(
                answered.windows(2).all(|pair| pair[0] != pair[1]),
                "{answered:?}"
            );
            let known = |id: &&str| upload.iter().chain(&check).any(|(known, _)| known == id);
            prop_assert!(answered.iter().all(known), "{answered:?}");
            if matches!(outcome.ending, Ending::Done { .. } | Ending::Tested { .. }) {
                for (id, _) in &upload {
                    prop_assert!(answered.contains(&id.as_str()), "{id} of {answered:?}");
                }
            }
            prop_assert_eq!(
                outcome.message.is_empty(),
                outcome.ending == Ending::Done { note: None }
            );
            let shown = outcome.summary();
            prop_assert_eq!(
                shown.uploaded
                    + shown.signed_before
                    + shown.in_lotw
                    + shown.absent
                    + shown.rejected
                    + shown.held_back,
                outcome.qsos.len()
            );
            let sent = world.steps.iter().any(|step| step.starts_with("upload"));
            prop_assert!(sent || shown.uploaded == 0);
            // For a callsign that is not set up nothing begins, and TQSL is not looked for
            // where the callsign is not ticked.
            prop_assert!(set_up > 2 || world.steps.is_empty(), "{:?}", world.steps);
            prop_assert!(set_up > 0 || world.looked == 0);
        }
    }
}
