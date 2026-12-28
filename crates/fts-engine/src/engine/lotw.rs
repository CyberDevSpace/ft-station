// SPDX-License-Identifier: GPL-3.0-only
//! The engine's part in LoTW: who is offered it, and the one request in work.
//!
//! A log page of the site asks for contacts to be signed and sent (`lotw_sync`). One request is
//! worked at a time, on a thread of its own (`crate::lotw::request`), and the engine keeps what
//! the interfaces show of it: where it has got to and, above all, the question it asks the
//! operator, which lives here so that an interface that connects later is shown it. Nothing is
//! sent before that question is answered with "send", by an answer that names this request.
//!
//! LoTW is offered to the site's pages only while there is an interface to show the question on.
//! A "Stop" and an answer belong to the request in work when they come, and to no other: each
//! request has flags and an answers' channel of its own, made as it starts.

// The narrowing casts, allowed in the DSP, are watched where numbers come from outside.
#![warn(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_possible_wrap
)]

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use fts_core::lotw::page::{Lang, Offer, ProgressFrame};
use fts_core::lotw::report::Network;
use fts_core::lotw::run::{Answer, Ending, Outcome, Reply};
use fts_core::lotw::{Login, Sync as Frame, Unreadable};

use super::{Input, State};
use crate::api::{EngineEvent, LoginCheck, LotwRun, LotwStatus, Password};
use crate::lotw::secret::Secrets;
use crate::lotw::{self, Before, Ended, Errand, Looker, LotwOptions, Request, Told};
use crate::settings;
use crate::site::{self, Asked};

/// LoTW, as the engine keeps it.
pub(super) struct Lotw {
    options: Arc<LotwOptions>,
    secrets: Arc<Secrets>,
    /// The thread that looks for TQSL and keeps the password, from its first errand on.
    looker: Option<Looker>,
    /// What the interfaces are shown.
    status: LotwStatus,
    /// What they were last sent.
    shown: Option<LotwStatus>,
    /// The number of the last errand of the thread that looks: what an earlier one found is
    /// out of date when it comes.
    looks: u64,
    /// The pages of the program's own interface connected, as the application counts them.
    interfaces: usize,
    /// The request in work: there is one at the most.
    run: Option<Run>,
    /// The number of the next request.
    runs: u64,
    /// The check of the login LoTW is being asked for, by its number.
    checking: Option<u64>,
    checks: u64,
}

/// The request in work.
struct Run {
    /// What its thread tells carries this number: what a thread of an earlier request still
    /// tells is not taken for this one's.
    number: u64,
    /// The page that asked, until it goes.
    page: Option<u64>,
    /// The request's id.
    request: String,
    /// "Stop" was pressed.
    stop: Arc<AtomicBool>,
    /// The page that asked has gone.
    gone: Arc<AtomicBool>,
    /// The operator's answers to its question.
    answers: mpsc::Sender<Reply>,
    thread: JoinHandle<()>,
}

impl Lotw {
    pub(super) fn new(options: LotwOptions) -> Lotw {
        let secrets = Arc::new(options.secrets());
        Lotw {
            status: LotwStatus {
                test_only: options.test_only,
                ..LotwStatus::default()
            },
            options: Arc::new(options),
            secrets,
            looker: None,
            shown: None,
            looks: 0,
            interfaces: 0,
            run: None,
            runs: 0,
            checking: None,
            checks: 0,
        }
    }

    /// The origins of pages taken for the site's besides the site's own.
    pub(super) fn origins(&self) -> Vec<String> {
        self.options.site_origins.clone()
    }

    /// The request in work, if what a thread tells with this number is its.
    fn current(&mut self, number: u64) -> Option<&mut Run> {
        self.run.as_mut().filter(|run| run.number == number)
    }
}

impl State {
    /// What the program's surroundings decide about LoTW: given once, as the engine is made.
    pub(super) fn lotw_options(&mut self, options: LotwOptions) {
        self.lotw = Lotw::new(options);
    }

    /// As the engine starts: the interfaces are told what there is, and TQSL is looked for.
    pub(super) fn lotw_start(&mut self) {
        self.lotw_show();
        self.lotw_look(Before::Nothing);
    }

