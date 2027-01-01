use crate::hooks::{eval_keep_cmps, sift_clause_eval, sift_gather_width};
use crate::plan::abi::unnest::{
    BOOLEAN_EQUAL_OPERATOR, CSiftAggPgIn, OR_EXPR, SIFT_AGG_ELEM_VATT, SIFT_AGG_MAX_COLS, SIFT_AGG_XFLAG_VATT, SPK_STR,
    batch_sel_zero, sift_vec_zero,
};
use crate::plan::common::{pg_call, pg_call_ret};
use crate::plan::consts::SPO_EQ;
use crate::plan::unnest::cursor::{CSiftUnnestIn, sift_unnest_any, sift_unnest_elem_mask};
use crate::plan::unnest::elements_quals::unnest_elem_clause_exec_inner;
use crate::plan::unnest::host::{
    UNNEST_TAG_CONST as TAG_CONST, UNNEST_TAG_LIST as TAG_LIST, UNNEST_TAG_OPEXPR as TAG_OPEXPR,
    UNNEST_TAG_VAR as TAG_VAR, lappend, list_first, list_len, list_make1, list_nth, make_bool_expr, node_inspect,
    requests,
};
use crate::plan::unnest::host_plan::{pgexpr_eval, pgexpr_info, pgexpr_open, throw_errdata};
use crate::plan::unnest::test_dim_exec::{DimTestRes, dim_test_bind_inner, dim_test_eval_inner, dim_test_open_inner};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::agg::SIFT_VEC_WORDS;
use sift_abi::ffi::CSiftArrayLayout;
use sift_abi::handles::{SiftColPred, SiftColValue};
use sift_abi::pg::FIRST_NORMAL_OID;
use sift_abi::{PgList, PgNode};
use sift_agg_exec::unnest::test::{RowTestsScratch, find_first_pass_or_late_err, init_chunk_mask, rebase_offsets};
use sift_pg_base::pg::borrow::PgListRef;
use sift_pg_base::pg::borrow::PgRef;

use sift_host::SiftError;
use sift_pg_agg_abi::agg::{
    CSiftAggExt, CSiftAggSpec, CSiftAggXElem, SIFT_AGG_MAX_FCOLS, SIFT_AGG_RESID_COLS, SIFT_AGG_XCMPS,
    SIFT_AGG_XELEM_COLS, SIFT_AGG_XTESTS, SIFT_STAR_MAX_DIMS, SIFT_STAR_MAX_KEYS,
};
use sift_pg_agg_abi::core_expr_str::CSiftAggCol;
use sift_pg_agg_abi::core_filter_eval::{CSiftClause, CSiftPred};
use sift_pg_agg_abi::exec_unnest_test::CSiftAggStreamIn;
use sift_pg_agg_abi::vector::{CSiftVec, CSiftVecParts};
use sift_pg_base::pg::{McxtOps, McxtRef, PgOwned};
use sift_pg_base::zero::FromZeros;
use sift_pg_sys::pg::OpExpr;
use sift_vec::VEC_LEN;

#[derive(Debug)]
struct ElemStep {
    clause: CSiftClause,
    ecol: [c_int; SIFT_AGG_MAX_FCOLS],
    nvec: c_int,
    pg: *mut PgNode,
    pcol: [c_int; SIFT_AGG_MAX_COLS],
}

#[derive(Debug)]
pub struct SiftAggElemEval {
    steps: Vec<ElemStep>,
    has_pg: bool,
    active: Vec<u64>,
}
impl SiftAggElemEval {
    fn cols(&self) -> Result<u64, SiftError> {
        let mut cols = 0u64;
        for st in &self.steps {
            if st.pg.is_null() {
                for v in 0..st.nvec as usize {
                    cols |= 1u64 << (st.ecol[v] as u32);
                }
            } else {
                let (nin, _, _) = pgexpr_info(st.pg, ptr::null_mut(), 0)?;
                for i in 0..nin as usize {
                    cols |= 1u64 << (st.pcol[i] as u32);
                }
            }
        }
        Ok(cols)
    }

    fn where_eq_str(&self, col: c_int) -> Option<(*const c_char, u32)> {
        if self.steps.len() != 1 {
            return None;
        }
        let st = &self.steps[0];
        if !st.pg.is_null() || st.clause.npred != 1 {
            return None;
        }
        let pr = &st.clause.pred[0];
        if pr.op != SPO_EQ || pr.kind != SPK_STR || st.ecol[pr.vec as usize] != col {
            return None;
        }
        Some((pr.s.bytes.cast(), pr.s.len))
    }

