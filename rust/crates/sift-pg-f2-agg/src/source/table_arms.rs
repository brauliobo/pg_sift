//! Rust-migrated `agg/scan_table.c` cutover (`sift_f2_agg_scan_table*`, `sift_agg_fold_*`),
//! eliminating `src/col/f2/agg/f2as_arms_hooks.c`.

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::pg::{INT2OID, INT4OID, INT8OID};
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f2_agg::scan::table_dict_leaves_mask;
use sift_vec::{VEC_LEN, VEC_WORDS};

use crate::common::{err_failed, err_status, finish_out, host_alloc_in};
use crate::leaf::pg::CSiftStoreScanOpts;
use crate::leaf::pg::rd_off;
use crate::leaf::pg::sift_f2as_pg_agg_dict_leaves;
use crate::leaf::pg::sift_f2as_pg_agg_ext_preds;
use crate::leaf::pg::sift_f2as_pg_agg_fold_batch_begin;
use crate::leaf::pg::sift_f2as_pg_agg_fold_slice;
use crate::leaf::pg::sift_f2as_pg_agg_par_attach;
use crate::leaf::pg::sift_f2as_pg_agg_preagg_setup;
use crate::leaf::pg::sift_f2as_pg_agg_recheck_row;
use crate::leaf::pg::sift_f2as_pg_agg_rows_bound_leaf;
use crate::leaf::pg::sift_f2as_pg_agg_scan_end;
use crate::leaf::pg::sift_f2as_pg_agg_scan_setup;
use crate::leaf::pg::sift_f2as_pg_agg_scope_router;
use crate::leaf::pg::sift_f2as_pg_agg_sink_fn;
use crate::leaf::pg::sift_f2as_pg_agg_spec_distinct;
use crate::leaf::pg::sift_f2as_pg_agg_star_joins_none;
use crate::leaf::pg::sift_f2as_pg_agg_vet_slice;
use crate::leaf::pg::sift_f2as_pg_agg_zone_tests;
use crate::leaf::pg::sift_f2as_pg_call_chunk_fn;
use crate::leaf::pg::sift_f2as_pg_col_rel;
use crate::leaf::pg::sift_f2as_pg_err_raise;
use crate::leaf::pg::sift_f2as_pg_part_dict_offer_fn;
use crate::leaf::pg::sift_f2as_pg_preagg_try_granule_fn;
use crate::leaf::pg::sift_f2as_pg_store_open;
use crate::leaf::pg::sift_f2as_pg_store_scan_open;
use crate::leaf::pg::sift_f2as_pg_store_scan_sink;
use crate::leaf::pg::sift_f2as_pg_vet_begin;
use crate::leaf::pg::sift_f2as_pg_vet_end;
use crate::leaf::pg::wr_off;
use crate::proj::host_store::CSiftStoreQuals;
use crate::source::datum_sink::{
    sift_f2_agg_can_part_dict, sift_f2_agg_flush_grans, sift_f2_agg_scan_leaves,
};
use crate::source::qual_dim::sift_r3_rs_agg_dyn_preds;
use sift_pg_agg_exec::compat::execution_kernels::topn_rows::sift_agg_rows_bound;
use sift_pg_f2_storage::storage::abi::base::{CColPred, CColValue};
use sift_pg_f2_storage::storage::abi::structs::CSiftF2Store;

