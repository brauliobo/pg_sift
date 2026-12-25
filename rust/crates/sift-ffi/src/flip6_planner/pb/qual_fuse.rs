//! Replaces `src/host_pg/plan_bridge_qual_fuse.c`:
//! fuse lead-key extraction/union & qual sets, calendar step & run grouping,
//! timezone resolution, and JSONB exception reading / float-to-int casts.

use core::ffi::{CStr, c_char, c_void};
use core::ptr;
use core::slice;
use sift_abi::pg::{
    INT2OID, INT4OID, INT8OID, TEXTOID, TIMESTAMPOID, TIMESTAMPTZOID, USECS_PER_DAY, USECS_PER_SEC,
};

use sift_host::SiftError;
use sift_plan_ir::{
    bin_step_gcd, calendar_values_count, json_float_to_int, step_runs_group, step_unit_lookup,
};
use sift_planner::{fuse_finalize_spans, fuse_narrow_bound};

use super::{
    PB_CALL_CALENDAR_STEP, PB_CALL_FUSE_DESCRIBE, PB_CALL_FUSE_GATES_FIT, PB_CALL_FUSE_PREP_PASS,
    PB_CALL_JSON_EXC_RAISE, PB_CALL_JSON_EXC_READ, PB_CALL_JSON_FLOAT_INT,
    PB_CALL_JSON_FLOAT_INT_RAISE, PB_CALL_RESOLVE_TZ, PB_CALL_STEP_OPEN, PB_CALL_STEP_RUNS,
    PB_CALL_STEP_TEXT, PB_CALL_UTC_ZONE, PBO_DATUM_OP, PBO_QUAL_FUSE_PG, PBQ_CONST_INFO,
    PBQ_OP_FUNC_INFO, PBQ_VAR_INFO, SiftPbLeafArgs, TAG_CONST, TAG_FUNCEXPR, TAG_OPEXPR,
    TAG_RELABEL, TAG_SAOP, TAG_VAR, list_len, list_nth, node_tag, pb_op, pb_q, pg_expr_walk,
    pg_pstrdup,
};

const USECS_PER_MINUTE: i64 = 60 * USECS_PER_SEC;
const USECS_PER_HOUR: i64 = 3600 * USECS_PER_SEC;
const SIFT_FUSE_MAX_SPANS: usize = 32;

const F_DATE_TRUNC_TS: u64 = 2020;
const F_DATE_TRUNC_TSTZ: u64 = 1217;
const F_DATE_TRUNC_TSTZ_TZ: u64 = 1284;
const F_EXTRACT_TS: u64 = 6202;
const F_EXTRACT_TSTZ: u64 = 6203;
const F_EXTRACT_DATE: u64 = 6199;
const F_DATE_PART_TS: u64 = 2021;
const F_DATE_PART_TSTZ: u64 = 1171;
const F_DATE_PART_DATE: u64 = 1384;
const F_DATE_TS: u64 = 2029;
const F_DATE_TSTZ: u64 = 1178;
const F_DATE_BIN_TS: u64 = 6177;
const F_DATE_BIN_TSTZ: u64 = 6178;
const F_TIMEZONE_TEXT_TSTZ: u64 = 1159;

// ============================================================================
// 1. Fuse Lead-Key Spans & Qual Sets
// ============================================================================

