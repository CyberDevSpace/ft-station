// SPDX-License-Identifier: GPL-3.0-only
//! A release of the program, as the `manifest.json` published with it tells of it: its version,
//! what is new in two languages, and each file with its size, its SHA256 and what it is.
//!
//! ```json
//! {"version": "0.2.0",
//!  "notes": {"en": "What is new.", "uk": "Що нового."},
//!  "files": [
//!    {"file": "ft-station-desktop-linux-x86_64.tar.gz", "kind": "archive", "build": "desktop",
//!     "os": "linux", "arch": "x86_64", "size": 21504312, "sha256": "64 hexadecimal digits"},
//!    {"file": "ft-station-windows-x86_64-setup.exe", "kind": "installer",
//!     "os": "windows", "arch": "x86_64", "size": 30211840, "sha256": "64 hexadecimal digits"}]}
//! ```
//!
//! The manifest comes from the network, so nothing in it is taken on trust. It is read with
//! `serde`, [`LIMIT`] bytes of it at most. Its version is three numbers and a file's name is of
//! plain characters, since both go into an address. An entry without a size, without a SHA256 of
//! 64 hexadecimal digits or of a kind this version does not know is left out, and the rest stays.
//! Where a file is fetched from is built here from the version and the name
//! ([`Manifest::address`]): an address the manifest gives is never read.

// The narrowing casts, allowed in the DSP, are watched where numbers come from outside.
#![warn(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_possible_wrap
)]

use serde::de::IgnoredAny;
use serde::{Deserialize, Serialize};

/// Where the project's releases are: the newest one's manifest and every file are under it.
pub const RELEASES: &str = "https://github.com/CyberDevSpace/ft-station/releases";

/// The manifest's name among the files of a release.
pub const MANIFEST: &str = "manifest.json";

/// A manifest is a few kilobytes, most of them the notes: one past this is not read.
pub const LIMIT: u64 = 256 << 10;

/// A file of a release is some tens of megabytes: an entry that says more than this is left out.
pub const FILE_LIMIT: u64 = 256 << 20;

/// The characters a file's name may have, at most.
const NAME_LIMIT: usize = 100;

/// The two programs of a release: the station in a window, and the one behind a web page.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Build {
    Desktop,
    Web,
}

/// The systems a release is built for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Os {
    Linux,
    Windows,
    Macos,
}

/// The processors a release is built for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Arch {
    #[serde(rename = "x86_64")]
    X86_64,
    #[serde(rename = "aarch64")]
    Aarch64,
}

/// What a file of a release is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    /// The archive of one program for one system and processor, to unpack anywhere.
    Archive { build: Build, os: Os, arch: Arch },
    /// Windows' installer of both programs, for one processor.
    Installer { arch: Arch },
}

/// A file of a release: what it is, and what tells it from any other file of that name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct File {
    name: String,
    size: u64,
    sha256: String,
    kind: Kind,
}

impl File {
    /// Its name among the release's files: letters, digits, `.`, `_` and `-`, the first of them
    /// a letter or a digit.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Its length, bytes: from 1 to [`FILE_LIMIT`].
    pub fn size(&self) -> u64 {
        self.size
    }

    /// Its SHA256: 64 hexadecimal digits, the letters small.
    pub fn sha256(&self) -> &str {
        &self.sha256
    }

    pub fn kind(&self) -> Kind {
        self.kind
    }

    /// The file an entry of the manifest tells of, if it tells of one whole.
    fn read(wire: WireFile) -> Option<File> {
        let kind = match (wire.kind, wire.build, wire.os) {
            (WireKind::Archive, Some(build), os) => Kind::Archive {
                build,
                os,
                arch: wire.arch,
            },
            (WireKind::Installer, _, Os::Windows) => Kind::Installer { arch: wire.arch },
            _ => return None,
        };
        let sha256 = wire.sha256.to_ascii_lowercase();
        let summed = sha256.len() == 64 && sha256.bytes().all(|b| b.is_ascii_hexdigit());
        let sized = (1..=FILE_LIMIT).contains(&wire.size);
        (plain(&wire.file) && sized && summed).then_some(File {
            name: wire.file,
            size: wire.size,
            sha256,
            kind,
        })
    }
}