    unsafe fn eval(
        &mut self,
        ev: *const CSiftVec,
        mut lo: u32,
        mut hi: u32,
        rows: *const CSiftUnnestIn,
        keep: *mut u64,
    ) -> Result<(), SiftError> {
        // SAFETY: caller provides valid `ev`, optional `rows`, and writable `keep` bitmask.
        unsafe {
            let mut active = None;
            let limit = rows.as_ref().map(|rows| {
                let lay = &*rows.lay;
                let n = lay.n_parents as usize;
                let offsets = crate::guard::opt_slice(lay.offsets, n + 1);
                lo = lo.max(offsets[0]);
                hi = hi.min(offsets[n]);
                offsets[n]
            });
            if lo >= hi {
                return Ok(());
            }
            if self.has_pg
                && let Some(limit) = limit
            {
                let need = (limit / 64 + 1) as usize;
                if need > self.active.len() {
                    let ncap = need.max(2 * self.active.len());
                    self.active.resize(ncap, 0);
                }
                let mut input = *rows;
                input.elem_mask = ptr::null();
                let (mut first, mut last) = (0u32, 0u32);
                let _ = sift_unnest_elem_mask(&input, self.active.as_mut_ptr(), &mut first, &mut last);
                active = Some(self.active.as_slice());
            }
            if keep.is_null() {
                return Ok(());
            }
            let keep = crate::guard::opt_slice_mut(keep, hi.div_ceil(64) as usize);
            for at in (lo - lo % 64..hi).step_by(VEC_LEN) {
                let mut chunk = [0; SIFT_VEC_WORDS];
                let (cnt, words) = init_chunk_mask(lo, hi, at, active, &mut chunk);
                let chunk = &mut chunk[..words as usize];
                for step in &self.steps {
                    step.eval(ev, at, cnt, chunk)?;
                }
                let base = (at / 64) as usize;
                keep[base..base + chunk.len()].copy_from_slice(chunk);
            }
            Ok(())
        }
    }
}

#[derive(Debug)]
pub struct SiftAggRowTests {
    cx: *mut sift_abi::HostMemCtx,
    x: *const CSiftAggExt,
    star: *const c_void,
    rcol_slot: [c_int; SIFT_AGG_RESID_COLS],
    main_key_slot: [[c_int; SIFT_STAR_MAX_KEYS]; SIFT_STAR_MAX_DIMS],
    ee: [Vec<Option<SiftAggElemEval>>; SIFT_AGG_XTESTS],
    ors: [Vec<Option<SiftAggElemEval>>; SIFT_AGG_XTESTS],
    dim_res: [Option<DimTestRes>; SIFT_AGG_XTESTS],
    scratch: Box<RowTestsScratch>,
}

pub fn unnest_or_arms_inner(arms: *mut PgList) -> Result<*mut PgNode, SiftError> {
    if list_len(arms.cast_const().cast())? == 1 {
        list_first(arms.cast_const().cast())
    } else {
        make_bool_expr(OR_EXPR, arms.cast(), -1)
    }
}

fn elem_eval_open_exec(
    cx: McxtRef<'_>,
    quals: PgListRef<'_, sift_pg_sys::pg::Node>,
    params: Option<PgRef<'_, sift_pg_sys::pg::ParamListInfoData>>,
    estate: Option<PgRef<'_, sift_abi::PgExecutorState>>,
) -> Result<SiftAggElemEval, SiftError> {
    let quals_iter = crate::plan::unnest::host::list_ptrs(quals.as_ptr().cast());
    let mut steps = Vec::with_capacity(quals_iter.len());
    let mut has_pg = false;
    for q in quals_iter {
        let qn = node_inspect(q)?;
        let mut st = ElemStep {
            clause: CSiftClause::new_zeroed(),
            ecol: [0; SIFT_AGG_MAX_FCOLS],
            nvec: 0,
            pg: ptr::null_mut(),
            pcol: [0; SIFT_AGG_MAX_COLS],
        };
        if qn.tag == TAG_LIST {
            let ints = list_nth(q.cast(), 1)?;
            let mut ints_iter = crate::plan::unnest::host::list_ints(ints.cast());
            let nin = (ints_iter.len() / 2) as c_int;
            let mut pin = [CSiftAggPgIn::default(); SIFT_AGG_MAX_COLS];
            for i in 0..nin as usize {
                st.pcol[i] = ints_iter.next().unwrap_or(0);
                pin[i] = CSiftAggPgIn { typid: ints_iter.next().unwrap_or(0) as u32, scale: 0 };
            }
            st.pg = pgexpr_open(cx, list_first(q.cast())?, &pin[..nin as usize])?.cast();
        } else {
            let Some((clause, cols, nvec)) = unnest_elem_clause_exec_inner(
                cx.as_ptr(),
                list_make1(q)?.cast(),
                params.map_or(ptr::null_mut(), |p| p.as_ptr().cast()),
                estate.map_or(ptr::null_mut(), PgRef::as_ptr),
                false,
            )?
            else {
                return Err(SiftError::invariant(
                    "the clause of the element of the aggregate scan of an unnest compiled when it was planned",
                ));
            };
            st.clause = clause;
            st.ecol = cols;
            st.nvec = nvec;
        }
        has_pg |= !st.pg.is_null();
        steps.push(st);
    }
    Ok(SiftAggElemEval { steps, has_pg, active: Vec::new() })
}

