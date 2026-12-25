//! Format 2 `sift_table` Table Access Method lifecycle, DML, TID pool vblock
//! allocator, direct cold-tier bulk insert, and `RPK2` v2 point fetch
//! (`src/table/f2/{am,ops,dml,bulk_ins,fetch,staged}.c`).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use sift_f2_fsm::{BlockLifecycleHooks, FsmHorizons, NoopLifecycle, ShadowDiskLifecycle};
use sift_f2_l0::{
    Cell, ColValues, DelVec, FROZEN_XID, INVALID_XID, KeyBound, MvccSnapshot, PartSpec,
    PendDelIndex, PendDelRec, RowBuf, XidOracle, pack_tid, tid_block, visible_pending_tids,
};
use sift_f2_manifest::{
    ManifestEdit, ManifestEngine, SiftColDeltaAnchor, SiftPartDesc, ZERO_BOUND,
    read_col_delta_chain,
};
use sift_f2_part::{
    Part, PartWriteOpts, SecInput, SiftExtent, TidHashBuilder, TidHashReader, open_part, write_part,
};
use sift_f2_wire::caps::{
    SIFT_COMPAT_COL_DELTA_DIR, SIFT_COMPAT_NATIVE_MVCC, SIFT_COMPAT_PACK_OWNERS,
    SIFT_COMPAT_PART_TAIL, SIFT_F2_FMT_2_5, SIFT_F21_LOG_MANIFEST, SiftAmKind,
};
use sift_f2_wire::tags::{SIFT_PARTHDR_VERSION_2_4, SIFT_SEC_FLAG_REQUIRED, SiftSectionTag};
use sift_granule::{ColIn, ColKind, CompressTier, GranuleDesc, GranuleIn, encode_granule};
use sift_host::{AllocatedExtent, BlockNo, BlockOwnerKind, Host, RelHandle, ShadowDisk, SiftError};
use sift_shm::RelFileLocator;

use crate::blob::spill_rowbuf_blobs;
use crate::col_delta::{ColDeltaMapCache, ColDeltaScanOverlay, ColDeltaStage};
use crate::ddl::{DeclaredPathSet, F2ColIdentity, TableColSpec, build_schema_defaults};
use crate::lock::RowLockManager;
use crate::mvcc::SiftTblVis;
use crate::options::F2TableOptions;
use crate::row::{
    SiftRowState, TmFailureData, TmResult, build_row_pack_with_share, read_row_pack_block,
};
use crate::scan::{GCache, ScanMode, sample_accepts};
use crate::vm::{OrphanTracker, VblockRecycler, VmBitmap, VmLeaseTable};

/// Maximum rows per virtual block (`MaxHeapTuplesPerPage` == 291).
pub const SIFT_TBL_ROWS_PER_VBLOCK: u16 = 291;
/// Initial single-row refill size (`1` vblock == 291 TIDs).
pub const SIFT_TBL_VBLOCK_FIRST_RESERVE: u64 = 1;
/// Steady-state vblock reserve per refill (`1024` vblocks == 297,984 TIDs).
pub const SIFT_TBL_VBLOCK_RESERVE: u64 = 1024;
/// Bulk-insert vblock reserve (`8192` vblocks == 2,383,872 TIDs).
pub const SIFT_TBL_VBLOCK_BULK_RESERVE: u64 = 8192;
/// Words needed for a per-vblock offset bitmap (`(291 + 64) / 64 == 5`).
pub const SIFT_TBL_OFFMASK_WORDS: usize = (SIFT_TBL_ROWS_PER_VBLOCK as usize + 64) / 64;

/// Per-backend exponential vblock TID pool (`SiftTblTidPool`).
#[derive(Clone, Debug)]
pub struct TidPool {
    pub next_vblock: u64,
    pub end_vblock: u64,
    pub refill_vblocks: u64,
    pub next_off: u16,
    pub lease_slot: Option<usize>,
    pub backend_id: u64,
}

impl TidPool {
    pub const fn new(backend_id: u64) -> Self {
        Self {
            next_vblock: 0,
            end_vblock: 0,
            refill_vblocks: SIFT_TBL_VBLOCK_FIRST_RESERVE,
            next_off: 1,
            lease_slot: None,
            backend_id,
        }
    }

    /// Drops any reserved run (called on idle lease revocation or TRUNCATE).
    pub fn reset(&mut self) {
        self.next_vblock = 0;
        self.end_vblock = 0;
        self.next_off = 1;
        self.refill_vblocks = SIFT_TBL_VBLOCK_FIRST_RESERVE;
    }

