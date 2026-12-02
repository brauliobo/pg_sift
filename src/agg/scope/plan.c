/*
 * agg/scope/plan.c - the planning of the scope aggregate of Sift Aggregate: `facts f JOIN pairs s ON s.member = f.fk WHERE s.key = K` with count, sum, avg, min and max of the integer, float8 and
 * numeric leaves of the summary the relation that keeps the facts holds for the scope (an index of the facts, or the facts themselves when they are a table of a format that keeps one) is the cube
 * of the key K, read without a row of the facts: one tuple for the key, or for every key of the summary when the statement groups by the key without naming one, or for every month of it when it
 * groups by date_trunc('month') of the time leaf. The facts may be limited to a window of whole months of the time leaf and to the rows whose soft-delete leaf is NULL; the pairs may be the relation
 * itself or a single-table sub-select or materialized CTE over it (agg/scope/match.c, agg/scope/keys.c). What no cube tells is a scan of the facts of the members of the key, and the newest rows
 * of a key are the ring of the summary. The format that owns the relation answers what its summary keeps (SiftScopeOps) and runs the plan (SiftScopeOps.exec): it reads the summary when it
 * counts what the snapshot sees, and runs the join as the planner priced it, the child of the node, when it does not.
 */
/* check-memory: allow-allocs every array here follows the aggregates of one statement and the keys of one summary */
#include "postgres.h"

#include "access/genam.h"
#include "access/relation.h"
#include "access/table.h"
#include "access/stratnum.h"
#include "catalog/pg_class_d.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/cost.h"
#include "optimizer/optimizer.h"
#include "optimizer/pathnode.h"
#include "optimizer/paths.h"
#include "optimizer/prep.h"
#include "optimizer/tlist.h"
#include "parser/parsetree.h"
#include "utils/builtins.h"
#include "utils/lsyscache.h"
#include "utils/rel.h"
#include "utils/selfuncs.h"

#include "agg/plan_id.h"
#include "agg/plan/int.h"
#include "agg/agg.h"
#include "agg/cost/card.h"
#include "agg/cost/model.h"
#include "agg/explain.h"
#include "agg/refuse.h"
#include "agg/safety.h"
#include "agg/scope/route.h"
#include "agg/scope/scope.h"
#include "agg/settings.h"
#include "agg/vexpr.h"
#include "col/api/rel.h"

static Plan *scope_plan_path(PlannerInfo *root, RelOptInfo *rel, CustomPath *best, List *tlist, List *clauses, List *custom_plans);

const CustomPathMethods sift_agg_scope_path_methods = {"Sift Scope Summary", scope_plan_path, NULL};

static void scope_refuse(const char *why, bool of_shape);

/* The column of the relation that keeps the summary a Var of the facts is: the attribute of a table, the position in the index of an index */
int
sift_agg_scope_index_col(const ScopePlan *p, const Var *v)
{
	if (v->varno != p->fact->relid || v->varlevelsup != 0)
		return -1;
	if (p->index == NULL)
		return v->varattno <= 0 ? -1 : p->leaf == NULL ? v->varattno :
			sift_agg_leaf_attno_of(p->root, p->leaf, p->fact->relid, v->varattno);
	for (int i = 0; i < p->index->ncolumns; i++)
		if (p->index->indexkeys[i] == v->varattno)
			return i + 1;
	return -1;
}

AttrNumber
sift_agg_scope_fact_attno(const ScopePlan *p, int col)
{
	if (p->index != NULL)
		return p->index->indexkeys[col - 1];
	return p->leaf == NULL ? col : sift_agg_top_attno_of(p->root, p->leaf, p->fact->relid, col);
}

Oid
sift_agg_scope_opfamily(const ScopePlan *p, int col)
{
	return p->index == NULL ? p->table_opfamily[col] : p->index->opfamily[col - 1];
}

static int
measure_of(ScopePlan *p, const Expr *arg)
{
	int			col, path = 0;
	const char *key = NULL;

	if (IsA(arg, Var))
		col = sift_agg_scope_index_col(p, (const Var *) arg);
	else
	{
		SiftStoreSchema sch;
		SiftAggCol	measure;
		List	   *keys = NIL;
		SiftAggRel	rel = {.relid = p->fact->relid,.reloid = p->spec.relid,.index = p->index,.ops = p->ops,.numeric_paths = true};

		if (p->ops->jsonb == NULL || !p->ops->jsonb->exact_values)
			return -1;
		rel.int_casts = p->ops->jsonb->int_casts;
		if (p->index != NULL)
			rel.colrel = sift_col_rel(p->irel);
		else if (p->ops->schema(p->spec.relid, true, &sch))
			rel.table = &sch;
		else
			return -1;
		if (!sift_agg_json_read(&rel, arg, &measure) && !sift_agg_json_map_member(&rel, arg, &measure, &keys))
			return -1;
		const SiftColStore store = sift_agg_rel_leaves(&rel)->cols[measure.jleaf - 1].store;

		if (store != (measure.typid == FLOAT4OID ? SIFT_COLS_F4 : measure.typid == FLOAT8OID ? SIFT_COLS_F8 : SIFT_COLS_INT))
			return -1;
		col  = measure.attno;
		path = measure.jleaf;
		if (keys != NIL && sift_agg_rel_leaves(&rel)->cols[path - 1].parent >= 0)
			key = strVal(llast(keys));
	}

	for (int m = 0; col > 0 && m < p->layout.nmeas; m++)
		if (p->layout.meas_col[m] == col && p->layout.meas_path[m] == path && strcmp(p->layout.meas_key[m], key != NULL ? key : "") == 0)
		{
			if (key != NULL)
				p->spec.map_meas = lappend(p->spec.map_meas, list_make3(makeInteger(m), makeInteger(path), makeString(pstrdup(key))));
			return m;
		}
	return -1;
}

int
sift_agg_scope_measure_of(ScopePlan *p, const Expr *arg)
{
	return measure_of(p, arg);
}

static bool
is_int(Oid typid)
{
	return typid == INT2OID || typid == INT4OID || typid == INT8OID;
}

