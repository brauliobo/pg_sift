//! Live C-ABI FFI shims for Format 2 DDL column-map/validation, VACUUM dead-TID
//! batcher & chunk compaction planner, snapshot key cache, scan bitmask, blob
//! extent slicing, and page row filtering, backed by `#![forbid(unsafe_code)]`
//! `sift-table-am::ddl_vac_engine`.

use core::cell::RefCell;
use core::ffi::{c_int, c_void};
use std::collections::HashMap;

use sift_table_am::ddl_vac_engine::{
    CurColSpec, F2SnapKey, F2VacDeadBatch, PartColId, SIFT_DV_MASK_WORDS, VacPartInput,
    analyze_block_granule_range, build_col_map_plan, coalesce_tid_block_runs, ddl_is_time_oid,
    ddl_type_storage_compat, filter_vblock_granule_rows, plan_compact_chunks,
    sample_granule_is_dense, scan_next_selected, slice_blob_extents, snap_key_matches,
};

use crate::guard::{opt_slice, opt_slice_mut};
pub use crate::r3_core_ffi::verify::CExtent;

/// C-ABI mirror of `SiftPartColIdentity` (`src/col/f2/part/format.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CPartColId {
    pub attnum: i16,
    pub phys_kind: u8,
    pub phys_hint: u8,
    pub phys_scale: u8,
    pub flags: u8,
    pub path_hash16: u16,
}

/// C-ABI input per current column for `sift_rs_f2_build_col_map_plan`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CCurColSpec {
    pub attnum: i16,
    pub kind: u8,
    pub hint: u8,
    pub scale: u8,
    pub is_path: bool,
    pub path_flags: u8,
    pub _pad: u8,
    pub path_hash16: u16,
    pub _pad2: u16,
}

/// C-ABI output per current column for `sift_rs_f2_build_col_map_plan`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CColMapEntry {
    pub phys_col: i16,
    pub phys_kind: u8,
    pub old_scale: u8,
    pub mode: c_int,
}

/// C-ABI input per part for `sift_rs_f2_vac_plan_chunks`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CVacPartInput {
    pub part_gen: u64,
    pub nbytes: u64,
    pub part_mem: u64,
    pub min_xid: u64,
    pub key_lo: [u8; 40],
    pub key_hi: [u8; 40],
}

impl From<&CPartColId> for PartColId {
    fn from(p: &CPartColId) -> Self {
        Self {
            attnum: p.attnum,
            phys_kind: p.phys_kind,
            phys_hint: p.phys_hint,
            phys_scale: p.phys_scale,
            flags: p.flags,
            path_hash16: p.path_hash16,
        }
    }
}

impl From<&CCurColSpec> for CurColSpec {
    fn from(c: &CCurColSpec) -> Self {
        Self {
            attnum: c.attnum,
            kind: c.kind,
            hint: c.hint,
            scale: c.scale,
            is_path: c.is_path,
            path_flags: c.path_flags,
            path_hash16: c.path_hash16,
        }
    }
}

impl From<&CVacPartInput> for VacPartInput {
    fn from(p: &CVacPartInput) -> Self {
        Self {
            part_gen: p.part_gen,
            nbytes: p.nbytes,
            part_mem: p.part_mem,
            min_xid: p.min_xid,
            key_lo: p.key_lo,
            key_hi: p.key_hi,
        }
    }
}

thread_local! {
    static F2_SNAP_KEYS: RefCell<HashMap<usize, F2SnapKey>> = RefCell::new(HashMap::new());
}

// ============================================================================
// 1. DDL helpers (`ddl_pg.c`)
// ============================================================================

/// Computes `SiftF2ColMap` entries and `leaf_of_phys` in pure safe Rust.
///
/// # Safety
/// All array pointers must cover their declared lengths; `has_missing_out` must be writable.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2_ddl_col_map_plan(
    ids: *const CPartColId,
    nids: c_int,
    cur: *const CCurColSpec,
    ncur: c_int,
    entries_out: *mut CColMapEntry,
    leaf_of_phys_out: *mut i16,
    has_missing_out: *mut bool,
) {
    // SAFETY: caller guarantees valid input/output arrays.
    let (ids_s, cur_s, ent_out, lop_out) = unsafe {
        (
            opt_slice(ids, nids.max(0) as usize),
            opt_slice(cur, ncur.max(0) as usize),
            opt_slice_mut(entries_out, ncur.max(0) as usize),
            opt_slice_mut(leaf_of_phys_out, nids.max(0) as usize),
        )
    };
    let pids: Vec<PartColId> = ids_s.iter().map(PartColId::from).collect();
    let cspecs: Vec<CurColSpec> = cur_s.iter().map(CurColSpec::from).collect();
    let (entries, lop, has_missing) = build_col_map_plan(&pids, &cspecs);
    for (d, s) in ent_out.iter_mut().zip(&entries) {
        *d = CColMapEntry {
            phys_col: s.phys_col,
            phys_kind: s.phys_kind,
            old_scale: s.old_scale,
            mode: s.mode,
        };
    }
    lop_out.copy_from_slice(&lop);
    if !has_missing_out.is_null() {
        // SAFETY: caller provides writable `has_missing_out`.
        unsafe { *has_missing_out = has_missing };
    }
}