use crate::consts::{
    AGG_COL_SIZE, AGG_SCAN_SIZE, OFF_AC_CLS, OFF_AC_LEAF, OFF_AS_BS, OFF_AS_COLS, OFF_AS_EMIT,
    OFF_AS_GRANS, OFF_AS_GROUP, OFF_AS_HOST, OFF_AS_IS_TABLE, OFF_AS_MEMBERS, OFF_AS_NCOLS,
    OFF_AS_PIPE, OFF_AS_ROUTER, OFF_AS_ROWS, OFF_AS_ROWS_REL, OFF_AS_ROWS_SNAP,
    OFF_AS_SCOPE_MEMBER, OFF_AS_SPEC, OFF_AS_STATS, OFF_AS_STORE_SCAN, OFF_AS_UNSAT,
    OFF_BS_ALL_ACT, OFF_BS_MASK, OFF_BS_NACT, OFF_COLREL_SCHEMA, OFF_SPEC_CPU_ROWS,
    OFF_SPEC_TID_RANGE, OFF_STATS_BATCHES, SCANKEY_SIZE, SIFT_VET_VM, SK_ROW_HEADER,
};
use sift_pg_agg_plan::plan::consts::SIFT_AGG_SCORE_ATTNO;
const SIFT_AGG_SPEC_SIZE: usize = 26552;
use sift_abi::col::SIFT_COL_CMP_IN;

const OFF_AS_VET: usize = 56;
const OFF_AS_PREAGG: usize = 240;
const OFF_AS_LEAVES: usize = 5408;
const OFF_AS_RECHECK: usize = 5424;
const OFF_AS_RECHECK_ARG: usize = 5432;
const OFF_AS_NSTORE: usize = 5440;
const OFF_AS_PUB: usize = 5448;

const OFF_AC_ATTNO: usize = 4;
const OFF_AC_SCALE: usize = 8;
const OFF_AC_NAN_OK: usize = 28;

const OFF_STATS_CHUNKS: usize = 544;
const OFF_STATS_BRIDGE_TIDS: usize = 552;
const OFF_BRIDGE_NTIDS: usize = 112;

const OFF_SPEC_SCOPE_WEIGHTS: usize = 8;
const OFF_SPEC_DERIVED_PREAGG: usize = 25936;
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

