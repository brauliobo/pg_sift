//! PostgreSQL backend cache limit, LRU, and slot-pool FFI bindings.

#[cfg(feature = "host-pg")]
pub mod blocks;
pub mod limit;
pub mod lru;
pub mod slot;
