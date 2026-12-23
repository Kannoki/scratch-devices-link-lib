//! Board catalog for MicroPython flashing.
//!
//! One entry per supported board carries everything the flasher needs: the
//! esptool chip name, the offset the MicroPython image is written to, the
//! flash geometry esptool should assume, and the official firmware asset name.
//! Keeping this in one table means a new board is a single data row, not a new
//! branch in the flashing code.

use serde::Serialize;

/// A supported MicroPython board.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    /// ESP32-WROOM-1 (classic ESP32, 4 MB, USB-UART bridge).
    Esp32Wroom1,
    /// Generic ESP32 / NodeMCU-class board.
    Esp32,
    /// ESP32-C3 (RISC-V, native USB-Serial-JTAG).
    Esp32C3,
}

/// Everything the flasher needs to know about a [`Target`].
#[derive(Debug, Clone, Serialize)]
pub struct TargetSpec {
    /// Stable identifier used on the wire (`"esp32-wroom-1"`, ...).
    pub id: &'static str,
    /// Human-readable board name.
    pub label: &'static str,
    /// esptool `--chip` value.
    pub chip: &'static str,
    /// Offset the MicroPython image is written to (bootloader lives here).
    pub bootloader_offset: u64,
    /// Offset of the partition table (for split layouts).
    pub partitions_offset: u64,
    /// Offset of the application image (for split layouts).
    pub app_offset: u64,
    /// Default esptool baud rate.
    pub baudrate: u64,
    pub flash_mode: &'static str,
    pub flash_freq: &'static str,
    pub flash_size: &'static str,
    /// Official firmware file name, as published by micropython.org.
    pub firmware_asset: &'static str,
}

impl Target {
    /// Every supported target, in menu order.
    pub const ALL: [Target; 3] = [Target::Esp32Wroom1, Target::Esp32, Target::Esp32C3];

    pub fn spec(self) -> TargetSpec {
        match self {
            Target::Esp32Wroom1 => TargetSpec {
                id: "esp32-wroom-1",
                label: "ESP32-WROOM-1",
                chip: "esp32",
                bootloader_offset: 0x1000,
                partitions_offset: 0x8000,
                app_offset: 0x10000,
                baudrate: 460800,
                flash_mode: "dio",
                flash_freq: "40m",
                flash_size: "4MB",
                firmware_asset: "ESP32_GENERIC-20241129-v1.24.1.bin",
            },
            Target::Esp32 => TargetSpec {
                id: "esp32",
                label: "ESP32",
                chip: "esp32",
                bootloader_offset: 0x1000,
                partitions_offset: 0x8000,
                app_offset: 0x10000,
                baudrate: 460800,
                flash_mode: "dio",
                flash_freq: "40m",
                flash_size: "4MB",
                firmware_asset: "ESP32_GENERIC-20241129-v1.24.1.bin",
            },
            Target::Esp32C3 => TargetSpec {
                id: "esp32-c3",
                label: "ESP32-C3",
                chip: "esp32c3",
                bootloader_offset: 0x0,
                partitions_offset: 0x8000,
                app_offset: 0x10000,
                baudrate: 460800,
                flash_mode: "dio",
                flash_freq: "40m",
                flash_size: "4MB",
                firmware_asset: "ESP32_GENERIC_C3-20241129-v1.24.1.bin",
            },
        }
    }

    /// Resolve a wire identifier (or a loose alias) to a target.
    pub fn parse(value: &str) -> Option<Target> {
        let normalized = value.trim().to_ascii_lowercase();
        match normalized.as_str() {
            "esp32-wroom-1" | "wroom" | "wroom1" | "esp32wroom1" | "esp32-wroom" => {
                Some(Target::Esp32Wroom1)
            }
            "esp32" | "esp32-otg" | "esp32dev" => Some(Target::Esp32),
            "esp32-c3" | "esp32c3" | "c3" => Some(Target::Esp32C3),
            _ => None,
        }
    }

    /// Every target as JSON for client discovery.
    pub fn catalog() -> serde_json::Value {
        serde_json::json!({
            "targets": Target::ALL.iter().map(|t| t.spec()).collect::<Vec<_>>()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn c3_image_starts_at_zero_and_classic_at_0x1000() {
        assert_eq!(Target::Esp32C3.spec().bootloader_offset, 0x0);
        assert_eq!(Target::Esp32Wroom1.spec().bootloader_offset, 0x1000);
        assert_eq!(Target::Esp32.spec().bootloader_offset, 0x1000);
    }

    #[test]
    fn c3_uses_its_own_chip_and_asset() {
        let c3 = Target::Esp32C3.spec();
        assert_eq!(c3.chip, "esp32c3");
        assert!(c3.firmware_asset.contains("C3"));
        assert_eq!(Target::Esp32Wroom1.spec().chip, "esp32");
    }

    #[test]
    fn aliases_resolve_to_the_same_target() {
        assert_eq!(Target::parse("WROOM"), Some(Target::Esp32Wroom1));
        assert_eq!(Target::parse("esp32-c3"), Some(Target::Esp32C3));
        assert_eq!(Target::parse("ESP32"), Some(Target::Esp32));
        assert_eq!(Target::parse("nope"), None);
    }

    #[test]
    fn catalog_lists_every_target() {
        let catalog = Target::catalog();
        assert_eq!(catalog["targets"].as_array().unwrap().len(), 3);
    }
}
