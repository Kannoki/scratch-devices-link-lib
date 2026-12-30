//! Direct esptool `write_flash` of three pre-built bins. Port of `src/upload/esp32.js`.

use std::ffi::OsString;
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use base64::Engine;
use serde_json::Value;

use crate::ansi;
use crate::notification::Notification;
use crate::devices::upload::{
    configure_killable, esptool_word, is_esptool_v5, kill_tree, last_percent, SendStd, UploadResult,
};

/// Default flash addresses (bootloader 0x0, partitions 0x8000, firmware 0x10000).
pub const DEFAULT_BOOTLOADER_ADDR: u64 = 0x0;
pub const DEFAULT_PARTITIONS_ADDR: u64 = 0x8000;
pub const DEFAULT_FIRMWARE_ADDR: u64 = 0x10000;
pub const DEFAULT_BAUDRATE: u64 = 921600;

/// One binary to write at a given flash offset.
#[derive(Debug, Clone)]
pub struct FlashPart {
    /// Human label used for progress messages ("bootloader", "firmware", ...).
    pub name: String,
    pub offset: u64,
    pub path: PathBuf,
}

pub struct Esp32 {
    peripheral_path: String,
    config: Value,
    user_data_path: PathBuf,
    tools_path: PathBuf,
    abort: Arc<AtomicBool>,
    temp_dir: Option<PathBuf>,
    esptool_path: PathBuf,
}

impl Esp32 {
    pub fn new(
        peripheral_path: &str,
        config: Value,
        user_data_path: &Path,
        tools_path: &Path,
    ) -> Self {
        let mut me = Self {
            peripheral_path: peripheral_path.to_string(),
            config,
            user_data_path: user_data_path.to_path_buf(),
            tools_path: tools_path.to_path_buf(),
            abort: Arc::new(AtomicBool::new(false)),
            temp_dir: None,
            esptool_path: PathBuf::new(),
        };
        me.esptool_path = me.resolve_esptool_binary();
        me
    }

    pub fn abort_flag(&self) -> Arc<AtomicBool> {
        self.abort.clone()
    }

    /// Port of `_resolveEsptoolBinary`.
    fn resolve_esptool_binary(&self) -> PathBuf {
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
            .tools_path
            .join("Arduino")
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

    /// Port of `_writeBinsToTemp`. Accepts base64 string / {encoding,data} /
    /// {path} entries.
    fn write_bins_to_temp(&mut self, bins: &Value) -> Result<[PathBuf; 3], String> {
        if !bins.is_object() {
            return Err("uploadEsp32Bin requires bins payload".to_string());
        }
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0);
        let pid = std::process::id();
        let rand: String = uuid::Uuid::new_v4().simple().to_string()[..6].to_string();
        let id = format!("esp32_flash_{}_{}_{}", ts, pid, rand);
        let temp_root = self.user_data_path.join("esp32").join(&id);
        fs::create_dir_all(&temp_root).map_err(|e| e.to_string())?;
        self.temp_dir = Some(temp_root.clone());

        let keys = ["bootloader", "partitions", "firmware"];
        let mut out: Vec<PathBuf> = Vec::with_capacity(3);
        for key in keys {
            let entry = bins
                .get(key)
                .ok_or_else(|| format!("uploadEsp32Bin missing {} bin", key))?;
            let target = temp_root.join(format!("{}.bin", key));
            if let Some(s) = entry.as_str() {
                let data = base64::engine::general_purpose::STANDARD
                    .decode(s)
                    .map_err(|e| e.to_string())?;
                fs::write(&target, data).map_err(|e| e.to_string())?;
            } else if let Some(path) = entry.get("path").and_then(|v| v.as_str()) {
                if !Path::new(path).exists() {
                    return Err(format!("uploadEsp32Bin {} path not found: {}", key, path));
                }
                fs::copy(path, &target).map_err(|e| e.to_string())?;
            } else if let Some(data) = entry.get("data").and_then(|v| v.as_str()) {
                let encoding = entry
                    .get("encoding")
                    .and_then(|v| v.as_str())
                    .unwrap_or("base64");
                let bytes = if encoding == "hex" {
                    hex::decode(data).map_err(|e| e.to_string())?
                } else {
                    base64::engine::general_purpose::STANDARD
                        .decode(data)
                        .map_err(|e| e.to_string())?
                };
                fs::write(&target, bytes).map_err(|e| e.to_string())?;
            } else {
                return Err(format!("uploadEsp32Bin invalid {} bin payload", key));
            }
            out.push(target);
        }
        Ok([out[0].clone(), out[1].clone(), out[2].clone()])
    }

