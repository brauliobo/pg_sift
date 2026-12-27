//! Rust migration of `src/col/f2/agg/scan_filter.c`:
//! Per-granule FILTER zone proofs, elided-slice materialization, star-join pipe late-raise
//! attribution, and cut_equi pre-filtering.

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_agg::agg_topn::clause_groups_all_true;
use sift_f2_agg::scan::fill_engine::{SAGG_STAGE_GROUP_FILTER, col_is_elided};
use sift_vec::VEC_WORDS;

use crate::common::{err_failed, err_status, host_free_ptr};
use crate::preagg::filter::{sift_agg_filter_pred_zone_leaf, sift_agg_filter_pred_zone_match};
use crate::scan::fill::CAggDerived;
use crate::scan::fill::CAggRaises;
use crate::scan::fill::CAggScan;
use crate::scan::fill::CAggSliceFill;
use crate::scan::fill::F2ScanBatch;
use crate::scan::fill::SIFT_AGG_SCORE_ATTNO;
use crate::scan::fill::col_raises_impl;
use crate::scan::fill::ensure_col_leaves_impl;
use crate::scan::fill::fill_one_col_impl;
use crate::scan::fill::member::member_raise_expr_impl;
use crate::scan::fill::pg_scan::mcxt_switch;
use crate::scan::fill::pg_scan::pg_list_len;
use crate::scan::fill::pg_scan::pg_list_nth;
use crate::scan::fill::pg_scan::sift_pg_sf_batch_op;
use crate::scan::fill::pg_scan::sift_pg_sf_bind_gates;
use crate::scan::fill::pg_scan::sift_pg_sflt_pipe_op;
use crate::scan::fill::raise_at_impl;
use crate::scan::fill::raise_row_impl;
use crate::scan::fill::scan::bin_keys_impl;
use crate::scan::fill::spec_fvec;
use crate::source::pred::CColView;
use sift_pg_agg_exec::compat::execution_kernels::agg_abi::{
    CSiftAggPipe, CSiftAggPipeBatch, CSiftAggPipeGate, CSiftAggXDim,
};
use sift_pg_agg_exec::compat::execution_kernels::pipe_gate::sift_agg_gate_reads;
use sift_pg_agg_exec::filter_eval::{CSiftClause, CSiftPred};
use sift_pg_agg_exec::{CSiftBatchSel, CSiftVec};
use sift_pg_agg_plan::plan::abi::star::{CSiftStarProbe, SIFT_STAR_MAX_KEYS};
use sift_pg_agg_plan::plan::node::pipe::exports::sift_agg_vec_fclause;
use sift_pg_agg_plan::plan::star::probe::sift_star_apply;
use sift_pg_f2_storage::storage::common::pg_rs_call;
use sift_pg_f2_storage::storage::l0::zone_verdict::SiftZone;

const CLAUSE_MAX_PREDS: usize = 32;

use crate::consts::SAGG_J_SEMI_EQUI;
use sift_pg_base::abi::{SAGG_J_INNER_EQUI, SAGG_SRC_ATTR};

#[inline]
const fn xdim_key_is_col(xd: &CSiftAggXDim, k: usize) -> bool {
    xd.kx[k] == 0
}

unsafe fn pred_zone_all_true(
    s: &CAggScan,
    b: *const F2ScanBatch,
    pred: *const CSiftPred,
    err: *mut SiftErrBuf,
) -> bool {
    // SAFETY: `s`, `b`, `pred` are valid.
    unsafe {
        let mut leaf: c_int = 0;
        if !sift_agg_filter_pred_zone_leaf(
            s.spec.cast(),
            s.first,
            s.defs,
            -1,
            pred.cast(),
            &mut leaf,
        ) {
            return false;
        }
        let mut z = SiftZone {
            min_bits: 0,
            max_bits: 0,
            nnull: 0,
            flags: 0,
        };
        let mut nrows = 0u32;
        if !sift_pg_sf_batch_op(
            5,
            b.cast_mut().cast(),
            ptr::addr_of_mut!(z).cast(),
            ptr::addr_of_mut!(nrows).cast(),
            leaf,
            err,
        ) || err_failed(err)
        {
            return false;
        }
        sift_agg_filter_pred_zone_match(
            s.defs.add(leaf as usize),
            leaf,
            pred.cast(),
            &z,
            nrows,
            true,
        )
    }
}

