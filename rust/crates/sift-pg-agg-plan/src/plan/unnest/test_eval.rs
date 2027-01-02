use crate::hooks::sift_col_eq_pred;
use crate::hooks::{eval_keep_cmps, sift_clause_eval, sift_gather_width};
use crate::pg::{NodeOpt, planner_ints};
use crate::plan::abi::unnest::{
    BOOLEAN_EQUAL_OPERATOR, CSiftAggPgIn, OR_EXPR, SIFT_AGG_ELEM_VATT, SIFT_AGG_MAX_COLS, SIFT_AGG_XFLAG_VATT, SPK_STR,
    batch_sel_zero, sift_vec_zero,
};
use crate::plan::common::{pg_call, pg_call_ret};
use crate::plan::consts::SPO_EQ;
use crate::plan::unnest::cursor::{CSiftUnnestIn, sift_unnest_any, sift_unnest_elem_mask};
use crate::plan::unnest::elements_quals::unnest_elem_clause_exec_inner;
use crate::plan::unnest::host::{
    TAG_CONST, TAG_LIST, TAG_OPEXPR, TAG_VAR, lappend, list_first, list_len, list_make1, list_nth, list_ptrs,
    make_bool_expr, node_inspect,
};
use crate::plan::unnest::host_plan::{pgexpr_eval, pgexpr_info, pgexpr_open, throw_errdata};
use crate::plan::unnest::test_dim_exec::{DimTestRes, dim_test_bind_inner, dim_test_eval_inner, dim_test_open_inner};
use crate::plan::unnest::{NodeList, PlanResult};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::agg::SIFT_VEC_WORDS;
use sift_abi::ffi::CSiftArrayLayout;
use sift_abi::handles::{SiftColPred, SiftColValue};
use sift_abi::pg::FIRST_NORMAL_OID;
use sift_abi::{PgList, PgNode};
use sift_agg_exec::unnest::test::{RowTestsScratch, find_first_pass_or_late_err, init_chunk_mask, rebase_offsets};
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgRefOpt};
use sift_pg_base::pg::pg_try_call;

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
    fn cols(&self) -> PlanResult<u64> {
        let mut cols = 0u64;
        for st in &self.steps {
            if st.pg.is_null() {
                for v in 0..st.nvec as usize {
                    cols |= 1u64 << (st.ecol[v] as u32);
                }
            } else {
                let (nin, _, _) = pgexpr_info(unsafe { PgRef::from_raw(st.pg) }, None, 0)?;
                for i in 0..nin as usize {
                    cols |= 1u64 << (st.pcol[i] as u32);
                }
            }
        }
        Ok(cols)
    }

    fn where_eq_str(&self, col: c_int) -> Option<&[u8]> {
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
        Some(unsafe { crate::guard::opt_slice(pr.s.bytes.cast(), pr.s.len as usize) })
    }

    unsafe fn eval(
        &mut self,
        ev: Option<PgRef<'_, CSiftVec>>,
        mut lo: u32,
        mut hi: u32,
        rows: Option<&CSiftUnnestIn>,
        keep: Option<&mut [u64]>,
    ) -> PlanResult<()> {
        // SAFETY: caller provides valid `ev`, optional `rows`, and writable `keep` bitmask.
        unsafe {
            let mut active = None;
            let layout = rows.map(|rows| {
                let lay = &*rows.lay;
                let n = lay.n_parents as usize;
                let offsets = crate::guard::opt_slice(lay.offsets, n + 1);
                lo = lo.max(offsets[0]);
                hi = hi.min(offsets[n]);
                (*rows, lay.n_elems.max(offsets[n]))
            });
            if lo >= hi {
                return Ok(());
            }
            if self.has_pg
                && let Some((mut input, limit)) = layout
            {
                let need = limit.div_ceil(64) as usize;
                if need > self.active.len() {
                    let ncap = need.max(2 * self.active.len());
                    self.active.resize(ncap, 0);
                }

                input.elem_mask = ptr::null();
                sift_unnest_elem_mask(&input, &mut self.active[..need]);
                active = Some(&self.active[..need]);
            }
            let Some(keep) = keep else { return Ok(()) };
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

pub fn unnest_or_arms_inner<'un>(arms: NodeList<'un>) -> PlanResult<NodeOpt<'un>> {
    if list_len(unsafe { PgRef::from_raw(arms.as_ptr().cast()) })? == 1 {
        list_first(unsafe { PgRef::from_raw(arms.as_ptr().cast()) })
    } else {
        make_bool_expr(OR_EXPR, unsafe { PgRef::from_raw(arms.as_ptr().cast()) }, -1)
    }
}

