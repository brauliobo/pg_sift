//! C-ABI FFI cutover for clean root `src/col/f2/agg/` modules:
//! - `src/col/f2/agg/format.c`
//! - `src/col/f2/agg/preagg_plan_price.c`
//! - `src/col/f2/agg/two_preagg_l0.c`
//! - `src/col/f2/agg/two_preagg_derived_mvcc.c`

use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::HostMemCtx;
use sift_f2_agg::two_preagg::{
    MvccEntryVerdict, SlabPullColKey, eval_mvcc_cache_entry, find_slab_pull_col,
    find_slab_pull_mask, mvcc_from_xid, xid_precedes,
};

use crate::agg_exec_f2_ffi::CSiftVec;
use crate::f2e_f2agg_ffi::host_alloc_in;
use crate::f2e_f2agg_ffi::preagg_cost_hdr::CRelFileLocator;
use crate::r3_f2as_ffi::pg_leaf::{rd_off, wr_off};
use crate::r3_f2as_ffi::{err_failed, err_status, finish_out};
use sift_abi::{SiftErrBuf, SiftStatus};

const OFF_RELOPT_ROWS: usize = 16;
const OFF_PATH_STARTUP: usize = 56;
const OFF_PATH_TOTAL: usize = 64;
const TWO_PREAGG_CTX_SIZE: usize = 123360;
const OFF_TWO_U: usize = 8;
const OFF_UNRUN_PS: usize = 43320;
const OFF_DLP_HDR: usize = 24;
const OFF_DLP_WHERE: usize = 288;
const OFF_DLP_MVCC_CACHED: usize = 402;
const OFF_SNAP_XMIN: usize = 4;

const SIFT_OPEN_F2_PART_OPS: f64 = 1000.0;
const SIFT_CACHED_OPEN_OPS: f64 = 7000.0;
const TWO_MVCC_CACHE_MAX: usize = 64;
const SIFT_DERIVED_LIST_BYPASS_ONLY: u16 = 1 << 0;

/// C-ABI mirror of `SiftF2PullCol` (`src/col/f2/sink/ext.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftF2PullCol {
    pub leaf: c_int,
    pub vec_type: u32,
    pub scale: i16,
    pub kind: bool,
    pub null_raises: bool,
    pub jtype: bool,
    pub jbase: u8,
    pub int_bits: u8,
    pub nan: bool,
}

impl CSiftF2PullCol {
    #[inline]
    fn key(self) -> SlabPullColKey {
        SlabPullColKey {
            leaf: self.leaf,
            vec_type: self.vec_type,
            scale: i32::from(self.scale),
            kind: self.kind,
            jtype: self.jtype,
            jbase: self.jbase,
            int_bits: self.int_bits,
            null_raises: self.null_raises,
            nan: self.nan,
        }
    }
}

/// C-ABI mirror of `SiftF2PullMask` (`src/col/f2/sink/ext.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftF2PullMask {
    pub leaf: c_int,
}

/// C-ABI mirror of `SiftVexprMaskIn` (`src/agg/vexpr.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftVexprMaskIn {
    pub bits: *const u64,
    pub valid: *const u64,
}

/// C-ABI mirror of `TwoSlabArmMap` (`src/col/f2/agg/two_preagg_int.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CTwoSlabArmMap {
    pub col_idx: *mut c_int,
    pub mask_idx: *mut c_int,
    pub col: *mut CSiftVec,
    pub masks: *mut CSiftVexprMaskIn,
}

/// C-ABI mirror of `SiftF2ExtBatch` (`src/col/f2/sink/ext.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftF2ExtBatch {
    pub n: u16,
    pub col: *const CSiftVec,
    pub masks: *const CSiftVexprMaskIn,
    pub tid: *const u64,
    pub live: *const u64,
    pub elem: *const c_void,
    pub visible: bool,
    pub part: *const c_void,
    pub granule: u32,
}

