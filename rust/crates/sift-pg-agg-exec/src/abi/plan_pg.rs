use core::ffi::c_int;
use core::mem::MaybeUninit;
use core::ptr;

use sift_abi::handles::SiftAggRelSource;
use sift_abi::{HostPlannerInfo, HostRelOptInfo, PgExecutorState, PgExprContext, PgList, PgNode};
use sift_pg_base::sys::pg::*;

const PARAM_EXEC: c_int = 1;

#[repr(C)]
struct PwtRowMutCtx {
    place_fn: extern "C-unwind" fn(*mut RawVoid, *const Var) -> c_int,
    ctx: *mut RawVoid,
}

#[inline]
fn u64_ptr<T>(p: *const T) -> u64 {
    p as usize as u64
}

sift_pg_base::pg_plain_fns! {
    pub sift_plan_read_var(p: *const Var, r: *mut u64) -> () => {
        let v = &*p;
        *r.add(0) = u64::from(v.varno as u32);
        *r.add(1) = i64::from(v.varattno) as u64;
        *r.add(2) = u64::from(v.varlevelsup);
        *r.add(3) = u64::from(v.vartype);
        *r.add(4) = i64::from(v.vartypmod) as u64;
        *r.add(5) = u64::from(v.varcollid);
    };
    pub sift_plan_read_constant(p: *const Const, r: *mut u64) -> () => {
        let c = &*p;
        *r.add(0) = u64::from(c.consttype);
        *r.add(1) = u64::from(c.constisnull);
        *r.add(2) = c.constvalue as u64;
    };
    pub sift_plan_read_param(p: *const Param, r: *mut u64) -> () => {
        let v = &*p;
        *r.add(0) = u64::from(v.paramkind.0);
        *r.add(1) = i64::from(v.paramid) as u64;
        *r.add(2) = u64::from(v.paramtype);
    };
    pub sift_plan_read_operator(p: *const OpExpr, r: *mut u64) -> () => {
        let v = &*p;
        *r.add(0) = u64::from(v.opno);
        *r.add(1) = u64_ptr(v.args);
    };
    pub sift_plan_read_function(p: *const FuncExpr, r: *mut u64) -> () => {
        let v = &*p;
        *r.add(0) = u64::from(v.funcid);
        *r.add(1) = u64::from(v.funcformat.0);
        *r.add(2) = u64_ptr(v.args);
    };
    pub sift_plan_read_nulltest(p: *const NullTest, r: *mut u64) -> () => {
        let v = &*p;
        *r.add(0) = u64::from(v.argisrow);
        *r.add(1) = u64_ptr(v.arg);
    };
    pub sift_plan_read_scalar_array(p: *const ScalarArrayOpExpr, r: *mut u64) -> () => {
        let v = &*p;
        *r.add(0) = u64::from(v.opno);
        *r.add(1) = u64::from(v.useOr);
        *r.add(2) = u64_ptr(v.args);
    };
    pub sift_plan_read_case(p: *const CaseExpr, r: *mut u64) -> () => {
        let v = &*p;
        *r.add(0) = u64_ptr(v.arg);
        *r.add(1) = u64_ptr(v.args);
        *r.add(2) = u64_ptr(v.defresult);
    };
    pub sift_plan_read_target(p: *const TargetEntry, r: *mut u64) -> () => {
        let v = &*p;
        *r.add(0) = u64_ptr(v.expr);
        *r.add(1) = i64::from(v.resno) as u64;
        *r.add(2) = u64::from(v.ressortgroupref);
    };
    pub sift_plan_read_window(p: *const WindowFunc, r: *mut u64) -> () => {
        let v = &*p;
        *r.add(0) = u64::from(v.winfnoid);
        *r.add(1) = u64::from(v.wintype);
        *r.add(2) = u64::from(v.winref);
        *r.add(3) = u64::from(v.winstar);
        *r.add(4) = u64_ptr(v.args);
        *r.add(5) = u64_ptr(v.aggfilter);
        *r.add(6) = u64_ptr(v.runCondition);
    };
    pub sift_plan_read_condition(p: *const WindowFuncRunCondition, r: *mut u64) -> () => {
        let v = &*p;
        *r.add(0) = u64::from(v.opno);
        *r.add(1) = u64::from(v.wfunc_left);
        *r.add(2) = u64_ptr(v.arg);
    };
    pub sift_plan_read_clause(p: *const WindowClause, r: *mut u64) -> () => {
        let v = &*p;
        *r.add(0) = u64::from(v.winref);
        *r.add(1) = u64_ptr(v.partitionClause);
        *r.add(2) = u64_ptr(v.orderClause);
    };
    pub sift_plan_read_sort(p: *const SortGroupClause, r: *mut u64) -> () => {
        let v = &*p;
        *r.add(0) = u64::from(v.sortop);
        *r.add(1) = u64::from(v.nulls_first);
    };
    pub sift_plan_read_restrict(p: *const RestrictInfo, r: *mut u64) -> () => {
        let v = &*p;
        *r.add(0) = u64::from(v.pseudoconstant);
        *r.add(1) = u64_ptr(v.clause);
    };
    pub sift_plan_read_aggregate(p: *const Aggref, r: *mut u64) -> () => {
        let v = &*p;
        *r.add(0) = u64::from(v.aggfnoid);
        *r.add(1) = u64::from(v.aggstar);
        *r.add(2) = u64::from(v.aggkind as u8);
        *r.add(3) = u64_ptr(v.args);
        *r.add(4) = u64_ptr(v.aggdistinct);
        *r.add(5) = u64_ptr(v.aggorder);
    };
    pub sift_plan_read_path(p: *const Path, r: *mut u64) -> () => {
        let v = &*p;
        *r.add(0) = u64::from(v.type_.0);
        *r.add(1) = u64_ptr(v.parent);
        *r.add(2) = u64_ptr(v.pathtarget);
        *r.add(3) = u64_ptr(v.param_info);
        *r.add(4) = u64::from(v.parallel_safe);
        *r.add(5) = v.rows.to_bits();
        *r.add(6) = v.startup_cost.to_bits();
        *r.add(7) = v.total_cost.to_bits();
    };
    pub sift_plan_read_path_data(pt: *const Path, r: *mut u64) -> () => {
        let p = &*pt;
        *r.add(0) = u64_ptr(p.pathkeys);
        *r.add(1) = if !p.pathtarget.is_null() { i64::from((*p.pathtarget).width) as u64 } else { 0 };
        *r.add(2) = if !p.pathtarget.is_null() { u64_ptr((*p.pathtarget).exprs) } else { 0 };
        let tag = p.type_;
        *r.add(3) = if tag == NodeTag::T_CustomPath { u64_ptr((*pt.cast::<CustomPath>()).methods) }
            else if tag == NodeTag::T_SubqueryScanPath { u64_ptr((*pt.cast::<SubqueryScanPath>()).subpath) }
            else if tag == NodeTag::T_ProjectionPath { u64_ptr((*pt.cast::<ProjectionPath>()).subpath) }
            else if tag == NodeTag::T_MemoizePath { u64_ptr((*pt.cast::<MemoizePath>()).subpath) }
            else if tag == NodeTag::T_LimitPath { u64_ptr((*pt.cast::<LimitPath>()).subpath) }
            else if tag == NodeTag::T_SortPath { u64_ptr((*pt.cast::<SortPath>()).subpath) }
            else if tag == NodeTag::T_IncrementalSortPath { u64_ptr((*pt.cast::<IncrementalSortPath>()).spath.subpath) }
            else if tag == NodeTag::T_GatherMergePath { u64_ptr((*pt.cast::<GatherMergePath>()).subpath) }
            else if tag == NodeTag::T_NestPath { u64_ptr((*pt.cast::<NestPath>()).jpath.outerjoinpath) }
            else { 0 };
        *r.add(4) = if tag == NodeTag::T_CustomPath { u64_ptr((*pt.cast::<CustomPath>()).custom_paths) }
            else if tag == NodeTag::T_LimitPath { u64_ptr((*pt.cast::<LimitPath>()).limitOffset) }
            else if tag == NodeTag::T_NestPath { u64_ptr((*pt.cast::<NestPath>()).jpath.innerjoinpath) }
            else { 0 };
        *r.add(5) = if tag == NodeTag::T_CustomPath { u64_ptr((*pt.cast::<CustomPath>()).custom_private) } else { 0 };
    };
    pub sift_plan_read_relation(p: *const HostRelOptInfo, r: *mut u64) -> () => {
        let v = &*p.cast::<RelOptInfo>();
        *r.add(0) = u64::from(v.relid);
        *r.add(1) = u64::from(v.reloptkind.0);
        *r.add(2) = u64::from(v.rtekind.0);
        *r.add(3) = u64::from(v.consider_parallel);
        *r.add(4) = i64::from(v.rel_parallel_workers) as u64;
        *r.add(5) = v.rows.to_bits();
        *r.add(6) = v.tuples.to_bits();
        *r.add(7) = u64_ptr(v.baserestrictinfo);
    };
    pub sift_plan_read_rel_target(p: *const HostRelOptInfo, r: *mut u64) -> () => {
        let v = &*p.cast::<RelOptInfo>();
        *r.add(0) = u64_ptr(v.reltarget);
        *r.add(1) = if !v.reltarget.is_null() { u64_ptr((*v.reltarget).exprs) } else { 0 };
        *r.add(2) = u64_ptr(v.pathlist);
        *r.add(3) = u64_ptr(v.lateral_relids);
    };
    pub sift_plan_read_root(p: *const HostPlannerInfo, r: *mut u64) -> () => {
        let v = &*p.cast::<PlannerInfo>();
        *r.add(0) = u64_ptr(v.parse);
        *r.add(1) = u64::from((*v.glob).parallelModeOK);
        *r.add(2) = u64::from(!(*v.glob).boundParams.is_null());
        *r.add(3) = u64::from(!v.parent_root.is_null());
        *r.add(4) = u64::from(v.query_level);
        *r.add(5) = u64_ptr(v.sort_pathkeys);
        *r.add(6) = u64_ptr(v.window_pathkeys);
        *r.add(7) = u64_ptr(v.distinct_pathkeys);
    };
    pub sift_plan_query_properties(p: *const Query, r: *mut u64) -> () => {
        let q = &*p;
        *r.add(0) = u64::from(q.commandType.0);
        *r.add(1) = u64::from(
            u32::from(q.hasAggs)
                | (u32::from(q.hasWindowFuncs) << 1)
                | (u32::from(q.hasTargetSRFs) << 2)
                | (u32::from(q.hasDistinctOn) << 3)
                | (u32::from(!q.groupClause.is_null()) << 4)
                | (u32::from(!q.groupingSets.is_null()) << 5)
                | (u32::from(!q.distinctClause.is_null()) << 6)
                | (u32::from(!q.setOperations.is_null()) << 7)
                | (u32::from(!q.rowMarks.is_null()) << 8)
                | (q.limitOption.0 << 16),
        );
        *r.add(2) = u64_ptr(q.targetList);
        *r.add(3) = u64_ptr(q.sortClause);
        *r.add(4) = u64_ptr(q.distinctClause);
        *r.add(5) = u64_ptr(q.windowClause);
        *r.add(6) = u64_ptr(q.limitCount);
        *r.add(7) = u64_ptr(q.limitOffset);
    };
    pub sift_plan_read_grouping(p: *const HostPlannerInfo, r: *mut u64) -> () => {
        let v = &*p.cast::<PlannerInfo>();
        *r.add(0) = u64_ptr(v.processed_groupClause);
        *r.add(1) = u64_ptr(v.processed_tlist);
        *r.add(2) = u64_ptr((*v.parse).groupClause);
    };
    pub sift_plan_read_unwrap(p: *const PgNode, r: *mut u64) -> () => {
        let tag = (*p.cast::<Node>()).type_;
        *r.add(0) = if tag == NodeTag::T_RelabelType { u64_ptr((*p.cast::<RelabelType>()).arg) }
            else if tag == NodeTag::T_PlaceHolderVar { u64_ptr((*p.cast::<PlaceHolderVar>()).phexpr) }
            else if tag == NodeTag::T_CoerceViaIO { u64_ptr((*p.cast::<CoerceViaIO>()).arg) }
            else if tag == NodeTag::T_CaseWhen { u64_ptr((*p.cast::<CaseWhen>()).result) }
            else if tag == NodeTag::T_RangeTblFunction { u64_ptr((*p.cast::<RangeTblFunction>()).funcexpr) }
            else { 0 };
        *r.add(1) = if tag == NodeTag::T_RelabelType { u64::from((*p.cast::<RelabelType>()).resulttype) } else { 0 };
    };
    pub sift_plan_param(params: *mut ParamListInfoData, id: c_int, r: *mut u64) -> () => {
        let mut work = MaybeUninit::<ParamExternData>::zeroed();
        let prm = if let Some(fetch) = (*params).paramFetch {
            fetch(params, id, false, work.as_mut_ptr())
        } else {
            (*params).params.as_ptr().add((id - 1) as usize)
        };
        *r.add(0) = (*prm).value as u64;
        *r.add(1) = u64::from((*prm).isnull);
        *r.add(2) = u64::from((*prm).ptype);
    };
    pub sift_plan_rte(root: *mut HostPlannerInfo, estate: *mut PgExecutorState, index: u32, att: c_int, r: *mut u64) -> () => {
        let rte = if !root.is_null() {
            *(*root.cast::<PlannerInfo>()).simple_rte_array.add(index as usize)
        } else {
            let es = &*estate.cast::<EState>();
            (*(*es.es_range_table).elements.add((index - 1) as usize)).ptr_value.cast::<RangeTblEntry>()
        };
        *r.add(0) = u64::from((*rte).relid);
        *r.add(1) = u64::from((*rte).rtekind.0);
        *r.add(2) = if !(*rte).eref.is_null() { u64_ptr((*(*rte).eref).aliasname) } else { 0 };
        *r.add(3) = if att > 0 { u64_ptr(get_rte_attribute_name(rte, att as AttrNumber)) } else { 0 };
        *r.add(4) = if att > 0 && !(*rte).eref.is_null() {
            let cols = (*(*rte).eref).colnames;
            if !cols.is_null() && att <= (*cols).length {
                let s = (*(*cols).elements.add((att - 1) as usize)).ptr_value.cast::<String>();
                u64_ptr((*s).sval)
            } else { 0 }
        } else { 0 };
        *r.add(5) = u64_ptr((*rte).functions);
    };
    pub sift_plan_distinct(root: *mut HostPlannerInfo, expr: *mut PgNode, r: *mut u64) -> () => {
        let mut vd = MaybeUninit::<VariableStatData>::zeroed();
        let mut isdef = false;
        examine_variable(root.cast(), expr.cast(), 0, vd.as_mut_ptr());
        *r.add(1) = get_variable_numdistinct(vd.as_mut_ptr(), &raw mut isdef).to_bits();
        release_variable_stats(&*vd.as_ptr());
        *r.add(0) = u64::from(isdef);
    };
    pub sift_plan_qual_cost(expr: *mut PgNode, root: *mut HostPlannerInfo) -> f64 => {
        let mut cost = QualCost { startup: 0.0, per_tuple: 0.0 };
        cost_qual_eval_node(&raw mut cost, expr.cast(), root.cast());
        cost.per_tuple
    };
    pub sift_plan_price(path: *mut Path, startup: f64, total: f64) -> () => {
        (*path).startup_cost = startup;
        (*path).total_cost = total;
    };
    pub sift_plan_copy(path: *const CustomPath) -> *mut CustomPath => {
        let copy = palloc(size_of::<CustomPath>()).cast::<CustomPath>();
        *copy = *path;
        copy
    };
    pub sift_plan_parallel(path: *mut CustomPath, workers: c_int, startup: f64, total: f64, paths: *mut PgList, private_data: *mut PgList) -> () => {
        (*path).path.parallel_aware = true;
        (*path).path.parallel_safe = true;
        (*path).path.parallel_workers = workers;
        (*path).path.startup_cost = startup;
        (*path).path.total_cost = total;
        (*path).custom_paths = paths.cast();
        (*path).custom_private = private_data.cast();
    };
    pub sift_plan_keys(path: *mut Path, keys: *mut PgList) -> () => { (*path).pathkeys = keys.cast(); };
    pub sift_plan_limit(limit: *mut LimitPath, pushed: *mut CustomPath, private_data: *mut PgList, offset: *mut PgNode) -> () => {
        (*pushed).custom_private = private_data.cast();
        (*limit).limitOffset = offset.cast();
        if !(*limit).subpath.is_null() && (*(*limit).subpath).type_ == NodeTag::T_ProjectionPath {
            let proj = palloc(size_of::<ProjectionPath>()).cast::<ProjectionPath>();
            *proj = *(*limit).subpath.cast::<ProjectionPath>();
            (*proj).subpath = &raw mut (*pushed).path;
            (*limit).subpath = &raw mut (*proj).path;
        } else {
            (*limit).subpath = &raw mut (*pushed).path;
        }
    };
    pub sift_plan_width(root: *const HostPlannerInfo, relid: u32, att: i16, width: i32) -> i32 => {
        let r = &*root.cast::<PlannerInfo>();
        let rel = if !r.simple_rel_array.is_null() && relid > 0 && (relid as c_int) < r.simple_rel_array_size {
            *r.simple_rel_array.add(relid as usize)
        } else { ptr::null_mut() };
        if !rel.is_null() && !(*rel).attr_widths.is_null() && att >= (*rel).min_attr && att <= (*rel).max_attr {
            let w = *(*rel).attr_widths.add((att - (*rel).min_attr) as usize);
            if w > 0 { return width.max(w); }
        }
        width
    };
    pub sift_plan_index_cost(root: *mut HostPlannerInfo, path: *mut IndexPath) -> f64 => {
        let (mut startup, mut total, mut sel, mut corr, mut pages) = (0.0, 0.0, 0.0, 0.0, 0.0);
        let ii = (*path).indexinfo;
        if !ii.is_null() {
            if let Some(est) = (*ii).amcostestimate {
                est(root.cast(), path, 1.0, &raw mut startup, &raw mut total, &raw mut sel, &raw mut corr, &raw mut pages);
            }
        }
        total
    };
    pub sift_plan_init(node: *mut PgNode, root: *mut HostPlannerInfo) -> *mut PgNode => {
        pwt_initplan_mut(node.cast(), root.cast()).cast()
    };
    pub sift_plan_nulltest(expr: *mut NullTest, var: *mut Var) -> *mut PgNode => {
        let copy = copyObjectImpl(expr.cast()).cast::<NullTest>();
        let v = copyObjectImpl(var.cast()).cast::<Var>();
        (*v).varno = INDEX_VAR;
        (*copy).arg = v.cast();
        copy.cast()
    };
    pub sift_plan_operator(expr: *mut OpExpr, var: *mut Var, op: u32, rhs: *mut PgNode) -> *mut PgNode => {
        let copy = copyObjectImpl(expr.cast()).cast::<OpExpr>();
        let v = copyObjectImpl(var.cast()).cast::<Var>();
        (*v).varno = INDEX_VAR;
        (*copy).opno = op;
        (*copy).opfuncid = get_opcode(op);
        (*copy).args = lappend(lappend(ptr::null_mut(), v.cast()), copyObjectImpl(rhs.cast()));
        copy.cast()
    };
    pub sift_plan_array(expr: *mut ScalarArrayOpExpr, var: *mut Var, rhs: *mut PgNode) -> *mut PgNode => {
        let copy = copyObjectImpl(expr.cast()).cast::<ScalarArrayOpExpr>();
        let v = copyObjectImpl(var.cast()).cast::<Var>();
        (*v).varno = INDEX_VAR;
        (*copy).args = lappend(lappend(ptr::null_mut(), v.cast()), copyObjectImpl(rhs.cast()));
        copy.cast()
    };
    pub sift_plan_eval(state: *mut ExprState, ctx: *mut PgExprContext, r: *mut u64) -> () => {
        let mut isnull = false;
        *r.add(0) = ExecEvalExprSwitchContext(state, ctx.cast(), &raw mut isnull) as u64;
        *r.add(1) = u64::from(isnull);
    };
    pub sift_plan_reset(ctx: *mut PgExprContext) -> () => { ResetExprContext(ctx.cast()); };
    pub sift_plan_row(node: *mut PgNode, place: *mut RawVoid, arg: *mut RawVoid) -> *mut PgNode => {
        let mut ctx = PwtRowMutCtx { place_fn: fn_from_ptr(place.cast()), ctx: arg };
        pwt_row_var_mut(node.cast(), (&raw mut ctx).cast()).cast()
    };
    pub sift_plan_source_cost(root: *mut HostPlannerInfo, rel: *const HostRelOptInfo, exprs: *mut PgList, source: *const SiftAggRelSource, r: *mut u64) -> () => {
        let mut target = MaybeUninit::<PathTarget>::zeroed();
        (*target.as_mut_ptr()).type_ = NodeTag::T_PathTarget;
        (*target.as_mut_ptr()).exprs = exprs.cast();
        let mut scan = *rel.cast::<RelOptInfo>();
        scan.reltarget = target.as_mut_ptr();
        let (mut open, mut total) = (0.0, 0.0);
        crate::host::sift_agg_source_scan_price(root, (&raw mut scan).cast(), source.cast(), 0, &raw mut open, &raw mut total);
        *r.add(0) = open.to_bits();
        *r.add(1) = total.to_bits();
    };
    pub sift_plan_sort_cost(root: *mut HostPlannerInfo, cost: f64, rows: f64, width: c_int, memory: c_int, limit: f64, r: *mut u64) -> () => {
        let mut sort = MaybeUninit::<Path>::zeroed();
        (*sort.as_mut_ptr()).type_ = NodeTag::T_Path;
        cost_sort_compat(sort.as_mut_ptr(), root.cast(), cost, rows, width, 0.0, memory, limit);
        *r.add(0) = (*sort.as_ptr()).startup_cost.to_bits();
        *r.add(1) = (*sort.as_ptr()).total_cost.to_bits();
    };
}

