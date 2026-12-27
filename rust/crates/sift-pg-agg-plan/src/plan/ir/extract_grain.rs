//! Rust replacement for `plan_extract.c`:
//! PG path disabled comparisons, single-pass `QueryIr` + `StoreCatalogSnapshot`
//! extraction, calendar grain & `date_trunc` extraction, fact compilation, and
//! DISTINCT / semi-scope rewrite helpers.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::pg::{DATEOID, TEXTOID, TIMESTAMPOID, TIMESTAMPTZOID};
use sift_host::SiftError;

use crate::c::sift_host_free;
use crate::plan::qual::normalize::{
    sift_rs_calendar_grain_step, sift_rs_calendar_grain_unit, sift_rs_date_trunc_unit,
};

use crate::ile::keys_src::sift_agg_rel_scannable;
use crate::plan::bridge::pg::planner;
use crate::plan::bridge::pg::planner::Request;
use crate::plan::bridge::support::leaf_q;
use crate::plan::bridge::support::list_len;
use crate::plan::bridge::support::list_nth;
use crate::plan::bridge::support::node_kind;
use crate::plan::bridge::support::pg_str_eq_ci;
use crate::plan::bridge::support::strip_relabel_node;
use crate::plan::pb::exports::join::sift_agg_utc_zone;

use crate::plan::ir::extract::*;
/* ---- 3. Calendar Grain & date_trunc Extraction ---- */

#[derive(Copy, Clone)]
struct GrainChain {
    clock: u8,
    keep: i32,
    stays: i32,
}

#[repr(C)]
struct GrainWalkCtx {
    relid: u32,
    keep: i32,
    any: bool,
}

fn grain_unit_from_const(
    args: *const c_void,
    is_field: bool,
) -> Result<Option<(i32, i32)>, SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let Some(datum) = crate::plan::bridge::support::text_const_datum(list_nth(args, 0)) else {
            return Ok(None);
        };
        let mut a = planner::TextDatumGetCstring70::default();
        a.value0 = datum;
        a.execute()?;
        let name = a.arg0.cast::<c_char>();
        let (mut keep, mut stays) = (0i32, 0i32);
        let ok = sift_rs_calendar_grain_unit(is_field, name, cstr_len(name), &mut keep, &mut stays);
        sift_host_free(name);
        Ok(ok.then_some((keep, stays)))
    }
}

