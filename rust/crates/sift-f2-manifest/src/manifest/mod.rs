//! High-level WAL-transactional Format 2.0–2.5 `ManifestEngine` coordinating
//! Block 0 `MetaPage`, `FsmEngine`, 4-level CoW `PartDir`, `PartList` + F2.1
//! delta log pages, `PartTail`, `ScopeDir`, `TierDir`, `PackOwners`,
//! `ColDeltaDir`, and `KeyJournal`.
//!
//! Mirrors `src/core/f2/manifest/{manifest.c,part_edit.c,split.c,many.c,rehome.c}`.

pub mod edit;
mod split;

use core::cmp::Ordering;
use std::collections::{HashMap, HashSet};

use sift_f2_fsm::{
    BlockLifecycleHooks, FsmEngine, FsmHorizons, FsmRootPage, NoopLifecycle, SIFT_FSM_SLAB_FIRST,
    ShadowDiskLifecycle,
};
use sift_f2_wire::caps::{
    SIFT_COMPAT_COL_DELTA_DIR, SIFT_COMPAT_FSM_STRUCT_Q, SIFT_COMPAT_PACK_OWNERS,
    SIFT_COMPAT_PART_L1_COUNT, SIFT_COMPAT_PART_TAIL, SIFT_COMPAT_REMOTE_PARTS, SIFT_F2_FMT_2_3,
    SIFT_F21_LOG_MANIFEST, SIFT_F23_CDDIR_V2, SIFT_F23_PTAL_V2, SIFT_F24_REMOTE_OBJECT_V2,
    SIFT_META_FLAG_L0_COUNT, SIFT_ROCOMPAT_FSM_ROOT_V2, SiftAmKind,
};
use sift_f2_wire::page::{BLCKSZ, SIFT_FSM_BLKNO, SIFT_METAPAGE_BLKNO};
use sift_host::{
    BlockNo, BlockOwnerKind, CommitProof, ExtentRange, Host, RelHandle, ShadowDisk, SiftError,
    SiftPageValidator, XlogGuard,
};

use crate::bounds::{BoundBytes, ZERO_BOUND, bound_cmp, bound_inf};
use crate::meta::{MetaPage, WriteFormatPolicy};
use crate::owners::{OwnerEdit, apply_owner_edits};
use crate::part_tail::{PartTailView, alloc_and_write_part_tail, read_part_tail};
use crate::partdir::{
    ManifestRead, PartDirCaps, build_initial_partdir_root, build_partdir_tree,
    collect_all_partdir_blocks, cow_update_single_entry, find_key_at, read_range,
};
use crate::partlist::{
    delta_fits, fold_entry, peek_partlist_head, read_partlist, write_partlist_checkpoint,
    write_partlist_delta,
};
use crate::scopedir::{merge_scope_refs, read_scope_dir, write_scope_dir};
use crate::tierdir::{TierDirCaps, TierOp, apply_tier_ops};
use crate::wire::{
    SIFT_CDLA_INDEXED_DIR, SIFT_FIRST_SLAB_BLKNO, SIFT_META_INLINE_MAX_PARTS, SIFT_PART_EXT_REMOTE,
    SIFT_PART_FLAG_PACKED_SLOT, SIFT_PART_TAIL_VER, SIFT_PARTENTRY_HAS_COL_DELTA,
    SIFT_PARTLIST_DELTA_MAX_DEPTH, SiftColDeltaAnchor, SiftL0Bounds, SiftManifestScopeRef,
    SiftPartDesc, SiftPartitionEntry, part_pack_slot,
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

/// Multi-partition batch edit (`PartEditBatch`) committed atomically in one Block 0 swap.
#[derive(Clone, Debug, Default)]
pub struct PartEditBatch {
    pub edits: Vec<ManifestEdit>,
    pub update_scopes: Vec<SiftManifestScopeRef>,
    pub expect_scopes: Option<Vec<SiftManifestScopeRef>>,
    pub relist_scopes: bool,
    pub tier_ops: Vec<TierOp>,
    pub release_extents: Vec<ExtentRange>,
    pub struct_release: Vec<BlockNo>,
    pub safe_xid: u64,
}

/// Result of a committed manifest mutation.
#[derive(Debug)]
pub struct CommitResult {
    pub manifest_version: u64,
    pub scope_applied: bool,
    pub retired_struct_blocks: Vec<BlockNo>,
    pub proof: CommitProof,
}

/// WAL-transactional Format 2.0–2.5 manifest coordinator.
#[derive(Debug)]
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

impl<'a> ManifestEngine<'a, ShadowDisk, ShadowDiskLifecycle<'a>> {
    /// Creates a `ManifestEngine` bound to a `ShadowDisk` with full O(1) lifecycle verification.
    pub fn on_shadow_disk(disk: &'a ShadowDisk, rel: RelHandle) -> Self {
        let lc = ShadowDiskLifecycle::new(disk);
        Self::with_lifecycle(disk, rel, lc)
    }
}

