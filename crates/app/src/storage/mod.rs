//! Persistence logic and channels (chip crates add the flash backend).

pub mod ab;
pub mod spi_nor;
pub mod state;

pub use state::*;