fn fuse_bounded_keys_cb(a: &mut SiftPbLeafArgs) -> Result<(), SiftError> {
    let n_ops = a.i[0] as usize;
    let has_array = a.u[0] != 0;
    let mut lo = i64::MIN;
    let mut hi = i64::MAX;
    let op_strats = a.p[0].cast::<i32>();
    let op_vals = a.p[1].cast::<i64>();
    for i in 0..n_ops {
        // SAFETY: `PBO_QUAL_FUSE_PG` populated `n_ops` pairs.
        let strat = unsafe { *op_strats.add(i) };
        let val = unsafe { *op_vals.add(i) };
        if !fuse_narrow_bound(strat, val, &mut lo, &mut hi) {
            a.u[0] = 0;
            return Ok(());
        }
    }
    let sn = a.u[1] as usize;
    let slo_ptr = a.p[2].cast::<i64>();
    let shi_ptr = a.p[3].cast::<i64>();
    let mut slo = [0i64; SIFT_FUSE_MAX_SPANS];
    let mut shi = [0i64; SIFT_FUSE_MAX_SPANS];
    if sn > 0 && !slo_ptr.is_null() && !shi_ptr.is_null() {
        let m = sn.min(SIFT_FUSE_MAX_SPANS);
        // SAFETY: `slo_ptr`/`shi_ptr` hold `m` readable `i64`.
        slo[..m].copy_from_slice(unsafe { slice::from_raw_parts(slo_ptr, m) });
        shi[..m].copy_from_slice(unsafe { slice::from_raw_parts(shi_ptr, m) });
    }
    let fn_cnt = fuse_finalize_spans(has_array, lo, hi, &mut slo, &mut shi, sn);
    if fn_cnt > 0 && !slo_ptr.is_null() && !shi_ptr.is_null() {
        // SAFETY: `slo_ptr`/`shi_ptr` have room for `SIFT_FUSE_MAX_SPANS`.
        unsafe {
            slice::from_raw_parts_mut(slo_ptr, fn_cnt).copy_from_slice(&slo[..fn_cnt]);
            slice::from_raw_parts_mut(shi_ptr, fn_cnt).copy_from_slice(&shi[..fn_cnt]);
        }
    }
    a.u[0] = 1;
    a.u[1] = fn_cnt as u64;
    Ok(())
}

// ============================================================================
// 2. Calendar Step & Run Grouping
// ============================================================================

#[derive(Copy, Clone, Default)]
struct StepUnit {
    us: i64,
    len: f64,
    cycle: i32,
}

#[derive(Copy, Clone, Eq, PartialEq)]
enum StepClock {
    Any,
    Session,
    Instant,
}

struct StepCtx {
    relid: u32,
    col: *const c_void,
    col_attno: i16,
    col_type: u32,
    clock: StepClock,
    step: i64,
    ok: bool,
}

fn unit_of(f: *const c_void, is_field: bool) -> Result<Option<StepUnit>, SiftError> {
    let fi = super::pb_q1(PBQ_OP_FUNC_INFO, f.cast_mut());
    if fi.p[0].is_null() {
        return Ok(None);
    }
    let k = list_nth(fi.p[0], 0);
    if node_tag(k) != TAG_CONST {
        return Ok(None);
    }
    let ci = super::pb_q1(PBQ_CONST_INFO, k);
    if ci.u[1] != 0 || ci.u[0] as u32 != TEXTOID {
        return Ok(None);
    }
    let da = super::pb_op1(PBO_DATUM_OP, 5, k)?;
    // SAFETY: `TextDatumGetCString` returns NUL-terminated string.
    let s = unsafe { CStr::from_ptr(da.p[0].cast::<c_char>()) }
        .to_str()
        .unwrap_or("");
    Ok(step_unit_lookup(is_field, s).map(|u| StepUnit {
        us: u.us,
        len: u.len,
        cycle: u.cycle,
    }))
}

fn bin_step(f: *const c_void) -> Result<i64, SiftError> {
    let fi = super::pb_q1(PBQ_OP_FUNC_INFO, f.cast_mut());
    let s = list_nth(fi.p[0], 0);
    let o = list_nth(fi.p[0], 2);
    if node_tag(s) != TAG_CONST || node_tag(o) != TAG_CONST {
        return Ok(0);
    }
    let da = super::pb_op2(PBO_DATUM_OP, 6, s, o)?;
    if da.u[0] == 0 {
        return Ok(0);
    }
    Ok(bin_step_gcd(
        da.i[0] as i32,
        da.i[1] as i32,
        da.i[2],
        da.i[3],
    ))
}

pub(crate) fn utc_zone_rs(e: *const c_void) -> Result<bool, SiftError> {
    if e.is_null() || node_tag(e) != TAG_CONST {
        return Ok(false);
    }
    let ci = super::pb_q1(PBQ_CONST_INFO, e.cast_mut());
    if ci.u[1] != 0 || ci.u[0] as u32 != TEXTOID {
        return Ok(false);
    }
    let qa = super::pb_op1(PBO_QUAL_FUSE_PG, 4, e.cast_mut())?;
    Ok(qa.u[0] != 0)
}

