use core::ffi::c_int;
use core::mem::MaybeUninit;
use core::ptr;

use sift_abi::handles::SiftAggRelSource;
use sift_abi::{HostPlannerInfo, HostRelOptInfo, PgExecutorState, PgExprContext, PgList, PgNode};
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::list_nth;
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
    pub sift_plan_read_var(p: *const Var) -> [u64; 8] => {
        let v = &*p;
        [u64::from(v.varno as u32), i64::from(v.varattno) as u64, u64::from(v.varlevelsup), u64::from(v.vartype), i64::from(v.vartypmod) as u64, u64::from(v.varcollid), 0, 0]
    };
    pub sift_plan_read_constant(p: *const Const) -> [u64; 8] => {
        let c = &*p;
        [u64::from(c.consttype), u64::from(c.constisnull), c.constvalue as u64, 0, 0, 0, 0, 0]
    };
    pub sift_plan_read_param(p: *const Param) -> [u64; 8] => {
        let v = &*p;
        [u64::from(v.paramkind.0), i64::from(v.paramid) as u64, u64::from(v.paramtype), 0, 0, 0, 0, 0]
    };
    pub sift_plan_read_operator(p: *const OpExpr) -> [u64; 8] => {
        let v = &*p;
        [u64::from(v.opno), u64_ptr(v.args), 0, 0, 0, 0, 0, 0]
    };
    pub sift_plan_read_function(p: *const FuncExpr) -> [u64; 8] => {
        let v = &*p;
        [u64::from(v.funcid), u64::from(v.funcformat.0), u64_ptr(v.args), 0, 0, 0, 0, 0]
    };
    pub sift_plan_read_nulltest(p: *const NullTest) -> [u64; 8] => {
        let v = &*p;
        [u64::from(v.argisrow), u64_ptr(v.arg), 0, 0, 0, 0, 0, 0]
    };
    pub sift_plan_read_scalar_array(p: *const ScalarArrayOpExpr) -> [u64; 8] => {
        let v = &*p;
        [u64::from(v.opno), u64::from(v.useOr), u64_ptr(v.args), 0, 0, 0, 0, 0]
    };
    pub sift_plan_read_case(p: *const CaseExpr) -> [u64; 8] => {
        let v = &*p;
        [u64_ptr(v.arg), u64_ptr(v.args), u64_ptr(v.defresult), 0, 0, 0, 0, 0]
    };
    pub sift_plan_read_target(p: *const TargetEntry) -> [u64; 8] => {
        let v = &*p;
        [u64_ptr(v.expr), i64::from(v.resno) as u64, u64::from(v.ressortgroupref), 0, 0, 0, 0, 0]
    };
    pub sift_plan_read_window(p: *const WindowFunc) -> [u64; 8] => {
        let v = &*p;
        [u64::from(v.winfnoid), u64::from(v.wintype), u64::from(v.winref), u64::from(v.winstar), u64_ptr(v.args), u64_ptr(v.aggfilter), u64_ptr(v.runCondition), 0]
    };
    pub sift_plan_read_condition(p: *const WindowFuncRunCondition) -> [u64; 8] => {
        let v = &*p;
        [u64::from(v.opno), u64::from(v.wfunc_left), u64_ptr(v.arg), 0, 0, 0, 0, 0]
    };
    pub sift_plan_read_clause(p: *const WindowClause) -> [u64; 8] => {
        let v = &*p;
        [u64::from(v.winref), u64_ptr(v.partitionClause), u64_ptr(v.orderClause), 0, 0, 0, 0, 0]
    };
    pub sift_plan_read_sort(p: *const SortGroupClause) -> [u64; 8] => {
        let v = &*p;
        [u64::from(v.sortop), u64::from(v.nulls_first), 0, 0, 0, 0, 0, 0]
    };
    pub sift_plan_read_restrict(p: *const RestrictInfo) -> [u64; 8] => {
        let v = &*p;
        [u64::from(v.pseudoconstant), u64_ptr(v.clause), 0, 0, 0, 0, 0, 0]
    };
    pub sift_plan_read_aggregate(p: *const Aggref) -> [u64; 8] => {
        let v = &*p;
        [u64::from(v.aggfnoid), u64::from(v.aggstar), u64::from(v.aggkind as u8), u64_ptr(v.args), u64_ptr(v.aggdistinct), u64_ptr(v.aggorder), 0, 0]
    };
    pub sift_plan_read_path(p: *const Path) -> [u64; 8] => {
        let v = &*p;
        [u64::from(v.type_.0), u64_ptr(v.parent), u64_ptr(v.pathtarget), u64_ptr(v.param_info), u64::from(v.parallel_safe), v.rows.to_bits(), v.startup_cost.to_bits(), v.total_cost.to_bits()]
    };
    pub sift_plan_read_path_data(pt: *const Path) -> [u64; 8] => {
        let p = &*pt;
        let tag = p.type_;
        let w3 = if tag == NodeTag::T_CustomPath { u64_ptr((*pt.cast::<CustomPath>()).methods) }
            else if tag == NodeTag::T_SubqueryScanPath { u64_ptr((*pt.cast::<SubqueryScanPath>()).subpath) }
            else if tag == NodeTag::T_ProjectionPath { u64_ptr((*pt.cast::<ProjectionPath>()).subpath) }
            else if tag == NodeTag::T_MemoizePath { u64_ptr((*pt.cast::<MemoizePath>()).subpath) }
            else if tag == NodeTag::T_LimitPath { u64_ptr((*pt.cast::<LimitPath>()).subpath) }
            else if tag == NodeTag::T_SortPath { u64_ptr((*pt.cast::<SortPath>()).subpath) }
            else if tag == NodeTag::T_IncrementalSortPath { u64_ptr((*pt.cast::<IncrementalSortPath>()).spath.subpath) }
            else if tag == NodeTag::T_GatherMergePath { u64_ptr((*pt.cast::<GatherMergePath>()).subpath) }
            else if tag == NodeTag::T_NestPath { u64_ptr((*pt.cast::<NestPath>()).jpath.outerjoinpath) }
            else { 0 };
        let w4 = if tag == NodeTag::T_CustomPath { u64_ptr((*pt.cast::<CustomPath>()).custom_paths) }
            else if tag == NodeTag::T_LimitPath { u64_ptr((*pt.cast::<LimitPath>()).limitOffset) }
            else if tag == NodeTag::T_NestPath { u64_ptr((*pt.cast::<NestPath>()).jpath.innerjoinpath) }
            else { 0 };
        let w5 = if tag == NodeTag::T_CustomPath { u64_ptr((*pt.cast::<CustomPath>()).custom_private) } else { 0 };
        [
            u64_ptr(p.pathkeys),
            if !p.pathtarget.is_null() { i64::from((*p.pathtarget).width) as u64 } else { 0 },
            if !p.pathtarget.is_null() { u64_ptr((*p.pathtarget).exprs) } else { 0 },
            w3,
            w4,
            w5,
            0,
            0,
        ]
    };
    pub sift_plan_read_relation(p: *const HostRelOptInfo) -> [u64; 8] => {
        let v = &*p.cast::<RelOptInfo>();
        [u64::from(v.relid), u64::from(v.reloptkind.0), u64::from(v.rtekind.0), u64::from(v.consider_parallel), i64::from(v.rel_parallel_workers) as u64, v.rows.to_bits(), v.tuples.to_bits(), u64_ptr(v.baserestrictinfo)]
    };
    pub sift_plan_read_rel_target(p: *const HostRelOptInfo) -> [u64; 8] => {
        let v = &*p.cast::<RelOptInfo>();
        [u64_ptr(v.reltarget), if !v.reltarget.is_null() { u64_ptr((*v.reltarget).exprs) } else { 0 }, u64_ptr(v.pathlist), u64_ptr(v.lateral_relids), 0, 0, 0, 0]
    };
    pub sift_plan_read_root(p: *const HostPlannerInfo) -> [u64; 8] => {
        let v = &*p.cast::<PlannerInfo>();
        [u64_ptr(v.parse), u64::from((*v.glob).parallelModeOK), u64::from(!(*v.glob).boundParams.is_null()), u64::from(!v.parent_root.is_null()), u64::from(v.query_level), u64_ptr(v.sort_pathkeys), u64_ptr(v.window_pathkeys), u64_ptr(v.distinct_pathkeys)]
    };
    pub sift_plan_query_properties(p: *const Query) -> [u64; 8] => {
        let q = &*p;
        let flags = u32::from(q.hasAggs)
            | (u32::from(q.hasWindowFuncs) << 1)
            | (u32::from(q.hasTargetSRFs) << 2)
            | (u32::from(q.hasDistinctOn) << 3)
            | (u32::from(!q.groupClause.is_null()) << 4)
            | (u32::from(!q.groupingSets.is_null()) << 5)
            | (u32::from(!q.distinctClause.is_null()) << 6)
            | (u32::from(!q.setOperations.is_null()) << 7)
            | (u32::from(!q.rowMarks.is_null()) << 8)
            | (q.limitOption.0 << 16);
        [u64::from(q.commandType.0), u64::from(flags), u64_ptr(q.targetList), u64_ptr(q.sortClause), u64_ptr(q.distinctClause), u64_ptr(q.windowClause), u64_ptr(q.limitCount), u64_ptr(q.limitOffset)]
    };
    pub sift_plan_read_grouping(p: *const HostPlannerInfo) -> [u64; 8] => {
        let v = &*p.cast::<PlannerInfo>();
        [u64_ptr(v.processed_groupClause), u64_ptr(v.processed_tlist), u64_ptr((*v.parse).groupClause), 0, 0, 0, 0, 0]
    };
    pub sift_plan_read_unwrap(p: *const PgNode) -> [u64; 8] => {
        let tag = (*p.cast::<Node>()).type_;
        let arg = if tag == NodeTag::T_RelabelType { u64_ptr((*p.cast::<RelabelType>()).arg) }
            else if tag == NodeTag::T_PlaceHolderVar { u64_ptr((*p.cast::<PlaceHolderVar>()).phexpr) }
            else if tag == NodeTag::T_CoerceViaIO { u64_ptr((*p.cast::<CoerceViaIO>()).arg) }
            else if tag == NodeTag::T_CaseWhen { u64_ptr((*p.cast::<CaseWhen>()).result) }
            else if tag == NodeTag::T_RangeTblFunction { u64_ptr((*p.cast::<RangeTblFunction>()).funcexpr) }
            else { 0 };
        let rtype = if tag == NodeTag::T_RelabelType { u64::from((*p.cast::<RelabelType>()).resulttype) } else { 0 };
        [arg, rtype, 0, 0, 0, 0, 0, 0]
    };
    pub sift_plan_param(params: *mut ParamListInfoData, id: c_int, r: &mut [u64; 8]) -> () => {
        let mut work = MaybeUninit::<ParamExternData>::zeroed();
        let prm = if let Some(fetch) = (*params).paramFetch {
            &*fetch(params, id, false, work.as_mut_ptr())
        } else {
            &(*params).params.as_slice((*params).numParams.max(0) as usize)[(id - 1) as usize]
        };
        r[0] = prm.value as u64;
        r[1] = u64::from(prm.isnull);
        r[2] = u64::from(prm.ptype);
    };
    pub sift_plan_rte(root: *mut HostPlannerInfo, estate: *mut PgExecutorState, index: u32, att: c_int, r: &mut [u64; 8]) -> () => {
        let rte = if !root.is_null() {
            let pi = &*root.cast::<PlannerInfo>();
            opt_slice(pi.simple_rte_array, pi.simple_rel_array_size.max(0) as usize)[index as usize]
        } else {
            let es = &*estate.cast::<EState>();
            list_nth::<RangeTblEntry>(es.es_range_table.cast(), (index - 1) as usize).unwrap_or(ptr::null_mut())
        };
        r[0] = u64::from((*rte).relid);
        r[1] = u64::from((*rte).rtekind.0);
        r[2] = if !(*rte).eref.is_null() { u64_ptr((*(*rte).eref).aliasname) } else { 0 };
        r[3] = if att > 0 { u64_ptr(get_rte_attribute_name(rte, att as AttrNumber)) } else { 0 };
        r[4] = if att > 0 && !(*rte).eref.is_null() {
            list_nth::<String>((*(*rte).eref).colnames.cast(), (att - 1) as usize)
                .map_or(0, |s| u64_ptr((*s).sval))
        } else { 0 };
        r[5] = u64_ptr((*rte).functions);
    };
    pub sift_plan_distinct(root: *mut HostPlannerInfo, expr: *mut PgNode, r: &mut [u64; 8]) -> () => {
        let mut vd = MaybeUninit::<VariableStatData>::zeroed();
        let mut isdef = false;
        examine_variable(root.cast(), expr.cast(), 0, vd.as_mut_ptr());
        r[1] = get_variable_numdistinct(vd.as_mut_ptr(), &raw mut isdef).to_bits();
        release_variable_stats(&*vd.as_ptr());
        r[0] = u64::from(isdef);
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
            opt_slice(r.simple_rel_array, r.simple_rel_array_size.max(0) as usize)[relid as usize]
        } else { ptr::null_mut() };
        if !rel.is_null() && !(*rel).attr_widths.is_null() && att >= (*rel).min_attr && att <= (*rel).max_attr {
            let n = (i32::from((*rel).max_attr) - i32::from((*rel).min_attr) + 1).max(0) as usize;
            let w = opt_slice((*rel).attr_widths, n)[(att - (*rel).min_attr) as usize];
            if w > 0 { return width.max(w); }
        }
        width
    };
    pub sift_plan_index_cost(root: *mut HostPlannerInfo, path: *mut IndexPath) -> f64 => {
        let (mut startup, mut total, mut sel, mut corr, mut pages) = (0.0, 0.0, 0.0, 0.0, 0.0);
        let ii = (*path).indexinfo;
        if !ii.is_null() {
            if let Some(est) = (*ii).amcostestimate {
                let est_fn: unsafe extern "C-unwind" fn(
                    *mut PlannerInfo,
                    *mut IndexPath,
                    f64,
                    *mut f64,
                    *mut f64,
                    *mut f64,
                    *mut f64,
                    *mut f64,
                ) = core::ptr::read((&raw const est).cast());
                est_fn(root.cast(), path, 1.0, &raw mut startup, &raw mut total, &raw mut sel, &raw mut corr, &raw mut pages);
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
    pub sift_plan_eval(state: *mut ExprState, ctx: *mut PgExprContext, r: &mut [u64; 8]) -> () => {
        let mut isnull = false;
        r[0] = ExecEvalExprSwitchContext(state, ctx.cast(), &raw mut isnull) as u64;
        r[1] = u64::from(isnull);
    };
    pub sift_plan_reset(ctx: *mut PgExprContext) -> () => { ResetExprContext(ctx.cast()); };
    pub sift_plan_row(node: *mut PgNode, place: *mut RawVoid, arg: *mut RawVoid) -> *mut PgNode => {
        let mut ctx = PwtRowMutCtx { place_fn: fn_from_ptr(place.cast()), ctx: arg };
        pwt_row_var_mut(node.cast(), (&raw mut ctx).cast()).cast()
    };
    pub sift_plan_source_cost(root: *mut HostPlannerInfo, rel: *const HostRelOptInfo, exprs: *mut PgList, source: *const SiftAggRelSource, r: &mut [u64; 8]) -> () => {
        let mut target = MaybeUninit::<PathTarget>::zeroed();
        (*target.as_mut_ptr()).type_ = NodeTag::T_PathTarget;
        (*target.as_mut_ptr()).exprs = exprs.cast();
        let mut scan = *rel.cast::<RelOptInfo>();
        scan.reltarget = target.as_mut_ptr();
        let (mut open, mut total) = (0.0, 0.0);
        crate::host::sift_agg_source_scan_price(root, (&raw mut scan).cast(), source.cast(), 0, &raw mut open, &raw mut total);
        r[0] = open.to_bits();
        r[1] = total.to_bits();
    };
    pub sift_plan_sort_cost(root: *mut HostPlannerInfo, cost: f64, rows: f64, width: c_int, memory: c_int, limit: f64, r: &mut [u64; 8]) -> () => {
        let mut sort = MaybeUninit::<Path>::zeroed();
        (*sort.as_mut_ptr()).type_ = NodeTag::T_Path;
        cost_sort_compat(sort.as_mut_ptr(), root.cast(), cost, rows, width, 0.0, memory, limit);
        r[0] = (*sort.as_ptr()).startup_cost.to_bits();
        r[1] = (*sort.as_ptr()).total_cost.to_bits();
    };
}

sift_pg_base::sys::c_pg_callbacks! {
    [unwind] pwt_initplan_mut(n: *mut Node, root: *mut RawVoid) -> *mut Node => {
        if !n.is_null() && (*n).type_ == NodeTag::T_Param {
            let prm = &*n.cast::<Param>();
            if prm.paramkind.0 as c_int == PARAM_EXEC {
                let plans = (*root.cast::<PlannerInfo>()).init_plans;
                if !plans.is_null() {
                    for cell in opt_slice((*plans).elements, (*plans).length.max(0) as usize) {
                        let sp = cell.ptr_value.cast::<SubPlan>();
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
