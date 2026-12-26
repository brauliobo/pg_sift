//! Parallel planner path construction & thread-pool pricing
//! (replaces `src/host_pg/agg_exec_par_path.c`).

use core::ffi::{c_char, c_void};
use core::mem::size_of;
use core::ptr;

use sift_host::SiftError;

use crate::agg::exec::abi::agg::CAggAcc;
use crate::agg::exec::abi::spec::CSiftAggSpec;
use crate::agg::exec::abi::vec::CSiftAggSlot64;
use crate::agg::exec::group::cube_approx::sift_agg_spec_path_avgs;
use crate::agg::exec::par::dsm::sift_agg_par_fit_workers;
use crate::agg::exec::par::plan::{CSiftAggParInput, sift_agg_par_choose_strategy};
use crate::agg::exec::par::threads::sift_rs_par_distinct_why;
use crate::c_host::sift_host_limit_get;
use crate::r3_apv_ffi::par_path_cost::{
    sift_rs_par_gather_rows, sift_rs_par_parallel_ms, sift_rs_par_total_cost,
};
use crate::r3_core_ffi::memtrack::sift_mem_raw_bytes;

use crate::agg::exec::abi::{
    par::{
        CSiftAggParNode, PG_RELOPT_BASEREL, PG_RTE_CTE, PWT_TAG_CUSTOMPATH,
        PWT_TAG_GATHERMERGEPATH, PWT_TAG_GATHERPATH, PWT_TAG_INCSORTPATH, PWT_TAG_INDEXPATH,
        PWT_TAG_LIMITPATH, PWT_TAG_MEMOIZEPATH, PWT_TAG_NESTPATH, PWT_TAG_PROJECTIONPATH,
        PWT_TAG_SORTPATH, PWT_TAG_SUBQUERYSCANPATH, SAGG_P_ROWS, SAGG_P_SERIAL, SIFT_AGG_ROWS_ALL,
        SIFT_BUDGET_HASH_MEM, SIFT_BUDGET_WORK_MEM,
    },
    win_topn::{CSiftAggAggPrice, CSiftAggScanSrc},
};
use crate::agg::exec::par::fold::agg_has_record_tail;
use crate::agg::exec::par::node::{sift_agg_par_ops, sift_agg_par_participants};
use crate::agg::exec::par::units::sift_agg_par_stream_size;
use crate::{
    agg::plan::ir::emit_cost::sift_agg_star_reads,
    agg::{
        exec::{
            abi::pg_leaves::{
                add_path, agg_exact_float, c_try, contain_subplans, cpu_operator_cost,
                create_gather_merge_path, create_gather_path, create_projection_path,
                debug_parallel_query, is_parallel_safe, lappend, list_len, list_nth_ptr,
                node_fields, node_tag, p_u64, parallel_setup_cost, parallel_tuple_cost, plan_op,
                pwt_pg_entry, sift_agg_ext_piped, sift_agg_par_min_rows,
                sift_agg_spec_part_is_table, sift_agg_spec_part_oid, sift_mem_fits,
                sift_parallel_scan, u64_p,
            },
            generic::exports::sift_agg_gen_serial_why,
        },
        plan::pb::exports::part2::sift_agg_quals_sel,
    },
    agg_plan_pl_rest_ffi::{
        path_build::{sift_agg_make_parallel_path, sift_agg_postgres_serial_path},
        pg_hooks_tail::{sift_agg_rows_count_of, sift_agg_topk_items, sift_agg_topk_of},
    },
    ile::{
        host_spec::sift_agg_spec_pack, safety::agg_query_has_rls,
        safety_pred::agg_node_has_exec_param, util::sift_agg_force_price,
    },
    pg::externs::{get_hash_memory_limit, max_parallel_workers_per_gather},
    r3_apv_ffi::s1_exports::{
        sift_agg_has_float_sum_avg, sift_agg_spec_expr_serial_why, sift_agg_spec_serial_why,
    },
    sys::crt::host::store_host::sift_store_ops_for_oid,
};

use sift_abi::agg::SAGG_OSA;

use crate::agg::exec::par::path::*;

