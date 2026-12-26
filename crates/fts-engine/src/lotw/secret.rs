// SPDX-License-Identifier: GPL-3.0-only
//! Algorithm from UaHam Bridge `src/lotw/secret.rs` (MIT).
//!
//! Where the LoTW password is kept: in the operating system's password store, and where the
//! system has none, in memory until the program closes. Never in the settings file.
//!
//! The store is spoken to in ways the compiler checks whole: on Windows through the password
//! vault of WinRT, on macOS through the `security` tool, elsewhere through `secret-tool`
//! (libsecret: GNOME Keyring, KWallet). The name of the entry is the caller's, so that a self-test
//! writes under a name of its own and never touches a real password.

// The narrowing casts, allowed in the DSP, are watched where numbers come from outside.
#![warn(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_possible_wrap
)]

use std::fmt;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Mutex, MutexGuard, PoisonError, mpsc};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

/// A password on its way to the engine, or from the store to LoTW. It is not printed: `Debug`
/// shows stars, and nothing else of the program shows it at all.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Password(String);

impl Password {
    pub fn new(text: impl Into<String>) -> Password {
        Password(text.into())
    }

    /// The password itself, for the one who sends it to LoTW or to the store.
    pub fn expose(&self) -> &str {
        &self.0
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl fmt::Debug for Password {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Password(***)")
    }
}

/// Where a password is kept.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kept {
    /// In the system's password store: it is there after a restart.
    System,
    /// In the program's memory, until it closes: the system has no store, or did not take it.
    Memory,
}

/// The system's password store, by the way it is spoken to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Keeper {
    /// `secret-tool` of libsecret, by the program to start.
    SecretTool(PathBuf),
    /// `security` of macOS, by the program to start.
    Security(PathBuf),
    /// The password vault of Windows.
    Vault,
}

impl Keeper {
    /// The store of the system the program was built for.
    pub(crate) fn of_system() -> Keeper {
        if cfg!(windows) {
            Keeper::Vault
        } else if cfg!(target_os = "macos") {
            Keeper::Security("/usr/bin/security".into())
        } else {
            Keeper::SecretTool("secret-tool".into())
        }
    }

    fn store(&self, entry: &str, login: &str, password: &str) -> bool {
        match self {
            Keeper::SecretTool(program) => {
                let label = format!("--label={entry}");
                let arguments = ["store", &label, "service", entry, "account", login];
                tool(program, &arguments, password.as_bytes(), &|| false).is_some()
            }
            // The password goes in on stdin, not on a command line other programs can read.
            Keeper::Security(program) => {
                // A line break ends the command `security` reads, and what follows it would be
                // read as a command of its own.
                let breaks = |text: &&str| text.chars().any(char::is_control);
                if [login, entry, password].iter().any(breaks) {
                    return false;
                }
                let command = format!(
                    "add-generic-password -U -a {} -s {} -w {}\n",
                    quoted(login),
                    quoted(entry),
                    quoted(password)
                );
                tool(program, &["-i"], command.as_bytes(), &|| false).is_some()
            }
            Keeper::Vault => vault::store(entry, login, password),
        }
    }

    /// The password kept under the entry for the login. The store may be asking the operator
    /// to unlock it: `halted` ends the wait for that, and nothing is found then.
    fn load(&self, entry: &str, login: &str, halted: &dyn Fn() -> bool) -> Option<String> {
        let found = match self {
            Keeper::SecretTool(program) => {
                let arguments = ["lookup", "service", entry, "account", login];
                text(tool(program, &arguments, b"", halted)?)
            }
            Keeper::Security(program) => {
                let arguments = ["find-generic-password", "-a", login, "-s", entry, "-w"];
                let mut found = text(tool(program, &arguments, b"", halted)?)?;
                // `security` ends what it prints with a line break.
                if found.ends_with('\n') {
                    found.pop();
                }
                Some(found)
            }
            Keeper::Vault => vault::load(entry, login),
        };
        found.filter(|password| !password.is_empty())
    }

    fn forget(&self, entry: &str, login: &str) {
        match self {
            Keeper::SecretTool(program) => {
                let arguments = ["clear", "service", entry, "account", login];
                let _ = tool(program, &arguments, b"", &|| false);
            }
            Keeper::Security(program) => {
                let arguments = ["delete-generic-password", "-a", login, "-s", entry];
                let _ = tool(program, &arguments, b"", &|| false);
            }
            Keeper::Vault => vault::forget(entry, login),
        }
    }
}

