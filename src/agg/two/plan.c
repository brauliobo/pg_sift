/*
 * agg/two/plan.c - the path of Sift Two-Level Aggregate (agg/two/two.h): the outer statement reads one sub-select, or a UNION ALL of them, whose arms PostgreSQL planned as Sift Aggregate
 * aggregates of the same tables, each grouped by a unique row id. The outer keys and aggregates are compiled over inputs, the expressions of a cell the node computes for every
 * cell; the arms are the subquery scans of their Sift Aggregate paths.
 */
/* check-memory: allow-allocs every array here follows the arms, keys and aggregates of one statement, not the rows of the table */
#include "postgres.h"

#include <math.h>

#include "access/nbtree.h"
#include "catalog/pg_aggregate.h"
#include "catalog/pg_namespace_d.h"
#include "catalog/pg_proc.h"
#include "catalog/pg_type_d.h"
#include "executor/nodeHash.h"
#include "miscadmin.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/clauses.h"
#include "optimizer/cost.h"
#include "optimizer/optimizer.h"
#include "optimizer/pathnode.h"
#include "optimizer/paths.h"
#include "optimizer/planmain.h"
#include "optimizer/tlist.h"
#include "parser/parse_agg.h"
#include "parser/parsetree.h"
#include "port/pg_bitutils.h"
#include "utils/lsyscache.h"
#include "utils/selfuncs.h"
#include "utils/syscache.h"

#include "agg/plan_id.h"
#include "agg/cost/card.h"
#include "agg/cost/cost.h"
#include "agg/cost/model.h"
#include "agg/datum.h"
#include "agg/ext.h"
#include "agg/gen/gen.h"
#include "agg/ht/generic.h"
#include "agg/ht/ht.h"
#include "agg/plan/ast.h"
#include "agg/plan/int.h"
#include "agg/refuse.h"
#include "agg/safety.h"
#include "agg/scope/route.h"
#include "agg/settings.h"
#include "agg/two/int.h"
#include "agg/two/plan_int.h"
#include "agg/two/two.h"
#include "agg/vexpr.h"
#include "core/compat.h"
#include "core/store/ops.h"

static Plan *two_plan_path(PlannerInfo *root, RelOptInfo *rel, CustomPath *best, List *tlist, List *clauses, List *custom_plans);

const CustomPathMethods sift_agg_two_path_methods = {"Sift Two-Level Aggregate", two_plan_path, NULL};

static bool
refused(TwoPlan *t, char *why)
{
	if (t->why == NULL)
		t->why = why;
	return false;
}

bool
sift_two_has_phv(Node *n, void *context)
{
	if (n == NULL)
		return false;
	if (IsA(n, PlaceHolderVar))
		return true;
	return expression_tree_walker(n, sift_two_has_phv, context);
}

static const Path *
unwrap_arm_agg(const Path *p)
{
	while (p != NULL)
	{
		if (IsA(p, ProjectionPath))
			p = ((const ProjectionPath *) p)->subpath;
		else if (IsA(p, LimitPath))
			p = ((const LimitPath *) p)->subpath;
		else if (IsA(p, SortPath))
			p = ((const SortPath *) p)->subpath;
		else if (IsA(p, IncrementalSortPath))
			p = ((const IncrementalSortPath *) p)->spath.subpath;
		else
			break;
	}
	return p;
}

/* The cheapest non-parallel arm path, preferring a Sift Aggregate path (under any projection/sort/limit) */
static Path *
arm_agg_path(PlannerInfo *sub, bool *is_sift)
{
	Path	   *best_sift = NULL;
	Path	   *best_any = NULL;

	*is_sift = false;
	foreach_ptr(Path, p, fetch_upper_rel(sub, UPPERREL_FINAL, NULL)->pathlist)
	{
		const Path *q;

		if (p->param_info != NULL || p->parallel_aware)
			continue;
		q = unwrap_arm_agg(p);
		if (IsA(q, CustomPath) && ((const CustomPath *) q)->methods == sift_agg_group_methods())
		{
			if (best_sift == NULL || p->total_cost < best_sift->total_cost)
				best_sift = p;
		}
		else if (best_any == NULL || p->total_cost < best_any->total_cost)
			best_any = p;
	}
	if (best_sift != NULL)
	{
		*is_sift = true;
		return best_sift;
	}
	return best_any;
}

/*
 * The target of the subquery scan of an arm: the columns of the FROM item in order, as the arm's rel names them (cols). When the arm's statement has no other column, setrefs.c
 * removes the scan and the node reads the cells from the arm itself: the scan costs nothing (trivial_pathtarget)
 */
static PathTarget *
cell_target(PlannerInfo *root, List *vars)
{
	PathTarget *target = create_empty_pathtarget();

	foreach_ptr(Expr, v, vars)
		add_column_to_pathtarget(target, v, 0);
	return set_pathtarget_cost_width(root, target);
}

