use crate::proj::sort_open::plan::CPgSortShape;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::HostRel;
use sift_host::SiftError;
use sift_pg_base::pg::error::pg_try;
use sift_pg_f2_storage::storage::leaf;
use sift_pg_f2_storage::storage::leaf::{node_view, pg_list_len, pg_list_nth_int};

pub(crate) struct PsOrderKey {
    pub att: i16,
    pub ty: u32,
    pub coll: u32,
    pub sortop: u32,
    pub desc: bool,
    pub nulls_first: bool,
    pub notnull: bool,
    pub opf_ok: bool,
}

pub(crate) fn sift_pg_ps_shape(
    root: &sift_abi::HostPlannerInfo,
    rel: &HostRel,
    rte: Option<&sift_abi::PgNode>,
) -> CPgSortShape {
    unsafe {
        use sift_pg_base::pg::borrow::PgRef;
        use sift_pg_sys::pg;
        let root_p = root.as_ptr().cast::<pg::PlannerInfo>();
        let rel_p = rel.as_ptr().cast::<pg::RelOptInfo>();
        let rte_p = rte.map_or(ptr::null_mut(), |r| ptr::from_ref(r).cast_mut()).cast::<pg::RangeTblEntry>();
        let parse = (*root_p).parse;
        let relopt_relids = if (*rel_p).reloptkind == pg::RelOptKind::RELOPT_OTHER_MEMBER_REL {
            (*rel_p).top_parent_relids
        } else {
            (*rel_p).relids
        };
        let is_simple = (*rel_p).reloptkind == pg::RelOptKind::RELOPT_BASEREL
            || (*rel_p).reloptkind == pg::RelOptKind::RELOPT_OTHER_MEMBER_REL;
        let base_ok = (*parse).commandType == pg::CmdType::CMD_SELECT
            && !(*parse).hasAggs
            && !(*parse).hasWindowFuncs
            && !(*parse).hasTargetSRFs
            && (*parse).groupClause.is_null()
            && (*parse).distinctClause.is_null()
            && (*parse).setOperations.is_null()
            && !sift_pg_agg_plan::ile::safety::agg_query_has_rls(root.as_ptr())
            && (*parse).rowMarks.is_null()
            && is_simple
            && pg::bms_equal((*root_p).all_baserels, relopt_relids)
            && (*rel_p).lateral_relids.is_null()
            && (*rte_p).rtekind == pg::RTEKind::RTE_RELATION
            && (*rte_p).relkind == b'r' as core::ffi::c_char
            && !(*rte_p).inh
            && (*rte_p).tablesample.is_null()
            && sift_pg_agg_plan::ile::safety::agg_rel_security_ok(PgRef::from_raw(root_p), PgRef::from_raw(rel_p));
        CPgSortShape {
            base_ok,
            has_pkeys: !(*root_p).query_pathkeys.is_null(),
            pkeys_eq_sort: (*root_p).query_pathkeys == (*root_p).sort_pathkeys,
            has_limit: !(*parse).limitCount.is_null(),
            has_offset: !(*parse).limitOffset.is_null(),
            limit_opt_count: (*parse).limitOption == pg::LimitOption::LIMIT_OPTION_COUNT,
            _pad0: [0; 2],
            limit_count: (*parse).limitCount.cast(),
            limit_offset: (*parse).limitOffset.cast(),
            query_pathkeys: (*root_p).query_pathkeys.cast(),
            baserestrictinfo: (*rel_p).baserestrictinfo.cast(),
            rte_relid: (*rte_p).relid,
            _pad1: 0,
            rows: (*rel_p).rows,
            tuples: (*rel_p).tuples,
            allvisfrac: (*rel_p).allvisfrac,
            cpu_op_cost: pg::cpu_operator_cost,
            cpu_tup_cost: pg::cpu_tuple_cost,
            pages: (*rel_p).pages,
            proj_max_cols: sift_pg_base::c::limit_of(c"proj_cols", 32).max(0) as u32,
            tablespace: (*rel_p).reltablespace,
            relid: (*rel_p).relid as i32,
        }
    }
}