/// The LoTW password, wherever it is kept.
#[derive(Debug)]
pub(crate) struct Secrets {
    /// The system's store and the name of the entry in it; none keeps a password in memory only.
    system: Option<(Keeper, String)>,
    /// The login and its password, when the system did not take them.
    memory: Mutex<Option<(String, Password)>>,
}

impl Secrets {
    /// Passwords in memory only: nothing of the system is touched.
    pub(crate) fn in_memory() -> Secrets {
        Secrets {
            system: None,
            memory: Mutex::new(None),
        }
    }

    /// Passwords in this store of the system under this entry, and in memory when it does not
    /// take them.
    pub(crate) fn in_system(keeper: Keeper, entry: &str) -> Secrets {
        Secrets {
            system: Some((keeper, entry.to_string())),
            memory: Mutex::new(None),
        }
    }

    /// The name a login's password is kept under in the system's store. A login typed again
    /// in letters of another case is the same login here, as it is in memory: its password is
    /// found, and forgotten, under either.
    fn account(login: &str) -> String {
        login.to_ascii_lowercase()
    }

    fn memory(&self) -> MutexGuard<'_, Option<(String, Password)>> {
        // What a thread that panicked left there is still a login and its password.
        self.memory.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Keep the password of this login, and say where. The system's store is believed only when
    /// it gives the password back.
    pub(crate) fn store(&self, login: &str, password: &Password) -> Kept {
        let account = Secrets::account(login);
        if let Some((keeper, entry)) = &self.system {
            if keeper.store(entry, &account, password.expose())
                && keeper.load(entry, &account, &|| false).as_deref() == Some(password.expose())
            {
                *self.memory() = None;
                return Kept::System;
            }
            // What the store holds for the login now is not its password: an older one, or
            // what the store made of this one. After a restart it would be taken for it.
            keeper.forget(entry, &account);
        }
        *self.memory() = Some((login.to_string(), password.clone()));
        Kept::Memory
    }

    /// The password of this login and where it was kept.
    pub(crate) fn load(&self, login: &str) -> Option<(Password, Kept)> {
        self.load_unless(login, &|| false)
    }

    /// The same for one who may be told to stop meanwhile: the system's store can take its
    /// time, when it asks the operator to unlock it. `halted` ends the wait, and nothing is
    /// found then.
    pub(crate) fn load_unless(
        &self,
        login: &str,
        halted: &dyn Fn() -> bool,
    ) -> Option<(Password, Kept)> {
        if let Some((kept, password)) = &*self.memory()
            && kept.eq_ignore_ascii_case(login)
        {
            return Some((password.clone(), Kept::Memory));
        }
        let (keeper, entry) = self.system.as_ref()?;
        let password = keeper.load(entry, &Secrets::account(login), halted)?;
        Some((Password::new(password), Kept::System))
    }

    /// Keep the password of this login no longer, anywhere.
    pub(crate) fn forget(&self, login: &str) {
        let mut memory = self.memory();
        if memory
            .as_ref()
            .is_some_and(|(kept, _)| kept.eq_ignore_ascii_case(login))
        {
            *memory = None;
        }
        drop(memory);
        if let Some((keeper, entry)) = &self.system {
            keeper.forget(entry, &Secrets::account(login));
        }
    }
}

/// A text as `security -i` reads one argument of a command: in double quotes, with the quote and
/// the backslash escaped.
fn quoted(text: &str) -> String {
    let mut quoted = String::with_capacity(text.len() + 2);
    quoted.push('"');
    for c in text.chars() {
        if matches!(c, '"' | '\\') {
            quoted.push('\\');
        }
        quoted.push(c);
    }
    quoted.push('"');
    quoted
}

fn text(bytes: Vec<u8>) -> Option<String> {
    String::from_utf8(bytes).ok()
}

/// How long a tool of the system may take: it may be asking the operator to unlock the store.
const TOOL_LIMIT: Duration = Duration::from_secs(60);

/// The most a tool's answer is read to: a password and a line break.
const TOOL_ANSWER: u64 = 64 << 10;

