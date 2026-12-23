//! Runtime path resolution. Port of `src/lib/runtime-paths.js`.
//!
//! This is the lowest layer of the crate: it only turns environment and
//! filesystem facts into locations. It owns the Arduino CLI file name because
//! that is a platform fact about the toolchain layout, and both the package
//! validator and the installer need it without importing each other.

use std::path::{Path, PathBuf};

#[cfg(windows)]
pub const CLI_FILE: &str = "arduino-cli.exe";
#[cfg(not(windows))]
pub const CLI_FILE: &str = "arduino-cli";

#[cfg(windows)]
const INSTALL_REGISTRY_KEY: &str = r"Software\Windify\Future Academy";

fn home_dir() -> PathBuf {
    #[cfg(windows)]
    {
        if let Ok(up) = std::env::var("USERPROFILE") {
            return PathBuf::from(up);
        }
    }
    if let Ok(h) = std::env::var("HOME") {
        return PathBuf::from(h);
    }
    PathBuf::from(".")
}

/// Resolve runtime root beside the exe when packaged, repo root in dev.
///
/// Rust equivalent of `resolveRuntimeBaseDir`: the directory of the current
/// executable. There is no `process.pkg`/Electron concept; we always use the
/// exe's parent, falling back to CWD when the exe path cannot be resolved.
pub fn resolve_runtime_base_dir() -> PathBuf {
    // `std::env::current_exe()` internally calls Windows `GetFinalPathNameByHandleW`
    // via the windows-rs crate, which can PANIC (via an assertion) when the exe path
    // involves symlinks, junctions, or certain special filesystem paths
    // (error code 3 = ERROR_PATH_NOT_FOUND). We run it in a join-handle thread so a
    // panic stays contained and we fall back to CWD safely.
    let handle = std::thread::Builder::new()
        .spawn(std::env::current_exe)
        .ok();
    if let Some(handle) = handle {
        if let Ok(Ok(exe)) = handle.join() {
            if let Some(parent) = exe.parent() {
                return parent.to_path_buf();
            }
        }
    }
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

/// Resolve a tool binary with Windows `.exe` handling. Always returns absolute.
/// Port of `resolveToolBinary`.
pub fn resolve_tool_binary(tools_path: &Path, relative_path: &str) -> PathBuf {
    let base_path = tools_path.join(relative_path);
    #[cfg(windows)]
    {
        let exe_path = if base_path.extension().and_then(|e| e.to_str()) == Some("exe") {
            base_path.clone()
        } else {
            let mut p = base_path.clone();
            p.set_extension("exe");
            p
        };
        if exe_path.exists() {
            return absolutize(&exe_path);
        }
    }
    if base_path.exists() {
        return absolutize(&base_path);
    }
    #[cfg(windows)]
    {
        if base_path.extension().and_then(|e| e.to_str()) != Some("exe") {
            let mut p = base_path.clone();
            p.set_extension("exe");
            return absolutize(&p);
        }
    }
    absolutize(&base_path)
}

fn absolutize(p: &Path) -> PathBuf {
    if p.is_absolute() {
        p.to_path_buf()
    } else if let Ok(cwd) = std::env::current_dir() {
        cwd.join(p)
    } else {
        p.to_path_buf()
    }
}

/// True when running inside a macOS .app bundle (any location, not just /Applications/).
/// This is the reliable check — .app/Contents/MacOS is always the exe dir inside a bundle.
#[cfg(target_os = "macos")]
fn is_in_app_bundle(base_dir: &Path) -> bool {
    let s = base_dir.to_string_lossy();
    s.contains(".app/Contents/MacOS")
}

/// True when the runtime root is inside an OS protected or app-bundle directory.
/// On macOS this also covers any .app bundle so tools never write inside the bundle.
pub fn is_installed_in_protected_dir(base_dir: &Path) -> bool {
    let normalized = absolutize(base_dir).to_string_lossy().to_lowercase();
    #[cfg(windows)]
    {
        let win = normalized.replace('/', "\\");
        return win.contains("\\program files\\") || win.contains("\\program files (x86)\\");
    }
    #[cfg(target_os = "macos")]
    {
        // Any .app bundle — installed in /Applications or run from anywhere.
        return normalized.starts_with("/applications/") || is_in_app_bundle(base_dir);
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        return normalized.starts_with("/usr/") || normalized.starts_with("/opt/");
    }
    #[allow(unreachable_code)]
    false
}

/// Resolve writable user data directory. Port of `resolveUserDataPath`.
pub fn resolve_user_data_path(base_dir: &Path) -> PathBuf {
    if let Ok(custom) = std::env::var("WINDY_USER_DATA") {
        if !custom.is_empty() {
            return PathBuf::from(custom);
        }
    }

    // Windows standard install: when the toolchain already lives at the fixed
    // C:\futureacademy\tools location, store user data (project code, build
    // artefacts, build cache) beside it at C:\futureacademy\userdata.
    // This keeps incremental build caches alive across app re-extractions and
    // drastically speeds up subsequent ESP32-S3 compiles.
    #[cfg(windows)]
    {
        let fa_tools = PathBuf::from(r"C:\futureacademy\tools");
        if fa_tools.join("Arduino").join(CLI_FILE).exists() {
            return PathBuf::from(r"C:\futureacademy\userdata");
        }
    }

    if is_installed_in_protected_dir(base_dir) {
        #[cfg(target_os = "macos")]
        {
            return home_dir()
                .join("Library")
                .join("Application Support")
                .join("WindyLink");
        }
        #[cfg(windows)]
        {
            let local_app_data = std::env::var("LOCALAPPDATA")
                .map(PathBuf::from)
                .unwrap_or_else(|_| home_dir().join("AppData").join("Local"));
            return local_app_data.join("WindyLink");
        }
        #[cfg(all(unix, not(target_os = "macos")))]
        {
            let xdg = std::env::var("XDG_DATA_HOME")
                .map(PathBuf::from)
                .unwrap_or_else(|_| home_dir().join(".local").join("share"));
            return xdg.join("WindyLink");
        }
    }
    base_dir.join(".winblockData")
}

/// Persistent search root for libraries supplied by the web VM.
///
/// This intentionally lives outside the downloaded `tools` directory so a
/// toolchain update cannot erase libraries received over WebSocket.
pub fn synced_libraries_path(user_data_path: &Path) -> PathBuf {
    user_data_path.join("arduino").join("web-libraries")
}

pub const SRC_KIT_LIBRARY_PROFILE: &str = "windifySRCKit";

pub fn src_kit_arduino_path(user_data_path: &Path) -> PathBuf {
    user_data_path.join("arduino-profiles").join(SRC_KIT_LIBRARY_PROFILE)
}

/// Root of the Classic HID SDK profile of the SRC Kit.
///
/// The profile lives inside the SRC Kit's own profile directory so the board
/// keeps its own toolchain, its own libraries and its own build cache, and a
/// toolchain update of the shared profile cannot break it.
///
/// The layout under the root is the one the Classic HID SDK ships in:
///
/// ```text
/// esp32-classic-hid-3.1.3/
///   arduino-cli.yaml
///   arduino-data/packages/esp32/hardware/esp32/3.1.3/platform.txt
///   esp32/lib/libbt.a
///   esp32/sdkconfig          (CONFIG_BT_HID_HOST_ENABLED=y)
/// ```
pub const SRC_KIT_CLASSIC_HID_PROFILE_DIR: &str = "esp32-classic-hid-3.1.3";

pub fn src_kit_classic_hid_profile_path(profile_dir: &Path) -> PathBuf {
    profile_dir.join(SRC_KIT_CLASSIC_HID_PROFILE_DIR)
}

/// Read installer registry values (Windows only). Port of `readInstallRegistry`.
#[cfg(windows)]
pub fn read_install_registry() -> Option<(Option<String>, Option<String>)> {
    // Run the whole registry read inside a catch_unwind guard. The winreg crate can
    // panic on malformed or unexpected registry value types (e.g. REG_LINK with
    // UTF-16 null terminators). Since this function is only a best-effort fallback
    // anyway, returning None on any error is safe.
    let result: Option<(Option<String>, Option<String>)> = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        use winreg::enums::HKEY_LOCAL_MACHINE;
        use winreg::RegKey;
        let hklm = RegKey::predef(HKEY_LOCAL_MACHINE);
        let key = hklm.open_subkey(INSTALL_REGISTRY_KEY).ok()?;
        let install_path: Option<String> = key.get_value("InstallPath").ok();
        let tools_path: Option<String> = key.get_value("ToolsPath").ok();
        if install_path.is_none() && tools_path.is_none() {
            return None;
        }
        Some((install_path, tools_path))
    }))
    .ok()
    .flatten();
    result
}

