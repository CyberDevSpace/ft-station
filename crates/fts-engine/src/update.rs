// SPDX-License-Identifier: GPL-3.0-only
//! "A newer version is out": the newest release asked for, and on Windows its installer fetched,
//! checked and started.
//!
//! The newest release's manifest is read from the project's releases, by a request that says
//! nothing of the operator but the program's version, and is taken as [`fts_core::release`]
//! reads it. The installer is fetched from the address built for the release's own file and
//! nowhere else, is checked by its size and SHA256 before a byte of it is written, and goes to
//! the configuration folder, where no administrator's rights are needed. Whether it is started
//! is the engine's own thread's to say: only when the operator asks, and never while the
//! station transmits.

// The narrowing casts, allowed in the DSP, are watched where numbers come from outside.
#![warn(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_possible_wrap
)]

use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use fts_core::release::{self, Manifest, Way};

pub use fts_core::release::{Arch, Build, Os, Program, RELEASES};

use crate::api::UpdateFailure;
use crate::hamlib_update::{sha256, write};

/// The configuration folder's folder the installer is fetched into.
pub const FOLDER: &str = "update";

/// The installer fetched, in [`FOLDER`].
const INSTALLER: &str = "setup.exe";

/// What the installer leaves beside the programs it installs: its uninstaller.
const UNINSTALLER: &str = "unins000.exe";

/// How long after its start the program first asks for the newest release, how long after an
/// answer it asks again, and how long after none, ms.
pub(crate) const FIRST_MS: f64 = 5000.0;
pub(crate) const EVERY_MS: f64 = 24.0 * 3_600_000.0;
pub(crate) const AGAIN_MS: f64 = 3_600_000.0;

/// How long the manifest may take to come, and the installer.
const ASK: Duration = Duration::from_secs(20);
const FETCH: Duration = Duration::from_mins(10);

/// How often a fetch says how far it has got.
const TOLD_EVERY: Duration = Duration::from_millis(250);

/// What the program tells the engine of itself for "a newer version is out"
/// ([`Options::updates`](crate::Options::updates)).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Updates {
    /// Which copy of the program this is. `None` for one built for a system or a processor no
    /// release is made for: it is told of a newer version too, and that no file of it is its
    /// own.
    pub program: Option<Program>,
    /// Where the releases are asked for: [`RELEASES`] for the programs, a listener of its own
    /// for a test.
    pub releases: String,
    /// The proxy they are asked through, if the program's environment named one as it started
    /// (`ALL_PROXY`, `HTTPS_PROXY` or `HTTP_PROXY`, with `NO_PROXY` for what goes past it). The
    /// engine at work reads no environment for another.
    pub proxy: Option<ureq::Proxy>,
}

impl Updates {
    /// What this copy of the program `build` is, asking [`RELEASES`]: the system and processor
    /// it was built for, whether the installer put it where it is and whether it was started
    /// with arguments.
    ///
    /// It reads where the program is, how it was started and what proxy its environment names,
    /// so a program calls it once, as it starts, and hands the engine what it says.
    pub fn of(build: Build) -> Updates {
        let exe = std::env::current_exe().ok();
        let words = std::env::args_os().len();
        Updates {
            program: built_for().map(|built| copy(build, built, exe.as_deref(), words)),
            releases: RELEASES.to_string(),
            proxy: ureq::Proxy::try_from_env(),
        }
    }

    /// What this copy can do about `release`, and the file of it that is the copy's own.
    pub(crate) fn offer<'a>(&self, release: &'a Manifest) -> (Way, Option<&'a release::File>) {
        match self.program {
            Some(program) => release.offer(program),
            None => (Way::NoFile, None),
        }
    }
}

/// The system and processor this program was built for, if releases are built for them.
fn built_for() -> Option<(Os, Arch)> {
    let os = if cfg!(target_os = "linux") {
        Os::Linux
    } else if cfg!(windows) {
        Os::Windows
    } else if cfg!(target_os = "macos") {
        Os::Macos
    } else {
        return None;
    };
    let arch = if cfg!(target_arch = "x86_64") {
        Arch::X86_64
    } else if cfg!(target_arch = "aarch64") {
        Arch::Aarch64
    } else {
        return None;
    };
    Some((os, arch))
}

