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
#include <float.h>

#include "access/genam.h"
#include "access/relation.h"
#include "access/table.h"
#include "access/stratnum.h"
#include "catalog/index.h"
#include "catalog/pg_am_d.h"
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
#include "agg/plan/ast.h"
#include "agg/plan/part.h"
#include "agg/plan/rewrite.h"
#include "agg/agg.h"
#include "agg/cost/card.h"
#include "agg/cost/model.h"
#include "agg/explain.h"
#include "agg/expr/num.h"
#include "agg/refuse.h"
#include "agg/safety.h"
#include "agg/scope/ext.h"
#include "agg/scope/route.h"
#include "agg/scope/scope.h"
#include "agg/settings.h"
#include "agg/vexpr.h"
#include "col/api/rel.h"

static Plan *scope_plan_path(PlannerInfo *root, RelOptInfo *rel, CustomPath *best, List *tlist, List *clauses, List *custom_plans);

const CustomPathMethods sift_agg_scope_path_methods = {"Sift Scope Summary", scope_plan_path, NULL};

static void scope_refuse(const char *why, bool of_shape);

static bool is_int(Oid typid) { return typid == INT2OID || typid == INT4OID || typid == INT8OID; }
static bool member_var(const ScopePlan *p, const Node *n) { const Node *bare = sift_agg_strip_relabel((Node *) n); return bare != NULL && IsA(bare, Var) && sift_agg_scope_index_col(p, (const Var *) bare) == p->layout.member_col; }

/* The columns of the tuple the node leaves are those of its scan tlist, in the order the statement names them */
static void
add_col(ScopePlan *p, Expr *e, int what)
{
	foreach_node(TargetEntry, te, p->scan_tlist)
		if (equal(te->expr, e))
			return;
	sift_agg_tlist_add(&p->scan_tlist, copyObject(e), NULL, false);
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
	bool		is_f8_leaf = false;
	int			m;

	if (arg == NULL || (m = sift_agg_scope_measure_col(p, arg, &is_f8_leaf)) < 0)
		return false;
	g->arg = (SiftAggCol) {.attno = m,.typid = exprType((const Node *) arg),.scale = p->layout.meas_scale[m]};
	if (g->kind == SAGG_COUNT)
		return true;
	p->f8_aggs = is_f8_leaf ? bms_add_member(p->f8_aggs, p->spec.naggs) : p->f8_aggs;
	if (is_f8_leaf || sift_agg_class(g->arg.typid) == SAGG_C_F64)
		return !sift_agg_exact_float || (g->kind != SAGG_SUM && g->kind != SAGG_AVG);
	return is_int(g->arg.typid) || g->arg.typid == NUMERICOID;
}

/* count(col) of a non-NULL column or the strictly joined scope member, and count(DISTINCT pk) of a unique one when each output tuple reads one key, count the rows count(*) does */
static Aggref *
rows_counted(const ScopePlan *p, Aggref *a, Aggref *star)
{
	const Var  *v = list_length(a->args) == 1 ? (const Var *) ((TargetEntry *) linitial(a->args))->expr : NULL;
	Aggref		plain = *a;
	SiftAggKind kind;

	plain.aggfilter = NULL;
	if (v == NULL || !IsA(v, Var) || v->varno != p->fact->relid || v->varlevelsup != 0 || v->varattno <= 0 ||
		(!bms_is_member(v->varattno, p->fact->notnullattnums) && sift_agg_scope_index_col(p, v) != p->layout.member_col) ||
		!sift_agg_agg_kind(&plain, &kind) || (kind != SAGG_COUNT && kind != SAGG_COUNT_DISTINCT) ||
		(kind == SAGG_COUNT_DISTINCT && (!(p->spec.by_key || (p->spec.key_given && !p->spec.key_array) || p->once) || !sift_agg_distinct_key_of_row(a, p->fact))))
		return a;
	*star = *a;
	star->aggstar = true;
	star->args = star->aggdistinct = NIL;
	return star;
}

