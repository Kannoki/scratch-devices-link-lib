//! Arduino CLI compile + flash wrapper (also handles ESP32 via arduino-cli +
//! pre-erase via esptool). Port of `src/upload/arduino.js`.
//!
//! The `Arduino` type is one object with one responsibility - drive a sketch
//! through the Arduino CLI - but its methods fall into distinct concerns, so
//! each concern lives in its own file as an `impl Arduino` block:
//!
//! - [`sketch`]: payload parsing, source transforms, sketch files on disk.
//! - [`libraries`]: library discovery, sanitising and search roots.
//! - [`fqbn_build`]: FQBN options, partition table and build failure text.
//! - [`process`]: spawning the CLI and streaming its output live.
//! - [`flash`]: the upload path, port recovery and firmware flashing.
//!
//! Every one of those files sees the same private fields because they are
//! descendants of this module; nothing outside `upload` can.

mod flash;
mod fqbn_build;
mod libraries;
mod process;
mod sketch;

#[cfg(test)]
mod tests;

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::ansi;
use crate::paths::resolve_tool_binary;
use crate::devices::upload::{SendStd, UploadResult};

#[path = "../../../../../compile-server/src/job/worker/classic_hid.rs"]
mod classic_hid;

pub struct Arduino {
    peripheral_path: String,
    /// Whether the port is the ESP32-S3 native USB (OTG) interface, captured
    /// when flashing starts - the port is still enumerable then. Read after the
    /// post-flash reset, where the port may already be gone and a fresh VID
    /// lookup would come back empty.
    native_usb: Option<bool>,
    config: Value,
    arduino_path: PathBuf,
    src_kit_profile: bool,
    /// Root of the Arduino profile this build belongs to. For the SRC Kit
    /// this is its own isolated profile directory, for every other device it
    /// is the shared user-data Arduino directory.
    profile_dir: PathBuf,
    synced_libraries_path: PathBuf,
    firmware_dir: PathBuf,
    config_file_path: PathBuf,
    arduino_cli_path: PathBuf,
    code_folder_path: PathBuf,
    code_file_path: PathBuf,
    build_path: PathBuf,
    build_cache_path: PathBuf,
    fqbn: String,
    abort: Arc<AtomicBool>,
}

/// Map Rust target_os -> the Node `os.platform()` key used in `config.fqbn`.
fn node_platform_key() -> &'static str {
    if cfg!(target_os = "windows") {
        "win32"
    } else if cfg!(target_os = "macos") {
        "darwin"
    } else {
        "linux"
    }
}

impl Arduino {
    /// Constructor. Mirrors the JS constructor: derives all paths and resolves
    /// the platform fqbn. CLI environment is initialized once at app startup.
    pub fn new(
        peripheral_path: &str,
        mut config: Value,
        user_data_path: &Path,
        tools_path: &Path,
    ) -> Self {
        let arduino_path = tools_path.join("Arduino");
        let src_kit_profile = config.get("libraryProfile").and_then(Value::as_str)
            == Some(crate::paths::SRC_KIT_LIBRARY_PROFILE);
        let profile_dir = if src_kit_profile {
            crate::paths::src_kit_arduino_path(user_data_path)
        } else {
            user_data_path.join("arduino")
        };
        let synced_libraries_path = if src_kit_profile {
            profile_dir.join("libraries")
        } else {
            crate::paths::synced_libraries_path(user_data_path)
        };
        let firmware_dir = tools_path.join("..").join("firmwares").join("arduino");

        // Resolve per-platform fqbn object → string.
        let fqbn = match config.get("fqbn") {
            Some(Value::Object(map)) => map
                .get(node_platform_key())
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
            Some(Value::String(s)) => s.clone(),
            _ => String::new(),
        };
        // Resolve the short chip name before building paths or invoking Arduino CLI.
        let fqbn = match fqbn.as_str() {
            "esp32" => "esp32:esp32:esp32".to_owned(),
            _ => fqbn,
        };
        let fqbn = if src_kit_profile {
            classic_hid::normalize_src_kit_fqbn(&fqbn)
        } else {
            fqbn
        };
        // Write the resolved string back so the rest of the logic sees a string.
        if let Some(obj) = config.as_object_mut() {
            obj.insert("fqbn".to_string(), Value::String(fqbn.clone()));
        }

        // projectPathName = `${fqbn.replace(:→_)}_project`.split('_')[0..3].join('_')
        let project_path_name = {
            let replaced = format!("{}_project", fqbn.replace(':', "_"));
            replaced.split('_').take(3).collect::<Vec<_>>().join("_")
        };

        let project_file_path = if src_kit_profile {
            let port_key = Sha256::digest(peripheral_path.as_bytes());
            profile_dir.join(format!("{project_path_name}-{port_key:x}"))
        } else {
            profile_dir.join(&project_path_name)
        };
        let config_file_path = if src_kit_profile {
            project_file_path.join("arduino-cli.yaml")
        } else {
            profile_dir.join("arduino-cli.yaml")
        };
        let arduino_cli_path = resolve_tool_binary(tools_path, "Arduino/arduino-cli");
        let code_folder_path = project_file_path.join("code");
        let code_file_path = code_folder_path.join("code.ino");
        let build_path = project_file_path.join("build");
        let build_cache_path = project_file_path.join("buildCache");

        let me = Self {
            peripheral_path: peripheral_path.to_string(),
            native_usb: None,
            config,
            arduino_path,
            src_kit_profile,
            profile_dir,
            synced_libraries_path,
            firmware_dir,
            config_file_path,
            arduino_cli_path,
            code_folder_path,
            code_file_path,
            build_path,
            build_cache_path,
            fqbn,
            abort: Arc::new(AtomicBool::new(false)),
        };
        // Ensure config file exists and has valid directories
        if !src_kit_profile && !me.config_file_path.exists() {
            let _ = crate::toolchain::write_arduino_config(&me.config_file_path, &me.arduino_path);
        }
        let tools_cfg = me.arduino_path.join("arduino-cli.yaml");
        if !src_kit_profile && !tools_cfg.exists() {
            let _ = crate::toolchain::write_arduino_config(&tools_cfg, &me.arduino_path);
        }
        me
    }

