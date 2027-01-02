use crate::abi::pg_leaves::{c_try, check_interrupts};
use crate::abi::spec::CSiftAggSpec;
use crate::host::{sift_agg_quals_in_order, sift_mem_allocset_create};
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::HostPlannerInfo;
use sift_host::SiftError;
use sift_pg_base::abi::consts::EXEC_FLAG_EXPLAIN_ONLY;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::borrow::{PgListRef, PgOidList, PgRef, PgRefOpt, PgSet};
use sift_pg_base::pg::{PgMcxtGuard, mcxt_current};
use sift_pg_sys::pg::{
    self, ALLOCSET_SMALL_INITSIZE, ALLOCSET_SMALL_MAXSIZE, ALLOCSET_SMALL_MINSIZE, AccessShareLock, ArrayType, BOOLOID,
    BTEqualStrategyNumber, EXEC_FLAG_EXPLAIN_GENERIC, Expr, ExprState, FmgrInfo, HTEqualStrategyNumber, InvalidOid,
    List, NoLock, Node, NodeTag, Oid, Param, ParamKind, PartitionDesc, PartitionKey, PartitionPruneContext,
    PartitionPruneInfo, PartitionPruneStep, PartitionPruneStepOp, PartitionStrategy, PartitionedRelPruneInfo, Path,
    PlanState, PlannerInfo, RangeTblEntry, RelOptInfo, RelabelType, ScalarArrayOpExpr,
};

pub(super) struct PruneUnit<'a> {
    pub(super) initial: bool,
    pub(super) plan: Option<PgRef<'a, PartitionPruneInfo>>,
    pub(super) rels: PgOidList<'a>,
    pub(super) array: Option<PgRef<'a, Expr>>,
}

struct PruneLevel {
    pi: *const PartitionedRelPruneInfo,
    key: PartitionKey,
    desc: PartitionDesc,
    steps: *mut List,
    cx: Option<PartitionPruneContext>,
    reinit_exprs: bool,
}

/// Tree walker: `ctx` is null for `uses_elem_param`, non-null for `exec_value_w`.
unsafe extern "C-unwind" fn param_walk(n: *mut Node, ctx: *mut c_void) -> bool {
    if n.is_null() {
        return false;
    }
    // SAFETY: PostgreSQL `expression_tree_walker_impl` passes a valid `Node` pointer.
    unsafe {
        let tag = (*n).type_;
        let hit = if ctx.is_null() {
            tag == NodeTag::T_Param
                && (*n.cast::<Param>()).paramkind == ParamKind::PARAM_EXTERN
                && (*n.cast::<Param>()).paramid == 0
        } else {
            (tag == NodeTag::T_Param && (*n.cast::<Param>()).paramkind == ParamKind::PARAM_EXEC)
                || tag == NodeTag::T_SubPlan
        };
        hit || pg::expression_tree_walker_impl(n, Some(param_walk), ctx)
    }
}

unsafe extern "C-unwind" fn elem_as_const(n: *mut Node, ctx: *mut c_void) -> *mut Node {
    if n.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: PostgreSQL `expression_tree_mutator_impl` passes valid `Node` and `Const` pointers.
    unsafe {
        if (*n).type_ == NodeTag::T_Param
            && (*n.cast::<Param>()).paramkind == ParamKind::PARAM_EXTERN
            && (*n.cast::<Param>()).paramid == 0
        {
            ctx.cast()
        } else {
            pg::expression_tree_mutator_impl(n, Some(elem_as_const), ctx)
        }
    }
}

