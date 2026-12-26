// SPDX-License-Identifier: GPL-3.0-only
//! Logbook of The World, where it touches the world outside the program: TQSL on this computer,
//! LoTW's own list over the network, the password in the system's store. What a request of the
//! site's page means and how it is walked to its one answer is `fts_core::lotw`'s; this is what
//! that walk is given to work with, each part on a thread that is not the engine's.

// The narrowing casts, allowed in the DSP, are watched where numbers come from outside.
#![warn(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_possible_wrap
)]

use std::ffi::OsString;
use std::io;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::Duration;

use fts_core::adif::UtcTime;
use fts_core::lotw::page::{Lang, Stage};
use fts_core::lotw::report::{self, Days, Network, Query, Unfetched};
use fts_core::lotw::run::{
    Outcome, Outside, Question, Reply, Setup, Summary, Wait, halted, perform,
};
use fts_core::lotw::tqsl::{Install, Job, Ran, Unrun};
use fts_core::lotw::{Login, Station, Sync};

use crate::api::LoginCheck;
use crate::site;
use secret::{Keeper, Kept, Password, Secrets};

pub(crate) mod fetch;
pub(crate) mod secret;
pub(crate) mod tqsl;

/// The origin of the site's pages: a page from anywhere else hears nothing of LoTW.
pub(crate) const SITE_ORIGIN: &str = "https://uahamaward.com";

/// The variable of the environment that names more origins to take for the site's, separated by
/// commas: a developer's own copy of the site.
const SITE_ORIGINS_VARIABLE: &str = "FT_STATION_SITE_ORIGINS";

/// The entry of the system's password store the LoTW password is kept under.
const PASSWORD_ENTRY: &str = "FT Station: LoTW";

/// What the program's surroundings decide about LoTW. The engine reads nothing of it from the
/// environment itself, while it works or ever: an application fills this in once, with
/// [`LotwOptions::of_this_computer`], before the engine starts, and a test names what it stands
/// in with.
///
/// The default is safe to start anything with: the real site only, no test mode, no TQSL to be
/// found, passwords in memory, and no interface to show the question, therefore no offer.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LotwOptions {
    /// The origins of pages taken for the site's besides `https://uahamaward.com`, each whole
    /// and as a browser writes one: scheme, host and port, `https://localhost:5173`.
    pub site_origins: Vec<String>,
    /// The address LoTW's list is asked at; `None` is LoTW's own.
    pub endpoint: Option<String>,
    /// Where the TQSL program is looked for when the settings name none: the files to try, in
    /// their order.
    pub tqsl_programs: Vec<PathBuf>,
    /// On Windows, the `reg.exe` that is asked where TQSL was installed, before the places above.
    pub registry: Option<PathBuf>,
    /// TQSL's own folder, where its `station_data` is.
    pub tqsl_dir: Option<PathBuf>,
    /// Where the folder of a request's runs of TQSL is made; `None` is the configuration folder.
    pub work_dir: Option<PathBuf>,
    /// The entry of the system's password store the LoTW password is kept under; `None` keeps
    /// it in memory and touches nothing of the system.
    pub password_entry: Option<String>,
    /// The test mode (`--lotw-test` of the programs): everything is done but the upload. It is
    /// set here and nowhere else: no setting, command or page changes it.
    pub test_only: bool,
    /// The program has a window of its own, which can always show the question. A program
    /// without one says when a page of its own is there with [`crate::Engine::interfaces`].
    pub window: bool,
}

/// The system the program runs on, by where TQSL keeps its things there.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum System {
    Windows,
    Mac,
    Other,
}

impl LotwOptions {
    /// What this computer and the environment the program was started in say: the developer's
    /// origins (`FT_STATION_SITE_ORIGINS`, separated by commas), TQSL's folder (`TQSLDIR`, or
    /// where TQSL makes it), where TQSL is installed, the folder for temporary files, the
    /// system's password store. `test_only` and `window` are the application's to set.
    ///
    /// The one place of the engine's crate that reads the environment: an application calls it
    /// before the engine starts.
    pub fn of_this_computer() -> LotwOptions {
        let system = if cfg!(windows) {
            System::Windows
        } else if cfg!(target_os = "macos") {
            System::Mac
        } else {
            System::Other
        };
        LotwOptions {
            work_dir: Some(std::env::temp_dir()),
            password_entry: Some(PASSWORD_ENTRY.to_string()),
            ..LotwOptions::read(system, &|name| std::env::var_os(name))
        }
    }