/// Type-storage compatibility check (`ddl_pg.c`).
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_f2_ddl_type_compat(
    headerless: bool,
    from_kind: u8,
    to_kind: u8,
    from_bare: bool,
    to_bare: bool,
    from_num64: bool,
) -> bool {
    ddl_type_storage_compat(
        headerless, from_kind, to_kind, from_bare, to_bare, from_num64,
    )
}

/// Checks whether a type OID is a `sift_table` time type.
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_f2_ddl_is_time(typid: u32) -> bool {
    ddl_is_time_oid(typid)
}

// ============================================================================
// 2. VACUUM dead-TID batcher & chunk compaction planner (`vac_pg.c`)
// ============================================================================

#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_f2_vac_batch_new() -> *mut c_void {
    Box::into_raw(Box::new(F2VacDeadBatch::default())).cast::<c_void>()
}

/// # Safety
/// `b` must be null or returned by `sift_rs_f2_vac_batch_new`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2_vac_batch_free(b: *mut c_void) {
    if !b.is_null() {
        // SAFETY: created via `Box::into_raw`.
        let _ = unsafe { Box::from_raw(b.cast::<F2VacDeadBatch>()) };
    }
}

/// # Safety
/// `b` must be valid; `tids` must have `n` readable entries.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2_vac_batch_push(
    b: *mut c_void,
    tids: *const u64,
    n: u32,
    max_tids: u32,
) -> u32 {
    if b.is_null() {
        return 0;
    }
    // SAFETY: caller guarantees valid `b` and `tids[0..n]`.
    let (batch, slice) = unsafe {
        (
            &mut *b.cast::<F2VacDeadBatch>(),
            opt_slice(tids, n as usize),
        )
    };
    batch.push_slice(slice, max_tids as usize) as u32
}

/// # Safety
/// `b` must be valid; optional out pointers must be writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2_vac_batch_stats(
    b: *const c_void,
    ntids_out: *mut u32,
    total_out: *mut u64,
    batches_out: *mut c_int,
) {
    if b.is_null() {
        return;
    }
    // SAFETY: `b` is a valid `F2VacDeadBatch`.
    let batch = unsafe { &*b.cast::<F2VacDeadBatch>() };
    if !ntids_out.is_null() {
        // SAFETY: writable pointer.
        unsafe { *ntids_out = batch.tids.len() as u32 };
    }
    if !total_out.is_null() {
        // SAFETY: writable pointer.
        unsafe { *total_out = batch.total_dead };
    }
    if !batches_out.is_null() {
        // SAFETY: writable pointer.
        unsafe { *batches_out = batch.batches };
    }
}

/// Drains dead TIDs sorted/deduped by block, invoking `emit_blk(ctx, blk, offs, noffs)`.
///
/// # Safety
/// `b` and `emit_blk` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2_vac_batch_drain(
    b: *mut c_void,
    max_per_block: c_int,
    emit_blk: Option<unsafe extern "C" fn(*mut c_void, u32, *const u16, c_int)>,
    ctx: *mut c_void,
) {
    if b.is_null() {
        return;
    }
    // SAFETY: `b` is a valid `F2VacDeadBatch`.
    let batch = unsafe { &mut *b.cast::<F2VacDeadBatch>() };
    let runs = batch.drain_block_runs(max_per_block.max(1) as usize);
    if let Some(cb) = emit_blk {
        for (blk, offs) in runs {
            // SAFETY: `offs` stays alive for this synchronous callback.
            unsafe { cb(ctx, blk, offs.as_ptr(), offs.len() as c_int) };
        }
    }
}