pub(super) fn prune_paths<'a>(
    root: PgRef<'a, PlannerInfo>,
    parent: PgRef<'a, RelOptInfo>,
    leaves: PgListRef<'_, c_void>,
) -> Result<Option<(PgListRef<'a, c_void>, PgListRef<'a, c_void>, PgListRef<'a, c_void>)>, SiftError> {
    // SAFETY: `root`, `parent`, and `leaves` are live PostgreSQL planner pointers.
    unsafe {
        c_try(|| {
            let quals = pg::extract_actual_clauses((*parent.as_ptr()).baserestrictinfo, false);
            if !pg::enable_partition_pruning || quals.is_null() {
                return None;
            }
            let mut subpaths = ptr::null_mut();
            for leaf in leaves.iter().flatten() {
                let path = pg::palloc0(size_of::<Path>()).cast::<Path>();
                (*path).type_ = NodeTag::T_Path;
                (*path).parent = leaf.as_ptr().cast();
                subpaths = pg::lappend(subpaths, path.cast());
            }
            let ordered =
                sift_agg_quals_in_order(Some(root), PgListRef::from_raw((*parent.as_ptr()).baserestrictinfo.cast()))
                    .map_or(ptr::null_mut(), |p| p.as_ptr().cast());
            Some((
                PgListRef::from_raw(quals.cast()),
                PgListRef::from_raw(subpaths.cast()),
                PgListRef::from_raw(ordered),
            ))
        })
    }
}

pub(super) fn plan_prune_unit<'a>(
    root: PgRef<'a, PlannerInfo>,
    parent: PgRef<'_, RelOptInfo>,
    subpaths: PgListRef<'_, c_void>,
    quals: PgListRef<'_, c_void>,
) -> Result<PruneUnit<'a>, SiftError> {
    // SAFETY: `root`, `parent`, `subpaths`, and `quals` are live PostgreSQL planner pointers.
    unsafe {
        c_try(|| {
            let root_p = root.as_ptr();
            let parent_p = parent.as_ptr();
            let mut array: *mut Expr = ptr::null_mut();
            let mut q_list: *mut List = ptr::null_mut();
            let part_key_eq = |e: *mut Node, opno: Oid, collid: Oid| -> bool {
                let rels = opt_slice((*root_p).simple_rel_array, (*root_p).simple_rel_array_size.max(0) as usize);
                for &rel in rels.iter().skip(1) {
                    if rel.is_null()
                        || (*rel).part_scheme.is_null()
                        || (rel != parent_p && !pg::bms_equal((*rel).top_parent_relids, (*parent_p).relids))
                    {
                        continue;
                    }
                    let mut x = if rel == parent_p {
                        e
                    } else {
                        pg::adjust_appendrel_attrs_multilevel(root_p, e, rel, parent_p)
                    };
                    if !x.is_null() && (*x).type_ == NodeTag::T_RelabelType {
                        x = (*x.cast::<RelabelType>()).arg.cast();
                    }
                    let scheme = &*(*rel).part_scheme;
                    let eq_strat = if scheme.strategy == PartitionStrategy::PARTITION_STRATEGY_HASH.0 as c_char {
                        HTEqualStrategyNumber
                    } else {
                        BTEqualStrategyNumber
                    };
                    let natts = scheme.partnatts.max(0) as usize;
                    let (colls, exprs, opfams) = (
                        opt_slice(scheme.partcollation, natts),
                        opt_slice((*rel).partexprs, natts),
                        opt_slice(scheme.partopfamily, natts),
                    );
                    for idx in 0..natts {
                        let pcoll = colls[idx];
                        if pg::list_member(exprs[idx], x.cast())
                            && (pcoll == InvalidOid || pcoll == collid)
                            && pg::get_op_opfamily_strategy(opno, opfams[idx]) == eq_strat
                        {
                            return true;
                        }
                    }
                }
                false
            };
            for cl_ref in quals.iter().flatten() {
                let mut cl: *mut Expr = cl_ref.as_ptr().cast();
                let sa = if (*cl.cast::<Node>()).type_ == NodeTag::T_ScalarArrayOpExpr {
                    cl.cast::<ScalarArrayOpExpr>()
                } else {
                    ptr::null()
                };
                let sa_args =
                    if sa.is_null() { PgListRef::NIL } else { PgListRef::<c_void>::from_raw((*sa).args.cast()) };
                let arr: *mut Expr = sa_args.get(1).map_or(ptr::null_mut(), |p| p.as_ptr().cast());
                let lhs: *mut Node = sa_args.get(0).map_or(ptr::null_mut(), |p| p.as_ptr().cast());
                if array.is_null()
                    && !arr.is_null()
                    && (*sa).useOr
                    && (*arr.cast::<Node>()).type_ != NodeTag::T_Const
                    && (*arr.cast::<Node>()).type_ != NodeTag::T_ArrayExpr
                    && !pg::contain_var_clause(arr.cast())
                    && !pg::contain_volatile_functions(arr.cast())
                    && !param_walk(arr.cast(), ptr::dangling_mut::<u8>().cast())
                    && part_key_eq(lhs, (*sa).opno, (*sa).inputcollid)
                {
                    let p = pg::palloc0(size_of::<Param>()).cast::<Param>();
                    (*p).xpr.type_ = NodeTag::T_Param;
                    (*p).paramkind = ParamKind::PARAM_EXTERN;
                    (*p).paramid = 0;
                    (*p).paramtype = pg::get_element_type(pg::getBaseType(pg::exprType(arr.cast())));
                    (*p).paramtypmod = -1;
                    (*p).paramcollid = pg::exprCollation(arr.cast());
                    (*p).location = -1;
                    array = arr;
                    cl = pg::make_opclause(
                        (*sa).opno,
                        BOOLOID,
                        false,
                        lhs.cast(),
                        p.cast(),
                        InvalidOid,
                        (*sa).inputcollid,
                    );
                }
                q_list = pg::lappend(q_list, cl.cast());
            }
            let prune =
                sift_pg_sys::version::make_partition_pruneinfo(root_p, parent_p, subpaths.as_ptr().cast(), q_list);
            if prune.is_null() {
                return PruneUnit { initial: false, plan: None, rels: PgOidList::NIL, array: None };
            }
            let mut rels = ptr::null_mut();
            let mut used = false;
            let mut has_initial = false;
            for grp in PgListRef::<List>::from_raw((*prune).prune_infos.cast()).iter().flatten() {
                for pi_ref in PgListRef::<PartitionedRelPruneInfo>::from_raw(grp.as_ptr().cast()).iter().flatten() {
                    let pi = pi_ref.as_ptr();
                    pg::fix_opfuncids((*pi).initial_pruning_steps.cast());
                    let rti = (*pi).rtindex;
                    let rte: *mut RangeTblEntry =
                        opt_slice((*root_p).simple_rte_array, (*root_p).simple_rel_array_size.max(0) as usize)
                            .get(rti as usize)
                            .copied()
                            .unwrap_or_else(|| {
                                PgListRef::<RangeTblEntry>::from_raw((*(*root_p).parse).rtable.cast())
                                    .get((rti - 1) as usize)
                                    .map_or(ptr::null_mut(), PgRef::as_ptr)
                            });
                    rels = pg::lappend_oid(rels, (*rte).relid);
                    used |= param_walk((*pi).initial_pruning_steps.cast(), ptr::null_mut());
                    has_initial |= !(*pi).initial_pruning_steps.is_null();
                }
            }
            PruneUnit {
                initial: has_initial,
                plan: PgRef::from_raw(prune),
                rels: PgOidList::from_raw(rels.cast()),
                array: if used { PgRef::from_raw(array) } else { None },
            }
        })
    }
}

