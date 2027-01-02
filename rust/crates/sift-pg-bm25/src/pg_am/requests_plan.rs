//! Planner and support `bm25_pg_*` request handlers ported from `postgres/am/text/build.c`.

use super::requests_scan::nth_ptr;
use super::*;
use crate::index_access::host::system::Bm25aSupportInfo;
use crate::index_access::requests::{
    Conjunction, IndexCondition, IndexKeys, InspectSupport, KeyEqual, KeyedRelation, QuietCheck, ReleaseStats,
    Restriction, Selectivity, SetSelectivity, Simplify, SupportStats,
};
use crate::planner_maintenance::exports_plan::sift_index_matches_key;
use crate::planner_maintenance::plan::ast::{PlanRel, PlanRoot};
use crate::planner_maintenance::plan_match::rel_secured;
use sift_pg_base::pg::planner::live as plan_live;
use sift_pg_sys::pg::{
    self, BoolExpr, BoolExprType, Const, FuncExpr, IndexOptInfo, List, Node, NodeTag, OpExpr, PlannerInfo, Query,
    RTEKind, RangeTblEntry, RangeTblRef, RelOptInfo, VariableStatData,
};

#[repr(C)]
pub struct ListIndexesReq {
    pub capacity: i64,
    pub count: i64,
    pub relation: *mut HostRel,
    pub indexes: *mut pg::Oid,
}

