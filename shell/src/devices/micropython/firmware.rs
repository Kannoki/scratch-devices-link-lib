//! Locating the MicroPython image for a target.
//!
//! The image is looked up in three places, in order:
//!
//! 1. an explicit path in the request (`config.firmwarePath`),
//! 2. the on-disk cache `<user_data>/micropython/<target>/<asset>`,
//! 3. the bundled directory `<tools>/../firmwares/micropython/<target>/`.
//!
//! If none exists, [`ensure_firmware`] downloads the official image from
//! micropython.org into the cache. Downloads write to a temporary file and are
//! only renamed into place once complete, so a killed transfer never leaves a
//! truncated image that a later run would trust.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use super::target::TargetSpec;
use crate::devices::upload::SendStd;

/// Base URL for official MicroPython firmware.
pub const FIRMWARE_URL: &str = "https://micropython.org/resources/firmware/";

/// Where cached images live for a given target.
pub fn cache_dir(user_data: &Path, spec: &TargetSpec) -> PathBuf {
    user_data.join("micropython").join(spec.id)
}

/// Where bundled images live for a given target, beside the toolchain.
pub fn bundled_dir(tools: &Path, spec: &TargetSpec) -> PathBuf {
    tools
        .parent()
        .unwrap_or(tools)
        .join("firmwares")
        .join("micropython")
        .join(spec.id)
}

/// Find an existing image without touching the network.
pub fn find_firmware(
    user_data: &Path,
    tools: &Path,
    spec: &TargetSpec,
    explicit: Option<&Path>,
) -> Option<PathBuf> {
    if let Some(path) = explicit {
        if path.exists() {
            return Some(path.to_path_buf());
        }
    }
    let cached = cache_dir(user_data, spec).join(spec.firmware_asset);
    if cached.exists() {
        return Some(cached);
    }
    let bundled = bundled_dir(tools, spec).join(spec.firmware_asset);
    if bundled.exists() {
        return Some(bundled);
    }
    None
}

/// Return the image path, downloading it into the cache if necessary.
///
/// Blocking: callers run this on a worker thread.
pub fn ensure_firmware(
    user_data: &Path,
    tools: &Path,
    spec: &TargetSpec,
    explicit: Option<&Path>,
    sendstd: &mut SendStd,
) -> Result<PathBuf, String> {
    if let Some(path) = find_firmware(user_data, tools, spec, explicit) {
        sendstd(
            &format!("[micropython] using firmware {}\n", path.display()),
            None,
        );
        return Ok(path);
    }

    let dir = cache_dir(user_data, spec);
    fs::create_dir_all(&dir).map_err(|e| format!("cannot create firmware cache: {e}"))?;
    let final_path = dir.join(spec.firmware_asset);
    let tmp_path = dir.join(format!("{}.part", spec.firmware_asset));
    let url = format!("{}{}", FIRMWARE_URL, spec.firmware_asset);

    sendstd(&format!("[micropython] downloading {}\n", url), None);
    let response = ureq::get(&url)
        .call()
        .map_err(|e| format!("firmware download failed: {e}"))?;
    let mut bytes: Vec<u8> = Vec::new();
    std::io::Read::read_to_end(&mut response.into_reader(), &mut bytes)
        .map_err(|e| format!("firmware download failed: {e}"))?;
    if bytes.is_empty() {
        return Err("firmware download returned an empty image".to_string());
    }

    let mut file = fs::File::create(&tmp_path).map_err(|e| e.to_string())?;
    file.write_all(&bytes).map_err(|e| e.to_string())?;
    file.sync_all().ok();
    drop(file);
    fs::rename(&tmp_path, &final_path).map_err(|e| e.to_string())?;

    sendstd(
        &format!(
            "[micropython] cached firmware ({} bytes) at {}\n",
            bytes.len(),
            final_path.display()
        ),
        None,
    );
    Ok(final_path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::devices::micropython::target::Target;

    fn temp_root() -> PathBuf {
        std::env::temp_dir().join(format!("mp-fw-{}", uuid::Uuid::new_v4().simple()))
    }

    #[test]
    fn cached_image_is_preferred_over_bundled() {
        let root = temp_root();
        let user_data = root.join("user");
        let tools = root.join("tools");
        let spec = Target::Esp32C3.spec();
        fs::create_dir_all(cache_dir(&user_data, &spec)).unwrap();
        fs::create_dir_all(bundled_dir(&tools, &spec)).unwrap();
        fs::write(cache_dir(&user_data, &spec).join(spec.firmware_asset), b"cached").unwrap();
        fs::write(
            bundled_dir(&tools, &spec).join(spec.firmware_asset),
            b"bundled",
        )
        .unwrap();

        let found = find_firmware(&user_data, &tools, &spec, None).unwrap();
        assert_eq!(fs::read(found).unwrap(), b"cached");
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn bundled_image_is_used_when_cache_is_empty() {
        let root = temp_root();
        let user_data = root.join("user");
        let tools = root.join("tools");
        let spec = Target::Esp32.spec();
        fs::create_dir_all(bundled_dir(&tools, &spec)).unwrap();
        fs::write(
            bundled_dir(&tools, &spec).join(spec.firmware_asset),
            b"bundled",
        )
        .unwrap();

        let found = find_firmware(&user_data, &tools, &spec, None).unwrap();
        assert_eq!(fs::read(found).unwrap(), b"bundled");
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn explicit_path_wins_when_it_exists() {
        let root = temp_root();
        fs::create_dir_all(&root).unwrap();
        let explicit = root.join("custom.bin");
        fs::write(&explicit, b"explicit").unwrap();
        let spec = Target::Esp32Wroom1.spec();

        let found = find_firmware(
            &root.join("user"),
            &root.join("tools"),
            &spec,
            Some(&explicit),
        );
        assert_eq!(found, Some(explicit));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn missing_image_reports_none() {
        let root = temp_root();
        let spec = Target::Esp32.spec();
        assert_eq!(
            find_firmware(&root.join("user"), &root.join("tools"), &spec, None),
            None
        );
    }
}
