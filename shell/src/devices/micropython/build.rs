//! The `uploadMicroPython` job: pick a board, ensure its firmware image, and
//! flash it through the shared esptool runner.
//!
//! This is the orchestration layer. It owns no process spawning of its own: it
//! reads the request config, resolves a [`Target`], gets an image path from
//! [`super::firmware`], and hands a part layout to [`Esp32`]. That keeps the
//! layering clean - `micropython` depends on `upload`, never the reverse.

use std::path::{Path, PathBuf};

use serde_json::Value;

use super::firmware::ensure_firmware;
use super::target::Target;
use crate::devices::upload::{Esp32, SendStd, UploadResult};

/// Run a MicroPython flash.
///
/// Config keys (all optional):
/// - `target`: board id or alias (`"esp32-c3"`, `"wroom"`, ...).
/// - `firmwarePath`: explicit image path, bypassing the cache.
/// - `eraseAll`: erase the whole flash before writing.
/// - `baudrate`, `flashMode`, `flashFreq`, `flashSize`: esptool overrides.
pub fn run(
    peripheral_path: &str,
    config: Value,
    user_data: &Path,
    tools: &Path,
    abort: std::sync::Arc<std::sync::atomic::AtomicBool>,
    sendstd: &mut SendStd,
) -> Result<UploadResult, String> {
    let target = resolve_target(&config)?;
    let spec = target.spec();

    sendstd(
        &format!("[micropython] target {} ({})\n", spec.label, spec.chip),
        None,
    );

    let explicit = config
        .get("firmwarePath")
        .and_then(|v| v.as_str())
        .map(PathBuf::from);
    let image = ensure_firmware(user_data, tools, &spec, explicit.as_deref(), sendstd)?;

    // esptool reads chip/baud/flash geometry from the config; fill in the
    // target's defaults so the caller only has to name the board.
    let mut esp_config = config.clone();
    if let Some(obj) = esp_config.as_object_mut() {
        obj.entry("chip")
            .or_insert_with(|| Value::String(spec.chip.to_string()));
        obj.entry("baudrate")
            .or_insert_with(|| Value::from(spec.baudrate));
        obj.entry("flashMode")
            .or_insert_with(|| Value::String(spec.flash_mode.to_string()));
        obj.entry("flashFreq")
            .or_insert_with(|| Value::String(spec.flash_freq.to_string()));
        obj.entry("flashSize")
            .or_insert_with(|| Value::String(spec.flash_size.to_string()));
    }

    let mut tool = Esp32::new(peripheral_path, esp_config, user_data, tools);
    // Forward the session's abort request into the tool's own flag.
    let tool_abort = tool.abort_flag();
    let bridge = abort.clone();
    std::thread::spawn(move || {
        while !bridge.load(std::sync::atomic::Ordering::Relaxed) {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        tool_abort.store(true, std::sync::atomic::Ordering::Relaxed);
    });
    let staged = tool.stage_parts(&[(
        "micropython".to_string(),
        spec.bootloader_offset,
        image,
    )])?;
    for part in &staged {
        sendstd(
            &format!(
                "[micropython] flashing {} at 0x{:x}\n",
                part.name, part.offset
            ),
            None,
        );
    }
    let result = tool.flash_parts(spec.chip, &staged, sendstd);
    tool.cleanup(sendstd);
    result
}

/// Resolve the requested board, defaulting to the generic ESP32.
pub fn resolve_target(config: &Value) -> Result<Target, String> {
    match config.get("target").and_then(|v| v.as_str()) {
        Some(value) => {
            Target::parse(value).ok_or_else(|| format!("unsupported MicroPython target: {value}"))
        }
        None => Ok(Target::Esp32),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn defaults_to_generic_esp32() {
        assert_eq!(resolve_target(&json!({})).unwrap(), Target::Esp32);
    }

    #[test]
    fn resolves_each_requested_board() {
        assert_eq!(
            resolve_target(&json!({"target": "esp32-c3"})).unwrap(),
            Target::Esp32C3
        );
        assert_eq!(
            resolve_target(&json!({"target": "wroom"})).unwrap(),
            Target::Esp32Wroom1
        );
    }

    #[test]
    fn rejects_unknown_board() {
        let err = resolve_target(&json!({"target": "esp8266"})).unwrap_err();
        assert!(err.contains("esp8266"));
    }
}