impl<'a, H: Host, L: BlockLifecycleHooks + Copy> ManifestEngine<'a, H, L> {
    pub fn with_lifecycle(host: &'a H, rel: RelHandle, lifecycle: L) -> Self {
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

    pub fn with_dir_caps(mut self, leaf_cap: usize, int_cap: usize) -> Self {
        self.dir_caps = PartDirCaps::clamped(leaf_cap, int_cap);
        self
    }

    pub fn with_tier_caps(mut self, leaf_cap: usize, int_cap: usize) -> Self {
        self.tier_caps = TierDirCaps::clamped(leaf_cap, int_cap);
        self
    }

    pub fn with_fsm_slab_caps(mut self, root_cap: usize, chain_cap: usize) -> Self {
        self.fsm = self.fsm.with_slab_caps(root_cap, chain_cap);
        self
    }

    pub fn with_policy(mut self, policy: WriteFormatPolicy) -> Self {
        self.policy = policy;
        self
    }

    pub fn with_delta_compact_depth(mut self, depth: u16) -> Self {
        self.delta_compact_depth = depth.clamp(1, SIFT_PARTLIST_DELTA_MAX_DEPTH as u16);
        self
    }

    #[inline]
    pub fn fsm(&self) -> &FsmEngine<'a, H, L> {
        &self.fsm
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

    /// Initializes Block 0 (metapage + `MINL` inline summary), Block 1 (FSM root),
    /// and Block 2 (initial level-0 `PartDir` root leaf) atomically in one WAL record,
    /// marking blocks `[3..10)` free in slab 0.
    #[allow(clippy::too_many_arguments)]
    pub fn init_relation(
        &self,
        am_kind: SiftAmKind,
        format_minor: u16,
        compat_flags: u64,
        ro_compat_flags: u64,
        schema_hash: u32,
        state_flags: u32,
    ) -> Result<CommitProof, SiftError> {
        let slab_start = BlockNo::new(SIFT_FIRST_SLAB_BLKNO);
        let meta_ext = self
            .lifecycle
            .on_alloc_blocks(ExtentRange::single(BlockNo::new(SIFT_METAPAGE_BLKNO))?)?;
        let fsm_ext = self
            .lifecycle
            .on_alloc_blocks(ExtentRange::single(BlockNo::new(SIFT_FSM_BLKNO))?)?;
        let partdir_ext = self
            .lifecycle
            .on_alloc_blocks(ExtentRange::single(slab_start)?)?;
        let free_slab_range = ExtentRange::new(BlockNo::new(3), SIFT_FSM_SLAB_FIRST - 1)?;
        self.lifecycle.on_mark_new_free_blocks(free_slab_range)?;

        let tail_backed = (compat_flags & SIFT_COMPAT_PART_TAIL) != 0;
        let mut pdir_img = [0u8; BLCKSZ];
        let initial_entry = build_initial_partdir_root(&mut pdir_img, tail_backed)?;

        let full_compat = compat_flags | SIFT_COMPAT_FSM_STRUCT_Q | SIFT_COMPAT_PART_L1_COUNT;
        let full_ro_compat = ro_compat_flags | SIFT_ROCOMPAT_FSM_ROOT_V2;
        let meta = MetaPage::build_initial(
            am_kind,
            format_minor,
            full_compat,
            full_ro_compat,
            schema_hash,
            state_flags | SIFT_META_FLAG_L0_COUNT,
            initial_entry,
        )?;
        let root = FsmRootPage::build_initial(slab_start);

        let mut tx = XlogGuard::start(self.host, self.rel)?;
        let s0 = tx.register_full(BlockNo::new(SIFT_METAPAGE_BLKNO))?;
        meta.encode_into(tx.page_mut(s0), true)?;
        let s1 = tx.register_full(BlockNo::new(SIFT_FSM_BLKNO))?;
        root.encode_into(tx.page_mut(s1), true)?;
        let _ = tx.register_full_page(slab_start, &pdir_img)?;
        let proof = tx.commit(&SiftPageValidator)?;

        let _ = self
            .lifecycle
            .on_promote_live(meta_ext, &proof, BlockOwnerKind::Meta, 0);
        let _ = self
            .lifecycle
            .on_promote_live(fsm_ext, &proof, BlockOwnerKind::FsmMeta, 0);
        let _ = self
            .lifecycle
            .on_promote_live(partdir_ext, &proof, BlockOwnerKind::Manifest, 1);
        Ok(proof)
    }

    pub fn read_meta(&self) -> Result<MetaPage, SiftError> {
        MetaPage::read(self.host, self.rel, None, false)
    }

    pub fn new_gen(&self, n: u32) -> Result<u64, SiftError> {
        let (first, _) = MetaPage::reserve_gens(self.host, self.rel, n)?;
        Ok(first)
    }

    pub fn new_part_ids(&self, n: u32) -> Result<u64, SiftError> {
        let (first, _) = MetaPage::reserve_part_ids(self.host, self.rel, n)?;
        Ok(first)
    }

    pub fn find_key(
        &self,
        key: &BoundBytes,
    ) -> Result<(SiftPartitionEntry, u64, usize), SiftError> {
        let meta = self.read_meta()?;
        let (entry, pages) = find_key_at(self.host, self.rel, &meta, key)?;
        Ok((entry, meta.data.manifest_version, pages))
    }

    pub fn read_directory(&self) -> Result<(MetaPage, ManifestRead), SiftError> {
        let meta = self.read_meta()?;
        let mr = read_range(self.host, self.rel, &meta, None, None, false, false)?;
        Ok((meta, mr))
    }

    pub fn read_range(
        &self,
        qlo: Option<&BoundBytes>,
        qhi: Option<&BoundBytes>,
    ) -> Result<ManifestRead, SiftError> {
        let meta = self.read_meta()?;
        read_range(self.host, self.rel, &meta, qlo, qhi, false, false)
    }

    pub fn read_packable(&self) -> Result<ManifestRead, SiftError> {
        let meta = self.read_meta()?;
        read_range(self.host, self.rel, &meta, None, None, true, false)
    }

    /// Commits a single [`ManifestEdit`] atomically.
    pub fn commit_edit(
        &self,
        edit: &ManifestEdit,
        horizons: &FsmHorizons,
    ) -> Result<CommitResult, SiftError> {
        let batch = PartEditBatch {
            edits: vec![edit.clone()],
            update_scopes: edit.update_scopes.clone(),
            expect_scopes: edit.expect_scopes.clone(),
            relist_scopes: edit.relist_scopes,
            tier_ops: edit.tier_ops.clone(),
            release_extents: edit.release_extents.clone(),
            struct_release: edit.struct_release.clone(),
            safe_xid: edit.safe_xid,
        };
        self.commit_batch(&batch, horizons)
    }

    /// Commits a multi-partition [`PartEditBatch`] atomically in a single Block 0 swap.
    pub fn commit_batch(
        &self,
        batch: &PartEditBatch,
        horizons: &FsmHorizons,
    ) -> Result<CommitResult, SiftError> {
        let meta_before = MetaPage::read(self.host, self.rel, None, true)?;
        let new_version = meta_before
            .data
            .manifest_version
            .checked_add(1)
            .ok_or_else(|| SiftError::limit("manifest_version overflow", "REINDEX relation."))?;

        let (old_dir_blocks, mut entries) = collect_all_partdir_blocks(
            self.host,
            self.rel,
            BlockNo::new(meta_before.data.partdir_root_blk),
            meta_before.data.partdir_level,
        )?;
        let mut retired_struct: Vec<BlockNo> = batch.struct_release.clone();
        let mut owner_edits: Vec<OwnerEdit> = Vec::new();
        let mut extra_compat: u64 = 0;

        // Track totals deltas.
        let mut d_rows: i128 = 0;
        let mut d_dead: i128 = 0;
        let mut d_bytes: i128 = 0;
        let mut d_l0: i128 = 0;

        // Track which entry indices were modified (to use O(height) CoW path update when single).
        let mut edited_indices: Vec<usize> = Vec::with_capacity(batch.edits.len());
        let mut extra_tier_ops: Vec<TierOp> = batch.tier_ops.clone();

        for edit in &batch.edits {
            let idx = entries
                .iter()
                .position(|e| e.part_id == edit.part_id && e.key_lo == edit.key_lo)
                .ok_or_else(|| SiftError::InvalidParam {
                    msg: format!("partition {} not found in manifest", edit.part_id),
                })?;
            let before = entries[idx];
            let mut after = before;
            let mut part_retired = Vec::new();

            self.apply_single_part_edit(
                &meta_before,
                &before,
                &mut after,
                edit,
                horizons,
                &mut part_retired,
                &mut owner_edits,
                &mut extra_compat,
                &mut extra_tier_ops,
            )?;

            d_rows += i128::from(after.total_rows) - i128::from(before.total_rows);
            d_dead += i128::from(after.total_dead) - i128::from(before.total_dead);
            d_bytes += i128::from(after.total_bytes) - i128::from(before.total_bytes);
            d_l0 += i128::from(after.l0_count) - i128::from(before.l0_count);

            entries[idx] = after;
            retired_struct.extend(part_retired);
            edited_indices.push(idx);
        }

        // Write updated PartDir (O(height) CoW path update for single-partition edit,
        // or full balanced rebuild for multi-partition / directory-only edits).
        let dir_write = if edited_indices.len() == 1 {
            cow_update_single_entry(
                self.host,
                self.rel,
                &self.fsm,
                &self.lifecycle,
                horizons,
                BlockNo::new(meta_before.data.partdir_root_blk),
                meta_before.data.partdir_level,
                new_version,
                &entries[edited_indices[0]],
            )?
        } else {
            build_partdir_tree(
                self.host,
                self.rel,
                &self.fsm,
                &self.lifecycle,
                horizons,
                &entries,
                new_version,
                self.dir_caps,
                old_dir_blocks,
            )?
        };
        retired_struct.extend(dir_write.retired_blocks);

        // Optional ScopeDir CoW update.
        let mut scope_applied = true;
        let mut scope_update: Option<(BlockNo, u32, u64)> = None;
        if !batch.update_scopes.is_empty() || batch.relist_scopes {
            let cur_scopes = read_scope_dir(self.host, self.rel, &meta_before.data)?;
            match merge_scope_refs(
                &cur_scopes.refs,
                &batch.update_scopes,
                batch.expect_scopes.as_deref(),
            )? {
                None => scope_applied = false,
                Some(merged) => {
                    if batch.relist_scopes || merged != cur_scopes.refs {
                        let sgen = self.new_gen(1)?;
                        let sw = write_scope_dir(
                            self.host,
                            self.rel,
                            &self.fsm,
                            &self.lifecycle,
                            horizons,
                            &merged,
                            sgen,
                            new_version,
                            cur_scopes.blocks,
                        )?;
                        retired_struct.extend(sw.retired_blocks);
                        scope_update = Some((sw.head_blk, sw.nscopes, sw.scope_dir_gen));
                    }
                }
            }
        }

        // Optional TierDir CoW B+tree update.
        let mut tier_update: Option<(BlockNo, u32, u64, bool)> = None;
        if !extra_tier_ops.is_empty() {
            let tgen = self.new_gen(1)?;
            let tw = apply_tier_ops(
                self.host,
                self.rel,
                &self.fsm,
                &self.lifecycle,
                horizons,
                &meta_before.data,
                &extra_tier_ops,
                tgen,
                new_version,
                self.tier_caps,
            )?;
            retired_struct.extend(tw.retired_blocks);
            tier_update = Some((tw.root_blk, tw.ntier_parts, tw.tier_dir_gen, tw.has_v2));
        }

        // Optional PackOwners CoW radix tree update.
        let mut new_owner_root = meta_before.owner_root;
        if !owner_edits.is_empty() {
            let old_root = meta_before.owner_root.unwrap_or_default();
            let ogen = self.new_gen(1)?;
            let ow = apply_owner_edits(
                self.host,
                self.rel,
                &self.fsm,
                &self.lifecycle,
                horizons,
                &old_root,
                &owner_edits,
                ogen,
            )?;
            retired_struct.extend(ow.retired_blocks);
            new_owner_root = Some(ow.new_root);
            extra_compat |= SIFT_COMPAT_PACK_OWNERS;
        }

        // Atomic Block 0 publish via XlogGuard delta (re-reading Block 0 fresh inside tx
        // so FSM high_water / meta_slab_end / SIFT_ROCOMPAT_FSM_CHAIN updates are preserved!).
        let proof = {
            let mut tx = XlogGuard::start(self.host, self.rel)?;
            let slot = tx.register_delta(BlockNo::META)?;
            let mut meta = MetaPage::decode(tx.page(slot), None, true)?;
            meta.data.manifest_version = new_version;
            meta.data.partdir_root_blk = dir_write.root_blk.as_u32();
            meta.data.partdir_level = dir_write.root_level;
            meta.data.npartitions = entries.len() as u32;
            meta.data.total_rows = apply_signed_delta(meta.data.total_rows, d_rows);
            meta.data.total_dead = apply_signed_delta(meta.data.total_dead, d_dead);
            meta.data.total_bytes = apply_signed_delta(meta.data.total_bytes, d_bytes);
            meta.data.total_l0 = apply_signed_delta(meta.data.total_l0, d_l0);
            meta.data.state_flags |= SIFT_META_FLAG_L0_COUNT;
            meta.data.common.compat_flags |= extra_compat;

            if let Some((blk, n, sgen)) = scope_update {
                meta.data.scope_dir_blk = blk.as_u32();
                meta.data.nscopes = n;
                meta.data.scope_dir_gen = sgen;
            }
            if let Some((blk, n, tgen, has_v2)) = tier_update {
                meta.data.tier_dir_blk = blk.as_u32();
                meta.data.ntier_parts = n;
                meta.data.tier_dir_gen = tgen;
                if n > 0 {
                    meta.data.common.compat_flags |= SIFT_COMPAT_REMOTE_PARTS;
                } else {
                    meta.data.common.compat_flags &= !SIFT_COMPAT_REMOTE_PARTS;
                }
                if has_v2 {
                    meta.data.common.compat_flags |= SIFT_F24_REMOTE_OBJECT_V2;
                }
            }
            if let Some(oroot) = new_owner_root {
                meta.owner_root = Some(oroot);
            }
            if entries.len() <= SIFT_META_INLINE_MAX_PARTS {
                meta.set_inline_entries(Some(entries))?;
            } else {
                meta.set_inline_entries(None)?;
            }
            meta.encode_into(tx.page_mut(slot), false)?;
            tx.commit(&SiftPageValidator)?
        };

        // Route retired structural pages to FSM struct_q and released extents to quarantine.
        self.retire_after_publish(
            &retired_struct,
            &batch.release_extents,
            batch.safe_xid,
            horizons,
        )?;

        Ok(CommitResult {
            manifest_version: new_version,
            scope_applied,
            retired_struct_blocks: retired_struct,
            proof,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_single_part_edit(
        &self,
        meta_before: &MetaPage,
        before: &SiftPartitionEntry,
        after: &mut SiftPartitionEntry,
        edit: &ManifestEdit,
        horizons: &FsmHorizons,
        retired_struct: &mut Vec<BlockNo>,
        owner_edits: &mut Vec<OwnerEdit>,
        extra_compat: &mut u64,
        tier_ops: &mut Vec<TierOp>,
    ) -> Result<(), SiftError> {
        let mut parts_changed = !edit.drop_gens.is_empty()
            || !edit.add_parts.is_empty()
            || !edit.update_parts.is_empty()
            || edit.relist;
        let tail_backed = before.is_tail_backed()
            || (meta_before.data.common.compat_flags & SIFT_COMPAT_PART_TAIL) != 0;

        // Validate added/updated part bounds against partition fences.
        for p in edit.add_parts.iter().chain(edit.update_parts.iter()) {
            check_part_inside_partition(before, p)?;
        }

        // Determine whether we can use F2.1 append-only delta log vs checkpoint rewrite.
        let (head_depth, cur_anchor, _) = peek_partlist_head(self.host, self.rel, before)?;
        let new_anchor = if let Some(a) = edit.set_col_delta {
            if !a.is_sane() {
                return Err(SiftError::InvalidParam {
                    msg: "invalid SiftColDeltaAnchor in ManifestEdit".to_owned(),
                });
            }
            if (a.flags & SIFT_CDLA_INDEXED_DIR) != 0 {
                *extra_compat |= SIFT_COMPAT_COL_DELTA_DIR;
                if meta_before.data.common.format_minor >= SIFT_F2_FMT_2_3 {
                    *extra_compat |= SIFT_F23_CDDIR_V2;
                }
            }
            a
        } else {
            cur_anchor
        };
        if !tail_backed && edit.set_col_delta.is_some() {
            parts_changed = true;
        }

        let read_cur = if parts_changed {
            Some(read_partlist(
                self.host,
                self.rel,
                before,
                meta_before.data.high_water.max(64) as usize,
            )?)
        } else {
            None
        };

        if let Some(cur) = read_cur {
            // Compute new parts vector + validate drops/updates + track PackOwners edits.
            let mut by_gen: HashMap<u64, usize> = HashMap::with_capacity(cur.parts.len());
            for (i, p) in cur.parts.iter().enumerate() {
                by_gen.insert(p.part_gen, i);
            }
            let mut parts = cur.parts;
            let mut dropped = vec![false; parts.len()];

            for &dg in &edit.drop_gens {
                let Some(&pos) = by_gen.get(&dg) else {
                    return Err(SiftError::InvalidParam {
                        msg: format!("partition {} has no part_gen {dg} to drop", before.part_id),
                    });
                };
                if dropped[pos] {
                    return Err(SiftError::InvalidParam {
                        msg: format!("duplicate drop for part_gen {dg}"),
                    });
                }
                dropped[pos] = true;
                record_owner_transition(&parts[pos], None, owner_edits);
                if (parts[pos].ext_flags & SIFT_PART_EXT_REMOTE) != 0 {
                    tier_ops.push(TierOp::Expire {
                        part_gen: dg,
                        now_us: 0,
                        grace_us: crate::wire::SIFT_TIER_DELETE_GRACE_US,
                    });
                }
            }

            for (u_idx, upd) in edit.update_parts.iter().enumerate() {
                let Some(&pos) = by_gen.get(&upd.part_gen) else {
                    return Err(SiftError::InvalidParam {
                        msg: format!(
                            "partition {} has no part_gen {} to update",
                            before.part_id, upd.part_gen
                        ),
                    });
                };
                if dropped[pos] {
                    return Err(SiftError::InvalidParam {
                        msg: format!("cannot both drop and update part_gen {}", upd.part_gen),
                    });
                }
                if let Some(expects) = &edit.expect_parts {
                    let exp = &expects[u_idx];
                    let now = &parts[pos];
                    if now.header_blk != exp.header_blk
                        || now.dv_blk != exp.dv_blk
                        || now.dv_gen != exp.dv_gen
                        || now.col_delta_blk != exp.col_delta_blk
                    {
                        return Err(SiftError::Serialization {
                            msg: format!(
                                "part {} descriptor changed concurrently before update",
                                now.part_gen
                            ),
                        });
                    }
                }
                record_owner_transition(&parts[pos], Some(upd), owner_edits);
                parts[pos] = *upd;
            }

            let mut final_parts = Vec::with_capacity(parts.len() + edit.add_parts.len());
            for (p, is_drop) in parts.into_iter().zip(dropped) {
                if !is_drop {
                    final_parts.push(p);
                }
            }
            for add in &edit.add_parts {
                record_owner_transition(&SiftPartDesc::default(), Some(add), owner_edits);
                final_parts.push(*add);
            }

            let anchor_opt = if !tail_backed && new_anchor.has_chain() {
                Some(&new_anchor)
            } else {
                None
            };
            let new_gen = self.new_gen(1)?;
            let can_delta = edit.allow_delta_log
                && !edit.relist
                && !final_parts.is_empty()
                && BlockNo::new(before.manifest_blk).is_valid()
                && head_depth < self.delta_compact_depth
                && delta_fits(
                    edit.drop_gens.len(),
                    edit.add_parts.len(),
                    edit.update_parts.len(),
                    anchor_opt.is_some(),
                );

            if can_delta {
                let dblk = write_partlist_delta(
                    self.host,
                    self.rel,
                    &self.fsm,
                    &self.lifecycle,
                    horizons,
                    before.part_id,
                    new_gen,
                    BlockNo::new(before.manifest_blk),
                    before.manifest_gen,
                    head_depth + 1,
                    &edit.drop_gens,
                    &edit.add_parts,
                    &edit.update_parts,
                    anchor_opt,
                )?;
                after.manifest_blk = dblk.as_u32();
                after.manifest_gen = new_gen;
                *extra_compat |= SIFT_F21_LOG_MANIFEST;
            } else {
                let (head_blk, _) = write_partlist_checkpoint(
                    self.host,
                    self.rel,
                    &self.fsm,
                    &self.lifecycle,
                    horizons,
                    before.part_id,
                    new_gen,
                    &final_parts,
                    anchor_opt,
                )?;
                retired_struct.extend(cur.blocks);
                after.manifest_blk = head_blk.as_u32();
                after.manifest_gen = if head_blk.is_valid() { new_gen } else { 0 };
            }

            fold_entry(after, &final_parts);
        }

        // Apply L0 / pend_del / col_delta / l0_bounds updates (tail-backed vs legacy).
        let tail_mutated = edit.set_l0_slab.is_some()
            || edit.set_pend_del.is_some()
            || edit.set_col_delta.is_some()
            || edit.set_l0_bounds.is_some();

        if tail_backed && tail_mutated {
            let mut tv = read_part_tail(self.host, self.rel, before)?;
            if let Some((blk, pages, rows)) = edit.set_l0_slab {
                tv.l0_head = blk;
                tv.l0_pages = pages;
                tv.l0_rows = rows;
            }
            if let Some((blk, pages, recs)) = edit.set_pend_del {
                tv.pd_head = blk;
                tv.pd_pages = pages;
                tv.pd_recs = recs;
            }
            if let Some(a) = edit.set_col_delta {
                tv.col_delta = a;
                tv.has_col_delta = a.has_chain();
            }
            if let Some(bounds) = edit.set_l0_bounds {
                tv.l0_bounds = bounds;
            }
            let old_tail_blk = before.disk_tail_blk();
            if tv.is_empty() {
                if old_tail_blk.is_valid() {
                    retired_struct.push(old_tail_blk);
                }
                after.encode_tail(BlockNo::INVALID);
                after.flags &= !SIFT_PARTENTRY_HAS_COL_DELTA;
            } else {
                let tgen = self.new_gen(1)?;
                let mut tdata = tv.to_page_data();
                tdata.version = SIFT_PART_TAIL_VER;
                tdata.tail_seq = tv.tail_seq.saturating_add(1);
                let new_tail_blk = alloc_and_write_part_tail(
                    self.host,
                    self.rel,
                    &self.fsm,
                    &self.lifecycle,
                    horizons,
                    tgen,
                    before.part_id as u32,
                    &tdata,
                )?;
                if old_tail_blk.is_valid() {
                    retired_struct.push(old_tail_blk);
                }
                after.encode_tail(new_tail_blk);
                if tv.has_col_delta {
                    after.flags |= SIFT_PARTENTRY_HAS_COL_DELTA;
                } else {
                    after.flags &= !SIFT_PARTENTRY_HAS_COL_DELTA;
                }
                *extra_compat |= SIFT_COMPAT_PART_TAIL | SIFT_F23_PTAL_V2;
            }
        } else if !tail_backed {
            if let Some((blk, _, _)) = edit.set_l0_slab {
                after.l0_slab_blk = blk.as_u32();
            }
            if let Some((blk, _, _)) = edit.set_pend_del {
                after.pend_del_blk = blk.as_u32();
            }
            if let Some(a) = edit.set_col_delta {
                if a.has_chain() {
                    after.flags |= SIFT_PARTENTRY_HAS_COL_DELTA;
                } else {
                    after.flags &= !SIFT_PARTENTRY_HAS_COL_DELTA;
                }
            }
        } else if before.is_tail_backed() {
            after.encode_tail(before.disk_tail_blk());
            if (before.flags & SIFT_PARTENTRY_HAS_COL_DELTA) != 0 {
                after.flags |= SIFT_PARTENTRY_HAS_COL_DELTA;
            }
        }

        after.refresh_hot_active();
        Ok(())
    }

    pub(super) fn entry_unsettled(&self, e: &SiftPartitionEntry) -> Result<bool, SiftError> {
        if e.is_tail_backed() {
            let tv: PartTailView = read_part_tail(self.host, self.rel, e)?;
            Ok(!tv.is_empty())
        } else {
            Ok(BlockNo::new(e.l0_slab_blk).is_valid()
                || BlockNo::new(e.pend_del_blk).is_valid()
                || (e.flags & SIFT_PARTENTRY_HAS_COL_DELTA) != 0)
        }
    }

    pub(super) fn publish_dir_swap(
        &self,
        new_version: u64,
        root_blk: BlockNo,
        root_level: u32,
        entries: Vec<SiftPartitionEntry>,
    ) -> Result<CommitProof, SiftError> {
        let mut tx = XlogGuard::start(self.host, self.rel)?;
        let slot = tx.register_delta(BlockNo::META)?;
        let mut meta = MetaPage::decode(tx.page(slot), None, true)?;
        meta.data.manifest_version = new_version;
        meta.data.partdir_root_blk = root_blk.as_u32();
        meta.data.partdir_level = root_level;
        meta.data.npartitions = entries.len() as u32;
        if entries.len() <= SIFT_META_INLINE_MAX_PARTS {
            meta.set_inline_entries(Some(entries))?;
        } else {
            meta.set_inline_entries(None)?;
        }
        meta.encode_into(tx.page_mut(slot), false)?;
        tx.commit(&SiftPageValidator)
    }

    pub(super) fn retire_after_publish(
        &self,
        retired_struct: &[BlockNo],
        release_extents: &[ExtentRange],
        safe_xid: u64,
        horizons: &FsmHorizons,
    ) -> Result<(), SiftError> {
        if !retired_struct.is_empty() {
            let mut dedup = Vec::with_capacity(retired_struct.len());
            let mut seen = HashSet::with_capacity(retired_struct.len());
            for &b in retired_struct {
                if b.is_valid() && seen.insert(b) {
                    dedup.push(b);
                }
            }
            if !dedup.is_empty() {
                let _ = self.fsm.retire_structural(&dedup, horizons)?;
            }
        }
        for &ext in release_extents {
            let _ = self.fsm.quarantine_extent(ext, safe_xid, horizons)?;
        }
        Ok(())
    }
}

fn check_part_inside_partition(e: &SiftPartitionEntry, p: &SiftPartDesc) -> Result<(), SiftError> {
    let missing_hdr =
        !BlockNo::new(p.header_blk).is_valid() && (p.ext_flags & SIFT_PART_EXT_REMOTE) == 0;
    let bad_bounds = p.part_gen == 0
        || bound_cmp(&p.key_lo, &p.key_hi) == Ordering::Greater
        || bound_cmp(&p.key_lo, &e.key_lo) == Ordering::Less
        || (!bound_inf(&e.key_hi) && bound_cmp(&p.key_hi, &e.key_hi) != Ordering::Less);
    if missing_hdr || bad_bounds {
        return Err(SiftError::InvalidParam {
            msg: format!(
                "part {} does not lie inside partition {}",
                p.part_gen, e.part_id
            ),
        });
    }
    Ok(())
}

fn record_owner_transition(
    before: &SiftPartDesc,
    after: Option<&SiftPartDesc>,
    edits: &mut Vec<OwnerEdit>,
) {
    let was = (before.flags & (SIFT_PART_FLAG_PACKED_SLOT as u16)) != 0;
    let now = after.is_some_and(|a| (a.flags & (SIFT_PART_FLAG_PACKED_SLOT as u16)) != 0);
    if was
        && now
        && let Some(a) = after
        && before.part_gen == a.part_gen
        && before.header_blk == a.header_blk
        && part_pack_slot(before.flags) == part_pack_slot(a.flags)
    {
        return;
    }
    if was {
        edits.push(OwnerEdit {
            blk: BlockNo::new(before.header_blk),
            slot: part_pack_slot(before.flags),
            add: false,
            generation: before.part_gen,
        });
    }
    if let Some(a) = after
        && now
    {
        edits.push(OwnerEdit {
            blk: BlockNo::new(a.header_blk),
            slot: part_pack_slot(a.flags),
            add: true,
            generation: a.part_gen,
        });
    }
}

#[inline]
fn apply_signed_delta(base: u64, delta: i128) -> u64 {
    let v = i128::from(base) + delta;
    if v <= 0 {
        0
    } else if v > i128::from(u64::MAX) {
        u64::MAX
    } else {
        v as u64
    }
}
