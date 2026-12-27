//! Direct Rust implementations of Sift Streaming Aggregate planning
//! (`sift_agg_stream_upper_paths`, `stream_host_rs`, `stream_try_source_rs`,
//! `stream_bin_of_rs`, `sift_agg_stream_plan_path_rs`).

use crate::host::agg_index_col;
use crate::host::sift_agg_base_rel_ok;
use crate::host::sift_agg_rel_card_view;
use crate::host::sift_agg_rel_ordered;
use crate::host::sift_agg_rel_owned;
use crate::host::sift_agg_rel_sorted_by;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_pg_base::sys::pg_layout;

use sift_abi::agg::SAGG_COUNT_STAR;
use sift_agg_vexpr::ast::EK_FUNC;
use sift_agg_vexpr::ast::EK_VAR;
use sift_agg_vexpr::ast::PgAstHost;
use sift_agg_vexpr::lateral_keys::LateralKeysHost;
use sift_agg_vexpr::stream::StreamAggSpec;
use sift_agg_vexpr::stream::StreamValSpec;
use sift_agg_vexpr::stream::classify_stream_agg;
use sift_agg_vexpr::stream::compute_stream_costs;
use sift_agg_vexpr::stream::date_trunc_fixed_bin;
use sift_agg_vexpr::stream::stream_is_parallel_safe;
use sift_host::SiftError;

use crate::abi::misc::sift_agg_forced;
use crate::guard::opt_slice;
use crate::host::sift_shape_datebin;
use crate::host::{sift_rs_stream_build_spec, sift_rs_stream_upper_paths};
use crate::shared::plan::bridge_ast::PgAstBridge;
use crate::shared::plan::expr_lower::CSiftAggInput;
use crate::shared::plan::ir_shape_refuse::SiftDateBin;
use crate::shared::plan::ir_shape_refuse::SiftDateBinShape;
use crate::shared::plan::ir_shape_refuse::SiftInterval16;
use crate::shared::plan::node_stream::CStreamAggSpec;
use crate::shared::plan::node_stream::CStreamArgs;
use crate::shared::plan::node_stream::CStreamBinSpec;
use crate::shared::plan::node_stream::CStreamValSpec;
use sift_pg_base::guard::cstr_or_empty;

use crate::abi::core_args::{SiftCoreBArgs, cb_sql_stream};
use crate::common::{pg_alloc_in, pg_list_len, pg_list_nth, pg_run_void};
use crate::host::sift_agg_source_usable;
use crate::pipe::stream_exec::{CSiftAggStreamSpec, PRIV_AGGS, PRIV_INTS, PRIV_KEYS};
use crate::shared::ile_keys_src::CSiftAggRelSource;

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum StreamPlanOp {
    PlanLeaf = 50,
    BinInfo = 53,
    AggInfo = 54,
    TrySrcTlist = 55,
    TrySrcCost = 56,
    TrySrcAddPath = 57,
    PlanPath = 58,
}

/// Rust-managed planning context passed through `sift_rs_stream_upper_paths` / `build_spec`.
#[derive(Debug)]
pub struct StreamPlanCxRs {
    pub root: *mut sift_abi::HostPlannerInfo,
    pub stage: c_int,
    pub rel: *mut sift_abi::HostRelOptInfo,
    pub out: *mut c_void,
    pub extra: *mut c_void,
    pub srcs: *mut CSiftAggRelSource,
    pub nsrc: c_int,
    pub priv_list: *const c_void,
    pub in_data: *mut CSiftAggInput,
    pub spec: *mut CSiftAggStreamSpec,
}

fn sgc_expr(
    root: *mut sift_abi::HostPlannerInfo,
    sgc: *mut c_void,
) -> Result<(u64, u32, bool, bool), SiftError> {
    let mut a = SiftCoreBArgs {
        p0: root.cast(),
        p1: sgc,
        u0: 1,
        ..SiftCoreBArgs::default()
    };
    cb_sql_stream(StreamPlanOp::PlanLeaf as u32, &mut a)?;
    // p0=expr, u0=eqop, b0=desc, b1=nulls_first
    Ok((a.p0 as usize as u64, a.u0 as u32, a.b0, a.b1))
}

