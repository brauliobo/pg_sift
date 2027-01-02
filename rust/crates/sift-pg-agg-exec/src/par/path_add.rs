use crate::abi::par::{
    CSiftAggParNode, PG_RELOPT_BASEREL, PG_RTE_CTE, PWT_TAG_CUSTOMPATH, PWT_TAG_GATHERMERGEPATH, PWT_TAG_GATHERPATH,
    PWT_TAG_INCSORTPATH, PWT_TAG_INDEXPATH, PWT_TAG_LIMITPATH, PWT_TAG_MEMOIZEPATH, PWT_TAG_NESTPATH,
    PWT_TAG_PROJECTIONPATH, PWT_TAG_SORTPATH, PWT_TAG_SUBQUERYSCANPATH, SAGG_P_ROWS, SAGG_P_SERIAL, SIFT_AGG_ROWS_ALL,
    SIFT_BUDGET_HASH_MEM, SIFT_BUDGET_WORK_MEM,
};
use crate::abi::pg_leaves::{
    add_path, agg_exact_float, c_try, contain_subplans, cpu_operator_cost, create_gather_merge_path,
    create_gather_path, create_projection_path, debug_parallel_query, is_parallel_safe, lappend, list_iter_ptr,
    node_fields, node_tag, p_u64, parallel_setup_cost, parallel_tuple_cost, pwt_pg_entry, sift_agg_ext_piped,
    sift_agg_par_min_rows, sift_mem_fits, sift_parallel_scan, sift_plan_copy, sift_plan_keys, sift_plan_parallel,
    sift_plan_price, u64_p,
};
use crate::abi::spec::CSiftAggSpec;
use crate::abi::vec::CSiftAggSlot64;
use crate::abi::win_topn::{CSiftAggAggPrice, CSiftAggScanSrc};
use crate::c::sift_host_limit_get;
use crate::generic::exports::sift_agg_gen_serial_why;
use crate::group::cube_approx::sift_agg_spec_path_avgs;
use crate::host::{
    agg_node_has_exec_param, agg_query_has_rls, sift_agg_force_price, sift_agg_has_float_sum_avg,
    sift_agg_make_parallel_path, sift_agg_postgres_serial_path, sift_agg_quals_sel, sift_agg_rows_count_of,
    sift_agg_spec_expr_serial_why, sift_agg_spec_pack, sift_agg_spec_serial_why, sift_agg_star_reads,
    sift_agg_topk_items, sift_agg_topk_of, sift_mem_raw_bytes, sift_rs_par_gather_rows, sift_rs_par_parallel_ms,
    sift_rs_par_total_cost, sift_store_ops_for_oid,
};
use crate::par::dsm::sift_agg_par_fit_workers;
use crate::par::fold::agg_has_record_tail;
use crate::par::node::{sift_agg_par_ops, sift_agg_par_participants};
use crate::par::path::*;
use crate::par::plan::{CSiftAggParInput, sift_agg_par_choose_strategy};
use crate::par::threads::sift_rs_par_distinct_why;
use crate::par::units::sift_agg_par_stream_size;
use core::ffi::{CStr, c_char, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::PgList;
use sift_abi::acc::Acc;
use sift_abi::agg::SAGG_OSA;
use sift_agg_vexpr::pipe::mode_preserves_dim;
use sift_host::SiftError;
use sift_pg_base::pg::borrow::{PgListRef, PgRef};
use sift_pg_base::pg::planner::live;
use sift_pg_sys::pg::{self as sys, get_hash_memory_limit, max_parallel_workers_per_gather};
fn unsafe_wk(
    r: &mut sift_abi::HostPlannerInfo,
    sp: &CSiftAggSpec,
    out: &sift_abi::HostRelOptInfo,
    hv: Option<&PgList>,
) -> Result<bool, SiftError> {
    let r = ptr::from_mut(r);
    let out = ptr::from_ref(out);
    let hv = hv.map_or(ptr::null_mut(), |h| ptr::from_ref(h).cast_mut());
    unsafe {
        let of = node_fields::rel_target(live(out)?);
        let target_exprs: *mut PgList = u64_p(of[1]);
        Ok(!c_try(|| is_parallel_safe(r, sp.indexqual.cast()))?
            || !c_try(|| is_parallel_safe(r, sp.filter.cast()))?
            || !c_try(|| is_parallel_safe(r, target_exprs.cast()))?
            || !c_try(|| is_parallel_safe(r, hv.cast()))?)
    }
}
pub fn sift_agg_par_distinct_why(sp: &CSiftAggSpec) -> *const c_char {
    unsafe {
        let (mut nd, mut ht) = (0u32, false);
        for j in 0..sp.calls.len() {
            let a = sp.calls.as_ptr().add(j);
            if is_distinct_kind((*a).kind) {
                nd += 1;
            }
            ht |= agg_has_record_tail(&*a);
        }
        let max_d = sift_host_limit_get(c"par_dist".as_ptr(), u16::MAX as i64) as u32;
        sift_rs_par_distinct_why(nd, ht, sp.keys.count(), sp.sets.count(), max_d)
    }
}
type Root<'a> = PgRef<'a, sys::PlannerInfo>;
type Rel<'a> = PgRef<'a, sys::RelOptInfo>;
fn no_workers_planned(root: Root<'_>, rel: Rel<'_>) -> bool {
    !rel.consider_parallel() || !root.glob().is_some_and(|glob| glob.parallel_mode_ok())
}
fn statement_serial_why(root: Root<'_>, rel: Rel<'_>) -> Option<&'static CStr> {
    no_workers_planned(root, rel).then_some(c"PostgreSQL plans no workers for the statement or its table: a function that is not parallel safe, a write, a cursor")
}
fn planned<'a>(
    root: Option<&'a sift_abi::HostPlannerInfo>,
    rel: Option<&'a sift_abi::HostRel>,
) -> Result<(Root<'a>, Rel<'a>), SiftError> {
    root.zip(rel)
        .and_then(|(root, rel)| unsafe {
            PgRef::from_raw(ptr::from_ref(root).cast()).zip(PgRef::from_raw(ptr::from_ref(rel).cast()))
        })
        .ok_or_else(|| SiftError::invariant("a path without a planner or a relation"))
}
/// Why the rows of a table are read by one process, when workers are allowed at all.
pub fn rows_serial_why(root: Root<'_>, rel: Rel<'_>, joins: bool) -> Option<&'static CStr> {
    // SAFETY: a setting of this backend.
    if unsafe { max_parallel_workers_per_gather } <= 0 {
        return None;
    }
    Some(statement_serial_why(root, rel).unwrap_or(if joins {
        c"the lookup tables of its joins are loaded by the process that runs the scan"
    } else {
        c"a Top-N of rows reads its units in one process"
    }))
}
pub unsafe fn sift_agg_par_rows_serial_why(
    r: *mut sift_abi::HostPlannerInfo,
    rel: *const sift_abi::HostRel,
    joins: bool,
) -> *const c_char {
    pwt_pg_entry(|| {
        let (root, rel) = unsafe { planned(r.as_ref(), rel.as_ref()) }?;
        Ok(rows_serial_why(root, rel, joins).map_or(ptr::null(), CStr::as_ptr))
    })
}
fn quals_subp(ri: Option<&PgList>) -> Result<bool, SiftError> {
    unsafe {
        let mut h = false;
        for x in list_iter_ptr::<u8>(ri.map_or(ptr::null(), ptr::from_ref).cast()) {
            let xf = node_fields::restrict(live(x)?);
            let cl: *mut u8 = u64_p(xf[1]);
            h |= c_try(|| contain_subplans(cl.cast()))?;
        }
        Ok(h)
    }
}
fn unwrap_subquery_path(p: &mut Option<PgRef<'_, sys::Node>>) -> Result<bool, SiftError> {
    unsafe {
        let Some(cur) = *p else {
            return Ok(true);
        };
        if node_tag(Some(cur)) != PWT_TAG_SUBQUERYSCANPATH {
            return Ok(true);
        }
        let pf = node_fields::path(live(cur.as_ptr())?);
        let pe = node_fields::path_data(live(cur.as_ptr())?);
        let rf = node_fields::relation(live(u64_p::<u8>(pf[1]))?);
        if quals_subp(u64_p::<PgList>(rf[7]).as_ref())? || c_try(|| contain_subplans(u64_p(pe[2])))? {
            return Ok(false);
        }
        let mut next: Option<PgRef<'_, sys::Node>> = PgRef::from_raw(u64_p(pe[3]));
        while let Some(node) = next
            && node_tag(Some(node)) == PWT_TAG_PROJECTIONPATH
        {
            let e = node_fields::path_data(live(node.as_ptr())?);
            next = PgRef::from_raw(u64_p(e[3]));
        }
        *p = next;
        Ok(true)
    }
}
fn probed_safe(mut p: Option<PgRef<'_, sys::Node>>) -> Result<bool, SiftError> {
    unsafe {
        while let Some(node) = p
            && node_tag(Some(node)) == PWT_TAG_PROJECTIONPATH
        {
            p = PgRef::from_raw(u64_p(node_fields::path_data(live(node.as_ptr())?)[3]));
        }
        let Some(node) = p.filter(|&n| node_tag(Some(n)) == PWT_TAG_NESTPATH) else {
            return Ok(false);
        };
        let ne = node_fields::path_data(live(node.as_ptr())?);
        let mut o: Option<PgRef<'_, sys::Node>> = PgRef::from_raw(u64_p(ne[3]));
        let mut i: Option<PgRef<'_, sys::Node>> = PgRef::from_raw(u64_p(ne[4]));
        while let Some(on) = o
            && node_tag(Some(on)) == PWT_TAG_PROJECTIONPATH
        {
            o = PgRef::from_raw(u64_p(node_fields::path_data(live(on.as_ptr())?)[3]));
        }
        if !unwrap_subquery_path(&mut o)? {
            return Ok(false);
        }
        let Some(on) = o else {
            return Ok(false);
        };
        let ot = node_tag(Some(on));
        let of = node_fields::path(live(on.as_ptr())?);
        if ot == PWT_TAG_GATHERPATH || ot == PWT_TAG_GATHERMERGEPATH || (of[4] == 0 && ot != PWT_TAG_CUSTOMPATH) {
            return Ok(false);
        }
        while let Some(inn) = i
            && matches!(node_tag(Some(inn)), PWT_TAG_PROJECTIONPATH | PWT_TAG_MEMOIZEPATH)
        {
            i = PgRef::from_raw(u64_p(node_fields::path_data(live(inn.as_ptr())?)[3]));
        }
        if !unwrap_subquery_path(&mut i)? {
            return Ok(false);
        }
        if let Some(inn) = i
            && node_tag(Some(inn)) == PWT_TAG_LIMITPATH
        {
            i = PgRef::from_raw(u64_p(node_fields::path_data(live(inn.as_ptr())?)[3]));
        }
        while let Some(inn) = i
            && matches!(node_tag(Some(inn)), PWT_TAG_PROJECTIONPATH | PWT_TAG_SORTPATH | PWT_TAG_INCSORTPATH)
        {
            i = PgRef::from_raw(u64_p(node_fields::path_data(live(inn.as_ptr())?)[3]));
        }
        let Some(inn) = i else {
            return Ok(false);
        };
        let it = node_tag(Some(inn));
        let inf = node_fields::path(live(inn.as_ptr())?);
        let ine = node_fields::path_data(live(inn.as_ptr())?);
        let irf = node_fields::relation(live(u64_p::<u8>(inf[1]))?);
        if it == PWT_TAG_GATHERPATH
            || it == PWT_TAG_GATHERMERGEPATH
            || quals_subp(u64_p::<PgList>(irf[7]).as_ref())?
            || c_try(|| contain_subplans(u64_p(ine[2])))?
        {
            return Ok(false);
        }
        Ok(inf[4] != 0 || it == PWT_TAG_INDEXPATH)
    }
}
fn leader_plan(p: PgRef<'_, sys::Node>, pr: bool) -> Result<bool, SiftError> {
    unsafe {
        let pf = node_fields::path(live(p.as_ptr())?);
        if pf[4] != 0 {
            return Ok(true);
        }
        let pe = node_fields::path_data(live(p.as_ptr())?);
        let rf = node_fields::relation(live(u64_p::<u8>(pf[1]))?);
        if rf[1] != PG_RELOPT_BASEREL
            || quals_subp(u64_p::<PgList>(rf[7]).as_ref())?
            || c_try(|| contain_subplans(u64_p(pe[2])))?
        {
            return Ok(false);
        }
        if rf[2] == PG_RTE_CTE {
            return Ok(true);
        }
        if node_tag(Some(p)) != PWT_TAG_SUBQUERYSCANPATH {
            return Ok(false);
        }
        let sub = u64_p::<u8>(pe[3]);
        let sf = node_fields::path(live(sub)?);
        Ok(sf[4] != 0 || (pr && probed_safe(PgRef::from_raw(sub.cast()))?))
    }
}
fn par_safe_ch(
    root: &mut sift_abi::HostPlannerInfo,
    cp: Option<&PgList>,
    ext: Option<&crate::abi::spec::CSiftAggExt>,
) -> Result<*mut c_void, SiftError> {
    let root = ptr::from_mut(root);
    let cp = cp.map_or(ptr::null(), ptr::from_ref);
    let mut safe: *mut c_void = ptr::null_mut();
    unsafe {
        for (d, ch) in list_iter_ptr::<u8>(cp.cast()).enumerate() {
            let d = d as i32;
            let pr = ext.is_some_and(|e| d < e.ndims && e.dim[d as usize].probed);
            let cf = node_fields::path(live(ch)?);
            let parent = u64_p::<u8>(cf[1]);
            let ch_target: *mut u8 = u64_p(cf[2]);
            let prf = node_fields::rel_target(live(parent)?);
            if prf[3] != 0 {
                return Ok(ptr::null_mut());
            }
            let mut best = if let Some(chn) = PgRef::from_raw(ch.cast())
                && leader_plan(chn, pr)?
                && cf[3] == 0
            {
                ch
            } else {
                ptr::null_mut()
            };
            if best.is_null() {
                let plist: *mut u8 = u64_p(prf[2]);
                let mut best_cost = f64::INFINITY;
                for p in list_iter_ptr::<u8>(plist.cast()) {
                    let pf = node_fields::path(live(p)?);
                    let tc = f64::from_bits(pf[7]);
                    if pf[4] != 0 && pf[3] == 0 && (best.is_null() || tc < best_cost) {
                        best = p;
                        best_cost = tc;
                    }
                }
            }
            if !best.is_null() {
                let bf = node_fields::path(live(best)?);
                if bf[2] != p_u64(ch_target) {
                    let bp: *mut u8 = u64_p(bf[1]);
                    best = c_try(|| create_projection_path(root, bp.cast(), best.cast(), ch_target.cast()))?.cast();
                }
            }
            let Some(best_ref) = PgRef::from_raw(best.cast()) else {
                return Ok(ptr::null_mut());
            };
            if !leader_plan(best_ref, pr)? {
                return Ok(ptr::null_mut());
            }
            safe = c_try(|| lappend(safe.cast(), best.cast()))?.cast();
        }
    }
    Ok(safe)
}
fn lk_ser_why(
    r: &mut sift_abi::HostPlannerInfo,
    sp: &CSiftAggSpec,
    has_cp: bool,
    passes: f64,
) -> Result<*const c_char, SiftError> {
    let r: *mut sift_abi::HostPlannerInfo = r;
    unsafe {
        let Some(x) = sp.ext.as_ref() else {
            return Ok(ptr::null());
        };
        if x.ndims > 0 && !has_cp {
            return Ok(c"the plan of a lookup table is not parallel safe".as_ptr());
        }
        if !c_try(|| is_parallel_safe(r, x.kexpr.cast()))?
            || !c_try(|| is_parallel_safe(r, x.jexpr.cast()))?
            || !c_try(|| is_parallel_safe(r, x.resid.cast()))?
        {
            return Ok(c"an expression of its joins is not parallel safe".as_ptr());
        }
        if x.jexpr_row {
            return Ok(c"expressions of its joins may raise".as_ptr());
        }
        for d in 0..(x.ndims as usize) {
            if !c_try(|| is_parallel_safe(r, x.on[d].cast()))? {
                return Ok(c"an expression of its joins is not parallel safe".as_ptr());
            }
            if sp.rows && mode_preserves_dim(x.dim[d].mode as i32) {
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
fn sources_par(sp: &CSiftAggSpec) -> Result<bool, SiftError> {
    unsafe {
        let n = sp.parts.len().max(1);
        let mut str_mode = false;
        let bgt = sift_mem_raw_bytes(if sp.rows { SIFT_BUDGET_WORK_MEM } else { SIFT_BUDGET_HASH_MEM });
        for k in 0..n {
            let ops = sift_store_ops_for_oid(sp.source_relid(k), sp.source_is_table(k))
                .cast::<crate::abi::win_topn::CSiftStoreOps>();
            let Some(par) = ops.as_ref().and_then(|ops| sift_agg_par_ops(sp, ops)) else { return Ok(false) };
            if k != 0 && str_mode != par.plan_stream.is_some() {
                return Ok(false);
            }
            str_mode = par.plan_stream.is_some();
            if str_mode {
                let base = size_of::<CSiftAggParNode>()
                    + (n as usize) * size_of::<CSiftAggScanSrc>()
                    + ((n as usize) + 1) * 8
                    + sift_agg_par_stream_size();
                let plan_window = sift_pg_base::guard::require_cb(par.plan_window, "plan_window")?;
                let pw = c_try(|| plan_window())?;
                if !sift_mem_fits(bgt, base, pw) {
                    return Ok(false);
                }
            }
        }
    }
    Ok(true)
}
pub unsafe fn sift_agg_par_add_rows(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::HostRel,
    serial: *const CSiftAggSpec,
    sc_p: *const CSiftAggAggPrice,
    path: *const sift_pg_base::sys::pg::CustomPath,
    tlist: *mut c_void,
    scan: f64,
    once: f64,
) -> *const c_char {
    unsafe {
        pwt_pg_entry(|| {
            if max_parallel_workers_per_gather <= 0 {
                return Ok(ptr::null());
            }
            let (planner, scanned) = planned(root.as_ref(), rel.as_ref())?;
            if let Some(why) = statement_serial_why(planner, scanned) {
                return Ok(why.as_ptr());
            }
            let pf = node_fields::path(live(path)?);
            let pe = node_fields::path_data(live(path)?);
            let out: *mut sift_abi::HostRelOptInfo = u64_p(pf[1]);
            let mut sp = *serial;
            if !sift_parallel_scan || c_try(|| agg_query_has_rls(root))? || unsafe_wk(&mut *root, &sp, &*out, None)? {
                return Ok(c"a condition, an output or the scan is not parallel safe".as_ptr());
            }
            if sp.calls.count() > 0
                || sp.topk == SIFT_AGG_ROWS_ALL
                || !sp.topk_count.is_null()
                || sp.text_indexoid != 0
                || pe[0] == 0
            {
                return Ok(c"the row scan has no fixed sorted bound or computes totals or a text search".as_ptr());
            }
            if let Some(reason) = c_try(|| {
                sift_agg_spec_expr_serial_why(
                    sift_pg_base::pg::borrow::PgRef::from_raw(root.cast()),
                    &*(&raw const sp).cast(),
                )
            })? {
                return Ok(reason.as_ptr());
            }
            let mut ch: *mut u8 = u64_p(pe[4]);
            if !sp.ext.is_null() {
                if (*sp.ext).unnest || (*sp.ext).series.lo > 0 {
                    return Ok(c"the join expands rows outside the scan".as_ptr());
                }
                ch = (par_safe_ch(&mut *root, ch.cast::<PgList>().as_ref(), sp.ext.as_ref())?).cast();
                let mut ps = 1.0f64;
                for (d, c) in list_iter_ptr::<u8>(ch.cast()).enumerate() {
                    let d = d as i32;
                    let cf = node_fields::path(live(c)?);
                    let ce = node_fields::path_data(live(c)?);
                    let (_, count) =
                        c_try(|| sift_agg_star_reads(sp.ext.as_ref(), d, f64::from_bits(cf[5]), ce[1] as i64 as f64))?;
                    if let Some(pt) = count {
                        ps *= pt;
                    }
                }
                let wl = lk_ser_why(&mut *root, &sp, !ch.is_null(), ps)?;
                if !wl.is_null() {
                    return Ok(wl);
                }
            }
            if !sources_par(&sp)? {
                return Ok(c"the parallel scan is unavailable within work_mem".as_ptr());
            }
            let gwb = gran_wb(&mut *root, &mut *rel.cast(), &sp, sc_p.as_ref())?;
            let max_w = (f64::from(max_parallel_workers_per_gather)).min(gwb) as i32;
            let wk = sift_agg_par_fit_workers(max_w, true, false);
            if wk < 1 {
                return Ok(c"the granules or work_mem cannot support parallel workers".as_ptr());
            }
            let loc = c_try(|| sift_plan_copy(path.cast()))?;
            sp.par_strategy = SAGG_P_ROWS as i32;
            sp.par_workers = wk;
            let part_f = sift_agg_par_participants(wk);
            let st_cost = once + scan / part_f;
            let tot_cost = st_cost + f64::from_bits(pf[7]) - f64::from_bits(pf[6]);
            let packed = c_try(|| sift_agg_spec_pack(&raw const sp))?;
            let priv_list =
                c_try(|| lappend(lappend(lappend(ptr::null_mut(), packed.cast()), tlist), ptr::null_mut()))?;
            sift_plan_parallel(loc, wk, st_cost, tot_cost, ch.cast(), priv_list);
            let mut rows = clamp_row_est(f64::from_bits(pf[5]) * part_f);
            let out_f = node_fields::rel_target(live(out)?);
            let reltarget: *mut u8 = u64_p(out_f[0]);
            let loc_pk: *mut u8 = u64_p(pe[0]);
            let gm = c_try(|| {
                create_gather_merge_path(
                    root,
                    out.cast(),
                    loc.cast(),
                    reltarget.cast(),
                    loc_pk.cast(),
                    ptr::null_mut(),
                    &raw mut rows,
                )
            })?;
            c_try(|| {
                sift_agg_force_price(gm.cast());
                add_path(out.cast(), gm.cast());
            })?;
            Ok(ptr::null())
        })
    }
}
pub unsafe fn sift_agg_par_add_path(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::HostRel,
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
    unsafe {
        pwt_pg_entry(|| {
            if max_parallel_workers_per_gather <= 0 {
                return Ok(ptr::null());
            }
            let mut sp = *serial;
            if sp.derived_preagg != 0 && (sp.ext.is_null() || !(*sp.ext).unnest) {
                return Ok(c"this preagg mode can only be folded by the leader".as_ptr());
            }
            let (planner, scanned) = planned(root.as_ref(), rel.as_ref())?;
            if let Some(why) = statement_serial_why(planner, scanned) {
                return Ok(why.as_ptr());
            }
            let cp = par_safe_ch(&mut *root, cp_in.cast::<PgList>().as_ref(), sp.ext.as_ref())?;
            if !sp.ext.is_null() {
                let x = &*sp.ext;
                let bad_ext =
                    if x.unnest { sp.is_table || !sp.parts.is_empty() } else { !sift_agg_ext_piped(sp.ext.as_ref()) };
                if bad_ext {
                    return Ok(c"the rows it unnests are made by the process that runs the scan".as_ptr());
                }
                if x.unnest {
                    for d in 0..(x.ndims as usize) {
                        if mode_preserves_dim(x.dim[d].mode as i32) || !x.on[d].is_null() {
                            return Ok(c"a lookup join of the rows it unnests keeps its unmatched rows".as_ptr());
                        }
                    }
                }
            }
            if sift_agg_ext_piped(sp.ext.as_ref()) {
                let wl = lk_ser_why(&mut *root, &sp, !cp.is_null(), passes)?;
                if !wl.is_null() {
                    return Ok(wl);
                }
            }
            if !sources_par(&sp)? {
                return Ok(c"a format it reads has no parallel scan within the hash memory budget".as_ptr());
            }
            if sp.lock_k > 0 {
                return Ok(c"a LIMIT with no ORDER BY stops it at the first groups it holds".as_ptr());
            }
            if !as_w {
                return Ok(
                    c"it computes an output in another form than the statement writes it, which a Gather does not find"
                        .as_ptr(),
                );
            }
            let w_ser = c_try(|| sift_agg_spec_serial_why(root, (&raw const sp).cast()))?;
            if !w_ser.is_null() {
                return Ok(w_ser);
            }
            for a in list_iter_ptr::<u8>(sp.gen_written.cast()) {
                let wg = c_try(|| sift_agg_gen_serial_why(root, a.cast()))?;
                if !wg.is_null() {
                    return Ok(wg);
                }
            }
            let rtf = node_fields::root(live(root)?);
            let parse = u64_p::<u8>(rtf[0]);
            let qf = node_fields::query_properties(live(parse)?);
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
                for k in 0..sp.parts.len().max(1) {
                    let ops = sift_store_ops_for_oid(sp.source_relid(k), sp.source_is_table(k))
                        .cast::<crate::abi::win_topn::CSiftStoreOps>();
                    if ops.is_null() {
                        tl = false;
                        break;
                    }
                    let ops = &*ops;
                    if !ops.jsonb.is_null() && !(*ops.jsonb).two_stream_specs.is_null() {
                        continue;
                    }
                    if ops.preagg.is_null() || (ans <= 0.0 && sp.derived_list_preagg == 0 && sp.derived_preagg == 0) {
                        tl = false;
                        break;
                    }
                }
                if tl {
                    return Ok(
                        c"a two-level aggregate answers its subquery in one process from stored aggregates".as_ptr()
                    );
                }
            }
            let parse_node = PgRef::from_raw(parse.cast());
            let k = c_try(|| sift_agg_topk_of(parse_node))?;
            if k > 0 && hv.is_null() && sp.sets.count() == 0 && sp.ntopk == 0 {
                sp.topk = k;
                if !c_try(|| {
                    sift_agg_topk_items(PgRef::from_raw(parse.cast()), PgListRef::from_raw(tlist.cast()), &mut sp)
                })? {
                    sp.topk = 0;
                    sp.ntopk = 0;
                } else {
                    sp.topk_count = c_try(|| sift_agg_rows_count_of(parse_node))?.cast();
                }
            }
            let mut pg = 0.0;
            let gr = read_rows(root, rel, &sp, sc, &mut pg, false)?;
            if parallel_setup_cost > 0.0 && debug_parallel_query == 0 && threads_take(&sp, gr) {
                return Ok(c"the threads of the backend share its scan".as_ptr());
            }
            let rf = node_fields::relation(live(rel)?);
            let rel_rows = f64::from_bits(rf[5]);
            let er = if ans > 0.0 { rel_rows.min(gr) } else { rel_rows };
            let mut pk = CostPick {
                serial_total: stot,
                once_total: ot,
                serial_ms: 0.0,
                scan_ms: scan_ms_of(&sp, gr, er, groups, 1.0 - ans)?,
                rows: unnest_rows(&sp, er),
                groups: clamp_row_est(groups),
                pairs: 0.0,
                topk: sp.topk,
                values: false,
                nkeys: sp.keys.count(),
            };
            pk.serial_ms = pk.scan_ms
                + if groups >= COLD_GROUPS { pk.rows * cold_ns(&mut *root, &mut *rel.cast(), &sp)? / 1e6 } else { 0.0 };
            for j in 0..sp.calls.len() {
                let a = &sp.calls[j];
                pk.values |= is_distinct_kind(a.kind);
                if a.kind == SAGG_OSA {
                    let nd = key_dist(&mut *root, &mut *rel.cast(), &sp, &a.arg)?;
                    pk.pairs += pk.rows.min(pk.groups * if nd > 0.0 { nd } else { pk.rows });
                }
            }
            let mut hazard = sift_agg_par_distinct_why(&sp);
            if hazard.is_null() && sp.text_indexoid != 0 {
                hazard = c"the text search of its index runs in one process".as_ptr();
            } else if hazard.is_null() && unsafe_wk(&mut *root, &sp, &*out.cast(), hv.cast::<PgList>().as_ref())? {
                hazard = c"a condition, an output or the HAVING of it is not parallel safe".as_ptr();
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
                nkeys: sp.keys.count(),
                nsets: sp.sets.count(),
                _pad0: [0; 8],
                est_rows: rel_rows,
                granule_workers: gran_wb(&mut *root, &mut *rel.cast(), &sp, sc.as_ref())?,
                est_groups: groups,
                state_bytes: (size_of::<CSiftAggSlot64>() + sp.calls.len() * size_of::<Acc>() + 16) as f64,
                hash_limit: get_hash_memory_limit() as f64,
                cost_workers: Some(pick_workers_cb),
                cost_arg: (&raw mut pk).cast(),
            };
            let mut nw = 0i32;
            let mut why = ptr::null();
            let st = sift_agg_par_choose_strategy(&raw const inp, &raw mut nw, &raw mut why);
            if st == SAGG_P_SERIAL {
                return Ok(why);
            }
            let sel = if hv.is_null() {
                1.0
            } else {
                sift_agg_quals_sel(PgRef::from_raw(root), PgListRef::from_raw(hv.cast()), 0)?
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
            let ptot = sift_rs_par_total_cost(pk.serial_total, pk.once_total, pk.serial_ms, pms, inp.force);
            let out_f = node_fields::rel_target(live(out)?);
            let reltarget: *mut u8 = u64_p(out_f[0]);
            let mut cpaths = cp;
            if sift_agg_spec_path_avgs(&sp) > 0 {
                let pgp = c_try(|| {
                    sift_agg_postgres_serial_path(
                        PgRef::from_raw(root.cast()),
                        PgRef::from_raw(rel.cast()),
                        PgRef::from_raw(out.cast()),
                        PgRef::from_raw(reltarget.cast()),
                        PgRef::from_raw(hv.cast()),
                        groups,
                    )
                })?;
                if pgp.is_null() {
                    return Ok(c"no serial PostgreSQL fallback path is available for path averages".as_ptr());
                }
                cpaths = c_try(|| lappend(ptr::null_mut(), pgp.cast()))?.cast();
            }
            let packed = c_try(|| sift_agg_spec_pack(&raw const sp))?;
            let priv_list = c_try(|| lappend(lappend(lappend(ptr::null_mut(), packed.cast()), tlist), hv))?;
            let cpath = c_try(|| {
                sift_agg_make_parallel_path(
                    out.cast(),
                    mth.cast(),
                    ptot,
                    ptot,
                    tg / sift_agg_par_participants(nw),
                    nw,
                    ptr::null_mut(),
                    priv_list,
                    cpaths.cast(),
                )
            })?;
            let ga = c_try(|| {
                create_gather_path(root, out.cast(), cpath.cast(), reltarget.cast(), ptr::null_mut(), &raw mut tg)
            })?;
            sift_plan_price(ga.cast(), ptot, ptot);
            c_try(|| add_path(out.cast(), ga.cast()))?;
            let sort_pk: *mut u8 = u64_p(rtf[5]);
            if sp.topk > 0 && sp.topk_count.is_null() && !sort_pk.is_null() && sift_agg_spec_path_avgs(&sp) == 0 {
                let ord = c_try(|| sift_plan_copy(cpath.cast()))?;
                sift_plan_keys(ord.cast(), sort_pk.cast());
                let mg = c_try(|| {
                    create_gather_merge_path(
                        root,
                        out.cast(),
                        ord.cast(),
                        reltarget.cast(),
                        sort_pk.cast(),
                        ptr::null_mut(),
                        &raw mut tg,
                    )
                })?;
                let mg_tot = ptot + 2.0 * cpu_operator_cost * tg * f64::from(nw + 1).log2();
                sift_plan_price(mg.cast(), ptot, mg_tot);
                c_try(|| add_path(out.cast(), mg.cast()))?;
            }
            Ok(ptr::null())
        })
    }
}
/// Whether a worker may run a join above the scan of `spec`, whose results `out` returns.
pub fn join_parallel_safe(
    root: Root<'_>,
    rel: Rel<'_>,
    out: Rel<'_>,
    spec: &CSiftAggSpec,
    having: Option<PgRef<'_, sys::Node>>,
    child_paths: PgListRef<'_, sys::Path>,
) -> Result<bool, SiftError> {
    let host_root = root.as_ptr().cast();
    let having: *mut sys::Node = having.map_or(ptr::null_mut(), PgRef::as_ptr);
    if no_workers_planned(root, rel) || spec.text_indexoid != 0 || spec.parts.count() != 0 {
        return Ok(false);
    }
    // SAFETY: the planner object and the trees of the spec are live while the plan is made.
    unsafe {
        if c_try(|| agg_query_has_rls(host_root))?
            || (agg_exact_float() && sift_agg_has_float_sum_avg(ptr::from_ref(spec).cast()))
            || !c_try(|| sift_agg_spec_serial_why(host_root, ptr::from_ref(spec).cast()))?.is_null()
            || unsafe_wk(&mut *host_root, spec, &*out.as_ptr().cast(), having.cast::<PgList>().as_ref())?
        {
            return Ok(false);
        }
        let target = out.reltarget().map_or(ptr::null_mut(), |target| (*target.as_ptr()).exprs);
        let check = c_try(|| lappend(lappend(lappend(ptr::null_mut(), spec.indexqual), target.cast()), having.cast()))?;
        if c_try(|| agg_node_has_exec_param(check.cast()))? {
            return Ok(false);
        }
        for a in list_iter_ptr::<u8>(spec.gen_written.cast()) {
            if !c_try(|| sift_agg_gen_serial_why(host_root, a.cast()))?.is_null() {
                return Ok(false);
            }
        }
        if !spec.ext.is_null() && (*spec.ext).unnest && spec.is_table {
            return Ok(false);
        }
    }
    Ok(child_paths.iter().flatten().all(|path| path.parallel_safe() && path.param_info().is_none()))
}
pub unsafe fn sift_agg_join_parallel_safe(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *const sift_abi::HostRel,
    out: *const c_void,
    sp: &CSiftAggSpec,
    hv: *mut c_void,
    cp: *mut PgList,
) -> bool {
    pwt_pg_entry(|| unsafe {
        let ((root, rel), (_, out)) =
            (planned(root.as_ref(), rel.as_ref())?, planned(root.as_ref(), out.cast::<sift_abi::HostRel>().as_ref())?);
        join_parallel_safe(root, rel, out, sp, PgRef::from_raw(hv.cast()), PgListRef::from_raw(cp.cast()))
    })
}