/// Extracted metadata of `SiftDerivedListPart` for MVCC cache lookup (`two_preagg_derived_mvcc.c`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
struct CDlpMvccInfo {
    flags: u16,
    entity_relid: u32,
    entity_jrnl_oid: u32,
    entity_rel_loc: CRelFileLocator,
    entity_jrnl_loc: CRelFileLocator,
    entity_lineage: u64,
    entity_stamp_xmin: u32,
    entity_pk_attnum: i16,
    entity_attr_attnum: i16,
    lookup_relid: u32,
    lookup_jrnl_oid: u32,
    lookup_rel_loc: CRelFileLocator,
    lookup_jrnl_loc: CRelFileLocator,
    lookup_lineage: u64,
    lookup_stamp_xmin: u32,
    lk_attr_attnum: i16,
    lk_key_attnum: [i16; 2],
    out_attnum: [i16; 2],
    n_out: u16,
    where_ptr: *const c_char,
    snap_xmin: u32,
}

/// Heap-allocated entry stored in PostgreSQL `List *cache` (`TwoMvccCacheEntry`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
struct CTwoMvccCacheEntry {
    entity_relid: u32,
    entity_jrnl_oid: u32,
    entity_rel_loc: CRelFileLocator,
    entity_jrnl_loc: CRelFileLocator,
    entity_lineage: u64,
    entity_from: u32,
    entity_pk_attnum: i16,
    entity_attr_attnum: i16,
    lookup_relid: u32,
    lookup_jrnl_oid: u32,
    lookup_rel_loc: CRelFileLocator,
    lookup_jrnl_loc: CRelFileLocator,
    lookup_lineage: u64,
    lookup_from: u32,
    lk_attr_attnum: i16,
    lk_key_attnum: [i16; 2],
    out_attnum: [i16; 2],
    n_out: u8,
    bypass_only: bool,
    where_ptr: *mut c_char,
    snap: *mut c_void,
    ok: bool,
}

/// Prefix of `SiftF2PullSpec` (`src/col/f2/sink/ext.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CPullSpecHeader {
    pub ncols: c_int,
    pub col: *mut CSiftF2PullCol,
    pub nmasks: c_int,
    pub mask: *mut CSiftF2PullMask,
    pub ngroups: c_int,
}

use super::pg_leaf_ext::{
    sift_f2as_pg_cpu_operator_cost, sift_f2as_pg_dlp_mvcc_ok, sift_f2as_pg_dlp_unlock,
    sift_f2as_pg_phase, sift_f2as_pg_price_preagg_setup, sift_f2as_pg_two_fanout_arm,
    sift_r3_pg_list_append_in, sift_r3_pg_list_len, sift_r3_pg_list_nth,
    sift_r3_pg_preagg_probe_first_granule, sift_r3_pg_unlock_rel_oid,
};

#[inline]
unsafe fn read_two_ctx_pull_spec(ctxs: *const c_void, idx: c_int) -> CPullSpecHeader {
    let ctx = unsafe { ctxs.cast::<u8>().add((idx as usize) * TWO_PREAGG_CTX_SIZE) };
    let u = unsafe { rd_off::<*const u8>(ctx.cast(), OFF_TWO_U) };
    let ps = unsafe { u.add(OFF_UNRUN_PS).cast::<CPullSpecHeader>() };
    unsafe { *ps }
}

#[inline]
unsafe fn read_dlp_mvcc_info(dlp: *const c_void, snap: *const c_void) -> CDlpMvccInfo {
    let h = unsafe { dlp.cast::<u8>().add(OFF_DLP_HDR).cast::<c_void>() };
    unsafe {
        CDlpMvccInfo {
            flags: rd_off(h, 6),
            entity_relid: rd_off(h, 8),
            entity_jrnl_oid: rd_off(h, 12),
            entity_rel_loc: rd_off(h, 16),
            entity_jrnl_loc: rd_off(h, 28),
            entity_lineage: rd_off(h, 40),
            entity_stamp_xmin: rd_off(h, 48),
            entity_pk_attnum: rd_off(h, 120),
            entity_attr_attnum: rd_off(h, 122),
            lookup_relid: rd_off(h, 56),
            lookup_jrnl_oid: rd_off(h, 60),
            lookup_rel_loc: rd_off(h, 64),
            lookup_jrnl_loc: rd_off(h, 76),
            lookup_lineage: rd_off(h, 88),
            lookup_stamp_xmin: rd_off(h, 96),
            lk_attr_attnum: rd_off(h, 124),
            lk_key_attnum: rd_off(h, 126),
            out_attnum: rd_off(h, 116),
            n_out: rd_off(h, 110),
            where_ptr: rd_off(dlp, OFF_DLP_WHERE),
            snap_xmin: rd_off(snap, OFF_SNAP_XMIN),
        }
    }
}

