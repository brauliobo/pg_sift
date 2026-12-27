//! Full Rust implementation of `src/agg/qual/{bqual,pg,qual}.h` and
//! `src/agg/ffi.h`, replacing `agg_plan_qual.c` (995 LOC).

use core::ffi::{c_int, c_void};
use core::ptr;
use core::slice;

use sift_abi::agg::{
    SAGG_C_BOOL, SAGG_C_DATUM, SAGG_C_F64, SAGG_C_I32, SAGG_C_I64, SAGG_C_NONE, SAGG_C_TEXT,
    SIFT_VEC_WORDS,
};
use sift_abi::pg::{
    BOOLOID, DATEOID, FLOAT4OID, FLOAT8OID, INT2OID, INT4OID, INT8OID, NUMERICOID, TEXTOID,
    TIMESTAMPOID, TIMESTAMPTZOID, VARCHAROID,
};
use sift_host::SiftError;

use crate::hooks::expr_eval_dispatch;
use crate::hooks::expr_plan_run;
use crate::hooks::pg_list;
use crate::hooks::{pg_bool, pg_children_iter, pg_op};
use crate::plan::abi::unnest::CSiftAggInCol;
use crate::plan::expr::compile::{pgexpr_exec, pgexpr_renumber};
use crate::plan::expr::lower::CSiftAggInput;
use crate::plan::s1::host::{S1Io, pg_list_op, s1_ast_6, s1_ast_q, s1_bms, s1_exec_q};
use sift_abi::agg::{SVEC_BOOL, SVEC_DATUM, SVEC_F64, SVEC_I32, SVEC_I64, SVEC_STRVIEW};
use sift_col_am::qual_pipeline::{run_plan_optional, run_specialize_optional, run_split_quals};
use sift_pg_agg_abi::agg::CSiftAggSpec;
use sift_pg_agg_abi::f2_agg_two_core::CSiftAggPgIn;
use sift_pg_agg_abi::sys_crt_expr_eval::{CSiftAggPgExpr, MAX_COLS};
use sift_pg_agg_abi::vector::{CSiftBatchSel, CSiftVec};
use sift_pg_agg_exec::shared::plan_node_misc::CSiftAggExec;

use crate::plan::qual::batch_keys::{
    apply_pgqual_bool_mask, bq_clause_stage, bq_input_pos, bq_plan_stage, finish_batch_sel,
    qual_eval_null_test, qual_like_exact_bytes, qual_private_strategy, source_take_rows_mask,
};
use crate::plan::qual::batch_pipe::{RustBq, S1QualPipeHost, bq_filter, bq_open};

pub use crate::plan::consts::SIFT_AGG_BQ_RELID_WORD as SIFT_AGG_BQ_RELID;
const SIFT_BQ_VX: i32 = 1;
#[allow(unused_imports)]
use crate::abi::consts::SIFT_AGG_JF8_VATT;
#[allow(unused_imports)]
use crate::abi::consts::SIFT_AGG_JINT_VATT;
#[allow(unused_imports)]
use crate::abi::consts::SIFT_AGG_JPRES_VATT;
use crate::plan::consts::SIFT_AGG_SCALE_DATUM_ATTNO as SIFT_AGG_SCALE_DATUM;
use crate::plan::consts::{
    IS_NULL_TEST, OR_EXPR, PARAM_EXTERN_WORD as PARAM_EXTERN, SIFT_AGG_JVIRT_VATT, TAG_BOOLEXPR,
    TAG_CONST, TAG_NULLTEST, TAG_OPEXPR,
};
use crate::plan::consts::{TAG_PARAM, TAG_VAR};

#[repr(C)]
struct CSiftAggBatchHead {
    n: u16,
    col: *const CSiftVec,
    masks: *const c_void,
    mask: *const u64,
}

struct RustQualSource {
    bq: *mut RustBq,
    inp: CSiftAggInput,
    held: [CSiftVec; MAX_COLS],
    sel: CSiftBatchSel,
    mask: [u64; SIFT_VEC_WORDS],
}

/// # Safety
/// `p` must be null or from `Box::into_raw(Box::new(RustQualSource))`.
unsafe extern "C" fn drop_qual_source(p: *mut c_void) {
    if !p.is_null() {
        // SAFETY: created by `Box::into_raw` in `entry 116`.
        let _ = unsafe { Box::from_raw(p.cast::<RustQualSource>()) };
    }
}

#[inline]
fn agg_class_of(t: u32) -> u32 {
    match t {
        INT2OID | INT4OID | DATEOID => SAGG_C_I32,
        INT8OID | TIMESTAMPOID | TIMESTAMPTZOID => SAGG_C_I64,
        FLOAT4OID | FLOAT8OID => SAGG_C_F64,
        BOOLOID => SAGG_C_BOOL,
        TEXTOID | VARCHAROID => SAGG_C_TEXT,
        _ => SAGG_C_NONE,
    }
}

