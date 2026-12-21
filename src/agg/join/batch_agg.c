/*
 * agg/join/batch_agg.c - Composable vectorized Sift Batch Aggregate (agg/join/batch_agg.h).
 */
/* check-memory: allow-allocs allocations scale with keys/aggs and SIFT_VEC_LEN, not table rows */
#include "postgres.h"

#include "catalog/pg_aggregate_d.h"
#include "catalog/pg_namespace_d.h"
#include "catalog/pg_type_d.h"
#include "commands/explain.h"
#include "executor/executor.h"
#include "nodes/extensible.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/clauses.h"
#include "optimizer/cost.h"
#include "optimizer/optimizer.h"
#include "optimizer/pathnode.h"
#include "optimizer/paths.h"
#include "optimizer/tlist.h"
#include "parser/parsetree.h"
#include "utils/datum.h"
#include "utils/lsyscache.h"
#include "utils/memutils.h"
#include "utils/selfuncs.h"

#include "agg/agg.h"
#include "agg/batch.h"
#include "agg/datum.h"
#include "agg/distinct/pg.h"
#include "agg/engine.h"
#include "agg/gen/gen.h"
#include "agg/join/batch_agg.h"
#include "agg/join/batch_pipe.h"
#include "agg/join/join.h"
#include "agg/plan/int.h"
#include "agg/plan_id.h"
#include "agg/rescan.h"
#include "agg/safety.h"
#include "agg/settings.h"
#include "core/memtrack.h"

#define BAGG_MAX_KEYS	SIFT_AGG_MAX_KEYS
#define BAGG_MAX_AGGS	64

/* ---- path detection ---- */

static bool
plan_has_sift(const Plan *p)
{
	if (p == NULL)
		return false;
	if (IsA(p, CustomScan) && sift_is_agg_family_scan((const CustomScan *) p))
		return true;
	if (IsA(p, CustomScan))
		foreach_ptr(Plan, c, ((const CustomScan *) p)->custom_plans)
			if (plan_has_sift(c))
				return true;
	if (IsA(p, Append))
		foreach_ptr(Plan, c, ((const Append *) p)->appendplans)
			if (plan_has_sift(c))
				return true;
	if (IsA(p, MergeAppend))
		foreach_ptr(Plan, c, ((const MergeAppend *) p)->mergeplans)
			if (plan_has_sift(c))
				return true;
	if (IsA(p, SubqueryScan) && plan_has_sift(((const SubqueryScan *) p)->subplan))
		return true;
	return plan_has_sift(p->lefttree) || plan_has_sift(p->righttree);
}

static bool
cte_touches_sift(PlannerInfo *root, const RangeTblEntry *rte)
{
	const PlannerInfo *cur = root;

	for (Index up = 0; up < rte->ctelevelsup && cur != NULL; up++)
		cur = cur->parent_root;
	if (cur == NULL)
		return false;
	for (int i = 0; i < list_length(cur->parse->cteList); i++)
	{
		const CommonTableExpr *cte = list_nth_node(CommonTableExpr, cur->parse->cteList, i);

		if (strcmp(cte->ctename, rte->ctename) == 0 && i < list_length(cur->cte_plan_ids))
		{
			const int	pid = list_nth_int(cur->cte_plan_ids, i);

			if (pid > 0 && pid <= list_length(root->glob->subplans))
				return plan_has_sift(list_nth(root->glob->subplans, pid - 1));
		}
	}
	return false;
}

static const RangeTblEntry *
safe_rte_fetch(PlannerInfo *root, Index rti)
{
	if (root == NULL || rti == 0 || rti > (Index) list_length(root->parse->rtable))
		return NULL;
	if (root->simple_rte_array != NULL)
	{
		const RangeTblEntry *rte = rti < (Index) root->simple_rel_array_size ? root->simple_rte_array[rti] : NULL;

		return rte == NULL ? NULL : rte;
	}
	return rt_fetch(rti, root->parse->rtable);
}

static bool
rte_touches_sift(PlannerInfo *root, Index rti)
{
	const RangeTblEntry *rte = safe_rte_fetch(root, rti);

	if (rte == NULL)
		return false;
	if (rte->rtekind == RTE_RELATION)
		return sift_agg_rels_have_index(root, bms_make_singleton(rti));
	if (rte->rtekind == RTE_CTE)
		return cte_touches_sift(root, rte);
	return false;
}

