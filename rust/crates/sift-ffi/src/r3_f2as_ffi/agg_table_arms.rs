//! Rust-migrated `agg/scan_table.c` cutover (`sift_f2_agg_scan_table*`, `sift_agg_fold_*`),
//! eliminating `src/col/f2/agg/f2as_arms_hooks.c`.

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::pg::{INT2OID, INT4OID, INT8OID};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_agg::scan::table_dict_leaves_mask;
use sift_vec::{VEC_LEN, VEC_WORDS};

use crate::f2d_storage_ffi::abi::{CColPred, CColValue};
use crate::f2d_storage_ffi::abi_structs::CSiftF2Store;
use crate::f2e_f2agg_ffi::host_alloc_in;
use crate::r3_aex_ffi::topn_rows::sift_agg_rows_bound;
use crate::r3_f2as_ffi::agg_datum_sink::{
    sift_f2_agg_can_part_dict, sift_f2_agg_flush_grans, sift_f2_agg_scan_leaves,
};
use crate::r3_f2as_ffi::agg_qual_dim::sift_r3_rs_agg_dyn_preds;
use crate::r3_f2as_ffi::pg_leaf::{
    CSiftStoreScanOpts, rd_off, sift_f2as_pg_agg_dict_leaves, sift_f2as_pg_agg_ext_preds,
    sift_f2as_pg_agg_fold_batch_begin, sift_f2as_pg_agg_fold_slice, sift_f2as_pg_agg_par_attach,
    sift_f2as_pg_agg_preagg_setup, sift_f2as_pg_agg_recheck_row, sift_f2as_pg_agg_rows_bound_leaf,
    sift_f2as_pg_agg_scan_end, sift_f2as_pg_agg_scan_setup, sift_f2as_pg_agg_scope_router,
    sift_f2as_pg_agg_sink_fn, sift_f2as_pg_agg_spec_distinct, sift_f2as_pg_agg_star_joins_none,
    sift_f2as_pg_agg_vet_slice, sift_f2as_pg_agg_zone_tests, sift_f2as_pg_call_chunk_fn,
    sift_f2as_pg_col_rel, sift_f2as_pg_err_raise, sift_f2as_pg_part_dict_offer_fn,
    sift_f2as_pg_preagg_try_granule_fn, sift_f2as_pg_store_open, sift_f2as_pg_store_scan_open,
    sift_f2as_pg_store_scan_sink, sift_f2as_pg_vet_begin, sift_f2as_pg_vet_end, wr_off,
};
use crate::r3_f2as_ffi::proj_host_store::CSiftStoreQuals;
use crate::r3_f2as_ffi::{err_failed, err_status, finish_out};

const AGG_SCAN_SIZE: usize = 6208;
const AGG_COL_SIZE: usize = 760;
const SIFT_AGG_SPEC_SIZE: usize = 26552;
use sift_abi::col::SIFT_COLOP_IN;
const SIFT_AGG_SCORE_ATTNO: c_int = -1;
const SIFT_VET_VM: c_int = 1;

const OFF_AS_SPEC: usize = 0;
const OFF_AS_GROUP: usize = 8;
const OFF_AS_ROWS: usize = 16;
const OFF_AS_EMIT: usize = 24;
const OFF_AS_STATS: usize = 48;
const OFF_AS_VET: usize = 56;
const OFF_AS_ROWS_REL: usize = 136;
const OFF_AS_ROWS_SNAP: usize = 144;
const OFF_AS_MEMBERS: usize = 232;
const OFF_AS_PREAGG: usize = 240;
const OFF_AS_NCOLS: usize = 248;
const OFF_AS_COLS: usize = 256;
const OFF_AS_SCOPE_MEMBER: usize = 264;
const OFF_AS_IS_TABLE: usize = 320;
const OFF_AS_HOST: usize = 328;
const OFF_AS_BS: usize = 384;
const OFF_AS_PIPE: usize = 5264;
const OFF_AS_ROUTER: usize = 5368;
const OFF_AS_STORE_SCAN: usize = 5392;
const OFF_AS_UNSAT: usize = 5400;
const OFF_AS_LEAVES: usize = 5408;
const OFF_AS_RECHECK: usize = 5424;
const OFF_AS_RECHECK_ARG: usize = 5432;
const OFF_AS_NSTORE: usize = 5440;
const OFF_AS_PUB: usize = 5448;
const OFF_AS_GRANS: usize = 5960;

const OFF_AC_LEAF: usize = 0;
const OFF_AC_ATTNO: usize = 4;
const OFF_AC_SCALE: usize = 8;
const OFF_AC_CLS: usize = 24;
const OFF_AC_NAN_OK: usize = 28;

const OFF_BS_MASK: usize = 0;
const OFF_BS_NACT: usize = 4370;
const OFF_BS_ALL_ACT: usize = 4372;