#[inline]
fn result_vec_type_of(t: u32) -> u32 {
    match t {
        INT2OID | INT4OID | DATEOID => SVEC_I32,
        INT8OID | TIMESTAMPOID | TIMESTAMPTZOID => SVEC_I64,
        FLOAT4OID | FLOAT8OID => SVEC_F64,
        BOOLOID => SVEC_BOOL,
        TEXTOID | VARCHAROID => SVEC_STRVIEW,
        _ => SVEC_DATUM,
    }
}

#[inline]
fn vatt_raises(att: i32) -> bool {
    (att >= SIFT_AGG_JF8_VATT && att < SIFT_AGG_JPRES_VATT) || att >= SIFT_AGG_JINT_VATT
}

#[derive(Debug)]
pub struct RustPgQual {
    x: *mut CSiftAggPgExpr,
    slots: Vec<c_int>,
}

/// # Safety
/// `p` must be null or from `Box::into_raw(Box::new(RustPgQual))`.
unsafe extern "C" fn drop_pgqual(p: *mut c_void) {
    if !p.is_null() {
        // SAFETY: created by `Box::into_raw` in `pgqual_open`.
        let _ = unsafe { Box::from_raw(p.cast::<RustPgQual>()) };
    }
}

fn add_input_col(inp: &mut CSiftAggInput, att: i16, typid: u32, vec_ty: u32, scale: i16) -> c_int {
    let idx = inp.ncols as usize;
    inp.col[idx] = CSiftAggInCol {
        attno: att,
        typid,
        r#type: vec_ty,
        scale,
        ..CSiftAggInCol::default()
    };
    inp.ncols += 1;
    idx as c_int
}

fn find_input_col(inp: &CSiftAggInput, att: i16) -> Option<c_int> {
    (0..(inp.ncols as usize))
        .find(|&k| inp.col[k].attno == att)
        .map(|k| k as c_int)
}

fn pgqual_add_col(in_ptr: u64, var: u64) -> Result<c_int, SiftError> {
    let vp = pg_op(10, var, 0, 0)?;
    let varattno = ((vp >> 16) & 0xffff) as i16;
    let vartype = pg_op(10, var, 0, 1)? as u32;
    // SAFETY: `in_ptr` is a valid `CSiftAggInput`.
    let inp = unsafe { &mut *(in_ptr as usize as *mut CSiftAggInput) };
    let vatt = i32::from(varattno);
    if vatt >= SIFT_AGG_JVIRT_VATT {
        if let Some(k) = find_input_col(inp, varattno) {
            return Ok(k);
        }
        if (inp.ncols as usize) >= inp.col.len() {
            return Ok(-1);
        }
        return Ok(add_input_col(
            inp,
            varattno,
            vartype,
            result_vec_type_of(vartype),
            0,
        ));
    }
    let ks = if inp.is_table || inp.nkeys <= 0 {
        &[][..]
    } else {
        &inp.keys[..(inp.nkeys as usize).min(inp.keys.len())]
    };
    let pos = bq_input_pos(inp.is_table, inp.nkeys, ks, varattno);
    if pos < 0 {
        return Ok(-1);
    }
    let att = (pos + 1) as i16;
    if let Some(k) = find_input_col(inp, att) {
        return Ok(k);
    }
    if (inp.ncols as usize) >= inp.col.len() {
        return Ok(-1);
    }
    let cls0 = agg_class_of(vartype);
    let datum = vartype == NUMERICOID || cls0 == SAGG_C_NONE;
    let cls = if datum { SAGG_C_DATUM } else { cls0 };
    if s1_ast_6(
        30,
        [in_ptr, u64::from(vartype), u64::from(cls), 0, 0, 0],
        1,
        i64::from(att),
    )?[0]
        == 0
    {
        return Ok(-1);
    }
    let (vty, sc) = if datum {
        (SVEC_DATUM, SIFT_AGG_SCALE_DATUM)
    } else {
        (result_vec_type_of(vartype), 0)
    };
    Ok(add_input_col(inp, att, vartype, vty, sc))
}

fn pgqual_open_expr(cx: u64, ps: u64, e: u64, vars: u64) -> Result<*mut CSiftAggPgExpr, SiftError> {
    let n = pg_op(1, vars, 0, 0)? as usize;
    let mut pin = vec![CSiftAggPgIn { typid: 0, scale: 0 }; n.max(1)];
    for i in 0..n {
        let v = pg_op(2, vars, 0, i as i64)?;
        let vt = pg_op(10, v, 0, 1)? as u32;
        let sc = if vt == NUMERICOID {
            let vm = pg_op(6, v, 0, 1)? as i32;
            s1_ast_6(30, [u64::from(vt), vm as u32 as u64, 0, 0, 0, 0], 2, 0)?[0] as i32
        } else {
            0
        };
        pin[i] = CSiftAggPgIn {
            typid: vt,
            scale: sc,
        };
    }
    let renum = pgexpr_renumber(e, SIFT_AGG_BQ_RELID, 0, vars)?;
    let mut io = S1Io {
        a: [cx, ps, renum, pin.as_ptr() as usize as u64, 0, 0],
        i: [n as i64, 0, 0, 0],
        f: [0.0; 4],
        out: [0; 4],
    };
    crate::plan::expr::compile::dispatch(35, &mut io)?;
    Ok(io.out[0] as usize as *mut CSiftAggPgExpr)
}

