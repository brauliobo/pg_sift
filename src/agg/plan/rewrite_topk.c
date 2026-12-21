/*
 * agg/plan/rewrite_topk.c - top-k, limit, and ordered-prefix plan rewrites
 * split from agg/plan/rewrite.c.
 */
/* check-memory: allow-allocs every node here follows the expressions of one statement, not the rows of the table */
#include "postgres.h"

#include <float.h>

#include "access/stratnum.h"
#include "access/transam.h"
#include "catalog/namespace.h"
#include "catalog/pg_namespace_d.h"
#include "common/int.h"
#include "mb/pg_wchar.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "utils/builtins.h"
#include "utils/fmgroids.h"
#include "utils/lsyscache.h"
#include "optimizer/clauses.h"
#include "optimizer/optimizer.h"
#include "optimizer/paths.h"
#include "optimizer/pathnode.h"
#include "optimizer/restrictinfo.h"
#include "optimizer/tlist.h"
#include "parser/parsetree.h"

#include "agg/expr/num.h"
#include "agg/expr/pg.h"
#include "agg/group/topk.h"
#include "agg/plan/ast.h"
#include "agg/plan/rewrite.h"
#include "agg/safety.h"
#include "agg/settings.h"
#include "agg/topn/rows.h"
#include "agg/topn/topn.h"
#include "agg/datum.h"
#include "agg/jsonpath.h"
#include "core/compat.h"

static uint32
limit_plus_offset(const Query *q, int64 max_k, bool with_ties)
{
	int64		limit,
				offset = 0,
				sum;

	if (q->distinctClause != NIL || q->hasTargetSRFs || (!with_ties && q->limitOption != LIMIT_OPTION_COUNT) || q->limitCount == NULL || !IsA(q->limitCount, Const))
		return 0;
	if (((const Const *) q->limitCount)->constisnull)
		return 0;
	limit = DatumGetInt64(((const Const *) q->limitCount)->constvalue);
	if (q->limitOffset != NULL)
	{
		if (!IsA(q->limitOffset, Const) || ((const Const *) q->limitOffset)->constisnull)
			return 0;
		offset = DatumGetInt64(((const Const *) q->limitOffset)->constvalue);
	}
	return limit < 1 || offset < 0 || pg_add_s64_overflow(limit, offset, &sum) || sum > max_k ? 0 : (uint32) sum;
}

/* the K of the query: ORDER BY and LIMIT + OFFSET of constants */
uint32
sift_agg_topk_of(const Query *q)
{
	if (q->sortClause == NIL || q->hasWindowFuncs)
		return 0;
	const uint32 k = limit_plus_offset(q, (uint32) sift_limit(agg_topk_k, SIFT_TOPK_MAX_K), false);

	return k == 0 && sift_agg_rows_count_of(q) != NIL ? SIFT_AGG_PARAM_ROWS : k;
}

/* a part of a LIMIT or OFFSET that no execution of the plan can give: a column, a sub-select or an executor parameter */
static bool
not_given(Node *n, void *context)
{
	if (n == NULL)
		return false;
	if (IsA(n, Param))
		return ((const Param *) n)->paramkind != PARAM_EXTERN;
	return IsA(n, Var) || IsA(n, SubLink) || IsA(n, SubPlan) || expression_tree_walker(n, not_given, context);
}

/* a count the execution gives: absent, a constant, or an expression of external parameters with no volatile function */
static bool
given_count(Node *n)
{
	return n == NULL || IsA(n, Const) || (!not_given(n, NULL) && !contain_volatile_functions(n));
}

List *
sift_agg_rows_count_of(const Query *q)
{
	if (q->sortClause == NIL || q->distinctClause != NIL || q->hasTargetSRFs || q->limitOption != LIMIT_OPTION_COUNT || q->limitCount == NULL ||
		!agg_node_has_extern_param((Node *) list_make2(q->limitCount, q->limitOffset)) || !given_count(q->limitCount) || !given_count(q->limitOffset))
		return NIL;
	return list_make2(q->limitCount, q->limitOffset);
}

/*
 * The row heap sizes itself at execution and spills to a bounded sort when it reaches work_mem.
 */
