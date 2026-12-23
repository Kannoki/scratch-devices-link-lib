//! Board runtimes: compiling and flashing firmware onto connected devices.
//!
//! - [`arduino`]: the Arduino CLI wrapper (compile, upload, sketch layout).
//! - [`micropython`]: MicroPython firmware flashing for ESP32-family boards.
//! - [`upload`]: shared upload primitives (esptool runner, limits, results).
//!
//! Layering inside this directory is one-way: `micropython` and `arduino`
//! depend on `upload`, never the reverse.

pub mod arduino;
pub mod micropython;
pub mod upload;
