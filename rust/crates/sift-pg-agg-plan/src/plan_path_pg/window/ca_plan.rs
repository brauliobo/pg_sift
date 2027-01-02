use crate::plan::host::pg::try_pg;
use crate::plan::host::snapshot::plan_methods;
use crate::plan::node::ca::{AppendOp, CustomOp, Join, Ordering, Plan as CaPlan, Statement};
use core::ffi::c_int;
use core::ptr;
use sift_host::SiftError;
use sift_pg_agg_abi::agg::CSiftAggSpec;
use sift_pg_agg_abi::fuse_scope::CSiftAggFuseArm;
use sift_pg_base::guard::opt_cstr_bytes;
use sift_pg_base::pg::borrow::{PgListRef, PgOidList, PgRef, PgRefOpt};
use sift_pg_sys as lay;
use sift_pg_sys::pg::{self as sys, NodeTag};

#[inline]
pub(crate) fn custom_name_eq(cs: &sys::CustomScan, expected: &[u8]) -> bool {
    // SAFETY: `cs.methods` and `CustomName` are static C strings when non-null.
    unsafe {
        !cs.methods.is_null()
            && !(*cs.methods).CustomName.is_null()
            && opt_cstr_bytes((*cs.methods).CustomName) == expected
    }
}

#[inline]
pub(crate) fn is_two_level_scan(cs: &sys::CustomScan) -> bool {
    custom_name_eq(cs, b"Sift Two-Level Aggregate")
}

fn plan_kind(tag: i32) -> u32 {
    let l = lay::pg_layout();
    if tag == NodeTag::T_Result.0 as i32 {
        1
    } else if tag == NodeTag::T_HashJoin.0 as i32 {
        2
    } else if tag == NodeTag::T_MergeJoin.0 as i32 {
        3
    } else if tag == NodeTag::T_NestLoop.0 as i32 {
        4
    } else if tag == NodeTag::T_IndexScan.0 as i32
        || tag == NodeTag::T_IndexOnlyScan.0 as i32
        || tag == NodeTag::T_BitmapIndexScan.0 as i32
        || tag == NodeTag::T_BitmapHeapScan.0 as i32
        || tag == NodeTag::T_TidScan.0 as i32
        || tag == l.t_tidrangescan
        || tag == NodeTag::T_SeqScan.0 as i32
        || tag == NodeTag::T_FunctionScan.0 as i32
        || tag == NodeTag::T_ValuesScan.0 as i32
    {
        5
    } else if tag == l.t_bitmapand || tag == l.t_bitmapor {
        6
    } else if tag == NodeTag::T_Limit.0 as i32 {
        7
    } else if tag == l.t_windowagg
        || tag == NodeTag::T_Sort.0 as i32
        || tag == NodeTag::T_IncrementalSort.0 as i32
        || tag == NodeTag::T_Unique.0 as i32
        || tag == l.t_gathermerge
        || tag == NodeTag::T_Hash.0 as i32
        || tag == l.t_memoize
    {
        8
    } else if tag == NodeTag::T_Agg.0 as i32 {
        9
    } else if tag == NodeTag::T_Group.0 as i32 || tag == NodeTag::T_SetOp.0 as i32 || tag == l.t_recursiveunion {
        10
    } else if tag == NodeTag::T_SubqueryScan.0 as i32 {
        11
    } else if tag == NodeTag::T_CteScan.0 as i32 {
        12
    } else if tag == NodeTag::T_Append.0 as i32 {
        13
    } else if tag == NodeTag::T_MergeAppend.0 as i32 {
        14
    } else if tag == NodeTag::T_CustomScan.0 as i32 {
        15
    } else if tag == l.t_material {
        16
    } else if tag == NodeTag::T_Gather.0 as i32 || tag == l.t_namedtuplestorescan || tag == l.t_worktablescan {
        17
    } else if tag == NodeTag::T_TableFuncScan.0 as i32 || tag == NodeTag::T_SampleScan.0 as i32 {
        18
    } else {
        0
    }
}