static bool
path_has_sift_impl(PlannerInfo *root, const Path *p, bool allow_base_rel)
{
	if (p == NULL || root == NULL)
		return false;
	if (IsA(p, CustomPath) && sift_is_agg_path((const CustomPath *) p))
		return true;
	if (IsA(p, SubqueryScanPath))
		return path_has_sift_impl(p->parent != NULL && p->parent->subroot != NULL ? p->parent->subroot : root,
								  ((const SubqueryScanPath *) p)->subpath, allow_base_rel);
	if (IsA(p, AppendPath))
		foreach_ptr(Path, sub, ((const AppendPath *) p)->subpaths)
			if (path_has_sift_impl(root, sub, allow_base_rel))
				return true;
	if (IsA(p, MergeAppendPath))
		foreach_ptr(Path, sub, ((const MergeAppendPath *) p)->subpaths)
			if (path_has_sift_impl(root, sub, allow_base_rel))
				return true;
	if (IsA(p, GatherPath))
		return path_has_sift_impl(root, ((const GatherPath *) p)->subpath, allow_base_rel);
	if (IsA(p, GatherMergePath))
		return path_has_sift_impl(root, ((const GatherMergePath *) p)->subpath, allow_base_rel);
	if (IsA(p, ProjectionPath))
		return path_has_sift_impl(root, ((const ProjectionPath *) p)->subpath, allow_base_rel);
	if (IsA(p, LimitPath))
		return path_has_sift_impl(root, ((const LimitPath *) p)->subpath, allow_base_rel);
	if (IsA(p, SortPath))
		return path_has_sift_impl(root, ((const SortPath *) p)->subpath, allow_base_rel);
	if (IsA(p, NestPath) || IsA(p, MergePath) || IsA(p, HashPath))
	{
		const JoinPath *jp = (const JoinPath *) p;

		return path_has_sift_impl(root, jp->outerjoinpath, allow_base_rel) ||
			path_has_sift_impl(root, jp->innerjoinpath, allow_base_rel);
	}
	if (p->parent != NULL && p->parent->reloptkind == RELOPT_BASEREL && p->parent->relid > 0)
	{
		const RangeTblEntry *rte = safe_rte_fetch(root, p->parent->relid);

		if (rte != NULL && rte->rtekind == RTE_CTE)
			return cte_touches_sift(root, rte);
		if (allow_base_rel)
			return rte_touches_sift(root, p->parent->relid);
	}
	return false;
}

static bool
output_has_native_sift_agg(const RelOptInfo *rel)
{
	for (int pass = 0; pass < 2; pass++)
		foreach_ptr(Path, p, pass == 0 ? rel->pathlist : rel->partial_pathlist)
		{
			while (p != NULL && !IsA(p, CustomPath))
				p = IsA(p, GatherPath) ? ((const GatherPath *) p)->subpath
					: IsA(p, GatherMergePath) ? ((const GatherMergePath *) p)->subpath
					: IsA(p, ProjectionPath) ? ((const ProjectionPath *) p)->subpath
					: IsA(p, SortPath) ? ((const SortPath *) p)->subpath : NULL;
			if (p != NULL && sift_is_agg_path((const CustomPath *) p))
				return true;
		}
	return false;
}

bool
sift_agg_path_has_sift_op(PlannerInfo *root, const Path *p)
{
	return path_has_sift_impl(root, p, false);
}

bool
sift_agg_path_has_sift(PlannerInfo *root, const Path *p)
{
	return path_has_sift_impl(root, p, true);
}

/* ---- planner ---- */

typedef struct BaggPlanItem
{
	SiftAggKind kind;
	Aggref	   *ref;
	Expr	   *arg;			/* NULL for count(*) without filter */
	Expr	   *filter;			/* NULL if no FILTER */
	Oid			arg_typid;
	Oid			restype;
	bool		is_gen;
} BaggPlanItem;

typedef struct BaggPlan
{
	PlannerInfo *root;
	const Path *in_path;
	List	   *keys;			/* Expr* for each GROUP BY key */
	int			naggs;
	BaggPlanItem aggs[BAGG_MAX_AGGS];
	bool		ok;
} BaggPlan;

/* Verify every Var in node n is available in the child path's pathtarget */
typedef struct VarCheck
{
	const PathTarget *target;
	bool		ok;
} VarCheck;

static bool
vars_in_target_walker(Node *n, VarCheck *vc)
{
	if (n == NULL || !vc->ok)
		return false;
	if (list_member(vc->target->exprs, n))
		return false;
	if (IsA(n, Var))
	{
		const Var  *v = (const Var *) n;

		if (v->varlevelsup != 0 || !sift_agg_target_has(vc->target, v))
			vc->ok = false;
		return false;
	}
	if (IsA(n, SubLink) || IsA(n, SubPlan) || IsA(n, Aggref) || IsA(n, WindowFunc) || IsA(n, PlaceHolderVar) ||
		(IsA(n, Param) && ((const Param *) n)->paramkind == PARAM_EXEC))
	{
		vc->ok = false;
		return false;
	}
	return expression_tree_walker(n, vars_in_target_walker, vc);
}

static bool
expr_resolvable(const PathTarget *target, Node *n)
{
	VarCheck	vc = {.target = target, .ok = true};

	if (n == NULL)
		return true;
	if (contain_volatile_functions(n))
		return false;
	vars_in_target_walker(n, &vc);
	return vc.ok;
}

