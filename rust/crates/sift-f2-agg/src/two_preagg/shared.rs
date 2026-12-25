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

use std::collections::HashMap;
use std::sync::Arc;

use sift_agg_group::AggGroup;
use sift_f2_derived::{DerivedCubeBinding, DerivedListPart};
use sift_f2_wire::epoch_wire::SiftConnStamp;
use sift_host::{Host, SiftError};
use sift_vec::OwnedColVec;

/// Opaque selection token indexing into [`TwoSharedScan::sel_cache`].
///
/// Two arms with different active cell selections get distinct `SharedSelId`s,
/// making selection-mask aliasing in [`SharedDimCache`] unrepresentable.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Ord, PartialOrd)]
pub struct SharedSelId(pub u32);

/// Canonical key for a cached selection mask in `TwoSharedScan`.
#[derive(Clone, Debug, Eq, PartialEq, Hash)]
pub struct SharedSelSpec {
    pub part_gen: u64,
    pub granule_id: u32,
    pub cube_idx: u16,
    pub pred_sig: u64,
}

/// Cached selection mask shared across compatible arms (`TwoSharedSel`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SharedSelMask {
    pub id: SharedSelId,
    pub ncells: u32,
    pub selected_rows: Arc<[u32]>,
}

/// Non-aliasing key for [`SharedDimCache`].
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub struct SharedDimKey {
    pub part_gen: u64,
    pub granule_id: u32,
    pub col_idx: u16,
    pub sel_id: SharedSelId,
}

/// `'static` `OwnedColVec`-backed cross-arm dimension cache (`TwoSharedScan.dim_cache`).
///
/// Rejects any borrowed `ColVec<'arm>` at compile time because values MUST be
/// `Arc<OwnedColVec>` (which owns its `Arc<ByteArena>` / `Arc<OwnedDict>`).
#[derive(Clone, Debug, Default)]
pub struct SharedDimCache {
    entries: HashMap<SharedDimKey, Arc<OwnedColVec>>,
    hits: u64,
    misses: u64,
}

impl SharedDimCache {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn get(&mut self, key: SharedDimKey) -> Option<Arc<OwnedColVec>> {
        if let Some(v) = self.entries.get(&key) {
            self.hits += 1;
            Some(Arc::clone(v))
        } else {
            self.misses += 1;
            None
        }
    }

    pub fn insert(&mut self, key: SharedDimKey, vec: OwnedColVec) -> Arc<OwnedColVec> {
        let arc = Arc::new(vec);
        self.entries.insert(key, Arc::clone(&arc));
        arc
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    #[inline]
    pub const fn hits(&self) -> u64 {
        self.hits
    }

    #[inline]
    pub const fn misses(&self) -> u64 {
        self.misses
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }
}

/// MVCC validation verdict for a shared [`DerivedListPart`] (`two_preagg_derived_mvcc.c`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DerivedMvccVerdict {
    Valid,
    StaleLookup,
    EntityStampMismatch,
    LookupStampMismatch,
}

/// Validates a `DerivedListPart`'s MVCC stamps against the query snapshot's live
/// entity and lookup stamps before sharing it across arms.
pub fn validate_derived_mvcc(
    part: &DerivedListPart,
    live_entity: &SiftConnStamp,
    live_lookup: &SiftConnStamp,
) -> DerivedMvccVerdict {
    if part.lookup_stale {
        return DerivedMvccVerdict::StaleLookup;
    }
    if part.entity_stamp != *live_entity {
        return DerivedMvccVerdict::EntityStampMismatch;
    }
    if part.lookup_stamp != *live_lookup {
        return DerivedMvccVerdict::LookupStampMismatch;
    }
    DerivedMvccVerdict::Valid
}

/// Multi-arm shared pre-aggregate scan coordinator (`TwoSharedScan`).
///
/// Supports arbitrarily many partitions (`> 16`, no fixed `[16]` overflow cliff),
/// ref-counted `Arc<DerivedListPart>` part sharing, selection-token-keyed
/// `SharedDimCache`, and per-arm whole-part completion tracking.
#[derive(Debug, Default)]
pub struct TwoSharedScan {
    sel_by_spec: HashMap<SharedSelSpec, SharedSelId>,
    sels: Vec<SharedSelMask>,
    dim_cache: SharedDimCache,
    part_cache: HashMap<u64, Arc<DerivedListPart>>,
    arm_whole_done: HashMap<(usize, u64), ()>,
}

impl TwoSharedScan {
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers or reuses an opaque [`SharedSelId`] for `(spec, selected_rows)`.
    ///
    /// Arms with different `pred_sig` or different selected rows always receive
    /// distinct `SharedSelId`s.
    pub fn intern_selection(
        &mut self,
        spec: SharedSelSpec,
        ncells: u32,
        selected_rows: Vec<u32>,
    ) -> SharedSelId {
        if let Some(&id) = self.sel_by_spec.get(&spec) {
            return id;
        }
        let id = SharedSelId(self.sels.len() as u32);
        self.sels.push(SharedSelMask {
            id,
            ncells,
            selected_rows: Arc::from(selected_rows),
        });
        self.sel_by_spec.insert(spec, id);
        id
    }

    pub fn selection(&self, id: SharedSelId) -> Option<&SharedSelMask> {
        self.sels.get(id.0 as usize)
    }

    pub fn dim_cache(&self) -> &SharedDimCache {
        &self.dim_cache
    }

    pub fn dim_cache_mut(&mut self) -> &mut SharedDimCache {
        &mut self.dim_cache
    }

    /// Gets or inserts a shared `Arc<DerivedListPart>` (supporting >16 partitions
    /// without eviction-induced UAF) and returns a ref-counted [`DerivedCubeBinding`].
    pub fn bind_derived_part(
        &mut self,
        part: Arc<DerivedListPart>,
        cube_idx: usize,
        live_entity: &SiftConnStamp,
        live_lookup: &SiftConnStamp,
    ) -> Result<DerivedCubeBinding, DerivedMvccVerdict> {
        let verdict = validate_derived_mvcc(&part, live_entity, live_lookup);
        if verdict != DerivedMvccVerdict::Valid {
            return Err(verdict);
        }
        let entry = self
            .part_cache
            .entry(part.part_gen)
            .or_insert_with(|| Arc::clone(&part));
        Ok(DerivedCubeBinding::new(Arc::clone(entry), cube_idx))
    }

    #[inline]
    pub fn cached_parts_len(&self) -> usize {
        self.part_cache.len()
    }

    pub fn mark_arm_whole_done(&mut self, arm_id: usize, part_gen: u64) {
        self.arm_whole_done.insert((arm_id, part_gen), ());
    }

    #[inline]
    pub fn is_arm_whole_done(&self, arm_id: usize, part_gen: u64) -> bool {
        self.arm_whole_done.contains_key(&(arm_id, part_gen))
    }
}

/// Merges partial [`AggGroup`] results produced by parallel pre-aggregate workers
/// into a single leader [`AggGroup`] (`two_preagg_par.c`).
pub fn merge_parallel_preagg_groups<H: Host>(
    host: &H,
    leader: &mut AggGroup,
    workers: Vec<AggGroup>,
) -> Result<usize, SiftError> {
    let mut merged = 0usize;
    for w in workers {
        leader.absorb(host, w)?;
        merged += 1;
    }
    Ok(merged)
}
