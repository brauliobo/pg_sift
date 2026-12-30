use crate::common::host_free_ptr;
use crate::preagg::filter::{sift_agg_filter_pred_zone_leaf, sift_agg_filter_pred_zone_match};
use crate::scan::fill::member::member_raise_expr_impl;
use crate::scan::fill::pg_scan::{
    pg_list_nth, sflt_late_jexpr_raise, sflt_pull_var_attnos, sift_pg_sf_bind_gates,
};
use crate::scan::fill::scan::bin_keys_impl;
use crate::scan::fill::{
    CAggDerived, CAggRaises, CAggScan, CAggSliceFill, F2ScanBatch, SIFT_AGG_SCORE_ATTNO,
    col_raises_impl, ensure_col_leaves_impl, fill_one_col_impl, raise_at_impl, raise_row_impl,
    spec_fvec,
};
use crate::source::pred::CColView;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_f2_agg::agg_topn::clause_groups_all_true;
use sift_f2_agg::scan::fill_engine::{SAGG_STAGE_GROUP_FILTER, col_is_elided};
use sift_host::SiftError;
use sift_pg_agg_exec::compat::execution_kernels::agg_abi::{
    CSiftAggPipe, CSiftAggPipeBatch, CSiftAggPipeGate, CSiftAggXDim,
};
use sift_pg_agg_exec::compat::execution_kernels::pipe_gate::sift_agg_gate_reads;
use sift_pg_agg_exec::filter_eval::{CSiftClause, CSiftPred};
use sift_pg_agg_exec::{CSiftBatchSel, CSiftVec};
use sift_pg_agg_plan::plan::abi::star::{CSiftStarProbe, SIFT_STAR_MAX_KEYS};
use sift_pg_agg_plan::plan::node::pipe::exports::sift_agg_vec_fclause;
use sift_pg_agg_plan::plan::star::probe::sift_star_apply;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::error::pg_try;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_f2_storage::storage::l0::zone_verdict::SiftZone;
use sift_pg_f2_storage::storage::leaf;
use sift_vec::VEC_WORDS;
const CLAUSE_MAX_PREDS: usize = 32;
use crate::consts::SAGG_J_SEMI_EQUI;
use sift_pg_base::abi::{SAGG_J_INNER_EQUI, SAGG_SRC_ATTR};
#[inline]
const fn xdim_key_is_col(xd: &CSiftAggXDim, k: usize) -> bool {
    xd.kx[k] == 0
}
unsafe fn pred_zone_all_true(
    s: &CAggScan,
    batch: &crate::views::ScanBatchView<'_>,
    pred: *const CSiftPred,
) -> Result<bool, sift_host::SiftError> {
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
            return Ok(false);
        }
        let mut z = SiftZone {
            min_bits: 0,
            max_bits: 0,
            nnull: 0,
            flags: 0,
        };
        let mut nrows = 0u32;
        let mut matched = false;
        sift_pg_base::pg::error::pg_try(|eb| {
            leaf::preaggregate::leaf_zone(
                crate::common::host_arg(batch.as_ptr()),
                ptr::addr_of_mut!(z).cast(),
                ptr::addr_of_mut!(nrows),
                leaf,
                &mut matched,
                eb,
            )
        })?;
        if !matched {
            return Ok(false);
        }
        Ok(sift_agg_filter_pred_zone_match(
            s.defs.add(leaf as usize),
            leaf,
            pred.cast(),
            &z,
            nrows,
            true,
        ))
    }
}
unsafe fn clause_zone_all_true(
    s: &CAggScan,
    batch: &crate::views::ScanBatchView<'_>,
    cl: &CSiftClause,
) -> Result<bool, sift_host::SiftError> {
    if cl.npred <= 0 || cl.npred as usize > CLAUSE_MAX_PREDS {
        return Ok(false);
    }
    let n = cl.npred as usize;
    let mut groups = [0i32; CLAUSE_MAX_PREDS];
    let mut ok = [false; CLAUSE_MAX_PREDS];
    for p in 0..n {
        groups[p] = cl.pred[p].group;
        ok[p] = unsafe { pred_zone_all_true(s, batch, ptr::addr_of!(cl.pred[p]))? };
    }
    Ok(clause_groups_all_true(&groups[..n], &ok[..n]))
}
unsafe fn mark_vec_non_filter(sr: &mut CAggScan, v: *const CSiftVec) {
    if v.is_null() {
        return;
    }
    unsafe {
        for col in opt_slice_mut(sr.cols, sr.ncols.max(0) as usize) {
            if ptr::addr_of!(col.vec) == v {
                col.non_filter_use = true;
                return;
            }
        }
        for dv in opt_slice(sr.derived, sr.nderived.max(0) as usize) {
            if ptr::addr_of!(dv.out_vec) == v {
                mark_vec_non_filter(sr, dv.src);
                if let Some(pref) = dv.prefix.as_ref() {
                    mark_vec_non_filter(sr, ptr::addr_of!(pref.out_vec));
                }
                let ncond = ptr::read_unaligned(dv.d.add(56).cast::<c_int>());
                for &cv in &dv.cond[..ncond.clamp(0, 4) as usize] {
                    mark_vec_non_filter(sr, cv);
                }
                if !dv.pg.is_null() {
                    let nin = ptr::read_unaligned(dv.pg.add(64).cast::<c_int>());
                    for &pv in &dv.pgin[..nin.clamp(0, 256) as usize] {
                        mark_vec_non_filter(sr, pv);
                    }
                }
                return;
            }
        }
    }
}
pub(crate) unsafe fn filter_proof_setup_impl(s: *mut CAggScan) -> Result<(), SiftError> {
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
            return Ok(());
        }
        for c in opt_slice_mut(sr.cols, sr.ncols.max(0) as usize) {
            if c.stage < SAGG_STAGE_GROUP_FILTER || c.gates != 0 || c.attno == SIFT_AGG_SCORE_ATTNO
            {
                c.non_filter_use = true;
            }
        }
        for &kv in opt_slice(sr.keyvec, spec.nkeys.max(0) as usize) {
            mark_vec_non_filter(sr, kv);
        }
        for bn in opt_slice(sr.bins, sr.nbins.max(0) as usize) {
            mark_vec_non_filter(sr, bn.src);
        }
        mark_vec_non_filter(sr, sr.scope_member);
        for &av in opt_slice(sr.argvec, fvec) {
            mark_vec_non_filter(sr, av);
        }
        for dv in opt_slice(sr.derived, sr.nderived.max(0) as usize) {
            mark_vec_non_filter(sr, ptr::addr_of!(dv.out_vec));
        }
        if sr.gate_clause.is_null() && !sift_pg_sf_bind_gates(sr, false)? {
            return Ok(());
        }
        let mut any_provable = false;
        let fvecs = opt_slice(sr.argvec.add(fvec), spec.nfcols.max(0) as usize);
        let cols = opt_slice_mut(sr.cols, sr.ncols.max(0) as usize);
        for (f, cl) in opt_slice(sr.gate_clause, spec.nfilters as usize)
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
                if vec < 0 {
                    continue;
                }
                let Some(&target) = fvecs.get(vec as usize) else {
                    continue;
                };
                for ck in cols.iter_mut() {
                    if ptr::addr_of!(ck.vec).cast_mut() == target {
                        ck.fclause_reads |= 1u64 << f;
                    }
                }
            }
        }
        if !any_provable {
            return Ok(());
        }
        let (mut prev_nf, mut prev_fr) = (false, 0u64);
        for (k, ck) in cols.iter_mut().enumerate() {
            if ck.lane && k > 0 {
                ck.non_filter_use = prev_nf;
                ck.fclause_reads = prev_fr;
            }
            (prev_nf, prev_fr) = (ck.non_filter_use, ck.fclause_reads);
        }
        Ok(())
    }
}
pub unsafe extern "C" fn sift_f2_agg_batch_prove_filters(s: *mut CAggScan, b: *const F2ScanBatch) {
    if s.is_null() {
        return;
    }
    unsafe {
        let sr = &mut *s;
        sr.batch_filter_all_true = 0;
        let Some(br) = b.as_ref() else {
            return;
        };
        if sr.fclause_provable == 0
            || sr.gate_clause.is_null()
            || br.leaf_zone.is_none()
            || br.load_ctx.is_null()
        {
            return;
        }
        let Some(batch) = crate::views::ScanBatchView::from_raw(b) else {
            return;
        };
        pg_global::result(|| {
            let clauses = opt_slice(sr.gate_clause, (&*sr.spec).nfilters.max(0) as usize);
            let (mut mask, mut rem) = (0u64, sr.fclause_provable);
            while rem != 0 {
                let f = rem.trailing_zeros() as usize;
                rem &= rem - 1;
                if let Some(cl) = clauses.get(f) && clause_zone_all_true(sr, &batch, cl)? {
                    mask |= 1u64 << f;
                }
            }
            sr.batch_filter_all_true = mask;
            Ok(())
        });
    }
}
pub(crate) unsafe extern "C" fn fill_elided_slice_cb(arg: *mut c_void) {
    if arg.is_null() {
        return;
    }
    unsafe {
        pg_global::result(|| {
            let f = &*arg.cast::<CAggSliceFill>();
            let s = f.s;
            let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(f.cx);
            let mut raises: *mut *mut u64 = ptr::null_mut();
            let (cols_ptr, ncols, all_true) = {
                let sr = &*s;
                (sr.cols, sr.ncols.max(0) as usize, sr.batch_filter_all_true)
            };
            for (i, c) in opt_slice(cols_ptr, ncols).iter().enumerate() {
                if !c.lane && col_is_elided(c.non_filter_use, c.fclause_reads, all_true) {
                    let (bm, ba) = {
                        let sr = &*s;
                        (sr.bs.mask.as_ptr(), c_int::from(sr.bs.n_active))
                    };
                    ensure_col_leaves_impl(s, i as c_int, bm, false)?;
                    fill_one_col_impl(
                        s, i as c_int, f.views, f.tid, f.score, f.part_gen, f.off, f.n, bm, ba,
                        &mut raises,
                    )?;
                }
            }
            Ok(())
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
    unsafe {
        let lr = &*arg.cast::<LateRow>();
        let sr = &*lr.s;
        pg_global::result(|| {
            raise_row_impl(lr.s, sr.cols.add(k as usize), lr.views, lr.tid, lr.off + lr.i)
        });
    }
}
unsafe fn vec_raising(
    s: *const CAggScan,
    r: *const CAggRaises,
    v: *const CSiftVec,
    i: c_int,
) -> c_int {
    unsafe {
        let sr = &*s;
        for (k, c) in sr.columns().iter().enumerate() {
            if ptr::addr_of!(c.vec) == v {
                return if col_raises_impl(s, r, k as c_int, i) {
                    k as c_int
                } else {
                    -1
                };
            }
        }
        for dv in opt_slice(sr.derived, sr.nderived.max(0) as usize) {
            if ptr::addr_of!(dv.out_vec) == v {
                return derived_raising(s, r, dv, i);
            }
        }
        -1
    }
}
unsafe fn derived_raising(
    s: *const CAggScan,
    r: *const CAggRaises,
    dvr: &CAggDerived,
    i: c_int,
) -> c_int {
    unsafe {
        let mut k = if dvr.src.is_null() {
            -1
        } else {
            vec_raising(s, r, dvr.src, i)
        };
        if k < 0 && let Some(pref) = dvr.prefix.as_ref() {
            k = derived_raising(s, r, pref, i);
        }
        let ncond = ptr::read_unaligned(dvr.d.add(56).cast::<c_int>());
        for &cv in &dvr.cond[..ncond.clamp(0, 4) as usize] {
            if k >= 0 {
                break;
            }
            k = vec_raising(s, r, cv, i);
        }
        if !dvr.pg.is_null() {
            let nin = ptr::read_unaligned(dvr.pg.add(64).cast::<c_int>());
            for &pv in &dvr.pgin[..nin.clamp(0, 256) as usize] {
                if k >= 0 {
                    break;
                }
                k = vec_raising(s, r, pv, i);
            }
        }
        k
    }
}
#[inline]
unsafe fn slot_raising(s: *const CAggScan, r: *const CAggRaises, slot: c_int, i: c_int) -> c_int {
    unsafe {
        let sr = &*s;
        let p = &*sr.pipe.cast::<CSiftAggPipe>();
        if slot >= 0
            && let Some(&fv) = opt_slice(sr.fact, p.nfact.max(0) as usize).get(slot as usize)
        {
            vec_raising(s, r, fv, i)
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
) -> Result<c_int, SiftError> {
    unsafe {
        let mut atts = [0i32; 64];
        let n = sflt_pull_var_attnos(conds.cast_mut(), conds2.cast_mut(), &mut atts)?;
        let p = &*(&*s).pipe.cast::<CSiftAggPipe>();
        for &att in &atts[..n.min(atts.len())] {
            let k = slot_raising(s, r, p.rslot[(att - 1) as usize], i);
            if k >= 0 {
                return Ok(k);
            }
        }
        Ok(-1)
    }
}
#[inline]
fn col_lazy_jexpr(s: &CAggScan, k: c_int) -> bool {
    unsafe {
        k >= 0
            && s.columns()
                .get(k as usize)
                .is_some_and(|c| c.jmember > 0 && c.member.as_ref().is_some_and(|m| m.length))
    }
}
unsafe extern "C" fn late_any_slot_raising_cb(arg: *const c_void, slot: c_int) -> c_int {
    unsafe {
        let lr = &*arg.cast::<LateRow>();
        slot_raising(lr.s, lr.r, slot, lr.i)
    }
}
unsafe extern "C" fn late_make_expr_cb(arg: *const c_void, k: c_int) -> *mut c_void {
    unsafe {
        let lr = &*arg.cast::<LateRow>();
        let sr = &*lr.s;
        if !col_lazy_jexpr(sr, k) {
            return ptr::null_mut();
        }
        let mut out = ptr::null_mut();
        pg_global::result(|| {
            out = member_raise_expr_impl(
                lr.s,
                sr.cols.add(k as usize),
                lr.views,
                lr.tid,
                lr.off + lr.i,
            )?;
            Ok(())
        });
        out
    }
}
unsafe extern "C" fn raise_late_jexpr_cb(
    arg: *const c_void,
    p: *mut CSiftAggPipe,
    b: *mut CSiftAggPipeBatch,
) {
    unsafe {
        let lr = &*arg.cast::<LateRow>();
        let batch_cx = (&*lr.s).batch_cx;
        pg_global::result(|| {
            sflt_late_jexpr_raise(
                p.cast(),
                b.cast(),
                batch_cx,
                arg,
                (late_any_slot_raising_cb as *const u8).cast(),
                (late_make_expr_cb as *const u8).cast(),
            )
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
    unsafe {
        let c = &*arg.cast::<ScanRaiseCtx>();
        slot_raising(c.s, c.r, slot, c.i)
    }
}
fn join_derive(s: &CAggScan, joined: &mut [bool], slot: c_int) {
    unsafe {
        let (nc, nd) = (s.ncols, s.nderived);
        let mut dv = if slot >= nc && slot < nc + nd {
            s.derived.add((slot - nc) as usize)
        } else {
            ptr::null()
        };
        while let Some(dvr) = dv.as_ref() {
            let idx = dv.offset_from(s.derived) as usize;
            if idx < joined.len() {
                joined[idx] = true;
            }
            dv = dvr.prefix;
        }
    }
}
unsafe fn derive_joined(s: *mut CAggScan, r: *const CAggRaises, i: c_int) -> Result<(), SiftError> {
    unsafe {
        let (derived, nd, mut none, joined) = {
            let sr = &*s;
            let spec = &*sr.spec;
            let x = &*spec.ext;
            let p = &*sr.pipe.cast::<CSiftAggPipe>();
            let mut none: CSiftBatchSel = sift_pg_base::zero::FromZeros::new_zeroed();
            none.n_raw = sr.bs.n_raw;
            let nd = sr.nderived.max(0) as usize;
            let mut joined = vec![false; nd.max(1)];
            for d in 0..(x.ndims.max(0) as usize) {
                for k in 0..(x.dim[d].nkeys.max(0) as usize) {
                    if xdim_key_is_col(&x.dim[d], k) {
                        join_derive(sr, &mut joined, p.fslot[d][k]);
                    }
                }
            }
            for c in 0..(x.nrcol.max(0) as usize) {
                join_derive(sr, &mut joined, p.rslot[c]);
            }
            let fvec = spec_fvec(spec);
            for &slot in opt_slice(p.arg_slot.add(fvec), spec.nfcols.max(0) as usize) {
                if slot >= 0 {
                    join_derive(sr, &mut joined, slot);
                }
            }
            (sr.derived, nd, none, joined)
        };
        for k in 0..nd {
            let dv = derived.add(k);
            let bs_ptr = if joined[k] && derived_raising(s, r, &*dv, i) < 0 {
                &raw mut (&mut *s).bs
            } else {
                &raw mut none
            };
            pg_try(|eb| leaf::preaggregate::agg_derived_eval(dv.cast(), bs_ptr.cast(), eb))?;
        }
        bin_keys_impl(s, &none)
    }
}
pub(crate) unsafe fn pipe_raise_row_impl(
    s: *mut CAggScan,
    views: *const CColView,
    tid: *const u64,
    r: *const CAggRaises,
    off: c_int,
    n: c_int,
    i: c_int,
) -> Result<bool, SiftError> {
    unsafe {
        let lr = LateRow {
            s,
            views,
            tid,
            r,
            off,
            i,
        };
        let rr = &*r;
        if ((rr.r#where[(i as usize) >> 6] >> ((i as usize) & 63)) & 1) != 0 {
            raise_at_impl(s, views, tid, r, off, i)?;
        }
        let (spec, pipe, cols_ptr, rows_ptr, fact_ptr, ncols) = {
            let sr = &*s;
            (
                &*sr.spec,
                sr.pipe,
                sr.cols,
                sr.rows,
                sr.fact,
                sr.ncols.max(0) as usize,
            )
        };
        let x = &*spec.ext;
        let p = &*pipe.cast::<CSiftAggPipe>();
        if x.series.lo > 0 {
            let lo_e = pg_list_nth(x.kexpr.cast(), (x.series.lo - 1) as usize);
            let hi_e = pg_list_nth(x.kexpr.cast(), (x.series.hi - 1) as usize);
            let k = conds_raising(s, r, lo_e, hi_e, i)?;
            if k >= 0 {
                raise_row_impl(s, cols_ptr.add(k as usize), views, tid, off + i)?;
                return Ok(false);
            }
        }
        let mut g: CSiftAggPipeGate = sift_pg_base::zero::FromZeros::new_zeroed();
        g.raise = (raise_late_row_cb as *const u8).cast();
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
                    conds_raising(s, r, ke, ptr::null(), i)?
                };
            }
            g.key_col[d] = k + 1;
        }
        for d_idx in 0..((x.ndims.max(0) as usize) + 1) {
            let conds = if d_idx == 0 {
                x.resid
            } else {
                x.on[d_idx - 1].cast()
            };
            let mut pos = 0u32;
            let mut fcol: c_int = -1;
            for (idx, e) in sift_pg_base::pg::ast::list_iter_ptr::<c_void>(conds.cast()).enumerate()
            {
                let k = conds_raising(s, r, e, ptr::null(), i)?;
                if k >= 0 {
                    fcol = k;
                    pos = (idx + 1) as u32;
                    break;
                }
            }
            g.first[d_idx] = pos;
            g.first_col[d_idx] = fcol;
        }
        let mut lazy_jexpr = false;
        let mut gcol: c_int = -1;
        {
            let mut atts = [0i32; 64];
            let na = sflt_pull_var_attnos(x.jexpr.cast(), ptr::null_mut(), &mut atts)?;
            for &att in &atts[..na.min(atts.len())] {
                let k = slot_raising(s, r, p.rslot[(att - 1) as usize], i);
                if k < 0 {
                    continue;
                }
                if !col_lazy_jexpr(&*s, k) {
                    gcol = k;
                    break;
                }
                lazy_jexpr = true;
            }
        }
        for &ks in opt_slice(p.key_slot, spec.nkeys.max(0) as usize) {
            if gcol >= 0 {
                break;
            }
            gcol = slot_raising(s, r, ks, i);
        }
        let fvec = spec_fvec(spec);
        for (j, &slot) in opt_slice(p.arg_slot, fvec).iter().enumerate() {
            if gcol >= 0 {
                break;
            }
            if sift_agg_vec_fclause(spec, j as c_int) == 0 && slot >= 0 {
                gcol = slot_raising(s, r, slot, i);
            }
        }
        if !rows_ptr.is_null() {
            for c in 0..ncols {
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
            g.raise_jexpr = (raise_late_jexpr_cb as *const u8).cast();
        }
        let mut fcol_ptr: *mut c_int = ptr::null_mut();
        if !g.raise_groups {
            let mut ctx = ScanRaiseCtx { s, r, i };
            let mut res: *mut c_void = pipe.cast();
            pg_try(|eb| {
                leaf::preaggregate::agg_pipe_filter_raising(
                    &mut res,
                    ptr::addr_of_mut!(ctx).cast(),
                    (scan_slot_raising_cb as *mut u8).cast(),
                    eb,
                )
            })?;
            fcol_ptr = res.cast::<c_int>();
            g.filter_col = fcol_ptr;
        }
        if !sift_agg_gate_reads(&g) {
            host_free_ptr(fcol_ptr);
            return Ok(g.raise_groups);
        }
        {
            let sr = &mut *s;
            sr.bs.mask.fill(0);
            sr.bs.mask[(i as usize) >> 6] = 1u64 << ((i as usize) & 63);
            sr.bs.n_active = 1;
            sr.bs.all_active = n == 1;
            sr.bs.has_sel = false;
        }
        let run_res = derive_joined(s, r, i).and_then(|()| {
            pg_try(|eb| {
                leaf::preaggregate::agg_pipe_run_gated(
                    pipe.cast(),
                    fact_ptr.cast(),
                    (&raw mut (&mut *s).bs).cast(),
                    ptr::addr_of_mut!(g).cast(),
                    eb,
                )
            })
        });
        host_free_ptr(fcol_ptr);
        run_res?;
        Ok(g.raise_groups)
    }
}
pub(crate) unsafe fn cut_equi_filter_impl(s: *mut CAggScan, n: c_int) -> Result<bool, SiftError> {
    unsafe {
        let sr = &mut *s;
        let p = &mut *sr.pipe.cast::<CSiftAggPipe>();
        let spec = &*sr.spec;
        let x = &*spec.ext;
        let nd = if x.elem.semi { p.ndims } else { x.td_after }.max(0) as usize;
        let nu = n.max(0) as usize;
        let fact = opt_slice(sr.fact, sr.ncols.max(0) as usize);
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
                active: sr.bs.mask.as_ptr(),
            };
            for k in 0..(xd.nkeys as usize) {
                let slot = p.fslot[d][k];
                if !xdim_key_is_col(xd, k) || xd.fsrc[k] != SAGG_SRC_ATTR || slot < 0 {
                    return Ok(true);
                }
                let Some(&fv) = fact.get(slot as usize) else {
                    return Ok(true);
                };
                pr.key[k] = fv;
            }
            let mut cnt = 0;
            pg_try(|eb| {
                leaf::preaggregate::star_probe(
                    crate::common::host_arg(p.dim[d]),
                    ptr::addr_of_mut!(pr).cast(),
                    p.r#match.cast(),
                    &mut cnt,
                    eb,
                )
            })?;
            sift_star_apply(
                p.dim[d],
                p.r#match,
                ptr::null_mut(),
                n as u16,
                sr.bs.mask.as_mut_ptr(),
            );
        }
        let mut active = 0u32;
        for w in 0..nu.div_ceil(64).min(VEC_WORDS) {
            active += sr.bs.mask[w].count_ones();
        }
        sr.bs.n_active = active as u16;
        sr.bs.all_active = active == nu as u32;
        sr.bs.has_sel = false;
        Ok(active > 0)
    }
}
