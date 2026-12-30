use super::direct;
use crate::abi::handles::sift_cb_pipe_invoke_sink;
use crate::abi::pg_leaves::check_interrupts;
use crate::abi::spec::{
    CSiftAggPipe, CSiftAggPipeBatch, CSiftAggPipeGate, CSiftAggSpec, SIFT_STAR_MAX_DIMS,
    SIFT_STAR_MAX_KEYS,
};
use crate::abi::vec::CSiftBatchSel;
use crate::common::{pg_alloc_in, pg_base_type, pg_list_len, pg_list_nth, pg_run_void};
use crate::filter::eval::{sift_clause_eval, sift_clause_pred_reach};
use crate::host::{
    pipe_is_pure, pipe_run_host, pipe_run_host_finish, pipe_run_host_unmatched,
    sift_agg_result_vec_type, sift_agg_type_native, sift_agg_vec_fclause, sift_rs_pipe_run_pure,
    sift_series_expand, sift_series_in,
};
use crate::pg::externs::sift_host_pg_mcxt_delete;
use crate::pipe::payload::sift_agg_pipe_pairs_of;
use crate::shared::exec_abi_vec::CSiftVec;
use crate::shared::plan::join_series::CSiftSeriesIn;
use crate::shared::plan::node_pipe::CPipePgArgs;
use crate::views::{PipeView, SelView};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::agg::{SVEC_DATUM, SVEC_I64};
use sift_abi::pg::NUMERICOID;
use sift_agg_vexpr::pipe::{
    PIPE_MAX_DIMS, PIPE_SERIES_DIM, compute_resid_below, compute_slot_layout, mask_any_active,
    pay_vec_type, semi_pass_dim,
};
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::host_result;
use sift_pg_base::zero::FromZeros;
use sift_planner::join::exec::CSiftSeriesCursor;
use sift_vec::{VEC_LEN, VEC_WORDS};
const SIFT_AGG_JOINED_DIM: usize = SIFT_STAR_MAX_DIMS;
use crate::abi::spec::SIFT_AGG_MAX_FCOLS;
#[repr(transparent)]
struct SyncGate(CSiftAggPipeGate);
unsafe impl Sync for SyncGate {}
static NO_GATE: SyncGate = SyncGate(CSiftAggPipeGate {
    reach: ptr::null(),
    reach_arg: ptr::null_mut(),
    raise: ptr::null(),
    raise_jexpr: ptr::null(),
    raise_arg: ptr::null(),
    key_col: [0; SIFT_STAR_MAX_DIMS],
    raise_groups: false,
    groups_col: 0,
    filter_col: ptr::null(),
    first: [0; 1 + SIFT_STAR_MAX_DIMS],
    first_col: [0; 1 + SIFT_STAR_MAX_DIMS],
    late_row: ptr::null_mut(),
    exists_err: ptr::null_mut(),
    exists_stage: 0,
    joined_off: ptr::null(),
    derive_on: ptr::null(),
});
#[repr(C)]
struct PipeSeriesCur {
    r#in: CSiftSeriesIn,
    cur: CSiftSeriesCursor,
    nb: *mut CSiftAggPipeBatch,
}
const _: () = assert!(core::mem::size_of::<PipeSeriesCur>() <= 16 * 8);
pub unsafe fn pipe_series_begin(a: &mut CPipePgArgs) -> Result<(), SiftError> {
    let p = a.pipe.cast::<CSiftAggPipe>();
    unsafe {
        let pr = &mut *p;
        let xs = &(*(*pr.spec).ext).series;
        let b = a.ptr_a.cast::<CSiftAggPipeBatch>();
        let sc = &mut *a.ptr_b.cast::<PipeSeriesCur>();
        if pr.series_b.is_null() {
            pr.series_b = crate::pipe::payload::batch_new(p, 0)?;
        }
        sc.nb = pr.series_b;
        sc.cur = CSiftSeriesCursor::default();
        sc.r#in = sift_series_in(xs.r#type, xs.step, xs.left);
        sc.r#in.lo = direct::key_expr_derive(p, pr.series_lo.cast(), b, (*b).bs)?;
        sc.r#in.hi = direct::key_expr_derive(p, pr.series_hi.cast(), b, (*b).bs)?;
        sc.r#in.active = (*(*b).bs).mask.as_ptr();
        sc.r#in.n = (*(*b).bs).n_raw;
        Ok(())
    }
}
pub unsafe fn pipe_reach_groups(a: &mut CPipePgArgs) -> Result<(), SiftError> {
    let p = a.pipe.cast::<CSiftAggPipe>();
    unsafe { pg_reach_groups_rs(p, a.ptr_a.cast::<CSiftAggPipeBatch>(), a.flag_a) }
}
pub unsafe fn pipe_evaluate_key(a: &mut CPipePgArgs) -> Result<(), SiftError> {
    let p = a.pipe.cast::<CSiftAggPipe>();
    unsafe {
        let b = a.ptr_b.cast::<CSiftAggPipeBatch>();
        a.ptr_c = direct::key_expr_derive(p, a.ptr_a.cast(), b, (*b).bs)?.cast::<c_void>();
        Ok(())
    }
}
pub unsafe fn pipe_free_residuals(a: &mut CPipePgArgs) -> Result<(), SiftError> {
    let p = a.pipe.cast::<CSiftAggPipe>();
    unsafe { direct::resid_free(&mut *p) }
}
pub unsafe fn pipe_series_next(a: &mut CPipePgArgs) -> Result<(), SiftError> {
    let p = a.pipe.cast::<CSiftAggPipe>();
    unsafe {
        {
            let pr = &mut *p;
            let b = a.ptr_a.cast::<CSiftAggPipeBatch>();
            let sc = &mut *a.ptr_b.cast::<PipeSeriesCur>();
            let s = pr.pay_slot[PIPE_SERIES_DIM] as usize;
            let nb = &mut *sc.nb;
            let valid_ptr = nb.valid.add(s * VEC_WORDS);
            let m = sift_series_expand(
                &sc.r#in,
                &mut sc.cur,
                pr.series_row,
                (*nb.data.add(s)).cast::<i64>(),
                valid_ptr,
                VEC_LEN as u32,
            );
            a.ptr_c = ptr::null_mut();
            if m > 0 {
                check_interrupts()?;
                sift_agg_pipe_pairs_of(p, nb, b, pr.nfact, pr.series_row, m);
                *nb.vec.add(s) = CSiftVec {
                    data: (*nb.data.add(s)).cast(),
                    valid: valid_ptr,
                    nan: ptr::null_mut(),
                    sel: ptr::null_mut(),
                    dict: ptr::null(),
                    len: m as u16,
                    dense: true,
                    all_valid: false,
                    r#type: SVEC_I64,
                    scale: 0,
                    typid: 0,
                    typlen: 0,
                    typbyval: false,
                };
                a.ptr_c = sc.nb.cast::<c_void>();
            }
            Ok(())
        }
    }
}
pub unsafe fn pipe_filter_residual_head(a: &mut CPipePgArgs) -> Result<(), SiftError> {
    let p = a.pipe.cast::<CSiftAggPipe>();
    unsafe {
        let b = a.ptr_a.cast::<CSiftAggPipeBatch>();
        let mut reach: CSiftBatchSel = FromZeros::new_zeroed();
        let target = if true && a.flag_a {
            reach.mask = (*(*b).bs).mask;
            reach.n_raw = (*(*b).bs).n_raw;
            &raw mut reach
        } else {
            (*b).bs
        };
        direct::resid_filter(p, b, target, a.i32_a, a.i32_b, true)?;
        let (act, all) = sift_agg_vexpr::pipe::count_active(&(*target).mask, (*target).n_raw);
        (*target).n_active = act;
        (*target).all_active = all;
        (*target).has_sel = false;
        a.u32_a = u32::from(act);
        Ok(())
    }
}
pub unsafe fn pipe_filter_residual(a: &mut CPipePgArgs) -> Result<(), SiftError> {
    let p = a.pipe.cast::<CSiftAggPipe>();
    unsafe {
        let b = a.ptr_a.cast::<CSiftAggPipeBatch>();
        let target = (*b).bs;
        direct::resid_filter(p, b, target, a.i32_a, a.i32_b, false)?;
        let (act, all) = sift_agg_vexpr::pipe::count_active(&(*target).mask, (*target).n_raw);
        (*target).n_active = act;
        (*target).all_active = all;
        (*target).has_sel = false;
        a.u32_a = u32::from(act);
        Ok(())
    }
}
pub unsafe fn pipe_raise_gate(a: &mut CPipePgArgs) -> Result<(), SiftError> {
    let p = a.pipe.cast::<CSiftAggPipe>();
    unsafe { direct::gate_raise(p, a.i32_a) }
}
pub unsafe fn pipe_raise_expression_gate(a: &mut CPipePgArgs) -> Result<(), SiftError> {
    let p = a.pipe.cast::<CSiftAggPipe>();
    unsafe { direct::gate_raise_expression(p, a.ptr_a.cast()) }
}
pub unsafe fn pipe_raise_late_row(a: &mut CPipePgArgs) -> Result<(), SiftError> {
    let p = a.pipe.cast::<CSiftAggPipe>();
    unsafe { direct::gate_raise_late_row(p) }
}
pub unsafe fn pipe_raise_exists(a: &mut CPipePgArgs) -> Result<(), SiftError> {
    let p = a.pipe.cast::<CSiftAggPipe>();
    unsafe { direct::gate_raise_exists(p) }
}
pub unsafe fn pipe_check_filter_raises(a: &mut CPipePgArgs) -> Result<(), SiftError> {
    let p = a.pipe.cast::<CSiftAggPipe>();
    unsafe { pg_check_filter_raises_rs(p, a.ptr_a.cast::<CSiftAggPipeBatch>()) }
}

