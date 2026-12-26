//! Rust-owned `unnest/run` orchestration (`sift_agg_unnest_run`, `sift_agg_unnest_scan_rows`,
//! `sift_f2_unnest_open`, `sift_f2_unnest_batch`, `sift_f2_unnest_pull_end`).

pub mod abi;
pub mod cols;
pub mod host;
pub mod member;
pub mod morsel;
pub mod open;
pub mod par_cb;
pub mod rows;
pub mod xtest;

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::slice;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_agg::unnest::r3_exec::active_elem_span;
use sift_vec::VEC_WORDS;

use crate::agg_exec_f2_ffi::{CSiftVec, SVEC_DICT32, SVEC_I64, SVEC_STRVIEW};
use crate::agg2_planner_ffi::unnest_core::{CSiftUnnestIn, sift_unnest_done, sift_unnest_expand};
use crate::f2::scope::legacy_r3::check_interrupts;
use crate::f2::scope::unnest::dict_map::emit::{dict_begin_batch, dict_elem_keep};
use crate::f2::scope::unnest::emit::{
    emit_heap_row_inner, emit_pairs_inner, emit_test_heap_row_inner, heap_flush_inner,
};
use crate::f2::scope::unnest::par::agg_unnest_par_inner;
use crate::f2::scope::unnest::par_gen::sift_f2_unnest_par_ok;
use crate::f2::scope::unnest::run::abi::*;
use crate::f2::scope::unnest::run::cols::{
    count_grans, json_column, member_column, nan_col, presence_column, sift_f2_unnest_close,
};
use crate::f2::scope::unnest::run::rows::{
    decide_tests, drop_failed, restrict_pre_vet, restrict_quals, restrict_where, scope_filter,
    star_filter, star_parent_left, vet_rows, xtest_open_inner,
};
use crate::f2::scope::unnest::two_outer::sift_f2_unnest_apply_two_cov_mask;
use crate::f2e_f2agg_ffi::map_cover_ffi::sift_rs_mc_cover;
use crate::r3_aex_ffi::agg_abi::CSiftAggSpec;
use crate::r3_apv_ffi::pipe_ffi::exports::sift_agg_pipe_semi_reset;
use crate::r3_f2_gp_ffi::granule_vec_ffi::layout::{
    sift_granule_dict_materialize_range, sift_r3_granule_dict_views,
};
use crate::r3_f2as_ffi::agg_small::CSiftF2ExtBatch;
use crate::r3_f2as_ffi::sink_ext_core::{sift_r3_rs_pull_begin, sift_r3_rs_pull_end};
use crate::r3_f2as_ffi::sink_ext_granule::sift_r3_rs_pull_next;
use crate::r3_f2as_ffi::sink_ext_slice::CSiftF2ElemStream;
pub(crate) use open::unnest_open_run_inner;
pub(crate) use par_cb::{par_elem_keep, par_fold_slot, par_next_batch, par_redo};

unsafe extern "C" {
    fn sift_agg_map_preagg_try_granule(arg: *mut c_void, o: *const c_void) -> bool;
    pub(super) fn sift_f2_unnest_scope_sink(
        arg: *mut c_void,
        bs: *const crate::agg_exec_f2_ffi::CSiftBatchSel,
        keys: *const *mut CSiftVec,
        args: *const *mut CSiftVec,
    );
}

pub(super) fn elem_col_in_distinct(spec: &CSiftAggSpec, c: c_int) -> bool {
    for j in 0..(spec.naggs.max(0) as usize) {
        // SAFETY: `j < spec.naggs`.
        let a = unsafe { &*spec.agg.add(j) };
        let is_dist = a.kind == sift_abi::agg::SAGG_COUNT_DISTINCT || a.kind == 17 || a.kind == 18;
        if is_dist && a.arg.src == UN_SRC_ELEM && a.arg.slot == c {
            return true;
        }
        for x in 0..(a.nxcols.max(0) as usize) {
            if a.xcol[x].src == UN_SRC_ELEM && a.xcol[x].slot == c {
                return true;
            }
        }
    }
    false
}