/// The copy of the program `build`, built for the system and processor `built`, that is at
/// `exe` and was started with `words` words, its own name the first of them. The uninstaller
/// beside it is the installer's mark on Windows alone: elsewhere a file of that name says
/// nothing.
fn copy(build: Build, built: (Os, Arch), exe: Option<&Path>, words: usize) -> Program {
    let (os, arch) = built;
    Program {
        build,
        os,
        arch,
        installed: os == Os::Windows && exe.is_some_and(uninstaller_beside),
        arguments: words > 1,
    }
}

/// Whether the installer's uninstaller is in the folder of the program `exe`.
fn uninstaller_beside(exe: &Path) -> bool {
    exe.parent()
        .is_some_and(|folder| folder.join(UNINSTALLER).is_file())
}

/// The newest release where `updates` says the releases are, as its manifest tells of it;
/// `None` when it could not be asked for, or what came is no manifest.
pub(crate) fn newest(updates: &Updates) -> Option<Manifest> {
    let url = release::manifest_address(&updates.releases);
    let bytes = agent(&url, ASK, updates.proxy.as_ref())
        .get(&url)
        .call()
        .ok()?
        .body_mut()
        .with_config()
        .limit(release::LIMIT)
        .read_to_vec()
        .ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// What asks `url`: as `ft-station/<version>` and no more, over TLS to the end when it starts
/// so, whatever address an answer sends it on to, and through `proxy` or none: not through one
/// the environment names now, which is what the library would do left to itself.
fn agent(url: &str, within: Duration, proxy: Option<&ureq::Proxy>) -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_global(Some(within))
        .user_agent(format!("ft-station/{}", crate::VERSION))
        .https_only(url.starts_with("https://"))
        .proxy(proxy.cloned())
        .build()
        .into()
}

/// How a fetch goes, told while it goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Fetch {
    /// How many bytes have come.
    Got(u64),
    /// All of them have, and they are being checked.
    Checking,
}

/// Fetch the installer of a release from `url`, through `proxy` if there is one, into `folder`:
/// `size` bytes with the SHA256 `sum`, as the release's manifest has them. What came is checked
/// before anything is written, so a file that is not the release's is never on the disk; `told`
/// hears how it goes.
pub(crate) fn fetch(
    url: &str,
    proxy: Option<&ureq::Proxy>,
    size: u64,
    sum: &str,
    folder: &Path,
    mut told: impl FnMut(Fetch),
) -> Result<PathBuf, UpdateFailure> {
    let mut response = agent(url, FETCH, proxy)
        .get(url)
        .call()
        .map_err(|_| UpdateFailure::Download)?;
    // One byte more than the file has tells that what comes is not it.
    let limit = size.saturating_add(1);
    let mut body = response.body_mut().with_config().limit(limit).reader();
    let mut bytes = Vec::new();
    let mut chunk = vec![0; 64 << 10];
    let mut said = Instant::now();
    loop {
        let n = body.read(&mut chunk).map_err(|_| UpdateFailure::Download)?;
        if n == 0 {
            break;
        }
        bytes.extend_from_slice(&chunk[..n]);
        if bytes.len() as u64 > size {
            return Err(UpdateFailure::Mismatch);
        }
        if said.elapsed() >= TOLD_EVERY {
            said = Instant::now();
            told(Fetch::Got(bytes.len() as u64));
        }
    }
    told(Fetch::Checking);
    if bytes.len() as u64 != size || sha256(&bytes) != sum {
        return Err(UpdateFailure::Mismatch);
    }
    let path = folder.join(INSTALLER);
    fs::create_dir_all(folder)
        .ok()
        .and_then(|()| write(&path, &bytes).ok())
        .ok_or(UpdateFailure::Disk)?;
    Ok(path)
}

/// Remove the installer an update fetched into `folder`, and what a write that failed left of
/// it: one that was not started, or one whose work is done.
pub(crate) fn clear(folder: &Path) {
    for name in [INSTALLER, "setup.exe.part"] {
        let _ = fs::remove_file(folder.join(name));
    }
}

