//! Upload/flash subsystem. Ports `src/upload/arduino.js` and `src/upload/esp32.js`.

pub mod esp32;
pub mod limits;

pub use esp32::Esp32;

use std::process::Child;

/// Outcome of a build/flash step. Mirrors the JS string returns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UploadResult {
    Success,
    Aborted,
}

/// Streaming callback: `(text, progress?)` → forwarded as `uploadStdout`.
pub type SendStd<'a> = dyn FnMut(&str, Option<f64>) + Send + 'a;

/// Kill a child process tree. Replicates `taskkill /pid <pid> /f /t` on Windows
/// and a process-group SIGTERM on Unix (port group set via pre_exec).
pub fn kill_tree(child: &mut Child) {
    #[cfg(windows)]
    {
        let pid = child.id();
        let mut cmd = std::process::Command::new("taskkill");
        cmd.args(["/pid", &pid.to_string(), "/f", "/t"]);
        configure_killable(&mut cmd);
        let _ = cmd.status();
    }
    #[cfg(unix)]
    {
        let pid = child.id() as i32;
        unsafe {
            // Negative pid → signal the whole process group (set in spawn).
            libc::kill(-pid, libc::SIGTERM);
        }
        // Fallback to direct kill if group signaling did nothing.
        let _ = child.kill();
    }
}

pub(super) fn is_serial_port_open_error(text: &str) -> bool {
    let lower = text.to_lowercase();
    [
        "could not open",
        "can't open",
        "cannot find the file specified",
        "no such file",
        "access is denied",
        "permission denied",
        "permissionerror",
        "device or resource busy",
        "cannot configure port",
        "unknown error code 31",
    ]
    .iter()
    .any(|n| lower.contains(n))
        || (lower.contains("serial port ") && lower.contains(" not found"))
}

pub(crate) fn is_post_flash_reset_abort(text: &str) -> bool {
    let lower = text.to_lowercase();
    // 1. Must have successfully verified the written flash data.
    let verified = lower.contains("hash of data verified") || lower.contains("leaving...");
    if !verified {
        return false;
    }

    // 2. Must contain error signatures of post-reset port closing / abort on Windows (Win32 error 995, 1167, etc.)
    let has_reset_indicator = lower.contains("hard resetting")
        || lower.contains("rtc wdt")
        || lower.contains("rts pin");

    let has_abort_signature = lower.contains("oserror(22")
        || lower.contains("995")
        || lower.contains("the i/o operation has been aborted")
        || lower.contains("cannot configure port")
        || lower.contains("operation_aborted")
        || lower.contains("1167")
        || lower.contains("the device is not connected")
        || lower.contains("permissionerror(13")
        || lower.contains("clearcommerror failed")
        || lower.contains("setcommstate failed")
        || lower.contains("filenotfounderror")
        || (lower.contains("could not open port") && lower.contains("access is denied"));

    (has_reset_indicator && has_abort_signature)
        || (lower.contains("hash of data verified") && has_abort_signature)
}


/// True for esptool v5 and later, judged by its version folder
/// (`esptool_py/5.3.1/esptool.exe`). v5 renamed commands, options and reset
/// modes from `write_flash` to `write-flash` style; v4 only accepts the former.
pub fn is_esptool_v5(esptool: &std::path::Path) -> bool {
    esptool
        .parent()
        .and_then(|dir| dir.file_name()?.to_str())
        .and_then(|version| version.split('.').next()?.parse::<u32>().ok())
        .is_some_and(|major| major >= 5)
}

/// Spell a v4 esptool word the way the selected esptool expects it.
pub fn esptool_word(v5: bool, word: &str) -> String {
    if v5 {
        word.replace('_', "-")
    } else {
        word.to_string()
    }
}

/// The last `NN%` or `NN.N%` in `text` as a 0..=1 fraction. esptool v4 prints
/// whole percentages, v5 prints one decimal.
pub fn last_percent(text: &str) -> Option<f64> {
    text.match_indices('%').rev().find_map(|(end, _)| {
        let head = text[..end].trim_end_matches(' ');
        let number = head.trim_end_matches(|c: char| c.is_ascii_digit() || c == '.');
        let percent: f64 = head[number.len()..].parse().ok()?;
        Some((percent / 100.0).clamp(0.0, 1.0))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn reads_progress_from_both_esptool_generations() {
        assert_eq!(last_percent("Writing at 0x00010000... (12 %)"), Some(0.12));
        assert_eq!(
            last_percent("\rWriting at 0x00010000 [===>      ]  12.5% 100/800 bytes... "),
            Some(0.125)
        );
        assert_eq!(last_percent("[====] 100.0%"), Some(1.0));
        assert_eq!(last_percent("50% of %"), Some(0.5));
        assert_eq!(last_percent("Connecting..."), None);
    }

    #[test]
    fn spells_arguments_for_the_installed_esptool() {
        let v5 = is_esptool_v5(Path::new("esptool_py/5.3.1/esptool"));
        let v4 = is_esptool_v5(Path::new("esptool_py/4.9.dev3/esptool"));
        assert!(v5 && !v4 && !is_esptool_v5(Path::new("esptool")));
        assert_eq!(esptool_word(v5, "--flash_mode"), "--flash-mode");
        assert_eq!(esptool_word(v4, "write_flash"), "write_flash");
    }
}

/// Configure a Command so the child becomes a process-group leader (Unix) or is
/// spawned without a console window (Windows), enabling reliable tree-kill.
pub fn configure_killable(cmd: &mut std::process::Command) {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        unsafe {
            cmd.pre_exec(|| {
                // New process group so kill(-pid) hits grandchildren too.
                libc::setpgid(0, 0);
                Ok(())
            });
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
}
