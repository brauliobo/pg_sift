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
#include "agg/datum.h"
#include "agg/gen/gen.h"
#include "agg/ht/generic.h"
#include "agg/ht/ht.h"
#include "agg/plan/ast.h"
#include "agg/plan/int.h"
#include "agg/refuse.h"
#include "agg/safety.h"
#include "agg/settings.h"
#include "agg/two/int.h"
#include "agg/two/plan_int.h"
#include "agg/two/two.h"
#include "agg/vexpr.h"
#include "core/compat.h"

#define TWO_ARM		"two_level"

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

/* The path of the arm's statement that is its Sift Aggregate aggregate, under the projection of its final target */
static Path *
arm_agg_path(PlannerInfo *sub)
{
	foreach_ptr(Path, p, fetch_upper_rel(sub, UPPERREL_FINAL, NULL)->pathlist)
	{
		const Path *q = p;

		while (IsA(q, ProjectionPath))
			q = ((const ProjectionPath *) q)->subpath;
		if (IsA(q, CustomPath) && ((const CustomPath *) q)->methods == sift_agg_group_methods() && p->param_info == NULL && !p->parallel_aware)
			return p;
	}
	return NULL;
}

static const Var *
row_column(Node *e)
{
	while (IsA(e, RelabelType) || (IsA(e, PlaceHolderVar) && bms_is_empty(((PlaceHolderVar *) e)->phnullingrels)))
		e = IsA(e, RelabelType) ? (Node *) ((RelabelType *) e)->arg : (Node *) ((PlaceHolderVar *) e)->phexpr;
	if (!IsA(e, Var))
		return NULL;
	const Var  *v = (const Var *) e;

	return v->varlevelsup == 0 && v->varattno > 0 && bms_is_empty(v->varnullingrels) ? v : NULL;
}

static List *
index_id(const RelOptInfo *rel, const IndexOptInfo *ix, const List *groups)
{
	List	   *id = NIL;
	const bool	nnd = sift_index_nulls_not_distinct(ix);

	if (!ix->unique || !ix->immediate || ix->hypothetical || (ix->indpred != NIL && !ix->predOK))
		return NIL;
	for (int k = 0; k < ix->nkeycolumns; k++)
	{
		const AttrNumber att = ix->indexkeys[k];
		Node	   *key = NULL;

		if (att <= 0)
			return NIL;
		foreach_ptr(Node, e, groups)
		{
			const Var  *v = row_column(e);

			if (v != NULL && v->varno == rel->relid && v->varattno == att && v->varcollid == ix->indexcollations[k])
			{
				key = e;
				break;
			}
		}
		if (key == NULL)
			return NIL;
		if (!nnd && !bms_is_member(att, rel->notnullattnums))
		{
			NullTest   *nn = makeNode(NullTest);

			nn->arg = (Expr *) row_column(key);
			nn->nulltesttype = IS_NOT_NULL;
			if (!predicate_implied_by(list_make1(nn), rel->baserestrictinfo, false))
				return NIL;
		}
		id = lappend(id, key);
	}
	return id;
}

static List *
row_id(PlannerInfo *sub)
{
	const Query *q = sub->parse;
	List	   *groups = NIL;
	List	   *best = NIL;

	foreach_node(SortGroupClause, sgc, q->groupClause)
		groups = lappend(groups, get_sortgroupclause_expr(sgc, q->targetList));
	for (int i = 1; i < sub->simple_rel_array_size; i++)
	{
		const RelOptInfo *rel = sub->simple_rel_array[i];

		if (rel == NULL || rel->reloptkind != RELOPT_BASEREL)
			continue;
		foreach_node(IndexOptInfo, ix, rel->indexlist)
		{
			List	   *id = index_id(rel, ix, groups);

			if (id != NIL && (best == NIL || list_length(id) < list_length(best)))
				best = id;
		}
	}
	return best;
}

/* the relation an entry of the FROM of an arm stands for: a table by its Oid, a sub-select of one table (which PostgreSQL pulls up in one arm and not in another) by that table's */
static Oid
from_table(const Query *q, Index rti)
{
	const RangeTblEntry *rte = rt_fetch(rti, q->rtable);
	const Query *sq = rte->subquery;

	if (rte->rtekind == RTE_SUBQUERY && sq->setOperations == NULL && list_length(sq->jointree->fromlist) == 1 && IsA(linitial(sq->jointree->fromlist), RangeTblRef))
		return from_table(sq, linitial_node(RangeTblRef, sq->jointree->fromlist)->rtindex);
	return rte->rtekind == RTE_RELATION ? rte->relid : (Oid) rte->rtekind;
}

