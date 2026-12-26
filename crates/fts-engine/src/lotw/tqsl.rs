// SPDX-License-Identifier: GPL-3.0-only
//! Algorithm from UaHam Bridge `src/lotw/tqsl.rs` (MIT).
//!
//! TQSL as a program on this computer: where it is, what it says its version is, the Station
//! Locations in its folder, and one run of it in a folder of the run's own. What it is started
//! with and what its answers mean is `fts_core::lotw::tqsl`'s; nothing is read from its words
//! here.

// The narrowing casts, allowed in the DSP, are watched where numbers come from outside.
#![warn(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_possible_wrap
)]

use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use fts_core::lotw::tqsl::{
    Install, Job, LOG, MAX_OUTPUT, REGISTRY_QUERIES, RUN_LIMIT_SECONDS, Ran, SIGNED, Unrun,
    VERSION_ARGUMENTS, registry_value,
};

use super::LotwOptions;

/// How long TQSL may take to say its version.
const VERSION_LIMIT: Duration = Duration::from_secs(20);

/// How long `reg.exe` may take to answer.
const REGISTRY_LIMIT: Duration = Duration::from_secs(10);

/// The most of `station_data` and of a signed file that is read: a signed contact is some 300
/// bytes, and a file holds 20 000 of them.
const MAX_FILE: u64 = 64 << 20;

/// TQSL as found.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Found {
    /// The program; none when there is none.
    pub(crate) program: Option<PathBuf>,
    pub(crate) install: Install,
}

/// Look for TQSL: the program the settings name, then where its installer put it, the folders of
/// `PATH` last; ask it its version, and read the Station Locations from its folder.
pub(crate) fn look(configured: &str, options: &LotwOptions) -> Found {
    let program = program(configured, options);
    let said = program
        .as_deref()
        .and_then(|program| {
            let arguments = VERSION_ARGUMENTS.map(String::from);
            run(program, &arguments, None, VERSION_LIMIT, &|| false).ok()
        })
        .map(|(_, said)| said)
        .unwrap_or_default();
    let station_data = options
        .tqsl_dir
        .as_deref()
        .and_then(|dir| read(&dir.join("station_data")).ok())
        .unwrap_or_default();
    Found {
        program,
        install: Install::read(
            &said,
            &String::from_utf8_lossy(&station_data),
            cfg!(windows),
        ),
    }
}

/// The TQSL program: the first of the places that is a file.
fn program(configured: &str, options: &LotwOptions) -> Option<PathBuf> {
    let configured = Some(PathBuf::from(configured)).filter(|path| !path.as_os_str().is_empty());
    configured
        .into_iter()
        .chain(installed(options))
        .chain(options.tqsl_programs.iter().cloned())
        .find(|place| place.is_file())
}

/// Where the registry of Windows says TQSL was installed: its installer writes the folder there.
fn installed(options: &LotwOptions) -> Vec<PathBuf> {
    let Some(reg) = &options.registry else {
        return Vec::new();
    };
    REGISTRY_QUERIES
        .iter()
        .filter_map(|query| {
            let arguments = query.map(String::from);
            let (_, said) = run_printing(reg, &arguments, REGISTRY_LIMIT)?;
            let folder = registry_value(&String::from_utf8_lossy(&said))?.to_string();
            Some(Path::new(&folder).join("tqsl.exe"))
        })
        .collect()
}

/// A file's bytes, the first [`MAX_FILE`] of them.
fn read(path: &Path) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    fs::File::open(path)?
        .take(MAX_FILE)
        .read_to_end(&mut bytes)?;
    Ok(bytes)
}

/// A program without a console window of its own, where the system would open one.
fn quiet(program: &Path) -> Command {
    let mut command = Command::new(program);
    command.stdin(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // CREATE_NO_WINDOW.
        command.creation_flags(0x0800_0000);
    }
    command
}

/// Start a program that answers on stdout (`reg.exe`) and take what it prints, if it ends well
/// and in time.
fn run_printing(
    program: &Path,
    arguments: &[String],
    limit: Duration,
) -> Option<(Option<i32>, Vec<u8>)> {
    let mut command = quiet(program);
    command
        .args(arguments)
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut child = command.spawn().ok()?;
    let printed = child.stdout.take().map(collect);
    let status = wait(&mut child, limit, &|| false).ok()?;
    let said = printed.and_then(|printed| printed.recv_timeout(PIPE_LIMIT).ok())?;
    status.success().then_some((status.code(), said))
}