/* The columns of the tuple the node leaves are those of its scan tlist, in the order the statement names them */
static void
add_col(ScopePlan *p, Expr *e, int what)
{
	foreach_node(TargetEntry, te, p->scan_tlist)
		if (equal(te->expr, e))
			return;
	p->scan_tlist = lappend(p->scan_tlist, makeTargetEntry(copyObject(e), list_length(p->scan_tlist) + 1, NULL, false));
	if (p->spec.ncols == p->cap_cols)
	{
		p->cap_cols = p->cap_cols == 0 ? 16 : p->cap_cols * 2;
		SIFT_REGROW(p->spec.col, (Size) p->cap_cols * sizeof(int));
	}
	p->spec.col[p->spec.ncols++] = what;
}

static bool
compile_agg_arg(ScopePlan *p, const Aggref *a, SiftAggCall *g)
{
	const Expr *arg = list_length(a->args) == 1 ? ((TargetEntry *) linitial(a->args))->expr : NULL;
	int			m;

	if (arg == NULL || (m = sift_agg_scope_measure_of(p, arg)) < 0)
		return false;
	g->arg = (SiftAggCol) {.attno = m,.typid = exprType((const Node *) arg),.scale = p->layout.meas_scale[m]};
	return g->kind == SAGG_COUNT || is_int(g->arg.typid) || g->arg.typid == NUMERICOID ||
		(sift_agg_class(g->arg.typid) == SAGG_C_F64 && (!sift_agg_exact_float || (g->kind != SAGG_SUM && g->kind != SAGG_AVG)));
}

static bool
compile_agg(ScopePlan *p, Aggref *a)
{
	SiftAggCall g = {.restype = a->aggtype};
	const Expr *arg;
	int			m;

	if (a->aggfilter != NULL)
	{
		Aggref		plain = *a;
		int			bmask;

		plain.aggfilter = NULL;
		if (!sift_agg_agg_kind(&plain, &g.kind) || sift_agg_kind_distinct(g.kind))
			return false;
		if (sift_agg_scope_compile_arr_filter(p, (const Node *) a->aggfilter, &g.fclause))
		{
			if (g.kind != SAGG_COUNT_STAR && !compile_agg_arg(p, a, &g))
				return false;
		}
		else
		{
			if ((g.kind != SAGG_COUNT_STAR && g.kind != SAGG_COUNT) ||
				!sift_agg_scope_bin_filter(p, (const Node *) a->aggfilter, &m, &bmask))
				return false;
			if (g.kind == SAGG_COUNT)
			{
				arg = list_length(a->args) == 1 ? ((TargetEntry *) linitial(a->args))->expr : NULL;
				if (arg == NULL || sift_agg_scope_measure_of(p, arg) != m)
					return false;
				bmask &= 31;
			}
			g.kind = SAGG_COUNT;
			g.arg = (SiftAggCol) {.attno = m,.typid = INT8OID};
			g.fclause = bmask + 1;
		}
	}
	else if (!sift_agg_agg_kind(a, &g.kind) || sift_agg_kind_distinct(g.kind) ||
			 (g.kind != SAGG_COUNT_STAR && !compile_agg_arg(p, a, &g)))
		return false;
	if (p->spec.naggs == p->cap_aggs)
	{
		p->cap_aggs = p->cap_aggs == 0 ? 16 : p->cap_aggs * 2;
		p->spec.agg = p->spec.agg ? repalloc(p->spec.agg, (Size) p->cap_aggs * sizeof(SiftAggCall)) : palloc((Size) p->cap_aggs * sizeof(SiftAggCall));
	}
	p->spec.agg[p->spec.naggs] = g;
	add_col(p, (Expr *) a, p->spec.naggs++);
	return true;
}

/* The expressions of the statement that are not aggregates are the columns it groups by (or the key it names) */
static bool
compile_walk(Node *n, ScopePlan *p)
{
	if (n == NULL)
		return false;
	if (IsA(n, Aggref))
		return !compile_agg(p, (Aggref *) n);
	if (sift_agg_scope_key_var(p, n) && (p->spec.by_key || p->spec.key_given))
	{
		add_col(p, (Expr *) n, SCOPE_COL_KEY);
		return false;
	}
	if (p->month_expr != NULL && equal(n, p->month_expr))
	{
		add_col(p, (Expr *) n, SCOPE_COL_MONTH);
		return false;
	}
	if (p->dim_group_expr != NULL && equal(n, p->dim_group_expr))
	{
		add_col(p, (Expr *) n, SCOPE_COL_DIM);
		return false;
	}
	if (IsA(n, Var))
		return true;
	return expression_tree_walker(n, compile_walk, p);
}

static bool
compile_exprs(ScopePlan *p, Node *e)
{
	return !compile_walk(e, p);
}

/* `leaf IS NULL`: the soft-delete test. The rows it holds a value in are the entity side's to count out of the cubes */
static bool
compile_soft_delete(ScopePlan *p, NullTest *nt)
{
	const int	col = IsA(nt->arg, Var) && !nt->argisrow ? sift_agg_scope_index_col(p, (Var *) nt->arg) : -1;

	if (nt->nulltesttype != IS_NULL || col < 1 || p->spec.excl_col != 0 || !p->scope->excl_ok(p->irel, p->spec.ord, col))
		return false;
	p->spec.excl_col = col;
	return true;
}

static bool
compile_fact_qual(ScopePlan *p, Expr *clause)
{
	if (IsA(clause, NullTest))
	{
		const NullTest *nt = (const NullTest *) clause;
		const int	col = IsA(nt->arg, Var) && !nt->argisrow ? sift_agg_scope_index_col(p, (const Var *) nt->arg) : -1;

		return (col > 0 && !sift_agg_scope_is_dim_col(p, col) && compile_soft_delete(p, (NullTest *) clause)) || sift_agg_scope_compile_dim_qual(p, clause);
	}
	return (IsA(clause, OpExpr) && sift_agg_scope_compile_window_qual(p, (OpExpr *) clause)) || sift_agg_scope_compile_dim_qual(p, clause);
}