pub(crate) fn inspect_plan(a: &mut CaPlan) -> Result<(), SiftError> {
    let stmt = a.external_params.cast::<sys::PlannedStmt>();
    let plan = a.plan.cast::<sys::Plan>();
    let l = lay::pg_layout();
    try_pg(|| {
        // SAFETY: `plan` is a live PostgreSQL `Plan` node and `stmt` is null or a live `PlannedStmt`.
        unsafe {
            let p = &*plan;
            let tag = p.type_;
            let tag_i = tag.0 as i32;
            a.plan = ptr::null_mut();
            a.external_params = p.extParam.cast();
            a.left = p.lefttree.cast();
            a.right = p.righttree.cast();
            a.targets = p.targetlist.cast();
            a.quals = p.qual.cast();
            a.init_plans = p.initPlan.cast();
            a.pruning_or_params = if matches!(tag, NodeTag::T_Append | NodeTag::T_MergeAppend) {
                lay::version::append_part_prune(stmt, plan).cast()
            } else {
                p.allParam.cast()
            };
            a.index0 = tag_i;
            a.has_external_params = !p.extParam.is_null();
            a.quiet_targets = crate::ile::safety::agg_node_quiet(p.targetlist.cast());
            a.has_pruning = match tag {
                NodeTag::T_Append => lay::version::append_has_part_prune(plan.cast()),
                NodeTag::T_MergeAppend => lay::version::merge_append_has_part_prune(plan.cast()),
                _ => false,
            };
            a.sort_or_gather = matches!(tag, NodeTag::T_Sort | NodeTag::T_IncrementalSort | NodeTag::T_Gather)
                || tag_i == l.t_gathermerge;
        }
    })
}