    pub fn abort_flag(&self) -> Arc<AtomicBool> {
        self.abort.clone()
    }

    pub fn peripheral_path(&self) -> &str {
        &self.peripheral_path
    }

    /// Root of the Arduino profile this build belongs to.
    ///
    /// The SRC Kit keeps its own profile directory so its libraries and its
    /// build cache stay isolated from the other devices.
    pub fn profile_dir(&self) -> &Path {
        &self.profile_dir
    }

    /// Port of `abortUpload`. The session normally drives aborts through the
    /// shared abort flag returned by `abort_flag()`, but this mirrors the JS API.
    #[allow(dead_code)]
    pub fn abort_upload(&self) {
        self.abort.store(true, Ordering::Relaxed);
    }
    // ── build ────────────────────────────────────────────────────────────

    /// Port of `build(code)`. Resolves Success / Aborted, or Err(message).
    pub fn build(&self, code: &str, sendstd: &mut SendStd) -> Result<UploadResult, String> {
        let (sketch_main, payload_files, bundled_libraries) = Self::parse_upload_sketch_payload(code);
        let _library_lock = if self.src_kit_profile {
            let libraries = serde_json::to_value(&bundled_libraries)
                .map_err(|error| error.to_string())?;
            let libraries = libraries
                .as_object()
                .ok_or_else(|| "Invalid SRC Kit library bundle".to_string())?;
            Some(crate::library_sync::lock_libraries_for_compile(
                &self.synced_libraries_path,
                libraries,
            )?)
        } else {
            None
        };
        let classic_hid = if self.src_kit_profile {
            // The SRC Kit ships with the Classic HID SDK as its default
            // toolchain, so the profile is selected for every sketch, not
            // only for the ones that carry the legacy marker. That way the
            // DualShock 4 works out of the box.
            let profile_root = crate::paths::src_kit_classic_hid_profile_path(
                &self.profile_dir(),
            );
            let sketchbook = self.profile_dir().join("sketchbook");
            fs::create_dir_all(&sketchbook).map_err(|error| error.to_string())?;
            crate::toolchain::write_arduino_config_with_user_dir(
                &self.config_file_path,
                &self.arduino_path,
                &sketchbook,
            )?;
            // The profile lives in the SRC Kit's own profile directory. The
            // shared copy in the tools tree is the fallback for a machine
            // where the installer has not placed the profile yet.
            let roots = vec![
                profile_root.clone(),
                self.arduino_path.join("windify-classic-hid-3.1.3"),
            ];
            let profile = classic_hid::find_profile_at(&sketch_main, &self.fqbn, &roots)?;
            if profile.is_none() {
                return Err(format!(
                    "The SRC Kit needs the Windify ESP32 Classic HID SDK (Arduino ESP32 3.1.3). Install the profile at {}.",
                    profile_root.display()
                ));
            }
            profile
        } else {
            classic_hid::profile_for_sketch(
                &sketch_main,
                &self.fqbn,
                &self.arduino_path.join("windify-classic-hid-3.1.3"),
            )?
        };

        if !self.code_folder_path.exists() {
            fs::create_dir_all(&self.code_folder_path).map_err(|e| e.to_string())?;
        }

        let transformed = if self.src_kit_profile {
            sketch_main
        } else {
            crate::library_sync::cleanup_overlapping_libraries_in_paths(
                &self.synced_libraries_path,
                &self.arduino_path.join("libraries"),
            );
            self.sanitize_toolchain_libraries(sendstd);
            let discovered = self.discover_manual_library_paths();
            self.ensure_manual_library_compat_headers(&discovered, sendstd);
            self.sanitize_sketch_source(&self.apply_source_transforms(&sketch_main), sendstd)
        };
        let (main, marker_files) = Self::extract_windify_extra_sketch_files(&transformed);

        let mut extra_files = marker_files;
        for (k, v) in payload_files {
            extra_files.insert(k, v);
        }
        if main.contains("// WINDIFY_EXTRA_SKETCH_FILE:") {
            return Err(
                "Windify audio files were not extracted from the sketch. Restart WindyLink (npm run start in scratch-devices-link-lib) or update WindyLink.exe.".to_string(),
            );
        }
        let has_windify_audio = Self::has_windify_audio_clip_files(&extra_files);
        let has_at32_markers = main.contains("AT32_")
            || main
                .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                .any(|t| t.starts_with("at32"));

        self.cleanup_windify_audio_sketch_files();
        self.write_esp32_partition_table(has_windify_audio)?;
        for (file_name, body) in &extra_files {
            // safeName = basename(fileName); skip when it differs (path traversal guard).
            let safe = Path::new(file_name)
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("");
            if safe.is_empty() || safe != file_name {
                continue;
            }
            fs::write(self.code_folder_path.join(safe), body).map_err(|e| e.to_string())?;
            sendstd(&format!("Windify sketch file: {}\n", safe), None);
        }
        fs::write(&self.code_file_path, &main).map_err(|e| e.to_string())?;

        // ── Write bundled libraries (from {v:1, libraries} JSON payload) ──
        let mut bundled_libs_dir: Option<PathBuf> = None;
        if !self.src_kit_profile && !bundled_libraries.is_empty() {
            let libs_dir = self.code_folder_path.join("libraries");
            fs::create_dir_all(&libs_dir).map_err(|e| e.to_string())?;
            for (lib_name, files) in &bundled_libraries {
                let lib_dir = libs_dir.join(lib_name);
                fs::create_dir_all(&lib_dir).map_err(|e| e.to_string())?;
                for (file_path, content) in files {
                    // Use parent-joined path to preserve subdirectories (e.g. "src/Windify.h")
                    let target = lib_dir.join(file_path);
                    if let Some(parent) = target.parent() {
                        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
                    }
                    fs::write(&target, content).map_err(|e| e.to_string())?;
                    sendstd(
                        &format!("Bundled library: {}/{} <- {}\n", lib_name, file_path, lib_dir.display()),
                        None,
                    );
                }
            }
            bundled_libs_dir = Some(libs_dir.clone());
            sendstd(
                &format!(
                    "Bundled libraries written to: {}\n",
                    libs_dir.display()
                ),
                None,
            );
        }

        let compile_fqbn = self.build_compile_fqbn(has_windify_audio);
        let mut args: Vec<OsString> = vec![
            "compile".into(),
            "--fqbn".into(),
            compile_fqbn.into(),
            "--warnings=none".into(),
            "--verbose".into(),
            "--build-path".into(),
            self.build_path.as_os_str().to_owned(),
        ];
        if classic_hid.is_none() {
            args.extend([
                OsString::from("--build-cache-path"),
                self.build_cache_path.as_os_str().to_owned(),
            ]);
        }
        args.extend([
            "--config-file".into(),
            classic_hid
                .as_ref()
                .map_or(self.config_file_path.as_path(), |profile| {
                    profile.config.as_path()
                })
                .as_os_str()
                .to_owned(),
            self.code_folder_path.as_os_str().to_owned(),
        ]);
        if let Some(profile) = classic_hid {
            args.splice(3..3, [OsString::from("--build-property"), profile.sdk_property]);
        }

        // Inject libraries (matches JS splice(3, ...) order, reversed loop).
        let mut extra_libs: Vec<PathBuf> = self.build_compile_library_paths();

        // Bundled libraries from JSON payload take highest priority (insert at front).
        if let Some(ref libs_dir) = bundled_libs_dir {
            extra_libs.insert(0, libs_dir.clone());
            sendstd(
                &format!("Inject bundled library dir: {}\n", libs_dir.display()),
                None,
            );
        }

        if !self.src_kit_profile && has_at32_markers {
            if let Some(ws) = self.get_bundled_at32_ws2812b_library_path() {
                if !extra_libs.contains(&ws) {
                    extra_libs.insert(0, ws.clone());
                    sendstd(
                        &format!("Inject AT32 WS2812B library: {}\n", ws.display()),
                        None,
                    );
                }
            }
        }
        for lib in extra_libs.iter().rev() {
            args.splice(
                3..3,
                [
                    OsString::from("--libraries"),
                    lib.as_os_str().to_owned(),
                ],
            );
            sendstd(&format!("Inject library: {}\n", lib.display()), None);
        }

        // sketchIdx = index of code folder path (recompute after splices).
        let sketch_path = self.code_folder_path.as_os_str().to_owned();
        let sketch_idx = args
            .iter()
            .position(|arg| arg == &sketch_path)
            .unwrap_or(args.len());
        let flash_props = self.esp32_flash_build_properties(has_windify_audio, sendstd);
        if !flash_props.is_empty() {
            args.splice(
                sketch_idx..sketch_idx,
                flash_props.into_iter().map(OsString::from),
            );
        }

        if let Some(defines) = self
            .config
            .get("compilerDefines")
            .and_then(|v| v.as_array())
        {
            let flags: Vec<String> = defines
                .iter()
                .filter_map(|d| d.as_str())
                .map(|d| d.trim())
                .filter(|d| !d.is_empty())
                .map(|d| {
                    if d.starts_with("-D") {
                        d.to_string()
                    } else {
                        format!("-D{}", d)
                    }
                })
                .collect();
            if !flags.is_empty() {
                let sketch_idx = args
                    .iter()
                    .position(|a| *a == sketch_path)
                    .unwrap_or(args.len());
                args.splice(
                    sketch_idx..sketch_idx,
                    [
                        OsString::from("--build-property"),
                        OsString::from(format!(
                            "compiler.cpp.extra_flags={}",
                            flags.join(" ")
                        )),
                    ],
                );
            }
        }

        if !self.arduino_cli_path.exists() {
            return Err(format!(
                "arduino-cli not found: {}",
                self.arduino_cli_path.display()
            ));
        }

        sendstd("Start building...\n", None);
        let (mut code, mut build_log) = self.spawn_stream(&args, sendstd, true, "Building sketch")?;

        if code == Some(1) {
            if let Some(platform) = Self::missing_platform_target(&build_log, &self.fqbn) {
                sendstd(
                    &format!(
                        "{}[link] Detected missing platform '{}'. Automatically running cmd to install core...\n",
                        ansi::YELLOW_DARK,
                        platform
                    ),
                    None,
                );
                match self.install_missing_platform(&platform, sendstd) {
                    Ok(()) => {
                        sendstd(
                            &format!(
                                "{}[link] Platform '{}' installed successfully! Retrying build and flash...\n",
                                ansi::GREEN_DARK,
                                platform
                            ),
                            None,
                        );
                        sendstd("Start building (retry)...\n", None);
                        let (retry_code, retry_log) =
                            self.spawn_stream(&args, sendstd, true, "Building sketch (retry)")?;
                        code = retry_code;
                        build_log = retry_log;
                    }
                    Err(err) => {
                        sendstd(
                            &format!(
                                "{}[link] Failed to automatically install platform '{}': {}\n",
                                ansi::RED,
                                platform,
                                err
                            ),
                            None,
                        );
                    }
                }
            }
        }

        sendstd(&format!("{}\r\n", ansi::CLEAR), None);
        // A policy refusal can also arrive as captured output - the elevated
        // upload path runs through cmd.exe and redirects to a log - so check it
        // before the generic exit-code mapping turns it into "Build failed".
        if code != Some(0) {
            if let Some(hint) = crate::toolchain::app_control_hint(&build_log) {
                return Err(hint);
            }
        }
        match code {
            None => Ok(UploadResult::Aborted),
            Some(0) => Ok(UploadResult::Success),
            Some(1) => {
                if let Some(storage) = Self::sketch_storage_error(&build_log) {
                    Err(storage)
                } else {
                    Err(Self::build_failure_message(1, &build_log))
                }
            }
            Some(2) => Err("Sketch not found".to_string()),
            Some(3) => Err("Invalid (argument for) commandline optiond".to_string()),
            Some(4) => Err("Preference passed to --get-pref does not exist".to_string()),
            Some(5) => Err(
                "Arduino CLI network error (exit 5). The toolchain could not reach the \
                 package index. Check the internet connection and retry."
                    .to_string(),
            ),
            Some(6) => Err(
                "Arduino CLI core configuration error (exit 6). The toolchain installation \
                 is incomplete or corrupted. Reinstall the toolchain."
                    .to_string(),
            ),
            Some(7) => Err(
                "Arduino CLI configuration or inventory error (exit 7). The toolchain data \
                 directory is missing or not writable."
                    .to_string(),
            ),
            Some(8) => Err(
                "Arduino CLI could not listen on the requested TCP port (exit 8). \
                 Another process is probably using it."
                    .to_string(),
            ),
            Some(9) => Err("Arduino CLI received an invalid TCP port argument (exit 9).".to_string()),
            Some(10) => Err(
                "Arduino CLI could not initialize its inventory (exit 10). The toolchain data \
                 directory is misconfigured."
                    .to_string(),
            ),
            Some(11) => Err(
                "Arduino CLI is missing a required programmer argument (exit 11).".to_string()
            ),
            Some(other) => Err(Self::build_failure_message(other, &build_log)),
        }
    }