/// # Safety
/// `u`, `es`, `ev`, and `err` must be valid.
pub(crate) unsafe fn elem_vecs(
    u: &mut CUnRun,
    s: usize,
    es: &CSiftF2ElemStream,
    ev: &mut [CSiftVec; UN_XELEM_COLS],
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let st = &u.st[s];
    // SAFETY: `st.el` is valid.
    let ord_slot = elem_ord_slot(unsafe { &*st.el });
    let nchild = st.nchild.max(0) as usize;
    for pc in 0..nchild {
        let c = st.child_slot[pc] as usize;
        if es.child_type[pc] == SVEC_DICT32 && !es.child_dict[pc].is_null() {
            // SAFETY: copies granule dict header into `u.elem_kdict[s][c]`.
            unsafe {
                u.elem_kdict[s][c].d = *es.child_dict[pc];
                u.elem_kdict[s][c].gen_id = 0;
                let mut v: CSiftVec = core::mem::zeroed();
                v.r#type = SVEC_DICT32;
                v.data = es.child_data[pc].cast_mut();
                v.valid = es.child_valid[pc].cast_mut();
                v.len = es.n_elems.min(u32::from(u16::MAX)) as u16;
                v.dict = (&raw const u.elem_kdict[s][c].d).cast();
                ev[c] = v;
            }
        } else {
            // SAFETY: decodes element column vec under `SIFT_HOST_TRY`.
            crate::try_status!(unsafe {
                u_pg_elem_col_vec(
                    st.el,
                    c as c_int,
                    st.etype[c],
                    es.child_data[pc],
                    es.child_valid[pc],
                    es.n_elems,
                    u.bcx,
                    &mut ev[c],
                    err,
                )
            });
        }
    }
    if ord_slot >= 0 {
        let ne = (es.n_elems as usize).max(1);
        let ord_p = unsafe {
            u_pg_alloc(
                u.bcx,
                ptr::null_mut(),
                0,
                ne * size_of::<i64>() + UN_VEC_PAD,
                UN_VEC_ALIGN,
                true,
                err,
            )
        };
        if ord_p.is_null() {
            return status_from_err(err);
        }
        let vw = (es.n_elems as usize).div_ceil(64) + 1;
        let valid = match unsafe { pg_alloc_slice::<u64>(u.bcx, vw, true, err) } {
            Ok(p) => p,
            Err(st) => return st,
        };
        let ord = ord_p.cast::<i64>();
        let lay = &es.layout;
        for p in 0..(lay.n_parents as usize) {
            // SAFETY: `lay.offsets` has `n_parents + 1` entries.
            let (lo, hi) = unsafe { (*lay.offsets.add(p), *lay.offsets.add(p + 1)) };
            for e in lo..hi {
                // SAFETY: `e < es.n_elems`.
                unsafe {
                    *ord.add(e as usize) = i64::from(e - lo + 1);
                    *valid.add((e >> 6) as usize) |= 1u64 << (e & 63);
                }
            }
        }
        // SAFETY: POD zero init.
        let mut v: CSiftVec = unsafe { core::mem::zeroed() };
        v.r#type = SVEC_I64;
        v.data = ord.cast();
        v.valid = valid;
        v.len = es.n_elems.min(u32::from(u16::MAX)) as u16;
        v.dense = true;
        ev[ord_slot as usize] = v;
    }
    SiftStatus::Ok
}

