#include "postgres.h"
#include "nodes/pathnodes.h"
#include "nodes/primnodes.h"
#include "nodes/execnodes.h"
#include "optimizer/cost.h"
#include "optimizer/optimizer.h"
#include "parser/parsetree.h"
#include "parser/parse_relation.h"
#include "utils/lsyscache.h"
#include "utils/selfuncs.h"
#include "agg/plan/ffi.h"
#include "agg/ffi.h"
#include "agg/cost/ffi.h"
#include "core/steps.h"
#include "core/compat.h"
#include "nodes/nodeFuncs.h"
#include "host_pg/ffi_pg.h"

static uint64
cost_bits(double value)
{
	uint64 bits;

	memcpy(&bits, &value, sizeof(bits));
	return bits;
}

extern void sift_plan_read_var(const Var *p, uint64 *r);

void
sift_plan_read_var(const Var *p, uint64 *r)
{
	r[0] = p->varno;
	r[1] = (uint64) (int64) p->varattno;
	r[2] = p->varlevelsup;
	r[3] = p->vartype;
	r[4] = (uint64) (int64) p->vartypmod;
	r[5] = p->varcollid;
}

extern void sift_plan_read_constant(const Const *p, uint64 *r);

void
sift_plan_read_constant(const Const *p, uint64 *r)
{
	r[0] = p->consttype;
	r[1] = p->constisnull;
	r[2] = p->constvalue;
}

extern void sift_plan_read_param(const Param *p, uint64 *r);

void
sift_plan_read_param(const Param *p, uint64 *r)
{
	r[0] = p->paramkind;
	r[1] = (uint64) (int64) p->paramid;
	r[2] = p->paramtype;
}

extern void sift_plan_read_operator(const OpExpr *p, uint64 *r);

void
sift_plan_read_operator(const OpExpr *p, uint64 *r)
{
	r[0] = p->opno;
	r[1] = SIFT_U64_PTR(p->args);
}

extern void sift_plan_read_function(const FuncExpr *p, uint64 *r);

void
sift_plan_read_function(const FuncExpr *p, uint64 *r)
{
	r[0] = p->funcid;
	r[1] = p->funcformat;
	r[2] = SIFT_U64_PTR(p->args);
}

extern void sift_plan_read_nulltest(const NullTest *p, uint64 *r);

void
sift_plan_read_nulltest(const NullTest *p, uint64 *r)
{
	r[0] = p->argisrow;
	r[1] = SIFT_U64_PTR(p->arg);
}

extern void sift_plan_read_scalar_array(const ScalarArrayOpExpr *p, uint64 *r);

void
sift_plan_read_scalar_array(const ScalarArrayOpExpr *p, uint64 *r)
{
	r[0] = p->opno;
	r[1] = p->useOr;
	r[2] = SIFT_U64_PTR(p->args);
}

extern void sift_plan_read_case(const CaseExpr *p, uint64 *r);

void
sift_plan_read_case(const CaseExpr *p, uint64 *r)
{
	r[0] = SIFT_U64_PTR(p->arg);
	r[1] = SIFT_U64_PTR(p->args);
	r[2] = SIFT_U64_PTR(p->defresult);
}

extern void sift_plan_read_target(const TargetEntry *p, uint64 *r);

void
sift_plan_read_target(const TargetEntry *p, uint64 *r)
{
	r[0] = SIFT_U64_PTR(p->expr);
	r[1] = (uint64) (int64) p->resno;
	r[2] = p->ressortgroupref;
}

extern void sift_plan_read_window(const WindowFunc *p, uint64 *r);

void
sift_plan_read_window(const WindowFunc *p, uint64 *r)
{
	r[0] = p->winfnoid;
	r[1] = p->wintype;
	r[2] = p->winref;
	r[3] = p->winstar;
	r[4] = SIFT_U64_PTR(p->args);
	r[5] = SIFT_U64_PTR(p->aggfilter);
	r[6] = SIFT_U64_PTR(p->runCondition);
}

extern void sift_plan_read_condition(const WindowFuncRunCondition *p, uint64 *r);

void
sift_plan_read_condition(const WindowFuncRunCondition *p, uint64 *r)
{
	r[0] = p->opno;
	r[1] = p->wfunc_left;
	r[2] = SIFT_U64_PTR(p->arg);
}

extern void sift_plan_read_clause(const WindowClause *p, uint64 *r);

