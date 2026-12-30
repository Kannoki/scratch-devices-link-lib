//! Layout of the Arduino tool package: the files a usable package holds, and
//! the permission repair the 7z decoder makes necessary on Unix.
//!
//! This is the one place that knows *what is inside* the package. The
//! installer ([`crate::toolchain::install`]) asks it whether a staged or
//! existing package is complete, and the rest of the app asks it where the CLI
//! lives. It depends on nothing else in the crate, so both sides of the
//! install path can use it without knowing about each other.

use std::fs;
use std::path::{Path, PathBuf};

use crate::paths::CLI_FILE;

/// Full-package validation result. A CLI by itself is not a usable toolchain.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolchainValidation {
    pub missing: Vec<String>,
}

impl ToolchainValidation {
    pub fn is_ready(&self) -> bool {
        self.missing.is_empty()
    }
}

fn expected_binary(name: &str) -> String {
    if cfg!(windows) {
        format!("{name}.exe")
    } else {
        name.to_string()
    }
}

fn find_file_named(root: &Path, file_name: &str) -> Option<PathBuf> {
    if !root.exists() {
        return None;
    }

    let mut pending = vec![root.to_path_buf()];
    while let Some(dir) = pending.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                pending.push(path);
            } else if entry.file_name() == file_name {
                return Some(path);
            }
        }
    }
    None
}

