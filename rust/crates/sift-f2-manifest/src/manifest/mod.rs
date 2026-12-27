//! High-level WAL-transactional Format 2.0–2.5 `ManifestEngine` coordinating
//! Block 0 `MetaPage`, `FsmEngine`, 4-level CoW `PartDir`, `PartList` + F2.1
//! delta log pages, `PartTail`, `ScopeDir`, `TierDir`, `PackOwners`,
//! `ColDeltaDir`, and `KeyJournal`.
//!
//! Mirrors `src/core/f2/manifest/{manifest.c,part_edit.c,split.c,many.c,rehome.c}`.

pub mod edit;
mod split;

use sift_f2_fsm::{BlockLifecycleHooks, FsmEngine, NoopLifecycle, ShadowDiskLifecycle};
use sift_host::{BlockNo, ExtentRange, Host, RelHandle, ShadowDisk, SiftError};

use crate::bounds::{BoundBytes, ZERO_BOUND};
use crate::meta::{MetaPage, WriteFormatPolicy};
use crate::partdir::{ManifestRead, PartDirCaps, find_key_at, read_range};
use crate::tierdir::{TierDirCaps, TierOp};
use crate::wire::{
    SIFT_PARTLIST_DELTA_MAX_DEPTH, SiftColDeltaAnchor, SiftL0Bounds, SiftManifestScopeRef,
    SiftPartDesc, SiftPartitionEntry,
};

/// Single-partition edit specification mirroring `SiftManifestEdit`.
#[derive(Clone, Debug)]
pub struct ManifestEdit {
    pub part_id: u64,
    pub key_lo: BoundBytes,
    pub drop_gens: Vec<u64>,
    pub add_parts: Vec<SiftPartDesc>,
    pub update_parts: Vec<SiftPartDesc>,
    pub expect_parts: Option<Vec<SiftPartDesc>>,
    pub set_l0_slab: Option<(BlockNo, u32, u64)>,
    pub set_l0_bounds: Option<SiftL0Bounds>,
    pub set_pend_del: Option<(BlockNo, u32, u64)>,
    pub set_col_delta: Option<SiftColDeltaAnchor>,
    /// Force rewriting the partition's `PartList` as a fresh checkpoint (e.g., compaction or rehome).
    pub relist: bool,
    /// Allow appending a Format 2.1 `PartList` delta page instead of rewriting the checkpoint.
    pub allow_delta_log: bool,
    /// Retired data extents to quarantine via `FsmEngine::quarantine_extent`.
    pub release_extents: Vec<ExtentRange>,
    /// Retired structural pages (`PartTail` / `CDDR`) to route to `FsmEngine::retire_structural`.
    pub struct_release: Vec<BlockNo>,
    /// Scope directory updates to publish atomically in the same manifest commit.
    pub update_scopes: Vec<SiftManifestScopeRef>,
    /// Optional CAS precondition on `update_scopes`.
    pub expect_scopes: Option<Vec<SiftManifestScopeRef>>,
    pub relist_scopes: bool,
    /// Tier directory operations to publish atomically in the same manifest commit.
    pub tier_ops: Vec<TierOp>,
    /// Safe XID horizon for quarantined data extents.
    pub safe_xid: u64,
}

impl Default for ManifestEdit {
    fn default() -> Self {
        Self {
            part_id: 0,
            key_lo: ZERO_BOUND,
            drop_gens: Vec::new(),
            add_parts: Vec::new(),
            update_parts: Vec::new(),
            expect_parts: None,
            set_l0_slab: None,
            set_l0_bounds: None,
            set_pend_del: None,
            set_col_delta: None,
            relist: false,
            allow_delta_log: false,
            release_extents: Vec::new(),
            struct_release: Vec::new(),
            update_scopes: Vec::new(),
            expect_scopes: None,
            relist_scopes: false,
            tier_ops: Vec::new(),
            safe_xid: 0,
        }
    }
}

/// WAL-transactional Format 2.0–2.5 manifest coordinator.
#[derive(Debug)]
#[allow(dead_code)]
pub struct ManifestEngine<'a, H: Host, L: BlockLifecycleHooks + Copy = NoopLifecycle> {
    pub(crate) host: &'a H,
    pub(crate) rel: RelHandle,
    pub(crate) fsm: FsmEngine<'a, H, L>,
    pub(crate) lifecycle: L,
    pub(crate) dir_caps: PartDirCaps,
    pub(crate) tier_caps: TierDirCaps,
    pub(crate) policy: WriteFormatPolicy,
    pub(crate) delta_compact_depth: u16,
}

impl<'a, H: Host> ManifestEngine<'a, H, NoopLifecycle> {
    pub fn new(host: &'a H, rel: RelHandle) -> Self {
        Self::with_lifecycle(host, rel, NoopLifecycle)
    }
}

impl<'a> ManifestEngine<'a, ShadowDisk, ShadowDiskLifecycle<'a>> {}

impl<'a, H: Host, L: BlockLifecycleHooks + Copy> ManifestEngine<'a, H, L> {
    pub(crate) fn with_lifecycle(host: &'a H, rel: RelHandle, lifecycle: L) -> Self {
        Self {
            host,
            rel,
            fsm: FsmEngine::with_lifecycle(host, rel, lifecycle),
            lifecycle,
            dir_caps: PartDirCaps::default(),
            tier_caps: TierDirCaps::default(),
            policy: WriteFormatPolicy::default(),
            delta_compact_depth: SIFT_PARTLIST_DELTA_MAX_DEPTH as u16,
        }
    }

    #[inline]
    pub fn host(&self) -> &'a H {
        self.host
    }

    #[inline]
    pub const fn rel(&self) -> RelHandle {
        self.rel
    }

    #[inline]
    pub const fn lifecycle(&self) -> L {
        self.lifecycle
    }

    pub fn read_meta(&self) -> Result<MetaPage, SiftError> {
        MetaPage::read(self.host, self.rel, None, false)
    }

    pub fn find_key(
        &self,
        key: &BoundBytes,
    ) -> Result<(SiftPartitionEntry, u64, usize), SiftError> {
        let meta = self.read_meta()?;
        let (entry, pages) = find_key_at(self.host, self.rel, &meta, key)?;
        Ok((entry, meta.data.manifest_version, pages))
    }

    pub fn read_range(
        &self,
        qlo: Option<&BoundBytes>,
        qhi: Option<&BoundBytes>,
    ) -> Result<ManifestRead, SiftError> {
        let meta = self.read_meta()?;
        read_range(self.host, self.rel, &meta, qlo, qhi, false, false)
    }
}