unsafe fn unsafe_wk(
    r: *mut c_void,
    sp: *const CSiftAggSpec,
    out: *const c_void,
    hv: *mut c_void,
) -> Result<bool, SiftError> {
    // SAFETY: checks parallel safety of quals, target exprs, and HAVING.
    unsafe {
        let of = node_fields(18, out)?;
        let target_exprs: *mut c_void = u64_p(of[1]);
        Ok(!c_try(|| is_parallel_safe(r, (*sp).indexqual))?
            || !c_try(|| is_parallel_safe(r, (*sp).filter))?
            || !c_try(|| is_parallel_safe(r, target_exprs))?
            || !c_try(|| is_parallel_safe(r, hv))?)
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_par_distinct_why(sp: *const CSiftAggSpec) -> *const c_char {
    // SAFETY: `sp` is valid.
    unsafe {
        let mut nd = 0u32;
        let mut ht = false;
        for j in 0..((*sp).naggs as usize) {
            let a = (*sp).agg.add(j);
            if is_distinct_kind((*a).kind) {
                nd += 1;
            }
            ht |= agg_has_record_tail(&*a);
        }
        let max_d = sift_host_limit_get(c"par_dist".as_ptr(), u16::MAX as i64) as u32;
        sift_rs_par_distinct_why(nd, ht, (*sp).nkeys, (*sp).nsets, max_d)
    }
}

unsafe fn stmt_ser_why(r: *const c_void, rel: *const c_void) -> Result<*const c_char, SiftError> {
    let rf = node_fields(17, rel)?;
    let rtf = node_fields(19, r)?;
    if rf[3] == 0 || rtf[1] == 0 {
        Ok(c"PostgreSQL plans no workers for the statement or its table: a function that is not parallel safe, a write, a cursor".as_ptr())
    } else {
        Ok(ptr::null())
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_par_rows_serial_why(
    r: *mut c_void,
    rel: *const c_void,
    joins: bool,
) -> *const c_char {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            if max_parallel_workers_per_gather <= 0 {
                return Ok(ptr::null());
            }
            let w = stmt_ser_why(r, rel)?;
            if !w.is_null() {
                return Ok(w);
            }
            Ok(if joins {
                c"the lookup tables of its joins are loaded by the process that runs the scan"
                    .as_ptr()
            } else {
                c"a Top-N of rows reads its units in one process".as_ptr()
            })
        })
    }
}

unsafe fn quals_subp(ri: *const c_void) -> Result<bool, SiftError> {
    let n = list_len(ri);
    let mut h = false;
    for i in 0..n {
        let x = list_nth_ptr(ri, i);
        let xf = node_fields(13, x)?;
        let cl: *mut c_void = u64_p(xf[1]);
        // SAFETY: `contain_subplans` runs under `c_try`.
        h |= unsafe { c_try(|| contain_subplans(cl)) }?;
    }
    Ok(h)
}

unsafe fn unwrap_subquery_path(p: &mut *const c_void) -> Result<bool, SiftError> {
    let mut cur = *p;
    if node_tag(cur) != PWT_TAG_SUBQUERYSCANPATH {
        return Ok(true);
    }
    let pf = node_fields(15, cur)?;
    let pe = node_fields(16, cur)?;
    let rf = node_fields(17, u64_p(pf[1]))?;
    // SAFETY: checks `baserestrictinfo` and `pathtarget->exprs` for subplans.
    if unsafe { quals_subp(u64_p(rf[7]))? || c_try(|| contain_subplans(u64_p(pe[2])))? } {
        return Ok(false);
    }
    cur = u64_p(pe[3]);
    while !cur.is_null() && node_tag(cur) == PWT_TAG_PROJECTIONPATH {
        let e = node_fields(16, cur)?;
        cur = u64_p(e[3]);
    }
    *p = cur;
    Ok(true)
}

unsafe fn probed_safe(mut p: *const c_void) -> Result<bool, SiftError> {
    while !p.is_null() && node_tag(p) == PWT_TAG_PROJECTIONPATH {
        p = u64_p(node_fields(16, p)?[3]);
    }
    if p.is_null() || node_tag(p) != PWT_TAG_NESTPATH {
        return Ok(false);
    }
    let ne = node_fields(16, p)?;
    let mut o: *const c_void = u64_p(ne[3]);
    let mut i: *const c_void = u64_p(ne[4]);
    while !o.is_null() && node_tag(o) == PWT_TAG_PROJECTIONPATH {
        o = u64_p(node_fields(16, o)?[3]);
    }
    // SAFETY: unwraps subquery scan path.
    if !unsafe { unwrap_subquery_path(&mut o) }? {
        return Ok(false);
    }
    let ot = node_tag(o);
    let of = node_fields(15, o)?;
    if ot == PWT_TAG_GATHERPATH
        || ot == PWT_TAG_GATHERMERGEPATH
        || (of[4] == 0 && ot != PWT_TAG_CUSTOMPATH)
    {
        return Ok(false);
    }
    while !i.is_null() && matches!(node_tag(i), PWT_TAG_PROJECTIONPATH | PWT_TAG_MEMOIZEPATH) {
        i = u64_p(node_fields(16, i)?[3]);
    }
    // SAFETY: unwraps subquery scan path.
    if !unsafe { unwrap_subquery_path(&mut i) }? {
        return Ok(false);
    }
    if !i.is_null() && node_tag(i) == PWT_TAG_LIMITPATH {
        i = u64_p(node_fields(16, i)?[3]);
    }
    while !i.is_null()
        && matches!(
            node_tag(i),
            PWT_TAG_PROJECTIONPATH | PWT_TAG_SORTPATH | PWT_TAG_INCSORTPATH
        )
    {
        i = u64_p(node_fields(16, i)?[3]);
    }
    if i.is_null() {
        return Ok(false);
    }
    let it = node_tag(i);
    let inf = node_fields(15, i)?;
    let ine = node_fields(16, i)?;
    let irf = node_fields(17, u64_p(inf[1]))?;
    // SAFETY: checks subplans in inner path.
    if it == PWT_TAG_GATHERPATH
        || it == PWT_TAG_GATHERMERGEPATH
        || unsafe { quals_subp(u64_p(irf[7]))? || c_try(|| contain_subplans(u64_p(ine[2])))? }
    {
        return Ok(false);
    }
    Ok(inf[4] != 0 || it == PWT_TAG_INDEXPATH)
}

unsafe fn leader_plan(p: *const c_void, pr: bool) -> Result<bool, SiftError> {
    let pf = node_fields(15, p)?;
    if pf[4] != 0 {
        return Ok(true);
    }
    let pe = node_fields(16, p)?;
    let rf = node_fields(17, u64_p(pf[1]))?;
    // SAFETY: checks baserel, subplans, CTE, and subquery subpath.
    if rf[1] != PG_RELOPT_BASEREL
        || unsafe { quals_subp(u64_p(rf[7]))? || c_try(|| contain_subplans(u64_p(pe[2])))? }
    {
        return Ok(false);
    }
    if rf[2] == PG_RTE_CTE {
        return Ok(true);
    }
    if node_tag(p) != PWT_TAG_SUBQUERYSCANPATH {
        return Ok(false);
    }
    let sub: *const c_void = u64_p(pe[3]);
    let sf = node_fields(15, sub)?;
    Ok(sf[4] != 0 || (pr && unsafe { probed_safe(sub)? }))
}

unsafe fn par_safe_ch(
    root: *mut c_void,
    cp: *mut c_void,
    ext: *const crate::agg::exec::abi::spec::CSiftAggExt,
) -> Result<*mut c_void, SiftError> {
    let mut safe: *mut c_void = ptr::null_mut();
    let n = list_len(cp);
    // SAFETY: selects parallel-safe lookup child paths.
    unsafe {
        for d in 0..n {
            let ch = list_nth_ptr(cp, d);
            let pr = !ext.is_null() && d < (*ext).ndims && (*ext).dim[d as usize].probed;
            let cf = node_fields(15, ch)?;
            let parent: *mut c_void = u64_p(cf[1]);
            let ch_target: *mut c_void = u64_p(cf[2]);
            let prf = node_fields(18, parent)?;
            if prf[3] != 0 {
                return Ok(ptr::null_mut());
            }
            let mut best: *mut c_void = if leader_plan(ch, pr)? && cf[3] == 0 {
                ch
            } else {
                ptr::null_mut()
            };
            if best.is_null() {
                let plist: *mut c_void = u64_p(prf[2]);
                let np = list_len(plist);
                let mut best_cost = f64::INFINITY;
                for i in 0..np {
                    let p = list_nth_ptr(plist, i);
                    let pf = node_fields(15, p)?;
                    let tc = f64::from_bits(pf[7]);
                    if pf[4] != 0 && pf[3] == 0 && (best.is_null() || tc < best_cost) {
                        best = p;
                        best_cost = tc;
                    }
                }
            }
            if !best.is_null() {
                let bf = node_fields(15, best)?;
                if bf[2] != p_u64(ch_target) {
                    let bp: *mut c_void = u64_p(bf[1]);
                    best = c_try(|| create_projection_path(root, bp, best, ch_target))?;
                }
            }
            if best.is_null() || !leader_plan(best, pr)? {
                return Ok(ptr::null_mut());
            }
            safe = c_try(|| lappend(safe, best))?;
        }
    }
    Ok(safe)
}

unsafe fn lk_ser_why(
    r: *mut c_void,
    sp: *const CSiftAggSpec,
    cp: *mut c_void,
    passes: f64,
) -> Result<*const c_char, SiftError> {
    // SAFETY: validates star lookup join parallel safety.
    unsafe {
        let x = &*(*sp).ext;
        if x.ndims > 0 && cp.is_null() {
            return Ok(c"the plan of a lookup table is not parallel safe".as_ptr());
        }
        if !c_try(|| is_parallel_safe(r, x.kexpr))?
            || !c_try(|| is_parallel_safe(r, x.jexpr))?
            || !c_try(|| is_parallel_safe(r, x.resid))?
        {
            return Ok(c"an expression of its joins is not parallel safe".as_ptr());
        }
        if x.jexpr_row {
            return Ok(c"expressions of its joins may raise".as_ptr());
        }
        for d in 0..(x.ndims as usize) {
            if !c_try(|| is_parallel_safe(r, x.on[d]))? {
                return Ok(c"an expression of its joins is not parallel safe".as_ptr());
            }
            if (*sp).rows && star_preserves_dim(x.dim[d].mode) {
                return Ok(c"the join emits unmatched lookup rows".as_ptr());
            }
        }
        Ok(if passes > 1.0 {
            c"a lookup table past its share of work_mem is joined in passes of the scan".as_ptr()
        } else {
            ptr::null()
        })
    }
}

unsafe fn sources_par(sp: *const CSiftAggSpec) -> Result<bool, SiftError> {
    // SAFETY: checks all partition/table sources have compatible `SiftStoreParOps`.
    unsafe {
        let n = (*sp).nparts.max(1);
        let mut str_mode = false;
        let bgt = sift_mem_raw_bytes(if (*sp).rows {
            SIFT_BUDGET_WORK_MEM as i32
        } else {
            SIFT_BUDGET_HASH_MEM as i32
        });
        for k in 0..n {
            let ops = sift_store_ops_for_oid(
                sift_agg_spec_part_oid(sp, k),
                sift_agg_spec_part_is_table(sp, k),
            )
            .cast::<crate::agg::exec::abi::win_topn::CSiftStoreOps>();
            let par = if !ops.is_null() {
                sift_agg_par_ops(sp, ops.cast())
            } else {
                ptr::null()
            };
            if par.is_null() || (k != 0 && str_mode != (*par).plan_stream.is_some()) {
                return Ok(false);
            }
            str_mode = (*par).plan_stream.is_some();
            if str_mode {
                let base = size_of::<CSiftAggParNode>()
                    + (n as usize) * size_of::<CSiftAggScanSrc>()
                    + ((n as usize) + 1) * 8
                    + sift_agg_par_stream_size();
                let pw = c_try(|| ((*par).plan_window.unwrap_or_else(|| unreachable!()))())?;
                if !sift_mem_fits(bgt, base, pw) {
                    return Ok(false);
                }
            }
        }
    }
    Ok(true)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_par_add_rows(
    root: *mut c_void,
    rel: *mut c_void,
    serial: *const CSiftAggSpec,
    sc_p: *const CSiftAggAggPrice,
    path: *const c_void,
    tlist: *mut c_void,
    scan: f64,
    once: f64,
) -> *const c_char {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            if max_parallel_workers_per_gather <= 0 {
                return Ok(ptr::null());
            }
            let why = stmt_ser_why(root, rel)?;
            if !why.is_null() {
                return Ok(why);
            }
            let pf = node_fields(15, path)?;
            let pe = node_fields(16, path)?;
            let out: *mut c_void = u64_p(pf[1]);
            let mut sp = *serial;
            if !sift_parallel_scan
                || c_try(|| agg_query_has_rls(root))?
                || unsafe_wk(root, &raw const sp, out, ptr::null_mut())?
            {
                return Ok(c"a condition, an output or the scan is not parallel safe".as_ptr());
            }
            if sp.naggs > 0
                || sp.topk == SIFT_AGG_ROWS_ALL
                || !sp.topk_count.is_null()
                || sp.text_indexoid != 0
                || pe[0] == 0
            {
                return Ok(
                    c"the row scan has no fixed sorted bound or computes totals or a text search"
                        .as_ptr(),
                );
            }
            let w_expr = c_try(|| sift_agg_spec_expr_serial_why(root, (&raw const sp).cast()))?;
            if !w_expr.is_null() {
                return Ok(w_expr);
            }
            let mut ch: *mut c_void = u64_p(pe[4]);
            if !sp.ext.is_null() {
                if (*sp.ext).unnest || (*sp.ext).series.lo > 0 {
                    return Ok(c"the join expands rows outside the scan".as_ptr());
                }
                ch = par_safe_ch(root, ch, sp.ext)?;
                let mut ps = 1.0f64;
                let nch = list_len(ch);
                for d in 0..nch {
                    let c = list_nth_ptr(ch, d);
                    let cf = node_fields(15, c)?;
                    let ce = node_fields(16, c)?;
                    let mut pt = 1.0f64;
                    let _ = c_try(|| {
                        sift_agg_star_reads(
                            sp.ext.cast(),
                            d,
                            f64::from_bits(cf[5]),
                            ce[1] as i64 as f64,
                            &raw mut pt,
                        )
                    })?;
                    ps *= pt;
                }
                let wl = lk_ser_why(root, &raw const sp, ch, ps)?;
                if !wl.is_null() {
                    return Ok(wl);
                }
            }
            if !sources_par(&raw const sp)? {
                return Ok(c"the parallel scan is unavailable within work_mem".as_ptr());
            }
            let gwb = gran_wb(root, rel, &raw const sp, sc_p)?;
            let max_w = (f64::from(max_parallel_workers_per_gather)).min(gwb) as i32;
            let wk = sift_agg_par_fit_workers(max_w, true, false);
            if wk < 1 {
                return Ok(c"the granules or work_mem cannot support parallel workers".as_ptr());
            }
            let loc: *mut c_void = u64_p(plan_op(5, &[1, p_u64(path)])?[0]);
            sp.par_strategy = SAGG_P_ROWS as i32;
            sp.par_workers = wk;
            let part_f = sift_agg_par_participants(wk);
            let st_cost = once + scan / part_f;
            let tot_cost = st_cost + f64::from_bits(pf[7]) - f64::from_bits(pf[6]);
            let packed = c_try(|| sift_agg_spec_pack(&raw const sp))?;
            let priv_list = c_try(|| {
                lappend(
                    lappend(lappend(ptr::null_mut(), packed), tlist),
                    ptr::null_mut(),
                )
            })?;
            let _ = plan_op(
                5,
                &[
                    2,
                    p_u64(loc),
                    wk as u64,
                    st_cost.to_bits(),
                    tot_cost.to_bits(),
                    p_u64(ch),
                    p_u64(priv_list),
                ],
            )?;
            let mut rows = clamp_row_est(f64::from_bits(pf[5]) * part_f);
            let out_f = node_fields(18, out)?;
            let reltarget: *mut c_void = u64_p(out_f[0]);
            let loc_pk: *mut c_void = u64_p(pe[0]);
            let gm = c_try(|| {
                create_gather_merge_path(
                    root,
                    out,
                    loc,
                    reltarget,
                    loc_pk,
                    ptr::null_mut(),
                    &raw mut rows,
                )
            })?;
            c_try(|| {
                sift_agg_force_price(gm);
                add_path(out, gm);
            })?;
            Ok(ptr::null())
        })
    }
}

