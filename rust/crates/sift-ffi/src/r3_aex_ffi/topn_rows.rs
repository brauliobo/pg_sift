//! Live C-ABI replacement for `src/agg/topn/rows.c` (733 LOC).
//!
//! Row Top-N heap / block-sort executor with dictionary code-range pruning,
//! SIMD leading-key threshold filtering, and cross-worker atomic bound sync.

use crate::agg1_exec_ffi::par_wordsink::SAGG_SRC_ATTR;
use crate::agg2_planner_ffi::star_intersect::SAGG_SRC_DIM;
pub(crate) use crate::core_runtime::shm_par::{
    sift_bound_i64, sift_bound_key_i64, sift_bound_load, sift_bound_raise,
};
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
pub(crate) use sift_abi::agg::{SCMP_GE, SCMP_GT, SCMP_LE, SCMP_LT};

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_vec::VEC_WORDS;

use crate::agg_exec_f2_ffi::{CSiftBatchSel, CSiftStrView, CSiftVec, SVEC_DICT32};
use crate::agg1_exec_ffi::{
    DATEOID, INT2OID, INT4OID, INT8OID, SIFT_AGG_MAX_KEYS, TEXTOID, TIMESTAMPOID, TIMESTAMPTZOID,
    VARCHAROID, alloc_pg_bytes, vec_is_valid,
};
use crate::c_host::sift_host_check_interrupts;
use crate::flip5_agg_exec::CSiftGranuleDict;

use super::agg_abi::{CSiftAggSpec, agg_col_same};
use super::topn_rows_filter::{code_range, simd_filter_key0};
use super::topn_topk_run::{
    CSiftAggTopKRun, sift_agg_topk_run_end, sift_agg_topk_run_worst, sift_rs_topk_run_finish,
    sift_rs_topk_run_new, sift_rs_topk_run_next, sift_rs_topk_run_put, sift_rs_topk_run_wants,
    sift_rs_topk_run_wants_compare,
};

const SHORT_TEXT_MAX: usize = 126;
const SIFT_AGG_ROWS_ALL: u32 = u32::MAX;
const SIFT_AGG_ROWS_ADDR_BITS: u32 = 48;
pub(crate) const SIFT_COLW_32: usize = 2;

type TopKValueFn = unsafe extern "C" fn(*mut c_void, i32, *mut bool) -> u64;
type TopKCompareFn = unsafe extern "C" fn(*mut c_void, i32, u64, bool, *mut c_void) -> i32;

/// C-ABI mirror of `SiftF2Bound` (size 16).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftF2Bound {
    pub active: bool,
    pub desc: bool,
    pub nulls_first: bool,
    pub ties: bool,
    pub worst_null: bool,
    pub _pad: [u8; 3],
    pub value: i64,
}

/// Opaque PG-context-allocated `SiftAggRows`.
#[repr(C)]
#[derive(Debug)]
pub struct CSiftAggRows {
    pub(crate) spec: *const CSiftAggSpec,
    pub(crate) run: *mut CSiftAggTopKRun,
    pub(crate) sort: *mut c_void,
    pub(crate) in_slot: *mut c_void,
    pub(crate) out_slot: *mut c_void,
    pub(crate) tmp: *mut HostMemCtx,
    pub(crate) values: [u64; SIFT_AGG_MAX_KEYS + 1],
    pub(crate) isnull: [bool; SIFT_AGG_MAX_KEYS + 1],
    pub(crate) base_typid: [u32; SIFT_AGG_MAX_KEYS],
    pub(crate) sbuf: [[u8; SHORT_TEXT_MAX + 1]; SIFT_AGG_MAX_KEYS],
    pub(crate) bound: CSiftF2Bound,
    pub(crate) shared_bound: *mut u64,
    pub(crate) bounded: bool,
    pub(crate) by_code: bool,
    pub(crate) simd_key0: bool,
    pub(crate) text_items: u32,
    pub(crate) desc: bool,
    pub(crate) source: u64,
    pub(crate) coded_out: u64,
    pub(crate) simd_pruned: u64,
}

#[repr(C)]
struct RowCand {
    r: *const CSiftAggRows,
    keyvec: *const *mut CSiftVec,
    row: u16,
    sbuf: [u8; SHORT_TEXT_MAX + 1],
}