    /// As the engine stops: a request in work is stopped, and waited for a moment, so that TQSL
    /// is not left running over a folder that goes.
    pub(super) fn lotw_shutdown(&mut self) {
        self.lotw.looker = None;
        let Some(run) = self.lotw.run.take() else {
            return;
        };
        run.stop.store(true, Ordering::SeqCst);
        run.gone.store(true, Ordering::SeqCst);
        let until = Instant::now() + Duration::from_secs(3);
        while !run.thread.is_finished() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// The language the page of the site is written to: sentences are composed for it alone.
    fn lotw_lang(&self) -> Lang {
        match self.settings.lang {
            Some(settings::Lang::Uk) => Lang::Uk,
            _ => Lang::En,
        }
    }

    /// Whether a request is in work. A second request asks before it starts, and is answered
    /// [`Ending::Busy`]. An update of the program asks too ([`State::holds_update`]): one that
    /// restarts the program in the middle of an upload leaves the operator not knowing what
    /// went.
    pub(super) fn lotw_running(&self) -> bool {
        self.lotw.run.is_some()
    }

    /// Whether an update of the program is on its way, from the operator's "Update" on. A
    /// request asks before it starts, and is answered [`Ending::Updating`] while one is.
    fn update_running(&self) -> bool {
        self.update_status.step.is_some()
    }

    /// What the site's pages are told LoTW can do here: nothing while there is no interface to
    /// show the question on. The program's window always can; a program without one says how
    /// many of its pages are connected.
    pub(super) fn lotw_offer(&self) -> Option<Offer> {
        let shown = self.lotw.options.window || self.lotw.interfaces > 0;
        shown.then(|| {
            let lotw = &self.settings.lotw;
            let login = Login::of(&lotw.login, self.lotw.status.password.is_some());
            Offer::new(&self.lotw.status.tqsl, &lotw.stations, login)
        })
    }

    /// Tell the site's pages what LoTW can do here, if that has changed.
    fn lotw_announce(&self) {
        if let Some(site) = &self.site {
            site.offer(self.lotw_offer());
        }
    }

    /// Tell the interfaces what they show, if that has changed.
    fn lotw_show(&mut self) {
        if self.lotw.shown.as_ref() != Some(&self.lotw.status) {
            self.lotw.shown = Some(self.lotw.status.clone());
            self.events
                .send(EngineEvent::Lotw(self.lotw.status.clone()));
        }
    }

    /// The thread that looks, started for its first errand.
    fn lotw_looker(&mut self) -> Option<&Looker> {
        if self.lotw.looker.is_none() {
            let inputs = self.inputs.clone();
            let (options, secrets) = (self.lotw.options.clone(), self.lotw.secrets.clone());
            self.lotw.looker = Looker::start(options, secrets, move |told| {
                let _ = inputs.send(Input::Lotw(told));
            })
            .ok();
        }
        self.lotw.looker.as_ref()
    }

    /// Do this to the password, then look for TQSL and for the password of the settings' login:
    /// on the thread that looks, in the order asked.
    fn lotw_look(&mut self, before: Before) {
        self.lotw.looks += 1;
        let errand = Errand {
            number: self.lotw.looks,
            before,
            tqsl_path: self.settings.lotw.tqsl_path.clone(),
            login: self.settings.lotw.login.clone(),
        };
        if let Some(looker) = self.lotw_looker() {
            looker.ask(errand);
        }
    }

    /// The pages of the program's own interface connected, as the application says.
    pub(super) fn lotw_interfaces(&mut self, pages: usize) {
        self.lotw.interfaces = pages;
        self.lotw_announce();
    }

    /// The settings of LoTW changed.
    pub(super) fn lotw_settings(&mut self, old: &settings::Lotw) {
        let new = &self.settings.lotw;
        if !old.login.eq_ignore_ascii_case(&new.login) {
            // The password was the old login's.
            self.lotw.checking = None;
            self.lotw.status.login_check = None;
            self.lotw.status.password = None;
            let before = if old.login.is_empty() {
                Before::Nothing
            } else {
                Before::Forget(old.login.clone())
            };
            self.lotw_look(before);
        } else if old.tqsl_path != new.tqsl_path {
            self.lotw_look(Before::Nothing);
        }
        self.lotw_announce();
        self.lotw_show();
    }

    /// `EngineCommand::LotwPassword`.
    pub(super) fn lotw_password(&mut self, password: Password) {
        let login = self.settings.lotw.login.clone();
        // A password is kept for a login.
        if login.is_empty() {
            return;
        }
        self.lotw.checking = None;
        self.lotw.status.login_check = None;
        self.lotw_look(if password.is_empty() {
            Before::Forget(login)
        } else {
            Before::Store(password)
        });
        self.lotw_show();
    }

    /// `EngineCommand::LotwFindTqsl`.
    pub(super) fn lotw_find_tqsl(&mut self) {
        self.lotw_look(Before::Nothing);
    }

    /// `EngineCommand::LotwCheckLogin`: one check at a time.
    pub(super) fn lotw_check_login(&mut self) {
        let login = self.settings.lotw.login.clone();
        if login.is_empty() || self.lotw.checking.is_some() {
            return;
        }
        let check = self.lotw.checks;
        self.lotw.checks += 1;
        let mark = self.lotw_looker().map(Looker::mark);
        let inputs = self.inputs.clone();
        let (options, secrets) = (self.lotw.options.clone(), self.lotw.secrets.clone());
        let asked = lotw::check_login(check, login, mark, options, secrets, move |told| {
            let _ = inputs.send(Input::Lotw(told));
        });
        self.lotw.status.login_check = Some(match asked {
            Ok(()) => {
                self.lotw.checking = Some(check);
                LoginCheck::Checking
            }
            Err(_) => LoginCheck::Failed(Network::Other),
        });
        self.lotw_show();
    }

    /// `EngineCommand::LotwAnswer`: the operator's answer to the question of the request in
    /// work. An answer to any other request is dropped here, and so is one that comes when
    /// nothing is asked: it is not kept for a request to come.
    pub(super) fn lotw_answer(&mut self, reply: Reply) {
        let Some(run) = &self.lotw.run else { return };
        let Some(question) = &self.lotw.status.question else {
            return;
        };
        if reply.request != run.request || question.request != run.request {
            return;
        }
        let quiet = matches!(reply.answer, Answer::Send { quiet: true });
        let station = question.station.clone();
        let _ = run.answers.send(reply);
        self.lotw.status.question = None;
        self.lotw_show();
        // "Do not ask again" is the callsign's, from this answer on.
        if quiet {
            self.change(|s| {
                let entry = s
                    .lotw
                    .stations
                    .iter_mut()
                    .find(|entry| entry.callsign.trim().eq_ignore_ascii_case(&station));
                if let Some(entry) = entry {
                    entry.quiet = true;
                }
            });
        }
    }

    /// `EngineCommand::LotwStop`: the request in work is stopped. With none in work nothing is
    /// done, and nothing is remembered for the next.
    pub(super) fn lotw_stop(&self) {
        if let Some(run) = &self.lotw.run {
            run.stop.store(true, Ordering::SeqCst);
        }
    }

    /// Send a frame to the page that asked.
    fn lotw_tell(&self, page: u64, frame: &impl serde::Serialize) {
        if let Some(site) = &self.site {
            site.tell(page, site::stamped(frame, &site::now_iso()));
        }
    }

    /// Answer a request that is not taken up, by its id.
    fn lotw_refuse(&self, page: u64, id: &str, ending: Ending) {
        let outcome = Outcome::refused(id, ending, self.lotw_lang());
        self.lotw_tell(page, &outcome.frame());
    }

    /// What a page asked of LoTW, or that a page has gone.
    pub(super) fn lotw_asked(&mut self, asked: Asked) {
        match asked {
            Asked::Gone { page } => {
                // The request of a page that has gone is not sent for it.
                if let Some(run) = &mut self.lotw.run
                    && run.page == Some(page)
                {
                    run.page = None;
                    run.gone.store(true, Ordering::SeqCst);
                }
            }
            Asked::Stranger { page, id } => self.lotw_refuse(page, &id, Ending::NotOffered),
            Asked::Unread { page, id } => {
                let ending = if self.lotw_offer().is_some() {
                    Ending::Unreadable(Unreadable::Broken)
                } else {
                    Ending::NotOffered
                };
                self.lotw_refuse(page, &id, ending);
            }
            Asked::Sync { page, frame } => self.lotw_request(page, *frame),
        }
    }

    /// A request of the site's page: refused at once when it cannot be taken up, and otherwise
    /// started on a thread of its own.
    fn lotw_request(&mut self, page: u64, frame: Frame) {
        // A request without an id has nobody to answer.
        let Some(id) = frame.id().map(str::to_string) else {
            return;
        };
        let refused = if self.lotw_offer().is_none() {
            Some(Ending::NotOffered)
        } else if self.update_running() {
            Some(Ending::Updating)
        } else if self.lotw_running() {
            Some(Ending::Busy)
        } else {
            None
        };
        if let Some(ending) = refused {
            self.lotw_refuse(page, &id, ending);
            return;
        }
        let number = self.lotw.runs;
        self.lotw.runs += 1;
        let station = frame.station();
        let (answers, rx) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let gone = Arc::new(AtomicBool::new(false));
        let options = self.lotw.options.clone();
        let request = Request {
            run: number,
            frame,
            lang: self.lotw_lang(),
            stations: self.settings.lotw.stations.clone(),
            login: self.settings.lotw.login.clone(),
            tqsl_path: self.settings.lotw.tqsl_path.clone(),
            work_dir: options.work_dir.clone().unwrap_or_else(|| self.dir.clone()),
            mark: self.lotw_looker().map(Looker::mark),
            options,
            secrets: self.lotw.secrets.clone(),
            stop: stop.clone(),
            gone: gone.clone(),
            answers: rx,
        };
        let inputs = self.inputs.clone();
        let thread = std::thread::Builder::new()
            .name("lotw".into())
            .spawn(move || {
                lotw::request(request, &|told| {
                    let _ = inputs.send(Input::Lotw(told));
                });
            });
        let Ok(thread) = thread else {
            self.lotw_refuse(page, &id, Ending::Fault);
            return;
        };
        self.lotw.status.run = Some(LotwRun {
            request: id.clone(),
            station,
            stage: None,
            done: 0,
            total: 0,
        });
        self.lotw.run = Some(Run {
            number,
            page: Some(page),
            request: id,
            stop,
            gone,
            answers,
            thread,
        });
        self.lotw_show();
    }

    /// What a thread of LoTW found or did.
    pub(super) fn lotw_told(&mut self, told: Told) {
        match told {
            Told::Found {
                look,
                found,
                password,
            } => {
                // The settings have changed since: the errand asked after them tells.
                if look != self.lotw.looks {
                    return;
                }
                self.lotw.status.tqsl_path = found.program;
                self.lotw.status.tqsl = found.install;
                self.lotw.status.password = password;
                self.lotw_announce();
            }
            Told::Checked { check, outcome } => {
                // A check asked before the login or its password changed says nothing now.
                if self.lotw.checking == Some(check) {
                    self.lotw.checking = None;
                    self.lotw.status.login_check = Some(outcome);
                }
            }
            Told::Looked { run, found } => {
                if self.lotw.current(run).is_none() {
                    return;
                }
                self.lotw.status.tqsl_path = found.program;
                self.lotw.status.tqsl = found.install;
                self.lotw_announce();
            }
            Told::Progress {
                run,
                stage,
                done,
                total,
            } => {
                let Some(run) = self.lotw.current(run) else {
                    return;
                };
                let (page, id) = (run.page, run.request.clone());
                if let Some(shown) = &mut self.lotw.status.run {
                    (shown.stage, shown.done, shown.total) = (Some(stage), done, total);
                }
                if let Some(page) = page {
                    self.lotw_tell(page, &ProgressFrame::new(&id, stage, done, total));
                }
            }
            Told::Asking { run, question } => {
                if self.lotw.current(run).is_none() {
                    return;
                }
                self.lotw.status.question = Some(question);
            }
            Told::Ended { run, ended } => {
                if self.lotw.current(run).is_none() {
                    return;
                }
                // The place is free before the page hears the answer: the page may ask again
                // the moment it does.
                let Some(run) = self.lotw.run.take() else {
                    return;
                };
                // Nothing to say of it is a fault on the way: the page is answered all the same.
                let ended = ended.unwrap_or_else(|| {
                    let fault = Outcome::refused(&run.request, Ending::Fault, self.lotw_lang());
                    Ended::of(&fault)
                });
                self.lotw.status.run = None;
                self.lotw.status.question = None;
                self.lotw.status.last = Some(ended.summary);
                if let Some(page) = run.page
                    && let Some(site) = &self.site
                {
                    site.tell(page, ended.answer);
                }
            }
        }
        self.lotw_show();
    }
}

#[cfg(test)]
#[cfg(unix)]
mod tests {
    use std::fs;
    use std::path::PathBuf;