pub unsafe extern "C" fn sift_agg_elem_eval_open(
    cx: *mut sift_abi::HostMemCtx,
    quals: *const PgList,
) -> *mut sift_abi::handles::SiftAggElemEval {
    pg_call_ret(ptr::null_mut(), || {
        // SAFETY: `cx` and `quals` are live PG handles; `McxtRef::own` binds Drop to `cx`.
        unsafe {
            let ee = elem_eval_open_exec(McxtRef::from_raw(cx), PgListRef::from_raw(quals.cast()), None, None)?;
            Ok(McxtRef::from_raw(cx).own(ee)?.as_opaque().cast())
        }
    })
}

pub unsafe fn elem_eval_cols_inner(ee_ptr: *const SiftAggElemEval) -> Result<u64, SiftError> {
    if ee_ptr.is_null() {
        return Ok(0);
    }
    // SAFETY: `ee_ptr` was returned by `sift_agg_elem_eval_open` and lives for this call.
    let mut owned = unsafe { PgOwned::<SiftAggElemEval>::from_opaque(ee_ptr.cast_mut().cast()) }?;
    owned.get().map_or(Ok(0), |ee| ee.cols())
}

pub unsafe extern "C" fn sift_agg_elem_eval_where_mask(
    ee_ptr: *const SiftAggElemEval,
    col: c_int,
    pred_mask: Option<unsafe extern "C" fn(*const CSiftPred, *const c_void, *mut u8) -> bool>,
    ctx: *const c_void,
    mask_out: *mut u8,
) -> bool {
    pg_call_ret(false, || {
        let Some(pm_fn) = pred_mask else {
            return Ok(false);
        };
        if ee_ptr.is_null() {
            return Ok(false);
        }
        // SAFETY: `ee_ptr` is a live `PgOwned<SiftAggElemEval>`, `pm_fn`/`ctx` and `mask_out` are valid.
        unsafe {
            let mut owned = PgOwned::<SiftAggElemEval>::from_opaque(ee_ptr.cast_mut().cast())?;
            let Some(ee) = owned.get() else {
                return Ok(false);
            };
            if ee.steps.is_empty() {
                return Ok(false);
            }
            let mut cmask: u8 = 0x3F;
            for st in &ee.steps {
                if !st.pg.is_null() {
                    return Ok(false);
                }
                for grp in
                    st.clause.pred[..st.clause.npred as usize].chunk_by(|a, b| a.group != 0 && a.group == b.group)
                {
                    let mut gmask = 0u8;
                    for pr in grp {
                        let mut pmask = 0u8;
                        if st.ecol[pr.vec as usize] != col || !pm_fn(pr, ctx, &mut pmask) {
                            return Ok(false);
                        }
                        gmask |= pmask;
                    }
                    cmask &= gmask;
                }
            }
            *mask_out = cmask;
            Ok(true)
        }
    })
}

pub unsafe extern "C" fn sift_agg_elem_eval_where_eq_str(
    ee_ptr: *const SiftAggElemEval,
    col: c_int,
    val_out: *mut *const c_char,
    len_out: *mut u32,
) -> bool {
    if ee_ptr.is_null() {
        return false;
    }
    // SAFETY: `ee_ptr` is a live `PgOwned<SiftAggElemEval>`; `val_out` and `len_out` are writable.
    unsafe {
        let Ok(mut owned) = PgOwned::<SiftAggElemEval>::from_opaque(ee_ptr.cast_mut().cast()) else {
            return false;
        };
        let Some((val, len)) = owned.get().and_then(|ee| ee.where_eq_str(col)) else {
            return false;
        };
        *val_out = val;
        *len_out = len;
        true
    }
}