bm25_req_exports! {
    bm25_pg_key_equal(a: &mut KeyEqual) => {
        let tc = pg::lookup_type_cache(a.type_id as pg::Oid, pg::TYPECACHE_EQ_OPR_FINFO as c_int);
        if (*tc).eq_opr == 0 {
            let tname = pg::format_type_be(a.type_id as pg::Oid);
            pg::raise(|| {
                let _ = pg::errcode(pg::ERRCODE_UNDEFINED_FUNCTION as c_int);
                let _ = pg::errmsg_internal(c"could not identify an equality operator for type %s".as_ptr(), tname);
            });
        }
        let d = pg::FunctionCall2Coll(&raw mut (*tc).eq_opr_finfo, a.collation as pg::Oid, a.left as Datum, a.right as Datum);
        a.equal = (d as u8) != 0;
    };
    bm25_pg_quiet_check(a: &mut QuietCheck) => {
        let cat = &*sift_pg_base::pg::externs::sift_catalog();
        let (fid, args, q) = (a.function as pg::Oid, a.args.cast::<List>(), a.query.cast::<Query>());
        a.kind = 0;
        if fid == cat.score_func || fid == cat.max_score_func {
            let v = nth_ptr!(args, 0, Var);
            let only = if !q.is_null() && !(*q).jointree.is_null() && !(*(*q).jointree).quals.is_null()
                && pg::list_length((*(*q).jointree).fromlist) == 1 && pg::nodeTag(v.cast()) == NodeTag::T_Var
                && (*v).varlevelsup == 0 && (*v).varattno == -1
            {
                nth_ptr!((*(*q).jointree).fromlist, 0, RangeTblRef)
            } else {
                ptr::null_mut()
            };
            let rte = if !only.is_null() && pg::nodeTag(only.cast()) == NodeTag::T_RangeTblRef
                && (*only).rtindex == (*v).varno && (*v).varno >= 1 && (*v).varno <= pg::list_length((*q).rtable)
            {
                nth_ptr!((*q).rtable, ((*v).varno - 1) as usize, RangeTblEntry)
            } else {
                ptr::null_mut()
            };
            if !rte.is_null() && (*rte).rtekind == RTEKind::RTE_RELATION && (*rte).tablesample.is_null() {
                *a = QuietCheck {
                    args: ptr::null_mut(), query: ptr::null_mut(), result: (*(*q).jointree).quals.cast(),
                    function: u64::from((*rte).relid), oid: u64::from(cat.match_func), value: u64::from(cat.match_idx_func),
                    kind: 1, count: i64::from((*v).varno), valid: (*rte).inh, flag: fid == cat.max_score_func,
                };
            }
        } else {
            let alen = pg::list_length(args);
            let qc = if alen >= 2 { nth_ptr!(args, 1, Const) } else { ptr::null_mut() };
            let ic = if fid == cat.match_idx_func && alen == 3 { nth_ptr!(args, 2, Const) } else { ptr::null_mut() };
            if (fid == cat.match_func || !ic.is_null())
                && !qc.is_null() && pg::nodeTag(qc.cast()) == NodeTag::T_Const && (*qc).consttype == pg::TEXTOID
                && (ic.is_null() || (pg::nodeTag(ic.cast()) == NodeTag::T_Const && !(*ic).constisnull && (*ic).consttype == pg::OIDOID))
                && !pg::IsInParallelMode()
            {
                *a = QuietCheck {
                    function: if (*qc).constisnull { 0 } else { (*qc).constvalue as u64 },
                    oid: if !ic.is_null() { u64::from(pg::DatumGetObjectId((*ic).constvalue)) } else { 0 },
                    kind: 2, valid: (*qc).constisnull, ..QuietCheck::default()
                };
            }
        }
    };
    bm25_pg_conjunction(a: &mut Conjunction) => {
        let n = a.node.cast::<Node>();
        let tag = pg::nodeTag(n.cast());
        let is_and = tag == NodeTag::T_BoolExpr && (*n.cast::<BoolExpr>()).boolop == BoolExprType::AND_EXPR;
        *a = if is_and || tag == NodeTag::T_List {
            Conjunction { node: a.node, args: if is_and { (*n.cast::<BoolExpr>()).args.cast() } else { n.cast() }, kind: 1, count: 0, oid: 0 }
        } else if tag == NodeTag::T_OpExpr {
            Conjunction { node: a.node, args: (*n.cast::<OpExpr>()).args.cast(), oid: u64::from((*n.cast::<OpExpr>()).opfuncid), kind: 2, count: 1 }
        } else if tag == NodeTag::T_FuncExpr {
            Conjunction { node: a.node, args: (*n.cast::<FuncExpr>()).args.cast(), oid: u64::from((*n.cast::<FuncExpr>()).funcid), kind: 2, count: 0 }
        } else {
            Conjunction::default()
        };
    };
    bm25_pg_selectivity(a: &mut Selectivity) => {
        let rel = &*a.relation.cast::<RelOptInfo>();
        let root = a.root.cast::<PlannerInfo>();
        let mut n = 0usize;
        a.tuples = rel.tuples;
        let rte = *(*root).simple_rte_array.add(rel.relid as usize);
        let secured = match (plan_live::<PlannerInfo, _>(root), plan_live::<RelOptInfo, _>(a.relation.cast::<RelOptInfo>())) {
            (Ok(r), Ok(rl)) => rel_secured(r as PlanRoot<'_>, rl as PlanRel<'_>).unwrap_or(true),
            _ => true,
        };
        if rel.rtekind == RTEKind::RTE_RELATION && (*rte).securityQuals.is_null() && !secured {
            let cap = a.capacity as usize;
            let out = sift_pg_base::view::counted_mut(a.output.cast::<pg::Oid>(), cap);
            for ii in pg::foreach::<IndexOptInfo>(rel.indexlist) {
                if (*ii).indpred.is_null() && !(*ii).hypothetical && sift_index_matches_key(ii.cast::<sift_abi::HostIndexOptInfo>().as_ref(), a.indexes.cast::<sift_abi::PgNode>().as_ref()) && n < cap {
                    out[n] = (*ii).indexoid;
                    n += 1;
                }
            }
        }
        a.count = n as i64;
    };
    bm25_pg_restriction(a: &mut Restriction) => {
        let vd = pg_alloc_arr!(zero VariableStatData, 1);
        let (mut other, mut left) = (ptr::null_mut::<Node>(), false);
        let ok = pg::get_restriction_variable(a.root.cast(), a.args.cast(), a.relid as c_int, vd, &raw mut other, &raw mut left);
        let hit = ok && left && !(*vd).rel.is_null() && pg::nodeTag(other.cast()) == NodeTag::T_Const && !(*other.cast::<Const>()).constisnull;
        *a = Restriction {
            root: ptr::null_mut(), args: ptr::null_mut(),
            rel: if hit { (*vd).rel.cast() } else { ptr::null_mut() },
            expr: if hit { (*vd).var.cast() } else { ptr::null_mut() },
            query: if hit { pg::pg_detoast_datum_packed(pg::DatumGetPointer((*other.cast::<Const>()).constvalue)).cast() } else { ptr::null_mut() },
            vardata: vd.cast(), valid: ok, relid: 0,
        };
    };
    bm25_pg_release_stats(a: &mut ReleaseStats) => {
        if !a.stats.is_null() {
            pg::ReleaseVariableStats(a.stats.cast());
            pg::pfree(a.stats.cast());
            a.stats = ptr::null_mut();
        }
    };
    bm25_pg_inspect_support(a: &mut InspectSupport) => {
        let req = a.request.cast::<Node>();
        let cat = &*sift_pg_base::pg::externs::sift_catalog();
        let out = &mut *a.info.cast::<Bm25aSupportInfo>();
        *out = Bm25aSupportInfo::default();
        match pg::support_kind(req) {
            1 => {
                let (mut root, mut fcall) = (ptr::null_mut(), ptr::null_mut());
                pg::support_simplify(req, &raw mut root, &raw mut fcall);
                *out = Bm25aSupportInfo {
                    kind: 1, funcid: (*fcall).funcid, is_match_func: (*fcall).funcid == cat.match_func,
                    has_root: !root.is_null(), root: root.cast(),
                    arg0: if pg::list_length((*fcall).args) >= 1 { nth_ptr!((*fcall).args, 0, sift_abi::PgNode) } else { ptr::null_mut() },
                    ..Bm25aSupportInfo::default()
                };
            }
            2 => {
                let (mut funcid, mut node, mut indexarg, mut index, mut coll) = (0, ptr::null_mut(), 0, ptr::null_mut(), 0);
                pg::support_index_cond(req, &raw mut funcid, &raw mut node, &raw mut indexarg, &raw mut index, &raw mut coll, false);
                let args = (*node.cast::<FuncExpr>()).args;
                let c2 = pg::list_length(args) >= 3 && pg::nodeTag(nth_ptr!(args, 2, Node).cast()) == NodeTag::T_Const;
                *out = Bm25aSupportInfo {
                    kind: 2, funcid, is_match_func: funcid == cat.match_func, is_match_idx_func: funcid == cat.match_idx_func,
                    idx_matches_am_single: (*index).relam == cat.am && (*index).nkeycolumns == 1 && indexarg == 0,
                    idx_oid: (*index).indexoid, idx_collation: coll, arg2_is_const: c2,
                    arg2_oid: if c2 { pg::DatumGetObjectId((*nth_ptr!(args, 2, Const)).constvalue) } else { 0 },
                    ..Bm25aSupportInfo::default()
                };
            }
            3 => {
                let (mut root, mut funcid, mut args, mut is_join, mut var_relid) = (ptr::null_mut(), 0, ptr::null_mut(), false, 0);
                pg::support_selectivity(req, &raw mut root, &raw mut funcid, &raw mut args, &raw mut is_join, &raw mut var_relid);
                let alen = pg::list_length(args);
                let q = if alen >= 2 { nth_ptr!(args, 1, Node) } else { ptr::null_mut() };
                let i3 = if alen >= 3 { nth_ptr!(args, 2, Node) } else { ptr::null_mut() };
                let c2 = !i3.is_null() && pg::nodeTag(i3.cast()) == NodeTag::T_Const;
                *out = Bm25aSupportInfo {
                    kind: 3, funcid, is_match_idx_func: funcid == cat.match_idx_func, is_join, root: root.cast(), var_relid,
                    arg1_is_nonnull_const: !q.is_null() && pg::nodeTag(q.cast()) == NodeTag::T_Const && !(*q.cast::<Const>()).constisnull,
                    arg2_is_const: c2,
                    arg2_oid: if c2 { pg::DatumGetObjectId((*i3.cast::<Const>()).constvalue) } else { 0 },
                    ..Bm25aSupportInfo::default()
                };
            }
            _ => {}
        }
    };
    bm25_pg_keyed_relation(a: &mut KeyedRelation) => {
        let root = a.root.cast::<PlannerInfo>();
        let mut relid = 0 as c_int;
        let vars = pg::pull_varnos(root, a.expression.cast());
        let ok = pg::bms_get_singleton_member(vars, &raw mut relid)
            && (*nth_ptr!((*(*root).parse).rtable, (relid - 1) as usize, RangeTblEntry)).rtekind == RTEKind::RTE_RELATION;
        a.valid = ok;
        if ok {
            let rte = nth_ptr!((*(*root).parse).rtable, (relid - 1) as usize, RangeTblEntry);
            *a = KeyedRelation {
                oid: u64::from((*rte).relid), type_id: u64::from((*sift_pg_base::pg::externs::sift_catalog()).am),
                relid: i64::from(relid), valid: true, ..KeyedRelation::default()
            };
        }
    };
    bm25_pg_simplify(a: &mut Simplify) => {
        let (mut root, mut fcall) = (ptr::null_mut(), ptr::null_mut());
        pg::support_simplify(a.request.cast(), &raw mut root, &raw mut fcall);
        *a = Simplify {
            request: a.request, args: (*fcall).args.cast(),
            function: u64::from((*sift_pg_base::pg::externs::sift_catalog()).match_idx_func),
            collation: u64::from((*fcall).inputcollid),
        };
    };
    bm25_pg_index_condition(a: &mut IndexCondition) => {
        let (mut funcid, mut node, mut indexarg, mut index, mut coll) = (0, ptr::null_mut(), 0, ptr::null_mut(), 0);
        pg::support_index_cond(a.request.cast(), &raw mut funcid, &raw mut node, &raw mut indexarg, &raw mut index, &raw mut coll, true);
        let args = (*node.cast::<FuncExpr>()).args;
        *a = IndexCondition {
            request: a.request, args: nth_ptr!(args, 0, u8), query: nth_ptr!(args, 1, c_char),
            operator: u64::from((*sift_pg_base::pg::externs::sift_catalog()).match_op), collation: u64::from(coll),
        };
    };
    bm25_pg_support_stats(a: &mut SupportStats) => {
        let (mut root, mut funcid, mut args, mut is_join, mut var_relid) = (ptr::null_mut(), 0, ptr::null_mut(), false, 0);
        pg::support_selectivity(a.request.cast(), &raw mut root, &raw mut funcid, &raw mut args, &raw mut is_join, &raw mut var_relid);
        let vd = pg_alloc_arr!(zero VariableStatData, 1);
        pg::examine_variable(root, nth_ptr!(args, 0, Node), var_relid, vd);
        let q = pg::pg_detoast_datum_packed(pg::DatumGetPointer((*nth_ptr!(args, 1, Const)).constvalue));
        *a = SupportStats { request: a.request, rel: (*vd).rel.cast(), expr: (*vd).var.cast(), query: q.cast(), vardata: vd.cast() };
    };
    bm25_pg_set_selectivity(a: &mut SetSelectivity) => {
        pg::support_set_selectivity(a.request.cast(), a.selectivity);
    };
    bm25_pg_list_indexes(a: &mut ListIndexesReq) => {
        let indexes = pg::RelationGetIndexList(a.relation.cast());
        let out = sift_pg_base::view::counted_mut(a.indexes, a.capacity as usize);
        let n = (pg::list_length(indexes) as usize).min(out.len());
        for (slot, cell_idx) in out[..n].iter_mut().zip(0..n) {
            *slot = (*pg::list_nth_cell(indexes, cell_idx)).oid_value;
        }
        a.count = n as i64;
    };
    bm25_pg_index_keys(a: &mut IndexKeys) => {
        let idx = a.index.cast::<pg::RelationData>();
        let nkey = c_int::from((*(*idx).rd_index).indnkeyatts);
        let vals = sift_pg_base::view::slice_i32((&raw const (*(*idx).rd_index).indkey.values).cast::<i16>(), nkey);
        for (dst, &v) in sift_pg_base::view::counted_mut(a.keys.cast::<c_int>(), nkey).iter_mut().zip(vals) {
            *dst = c_int::from(v);
        }
        a.descriptor = pg::RelationGetIndexExpressions(idx).cast();
    };
}