#[repr(C)]
struct DatumCand {
    r: *const CSiftAggRows,
    values: *const u64,
    isnull: *const bool,
}

pub(crate) use super::leaf::{
    sift_r3_ps_collate_is_c, sift_r3_rows_cand_compare_fn, sift_r3_rows_datum_f4_wide,
    sift_r3_rows_datum_value_fn, sift_r3_rows_init_pg, sift_r3_rows_int_key_datum,
    sift_r3_rows_key_datum, sift_r3_rows_sort_end, sift_r3_rows_sort_finish,
    sift_r3_rows_sort_next, sift_r3_rows_sort_put, sift_r3_rows_sort_skip, sift_r3_rows_text_datum,
    sift_r3_rows_text_worst_bytes,
};
pub(crate) use super::sift_r3_mcxt_reset;

#[inline]
const fn text_type(typid: u32) -> bool {
    typid == TEXTOID || typid == VARCHAROID
}

#[inline]
const fn bound_type(typid: u32) -> bool {
    matches!(
        typid,
        INT2OID | INT4OID | INT8OID | DATEOID | TIMESTAMPOID | TIMESTAMPTZOID
    )
}

#[inline]
const fn bound_value(typid: u32, d: u64) -> i64 {
    if typid == INT2OID {
        (d as i16) as i64
    } else if typid == INT4OID || typid == DATEOID {
        (d as i32) as i64
    } else {
        d as i64
    }
}

#[inline]
pub(crate) const fn one_key(spec: &CSiftAggSpec) -> bool {
    spec.ntopk == 1 && !spec.topk_ties
}

unsafe fn by_code(spec: &CSiftAggSpec) -> bool {
    // SAFETY: inspects leading sort key column and collation.
    unsafe {
        let tk0 = spec.topk_item[0];
        let key0 = &*spec.key.add(tk0.pos as usize);
        key0.derive == 0
            && key0.src != SAGG_SRC_DIM
            && text_type(key0.typid)
            && tk0.collid != 0
            && sift_r3_ps_collate_is_c(tk0.collid)
    }
}

/// Returns whether key `k` can be dictionary-code pruned for row Top-N.
///
/// # Safety
/// `spec` must point to a valid `SiftAggSpec`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_rows_code_key(spec: *const CSiftAggSpec, k: i32) -> bool {
    // SAFETY: reads `spec->rows` and compares key `k` against leading sort key.
    unsafe {
        let spec = &*spec;
        if !spec.rows || !by_code(spec) {
            return false;
        }
        let tk0 = spec.topk_item[0];
        agg_col_same(&*spec.key.add(k as usize), &*spec.key.add(tk0.pos as usize))
    }
}

/// Returns rows pruned using encoded dictionary sort keys.
///
/// # Safety
/// `r` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_rows_coded_out(r: *const CSiftAggRows) -> u64 {
    // SAFETY: `r` is valid.
    unsafe { (*r).coded_out }
}

/// Returns rows pruned by SIMD leading-key threshold filtering.
///
/// # Safety
/// `r` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_rows_simd_pruned(r: *const CSiftAggRows) -> u64 {
    // SAFETY: `r` is valid.
    unsafe { (*r).simd_pruned }
}

/// Returns the active granule-pruning bound, or null if unbounded.
///
/// # Safety
/// `r` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_rows_bound(r: *const CSiftAggRows) -> *const CSiftF2Bound {
    // SAFETY: `r` is valid.
    unsafe {
        if (*r).bounded {
            &(*r).bound
        } else {
            ptr::null()
        }
    }
}

/// Attaches a cross-worker shared atomic bound to `r`.
///
/// # Safety
/// `r` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_rows_set_shared_bound(r: *mut CSiftAggRows, shared: *mut u64) {
    // SAFETY: `r` is valid.
    unsafe { (*r).shared_bound = shared };
}