fn elem_eval_open_exec(
    cx: McxtRef<'_>,
    quals: PgListRef<'_, sift_pg_sys::pg::Node>,
    params: Option<PgRef<'_, sift_pg_sys::pg::ParamListInfoData>>,
    estate: Option<PgRef<'_, sift_pg_sys::pg::EState>>,
) -> PlanResult<SiftAggElemEval> {
    let quals_iter = list_ptrs(quals.as_ptr().cast());
    let mut steps = Vec::with_capacity(quals_iter.len());
    let mut has_pg = false;
    for q in quals_iter {
        let qn = node_inspect(unsafe { PgRef::from_raw(q) })?;
        let mut st = ElemStep {
            clause: CSiftClause::new_zeroed(),
            ecol: [0; SIFT_AGG_MAX_FCOLS],
            nvec: 0,
            pg: ptr::null_mut(),
            pcol: [0; SIFT_AGG_MAX_COLS],
        };
        if qn.tag == TAG_LIST {
            let ints = list_nth(unsafe { PgRef::from_raw(q.cast()) }, 1)?.as_ptr();
            let raw = ints as *mut PgNode;
            let mut ints_iter = planner_ints(&raw).iter();
            let nin = (ints_iter.len() / 2) as c_int;
            let mut pin = [CSiftAggPgIn::default(); SIFT_AGG_MAX_COLS];
            for i in 0..nin as usize {
                st.pcol[i] = ints_iter.next().unwrap_or(0);
                pin[i] = CSiftAggPgIn { typid: ints_iter.next().unwrap_or(0) as u32, scale: 0 };
            }
            st.pg = pgexpr_open(cx, list_first(unsafe { PgRef::from_raw(q.cast()) })?, &pin[..nin as usize])?
                .as_ptr()
                .cast();
        } else {
            let Some((clause, cols, nvec)) =
                unnest_elem_clause_exec_inner(Some(cx), unsafe { PgRef::from_raw(q) }, params, estate, false)?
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

pub fn elem_eval_cols_inner(ee_ptr: Option<PgRef<'_, sift_abi::handles::SiftAggElemEval>>) -> PlanResult<u64> {
    if ee_ptr.as_ptr().is_null() {
        return Ok(0);
    }
    // SAFETY: `ee_ptr` was returned by `sift_agg_elem_eval_open` and lives for this call.
    let mut owned = unsafe { PgOwned::<SiftAggElemEval>::from_opaque(ee_ptr.as_ptr().cast()) }?;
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
        let Some(pm_fn) = pred_mask else { return Ok(false) };
        if ee_ptr.is_null() {
            return Ok(false);
        }
        // SAFETY: `ee_ptr` is a live `PgOwned<SiftAggElemEval>`, `pm_fn`/`ctx` and `mask_out` are valid.
        unsafe {
            let mut owned = PgOwned::<SiftAggElemEval>::from_opaque(ee_ptr.cast_mut().cast())?;
            let Some(ee) = owned.get() else { return Ok(false) };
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

pub extern "C" fn sift_agg_elem_eval_where_eq_str(
    ee_ptr: Option<PgRef<'_, SiftAggElemEval>>,
    col: c_int,
    val_out: Option<&mut Option<PgRef<'static, c_char>>>,
    len_out: Option<&mut u32>,
) -> bool {
    let (Some(ee_ptr), Some(val_out), Some(len_out)) = (ee_ptr, val_out, len_out) else { return false };
    let (ee_ptr, val_out, len_out) =
        (ee_ptr.as_ptr().cast_const(), ptr::from_mut(val_out).cast::<*const c_char>(), ptr::from_mut(len_out));
    // SAFETY: `ee_ptr` is a live `PgOwned<SiftAggElemEval>`; `val_out` and `len_out` are writable.
    unsafe {
        let Ok(mut owned) = PgOwned::<SiftAggElemEval>::from_opaque(ee_ptr.cast_mut().cast()) else { return false };
        let Some(val) = owned.get().and_then(|ee| ee.where_eq_str(col)) else { return false };
        *val_out = val.as_ptr().cast();
        *len_out = val.len() as u32;
        true
    }
}

impl ElemStep {
    unsafe fn eval(&self, ev: Option<PgRef<'_, CSiftVec>>, at: u32, cnt: u32, chunk: &mut [u64]) -> PlanResult<()> {
        // SAFETY: the evaluator provides live inputs for this chunk and its column mapping.
        unsafe {
            let st = self;
            let words = chunk.len();
            if !st.pg.is_null() {
                let (nin, isnull, vals) = pgexpr_info(PgRef::from_raw(st.pg), None, 0)?;
                let mut bs = batch_sel_zero(cnt as u16);
                bs.mask[..words].copy_from_slice(chunk);
                let mut in_v = [sift_vec_zero(); SIFT_AGG_MAX_COLS];
                for i in 0..nin as usize {
                    let e = &crate::guard::opt_slice(ev.as_ptr(), st.pcol[i] as usize + 1)[st.pcol[i] as usize];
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
                let vals = crate::guard::opt_slice(vals.as_ptr(), cnt as usize);
                let isnull = crate::guard::opt_slice(isnull.as_ptr(), cnt as usize);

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
                    let e = &crate::guard::opt_slice(ev.as_ptr(), st.ecol[v] as usize + 1)[st.ecol[v] as usize];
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
    ee_ptr: Option<PgRef<'_, SiftAggElemEval>>,
    ev: Option<PgRef<'_, CSiftVec>>,
    lo: u32,
    hi: u32,
    rows: Option<&CSiftUnnestIn>,
    keep: Option<&mut [u64]>,
) -> PlanResult<()> {
    // SAFETY: `ee_ptr` is a live `PgOwned<SiftAggElemEval>`; `ev`, `rows`, `keep` are valid.
    unsafe {
        let mut owned = PgOwned::<SiftAggElemEval>::from_opaque(ee_ptr.as_ptr().cast())?;
        let ee = owned.get().ok_or_else(|| SiftError::invariant("element eval already dropped"))?;
        ee.eval(ev, lo, hi, rows, keep)
    }
}

pub extern "C" fn sift_agg_elem_eval(
    ee: Option<PgRef<'_, SiftAggElemEval>>,
    ev: Option<PgRef<'_, CSiftVec>>,
    lo: u32,
    hi: u32,
    rows: Option<PgRef<'_, CSiftUnnestIn>>,
    keep: Option<PgRef<'_, u64>>,
) {
    pg_call(|| unsafe {
        let keep = keep.map(|k| crate::guard::opt_slice_mut(k.as_ptr(), hi.div_ceil(64) as usize));
        elem_eval_inner(ee, ev, lo, hi, rows.map(|r| &*r.as_ptr()), keep)
    });
}

pub extern "C" fn sift_agg_row_tests_open_exec(
    cx: Option<McxtRef<'_>>,
    spec: Option<PgRef<'_, CSiftAggSpec>>,
) -> Option<PgRef<'static, SiftAggRowTests>> {
    let (cx_ref, spec) = (cx?, spec?);
    let (cx, spec) = (ptr::from_ref(cx_ref).cast_mut(), spec.as_ptr().cast_const());
    let raw = pg_call_ret(ptr::null_mut(), || unsafe {
        let exec = (*spec).exec.cast::<crate::plan::node::misc::CSiftAggExec>().as_ref();
        let estate = exec.and_then(|exec| exec.ps.as_ref()).and_then(|ps| PgRef::from_raw(ps.state));
        let params = estate.and_then(|es| PgRef::from_raw((*es.as_ptr()).es_param_list_info));
        let x = (*spec).ext;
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
        for (k, tq) in list_ptrs(ext.test_quals.cast()).enumerate() {
            let parts = list_first(PgRef::from_raw(tq.cast()))?.as_ptr();
            for quals in list_ptrs(parts.cast()) {
                let eval = (!quals.is_null())
                    .then(|| elem_eval_open_exec(cx_ref, PgListRef::from_raw(quals.cast()), params, estate))
                    .transpose()?;
                t.ee[k].push(eval);
            }
            let or_list = list_nth(PgRef::from_raw(tq.cast()), 2)?.as_ptr();
            for arms in list_ptrs(or_list.cast()) {
                let eval = (!arms.is_null())
                    .then(|| -> PlanResult<_> {
                        let list = list_make1(unnest_or_arms_inner(PgListRef::from_raw(arms.cast()))?.as_ptr())?;
                        elem_eval_open_exec(cx_ref, PgListRef::from_raw(list.cast()), params, estate)
                    })
                    .transpose()?;
                t.ors[k].push(eval);
            }
            let tq_len = list_len(PgRef::from_raw(tq.cast()))?;
            if tq_len > 3
                && let Some(fourth) = list_nth(PgRef::from_raw(tq.cast()), 3)?
            {
                let fifth =
                    if tq_len > 4 { list_nth(PgRef::from_raw(tq.cast()), 4)?.as_ptr() } else { ptr::null_mut() };
                t.dim_res[k] = Some(dim_test_open_inner(
                    cx_ref,
                    ext,
                    ext.test[k].dim,
                    ext.test[k].ndims,
                    Some(fourth),
                    PgListRef::from_raw(fifth.cast()),
                    params.and_then(|p| PgRef::from_raw(p.as_ptr().cast())),
                )?);
            }
        }
        Ok(cx_ref.own(t)?.as_opaque().cast())
    });
    unsafe { PgRef::from_raw(raw) }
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
        ev: Option<PgRef<'_, CSiftVec>>,
        outer: &[Option<PgRef<'_, CSiftVec>>; SIFT_AGG_XCMPS],
        col: Option<PgRef<'_, CSiftVec>>,
        row: Option<u32>,
        lo: u32,
        hi: u32,
    ) -> PlanResult<()> {
        let buf = &mut self.scratch;
        // SAFETY: the caller supplies the current stream and outer columns for this test.
        unsafe {
            if let Some(ee) = &mut self.ee[k][i] {
                ee.eval(ev, lo, hi, None, Some(&mut buf.keep))?;
            } else {
                buf.keep[(lo / 64) as usize..hi.div_ceil(64) as usize].fill(u64::MAX);
            }
            let x = &*self.x;
            let arms = &mut self.ors[k];
            eval_keep_cmps(
                buf,
                x,
                k,
                arms.len(),
                ev.as_ptr(),
                &outer.map(|v| v.as_ptr().cast_const()),
                row.is_none(),
                lo,
                hi,
                |g, any| {
                    if let Some(arm) = &mut arms[g] {
                        arm.eval(ev, lo, hi, None, Some(any))?;
                    }
                    Ok(())
                },
            )?;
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

pub extern "C" fn sift_agg_row_tests_eval_mask(
    t_ptr: Option<PgRef<'_, SiftAggRowTests>>,
    input: Option<PgRef<'_, CSiftAggStreamIn>>,
    col: Option<PgRef<'_, CSiftVec>>,
    outer: Option<PgRef<'_, c_int>>,
    rows: Option<PgRef<'_, u64>>,
    test_mask: u32,
    yes: Option<PgRef<'_, [u64; SIFT_VEC_WORDS]>>,
    known: Option<PgRef<'_, [u64; SIFT_VEC_WORDS]>>,
) {
    let Some(t_ptr) = t_ptr else { return };
    let (t_ptr, input, col, outer) =
        (t_ptr.as_ptr(), input.as_ptr().cast_const(), col.as_ptr().cast_const(), outer.as_ptr().cast_const());
    let (rows, yes, known) = (rows.as_ptr().cast_const(), yes.as_ptr(), known.as_ptr());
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
            let words = lay.n_parents.div_ceil(64) as usize;
            let yes_k = &mut (&mut *yes.add(k))[..words];
            let known_k = &mut (&mut *known.add(k))[..words];
            let parents = (!rows.is_null()).then(|| crate::guard::opt_slice(rows, words));
            let valid = (!st_in.doc_valid.is_null()).then(|| crate::guard::opt_slice(st_in.doc_valid, words));
            if lo == hi {
                sift_unnest_any(&lay, None, parents, valid, yes_k, known_k);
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
            let mut outer_cols = [None; SIFT_AGG_XCMPS];
            for (c, dst) in outer_cols.iter_mut().enumerate().take(xt.ncmps.max(0) as usize) {
                *dst = {
                    let idx = *outer.add(k * SIFT_AGG_XCMPS + c);
                    PgRef::from_raw(col.add(idx as usize))
                };
            }
            for i in 0..t.ee[k].len() {
                t.eval_part(k, i, PgRef::from_raw(ev.as_ptr()), &outer_cols, PgRef::from_raw(col), None, lo, hi)?;
                let buf = &mut t.scratch;
                let r_in = if i == 0 { parents } else { Some(&buf.prior[..words]) };
                let kn_out = if i == 0 { &mut *known_k } else { &mut buf.scratch[..words] };
                sift_unnest_any(&lay, Some(&buf.keep), r_in, valid, yes_k, kn_out);
                buf.prior[..words].copy_from_slice(yes_k);
            }
        }
        Ok(())
    });
}

pub extern "C" fn sift_agg_row_tests_eval(
    t: Option<PgRef<'_, SiftAggRowTests>>,
    input: Option<PgRef<'_, CSiftAggStreamIn>>,
    col: Option<PgRef<'_, CSiftVec>>,
    outer: Option<PgRef<'_, c_int>>,
    rows: Option<PgRef<'_, u64>>,
    yes: Option<PgRef<'_, [u64; SIFT_VEC_WORDS]>>,
    known: Option<PgRef<'_, [u64; SIFT_VEC_WORDS]>>,
) {
    sift_agg_row_tests_eval_mask(t, input, col, outer, rows, !0u32, yes, known);
}

pub extern "C" fn sift_agg_row_test_one(
    t_ptr: Option<PgRef<'_, SiftAggRowTests>>,
    k: c_int,
    ev: Option<PgRef<'_, CSiftVec>>,
    nel: u32,
    outer: Option<PgRef<'_, CSiftVec>>,
    col: Option<PgRef<'_, CSiftVec>>,
    row: u32,
    late: Option<PgRef<'_, NodeOpt<'_>>>,
    err_out: Option<PgRef<'_, NodeOpt<'_>>>,
) -> bool {
    let Some(t_ptr) = t_ptr else { return false };
    let (t_ptr, ev, outer, col) =
        (t_ptr.as_ptr(), ev.as_ptr().cast_const(), outer.as_ptr().cast_const(), col.as_ptr().cast_const());
    let (late, err_out) = (
        late.as_ptr().cast_const().cast::<*mut sift_abi::PgErrorData>(),
        err_out.as_ptr().cast::<*mut sift_abi::PgErrorData>(),
    );
    pg_call_ret(false, || unsafe {
        let mut owned = PgOwned::<SiftAggRowTests>::from_opaque(t_ptr.cast())?;
        let t = owned.get().ok_or_else(|| SiftError::invariant("row tests already dropped"))?;
        let k = k as usize;
        let xt = &(*t.x).test[k];
        t.scratch.reserve(nel as usize);
        let mut outer_cols = [None; SIFT_AGG_XCMPS];
        for (c, dst) in outer_cols.iter_mut().enumerate().take(xt.ncmps.max(0) as usize) {
            *dst = PgRef::from_raw(outer.add(c));
        }
        let late = crate::guard::opt_slice(late, nel as usize);
        let flags: Vec<_> = late.iter().map(|p| !p.is_null()).collect();
        for i in 0..t.ee[k].len() {
            t.eval_part(k, i, PgRef::from_raw(ev), &outer_cols, PgRef::from_raw(col), Some(row), 0, nel)?;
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

fn test_required(x: &CSiftAggExt, k: c_int) -> PlanResult<bool> {
    if x.test[k as usize].need == 1 {
        return Ok(true);
    }
    for q in list_ptrs(x.r#where.cast()) {
        let qn = node_inspect(unsafe { PgRef::from_raw(q) })?;
        if qn.tag == TAG_OPEXPR && qn.u32s[0] == BOOLEAN_EQUAL_OPERATOR {
            let v = node_inspect(list_first(qn.child(0))?)?;
            let c = node_inspect(list_nth(qn.child(0), 1)?)?;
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

fn part_equalities<'un>(quals: NodeList<'un>, mut eqs: NodeList<'un>) -> PlanResult<NodeList<'un>> {
    for q in list_ptrs(quals.as_ptr().cast()) {
        let qn = node_inspect(unsafe { PgRef::from_raw(q) })?;
        if qn.tag == TAG_LIST {
            break;
        }
        if qn.tag == TAG_OPEXPR && list_len(qn.child(0))? == 2 {
            let v = node_inspect(list_first(qn.child(0))?)?;
            let c = node_inspect(list_nth(qn.child(0), 1)?)?;
            if v.tag == TAG_VAR
                && v.i32s[1] >= SIFT_AGG_ELEM_VATT
                && v.i32s[1] < SIFT_AGG_ELEM_VATT + SIFT_AGG_XELEM_COLS as i32
                && c.tag == TAG_CONST
                && c.i32s[2] == 0
                && qn.u32s[0] < FIRST_NORMAL_OID
                && (crate::plan::host::pg::join_support(u64::from(qn.u32s[0]), u64::from(v.u32s[0]))?.flags & 2) != 0
            {
                eqs = unsafe { PgListRef::from_raw(lappend(eqs.as_ptr().cast(), q)?.cast()) };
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
        let (x, mut eqs) = (&*x_ptr, ptr::null_mut::<PgList>());
        *calls = false;
        if s == 0 && !x.elem.left && !x.elem_where.is_null() {
            eqs = part_equalities(PgListRef::from_raw(x.elem_where.cast()), PgListRef::from_raw(eqs.cast()))?
                .as_ptr()
                .cast();
            *calls = !eqs.is_null();
        }
        for (k, tq) in list_ptrs(x.test_quals.cast()).enumerate() {
            let n = list_len(PgRef::from_raw(eqs.cast()))?;
            if x.test[k].stream == s && test_required(x, k as c_int)? {
                let parts = list_first(PgRef::from_raw(tq.cast()))?.as_ptr();
                for item in list_ptrs(parts.cast()) {
                    eqs = part_equalities(PgListRef::from_raw(item.cast()), PgListRef::from_raw(eqs.cast()))?
                        .as_ptr()
                        .cast();
                }
            }
            *calls |= list_len(PgRef::from_raw(eqs.cast()))? > n
                && list_nth(PgRef::from_raw(tq.cast()), 1)?.as_ptr().is_null();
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
        let eqn = node_inspect(PgRef::from_raw(eq.cast()))?;
        let vn = node_inspect(list_first(eqn.child(0))?)?;
        let c = (vn.i32s[1] - SIFT_AGG_ELEM_VATT) as usize;
        if el.image != 0 || el.col_kind[c] || el.col_leaf[c] < 0 {
            return Ok(false);
        }
        // SAFETY: `eq` is the live operator, `p` and `v` are writable predicate and value slots.
        pg_try_call(|| sift_col_eq_pred(el.col_leaf[c], &*eq.cast(), &mut *p.cast(), &mut *v.cast()))
    })
}

pub fn sift_agg_elem_eval_pg(ee: Option<PgRef<'_, sift_abi::handles::SiftAggElemEval>>) -> bool {
    if ee.as_ptr().is_null() {
        return false;
    }
    // SAFETY: `ee` was returned by `sift_agg_elem_eval_open` and lives for this call.
    unsafe { PgOwned::<SiftAggElemEval>::from_opaque(ee.as_ptr().cast()) }
        .ok()
        .and_then(|mut o| o.get().map(|eval| eval.has_pg))
        .unwrap_or(false)
}

pub fn sift_agg_elem_eval_cols(ee: Option<PgRef<'_, sift_abi::handles::SiftAggElemEval>>) -> u64 {
    pg_call_ret(0, || elem_eval_cols_inner(ee))
}