pub(crate) fn inspect_join(a: &mut Join) -> Result<(), SiftError> {
    let plan = a.plan.cast::<sys::Plan>();
    let agg_methods = plan_methods().scan.cast::<sys::CustomScanMethods>();
    let l = lay::pg_layout();
    try_pg(|| {
        // SAFETY: `plan` is a live PostgreSQL `Plan` subclass discriminated by `type_`.
        unsafe {
            let tag = (*plan).type_;
            let tag_i = tag.0 as i32;
            let is_win = tag_i == l.t_windowagg;
            let is_mem = tag_i == l.t_memoize;
            let is_tidr = tag_i == l.t_tidrangescan;
            *a = Join { kind: plan_kind(tag_i), ..Default::default() };
            a.scan_rel = if is_tidr
                || matches!(
                    tag,
                    NodeTag::T_IndexScan
                        | NodeTag::T_IndexOnlyScan
                        | NodeTag::T_BitmapIndexScan
                        | NodeTag::T_BitmapHeapScan
                        | NodeTag::T_TidScan
                        | NodeTag::T_SeqScan
                        | NodeTag::T_CustomScan
                ) {
                (*plan.cast::<sys::Scan>()).scanrelid
            } else {
                0
            };
            if is_tidr {
                a.expressions = lay::pg_tid_range_scan_quals(plan.cast()).cast();
            } else if is_win {
                let start = lay::pg_window_agg_start(plan.cast());
                let end = lay::pg_window_agg_end(plan.cast());
                let rc = lay::pg_window_agg_run_cond(plan.cast());
                a.expressions = start.cast();
                a.secondary = end.cast();
                a.keys = rc.cast();
                a.subtype = 2;
                a.requires_check = crate::ile::safety::agg_window_frame_raises(
                    lay::pg_window_agg_frame_opts(plan.cast()),
                    PgRef::from_raw(start),
                    PgRef::from_raw(end),
                ) || lay::pg_window_agg_start_in_range(plan.cast()) != 0
                    || lay::pg_window_agg_end_in_range(plan.cast()) != 0;
                a.volatile =
                    !crate::ile::safety::agg_node_quiet(rc.cast()) || crate::ile::safety::agg_node_has_param(rc.cast());
            } else if is_mem {
                a.expressions = lay::pg_memoize_param_exprs(plan.cast()).cast();
                a.secondary = lay::pg_memoize_hash_ops(plan.cast()).cast();
                a.subtype = 4;
                a.option = lay::pg_memoize_num_keys(plan.cast());
            } else if tag_i == l.t_bitmapand {
                a.chain_or_operators = lay::pg_bitmap_and_plans(plan.cast()).cast();
            } else if tag_i == l.t_bitmapor {
                a.chain_or_operators = lay::pg_bitmap_or_plans(plan.cast()).cast();
            } else {
                match tag {
                    NodeTag::T_Result => a.expressions = (*plan.cast::<sys::Result>()).resconstantqual.cast(),
                    NodeTag::T_HashJoin | NodeTag::T_MergeJoin | NodeTag::T_NestLoop => {
                        let j = &*plan.cast::<sys::Join>();
                        a.expressions = j.joinqual.cast();
                        a.option = j.jointype.0 as i32;
                        if tag == NodeTag::T_HashJoin {
                            let hj = &*plan.cast::<sys::HashJoin>();
                            a.secondary = hj.hashclauses.cast();
                            a.keys = hj.hashkeys.cast();
                        } else if tag == NodeTag::T_MergeJoin {
                            a.secondary = (*plan.cast::<sys::MergeJoin>()).mergeclauses.cast();
                        } else {
                            a.secondary = (*plan.cast::<sys::NestLoop>()).nestParams.cast();
                        }
                    }
                    NodeTag::T_IndexScan | NodeTag::T_IndexOnlyScan | NodeTag::T_BitmapIndexScan => {
                        if tag == NodeTag::T_IndexScan {
                            let ix = &*plan.cast::<sys::IndexScan>();
                            (a.expressions, a.secondary, a.keys, a.ordering, a.chain_or_operators, a.index_id) = (
                                ix.indexqual.cast(),
                                ix.indexqualorig.cast(),
                                ix.indexorderby.cast(),
                                ix.indexorderbyorig.cast(),
                                ix.indexorderbyops.cast(),
                                ix.indexid,
                            );
                        } else if tag == NodeTag::T_IndexOnlyScan {
                            let ix = &*plan.cast::<sys::IndexOnlyScan>();
                            (a.expressions, a.secondary, a.keys, a.ordering, a.index_id) = (
                                ix.indexqual.cast(),
                                ix.recheckqual.cast(),
                                ix.indexorderby.cast(),
                                ix.indextlist.cast(),
                                ix.indexid,
                            );
                        } else {
                            let bx = &*plan.cast::<sys::BitmapIndexScan>();
                            (a.expressions, a.secondary, a.index_id) =
                                (bx.indexqual.cast(), bx.indexqualorig.cast(), bx.indexid);
                        }
                    }
                    NodeTag::T_BitmapHeapScan => {
                        a.expressions = (*plan.cast::<sys::BitmapHeapScan>()).bitmapqualorig.cast();
                    }
                    NodeTag::T_TidScan => a.expressions = (*plan.cast::<sys::TidScan>()).tidquals.cast(),
                    NodeTag::T_FunctionScan => a.expressions = (*plan.cast::<sys::FunctionScan>()).functions.cast(),
                    NodeTag::T_ValuesScan => a.expressions = (*plan.cast::<sys::ValuesScan>()).values_lists.cast(),
                    NodeTag::T_Hash => {
                        a.expressions = (*plan.cast::<sys::Hash>()).hashkeys.cast();
                        a.subtype = 1;
                    }
                    NodeTag::T_Sort => a.subtype = 3,
                    NodeTag::T_TableFuncScan => a.expressions = (*plan.cast::<sys::TableFuncScan>()).tablefunc.cast(),
                    NodeTag::T_SampleScan => a.expressions = (*plan.cast::<sys::SampleScan>()).tablesample.cast(),
                    NodeTag::T_Limit => {
                        let lim = &*plan.cast::<sys::Limit>();
                        a.expressions = lim.limitCount.cast();
                        a.secondary = lim.limitOffset.cast();
                        a.option = lim.limitOption.0 as i32;
                        a.requires_check = (!lim.limitCount.is_null()
                            && !crate::ile::bounds::agg_int_const_in(
                                PgRef::from_raw(lim.limitCount),
                                0,
                                i64::MAX,
                                true,
                            ))
                            || (!lim.limitOffset.is_null()
                                && !crate::ile::bounds::agg_int_const_in(
                                    PgRef::from_raw(lim.limitOffset),
                                    0,
                                    i64::MAX,
                                    true,
                                ));
                    }
                    NodeTag::T_Agg => a.chain_or_operators = (*plan.cast::<sys::Agg>()).chain.cast(),
                    NodeTag::T_SubqueryScan => {
                        a.chain_or_operators = (*plan.cast::<sys::SubqueryScan>()).subplan.cast();
                    }
                    NodeTag::T_CteScan => a.option = (*plan.cast::<sys::CteScan>()).ctePlanId,
                    NodeTag::T_Append => a.chain_or_operators = (*plan.cast::<sys::Append>()).appendplans.cast(),
                    NodeTag::T_MergeAppend => {
                        a.chain_or_operators = (*plan.cast::<sys::MergeAppend>()).mergeplans.cast();
                    }
                    NodeTag::T_CustomScan => {
                        let cs = &*plan.cast::<sys::CustomScan>();
                        a.expressions = cs.custom_exprs.cast();
                        a.secondary = cs.custom_private.cast();
                        a.keys = cs.custom_scan_tlist.cast();
                        a.chain_or_operators = cs.custom_plans.cast();
                        a.index0 = i32::from(custom_name_eq(cs, b"Sift Scope Union Semi-Probe"));
                        a.requires_check = crate::plan::pb::misc_plan::sift_has_agg_spec(PgRef::from_raw(plan.cast()));
                        a.volatile =
                            crate::ile::util::sift_agg_packed_has_volatile(PgRef::from_raw(cs.custom_private.cast()));
                        a.aggregate = ptr::eq(cs.methods, agg_methods);
                        a.two_level = is_two_level_scan(cs);
                        a.first = custom_name_eq(cs, b"Sift Distinct On");
                    }
                    _ => {}
                }
            }
        }
    })
}