static bool
null_predicate(const Node *n)
{
	return IsA(n, NullTest) && ((const NullTest *) n)->nulltesttype == IS_NULL && !((const NullTest *) n)->argisrow && IsA(((const NullTest *) n)->arg, Var);
}

static bool
compile_fact_quals(ScopePlan *p)
{
	if (!agg_rel_security_ok(p->root, p->fact))
		return false;
	foreach_node(RestrictInfo, ri, p->fact->baserestrictinfo)
		if (ri->pseudoconstant || ((p->index == NULL || !list_member(p->index->indpred, ri->clause)) && !compile_fact_qual(p, ri->clause)))
			return false;
	p->spec.nlo = list_length(p->lo_exprs);
	p->spec.nhi = list_length(p->hi_exprs);
	if (p->spec.nlo + p->spec.nhi > 0)
	{
		int			k = 0;

		p->spec.bound_strat = palloc((Size) (p->spec.nlo + p->spec.nhi) * sizeof(int));
		foreach_int(s, p->lo_strats)
			p->spec.bound_strat[k++] = s;
		foreach_int(s, p->hi_strats)
			p->spec.bound_strat[k++] = s;
	}
	p->spec.ranged = p->spec.nlo > 0 || p->spec.nhi > 0;
	return !p->spec.ranged || p->spec.nlo > 0 || p->spec.by_month;
}

/* The key and the month, once each; the columns PostgreSQL left out of the grouping because the key is a constant have none */
static bool
compile_groups(ScopePlan *p)
{
	List	   *tlist = p->root->parse->targetList;

	foreach_node(SortGroupClause, sgc, p->root->processed_groupClause)
	{
		Node	   *g = get_sortgroupclause_expr(sgc, tlist);

		if (sift_agg_scope_key_var(p, g) && !p->spec.by_key)
		{
			p->spec.by_key = true;
			add_col(p, (Expr *) g, SCOPE_COL_KEY);
		}
		else if (sift_agg_scope_month_group(p, g))
			add_col(p, (Expr *) g, SCOPE_COL_MONTH);
		else if (sift_agg_scope_compile_dim_group(p, g))
			add_col(p, (Expr *) g, SCOPE_COL_DIM);
		else
			return false;
	}
	p->spec.grouped_const = p->root->processed_groupClause == NIL && p->root->parse->groupClause != NIL;
	return true;
}

/* The join the node falls back to leaves its columns as the statement names them: the scan tlist follows that order (what only the HAVING names comes last) */
static void
order_like_target(ScopePlan *p, const PathTarget *target)
{
	const int	ncols = p->spec.ncols;
	List	   *sorted = NIL;
	bool	   *taken;
	int		   *col,
				n = 0;

	if (ncols <= 0)
		return;
	taken = palloc0((Size) ncols * sizeof(bool));
	col = palloc((Size) ncols * sizeof(int));
	foreach_ptr(Expr, e, target->exprs)
		for (int i = 0; i < ncols; i++)
			if (equal(((TargetEntry *) list_nth(p->scan_tlist, i))->expr, e))
			{
				if (!taken[i])
				{
					taken[i] = true;
					col[n++] = p->spec.col[i];
					sorted = lappend(sorted, list_nth(p->scan_tlist, i));
				}
				break;
			}
	for (int i = 0; i < ncols; i++)
		if (!taken[i])
		{
			col[n++] = p->spec.col[i];
			sorted = lappend(sorted, list_nth(p->scan_tlist, i));
		}
	for (int i = 0; i < n; i++)
		((TargetEntry *) list_nth(sorted, i))->resno = i + 1;
	memcpy(p->spec.col, col, (Size) n * sizeof(int));
	pfree(col);
	pfree(taken);
	p->scan_tlist = sorted;
}

static bool
compile_target(ScopePlan *p, GroupPathExtraData *extra, RelOptInfo *out)
{
	if (!(compile_groups(p) && sift_agg_scope_key_filter(p) && compile_fact_quals(p) && sift_agg_scope_compile_dim_joins(p) &&
		  (!p->spec.grouped_const || p->spec.key_given) &&
		  ((p->spec.key_given && !p->spec.key_array) || p->spec.by_key || !p->spec.by_month) &&
		  compile_exprs(p, (Node *) out->reltarget->exprs) && (extra->havingQual == NULL || compile_exprs(p, extra->havingQual)) &&
		  sift_agg_scope_finalize_dims(p)))
		return false;
	order_like_target(p, out->reltarget);
	return true;
}

/* The tables a join reads, without the outer joins PostgreSQL numbers among its relids */
static Relids
base_relids(const PlannerInfo *root, const RelOptInfo *rel)
{
	return bms_intersect(rel->relids, root->all_baserels);
}

static bool
shape_ok(PlannerInfo *root)
{
	Query	   *parse = root->parse;

	return sift_enable_agg && parse->hasAggs && !parse->hasRowSecurity && root->qual_security_level == 0 && !parse->hasDistinctOn && !parse->hasTargetSRFs && !parse->hasWindowFuncs &&
		parse->groupingSets == NIL;
}

/* The facts and the pairs, joined once */
static bool
two_relations(PlannerInfo *root, RelOptInfo *input_rel)
{
	return list_length(root->join_info_list) <= 1 && bms_num_members(base_relids(root, input_rel)) == 2;
}

static Oid
scope_table_oid(const ScopePlan *p)
{
	return planner_rt_fetch(p->leaf == NULL ? p->fact->relid : p->leaf->relid, p->root)->relid;
}

static Relation
scope_rel_open(ScopePlan *p)
{
	const Oid	relid = p->index == NULL ? scope_table_oid(p) : p->index->indexoid;
	SiftStoreSchema sch;

	if (p->index == NULL && p->table_opfamily == NULL && p->ops->schema(relid, true, &sch))
		p->table_opfamily = sch.att_opfamily;
	return relation_open(relid, AccessShareLock);
}