static bool
add_arm(TwoPlan *t, RelOptInfo *rel, List *vars)
{
	TwoArm		a = {.rel = rel,.sub = rel->subroot};
	const Query *q;
	Path	   *path;
	bool		is_sift = false;

	if (rel->subroot == NULL || IS_DUMMY_REL(rel) || rel->lateral_relids != NULL)
		return refused(t, psprintf("arm %d is not a sub-select the outer statement reads alone", t->narms + 1));
	q = a.sub->parse;
	if ((q->groupClause == NIL && !q->hasAggs) || q->groupingSets != NIL || q->distinctClause != NIL ||
		q->hasWindowFuncs || q->hasTargetSRFs || q->setOperations != NULL)
		return refused(t, psprintf("arm %d is not an aggregate (it has DISTINCT, windows, grouping sets or no GROUP BY)", t->narms + 1));
	/* Respect PostgreSQL's bare OFFSET 0 optimization fence (no LIMIT) and unordered LIMIT arms */
	if (q->limitCount == NULL && q->limitOffset != NULL && IsA(q->limitOffset, Const) &&
		!((const Const *) q->limitOffset)->constisnull && DatumGetInt64(((const Const *) q->limitOffset)->constvalue) == 0)
		return refused(t, psprintf("arm %d has an OFFSET 0 optimization fence", t->narms + 1));
	if (q->limitCount != NULL && q->sortClause == NIL)
		return refused(t, psprintf("arm %d has LIMIT without ORDER BY", t->narms + 1));
	if ((path = arm_agg_path(a.sub, &is_sift)) == NULL)
		return refused(t, psprintf("arm %d has no usable aggregate path", t->narms + 1));
	if (is_sift)
		t->candidate = true;
	a.id = sift_two_row_id(a.sub);
	foreach_ptr(Var, v, vars)
	{
		const TargetEntry *te = get_tle_by_resno(q->targetList, v->varattno);

		if (te == NULL)
			return refused(t, psprintf("arm %d is not a sub-select the outer statement reads alone", t->narms + 1));
		a.cols = lappend(a.cols, te->expr);
	}
	a.path = &create_subqueryscan_path(t->root, rel, path, list_length(a.sub->processed_tlist) == t->ncols, NIL, NULL)->path;
	a.path->pathtarget = cell_target(t->root, vars);
	a.path->rows = path->rows;
	if (t->narms == t->arm_capacity)
	{
		t->arm_capacity = Max(t->arm_capacity * 2, 1);
		t->arm = t->arm != NULL ? repalloc_array(t->arm, TwoArm, t->arm_capacity) : palloc_array(TwoArm, t->arm_capacity);
	}
	t->arm[t->narms++] = a;
	return true;
}

/* the Vars of rel that are the columns 1..ncols of the FROM item */
static List *
arm_vars(TwoPlan *t)
{
	List	   *vars = NIL;

	for (int c = 1; c <= t->ncols; c++)
	{
		const TargetEntry *te = get_tle_by_resno(t->rel->subroot->parse->targetList, c);

		vars = lappend(vars, makeVar(t->srti, c, exprType((Node *) te->expr), exprTypmod((Node *) te->expr), exprCollation((Node *) te->expr), 0));
	}
	return vars;
}

static bool
collect_arms(TwoPlan *t, Index parent_rti, List *parent_vars, Bitmapset **visited)
{
	bool		found = false;

	check_stack_depth();
	if (bms_is_member(parent_rti, *visited))
		return refused(t, pstrdup("the UNION ALL arms contain a cycle"));
	*visited = bms_add_member(*visited, parent_rti);
	foreach_node(AppendRelInfo, ai, t->root->append_rel_list)
	{
		const RangeTblEntry *child_rte;
		RelOptInfo *child;
		List	   *child_vars = NIL;

		if (ai->parent_relid != parent_rti)
			continue;
		found = true;
		if (ai->child_relid < 1 || ai->child_relid >= t->root->simple_rel_array_size)
			return refused(t, psprintf("arm %d is not a sub-select the outer statement reads alone", t->narms + 1));
		child_rte = planner_rt_fetch(ai->child_relid, t->root);
		child = t->root->simple_rel_array[ai->child_relid];
		if (child_rte->rtekind != RTE_SUBQUERY || child == NULL || IS_DUMMY_REL(child) || child->lateral_relids != NULL)
			return refused(t, psprintf("arm %d is not a sub-select the outer statement reads alone", t->narms + 1));
		if (parent_vars == NIL)
		{
			if (list_length(ai->translated_vars) < t->ncols)
				return refused(t, psprintf("arm %d is not a sub-select the outer statement reads alone", t->narms + 1));
			for (int c = 1; c <= t->ncols; c++)
			{
				Node	   *tv = list_nth(ai->translated_vars, c - 1);

				if (!IsA(tv, Var) || ((const Var *) tv)->varno != ai->child_relid || ((const Var *) tv)->varattno <= 0)
					return refused(t, psprintf("arm %d is not a sub-select the outer statement reads alone", t->narms + 1));
				child_vars = lappend(child_vars, tv);
			}
		}
		else
		{
			foreach_ptr(Var, pv, parent_vars)
			{
				Node	   *tv;

				if (pv->varattno < 1 || pv->varattno > list_length(ai->translated_vars))
					return refused(t, psprintf("arm %d is not a sub-select the outer statement reads alone", t->narms + 1));
				tv = list_nth(ai->translated_vars, pv->varattno - 1);
				if (!IsA(tv, Var) || ((const Var *) tv)->varno != ai->child_relid || ((const Var *) tv)->varattno <= 0)
					return refused(t, psprintf("arm %d is not a sub-select the outer statement reads alone", t->narms + 1));
				child_vars = lappend(child_vars, tv);
			}
		}
		if (child_rte->inh)
		{
			if (!collect_arms(t, ai->child_relid, child_vars, visited))
				return false;
		}
		else if (!add_arm(t, child, child_vars))
			return false;
	}
	return found && t->narms > 0;
}

static bool
arms_of(TwoPlan *t)
{
	const RangeTblEntry *rte = planner_rt_fetch(t->srti, t->root);
	Bitmapset  *visited = NULL;
	bool		found;

	t->ncols = list_length(rte->eref->colnames);
	if (!rte->inh)
		return add_arm(t, t->rel, arm_vars(t)) && t->candidate;
	found = collect_arms(t, t->srti, NIL, &visited);
	bms_free(visited);
	return found && t->candidate;
}