pub(crate) fn sift_pg_ps_order_key(
    root: &sift_abi::HostPlannerInfo,
    rel: &HostRel,
    heap: &HostRel,
    pk: &sift_abi::PgNode,
) -> Result<Option<PsOrderKey>, SiftError> {
    unsafe {
        let mut a = leaf::custom_scan::PathkeySortop::new(
            1,
            root.as_ptr().cast(),
            rel.as_ptr().cast(),
            crate::common::host_arg(ptr::from_ref(pk)),
        );
        pg_try(|eb| a.call(eb))?;
        if !a.flag0 {
            return Ok(None);
        }
        let nu = node_view(a.arg0.cast::<sift_abi::PgNode>().as_ref(), true);
        if nu.kind != 1 || nu.varno != a.index0 || nu.levels_up != 0 || nu.attno <= 0 {
            return Ok(None);
        }
        let mut rm = leaf::primitives::RelationGetDescr::new(heap.as_ptr().cast());
        pg_try(|eb| rm.call(eb))?;
        let mut at = leaf::primitives::TupleDescAttr::new(9, nu.attno, rm.arg1.cast());
        pg_try(|eb| at.call(eb))?;
        let mut bf = leaf::primitives::DefaultBtreeOpfamily::new(7, nu.type_id, true);
        pg_try(|eb| bf.call(eb))?;
        Ok(Some(PsOrderKey {
            att: nu.attno as i16,
            ty: nu.type_id,
            coll: a.oid0,
            sortop: a.oid1,
            desc: a.flag1,
            nulls_first: a.flag2,
            notnull: at.flag1,
            opf_ok: a.oid2 == bf.oid0,
        }))
    }
}

pub(crate) fn ps_pred_implied_by(
    derived: Option<&HostRel>,
    ix: Option<&sift_abi::HostIndexOptInfo>,
    ri: &sift_abi::PgNode,
) -> Result<bool, SiftError> {
    unsafe {
        let pred = if let Some(d) = derived {
            let mut r = leaf::primitives::Catalog { arg0: d.as_ptr().cast(), ..Default::default() };
            pg_try(|eb| r.call(eb))?;
            r.arg1.cast()
        } else if let Some(ix) = ix {
            let mut r = leaf::custom_scan::PlannerRtFetch {
                oid0: 7,
                flag0: true,
                arg2: ptr::from_ref(ix).cast_mut().cast(),
                ..Default::default()
            };
            pg_try(|eb| r.call(eb))?;
            r.arg0
        } else {
            ptr::null_mut()
        };
        if pred.is_null() {
            return Ok(false);
        }
        let mut rc = leaf::custom_scan::ContainVolatileFunctions::new(ptr::from_ref(ri).cast_mut().cast());
        pg_try(|eb| rc.call(eb))?;
        let mut imp = leaf::primitives::PredicateImpliedBy::new(true, rc.arg0.cast(), pred.cast());
        pg_try(|eb| imp.call(eb))?;
        Ok(imp.flag0)
    }
}

pub(crate) fn ps_collect_varattnos(
    root: &sift_abi::HostPlannerInfo,
    rel: &HostRel,
) -> Result<(*mut sift_abi::PgBitmapset, u32), SiftError> {
    unsafe {
        let mut sh = leaf::custom_scan::PlannerRtFetch::new(7, root.as_ptr().cast(), rel.as_ptr().cast());
        pg_try(|eb| sh.call(eb))?;
        let relid = sh.index0 as u32;
        let mut p0 = leaf::primitives::PullVarattnos::new(relid, ptr::null_mut(), sh.arg2.cast());
        pg_try(|eb| p0.call(eb))?;
        let mut need = p0.arg0;
        for clause in sift_pg_base::pg::ast::list_iter_ptr::<c_void>(sh.arg3.cast()) {
            let mut rc = leaf::custom_scan::ContainVolatileFunctions::new(clause);
            pg_try(|eb| rc.call(eb))?;
            let mut pv = leaf::primitives::PullVarattnos::new(relid, need, rc.arg0.cast());
            pg_try(|eb| pv.call(eb))?;
            need = pv.arg0;
        }
        Ok((need.cast(), sh.oid0))
    }
}

pub(crate) fn ps_expr_type_check(expr: &sift_abi::PgNode, check_placeholder: bool) -> Result<Option<u32>, SiftError> {
    unsafe {
        let mut et = leaf::primitives::ExprType::new(3, crate::common::host_arg(ptr::from_ref(expr)));
        pg_try(|eb| et.call(eb))?;
        if check_placeholder {
            let mut pok = true;
            pg_try(|eb| leaf::pg_placeholder_datum(et.oid0, false, &mut pok, eb).0)?;
            if !pok {
                return Ok(None);
            }
        }
        Ok(Some(et.oid0))
    }
}

pub(crate) fn ps_op_strategy(opno: u32) -> Result<Option<(c_int, c_int)>, SiftError> {
    unsafe {
        let mut a = leaf::primitives::OpStrategies { oid1: opno, ..Default::default() };
        pg_try(|eb| a.call(eb))?;
        let Some(strat) = (0..pg_list_len(a.arg0.cast::<sift_abi::PgList>().as_ref()))
            .map(|i| pg_list_nth_int(a.arg0.cast::<sift_abi::PgList>().as_ref(), i))
            .find(|s| (1..=5).contains(s))
        else {
            return Ok(None);
        };
        let mut oc = leaf::primitives::GetOpcode::new(9, opno);
        pg_try(|eb| oc.call(eb))?;
        Ok(Some((strat, oc.oid0 as c_int)))
    }
}