void
sift_plan_read_clause(const WindowClause *p, uint64 *r)
{
	r[0] = p->winref;
	r[1] = SIFT_U64_PTR(p->partitionClause);
	r[2] = SIFT_U64_PTR(p->orderClause);
}

extern void sift_plan_read_sort(const SortGroupClause *p, uint64 *r);

void
sift_plan_read_sort(const SortGroupClause *p, uint64 *r)
{
	r[0] = p->sortop;
	r[1] = p->nulls_first;
}

extern void sift_plan_read_restrict(const RestrictInfo *p, uint64 *r);

void
sift_plan_read_restrict(const RestrictInfo *p, uint64 *r)
{
	r[0] = p->pseudoconstant;
	r[1] = SIFT_U64_PTR(p->clause);
}

extern void sift_plan_read_aggregate(const Aggref *p, uint64 *r);

void
sift_plan_read_aggregate(const Aggref *p, uint64 *r)
{
	r[0] = p->aggfnoid;
	r[1] = p->aggstar;
	r[2] = p->aggkind;
	r[3] = SIFT_U64_PTR(p->args);
	r[4] = SIFT_U64_PTR(p->aggdistinct);
	r[5] = SIFT_U64_PTR(p->aggorder);
}

extern void sift_plan_read_path(const Path *p, uint64 *r);

void
sift_plan_read_path(const Path *p, uint64 *r)
{
	r[0] = nodeTag(p);
	r[1] = SIFT_U64_PTR(p->parent);
	r[2] = SIFT_U64_PTR(p->pathtarget);
	r[3] = SIFT_U64_PTR(p->param_info);
	r[4] = p->parallel_safe;
	r[5] = cost_bits(p->rows);
	r[6] = cost_bits(p->startup_cost);
	r[7] = cost_bits(p->total_cost);
}

extern void sift_plan_read_path_data(const Path *pt, uint64 *r);

void
sift_plan_read_path_data(const Path *pt, uint64 *r)
{
	r[0] = SIFT_U64_PTR(pt->pathkeys);
	r[1] = pt->pathtarget != NULL ? (uint64) (int64) pt->pathtarget->width : 0;
	r[2] = pt->pathtarget != NULL ? SIFT_U64_PTR(pt->pathtarget->exprs) : 0;
	r[3] = IsA(pt, CustomPath) ? SIFT_U64_PTR(((const CustomPath *) pt)->methods) :
		IsA(pt, SubqueryScanPath) ? SIFT_U64_PTR(((const SubqueryScanPath *) pt)->subpath) :
		IsA(pt, ProjectionPath) ? SIFT_U64_PTR(((const ProjectionPath *) pt)->subpath) :
		IsA(pt, MemoizePath) ? SIFT_U64_PTR(((const MemoizePath *) pt)->subpath) :
		IsA(pt, LimitPath) ? SIFT_U64_PTR(((const LimitPath *) pt)->subpath) :
		IsA(pt, SortPath) ? SIFT_U64_PTR(((const SortPath *) pt)->subpath) :
		IsA(pt, IncrementalSortPath) ? SIFT_U64_PTR(((const IncrementalSortPath *) pt)->spath.subpath) :
		IsA(pt, GatherMergePath) ? SIFT_U64_PTR(((const GatherMergePath *) pt)->subpath) :
		IsA(pt, NestPath) ? SIFT_U64_PTR(((const NestPath *) pt)->jpath.outerjoinpath) : 0;
	r[4] = IsA(pt, CustomPath) ? SIFT_U64_PTR(((const CustomPath *) pt)->custom_paths) :
		IsA(pt, LimitPath) ? SIFT_U64_PTR(((const LimitPath *) pt)->limitOffset) :
		IsA(pt, NestPath) ? SIFT_U64_PTR(((const NestPath *) pt)->jpath.innerjoinpath) : 0;
	r[5] = IsA(pt, CustomPath) ? SIFT_U64_PTR(((const CustomPath *) pt)->custom_private) : 0;
}

extern void sift_plan_read_relation(const RelOptInfo *p, uint64 *r);

void
sift_plan_read_relation(const RelOptInfo *p, uint64 *r)
{
	r[0] = p->relid;
	r[1] = p->reloptkind;
	r[2] = p->rtekind;
	r[3] = p->consider_parallel;
	r[4] = (uint64) (int64) p->rel_parallel_workers;
	r[5] = cost_bits(p->rows);
	r[6] = cost_bits(p->tuples);
	r[7] = SIFT_U64_PTR(p->baserestrictinfo);
}