unsafe fn clause_zone_all_true(
    s: *const CAggScan,
    b: *const F2ScanBatch,
    cl: &CSiftClause,
    err: *mut SiftErrBuf,
) -> bool {
    if cl.npred <= 0 || cl.npred as usize > CLAUSE_MAX_PREDS {
        return false;
    }
    let n = cl.npred as usize;
    let mut groups = [0i32; CLAUSE_MAX_PREDS];
    let mut ok = [false; CLAUSE_MAX_PREDS];
    for p in 0..n {
        groups[p] = cl.pred[p].group;
        // SAFETY: `s`, `b`, `cl.pred[p]` are valid.
        ok[p] = unsafe { pred_zone_all_true(&*(s), b, ptr::addr_of!(cl.pred[p]), err) };
        return_on_error!(err, false);
    }
    clause_groups_all_true(&groups[..n], &ok[..n])
}

unsafe fn mark_vec_non_filter(s: *mut CAggScan, v: *const CSiftVec) {
    if v.is_null() {
        return;
    }
    // SAFETY: `s.cols` and `s.derived` cover `ncols`/`nderived`.
    unsafe {
        let sr = &mut *s;
        for k in 0..(sr.ncols.max(0) as usize) {
            let col = &mut *sr.cols.add(k);
            if ptr::addr_of!(col.vec) == v {
                col.non_filter_use = true;
                return;
            }
        }
        for k in 0..(sr.nderived.max(0) as usize) {
            let dv = &*sr.derived.add(k);
            if ptr::addr_of!(dv.out_vec) == v {
                mark_vec_non_filter(s, dv.src);
                if !dv.prefix.is_null() {
                    mark_vec_non_filter(s, ptr::addr_of!((*dv.prefix).out_vec));
                }
                let ncond = *dv.d.add(56).cast::<c_int>();
                for c in 0..(ncond.clamp(0, 4) as usize) {
                    mark_vec_non_filter(s, dv.cond[c]);
                }
                if !dv.pg.is_null() {
                    let nin = *dv.pg.add(64).cast::<c_int>();
                    for c in 0..(nin.clamp(0, 256) as usize) {
                        mark_vec_non_filter(s, dv.pgin[c]);
                    }
                }
                return;
            }
        }
    }
}

