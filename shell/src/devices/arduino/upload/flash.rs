//! The upload path: port recovery, firmware erase and flashing.

use std::ffi::OsString;
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::Ordering;
use std::time::Duration;

use super::Arduino;
use crate::ansi;
use crate::serial;
use crate::devices::upload::{
    configure_killable, esptool_word, is_esptool_v5, SendStd, UploadResult,
};

impl Arduino {
    // ── flash ──────────────────────────────────────────────────────────────

    pub(super) fn should_clear_firmware_before_upload(&self) -> bool {
        if !self.is_esp32_target() {
            return false;
        }
        self.config
            .get("clearFirmwareBeforeUpload")
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
    }

    pub(super) fn resolve_esp32_esptool_path(&self) -> PathBuf {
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

    /// True when the FQBN declares that the sketch exposes the ESP32-S3 native
    /// USB (CDC) interface. Only a hint: many boards ship without it.
    pub(super) fn fqbn_declares_cdc(fqbn: &str) -> bool {
        fqbn.contains("esp32s3")
            && (fqbn.contains("USBMode=hwcdc") || fqbn.contains("CDCOnBoot=cdc"))
    }

    /// True when the port is the ESP32-S3 native USB (OTG) interface, or `None`
    /// when the port is not currently enumerated.
    ///
    /// This is the authoritative signal: USB-to-UART bridges (CH340/CP210x) never
    /// match, and an OTG port needs no vendor driver on Windows or macOS.
    pub(super) fn port_is_native_usb(path: &str) -> Option<bool> {
        if path.is_empty() {
            return None;
        }
        serial::list_devices()
            .ok()?
            .iter()
            .find(|device| device.path == path)
            .map(serial::is_esp32s3_otg_device)
    }

    pub(super) fn allowed_esp_vids(&self) -> Vec<String> {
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
    pub(super) fn resolve_esp32_port_after_erase(&self, preferred: &str) -> Option<String> {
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
    pub(super) fn resolve_fallback_serial_path(&self, current: &str) -> Option<String> {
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

    pub(super) fn rank_ports(ports: &mut [(String, String)], allowed: &[String], pref_com: i64) {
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
    pub(super) fn clear_esp32_firmware_before_upload(&self, sendstd: &mut SendStd) -> Result<(), String> {
        let esptool = self.resolve_esp32_esptool_path();
        // The SRC Kit runs on the ESP32 classic, every other board profile on
        // the ESP32-S3.
        let chip_default = if self.src_kit_profile {
            "esp32"
        } else {
            "esp32s3"
        };
        let chip = self.cfg_str("espChip", chip_default);
        let v5 = is_esptool_v5(&esptool);
        let before = esptool_word(v5, &self.cfg_str("espBefore", "default_reset"));
        let after = esptool_word(v5, &self.cfg_str("espAfter", "hard_reset"));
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
                esptool_word(v5, "erase_flash"),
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

    pub(super) fn cfg_str<'a>(&'a self, key: &str, default: &'a str) -> String {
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

    pub(super) fn run_flash(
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

        let is_post_reset_abort = crate::devices::upload::is_post_flash_reset_abort(&raw_output);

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
            && crate::devices::upload::is_serial_port_open_error(&raw_output)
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