/*
 * the relations the arm joins, sorted: its base relations, and the tables the planner removed from it (a LEFT JOIN of a unique key the arm does not read), whose entries keep no relation;
 * the arms of one scan join the same
 */
static List *
arm_tables(PlannerInfo *sub, bool drop_opt)
{
	List	   *rels = NIL;

	for (int i = 1; i < sub->simple_rel_array_size; i++)
	{
		const RelOptInfo *r = sub->simple_rel_array[i];

		if (r == NULL ? planner_rt_fetch(i, sub)->rtekind == RTE_RELATION :
			(r->reloptkind == RELOPT_BASEREL && (!drop_opt || !sift_two_optional_lateral(sub, i))))
			rels = lappend_oid(rels, from_table(sub->parse, i));
	}
	list_sort(rels, list_oid_cmp);
	return rels;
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
	TwoArm	   *a = &t->arm[t->narms];
	const Query *q;
	Path	   *path;

	if (t->narms == SIFT_AGG_FUSE_MAX_ARMS || rel->subroot == NULL || IS_DUMMY_REL(rel) || rel->lateral_relids != NULL)
		return refused(t, psprintf("arm %d is not a sub-select the outer statement reads alone", t->narms + 1));
	a->rel = rel;
	a->sub = rel->subroot;
	q = a->sub->parse;
	if (q->groupClause == NIL || q->groupingSets != NIL || q->distinctClause != NIL || q->sortClause != NIL || q->limitCount != NULL || q->limitOffset != NULL ||
		q->hasWindowFuncs || q->hasTargetSRFs || q->setOperations != NULL)
		return refused(t, psprintf("arm %d is not a plain aggregate (it has DISTINCT, ORDER BY, LIMIT, windows, grouping sets or no GROUP BY)", t->narms + 1));
	if ((path = arm_agg_path(a->sub)) == NULL)
		return refused(t, psprintf("arm %d is not an aggregate of the scan", t->narms + 1));
	t->candidate = true;
	if ((a->id = row_id(a->sub)) == NIL)
		return refused(t, psprintf("arm %d groups by no unique row id", t->narms + 1));
	if (t->narms > 0)
	{
		const uint8 m = (equal(arm_tables(a->sub, false), arm_tables(t->arm[0].sub, false)) ? 1 : 0) |
						(equal(arm_tables(a->sub, true), arm_tables(t->arm[0].sub, true)) ? 2 : 0);

		if ((t->tables_mode &= m) == 0)
			return refused(t, psprintf("arm %d does not read the scan of arm 1: its tables or joins differ", t->narms + 1));
	}
	foreach_ptr(Var, v, vars)
		a->cols = lappend(a->cols, get_tle_by_resno(q->targetList, v->varattno)->expr);
	a->path = &create_subqueryscan_path(t->root, rel, path, list_length(a->sub->processed_tlist) == t->ncols, NIL, NULL)->path;
	a->path->pathtarget = cell_target(t->root, vars);
	a->path->rows = path->rows;
	t->narms++;
	return true;
}

/* the Vars of rel that are the columns 1..ncols of the FROM item, translated to the arm (an appendrel child) */
static List *
arm_vars(TwoPlan *t, const AppendRelInfo *ai)
{
	List	   *vars = NIL;

	if (ai != NULL)
		return list_copy_head(ai->translated_vars, t->ncols);
	for (int c = 1; c <= t->ncols; c++)
	{
		const TargetEntry *te = get_tle_by_resno(t->rel->subroot->parse->targetList, c);

		vars = lappend(vars, makeVar(t->srti, c, exprType((Node *) te->expr), exprTypmod((Node *) te->expr), exprCollation((Node *) te->expr), 0));
	}
	return vars;
}