/// # Safety
/// `u`, `es`, `v`, and `err` must be valid.
pub(crate) unsafe fn unnest_materialize_dict_inner(
    u: &mut CUnRun,
    s: c_int,
    c: c_int,
    es: &CSiftF2ElemStream,
    mut lo: u32,
    mut hi: u32,
    v: &mut CSiftVec,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if v.r#type != SVEC_DICT32 || v.dict.is_null() {
        return SiftStatus::Ok;
    }
    if u.mat_cx.is_null() {
        // SAFETY: gets parent of `u.bcx` and creates `mat_cx`.
        let parent = unsafe { u_pg_mcxt_ctx(u.bcx, 0) };
        u.mat_cx =
            unsafe { sift_f2agg_mcxt_create(parent, c"sift f2 unnest dict mat".as_ptr(), err) };
        if u.mat_cx.is_null() {
            return status_from_err(err);
        }
    }
    if u.mat_gen != es.gcx_gen {
        // SAFETY: resets `mat_cx` and releases decode budget.
        unsafe {
            MemoryContextReset(u.mat_cx);
            sift_agg_budget_release(u.budget, UN_AMEM_DECODE, u.mat_reserved);
            u.mat_reserved = 0;
            ptr::write_bytes(u.mat.as_mut_ptr(), 0, UN_XSTREAMS);
        }
        u.mat_gen = es.gcx_gen;
    }
    let su = s as usize;
    let cu = c as usize;
    if u.mat[su][cu].dict_sv.is_null() || u.mat[su][cu].out.is_null() {
        // SAFETY: `v.dict` is non-null.
        let dn = unsafe { (*v.dict.cast::<crate::flip5_agg_exec::CSiftGranuleDict>()).n };
        let need_sv = if u.mat[su][cu].dict_sv.is_null() {
            u64::from(dn.max(1)) * (size_of::<crate::agg_exec_f2_ffi::CSiftStrView>() as u64)
        } else {
            0
        };
        let need_out = if u.mat[su][cu].out.is_null() {
            ((es.n_elems as usize) * size_of::<crate::agg_exec_f2_ffi::CSiftStrView>()).max(1)
                as u64
                + UN_VEC_PAD as u64
        } else {
            0
        };
        let need = need_sv + need_out;
        // SAFETY: reserves decode budget.
        if !unsafe { sift_agg_budget_try_reserve(u.budget, UN_AMEM_DECODE, need) } {
            if u.mat_reserved > 0 {
                unsafe {
                    MemoryContextReset(u.mat_cx);
                    sift_agg_budget_release(u.budget, UN_AMEM_DECODE, u.mat_reserved);
                    u.mat_reserved = 0;
                    ptr::write_bytes(u.mat.as_mut_ptr(), 0, UN_XSTREAMS);
                }
            }
            unsafe { sift_agg_budget_reserve_force(u.budget, UN_AMEM_DECODE, need) };
        }
        u.mat_reserved += need;
    }
    if u.mat[su][cu].dict_sv.is_null() {
        let mut dsv: *mut crate::agg_exec_f2_ffi::CSiftStrView = ptr::null_mut();
        // SAFETY: direct Rust `sift_r3_granule_dict_views`.
        crate::try_status!(unsafe {
            sift_r3_granule_dict_views(v.dict.cast(), u.mat_cx.cast(), (&raw mut dsv).cast(), err)
        });
        u.mat[su][cu].dict_sv = dsv;
    }
    if u.mat[su][cu].out.is_null() {
        let sz = ((es.n_elems as usize) * size_of::<crate::agg_exec_f2_ffi::CSiftStrView>()).max(1)
            + UN_VEC_PAD;
        let op = unsafe { u_pg_alloc(u.mat_cx, ptr::null_mut(), 0, sz, UN_VEC_ALIGN, false, err) };
        if op.is_null() {
            return status_from_err(err);
        }
        u.mat[su][cu].out = op.cast();
    }
    if hi > es.n_elems {
        hi = es.n_elems;
    }
    if lo > hi {
        lo = hi;
    }
    let m = &mut u.mat[su][cu];
    // SAFETY: `u.stats` is valid.
    let stats = unsafe { &mut *u.stats };
    if !m.has_range || lo >= m.hi {
        // SAFETY: direct Rust `sift_granule_dict_materialize_range`.
        stats.dict_mat_elems += u64::from(unsafe {
            sift_granule_dict_materialize_range(
                (v as *mut CSiftVec).cast(),
                lo,
                hi,
                es.n_elems,
                m.dict_sv.cast(),
                m.out.cast(),
            )
        });
        m.lo = lo;
        m.hi = hi;
        m.has_range = true;
        return SiftStatus::Ok;
    }
    if lo >= m.lo && hi <= m.hi {
        v.r#type = SVEC_STRVIEW;
        v.data = m.out.cast();
        v.dict = ptr::null();
        return SiftStatus::Ok;
    }
    let mut mat_span = |a: u32, b_end: u32| {
        let mut tmp = *v;
        stats.dict_mat_elems += u64::from(unsafe {
            sift_granule_dict_materialize_range(
                (&raw mut tmp).cast(),
                a,
                b_end,
                es.n_elems,
                m.dict_sv.cast(),
                m.out.cast(),
            )
        });
    };
    if lo < m.lo {
        mat_span(lo, hi.min(m.lo));
        m.lo = lo;
    }
    if hi > m.hi {
        mat_span(lo.max(m.hi), hi);
        m.hi = hi;
    }
    v.r#type = SVEC_STRVIEW;
    v.data = m.out.cast();
    v.dict = ptr::null();
    SiftStatus::Ok
}