const OFF_STATS_BATCHES: usize = 0;
const OFF_STATS_CHUNKS: usize = 544;
const OFF_STATS_BRIDGE_TIDS: usize = 552;
const OFF_BRIDGE_NTIDS: usize = 112;

const OFF_SPEC_CPU_ROWS: usize = 0;
const OFF_SPEC_SCOPE_WEIGHTS: usize = 8;
const OFF_SPEC_DERIVED_PREAGG: usize = 25936;
const OFF_SPEC_TID_RANGE: usize = 26496;
const OFF_SPEC_TID_LO: usize = 26504;
const OFF_SPEC_TID_HI: usize = 26512;

const OFF_SW_COL_ATTNO: usize = 0;
const OFF_SW_COL_TYPID: usize = 4;
const OFF_SW_COL_SCALE: usize = 8;
const OFF_SW_COL_JLEAF: usize = 12;
const OFF_SW_ENTRIES: usize = 64;
const OFF_SW_MASK: usize = 72;
const OFF_SW_BYVAL: usize = 78;
const SW_ENT_SIZE: usize = 16;
const OFF_SW_ENT_MEMBER: usize = 0;
const OFF_SW_ENT_COUNT: usize = 8;

const SCANKEY_SIZE: usize = 72;
const OFF_SK_FLAGS: usize = 0;
const OFF_SK_ATTNO: usize = 4;
const SK_ROW_HEADER: c_int = 0x0004;

const OFF_COLREL_SCHEMA: usize = 8;
const OFF_COLREL_FIRST: usize = 704;

#[repr(C)]
#[derive(Copy, Clone)]
struct CFoldCol {
    attno: c_int,
    leaf: c_int,
    cls: c_int,
    scale: c_int,
}

/// Pure Rust export of `sift_f2_agg_unit_weights` (`scan_table.c`).
///
/// # Safety
/// `w` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_agg_unit_weights(w: *const c_void) -> bool {
    if w.is_null() {
        return false;
    }
    let entries = unsafe { rd_off::<*const u8>(w, OFF_SW_ENTRIES) };
    if entries.is_null() {
        return false;
    }
    let mask = unsafe { rd_off::<u32>(w, OFF_SW_MASK) };
    for i in 0..=mask {
        let count = unsafe {
            rd_off::<u32>(
                entries.add((i as usize) * SW_ENT_SIZE).cast(),
                OFF_SW_ENT_COUNT,
            )
        };
        if count > 1 {
            return false;
        }
    }
    true
}

/// Pure Rust export of `sift_f2_agg_has_key` (`scan_table.c`).
///
/// # Safety
/// `keys` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_agg_has_key(
    keys: *const c_void,
    nkeys: c_int,
    attno: i16,
) -> bool {
    let base = keys.cast::<u8>();
    for i in 0..nkeys.max(0) as usize {
        let k = unsafe { base.add(i * SCANKEY_SIZE).cast::<c_void>() };
        let k_att = unsafe { rd_off::<i16>(k, OFF_SK_ATTNO) };
        let k_flags = unsafe { rd_off::<c_int>(k, OFF_SK_FLAGS) };
        if k_att == attno && (k_flags & SK_ROW_HEADER) == 0 {
            return true;
        }
    }
    false
}

/// Pure Rust export of `sift_agg_fold_cols` (`scan_table.c`).
///
/// # Safety
/// `s`, `n` must be valid per the C-ABI contract.
pub unsafe extern "C" fn sift_agg_fold_cols(s: *const c_void, n: *mut c_int) -> *const c_void {
    unsafe {
        *n = rd_off(s, OFF_AS_NSTORE);
        rd_off(s, OFF_AS_PUB)
    }
}

unsafe fn alloc_table_nan_leaves(s: *const c_void, nleaves: c_int) -> *mut bool {
    let nl = nleaves.max(1) as usize;
    let out = unsafe { host_alloc_in(ptr::null_mut(), nl, 1, true) }.cast::<bool>();
    let ncols = unsafe { rd_off::<c_int>(s, OFF_AS_NCOLS) }.max(0) as usize;
    let cols_base = unsafe { rd_off::<*const u8>(s, OFF_AS_COLS) };
    for i in 0..ncols {
        let cptr = unsafe { cols_base.add(i * AGG_COL_SIZE).cast::<c_void>() };
        let leaf = unsafe { rd_off::<c_int>(cptr, OFF_AC_LEAF) };
        if leaf >= 0 && (leaf as usize) < nl {
            unsafe { *out.add(leaf as usize) = rd_off::<bool>(cptr, OFF_AC_NAN_OK) };
        }
    }
    out
}