/// How long what a program printed is waited for once it has ended: its pipe closes with it,
/// unless a program it started holds the other end.
const PIPE_LIMIT: Duration = Duration::from_secs(5);

/// Read a pipe to its end on a thread of its own, keeping the first [`MAX_OUTPUT`] bytes: a
/// program whose pipe nobody reads stops when the pipe is full.
fn collect(mut pipe: impl Read + Send + 'static) -> mpsc::Receiver<Vec<u8>> {
    let (tx, rx) = mpsc::channel();
    // Without the thread nothing is sent, and the one who waits finds the channel closed.
    let _ = std::thread::Builder::new()
        .name("lotw-pipe".into())
        .spawn(move || {
            let mut kept = Vec::new();
            let _ = (&mut pipe).take(MAX_OUTPUT).read_to_end(&mut kept);
            let _ = io::copy(&mut pipe, &mut io::sink());
            let _ = tx.send(kept);
        });
    rx
}

/// Wait for a program to end, for no longer than `limit` and not past the moment `halted` says
/// so: it is ended then.
fn wait(
    child: &mut std::process::Child,
    limit: Duration,
    halted: &dyn Fn() -> bool,
) -> Result<std::process::ExitStatus, Unrun> {
    let started = Instant::now();
    loop {
        let over = if halted() {
            Unrun::Stopped
        } else if started.elapsed() >= limit {
            Unrun::TimedOut
        } else {
            match child.try_wait() {
                Ok(Some(status)) => return Ok(status),
                Ok(None) => {
                    std::thread::sleep(Duration::from_millis(50));
                    continue;
                }
                Err(e) => Unrun::NotStarted(e.to_string()),
            }
        };
        let _ = child.kill();
        let _ = child.wait();
        return Err(over);
    }
}

/// One run of a program that speaks on stderr, as TQSL does: its exit code and the first
/// [`MAX_OUTPUT`] bytes of what it said. The arguments are its arguments one by one: no shell
/// reads them.
pub(crate) fn run(
    program: &Path,
    arguments: &[String],
    folder: Option<&Path>,
    limit: Duration,
    halted: &dyn Fn() -> bool,
) -> Result<(Option<i32>, Vec<u8>), Unrun> {
    let mut command = quiet(program);
    command
        .args(arguments)
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    if let Some(folder) = folder {
        command.current_dir(folder);
    }
    let mut child = command
        .spawn()
        .map_err(|e| Unrun::NotStarted(e.to_string()))?;
    let said = child.stderr.take().map(collect);
    let status = wait(&mut child, limit, halted)?;
    let said = said
        .and_then(|said| said.recv_timeout(PIPE_LIMIT).ok())
        .unwrap_or_default();
    Ok((status.code(), said))
}

/// A new folder that is the user's alone.
#[cfg(unix)]
fn create_private(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    fs::DirBuilder::new().mode(0o700).create(path)
}

/// A new folder: on Windows it is as open as the folder it is made in, which is the user's own.
#[cfg(not(unix))]
fn create_private(path: &Path) -> io::Result<()> {
    fs::create_dir(path)
}

/// The number of the next folder of this program.
static NEXT: AtomicU64 = AtomicU64::new(0);

/// The folder a request's runs of TQSL are made in: its own, closed to other users, and removed
/// with everything in it when the request is over, however it ends.
#[derive(Debug)]
pub(crate) struct Workspace(PathBuf);

impl Workspace {
    /// A new folder under `under`.
    pub(crate) fn new(under: &Path) -> io::Result<Workspace> {
        fs::create_dir_all(under)?;
        // A folder of the name may be there, left by a program that was killed and had this
        // one's number: the next name then.
        let mut passed = 0;
        loop {
            let path = under.join(Workspace::name(NEXT.fetch_add(1, Ordering::Relaxed)));
            match create_private(&path) {
                Ok(()) => return Ok(Workspace(path)),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists && passed < 1000 => passed += 1,
                Err(e) => return Err(e),
            }
        }
    }

