//! Shared by the local Arduino uploader and the compile worker.

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

const MARKER: &str = "// WINDIFY_COMPILE_PROFILE: ESP32_CLASSIC_HID_3_1_3";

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