fn pgqual_conj(quals: u64) -> Result<(u64, u64), SiftError> {
    let cp = pg_list_op(7, [quals, 0, 0, 0, 0, 0])?;
    let e = pg_op(7, cp, 0, 1)?;
    // SAFETY: `pgx` unused for mode 5 (`collect_vars`).
    let (vars, _, ok) =
        unsafe { expr_plan_run(5, e, SIFT_AGG_BQ_RELID, 0, false, ptr::null_mut()) }?;
    if !ok {
        return Err(SiftError::InvalidParam {
            msg: "the batch quals of the aggregate scan read too many columns".into(),
        });
    }
    Ok((e, vars))
}

#[inline]
pub fn register_owned_drop(cx: u64, old: u64, raw: u64, drop_fn: u64) -> Result<(), SiftError> {
    let _ = s1_exec_q(6, cx, raw, drop_fn, 0, 10)?;
    let _ = s1_exec_q(1, old, 0, 0, 0, 7)?;
    Ok(())
}

pub fn pgqual_open(
    cx: u64,
    quals: u64,
    in_ptr: u64,
    prepared: *mut CSiftAggPgExpr,
) -> Result<*mut RustPgQual, SiftError> {
    let old = s1_exec_q(1, cx, 0, 0, 0, 7)?[0];
    let (e, vars) = pgqual_conj(quals)?;
    let n = pg_op(1, vars, 0, 0)? as usize;
    let mut slots = Vec::with_capacity(n);
    for i in 0..n {
        let sl = pgqual_add_col(in_ptr, pg_op(2, vars, 0, i as i64)?)?;
        if sl < 0 {
            let _ = s1_exec_q(1, old, 0, 0, 0, 7)?;
            return Err(SiftError::InvalidParam {
                msg: "the scan decodes the columns of its batch quals".into(),
            });
        }
        slots.push(sl);
    }
    let x = if !prepared.is_null() {
        prepared
    } else {
        pgqual_open_expr(cx, 0, e, vars)?
    };
    let raw = Box::into_raw(Box::new(RustPgQual { x, slots }));
    register_owned_drop(
        cx,
        old,
        raw as usize as u64,
        drop_pgqual as *const () as usize as u64,
    )?;
    Ok(raw)
}

pub fn pgqual_filter(
    q_ptr: *mut RustPgQual,
    bs_ptr: *mut CSiftBatchSel,
    src: *const *const CSiftVec,
) -> Result<(), SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let (q, bs) = (&*q_ptr, &mut *bs_ptr);
        if bs.n_active == 0 {
            return Ok(());
        }
        let mut inputs = [ptr::null::<CSiftVec>(); MAX_COLS];
        for (i, &sl) in q.slots.iter().enumerate() {
            inputs[i] = *src.add(sl as usize);
        }
        let (res_native, restype) = ((*q.x).res_native, (*q.x).restype);
        let rvt = if res_native {
            s1_ast_q(21, u64::from(restype), 0, 0, 0, 0)?[1] as u32
        } else {
            SVEC_DATUM
        };

        expr_eval_dispatch(
            3,
            q.x,
            inputs.as_ptr(),
            bs,
            ptr::null_mut(),
            ptr::null(),
            0,
            ptr::null_mut(),
            rvt,
        )?;
        apply_pgqual_bool_mask(bs, (*q.x).isnull.as_ptr(), (*q.x).vals.as_ptr());

        Ok(())
    }
}

fn pgqual_plan_ok(root: u64, in_ptr: u64, clause: u64) -> Result<bool, SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        if (pg_op(6, clause, 0, 0)? as u32) != BOOLOID {
            return Ok(false);
        }
        if !expr_plan_run(4, root, clause, 0, true, ptr::null_mut())?.2 {
            return Ok(false);
        }
        let (vars, _, vok) =
            expr_plan_run(5, clause, SIFT_AGG_BQ_RELID, 0, false, ptr::null_mut())?;
        if !vok {
            return Ok(false);
        }
        let mut sc = *(in_ptr as usize as *const CSiftAggInput);
        let sc_ptr = (&raw mut sc) as usize as u64;
        let n = pg_op(1, vars, 0, 0)? as i64;
        let mut ok = true;
        for i in 0..n {
            if pgqual_add_col(sc_ptr, pg_op(2, vars, 0, i)?)? < 0 {
                ok = false;
                break;
            }
        }
        Ok(ok)
    }
}