fn call_step(n: *const c_void) -> Result<(i64, *const c_void, bool, bool), SiftError> {
    if n.is_null() || node_tag(n) != TAG_FUNCEXPR {
        return Ok((0, ptr::null(), false, false));
    }
    let fi = super::pb_q1(PBQ_OP_FUNC_INFO, n.cast_mut());
    let nargs = list_len(fi.p[0]);
    if nargs == 0 {
        return Ok((0, ptr::null(), false, false));
    }
    let last = list_nth(fi.p[0], nargs - 1);
    match fi.u[1] {
        F_DATE_TRUNC_TS | F_DATE_TRUNC_TSTZ => {
            let us = unit_of(n, false)?.map_or(0, |u| u.us);
            Ok((us, last, false, false))
        }
        F_DATE_TRUNC_TSTZ_TZ => {
            let arg = list_nth(fi.p[0], 1);
            let us = if utc_zone_rs(list_nth(fi.p[0], 2))? {
                unit_of(n, false)?.map_or(0, |u| u.us)
            } else {
                0
            };
            Ok((us, arg, false, true))
        }
        F_EXTRACT_TS | F_EXTRACT_TSTZ | F_DATE_PART_TS | F_DATE_PART_TSTZ => {
            let us = unit_of(n, true)?.map_or(0, |u| u.us);
            Ok((us, last, false, false))
        }
        F_DATE_TS | F_DATE_TSTZ => Ok((USECS_PER_DAY, last, false, false)),
        F_DATE_BIN_TS | F_DATE_BIN_TSTZ => {
            let arg = list_nth(fi.p[0], 1);
            Ok((bin_step(n)?, arg, true, true))
        }
        _ => Ok((0, last, false, false)),
    }
}

fn column_of(
    mut n: *const c_void,
    relid: u32,
) -> Result<(Option<(*const c_void, i16, u32)>, bool), SiftError> {
    let mut instant = false;
    if !n.is_null() && node_tag(n) == TAG_FUNCEXPR {
        let fi = super::pb_q1(PBQ_OP_FUNC_INFO, n.cast_mut());
        if fi.u[1] == F_TIMEZONE_TEXT_TSTZ
            && list_len(fi.p[0]) == 2
            && utc_zone_rs(list_nth(fi.p[0], 0))?
        {
            instant = true;
            n = list_nth(fi.p[0], 1);
        }
    }
    while !n.is_null() && node_tag(n) == TAG_RELABEL {
        let mi = super::pb_q_sub(super::PBQ_MISC_NODE_INFO, n.cast_mut(), 16);
        n = mi.p[0];
    }
    if !n.is_null() && node_tag(n) == TAG_VAR {
        let vi = super::pb_q1(PBQ_VAR_INFO, n.cast_mut());
        let ty = vi.u[1] as u32;
        if vi.u[0] as u32 == relid && vi.u[2] == 0 && (ty == TIMESTAMPOID || ty == TIMESTAMPTZOID) {
            return Ok((Some((n, vi.i[0] as i16, ty)), instant));
        }
    }
    Ok((None, instant))
}

fn chain_step(c: &mut StepCtx, n: *const c_void) -> Result<i64, SiftError> {
    let (own, arg, bin, instant) = call_step(n)?;
    if own == 0 {
        return Ok(0);
    }
    let (col_opt, conv) = column_of(arg, c.relid)?;
    if let Some((v, attno, ty)) = col_opt {
        let clk = if ty != TIMESTAMPTZOID {
            StepClock::Any
        } else if instant || conv {
            StepClock::Instant
        } else {
            StepClock::Session
        };
        if (!c.col.is_null() && (c.col_attno != attno || c.col_type != ty))
            || (c.clock != StepClock::Any && c.clock != clk)
        {
            return Ok(0);
        }
        c.col = v;
        c.col_attno = attno;
        c.col_type = ty;
        c.clock = clk;
        return Ok(own);
    }
    let inner = chain_step(c, arg)?;
    if inner == 0 {
        return Ok(0);
    }
    let et = super::pb_op1(super::PBO_EXPR_EXTRACT, 19, arg.cast_mut())?;
    let want_clk = if instant {
        StepClock::Instant
    } else {
        StepClock::Session
    };
    if (et.u[0] as u32) == TIMESTAMPTZOID && c.clock != want_clk {
        return Ok(inner);
    }
    let (_, _, inner_bin, _) = call_step(arg)?;
    Ok(if bin || inner_bin {
        inner
    } else {
        inner.max(own)
    })
}