    use fts_core::lotw::Station;
    use fts_core::lotw::page::Stage;
    use fts_core::lotw::report::Failure;
    use fts_core::lotw::run::Compared;
    use serde_json::{Value, json};

    use super::super::Events;
    use super::*;
    use crate::api::{EngineCommand, Kept, UpdateFailure, UpdateStep};
    use crate::lotw::fetch::tests::{Lotw as Listener, Says, list};
    use crate::lotw::secret::Keeper;
    use crate::lotw::secret::tests::with_a_tool::{SLOW, script};
    use crate::lotw::tests::sync_text;
    use crate::lotw::tqsl::tests::{asked, sent, stand_in, station_data};
    use crate::settings::Settings;
    use crate::site::tests::{SITE, Socket, newest_page, page, unstamped};
    use crate::tests::temp_dir;

    const NOW: &str = "2026-12-20T10:20:00Z";

    /// Where LoTW is for a test that stands none in: nowhere. No test of the engine asks the
    /// real one, also not by a mistake in the test.
    const NOWHERE: &str = "http://127.0.0.1:1/lotwuser/lotwreport.adi";

    /// The engine of UR3PKI with a stand-in for TQSL that has one Station Location, "Home", and
    /// the endpoint for the site's pages on a port of its own. No thread runs the engine: the
    /// test hands it what its threads and pages tell it, with [`Bench::until`] and
    /// [`Bench::frame`].
    struct Bench {
        state: State,
        inputs: mpsc::Receiver<Input>,
        events: mpsc::Receiver<EngineEvent>,
        dir: PathBuf,
        tqsl: PathBuf,
        port: u16,
    }

    fn bench(
        name: &str,
        options: impl FnOnce(&mut LotwOptions),
        settings: impl FnOnce(&mut Settings),
    ) -> Bench {
        let dir = temp_dir(name);
        let tqsl = stand_in(&dir);
        station_data(&dir.join("tqsl-folder"), &["UR3PKI"]);
        let mut s = Settings {
            my_call: "UR3PKI".into(),
            my_grid: "KN29".into(),
            ..Settings::default()
        };
        s.site.port = 0;
        s.lotw.tqsl_path = tqsl.to_str().unwrap().to_string();
        s.lotw.stations = vec![Station {
            callsign: "UR3PKI".into(),
            location: "Home".into(),
            quiet: false,
        }];
        settings(&mut s);
        settings::save(&dir, &s, "").unwrap();
        let (tx, inputs) = mpsc::channel();
        let (ev_tx, events) = mpsc::channel();
        let ev = Events {
            tx: ev_tx,
            spectrum: Arc::default(),
            log: None,
        };
        let mut state = State::new(dir.clone(), tx, ev, Vec::new());
        let mut o = LotwOptions {
            endpoint: Some(NOWHERE.into()),
            tqsl_dir: Some(dir.join("tqsl-folder")),
            window: true,
            ..LotwOptions::default()
        };
        options(&mut o);
        state.lotw_options(o);
        state.start_site();
        state.lotw_start();
        let port = state.site.as_ref().unwrap().port();
        let mut bench = Bench {
            state,
            inputs,
            events,
            dir,
            tqsl,
            port,
        };
        bench.until("TQSL to be found", |s| s.lotw.status.tqsl.usable());
        bench
    }

    impl Bench {
        /// Hand the engine what it is told, until this holds.
        fn until(&mut self, what: &str, done: impl Fn(&State) -> bool) {
            let deadline = Instant::now() + Duration::from_secs(30);
            while !done(&self.state) {
                assert!(Instant::now() < deadline, "waited for {what}");
                if let Ok(input) = self.inputs.recv_timeout(Duration::from_millis(10)) {
                    self.state.input(input);
                }
            }
        }

        /// Hand the engine what it is told for this long: time for what must not happen.
        fn a_while(&mut self, time: Duration) {
            let until = Instant::now() + time;
            while Instant::now() < until {
                if let Ok(input) = self.inputs.recv_timeout(Duration::from_millis(10)) {
                    self.state.input(input);
                }
            }
        }

        /// A page of this origin, connected, greeted, and one of the endpoint's pages.
        fn page(&mut self, origins: &[&str]) -> (Socket, Value) {
            let newest = |s: &State| s.site.as_ref().and_then(newest_page);
            let before = newest(&self.state);
            let (ws, hello) = page(self.port, origins);
            if let tungstenite::stream::MaybeTlsStream::Plain(stream) = ws.get_ref() {
                stream
                    .set_read_timeout(Some(Duration::from_millis(20)))
                    .unwrap();
            }
            // A page's number is higher than that of any page before it.
            self.until("the page to be one of the endpoint's", |s| {
                newest(s) > before
            });
            (ws, hello)
        }

        /// The next frame a page is sent, with the engine working meanwhile.
        fn frame(&mut self, ws: &mut Socket) -> Value {
            let deadline = Instant::now() + Duration::from_secs(30);
            loop {
                while let Ok(input) = self.inputs.try_recv() {
                    self.state.input(input);
                }
                match ws.read() {
                    Ok(message) if message.is_text() => {
                        let frame: Value =
                            serde_json::from_str(message.to_text().unwrap()).unwrap();
                        // A frame of LoTW carries the time it was sent at, as every frame does.
                        let lotw = frame["type"]
                            .as_str()
                            .is_some_and(|kind| kind.starts_with("lotw_"));
                        return if lotw { unstamped(frame) } else { frame };
                    }
                    Ok(_) => {}
                    Err(tungstenite::Error::Io(e))
                        if matches!(
                            e.kind(),
                            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                        ) => {}
                    Err(e) => panic!("{e}"),
                }
                assert!(Instant::now() < deadline, "no frame came");
            }
        }