extern void sift_plan_read_rel_target(const RelOptInfo *p, uint64 *r);

void
sift_plan_read_rel_target(const RelOptInfo *p, uint64 *r)
{
	r[0] = SIFT_U64_PTR(p->reltarget);
	r[1] = p->reltarget != NULL ? SIFT_U64_PTR(p->reltarget->exprs) : 0;
	r[2] = SIFT_U64_PTR(p->pathlist);
	r[3] = SIFT_U64_PTR(p->lateral_relids);
}

extern void sift_plan_read_root(const PlannerInfo *p, uint64 *r);

void
sift_plan_read_root(const PlannerInfo *p, uint64 *r)
{
	r[0] = SIFT_U64_PTR(p->parse);
	r[1] = p->glob->parallelModeOK;
	r[2] = p->glob->boundParams != NULL;
	r[3] = p->parent_root != NULL;
	r[4] = p->query_level;
	r[5] = SIFT_U64_PTR(p->sort_pathkeys);
	r[6] = SIFT_U64_PTR(p->window_pathkeys);
	r[7] = SIFT_U64_PTR(p->distinct_pathkeys);
}

extern void sift_plan_query_properties(const Query *p, uint64 *r);

void
sift_plan_query_properties(const Query *p, uint64 *r)
{
	r[0] = p->commandType;
	r[1] = (p->hasAggs ? 1U : 0U) |
		(p->hasWindowFuncs ? 2U : 0U) |
		(p->hasTargetSRFs ? 4U : 0U) |
		(p->hasDistinctOn ? 8U : 0U) |
		(p->groupClause != NIL ? 16U : 0U) |
		(p->groupingSets != NIL ? 32U : 0U) |
		(p->distinctClause != NIL ? 64U : 0U) |
		(p->setOperations != NULL ? 128U : 0U) |
		(p->rowMarks != NIL ? 256U : 0U) |
		((uint32) p->limitOption << 16);
	r[2] = SIFT_U64_PTR(p->targetList);
	r[3] = SIFT_U64_PTR(p->sortClause);
	r[4] = SIFT_U64_PTR(p->distinctClause);
	r[5] = SIFT_U64_PTR(p->windowClause);
	r[6] = SIFT_U64_PTR(p->limitCount);
	r[7] = SIFT_U64_PTR(p->limitOffset);
}

extern void sift_plan_read_grouping(const PlannerInfo *p, uint64 *r);

void
sift_plan_read_grouping(const PlannerInfo *p, uint64 *r)
{
	r[0] = SIFT_U64_PTR(p->processed_groupClause);
	r[1] = SIFT_U64_PTR(p->processed_tlist);
	r[2] = SIFT_U64_PTR(p->parse->groupClause);
}

extern void sift_plan_read_unwrap(const Node *p, uint64 *r);

void
sift_plan_read_unwrap(const Node *p, uint64 *r)
{
	r[0] = IsA(p, RelabelType) ? SIFT_U64_PTR(((const RelabelType *) p)->arg) :
		IsA(p, PlaceHolderVar) ? SIFT_U64_PTR(((const PlaceHolderVar *) p)->phexpr) :
		IsA(p, CoerceViaIO) ? SIFT_U64_PTR(((const CoerceViaIO *) p)->arg) :
		IsA(p, CaseWhen) ? SIFT_U64_PTR(((const CaseWhen *) p)->result) :
		IsA(p, RangeTblFunction) ? SIFT_U64_PTR(((const RangeTblFunction *) p)->funcexpr) : 0;
	r[1] = IsA(p, RelabelType) ? ((const RelabelType *) p)->resulttype : 0;
}

static Node *pwt_initplan_mut(Node *n, PlannerInfo *root) {
	if (n != NULL && IsA(n, Param) && ((const Param *) n)->paramkind == PARAM_EXEC) {
		SIFT_LINEAR_WALK(w, list_length(root->init_plans));
		foreach_node(SubPlan, sp, root->init_plans) {
			SIFT_WALK_STEP(w);
			if (list_member_int(sp->setParam, ((const Param *) n)->paramid))
				return copyObject((Node *) sp);
		}
	}
	return expression_tree_mutator(n, pwt_initplan_mut, root);
}
typedef struct PwtRowMutCtx {
	int			(*place_fn) (void *, const Var *);
	void	   *ctx;
} PwtRowMutCtx;
static Node *pwt_row_var_mut(Node *n, PwtRowMutCtx *mc) {
	if (n != NULL && IsA(n, Var)) {
		Var		   *v = (Var *) copyObject(n);
		v->varattno = (AttrNumber) (mc->place_fn(mc->ctx, v) + 1);
		return (Node *) v;
	}
	return expression_tree_mutator(n, pwt_row_var_mut, mc);
}