pub(super) fn part_prune_keep_unit<'a>(
    nparts: c_int,
    prune: Option<PgRef<'a, PartitionPruneInfo>>,
    prune_rels: PgOidList<'a>,
    prune_array: Option<PgRef<'a, Expr>>,
    ps: PgRef<'a, PlanState>,
    eflags: c_int,
) -> Result<Option<PgSet<'a>>, SiftError> {
    let Some(prune) = prune else { return Ok(None) };
    if (eflags & EXEC_FLAG_EXPLAIN_GENERIC) != 0 {
        return Ok(None);
    }
    // SAFETY: `prune`, `prune_rels`, `prune_array`, and `ps` are live PostgreSQL executor pointers.
    unsafe {
        if (eflags & EXEC_FLAG_EXPLAIN_ONLY) != 0
            && let Some(arr) = prune_array
        {
            let tag = (*arr.as_ptr().cast::<Node>()).type_;
            if tag != NodeTag::T_Const && tag != NodeTag::T_Param {
                return Ok(None);
            }
        }
        let pr = prune.as_ptr();
        let ps_p = ps.as_ptr();
        let arr_p = prune_array.as_ptr();
        let init_step_exprs = |cx: &mut PartitionPruneContext, op: &PartitionPruneStepOp, nn: usize| -> bool {
            let exprs = PgListRef::<Node>::from_raw(op.exprs.cast());
            let mut e_iter = exprs.iter().flatten();
            let states = opt_slice_mut(cx.exprstates, nn);
            let mut has_nc = false;
            for k in 0..cx.partnatts {
                if pg::bms_is_member(k, op.nullkeys) {
                    continue;
                }
                let Some(expr) = e_iter.next() else { break };
                if (*expr.as_ptr()).type_ != NodeTag::T_Const {
                    let state_idx = (cx.partnatts * op.step.step_id + k) as usize;
                    states[state_idx] = pg::ExecInitExpr(expr.as_ptr().cast(), ps_p);
                    has_nc = true;
                }
            }
            has_nc
        };
        let (pcxt, sc, slot, values, nulls, length, mut keep, groups) = c_try(|| {
            let pcxt =
                sift_mem_allocset_create(mcxt_current(), c"sift part prune".as_ptr()).cast::<pg::MemoryContextData>();
            let sc = pg::AllocSetContextCreateInternal(
                pcxt,
                c"sift part prune step".as_ptr(),
                ALLOCSET_SMALL_MINSIZE as usize,
                ALLOCSET_SMALL_INITSIZE as usize,
                ALLOCSET_SMALL_MAXSIZE as usize,
            );
            let _g = PgMcxtGuard::switch(pcxt.cast());
            let (mut slot, mut values, mut nulls, mut n) = (ptr::null_mut(), ptr::null_mut(), ptr::null_mut(), 0);
            if !arr_p.is_null() {
                let mut isnull = false;
                let expr_state = pg::ExecInitExpr(arr_p, ps_p);
                let d = pg::ExecEvalExprSwitchContext(expr_state, (*ps_p).ps_ExprContext, &raw mut isnull);
                if !isnull {
                    let arr = pg::pg_detoast_datum_copy(d as *mut pg::varlena).cast::<ArrayType>();
                    let et = (*arr).elemtype;
                    let (mut len, mut byval, mut align) = (0i16, false, 0 as c_char);
                    pg::get_typlenbyvalalign(et, &raw mut len, &raw mut byval, &raw mut align);
                    pg::deconstruct_array(
                        arr,
                        et,
                        len as c_int,
                        byval,
                        align,
                        &raw mut values,
                        &raw mut nulls,
                        &raw mut n,
                    );
                    slot = pg::makeConst(et, -1, pg::exprCollation(arr_p.cast()), len as c_int, 0, true, byval);
                }
            }
            let keep = pg::bms_copy((*pr).other_subplans);
            let groups = PgListRef::<List>::from_raw((*pr).prune_infos.cast()).len();
            (pcxt, sc, slot, values, nulls, n, keep, groups)
        })?;
        let match_all = |levels: &mut [PruneLevel], keep: &mut *mut pg::Bitmapset| {
            let mut stack = vec![0usize];
            while let Some(j) = stack.pop() {
                let pi = levels[j].pi;
                let mut parts = (*pi).present_parts;
                if let Some(cx) = levels[j].cx.as_mut() {
                    let _g = PgMcxtGuard::switch(sc.cast());
                    parts = pg::get_matching_partitions(cx, levels[j].steps);
                }
                let nparts_pi = (*pi).nparts.max(0) as usize;
                let subplans = opt_slice((*pi).subplan_map, nparts_pi);
                let subparts = opt_slice((*pi).subpart_map, nparts_pi);
                for i in PgSet::from_raw(parts.cast()).iter() {
                    let subplan = subplans[i as usize];
                    if subplan >= 0 {
                        *keep = pg::bms_add_member(*keep, subplan);
                    } else {
                        let subpart = subparts[i as usize];
                        if subpart >= 0 {
                            stack.push(subpart as usize);
                        }
                    }
                }
            }
        };
        let run = (|| -> Result<(), SiftError> {
            let mut offset = 0usize;
            let rel_oids: Vec<Oid> = prune_rels.iter().collect();
            let pinfos = PgListRef::<List>::from_raw((*pr).prune_infos.cast());
            for group in 0..groups {
                let (mut levels, kept) = c_try(|| {
                    let _g = PgMcxtGuard::switch(pcxt.cast());
                    let lv_list = pinfos
                        .get(group)
                        .map_or(PgListRef::NIL, |l| PgListRef::<PartitionedRelPruneInfo>::from_raw(l.as_ptr().cast()));
                    let mut lv = Vec::with_capacity(lv_list.len());
                    for pi_ref in lv_list.iter().flatten() {
                        let r = pg::table_open(rel_oids[offset], AccessShareLock);
                        offset += 1;
                        let pi = pi_ref.as_ptr();
                        let estate = (*ps_p).state;
                        if (*estate).es_partition_directory.is_null() {
                            (*estate).es_partition_directory =
                                pg::CreatePartitionDirectory((*estate).es_query_cxt, false);
                        }
                        let desc = pg::PartitionDirectoryLookup((*estate).es_partition_directory, r);
                        let np = (*pi).nparts.max(0) as usize;
                        let matches = !(*pi).initial_pruning_steps.is_null()
                            && (*desc).nparts == (*pi).nparts
                            && opt_slice((*desc).oids, np) == opt_slice((*pi).relid_map, np);
                        lv.push(PruneLevel {
                            pi,
                            key: (*r).rd_partkey,
                            desc: if matches { desc } else { ptr::null_mut() },
                            steps: ptr::null_mut(),
                            cx: None,
                            reinit_exprs: false,
                        });
                        pg::table_close(r, NoLock);
                    }
                    (lv, pg::bms_num_members(keep))
                })?;
                if kept >= nparts {
                    continue;
                }
                c_try(|| {
                    let _g = PgMcxtGuard::switch(pcxt.cast());
                    for lv in &mut levels {
                        if lv.desc.is_null() {
                            continue;
                        }
                        let (key, pi, desc) = (&*lv.key, &*lv.pi, &*lv.desc);
                        let n_init = PgListRef::<PartitionPruneStep>::from_raw(pi.initial_pruning_steps.cast()).len();
                        let nn = n_init * key.partnatts as usize;
                        lv.steps = if slot.is_null() {
                            pi.initial_pruning_steps
                        } else {
                            elem_as_const(pi.initial_pruning_steps.cast(), slot.cast()).cast()
                        };
                        let cx = lv.cx.insert(PartitionPruneContext {
                            strategy: key.strategy.0 as c_char,
                            partnatts: key.partnatts as c_int,
                            nparts: desc.nparts,
                            boundinfo: desc.boundinfo,
                            partcollation: key.partcollation,
                            partsupfunc: key.partsupfunc,
                            stepcmpfuncs: pg::palloc0(nn * size_of::<FmgrInfo>()).cast(),
                            ppccontext: pcxt,
                            planstate: ps_p,
                            exprcontext: (*ps_p).ps_ExprContext,
                            exprstates: pg::palloc0(nn * size_of::<*mut ExprState>()).cast(),
                        });
                        lv.reinit_exprs = false;
                        for step in PgListRef::<PartitionPruneStep>::from_raw(lv.steps.cast()).iter().flatten() {
                            if (*step.as_ptr().cast::<Node>()).type_ == NodeTag::T_PartitionPruneStepOp {
                                lv.reinit_exprs |=
                                    init_step_exprs(cx, &*step.as_ptr().cast::<PartitionPruneStepOp>(), nn);
                            }
                        }
                        if prune_array.is_none() {
                            lv.reinit_exprs = false;
                        }
                    }
                })?;
                if prune_array.is_none() {
                    c_try(|| {
                        let _g = PgMcxtGuard::switch(pcxt.cast());
                        match_all(&mut levels, &mut keep);
                        pg::MemoryContextReset(sc);
                    })?;
                } else {
                    let n_elems = length.max(0) as usize;
                    let (vals_s, nulls_s) = (opt_slice(values, n_elems), opt_slice(nulls, n_elems));
                    for (&val, &isnull) in vals_s.iter().zip(nulls_s) {
                        check_interrupts()?;
                        let done = c_try(|| {
                            if isnull {
                                return false;
                            }
                            (*slot).constisnull = false;
                            (*slot).constvalue = val;
                            for lv in &mut levels {
                                if let Some(cx) = lv.cx.as_mut().filter(|_| lv.reinit_exprs) {
                                    let _g = PgMcxtGuard::switch(sc.cast());
                                    let steps = PgListRef::<PartitionPruneStep>::from_raw(lv.steps.cast());
                                    let nn = steps.len() * cx.partnatts as usize;
                                    for step in steps.iter().flatten() {
                                        if (*step.as_ptr().cast::<Node>()).type_ == NodeTag::T_PartitionPruneStepOp {
                                            let _ =
                                                init_step_exprs(cx, &*step.as_ptr().cast::<PartitionPruneStepOp>(), nn);
                                        }
                                    }
                                }
                            }
                            {
                                let _g = PgMcxtGuard::switch(pcxt.cast());
                                match_all(&mut levels, &mut keep);
                            }
                            pg::MemoryContextReset(sc);
                            pg::MemoryContextReset((*(*ps_p).ps_ExprContext).ecxt_per_tuple_memory);
                            pg::bms_num_members(keep) >= nparts
                        })?;
                        if done {
                            break;
                        }
                    }
                }
            }
            Ok(())
        })();
        let result = c_try(|| {
            let out = if run.is_ok() { pg::bms_copy(keep) } else { ptr::null_mut() };
            pg::MemoryContextDelete(pcxt);
            out
        });
        run?;
        result.map(|p| Some(PgSet::from_raw(p.cast())))
    }
}