    /// Copy local files into the shared temp dir and describe them as parts.
    /// Used by the MicroPython path, where the firmware image and any extra
    /// binaries come from the cache rather than from a bins payload.
    pub fn stage_parts(&mut self, parts: &[(String, u64, PathBuf)]) -> Result<Vec<FlashPart>, String> {
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0);
        let pid = std::process::id();
        let rand: String = uuid::Uuid::new_v4().simple().to_string()[..6].to_string();
        let temp_root = self
            .user_data_path
            .join("esp32")
            .join(format!("esp32_flash_{}_{}_{}", ts, pid, rand));
        fs::create_dir_all(&temp_root).map_err(|e| e.to_string())?;
        self.temp_dir = Some(temp_root.clone());

        let mut staged = Vec::with_capacity(parts.len());
        for (index, (name, offset, source)) in parts.iter().enumerate() {
            if !source.exists() {
                return Err(format!("{} image not found: {}", name, source.display()));
            }
            let safe_name: String = name
                .chars()
                .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
                .collect();
            let target = temp_root.join(format!("{:02}_{}.bin", index, safe_name));
            fs::copy(source, &target).map_err(|e| e.to_string())?;
            staged.push(FlashPart {
                name: name.clone(),
                offset: *offset,
                path: target,
            });
        }
        Ok(staged)
    }

    fn cfg_str<'a>(&'a self, key: &str, default: &'a str) -> String {
        self.config
            .get(key)
            .and_then(|v| v.as_str())
            .unwrap_or(default)
            .to_string()
    }

    fn cfg_u64(&self, key: &str, default: u64) -> u64 {
        self.config
            .get(key)
            .and_then(|v| v.as_u64())
            .unwrap_or(default)
    }

    fn addr(&self, key: &str, default: u64) -> u64 {
        self.config
            .get("addresses")
            .and_then(|a| a.get(key))
            .and_then(|v| v.as_u64())
            .unwrap_or(default)
    }

    /// Port of `_buildArgs`. Kept for the fixed three-bin ESP32 layout.
    fn build_args(&self, files: &[PathBuf; 3]) -> Vec<OsString> {
        let parts = [
            FlashPart {
                name: "bootloader".to_string(),
                offset: self.addr("bootloader", DEFAULT_BOOTLOADER_ADDR),
                path: files[0].clone(),
            },
            FlashPart {
                name: "partitions".to_string(),
                offset: self.addr("partitions", DEFAULT_PARTITIONS_ADDR),
                path: files[1].clone(),
            },
            FlashPart {
                name: "firmware".to_string(),
                offset: self.addr("firmware", DEFAULT_FIRMWARE_ADDR),
                path: files[2].clone(),
            },
        ];
        self.build_args_for(self.cfg_str("chip", "esp32s3").as_str(), &parts)
    }

    /// Build esptool `write_flash` arguments for an arbitrary chip and part list.
    fn build_args_for(&self, chip: &str, parts: &[FlashPart]) -> Vec<OsString> {
        let v5 = is_esptool_v5(&self.esptool_path);
        let word = |word: &str| OsString::from(esptool_word(v5, word));
        let mut args: Vec<OsString> = vec![
            "--chip".into(),
            chip.into(),
            "--port".into(),
            self.peripheral_path.clone().into(),
            "--baud".into(),
            self.cfg_u64("baudrate", DEFAULT_BAUDRATE)
                .to_string()
                .into(),
            "--before".into(),
            word(&self.cfg_str("before", "default_reset")),
            "--after".into(),
            word(&self.cfg_str("after", "hard_reset")),
            word("write_flash"),
        ];
        if self
            .config
            .get("eraseAll")
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
        {
            args.push("--erase-all".into());
        }
        args.push(word("--flash_mode"));
        args.push(self.cfg_str("flashMode", "dio").into());
        args.push(word("--flash_freq"));
        args.push(self.cfg_str("flashFreq", "80m").into());
        args.push(word("--flash_size"));
        args.push(self.cfg_str("flashSize", "keep").into());

        for part in parts {
            args.push(format!("0x{:x}", part.offset).into());
            args.push(part.path.as_os_str().to_owned());
        }
        args
    }

    fn flash_progress_from_text(text: &str) -> Option<f64> {
        let (_, after) = text.split_once("Writing at 0x")?;
        last_percent(after)
    }

    fn paint(text: &str) -> String {
        const ERR_HINTS: [&str; 5] = [
            "A fatal error occurred",
            "Failed to connect",
            "No serial data received",
            "Wrong boot mode",
            "Invalid head of packet",
        ];
        const OK_LINES: [&str; 3] = [
            "Hash of data verified",
            "Hard resetting via RTS pin",
            "Leaving...",
        ];
        if ERR_HINTS.iter().any(|h| text.contains(h)) {
            format!("{}{}", ansi::RED, text)
        } else if OK_LINES.iter().any(|h| text.contains(h)) {
            format!("{}{}", ansi::GREEN_DARK, text)
        } else {
            text.to_string()
        }
    }

    /// Port of `flashBins` — spawn esptool, stream, abort, resolve Success/Aborted.
    pub fn flash_bins(
        &mut self,
        bins: &Value,
        sendstd: &mut SendStd,
    ) -> Result<UploadResult, String> {
        let files = self.write_bins_to_temp(bins)?;
        let mut result = self.flash_bins_once(&files, sendstd);
        if let Err((err, is_busy)) = result {
            if is_busy && cfg!(target_os = "windows") {
                sendstd(
                    &format!(
                        "{}[esp32] Port busy on Windows, retrying in 350ms...\n",
                        ansi::YELLOW_DARK
                    ),
                    None,
                );
                std::thread::sleep(std::time::Duration::from_millis(350));
                result = self.flash_bins_once(&files, sendstd);
            } else {
                return Err(err);
            }
        }
        result.map_err(|(e, _)| e)
    }

    /// Flash an arbitrary set of parts for a given chip (MicroPython firmware,
    /// merged images, or any multi-offset layout).
    pub fn flash_parts(
        &self,
        chip: &str,
        parts: &[FlashPart],
        sendstd: &mut SendStd,
    ) -> Result<UploadResult, String> {
        let mut result = self.flash_parts_once(chip, parts, sendstd);
        if let Err((err, is_busy)) = result {
            if is_busy && cfg!(target_os = "windows") {
                sendstd(
                    &format!(
                        "{}[esp32] Port busy on Windows, retrying in 350ms...\n",
                        ansi::YELLOW_DARK
                    ),
                    None,
                );
                std::thread::sleep(std::time::Duration::from_millis(350));
                result = self.flash_parts_once(chip, parts, sendstd);
            } else {
                return Err(err);
            }
        }
        result.map_err(|(e, _)| e)
    }

    fn flash_bins_once(
        &self,
        files: &[PathBuf; 3],
        sendstd: &mut SendStd,
    ) -> Result<UploadResult, (String, bool)> {
        let args = self.build_args(files);
        self.run_esptool(args, sendstd)
    }

    fn flash_parts_once(
        &self,
        chip: &str,
        parts: &[FlashPart],
        sendstd: &mut SendStd,
    ) -> Result<UploadResult, (String, bool)> {
        let args = self.build_args_for(chip, parts);
        self.run_esptool(args, sendstd)
    }

    fn run_esptool(
        &self,
        args: Vec<OsString>,
        sendstd: &mut SendStd,
    ) -> Result<UploadResult, (String, bool)> {
        let exe_label = self
            .esptool_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("esptool");
        sendstd(
            &format!(
                "{}[esp32] esptool {} {}\n",
                ansi::CLEAR,
                exe_label,
                args.iter()
                    .map(|arg| arg.to_string_lossy())
                    .collect::<Vec<_>>()
                    .join(" ")
            ),
            None,
        );

        let mut cmd = std::process::Command::new(&self.esptool_path);
        cmd.args(&args)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        configure_killable(&mut cmd);

        let mut child = cmd
            .spawn()
            .map_err(|e| (format!("Failed to spawn esptool: {}", e), false))?;

        // Abort watcher thread (mirrors the 100ms abort timer).
        let abort = self.abort.clone();
        let pid = child.id();
        let killed = Arc::new(AtomicBool::new(false));
        let killed2 = killed.clone();
        let watcher = std::thread::spawn(move || loop {
            if abort.load(Ordering::Relaxed) {
                #[cfg(windows)]
                {
                    let mut cmd = std::process::Command::new("taskkill");
                    cmd.args(["/pid", &pid.to_string(), "/f", "/t"]);
                    configure_killable(&mut cmd);
                    let _ = cmd.output();
                }
                #[cfg(not(windows))]
                {
                    let _ = pid;
                }
                break;
            }
            if killed2.load(Ordering::Relaxed) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        });

        let notif = Notification::spinner("Flashing ESP32");

        let mut raw_output = String::new();
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        if let Some(out) = stdout {
            for line in BufReader::new(out).lines().map_while(Result::ok) {
                raw_output.push_str(&line);
                raw_output.push('\n');
                // esptool v5 starts every progress line with a carriage return.
                let line = line.trim_start_matches('\r');
                let prog = Self::flash_progress_from_text(line);
                if let Some(p) = prog {
                    notif.set_fraction(p);
                    if p >= 0.99 {
                        notif.set_message("Flashing firmware");
                    }
                }
                if line.starts_with("Writing at 0x") {
                    // Tag the active phase from the part whose offset appears.
                    let phase = [
                        (DEFAULT_BOOTLOADER_ADDR, "bootloader"),
                        (DEFAULT_PARTITIONS_ADDR, "partitions"),
                        (DEFAULT_FIRMWARE_ADDR, "firmware"),
                    ]
                    .into_iter()
                    .find(|(offset, _)| line.contains(&format!("0x{:x}", offset)))
                    .map(|(_, label)| label);
                    if let Some(label) = phase {
                        notif.set_message(&format!("Flashing {}", label));
                    }
                }
                sendstd(&format!("{}\n", Self::paint(line)), prog);
            }
        }
        if let Some(err) = stderr {
            for line in BufReader::new(err).lines().map_while(Result::ok) {
                raw_output.push_str(&line);
                raw_output.push('\n');
                let prog = Self::flash_progress_from_text(&line);
                if let Some(p) = prog {
                    notif.set_fraction(p);
                }
                sendstd(&format!("{}\n", Self::paint(&line)), prog);
            }
        }

        let status = child.wait().map_err(|e| (e.to_string(), false))?;
        killed.store(true, Ordering::Relaxed);
        let _ = watcher.join();

        sendstd(&format!("{}\r\n", ansi::CLEAR), None);
        if self.abort.load(Ordering::Relaxed) {
            notif.finish_warn("Aborted");
            return Ok(UploadResult::Aborted);
        }
        match status.code() {
            Some(0) => {
                notif.finish_ok("Flash complete");
                Ok(UploadResult::Success)
            }
            other => {
                if crate::devices::upload::is_post_flash_reset_abort(&raw_output) {
                    sendstd(
                        &format!(
                            "{}[esp32] Flash verified successfully. (Post-reset serial close aborted by Windows 995, ignored)\n",
                            ansi::YELLOW_DARK
                        ),
                        None,
                    );
                    sendstd(
                        &format!(
                            "{}[esp32] Lưu ý: Cổng nạp là ESP32-S3 USB OTG (Native USB). Hiện tượng ngắt kết nối cổng COM khi chip reset là hoàn toàn bình thường trên Windows và code đã được nạp thành công.\n",
                            ansi::YELLOW_DARK
                        ),
                        None,
                    );
                    notif.finish_ok("Flash complete");
                    return Ok(UploadResult::Success);
                }
                let lower = raw_output.to_lowercase();
                let is_busy = lower.contains("could not open port")
                    || lower.contains("access is denied")
                    || lower.contains("permissionerror")
                    || lower.contains("device or resource busy");
                notif.finish_err(&format!("esptool exited with {:?}", other));
                Err((format!("esptool failed (exit code {:?})", other), is_busy))
            }
        }
    }

    /// Port of `cleanup`.
    pub fn cleanup(&mut self, sendstd: &mut SendStd) {
        if let Some(dir) = self.temp_dir.take() {
            if dir.exists() {
                if let Err(e) = fs::remove_dir_all(&dir) {
                    sendstd(
                        &format!("{}[esp32] cleanup warning: {}\n", ansi::YELLOW_DARK, e),
                        None,
                    );
                }
            }
        }
    }
}

/// Force the kill-tree path to be referenced so `upload::kill_tree` stays linked
/// even if all aborts go through the watcher thread.
#[allow(dead_code)]
pub fn _force_link(child: &mut std::process::Child) {
    kill_tree(child);
}