    /// The part of [`LotwOptions::of_this_computer`] that the variables of the environment
    /// decide, given them.
    fn read(system: System, variable: &dyn Fn(&str) -> Option<OsString>) -> LotwOptions {
        let folder = |name: &str| {
            variable(name)
                .filter(|value| !value.is_empty())
                .map(PathBuf::from)
        };
        let home = folder("HOME");
        let tqsl_dir = folder("TQSLDIR").or_else(|| match system {
            System::Windows => folder("APPDATA").map(|data| data.join("TrustedQSL")),
            System::Mac | System::Other => home.as_ref().map(|home| home.join(".tqsl")),
        });
        let mut programs: Vec<PathBuf> = match system {
            System::Windows => ["ProgramFiles(x86)", "ProgramFiles", "ProgramW6432"]
                .iter()
                .filter_map(|name| folder(name))
                .map(|programs| programs.join("TrustedQSL").join("tqsl.exe"))
                .collect(),
            System::Mac => [Some(PathBuf::from("/")), home]
                .into_iter()
                .flatten()
                .flat_map(|root| {
                    let applications = root.join("Applications");
                    [
                        applications.join("TrustedQSL/tqsl.app/Contents/MacOS/tqsl"),
                        applications.join("tqsl.app/Contents/MacOS/tqsl"),
                    ]
                })
                .collect(),
            System::Other => Vec::new(),
        };
        let name = if system == System::Windows {
            "tqsl.exe"
        } else {
            "tqsl"
        };
        if let Some(path) = variable("PATH") {
            programs.extend(
                std::env::split_paths(&path)
                    .filter(|folder| !folder.as_os_str().is_empty())
                    .map(|folder| folder.join(name)),
            );
        }
        let mut tqsl_programs: Vec<PathBuf> = Vec::new();
        for program in programs {
            if !tqsl_programs.contains(&program) {
                tqsl_programs.push(program);
            }
        }
        let registry = match system {
            System::Windows => {
                folder("SystemRoot").map(|windows| windows.join("System32").join("reg.exe"))
            }
            System::Mac | System::Other => None,
        };
        let site_origins = variable(SITE_ORIGINS_VARIABLE)
            .and_then(|origins| origins.into_string().ok())
            .map(|origins| origins.split(',').filter_map(origin).collect())
            .unwrap_or_default();
        LotwOptions {
            site_origins,
            tqsl_programs,
            registry,
            tqsl_dir,
            ..LotwOptions::default()
        }
    }

    /// The store the LoTW password is kept in.
    pub(crate) fn secrets(&self) -> Secrets {
        match &self.password_entry {
            Some(entry) => Secrets::in_system(Keeper::of_system(), entry),
            None => Secrets::in_memory(),
        }
    }
}

/// An origin as a browser writes one, from what a developer typed: no spaces around it, no
/// stroke after it, in small letters. `None` for nothing.
fn origin(typed: &str) -> Option<String> {
    let typed = typed.trim();
    let typed = typed.strip_suffix('/').unwrap_or(typed);
    (!typed.is_empty()).then(|| typed.to_ascii_lowercase())
}

/// What the threads of LoTW tell the engine.
pub(crate) enum Told {
    /// What was found on this computer: TQSL, and where the password of the login is kept; by
    /// the number of the errand that looked.
    Found {
        look: u64,
        found: tqsl::Found,
        password: Option<Kept>,
    },
    /// How a check of the login ended.
    Checked { check: u64, outcome: LoginCheck },
    /// TQSL as a request found it when it began: looked for then, and not remembered from the
    /// program's start, for it may have been updated or a Station Location renamed since.
    Looked { run: u64, found: tqsl::Found },
    /// Where a request has got to.
    Progress {
        run: u64,
        stage: Stage,
        done: usize,
        total: usize,
    },
    /// A request waits for the operator's answer to this.
    Asking { run: u64, question: Question },
    /// A request is over; with nothing to say of it, by a fault of the program.
    Ended { run: u64, ended: Option<Ended> },
}