    /// Allocates the next `(vblock, offset)` TID, refilling from recycled closed
    /// vblocks first or bumping `global_next_vblock` exponentially (`1 -> 4 -> ... -> 1024`).
    pub fn next_tid(
        &mut self,
        global_next_vblock: &mut u64,
        leases: &VmLeaseTable,
        recycler: &VblockRecycler,
    ) -> u64 {
        if self.next_vblock < self.end_vblock
            && let Some(slot) = self.lease_slot
            && !leases.wake(slot, self.backend_id)
        {
            self.reset();
            self.lease_slot = None;
        }
        if self.next_vblock >= self.end_vblock {
            let want = self.refill_vblocks;
            self.refill(want, global_next_vblock, leases, recycler);
            self.refill_vblocks =
                (self.refill_vblocks.saturating_mul(4)).min(SIFT_TBL_VBLOCK_RESERVE);
        }
        let tid = pack_tid(self.next_vblock as u32, self.next_off);
        self.next_off += 1;
        if self.next_off > SIFT_TBL_ROWS_PER_VBLOCK {
            self.next_vblock += 1;
            self.next_off = 1;
        }
        tid
    }

    /// Ensures room for at least `nrows` addresses in one reservation (`sift_tbl_f2_tid_ensure`).
    pub fn ensure_rows(
        &mut self,
        nrows: u64,
        global_next_vblock: &mut u64,
        leases: &VmLeaseTable,
        recycler: &VblockRecycler,
    ) {
        let rem_vblocks = self.end_vblock.saturating_sub(self.next_vblock);
        let rem_rows = rem_vblocks.saturating_mul(u64::from(SIFT_TBL_ROWS_PER_VBLOCK));
        if rem_rows >= nrows {
            return;
        }
        let need_vb = nrows
            .div_ceil(u64::from(SIFT_TBL_ROWS_PER_VBLOCK))
            .saturating_mul(2)
            .clamp(1, SIFT_TBL_VBLOCK_BULK_RESERVE);
        self.refill(need_vb, global_next_vblock, leases, recycler);
    }

    fn refill(
        &mut self,
        want: u64,
        global_next_vblock: &mut u64,
        leases: &VmLeaseTable,
        recycler: &VblockRecycler,
    ) {
        if self.lease_slot.is_none() {
            self.lease_slot = leases.open(self.backend_id);
        }
        if let Some(rec) = recycler.pop(want, 1) {
            self.next_vblock = rec.start_vblock;
            self.end_vblock = rec.start_vblock + rec.count;
            self.next_off = 1;
            if let Some(slot) = self.lease_slot {
                let _ = leases.set_lo(slot, self.backend_id, self.next_vblock);
            }
            recycler.confirm(rec.resv_token);
            return;
        }
        let start = *global_next_vblock;
        *global_next_vblock = start.saturating_add(want);
        self.next_vblock = start;
        self.end_vblock = start + want;
        self.next_off = 1;
        if let Some(slot) = self.lease_slot {
            let _ = leases.set_lo(slot, self.backend_id, self.next_vblock);
        }
    }
}

/// Persisted immutable part tracked in an [`F2TableRel`].
#[derive(Clone, Debug)]
pub struct F2TablePart {
    pub part_id: u32,
    pub part_gen: u64,
    pub header_blk: u32,
    pub level: u16,
    pub schema: Vec<F2ColIdentity>,
    pub defaults: Option<sift_f2_part::SchemaDefaults>,
    pub rowbuf: Arc<RowBuf>,
    pub xmins: Vec<u32>,
    pub cmins: Vec<u32>,
    pub all_frozen: bool,
    pub delvec: DelVec,
    pub has_row_pack: bool,
    pub tid_min: u64,
    pub tid_max: u64,
    pub extents: Vec<SiftExtent>,
}

/// Outcome of an [`F2TableRel::update`] operation.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum UpdateOutcome {
    /// Applied in-place via column delta (same TID preserved).
    ColDelta { tid: u64 },
    /// Applied via delete + insert (new TID allocated).
    RowMove { old_tid: u64, new_tid: u64 },
    /// Failed MVCC or lock check.
    Failed {
        result: TmResult,
        tmfd: TmFailureData,
    },
}