static bool
classify_agg(BaggPlan *bp, Aggref *a, BaggPlanItem *out)
{
	SiftAggKind kind;
	Oid			arg_typid = InvalidOid;
	Expr	   *arg = NULL;
	bool		is_gen = false;

	if (a->agglevelsup != 0 || a->aggkind != AGGKIND_NORMAL || a->aggorder != NIL ||
		a->aggdirectargs != NIL || a->aggvariadic)
		return false;
	if (a->aggfilter != NULL && !expr_resolvable(bp->in_path->pathtarget, (Node *) a->aggfilter))
		return false;
	{
		Aggref		plain = *a;

		plain.aggfilter = NULL;
		if (!sift_agg_agg_kind(&plain, &kind))
			return false;
	}
	if (kind == SAGG_COUNT_STAR)
	{
		if (a->aggfilter != NULL)
		{
			/* COUNT(*) FILTER (WHERE cond) -> SAGG_COUNT over filtered dummy int8 */
			kind = SAGG_COUNT;
			arg_typid = INT8OID;
		}
	}
	else
	{
		if (list_length(a->args) != 1)
			return false;
		arg = ((TargetEntry *) linitial(a->args))->expr;
		if (!expr_resolvable(bp->in_path->pathtarget, (Node *) arg))
			return false;
		arg_typid = exprType((Node *) arg);
		if (kind == SAGG_COUNT_DISTINCT)
		{
			if (!sift_distinct_type_ok(arg_typid) || !sift_distinct_collation_ok(exprCollation((Node *) arg)))
				return false;
		}
		else if (kind == SAGG_COUNT)
		{
			/* COUNT(x) works for any type */
		}
		else if (kind == SAGG_SUM || kind == SAGG_AVG || kind == SAGG_MIN || kind == SAGG_MAX)
		{
			if (!sift_agg_type_native(arg_typid) || arg_typid == NUMERICOID)
			{
				if (arg_typid == NUMERICOID && a->aggdistinct == NIL)
					is_gen = true;
				else
					return false;
			}
			else if ((kind == SAGG_SUM || kind == SAGG_AVG) &&
					 (sift_agg_class(arg_typid) == SAGG_C_TEXT || sift_agg_class(arg_typid) == SAGG_C_BOOL))
				return false;
			else if ((kind == SAGG_MIN || kind == SAGG_MAX) && sift_agg_class(arg_typid) == SAGG_C_TEXT &&
					 !sift_text_bytes_equal(a->inputcollid))
				return false;
		}
		else if (kind == SAGG_BOOL_OR || kind == SAGG_BOOL_AND)
		{
			if (arg_typid != BOOLOID)
				return false;
		}
		else
			return false;
	}
	*out = (BaggPlanItem) {
		.kind = is_gen ? SAGG_GEN_PG : kind,
		.ref = a,
		.arg = arg,
		.filter = a->aggfilter,
		.arg_typid = arg_typid,
		.restype = a->aggtype,
		.is_gen = is_gen,
	};
	return true;
}

static bool
collect_aggs_walker(Node *n, BaggPlan *bp)
{
	if (n == NULL || !bp->ok)
		return false;
	if (IsA(n, Aggref))
	{
		Aggref	   *a = (Aggref *) n;

		for (int i = 0; i < bp->naggs; i++)
			if (equal(bp->aggs[i].ref, a))
				return false;
		if (bp->naggs >= BAGG_MAX_AGGS || !classify_agg(bp, a, &bp->aggs[bp->naggs]))
		{
			bp->ok = false;
			return false;
		}
		bp->naggs++;
		return false;
	}
	if (IsA(n, GroupingFunc) || IsA(n, WindowFunc))
	{
		bp->ok = false;
		return false;
	}
	return expression_tree_walker(n, collect_aggs_walker, bp);
}

/* Verify every expression outside Aggrefs reads only keys in bp->keys */
static bool
reads_only_keys_walker(Node *n, BaggPlan *bp)
{
	if (n == NULL || !bp->ok)
		return false;
	if (IsA(n, Aggref))
		return false;
	foreach_ptr(Node, k, bp->keys)
		if (equal(n, k))
			return false;
	if (IsA(n, Var))
	{
		bp->ok = false;
		return false;
	}
	return expression_tree_walker(n, reads_only_keys_walker, bp);
}

/* Rewrite child Vars in an expression to OUTER_VAR referring to child_tlist */
typedef struct RemapChild
{
	const List *tlist;
	bool		ok;
} RemapChild;

static Node *
remap_to_outer_var(Node *n, RemapChild *rc)
{
	if (n == NULL)
		return NULL;
	foreach_node(TargetEntry, tle, (List *) rc->tlist)
		if (!tle->resjunk && equal(tle->expr, n))
			return (Node *) makeVar(OUTER_VAR, tle->resno, exprType((Node *) tle->expr),
									exprTypmod((Node *) tle->expr), exprCollation((Node *) tle->expr), 0);
	if (IsA(n, Var))
	{
		const Var  *v = (const Var *) n;
		const int	resno = sift_agg_child_resno(rc->tlist, v);

		if (resno <= 0)
		{
			rc->ok = false;
			return n;
		}
		return (Node *) makeVar(OUTER_VAR, resno, v->vartype, v->vartypmod, v->varcollid, 0);
	}
	return expression_tree_mutator(n, remap_to_outer_var, rc);
}