/// How long a tool's answer is waited for once the tool has ended: its pipe closes with it,
/// unless a program it started holds the other end.
const ANSWER_LIMIT: Duration = Duration::from_secs(5);

/// Start a tool of the system's store, hand it `input` and take what it prints. `None` when it
/// is not there, fails, takes too long or `halted` says to wait no longer: there is then no
/// store to speak of.
fn tool(
    program: &Path,
    arguments: &[&str],
    input: &[u8],
    halted: &dyn Fn() -> bool,
) -> Option<Vec<u8>> {
    let mut child = Command::new(program)
        .args(arguments)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    // A tool that does not read what it is handed has ended or will fail: its answer says which.
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(input);
    }
    let mut stdout = child.stdout.take()?;
    let (tx, answered) = mpsc::channel();
    // Without the thread nothing is sent, and the wait below finds the channel closed.
    let _ = std::thread::Builder::new()
        .name("lotw-secret".into())
        .spawn(move || {
            let mut answer = Vec::new();
            let _ = (&mut stdout).take(TOOL_ANSWER).read_to_end(&mut answer);
            let _ = tx.send(answer);
        });
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if started.elapsed() < TOOL_LIMIT && !halted() => {
                std::thread::sleep(Duration::from_millis(20));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
        }
    };
    // A tool that was ended has no answer worth the wait.
    let status = status?;
    let answer = answered.recv_timeout(ANSWER_LIMIT).ok()?;
    status.success().then_some(answer)
}

/// The password vault of Windows (`Windows.Security.Credentials.PasswordVault`): the entry is
/// the credential's resource, the login its user name.
#[cfg(windows)]
mod vault {
    use windows::Security::Credentials::{PasswordCredential, PasswordVault};
    use windows::core::{HSTRING, Result};

    pub(super) fn store(entry: &str, login: &str, password: &str) -> bool {
        let stored = || -> Result<()> {
            let credential = PasswordCredential::CreatePasswordCredential(
                &HSTRING::from(entry),
                &HSTRING::from(login),
                &HSTRING::from(password),
            )?;
            PasswordVault::new()?.Add(&credential)
        };
        stored().is_ok()
    }

    pub(super) fn load(entry: &str, login: &str) -> Option<String> {
        let found = || -> Result<String> {
            let credential =
                PasswordVault::new()?.Retrieve(&HSTRING::from(entry), &HSTRING::from(login))?;
            credential.RetrievePassword()?;
            Ok(credential.Password()?.to_string())
        };
        found().ok()
    }

    pub(super) fn forget(entry: &str, login: &str) {
        let forgotten = || -> Result<()> {
            let vault = PasswordVault::new()?;
            let credential = vault.Retrieve(&HSTRING::from(entry), &HSTRING::from(login))?;
            vault.Remove(&credential)
        };
        // None to forget is as good as forgotten.
        let _ = forgotten();
    }
}

/// No vault but on Windows.
#[cfg(not(windows))]
mod vault {
    pub(super) fn store(_entry: &str, _login: &str, _password: &str) -> bool {
        false
    }

    pub(super) fn load(_entry: &str, _login: &str) -> Option<String> {
        None
    }

    pub(super) fn forget(_entry: &str, _login: &str) {}
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn a_password_is_not_printed() {
        let password = Password::new("hunter2-ПАРОЛЬ");
        assert_eq!(format!("{password:?}"), "Password(***)");
        assert_eq!(
            format!("{:?}", Some(password.clone())),
            "Some(Password(***))"
        );
        assert_eq!(password.expose(), "hunter2-ПАРОЛЬ");
        assert!(!password.is_empty() && Password::default().is_empty());
        // It travels as the text it is: a page sends it so.
        assert_eq!(
            serde_json::to_string(&password).unwrap(),
            "\"hunter2-ПАРОЛЬ\""
        );
        let back: Password = serde_json::from_str("\"hunter2-ПАРОЛЬ\"").unwrap();
        assert_eq!(back, password);
        let secrets = Secrets::in_memory();
        secrets.store("ur3pki", &password);
        assert!(!format!("{secrets:?}").contains("hunter2"));
    }

