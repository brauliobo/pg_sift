use crate::common::host_free_ptr;
use crate::consts::SAGG_J_SEMI_EQUI;
use crate::preagg::filter::sift_agg_filter_pred_zone_match;
use crate::preagg::filter::zone::filter_pred_leaf;
use crate::scan::fill::member::member_raise_expr_impl;
use crate::scan::fill::pg_scan::{sflt_late_jexpr_raise, sflt_pull_var_attnos, sift_pg_sf_bind_gates};
use crate::scan::fill::scan::bin_keys_impl;
use crate::scan::fill::{
    CAggDerived, CAggRaises, CAggScan, CAggSliceFill, SIFT_AGG_SCORE_ATTNO, col_raises_impl, ensure_col_leaves_impl,
    fill_one_col_impl, raise_at_impl, raise_row_impl, visit_source_columns,
};
use crate::views::ColumnViews;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_f2_agg::agg_topn::clause_groups_all_true;
use sift_f2_agg::scan::fill_engine::{SAGG_STAGE_GROUP_FILTER, col_is_elided};
use sift_host::SiftError;
use sift_pg_agg_exec::CSiftBatchSel;
use sift_pg_agg_exec::compat::execution_kernels::agg_abi::{
    CSiftAggPipe, CSiftAggPipeBatch, CSiftAggPipeGate, CSiftAggXDim,
};
use sift_pg_agg_exec::compat::execution_kernels::pipe_gate::sift_agg_gate_reads;
use sift_pg_agg_exec::filter_eval::{CSiftClause, CSiftPred};
use sift_pg_agg_plan::plan::abi::star::{CSiftStarProbe, SIFT_STAR_MAX_KEYS};
use sift_pg_agg_plan::plan::node::pipe::exports::sift_agg_vec_fclause;
use sift_pg_agg_plan::plan::star::probe::sift_star_apply;
use sift_pg_base::abi::consts::SIFT_CLAUSE_MAX_PREDS;
use sift_pg_base::abi::{SAGG_J_INNER_EQUI, SAGG_SRC_ATTR};
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::error::pg_try;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_f2_storage::storage::l0::zone_verdict::SiftZone;
use sift_pg_f2_storage::storage::leaf;
use sift_pg_f2_storage::storage::leaf::pg_list_nth;
use sift_vec::VEC_WORDS;
#[inline]
const fn xdim_key_is_col(xd: &CSiftAggXDim, k: usize) -> bool {
    xd.kx[k] == 0
}
unsafe fn pred_zone_all_true(
    s: &CAggScan<'_>,
    batch: &crate::views::ScanBatchView<'_>,
    pred: &CSiftPred,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let mut leaf: c_int = 0;
        let defs = s.schema.defs();
        if !filter_pred_leaf(
            core::ptr::from_ref(s.spec).cast(),
            |att| s.schema.first_leaf(att),
            defs,
            ptr::from_ref(pred).cast(),
            &mut leaf,
        ) {
            return Ok(false);
        }
        let b = batch.raw;
        let Some(f) = b.leaf_zone else {
            return Ok(false);
        };
        let mut z = SiftZone { min_bits: 0, max_bits: 0, nnull: 0, flags: 0 };
        let mut nrows = 0u32;
        let matched =
            sift_pg_base::pg::pg_try_call(|| f(b.load_ctx, leaf, ptr::addr_of_mut!(z), ptr::addr_of_mut!(nrows)))?;
        if !matched {
            return Ok(false);
        }
        Ok(sift_agg_filter_pred_zone_match(&defs[leaf as usize], leaf, ptr::from_ref(pred).cast(), &z, nrows, true))
    }
}
unsafe fn clause_zone_all_true(
    s: &CAggScan<'_>,
    batch: &crate::views::ScanBatchView<'_>,
    cl: &CSiftClause,
) -> Result<bool, sift_host::SiftError> {
    if cl.npred <= 0 || cl.npred as usize > SIFT_CLAUSE_MAX_PREDS {
        return Ok(false);
    }
    let n = cl.npred as usize;
    let mut groups = [0i32; SIFT_CLAUSE_MAX_PREDS];
    let mut ok = [false; SIFT_CLAUSE_MAX_PREDS];
    for p in 0..n {
        groups[p] = cl.pred[p].group;
        ok[p] = unsafe { pred_zone_all_true(s, batch, &cl.pred[p])? };
    }
    Ok(clause_groups_all_true(&groups[..n], &ok[..n]))
}
pub(crate) unsafe fn filter_proof_setup_impl(sr: &mut CAggScan<'_>) -> Result<(), SiftError> {
    unsafe {
        let spec = &*sr.spec;
        let fvec = spec.filter_vec();
        if spec.nfilters <= 0
            || spec.nfilters > 64
            || sr.pipe.is_some()
            || sr.emit.is_some()
            || sr.rows.is_some()
            || sr.gate.is_some()
        {
            return Ok(());
        }
        for c in &mut *sr.cols {
            if c.stage < SAGG_STAGE_GROUP_FILTER || c.gates != 0 || c.attno == SIFT_AGG_SCORE_ATTNO {
                c.non_filter_use = true;
            }
        }
        let keys = sr.keyvec.iter().map(|v| v.cast_const());
        let args = sr.argvec.iter().take(fvec).map(|v| v.cast_const());
        let bins = sr.bins.iter().map(|bn| bn.src);
        let derived = sr.derived.iter().map(|dv| &raw const dv.out_vec);
        for v in keys.chain(args).chain(bins).chain(derived).chain(sr.scope_member().map(core::ptr::from_ref)) {
            visit_source_columns(&mut sr.cols, &sr.derived, v.addr(), &mut |c| c.non_filter_use = true);
        }
        if sr.gate_clause.is_empty() && !sift_pg_sf_bind_gates(sr, false)? {
            return Ok(());
        }
        let mut any_provable = false;
        let fvecs = sr.argvec.get(fvec..).unwrap_or_default();
        let cols = &mut *sr.cols;
        for (f, cl) in sr.gate_clause.iter().enumerate() {
            let mut provable = false;
            if cl.npred > 0 && (cl.npred as usize) <= SIFT_CLAUSE_MAX_PREDS {
                let np = cl.npred as usize;
                let mut groups = [0i32; SIFT_CLAUSE_MAX_PREDS];
                let mut ok = [false; SIFT_CLAUSE_MAX_PREDS];
                for p in 0..np {
                    let mut leaf: c_int = 0;
                    groups[p] = cl.pred[p].group;
                    ok[p] = filter_pred_leaf(
                        core::ptr::from_ref(sr.spec).cast(),
                        |att| sr.schema.first_leaf(att),
                        sr.schema.defs(),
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
impl CAggScan<'_> {
    pub(crate) fn begin_batch(&mut self, batch: Option<&crate::views::ScanBatchView<'_>>) -> Result<(), SiftError> {
        self.cur_batch = None;
        self.batch_gen = self.batch_gen.wrapping_add(1);
        self.map_lay_views = 0;
        self.map_lay_n = 0;
        self.batch_filter_all_true = 0;
        let Some(batch) = batch else { return Ok(()) };
        let raw = batch.raw;
        if self.fclause_provable == 0
            || self.gate_clause.is_empty()
            || raw.leaf_zone.is_none()
            || raw.load_ctx.is_null()
        {
            return Ok(());
        }
        let (mut mask, mut rem) = (0, self.fclause_provable);
        while rem != 0 {
            let f = rem.trailing_zeros() as usize;
            rem &= rem - 1;
            if let Some(cl) = self.gate_clause.get(f)
                && unsafe { clause_zone_all_true(self, batch, cl)? }
            {
                mask |= 1u64 << f;
            }
        }
        self.batch_filter_all_true = mask;
        Ok(())
    }
}
pub(crate) unsafe extern "C" fn fill_elided_slice_cb(arg: *mut c_void) {
    if arg.is_null() {
        return;
    }
    unsafe {
        pg_global::result(|| {
            let f = &*arg.cast::<CAggSliceFill<'_, '_>>();
            let sr = &mut *f.s;
            let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(f.cx);
            let mut raises = Vec::new();
            let all_true = sr.batch_filter_all_true;
            let ncols = sr.cols.len();
            for i in 0..ncols {
                let take = {
                    let c = &sr.cols[i];
                    !c.lane && col_is_elided(c.non_filter_use, c.fclause_reads, all_true)
                };
                if take {
                    let (bm, ba) = (sr.bs.mask, c_int::from(sr.bs.n_active));
                    ensure_col_leaves_impl(sr, i as c_int, &bm, false)?;
                    fill_one_col_impl(
                        sr,
                        i as c_int,
                        f.views,
                        f.tid,
                        f.score,
                        f.part_gen,
                        f.off,
                        f.n,
                        &bm,
                        ba,
                        &mut raises,
                    )?;
                }
            }
            Ok(())
        });
    }
}
struct LateRow<'a, 's> {
    s: *mut CAggScan<'s>,
    views: ColumnViews<'a>,
    tid: &'a [u64],
    r: *const CAggRaises,
    off: c_int,
    i: c_int,
}
unsafe extern "C" fn raise_late_row_cb(arg: *const c_void, k: c_int) {
    unsafe {
        let lr = &*arg.cast::<LateRow<'_, '_>>();
        pg_global::result(|| raise_row_impl(&mut *lr.s, k as usize, lr.views, lr.tid, lr.off + lr.i));
    }
}
unsafe fn vec_raising(sr: &CAggScan<'_>, rr: &CAggRaises, addr: usize, i: c_int) -> c_int {
    unsafe {
        for (k, c) in sr.cols.iter().enumerate() {
            if ptr::addr_of!(c.vec).addr() == addr {
                return if col_raises_impl(sr, rr, k as c_int, i) { k as c_int } else { -1 };
            }
        }
        for dv in &*sr.derived {
            if ptr::addr_of!(dv.out_vec).addr() == addr {
                return derived_raising(sr, rr, dv, i);
            }
        }
        -1
    }
}
unsafe fn derived_raising(sr: &CAggScan<'_>, rr: &CAggRaises, dvr: &CAggDerived, i: c_int) -> c_int {
    unsafe {
        let mut k = vec_raising(sr, rr, dvr.src.addr(), i);
        if k < 0
            && let Some(pref) = dvr.prefix.as_ref()
        {
            k = derived_raising(sr, rr, pref, i);
        }
        let ncond = ptr::read_unaligned(dvr.d.add(56).cast::<c_int>());
        for &cv in &dvr.cond[..ncond.clamp(0, 4) as usize] {
            if k >= 0 {
                break;
            }
            k = vec_raising(sr, rr, cv.addr(), i);
        }
        if !dvr.pg.is_null() {
            let nin = ptr::read_unaligned(dvr.pg.add(64).cast::<c_int>());
            for &pv in &dvr.pgin[..nin.clamp(0, 256) as usize] {
                if k >= 0 {
                    break;
                }
                k = vec_raising(sr, rr, pv.addr(), i);
            }
        }
        k
    }
}
#[inline]
unsafe fn slot_raising(sr: &CAggScan<'_>, rr: &CAggRaises, slot: c_int, i: c_int) -> c_int {
    unsafe {
        match usize::try_from(slot).ok().and_then(|slot| sr.fact.get(slot)) {
            Some(&vector) => vec_raising(sr, rr, vector.addr(), i),
            None => -1,
        }
    }
}
unsafe fn conds_raising(
    sr: &CAggScan<'_>,
    rr: &CAggRaises,
    conds: Option<&sift_abi::PgNode>,
    conds2: Option<&sift_abi::PgNode>,
    i: c_int,
) -> Result<c_int, SiftError> {
    unsafe {
        let mut atts = [0i32; 64];
        let n = sflt_pull_var_attnos(
            conds.map_or(ptr::null_mut(), |n| n.as_ptr().cast()),
            conds2.map_or(ptr::null_mut(), |n| n.as_ptr().cast()),
            &mut atts,
        )?;
        let p = &*sr.pipe.map_or(core::ptr::null_mut(), core::ptr::NonNull::as_ptr);
        for &att in &atts[..n.min(atts.len())] {
            let k = slot_raising(sr, rr, p.rslot[(att - 1) as usize], i);
            if k >= 0 {
                return Ok(k);
            }
        }
        Ok(-1)
    }
}
#[inline]
fn col_lazy_jexpr(s: &CAggScan<'_>, k: c_int) -> bool {
    unsafe {
        k >= 0 && s.cols.get(k as usize).is_some_and(|c| c.jmember > 0 && c.member.as_ref().is_some_and(|m| m.length))
    }
}
unsafe extern "C" fn late_any_slot_raising_cb(arg: *const c_void, slot: c_int) -> c_int {
    unsafe {
        let lr = &*arg.cast::<LateRow<'_, '_>>();
        slot_raising(&*lr.s, &*lr.r, slot, lr.i)
    }
}
unsafe extern "C" fn late_make_expr_cb(arg: *const c_void, k: c_int) -> *mut c_void {
    unsafe {
        let lr = &*arg.cast::<LateRow<'_, '_>>();
        let sr = &mut *lr.s;
        if !col_lazy_jexpr(sr, k) {
            return ptr::null_mut();
        }
        let mut out = ptr::null_mut();
        pg_global::result(|| {
            out = member_raise_expr_impl(sr, k as usize, lr.views, lr.tid, lr.off + lr.i)?
                .map_or(ptr::null_mut(), |e| e.as_ptr().cast());
            Ok(())
        });
        out
    }
}
unsafe extern "C" fn raise_late_jexpr_cb(arg: *const c_void, p: *mut CSiftAggPipe, b: *mut CSiftAggPipeBatch) {
    unsafe {
        let lr = &*arg.cast::<LateRow<'_, '_>>();
        let batch_cx = (*lr.s).batch_cx.as_ref().map_or(ptr::null_mut(), |cx| cx.mcxt().as_ptr());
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
struct ScanRaiseCtx<'a> {
    s: *const CAggScan<'a>,
    r: *const CAggRaises,
    i: c_int,
}
unsafe extern "C" fn scan_slot_raising_cb(arg: *mut c_void, slot: c_int) -> c_int {
    unsafe {
        let c = &*arg.cast::<ScanRaiseCtx<'_>>();
        slot_raising(&*c.s, &*c.r, slot, c.i)
    }
}
fn join_derive(s: &CAggScan<'_>, joined: &mut [bool], slot: c_int) {
    unsafe {
        let mut derived = usize::try_from(slot - s.cols.count()).ok().and_then(|k| s.derived.get(k));
        while let Some(dv) = derived {
            if let Some(k) = s.derived.element_offset(dv) {
                joined[k] = true;
            }
            derived = dv.prefix.as_ref();
        }
    }
}
unsafe fn derive_joined(sr: &mut CAggScan<'_>, rr: &CAggRaises, i: c_int) -> Result<(), SiftError> {
    unsafe {
        let (nd, mut none, joined) = {
            let spec = &*sr.spec;
            let x = &*spec.ext;
            let p = &*sr.pipe.map_or(core::ptr::null_mut(), core::ptr::NonNull::as_ptr);
            let mut none: CSiftBatchSel = sift_pg_base::zero::FromZeros::new_zeroed();
            none.n_raw = sr.bs.n_raw;
            let nd = sr.derived.len();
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
            let fvec = spec.filter_vec();
            for &slot in opt_slice(p.arg_slot.add(fvec), spec.nfcols.max(0) as usize) {
                if slot >= 0 {
                    join_derive(sr, &mut joined, slot);
                }
            }
            (nd, none, joined)
        };
        for k in 0..nd {
            let dv = sr.derived.as_mut_ptr().add(k);
            let use_bs = joined[k] && derived_raising(sr, rr, &*dv, i) < 0;
            let bs_ptr = if use_bs { &raw mut sr.bs } else { &raw mut none };
            pg_try(|eb| leaf::preaggregate::agg_derived_eval(dv.cast(), bs_ptr.cast(), eb))?;
        }
        bin_keys_impl(sr, &none)
    }
}
pub(crate) unsafe fn pipe_raise_row_impl(
    sr: &mut CAggScan<'_>,
    views: ColumnViews<'_>,
    tid: &[u64],
    rr: &CAggRaises,
    off: c_int,
    n: c_int,
    i: c_int,
) -> Result<bool, SiftError> {
    unsafe {
        if ((rr.r#where[(i as usize) >> 6] >> ((i as usize) & 63)) & 1) != 0 {
            raise_at_impl(sr, views, tid, rr, off, i)?;
        }
        let (spec, pipe, rows_ptr, fact, ncols) = (
            &*sr.spec,
            sr.pipe.map_or(core::ptr::null_mut(), core::ptr::NonNull::as_ptr).cast::<core::ffi::c_void>(),
            sr.rows.map_or(core::ptr::null_mut(), |h| h.as_ptr()),
            sr.fact.as_ptr().cast_mut(),
            sr.cols.len(),
        );
        let x = &*spec.ext;
        let p = &*pipe.cast::<CSiftAggPipe>();
        if x.series.lo > 0 {
            let lo_e = pg_list_nth(x.kexpr.cast::<sift_abi::PgList>().as_ref(), (x.series.lo - 1) as i32);
            let hi_e = pg_list_nth(x.kexpr.cast::<sift_abi::PgList>().as_ref(), (x.series.hi - 1) as i32);
            let k = conds_raising(
                sr,
                rr,
                lo_e.cast::<sift_abi::PgNode>().as_ref(),
                hi_e.cast::<sift_abi::PgNode>().as_ref(),
                i,
            )?;
            if k >= 0 {
                raise_row_impl(sr, k as usize, views, tid, off + i)?;
                return Ok(false);
            }
        }
        let lr = LateRow { s: ptr::from_mut(sr), views, tid, r: ptr::from_ref(rr), off, i };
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
                    slot_raising(sr, rr, p.fslot[d][j], i)
                } else {
                    let ke = pg_list_nth(x.kexpr.cast::<sift_abi::PgList>().as_ref(), (xd.kx[j] - 1) as i32);
                    conds_raising(sr, rr, ke.cast::<sift_abi::PgNode>().as_ref(), None, i)?
                };
            }
            g.key_col[d] = k + 1;
        }
        for d_idx in 0..((x.ndims.max(0) as usize) + 1) {
            let conds = if d_idx == 0 { x.resid } else { x.on[d_idx - 1].cast() };
            let mut pos = 0u32;
            let mut fcol: c_int = -1;
            for (idx, e) in sift_pg_base::pg::ast::list_iter_ptr::<c_void>(conds.cast()).enumerate() {
                let k = conds_raising(sr, rr, e.cast::<sift_abi::PgNode>().as_ref(), None, i)?;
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
                let k = slot_raising(sr, rr, p.rslot[(att - 1) as usize], i);
                if k < 0 {
                    continue;
                }
                if !col_lazy_jexpr(sr, k) {
                    gcol = k;
                    break;
                }
                lazy_jexpr = true;
            }
        }
        for &ks in opt_slice(p.key_slot, spec.keys.len()) {
            if gcol >= 0 {
                break;
            }
            gcol = slot_raising(sr, rr, ks, i);
        }
        let fvec = spec.filter_vec();
        for (j, &slot) in opt_slice(p.arg_slot, fvec).iter().enumerate() {
            if gcol >= 0 {
                break;
            }
            if sift_agg_vec_fclause(spec, j as c_int) == 0 && slot >= 0 {
                gcol = slot_raising(sr, rr, slot, i);
            }
        }
        if !rows_ptr.is_null() {
            for c in 0..ncols {
                if gcol >= 0 {
                    break;
                }
                if col_raises_impl(sr, rr, c as c_int, i) {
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
            let mut ctx = ScanRaiseCtx { s: ptr::from_ref(sr), r: ptr::from_ref(rr), i };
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
        sr.bs.mask.fill(0);
        sr.bs.mask[(i as usize) >> 6] = 1u64 << ((i as usize) & 63);
        sr.bs.n_active = 1;
        sr.bs.all_active = n == 1;
        sr.bs.has_sel = false;
        let run_res = derive_joined(sr, rr, i).and_then(|()| {
            pg_try(|eb| {
                leaf::preaggregate::agg_pipe_run_gated(
                    pipe.cast(),
                    fact.cast(),
                    (&raw mut sr.bs).cast(),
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
pub(crate) unsafe fn cut_equi_filter_impl(sr: &mut CAggScan<'_>, n: c_int) -> Result<bool, SiftError> {
    unsafe {
        let p = &mut *sr.pipe.map_or(core::ptr::null_mut(), core::ptr::NonNull::as_ptr);
        let spec = &*sr.spec;
        let x = &*spec.ext;
        let nd = if x.elem.semi { p.ndims } else { x.td_after }.max(0) as usize;
        let nu = n.max(0) as usize;
        let fact = sr.fact.get(..sr.cols.len()).unwrap_or_default();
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
            let mut pr =
                CSiftStarProbe { key: [ptr::null(); SIFT_STAR_MAX_KEYS], n: n as u16, active: sr.bs.mask.as_ptr() };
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
            sift_star_apply((&*p.dim[d]).shape.mode, opt_slice(p.r#match, usize::from(pr.n)), &mut sr.bs.mask);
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
