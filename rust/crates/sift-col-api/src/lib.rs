#![forbid(unsafe_code)]

//! Format-neutral column API (`sift-col-api`).
//!
//! Pure, format-independent vocabulary shared by `sift-f1-*`, `sift-f2-*`,
//! `sift-agg-*`, and `sift-col-am` (`src/col/api/`).

pub mod agg_join;
pub mod format;
pub mod ident;
pub mod journal;
pub mod predicate;
pub mod rel;
pub mod schema;
pub mod source;

pub use format::*;
pub use ident::*;
pub use journal::*;
pub use predicate::*;
pub use rel::*;
pub use schema::*;
pub use source::*;