/// Direct export of `sift_agg_preagg_open_cost` (`preagg_plan_price.c`).
///
/// # Safety
/// `rel` must be a valid `RelOptInfo *`.
pub unsafe fn sift_agg_preagg_open_cost(rel: *const c_void, open_cost: f64) -> f64 {
    let cpu_op = unsafe { sift_f2as_pg_cpu_operator_cost() };
    let rows = if rel.is_null() {
        0.0
    } else {
        unsafe { rd_off::<f64>(rel, OFF_RELOPT_ROWS) }
    };
    let extra = if open_cost > SIFT_CACHED_OPEN_OPS * cpu_op && rows < 256.0 {
        open_cost
    } else {
        0.0
    };
    SIFT_OPEN_F2_PART_OPS * cpu_op + extra
}

/// Rust worker behind `sift_agg_price_preagg` (`preagg_plan_price.c`).
///
/// # Safety
/// Pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_rs_agg_price_preagg(
    root: *mut c_void,
    rel: *mut c_void,
    base: u32,
    spec: *mut c_void,
    scan: *const c_void,
    groups: f64,
    input_rows: f64,
    path: *mut c_void,
    scale_out: *mut f64,
    out: *mut f64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let _res: f64 = 'body: {
        if !scale_out.is_null() {
            // SAFETY: `scale_out` is valid.
            unsafe { *scale_out = 1.0 };
        }
        let mut rows = 0.0f64;
        let mut scan_rows = 1.0f64;
        let mut has_derived = false;
        let mut open_cost = 0.0f64;
        let mut startup = 0.0f64;
        let mut emit = 0.0f64;
        // SAFETY: guarded planner cost helper hook.
        unsafe {
            sift_f2as_pg_price_preagg_setup(
                root,
                rel,
                base,
                spec,
                scan,
                groups,
                path,
                &mut rows,
                &mut scan_rows,
                &mut has_derived,
                &mut open_cost,
                &mut startup,
                &mut emit,
                err,
            );
        }
        if err_failed(err) || !has_derived {
            break 'body input_rows;
        }
        let scale = rows / scan_rows;
        let scan_work = (startup - open_cost).max(0.0);
        // SAFETY: calls our own `sift_agg_preagg_open_cost`.
        let new_startup = unsafe { sift_agg_preagg_open_cost(rel, open_cost) } + scan_work * scale;
        let new_total = new_startup + emit;
        unsafe {
            wr_off(path, OFF_PATH_STARTUP, new_startup);
            wr_off(path, OFF_PATH_TOTAL, new_total);
        }
        if !scale_out.is_null() {
            // SAFETY: `scale_out` is valid.
            unsafe { *scale_out = scale };
        }
        input_rows.min(rows).min((input_rows * scale).max(groups))
    };
    // SAFETY: caller provides a valid writable `out` pointer (or null).
    unsafe { finish_out(out, err, _res) }
}