impl ElemStep {
    unsafe fn eval(&self, ev: *const CSiftVec, at: u32, cnt: u32, chunk: &mut [u64]) -> Result<(), SiftError> {
        // SAFETY: the evaluator provides live inputs for this chunk and its column mapping.
        unsafe {
            let st = self;
            let words = chunk.len();
            if !st.pg.is_null() {
                let (nin, isnull, vals) = pgexpr_info(st.pg, ptr::null_mut(), 0)?;
                let mut bs = batch_sel_zero(cnt as u16);
                bs.mask[..words].copy_from_slice(chunk);
                let mut in_v = [sift_vec_zero(); SIFT_AGG_MAX_COLS];
                for i in 0..nin as usize {
                    let e = &crate::guard::opt_slice(ev, st.pcol[i] as usize + 1)[st.pcol[i] as usize];
                    in_v[i] = CSiftVec::from_parts(CSiftVecParts {
                        data: e.data_mut_ptr().byte_add(at as usize * sift_gather_width(e.ty())).cast(),
                        valid: e.valid_mut_ptr().add((at / 64) as usize),
                        sel: ptr::null_mut(),
                        len: cnt as u16,
                        all_valid: false,
                        dense: true,
                        r#type: e.ty(),
                        scale: 0,
                        dict: ptr::null(),
                        nan: ptr::null(),
                        typid: 0,
                        typlen: 0,
                        typbyval: false,
                    })?;
                }
                pgexpr_eval(
                    PgRef::from_raw(st.pg.cast()).ok_or_else(|| SiftError::invariant("missing unnest expression"))?,
                    &in_v.each_ref().map(Some),
                    &bs,
                    None,
                )?;
                let vals = crate::guard::opt_slice(vals, cnt as usize);
                let isnull = crate::guard::opt_slice(isnull, cnt as usize);

                for w in 0..words {
                    let mut bits = bs.mask[w];
                    while bits != 0 {
                        let r = w * 64 + bits.trailing_zeros() as usize;
                        bits &= bits - 1;
                        if isnull[r] || vals[r] == 0 {
                            chunk[w] &= !(1u64 << (r & 63));
                        }
                    }
                }
            } else {
                let mut bits = [0u64; SIFT_VEC_WORDS];
                let mut in_v = [sift_vec_zero(); SIFT_AGG_MAX_FCOLS];
                let mut inp = [ptr::null_mut::<CSiftVec>(); SIFT_AGG_MAX_FCOLS];
                for v in 0..st.nvec as usize {
                    let e = &crate::guard::opt_slice(ev, st.ecol[v] as usize + 1)[st.ecol[v] as usize];
                    in_v[v] = CSiftVec::from_parts(CSiftVecParts {
                        data: e.data_mut_ptr().byte_add(at as usize * sift_gather_width(e.ty())).cast(),
                        valid: if e.valid_mut_ptr().is_null() {
                            ptr::null_mut()
                        } else {
                            e.valid_mut_ptr().add((at / 64) as usize)
                        },
                        len: cnt as u16,
                        ..e.parts()
                    })?;
                    inp[v] = &raw mut in_v[v];
                }
                sift_clause_eval(&st.clause, inp.as_ptr(), cnt, ptr::null(), bits.as_mut_ptr());
                for (word, mask) in chunk.iter_mut().zip(bits) {
                    *word &= mask;
                }
            }
            Ok(())
        }
    }
}

pub unsafe fn elem_eval_inner(
    ee_ptr: *mut SiftAggElemEval,
    ev: *const CSiftVec,
    lo: u32,
    hi: u32,
    rows: *const CSiftUnnestIn,
    keep: *mut u64,
) -> Result<(), SiftError> {
    // SAFETY: `ee_ptr` is a live `PgOwned<SiftAggElemEval>`; `ev`, `rows`, `keep` are valid.
    unsafe {
        let mut owned = PgOwned::<SiftAggElemEval>::from_opaque(ee_ptr.cast())?;
        let ee = owned.get().ok_or_else(|| SiftError::invariant("element eval already dropped"))?;
        ee.eval(ev, lo, hi, rows, keep)
    }
}