unsafe fn stream_bin_of_rs(
    in_data: *mut CSiftAggInput,
    expr: *const sift_abi::PgNode,
) -> Result<Option<(c_int, i64, i64)>, SiftError> {
    let mut a = SiftCoreBArgs {
        p0: in_data.cast::<c_void>(),
        p1: expr.cast_mut().cast(),
        ..SiftCoreBArgs::default()
    };
    cb_sql_stream(StreamPlanOp::BinInfo as u32, &mut a)?;
    match a.i0 {
        1 => {
            let slot = a.i1 as c_int;
            let shape = SiftDateBinShape {
                stride_const: true,
                origin_const: true,
                stride_null: a.b0,
                origin_null: a.b1,
                source_ok: !a.p2.is_null(),
                stride: SiftInterval16 {
                    time: a.u0 as i64,
                    day: (a.u1 >> 32) as i32,
                    month: a.u1 as i32,
                },
                origin: a.u2 as i64,
            };
            let mut bin: SiftDateBin = SiftDateBin::default();
            if unsafe { sift_shape_datebin(&shape, &mut bin) } != 0 {
                return Ok(None);
            }
            Ok(Some((slot, bin.stride_us, bin.origin)))
        }
        2 => {
            let slot = a.i1 as c_int;
            let unit_s = unsafe { cstr_or_empty(a.p2.cast::<c_char>()) };
            Ok(date_trunc_fixed_bin(unit_s).map(|(st, orig)| (slot, st, orig)))
        }
        _ => Ok(None),
    }
}

/// Checks base eligibility common to `sift_agg_stream_upper_paths` and `SOP_PLAN_ELIGIBLE`.
unsafe fn stream_query_eligible(
    root: *mut sift_abi::HostPlannerInfo,
    stage: c_int,
    rel: *mut sift_abi::HostRelOptInfo,
) -> Result<(bool, u64), SiftError> {
    if stage != pg_layout().upperrel_group_agg {
        return Ok((false, 0));
    }
    let mut a = SiftCoreBArgs {
        p0: root.cast(),
        p1: rel.cast(),
        u0: 2,
        ..SiftCoreBArgs::default()
    };
    cb_sql_stream(StreamPlanOp::PlanLeaf as u32, &mut a)?;
    // b0 = enable_agg && !hasTargetSRFs && groupingSets==NIL && processed_groupClause!=NIL && hasAggs
    // p0 = processed_groupClause
    let ok = a.b0 && unsafe { sift_agg_base_rel_ok(root, rel) };
    Ok((ok, a.p0 as usize as u64))
}