/// Direct export of `two_preagg_prepare_slab_fanout` (`two_preagg_l0.c`).
///
/// # Safety
/// Pointers must be valid for `narms` arms.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn two_preagg_prepare_slab_fanout(
    ctxs: *const c_void,
    active: *const bool,
    narms: c_int,
    lead_idx: c_int,
    cx: *mut HostMemCtx,
    lead_ps: *mut CPullSpecHeader,
    smap: *mut CTwoSlabArmMap,
    slab_shared: *mut bool,
) {
    if ctxs.is_null()
        || active.is_null()
        || lead_ps.is_null()
        || smap.is_null()
        || slab_shared.is_null()
    {
        return;
    }
    let lead_hdr = read_pull_spec_hdr(ctxs, lead_idx);
    // SAFETY: `lead_ps` is valid.
    let lps = unsafe { &mut *lead_ps };
    let mut max_cols = lps.ncols.max(0) as usize;
    let mut max_masks = lps.nmasks.max(0) as usize;

    for i in 0..narms.max(0) {
        // SAFETY: `i < narms`.
        if i == lead_idx || unsafe { !*active.add(i as usize) } {
            continue;
        }
        let hdr = read_pull_spec_hdr(ctxs, i);
        if hdr.ngroups == lead_hdr.ngroups {
            max_cols += hdr.ncols.max(0) as usize;
            max_masks += hdr.nmasks.max(0) as usize;
        }
    }

    let mut col_keys: Vec<SlabPullColKey> = Vec::with_capacity(max_cols);
    let mut mask_leaves: Vec<i32> = Vec::with_capacity(max_masks);
    // SAFETY: widens `lps.col` and `lps.mask` arrays in `cx`.
    let widened = unsafe {
        widen_pull_array(
            cx,
            &mut lps.col,
            lps.ncols.max(0) as usize,
            max_cols,
            8,
            &mut col_keys,
            |c| c.key(),
        ) && widen_pull_array(
            cx,
            &mut lps.mask,
            lps.nmasks.max(0) as usize,
            max_masks,
            4,
            &mut mask_leaves,
            |m| m.leaf,
        )
    };
    if !widened {
        return;
    }

    for i in 0..narms.max(0) {
        // SAFETY: `i < narms`.
        if i == lead_idx || unsafe { !*active.add(i as usize) } {
            continue;
        }
        let hdr = unsafe { read_two_ctx_pull_spec(ctxs, i) };
        if hdr.ngroups != lead_hdr.ngroups {
            continue;
        }
        // SAFETY: `i < narms`.
        let am = unsafe { &mut *smap.add(i as usize) };
        if hdr.ncols > 0 {
            let nc = hdr.ncols as usize;
            // SAFETY: allocates index buffer in `cx`.
            am.col_idx =
                unsafe { host_alloc_in(cx, nc * size_of::<c_int>(), 4, false) }.cast::<c_int>();
            // SAFETY: allocates vector buffer in `cx`.
            am.col = unsafe { host_alloc_in(cx, nc * size_of::<CSiftVec>(), 8, true) }
                .cast::<CSiftVec>();
            for j in 0..nc {
                // SAFETY: `j < nc`.
                let col = unsafe { *hdr.col.add(j) };
                let idx = if let Some(pos) = find_slab_pull_col(&col_keys, col.key()) {
                    pos
                } else {
                    let pos = lps.ncols as usize;
                    // SAFETY: `pos < max_cols`.
                    unsafe { *lps.col.add(pos) = col };
                    lps.ncols += 1;
                    col_keys.push(col.key());
                    pos
                };
                // SAFETY: `j < nc`.
                unsafe { *am.col_idx.add(j) = idx as c_int };
            }
        }
        if hdr.nmasks > 0 {
            let nm = hdr.nmasks as usize;
            // SAFETY: allocates mask index buffer in `cx`.
            am.mask_idx =
                unsafe { host_alloc_in(cx, nm * size_of::<c_int>(), 4, false) }.cast::<c_int>();
            // SAFETY: allocates mask buffer in `cx`.
            am.masks = unsafe { host_alloc_in(cx, nm * size_of::<CSiftVexprMaskIn>(), 8, true) }
                .cast::<CSiftVexprMaskIn>();
            for k in 0..nm {
                // SAFETY: `k < nm`.
                let m = unsafe { *hdr.mask.add(k) };
                let idx = if let Some(pos) = find_slab_pull_mask(&mask_leaves, m.leaf) {
                    pos
                } else {
                    let pos = lps.nmasks as usize;
                    // SAFETY: `pos < max_masks`.
                    unsafe { *lps.mask.add(pos) = m };
                    lps.nmasks += 1;
                    mask_leaves.push(m.leaf);
                    pos
                };
                // SAFETY: `k < nm`.
                unsafe { *am.mask_idx.add(k) = idx as c_int };
            }
        }
        // SAFETY: `i < narms`.
        unsafe { *slab_shared.add(i as usize) = true };
    }
}

fn read_pull_spec_hdr(ctxs: *const c_void, arm: c_int) -> CPullSpecHeader {
    let _hdr = CPullSpecHeader {
        ncols: 0,
        col: ptr::null_mut(),
        nmasks: 0,
        mask: ptr::null_mut(),
        ngroups: 0,
    };
    unsafe { read_two_ctx_pull_spec(ctxs, arm) }
}