/// Synchronizes local Top-N bound with cross-worker `SiftAtomicBound`.
///
/// # Safety
/// `r_ptr` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_rows_sync_bound(r_ptr: *mut CSiftAggRows) {
    // SAFETY: reads/raises atomic bound.
    unsafe {
        let r = &mut *r_ptr;
        if !r.bounded || r.shared_bound.is_null() {
            return;
        }
        if r.bound.active && !r.bound.worst_null {
            let key = sift_bound_key_i64(r.bound.value, r.bound.desc);
            if key != 0 {
                sift_bound_raise(r.shared_bound.cast(), key);
            }
        }
        let sb = sift_bound_load(r.shared_bound.cast());
        if sb != 0 {
            let sv = sift_bound_i64(sb, r.bound.desc);
            if !r.bound.active
                || (!r.bound.worst_null
                    && if r.bound.desc {
                        sv > r.bound.value
                    } else {
                        sv < r.bound.value
                    })
            {
                r.bound.active = true;
                r.bound.worst_null = false;
                r.bound.value = sv;
            }
        }
    }
}

/// Sets the partition source tag bits for incoming rows.
///
/// # Safety
/// `r` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_rows_source(r: *mut CSiftAggRows, source: u32) {
    // SAFETY: `r` is valid.
    unsafe { (*r).source = u64::from(source) << SIFT_AGG_ROWS_ADDR_BITS };
}

/// Returns the `key`-th sort column of the most recently popped winning row.
///
/// # Safety
/// `r` and `isnull` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_rows_key(
    r: *const CSiftAggRows,
    key: i32,
    isnull: *mut bool,
) -> u64 {
    // SAFETY: `key < SIFT_AGG_MAX_KEYS + 1`.
    unsafe {
        let rr = &*r;
        *isnull = rr.isnull[key as usize];
        rr.values[key as usize]
    }
}

/// Callback for `DatumCand` value lookup (`datum_value` / `put_value`).
///
/// # Safety
/// `ctx` and `isnull` must be valid pointers.
pub unsafe extern "C" fn sift_rs_rows_datum_value_cb(
    ctx: *mut c_void,
    item: i32,
    isnull: *mut bool,
) -> u64 {
    // SAFETY: reads `c.values[pos]` and `c.isnull[pos]`.
    unsafe {
        let c = &*ctx.cast::<DatumCand>();
        let tk = (*(*c.r).spec).topk_item[item as usize];
        let pos = tk.pos as usize;
        *isnull = *c.isnull.add(pos);
        *c.values.add(pos)
    }
}

unsafe fn rows_keep(r: &mut CSiftAggRows, err: *mut SiftErrBuf) -> SiftStatus {
    // SAFETY: inserts `r.values`/`r.isnull` into heap or block sort.
    unsafe {
        if r.sort.is_null() {
            return sift_rs_topk_run_put(r.run, r.values.as_ptr(), r.isnull.as_ptr(), err);
        }
        let n = (*r.spec).nkeys + 1;
        sift_r3_rows_sort_put(
            r.sort,
            r.in_slot,
            n,
            r.values.as_ptr(),
            r.isnull.as_ptr(),
            err,
        )
    }
}

#[inline]
pub(crate) unsafe fn rows_worst(
    r: &CSiftAggRows,
    item: i32,
    value: &mut u64,
    isnull: &mut bool,
) -> bool {
    // SAFETY: queries heap worst when not using unbounded sort.
    r.sort.is_null() && unsafe { sift_agg_topk_run_worst(r.run, item, value, isnull) }
}

/// Rust entrypoint for `sift_agg_rows_new`.
///
/// # Safety
/// `spec`, `out`, `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_agg_rows_new(
    cx: *mut HostMemCtx,
    spec: *const CSiftAggSpec,
    out: *mut *mut CSiftAggRows,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: allocates `CSiftAggRows` and initializes PG metadata / heap or sort.
    unsafe {
        let r_ptr =
            alloc_pg_bytes(cx, size_of::<CSiftAggRows>(), 8, true, err).cast::<CSiftAggRows>();
        if r_ptr.is_null() {
            return SiftStatus::ErrOom;
        }
        let r = &mut *r_ptr;
        let spec_ref = &*spec;
        r.spec = spec;
        let tk0 = spec_ref.topk_item[0];
        let key0 = &*spec_ref.key.add(tk0.pos as usize);
        r.bounded = !spec_ref.rows_unbounded
            && key0.derive == 0
            && key0.src == SAGG_SRC_ATTR
            && key0.jmember == 0
            && bound_type(key0.typid);
        r.by_code = by_code(spec_ref);

        let mut tupdesc = ptr::null_mut();
        let st = sift_r3_rows_init_pg(
            cx,
            spec,
            r.base_typid.as_mut_ptr(),
            &mut r.text_items,
            &mut r.simd_key0,
            &mut r.desc,
            r.bounded,
            r.by_code,
            &mut tupdesc,
            &mut r.sort,
            &mut r.in_slot,
            &mut r.out_slot,
            &mut r.tmp,
            err,
        );
        if !st.is_ok() {
            return st;
        }
        if spec_ref.topk != SIFT_AGG_ROWS_ALL {
            let st = sift_rs_topk_run_new(cx, spec, tupdesc, &mut r.run, err);
            if !st.is_ok() {
                return st;
            }
        }
        if r.bounded || r.by_code {
            r.bound = CSiftF2Bound {
                active: false,
                desc: r.desc,
                nulls_first: tk0.nulls_first,
                ties: !one_key(spec_ref),
                worst_null: false,
                _pad: [0; 3],
                value: 0,
            };
        }
        *out = r_ptr;
    }
    SiftStatus::Ok
}

