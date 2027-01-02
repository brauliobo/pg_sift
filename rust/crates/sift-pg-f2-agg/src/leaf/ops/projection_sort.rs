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
        let a = leaf::custom_scan::LimitOr::new(
            root.as_ptr().cast(),
            rel.as_ptr().cast(),
            rte.map_or(ptr::null_mut(), |r| ptr::from_ref(r).cast_mut()).cast(),
        )
        .query();
        CPgSortShape {
            base_ok: a.oid4 != 0,
            has_pkeys: a.flag0,
            pkeys_eq_sort: a.flag1,
            has_limit: a.flag2,
            has_offset: a.flag3,
            limit_opt_count: a.flag4,
            _pad0: [0; 2],
            limit_count: a.arg0.cast(),
            limit_offset: a.arg1,
            query_pathkeys: a.arg2,
            baserestrictinfo: a.arg3.cast(),
            rte_relid: a.oid0,
            _pad1: 0,
            rows: a.cost0,
            tuples: a.cost1,
            allvisfrac: a.cost2,
            cpu_op_cost: a.cost3,
            cpu_tup_cost: ptr::read_unaligned(core::ptr::with_exposed_provenance::<f64>(a.value0 as usize)),
            pages: a.oid1,
            proj_max_cols: a.oid2,
            tablespace: a.oid3,
            relid: a.index0,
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