static void
reset_spec(ScopePlan *p, int ord)
{
	p->spec = (ScopeSpec) {.relid = RelationGetRelid(p->irel),.is_table = p->index == NULL,.ord = ord,.key_type = p->spec.key_type,.group_dim = -1,.use_rollup = -1};
	p->cap_aggs = p->cap_cols = 0;
	p->key_expr = p->month_expr = p->dim_group_expr = NULL;
	p->lo_exprs = p->hi_exprs = p->lo_strats = p->hi_strats = NIL;
	p->scan_tlist = NIL;
}

/* What no cube tells (a qual on a leaf of the facts, a key of a document) is the scan of the facts that are the members of the key K of the pairs */
static bool
compile_scan(ScopePlan *p, GroupPathExtraData *extra, RelOptInfo *out)
{
	if (!sift_agg_scope_key_filter(p) || !sift_agg_scope_key_bound(p))
		return false;
	p->spec = (ScopeSpec) {.relid = p->spec.relid,.is_table = p->spec.is_table,.ord = p->spec.ord,.key_type = p->spec.key_type,.key_given = true,.key_array = p->spec.key_array,.scan = true,
	.member_col = p->layout.member_col};
	if (sift_agg_scope_compile_scan_fact(p, extra, out))
		return true;
	if (p->why == NULL)
		p->why = "the scan of the facts of the members does not compute a condition or an output of the facts (the arm single of the statement over the facts alone names it)";
	return false;
}

/* The statement groups by no column of the pairs but the scope key: a pair's other columns are not in the summary or the scan of the members */
static bool
pairs_groups_ok(ScopePlan *p)
{
	foreach_node(SortGroupClause, sgc, p->root->processed_groupClause)
	{
		Node	   *g = get_sortgroupclause_expr(sgc, p->root->parse->targetList);

		if (!sift_agg_scope_key_var(p, g) && bms_is_member(p->pairs->relid, pull_varnos(p->root, g)))
		{
			if (p->why == NULL)
				p->why = psprintf("the statement reads a column of the scope relation other than its key as a group key: %s", sift_agg_deparse_planning(p->root, g, true));
			return false;
		}
	}
	return true;
}

typedef enum ScopeMode
{
	SCOPE_SUMMARY,
	SCOPE_SCAN,
	SCOPE_EITHER
} ScopeMode;

static bool
compile_on(ScopePlan *p, const ScopePlan *like, GroupPathExtraData *extra, RelOptInfo *out, ScopeMode mode)
{
	bool		ok = false;

	p->irel = scope_rel_open(p);
	for (int ord = 0; ord < p->scope->nscopes(p->irel) && !ok; ord++)
	{
		reset_spec(p, ord);
		if (!sift_agg_scope_matches(p, ord) || !pairs_groups_ok(p))
			continue;
		if (mode != SCOPE_SCAN && p->scope->exec != NULL && compile_target(p, extra, out) && sift_agg_scope_semi_ok(p) &&
			(like == NULL || sift_agg_scope_alike(like, p)))
			ok = true;
		else if (mode != SCOPE_SUMMARY && (p->index != NULL || p->leaf != NULL))
		{
			reset_spec(p, ord);
			ok = compile_scan(p, extra, out) && sift_agg_scope_semi_ok(p) && (like == NULL || sift_agg_scope_alike(like, p));
		}
	}
	relation_close(p->irel, NoLock);
	return ok;
}

/* A table of the format whose summary is current: its own versions decide the rows, so nothing is asked of track_changes or of a stale flag */
static bool
table_usable(ScopePlan *p)
{
	const Oid	relid = scope_table_oid(p);
	Relation	rel;
	bool		ok;

	if ((p->ops = sift_store_ops_for_oid(relid, true)) == NULL || p->ops->scope != p->scope)
		return false;
	rel = table_open(relid, AccessShareLock);
	ok = p->scope->readable(rel);
	table_close(rel, NoLock);
	return ok;
}

/* An index of the format over every row of the facts whose summary is current */
static bool
index_usable(ScopePlan *p, const IndexOptInfo *ix)
{
	Relation	irel;
	bool		ok;

	if ((ix->indpred != NIL && !ix->predOK) || ix->hypothetical || !sift_store_ops_may_own(ix->relam, false) || (p->ops = sift_store_ops_for_oid(ix->indexoid, false)) == NULL || p->ops->scope != p->scope)
		return false;
	foreach_ptr(Node, pred, ix->indpred)
		if (!null_predicate(pred))
			return false;
	irel = index_open(ix->indexoid, AccessShareLock);
	ok = p->scope->readable(irel);
	index_close(irel, NoLock);
	return ok;
}

static bool
topk_limit_param(Node *limit)
{
	Node	   *bare = limit == NULL ? NULL : strip_implicit_coercions(limit);

	return bare != NULL && IsA(bare, Param) && ((const Param *) bare)->paramkind == PARAM_EXTERN;
}

static bool
topk_shape_ok(PlannerInfo *root, RelOptInfo *input_rel)
{
	const Query *q = root->parse;
	const bool	plain = !q->hasAggs && q->groupClause == NIL && q->groupingSets == NIL && !q->hasWindowFuncs && !q->hasDistinctOn && q->distinctClause == NIL && !q->hasTargetSRFs;
	const bool	fixed = q->limitCount != NULL && IsA(q->limitCount, Const) && (q->limitOffset == NULL || IsA(q->limitOffset, Const)) &&
		root->limit_tuples >= 1 && root->limit_tuples <= SCOPE_TOPK_MAX;
	const bool	parameter = topk_limit_param(q->limitCount) && q->limitOffset == NULL;
	const bool	limited = (fixed || parameter) && q->limitOption == LIMIT_OPTION_COUNT && (list_length(q->sortClause) == 1 || list_length(q->sortClause) == 2);

	return sift_enable_agg && q->commandType == CMD_SELECT && plain && limited && !q->hasRowSecurity && root->qual_security_level == 0 && root->rowMarks == NIL &&
		list_length(root->join_info_list) <= 1 && bms_num_members(input_rel->relids) == 2;
}

