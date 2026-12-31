//! The row buffer on the PostgreSQL side: filled from granules, lent to the part writer, written as slab batches.

mod batch;
mod cluster;
mod lend;
mod wide;

pub use batch::slab_batches;
pub use cluster::cluster;
pub use lend::{LentRows, lend};
pub(crate) use wide::{disown_wide, has_wide, has_wide_of, host_of, note_orphans, release_wide, spill_wide};