/// Whether `name` is a file's name of plain characters: nothing in it leaves the address it is
/// put into, or the folder a file of that name is written to.
fn plain(name: &str) -> bool {
    let mut bytes = name.bytes();
    name.len() <= NAME_LIMIT
        && bytes.next().is_some_and(|b| b.is_ascii_alphanumeric())
        && bytes.all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// What is new in a release, in English and in Ukrainian: text as its author wrote it, to be
/// shown as text.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Notes {
    pub en: String,
    pub uk: String,
}

/// A version of the program: the three numbers `Cargo.toml` gives it. One with more after them
/// (`0.2.0-rc.1`) is a version before its release, and all such of one release are one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Version {
    numbers: [u32; 3],
    /// Nothing follows the numbers.
    release: bool,
}

impl Version {
    /// `0.2.0`, or `0.2.0-rc.1`; `None` for anything else.
    pub fn parse(text: &str) -> Option<Version> {
        let (numbers, release) = match text.split_once('-') {
            Some((numbers, _)) => (numbers, false),
            None => (text, true),
        };
        let mut parts = numbers.split('.');
        let mut numbers = [0; 3];
        for n in &mut numbers {
            *n = number(parts.next()?)?;
        }
        parts
            .next()
            .is_none()
            .then_some(Version { numbers, release })
    }
}

/// A number of a version: digits alone, where `parse` would take a sign too, and none in front
/// of them that says nothing, so that a version written from its numbers is the text it was
/// read from.
fn number(digits: &str) -> Option<u32> {
    let written = !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit());
    let short = digits.len() == 1 || !digits.starts_with('0');
    (written && short).then(|| digits.parse().ok()).flatten()
}

/// A copy of the program, as far as a release goes: which of its files is this copy's own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Program {
    pub build: Build,
    pub os: Os,
    pub arch: Arch,
    /// The installer put it where it is, on Windows: the installer's uninstaller is beside it.
    pub installed: bool,
    /// It was started with arguments of its own: another configuration folder, another address
    /// to serve the page on. The installer starts the program again without them.
    pub arguments: bool,
}

/// What a copy of the program can do about a newer release.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Way {
    /// Update itself when the operator says so: the installer put it there, and the release
    /// has the installer for its processor.
    Install,
    /// The operator fetches the archive of its build: no installer is made for its system.
    System,
    /// The operator fetches the archive of its build: on Windows, and unpacked from one
    /// rather than put there by the installer.
    Unpacked,
    /// The operator fetches the installer and runs it: the copy was started with arguments
    /// of its own, which it would come back without.
    Arguments,
    /// The release has no file for this copy.
    NoFile,
}

/// A release, as its manifest told of it and as far as it held.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(try_from = "Wire")]
pub struct Manifest {
    version: Version,
    notes: Notes,
    files: Vec<File>,
}

impl Manifest {
    /// The release's version, as its tag has it after the `v`: `0.2.0`.
    pub fn version(&self) -> String {
        let [major, minor, patch] = self.version.numbers;
        format!("{major}.{minor}.{patch}")
    }

    pub fn notes(&self) -> &Notes {
        &self.notes
    }

    /// The files it told of whole.
    pub fn files(&self) -> &[File] {
        &self.files
    }

    /// Whether the release is news for a copy of the version `current` whose operator closed the
    /// notice of the version `dismissed`, empty for none: it is newer than both. A copy whose
    /// own version does not read is told of nothing.
    pub fn news_for(&self, current: &str, dismissed: &str) -> bool {
        Version::parse(current).is_some_and(|c| self.version > c)
            && Version::parse(dismissed).is_none_or(|d| self.version > d)
    }

    /// What `program` can do about the release, and the file of it that is the copy's own: the
    /// installer of its processor for a copy the installer put there, the archive of its build
    /// for any other.
    pub fn offer(&self, program: Program) -> (Way, Option<&File>) {
        let set_up = program.installed && program.os == Os::Windows;
        let own = if set_up {
            Kind::Installer { arch: program.arch }
        } else {
            Kind::Archive {
                build: program.build,
                os: program.os,
                arch: program.arch,
            }
        };
        let Some(file) = self.files.iter().find(|f| f.kind == own) else {
            return (Way::NoFile, None);
        };
        let way = match (set_up, program.arguments, program.os) {
            (true, false, _) => Way::Install,
            (true, true, _) => Way::Arguments,
            (false, _, Os::Windows) => Way::Unpacked,
            (false, _, Os::Linux | Os::Macos) => Way::System,
        };
        (way, Some(file))
    }