    /// Build a human-readable failure message for a non-zero `arduino-cli` exit code.
    ///
    /// The compiler diagnostics captured in `log` are far more useful than the
    /// bare exit code, so they are surfaced whenever one can be extracted.
    /// The literal string "Unknown error" is never emitted - an unexplained
    /// failure must still name its exit code and show the last log output.
    fn build_failure_message(code: i32, log: &str) -> String {
        let detail = Self::extract_build_error(log);
        match detail {
            Some(detail) => format!("Build failed (exit {code}): {detail}"),
            None => {
                let tail = Self::log_tail(log);
                if tail.is_empty() {
                    format!("Build failed with exit code {code}")
                } else {
                    format!("Build failed with exit code {code}: {tail}")
                }
            }
        }
    }

    /// Extract the most specific compiler diagnostic from a captured build log.
    ///
    /// Prefers hard compiler errors (`fatal error:`, `error:`, `undefined
    /// reference to`) over the CLI's generic wrapper (`Error during build:`),
    /// which usually only repeats the underlying exit status.
    fn extract_build_error(log: &str) -> Option<String> {
        const HARD_ERRORS: [&str; 4] = [
            "fatal error:",
            "undefined reference to",
            "error:",
            "Error during build:",
        ];
        let mut fallback: Option<String> = None;
        for line in log.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            for needle in HARD_ERRORS {
                if trimmed.contains(needle) {
                    if needle != "Error during build:" {
                        return Some(trimmed.to_string());
                    }
                    if fallback.is_none() {
                        fallback = Some(trimmed.to_string());
                    }
                }
            }
        }
        fallback
    }

    /// Last meaningful line of a captured log, used when no compiler error was
    /// recognised. Keeps the message short enough for a UI banner.
    fn log_tail(log: &str) -> String {
        log.lines()
            .rev()
            .map(|line| line.trim())
            .find(|line| !line.is_empty())
            .map(|line| {
                if line.chars().count() > 300 {
                    let truncated: String = line.chars().take(297).collect();
                    format!("{truncated}...")
                } else {
                    line.to_string()
                }
            })
            .unwrap_or_default()
    }
}