const OFF_SK_FLAGS: usize = 0;
const OFF_SK_ATTNO: usize = 4;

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
pub(crate) unsafe extern "C" fn sift_f2_agg_unit_weights(w: *const c_void) -> bool {
    if w.is_null() {
        return false;
    }
    let entries = unsafe { rd_off::<*const u8>(w, OFF_SW_ENTRIES) };
    if entries.is_null() {
        return false;
    }
    let mask = unsafe { rd_off::<u32>(w, OFF_SW_MASK) };
    for i in 0..=mask {
        let count =
            unsafe { rd_off::<u32>(entries.add((i as usize) * SW_ENT_SIZE), OFF_SW_ENT_COUNT) };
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
pub(crate) unsafe extern "C" fn sift_f2_agg_has_key(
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
    return_on_error!(err, ptr::null());
    let nl = nleaves.max(1) as usize;
    let out = unsafe { host_alloc_in(ptr::null_mut(), nl, 1, true) }.cast::<bool>();
    let ncols = unsafe { rd_off::<c_int>(s, OFF_AS_NCOLS) }.max(0) as usize;
    let cols_base = unsafe { rd_off::<*const u8>(s, OFF_AS_COLS) };
    let mut leaves = Vec::with_capacity(ncols);
    let mut ok = Vec::with_capacity(ncols);
    for i in 0..ncols {
        let leaf = unsafe { rd_off::<c_int>(cols_base.add(i * AGG_COL_SIZE), OFF_AC_LEAF) };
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
    rel: *mut HostRel,
    store: &CSiftF2Store,
    o: &mut CSiftStoreScanOpts,
    err: *mut SiftErrBuf,
) {
    let mut ext = ptr::null_mut();
    let mut next = 0i32;
    unsafe {
        sift_f2as_pg_agg_ext_preds(
            spec,
            rel,
            store.schema,
            store.att_first,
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
        o.bound = unsafe { sift_agg_rows_bound(rows.cast()) };
        o.bound_leaf =
            unsafe { rd_off::<c_int>(cols_base.add((col as usize) * AGG_COL_SIZE), OFF_AC_LEAF) };
    }
}

unsafe fn scope_table_unit_quals(
    s: *mut c_void,
    store: &CSiftF2Store,
    quals: &CSiftStoreQuals,
    spec_buf: &mut Vec<u8>,
    quals_out: &mut CSiftStoreQuals,
) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let spec = { rd_off::<*const c_void>(s, OFF_AS_SPEC) };
        let w = { rd_off::<*const c_void>(spec, OFF_SPEC_SCOPE_WEIGHTS) };
        if !sift_f2_agg_unit_weights(w) {
            return false;
        }
        let (byval, attno, typid, scale) = (
            rd_off::<bool>(w, OFF_SW_BYVAL),
            rd_off::<c_int>(w, OFF_SW_COL_ATTNO),
            rd_off::<u32>(w, OFF_SW_COL_TYPID),
            rd_off::<c_int>(w, OFF_SW_COL_SCALE),
        );
        let jleaf = rd_off::<c_int>(w, OFF_SW_COL_JLEAF);
        if !byval || jleaf != 0 || scale != 0 || attno <= 0 {
            return false;
        }
        if typid != INT2OID && typid != INT4OID && typid != INT8OID {
            return false;
        }
        let leaf = *store.att_first.add(attno as usize);
        if leaf < 0 {
            return false;
        }
        let entries = { rd_off::<*const u8>(w, OFF_SW_ENTRIES) };
        let mask = rd_off::<u32>(w, OFF_SW_MASK);
        let mut n = 0usize;
        for i in 0..=mask {
            if rd_off::<u32>(entries.add((i as usize) * SW_ENT_SIZE), OFF_SW_ENT_COUNT) != 0 {
                n += 1;
            }
        }
        spec_buf.resize(SIFT_AGG_SPEC_SIZE, 0);
        {
            ptr::copy_nonoverlapping(spec.cast::<u8>(), spec_buf.as_mut_ptr(), SIFT_AGG_SPEC_SIZE);
            wr_off(
                spec_buf.as_mut_ptr(),
                OFF_SPEC_SCOPE_WEIGHTS,
                ptr::null::<c_void>(),
            );
            wr_off(s, OFF_AS_SPEC, spec_buf.as_ptr().cast::<c_void>());
        }
        *quals_out = *quals;
        if n == 0 {
            quals_out.possible = false;
            return true;
        }
        let vals =
            host_alloc_in(ptr::null_mut(), n * size_of::<CColValue>(), 8, true).cast::<CColValue>();
        let mut k = 0usize;
        for i in 0..=mask {
            let ent = entries.add((i as usize) * SW_ENT_SIZE).cast::<c_void>();
            if rd_off::<u32>(ent, OFF_SW_ENT_COUNT) != 0 {
                let d = rd_off::<u64>(ent, OFF_SW_ENT_MEMBER);
                let iv = if typid == INT2OID {
                    i64::from(d as i16)
                } else if typid == INT4OID {
                    i64::from(d as i32)
                } else {
                    d as i64
                };
                (*vals.add(k)).v_bits = iv as u64;
                k += 1;
            }
        }
        let qn = quals_out.npreds.max(0) as usize;
        let preds = host_alloc_in(ptr::null_mut(), (qn + 1) * size_of::<CColPred>(), 8, true)
            .cast::<CColPred>();
        if qn > 0 {
            ptr::copy_nonoverlapping(quals_out.preds.cast::<CColPred>(), preds, qn);
        }

        (*preds.add(qn)).col = leaf;
        (*preds.add(qn)).op = SIFT_COL_CMP_IN as c_int;
        (*preds.add(qn)).nvals = k as c_int;
        (*preds.add(qn)).vals = vals;

        quals_out.preds = preds.cast();
        quals_out.npreds = (qn + 1) as c_int;
        true
    }
}

unsafe fn scan_prune_inputs(
    o: &mut CSiftStoreScanOpts,
    spec: *const c_void,
    rel: *mut HostRel,
    star: *mut c_void,
    stats: *mut c_void,
    err: *mut SiftErrBuf,
) -> bool {
    let zones =
        unsafe { sift_f2as_pg_agg_zone_tests(spec, rel.cast(), star, &mut o.nzones, stats, err) };
    o.zones = zones.cast();
    return_on_error!(err, false);
    let preds = (&raw mut o.dyn_preds).cast();
    let _ = unsafe { sift_r3_rs_agg_dyn_preds(spec, rel.cast(), &mut o.ndyn_preds, preds, err) };
    !err_failed(err)
}

/// # Safety
/// `s`, `rel`, `quals`, `snap`, `star`, `err` must be valid per the C-ABI contract.
pub(crate) unsafe extern "C" fn sift_r3_rs_agg_scan_table_morsels(
    s: *mut c_void,
    rel: *mut HostRel,
    quals: *const CSiftStoreQuals,
    snap: *mut sift_abi::HostSnap,
    star: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        (|| {
            let store = sift_f2as_pg_store_open(rel, err);
            if err_failed(err) || store.is_null() {
                return;
            }
            let q = &*quals;
            if q.recheck {
                sift_f2as_pg_err_raise(
                    2,
                    ptr::null_mut(),
                    0,
                    c"sift: an aggregate scan of a table with a qual its store does not decide exactly (core/store/table_qual.c)".as_ptr(),
                    c"".as_ptr(),
                    err,
                );

                return;
            }
            let o_ptr = host_alloc_in(ptr::null_mut(), size_of::<CSiftStoreScanOpts>(), 8, true)
                .cast::<CSiftStoreScanOpts>();

            wr_off(s, OFF_AS_HOST, rel);
            wr_off(s, OFF_AS_IS_TABLE, true);
            wr_off(s, OFF_AS_ROWS_REL, rel);
            wr_off(s, OFF_AS_ROWS_SNAP, snap);
            sift_f2as_pg_agg_scan_setup(s, (*(*store).schema).cols, (*store).att_first, star, err);

            return_on_error!(err);
            let mut nleaves = 0i32;
            let leaves = sift_f2_agg_scan_leaves(s, &mut nleaves);
            wr_off(s, OFF_AS_LEAVES, leaves);
            let spec = { rd_off::<*const c_void>(s, OFF_AS_SPEC) };
            let stats = rd_off::<*mut c_void>(s, OFF_AS_STATS);
            let tid_range = rd_off::<bool>(spec, OFF_SPEC_TID_RANGE);
            let nan_leaves = alloc_table_nan_leaves(s, (*store).ncols);
            let dict_leaves = alloc_table_dict_leaves(s, (*store).ncols, err);
            return_on_error!(err);
            let o = &mut *o_ptr;
            o.rel = rel;
            o.store = store;
            o.snap = snap;
            o.preds = q.preds.cast();
            o.npreds = q.npreds;
            o.leaves = leaves;
            o.nleaves = nleaves;
            o.nan_leaves = nan_leaves;
            o.dict_leaves = dict_leaves;
            o.router = rd_off::<*const c_void>(s, OFF_AS_ROUTER);
            o.grans = s.byte_add(OFF_AS_GRANS).cast();
            o.tids_unneeded = rd_off::<*mut c_void>(s, OFF_AS_ROWS).is_null()
                && !rd_off::<bool>(s, OFF_AS_MEMBERS)
                && !tid_range;
            o.deferred_leaves = true;
            table_merge_ext(spec, rel, &*(store), o, err);
            return_on_error!(err);
            table_set_bound(s, o);
            if !scan_prune_inputs(o, spec, rel, star, stats, err) {
                return;
            }
            let emit = { rd_off::<*const c_void>(s, OFF_AS_EMIT) };
            let preagg = if !emit.is_null() && !tid_range && !sift_f2as_pg_agg_spec_distinct(spec) {
                let mut sk = ptr::null();
                let mut nsk = 0i32;
                let mut pl = ptr::null();
                let pa = sift_f2as_pg_agg_preagg_setup(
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
                );
                return_on_error!(err);
                pa
            } else {
                ptr::null_mut()
            };
            wr_off(s, OFF_AS_PREAGG, preagg);
            o.gran_sink = if !preagg.is_null() {
                sift_f2as_pg_preagg_try_granule_fn().cast_mut()
            } else {
                ptr::null_mut()
            };
            o.gran_arg = preagg;
            let sc = sift_f2as_pg_store_scan_open(o, err);
            return_on_error!(err);

            wr_off(s, OFF_AS_STORE_SCAN, sc);
            wr_off(s, OFF_AS_UNSAT, !q.possible);
        })();
        err_status(err)
    }
}

/// # Safety
/// All pointer arguments must be valid per the C-ABI contract.
pub(crate) unsafe extern "C" fn sift_r3_rs_agg_scan_table_run(
    s: *mut c_void,
    rel: *mut HostRel,
    quals: *const CSiftStoreQuals,
    snap: *mut sift_abi::HostSnap,
    skip: *const u64,
    nskip: c_int,
    star: *mut c_void,
    next_chunk: *const c_void,
    chunk_arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        (|| {
            let store = sift_f2as_pg_store_open(rel, err);
            if err_failed(err) || store.is_null() {
                return;
            }
            let mut spec_buf = Vec::new();
            let mut quals_copy: CSiftStoreQuals = core::mem::zeroed();
            let use_q = if scope_table_unit_quals(
                s,
                &*(store),
                &*(quals),
                &mut spec_buf,
                &mut quals_copy,
            ) {
                &quals_copy
            } else {
                &*quals
            };
            if (*quals).recheck {
                sift_f2as_pg_err_raise(
                    2,
                    ptr::null_mut(),
                    0,
                    c"sift: an aggregate scan of a table with a qual its store does not decide exactly (core/store/table_qual.c)".as_ptr(),
                    c"".as_ptr(),
                    err,
                );

                return;
            }
            let spec = { rd_off::<*const c_void>(s, OFF_AS_SPEC) };
            let stats = rd_off::<*mut c_void>(s, OFF_AS_STATS);
            let tid_range = rd_off::<bool>(spec, OFF_SPEC_TID_RANGE);
            let mut o: CSiftStoreScanOpts = core::mem::zeroed();
            o.rel = rel;
            o.store = store;
            o.snap = snap;
            o.preds = use_q.preds.cast();
            o.npreds = use_q.npreds;
            o.skip_gens = skip;
            o.nskip_gens = nskip;
            o.row_mask = rd_off::<*const c_void>(spec, OFF_SPEC_CPU_ROWS);
            o.router = rd_off::<*const c_void>(s, OFF_AS_ROUTER);
            o.grans = s.byte_add(OFF_AS_GRANS).cast();
            o.tid_range = tid_range;
            o.tid_lo = rd_off::<u64>(spec, OFF_SPEC_TID_LO);
            o.tid_hi = rd_off::<u64>(spec, OFF_SPEC_TID_HI);

            wr_off(s, OFF_AS_HOST, rel);
            wr_off(s, OFF_AS_IS_TABLE, true);
            wr_off(s, OFF_AS_ROWS_REL, rel);
            wr_off(s, OFF_AS_ROWS_SNAP, snap);
            sift_f2as_pg_agg_scan_setup(s, (*(*store).schema).cols, (*store).att_first, star, err);

            return_on_error!(err);
            let pipe = rd_off::<*mut c_void>(s, OFF_AS_PIPE);
            let reads =
                use_q.possible && (pipe.is_null() || !sift_f2as_pg_agg_star_joins_none(star));
            o.leaves = sift_f2_agg_scan_leaves(s, &mut o.nleaves);
            if !scan_prune_inputs(&mut o, spec, rel, star, stats, err) {
                return;
            }
            table_merge_ext(spec, rel, &*(store), &mut o, err);
            return_on_error!(err);
            o.nan_leaves = alloc_table_nan_leaves(s, (*store).ncols);
            o.dict_leaves = alloc_table_dict_leaves(s, (*store).ncols, err);
            return_on_error!(err);
            if next_chunk.is_null() && sift_f2_agg_can_part_dict(s) {
                o.part_dict_sink = sift_f2as_pg_part_dict_offer_fn().cast_mut();
            }
            let (rows, group, scope_member) = (
                rd_off::<*mut c_void>(s, OFF_AS_ROWS),
                rd_off::<*mut c_void>(s, OFF_AS_GROUP),
                rd_off::<*mut c_void>(s, OFF_AS_SCOPE_MEMBER),
            );
            o.tids_unneeded = rows.is_null() && !(rd_off::<bool>(s, OFF_AS_MEMBERS)) && !tid_range;
            o.deferred_leaves = true;
            let want_preagg = scope_member.is_null()
                && use_q.possible
                && !tid_range
                && rows.is_null()
                && !group.is_null();
            let want_cover =
                reads && next_chunk.is_null() && o.ndyn_preds == 0 && o.row_mask.is_null();
            if want_preagg {
                let pa = sift_f2as_pg_agg_preagg_setup(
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
                    (&raw mut o.plan).cast(),
                    err,
                );
                return_on_error!(err);
                wr_off(s, OFF_AS_PREAGG, pa);
                if !pa.is_null() {
                    o.gran_sink = sift_f2as_pg_preagg_try_granule_fn().cast_mut();
                    o.gran_arg = pa;
                }
            }
            table_set_bound(s, &mut o);
            let derived_preagg = rd_off::<u32>(spec, OFF_SPEC_DERIVED_PREAGG);
            if derived_preagg == 0
                && o.row_mask.is_null()
                && scope_member.is_null()
                && use_q.possible
                && !tid_range
                && next_chunk.is_null()
                && pipe.is_null()
                && (!group.is_null()) != (!rows.is_null())
            {
                sift_f2as_pg_agg_par_attach(s, rel, snap, (*store).att_first, &mut o, err);
                return_on_error!(err);
            }
            let sink_fn = sift_f2as_pg_agg_sink_fn();
            if reads && next_chunk.is_null() {
                sift_f2as_pg_store_scan_sink(&o, sink_fn, s, err);
            } else if reads {
                let mut bridge = ptr::null();
                while sift_f2as_pg_call_chunk_fn(next_chunk, chunk_arg, &mut bridge, err) {
                    return_on_error!(err);
                    let ntids = rd_off::<u64>(bridge, OFF_BRIDGE_NTIDS);

                    *stats.byte_add(OFF_STATS_CHUNKS).cast::<u64>() += 1;
                    *stats.byte_add(OFF_STATS_BRIDGE_TIDS).cast::<u64>() += ntids;

                    o.bridge = bridge.cast();
                    sift_f2as_pg_store_scan_sink(&o, sink_fn, s, err);
                    return_on_error!(err);
                }
            }
            if !err_failed(err) {
                sift_f2_agg_flush_grans(s);
                sift_f2as_pg_agg_scan_end(s, star, err);
            }
        })();
        err_status(err)
    }
}

