//! Shared by the local Arduino uploader and the compile worker.

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

const MARKER: &str = "// WINDIFY_COMPILE_PROFILE: ESP32_CLASSIC_HID_3_1_3";

/// Common baseline for classic ESP32 modules with 4 MB or more flash.
pub const SRC_KIT_FQBN: &str = "esp32:esp32:esp32:FlashMode=dio,FlashFreq=40,FlashSize=4M,PartitionScheme=huge_app,PSRAM=disabled";

/// Apply the SRC Kit memory baseline to saved board options as well as new ones.
pub fn normalize_src_kit_fqbn(fqbn: &str) -> String {
    if fqbn == "esp32" {
        return SRC_KIT_FQBN.to_owned();
    }
    if fqbn.split(':').take(3).ne(["esp32", "esp32", "esp32"]) {
        return fqbn.to_owned();
    }
    let baseline = SRC_KIT_FQBN.split(':').nth(3).unwrap();
    let mut options: Vec<&str> = fqbn
        .split(':')
        .nth(3)
        .unwrap_or("")
        .split(',')
        .filter(|option| !option.is_empty())
        .filter(|option| {
            let key = option.split('=').next().unwrap_or("").trim();
            !["FlashMode", "FlashFreq", "FlashSize", "PartitionScheme", "PSRAM"]
                .iter()
                .any(|baseline_key| key.eq_ignore_ascii_case(baseline_key))
        })
        .collect();
    options.extend(baseline.split(','));
    format!("esp32:esp32:esp32:{}", options.join(","))
}

pub struct ClassicHidProfile {
    pub config: PathBuf,
    pub sdk_property: OsString,
}

/// How the profile is selected for a sketch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProfileMode {
    /// The profile is only used when the sketch carries the marker. This is
    /// the mode for the boards that are not the SRC Kit.
    Marker,
    /// The profile is always used, whatever the sketch says. The SRC Kit
    /// ships with the Classic HID SDK as its default toolchain, so the
    /// DualShock 4 works without the student adding anything.
    Forced,
}

/// True when the profile root holds a complete Classic HID installation.
///
/// The check mirrors the one used to resolve the profile: the Arduino CLI
/// config, the pinned board platform, the Bluetooth library and the SDK
/// configuration that enables the HID host.
pub fn profile_is_installed(root: &Path) -> bool {
    let config = root.join("arduino-cli.yaml");
    let sdk = root.join("esp32");
    config.is_file()
        && root
            .join("arduino-data/packages/esp32/hardware/esp32/3.1.3/platform.txt")
            .is_file()
        && sdk.join("lib/libbt.a").is_file()
        && fs::read_to_string(sdk.join("sdkconfig")).is_ok_and(|config| {
            config
                .lines()
                .any(|line| line == "CONFIG_BT_HID_HOST_ENABLED=y")
        })
}

pub fn profile_for_sketch(
    source: &str,
    fqbn: &str,
    default_dir: &Path,
) -> Result<Option<ClassicHidProfile>, String> {
    profile_for_sketch_with_mode(source, fqbn, default_dir, ProfileMode::Marker)
}

/// Resolve the Classic HID profile for a sketch.
///
/// With `ProfileMode::Marker` the profile is only selected when the sketch
/// carries the marker line. With `ProfileMode::Forced` the profile is always
/// selected, which is what the SRC Kit needs: the profile ships as its
/// default toolchain, so the DualShock 4 works out of the box.
pub fn profile_for_sketch_with_mode(
    source: &str,
    fqbn: &str,
    default_dir: &Path,
    mode: ProfileMode,
) -> Result<Option<ClassicHidProfile>, String> {
    let root = std::env::var_os("WINDIFY_ESP32_CLASSIC_HID_PROFILE")
        .map(PathBuf::from)
        .unwrap_or_else(|| default_dir.to_path_buf());
    resolve_profile_at(source, fqbn, &root, mode)
}