/* e with each placeholder that no outer join nulls (one the grouping sets mark) as its expression: the node computes it for every cell and the sets null the keys themselves */
Node *
sift_two_phvs(Node *n, TwoPlan *t)
{
	const PlaceHolderVar *phv = (const PlaceHolderVar *) n;

	if (n == NULL)
		return NULL;
	if (IsA(n, PlaceHolderVar) && (!bms_overlap(phv->phnullingrels, t->root->outer_join_rels) ||
								   (agg_node_null_on_null((Node *) phv->phexpr) && sift_two_side(t, (Node *) phv->phexpr) == 0)))
		return sift_two_phvs((Node *) phv->phexpr, t);
	return expression_tree_mutator(n, sift_two_phvs, t);
}

/* the input that e is (a new one when no other is equal): its column of the spec */
static int
input_of(TwoPlan *t, Expr *e)
{
	e = (Expr *) sift_two_phvs((Node *) e, t);
	foreach_ptr(Expr, in, t->inputs)
		if (equal(in, e))
			return foreach_current_index(in) + 1;
	t->inputs = lappend(t->inputs, e);
	return list_length(t->inputs);
}

/* an expression the node computes over a cell: columns of the FROM item, no aggregate, sub-plan, parameter of another node or volatile function */
static bool
sift_two_cell_expr(TwoPlan *t, Node *e)
{
	e = sift_two_phvs(e, t);
	if (sift_two_has_phv(e, NULL))
		return false;
	foreach_node(Var, v, pull_var_clause(e, PVC_RECURSE_AGGREGATES | PVC_RECURSE_WINDOWFUNCS | PVC_RECURSE_PLACEHOLDERS))
		if (sift_two_side(t, (Node *) v) < 0)
			return false;
	return agg_node_alone(e) && !contain_agg_clause(e) && !contain_window_function(e);
}

static SiftAggCol
input_col(TwoPlan *t, Expr *e)
{
	e = (Expr *) sift_two_phvs((Node *) e, t);
	const Oid	typid = getBaseType(exprType((Node *) e));

	return (SiftAggCol) {.attno = input_of(t, e),.typid = typid,.scale = sift_agg_type_native(typid) ? 0 : SIFT_AGG_SCALE_DATUM,.collid = exprCollation((Node *) e)};
}

/* a key: grouped by its bytes (a text whose collation tells no two strings of other bytes equal) or by the values a datum key interns */
static bool
compile_key(TwoPlan *t, Expr *e, SiftAggCol *k)
{
	if (!sift_two_cell_expr(t, (Node *) e))
		return false;
	*k = input_col(t, e);
	if (sift_agg_col_class(k) == SAGG_C_DATUM)
		return sift_genkey_supported(k->typid);
	return sift_agg_col_order_ok(k->typid, k->collid, false);
}

static bool
compile_keys(TwoPlan *t)
{
	const bool	sets = t->root->parse->groupingSets != NIL;

	t->spec->key = palloc(Max(list_length(t->group_exprs), 1) * sizeof(SiftAggCol));
	t->sorted = !sets && t->root->parse->sortClause != NIL;
	foreach_ptr(Expr, e, t->group_exprs)
	{
		const SortGroupClause *sgc = foreach_current_index(e) < list_length(t->root->processed_groupClause) ?
			list_nth_node(SortGroupClause, t->root->processed_groupClause, foreach_current_index(e)) : NULL;

		if (IsA(e, Const) && !((Const *) e)->constisnull && !sets)
			continue;
		if (t->spec->nkeys == SIFT_AGG_MAX_KEYS || !compile_key(t, e, &t->spec->key[t->spec->nkeys]))
			return refused(t, psprintf("the outer key %d is not one the node groups by", t->spec->nkeys + 1));
		t->spec->nkeys++;
		sift_agg_tlist_add(&t->scan_tlist, e, NULL, false);
		t->sorted &= sgc == NULL || OidIsValid(sgc->sortop);
		if (sgc != NULL)
			t->sort = lappend(t->sort, list_make4_int(t->spec->nkeys, (int) sgc->sortop, (int) exprCollation((Node *) e), sgc->nulls_first));
	}
	t->spec->constant_groups = t->spec->nkeys == 0 && t->root->parse->groupClause != NIL && !sets;
	return true;
}

static int
key_index_of(const TwoPlan *t, Index ref)
{
	foreach_node(SortGroupClause, sgc, t->root->processed_groupClause)
		if (sgc->tleSortGroupRef == ref)
			return foreach_current_index(sgc);
	return -1;
}

static bool
compile_sets(TwoPlan *t)
{
	List	   *sets = t->root->parse->groupingSets;

	t->spec->set_mask = palloc(Max(list_length(sets), 1) * sizeof(uint32));
	foreach_ptr(List, set, sets)
	{
		uint32		mask = 0;

		foreach_int(ref, set)
		{
			const int	k = key_index_of(t, ref);

			if (k < 0)
				return refused(t, pstrdup("a grouping set of the outer statement is not over its keys"));
			mask |= ((uint32) 1) << k;
		}
		t->spec->set_mask[t->spec->nsets++] = mask;
	}
	return true;
}

/* The argument of the aggregate as an input: a FILTER is the CASE that gives its argument where the clause holds (a strict aggregate skips the NULL of the others) */
static Expr *
agg_input(const Aggref *a, SiftAggKind *kind)
{
	Expr	   *arg = *kind == SAGG_COUNT_STAR ? (Expr *) makeBoolConst(true, false) : linitial_node(TargetEntry, a->args)->expr;

	if (a->aggfilter == NULL)
		return *kind == SAGG_COUNT_STAR ? NULL : arg;
	if (*kind == SAGG_COUNT_STAR)
		*kind = SAGG_COUNT;
	return (Expr *) sift_agg_case_when((Node *) a->aggfilter, (Node *) arg);
}