/// # Safety
/// All pointer arguments must be valid per the C-ABI contract.
pub(crate) unsafe extern "C" fn sift_r3_rs_agg_scan_table(
    spec: *const c_void,
    g: *mut c_void,
    rel: *mut HostRel,
    quals: *const CSiftStoreQuals,
    snap: *mut sift_abi::HostSnap,
    skip: *const u64,
    nskip: c_int,
    stats: *mut c_void,
    star: *mut c_void,
    next_chunk: *const c_void,
    chunk_arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let router = unsafe { sift_f2as_pg_agg_scope_router(spec, err) };
    sift_pg_base::try_status!(err_status(err));
    // SAFETY: `CAggScan` is `#[repr(C, align(64))]` POD and zero-initializable.
    let mut s_buf = Box::new(unsafe { core::mem::zeroed::<crate::scan::fill::CAggScan>() });
    let s = ptr::from_mut(s_buf.as_mut()).cast::<c_void>();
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
pub(crate) unsafe extern "C" fn sift_r3_rs_agg_fold_begin(
    spec: *const c_void,
    g: *mut c_void,
    heap: *mut HostRel,
    index: *mut HostRel,
    snap: *mut sift_abi::HostSnap,
    stats: *mut c_void,
    recheck: *const c_void,
    recheck_arg: *mut c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let res = (|| -> *mut c_void {
            let s = host_alloc_in(ptr::null_mut(), AGG_SCAN_SIZE, 64, true);
            let is_table = index.is_null();
            let host = if is_table { heap } else { index };

            wr_off(s, OFF_AS_SPEC, spec);
            wr_off(s, OFF_AS_GROUP, g);
            wr_off(s, OFF_AS_STATS, stats);
            wr_off(s, OFF_AS_RECHECK, recheck);
            wr_off(s, OFF_AS_RECHECK_ARG, recheck_arg);
            wr_off(s, OFF_AS_HOST, host);
            wr_off(s, OFF_AS_IS_TABLE, is_table);
            wr_off(s, OFF_AS_ROWS_REL, heap);
            wr_off(s, OFF_AS_ROWS_SNAP, snap);

            let (cols, first) = if !is_table {
                let cr = sift_f2as_pg_col_rel(index, false, ptr::null_mut(), err);
                if err_failed(err) || cr.is_null() {
                    return ptr::null_mut();
                }
                let sc = {
                    rd_off::<*const sift_pg_f2_storage::storage::abi::structs::CSiftColSchema>(
                        cr,
                        OFF_COLREL_SCHEMA,
                    )
                };
                let fi = { rd_off::<*const c_int>(cr, OFF_COLREL_FIRST) };
                ((*sc).cols, fi)
            } else {
                let st = sift_f2as_pg_store_open(heap, err);
                if err_failed(err) || st.is_null() {
                    return ptr::null_mut();
                }
                ((*(*st).schema).cols, (*st).att_first.cast_const())
            };

            sift_f2as_pg_agg_scan_setup(s, cols, first, ptr::null_mut(), err);

            return_on_error!(err, ptr::null_mut());

            sift_f2as_pg_vet_begin(
                s.byte_add(OFF_AS_VET),
                heap,
                snap,
                stats,
                ptr::null_mut(),
                err,
            );

            return_on_error!(err, ptr::null_mut());
            let ncols = (rd_off::<c_int>(s, OFF_AS_NCOLS)).max(0) as usize;
            let pub_arr = host_alloc_in(
                ptr::null_mut(),
                ncols.max(1) * size_of::<CFoldCol>(),
                8,
                false,
            )
            .cast::<CFoldCol>();
            let cols_base = { rd_off::<*const u8>(s, OFF_AS_COLS) };
            let mut nstore = 0i32;
            for i in 0..ncols {
                let cptr = cols_base.add(i * AGG_COL_SIZE).cast::<c_void>();
                let attno = rd_off::<c_int>(cptr, OFF_AC_ATTNO);
                if attno != SIFT_AGG_SCORE_ATTNO {
                    *pub_arr.add(nstore as usize) = CFoldCol {
                        attno,
                        leaf: rd_off::<c_int>(cptr, OFF_AC_LEAF),
                        cls: rd_off::<c_int>(cptr, OFF_AC_CLS),
                        scale: rd_off::<c_int>(cptr, OFF_AC_SCALE),
                    };

                    nstore += 1;
                }
            }

            wr_off(s, OFF_AS_PUB, pub_arr);
            wr_off(s, OFF_AS_NSTORE, nstore);

            s
        })();
        finish_out(out, err, res)
    }
}