        /// The frames a page is sent up to the answer to a request: the stages its progress
        /// named, and the answer.
        fn answer(&mut self, ws: &mut Socket, id: &str) -> (Vec<String>, Value) {
            let mut stages = Vec::new();
            loop {
                let frame = self.frame(ws);
                assert_eq!(frame["id"], id, "{frame}");
                match frame["type"].as_str() {
                    Some("lotw_progress") => {
                        let stage = frame["stage"].as_str().unwrap().to_string();
                        if stages.last() != Some(&stage) {
                            stages.push(stage);
                        }
                    }
                    Some("lotw_result") => return (stages, frame),
                    _ => panic!("{frame}"),
                }
            }
        }

        /// The page was sent nothing that it has not read yet: the next thing it hears is a
        /// QSO logged now.
        fn heard_nothing_more(&mut self, ws: &mut Socket) {
            let site = self.state.site.as_ref().unwrap();
            site.publish_qso(&site::qso_payload("<call:5>K1ABC", NOW), NOW);
            let frame = self.frame(ws);
            assert_eq!(frame["type"], "qso_logged", "{frame}");
        }

        /// A request is sent, and the engine works until it asks the operator.
        fn asked_about(&mut self, ws: &mut Socket, id: &str, upload: &[&str]) {
            ask(ws, id, upload, &[]);
            self.until("the question", |s| {
                s.lotw
                    .status
                    .question
                    .as_ref()
                    .is_some_and(|q| q.request == id)
            });
        }

        fn reply(&mut self, id: &str, answer: Answer) {
            self.state.command(EngineCommand::LotwAnswer(Reply {
                request: id.into(),
                answer,
            }));
        }

        fn ended(&mut self) {
            self.until("the request to end", |s| s.lotw.run.is_none());
        }

        /// What the stand-in TQSL was started with, but to say its version.
        fn runs(&self) -> Vec<String> {
            asked(&self.tqsl)
                .into_iter()
                .filter(|arguments| arguments != "-v")
                .collect()
        }

        /// The statuses the interfaces were sent since the last look.
        fn shown(&self) -> Vec<LotwStatus> {
            self.events
                .try_iter()
                .filter_map(|event| match event {
                    EngineEvent::Lotw(status) => Some(status),
                    _ => None,
                })
                .collect()
        }
    }

    /// A page sends a request for UR3PKI: these calls to send, and these to compare.
    fn ask(ws: &mut Socket, id: &str, upload: &[&str], check: &[&str]) {
        ws.send(tungstenite::Message::text(sync_text(id, upload, check)))
            .unwrap();
    }

    impl Drop for Bench {
        fn drop(&mut self) {
            self.state.lotw_shutdown();
            self.state.site = None;
            let _ = fs::remove_dir_all(&self.dir);
        }
    }

    const SEND: Answer = Answer::Send { quiet: false };

    /// A10: a request goes to its end only after "send", and only the page that asked hears of
    /// it. Until then TQSL has test signed and nothing else, however long the operator takes.
    #[test]
    fn a_request_is_sent_only_after_the_operator_says_send() {
        let mut b = bench("lotw-send", |_| {}, |_| {});
        let (mut ours, hello) = b.page(&[SITE]);
        assert_eq!(
            hello["info"]["lotw"],
            json!({"tqsl": "2.8.7", "stations": ["UR3PKI"], "login": false})
        );
        let (mut other, _) = b.page(&[SITE]);
        let _ = b.shown();

        b.asked_about(&mut ours, "r1", &["DL1ABC", "K1ABC"]);
        b.a_while(Duration::from_millis(300));
        assert!(sent(&b.tqsl).is_empty(), "nothing went before the answer");
        let runs = b.runs();
        assert!(
            !runs.is_empty() && runs.iter().all(|run| run.contains(" -z ")),
            "{runs:?}"
        );
        assert!(
            runs.iter().all(|run| run.contains(" -f report ")),
            "{runs:?}"
        );
        let status = b.state.lotw.status.clone();
        let question = status.question.clone().unwrap();
        assert_eq!(
            (question.station.as_str(), question.location.as_str()),
            ("UR3PKI", "Home")
        );
        assert_eq!((question.count, question.test_only), (2, false));
        assert_eq!(question.compared, Compared::NoLogin);
        assert_eq!(
            status.run,
            Some(LotwRun {
                request: "r1".into(),
                station: Some("UR3PKI".into()),
                stage: Some(Stage::Confirm),
                done: 0,
                total: 0,
            })
        );
        // The interfaces were shown the question as the engine keeps it.
        assert_eq!(b.shown().last(), Some(&status));

        b.reply("r1", SEND);
        b.ended();
        assert_eq!(sent(&b.tqsl), ["2"], "one file, of both contacts");
        let (stages, result) = b.answer(&mut ours, "r1");
        assert_eq!(stages, ["sign", "confirm", "upload"]);
        assert_eq!(result["status"], "done");
        let qsos: Vec<(&str, &str)> = result["qsos"]
            .as_array()
            .unwrap()
            .iter()
            .map(|q| (q["id"].as_str().unwrap(), q["state"].as_str().unwrap()))
            .collect();
        assert_eq!(qsos, [("q0", "uploaded"), ("q1", "uploaded")]);
        // The other page of the site heard nothing of it.
        b.heard_nothing_more(&mut other);
        b.heard_nothing_more(&mut ours);

        let status = b.state.lotw.status.clone();
        assert_eq!((&status.run, &status.question), (&None, &None));
        let last = status.last.clone().unwrap();
        assert_eq!((last.request.as_str(), last.uploaded), ("r1", 2));
        assert!(matches!(last.ending, Ending::Done { .. }), "{last:?}");
        assert_eq!(b.shown().last(), Some(&status));
        // The folder of its runs is gone: no log of contacts stays behind.
        let left: Vec<String> = fs::read_dir(&b.dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| name.starts_with("ft-station-lotw-"))
            .collect();
        assert!(left.is_empty(), "{left:?}");
    }

    /// A10: an answer that names another request is ignored; and "cancel" sends nothing.
    #[test]
    fn an_answer_to_another_request_is_ignored_and_cancel_sends_nothing() {
        let mut b = bench("lotw-cancel", |_| {}, |_| {});
        let (mut ours, _) = b.page(&[SITE]);
        b.asked_about(&mut ours, "r1", &["DL1ABC"]);
        let _ = b.shown();
        // Neither is taken, and nothing of either stays: the question is shown as it was, and
        // the "do not ask again" of an answer to another request is not this callsign's.
        b.reply("r0", Answer::Send { quiet: true });
        b.reply("", Answer::Send { quiet: true });
        b.a_while(Duration::from_millis(300));
        assert!(b.state.lotw.status.question.is_some(), "still asked");
        assert!(b.shown().is_empty(), "nothing changed for the interfaces");
        assert!(!b.state.settings.lotw.stations[0].quiet);
        assert!(b.state.lotw.run.is_some() && sent(&b.tqsl).is_empty());

        b.reply("r1", Answer::Cancel);
        assert_eq!(
            b.state.lotw.status.question, None,
            "answered: not asked again"
        );
        b.ended();
        let (_, result) = b.answer(&mut ours, "r1");
        assert_eq!(result["status"], "cancelled");
        assert!(sent(&b.tqsl).is_empty());
        let last = b.state.lotw.status.last.clone().unwrap();
        assert_eq!((last.ending, last.uploaded), (Ending::Declined, 0));
    }

