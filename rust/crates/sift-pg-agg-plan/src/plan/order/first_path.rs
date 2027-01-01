use crate::c::sift_host_limit_get;
use crate::hooks::pg_fields;
use crate::pg::NodeOpt;
use crate::plan::host::pg::{PathCandidate, RelationPaths};
use crate::plan::node::ca::{self, Request};
use crate::plan::node::{pg_gucs, pg_lappend, pg_lappend_int, pg_list_nth, rs_void, snapshot};
use core::ffi::c_void;
use core::ptr;
use sift_abi::PgNode;
use sift_host::SiftError;
use sift_pg_agg_abi::exec_first_exec::{CSiftAggFirstKeys, CSiftAggFirstStats, First};
use sift_pg_base::pg::borrow::{PgIntList, PgListRef, PgRef, PgRefOpt};
use sift_pg_base::pg::{build::PgListBuf, context};
use sift_pg_core::sys::crt::host_cb as native_ast;
use sift_pg_sys::pg::{Node, Path, PathTarget, PlannerInfo, Query, RelOptInfo, SortGroupClause};
const FIRST_ENTRY_OVERHEAD: f64 = 48.0;
const UPPERREL_DISTINCT: u32 = 5;
pub(crate) struct DistinctOn {
    pub input: *const PgNode,
    pub first: CSiftAggFirstKeys,
    unique: Option<ca::Ordering>,
}
impl DistinctOn {
    pub fn keys(&self) -> (&[i16], &[u32], &[u32]) {
        if let Some(u) = &self.unique {
            let n = u.count.max(0) as usize;
            unsafe {
                (
                    crate::guard::opt_slice(u.columns.cast(), n),
                    crate::guard::opt_slice(u.operators.cast(), n),
                    crate::guard::opt_slice(u.collations.cast(), n),
                )
            }
        } else {
            let n = self.first.nkey as usize;
            (&self.first.key_att[..n], &self.first.key_eqop[..n], &self.first.key_coll[..n])
        }
    }
}
#[derive(Debug)]
pub struct FirstExecState {
    pub child: *mut PgNode,
    pub keys: CSiftAggFirstKeys,
    pub cx: *mut sift_abi::HostMemCtx,
    pub first: Option<First>,
    pub sorted: *mut sift_abi::PgNode,
    pub done: CSiftAggFirstStats,
    pub bound: i32,
    pub emitted: i32,
    pub ran: bool,
}
use core::cell::RefCell;
use std::collections::HashMap;
sift_pg_base::pg_backend_local! {
    pub static FIRST_STATES: RefCell<HashMap<usize, Box<FirstExecState>>> = RefCell::new(HashMap::new());
}
pub fn sgc_meta(sgc: PgRef<'_, SortGroupClause>) -> (u32, u32, u32, bool) {
    (sgc.tle_sort_group_ref(), sgc.eqop(), sgc.sortop(), sgc.nulls_first())
}
fn first_col(
    refs: &[u32],
    exprs: PgListRef<'_, Node>,
    sgc: PgRef<'_, SortGroupClause>,
) -> Result<Option<(i16, u32)>, SiftError> {
    let Some(idx) = refs.iter().position(|&r| r == sgc.tle_sort_group_ref()) else {
        return Ok(None);
    };
    let Some(expr) = exprs.get(idx) else {
        return Ok(None);
    };
    Ok(Some(((idx + 1) as i16, native_ast::collation(expr.as_ptr().cast())? as u32)))
}
fn first_keys(
    q: PgRef<'_, Query>,
    refs: &[u32],
    exprs: PgListRef<'_, Node>,
    max_cols: usize,
) -> Result<Option<CSiftAggFirstKeys>, SiftError> {
    let (dist, sort) = (q.distinct_clause(), q.sort_clause());
    let (nd, ns) = (dist.len(), sort.len());
    if nd > max_cols || ns > max_cols {
        return Ok(None);
    }
    let mut k = CSiftAggFirstKeys::default();
    for sgc in dist.of::<SortGroupClause>() {
        let Some((att, coll)) = first_col(refs, exprs, sgc)? else {
            return Ok(None);
        };
        let (_, eqop, sortop, nf) = sgc_meta(sgc);
        if !ca::column_op(1, eqop, 0, 0, 0, 0)?.flag1 || sortop == 0 {
            return Ok(None);
        }
        let idx = k.nkey as usize;
        (k.key_att[idx], k.key_coll[idx], k.key_sortop[idx], k.key_nulls_first[idx], k.key_eqop[idx]) =
            (att, coll, sortop, nf, eqop);
        k.nkey += 1;
    }
    for (i, sgc) in sort.indexed::<SortGroupClause>() {
        let sidx = k.nsort as usize;
        if sidx >= max_cols {
            return Ok(None);
        }
        let Some((att, coll)) = first_col(refs, exprs, sgc)? else {
            return Ok(None);
        };
        let (_, _, sortop, nf) = sgc_meta(sgc);
        if i >= nd {
            let oidx = k.nord as usize;
            (k.ord_att[oidx], k.ord_coll[oidx], k.ord_sortop[oidx], k.ord_nulls_first[oidx]) = (att, coll, sortop, nf);
            k.nord += 1;
        }
        (k.sort_att[sidx], k.sort_coll[sidx], k.sort_op[sidx], k.sort_nulls_first[sidx]) = (att, coll, sortop, nf);
        k.nsort += 1;
    }
    Ok(Some(k))
}
fn keys_pack<'pg>(root: PgRef<'pg, PlannerInfo>, k: &CSiftAggFirstKeys) -> Result<PgIntList<'pg>, SiftError> {
    use sift_pg_base::pg::{McxtOps, McxtRef};
    unsafe { McxtRef::from_raw(root.planner_cxt().cast()) }.switch(|| {
        let mut l = ptr::null_mut();
        let mut push = |vals: &[i32]| -> Result<(), SiftError> {
            for &v in vals {
                l = pg_lappend_int(l, v)?.cast();
            }
            Ok(())
        };
        push(&[k.nkey, k.nord])?;
        for i in 0..(k.nkey as usize) {
            push(&[
                i32::from(k.key_att[i]),
                k.key_eqop[i] as i32,
                k.key_coll[i] as i32,
                k.key_sortop[i] as i32,
                i32::from(k.key_nulls_first[i]),
            ])?;
        }
        for i in 0..(k.nord as usize) {
            push(&[
                i32::from(k.ord_att[i]),
                k.ord_sortop[i] as i32,
                k.ord_coll[i] as i32,
                i32::from(k.ord_nulls_first[i]),
            ])?;
        }
        push(&[k.nsort])?;
        for i in 0..(k.nsort as usize) {
            push(&[
                i32::from(k.sort_att[i]),
                k.sort_op[i] as i32,
                k.sort_coll[i] as i32,
                i32::from(k.sort_nulls_first[i]),
            ])?;
        }
        Ok(unsafe { PgIntList::from_raw(l.cast()) })
    })
}
pub fn keys_unpack(l: PgIntList<'_>) -> Result<CSiftAggFirstKeys, SiftError> {
    let mut at = 0usize;
    let mut next = || -> Result<i32, SiftError> {
        let v = l.get(at).ok_or_else(|| SiftError::invalid("incomplete distinct key list"))?;
        at += 1;
        Ok(v)
    };
    let mut k = CSiftAggFirstKeys { nkey: next()?, nord: next()?, ..Default::default() };
    for i in 0..(k.nkey as usize) {
        (k.key_att[i], k.key_eqop[i], k.key_coll[i], k.key_sortop[i], k.key_nulls_first[i]) =
            (next()? as i16, next()? as u32, next()? as u32, next()? as u32, next()? != 0);
    }
    for i in 0..(k.nord as usize) {
        (k.ord_att[i], k.ord_sortop[i], k.ord_coll[i], k.ord_nulls_first[i]) =
            (next()? as i16, next()? as u32, next()? as u32, next()? != 0);
    }
    k.nsort = next()?;
    for i in 0..(k.nsort as usize) {
        (k.sort_att[i], k.sort_op[i], k.sort_coll[i], k.sort_nulls_first[i]) =
            (next()? as i16, next()? as u32, next()? as u32, next()? != 0);
    }
    Ok(k)
}
pub(crate) fn distinct_on_res(p: NodeOpt<'_>) -> Result<Option<DistinctOn>, SiftError> {
    let unique = snapshot::sort_keys(p, false)?;
    if !unique.collations.is_null() {
        return Ok(Some(DistinctOn {
            input: snapshot::plan_tree(p.as_ptr(), ptr::null_mut())?.left,
            first: CSiftAggFirstKeys::default(),
            unique: Some(unique),
        }));
    }
    let plan = snapshot::plan_details(p.as_ptr())?;
    if !plan.first {
        return Ok(None);
    }
    Ok(Some(DistinctOn {
        input: pg_list_nth(plan.chain_or_operators.cast(), 0)?,
        first: keys_unpack(unsafe { PgIntList::from_raw(pg_list_nth(plan.secondary.cast(), 0)?.cast()) })?,
        unique: None,
    }))
}
fn reads_owned_table(root: PgRef<'_, PlannerInfo>, nrels: i32) -> Result<bool, SiftError> {
    for i in 1..nrels {
        if ca::ownership(root, i)? {
            return Ok(true);
        }
    }
    Ok(false)
}
fn worker_bound(q: NodeOpt<'_>, lim_cnt: NodeOpt<'_>, lim_off: NodeOpt<'_>) -> Result<i32, SiftError> {
    let fl = native_ast::query_flags(q.as_ptr() as *const _);
    if (fl & 1) == 0
        || (fl & ((1 << 5) | (1 << 7) | (1 << 8) | (1 << 9))) != 0
        || pg_fields::sort(q.as_ptr() as *const _).is_null()
    {
        return Ok(0);
    }
    let bound = ca::PathTarget { arg3: lim_cnt.as_ptr(), arg4: lim_off.as_ptr(), ..Default::default() }.run()?.number0;
    Ok(if bound > 0 && bound <= i64::from(i32::MAX / 2) { bound as i32 } else { 0 })
}
fn make_first_path<'a>(
    root: PgRef<'a, PlannerInfo>,
    rel: PgRef<'a, RelOptInfo>,
    q: PgRef<'a, Query>,
    child: PgRef<'a, Path>,
    bound: i32,
    max_cols: usize,
    partial: bool,
) -> Result<Option<(PathCandidate<'a>, f64, i32)>, SiftError> {
    unsafe {
        let ca = ca::PathTarget { arg0: child.as_ptr().cast(), ..Default::default() }.run()?;
        if !ca.flag0 {
            return Ok(None);
        }
        let exprs = PgListRef::<Node>::from_raw(ca.arg2.cast());
        let refs = PgRef::<PathTarget>::from_raw(ca.arg1.cast())
            .map(|pt| pt.sortgrouprefs())
            .filter(|p| !p.is_null())
            .map_or(&[][..], |p| sift_pg_base::guard::opt_slice(p, exprs.len()));
        let Some(keys) = first_keys(q, refs, exprs, max_cols)? else {
            return Ok(None);
        };
        let mut key_exprs = PgListBuf::<PgRef<'_, sift_pg_sys::Node>>::new_in(context(ptr::null_mut()));
        for i in 0..(keys.nkey as usize) {
            if let Some(ex) = exprs.get((keys.key_att[i] - 1) as usize) {
                key_exprs.push(Some(ex))?;
            }
        }
        let gucs = pg_gucs()?;
        let (hash_budget, work_budget, blcksz) = (gucs.value0 / 2, gucs.value1 / 2, gucs.index1 as f64);
        let [cpu_op, cpu_tup, seq_pg, rand_pg] = [gucs.cost0, gucs.cost1, gucs.cost2, gucs.cost3];
        let ndv = crate::plan::node::direct::estimate_groups(
            PgRef::from_raw(root.as_ptr().cast()),
            PgRef::from_raw(key_exprs.into_list().as_ptr().cast()),
            ca.cost0,
        )?
        .max(1.0);
        let width = f64::from(ca.index0) + FIRST_ENTRY_OVERHEAD;
        let limit = hash_budget as f64;
        let outside = if ndv * width > limit { 1.0 - limit / (ndv * width) } else { 0.0 };
        let groups = ndv.min(ca.cost0.max(1.0));
        let sbytes = groups.max(1.0) * width;
        let spages = (sbytes / blcksz).ceil();
        let log_arg = if bound > 0 { groups.min(2.0 * f64::from(bound)).max(2.0) } else { groups.max(2.0) };
        let mut scost = 2.0 * cpu_op * groups.max(1.0) * log_arg.log2();
        let eff_bytes = if bound == 0 { sbytes } else { sbytes.min(2.0 * f64::from(bound) * width) };
        if eff_bytes > (work_budget as f64) {
            scost += 2.0 * spages * (0.75 * seq_pg + 0.25 * rand_pg);
        }
        let total = ca.cost1
            + ca.cost0 * cpu_op * f64::from(keys.nkey + keys.nord + 1)
            + groups * cpu_tup
            + scost
            + outside * (2.0 * seq_pg * (ca.cost0 * width / blcksz).ceil() + 2.0 * cpu_tup * ca.cost0);
        let rows = if bound > 0 { groups.min(f64::from(bound)) } else { groups };
        let packed = keys_pack(root, &keys)?;
        let p = ca::first_path(partial, total, rows, root, rel, child, packed, bound)?;
        Ok(Some((p, rows, ca.index1)))
    }
}
pub unsafe extern "C" fn sift_agg_first_upper_paths(
    root: *mut sift_abi::HostPlannerInfo,
    stage: u32,
    input_rel: *mut sift_abi::HostRelOptInfo,
    output_rel: *mut sift_abi::HostRelOptInfo,
    _extra: *mut c_void,
) {
    rs_void(|| unsafe {
        if stage != UPPERREL_DISTINCT {
            return Ok(());
        }
        let gucs = pg_gucs()?;
        if !gucs.flag0 {
            return Ok(());
        }
        let (Some(root_r), Some(in_rel), Some(out_rel)) = (
            PgRef::<PlannerInfo>::from_raw(root.cast()),
            PgRef::<RelOptInfo>::from_raw(input_rel.cast()),
            PgRef::<RelOptInfo>::from_raw(output_rel.cast()),
        ) else {
            return Ok(());
        };
        let a = ca::Paths { arg0: root.cast(), arg4: input_rel.cast(), ..Default::default() }.run()?;
        let Some(q) = PgRef::<Query>::from_raw(a.arg1.cast()) else {
            return Ok(());
        };
        if ((native_ast::query_flags(a.arg1 as *const _) >> 6) & 1) == 0 || !reads_owned_table(root_r, a.index0)? {
            return Ok(());
        }
        let bound = worker_bound(PgRef::from_raw(a.arg1), PgRef::from_raw(a.arg6), PgRef::from_raw(a.arg7))?;
        let max_cols = sift_host_limit_get(c"first_cols".as_ptr(), 32).clamp(0, 32) as usize;
        let mut lists = RelationPaths::new(out_rel);
        let mut add_final = |path: Option<PgRef<'_, Path>>| -> Result<(), SiftError> {
            if let Some(p) = path
                && let Some((candidate, _, _)) = make_first_path(root_r, out_rel, q, p, bound, max_cols, false)?
            {
                crate::ile::util::force_price_impl(candidate.path())?;
                candidate.publish(&mut lists)?;
            }
            Ok(())
        };
        add_final(PgRef::from_raw(a.arg2.cast()))?;
        if let Some(partial) = PgRef::<Path>::from_raw(a.arg3.cast())
            && (ca::PathTarget { arg0: a.arg3, ..Default::default() }).run()?.flag0
        {
            if bound > 0
                && let Some((local, lrows, pworkers)) =
                    make_first_path(root_r, in_rel, q, partial, bound, max_cols, true)?
            {
                let rows = lrows * f64::from(pworkers + i32::from(gucs.flag2));
                add_final(Some(ca::gather(true, rows, root_r, in_rel, local.path())?.path()))?;
            }
            add_final(Some(ca::gather(false, 0.0, root_r, in_rel, partial)?.path()))?;
        }
        add_final(PgRef::from_raw(a.arg5.cast()))
    });
}