/// What the installer `path` is started with to update the program where it is, without a
/// window and without a question: the folder, the programs installed and whom they are
/// installed for are those of the installation it finds, and `build`, which asked for the
/// update, is started again when it is done (`installer/ft-station.iss`). What it did is in a
/// log beside it, `setup.log`.
#[cfg(any(windows, test))]
fn installer_arguments(path: &Path, build: Build) -> Vec<std::ffi::OsString> {
    use std::ffi::OsString;
    let again = match build {
        Build::Desktop => "/RELAUNCH=desktop",
        Build::Web => "/RELAUNCH=web",
    };
    let mut log = OsString::from("/LOG=");
    log.push(path.with_file_name("setup.log"));
    let said = [
        "/VERYSILENT",
        "/SUPPRESSMSGBOXES",
        "/NORESTART",
        "/SP-",
        again,
    ];
    let mut arguments: Vec<OsString> = said.into_iter().map(OsString::from).collect();
    arguments.push(log);
    arguments
}

/// Start the installer `path` ([`installer_arguments`]). It closes the program if the program
/// has not ended by then, and starts it again.
#[cfg(windows)]
pub(crate) fn launch(path: &Path, build: Build) -> io::Result<()> {
    use std::process::{Command, Stdio};
    let mut installer = Command::new(path)
        .args(installer_arguments(path, build))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    // Nobody reads how it ended: the program is closed before it does.
    std::thread::Builder::new()
        .name("update-installer".into())
        .spawn(move || installer.wait())
        .map(drop)
}

/// The installer is Windows' own: nothing is started anywhere else.
#[cfg(not(windows))]
pub(crate) fn launch(_: &Path, _: Build) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "the installer is for Windows",
    ))
}

#[cfg(test)]
pub(crate) mod tests {
    use std::collections::BTreeMap;
    use std::io::{BufRead, BufReader, Write};
    use std::net::{TcpListener, TcpStream};
    use std::sync::{Arc, Mutex};

    use super::*;
    use crate::tests::temp_dir;

    /// A listener that stands in for the project's releases: what it answers each path with,
    /// and the requests it was asked, each as its lines.
    pub(crate) struct Releases {
        pub(crate) address: String,
        answers: Arc<Mutex<BTreeMap<String, Vec<u8>>>>,
        asked: Arc<Mutex<Vec<Vec<String>>>>,
    }

    impl Releases {
        pub(crate) fn start() -> Releases {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let address = format!("http://{}", listener.local_addr().unwrap());
            let answers = Arc::new(Mutex::new(BTreeMap::<String, Vec<u8>>::new()));
            let asked = Arc::new(Mutex::new(Vec::new()));
            let (answers_too, asked_too) = (answers.clone(), asked.clone());
            std::thread::spawn(move || {
                for stream in listener.incoming() {
                    let Ok(stream) = stream else { return };
                    let _ = answer(stream, &answers_too, &asked_too);
                }
            });
            Releases {
                address,
                answers,
                asked,
            }
        }

        /// From now on `path` is answered with `body`.
        pub(crate) fn put(&self, path: &str, body: &[u8]) {
            let mut answers = self.answers.lock().unwrap();
            answers.insert(path.to_string(), body.to_vec());
        }

        /// From now on the newest release's manifest is `manifest`.
        pub(crate) fn publish(&self, manifest: &serde_json::Value) {
            let bytes = serde_json::to_vec(manifest).unwrap();
            self.put("/latest/download/manifest.json", &bytes);
        }

        /// The requests so far, the first line of each.
        pub(crate) fn asked(&self) -> Vec<String> {
            let asked = self.asked.lock().unwrap();
            asked.iter().map(|lines| lines[0].clone()).collect()
        }

        fn requests(&self) -> Vec<Vec<String>> {
            self.asked.lock().unwrap().clone()
        }

        /// What the copy `program` hands its engine, to ask here and through no proxy.
        pub(crate) fn updates(&self, program: impl Into<Option<Program>>) -> Updates {
            Updates {
                program: program.into(),
                releases: self.address.clone(),
                proxy: None,
            }
        }
    }