extern void sift_plan_param(ParamListInfo params, int id, uint64 *r);

void
sift_plan_param(ParamListInfo params, int id, uint64 *r)
{
	ParamExternData work;
	const ParamExternData *prm = params->paramFetch ? params->paramFetch(params, id, false, &work) : &params->params[id - 1];

	r[0] = prm->value;
	r[1] = prm->isnull;
	r[2] = prm->ptype;
}

extern void sift_plan_rte(PlannerInfo *root, EState *estate, Index idx, int att, uint64 *r);

void
sift_plan_rte(PlannerInfo *root, EState *estate, Index idx, int att, uint64 *r)
{
	RangeTblEntry *rte = root ? planner_rt_fetch(idx, root) : exec_rt_fetch(idx, estate);

	r[0] = rte->relid;
	r[1] = rte->rtekind;
	r[2] = rte->eref ? SIFT_U64_PTR(rte->eref->aliasname) : 0;
	r[3] = att > 0 ? SIFT_U64_PTR(get_rte_attribute_name(rte, (AttrNumber) att)) : 0;
	r[4] = att > 0 && rte->eref && att <= list_length(rte->eref->colnames)
		? SIFT_U64_PTR(strVal(list_nth(rte->eref->colnames, att - 1))) : 0;
	r[5] = SIFT_U64_PTR(rte->functions);
}

extern void sift_plan_distinct(PlannerInfo *root, Node *expr, uint64 *r);

void
sift_plan_distinct(PlannerInfo *root, Node *expr, uint64 *r)
{
	VariableStatData vd;
	bool isdef = false;

	examine_variable(root, expr, 0, &vd);
	r[1] = cost_bits(get_variable_numdistinct(&vd, &isdef));
	ReleaseVariableStats(vd);
	r[0] = isdef;
}

extern double sift_plan_qual_cost(Node *expr, PlannerInfo *root);

double
sift_plan_qual_cost(Node *expr, PlannerInfo *root)
{
	QualCost cost = {0};

	cost_qual_eval_node(&cost, expr, root);
	return cost.per_tuple;
}

extern void sift_plan_price(Path *path, Cost startup, Cost total);

void
sift_plan_price(Path *path, Cost startup, Cost total)
{
	path->startup_cost = startup;
	path->total_cost = total;
}

extern CustomPath * sift_plan_copy(const CustomPath *path);

CustomPath *
sift_plan_copy(const CustomPath *path)
{
	return sift_agg_copy_custom_path(path);
}

extern void sift_plan_parallel(CustomPath *path, int workers, Cost startup, Cost total, List *paths, List *private_data);

void
sift_plan_parallel(CustomPath *path, int workers, Cost startup, Cost total, List *paths, List *private_data)
{
	path->path.parallel_aware = true;
	path->path.parallel_safe = true;
	path->path.parallel_workers = workers;
	sift_plan_price(&path->path, startup, total);
	path->custom_paths = paths;
	path->custom_private = private_data;
}

extern void sift_plan_keys(Path *path, List *keys);

void
sift_plan_keys(Path *path, List *keys)
{
	path->pathkeys = keys;
}

extern void sift_plan_limit(LimitPath *limit, CustomPath *pushed, List *private_data, Node *offset);

void
sift_plan_limit(LimitPath *limit, CustomPath *pushed, List *private_data, Node *offset)
{
	pushed->custom_private = private_data;
	limit->limitOffset = offset;
	if (IsA(limit->subpath, ProjectionPath))
	{
		ProjectionPath *projection = palloc(sizeof(*projection));

		memcpy(projection, limit->subpath, sizeof(*projection));
		projection->subpath = &pushed->path;
		limit->subpath = &projection->path;
	}
	else
		limit->subpath = &pushed->path;
}

extern int32 sift_plan_width(const PlannerInfo *root, Index relid, AttrNumber att, int32 width);