/// Rust entrypoint for `sift_agg_rows_put`.
///
/// # Safety
/// `r_ptr`, `values`, `isnull`, `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_agg_rows_put(
    r_ptr: *mut CSiftAggRows,
    values: *const u64,
    isnull: *const bool,
    tid: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: checks heap threshold and stores row with packed `(tid | source)`.
    unsafe {
        let r = &mut *r_ptr;
        let mut c = DatumCand {
            r: r_ptr,
            values,
            isnull,
        };
        if r.sort.is_null() {
            let mut wants = false;
            let st = sift_rs_topk_run_wants(
                r.run,
                sift_r3_rows_datum_value_fn(),
                (&mut c as *mut DatumCand).cast(),
                &mut wants,
                err,
            );
            if !st.is_ok() || !wants {
                return st;
            }
        }
        let nkeys = (*r.spec).nkeys as usize;
        ptr::copy_nonoverlapping(values, r.values.as_mut_ptr(), nkeys);
        ptr::copy_nonoverlapping(isnull, r.isnull.as_mut_ptr(), nkeys);
        r.values[nkeys] = tid | r.source;
        r.isnull[nkeys] = false;
        rows_keep(r, err)
    }
}

/// Rust entrypoint for `sift_agg_rows_update`.
///
/// # Safety
/// `r_ptr`, `bs_ptr`, `keyvec`, `tid`, `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_agg_rows_update(
    r_ptr: *mut CSiftAggRows,
    bs_ptr: *const CSiftBatchSel,
    keyvec: *const *mut CSiftVec,
    tid: *const u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: SIMD-filters batch against leading key, offers survivors, and syncs bound.
    unsafe {
        let r = &mut *r_ptr;
        let bs = &*bs_ptr;
        let tk0 = (*r.spec).topk_item[0];
        let k0 = &**keyvec.add(tk0.pos as usize);
        let coded = r.by_code && k0.r#type == SVEC_DICT32;
        let old = super::sift_r3_mcxt_switch(r.tmp);
        let (mut lo, mut hi) = if coded {
            code_range(r, k0)
        } else {
            (0, u32::MAX)
        };
        let mut cand_buf = [0u64; VEC_WORDS];
        let use_cand = simd_filter_key0(r, bs, k0, coded, lo, hi, &mut cand_buf);
        let mask_slice = if use_cand { &cand_buf } else { &bs.mask };
        let words = usize::from(bs.n_raw).div_ceil(64);
        let nkeys = (*r.spec).nkeys as usize;
        let cmp_fn = sift_r3_rows_cand_compare_fn();

        let mut fail = SiftStatus::Ok;
        'outer: for (w, &word) in mask_slice.iter().enumerate().take(words) {
            let mut bits = word;
            while bits != 0 {
                let row = (w * 64 + bits.trailing_zeros() as usize) as u16;
                bits &= bits - 1;
                if coded && vec_is_valid(k0, usize::from(row)) {
                    let code = *k0.data.cast::<u32>().add(usize::from(row));
                    if code > hi || code < lo {
                        r.coded_out += 1;
                        continue;
                    }
                }
                if !r.run.is_null() {
                    let mut c = RowCand {
                        r: r_ptr,
                        keyvec,
                        row,
                        sbuf: [0u8; SHORT_TEXT_MAX + 1],
                    };
                    let mut wants = false;
                    let st = sift_rs_topk_run_wants_compare(
                        r.run,
                        cmp_fn,
                        (&mut c as *mut RowCand).cast(),
                        &mut wants,
                        err,
                    );
                    if !st.is_ok() {
                        fail = st;
                        break 'outer;
                    }
                    if !wants {
                        continue;
                    }
                }
                for i in 0..nkeys {
                    let st = sift_r3_rows_key_datum(
                        r.spec,
                        r.base_typid[i],
                        i as i32,
                        *keyvec.add(i),
                        row,
                        r.sbuf[i].as_mut_ptr(),
                        &mut r.values[i],
                        &mut r.isnull[i],
                        err,
                    );
                    if !st.is_ok() {
                        fail = st;
                        break 'outer;
                    }
                }
                r.values[nkeys] = *tid.add(usize::from(row)) | r.source;
                r.isnull[nkeys] = false;
                let st = rows_keep(r, err);
                if !st.is_ok() {
                    fail = st;
                    break 'outer;
                }
                if coded {
                    (lo, hi) = code_range(r, k0);
                }
            }
        }
        super::sift_r3_mcxt_switch(old);
        sift_r3_mcxt_reset(r.tmp);
        if !fail.is_ok() {
            return fail;
        }
        if r.bounded {
            let mut worst = 0u64;
            let mut worst_null = false;
            let has_w = rows_worst(r, 0, &mut worst, &mut worst_null);
            r.bound.active = has_w && (!worst_null || r.bound.nulls_first);
            r.bound.worst_null = worst_null;
            if r.bound.active && !worst_null {
                let typid = (*(*r.spec).key.add(tk0.pos as usize)).typid;
                r.bound.value = bound_value(typid, worst);
            }
            sift_agg_rows_sync_bound(r_ptr);
        }
    }
    SiftStatus::Ok
}

