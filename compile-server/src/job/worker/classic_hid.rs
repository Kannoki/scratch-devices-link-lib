//! Shared by the local Arduino uploader and the compile worker.

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

const MARKER: &str = "// WINDIFY_COMPILE_PROFILE: ESP32_CLASSIC_HID_3_1_3";

pub struct ClassicHidProfile {
    pub config: PathBuf,
    pub sdk_property: OsString,
}

pub fn profile_for_sketch(
    source: &str,
    fqbn: &str,
    default_dir: &Path,
) -> Result<Option<ClassicHidProfile>, String> {
    if !source.lines().any(|line| line.trim() == MARKER) {
        return Ok(None);
    }
    if fqbn.split(':').take(3).ne(["esp32", "esp32", "esp32"]) {
        return Err("The DualShock 4 Controller block requires ESP32 NodeMCU.".into());
    }

    let root = std::env::var_os("WINDIFY_ESP32_CLASSIC_HID_PROFILE")
        .map(PathBuf::from)
        .unwrap_or_else(|| default_dir.to_path_buf());
    let config = root.join("arduino-cli.yaml");
    let sdk = root.join("esp32");
    let installed = config.is_file()
        && root
            .join("arduino-data/packages/esp32/hardware/esp32/3.1.3/platform.txt")
            .is_file()
        && sdk.join("lib/libbt.a").is_file()
        && fs::read_to_string(sdk.join("sdkconfig")).is_ok_and(|config| {
            config
                .lines()
                .any(|line| line == "CONFIG_BT_HID_HOST_ENABLED=y")
        });

    if !installed {
        return Err(format!(
            "DualShock 4 requires the Windify ESP32 Classic HID SDK (Arduino ESP32 3.1.3). Install the profile at {} or set WINDIFY_ESP32_CLASSIC_HID_PROFILE.",
            root.display()
        ));
    }

    let mut sdk_property = OsString::from("compiler.sdk.path=");
    sdk_property.push(sdk);
    Ok(Some(ClassicHidProfile {
        config,
        sdk_property,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selects_classic_hid_only_for_the_exact_marker() {
        let absent = Path::new("missing-profile");
        assert!(
            profile_for_sketch("void setup() {}", "arduino:avr:uno", absent)
                .unwrap()
                .is_none()
        );
        assert!(profile_for_sketch(
            "// WINDIFY_COMPILE_PROFILE: OTHER",
            "esp32:esp32:esp32",
            absent
        )
        .unwrap()
        .is_none());
        assert!(profile_for_sketch(MARKER, "esp32:esp32:esp32s3", absent)
            .err()
            .unwrap()
            .contains("NodeMCU"));
        assert!(
            profile_for_sketch(MARKER, "esp32:esp32:esp32:UploadSpeed=460800", absent)
                .err()
                .unwrap()
                .contains("Classic HID SDK")
        );
    }
}
