//! Format 2.0–2.5 `SEC_KEY_MARKS` (`0x020D`, `"KMRK"` v1 & v2) encoder, builder,
//! verifier, concatenator, and 256-row frame-mask pruning.

pub mod builder;
pub mod enc;
pub mod reader;

pub use builder::*;
pub use enc::*;
pub use reader::*;