/// # Safety
/// All pointer arguments must be valid per the C-ABI contract.
pub(crate) unsafe extern "C" fn sift_r3_rs_agg_fold_batch_scored(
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
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        (|| {
            sift_f2as_pg_agg_fold_batch_begin(s, vm_trusted, vm_arg, err);
            return_on_error!(err);
            let (stats, recheck, recheck_arg, bs) = (
                rd_off::<*mut u8>(s, OFF_AS_STATS),
                rd_off::<*const c_void>(s, OFF_AS_RECHECK),
                rd_off::<*mut c_void>(s, OFF_AS_RECHECK_ARG),
                s.byte_add(OFF_AS_BS),
            );
            let bs_mask = bs.byte_add(OFF_BS_MASK).cast::<u64>();
            let mut off = 0i32;
            while off < total {
                let n = (VEC_LEN as c_int).min(total - off);

                *stats.add(OFF_STATS_BATCHES).cast::<u64>() += 1;
                sift_f2as_pg_agg_vet_slice(s, ptr::null(), live, tid, SIFT_VET_VM, off, n, err);

                return_on_error!(err);
                if !maybe.is_null() {
                    let words = (n as usize).div_ceil(64).min(VEC_WORDS);
                    let mut n_active = rd_off::<u16>(bs, OFF_BS_NACT);
                    for w in 0..words {
                        let rem = (n as usize) - w * 64;
                        let lim = if rem >= 64 { !0u64 } else { (1u64 << rem) - 1 };
                        let mut bits = (*maybe.add((off as usize) / 64 + w)) & lim;
                        while bits != 0 {
                            let bit = bits.trailing_zeros() as usize;
                            bits &= bits - 1;
                            let r = w * 64 + bit;
                            let t = *tid.add((off as usize) + r);
                            let keep = sift_f2as_pg_agg_recheck_row(recheck, recheck_arg, t, err);
                            return_on_error!(err);
                            if keep {
                                *bs_mask.add(w) |= 1u64 << (r & 63);
                                n_active += 1;
                            }
                        }
                    }

                    wr_off(bs, OFF_BS_NACT, n_active);
                    wr_off(bs, OFF_BS_ALL_ACT, i32::from(n_active) == n);
                }
                if rd_off::<u16>(bs, OFF_BS_NACT) > 0 {
                    sift_f2as_pg_agg_fold_slice(s, views, score, tid, 0, off, n, err);
                    return_on_error!(err);
                }
                off += VEC_LEN as c_int;
            }
        })();
        err_status(err)
    }
}