unsafe fn widen_pull_array<T: Copy, K>(
    cx: *mut HostMemCtx,
    old_ptr: &mut *mut T,
    old_n: usize,
    max_n: usize,
    align: usize,
    keys: &mut Vec<K>,
    key_of: impl Fn(&T) -> K,
) -> bool {
    if max_n == 0 {
        return true;
    }
    // SAFETY: allocates widened array in `cx`.
    let dst = unsafe { host_alloc_in(cx, max_n * size_of::<T>(), align, false) }.cast::<T>();
    if dst.is_null() {
        return false;
    }
    if old_n > 0 {
        // SAFETY: copies existing lead items.
        unsafe { ptr::copy_nonoverlapping(*old_ptr, dst, old_n) };
        for i in 0..old_n {
            // SAFETY: `i < old_n`.
            keys.push(key_of(unsafe { &*dst.add(i) }));
        }
    }
    *old_ptr = dst;
    true
}

/// Rust worker behind `two_preagg_fanout_slab_batch` (`two_preagg_l0.c`).
///
/// # Safety
/// Pointers must be valid for `narms` arms.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_rs_two_fanout_slab_batch(
    ctxs: *mut c_void,
    narms: c_int,
    lead_idx: c_int,
    arms: *mut c_void,
    smap: *const CTwoSlabArmMap,
    slab_shared: *const bool,
    b: *const CSiftF2ExtBatch,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    'body: {
        if ctxs.is_null() || smap.is_null() || slab_shared.is_null() || b.is_null() {
            break 'body;
        }
        // SAFETY: `b` is valid.
        let batch = unsafe { *b };
        for i in 0..narms.max(0) {
            // SAFETY: `i < narms`.
            if unsafe { !*slab_shared.add(i as usize) } {
                continue;
            }
            let hdr = read_pull_spec_hdr(ctxs, i);
            // SAFETY: `i < narms`.
            let am = unsafe { &*smap.add(i as usize) };
            for j in 0..hdr.ncols.max(0) as usize {
                // SAFETY: `j < hdr.ncols` and `col_idx[j]` indexes `batch.col`.
                unsafe {
                    let src_idx = *am.col_idx.add(j) as usize;
                    *am.col.add(j) = *batch.col.add(src_idx);
                }
            }
            for k in 0..hdr.nmasks.max(0) as usize {
                // SAFETY: `k < hdr.nmasks` and `mask_idx[k]` indexes `batch.masks`.
                unsafe {
                    let src_idx = *am.mask_idx.add(k) as usize;
                    *am.masks.add(k) = *batch.masks.add(src_idx);
                }
            }
            let mut view = batch;
            view.col = am.col;
            view.masks = am.masks;
            // SAFETY: guarded arm flush + unnest batch dispatch.
            unsafe {
                sift_f2as_pg_two_fanout_arm(ctxs, i, lead_idx, arms, am.col_idx, &view, err);
            }
            if err_failed(err) {
                break 'body;
            }
        }
    };
    err_status(err)
}

#[inline]
const fn rfl_eq(a: CRelFileLocator, b: CRelFileLocator) -> bool {
    a.spc_oid == b.spc_oid && a.db_oid == b.db_oid && a.rel_number == b.rel_number
}

unsafe fn cstr_opt_eq(a: *const c_char, b: *const c_char) -> bool {
    if a.is_null() != b.is_null() {
        return false;
    }
    if a.is_null() {
        return true;
    }
    // SAFETY: both pointers are valid NUL-terminated C strings.
    unsafe { CStr::from_ptr(a) == CStr::from_ptr(b) }
}

unsafe fn mvcc_entry_matches(
    e: &CTwoMvccCacheEntry,
    info: &CDlpMvccInfo,
    snap: *mut c_void,
) -> bool {
    let bypass_only = (info.flags & SIFT_DERIVED_LIST_BYPASS_ONLY) != 0;
    if e.snap != snap || e.bypass_only != bypass_only {
        return false;
    }
    if e.entity_relid != info.entity_relid
        || e.entity_jrnl_oid != info.entity_jrnl_oid
        || !rfl_eq(e.entity_rel_loc, info.entity_rel_loc)
        || !rfl_eq(e.entity_jrnl_loc, info.entity_jrnl_loc)
        || e.entity_pk_attnum != info.entity_pk_attnum
        || e.entity_attr_attnum != info.entity_attr_attnum
    {
        return false;
    }
    if e.lookup_relid != info.lookup_relid
        || e.lookup_jrnl_oid != info.lookup_jrnl_oid
        || !rfl_eq(e.lookup_rel_loc, info.lookup_rel_loc)
        || !rfl_eq(e.lookup_jrnl_loc, info.lookup_jrnl_loc)
        || e.lk_attr_attnum != info.lk_attr_attnum
        || u16::from(e.n_out) != info.n_out
        || e.lk_key_attnum != info.lk_key_attnum
        || e.out_attnum != info.out_attnum
    {
        return false;
    }
    if !bypass_only
        && (e.entity_lineage != info.entity_lineage || e.lookup_lineage != info.lookup_lineage)
    {
        return false;
    }
    // SAFETY: compares optional NUL-terminated WHERE strings.
    unsafe { cstr_opt_eq(e.where_ptr, info.where_ptr) }
}

