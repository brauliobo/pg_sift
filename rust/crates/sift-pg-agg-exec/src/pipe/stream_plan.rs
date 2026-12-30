use crate::abi::core_args::SiftCoreBArgs;
use crate::abi::misc::sift_agg_forced;
use crate::common::{pg_alloc_in, pg_list_len, pg_run_void};
use crate::guard::opt_slice;
use crate::host::{
    agg_index_col, sift_agg_base_rel_ok, sift_agg_rel_card_view, sift_agg_rel_ordered,
    sift_agg_rel_owned, sift_agg_rel_sorted_by, sift_agg_source_usable, sift_rs_stream_build_spec,
    sift_rs_stream_upper_paths, sift_shape_datebin,
};
use crate::pipe::sql_host::{
    stream_add_path, stream_aggregate_fields, stream_bin_fields, stream_group_clauses,
    stream_paths_stageable, stream_plan_path, stream_relation_owned, stream_relation_sources,
    stream_sort_expression, stream_source_cost, stream_source_targets, stream_variable,
};
use crate::pipe::stream_exec::{CSiftAggStreamSpec, PRIV_AGGS, PRIV_INTS, PRIV_KEYS};
use crate::shared::ile_keys_src::CSiftAggRelSource;
use crate::shared::plan::bridge_ast::PgAstBridge;
use crate::shared::plan::expr_lower::CSiftAggInput;
use crate::shared::plan::ir_shape_refuse::{SiftDateBin, SiftDateBinShape, SiftInterval16};
use crate::shared::plan::node_stream::{
    CStreamAggSpec, CStreamArgs, CStreamBinSpec, CStreamValSpec,
};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::agg::SAGG_COUNT_STAR;
use sift_agg_vexpr::ast::{EK_FUNC, EK_VAR, PgAstHost};
use sift_agg_vexpr::lateral_keys::LateralKeysHost;
use sift_agg_vexpr::stream::{
    StreamAggSpec, StreamValSpec, classify_stream_agg, compute_stream_costs, date_trunc_fixed_bin,
    stream_is_parallel_safe,
};
use sift_host::SiftError;
use sift_pg_base::guard::cstr_or_empty;
use sift_pg_base::sys::pg_layout;
use sift_pg_base::zero::FromZeros;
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
    stream_sort_expression(&mut a)?;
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
    stream_bin_fields(&mut a)?;
    match a.i0 {
        1 => {
            let slot = a.i1 as i32;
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
            let slot = a.i1 as i32;
            let unit_s = unsafe { cstr_or_empty(a.p2.cast::<c_char>()) };
            Ok(date_trunc_fixed_bin(unit_s).map(|(st, orig)| (slot, st, orig)))
        }
        _ => Ok(None),
    }
}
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
    stream_group_clauses(&mut a)?;
    let ok = a.b0 && unsafe { sift_agg_base_rel_ok(root, rel) };
    Ok((ok, a.p0 as usize as u64))
}
pub unsafe fn stream_plan_eligible(a: &mut CStreamArgs) -> Result<(), SiftError> {
    unsafe {
        let cx = &mut *a.ctx.cast::<StreamPlanCxRs>();
        {
            let (mut ok, _) = stream_query_eligible(cx.root, cx.stage, cx.rel)?;
            if ok {
                let mut chk = SiftCoreBArgs {
                    p0: cx.root.cast(),
                    p1: cx.out,
                    i0: i64::from(cx.stage),
                    u0: 3,
                    ..SiftCoreBArgs::default()
                };
                stream_paths_stageable(&mut chk)?;
                ok = chk.b0;
            }
            a.flag_a = ok;
            Ok(())
        }
    }
}
pub unsafe fn stream_spec_commit(a: &mut CStreamArgs) -> Result<(), SiftError> {
    unsafe {
        let cx = &mut *a.ctx.cast::<StreamPlanCxRs>();
        {
            {
                unsafe fn copy_if<T>(src: *const c_void, dst: *mut T, n: i32) {
                    if n > 0 {
                        unsafe {
                            sift_pg_base::guard::copy_opt(src.cast::<T>(), dst, n.max(0) as usize)
                        };
                    }
                }
                let sp = &mut *cx.spec;
                let ptrs = a.ptr_a.cast::<*const c_void>();
                (sp.nkeys, sp.nbins, sp.nvals, sp.naggs) = (a.i32_a, a.i32_b, a.i32_c, a.i32_d);
                copy_if(*ptrs, sp.key_slot, a.i32_a);
                copy_if(*ptrs.add(1), sp.key_typid, a.i32_a);
                copy_if(*ptrs.add(2), sp.bin, a.i32_b);
                copy_if(*ptrs.add(3), sp.val, a.i32_c);
                copy_if(*ptrs.add(4), sp.agg, a.i32_d);
            }
            Ok(())
        }
    }
}
pub unsafe fn stream_plan_source_count(a: &mut CStreamArgs) -> Result<(), SiftError> {
    unsafe {
        let cx = &mut *a.ctx.cast::<StreamPlanCxRs>();
        {
            let mut args = SiftCoreBArgs {
                p0: cx.root.cast(),
                p1: cx.rel.cast(),
                u0: 4,
                ..SiftCoreBArgs::default()
            };
            stream_relation_sources(&mut args)?;
            cx.srcs = args.p0.cast::<CSiftAggRelSource>();
            cx.nsrc = args.i0 as i32;
            a.i32_a = cx.nsrc;
            Ok(())
        }
    }
}
pub unsafe fn stream_plan_source_usable(a: &mut CStreamArgs) -> Result<(), SiftError> {
    unsafe {
        let cx = &mut *a.ctx.cast::<StreamPlanCxRs>();
        {
            let src = &*cx.srcs.add(a.i32_a as usize);
            a.flag_a = sift_agg_source_usable(core::ptr::from_ref(src))
                && sift_agg_rel_ordered(src.reloid, src.is_table);
            Ok(())
        }
    }
}
pub unsafe fn stream_plan_try_source(a: &mut CStreamArgs) -> Result<(), SiftError> {
    unsafe {
        let cx = &mut *a.ctx.cast::<StreamPlanCxRs>();
        stream_try_source_rs(cx, a.i32_a)
    }
}
pub unsafe fn stream_spec_counts(a: &mut CStreamArgs) -> Result<(), SiftError> {
    unsafe {
        let cx = &mut *a.ctx.cast::<StreamPlanCxRs>();
        let mut ast = PgAstBridge;
        {
            let priv_p = cx.priv_list as usize as u64;
            let ints = ast.list_nth(priv_p, PRIV_INTS)?;
            let indexoid = ast.list_nth_int(ints, 0)? as u32;
            let rti = ast.list_nth_int(ints, 1)? as u32;
            *cx.spec = FromZeros::new_zeroed();
            (*cx.spec).indexoid = indexoid;
            (*cx.spec).rti = rti;
            let keys_l = ast.list_nth(priv_p, PRIV_KEYS)?;
            let aggs_l = ast.list_nth(priv_p, PRIV_AGGS)?;
            a.i32_a = ast.list_len(keys_l)? as i32;
            a.i32_b = ast.list_len(aggs_l)? as i32;
            Ok(())
        }
    }
}
pub unsafe fn stream_spec_alloc(a: &mut CStreamArgs) -> Result<(), SiftError> {
    unsafe {
        let cx = &mut *a.ctx.cast::<StreamPlanCxRs>();
        {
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
    }
}
pub unsafe fn stream_spec_read_key(a: &mut CStreamArgs) -> Result<(), SiftError> {
    unsafe {
        let cx = &mut *a.ctx.cast::<StreamPlanCxRs>();
        let mut ast = PgAstBridge;
        {
            let keys = ast.list_nth(cx.priv_list as usize as u64, PRIV_KEYS)?;
            let k_ptr =
                crate::abi::pg_leaves::u64_p::<c_void>(ast.list_nth(keys, a.i32_a as usize)?);
            let mut va = SiftCoreBArgs {
                p0: cx.in_data.cast::<c_void>(),
                p1: k_ptr,
                u0: 1,
                ..SiftCoreBArgs::default()
            };
            stream_variable(&mut va)?;
            let is_var = va.b0;
            let mut slot = va.i0 as i32;
            let mut is_bin = false;
            if !is_var
                && let Some((bslot, stride, origin)) = stream_bin_of_rs(cx.in_data, k_ptr.cast())?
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
    }
}
pub unsafe fn stream_spec_read_aggregate(a: &mut CStreamArgs) -> Result<(), SiftError> {
    unsafe {
        let cx = &mut *a.ctx.cast::<StreamPlanCxRs>();
        let mut ast = PgAstBridge;
        {
            let aggs = ast.list_nth(cx.priv_list as usize as u64, PRIV_AGGS)?;
            let ar = crate::abi::pg_leaves::u64_p::<c_void>(ast.list_nth(aggs, a.i32_a as usize)?);
            let mut ai = SiftCoreBArgs {
                p0: ar,
                p1: cx.in_data.cast::<c_void>(),
                u0: 2,
                ..SiftCoreBArgs::default()
            };
            stream_aggregate_fields(&mut ai)?;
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
                let slot = ai.i1 as i32;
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
    }
}
pub unsafe fn stream_spec_intern_filter(a: &mut CStreamArgs) -> Result<(), SiftError> {
    unsafe {
        let cx = &mut *a.ctx.cast::<StreamPlanCxRs>();
        let mut ast = PgAstBridge;
        {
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
    for sgc in unsafe {
        crate::abi::pg_leaves::list_iter_ptr::<c_void>(crate::abi::pg_leaves::u64_p(group_clause))
    } {
        let (e, eqop, desc, nulls_first) = sgc_expr(p.root, sgc)?;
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
            sift_agg_rel_sorted_by(src.reloid, src.is_table, var_atts.as_ptr(), nvar as i32)
        }
    {
        return Ok(());
    }
    let mut tq = SiftCoreBArgs {
        p0: p.rel.cast(),
        p1: p.out,
        p2: p.extra,
        p3: crate::abi::pg_leaves::u64_p::<c_void>(keys),
        u0: u64::from(src.reloid),
        b0: src.is_table,
        ..SiftCoreBArgs::default()
    };
    stream_source_targets(&mut tq)?;
    if !tq.b0 {
        return Ok(());
    }
    let priv_list = tq.p0;
    let quals = tq.p1;
    let scan_tlist = tq.p2;
    let mut in_data = src.input;
    let mut spec = CSiftAggStreamSpec::default();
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
    stream_source_cost(&mut cc)?;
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
    stream_add_path(&mut add)
}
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
                stream_relation_owned(&mut chk)?;
                if !chk.b0 {
                    if !sift_agg_rel_ordered(rte_info.relid, true) {
                        return Ok(());
                    }
                    let ngc = pg_list_len(crate::abi::pg_leaves::u64_p(group_clause))?;
                    if ngc <= 16 {
                        let mut va = [0i32; 16];
                        let mut nv = 0usize;
                        let mut av = true;
                        for sgc in crate::abi::pg_leaves::list_iter_ptr::<c_void>(
                            crate::abi::pg_leaves::u64_p(group_clause),
                        ) {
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
                            && !sift_agg_rel_sorted_by(rte_info.relid, true, va.as_ptr(), nv as i32)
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
        stream_plan_path(&mut a)?;
        out = a.p0;
        Ok(())
    });
    out
}