/// Plans chunk compaction groups and invokes `run_grp(ctx, gens, ngens, out_bytes) -> bool`.
///
/// # Safety
/// All array pointers and `run_grp` must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2_vac_plan_chunks(
    parts: *const CVacPartInput,
    np: c_int,
    wanted: *const u64,
    nw: c_int,
    out_budget: u64,
    mem_budget: u64,
    run_grp: Option<unsafe extern "C" fn(*mut c_void, *const u64, c_int, u64) -> bool>,
    ctx: *mut c_void,
) {
    // SAFETY: caller provides valid input slices.
    let (ps, ws) = unsafe {
        (
            opt_slice(parts, np.max(0) as usize),
            opt_slice(wanted, nw.max(0) as usize),
        )
    };
    let inputs: Vec<VacPartInput> = ps.iter().map(VacPartInput::from).collect();
    let groups = plan_compact_chunks(&inputs, ws, out_budget, mem_budget);
    if let Some(cb) = run_grp {
        for g in groups {
            // SAFETY: `g.gens` stays alive across synchronous callback.
            if !unsafe { cb(ctx, g.gens.as_ptr(), g.gens.len() as c_int, g.out_bytes) } {
                break;
            }
        }
    }
}

// ============================================================================
// 3. Snapshot Key Cache (`slot_fetch_pg.c`)
// ============================================================================

/// Checks whether `fetch_ptr`'s cached snapshot matches the supplied fields; if not, updates it
/// and returns `false` (indicating caller must re-initialize `vis`).
///
/// # Safety
/// `xip` and `subxip` must cover `xcnt` and `nsub` entries when `mvcc` is true.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2_snap_key_check(
    fetch_ptr: *const c_void,
    has_vis: bool,
    snap_type: c_int,
    snap_any: c_int,
    snap_mvcc: c_int,
    xmin: u32,
    xmax: u32,
    curcid: u32,
    xcnt: u32,
    subxcnt: i32,
    nsub: c_int,
    suboverflowed: bool,
    own_xid: bool,
    serializable: bool,
    subid: u32,
    xip: *const u32,
    subxip: *const u32,
) -> bool {
    let mvcc = snap_type == snap_mvcc;
    let mut xids = Vec::new();
    if mvcc {
        // SAFETY: caller guarantees `xip[0..xcnt]` and `subxip[0..nsub]` are readable.
        let (xs, sxs) = unsafe {
            (
                opt_slice(xip, xcnt as usize),
                opt_slice(subxip, nsub.max(0) as usize),
            )
        };
        xids.reserve(xs.len() + sxs.len());
        xids.extend_from_slice(xs);
        xids.extend_from_slice(sxs);
    }
    let cur = F2SnapKey {
        snap_type,
        xmin: if mvcc { xmin } else { 0 },
        xmax: if mvcc { xmax } else { 0 },
        curcid: if mvcc { curcid } else { 0 },
        xcnt: if mvcc { xcnt } else { 0 },
        subxcnt: if mvcc { subxcnt } else { 0 },
        suboverflowed: mvcc && suboverflowed,
        own_xid: mvcc && own_xid,
        serializable: mvcc && serializable,
        subid: if mvcc { subid } else { 0 },
        xids,
    };
    F2_SNAP_KEYS.with(|m| {
        let mut map = m.borrow_mut();
        let key = fetch_ptr as usize;
        if has_vis && snap_key_matches(map.get(&key), &cur, snap_any, snap_mvcc) {
            return true;
        }
        map.insert(key, cur);
        false
    })
}

/// Removes the cached snapshot key when a `SiftTblF2Fetch` is destroyed.
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_f2_snap_key_drop(fetch_ptr: *const c_void) {
    if !fetch_ptr.is_null() {
        F2_SNAP_KEYS.with(|m| {
            m.borrow_mut().remove(&(fetch_ptr as usize));
        });
    }
}

// ============================================================================
// 4. Scan Bitmask, Page Filter, Blob Extent Slicer & Block-Run Coalescer
// ============================================================================

/// Next set bit in `sel[0..SIFT_DV_MASK_WORDS]` (`sc_next_sel` in `scan_pg_ext.c`).
///
/// # Safety
/// `sel` must point to `SIFT_DV_MASK_WORDS` readable `u64`s.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2_scan_next_sel(
    sel: *const u64,
    nrows: c_int,
    cur_r: c_int,
    step: c_int,
) -> c_int {
    if sel.is_null() {
        return -1;
    }
    let mut arr = [0u64; SIFT_DV_MASK_WORDS];
    // SAFETY: caller provides `SIFT_DV_MASK_WORDS` readable words.
    arr.copy_from_slice(unsafe { opt_slice(sel, SIFT_DV_MASK_WORDS) });
    scan_next_selected(&arr, nrows, cur_r, step)
}