/* ORDER BY leaf DESC of a leaf of the index that can be a ring, and whether the ring (NULLS LAST) serves the way the statement puts the NULLs */
static bool
topk_order(ScopePlan *p, SortGroupClause *sgc)
{
	const Var  *v = (const Var *) get_sortgroupclause_expr(sgc, p->root->parse->targetList);
	int			col = IsA(v, Var) ? sift_agg_scope_index_col(p, v) : -1;

	if (col < 1 || !p->scope->ring_col(p->irel, col) || get_op_opfamily_strategy(sgc->sortop, sift_agg_scope_opfamily(p, col)) != BTGreaterStrategyNumber)
		return false;
	p->spec.ring_col = col;
	p->spec.nulls_first = sgc->nulls_first;
	p->spec.leaf_not_null = bms_is_member(v->varattno, p->fact->notnullattnums);
	return true;
}

/* The second ORDER BY leaf: an integer or a time that is never NULL, in either direction: the rows the ring leaf does not tell apart are ordered by it */
static bool
topk_tie(ScopePlan *p, SortGroupClause *sgc)
{
	const Var  *v = (const Var *) get_sortgroupclause_expr(sgc, p->root->parse->targetList);
	const int	col = IsA(v, Var) ? sift_agg_scope_index_col(p, v) : -1;
	const int	strat = col > 0 ? get_op_opfamily_strategy(sgc->sortop, sift_agg_scope_opfamily(p, col)) : 0;

	if (col < 1 || !bms_is_member(v->varattno, p->fact->notnullattnums) || (strat != BTLessStrategyNumber && strat != BTGreaterStrategyNumber) ||
		(!is_int(v->vartype) && v->vartype != DATEOID && v->vartype != TIMESTAMPOID && v->vartype != TIMESTAMPTZOID))
		return false;
	p->spec.tie_col = col;
	p->spec.tie_desc = strat == BTGreaterStrategyNumber;
	return true;
}

/* The columns of the rows are columns of the index the scan decodes as they are stored (SiftAggSpec.key of the spec that follows the scope spec in the plan) */
static bool
topk_output(ScopePlan *p, const PathTarget *target)
{
	const Oid	relid = RelationGetRelid(p->irel);

	p->scan_spec = (SiftAggSpec) {.relid = relid,.is_table = p->index == NULL};
	p->scan_spec.key = palloc(Max(list_length(target->exprs), 1) * sizeof(SiftAggCol));
	foreach_ptr(Expr, e, target->exprs)
	{
		const Var  *v = (const Var *) e;
		const int	col = IsA(e, Var) ? sift_agg_scope_index_col(p, v) : -1;

		if (col < 1 || p->scan_spec.nkeys == SIFT_AGG_MAX_KEYS || !p->ops->leaf_holds(relid, p->index == NULL, col, sift_agg_class(v->vartype)))
			return false;
		p->scan_spec.key[p->scan_spec.nkeys++] = (SiftAggCol) {.attno = col,.typid = v->vartype};
		p->fact_tlist = lappend(p->fact_tlist, makeTargetEntry(copyObject(e), list_length(p->fact_tlist) + 1, NULL, false));
	}
	return true;
}

static bool
topk_why(ScopePlan *p, bool ok, const char *why)
{
	if (!ok && p->why == NULL)
		p->why = why;
	return ok;
}

static bool
compile_topk(ScopePlan *p, const PathTarget *target)
{
	bool		ok = false;

	p->irel = scope_rel_open(p);
	for (int ord = 0; ord < p->scope->nscopes(p->irel) && !ok; ord++)
	{
		reset_spec(p, ord);
		p->fact_tlist = NIL;
		ok = sift_agg_scope_matches(p, ord) && sift_agg_scope_key_filter(p) && sift_agg_scope_key_bound(p) &&
			topk_why(p, !p->spec.key_array, "the newest rows are read from the ring of one scope key: a list of keys runs the join") &&
			topk_why(p, compile_fact_quals(p) && !p->spec.ranged && p->spec.ndim_filters == 0, "the newest rows of a key are read from its ring alone: a condition on the facts runs the join") &&
			topk_why(p, topk_order(p, linitial_node(SortGroupClause, p->root->parse->sortClause)), "the ORDER BY is not a leaf the scope keeps a ring of, newest first") &&
			topk_why(p, list_length(p->root->parse->sortClause) == 1 || topk_tie(p, lsecond_node(SortGroupClause, p->root->parse->sortClause)),
					 "the second ORDER BY column is not an integer or a time that is never NULL") &&
			topk_why(p, topk_output(p, target), "the statement returns a column the scan does not decode as it is stored") && sift_agg_scope_semi_ok(p);
	}
	relation_close(p->irel, NoLock);
	p->spec.topk = ok;
	p->spec.limit = topk_limit_param(p->root->parse->limitCount) ? 0 : (int) p->root->limit_tuples;
	p->spec.ncols = p->scan_spec.nkeys;
	return ok;
}

/* The cheapest sorted plan of the statement that is no plan of ours, out of the list of the ordered relation: add_path frees a path it rejects or drops from the list, and a path out of the list is no one's to free */
static Path *
take_sorted_join(RelOptInfo *out)
{
	Path	   *best = NULL;

	foreach_ptr(Path, p, out->pathlist)
		if (!IsA(p, CustomPath) && (best == NULL || p->total_cost < best->total_cost))
			best = p;
	if (best != NULL)
		out->pathlist = list_delete_ptr(out->pathlist, best);
	return best;
}

/*
 * The newest rows of a scope key (ORDER BY ring leaf DESC LIMIT n over the facts joined to the pairs of the key) are the ring of the key in the summary (col/f2/cube/topk.c); the join, sorted, is the
 * child of the node, for a snapshot the summary does not count exactly. The child is a sorted path of the ordered relation, which create_ordered_paths filled from the paths of the join: the input
 * relation lists paths that add_path freed there.
 */