pub(super) fn prune_startup(spec: &CSiftAggSpec) -> Result<bool, SiftError> {
    if spec.prune.is_null() {
        return Ok(false);
    }
    // SAFETY: `spec.prune` is a live `PartitionPruneInfo` pointer.
    unsafe {
        c_try(|| {
            let pr = spec.prune.cast::<PartitionPruneInfo>();
            for grp in PgListRef::<List>::from_raw((*pr).prune_infos.cast()).iter().flatten() {
                for pi in PgListRef::<PartitionedRelPruneInfo>::from_raw(grp.as_ptr().cast()).iter().flatten() {
                    if !(*pi.as_ptr()).initial_pruning_steps.is_null() {
                        return true;
                    }
                }
            }
            false
        })
    }
}

pub(super) fn prune_share(
    root: PgRef<'_, HostPlannerInfo>,
    spec: &CSiftAggSpec,
) -> Result<(bool, bool, f64), SiftError> {
    if spec.prune.is_null() {
        return Ok((false, false, 1.0));
    }
    // SAFETY: `root`, `spec.prune`, and `spec.prune_array` are live PostgreSQL planner pointers.
    unsafe {
        c_try(|| {
            let root_p: *mut PlannerInfo = root.as_ptr().cast();
            let pr = spec.prune.cast::<PartitionPruneInfo>();
            let (mut has_s, mut eq) = (false, true);
            for grp in PgListRef::<List>::from_raw((*pr).prune_infos.cast()).iter().flatten() {
                for pi_ref in PgListRef::<PartitionedRelPruneInfo>::from_raw(grp.as_ptr().cast()).iter().flatten() {
                    let pi = pi_ref.as_ptr();
                    has_s |= !(*pi).initial_pruning_steps.is_null();
                    let rti = (*pi).rtindex as c_int;
                    let part = opt_slice((*root_p).simple_rel_array, (*root_p).simple_rel_array_size.max(0) as usize)
                        .get(rti as usize)
                        .copied()
                        .unwrap_or(ptr::null_mut());
                    if part.is_null() || (*part).part_scheme.is_null() {
                        return (false, false, 1.0);
                    }
                    let eqs =
                        if (*(*part).part_scheme).strategy == PartitionStrategy::PARTITION_STRATEGY_HASH.0 as c_char {
                            HTEqualStrategyNumber as u16
                        } else {
                            BTEqualStrategyNumber as u16
                        };
                    for step in
                        PgListRef::<PartitionPruneStep>::from_raw((*pi).initial_pruning_steps.cast()).iter().flatten()
                    {
                        if (*step.as_ptr().cast::<Node>()).type_ == NodeTag::T_PartitionPruneStepOp
                            && (*step.as_ptr().cast::<PartitionPruneStepOp>()).opstrategy != eqs
                        {
                            eq = false;
                        }
                    }
                }
            }
            let length = if spec.prune_array.is_null() {
                1.0
            } else {
                pg::estimate_array_length(root_p, spec.prune_array.cast())
            };
            (has_s, eq, length)
        })
    }
}