/// Resolve the profile against an explicit root.
///
/// The root is passed in rather than read from the environment so the tests
/// can exercise a known-missing profile without depending on the machine the
/// tests run on.
pub fn resolve_profile_at(
    source: &str,
    fqbn: &str,
    root: &Path,
    mode: ProfileMode,
) -> Result<Option<ClassicHidProfile>, String> {
    if mode == ProfileMode::Marker
        && !source.lines().any(|line| line.trim() == MARKER)
    {
        return Ok(None);
    }
    if fqbn.split(':').take(3).ne(["esp32", "esp32", "esp32"]) {
        return Err("The DualShock 4 Controller block requires ESP32 NodeMCU.".into());
    }

    let root = root.to_path_buf();
    let config = root.join("arduino-cli.yaml");
    let sdk = root.join("esp32");
    let installed = profile_is_installed(&root);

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

/// Find the Classic HID profile in the first root that holds an install.
///
/// The roots are tried in order, so the most specific one (the SRC Kit's own
/// profile directory) wins over the shared one in the tools tree.
pub fn find_profile_at(
    source: &str,
    fqbn: &str,
    roots: &[PathBuf],
) -> Result<Option<ClassicHidProfile>, String> {
    if fqbn.split(':').take(3).ne(["esp32", "esp32", "esp32"]) {
        return Err("The DualShock 4 Controller block requires ESP32 NodeMCU.".into());
    }
    for root in roots {
        if profile_is_installed(root) {
            return resolve_profile_at(source, fqbn, root, ProfileMode::Forced);
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn src_kit_memory_baseline_is_idempotent_and_keeps_upload_options() {
        assert_eq!(normalize_src_kit_fqbn("esp32"), SRC_KIT_FQBN);
        assert_eq!(normalize_src_kit_fqbn("esp32:esp32:esp32"), SRC_KIT_FQBN);
        assert_eq!(normalize_src_kit_fqbn(SRC_KIT_FQBN), SRC_KIT_FQBN);
        let legacy = "esp32:esp32:esp32:FlashSize=8M,flashsize=16M,PSRAM=enabled,FlashFreq=80,FlashMode=qio,PartitionScheme=default_8MB,UploadSpeed=921600";
        let resolved = normalize_src_kit_fqbn(legacy);
        assert_eq!(resolved, SRC_KIT_FQBN.replacen("esp32:esp32:esp32:", "esp32:esp32:esp32:UploadSpeed=921600,", 1));
        assert_eq!(normalize_src_kit_fqbn(&resolved), resolved);
        for other in ["", "arduino:avr:uno", "esp32:esp32:esp32s3:FlashSize=16M"] {
            assert_eq!(normalize_src_kit_fqbn(other), other);
        }
    }

    /// A root that is guaranteed to hold no installed profile.
    ///
    /// The tests resolve against this root directly instead of going through
    /// the environment override, so they behave the same on a machine that
    /// has the Classic HID SDK installed and on one that has not.
    fn missing_root() -> PathBuf {
        PathBuf::from("missing-profile-does-not-exist")
    }

    #[test]
    fn selects_classic_hid_only_for_the_exact_marker() {
        let absent = missing_root();
        assert!(resolve_profile_at(
            "void setup() {}",
            "arduino:avr:uno",
            &absent,
            ProfileMode::Marker
        )
        .unwrap()
        .is_none());
        assert!(resolve_profile_at(
            "// WINDIFY_COMPILE_PROFILE: OTHER",
            "esp32:esp32:esp32",
            &absent,
            ProfileMode::Marker
        )
        .unwrap()
        .is_none());
        assert!(resolve_profile_at(MARKER, "esp32:esp32:esp32s3", &absent, ProfileMode::Marker)
            .err()
            .unwrap()
            .contains("NodeMCU"));
        assert!(
            resolve_profile_at(
                MARKER,
                "esp32:esp32:esp32:UploadSpeed=460800",
                &absent,
                ProfileMode::Marker
            )
            .err()
            .unwrap()
            .contains("Classic HID SDK")
        );
    }

    #[test]
    fn forced_mode_selects_the_profile_without_the_marker() {
        let absent = missing_root();
        // Without the marker the marker mode selects nothing.
        assert!(
            resolve_profile_at("void setup() {}", "esp32:esp32:esp32", &absent, ProfileMode::Marker)
                .unwrap()
                .is_none()
        );
        // The forced mode always asks for the profile, so a missing install
        // is reported instead of being silently ignored.
        let error = resolve_profile_at(
            "void setup() {}",
            "esp32:esp32:esp32",
            &absent,
            ProfileMode::Forced,
        )
        .err()
        .unwrap();
        assert!(error.contains("Classic HID SDK"));
    }

    #[test]
    fn forced_mode_rejects_a_non_classic_target() {
        let absent = missing_root();
        let error = resolve_profile_at(
            "void setup() {}",
            "esp32:esp32:esp32s3",
            &absent,
            ProfileMode::Forced,
        )
        .err()
        .unwrap();
        assert!(error.contains("NodeMCU"));
    }

    #[test]
    fn a_complete_install_is_recognised() {
        let root = std::env::temp_dir().join(format!(
            "classic-hid-profile-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(root.join("arduino-data/packages/esp32/hardware/esp32/3.1.3")).unwrap();
        fs::create_dir_all(root.join("esp32/lib")).unwrap();
        fs::write(root.join("arduino-cli.yaml"), "{}\n").unwrap();
        fs::write(
            root.join("arduino-data/packages/esp32/hardware/esp32/3.1.3/platform.txt"),
            "name=esp32\n",
        )
        .unwrap();
        fs::write(root.join("esp32/lib/libbt.a"), b"bt").unwrap();
        fs::write(
            root.join("esp32/sdkconfig"),
            "CONFIG_BT_HID_HOST_ENABLED=y\n",
        )
        .unwrap();

        assert!(
            profile_is_installed(&root),
            "A complete profile must be recognised"
        );
        let profile = resolve_profile_at(
            "void setup() {}",
            "esp32:esp32:esp32",
            &root,
            ProfileMode::Forced,
        )
        .unwrap()
        .expect("The forced mode must select an installed profile");
        assert_eq!(profile.config, root.join("arduino-cli.yaml"));
        assert!(
            profile
                .sdk_property
                .to_string_lossy()
                .starts_with("compiler.sdk.path="),
            "{:?}",
            profile.sdk_property
        );

        // A profile without the HID host enabled is not usable.
        fs::write(root.join("esp32/sdkconfig"), "CONFIG_BT_HID_HOST_ENABLED=n\n").unwrap();
        assert!(!profile_is_installed(&root));

        let _ = fs::remove_dir_all(root);
    }
}
