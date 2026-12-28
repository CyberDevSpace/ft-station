// SPDX-License-Identifier: GPL-3.0-only
//! The program's own log, for the operator to send when something does not work: what the program
//! runs on, how the transceiver and the sound are set, and every warning, error, connection and
//! transmission, a line each. A file a day in the folder `logs` beside the settings, kept for
//! [`DAYS`] days.
//!
//! It is made to be sent to somebody: no password and no login is ever in it. The QSOs, the
//! messages heard and the settings themselves are not there either.

// The narrowing casts, allowed in the DSP, are watched where numbers come from outside.
#![warn(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_possible_wrap
)]

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use crate::api::*;
use crate::settings::Settings;
use crate::time::now_ms;

pub(crate) const DIR: &str = "logs";
/// How long a day's file is kept.
pub(crate) const DAYS: i64 = 30;
/// The most a day's file takes: an error that comes again and again does not fill the disk.
const MAX_BYTES: u64 = 4 << 20;
/// The most of one line.
const MAX_CHARS: usize = 2000;
const DAY_S: i64 = 86_400;
/// What stands until it is said anew: each day's file begins with it, so that one file is enough
/// to send.
const STANDS: [&str; 10] = [
    "start",
    "hamlib",
    "set rig",
    "set audio",
    "set call",
    "mode",
    "rig",
    "listening",
    "site",
    "clock",
];

pub(crate) struct ProgramLog {
    dir: PathBuf,
    /// The day of the last line, in days since 1970 UTC.
    day: i64,
    /// What was written last of each thing: only what is new is written.
    last: BTreeMap<&'static str, String>,
}

impl ProgramLog {
    pub(crate) fn new(config_dir: &Path) -> ProgramLog {
        ProgramLog {
            dir: config_dir.join(DIR),
            day: i64::MIN,
            last: BTreeMap::new(),
        }
    }

    /// What an event says of how the program does, written if it is new.
    pub(crate) fn event(&mut self, e: &EngineEvent) {
        self.event_at(now(), e);
    }

    fn event_at(&mut self, ms: i64, e: &EngineEvent) {
        if let EngineEvent::Started { config_dir, .. } = e {
            let program = std::env::current_exe().unwrap_or_default();
            let started = format!(
                "ft-station {}, {} {}, {}, settings in {}",
                crate::VERSION,
                std::env::consts::OS,
                std::env::consts::ARCH,
                program.display(),
                config_dir.display()
            );
            self.note_at(ms, "start", started);
        }
        for (what, said) in lines(e) {
            self.note_at(ms, what, said);
        }
    }

    /// `said` of `what`, unless it is what was said of it last.
    pub(crate) fn note(&mut self, what: &'static str, said: String) {
        self.note_at(now(), what, said);
    }

    fn note_at(&mut self, ms: i64, what: &'static str, said: String) {
        if self.last.get(what) == Some(&said) {
            return;
        }
        let day = ms.div_euclid(DAY_S * 1000);
        if day != self.day {
            self.day = day;
            remove_old(&self.dir, day);
            for (stood, text) in self.last.iter().filter(|(w, _)| STANDS.contains(w)) {
                let _ = append(&self.dir, ms, stood, text);
            }
        }
        // There is nowhere to say that the log of what goes wrong could not be written.
        let _ = append(&self.dir, ms, what, &said);
        self.last.insert(what, said);
    }
}

fn now() -> i64 {
    #[expect(
        clippy::cast_possible_truncation,
        reason = "the computer's clock, milliseconds: an i64 holds them for as long as it runs"
    )]
    let ms = now_ms() as i64;
    ms
}

