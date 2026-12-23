//! FQBN options, the partition table and build-failure text.

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

use super::Arduino;
use crate::ansi;
use crate::devices::upload::limits::{
    ESP32_DEFAULT_16MB_APP_BYTES, MAX_FLASH_PROGRAM_BYTES, WINDIFY_ESP32_16MB_APP_BYTES,
    WINDIFY_ESP32_16MB_PARTITIONS_CSV,
};
use crate::devices::upload::SendStd;

impl Arduino {
    // ── fqbn option helpers (port of _withFqbnOption / _build16MCustomFqbn) ──

    pub(super) fn with_fqbn_option(fqbn: &str, key: &str, value: &str) -> String {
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

    pub(super) fn build_16m_custom_fqbn(&self) -> String {
        let mut f = self.fqbn.clone();
        f = Self::with_fqbn_option(&f, "FlashSize", "16M");
        f = Self::with_fqbn_option(&f, "PartitionScheme", "custom");
        f
    }

    /// Preserve the selected flash and partition options on the classic ESP32.
    pub(super) fn build_compile_fqbn(&self, has_windify_audio: bool) -> String {
        if has_windify_audio && self.is_esp32_target() && !self.is_esp32_classic_target() {
            return self.build_16m_custom_fqbn();
        }
        self.fqbn.clone()
    }

    /// Port of `_writeEsp32PartitionTable`.
    pub(super) fn write_esp32_partition_table(&self, has_windify_audio: bool) -> Result<(), String> {
        let partition_path = self.code_folder_path.join("partitions.csv");
        if has_windify_audio && self.is_esp32_target() && !self.is_esp32_classic_target() {
            fs::write(&partition_path, WINDIFY_ESP32_16MB_PARTITIONS_CSV)
                .map_err(|e| e.to_string())?;
            return Ok(());
        }
        if partition_path.exists() {
            let _ = fs::remove_file(&partition_path);
        }
        Ok(())
    }

    /// Build the legacy 16 MB flash overrides for non-classic ESP32 targets.
    pub(super) fn esp32_flash_build_properties(
        &self,
        has_windify_audio: bool,
        sendstd: &mut SendStd,
    ) -> Vec<String> {
        if !self.is_esp32_target() || self.is_esp32_classic_target() {
            return Vec::new();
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

    pub(super) fn cleanup_windify_audio_sketch_files(&self) {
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

    pub(super) fn is_windify_audio_clip_sketch_file(name: &str) -> bool {
        name.starts_with("windify_audio_clip_")
            && (name.ends_with(".cpp")
                || name.ends_with(".c")
                || name.ends_with(".h")
                || name.ends_with(".cpp.d")
                || name.ends_with(".c.d"))
    }

    pub(super) fn get_bundled_at32_ws2812b_library_path(&self) -> Option<PathBuf> {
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

    pub(super) fn sketch_storage_error(log_text: &str) -> Option<String> {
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

    pub(super) fn missing_platform_target(log_text: &str, fqbn: &str) -> Option<String> {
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

    pub(super) fn install_missing_platform(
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
}