/// # Safety
/// `s`, `err` must be valid per the C-ABI contract.
pub(crate) unsafe extern "C" fn sift_r3_rs_agg_fold_end(
    s: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        sift_f2as_pg_vet_end(s.byte_add(OFF_AS_VET), err);
        if !err_failed(err) {
            sift_f2as_pg_agg_scan_end(s, ptr::null_mut(), err);
        }
    }
    err_status(err)
}

pub(crate) use crate::source::part_reads::{
    f2agg_part_why, sift_r3_rs_f2agg_fetch, sift_r3_rs_f2agg_slab, sift_r3_rs_f2agg_vet,
    sift_r3_rs_f2agg_zones,
};
pub(crate) use crate::source::read::{
    sift_r3_rs_f2agg_begin, sift_r3_rs_f2agg_end, sift_r3_rs_f2agg_entry_meets_time,
    sift_r3_rs_f2agg_granule, sift_r3_rs_f2agg_granule_begin, sift_r3_rs_f2agg_granule_tids_rows,
    sift_r3_rs_f2agg_granule_views_rows, sift_r3_rs_f2agg_part_close,
    sift_r3_rs_f2agg_part_meets_time, sift_r3_rs_f2agg_part_open, sift_r3_rs_f2agg_pending,
    sift_r3_rs_f2agg_time_window,
};
pub(crate) use crate::source::scan_arms::sift_r3_rs_agg_scan_set_rows_bound;
