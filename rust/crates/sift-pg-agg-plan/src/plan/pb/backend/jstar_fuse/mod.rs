use crate::pg::{node_ptr, planner_list, planner_node, planner_oids, required_node};
use crate::plan::host::pg::RelationPaths;
use sift_abi::PgNode;
use sift_pg_base::pg::borrow::PgListRef;
use sift_pg_base::pg::borrow::{PgRef, PgRefOpt};
use sift_pg_base::pg::pg_try_call;
use sift_pg_sys::pg as sys;
#[cfg(feature = "host-pg")]
pub mod fuse;
#[cfg(feature = "host-pg")]
pub mod join_inputs;
use super::{bridge, u2p};
use crate::abi::consts::SAGG_SRC_DIM;
use crate::hooks::{store_ops_for_oid, zone_is_utc};
use crate::ile::safety;
use crate::ile::safety::{btree_pair_user_proc_impl, type_user_compared_impl};
use crate::plan::abi::unnest::CSiftAggCol;
use crate::plan::host::client::{arr_rw, node_tags, read};
use crate::plan::host::inlines::host_op;
use crate::plan::host::{inspect, pg};
use crate::plan::join::search::exports::{
    join_own_paths, join_path_raises, join_rels_have_index, join_subquery_blocking, join_whole_input_block,
};
use crate::plan::node::datum;
use crate::plan::pb::exports::join::sift_agg_resolve_tz;
use crate::plan::qual::filter::index_qual_impl;
use crate::plan::rewrites::plan::sift_agg_scan_paths;
use crate::plan::unnest::exists::plan::unnest_test_qual_impl;
use crate::plan::unnest::path::{unnest_path_doc_impl, unnest_path_members_inner};
use core::ptr;
use sift_agg_vexpr::pipe::PIPE_SERIES_DIM;
use sift_host::SiftError;
pub fn make_null_test(arg: PgRef<'_, sys::Node>, ntt: u64) -> Result<PgRef<'_, sys::NullTest>, SiftError> {
    let nt = pg::make_or_copy(9, ptr::null_mut())?;
    set_fields!(
        nt,
        NullTest,
        arg = pg::ast_copy(arg.as_ptr().cast())?.cast(),
        nulltesttype = sys::NullTestType(ntt as _),
        location = -1
    );
    unsafe { sift_pg_base::pg::planner::live(nt) }
}
fn member_flags<'a>(
    p: crate::pg::NodeOpt<'a>,
    c: crate::pg::NodeOpt<'a>,
) -> Result<(PgListRef<'a, sys::Expr>, crate::pg::NodeOpt<'a>), SiftError> {
    use sift_pg_base::pg::{borrow::PgListRef, borrow::PgRefOpt, build::PgListBuf};
    if !join_inputs::has_tests(p) {
        return Ok((PgListRef::NIL, None));
    }
    let mut rest = None;
    let members = unnest_path_members_inner(c, &mut rest)?;
    let mut flags = PgListBuf::new_in(unsafe { sift_pg_base::pg::context(ptr::null_mut()) });
    for item in crate::plan::pb::node_list(members).iter().map(crate::pg::opt_abi) {
        let Some(q) = (unsafe { unnest_test_qual_impl(&*p.as_ptr().cast(), item)? }) else {
            return Ok((PgListRef::NIL, rest));
        };
        flags.push(Some(q))?;
    }
    Ok((flags.into_list(), rest))
}
pub fn rel_opf(rel: PgRef<'_, sift_abi::HostRel>, tb: bool, att: i64, ty: u64) -> Result<u64, SiftError> {
    let rel = rel.as_ptr().cast::<PgNode>();
    if !tb {
        let mut r2 = crate::plan::host::operations::ApStarExec::default();
        host_op!(r2, star_exec, u = [2], p = [rel], i = [2])?;
        return Ok(arr_rw(r2.output.cast(), 4, (att - 1) as u64, false, 0));
    }
    let relation_info = inspect::relation_info(unsafe { sift_pg_base::pg::planner::live(rel)? });
    let rid = relation_info.oid;
    let ops = store_ops_for_oid(rid as u32, true)?.cast_mut().cast::<PgNode>();
    if !ops.is_null() {
        let mut sch = crate::plan::abi::rewrite::CSiftStoreSchema::default();
        if pg::store_schema(ops, rid as u32, true, ptr::from_mut(&mut sch).cast())? {
            if !sch.att_opfamily.is_null() && att <= sch.natts as i64 {
                let opf = arr_rw(sch.att_opfamily.cast_mut().cast(), 4, att as u64, false, 0);
                if opf != 0 {
                    return Ok(opf);
                }
            }
        }
    }
    let tc = pg::type_cache(ty, 0x200)?;
    Ok(tc.btree_family)
}
pub(crate) fn native_type(type_id: u32) -> Result<bool, sift_host::SiftError> {
    let ti = pg::type_len(type_id)?;
    Ok(datum::type_native(type_id)? || ti > 0)
}
pub(crate) fn series_column(p: &crate::plan::abi::rewrite::CAggPlan, v: PgRef<'_, sys::Var>) -> Option<CSiftAggCol> {
    let srel = p.series_rel.cast();
    let rel = planner_node::<sys::RelOptInfo>(&srel)?;
    (v.varno() as u32 == rel.relid() && v.varlevelsup() == 0 && v.varattno() == 1).then(|| CSiftAggCol {
        typid: v.vartype(),
        src: SAGG_SRC_DIM,
        dim: PIPE_SERIES_DIM as i32,
        ..CSiftAggCol::default()
    })
}
pub(crate) fn join_inputs<'a>(
    rt: PgRef<'a, sys::PlannerInfo>,
    other: PgRef<'a, sys::RelOptInfo>,
    extra: &sys::JoinPathExtraData,
) -> Result<Option<PgRef<'a, sys::RelOptInfo>>, SiftError> {
    let Some(sj) = (unsafe { PgRef::from_raw(extra.sjinfo) }) else { return Ok(None) };
    let mut relids = sj.syn_righthand().iter();
    let Some(rid) = relids.next() else { return Ok(None) };
    let sre = sj.semi_rhs_exprs();
    let sop = unsafe { sift_pg_base::pg::borrow::PgOidList::from_raw((*sj.as_ptr()).semi_operators) };
    if relids.next().is_some()
        || rid >= rt.simple_rel_array_size() as u32
        || sre.is_empty()
        || other.cheapest_total_path().is_none_or(|p| p.param_info().is_some())
    {
        return Ok(None);
    }
    let Some(srel) = rt.rel(rid) else { return Ok(None) };
    let fno = u64::from(sift_abi::pg::FIRST_NORMAL_OID);
    for (on, e) in sop.iter().zip(sre.iter()) {
        let on = u64::from(on);
        let et = pg::expression_info(e.as_ptr().cast())?;
        let hc = pg::hash_operators(on)?;
        let eq = hc.rhs;
        let tc = pg::type_cache(et.ty, 1)?;
        let det = et.collation == 0 || pg::deterministic(et.collation as u32)? != 0;
        if on >= fno || hc.compatible == 0 || eq >= fno || eq != tc.eq || !det {
            return Ok(None);
        }
    }
    Ok(Some(srel))
}
pub(crate) fn semi_join(
    rt: PgRef<'_, sys::PlannerInfo>,
    lists: &mut RelationPaths<'_>,
    ot: PgRef<'_, sys::RelOptInfo>,
    rl: PgRef<'_, sys::RelOptInfo>,
    extra: &sys::JoinPathExtraData,
    join_type: u64,
) -> Result<(), SiftError> {
    let root = rt;
    let ids = rl.relids();
    let (rt, jr, ot, rl, ex) = (
        rt.as_ptr().cast::<PgNode>(),
        lists.relation().as_ptr().cast::<PgNode>(),
        ot.as_ptr().cast::<PgNode>(),
        rl.as_ptr().cast::<PgNode>(),
        ptr::from_ref(extra).cast_mut().cast(),
    );
    let rlist = extra.restrictlist.cast::<PgNode>();
    let sj = extra.sjinfo.cast();
    let sre = child!(&sj, SpecialJoinInfo, semi_rhs_exprs).as_ptr();
    let rtex = child!(child!(&rl, RelOptInfo, reltarget), PathTarget, exprs).as_ptr();
    for item in crate::plan::host::client::list_ptrs((rtex).cast()) {
        if pg::list_member(sre, item)? == 0 {
            return Ok(());
        }
    }
    let rids = child!(&rl, RelOptInfo, relids).as_ptr();
    if !join_rels_have_index(root, ids)? {
        return Ok(());
    }
    let ks = pg::make_or_copy(26, ptr::null_mut())?;
    let krt = pg::empty_target()?;
    for item in crate::plan::host::client::list_ptrs((sre).cast()) {
        pg::add_column(krt, item, 0)?;
    }
    pg::cost_target(rt, krt)?;
    set_fields!(
        ks,
        RelOptInfo,
        reloptkind = pg_type::RelOptKind(4 as _),
        relids = pg::bms_copy(rids)?.cast(),
        reltarget = krt.cast()
    );
    let sb = crate::pg::second_root(root, None)?.as_ptr().cast::<PgNode>();
    let q = read::planner_parse(planner_node(&sb)).cast::<PgNode>();
    set_fields!(
        q,
        Query,
        groupClause = ptr::null_mut(),
        groupingSets = ptr::null_mut(),
        sortClause = ptr::null_mut(),
        distinctClause = ptr::null_mut(),
        windowClause = ptr::null_mut(),
        limitCount = ptr::null_mut(),
        limitOffset = ptr::null_mut(),
        havingQual = ptr::null_mut(),
        hasAggs = false,
        hasWindowFuncs = false,
        hasDistinctOn = false,
        hasTargetSRFs = false
    );
    set_fields!(
        sb,
        PlannerInfo,
        processed_groupClause = core::ptr::null_mut(),
        processed_distinctClause = core::ptr::null_mut()
    );
    unsafe {
        pg_try_call(|| {
            use sift_pg_base::pg::borrow::{PgListRef, PgRef};
            if let (Some(root), Some(input), Some(output)) =
                (PgRef::from_raw(sb.cast()), PgRef::from_raw(rl.cast()), PgRef::from_raw(ks.cast()))
            {
                sift_agg_scan_paths(root, input, output, PgListRef::from_raw(sre.cast()));
            }
        })
    }?;
    if child!(&ks, RelOptInfo, pathlist).is_none() {
        return Ok(());
    }
    pg::cheapest(ks)?;
    let (ou, inn) = if join_type == sift_pg_sys::pg_layout().join_unique_inner as u64 {
        (child!(&ot, RelOptInfo, cheapest_total_path).as_ptr(), child!(&ks, RelOptInfo, cheapest_total_path).as_ptr())
    } else {
        (child!(&ks, RelOptInfo, cheapest_total_path).as_ptr(), child!(&ot, RelOptInfo, cheapest_total_path).as_ptr())
    };
    let (ou_r, in_r) = (
        child!(&read::path_parent(planner_node(&ou)).cast(), RelOptInfo, relids).as_ptr(),
        child!(&read::path_parent(planner_node(&inn)).cast(), RelOptInfo, relids).as_ptr(),
    );
    let fno = u64::from(sift_abi::pg::FIRST_NORMAL_OID);
    let mut cl = ptr::null_mut();
    for ri in crate::plan::host::client::list_ptrs((rlist).cast()) {
        let ri_restrict_info = crate::pg::planner_node::<pg_type::RestrictInfo>(&ri);
        let cj = u64::from(ri_restrict_info.map(|v| v.can_join()).unwrap_or_default());
        let ho = ri_restrict_info.map(|v| v.hashjoinoperator()).unwrap_or_default() as u64;
        let lr = ri_restrict_info.and_then(|v| Child::node_opt(v.left_relids())).as_ptr();
        let rr = ri_restrict_info.and_then(|v| Child::node_opt(v.right_relids())).as_ptr();
        if cj == 0 || ho == 0 || ho >= fno {
            continue;
        }
        if crate::plan::host::client::bitmap(lr.cast()).subset(crate::plan::host::client::bitmap(ou_r.cast()))
            && crate::plan::host::client::bitmap(rr.cast()).subset(crate::plan::host::client::bitmap(in_r.cast()))
        {
            set_fields!(ri, RestrictInfo, outer_is_left = true);
        } else if crate::plan::host::client::bitmap(lr.cast()).subset(crate::plan::host::client::bitmap(in_r.cast()))
            && crate::plan::host::client::bitmap(rr.cast()).subset(crate::plan::host::client::bitmap(ou_r.cast()))
        {
            set_fields!(ri, RestrictInfo, outer_is_left = false);
        } else {
            continue;
        }
        cl = pg::append(cl, ri)?;
    }
    if !cl.is_null() {
        let hj = pg::hashjoin_path(rt, jr, 0, ou, inn, ex, cl, 0, 0, rlist, ptr::null_mut())?;
        // SAFETY: hashjoin_path just allocated this path.
        let join = unsafe { pg::PathCandidate::new(hj)? };
        join.publish(lists)?;
    }
    Ok(())
}
pub(crate) fn rte_safety(
    root: Option<PgRef<'_, sys::PlannerInfo>>,
    relation: Option<PgRef<'_, sys::RangeTblEntry>>,
    entry: Option<PgRef<'_, PgNode>>,
    quals: Option<PgRef<'_, sys::PlannerInfo>>,
    context: Option<PgRef<'_, sys::Query>>,
    is_subquery: bool,
) -> Result<bool, SiftError> {
    let root = root.ok_or_else(|| SiftError::invariant("missing planner for entry"))?;
    Ok(safety::rte_raises_itself_impl(relation)?
        || safety::planned_dim_may_raise_impl(root, crate::pg::tagged(entry))?
        || (is_subquery
            && if let Some(q) = quals {
                safety::planned_query_may_raise_impl(q)?
            } else {
                safety::planned_dim_may_raise_impl(root, context.map(PgRef::node))?
            }))
}
pub(crate) fn equivalences(
    rt: Option<PgRef<'_, sys::PlannerInfo>>,
    relation: sift_pg_base::pg::borrow::PgSet<'_>,
) -> Result<bool, SiftError> {
    let rt = rt.map_or(ptr::null_mut(), |r| r.as_ptr().cast::<PgNode>());
    let relation = relation.as_ptr();
    let ecs = child!(&rt, PlannerInfo, eq_classes).as_ptr();
    let mut exprs: sift_host::StackVec<*mut PgNode, 32> = sift_host::StackVec::new();
    let mut rz = false;
    let rl_bms = crate::plan::host::client::bitmap(relation.cast());
    for &ec_u in crate::plan::host::client::ptr_list_slice(planner_list(&(ecs as *mut PgNode))) {
        let ec = node_ptr(ec_u);
        let ec_equivalence_class = crate::pg::planner_node::<pg_type::EquivalenceClass>(&ec);
        let srcs = ec_equivalence_class.and_then(|v| Child::node_opt(v.ec_sources())).as_ptr();
        let hc = u64::from(ec_equivalence_class.map(|v| v.ec_has_const()).unwrap_or_default());
        let opfs = ec_equivalence_class.and_then(|v| Child::node_opt(v.ec_opfamilies())).as_ptr();
        let ms = if !srcs.is_null() {
            u2p(inspect::parent_members(crate::pg::required_node(&ec.cast())?)?)
        } else {
            ptr::null_mut()
        };
        let ms_slice = crate::plan::host::client::ptr_list_slice(planner_list(&ms));
        let mut inn = 0i32;
        for &em_u in ms_slice {
            let em = node_ptr(em_u);
            let em_equivalence_member = crate::pg::planner_node::<pg_type::EquivalenceMember>(&em);
            let er = em_equivalence_member.and_then(|v| Child::node_opt(v.em_relids())).as_ptr();
            let ex = em_equivalence_member.and_then(|v| Child::node_opt(v.em_expr())).as_ptr();
            if !er.is_null() && crate::plan::host::client::bitmap(er.cast()).subset(rl_bms) {
                if !ex.is_null() {
                    exprs.push(ex);
                }
                inn += 1;
            }
        }
        for &ri_u in crate::plan::host::client::ptr_list_slice(planner_list(&(srcs as *mut PgNode))) {
            let ri = node_ptr(ri_u);
            let ri_restrict_info = crate::pg::planner_node::<pg_type::RestrictInfo>(&ri);
            let cr = ri_restrict_info.and_then(|v| Child::node_opt(v.clause_relids())).as_ptr();
            let pc = u64::from(ri_restrict_info.map(|v| v.pseudoconstant()).unwrap_or_default());
            let rr = ri_restrict_info.and_then(|v| Child::node_opt(v.required_relids())).as_ptr();
            let r_cl = ri_restrict_info.and_then(|v| Child::node_opt(v.clause())).as_ptr();
            if crate::plan::host::client::bitmap(cr.cast()).subset(rl_bms)
                && (pc == 0 || crate::plan::host::client::bitmap(rr.cast()).subset(rl_bms))
                && !r_cl.is_null()
            {
                exprs.push(r_cl);
            }
        }
        if inn >= 2 || (inn > 0 && hc != 0) {
            for opf in planner_oids(&((opfs) as *mut PgNode)).iter() {
                if rz {
                    break;
                }
                for &em_a in ms_slice {
                    if rz {
                        break;
                    }
                    let da = crate::pg::planner_node::<pg_type::EquivalenceMember>(&crate::pg::node_ptr(em_a))
                        .map_or(0, |v| v.em_datatype() as u32);
                    for &em_b in ms_slice {
                        let db = crate::pg::planner_node::<pg_type::EquivalenceMember>(&crate::pg::node_ptr(em_b))
                            .map_or(0, |v| v.em_datatype() as u32);
                        if btree_pair_user_proc_impl(opf, da, db)? {
                            rz = true;
                            break;
                        }
                    }
                }
            }
            if !rz {
                for &em_u in ms_slice {
                    let dt = crate::pg::planner_node::<pg_type::EquivalenceMember>(&crate::pg::node_ptr(em_u))
                        .map_or(0, |v| v.em_datatype() as u32);
                    if type_user_compared_impl(dt)? {
                        rz = true;
                        break;
                    }
                }
            }
        }
        if rz {
            break;
        }
    }
    if !rz {
        for &ex in exprs.as_slice() {
            if safety::planned_dim_may_raise_impl(required_node(&rt.cast())?, planner_node(&ex))? {
                rz = true;
                break;
            }
        }
    }
    Ok(rz)
}

use crate::plan::fields::Child;
use crate::plan::fields::child;
use crate::plan::fields::set_fields;

use sift_pg_sys::pg as pg_type;
