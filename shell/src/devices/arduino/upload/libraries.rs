//! Library discovery, sanitising and the `--libraries` search roots.

use std::fs;
use std::path::{Path, PathBuf};

use super::Arduino;
use crate::ansi;
use crate::devices::upload::SendStd;

impl Arduino {
    pub(super) fn library_has_header(lib_dir: &Path, header: &str) -> bool {
        lib_dir.join(header).exists()
            || lib_dir.join("src").join(header).exists()
            || lib_dir.join("include").join(header).exists()
    }

    pub(super) fn has_header_in_known_libraries(&self, header: &str) -> bool {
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
    pub(super) fn discover_manual_library_paths(&self) -> Vec<PathBuf> {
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

    pub(super) fn dir_has_header_or_source(dir: &Path) -> bool {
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

    pub(super) fn is_source_header(name: &str) -> bool {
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
    pub(super) fn dir_has_header(dir: &Path) -> bool {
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

    pub(super) fn is_arduino_library_dir(dir: &Path) -> bool {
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
    pub(super) fn is_empty_library_stub(dir: &Path) -> bool {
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
    pub(super) fn write_minimal_library_properties(dir: &Path, name: &str) -> Result<(), String> {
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
    pub(super) fn is_platformio_firmware_project(dir: &Path) -> bool {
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
    pub(super) fn sanitize_toolchain_libraries(&self, sendstd: &mut SendStd) {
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
    pub(super) fn quarantine_library(&self, path: &Path, sendstd: &mut SendStd) {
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
    pub(super) fn ensure_manual_library_compat_headers(&self, lib_dirs: &[PathBuf], sendstd: &mut SendStd) {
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
    pub(super) fn build_compile_library_paths(&self) -> Vec<PathBuf> {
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
}