pub(super) unsafe fn expand_unnest_loop(
    u: &mut CUnRun,
    un_in: &CSiftUnnestIn,
    fact: *const CSiftVec,
    elems: *const CSiftVec,
    fallback: *mut u64,
    check_reject: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut cur = crate::agg2_planner_ffi::unnest_core::CSiftUnnestCursor::default();
    while !unsafe { sift_unnest_done(un_in, &cur) } {
        let m = unsafe {
            sift_unnest_expand(un_in, &mut cur, u.pidx, u.eidx, UN_BATCH_LIMIT, fallback)
        };
        if let Err(st) = check_interrupts(err) {
            return st;
        }
        if m > 0 {
            crate::try_status!(unsafe { emit_pairs_inner(u, fact, elems, m, err) });
        }
        if check_reject && !u.stream_rejected.is_null() && unsafe { *u.stream_rejected } {
            return SiftStatus::Ok;
        }
    }
    SiftStatus::Ok
}

pub(super) unsafe fn fold_heap_fallback(
    u: &mut CUnRun,
    b: &CSiftF2ExtBatch,
    cols: *const CSiftVec,
    heap_mask: &[u64; VEC_WORDS],
    words: usize,
    check_pulled: bool,
    allow_tests: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut rows: Vec<(u64, u32)> = Vec::new();
    for (w, &mw) in heap_mask.iter().enumerate().take(words) {
        let mut bits = mw;
        while bits != 0 {
            let bit = bits.trailing_zeros();
            bits &= bits - 1;
            let r = (w as u32) * 64 + bit;
            // SAFETY: `b.tid` covers `b.n`.
            let tid = unsafe { *b.tid.add(r as usize) };
            rows.push((tid, r));
        }
    }
    if rows.is_empty() {
        return SiftStatus::Ok;
    }
    if rows.len() > 1 {
        rows.sort_unstable_by_key(|&(tid, _)| tid);
    }
    for (tid, row) in rows {
        if let Err(st) = check_interrupts(err) {
            return st;
        }
        if check_pulled && u.pulled <= u.seen {
            break;
        }
        if allow_tests && u.ntests > 0 {
            crate::try_status!(unsafe { emit_test_heap_row_inner(u, tid, row, err) });
        } else {
            crate::try_status!(unsafe { emit_heap_row_inner(u, cols, tid, row, err) });
        }
        if !check_pulled && !u.stream_rejected.is_null() && unsafe { *u.stream_rejected } {
            return SiftStatus::Ok;
        }
    }
    SiftStatus::Ok
}