/// Complete Format 2 `sift_table` relation engine combining manifest, FSM,
/// parts (`PHD2` + `GRN2` + `TID_HASH` + `RPK2` v2), column deltas (`CDLT`/`CDDR`),
/// 3-tier SHM locks, visibility map + leases + vblock recycler, online schema
/// evolution (`F2ColMap`), wide blobs, and `GCache`.
#[derive(Debug)]
pub struct F2TableRel<'a, H: Host, L: BlockLifecycleHooks + Copy> {
    pub rel_id: u32,
    pub rel_name: String,
    pub locator: RelFileLocator,
    pub rel: RelHandle,
    pub host: &'a H,
    pub manifest: ManifestEngine<'a, H, L>,
    pub options: F2TableOptions,
    pub schema: Vec<TableColSpec>,
    pub paths: DeclaredPathSet,
    pub protected_attrs: HashSet<i16>,
    pub hot_blocking_attrs: HashSet<i16>,
    pub summarized_attrs: HashSet<i16>,
    pub tid_pool: TidPool,
    pub global_next_vblock: u64,
    pub next_gen: u64,
    pub parts: BTreeMap<u64, F2TablePart>,
    pub col_delta_anchors: HashMap<u32, SiftColDeltaAnchor>,
    pub pending_deletes: HashMap<u32, Vec<PendDelRec>>,
    pub staged_rows: BTreeMap<u64, (Vec<Cell>, u32, u32)>,
    pub col_delta_stage: ColDeltaStage,
    pub map_cache: ColDeltaMapCache,
    pub gcache: GCache,
    pub locks: Arc<RowLockManager>,
    pub vm: VmBitmap,
    pub leases: Arc<VmLeaseTable>,
    pub orphans: Arc<OrphanTracker>,
    pub recycler: Arc<VblockRecycler>,
}

impl<'a> F2TableRel<'a, ShadowDisk, ShadowDiskLifecycle<'a>> {
    /// Creates and initializes a new Format 2 `sift_table` on `ShadowDisk`.
    pub fn create_on_shadow_disk(
        disk: &'a ShadowDisk,
        rel_id: u32,
        rel_name: impl Into<String>,
        schema: Vec<TableColSpec>,
    ) -> Result<Self, SiftError> {
        let manifest = ManifestEngine::on_shadow_disk(disk, RelHandle::null());
        Self::init_with_engine(disk, RelHandle::null(), manifest, rel_id, rel_name, schema)
    }

    /// Reopens an existing Format 2 `sift_table` from `ShadowDisk` after crash/restart,
    /// rebuilding in-memory part descriptors and `CDLT`/`CDDR` anchors from Block 0
    /// and persisted `PHD2` parts.
    pub fn reopen_on_shadow_disk(
        disk: &'a ShadowDisk,
        rel_id: u32,
        rel_name: impl Into<String>,
        schema: Vec<TableColSpec>,
    ) -> Result<Self, SiftError> {
        let manifest = ManifestEngine::on_shadow_disk(disk, RelHandle::null());
        Self::reopen_with_engine(disk, RelHandle::null(), manifest, rel_id, rel_name, schema)
    }
}

impl<'a, H: Host> F2TableRel<'a, H, NoopLifecycle> {
    /// Creates and initializes a Format 2 `sift_table` on any `Host` with `NoopLifecycle`.
    pub fn create_on_host(
        host: &'a H,
        rel: RelHandle,
        rel_id: u32,
        rel_name: impl Into<String>,
        schema: Vec<TableColSpec>,
    ) -> Result<Self, SiftError> {
        let manifest = ManifestEngine::new(host, rel);
        Self::init_with_engine(host, rel, manifest, rel_id, rel_name, schema)
    }
}

impl<'a, H: Host, L: BlockLifecycleHooks + Copy> F2TableRel<'a, H, L> {
    fn init_with_engine(
        host: &'a H,
        rel: RelHandle,
        manifest: ManifestEngine<'a, H, L>,
        rel_id: u32,
        rel_name: impl Into<String>,
        schema: Vec<TableColSpec>,
    ) -> Result<Self, SiftError> {
        let _ = manifest.init_relation(
            SiftAmKind::Table,
            SIFT_F2_FMT_2_5,
            SIFT_COMPAT_NATIVE_MVCC
                | SIFT_COMPAT_COL_DELTA_DIR
                | SIFT_COMPAT_PART_TAIL
                | SIFT_COMPAT_PACK_OWNERS
                | SIFT_F21_LOG_MANIFEST,
            0,
            schema_hash(&schema),
            0,
        )?;
        Ok(Self::from_parts_state(
            host,
            rel,
            manifest,
            rel_id,
            rel_name.into(),
            schema,
            0,
            10,
            BTreeMap::new(),
            HashMap::new(),
        ))
    }