unsafe fn alloc_table_dict_leaves(
    s: *const c_void,
    nleaves: c_int,
    err: *mut SiftErrBuf,
) -> *const bool {
    let by_col = unsafe { sift_f2as_pg_agg_dict_leaves(s, err) };
    if err_failed(err) {
        return ptr::null();
    }
    let nl = nleaves.max(1) as usize;
    let out = unsafe { host_alloc_in(ptr::null_mut(), nl, 1, true) }.cast::<bool>();
    let ncols = unsafe { rd_off::<c_int>(s, OFF_AS_NCOLS) }.max(0) as usize;
    let cols_base = unsafe { rd_off::<*const u8>(s, OFF_AS_COLS) };
    let mut leaves = Vec::with_capacity(ncols);
    let mut ok = Vec::with_capacity(ncols);
    for i in 0..ncols {
        let leaf = unsafe { rd_off::<c_int>(cols_base.add(i * AGG_COL_SIZE).cast(), OFF_AC_LEAF) };
        leaves.push(leaf);
        ok.push(unsafe { *by_col.add(i) });
    }
    let res = table_dict_leaves_mask(&leaves, &ok, nleaves.max(0) as usize);
    for (idx, val) in res.into_iter().enumerate() {
        unsafe { *out.add(idx) = val };
    }
    out
}

unsafe fn table_merge_ext(
    spec: *const c_void,
    rel: *mut c_void,
    store: *const CSiftF2Store,
    o: &mut CSiftStoreScanOpts,
    err: *mut SiftErrBuf,
) {
    let mut ext: *mut CColPred = ptr::null_mut();
    let mut next = 0i32;
    unsafe {
        sift_f2as_pg_agg_ext_preds(
            spec,
            rel,
            (*store).schema,
            (*store).att_first,
            &mut ext,
            &mut next,
            err,
        );
    }
    if err_failed(err) || next <= 0 {
        return;
    }
    let total = (o.npreds + next) as usize;
    let all = unsafe { host_alloc_in(ptr::null_mut(), total * size_of::<CColPred>(), 8, false) }
        .cast::<CColPred>();
    if o.npreds > 0 {
        unsafe { ptr::copy_nonoverlapping(o.preds, all, o.npreds as usize) };
    }
    unsafe { ptr::copy_nonoverlapping(ext, all.add(o.npreds as usize), next as usize) };
    o.preds = all;
    o.npreds += next;
    o.ext_recheck = true;
}

unsafe fn table_set_bound(s: *const c_void, o: &mut CSiftStoreScanOpts) {
    let col = unsafe { sift_f2as_pg_agg_rows_bound_leaf(s) };
    if col >= 0 {
        let rows = unsafe { rd_off::<*const c_void>(s, OFF_AS_ROWS) };
        let cols_base = unsafe { rd_off::<*const u8>(s, OFF_AS_COLS) };
        o.bound = unsafe { sift_agg_rows_bound(rows.cast()).cast() };
        o.bound_leaf = unsafe {
            rd_off::<c_int>(
                cols_base.add((col as usize) * AGG_COL_SIZE).cast(),
                OFF_AC_LEAF,
            )
        };
    }
}

