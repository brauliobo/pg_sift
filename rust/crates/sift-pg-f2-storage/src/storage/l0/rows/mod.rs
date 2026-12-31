//! The row buffer on the PostgreSQL side: filled from granules, lent to the part writer, written as slab batches.

mod batch;
mod cluster;
mod granule;
mod lend;
mod part;
mod wide;

pub use batch::slab_batches;
pub use cluster::cluster;
pub use granule::SlabGranules;
pub use lend::{LentRows, lend, show_rows};
pub(crate) use part::write_l0_part;
pub(crate) use wide::{
    disown_wide, has_wide, has_wide_of, host_of, note_orphans, release_wide, slab_wide_extents, spill_wide,
};