/// # Safety
/// `u`, `b`, and `err` must be valid.
pub(crate) unsafe fn unnest_batch_inner(
    u: &mut CUnRun,
    b: &CSiftF2ExtBatch,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let n = b.n;
    let words = (n as usize).div_ceil(64);
    // SAFETY: `u.stats` is valid.
    unsafe { (*u.stats).batches += 1 };
    if !u.rows.is_null() {
        // SAFETY: POD zero init.
        let mut tv: CSiftVec = unsafe { core::mem::zeroed() };
        tv.data = b.tid.cast_mut().cast();
        tv.len = n;
        tv.all_valid = true;
        tv.dense = true;
        tv.r#type = SVEC_I64;
        u.tidv = tv;
    }
    if u.row_slot >= 0 {
        // SAFETY: direct Rust `sift_agg_pipe_semi_reset`.
        unsafe { sift_agg_pipe_semi_reset(u.pipe) };
    }
    u.bs.mask.fill(0);
    // SAFETY: `b.live` has `words` entries.
    unsafe { ptr::copy_nonoverlapping(b.live, u.bs.mask.as_mut_ptr(), words) };
    if (n & 63) != 0 {
        u.bs.mask[words - 1] &= (1u64 << (n & 63)) - 1;
    }
    // SAFETY: direct Rust coverage mask check.
    if !unsafe {
        sift_f2_unnest_apply_two_cov_mask(
            (u as *mut CUnRun).cast(),
            (b as *const CSiftF2ExtBatch).cast(),
            words as i32,
        )
    } {
        return SiftStatus::Ok;
    }
    if u.scope_col >= 0 {
        let mut any = false;
        crate::try_status!(unsafe { scope_filter(u, b, &mut any, err) });
        if !any {
            return SiftStatus::Ok;
        }
    }
    if u.pre_vet.npred > 0 && !unsafe { restrict_pre_vet(u, b) } {
        return SiftStatus::Ok;
    }
    if !u.where_flags && u.has_where {
        unsafe { restrict_where(u, b) };
    }
    let mut star_keep = false;
    crate::try_status!(unsafe { star_filter(u, b, &mut star_keep, err) });
    if !star_keep {
        return SiftStatus::Ok;
    }
    if !u.where_flags {
        let mut v_act = 0u16;
        crate::try_status!(unsafe { vet_rows(u, b, &mut v_act, err) });
        if v_act == 0 {
            return SiftStatus::Ok;
        }
    }

    if u.ntests > 0 {
        for i in 0..(u.ncols as usize) {
            // SAFETY: `i < u.ncols`.
            let c = unsafe { *u.cols.add(i) };
            if c.mask > 0 {
                unsafe { presence_column(u, i, b) };
            } else if !c.member
                && !c.month
                && !(c.json && c.read && (c.jint || c.cls != UN_CLS_I64))
            {
                // SAFETY: `b.col[i]` and `u.fv[i]` are valid.
                unsafe { *u.fv.add(i) = *b.col.add(i) };
            } else {
                // SAFETY: zero `u.fv[i]`.
                unsafe { *u.fv.add(i) = core::mem::zeroed() };
            }
        }
        crate::try_status!(unsafe { decide_tests(u, b, err) });
    }
    if u.where_flags {
        if u.has_where {
            unsafe { restrict_where(u, b) };
        }
        let mut v_act = 0u16;
        crate::try_status!(unsafe { vet_rows(u, b, &mut v_act, err) });
        if v_act == 0 {
            return SiftStatus::Ok;
        }
    }
    // SAFETY: resets per-batch context.
    unsafe { MemoryContextReset(u.bcx) };
    u.raised.fill(0);
    u.doc_cache = ptr::null_mut();
    u.doc_cache_n = 0;
    u.doc_cache_cap = 0;
    u.doc_cache_has_tid = false;
    for i in 0..(u.ncols as usize) {
        // SAFETY: `b.col[i]` and `u.cols[i]` are valid.
        unsafe { *u.fv.add(i) = *b.col.add(i) };
        let c = unsafe { *u.cols.add(i) };
        if c.mask > 0 {
            unsafe { presence_column(u, i, b) };
        } else if c.member {
            let bs_copy = u.bs;
            crate::try_status!(unsafe { member_column(u, i, b, &bs_copy, err) });
        } else if c.json && c.read {
            let bs_copy = u.bs;
            crate::try_status!(unsafe { json_column(u, i, b, &bs_copy, err) });
        }
        if c.month {
            let mut mv: CSiftVec = unsafe { core::mem::zeroed() };
            // SAFETY: computes month column under `SIFT_HOST_TRY`.
            crate::try_status!(unsafe {
                u_pg_un_month_col(
                    &mut u.em,
                    i as c_int,
                    b.col.add(i),
                    n,
                    u.bs.mask.as_ptr(),
                    u.bcx,
                    &mut mv,
                    err,
                )
            });
            unsafe { *u.fv.add(i) = mv };
        }
    }
    // SAFETY: `b.elem` has stream 0.
    let es0 = unsafe { &*b.elem.cast::<CSiftF2ElemStream>() };
    for w in 0..words {
        // SAFETY: `es0.poison` covers `words`.
        u.heap[w] = unsafe { *es0.poison.add(w) } | u.raised[w];
    }
    if !u.bq.is_null() {
        let mut q_act = 0u16;
        crate::try_status!(unsafe { restrict_quals(u, b, &mut q_act, err) });
        if q_act == 0 {
            return SiftStatus::Ok;
        }
    }
    if u.ntests > 0 && !unsafe { drop_failed(u, c_int::from(n)) } {
        return SiftStatus::Ok;
    }
    // SAFETY: `u.stats` is valid.
    unsafe { (*u.stats).rows += u64::from(u.bs.n_active) };
    crate::try_status!(unsafe { star_parent_left(u, b, err) });
    // SAFETY: POD zero init.
    let mut ev: [CSiftVec; UN_XELEM_COLS] = unsafe { core::mem::zeroed() };
    crate::try_status!(unsafe { elem_vecs(u, 0, es0, &mut ev, err) });
    crate::try_status!(unsafe { dict_begin_batch(u, b, &mut ev, err) });

    let mut fallback = [0u64; VEC_WORDS];
    // SAFETY: `u.x` is valid.
    let row_tests = unsafe { (*u.x).row_tests };
    if row_tests {
        let mut m = 0u32;
        for w in 0..words {
            fallback[w] = u.bs.mask[w] & !u.held[w];
            let mut bits = u.bs.mask[w] & u.held[w];
            while bits != 0 {
                let bit = bits.trailing_zeros();
                bits &= bits - 1;
                // SAFETY: `u.pidx` and `u.eidx` hold `VEC_LEN` entries.
                unsafe {
                    *u.pidx.add(m as usize) = (w as u32) * 64 + bit;
                    *u.eidx.add(m as usize) = UN_GATHER_NONE;
                }
                m += 1;
                if m == UN_BATCH_LIMIT {
                    crate::try_status!(unsafe { emit_pairs_inner(u, u.fv, ptr::null(), m, err) });
                    m = 0;
                }
            }
        }
        if m > 0 {
            crate::try_status!(unsafe { emit_pairs_inner(u, u.fv, ptr::null(), m, err) });
        }
    } else {
        let mut keep: *const u64 = ptr::null();
        if !u.eev.is_null() {
            crate::try_status!(unsafe { dict_elem_keep(u, b, &ev, &mut keep, err) });
            if keep.is_null() {
                let mut amask = [0u64; VEC_WORDS];
                for w in 0..words {
                    amask[w] = u.bs.mask[w] & !u.heap[w];
                }
                let np = es0.layout.n_parents as usize;
                // SAFETY: `es0.layout.offsets` has `np + 1` entries.
                let offs = unsafe { slice::from_raw_parts(es0.layout.offsets, np + 1) };
                let dv = if es0.doc_valid.is_null() {
                    None
                } else {
                    Some(unsafe { slice::from_raw_parts(es0.doc_valid, np.div_ceil(64)) })
                };
                let kw = (es0.n_elems as usize).div_ceil(64) + 1;
                let wkeep = match unsafe { pg_alloc_slice::<u64>(u.bcx, kw, true, err) } {
                    Ok(p) => p,
                    Err(st) => return st,
                };
                if let Some((lo, hi)) = active_elem_span(np, offs, &amask, dv) {
                    let mut ev_eval = ev;
                    for c in 0..(u.nel.max(0) as usize) {
                        if ev_eval[c].r#type == SVEC_DICT32 {
                            crate::try_status!(unsafe {
                                unnest_materialize_dict_inner(
                                    u,
                                    0,
                                    c as c_int,
                                    es0,
                                    lo,
                                    hi,
                                    &mut ev_eval[c],
                                    err,
                                )
                            });
                        }
                    }
                    // SAFETY: `u.x` is valid.
                    let un_in = CSiftUnnestIn {
                        lay: &es0.layout,
                        parent_mask: u.bs.mask.as_ptr(),
                        elem_mask: ptr::null(),
                        poison: u.heap.as_ptr(),
                        doc_valid: es0.doc_valid,
                        left: unsafe { (*u.x).elem.left },
                    };
                    crate::try_status!(unsafe {
                        u_pg_elem_eval(u.eev, ev_eval.as_ptr(), lo, hi, &un_in, wkeep.cast(), err)
                    });
                }
                keep = wkeep.cast();
            }
        }
        // SAFETY: `u.x` is valid.
        let un_in = CSiftUnnestIn {
            lay: &es0.layout,
            parent_mask: u.bs.mask.as_ptr(),
            elem_mask: keep,
            poison: u.heap.as_ptr(),
            doc_valid: es0.doc_valid,
            left: unsafe { (*u.x).elem.left },
        };
        crate::try_status!(unsafe {
            expand_unnest_loop(
                u,
                &un_in,
                u.fv,
                ev.as_ptr(),
                fallback.as_mut_ptr(),
                true,
                err,
            )
        });
        if !u.stream_rejected.is_null() && unsafe { *u.stream_rejected } {
            return SiftStatus::Ok;
        }
    }
    u.parent_match_mask = 0;
    let mut hm = [0u64; VEC_WORDS];
    for w in 0..words {
        hm[w] = fallback[w] & u.bs.mask[w];
    }
    crate::try_status!(unsafe { fold_heap_fallback(u, b, u.fv, &hm, words, false, true, err) });
    if u.stream_rejected.is_null() || !unsafe { *u.stream_rejected } {
        crate::try_status!(unsafe { heap_flush_inner(u, u.fv, err) });
    }
    SiftStatus::Ok
}