    /// Where `file` of the release is fetched from, `releases` being where the releases are
    /// ([`RELEASES`]): the release by its tag, then the file by its name.
    pub fn address(&self, releases: &str, file: &File) -> String {
        format!("{releases}/download/v{}/{}", self.version(), file.name)
    }

    /// The release's own page, for a person to read.
    pub fn page(&self, releases: &str) -> String {
        format!("{releases}/tag/v{}", self.version())
    }
}

/// Where the newest release's manifest is read from, `releases` being where the releases are.
pub fn manifest_address(releases: &str) -> String {
    format!("{releases}/latest/download/{MANIFEST}")
}

/// The manifest as it is written.
#[derive(Deserialize)]
struct Wire {
    version: String,
    #[serde(default)]
    notes: Notes,
    #[serde(default)]
    files: Vec<Entry>,
}

/// An entry of `files`: one that tells of a file, or whatever else stands there.
#[derive(Deserialize)]
#[serde(untagged)]
enum Entry {
    File(WireFile),
    Other(IgnoredAny),
}

#[derive(Deserialize)]
struct WireFile {
    file: String,
    kind: WireKind,
    build: Option<Build>,
    os: Os,
    arch: Arch,
    size: u64,
    sha256: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum WireKind {
    Archive,
    Installer,
}

impl TryFrom<Wire> for Manifest {
    type Error = &'static str;