/// What an event has for the log, by what it is about: nothing for most.
fn lines(e: &EngineEvent) -> Vec<(&'static str, String)> {
    let one = |what, said| vec![(what, said)];
    match e {
        EngineEvent::Started { settings, .. } | EngineEvent::Settings(settings) => set(settings),
        EngineEvent::Devices(d) => {
            let names = |list: &[Device]| {
                let names = list.iter().map(|d| d.name.as_str());
                names.collect::<Vec<_>>().join("; ")
            };
            let (inputs, outputs) = (names(&d.inputs), names(&d.outputs));
            one("devices", format!("in: {inputs} | out: {outputs}"))
        }
        EngineEvent::Rigs(r) => {
            let ports = r.serial_ports.join(" ");
            one(
                "ports",
                format!("{ports}; Hamlib models: {}", r.models.len()),
            )
        }
        EngineEvent::Listening(l) => one("listening", format!("{l:?}")),
        // Not the dial, which is turned, nor PTT, which goes with every transmission.
        EngineEvent::Rig(r) => {
            let connected = if r.connected {
                "connected"
            } else {
                "not connected"
            };
            let error = r.error.as_deref().unwrap_or("no error");
            one("rig", format!("{connected}; split {}; {error}", r.split))
        }
        EngineEvent::Transmit(x) => {
            let how = if x.simulated { " (played back)" } else { "" };
            let does = if x.on { "starts" } else { "ends" };
            one(
                "tx",
                format!("{does}{how}: {} {} at {} Hz", x.time, x.text, x.freq),
            )
        }
        EngineEvent::Tuning(t) => one("tune", if t.is_some() { "on" } else { "off" }.into()),
        EngineEvent::Site(s) => {
            let port = s.port.map_or("none".into(), |p| p.to_string());
            let error = s.error.as_deref().unwrap_or("no error");
            one("site", format!("port {port}; pages {}; {error}", s.clients))
        }
        // The offset to a tenth of a second: it is never twice the same.
        EngineEvent::Clock(c) => {
            let error = c.error.as_deref().unwrap_or("no error");
            let offset = c.offset_ms / 1000.0;
            one(
                "clock",
                format!("sync {}; offset {offset:.1} s; {error}", c.sync),
            )
        }
        EngineEvent::Update(u) => match (&u.failed, &u.available) {
            (Some(why), _) => one("update", format!("failed: {why:?}")),
            (None, Some(offer)) => one("update", format!("{} is out", offer.version)),
            (None, None) => Vec::new(),
        },
        EngineEvent::Notice(n) => one("notice", format!("{:?}: {}", n.level, n.text)),
        EngineEvent::Stopped => one("stop", "the engine has ended".into()),
        _ => Vec::new(),
    }
}

/// The settings that decide whether the transceiver answers and the sound is heard. Not all of
/// them: the logins are the operator's.
fn set(s: &Settings) -> Vec<(&'static str, String)> {
    let r = &s.rig;
    let rig = format!(
        "{:?} {} {}; serial {:?} {:?}; network {:?}; usb {:?}; rigctld {}:{}; PTT {:?} {:?}; \
         audio {:?}; mode {:?}; split {:?}; poll {} ms; library {:?}",
        r.kind,
        r.model,
        r.model_name,
        r.serial_port,
        r.serial,
        r.network_port,
        r.usb_port,
        r.host,
        r.port,
        r.ptt,
        r.ptt_port,
        r.audio_source,
        r.mode,
        r.split,
        r.poll_ms,
        r.hamlib
    );
    let a = &s.audio;
    let audio = format!("in {:?}; out {:?}; {:?}", a.input, a.output, a.channel);
    vec![
        ("set rig", rig),
        ("set audio", audio),
        ("set call", format!("{:?} {:?}", s.my_call, s.my_grid)),
        ("mode", s.mode.name().to_string()),
    ]
}

/// The file of the day a moment is in.
fn file(ms: i64) -> String {
    let t = UtcTime::from_unix(ms.div_euclid(1000));
    format!("ft-station-{:04}-{:02}-{:02}.log", t.year, t.month, t.day)
}

/// One line at the end of the day's file, whatever is in `said`.
fn append(dir: &Path, ms: i64, what: &str, said: &str) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    let mut file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join(file(ms)))?;
    if file.metadata()?.len() > MAX_BYTES {
        return Ok(());
    }
    let t = UtcTime::from_unix(ms.div_euclid(1000));
    let said: String = said
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .take(MAX_CHARS)
        .collect();
    let time = format!("{:02}:{:02}:{:02}", t.hour, t.minute, t.second);
    let line = format!("{time}.{:03}Z {what}: {said}\n", ms.rem_euclid(1000));
    file.write_all(line.as_bytes())
}

/// The files of the days before the last [`DAYS`], by the day in their names, go; no other file.
fn remove_old(dir: &Path, today: i64) {
    let Some(oldest) = today
        .checked_sub(DAYS - 1)
        .and_then(|d| d.checked_mul(DAY_S * 1000))
    else {
        return;
    };
    let oldest = file(oldest);
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        let day = name
            .strip_prefix("ft-station-")
            .and_then(|n| n.strip_suffix(".log"))
            .is_some_and(|d| d.len() == 10 && d.chars().all(|c| c.is_ascii_digit() || c == '-'));
        // The names stand in the order of their days.
        if day && name < oldest.as_str() {
            let _ = fs::remove_file(entry.path());
        }
    }
}

