use super::backend;
use super::pg_expr_walk;
use crate::abi::consts::USECS_PER_MINUTE;
use crate::plan::host::pg;
use core::ffi::{CStr, c_char};
use core::ptr;
use sift_abi::pg::{INT2OID, INT4OID, INT8OID, TEXTOID, TIMESTAMPOID, TIMESTAMPTZOID, USECS_PER_DAY, USECS_PER_SEC};
use sift_abi::{HostMemCtx, PgNode};
use sift_agg_vexpr::cal::USECS_PER_HOUR;
use sift_host::SiftError;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_sys::pg as sys;
use sift_plan_ir::pb_qual_fuse_records::{
    F_DATE_BIN_TS, F_DATE_BIN_TSTZ, F_DATE_PART_DATE, F_DATE_PART_TS, F_DATE_PART_TSTZ, F_DATE_TRUNC_TS,
    F_DATE_TRUNC_TSTZ, F_DATE_TRUNC_TSTZ_TZ, F_DATE_TS, F_DATE_TSTZ, F_EXTRACT_DATE, F_EXTRACT_TS, F_EXTRACT_TSTZ,
    F_TIMEZONE_TEXT_TSTZ, StepClock, StepUnit,
};
use sift_plan_ir::{
    StepRunsGroupArgs, bin_step_gcd, calendar_values_count, json_float_to_int, step_runs_group, step_unit_lookup,
};

type NodeOpt<'a> = Option<PgRef<'a, PgNode>>;
type SysOpt<'a> = Option<PgRef<'a, sys::Node>>;

fn ptr_of<T>(r: Option<PgRef<'_, T>>) -> *mut T {
    r.map_or(ptr::null_mut(), PgRef::as_ptr)
}

