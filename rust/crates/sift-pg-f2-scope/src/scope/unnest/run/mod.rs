use sift_host::SiftError;
pub mod abi;
pub mod cols;
pub mod host;
pub mod member;
pub mod open;
pub mod par_cb;
pub mod participant;
pub mod rows;
pub mod source;
pub mod xtest;
use crate::f2::scope::unnest::dict_map::emit::{dict_begin_batch, dict_elem_keep};
use crate::f2::scope::unnest::emit::{
    emit_heap_row_inner, emit_pairs_inner, emit_test_heap_row_inner, heap_flush_inner,
};
use crate::f2::scope::unnest::format1::{ScanKeys, restrict_source};
use crate::f2::scope::unnest::par::agg_unnest_par_inner;
use crate::f2::scope::unnest::par_gen::sift_f2_unnest_par_ok;
use crate::f2::scope::unnest::run::abi::*;
use crate::f2::scope::unnest::run::cols::{
    count_grans, json_column, member_column, nan_col, presence_column, sift_f2_unnest_close,
};
use crate::f2::scope::unnest::run::rows::{
    decide_tests, drop_failed, restrict_pre_vet, restrict_quals, restrict_where, scope_filter, star_filter,
    star_parent_left, vet_rows, xtest_open_inner,
};
use crate::f2::scope::unnest::stream::covered::leave_out_covered;
use crate::host::sift_rs_map_preagg_cover as sift_rs_mc_cover;
use crate::host::{
    dict_views, sift_agg_pipe_semi_reset, sift_granule_dict_materialize_range, sift_unnest_done, sift_unnest_expand,
};
use crate::shared::CSiftAggBudget;
use crate::shared::{CSiftAggSpec, CSiftF2ElemStream, CSiftF2ExtBatch, CSiftUnnestIn, CSiftVec, CSiftVecParts};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
pub(crate) use open::unnest_open_run_inner;
pub(crate) use par_cb::{par_elem_keep, par_fold_slot, par_next_batch, par_redo};
use sift_abi::agg::{SVEC_DICT32, SVEC_I64, SVEC_STRVIEW};
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f2_agg::unnest::parallel_streams::active_elem_span;
use sift_pg_base::abi::sift_types::SiftGranuleDict;
use sift_pg_base::zero::FromZeros;
use sift_vec::VEC_WORDS;
unsafe extern "C" {
    fn sift_agg_map_preagg_try_granule(arg: *mut c_void, o: *const sift_abi::handles::SiftF2GranOffer) -> bool;
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_unnest_scope_sink(
    arg: *mut c_void,
    bs: *const crate::shared::CSiftBatchSel,
    keys: *const *mut CSiftVec,
    args: *const *mut CSiftVec,
) {
    unsafe {
        let u = &*arg.cast::<CUnRun>();
        sift_pg_agg_plan::plan::scope::scan_weights::sift_agg_scope_fold(
            (*u.spec).scope_weights.cast(),
            crate::guard::opt_slice(u.em.out, u.scope_col as usize + 1)[u.scope_col as usize].cast(),
            (*u.pipe).group.cast(),
            bs.cast(),
            keys.cast(),
            args.cast(),
        );
    }
}
pub(super) fn elem_col_in_distinct(spec: &CSiftAggSpec, c: c_int) -> bool {
    for a in &*spec.calls {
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
crate::scope::leaf::pg_safe_fns! {
pub(crate) fn elem_vecs(
    u: &mut CUnRun,
    s: usize,
    es: &CSiftF2ElemStream,
    ev: &mut [CSiftVec; UN_XELEM_COLS],
) -> Result<(), SiftError> {
            let st = &u.st[s];
        let ord_slot = elem_ord_slot(&*st.el);
        let nchild = st.nchild.max(0) as usize;
        for pc in 0..nchild {
            let c = st.child_slot[pc] as usize;
            if es.child_type[pc] == SVEC_DICT32 && !es.child_dict[pc].is_null() {
                u.elem_kdict[s][c].d = *es.child_dict[pc];
                u.elem_kdict[s][c].gen_id = 0;
                ev[c] = CSiftVec::from_parts(CSiftVecParts {
                    r#type: SVEC_DICT32,
                    data: es.child_data[pc] as *mut _,
                    valid: es.child_valid[pc].cast_mut(),
                    len: es.n_elems.min(u32::from(u16::MAX)) as u16,
                    dict: (&raw const u.elem_kdict[s][c].d).cast(),
                    ..Default::default()
                })?;
            } else {
                u_pg_elem_col_vec(
                    &*st.el,
                    c as c_int,
                    st.etype[c],
                    es.child_data[pc].cast::<u8>().as_ref(),
                    es.child_valid[pc].as_ref(),
                    es.n_elems,
                    &*u.bcx,
                    &mut ev[c],
                )?;
            }
        }
        if ord_slot >= 0 {
            let ne = (es.n_elems as usize).max(1);
            let ord_p = pg_alloc_rs(u.bcx, ptr::null_mut(), 0, ne * size_of::<i64>() + UN_VEC_PAD, UN_VEC_ALIGN, true)?;
            let vw = (es.n_elems as usize).div_ceil(64) + 1;
            let valid = pg_alloc_slice::<u64>(u.bcx, vw, true)?;
            let ord = ord_p.cast::<i64>();
            let lay = &es.layout;
            let offsets = crate::guard::opt_slice(lay.offsets, lay.n_parents as usize + 1);
            let ordinals = crate::guard::opt_slice_mut(ord, ne);
            let validity = crate::guard::opt_slice_mut(valid, vw);
            for pair in offsets.windows(2) {
                let (lo, hi) = (pair[0], pair[1]);
                for e in lo..hi {
                    ordinals[e as usize] = i64::from(e - lo + 1);
                    validity[(e >> 6) as usize] |= 1u64 << (e & 63);
                }
            }
            ev[ord_slot as usize] = CSiftVec::from_parts(CSiftVecParts {
                r#type: SVEC_I64,
                data: ord.cast(),
                valid,
                len: es.n_elems.min(u32::from(u16::MAX)) as u16,
                dense: true,
                ..Default::default()
            })?;
        }
        Ok(())

}
pub(crate) fn unnest_materialize_dict_inner(
    u: &mut CUnRun,
    s: c_int,
    c: c_int,
    es: &CSiftF2ElemStream,
    mut lo: u32,
    mut hi: u32,
    v: &mut CSiftVec,
) -> Result<(), SiftError> {
            if v.ty() != SVEC_DICT32 || v.dict_ptr().is_null() {
            return Ok(());
        }
        if u.mat_cx.is_null() {
            let parent = u_pg_mcxt_ctx(u.bcx.as_ref(), 0);
            u.mat_cx = u_pg_mcxt_create_rs(parent.as_ref(), c"sift f2 unnest dict mat")?;
        }
        if u.mat_gen != es.gcx_gen {
            MemoryContextReset(u.mat_cx);
            sift_agg_budget_release(u.budget, UN_AMEM_DECODE, u.mat_reserved);
            u.mat_reserved = 0;
            u.mat = sift_pg_base::zero::FromZeros::new_zeroed();
            u.mat_gen = es.gcx_gen;
        }
        let (su, cu) = (s as usize, c as usize);
        let dict = &*v.dict_ptr().cast::<SiftGranuleDict>();
        let dn = dict.n;
        if u.mat[su][cu].dict_sv.is_null() || u.mat[su][cu].out.is_null() {
            let need_sv = if u.mat[su][cu].dict_sv.is_null() {
                u64::from(dn.max(1)) * (size_of::<crate::shared::CSiftStrView>() as u64)
            } else {
                0
            };
            let need_out = if u.mat[su][cu].out.is_null() {
                ((es.n_elems as usize) * size_of::<crate::shared::CSiftStrView>()).max(1) as u64 + UN_VEC_PAD as u64
            } else {
                0
            };
            let need = need_sv + need_out;
            if !sift_agg_budget_try_reserve(u.budget.cast::<CSiftAggBudget>().as_mut(), UN_AMEM_DECODE, need) {
                if u.mat_reserved > 0 {
                    MemoryContextReset(u.mat_cx);
                    sift_agg_budget_release(u.budget, UN_AMEM_DECODE, u.mat_reserved);
                    u.mat_reserved = 0;
                    u.mat = sift_pg_base::zero::FromZeros::new_zeroed();
                }
                sift_agg_budget_reserve_force(u.budget.cast::<CSiftAggBudget>().as_mut(), UN_AMEM_DECODE, need);
            }
            u.mat_reserved += need;
        }
        if u.mat[su][cu].dict_sv.is_null() {
            u.mat[su][cu].dict_sv = dict_views(dict, &*u.mat_cx.cast())?.as_mut_ptr().cast();
        }
        if u.mat[su][cu].out.is_null() {
            let sz = ((es.n_elems as usize) * size_of::<crate::shared::CSiftStrView>()).max(1) + UN_VEC_PAD;
            u.mat[su][cu].out = pg_alloc_rs(u.mat_cx, ptr::null_mut(), 0, sz, UN_VEC_ALIGN, false)?.cast();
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
                &mut *core::ptr::from_mut(v).cast(),
                lo,
                hi,
                sift_pg_base::guard::some_slice(m.dict_sv.cast(), dn as usize).unwrap_or_default(),
                sift_pg_base::view::counted_mut(m.out.cast(), es.n_elems),
            ));
            m.lo = lo;
            m.hi = hi;
            m.has_range = true;
            return Ok(());
        }
        if lo >= m.lo && hi <= m.hi {
            *v = CSiftVec::from_parts(CSiftVecParts {
                r#type: SVEC_STRVIEW,
                data: m.out.cast(),
                dict: ptr::null(),
                ..v.parts()
            })?;
            return Ok(());
        }
        let mut mat_span = |a: u32, b_end: u32| {
            let mut tmp = *v;
            stats.dict_mat_elems += u64::from(sift_granule_dict_materialize_range(
                &mut *(&raw mut tmp).cast(),
                a,
                b_end,
                sift_pg_base::guard::some_slice(m.dict_sv.cast(), dn as usize).unwrap_or_default(),
                sift_pg_base::view::counted_mut(m.out.cast(), es.n_elems),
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
        *v = CSiftVec::from_parts(CSiftVecParts {
            r#type: SVEC_STRVIEW,
            data: m.out.cast(),
            dict: ptr::null(),
            ..v.parts()
        })?;
        Ok(())

}
pub(super) fn expand_unnest_loop(
    u: &mut CUnRun,
    un_in: &CSiftUnnestIn,
    fact: &[CSiftVec],
    elems: Option<&[CSiftVec]>,
    fallback: &mut [u64],
    check_reject: bool,
) -> Result<(), SiftError> {
            let mut cur = sift_planner::unnest_exec::CSiftUnnestCursor::default();
        while !(sift_unnest_done(un_in, &cur)) {
            let n = UN_BATCH_LIMIT as usize;
            let m = sift_unnest_expand(
                un_in,
                &mut cur,
                crate::guard::opt_slice_mut(u.pidx, n),
                crate::guard::opt_slice_mut(u.eidx, n),
                Some(&mut fallback[..(*un_in.lay).n_parents.div_ceil(64) as usize]),
            );
            crate::f2::scope::common::check_interrupts_rs()?;
            if m > 0 {
                emit_pairs_inner(u, fact, elems, m)?;
            }
            if check_reject && !u.stream_rejected.is_null() && *u.stream_rejected {
                return Ok(());
            }
        }
        Ok(())

}
pub(super) fn fold_heap_fallback(
    u: &mut CUnRun,
    b: &CSiftF2ExtBatch,
    cols: &[CSiftVec],
    heap_mask: &[u64; VEC_WORDS],
    words: usize,
    check_pulled: bool,
    allow_tests: bool,
) -> Result<(), SiftError> {
            let mut rows: Vec<(u64, u32)> = Vec::new();
        let tids = crate::guard::opt_slice(b.tid, b.n as usize);
        for (w, &mw) in heap_mask.iter().enumerate().take(words) {
            let mut bits = mw;
            while bits != 0 {
                let bit = bits.trailing_zeros();
                bits &= bits - 1;
                let r = (w as u32) * 64 + bit;
                rows.push((tids[r as usize], r));
            }
        }
        if rows.is_empty() {
            return Ok(());
        }
        if rows.len() > 1 {
            sift_host::sort::sort_unstable_by_key(&mut rows[..], |&(tid, _)| tid);
        }
        for (tid, row) in rows {
            crate::f2::scope::common::check_interrupts_rs()?;
            if check_pulled && u.pulled <= u.seen {
                break;
            }
            if allow_tests && u.ntests > 0 {
                emit_test_heap_row_inner(u, tid, row)?;
            } else {
                emit_heap_row_inner(u, cols, tid, row)?;
            }
            if !check_pulled && !u.stream_rejected.is_null() && *u.stream_rejected {
                return Ok(());
            }
        }
        Ok(())

}
pub(crate) fn unnest_batch_inner(u: &mut CUnRun, b: &CSiftF2ExtBatch) -> Result<(), SiftError> {
            let n = b.n;
        let words = (n as usize).div_ceil(64);
        (*u.stats).batches += 1;
        if !u.rows.is_null() {
            u.tidv = CSiftVec::from_parts(CSiftVecParts {
                r#type: SVEC_I64,
                data: b.tid as *mut _,
                len: n,
                all_valid: true,
                dense: true,
                ..Default::default()
            })?;
        }
        if u.row_slot >= 0 {
            sift_agg_pipe_semi_reset(u.pipe);
        }
        u.bs.mask.fill(0);
        sift_pg_base::guard::copy_opt(b.live, u.bs.mask.as_mut_ptr(), words);
        if (n & 63) != 0 {
            u.bs.mask[words - 1] &= (1u64 << (n & 63)) - 1;
        }
        if !leave_out_covered(u, b, words) {
            return Ok(());
        }
        if u.scope_col >= 0 && !scope_filter(u, b)? {
            return Ok(());
        }
        if u.pre_vet.npred > 0 && !restrict_pre_vet(u, b) {
            return Ok(());
        }
        if !u.where_flags && u.has_where {
            restrict_where(u, b);
        }
        let mut star_keep = false;
        star_filter(u, b, &mut star_keep)?;
        if !star_keep {
            return Ok(());
        }
        if !u.where_flags && vet_rows(u, b)? == 0 {
            return Ok(());
        }
        let ncols = u.ncols.max(0) as usize;
        let bcols = u.batch_cols(b);
        if u.ntests > 0 {
            for i in 0..ncols {
                let c = u.slices().cols[i];
                if c.mask > 0 {
                    presence_column(u, i, b);
                } else {
                    u.slices_mut().1[i] =
                        if !c.member && !c.month && !(c.json && c.read && (c.jint || c.cls != UN_CLS_I64)) {
                            bcols[i]
                        } else {
                            FromZeros::new_zeroed()
                        };
                }
            }
            decide_tests(u, b)?;
        }
        if u.where_flags {
            if u.has_where {
                restrict_where(u, b);
            }
            if vet_rows(u, b)? == 0 {
                return Ok(());
            }
        }
        MemoryContextReset(u.bcx);
        u.raised.fill(0);
        u.doc_cache = ptr::null_mut();
        u.doc_cache_n = 0;
        u.doc_cache_cap = 0;
        u.doc_cache_has_tid = false;
        for i in 0..ncols {
            u.slices_mut().1[i] = bcols[i];
            let c = u.slices().cols[i];
            if c.mask > 0 {
                presence_column(u, i, b);
            } else if c.member {
                let bs_copy = u.bs;
                member_column(u, i, b, &bs_copy)?;
            } else if c.json && c.read {
                let bs_copy = u.bs;
                json_column(u, i, b, &bs_copy)?;
            }
            if c.month {
                let mut mv = CSiftVec::default();
                u_pg_un_month_col(&mut u.em, i as c_int, &bcols[i], n, &u.bs.mask, &*u.bcx, &mut mv)?;
                u.slices_mut().1[i] = mv;
            }
        }
        let es0 = &*b.elem.cast::<CSiftF2ElemStream>();
        let poison = crate::guard::opt_slice(es0.poison, words);
        for w in 0..words {
            u.heap[w] = poison[w] | u.raised[w];
        }
        if !u.bq.is_null() {
            let mut q_act = 0u16;
            restrict_quals(u, b, &mut q_act)?;
            if q_act == 0 {
                return Ok(());
            }
        }
        if u.ntests > 0 && !drop_failed(u, usize::from(n)) {
            return Ok(());
        }
        (*u.stats).rows += u64::from(u.bs.n_active);
        star_parent_left(u, b)?;
        let mut ev: [CSiftVec; UN_XELEM_COLS] = FromZeros::new_zeroed();
        elem_vecs(u, 0, es0, &mut ev)?;
        dict_begin_batch(u, b, &mut ev)?;
        let mut fallback = [0u64; VEC_WORDS];
        let row_tests = (*u.x).row_tests;
        let fv_sl = u.slices().fv;
        if row_tests {
            let mut m = 0u32;
            let pidx = crate::guard::opt_slice_mut(u.pidx, UN_BATCH_LIMIT as usize);
            let eidx = crate::guard::opt_slice_mut(u.eidx, UN_BATCH_LIMIT as usize);
            for w in 0..words {
                fallback[w] = u.bs.mask[w] & !u.held[w];
                let mut bits = u.bs.mask[w] & u.held[w];
                while bits != 0 {
                    let bit = bits.trailing_zeros();
                    bits &= bits - 1;
                    pidx[m as usize] = (w as u32) * 64 + bit;
                    eidx[m as usize] = UN_GATHER_NONE;
                    m += 1;
                    if m == UN_BATCH_LIMIT {
                        emit_pairs_inner(u, fv_sl, None, m)?;
                        m = 0;
                    }
                }
            }
            if m > 0 {
                emit_pairs_inner(u, fv_sl, None, m)?;
            }
        } else {
            let mut keep = ptr::null();
            if !u.eev.is_null() {
                dict_elem_keep(u, b, &ev, &mut keep)?;
                if keep.is_null() {
                    let mut amask = [0u64; VEC_WORDS];
                    for w in 0..words {
                        amask[w] = u.bs.mask[w] & !u.heap[w];
                    }
                    let np = es0.layout.n_parents as usize;
                    let offs = crate::guard::opt_slice(es0.layout.offsets, np + 1);
                    let dv = if es0.doc_valid.is_null() {
                        None
                    } else {
                        Some(crate::guard::opt_slice(es0.doc_valid, np.div_ceil(64)))
                    };
                    let kw = (es0.n_elems as usize).div_ceil(64) + 1;
                    let wkeep = pg_alloc_slice::<u64>(u.bcx, kw, true)?;
                    if let Some((lo, hi)) = active_elem_span(np, offs, &amask, dv) {
                        let mut ev_eval = ev;
                        for c in 0..(u.nel.max(0) as usize) {
                            if ev_eval[c].ty() == SVEC_DICT32 {
                                unnest_materialize_dict_inner(u, 0, c as c_int, es0, lo, hi, &mut ev_eval[c])?;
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
                        u_pg_elem_eval(&mut *u.eev, &ev_eval[0], lo, hi, Some(&un_in), &mut *wkeep)?;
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
            expand_unnest_loop(u, &un_in, fv_sl, Some(&ev[..u.nel.max(0) as usize]), &mut fallback, true)?;
            if !u.stream_rejected.is_null() && *u.stream_rejected {
                return Ok(());
            }
        }
        u.parent_match_mask = 0;
        let mut hm = [0u64; VEC_WORDS];
        for w in 0..words {
            hm[w] = fallback[w] & u.bs.mask[w];
        }
        fold_heap_fallback(u, b, fv_sl, &hm, words, false, true)?;
        if u.stream_rejected.is_null() || !*u.stream_rejected {
            heap_flush_inner(u, fv_sl)?;
        }
        Ok(())

}
}
/* ---- Parallel callbacks called directly from `unnest_par.rs` (zero C bounce!) ---- */
crate::scope::leaf::pg_safe_fns! {
pub(crate) fn unnest_pull_begin_inner(
    u: &mut CUnRun,
    map: Option<&mut c_void>,
    snap: Option<&sift_abi::HostSnap>,
) -> Result<(), SiftError> {
    let map = map.map_or(ptr::null_mut(), ptr::from_mut);
    let snap = snap.map_or(ptr::null_mut(), |p| p.as_ptr());
    {
        if !map.is_null() {
            (u.ps.skip_gens, u.ps.nskip_gens, u.ps.plan) = sift_rs_mc_cover(map.cast(), snap)?;
        }
        u.ps.gran_sink = if !map.is_null() { Some(sift_agg_map_preagg_try_granule) } else { None };
        u.ps.gran_arg = map;
        u.begin_source(None)
    }
}
}
pub(crate) fn unnest_pull_end_inner(u: &mut CUnRun) -> Result<(), SiftError> {
    if u.format1.is_null() {
        count_grans(u, &CUnPullStats::default());
        return u.end_source();
    }
    u.end_source()?;
    count_grans(u, &CUnPullStats::default());
    Ok(())
}
/* ---- Public `#[unsafe(no_mangle)]` entrypoints ---- */
pub unsafe fn sift_rs_unnest_batch(
    u: *mut sift_abi::handles::UnRun,
    b: *const sift_abi::handles::SiftF2ExtBatch,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    sift_pg_base::ffi_guard!(err, {
        unsafe { unnest_batch_inner(&mut *u.cast::<CUnRun>(), &*b.cast::<CSiftF2ExtBatch>()) }
    })
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_unnest_batch(
    u: *mut sift_abi::handles::UnRun,
    b: *const sift_abi::handles::SiftF2ExtBatch,
) {
    unsafe {
        sift_pg_base::pg::entry::run(ptr::null_mut(), || -> Result<(), sift_pg_base::pg::PgError> {
            Ok(unnest_batch_inner(&mut *u.cast::<CUnRun>(), &*b.cast::<CSiftF2ExtBatch>())?)
        })
    }
}
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_unnest_open(
    u: *mut sift_abi::handles::UnRun,
    spec: *const sift_abi::handles::SiftAggSpec,
    g: *mut sift_abi::handles::SiftAggGroup,
    heap: *mut HostRel,
    index: *mut HostRel,
    keys: *mut sift_pg_sys::pg::ScanKeyData,
    nkeys: i32,
    snap: *mut sift_abi::HostSnap,
    stats: *mut sift_abi::handles::SiftAggScanStats,
    star: *mut sift_abi::handles::SiftAggStarRun,
) {
    unsafe {
        sift_pg_base::pg::entry::run(index, || -> Result<(), sift_pg_base::pg::PgError> {
            Ok(unnest_open_run_inner(
                &mut *u.cast::<CUnRun>(),
                spec.cast(),
                g.cast(),
                ptr::null_mut(),
                heap,
                index,
                keys,
                nkeys,
                snap,
                stats.cast(),
                star.cast(),
                false,
            )?)
        })
    }
}
pub unsafe fn sift_rs_unnest_pull_end(u: *mut CUnRun, err: *mut SiftErrBuf) -> SiftStatus {
    sift_pg_base::ffi_guard!(err, { unsafe { unnest_pull_end_inner(&mut *u.cast::<CUnRun>()) } })
}
unsafe fn open_run_with_router(
    u: &mut CUnRun,
    spec: *const sift_abi::handles::SiftAggSpec,
    g: *mut c_void,
    rows: *mut c_void,
    heap: *mut HostRel,
    index: *mut HostRel,
    keys: *mut sift_pg_sys::pg::ScanKeyData,
    nkeys: i32,
    snap: *mut sift_abi::HostSnap,
    router: *const c_void,
    stats: *mut sift_abi::handles::SiftAggScanStats,
    star: *mut c_void,
    format1: bool,
) -> Result<bool, SiftError> {
    unsafe {
        unnest_open_run_inner(u, spec.cast(), g, rows, heap, index, keys, nkeys, snap, stats.cast(), star, format1)?;
        if u.where_empty || (!star.is_null() && sift_agg_star_joins_none(star.cast())) {
            return Ok(false);
        }
        if u.format1.is_null() {
            u.ps.router = router;
            xtest_open_inner(u)?;
        } else {
            restrict_source(u, ScanKeys { first: keys, n: nkeys }, true)?;
        }
        Ok(true)
    }
}
crate::scope::leaf::pg_safe_fns! {
fn scan_batches(u: &mut CUnRun) -> Result<(), SiftError> {
    // SAFETY: the caller opened the run, and a batch lives until the source reads again.
    {
        u.begin_source(None)?;
        while let Some(b) = u.next_batch()? {
            unnest_batch_inner(u, b.as_ref())?;
        }
    }
    unnest_pull_end_inner(u)
}
}
/// Emits the rows of the unnest of an index of Format 2.
///
/// # Safety
/// The arguments are the live relations, keys, snapshot and state of one scan.
pub unsafe fn agg_unnest_scan_rows(
    spec: *const sift_abi::handles::SiftAggSpec,
    rows: *mut sift_abi::handles::SiftAggRows,
    totals: *mut sift_abi::handles::SiftAggGroup,
    star: *mut sift_abi::handles::SiftAggStarRun,
    heap: *mut HostRel,
    index: *mut HostRel,
    keys: *mut sift_pg_sys::pg::ScanKeyData,
    nkeys: c_int,
    snap: *mut sift_abi::HostSnap,
    router: *const sift_abi::handles::SiftScopeRouter,
    stats: *mut sift_abi::handles::SiftAggScanStats,
) -> Result<(), SiftError> {
    let mut run: CUnRun = FromZeros::new_zeroed();
    let u = &mut run;
    // SAFETY: the caller passes the live state of the scan, which the run borrows until it closes.
    unsafe {
        let (totals, rows, router, star) = (totals.cast(), rows.cast(), router.cast(), star.cast());
        let active =
            open_run_with_router(u, spec, totals, rows, heap, index, keys, nkeys, snap, router, stats, star, false)?;
        let res = if active { scan_batches(u) } else { Ok(()) };
        sift_f2_unnest_close(ptr::from_mut(u).cast());
        res
    }
}
/// Runs the unnest of an index of Format 1 or of Format 2, as `FORMAT1` tells.
pub unsafe extern "C" fn sift_agg_unnest_run<const FORMAT1: bool>(
    spec: *const sift_abi::handles::SiftAggSpec,
    group: *mut sift_abi::handles::SiftAggGroup,
    heap: *mut HostRel,
    index: *mut HostRel,
    keys: *mut sift_pg_sys::pg::ScanKeyData,
    nkeys: c_int,
    snap: *mut sift_abi::HostSnap,
    router: *const sift_abi::handles::SiftScopeRouter,
    stats: *mut sift_abi::handles::SiftAggScanStats,
    star: *mut sift_abi::handles::SiftAggStarRun,
) {
    // SAFETY: the executor passes the live relations, keys, snapshot and state of this scan.
    unsafe {
        sift_pg_base::pg::frame::pg_result(index, || {
            let mut run: CUnRun = FromZeros::new_zeroed();
            let u = &mut run;
            let active = open_run_with_router(
                u,
                spec.cast(),
                group.cast(),
                ptr::null_mut(),
                heap,
                index,
                keys,
                nkeys,
                snap,
                router.cast(),
                stats,
                star.cast(),
                FORMAT1,
            )?;
            let res = if active {
                (|| -> Result<(), SiftError> {
                    let map = if u.format1.is_null() { u_pg_map_begin(u)? } else { ptr::null_mut() };
                    unnest_pull_begin_inner(u, map.as_mut(), snap.as_ref())?;
                    if map.is_null() && !star.is_null() {
                        u_pg_star_attach(&mut *star.cast(), &mut *u.pipe, true)?;
                    }
                    let x = &*u.x;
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
                        || !(*u.spec).scope_weights.is_null()
                        || (!u.eev.is_null()
                            && sift_agg_elem_eval_pg(sift_pg_base::pg::borrow::PgRef::from_raw(u.eev.cast()))));
                    for i in 0..(u.ncols as usize) {
                        if !pp {
                            break;
                        }
                        let c = &u.slices().cols[i];
                        if c.json || c.jtype || nan_col(c) {
                            pp = false;
                        }
                    }
                    let mut ran_par = false;
                    if map.is_null() && u.format1.is_null() && pp && sift_f2_unnest_par_ok(Some(u)) {
                        let mut eused = 0u32;
                        for c in 0..(u.nel as usize) {
                            eused |= u32::from(u.eused[c]) << c;
                        }
                        u_pg_un_pairs_new(&mut *u.pipe, u.ncols, u.nel, eused, &mut u.pairs)?;
                        agg_unnest_par_inner(u, &*spec.cast(), group.cast::<c_void>().as_mut(), eused, &mut ran_par)?;
                    }
                    if !ran_par {
                        while let Some(b) = u.next_batch()? {
                            if !star.is_null() {
                                u_pg_star_attach(&mut *star.cast(), &mut *u.pipe, true)?;
                            }
                            unnest_batch_inner(u, b.as_ref())?;
                        }
                    }
                    unnest_pull_end_inner(u)?;
                    if let Some(map) = core::ptr::NonNull::new(map) {
                        u_pg_map_end(map)?;
                    }
                    Ok(())
                })()
            } else {
                Ok(())
            };
            sift_f2_unnest_close(ptr::from_mut(u).cast());
            res
        });
    }
}