/* ---- Parallel callbacks called directly from `unnest_par.rs` (zero C bounce!) ---- */

/// # Safety
/// `u`, `snap`, and `err` must be valid (`map` may be null).
pub(crate) unsafe fn unnest_pull_begin_inner(
    u: &mut CUnRun,
    map: *mut c_void,
    snap: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if !map.is_null() {
        let mut plan: *const c_void = ptr::null();
        // SAFETY: direct Rust `sift_rs_mc_cover`.
        crate::try_status!(unsafe {
            sift_rs_mc_cover(
                map.cast(),
                snap,
                &mut u.ps.skip_gens,
                &mut u.ps.nskip_gens,
                &mut plan,
                err,
            )
        });
        u.ps.plan = plan;
    }
    u.ps.gran_sink = if !map.is_null() {
        Some(sift_agg_map_preagg_try_granule)
    } else {
        None
    };
    u.ps.gran_arg = map;
    // SAFETY: direct Rust `sift_r3_rs_pull_begin`.
    unsafe { sift_r3_rs_pull_begin(u.host, snap, &u.ps, &mut u.pull, err) }
}

/// # Safety
/// `u` and `err` must be valid.
pub(crate) unsafe fn unnest_pull_end_inner(u: &mut CUnRun, err: *mut SiftErrBuf) -> SiftStatus {
    // SAFETY: POD zero init.
    let zero: CUnPullStats = unsafe { core::mem::zeroed() };
    unsafe { count_grans(u, &zero) };
    // SAFETY: direct Rust `sift_r3_rs_pull_end`.
    unsafe { sift_r3_rs_pull_end(u.pull, err) }
}