    /// A10: a second request is refused while one is in work. And a "Stop" or an answer is the
    /// request's that is in work when it comes: neither waits for the next.
    #[test]
    fn one_request_at_a_time_and_a_stop_or_an_answer_is_not_kept_for_the_next() {
        let mut b = bench("lotw-busy", |_| {}, |_| {});
        let (mut ours, _) = b.page(&[SITE]);
        let (mut other, _) = b.page(&[SITE]);
        b.asked_about(&mut ours, "r1", &["DL1ABC"]);

        // Refused at once, each by its own id, and the first goes on asking.
        ask(&mut other, "r2", &["K1ABC"], &[]);
        let refused = b.frame(&mut other);
        assert_eq!(
            (&refused["type"], &refused["id"], &refused["status"]),
            (&json!("lotw_result"), &json!("r2"), &json!("failed"))
        );
        assert!(!refused["message"].as_str().unwrap().is_empty());
        ask(&mut ours, "r3", &["K1ABC"], &[]);
        // Before it, the page was told how far its first request had got.
        let refused = loop {
            let frame = b.frame(&mut ours);
            if frame["type"] == "lotw_result" {
                break frame;
            }
            assert_eq!(frame["id"], "r1");
        };
        assert_eq!(
            (&refused["id"], &refused["status"]),
            (&json!("r3"), &json!("failed"))
        );
        assert_eq!(
            b.state.lotw.status.last, None,
            "a refusal is not the last request"
        );
        assert_eq!(b.state.lotw.status.question.as_ref().unwrap().request, "r1");

        // "Stop" ends the one in work.
        b.state.command(EngineCommand::LotwStop);
        b.ended();
        let stopped = b.frame(&mut ours);
        assert_eq!(
            (&stopped["id"], &stopped["status"]),
            (&json!("r1"), &json!("cancelled"))
        );
        assert_eq!(
            b.state.lotw.status.last.as_ref().unwrap().ending,
            Ending::Stopped
        );
        assert!(sent(&b.tqsl).is_empty());

        // With nothing in work a stop and an answer do nothing, also to the request that
        // comes next, whose id the answer names: it runs to its question and waits there.
        b.state.command(EngineCommand::LotwStop);
        b.reply("r4", SEND);
        b.asked_about(&mut ours, "r4", &["K1ABC"]);
        b.a_while(Duration::from_millis(300));
        assert!(b.state.lotw.status.question.is_some());
        assert!(sent(&b.tqsl).is_empty());
        b.reply("r4", SEND);
        b.ended();
        assert_eq!(sent(&b.tqsl), ["1"]);
    }

    /// A10: the page leaving before the answer takes its request with it, and nothing is sent.
    #[test]
    fn a_page_that_leaves_before_the_answer_takes_its_request_with_it() {
        let mut b = bench("lotw-gone", |_| {}, |_| {});
        let (mut ours, _) = b.page(&[SITE]);
        b.asked_about(&mut ours, "r1", &["DL1ABC"]);
        drop(ours);
        b.ended();
        assert!(sent(&b.tqsl).is_empty());
        let status = b.state.lotw.status.clone();
        assert_eq!(status.question, None, "nobody is asked any more");
        let last = status.last.unwrap();
        assert_eq!((last.request.as_str(), last.uploaded), ("r1", 0));
        // An answer that comes after it is nobody's.
        b.reply("r1", SEND);
        b.a_while(Duration::from_millis(200));
        assert!(sent(&b.tqsl).is_empty());
        // And the place is free for the page that comes next.
        let (mut next, _) = b.page(&[SITE]);
        b.asked_about(&mut next, "r2", &["DL1ABC"]);
    }

    /// A10: the test mode does everything but the upload, and says so.
    #[test]
    fn the_test_mode_asks_and_signs_and_never_sends() {
        let mut b = bench("lotw-test-mode", |o| o.test_only = true, |_| {});
        let shown = b.shown();
        assert!(!shown.is_empty() && shown.iter().all(|status| status.test_only));
        let (mut ours, _) = b.page(&[SITE]);
        b.asked_about(&mut ours, "r1", &["DL1ABC", "K1ABC"]);
        assert!(b.state.lotw.status.question.as_ref().unwrap().test_only);
        b.reply("r1", SEND);
        b.ended();
        assert!(sent(&b.tqsl).is_empty(), "nothing is sent in the test mode");
        assert!(
            b.runs().iter().all(|run| !run.contains("-u")),
            "{:?}",
            b.runs()
        );
        let last = b.state.lotw.status.last.clone().unwrap();
        assert!(matches!(last.ending, Ending::Tested { .. }), "{last:?}");
        assert_eq!((last.uploaded, last.held_back), (0, 2));
        let (_, result) = b.answer(&mut ours, "r1");
        assert!(
            result["qsos"]
                .as_array()
                .unwrap()
                .iter()
                .all(|q| q["state"] != "uploaded")
        );

        // Nothing an interface sends takes the program out of it.
        let mut s = b.state.settings.clone();
        s.lotw.login = "ur3pki".into();
        b.state.command(EngineCommand::Settings(Box::new(s)));
        b.state.command(EngineCommand::LotwFindTqsl);
        b.a_while(Duration::from_millis(200));
        assert!(b.state.lotw.status.test_only);
        assert!(b.shown().iter().all(|status| status.test_only));
    }

    /// The program does not update itself over a request, also one that waits for the operator:
    /// what became of it would be lost. And no request is begun while an update is on its way.
    #[test]
    fn a_request_and_an_update_keep_out_of_each_others_way() {
        let mut b = bench("lotw-update", |_| {}, |_| {});
        let (mut ours, _) = b.page(&[SITE]);
        assert_eq!(b.state.holds_update(), None);
        b.asked_about(&mut ours, "r1", &["DL1ABC"]);
        assert_eq!(b.state.holds_update(), Some(UpdateFailure::Lotw));
        b.reply("r1", Answer::Cancel);
        b.ended();
        assert_eq!(b.state.holds_update(), None);
        let _ = b.answer(&mut ours, "r1");

        for (id, step) in [
            ("r2", UpdateStep::Downloading { done: 0, total: 7 }),
            ("r3", UpdateStep::Verifying),
            ("r4", UpdateStep::Installing),
        ] {
            b.state.update_status.step = Some(step);
            ask(&mut ours, id, &["K1ABC"], &[]);
            let refused = b.frame(&mut ours);
            assert_eq!(
                (&refused["type"], &refused["id"], &refused["status"]),
                (&json!("lotw_result"), &json!(id), &json!("failed"))
            );
            assert!(b.state.lotw.run.is_none());
        }
        // The update came to nothing: the next request is taken.
        b.state.update_status.step = None;
        b.asked_about(&mut ours, "r5", &["K1ABC"]);
    }

    /// A10: "do not ask again" is saved for the callsign, and its next small request is sent
    /// without a question.
    #[test]
    fn do_not_ask_again_is_kept_for_the_callsign() {
        // Two callsigns on the tab, the one asked about the second: the box is its own.
        let mut b = bench(
            "lotw-quiet",
            |_| {},
            |s| {
                let other = Station {
                    callsign: "UT0ABC".into(),
                    ..s.lotw.stations[0].clone()
                };
                s.lotw.stations.insert(0, other);
            },
        );
        let (mut ours, _) = b.page(&[SITE]);
        b.asked_about(&mut ours, "r1", &["DL1ABC"]);
        b.reply("r1", Answer::Send { quiet: true });
        b.ended();
        let quiet = |s: &Settings| s.lotw.stations.iter().map(|s| s.quiet).collect::<Vec<_>>();
        assert_eq!(quiet(&b.state.settings), [false, true]);
        assert_eq!(
            quiet(&settings::load(&b.dir).settings),
            [false, true],
            "and saved"
        );
        let _ = b.answer(&mut ours, "r1");

        ask(&mut ours, "r2", &["K1ABC", "W1AW"], &[]);
        let (stages, result) = b.answer(&mut ours, "r2");
        assert_eq!(stages, ["sign", "upload"], "the operator was not asked");
        assert_eq!(result["status"], "done");
        assert_eq!(sent(&b.tqsl), ["1", "2"]);
        assert!(
            b.shown()
                .iter()
                .all(|status| { status.question.as_ref().is_none_or(|q| q.request == "r1") })
        );
    }