static Plan *bagg_plan_path(PlannerInfo *root, RelOptInfo *rel, CustomPath *best, List *tlist, List *clauses, List *custom_plans);

const CustomPathMethods sift_agg_batch_agg_path_methods = {"Sift Batch Aggregate", bagg_plan_path, NULL};

void
sift_agg_batch_agg_paths(PlannerInfo *root, RelOptInfo *input_rel, RelOptInfo *output_rel, GroupPathExtraData *extra)
{
	const Path *in_path;
	BaggPlan	bp = {.root = root, .ok = true};
	List	   *having = extra != NULL ? (List *) extra->havingQual : NIL;
	List	   *group_exprs;
	List	   *scan_tlist = NIL;
	List	   *key_list = NIL;
	List	   *agg_items = NIL;
	double		groups;
	Cost		startup;
	double		direct_rows;
	CustomPath *cp;

	if (!sift_enable_agg || sift_planning_without_sift_agg || root->parse->commandType != CMD_SELECT || root->parse->groupingSets != NIL ||
		agg_query_has_rls(root) || root->qual_security_level > 0 ||
		root->parse->rowMarks != NIL || root->parse->hasWindowFuncs ||
		input_rel == NULL)
		return;
	in_path = input_rel->cheapest_total_path;
	if (in_path == NULL || in_path->param_info != NULL)
		return;
	/* Only offer over composable inputs (joins, subqueries, CTEs, Append/UNION ALL, or Sift paths), not raw single base heap tables */
	if (input_rel->reloptkind == RELOPT_BASEREL &&
		planner_rt_fetch(input_rel->relid, root)->rtekind == RTE_RELATION)
		return;
	if (!sift_agg_path_has_sift_op(root, in_path))
		return;
	if (list_length(in_path->pathtarget->exprs) > SIFT_PIPE_MAX_COLS)
		return;
	/* Never overshadow native single-table or star Sift Aggregate (serial or parallel) when already planned on output_rel */
	if (output_has_native_sift_agg(output_rel))
		return;

	bp.in_path = in_path;
	group_exprs = sift_agg_group_exprs_of(root);
	if (list_length(group_exprs) > BAGG_MAX_KEYS)
		return;
	foreach_ptr(Node, k, group_exprs)
	{
		if (!expr_resolvable(in_path->pathtarget, k))
			return;
		bp.keys = lappend(bp.keys, copyObject(k));
	}
	collect_aggs_walker((Node *) output_rel->reltarget->exprs, &bp);
	if (having != NIL)
		collect_aggs_walker((Node *) having, &bp);
	if (!bp.ok || (bp.keys == NIL && bp.naggs == 0))
		return;
	reads_only_keys_walker((Node *) output_rel->reltarget->exprs, &bp);
	if (having != NIL)
		reads_only_keys_walker((Node *) having, &bp);
	if (!bp.ok)
		return;

	foreach_ptr(Expr, k, bp.keys)
	{
		scan_tlist = lappend(scan_tlist, makeTargetEntry(copyObject(k), list_length(scan_tlist) + 1, NULL, false));
		key_list = lappend(key_list, copyObject(k));
	}
	for (int i = 0; i < bp.naggs; i++)
	{
		BaggPlanItem *it = &bp.aggs[i];
		List	   *meta = list_make4_int((int) it->kind, (int) it->arg_typid, (int) it->restype, it->is_gen ? 1 : 0);

		scan_tlist = lappend(scan_tlist, makeTargetEntry((Expr *) copyObject(it->ref), list_length(scan_tlist) + 1, NULL, false));
		agg_items = lappend(agg_items, list_make4(meta, copyObject(it->arg), copyObject(it->filter), copyObject(it->ref)));
	}

	groups = estimate_num_groups(root, bp.keys, in_path->rows, NULL, NULL);
	direct_rows = sift_agg_batch_path_rows(in_path);
	startup = in_path->total_cost + cpu_operator_cost * Max(list_length(bp.keys) + bp.naggs, 1) * 0.4 * in_path->rows +
		(cpu_tuple_cost + cpu_operator_cost * list_length(in_path->pathtarget->exprs)) * (in_path->rows - direct_rows);

	cp = makeNode(CustomPath);
	cp->path.pathtype = T_CustomScan;
	cp->path.parent = output_rel;
	cp->path.pathtarget = output_rel->reltarget;
#if PG_VERSION_NUM >= 180000
	cp->path.disabled_nodes = in_path->disabled_nodes;
#endif
	cp->path.rows = groups;
	cp->path.startup_cost = startup;
	cp->path.total_cost = startup + cpu_tuple_cost * 0.5 * groups;
	cp->path.parallel_safe = false;
	cp->custom_paths = list_make1((Path *) in_path);
	cp->custom_private = list_make4(scan_tlist, key_list, agg_items, copyObject(having));
	cp->methods = &sift_agg_batch_agg_path_methods;
	sift_agg_force_price(&cp->path);
	add_path(output_rel, &cp->path);
}