void
sift_agg_scope_topk_paths(const SiftScopeOps *scope, PlannerInfo *root, RelOptInfo *input_rel, RelOptInfo *out)
{
	PathTarget *target = root->upper_targets[UPPERREL_ORDERED];
	const char *why = NULL;
	int			a,
				b;

	if (!sift_agg_scope || !topk_shape_ok(root, input_rel) || target == NULL)
		return;
	a = bms_next_member(input_rel->relids, -1);
	b = bms_next_member(input_rel->relids, a);
	for (int swap = 0; swap < 2; swap++)
	{
		ScopePlan	p = {.scope = scope,.root = root,.fact = root->simple_rel_array[swap ? b : a],.pairs = root->simple_rel_array[swap ? a : b]};

		if (p.fact == NULL || p.pairs == NULL || !sift_agg_scope_plain_relation(root, p.fact) || !sift_agg_scope_pairs_ok(&p) || !sift_agg_scope_pairs_joined(&p))
			continue;
		foreach_ptr(IndexOptInfo, ix, p.fact->indexlist)
		{
			CustomPath *cp;
			Path	   *join;

			p.index = ix;
			if (!index_usable(&p, ix) || !compile_topk(&p, target) || (join = take_sorted_join(out)) == NULL)
				continue;
			cp = makeNode(CustomPath);
			cp->path.pathtype = T_CustomScan;
			cp->path.parent = out;
			cp->path.pathtarget = target;
			cp->path.rows = p.spec.limit > 0 ? p.spec.limit : join->rows;
			sift_agg_scope_summary_price(&p, Min(cp->path.rows, SCOPE_TOPK_MAX), &cp->path);
			cp->path.pathkeys = root->sort_pathkeys;
			cp->methods = &sift_agg_scope_path_methods;
			p.spec.once = p.once;
			cp->custom_paths = list_make1(join);
			cp->custom_private = list_make5(list_make1(sift_agg_scope_spec_pack(&p.spec)), p.fact_tlist, NIL, sift_agg_scope_exprs(&p), sift_agg_spec_pack(&p.scan_spec));
			sift_agg_force_price(&cp->path);
			add_path(out, &cp->path);
			if (!list_member_ptr(out->pathlist, cp))
				add_path(out, join);
			return;
		}
		why = why != NULL ? why : p.why;
	}
	scope_refuse(why, false);
}

/* The keys of a route are integers: one, or an array of them */
static bool
int_keys(const Expr *keys)
{
	const Oid	t = exprType((const Node *) keys);

	return is_int(type_is_array(t) ? get_element_type(t) : t);
}

/* The facts only need to be a plain table: the route prunes its granules, the joins of the plan still run */
bool
sift_agg_scope_route_key(const SiftScopeOps *scope, PlannerInfo *root, RelOptInfo *fact, RelOptInfo *pairs, IndexOptInfo *ix, AttrNumber fact_att, AttrNumber pairs_att, int *ord, Expr **keys)
{
	ScopePlan	p = {.scope = scope,.root = root,.fact = fact,.pairs = pairs,.index = ix};
	bool		ok = false;

	if (!sift_agg_scope || fact->reloptkind != RELOPT_BASEREL || !sift_agg_plain_table(planner_rt_fetch(fact->relid, root)) || !sift_agg_scope_pairs_ok(&p) || !index_usable(&p, ix))
		return false;
	p.irel = scope_rel_open(&p);
	for (int o = 0; o < p.scope->nscopes(p.irel) && !ok; o++)
	{
		reset_spec(&p, o);
		ok = sift_agg_scope_matches(&p, o) && is_int(p.spec.key_type) && sift_agg_scope_fact_attno(&p, p.layout.member_col) == fact_att && p.leg.member == pairs_att && sift_agg_scope_key_filter(&p) &&
			p.spec.key_given && int_keys(p.key_expr);
		if (ok)
		{
			*ord = o;
			*keys = p.key_expr;
		}
	}
	relation_close(p.irel, NoLock);
	return ok;
}

/* The facts, a plain table: what else joins them to the pairs is a condition on the pairs (sift_agg_scope_key_filter), and an outer or anti join is refused by the scope that matches */
static bool
fact_ok(PlannerInfo *root, RelOptInfo *rel)
{
	return rel != NULL && rel->reloptkind == RELOPT_BASEREL && sift_agg_plain_table(planner_rt_fetch(rel->relid, root)) && rel->lateral_relids == NULL;
}

bool
sift_agg_scope_fact_ok(PlannerInfo *root, RelOptInfo *rel)
{
	return fact_ok(root, rel);
}

static void
scope_refuse(const char *why, bool of_shape)
{
	if (why != NULL)
		(of_shape ? sift_agg_arm_refused_by_shape : sift_agg_arm_refused_by) ("scope", AGG_REFUSE_SCOPE, why);
}

static bool
compile_relation(ScopePlan *p, const ScopePlan *like, GroupPathExtraData *extra, RelOptInfo *out, ScopeMode mode)
{
	RelOptInfo *rel = p->leaf == NULL ? p->fact : p->leaf;

	if ((p->leaf != NULL || mode != SCOPE_SCAN) && table_usable(p) && compile_on(p, like, extra, out, p->leaf == NULL ? SCOPE_SUMMARY : mode))
		return true;
	p->table_opfamily = NULL;
	foreach_ptr(IndexOptInfo, ix, rel->indexlist)
	{
		if (!index_usable(p, ix))
			continue;
		p->leaf_index = ix;
		p->index = p->leaf == NULL ? ix : sift_agg_index_as_parent(p->root, p->leaf, p->fact->relid, ix);
		if (p->index != NULL && compile_on(p, like, extra, out, mode))
			return true;
	}
	return false;
}

bool
sift_agg_scope_compile_summary_rel(ScopePlan *p, GroupPathExtraData *extra, RelOptInfo *out)
{
	return compile_relation(p, NULL, extra, out, SCOPE_SUMMARY);
}

