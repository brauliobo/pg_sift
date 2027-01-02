use super::*;
use crate::pg::{planner_ints, planner_node, required_node};
use crate::plan::abi::rewrite::CAggPlan;
use crate::plan::abi::scope::CSiftScopeLayout;
use crate::plan::host::client::list_node;
use crate::plan::host::client::struct_size;
use crate::plan::host::{inspect, operations, pg};
use crate::plan::pb::backend::abi::{ScopeDeclarations, ScopeMarker};
use core::ffi::c_void;
use sift_abi::{PgExecutorState, PgExplainState, PgNode};
use sift_pg_agg_exec::abi::win_topn::CSiftStoreOps;
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgRefOpt, PgSet};

use sift_pg_sys::pg as sys;

pub(crate) fn marker_flags(clause: NodeOpt<'_>) -> Result<(bool, bool), SiftError> {
    let mut st = SiftStatus::Ok;
    let mut eb = SiftErrBuf::default();
    let hm = unsafe { holds_marker_walk(clause.as_ptr().cast(), ptr::null_mut(), &mut st, &mut eb) };
    let im = is_marker(clause)?;
    Ok((hm, im))
}
pub(crate) fn marker_note(plan: &mut CAggPlan, reason: &'static CStr) -> Result<(), SiftError> {
    let marker = ensure_marker(plan)?;
    if marker.why.is_null() {
        marker.why = reason.as_ptr();
    }
    Ok(())
}
fn ensure_marker(plan: &mut CAggPlan) -> Result<&mut ScopeMarker, SiftError> {
    if plan.spec.marker.is_null() {
        let marker = pg::alloc_zero(struct_size(SZ_SIFTAGGMARKER))?.cast::<ScopeMarker>();
        unsafe { (*marker).ord = -1 };
        plan.spec.marker = marker.cast();
    }
    Ok(unsafe { &mut *plan.spec.marker.cast::<ScopeMarker>() })
}
pub(crate) enum MarkerKeysResult {
    Taken,
    Skip,
    Reason(&'static CStr),
}
pub(crate) fn marker_keys(plan: &mut CAggPlan, f: NodeOpt<'_>, top_level: bool) -> Result<MarkerKeysResult, SiftError> {
    let f = f.as_ptr();
    let inputs = plan.inputs();
    let no_scope = || Ok(MarkerKeysResult::Reason(c"the scan reads no scope"));
    let Some((index, ops)) = inputs.source_index.zip(inputs.store) else {
        return no_scope();
    };
    let ops = unsafe { &*ops.as_ptr().cast::<CSiftStoreOps>() };
    let base = inputs.base.map_or(0, |r| u64::from(r.relid()));
    if plan.in_filter
        || ops.scope.is_null()
        || ops.zone.is_null()
        || !inputs.base_entry().is_some_and(|r| r.relkind() as u8 == b'r')
    {
        return no_scope();
    }
    let relid = u64::from(plan.relid);
    if !top_level {
        return Ok(MarkerKeysResult::Reason(c"scope qual inside another expression"));
    }
    if let Some(marker) = unsafe { plan.spec.marker.cast::<ScopeMarker>().as_mut() }
        && marker.ord >= 0
    {
        if marker.left.is_null() {
            marker.left = c"second scope qual: a scan reads one scope".as_ptr();
        }
        return Ok(MarkerKeysResult::Skip);
    }
    let fargs = read::func_args(planner_node(&f)).cast::<c_void>();
    let nth_s = |i| pg::ast_strip_relabel(list_node(fargs.cast(), i).cast());
    let (a0, a1, v, a3) = (nth_s(0), nth_s(1), nth_s(2), nth_s(3));
    let is_c = |n: *mut PgNode| !n.is_null() && node_tags(n, false).1 == 7 && read::const_isnull(planner_node(&n)) == 0;
    if !is_c(a0) || !is_c(a1) || !is_c(a3) {
        return Ok(MarkerKeysResult::Reason(c"scope index, name or keys are not constants"));
    }
    if (read::const_value(planner_node(&a0)) & 0xFFFF_FFFF) != relid {
        return Ok(MarkerKeysResult::Reason(c"scope index is not the scanned index"));
    }
    if read::const_type(planner_node(&a3)) == 1016
        && pg::array_info(read::const_value(planner_node(&a3)))?.has_nulls != 0
    {
        return Ok(MarkerKeysResult::Reason(c"a scope key is NULL"));
    }
    let mut col = 0i64;
    if !v.is_null() && node_tags(v, false).1 == 6 && read::var_no(v) == base && read::var_levelsup(v) == 0 {
        let vatt = read::var_attno(v) as i64;
        let nc = index.ncolumns();
        let ik = index.indexkeys().cast();
        for i in 0..nc as i64 {
            if arr_rw(ik, 4, i as u64, false, 1) as i64 == vatt {
                col = i + 1;
                break;
            }
        }
    }
    if col == 0 {
        return Ok(MarkerKeysResult::Reason(c"member key is not a column of the scanned index"));
    }
    let ir = pg::index_open(relid, sift_pg_base::pg::LockMode::NO_LOCK)?;
    let sc_ops = ops.scope.cast_mut().cast();
    let mut ord = -1i64;
    if !pg::scope_readable(sc_ops, ir)? {
        ord = -2;
    } else {
        let ta = pg::text_to_cstring(read::const_value(planner_node(&a1)))?;
        unsafe {
            let ss = scope_specs_rs(&*ir.cast())?;
            let kn = sift_pg_base::cstr::cstr_bytes(ta.cast());
            let specs = ss.as_ptr().cast::<ScopeDeclarations>().as_ref();
            for (o, &spec) in specs.into_iter().flat_map(|s| &s.items[..s.n as usize]).enumerate() {
                let sn = (*spec).key_name;
                if !sn.is_null() && CStr::from_ptr(sn.cast()).to_bytes() == kn {
                    let ly = pg::alloc_zero(crate::plan::host::client::struct_size(SZ_SIFTSCOPELAYOUT))?;
                    if crate::plan::host::pg::scope_layout(sc_ops, ir, o as i32, ly)?
                        && i64::from((*ly.cast::<CSiftScopeLayout>()).member_col) == col
                    {
                        ord = o as i64;
                    }
                    let _ = pg::free(ly)?;
                    break;
                }
            }
        }
    }
    pg::index_close(ir, sift_pg_base::pg::LockMode::NO_LOCK)?;
    if ord < 0 {
        return Ok(MarkerKeysResult::Reason(if ord == -2 {
            c"the scope summary of the index is not current"
        } else {
            c"no scope of that name is declared on the member key"
        }));
    }
    let marker = ensure_marker(plan)?;
    marker.ord = ord as i32;
    marker.member_col = col as i32;
    marker.keys = pg::ast_copy(a3)?;
    Ok(MarkerKeysResult::Taken)
}
pub(crate) fn marker_order<'a>(marker: NodeOpt<'a>) -> Result<NodeOpt<'a>, SiftError> {
    let marker = unsafe { &*marker.as_ptr().cast::<ScopeMarker>() };
    let l0 = pg::append_int(pg::int_list(i64::from(marker.ord))?, i64::from(marker.member_col))?;
    let mk_s1 = |p: *mut PgNode| -> Result<*mut PgNode, SiftError> {
        if p.is_null() {
            return Ok(ptr::null_mut());
        }
        pg::list1(pg::make_string(p, 1)?)
    };
    let out = pg::list5(
        l0,
        marker.keys,
        mk_s1(marker.why.cast_mut().cast())?,
        mk_s1(marker.left.cast_mut().cast())?,
        ptr::null_mut(),
    )?;
    // SAFETY: `out` is a newly created live PG list.
    Ok(unsafe { PgRef::from_raw(out) })
}
pub(crate) fn new_marker<'a>(l: PgListRef<'a, sys::Node>) -> Result<NodeOpt<'a>, SiftError> {
    let l = l.as_ptr().cast();
    let m = pg::alloc_zero(struct_size(SZ_SIFTAGGMARKER))?;
    let l0 = list_node(l, 0);
    let s_of = |idx: i64| -> *mut PgNode {
        let sub = list_node(l, idx);
        if sub.is_null() {
            return ptr::null_mut();
        }
        inspect::string_value(planner_node(&(list_node(sub.cast(), 0)).cast())).as_ptr().cast::<PgNode>()
    };
    let marker = unsafe { &mut *m.cast::<ScopeMarker>() };
    marker.ord = crate::plan::host::client::list_int(planner_ints(&(l0 as *mut PgNode)), 0) as i32;
    marker.member_col = crate::plan::host::client::list_int(planner_ints(&(l0 as *mut PgNode)), 1) as i32;
    marker.keys = list_ptr(l, 1).cast();
    marker.why = s_of(2).cast();
    marker.left = s_of(3).cast();
    // SAFETY: `m` is a newly allocated live `SiftAggMarker`.
    Ok(unsafe { PgRef::from_raw(m) })
}
pub(crate) fn bind_marker(
    state: NodeOpt<'_>,
    estate: Option<PgRef<'_, PgExecutorState>>,
    flags: i64,
) -> Result<(), SiftError> {
    bridge::tail::bind_marker(state, estate, flags)
}
pub(crate) fn explain_scope_marker(
    m: NodeOpt<'_>,
    explain: Option<PgRef<'_, PgExplainState>>,
    index: u64,
) -> Result<(), SiftError> {
    let Some(m_ref) = m else {
        return Ok(());
    };
    let marker = unsafe { &*m_ref.as_ptr().cast::<ScopeMarker>() };
    let es = explain.as_ptr().cast::<PgNode>();
    let ord = marker.ord;
    let ks = marker.keys;
    let why: *mut PgNode = marker.why.cast_mut().cast();
    let left: *mut PgNode = marker.left.cast_mut().cast();
    let exp_txt = |k: &'static CStr, v: *mut PgNode| -> Result<(), SiftError> {
        pg::explain_text(es, k.as_ptr() as *mut PgNode, v)
    };
    let exp_int =
        |k: &'static CStr, v: i64| -> Result<(), SiftError> { pg::explain_integer(es, k.as_ptr() as *mut PgNode, v) };
    if ord >= 0 {
        let ix = pg::index_open(index, sift_pg_base::pg::LockMode::ACCESS_SHARE)?;
        let mut rn = crate::plan::host::operations::ApScopeCatalog {
            action: 6,
            kind: 5,
            flags: 27,
            object: ix.cast(),
            ..Default::default()
        };
        operations::scope_catalog(&mut rn)?;
        let (rns, kns) = unsafe {
            let ss = scope_specs_rs(&*ix.cast())?.as_ptr().cast::<ScopeDeclarations>();
            let item = (*ss).items[ord as usize];
            let rns = sift_pg_base::guard::cstr_or_empty(u2p(rn.action).cast()).to_owned();
            let kns = sift_pg_base::guard::cstr_or_empty((*item).key_name).to_owned();
            (rns, kns)
        };
        let msg = format!("{rns} ({kns})");
        let mp = sift_pg_base::pg::gateway::pstrdup_checked(&msg)?.cast();
        exp_txt(c"Scope Index", mp)?;
        pg::index_close(ix, sift_pg_base::pg::LockMode::ACCESS_SHARE)?;
        let ck = i64::from(
            unsafe { PgRef::<sys::Const>::from_raw(ks.cast()) }
                .map_or(Ok(0), sift_pg_base::pg::exprs::distinct_items)?,
        );
        exp_int(c"Scope Key Count", ck)?;
        exp_txt(c"Scope Row Matching", c"Once per member".as_ptr() as *mut PgNode)?;
        if crate::plan::host::join::explainstate_analyze(unsafe { PgRef::from_raw(es.cast()) })? != 0
            && !marker.qual.is_null()
        {
            exp_int(c"Scope Members", marker.members)?;
            exp_int(c"Scope Storage Units Skipped", marker.units_skipped)?;
        }
    }
    if ord < 0 && !why.is_null() {
        exp_txt(c"Scope Fallback", why)?;
    }
    if !left.is_null() {
        exp_txt(c"Remaining Scope Filter", left)?;
    }
    Ok(())
}
pub(crate) fn index_legs(oid: u64, out: &mut Vec<(u32, u32, i16)>) -> Result<bool, SiftError> {
    let index = pg::index_open(oid, sift_pg_base::pg::LockMode::ACCESS_SHARE)?;
    let valid = collect_legs(unsafe { &*index.cast() }, out)?;
    pg::index_close(index, sift_pg_base::pg::LockMode::ACCESS_SHARE)?;
    Ok(valid)
}
pub(crate) fn has_subclass(oid: u64) -> Result<bool, SiftError> {
    Ok(pg::has_subclass(oid)? != 0)
}
pub(crate) fn join_equivalence(
    rt: PgRef<'_, sys::PlannerInfo>,
    first: i64,
    second: i64,
    count: i64,
) -> Result<Option<String>, SiftError> {
    let s2 = pg::bms_singleton(count)?;
    for ec in rt.eq_classes().of::<sys::EquivalenceClass>() {
        let (mut ky, mut ot) = (ptr::null_mut(), ptr::null_mut());
        for em in ec.ec_members().of::<sys::EquivalenceMember>() {
            let Some(ex) = em.em_expr() else {
                continue;
            };
            let ex_p = ex.as_ptr().cast();
            let v = pg::ast_strip_relabel(ex_p);
            if node_tags(v, false).1 == 6 && read::var_no(v) == second as u64 && read::var_attno(v) as i64 == first {
                ky = ex_p;
            } else if crate::plan::host::client::bitmap(em.em_relids().as_ptr().cast())
                .equals(crate::plan::host::client::bitmap(s2.cast()))
                && node_tags(v, false).1 != 6
            {
                ot = ex_p;
            }
        }
        if !ky.is_null() && !ot.is_null() {
            let s1 = sift_agg_deparse_planning(rt, required_node(&ky.cast())?, true)?;
            let s2s = sift_agg_deparse_planning(rt, required_node(&ot.cast())?, true)?;
            let msg = format!("({s1} = {s2s})");
            return Ok(Some(msg));
        }
    }
    Ok(None)
}
pub(crate) fn join_list<'a>(root: PgRef<'a, sys::PlannerInfo>) -> (PgListRef<'a, sys::Node>, PgSet<'a>) {
    (root.join_info_list(), root.all_baserels())
}
pub(crate) fn join_kind<'a>(sj: PgRef<'a, sys::SpecialJoinInfo>) -> (PgSet<'a>, sys::JoinType) {
    (sj.syn_righthand(), sj.jointype())
}
pub(crate) fn join_keys(root: PgRef<'_, sys::PlannerInfo>, count: i64, index: i64) -> bool {
    for ec in root.eq_classes().of::<sys::EquivalenceClass>() {
        if ec.ec_has_const() || ec.ec_has_volatile() {
            continue;
        }
        let (mut ky, mut ot) = (false, false);
        for em in ec.ec_members().of::<sys::EquivalenceMember>() {
            let Some(ex) = em.em_expr() else {
                continue;
            };
            let v = pg::ast_strip_relabel(ex.as_ptr().cast());
            if node_tags(v, false).1 == 6 && read::var_levelsup(v) == 0 {
                let v_var = crate::pg::planner_node::<pg_type::Var>(&v);
                let vn = v_var.map(|v| v.varno()).unwrap_or_default() as u64;
                let va = v_var.map(|v| v.varattno()).unwrap_or_default() as u64;
                ky |= vn == index as u64 && va as i64 == count;
                ot |= vn != index as u64;
            }
        }
        if ky && ot {
            return true;
        }
    }
    false
}

use sift_pg_sys::pg as pg_type;
