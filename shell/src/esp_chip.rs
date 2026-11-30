//! ESP chip family registry.
//!
//! Maps a USB interface (VID/PID) to the Espressif chip family behind it, so
//! the link server can tell an ESP32-S3 native-USB (OTG) board apart from a
//! classic ESP32 sitting behind a USB-to-UART bridge (CP2102/CH340/CH9102).
//!
//! The distinction is load-bearing:
//! - native USB (OTG) ports re-enumerate on reset and need no vendor driver;
//! - UART-bridge ports keep their COM number but need the bridge driver, and
//!   the classic ESP32 needs the DTR/RTS auto-reset dance handled by esptool.

/// A known ESP chip family.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EspChip {
    /// Classic ESP32 (e.g. NodeMCU-32S / ESP32 Dev Module). USB-to-UART bridge.
    Esp32,
    /// ESP32-S3. Either native USB (OTG) or behind a bridge.
    Esp32S3,
    /// ESP32-C3. Either native USB (USB-Serial-JTAG) or behind a bridge.
    Esp32C3,
    /// ESP32-S2. Either native USB or behind a bridge.
    Esp32S2,
    /// ESP32-C6 / other newer variants.
    Esp32C6,
}

impl EspChip {
    /// The `esptool --chip` name for this family.
    pub fn esptool_name(self) -> &'static str {
        match self {
            EspChip::Esp32 => "esp32",
            EspChip::Esp32S3 => "esp32s3",
            EspChip::Esp32C3 => "esp32c3",
            EspChip::Esp32S2 => "esp32s2",
            EspChip::Esp32C6 => "esp32c6",
        }
    }

    /// The Arduino FQBN board id for this family.
    pub fn arduino_board_id(self) -> &'static str {
        match self {
            EspChip::Esp32 => "esp32",
            EspChip::Esp32S3 => "esp32s3",
            EspChip::Esp32C3 => "esp32c3",
            EspChip::Esp32S2 => "esp32s2",
            EspChip::Esp32C6 => "esp32c6",
        }
    }

    /// Human-readable family name, used in the discovery payload.
    pub fn display_name(self) -> &'static str {
        match self {
            EspChip::Esp32 => "ESP32",
            EspChip::Esp32S3 => "ESP32-S3",
            EspChip::Esp32C3 => "ESP32-C3",
            EspChip::Esp32S2 => "ESP32-S2",
            EspChip::Esp32C6 => "ESP32-C6",
        }
    }

    /// Parse an `esptool --chip` name back into a chip family.
    pub fn from_esptool_name(name: &str) -> Option<EspChip> {
        match name.trim().to_ascii_lowercase().as_str() {
            "esp32" => Some(EspChip::Esp32),
            "esp32s3" => Some(EspChip::Esp32S3),
            "esp32c3" => Some(EspChip::Esp32C3),
            "esp32s2" => Some(EspChip::Esp32S2),
            "esp32c6" => Some(EspChip::Esp32C6),
            _ => None,
        }
    }
}

/// Espressif native-USB vendor id.
pub const ESP_VENDOR_ID: &str = "303A";

/// Espressif native-USB product ids, per family.
///
/// - `1001` — USB-Serial-JTAG (S3/C3/C6/S2 running the stock USB stack).
/// - `0002` — CDC-only descriptor (S3 in "USB CDC On Boot" mode).
pub const ESP_NATIVE_USB_PRODUCT_IDS: &[(&str, EspChip)] =
    &[("1001", EspChip::Esp32S3), ("0002", EspChip::Esp32S3)];

/// USB-to-UART bridges commonly found on ESP32 dev boards.
///
/// The bridge itself does not identify the chip — a CP2102 could be on an
/// S3, an S2 or a classic ESP32. The chip is therefore reported as unknown
/// for these, and refined later from the configured FQBN.
pub const ESP_UART_BRIDGE_PRODUCT_IDS: &[(&str, &str)] = &[
    // CP2102
    ("10C4", "EA60"),
    // CH340
    ("1A86", "7523"),
    // CH343
    ("1A86", "55D3"),
    // CH9102
    ("1A86", "55D4"),
    // FTDI FT232
    ("0403", "6001"),
];