/// How a request ended, as its thread hands it over: worked out there, so that the engine's
/// thread has only to pass it on.
pub(crate) struct Ended {
    /// What the interfaces show of it.
    pub(crate) summary: Summary,
    /// The answer for the page that asked, written out: it is as long as the request was.
    pub(crate) answer: String,
}

impl Ended {
    /// The end of a request with this outcome, its answer stamped with the time now.
    pub(crate) fn of(outcome: &Outcome) -> Ended {
        Ended {
            summary: outcome.summary(),
            answer: site::stamped(&outcome.frame(), &site::now_iso()),
        }
    }
}

/// What is done to the password before TQSL and the password are looked for.
pub(crate) enum Before {
    Nothing,
    /// Keep this password for the login.
    Store(Password),
    /// Keep the password of this login no longer.
    Forget(String),
    /// Nothing is done and nothing is looked for: who waits at the other end is told that
    /// everything asked before this is done.
    Mark(mpsc::Sender<()>),
}

/// One errand of the thread that looks: the settings as they were when it was asked.
pub(crate) struct Errand {
    /// The asker's number for it: what was found is told under it.
    pub(crate) number: u64,
    pub(crate) before: Before,
    pub(crate) tqsl_path: String,
    pub(crate) login: String,
}

/// The thread that looks for TQSL and keeps the password: both are programs of the system that
/// take their time, and the password store may ask the operator to unlock it. One thread, so
/// that what was asked first is done first.
pub(crate) struct Looker(mpsc::Sender<Errand>);

impl Looker {
    pub(crate) fn start(
        options: Arc<LotwOptions>,
        secrets: Arc<Secrets>,
        tell: impl Fn(Told) + Send + 'static,
    ) -> io::Result<Looker> {
        let (tx, rx) = mpsc::channel::<Errand>();
        std::thread::Builder::new()
            .name("lotw-look".into())
            .spawn(move || {
                for errand in rx {
                    match errand.before {
                        Before::Mark(reached) => {
                            let _ = reached.send(());
                            continue;
                        }
                        Before::Nothing => {}
                        Before::Store(password) => {
                            secrets.store(&errand.login, &password);
                        }
                        Before::Forget(login) => secrets.forget(&login),
                    }
                    let found = tqsl::look(&errand.tqsl_path, &options);
                    let password = (!errand.login.is_empty())
                        .then(|| secrets.load(&errand.login))
                        .flatten()
                        .map(|(_, kept)| kept);
                    tell(Told::Found {
                        look: errand.number,
                        found,
                        password,
                    });
                }
            })?;
        Ok(Looker(tx))
    }

    pub(crate) fn ask(&self, errand: Errand) {
        let _ = self.0.send(errand);
    }

    /// A mark behind everything asked so far: the other end hears when the thread reaches it,
    /// and finds the channel closed when there is no thread to reach it.
    pub(crate) fn mark(&self) -> mpsc::Receiver<()> {
        let (reached, rx) = mpsc::channel();
        self.ask(Errand {
            number: 0,
            before: Before::Mark(reached),
            tqsl_path: String::new(),
            login: String::new(),
        });
        rx
    }
}

/// Wait until the password is where it was last asked to be: a password just typed is on its
/// way to the store on another thread. `halted` ends the wait.
fn settled(mark: Option<&mpsc::Receiver<()>>, halted: &dyn Fn() -> bool) {
    let Some(mark) = mark else { return };
    while !halted() {
        match mark.recv_timeout(Duration::from_millis(100)) {
            Ok(()) | Err(RecvTimeoutError::Disconnected) => return,
            Err(RecvTimeoutError::Timeout) => {}
        }
    }
}