/// Direct Rust handler replacing C `sift_agg_stream_host` for `stream_ffi::StreamBridge`.
///
/// # Safety
/// `a` and `a.ctx` must be a valid `StreamPlanCxRs *`.
pub unsafe fn stream_host_rs(op: u32, a: &mut CStreamArgs) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let cx = &mut *a.ctx.cast::<StreamPlanCxRs>();
        let mut ast = PgAstBridge;
        match op {
            1 => {
                let (mut ok, _) = stream_query_eligible(cx.root, cx.stage, cx.rel)?;
                if ok {
                    let mut chk = SiftCoreBArgs {
                        p0: cx.root.cast(),
                        p1: cx.out,
                        i0: i64::from(cx.stage),
                        u0: 3,
                        ..SiftCoreBArgs::default()
                    };
                    cb_sql_stream(StreamPlanOp::PlanLeaf as u32, &mut chk)?;
                    ok = chk.b0;
                }
                a.flag_a = ok;
                Ok(())
            }
            2 => {
                let mut args = SiftCoreBArgs {
                    p0: cx.root.cast(),
                    p1: cx.rel.cast(),
                    u0: 4,
                    ..SiftCoreBArgs::default()
                };
                cb_sql_stream(StreamPlanOp::PlanLeaf as u32, &mut args)?;
                cx.srcs = args.p0.cast::<CSiftAggRelSource>();
                cx.nsrc = args.i0 as c_int;
                a.i32_a = cx.nsrc;
                Ok(())
            }
            3 => {
                let src = &*cx.srcs.add(a.i32_a as usize);
                a.flag_a = sift_agg_source_usable(core::ptr::from_ref(src))
                    && sift_agg_rel_ordered(src.reloid, src.is_table);
                Ok(())
            }
            4 => stream_try_source_rs(cx, a.i32_a),
            5 => {
                let priv_p = cx.priv_list as usize as u64;
                let ints = ast.list_nth(priv_p, PRIV_INTS)?;
                let indexoid = ast.list_nth_int(ints, 0)? as u32;
                let rti = ast.list_nth_int(ints, 1)? as u32;

                *cx.spec = core::mem::zeroed();
                (*cx.spec).indexoid = indexoid;
                (*cx.spec).rti = rti;

                let keys_l = ast.list_nth(priv_p, PRIV_KEYS)?;
                let aggs_l = ast.list_nth(priv_p, PRIV_AGGS)?;
                a.i32_a = ast.list_len(keys_l)? as i32;
                a.i32_b = ast.list_len(aggs_l)? as i32;
                Ok(())
            }
            6 => {
                let nk = a.i32_a.max(0) as usize;
                let na = a.i32_b.max(0) as usize;
                {
                    let sp = &mut *cx.spec;
                    sp.key_slot = pg_alloc_in::<c_int>(ptr::null_mut(), nk, 0, false)?;
                    sp.key_typid = pg_alloc_in::<u32>(ptr::null_mut(), nk, 0, false)?;
                    sp.bin = pg_alloc_in::<CStreamBinSpec>(ptr::null_mut(), nk, 0, false)?;
                    sp.filter = pg_alloc_in::<*const c_void>(ptr::null_mut(), na, 0, false)?;
                    sp.val = pg_alloc_in::<CStreamValSpec>(
                        ptr::null_mut(),
                        na,
                        core::mem::align_of::<CStreamValSpec>(),
                        false,
                    )?;
                    sp.agg = pg_alloc_in::<CStreamAggSpec>(ptr::null_mut(), na, 0, false)?;
                }
                Ok(())
            }
            7 => {
                let keys = ast.list_nth(cx.priv_list as usize as u64, PRIV_KEYS)?;
                let k_ptr = ast.list_nth(keys, a.i32_a as usize)? as usize as *const c_void;
                let mut va = SiftCoreBArgs {
                    p0: cx.in_data.cast::<c_void>(),
                    p1: k_ptr.cast_mut(),
                    u0: 1,
                    ..SiftCoreBArgs::default()
                };
                cb_sql_stream(StreamPlanOp::AggInfo as u32, &mut va)?;
                let is_var = va.b0;
                let mut slot = va.i0 as c_int;
                let mut is_bin = false;
                if !is_var
                    && let Some((bslot, stride, origin)) =
                        stream_bin_of_rs(cx.in_data, k_ptr.cast())?
                {
                    is_bin = true;
                    slot = bslot;
                    a.i64_a = stride;
                    a.i64_b = origin;
                }
                a.flag_b = is_bin;
                a.flag_a = (is_var || is_bin) && slot >= 0;
                if a.flag_a {
                    a.i32_b = slot;
                    a.u32_a = (*cx.in_data).col[slot as usize].r#type;
                    a.u32_b = ast.expr_type(k_ptr as usize as u64)?;
                }
                Ok(())
            }
            8 => {
                let aggs = ast.list_nth(cx.priv_list as usize as u64, PRIV_AGGS)?;
                let ar = ast.list_nth(aggs, a.i32_a as usize)? as usize as *mut c_void;
                let mut ai = SiftCoreBArgs {
                    p0: ar,
                    p1: cx.in_data.cast::<c_void>(),
                    u0: 2,
                    ..SiftCoreBArgs::default()
                };
                cb_sql_stream(StreamPlanOp::AggInfo as u32, &mut ai)?;
                let kind = if ai.b0 && !ai.p0.is_null() {
                    let name = cstr_or_empty(ai.p0.cast::<c_char>());
                    classify_stream_agg(name, ai.b1).unwrap_or(-1)
                } else {
                    -1
                };
                a.flag_a = kind >= 0;
                if !a.flag_a {
                    return Ok(());
                }
                a.i32_b = kind;
                a.u32_a = ai.u0 as u32;
                a.i32_c = ai.i0 as i32;
                a.ptr_a = ai.p1;
                a.i32_d = -1;
                if (kind as u32) != SAGG_COUNT_STAR {
                    let slot = ai.i1 as c_int;
                    if slot >= 0 {
                        let col = (*cx.in_data).col[slot as usize];
                        a.i32_d = slot;
                        a.u32_b = col.r#type;
                        a.u32_c = col.typid;
                        a.i64_a = i64::from(col.scale);
                    }
                }
                Ok(())
            }
            9 => {
                let sp = &mut *cx.spec;
                let f = a.ptr_a as usize as u64;
                let nf = sp.nfilters.max(0) as usize;
                let mut found = -1i32;
                for i in 0..nf {
                    if ast.equal_nodes((*sp.filter.add(i)) as usize as u64, f)? {
                        found = i as i32;
                        break;
                    }
                }
                if found < 0 {
                    found = sp.nfilters;
                    *sp.filter.add(found as usize) = a.ptr_a;
                    sp.nfilters += 1;
                }
                a.i32_a = found;
                Ok(())
            }
            10 => {
                {
                    unsafe fn copy_if<T>(src: *const c_void, dst: *mut T, n: i32) {
                        if n > 0 {
                            unsafe { ptr::copy_nonoverlapping(src.cast::<T>(), dst, n as usize) };
                        }
                    }
                    let sp = &mut *cx.spec;
                    let ptrs = a.ptr_a.cast::<*const c_void>();
                    (sp.nkeys, sp.nbins, sp.nvals, sp.naggs) = (a.i32_a, a.i32_b, a.i32_c, a.i32_d);
                    copy_if(*ptrs.add(0), sp.key_slot, a.i32_a);
                    copy_if(*ptrs.add(1), sp.key_typid, a.i32_a);
                    copy_if(*ptrs.add(2), sp.bin, a.i32_b);
                    copy_if(*ptrs.add(3), sp.val, a.i32_c);
                    copy_if(*ptrs.add(4), sp.agg, a.i32_d);
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }
}

fn stream_try_source_rs(p: &mut StreamPlanCxRs, idx: c_int) -> Result<(), SiftError> {
    let mut ast = PgAstBridge;
    let src = unsafe { &*p.srcs.add(idx as usize) };
    let (_, group_clause) = unsafe { stream_query_eligible(p.root, p.stage, p.rel)? };
    let ngc = ast.list_len(group_clause)?;
    if ngc == 0 {
        return Ok(());
    }
    let mut keys: u64 = 0;
    let mut var_atts = [0i32; 16];
    let mut nvar = 0usize;
    let mut all_vars = ngc <= 16;
    for i in 0..ngc {
        let sgc = ast.list_nth(group_clause, i)? as usize as *mut c_void;
        let (e, eqop, desc, nulls_first) = sgc_expr(p.root, sgc)?;
        // Check Var or FuncExpr via expr_kind / var_info
        let kind = ast.expr_kind(e)?;
        let is_var = kind == EK_VAR;
        let is_func = kind == EK_FUNC;
        if (!is_var && !is_func) || eqop == 0 || desc || nulls_first {
            return Ok(());
        }
        keys = ast.list_append(keys, e)?;
        if all_vars {
            if is_var {
                let vi = ast.var_info(e)?;
                if vi.varno == src.scan_relid && vi.varattno > 0 {
                    let att = if src.is_table {
                        c_int::from(vi.varattno)
                    } else {
                        let col = unsafe { agg_index_col(src.ix, vi.varattno) };
                        if col < 0 {
                            all_vars = false;
                            0
                        } else {
                            col + 1
                        }
                    };
                    if all_vars {
                        var_atts[nvar] = att;
                        nvar += 1;
                    }
                } else {
                    all_vars = false;
                }
            } else {
                all_vars = false;
            }
        }
    }
    if all_vars
        && !unsafe {
            sift_agg_rel_sorted_by(src.reloid, src.is_table, var_atts.as_ptr(), nvar as c_int)
        }
    {
        return Ok(());
    }

    // Build scan_tlist, aggs, quals, priv via compact leaf + PgAstBridge
    let mut tq = SiftCoreBArgs {
        p0: p.rel.cast(),
        p1: p.out,
        p2: p.extra,
        p3: keys as usize as *mut c_void,
        u0: u64::from(src.reloid),
        b0: src.is_table,
        ..SiftCoreBArgs::default()
    };
    cb_sql_stream(StreamPlanOp::TrySrcTlist as u32, &mut tq)?;
    if !tq.b0 {
        return Ok(());
    }
    let priv_list = tq.p0;
    let quals = tq.p1;
    let scan_tlist = tq.p2;

    let mut in_data = src.input;
    let mut spec: CSiftAggStreamSpec = unsafe { core::mem::zeroed() };
    let mut spec_cx = StreamPlanCxRs {
        root: p.root,
        stage: p.stage,
        rel: p.rel,
        out: p.out,
        extra: p.extra,
        srcs: p.srcs,
        nsrc: p.nsrc,
        priv_list,
        in_data: (&raw mut in_data).cast(),
        spec: &raw mut spec,
    };
    let mut built = false;
    unsafe { sift_rs_stream_build_spec((&raw mut spec_cx).cast::<c_void>(), &mut built) }?;
    if !built {
        return Ok(());
    }
    let nkeys = spec.nkeys.max(0) as usize;
    let mut atts = vec![0i32; nkeys.max(1)];
    for (i, slot) in atts.iter_mut().enumerate().take(nkeys) {
        let kslot = unsafe { *spec.key_slot.add(i) } as usize;
        *slot = c_int::from(in_data.col[kslot].attno);
    }
    if !unsafe { sift_agg_rel_sorted_by(src.reloid, src.is_table, atts.as_ptr(), spec.nkeys) } {
        return Ok(());
    }
    let view = if src.is_table {
        ptr::null()
    } else {
        unsafe { sift_agg_rel_card_view(src.reloid, false) }
    };
    let mut costs = [0.0f64; 8];
    let mut cc = SiftCoreBArgs {
        p0: p.root.cast(),
        p1: p.rel.cast(),
        p2: (src as *const CSiftAggRelSource)
            .cast_mut()
            .cast::<c_void>(),
        p3: (&raw mut spec).cast::<c_void>(),
        p4: (&raw mut in_data).cast::<c_void>(),
        i0: view as usize as i64,
        i1: p.extra as usize as i64,
        u0: quals as usize as u64,
        u1: scan_tlist as usize as u64,
        u2: costs.as_mut_ptr() as usize as u64,
        d0: f64::from_bits(keys),
        b0: true,
        ..SiftCoreBArgs::default()
    };
    cb_sql_stream(StreamPlanOp::TrySrcCost as u32, &mut cc)?;
    if !cc.b0 {
        return Ok(());
    }
    let (startup, total) =
        compute_stream_costs(costs[0], costs[1], costs[2], costs[3], costs[4], costs[5]);
    let naggs = spec.naggs.max(0) as usize;
    let nvals = spec.nvals.max(0) as usize;
    let aggs: Vec<StreamAggSpec> = unsafe { opt_slice(spec.agg, naggs) }
        .iter()
        .map(StreamAggSpec::from)
        .collect();
    let vals: Vec<StreamValSpec> = unsafe { opt_slice(spec.val, nvals) }
        .iter()
        .map(StreamValSpec::from)
        .collect();
    let par_safe = stream_is_parallel_safe(cc.b1, cc.d0 != 0.0, &aggs, &vals);
    let mut add = SiftCoreBArgs {
        p0: p.root.cast(),
        p1: p.out,
        p2: priv_list,
        d0: sift_agg_forced(startup),
        d1: sift_agg_forced(total),
        u0: costs[3].to_bits(),
        b1: par_safe,
        ..SiftCoreBArgs::default()
    };
    cb_sql_stream(StreamPlanOp::TrySrcAddPath as u32, &mut add)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_stream_upper_paths(
    root: *mut sift_abi::HostPlannerInfo,
    stage: c_int,
    input_rel: *mut sift_abi::HostRelOptInfo,
    output_rel: *mut sift_abi::HostRelOptInfo,
    extra: *mut c_void,
) {
    pg_run_void(|| unsafe {
        let (ok, group_clause) = stream_query_eligible(root, stage, input_rel)?;
        if !ok {
            return Ok(());
        }
        let mut ast = PgAstBridge;
        let snap = ast.rel_snap(input_rel as usize as u64)?;
        if snap.is_baserel {
            let relid = snap.relid;
            let rte = LateralKeysHost::planner_rt_fetch(&mut ast, root as usize as u64, relid)?;
            let rte_info = ast.rte_info(root as usize as u64, rte)?;
            if rte_info.kind == pg_layout().rte_relation && sift_agg_rel_owned(rte_info.relid, true)
            {
                let mut chk = SiftCoreBArgs {
                    p0: input_rel.cast(),
                    u0: 5,
                    ..SiftCoreBArgs::default()
                };
                cb_sql_stream(StreamPlanOp::PlanLeaf as u32, &mut chk)?;
                // b0 = has_col_idx
                if !chk.b0 {
                    if !sift_agg_rel_ordered(rte_info.relid, true) {
                        return Ok(());
                    }
                    let ngc = pg_list_len(group_clause as usize as *const sift_abi::PgList)?;
                    if ngc <= 16 {
                        let mut va = [0i32; 16];
                        let mut nv = 0usize;
                        let mut av = true;
                        for i in 0..ngc {
                            let sgc =
                                pg_list_nth(group_clause as usize as *const sift_abi::PgList, i)?;
                            let (e, _, _, _) = sgc_expr(root, sgc)?;
                            if ast.expr_kind(e)? == EK_VAR {
                                let vi = ast.var_info(e)?;
                                if vi.varno == relid && vi.varattno > 0 {
                                    va[nv] = c_int::from(vi.varattno);
                                    nv += 1;
                                    continue;
                                }
                            }
                            av = false;
                            break;
                        }
                        if av
                            && !sift_agg_rel_sorted_by(
                                rte_info.relid,
                                true,
                                va.as_ptr(),
                                nv as c_int,
                            )
                        {
                            return Ok(());
                        }
                    }
                }
            }
        }
        let mut cx = StreamPlanCxRs {
            root,
            stage,
            rel: input_rel,
            out: output_rel.cast(),
            extra,
            srcs: ptr::null_mut(),
            nsrc: 0,
            priv_list: ptr::null(),
            in_data: ptr::null_mut(),
            spec: ptr::null_mut(),
        };
        sift_rs_stream_upper_paths((&raw mut cx).cast::<c_void>())
    });
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_stream_plan_path_rs(
    root: *mut sift_abi::HostPlannerInfo,
    _rel: *mut c_void,
    best: *mut c_void,
    tlist: *mut sift_abi::PgList,
    _clauses: *mut c_void,
    _custom_plans: *mut c_void,
) -> *mut c_void {
    let mut out = ptr::null_mut();
    pg_run_void(|| {
        let mut a = SiftCoreBArgs {
            p0: root.cast(),
            p1: best,
            p2: tlist.cast(),
            ..SiftCoreBArgs::default()
        };
        cb_sql_stream(StreamPlanOp::PlanPath as u32, &mut a)?;
        out = a.p0;
        Ok(())
    });
    out
}