unsafe fn scope_table_unit_quals(
    s: *mut c_void,
    store: *const CSiftF2Store,
    quals: *const CSiftStoreQuals,
    spec_buf: &mut Vec<u8>,
    quals_out: &mut CSiftStoreQuals,
) -> bool {
    let spec = unsafe { rd_off::<*const c_void>(s, OFF_AS_SPEC) };
    let w = unsafe { rd_off::<*const c_void>(spec, OFF_SPEC_SCOPE_WEIGHTS) };
    if !unsafe { sift_f2_agg_unit_weights(w) } {
        return false;
    }
    let byval = unsafe { rd_off::<bool>(w, OFF_SW_BYVAL) };
    let attno = unsafe { rd_off::<c_int>(w, OFF_SW_COL_ATTNO) };
    let typid = unsafe { rd_off::<u32>(w, OFF_SW_COL_TYPID) };
    let scale = unsafe { rd_off::<c_int>(w, OFF_SW_COL_SCALE) };
    let jleaf = unsafe { rd_off::<c_int>(w, OFF_SW_COL_JLEAF) };
    if !byval || jleaf != 0 || scale != 0 || attno <= 0 {
        return false;
    }
    if typid != INT2OID && typid != INT4OID && typid != INT8OID {
        return false;
    }
    let leaf = unsafe { *(*store).att_first.add(attno as usize) };
    if leaf < 0 {
        return false;
    }
    let entries = unsafe { rd_off::<*const u8>(w, OFF_SW_ENTRIES) };
    let mask = unsafe { rd_off::<u32>(w, OFF_SW_MASK) };
    let mut n = 0usize;
    for i in 0..=mask {
        if unsafe {
            rd_off::<u32>(
                entries.add((i as usize) * SW_ENT_SIZE).cast(),
                OFF_SW_ENT_COUNT,
            )
        } != 0
        {
            n += 1;
        }
    }
    spec_buf.resize(SIFT_AGG_SPEC_SIZE, 0);
    unsafe {
        ptr::copy_nonoverlapping(spec.cast::<u8>(), spec_buf.as_mut_ptr(), SIFT_AGG_SPEC_SIZE);
        wr_off(
            spec_buf.as_mut_ptr().cast::<c_void>(),
            OFF_SPEC_SCOPE_WEIGHTS,
            ptr::null::<c_void>(),
        );
        wr_off(s, OFF_AS_SPEC, spec_buf.as_ptr().cast::<c_void>());
    }
    *quals_out = unsafe { *quals };
    if n == 0 {
        quals_out.possible = false;
        return true;
    }
    let vals = unsafe { host_alloc_in(ptr::null_mut(), n * size_of::<CColValue>(), 8, true) }
        .cast::<CColValue>();
    let mut k = 0usize;
    for i in 0..=mask {
        let ent = unsafe { entries.add((i as usize) * SW_ENT_SIZE).cast::<c_void>() };
        if unsafe { rd_off::<u32>(ent, OFF_SW_ENT_COUNT) } != 0 {
            let d = unsafe { rd_off::<u64>(ent, OFF_SW_ENT_MEMBER) };
            let iv = if typid == INT2OID {
                i64::from(d as i16)
            } else if typid == INT4OID {
                i64::from(d as i32)
            } else {
                d as i64
            };
            unsafe { (*vals.add(k)).v_bits = iv as u64 };
            k += 1;
        }
    }
    let qn = quals_out.npreds.max(0) as usize;
    let preds =
        unsafe { host_alloc_in(ptr::null_mut(), (qn + 1) * size_of::<CColPred>(), 8, true) }
            .cast::<CColPred>();
    if qn > 0 {
        unsafe { ptr::copy_nonoverlapping(quals_out.preds.cast::<CColPred>(), preds, qn) };
    }
    unsafe {
        (*preds.add(qn)).col = leaf;
        (*preds.add(qn)).op = SIFT_COLOP_IN as c_int;
        (*preds.add(qn)).nvals = k as c_int;
        (*preds.add(qn)).vals = vals;
    }
    quals_out.preds = preds.cast();
    quals_out.npreds = (qn + 1) as c_int;
    true
}

/// # Safety
/// `s`, `rel`, `quals`, `snap`, `star`, `err` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_rs_agg_scan_table_morsels(
    s: *mut c_void,
    rel: *mut c_void,
    quals: *const CSiftStoreQuals,
    snap: *mut c_void,
    star: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    (|| {
        let store = unsafe { sift_f2as_pg_store_open(rel, err) };
        if err_failed(err) || store.is_null() {
            return;
        }
        let q = unsafe { &*quals };
        if q.recheck {
            unsafe {
                sift_f2as_pg_err_raise(
                    2,
                    ptr::null_mut(),
                    0,
                    c"sift: an aggregate scan of a table with a qual its store does not decide exactly (core/store/table_qual.c)".as_ptr(),
                    c"".as_ptr(),
                    err,
                );
            }
            return;
        }
        let o_ptr =
            unsafe { host_alloc_in(ptr::null_mut(), size_of::<CSiftStoreScanOpts>(), 8, true) }
                .cast::<CSiftStoreScanOpts>();
        unsafe {
            wr_off(s, OFF_AS_HOST, rel);
            wr_off(s, OFF_AS_IS_TABLE, true);
            wr_off(s, OFF_AS_ROWS_REL, rel);
            wr_off(s, OFF_AS_ROWS_SNAP, snap);
            sift_f2as_pg_agg_scan_setup(s, (*(*store).schema).cols, (*store).att_first, star, err);
        }
        if err_failed(err) {
            return;
        }
        let mut nleaves = 0i32;
        let leaves = unsafe { sift_f2_agg_scan_leaves(s, &mut nleaves) };
        unsafe { wr_off(s, OFF_AS_LEAVES, leaves) };
        let spec = unsafe { rd_off::<*const c_void>(s, OFF_AS_SPEC) };
        let stats = unsafe { rd_off::<*mut c_void>(s, OFF_AS_STATS) };
        let tid_range = unsafe { rd_off::<bool>(spec, OFF_SPEC_TID_RANGE) };
        let nan_leaves = unsafe { alloc_table_nan_leaves(s, (*store).ncols) };
        let dict_leaves = unsafe { alloc_table_dict_leaves(s, (*store).ncols, err) };
        if err_failed(err) {
            return;
        }
        let o = unsafe { &mut *o_ptr };
        o.rel = rel;
        o.store = store;
        o.snap = snap;
        o.preds = q.preds.cast();
        o.npreds = q.npreds;
        o.leaves = leaves;
        o.nleaves = nleaves;
        o.nan_leaves = nan_leaves;
        o.dict_leaves = dict_leaves;
        o.router = unsafe { rd_off::<*const c_void>(s, OFF_AS_ROUTER) };
        o.grans = unsafe { s.cast::<u8>().add(OFF_AS_GRANS).cast() };
        o.tids_unneeded = unsafe {
            rd_off::<*mut c_void>(s, OFF_AS_ROWS).is_null()
                && !rd_off::<bool>(s, OFF_AS_MEMBERS)
                && !tid_range
        };
        o.deferred_leaves = true;
        unsafe { table_merge_ext(spec, rel, store, o, err) };
        if err_failed(err) {
            return;
        }
        unsafe { table_set_bound(s, o) };
        o.zones =
            unsafe { sift_f2as_pg_agg_zone_tests(spec, rel, star, &mut o.nzones, stats, err) };
        if err_failed(err) {
            return;
        }
        let _ = unsafe {
            sift_r3_rs_agg_dyn_preds(spec, rel, &mut o.ndyn_preds, &mut o.dyn_preds, err)
        };
        if err_failed(err) {
            return;
        }
        let emit = unsafe { rd_off::<*const c_void>(s, OFF_AS_EMIT) };
        let preagg =
            if !emit.is_null() && !tid_range && !unsafe { sift_f2as_pg_agg_spec_distinct(spec) } {
                let mut sk = ptr::null();
                let mut nsk = 0i32;
                let mut pl = ptr::null();
                let pa = unsafe {
                    sift_f2as_pg_agg_preagg_setup(
                        s,
                        ptr::null_mut(),
                        snap,
                        (*store).att_first,
                        ptr::null_mut(),
                        false,
                        ptr::null(),
                        0,
                        &mut sk,
                        &mut nsk,
                        &mut pl,
                        err,
                    )
                };
                if err_failed(err) {
                    return;
                }
                pa
            } else {
                ptr::null_mut()
            };
        unsafe { wr_off(s, OFF_AS_PREAGG, preagg) };
        o.gran_sink = if !preagg.is_null() {
            unsafe { sift_f2as_pg_preagg_try_granule_fn() }
        } else {
            ptr::null()
        };
        o.gran_arg = preagg;
        let sc = unsafe { sift_f2as_pg_store_scan_open(o, err) };
        if err_failed(err) {
            return;
        }
        unsafe {
            wr_off(s, OFF_AS_STORE_SCAN, sc);
            wr_off(s, OFF_AS_UNSAT, !q.possible);
        }
    })();
    err_status(err)
}