fn tree_reads_numeric(root: u64) -> Result<bool, SiftError> {
    if root == 0 {
        return Ok(false);
    }
    let mut stack = vec![root];
    while let Some(n) = stack.pop() {
        if pg_op(9, n, 0, 0)? == TAG_VAR
            && (pg_op(10, n, 0, 1)? as u32) == NUMERICOID
            && (pg_op(6, n, 0, 1)? as i32) >= 0
        {
            return Ok(true);
        }
        for ch in pg_children_iter(n, 0, 0, false)? {
            stack.push(ch);
        }
    }
    Ok(false)
}

fn tree_reads_raising(root: u64) -> Result<bool, SiftError> {
    if root == 0 {
        return Ok(false);
    }
    let mut stack = vec![root];
    while let Some(n) = stack.pop() {
        if pg_op(9, n, 0, 0)? == TAG_VAR {
            let att = ((pg_op(10, n, 0, 0)? >> 16) & 0xffff) as i16;
            if vatt_raises(i32::from(att)) {
                return Ok(true);
            }
        }
        for ch in pg_children_iter(n, 0, 0, false)? {
            stack.push(ch);
        }
    }
    Ok(false)
}

pub fn bq_machine_eligible(clause: u64) -> Result<bool, SiftError> {
    Ok(!pg_bool(8, clause, 0, 1)? && !pgexpr_exec(clause)? && !tree_reads_numeric(clause)?)
}

pub fn bq_machine_runs(in_ptr: u64, clause: u64) -> Result<bool, SiftError> {
    if !bq_machine_eligible(clause)? {
        return Ok(false);
    }
    let ql = pg_list_op(5, [clause, 0, 0, 0, 0, 0])?;
    Ok(s1_ast_q(30, 0, ql, in_ptr, 0, 4)?[0] != 0)
}

pub fn bq_text_slot(in_ptr: u64, clause: u64, tq_out: u64) -> Result<c_int, SiftError> {
    Ok(s1_ast_q(30, in_ptr, clause, tq_out, 0, 6)?[0] as i64 as c_int)
}

pub fn bq_step(clause: u64) -> Result<i64, SiftError> {
    if pgexpr_exec(clause)? {
        return Ok(0);
    }
    Ok(s1_ast_6(30, [clause, 0, 0, 0, 0, 0], 6, 1)?[0] as i64)
}

pub fn bq_plan_ok(root: u64, in_ptr: u64, clause: u64) -> Result<bool, SiftError> {
    // SAFETY: `in_ptr` is a valid `CSiftAggInput`.
    let mut sc = unsafe { *(in_ptr as usize as *const CSiftAggInput) };
    let has_t = bq_text_slot((&raw mut sc) as usize as u64, clause, 0)? >= 0;
    Ok(has_t || bq_machine_runs(in_ptr, clause)? || pgqual_plan_ok(root, in_ptr, clause)?)
}

fn bq_clause_stage_impl(in_ptr: u64, clause: u64) -> Result<c_int, SiftError> {
    // SAFETY: `in_ptr` is a valid `CSiftAggInput`.
    let mut sc = unsafe { *(in_ptr as usize as *const CSiftAggInput) };
    let has_t = bq_text_slot((&raw mut sc) as usize as u64, clause, 0)? >= 0;
    let step_pos = !has_t && bq_step(clause)? > 0;
    let has_pgx = !has_t && !step_pos && pgexpr_exec(clause)?;
    let mach = !has_t && !step_pos && !has_pgx && bq_machine_runs(in_ptr, clause)?;
    Ok(bq_clause_stage(has_t, step_pos, has_pgx, mach))
}

fn null_test_arg(n: u64) -> Result<Option<(u64, u64)>, SiftError> {
    if n == 0 || pg_op(9, n, 0, 0)? != TAG_NULLTEST {
        return Ok(None);
    }
    let nf = pg_op(15, n, 0, 0)?;
    if ((nf >> 8) & 1) != 0 {
        return Ok(None);
    }
    let arg = pg_op(5, pg_op(15, n, 0, 1)?, 0, 0)?;
    Ok(Some((nf & 0xff, arg)))
}

pub fn eval_null_test(guard: u64, params: u64) -> Result<Option<bool>, SiftError> {
    let Some((tt, arg)) = null_test_arg(guard)? else {
        return Ok(None);
    };
    let tag = pg_op(9, arg, 0, 0)?;
    if tag == TAG_CONST {
        let isnull = (pg_op(11, arg, 0, 0)? >> 32) != 0;
        return Ok(Some(qual_eval_null_test(tt == IS_NULL_TEST, isnull)));
    }
    if tag == TAG_PARAM && (pg_op(19, arg, 0, 0)? & 0xff) == PARAM_EXTERN {
        let res = s1_ast_q(8, arg, 0, params, 0, 0)?;
        if res[0] == 1 {
            return Ok(Some(qual_eval_null_test(tt == IS_NULL_TEST, res[2] != 0)));
        }
    }
    Ok(None)
}