pub unsafe extern "C" fn sift_agg_elem_eval(
    ee: *mut SiftAggElemEval,
    ev: *const CSiftVec,
    lo: u32,
    hi: u32,
    rows: *const CSiftUnnestIn,
    keep: *mut u64,
) {
    pg_call(|| unsafe { elem_eval_inner(ee.cast(), ev, lo, hi, rows, keep) });
}

pub unsafe extern "C" fn sift_agg_row_tests_open_exec(
    cx: *mut sift_abi::HostMemCtx,
    spec: *const CSiftAggSpec,
) -> *mut SiftAggRowTests {
    pg_call_ret(ptr::null_mut(), || unsafe {
        let mut er = requests::TupleExec::default();
        er.i32s[0] = 4;
        er.arg0 = spec as *mut PgNode;
        let er_out = er.execute()?;
        let (estate, params, x) = (er_out.arg0, er_out.arg1, (*spec).ext);
        let mut t = SiftAggRowTests {
            cx,
            x,
            star: ptr::null(),
            rcol_slot: [0; SIFT_AGG_RESID_COLS],
            main_key_slot: [[0; SIFT_STAR_MAX_KEYS]; SIFT_STAR_MAX_DIMS],
            ee: core::array::from_fn(|_| Vec::new()),
            ors: core::array::from_fn(|_| Vec::new()),
            dim_res: core::array::from_fn(|_| None),
            scratch: Box::default(),
        };
        let ext = &*x;
        for (k, tq) in crate::plan::unnest::host::list_ptrs(ext.test_quals.cast()).enumerate() {
            let parts = list_first(tq.cast())?;
            for quals in crate::plan::unnest::host::list_ptrs(parts.cast()) {
                let eval = if !quals.is_null() {
                    Some(elem_eval_open_exec(
                        McxtRef::from_raw(cx),
                        PgListRef::from_raw(quals.cast()),
                        PgRef::from_raw(params.cast()),
                        PgRef::from_raw(estate.cast()),
                    )?)
                } else {
                    None
                };
                t.ee[k].push(eval);
            }
            let or_list = list_nth(tq.cast(), 2)?;
            for arms in crate::plan::unnest::host::list_ptrs(or_list.cast()) {
                let eval = if !arms.is_null() {
                    Some(elem_eval_open_exec(
                        McxtRef::from_raw(cx),
                        PgListRef::from_raw(list_make1(unnest_or_arms_inner(arms.cast())?)?.cast()),
                        PgRef::from_raw(params.cast()),
                        PgRef::from_raw(estate.cast()),
                    )?)
                } else {
                    None
                };
                t.ors[k].push(eval);
            }
            let tq_len = list_len(tq.cast())?;
            if tq_len > 3 {
                let fourth = list_nth(tq.cast(), 3)?;
                if !fourth.is_null() {
                    let fifth = if tq_len > 4 { list_nth(tq.cast(), 4)? } else { ptr::null_mut() };
                    t.dim_res[k] = Some(dim_test_open_inner(
                        McxtRef::from_raw(cx),
                        ext,
                        ext.test[k].dim,
                        ext.test[k].ndims,
                        PgRef::from_raw(fourth),
                        PgListRef::from_raw(fifth.cast()),
                        PgRef::from_raw(params),
                    )?);
                }
            }
        }
        Ok(McxtRef::from_raw(cx).own(t)?.as_opaque().cast())
    })
}

pub unsafe extern "C" fn sift_agg_row_tests_bind_dims(
    t_ptr: *mut SiftAggRowTests,
    star: *const c_void,
    slot: Option<unsafe extern "C" fn(*mut c_void, *const CSiftAggCol) -> c_int>,
    arg: *mut c_void,
) {
    pg_call(|| unsafe {
        let mut owned = PgOwned::<SiftAggRowTests>::from_opaque(t_ptr.cast())?;
        let t = owned.get().ok_or_else(|| SiftError::invariant("row tests already dropped"))?;
        t.star = star;
        let x = &*t.x;
        for k in 0..x.ntests as usize {
            if let Some(dr) = t.dim_res[k].as_mut()
                && x.test[k].dim >= 0
            {
                dim_test_bind_inner(
                    McxtRef::from_raw(t.cx),
                    x,
                    dr,
                    x.test[k].dim,
                    &|col| slot.map(|f| f(arg, col)),
                    &mut t.rcol_slot,
                    &mut t.main_key_slot,
                )?;
            }
        }
        Ok(())
    });
}

