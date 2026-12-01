/*
 * agg/plan/cte.c - a CTE that several readers share, or that the statement writes MATERIALIZED, planned inline when that puts the readers in the aggregate scan: PostgreSQL keeps such a
 * CTE as one shared copy (a CTE Scan), which no scan of the index reads. The statement is planned both ways and the inline plan stays when it runs the scan and costs less. An IN
 * sub-select of the inlined body that aggregates and reads nothing of the query around it would run once per copy: it becomes a MATERIALIZED CTE of the same WITH, computed once;
 * one that restates the condition the CTE it reads keeps its rows by drops it (agg/plan/lineage.h).
 */
#include "postgres.h"

#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/clauses.h"
#include "optimizer/planner.h"
#include "rewrite/rewriteManip.h"
#include "utils/memutils.h"

#include "agg/plan_id.h"
#include "agg/agg.h"
#include "agg/plan/cte_read.h"
#include "agg/plan/flat_rewrite.h"
#include "agg/plan/key_push.h"
#include "agg/plan/lateral_union.h"
#include "agg/plan/lineage.h"
#include "agg/plan/union_partial.h"
#include "agg/order/order.h"
#include "agg/refuse.h"
#include "agg/safety.h"
#include "agg/scope/scope.h"
#include "agg/settings.h"
#include "col/am.h"
#include "core/catalog.h"
#include "core/compat.h"
#include "core/memtrack.h"
#include "core/sql/sql.h"

static planner_hook_type prev_planner_hook;

/* PostgreSQL's fuzz factor of path costs (STD_FUZZ_FACTOR, optimizer/util/pathnode.c): its planner takes plans this close as costing the same */
#define CTE_COST_FUZZ	1.01

/* does the relation hold the rows of an aggregate scan: a sift_table, or a table with a sift_col index */
static bool
scannable_rel(Oid relid)
{
	Relation	rel;
	bool		found = false;

	if (sift_relid_is_sift_table(relid))
		return true;
	rel = RelationIdGetRelation(relid);
	if (!RelationIsValid(rel))
		return false;
	if (rel->rd_rel->relhasindex)
		foreach_oid(ix, RelationGetIndexList(rel))
			found |= sift_relid_relam(ix) == sift_catalog()->col_am;
	RelationClose(rel);
	return found;
}

static bool reads_scannable_walker(Node *n, List **outer);

/* the body of the CTE an entry of the innermost query of outer (the queries around it, innermost last) names reads such a table: walked below the query of its WITH */
static bool
cte_reads_scannable(const RangeTblEntry *rte, List *outer)
{
	const int	at = list_length(outer) - 1 - (int) rte->ctelevelsup;
	List	   *with;

	if (at < 0)
		return false;
	with = list_copy_head(outer, at + 1);
	foreach_node(CommonTableExpr, cte, ((Query *) list_nth(outer, at))->cteList)
		if (strcmp(cte->ctename, rte->ctename) == 0)
			return !cte->cterecursive && reads_scannable_walker(cte->ctequery, &with);
	return false;
}

/* does the tree read a table an aggregate scan reads, directly or through a CTE it names; outer: the queries around n, innermost last */
static bool
reads_scannable_walker(Node *n, List **outer)
{
	bool		found;

	if (n == NULL)
		return false;
	if (IsA(n, Query))
	{
		*outer = lappend(*outer, n);
		found = query_tree_walker((Query *) n, reads_scannable_walker, outer, QTW_EXAMINE_RTES_BEFORE);
		*outer = list_delete_last(*outer);
		return found;
	}
	if (IsA(n, RangeTblEntry) && ((RangeTblEntry *) n)->rtekind == RTE_CTE)
		return cte_reads_scannable((RangeTblEntry *) n, *outer);
	if (IsA(n, RangeTblEntry))
		return ((RangeTblEntry *) n)->rtekind == RTE_RELATION && scannable_rel(((RangeTblEntry *) n)->relid);
	return expression_tree_walker(n, reads_scannable_walker, outer);
}

static bool
reads_scannable(Node *n, const Query *with)
{
	List	   *outer = with != NULL ? list_make1((Query *) with) : NIL;

	return reads_scannable_walker(n, &outer);
}

/*
 * a CTE that PostgreSQL keeps as a shared copy, over a table an aggregate scan reads, that locks no row and whose inline plan raises what the copy raises (agg/plan/cte_read.h);
 * PostgreSQL itself refuses to inline the volatile, writing and self-referencing ones
 */