/// # Safety
/// All pointer arguments must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_rs_agg_scan_table_run(
    s: *mut c_void,
    rel: *mut c_void,
    quals: *const CSiftStoreQuals,
    snap: *mut c_void,
    skip: *const u64,
    nskip: c_int,
    star: *mut c_void,
    next_chunk: *const c_void,
    chunk_arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    (|| {
        let store = unsafe { sift_f2as_pg_store_open(rel, err) };
        if err_failed(err) || store.is_null() {
            return;
        }
        let mut spec_buf = Vec::new();
        let mut quals_copy: CSiftStoreQuals = unsafe { core::mem::zeroed() };
        let use_q =
            if unsafe { scope_table_unit_quals(s, store, quals, &mut spec_buf, &mut quals_copy) } {
                &quals_copy
            } else {
                unsafe { &*quals }
            };
        if unsafe { (*quals).recheck } {
            unsafe {
                sift_f2as_pg_err_raise(
                    2,
                    ptr::null_mut(),
                    0,
                    c"sift: an aggregate scan of a table with a qual its store does not decide exactly (core/store/table_qual.c)".as_ptr(),
                    c"".as_ptr(),
                    err,
                );
            }
            return;
        }
        let spec = unsafe { rd_off::<*const c_void>(s, OFF_AS_SPEC) };
        let stats = unsafe { rd_off::<*mut c_void>(s, OFF_AS_STATS) };
        let tid_range = unsafe { rd_off::<bool>(spec, OFF_SPEC_TID_RANGE) };
        let mut o: CSiftStoreScanOpts = unsafe { core::mem::zeroed() };
        o.rel = rel;
        o.store = store;
        o.snap = snap;
        o.preds = use_q.preds.cast();
        o.npreds = use_q.npreds;
        o.skip_gens = skip;
        o.nskip_gens = nskip;
        o.row_mask = unsafe { rd_off::<*const c_void>(spec, OFF_SPEC_CPU_ROWS) };
        o.router = unsafe { rd_off::<*const c_void>(s, OFF_AS_ROUTER) };
        o.grans = unsafe { s.cast::<u8>().add(OFF_AS_GRANS).cast() };
        o.tid_range = tid_range;
        o.tid_lo = unsafe { rd_off::<u64>(spec, OFF_SPEC_TID_LO) };
        o.tid_hi = unsafe { rd_off::<u64>(spec, OFF_SPEC_TID_HI) };
        unsafe {
            wr_off(s, OFF_AS_HOST, rel);
            wr_off(s, OFF_AS_IS_TABLE, true);
            wr_off(s, OFF_AS_ROWS_REL, rel);
            wr_off(s, OFF_AS_ROWS_SNAP, snap);
            sift_f2as_pg_agg_scan_setup(s, (*(*store).schema).cols, (*store).att_first, star, err);
        }
        if err_failed(err) {
            return;
        }
        let pipe = unsafe { rd_off::<*mut c_void>(s, OFF_AS_PIPE) };
        let reads = use_q.possible
            && (pipe.is_null() || !unsafe { sift_f2as_pg_agg_star_joins_none(star) });
        o.leaves = unsafe { sift_f2_agg_scan_leaves(s, &mut o.nleaves) };
        o.zones =
            unsafe { sift_f2as_pg_agg_zone_tests(spec, rel, star, &mut o.nzones, stats, err) };
        if err_failed(err) {
            return;
        }
        let _ = unsafe {
            sift_r3_rs_agg_dyn_preds(spec, rel, &mut o.ndyn_preds, &mut o.dyn_preds, err)
        };
        if err_failed(err) {
            return;
        }
        unsafe { table_merge_ext(spec, rel, store, &mut o, err) };
        if err_failed(err) {
            return;
        }
        o.nan_leaves = unsafe { alloc_table_nan_leaves(s, (*store).ncols) };
        o.dict_leaves = unsafe { alloc_table_dict_leaves(s, (*store).ncols, err) };
        if err_failed(err) {
            return;
        }
        if next_chunk.is_null() && unsafe { sift_f2_agg_can_part_dict(s) } {
            o.part_dict_sink = unsafe { sift_f2as_pg_part_dict_offer_fn() };
        }
        let rows = unsafe { rd_off::<*mut c_void>(s, OFF_AS_ROWS) };
        let group = unsafe { rd_off::<*mut c_void>(s, OFF_AS_GROUP) };
        let scope_member = unsafe { rd_off::<*mut c_void>(s, OFF_AS_SCOPE_MEMBER) };
        o.tids_unneeded =
            rows.is_null() && !unsafe { rd_off::<bool>(s, OFF_AS_MEMBERS) } && !tid_range;
        o.deferred_leaves = true;
        let want_preagg = scope_member.is_null()
            && use_q.possible
            && !tid_range
            && rows.is_null()
            && !group.is_null();
        let want_cover = reads && next_chunk.is_null() && o.ndyn_preds == 0 && o.row_mask.is_null();
        if want_preagg {
            let pa = unsafe {
                sift_f2as_pg_agg_preagg_setup(
                    s,
                    rel,
                    snap,
                    (*store).att_first,
                    star,
                    want_cover,
                    o.preds,
                    o.npreds,
                    &mut o.skip_gens,
                    &mut o.nskip_gens,
                    &mut o.plan,
                    err,
                )
            };
            if err_failed(err) {
                return;
            }
            unsafe { wr_off(s, OFF_AS_PREAGG, pa) };
            if !pa.is_null() {
                o.gran_sink = unsafe { sift_f2as_pg_preagg_try_granule_fn() };
                o.gran_arg = pa;
            }
        }
        unsafe { table_set_bound(s, &mut o) };
        let derived_preagg = unsafe { rd_off::<u32>(spec, OFF_SPEC_DERIVED_PREAGG) };
        if derived_preagg == 0
            && o.row_mask.is_null()
            && scope_member.is_null()
            && use_q.possible
            && !tid_range
            && next_chunk.is_null()
            && pipe.is_null()
            && (!group.is_null()) != (!rows.is_null())
        {
            unsafe { sift_f2as_pg_agg_par_attach(s, rel, snap, (*store).att_first, &mut o, err) };
            if err_failed(err) {
                return;
            }
        }
        let sink_fn = unsafe { sift_f2as_pg_agg_sink_fn() };
        if reads && next_chunk.is_null() {
            unsafe { sift_f2as_pg_store_scan_sink(&o, sink_fn, s, err) };
        } else if reads {
            let mut bridge = ptr::null();
            while unsafe { sift_f2as_pg_call_chunk_fn(next_chunk, chunk_arg, &mut bridge, err) } {
                if err_failed(err) {
                    return;
                }
                let ntids = unsafe { rd_off::<u64>(bridge, OFF_BRIDGE_NTIDS) };
                unsafe {
                    *stats.cast::<u8>().add(OFF_STATS_CHUNKS).cast::<u64>() += 1;
                    *stats.cast::<u8>().add(OFF_STATS_BRIDGE_TIDS).cast::<u64>() += ntids;
                }
                o.bridge = bridge;
                unsafe { sift_f2as_pg_store_scan_sink(&o, sink_fn, s, err) };
                if err_failed(err) {
                    return;
                }
            }
        }
        if !err_failed(err) {
            unsafe {
                sift_f2_agg_flush_grans(s);
                sift_f2as_pg_agg_scan_end(s, star, err);
            }
        }
    })();
    err_status(err)
}