/* Aggregates over numeric/integers whose exact PostgreSQL behavior (display scale, NaN, Infinity, moments) SAGG_GEN_PG runs */
static bool
numeric_gen_agg(const Aggref *a)
{
	const char *name = get_func_name(a->aggfnoid);

	if (get_func_namespace(a->aggfnoid) != PG_CATALOG_NAMESPACE || name == NULL ||
		a->aggorder != NIL || a->aggkind != AGGKIND_NORMAL || a->aggvariadic ||
		list_length(a->args) != 1 || IsA(linitial_node(TargetEntry, a->args)->expr, RowExpr))
		return false;
	if (strcmp(name, "stddev") == 0 || strcmp(name, "stddev_samp") == 0 || strcmp(name, "stddev_pop") == 0 ||
		strcmp(name, "variance") == 0 || strcmp(name, "var_samp") == 0 || strcmp(name, "var_pop") == 0)
		return true;
	return a->aggdistinct != NIL && (strcmp(name, "min") == 0 || strcmp(name, "max") == 0);
}

static bool
compile_gen_agg(TwoPlan *t, Aggref *a, SiftAggCall *g, Expr *arg)
{
	Aggref	   *ref;

	if (a->aggsplit != AGGSPLIT_SIMPLE || (a->aggdistinct != NIL && list_length(a->aggdistinct) != 1))
		return false;
	g->kind = SAGG_GEN_PG;
	ref = copyObject(a);
	ref->aggfilter = NULL;
	linitial_node(TargetEntry, ref->args)->expr =
		(Expr *) makeVar(1, g->arg.attno, exprType((Node *) arg), exprTypmod((Node *) arg), exprCollation((Node *) arg), 0);
	t->spec->genref = lappend(t->spec->genref, ref);
	record_plan_function_dependency(t->root, a->aggfnoid);
	t->spec->agg[t->spec->naggs++] = *g;
	return true;
}

static bool
compile_agg(TwoPlan *t, Aggref *a)
{
	Aggref		plain = *a;
	SiftAggCall	g = {.restype = a->aggtype};
	Expr	   *arg;
	bool		gen = false;

	plain.aggfilter = NULL;
	if (a->agglevelsup != 0)
		return false;
	if (sift_agg_agg_kind(&plain, &g.kind))
	{
		if (g.kind == SAGG_ARG_MAX || g.kind == SAGG_ARG_MIN ||
			(g.kind != SAGG_COUNT_STAR && (list_length(a->args) != 1 || IsA(linitial_node(TargetEntry, a->args)->expr, RowExpr))))
			return false;
	}
	else if (numeric_gen_agg(&plain))
	{
		g.kind = SAGG_GEN_PG;
		gen = true;
	}
	else
		return false;
	if ((arg = agg_input(a, &g.kind)) != NULL)
	{
		const Oid	coll = exprCollation((Node *) arg);

		if (!sift_two_cell_expr(t, (Node *) arg))
			return false;
		g.arg = input_col(t, arg);
		if (gen)
		{
			if (g.arg.typid != NUMERICOID && g.arg.typid != INT2OID && g.arg.typid != INT4OID && g.arg.typid != INT8OID)
				return false;
			return compile_gen_agg(t, a, &g, arg);
		}
		if (!sift_agg_kind_takes(g.kind, g.arg.typid) ||
			!sift_agg_col_order_ok(g.arg.typid, coll, g.kind == SAGG_MIN || g.kind == SAGG_MAX))
			return false;
		if (!sift_agg_type_native(g.arg.typid))
		{
			if (g.arg.typid != NUMERICOID)
				return false;
			if (g.kind != SAGG_COUNT && g.kind != SAGG_COUNT_DISTINCT)
				return compile_gen_agg(t, a, &g, arg);
		}
		if (g.kind == SAGG_COUNT_DISTINCT)
			g.dist_fuse_key = sift_two_dist_fuse_key(t, a, g.arg.typid);
	}
	t->spec->agg[t->spec->naggs++] = g;
	return true;
}

static bool
compile_grouping(TwoPlan *t, GroupingFunc *gf)
{
	SiftAggFunc	f = {.nargs = list_length(gf->refs)};

	if (f.nargs > SIFT_AGG_MAX_KEYS || gf->agglevelsup != 0)
		return false;
	foreach_int(ref, gf->refs)
		if ((f.key[foreach_current_index(ref)] = key_index_of(t, ref)) < 0)
			return false;
	t->spec->func[t->spec->nfuncs] = f;
	t->spec->agg[t->spec->naggs++] = (SiftAggCall) {.kind = SAGG_GROUPING,.arg = {.attno = t->spec->nfuncs++},.restype = INT4OID};
	return true;
}

static bool
in_scan_tlist(const TwoPlan *t, const Node *n)
{
	foreach_node(TargetEntry, te, t->scan_tlist)
		if (equal(te->expr, n))
			return true;
	return false;
}

static bool
compile_aggs(TwoPlan *t, List *exprs)
{
	List	   *aggs = NIL;

	foreach_ptr(Node, n, pull_var_clause((Node *) exprs, PVC_INCLUDE_AGGREGATES | PVC_RECURSE_PLACEHOLDERS))
		if ((IsA(n, Aggref) || IsA(n, GroupingFunc)) && !list_member(aggs, n))
			aggs = lappend(aggs, n);
	t->spec->agg = palloc0(Max(list_length(aggs), 1) * sizeof(SiftAggCall));
	t->spec->func = palloc0(Max(list_length(aggs), 1) * sizeof(SiftAggFunc));
	foreach_ptr(Node, n, aggs)
	{
		if (in_scan_tlist(t, n))
			continue;
		if (IsA(n, Aggref) ? !compile_agg(t, (Aggref *) n) : !compile_grouping(t, (GroupingFunc *) n))
			return refused(t, psprintf("the outer aggregate %d is not one the node folds the cells into", foreach_current_index(n) + 1));
		sift_agg_tlist_add(&t->scan_tlist, (Expr *) n, NULL, false);
	}
	return true;
}