/// A panic, of any thread, goes to the log too, besides where it went before.
pub(crate) fn keep_panics(config_dir: &Path) {
    let dir = config_dir.join(DIR);
    let before = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |panic| {
        let thread = std::thread::current();
        let name = thread.name().unwrap_or("a thread");
        let _ = append(&dir, now(), "panic", &format!("{name}: {panic}"));
        before(panic);
    }));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::temp_dir;

    /// 2026-12-28 12:00:00 UTC.
    const NOON: i64 = 1_798_459_200_000;

    fn read(dir: &Path, name: &str) -> String {
        fs::read_to_string(dir.join(DIR).join(name)).unwrap()
    }

    #[test]
    fn what_is_new_is_a_line_and_what_is_not_is_none() {
        let dir = temp_dir("program-log");
        let mut log = ProgramLog::new(&dir);
        let rig = |error: Option<&str>, dial_hz| {
            EngineEvent::Rig(RigStatus {
                dial_hz,
                error: error.map(String::from),
                ..RigStatus::default()
            })
        };
        log.event_at(NOON, &rig(Some("Communication\ntimed out"), 0));
        log.event_at(
            NOON + 1000,
            &rig(Some("Communication\ntimed out"), 7_074_000),
        );
        log.event_at(NOON + 2050, &rig(None, 7_074_000));
        log.event_at(NOON + 3000, &EngineEvent::Decoding(true));
        assert_eq!(
            read(&dir, "ft-station-2026-12-28.log"),
            "12:00:00.000Z rig: not connected; split false; Communication timed out\n\
             12:00:02.050Z rig: not connected; split false; no error\n"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    /// The log goes to other people: what the operator logs in with is not in it.
    #[test]
    fn no_login_is_in_it() {
        let dir = temp_dir("program-log-logins");
        let mut settings = Settings {
            qrz_user: "secret-qrz".into(),
            ..Settings::default()
        };
        settings.lotw.login = "secret-lotw".into();
        settings.rig.model_name = "Icom IC-7300".into();
        let mut log = ProgramLog::new(&dir);
        let started = EngineEvent::Started {
            version: String::new(),
            settings,
            config_dir: dir.clone(),
        };
        log.event_at(NOON, &started);
        let said = read(&dir, "ft-station-2026-12-28.log");
        assert!(said.contains("Icom IC-7300") && said.contains(crate::VERSION));
        assert!(!said.contains("secret"), "{said}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_month_of_it_is_kept() {
        let dir = temp_dir("program-log-month");
        let logs = dir.join(DIR);
        fs::create_dir_all(&logs).unwrap();
        let (kept, gone) = ("ft-station-2026-11-29.log", "ft-station-2026-11-28.log");
        for name in [kept, gone, "ft-station-2020-notes.log", "a.log"] {
            fs::write(logs.join(name), "x").unwrap();
        }
        ProgramLog::new(&dir).note_at(NOON, "notice", "x".into());
        assert!(logs.join(kept).exists() && !logs.join(gone).exists());
        assert!(logs.join("ft-station-2020-notes.log").exists() && logs.join("a.log").exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn each_day_begins_with_what_still_stands() {
        let dir = temp_dir("program-log-days");
        let mut log = ProgramLog::new(&dir);
        log.note_at(NOON, "hamlib", "Hamlib 4.7.2".into());
        log.note_at(NOON, "notice", "passed".into());
        log.note_at(NOON + DAY_S * 1000, "rig", "connected".into());
        assert_eq!(
            read(&dir, "ft-station-2026-12-29.log"),
            "12:00:00.000Z hamlib: Hamlib 4.7.2\n12:00:00.000Z rig: connected\n"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_day_does_not_fill_the_disk() {
        let dir = temp_dir("program-log-full");
        let logs = dir.join(DIR);
        fs::create_dir_all(&logs).unwrap();
        let full = logs.join("ft-station-2026-12-28.log");
        fs::write(&full, vec![b'x'; 5 << 20]).unwrap();
        let mut log = ProgramLog::new(&dir);
        log.note_at(NOON, "notice", "more".into());
        assert_eq!(fs::metadata(&full).unwrap().len(), 5 << 20);
        log.note_at(NOON + DAY_S * 1000, "notice", "y".repeat(9000));
        assert!(read(&dir, "ft-station-2026-12-29.log").len() < 2100);
        let _ = fs::remove_dir_all(&dir);
    }
}