/// # Safety
/// All pointer arguments must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_rs_agg_scan_table(
    spec: *const c_void,
    g: *mut c_void,
    rel: *mut c_void,
    quals: *const CSiftStoreQuals,
    snap: *mut c_void,
    skip: *const u64,
    nskip: c_int,
    stats: *mut c_void,
    star: *mut c_void,
    next_chunk: *const c_void,
    chunk_arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let router = unsafe { sift_f2as_pg_agg_scope_router(spec, err) };
    if err_failed(err) {
        return err_status(err);
    }
    let mut s_buf = vec![0u64; AGG_SCAN_SIZE / 8];
    let s = s_buf.as_mut_ptr().cast::<c_void>();
    unsafe {
        wr_off(s, OFF_AS_SPEC, spec);
        wr_off(s, OFF_AS_GROUP, g);
        wr_off(s, OFF_AS_STATS, stats);
        wr_off(s, OFF_AS_ROUTER, router);
        sift_r3_rs_agg_scan_table_run(
            s, rel, quals, snap, skip, nskip, star, next_chunk, chunk_arg, err,
        )
    }
}

/// # Safety
/// All pointer arguments must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_rs_agg_fold_begin(
    spec: *const c_void,
    g: *mut c_void,
    heap: *mut c_void,
    index: *mut c_void,
    snap: *mut c_void,
    stats: *mut c_void,
    recheck: *const c_void,
    recheck_arg: *mut c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = (|| -> *mut c_void {
        let s = unsafe { host_alloc_in(ptr::null_mut(), AGG_SCAN_SIZE, 64, true) };
        let is_table = index.is_null();
        let host = if is_table { heap } else { index };
        unsafe {
            wr_off(s, OFF_AS_SPEC, spec);
            wr_off(s, OFF_AS_GROUP, g);
            wr_off(s, OFF_AS_STATS, stats);
            wr_off(s, OFF_AS_RECHECK, recheck);
            wr_off(s, OFF_AS_RECHECK_ARG, recheck_arg);
            wr_off(s, OFF_AS_HOST, host);
            wr_off(s, OFF_AS_IS_TABLE, is_table);
            wr_off(s, OFF_AS_ROWS_REL, heap);
            wr_off(s, OFF_AS_ROWS_SNAP, snap);
        }
        let (cols, first) = if !is_table {
            let cr = unsafe { sift_f2as_pg_col_rel(index, false, ptr::null_mut(), err) };
            if err_failed(err) || cr.is_null() {
                return ptr::null_mut();
            }
            let sc = unsafe {
                rd_off::<*const crate::f2d_storage_ffi::abi_structs::CSiftColSchema>(
                    cr,
                    OFF_COLREL_SCHEMA,
                )
            };
            let fi = unsafe { rd_off::<*const c_int>(cr, OFF_COLREL_FIRST) };
            (unsafe { (*sc).cols }, fi)
        } else {
            let st = unsafe { sift_f2as_pg_store_open(heap, err) };
            if err_failed(err) || st.is_null() {
                return ptr::null_mut();
            }
            (unsafe { (*(*st).schema).cols }, unsafe {
                (*st).att_first.cast_const()
            })
        };
        unsafe {
            sift_f2as_pg_agg_scan_setup(s, cols, first, ptr::null_mut(), err);
        }
        if err_failed(err) {
            return ptr::null_mut();
        }
        unsafe {
            sift_f2as_pg_vet_begin(
                s.cast::<u8>().add(OFF_AS_VET).cast(),
                heap,
                snap,
                stats,
                ptr::null_mut(),
                err,
            );
        }
        if err_failed(err) {
            return ptr::null_mut();
        }
        let ncols = unsafe { rd_off::<c_int>(s, OFF_AS_NCOLS) }.max(0) as usize;
        let pub_arr = unsafe {
            host_alloc_in(
                ptr::null_mut(),
                ncols.max(1) * size_of::<CFoldCol>(),
                8,
                false,
            )
        }
        .cast::<CFoldCol>();
        let cols_base = unsafe { rd_off::<*const u8>(s, OFF_AS_COLS) };
        let mut nstore = 0i32;
        for i in 0..ncols {
            let cptr = unsafe { cols_base.add(i * AGG_COL_SIZE).cast::<c_void>() };
            let attno = unsafe { rd_off::<c_int>(cptr, OFF_AC_ATTNO) };
            if attno != SIFT_AGG_SCORE_ATTNO {
                unsafe {
                    *pub_arr.add(nstore as usize) = CFoldCol {
                        attno,
                        leaf: rd_off::<c_int>(cptr, OFF_AC_LEAF),
                        cls: rd_off::<c_int>(cptr, OFF_AC_CLS),
                        scale: rd_off::<c_int>(cptr, OFF_AC_SCALE),
                    };
                }
                nstore += 1;
            }
        }
        unsafe {
            wr_off(s, OFF_AS_PUB, pub_arr);
            wr_off(s, OFF_AS_NSTORE, nstore);
        }
        s
    })();
    unsafe { finish_out(out, err, res) }
}