/// Initializes per-granule FILTER zone proof metadata (`sift_f2_agg_filter_proof_setup`).
///
/// # Safety
/// `s` and `err` must be valid.
pub(crate) unsafe fn filter_proof_setup_impl(s: *mut CAggScan, err: *mut SiftErrBuf) {
    // SAFETY: `s` and `s.spec` are live.
    unsafe {
        let sr = &mut *s;
        let spec = &*sr.spec;
        let fvec = spec_fvec(spec);
        if spec.nfilters <= 0
            || spec.nfilters > 64
            || !sr.pipe.is_null()
            || sr.emit.is_some()
            || !sr.rows.is_null()
            || !sr.gate.is_null()
        {
            return;
        }
        for k in 0..(sr.ncols.max(0) as usize) {
            let c = &mut *sr.cols.add(k);
            if c.stage < SAGG_STAGE_GROUP_FILTER || c.gates != 0 || c.attno == SIFT_AGG_SCORE_ATTNO
            {
                c.non_filter_use = true;
            }
        }
        for i in 0..(spec.nkeys.max(0) as usize) {
            mark_vec_non_filter(s, *sr.keyvec.add(i));
        }
        for b in 0..(sr.nbins.max(0) as usize) {
            mark_vec_non_filter(s, (*sr.bins.add(b)).src);
        }
        mark_vec_non_filter(s, sr.scope_member);
        for v in 0..fvec {
            mark_vec_non_filter(s, *sr.argvec.add(v));
        }
        for k in 0..(sr.nderived.max(0) as usize) {
            mark_vec_non_filter(s, ptr::addr_of!((*sr.derived.add(k)).out_vec));
        }
        if sr.gate_clause.is_null() && (!sift_pg_sf_bind_gates(s, false, err) || err_failed(err)) {
            return;
        }
        let mut any_provable = false;
        for (f, cl) in sift_pg_base::guard::opt_slice(sr.gate_clause, spec.nfilters as usize)
            .iter()
            .enumerate()
        {
            let mut provable = false;
            if cl.npred > 0 && (cl.npred as usize) <= CLAUSE_MAX_PREDS {
                let np = cl.npred as usize;
                let mut groups = [0i32; CLAUSE_MAX_PREDS];
                let mut ok = [false; CLAUSE_MAX_PREDS];
                for p in 0..np {
                    let mut leaf: c_int = 0;
                    groups[p] = cl.pred[p].group;
                    ok[p] = sift_agg_filter_pred_zone_leaf(
                        sr.spec.cast(),
                        sr.first,
                        sr.defs,
                        -1,
                        ptr::addr_of!(cl.pred[p]).cast(),
                        &mut leaf,
                    );
                }
                provable = clause_groups_all_true(&groups[..np], &ok[..np]);
            }
            if provable {
                sr.fclause_provable |= 1u64 << f;
                any_provable = true;
            }
            for p in 0..(cl.npred.max(0) as usize) {
                let vec = cl.pred[p].vec;
                if vec < 0 || vec >= spec.nfcols {
                    continue;
                }
                let target = *sr.argvec.add(fvec + vec as usize);
                for k in 0..(sr.ncols.max(0) as usize) {
                    let ck = &mut *sr.cols.add(k);
                    if ptr::addr_of!(ck.vec).cast_mut() == target {
                        ck.fclause_reads |= 1u64 << f;
                    }
                }
            }
        }
        if !any_provable {
            return;
        }
        for k in 1..(sr.ncols.max(0) as usize) {
            let prev_nf = (*sr.cols.add(k - 1)).non_filter_use;
            let prev_fr = (*sr.cols.add(k - 1)).fclause_reads;
            let ck = &mut *sr.cols.add(k);
            if ck.lane {
                ck.non_filter_use = prev_nf;
                ck.fclause_reads = prev_fr;
            }
        }
    }
}

/// Evaluates provable FILTER clauses against the active batch's granule zones
/// (`sift_f2_agg_batch_prove_filters`, called by `scan_int.h:sift_f2_agg_batch_begin`).
///
/// # Safety
/// `s` and `b` (when non-null) must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_agg_batch_prove_filters(s: *mut CAggScan, b: *const F2ScanBatch) {
    if s.is_null() {
        return;
    }
    // SAFETY: `s` is non-null.
    unsafe {
        (*s).batch_filter_all_true = 0;
        if (*s).fclause_provable == 0
            || (*s).gate_clause.is_null()
            || b.is_null()
            || (*b).leaf_zone.is_none()
            || (*b).load_ctx.is_null()
        {
            return;
        }
        pg_rs_call(ptr::null_mut(), |eb| {
            let mut mask = 0u64;
            let mut rem = (*s).fclause_provable;
            while rem != 0 {
                let f = rem.trailing_zeros() as usize;
                rem &= rem - 1;
                if clause_zone_all_true(s, b, &*(*s).gate_clause.add(f), eb) {
                    mask |= 1u64 << f;
                }
                sift_pg_base::try_status!(err_status(eb));
            }
            (*s).batch_filter_all_true = mask;
            SiftStatus::Ok
        });
    }
}

