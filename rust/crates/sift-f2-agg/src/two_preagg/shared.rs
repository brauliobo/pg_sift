//! Multi-arm `TwoSharedScan` with `'static` `OwnedColVec`-backed `SharedDimCache`,
//! opaque `SharedSelId` tokens, `Arc<DerivedListPart>` MVCC validation, and
//! parallel pre-aggregate folding (`src/col/f2/agg/two_preagg_{shared,derived,par}*.c`).
//!
//! Eliminates `dd976af412` and `87eab21beb` by construction:
//! 1. `SharedDimCache` stores `Arc<OwnedColVec>` (`'static`) — never a borrowed
//!    `ColVec<'arm>` or `StrView<'arm>`.
//! 2. `SharedDimKey` takes a mandatory [`SharedSelId`] so arms with narrower vs
//!    wider selection masks can NEVER alias each other's cached dimension vectors.
//! 3. Uses dynamic `HashMap` keyed by `(part_gen, granule_id, col_idx, sel_id)`
//!    with no 16-partition fixed array overflow cliff.

/// Opaque selection token indexing into [`TwoSharedScan::sel_cache`].
///
/// Two arms with different active cell selections get distinct `SharedSelId`s,
/// making selection-mask aliasing in [`SharedDimCache`] unrepresentable.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Ord, PartialOrd)]
pub struct SharedSelId(pub u32);

/// Non-aliasing key for [`SharedDimCache`].
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub struct SharedDimKey {
    pub part_gen: u64,
    pub granule_id: u32,
    pub col_idx: u16,
    pub sel_id: SharedSelId,
}