    #[test]
    fn without_a_store_of_the_system_a_password_lives_in_memory() {
        let secrets = Secrets::in_memory();
        assert_eq!(secrets.load("ur3pki"), None);
        assert_eq!(secrets.store("ur3pki", &Password::new("one")), Kept::Memory);
        assert_eq!(
            secrets.load("UR3PKI"),
            Some((Password::new("one"), Kept::Memory)),
            "a login is the same in any case"
        );
        assert_eq!(secrets.load("ur3pkj"), None, "another login has none");
        secrets.forget("ur3pkj");
        assert!(
            secrets.load("ur3pki").is_some(),
            "nor is it forgotten for it"
        );
        assert_eq!(secrets.store("ur3pki", &Password::new("two")), Kept::Memory);
        assert_eq!(
            secrets.load("ur3pki"),
            Some((Password::new("two"), Kept::Memory))
        );
        secrets.forget("Ur3pki");
        assert_eq!(secrets.load("ur3pki"), None);
    }

    #[test]
    fn a_text_is_quoted_for_the_security_tool() {
        assert_eq!(quoted("plain"), "\"plain\"");
        assert_eq!(quoted("two words"), "\"two words\"");
        assert_eq!(quoted(r#"a"b\c"#), r#""a\"b\\c""#);
        assert_eq!(quoted(""), "\"\"");
        assert_eq!(quoted("пароль"), "\"пароль\"");
    }

    #[cfg(unix)]
    pub(crate) mod with_a_tool {
        use std::fs;
        use std::os::unix::fs::PermissionsExt;

        use super::super::*;
        use crate::tests::temp_dir;

        /// A program of the test's own, ready to be started.
        pub(crate) fn script(dir: &Path, name: &str, body: &str) -> PathBuf {
            let path = dir.join(name);
            fs::write(&path, format!("#!/bin/sh\n{body}")).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
            // A file just written may still be "busy" to the system for a moment.
            while Command::new(&path).arg("probe").output().is_err() {
                std::thread::sleep(Duration::from_millis(5));
            }
            path
        }

        /// A stand-in for `secret-tool`: one file for each service and account, beside it.
        const SECRET_TOOL: &str = r#"[ "$1" = probe ] && exit 0
here="$(dirname "$0")"
echo "$*" >> "$here/asked"
case "$1" in
  store) cat > "$here/$4.$6" ;;
  lookup) [ -f "$here/$3.$5" ] && cat "$here/$3.$5" ;;
  clear) rm -f "$here/$3.$5" ;;
  *) exit 2 ;;
esac
"#;

        /// A stand-in for `security`: the commands of `-i` are kept as they came, and a
        /// password is found only when `found` holds one.
        const SECURITY: &str = r#"[ "$1" = probe ] && exit 0
here="$(dirname "$0")"
case "$1" in
  -i) cat >> "$here/commands" ;;
  find-generic-password) echo "$*" >> "$here/asked"; [ -f "$here/found" ] && cat "$here/found" ;;
  delete-generic-password) echo "$*" >> "$here/asked"; rm -f "$here/found" ;;
  *) exit 2 ;;
esac
"#;

        /// A stand-in for a store that waits for the operator to unlock it, which nobody does:
        /// it leaves `started` beside itself, and answers nothing for most of a minute.
        pub(crate) const SLOW: &str = r#"[ "$1" = probe ] && exit 0
echo started > "$(dirname "$0")/started"
exec sleep 50
"#;

        /// A stand-in for a store that takes no password any more: what it holds it still
        /// gives, and forgets when it is told to.
        const FULL: &str = r#"[ "$1" = probe ] && exit 0
here="$(dirname "$0")"
case "$1" in
  store) cat > /dev/null; exit 1 ;;
  lookup) [ -f "$here/$3.$5" ] && cat "$here/$3.$5" ;;
  clear) rm -f "$here/$3.$5" ;;
  *) exit 2 ;;