    /// The name of this program's folder of that number.
    fn name(number: u64) -> String {
        format!("ft-station-lotw-{}-{number}", std::process::id())
    }

    /// One run of TQSL here: the log is written, TQSL is started with the job's arguments, and
    /// what it signed into a file is taken out of the folder.
    pub(crate) fn run(
        &self,
        program: &Path,
        job: &Job,
        halted: &dyn Fn() -> bool,
    ) -> Result<Ran, Unrun> {
        let signed = self.0.join(SIGNED);
        let unwritten = |e: io::Error| Unrun::NotStarted(e.to_string());
        // A signed log of a run before must not be taken for this run's.
        match fs::remove_file(&signed) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(unwritten(e)),
            _ => {}
        }
        fs::write(self.0.join(LOG), &job.log).map_err(unwritten)?;
        let limit = Duration::from_secs(RUN_LIMIT_SECONDS);
        let ran = run(program, &job.arguments, Some(&self.0), limit, halted);
        // The signed log is read and removed whatever TQSL said, and the plain one with it.
        let file = read(&signed).unwrap_or_default();
        let _ = fs::remove_file(&signed);
        let _ = fs::remove_file(self.0.join(LOG));
        let (code, said) = ran?;
        Ok(Ran {
            code,
            said,
            signed: file,
        })
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[cfg(test)]
#[cfg(unix)]
pub(crate) mod tests {
    use std::os::unix::fs::PermissionsExt;
    use std::sync::atomic::AtomicBool;

    use super::*;
    use crate::tests::temp_dir;

    /// A stand-in for TQSL, which leaves a trace of every start beside itself: its arguments in
    /// `asked`, and for an upload the number of records in `sent`. A test signing "signs" every
    /// record of the log, but those to a callsign beginning with `X9`, which it names as TQSL
    /// names a record it does not sign; a file named `wait` beside it makes it wait for that file
    /// to go.
    const TQSL: &str = r#"#!/bin/sh
[ "$1" = probe ] && exit 0
here="$(dirname "$0")"
echo "$*" >> "$here/asked"
if [ "$1" = -v ]; then
  echo "TQSL Version 2.8.7 [v2.8.7]" >&2
  exit 255
fi
out=""; log=""; send=no
while [ $# -gt 0 ]; do
  case "$1" in
    -o) out="$2"; shift ;;
    -a|-l|-f) shift ;;
    -u) send=yes ;;
    -d|-x|-z) ;;
    *) log="$1" ;;
  esac
  shift
done
while [ -f "$here/wait" ]; do sleep 0.05; done
if [ "$send" = yes ]; then
  grep -c '<EOR>' "$log" >> "$here/sent"
  exit 0
fi
all=$(grep -c '<EOR>' "$log")
grep '<EOR>' "$log" | grep -v '^<CALL:[0-9]*>X9' | sed -n 's/^\(<CALL:[0-9]*>[^<]*\)<QSO_DATE:\([0-9]*\)>\([0-9]*\)<TIME_ON:\([0-9]*\)>\([0-9]*\)\(<BAND:[0-9]*>[^<]*\).*$/<Rec_Type:8>tCONTACT\1\6<QSO_DATE:\2>\3<QSO_TIME:\4>\5<eor>/p' > "$out"
grep '<EOR>' "$log" | grep '^<CALL:[0-9]*>X9' | sed -n 's/^<CALL:[0-9]*>\([^<]*\)<QSO_DATE:[0-9]*>\([0-9]*\)<TIME_ON:[0-9]*>\([0-9]*\)<BAND:[0-9]*>\([^<]*\).*$/\1 \2 \3 \4/p' | while read call date time band; do
  printf 'Invalid contact on line 2\nCALL: %s\nQSO_DATE: %s\nTIME_ON: %s\nBAND: %s\n\n' "$call" "$date" "$time" "$band" >&2