/// Rust entrypoint for `sift_agg_rows_put_raw`.
///
/// # Safety
/// `r_ptr`, `ival`, `str_p`, `slen`, `isnull`, `err` must be valid pointers.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_agg_rows_put_raw(
    r_ptr: *mut CSiftAggRows,
    ival: *const i64,
    str_p: *const *const u8,
    slen: *const u32,
    isnull: *const bool,
    tid: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: converts raw values into datums and offers row to heap/sort.
    unsafe {
        let r = &mut *r_ptr;
        let old = super::sift_r3_mcxt_switch(r.tmp);
        let nkeys = (*r.spec).nkeys as usize;
        let keys = (*r.spec).key;
        let mut st = SiftStatus::Ok;
        for i in 0..nkeys {
            let isn = *isnull.add(i);
            r.isnull[i] = isn;
            if isn {
                r.values[i] = 0;
            } else {
                let typid = (*keys.add(i)).typid;
                if text_type(typid) {
                    st = sift_r3_rows_text_datum(
                        *str_p.add(i),
                        *slen.add(i),
                        r.sbuf[i].as_mut_ptr(),
                        &mut r.values[i],
                        err,
                    );
                    if !st.is_ok() {
                        break;
                    }
                } else {
                    r.values[i] = sift_r3_rows_int_key_datum(typid, *ival.add(i));
                }
            }
        }
        if st.is_ok() {
            r.values[nkeys] = tid | r.source;
            r.isnull[nkeys] = false;
            let mut keep = true;
            if r.sort.is_null() {
                let mut c = DatumCand {
                    r: r_ptr,
                    values: r.values.as_ptr(),
                    isnull: r.isnull.as_ptr(),
                };
                st = sift_rs_topk_run_wants(
                    r.run,
                    sift_r3_rows_datum_value_fn(),
                    (&mut c as *mut DatumCand).cast(),
                    &mut keep,
                    err,
                );
            }
            if st.is_ok() && keep {
                st = rows_keep(r, err);
            }
        }
        super::sift_r3_mcxt_switch(old);
        sift_r3_mcxt_reset(r.tmp);
        st
    }
}

/// Rust entrypoint for `sift_agg_rows_finish`.
///
/// # Safety
/// `r_ptr`, `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_agg_rows_finish(
    r_ptr: *mut CSiftAggRows,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: finishes sort or top-K heap.
    unsafe {
        let r = &mut *r_ptr;
        if !r.sort.is_null() {
            sift_r3_rows_sort_finish(r.sort, err)
        } else {
            sift_rs_topk_run_finish(r.run, err)
        }
    }
}