    /// A copy of the program, for where it does not matter which.
    const COPY: Program = Program {
        build: Build::Web,
        os: Os::Linux,
        arch: Arch::X86_64,
        installed: false,
        arguments: false,
    };

    fn answer(
        mut stream: TcpStream,
        answers: &Mutex<BTreeMap<String, Vec<u8>>>,
        asked: &Mutex<Vec<Vec<String>>>,
    ) -> io::Result<()> {
        let mut lines = Vec::new();
        for line in BufReader::new(stream.try_clone()?).lines() {
            let line = line?;
            if line.is_empty() {
                break;
            }
            lines.push(line);
        }
        let path = lines.first().and_then(|l| l.split(' ').nth(1));
        let body = path.and_then(|p| answers.lock().unwrap().get(p).cloned());
        asked.lock().unwrap().push(lines);
        let head = match &body {
            Some(body) => format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n", body.len()),
            None => "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n".to_string(),
        };
        stream.write_all(format!("{head}Connection: close\r\n\r\n").as_bytes())?;
        stream.write_all(&body.unwrap_or_default())
    }

    /// A release's manifest: the installer for Intel processors, `installer`, and two of the
    /// archives.
    pub(crate) fn manifest(version: &str, installer: &[u8]) -> serde_json::Value {
        let sum = sha256(installer);
        serde_json::json!({
            "version": version,
            "notes": {"en": "What is new.", "uk": "Що нового."},
            "files": [
                {"file": "ft-station-desktop-linux-x86_64.tar.gz", "kind": "archive",
                 "build": "desktop", "os": "linux", "arch": "x86_64", "size": 7, "sha256": sum},
                {"file": "ft-station-web-windows-x86_64.zip", "kind": "archive",
                 "build": "web", "os": "windows", "arch": "x86_64", "size": 8, "sha256": sum},
                {"file": "ft-station-windows-x86_64-setup.exe", "kind": "installer",
                 "os": "windows", "arch": "x86_64", "size": installer.len(), "sha256": sum},
            ],
        })
    }

    /// The request for the newest release says the program's name and version, and nothing else
    /// of whoever runs it.
    #[test]
    fn the_request_names_the_program_and_nothing_of_the_operator() {
        let releases = Releases::start();
        releases.publish(&manifest("0.2.0", b"an installer"));
        let m = newest(&releases.updates(COPY)).unwrap();
        assert_eq!(m.version(), "0.2.0");
        let requests = releases.requests();
        assert_eq!(requests.len(), 1);
        let mut lines: Vec<String> = requests[0].iter().map(|l| l.to_lowercase()).collect();
        lines.sort();
        let host = releases.address.trim_start_matches("http://");
        let expected = [
            "accept: */*".to_string(),
            "get /latest/download/manifest.json http/1.1".to_string(),
            format!("host: {host}"),
            format!("user-agent: ft-station/{}", crate::VERSION),
        ];
        assert_eq!(lines, expected);
    }

    /// No answer, an answer that is no manifest and one too long to be one are all no release.
    #[test]
    fn what_is_no_manifest_is_no_release() {
        let releases = Releases::start();
        let mut updates = releases.updates(COPY);
        assert_eq!(newest(&updates), None, "404");
        for body in [&b""[..], b"<html>busy</html>", b"{\"version\": 2}", b"{"] {
            releases.put("/latest/download/manifest.json", body);
            assert_eq!(newest(&updates), None, "{body:?}");
        }
        // A manifest that reads, with notes that take it past the limit.
        let mut long = manifest("0.2.0", b"an installer");
        releases.publish(&long);
        assert!(newest(&updates).is_some());
        let limit = usize::try_from(release::LIMIT).unwrap();
        long["notes"]["en"] = "a".repeat(limit).into();
        releases.publish(&long);
        assert_eq!(newest(&updates), None, "past the limit");
        // Nobody listens there.
        let nowhere = TcpListener::bind("127.0.0.1:0").unwrap();
        updates.releases = format!("http://{}", nowhere.local_addr().unwrap());
        drop(nowhere);
        assert_eq!(newest(&updates), None);
    }