static Plan *
bagg_plan_path(PlannerInfo *root, RelOptInfo *rel, CustomPath *best, List *tlist, List *clauses, List *custom_plans)
{
	CustomScan *cs = makeNode(CustomScan);
	const List *priv = best->custom_private;
	const Plan *child = linitial(custom_plans);
	List	   *scan_tlist = linitial(priv);
	List	   *keys_in = lsecond(priv);
	List	   *aggs_in = lthird(priv);
	List	   *having = lfourth(priv);
	List	   *keys_out = NIL;
	List	   *aggs_out = NIL;

	foreach_ptr(Node, k, keys_in)
	{
		RemapChild	rc = {.tlist = child->targetlist, .ok = true};
		Node	   *mapped = remap_to_outer_var(copyObject(k), &rc);
		int			direct_resno = 0;

		if (IsA(mapped, Var) && ((Var *) mapped)->varno == OUTER_VAR)
			direct_resno = ((Var *) mapped)->varattno;
		keys_out = lappend(keys_out, list_make3(makeInteger(direct_resno), makeInteger((int) exprCollation(k)), mapped));
	}
	int			agg_idx = 0;

	foreach_ptr(List, item, aggs_in)
	{
		List	   *meta = linitial(item);
		Node	   *arg = lsecond(item);
		Node	   *filt = lthird(item);
		Aggref	   *ref = lfourth(item);
		RemapChild	rc = {.tlist = child->targetlist, .ok = true};
		Node	   *marg = arg != NULL ? remap_to_outer_var(copyObject(arg), &rc) : NULL;
		Node	   *mfilt = filt != NULL ? remap_to_outer_var(copyObject(filt), &rc) : NULL;
		int			direct_resno = 0;
		Aggref	   *gen_ref = NULL;

		if (marg != NULL && IsA(marg, Var) && ((Var *) marg)->varno == OUTER_VAR)
			direct_resno = ((Var *) marg)->varattno;
		if (lfourth_int(meta) != 0)
		{
			Oid			atyp = (Oid) lsecond_int(meta);

			gen_ref = copyObject(ref);
			gen_ref->aggfilter = NULL;
			gen_ref->args = list_make1(makeTargetEntry((Expr *) makeVar(1, agg_idx + 1, atyp, -1, InvalidOid, 0), 1, NULL, false));
		}
		aggs_out = lappend(aggs_out, list_make5(meta, makeInteger(direct_resno), marg, mfilt, gen_ref));
		agg_idx++;
	}

	cs->scan.plan.targetlist = tlist;
	cs->scan.plan.qual = having;
	cs->scan.scanrelid = 0;
	cs->flags = best->flags;
	cs->custom_plans = custom_plans;
	cs->custom_scan_tlist = scan_tlist;
	cs->custom_private = list_make3(keys_out, aggs_out, makeInteger((int) Min(best->path.rows, (double) INT_MAX)));
	cs->methods = &sift_agg_batch_agg_plan_methods;
	return &cs->scan.plan;
}

/* ---- executor ---- */

typedef struct BaggColEval
{
	int			direct_resno;	/* > 0: direct column index (1-based) in child SiftPipeBatch */
	Oid			typid;
	int16		typlen;
	bool		typbyval;
	SiftVecType vtype;
	ExprState  *expr;			/* non-NULL when computed expression */
	Bitmapset  *expr_cols;		/* 0-based child cols referenced by expr */
	int			filter_idx;		/* >= 0: index into BaggState.filters; -1: unfiltered */
	bool		is_count_filt;	/* COUNT(*) FILTER (WHERE ...) */
	SiftVec		vec;
	void	   *data;
	uint64	   *valid;
} BaggColEval;

typedef struct BaggState
{
	CustomScanState css;
	PlanState  *child;
	SiftBatchPuller puller;
	SiftPipeBatch in_batch;
	SiftBatchEmitter emitter;
	TupleTableSlot *in_slot;
	MemoryContext run_cx;
	MemoryContext eval_cx;
	SiftAggSpec spec;
	SiftAggGroup *group;
	int			nkeys;
	int			naggs;
	int			nfilters;
	SiftBatchFilter filters[BAGG_MAX_AGGS];
	Bitmapset  *filter_cols;
	BaggColEval keys[BAGG_MAX_KEYS];
	BaggColEval aggs[BAGG_MAX_AGGS];
	SiftVec    *keyvec[BAGG_MAX_KEYS];
	SiftVec    *argvec[BAGG_MAX_AGGS * 2];
	bool		ran;
	uint64		rows_in;
	uint64		groups_out;
} BaggState;

static int
register_filter(BaggState *st, Expr *filt, PlanState *ps)
{
	for (int f = 0; f < st->nfilters; f++)
		if (equal(st->filters[f].node, filt))
			return f;
	{
		const int	f = st->nfilters++;

		st->filters[f].node = (Node *) filt;
		st->filters[f].state = ExecInitExpr(filt, ps);
		st->filter_cols = bms_add_members(st->filter_cols, sift_batch_outer_cols((Node *) filt));
		return f;
	}
}