static bool
compile_outer(TwoPlan *t, RelOptInfo *output_rel, List *having)
{
	t->group_exprs = sift_agg_group_exprs_of(t->root);
	return compile_keys(t) && compile_sets(t) && compile_aggs(t, list_concat_copy(output_rel->reltarget->exprs, having));
}

static double
cheapest_total(const RelOptInfo *rel, double *rows)
{
	double		c = -1;

	foreach_ptr(Path, path, rel->pathlist)
		if (c < 0 || path->total_cost < c)
		{
			c = path->total_cost;
			*rows = path->rows;
		}
	return c;
}

static List *
relids_intlist(Relids r)
{
	List	   *l = NIL;
	int			i = -1;

	while ((i = bms_next_member(r, i)) >= 0)
		l = lappend_int(l, i);
	return l;
}

/* the outer dimensions of the plan (agg/two/int.h), NIL for none */
static List *
spine_private(const TwoPlan *t)
{
	List	   *dims = NIL;

	if (t->ndims == 0)
		return NIL;
	for (int d = 0; d < t->ndims; d++)
	{
		const TwoDim *dm = &t->dim[d];

		dims = lappend(dims, list_make5(makeInteger((int) dm->kind), relids_intlist(dm->rels), dm->cell_keys, dm->spine_keys,
										list_make4(dm->ops, dm->colls, dm->null_safe, dm->match_quals)));
	}
	return list_make2(dims, t->post_quals);
}

/* What the fold of the cells pays beyond its lookups: the conditions of the join to the dims on each joined cell, the HAVING of each group it folds (groups: those the HAVING keeps), and
 * the spill of the groups the hash memory does not hold */
static Cost
fold_cost(const TwoPlan *t, List *having, double cells, double groups)
{
	QualCost	join,
				test;
	double		need;
	List	   *jquals = list_copy(t->post_quals);

	for (int d = 0; d < t->ndims; d++)
		jquals = list_concat(jquals, list_copy(t->dim[d].match_quals));
	cost_qual_eval(&join, jquals, t->root);
	cost_qual_eval(&test, having, t->root);
	groups /= having == NIL ? 1.0 : Max(sift_agg_quals_sel(t->root, having, 0), 1.0 / Max(cells, 1.0));
	groups = Min(groups, Max(cells, 1.0));
	return join.startup + test.startup + cells * join.per_tuple + groups * test.per_tuple +
		sift_agg_group_spill_cost(t->spec, groups, cells, &need);
}

/*
 * The arms as they cost, and the fold of their cells into the outer groups: a hash lookup and a fold for each key and aggregate, as PostgreSQL's grouping prices them, without
 * the Append and the grouping node above the arms. An arm gives the cells its scan estimates (add_arm), not the rows PostgreSQL guesses of its sub-select (100 a call of a function that
 * returns a set); the rows of the join to the spine scale with them
 */
static bool
two_gen_can_spill(const SiftAggSpec *spec)
{
	if (spec->nkeys == 0)
		return false;
	for (int s = 0; s < spec->nsets; s++)
		if (spec->set_mask[s] == 0)
			return false;
	foreach_node(Aggref, a, spec->genref)
	{
		HeapTuple	tup;
		Form_pg_aggregate ag;
		Oid			input_types[FUNC_MAX_ARGS];
		Oid			transtype;
		bool		ok;

		if (a->aggdistinct != NIL || a->aggorder != NIL || a->aggkind != AGGKIND_NORMAL)
			return false;
		tup = SearchSysCache1(AGGFNOID, ObjectIdGetDatum(a->aggfnoid));
		SIFT_INVARIANT(HeapTupleIsValid(tup), "cache lookup failed for aggregate %u", a->aggfnoid);
		ag = (Form_pg_aggregate) GETSTRUCT(tup);
		transtype = resolve_aggregate_transtype(a->aggfnoid, ag->aggtranstype, input_types, get_aggregate_argtypes(a, input_types));
		ok = OidIsValid(ag->aggcombinefn) &&
			(transtype != INTERNALOID || (OidIsValid(ag->aggserialfn) && OidIsValid(ag->aggdeserialfn)));
		ReleaseSysCache(tup);
		if (!ok)
			return false;
	}
	return true;
}

static int32
input_avg_width(const TwoPlan *t, const Expr *e, Oid typid)
{
	int32		w = get_typavgwidth(typid, exprTypmod((Node *) e));
	const Node *n = (const Node *) e;

	while (IsA(n, RelabelType))
		n = (const Node *) ((const RelabelType *) n)->arg;
	if (!IsA(n, Var))
		return w;
	{
		const Var  *v = (const Var *) n;
		const RelOptInfo *rel = v->varno > 0 && v->varno < t->root->simple_rel_array_size ? t->root->simple_rel_array[v->varno] : NULL;

		if (rel != NULL && v->varattno >= rel->min_attr && v->varattno <= rel->max_attr && rel->attr_widths[v->varattno - rel->min_attr] > 0)
			w = Max(w, rel->attr_widths[v->varattno - rel->min_attr]);
		if (v->varno == t->srti)
			for (int i = 0; i < t->narms; i++)
				if (v->varattno >= 1 && v->varattno <= list_length(t->arm[i].cols))
				{
					const Node *ce = list_nth(t->arm[i].cols, v->varattno - 1);

					while (IsA(ce, RelabelType))
						ce = (const Node *) ((const RelabelType *) ce)->arg;
					if (IsA(ce, Var))
					{
						const Var  *cv = (const Var *) ce;
						const RelOptInfo *sr = cv->varno > 0 && cv->varno < t->arm[i].sub->simple_rel_array_size ? t->arm[i].sub->simple_rel_array[cv->varno] : NULL;

						if (sr != NULL && cv->varattno >= sr->min_attr && cv->varattno <= sr->max_attr && sr->attr_widths[cv->varattno - sr->min_attr] > 0)
							w = Max(w, sr->attr_widths[cv->varattno - sr->min_attr]);
					}
				}
	}
	return w;
}