/// Rust worker behind `sift_derived_list_mvcc_cached` (`two_preagg_derived_mvcc.c`).
///
/// # Safety
/// Pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_rs_derived_list_mvcc_cached(
    cache: *mut *mut c_void,
    cache_cx: *mut HostMemCtx,
    dlp: *mut c_void,
    snap: *mut c_void,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let _res: bool = 'body: {
        unsafe { sift_f2as_pg_phase(5) };
        if cache.is_null() || dlp.is_null() || snap.is_null() {
            break 'body false;
        }
        let info = unsafe { read_dlp_mvcc_info(dlp, snap) };
        let bypass_only = (info.flags & SIFT_DERIVED_LIST_BYPASS_ONLY) != 0;
        let entity_from = if bypass_only {
            0
        } else {
            mvcc_from_xid(info.snap_xmin, info.entity_stamp_xmin)
        };
        let lookup_from = if bypass_only {
            0
        } else {
            mvcc_from_xid(info.snap_xmin, info.lookup_stamp_xmin)
        };

        // SAFETY: reads list pointer.
        let list = unsafe { *cache };
        // SAFETY: reads PG list length.
        let len = unsafe { sift_r3_pg_list_len(list) }.max(0) as usize;
        let mut existing_ok: *mut CTwoMvccCacheEntry = ptr::null_mut();

        for i in 0..len.min(TWO_MVCC_CACHE_MAX) {
            // SAFETY: `i < len`.
            let e_ptr =
                unsafe { sift_r3_pg_list_nth(list, i as c_int) }.cast::<CTwoMvccCacheEntry>();
            if e_ptr.is_null() {
                continue;
            }
            // SAFETY: `e_ptr` is a live cache entry.
            let e = unsafe { &*e_ptr };
            // SAFETY: compares cached metadata and optional WHERE string.
            if unsafe { !mvcc_entry_matches(e, &info, snap) } {
                continue;
            }
            match eval_mvcc_cache_entry(
                e.ok,
                bypass_only,
                e.entity_from,
                e.lookup_from,
                entity_from,
                lookup_from,
            ) {
                MvccEntryVerdict::HitValid => {
                    unsafe { wr_off(dlp, OFF_DLP_MVCC_CACHED, true) };
                    break 'body true;
                }
                MvccEntryVerdict::HitInvalid => break 'body false,
                MvccEntryVerdict::UpgradeCandidate => {
                    existing_ok = e_ptr;
                }
                MvccEntryVerdict::NoMatch => {}
            }
        }

        let ok = unsafe { sift_f2as_pg_dlp_mvcc_ok(dlp, snap, err) };
        if err_failed(err) {
            break 'body false;
        }
        if ok && !existing_ok.is_null() {
            // SAFETY: `existing_ok` is a live cache entry.
            let ex = unsafe { &mut *existing_ok };
            if !bypass_only {
                if xid_precedes(entity_from, ex.entity_from) {
                    ex.entity_from = entity_from;
                }
                if xid_precedes(lookup_from, ex.lookup_from) {
                    ex.lookup_from = lookup_from;
                }
            }
            // SAFETY: existing entry already holds one AccessShareLock; unlock duplicate.
            unsafe {
                sift_f2as_pg_dlp_unlock(dlp, err);
                wr_off(dlp, OFF_DLP_MVCC_CACHED, true);
            }
            break 'body !err_failed(err);
        }
        if len < TWO_MVCC_CACHE_MAX {
            // SAFETY: allocates entry in `cache_cx`.
            let ent_ptr =
                unsafe { host_alloc_in(cache_cx, size_of::<CTwoMvccCacheEntry>(), 8, true) }
                    .cast::<CTwoMvccCacheEntry>();
            if !ent_ptr.is_null() {
                let where_copy = if !info.where_ptr.is_null() {
                    // SAFETY: `info.where_ptr` is NUL-terminated.
                    let bytes = unsafe { CStr::from_ptr(info.where_ptr) }.to_bytes_with_nul();
                    // SAFETY: allocates copy in `cache_cx`.
                    let dst =
                        unsafe { host_alloc_in(cache_cx, bytes.len(), 1, false) }.cast::<c_char>();
                    if !dst.is_null() {
                        // SAFETY: copies string including NUL terminator.
                        unsafe { ptr::copy_nonoverlapping(info.where_ptr, dst, bytes.len()) };
                    }
                    dst
                } else {
                    ptr::null_mut()
                };
                // SAFETY: writes newly allocated entry.
                unsafe {
                    *ent_ptr = CTwoMvccCacheEntry {
                        entity_relid: info.entity_relid,
                        entity_jrnl_oid: info.entity_jrnl_oid,
                        entity_rel_loc: info.entity_rel_loc,
                        entity_jrnl_loc: info.entity_jrnl_loc,
                        entity_lineage: info.entity_lineage,
                        entity_from,
                        entity_pk_attnum: info.entity_pk_attnum,
                        entity_attr_attnum: info.entity_attr_attnum,
                        lookup_relid: info.lookup_relid,
                        lookup_jrnl_oid: info.lookup_jrnl_oid,
                        lookup_rel_loc: info.lookup_rel_loc,
                        lookup_jrnl_loc: info.lookup_jrnl_loc,
                        lookup_lineage: info.lookup_lineage,
                        lookup_from,
                        lk_attr_attnum: info.lk_attr_attnum,
                        lk_key_attnum: info.lk_key_attnum,
                        out_attnum: info.out_attnum,
                        n_out: info.n_out as u8,
                        bypass_only,
                        where_ptr: where_copy,
                        snap,
                        ok,
                    };
                    *cache =
                        sift_r3_pg_list_append_in(cache_cx, list, ent_ptr.cast::<c_void>(), err);
                }
                if !err_failed(err) && ok {
                    unsafe { wr_off(dlp, OFF_DLP_MVCC_CACHED, true) };
                }
            }
        }
        ok
    };
    // SAFETY: caller provides a valid writable `out` pointer (or null).
    unsafe { finish_out(out, err, _res) }
}