static List *
compile_partitions(ScopePlan *p, List *leaves, GroupPathExtraData *extra, RelOptInfo *out, ScopeMode mode)
{
	List	   *parts = NIL;

	foreach_ptr(RelOptInfo, leaf, leaves)
	{
		ScopePlan *part = palloc(sizeof(*part));

		*part = *p;
		part->leaf = leaf;
		if (!compile_relation(part, parts == NIL ? NULL : linitial(parts), extra, out, mode))
			return NIL;
		parts = lappend(parts, part);
	}
	return parts;
}

void
sift_agg_scope_upper_paths(const SiftScopeOps *scope, PlannerInfo *root, RelOptInfo *input_rel, RelOptInfo *out, void *extra)
{
	int			a = -1,
				b;
	const char *why = NULL;

	if (!sift_agg_scope || !shape_ok(root) || out->reltarget == NULL || input_rel->cheapest_total_path == NULL)
		return;
	if (!two_relations(root, input_rel))
	{
		if (sift_agg_scope_try_dim_compose(scope, root, input_rel, out, extra))
			return;
		return scope_refuse(sift_agg_scope_shape_why(root, base_relids(root, input_rel)), true);
	}
	a = bms_next_member(base_relids(root, input_rel), -1);
	b = bms_next_member(base_relids(root, input_rel), a);
	for (int swap = 0; swap < 2; swap++)
	{
		ScopePlan p = {.scope = scope,.root = root,.fact = root->simple_rel_array[swap ? b : a],.pairs = root->simple_rel_array[swap ? a : b],.outer = sift_agg_scope_outer_join(root)};
		const bool partitioned = p.fact != NULL && sift_agg_partitioned_rel_ok(root, p.fact);

		if (p.fact == NULL || p.pairs == NULL || (!partitioned && !sift_agg_scope_fact_ok(root, p.fact)) || !sift_agg_scope_pairs_ok(&p) || !sift_agg_scope_pairs_joined(&p))
			continue;
		if (partitioned)
		{
			List *leaves = sift_agg_live_leaves(root, p.fact, NULL);
			List *parts = compile_partitions(&p, leaves, extra, out, SCOPE_SUMMARY);

			if (parts == NIL)
				parts = compile_partitions(&p, leaves, extra, out, SCOPE_SCAN);
			if (parts != NIL)
			{
				sift_agg_scope_add_path(parts, input_rel, out, extra);
				return;
			}
			continue;
		}
		if (compile_relation(&p, NULL, extra, out, SCOPE_EITHER))
		{
			sift_agg_scope_add_path(list_make1(&p), input_rel, out, extra);
			return;
		}
		why = why != NULL ? why : p.why;
	}
	scope_refuse(why, false);
}

/* The share of the facts the scan of the members of the key reads: the router keeps the granules of the key, which are the share of the facts the join keeps when the parts are sorted by the
 * member, and the router's kept granule share otherwise */
static double
scan_kept(const ScopePlan *p, const RelOptInfo *input_rel)
{
	const SiftOrderOps *order = p->ops->order;
	const Oid	relid = p->index == NULL ? planner_rt_fetch(p->fact->relid, p->root)->relid : p->index->indexoid;
	const double join_share = Min(input_rel->rows / Max(p->fact->rows, 1.0), 1.0);

	if (p->index == NULL)
		return 1.0;
	if (order != NULL && order->lead_att(relid, false) == sift_agg_scope_fact_attno(p, p->layout.member_col))
		return join_share;
	return sift_agg_scope_route_share(p->ops, relid, p->spec.ord, p->key_expr, p->layout.member_col, join_share);
}

static Plan *
scope_plan_path(PlannerInfo *root, RelOptInfo *rel, CustomPath *best, List *tlist, List *clauses, List *custom_plans)
{
	CustomScan *cs = makeNode(CustomScan);
	List	   *scopes = linitial(best->custom_private);
	const ScopeSpec *spec = sift_agg_scope_spec_unpack(linitial(scopes));

	cs->scan.plan.targetlist = tlist;
	cs->scan.scanrelid = 0;
	cs->flags = best->flags;
	cs->custom_plans = custom_plans;
	cs->custom_private = list_concat(list_make1(linitial(best->custom_private)), list_copy_tail(best->custom_private, 4));
	cs->custom_scan_tlist = lsecond(best->custom_private);
	cs->scan.plan.qual = (List *) lthird(best->custom_private);
	cs->custom_exprs = lfourth(best->custom_private);
	cs->methods = spec->scan ? &sift_agg_scope_scan_methods : sift_store_ops_for_oid(spec->relid, spec->is_table)->scope->exec;
	foreach_ptr(List, scope, scopes)
		root->glob->relationOids = lappend_oid(root->glob->relationOids, (Oid) linitial_int(scope));
	return &cs->scan.plan;
}

void
sift_agg_scope_add_path(List *parts, RelOptInfo *input_rel, RelOptInfo *out, GroupPathExtraData *extra)
{
	ScopePlan  *p = linitial(parts);
	CustomPath *cp = makeNode(CustomPath);
	List	   *scopes = NIL,
			   *scans = NIL,
			   *prices = NIL;
	List	   *gexprs = p->spec.scan && p->scan_spec.nkeys > 0 ? sift_agg_group_exprs_of(p->root) : NIL;
	const double groups = p->spec.scan ? (gexprs == NIL ? 1.0 : clamp_row_est(estimate_num_groups(p->root, gexprs, input_rel->rows, NULL, NULL))) :
		sift_agg_scope_summary_groups(p);

	cp->path.pathtype = T_CustomScan;
	cp->path.parent = out;
	cp->path.pathtarget = out->reltarget;
	cp->path.rows = groups;
	cp->custom_paths = list_make1(sift_agg_postgres_path(p->root, input_rel, out, make_pathtarget_from_tlist(p->spec.scan ? p->fact_tlist : p->scan_tlist), (List *) extra->havingQual, groups));
	if (p->ndim_rels > 0)
		cp->custom_paths = list_concat(cp->custom_paths, sift_agg_scope_dim_join_paths(p));
	cp->methods = &sift_agg_scope_path_methods;
	foreach_ptr(ScopePlan, part, parts)
	{
		Path		price = {0};
		List	   *scan_prices = NIL;

		part->spec.once = part->once;
		scopes = lappend(scopes, sift_agg_scope_spec_pack(&part->spec));
		if (p->spec.scan)
		{
			sift_agg_scope_scan_price(part, scan_kept(part, input_rel), input_rel, groups, &price, linitial(cp->custom_paths), &scan_prices);
			scans = lappend(scans, sift_agg_spec_pack(&part->scan_spec));
			prices = lappend(prices, scan_prices);
		}
		else
			sift_agg_scope_summary_price(part, groups, &price);
		cp->path.startup_cost += price.startup_cost;
		cp->path.total_cost += price.total_cost;
	}
	cp->custom_private = list_make4(scopes, p->spec.scan ? p->fact_tlist : p->scan_tlist, extra->havingQual, sift_agg_scope_exprs(p));
	if (p->spec.scan)
		cp->custom_private = lappend(lappend(cp->custom_private, scans), prices);
	sift_agg_force_price(&cp->path);
	sift_agg_arm_priced("scope", cp->path.total_cost, -1);
	add_path(out, &cp->path);
}