    #[allow(clippy::too_many_arguments)]
    fn from_parts_state(
        host: &'a H,
        rel: RelHandle,
        manifest: ManifestEngine<'a, H, L>,
        rel_id: u32,
        rel_name: String,
        schema: Vec<TableColSpec>,
        global_next_vblock: u64,
        next_gen: u64,
        parts: BTreeMap<u64, F2TablePart>,
        col_delta_anchors: HashMap<u32, SiftColDeltaAnchor>,
    ) -> Self {
        let locator = RelFileLocator::new(1663, 1, rel_id);
        let orphans = Arc::new(OrphanTracker::new());
        orphans.ensure(rel_id);
        Self {
            rel_id,
            rel_name,
            locator,
            rel,
            host,
            manifest,
            options: F2TableOptions::default(),
            schema,
            paths: DeclaredPathSet::default(),
            protected_attrs: HashSet::new(),
            hot_blocking_attrs: HashSet::new(),
            summarized_attrs: HashSet::new(),
            tid_pool: TidPool::new(1),
            global_next_vblock,
            next_gen,
            parts,
            col_delta_anchors,
            pending_deletes: HashMap::new(),
            staged_rows: BTreeMap::new(),
            col_delta_stage: ColDeltaStage::new(),
            map_cache: ColDeltaMapCache::new(1024 * 1024),
            gcache: GCache::default(),
            locks: Arc::new(RowLockManager::default()),
            vm: VmBitmap::new(),
            leases: Arc::new(VmLeaseTable::default()),
            orphans,
            recycler: Arc::new(VblockRecycler::new()),
        }
    }

    fn reopen_with_engine(
        host: &'a H,
        rel: RelHandle,
        manifest: ManifestEngine<'a, H, L>,
        rel_id: u32,
        rel_name: impl Into<String>,
        schema: Vec<TableColSpec>,
    ) -> Result<Self, SiftError> {
        let (meta, dir) = manifest.read_directory()?;
        let mut parts = BTreeMap::new();
        let mut col_delta_anchors = HashMap::new();
        let mut max_vblock = 0u64;
        let mut max_gen = meta.data.next_gen.max(10);

        for entry in &dir.entries {
            let pid = entry.part_id as u32;
            if let Ok(tv) = sift_f2_manifest::read_part_tail(host, rel, entry)
                && tv.col_delta.has_chain()
            {
                col_delta_anchors.insert(pid, tv.col_delta);
            }
            if entry.manifest_blk == BlockNo::INVALID.as_u32() {
                continue;
            }
            let pl = sift_f2_manifest::read_partlist(host, rel, entry, 1024)?;
            if pl.anchor.has_chain() {
                col_delta_anchors.insert(pid, pl.anchor);
            }
            for desc in pl.parts {
                let part = open_part(host, rel, desc.header_blk, desc.part_gen, pid)?;
                let rb = decode_part_rows(host, rel, &part, &schema)?;
                let nrows = rb.len();
                let mut tid_min = u64::MAX;
                let mut tid_max = 0u64;
                for &t in &rb.tid {
                    tid_min = tid_min.min(t);
                    tid_max = tid_max.max(t);
                    max_vblock = max_vblock.max(u64::from(tid_block(t)) + 1);
                }
                let has_row_pack = part.section_tag(SiftSectionTag::SecRowPack).is_some();
                let part_schema: Vec<F2ColIdentity> = schema.iter().map(|c| c.id).collect();
                max_gen = max_gen.max(desc.part_gen + 1);
                parts.insert(
                    desc.part_gen,
                    F2TablePart {
                        part_id: pid,
                        part_gen: desc.part_gen,
                        header_blk: desc.header_blk,
                        level: u16::from(desc.level),
                        schema: part_schema,
                        defaults: None,
                        rowbuf: Arc::new(rb),
                        xmins: vec![FROZEN_XID; nrows],
                        cmins: vec![0; nrows],
                        all_frozen: true,
                        delvec: DelVec::new(desc.part_gen, 0, 1),
                        has_row_pack,
                        tid_min,
                        tid_max,
                        extents: part.extents,
                    },
                );
            }
        }

        Ok(Self::from_parts_state(
            host,
            rel,
            manifest,
            rel_id,
            rel_name.into(),
            schema,
            max_vblock,
            max_gen,
            parts,
            col_delta_anchors,
        ))
    }