fn step_walk(n: *mut c_void, c: &mut StepCtx) -> Result<bool, SiftError> {
    if n.is_null() || !c.ok {
        return Ok(false);
    }
    let s = chain_step(c, n)?;
    if s > 0 {
        c.step = c.step.min(s);
        return Ok(false);
    }
    if node_tag(n) == TAG_VAR {
        c.ok = false;
        return Ok(true);
    }
    pg_expr_walk(n, &mut |child| step_walk(child, c))
}

pub(crate) fn calendar_step_rs(
    e: *const c_void,
    relid: u32,
) -> Result<(i64, *const c_void, bool), SiftError> {
    let mut c = StepCtx {
        relid,
        col: ptr::null(),
        col_attno: 0,
        col_type: 0,
        clock: StepClock::Any,
        step: i64::MAX,
        ok: true,
    };
    let _ = step_walk(e.cast_mut(), &mut c)?;
    if !c.ok || c.col.is_null() {
        return Ok((0, ptr::null(), false));
    }
    Ok((c.step, c.col, c.clock == StepClock::Session))
}

#[derive(Default)]
struct CalUnits {
    finest: Option<StepUnit>,
    calls: i32,
    bare: bool,
}

fn call_unit(n: *const c_void) -> Result<Option<StepUnit>, SiftError> {
    if n.is_null() || node_tag(n) != TAG_FUNCEXPR {
        return Ok(None);
    }
    let fi = super::pb_q1(PBQ_OP_FUNC_INFO, n.cast_mut());
    match fi.u[1] {
        F_DATE_TS | F_DATE_TSTZ => {
            if let Some(inner) = call_unit(list_nth(fi.p[0], 0))?
                && inner.len > USECS_PER_DAY as f64
            {
                return Ok(Some(inner));
            }
            Ok(Some(StepUnit {
                us: USECS_PER_DAY,
                len: USECS_PER_DAY as f64,
                cycle: 0,
            }))
        }
        F_DATE_TRUNC_TS | F_DATE_TRUNC_TSTZ | F_DATE_TRUNC_TSTZ_TZ => unit_of(n, false),
        F_EXTRACT_DATE | F_EXTRACT_TS | F_EXTRACT_TSTZ | F_DATE_PART_DATE | F_DATE_PART_TS
        | F_DATE_PART_TSTZ => unit_of(n, true),
        _ => Ok(None),
    }
}

fn units_walk(n: *mut c_void, cu: &mut CalUnits) -> Result<bool, SiftError> {
    if n.is_null() {
        return Ok(false);
    }
    if let Some(mut u) = call_unit(n)? {
        let mut inner = CalUnits::default();
        let _ = pg_expr_walk(n, &mut |child| units_walk(child, &mut inner))?;
        if let Some(in_f) = inner.finest
            && !inner.bare
            && in_f.len > u.len
        {
            u = in_f;
        }
        cu.calls += 1;
        if cu.finest.is_none_or(|f| u.len < f.len) {
            cu.finest = Some(u);
        }
        return Ok(false);
    }
    if node_tag(n) == TAG_VAR {
        cu.bare = true;
    }
    pg_expr_walk(n, &mut |child| units_walk(child, cu))
}

pub(crate) fn calendar_values_rs(e: *const c_void, span_us: f64) -> Result<f64, SiftError> {
    let mut cu = CalUnits::default();
    let _ = units_walk(e.cast_mut(), &mut cu)?;
    let Some(f) = cu.finest else {
        return Ok(0.0);
    };
    if cu.bare {
        return Ok(0.0);
    }
    Ok(calendar_values_count(span_us, f.len, f.cycle, cu.calls))
}