/* Whether the non-spillable generic aggregates of a two-level plan fit the hash memory limit without hitting ERROR 54000 */
static bool
two_gen_fits(const TwoPlan *t, double cells, double groups)
{
	const SiftAggSpec *spec = t->spec;
	int			keyed_sets = 0;
	bool		has_gen_key = false,
				has_dist = false;
	double		budget,
				avail,
				g_set,
				bytes;

	if (spec->nsets == 0)
		keyed_sets = spec->nkeys > 0 ? 1 : 0;
	else
		for (int s = 0; s < spec->nsets; s++)
			keyed_sets += spec->set_mask[s] != 0;
	for (int i = 0; i < spec->nkeys; i++)
		has_gen_key |= sift_agg_key_generic(spec, &spec->key[i]);
	for (int j = 0; j < spec->naggs; j++)
		has_dist |= sift_agg_kind_distinct(spec->agg[j].kind);
	budget = (double) get_hash_memory_limit();
	avail = budget - (has_dist ? Min(budget / 2.0, (double) work_mem * 1024.0) : 0.0);

	if (keyed_sets == 0)
		return 1024.0 + (double) list_length(spec->genref) * 8192.0 + (double) Max(spec->nsets, 1) * 128.0 <= avail &&
			sift_agg_gen_fits(spec, (double) Max(spec->nsets, 1));
	if (!has_gen_key)
	{
		const double pre_having = estimate_num_groups(t->root, t->group_exprs, Max(cells, 1.0), NULL, NULL) * Max(spec->nsets, 1);

		return sift_agg_gen_fits(spec, Max(groups, pre_having));
	}
	g_set = Max(Max(cells, 1.0), groups / keyed_sets);
	if (g_set >= (double) (1ULL << 30))
		return false;
	{
		const uint64 need_slots = Max((uint64) ceil(g_set * SIFT_HT_MAX_LOAD_DEN / SIFT_HT_MAX_LOAD_NUM), (uint64) SIFT_HT_MIN_SLOTS);
		const uint64 ht_cap = pg_nextpower2_64(need_slots);
		const uint64 grow_at = ht_cap * SIFT_HT_MAX_LOAD_NUM / SIFT_HT_MAX_LOAD_DEN;
		const uint64 ext_cap = spec->naggs > 1 ? pg_nextpower2_64(Max((uint64) ceil(g_set), (uint64) SIFT_HT_MIN_SLOTS)) : 0;
		const double ht_mult = ((uint64) ceil(g_set) + SIFT_VEC_LEN > grow_at) ? 3.0 : 1.0;
		const double set_bytes = ht_mult * (double) ht_cap * (sizeof(SiftAggSlot64) + 1) +
			(double) ext_cap * (double) spec->naggs * sizeof(AggAcc);
		const uint64 vcap = pg_nextpower2_64(Max((uint64) ceil(g_set), 64));
		const uint64 tslots = pg_nextpower2_64(Max((uint64) ceil(g_set * 2.0) + 1, 64));
		double		wide_per_group = 0;

		if (spec->nkeys > 1)
			for (int i = 0; i < spec->nkeys; i++)
			{
				const Expr *e = (const Expr *) list_nth(t->inputs, spec->key[i].attno - 1);
				const Oid	typid = getBaseType(exprType((Node *) e));

				wide_per_group += !sift_agg_key_generic(spec, &spec->key[i]) && sift_agg_class(typid) == SAGG_C_TEXT
					? 4.0 + (double) Max(input_avg_width(t, e, typid), 16)
					: (double) sizeof(int64);
			}
		bytes = (double) keyed_sets * (set_bytes + (spec->nkeys > 1 ? g_set * wide_per_group : 0.0));
		for (int i = 0; i < spec->nkeys; i++)
		{
			const Expr *e;
			Oid			typid;
			int16		typlen;
			bool		typbyval;
			int32		avgw;
			double		w,
						raw_w;

			if (!sift_agg_key_generic(spec, &spec->key[i]))
				continue;
			e = (const Expr *) list_nth(t->inputs, spec->key[i].attno - 1);
			typid = getBaseType(exprType((Node *) e));
			get_typlenbyval(typid, &typlen, &typbyval);
			avgw = input_avg_width(t, e, typid);
			w = typbyval ? 0.0 : (double) Max(avgw, 24);
			raw_w = (double) Max(avgw, 8);
			bytes += (double) SIFT_VEC_LEN * sizeof(int64) +
				g_set * w + (double) vcap * (sizeof(Datum) + sizeof(uint32)) + (double) tslots * sizeof(uint32) +
				(raw_w > 8.0 ? g_set * raw_w : 0.0) + (double) vcap * 24.0 + (double) tslots * sizeof(uint32);
		}
		bytes += 1024.0 + (double) list_length(spec->genref) * 8192.0 + g_set * (double) keyed_sets * 128.0;
	}
	return bytes <= avail;
}

/* how an arm reads its cells: a plan PostgreSQL runs, a scope summary, stored preaggregates, or raw granules of its index */
typedef enum TwoArmRead
{
	TWO_ARM_PG,
	TWO_ARM_SCOPE,
	TWO_ARM_STORED,
	TWO_ARM_RAW,
} TwoArmRead;