    /// What is asked goes through the proxy the program named as it started, and through none
    /// when it named none.
    #[test]
    fn the_proxy_is_the_one_the_program_named() {
        let releases = Releases::start();
        releases.publish(&manifest("0.2.0", b"an installer"));
        let proxy = Releases::start();
        let mut updates = releases.updates(COPY);
        updates.proxy = Some(ureq::Proxy::new(&proxy.address).unwrap());
        // The proxy is asked for the way to the releases; this one gives none.
        let host = releases.address.trim_start_matches("http://");
        assert_eq!(newest(&updates), None);
        let url = format!("{}/download/v0.2.0/setup.exe", releases.address);
        let through = fetch(&url, updates.proxy.as_ref(), 1, "", Path::new(""), |_| {});
        assert_eq!(through, Err(UpdateFailure::Download));
        let way = format!("CONNECT {host} HTTP/1.1");
        assert_eq!(proxy.asked(), [way.clone(), way]);
        assert_eq!(releases.asked(), [""; 0], "nothing went past the proxy");
        // No proxy named: the releases are asked themselves.
        updates.proxy = None;
        assert!(newest(&updates).is_some());
        assert_eq!((proxy.asked().len(), releases.asked().len()), (2, 1));
    }

    /// The installer goes to the disk only when it is the release's, by its size and its sum.
    #[test]
    fn a_file_that_is_not_the_releases_is_never_written() {
        let dir = temp_dir("update-fetch");
        let folder = dir.join(FOLDER);
        let releases = Releases::start();
        let installer = b"the installer of the release".repeat(40_000);
        let sum = sha256(&installer);
        let size = installer.len() as u64;
        let url = format!("{}/download/v0.2.0/setup.exe", releases.address);
        let mut told = Vec::new();
        let mut fetch_it =
            |size: u64, sum: &str| fetch(&url, None, size, sum, &folder, |t| told.push(t));

        assert_eq!(fetch_it(size, &sum), Err(UpdateFailure::Download), "404");
        releases.put("/download/v0.2.0/setup.exe", &installer);
        let other = sha256(b"another file");
        assert_eq!(fetch_it(size, &other), Err(UpdateFailure::Mismatch));
        assert_eq!(fetch_it(size - 1, &sum), Err(UpdateFailure::Mismatch));
        assert_eq!(fetch_it(size + 1, &sum), Err(UpdateFailure::Mismatch));
        assert!(!folder.exists(), "nothing was written");

        let path = fetch_it(size, &sum).unwrap();
        assert_eq!(path, folder.join("setup.exe"));
        assert_eq!(fs::read(&path).unwrap(), installer);
        assert_eq!(told.last(), Some(&Fetch::Checking));
        let got = told.iter().filter_map(|t| match t {
            Fetch::Got(n) => Some(*n),
            Fetch::Checking => None,
        });
        assert!(
            got.clone().all(|n| n <= size) && got.is_sorted(),
            "{told:?}"
        );
        let names: Vec<_> = fs::read_dir(&folder).unwrap().collect();
        assert_eq!(names.len(), 1, "nothing beside it");

        clear(&folder);
        assert!(!path.exists());
        clear(&folder);
        // Where nothing can be written.
        fs::write(dir.join("a file"), b"").unwrap();
        let blocked = fetch(&url, None, size, &sum, &dir.join("a file"), |_| {});
        assert_eq!(blocked, Err(UpdateFailure::Disk));
        let _ = fs::remove_dir_all(&dir);
    }