fn step_runs_rs(
    st: *const c_void,
    v: *const c_void,
    bs: *const c_void,
    heads: *mut c_void,
    head_of: *mut u16,
) -> Result<(), SiftError> {
    let mut qa = SiftPbLeafArgs::default();
    qa.u[0] = 6; // extract step/vec/bs pointers + optional tz offsets array
    qa.p[0] = st.cast_mut();
    qa.p[1] = v.cast_mut();
    qa.p[2] = bs.cast_mut();
    qa.p[3] = heads;
    pb_op(PBO_QUAL_FUSE_PG, &mut qa)?;
    let n_raw = qa.u[0] as u16;
    let us = qa.i[0];
    let data = qa.p[0].cast::<i64>();
    let valid = qa.p[1].cast::<u64>();
    let in_mask = qa.p[2].cast::<u64>();
    let offsets = qa.p[3].cast::<i64>();
    let heads_mask = qa.p[4].cast::<u64>();
    let nwords = ((n_raw as usize) + 63) / 64;
    // SAFETY: `PBO_QUAL_FUSE_PG` op 6 guarantees all pointers match `n_raw` / `nwords`.
    let data_s = unsafe { slice::from_raw_parts(data, n_raw as usize) };
    let valid_opt = if valid.is_null() {
        None
    } else {
        Some(unsafe { slice::from_raw_parts(valid, nwords) })
    };
    let in_m = unsafe { slice::from_raw_parts(in_mask, nwords) };
    let off_opt = if offsets.is_null() {
        None
    } else {
        Some(unsafe { slice::from_raw_parts(offsets, n_raw as usize) })
    };
    let hm = unsafe { slice::from_raw_parts_mut(heads_mask, nwords) };
    let ho = unsafe { slice::from_raw_parts_mut(head_of, n_raw as usize) };
    let n_active = step_runs_group(n_raw, us, data_s, valid_opt, in_m, off_opt, hm, ho);
    let mut fin = SiftPbLeafArgs::default();
    fin.u[0] = 7; // write heads->n_active and heads->all_active
    fin.p[0] = heads;
    fin.u[1] = n_active as u64;
    fin.u[2] = n_raw as u64;
    pb_op(PBO_QUAL_FUSE_PG, &mut fin)
}

fn step_text_rs(us: i64) -> Result<*const c_char, SiftError> {
    match us {
        USECS_PER_SEC => Ok(c" (per second)".as_ptr()),
        USECS_PER_MINUTE => Ok(c" (per minute)".as_ptr()),
        USECS_PER_HOUR => Ok(c" (per hour)".as_ptr()),
        USECS_PER_DAY => Ok(c" (per day)".as_ptr()),
        _ => Ok(pg_pstrdup(&format!(
            " (per {} seconds)",
            us / USECS_PER_SEC
        ))?),
    }
}

// ============================================================================
// 3. JSONB Float->Int Casts & Exception Reading
// ============================================================================

fn json_float_int_rs(typid: u32, f: f64, out: *mut u64) -> Result<u32, SiftError> {
    if typid != INT2OID && typid != INT4OID && typid != INT8OID {
        return Err(SiftError::InvalidParam {
            msg: "the float8 cast to an integer reads an integer type".to_string(),
        });
    }
    let bits: u8 = if typid == INT2OID {
        16
    } else if typid == INT4OID {
        32
    } else {
        64
    };
    let (st, v) = json_float_to_int(bits, f);
    if st == 2 {
        return Ok(3); // SAGG_JX_INEXACT
    }
    if st == 1 {
        return Ok(2); // SAGG_JX_RAISES
    }
    // SAFETY: caller provides writable `Datum *out`.
    unsafe {
        *out = match typid {
            INT8OID => v as u64,
            INT4OID => (v as i32) as i64 as u64,
            _ => (v as i16) as i64 as u64,
        };
    }
    Ok(0) // SAGG_JX_VALUE
}

