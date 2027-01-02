pub use super::direct::sift_agg_key_expr_reset;
use super::direct::{self, CSiftAggKeyExpr};
use crate::abi::pg_leaves::{check_interrupts, fn_ptr};
use crate::abi::spec::{
    CSiftAggPipe, CSiftAggPipeBatch, CSiftAggPipeGate, CSiftAggSpec, SIFT_STAR_MAX_DIMS, SIFT_STAR_MAX_KEYS,
};
use crate::abi::vec::CSiftBatchSel;
use crate::common::{pg_alloc_in, pg_base_type, pg_list_len, pg_list_nth, pg_run_void};
use crate::filter::eval::FilterBatch;
use crate::host::{
    pipe_is_pure, pipe_run_host, pipe_run_host_finish, pipe_run_host_unmatched, sift_agg_result_vec_type,
    sift_agg_type_native, sift_agg_vec_fclause, sift_series_expand, sift_series_in,
};
use crate::pipe::payload::sift_agg_pipe_pairs_of;
use crate::shared::exec_abi_vec::{CSiftVec, CSiftVecParts};
use crate::shared::plan::abi_star::CSiftStarDim;
use crate::shared::plan::join_series::CSiftSeriesIn;
use crate::views::{PipeView, SelView};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::agg::{SVEC_DATUM, SVEC_I64};
use sift_abi::pg::NUMERICOID;
use sift_agg_vexpr::pipe::{
    PIPE_MAX_DIMS, PIPE_SERIES_DIM, compute_resid_below, compute_slot_layout, mask_any_active, pay_vec_type,
    semi_pass_dim,
};
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::borrow::{PgRef, PgRefOpt};
use sift_pg_base::pg::mcxt::host_mcxt_delete;
use sift_pg_base::pg::{McxtOps, McxtRef, PgBox};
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
type Pipe<'a> = PgRef<'a, CSiftAggPipe>;
type Batch<'a> = PgRef<'a, CSiftAggPipeBatch>;
#[derive(Debug)]
pub struct PipeSeriesCur<'a> {
    pipe: Pipe<'a>,
    source: Batch<'a>,
    input: CSiftSeriesIn,
    cur: CSiftSeriesCursor,
    output: Batch<'a>,
}
impl<'a> PipeSeriesCur<'a> {
    pub fn begin(pipe: Pipe<'a>, source: Batch<'a>) -> Result<Self, SiftError> {
        let (p, b) = (pipe.as_ptr(), source.as_ptr());
        unsafe {
            let ext = (*p).spec.as_ref().and_then(|s| s.ext.as_ref());
            let Some(ext) = ext.filter(|_| !(*p).series_lo.is_null() && !(*p).series_hi.is_null()) else {
                return Err(SiftError::invariant("missing series bounds"));
            };
            let xs = &ext.series;
            if (*p).series_b.is_null() {
                (*p).series_b = crate::pipe::payload::batch_new(&*p, 0)?.into_raw();
            }
            let output = PgRef::from_raw((*p).series_b).ok_or_else(|| SiftError::invariant("missing series batch"))?;
            let mut input = sift_series_in(xs.r#type, xs.step, xs.left);
            let vecs = opt_slice((*b).vec, (*p).nslots.max(0) as usize);
            input.lo = (*(*p).series_lo).derive(&(*p).rslot, vecs, &mut *(*b).bs)?;
            input.hi = (*(*p).series_hi).derive(&(*p).rslot, vecs, &mut *(*b).bs)?;
            input.active = (*(*b).bs).mask.as_ptr();
            input.n = (*(*b).bs).n_raw;
            Ok(Self { pipe, source, input, cur: CSiftSeriesCursor::default(), output })
        }
    }
    pub fn next_batch(&mut self) -> Result<Option<Batch<'a>>, SiftError> {
        let (p, b) = (self.pipe.as_ptr(), self.source.as_ptr());
        unsafe {
            let s = (*p).pay_slot[PIPE_SERIES_DIM] as usize;
            let nslots = (*p).nslots.max(0) as usize;
            let nb = &mut *self.output.as_ptr();
            let valid_s = opt_slice_mut(nb.valid.cast::<[u64; VEC_WORDS]>(), nslots);
            let data_s = opt_slice(nb.data, nslots);
            let m = sift_series_expand(
                &self.input,
                &mut self.cur,
                &mut *(*p).series_row.cast(),
                &mut *data_s[s].cast(),
                &mut valid_s[s],
            );
            if m > 0 {
                check_interrupts()?;
                sift_agg_pipe_pairs_of(&*p, nb, &*b, (*p).nfact, opt_slice((*p).series_row, m as usize))?;
                let valid_ptr = opt_slice_mut(nb.valid.cast::<[u64; VEC_WORDS]>(), nslots)[s].as_mut_ptr();
                opt_slice_mut(nb.vec, nslots)[s] = CSiftVec::from_parts(CSiftVecParts {
                    data: opt_slice(nb.data, nslots)[s].cast(),
                    valid: valid_ptr,
                    len: m as u16,
                    dense: true,
                    r#type: SVEC_I64,
                    ..Default::default()
                })?;
                return Ok(Some(self.output));
            }
            Ok(None)
        }
    }
}
pub fn pipe_filter_residual(
    pipe: Pipe<'_>,
    batch: Batch<'_>,
    slot: i32,
    limit: Option<i32>,
    copy: bool,
) -> Result<u16, SiftError> {
    let b = batch.as_ptr();
    unsafe {
        let mut reach: CSiftBatchSel = FromZeros::new_zeroed();
        let target = if copy {
            reach.mask = (*(*b).bs).mask;
            reach.n_raw = (*(*b).bs).n_raw;
            &raw mut reach
        } else {
            (*b).bs
        };
        direct::resid_filter(&*pipe.as_ptr(), &*b, &mut *target, slot, limit.unwrap_or(0), limit.is_some())?;
        let target = &mut *target;
        let (act, all) = sift_agg_vexpr::pipe::count_active(&target.mask, target.n_raw);
        target.n_active = act;
        target.all_active = all;
        target.has_sel = false;
        Ok(act)
    }
}
#[derive(Debug)]
pub enum Gate<'a> {
    Column(i32),
    Expression(Batch<'a>),
    LateRow,
    Exists,
}
pub fn pipe_raise_gate(pipe: Pipe<'_>, gate: Gate<'_>) -> Result<(), SiftError> {
    let p = pipe.as_ptr();
    unsafe {
        match gate {
            Gate::Column(col) => direct::gate_raise(&*p, col),
            Gate::Expression(batch) => direct::gate_raise_expression(&mut *p, Some(batch)),
            Gate::LateRow => direct::gate_raise_error((*p).gate.as_ref().and_then(|g| PgRef::from_raw(g.late_row))),
            Gate::Exists => direct::gate_raise_error((*p).gate.as_ref().and_then(|g| PgRef::from_raw(g.exists_err))),
        }
    }
}
pub fn pipe_evaluate_key<'a>(
    pipe: Pipe<'a>,
    batch: Batch<'a>,
    d: usize,
    k: usize,
) -> Result<Option<PgRef<'a, CSiftVec>>, SiftError> {
    let (p, b) = (pipe.as_ptr(), batch.as_ptr());
    unsafe {
        let key = (*p).kexpr[d][k];
        if key.is_null() {
            return Ok(None);
        }
        let vecs = opt_slice((*b).vec, (*p).nslots.max(0) as usize);
        Ok(PgRef::from_raw((*key.cast::<CSiftAggKeyExpr>()).derive(&(*p).rslot, vecs, &mut *(*b).bs)?))
    }
}
pub fn pipe_free_residuals(pipe: Pipe<'_>) -> Result<(), SiftError> {
    unsafe {
        let p = pipe.as_ptr();
        if let Some(resid) = PgRef::from_raw((*p).resid.cast()) {
            crate::host::sift_agg_resid_free(resid);
        }
        (*p).resid = ptr::null_mut();
    }
    Ok(())
}
#[inline]
pub(crate) fn bind_pipe_vecs<'a>(
    p: &CSiftAggPipe,
    mut resolve: impl FnMut(i32) -> Option<PgRef<'a, CSiftVec>>,
) -> bool {
    unsafe {
        let pv = PipeView::new(p);
        let Some(sp) = pv.spec() else {
            return false;
        };
        let nkeys = sp.keys.len();
        let key_slots = pv.key_slots();
        let nvec = sp.vectors();
        let arg_slots = pv.arg_slots(nvec);
        let keyvec = opt_slice_mut(p.keyvec, nkeys);
        for (dst, &ks) in keyvec.iter_mut().zip(key_slots) {
            *dst = sift_pg_base::pg::borrow::PgRefOpt::as_ptr(resolve(ks));
        }
        let argvec = opt_slice_mut(p.argvec, nvec);
        for (dst, &sl) in argvec.iter_mut().zip(arg_slots) {
            *dst = if sl < 0 { ptr::null_mut() } else { sift_pg_base::pg::borrow::PgRefOpt::as_ptr(resolve(sl)) };
        }
    }
    true
}
#[inline]
pub fn bind_batch_vecs(p: &mut CSiftAggPipe, b: &mut CSiftAggPipeBatch) {
    unsafe {
        let vecs = opt_slice_mut(b.vec, p.nslots.max(0) as usize);
        bind_pipe_vecs(p, |s| vecs.get_mut(s as usize).and_then(|v| PgRef::from_raw(v)));
    }
}
pub fn pipe_call_sink_rs(pr: &mut CSiftAggPipe, br: &mut CSiftAggPipeBatch) {
    unsafe {
        bind_batch_vecs(pr, br);
        let f: unsafe extern "C" fn(*mut c_void, *mut CSiftBatchSel, *const *mut CSiftVec, *const *mut CSiftVec) =
            fn_ptr(pr.sink.cast());
        f(pr.sink_arg, br.bs, pr.keyvec, pr.argvec);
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
        let restype = (*joined_s[j]).restype();
        let valid_s = opt_slice_mut(b.valid.cast::<[u64; VEC_WORDS]>(), nslots);
        valid_s[s].fill(0);
        let data_s = opt_slice(b.data, nslots);
        let vec_s = opt_slice_mut(b.vec, nslots);
        vec_s[s] = CSiftVec::from_parts(CSiftVecParts {
            data: data_s[s].cast(),
            valid: valid_s[s].as_mut_ptr(),
            len: bs.n_raw,
            dense: true,
            r#type: pv.slot_types()[s],
            typid: restype,
            typlen: pv.slot_typlens()[s],
            typbyval: pv.slot_typbyvals()[s],
            ..Default::default()
        })?;
        Ok(())
    }
}
pub fn pipe_check_filter_raises(pipe: Pipe<'_>, batch: Batch<'_>) -> Result<(), SiftError> {
    unsafe { pg_check_filter_raises_rs(&mut *pipe.as_ptr(), &mut *batch.as_ptr()) }
}
pub fn pipe_reach_groups(pipe: Pipe<'_>, batch: Batch<'_>, rowwise: bool) -> Result<(), SiftError> {
    unsafe { pg_reach_groups_rs(&mut *pipe.as_ptr(), &mut *batch.as_ptr(), rowwise) }
}
fn pg_check_filter_raises_rs(p: &mut CSiftAggPipe, b: &mut CSiftAggPipeBatch) -> Result<(), SiftError> {
    unsafe {
        let Some(sp) = p.spec.as_ref() else {
            return Ok(());
        };
        if sp.nfilters == 0 {
            return Ok(());
        }
        if p.group.is_null() && p.fclause.is_null() {
            p.fclause = crate::group::filter_derive::bind_filters(
                p.cx,
                p.spec,
                "the FILTER clause of the aggregate pipe is not compiled",
            )?
            .cast();
        }
        let clauses: *const crate::filter::eval::CSiftClause =
            match p.group.cast::<crate::group::abi::CSiftAggGroup>().as_ref() {
                Some(group) => group.clause.cast(),
                None => p.fclause.cast(),
            };
        if clauses.is_null() {
            return Ok(());
        }
        let Some(gate) = p.gate.as_ref() else {
            return Ok(());
        };
        let njoined = p.njoined.max(0) as usize;
        let joined_off = opt_slice(gate.joined_off, njoined);
        let joined_s = opt_slice(p.joined, njoined);
        let jbase = p.pay_slot[SIFT_AGG_JOINED_DIM] as usize;
        let nslots = p.nslots.max(0) as usize;
        for j in 0..njoined {
            let off = joined_off.get(j).copied().unwrap_or(false);
            if !off {
                let dst_slot = jbase + j;
                let vecs = opt_slice(b.vec, nslots);
                let derived = *(*joined_s[j]).derive(&p.rslot, vecs, &mut *b.bs)?;
                opt_slice_mut(b.vec, nslots)[dst_slot] = derived;
            }
        }
        let fvec = sp.filter_vec();
        let nfcols = (sp.nfcols.max(0) as usize).min(SIFT_AGG_MAX_FCOLS);
        let arg_slots = opt_slice(p.arg_slot, fvec + nfcols);
        let filter_cols = opt_slice(gate.filter_col, fvec + nfcols);
        let vecs_mut = opt_slice_mut(b.vec, nslots);
        let mut fvecs = [ptr::null_mut::<CSiftVec>(); SIFT_AGG_MAX_FCOLS];
        for (i, fv) in fvecs.iter_mut().enumerate().take(nfcols) {
            let sl = arg_slots[fvec + i];
            *fv = if sl >= 0 { &raw mut vecs_mut[sl as usize] } else { ptr::null_mut() };
        }
        let bs = &*b.bs;
        let clauses_s = opt_slice(clauses, sp.nfilters.max(0) as usize);
        let filters = FilterBatch::new(clauses_s, &fvecs[..nfcols], bs);
        for (f, clause) in filters.clauses().enumerate() {
            for (idx, vec_i) in clause.inputs() {
                let col = if vec_i >= 0 && (vec_i as usize) < nfcols { filter_cols[fvec + vec_i as usize] } else { -1 };
                if col < 0 {
                    continue;
                }
                let bits = clause.reach(idx)?;
                if mask_any_active(&bits, &bs.mask, bs.n_raw) {
                    direct::gate_raise(p, col)?;
                }
            }
            for (v, &fcol) in filter_cols.iter().enumerate().take(fvec) {
                if sift_agg_vec_fclause(p.spec, v as i32) == (f as i32 + 1) && fcol >= 0 {
                    let bits = clause.matches()?;
                    if mask_any_active(&bits, &bs.mask, bs.n_raw) {
                        direct::gate_raise(p, fcol)?;
                    }
                }
            }
        }
        Ok(())
    }
}
fn pg_reach_groups_rs(p: &mut CSiftAggPipe, b: &mut CSiftAggPipeBatch, rowwise: bool) -> Result<(), SiftError> {
    unsafe {
        let bs_n_active = (*b.bs).n_active;
        let sel = SelView::new(&*b.bs);
        let njoined = p.njoined.max(0) as usize;
        let joined_off = p.gate.as_ref().map_or(&[][..], |g| opt_slice(g.joined_off, njoined));
        let joined_s = opt_slice(p.joined, njoined);
        let jbase = p.pay_slot[SIFT_AGG_JOINED_DIM] as usize;
        let nslots = p.nslots.max(0) as usize;
        if rowwise {
            let jvalid = opt_slice_mut(p.joined_valid, njoined);
            for j in 0..njoined {
                let s = jbase + j;
                let off = joined_off.get(j).copied().unwrap_or(false);
                if off {
                    init_null_joined_vec(p, b, &*b.bs, j, s)?;
                    jvalid[j] = false;
                } else {
                    (*joined_s[j]).derive_row_begin()?;
                    jvalid[j] = sel.all_active();
                }
            }
            let vecs = opt_slice(b.vec, nslots);
            for r_u in sel.iter_active() {
                let r = r_u as u16;
                for j in 0..njoined {
                    let off = joined_off.get(j).copied().unwrap_or(false);
                    if off {
                        continue;
                    }
                    (*joined_s[j]).derive_row_step(&p.rslot, vecs, &mut jvalid[j], r)?;
                }
            }
            for j in 0..njoined {
                let off = joined_off.get(j).copied().unwrap_or(false);
                if !off {
                    let derived = *(*joined_s[j]).derive_row_end(&mut *b.bs, jvalid[j])?;
                    opt_slice_mut(b.vec, nslots)[jbase + j] = derived;
                }
            }
        } else {
            for j in 0..njoined {
                let s = jbase + j;
                let off = joined_off.get(j).copied().unwrap_or(false);
                if off {
                    init_null_joined_vec(p, b, &*b.bs, j, s)?;
                } else {
                    let vecs = opt_slice(b.vec, nslots);
                    let derived = *(*joined_s[j]).derive(&p.rslot, vecs, &mut *b.bs)?;
                    opt_slice_mut(b.vec, nslots)[s] = derived;
                }
            }
        }
        bind_batch_vecs(p, b);
        direct::reach_sink_group(p, b)?;
        p.rows_out += u64::from(bs_n_active);
        Ok(())
    }
}
pub extern "C" fn sift_agg_key_expr_new(
    cx: Option<McxtRef<'_>>,
    ps: Option<PgRef<'_, c_void>>,
    x: Option<&crate::abi::spec::CSiftAggExt>,
    e: Option<PgRef<'_, c_void>>,
) -> *mut c_void {
    let mut out = ptr::null_mut();
    pg_run_void(|| unsafe {
        let ext = x.ok_or_else(|| SiftError::invariant("missing ext"))?;
        let expr = e.ok_or_else(|| SiftError::invariant("missing key expr"))?;
        let cx = cx.unwrap_or_else(|| McxtRef::from_raw(ptr::null_mut()));
        out = CSiftAggKeyExpr::new(
            cx,
            PgRef::from_raw(ps.as_ptr().cast()),
            ext,
            PgRef::from_raw(expr.as_ptr().cast()).ok_or_else(|| SiftError::invariant("missing key expr"))?,
        )?
        .as_ptr();
        Ok(())
    });
    out.cast()
}
pub unsafe extern "C" fn sift_agg_key_takes_nan(spec: *const CSiftAggSpec, i: c_int) -> bool {
    unsafe {
        let sp = &*spec;
        if sp.rows {
            return true;
        }
        let mut base = 0u32;
        pg_run_void(|| {
            base = pg_base_type(sp.keys[i as usize].typid)?;
            Ok(())
        });
        base == NUMERICOID
    }
}
pub fn pipe_new_inner<'a>(
    cx: McxtRef<'a>,
    spec: &CSiftAggSpec,
    group: Option<PgRef<'_, crate::group::abi::CSiftAggGroup>>,
    rows: Option<PgRef<'_, crate::topn::rows::CSiftAggRows>>,
    ftype: &[u32],
) -> Result<PgBox<'a, CSiftAggPipe>, SiftError> {
    unsafe {
        let cx_p = cx.as_ptr();
        let nfact = ftype.len() as c_int;
        let mut pipe = cx.boxed(CSiftAggPipe::new_zeroed())?;
        let pr = &mut *pipe;
        let x_opt = spec.ext.as_ref();
        pr.cx = cx_p;
        pr.spec = ptr::from_ref(spec);
        pr.group = group.map_or(ptr::null_mut(), |g| g.as_ptr().cast());
        pr.rows = rows.map_or(ptr::null_mut(), |r| r.as_ptr().cast());
        pr.nfact = nfact;
        pr.ndims = x_opt.map_or(0, |x| x.ndims);
        pr.njoined = match x_opt {
            Some(x) => pg_list_len(x.jexpr.cast())? as i32,
            None => 0,
        };
        pr.row_jexpr = x_opt.is_some_and(|x| x.jexpr_row);
        let ndims = pr.ndims.max(0) as usize;
        let mut dim_npay = [0i32; SIFT_STAR_MAX_DIMS];
        let mut dim_modes = [0i32; SIFT_STAR_MAX_DIMS];
        if let Some(x) = x_opt {
            for d in 0..ndims {
                dim_npay[d] = x.dim[d].npay;
                dim_modes[d] = x.dim[d].mode as i32;
                pr.nparts[d] = 1;
            }
        }
        let has_series = x_opt.is_some_and(|x| x.series.lo > 0);
        let layout = compute_slot_layout(
            nfact,
            has_series,
            &dim_npay[..ndims],
            pr.njoined,
            x_opt.is_some(),
            x_opt.is_some_and(|x| x.elem.semi),
            x_opt.map_or(pr.ndims, |x| x.nmain),
        );
        pr.pay_slot = layout.pay_slot;
        pr.nslots = layout.nslots;
        let stop_dim = layout.stop_dim.max(0) as usize;
        let nslots = pr.nslots.max(1) as usize;
        pr.r#type = pg_alloc_in::<u32>(cx_p, nslots, 0, false)?;
        pr.typlen = pg_alloc_in::<i16>(cx_p, nslots, 0, true)?;
        pr.typbyval = pg_alloc_in::<bool>(cx_p, nslots, 0, true)?;
        let r_type = opt_slice_mut(pr.r#type, nslots);
        let r_typlen = opt_slice_mut(pr.typlen, nslots);
        let r_typbyval = opt_slice_mut(pr.typbyval, nslots);
        if !ftype.is_empty() {
            r_type[..ftype.len()].copy_from_slice(ftype);
        }
        if let Some(x) = x_opt {
            if has_series {
                r_type[pr.pay_slot[PIPE_SERIES_DIM] as usize] = SVEC_I64;
                let lo_e = PgRef::from_raw(pg_list_nth(x.kexpr.cast(), (x.series.lo - 1) as usize)?.cast())
                    .ok_or_else(|| SiftError::invariant("missing series lo expr"))?;
                let hi_e = PgRef::from_raw(pg_list_nth(x.kexpr.cast(), (x.series.hi - 1) as usize)?.cast())
                    .ok_or_else(|| SiftError::invariant("missing series hi expr"))?;
                pr.series_lo = CSiftAggKeyExpr::new(cx, None, x, lo_e)?.as_ptr();
                pr.series_hi = CSiftAggKeyExpr::new(cx, None, x, hi_e)?.as_ptr();
                pr.series_row = pg_alloc_in::<u32>(cx_p, VEC_LEN, 0, false)?;
            }
            for d in 0..ndims {
                let npay = x.dim[d].npay.max(0) as usize;
                for c in 0..npay {
                    let typid = x.dim[d].ptype[c];
                    let s = pr.pay_slot[d] as usize + c;
                    let vt = pay_vec_type(sift_agg_type_native(typid), crate::common::agg_class_of_oid(typid) as i32);
                    r_type[s] = vt;
                    if vt == SVEC_DATUM {
                        let (length, by_value) = direct::type_layout(typid)?;
                        r_typlen[s] = length;
                        r_typbyval[s] = by_value;
                    }
                }
            }
        }
        let njoined = pr.njoined.max(0) as usize;
        pr.joined = pg_alloc_in::<*mut CSiftAggKeyExpr>(cx_p, njoined.max(1), 0, false)?;
        if pr.row_jexpr && njoined > 0 {
            pr.joined_valid = pg_alloc_in::<bool>(cx_p, njoined, 0, false)?;
        }
        if let Some(x) = x_opt {
            let joined_s = opt_slice_mut(pr.joined, njoined);
            let mut jexpr_iter = sift_pg_base::pg::ast::list_iter_ptr::<c_void>(x.jexpr.cast());
            let exec_ref = spec.exec.cast::<crate::shared::plan::node_exec::CSiftAggExec>().as_ref();
            for (j, slot) in joined_s.iter_mut().enumerate() {
                let expr = jexpr_iter.next().unwrap_or(ptr::null_mut());
                let s = pr.pay_slot[SIFT_AGG_JOINED_DIM] as usize + j;
                let ke = if let Some(joined) = exec_ref.and_then(|ex| direct::joined_key(ex, j)) {
                    joined
                } else {
                    let expr_ref =
                        PgRef::from_raw(expr.cast()).ok_or_else(|| SiftError::invariant("missing joined expr"))?;
                    CSiftAggKeyExpr::new(cx, None, x, expr_ref)?
                };
                *slot = ke.as_ptr();
                let restype = (*ke.as_ptr()).restype();
                let vt = if sift_agg_type_native(restype) { sift_agg_result_vec_type(restype) } else { SVEC_DATUM };
                r_type[s] = vt;
                if vt == SVEC_DATUM {
                    let (length, by_value) = direct::type_layout(restype)?;
                    r_typlen[s] = length;
                    r_typbyval[s] = by_value;
                }
            }
        }
        let nkeys = spec.keys.len().max(1);
        let nvec = spec.vectors().max(1);
        pr.key_slot = pg_alloc_in::<c_int>(cx_p, nkeys, 0, false)?;
        pr.arg_slot = pg_alloc_in::<c_int>(cx_p, nvec, 0, false)?;
        pr.keyvec = pg_alloc_in::<*mut CSiftVec>(cx_p, nkeys, 0, false)?;
        pr.argvec = pg_alloc_in::<*mut CSiftVec>(cx_p, nvec, 0, false)?;
        if let Some(x) = spec.ext.as_ref() {
            pr.resid = crate::abi::pg_leaves::c_try(|| crate::host::sift_agg_resid_new(cx, x))?
                .map_or(ptr::null_mut(), |r| r.as_ptr().cast());
        }
        if let Some(x) = x_opt {
            if !x.resid.is_null() && stop_dim > 0 {
                let mut cdims = Vec::with_capacity(pg_list_len(x.resid.cast())?);
                for expr in crate::abi::pg_leaves::list_iter_ptr::<c_void>(x.resid.cast()) {
                    let Some(expr_ref) = PgRef::from_raw(expr.cast()) else { continue };
                    cdims.push(direct::resid_cond_dim(x, expr_ref)?);
                }
                let sd = stop_dim.min(PIPE_MAX_DIMS);
                let below = compute_resid_below(sd, &dim_modes[..sd], &cdims);
                pr.resid_below[..sd].copy_from_slice(&below[..sd]);
            }
            for d in 0..stop_dim {
                let nk = x.dim[d].nkeys.max(0) as usize;
                for k in 0..nk.min(SIFT_STAR_MAX_KEYS) {
                    if x.dim[d].kx[k] > 0 {
                        let expr = PgRef::from_raw(pg_list_nth(x.kexpr.cast(), (x.dim[d].kx[k] - 1) as usize)?.cast())
                            .ok_or_else(|| SiftError::invariant("missing kexpr"))?;
                        pr.kexpr[d][k] = CSiftAggKeyExpr::new(cx, None, x, expr)?.as_ptr();
                    }
                }
            }
        }
        pr.semi_slot = -1;
        pr.pass_dim = stop_dim as i32;
        pr.gate = &raw const NO_GATE.0;
        pr.r#match = pg_alloc_in::<u32>(cx_p, VEC_LEN, 0, false)?;
        pr.fact_idx = pg_alloc_in::<u16>(cx_p, VEC_LEN, 0, false)?;
        pr.dim_row = pg_alloc_in::<u32>(cx_p, VEC_LEN, 0, false)?;
        Ok(pipe)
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
        let sp = spec.as_ref().ok_or_else(|| SiftError::invariant("missing pipe spec"))?;
        let ftypes = opt_slice(ftype, nfact.max(0) as usize);
        out = pipe_new_inner(
            McxtRef::from_raw(cx.cast()),
            sp,
            PgRef::from_raw(group.cast()),
            PgRef::from_raw(rows.cast()),
            ftypes,
        )?
        .into_raw();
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
        let sp = &*pr.spec;
        let ftypes = opt_slice(pr.r#type, pr.nfact.max(0) as usize);
        let mut cr = pipe_new_inner(McxtRef::from_raw(cx.cast()), sp, None, None, ftypes)?;
        cr.sink = sink;
        cr.sink_arg = sink_arg;
        cr.dim = pr.dim;
        cr.found = pr.found;
        cr.found_slot = pr.found_slot;
        cr.nparts = pr.nparts;
        cr.part = pr.part;
        cr.fslot = pr.fslot;
        let nkeys = sp.keys.len().max(1);
        let nvec = sp.vectors().max(1);
        sift_pg_base::guard::copy_opt(pr.key_slot, cr.key_slot, nkeys);
        sift_pg_base::guard::copy_opt(pr.arg_slot, cr.arg_slot, nvec);
        for l in 0..=cr.ndims {
            crate::pipe::payload::sift_rs_agg_pipe_level_of(&mut cr, l)?;
        }
        out = cr.into_raw();
        Ok(())
    });
    out
}
/// Makes the last key of a pipe a semi-join key, whose groups count once.
pub fn sift_agg_pipe_semi(pr: &mut CSiftAggPipe, slot: c_int) -> Result<(), SiftError> {
    unsafe {
        let sp = &*pr.spec;
        let x = sp.ext;
        let nmain = if x.is_null() { pr.ndims } else { (*x).nmain };
        let last_mode = if nmain > 0 && !x.is_null() { Some((*x).dim[(nmain - 1) as usize].mode as i32) } else { None };
        pr.semi_slot = slot;
        pr.semi_seen = pg_alloc_in::<u64>(pr.cx.cast(), VEC_WORDS, 0, true)?;
        pr.pass_dim = semi_pass_dim(nmain, last_mode, pr.pass_dim);
        Ok(())
    }
}
pub extern "C" fn sift_agg_pipe_eval_expr(
    p: Option<&CSiftAggPipe>,
    b: Option<&CSiftAggPipeBatch>,
    e: Option<PgRef<'_, c_void>>,
) {
    pg_run_void(|| unsafe {
        let pr = p.ok_or_else(|| SiftError::invariant("missing pipe"))?;
        let br = b.ok_or_else(|| SiftError::invariant("missing pipe batch"))?;
        let tmp = sift_pg_base::pg::mcxt::mcxt_create_small_here(c"sift late jexpr")?;
        let eval_res = (|| {
            let ext = (*pr.spec).ext.as_ref().ok_or_else(|| SiftError::invariant("missing ext"))?;
            let expr = PgRef::from_raw(e.as_ptr().cast()).ok_or_else(|| SiftError::invariant("missing expr"))?;
            let ke = CSiftAggKeyExpr::new(McxtRef::from_raw(tmp), None, ext, expr)?;
            let vecs = opt_slice(br.vec, pr.nslots.max(0) as usize);
            (*ke.as_ptr()).derive(&pr.rslot, vecs, &mut *br.bs).map(|_| ())
        })();
        let del_res = host_mcxt_delete(tmp);
        eval_res?;
        del_res
    });
}
#[derive(Clone, Copy, Debug)]
pub struct PipeInput<'a> {
    pub pipe: PgRef<'a, CSiftAggPipe>,
    pub fact: &'a [Option<PgRef<'a, CSiftVec>>],
    pub selection: PgRef<'a, CSiftBatchSel>,
}
impl<'a> PipeInput<'a> {
    /// # Safety
    /// The live pipe, its nfact readable vector slots and writable selection belong to this run.
    pub unsafe fn from_raw(
        p: *mut CSiftAggPipe,
        fact: *const *mut CSiftVec,
        bs: *mut CSiftBatchSel,
    ) -> Result<Self, SiftError> {
        unsafe {
            let pipe = PgRef::from_raw(p).ok_or_else(|| SiftError::invariant("missing pipe"))?;
            let selection = PgRef::from_raw(bs).ok_or_else(|| SiftError::invariant("missing pipe selection"))?;
            let fact = opt_slice(fact.cast::<Option<PgRef<'a, CSiftVec>>>(), (*p).nfact.max(0) as usize);
            Ok(Self { pipe, fact, selection })
        }
    }
}
pub(crate) fn pipe_run_inner(
    p: &mut CSiftAggPipe,
    fact: &[Option<PgRef<'_, CSiftVec>>],
    bs: &mut CSiftBatchSel,
) -> Result<(), SiftError> {
    unsafe {
        let input = PipeInput {
            pipe: PgRef::from_raw(p).ok_or_else(|| SiftError::invariant("missing pipe"))?,
            fact,
            selection: PgRef::from_raw(bs).ok_or_else(|| SiftError::invariant("missing pipe selection"))?,
        };
        let pure = pipe_is_pure(input.pipe, ptr::eq(p.gate, &raw const NO_GATE.0));
        pipe_run_host(input, pure)
    }
}
pub unsafe extern "C" fn sift_agg_pipe_run(p: *mut CSiftAggPipe, fact: *const *mut CSiftVec, bs: *mut CSiftBatchSel) {
    unsafe {
        let input = PipeInput::from_raw(p, fact, bs);
        if let Ok(input) = &input
            && pipe_is_pure(input.pipe, ptr::eq((*p).gate, &raw const NO_GATE.0))
        {
            if let Err(err) = pipe_run_host(*input, true) {
                pg_run_void(|| Err(err));
            }
            return;
        }
        pg_run_void(|| pipe_run_host(input?, false));
    }
}
pub unsafe extern "C" fn sift_agg_pipe_unmatched(p: *mut CSiftAggPipe, d: c_int, dim: *const c_void) {
    pg_run_void(|| unsafe {
        let pipe = PgRef::from_raw(p).ok_or_else(|| SiftError::invariant("missing pipe"))?;
        let dim = PgRef::from_raw(dim.cast::<CSiftStarDim>())
            .ok_or_else(|| SiftError::invariant("missing unmatched dimension"))?;
        pipe_run_host_unmatched(pipe, d.max(0) as usize, dim)
    });
}
pub unsafe extern "C" fn sift_agg_pipe_finish(p: *mut CSiftAggPipe) {
    pg_run_void(|| {
        let pipe = unsafe { PgRef::from_raw(p) }.ok_or_else(|| SiftError::invariant("missing pipe"))?;
        pipe_run_host_finish(pipe)
    });
}