/// Rust worker behind `sift_derived_list_close_mvcc_cache` (`two_preagg_derived_mvcc.c`).
///
/// # Safety
/// `mvcc_cache` must be null or a valid PG `List *`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_rs_derived_list_close_mvcc_cache(
    mvcc_cache: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    'body: {
        if mvcc_cache.is_null() {
            break 'body;
        }
        // SAFETY: reads list length.
        let len = unsafe { sift_r3_pg_list_len(mvcc_cache) }.max(0) as usize;
        for i in 0..len.min(TWO_MVCC_CACHE_MAX) {
            // SAFETY: `i < len`.
            let e_ptr =
                unsafe { sift_r3_pg_list_nth(mvcc_cache, i as c_int) }.cast::<CTwoMvccCacheEntry>();
            if e_ptr.is_null() {
                continue;
            }
            // SAFETY: `e_ptr` is valid.
            let e = unsafe { &*e_ptr };
            if !e.ok {
                continue;
            }
            // SAFETY: guarded lock releases in reverse acquisition order.
            unsafe {
                sift_r3_pg_unlock_rel_oid(e.lookup_jrnl_oid, err);
                if err_failed(err) {
                    break 'body;
                }
                sift_r3_pg_unlock_rel_oid(e.lookup_relid, err);
                if err_failed(err) {
                    break 'body;
                }
                sift_r3_pg_unlock_rel_oid(e.entity_jrnl_oid, err);
                if err_failed(err) {
                    break 'body;
                }
                sift_r3_pg_unlock_rel_oid(e.entity_relid, err);
                if err_failed(err) {
                    break 'body;
                }
            }
        }
    };
    err_status(err)
}

pub unsafe extern "C" fn sift_r3_rs_preagg_probe_first_granule(
    heap: *mut c_void,
    base: *mut c_void,
    snap: *mut c_void,
    probe_fn: *const c_void,
    arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_r3_pg_preagg_probe_first_granule(heap, base, snap, probe_fn, arg, err) };
    err_status(err)
}
