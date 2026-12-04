//! Arduino CLI compile + flash wrapper (also handles ESP32 via arduino-cli +
//! pre-erase via esptool). Port of `src/upload/arduino.js`.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::ansi;
use crate::notification::Notification;
use crate::paths::resolve_tool_binary;
use crate::serial;
use crate::upload::limits::{
    ESP32_CLASSIC_FLASH_SIZE_MB, ESP32_DEFAULT_8MB_APP_BYTES, ESP32_DEFAULT_16MB_APP_BYTES,
    MAX_FLASH_PROGRAM_BYTES, WINDIFY_ESP32_16MB_APP_BYTES, WINDIFY_ESP32_16MB_PARTITIONS_CSV,
};
use crate::upload::{configure_killable, SendStd, UploadResult};

#[path = "../../../compile-server/src/job/worker/classic_hid.rs"]
mod classic_hid;

/// Map Rust target_os → the Node `os.platform()` key used in `config.fqbn`.
fn node_platform_key() -> &'static str {
    if cfg!(target_os = "windows") {
        "win32"
    } else if cfg!(target_os = "macos") {
        "darwin"
    } else {
        "linux"
    }
}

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

    // ── source transforms / parsing ──────────────────────────────────────

    fn is_esp32_target(&self) -> bool {
        self.fqbn.to_lowercase().starts_with("esp32:")
    }

    fn fqbn_has_16m_flash(&self) -> bool {
        self.fqbn.to_lowercase().contains("flashsize=16m")
    }

    /// True when the target is the ESP32 classic, so the classic partition
    /// scheme and the classic app size apply.
    fn is_esp32_classic_target(&self) -> bool {
        self.fqbn
            .split(':')
            .take(3)
            .eq(["esp32", "esp32", "esp32"])
    }

    /// Port of `_parseUploadSketchPayload`. Returns (main, extra_files, bundled_libraries).
    fn parse_upload_sketch_payload(
        raw: &str,
    ) -> (
        String,
        BTreeMap<String, String>,
        BTreeMap<String, BTreeMap<String, String>>,
    ) {
        let trimmed = raw.trim_start();
        if trimmed.starts_with('{') {
            if let Ok(parsed) = serde_json::from_str::<Value>(raw) {
                let is_v1 = parsed.get("v").and_then(|v| v.as_i64()) == Some(1);
                let main = parsed.get("main").and_then(|v| v.as_str());
                let files = parsed.get("files").and_then(|v| v.as_object());
                let libs = parsed.get("libraries").and_then(|v| v.as_object());
                if is_v1 {
                    if let Some(main) = main {
                        let mut extra = BTreeMap::new();
                        if let Some(files) = files {
                            for (k, v) in files {
                                if let Some(s) = v.as_str() {
                                    extra.insert(k.clone(), s.to_string());
                                }
                            }
                        }
                        let mut bundled = BTreeMap::new();
                        if let Some(libs) = libs {
                            for (lib_name, lib_files) in libs {
                                if let Some(obj) = lib_files.as_object() {
                                    let mut files = BTreeMap::new();
                                    for (fp, content) in obj {
                                        if let Some(s) = content.as_str() {
                                            files.insert(fp.clone(), s.to_string());
                                        }
                                    }
                                    if !files.is_empty() {
                                        bundled.insert(lib_name.clone(), files);
                                    }
                                }
                            }
                        }
                        return (main.to_string(), extra, bundled);
                    }
                }
            }
        }
        (raw.to_string(), BTreeMap::new(), BTreeMap::new())
    }

    /// Port of `_applySourceTransforms`.
    fn apply_source_transforms(&self, code: &str) -> String {
        let transforms = match self
            .config
            .get("sourceTransforms")
            .and_then(|v| v.as_array())
        {
            Some(t) => t,
            None => return code.to_string(),
        };
        let mut out = code.to_string();
        for t in transforms {
            if t.get("type").and_then(|v| v.as_str()) != Some("replace") {
                continue;
            }
            let find = t.get("find").and_then(|v| v.as_str());
            let replace = t.get("replace").and_then(|v| v.as_str());
            if let (Some(find), Some(replace)) = (find, replace) {
                out = out.replace(find, replace);
            }
        }
        out
    }

    /// Port of `_extractWindifyExtraSketchFiles`.
    fn extract_windify_extra_sketch_files(code: &str) -> (String, BTreeMap<String, String>) {
        const START_PREFIX: &str = "// WINDIFY_EXTRA_SKETCH_FILE:";
        const END_MARKER: &str = "// END_WINDIFY_EXTRA_SKETCH_FILE";
        let mut extra = BTreeMap::new();
        if code.is_empty() {
            return (code.to_string(), extra);
        }
        let lines: Vec<&str> = code.split('\n').map(|l| l.trim_end_matches('\r')).collect();
        let mut main_lines: Vec<String> = Vec::new();
        let mut i = 0;
        while i < lines.len() {
            let line = lines[i];
            if let Some(rest) = line.strip_prefix(START_PREFIX) {
                let file_name = rest.trim().to_string();
                let mut body = Vec::new();
                i += 1;
                while i < lines.len() && lines[i] != END_MARKER {
                    body.push(lines[i].to_string());
                    i += 1;
                }
                if i < lines.len() {
                    i += 1;
                }
                if !file_name.is_empty() {
                    extra.insert(file_name, format!("{}\n", body.join("\n")));
                }
                continue;
            }
            main_lines.push(line.to_string());
            i += 1;
        }
        (main_lines.join("\n"), extra)
    }

    fn has_windify_audio_clip_files(extra: &BTreeMap<String, String>) -> bool {
        extra
            .keys()
            .any(|n| n.starts_with("windify_audio_clip_") && n.ends_with(".cpp"))
    }

    /// Port of `_sanitizeSketchSource` (the 6+ digit numeric prefix strip + the
    /// Adafruit_AHTX0 missing-include strip).
    fn sanitize_sketch_source(&self, code: &str, sendstd: &mut SendStd) -> String {
        if code.is_empty() {
            return code.to_string();
        }
        let mut out = String::with_capacity(code.len());
        let directives = [
            "include", "define", "if", "ifdef", "ifndef", "elif", "else", "endif", "pragma",
        ];
        for line in code.split_inclusive('\n') {
            let raw = line;
            let trimmed = raw.trim_start();
            // detect: <6+ digits> optional ws then #directive
            let bytes = trimmed.as_bytes();
            let mut digit_count = 0;
            while digit_count < bytes.len() && bytes[digit_count].is_ascii_digit() {
                digit_count += 1;
            }
            if digit_count >= 6 {
                let after = trimmed[digit_count..].trim_start();
                if after.starts_with('#')
                    && directives
                        .iter()
                        .any(|d| after[1..].trim_start().starts_with(d))
                {
                    let leading_ws = &raw[..raw.len() - trimmed.len()];
                    sendstd(
                        &format!(
                            "{}[build] sanitized corrupted preprocessor line: {}\n",
                            ansi::YELLOW_DARK,
                            raw.trim()
                        ),
                        None,
                    );
                    out.push_str(leading_ws);
                    out.push_str(after);
                    continue;
                }
            }
            out.push_str(raw);
        }

        if out.contains("#include <Adafruit_AHTX0.h>")
            && !self.has_header_in_known_libraries("Adafruit_AHTX0.h")
        {
            let mut filtered = String::with_capacity(out.len());
            for line in out.split_inclusive('\n') {
                let t = line.trim_start();
                if t.starts_with("#include <Adafruit_AHTX0.h>") {
                    continue;
                }
                filtered.push_str(line);
            }
            out = filtered;
            sendstd(
                &format!(
                    "{}[build] strip missing include: <Adafruit_AHTX0.h> (library not found)\n",
                    ansi::YELLOW_DARK
                ),
                None,
            );
        }
        out
    }

    fn library_has_header(lib_dir: &Path, header: &str) -> bool {
        lib_dir.join(header).exists()
            || lib_dir.join("src").join(header).exists()
            || lib_dir.join("include").join(header).exists()
    }

    fn has_header_in_known_libraries(&self, header: &str) -> bool {
        for libs_root in [
            &self.synced_libraries_path,
            &self.arduino_path.join("libraries"),
        ] {
            if let Ok(entries) = fs::read_dir(libs_root) {
                for e in entries.filter_map(|e| e.ok()) {
                    let p = e.path();
                    if p.is_dir() && Self::library_has_header(&p, header) {
                        return true;
                    }
                }
            }
        }
        false
    }

    /// Port of `_discoverManualLibraryPaths` + `_isArduinoLibraryDir`.
    fn discover_manual_library_paths(&self) -> Vec<PathBuf> {
        let mut out = Vec::new();
        for libs_root in [
            &self.synced_libraries_path,
            &self.arduino_path.join("libraries"),
        ] {
            if let Ok(entries) = fs::read_dir(libs_root) {
                for e in entries.filter_map(|e| e.ok()) {
                    let p = e.path();
                    if p.is_dir() && Self::is_arduino_library_dir(&p) {
                        out.push(p);
                    }
                }
            }
        }
        out.sort();
        out
    }

    fn dir_has_header_or_source(dir: &Path) -> bool {
        if let Ok(entries) = fs::read_dir(dir) {
            for e in entries.filter_map(|e| e.ok()) {
                if let Some(name) = e.file_name().to_str() {
                    if Self::is_source_header(name) {
                        return true;
                    }
                }
            }
        }
        false
    }

    fn is_source_header(name: &str) -> bool {
        let lower = name.to_lowercase();
        [".h", ".hpp", ".hh", ".c", ".cc", ".cpp", ".cxx"]
            .iter()
            .any(|ext| lower.ends_with(ext))
    }

    /// True when the directory contains a C/C++ *header* file.
    ///
    /// Only headers count: the Arduino CLI library loader resolves a library
    /// by its headers, so a directory holding just `.cpp` sources (e.g. the
    /// `ESP_Scan` PlatformIO project) is not a usable library.
    fn dir_has_header(dir: &Path) -> bool {
        let Ok(entries) = fs::read_dir(dir) else {
            return false;
        };
        for e in entries.filter_map(|e| e.ok()) {
            if !e.path().is_file() {
                continue;
            }
            if let Some(name) = e.file_name().to_str() {
                let lower = name.to_lowercase();
                if [".h", ".hpp", ".hh"].iter().any(|ext| lower.ends_with(ext)) {
                    return true;
                }
            }
        }
        false
    }

    fn is_arduino_library_dir(dir: &Path) -> bool {
        if dir.join("library.properties").exists() {
            return true;
        }
        if Self::dir_has_header_or_source(&dir.join("src"))
            || Self::dir_has_header_or_source(&dir.join("include"))
        {
            return true;
        }
        Self::dir_has_header_or_source(dir)
    }

    /// True when the directory contains no files at all (only empty
    /// sub-directories). Such a directory is a leftover stub from a partially
    /// failed removal and is rejected by the Arduino CLI library loader.
    fn is_empty_library_stub(dir: &Path) -> bool {
        let Ok(entries) = fs::read_dir(dir) else {
            return false;
        };
        for entry in entries.filter_map(|e| e.ok()) {
            let path = entry.path();
            if path.is_file() {
                return false;
            }
            if path.is_dir() && !Self::is_empty_library_stub(&path) {
                return false;
            }
        }
        true
    }

    /// Write a minimal `library.properties` so the Arduino CLI adopts the
    /// recursive (1.5) layout and resolves headers from `src/`.
    ///
    /// Without this file the CLI falls back to `makeLegacyLibrary`, whose
    /// `containsHeaderFile()` only inspects the library root - so a PlatformIO
    /// project that keeps its headers in `src/` is rejected with
    /// `invalid library: no header files found`.
    fn write_minimal_library_properties(dir: &Path, name: &str) -> Result<(), String> {
        let props = format!(
            "name={name}\n\
             version=1.0.0\n\
             author=Windify\n\
             maintainer=Windify <support@windify.vn>\n\
             sentence=AT32 accessory library bundled with the Windify toolchain\n\
             paragraph=Auto-generated so the Arduino CLI can resolve this library\n\
             category=Device Control\n\
             architectures=*\n"
        );
        fs::write(dir.join("library.properties"), props)
            .map_err(|error| format!("write library.properties for {name}: {error}"))
    }

    /// True when the directory is a PlatformIO *firmware* project rather than
    /// an Arduino library.
    ///
    /// The toolchain archive ships the AT32 accessory firmware projects
    /// (`Button`, `DS18B20`, `Led_Control`, `Motor`, `PIR`, `WS2812B`,
    /// `ESP_Scan`). They are PlatformIO projects for the AT32 chip: they carry
    /// a `platformio.ini` and a `src/main.c` (or `main.cpp`) holding a
    /// bare-metal `int main(void)` entry point that drives the AT32 directly.
    ///
    /// They must never be treated as Arduino libraries. The Arduino CLI
    /// compiles every source file of a used library, so promoting one of these
    /// directories to a 1.5 library would pull the AT32 firmware into the
    /// ESP32 sketch and fail with `fatal error: at32l021.h: No such file or
    /// directory` - or with a duplicate `main` symbol.
    fn is_platformio_firmware_project(dir: &Path) -> bool {
        if !dir.join("platformio.ini").exists() {
            return false;
        }
        let src = dir.join("src");
        src.join("main.c").exists()
            || src.join("main.cpp").exists()
            || src.join("main.cc").exists()
    }

    /// Sanitize the toolchain library directory so the Arduino CLI can load
    /// every library it scans.
    ///
    /// The shipped toolchain contains PlatformIO AT32 accessory projects
    /// (`Button`, `DS18B20`, `Led_Control`, `Motor`, `PIR`, `WS2812B`,
    /// `ESP_Scan`) that have no `library.properties`. Each of them makes the
    /// CLI emit `invalid library: no header files found` on every compile.
    ///
    /// Four cases are handled:
    /// - a valid library (has `library.properties`) is left untouched;
    /// - an empty leftover stub (a partially failed removal) is removed;
    /// - a PlatformIO firmware project is quarantined - it is not an Arduino
    ///   library and must not be compiled into an ESP32 sketch;
    /// - any other directory that holds headers under `src/`/`include/` gets a
    ///   minimal `library.properties` so it resolves as a 1.5 library.
    ///
    /// A directory with no header at all is quarantined as well, so the CLI
    /// stops scanning it.
    ///
    /// Every operation is best-effort: a failure is logged and the build
    /// continues, because a library the user did not reference must never
    /// break an upload.
    fn sanitize_toolchain_libraries(&self, sendstd: &mut SendStd) {
        let libs_root = self.arduino_path.join("libraries");
        let Ok(entries) = fs::read_dir(&libs_root) else {
            return;
        };
        for entry in entries.filter_map(|e| e.ok()) {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if name.starts_with('.') {
                continue;
            }

            // Already a valid 1.5 library - nothing to do.
            if path.join("library.properties").exists() {
                continue;
            }

            // Empty leftover stub from a partially failed removal.
            if Self::is_empty_library_stub(&path) {
                match fs::remove_dir_all(&path) {
                    Ok(()) => {
                        sendstd(
                            &format!(
                                "{}[build] Removed empty library stub: {}\n",
                                ansi::YELLOW_DARK,
                                path.display()
                            ),
                            None,
                        );
                    }
                    Err(error) => tracing::warn!(
                        "[build] could not remove empty library stub {}: {error}",
                        path.display()
                    ),
                }
                continue;
            }

            // PlatformIO firmware project: not an Arduino library. Quarantine it
            // so the CLI stops scanning it and never compiles the AT32
            // firmware into the ESP32 sketch.
            if Self::is_platformio_firmware_project(&path) {
                self.quarantine_library(&path, sendstd);
                continue;
            }

            // Headers only under src/ or include/ -> make it a 1.5 library.
            // A root-level header already satisfies the legacy 1.0 loader, so
            // those directories are left untouched.
            let has_root_header = Self::dir_has_header(&path);
            let has_src_header = Self::dir_has_header(&path.join("src"));
            let has_include_header = Self::dir_has_header(&path.join("include"));
            if !has_root_header && (has_src_header || has_include_header) {
                match Self::write_minimal_library_properties(&path, name) {
                    Ok(()) => {
                        sendstd(
                            &format!(
                                "{}[build] Generated library.properties for: {}\n",
                                ansi::YELLOW_DARK,
                                path.display()
                            ),
                            None,
                        );
                    }
                    Err(error) => {
                        tracing::warn!("[build] {error}");
                    }
                }
                continue;
            }

            // No header anywhere -> not an Arduino library, quarantine it so
            // the CLI stops scanning it.
            self.quarantine_library(&path, sendstd);
        }
    }

    /// Move a library directory out of the Arduino CLI's library scan root.
    ///
    /// The Arduino CLI scans *every* directory under a `--libraries` root, and
    /// it does not care about the name: renaming `Button` to `Button.disabled`
    /// still produces `invalid library: no header files found`. The only way
    /// to stop the CLI from loading a directory is to move it out of the scan
    /// root, so the directory is relocated to `libraries-disabled/` next to it.
    fn quarantine_library(&self, path: &Path, sendstd: &mut SendStd) {
        let libs_root = self.arduino_path.join("libraries");
        let disabled_root = self.arduino_path.join("libraries-disabled");
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            return;
        };
        let target = disabled_root.join(name);
        if fs::create_dir_all(&disabled_root).is_err() {
            tracing::warn!(
                "[build] could not create quarantine directory {}",
                disabled_root.display()
            );
            return;
        }
        // A previous quarantine may already exist - replace it.
        if target.exists() {
            let _ = fs::remove_dir_all(&target);
        }
        match fs::rename(path, &target) {
            Ok(()) => {
                sendstd(
                    &format!(
                        "{}[build] Disabled non-Arduino library: {}\n",
                        ansi::YELLOW_DARK,
                        path.display()
                    ),
                    None,
                );
            }
            Err(error) => {
                tracing::warn!(
                    "[build] could not disable non-Arduino library {}: {error}",
                    path.display()
                );
            }
        }
        let _ = libs_root;
    }

    /// Port of `_ensureManualLibraryCompatHeaders`.
    fn ensure_manual_library_compat_headers(&self, lib_dirs: &[PathBuf], sendstd: &mut SendStd) {
        for dir in lib_dirs {
            let lib_name = match dir.file_name().and_then(|n| n.to_str()) {
                Some(n) if !n.is_empty() => n.to_string(),
                _ => continue,
            };
            let expected = format!("{}.h", lib_name);
            let src_header = dir.join("src").join(&expected);
            let include_header = dir.join("include").join(&expected);
            let root_header = dir.join(&expected);
            if src_header.exists() || include_header.exists() || root_header.exists() {
                continue;
            }
            let fallback = dir.join("include").join("wk_i2c.h");
            if !fallback.exists() {
                continue;
            }
            let src_dir = dir.join("src");
            if !src_dir.exists() && fs::create_dir_all(&src_dir).is_err() {
                continue;
            }
            let guard = format!(
                "__{}_H__",
                lib_name
                    .chars()
                    .map(|c| if c.is_ascii_alphanumeric() {
                        c.to_ascii_uppercase()
                    } else {
                        '_'
                    })
                    .collect::<String>()
            );
            let shim = format!(
                "/* Auto-generated compatibility header for Arduino resolver. */\n#ifndef {g}\n#define {g}\n#include \"../include/wk_i2c.h\"\n#endif\n",
                g = guard
            );
            if fs::write(&src_header, shim).is_ok() {
                sendstd(
                    &format!(
                        "{}[build] Generated compat header: {}\n",
                        ansi::YELLOW_DARK,
                        src_header.display()
                    ),
                    None,
                );
            }
        }
    }

    /// Return Arduino library *search roots* (ordered, deduped, existing only).
    ///
    /// `arduino-cli --libraries` expects a directory containing libraries, not
    /// one flag per individual library. Passing every library separately makes
    /// the CLI recursively misclassify `examples/`, `assets/`, and `docs/` as
    /// libraries, creates a very long Windows command line, and amplifies path
    /// encoding problems. Normalize configured individual libraries to their
    /// parent search root as well.
    fn build_compile_library_paths(&self) -> Vec<PathBuf> {
        let mut ordered = Vec::new();
        let mut seen = std::collections::HashSet::new();
        let add = |p: &Path,
                   ordered: &mut Vec<PathBuf>,
                   seen: &mut std::collections::HashSet<PathBuf>| {
            if !p.exists() {
                return;
            }
            let abs = if p.is_absolute() {
                p.to_path_buf()
            } else {
                std::env::current_dir()
                    .map(|c| c.join(p))
                    .unwrap_or_else(|_| p.to_path_buf())
            };
            if seen.insert(abs.clone()) {
                ordered.push(abs);
            }
        };
        let add_search_root =
            |path: &Path,
             ordered: &mut Vec<PathBuf>,
             seen: &mut std::collections::HashSet<PathBuf>| {
                let root = if Self::is_arduino_library_dir(path) {
                    path.parent().unwrap_or(path)
                } else {
                    path
                };
                add(root, ordered, seen);
            };

        // Web-synced libraries are intentional project inputs and override the
        // versions bundled in the downloaded toolchain.
        add(&self.synced_libraries_path, &mut ordered, &mut seen);
        if self.src_kit_profile {
            return ordered;
        }
        add(&self.arduino_path.join("libraries"), &mut ordered, &mut seen);
        if let Some(arr) = self.config.get("libraryOrder").and_then(|v| v.as_array()) {
            for v in arr {
                if let Some(s) = v.as_str() {
                    add_search_root(Path::new(s), &mut ordered, &mut seen);
                }
            }
        }
        if let Some(arr) = self.config.get("library").and_then(|v| v.as_array()) {
            for v in arr {
                if let Some(s) = v.as_str() {
                    add_search_root(Path::new(s), &mut ordered, &mut seen);
                }
            }
        }
        ordered
    }

    // ── fqbn option helpers (port of _withFqbnOption / _build16MCustomFqbn) ──

    fn with_fqbn_option(fqbn: &str, key: &str, value: &str) -> String {
        if fqbn.is_empty() {
            return fqbn.to_string();
        }
        let option = format!("{}={}", key, value);
        // Replace existing key=... (case-insensitive, stop at , or :)
        let lower = fqbn.to_lowercase();
        let key_lower = format!("{}=", key.to_lowercase());
        if let Some(pos) = lower.find(&key_lower) {
            let val_start = pos + key_lower.len();
            let mut val_end = val_start;
            let bytes = fqbn.as_bytes();
            while val_end < bytes.len() && bytes[val_end] != b',' && bytes[val_end] != b':' {
                val_end += 1;
            }
            let mut s = String::new();
            s.push_str(&fqbn[..pos]);
            s.push_str(&option);
            s.push_str(&fqbn[val_end..]);
            return s;
        }
        if fqbn.contains(':') && fqbn.split(':').count() >= 4 {
            format!("{},{}", fqbn, option)
        } else {
            format!("{}:{}", fqbn, option)
        }
    }

    fn build_16m_custom_fqbn(&self) -> String {
        let mut f = self.fqbn.clone();
        f = Self::with_fqbn_option(&f, "FlashSize", "16M");
        f = Self::with_fqbn_option(&f, "PartitionScheme", "custom");
        f
    }

    /// Port of `_buildCompileFqbn`.
    ///
    /// The 16 MB path of the ESP32-S3 kit stays as it is. The SRC Kit runs on
    /// the ESP32 classic with 8 MB of flash, so its compile fqbn carries the
    /// default_8MB partition scheme and never the 16 MB one.
    fn build_compile_fqbn(&self, has_windify_audio: bool) -> String {
        if !self.is_esp32_target() {
            return self.fqbn.clone();
        }
        if self.is_esp32_classic_target() && !has_windify_audio {
            // The classic board keeps its own flash size and uses the
            // default_8MB partition scheme of the Arduino core.
            let mut f = self.fqbn.clone();
            f = Self::with_fqbn_option(&f, "FlashSize", &format!("{ESP32_CLASSIC_FLASH_SIZE_MB}M"));
            f = Self::with_fqbn_option(&f, "PartitionScheme", "default_8MB");
            return f;
        }
        if !has_windify_audio && !self.fqbn_has_16m_flash() {
            return self.fqbn.clone();
        }
        if has_windify_audio {
            return self.build_16m_custom_fqbn();
        }
        self.fqbn.clone()
    }

    /// Port of `_writeEsp32PartitionTable`.
    fn write_esp32_partition_table(&self, has_windify_audio: bool) -> Result<(), String> {
        let partition_path = self.code_folder_path.join("partitions.csv");
        if !self.is_esp32_target() || (!has_windify_audio && !self.fqbn_has_16m_flash()) {
            if partition_path.exists() {
                let _ = fs::remove_file(&partition_path);
            }
            return Ok(());
        }
        if has_windify_audio {
            fs::write(&partition_path, WINDIFY_ESP32_16MB_PARTITIONS_CSV)
                .map_err(|e| e.to_string())?;
            return Ok(());
        }
        if partition_path.exists() {
            let _ = fs::remove_file(&partition_path);
        }
        Ok(())
    }

    /// Build flash build-properties for ESP32 16M (returns the args to insert
    /// before the sketch path). Port of `_appendEsp32FlashBuildProperties`.
    ///
    /// The ESP32 classic board of the SRC Kit gets the default_8MB partition
    /// scheme and the matching app size. The ESP32-S3 kit keeps the 16 MB
    /// path.
    fn esp32_flash_build_properties(
        &self,
        has_windify_audio: bool,
        sendstd: &mut SendStd,
    ) -> Vec<String> {
        if !self.is_esp32_target() {
            return Vec::new();
        }
        if self.is_esp32_classic_target() && !has_windify_audio {
            sendstd(
                &format!(
                    "{}[build] Using 8 MB flash partition table (3.19 MB APP).\n",
                    ansi::YELLOW_DARK
                ),
                None,
            );
            return vec![
                "--build-property".into(),
                "build.partitions=default_8MB".into(),
                "--build-property".into(),
                format!("upload.maximum_size={}", ESP32_DEFAULT_8MB_APP_BYTES),
            ];
        }
        if !has_windify_audio && !self.fqbn_has_16m_flash() {
            return Vec::new();
        }
        if has_windify_audio {
            return vec![
                "--build-property".into(),
                format!("upload.maximum_size={}", WINDIFY_ESP32_16MB_APP_BYTES),
            ];
        }
        sendstd(
            &format!(
                "{}[build] Using 16 MB flash partition table (6.25 MB APP).\n",
                ansi::YELLOW_DARK
            ),
            None,
        );
        vec![
            "--build-property".into(),
            "build.partitions=default_16MB".into(),
            "--build-property".into(),
            format!("upload.maximum_size={}", ESP32_DEFAULT_16MB_APP_BYTES),
        ]
    }

    fn cleanup_windify_audio_sketch_files(&self) {
        let dirs = [
            self.code_folder_path.clone(),
            self.build_path.join("sketch"),
        ];
        for dir in dirs {
            if let Ok(entries) = fs::read_dir(&dir) {
                for e in entries.filter_map(|e| e.ok()) {
                    if let Some(name) = e.file_name().to_str() {
                        if Self::is_windify_audio_clip_sketch_file(name) {
                            let _ = fs::remove_file(e.path());
                        }
                    }
                }
            }
        }
    }

    fn is_windify_audio_clip_sketch_file(name: &str) -> bool {
        name.starts_with("windify_audio_clip_")
            && (name.ends_with(".cpp")
                || name.ends_with(".c")
                || name.ends_with(".h")
                || name.ends_with(".cpp.d")
                || name.ends_with(".c.d"))
    }

    fn get_bundled_at32_ws2812b_library_path(&self) -> Option<PathBuf> {
        let p_synced = self.synced_libraries_path.join("WS2812B");
        if p_synced.exists() {
            return p_synced.parent().map(Path::to_path_buf);
        }
        let p = self.arduino_path.join("libraries").join("WS2812B");
        if p.exists() {
            p.parent().map(Path::to_path_buf)
        } else {
            None
        }
    }

    fn flash_progress_from_text(text: &str) -> Option<f64> {
        // last NN% token
        let mut last: Option<i64> = None;
        let bytes = text.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'%' {
                // walk back over optional whitespace then digits
                let mut j = i;
                while j > 0 && (bytes[j - 1] == b' ') {
                    j -= 1;
                }
                let mut k = j;
                while k > 0 && bytes[k - 1].is_ascii_digit() {
                    k -= 1;
                }
                if k < j {
                    if let Ok(n) = text[k..j].parse::<i64>() {
                        last = Some(n);
                    }
                }
            }
            i += 1;
        }
        last.map(|n| (n as f64 / 100.0).clamp(0.0, 1.0))
    }

    fn sketch_storage_error(log_text: &str) -> Option<String> {
        // Sketch uses (\d+) bytes (..%) of program storage space. Maximum is (\d+) bytes
        let marker = "Sketch uses ";
        let idx = log_text.find(marker)?;
        let after = &log_text[idx + marker.len()..];
        let used_str: String = after.chars().take_while(|c| c.is_ascii_digit()).collect();
        let used: u64 = used_str.parse().ok()?;
        let max_marker = "Maximum is ";
        let midx = after.find(max_marker)?;
        let mafter = &after[midx + max_marker.len()..];
        let max_str: String = mafter.chars().take_while(|c| c.is_ascii_digit()).collect();
        let max: u64 = max_str.parse().ok()?;
        if used <= max {
            return None;
        }
        let used_mb = used as f64 / (1024.0 * 1024.0);
        let max_mb = max as f64 / (1024.0 * 1024.0);
        let flash_mb = MAX_FLASH_PROGRAM_BYTES / (1024 * 1024);
        Some(format!(
            "Sketch uses {:.2} MB of program storage; partition allows {:.2} MB ({} MB flash). Use a shorter or smaller audio file.",
            used_mb, max_mb, flash_mb
        ))
    }

    pub fn missing_platform_target(log_text: &str, fqbn: &str) -> Option<String> {
        // 1. Error during build: Platform '<platform>' not found: platform not installed
        let marker = "Platform '";
        if let Some(start) = log_text.find(marker) {
            let remainder = &log_text[start + marker.len()..];
            if let Some(end) = remainder.find('\'') {
                let platform = &remainder[..end];
                if !platform.is_empty() {
                    return Some(platform.to_string());
                }
            }
        }
        // 2. Try running `arduino-cli.exe core install <platform>`
        let cmd_marker = "core install ";
        if let Some(start) = log_text.find(cmd_marker) {
            let remainder = &log_text[start + cmd_marker.len()..];
            let platform: String = remainder
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == ':' || *c == '_' || *c == '-')
                .collect();
            if !platform.is_empty() && platform.contains(':') {
                return Some(platform);
            }
        }
        // 3. Fallback: if log says platform not installed, extract vendor:arch from fqbn
        if log_text.to_lowercase().contains("platform not installed") {
            let parts: Vec<&str> = fqbn.split(':').collect();
            if parts.len() >= 2 && !parts[0].is_empty() && !parts[1].is_empty() {
                return Some(format!("{}:{}", parts[0], parts[1]));
            }
        }
        None
    }

    fn install_missing_platform(
        &self,
        platform: &str,
        sendstd: &mut SendStd,
    ) -> Result<(), String> {
        // Ensure config file paths are correct in both places
        if !self.src_kit_profile {
            let _ = crate::toolchain::write_arduino_config(&self.config_file_path, &self.arduino_path);
            let tools_cfg = self.arduino_path.join("arduino-cli.yaml");
            let _ = crate::toolchain::write_arduino_config(&tools_cfg, &self.arduino_path);
        }

        sendstd(
            &format!(
                "{}[link] Running: arduino-cli core update-index\n",
                ansi::YELLOW_DARK
            ),
            None,
        );
        let update_args = [
            OsString::from("core"),
            OsString::from("update-index"),
            OsString::from("--config-file"),
            self.config_file_path.as_os_str().to_owned(),
        ];
        let _ = self.spawn_stream(&update_args, sendstd, false, "Updating core index");

        sendstd(
            &format!(
                "{}[link] Running: arduino-cli core install {}\n",
                ansi::YELLOW_DARK,
                platform
            ),
            None,
        );
        let install_args = [
            OsString::from("core"),
            OsString::from("install"),
            OsString::from(platform),
            OsString::from("--config-file"),
            self.config_file_path.as_os_str().to_owned(),
        ];
        let (code, _log) = self.spawn_stream(&install_args, sendstd, false, "Installing platform")?;
        match code {
            Some(0) => Ok(()),
            None => Err("Platform installation aborted".to_string()),
            Some(c) => Err(format!("Platform installation failed with exit code {}", c)),
        }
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

    /// Spawn arduino-cli, stream stdout/stderr through sendstd with progress and
    /// abort handling. Returns (exit_code, captured_log_tail).
    ///
    /// `progress_label` drives a `Notification` (indicatif spinner) — the same
    /// percentage that is reported via `sendstd(_, Some(fraction))` is also
    /// surfaced on the bar.
    fn spawn_stream(
        &self,
        args: &[OsString],
        sendstd: &mut SendStd,
        color_build: bool,
        progress_label: &str,
    ) -> Result<(Option<i32>, String), String> {
        self.spawn_program(&self.arduino_cli_path, args, sendstd, color_build, progress_label)
    }

    /// Same as [`Arduino::spawn_stream`], but for an arbitrary program.
    ///
    /// Split out so the streaming behaviour can be exercised with a stand-in
    /// executable (see `spawn_stream_forwards_output_before_the_child_exits`).
    fn spawn_program(
        &self,
        program: &Path,
        args: &[OsString],
        sendstd: &mut SendStd,
        color_build: bool,
        progress_label: &str,
    ) -> Result<(Option<i32>, String), String> {
        let mut cmd = std::process::Command::new(program);
        cmd.args(args);
        if self.src_kit_profile && program == self.arduino_cli_path {
            cmd.env_remove("ARDUINO_DIRECTORIES_USER")
                .env_remove("ARDUINO_DIRECTORIES_DATA")
                .env_remove("ARDUINO_DIRECTORIES_DOWNLOADS");
        }
        if let Some(parent) = program.parent() {
            cmd.current_dir(parent);
        }
        cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
        configure_killable(&mut cmd);

        let mut child = cmd
            .spawn()
            .map_err(|e| crate::toolchain::launch_failure_message(program, &e))?;

        let abort = self.abort.clone();
        let pid = child.id();
        let done = Arc::new(AtomicBool::new(false));
        let done2 = done.clone();
        // The watcher owns its own handle so the main loop can keep polling the
        // abort flag below.
        let abort_for_watcher = abort.clone();
        let watcher = std::thread::spawn(move || loop {
            if done2.load(Ordering::Relaxed) {
                break;
            }
            if abort_for_watcher.load(Ordering::Relaxed) {
                #[cfg(windows)]
                {
                    let mut cmd = std::process::Command::new("taskkill");
                    cmd.args(["/pid", &pid.to_string(), "/f", "/t"]);
                    configure_killable(&mut cmd);
                    let _ = cmd.status();
                }
                #[cfg(unix)]
                unsafe {
                    libc::kill(-(pid as i32), libc::SIGTERM);
                }
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        });

        // indicatif spinner on stderr; carries the current percentage.
        let notif = Notification::spinner(progress_label);

        // Drain stdout and stderr concurrently, and forward every line to the
        // client *as soon as it arrives*.
        //
        // Two requirements have to hold at the same time:
        //
        // 1. No pipe deadlock. Reading stdout to EOF before touching stderr
        //    deadlocks whenever the child writes more than the pipe buffer
        //    (~64 KB) to stderr while stdout is still open: the child blocks
        //    on stderr, the parent blocks on stdout, and the process is
        //    eventually killed with a bogus exit code. Each pipe therefore gets
        //    its own reader thread.
        //
        // 2. Real-time streaming. The reader threads must not buffer the whole
        //    output until the child exits. An ESP32-S3 compile takes minutes,
        //    so a buffered implementation leaves the GUI with a silent spinner
        //    for the entire build and the user sees no output at all - it
        //    looks exactly like `arduino-cli` failed to start.
        //
        // Both pipes feed a single channel; the main thread pops lines from
        // it and streams them out. The channel is unbounded, so a slow
        // consumer never blocks the reader threads (which would re-introduce
        // the pipe deadlock).
        let (tx, rx) = mpsc::channel::<(bool, String)>();

        let stdout = child.stdout.take();
        let stderr = child.stderr.take();

        let stdout_handle = stdout.map(|out| {
            let tx = tx.clone();
            std::thread::spawn(move || {
                Self::pump_pipe(out, false, &tx);
            })
        });
        let stderr_handle = stderr.map(|err| {
            let tx = tx.clone();
            std::thread::spawn(move || {
                Self::pump_pipe(err, true, &tx);
            })
        });
        // Drop the parent handle so the channel closes once both readers are
        // done - that is the signal for the receive loop to end.
        drop(tx);

        let mut build_log = String::new();
        // The child's exit status is captured here so the loop can stop as soon
        // as the child is gone, even if a grandchild still holds the pipe open.
        let mut status: Option<std::process::ExitStatus> = None;
        loop {
            // A timeout keeps the loop responsive to the abort flag even when
            // the child produces no output at all.
            let received = match rx.recv_timeout(Duration::from_millis(100)) {
                Ok(item) => Some(item),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => break,
            };
            let Some((is_stderr, data)) = received else {
                // Idle tick: honour an abort request and reap an exited child.
                if abort.load(Ordering::Relaxed) {
                    break;
                }
                match child.try_wait() {
                    Ok(Some(exit)) => {
                        status = Some(exit);
                        break;
                    }
                    Ok(None) => {}
                    Err(error) => {
                        return Err(error.to_string());
                    }
                }
                continue;
            };
            Self::append_log(&mut build_log, &data);
            let prog = Self::flash_progress_from_text(&data);
            if let Some(p) = prog {
                notif.set_fraction(p);
            }
            if is_stderr {
                sendstd(&format!("{}{}", ansi::RED, data), prog);
            } else if color_build {
                let painted = if data.contains("Sketch uses") || data.contains("Global variables")
                {
                    format!("{}{}", ansi::GREEN_DARK, data)
                } else {
                    format!("{}{}", ansi::CLEAR, data)
                };
                sendstd(&painted, prog);
            } else {
                sendstd(&data, prog);
            }
        }

        // The readers reached EOF (channel disconnected) - the child is done
        // writing, so it can be reaped.
        if let Some(handle) = stdout_handle {
            let _ = handle.join();
        }
        if let Some(handle) = stderr_handle {
            let _ = handle.join();
        }

        let status = match status {
            Some(status) => status,
            None => child.wait().map_err(|e| e.to_string())?,
        };
        done.store(true, Ordering::Relaxed);
        let _ = watcher.join();

        // killed process → exit code None (Aborted)
        let code = if self.abort.load(Ordering::Relaxed) {
            notif.finish_warn("Aborted");
            None
        } else {
            match status.code() {
                Some(0) => {
                    notif.finish_ok("Done");
                    Some(0)
                }
                Some(other) => {
                    notif.finish_err(&format!("Failed (exit {})", other));
                    Some(other)
                }
                None => {
                    notif.finish_err("Exited abnormally");
                    None
                }
            }
        };
        Ok((code, build_log))
    }

    /// Read a child pipe line by line and forward every line to `tx` as soon
    /// as it is read.
    ///
    /// The reader never blocks on the consumer: the channel is unbounded, so
    /// the child is never held back by a slow GUI. That matters because a
    /// blocked reader fills the OS pipe buffer, and a full pipe blocks the
    /// child - which is the deadlock this design exists to avoid.
    fn pump_pipe<R: std::io::Read + Send + 'static>(
        reader: R,
        is_stderr: bool,
        tx: &Sender<(bool, String)>,
    ) {
        let reader = BufReader::new(reader);
        for line in reader.lines() {
            let Ok(line) = line else {
                // A read error (invalid UTF-8, closed pipe) ends this pipe.
                break;
            };
            if tx.send((is_stderr, format!("{}\n", line))).is_err() {
                // The consumer is gone - stop reading.
                break;
            }
        }
    }

    fn append_log(buf: &mut String, chunk: &str) {
        buf.push_str(chunk);
        if buf.len() > 256 * 1024 {
            let start = buf.len() - 256 * 1024;
            *buf = buf[start..].to_string();
        }
    }

    // ── flash ──────────────────────────────────────────────────────────────

    fn should_clear_firmware_before_upload(&self) -> bool {
        if !self.is_esp32_target() {
            return false;
        }
        self.config
            .get("clearFirmwareBeforeUpload")
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
    }

    fn resolve_esp32_esptool_path(&self) -> PathBuf {
        let exe_name = if cfg!(windows) {
            "esptool.exe"
        } else {
            "esptool"
        };
        if let Some(explicit) = self.config.get("esptoolPath").and_then(|v| v.as_str()) {
            let p = PathBuf::from(explicit);
            if p.exists() {
                return p;
            }
        }
        let base_dir = self
            .arduino_path
            .join("packages")
            .join("esp32")
            .join("tools")
            .join("esptool_py");
        if let Ok(entries) = fs::read_dir(&base_dir) {
            let mut versions: Vec<PathBuf> = entries
                .filter_map(|e| e.ok())
                .map(|e| e.path())
                .filter(|p| p.is_dir())
                .collect();
            versions.sort();
            versions.reverse();
            for ver in versions {
                let candidate = ver.join(exe_name);
                if candidate.exists() {
                    return candidate;
                }
            }
        }
        PathBuf::from(exe_name)
    }

    fn is_serial_port_open_error(text: &str) -> bool {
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

    /// True when the FQBN declares that the sketch exposes the ESP32-S3 native
    /// USB (CDC) interface. Only a hint: many boards ship without it.
    fn fqbn_declares_cdc(fqbn: &str) -> bool {
        fqbn.contains("esp32s3")
            && (fqbn.contains("USBMode=hwcdc") || fqbn.contains("CDCOnBoot=cdc"))
    }

    /// True when the port is the ESP32-S3 native USB (OTG) interface, or `None`
    /// when the port is not currently enumerated.
    ///
    /// This is the authoritative signal: USB-to-UART bridges (CH340/CP210x) never
    /// match, and an OTG port needs no vendor driver on Windows or macOS.
    fn port_is_native_usb(path: &str) -> Option<bool> {
        if path.is_empty() {
            return None;
        }
        serial::list_devices()
            .ok()?
            .iter()
            .find(|device| device.path == path)
            .map(serial::is_esp32s3_otg_device)
    }

    fn allowed_esp_vids(&self) -> Vec<String> {
        if let Some(arr) = self.config.get("espVendorIds").and_then(|v| v.as_array()) {
            arr.iter()
                .filter_map(|v| v.as_str())
                .map(serial::normalize_usb_id)
                .collect()
        } else {
            vec!["303A".into(), "10C4".into(), "1A86".into()]
        }
    }

    /// Port of `_resolveEsp32PortAfterErase`.
    fn resolve_esp32_port_after_erase(&self, preferred: &str) -> Option<String> {
        let delay_ms = self
            .config
            .get("espPostErasePortDelayMs")
            .and_then(|v| v.as_u64())
            .unwrap_or(if cfg!(target_os = "windows") {
                1600
            } else {
                900
            });
        if delay_ms > 0 {
            std::thread::sleep(Duration::from_millis(delay_ms));
        }
        let ports = serial::list_devices().ok()?;
        if ports.is_empty() {
            return None;
        }
        let allowed = self.allowed_esp_vids();
        let pref_upper = preferred.to_uppercase();
        let pref_com = serial::com_num(preferred);
        let allow_low = self
            .config
            .get("allowLowComFallback")
            .and_then(|v| v.as_bool())
            == Some(true);

        let mut matching: Vec<(String, String)> = ports
            .iter()
            .filter(|p| !p.path.is_empty())
            .map(|p| {
                (
                    p.path.clone(),
                    serial::normalize_usb_id(p.vendor_id.as_deref().unwrap_or("")),
                )
            })
            .filter(|(_, vid)| !vid.is_empty() && allowed.contains(vid))
            .collect();
        if matching.is_empty() {
            return None;
        }
        if let Some((path, _)) = matching
            .iter()
            .find(|(p, _)| p.to_uppercase() == pref_upper)
        {
            return Some(path.clone());
        }
        if cfg!(target_os = "windows") && !allow_low && pref_com > 3 {
            matching.retain(|(p, _)| serial::com_num(p) > 3);
        }
        if matching.is_empty() {
            return None;
        }
        Self::rank_ports(&mut matching, &allowed, pref_com);
        Some(matching[0].0.clone())
    }

    /// Port of `_resolveFallbackSerialPath`.
    fn resolve_fallback_serial_path(&self, current: &str) -> Option<String> {
        let delay_ms = self
            .config
            .get("espFallbackScanDelayMs")
            .and_then(|v| v.as_u64())
            .unwrap_or(400);
        if delay_ms > 0 {
            std::thread::sleep(Duration::from_millis(delay_ms));
        }
        let ports = serial::list_devices().ok()?;
        if ports.is_empty() {
            return None;
        }
        let normalized_current = current.to_uppercase();
        let allowed = self.allowed_esp_vids();
        let current_com = serial::com_num(current);
        let allow_low = self
            .config
            .get("allowLowComFallback")
            .and_then(|v| v.as_bool())
            == Some(true);

        let mut candidates: Vec<(String, String)> = ports
            .iter()
            .filter(|p| !p.path.is_empty())
            .filter(|p| p.path.to_uppercase() != normalized_current)
            .map(|p| {
                (
                    p.path.clone(),
                    serial::normalize_usb_id(p.vendor_id.as_deref().unwrap_or("")),
                )
            })
            .filter(|(path, _)| {
                if !cfg!(target_os = "windows") {
                    return true;
                }
                if allow_low {
                    return true;
                }
                let n = serial::com_num(path);
                if n <= 0 {
                    return true;
                }
                if current_com > 3 {
                    return n > 3;
                }
                true
            })
            .filter(|(_, vid)| !vid.is_empty() && allowed.contains(vid))
            .collect();
        if candidates.is_empty() {
            return None;
        }
        Self::rank_ports(&mut candidates, &allowed, current_com);
        Some(candidates[0].0.clone())
    }

    fn rank_ports(ports: &mut [(String, String)], allowed: &[String], pref_com: i64) {
        let vid_rank = |vid: &str| -> i64 {
            if vid == "303A" {
                4
            } else if vid == "10C4" || vid == "1A86" {
                3
            } else if allowed.iter().any(|a| a == vid) {
                2
            } else {
                0
            }
        };
        ports.sort_by(|a, b| {
            let r = vid_rank(&b.1).cmp(&vid_rank(&a.1));
            if r != std::cmp::Ordering::Equal {
                return r;
            }
            if pref_com > 0 {
                let da = (serial::com_num(&a.0) - pref_com).abs();
                let db = (serial::com_num(&b.0) - pref_com).abs();
                if da != db {
                    return da.cmp(&db);
                }
            }
            serial::com_num(&b.0).cmp(&serial::com_num(&a.0))
        });
    }

    /// Port of `_clearEsp32FirmwareBeforeUpload` (with low-baud retry).
    fn clear_esp32_firmware_before_upload(&self, sendstd: &mut SendStd) -> Result<(), String> {
        let esptool = self.resolve_esp32_esptool_path();
        // The SRC Kit runs on the ESP32 classic, every other board profile on
        // the ESP32-S3.
        let chip_default = if self.src_kit_profile {
            "esp32"
        } else {
            "esp32s3"
        };
        let chip = self.cfg_str("espChip", chip_default);
        let before = self.cfg_str("espBefore", "default_reset");
        let after = self.cfg_str("espAfter", "hard_reset");
        let low_baud: u64 = 115200;
        let first_baud = self
            .config
            .get("espEraseBaudrate")
            .and_then(|v| v.as_u64())
            .unwrap_or(460800);

        let run = |baud: u64, is_retry: bool, sendstd: &mut SendStd| -> Result<bool, String> {
            let args = vec![
                "--chip".to_string(),
                chip.clone(),
                "--port".to_string(),
                self.peripheral_path.clone(),
                "--baud".to_string(),
                baud.to_string(),
                "--before".to_string(),
                before.clone(),
                "--after".to_string(),
                after.clone(),
                "erase_flash".to_string(),
            ];
            if is_retry {
                sendstd(
                    &format!(
                        "{}[upload] Retrying firmware erase at {} baud...\n",
                        ansi::YELLOW_DARK,
                        baud
                    ),
                    None,
                );
            } else {
                sendstd(
                    &format!(
                        "{}[upload] Clear old firmware before upload...\n",
                        ansi::YELLOW_DARK
                    ),
                    None,
                );
            }
            let mut cmd = std::process::Command::new(&esptool);
            cmd.args(&args)
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            configure_killable(&mut cmd);
            let mut child = cmd
                .spawn()
                .map_err(|e| format!("Failed to spawn esptool: {}", e))?;
            if let Some(out) = child.stdout.take() {
                for line in BufReader::new(out).lines().map_while(Result::ok) {
                    sendstd(&format!("{}\n", line), None);
                }
            }
            if let Some(e) = child.stderr.take() {
                for line in BufReader::new(e).lines().map_while(Result::ok) {
                    sendstd(&format!("{}\n", line), None);
                }
            }
            let status = child.wait().map_err(|e| e.to_string())?;
            Ok(status.code() == Some(0))
        };

        if run(first_baud, false, sendstd)? {
            sendstd(
                &format!("{}[upload] Firmware erase done.\n", ansi::GREEN_DARK),
                None,
            );
            return Ok(());
        }
        if first_baud > low_baud {
            if run(low_baud, true, sendstd)? {
                sendstd(
                    &format!("{}[upload] Firmware erase done.\n", ansi::GREEN_DARK),
                    None,
                );
                return Ok(());
            }
        }
        Err("Failed to clear old firmware".to_string())
    }

    fn cfg_str<'a>(&'a self, key: &str, default: &'a str) -> String {
        self.config
            .get(key)
            .and_then(|v| v.as_str())
            .unwrap_or(default)
            .to_string()
    }

    /// Port of `flash(firmwarePath)`. `firmware_path` None => sketch upload.
    pub fn flash(
        &mut self,
        firmware_path: Option<&Path>,
        sendstd: &mut SendStd,
    ) -> Result<UploadResult, String> {
        // Capture the port type now: every code path below resets the chip, and a
        // post-flash abort is diagnosed after the COM port has already vanished.
        self.native_usb = Self::port_is_native_usb(&self.peripheral_path);

        if firmware_path.is_none() && self.should_clear_firmware_before_upload() {
            match self.clear_esp32_firmware_before_upload(sendstd) {
                Ok(()) => {
                    let pref = self.peripheral_path.clone();
                    if let Some(after) = self.resolve_esp32_port_after_erase(&pref) {
                        if after != self.peripheral_path {
                            sendstd(
                                &format!(
                                    "{}[upload] Port after chip erase: {}(was {})\n",
                                    ansi::YELLOW_DARK,
                                    after,
                                    self.peripheral_path
                                ),
                                None,
                            );
                            self.peripheral_path = after;
                        }
                    } else {
                        sendstd(
                            &format!(
                                "{}[upload] No USB serial port found after erase yet; upload may fail until the device re-enumerates.\n",
                                ansi::YELLOW_DARK
                            ),
                            None,
                        );
                    }
                }
                Err(e) => {
                    sendstd(
                        &format!(
                            "{}[upload] Pre-erase failed, continue upload: {}\n",
                            ansi::YELLOW_DARK,
                            e
                        ),
                        None,
                    );
                }
            }
        }

        let port = self.peripheral_path.clone();
        self.run_flash(&port, true, firmware_path, sendstd)
    }

    fn run_flash(
        &mut self,
        upload_port: &str,
        allow_fallback_retry: bool,
        firmware_path: Option<&Path>,
        sendstd: &mut SendStd,
    ) -> Result<UploadResult, String> {
        let mut args: Vec<OsString> = vec![
            "upload".into(),
            "--fqbn".into(),
            self.fqbn.clone().into(),
            "--verbose".into(),
            "--config-file".into(),
            self.config_file_path.as_os_str().to_owned(),
            format!("-p{}", upload_port).into(),
        ];
        if self
            .config
            .get("verify")
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
        {
            args.push("--verify".into());
        }
        if self.fqbn.starts_with("Maixduino:k210:") {
            args.push("-Pkflash".into());
        }
        if let Some(fw) = firmware_path {
            args.push("--input-file".into());
            args.push(fw.as_os_str().to_owned());
        } else {
            args.push("--input-dir".into());
            args.push(self.build_path.as_os_str().to_owned());
            args.push(self.code_folder_path.as_os_str().to_owned());
        }

        if !self.arduino_cli_path.exists() {
            return Err(format!(
                "arduino-cli not found: {}",
                self.arduino_cli_path.display()
            ));
        }

        let (code, raw_output) =
            self.spawn_stream(&args, sendstd, false, "Uploading firmware")?;

        let is_post_reset_abort = Self::is_post_flash_reset_abort(&raw_output);

        if code == Some(0) || is_post_reset_abort {
            if is_post_reset_abort && code != Some(0) {
                sendstd(
                    &format!(
                        "{}[upload] Firmware verified and flashed successfully. (Post-reset serial close aborted by Windows 995, ignored)\n",
                        ansi::YELLOW_DARK
                    ),
                    None,
                );
                sendstd(
                    &format!(
                        "{}[upload] Lưu ý: Cổng nạp là ESP32-S3 USB OTG (Native USB). Hiện tượng ngắt kết nối cổng COM khi chip reset là hoàn toàn bình thường trên Windows và code đã được nạp thành công.\n",
                        ansi::YELLOW_DARK
                    ),
                    None,
                );
            }
            let post_delay = self
                .config
                .get("postUploadDelay")
                .and_then(|v| v.as_u64())
                .unwrap_or_else(|| {
                    if self.is_esp32_target() {
                        if cfg!(target_os = "windows") {
                            500
                        } else {
                            300
                        }
                    } else {
                        0
                    }
                });
            if post_delay > 0 {
                std::thread::sleep(Duration::from_millis(post_delay));
            }
            return Ok(UploadResult::Success);
        }
        if self.abort.load(Ordering::Relaxed) || code.is_none() {
            std::thread::sleep(Duration::from_millis(100));
            return Ok(UploadResult::Aborted);
        }

        // Elevated uploads surface the refusal as log text, not as a spawn error.
        if let Some(hint) = crate::toolchain::app_control_hint(&raw_output) {
            return Err(hint);
        }

        let esptool_like_failure = code == Some(1) || code == Some(2);
        if allow_fallback_retry
            && self.is_esp32_target()
            && esptool_like_failure
            && Self::is_serial_port_open_error(&raw_output)
        {
            if cfg!(target_os = "windows") {
                let lower = raw_output.to_lowercase();
                if lower.contains("access is denied") || lower.contains("permission") {
                    sendstd(
                        &format!(
                            "{}[upload] Port {} busy on Windows, retrying...\n",
                            ansi::YELLOW_DARK,
                            upload_port
                        ),
                        None,
                    );
                    std::thread::sleep(Duration::from_millis(350));
                    return self.run_flash(upload_port, false, firmware_path, sendstd);
                }
            }
            match self.resolve_fallback_serial_path(upload_port) {
                Some(fallback) => {
                    sendstd(
                        &format!(
                            "{}[upload] Port {} unavailable, retry on {}\n",
                            ansi::YELLOW_DARK,
                            upload_port,
                            fallback
                        ),
                        None,
                    );
                    self.peripheral_path = fallback.clone();
                    return self.run_flash(&fallback, false, firmware_path, sendstd);
                }
                None => {
                    return Err(
                        "Serial port missing or busy: no ESP/USB-UART device found. Reconnect USB, refresh the port list, pick the correct COM (Espressif/CP210x/CH343), and close Serial Monitor or other apps using the port.".to_string(),
                    );
                }
            }
        }
        Err("avrdude failed to flash".to_string())
    }

    /// Port of `flashRealtimeFirmware`.
    pub fn flash_realtime_firmware(
        &mut self,
        sendstd: &mut SendStd,
    ) -> Result<UploadResult, String> {
        let firmware = self.cfg_str("firmware", "");
        let path = self.firmware_dir.join(firmware);
        self.flash(Some(&path), sendstd)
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use uuid::Uuid;

    #[test]
    fn web_synced_libraries_precede_bundled_tool_libraries() {
        let root = std::env::temp_dir().join(format!(
            "arduino-library-order-{}",
            Uuid::new_v4().simple()
        ));
        let user_data = root.join("user");
        let tools = root.join("tools");
        let synced = crate::paths::synced_libraries_path(&user_data);
        let bundled = tools.join("Arduino").join("libraries");
        fs::create_dir_all(synced.join("WebSensor/src")).unwrap();
        fs::create_dir_all(bundled.join("BundledSensor/src")).unwrap();
        fs::write(synced.join("WebSensor/src/WebSensor.h"), b"// web").unwrap();
        fs::write(
            bundled.join("BundledSensor/src/BundledSensor.h"),
            b"// bundled",
        )
        .unwrap();

        let arduino = Arduino::new(
            "test",
            json!({"fqbn": "esp32:esp32:esp32s3"}),
            &user_data,
            &tools,
        );
        let search_roots = arduino.build_compile_library_paths();
        assert_eq!(search_roots[0], synced);
        assert_eq!(search_roots[1], bundled);
        assert!(arduino.has_header_in_known_libraries("WebSensor.h"));
        assert!(arduino.has_header_in_known_libraries("BundledSensor.h"));

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn src_kit_uses_its_own_arduino_libraries_and_build_cache() {
        let root = std::env::temp_dir().join(format!("src-kit-libraries-{}", Uuid::new_v4().simple()));
        let user_data = root.join("user");
        let tools = root.join("tools");
        let shared = crate::paths::synced_libraries_path(&user_data);
        let profile = crate::paths::src_kit_arduino_path(&user_data);
        let scoped = profile.join("libraries");
        let installed = tools.join("Arduino").join("libraries");
        let extra = root.join("manual");
        for dir in [&shared, &scoped, &installed, &extra] {
            fs::create_dir_all(dir).unwrap();
        }
        let fqbn = "esp32:esp32:esp32s3";
        let regular = Arduino::new("COM3", json!({"fqbn": fqbn}), &user_data, &tools);
        let src_kit = Arduino::new(
            "COM3",
            json!({"fqbn": fqbn, "libraryProfile": crate::paths::SRC_KIT_LIBRARY_PROFILE,
                "libraryOrder": [extra], "library": [installed]}),
            &user_data,
            &tools,
        );
        assert_eq!(regular.build_compile_library_paths(), vec![shared, installed]);
        assert_eq!(src_kit.build_compile_library_paths(), vec![scoped]);
        assert!(src_kit.code_folder_path.starts_with(&profile));
        assert!(src_kit.build_cache_path.starts_with(&profile));
        assert_ne!(src_kit.build_cache_path, regular.build_cache_path);
        assert_ne!(src_kit.config_file_path, regular.config_file_path);

        let sketchbook = profile.join("sketchbook");
        crate::toolchain::write_arduino_config_with_user_dir(
            &src_kit.config_file_path, &src_kit.arduino_path, &sketchbook
        ).unwrap();
        let config: serde_yaml::Value = serde_yaml::from_str(
            &fs::read_to_string(&src_kit.config_file_path).unwrap()
        ).unwrap();
        assert_eq!(config["directories"]["data"].as_str(), src_kit.arduino_path.to_str());
        assert_eq!(config["directories"]["user"].as_str(), sketchbook.to_str());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn default_clear_firmware_is_false_and_opt_in_works() {
        let root = std::env::temp_dir().join(format!("arduino-clear-{}", Uuid::new_v4().simple()));
        let user_data = root.join("user");
        let tools = root.join("tools");

        // Default: false
        let arduino_default = Arduino::new(
            "COM3",
            json!({"fqbn": "esp32:esp32:esp32s3"}),
            &user_data,
            &tools,
        );
        assert!(!arduino_default.should_clear_firmware_before_upload());

        // Explicit true: true
        let arduino_explicit = Arduino::new(
            "COM3",
            json!({"fqbn": "esp32:esp32:esp32s3", "clearFirmwareBeforeUpload": true}),
            &user_data,
            &tools,
        );
        assert!(arduino_explicit.should_clear_firmware_before_upload());

        // Non-ESP32 target: false even if set to true
        let arduino_uno = Arduino::new(
            "COM3",
            json!({"fqbn": "arduino:avr:uno", "clearFirmwareBeforeUpload": true}),
            &user_data,
            &tools,
        );
        assert!(!arduino_uno.should_clear_firmware_before_upload());

        assert!(arduino_default.build_cache_path.ends_with("buildCache"));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn sanitizes_toolchain_libraries() {
        let root = std::env::temp_dir().join(format!(
            "arduino-sanitize-libs-{}",
            Uuid::new_v4().simple()
        ));
        let user_data = root.join("user");
        let tools = root.join("tools");
        let libs = tools.join("Arduino").join("libraries");

        // (a) valid 1.5 library - must be left untouched
        let valid = libs.join("ValidLib");
        fs::create_dir_all(valid.join("src")).unwrap();
        fs::write(valid.join("library.properties"), "name=ValidLib\n").unwrap();
        fs::write(valid.join("src/ValidLib.h"), "// header").unwrap();

        // (b) PlatformIO firmware project with headers under src/ but no
        //     library.properties - it is NOT an Arduino library and must be
        //     quarantined rather than promoted.
        let at32 = libs.join("Button");
        fs::create_dir_all(at32.join("src")).unwrap();
        fs::write(at32.join("src/Button.h"), "// header").unwrap();
        fs::write(at32.join("platformio.ini"), "[env:at32]\n").unwrap();
        fs::write(at32.join("src/main.c"), "int main(void){return 0;}\n").unwrap();

        // (c) headerless project (ESP_Scan) - must be quarantined
        let headerless = libs.join("ESP_Scan");
        fs::create_dir_all(headerless.join("src")).unwrap();
        fs::write(headerless.join("src/main.cpp"), "// no headers").unwrap();

        // (d) empty leftover stub - must be removed
        let stub = libs.join("Adafruit_MPU6050");
        fs::create_dir_all(stub.join("src")).unwrap();

        // (e) a plain Arduino library that only has headers under src/ and no
        //     library.properties - must be promoted to a 1.5 library.
        let promotable = libs.join("SomeLib");
        fs::create_dir_all(promotable.join("src")).unwrap();
        fs::write(promotable.join("src/SomeLib.h"), "// header").unwrap();

        let arduino = Arduino::new(
            "test",
            json!({"fqbn": "esp32:esp32:esp32s3"}),
            &user_data,
            &tools,
        );
        let mut sent = String::new();
        {
            let mut sendstd = |text: &str, _progress: Option<f64>| sent.push_str(text);
            arduino.sanitize_toolchain_libraries(&mut sendstd);
        }

        // (a) untouched
        assert!(valid.join("library.properties").exists());
        assert!(valid.join("src/ValidLib.h").exists());

        // (b) quarantined - the AT32 firmware must never be compiled into an
        //     ESP32 sketch. The directory is moved out of the CLI's scan root.
        assert!(!at32.exists());
        assert!(tools
            .join("Arduino")
            .join("libraries-disabled")
            .join("Button")
            .exists());

        // (c) quarantined
        assert!(!headerless.exists());
        assert!(tools
            .join("Arduino")
            .join("libraries-disabled")
            .join("ESP_Scan")
            .exists());

        // (d) removed
        assert!(!stub.exists());

        // (e) promoted to a 1.5 library so the CLI resolves it via src/
        let props = fs::read_to_string(promotable.join("library.properties")).unwrap();
        assert!(props.contains("name=SomeLib"));
        assert!(props.contains("architectures=*"));

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn sanitizing_toolchain_libraries_is_best_effort() {
        // A missing libraries directory must not panic or fail the build.
        let root = std::env::temp_dir().join(format!(
            "arduino-sanitize-missing-{}",
            Uuid::new_v4().simple()
        ));
        let user_data = root.join("user");
        let tools = root.join("tools");
        let arduino = Arduino::new(
            "test",
            json!({"fqbn": "esp32:esp32:esp32s3"}),
            &user_data,
            &tools,
        );
        let mut sendstd = |_text: &str, _progress: Option<f64>| {};
        arduino.sanitize_toolchain_libraries(&mut sendstd);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn extracts_compiler_diagnostics_from_build_log() {
        let log = "Compiling sketch...\n\
                   /tmp/sketch/sketch.ino:12:5: fatal error: DS18B20.h: No such file or directory\n\
                   compilation terminated.\n\
                   Error during build: exit status 1\n";
        let extracted = Arduino::extract_build_error(log).unwrap();
        assert!(extracted.contains("fatal error: DS18B20.h"));
        // The hard error wins over the generic CLI wrapper.
        assert!(!extracted.contains("Error during build"));

        let only_wrapper = "Error during build: exit status 1\n";
        assert_eq!(
            Arduino::extract_build_error(only_wrapper).unwrap(),
            "Error during build: exit status 1"
        );

        assert_eq!(Arduino::extract_build_error("Compiling sketch...\nDone"), None);
    }

    /// Regression test for the "application can't start arduino-cli" report.
    ///
    /// `spawn_stream` used to collect every stdout/stderr line into a `Vec`
    /// and replay it *after* the child exited. For a multi-minute ESP32-S3
    /// compile that means the GUI receives nothing at all while the build is
    /// running - it looks exactly like `arduino-cli` never started.
    ///
    /// The test runs a stand-in "arduino-cli" that prints a line, sleeps, then
    /// exits. The first line must reach the callback *before* the process
    /// exits - i.e. while it is still running.
    #[test]
    fn spawn_stream_forwards_output_before_the_child_exits() {
        let root = std::env::temp_dir().join(format!(
            "arduino-stream-live-{}",
            Uuid::new_v4().simple()
        ));
        let user_data = root.join("user");
        let tools = root.join("tools");
        fs::create_dir_all(tools.join("Arduino")).unwrap();

        // Stand-in CLI: prints a line, then sleeps long enough that the line
        // can only have been delivered by a live (non-buffered) reader.
        // `cmd.exe` is used because it is guaranteed to exist on Windows.
        let cli_path = tools.join("Arduino").join("arduino-cli.exe");
        fs::copy(
            Path::new("C:\\Windows\\System32\\cmd.exe"),
            &cli_path,
        )
        .unwrap();

        let arduino = Arduino::new(
            "COM3",
            json!({"fqbn": "esp32:esp32:esp32s3"}),
            &user_data,
            &tools,
        );

        let seen: Arc<std::sync::Mutex<Vec<(String, Duration)>>> =
            Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen_for_cb = seen.clone();
        let started = Instant::now();
        let mut sendstd = move |text: &str, _progress: Option<f64>| {
            seen_for_cb
                .lock()
                .unwrap()
                .push((text.to_string(), started.elapsed()));
        };

        let (code, log) = arduino
            .spawn_program(
                &cli_path,
                &[
                    OsString::from("/c"),
                    OsString::from("echo FIRST_LINE_MARKER & ping -n 4 127.0.0.1 > nul & echo SECOND_LINE_MARKER"),
                ],
                &mut sendstd,
                false,
                "Test",
            )
            .unwrap();
        assert_eq!(code, Some(0));

        let entries = seen.lock().unwrap().clone();
        let first = entries
            .iter()
            .find(|(text, _)| text.contains("FIRST_LINE_MARKER"))
            .expect("first marker must be streamed");
        let second = entries
            .iter()
            .find(|(text, _)| text.contains("SECOND_LINE_MARKER"))
            .expect("second marker must be streamed");

        // The stand-in sleeps ~3 s between the two markers, so the first marker
        // arriving well before that proves the output was not buffered until
        // the process exited.
        assert!(
            second.1.saturating_sub(first.1) > Duration::from_secs(1),
            "first marker was withheld until the child exited (streamed at {:?} and {:?})",
            first.1,
            second.1
        );
        assert!(log.contains("FIRST_LINE_MARKER"));

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn build_failure_message_never_reports_unknown_error() {        let with_error = Arduino::build_failure_message(
            1,
            "sketch.ino:3:1: error: expected ';' before '}'\nError during build: exit status 1\n",
        );
        assert!(with_error.contains("exit 1"));
        assert!(with_error.contains("expected ';'"));
        assert!(!with_error.to_lowercase().contains("unknown error"));

        let without_error = Arduino::build_failure_message(42, "");
        assert!(without_error.contains("42"));
        assert!(!without_error.to_lowercase().contains("unknown error"));

        // A log with no recognised error still surfaces its last meaningful line.
        let tail_only = Arduino::build_failure_message(9, "linker exploded\n");
        assert!(tail_only.contains("linker exploded"));
    }

    #[test]
    fn parses_missing_platform_from_build_logs() {
        let log1 = "Error during build: Platform 'esp32:esp32' not found: platform not installed\n\nTry running `arduino-cli.exe core install esp32:esp32`";
        assert_eq!(
            Arduino::missing_platform_target(log1, "esp32:esp32:esp32s3"),
            Some("esp32:esp32".to_string())
        );

        let log2 = "Platform 'arduino:avr' not found";
        assert_eq!(
            Arduino::missing_platform_target(log2, "arduino:avr:uno"),
            Some("arduino:avr".to_string())
        );

        let log3 = "Some generic error: platform not installed";
        assert_eq!(
            Arduino::missing_platform_target(log3, "esp32:esp32:esp32da"),
            Some("esp32:esp32".to_string())
        );

        let log_clean = "Compiling sketch...\nDone";
        assert_eq!(
            Arduino::missing_platform_target(log_clean, "esp32:esp32:esp32s3"),
            None
        );
    }

    #[test]
    fn detects_post_flash_reset_abort_on_windows_11() {
        let win11_error_log = r#"
Wrote 344752 bytes (186230 compressed) at 0x00010000 in 2.2 seconds (effective 1265.6 kbit/s)...
Hash of data verified.

Leaving...
Hard resetting with RTC WDT...

A serial exception error occurred: Cannot configure port, something went wrong. Original message: OSError(22, 'The I/O operation has been aborted because of either a thread exit or an application request.', None, 995)
Note: This error originates from pySerial. It is likely not a problem with esptool, but with the hardware connection or drivers.
Failed uploading: uploading error: exit status 1
"#;
        assert!(Arduino::is_post_flash_reset_abort(win11_error_log));

        let fail_connect_log = r#"
Connecting........_____....._____.....
A fatal error occurred: Failed to connect to ESP32: Timed out waiting for packet header
Failed uploading: uploading error: exit status 2
"#;
        assert!(!Arduino::is_post_flash_reset_abort(fail_connect_log));

        let compile_error_log = "error: 'foo' was not declared in this scope";
        assert!(!Arduino::is_post_flash_reset_abort(compile_error_log));

        let win11_device_not_connected_log = r#"
Wrote 245760 bytes at 0x00010000 in 1.8 seconds...
Hash of data verified.

Leaving...
Hard resetting with RTC WDT...
A serial exception error occurred: ClearCommError failed (OSError(1167, 'The device is not connected.', None, 1167))
Failed uploading: uploading error: exit status 1
"#;
        assert!(Arduino::is_post_flash_reset_abort(win11_device_not_connected_log));

        let win11_access_denied_close_log = r#"
Hash of data verified.
Leaving...
Hard resetting via RTS pin...
SerialException: could not open port 'COM4': PermissionError(13, 'Access is denied.')
"#;
        assert!(Arduino::is_post_flash_reset_abort(win11_access_denied_close_log));
    }

    #[test]
    fn build_compile_fqbn_preserves_fqbn_without_audio_and_sets_custom_with_audio() {
        let root = std::env::temp_dir().join(format!("arduino-fqbn-{}", Uuid::new_v4().simple()));
        let user_data = root.join("user");
        let tools = root.join("tools");

        let fqbn_16m = "esp32:esp32:esp32s3:FlashSize=16M,PartitionScheme=default";
        let arduino = Arduino::new(
            "COM3",
            json!({"fqbn": fqbn_16m}),
            &user_data,
            &tools,
        );

        // Without windify audio: must NOT inject PartitionScheme=custom
        let compile_fqbn_no_audio = arduino.build_compile_fqbn(false);
        assert_eq!(compile_fqbn_no_audio, fqbn_16m);

        // With windify audio: must inject PartitionScheme=custom
        let compile_fqbn_audio = arduino.build_compile_fqbn(true);
        assert!(compile_fqbn_audio.contains("PartitionScheme=custom"));
        assert!(compile_fqbn_audio.contains("FlashSize=16M"));

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn detects_native_usb_from_fqbn_flags() {
        // Only an ESP32-S3 FQBN that switches the sketch onto the native USB
        // interface should suppress the CH341 driver advice.
        assert!(Arduino::fqbn_declares_cdc(
            "esp32:esp32:esp32s3:CDCOnBoot=cdc,PartitionScheme=default"
        ));
        assert!(Arduino::fqbn_declares_cdc("esp32:esp32:esp32s3:USBMode=hwcdc"));
        assert!(!Arduino::fqbn_declares_cdc("esp32:esp32:esp32s3"));
        assert!(!Arduino::fqbn_declares_cdc("esp32:esp32:esp32s3:USBMode=default"));
        assert!(!Arduino::fqbn_declares_cdc("arduino:avr:uno"));
        // A UART-bridge board must keep the CH341 hint.
        assert!(!Arduino::fqbn_declares_cdc("esp32:esp32:esp32:CDCOnBoot=cdc"));
    }

    #[test]
    fn classic_8m_fqbn_uses_the_default_8mb_partition_scheme() {
        let root = std::env::temp_dir().join(format!("arduino-classic-{}", Uuid::new_v4().simple()));
        let user_data = root.join("user");
        let tools = root.join("tools");

        // The FQBN the editor sends for the SRC Kit.
        let fqbn = "esp32:esp32:esp32:CDCOnBoot=default,UploadMode=default,FlashMode=dio,\
FlashSize=8M,PartitionScheme=default_8MB,PSRAM=enabled,DebugLevel=none,EraseFlash=none,\
UploadSpeed=921600";
        let arduino = Arduino::new(
            "COM3",
            json!({"fqbn": fqbn}),
            &user_data,
            &tools,
        );

        let compile_fqbn = arduino.build_compile_fqbn(false);
        assert!(compile_fqbn.contains("FlashSize=8M"), "{compile_fqbn}");
        assert!(compile_fqbn.contains("PartitionScheme=default_8MB"), "{compile_fqbn}");
        assert!(
            !compile_fqbn.contains("default_16MB"),
            "The classic board must never use the 16 MB partition scheme: {compile_fqbn}"
        );
        assert!(
            !compile_fqbn.contains("PartitionScheme=custom"),
            "The classic board must not get the custom partition scheme: {compile_fqbn}"
        );

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn classic_8m_build_properties_use_the_default_8mb_scheme() {
        let root = std::env::temp_dir().join(format!("arduino-classic-{}", Uuid::new_v4().simple()));
        let user_data = root.join("user");
        let tools = root.join("tools");

        let arduino = Arduino::new(
            "COM3",
            json!({"fqbn": "esp32:esp32:esp32:FlashSize=8M,PartitionScheme=default_8MB"}),
            &user_data,
            &tools,
        );

        let mut sink = Vec::new();
        let properties = arduino.esp32_flash_build_properties(false, &mut |line, _| {
            sink.push(line.to_string());
        });

        assert_eq!(properties.len(), 4, "{properties:?}");
        assert_eq!(properties[0], "--build-property");
        assert_eq!(properties[1], "build.partitions=default_8MB");
        assert_eq!(properties[2], "--build-property");
        assert_eq!(properties[3], format!("upload.maximum_size={}", ESP32_DEFAULT_8MB_APP_BYTES));
        assert_eq!(ESP32_DEFAULT_8MB_APP_BYTES, 3342336);
        assert!(
            !properties.iter().any(|value| value.contains("16MB")),
            "The classic board must not get the 16 MB build properties: {properties:?}"
        );

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn classic_target_keeps_the_16m_path_for_the_s3_kit() {
        let root = std::env::temp_dir().join(format!("arduino-s3-{}", Uuid::new_v4().simple()));
        let user_data = root.join("user");
        let tools = root.join("tools");

        let arduino = Arduino::new(
            "COM3",
            json!({"fqbn": "esp32:esp32:esp32s3:FlashSize=16M,PartitionScheme=default"}),
            &user_data,
            &tools,
        );

        let mut sink = Vec::new();
        let properties = arduino.esp32_flash_build_properties(false, &mut |line, _| {
            sink.push(line.to_string());
        });
        assert!(properties.iter().any(|value| value == "build.partitions=default_16MB"));
        assert!(
            properties
                .iter()
                .any(|value| value == &format!("upload.maximum_size={}", ESP32_DEFAULT_16MB_APP_BYTES))
        );

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn src_kit_profile_lives_in_its_own_arduino_directory() {
        let root = std::env::temp_dir().join(format!("arduino-src-kit-{}", Uuid::new_v4().simple()));
        let user_data = root.join("user");
        let tools = root.join("tools");

        let arduino = Arduino::new(
            "COM3",
            json!({
                "fqbn": "esp32:esp32:esp32:FlashSize=8M,PartitionScheme=default_8MB",
                "libraryProfile": "windifySRCKit",
            }),
            &user_data,
            &tools,
        );

        assert_eq!(
            arduino.profile_dir(),
            crate::paths::src_kit_arduino_path(&user_data),
            "The SRC Kit keeps its own Arduino profile directory"
        );
        assert!(
            arduino.profile_dir().starts_with(&user_data),
            "The SRC Kit profile lives under the user data directory"
        );

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn the_classic_hid_profile_ships_inside_the_src_kit_profile() {
        let root = std::env::temp_dir().join(format!("arduino-hid-{}", Uuid::new_v4().simple()));
        let profile_dir = root.join("arduino-profiles").join("windifySRCKit");
        let hid = crate::paths::src_kit_classic_hid_profile_path(&profile_dir);
        assert_eq!(
            hid,
            profile_dir.join("esp32-classic-hid-3.1.3"),
            "The Classic HID profile lives inside the SRC Kit profile directory"
        );
        assert!(
            hid.starts_with(&profile_dir),
            "The Classic HID profile must not escape the SRC Kit profile directory"
        );

        let _ = fs::remove_dir_all(root);
    }
}