uint32
sift_agg_rows_k_of(const Query *q)
{
	const uint32 k = q->sortClause == NIL ? 0 : limit_plus_offset(q, SIFT_AGG_ROWS_ALL - 1, true);

	return k == 0 && sift_agg_rows_count_of(q) != NIL ? SIFT_AGG_PARAM_ROWS : k;
}

uint32
sift_agg_limit_of(Query *q)
{
	if (q->sortClause != NIL || q->hasWindowFuncs || q->groupClause == NIL || q->groupingSets != NIL || q->havingQual != NULL || q->hasDistinctOn || q->setOperations != NULL || q->rowMarks != NIL ||
		agg_query_aggs_may_raise(q))
		return 0;
	return limit_plus_offset(q, (uint32) sift_limit(agg_lock_k, SIFT_LOCK_MAX_K), false);
}

/* the expression a COLLATE clause sorts in another collation (the sort item keeps the clause's collation), or e itself */
static const Expr *
collated(const Expr *e)
{
	const Expr *arg = IsA(e, CollateExpr) ? ((const CollateExpr *) e)->arg : IsA(e, RelabelType) ? ((const RelabelType *) e)->arg : NULL;

	return arg != NULL && exprType((const Node *) arg) == exprType((const Node *) e) ? arg : e;
}

/* the sort columns of clauses as positions of the scan tuple; false when one is not a key or an aggregate the node makes */
static bool
order_items(const Query *q, const List *clauses, const List *scan_tlist, SiftAggSpec *s)
{
	if (list_length(clauses) > sift_limit(agg_topk_items, SIFT_AGG_MAX_TOPK_ITEMS))
		return false;
	foreach_node(SortGroupClause, sgc, clauses)
	{
		const Expr *e = (const Expr *) get_sortgroupclause_expr(sgc, q->targetList);
		int			pos = 0;
		bool		found = false;

		foreach_node(TargetEntry, te, scan_tlist)
		{
			found = equal(te->expr, collated(e));
			if (found)
				break;
			pos++;
		}
		if (!found || !OidIsValid(sgc->sortop) || (pos < s->nkeys && sift_agg_key_generic(s, &s->key[pos])))
			return false;
		s->topk_item[s->ntopk++] = (SiftAggTopKItem) {.pos = pos,.sortop = sgc->sortop,.collid = exprCollation((const Node *) e),.nulls_first = sgc->nulls_first};
	}
	return true;
}

bool
sift_agg_topk_items(const Query *q, const List *scan_tlist, SiftAggSpec *s)
{
	return order_items(q, q->sortClause, scan_tlist, s);
}

/* the path of the same node that gives the best k groups of path in the order of clauses (pathkeys), at extra over its cost; NULL: the node cannot give them so */
static Path *
ordered_group_path(PlannerInfo *root, Path *path, RelOptInfo *out, PathTarget *target, uint32 k, const List *clauses, List *pathkeys, Cost extra)
{
	const CustomPath *cp = (const CustomPath *) path;
	SiftAggSpec *s;
	CustomPath *top;

	if (!IsA(path, CustomPath) || cp->methods != sift_agg_group_methods() || !equal(path->pathtarget->exprs, target->exprs))
		return NULL;
	s = sift_agg_spec_unpack(linitial(cp->custom_private), NULL);
	top = NULL;
	if (s->nsets == 0 && s->topk == 0 && s->nord == 0 && s->nparts == 0 && !path->parallel_aware &&
		sift_agg_spec_path_avgs(s) == 0 && !sift_agg_has_numeric_paths(s) &&
		order_items(root->parse, clauses, lsecond(cp->custom_private), s))
	{
		s->topk = k;
		s->topk_count = sift_agg_rows_count_of(root->parse);
		s->having = lthird(cp->custom_private) != NIL;
		top = sift_agg_copy_custom_path(cp);
		top->path.parent = out;
		top->path.pathtarget = target;
		top->path.pathkeys = pathkeys;
		top->path.rows = Min(clamp_row_est(path->rows), (double) k);
		top->path.total_cost = path->total_cost + extra;
		top->custom_private = list_make3(sift_agg_spec_pack(s), lsecond(cp->custom_private), lthird(cp->custom_private));
	}
	sift_agg_spec_free(s);
	return top != NULL ? &top->path : NULL;
}