/// Releases heap/sort resources owned by `SiftAggRows`.
///
/// # Safety
/// `r_ptr` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_rows_end(r_ptr: *mut CSiftAggRows) {
    // SAFETY: closes top-K run or block sort.
    unsafe {
        let r = &mut *r_ptr;
        if !r.run.is_null() {
            sift_agg_topk_run_end(r.run);
            return;
        }
        if r.sort.is_null() {
            return;
        }
        sift_r3_rows_sort_end(r.sort, r.in_slot, r.out_slot);
        r.sort = ptr::null_mut();
    }
}

/// Rust entrypoint for `sift_agg_rows_next`.
///
/// # Safety
/// `r_ptr`, `source`, `tid`, `got_out`, `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_agg_rows_next(
    r_ptr: *mut CSiftAggRows,
    source: *mut u32,
    tid: *mut u64,
    got_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: pops next winning row and unpacks `(source, tid)`.
    unsafe {
        let r = &mut *r_ptr;
        let nkeys = (*r.spec).nkeys as usize;
        let mut got = false;
        let st = if r.sort.is_null() {
            sift_rs_topk_run_next(
                r.run,
                r.values.as_mut_ptr(),
                r.isnull.as_mut_ptr(),
                &mut got,
                err,
            )
        } else {
            sift_r3_rows_sort_next(
                r.sort,
                r.out_slot,
                (nkeys + 1) as i32,
                r.values.as_mut_ptr(),
                r.isnull.as_mut_ptr(),
                &mut got,
                err,
            )
        };
        if !st.is_ok() {
            return st;
        }
        if !got {
            *got_out = false;
            return SiftStatus::Ok;
        }
        let addr = r.values[nkeys];
        *source = (addr >> SIFT_AGG_ROWS_ADDR_BITS) as u32;
        *tid = addr & ((1u64 << SIFT_AGG_ROWS_ADDR_BITS) - 1);
        *got_out = true;
    }
    SiftStatus::Ok
}

/// Rust entrypoint for `sift_agg_rows_skip`.
///
/// # Safety
/// `r_ptr`, `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_agg_rows_skip(
    r_ptr: *mut CSiftAggRows,
    mut n: i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: skips `n` rows in block sort or top-K heap.
    unsafe {
        let r = &mut *r_ptr;
        if !r.sort.is_null() {
            return sift_r3_rows_sort_skip(r.sort, n, err);
        }
        while n > 0 {
            n -= 1;
            let mut got = false;
            let st = sift_rs_topk_run_next(
                r.run,
                r.values.as_mut_ptr(),
                r.isnull.as_mut_ptr(),
                &mut got,
                err,
            );
            if !st.is_ok() || !got {
                return st;
            }
            let st = sift_host_check_interrupts(err);
            if !st.is_ok() {
                return st;
            }
        }
    }
    SiftStatus::Ok
}

/// Used by C `cand_compare` trampoline to extract text bytes from `SVEC_DICT32`/`SVEC_STRVIEW`.
///
/// # Safety
/// `v`, `ptr_out`, `len_out` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_rows_text_at(
    v: *const CSiftVec,
    row: u16,
    ptr_out: *mut *const u8,
    len_out: *mut u32,
) {
    // SAFETY: extracts byte pointer and length from `SVEC_DICT32` or `SVEC_STRVIEW`.
    unsafe {
        let vref = &*v;
        if vref.r#type == SVEC_DICT32 {
            let d = &*vref.dict.cast::<CSiftGranuleDict>();
            let code = *vref.data.cast::<u32>().add(usize::from(row)) as usize;
            let s = *d.off.add(code) as usize;
            let e = *d.off.add(code + 1) as usize;
            *len_out = (e - s) as u32;
            *ptr_out = d.bytes.add(s).cast();
        } else {
            let sv = &*vref.data.cast::<CSiftStrView>().add(usize::from(row));
            *len_out = sv.len;
            *ptr_out = if sv.len > 12 {
                sv.u.ptr.cast()
            } else {
                sv.prefix.as_ptr()
            };
        }
    }
}