static void
init_col_eval(BaggState *st, BaggColEval *ce, MemoryContext cx, Oid typid, int direct_resno, Expr *expr, Expr *filt,
			  bool is_count_filt, bool force_datum, PlanState *ps)
{
	const SiftVecType vt = (force_datum || !OidIsValid(typid) || !sift_agg_type_native(typid)) ? SVEC_DATUM : sift_agg_result_vec_type(typid);
	const size_t csz = sift_vec_cell_size(vt);

	memset(ce, 0, sizeof(*ce));
	ce->direct_resno = direct_resno;
	ce->typid = typid;
	ce->vtype = vt;
	ce->filter_idx = -1;
	ce->is_count_filt = is_count_filt;
	if (OidIsValid(typid))
		get_typlenbyval(typid, &ce->typlen, &ce->typbyval);
	if (direct_resno == 0 && expr != NULL)
	{
		ce->expr = ExecInitExpr(expr, ps);
		ce->expr_cols = sift_batch_outer_cols((Node *) expr);
	}
	if (filt != NULL)
		ce->filter_idx = register_filter(st, filt, ps);
	if (direct_resno == 0 || filt != NULL || force_datum || is_count_filt)
	{
		ce->data = MemoryContextAllocAligned(cx, SIFT_VEC_LEN * csz + SIFT_VEC_PAD, SIFT_VEC_ALIGN, MCXT_ALLOC_ZERO);
		ce->valid = MemoryContextAllocZero(cx, SIFT_VEC_WORDS * sizeof(uint64));
		ce->vec = (SiftVec) {
			.data = ce->data,
			.valid = ce->valid,
			.len = 0,
			.all_valid = false,
			.dense = true,
			.type = vt,
			.typid = vt == SVEC_DATUM ? typid : InvalidOid,
			.typlen = ce->typlen,
			.typbyval = ce->typbyval,
		};
	}
}

static SiftVec *
eval_batch_col(BaggState *st, BaggColEval *ce, const SiftPipeBatch *b)
{
	ExprContext *ecxt = st->css.ss.ps.ps_ExprContext;
	const uint16 n = b->nrows;
	const uint32 nwords = (n + 63) / 64;
	const uint64 *active_mask = ce->filter_idx >= 0 ? st->filters[ce->filter_idx].mask : (b->sel->all_active ? NULL : b->sel->mask);

	if (ce->direct_resno > 0 && !ce->is_count_filt && b->col[ce->direct_resno - 1].type == ce->vtype)
	{
		const SiftVec *src = &b->col[ce->direct_resno - 1];

		if (ce->filter_idx < 0)
			return (SiftVec *) src;
		ce->vec = *src;
		ce->vec.valid = ce->valid;
		ce->vec.all_valid = false;
		for (uint32 w = 0; w < nwords; w++)
			ce->valid[w] = (src->all_valid ? ~UINT64CONST(0) : src->valid[w]) & active_mask[w];
		return &ce->vec;
	}

	memset(ce->valid, 0, SIFT_VEC_WORDS * sizeof(uint64));
	ce->vec.data = ce->data;
	ce->vec.valid = ce->valid;
	ce->vec.len = n;
	ce->vec.all_valid = false;
	ce->vec.dense = true;
	ce->vec.sel = NULL;
	ce->vec.type = ce->vtype;

	for (uint32 w = 0; w < nwords; w++)
	{
		uint64		bits = active_mask != NULL ? active_mask[w] :
			(w + 1 < nwords || (n & 63) == 0 ? ~UINT64CONST(0) : (UINT64CONST(1) << (n & 63)) - 1);

		for (; bits != 0; bits &= bits - 1)
		{
			const uint16 r = (uint16) (w * 64 + (uint32) __builtin_ctzll(bits));
			Datum		val = (Datum) 0;
			bool		isnull = false;

			if (ce->is_count_filt)
				val = Int64GetDatum(1);
			else if (ce->expr != NULL)
			{
				MemoryContext old;

				ResetExprContext(ecxt);
				old = MemoryContextSwitchTo(ecxt->ecxt_per_tuple_memory);
				sift_pipe_batch_slot_cols(b, r, ce->expr_cols, st->in_slot);
				ecxt->ecxt_outertuple = st->in_slot;
				val = ExecEvalExpr(ce->expr, ecxt, &isnull);
				MemoryContextSwitchTo(old);
			}
			else
				val = sift_agg_vec_datum(&b->col[ce->direct_resno - 1], r, ce->typid, 0, &isnull);

			if (isnull)
				continue;
			ce->valid[w] |= UINT64CONST(1) << (r & 63);
			sift_batch_put_value(ce->vtype, ce->data, r, val, ce->typid, ce->typbyval, ce->typlen, st->eval_cx);
		}
	}
	return &ce->vec;
}

