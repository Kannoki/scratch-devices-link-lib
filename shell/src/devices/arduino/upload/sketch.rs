//! Sketch payload parsing and the sketch files written to disk.

use std::collections::BTreeMap;
use serde_json::Value;

use super::Arduino;
use crate::ansi;
use crate::devices::upload::SendStd;

impl Arduino {
    // ── source transforms / parsing ──────────────────────────────────────

    pub(super) fn is_esp32_target(&self) -> bool {
        self.fqbn.to_lowercase().starts_with("esp32:")
    }

    pub(super) fn fqbn_has_16m_flash(&self) -> bool {
        self.fqbn.to_lowercase().contains("flashsize=16m")
    }

    /// True when the target is the ESP32 classic, so the classic partition
    /// scheme and the classic app size apply.
    pub(super) fn is_esp32_classic_target(&self) -> bool {
        self.fqbn
            .split(':')
            .take(3)
            .eq(["esp32", "esp32", "esp32"])
    }

    /// Port of `_parseUploadSketchPayload`. Returns (main, extra_files, bundled_libraries).
    pub(super) fn parse_upload_sketch_payload(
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
    pub(super) fn apply_source_transforms(&self, code: &str) -> String {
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
    pub(super) fn extract_windify_extra_sketch_files(code: &str) -> (String, BTreeMap<String, String>) {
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

    pub(super) fn has_windify_audio_clip_files(extra: &BTreeMap<String, String>) -> bool {
        extra
            .keys()
            .any(|n| n.starts_with("windify_audio_clip_") && n.ends_with(".cpp"))
    }

    /// Port of `_sanitizeSketchSource` (the 6+ digit numeric prefix strip + the
    /// Adafruit_AHTX0 missing-include strip).
    pub(super) fn sanitize_sketch_source(&self, code: &str, sendstd: &mut SendStd) -> String {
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

}