done
signed=$(grep -c '<eor>' "$out")
[ "$signed" = "$all" ] && exit 0
if [ "$signed" = 0 ]; then rm -f "$out"; exit 8; fi
exit 9
"#;

    /// The stand-in TQSL in a folder, ready to be started.
    pub(crate) fn stand_in(dir: &Path) -> PathBuf {
        let program = dir.join("tqsl");
        fs::write(&program, TQSL).unwrap();
        fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
        // A file just written may still be "busy" to the system for a moment.
        while Command::new(&program).arg("probe").output().is_err() {
            std::thread::sleep(Duration::from_millis(5));
        }
        program
    }

    /// TQSL's folder with one Station Location for each callsign: `Home` for the first, then
    /// `Home 2` and so on.
    pub(crate) fn station_data(dir: &Path, calls: &[&str]) {
        let mut text = String::from("<StationDataFile>\n");
        for (at, call) in calls.iter().enumerate() {
            let name = if at == 0 {
                "Home".to_string()
            } else {
                format!("Home {}", at + 1)
            };
            text.push_str(&format!(
                "<StationData name=\"{name}\"><CALL>{call}</CALL><GRIDSQUARE>KN29</GRIDSQUARE></StationData>\n"
            ));
        }
        text.push_str("</StationDataFile>\n");
        fs::create_dir_all(dir).unwrap();
        fs::write(dir.join("station_data"), text).unwrap();
    }

    /// What the stand-in was started with, one start on a line.
    pub(crate) fn asked(program: &Path) -> Vec<String> {
        fs::read_to_string(program.with_file_name("asked"))
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }

    /// The number of records of each upload the stand-in made.
    pub(crate) fn sent(program: &Path) -> Vec<String> {
        fs::read_to_string(program.with_file_name("sent"))
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }

    fn job(arguments: &[&str], records: &[&str]) -> Job {
        let mut log = String::from("ft-station <ADIF_VER:5>3.1.7<PROGRAMID:10>ft-station<EOH>\n");
        for record in records {
            log.push_str(record);
            log.push('\n');
        }
        Job {
            arguments: arguments.iter().map(|a| (*a).to_string()).collect(),
            log,
        }
    }

    const DL1ABC: &str = "<CALL:6>DL1ABC<QSO_DATE:8>20261220<TIME_ON:6>101500<BAND:3>20M<MODE:2>CW<STATION_CALLSIGN:6>UR3PKI<EOR>";
    const X9ABC: &str = "<CALL:5>X9ABC<QSO_DATE:8>20261220<TIME_ON:6>101600<BAND:3>20M<MODE:2>CW<STATION_CALLSIGN:6>UR3PKI<EOR>";

    #[test]
    fn tqsl_is_found_where_the_settings_say_and_then_where_it_is_installed() {
        let dir = temp_dir("lotw-tqsl-find");
        let (first, second) = (dir.join("a"), dir.join("b"));
        fs::create_dir_all(&first).unwrap();
        fs::create_dir_all(&second).unwrap();
        let (in_first, in_second) = (stand_in(&first), stand_in(&second));
        let folder = dir.join("tqsl-folder");
        station_data(&folder, &["ur3pki", "UR3PKI/P"]);
        let mut options = LotwOptions {
            tqsl_dir: Some(folder),
            ..LotwOptions::default()
        };

        // Nowhere to look: no TQSL, though its folder is read.
        let found = look("", &options);
        assert_eq!(found.program, None);
        assert_eq!(found.install.version, None);
        assert!(!found.install.usable());
        assert_eq!(found.install.locations.len(), 2);

        options.tqsl_programs = vec![dir.join("none/tqsl"), in_second.clone(), in_first.clone()];
        let found = look("", &options);
        assert_eq!(found.program.as_deref(), Some(in_second.as_path()));
        assert_eq!(found.install.version.as_deref(), Some("2.8.7"));
        assert!(found.install.usable());
        assert!(found.install.location("UR3PKI", "Home").is_some());
        assert!(found.install.location("UR3PKI/P", "Home 2").is_some());
        assert_eq!(
            asked(&in_second),
            ["-v"],
            "asked its version, and nothing else"
        );
        assert!(asked(&in_first).is_empty());

        // The settings come first; a path of theirs that is no file is passed over.
        let found = look(in_first.to_str().unwrap(), &options);
        assert_eq!(found.program.as_deref(), Some(in_first.as_path()));
        let found = look(dir.join("gone").to_str().unwrap(), &options);
        assert_eq!(found.program.as_deref(), Some(in_second.as_path()));
        // A folder is not a program.
        let found = look(first.to_str().unwrap(), &options);
        assert_eq!(found.program.as_deref(), Some(in_second.as_path()));

        // Without a folder of TQSL there are no Station Locations.
        options.tqsl_dir = Some(dir.join("no-folder"));
        assert!(look("", &options).install.locations.is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_program_that_says_no_version_is_not_a_usable_tqsl() {
        let found = look("/bin/sh", &LotwOptions::default());
        assert_eq!(found.program.as_deref(), Some(Path::new("/bin/sh")));
        assert_eq!(found.install.version, None);
        assert!(!found.install.usable());
    }

    /// The registry's answer is taken through the program that gives it, here a stand-in.
    #[test]
    fn where_the_registry_says_comes_before_the_other_places() {
        let dir = temp_dir("lotw-tqsl-registry");
        let installed = dir.join("TrustedQSL");
        fs::create_dir_all(&installed).unwrap();
        // The file the registry leads to is `tqsl.exe` on every system.
        let exe = installed.join("tqsl.exe");
        fs::copy(stand_in(&dir), &exe).unwrap();
        let reg = dir.join("reg");
        fs::write(
            &reg,
            format!(
                "#!/bin/sh\n[ \"$1\" = probe ] && exit 0\nprintf '%s\\n' \"$*\" >> \"{0}/reg-asked\"\n\
                 [ \"$5\" = /reg:64 ] && exit 1\n\
                 printf '\\r\\nHKEY_LOCAL_MACHINE\\\\SOFTWARE\\\\TrustedQSL\\r\\n    InstallPath    REG_SZ    {1}\\r\\n\\r\\n'\n",
                dir.display(),
                installed.display()
            ),
        )
        .unwrap();
        fs::set_permissions(&reg, fs::Permissions::from_mode(0o755)).unwrap();
        while Command::new(&reg).arg("probe").output().is_err() {
            std::thread::sleep(Duration::from_millis(5));
        }
        let options = LotwOptions {
            registry: Some(reg),
            tqsl_programs: vec![dir.join("tqsl")],
            ..LotwOptions::default()
        };
        assert_eq!(look("", &options).program.as_deref(), Some(exe.as_path()));
        assert_eq!(
            fs::read_to_string(dir.join("reg-asked")).unwrap(),
            "query HKLM\\SOFTWARE\\TrustedQSL /v InstallPath /reg:32\n\
             query HKLM\\SOFTWARE\\TrustedQSL /v InstallPath /reg:64\n"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_run_is_made_in_a_folder_of_its_own_that_goes_with_it() {
        let dir = temp_dir("lotw-tqsl-run");
        let program = stand_in(&dir);
        let under = dir.join("work");
        let workspace = Workspace::new(&under).unwrap();
        let folder = workspace.0.clone();
        assert!(folder.starts_with(&under) && folder.is_dir());
        assert_eq!(
            fs::metadata(&folder).unwrap().permissions().mode() & 0o777,
            0o700,
            "closed to other users"
        );

        let arguments = [
            "-d",
            "-x",
            "-f",
            "report",
            "-a",
            "compliant",
            "-l",
            "Home; rm -rf $HOME",
            "-z",
            "-o",
            SIGNED,
            LOG,
        ];
        let ran = workspace
            .run(&program, &job(&arguments, &[DL1ABC, X9ABC]), &|| false)
            .unwrap();
        assert_eq!(ran.code, Some(9), "one of the two was signed");
        let signed = String::from_utf8(ran.signed).unwrap();
        assert_eq!(
            signed,
            "<Rec_Type:8>tCONTACT<CALL:6>DL1ABC<BAND:3>20M<QSO_DATE:8>20261220<QSO_TIME:6>101500<eor>\n"
        );
        assert_eq!(
            String::from_utf8(ran.said).unwrap(),
            "Invalid contact on line 2\nCALL: X9ABC\nQSO_DATE: 20261220\nTIME_ON: 101600\nBAND: 20M\n\n"
        );
        assert_eq!(
            asked(&program),
            ["-d -x -f report -a compliant -l Home; rm -rf $HOME -z -o signed.tq7 log.adi"],
            "each argument as it is: no shell read them"
        );
        assert_eq!(
            fs::read_dir(&folder).unwrap().count(),
            0,
            "neither log stays behind a run"
        );

        // Nothing signed: TQSL leaves no file, and the one of the run before is not this run's.
        let ran = workspace
            .run(&program, &job(&arguments, &[X9ABC]), &|| false)
            .unwrap();
        assert_eq!((ran.code, ran.signed.len()), (Some(8), 0));

        let upload = ["-d", "-x", "-f", "report", "-a", "compliant", "-u", LOG];
        let ran = workspace
            .run(&program, &job(&upload, &[DL1ABC, X9ABC]), &|| false)
            .unwrap();
        assert_eq!((ran.code, ran.signed.len()), (Some(0), 0));
        assert_eq!(sent(&program), ["2"]);

        drop(workspace);
        assert!(!folder.exists(), "the folder goes with the request");
        assert!(under.is_dir());
        let _ = fs::remove_dir_all(&dir);
    }

    /// A folder left behind by a program that was killed, under the name this one would take,
    /// is passed over: the request gets a folder of its own all the same.
    #[test]
    fn a_folder_left_behind_is_passed_over() {
        let under = temp_dir("lotw-tqsl-left");
        let next = NEXT.load(Ordering::Relaxed);
        for n in next..next + 64 {
            fs::create_dir_all(under.join(Workspace::name(n))).unwrap();
        }
        fs::write(under.join(Workspace::name(next)).join(SIGNED), "old").unwrap();
        let workspace = Workspace::new(&under).expect("a folder of its own");
        assert!(workspace.0.starts_with(&under));
        assert_eq!(fs::read_dir(&workspace.0).unwrap().count(), 0);
        let _ = fs::remove_dir_all(&under);
    }

    #[test]
    fn a_stop_ends_the_program_and_so_does_its_time_running_out() {
        let dir = temp_dir("lotw-tqsl-stop");
        let program = stand_in(&dir);
        fs::write(dir.join("wait"), "").unwrap();
        let workspace = Workspace::new(&dir.join("work")).unwrap();
        let arguments = ["-d", "-x", "-f", "report", "-a", "compliant", "-u", LOG];

        let stop = AtomicBool::new(false);
        let started = Instant::now();
        let ran = std::thread::scope(|scope| {
            let running = scope.spawn(|| {
                workspace.run(&program, &job(&arguments, &[DL1ABC]), &|| {
                    stop.load(Ordering::SeqCst)
                })
            });
            // It is running, and waiting.
            while asked(&program).is_empty() {
                std::thread::sleep(Duration::from_millis(5));
            }
            std::thread::sleep(Duration::from_millis(100));
            assert!(!running.is_finished());
            stop.store(true, Ordering::SeqCst);
            running.join().unwrap()
        });
        assert_eq!(ran, Err(Unrun::Stopped));
        assert!(started.elapsed() < Duration::from_secs(20));
        assert!(sent(&program).is_empty(), "nothing went");

        let limit = Duration::from_millis(200);
        let ran = run(&program, &[String::from("-u")], None, limit, &|| false);
        assert_eq!(ran, Err(Unrun::TimedOut));
        assert!(sent(&program).is_empty());

        let missing = dir.join("no-such-tqsl");
        let ran = run(&missing, &[], None, limit, &|| false);
        assert!(matches!(ran, Err(Unrun::NotStarted(_))), "{ran:?}");
        let _ = fs::remove_dir_all(&dir);
    }

    /// What a program says beyond what is kept is read and dropped: it does not stop on a full
    /// pipe, and the program is not ended for it.
    #[test]
    fn a_program_that_says_a_lot_is_heard_to_its_end() {
        let dir = temp_dir("lotw-tqsl-loud");
        let loud = dir.join("loud");
        fs::write(
            &loud,
            "#!/bin/sh\n[ \"$1\" = probe ] && exit 0\nhead -c 300000 /dev/zero | tr '\\0' 'x' >&2\nexit 3\n",
        )
        .unwrap();
        fs::set_permissions(&loud, fs::Permissions::from_mode(0o755)).unwrap();
        while Command::new(&loud).arg("probe").output().is_err() {
            std::thread::sleep(Duration::from_millis(5));
        }
        let (code, said) = run(&loud, &[], None, Duration::from_secs(20), &|| false).unwrap();
        assert_eq!(code, Some(3));
        assert_eq!(said.len(), 300_000);
        assert!(said.iter().all(|byte| *byte == b'x'));
        let _ = fs::remove_dir_all(&dir);
    }
}