pub(crate) fn dispatch(op: u32, a: &mut SiftPbLeafArgs) -> Result<(), SiftError> {
    match op {
        PB_CALL_FUSE_DESCRIBE => super::fuse::fuse_describe_rs(a.p[0], a.p[1], a.u[0] != 0, a.p[2]),
        PB_CALL_FUSE_GATES_FIT => {
            a.u[0] = u64::from(super::fuse::fuse_gates_fit_rs(a.p[0])?);
            Ok(())
        }
        PB_CALL_FUSE_PREP_PASS => {
            a.p[0] = super::fuse::fuse_prep_pass_rs(
                a.p[0],
                a.p[1],
                a.p[2],
                a.p[3],
                a.p[4],
                a.u[0] != 0,
                a.p[5].cast(),
            )?;
            Ok(())
        }
        PB_CALL_RESOLVE_TZ => {
            let qa = super::pb_op1(PBO_QUAL_FUSE_PG, 3, a.p[0])?;
            a.p[0] = qa.p[0];
            Ok(())
        }
        PB_CALL_UTC_ZONE => {
            a.u[0] = u64::from(utc_zone_rs(a.p[0])?);
            Ok(())
        }
        PB_CALL_CALENDAR_STEP => {
            let (step, col, local) = calendar_step_rs(a.p[0], a.u[0] as u32)?;
            a.i[0] = step;
            if step > 0 {
                // SAFETY: caller provides valid `col` and `local` pointers.
                unsafe {
                    *a.p[1].cast::<*const c_void>() = col;
                    *a.p[2].cast::<bool>() = local;
                }
            }
            Ok(())
        }
        PB_CALL_STEP_OPEN => {
            let (us, col, local) = calendar_step_rs(a.p[1], a.u[0] as u32)?;
            if us > 0 {
                // SAFETY: caller provides valid `col` pointer.
                unsafe { *a.p[3].cast::<*const c_void>() = col };
            }
            let mut qa = SiftPbLeafArgs::default();
            qa.u[0] = 5; // set out->us = us, out->zone = us > 0 && local ? zone_open(cx, session_tz) : NULL
            qa.p[0] = a.p[0]; // cx
            qa.p[1] = a.p[2]; // out
            qa.i[0] = us;
            qa.u[1] = u64::from(local);
            pb_op(PBO_QUAL_FUSE_PG, &mut qa)?;
            a.u[0] = u64::from(us > 0);
            Ok(())
        }
        PB_CALL_STEP_RUNS => step_runs_rs(a.p[0], a.p[1], a.p[2], a.p[3], a.p[4].cast()),
        PB_CALL_STEP_TEXT => {
            a.p[0] = step_text_rs(a.i[0])?.cast_mut().cast();
            Ok(())
        }
        PB_CALL_JSON_EXC_READ => {
            a.u[0] = super::fuse::json_exc_read_rs(
                a.u[0] as u32,
                a.u[1] != 0,
                a.p[0].cast(),
                a.u[2] as u32,
                a.p[1],
                a.p[2],
            )? as u64;
            Ok(())
        }
        PB_CALL_JSON_EXC_RAISE => super::pb_op_run(
            PBO_QUAL_FUSE_PG,
            SiftPbLeafArgs {
                u: [9, a.u[0], a.u[1], a.u[2], 0, 0, 0, 0],
                p: [
                    a.p[0],
                    a.p[1],
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                ],
                ..Default::default()
            },
        )
        .map(|_| ()),
        PB_CALL_JSON_FLOAT_INT => super::set_u(
            a,
            json_float_int_rs(a.u[0] as u32, a.d[0], a.p[0].cast()).map(u64::from),
        ),
        PB_CALL_JSON_FLOAT_INT_RAISE => super::pb_op_run(
            PBO_QUAL_FUSE_PG,
            SiftPbLeafArgs {
                u: [10, a.u[0], 0, 0, 0, 0, 0, 0],
                d: [a.d[0], 0.0, 0.0, 0.0, 0.0, 0.0],
                ..Default::default()
            },
        )
        .map(|_| ()),
        _ => Err(SiftError::InvalidParam {
            msg: format!("unknown qual_fuse op {op}"),
        }),
    }
}

pub(crate) fn bounded_keys_cb(a: &mut SiftPbLeafArgs) -> Result<(), SiftError> {
    fuse_bounded_keys_cb(a)
}