    /// The installer is told to work without a window, to keep what it finds, and which program
    /// to start again; it is started on Windows alone, and one that cannot be started is not
    /// said to have been.
    #[test]
    fn the_installer_is_started_silently_and_starts_the_program_again() {
        let path = Path::new("config").join(FOLDER).join(INSTALLER);
        let said = |build| {
            let arguments = installer_arguments(&path, build);
            let texts = arguments.iter().map(|a| a.to_string_lossy().into_owned());
            texts.collect::<Vec<_>>()
        };
        let log = Path::new("config").join(FOLDER).join("setup.log");
        let log = format!("/LOG={}", log.display());
        let silent = ["/VERYSILENT", "/SUPPRESSMSGBOXES", "/NORESTART", "/SP-"];
        let desktop = [&silent[..], &["/RELAUNCH=desktop", log.as_str()]].concat();
        assert_eq!(said(Build::Desktop), desktop);
        let web = [&silent[..], &["/RELAUNCH=web", log.as_str()]].concat();
        assert_eq!(said(Build::Web), web);
        // Nothing of where it installs, what, or for whom: the installation found says.
        for word in [
            "/DIR",
            "/COMPONENTS",
            "/TYPE",
            "/ALLUSERS",
            "/CURRENTUSER",
            "/TASKS",
        ] {
            assert!(
                !said(Build::Web).iter().any(|a| a.starts_with(word)),
                "{word}"
            );
        }
        // What cannot be started is not said to have been, so the program stays as it is: on
        // Windows nothing is at this path, and anywhere else nothing starts what is.
        let dir = temp_dir("update-launch");
        let refused = launch(&dir.join(INSTALLER), Build::Desktop).unwrap_err();
        if cfg!(not(windows)) {
            assert_eq!(refused.kind(), io::ErrorKind::Unsupported);
        }
        let _ = fs::remove_dir_all(&dir);
    }

    /// A copy is one the installer put there by the uninstaller beside it.
    #[test]
    fn a_copy_tells_what_it_is() {
        let dir = temp_dir("update-copy");
        let exe = dir.join("ft-station-desktop.exe");
        assert!(!uninstaller_beside(&exe));
        fs::create_dir_all(dir.join(UNINSTALLER)).unwrap();
        assert!(!uninstaller_beside(&exe), "a folder of that name is not it");
        fs::remove_dir(dir.join(UNINSTALLER)).unwrap();
        fs::write(dir.join(UNINSTALLER), b"MZ").unwrap();
        assert!(uninstaller_beside(&exe));
        assert!(!uninstaller_beside(Path::new("")));
        // It is the installer's mark on Windows alone, and what a copy was started with past
        // its own name are its arguments.
        let (windows, linux) = ((Os::Windows, Arch::Aarch64), (Os::Linux, Arch::X86_64));
        let set_up = Program {
            build: Build::Desktop,
            os: Os::Windows,
            arch: Arch::Aarch64,
            installed: true,
            arguments: false,
        };
        assert_eq!(copy(Build::Desktop, windows, Some(&exe), 1), set_up);
        let elsewhere = dir.join("elsewhere").join("ft-station-desktop.exe");
        assert!(!copy(Build::Desktop, windows, Some(&elsewhere), 1).installed);
        assert!(!copy(Build::Desktop, windows, None, 1).installed);
        assert!(!copy(Build::Desktop, linux, Some(&exe), 1).installed);
        for (words, arguments) in [(0, false), (1, false), (2, true), (7, true)] {
            let started = copy(Build::Web, linux, None, words);
            assert_eq!(started.arguments, arguments, "{words} words");
        }
        let _ = fs::remove_dir_all(&dir);

        // The copy the tests are: of a system releases are built for, not installed.
        let this = Updates::of(Build::Web);
        assert_eq!(this.releases, RELEASES);
        let program = this.program.unwrap();
        assert_eq!(program.build, Build::Web);
        assert!(!program.installed);
        assert_eq!(program.os == Os::Windows, cfg!(windows));
        assert_eq!(program.os == Os::Linux, cfg!(target_os = "linux"));
        assert_eq!(program.os == Os::Macos, cfg!(target_os = "macos"));
        assert_eq!(program.arch == Arch::X86_64, cfg!(target_arch = "x86_64"));
        // What a copy is offered of a release: its own file, or, built for a system no release
        // is made for, none.
        let release: Manifest = serde_json::from_value(manifest("0.2.0", b"an installer")).unwrap();
        let desktop = Program {
            build: Build::Desktop,
            ..COPY
        };
        let linux = Updates {
            program: Some(desktop),
            ..this.clone()
        };
        let (way, file) = linux.offer(&release);
        let name = file.map(release::File::name);
        let own = "ft-station-desktop-linux-x86_64.tar.gz";
        assert_eq!((way, name), (Way::System, Some(own)));
        let odd = Updates {
            program: None,
            ..this
        };
        assert_eq!(odd.offer(&release), (Way::NoFile, None));
    }
}