    /// Stages a single row insert (`sift_tbl_f2_tuple_insert`), allocating a TID
    /// from [`TidPool`] and publishing a Tier 1 staged marker.
    pub(crate) fn write_part_from_rows(
        &mut self,
        rows: Vec<(u64, Vec<Cell>, u32, u32)>,
        level: u16,
        all_frozen: bool,
        horizons: &FsmHorizons,
    ) -> Result<u64, SiftError> {
        let kinds: Vec<ColKind> = self.schema.iter().map(|c| c.id.kind).collect();
        let spec = PartSpec::simple(kinds, Vec::new());
        let mut rb = RowBuf::new(&spec);
        let mut xmins = Vec::with_capacity(rows.len());
        let mut cmins = Vec::with_capacity(rows.len());
        let mut tid_min = u64::MAX;
        let mut tid_max = 0u64;
        let mut min_xid = u64::MAX;
        let mut max_xid = 0u64;

        for (tid, cells, xmin, cmin) in rows {
            tid_min = tid_min.min(tid);
            tid_max = tid_max.max(tid);
            let fx = u64::from(xmin);
            min_xid = min_xid.min(fx);
            max_xid = max_xid.max(fx);
            rb.add_row(tid, xmin, cmin, 0, KeyBound::ZERO, &cells, None)?;
            xmins.push(xmin);
            cmins.push(cmin);
        }

        let lifecycle = self.manifest.lifecycle();
        let _spilled_exts = spill_rowbuf_blobs(
            self.host,
            self.rel,
            self.manifest.fsm(),
            &lifecycle,
            horizons,
            &mut rb,
            &mut self.next_gen,
        )?;

        let part_id = self.default_part_id();
        let part_gen = self.next_gen;
        self.next_gen += 1;

        // Encode granule bytes (`GRN2`).
        let mut gran_bytes = Vec::new();
        let gdesc = encode_rowbuf_granule(self.host, &rb, all_frozen, &mut gran_bytes)?;

        // Build `SEC_TID_HASH` for O(1) point lookups.
        let mut th_builder = TidHashBuilder::new(true);
        th_builder.add_granule(&rb.tid);
        let tid_hash_bytes = th_builder.finish()?;

        // Build `SEC_ROW_PACK` (`RPK2` v2 with CRC32C, 64-row LZ4 micro-row-store).
        let rpack_gran_budget = if rb.len() <= 256 {
            0
        } else {
            gran_bytes.len() as u64
        };
        let rpack_opt = build_row_pack_with_share(
            self.host,
            &rb,
            rpack_gran_budget,
            crate::row::SIFT_ROW_PACK_SHARE_PERCENT,
        )?;
        let has_row_pack = rpack_opt.is_some();

        // Build `SEC_GRANULE_DIR` (64 B per GranuleDesc) and `SEC_SCHEMA`.
        let gdir_bytes = gdesc.to_bytes().to_vec();
        let schema_bytes = encode_part_schema(&self.schema);
        let mut defaults = build_schema_defaults(&self.schema);

        let mut sections = vec![
            SecInput::new(SiftSectionTag::SecSchema, schema_bytes)
                .with_flags(SIFT_SEC_FLAG_REQUIRED),
            SecInput::new(SiftSectionTag::SecGranuleDir, gdir_bytes)
                .with_flags(SIFT_SEC_FLAG_REQUIRED),
            SecInput::new(SiftSectionTag::SecGranules, gran_bytes)
                .with_flags(SIFT_SEC_FLAG_REQUIRED),
            SecInput::new(SiftSectionTag::SecTidHash, tid_hash_bytes),
        ];
        if let Some(rp) = rpack_opt {
            sections.push(SecInput::new(SiftSectionTag::SecRowPack, rp));
        }
        if let Some(ref mut defs) = defaults {
            sections.push(SecInput::new(
                SiftSectionTag::SecSchemaDefaults,
                defs.encode()?,
            ));
        }

        let opts = PartWriteOpts {
            version: SIFT_PARTHDR_VERSION_2_4,
            part_id,
            part_gen,
            level,
            ncols: self.schema.len() as u16,
            nrows: rb.len() as u64,
            ngranules: 1,
            granule_rows: 8192,
            min_xid: if min_xid == u64::MAX { 0 } else { min_xid },
            max_xid,
            ..PartWriteOpts::default()
        };

        let mut alloc = FsmPartAlloc {
            fsm: self.manifest.fsm(),
            horizons,
            allocs: Vec::new(),
            extents: Vec::new(),
        };
        let write_res = write_part(self.host, self.rel, &mut alloc, &opts, sections)?;
        if let Some(ref proof) = write_res.commit_proof {
            for ext in alloc.allocs {
                let kind = if ext.start().as_u32() == write_res.header_blk && ext.nblocks() == 1 {
                    BlockOwnerKind::PartHeader
                } else {
                    BlockOwnerKind::PartData
                };
                let _ = lifecycle.on_promote_live(ext, proof, kind, part_gen);
            }
        }

        // Register part in manifest.
        let desc = SiftPartDesc {
            part_gen,
            header_blk: write_res.header_blk,
            level: level as u8,
            nrows: rb.len() as u64,
            min_xid: opts.min_xid,
            max_xid: opts.max_xid,
            nbytes: write_res.nbytes,
            ..SiftPartDesc::default()
        };
        let edit = ManifestEdit {
            part_id: u64::from(part_id),
            key_lo: ZERO_BOUND,
            add_parts: vec![desc],
            ..ManifestEdit::default()
        };
        let _ = self.manifest.commit_edit(&edit, horizons)?;

        self.paths.mark_part_ready(part_gen);
        self.parts.insert(
            part_gen,
            F2TablePart {
                part_id,
                part_gen,
                header_blk: write_res.header_blk,
                level,
                schema: self.schema.iter().map(|c| c.id).collect(),
                defaults,
                rowbuf: Arc::new(rb),
                xmins,
                cmins,
                all_frozen,
                delvec: DelVec::new(part_gen, 0, 1),
                has_row_pack,
                tid_min,
                tid_max,
                extents: alloc.extents,
            },
        );
        Ok(part_gen)
    }