/// The chip family for a native-USB (Espressif OTG) interface, if known.
pub fn native_usb_chip(vendor_id: &str, product_id: &str) -> Option<EspChip> {
    if !vendor_id.eq_ignore_ascii_case(ESP_VENDOR_ID) {
        return None;
    }
    ESP_NATIVE_USB_PRODUCT_IDS
        .iter()
        .find(|(pid, _)| pid.eq_ignore_ascii_case(product_id))
        .map(|(_, chip)| *chip)
}

/// True when the interface is a USB-to-UART bridge commonly used on ESP32
/// boards (CP2102 / CH340 / CH343 / CH9102 / FTDI).
///
/// Bridges are chip-agnostic — a CP2102 could sit on an S3, an S2 or a classic
/// ESP32 — so this only answers "is this a bridge", not "which chip".
pub fn is_esp_uart_bridge(vendor_id: &str, product_id: &str) -> bool {
    let vendor = vendor_id.trim().to_ascii_uppercase();
    let product = product_id.trim().to_ascii_uppercase();
    ESP_UART_BRIDGE_PRODUCT_IDS
        .iter()
        .any(|(v, p)| *v == vendor && *p == product)
}

/// The chip family implied by an Arduino FQBN, if it is an ESP32 target.
pub fn chip_from_fqbn(fqbn: &str) -> Option<EspChip> {
    let lower = fqbn.to_ascii_lowercase();
    if !lower.starts_with("esp32:") {
        return None;
    }
    if lower.contains("esp32s3") {
        Some(EspChip::Esp32S3)
    } else if lower.contains("esp32c3") {
        Some(EspChip::Esp32C3)
    } else if lower.contains("esp32c6") {
        Some(EspChip::Esp32C6)
    } else if lower.contains("esp32s2") {
        Some(EspChip::Esp32S2)
    } else if lower.contains("esp32") {
        Some(EspChip::Esp32)
    } else {
        None
    }
}

/// True when the chip exposes a native USB interface that re-enumerates on
/// reset (and therefore needs no vendor driver).
pub fn has_native_usb(chip: EspChip) -> bool {
    matches!(
        chip,
        EspChip::Esp32S3 | EspChip::Esp32C3 | EspChip::Esp32S2 | EspChip::Esp32C6
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_native_usb_product_ids_to_s3() {
        assert_eq!(native_usb_chip("303A", "1001"), Some(EspChip::Esp32S3));
        assert_eq!(native_usb_chip("303A", "0002"), Some(EspChip::Esp32S3));
        assert_eq!(native_usb_chip("10C4", "EA60"), None);
    }

    #[test]
    fn detects_uart_bridges() {
        assert!(is_esp_uart_bridge("10C4", "EA60"));
        assert!(is_esp_uart_bridge("1A86", "7523"));
        assert!(is_esp_uart_bridge("1A86", "55D3"));
        assert!(is_esp_uart_bridge("1A86", "55D4"));
        assert!(!is_esp_uart_bridge("303A", "1001"));
        assert!(!is_esp_uart_bridge("", ""));
    }

    #[test]
    fn derives_chip_from_fqbn() {
        assert_eq!(chip_from_fqbn("esp32:esp32:esp32"), Some(EspChip::Esp32));
        assert_eq!(
            chip_from_fqbn("esp32:esp32:esp32s3:FlashSize=16M"),
            Some(EspChip::Esp32S3)
        );
        assert_eq!(chip_from_fqbn("arduino:avr:uno"), None);
    }

    #[test]
    fn classic_esp32_has_no_native_usb() {
        assert!(!has_native_usb(EspChip::Esp32));
        assert!(has_native_usb(EspChip::Esp32S3));
    }
}