static bool
shared_cte(const CommonTableExpr *cte, const Query *owner, Query *top)
{
	const Query *body = castNode(Query, cte->ctequery);

	return !cte->cterecursive && cte->ctematerialized != CTEMaterializeNever && (cte->cterefcount > 1 || cte->ctematerialized == CTEMaterializeAlways) &&
		body->commandType == CMD_SELECT && body->rowMarks == NIL && reads_scannable(cte->ctequery, owner) &&
		(sift_cte_readers_raise_alike(top, owner, cte, SIFT_CTE_READERS_TAKE) || sift_cte_readers_raise_alike(top, owner, cte, SIFT_CTE_READERS_EVALUATE));
}

/* does a node of the sub-select read a level above it (depth is how far the walk went below the sub-select) */
static bool
outer_ref_walker(Node *n, int *depth)
{
	bool		r;

	if (n == NULL)
		return false;
	if (IsA(n, Var) && ((Var *) n)->varlevelsup > *depth)
		return true;
	if (IsA(n, PlaceHolderVar) && ((PlaceHolderVar *) n)->phlevelsup > *depth)
		return true;
	if (IsA(n, Aggref) && ((Aggref *) n)->agglevelsup > *depth)
		return true;
	if (IsA(n, GroupingFunc) && ((GroupingFunc *) n)->agglevelsup > *depth)
		return true;
	if (IsA(n, RangeTblEntry))
		return ((RangeTblEntry *) n)->rtekind == RTE_CTE && ((RangeTblEntry *) n)->ctelevelsup == *depth + 1;
	if (!IsA(n, Query))
		return expression_tree_walker(n, outer_ref_walker, depth);
	(*depth)++;
	r = query_tree_walker((Query *) n, outer_ref_walker, depth, QTW_EXAMINE_RTES_BEFORE);
	(*depth)--;
	return r;
}

/*
 * an IN sub-select worth computing once: it aggregates, or reads a CTE alone once the scope it restated is dropped (a key list each copy would plan again), and reads nothing of
 * the body it is in (CTEs of the WITH around the body are read where they are)
 */
static bool
hoistable(const SubLink *sl, bool restated)
{
	Query	   *sub = castNode(Query, sl->subselect);
	int			depth = -1;

	return sl->subLinkType == ANY_SUBLINK && (restated || sub->hasAggs || sub->groupClause != NIL) && sub->cteList == NIL && !outer_ref_walker((Node *) sub, &depth);
}

/* the CTE of the WITH that computes the sub-select, and the sub-select that reads it in its place (the body the sub-link is in is one level below the WITH) */
static CommonTableExpr *
hoist(SubLink *sl, int n)
{
	CommonTableExpr *cte = makeNode(CommonTableExpr);
	Query	   *sub = castNode(Query, sl->subselect);
	Query	   *reader = makeNode(Query);
	RangeTblEntry *rte = makeNode(RangeTblEntry);
	RangeTblRef *rtr = makeNode(RangeTblRef);

	IncrementVarSublevelsUp((Node *) sub, -1, 1);
	cte->ctename = psprintf("sift_hoisted_%d", n);
	cte->ctematerialized = CTEMaterializeAlways;
	cte->ctequery = (Node *) sub;
	cte->cterefcount = 1;
	rte->rtekind = RTE_CTE;
	rte->ctename = cte->ctename;
	rte->ctelevelsup = 2;
	rte->inFromCl = true;
	rte->eref = makeAlias(cte->ctename, NIL);
	foreach_node(TargetEntry, tle, sub->targetList)
	{
		Oid			type = exprType((Node *) tle->expr);
		int32		typmod = exprTypmod((Node *) tle->expr);
		Oid			coll = exprCollation((Node *) tle->expr);
		char	   *name = tle->resname ? tle->resname : psprintf("c%d", tle->resno);

		if (tle->resjunk)
			continue;
		cte->ctecolnames = lappend(cte->ctecolnames, makeString(name));
		cte->ctecoltypes = lappend_oid(cte->ctecoltypes, type);
		cte->ctecoltypmods = lappend_int(cte->ctecoltypmods, typmod);
		cte->ctecolcollations = lappend_oid(cte->ctecolcollations, coll);
		reader->targetList = lappend(reader->targetList, makeTargetEntry((Expr *) makeVar(1, list_length(reader->targetList) + 1, type, typmod, coll, 0),
																		 list_length(reader->targetList) + 1, name, false));
	}
	rte->eref->colnames = cte->ctecolnames;
	rte->coltypes = cte->ctecoltypes;
	rte->coltypmods = cte->ctecoltypmods;
	rte->colcollations = cte->ctecolcollations;
	rtr->rtindex = 1;
	reader->commandType = CMD_SELECT;
	reader->querySource = QSRC_ORIGINAL;
	reader->canSetTag = true;
	reader->rtable = list_make1(rte);
	reader->jointree = makeFromExpr(list_make1(rtr), NULL);
	sl->subselect = (Node *) reader;
	return cte;
}