/// Ask LoTW whether it takes the login, on a thread of its own, and tell how it went.
pub(crate) fn check_login(
    check: u64,
    login: String,
    mark: Option<mpsc::Receiver<()>>,
    options: Arc<LotwOptions>,
    secrets: Arc<Secrets>,
    tell: impl Fn(Told) + Send + 'static,
) -> io::Result<()> {
    std::thread::Builder::new()
        .name("lotw-login".into())
        .spawn(move || {
            settled(mark.as_ref(), &|| false);
            let outcome = match secrets.load(&login) {
                None => LoginCheck::NoPassword,
                Some((password, _)) => {
                    let query = Query::login_check(&login, password.expose(), now());
                    match fetch::fetch(endpoint(&options), query, &password, &|| false) {
                        Ok(answer) => match report::refusal(&answer) {
                            Some(said) => LoginCheck::Refused(said),
                            None => LoginCheck::Accepted,
                        },
                        Err(Unfetched::Network(kind)) => LoginCheck::Failed(kind),
                        Err(Unfetched::Stopped) => LoginCheck::Failed(Network::Other),
                    }
                }
            };
            tell(Told::Checked { check, outcome });
        })?;
    Ok(())
}

fn endpoint(options: &LotwOptions) -> &str {
    options.endpoint.as_deref().unwrap_or(report::ENDPOINT)
}

fn now() -> UtcTime {
    UtcTime::from_unix(i64::try_from(crate::time::now_s()).unwrap_or(0))
}

/// A request of the site's page, with everything its thread works with: the settings as they
/// were when it came.
pub(crate) struct Request {
    /// The engine's number of this request: what the thread tells carries it.
    pub(crate) run: u64,
    pub(crate) frame: Sync,
    pub(crate) lang: Lang,
    pub(crate) stations: Vec<Station>,
    pub(crate) login: String,
    pub(crate) tqsl_path: String,
    /// Where the folder of its runs of TQSL is made.
    pub(crate) work_dir: PathBuf,
    pub(crate) options: Arc<LotwOptions>,
    pub(crate) secrets: Arc<Secrets>,
    /// Behind what the password store was last asked to do.
    pub(crate) mark: Option<mpsc::Receiver<()>>,
    /// The operator pressed "Stop".
    pub(crate) stop: Arc<AtomicBool>,
    /// The page that asked has gone.
    pub(crate) gone: Arc<AtomicBool>,
    /// The operator's answers to its question.
    pub(crate) answers: mpsc::Receiver<Reply>,
}

/// The body of a request's thread: the request is walked to its answer, and the engine is told
/// that it is over whatever happened on the way. A panic in the walk is a fault of the program:
/// it is told as an end with nothing to say of it, so that the place of the one request in work
/// is freed and the page is answered.
pub(crate) fn request(request: Request, tell: &dyn Fn(Told)) {
    let run = request.run;
    let walked = || walk(request, tell).map(|outcome| Ended::of(&outcome));
    let ended = catch_unwind(AssertUnwindSafe(walked)).ok().flatten();
    tell(Told::Ended { run, ended });
}

fn walk(request: Request, tell: &dyn Fn(Told)) -> Option<Outcome> {
    // The password is read here, off the engine's thread: the store may take its time, and a
    // stop or the page leaving ends the wait for it as it ends every other of the request.
    let halted = || request.stop.load(Ordering::SeqCst) || request.gone.load(Ordering::SeqCst);
    settled(request.mark.as_ref(), &halted);
    let password = (!request.login.is_empty())
        .then(|| request.secrets.load_unless(&request.login, &halted))
        .flatten()
        .map(|(password, _)| password);
    let setup = Setup {
        lang: request.lang,
        stations: &request.stations,
        // A login whose password is gone is not "no login": the operator is told the comparison
        // failed, and is asked.
        login: Login::of(&request.login, password.is_some()),
        // The test mode is the program's, from its options and from nothing else.
        test_only: request.options.test_only,
    };
    let mut walk = Walk {
        run: request.run,
        login: &request.login,
        tqsl_path: &request.tqsl_path,
        work_dir: &request.work_dir,
        options: &request.options,
        stop: &request.stop,
        gone: &request.gone,
        answers: &request.answers,
        password,
        program: None,
        workspace: None,
        tell,
    };
    perform(request.frame, &setup, &mut walk)
}