    fn try_from(wire: Wire) -> Result<Manifest, Self::Error> {
        let version = Version::parse(&wire.version)
            .filter(|v| v.release)
            .ok_or("the version is not three numbers")?;
        let files = wire.files.into_iter().filter_map(|entry| match entry {
            Entry::File(file) => File::read(file),
            Entry::Other(_) => None,
        });
        Ok(Manifest {
            version,
            notes: wire.notes,
            files: files.collect(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use serde_json::{Value, json};

    const SUM: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    fn archive(build: &str, os: &str, arch: &str) -> Value {
        let ext = if os == "linux" { "tar.gz" } else { "zip" };
        json!({"file": format!("ft-station-{build}-{os}-{arch}.{ext}"), "kind": "archive",
               "build": build, "os": os, "arch": arch, "size": 21_504_312, "sha256": SUM})
    }

    fn installer(arch: &str) -> Value {
        json!({"file": format!("ft-station-windows-{arch}-setup.exe"), "kind": "installer",
               "os": "windows", "arch": arch, "size": 30_211_840, "sha256": SUM})
    }

    /// A release as CI publishes one: twelve archives and two installers.
    fn release(version: &str) -> Value {
        let mut files = Vec::new();
        for build in ["web", "desktop"] {
            for os in ["linux", "windows", "macos"] {
                for arch in ["x86_64", "aarch64"] {
                    files.push(archive(build, os, arch));
                }
            }
        }
        files.extend(["x86_64", "aarch64"].map(installer));
        json!({"version": version, "notes": {"en": "What is new.", "uk": "Що нового."},
               "files": files})
    }

    fn read(manifest: &Value) -> Option<Manifest> {
        serde_json::from_value(manifest.clone()).ok()
    }

    /// The manifest of `version` with `files` alone.
    fn with(version: &str, files: &[Value]) -> Option<Manifest> {
        read(&json!({"version": version, "files": files}))
    }

    fn names(manifest: &Manifest) -> Vec<&str> {
        manifest.files().iter().map(File::name).collect()
    }

    fn program(build: Build, os: Os, arch: Arch) -> Program {
        Program {
            build,
            os,
            arch,
            installed: false,
            arguments: false,
        }
    }

    #[test]
    fn a_manifest_tells_of_the_release() {
        let m = read(&release("0.2.0")).unwrap();
        assert_eq!(m.version(), "0.2.0");
        assert_eq!(m.notes().en, "What is new.");
        assert_eq!(m.notes().uk, "Що нового.");
        assert_eq!(m.files().len(), 14);
        let first = &m.files()[0];
        assert_eq!(first.name(), "ft-station-web-linux-x86_64.tar.gz");
        assert_eq!((first.size(), first.sha256()), (21_504_312, SUM));
        let kind = Kind::Archive {
            build: Build::Web,
            os: Os::Linux,
            arch: Arch::X86_64,
        };
        assert_eq!(first.kind(), kind);
        let last = &m.files()[13];
        assert_eq!(last.name(), "ft-station-windows-aarch64-setup.exe");
        let kind = Kind::Installer {
            arch: Arch::Aarch64,
        };
        assert_eq!(last.kind(), kind);
        // The words of the manifest are those of the files' names.
        for (word, build) in [("desktop", Build::Desktop), ("web", Build::Web)] {
            assert_eq!(serde_json::to_value(build).unwrap(), word);
        }
        for (word, os) in [
            ("linux", Os::Linux),
            ("windows", Os::Windows),
            ("macos", Os::Macos),
        ] {
            assert_eq!(serde_json::to_value(os).unwrap(), word);
        }
        for (word, arch) in [("x86_64", Arch::X86_64), ("aarch64", Arch::Aarch64)] {
            assert_eq!(serde_json::to_value(arch).unwrap(), word);
        }
        // A release with no notes and no files is one all the same: its version is news.
        let bare = read(&json!({"version": "1.0.0"})).unwrap();
        assert_eq!((bare.notes(), bare.files().len()), (&Notes::default(), 0));
        // Fourteen files, and notes of ten thousand letters in each language, are well within
        // what is read of a manifest.
        let mut long = release("0.2.0");
        long["notes"] = json!({"en": "n".repeat(10_000), "uk": "н".repeat(10_000)});
        let bytes = serde_json::to_vec(&long).unwrap().len();
        assert!((bytes as u64) < LIMIT / 4, "{bytes}");
    }

    /// An entry that does not tell of a file whole is left out, and the others stay.
    #[test]
    fn an_entry_that_is_not_whole_is_left_out() {
        let good = installer("x86_64");
        let change = |key: &str, value: Value| {
            let mut entry = good.clone();
            entry[key] = value;
            entry
        };
        let without = |key: &str| {
            let mut entry = good.clone();
            entry.as_object_mut().unwrap().remove(key);
            entry
        };
        let bad = [
            without("size"),
            without("sha256"),
            without("file"),
            without("kind"),
            without("arch"),
            without("os"),
            change("size", json!(0)),
            change("size", json!(FILE_LIMIT + 1)),
            change("size", json!(-5)),
            change("size", json!(1.5)),
            change("size", json!("30211840")),
            change("sha256", json!(&SUM[1..])),
            change("sha256", json!(format!("{SUM}0"))),
            change("sha256", json!(format!("{}g", &SUM[1..]))),
            change("sha256", json!(format!("{} ", &SUM[1..]))),
            change("file", json!("")),
            change("file", json!(".hidden.exe")),
            change("file", json!("-setup.exe")),
            change("file", json!("../setup.exe")),
            change("file", json!("a/setup.exe")),
            change("file", json!("a\\setup.exe")),
            change("file", json!("setup.exe?x=1")),
            change("file", json!("setup exe")),
            change("file", json!("setup%2eexe")),
            change("file", json!("сетап.exe")),
            change("file", json!("a".repeat(NAME_LIMIT + 1))),
            change("kind", json!("dmg")),
            change("arch", json!("riscv64")),
            // An installer is Windows' own.
            change("os", json!("linux")),
            change("os", json!("freebsd")),
            // An archive is of one of the two programs.
            json!({"file": "a.zip", "kind": "archive", "os": "linux", "arch": "x86_64",
                   "size": 5, "sha256": SUM}),
            json!({"file": "a.zip", "kind": "archive", "build": "cli", "os": "linux",
                   "arch": "x86_64", "size": 5, "sha256": SUM}),
            json!(null),
            json!("ft-station-windows-x86_64-setup.exe"),
            json!([good.clone()]),
            json!(7),
        ];
        for entry in &bad {
            let m = with("0.2.0", &[entry.clone(), good.clone()]).unwrap();
            assert_eq!(
                names(&m),
                ["ft-station-windows-x86_64-setup.exe"],
                "{entry}"
            );
        }
        // What is whole, at the edges of what is taken.
        let edges = [
            change("size", json!(1)),
            change("size", json!(FILE_LIMIT)),
            change("file", json!("a".repeat(NAME_LIMIT))),
            change("file", json!("7z_a-b.c")),
        ];
        for entry in &edges {
            let m = with("0.2.0", std::slice::from_ref(entry)).unwrap();
            assert_eq!(m.files().len(), 1, "{entry}");
        }
        // The digits of a sum are told apart by nothing but their case.
        let upper = with("0.2.0", &[change("sha256", json!(SUM.to_uppercase()))]).unwrap();
        assert_eq!(upper.files()[0].sha256(), SUM);
    }

    /// A manifest whose version is not three numbers tells of no release: the version goes into
    /// the address its files are fetched from.
    #[test]
    fn a_manifest_without_a_version_of_three_numbers_is_none() {
        for version in [
            "",
            "0.2",
            "0.2.0.1",
            "v0.2.0",
            "0.2.0-rc.1",
            "0.2.x",
            "0.02.0",
            "00.2.0",
            "+0.2.0",
            "0.2.0 ",
            " 0.2.0",
            "0.2.0\n",
            "0..0",
            "0.2.",
            "0.2.0/../../x",
            "0.2.4294967296",
            "٠.٢.٠",
        ] {
            assert_eq!(read(&release(version)), None, "{version:?}");
        }
        assert_eq!(
            read(&release("0.2.4294967295")).unwrap().version(),
            "0.2.4294967295"
        );
        assert_eq!(read(&release("10.0.0")).unwrap().version(), "10.0.0");
        for manifest in [
            json!({"notes": {}, "files": []}),
            json!({"version": 2, "files": []}),
            json!({"version": "0.2.0", "files": {}}),
            json!({"version": "0.2.0", "notes": "new"}),
            json!([release("0.2.0")]),
            json!(null),
        ] {
            assert_eq!(read(&manifest), None, "{manifest}");
        }
        for text in [
            "",
            "{",
            "not a manifest",
            "{\"version\": \"0.2.0\"",
            "\u{feff}{}",
        ] {
            assert!(serde_json::from_str::<Manifest>(text).is_err(), "{text:?}");
        }
    }

    #[test]
    fn a_version_is_newer_by_its_numbers() {
        let v = |text: &str| Version::parse(text).unwrap();
        assert!(v("0.2.0") > v("0.1.9"));
        assert!(v("0.10.0") > v("0.9.1"), "numbers, not text");
        assert!(v("1.0.0") > v("0.99.99"));
        assert!(v("0.2.1") > v("0.2.0"));
        assert_eq!(v("0.2.0"), v("0.2.0"));
        // A version before its release is older than the release, and newer than the one before.
        assert!(v("0.2.0") > v("0.2.0-rc.1"));
        assert!(v("0.2.0-rc.1") > v("0.1.9"));
        assert_eq!(v("0.2.0-rc.1"), v("0.2.0-rc.2"));
        for text in [
            "", "0.2", "0.2.0.1", "a.b.c", "0.2.-1", "-0.2.0", "0.2.0x", "1.2.3 ",
        ] {
            assert_eq!(Version::parse(text), None, "{text:?}");
        }
    }

    /// A release is news when it is newer than the copy and than the version whose notice the
    /// operator closed.
    #[test]
    fn a_release_is_news_until_its_notice_is_closed() {
        let m = read(&release("0.2.0")).unwrap();
        assert!(m.news_for("0.1.0", ""));
        assert!(m.news_for("0.1.9", ""));
        assert!(
            m.news_for("0.2.0-rc.1", ""),
            "the release of a version tried before it"
        );
        assert!(!m.news_for("0.2.0", ""), "the same version");
        assert!(!m.news_for("0.2.1", ""), "an older one");
        assert!(!m.news_for("0.3.0-rc.1", ""));
        // Closed for this version, and for any it is not newer than.
        assert!(!m.news_for("0.1.0", "0.2.0"));
        assert!(!m.news_for("0.1.0", "0.3.0"));
        assert!(m.news_for("0.1.0", "0.1.5"), "a newer one speaks again");
        assert!(
            m.news_for("0.1.0", "what was there"),
            "nothing that reads was closed"
        );
        // A copy that cannot tell its own version is told nothing.
        assert!(!m.news_for("", ""));
        assert!(!m.news_for("unknown", ""));
    }

    /// Each copy is offered the file of the release that is its own, and told what it can do
    /// with it.
    #[test]
    fn a_copy_is_offered_its_own_file() {
        let m = read(&release("0.2.0")).unwrap();
        let offer = |p: &Program| {
            let (way, file) = m.offer(*p);
            (way, file.map(File::name))
        };
        let linux = program(Build::Desktop, Os::Linux, Arch::X86_64);
        let name = "ft-station-desktop-linux-x86_64.tar.gz";
        assert_eq!(offer(&linux), (Way::System, Some(name)));
        let pi = program(Build::Web, Os::Linux, Arch::Aarch64);
        let name = "ft-station-web-linux-aarch64.tar.gz";
        assert_eq!(offer(&pi), (Way::System, Some(name)));
        let mac = program(Build::Desktop, Os::Macos, Arch::Aarch64);
        let name = "ft-station-desktop-macos-aarch64.zip";
        assert_eq!(offer(&mac), (Way::System, Some(name)));
        // Windows, unpacked: the archive of its own build.
        let unpacked = program(Build::Web, Os::Windows, Arch::X86_64);
        let name = "ft-station-web-windows-x86_64.zip";
        assert_eq!(offer(&unpacked), (Way::Unpacked, Some(name)));
        // Windows, put there by the installer: the installer of its processor, whichever of
        // the two programs asks.
        for build in [Build::Desktop, Build::Web] {
            let installed = Program {
                installed: true,
                ..program(build, Os::Windows, Arch::Aarch64)
            };
            let name = "ft-station-windows-aarch64-setup.exe";
            assert_eq!(offer(&installed), (Way::Install, Some(name)));
            let with_arguments = Program {
                arguments: true,
                ..installed
            };
            assert_eq!(offer(&with_arguments), (Way::Arguments, Some(name)));
        }
        // Arguments change nothing for a copy that is not updated by a press anyway.
        let argued = Program {
            arguments: true,
            ..linux
        };
        assert_eq!(offer(&argued).0, Way::System);
        // No installer is made for another system, whatever a copy says of itself.
        let odd = Program {
            installed: true,
            ..linux
        };
        let name = "ft-station-desktop-linux-x86_64.tar.gz";
        assert_eq!(offer(&odd), (Way::System, Some(name)));

        // A release that lacks the copy's file offers none: not the other processor's, not the
        // other build's, not the archive in place of the installer.
        let few = with(
            "0.2.0",
            &[installer("x86_64"), archive("web", "windows", "aarch64")],
        )
        .unwrap();
        let installed = Program {
            installed: true,
            ..program(Build::Web, Os::Windows, Arch::Aarch64)
        };
        assert_eq!(few.offer(installed), (Way::NoFile, None));
        let desktop = program(Build::Desktop, Os::Windows, Arch::Aarch64);
        assert_eq!(few.offer(desktop), (Way::NoFile, None));
        let intel = program(Build::Web, Os::Windows, Arch::X86_64);
        assert_eq!(few.offer(intel), (Way::NoFile, None));
        let other = program(Build::Web, Os::Macos, Arch::Aarch64);
        assert_eq!(few.offer(other), (Way::NoFile, None));
        // The first of two entries of one kind is the one.
        let mut second = installer("x86_64");
        second["file"] = json!("another-setup.exe");
        let two = with("0.2.0", &[installer("x86_64"), second]).unwrap();
        let installed = Program {
            installed: true,
            ..program(Build::Web, Os::Windows, Arch::X86_64)
        };
        let (_, file) = two.offer(installed);
        assert_eq!(
            file.map(File::name),
            Some("ft-station-windows-x86_64-setup.exe")
        );
        // The words an interface is told a way by.
        for (word, way) in [
            ("install", Way::Install),
            ("system", Way::System),
            ("unpacked", Way::Unpacked),
            ("arguments", Way::Arguments),
            ("no_file", Way::NoFile),
        ] {
            assert_eq!(serde_json::to_value(way).unwrap(), word);
        }
    }

    /// The manifest CI composes for a release of made-up files: `.github/scripts/manifest.py`
    /// holds this file to be what it writes, byte for byte.
    const COMPOSED: &str = include_str!("../testdata/release-manifest.json");

    /// What CI writes is what is read here: every file it names is told of whole, and every
    /// copy of the program finds its own among them, by the name the release gives it.
    #[test]
    fn the_manifest_ci_composes_tells_every_copy_of_its_file() {
        let m: Manifest = serde_json::from_str(COMPOSED).unwrap();
        assert_eq!(m.version(), "1.2.3");
        assert_eq!(m.notes().en, "What is new.\nIn two lines.");
        assert_eq!(m.notes().uk, "Що нового.");
        let written: Value = serde_json::from_str(COMPOSED).unwrap();
        assert_eq!(written["files"].as_array().unwrap().len(), 14);
        assert_eq!(m.files().len(), 14, "an entry was left out");
        let mut offered = Vec::new();
        for (build, b) in [(Build::Web, "web"), (Build::Desktop, "desktop")] {
            for (os, o) in [
                (Os::Linux, "linux"),
                (Os::Windows, "windows"),
                (Os::Macos, "macos"),
            ] {
                for (arch, a) in [(Arch::X86_64, "x86_64"), (Arch::Aarch64, "aarch64")] {
                    let ext = if os == Os::Linux { "tar.gz" } else { "zip" };
                    let (_, file) = m.offer(program(build, os, arch));
                    let name = file.map(File::name);
                    assert_eq!(name, Some(&*format!("ft-station-{b}-{o}-{a}.{ext}")));
                    offered.extend(name);
                }
            }
        }
        for (arch, a) in [(Arch::X86_64, "x86_64"), (Arch::Aarch64, "aarch64")] {
            let installed = Program {
                installed: true,
                ..program(Build::Desktop, Os::Windows, arch)
            };
            let (way, file) = m.offer(installed);
            let name = file.map(File::name);
            assert_eq!(way, Way::Install);
            assert_eq!(name, Some(&*format!("ft-station-windows-{a}-setup.exe")));
            offered.extend(name);
        }
        // Each of the fourteen is somebody's, and none is offered to two.
        offered.sort_unstable();
        offered.dedup();
        assert_eq!(offered.len(), 14);
    }

    /// Where a file is fetched from is made of the place the program was given, the version and
    /// the file's name: an address the manifest gives is not read.
    #[test]
    fn the_address_of_a_file_is_built_not_read() {
        let mut entry = installer("x86_64");
        entry["url"] = json!("https://example.com/setup.exe");
        entry["address"] = json!("https://example.com/setup.exe");
        let manifest = json!({"version": "0.2.0", "files": [entry],
                              "releases": "https://example.com", "url": "https://example.com"});
        let m = read(&manifest).unwrap();
        let file = &m.files()[0];
        assert_eq!(
            m.address(RELEASES, file),
            "https://github.com/CyberDevSpace/ft-station/releases/download/v0.2.0/ft-station-windows-x86_64-setup.exe"
        );
        assert_eq!(
            m.address("http://127.0.0.1:7", file),
            "http://127.0.0.1:7/download/v0.2.0/ft-station-windows-x86_64-setup.exe"
        );
        assert_eq!(
            m.page(RELEASES),
            "https://github.com/CyberDevSpace/ft-station/releases/tag/v0.2.0"
        );
        assert_eq!(
            manifest_address(RELEASES),
            "https://github.com/CyberDevSpace/ft-station/releases/latest/download/manifest.json"
        );
    }

    /// What a release read may hold, said another way than the code says it.
    fn holds(m: &Manifest) -> Result<(), TestCaseError> {
        let version = m.version();
        let numbers: Vec<&str> = version.split('.').collect();
        prop_assert_eq!(numbers.len(), 3, "{}", version);
        for n in numbers {
            prop_assert_eq!(n.parse::<u32>().map(|n| n.to_string()), Ok(n.to_string()));
        }
        for file in m.files() {
            let name = file.name();
            let plain = "0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ._-";
            prop_assert!(!name.is_empty() && name.len() <= 100, "{}", name);
            prop_assert!(name.chars().all(|c| plain.contains(c)), "{}", name);
            prop_assert!(!name.starts_with(['.', '-', '_']), "{}", name);
            prop_assert!((1..=256 << 20).contains(&file.size()), "{}", file.size());
            let sum = file.sha256();
            prop_assert_eq!(sum.len(), 64);
            prop_assert!(
                sum.chars().all(|c| "0123456789abcdef".contains(c)),
                "{}",
                sum
            );
            let address = m.address("https://example.org/releases", file);
            let expected = format!("https://example.org/releases/download/v{version}/{name}");
            prop_assert_eq!(address, expected);
        }
        Ok(())
    }

    /// Something that may stand where a text of the manifest is expected.
    fn text(good: &'static str) -> impl Strategy<Value = Value> {
        prop_oneof![
            4 => Just(json!(good)),
            2 => "[ -~]{0,12}".prop_map(Value::from),
            2 => "\\PC{0,8}".prop_map(Value::from),
            1 => "[0-9a-fA-F]{60,68}".prop_map(Value::from),
            1 => "[0-9]{1,3}(\\.[0-9]{1,3}){0,3}".prop_map(Value::from),
            1 => "[a-z.]{0,3}[/\\\\%?#:@ ]{1,2}[a-z.]{0,5}".prop_map(Value::from),
            1 => any::<i64>().prop_map(Value::from),
            1 => Just(Value::Null),
        ]
    }

    fn entry() -> impl Strategy<Value = Value> {
        let size = prop_oneof![
            4 => (1u64..40_000_000).prop_map(Value::from),
            1 => any::<u64>().prop_map(Value::from),
            1 => any::<f64>().prop_map(Value::from),
            1 => text("5"),
        ];
        let kind = prop_oneof![text("archive"), text("installer")];
        let os = prop_oneof![text("windows"), text("linux"), text("macos")];
        let arch = prop_oneof![text("x86_64"), text("aarch64")];
        let build = prop_oneof![text("desktop"), text("web")];
        let fields = (text("setup.exe"), kind, build, os, arch, size, text(SUM));
        (fields, any::<u8>()).prop_map(|((file, kind, build, os, arch, size, sha256), kept)| {
            let fields = [
                ("file", file),
                ("kind", kind),
                ("build", build),
                ("os", os),
                ("arch", arch),
                ("size", size),
                ("sha256", sha256),
            ];
            // Most entries have every field, some lack one or more.
            let kept = if kept % 4 == 0 { kept } else { 0x7f };
            let fields = fields.into_iter().enumerate();
            let fields = fields.filter(|(i, _)| (kept >> i) & 1 == 1);
            Value::Object(fields.map(|(_, (k, v))| (k.to_string(), v)).collect())
        })
    }

    proptest! {
        /// Whatever bytes come as a manifest are read or refused, never a panic, and what is
        /// read holds.
        #[test]
        fn any_bytes_are_read_or_refused(bytes in proptest::collection::vec(any::<u8>(), 0..512)) {
            if let Ok(m) = serde_json::from_slice::<Manifest>(&bytes) {
                holds(&m)?;
            }
        }

        /// The same for bytes that are nearly a manifest: one, cut short or with a byte changed.
        #[test]
        fn a_damaged_manifest_is_read_or_refused(
            cut in 0usize..4000,
            at in 0usize..4000,
            byte in any::<u8>(),
        ) {
            let mut bytes = serde_json::to_vec(&release("0.2.0")).unwrap();
            let at = at % bytes.len();
            bytes[at] = byte;
            bytes.truncate(bytes.len().saturating_sub(cut % 64));
            if let Ok(m) = serde_json::from_slice::<Manifest>(&bytes) {
                holds(&m)?;
            }
        }

        /// A manifest with anything where its texts and numbers are tells of a release only by
        /// a version of three numbers, and of a file only by a plain name, a size and a sum.
        #[test]
        fn nothing_that_is_not_plain_gets_through(
            version in text("0.2.0"),
            notes in prop_oneof![
                Just(json!({"en": "new", "uk": "нове"})),
                Just(json!({})),
                text("notes"),
            ],
            files in proptest::collection::vec(entry(), 0..6),
        ) {
            let manifest = json!({"version": version, "notes": notes, "files": files});
            let bytes = serde_json::to_vec(&manifest).unwrap();
            if let Ok(m) = serde_json::from_slice::<Manifest>(&bytes) {
                holds(&m)?;
                prop_assert_eq!(Some(m.version()), version.as_str().map(str::to_string));
            }
        }
    }
}
