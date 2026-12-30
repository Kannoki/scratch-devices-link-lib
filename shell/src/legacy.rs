//! First-open cleanup of older Future Academy Link versions.
//!
//! Runs once per app version. It stops an older running link, uninstalls an
//! older installed copy, and removes old executables and orphaned toolchains.
//! User projects and web-synced libraries are never touched. The toolchain
//! itself is upgraded by [`crate::toolchain`], which replaces an old ESP32 core
//! only after the new package has been downloaded and validated.

use std::path::PathBuf;
use std::time::Duration;

use serde_json::Value;

use crate::link::server::{kill_stale_instances, SERVER_NAME, SERVER_NAME_LEGACY};
use crate::update::is_newer;

const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");
const LINK_PORT: u16 = 11337;

fn marker_path() -> PathBuf {
    dirs::data_local_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("FutureAcademy")
        .join(".cleaned_version")
}

/// True when `/status` describes a link server older than `current`. Links from
/// before the version field was added count as old.
fn is_older_link(status: &Value, current: &str) -> bool {
    let server = status.get("server").and_then(Value::as_str);
    if server != Some(SERVER_NAME) && server != Some(SERVER_NAME_LEGACY) {
        return false;
    }
    match status.get("version").and_then(Value::as_str) {
        Some(version) => is_newer(version, current),
        None => true,
    }
}

/// Stop a running link that is older than this one. Returns true if one was
/// stopped. A link of the same or a newer version is left alone.
pub fn stop_older_instance() -> bool {
    let status = ureq::get(&format!("http://127.0.0.1:{LINK_PORT}/status"))
        .timeout(Duration::from_secs(3))
        .call()
        .ok()
        .and_then(|response| response.into_json::<Value>().ok());
    match status {
        Some(status) if is_older_link(&status, CURRENT_VERSION) => {
            tracing::info!("[legacy] stopping older link: {}", status["version"]);
            kill_stale_instances(LINK_PORT);
            true
        }
        _ => false,
    }
}

/// Remove older installs the first time this version is opened.
pub fn cleanup_on_first_open() {
    let marker = marker_path();
    if std::fs::read_to_string(&marker).is_ok_and(|v| v.trim() == CURRENT_VERSION) {
        return;
    }
    tracing::info!("[legacy] first open of {CURRENT_VERSION}, checking for older versions");
    stop_older_instance();
    #[cfg(windows)]
    windows::remove_old_versions();

    // Written even when a step failed or the user declined the uninstall
    // prompt, so the app does not ask again on every launch.
    if let Some(parent) = marker.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Err(error) = std::fs::write(&marker, CURRENT_VERSION) {
        tracing::warn!("[legacy] could not record cleanup: {error}");
    }
}

/// Old executables that may sit beside the current one: retired product names
/// and downloaded releases with an older version in their name.
#[cfg(any(windows, test))]
fn is_old_executable(file_name: &str, current: &str) -> bool {
    const RETIRED: [&str; 3] = [
        "futureacademytray.exe",
        "windylink.exe",
        "future academy link.exe",
    ];
    let name = file_name.to_ascii_lowercase();
    if RETIRED.contains(&name.as_str()) {
        return true;
    }
    name.strip_suffix(".exe")
        .and_then(|name| name.strip_prefix("futureacademy-"))
        .map(|name| name.strip_prefix("win-").unwrap_or(name))
        .is_some_and(|version| is_newer(version, current))
}

#[cfg(windows)]
mod windows {
    use std::os::windows::process::CommandExt;
    use std::path::{Path, PathBuf};
    use std::process::Command;

    use winreg::enums::{HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_32KEY, KEY_WOW64_64KEY};
    use winreg::RegKey;

    use super::{is_newer, is_old_executable, CURRENT_VERSION};
    use crate::paths;

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    /// Inno Setup key; the AppId is shared by every installer in `installer/`.
    const UNINSTALL_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\{A7B3C4D5-E6F7-4890-ABCD-123456789ABC}_is1";

    const DEFAULT_TOOLS: &str = r"C:\futureacademy\tools";
    const PARKED_TOOLS: &str = ".windy-tools-parked";

    pub fn remove_old_versions() {
        let Ok(exe) = std::env::current_exe() else {
            return;
        };
        let Some(exe_dir) = exe.parent() else {
            return;
        };
        restore_parked_tools();
        uninstall_old_copy(exe_dir);
        remove_old_executables(&exe, exe_dir);
        remove_orphaned_tools(&paths::resolve_tools_path(exe_dir));
    }

    /// Put the toolchain back if a previous run died during the uninstall.
    fn restore_parked_tools() {
        let tools = Path::new(DEFAULT_TOOLS);
        let parked = tools.with_file_name(PARKED_TOOLS);
        if parked.exists() && !tools.exists() {
            if let Err(error) = std::fs::rename(&parked, tools) {
                tracing::error!("[legacy] could not restore tools: {error}");
            }
        }
    }

    fn same_path(a: &Path, b: &Path) -> bool {
        match (a.canonicalize(), b.canonicalize()) {
            (Ok(a), Ok(b)) => a == b,
            _ => a == b,
        }
    }