static void
bagg_run(BaggState *st)
{
	EState	   *estate = st->css.ss.ps.state;
	MemoryContext old = MemoryContextSwitchTo(estate->es_query_cxt);

	st->run_cx = sift_mem_allocset_create(estate->es_query_cxt, "sift batch agg run");
	st->eval_cx = sift_mem_allocset_create(st->run_cx, "sift batch agg eval");
	st->group = sift_agg_group_new(&st->spec, st->run_cx, st->css.ss.ss_ScanTupleSlot->tts_tupleDescriptor);
	MemoryContextSwitchTo(old);

	while (sift_batch_pull(&st->puller, &st->in_batch))
	{
		CHECK_FOR_INTERRUPTS();
		if (st->in_batch.sel->n_active == 0)
			continue;
		MemoryContextReset(st->eval_cx);
		st->rows_in += st->in_batch.sel->n_active;
		if (st->nfilters > 0)
			sift_pipe_batch_eval_filters(&st->in_batch, st->css.ss.ps.ps_ExprContext, st->in_slot,
										 st->filter_cols, st->filters, st->nfilters);
		for (int k = 0; k < st->nkeys; k++)
			st->keyvec[k] = eval_batch_col(st, &st->keys[k], &st->in_batch);
		for (int j = 0; j < st->naggs; j++)
		{
			if (st->spec.agg[j].kind == SAGG_COUNT_STAR)
				st->argvec[j] = NULL;
			else
				st->argvec[j] = eval_batch_col(st, &st->aggs[j], &st->in_batch);
			st->argvec[st->naggs + j] = NULL;
		}
		MemoryContextSwitchTo(st->run_cx);
		sift_agg_group_update(st->group, st->in_batch.sel, st->keyvec, st->argvec);
		MemoryContextSwitchTo(old);
	}
	MemoryContextSwitchTo(st->run_cx);
	sift_agg_group_finish(st->group);
	st->ran = true;
	MemoryContextSwitchTo(old);
}

/* SiftBatchProducer callback: emit up to SIFT_VEC_LEN groups as a columnar SiftPipeBatch */
static bool
bagg_batch_next(void *ctx, SiftPipeBatch *out)
{
	BaggState  *st = (BaggState *) ctx;
	TupleTableSlot *scan_slot = st->css.ss.ss_ScanTupleSlot;
	ExprContext *ecxt = st->css.ss.ps.ps_ExprContext;
	ProjectionInfo *proj = st->css.ss.ps.ps_ProjInfo;
	ExprState  *qual = st->css.ss.ps.qual;

	if (!st->ran)
		bagg_run(st);
	sift_pipe_batch_reset(out);
	while (out->nrows < SIFT_VEC_LEN)
	{
		TupleTableSlot *res;

		CHECK_FOR_INTERRUPTS();
		ResetExprContext(ecxt);
		ExecClearTuple(scan_slot);
		if (!sift_agg_group_next(st->group, scan_slot->tts_values, scan_slot->tts_isnull))
			break;
		ExecStoreVirtualTuple(scan_slot);
		ecxt->ecxt_scantuple = scan_slot;
		if (qual != NULL && !ExecQual(qual, ecxt))
			continue;
		res = proj != NULL ? ExecProject(proj) : scan_slot;
		sift_pipe_batch_append_slot(out, res);
		st->groups_out++;
	}
	if (out->nrows == 0)
		return false;
	sift_pipe_batch_finalize(out);
	return true;
}

static void
bagg_batch_reset(void *ctx)
{
	BaggState  *st = (BaggState *) ctx;

	if (st->group != NULL)
		sift_agg_group_free(st->group);
	st->group = NULL;
	if (st->run_cx != NULL)
		MemoryContextDelete(st->run_cx);
	st->run_cx = st->eval_cx = NULL;
	st->ran = false;
	sift_batch_puller_reset(&st->puller);
	sift_batch_emitter_reset(&st->emitter);
}