/// Initialize the Arduino CLI environment. Called once at app startup.
///
/// The config is serialized directly rather than invoking `arduino-cli config`
/// several times. This is deterministic across localized Windows installs and
/// correctly quotes spaces, drive letters, and Unicode user-directory names.
pub fn init_cli_environment(tools_path: &Path, user_data_path: &Path) {
    let arduino_path = tools_path.join("Arduino");
    let cli_path = resolve_tool_binary(tools_path, "Arduino/arduino-cli");
    if !cli_path.exists() {
        tracing::warn!("[link] arduino-cli not found: {}", cli_path.display());
        return;
    }
    let _ = std::fs::create_dir_all(user_data_path.join("arduino"));
    let cfg = user_data_path.join("arduino").join("arduino-cli.yaml");
    match crate::toolchain::write_arduino_config(&cfg, &arduino_path) {
        Ok(()) => tracing::info!(
            "[link] Arduino CLI config ready at {}",
            cfg.display()
        ),
        Err(error) => tracing::error!(
            "[link] failed to initialize Arduino CLI config: {error}"
        ),
    }
    let tools_cfg = arduino_path.join("arduino-cli.yaml");
    let _ = crate::toolchain::write_arduino_config(&tools_cfg, &arduino_path);
    crate::library_sync::cleanup_overlapping_libraries(tools_path, user_data_path);
}