impl SiftAggRowTests {
    unsafe fn eval_part(
        &mut self,
        k: usize,
        i: usize,
        ev: *const CSiftVec,
        outer: &[*const CSiftVec; SIFT_AGG_XCMPS],
        col: *const CSiftVec,
        row: Option<u32>,
        lo: u32,
        hi: u32,
    ) -> Result<(), SiftError> {
        let buf = &mut self.scratch;
        // SAFETY: the caller supplies the current stream and outer columns for this test.
        unsafe {
            if let Some(ee) = &mut self.ee[k][i] {
                ee.eval(ev, lo, hi, ptr::null(), buf.keep.as_mut_ptr())?;
            } else {
                buf.keep[(lo / 64) as usize..hi.div_ceil(64) as usize].fill(u64::MAX);
            }
            let x = &*self.x;
            let arms = &mut self.ors[k];
            eval_keep_cmps(buf, x, k, arms.len(), ev, outer, row.is_none(), lo, hi, |g, any| {
                if let Some(arm) = &mut arms[g] {
                    arm.eval(ev, lo, hi, ptr::null(), any.as_mut_ptr())?;
                }
                Ok(())
            })?;
            if x.test[k].dim >= 0
                && let Some(dr) = &mut self.dim_res[k]
            {
                let par = row.is_none().then_some(buf.par.as_slice());
                dim_test_eval_inner(
                    x,
                    PgRef::from_raw(self.star.cast()),
                    dr,
                    &self.rcol_slot,
                    &self.main_key_slot,
                    &mut buf.row_idx,
                    &mut buf.keep,
                    ev,
                    col,
                    par,
                    row.unwrap_or_default(),
                    lo,
                    hi,
                )?;
            }
            Ok(())
        }
    }
}