#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_par_add_path(
    root: *mut c_void,
    rel: *mut c_void,
    out: *mut c_void,
    serial: *const CSiftAggSpec,
    sc: *const CSiftAggAggPrice,
    mth: *const c_void,
    tlist: *mut c_void,
    hv: *mut c_void,
    groups: f64,
    stot: f64,
    ot: f64,
    cp_in: *mut c_void,
    passes: f64,
    as_w: bool,
) -> *const c_char {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            if max_parallel_workers_per_gather <= 0 {
                return Ok(ptr::null());
            }
            let mut sp = *serial;
            if sp.derived_preagg != 0 && (sp.ext.is_null() || !(*sp.ext).unnest) {
                return Ok(c"this preagg mode can only be folded by the leader".as_ptr());
            }
            let w_stmt = stmt_ser_why(root, rel)?;
            if !w_stmt.is_null() {
                return Ok(w_stmt);
            }
            let cp = par_safe_ch(root, cp_in, sp.ext)?;
            if !sp.ext.is_null() {
                let x = &*sp.ext;
                let bad_ext = if x.unnest {
                    sp.is_table || sp.nparts > 0
                } else {
                    !sift_agg_ext_piped(sp.ext.cast())
                };
                if bad_ext {
                    return Ok(
                        c"the rows it unnests are made by the process that runs the scan".as_ptr(),
                    );
                }
                if x.unnest {
                    for d in 0..(x.ndims as usize) {
                        if star_preserves_dim(x.dim[d].mode) || !x.on[d].is_null() {
                            return Ok(
                                c"a lookup join of the rows it unnests keeps its unmatched rows"
                                    .as_ptr(),
                            );
                        }
                    }
                }
            }
            if sift_agg_ext_piped(sp.ext.cast()) {
                let wl = lk_ser_why(root, &raw const sp, cp, passes)?;
                if !wl.is_null() {
                    return Ok(wl);
                }
            }
            if !sources_par(&raw const sp)? {
                return Ok(
                    c"a format it reads has no parallel scan within the hash memory budget"
                        .as_ptr(),
                );
            }
            if sp.lock_k > 0 {
                return Ok(
                    c"a LIMIT with no ORDER BY stops it at the first groups it holds".as_ptr(),
                );
            }
            if !as_w {
                return Ok(c"it computes an output in another form than the statement writes it, which a Gather does not find".as_ptr());
            }
            let w_ser = c_try(|| sift_agg_spec_serial_why(root, (&raw const sp).cast()))?;
            if !w_ser.is_null() {
                return Ok(w_ser);
            }
            let ngw = list_len(sp.gen_written);
            for i in 0..ngw {
                let a = list_nth_ptr(sp.gen_written, i);
                let wg = c_try(|| sift_agg_gen_serial_why(root, a))?;
                if !wg.is_null() {
                    return Ok(wg);
                }
            }
            let rtf = node_fields(19, root)?;
            let parse: *const c_void = u64_p(rtf[0]);
            let qf = node_fields(20, parse)?;
            let qflags = qf[1];
            let ans = if !sc.is_null() { (*sc).answered } else { 0.0 };
            if rtf[3] != 0
                && !sp.ext.is_null()
                && (*sp.ext).unnest
                && ((qflags & (16 | 1)) != 0)
                && (qflags & (32 | 64 | 2 | 4)) == 0
                && qf[6] == 0
                && qf[7] == 0
            {
                let mut tl = true;
                for k in 0..sp.nparts.max(1) {
                    let ops = sift_store_ops_for_oid(
                        sift_agg_spec_part_oid(&raw const sp, k),
                        sift_agg_spec_part_is_table(&raw const sp, k),
                    )
                    .cast::<crate::agg::exec::abi::win_topn::CSiftStoreOps>();
                    if ops.is_null() {
                        tl = false;
                        break;
                    }
                    if !(*ops).jsonb.is_null() && !(*(*ops).jsonb).two_stream_specs.is_null() {
                        continue;
                    }
                    if (*ops).preagg.is_null()
                        || (ans <= 0.0 && sp.derived_list_preagg == 0 && sp.derived_preagg == 0)
                    {
                        tl = false;
                        break;
                    }
                }
                if tl {
                    return Ok(
                        c"a two-level aggregate answers its subquery in one process from stored aggregates"
                            .as_ptr(),
                    );
                }
            }
            let k = c_try(|| sift_agg_topk_of(parse))?;
            if k > 0 && hv.is_null() && sp.nsets == 0 && sp.ntopk == 0 {
                sp.topk = k;
                if !c_try(|| sift_agg_topk_items(parse, tlist, &raw mut sp))? {
                    sp.topk = 0;
                    sp.ntopk = 0;
                } else {
                    sp.topk_count = c_try(|| sift_agg_rows_count_of(parse))?;
                }
            }
            let mut pg = 0.0;
            let gr = read_rows(root, rel, &raw const sp, sc, &mut pg, false)?;
            if parallel_setup_cost > 0.0
                && debug_parallel_query == 0
                && threads_take(&raw const sp, gr)
            {
                return Ok(c"the threads of the backend share its scan".as_ptr());
            }
            let rf = node_fields(17, rel)?;
            let rel_rows = f64::from_bits(rf[5]);
            let er = if ans > 0.0 {
                rel_rows.min(gr)
            } else {
                rel_rows
            };
            let mut pk = CostPick {
                serial_total: stot,
                once_total: ot,
                serial_ms: 0.0,
                scan_ms: scan_ms_of(&raw const sp, gr, er, groups, 1.0 - ans)?,
                rows: unnest_rows(&raw const sp, er),
                groups: clamp_row_est(groups),
                pairs: 0.0,
                topk: sp.topk,
                values: false,
                nkeys: sp.nkeys,
            };
            pk.serial_ms = pk.scan_ms
                + if groups >= COLD_GROUPS {
                    pk.rows * cold_ns(root, rel, &raw const sp)? / 1e6
                } else {
                    0.0
                };
            for j in 0..(sp.naggs as usize) {
                let a = &*sp.agg.add(j);
                pk.values |= is_distinct_kind(a.kind);
                if a.kind == SAGG_OSA {
                    let nd = key_dist(root, rel, &raw const sp, &raw const a.arg)?;
                    pk.pairs += pk.rows.min(pk.groups * if nd > 0.0 { nd } else { pk.rows });
                }
            }
            let mut hazard = sift_agg_par_distinct_why(&raw const sp);
            if hazard.is_null() && sp.text_indexoid != 0 {
                hazard = c"the text search of its index runs in one process".as_ptr();
            } else if hazard.is_null() && unsafe_wk(root, &raw const sp, out, hv)? {
                hazard =
                    c"a condition, an output or the HAVING of it is not parallel safe".as_ptr();
            }
            let max_w = sift_agg_par_fit_workers(max_parallel_workers_per_gather, false, pk.values);
            if max_w == 0 {
                return Ok(c"the hash memory budget cannot support parallel workers".as_ptr());
            }
            let inp = CSiftAggParInput {
                parallel_scan: sift_parallel_scan,
                has_rls: c_try(|| agg_query_has_rls(root))?,
                hazard,
                exact_float: agg_exact_float(),
                float_sum_avg: sift_agg_has_float_sum_avg((&raw const sp).cast()),
                has_distinct: pk.values,
                force: sift_agg_par_min_rows == 0,
                max_workers: max_w,
                nkeys: sp.nkeys,
                nsets: sp.nsets,
                _pad0: [0; 8],
                est_rows: rel_rows,
                granule_workers: gran_wb(root, rel, &raw const sp, sc)?,
                est_groups: groups,
                state_bytes: (size_of::<CSiftAggSlot64>()
                    + (sp.naggs as usize) * size_of::<CAggAcc>()
                    + 16) as f64,
                hash_limit: get_hash_memory_limit() as f64,
                cost_workers: Some(pick_workers_cb),
                cost_arg: (&raw mut pk).cast(),
            };
            let mut nw = 0i32;
            let mut why: *const c_char = ptr::null();
            let st = sift_agg_par_choose_strategy(&raw const inp, &raw mut nw, &raw mut why);
            if st == SAGG_P_SERIAL {
                return Ok(why);
            }
            let sel = if hv.is_null() {
                1.0
            } else {
                c_try(|| sift_agg_quals_sel(root, hv, 0))?
            };
            let mut tg = clamp_row_est(sift_rs_par_gather_rows(groups, pk.topk, nw) * sel);
            sp.par_strategy = st as i32;
            sp.par_workers = nw;
            sp.part_finish = false;
            sp.serial_because = ptr::null();
            let pms = sift_rs_par_parallel_ms(
                pk.scan_ms,
                pk.rows,
                pk.groups,
                pk.pairs,
                pk.nkeys,
                pk.values,
                nw,
                parallel_setup_cost,
                parallel_tuple_cost,
            );
            let ptot = sift_rs_par_total_cost(
                pk.serial_total,
                pk.once_total,
                pk.serial_ms,
                pms,
                inp.force,
            );
            let out_f = node_fields(18, out)?;
            let reltarget: *mut c_void = u64_p(out_f[0]);
            let mut cpaths = cp;
            if sift_agg_spec_path_avgs(&raw const sp) > 0 {
                let pgp =
                    c_try(|| sift_agg_postgres_serial_path(root, rel, out, reltarget, hv, groups))?;
                if pgp.is_null() {
                    return Ok(
                        c"no serial PostgreSQL fallback path is available for path averages"
                            .as_ptr(),
                    );
                }
                cpaths = c_try(|| lappend(ptr::null_mut(), pgp))?;
            }
            let packed = c_try(|| sift_agg_spec_pack(&raw const sp))?;
            let priv_list =
                c_try(|| lappend(lappend(lappend(ptr::null_mut(), packed), tlist), hv))?;
            let cpath = c_try(|| {
                sift_agg_make_parallel_path(
                    out,
                    mth,
                    ptot,
                    ptot,
                    tg / sift_agg_par_participants(nw),
                    nw,
                    ptr::null_mut(),
                    priv_list,
                    cpaths,
                )
            })?;
            let ga = c_try(|| {
                create_gather_path(root, out, cpath, reltarget, ptr::null_mut(), &raw mut tg)
            })?;
            let _ = plan_op(5, &[0, p_u64(ga), ptot.to_bits(), ptot.to_bits()])?;
            c_try(|| add_path(out, ga))?;
            let sort_pk: *mut c_void = u64_p(rtf[5]);
            if sp.topk > 0
                && sp.topk_count.is_null()
                && !sort_pk.is_null()
                && sift_agg_spec_path_avgs(&raw const sp) == 0
            {
                let ord: *mut c_void = u64_p(plan_op(5, &[1, p_u64(cpath)])?[0]);
                let _ = plan_op(5, &[3, p_u64(ord), p_u64(sort_pk)])?;
                let mg = c_try(|| {
                    create_gather_merge_path(
                        root,
                        out,
                        ord,
                        reltarget,
                        sort_pk,
                        ptr::null_mut(),
                        &raw mut tg,
                    )
                })?;
                let mg_tot = ptot + 2.0 * cpu_operator_cost * tg * f64::from(nw + 1).log2();
                let _ = plan_op(5, &[0, p_u64(mg), ptot.to_bits(), mg_tot.to_bits()])?;
                c_try(|| add_path(out, mg))?;
            }
            Ok(ptr::null())
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_join_parallel_safe(
    root: *mut c_void,
    rel: *const c_void,
    out: *const c_void,
    sp: *const CSiftAggSpec,
    hv: *mut c_void,
    cp: *mut c_void,
) -> bool {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            let rtf = node_fields(19, root)?;
            let rf = node_fields(17, rel)?;
            let of = node_fields(18, out)?;
            if rtf[1] == 0
                || rf[3] == 0
                || c_try(|| agg_query_has_rls(root))?
                || (*sp).text_indexoid != 0
                || (*sp).nparts > 0
                || (agg_exact_float() && sift_agg_has_float_sum_avg(sp.cast()))
                || !c_try(|| sift_agg_spec_serial_why(root, sp.cast()))?.is_null()
                || unsafe_wk(root, sp, out, hv)?
            {
                return Ok(false);
            }
            let check_list = c_try(|| {
                lappend(
                    lappend(lappend(ptr::null_mut(), (*sp).indexqual), u64_p(of[1])),
                    hv,
                )
            })?;
            if c_try(|| agg_node_has_exec_param(check_list))? {
                return Ok(false);
            }
            let ngw = list_len((*sp).gen_written);
            for i in 0..ngw {
                let a = list_nth_ptr((*sp).gen_written, i);
                if !c_try(|| sift_agg_gen_serial_why(root, a))?.is_null() {
                    return Ok(false);
                }
            }
            if !(*sp).ext.is_null() && (*(*sp).ext).unnest && (*sp).is_table {
                return Ok(false);
            }
            let ncp = list_len(cp);
            for i in 0..ncp {
                let ch = list_nth_ptr(cp, i);
                let cf = node_fields(15, ch)?;
                if cf[4] == 0 || cf[3] != 0 {
                    return Ok(false);
                }
            }
            Ok(true)
        })
    }
}