typedef struct CteWalk
{
	Query	   *top;			/* the statement walked */
	bool		mark;			/* write the shared CTEs NOT MATERIALIZED and hoist their IN sub-selects, or only count them */
	int			found;
	int			hoisted;
} CteWalk;

static bool cte_walker(Node *n, CteWalk *w);

/* the shared CTEs of one WITH, each after the CTEs hoisted out of its body */
static void
mark_ctes(Query *q, CteWalk *w)
{
	List	   *ctes = NIL;

	foreach_node(CommonTableExpr, cte, q->cteList)
	{
		Query	   *body = castNode(Query, cte->ctequery);

		const bool	shared = shared_cte(cte, q, w->top);

		if (shared)
			w->found++;
		if (shared && w->mark)
		{
			cte->ctematerialized = CTEMaterializeNever;
			foreach_ptr(Node, qual, make_ands_implicit((Expr *) body->jointree->quals))
				if (IsA(qual, SubLink) && hoistable((SubLink *) qual, body->cteList == NIL && sift_agg_cte_drop_restated((SubLink *) qual, ctes)))
					ctes = lappend(ctes, hoist((SubLink *) qual, ++w->hoisted));
		}
		ctes = lappend(ctes, cte);
	}
	if (w->mark)
		q->cteList = ctes;
}

static bool
cte_walker(Node *n, CteWalk *w)
{
	if (n == NULL)
		return false;
	if (!IsA(n, Query))
		return expression_tree_walker(n, cte_walker, w);
	mark_ctes((Query *) n, w);
	return query_tree_walker((Query *) n, cte_walker, w, 0);
}

static bool
agg_scan_in(const Plan *p)
{
	if (p == NULL)
		return false;
	if (IsA(p, CustomScan) && sift_is_agg_family_scan((const CustomScan *) p))
		return true;
	if (IsA(p, CustomScan))
		foreach_ptr(Plan, c, ((const CustomScan *) p)->custom_plans)
			if (agg_scan_in(c))
				return true;
	if (IsA(p, Append))
		foreach_ptr(Plan, c, ((const Append *) p)->appendplans)
			if (agg_scan_in(c))
				return true;
	if (IsA(p, MergeAppend))
		foreach_ptr(Plan, c, ((const MergeAppend *) p)->mergeplans)
			if (agg_scan_in(c))
				return true;
	if (IsA(p, SubqueryScan) && agg_scan_in(((const SubqueryScan *) p)->subplan))
		return true;
	return agg_scan_in(p->lefttree) || agg_scan_in(p->righttree);
}

/* does the statement run an aggregate scan, in its plan or in a subplan (a CTE, an InitPlan) */
static bool
runs_agg_scan(const PlannedStmt *stmt)
{
	if (agg_scan_in(stmt->planTree))
		return true;
	foreach_ptr(Plan, sp, stmt->subplans)
		if (agg_scan_in(sp))
			return true;
	return false;
}

/* a ranks with or before b as PostgreSQL ranks paths: fewer nodes an enable_ setting disabled, then a cost no higher within CTE_COST_FUZZ */
static bool
no_costlier(const Plan *a, const Plan *b)
{
	double		ca,
				cb;
	const int	da = sift_plan_disabled(a, &ca),
				db = sift_plan_disabled(b, &cb);

	return da != db ? da < db : ca <= cb * CTE_COST_FUZZ;
}

static PlannedStmt *
plan_query(SIFT_PLANNER_PARAMS)
{
	return prev_planner_hook ? prev_planner_hook(SIFT_PLANNER_ARGS(parse)) : standard_planner(SIFT_PLANNER_ARGS(parse));
}