static bool
compile_agg(ScopePlan *p, Aggref *written)
{
	SiftAggCall g = {.restype = written->aggtype};
	Aggref		star;
	Aggref	   *a = rows_counted(p, written, &star);
	const Expr *arg;
	int			m;

	p->has_distinct_agg |= (written->aggdistinct != NIL);

	if (sift_agg_scope_key_count(p, a))
	{
		add_col(p, (Expr *) written, SCOPE_COL_KEYS);
		return true;
	}
	if (p->spec.map_each && sift_agg_scope_map_each_agg(p, written, a, &g))
		;
	else if (sift_agg_agg_kind(a, &g.kind) && (arg = (const Expr *) sift_agg_scope_case_count(a, g.kind)) != NULL)
	{
		int			bmask;

		if (!sift_agg_scope_bin_filter(p, (const Node *) arg, &m, &bmask))
			return false;
		g.arg = (SiftAggCol) {.attno = m,.typid = INT8OID};
		g.fclause = bmask + 1;
	}
	else if (sift_agg_scope_distinct_count(p, a, &g))
		;
	else if (a->aggfilter != NULL)
	{
		Aggref		plain = *a;
		int			bmask;

		plain.aggfilter = NULL;
		if (!sift_agg_agg_kind(&plain, &g.kind) || sift_agg_kind_distinct(g.kind))
			return false;
		if (sift_agg_scope_compile_arr_filter(p, (const Node *) a->aggfilter, &g.fclause) ||
			sift_agg_scope_compile_dim_filter(p, (const Node *) a->aggfilter, &g.fclause))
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
	add_col(p, (Expr *) written, p->spec.naggs++);
	return true;
}

/* The expressions of the statement that are not aggregates are the columns it groups by (or the key it names) */
static bool
compile_walk(Node *n, ScopePlan *p)
{
	if (n == NULL)
		return false;
	if (IsA(n, GroupingFunc) || IsA(n, WindowFunc))
		return true;
	if (IsA(n, Aggref))
		return !compile_agg(p, (Aggref *) n);
	if (sift_agg_scope_key_var(p, n) && (p->spec.by_key || p->spec.key_given))
	{
		add_col(p, (Expr *) n, SCOPE_COL_KEY);
		return false;
	}
	if (p->spec.by_member && member_var(p, n))
	{
		add_col(p, (Expr *) n, SCOPE_COL_MEMBER);
		return false;
	}
	if (p->month_expr != NULL && equal(n, p->month_expr))
	{
		add_col(p, (Expr *) n, SCOPE_COL_MONTH);
		return false;
	}
	for (int i = 0; i < p->spec.ngroup_dims; i++)
		if (equal(n, p->spec.dim_groups[i].expr))
		{
			add_col(p, (Expr *) n, scope_col_slot(SCOPE_COL_DIM, i));
			return false;
		}
	foreach_ptr(Expr, ke, p->key_rel_group_exprs)
		if (equal(n, ke))
		{
			add_col(p, (Expr *) n, scope_col_slot(SCOPE_COL_KEY_REL_GROUP, foreach_current_index(ke)));
			return false;
		}
	if (sift_agg_scope_period_col(p, n) != 0)
	{
		add_col(p, (Expr *) n, sift_agg_scope_period_col(p, n));
		return false;
	}
	if (p->spec.map_each)
	{
		const int	ms = sift_agg_scope_map_each_out_col(p, n);

		if (ms >= 0)
			return add_col(p, (Expr *) n, scope_col_slot(SCOPE_COL_MAP_KEY, ms)), false;
	}
	if (p->spec.nlookup_groups > 0)
	{
		const int	ls = sift_agg_scope_lookup_out_col(p, n);

		if (ls >= 0)
			return add_col(p, (Expr *) n, scope_col_slot(SCOPE_COL_LOOKUP, ls)), false;
	}
	if (p->bin_band_expr != NULL && equal(n, p->bin_band_expr))
		return add_col(p, (Expr *) n, scope_col_slot(SCOPE_COL_BIN_BAND, 0)), false;
	if (IsA(n, Var))
		return true;
	return expression_tree_walker(n, compile_walk, p);
}

static bool compile_exprs(ScopePlan *p, Node *e) { return !compile_walk(e, p); }

/* `leaf IS NULL`: the soft-delete test. The rows it holds a value in are the entity side's to count out of the cubes */
static bool
compile_soft_delete(ScopePlan *p, NullTest *nt)
{
	const int	col = IsA(nt->arg, Var) && !nt->argisrow ? sift_agg_scope_index_col(p, (Var *) nt->arg) : -1;

	if (p->summary != NULL || nt->nulltesttype != IS_NULL || col < 1 || p->spec.excl_col != 0 || !p->scope->excl_ok(p->irel, p->spec.ord, col))
		return false;
	p->spec.excl_col = col;
	return true;
}

static bool
compile_fact_qual(ScopePlan *p, Expr *clause)
{
	if (clause == p->period_or)
		return true;
	if (IsA(clause, NullTest))
	{
		const NullTest *nt = (const NullTest *) clause;
		const int	col = IsA(nt->arg, Var) && !nt->argisrow ? sift_agg_scope_index_col(p, (const Var *) nt->arg) : -1;

		return (col > 0 && !sift_agg_scope_is_dim_col(p, col) && compile_soft_delete(p, (NullTest *) clause)) ||
			sift_agg_scope_compile_dim_qual(p, clause) || sift_agg_scope_compile_bin_qual(p, clause);
	}
	return (IsA(clause, OpExpr) && sift_agg_scope_compile_window_qual(p, (OpExpr *) clause)) ||
		sift_agg_scope_compile_dim_qual(p, clause) || sift_agg_scope_compile_member_cover(p, clause) ||
		sift_agg_scope_compile_bin_qual(p, clause);
}

static bool
compile_fact_quals(ScopePlan *p)
{
	if (!agg_rel_security_ok(p->root, p->fact))
		return false;
	foreach_node(RestrictInfo, ri, p->fact->baserestrictinfo)
		if (ri->pseudoconstant || ((p->index == NULL || !list_member(p->index->indpred, ri->clause)) &&
			(p->summary_index == NULL || !predicate_implied_by(list_make1(ri->clause), p->summary_index->indpred, false)) && !compile_fact_qual(p, ri->clause)))
			return false;
	if (!sift_agg_scope_compile_periods(p))
		return false;
	p->spec.nlo = list_length(p->lo_strats);
	p->spec.nhi = list_length(p->hi_strats);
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
	return true;
}

/* The key and the month, once each; a value of the run (a constant, a parameter) and the columns PostgreSQL left out of the grouping because the key is a constant have none */
static bool
compile_groups(ScopePlan *p)
{
	List	   *tlist = p->root->parse->targetList;
	bool		grouped = false;

	foreach_node(SortGroupClause, sgc, p->root->processed_groupClause)
	{
		Node	   *g = get_sortgroupclause_expr(sgc, tlist);
		int			kr_idx = -1;

		foreach_ptr(Expr, ke, p->key_rel_group_exprs)
			if (equal(g, ke))
			{
				kr_idx = foreach_current_index(ke);
				break;
			}
		if (sift_agg_scope_key_var(p, g) && !p->spec.by_key)
		{
			p->spec.by_key = true;
			add_col(p, (Expr *) g, SCOPE_COL_KEY);
		}
		else if (sift_agg_scope_month_group(p, g))
			add_col(p, (Expr *) g, SCOPE_COL_MONTH);
		else if (member_var(p, g) && !p->spec.by_member && is_int(exprType(g)))
		{
			p->spec.by_member = true;
			add_col(p, (Expr *) g, SCOPE_COL_MEMBER);
		}
		else if (sift_agg_scope_compile_dim_group(p, g) || sift_agg_scope_compile_dim_out_group(p, g))
		{
			int			slot = p->spec.ngroup_dims - 1;

			for (int i = 0; i < p->spec.ngroup_dims; i++)
				if (equal(g, p->spec.dim_groups[i].expr))
					slot = i;
			add_col(p, (Expr *) g, scope_col_slot(SCOPE_COL_DIM, slot));
		}
		else if (kr_idx >= 0)
			add_col(p, (Expr *) g, scope_col_slot(SCOPE_COL_KEY_REL_GROUP, kr_idx));
		else if (sift_agg_scope_period_col(p, g) != 0)
			add_col(p, (Expr *) g, sift_agg_scope_period_col(p, g));
		else if (p->spec.map_each && sift_agg_scope_map_each_group(p, g))
			add_col(p, (Expr *) g, scope_col_slot(SCOPE_COL_MAP_KEY, p->spec.nmap_groups - 1));
		else if (p->nlookup_rels > 0 && sift_agg_scope_compile_lookup_group(p, g, &kr_idx))
			add_col(p, (Expr *) g, scope_col_slot(SCOPE_COL_LOOKUP, kr_idx));
		else if (sift_agg_scope_compile_bin_band(p, g))
			add_col(p, (Expr *) g, scope_col_slot(SCOPE_COL_BIN_BAND, 0));
		else if (sift_agg_scope_runtime_stable_expr(g))
			continue;
		else
			return false;
		grouped = true;
	}
	p->spec.nkey_rel_groups = p->spec.nkey_rel_key_groups = list_length(p->key_rel_group_exprs);
	if (p->spec.nkey_rel_groups > 0)
		p->spec.key_rel_groups = palloc_array(ScopeKeyGroup, p->spec.nkey_rel_groups);
	foreach_ptr(Expr, ke, p->key_rel_group_exprs)
	{
		const int	idx = foreach_current_index(ke);

		p->spec.key_rel_groups[idx] = (ScopeKeyGroup) {.type = exprType((Node *) ke),.coll = exprCollation((Node *) ke)};
	}
	p->spec.grouped_const = !grouped && p->root->parse->groupClause != NIL;
	if (p->root->parse->groupingSets != NIL)
	{
		Index		member_ref = 0;
		Bitmapset  *period_refs = NULL;
		bool		has_member_set = false,
					has_total_set = false;

		if (!p->spec.by_member || p->spec.by_key || p->spec.by_month || p->spec.ngroup_dims > 0 ||
			p->spec.nkey_rel_groups > 0 || p->spec.map_each || p->spec.nlookups > 0 || p->spec.grouped_const ||
			p->leaf != NULL || list_length(p->root->parse->groupingSets) != 2)
			return false;
		foreach_node(SortGroupClause, sgc, p->root->processed_groupClause)
		{
			Node	   *g = get_sortgroupclause_expr(sgc, tlist);

			if (member_var(p, g))
				member_ref = sgc->tleSortGroupRef;
			else if (sift_agg_scope_period_col(p, g) != 0)
				period_refs = bms_add_member(period_refs, (int) sgc->tleSortGroupRef);
			else
				return false;
		}
		if (member_ref == 0)
			return false;
		foreach_ptr(List, set, p->root->parse->groupingSets)
		{
			Bitmapset  *refs = NULL;

			foreach_int(ref, set)
				refs = bms_add_member(refs, ref);
			if (bms_equal(refs, period_refs))
				has_total_set = true;
			else if (bms_is_member((int) member_ref, refs))
			{
				refs = bms_del_member(refs, (int) member_ref);
				if (bms_equal(refs, period_refs))
					has_member_set = true;
			}
			bms_free(refs);
		}
		bms_free(period_refs);
		if (!has_member_set || !has_total_set)
			return false;
		p->spec.member_rollup = true;
	}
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
grain_distinct_ok(ScopePlan *p)
{
	const ScopeTimeGrain g = p->spec.by_month ? sift_agg_scope_expr_grain((const Node *) p->month_expr) : SCOPE_GRAIN_MONTH;

	for (int j = 0; j < p->spec.naggs; j++)
	{
		const SiftAggCall *a = &p->spec.agg[j];

		if (a->kind != SAGG_COUNT_DISTINCT)
			continue;
		if (g == SCOPE_GRAIN_DAY || g == SCOPE_GRAIN_WEEK)
			return false;
		if (a->fclause == SCOPE_FCLAUSE_DIST_DIM)
		{
			if (p->spec.has_dim_usage || p->spec.by_member || p->spec.nkey_rel_groups > 0)
				return false;
			p->spec.dim_mask |= UINT32_C(1) << a->arg.attno;
		}
	}
	return true;
}

static bool
compile_target(ScopePlan *p, GroupPathExtraData *extra, RelOptInfo *out)
{
	sift_agg_scope_periods_begin(p);
	if (!((p->map_rel == NULL || sift_agg_scope_map_each_prepare(p)) && compile_groups(p) && sift_agg_scope_add_dim_out_exprs(p, out, extra) &&
		  sift_agg_scope_add_lookup_out_exprs(p, out, extra) && sift_agg_scope_key_filter(p) && compile_fact_quals(p) &&
		  sift_agg_scope_compile_dim_joins(p) && sift_agg_scope_compile_lookups(p) &&
		  (!p->spec.grouped_const || p->spec.key_given) &&
		  ((p->spec.key_given && !p->spec.key_array) || p->spec.by_key || p->spec.nkey_rel_groups > 0 || !p->spec.by_month) &&
		  compile_exprs(p, (Node *) out->reltarget->exprs) && (extra->havingQual == NULL || compile_exprs(p, extra->havingQual)) &&
		  sift_agg_scope_finalize_dims(p) && (p->spec.nperiods == 0 || p->spec.ndim_joins == 0) &&
		  (!p->spec.map_each || sift_agg_scope_map_each_finalize(p)) && sift_agg_scope_finalize_lookups(p) &&
		  sift_agg_scope_finalize_bin_bands(p) &&
		  (!p->spec.by_member || (p->layout.has_entity_month && p->layout.has_dsets && p->spec.key_given && !p->spec.key_array && !p->spec.has_dim_usage && p->spec.nkey_rel_groups == 0 && !p->spec.by_key)) &&
		  (!p->spec.member_rollup || (!p->has_distinct_agg && !p->spec.by_month && !p->spec.map_each && p->spec.nlookups == 0 && p->leaf == NULL)) &&
		  (!p->spec.has_member_rel || (p->spec.key_given && !p->spec.key_array && !p->spec.by_key && !p->spec.by_member)) &&
		  sift_agg_scope_key_count_ok(p, 1) && grain_distinct_ok(p)))
		return false;
	order_like_target(p, out->reltarget);
	return true;
}

/* The tables a join reads, without the outer joins PostgreSQL numbers among its relids */
static Relids base_relids(const PlannerInfo *root, const RelOptInfo *rel) { return bms_intersect(rel->relids, root->all_baserels); }

static bool
shape_ok(PlannerInfo *root)
{
	Query	   *parse = root->parse;

	return sift_enable_agg && parse->hasAggs && !parse->hasRowSecurity && root->qual_security_level == 0 && !parse->hasDistinctOn && !parse->hasTargetSRFs &&
		(parse->groupingSets == NIL || list_length(parse->groupingSets) == 2);
}

static void
reset_spec(ScopePlan *p, int ord)
{
	p->spec = (ScopeSpec) {.relid = RelationGetRelid(p->irel),.summary_oid = p->summary != NULL ? RelationGetRelid(p->summary) : InvalidOid,.is_table = p->index == NULL,.ord = ord,.key_type = p->spec.key_type,.group_dim = -1,.use_rollup = -1,.bin_band_meas = -1};
	p->cap_aggs = p->cap_cols = p->cap_groups = p->cap_filters = p->cap_lookup_groups = 0;
	p->key_expr = p->month_expr = p->dim_group_expr = p->member_cover_expr = p->bin_band_expr = NULL; p->period_shift_var = NULL; p->member_cover_path = NULL; p->pairs_member_att = InvalidAttrNumber;
	p->bin_qual_meas = -1; p->bin_qual_mask = 63;
	if (p->ndim_rels > 0) p->spec.dim_joins = palloc0_array(ScopeDimJoin, p->ndim_rels);
	if (p->nlookup_rels > 0) p->spec.lookups = palloc0_array(ScopeLookupJoin, p->nlookup_rels);
	p->dim_null_exprs = p->lookup_null_exprs = p->lo_exprs = p->hi_exprs = p->lo_strats = p->hi_strats = p->dim_set_exprs = p->period_exprs = p->map_out_exprs = p->scan_tlist = NIL;
	p->f8_aggs = NULL; p->map_has_cuts = p->has_map_distinct_id = p->has_map_distinct_ent = p->period_shift_neg = p->has_distinct_agg = false;
}

/* What no cube tells (a qual on a leaf of the facts, a key of a document) is the scan of the facts that are the members of the key K of the pairs */
static bool
compile_scan(ScopePlan *p, GroupPathExtraData *extra, RelOptInfo *out)
{
	bool		by_key = false;
	Var		   *key_var = NULL;

	if (p->root->parse->groupingSets != NIL || !sift_agg_scope_key_filter(p) || !sift_agg_scope_key_bound(p))
		return false;
	if (!sift_agg_scope_scan_by_key_ok(p, out, extra, &by_key, &key_var))
		return false;
	p->spec = (ScopeSpec) {.relid = p->spec.relid,.is_table = p->spec.is_table,.ord = p->spec.ord,.key_type = p->spec.key_type,.by_key = by_key,.key_given = true,.key_array = p->spec.key_array,.scan = true,
	.member_col = p->layout.member_col};
	p->scan_key_var = key_var;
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

	sift_agg_scope_open(p);
	for (int ord = 0; ord < sift_agg_scope_count(p) && !ok; ord++)
	{
		reset_spec(p, ord);
		if (!sift_agg_scope_matches(p, ord) || !pairs_groups_ok(p))
			continue;
		if (mode != SCOPE_SCAN && p->scope->exec != NULL && compile_target(p, extra, out) && sift_agg_scope_semi_ok(p) &&
			(like == NULL || sift_agg_scope_alike(like, p)))
			ok = true;
		else if (mode != SCOPE_SUMMARY && p->summary == NULL && !p->spec.has_member_rel)
		{
			reset_spec(p, ord);
			ok = compile_scan(p, extra, out) && sift_agg_scope_semi_ok(p) && (like == NULL || sift_agg_scope_alike(like, p));
		}
	}
	if (!ok && p->summary != NULL && mode != SCOPE_SCAN)
		sift_agg_arm_refused_by_shape("sift_scope", AGG_REFUSE_DERIVED_SHAPE, RelationGetRelationName(p->summary));
	sift_agg_scope_close(p);
	return ok;
}

static bool topk_limit_param(Node *limit) { Node *b = limit == NULL ? NULL : strip_implicit_coercions(limit); return b != NULL && IsA(b, Param) && ((const Param *) b)->paramkind == PARAM_EXTERN; }

static bool
topk_shape_ok(PlannerInfo *root, int nrels)
{
	const Query *q = root->parse;
	const bool	plain = !q->hasAggs && q->groupClause == NIL && q->groupingSets == NIL && !q->hasWindowFuncs && !q->hasDistinctOn && q->distinctClause == NIL && !q->hasTargetSRFs;
	const bool	lim_p = topk_limit_param(q->limitCount), off_p = topk_limit_param(q->limitOffset);
	const bool	lim_c = q->limitCount != NULL && IsA(q->limitCount, Const) && !((const Const *) q->limitCount)->constisnull &&
		DatumGetInt64(((const Const *) q->limitCount)->constvalue) >= 1 && DatumGetInt64(((const Const *) q->limitCount)->constvalue) <= SCOPE_TOPK_MAX;
	const bool	off_c = q->limitOffset == NULL || (IsA(q->limitOffset, Const) && (((const Const *) q->limitOffset)->constisnull ||
		(DatumGetInt64(((const Const *) q->limitOffset)->constvalue) >= 0 && DatumGetInt64(((const Const *) q->limitOffset)->constvalue) <= SCOPE_TOPK_MAX)));
	const bool	limited = ((lim_c && off_c && root->limit_tuples >= 1 && root->limit_tuples <= SCOPE_TOPK_MAX) || ((lim_p || off_p) && (lim_c || lim_p) && (off_c || off_p))) &&
		q->limitOption == LIMIT_OPTION_COUNT && (list_length(q->sortClause) == 1 || list_length(q->sortClause) == 2);

	return sift_enable_agg && q->commandType == CMD_SELECT && plain && limited && !q->hasRowSecurity && root->qual_security_level == 0 && root->rowMarks == NIL &&
		nrels >= 2 && list_length(root->join_info_list) < nrels;
}

/* ORDER BY leaf DESC of a leaf of the index that can be a ring, and whether the ring (NULLS LAST) serves the way the statement puts the NULLs */
static bool
topk_order(ScopePlan *p, SortGroupClause *sgc)
{
	const Var  *v = (const Var *) get_sortgroupclause_expr(sgc, p->root->parse->targetList);
	int			col = IsA(v, Var) ? sift_agg_scope_index_col(p, v) : -1;

	if (col < 1 || !(p->summary != NULL ? bms_is_member(col, p->layout.ring_cols) : p->scope->ring_col(p->irel, col)) || get_op_opfamily_strategy(sgc->sortop, sift_agg_scope_opfamily(p, col)) != BTGreaterStrategyNumber)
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

/* A unique btree index of one integer column of the facts that is never NULL and that a leaf holds: the rows of the ring, fetched by it, hold the columns no leaf does */
static bool
topk_fetch_key(ScopePlan *p)
{
	const Oid	relid = planner_rt_fetch(p->fact->relid, p->root)->relid;

	foreach_node(IndexOptInfo, ix, p->fact->indexlist)
	{
		const Var	v = {.xpr.type = T_Var,.varno = p->fact->relid,.varattno = ix->indexkeys[0]};
		const int	col = ix->relam == BTREE_AM_OID && ix->unique && ix->immediate && !ix->hypothetical && ix->indpred == NIL && ix->nkeycolumns == 1 &&
			v.varattno > 0 && bms_is_member(v.varattno, p->fact->notnullattnums) && is_int(get_atttype(relid, v.varattno)) ? sift_agg_scope_index_col(p, &v) : -1;

		if (col > 0 && p->ops->leaf_holds(RelationGetRelid(p->irel), p->index == NULL, col, sift_agg_class(get_atttype(relid, v.varattno))))
		{
			p->spec.fetch_index = ix->indexoid;
			p->spec.fetch_col = col;
			return true;
		}
	}
	return false;
}

/* The columns of the rows: those the scan decodes as they are stored (SiftAggSpec.key of the spec that follows the scope spec in the plan), the others of the rows fetched by a unique key */
static bool
topk_output(ScopePlan *p, const PathTarget *target)
{
	const Oid	relid = RelationGetRelid(p->irel);
	const Oid	fact_oid = planner_rt_fetch(p->fact->relid, p->root)->relid;
	bool		fetch = false;
	bool	   *dim_needed = palloc0_array(bool, p->ndim_rels);

	p->scan_spec = (SiftAggSpec) {.relid = relid,.is_table = p->index == NULL};
	p->scan_spec.key = palloc(Max(list_length(target->exprs), 1) * sizeof(SiftAggCol));
	foreach_ptr(Expr, e, target->exprs)
	{
		const Var  *v = (const Var *) e;
		const bool	key = sift_agg_scope_key_var(p, (const Node *) e);
		const int	col = key || !IsA(e, Var) ? -1 : sift_agg_scope_index_col(p, v);
		int			what = key ? SCOPE_COL_KEY : col;

		if (!key && (col < 1 || !p->ops->leaf_holds(relid, p->index == NULL, col, sift_agg_class(v->vartype))))
		{
			const int	dwhat = sift_agg_scope_topk_dim_expr(p, e, dim_needed);

			if (dwhat == -1)
			{
				if (!IsA(e, Var) || v->varno != p->fact->relid || v->varlevelsup != 0 || v->varattno <= 0)
					return false;
				what = SCOPE_COL_HEAP;
				fetch = true;
			}
			else
				what = dwhat;
		}
		if (p->scan_spec.nkeys == SIFT_AGG_MAX_KEYS)
			return false;
		p->scan_spec.key[p->scan_spec.nkeys++] = (SiftAggCol) {.attno = what,.typid = exprType((const Node *) e)};
		sift_agg_tlist_add(&p->fact_tlist, copyObject(e), NULL, false);
	}
	p->spec.ntopk_dims = p->ndim_rels;
	p->spec.topk_dims = palloc0_array(ScopeTopkDim, p->ndim_rels);
	for (int k = 0; k < p->ndim_rels; k++)
	{
		p->spec.topk_dims[k].left = p->dim_rels[k].left;
		p->spec.topk_dims[k].pk_index = dim_needed[k] ? p->dim_rels[k].pk_index : InvalidOid;
		if (dim_needed[k])
		{
			Var			fv = {.xpr.type = T_Var,.varno = p->fact->relid,.varattno = p->dim_rels[k].fk_att};
			const Oid	ftype = get_atttype(fact_oid, p->dim_rels[k].fk_att);
			const int	fcol = sift_agg_scope_index_col(p, &fv);

			p->spec.topk_dims[k].fk_att = p->dim_rels[k].fk_att;
			p->spec.topk_dims[k].fk_type = ftype;
			if (fcol > 0 && p->ops->leaf_holds(relid, false, fcol, sift_agg_class(ftype)))
				p->spec.topk_dims[k].fk_col = fcol;
			else
			{
				p->spec.topk_dims[k].fk_col = 0;
				fetch = true;
			}
		}
	}
	sift_agg_scope_topk_collect_quals(p, dim_needed);
	return !fetch || topk_fetch_key(p);
}

static bool
topk_why(ScopePlan *p, bool ok, const char *why)
{
	if (!ok && p->why == NULL)
		p->why = why;
	return ok;
}

static bool
topk_keys_ok(const ScopePlan *p) { return !p->spec.key_array || !IsA(p->key_expr, Const) || sift_agg_scope_const_keys((const Const *) p->key_expr) <= SCOPE_TOPK_MAX_KEYS; }

static bool
compile_topk(ScopePlan *p, const PathTarget *target)
{
	bool		ok = false;

	sift_agg_scope_open(p);
	for (int ord = 0; ord < sift_agg_scope_count(p) && !ok; ord++)
	{
		reset_spec(p, ord);
		p->spec.topk = true;
		p->fact_tlist = NIL;
		ok = sift_agg_scope_matches(p, ord) && sift_agg_scope_key_filter(p) && sift_agg_scope_key_bound(p) &&
			topk_why(p, topk_keys_ok(p) && (p->summary == NULL || p->layout.topk > 0), "the newest rows are read from the ring of one scope key: a list of keys runs the join") &&
			topk_why(p, compile_fact_quals(p) && p->spec.ndim_filters == 0, "the newest rows of a key are read from its ring alone: a condition on the facts runs the join") &&
			topk_why(p, topk_order(p, linitial_node(SortGroupClause, p->root->parse->sortClause)), "the ORDER BY is not a leaf the scope keeps a ring of, newest first") &&
			topk_why(p, !p->spec.ranged || p->spec.ring_col == p->layout.time_col, "a window of the facts is read from the ring of their time leaf alone") &&
			topk_why(p, list_length(p->root->parse->sortClause) == 1 || topk_tie(p, lsecond_node(SortGroupClause, p->root->parse->sortClause)),
					 "the second ORDER BY column is not an integer or a time that is never NULL") &&
			topk_why(p, topk_output(p, target), "the statement returns a column the scan does not decode as it is stored") && sift_agg_scope_semi_ok(p);
	}
	sift_agg_scope_close(p);
	p->spec.topk = ok;
	p->spec.limit = topk_limit_param(p->root->parse->limitCount) ? 0 : (int) DatumGetInt64(((const Const *) p->root->parse->limitCount)->constvalue);
	p->spec.offset = p->root->parse->limitOffset == NULL ? 0 : topk_limit_param(p->root->parse->limitOffset) ? -1 :
		((const Const *) p->root->parse->limitOffset)->constisnull ? 0 : (int) DatumGetInt64(((const Const *) p->root->parse->limitOffset)->constvalue);
	p->spec.ncols = p->scan_spec.nkeys;
	return ok;
}

/*
 * The newest rows of a scope key (ORDER BY ring leaf DESC LIMIT n over the facts joined to the pairs of the key) are the ring of the key in the summary (col/f2/cube/topk.c); the join, sorted, is the
 * child of the node, for a snapshot the summary does not count exactly. The child is a sorted path of the ordered relation, which create_ordered_paths filled from the paths of the join: the input
 * relation lists paths that add_path freed there.
 */
static bool
try_topk_path(ScopePlan *p, PlannerInfo *root, RelOptInfo *out, PathTarget *target)
{
	CustomPath *cp;
	Path	   *join;

	if (!compile_topk(p, target) || !sift_agg_scope_topk_in_reach(p) || (join = sift_agg_scope_take_child(out, root->limit_tuples)) == NULL)
		return false;
	cp = (CustomPath *) sift_agg_make_path(out, &sift_agg_scope_path_methods, 0, 0,
		p->spec.limit > 0 && p->spec.offset >= 0 ? p->spec.limit + p->spec.offset : join->rows, root->sort_pathkeys, NIL, list_make1(join));
	cp->path.pathtarget = target;
	sift_agg_scope_read_price(p, &cp->path);
	sift_agg_scope_out_price(p, Min(cp->path.rows, SCOPE_TOPK_MAX), &cp->path);
	p->spec.once = p->once;
	cp->custom_private = list_make5(list_make1(sift_agg_scope_spec_pack(&p->spec)), p->fact_tlist, NIL, sift_agg_scope_exprs(p), sift_agg_spec_pack(&p->scan_spec));
	sift_agg_force_price(&cp->path);
	if (OidIsValid(p->spec.summary_oid))
		sift_agg_arm_priced("sift_scope", cp->path.total_cost, join->total_cost);
	if (cp->path.total_cost >= join->total_cost) { add_path(out, join); return false; }
	add_path(out, &cp->path);
	if (!list_member_ptr(out->pathlist, cp))
		add_path(out, join);
	return true;
}

void
sift_agg_scope_topk_paths(const SiftScopeOps *scope, PlannerInfo *root, RelOptInfo *input_rel, RelOptInfo *out)
{
	PathTarget *target = root->upper_targets[UPPERREL_ORDERED];
	const char *why = NULL;
	Relids		brels;
	int		   *rtis;
	int			nr = 0, r = -1;

	brels = base_relids(root, input_rel);
	if (!sift_agg_scope || target == NULL || !topk_shape_ok(root, bms_num_members(brels)))
		return;
	rtis = palloc_array(int, bms_num_members(brels));
	while ((r = bms_next_member(brels, r)) >= 0)
		rtis[nr++] = r;
	for (int fi = 0; fi < nr; fi++)
		for (int pi = 0; pi < nr; pi++)
		{
			ScopePlan	p = {.scope = scope,.root = root,.fact = root->simple_rel_array[rtis[fi]],.pairs = root->simple_rel_array[rtis[pi]]};

			if (fi == pi || p.fact == NULL || p.pairs == NULL || !sift_agg_scope_fact_ok(root, p.fact) ||
				!sift_agg_scope_pairs_ok(&p) || !sift_agg_scope_pairs_joined(&p) || p.outer || p.pairs->joininfo != NIL ||
				(nr > 2 && !sift_agg_scope_topk_find_dims(&p, brels, target)))
				continue;
			if (sift_agg_scope_table_usable(&p) && try_topk_path(&p, root, out, target))
				return;
			p.table_opfamily = NULL;
			foreach_ptr(IndexOptInfo, ix, p.fact->indexlist)
			{
				if (sift_agg_scope_candidate(&p, p.fact, ix) && try_topk_path(&p, root, out, target))
					return;
			}
			why = why != NULL ? why : p.why;
		}
	scope_refuse(why, false);
}

/* The keys of a route are integers: one, or an array of them */
static bool
int_keys(const Expr *keys) { const Oid t = exprType((const Node *) keys); return is_int(type_is_array(t) ? get_element_type(t) : t); }

static bool
route_matches(ScopePlan *p, AttrNumber fact_att, AttrNumber pairs_att, int *ord, Expr **keys)
{
	bool        ok = false;

	sift_agg_scope_open(p);
	for (int o = 0; o < sift_agg_scope_count(p) && !ok; o++)
	{
		reset_spec(p, o);
		ok = sift_agg_scope_matches(p, o) && is_int(p->spec.key_type) &&
			sift_agg_scope_fact_attno(p, p->layout.member_col) == fact_att && sift_agg_scope_pairs_col(p, pairs_att) == p->leg.member &&
			sift_agg_scope_key_filter(p) && p->spec.key_given && int_keys(p->key_expr);
		if (ok)
		{
			*ord = o;
			*keys = p->key_expr;
		}
	}
	sift_agg_scope_close(p);
	return ok;
}

bool
sift_agg_scope_route_key(const SiftScopeOps *scope, PlannerInfo *root, RelOptInfo *fact, RelOptInfo *pairs, IndexOptInfo *ix, AttrNumber fact_att,
						 AttrNumber pairs_att, int *ord, Expr **keys, Oid *summary)
{
	ScopePlan p = {.scope = scope,.root = root,.fact = fact,.pairs = pairs,.index = ix,.route = true};

	if (!sift_agg_scope || fact->reloptkind != RELOPT_BASEREL || !sift_agg_plain_table(planner_rt_fetch(fact->relid, root)) || !sift_agg_scope_pairs_ok(&p))
		return false;
	if (sift_agg_scope_index_usable(&p, ix) && route_matches(&p, fact_att, pairs_att, ord, keys))
	{
		if (summary != NULL)
			*summary = InvalidOid;
		return true;
	}
	if (summary != NULL)
		foreach_node(IndexOptInfo, candidate, fact->indexlist)
			if (candidate->relam == sift_catalog()->scope_am && sift_agg_scope_candidate(&p, fact, candidate) &&
				p.index == ix && route_matches(&p, fact_att, pairs_att, ord, keys))
			{
				*summary = candidate->indexoid;
				return true;
			}
	return false;
}

static void
scope_refuse(const char *why, bool of_shape) { if (why != NULL) (of_shape ? sift_agg_arm_refused_by_shape : sift_agg_arm_refused_by) ("scope", AGG_REFUSE_SCOPE, why); }

static bool
compile_relation_mode(ScopePlan *p, const ScopePlan *like, GroupPathExtraData *extra, RelOptInfo *out, ScopeMode mode)
{
	RelOptInfo *rel = p->leaf == NULL ? p->fact : p->leaf;
	ScopePlan	base = *p, best = {0}, cand;
	double		best_cost = DBL_MAX;
	bool		found = false;

	base.summary_index = base.index = base.leaf_index = NULL; base.table_opfamily = NULL;
	cand = base;
	if (sift_agg_scope_table_usable(&cand) && compile_on(&cand, like, extra, out, mode))
	{ best = cand; best_cost = sift_agg_scope_candidate_cost(&cand); found = true; }
	else if (cand.why != NULL && p->why == NULL) p->why = cand.why;
	foreach_ptr(IndexOptInfo, ix, rel->indexlist)
	{
		cand = base;
		if (sift_agg_scope_candidate(&cand, rel, ix) && compile_on(&cand, like, extra, out, mode))
		{ const double c = sift_agg_scope_candidate_cost(&cand); if (!found || c < best_cost) { best = cand; best_cost = c; found = true; } }
		else if (cand.why != NULL && p->why == NULL) p->why = cand.why;
	}
	if (found) *p = best;
	return found;
}

static bool
compile_relation(ScopePlan *p, const ScopePlan *like, GroupPathExtraData *extra, RelOptInfo *out, ScopeMode mode)
{
	return mode == SCOPE_EITHER
		? (compile_relation_mode(p, like, extra, out, SCOPE_SUMMARY) || compile_relation_mode(p, like, extra, out, SCOPE_SCAN))
		: compile_relation_mode(p, like, extra, out, mode);
}

bool
sift_agg_scope_compile_summary_rel(ScopePlan *p, GroupPathExtraData *extra, RelOptInfo *out) { return compile_relation(p, NULL, extra, out, SCOPE_SUMMARY); }

static List *
compile_partitions(ScopePlan *p, List *leaves, GroupPathExtraData *extra, RelOptInfo *out, ScopeMode mode)
{
	List	   *parts = NIL;

	foreach_ptr(RelOptInfo, leaf, leaves)
	{
		ScopePlan *part = palloc(sizeof(*part));

		*part = *p;
		part->leaf = leaf;
		if (!compile_relation(part, parts == NIL ? NULL : linitial(parts), extra, out, mode) || !sift_agg_scope_key_count_ok(part, list_length(leaves)))
			return NIL;
		parts = lappend(parts, part);
	}
	return parts;
}

void
sift_agg_scope_upper_paths(const SiftScopeOps *scope, PlannerInfo *root, RelOptInfo *input_rel, RelOptInfo *out, void *extra)
{
	Relids		rels = base_relids(root, input_rel);
	Index		folded;
	AttrNumber	folded_att = InvalidAttrNumber;
	int			a = -1,
				b;
	const char *why = NULL;

	if (!sift_agg_scope || !shape_ok(root) || out->reltarget == NULL || input_rel->cheapest_total_path == NULL)
		return;
	folded = sift_agg_scope_folded_semi(root, rels);
	if (folded == 0)
		folded = sift_agg_scope_cover_semi(root, rels, &folded_att);
	rels = bms_del_member(bms_copy(rels), folded);
	if (list_length(root->join_info_list) > 1 + (folded != 0) || bms_num_members(rels) != 2)
	{
		if (sift_agg_scope_try_periods(scope, root, input_rel, out, extra) || sift_agg_scope_try_dim_compose(scope, root, input_rel, out, extra) ||
			sift_agg_scope_try_key_rels(scope, root, input_rel, out, extra) || sift_agg_scope_try_map_each(scope, root, input_rel, out, extra) ||
			sift_agg_scope_try_deferred_lookup(scope, root, input_rel, out, extra))
			return;
		return scope_refuse(sift_agg_scope_shape_why(root, base_relids(root, input_rel)), true);
	}
	a = bms_next_member(rels, -1);
	b = bms_next_member(rels, a);
	for (int swap = 0; swap < 2; swap++)
	{
		ScopePlan p = {.scope = scope,.root = root,.fact = root->simple_rel_array[swap ? b : a],.pairs = root->simple_rel_array[swap ? a : b],.outer = sift_agg_scope_outer_join(root),
		.folded = folded,.folded_member_att = folded_att};
		const bool partitioned = p.fact != NULL && sift_agg_partitioned_rel_ok(root, p.fact);

		if (p.fact == NULL || p.pairs == NULL || (!partitioned && !sift_agg_scope_fact_ok(root, p.fact)) || !sift_agg_scope_pairs_ok(&p) || !sift_agg_scope_pairs_joined(&p))
			continue;
		if (partitioned)
		{
			List *leaves = sift_agg_live_leaves(root, p.fact);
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

static Plan *
scope_plan_path(PlannerInfo *root, RelOptInfo *rel, CustomPath *best, List *tlist, List *clauses, List *custom_plans)
{
	CustomScan *cs = makeNode(CustomScan);
	List	   *scopes = linitial(best->custom_private);
	const ScopeSpec *spec = sift_agg_scope_spec_unpack(linitial(scopes));

	cs->scan.plan.targetlist = spec->scan ? sift_vn_rewrite_tlist(tlist) : tlist;
	cs->scan.scanrelid = 0;
	cs->flags = best->flags;
	cs->scan.plan.parallel_safe = best->path.parallel_safe;
	cs->custom_plans = custom_plans;
	cs->custom_private = list_concat(list_make1(linitial(best->custom_private)), list_copy_tail(best->custom_private, 4));
	cs->custom_scan_tlist = lsecond(best->custom_private);
	cs->scan.plan.qual = (List *) (spec->scan ? sift_vn_rewrite_aggs((Node *) lthird(best->custom_private)) : lthird(best->custom_private));
	cs->custom_exprs = lfourth(best->custom_private);
	cs->methods = spec->scan ? &sift_agg_scope_scan_methods : sift_store_ops_require(spec->relid, spec->is_table)->scope->exec;
	foreach_ptr(List, scope, scopes)
	{
		const List *ints = linitial(scope);
		const Oid	fetch_idx = (Oid) list_nth_int(ints, 32);
		const Oid	summary = (Oid) list_nth_int(ints, 34);

		root->glob->relationOids = lappend_oid(root->glob->relationOids, (Oid) linitial_int(ints));
		if (OidIsValid(summary))
			root->glob->relationOids = lappend_oid(root->glob->relationOids, summary);
		if (OidIsValid(fetch_idx))
			root->glob->relationOids = lappend_oid(root->glob->relationOids, fetch_idx);
	}
	for (int k = 0; k < spec->ntopk_dims; k++)
		if (OidIsValid(spec->topk_dims[k].pk_index))
			root->glob->relationOids = lappend_oid(lappend_oid(root->glob->relationOids, spec->topk_dims[k].pk_index),
												   IndexGetRelation(spec->topk_dims[k].pk_index, false));
	return &cs->scan.plan;
}