    /// Updates `tid` to `new_cells`, acquiring row lock, clearing VM first, and
    /// routing eligible updates to in-place `col_delta` or falling back to
    /// delete + insert (`sift_tbl_f2_tuple_update`).
    #[allow(clippy::too_many_arguments)]
    /// Truncates the relation (`relation_nontransactional_truncate`).
    pub fn truncate(&mut self) {
        self.parts.clear();
        self.staged_rows.clear();
        self.col_delta_stage.clear();
        self.col_delta_anchors.clear();
        self.pending_deletes.clear();
        self.tid_pool.reset();
        self.global_next_vblock = 0;
        self.gcache.forget(self.locator);
        self.locks.tier1.drop_rel(self.locator);
        self.locks.coarse.drop_rel(self.locator);
        self.vm.truncate();
        self.recycler.drain_all();
    }

    /// Reads the `SiftRowState` of `tid` from parts/stage/pending-deletes.
    pub fn row_state(&self, tid: u64) -> SiftRowState {
        if let Some(&(_, xmin, cmin)) = self.staged_rows.get(&tid) {
            return SiftRowState {
                found: true,
                xmin,
                cmin,
                xmax: INVALID_XID,
                cmax: 0,
                has_succ: false,
                succ: 0,
                part_id: 0,
            };
        }
        let Some((part_gen, r)) = self.locate_in_parts(tid) else {
            return SiftRowState::default();
        };
        let p = &self.parts[&part_gen];
        let dv_xm = p.delvec.granule(0).and_then(|g| g.find(r as u16));
        let mut rs = SiftRowState {
            found: true,
            xmin: p.xmins[r],
            cmin: p.cmins[r],
            xmax: dv_xm.map_or(INVALID_XID, |x| x.xmax),
            cmax: dv_xm.map_or(0, |x| x.cmax),
            has_succ: false,
            succ: 0,
            part_id: u64::from(p.part_id),
        };
        if let Some(recs) = self.pending_deletes.get(&p.part_id) {
            let mut i = 0usize;
            while i < recs.len() {
                let rec = recs[i];
                if !rec.is_succ() && rec.raw_tid() == tid {
                    rs.xmax = rec.xmax;
                    rs.cmax = rec.cmax;
                    if rec.is_updated() && i + 1 < recs.len() && recs[i + 1].is_succ() {
                        rs.has_succ = true;
                        rs.succ = recs[i + 1].raw_tid();
                    }
                }
                i += 1;
            }
        }
        rs
    }

    pub fn default_part_id(&self) -> u32 {
        self.manifest
            .read_directory()
            .ok()
            .and_then(|(_, d)| d.entries.first().map(|e| e.part_id as u32))
            .unwrap_or(1)
    }