static bool
arms_of(TwoPlan *t)
{
	const RangeTblEntry *rte = planner_rt_fetch(t->srti, t->root);

	t->ncols = list_length(rte->eref->colnames);
	if (!rte->inh)
		return add_arm(t, t->rel, arm_vars(t, NULL));
	foreach_node(AppendRelInfo, ai, t->root->append_rel_list)
	{
		RelOptInfo *child;

		if (ai->parent_relid != t->srti)
			continue;
		child = find_base_rel(t->root, ai->child_relid);
		foreach_ptr(Node, v, ai->translated_vars)
			if (!IsA(v, Var))
				return refused(t, psprintf("arm %d is not a sub-select the outer statement reads alone", t->narms + 1));
		if (planner_rt_fetch(ai->child_relid, t->root)->rtekind != RTE_SUBQUERY || !add_arm(t, child, arm_vars(t, ai)))
			return refused(t, psprintf("arm %d is not a sub-select the outer statement reads alone", t->narms + 1));
	}
	return t->narms > 0;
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

/* 1-based output column of arm 0 that is a single non-null unique row id, or 0 */
static int
arm_id_attno(const TwoPlan *t)
{
	const TwoArm *a;
	const Node *id_expr;
	const Var  *v;
	const RelOptInfo *rel;

	if (t->narms != 1 || list_length(t->arm[0].id) != 1)
		return 0;
	a = &t->arm[0];
	id_expr = (const Node *) linitial(a->id);
	v = row_column((Node *) id_expr);
	if (v == NULL || v->varno < 1 || v->varno >= a->sub->simple_rel_array_size)
		return 0;
	rel = a->sub->simple_rel_array[v->varno];
	if (rel == NULL || rel->reloptkind != RELOPT_BASEREL)
		return 0;
	if (!bms_is_member(v->varattno, rel->notnullattnums))
	{
		NullTest   *nn = makeNode(NullTest);

		nn->arg = (Expr *) v;
		nn->nulltesttype = IS_NOT_NULL;
		if (!predicate_implied_by(list_make1(nn), rel->baserestrictinfo, false))
			return 0;
	}
	foreach_ptr(Node, col, a->cols)
		if (equal(col, id_expr))
			return foreach_current_index(col) + 1;
	return 0;
}

static bool
op_parallel_safe(Oid op)
{
	const Oid	fn = get_opcode(op);

	return OidIsValid(fn) && func_parallel(fn) == PROPARALLEL_SAFE;
}

/* a sort operator of the groups and the btree support its sort calls: the comparison proc, and the sort support proc where the family has one */
static bool
sort_op_parallel_safe(Oid op)
{
	Oid			opfamily,
				opcintype,
				cmp,
				support;
	SiftCmpStrategy cmptype;

	if (!op_parallel_safe(op) || !get_ordering_op_properties(op, &opfamily, &opcintype, &cmptype))
		return false;
	cmp = get_opfamily_proc(opfamily, opcintype, opcintype, BTORDER_PROC);
	support = get_opfamily_proc(opfamily, opcintype, opcintype, BTSORTSUPPORT_PROC);
	return OidIsValid(cmp) && func_parallel(cmp) == PROPARALLEL_SAFE && (!OidIsValid(support) || func_parallel(support) == PROPARALLEL_SAFE);
}

/* the equalities of the dim joins and their hash functions, and the sort operators of the groups, which the node calls by Oid */
static bool
ops_parallel_safe(const TwoPlan *t)
{
	for (int d = 0; d < t->ndims; d++)
		foreach_oid(op, t->dim[d].ops)
		{
			Oid			lhs,
						rhs;

			if (!op_parallel_safe(op) || !get_op_hash_functions(op, &lhs, &rhs) || func_parallel(lhs) != PROPARALLEL_SAFE ||
				func_parallel(rhs) != PROPARALLEL_SAFE)
				return false;
		}
	if (t->sorted)
		foreach_ptr(List, s, t->sort)
			if (!sort_op_parallel_safe((Oid) lsecond_int(s)))
				return false;
	return true;
}

/* Whether the outer aggregate's inputs, output, HAVING, join to the dims and the operators it calls may run in a parallel worker */
static bool
outer_parallel_safe(const TwoPlan *t, RelOptInfo *output_rel, List *having)
{
	PlannerInfo *root = t->root;

	if (!root->glob->parallelModeOK || !is_parallel_safe(root, (Node *) t->inputs) || !is_parallel_safe(root, (Node *) having) ||
		!is_parallel_safe(root, (Node *) output_rel->reltarget->exprs) || !is_parallel_safe(root, (Node *) t->post_quals) || !ops_parallel_safe(t))
		return false;
	for (int d = 0; d < t->ndims; d++)
		if (!is_parallel_safe(root, (Node *) list_make3(t->dim[d].cell_keys, t->dim[d].spine_keys, t->dim[d].match_quals)))
			return false;
	return true;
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

static bool
add_two_path(TwoPlan *t, RelOptInfo *output_rel, List *having)
{
	CustomPath *cp;
	double		cells = 0,
				pg_cells = 0,
				groups = 1,
				startup = 0,
				normal;
	List	   *arms = NIL;
	const bool	sorted = t->sorted && t->sort != NIL;
	bool		parallel_safe = outer_parallel_safe(t, output_rel, having);

	if (t->root->numOrderedAggs > 0)
		sift_agg_price_distinct_sorts(t->root, output_rel);
	normal = cheapest_total(output_rel, &groups);

	for (int i = 0; i < t->narms; i++)
	{
		cells += t->arm[i].path->rows;
		pg_cells += t->arm[i].rel->rows;
		startup += t->arm[i].path->total_cost;
		parallel_safe &= t->arm[i].path->parallel_safe;
		arms = lappend(arms, t->arm[i].path);
	}
	startup = Max(startup - sift_agg_two_shared_savings(arms), 0.0);
	for (int d = 0; d < t->ndims; d++)
	{
		const int	npairs = list_length(t->dim[d].cell_keys);

		startup += t->dim[d].path->total_cost + (t->dim[d].path->rows + cells) * cpu_operator_cost * npairs;
		parallel_safe &= t->dim[d].path->parallel_safe;
		arms = lappend(arms, t->dim[d].path);
	}
	if (t->ndims > 0)
		cells = t->input->rows * cells / Max(pg_cells, 1.0);
	if (sift_agg_spec_has_gen(t->spec) && !two_gen_can_spill(t->spec) && !two_gen_fits(t, cells, groups))
		return refused(t, pstrdup("the states of a generic aggregate for the groups pass the hash memory limit"));
	startup += cells * cpu_operator_cost * (t->spec->nkeys + t->spec->naggs) + fold_cost(t, having, cells, groups);
	if (sorted && groups > 1)
		startup += 2.0 * cpu_operator_cost * groups * log2(groups);
	t->spec->groups_est = (uint32) Min(groups, (double) INT_MAX);
	cp = (CustomPath *) sift_agg_make_path(output_rel, &sift_agg_two_path_methods, startup, startup + groups * cpu_tuple_cost,
		groups, sorted ? make_pathkeys_for_sortclauses(t->root, t->root->processed_groupClause, t->root->processed_tlist) : NIL,
		list_make5(sift_agg_spec_pack(t->spec), t->scan_tlist, having, t->inputs,
				   list_make4(sift_two_labels(t), sorted ? t->sort : NIL, spine_private(t),
							  makeInteger(arm_id_attno(t)))),
		arms);
	cp->path.parallel_safe = parallel_safe;
	sift_agg_arm_priced(TWO_ARM, cp->path.total_cost, normal);
	sift_agg_force_price(&cp->path);
	add_path(output_rel, &cp->path);
	return true;
}

static pg_noinline void
compile_two_path(TwoPlan *t, RelOptInfo *output_rel, List *having)
{
	SiftAggSpec	spec = {0};

	t->spec = &spec;
	if (!compile_outer(t, output_rel, having) || !add_two_path(t, output_rel, having))
	{
		sift_agg_arm_refused_by(TWO_ARM, AGG_REFUSE_AGGREGATE, t->why);
		return;
	}
}

void
sift_agg_two_upper_paths(PlannerInfo *root, UpperRelationKind stage, RelOptInfo *input_rel, RelOptInfo *output_rel, void *extra)
{
	if (stage != UPPERREL_GROUP_AGG || !sift_enable_agg || !root->parse->hasAggs || IS_DUMMY_REL(input_rel))
		return;

	TwoPlan		t = {.root = root,.input = input_rel,.tables_mode = 3};

	if (!sift_two_from(&t))
		return;
	if (!arms_of(&t))
	{
		if (t.candidate)
			sift_agg_refuse(TWO_ARM, AGG_REFUSE_TWO_ARMS, t.why, 0, -1);
		return;
	}
	compile_two_path(&t, output_rel, extra != NULL ? (List *) ((GroupPathExtraData *) extra)->havingQual : NIL);
}

static Plan *
two_plan_path(PlannerInfo *root, RelOptInfo *rel, CustomPath *best, List *tlist, List *clauses, List *custom_plans)
{
	CustomScan *cs = makeNode(CustomScan);
	List	   *rest = list_nth(best->custom_private, 4);
	List	   *dims = lthird(rest);
	List	   *inputs = lfourth(best->custom_private);
	const int	narms = list_length(custom_plans) - (dims != NIL ? list_length(linitial(dims)) : 0);

	sift_agg_arm_used(root->query_level, TWO_ARM);
	dims = sift_two_pack_dims(dims, narms, custom_plans, &inputs);
	cs->scan.plan.targetlist = tlist;
	cs->scan.scanrelid = 0;
	cs->flags = best->flags;
	cs->custom_scan_tlist = lsecond(best->custom_private);
	cs->custom_plans = custom_plans;
	cs->custom_private = lappend(list_make5(linitial(best->custom_private), inputs, linitial(rest), lsecond(rest), dims), lfourth(rest));
	cs->scan.plan.qual = lthird(best->custom_private);
	cs->methods = &sift_agg_two_plan_methods;
	return &cs->scan.plan;
}