pub(crate) fn inspect_ordering(a: &mut Ordering) -> Result<(), SiftError> {
    let plan = a.plan.cast::<sys::Plan>();
    let l = lay::pg_layout();
    a.plan = ptr::null_mut();
    a.collations = ptr::null_mut();
    // SAFETY: `plan` is a live PostgreSQL `Plan` node discriminated by `type_`.
    unsafe {
        let tag = (*plan).type_;
        let tag_i = tag.0 as i32;
        macro_rules! ord_cols {
            ($ty:ty, $c:ident, $o:ident, $n:ident) => {{
                let k = &*plan.cast::<$ty>();
                (k.$c, k.$o, k.$n)
            }};
        }
        let (cols, ops, count) = if tag_i == l.t_gathermerge {
            (
                lay::pg_gather_merge_cols(plan.cast()),
                lay::pg_gather_merge_ops(plan.cast()),
                lay::pg_gather_merge_num(plan.cast()),
            )
        } else if tag_i == l.t_recursiveunion {
            (
                lay::pg_rec_union_cols(plan.cast()),
                lay::pg_rec_union_ops(plan.cast()),
                lay::pg_rec_union_num(plan.cast()),
            )
        } else if tag_i == l.t_windowagg {
            if a.ordering {
                (
                    lay::pg_window_agg_ord_cols(plan.cast()),
                    lay::pg_window_agg_ord_ops(plan.cast()),
                    lay::pg_window_agg_ord_num(plan.cast()),
                )
            } else {
                (
                    lay::pg_window_agg_part_cols(plan.cast()),
                    lay::pg_window_agg_part_ops(plan.cast()),
                    lay::pg_window_agg_part_num(plan.cast()),
                )
            }
        } else {
            match tag {
                NodeTag::T_Sort | NodeTag::T_IncrementalSort => {
                    ord_cols!(sys::Sort, sortColIdx, sortOperators, numCols)
                }
                NodeTag::T_Unique => {
                    let k = &*plan.cast::<sys::Unique>();
                    a.collations = k.uniqCollations.cast();
                    (k.uniqColIdx, k.uniqOperators, k.numCols)
                }
                NodeTag::T_MergeAppend => ord_cols!(sys::MergeAppend, sortColIdx, sortOperators, numCols),
                NodeTag::T_Agg => ord_cols!(sys::Agg, grpColIdx, grpOperators, numCols),
                NodeTag::T_Group => ord_cols!(sys::Group, grpColIdx, grpOperators, numCols),
                NodeTag::T_Limit => ord_cols!(sys::Limit, uniqColIdx, uniqOperators, uniqNumCols),
                NodeTag::T_SetOp => {
                    let k = plan.cast::<sys::SetOp>();
                    (lay::version::setop_col_idx(k), lay::version::setop_operators(k), (*k).numCols)
                }
                _ => (ptr::null_mut(), ptr::null_mut(), 0),
            }
        };
        a.columns = cols.cast();
        a.operators = ops.cast();
        a.count = count;
    }
    Ok(())
}