void
sift_agg_topk_paths(PlannerInfo *root, RelOptInfo *input_rel, RelOptInfo *output_rel)
{
	const uint32 k = sift_agg_topk_of(root->parse);
	PathTarget *target = root->upper_targets[UPPERREL_ORDERED];
	Cost		cheapest_custom = DBL_MAX;

	if (k == 0 || target == NULL || input_rel->reloptkind != RELOPT_UPPER_REL) return;
	if (sift_agg_force)
		foreach_ptr(Path, path, input_rel->pathlist)
			if (IsA(path, CustomPath) && path->total_cost < cheapest_custom)
				cheapest_custom = path->total_cost;
	foreach_ptr(Path, path, input_rel->pathlist)
	{
		if (sift_agg_force && IsA(path, CustomPath) && path->total_cost > cheapest_custom * 1.01)
			continue;
		Path	   *top = ordered_group_path(root, path, output_rel, target, k, root->parse->sortClause, root->sort_pathkeys, sift_agg_forced(0.0001 * path->rows));

		if (top != NULL)
			add_path(output_rel, top);
	}
}

/* the pathkey is on a column the sub-select rti gives as a constant: the member of its class for rti is one, or a Var of rti whose target entry is one */
static bool
constant_for(const RelOptInfo *rel, PathKey *pk, Index rti)
{
	EquivalenceMemberIterator it;
	EquivalenceMember *em;

	setup_eclass_member_iterator(&it, pk->pk_eclass, bms_make_singleton(rti));
	while ((em = eclass_member_iterator_next(&it)) != NULL)
	{
		const Node *x = sift_strip_relabel((Node *) em->em_expr);

		if (IsA(x, Const) && bms_is_member(rti, em->em_relids))
			return true;
		if (IsA(x, Var) && ((const Var *) x)->varno == rti && ((const Var *) x)->varlevelsup == 0 && ((const Var *) x)->varattno > 0 &&
			((const Var *) x)->varattno <= list_length(rel->subroot->parse->targetList) &&
			IsA(sift_strip_relabel((Node *) list_nth_node(TargetEntry, rel->subroot->parse->targetList, ((const Var *) x)->varattno - 1)->expr), Const))
			return true;
	}
	return false;
}

/* the longest prefix of the query's pathkeys a scan of the sub-select ordered by pathkeys gives: its own, and between them those on columns it gives as constants */
static int
ordered_prefix(PlannerInfo *root, const RelOptInfo *rel, Index rti, const List *pathkeys)
{
	int			n = 0, own = 0;

	foreach_node(PathKey, pk, root->query_pathkeys)
	{
		if (own < list_length(pathkeys) && list_nth(pathkeys, own) == pk)
			own++;
		else if (!constant_for(rel, pk, rti))
			break;
		n++;
	}
	return own == list_length(pathkeys) ? n : 0;
}

void
sift_agg_subquery_ordered(PlannerInfo *root, RelOptInfo *rel, Index rti)
{
	List	   *more = NIL;

	if (root->query_pathkeys == NIL || rel->subroot == NULL)
		return;
	foreach_ptr(Path, p, rel->pathlist)
	{
		const Path *sub = IsA(p, SubqueryScanPath) ? ((const SubqueryScanPath *) p)->subpath : NULL;
		int			n;
		SubqueryScanPath *np;

		if (sub != NULL && IsA(sub, ProjectionPath))
			sub = ((const ProjectionPath *) sub)->subpath;
		if (sub == NULL || !IsA(sub, CustomPath) || ((const CustomPath *) sub)->methods != sift_agg_group_methods() || p->pathkeys == NIL ||
			(n = ordered_prefix(root, rel, rti, p->pathkeys)) <= list_length(p->pathkeys))
			continue;
		np = makeNode(SubqueryScanPath);
		*np = *(const SubqueryScanPath *) p;
		np->path.pathkeys = list_copy_head(root->query_pathkeys, n);
		more = lappend(more, np);
	}
	foreach_ptr(Path, p, more)
		add_path(rel, p);
}