/*
 * The statement with its unread laterals dropped and its json_build_object calls on sift.json_build_object planned, or, when it has shared CTEs or the rewrites of flat_rewrite.c, factor.c, lateral_union.c, union_partial.c or
 * of agg/scope/rewrite.c apply, the plan with the CTEs inline and the rewrites made if that one runs the aggregate scan (a scope read, for the rewrites of a scope alone), and costs no more
 * (within CTE_COST_FUZZ) unless it only moved HAVING conditions to WHERE; grouped sub-selects with pushed keys can use
 * the cheaper plan with or without the scan. The losing plan is freed with its context.
 */
static PlannedStmt *
plan_statement(SIFT_PLANNER_PARAMS)
{
	CteWalk		w = {.top = parse};
	MemoryContext caller = CurrentMemoryContext;
	MemoryContext cx;
	Query	   *alt;
	PlannedStmt *plain,
			   *rewritten;
	bool		priced,
				scoped,
				keyed,
				rows;

	if (!sift_enable_agg || !reads_scannable((Node *) parse, NULL))
		return plan_query(SIFT_PLANNER_ARGS(parse));
	if (parse->commandType == CMD_SELECT)
		sift_agg_drop_unused_laterals(parse);
	if (parse->commandType == CMD_SELECT && sift_json_build_object_calls(parse))
		sift_json_build_object_swap(parse);
	cte_walker((Node *) parse, &w);
	priced = w.found > 0 || sift_agg_flat_decorrelate(parse, false) || sift_agg_lateral_union(parse, false) || sift_agg_invert_parents(parse, false) ||
		sift_agg_inline_mappings(parse, false) || sift_agg_place_dimension_unnests(parse, false) || sift_agg_window_cut(parse, false) || sift_agg_first_value_distinct(parse, false) ||
		sift_agg_factor_constants(parse, false) || sift_agg_union_partials(parse, false);
	scoped = !priced && sift_agg_scope && sift_agg_scope_rewrite(parse, false);
	keyed = sift_agg_key_push(parse, false);
	priced |= scoped | keyed;
	rows = sift_agg_having_to_where(parse, false) | sift_agg_inline_laterals(parse, false);
	if (!priced && !rows)
		return plan_query(SIFT_PLANNER_ARGS(parse));
	alt = copyObject(parse);
	w.mark = true;
	w.top = alt;
	cte_walker((Node *) alt, &w);
	sift_agg_having_to_where(alt, true);
	sift_agg_inline_laterals(alt, true);
	sift_agg_inline_mappings(alt, true);
	sift_agg_place_dimension_unnests(alt, true);
	sift_agg_flat_decorrelate(alt, true);
	sift_agg_invert_parents(alt, true);
	sift_agg_factor_constants(alt, true);
	sift_agg_lateral_union(alt, true);
	sift_agg_union_partials(alt, true);
	sift_agg_window_cut(alt, true);
	sift_agg_first_value_distinct(alt, true);
	sift_agg_key_push(alt, true);
	if (sift_agg_scope)
		sift_agg_scope_rewrite(alt, true);
	plain = plan_query(SIFT_PLANNER_ARGS(parse));
	cx = sift_mem_allocset_create(caller, "sift rewritten plan");
	MemoryContextSwitchTo(cx);
	rewritten = plan_query(SIFT_PLANNER_ARGS(alt));
	MemoryContextSwitchTo(caller);
	if (runs_agg_scan(rewritten) ? (!scoped || sift_agg_scope_planned(rewritten)) && (!priced || sift_agg_force || no_costlier(rewritten->planTree, plain->planTree)) :
		keyed && !sift_agg_force && !no_costlier(plain->planTree, rewritten->planTree))
		return rewritten;
	MemoryContextDelete(cx);
	return plain;
}

/* a planning validates the statistics of each column index once, and reads its directory only when it changed (sift_col_plan_begin) */
static PlannedStmt *
agg_planner(SIFT_PLANNER_PARAMS)
{
	const bool	col_plan = sift_col_plan_begin();
	PlannedStmt *stmt;

	PG_TRY();
	{
		if (col_plan)
			agg_refusals_begin();
		stmt = plan_statement(SIFT_PLANNER_ARGS(parse));
		if (runs_agg_scan(stmt))
			sift_agg_rank_sorts(stmt);
		if (col_plan)
			agg_explain_planned(stmt);
	}
	PG_FINALLY();
	{
		sift_col_plan_end(col_plan);
	}
	PG_END_TRY();
	return stmt;
}

void
sift_agg_cte_init(void)
{
	prev_planner_hook = planner_hook;
	planner_hook = agg_planner;
}