pub(crate) fn target_info(child: PgRef<'_, sys::Plan>, att: i32) -> Result<(bool, u32), SiftError> {
    try_pg(|| {
        // SAFETY: `child` is a live `Plan` node and `get_tle_by_resno`/`exprType` are guarded by `try_pg`.
        unsafe {
            let tle = sys::get_tle_by_resno((*child.as_ptr()).targetlist, att as sys::AttrNumber);
            if tle.is_null() { (false, 0) } else { (true, sys::exprType((*tle).expr.cast())) }
        }
    })
}

pub(crate) fn inspect_statement(a: &mut Statement) -> Result<(), SiftError> {
    let pl = a.statement.cast::<sys::PlannedStmt>();
    let subplan = a.subplan.cast::<sys::SubPlan>();
    let relno = a.relation;
    try_pg(|| {
        // SAFETY: `pl` and `subplan` are null or live PostgreSQL nodes.
        unsafe {
            let rte = if relno > 0 && !pl.is_null() {
                PgListRef::<sys::RangeTblEntry>::from_raw((*pl).rtable).get((relno - 1) as usize)
            } else {
                None
            };
            let sp = if relno == 0 && !subplan.is_null() { Some(&*subplan) } else { None };
            a.statement = ptr::null_mut();
            a.subplan = ptr::null_mut();
            a.subplans = if pl.is_null() { ptr::null_mut() } else { (*pl).subplans.cast() };
            a.append_relations = if pl.is_null() { ptr::null_mut() } else { (*pl).appendRelations.cast() };
            a.args = sp.map_or(ptr::null_mut(), |s| s.args.cast());
            a.test = sp.map_or(ptr::null_mut(), |s| s.testexpr.cast());
            a.arg6 = if pl.is_null() { ptr::null_mut() } else { (*pl).planTree.cast() };
            a.id = sp.map_or(0, |s| s.plan_id);
            a.requires_check = if let Some(entry) = rte {
                let raw = &*entry.as_ptr();
                crate::ile::safety::agg_rte_raises_itself(Some(entry))
                    || raw.relkind == sys::RELKIND_FOREIGN_TABLE
                    || (raw.inh && sys::has_subclass(raw.relid))
            } else if let Some(s) = sp {
                matches!(
                    s.subLinkType,
                    sys::SubLinkType::CTE_SUBLINK
                        | sys::SubLinkType::EXISTS_SUBLINK
                        | sys::SubLinkType::ANY_SUBLINK
                        | sys::SubLinkType(1)
                )
            } else {
                false
            };
            a.hashed = sp.is_some_and(|s| s.useHashTable);
        }
    })
}

fn with_unpacked_spec<R>(pl: PgListRef<'_, sys::Node>, f: impl FnOnce(&CSiftAggSpec) -> R) -> Result<R, SiftError> {
    let spec = crate::ile::host_spec::unpack_spec(pl, None)?;
    // SAFETY: `unpack_spec` returns a live `CSiftAggSpec` allocated in CurrentMemoryContext.
    let res = f(unsafe { &*spec.as_ptr() });
    try_pg(|| {
        // SAFETY: `spec` is owned by this call and no longer referenced after `f` returns.
        unsafe {
            let p = spec.as_ptr();
            if !(*p).ext.is_null() {
                sys::pfree((*p).ext.cast());
            }
            if !(*p).route.is_null() {
                crate::plan::scope::route_cache::sift_agg_scope_route_free((*p).route.cast());
            }
            sys::pfree(p.cast());
        }
    })?;
    Ok(res)
}

pub(crate) fn append_op(op: AppendOp<'_>) -> Result<(bool, bool, bool, u32), SiftError> {
    match op {
        AppendOp::FuseArm(estate, plan) => try_pg(|| {
            // SAFETY: `estate` is a live `EState` and `reg.arms` is a live PG `List` of `CSiftAggFuseArm`.
            unsafe {
                let reg = crate::plan::fuse::scope::sift_agg_fuse_reg(estate);
                let mut found = false;
                let mut mask = 0u32;
                if !reg.is_null() {
                    let arms = PgListRef::<CSiftAggFuseArm>::from_raw((*reg).arms.cast());
                    for arm in arms.iter().flatten() {
                        let ar = &*arm.as_ptr();
                        let owner = ar.owner.cast::<sys::PlanState>();
                        if !owner.is_null() && ptr::eq((*owner).plan, plan.as_ptr()) {
                            found = true;
                            mask = u32::from(ar.raise_mask);
                        }
                    }
                }
                (false, true, found, mask)
            }
        }),
        AppendOp::SpecMayRaise(pl, mask) => with_unpacked_spec(pl, |spec| {
            let mut skip = false;
            let bad = crate::plan::fuse::api::sift_agg_fuse_spec_may_raise(Some(spec), mask as u8, Some(&mut skip));
            (bad, skip, false, 0)
        }),
        AppendOp::ProbeSpecMayRaise(pl, fact) => with_unpacked_spec(pl, |spec| {
            let bad = crate::plan::fuse::api::sift_agg_fuse_probe_spec_may_raise(Some(spec), Some(fact));
            (bad, false, true, 0)
        }),
    }
}