/// Callback invoked by `sift_agg_group_set_row_prepare` to materialize zone-proof-elided columns
/// (`sift_f2_agg_fill_elided_slice`).
///
/// # Safety
/// `arg` must be a valid `CAggSliceFill` pointer.
pub(crate) unsafe extern "C" fn fill_elided_slice_cb(arg: *mut c_void) {
    if arg.is_null() {
        return;
    }
    // SAFETY: `arg` points to a valid `CAggSliceFill`; `pg_rs_call` catches PG errors cleanly.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            let f = &*arg.cast::<CAggSliceFill>();
            let s = f.s;
            let old = mcxt_switch(f.cx);
            let mut raises: *mut *mut u64 = ptr::null_mut();
            let ncols = (*s).ncols.max(0) as usize;
            for i in 0..ncols {
                let c = &*(*s).cols.add(i);
                if !c.lane
                    && col_is_elided(
                        c.non_filter_use,
                        c.fclause_reads,
                        (*s).batch_filter_all_true,
                    )
                {
                    ensure_col_leaves_impl(s, i as c_int, (*s).bs.mask.as_ptr(), false, eb);
                    if err_failed(eb) {
                        break;
                    }
                    fill_one_col_impl(
                        s,
                        i as c_int,
                        f.views,
                        f.tid,
                        f.score,
                        f.part_gen,
                        f.off,
                        f.n,
                        (*s).bs.mask.as_ptr(),
                        c_int::from((*s).bs.n_active),
                        &mut raises,
                        eb,
                    );
                    if err_failed(eb) {
                        break;
                    }
                }
            }
            mcxt_switch(old);
            err_status(eb)
        });
    }
}

#[repr(C)]
struct LateRow {
    s: *mut CAggScan,
    views: *const CColView,
    tid: *const u64,
    r: *const CAggRaises,
    off: c_int,
    i: c_int,
}

unsafe extern "C" fn raise_late_row_cb(arg: *const c_void, k: c_int) {
    // SAFETY: called from PG inside `sift_agg_pipe_run_gated`; `pg_rs_call` rethrows into PG.
    unsafe {
        let lr = &*arg.cast::<LateRow>();
        pg_rs_call(ptr::null_mut(), |eb| {
            raise_row_impl(
                lr.s,
                (*lr.s).cols.add(k as usize),
                lr.views,
                lr.tid,
                lr.off + lr.i,
                eb,
            );
            err_status(eb)
        });
    }
}

unsafe fn vec_raising(
    s: *const CAggScan,
    r: *const CAggRaises,
    v: *const CSiftVec,
    i: c_int,
) -> c_int {
    // SAFETY: `s.cols` and `s.derived` cover `ncols`/`nderived`.
    unsafe {
        let sr = &*s;
        for k in 0..(sr.ncols.max(0) as usize) {
            if ptr::addr_of!((*sr.cols.add(k)).vec) == v {
                return if col_raises_impl(s, r, k as c_int, i) {
                    k as c_int
                } else {
                    -1
                };
            }
        }
        for k in 0..(sr.nderived.max(0) as usize) {
            let dv = sr.derived.add(k);
            if ptr::addr_of!((*dv).out_vec) == v {
                return derived_raising(s, r, dv, i);
            }
        }
        -1
    }
}

unsafe fn derived_raising(
    s: *const CAggScan,
    r: *const CAggRaises,
    dv: *const CAggDerived,
    i: c_int,
) -> c_int {
    // SAFETY: `dv` and its sub-pointers are valid.
    unsafe {
        let dvr = &*dv;
        let mut k = if dvr.src.is_null() {
            -1
        } else {
            vec_raising(s, r, dvr.src, i)
        };
        if k < 0 && !dvr.prefix.is_null() {
            k = derived_raising(s, r, dvr.prefix, i);
        }
        let ncond = *dvr.d.add(56).cast::<c_int>();
        for c in 0..(ncond.clamp(0, 4) as usize) {
            if k >= 0 {
                break;
            }
            k = vec_raising(s, r, dvr.cond[c], i);
        }
        if !dvr.pg.is_null() {
            let nin = *dvr.pg.add(64).cast::<c_int>();
            for c in 0..(nin.clamp(0, 256) as usize) {
                if k >= 0 {
                    break;
                }
                k = vec_raising(s, r, dvr.pgin[c], i);
            }
        }
        k
    }
}