#[cfg(unix)]
fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;

    fs::metadata(path)
        .map(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

#[cfg(not(unix))]
fn is_executable(path: &Path) -> bool {
    path.is_file()
}

/// Validate every package component required for ESP32-S3 compilation/upload.
///
/// The paths below intentionally allow arbitrary version directory names.
/// Tool releases can therefore update versions without changing the app.
pub fn validate_toolchain(tools_path: &Path) -> ToolchainValidation {
    let arduino = tools_path.join("Arduino");
    let cli = arduino.join(CLI_FILE);
    let esp32_hardware = arduino
        .join("packages")
        .join("esp32")
        .join("hardware")
        .join("esp32");
    let esp32_tools = arduino.join("packages").join("esp32").join("tools");
    let builtin_tools = arduino.join("packages").join("builtin").join("tools");
    let libraries = arduino.join("libraries");

    let mut missing = Vec::new();
    if !is_executable(&cli) {
        missing.push(format!("executable Arduino CLI ({})", cli.display()));
    }
    if find_file_named(&esp32_hardware, "platform.txt").is_none() {
        missing.push(format!(
            "ESP32 platform (platform.txt under {})",
            esp32_hardware.display()
        ));
    }

    let esptool_name = expected_binary("esptool");
    if find_file_named(&esp32_tools.join("esptool_py"), &esptool_name)
        .filter(|path| is_executable(path))
        .is_none()
    {
        missing.push(format!("ESP32 uploader ({esptool_name})"));
    }

    let compiler_name = expected_binary("xtensa-esp32s3-elf-g++");
    if find_file_named(&esp32_tools, &compiler_name)
        .filter(|path| is_executable(path))
        .is_none()
    {
        missing.push(format!("ESP32-S3 compiler ({compiler_name})"));
    }
    // The SRC Kit runs on the ESP32 classic, which needs its own compiler.
    // The classic toolchain is a shipping target, so it is validated too.
    let classic_compiler_name = expected_binary("xtensa-esp32-elf-g++");
    if find_file_named(&esp32_tools, &classic_compiler_name)
        .filter(|path| is_executable(path))
        .is_none()
    {
        missing.push(format!("ESP32 classic compiler ({classic_compiler_name})"));
    }
    let frontend_name = expected_binary("cc1plus");
    if find_file_named(&esp32_tools.join("esp-x32"), &frontend_name)
        .filter(|path| is_executable(path))
        .is_none()
    {
        missing.push(format!("ESP32-S3 C++ frontend ({frontend_name})"));
    }
    let ctags_name = expected_binary("ctags");
    if find_file_named(&builtin_tools.join("ctags"), &ctags_name)
        .filter(|path| is_executable(path))
        .is_none()
    {
        missing.push(format!("Arduino source indexer ({ctags_name})"));
    }

    if !libraries.is_dir() {
        let _ = fs::create_dir_all(&libraries);
    }
    if !libraries.is_dir() {
        missing.push(format!("Arduino libraries ({})", libraries.display()));
    }

    ToolchainValidation { missing }
}

/// Oldest ESP32 Arduino core this build accepts. Keep in step with the archive
/// named by [`crate::toolchain::download::TOOLS_7Z`] and with `Esp32Core` in
/// `installer/FutureAcademyLinkWizard.iss`.
#[cfg(target_os = "macos")]
pub const MIN_ESP32_CORE: &str = "3.1.3";
#[cfg(not(target_os = "macos"))]
pub const MIN_ESP32_CORE: &str = "4.0.0";

/// Version of an installed ESP32 core older than [`MIN_ESP32_CORE`], if any.
///
/// An old core beside a new one also counts: extracting a new archive over an
/// old install leaves both, and the two toolchains must not be mixed.
pub fn outdated_core(tools_path: &Path) -> Option<String> {
    outdated_core_than(tools_path, MIN_ESP32_CORE)
}

fn outdated_core_than(tools_path: &Path, minimum: &str) -> Option<String> {
    let minimum = semver::Version::parse(minimum).ok()?;
    let cores = tools_path.join("Arduino/packages/esp32/hardware/esp32");
    fs::read_dir(cores)
        .ok()?
        .flatten()
        .filter(|entry| entry.path().is_dir())
        .filter_map(|entry| semver::Version::parse(entry.file_name().to_str()?).ok())
        .find(|version| *version < minimum)
        .map(|version| version.to_string())
}

/// Restore execute bits that the 7z decoder does not preserve on Unix.
///
/// Arduino packages contain executable payloads in many layouts: `bin/`,
/// `libexec/`, and version roots such as `builtin/tools/ctags/5.8/ctags`.
/// The 7z decoder does not expose enough Unix mode metadata to distinguish
/// binaries from support files reliably, so every regular file inside a
/// package `tools` payload receives execute bits. Executing a support file is
/// harmless, while missing one executable breaks builds at an arbitrary stage.
#[cfg(unix)]
pub fn repair_executable_permissions(tools_path: &Path) -> Result<usize, String> {
    use std::os::unix::fs::PermissionsExt;

    let arduino = tools_path.join("Arduino");
    if !arduino.exists() {
        return Ok(0);
    }

    let known_launchers = [
        "arduino-cli",
        "esptool",
        "esptool.py",
        "espota.py",
        "gen_esp32part.py",
        "mklittlefs",
        "mkspiffs",
    ];
    let mut repaired = 0;
    let mut pending = vec![arduino.clone()];
    while let Some(dir) = pending.pop() {
        let entries = fs::read_dir(&dir)
            .map_err(|error| format!("read tool directory {}: {error}", dir.display()))?;
        for entry in entries {
            let entry = entry.map_err(|error| format!("read tool entry: {error}"))?;
            let path = entry.path();
            if path.is_dir() {
                pending.push(path);
                continue;
            }
            if !path.is_file() {
                continue;
            }

            let relative = path.strip_prefix(&arduino).unwrap_or(&path);
            let mut inside_packages = false;
            let in_package_tools = relative.components().any(|component| {
                let name = component.as_os_str();
                if name == "packages" {
                    inside_packages = true;
                    false
                } else {
                    inside_packages && name == "tools"
                }
            });
            let known_launcher = path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| known_launchers.contains(&name));
            if !in_package_tools && !known_launcher {
                continue;
            }

            let metadata = fs::metadata(&path)
                .map_err(|error| format!("read permissions for {}: {error}", path.display()))?;
            let old_mode = metadata.permissions().mode();
            let new_mode = old_mode | 0o111;
            if new_mode != old_mode {
                let mut permissions = metadata.permissions();
                permissions.set_mode(new_mode);
                fs::set_permissions(&path, permissions).map_err(|error| {
                    format!("set executable permission on {}: {error}", path.display())
                })?;
                repaired += 1;
            }
        }
    }
    Ok(repaired)
}