/// # Safety
/// All pointer arguments must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_rs_agg_fold_batch_scored(
    s: *mut c_void,
    tid: *const u64,
    live: *const u64,
    maybe: *const u64,
    views: *const c_void,
    score: *const f32,
    total: c_int,
    vm_trusted: *const c_void,
    vm_arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    (|| {
        unsafe { sift_f2as_pg_agg_fold_batch_begin(s, vm_trusted, vm_arg, err) };
        if err_failed(err) {
            return;
        }
        let stats = unsafe { rd_off::<*mut u8>(s, OFF_AS_STATS) };
        let recheck = unsafe { rd_off::<*const c_void>(s, OFF_AS_RECHECK) };
        let recheck_arg = unsafe { rd_off::<*mut c_void>(s, OFF_AS_RECHECK_ARG) };
        let bs = unsafe { s.cast::<u8>().add(OFF_AS_BS).cast::<c_void>() };
        let bs_mask = unsafe { bs.cast::<u8>().add(OFF_BS_MASK).cast::<u64>() };
        let mut off = 0i32;
        while off < total {
            let n = (VEC_LEN as c_int).min(total - off);
            unsafe {
                *stats.add(OFF_STATS_BATCHES).cast::<u64>() += 1;
                sift_f2as_pg_agg_vet_slice(s, ptr::null(), live, tid, SIFT_VET_VM, off, n, err);
            }
            if err_failed(err) {
                return;
            }
            if !maybe.is_null() {
                let words = (n as usize).div_ceil(64).min(VEC_WORDS);
                let mut n_active = unsafe { rd_off::<u16>(bs, OFF_BS_NACT) };
                for w in 0..words {
                    let rem = (n as usize) - w * 64;
                    let lim = if rem >= 64 { !0u64 } else { (1u64 << rem) - 1 };
                    let mut bits = unsafe { *maybe.add((off as usize) / 64 + w) } & lim;
                    while bits != 0 {
                        let bit = bits.trailing_zeros() as usize;
                        bits &= bits - 1;
                        let r = w * 64 + bit;
                        let t = unsafe { *tid.add((off as usize) + r) };
                        let keep =
                            unsafe { sift_f2as_pg_agg_recheck_row(recheck, recheck_arg, t, err) };
                        if err_failed(err) {
                            return;
                        }
                        if keep {
                            unsafe { *bs_mask.add(w) |= 1u64 << (r & 63) };
                            n_active += 1;
                        }
                    }
                }
                unsafe {
                    wr_off(bs, OFF_BS_NACT, n_active);
                    wr_off(bs, OFF_BS_ALL_ACT, i32::from(n_active) == n);
                }
            }
            if unsafe { rd_off::<u16>(bs, OFF_BS_NACT) } > 0 {
                unsafe { sift_f2as_pg_agg_fold_slice(s, views, score, tid, 0, off, n, err) };
                if err_failed(err) {
                    return;
                }
            }
            off += VEC_LEN as c_int;
        }
    })();
    err_status(err)
}