#[inline]
unsafe fn slot_raising(s: *const CAggScan, r: *const CAggRaises, slot: c_int, i: c_int) -> c_int {
    // SAFETY: `s.pipe` and `s.fact` are valid for piped scans.
    unsafe {
        let p = &*(*s).pipe.cast::<CSiftAggPipe>();
        if slot >= 0 && slot < p.nfact {
            vec_raising(s, r, *(*s).fact.add(slot as usize), i)
        } else {
            -1
        }
    }
}

unsafe fn conds_raising(
    s: *const CAggScan,
    r: *const CAggRaises,
    conds: *const c_void,
    conds2: *const c_void,
    i: c_int,
    err: *mut SiftErrBuf,
) -> c_int {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut atts = [0i32; 64];
        let n = sift_pg_sflt_pipe_op(
            4,
            atts.len() as *mut c_void,
            conds.cast_mut(),
            conds2.cast_mut(),
            atts.as_mut_ptr().cast(),
            ptr::null(),
            ptr::null(),
            err,
        ) as usize;
        return_on_error!(err, -1);
        {
            let p = &*(*s).pipe.cast::<CSiftAggPipe>();
            for &att in &atts[..n.min(atts.len())] {
                let k = slot_raising(s, r, p.rslot[(att - 1) as usize], i);
                if k >= 0 {
                    return k;
                }
            }
        }
        -1
    }
}

#[inline]
fn col_lazy_jexpr(s: &CAggScan, k: c_int) -> bool {
    // SAFETY: `k` is bounds-checked.
    unsafe {
        k >= 0
            && (*s.cols.add(k as usize)).jmember > 0
            && !(*s.cols.add(k as usize)).member.is_null()
            && (*(*s.cols.add(k as usize)).member).length
    }
}

unsafe extern "C" fn late_any_slot_raising_cb(arg: *const c_void, slot: c_int) -> c_int {
    // SAFETY: `arg` points to `LateRow`.
    unsafe {
        let lr = &*arg.cast::<LateRow>();
        slot_raising(lr.s, lr.r, slot, lr.i)
    }
}

unsafe extern "C" fn late_make_expr_cb(arg: *const c_void, k: c_int) -> *mut c_void {
    // SAFETY: `arg` points to `LateRow`; `pg_rs_call` propagates any PG error cleanly.
    unsafe {
        let lr = &*arg.cast::<LateRow>();
        if !col_lazy_jexpr(&*(lr.s), k) {
            return ptr::null_mut();
        }
        let mut out = ptr::null_mut();
        pg_rs_call(ptr::null_mut(), |eb| {
            out = member_raise_expr_impl(
                lr.s,
                (*lr.s).cols.add(k as usize),
                lr.views,
                lr.tid,
                lr.off + lr.i,
                eb,
            );
            err_status(eb)
        });
        out
    }
}

unsafe extern "C" fn raise_late_jexpr_cb(
    arg: *const c_void,
    p: *mut CSiftAggPipe,
    b: *mut CSiftAggPipeBatch,
) {
    // SAFETY: invoked from `sift_agg_pipe_run_gated`; `pg_rs_call` propagates PG errors.
    unsafe {
        let lr = &*arg.cast::<LateRow>();
        pg_rs_call(ptr::null_mut(), |eb| {
            let _ = sift_pg_sflt_pipe_op(
                3,
                p.cast(),
                b.cast(),
                (*lr.s).batch_cx.cast(),
                arg,
                late_any_slot_raising_cb as *const c_void,
                late_make_expr_cb as *const c_void,
                eb,
            );
            err_status(eb)
        });
    }
}