pub unsafe extern "C" fn sift_agg_row_tests_eval_mask(
    t_ptr: *mut SiftAggRowTests,
    input: *const CSiftAggStreamIn,
    col: *const CSiftVec,
    outer: *const c_int,
    rows: *const u64,
    test_mask: u32,
    yes: *mut [u64; SIFT_VEC_WORDS],
    known: *mut [u64; SIFT_VEC_WORDS],
) {
    pg_call(|| unsafe {
        let mut owned = PgOwned::<SiftAggRowTests>::from_opaque(t_ptr.cast())?;
        let t = owned.get().ok_or_else(|| SiftError::invariant("row tests already dropped"))?;
        let x = &*t.x;
        let ntests = x.ntests.max(0) as usize;
        let mut par_of: c_int = -1;
        for k in 0..ntests {
            if ((test_mask >> k) & 1) == 0 {
                continue;
            }
            let xt = &x.test[k];
            let (st_in, src_lay) = {
                let si = &*input.add(xt.stream as usize);
                (si, &*si.lay)
            };
            let np_plus1 = (src_lay.n_parents as usize) + 1;
            let mut offsets = [0u32; VEC_LEN + 1];
            let src_offs = crate::guard::opt_slice(src_lay.offsets, np_plus1);
            let (base, lo, hi) = rebase_offsets(src_offs, &mut offsets[..np_plus1]);
            let lay = CSiftArrayLayout {
                n_parents: src_lay.n_parents,
                n_elems: src_lay.n_elems,
                block_elem_off: src_lay.block_elem_off,
                lengths: src_lay.lengths,
                offsets: offsets.as_ptr(),
            };
            let (yes_k, known_k) = ((*yes.add(k)).as_mut_ptr(), (*known.add(k)).as_mut_ptr());
            if lo == hi {
                sift_unnest_any(&lay, ptr::null(), rows, st_in.doc_valid, yes_k, known_k);
                continue;
            }
            t.scratch.reserve(hi as usize);
            let stream_elem = if xt.stream == 0 { &x.elem } else { &x.streams[(xt.stream - 1) as usize] };
            let stream_ncols = stream_elem.ncols.max(0) as usize;
            let mut ev = [CSiftVec::default(); SIFT_AGG_XELEM_COLS];
            for (e, dst) in ev.iter_mut().enumerate().take(stream_ncols) {
                let mut parts = (*st_in.ev.add(e)).parts();
                if !parts.data.is_null() {
                    let w = sift_gather_width(parts.r#type);
                    parts.data = parts.data.byte_add((base as usize) * w);
                }
                if !parts.valid.is_null() {
                    parts.valid = parts.valid.add((base / 64) as usize);
                }
                *dst = CSiftVec::from_parts(parts).unwrap_or(*st_in.ev.add(e));
            }
            if (xt.ncmps > 0 || xt.dim >= 0) && par_of != xt.stream {
                t.scratch.fill_parents(&offsets[..np_plus1]);
            }
            if xt.ncmps > 0 || xt.dim >= 0 {
                par_of = xt.stream;
            }
            let mut outer_cols = [ptr::null::<CSiftVec>(); SIFT_AGG_XCMPS];
            for (c, dst) in outer_cols.iter_mut().enumerate().take(xt.ncmps.max(0) as usize) {
                *dst = {
                    let idx = *outer.add(k * SIFT_AGG_XCMPS + c);
                    col.add(idx as usize)
                };
            }
            for i in 0..t.ee[k].len() {
                t.eval_part(k, i, ev.as_ptr(), &outer_cols, col, None, lo, hi)?;
                let buf = &mut t.scratch;
                let r_in = if i == 0 { rows } else { buf.prior.as_ptr() };
                let kn_out = if i == 0 { known_k } else { buf.scratch.as_mut_ptr() };
                sift_unnest_any(&lay, buf.keep.as_ptr(), r_in, st_in.doc_valid, yes_k, kn_out);
                buf.prior.copy_from_slice(crate::guard::opt_slice(yes_k, SIFT_VEC_WORDS));
            }
        }
        Ok(())
    });
}

pub unsafe extern "C" fn sift_agg_row_tests_eval(
    t: *mut SiftAggRowTests,
    input: *const CSiftAggStreamIn,
    col: *const CSiftVec,
    outer: *const c_int,
    rows: *const u64,
    yes: *mut [u64; SIFT_VEC_WORDS],
    known: *mut [u64; SIFT_VEC_WORDS],
) {
    unsafe { sift_agg_row_tests_eval_mask(t, input, col, outer, rows, !0u32, yes, known) };
}

pub unsafe extern "C" fn sift_agg_row_test_one(
    t_ptr: *mut SiftAggRowTests,
    k: c_int,
    ev: *const CSiftVec,
    nel: u32,
    outer: *const CSiftVec,
    col: *const CSiftVec,
    row: u32,
    late: *const *mut sift_abi::PgErrorData,
    err_out: *mut *mut sift_abi::PgErrorData,
) -> bool {
    pg_call_ret(false, || unsafe {
        let mut owned = PgOwned::<SiftAggRowTests>::from_opaque(t_ptr.cast())?;
        let t = owned.get().ok_or_else(|| SiftError::invariant("row tests already dropped"))?;
        let k = k as usize;
        let xt = &(*t.x).test[k];
        t.scratch.reserve(nel as usize);
        let mut outer_cols = [ptr::null(); SIFT_AGG_XCMPS];
        for (c, dst) in outer_cols.iter_mut().enumerate().take(xt.ncmps.max(0) as usize) {
            *dst = outer.add(c);
        }
        let late = crate::guard::opt_slice(late, nel as usize);
        let flags: Vec<_> = late.iter().map(|p| !p.is_null()).collect();
        for i in 0..t.ee[k].len() {
            t.eval_part(k, i, ev, &outer_cols, col, Some(row), 0, nel)?;
            match find_first_pass_or_late_err(&t.scratch.keep, nel, (!flags.is_empty()).then_some(&flags)) {
                Ok(true) => {}
                Ok(false) => return Ok(false),
                Err(idx) => {
                    let ed = late[idx as usize];
                    if !err_out.is_null() {
                        *err_out = ed;
                    } else {
                        throw_errdata(PgRef::from_raw(ed.cast()))?;
                    }
                    return Ok(false);
                }
            }
        }
        Ok(true)
    })
}

fn test_required(x: &CSiftAggExt, k: c_int) -> Result<bool, SiftError> {
    if x.test[k as usize].need == 1 {
        return Ok(true);
    }
    for q in crate::plan::unnest::host::list_ptrs(x.r#where.cast()) {
        let qn = node_inspect(q)?;
        if qn.tag == TAG_OPEXPR && qn.u32s[0] == BOOLEAN_EQUAL_OPERATOR {
            let v = node_inspect(list_first(qn.ptrs[0].cast())?)?;
            let c = node_inspect(list_nth(qn.ptrs[0].cast(), 1)?)?;
            if v.tag == TAG_VAR
                && v.i32s[1] == SIFT_AGG_XFLAG_VATT + k
                && c.tag == TAG_CONST
                && c.i32s[2] == 0
                && c.u64s[0] != 0
            {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

fn part_equalities(quals: *const PgList, mut eqs: *mut PgList) -> Result<*mut PgList, SiftError> {
    for q in crate::plan::unnest::host::list_ptrs(quals.cast()) {
        let qn = node_inspect(q)?;
        if qn.tag == TAG_LIST {
            break;
        }
        if qn.tag == TAG_OPEXPR && list_len(qn.ptrs[0].cast())? == 2 {
            let v = node_inspect(list_first(qn.ptrs[0].cast())?)?;
            let c = node_inspect(list_nth(qn.ptrs[0].cast(), 1)?)?;
            if v.tag == TAG_VAR
                && v.i32s[1] >= SIFT_AGG_ELEM_VATT
                && v.i32s[1] < SIFT_AGG_ELEM_VATT + SIFT_AGG_XELEM_COLS as i32
                && c.tag == TAG_CONST
                && c.i32s[2] == 0
                && qn.u32s[0] < FIRST_NORMAL_OID
                && (crate::plan::host::pg::join_support(u64::from(qn.u32s[0]), u64::from(v.u32s[0]))?.flags & 2) != 0
            {
                eqs = lappend(eqs.cast(), q)?.cast();
            }
        }
    }
    Ok(eqs)
}

pub unsafe extern "C" fn sift_agg_ext_required_elems(
    x_ptr: *const CSiftAggExt,
    s: c_int,
    calls: *mut bool,
) -> *mut PgList {
    pg_call_ret(ptr::null_mut(), || unsafe {
        let (x, mut eqs) = (&*x_ptr, ptr::null_mut());
        *calls = false;
        if s == 0 && !x.elem.left && !x.elem_where.is_null() {
            eqs = part_equalities(x.elem_where.cast(), eqs)?;
            *calls = !eqs.is_null();
        }
        for (k, tq) in crate::plan::unnest::host::list_ptrs(x.test_quals.cast()).enumerate() {
            let n = list_len(eqs.cast())?;
            if x.test[k].stream == s && test_required(x, k as c_int)? {
                let parts = list_first(tq.cast())?;
                for item in crate::plan::unnest::host::list_ptrs(parts.cast()) {
                    eqs = part_equalities(item.cast(), eqs)?;
                }
            }
            *calls |= list_len(eqs.cast())? > n && list_nth(tq.cast(), 1)?.is_null();
        }
        Ok(eqs.cast())
    })
}

pub unsafe extern "C" fn sift_agg_elem_leaf_pred(
    el_ptr: *const CSiftAggXElem,
    eq: *const OpExpr,
    p: *mut SiftColPred,
    v: *mut SiftColValue,
) -> bool {
    pg_call_ret(false, || unsafe {
        let el = &*el_ptr;
        let eqn = node_inspect(eq.cast())?;
        let vn = node_inspect(list_first(eqn.ptrs[0].cast())?)?;
        let c = (vn.i32s[1] - SIFT_AGG_ELEM_VATT) as usize;
        if el.image != 0 || el.col_kind[c] || el.col_leaf[c] < 0 {
            return Ok(false);
        }
        let mut r = requests::PlanOutput::default();
        r.i32s[0] = 5;
        r.i32s[1] = el.col_leaf[c];
        r.arg0 = eq as *mut PgNode;
        r.arg1 = p.cast();
        r.arg2 = v.cast();
        Ok(r.execute()?.u64s[0] != 0)
    })
}

pub unsafe fn sift_agg_elem_eval_pg(ee: *const SiftAggElemEval) -> bool {
    if ee.is_null() {
        return false;
    }
    // SAFETY: `ee` was returned by `sift_agg_elem_eval_open` and lives for this call.
    unsafe { PgOwned::<SiftAggElemEval>::from_opaque(ee.cast_mut().cast()) }
        .ok()
        .and_then(|mut o| o.get().map(|eval| eval.has_pg))
        .unwrap_or(false)
}

pub unsafe fn sift_agg_elem_eval_cols(ee: *const sift_abi::handles::SiftAggElemEval) -> u64 {
    pg_call_ret(0, || unsafe { elem_eval_cols_inner(ee.cast()) })
}
