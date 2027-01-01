//! The interface to the server process: function arguments and results, the local SQL connection, mapped files.
//! Everything above this module is safe Rust.
#![allow(unsafe_code)]

mod abi;
mod connection;
#[cfg(feature = "plugin")]
mod exports;
pub mod function;
mod map;
mod process;
#[cfg(feature = "plugin")]
mod program;

pub use connection::{Connection, Row};
pub use function::{Aggregate, Args, Function, Kind, Signature, Value};
pub use map::MappedFile;
pub(crate) use map::map_failed;
pub use process::data_home;