#[inline]
fn spec_nvec(spec: &CSiftAggSpec) -> usize {
    let calls = unsafe { opt_slice(spec.agg, spec.naggs.max(0) as usize) };
    let extra: usize = calls.iter().map(|c| c.nxcols.max(0) as usize).sum();
    2 * spec.naggs.max(0) as usize + extra + spec.nfcols.max(0) as usize
}
#[inline]
fn spec_fvec(spec: &CSiftAggSpec) -> usize {
    spec_nvec(spec) - spec.nfcols.max(0) as usize
}
#[inline]
pub unsafe fn bind_batch_vecs(p: &mut CSiftAggPipe, b: &mut CSiftAggPipeBatch) {
    unsafe {
        let pv = PipeView::new(p);
        let Some(sp) = pv.spec() else {
            return;
        };
        let nkeys = sp.nkeys.max(0) as usize;
        let key_slots = pv.key_slots();
        let nvec = spec_nvec(sp);
        let arg_slots = pv.arg_slots(nvec);
        let keyvec = opt_slice_mut(p.keyvec, nkeys);
        for (dst, &ks) in keyvec.iter_mut().zip(key_slots) {
            *dst = b.vec.add(ks as usize);
        }
        let argvec = opt_slice_mut(p.argvec, nvec);
        for (dst, &sl) in argvec.iter_mut().zip(arg_slots) {
            *dst = if sl < 0 {
                ptr::null_mut()
            } else {
                b.vec.add(sl as usize)
            };
        }
    }
}
pub unsafe fn pipe_call_sink_rs(p: *mut CSiftAggPipe, b: *mut CSiftAggPipeBatch) {
    unsafe {
        let pr = &mut *p;
        let br = &mut *b;
        bind_batch_vecs(pr, br);
        sift_cb_pipe_invoke_sink(pr.sink, pr.sink_arg, br.bs, pr.keyvec, pr.argvec);
        pr.rows_out += u64::from((*br.bs).n_active);
    }
}
fn init_null_joined_vec(
    p: &CSiftAggPipe,
    b: &mut CSiftAggPipeBatch,
    bs: &CSiftBatchSel,
    j: usize,
    s: usize,
) -> Result<(), SiftError> {
    unsafe {
        let pv = PipeView::new(p);
        let nslots = pv.nslots();
        let joined_s = opt_slice(p.joined, p.njoined.max(0) as usize);
        let restype = direct::key_expr_restype(joined_s[j].cast());
        let valid_ptr = b.valid.add(s * VEC_WORDS);
        opt_slice_mut(valid_ptr, VEC_WORDS).fill(0);
        let data_s = opt_slice(b.data, nslots);
        let vec_s = opt_slice_mut(b.vec, nslots);
        vec_s[s] = CSiftVec {
            data: data_s[s].cast(),
            valid: valid_ptr,
            nan: ptr::null_mut(),
            sel: ptr::null_mut(),
            dict: ptr::null(),
            len: bs.n_raw,
            dense: true,
            all_valid: false,
            r#type: pv.slot_types()[s],
            scale: 0,
            typid: restype,
            typlen: pv.slot_typlens()[s],
            typbyval: pv.slot_typbyvals()[s],
        };
        Ok(())
    }
}
pub unsafe fn pg_check_filter_raises_rs(
    p: *mut CSiftAggPipe,
    b: *mut CSiftAggPipeBatch,
) -> Result<(), SiftError> {
    unsafe {
        let pr = &mut *p;
        let br = &mut *b;
        let pv = PipeView::new(pr);
        let Some(sp) = pv.spec() else {
            return Ok(());
        };
        if sp.nfilters == 0 {
            return Ok(());
        }
        let clauses = direct::clause_bind_all(p)?;
        if clauses.is_null() {
            return Ok(());
        }
        let Some(gate) = pv.gate() else {
            return Ok(());
        };
        let njoined = pr.njoined.max(0) as usize;
        let joined_off = opt_slice(gate.joined_off, njoined);
        let joined_s = opt_slice(pr.joined, njoined);
        let vec_s = opt_slice_mut(br.vec, pv.nslots());
        for j in 0..njoined {
            let off = joined_off.get(j).copied().unwrap_or(false);
            if !off {
                let dst_slot = pr.pay_slot[SIFT_AGG_JOINED_DIM] as usize + j;
                vec_s[dst_slot] = *direct::key_expr_derive(p, joined_s[j].cast(), b, br.bs)?;
            }
        }
        let fvec = spec_fvec(sp);
        let nfcols = (sp.nfcols.max(0) as usize).min(SIFT_AGG_MAX_FCOLS);
        let arg_slots = pv.arg_slots(fvec + nfcols);
        let filter_cols = opt_slice(gate.filter_col, fvec + nfcols);
        let mut fvecs = [ptr::null_mut::<CSiftVec>(); SIFT_AGG_MAX_FCOLS];
        for (i, fv) in fvecs.iter_mut().enumerate().take(nfcols) {
            let sl = arg_slots[fvec + i];
            *fv = if sl >= 0 {
                br.vec.add(sl as usize)
            } else {
                ptr::null_mut()
            };
        }
        let bs = &*br.bs;
        let clauses_s = opt_slice(clauses, sp.nfilters.max(0) as usize);
        let mut bits = [0u64; VEC_WORDS];
        for (f, cl) in clauses_s.iter().enumerate() {
            for idx in 0..(cl.npred.max(0) as usize) {
                let vec_i = cl.pred[idx].vec;
                let col = if vec_i >= 0 && (vec_i as usize) < nfcols {
                    filter_cols[fvec + vec_i as usize]
                } else {
                    -1
                };
                if col < 0 {
                    continue;
                }
                sift_clause_pred_reach(
                    cl,
                    idx as i32,
                    fvecs.as_ptr(),
                    u32::from(bs.n_raw),
                    bs.mask.as_ptr(),
                    bits.as_mut_ptr(),
                );
                if mask_any_active(&bits, &bs.mask, bs.n_raw) {
                    direct::gate_raise(p, col)?;
                }
            }
            for (v, &fcol) in filter_cols.iter().enumerate().take(fvec) {
                if sift_agg_vec_fclause(pr.spec, v as i32) == (f as i32 + 1) && fcol >= 0 {
                    bits = [0u64; VEC_WORDS];
                    sift_clause_eval(
                        cl,
                        fvecs.as_ptr(),
                        u32::from(bs.n_raw),
                        bs.mask.as_ptr(),
                        bits.as_mut_ptr(),
                    );
                    if mask_any_active(&bits, &bs.mask, bs.n_raw) {
                        direct::gate_raise(p, fcol)?;
                    }
                }
            }
        }
        Ok(())
    }
}
pub unsafe fn pg_reach_groups_rs(
    p: *mut CSiftAggPipe,
    b: *mut CSiftAggPipeBatch,
    rowwise: bool,
) -> Result<(), SiftError> {
    unsafe {
        let pr = &mut *p;
        let br = &mut *b;
        let bs = &*br.bs;
        let sel = SelView::new(bs);
        let pv = PipeView::new(pr);
        let nslots = pv.nslots();
        let njoined = pr.njoined.max(0) as usize;
        let joined_off = pv
            .gate()
            .map_or(&[][..], |g| opt_slice(g.joined_off, njoined));
        let joined_s = opt_slice(pr.joined, njoined);
        let jbase = pr.pay_slot[SIFT_AGG_JOINED_DIM] as usize;
        if rowwise {
            let joined_valid = opt_slice_mut(pr.joined_valid, njoined);
            for j in 0..njoined {
                let s = jbase + j;
                let off = joined_off.get(j).copied().unwrap_or(false);
                if off {
                    init_null_joined_vec(pr, br, bs, j, s)?;
                    joined_valid[j] = false;
                } else {
                    direct::derive_row_begin(joined_s[j].cast())?;
                    joined_valid[j] = sel.all_active();
                }
            }
            for r_u in sel.iter_active() {
                let r = r_u as u16;
                for j in 0..njoined {
                    let off = joined_off.get(j).copied().unwrap_or(false);
                    if off {
                        continue;
                    }
                    direct::derive_row_step(p, joined_s[j].cast(), b, &mut joined_valid[j], r)?;
                }
            }
            let vec_s = opt_slice_mut(br.vec, nslots);
            for j in 0..njoined {
                let off = joined_off.get(j).copied().unwrap_or(false);
                if !off {
                    let derived =
                        direct::derive_row_end(joined_s[j].cast(), br.bs, joined_valid[j])?;
                    vec_s[jbase + j] = *derived;
                }
            }
        } else {
            for j in 0..njoined {
                let s = jbase + j;
                let off = joined_off.get(j).copied().unwrap_or(false);
                if off {
                    init_null_joined_vec(pr, br, bs, j, s)?;
                } else {
                    let derived = *direct::key_expr_derive(p, joined_s[j].cast(), b, br.bs)?;
                    opt_slice_mut(br.vec, nslots)[s] = derived;
                }
            }
        }
        bind_batch_vecs(pr, br);
        direct::reach_sink_group(p, b)?;
        pr.rows_out += u64::from(bs.n_active);
        Ok(())
    }
}
pub unsafe extern "C" fn sift_agg_key_expr_new(
    cx: *mut c_void,
    ps: *mut c_void,
    x: *const c_void,
    e: *mut c_void,
) -> *mut c_void {
    let mut out = ptr::null_mut();
    pg_run_void(|| unsafe {
        out = direct::key_expr_new(cx.cast(), ps.cast(), x.cast(), e.cast())?;
        Ok(())
    });
    out.cast()
}
pub unsafe fn sift_agg_key_expr_reset(ke: *mut u8) {
    if ke.is_null() {
        return;
    }
    pg_run_void(|| unsafe { direct::key_expr_reset(ke) });
}
pub unsafe extern "C" fn sift_agg_key_takes_nan(spec: *const CSiftAggSpec, i: c_int) -> bool {
    unsafe {
        let sp = &*spec;
        if sp.rows {
            return true;
        }
        let typid = (*sp.key.add(i as usize)).typid;
        let mut base = 0u32;
        pg_run_void(|| {
            base = pg_base_type(typid)?;
            Ok(())
        });
        base == NUMERICOID
    }
}
pub unsafe fn pipe_new_inner(
    cx: *mut u8,
    spec: *const CSiftAggSpec,
    group: *mut u8,
    rows: *mut u8,
    nfact: c_int,
    ftype: *const u32,
) -> Result<*mut CSiftAggPipe, SiftError> {
    unsafe {
        let p = pg_alloc_in::<CSiftAggPipe>(cx.cast(), 1, 0, true)?;
        let pr = &mut *p;
        let sp = &*spec;
        let x = sp.ext;
        pr.cx = cx.cast();
        pr.spec = spec;
        pr.group = group.cast();
        pr.rows = rows.cast();
        pr.nfact = nfact;
        pr.ndims = if x.is_null() { 0 } else { (*x).ndims };
        pr.njoined = if x.is_null() {
            0
        } else {
            pg_list_len((*x).jexpr.cast())? as i32
        };
        pr.row_jexpr = !x.is_null() && (*x).jexpr_row;
        let ndims = pr.ndims.max(0) as usize;
        let mut dim_npay = [0i32; SIFT_STAR_MAX_DIMS];
        let mut dim_modes = [0i32; SIFT_STAR_MAX_DIMS];
        for d in 0..ndims {
            dim_npay[d] = (*x).dim[d].npay;
            dim_modes[d] = (*x).dim[d].mode as i32;
            pr.nparts[d] = 1;
        }
        let has_series = !x.is_null() && (*x).series.lo > 0;
        let layout = compute_slot_layout(
            nfact,
            has_series,
            &dim_npay[..ndims],
            pr.njoined,
            !x.is_null(),
            !x.is_null() && (*x).elem.semi,
            if x.is_null() { pr.ndims } else { (*x).nmain },
        );
        pr.pay_slot = layout.pay_slot;
        pr.nslots = layout.nslots;
        let stop_dim = layout.stop_dim.max(0) as usize;
        let nslots = pr.nslots.max(1) as usize;
        pr.r#type = pg_alloc_in::<u32>(cx.cast(), nslots, 0, false)?;
        pr.typlen = pg_alloc_in::<i16>(cx.cast(), nslots, 0, true)?;
        pr.typbyval = pg_alloc_in::<bool>(cx.cast(), nslots, 0, true)?;
        let r_type = opt_slice_mut(pr.r#type, nslots);
        let r_typlen = opt_slice_mut(pr.typlen, nslots);
        let r_typbyval = opt_slice_mut(pr.typbyval, nslots);
        if nfact > 0 {
            r_type[..nfact as usize].copy_from_slice(opt_slice(ftype, nfact as usize));
        }
        if has_series {
            r_type[pr.pay_slot[PIPE_SERIES_DIM] as usize] = SVEC_I64;
            let lo_e = pg_list_nth((*x).kexpr.cast(), ((*x).series.lo - 1) as usize)?;
            let hi_e = pg_list_nth((*x).kexpr.cast(), ((*x).series.hi - 1) as usize)?;
            pr.series_lo = direct::key_expr_new(cx, ptr::null_mut(), x, lo_e.cast())?.cast();
            pr.series_hi = direct::key_expr_new(cx, ptr::null_mut(), x, hi_e.cast())?.cast();
            pr.series_row = pg_alloc_in::<u32>(cx.cast(), VEC_LEN, 0, false)?;
        }
        for d in 0..ndims {
            let npay = (*x).dim[d].npay.max(0) as usize;
            for c in 0..npay {
                let typid = (*x).dim[d].ptype[c];
                let s = pr.pay_slot[d] as usize + c;
                let vt = pay_vec_type(
                    sift_agg_type_native(typid),
                    crate::common::agg_class_of_oid(typid) as i32,
                );
                r_type[s] = vt;
                if vt == SVEC_DATUM {
                    let (length, by_value) = direct::type_layout(typid)?;
                    r_typlen[s] = length;
                    r_typbyval[s] = by_value;
                }
            }
        }
        let njoined = pr.njoined.max(0) as usize;
        pr.joined = pg_alloc_in::<*mut crate::pipe::direct::CSiftAggKeyExpr>(
            cx.cast(),
            njoined.max(1),
            0,
            false,
        )?;
        if pr.row_jexpr && njoined > 0 {
            pr.joined_valid = pg_alloc_in::<bool>(cx.cast(), njoined, 0, false)?;
        }
        let joined_s = opt_slice_mut(pr.joined, njoined);
        let mut jexpr_iter = sift_pg_base::pg::ast::list_iter_ptr::<c_void>((*x).jexpr.cast());
        for (j, slot) in joined_s.iter_mut().enumerate() {
            let expr = jexpr_iter.next().unwrap_or(ptr::null_mut());
            let s = pr.pay_slot[SIFT_AGG_JOINED_DIM] as usize + j;
            let ke = if let Some(joined) = direct::joined_key(sp.exec.cast(), j) {
                joined
            } else {
                direct::key_expr_new(cx, ptr::null_mut(), x, expr.cast())?.cast()
            };
            *slot = ke.cast();
            let restype = direct::key_expr_restype(ke);
            let vt = if sift_agg_type_native(restype) {
                sift_agg_result_vec_type(restype)
            } else {
                SVEC_DATUM
            };
            r_type[s] = vt;
            if vt == SVEC_DATUM {
                let (length, by_value) = direct::type_layout(restype)?;
                r_typlen[s] = length;
                r_typbyval[s] = by_value;
            }
        }
        let nkeys = (sp.nkeys.max(0) as usize).max(1);
        let nvec = spec_nvec(sp).max(1);
        pr.key_slot = pg_alloc_in::<c_int>(cx.cast(), nkeys, 0, false)?;
        pr.arg_slot = pg_alloc_in::<c_int>(cx.cast(), nvec, 0, false)?;
        pr.keyvec = pg_alloc_in::<*mut CSiftVec>(cx.cast(), nkeys, 0, false)?;
        pr.argvec = pg_alloc_in::<*mut CSiftVec>(cx.cast(), nvec, 0, false)?;
        let resid = direct::resid_new(cx, x)?;
        pr.resid = resid.cast();
        if !x.is_null() && !(*x).resid.is_null() && stop_dim > 0 {
            let mut cdims = Vec::with_capacity(pg_list_len((*x).resid.cast())?);
            for expr in crate::abi::pg_leaves::list_iter_ptr::<u8>((*x).resid.cast()) {
                cdims.push(direct::resid_cond_dim(x, expr.cast())?);
            }
            let sd = stop_dim.min(PIPE_MAX_DIMS);
            let below = compute_resid_below(sd, &dim_modes[..sd], &cdims);
            pr.resid_below[..sd].copy_from_slice(&below[..sd]);
        }
        for d in 0..stop_dim {
            let nk = (*x).dim[d].nkeys.max(0) as usize;
            for k in 0..nk.min(SIFT_STAR_MAX_KEYS) {
                if (*x).dim[d].kx[k] > 0 {
                    let expr = pg_list_nth((*x).kexpr.cast(), ((*x).dim[d].kx[k] - 1) as usize)?;
                    pr.kexpr[d][k] =
                        direct::key_expr_new(cx, ptr::null_mut(), x, expr.cast())?.cast();
                }
            }
        }
        pr.semi_slot = -1;
        pr.pass_dim = stop_dim as i32;
        pr.gate = &raw const NO_GATE.0;
        pr.r#match = pg_alloc_in::<u32>(cx.cast(), VEC_LEN, 0, false)?;
        pr.fact_idx = pg_alloc_in::<u16>(cx.cast(), VEC_LEN, 0, false)?;
        pr.dim_row = pg_alloc_in::<u32>(cx.cast(), VEC_LEN, 0, false)?;
        Ok(p)
    }
}
pub unsafe extern "C" fn sift_agg_pipe_new(
    cx: *mut c_void,
    spec: *const CSiftAggSpec,
    group: *mut c_void,
    rows: *mut c_void,
    nfact: c_int,
    ftype: *const u32,
) -> *mut CSiftAggPipe {
    let mut out = ptr::null_mut();
    pg_run_void(|| unsafe {
        out = pipe_new_inner(cx.cast(), spec, group.cast(), rows.cast(), nfact, ftype)?;
        Ok(())
    });
    out
}
pub unsafe extern "C" fn sift_agg_pipe_clone(
    cx: *mut c_void,
    p: *const CSiftAggPipe,
    sink: *const c_void,
    sink_arg: *mut c_void,
) -> *mut CSiftAggPipe {
    let mut out = ptr::null_mut();
    pg_run_void(|| unsafe {
        let pr = &*p;
        let c = pipe_new_inner(
            cx.cast(),
            pr.spec,
            ptr::null_mut(),
            ptr::null_mut(),
            pr.nfact,
            pr.r#type,
        )?;
        let cr = &mut *c;
        cr.sink = sink;
        cr.sink_arg = sink_arg;
        cr.dim = pr.dim;
        cr.found = pr.found;
        cr.found_slot = pr.found_slot;
        cr.nparts = pr.nparts;
        cr.part = pr.part;
        cr.fslot = pr.fslot;
        let sp = &*pr.spec;
        let nkeys = (sp.nkeys.max(0) as usize).max(1);
        let nvec = spec_nvec(sp).max(1);
        sift_pg_base::guard::copy_opt(pr.key_slot, cr.key_slot, nkeys);
        sift_pg_base::guard::copy_opt(pr.arg_slot, cr.arg_slot, nvec);
        for l in 0..=cr.ndims {
            let _ = crate::abi::handles::sift_agg_pipe_level_of(c, l);
        }
        out = c;
        Ok(())
    });
    out
}
pub unsafe extern "C" fn sift_agg_pipe_semi(p: *mut CSiftAggPipe, slot: c_int) {
    pg_run_void(|| unsafe {
        let pr = &mut *p;
        let sp = &*pr.spec;
        let x = sp.ext;
        let nmain = if x.is_null() { pr.ndims } else { (*x).nmain };
        let last_mode = if nmain > 0 && !x.is_null() {
            Some((*x).dim[(nmain - 1) as usize].mode as i32)
        } else {
            None
        };
        pr.semi_slot = slot;
        pr.semi_seen = pg_alloc_in::<u64>(pr.cx.cast(), VEC_WORDS, 0, true)?;
        pr.pass_dim = semi_pass_dim(nmain, last_mode, pr.pass_dim);
        Ok(())
    });
}
pub unsafe extern "C" fn sift_agg_pipe_eval_expr(
    p: *mut CSiftAggPipe,
    b: *mut CSiftAggPipeBatch,
    e: *mut c_void,
) {
    pg_run_void(|| unsafe {
        let tmp = direct::tmp_mcxt_new()?;
        let eval_res = (|| {
            let ke = direct::key_expr_new(tmp.cast(), ptr::null_mut(), (*(*p).spec).ext, e.cast())?;
            direct::key_expr_derive(p, ke, b, (*b).bs).map(|_| ())
        })();
        let del_res = host_result!(sift_host_pg_mcxt_delete(tmp));
        eval_res?;
        del_res
    });
}
pub unsafe fn pipe_run_inner(
    p: *mut CSiftAggPipe,
    fact: *const *mut CSiftVec,
    bs: *mut CSiftBatchSel,
) -> Result<(), SiftError> {
    unsafe {
        let pure = pipe_is_pure(&*p, (&raw const NO_GATE.0).cast::<c_void>());
        if pure {
            sift_rs_pipe_run_pure(p, fact.cast::<c_void>(), bs.cast::<c_void>());
            Ok(())
        } else {
            pipe_run_host(p, fact as usize, bs as usize)
        }
    }
}
pub unsafe extern "C" fn sift_agg_pipe_run(
    p: *mut CSiftAggPipe,
    fact: *const *mut CSiftVec,
    bs: *mut CSiftBatchSel,
) {
    unsafe {
        if pipe_is_pure(&*p, (&raw const NO_GATE.0).cast::<c_void>()) {
            sift_rs_pipe_run_pure(p, fact.cast::<c_void>(), bs.cast::<c_void>());
            return;
        }
        pg_run_void(|| pipe_run_host(p, fact as usize, bs as usize));
    }
}
pub unsafe extern "C" fn sift_agg_pipe_unmatched(
    p: *mut CSiftAggPipe,
    d: c_int,
    dim: *const c_void,
) {
    pg_run_void(|| pipe_run_host_unmatched(p, d.max(0) as usize, dim as usize));
}
pub unsafe extern "C" fn sift_agg_pipe_finish(p: *mut CSiftAggPipe) {
    pg_run_void(|| pipe_run_host_finish(p));
}