    /// LoTW is offered only while an interface is there to show the question: with the first
    /// page of the program's own it appears, with the last it is withdrawn, and a request that
    /// comes when there is none is refused with nothing run.
    #[test]
    fn lotw_is_offered_only_while_an_interface_can_show_the_question() {
        let mut b = bench("lotw-offer", |o| o.window = false, |_| {});
        let (mut ours, hello) = b.page(&[SITE]);
        assert_eq!(hello["info"].get("lotw"), None);
        ask(&mut ours, "r1", &["DL1ABC"], &[]);
        let refused = b.frame(&mut ours);
        assert_eq!(
            (&refused["id"], &refused["status"]),
            (&json!("r1"), &json!("failed"))
        );
        assert!(b.runs().is_empty() && b.state.lotw.run.is_none());

        b.state.input(Input::Interfaces(1));
        let offered = json!({"tqsl": "2.8.7", "stations": ["UR3PKI"], "login": false});
        assert_eq!(
            b.frame(&mut ours),
            json!({"type": "lotw_status", "lotw": offered})
        );
        let (_later, hello) = b.page(&[SITE]);
        assert_eq!(hello["info"]["lotw"], offered);
        // One more or one fewer of several changes nothing.
        b.state.input(Input::Interfaces(2));
        b.state.input(Input::Interfaces(1));
        b.asked_about(&mut ours, "r2", &["DL1ABC"]);
        b.reply("r2", Answer::Cancel);
        b.ended();
        let (_, result) = b.answer(&mut ours, "r2");
        assert_eq!(result["status"], "cancelled");

        b.state.input(Input::Interfaces(0));
        assert_eq!(
            b.frame(&mut ours),
            json!({"type": "lotw_status", "lotw": null})
        );
        ask(&mut ours, "r3", &["DL1ABC"], &[]);
        let refused = b.frame(&mut ours);
        assert_eq!(
            (&refused["id"], &refused["status"]),
            (&json!("r3"), &json!("failed"))
        );
        let (_none, hello) = b.page(&[SITE]);
        assert_eq!(hello["info"].get("lotw"), None);
    }