/// # Safety
/// `s`, `err` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_rs_agg_fold_end(
    s: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        sift_f2as_pg_vet_end(s.cast::<u8>().add(OFF_AS_VET).cast(), err);
        if !err_failed(err) {
            sift_f2as_pg_agg_scan_end(s, ptr::null_mut(), err);
        }
    }
    err_status(err)
}

pub use crate::r3_f2as_ffi::agg_read::{
    sift_r3_rs_f2agg_begin, sift_r3_rs_f2agg_end, sift_r3_rs_f2agg_entry_meets_time,
    sift_r3_rs_f2agg_granule, sift_r3_rs_f2agg_granule_begin, sift_r3_rs_f2agg_granule_tids_rows,
    sift_r3_rs_f2agg_granule_views_rows, sift_r3_rs_f2agg_part_close,
    sift_r3_rs_f2agg_part_meets_time, sift_r3_rs_f2agg_part_open, sift_r3_rs_f2agg_pending,
    sift_r3_rs_f2agg_time_window,
};
pub use crate::r3_f2as_ffi::agg_read_ext::{
    f2agg_part_why, sift_r3_rs_f2agg_fetch, sift_r3_rs_f2agg_slab, sift_r3_rs_f2agg_vet,
    sift_r3_rs_f2agg_zones,
};
pub use crate::r3_f2as_ffi::agg_scan_arms::sift_r3_rs_agg_scan_set_rows_bound;