static void
bagg_begin(CustomScanState *node, EState *estate, int eflags)
{
	BaggState  *st = (BaggState *) node;
	const CustomScan *cs = (const CustomScan *) node->ss.ps.plan;
	const List *priv = cs->custom_private;
	const List *keys_in = linitial(priv);
	const List *aggs_in = lsecond(priv);
	const int	est_groups = intVal(lthird(priv));
	TupleDesc	child_desc;
	int			k = 0,
				j = 0;

	st->child = ExecInitNode(linitial(cs->custom_plans), estate, eflags);
	node->custom_ps = list_make1(st->child);
	child_desc = ExecGetResultType(st->child);
	st->in_slot = MakeSingleTupleTableSlot(child_desc, &TTSOpsVirtual);
	sift_pipe_batch_init(&st->in_batch, estate->es_query_cxt, child_desc);
	sift_batch_puller_init(&st->puller, estate, st->child, estate->es_query_cxt);

	st->nkeys = list_length(keys_in);
	st->naggs = list_length(aggs_in);
	st->spec = (SiftAggSpec) {.nkeys = st->nkeys, .naggs = st->naggs, .groups_est = (uint32) Max(est_groups, 1)};
	st->spec.key = palloc0(Max(st->nkeys, 1) * sizeof(SiftAggCol));
	st->spec.agg = palloc0(Max(st->naggs, 1) * sizeof(SiftAggCall));

	foreach_ptr(List, item, keys_in)
	{
		const int	dres = intVal(linitial(item));
		const Oid	coll = (Oid) intVal(lsecond(item));
		Expr	   *expr = lthird(item);
		const Oid	typid = exprType((Node *) expr);

		st->spec.key[k] = (SiftAggCol) {.attno = k + 1, .typid = typid, .scale = sift_agg_type_native(typid) ? 0 : SIFT_AGG_SCALE_DATUM, .collid = coll};
		init_col_eval(st, &st->keys[k], estate->es_query_cxt, typid, dres, expr, NULL, false, false, &node->ss.ps);
		k++;
	}
	foreach_ptr(List, item, aggs_in)
	{
		const List *meta = linitial(item);
		const SiftAggKind kind = (SiftAggKind) linitial_int(meta);
		const Oid	arg_typid = (Oid) lsecond_int(meta);
		const Oid	restype = (Oid) lthird_int(meta);
		const bool	is_gen = lfourth_int(meta) != 0;
		const int	dres = intVal(lsecond(item));
		Expr	   *arg = lthird(item);
		Expr	   *filt = lfourth(item);
		Aggref	   *gen_ref = list_nth(item, 4);
		const bool	is_count_filt = (kind == SAGG_COUNT && arg == NULL && filt != NULL);

		st->spec.agg[j] = (SiftAggCall) {
			.kind = kind,
			.arg = {
				.attno = kind == SAGG_COUNT_STAR ? 0 : j + 1,
				.typid = arg_typid,
				.scale = (kind == SAGG_COUNT_STAR || !OidIsValid(arg_typid)) ? 0 :
						 ((is_gen || !sift_agg_type_native(arg_typid)) ? SIFT_AGG_SCALE_DATUM : 0),
			},
			.restype = restype,
		};
		if (is_gen)
			st->spec.genref = lappend(st->spec.genref, gen_ref);
		if (kind != SAGG_COUNT_STAR)
			init_col_eval(st, &st->aggs[j], estate->es_query_cxt, arg_typid, dres, arg, filt, is_count_filt, is_gen, &node->ss.ps);
		j++;
	}

	sift_batch_register(estate, &node->ss.ps, "SiftAgg", bagg_batch_next, bagg_batch_reset, st);
}

static TupleTableSlot *
bagg_next(ScanState *ss)
{
	BaggState  *st = (BaggState *) ss;
	TupleTableSlot *slot = ss->ss_ScanTupleSlot;

	if (!st->ran)
		bagg_run(st);
	ExecClearTuple(slot);
	if (!sift_agg_group_next(st->group, slot->tts_values, slot->tts_isnull))
		return NULL;
	st->groups_out++;
	return ExecStoreVirtualTuple(slot);
}

static bool bagg_recheck(ScanState *ss, TupleTableSlot *slot) { return true; }
static TupleTableSlot *bagg_exec(CustomScanState *node) { return ExecScan(&node->ss, bagg_next, bagg_recheck); }

static void
bagg_end(CustomScanState *node)
{
	BaggState  *st = (BaggState *) node;

	sift_batch_unregister(node->ss.ps.state, &node->ss.ps);
	if (st->group != NULL)
		sift_agg_group_free(st->group);
	st->group = NULL;
	if (st->run_cx != NULL)
		MemoryContextDelete(st->run_cx);
	st->run_cx = st->eval_cx = NULL;
	sift_batch_puller_free(&st->puller);
	sift_pipe_batch_free(&st->in_batch);
	sift_batch_emitter_free(&st->emitter);
	ExecDropSingleTupleTableSlot(st->in_slot);
	ExecEndNode(st->child);
}

static void
bagg_rescan(CustomScanState *node)
{
	BaggState  *st = (BaggState *) node;

	sift_agg_rescan_child(&node->ss.ps, st->child);
	bagg_batch_reset(st);
}

static void
bagg_explain(CustomScanState *node, List *ancestors, ExplainState *es)
{
	BaggState  *st = (BaggState *) node;

	ExplainPropertyText("Batch Input", st->puller.prod != NULL ? st->puller.prod->kind :
						st->puller.arm_pullers != NULL ? "SiftUnion" : "Adapter", es);
	if (es->analyze && st->ran)
	{
		ExplainPropertyInteger("Input Rows", NULL, (int64) st->rows_in, es);
		ExplainPropertyInteger("Direct Batches", NULL, (int64) st->puller.batches_direct, es);
		if (st->nfilters > 0)
			ExplainPropertyInteger("Shared Filters", NULL, st->nfilters, es);
	}
}

static const CustomExecMethods bagg_exec_methods = {
	.CustomName = "Sift Batch Aggregate", .BeginCustomScan = bagg_begin, .ExecCustomScan = bagg_exec,
	.EndCustomScan = bagg_end, .ReScanCustomScan = bagg_rescan, .ExplainCustomScan = bagg_explain,
};

static Node *
bagg_create_state(CustomScan *cscan)
{
	BaggState  *st = (BaggState *) newNode(sizeof(BaggState), T_CustomScanState);

	st->css.methods = &bagg_exec_methods;
	st->css.slotOps = &TTSOpsVirtual;
	return (Node *) st;
}

const CustomScanMethods sift_agg_batch_agg_plan_methods = {"Sift Batch Aggregate", bagg_create_state};