    /// A10: a page that is not the site's hears nothing of LoTW and is refused by the id of what
    /// it asks, with nothing of it read and nothing run. A request of the site's page that does
    /// not read is answered too.
    #[test]
    fn a_page_from_elsewhere_is_refused_and_nothing_is_run() {
        let mut b = bench(
            "lotw-stranger",
            |_| {},
            |s| s.lang = Some(settings::Lang::Uk),
        );
        for origins in [&[][..], &["https://evil.example"][..]] {
            let (mut stranger, hello) = b.page(origins);
            assert_eq!(hello["info"].get("lotw"), None);
            ask(&mut stranger, "r1", &["DL1ABC"], &[]);
            let refused = b.frame(&mut stranger);
            assert_eq!(
                (&refused["type"], &refused["id"], &refused["status"]),
                (&json!("lotw_result"), &json!("r1"), &json!("failed"))
            );
            assert_eq!(refused["qsos"], json!([]));
            b.heard_nothing_more(&mut stranger);
        }
        assert!(b.runs().is_empty() && b.state.lotw.run.is_none());
        assert_eq!(b.state.lotw.status.last, None);

        let (mut ours, _) = b.page(&[SITE]);
        ours.send(tungstenite::Message::text(
            r#"{"type":"lotw_sync","id":"r2","station":"UR3PKI","upload":[1e999]}"#,
        ))
        .unwrap();
        let unread = b.frame(&mut ours);
        assert_eq!(
            (&unread["id"], &unread["status"]),
            (&json!("r2"), &json!("failed"))
        );
        // The sentence is for the site's page, in the language of the program's settings.
        let message = unread["message"].as_str().unwrap();
        assert!(
            message.chars().any(|c| ('а'..='я').contains(&c)),
            "{message}"
        );
        // A request without an id has nobody to answer.
        ours.send(tungstenite::Message::text(r#"{"type":"lotw_sync"}"#))
            .unwrap();
        b.heard_nothing_more(&mut ours);
        assert!(b.runs().is_empty() && b.state.lotw.run.is_none());
    }

    /// A login that is saved without a password is not "no login": the request is not compared,
    /// the operator is told so and asked. With the password it is compared; and the password is
    /// in no file and in nothing the interfaces are sent.
    #[test]
    fn a_login_without_its_password_is_a_comparison_that_failed() {
        let lotw = Listener::start(vec![Says::Answer(200, list(&[]))]);
        let endpoint = lotw.endpoint.clone();
        let mut b = bench(
            "lotw-no-password",
            |o| o.endpoint = Some(endpoint),
            |s| s.lotw.login = "ur3pki".into(),
        );
        assert_eq!(b.state.lotw.status.password, None);
        let (mut ours, hello) = b.page(&[SITE]);
        assert_eq!(hello["info"]["lotw"]["login"], false);
        b.asked_about(&mut ours, "r1", &["DL1ABC"]);
        let question = b.state.lotw.status.question.clone().unwrap();
        assert_eq!(question.compared, Compared::Failed(Failure::NoPassword));
        assert!(
            lotw.asked().is_empty(),
            "LoTW is not asked without a password"
        );
        b.reply("r1", Answer::Cancel);
        b.ended();
        let _ = b.answer(&mut ours, "r1");

        b.state
            .command(EngineCommand::LotwPassword(Password::new("s3cret-пароль")));
        b.until("the password to be kept", |s| {
            s.lotw.status.password == Some(Kept::Memory)
        });
        assert_eq!(
            b.frame(&mut ours),
            json!({"type": "lotw_status", "lotw": {"tqsl": "2.8.7", "stations": ["UR3PKI"], "login": true}})
        );
        b.asked_about(&mut ours, "r2", &["DL1ABC"]);
        let question = b.state.lotw.status.question.clone().unwrap();
        assert_eq!(question.compared, Compared::Yes);
        let asked = lotw.asked();
        assert_eq!(asked.len(), 1);
        assert!(
            asked[0].contains("login=ur3pki&password=s3cret-")
                && asked[0].contains("qso_owncall=UR3PKI"),
            "{asked:?}"
        );
        b.reply("r2", Answer::Cancel);
        b.ended();

        // The password is the store's alone.
        let file = fs::read_to_string(b.dir.join(settings::SETTINGS_FILE)).unwrap();
        assert!(!file.contains("s3cret"), "{file}");
        for event in b.events.try_iter() {
            let (printed, json) = (format!("{event:?}"), serde_json::to_string(&event).unwrap());
            assert!(
                !printed.contains("s3cret") && !json.contains("s3cret"),
                "{printed}"
            );
        }
        let view = serde_json::to_string(&b.state.lotw.status).unwrap();
        assert!(!view.contains("s3cret"));

        // An empty password forgets it, and so does another login.
        b.state
            .command(EngineCommand::LotwPassword(Password::default()));
        b.until("the password to be forgotten", |s| {
            s.lotw.status.password.is_none()
        });
        b.state
            .command(EngineCommand::LotwPassword(Password::new("another")));
        b.until("the password to be kept", |s| {
            s.lotw.status.password.is_some()
        });
        let mut s = b.state.settings.clone();
        s.lotw.login = "UR3PKI".into();
        b.state
            .command(EngineCommand::Settings(Box::new(s.clone())));
        b.a_while(Duration::from_millis(200));
        assert!(
            b.state.lotw.status.password.is_some(),
            "the same login in capitals"
        );
        s.lotw.login = "ur3pkj".into();
        b.state.command(EngineCommand::Settings(Box::new(s)));
        assert_eq!(b.state.lotw.status.password, None);
        b.a_while(Duration::from_millis(300));
        assert_eq!(b.state.lotw.status.password, None);
        assert_eq!(b.state.lotw.secrets.load("ur3pki"), None);
    }

    /// A request with nothing to send compares and no more: TQSL signs nothing, the operator is
    /// asked nothing. Where the comparison fails, the request fails with the reason; and a
    /// request that is sent all the same carries the reason in its answer.
    #[test]
    fn comparing_only_signs_nothing_and_asks_nothing() {
        let held = "<CALL:6>DL1ABC\n<BAND:3>20M\n<MODE:2>CW\n<QSO_DATE:8>20261220\n<TIME_ON:6>101500\n<QSL_RCVD:1>N\n<eor>\n\n";
        let lotw = Listener::start(vec![
            Says::Answer(200, list(&[held])),
            Says::Answer(503, "busy".into()),
        ]);
        let endpoint = lotw.endpoint.clone();
        let mut b = bench(
            "lotw-compare",
            |o| o.endpoint = Some(endpoint),
            |s| s.lotw.login = "ur3pki".into(),
        );
        b.state
            .command(EngineCommand::LotwPassword(Password::new("s3cret")));
        b.until("the password to be kept", |s| {
            s.lotw.status.password.is_some()
        });
        let (mut ours, _) = b.page(&[SITE]);
        let _ = b.shown();

        ask(&mut ours, "r1", &[], &["DL1ABC", "K1ABC"]);
        let (stages, result) = b.answer(&mut ours, "r1");
        assert_eq!(stages, ["report"]);
        assert_eq!(result["status"], "done");
        let qsos: Vec<(&str, &str)> = result["qsos"]
            .as_array()
            .unwrap()
            .iter()
            .map(|q| (q["id"].as_str().unwrap(), q["state"].as_str().unwrap()))
            .collect();
        assert_eq!(qsos, [("c0", "present"), ("c1", "absent")]);
        assert!(b.runs().is_empty(), "TQSL signed nothing: {:?}", b.runs());
        let shown = b.shown();
        assert!(shown.iter().all(|status| status.question.is_none()));
        // What was shown of it in work: the callsign from the first, and the comparison.
        let runs: Vec<&LotwRun> = shown.iter().filter_map(|s| s.run.as_ref()).collect();
        assert!(
            runs.iter()
                .all(|run| run.station.as_deref() == Some("UR3PKI"))
        );
        assert_eq!(runs.first().map(|run| run.stage), Some(None));
        assert_eq!(runs.last().map(|run| run.stage), Some(Some(Stage::Report)));

        // LoTW does not answer: nothing could be said of the contacts.
        ask(&mut ours, "r2", &[], &["DL1ABC"]);
        let (_, result) = b.answer(&mut ours, "r2");
        assert_eq!(result["status"], "failed");
        assert!(
            result["message"].as_str().unwrap().contains("503"),
            "{result}"
        );
        assert!(b.runs().is_empty());

        // Sent without the comparison, the answer says that it was.
        b.asked_about(&mut ours, "r3", &["W1AW"]);
        let question = b.state.lotw.status.question.clone().unwrap();
        assert!(matches!(
            question.compared,
            Compared::Failed(Failure::Network(_))
        ));
        b.reply("r3", SEND);
        b.ended();
        let (_, result) = b.answer(&mut ours, "r3");
        assert_eq!(result["status"], "done");
        assert!(
            result["message"].as_str().unwrap().contains("503"),
            "{result}"
        );
        assert_eq!(sent(&b.tqsl), ["1"]);
        // LoTW was asked once for each request, for the callsign's contacts.
        let asked = lotw.asked();
        assert_eq!(asked.len(), 3, "{asked:?}");
        assert!(
            asked.iter().all(|line| line.contains("qso_owncall=UR3PKI")),
            "{asked:?}"
        );
    }

    /// "Check the login": LoTW's answer is shown as data, and where LoTW answers with a page,
    /// its words without the password.
    #[test]
    fn the_login_is_checked_with_lotw() {
        let page = "<html><body>Username/password incorrect: s3cret</body></html>";
        let lotw = Listener::start(vec![
            Says::Answer(200, page.into()),
            Says::Answer(200, list(&[])),
            Says::Answer(500, String::new()),
        ]);
        let endpoint = lotw.endpoint.clone();
        let mut b = bench("lotw-login", |o| o.endpoint = Some(endpoint), |_| {});
        let check = |b: &mut Bench| {
            b.state.command(EngineCommand::LotwCheckLogin);
            b.until("the check to end", |s| {
                s.lotw.status.login_check != Some(LoginCheck::Checking)
            });
            b.state.lotw.status.login_check.clone()
        };
        // Without a login there is nothing to check, and nobody's password to keep.
        assert_eq!(check(&mut b), None);
        b.state
            .command(EngineCommand::LotwPassword(Password::new("s3cret")));
        b.a_while(Duration::from_millis(200));
        assert_eq!(b.state.lotw.status.password, None);
        assert_eq!(b.state.lotw.secrets.load(""), None);
        let mut s = b.state.settings.clone();
        s.lotw.login = "ur3pki".into();
        b.state.command(EngineCommand::Settings(Box::new(s)));
        assert_eq!(check(&mut b), Some(LoginCheck::NoPassword));
        assert!(lotw.asked().is_empty());

        // The password just given is the one checked: the check waits for it to be kept.
        b.state
            .command(EngineCommand::LotwPassword(Password::new("s3cret")));
        assert_eq!(b.state.lotw.status.login_check, None);
        b.state.command(EngineCommand::LotwCheckLogin);
        assert_eq!(b.state.lotw.status.login_check, Some(LoginCheck::Checking));
        // One check at a time.
        b.state.command(EngineCommand::LotwCheckLogin);
        b.until("the check to end", |s| {
            s.lotw.status.login_check != Some(LoginCheck::Checking)
        });
        assert_eq!(
            b.state.lotw.status.login_check,
            Some(LoginCheck::Refused(
                "Username/password incorrect: ***".into()
            ))
        );
        let asked = lotw.asked();
        assert_eq!(asked.len(), 1);
        assert!(
            asked[0].contains("login=ur3pki&password=s3cret&")
                && asked[0].contains("qso_qsorxsince="),
            "{asked:?}"
        );
        assert_eq!(check(&mut b), Some(LoginCheck::Accepted));
        assert_eq!(
            check(&mut b),
            Some(LoginCheck::Failed(Network::Status(500)))
        );
        // Another password, and what the check said of the old one is gone.
        b.state
            .command(EngineCommand::LotwPassword(Password::new("another")));
        assert_eq!(b.state.lotw.status.login_check, None);
    }

    /// A wait for LoTW's answer is ended by "Stop", and by the page that asked leaving: the
    /// operator does not sit out the minutes LoTW is given to answer in.
    #[test]
    fn a_wait_for_lotw_ends_with_stop_and_with_the_page_leaving() {
        let lotw = Listener::start(vec![Says::Nothing]);
        let endpoint = lotw.endpoint.clone();
        let mut b = bench(
            "lotw-wait",
            |o| o.endpoint = Some(endpoint),
            |s| s.lotw.login = "ur3pki".into(),
        );
        b.state
            .command(EngineCommand::LotwPassword(Password::new("s3cret")));
        b.until("the password to be kept", |s| {
            s.lotw.status.password.is_some()
        });
        let (mut ours, _) = b.page(&[SITE]);
        let waiting = |b: &mut Bench, requests: usize| {
            let deadline = Instant::now() + Duration::from_secs(30);
            while lotw.asked().len() < requests {
                assert!(Instant::now() < deadline, "LoTW was not asked");
                b.a_while(Duration::from_millis(10));
            }
            b.a_while(Duration::from_millis(200));
            let run = b.state.lotw.status.run.clone().unwrap();
            assert_eq!(
                (run.station.as_deref(), run.stage),
                (Some("UR3PKI"), Some(Stage::Report))
            );
            Instant::now()
        };

        ask(&mut ours, "r1", &["DL1ABC"], &[]);
        let since = waiting(&mut b, 1);
        b.state.command(EngineCommand::LotwStop);
        b.ended();
        assert!(
            since.elapsed() < Duration::from_secs(5),
            "{:?}",
            since.elapsed()
        );
        let (_, result) = b.answer(&mut ours, "r1");
        assert_eq!(result["status"], "cancelled");
        assert_eq!(
            b.state.lotw.status.last.as_ref().unwrap().ending,
            Ending::Stopped
        );

        ask(&mut ours, "r2", &["DL1ABC"], &[]);
        let since = waiting(&mut b, 2);
        drop(ours);
        b.ended();
        assert!(
            since.elapsed() < Duration::from_secs(5),
            "{:?}",
            since.elapsed()
        );
        assert_eq!(b.state.lotw.status.last.as_ref().unwrap().request, "r2");
        // TQSL was asked for its version and for nothing more: nothing was signed or sent.
        assert!(
            b.runs().is_empty() && sent(&b.tqsl).is_empty(),
            "{:?}",
            b.runs()
        );
        assert_eq!(b.state.lotw.status.question, None);
    }

    /// The password store may be asking the operator to unlock it, for as long as a minute.
    /// "Stop" ends that wait of a request as it ends the others, and nothing is signed.
    #[test]
    fn a_wait_for_the_password_store_ends_with_stop() {
        let mut b = bench("lotw-store", |_| {}, |s| s.lotw.login = "ur3pki".into());
        // From here on the store is one that answers no question in time.
        let slow = script(&b.dir, "slow-store", SLOW);
        b.state.lotw.secrets = Arc::new(Secrets::in_system(
            Keeper::SecretTool(slow),
            "FT Station test",
        ));
        let (mut ours, _) = b.page(&[SITE]);
        ask(&mut ours, "r1", &["DL1ABC"], &[]);
        let deadline = Instant::now() + Duration::from_secs(30);
        while !b.dir.join("started").exists() {
            assert!(Instant::now() < deadline, "the store was not asked");
            b.a_while(Duration::from_millis(10));
        }
        let since = Instant::now();
        b.state.command(EngineCommand::LotwStop);
        b.ended();
        assert!(
            since.elapsed() < Duration::from_secs(5),
            "{:?}",
            since.elapsed()
        );
        let (_, result) = b.answer(&mut ours, "r1");
        assert_eq!(result["status"], "cancelled");
        assert_eq!(
            b.state.lotw.status.last.as_ref().unwrap().ending,
            Ending::Stopped
        );
        assert!(
            b.runs().is_empty() && sent(&b.tqsl).is_empty(),
            "{:?}",
            b.runs()
        );
    }

    /// A fault in a request's thread frees the place and answers the page: the next request is
    /// not told "busy" for good.
    #[test]
    fn a_fault_in_a_request_answers_the_page_and_frees_the_place() {
        let mut b = bench("lotw-fault", |_| {}, |_| {});
        let (mut ours, _) = b.page(&[SITE]);
        b.asked_about(&mut ours, "r1", &["DL1ABC"]);
        let number = b.state.lotw.run.as_ref().unwrap().number;
        // What the thread of a request tells when the walk panicked (`crate::lotw::request`).
        b.state.input(Input::Lotw(Told::Ended {
            run: number,
            ended: None,
        }));
        assert!(b.state.lotw.run.is_none());
        let (_, result) = b.answer(&mut ours, "r1");
        assert_eq!(result["status"], "failed");
        let status = b.state.lotw.status.clone();
        assert_eq!((&status.run, &status.question), (&None, &None));
        assert_eq!(status.last.unwrap().ending, Ending::Fault);

        b.asked_about(&mut ours, "r2", &["DL1ABC"]);
        // What the thread of the first still tells is not the second's.
        b.state.input(Input::Lotw(Told::Ended {
            run: number,
            ended: None,
        }));
        b.state.input(Input::Lotw(Told::Progress {
            run: number,
            stage: Stage::Upload,
            done: 1,
            total: 1,
        }));
        assert_eq!(b.state.lotw.status.question.as_ref().unwrap().request, "r2");
        assert_eq!(
            b.state.lotw.status.run.as_ref().unwrap().stage,
            Some(Stage::Confirm)
        );
    }

    /// What was found is shown, and the site's pages are told what can be signed for: a TQSL
    /// that is gone, or a callsign without its Station Location, is not offered.
    #[test]
    fn what_was_found_is_shown_and_offered() {
        let mut b = bench("lotw-found", |_| {}, |_| {});
        let status = b.state.lotw.status.clone();
        assert_eq!(status.tqsl_path.as_deref(), Some(b.tqsl.as_path()));
        assert_eq!(status.tqsl.version.as_deref(), Some("2.8.7"));
        assert_eq!(status.tqsl.locations.len(), 1);
        assert_eq!(b.shown().last(), Some(&status));
        // What an errand before the last one found is out of date, and changes nothing.
        b.state.input(Input::Lotw(Told::Found {
            look: b.state.lotw.looks - 1,
            found: lotw::tqsl::Found::default(),
            password: Some(Kept::Memory),
        }));
        assert_eq!(b.state.lotw.status, status);
        let (mut ours, _) = b.page(&[SITE]);

        // A callsign is offered once TQSL has the Station Location chosen for it.
        let mut s = b.state.settings.clone();
        s.lotw.stations.push(Station {
            callsign: " ur3pki/p ".into(),
            location: "Home 2".into(),
            quiet: false,
        });
        b.state.command(EngineCommand::Settings(Box::new(s)));
        assert_eq!(b.state.settings.lotw.stations[1].callsign, "UR3PKI/P");
        b.heard_nothing_more(&mut ours);
        station_data(&b.dir.join("tqsl-folder"), &["UR3PKI", "UR3PKI/P"]);
        b.state.command(EngineCommand::LotwFindTqsl);
        assert_eq!(
            b.frame(&mut ours)["lotw"]["stations"],
            json!(["UR3PKI", "UR3PKI/P"])
        );
        assert_eq!(b.state.lotw.status.tqsl.locations.len(), 2);

        // A request looks for TQSL as it begins, and what it finds is what is shown: here a
        // Station Location added since the program last looked.
        station_data(
            &b.dir.join("tqsl-folder"),
            &["UR3PKI", "UR3PKI/P", "UT0ABC"],
        );
        b.asked_about(&mut ours, "r0", &["DL1ABC"]);
        assert_eq!(b.state.lotw.status.tqsl.locations.len(), 3);
        b.reply("r0", Answer::Cancel);
        b.ended();
        let (_, result) = b.answer(&mut ours, "r0");
        assert_eq!(result["status"], "cancelled");

        // The settings name a TQSL that is not there, and there is nowhere else to look.
        let mut s = b.state.settings.clone();
        s.lotw.tqsl_path = b.dir.join("no-tqsl").to_str().unwrap().to_string();
        b.state.command(EngineCommand::Settings(Box::new(s)));
        assert_eq!(
            b.frame(&mut ours),
            json!({"type": "lotw_status", "lotw": {"tqsl": null, "stations": [], "login": false}})
        );
        let status = b.state.lotw.status.clone();
        assert_eq!((status.tqsl_path, status.tqsl.usable()), (None, false));
        ask(&mut ours, "r1", &["DL1ABC"], &[]);
        let (_, result) = b.answer(&mut ours, "r1");
        assert_eq!(result["status"], "failed");
        assert_eq!(
            b.state.lotw.status.last.as_ref().unwrap().ending,
            Ending::NoTqsl
        );
    }
}