struct StepCtx<'a> {
    relid: u32,
    col: Option<PgRef<'a, sys::Var>>,
    col_attno: i16,
    col_type: u32,
    clock: StepClock,
    step: i64,
    ok: bool,
}
fn unit_of(f: PgRef<'_, sys::FuncExpr>, is_field: bool) -> Result<Option<StepUnit>, SiftError> {
    let Some(k) = f.args().get(0).and_then(PgRef::cast::<sys::Const>) else {
        return Ok(None);
    };
    if k.constisnull() || k.consttype() != TEXTOID {
        return Ok(None);
    }
    let text = backend::run::constant_text(k.as_ptr().cast())?;
    let s = unsafe { sift_pg_base::guard::cstr_or_empty(text.cast::<c_char>()) };
    Ok(step_unit_lookup(is_field, s).map(|u| StepUnit { us: u.us, len: u.len, cycle: u.cycle }))
}
fn bin_step(f: PgRef<'_, sys::FuncExpr>) -> Result<i64, SiftError> {
    let args = f.args();
    let (Some(s), Some(o)) =
        (args.get(0).and_then(PgRef::cast::<sys::Const>), args.get(2).and_then(PgRef::cast::<sys::Const>))
    else {
        return Ok(0);
    };
    let origin = backend::run::interval_origin(s.as_ptr().cast(), o.as_ptr().cast())?;
    let Some((months, days, time, origin)) = origin else {
        return Ok(0);
    };
    Ok(bin_step_gcd(months, days, time, origin))
}
pub fn utc_zone_rs(e: SysOpt<'_>) -> Result<bool, SiftError> {
    let Some(c) = e.and_then(PgRef::cast::<sys::Const>) else {
        return Ok(false);
    };
    if c.constisnull() || c.consttype() != TEXTOID {
        return Ok(false);
    }
    backend::jstar_fuse::fuse::zone_text_is_utc(c)
}
fn call_step<'a>(n: SysOpt<'a>) -> Result<(i64, SysOpt<'a>, bool, bool), SiftError> {
    let Some(fe) = n.and_then(PgRef::cast::<sys::FuncExpr>) else {
        return Ok((0, None, false, false));
    };
    let args = fe.args();
    let nargs = args.len();
    if nargs == 0 {
        return Ok((0, None, false, false));
    }
    let last = args.get(nargs - 1);
    match u64::from(fe.funcid()) {
        F_DATE_TRUNC_TS | F_DATE_TRUNC_TSTZ => {
            let us = unit_of(fe, false)?.map_or(0, |u| u.us);
            Ok((us, last, false, false))
        }
        F_DATE_TRUNC_TSTZ_TZ => {
            let arg = args.get(1);
            let us = if utc_zone_rs(args.get(2))? { unit_of(fe, false)?.map_or(0, |u| u.us) } else { 0 };
            Ok((us, arg, false, true))
        }
        F_EXTRACT_TS | F_EXTRACT_TSTZ | F_DATE_PART_TS | F_DATE_PART_TSTZ => {
            let us = unit_of(fe, true)?.map_or(0, |u| u.us);
            Ok((us, last, false, false))
        }
        F_DATE_TS | F_DATE_TSTZ => Ok((USECS_PER_DAY, last, false, false)),
        F_DATE_BIN_TS | F_DATE_BIN_TSTZ => Ok((bin_step(fe)?, args.get(1), true, true)),
        _ => Ok((0, last, false, false)),
    }
}
fn column_of<'a>(mut n: SysOpt<'a>, relid: u32) -> Result<(Option<(PgRef<'a, sys::Var>, i16, u32)>, bool), SiftError> {
    let mut instant = false;
    if let Some(fe) = n.and_then(PgRef::cast::<sys::FuncExpr>) {
        let args = fe.args();
        if u64::from(fe.funcid()) == F_TIMEZONE_TEXT_TSTZ && args.len() == 2 && utc_zone_rs(args.get(0))? {
            instant = true;
            n = args.get(1);
        }
    }
    while let Some(rt) = n.and_then(PgRef::cast::<sys::RelabelType>) {
        n = rt.arg();
    }
    if let Some(v) = n.and_then(PgRef::cast::<sys::Var>) {
        let ty = v.vartype();
        if v.varno() as u32 == relid && v.varlevelsup() == 0 && (ty == TIMESTAMPOID || ty == TIMESTAMPTZOID) {
            return Ok((Some((v, v.varattno(), ty)), instant));
        }
    }
    Ok((None, instant))
}
fn chain_step<'a>(c: &mut StepCtx<'a>, n: SysOpt<'a>) -> Result<i64, SiftError> {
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
        if (c.col.is_some() && (c.col_attno != attno || c.col_type != ty))
            || (c.clock != StepClock::Any && c.clock != clk)
        {
            return Ok(0);
        }
        c.col = Some(v);
        c.col_attno = attno;
        c.col_type = ty;
        c.clock = clk;
        return Ok(own);
    }
    let inner = chain_step(c, arg)?;
    if inner == 0 {
        return Ok(0);
    }
    let et = pg::expression_info(ptr_of(arg).cast())?.ty;
    let want_clk = if instant { StepClock::Instant } else { StepClock::Session };
    if (et as u32) == TIMESTAMPTZOID && c.clock != want_clk {
        return Ok(inner);
    }
    let (_, _, inner_bin, _) = call_step(arg)?;
    Ok(if bin || inner_bin { inner } else { inner.max(own) })
}
fn step_walk<'a>(n: SysOpt<'a>, c: &mut StepCtx<'a>) -> Result<bool, SiftError> {
    let Some(n) = n else {
        return Ok(false);
    };
    if !c.ok {
        return Ok(false);
    }
    let s = chain_step(c, Some(n))?;
    if s > 0 {
        c.step = c.step.min(s);
        return Ok(false);
    }
    if n.cast::<sys::Var>().is_some() {
        c.ok = false;
        return Ok(true);
    }
    pg_expr_walk(n.as_ptr().cast(), &mut |child| {
        // SAFETY: `child` is null or a live PG node passed by `pg_expr_walk`.
        step_walk(unsafe { PgRef::from_raw(child.cast()) }, c)
    })
}
pub fn calendar_step_rs<'a>(e: SysOpt<'a>, relid: u32) -> Result<(i64, Option<PgRef<'a, sys::Var>>, bool), SiftError> {
    let mut c =
        StepCtx { relid, col: None, col_attno: 0, col_type: 0, clock: StepClock::Any, step: i64::MAX, ok: true };
    let _ = step_walk(e, &mut c)?;
    if !c.ok || c.col.is_none() {
        return Ok((0, None, false));
    }
    Ok((c.step, c.col, c.clock == StepClock::Session))
}
#[derive(Default)]
struct CalUnits {
    finest: Option<StepUnit>,
    calls: i32,
    bare: bool,
}
fn call_unit(n: SysOpt<'_>) -> Result<Option<StepUnit>, SiftError> {
    let Some(fe) = n.and_then(PgRef::cast::<sys::FuncExpr>) else {
        return Ok(None);
    };
    match u64::from(fe.funcid()) {
        F_DATE_TS | F_DATE_TSTZ => {
            if let Some(inner) = call_unit(fe.args().get(0))?
                && inner.len > USECS_PER_DAY as f64
            {
                return Ok(Some(inner));
            }
            Ok(Some(StepUnit { us: USECS_PER_DAY, len: USECS_PER_DAY as f64, cycle: 0 }))
        }
        F_DATE_TRUNC_TS | F_DATE_TRUNC_TSTZ | F_DATE_TRUNC_TSTZ_TZ => unit_of(fe, false),
        F_EXTRACT_DATE | F_EXTRACT_TS | F_EXTRACT_TSTZ | F_DATE_PART_DATE | F_DATE_PART_TS | F_DATE_PART_TSTZ => {
            unit_of(fe, true)
        }
        _ => Ok(None),
    }
}
fn units_walk(n: SysOpt<'_>, cu: &mut CalUnits) -> Result<bool, SiftError> {
    let Some(n) = n else {
        return Ok(false);
    };
    let walk_into = |target: &mut CalUnits| {
        pg_expr_walk(n.as_ptr().cast(), &mut |child| {
            // SAFETY: `child` is null or a live PG node passed by `pg_expr_walk`.
            units_walk(unsafe { PgRef::from_raw(child.cast()) }, target)
        })
    };
    if let Some(mut u) = call_unit(Some(n))? {
        let mut inner = CalUnits::default();
        let _ = walk_into(&mut inner)?;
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
    if n.cast::<sys::Var>().is_some() {
        cu.bare = true;
    }
    walk_into(cu)
}
pub fn calendar_values_rs(e: SysOpt<'_>, span_us: f64) -> Result<f64, SiftError> {
    let mut cu = CalUnits::default();
    let _ = units_walk(e, &mut cu)?;
    let Some(f) = cu.finest else {
        return Ok(0.0);
    };
    if cu.bare {
        return Ok(0.0);
    }
    Ok(calendar_values_count(span_us, f.len, f.cycle, cu.calls))
}
pub(super) fn step_runs_rs(
    st: NodeOpt<'_>,
    v: NodeOpt<'_>,
    bs: NodeOpt<'_>,
    heads: NodeOpt<'_>,
    head_of: Option<PgRef<'_, u16>>,
) -> Result<(), SiftError> {
    let heads_p = ptr_of(heads);
    let batch = crate::plan::host::exec::bridge::prepare_batch(ptr_of(st), ptr_of(v), ptr_of(bs), heads_p)?;
    let n_raw = batch.rows as u16;
    let us = batch.micros;
    let data = batch.data.cast::<i64>();
    let valid = batch.valid.cast::<u64>();
    let in_mask = batch.mask.cast::<u64>();
    let offsets = batch.offsets.cast::<i64>();
    let heads_mask = batch.active.cast::<u64>();
    let nwords = ((n_raw as usize) + 63) / 64;
    let n_active = unsafe {
        let data_s = sift_pg_base::guard::opt_slice(data, n_raw as usize);
        let valid_opt = (!valid.is_null()).then(|| sift_pg_base::guard::opt_slice(valid, nwords));
        let in_m = sift_pg_base::guard::opt_slice(in_mask, nwords);
        let off_opt = (!offsets.is_null()).then(|| sift_pg_base::guard::opt_slice(offsets, n_raw as usize));
        let hm = sift_pg_base::guard::opt_slice_mut(heads_mask, nwords);
        let ho = sift_pg_base::guard::opt_slice_mut(ptr_of(head_of), n_raw as usize);
        step_runs_group(StepRunsGroupArgs {
            n_raw,
            us,
            data: data_s,
            valid: valid_opt,
            in_mask: in_m,
            offsets: off_opt,
            heads_mask: hm,
            head_of: ho,
        })
    };
    crate::plan::host::exec::bridge::finish_batch(heads_p, n_active as u64, n_raw as u64)
}
pub(super) enum StepText {
    Static(&'static CStr),
    Owned(String),
}
pub(super) fn step_text_rs(us: i64) -> StepText {
    match us {
        USECS_PER_SEC => StepText::Static(c" (per second)"),
        USECS_PER_MINUTE => StepText::Static(c" (per minute)"),
        USECS_PER_HOUR => StepText::Static(c" (per hour)"),
        USECS_PER_DAY => StepText::Static(c" (per day)"),
        _ => StepText::Owned(format!(" (per {} seconds)", us / USECS_PER_SEC)),
    }
}
pub(super) fn json_float_int_rs(typid: u32, f: f64) -> Result<(u32, Option<u64>), SiftError> {
    if typid != INT2OID && typid != INT4OID && typid != INT8OID {
        return Err(SiftError::invalid("the float8 cast to an integer reads an integer type".to_string()));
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
        return Ok((3, None)); // SAGG_JX_INEXACT
    }
    if st == 1 {
        return Ok((2, None)); // SAGG_JX_RAISES
    }
    let out = match typid {
        INT8OID => v as u64,
        INT4OID => (v as i32) as i64 as u64,
        _ => (v as i16) as i64 as u64,
    };
    Ok((crate::plan::consts::SAGG_JX_VALUE_ID, Some(out)))
}
pub(super) fn export_step_open<'a>(
    cx: Option<PgRef<'a, HostMemCtx>>,
    e: SysOpt<'a>,
    o: NodeOpt<'a>,
    col_out: &mut Option<PgRef<'a, sys::Var>>,
    ri: u32,
) -> Result<bool, SiftError> {
    let (us, col, local) = calendar_step_rs(e, ri)?;
    if us > 0 {
        *col_out = col;
    }
    backend::jstar_fuse::fuse::calendar_step(cx, o, us, local)?;
    Ok(us > 0)
}
