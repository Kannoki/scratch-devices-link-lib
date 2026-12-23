//! MicroPython firmware flashing for ESP32-family boards.
//!
//! This module sits above [`crate::devices::upload`]: it decides *which* MicroPython
//! image a board needs and at which offset, then hands that layout to the
//! shared esptool runner. Nothing in `upload` or `paths` imports it.
//!
//! - [`target`]: the board catalog (chip, offsets, flash settings, asset).
//! - [`firmware`]: locating or downloading the official image into a cache.
//! - [`build`]: the flash job driven by a `uploadMicroPython` request.

pub mod build;
pub mod firmware;
pub mod target;

pub use build::run as run_micropython;
pub use target::Target;
