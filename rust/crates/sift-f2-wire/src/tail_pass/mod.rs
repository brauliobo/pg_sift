//! What a VACUUM or maintenance pass does about the holders that pin a file's
//! high-water mark: rehoming the metadata slabs, moving parts and scopes down,
//! and how much of a partition list one window may take.

pub mod admit;
pub mod collect;
pub mod rehome;
pub mod relocate;
