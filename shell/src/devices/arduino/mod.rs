//! The Arduino toolchain wrapper: a sketch/build/profile object plus the CLI
//! environment it runs in.
//!
//! - [`upload`] compiles and flashes sketches.
//!
//! The package layout (what a complete tool package holds) lives with the
//! installer in [`crate::toolchain::package`], since installing and validating
//! the toolchain are the same concern.

pub mod upload;

pub use upload::init_cli_environment;