static TwoArmRead
two_arm_read(const Path *arm_path, bool has_row_id, const CustomPath **group, SiftAggSpec **ispec)
{
	const Path *p = arm_path;
	const SiftStoreOps *ops;

	*group = NULL;
	*ispec = NULL;
	if (p != NULL && IsA(p, SubqueryScanPath))
		p = ((const SubqueryScanPath *) p)->subpath;
	if (p != NULL && IsA(p, ProjectionPath))
		p = ((const ProjectionPath *) p)->subpath;
	if (p == NULL || !IsA(p, CustomPath) || ((const CustomPath *) p)->methods != sift_agg_group_methods() ||
		((const CustomPath *) p)->custom_private == NIL)
		return TWO_ARM_PG;
	*group = (const CustomPath *) p;
	if (!has_row_id)
		return TWO_ARM_RAW;
	*ispec = sift_agg_spec_unpack(linitial(((const CustomPath *) p)->custom_private), NULL);
	ops = sift_store_ops_for_oid((*ispec)->relid, (*ispec)->is_table);
	if ((*ispec)->route != NULL && (*ispec)->route->keys != NULL && OidIsValid((*ispec)->route->summary_oid) &&
		(*ispec)->ext != NULL && (*ispec)->ext->unnest &&
		ops != NULL && ops->jsonb != NULL && ops->jsonb->two_scope_level != NULL &&
		ops->jsonb->two_scope_eligible != NULL && ops->jsonb->two_scope_eligible(*ispec))
		return TWO_ARM_SCOPE;
	if (OidIsValid((*ispec)->derived_list_preagg) || OidIsValid((*ispec)->derived_preagg) ||
		((*ispec)->ext != NULL && (*ispec)->ext->unnest && ops != NULL && ops->preagg != NULL &&
		 ops->preagg->keeps_cubes != NULL && ops->preagg->keeps_cubes((*ispec)->relid, (*ispec)->is_table)))
		return TWO_ARM_STORED;
	return TWO_ARM_RAW;
}

static Cost
two_arm_cost(const Path *arm_path, TwoArmRead read, const CustomPath *cp, const SiftAggSpec *ispec, double *fold_cells)
{
	*fold_cells = arm_path->rows;
	switch (read)
	{
		case TWO_ARM_PG:
			return arm_path->total_cost;
		case TWO_ARM_SCOPE:
			*fold_cells = 1.0;
			return (SIFT_OPEN_F2_PART_OPS + 2.0 * SIFT_SCOPE_PAGE_OPS) * cpu_operator_cost;
		case TWO_ARM_STORED:
			{
				const SiftStoreOps *ops = sift_store_ops_for_oid(ispec->relid, ispec->is_table);
				double		stored = 0.0;

				if ((OidIsValid(ispec->derived_list_preagg) || OidIsValid(ispec->derived_preagg) || (ispec->ext != NULL && ispec->ext->unnest)) &&
					ops != NULL && ops->preagg != NULL && ops->preagg->stored_share != NULL)
					stored = ops->preagg->stored_share(ispec);
				if (stored > 0.0)
					*fold_cells = arm_path->rows * (1.0 - stored) + Max(arm_path->rows * stored / sift_f2_granule_rows(), 1.0);
				return Max(cp->path.total_cost - cp->path.rows * cpu_tuple_cost * (0.5 + 0.5 * stored), 0.0);
			}
		case TWO_ARM_RAW:
			break;
	}
	return Max(cp->path.total_cost - cp->path.rows * cpu_tuple_cost * 0.5, 0.0);
}

/*
 * arms with row ids over raw granules or stored preaggregates that one stream folds share its scan, unnest calls and lookup
 * probes (the stored ones stream whatever their preaggregates leave): they cost their richest arm once
 */
static bool
two_arms_stream(const SiftAggSpec *const *specs, int nspecs, int narms)
{
	const SiftStoreOps *ops = nspecs > 0 ? sift_store_ops_for_oid(specs[0]->relid, specs[0]->is_table) : NULL;

	return nspecs == narms && ops != NULL && ops->jsonb != NULL && ops->jsonb->two_stream_specs != NULL &&
		ops->jsonb->two_stream_specs(specs, nspecs);
}

static CustomPath *
build_two_path(TwoPlan *t, RelOptInfo *output_rel, List *having, double groups)
{
	CustomPath *cp;
	double		cells = 0,
				fold_cells = 0,
				pg_cells = 0,
				startup = 0;
	Cost		richest = 0;
	const SiftAggSpec *stream_specs[32];
	int			nstream = 0;
	List	   *arms = NIL;
	bool		sorted;
	bool		parallel_safe;

	sift_two_plan_sort(t);
	sorted = t->sorted && t->sort != NIL;
	parallel_safe = sift_two_outer_parallel_safe(t, output_rel, having);

	for (int i = 0; i < t->narms; i++)
	{
		double		arm_fold;
		const CustomPath *group;
		SiftAggSpec *ispec;
		const TwoArmRead read = two_arm_read(t->arm[i].path, t->arm[i].id != NIL, &group, &ispec);
		const Cost	arm_cost = two_arm_cost(t->arm[i].path, read, group, spec[i], &arm_fold);

		cells += t->arm[i].path->rows;
		pg_cells += t->arm[i].rel->rows;
		startup += arm_cost;
		richest = Max(richest, arm_cost);
		if ((read == TWO_ARM_RAW || read == TWO_ARM_STORED) && ispec != NULL && !group->path.parallel_aware && nstream < lengthof(stream_specs))
			stream_specs[nstream++] = ispec;
		fold_cells += arm_fold;
		parallel_safe &= t->arm[i].path->parallel_safe;
		arms = lappend(arms, t->arm[i].path);
	}
	startup = (two_arms_stream(stream_specs, nstream, t->narms) ? richest : Max(startup - sift_agg_two_shared_savings(arms), 0.0)) +
		sift_agg_two_dim_cost(arms);
	for (int d = 0; d < t->ndims; d++)
	{
		const int	npairs = list_length(t->dim[d].cell_keys);

		startup += t->dim[d].path->total_cost + (t->dim[d].path->rows + fold_cells) * cpu_operator_cost * npairs;
		parallel_safe &= t->dim[d].path->parallel_safe;
		arms = lappend(arms, t->dim[d].path);
	}
	if (t->ndims > 0)
	{
		cells = t->input->rows * cells / Max(pg_cells, 1.0);
		fold_cells = t->input->rows * fold_cells / Max(pg_cells, 1.0);
	}
	if (sift_agg_spec_has_gen(t->spec) && !two_gen_can_spill(t->spec) && !two_gen_fits(t, cells, groups))
	{
		refused(t, pstrdup("the states of a generic aggregate for the groups pass the hash memory limit"));
		return NULL;
	}
	startup += fold_cells * cpu_operator_cost * (t->spec->nkeys + t->spec->naggs) + fold_cost(t, having, fold_cells, groups);
	if (sorted && groups > 1)
		startup += 2.0 * cpu_operator_cost * groups * log2(groups);
	t->spec->groups_est = (uint32) Min(groups, (double) INT_MAX);
	{
		List	   *arm_id_attnos = NIL;
		Bitmapset  *disjoint = sift_two_disjoint_arms(t, &arm_id_attnos);
		const int	single_id = t->narms == 1 ? linitial_int(arm_id_attnos) : 0;
		List	   *disjoint_arms = NIL;
		List	   *rest;

		for (int a = -1; (a = bms_next_member(disjoint, a)) >= 0;)
			disjoint_arms = lappend_int(disjoint_arms, a);
		bms_free(disjoint);
		rest = lappend(list_make5(sift_two_labels(t), sorted ? t->sort : NIL, spine_private(t), makeInteger(single_id), disjoint_arms), arm_id_attnos);

		cp = (CustomPath *) sift_agg_make_path(output_rel, &sift_agg_two_path_methods, startup, startup + groups * cpu_tuple_cost,
			groups, sorted ? make_pathkeys_for_sortclauses(t->root, t->sort_clauses, t->root->processed_tlist) : NIL,
			list_make5(sift_agg_spec_pack(t->spec), t->scan_tlist, having, t->inputs, rest),
			arms);
	}
	cp->path.parallel_safe = parallel_safe;
	return cp;
}