#[repr(C)]
struct ScanRaiseCtx {
    s: *const CAggScan,
    r: *const CAggRaises,
    i: c_int,
}

unsafe extern "C" fn scan_slot_raising_cb(arg: *mut c_void, slot: c_int) -> c_int {
    // SAFETY: `arg` points to `ScanRaiseCtx`.
    unsafe {
        let c = &*arg.cast::<ScanRaiseCtx>();
        slot_raising(c.s, c.r, slot, c.i)
    }
}

fn join_derive(s: &CAggScan, joined: &mut [bool], slot: c_int) {
    // SAFETY: `s.derived` covers `s.nderived`.
    unsafe {
        let nc = s.ncols;
        let nd = s.nderived;
        let mut dv = if slot >= nc && slot < nc + nd {
            s.derived.add((slot - nc) as usize)
        } else {
            ptr::null()
        };
        while !dv.is_null() {
            let idx = dv.offset_from(s.derived) as usize;
            if idx < joined.len() {
                joined[idx] = true;
            }
            dv = (*dv).prefix;
        }
    }
}

unsafe fn derive_joined(s: *mut CAggScan, r: *const CAggRaises, i: c_int, err: *mut SiftErrBuf) {
    // SAFETY: `s`, `s.spec.ext`, `s.pipe` are valid.
    unsafe {
        let sr = &*s;
        let spec = &*sr.spec;
        let x = &*spec.ext;
        let p = &*sr.pipe.cast::<CSiftAggPipe>();
        let mut none: CSiftBatchSel = core::mem::zeroed();
        none.n_raw = sr.bs.n_raw;
        let nd = sr.nderived.max(0) as usize;
        let mut joined = vec![false; nd.max(1)];
        for d in 0..(x.ndims.max(0) as usize) {
            for k in 0..(x.dim[d].nkeys.max(0) as usize) {
                if xdim_key_is_col(&x.dim[d], k) {
                    join_derive(&*(s), &mut joined, p.fslot[d][k]);
                }
            }
        }
        for c in 0..(x.nrcol.max(0) as usize) {
            join_derive(&*(s), &mut joined, p.rslot[c]);
        }
        let fvec = spec_fvec(spec);
        for c in 0..(spec.nfcols.max(0) as usize) {
            let slot = *p.arg_slot.add(fvec + c);
            if slot >= 0 {
                join_derive(&*(s), &mut joined, slot);
            }
        }
        for k in 0..nd {
            let dv = sr.derived.add(k);
            let bs_ptr = if joined[k] && derived_raising(s, r, dv, i) < 0 {
                ptr::addr_of_mut!((*s).bs)
            } else {
                ptr::addr_of_mut!(none)
            };
            let _ = sift_pg_sf_batch_op(1, dv.cast(), bs_ptr.cast(), ptr::null(), 0, err);
            return_on_error!(err);
        }
        bin_keys_impl(s, &none, err);
    }
}