pub(crate) fn register_dim(
    root: PgRef<'_, sys::PlannerInfo>,
    dim: PgRef<'_, sys::RelOptInfo>,
    plan: PgRef<'_, sys::Plan>,
) -> Result<(), SiftError> {
    try_pg(|| {
        // SAFETY: `root`, `dim`, and `plan` are live PostgreSQL planner objects.
        unsafe {
            let r = root.as_ptr();
            let mut dim_p = dim.as_ptr();
            let orig = (*dim_p).relid;
            let mut rti = orig;
            if orig == 0
                || (*r).simple_rel_array.is_null()
                || (*r).simple_rte_array.is_null()
                || (orig as i32) >= (*r).simple_rel_array_size
                || (*dim_p).rtekind != sys::RTEKind::RTE_SUBQUERY
            {
                return;
            }
            let sl = *(*r).simple_rel_array.add(orig as usize);
            if !sl.is_null() && ptr::eq((*sl).subroot, (*dim_p).subroot) {
                return;
            }
            let mut rte = *(*r).simple_rte_array.add(rti as usize);
            if !sl.is_null() {
                let sc = plan.as_ptr().cast::<sys::SubqueryScan>();
                let reg = sys::palloc0(size_of::<sys::RelOptInfo>()).cast::<sys::RelOptInfo>();
                rte = sys::copyObjectImpl(rte.cast()).cast();
                (*rte).subquery = ptr::null_mut();
                sys::expand_planner_arrays(r, 1);
                (*(*r).parse).rtable = sys::lappend((*(*r).parse).rtable, rte.cast());
                rti = (*(*(*r).parse).rtable).length as sys::Index;
                *(*r).simple_rte_array.add(rti as usize) = rte;
                (*sc).scan.scanrelid = rti;
                (*sc).scan.plan.targetlist = sys::copyObjectImpl((*sc).scan.plan.targetlist.cast()).cast();
                sys::ChangeVarNodes((*sc).scan.plan.targetlist.cast(), orig as c_int, rti as c_int, 0);
                (*sc).scan.plan.qual = sys::copyObjectImpl((*sc).scan.plan.qual.cast()).cast();
                sys::ChangeVarNodes((*sc).scan.plan.qual.cast(), orig as c_int, rti as c_int, 0);
                ptr::write(reg, *dim_p);
                (*reg).relid = rti;
                (*reg).relids = sys::bms_make_singleton(rti as c_int);
                dim_p = reg;
            }
            *(*r).simple_rel_array.add(rti as usize) = dim_p;
            let processed = PgListRef::<sys::TargetEntry>::from_raw((*(*dim_p).subroot).processed_tlist);
            let eref = (*rte).eref;
            for te in processed.iter().flatten() {
                let te_ref = &*te.as_ptr();
                let cur_len = if (*eref).colnames.is_null() { 0 } else { (*(*eref).colnames).length };
                if !te_ref.resjunk && i32::from(te_ref.resno) > cur_len {
                    (*eref).colnames = sys::lappend((*eref).colnames, sys::makeString(te_ref.resname).cast());
                }
            }
        }
    })
}

pub(crate) struct AggrefArgs<'a> {
    pub star: bool,
    pub filter: Option<PgRef<'a, sys::Node>>,
    pub args: PgListRef<'a, sys::Node>,
    pub argtypes: PgOidList<'a>,
    pub order: PgListRef<'a, sys::Node>,
    pub location: i32,
    pub aggfnoid: u32,
    pub aggtype: u32,
    pub aggcollid: u32,
    pub inputcollid: u32,
}

