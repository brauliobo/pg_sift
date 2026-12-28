pub mod abi;
pub mod cols;
pub mod host;
pub mod member;
pub mod morsel;
pub mod open;
pub mod par_cb;
pub mod rows;
pub mod xtest;
use crate::f2::scope::common::check_interrupts;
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
use crate::f2::scope::unnest::two::outer::sift_f2_unnest_apply_two_cov_mask;
use crate::host::sift_rs_map_preagg_cover as sift_rs_mc_cover;
use crate::host::{
    sift_agg_pipe_semi_reset, sift_granule_dict_materialize_range, sift_r3_granule_dict_views,
    sift_r3_rs_pull_begin, sift_r3_rs_pull_end, sift_r3_rs_pull_next, sift_unnest_done,
    sift_unnest_expand,
};
use crate::shared::{CSiftAggSpec, CSiftF2ElemStream, CSiftF2ExtBatch, CSiftUnnestIn, CSiftVec};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::{ptr, slice};
pub(crate) use open::{UnnestOpenRunInnerArgs, unnest_open_run_inner};
pub(crate) use par_cb::{par_elem_keep, par_fold_slot, par_next_batch, par_redo};
use sift_abi::agg::{SVEC_DICT32, SVEC_I64, SVEC_STRVIEW};
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f2_agg::unnest::parallel_streams::active_elem_span;
use sift_vec::VEC_WORDS;
unsafe extern "C" {
    fn sift_agg_map_preagg_try_granule(
        arg: *mut c_void,
        o: *const sift_abi::handles::SiftF2GranOffer,
    ) -> bool;
    pub(super) fn sift_f2_unnest_scope_sink(
        arg: *mut c_void,
        bs: *const crate::shared::CSiftBatchSel,
        keys: *const *mut CSiftVec,
        args: *const *mut CSiftVec,
    );
}
pub(super) fn elem_col_in_distinct(spec: &CSiftAggSpec, c: c_int) -> bool {
    for a in unsafe { sift_pg_base::guard::opt_slice(spec.agg, spec.naggs.max(0) as usize) } {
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
pub(crate) unsafe fn elem_vecs(
    u: &mut CUnRun,
    s: usize,
    es: &CSiftF2ElemStream,
    ev: &mut [CSiftVec; UN_XELEM_COLS],
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let st = &u.st[s];
        let ord_slot = elem_ord_slot(&*st.el);
        let nchild = st.nchild.max(0) as usize;
        for pc in 0..nchild {
            let c = st.child_slot[pc] as usize;
            if es.child_type[pc] == SVEC_DICT32 && !es.child_dict[pc].is_null() {
                {
                    u.elem_kdict[s][c].d = *es.child_dict[pc];
                    u.elem_kdict[s][c].gen_id = 0;
                    let mut v = CSiftVec::default();
                    v.r#type = SVEC_DICT32;
                    v.data = es.child_data[pc].cast_mut().cast();
                    v.valid = es.child_valid[pc].cast_mut();
                    v.len = es.n_elems.min(u32::from(u16::MAX)) as u16;
                    v.dict = (&raw const u.elem_kdict[s][c].d).cast();
                    ev[c] = v;
                }
            } else {
                crate::try_status!(u_pg_elem_col_vec(UPgElemColVecArgs {
                    el: st.el,
                    c: c as c_int,
                    et: st.etype[c],
                    data: es.child_data[pc].cast(),
                    valid: es.child_valid[pc],
                    n: es.n_elems,
                    cx: u.bcx,
                    out: &mut ev[c],
                    err
                }));
            }
        }
        if ord_slot >= 0 {
            let ne = (es.n_elems as usize).max(1);
            let ord_p = u_pg_alloc(
                u.bcx,
                ptr::null_mut(),
                0,
                ne * size_of::<i64>() + UN_VEC_PAD,
                UN_VEC_ALIGN,
                true,
                err,
            );
            if ord_p.is_null() {
                return status_from_err(err);
            }
            let vw = (es.n_elems as usize).div_ceil(64) + 1;
            let valid = match pg_alloc_slice::<u64>(u.bcx, vw, true, err) {
                Ok(p) => p,
                Err(st) => return st,
            };
            let ord = ord_p.cast::<i64>();
            let lay = &es.layout;
            for p in 0..(lay.n_parents as usize) {
                let (lo, hi) = (*lay.offsets.add(p), *lay.offsets.add(p + 1));
                for e in lo..hi {
                    *ord.add(e as usize) = i64::from(e - lo + 1);
                    *valid.add((e >> 6) as usize) |= 1u64 << (e & 63);
                }
            }
            let mut v = CSiftVec::default();
            v.r#type = SVEC_I64;
            v.data = ord.cast();
            v.valid = valid;
            v.len = es.n_elems.min(u32::from(u16::MAX)) as u16;
            v.dense = true;
            ev[ord_slot as usize] = v;
        }
        SiftStatus::Ok
    }
}
pub(crate) struct UnnestMaterializeDictInnerArgs<'a0, 'a1, 'a2> {
    pub(crate) u: &'a0 mut CUnRun,
    pub(crate) s: c_int,
    pub(crate) c: c_int,
    pub(crate) es: &'a1 CSiftF2ElemStream,
    pub(crate) lo: u32,
    pub(crate) hi: u32,
    pub(crate) v: &'a2 mut CSiftVec,
    pub(crate) err: *mut SiftErrBuf,
}
pub(crate) unsafe fn unnest_materialize_dict_inner(
    UnnestMaterializeDictInnerArgs {
        u,
        s,
        c,
        es,
        mut lo,
        mut hi,
        v,
        err,
    }: UnnestMaterializeDictInnerArgs<'_, '_, '_>,
) -> SiftStatus {
    unsafe {
        if v.r#type != SVEC_DICT32 || v.dict.is_null() {
            return SiftStatus::Ok;
        }
        if u.mat_cx.is_null() {
            let parent = u_pg_mcxt_ctx(u.bcx, 0);
            u.mat_cx = sift_f2agg_mcxt_create(parent, c"sift f2 unnest dict mat".as_ptr(), err);
            if u.mat_cx.is_null() {
                return status_from_err(err);
            }
        }
        if u.mat_gen != es.gcx_gen {
            MemoryContextReset(u.mat_cx);
            sift_agg_budget_release(u.budget, UN_AMEM_DECODE, u.mat_reserved);
            u.mat_reserved = 0;
            ptr::write_bytes(u.mat.as_mut_ptr(), 0, UN_XSTREAMS);
            u.mat_gen = es.gcx_gen;
        }
        let (su, cu) = (s as usize, c as usize);
        if u.mat[su][cu].dict_sv.is_null() || u.mat[su][cu].out.is_null() {
            let dn = (*v
                .dict
                .cast::<sift_pg_base::abi::sift_types::SiftGranuleDict>())
            .n;
            let need_sv = if u.mat[su][cu].dict_sv.is_null() {
                u64::from(dn.max(1)) * (size_of::<crate::shared::CSiftStrView>() as u64)
            } else {
                0
            };
            let need_out = if u.mat[su][cu].out.is_null() {
                ((es.n_elems as usize) * size_of::<crate::shared::CSiftStrView>()).max(1) as u64
                    + UN_VEC_PAD as u64
            } else {
                0
            };
            let need = need_sv + need_out;
            if !sift_agg_budget_try_reserve(u.budget, UN_AMEM_DECODE, need) {
                if u.mat_reserved > 0 {
                    MemoryContextReset(u.mat_cx);
                    sift_agg_budget_release(u.budget, UN_AMEM_DECODE, u.mat_reserved);
                    u.mat_reserved = 0;
                    ptr::write_bytes(u.mat.as_mut_ptr(), 0, UN_XSTREAMS);
                }
                sift_agg_budget_reserve_force(u.budget, UN_AMEM_DECODE, need);
            }
            u.mat_reserved += need;
        }
        if u.mat[su][cu].dict_sv.is_null() {
            let mut dsv: *mut crate::shared::CSiftStrView = ptr::null_mut();
            crate::try_status!(sift_r3_granule_dict_views(
                v.dict.cast(),
                u.mat_cx.cast(),
                (&raw mut dsv).cast(),
                err
            ));
            u.mat[su][cu].dict_sv = dsv;
        }
        if u.mat[su][cu].out.is_null() {
            let sz = ((es.n_elems as usize) * size_of::<crate::shared::CSiftStrView>()).max(1)
                + UN_VEC_PAD;
            let op = u_pg_alloc(u.mat_cx, ptr::null_mut(), 0, sz, UN_VEC_ALIGN, false, err);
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
        let stats = &mut *u.stats;
        if !m.has_range || lo >= m.hi {
            stats.dict_mat_elems += u64::from(sift_granule_dict_materialize_range(
                core::ptr::from_mut(v).cast(),
                lo,
                hi,
                es.n_elems,
                m.dict_sv.cast(),
                m.out.cast(),
            ));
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
            stats.dict_mat_elems += u64::from(sift_granule_dict_materialize_range(
                (&raw mut tmp).cast(),
                a,
                b_end,
                es.n_elems,
                m.dict_sv.cast(),
                m.out.cast(),
            ));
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
    unsafe {
        let mut cur = sift_planner::unnest_exec::CSiftUnnestCursor::default();
        while !(sift_unnest_done(un_in, &cur)) {
            let m = sift_unnest_expand(un_in, &mut cur, u.pidx, u.eidx, UN_BATCH_LIMIT, fallback);
            if let Err(st) = check_interrupts(err) {
                return st;
            }
            if m > 0 {
                crate::try_status!(emit_pairs_inner(u, fact, elems, m, err));
            }
            if check_reject && !u.stream_rejected.is_null() && *u.stream_rejected {
                return SiftStatus::Ok;
            }
        }
        SiftStatus::Ok
    }
}
pub(super) struct FoldHeapFallbackArgs<'a0, 'a1, 'a2> {
    pub(super) u: &'a0 mut CUnRun,
    pub(super) b: &'a1 CSiftF2ExtBatch,
    pub(super) cols: *const CSiftVec,
    pub(super) heap_mask: &'a2 [u64; VEC_WORDS],
    pub(super) words: usize,
    pub(super) check_pulled: bool,
    pub(super) allow_tests: bool,
    pub(super) err: *mut SiftErrBuf,
}
pub(super) unsafe fn fold_heap_fallback(
    FoldHeapFallbackArgs {
        u,
        b,
        cols,
        heap_mask,
        words,
        check_pulled,
        allow_tests,
        err,
    }: FoldHeapFallbackArgs<'_, '_, '_>,
) -> SiftStatus {
    unsafe {
        let mut rows: Vec<(u64, u32)> = Vec::new();
        for (w, &mw) in heap_mask.iter().enumerate().take(words) {
            let mut bits = mw;
            while bits != 0 {
                let bit = bits.trailing_zeros();
                bits &= bits - 1;
                let r = (w as u32) * 64 + bit;
                let tid = *b.tid.add(r as usize);
                rows.push((tid, r));
            }
        }
        if rows.is_empty() {
            return SiftStatus::Ok;
        }
        if rows.len() > 1 {
            sift_host::sort::sort_unstable_by_key(&mut rows[..], |&(tid, _)| tid);
        }
        for (tid, row) in rows {
            if let Err(st) = check_interrupts(err) {
                return st;
            }
            if check_pulled && u.pulled <= u.seen {
                break;
            }
            if allow_tests && u.ntests > 0 {
                crate::try_status!(emit_test_heap_row_inner(u, tid, row, err));
            } else {
                crate::try_status!(emit_heap_row_inner(u, cols, tid, row, err));
            }
            if !check_pulled && !u.stream_rejected.is_null() && *u.stream_rejected {
                return SiftStatus::Ok;
            }
        }
        SiftStatus::Ok
    }
}
pub(crate) unsafe fn unnest_batch_inner(
    u: &mut CUnRun,
    b: &CSiftF2ExtBatch,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let n = b.n;
        let words = (n as usize).div_ceil(64);
        (*u.stats).batches += 1;
        if !u.rows.is_null() {
            let mut tv = CSiftVec::default();
            tv.data = b.tid.cast_mut().cast();
            tv.len = n;
            tv.all_valid = true;
            tv.dense = true;
            tv.r#type = SVEC_I64;
            u.tidv = tv;
        }
        if u.row_slot >= 0 {
            sift_agg_pipe_semi_reset(u.pipe);
        }
        u.bs.mask.fill(0);
        ptr::copy_nonoverlapping(b.live, u.bs.mask.as_mut_ptr(), words);
        if (n & 63) != 0 {
            u.bs.mask[words - 1] &= (1u64 << (n & 63)) - 1;
        }
        if !sift_f2_unnest_apply_two_cov_mask(
            core::ptr::from_mut(u).cast(),
            core::ptr::from_ref(b).cast(),
            words as i32,
        ) {
            return SiftStatus::Ok;
        }
        if u.scope_col >= 0 {
            let mut any = false;
            crate::try_status!(scope_filter(u, b, &mut any, err));
            if !any {
                return SiftStatus::Ok;
            }
        }
        if u.pre_vet.npred > 0 && !restrict_pre_vet(u, b) {
            return SiftStatus::Ok;
        }
        if !u.where_flags && u.has_where {
            restrict_where(u, b);
        }
        let mut star_keep = false;
        crate::try_status!(star_filter(u, b, &mut star_keep, err));
        if !star_keep {
            return SiftStatus::Ok;
        }
        if !u.where_flags {
            let mut v_act = 0u16;
            crate::try_status!(vet_rows(u, b, &mut v_act, err));
            if v_act == 0 {
                return SiftStatus::Ok;
            }
        }
        if u.ntests > 0 {
            for (i, &c) in sift_pg_base::guard::opt_slice(u.cols, u.ncols as usize)
                .iter()
                .enumerate()
            {
                if c.mask > 0 {
                    presence_column(u, i, b);
                } else if !c.member
                    && !c.month
                    && !(c.json && c.read && (c.jint || c.cls != UN_CLS_I64))
                {
                    *u.fv.add(i) = *b.col.add(i);
                } else {
                    *u.fv.add(i) = core::mem::zeroed();
                }
            }
            crate::try_status!(decide_tests(u, b, err));
        }
        if u.where_flags {
            if u.has_where {
                restrict_where(u, b);
            }
            let mut v_act = 0u16;
            crate::try_status!(vet_rows(u, b, &mut v_act, err));
            if v_act == 0 {
                return SiftStatus::Ok;
            }
        }
        MemoryContextReset(u.bcx);
        u.raised.fill(0);
        u.doc_cache = ptr::null_mut();
        u.doc_cache_n = 0;
        u.doc_cache_cap = 0;
        u.doc_cache_has_tid = false;
        for i in 0..(u.ncols as usize) {
            *u.fv.add(i) = *b.col.add(i);
            let c = *u.cols.add(i);
            if c.mask > 0 {
                presence_column(u, i, b);
            } else if c.member {
                let bs_copy = u.bs;
                crate::try_status!(member_column(u, i, b, &bs_copy, err));
            } else if c.json && c.read {
                let bs_copy = u.bs;
                crate::try_status!(json_column(u, i, b, &bs_copy, err));
            }
            if c.month {
                let mut mv = CSiftVec::default();
                crate::try_status!(u_pg_un_month_col(UPgUnMonthColArgs {
                    em: &mut u.em,
                    i: i as c_int,
                    src: b.col.add(i),
                    n,
                    mask: u.bs.mask.as_ptr(),
                    cx: u.bcx,
                    out: &mut mv,
                    err
                }));
                *u.fv.add(i) = mv;
            }
        }
        let es0 = &*b.elem.cast::<CSiftF2ElemStream>();
        for w in 0..words {
            u.heap[w] = (*es0.poison.add(w)) | u.raised[w];
        }
        if !u.bq.is_null() {
            let mut q_act = 0u16;
            crate::try_status!(restrict_quals(u, b, &mut q_act, err));
            if q_act == 0 {
                return SiftStatus::Ok;
            }
        }
        if u.ntests > 0 && !drop_failed(u, usize::from(n)) {
            return SiftStatus::Ok;
        }
        (*u.stats).rows += u64::from(u.bs.n_active);
        crate::try_status!(star_parent_left(u, b, err));
        let mut ev: [CSiftVec; UN_XELEM_COLS] = core::mem::zeroed();
        crate::try_status!(elem_vecs(u, 0, es0, &mut ev, err));
        crate::try_status!(dict_begin_batch(u, b, &mut ev, err));
        let mut fallback = [0u64; VEC_WORDS];
        let row_tests = (*u.x).row_tests;
        if row_tests {
            let mut m = 0u32;
            for w in 0..words {
                fallback[w] = u.bs.mask[w] & !u.held[w];
                let mut bits = u.bs.mask[w] & u.held[w];
                while bits != 0 {
                    let bit = bits.trailing_zeros();
                    bits &= bits - 1;
                    *u.pidx.add(m as usize) = (w as u32) * 64 + bit;
                    *u.eidx.add(m as usize) = UN_GATHER_NONE;
                    m += 1;
                    if m == UN_BATCH_LIMIT {
                        crate::try_status!(emit_pairs_inner(u, u.fv, ptr::null(), m, err));
                        m = 0;
                    }
                }
            }
            if m > 0 {
                crate::try_status!(emit_pairs_inner(u, u.fv, ptr::null(), m, err));
            }
        } else {
            let mut keep = ptr::null();
            if !u.eev.is_null() {
                crate::try_status!(dict_elem_keep(u, b, &ev, &mut keep, err));
                if keep.is_null() {
                    let mut amask = [0u64; VEC_WORDS];
                    for w in 0..words {
                        amask[w] = u.bs.mask[w] & !u.heap[w];
                    }
                    let np = es0.layout.n_parents as usize;
                    let offs = slice::from_raw_parts(es0.layout.offsets, np + 1);
                    let dv = if es0.doc_valid.is_null() {
                        None
                    } else {
                        Some(slice::from_raw_parts(es0.doc_valid, np.div_ceil(64)))
                    };
                    let kw = (es0.n_elems as usize).div_ceil(64) + 1;
                    let wkeep = match pg_alloc_slice::<u64>(u.bcx, kw, true, err) {
                        Ok(p) => p,
                        Err(st) => return st,
                    };
                    if let Some((lo, hi)) = active_elem_span(np, offs, &amask, dv) {
                        let mut ev_eval = ev;
                        for c in 0..(u.nel.max(0) as usize) {
                            if ev_eval[c].r#type == SVEC_DICT32 {
                                crate::try_status!(unnest_materialize_dict_inner(
                                    UnnestMaterializeDictInnerArgs {
                                        u,
                                        s: 0,
                                        c: c as c_int,
                                        es: es0,
                                        lo,
                                        hi,
                                        v: &mut ev_eval[c],
                                        err
                                    }
                                ));
                            }
                        }
                        let un_in = CSiftUnnestIn {
                            lay: &es0.layout,
                            parent_mask: u.bs.mask.as_ptr(),
                            elem_mask: ptr::null(),
                            poison: u.heap.as_ptr(),
                            doc_valid: es0.doc_valid,
                            left: (*u.x).elem.left,
                        };
                        crate::try_status!(u_pg_elem_eval(
                            u.eev,
                            ev_eval.as_ptr(),
                            lo,
                            hi,
                            &un_in,
                            wkeep,
                            err
                        ));
                    }
                    keep = wkeep;
                }
            }
            let un_in = CSiftUnnestIn {
                lay: &es0.layout,
                parent_mask: u.bs.mask.as_ptr(),
                elem_mask: keep,
                poison: u.heap.as_ptr(),
                doc_valid: es0.doc_valid,
                left: (*u.x).elem.left,
            };
            crate::try_status!(expand_unnest_loop(
                u,
                &un_in,
                u.fv,
                ev.as_ptr(),
                fallback.as_mut_ptr(),
                true,
                err,
            ));
            if !u.stream_rejected.is_null() && *u.stream_rejected {
                return SiftStatus::Ok;
            }
        }
        u.parent_match_mask = 0;
        let mut hm = [0u64; VEC_WORDS];
        for w in 0..words {
            hm[w] = fallback[w] & u.bs.mask[w];
        }
        let cols = u.fv;
        crate::try_status!(fold_heap_fallback(FoldHeapFallbackArgs {
            u,
            b,
            cols,
            heap_mask: &hm,
            words,
            check_pulled: false,
            allow_tests: true,
            err
        }));
        if u.stream_rejected.is_null() || !*u.stream_rejected {
            crate::try_status!(heap_flush_inner(u, u.fv, err));
        }
        SiftStatus::Ok
    }
}
/* ---- Parallel callbacks called directly from `unnest_par.rs` (zero C bounce!) ---- */
pub(crate) unsafe fn unnest_pull_begin_inner(
    u: &mut CUnRun,
    map: *mut c_void,
    snap: *mut sift_abi::HostSnap,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        if !map.is_null() {
            let mut plan = ptr::null();
            crate::try_status!(sift_rs_mc_cover(
                map.cast(),
                snap,
                &mut u.ps.skip_gens,
                &mut u.ps.nskip_gens,
                &mut plan,
                err,
            ));
            u.ps.plan = plan;
        }
        u.ps.gran_sink = if !map.is_null() {
            Some(sift_agg_map_preagg_try_granule)
        } else {
            None
        };
        u.ps.gran_arg = map;
        sift_r3_rs_pull_begin(u.host.cast(), snap, &u.ps, &mut u.pull, err)
    }
}
pub(crate) unsafe fn unnest_pull_end_inner(u: &mut CUnRun, err: *mut SiftErrBuf) -> SiftStatus {
    let zero = CUnPullStats::default();
    count_grans(u, &zero);
    unsafe { sift_r3_rs_pull_end(u.pull, err) }
}
/* ---- Public `#[unsafe(no_mangle)]` entrypoints ---- */
pub unsafe extern "C" fn sift_rs_unnest_batch(
    u: *mut sift_abi::handles::UnRun,
    b: *const sift_abi::handles::SiftF2ExtBatch,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { unnest_batch_inner(&mut *u.cast::<CUnRun>(), &*b.cast::<CSiftF2ExtBatch>(), err) }
}
pub unsafe extern "C" fn sift_rs_unnest_open_run(
    u: *mut sift_abi::handles::UnRun,
    spec: *const sift_abi::handles::SiftAggSpec,
    g: *mut sift_abi::handles::SiftAggGroup,
    rows: *mut sift_abi::handles::SiftAggRows,
    heap: *mut HostRel,
    index: *mut HostRel,
    keys: *mut sift_abi::handles::ScanKeyData,
    nkeys: i32,
    snap: *mut sift_abi::HostSnap,
    stats: *mut sift_abi::handles::SiftAggScanStats,
    star: *mut sift_abi::handles::SiftAggStarRun,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        unnest_open_run_inner(UnnestOpenRunInnerArgs {
            u: &mut *u.cast::<CUnRun>(),
            spec_p: spec.cast(),
            g: g.cast(),
            rows: rows.cast(),
            heap,
            index,
            keys,
            nkeys,
            snap,
            stats: stats.cast(),
            star: star.cast(),
            err,
        })
    }
}
pub unsafe fn sift_rs_unnest_pull_end(u: *mut CUnRun, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe { unnest_pull_end_inner(&mut *u.cast::<CUnRun>(), err) }
}
struct OpenRunWithRouterArgs<'a0, 'a1> {
    u: &'a0 mut CUnRun,
    spec: *const sift_abi::handles::SiftAggSpec,
    g: *mut c_void,
    rows: *mut c_void,
    heap: *mut HostRel,
    index: *mut HostRel,
    keys: *mut sift_abi::handles::ScanKeyData,
    nkeys: i32,
    snap: *mut sift_abi::HostSnap,
    router: *const c_void,
    stats: *mut sift_abi::handles::SiftAggScanStats,
    star: *mut c_void,
    err: &'a1 mut SiftErrBuf,
}
unsafe fn open_run_with_router(
    OpenRunWithRouterArgs {
        u,
        spec,
        g,
        rows,
        heap,
        index,
        keys,
        nkeys,
        snap,
        router,
        stats,
        star,
        err,
    }: OpenRunWithRouterArgs<'_, '_>,
) -> Result<bool, SiftStatus> {
    unsafe {
        crate::check_status(unnest_open_run_inner(UnnestOpenRunInnerArgs {
            u,
            spec_p: spec.cast(),
            g,
            rows,
            heap,
            index,
            keys,
            nkeys,
            snap,
            stats: stats.cast(),
            star,
            err,
        }))?;
        if u.where_empty || (!star.is_null() && sift_agg_star_joins_none(star.cast())) {
            return Ok(false);
        }
        u.ps.router = router;
        xtest_open_inner(u);
        Ok(true)
    }
}
#[derive(Debug)]
pub struct SiftRsAggUnnestScanRowsArgs<'a0> {
    pub u_ptr: *mut CUnRun,
    pub spec: *const sift_abi::handles::SiftAggSpec,
    pub rows: *mut c_void,
    pub totals: *mut c_void,
    pub star: *mut c_void,
    pub heap: *mut HostRel,
    pub index: *mut HostRel,
    pub keys: *mut sift_abi::handles::ScanKeyData,
    pub nkeys: i32,
    pub snap: *mut sift_abi::HostSnap,
    pub router: *const c_void,
    pub stats: *mut sift_abi::handles::SiftAggScanStats,
    pub err: &'a0 mut SiftErrBuf,
}
pub unsafe fn sift_rs_agg_unnest_scan_rows(
    SiftRsAggUnnestScanRowsArgs {
        u_ptr,
        spec,
        rows,
        totals,
        star,
        heap,
        index,
        keys,
        nkeys,
        snap,
        router,
        stats,
        err,
    }: SiftRsAggUnnestScanRowsArgs<'_>,
) -> SiftStatus {
    let u = unsafe { &mut *u_ptr };
    let active = match unsafe {
        open_run_with_router(OpenRunWithRouterArgs {
            u,
            spec,
            g: totals,
            rows,
            heap,
            index,
            keys,
            nkeys,
            snap,
            router,
            stats,
            star,
            err,
        })
    } {
        Ok(a) => a,
        Err(st) => return st,
    };
    let mut st = SiftStatus::Ok;
    if active {
        st = unsafe { sift_r3_rs_pull_begin(u.host.cast(), snap, &u.ps, &mut u.pull, err) };
        while st == SiftStatus::Ok {
            let mut b = ptr::null();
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
    unsafe { sift_f2_unnest_close(u_ptr.cast()) };
    st
}
pub unsafe extern "C" fn sift_rs_agg_unnest_run(
    u_ptr: *mut sift_abi::handles::UnRun,
    spec_p: *const sift_abi::handles::SiftAggSpec,
    g: *mut sift_abi::handles::SiftAggGroup,
    heap: *mut HostRel,
    index: *mut HostRel,
    keys: *mut sift_abi::handles::ScanKeyData,
    nkeys: i32,
    snap: *mut sift_abi::HostSnap,
    router: *const sift_abi::handles::SiftScopeRouter,
    stats: *mut sift_abi::handles::SiftAggScanStats,
    star: *mut sift_abi::handles::SiftAggStarRun,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let u = &mut *u_ptr.cast::<CUnRun>();
        let active = match open_run_with_router(OpenRunWithRouterArgs {
            u,
            spec: spec_p.cast(),
            g: g.cast(),
            rows: ptr::null_mut(),
            heap,
            index,
            keys,
            nkeys,
            snap,
            router: router.cast(),
            stats,
            star: star.cast(),
            err: &mut *err,
        }) {
            Ok(a) => a,
            Err(st) => return st,
        };
        let mut st = SiftStatus::Ok;
        if active {
            let mut map = ptr::null_mut();
            st = u_pg_map_begin(u, &mut map, err);
            if st == SiftStatus::Ok {
                st = unnest_pull_begin_inner(u, map, snap, err);
            }
            if st == SiftStatus::Ok && map.is_null() && !star.is_null() {
                st = u_pg_star_attach(star.cast(), u.pipe.cast(), true, &mut *err);
            }
            if st == SiftStatus::Ok {
                let (x, spec) = (&*u.x, &*u.spec);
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
                    || (!u.eev.is_null() && sift_agg_elem_eval_pg(u.eev.cast())));
                for i in 0..(u.ncols as usize) {
                    if !pp {
                        break;
                    }
                    let c = &*u.cols.add(i);
                    if c.json || c.jtype || nan_col(c) {
                        pp = false;
                    }
                }
                let mut ran_par = false;
                if map.is_null() && pp && sift_f2_unnest_par_ok(u_ptr.cast()) {
                    let mut eused = 0u32;
                    for c in 0..(u.nel as usize) {
                        eused |= u32::from(u.eused[c]) << c;
                    }
                    st = u_pg_un_pairs_new(u.pipe, u.ncols, u.nel, eused, &mut u.pairs, &mut *err);
                    if st == SiftStatus::Ok {
                        st = agg_unnest_par_inner(
                            u,
                            spec_p.cast(),
                            g.cast(),
                            eused,
                            &mut ran_par,
                            err,
                        );
                    }
                }
                if st == SiftStatus::Ok && !ran_par {
                    loop {
                        let mut b = ptr::null();
                        st = sift_r3_rs_pull_next(u.pull, &mut b, err);
                        if st != SiftStatus::Ok || b.is_null() {
                            break;
                        }
                        if !star.is_null() {
                            st = u_pg_star_attach(star.cast(), u.pipe.cast(), true, &mut *err);
                            if st != SiftStatus::Ok {
                                break;
                            }
                        }
                        if let Err(ist) = check_interrupts(err) {
                            st = ist;
                            break;
                        }
                        st = unnest_batch_inner(u, &*b, err);
                        if st != SiftStatus::Ok {
                            break;
                        }
                    }
                }
            }
            if st == SiftStatus::Ok {
                st = unnest_pull_end_inner(u, err);
            }
            if st == SiftStatus::Ok && !map.is_null() {
                st = u_pg_map_end(map, err);
            }
        }
        sift_f2_unnest_close(u_ptr.cast());
        st
    }
}