/// Evaluates a single raising row through a star-join pipe (`sift_f2_agg_pipe_raise_row`).
///
/// # Safety
/// All pointers must match `sift_f2_agg_pipe_raise_row`.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn pipe_raise_row_impl(
    s: *mut CAggScan,
    views: *const CColView,
    tid: *const u64,
    r: *const CAggRaises,
    off: c_int,
    n: c_int,
    i: c_int,
    err: *mut SiftErrBuf,
) -> bool {
    // SAFETY: `s`, `r`, `s.pipe`, `s.spec.ext` are valid.
    unsafe {
        let lr = LateRow {
            s,
            views,
            tid,
            r,
            off,
            i,
        };
        if (((*r).r#where[(i as usize) >> 6] >> ((i as usize) & 63)) & 1) != 0 {
            raise_at_impl(s, views, tid, r, off, i, err);
            return_on_error!(err, false);
        }
        let spec = &*(*s).spec;
        let x = &*spec.ext;
        let p = &*(*s).pipe.cast::<CSiftAggPipe>();
        if x.series.lo > 0 {
            let lo_e = pg_list_nth(x.kexpr.cast(), (x.series.lo - 1) as usize);
            let hi_e = pg_list_nth(x.kexpr.cast(), (x.series.hi - 1) as usize);
            let k = conds_raising(s, r, lo_e, hi_e, i, err);
            return_on_error!(err, false);
            if k >= 0 {
                raise_row_impl(s, (*s).cols.add(k as usize), views, tid, off + i, err);
                return false;
            }
        }
        let mut g: CSiftAggPipeGate = core::mem::zeroed();
        g.raise = raise_late_row_cb as *const c_void;
        g.raise_arg = ptr::addr_of!(lr).cast();

        for d in 0..(x.ndims.max(0) as usize) {
            let xd = &x.dim[d];
            let mut k = -1;
            for j in 0..(xd.nkeys.max(0) as usize) {
                if k >= 0 {
                    break;
                }
                k = if xdim_key_is_col(xd, j) {
                    slot_raising(s, r, p.fslot[d][j], i)
                } else {
                    let ke = pg_list_nth(x.kexpr.cast(), (xd.kx[j] - 1) as usize);
                    conds_raising(s, r, ke, ptr::null(), i, err)
                };
                return_on_error!(err, false);
            }
            g.key_col[d] = k + 1;
        }
        for d_idx in 0..((x.ndims.max(0) as usize) + 1) {
            let conds = if d_idx == 0 { x.resid } else { x.on[d_idx - 1] };
            let len = pg_list_len(conds.cast());
            let mut pos = 0u32;
            let mut fcol: c_int = -1;
            for idx in 0..len {
                let e = pg_list_nth(conds.cast(), idx);
                let k = conds_raising(s, r, e, ptr::null(), i, err);
                return_on_error!(err, false);
                if k >= 0 {
                    fcol = k;
                    pos = (idx + 1) as u32;
                    break;
                }
            }
            g.first[d_idx] = pos;
            g.first_col[d_idx] = fcol;
        }

        // groups_raising: jexpr_raising + key_slot + arg_slot + rows
        let mut lazy_jexpr = false;
        let mut gcol: c_int = -1;
        {
            let mut atts = [0i32; 64];
            let na = sift_pg_sflt_pipe_op(
                4,
                atts.len() as *mut c_void,
                x.jexpr,
                ptr::null_mut(),
                atts.as_mut_ptr().cast(),
                ptr::null(),
                ptr::null(),
                err,
            ) as usize;
            return_on_error!(err, false);
            for &att in &atts[..na.min(atts.len())] {
                let k = slot_raising(s, r, p.rslot[(att - 1) as usize], i);
                if k < 0 {
                    continue;
                }
                if !col_lazy_jexpr(&*(s), k) {
                    gcol = k;
                    break;
                }
                lazy_jexpr = true;
            }
        }
        for j in 0..(spec.nkeys.max(0) as usize) {
            if gcol >= 0 {
                break;
            }
            gcol = slot_raising(s, r, *p.key_slot.add(j), i);
        }
        let fvec = spec_fvec(spec);
        for j in 0..fvec {
            if gcol >= 0 {
                break;
            }
            if sift_agg_vec_fclause(spec, j as c_int) == 0 && *p.arg_slot.add(j) >= 0 {
                gcol = slot_raising(s, r, *p.arg_slot.add(j), i);
            }
        }
        if !(*s).rows.is_null() {
            for c in 0..((*s).ncols.max(0) as usize) {
                if gcol >= 0 {
                    break;
                }
                if col_raises_impl(s, r, c as c_int, i) {
                    gcol = c as c_int;
                }
            }
        }
        g.groups_col = gcol;
        g.raise_groups = gcol >= 0;
        if lazy_jexpr {
            g.raise_jexpr = raise_late_jexpr_cb as *const c_void;
        }
        let mut fcol_ptr: *mut c_int = ptr::null_mut();
        if !g.raise_groups {
            let mut ctx = ScanRaiseCtx { s, r, i };
            fcol_ptr = sift_pg_sflt_pipe_op(
                0,
                (*s).pipe,
                ptr::addr_of_mut!(ctx).cast(),
                ptr::null_mut(),
                ptr::null(),
                scan_slot_raising_cb as *const c_void,
                ptr::null(),
                err,
            )
            .cast::<c_int>();
            return_on_error!(err, false);
            g.filter_col = fcol_ptr;
        }
        if !sift_agg_gate_reads(&g) {
            host_free_ptr(fcol_ptr);
            return g.raise_groups;
        }
        (*s).bs.mask.fill(0);
        (*s).bs.mask[(i as usize) >> 6] = 1u64 << ((i as usize) & 63);
        (*s).bs.n_active = 1;
        (*s).bs.all_active = n == 1;
        (*s).bs.has_sel = false;
        derive_joined(s, r, i, err);
        if !err_failed(err) {
            let _ = sift_pg_sflt_pipe_op(
                1,
                (*s).pipe,
                (*s).fact.cast(),
                ptr::addr_of_mut!((*s).bs).cast(),
                ptr::addr_of!(g).cast(),
                ptr::null(),
                ptr::null(),
                err,
            );
        }
        host_free_ptr(fcol_ptr);
        g.raise_groups
    }
}

/// Pre-filters batch rows by equi/semi dimensions (`sift_f2_agg_cut_equi_filter`).
///
/// # Safety
/// `s` and `err` must be valid.
pub(crate) unsafe fn cut_equi_filter_impl(
    s: *mut CAggScan,
    n: c_int,
    err: *mut SiftErrBuf,
) -> bool {
    // SAFETY: `s`, `s.pipe`, `s.spec.ext` are valid.
    unsafe {
        let p = &mut *(*s).pipe.cast::<CSiftAggPipe>();
        let x = &*(*(*s).spec).ext;
        let nd = if x.elem.semi { p.ndims } else { x.td_after }.max(0) as usize;
        let nu = n.max(0) as usize;
        for d in 0..nd {
            let xd = &x.dim[d];
            if p.dim[d].is_null()
                || !p.found[d].is_null()
                || (xd.mode != SAGG_J_INNER_EQUI && xd.mode != SAGG_J_SEMI_EQUI)
                || xd.first_row
                || xd.probed
                || xd.nkeys == 0
            {
                continue;
            }
            let mut pr = CSiftStarProbe {
                key: [ptr::null(); SIFT_STAR_MAX_KEYS],
                n: n as u16,
                active: (*s).bs.mask.as_ptr(),
            };
            for k in 0..(xd.nkeys as usize) {
                let slot = p.fslot[d][k];
                if !xdim_key_is_col(xd, k)
                    || xd.fsrc[k] != SAGG_SRC_ATTR
                    || slot < 0
                    || slot >= (*s).ncols
                {
                    return true;
                }
                pr.key[k] = *(*s).fact.add(slot as usize);
            }
            let _ = sift_pg_sflt_pipe_op(
                2,
                p.dim[d].cast_mut().cast(),
                ptr::addr_of_mut!(pr).cast(),
                p.r#match.cast(),
                ptr::null(),
                ptr::null(),
                ptr::null(),
                err,
            );
            return_on_error!(err, false);
            sift_star_apply(
                p.dim[d],
                p.r#match,
                ptr::null_mut(),
                n as u16,
                (*s).bs.mask.as_mut_ptr(),
            );
        }
        let mut active = 0u32;
        for w in 0..nu.div_ceil(64).min(VEC_WORDS) {
            active += (*s).bs.mask[w].count_ones();
        }
        (*s).bs.n_active = active as u16;
        (*s).bs.all_active = active == nu as u32;
        (*s).bs.has_sel = false;
        active > 0
    }
}