pub(crate) fn make_aggref<'a>(a: AggrefArgs<'a>) -> Result<PgRef<'a, sys::Node>, SiftError> {
    try_pg(|| {
        // SAFETY: allocates a zeroed `Aggref` in the current PG context and initializes its fields.
        unsafe {
            let ag = sys::palloc0(size_of::<sys::Aggref>()).cast::<sys::Aggref>();
            (*ag).xpr.type_ = NodeTag::T_Aggref;
            (*ag).aggfnoid = a.aggfnoid;
            (*ag).aggtype = a.aggtype;
            (*ag).aggcollid = a.aggcollid;
            (*ag).inputcollid = a.inputcollid;
            (*ag).aggstar = a.star;
            (*ag).aggfilter = a.filter.as_ptr().cast();
            (*ag).args = a.args.as_ptr();
            (*ag).aggargtypes = a.argtypes.as_ptr();
            (*ag).aggorder = a.order.as_ptr();
            (*ag).aggkind = sys::AGGKIND_NORMAL;
            (*ag).aggsplit = sys::AggSplit(0);
            (*ag).aggno = -1;
            (*ag).aggtransno = -1;
            (*ag).location = a.location;
            PgRef::from_raw(ag.cast())
        }
    })?
    .ok_or_else(|| SiftError::invariant("missing aggref"))
}

pub(crate) fn custom_op<'a>(
    op: CustomOp<'a>,
) -> Result<(bool, Option<PgRef<'a, sys::Node>>, Option<PgRef<'a, sys::Node>>, Option<PgRef<'a, sys::Node>>), SiftError>
{
    try_pg(|| {
        // SAFETY: each `CustomOp` arm holds live PostgreSQL planner/executor nodes matching its expected tag.
        unsafe {
            match op {
                CustomOp::SetCustomPs(css, cps) => {
                    (*ptr::from_ref(css).cast_mut().cast::<sys::CustomScanState>()).custom_ps = cps.as_ptr();
                    (false, None, None, None)
                }
                CustomOp::SetScanTlist(plan, tlist) => {
                    (*plan.as_ptr().cast::<sys::CustomScan>()).custom_scan_tlist = tlist.as_ptr();
                    (false, None, None, None)
                }
                CustomOp::IsWindowPlan(plan) => {
                    let is_win = (*plan.as_ptr()).type_ == NodeTag::T_CustomScan
                        && ptr::eq(
                            (*plan.as_ptr().cast::<sys::CustomScan>()).methods,
                            (&raw const sift_pg_agg_exec::abi::pg_sys::sift_agg_window_plan_methods)
                                .cast::<sys::CustomScanMethods>(),
                        );
                    (is_win, None, None, None)
                }
                CustomOp::CopyTargetEntry(te, expr) => {
                    let copy = sys::palloc0(size_of::<sys::TargetEntry>()).cast::<sys::TargetEntry>();
                    ptr::write(copy, *te.as_ptr());
                    if let Some(e) = expr {
                        (*copy).expr = e.as_ptr().cast();
                    }
                    (false, None, PgRef::from_raw(copy.cast()), None)
                }
                CustomOp::Inspect(css) => {
                    let css_p = ptr::from_ref(css).cast::<sys::CustomScanState>();
                    let cs = (*css_p).ss.ps.plan.cast::<sys::CustomScan>();
                    let tlist = (*cs).custom_scan_tlist;
                    let rewritten =
                        crate::plan::s1::exports::sift_vn_rewrite_aggs_opts(PgRef::from_raw(tlist.cast()), true);
                    (
                        false,
                        PgRef::from_raw(rewritten.cast()),
                        PgRef::from_raw(tlist.cast()),
                        PgRef::from_raw((*css_p).custom_ps.cast()),
                    )
                }
            }
        }
    })
}

pub(crate) fn change_var<'a>(key: PgRef<'a, sys::Node>, varno: i32) -> Result<PgRef<'a, sys::Node>, SiftError> {
    try_pg(|| {
        // SAFETY: `key` is a live expression node copied and rewritten in the current PG context.
        unsafe {
            let copied = sys::copyObjectImpl(key.as_ptr().cast()).cast::<sys::Node>();
            sys::ChangeVarNodes(copied, varno as c_int, 1, 0);
            PgRef::from_raw(copied)
        }
    })?
    .ok_or_else(|| SiftError::invariant("missing rewritten var"))
}