    pub(crate) fn locate_in_parts(&self, tid: u64) -> Option<(u64, usize)> {
        for (&pg, part) in self.parts.iter().rev() {
            if tid < part.tid_min || tid > part.tid_max {
                continue;
            }
            if let Ok(opened) = open_part(
                self.host,
                self.rel,
                part.header_blk,
                part.part_gen,
                part.part_id,
            ) && let Ok(Some(reader)) =
                TidHashReader::open(self.host, self.rel, &opened, part.rowbuf.len() as u64)
                && let Ok(hits) = reader.find(self.host, self.rel, &opened, tid)
            {
                for hit in hits {
                    let r = hit.row_idx as usize;
                    if part.rowbuf.tid.get(r).copied() == Some(tid) {
                        return Some((pg, r));
                    }
                }
                continue;
            }
            if let Some(r) = part.rowbuf.tid.iter().position(|&t| t == tid) {
                return Some((pg, r));
            }
        }
        None
    }

    pub(crate) fn build_pdel_index<O: XidOracle + ?Sized>(
        &self,
        part_id: u32,
        snap: &MvccSnapshot,
        oracle: &O,
    ) -> Option<PendDelIndex> {
        let recs = self.pending_deletes.get(&part_id)?;
        let vis_tids = visible_pending_tids(recs, snap, oracle);
        if vis_tids.is_empty() {
            None
        } else {
            Some(PendDelIndex::build(&vis_tids))
        }
    }

    pub(crate) fn build_overlay_for_part<O: XidOracle + ?Sized>(
        &mut self,
        part_id: u32,
        part_gen: u64,
        vis: &mut SiftTblVis,
        oracle: &O,
    ) -> Result<ColDeltaScanOverlay, SiftError> {
        let mut overlay = ColDeltaScanOverlay::default();
        let mut combined = if let Some(&anchor) = self.col_delta_anchors.get(&part_id) {
            let map = self.map_cache.get_or_load(
                self.host, self.rel, part_id, part_gen, &anchor, 0, vis, oracle, false,
            )?;
            (*map).clone()
        } else {
            sift_f2_manifest::ColDeltaPartMap {
                part_gen,
                ..Default::default()
            }
        };

        for e in self.col_delta_stage.entries() {
            if e.part_id != u64::from(part_id) || e.record.hdr.part_gen != part_gen {
                continue;
            }
            if !vis.delta_visible(e.record.hdr.xmin, e.record.hdr.cid, oracle) {
                continue;
            }
            let gm = combined
                .granules
                .entry(e.record.hdr.granule_id)
                .or_insert_with(|| sift_f2_manifest::ColDeltaGranMap {
                    granule_id: e.record.hdr.granule_id,
                    attnum_bloom: 0,
                    patches: BTreeMap::new(),
                });
            for c in &e.record.cols {
                gm.patches
                    .insert((c.attnum, e.record.hdr.row_ordinal), c.clone());
            }
        }
        overlay.attach_part_map(Arc::new(combined));
        Ok(overlay)
    }

    /// Reads the persisted column-delta chain for `part_id` if present.
    pub fn read_col_delta_chain(
        &self,
        part_id: u32,
    ) -> Result<Option<sift_f2_manifest::ColDeltaChain>, SiftError> {
        let Some(&anchor) = self.col_delta_anchors.get(&part_id) else {
            return Ok(None);
        };
        let chain = read_col_delta_chain(self.host, self.rel, part_id, &anchor, None, 1024)?;
        Ok(Some(chain))
    }
}

struct FsmPartAlloc<'a, H: Host, L: BlockLifecycleHooks> {
    fsm: &'a sift_f2_fsm::FsmEngine<'a, H, L>,
    horizons: &'a FsmHorizons,
    allocs: Vec<AllocatedExtent>,
    extents: Vec<SiftExtent>,
}

impl<H: Host, L: BlockLifecycleHooks> sift_f2_part::PageAlloc for FsmPartAlloc<'_, H, L> {
    fn alloc_extent(&mut self, nblocks: u32) -> Result<SiftExtent, SiftError> {
        let ext = self.fsm.alloc_extent(nblocks, self.horizons)?;
        let se = SiftExtent::new(ext.start().as_u32(), ext.nblocks());
        self.extents.push(se);
        self.allocs.push(ext);
        Ok(se)
    }

    fn alloc_meta_page(&mut self) -> Result<u32, SiftError> {
        let ext = self.fsm.alloc_meta_page(self.horizons)?;
        let blk = ext.start().as_u32();
        self.extents.push(SiftExtent::new(blk, 1));
        self.allocs.push(ext);
        Ok(blk)
    }
}