#[cfg(not(unix))]
pub fn repair_executable_permissions(_tools_path: &Path) -> Result<usize, String> {
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    fn test_root(label: &str) -> PathBuf {
        std::env::temp_dir().join(format!("{label}-{}", Uuid::new_v4()))
    }

    fn write_file(path: &Path) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, b"test").unwrap();
    }

    fn create_minimal_toolchain(root: &Path) {
        write_file(&root.join("Arduino").join(CLI_FILE));
        write_file(&root.join("Arduino/packages/esp32/hardware/esp32/3.1.3/platform.txt"));
        write_file(
            &root
                .join("Arduino/packages/esp32/tools/esptool_py/4.9")
                .join(expected_binary("esptool")),
        );
        write_file(
            &root
                .join("Arduino/packages/esp32/tools/xtensa/14.2/bin")
                .join(expected_binary("xtensa-esp32s3-elf-g++")),
        );
        // The SRC Kit runs on the ESP32 classic, which needs its own compiler.
        write_file(
            &root
                .join("Arduino/packages/esp32/tools/xtensa/14.2/bin")
                .join(expected_binary("xtensa-esp32-elf-g++")),
        );
        write_file(
            &root
                .join("Arduino/packages/esp32/tools/esp-x32/2405/libexec/gcc/xtensa-esp-elf/13.2.0")
                .join(expected_binary("cc1plus")),
        );
        write_file(
            &root
                .join("Arduino/packages/builtin/tools/ctags/5.8-arduino11")
                .join(expected_binary("ctags")),
        );
        fs::create_dir_all(root.join("Arduino/libraries/Windify")).unwrap();
        repair_executable_permissions(root).unwrap();
    }

    #[test]
    fn validates_versioned_layout_under_unicode_path() {
        let root = test_root("Thiết-bị-học-sinh");
        create_minimal_toolchain(&root);
        assert!(validate_toolchain(&root).is_ready());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn detects_old_core_alone_or_beside_a_new_one() {
        let root = test_root("toolchain-core");
        assert_eq!(outdated_core_than(&root, "4.0.0"), None);
        create_minimal_toolchain(&root); // core 3.1.3
        assert_eq!(outdated_core_than(&root, "3.1.3"), None);
        assert_eq!(outdated_core_than(&root, "4.0.0"), Some("3.1.3".into()));

        let cores = root.join("Arduino/packages/esp32/hardware/esp32");
        write_file(&cores.join("4.0.0/platform.txt"));
        assert_eq!(outdated_core_than(&root, "4.0.0"), Some("3.1.3".into()));
        fs::remove_dir_all(cores.join("3.1.3")).unwrap();
        assert_eq!(outdated_core_than(&root, "4.0.0"), None);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn validates_futureacademy_tools_if_present() {
        let p = Path::new(r"C:\futureacademy\tools");
        if p.exists() {
            let res = validate_toolchain(p);
            assert!(res.is_ready(), "missing: {:?}", res.missing);
        }
    }

    #[test]
    fn reports_missing_uploader_instead_of_accepting_cli_only() {
        let root = test_root("toolchain-incomplete");
        create_minimal_toolchain(&root);
        fs::remove_file(
            root.join("Arduino/packages/esp32/tools/esptool_py/4.9")
                .join(expected_binary("esptool")),
        )
        .unwrap();
        let result = validate_toolchain(&root);
        assert!(!result.is_ready());
        assert!(result.missing.iter().any(|item| item.contains("uploader")));
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn repairs_nested_tool_permissions() {
        use std::os::unix::fs::PermissionsExt;

        let root = test_root("tool-permissions");
        create_minimal_toolchain(&root);
        let esptool = root.join("Arduino/packages/esp32/tools/esptool_py/4.9/esptool");
        let cc1plus = root.join(
            "Arduino/packages/esp32/tools/esp-x32/2405/libexec/gcc/xtensa-esp-elf/13.2.0/cc1plus",
        );
        let ctags = root
            .join("Arduino/packages/builtin/tools/ctags/5.8-arduino11")
            .join(expected_binary("ctags"));
        let library_source = root.join("Arduino/libraries/Windify/Windify.cpp");
        write_file(&library_source);
        fs::set_permissions(&esptool, fs::Permissions::from_mode(0o644)).unwrap();
        fs::set_permissions(&cc1plus, fs::Permissions::from_mode(0o644)).unwrap();
        fs::set_permissions(&ctags, fs::Permissions::from_mode(0o644)).unwrap();
        fs::set_permissions(&library_source, fs::Permissions::from_mode(0o644)).unwrap();
        let repaired = repair_executable_permissions(&root).unwrap();
        assert!(repaired >= 3);
        assert_ne!(fs::metadata(esptool).unwrap().permissions().mode() & 0o111, 0);
        assert_ne!(fs::metadata(cc1plus).unwrap().permissions().mode() & 0o111, 0);
        assert_ne!(fs::metadata(ctags).unwrap().permissions().mode() & 0o111, 0);
        assert_eq!(
            fs::metadata(library_source).unwrap().permissions().mode() & 0o111,
            0
        );
        fs::remove_dir_all(root).unwrap();
    }
}
