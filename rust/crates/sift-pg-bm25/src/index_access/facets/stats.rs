//! What the last searches for facets did, for the tests.

#[cfg(feature = "testing")]
use core::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// In the order in which `sift._test_read_stats` names them.
#[derive(Clone, Copy)]
pub(super) enum Stat {
    Binds,
    Chunks,
    DictionaryChunks,
    Superblocks,
    BufferOpens,
    BufferDocs,
    Terms,
    Ordered,
    Consumed,
    OrderMemoryKb,
    OrderDiskKb,
    PeakBytes,
    ColumnChunks,
    ColumnSuperblocks,
    Partials,
    Visits,
    Comparisons,
    Emitted,
    Nulls,
    SortKb,
    HandoffBytes,
    PartialDiskKb,
    FinalDiskKb,
    ColumnHits,
    ColumnMisses,
}

#[cfg(feature = "testing")]
pub(crate) const COUNT: usize = Stat::ColumnMisses as usize + 1;
#[cfg(feature = "testing")]
static STATS: [AtomicU64; COUNT] = [const { AtomicU64::new(0) }; COUNT];

pub(super) fn add(stat: Stat, count: u64) {
    #[cfg(feature = "testing")]
    STATS[stat as usize].fetch_add(count, Relaxed);
    #[cfg(not(feature = "testing"))]
    let _ = (stat, count);
}

pub(super) fn raise_to(stat: Stat, value: u64) {
    #[cfg(feature = "testing")]
    STATS[stat as usize].fetch_max(value, Relaxed);
    #[cfg(not(feature = "testing"))]
    let _ = (stat, value);
}

#[cfg(feature = "testing")]
pub(crate) fn read(reset: bool) -> [u64; COUNT] {
    core::array::from_fn(|i| if reset { STATS[i].swap(0, Relaxed) } else { STATS[i].load(Relaxed) })
}