#[cfg(not(windows))]
pub fn read_install_registry() -> Option<(Option<String>, Option<String>)> {
    None
}

/// Resolve build/upload tools directory. Port of `resolveToolsPath`.
/// When running inside a .app bundle, tools go to the user-data dir, never inside the bundle.
pub fn resolve_tools_path(base_dir: &Path) -> PathBuf {
    if let Ok(custom) = std::env::var("WINDY_TOOLS_PATH") {
        if !custom.is_empty() {
            return PathBuf::from(custom);
        }
    }

    // Inside an .app (or protected dir): use user-data/tools so writes never land in the bundle.
    if is_installed_in_protected_dir(base_dir) {
        return resolve_user_data_path(base_dir).join("tools");
    }

    // Windows: use the fixed C:\futureacademy\tools location.
    #[cfg(windows)]
    {
        let futureacademy_tools = PathBuf::from(r"C:\futureacademy\tools");
        if futureacademy_tools.join("Arduino").join(CLI_FILE).exists() {
            return futureacademy_tools;
        }

        // Portable build: tools/ next to the executable (must exist).
        let local_tools = base_dir.join("tools");
        let local_cli = resolve_tool_binary(&local_tools, "Arduino/arduino-cli");
        if local_cli.exists() {
            return local_tools;
        }
    }

    if let Some((_install, tools)) = read_install_registry() {
        if let Some(tp) = tools {
            let p = PathBuf::from(&tp);
            if p.exists() {
                return p;
            }
        }
    }

    // Windows default: C:\futureacademy\tools
    #[cfg(windows)]
    {
        return PathBuf::from(r"C:\futureacademy\tools");
    }

    // Unix / macOS fallback: tools/ next to the executable.
    #[cfg(not(windows))]
    {
        base_dir.join("tools")
    }
}

/// Result of `validate_tools_layout`.
pub struct ToolsLayout {
    pub ok: bool,
    /// Resolved arduino-cli path (part of the validated layout report; mirrors
    /// the JS `{ok, arduinoCliPath, missing}` shape).
    #[allow(dead_code)]
    pub arduino_cli_path: PathBuf,
    pub missing: Vec<String>,
}

/// Port of `validateToolsLayout`.
pub fn validate_tools_layout(tools_path: &Path) -> ToolsLayout {
    let arduino_cli_path = resolve_tool_binary(tools_path, "Arduino/arduino-cli");
    let mut missing = Vec::new();
    if !arduino_cli_path.exists() {
        missing.push(arduino_cli_path.to_string_lossy().to_string());
    }
    let arduino_root = tools_path.join("Arduino");
    if !arduino_root.exists() {
        missing.push(arduino_root.to_string_lossy().to_string());
    }
    ToolsLayout {
        ok: missing.is_empty(),
        arduino_cli_path,
        missing,
    }
}