esac
"#;

        /// A password the system's store does not take is kept in memory, and the one the
        /// store held for the login before goes with that: after a restart it would be taken
        /// for the login's, and LoTW asked with it.
        #[test]
        fn an_older_password_does_not_outlive_one_the_store_did_not_take() {
            let dir = temp_dir("lotw-secret-full");
            let program = script(&dir, "secret-tool", FULL);
            let kept = dir.join("FT Station test.selftest");
            fs::write(&kept, "older").unwrap();
            let secrets =
                Secrets::in_system(Keeper::SecretTool(program.clone()), "FT Station test");
            assert_eq!(
                secrets.load("selftest"),
                Some((Password::new("older"), Kept::System))
            );
            assert_eq!(
                secrets.store("SelfTest", &Password::new("newer")),
                Kept::Memory
            );
            assert!(!kept.exists());
            assert_eq!(
                secrets.load("selftest"),
                Some((Password::new("newer"), Kept::Memory))
            );
            // The program started again: its memory is empty, and the store holds nothing old.
            let again = Secrets::in_system(Keeper::SecretTool(program), "FT Station test");
            assert_eq!(again.load("selftest"), None);
            let _ = fs::remove_dir_all(&dir);
        }

        #[test]
        fn secret_tool_is_handed_the_password_on_stdin_and_asked_for_it_back() {
            let dir = temp_dir("lotw-secret-tool");
            let program = script(&dir, "secret-tool", SECRET_TOOL);
            let secrets = Secrets::in_system(Keeper::SecretTool(program), "FT Station test");
            let password = Password::new("p\"a\\s s-пароль");
            assert_eq!(secrets.load("selftest"), None);
            assert_eq!(secrets.store("selftest", &password), Kept::System);
            assert_eq!(
                fs::read_to_string(dir.join("FT Station test.selftest")).unwrap(),
                password.expose(),
                "as it is, with no line break after it"
            );
            assert_eq!(
                secrets.load("selftest"),
                Some((password.clone(), Kept::System))
            );
            assert_eq!(
                secrets.load("SelfTest"),
                Some((password, Kept::System)),
                "a login is the same in any case"
            );
            assert_eq!(secrets.load("another"), None);
            let asked = fs::read_to_string(dir.join("asked")).unwrap();
            assert!(
                asked.starts_with(
                    "lookup service FT Station test account selftest\n\
                     store --label=FT Station test service FT Station test account selftest\n"
                ),
                "{asked}"
            );
            assert!(!asked.contains("пароль"), "never on a command line");
            secrets.forget("SELFTEST");
            assert_eq!(secrets.load("selftest"), None);
            assert!(!dir.join("FT Station test.selftest").exists());
            let _ = fs::remove_dir_all(&dir);
        }

        #[test]
        fn security_is_handed_the_password_on_stdin_quoted() {
            let dir = temp_dir("lotw-security");
            let program = script(&dir, "security", SECURITY);
            let secrets = Secrets::in_system(Keeper::Security(program), "FT Station test");
            let password = Password::new("p\"a\\s s");
            // The stand-in gives back what a keychain would.
            fs::write(dir.join("found"), "p\"a\\s s\n").unwrap();
            assert_eq!(secrets.store("selftest", &password), Kept::System);
            assert_eq!(
                fs::read_to_string(dir.join("commands")).unwrap(),
                "add-generic-password -U -a \"selftest\" -s \"FT Station test\" -w \"p\\\"a\\\\s s\"\n"
            );
            assert_eq!(secrets.load("selftest"), Some((password, Kept::System)));
            let asked = fs::read_to_string(dir.join("asked")).unwrap();
            assert!(
                asked.contains("find-generic-password -a selftest -s FT Station test -w\n"),
                "{asked}"
            );
            secrets.forget("selftest");
            assert_eq!(secrets.load("selftest"), None);
            let _ = fs::remove_dir_all(&dir);
        }

        /// A line break ends the command `security` reads, and what follows it would be read
        /// as a command of its own: a password or a login with one is not handed to it, and the
        /// password is kept in memory.
        #[test]
        fn security_is_not_handed_a_line_break() {
            let dir = temp_dir("lotw-security-break");
            let program = script(&dir, "security", SECURITY);
            let secrets = Secrets::in_system(Keeper::Security(program), "FT Station test");
            for (login, password) in [
                ("selftest", "one\ndelete-keychain"),
                ("self\rtest", "one"),
                ("selftest", "o\u{0}ne"),
            ] {
                let password = Password::new(password);
                assert_eq!(secrets.store(login, &password), Kept::Memory);
                assert_eq!(secrets.load(login), Some((password, Kept::Memory)));
            }
            assert!(!dir.join("commands").exists());
            let _ = fs::remove_dir_all(&dir);
        }

        /// A store that takes a password and does not give it back has not kept it: the
        /// password stays in memory, and is said to.
        #[test]
        fn a_store_that_does_not_give_the_password_back_is_not_believed() {
            let dir = temp_dir("lotw-secret-deaf");
            let deaf = script(
                &dir,
                "deaf",
                "[ \"$1\" = probe ] && exit 0\ncat > /dev/null\n",
            );
            let secrets = Secrets::in_system(Keeper::SecretTool(deaf), "FT Station test");
            assert_eq!(
                secrets.store("selftest", &Password::new("one")),
                Kept::Memory
            );
            assert_eq!(
                secrets.load("selftest"),
                Some((Password::new("one"), Kept::Memory))
            );
            let _ = fs::remove_dir_all(&dir);
        }

        /// The store may be waiting for the operator to unlock it, for as long as a minute.
        /// One who is told to stop meanwhile does not wait that out: the tool is ended, and
        /// there is no password.
        #[test]
        fn a_wait_for_the_store_ends_when_it_is_told_to() {
            let dir = temp_dir("lotw-secret-slow");
            let slow = script(&dir, "slow", SLOW);
            let secrets = Secrets::in_system(Keeper::SecretTool(slow), "FT Station test");
            let started = Instant::now();
            // Told to stop once the tool is seen to run.
            let halted = || dir.join("started").exists();
            assert_eq!(secrets.load_unless("selftest", &halted), None);
            assert!(dir.join("started").exists(), "the tool was started");
            assert!(started.elapsed() < Duration::from_secs(20));
            let _ = fs::remove_dir_all(&dir);
        }

        #[test]
        fn a_tool_that_is_missing_or_fails_is_no_store() {
            let dir = temp_dir("lotw-secret-none");
            let missing = dir.join("no-such-tool");
            assert_eq!(tool(&missing, &["lookup"], b"", &|| false), None);
            assert_eq!(tool(Path::new("false"), &[], b"in", &|| false), None);
            assert_eq!(
                tool(Path::new("cat"), &[], b"in", &|| false),
                Some(b"in".to_vec())
            );
            for keeper in [
                Keeper::SecretTool(missing.clone()),
                Keeper::Security(missing),
                Keeper::SecretTool("false".into()),
            ] {
                let secrets = Secrets::in_system(keeper, "FT Station test");
                assert_eq!(secrets.load("selftest"), None);
                assert_eq!(
                    secrets.store("selftest", &Password::new("one")),
                    Kept::Memory
                );
                assert_eq!(
                    secrets.load("selftest"),
                    Some((Password::new("one"), Kept::Memory))
                );
                secrets.forget("selftest");
                assert_eq!(secrets.load("selftest"), None);
            }
            let _ = fs::remove_dir_all(&dir);
        }
    }

    /// The store of the system this was built for, under an entry of the test's own and a
    /// made-up login. Not run with the rest: on a developer's computer `secret-tool` may open a
    /// window that asks to unlock the keyring, and no test the gate runs may do that. By name:
    /// `cargo test -p fts-engine --lib the_systems_store_keeps_a_password_and_forgets_it -- --ignored`
    #[test]
    #[ignore = "touches the system's password store, and may ask the operator to unlock it"]
    fn the_systems_store_keeps_a_password_and_forgets_it() {
        const ENTRY: &str = "FT Station self-test: LoTW";
        let secrets = Secrets::in_system(Keeper::of_system(), ENTRY);
        let password = Password::new("p\"a\\s s-пароль");
        secrets.forget("selftest");
        assert_eq!(secrets.store("selftest", &password), Kept::System);
        // Another store over the same entry finds it: it is in the system, not in memory.
        let again = Secrets::in_system(Keeper::of_system(), ENTRY);
        assert_eq!(again.load("selftest"), Some((password, Kept::System)));
        assert_eq!(again.load("selftest-another"), None);
        let replaced = Password::new("another one");
        assert_eq!(again.store("selftest", &replaced), Kept::System);
        assert_eq!(secrets.load("selftest"), Some((replaced, Kept::System)));
        secrets.forget("selftest");
        assert_eq!(again.load("selftest"), None);
    }
}