/// Computes ANALYZE granule slice `[lo_out, hi_out)` for block `blk`.
///
/// # Safety
/// `lo_out` and `hi_out` must be writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2_analyze_blk_range(
    total: u64,
    blk: u32,
    nblocks: u32,
    lo_out: *mut u64,
    hi_out: *mut u64,
) -> bool {
    let (lo, hi) = analyze_block_granule_range(total, blk, nblocks);
    if !lo_out.is_null() {
        // SAFETY: writable pointer.
        unsafe { *lo_out = lo };
    }
    if !hi_out.is_null() {
        // SAFETY: writable pointer.
        unsafe { *hi_out = hi };
    }
    lo < hi
}

/// Filters granule `tids[0..nrows]` for vblock `vb` and optional `offs[0..no]`.
/// Writes `(row, off)` pairs into `rows_out`/`offs_out` (capacity `nrows`), returning count.
///
/// # Safety
/// All non-null pointers must have sufficient capacity.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2_page_filter_rows(
    tids: *const u64,
    nrows: u16,
    tids_sorted: bool,
    vb: u32,
    offs: *const u16,
    no: c_int,
    rows_out: *mut u16,
    offs_out: *mut u16,
) -> c_int {
    // SAFETY: caller guarantees valid slices.
    let (ts, want, r_out, o_out) = unsafe {
        (
            opt_slice(tids, usize::from(nrows)),
            if offs.is_null() {
                None
            } else {
                Some(opt_slice(offs, no.max(0) as usize))
            },
            opt_slice_mut(rows_out, usize::from(nrows)),
            opt_slice_mut(offs_out, usize::from(nrows)),
        )
    };
    let hits = filter_vblock_granule_rows(ts, tids_sorted, vb, want);
    for (i, &(r, o)) in hits.iter().enumerate() {
        r_out[i] = r;
        o_out[i] = o;
    }
    hits.len() as c_int
}

/// Slices `need` pages from `ext[0..ne]`, updating `*ei` and `*off`, writing into `cut_out`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2_blob_slice_extents(
    ext: *const CExtent,
    ne: c_int,
    ei: *mut c_int,
    off: *mut u32,
    need: u64,
    cut_out: *mut CExtent,
    cut_cap: c_int,
) -> c_int {
    // SAFETY: caller guarantees valid slices and writable cursors.
    let (es, ei_r, off_r, out) = unsafe {
        (
            opt_slice(ext, ne.max(0) as usize),
            &mut *ei,
            &mut *off,
            opt_slice_mut(cut_out, cut_cap.max(0) as usize),
        )
    };
    let pairs: Vec<(u32, u32)> = es.iter().map(|e| (e.start, e.nblocks)).collect();
    let mut ei_u = (*ei_r).max(0) as usize;
    let sliced = slice_blob_extents(&pairs, &mut ei_u, off_r, need);
    *ei_r = ei_u as c_int;
    let n = sliced.len().min(out.len());
    for (d, &(start, nblocks)) in out.iter_mut().zip(&sliced[..n]) {
        *d = CExtent { start, nblocks };
    }
    n as c_int
}

/// Coalesces consecutive TIDs in the same block into `(lo_out[i], hi_out[i])` runs.
///
/// # Safety
/// `tids`, `lo_out`, `hi_out` must hold `n` entries.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2_dml_coalesce_tids(
    tids: *const u64,
    n: c_int,
    lo_out: *mut u64,
    hi_out: *mut u64,
) -> c_int {
    let nu = n.max(0) as usize;
    // SAFETY: caller guarantees valid arrays of length `n`.
    let (ts, lo, hi) = unsafe {
        (
            opt_slice(tids, nu),
            opt_slice_mut(lo_out, nu),
            opt_slice_mut(hi_out, nu),
        )
    };
    let runs = coalesce_tid_block_runs(ts);
    for (i, &(l, h)) in runs.iter().enumerate() {
        lo[i] = l;
        hi[i] = h;
    }
    runs.len() as c_int
}

/// Sparse-sample granule density check (`aux_pg_ext.c`).
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_f2_sample_granule_dense(glo: u64, ghi: u64, nrows: u32) -> bool {
    sample_granule_is_dense(glo, ghi, nrows)
}