fn grain_chain_of(n: *const c_void, relid: u32) -> Result<Option<GrainChain>, SiftError> {
    let n = strip_relabel_node(n);
    if n.is_null() {
        return Ok(None);
    }
    let k = node_kind(n);
    if k == 3 {
        let mut fi = [0u64; 5];
        let _ = leaf_q(2, n, fi.as_mut_ptr().cast(), 1);
        let fid = fi[0] as u32;
        let args = fi[4] as usize as *const sift_abi::PgList;
        let nargs = list_len(args.cast());
        if nargs == 0 {
            return Ok(None);
        }
        let mut arg = list_nth(args.cast(), nargs - 1);
        let in_clock;
        let mut own = GrainChain {
            clock: PG_CK_PLAIN,
            keep: 0,
            stays: ALL_CELLS,
        };
        match fid {
            F_DATE_TRUNC_TEXT_TIMESTAMP | F_DATE_TRUNC_TEXT_TIMESTAMPTZ => {
                in_clock = if fid == F_DATE_TRUNC_TEXT_TIMESTAMP {
                    PG_CK_PLAIN
                } else {
                    PG_CK_LOCAL
                };
                own.clock = in_clock;
                let Some((kp, st)) = grain_unit_from_const(args.cast(), false)? else {
                    return Ok(None);
                };
                own.keep = kp;
                own.stays = st;
            }
            F_DATE_TRUNC_TEXT_TIMESTAMPTZ_TEXT => {
                if nargs < 3 {
                    return Ok(None);
                }
                arg = list_nth(args.cast(), 1);
                in_clock = PG_CK_UTC;
                own.clock = PG_CK_UTC;
                // SAFETY: pure check.
                if !unsafe { sift_agg_utc_zone(list_nth(args.cast(), 2)) } {
                    return Ok(None);
                }
                let Some((kp, st)) = grain_unit_from_const(args.cast(), false)? else {
                    return Ok(None);
                };
                own.keep = kp;
                own.stays = st;
            }
            F_EXTRACT_TEXT_DATE
            | F_EXTRACT_TEXT_TIMESTAMP
            | F_DATE_PART_TEXT_DATE
            | F_DATE_PART_TEXT_TIMESTAMP
            | F_EXTRACT_TEXT_TIMESTAMPTZ
            | F_DATE_PART_TEXT_TIMESTAMPTZ => {
                in_clock = if matches!(
                    fid,
                    F_EXTRACT_TEXT_TIMESTAMPTZ | F_DATE_PART_TEXT_TIMESTAMPTZ
                ) {
                    PG_CK_LOCAL
                } else {
                    PG_CK_PLAIN
                };
                own.clock = PG_CK_NUMBER;
                let Some((kp, st)) = grain_unit_from_const(args.cast(), true)? else {
                    return Ok(None);
                };
                own.keep = kp;
                own.stays = st;
            }
            F_TIMEZONE_TEXT_TIMESTAMPTZ => {
                in_clock = PG_CK_UTC;
                own.clock = PG_CK_PLAIN;
                // SAFETY: pure check.
                if nargs != 2 || !unsafe { sift_agg_utc_zone(list_nth(args.cast(), 0)) } {
                    return Ok(None);
                }
            }
            F_TIMESTAMP_DATE | F_TIMESTAMPTZ_DATE => {
                in_clock = PG_CK_PLAIN;
                own.clock = if fid == F_TIMESTAMP_DATE {
                    PG_CK_PLAIN
                } else {
                    PG_CK_LOCAL
                };
            }
            F_DATE_TIMESTAMP | F_DATE_TIMESTAMPTZ => {
                in_clock = if fid == F_DATE_TIMESTAMP {
                    PG_CK_PLAIN
                } else {
                    PG_CK_LOCAL
                };
                own.clock = PG_CK_PLAIN;
                own.keep = SIFT_AGG_CELL_DAY;
            }
            _ => return Ok(None),
        }
        let Some(inner) = grain_chain_of(arg, relid)? else {
            return Ok(None);
        };
        let mut out = GrainChain {
            clock: 0,
            keep: 0,
            stays: 0,
        };
        let ok = sift_rs_calendar_grain_step(
            in_clock,
            own.clock,
            own.keep,
            own.stays,
            inner.clock,
            inner.keep,
            inner.stays,
            &mut out.clock,
            &mut out.keep,
            &mut out.stays,
        );
        return Ok(ok.then_some(out));
    }
    if k != 1 {
        return Ok(None);
    }
    let mut vi = [0u64; 6];
    let _ = leaf_q(2, n, vi.as_mut_ptr().cast(), 3);
    let vartype = vi[3] as u32;
    if (vi[0] as u32) != relid
        || (vi[2] as u32) != 0
        || !matches!(vartype, DATEOID | TIMESTAMPOID | TIMESTAMPTZOID)
    {
        return Ok(None);
    }
    Ok(Some(GrainChain {
        clock: if vartype == TIMESTAMPTZOID {
            PG_CK_UTC
        } else {
            PG_CK_PLAIN
        },
        keep: 0,
        stays: ALL_CELLS,
    }))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_plan_grain_walker_node(n: *mut c_void, ctx: *mut c_void) -> bool {
    if n.is_null() {
        return false;
    }
    let mut stop = false;
    crate::plan::bridge::support::pg_call(|| {
        // SAFETY: `ctx` points to `GrainWalkCtx`.
        let c = unsafe { &mut *ctx.cast::<GrainWalkCtx>() };
        if let Some(ch) = grain_chain_of(n, c.relid)? {
            c.keep &= ch.keep;
            c.any = true;
            stop = c.keep == 0;
            return Ok(());
        }
        if node_kind(n) == 1 {
            c.keep = 0;
            stop = true;
            return Ok(());
        }
        stop = crate::plan::bridge::support::walk_ast_sub(0, n, ctx)?;
        Ok(())
    });
    stop
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_calendar_grains(e: *const c_void, relid: u32) -> c_int {
    let mut c = GrainWalkCtx {
        relid,
        keep: ALL_CELLS,
        any: false,
    };
    // SAFETY: `e` and `&mut c` are valid.
    let _ = unsafe { sift_rs_plan_grain_walker_node(e.cast_mut(), (&raw mut c).cast()) };
    if c.any { c.keep } else { 0 }
}

fn const_text_eq(node: *const c_void, expected: &str) -> Result<bool, SiftError> {
    if node_kind(node) != 2 {
        return Ok(false);
    }
    let mut c = [0u64; 4];
    let _ = leaf_q(2, node, c.as_mut_ptr().cast(), 0);
    if c[0] != 0 || (c[1] as u32) != TEXTOID {
        return Ok(false);
    }
    let mut a = planner::TextDatumGetCstring::default();

    a.value0 = c[2];
    a.execute()?;
    let s = a.value0 as usize as *mut c_char;
    let ok = pg_str_eq_ci(s, expected);
    // SAFETY: `s` was palloc'd.
    unsafe { sift_host_free(s) };
    Ok(ok)
}

pub unsafe extern "C" fn sift_agg_date_trunc_unit(
    node: *const c_void,
    stride_us: *mut i64,
) -> bool {
    if node_kind(node) != 2 {
        return false;
    }
    let mut c = [0u64; 4];
    let _ = leaf_q(2, node, c.as_mut_ptr().cast(), 0);
    if c[0] != 0 || (c[1] as u32) != TEXTOID {
        return false;
    }
    let mut ok = false;
    crate::plan::bridge::support::pg_call(|| {
        let mut a = planner::TextDatumGetCstring::default();

        a.value0 = c[2];
        a.execute()?;
        let s = a.value0 as usize as *mut c_char;
        // SAFETY: `s` and `stride_us` are valid.
        ok = unsafe { sift_rs_date_trunc_unit(s, cstr_len(s), stride_us) };
        // SAFETY: `s` was palloc'd.
        unsafe { sift_host_free(s) };
        Ok(())
    });
    ok
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_date_trunc_source(
    expr: *const c_void,
    stride_us: *mut i64,
) -> *const c_void {
    if node_kind(expr) != 3 {
        return ptr::null();
    }
    let mut out: *const c_void = ptr::null();
    crate::plan::bridge::support::pg_call(|| {
        let mut fi = [0u64; 5];
        let _ = leaf_q(2, expr, fi.as_mut_ptr().cast(), 1);
        let fid = fi[0] as u32;
        let args = fi[4] as usize as *const sift_abi::PgList;
        let nargs = list_len(args.cast());
        let mut src = if fid == F_DATE_TRUNC_TEXT_TIMESTAMPTZ_TEXT
            && nargs == 3
            && const_text_eq(list_nth(args.cast(), 2), "Etc/UTC")?
        {
            list_nth(args.cast(), 1)
        } else if fid == F_DATE_TRUNC_TEXT_TIMESTAMP && nargs == 2 {
            list_nth(args.cast(), 1)
        } else {
            return Ok(());
        };
        if node_kind(src) == 3 {
            let mut cfi = [0u64; 5];
            let _ = leaf_q(2, src, cfi.as_mut_ptr().cast(), 1);
            let cfid = cfi[0] as u32;
            let cargs = cfi[4] as usize as *const sift_abi::PgList;
            if cfid == F_TIMESTAMP_DATE {
                src = list_nth(cargs.cast(), 0);
            } else if cfid == F_TIMEZONE_TEXT_TIMESTAMPTZ
                && const_text_eq(list_nth(cargs.cast(), 0), "Etc/UTC")?
            {
                src = list_nth(cargs.cast(), 1);
            }
        }
        let unit_node = list_nth(args.cast(), 0);
        if node_kind(unit_node) == 2 {
            let mut uc = [0u64; 4];
            let _ = leaf_q(2, unit_node, uc.as_mut_ptr().cast(), 0);
            if uc[0] == 0 && (uc[1] as u32) == TEXTOID {
                let mut a = planner::TextDatumGetCstring::default();

                a.value0 = uc[2];
                a.execute()?;
                let s = a.value0 as usize as *mut c_char;
                // SAFETY: `s` and `stride_us` are valid.
                let ok = unsafe { sift_rs_date_trunc_unit(s, cstr_len(s), stride_us) };
                // SAFETY: `s` was palloc'd.
                unsafe { sift_host_free(s) };
                if ok {
                    out = src;
                }
            }
        }
        Ok(())
    });
    out
}

/* ---- 4. Fact, Distinct & Semi-Scope Helpers ---- */

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_compile_fact_source(
    p: *mut c_void,
    extra: *mut c_void,
    rel: *mut c_void,
) -> bool {
    let mut ok = false;
    crate::plan::bridge::support::pg_call(|| {
        let mut ga = planner::AggGroupExprsOf::default();

        ga.arg0 = p;
        ga.execute()?;
        let groups = ga.value0 as usize as *mut c_void;
        let mut pi = [0u64; 16];
        let _ = leaf_q(6, p, pi.as_mut_ptr().cast(), 0);
        if pi[2] != 0 {
            let mut a = planner::AggPlanIndex::default();

            a.arg0 = p;
            a.arg1 = rel;
            a.execute()?;
        } else {
            let mut a = planner::AggPlanTable::default();

            a.arg0 = p;
            a.execute()?;
            if a.value0 == 0 {
                return Ok(());
            }
        }
        let mut ca = planner::AggCompileOn::default();

        ca.arg0 = p;
        ca.arg1 = extra;
        ca.arg2 = groups;
        ca.execute()?;
        if ca.value0 != 0 {
            ok = true;
            return Ok(());
        }
        let mut wi = [0u64; 11];
        let _ = leaf_q(6, p, wi.as_mut_ptr().cast(), 1);
        if wi[10] != AGG_REFUSE_WHERE {
            return Ok(());
        }
        let _ = leaf_q(6, p, ptr::null(), 2);
        ca.execute()?;
        ok = ca.value0 != 0;
        Ok(())
    });
    ok
}

#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_agg_compile_fact(
    root: *mut sift_abi::HostPlannerInfo,
    fact: *mut c_void,
    out_rel: *mut c_void,
    ix: *mut c_void,
    extra: *mut c_void,
    spec: *mut c_void,
    scan_tlist: *mut *mut sift_abi::PgList,
) -> bool {
    let mut ok = false;
    crate::plan::bridge::support::pg_call(|| {
        let mut a = planner::AggSourceOpen {
            arg0: root.cast(),
            arg1: fact,
            arg2: out_rel,
            arg3: ix,
            arg4: extra,
            arg5: spec,
            arg6: scan_tlist.cast(),
            ..Default::default()
        };
        a.execute()?;
        ok = a.value0 != 0;
        Ok(())
    });
    ok
}

pub unsafe extern "C" fn sift_agg_distinct_paths(
    root: *mut sift_abi::HostPlannerInfo,
    input_rel: *mut sift_abi::HostRelOptInfo,
    output_rel: *mut sift_abi::HostRelOptInfo,
) {
    crate::plan::bridge::support::pg_call(|| {
        let mut ri = [0u64; 5];
        let _ = leaf_q(4, root.cast(), ri.as_mut_ptr().cast(), 3);
        let q = ri[0] as usize as *const c_void;
        let mut qi = [0u64; 8];
        let _ = leaf_q(4, q, qi.as_mut_ptr().cast(), 0);
        let fl = qi[1];
        if (fl & 64) == 0
            || (fl & 2048) != 0
            || (fl & 1024) != 0
            || (fl & 8192) != 0
            || (fl & 32) != 0
            || (fl & 128) != 0
            || ri[4] == 0
        {
            return Ok(());
        }
        let mut sa = planner::AggStageTarget::default();

        sa.arg0 = root.cast();
        sa.arg1 = output_rel.cast();
        sa.execute()?;
        let mut keys: *mut c_void = ptr::null_mut();
        let dcl = qi[6] as usize as *const sift_abi::PgList;
        let tlist = qi[3] as usize as *mut c_void;
        for i in 0..list_len(dcl.cast()) {
            let mut ka = planner::Lappend2313::default();

            ka.arg0 = list_nth(dcl.cast(), i);
            ka.arg1 = tlist;
            ka.arg2 = keys;
            ka.execute()?;
            keys = ka.arg2;
        }
        let mut ir = [0u64; 12];
        let _ = leaf_q(4, input_rel.cast(), ir.as_mut_ptr().cast(), 4);
        let call_paths = |sub: i64| -> Result<(), SiftError> {
            let mut pa = planner::AggregatePaths::default();
            pa.variant = sub;
            pa.arg0 = root.cast();
            pa.arg1 = input_rel.cast();
            pa.arg2 = output_rel.cast();
            pa.arg3 = keys;
            pa.execute()
        };
        if ir[9] == RELOPT_JOINREL {
            call_paths(14)?;
        } else {
            let mut sh = planner::AggPlanShape::default();

            sh.arg0 = root.cast();
            sh.arg1 = input_rel.cast();
            sh.arg2 = output_rel.cast();
            sh.execute()?;
            if sh.value0 == 0 {
                return Ok(());
            }
            if ir[5] != 0 && leaf_q(1, root.cast(), ir[10] as usize as *const c_void, 11) != 0 {
                call_paths(15)?;
            } else {
                call_paths(14)?;
                call_paths(16)?;
            }
        }
        Ok(())
    });
}

#[repr(C)]
struct DistinctScopeWalk {
    found: bool,
    in_sublink: c_int,
}

fn distinct_scope_ok(q: *const c_void) -> Result<bool, SiftError> {
    let mut qi = [0u64; 8];
    let _ = leaf_q(4, q, qi.as_mut_ptr().cast(), 0);
    let fl = qi[1];
    let fromlist = qi[7] as usize as *const sift_abi::PgList;
    let flen = list_len(fromlist.cast());
    let joined =
        (fl & 8) != 0 || flen > 1 || (flen == 1 && node_kind(list_nth(fromlist.cast(), 0)) == 13);
    let bad = 2048 | 1024 | 8192 | 32 | 128 | 16 | 4096 | 256 | 1;
    if qi[0] != CMD_SELECT || (fl & 64) == 0 || (fl & bad) != 0 || !joined {
        return Ok(false);
    }
    let mut va = planner::ContainVolatileFunctions233::default();

    va.arg0 = qi[3] as usize as *mut c_void;
    va.execute()?;
    if va.value0 != 0 {
        return Ok(false);
    }
    let rtable = qi[2] as usize as *const sift_abi::PgList;
    for i in 0..list_len(rtable.cast()) {
        let mut ri = [0u64; 7];
        let _ = leaf_q(4, list_nth(rtable.cast(), i), ri.as_mut_ptr().cast(), 1);
        // SAFETY: pure lookup.
        if ri[0] == RTE_RELATION && unsafe { sift_agg_rel_scannable(ri[1] as u32) } {
            return Ok(true);
        }
    }
    Ok(false)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_plan_distinct_walker_node(
    n: *mut c_void,
    ctx: *mut c_void,
) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if n.is_null() || leaf_q(1, n, ptr::null(), 9) != 0 {
            return false;
        }
        let mut ret = false;
        crate::plan::bridge::support::pg_call(|| {
            let w = &mut *ctx.cast::<DistinctScopeWalk>();
            let k = node_kind(n);
            if k == 12 {
                let delta = i32::from(leaf_q(2, n, ptr::null(), 9) != 0);
                w.in_sublink += delta;
                let mut a = planner::ExpressionTreeWalker231::default();

                a.arg0 = n;
                a.arg1 = ctx;
                let r = a.execute();
                w.in_sublink -= delta;
                r?;
                ret = a.value0 != 0;
                return Ok(());
            }
            if k != 11 {
                let mut a = planner::ExpressionTreeWalker231::default();

                a.arg0 = n;
                a.arg1 = ctx;
                a.execute()?;
                ret = a.value0 != 0;
                return Ok(());
            }
            if w.in_sublink == 0 && distinct_scope_ok(n)? {
                w.found = true;
                let mut qi = [0u64; 8];
                let _ = leaf_q(4, n, qi.as_mut_ptr().cast(), 0);
                let mut cpy = planner::CopyObject::default();

                cpy.arg0 = qi[6] as usize as *mut c_void;
                cpy.execute()?;
                let _ = leaf_q(5, n, cpy.value0 as usize as *const c_void, 6);
            }
            let mut qi = [0u64; 8];
            let _ = leaf_q(4, n, qi.as_mut_ptr().cast(), 0);
            let ctes = qi[4] as usize as *const sift_abi::PgList;
            for i in 0..list_len(ctes.cast()) {
                let mut ci = [0u64; 5];
                let _ = leaf_q(4, list_nth(ctes.cast(), i), ci.as_mut_ptr().cast(), 5);
                let saved = w.in_sublink;
                w.in_sublink = 0;
                let _ = sift_rs_plan_distinct_walker_node(ci[4] as usize as *mut c_void, ctx);
                w.in_sublink = saved;
            }
            let rtable = qi[2] as usize as *const sift_abi::PgList;
            for i in 0..list_len(rtable.cast()) {
                let mut ri = [0u64; 7];
                let _ = leaf_q(4, list_nth(rtable.cast(), i), ri.as_mut_ptr().cast(), 1);
                if ri[0] == RTE_SUBQUERY && (ri[2] & 8) == 0 {
                    let saved = w.in_sublink;
                    w.in_sublink = 0;
                    let _ = sift_rs_plan_distinct_walker_node(ri[6] as usize as *mut c_void, ctx);
                    w.in_sublink = saved;
                }
            }
            ret = crate::plan::bridge::support::walk_ast_sub(2, n, ctx)?;
            Ok(())
        });
        ret
    }
}

pub unsafe extern "C" fn sift_agg_distinct_semi_scope(q: *mut c_void) -> bool {
    if q.is_null() {
        return false;
    }
    let mut qi = [0u64; 8];
    let _ = leaf_q(4, q, qi.as_mut_ptr().cast(), 0);
    if qi[0] != CMD_SELECT {
        return false;
    }
    let mut w = DistinctScopeWalk {
        found: false,
        in_sublink: 0,
    };
    // SAFETY: `q` and `&mut w` are valid.
    let _ = unsafe { sift_rs_plan_distinct_walker_node(q, (&raw mut w).cast()) };
    w.found
}