static pg_noinline CustomPath *
compile_two_path(TwoPlan *t, RelOptInfo *output_rel, List *having, double groups)
{
	SiftAggSpec	spec = {0};

	t->spec = &spec;
	if (!compile_outer(t, output_rel, having))
		return NULL;
	return build_two_path(t, output_rel, having, groups);
}

void
sift_agg_two_upper_paths(PlannerInfo *root, UpperRelationKind stage, RelOptInfo *input_rel, RelOptInfo *output_rel, void *extra)
{
	List	   *cands;
	List	   *having;
	double		groups = 1,
				normal;
	CustomPath *best = NULL;
	char	   *why = NULL;
	bool		why_arms = false;

	if (stage != UPPERREL_GROUP_AGG || !sift_enable_agg || !root->parse->hasAggs || IS_DUMMY_REL(input_rel))
		return;
	cands = sift_two_candidates(root, input_rel);
	if (cands == NIL)
		return;
	having = extra != NULL ? (List *) ((GroupPathExtraData *) extra)->havingQual : NIL;
	if (root->numOrderedAggs > 0)
		sift_agg_price_distinct_sorts(root, output_rel);
	normal = cheapest_total(output_rel, &groups);
	foreach_ptr(RelOptInfo, cand, cands)
	{
		TwoPlan		t = {.root = root,.input = input_rel};
		CustomPath *cp;

		if (!sift_two_from(&t, cand))
			continue;
		if (!arms_of(&t))
		{
			if (t.candidate && why == NULL)
			{
				why = t.why;
				why_arms = true;
			}
			continue;
		}
		if ((cp = compile_two_path(&t, output_rel, having, groups)) == NULL)
		{
			if (why == NULL)
			{
				why = t.why;
				why_arms = false;
			}
			continue;
		}
		if (best == NULL || cp->path.total_cost < best->path.total_cost)
			best = cp;
	}
	if (best != NULL)
	{
		sift_agg_arm_priced(SIFT_AGG_ARM_TWO_LEVEL, best->path.total_cost, normal);
		sift_agg_force_price(&best->path);
		add_path(output_rel, &best->path);
	}
	else if (why != NULL)
	{
		if (why_arms)
			sift_agg_refuse(SIFT_AGG_ARM_TWO_LEVEL, AGG_REFUSE_TWO_ARMS, why, 0, -1);
		else
			sift_agg_arm_refused_by(SIFT_AGG_ARM_TWO_LEVEL, AGG_REFUSE_AGGREGATE, why);
	}
}

static Plan *
two_plan_path(PlannerInfo *root, RelOptInfo *rel, CustomPath *best, List *tlist, List *clauses, List *custom_plans)
{
	CustomScan *cs = makeNode(CustomScan);
	List	   *rest = list_nth(best->custom_private, 4);
	List	   *dims = lthird(rest);
	List	   *inputs = lfourth(best->custom_private);
	const int	narms = list_length(custom_plans) - (dims != NIL ? list_length(linitial(dims)) : 0);

	sift_agg_arm_used(root->query_level, SIFT_AGG_ARM_TWO_LEVEL);
	dims = sift_two_pack_dims(dims, narms, custom_plans, &inputs);
	cs->scan.plan.targetlist = tlist;
	cs->scan.scanrelid = 0;
	cs->flags = best->flags;
	cs->custom_scan_tlist = lsecond(best->custom_private);
	cs->custom_plans = custom_plans;
	cs->custom_private = lappend(lappend(lappend(list_make5(linitial(best->custom_private), inputs, linitial(rest), lsecond(rest), dims),
												 lfourth(rest)),
										 list_nth(rest, 4)),
								 list_nth(rest, 5));
	cs->scan.plan.qual = lthird(best->custom_private);
	cs->methods = &sift_agg_two_plan_methods;
	return &cs->scan.plan;
}