sift_pg_base::sys::c_pg_callbacks! {
    [unwind] pwt_initplan_mut(n: *mut Node, root: *mut RawVoid) -> *mut Node => {
        if !n.is_null() && (*n).type_ == NodeTag::T_Param {
            let prm = &*n.cast::<Param>();
            if prm.paramkind.0 as c_int == PARAM_EXEC {
                let plans = (*root.cast::<PlannerInfo>()).init_plans;
                if !plans.is_null() {
                    for i in 0..((*plans).length.max(0) as usize) {
                        let sp = (*(*plans).elements.add(i)).ptr_value.cast::<SubPlan>();
                        if !sp.is_null() && list_member_int((*sp).setParam, prm.paramid) {
                            return copyObjectImpl(sp.cast()).cast();
                        }
                    }
                }
            }
        }
        expression_tree_mutator_impl(n, Some(pwt_initplan_mut), root)
    };
    [unwind] pwt_row_var_mut(n: *mut Node, mc: *mut RawVoid) -> *mut Node => {
        if !n.is_null() && (*n).type_ == NodeTag::T_Var {
            let v = copyObjectImpl(n.cast()).cast::<Var>();
            let m = &*mc.cast::<PwtRowMutCtx>();
            (*v).varattno = ((m.place_fn)(m.ctx, v) + 1) as AttrNumber;
            return v.cast();
        }
        expression_tree_mutator_impl(n, Some(pwt_row_var_mut), mc)
    };
}