List *
sift_agg_scope_spec_pack(const ScopeSpec *s)
{
	List	   *ints = list_make5_int((int) s->relid, s->ord, s->by_key, (int) s->key_type, s->key_given);

	ints = list_concat(ints, list_make5_int(s->ranged, s->nlo, s->nhi, (int) s->time_type, s->grouped_const));
	ints = list_concat(ints, list_make5_int(s->by_month, (int) s->month_type, s->excl_col, s->ncols, s->naggs));
	ints = list_concat(ints, list_make3_int(s->is_table, s->scan, s->member_col));
	ints = list_concat(ints, list_make5_int(s->topk, s->ring_col, s->nulls_first, s->leaf_not_null, s->limit));
	ints = list_concat(ints, list_make5_int(s->key_array, s->tie_col, s->tie_desc, s->once, s->month_utc));
	ints = lappend_int(ints, s->month_zoned);
	for (int i = 0; i < s->ncols; i++)
		ints = lappend_int(ints, s->col != NULL ? s->col[i] : 0);
	for (int i = 0; i < s->nlo + s->nhi; i++)
		ints = lappend_int(ints, s->bound_strat[i]);
	for (int j = 0; j < s->naggs; j++)
	{
		ints = list_concat(ints, list_make5_int(s->agg[j].kind, s->agg[j].arg.attno, (int) s->agg[j].arg.typid, (int) s->agg[j].restype, s->agg[j].arg.scale));
		ints = lappend_int(ints, s->agg[j].fclause);
	}
	return list_make3(ints, s->map_meas, sift_agg_scope_dim_pack(s));
}

ScopeSpec *
sift_agg_scope_spec_unpack(const List *packed)
{
	const List *ints = linitial(packed);
	ScopeSpec  *s = palloc0(sizeof(ScopeSpec));
	int			at = 29;

	SIFT_INVARIANT(list_length(ints) >= at, "corrupt packed scope spec header");
	s->map_meas = lsecond(packed);
	sift_agg_scope_dim_unpack(list_length(packed) >= 3 ? lthird(packed) : NIL, s);
	s->relid = (Oid) list_nth_int(ints, 0), s->ord = list_nth_int(ints, 1), s->by_key = list_nth_int(ints, 2), s->key_type = (Oid) list_nth_int(ints, 3), s->key_given = list_nth_int(ints, 4);
	s->ranged = list_nth_int(ints, 5), s->nlo = list_nth_int(ints, 6), s->nhi = list_nth_int(ints, 7), s->time_type = (Oid) list_nth_int(ints, 8), s->grouped_const = list_nth_int(ints, 9);
	s->by_month = list_nth_int(ints, 10), s->month_type = (Oid) list_nth_int(ints, 11), s->excl_col = list_nth_int(ints, 12), s->ncols = list_nth_int(ints, 13), s->naggs = list_nth_int(ints, 14);
	s->is_table = list_nth_int(ints, 15), s->scan = list_nth_int(ints, 16), s->member_col = list_nth_int(ints, 17), s->topk = list_nth_int(ints, 18), s->ring_col = list_nth_int(ints, 19);
	s->nulls_first = list_nth_int(ints, 20), s->leaf_not_null = list_nth_int(ints, 21), s->limit = list_nth_int(ints, 22), s->key_array = list_nth_int(ints, 23), s->tie_col = list_nth_int(ints, 24);
	s->tie_desc = list_nth_int(ints, 25), s->once = list_nth_int(ints, 26), s->month_utc = list_nth_int(ints, 27), s->month_zoned = list_nth_int(ints, 28);
	SIFT_INVARIANT(s->ncols >= 0 && s->nlo >= 0 && s->nhi >= 0 && s->naggs >= 0 &&
				   (int64) at + s->ncols + s->nlo + s->nhi + (int64) s->naggs * 6 <= list_length(ints),
				   "corrupt packed scope spec");
	if (s->ncols > 0)
	{
		s->col = palloc((Size) s->ncols * sizeof(int));
		for (int i = 0; i < s->ncols; i++)
			s->col[i] = list_nth_int(ints, at++);
	}
	if (s->nlo + s->nhi > 0)
	{
		s->bound_strat = palloc((Size) (s->nlo + s->nhi) * sizeof(int));
		for (int i = 0; i < s->nlo + s->nhi; i++)
			s->bound_strat[i] = list_nth_int(ints, at++);
	}
	s->agg = palloc(Max(s->naggs, 1) * sizeof(SiftAggCall));
	for (int j = 0; j < s->naggs; j++, at += 6)
		s->agg[j] = (SiftAggCall) {.kind = list_nth_int(ints, at),.arg = {.attno = list_nth_int(ints, at + 1),.typid = (Oid) list_nth_int(ints, at + 2),.scale = list_nth_int(ints, at + 4)},
		.restype = (Oid) list_nth_int(ints, at + 3),.fclause = list_nth_int(ints, at + 5)};
	return s;
}
