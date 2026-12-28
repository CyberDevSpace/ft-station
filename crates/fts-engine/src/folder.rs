// SPDX-License-Identifier: GPL-3.0-only
//! A folder shown in the system's own file manager, on the computer the engine runs on.

use std::io;
use std::path::Path;
use std::process::{Command, Stdio};

/// What opens `dir`. Only a folder that is there: the same programs start what is not one, and
/// the settings the path comes from are a page's to change.
fn command(dir: &Path) -> io::Result<Command> {
    if !dir.is_dir() {
        return Err(io::Error::new(io::ErrorKind::NotFound, "no such folder"));
    }
    let dir = std::path::absolute(dir)?;
    #[cfg(windows)]
    let command = {
        use std::os::windows::process::CommandExt;
        let mut quoted = std::ffi::OsString::from("\"");
        quoted.push(&dir);
        quoted.push("\"");
        let mut command = Command::new("explorer.exe");
        // In quotes always: a comma in the path would end it.
        command.raw_arg(quoted);
        command
    };
    #[cfg(target_os = "macos")]
    let command = {
        let mut command = Command::new("/usr/bin/open");
        // A program is a folder too, `Name.app`: shown where it lies, not started.
        if dir.extension().is_some() {
            command.arg("-R");
        }
        command.arg(&dir);
        command
    };
    #[cfg(all(unix, not(target_os = "macos")))]
    let command = {
        let mut command = Command::new("xdg-open");
        command.arg(&dir);
        command
    };
    Ok(command)
}

/// Show `dir`, and wait for the program that was asked to: for a thread of its own.
pub(crate) fn show(dir: &Path) -> io::Result<()> {
    let status = command(dir)?
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()?;
    // Explorer ends with 1 however it went.
    if status.success() || cfg!(windows) {
        Ok(())
    } else {
        Err(io::Error::other(format!("the file manager: {status}")))
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::tests::temp_dir;

    /// Nothing is started here: only what would be is looked at.
    #[test]
    fn only_a_folder_that_is_there_is_opened() {
        let dir = temp_dir("folder");
        let file = dir.join("program.exe");
        fs::write(&file, b"").unwrap();
        assert!(command(&file).is_err());
        assert!(command(&dir.join("gone")).is_err());
        let opener = command(&dir).unwrap();
        let said = opener.get_args().map(|a| a.to_string_lossy().into_owned());
        assert!(said.last().unwrap().contains(&*dir.to_string_lossy()));
        let _ = fs::remove_dir_all(&dir);
    }
}