pub fn sq_text_clause(clause: u64, relid: u64) -> Result<bool, SiftError> {
    let vars = s1_bms(12, clause, 0, 0)?;
    if vars == 0 || pg_bool(8, clause, 0, 0)? || s1_ast_q(30, clause, 0, 0, 0, 16)?[0] != 0 {
        return Ok(false);
    }
    let n = pg_op(1, vars, 0, 0)? as i64;
    for i in 0..n {
        let v = pg_op(2, vars, 0, i)?;
        let vp = pg_op(10, v, 0, 0)?;
        let vno = vp & 0xffff;
        let vls = (vp >> 32) & 0xffff;
        let vt = pg_op(10, v, 0, 1)? as u32;
        if vno != relid || vls != 0 || (vt != TEXTOID && vt != VARCHAROID) {
            return Ok(false);
        }
    }
    Ok(true)
}

fn bq_uncast(quals: u64) -> Result<u64, SiftError> {
    let n = pg_op(1, quals, 0, 0)? as i64;
    let mut kept = Vec::new();
    for i in 0..n {
        let q = pg_op(2, quals, 0, i)?;
        if !tree_reads_raising(q)? {
            kept.push(q);
        }
    }
    if (kept.len() as i64) < n {
        pg_list(&kept)
    } else {
        Ok(0)
    }
}