/// The world outside the program, as one request sees it.
struct Walk<'a> {
    run: u64,
    login: &'a str,
    tqsl_path: &'a str,
    work_dir: &'a PathBuf,
    options: &'a LotwOptions,
    stop: &'a AtomicBool,
    gone: &'a AtomicBool,
    answers: &'a mpsc::Receiver<Reply>,
    password: Option<Password>,
    /// TQSL as it was last found.
    program: Option<PathBuf>,
    /// The folder of this request's runs of TQSL, made for the first of them.
    workspace: Option<tqsl::Workspace>,
    tell: &'a dyn Fn(Told),
}

impl Walk<'_> {
    fn run_tqsl(&mut self, job: &Job, wait: Wait) -> Result<Ran, Unrun> {
        let Some(program) = self.program.clone() else {
            return Err(Unrun::NotStarted(String::new()));
        };
        let workspace = match self.workspace.take() {
            Some(workspace) => workspace,
            None => {
                tqsl::Workspace::new(self.work_dir).map_err(|e| Unrun::NotStarted(e.to_string()))?
            }
        };
        let ran = workspace.run(&program, job, &|| halted(&*self, wait));
        self.workspace = Some(workspace);
        ran
    }
}

impl Outside for Walk<'_> {
    fn stopped(&self) -> bool {
        self.stop.load(Ordering::SeqCst)
    }

    fn page_gone(&self) -> bool {
        self.gone.load(Ordering::SeqCst)
    }

    fn now(&self) -> UtcTime {
        now()
    }

    fn tqsl(&mut self) -> Install {
        let found = tqsl::look(self.tqsl_path, self.options);
        (self.tell)(Told::Looked {
            run: self.run,
            found: found.clone(),
        });
        self.program = found.program;
        found.install
    }

    fn report(&mut self, days: &Days, wait: Wait) -> Result<String, Unfetched> {
        // The walk asks for the list only with a login and its password.
        let Some(password) = self.password.clone() else {
            return Err(Unfetched::Network(Network::Other));
        };
        let query = Query::held(self.login, password.expose(), days);
        fetch::fetch(endpoint(self.options), query, &password, &|| {
            halted(&*self, wait)
        })
    }

    fn test_sign(&mut self, job: &Job, wait: Wait) -> Result<Ran, Unrun> {
        self.run_tqsl(job, wait)
    }

    fn upload(&mut self, job: &Job, wait: Wait) -> Result<Ran, Unrun> {
        // The walk does not come here in the test mode. Should it ever, nothing is sent.
        if self.options.test_only {
            return Err(Unrun::NotStarted(String::new()));
        }
        self.run_tqsl(job, wait)
    }

    fn progress(&mut self, stage: Stage, done: usize, total: usize) {
        (self.tell)(Told::Progress {
            run: self.run,
            stage,
            done,
            total,
        });
    }

    fn ask(&mut self, question: &Question, wait: Wait) -> Option<Reply> {
        (self.tell)(Told::Asking {
            run: self.run,
            question: question.clone(),
        });
        // The question has no time limit: the operator may be away. A stop ends the wait, and
        // so does the page that asked leaving.
        loop {
            if halted(&*self, wait) {
                return None;
            }
            match self.answers.recv_timeout(Duration::from_millis(100)) {
                Ok(reply) => return Some(reply),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return None,
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::collections::BTreeMap;
    use std::path::Path;

    use super::*;

    fn read(system: System, variables: &[(&str, &str)]) -> LotwOptions {
        let variables: BTreeMap<&str, &str> = variables.iter().copied().collect();
        LotwOptions::read(system, &|name| variables.get(name).map(OsString::from))
    }

    #[test]
    fn the_default_options_offer_nothing_and_touch_nothing() {
        let options = LotwOptions::default();
        assert!(options.site_origins.is_empty(), "the real site only");
        assert!(!options.test_only && !options.window);
        assert!(options.tqsl_programs.is_empty() && options.registry.is_none());
        assert_eq!(options.password_entry, None);
        assert_eq!(
            endpoint(&options),
            "https://lotw.arrl.org/lotwuser/lotwreport.adi"
        );
        // Passwords in memory: nothing of the system is asked.
        let secrets = options.secrets();
        assert_eq!(secrets.store("ur3pki", &Password::new("one")), Kept::Memory);
        // And nothing of the environment gets into them by itself.
        assert_eq!(read(System::Other, &[]), options);
    }

    #[test]
    fn the_developers_origins_come_from_the_environment() {
        let origins =
            |typed: &str| read(System::Other, &[(SITE_ORIGINS_VARIABLE, typed)]).site_origins;
        assert_eq!(
            origins(" https://localhost:5173/ ,,HTTPS://Dev.Example , http://127.0.0.1:8000"),
            [
                "https://localhost:5173",
                "https://dev.example",
                "http://127.0.0.1:8000"
            ]
        );
        assert!(origins("").is_empty());
        assert!(origins(" , /").is_empty());
    }

    #[test]
    fn tqsl_is_looked_for_where_each_system_keeps_it() {
        // `PATH` as the system the test runs on writes it: Windows parts it with semicolons.
        let path = std::env::join_paths(["/usr/local/bin", "", "/usr/bin", "/usr/bin"]).unwrap();
        let linux = read(
            System::Other,
            &[("HOME", "/home/op"), ("PATH", path.to_str().unwrap())],
        );
        assert_eq!(linux.tqsl_dir.as_deref(), Some(Path::new("/home/op/.tqsl")));
        assert_eq!(
            linux.tqsl_programs,
            [Path::new("/usr/local/bin/tqsl"), Path::new("/usr/bin/tqsl")]
        );
        assert_eq!(linux.registry, None);

        // `TQSLDIR` is TQSL's own way to be given another folder.
        let moved = read(
            System::Other,
            &[("HOME", "/home/op"), ("TQSLDIR", "/srv/tqsl"), ("PATH", "")],
        );
        assert_eq!(moved.tqsl_dir.as_deref(), Some(Path::new("/srv/tqsl")));
        assert!(moved.tqsl_programs.is_empty());
        let empty = read(System::Other, &[("HOME", "/home/op"), ("TQSLDIR", "")]);
        assert_eq!(empty.tqsl_dir.as_deref(), Some(Path::new("/home/op/.tqsl")));

        let mac = read(System::Mac, &[("HOME", "/Users/op"), ("PATH", "/usr/bin")]);
        assert_eq!(mac.tqsl_dir.as_deref(), Some(Path::new("/Users/op/.tqsl")));
        assert_eq!(
            mac.tqsl_programs,
            [
                Path::new("/Applications/TrustedQSL/tqsl.app/Contents/MacOS/tqsl"),
                Path::new("/Applications/tqsl.app/Contents/MacOS/tqsl"),
                Path::new("/Users/op/Applications/TrustedQSL/tqsl.app/Contents/MacOS/tqsl"),
                Path::new("/Users/op/Applications/tqsl.app/Contents/MacOS/tqsl"),
                Path::new("/usr/bin/tqsl"),
            ]
        );

        // The paths of Windows are joined here as this system joins them.
        let windows = read(
            System::Windows,
            &[
                ("APPDATA", "appdata"),
                ("ProgramFiles(x86)", "pf86"),
                ("ProgramFiles", "pf"),
                ("ProgramW6432", "pf"),
                ("SystemRoot", "windows"),
                ("PATH", "bin"),
                ("HOME", "home"),
            ],
        );
        assert_eq!(
            windows.tqsl_dir,
            Some(Path::new("appdata").join("TrustedQSL"))
        );
        assert_eq!(
            windows.tqsl_programs,
            [
                Path::new("pf86").join("TrustedQSL").join("tqsl.exe"),
                Path::new("pf").join("TrustedQSL").join("tqsl.exe"),
                Path::new("bin").join("tqsl.exe"),
            ]
        );
        assert_eq!(
            windows.registry,
            Some(Path::new("windows").join("System32").join("reg.exe"))
        );
    }

    /// A `lotw_sync` as the site's page sends one for UR3PKI: a contact with each callsign of
    /// `upload` to send, under the ids `q0`, `q1` and so on, and one with each of `check` to
    /// look up, under `c0` and so on.
    pub(crate) fn sync_text(id: &str, upload: &[&str], check: &[&str]) -> String {
        let items = |prefix: &str, calls: &[&str], from: usize| -> Vec<serde_json::Value> {
            calls
                .iter()
                .enumerate()
                .map(|(at, call)| {
                    let adif = format!(
                        "<CALL:{}>{call}<QSO_DATE:8>20261220<TIME_ON:6>1015{:02}<BAND:3>20m<MODE:2>CW<FREQ:6>14.025<STATION_CALLSIGN:6>UR3PKI<EOR>",
                        call.len(),
                        from + at
                    );
                    serde_json::json!({"id": format!("{prefix}{at}"), "adif": adif})
                })
                .collect()
        };
        serde_json::json!({
            "type": "lotw_sync",
            "id": id,
            "station": "UR3PKI",
            "header": "<ADIF_VER:5>3.1.7<EOH>",
            "upload": items("q", upload, 0),
            "check": items("c", check, upload.len()),
        })
        .to_string()
    }

    /// A request's thread tells its end once and last, with the outcome of the walk; and a
    /// fault on the way is an end with none, so that whoever waits for it is not left waiting.
    #[cfg(unix)]
    #[test]
    fn a_request_tells_its_end_and_a_panic_in_it_is_an_end_too() {
        let dir = crate::tests::temp_dir("lotw-request-end");
        let program = tqsl::tests::stand_in(&dir);
        tqsl::tests::station_data(&dir.join("tqsl-folder"), &["UR3PKI"]);
        let request = |run, stations: Vec<Station>| {
            let (answers, rx) = mpsc::channel();
            let request = Request {
                run,
                frame: serde_json::from_str(&sync_text("r1", &["DL1ABC"], &[])).unwrap(),
                lang: Lang::En,
                stations,
                login: String::new(),
                tqsl_path: program.to_str().unwrap().to_string(),
                work_dir: dir.join("work"),
                options: Arc::new(LotwOptions {
                    tqsl_dir: Some(dir.join("tqsl-folder")),
                    ..LotwOptions::default()
                }),
                secrets: Arc::new(Secrets::in_memory()),
                mark: None,
                stop: Arc::new(AtomicBool::new(false)),
                gone: Arc::new(AtomicBool::new(false)),
                answers: rx,
            };
            (request, answers)
        };
        let told = std::sync::Mutex::new(Vec::new());
        let note = |entry: String| told.lock().unwrap().push(entry);

        // No callsign is chosen: the walk ends by itself.
        let (asked, _answers) = request(7, Vec::new());
        super::request(asked, &|now| match now {
            Told::Ended { run, ended } => {
                let ended = ended.unwrap();
                let answer: serde_json::Value = serde_json::from_str(&ended.answer).unwrap();
                let answer = site::tests::unstamped(answer);
                note(format!(
                    "{run} {:?} {} {} {}",
                    ended.summary.ending, answer["type"], answer["id"], answer["status"]
                ));
            }
            _ => note("something else".into()),
        });
        assert_eq!(
            *told.lock().unwrap(),
            [r#"7 NotChosen "lotw_result" "r1" "failed""#]
        );
        told.lock().unwrap().clear();

        // The first thing told on the way panics.
        let home = Station {
            callsign: "UR3PKI".into(),
            location: "Home".into(),
            quiet: false,
        };
        let (asked, _answers) = request(8, vec![home]);
        super::request(asked, &|now| match now {
            Told::Ended { run, ended } => note(format!("{run} {}", ended.is_some())),
            Told::Looked { run, found } => note(format!("{run} {}", found.install.usable())),
            Told::Progress { .. } => panic!("a fault of the test's own making"),
            _ => note("something else".into()),
        });
        assert_eq!(*told.lock().unwrap(), ["8 true", "8 false"]);
        assert_eq!(
            std::fs::read_dir(dir.join("work")).map_or(0, Iterator::count),
            0,
            "the folder of its runs went with it"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