int32
sift_plan_width(const PlannerInfo *root, Index relid, AttrNumber att, int32 width)
{
	const RelOptInfo *rel = relid > 0 && (int) relid < root->simple_rel_array_size ? root->simple_rel_array[relid] : NULL;

	if (rel && att >= rel->min_attr && att <= rel->max_attr && rel->attr_widths[att - rel->min_attr] > 0)
		return Max(width, rel->attr_widths[att - rel->min_attr]);
	return width;
}

extern double sift_plan_index_cost(PlannerInfo *root, IndexPath *path);

double
sift_plan_index_cost(PlannerInfo *root, IndexPath *path)
{
	Cost startup = 0, total = 0;
	Selectivity selectivity = 0;
	double correlation = 0, pages = 0;

	if (path->indexinfo && path->indexinfo->amcostestimate)
		path->indexinfo->amcostestimate(root, path, 1.0, &startup, &total, &selectivity, &correlation, &pages);
	return total;
}

extern Node * sift_plan_init(Node *node, PlannerInfo *root);

Node *
sift_plan_init(Node *node, PlannerInfo *root)
{
	return pwt_initplan_mut(node, root);
}

static Var *
index_var(Var *var)
{
	Var *copy = copyObject(var);

	copy->varno = INDEX_VAR;
	return copy;
}

extern Node * sift_plan_nulltest(NullTest *expr, Var *var);

Node *
sift_plan_nulltest(NullTest *expr, Var *var)
{
	NullTest *copy = copyObject(expr);

	copy->arg = (Expr *) index_var(var);
	return (Node *) copy;
}

extern Node * sift_plan_operator(OpExpr *expr, Var *var, Oid op, Node *rhs);

Node *
sift_plan_operator(OpExpr *expr, Var *var, Oid op, Node *rhs)
{
	OpExpr *copy = copyObject(expr);

	copy->opno = op;
	copy->opfuncid = get_opcode(op);
	copy->args = list_make2(index_var(var), copyObject(rhs));
	return (Node *) copy;
}

extern Node * sift_plan_array(ScalarArrayOpExpr *expr, Var *var, Node *rhs);

Node *
sift_plan_array(ScalarArrayOpExpr *expr, Var *var, Node *rhs)
{
	ScalarArrayOpExpr *copy = copyObject(expr);

	copy->args = list_make2(index_var(var), copyObject(rhs));
	return (Node *) copy;
}

extern void sift_plan_eval(ExprState *state, ExprContext *ctx, uint64 *r);

void
sift_plan_eval(ExprState *state, ExprContext *ctx, uint64 *r)
{
	bool isnull = false;

	r[0] = ExecEvalExprSwitchContext(state, ctx, &isnull);
	r[1] = isnull;
}

extern void sift_plan_reset(ExprContext *ctx);

void
sift_plan_reset(ExprContext *ctx)
{
	ResetExprContext(ctx);
}

extern void sift_plan_slot(ExprContext *ctx, TupleTableSlot *slot);

void
sift_plan_slot(ExprContext *ctx, TupleTableSlot *slot)
{
	ctx->ecxt_scantuple = slot;
}

extern Node * sift_plan_row(Node *node, void *place, void *arg);

Node *
sift_plan_row(Node *node, void *place, void *arg)
{
	PwtRowMutCtx ctx = {(int (*) (void *, const Var *)) place, arg};

	return pwt_row_var_mut(node, &ctx);
}

extern void sift_plan_source_cost(PlannerInfo *root, const RelOptInfo *rel, List *exprs, const SiftAggRelSource *source, uint64 *r);

void
sift_plan_source_cost(PlannerInfo *root, const RelOptInfo *rel, List *exprs, const SiftAggRelSource *source, uint64 *r)
{
	PathTarget target = {.exprs = exprs};
	RelOptInfo scan = *rel;
	Cost open = 0, total = 0;

	scan.reltarget = &target;
	sift_agg_source_scan_price(root, &scan, source, 0, &open, &total);
	r[0] = cost_bits(open);
	r[1] = cost_bits(total);
}

extern void sift_plan_sort_cost(PlannerInfo *root, double cost, double rows, int width, int memory, double limit, uint64 *r);

void
sift_plan_sort_cost(PlannerInfo *root, double cost, double rows, int width, int memory, double limit, uint64 *r)
{
	Path sort = {0};

	sift_cost_internal_sort(&sort, root, cost, rows, width, 0, memory, limit);
	r[0] = cost_bits(sort.startup_cost);
	r[1] = cost_bits(sort.total_cost);
}