pub fn dispatch(entry: u32, r: &mut S1Io) -> Result<(), SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        match entry {
            90 => r.out[0] = u64::from(pgqual_plan_ok(r.a[0], r.a[1], r.a[2])?),
            91 => {
                let (cx, ps, quals, ordered) = (r.a[0], r.a[1], r.a[2], r.i[0] != 0);
                let old = s1_exec_q(1, cx, 0, 0, 0, 7)?[0];
                let n = pg_op(1, quals, 0, 0)? as i64;
                let mut xq = Vec::new();
                for i in 0..n {
                    let cl = pg_op(2, quals, 0, i)?;
                    if pgexpr_exec(cl)? {
                        xq.push(cl);
                    }
                }
                let mut x = ptr::null_mut();
                if !xq.is_empty() {
                    let target = if ordered { quals } else { pg_list(&xq)? };
                    let (e, vars) = pgqual_conj(target)?;
                    x = pgqual_open_expr(cx, ps, e, vars)?;
                }
                let _ = s1_exec_q(1, old, 0, 0, 0, 7)?;
                r.out[0] = x as usize as u64;
            }
            92 => {
                r.out[0] = pgqual_open(
                    r.a[0],
                    r.a[1],
                    r.a[2],
                    r.a[3] as usize as *mut CSiftAggPgExpr,
                )? as usize as u64;
            }
            93 => pgqual_filter(
                r.a[0] as usize as *mut RustPgQual,
                r.a[1] as usize as *mut CSiftBatchSel,
                r.a[2] as usize as *const *const CSiftVec,
            )?,
            94 => {
                let (root, in_ptr, clause) = (r.a[0], r.a[1], r.a[2]);
                let mut sc = *(in_ptr as usize as *const CSiftAggInput);
                let has_text = bq_text_slot((&raw mut sc) as usize as u64, clause, 0)? >= 0;
                let has_pgx = !has_text && pgexpr_exec(clause)?;
                let step_pos = !has_text && !has_pgx && bq_step(clause)? > 0;
                let mach = !has_text && !has_pgx && bq_machine_runs(in_ptr, clause)?;
                let pg_ok = !has_text && !mach && pgqual_plan_ok(root, in_ptr, clause)?;
                r.out[0] =
                    i64::from(bq_plan_stage(has_text, has_pgx, pg_ok, step_pos, mach)) as u64;
            }
            95 => r.out[0] = u64::from(bq_plan_ok(r.a[0], r.a[1], r.a[2])?),
            96 => r.out[0] = bq_step(r.a[0])? as u64,
            97 => r.out[0] = i64::from(bq_clause_stage_impl(r.a[0], r.a[1])?) as u64,
            98 => {
                let (in_ptr, quals) = (r.a[0], r.a[1]);
                let n = pg_op(1, quals, 0, 0)? as i64;
                let mut mach = Vec::new();
                for i in 0..n {
                    let cl = pg_op(2, quals, 0, i)?;
                    if bq_clause_stage_impl(in_ptr, cl)? == SIFT_BQ_VX {
                        mach.push(cl);
                    }
                }
                if mach.is_empty() {
                    r.out[0] = 1;
                } else {
                    let cur = s1_exec_q(1, 0, 0, 0, 0, 11)?[0];
                    let tr = s1_exec_q(
                        1,
                        cur,
                        c"sift batch qual stage probe".as_ptr() as usize as u64,
                        0,
                        0,
                        6,
                    )?[0];
                    let ok = s1_ast_q(30, tr, pg_list(&mach)?, in_ptr, 1, 4)?[0] != 0;
                    let _ = s1_exec_q(1, tr, 0, 0, 0, 3)?;
                    r.out[0] = u64::from(ok);
                }
            }
            99 => {
                let (in_ptr, clause) = (r.a[0], r.a[1]);
                let mut sc = *(in_ptr as usize as *const CSiftAggInput);
                let has_t = bq_text_slot((&raw mut sc) as usize as u64, clause, 0)? >= 0;
                r.out[0] = u64::from(
                    !has_t && (pgexpr_exec(clause)? || !bq_machine_runs(in_ptr, clause)?),
                );
            }
            100 => {
                let (ix, vqual) = (r.a[0], r.a[1]);
                if vqual == 0 {
                    r.out[0] = 0;
                    return Ok(());
                }
                let mut inp: CSiftAggInput = core::mem::zeroed();
                let in_ptr = (&raw mut inp) as usize as u64;
                let _ = s1_ast_q(30, ix, in_ptr, 0, 0, 24)?;
                let n = pg_op(1, vqual, 0, 0)? as i64;
                let mut pg = Vec::new();
                for i in 0..n {
                    let c = pg_op(2, vqual, 0, i)?;
                    let mut sc = inp;
                    let has_t = bq_text_slot((&raw mut sc) as usize as u64, c, 0)? >= 0;
                    if !has_t && (pgexpr_exec(c)? || !bq_machine_runs(in_ptr, c)?) {
                        pg.push(c);
                    }
                }
                r.out[0] = pg_list(&pg)?;
            }
            101 => {
                let prep = if r.a[5] != 0 {
                    (*(r.a[5] as usize as *const CSiftAggExec)).qual.cast()
                } else {
                    ptr::null_mut()
                };
                r.out[0] = bq_open(r.a[0], r.a[1], r.a[2], r.a[3], r.a[4], prep, r.i[0] != 0)?
                    as usize as u64;
            }
            102 => r.out[0] = bq_uncast(r.a[0])?,
            103 => {
                let u = bq_uncast(r.a[1])?;
                if u == 0 {
                    r.out[0] = 0;
                } else {
                    let prep = if r.a[5] != 0 {
                        (*(r.a[5] as usize as *const CSiftAggExec))
                            .qual_uncast
                            .cast()
                    } else {
                        ptr::null_mut()
                    };
                    let bq = bq_open(r.a[0], u, r.a[2], r.a[3], r.a[4], prep, r.i[0] != 0)?;
                    let _ = pg_list_op(9, [u, 0, 0, 0, 0, 0])?;
                    r.out[0] = bq as usize as u64;
                }
            }
            104 => bq_filter(
                r.a[0] as usize as *mut RustBq,
                r.a[1] as usize as *mut CSiftBatchSel,
            )?,
            105 => {
                let bq = &mut *(r.a[0] as usize as *mut RustBq);
                bq.first_unsafe = r.i[0] as c_int;
                bq.end_unsafe = r.i[1] as c_int;
            }
            106 => {
                if r.a[0] == 0 {
                    r.out[0] = 0;
                    return Ok(());
                }
                let (bq, next) = (
                    &*(r.a[0] as usize as *const RustBq),
                    &mut *(r.a[1] as usize as *mut c_int),
                );
                while (*next as usize) < bq.texts.len() {
                    let t = &bq.texts[*next as usize];
                    *next += 1;
                    if t.clause_index < bq.first_unsafe || t.clause_index >= bq.end_unsafe {
                        let att = (*(bq.in_ptr as usize as *const CSiftAggInput)).col
                            [t.slot as usize]
                            .attno;
                        *(r.a[2] as usize as *mut i16) = att;
                        r.out[0] = t.q_ptr;
                        return Ok(());
                    }
                }
                r.out[0] = 0;
            }
            107 => {
                let neg = pg_op(25, r.a[0], 0, 13)? as u32;
                r.out[0] = if neg != 0 {
                    let st = pg_op(25, u64::from(neg), r.a[1], 14)? as i32;
                    i64::from(qual_private_strategy(st)) as u64
                } else {
                    0
                };
            }
            108 => {
                let ci = pg_op(11, r.a[0], 0, 0)?;
                if (ci >> 32) != 0 || s1_ast_q(11, 0, 0, 0, 0, 0)?[0] == 0 {
                    r.out[0] = 0;
                    return Ok(());
                }
                let cv = s1_ast_q(5, r.a[0], 0, 0, 0, 0)?[0];
                let dt = s1_exec_q(3, cv, 0, 0, 0, 12)?;
                let bytes = crate::guard::opt_slice(dt[0] as usize as *const u8, dt[1] as usize);
                r.out[0] = u64::from(qual_like_exact_bytes(bytes));
            }
            109 => {
                let (ps, jsonqual, index, quals, extra) = (r.a[0], r.a[1], r.a[2], r.a[3], r.i[0]);
                let outp = r.a[4] as usize as *const u64;
                let n = pg_op(1, quals, 0, 0)? as i64;
                let mut std_l = Vec::new();
                let mut own_l = Vec::new();
                for i in 0..n {
                    let q = pg_op(2, quals, 0, i)?;
                    if pg_op(9, q, 0, 0)? == TAG_OPEXPR {
                        let opno = pg_op(12, q, 0, 0)? as u32;
                        let a0 = pg_op(2, pg_op(12, q, 0, 1)?, 0, 0)?;
                        let vatt = ((pg_op(10, a0, 0, 0)? >> 16) & 0xffff) as i16;
                        if s1_ast_6(
                            30,
                            [index, u64::from(opno), 0, 0, 0, 0],
                            26,
                            i64::from(vatt),
                        )?[0]
                            == 0
                        {
                            own_l.push(q);
                            continue;
                        }
                    }
                    std_l.push(q);
                }
                let njq = pg_op(1, jsonqual, 0, 0)? as i64;
                let cap_extra = own_l.len() as i64 + njq + extra;
                let built = s1_ast_6(
                    30,
                    [
                        ps,
                        index,
                        pg_list(&std_l)?,
                        cap_extra as u64,
                        own_l.len() as u64,
                        0,
                    ],
                    27,
                    0,
                )?;
                let (dst_keys, dst_rt, old_sk) = (built[0], built[1], built[3]);
                let mut at = (built[2] & 0xffff_ffff) as i32;
                let mut nrt = (built[2] >> 32) as i32;
                for i in 0..nrt {
                    let _ = s1_ast_6(30, [dst_rt, i as u64, dst_keys, old_sk, 0, 0], 32, -1)?;
                }
                for &op in &own_l {
                    let added = s1_ast_6(
                        30,
                        [ps, index, op, dst_keys, dst_rt, nrt as u64],
                        32,
                        i64::from(at),
                    )?[0];
                    at += 1;
                    if added != 0 {
                        nrt += 1;
                    }
                }
                let nkeys_ptr = {
                    *(*outp as usize as *mut u64) = dst_keys;
                    let np = *outp.add(1);
                    *(np as usize as *mut c_int) = at;
                    *(*outp.add(2) as usize as *mut u64) = dst_rt;
                    *(*outp.add(3) as usize as *mut c_int) = nrt;
                    np
                };
                let reloid = s1_ast_q(30, index, 0, 0, 0, 34)?[0];
                let mut jio = S1Io {
                    a: [jsonqual, reloid, dst_keys, nkeys_ptr, 0, 0],
                    i: [0; 4],
                    f: [0.0; 4],
                    out: [0; 4],
                };
                crate::plan::qual::jsonb::eval::dispatch(138, &mut jio)?;
            }
            110 => {
                if let Some(res) = eval_null_test(r.a[0], r.a[1])? {
                    r.out[0] = 1;
                    r.out[1] = u64::from(res);
                }
            }
            111 => {
                let cl = r.a[0];
                if pg_op(9, cl, 0, 0)? != TAG_BOOLEXPR || pg_op(14, cl, 0, 0)? != OR_EXPR {
                    return Ok(());
                }
                let args = pg_op(14, cl, 0, 1)?;
                if pg_op(1, args, 0, 0)? != 2 {
                    return Ok(());
                }
                let (a, b) = (pg_op(2, args, 0, 0)?, pg_op(2, args, 0, 1)?);
                let is_p = |x: u64| -> Result<bool, SiftError> {
                    Ok(
                        matches!(null_test_arg(x)?, Some((_, arg)) if pg_op(9, arg, 0, 0)? == TAG_PARAM && (pg_op(19, arg, 0, 0)? & 0xff) == PARAM_EXTERN),
                    )
                };
                if is_p(a)? {
                    r.out[0] = b;
                    r.out[1] = a;
                } else if is_p(b)? {
                    r.out[0] = a;
                    r.out[1] = b;
                }
            }
            112 => {
                if r.a[1] == 0 {
                    return Ok(());
                }
                let spec = &*(r.a[0] as usize as *const CSiftAggSpec);
                let host = S1QualPipeHost {
                    cx: 0,
                    bq: ptr::null_mut(),
                    prepared: ptr::null_mut(),
                    index: r.a[1],
                    spec: ptr::null_mut(),
                    allow_ext_where: false,
                    root: 0,
                    relid: 0,
                    params: 0,
                    split_in: 0,
                    split_out: 0,
                };
                if let Some((extra, out, pn)) =
                    run_plan_optional(&host, spec.vqual as usize as u64, spec.vqual_prune_n)?
                {
                    let cp = pg_list_op(7, [spec.indexqual as usize as u64, 0, 0, 0, 0, 0])?;
                    r.out[0] = 1;
                    r.out[1] = pg_list_op(6, [cp, pg_list(&extra)?, 0, 0, 0, 0])?;
                    r.out[2] = pg_list(&out)?;
                    r.out[3] = pn as u32 as u64;
                }
            }
            113 => {
                let spec = &mut *(r.a[0] as usize as *mut CSiftAggSpec);
                let host = S1QualPipeHost {
                    cx: 0,
                    bq: ptr::null_mut(),
                    prepared: ptr::null_mut(),
                    index: r.a[1],
                    spec: r.a[0] as usize as *mut CSiftAggSpec,
                    allow_ext_where: r.i[0] != 0,
                    root: 0,
                    relid: 0,
                    params: 0,
                    split_in: 0,
                    split_out: 0,
                };
                if let Some((out, pn)) = run_specialize_optional(
                    &host,
                    spec.vqual as usize as u64,
                    spec.vqual_prune_n,
                    r.a[1] != 0,
                )? {
                    spec.vqual = pg_list(&out)? as usize as *mut c_void;
                    spec.vqual_prune_n = pn;
                    r.out[0] = 1;
                }
            }
            114 => {
                let _ = s1_ast_6(30, [r.a[5], 0, 0, 0, 0, 0], 28, 0)?;
                let host = S1QualPipeHost {
                    cx: r.a[0],
                    bq: ptr::null_mut(),
                    prepared: ptr::null_mut(),
                    index: 0,
                    spec: ptr::null_mut(),
                    allow_ext_where: false,
                    root: r.a[1],
                    relid: r.i[0] as u64,
                    params: r.a[3],
                    split_in: r.a[4],
                    split_out: r.a[5],
                };
                r.out[0] = u64::from(run_split_quals(&host, r.a[2])?);
            }
            115 => {
                let (in_ptr, sq) = (r.a[0], r.a[1]);
                let txt = s1_ast_q(30, sq, 0, 0, 0, 29)?[0];
                let n = pg_op(1, txt, 0, 0)? as i64;
                for i in 0..n {
                    let vars = s1_bms(12, pg_op(2, txt, 0, i)?, 0, 0)?;
                    for vi in 0..(pg_op(1, vars, 0, 0)? as i64) {
                        if (s1_ast_q(30, in_ptr, pg_op(2, vars, 0, vi)?, 0, 0, 30)?[0] as i64
                            as i32)
                            < 0
                        {
                            return Err(SiftError::InvalidParam {
                                msg: "the source decodes the text columns of its quals".into(),
                            });
                        }
                    }
                }
            }
            116 => {
                let (cx, inner, in_ptr, sq) = (r.a[0], r.a[1], r.a[2], r.a[3]);
                let txt = s1_ast_q(30, sq, 0, 0, 0, 29)?[0];
                if txt == 0 {
                    r.out[0] = inner;
                    return Ok(());
                }
                let rs_raw = Box::into_raw(Box::new(RustQualSource {
                    bq: ptr::null_mut(),
                    inp: *(in_ptr as usize as *const CSiftAggInput),
                    held: core::mem::zeroed(),
                    sel: core::mem::zeroed(),
                    mask: [0u64; SIFT_VEC_WORDS],
                }));
                let _ = s1_exec_q(
                    6,
                    cx,
                    rs_raw as usize as u64,
                    drop_qual_source as *const () as usize as u64,
                    0,
                    10,
                )?;
                let wrapped = s1_ast_6(30, [cx, inner, rs_raw as usize as u64, 0, 0, 0], 31, 0)?;
                let rs = &mut *rs_raw;
                let bq = bq_open(
                    cx,
                    txt,
                    (&raw const rs.inp) as usize as u64,
                    wrapped[1],
                    rs_raw as usize as u64,
                    ptr::null_mut(),
                    false,
                )?;
                rs.bq = bq;
                r.out[0] = wrapped[0];
            }
            117 => {
                // Internal `sq_next(inner, rs, out)` callback for `S1QualSource`
                if s1_ast_q(30, r.a[0], r.a[2], 0, 0, 33)?[0] == 0 {
                    r.out[0] = 0;
                    return Ok(());
                }
                let rs = &mut *(r.a[1] as usize as *mut RustQualSource);
                let out = &mut *(r.a[2] as usize as *mut CSiftAggBatchHead);
                for i in 0..(rs.inp.ncols as usize) {
                    rs.held[i] = *out.col.add(i);
                }
                let n = out.n;
                let words = usize::from(n).div_ceil(64);
                rs.sel.n_raw = n;
                let sm = if out.mask.is_null() || words == 0 {
                    None
                } else {
                    Some(slice::from_raw_parts(out.mask, words))
                };
                let active = source_take_rows_mask(n, sm, &mut rs.sel.mask);
                finish_batch_sel(&mut rs.sel, active);
                bq_filter(rs.bq, &mut rs.sel)?;
                rs.mask[..words].copy_from_slice(&rs.sel.mask[..words]);
                out.mask = rs.mask.as_ptr();
                r.out[0] = 1;
            }
            118 => {
                // Internal `s1_sq_held_col(rs, attno)` callback
                let rs = &*(r.a[0] as usize as *const RustQualSource);
                let att = r.i[0] as i16;
                for i in 0..(rs.inp.ncols as usize) {
                    if rs.inp.col[i].attno == att {
                        r.out[0] = (&raw const rs.held[i]) as usize as u64;
                        return Ok(());
                    }
                }
                r.out[0] = 0;
            }
            _ => {
                return Err(SiftError::InvalidParam {
                    msg: format!("s1_qual: unknown entry {entry}"),
                });
            }
        }
        Ok(())
    }
}