pub(crate) fn row_matches_mode(mode: &ScanMode, tid: u64) -> bool {
    match mode {
        ScanMode::Sequential | ScanMode::Parallel => true,
        ScanMode::TidRange { min_tid, max_tid } => tid >= *min_tid && tid <= *max_tid,
        ScanMode::Bitmap { vblocks } => vblocks.contains(&tid_block(tid)),
        ScanMode::TableSample { seed, sample_pct } => sample_accepts(*seed, tid, *sample_pct),
    }
}

fn schema_hash(schema: &[TableColSpec]) -> u32 {
    let mut buf = Vec::with_capacity(schema.len() * 8);
    for c in schema {
        buf.extend_from_slice(&c.id.attnum.to_le_bytes());
        buf.push(c.id.kind as u8);
        buf.push(c.id.scale);
    }
    sift_f2_wire::page::crc32c(&buf)
}

fn encode_part_schema(schema: &[TableColSpec]) -> Vec<u8> {
    let mut out = Vec::with_capacity(4 + schema.len() * 8);
    out.extend_from_slice(&(schema.len() as u32).to_le_bytes());
    for c in schema {
        out.extend_from_slice(&c.id.attnum.to_le_bytes());
        out.push(c.id.kind as u8);
        out.push(c.id.scale);
        out.push(c.id.path_flags);
        out.push(0);
        out.extend_from_slice(&c.id.path_hash16.to_le_bytes());
    }
    out
}

fn encode_rowbuf_granule<H: Host>(
    host: &H,
    rb: &RowBuf,
    all_frozen: bool,
    out: &mut Vec<u8>,
) -> Result<GranuleDesc, SiftError> {
    let mut str_slices: Vec<Vec<&[u8]>> = Vec::with_capacity(rb.cols.len());
    for col in &rb.cols {
        if let ColValues::Str(v) = &col.values {
            str_slices.push(v.iter().map(Vec::as_slice).collect());
        } else {
            str_slices.push(Vec::new());
        }
    }
    let mut cols_in = Vec::with_capacity(rb.cols.len());
    for (idx, col) in rb.cols.iter().enumerate() {
        let nulls = Some(col.isnull.as_slice());
        let mut ci = match &col.values {
            ColValues::Int(v) => ColIn::int(v, nulls),
            ColValues::F8(v) => ColIn::float(v, nulls),
            ColValues::Str(_) => ColIn::str(&str_slices[idx], nulls),
        };
        if col.has_tags {
            ci = ci.with_tags(&col.tags, None);
        }
        cols_in.push(ci);
    }
    let mut gin = GranuleIn::new(&rb.tid, &cols_in);
    gin.all_frozen = all_frozen;
    gin.tier = CompressTier::WarmL1;
    encode_granule(out, &gin, host)
}

fn decode_part_rows<H: Host>(
    host: &H,
    rel: RelHandle,
    part: &Part,
    schema: &[TableColSpec],
) -> Result<RowBuf, SiftError> {
    let kinds: Vec<ColKind> = schema.iter().map(|c| c.id.kind).collect();
    let spec = PartSpec::simple(kinds, Vec::new());
    let mut rb = RowBuf::new(&spec);
    if let Some(rpack_bytes) = part.read_section(host, rel, SiftSectionTag::SecRowPack as u16)? {
        let hdr = crate::row::SiftRowPackHdr::decode(&rpack_bytes)?;
        for b in 0..hdr.nblocks {
            let blk = read_row_pack_block(host, &rpack_bytes, b)?;
            for r in 0..blk.nrows {
                let row = blk.extract_row(r)?;
                let mut cells = Vec::with_capacity(schema.len());
                for c in 0..usize::from(hdr.ncols) {
                    let cell = match row.cell(c)? {
                        crate::row::RowPackCell::Null | crate::row::RowPackCell::External => {
                            Cell::null()
                        }
                        crate::row::RowPackCell::Value(v) => v,
                    };
                    cells.push(cell);
                }
                while cells.len() < schema.len() {
                    cells.push(Cell::null());
                }
                rb.add_row(row.tid, FROZEN_XID, 0, 0, KeyBound::ZERO, &cells, None)?;
            }
        }
    }
    Ok(rb)
}