/* ---- Public `#[unsafe(no_mangle)]` entrypoints ---- */

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_unnest_batch(
    u: *mut c_void,
    b: *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { unnest_batch_inner(&mut *u.cast::<CUnRun>(), &*b.cast::<CSiftF2ExtBatch>(), err) }
}

#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_unnest_open_run(
    u: *mut c_void,
    spec: *const c_void,
    g: *mut c_void,
    rows: *mut c_void,
    heap: *mut c_void,
    index: *mut c_void,
    keys: *mut c_void,
    nkeys: i32,
    snap: *mut c_void,
    stats: *mut c_void,
    star: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        unnest_open_run_inner(
            &mut *u.cast::<CUnRun>(),
            spec.cast(),
            g,
            rows,
            heap,
            index,
            keys,
            nkeys,
            snap,
            stats.cast(),
            star,
            err,
        )
    }
}

pub(crate) unsafe fn sift_rs_unnest_pull_end(u: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe { unnest_pull_end_inner(&mut *u.cast::<CUnRun>(), err) }
}

#[allow(clippy::too_many_arguments)]
unsafe fn open_run_with_router(
    u: &mut CUnRun,
    spec: *const c_void,
    g: *mut c_void,
    rows: *mut c_void,
    heap: *mut c_void,
    index: *mut c_void,
    keys: *mut c_void,
    nkeys: i32,
    snap: *mut c_void,
    router: *const c_void,
    stats: *mut c_void,
    star: *mut c_void,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    let st = unsafe {
        unnest_open_run_inner(
            u,
            spec.cast(),
            g,
            rows,
            heap,
            index,
            keys,
            nkeys,
            snap,
            stats.cast(),
            star,
            err,
        )
    };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    if u.where_empty || (!star.is_null() && unsafe { sift_agg_star_joins_none(star) }) {
        return Ok(false);
    }
    u.ps.router = router;
    unsafe { xtest_open_inner(u) };
    Ok(true)
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_agg_unnest_scan_rows(
    u_ptr: *mut c_void,
    spec: *const c_void,
    rows: *mut c_void,
    totals: *mut c_void,
    star: *mut c_void,
    heap: *mut c_void,
    index: *mut c_void,
    keys: *mut c_void,
    nkeys: i32,
    snap: *mut c_void,
    router: *const c_void,
    stats: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let u = unsafe { &mut *u_ptr.cast::<CUnRun>() };
    let active = match unsafe {
        open_run_with_router(
            u, spec, totals, rows, heap, index, keys, nkeys, snap, router, stats, star, err,
        )
    } {
        Ok(a) => a,
        Err(st) => return st,
    };
    let mut st = SiftStatus::Ok;
    if active {
        st = unsafe { sift_r3_rs_pull_begin(u.host, snap, &u.ps, &mut u.pull, err) };
        while st == SiftStatus::Ok {
            let mut b: *const CSiftF2ExtBatch = ptr::null();
            st = unsafe { sift_r3_rs_pull_next(u.pull, &mut b, err) };
            if st != SiftStatus::Ok || b.is_null() {
                break;
            }
            if let Err(ist) = check_interrupts(err) {
                st = ist;
                break;
            }
            st = unsafe { unnest_batch_inner(u, &*b, err) };
        }
        if st == SiftStatus::Ok {
            st = unsafe { unnest_pull_end_inner(u, err) };
        }
    }
    unsafe { sift_f2_unnest_close(u_ptr) };
    st
}

#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_agg_unnest_run(
    u_ptr: *mut c_void,
    spec_p: *const c_void,
    g: *mut c_void,
    heap: *mut c_void,
    index: *mut c_void,
    keys: *mut c_void,
    nkeys: i32,
    snap: *mut c_void,
    router: *const c_void,
    stats: *mut c_void,
    star: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let u = unsafe { &mut *u_ptr.cast::<CUnRun>() };
    let active = match unsafe {
        open_run_with_router(
            u,
            spec_p,
            g,
            ptr::null_mut(),
            heap,
            index,
            keys,
            nkeys,
            snap,
            router,
            stats,
            star,
            err,
        )
    } {
        Ok(a) => a,
        Err(st) => return st,
    };
    let mut st = SiftStatus::Ok;
    if active {
        let mut map: *mut c_void = ptr::null_mut();
        st = unsafe { u_pg_map_begin(u, &mut map, err) };
        if st == SiftStatus::Ok {
            st = unsafe { unnest_pull_begin_inner(u, map, snap, err) };
        }
        if st == SiftStatus::Ok && map.is_null() && !star.is_null() {
            st = unsafe { u_pg_star_attach(star, u.pipe, true, err) };
        }
        if st == SiftStatus::Ok {
            let x = unsafe { &*u.x };
            let spec = unsafe { &*u.spec };
            let fn_id = x.elem.r#fn;
            let mut pp = !((fn_id != UN_E_UNNEST
                && fn_id != UN_E_RECORDSET
                && fn_id != UN_E_EACH
                && fn_id != UN_E_EACH_TEXT
                && fn_id != UN_E_OBJECT_KEYS
                && fn_id != UN_E_MEMBERS)
                || (fn_id == UN_E_MEMBERS && x.elem.group_leaf < 0)
                || elem_ord_slot(&x.elem) >= 0
                || u.ntests > 0
                || !u.bq.is_null()
                || u.row_slot >= 0
                || !spec.scope_weights.is_null()
                || (!u.eev.is_null() && unsafe { sift_agg_elem_eval_pg(u.eev) }));
            for i in 0..(u.ncols as usize) {
                if !pp {
                    break;
                }
                let c = unsafe { &*u.cols.add(i) };
                if c.json || c.jtype || nan_col(c) {
                    pp = false;
                }
            }
            let mut ran_par = false;
            if map.is_null() && pp && unsafe { sift_f2_unnest_par_ok(u_ptr) } {
                let mut eused = 0u32;
                for c in 0..(u.nel as usize) {
                    eused |= u32::from(u.eused[c]) << c;
                }
                st = unsafe { u_pg_un_pairs_new(u.pipe, u.ncols, u.nel, eused, &mut u.pairs, err) };
                if st == SiftStatus::Ok {
                    st = unsafe {
                        agg_unnest_par_inner(u, spec_p.cast(), g, eused, &mut ran_par, err)
                    };
                }
            }
            if st == SiftStatus::Ok && !ran_par {
                loop {
                    let mut b: *const CSiftF2ExtBatch = ptr::null();
                    st = unsafe { sift_r3_rs_pull_next(u.pull, &mut b, err) };
                    if st != SiftStatus::Ok || b.is_null() {
                        break;
                    }
                    if !star.is_null() {
                        st = unsafe { u_pg_star_attach(star, u.pipe, true, err) };
                        if st != SiftStatus::Ok {
                            break;
                        }
                    }
                    if let Err(ist) = check_interrupts(err) {
                        st = ist;
                        break;
                    }
                    st = unsafe { unnest_batch_inner(u, &*b, err) };
                    if st != SiftStatus::Ok {
                        break;
                    }
                }
            }
        }
        if st == SiftStatus::Ok {
            st = unsafe { unnest_pull_end_inner(u, err) };
        }
        if st == SiftStatus::Ok && !map.is_null() {
            st = unsafe { u_pg_map_end(map, err) };
        }
    }
    unsafe { sift_f2_unnest_close(u_ptr) };
    st
}