    fn remove_old_executables(current: &Path, dir: &Path) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let old = entry
                .file_name()
                .to_str()
                .is_some_and(|name| is_old_executable(name, CURRENT_VERSION));
            if !old || !path.is_file() || same_path(&path, current) {
                continue;
            }
            match std::fs::remove_file(&path) {
                Ok(()) => tracing::info!("[legacy] removed {}", path.display()),
                Err(error) => {
                    tracing::warn!("[legacy] could not remove {}: {error}", path.display())
                }
            }
        }
    }

    /// Earlier builds downloaded private toolchains into these folders even when
    /// the installer had already provided one. Remove those that are not in use.
    fn remove_orphaned_tools(active: &Path) {
        if !active.join("Arduino").join(paths::CLI_FILE).exists() {
            return;
        }
        let mut candidates = vec![PathBuf::from(r"C:\futureacademy\userdata\tools")];
        if let Some(local) = dirs::data_local_dir() {
            candidates.push(local.join("WindyLink").join("tools"));
        }
        for dir in candidates {
            if !dir.join("Arduino").join(paths::CLI_FILE).exists() || same_path(&dir, active) {
                continue;
            }
            match std::fs::remove_dir_all(&dir) {
                Ok(()) => tracing::info!("[legacy] removed old tools {}", dir.display()),
                Err(error) => {
                    tracing::warn!("[legacy] could not remove {}: {error}", dir.display())
                }
            }
        }
    }

    /// The uninstaller of an older copy installed in another folder.
    fn old_uninstaller(exe_dir: &Path) -> Option<PathBuf> {
        let hklm = RegKey::predef(HKEY_LOCAL_MACHINE);
        for view in [KEY_WOW64_64KEY, KEY_WOW64_32KEY] {
            let Ok(key) = hklm.open_subkey_with_flags(UNINSTALL_KEY, KEY_READ | view) else {
                continue;
            };
            let version: String = key.get_value("DisplayVersion").unwrap_or_default();
            let location: String = key.get_value("InstallLocation").unwrap_or_default();
            let command: String = key.get_value("UninstallString").unwrap_or_default();
            let uninstaller = PathBuf::from(command.trim().trim_matches('"'));
            // An in-place OTA update leaves the old version in the registry
            // while the folder already holds this executable.
            if is_newer(&version, CURRENT_VERSION)
                && !location.is_empty()
                && !same_path(Path::new(&location), exe_dir)
                && uninstaller.is_file()
            {
                return Some(uninstaller);
            }
        }
        None
    }

    fn uninstall_old_copy(exe_dir: &Path) {
        let Some(uninstaller) = old_uninstaller(exe_dir) else {
            return;
        };
        let default_tools = PathBuf::from(DEFAULT_TOOLS);
        let tools = paths::read_install_registry()
            .and_then(|(_, tools)| tools)
            .map(PathBuf::from)
            .unwrap_or_else(|| default_tools.clone());
        if !same_path(&tools, &default_tools) {
            // Uninstalling would also forget where the custom folder is.
            tracing::warn!("[legacy] old install uses a custom tools folder; not uninstalling");
            return;
        }

        // The 2.1.24 uninstaller deletes the tools folder. Park it meanwhile;
        // the toolchain check decides afterwards whether it is still current.
        let parked = default_tools.with_file_name(PARKED_TOOLS);
        let has_tools = tools.exists();
        if has_tools {
            if let Err(error) = std::fs::rename(&tools, &parked) {
                tracing::warn!("[legacy] could not park tools, not uninstalling: {error}");
                return;
            }
        }

        tracing::info!("[legacy] uninstalling {}", uninstaller.display());
        let script = format!(
            "$p = Start-Process -FilePath '{}' -ArgumentList '/VERYSILENT','/SUPPRESSMSGBOXES','/NORESTART' -Verb RunAs -Wait -PassThru; exit $p.ExitCode",
            uninstaller.to_string_lossy().replace('\'', "''")
        );
        let status = Command::new("powershell.exe")
            .args(["-NoProfile", "-NonInteractive", "-Command", &script])
            .creation_flags(CREATE_NO_WINDOW)
            .status();
        match status {
            Ok(status) if status.success() => tracing::info!("[legacy] old version uninstalled"),
            Ok(status) => tracing::warn!("[legacy] uninstall declined or failed: {status}"),
            Err(error) => tracing::warn!("[legacy] could not start uninstaller: {error}"),
        }

        restore_parked_tools();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_older_links_are_stopped() {
        let status = |server: &str, version: &str| json!({"server": server, "version": version});
        assert!(is_older_link(&status(SERVER_NAME, "2.1.24"), "2.1.25"));
        assert!(!is_older_link(&status(SERVER_NAME, "2.1.25"), "2.1.25"));
        assert!(!is_older_link(&status(SERVER_NAME, "2.2.0"), "2.1.25"));
        assert!(!is_older_link(&status("something-else", "1.0.0"), "2.1.25"));
        assert!(is_older_link(&json!({"server": SERVER_NAME_LEGACY}), "2.1.25"));
    }

    #[test]
    fn matches_only_old_link_executables() {
        for old in [
            "FutureAcademyTray.exe",
            "WindyLink.exe",
            "FutureAcademy-win-2.1.24.exe",
            "FutureAcademy-v2.1.3.exe",
        ] {
            assert!(is_old_executable(old, "2.1.25"), "{old}");
        }
        for keep in [
            "FutureAcademy.exe",
            "FutureAcademy-win-2.1.25.exe",
            "FutureAcademy-win-2.2.0.exe",
            "FutureAcademy-win-2.1.24-wizard-setup.exe",
            "FutureAcademy-win-2.1.24.zip",
            "arduino-cli.exe",
        ] {
            assert!(!is_old_executable(keep, "2.1.25"), "{keep}");
        }
    }
}
