use crate::hooks::{
    SiftRsUnElemEvalChunksArgs, SiftRsUnRowTestOneArgs, SiftRsUnRowTestsEvalMaskArgs,
    sift_clause_eval, sift_gather_width, sift_rs_un_elem_eval_chunks, sift_rs_un_row_test_one,
    sift_rs_un_row_tests_buf_drop, sift_rs_un_row_tests_buf_new, sift_rs_un_row_tests_eval_mask,
};
use crate::plan::abi::unnest::{
    BOOLEAN_EQUAL_OPERATOR, CSiftAggPgIn, OR_EXPR, SIFT_AGG_ELEM_VATT, SIFT_AGG_MAX_COLS,
    SIFT_AGG_XFLAG_VATT, SIFT_AGG_XPARTS, SPK_STR, batch_sel_zero, sift_vec_zero,
};
use crate::plan::common::{pg_call, pg_call_ret};
use crate::plan::consts::SPO_EQ;
use crate::plan::unnest::cursor::{CSiftUnnestIn, sift_unnest_elem_mask};
use crate::plan::unnest::elements_quals::{
    UnnestElemClauseExecInnerArgs, unnest_elem_clause_exec_inner,
};
use crate::plan::unnest::host::UNNEST_TAG_CONST as TAG_CONST;
use crate::plan::unnest::host::UNNEST_TAG_LIST as TAG_LIST;
use crate::plan::unnest::host::UNNEST_TAG_OPEXPR as TAG_OPEXPR;
use crate::plan::unnest::host::UNNEST_TAG_VAR as TAG_VAR;
use crate::plan::unnest::host::requests;
use crate::plan::unnest::host::{
    lappend, list_len, list_make1, list_nth, list_nth_int, make_bool_expr, mcxt_alloc,
    mcxt_repalloc, node_inspect, rs_own,
};
use crate::plan::unnest::host_plan::{pgexpr_eval, pgexpr_info, pgexpr_open, throw_errdata};
use crate::plan::unnest::test_dim_exec::{
    DimTestBindInnerArgs, DimTestEvalInnerArgs, DimTestRes, dim_test_bind_inner,
    dim_test_eval_inner, dim_test_open_inner,
};
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::agg::SIFT_VEC_WORDS;
use sift_abi::handles::{OpExpr, SiftColPred, SiftColValue};
use sift_abi::pg::FIRST_NORMAL_OID;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_agg_abi::agg::{
    CSiftAggExt, CSiftAggSpec, CSiftAggXElem, SIFT_AGG_MAX_FCOLS, SIFT_AGG_RESID_COLS,
    SIFT_AGG_XELEM_COLS, SIFT_AGG_XTESTS, SIFT_STAR_MAX_DIMS, SIFT_STAR_MAX_KEYS,
};
use sift_pg_agg_abi::core_expr_str::CSiftAggCol;
use sift_pg_agg_abi::core_filter_eval::{CSiftClause, CSiftPred};
use sift_pg_agg_abi::exec_unnest_test::CSiftAggStreamIn;
use sift_pg_agg_abi::vector::CSiftVec;
use sift_vec::VEC_LEN;
#[repr(C)]
struct ElemStep {
    clause: CSiftClause,
    ecol: [c_int; SIFT_AGG_MAX_FCOLS],
    nvec: c_int,
    pg: *mut c_void,
    pcol: [c_int; SIFT_AGG_MAX_COLS],
}
#[repr(C)]
#[derive(Debug)]
pub struct SiftAggElemEval {
    cx: *mut sift_abi::HostMemCtx,
    nsteps: c_int,
    step: *mut ElemStep,
    has_pg: bool,
    r#in: [CSiftVec; SIFT_AGG_MAX_FCOLS],
    inp: [*mut CSiftVec; SIFT_AGG_MAX_FCOLS],
    active: *mut u64,
    cap: u32,
}
#[repr(C)]
#[derive(Debug)]
pub struct SiftAggRowTests {
    cx: *mut sift_abi::HostMemCtx,
    x: *const CSiftAggExt,
    star: *const c_void,
    rcol_slot: [c_int; SIFT_AGG_RESID_COLS],
    main_key_slot: [[c_int; SIFT_STAR_MAX_KEYS]; SIFT_STAR_MAX_DIMS],
    nparts: [c_int; SIFT_AGG_XTESTS],
    n_ors: [c_int; SIFT_AGG_XTESTS],
    ee: [[*mut SiftAggElemEval; SIFT_AGG_XPARTS]; SIFT_AGG_XTESTS],
    ors: [*mut c_void; SIFT_AGG_XTESTS],
    dim_res: [*mut DimTestRes; SIFT_AGG_XTESTS],
    row_idx: [u32; VEC_LEN],
    rs_buf: *mut c_void,
}
pub fn unnest_or_arms_inner(
    arms: *mut sift_abi::PgList,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    if list_len(arms.cast_const().cast())? == 1 {
        list_nth(arms.cast_const().cast(), 0)
    } else {
        make_bool_expr(OR_EXPR, arms.cast(), -1)
    }
}
unsafe fn elem_eval_open_exec(
    cx: *mut sift_abi::HostMemCtx,
    quals: *const sift_abi::PgList,
    params: *mut sift_abi::handles::ParamListInfoData,
    estate: *mut sift_abi::PgExecutorState,
) -> Result<*mut SiftAggElemEval, SiftError> {
    unsafe {
        let ee = mcxt_alloc(cx, size_of::<SiftAggElemEval>(), true)?.cast::<SiftAggElemEval>();
        let nsteps = list_len(quals.cast())?;
        (*ee).cx = cx;
        (*ee).nsteps = nsteps;
        (*ee).step = mcxt_alloc(cx, (nsteps.max(1) as usize) * size_of::<ElemStep>(), true)?.cast();
        let mut max_nvec = 0;
        for k in 0..nsteps {
            let q = list_nth(quals.cast(), k)?;
            let st = &mut *(*ee).step.add(k as usize);
            let qn = node_inspect(q)?;
            if qn.tag == TAG_LIST {
                let ints = list_nth(q.cast(), 1)?;
                let nin = list_len(ints.cast())? / 2;
                let mut pin = [CSiftAggPgIn::default(); SIFT_AGG_MAX_COLS];
                for i in 0..nin as usize {
                    st.pcol[i] = list_nth_int(ints.cast(), (2 * i) as i32)?;
                    pin[i] = CSiftAggPgIn {
                        typid: list_nth_int(ints.cast(), (2 * i + 1) as i32)? as u32,
                        scale: 0,
                    };
                }
                st.pg = pgexpr_open(
                    cx,
                    ptr::null_mut(),
                    list_nth(q.cast(), 0)?,
                    nin,
                    pin.as_ptr(),
                )?
                .cast();
            } else {
                let bound = unnest_elem_clause_exec_inner(UnnestElemClauseExecInnerArgs {
                    cx,
                    quals: list_make1(q)?.cast(),
                    params: params.cast(),
                    estate,
                    allow_unbound: false,
                    out: &mut st.clause,
                    col: st.ecol.as_mut_ptr(),
                    nvec: &mut st.nvec,
                })?;
                if !bound {
                    return Err(SiftError::invariant(
                        "the clause of the element of the aggregate scan of an unnest compiled when it was planned",
                    ));
                }
            }
            (*ee).has_pg |= !st.pg.is_null();
            max_nvec = max_nvec.max(st.nvec);
        }
        for v in 0..max_nvec as usize {
            (*ee).inp[v] = &raw mut (*ee).r#in[v];
        }
        Ok(ee)
    }
}
pub unsafe extern "C" fn sift_agg_elem_eval_open(
    cx: *mut sift_abi::HostMemCtx,
    quals: *const sift_abi::PgList,
) -> *mut sift_abi::handles::SiftAggElemEval {
    pg_call_ret(ptr::null_mut(), || unsafe {
        Ok(elem_eval_open_exec(cx, quals.cast(), ptr::null_mut(), ptr::null_mut())?.cast())
    })
}
pub unsafe fn sift_agg_elem_eval_pg(ee: *const SiftAggElemEval) -> bool {
    unsafe { !ee.is_null() && (*ee).has_pg }
}
pub unsafe fn elem_eval_cols_inner(ee_ptr: *const SiftAggElemEval) -> Result<u64, SiftError> {
    if ee_ptr.is_null() {
        return Ok(0);
    }
    unsafe {
        let ee = &*ee_ptr;
        let mut cols = 0u64;
        for st in sift_pg_base::guard::opt_slice(ee.step, ee.nsteps as usize) {
            if st.pg.is_null() {
                for v in 0..st.nvec as usize {
                    cols |= 1u64 << (st.ecol[v] as u32);
                }
            } else {
                let (nin, _, _) = pgexpr_info(st.pg.cast(), ptr::null_mut(), 0)?;
                for i in 0..nin as usize {
                    cols |= 1u64 << (st.pcol[i] as u32);
                }
            }
        }
        Ok(cols)
    }
}
pub unsafe fn sift_agg_elem_eval_cols(ee: *const sift_abi::handles::SiftAggElemEval) -> u64 {
    pg_call_ret(0, || unsafe { elem_eval_cols_inner(ee.cast()) })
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
        unsafe {
            let ee = &*ee_ptr;
            if ee.nsteps == 0 {
                return Ok(false);
            }
            let mut cmask: u8 = 0x3F;
            for st in sift_pg_base::guard::opt_slice(ee.step, ee.nsteps as usize) {
                if !st.pg.is_null() {
                    return Ok(false);
                }
                let mut p = 0usize;
                while p < st.clause.npred as usize {
                    let group = st.clause.pred[p].group;
                    let mut gmask = 0u8;
                    loop {
                        let pr = &st.clause.pred[p];
                        let mut pmask = 0u8;
                        if st.ecol[pr.vec as usize] != col || !pm_fn(pr, ctx, &mut pmask) {
                            return Ok(false);
                        }
                        gmask |= pmask;
                        p += 1;
                        if !(group != 0
                            && p < st.clause.npred as usize
                            && st.clause.pred[p].group == group)
                        {
                            break;
                        }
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
    unsafe {
        let ee = &*ee_ptr;
        if ee.nsteps != 1 {
            return false;
        }
        let st = &*ee.step;
        if !st.pg.is_null() || st.clause.npred != 1 {
            return false;
        }
        let pr = &st.clause.pred[0];
        if pr.op != SPO_EQ || pr.kind != SPK_STR || st.ecol[pr.vec as usize] != col {
            return false;
        }
        *val_out = pr.s.bytes.cast();
        *len_out = pr.s.len;
        true
    }
}
unsafe fn eval_step_cb(
    arg: *mut c_void,
    k: c_int,
    ev: *const CSiftVec,
    at: u32,
    cnt: u32,
    chunk: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _f = || {
            let ee = &mut *arg.cast::<SiftAggElemEval>();
            let st = &*ee.step.add(k as usize);
            let words = cnt.div_ceil(64) as usize;
            if !st.pg.is_null() {
                let (nin, isnull, vals) = pgexpr_info(st.pg.cast(), ptr::null_mut(), 0)?;
                let mut bs = batch_sel_zero(cnt as u16);
                ptr::copy_nonoverlapping(chunk, bs.mask.as_mut_ptr(), words);
                let mut in_v = [sift_vec_zero(); SIFT_AGG_MAX_COLS];
                let mut inp = [ptr::null::<CSiftVec>(); SIFT_AGG_MAX_COLS];
                for i in 0..nin as usize {
                    let e = &*ev.add(st.pcol[i] as usize);
                    in_v[i] = CSiftVec {
                        data: e
                            .data
                            .byte_add(at as usize * sift_gather_width(e.r#type))
                            .cast(),
                        valid: e.valid.add((at / 64) as usize),
                        sel: ptr::null_mut(),
                        len: cnt as u16,
                        all_valid: false,
                        dense: true,
                        r#type: e.r#type,
                        scale: 0,
                        dict: ptr::null(),
                        nan: ptr::null(),
                        typid: 0,
                        typlen: 0,
                        typbyval: false,
                    };
                    inp[i] = &raw const in_v[i];
                }
                pgexpr_eval(st.pg.cast(), inp.as_ptr(), &bs)?;
                for w in 0..words {
                    let mut bits = bs.mask[w];
                    while bits != 0 {
                        let r = w * 64 + bits.trailing_zeros() as usize;
                        bits &= bits - 1;
                        if *isnull.add(r) || *vals.add(r) == 0 {
                            *chunk.add(w) &= !(1u64 << (r & 63));
                        }
                    }
                }
            } else {
                let mut bits = [0u64; SIFT_VEC_WORDS];
                for v in 0..st.nvec as usize {
                    let e = &*ev.add(st.ecol[v] as usize);
                    ee.r#in[v] = *e;
                    ee.r#in[v].data = e
                        .data
                        .byte_add(at as usize * sift_gather_width(e.r#type))
                        .cast();
                    ee.r#in[v].valid = if e.valid.is_null() {
                        ptr::null_mut()
                    } else {
                        e.valid.add((at / 64) as usize)
                    };
                    ee.r#in[v].len = cnt as u16;
                }
                sift_clause_eval(
                    &st.clause,
                    ee.inp.as_ptr(),
                    cnt,
                    ptr::null(),
                    bits.as_mut_ptr(),
                );
                for i in 0..words {
                    *chunk.add(i) &= bits[i];
                }
            }
            Ok(())
        };
        crate::guard::run_ffi(err, _f)
    }
}
pub unsafe fn elem_eval_inner(
    ee_ptr: *mut SiftAggElemEval,
    ev: *const CSiftVec,
    mut lo: u32,
    mut hi: u32,
    rows: *const CSiftUnnestIn,
    keep: *mut u64,
) -> Result<(), SiftError> {
    unsafe {
        let ee = &mut *ee_ptr;
        let mut active: *const u64 = ptr::null();
        if !rows.is_null() {
            let lay = &*(*rows).lay;
            lo = lo.max(*lay.offsets);
            hi = hi.min(*lay.offsets.add(lay.n_parents as usize));
        }
        if lo >= hi {
            return Ok(());
        }
        if ee.has_pg && !rows.is_null() {
            let lay = &*(*rows).lay;
            let limit = *lay.offsets.add(lay.n_parents as usize);
            let need = limit / 64 + 1;
            if need > ee.cap {
                let ncap = need.max(2 * ee.cap);
                ee.active = if ee.active.is_null() {
                    mcxt_alloc(ee.cx, (ncap as usize) * size_of::<u64>(), false)?.cast()
                } else {
                    mcxt_repalloc(ee.active.cast(), (ncap as usize) * size_of::<u64>())?.cast()
                };
                ee.cap = ncap;
            }
            let mut input = *rows;
            input.elem_mask = ptr::null();
            let (mut first, mut last) = (0u32, 0u32);
            let _ = sift_unnest_elem_mask(&input, ee.active, &mut first, &mut last);
            active = ee.active;
        }
        crate::guard::call_host(|eb| {
            sift_rs_un_elem_eval_chunks(SiftRsUnElemEvalChunksArgs {
                nsteps: ee.nsteps,
                ev,
                lo,
                hi,
                active,
                keep,
                cb_ctx: ee_ptr.cast(),
                step_cb: eval_step_cb,
                err: eb,
            })
        })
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
        er.arg0 = spec.cast_mut().cast();
        let er_out = er.execute()?;
        let (estate, params, x) = (er_out.arg0, er_out.arg1, (*spec).ext);
        let t = mcxt_alloc(cx, size_of::<SiftAggRowTests>(), true)?.cast::<SiftAggRowTests>();
        (*t).cx = cx;
        (*t).x = x;
        (*t).rs_buf = sift_rs_un_row_tests_buf_new();
        let _ = rs_own(cx, (*t).rs_buf.cast(), sift_rs_un_row_tests_buf_drop)?;
        let n_tq = list_len((*x).test_quals.cast())?;
        for k in 0..n_tq as usize {
            let tq = list_nth((*x).test_quals.cast(), k as i32)?;
            let parts = list_nth(tq.cast(), 0)?;
            for pi in 0..list_len(parts.cast())? {
                let quals = list_nth(parts.cast(), pi)?;
                let idx = (*t).nparts[k] as usize;
                (*t).nparts[k] += 1;
                (*t).ee[k][idx] = if !quals.is_null() {
                    elem_eval_open_exec(cx, quals.cast(), params.cast(), estate.cast())?
                } else {
                    ptr::null_mut()
                };
            }
            let or_list = list_nth(tq.cast(), 2)?;
            for oi in 0..list_len(or_list.cast())? {
                let arms = list_nth(or_list.cast(), oi)?;
                let eval_ptr = if !arms.is_null() {
                    elem_eval_open_exec(
                        cx,
                        list_make1(unnest_or_arms_inner(arms.cast())?)?.cast(),
                        params.cast(),
                        estate.cast(),
                    )?
                    .cast()
                } else {
                    ptr::null_mut()
                };
                (*t).ors[k] = lappend((*t).ors[k].cast(), eval_ptr)?.cast();
            }
            (*t).n_ors[k] = list_len((*t).ors[k].cast())?;
            let tq_len = list_len(tq.cast())?;
            if tq_len > 3 {
                let fourth = list_nth(tq.cast(), 3)?;
                if !fourth.is_null() {
                    let fifth = if tq_len > 4 {
                        list_nth(tq.cast(), 4)?
                    } else {
                        ptr::null_mut()
                    };
                    (*t).dim_res[k] = dim_test_open_inner(
                        cx,
                        x,
                        (*x).test[k].dim,
                        (*x).test[k].ndims,
                        fourth,
                        fifth.cast(),
                        params,
                    )?;
                }
            }
        }
        Ok(t.cast())
    })
}
pub unsafe extern "C" fn sift_agg_row_tests_bind_dims(
    t_ptr: *mut SiftAggRowTests,
    star: *const c_void,
    slot: Option<unsafe extern "C" fn(*mut c_void, *const CSiftAggCol) -> c_int>,
    arg: *mut c_void,
) {
    pg_call(|| unsafe {
        let t = &mut *t_ptr;
        t.star = star;
        let x = &*t.x;
        for k in 0..x.ntests as usize {
            if !t.dim_res[k].is_null() && x.test[k].dim >= 0 {
                dim_test_bind_inner(DimTestBindInnerArgs {
                    cx: t.cx,
                    x_ptr: t.x,
                    dr_ptr: t.dim_res[k],
                    xt_dim: x.test[k].dim,
                    slot,
                    arg: arg.cast(),
                    rcol_slot: t.rcol_slot.as_mut_ptr(),
                    main_key_slot: &mut t.main_key_slot,
                })?;
            }
        }
        Ok(())
    });
}
unsafe fn eval_part_cb(
    arg: *mut c_void,
    k: c_int,
    i: c_int,
    ev: *const CSiftVec,
    lo: u32,
    hi: u32,
    keep: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _f = || {
            let t = &*arg.cast::<SiftAggRowTests>();
            let ee = t.ee[k as usize][i as usize];
            if !ee.is_null() {
                elem_eval_inner(ee, ev, lo, hi, ptr::null(), keep)?;
            } else {
                let start = (lo / 64) as usize;
                let end = hi.div_ceil(64) as usize;
                ptr::write_bytes(keep.add(start), 0xff, end.saturating_sub(start));
            }
            Ok(())
        };
        crate::guard::run_ffi(err, _f)
    }
}
unsafe fn eval_or_arm_cb(
    arg: *mut c_void,
    k: c_int,
    g_idx: c_int,
    ev: *const CSiftVec,
    lo: u32,
    hi: u32,
    any: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _f = || {
            let t = &*arg.cast::<SiftAggRowTests>();
            let arms = list_nth((t.ors[k as usize]).cast(), g_idx)?.cast::<SiftAggElemEval>();
            if !arms.is_null() {
                elem_eval_inner(arms, ev, lo, hi, ptr::null(), any)?;
            }
            Ok(())
        };
        crate::guard::run_ffi(err, _f)
    }
}
unsafe fn eval_dim_cb(
    arg: *mut c_void,
    k: c_int,
    ev: *const CSiftVec,
    col: *const CSiftVec,
    par: *const u32,
    row: u32,
    lo: u32,
    hi: u32,
    keep: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _f = || {
            let t = &mut *arg.cast::<SiftAggRowTests>();
            let dr = t.dim_res[k as usize];
            if !dr.is_null() {
                dim_test_eval_inner(DimTestEvalInnerArgs {
                    x_ptr: t.x,
                    star: t.star.cast(),
                    dr_ptr: dr,
                    rcol_slot: t.rcol_slot.as_ptr(),
                    main_key_slot: &t.main_key_slot,
                    row_idx: t.row_idx.as_mut_ptr(),
                    keep,
                    ev,
                    col,
                    par,
                    row,
                    lo,
                    hi,
                })?;
            }
            Ok(())
        };
        crate::guard::run_ffi(err, _f)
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
        let t = &mut *t_ptr.cast::<SiftAggRowTests>();
        crate::guard::call_host(|eb| {
            sift_rs_un_row_tests_eval_mask(SiftRsUnRowTestsEvalMaskArgs {
                buf_ptr: t.rs_buf.cast(),
                x_ptr: t.x,
                nparts: t.nparts.as_ptr(),
                n_ors: t.n_ors.as_ptr(),
                streams_in: input,
                col,
                outer,
                rows,
                test_mask,
                yes,
                known,
                cb_ctx: t_ptr.cast(),
                part_cb: eval_part_cb,
                or_cb: eval_or_arm_cb,
                dim_cb: eval_dim_cb,
                err: eb,
            })
        })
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
        let t = &mut *t_ptr;
        let mut passed = false;
        let late_idx: c_int = sift_pg_base::guard::host_out(-1, |output, eb| {
            sift_rs_un_row_test_one(SiftRsUnRowTestOneArgs {
                buf_ptr: t.rs_buf.cast(),
                x_ptr: t.x,
                k,
                nparts_k: t.nparts[k as usize],
                n_ors_k: t.n_ors[k as usize],
                ev,
                nel,
                outer,
                col,
                row,
                late_ptrs: late.cast(),
                cb_ctx: t_ptr.cast(),
                part_cb: eval_part_cb,
                or_cb: eval_or_arm_cb,
                dim_cb: eval_dim_cb,
                passed_out: &mut passed,
                late_err_idx_out: output,
                err: eb,
            })
        })?;
        if late_idx >= 0 {
            let ed = *late.add(late_idx as usize);
            if !err_out.is_null() {
                *err_out = ed;
                return Ok(false);
            }
            throw_errdata(ed.cast())?;
        }
        Ok(passed)
    })
}
fn test_required(x: &CSiftAggExt, k: c_int) -> Result<bool, SiftError> {
    if x.test[k as usize].need == 1 {
        return Ok(true);
    }
    for i in 0..list_len(x.r#where.cast())? {
        let q = list_nth(x.r#where.cast(), i)?;
        let qn = node_inspect(q)?;
        if qn.tag == TAG_OPEXPR && qn.u32s[0] == BOOLEAN_EQUAL_OPERATOR {
            let v = node_inspect(list_nth(qn.ptrs[0].cast(), 0)?)?;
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
fn part_equalities(
    quals: *const sift_abi::PgList,
    mut eqs: *mut sift_abi::PgList,
) -> Result<*mut sift_abi::PgList, SiftError> {
    for i in 0..list_len(quals.cast())? {
        let q = list_nth(quals.cast(), i)?;
        let qn = node_inspect(q)?;
        if qn.tag == TAG_LIST {
            break;
        }
        if qn.tag == TAG_OPEXPR && list_len(qn.ptrs[0].cast())? == 2 {
            let v = node_inspect(list_nth(qn.ptrs[0].cast(), 0)?)?;
            let c = node_inspect(list_nth(qn.ptrs[0].cast(), 1)?)?;
            if v.tag == TAG_VAR
                && v.i32s[1] >= SIFT_AGG_ELEM_VATT
                && v.i32s[1] < SIFT_AGG_ELEM_VATT + SIFT_AGG_XELEM_COLS as i32
                && c.tag == TAG_CONST
                && c.i32s[2] == 0
                && qn.u32s[0] < FIRST_NORMAL_OID
            {
                let mut cr = requests::JoinSupport::default();
                cr.u32s[0] = qn.u32s[0];
                cr.u32s[1] = v.u32s[0];
                if cr.execute()?.u64s[0] != 0 {
                    eqs = lappend(eqs.cast(), q)?.cast();
                }
            }
        }
    }
    Ok(eqs)
}
pub unsafe extern "C" fn sift_agg_ext_required_elems(
    x_ptr: *const CSiftAggExt,
    s: c_int,
    calls: *mut bool,
) -> *mut sift_abi::PgList {
    pg_call_ret(ptr::null_mut(), || unsafe {
        let (x, mut eqs) = (&*x_ptr, ptr::null_mut());
        *calls = false;
        if s == 0 && !x.elem.left && !x.elem_where.is_null() {
            eqs = part_equalities(x.elem_where.cast(), eqs)?;
            *calls = !eqs.is_null();
        }
        for k in 0..list_len(x.test_quals.cast())? {
            let tq = list_nth(x.test_quals.cast(), k)?;
            let n = list_len(eqs.cast())?;
            if x.test[k as usize].stream == s && test_required(x, k)? {
                let parts = list_nth(tq.cast(), 0)?;
                for pi in 0..list_len(parts.cast())? {
                    eqs = part_equalities(list_nth(parts.cast(), pi)?.cast(), eqs)?;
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
        let vn = node_inspect(list_nth(eqn.ptrs[0].cast(), 0)?)?;
        let c = (vn.i32s[1] - SIFT_AGG_ELEM_VATT) as usize;
        if el.image != 0 || el.col_kind[c] || el.col_leaf[c] < 0 {
            return Ok(false);
        }
        let mut r = requests::PlanOutput::default();
        r.i32s[0] = 5;
        r.i32s[1] = el.col_leaf[c];
        r.arg0 = eq.cast_mut().cast();
        r.arg1 = p.cast();
        r.arg2 = v.cast();
        Ok(r.execute()?.u64s[0] != 0)
    })
}
