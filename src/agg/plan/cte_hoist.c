/*
 * agg/plan/cte_hoist.c - hoisting of uncorrelated aggregate/window ANY_SUBLINKs and safe dependency checks for shared CTE inlining (agg/plan/cte_hoist.h).
 */
#include "postgres.h"

#include "catalog/pg_type_d.h"
#include "miscadmin.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "nodes/plannodes.h"
#include "optimizer/clauses.h"
#include "optimizer/optimizer.h"
#include "parser/parsetree.h"
#include "rewrite/rewriteManip.h"

#include "agg/agg.h"
#include "agg/plan/ast.h"
#include "agg/plan/cte_hoist.h"
#include "agg/plan/cte_read.h"
#include "agg/plan/cte_read_int.h"
#include "agg/plan/lineage.h"
#include "agg/safety.h"

typedef struct HoistScope
{
	const Query *owner;
	const CommonTableExpr *target;
	int			depth;
} HoistScope;

static bool
hoistable_cte_ref(const RangeTblEntry *rte, const HoistScope *scope)
{
	const Index	body_level = scope->depth + 1;

	if (rte->ctelevelsup < body_level)
		return true;
	if (rte->self_reference || rte->ctelevelsup == body_level)
		return false;
	if (rte->ctelevelsup > body_level + 1)
		return true;
	foreach_node(CommonTableExpr, sibling, scope->owner->cteList)
	{
		const Query *query = castNode(Query, sibling->ctequery);

		if (sibling == scope->target)
			break;
		if (strcmp(sibling->ctename, rte->ctename) == 0)
			return !sibling->cterecursive && query->commandType == CMD_SELECT && query->rowMarks == NIL &&
				!query->hasModifyingCTE && !contain_volatile_functions(sibling->ctequery);
	}
	return false;
}

static bool
node_is_outer_ref(const Node *n, int depth)
{
	return (IsA(n, Var) && ((const Var *) n)->varlevelsup > depth) ||
		(IsA(n, PlaceHolderVar) && ((const PlaceHolderVar *) n)->phlevelsup > depth) ||
		(IsA(n, Aggref) && ((const Aggref *) n)->agglevelsup > depth) ||
		(IsA(n, GroupingFunc) && ((const GroupingFunc *) n)->agglevelsup > depth);
}

static bool
outer_ref_walker(Node *n, HoistScope *scope)
{
	const int	depth = scope->depth;

	if (n == NULL)
		return false;
	CHECK_FOR_INTERRUPTS();
	SIFT_SKIP_CONST_LIST(n, false);
	if (node_is_outer_ref(n, depth))
		return true;
	if (IsA(n, RangeTblEntry))
		return ((RangeTblEntry *) n)->rtekind == RTE_CTE && !hoistable_cte_ref((RangeTblEntry *) n, scope);
	return sift_walk_level(n, (tree_walker_callback) outer_ref_walker, scope, &scope->depth, QTW_EXAMINE_RTES_BEFORE);
}

static bool
sublink_has_outer_ref(Node *n, int *depth)
{
	if (n == NULL)
		return false;
	CHECK_FOR_INTERRUPTS();
	SIFT_SKIP_CONST_LIST(n, false);
	if (node_is_outer_ref(n, *depth))
		return true;
	return sift_walk_level(n, (tree_walker_callback) sublink_has_outer_ref, depth, depth, 0);
}

static bool
correlated_agg_sublink_walker(Node *n, void *ctx)
{
	if (n == NULL)
		return false;
	CHECK_FOR_INTERRUPTS();
	SIFT_SKIP_CONST_LIST(n, false);
	if (IsA(n, SubLink))
	{
		const SubLink *sl = (const SubLink *) n;

		if (IsA(sl->subselect, Query) && sift_cte_has_agg_or_window((const Query *) sl->subselect))
		{
			int			depth = -1;

			if (sublink_has_outer_ref(sl->subselect, &depth))
				return true;
		}
		return expression_tree_walker(n, correlated_agg_sublink_walker, ctx);
	}
	if (IsA(n, Query))
		return query_tree_walker((Query *) n, correlated_agg_sublink_walker, ctx,
								 QTW_IGNORE_JOINALIASES | QTW_IGNORE_CTE_SUBQUERIES);
	return expression_tree_walker(n, correlated_agg_sublink_walker, ctx);
}

static bool
query_blocks_cte_inline(const Query *q, bool check_correlated)
{
	return q->limitCount != NULL || q->limitOffset != NULL || q->hasTargetSRFs ||
		contain_volatile_functions((Node *) q) ||
		(check_correlated && correlated_agg_sublink_walker((Node *) unconstify(Query *, q), NULL));
}

bool
sift_cte_needs_materialization(const Query *body, const List *deps, bool shared_multi)
{
	if (query_blocks_cte_inline(body, shared_multi))
		return true;
	if (!shared_multi)
		return false;
	foreach_ptr(CommonTableExpr, dep, deps)
	{
		const Query *dq = IsA(dep->ctequery, Query) ? (const Query *) dep->ctequery : NULL;

		if (dq != NULL && sift_cte_inlined(dep) && query_blocks_cte_inline(dq, true))
			return true;
	}
	return false;
}

static bool query_has_agg_or_window(const Query *q, int depth);

static bool
node_has_agg_or_window(const Node *n, const Query *q, int depth)
{
	if (n == NULL || depth <= 0)
		return false;
	CHECK_FOR_INTERRUPTS();
	if (IsA(n, RangeTblRef))
	{
		const RangeTblEntry *rte = rt_fetch(((const RangeTblRef *) n)->rtindex, q->rtable);

		return rte->rtekind == RTE_SUBQUERY && query_has_agg_or_window(rte->subquery, depth - 1);
	}
	if (IsA(n, FromExpr))
	{
		foreach_ptr(Node, item, ((const FromExpr *) n)->fromlist)
			if (node_has_agg_or_window(item, q, depth))
				return true;
		return false;
	}
	if (IsA(n, JoinExpr))
	{
		const JoinExpr *j = (const JoinExpr *) n;

		return node_has_agg_or_window(j->larg, q, depth) || node_has_agg_or_window(j->rarg, q, depth);
	}
	if (IsA(n, SetOperationStmt))
	{
		const SetOperationStmt *s = (const SetOperationStmt *) n;

		return node_has_agg_or_window(s->larg, q, depth) || node_has_agg_or_window(s->rarg, q, depth);
	}
	return false;
}

static bool
query_has_agg_or_window(const Query *q, int depth)
{
	if (q == NULL || depth <= 0)
		return false;
	if (q->hasAggs || q->groupClause != NIL || q->hasWindowFuncs)
		return true;
	return q->setOperations != NULL ? node_has_agg_or_window(q->setOperations, q, depth) :
		q->jointree != NULL && node_has_agg_or_window((const Node *) q->jointree, q, depth);
}

bool
sift_cte_has_agg_or_window(const Query *q)
{
	return query_has_agg_or_window(q, 6);
}

bool
sift_cte_hoistable(const SubLink *sl, bool restated, const Query *owner, const CommonTableExpr *target)
{
	Query	   *sub = castNode(Query, sl->subselect);
	HoistScope	scope = {.owner = owner, .target = target, .depth = -1};

	return sl->subLinkType == ANY_SUBLINK && sub->commandType == CMD_SELECT && sub->rowMarks == NIL &&
		!sub->hasModifyingCTE && sub->cteList == NIL &&
		(restated || sift_cte_has_agg_or_window(sub)) &&
		!contain_volatile_functions(sl->subselect) && !outer_ref_walker((Node *) sub, &scope);
}

static CommonTableExpr *
sift_cte_hoist(SubLink *sl, int n)
{
	CommonTableExpr *cte = makeNode(CommonTableExpr);
	Query	   *sub = castNode(Query, sl->subselect);
	RangeTblEntry *rte = makeNode(RangeTblEntry);
	List	   *tlist = NIL;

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
		sift_agg_tlist_add(&tlist, (Expr *) makeVar(1, list_length(tlist) + 1, type, typmod, coll, 0), name, false);
	}
	rte->eref->colnames = cte->ctecolnames;
	rte->coltypes = cte->ctecoltypes;
	rte->coltypmods = cte->ctecoltypmods;
	rte->colcollations = cte->ctecolcollations;
	sl->subselect = (Node *) sift_agg_single_rel_query(rte, NIL, NULL, tlist);
	return cte;
}

typedef struct FindAncestorsCtx
{
	const Query *target;
	List	   *ancestors;
} FindAncestorsCtx;

static bool
find_ancestors_walker(Node *n, FindAncestorsCtx *ctx)
{
	if (n == NULL)
		return false;
	CHECK_FOR_INTERRUPTS();
	SIFT_SKIP_CONST_LIST(n, false);
	if (IsA(n, Query))
	{
		if (n == (const Node *) ctx->target)
		{
			ctx->ancestors = list_make1(n);
			return true;
		}
		if (query_tree_walker((Query *) n, find_ancestors_walker, ctx, QTW_IGNORE_JOINALIASES))
		{
			ctx->ancestors = lappend(ctx->ancestors, n);
			return true;
		}
		return false;
	}
	return expression_tree_walker(n, find_ancestors_walker, ctx);
}

List *
sift_cte_ancestors(const Query *top, const Query *target)
{
	FindAncestorsCtx ctx = {.target = target};

	if (top != NULL && find_ancestors_walker((Node *) unconstify(Query *, top), &ctx))
		return ctx.ancestors;
	return list_make1(unconstify(Query *, target));
}

List *
sift_cte_parents_top_first(const List *ancestors)
{
	List	   *out = NIL;

	for (int i = list_length(ancestors) - 1; i >= 0; i--)
		out = lappend(out, list_nth((List *) ancestors, i));
	return out;
}

static Query *
find_cte_owner(const List *ancestors, const CommonTableExpr *dep, int *dist_out)
{
	int			d = 0;

	foreach_ptr(Query, q, ancestors)
	{
		if (list_member_ptr(q->cteList, dep))
		{
			*dist_out = d;
			return q;
		}
		d++;
	}
	return NULL;
}

static bool
hoistable_where_sublink(const List *parents_top_first, const CommonTableExpr *target,
					   Query *body, Node *qual, const List *safe_queries)
{
	return IsA(qual, SubLink) && sift_cte_hoistable((const SubLink *) qual, false, llast(parents_top_first), target) &&
		!agg_cte_body_expr_may_raise_stack(parents_top_first, body, ((const SubLink *) qual)->testexpr, safe_queries, false);
}

static bool
reader_reads_cte_unnullable(const Query *reader, const CommonTableExpr *dep, int ctelevelsup)
{
	Index		rti = 0;

	if (reader->jointree == NULL)
		return false;
	foreach_node(RangeTblEntry, rte, reader->rtable)
	{
		rti++;
		if (rte->rtekind == RTE_CTE && !rte->self_reference && rte->ctelevelsup == (Index) ctelevelsup &&
			strcmp(rte->ctename, dep->ctename) == 0 && sift_cte_rel_unnullable_in_from((const Node *) reader->jointree, rti))
			return true;
	}
	return false;
}

/* True if mid forwards unnullability of any RTE on its non-nullable FROM side (no filter, limit, agg, or inner-join quals) */
static bool
plain_unnullable_forwarder(const Query *mq)
{
	const Node *n;

	if (mq == NULL || mq->commandType != CMD_SELECT || mq->rowMarks != NIL || mq->hasAggs || mq->groupClause != NIL ||
		mq->groupingSets != NIL || mq->havingQual != NULL || mq->limitCount != NULL || mq->limitOffset != NULL ||
		mq->setOperations != NULL || mq->hasWindowFuncs || mq->distinctClause != NIL || mq->cteList != NIL ||
		mq->jointree == NULL || mq->jointree->quals != NULL || list_length(mq->jointree->fromlist) != 1)
		return false;
	n = linitial(mq->jointree->fromlist);
	while (IsA(n, JoinExpr))
	{
		const JoinExpr *j = (const JoinExpr *) n;

		if (j->jointype == JOIN_LEFT || j->jointype == JOIN_SEMI || j->jointype == JOIN_ANTI)
			n = j->larg;
		else if (j->jointype == JOIN_RIGHT)
			n = j->rarg;
		else
			return false;
	}
	return IsA(n, RangeTblRef);
}

static bool
body_reads_cte_unnullable(const List *ancestors, const Query *body, const CommonTableExpr *dep, const List *deps, int dep_dist)
{
	List	   *reach_q = list_make1(unconstify(Query *, body));
	List	   *reach_dist = list_make1_int(0);
	bool		grew = true;
	bool		ok = false;

	if (reader_reads_cte_unnullable(body, dep, dep_dist + 1))
	{
		list_free(reach_q);
		list_free(reach_dist);
		return true;
	}
	while (grew)
	{
		grew = false;
		foreach_ptr(CommonTableExpr, mid, deps)
		{
			const Query *mq = IsA(mid->ctequery, Query) ? (const Query *) mid->ctequery : NULL;
			int			mid_dist = 0;

			if (mid == dep || !sift_cte_inlined(mid) || !plain_unnullable_forwarder(mq) ||
				list_member_ptr(reach_q, mq) || find_cte_owner(ancestors, mid, &mid_dist) == NULL)
				continue;
			for (int i = 0; i < list_length(reach_q); i++)
			{
				const Query *rq = list_nth_node(Query, reach_q, i);
				const int	rdist = list_nth_int(reach_dist, i);

				if (mid_dist >= rdist && reader_reads_cte_unnullable(rq, mid, mid_dist - rdist + 1))
				{
					reach_q = lappend(reach_q, unconstify(Query *, mq));
					reach_dist = lappend_int(reach_dist, mid_dist);
					grew = true;
					break;
				}
			}
		}
	}
	for (int i = 0; i < list_length(reach_q); i++)
	{
		const Query *rq = list_nth_node(Query, reach_q, i);
		const int	rdist = list_nth_int(reach_dist, i);

		if (dep_dist >= rdist && reader_reads_cte_unnullable(rq, dep, dep_dist - rdist + 1))
		{
			ok = true;
			break;
		}
	}
	list_free(reach_q);
	list_free(reach_dist);
	return ok;
}

/*
 * The dependency runs on a non-nullable path. Treat its raising WHERE as part of the reader proof.
 */
static bool
inlined_where_dep(const List *ancestors, const Query *body, const CommonTableExpr *dep, const List *deps,
				  const List *safe_queries, bool *where_raises)
{
	const Query *dq = IsA(dep->ctequery, Query) ? (const Query *) dep->ctequery : NULL;
	int			dist = 0;
	const Query *dep_owner = find_cte_owner(ancestors, dep, &dist);
	List	   *dep_ancestors;
	List	   *dep_parents;
	Query	   *chk_dq;
	bool		rem_raises;
	FromExpr	from;
	Query		chk;

	if (dq == NULL || dep_owner == NULL || !sift_cte_inlined(dep) ||
		!body_reads_cte_unnullable(ancestors, body, dep, deps, dist))
		return false;
	if (dq->commandType != CMD_SELECT || dq->rowMarks != NIL || dq->hasAggs || dq->groupClause != NIL ||
		dq->groupingSets != NIL || dq->havingQual != NULL || dq->limitCount != NULL || dq->limitOffset != NULL ||
		dq->setOperations != NULL || dq->hasWindowFuncs || dq->hasTargetSRFs || dq->distinctClause != NIL ||
		dq->cteList != NIL || dq->jointree == NULL)
		return false;
	dep_ancestors = list_copy_tail((List *) ancestors, dist);
	dep_parents = sift_cte_parents_top_first(dep_ancestors);
	chk_dq = sift_cte_resolve_values_rtes(unconstify(Query *, dq), dep_ancestors);
	chk = *chk_dq;
	from = *chk.jointree;
	from.quals = NULL;
	chk.jointree = &from;
	rem_raises = agg_cte_body_expr_may_raise_stack(dep_parents, &chk, (Node *) &chk, safe_queries, false);
	if (!rem_raises)
		*where_raises = agg_cte_body_expr_may_raise_stack(dep_parents, chk_dq, chk_dq->jointree->quals, safe_queries, false);
	list_free(dep_parents);
	if (dep_ancestors != ancestors)
		list_free(dep_ancestors);
	return !rem_raises;
}

bool
sift_cte_prepare_safe_queries(const Query *top, const Query *owner, const Query *body, const List *deps,
							  bool raises_below, const List *safe_queries,
							  List **eval_safe, bool *force_where_raises)
{
	List	   *ancestors = sift_cte_ancestors(top, owner);
	List	   *extra = list_copy(safe_queries);
	bool		force = false;

	if (raises_below)
	{
		foreach_ptr(CommonTableExpr, dep, deps)
		{
			bool		where_raises = false;

			if (list_member_ptr(safe_queries, dep->ctequery) ||
				!agg_cte_query_may_raise_except(dep->ctequery, safe_queries))
				continue;
			if (!inlined_where_dep(ancestors, body, dep, deps, safe_queries, &where_raises))
			{
				const Query *dq = IsA(dep->ctequery, Query) ? (const Query *) dep->ctequery : NULL;

				if (dq == NULL || sift_cte_inlined(dep) ||
					!(dq->hasAggs || dq->groupClause != NIL || dq->groupingSets != NIL) ||
					body->hasAggs || body->groupClause != NIL || body->groupingSets != NIL)
				{
					list_free(extra);
					list_free(ancestors);
					return false;
				}
				where_raises = true;
			}
			extra = lappend(extra, dep->ctequery);
			force |= where_raises;
		}
	}
	list_free(ancestors);
	*eval_safe = extra;
	*force_where_raises = force;
	return true;
}

bool
sift_cte_body_only_hoist_where_raises(const List *parents_top_first, const List *ancestors,
									  const CommonTableExpr *target, const List *safe_queries)
{
	Query	   *body = castNode(Query, target->ctequery);
	Query	   *chk_body;
	List	   *keep = NIL;
	Query		chk;
	bool		rem_raises;

	if (body == NULL || body->commandType != CMD_SELECT || body->rowMarks != NIL ||
		body->hasAggs || body->groupClause != NIL || body->groupingSets != NIL ||
		body->havingQual != NULL || body->limitCount != NULL || body->limitOffset != NULL ||
		body->setOperations != NULL || body->hasWindowFuncs || body->distinctClause != NIL ||
		body->jointree == NULL)
		return false;
	chk_body = sift_cte_resolve_values_rtes(body, ancestors);
	foreach_ptr(Node, qual, make_ands_implicit((Expr *) body->jointree->quals))
		if (!hoistable_where_sublink(parents_top_first, target, chk_body, qual, safe_queries))
			keep = lappend(keep, qual);
	chk = *chk_body;
	chk.jointree = makeFromExpr(body->jointree->fromlist, keep == NIL ? NULL : (Node *) make_ands_explicit(keep));
	rem_raises = agg_cte_body_expr_may_raise_stack(parents_top_first, &chk, (Node *) &chk, safe_queries, false);
	list_free(keep);
	return !rem_raises;
}

static List *
insert_ctes_before(List *ctes, const CommonTableExpr *target, List *added)
{
	List	   *out = NIL;

	if (added == NIL)
		return ctes;
	foreach_ptr(CommonTableExpr, c, ctes)
	{
		if (c == target)
			out = list_concat(out, added);
		out = lappend(out, c);
	}
	return out;
}

typedef struct NameUsedCtx
{
	const char *name;
} NameUsedCtx;

static bool
cte_name_used_walker(Node *n, NameUsedCtx *ctx)
{
	if (n == NULL)
		return false;
	CHECK_FOR_INTERRUPTS();
	SIFT_SKIP_CONST_LIST(n, false);
	if (IsA(n, Query))
	{
		const Query *q = (const Query *) n;

		foreach_node(CommonTableExpr, cte, q->cteList)
			if (strcmp(cte->ctename, ctx->name) == 0)
				return true;
		return query_tree_walker((Query *) q, cte_name_used_walker, ctx, QTW_IGNORE_JOINALIASES);
	}
	return expression_tree_walker(n, cte_name_used_walker, ctx);
}

static bool
cte_name_used_in_list(const List *ctes, NameUsedCtx *ctx)
{
	foreach_node(CommonTableExpr, cte, ctes)
		if (strcmp(cte->ctename, ctx->name) == 0 || cte_name_used_walker(cte->ctequery, ctx))
			return true;
	return false;
}

static int
next_hoisted_id(const Query *top, const List *pending, int *hoisted)
{
	for (;;)
	{
		char	   *name = psprintf("sift_hoisted_%d", ++(*hoisted));
		NameUsedCtx ctx = {.name = name};
		const bool	used = cte_name_used_in_list(pending, &ctx) ||
			(top != NULL && cte_name_used_walker((Node *) unconstify(Query *, top), &ctx));

		pfree(name);
		if (!used)
			return *hoisted;
	}
}

void
sift_cte_hoist_in_body_and_deps(Query *top, Query *owner, const CommonTableExpr *target, const List *deps,
								 int *hoisted)
{
	Query	   *body = castNode(Query, target->ctequery);
	List	   *ancestors = sift_cte_ancestors(top, owner);
	List	   *target_hoists = NIL;

	if (body->jointree != NULL)
		foreach_ptr(Node, qual, make_ands_implicit((Expr *) body->jointree->quals))
			if (IsA(qual, SubLink) && sift_cte_hoistable((SubLink *) qual,
													  body->cteList == NIL && sift_agg_cte_drop_restated((SubLink *) qual, owner->cteList),
													  owner, target))
			{
				CommonTableExpr *h = sift_cte_hoist((SubLink *) qual, next_hoisted_id(top, target_hoists, hoisted));

				target_hoists = lappend(target_hoists, h);
			}
	owner->cteList = insert_ctes_before(owner->cteList, target, target_hoists);
	foreach_ptr(CommonTableExpr, dep, deps)
	{
		Query	   *dq = IsA(dep->ctequery, Query) ? (Query *) dep->ctequery : NULL;
		int			dist = 0;
		Query	   *dep_owner = find_cte_owner(ancestors, dep, &dist);
		List	   *added = NIL;

		if (dq == NULL || dep_owner == NULL || !sift_cte_inlined(dep) ||
			dq->cteList != NIL || dq->jointree == NULL)
			continue;
		foreach_ptr(Node, qual, make_ands_implicit((Expr *) dq->jointree->quals))
			if (IsA(qual, SubLink) && sift_cte_hoistable((SubLink *) qual, false, dep_owner, dep))
			{
				CommonTableExpr *h = sift_cte_hoist((SubLink *) qual, next_hoisted_id(top, added, hoisted));

				added = lappend(added, h);
			}
		dep_owner->cteList = insert_ctes_before(dep_owner->cteList, dep, added);
	}
	list_free(ancestors);
}

typedef struct UncondReach
{
	CommonTableExpr *cte;
	const struct UncondReach *via;
} UncondReach;

static const UncondReach *
find_uncond_reach(const List *reach, const CommonTableExpr *cte)
{
	foreach_ptr(UncondReach, entry, reach)
		if (entry->cte == cte)
			return entry;
	return NULL;
}

static List *
add_uncond_reach(List *reach, CommonTableExpr *cte, const UncondReach *via)
{
	UncondReach *entry = palloc(sizeof(*entry));

	*entry = (UncondReach) {.cte = cte,.via = via};
	return lappend(reach, entry);
}

bool
sift_cte_resolve_uncond_reach_ctes(const List *uncond_reach_ctes, const List *mat_edge_ctes,
								   const List *mat_edge_deps, const List *need_uncond_groups, List **barriers)
{
	List	   *reach = NIL;
	bool		grew = true;
	bool		ok = true;

	if (need_uncond_groups == NIL)
		return true;
	foreach_ptr(CommonTableExpr, cte, uncond_reach_ctes)
		reach = add_uncond_reach(reach, cte, NULL);
	while (grew)
	{
		const ListCell *lc_cte,
					   *lc_deps;

		grew = false;
		forboth(lc_cte, mat_edge_ctes, lc_deps, mat_edge_deps)
		{
			CommonTableExpr *cte = lfirst(lc_cte);
			const List *deps = lfirst(lc_deps);

			if (find_uncond_reach(reach, cte) != NULL)
				continue;
			foreach_ptr(CommonTableExpr, d, deps)
			{
				const UncondReach *via = find_uncond_reach(reach, d);

				if (via != NULL)
				{
					reach = add_uncond_reach(reach, cte, via);
					grew = true;
					break;
				}
			}
		}
	}
	foreach_ptr(List, grp, need_uncond_groups)
	{
		const UncondReach *entry = NULL;

		foreach_ptr(CommonTableExpr, cte, grp)
			if ((entry = find_uncond_reach(reach, cte)) != NULL)
				break;
		if (entry == NULL)
		{
			ok = false;
			break;
		}
		for (; entry != NULL; entry = entry->via)
			*barriers = list_append_unique_ptr(*barriers, entry->cte);
	}
	list_free_deep(reach);
	return ok;
}

void
sift_cte_free_list_of_lists(List *lists)
{
	foreach_ptr(List, l, lists)
		list_free(l);
	list_free(lists);
}

void
sift_cte_wrap_rte_offset_zero(RangeTblEntry *rte)
{
	RangeTblEntry *inner;
	Query	   *sub;
	List	   *tlist = NIL;
	ListCell   *lc_name, *lc_type, *lc_mod, *lc_coll;
	int			attno = 1;

	if (rte == NULL || rte->securityQuals != NIL)
		return;
	if (rte->rtekind == RTE_SUBQUERY && rte->subquery != NULL)
	{
		if (rte->subquery->limitOffset == NULL && rte->subquery->limitCount == NULL)
			rte->subquery->limitOffset = (Node *) makeConst(INT8OID, -1, InvalidOid, sizeof(int64), Int64GetDatum(0), false, true);
		return;
	}
	if (rte->rtekind != RTE_CTE || rte->self_reference ||
		list_length(rte->eref->colnames) != list_length(rte->coltypes) ||
		list_length(rte->coltypes) != list_length(rte->coltypmods) ||
		list_length(rte->coltypes) != list_length(rte->colcollations))
		return;
	inner = copyObject(rte);
	inner->ctelevelsup++;
	inner->alias = NULL;
	inner->inFromCl = true;
	forfour(lc_name, rte->eref->colnames, lc_type, rte->coltypes,
			lc_mod, rte->coltypmods, lc_coll, rte->colcollations)
	{
		const char *colname = strVal(lfirst(lc_name));
		Oid			typid = lfirst_oid(lc_type);
		int32		typmod = lfirst_int(lc_mod);
		Oid			collid = lfirst_oid(lc_coll);
		Var		   *v = makeVar(1, attno, typid, typmod, collid, 0);

		sift_agg_tlist_add(&tlist, (Expr *) v, unconstify(char *, colname), false);
		attno++;
	}
	sub = sift_agg_single_rel_query(inner, NIL, NULL, tlist);
	sub->limitOffset = (Node *) makeConst(INT8OID, -1, InvalidOid, sizeof(int64), Int64GetDatum(0), false, true);
	rte->rtekind = RTE_SUBQUERY;
	rte->subquery = sub;
	rte->ctename = NULL;
	rte->ctelevelsup = 0;
	rte->self_reference = false;
	rte->coltypes = NIL;
	rte->coltypmods = NIL;
	rte->colcollations = NIL;
}

#define SIFT_DEFERRED_LOC_BASE	(-100000)

static void
collect_rte_jsonb_srf_exprs(RangeTblEntry *rte, SiftDeferredFence *df)
{
	foreach_node(RangeTblFunction, rtf, rte->functions)
		if (IsA(rtf->funcexpr, FuncExpr) && sift_cte_is_jsonb_srf_oid(((const FuncExpr *) rtf->funcexpr)->funcid))
		{
			FuncExpr   *fe = (FuncExpr *) rtf->funcexpr;

			df->func_exprs = lappend(df->func_exprs, fe);
			df->orig_locs = lappend_int(df->orig_locs, fe->location);
		}
}

static void
collect_lat_sub_jsonb_srf_exprs(Query *sub, SiftDeferredFence *df, int depth)
{
	if (sub == NULL || depth > 4)
		return;
	foreach_node(RangeTblEntry, rte, sub->rtable)
	{
		if (rte->rtekind == RTE_FUNCTION)
			collect_rte_jsonb_srf_exprs(rte, df);
		else if (rte->rtekind == RTE_SUBQUERY && rte->subquery != NULL)
			collect_lat_sub_jsonb_srf_exprs(rte->subquery, df, depth + 1);
	}
}

static void
collect_q_jsonb_srf_exprs(Query *q, SiftDeferredFence *df)
{
	ListCell   *lc;

	foreach(lc, q->rtable)
	{
		RangeTblEntry *rte = lfirst_node(RangeTblEntry, lc);

		if (rte->rtekind == RTE_FUNCTION && rte->lateral)
			collect_rte_jsonb_srf_exprs(rte, df);
		else if (rte->rtekind == RTE_SUBQUERY && rte->subquery != NULL &&
				 (rte->lateral || list_member_ptr(df->fence_rtes, rte)))
			collect_lat_sub_jsonb_srf_exprs(rte->subquery, df, 0);
	}
}

typedef struct CollectDeferredCx
{
	const List *deferred_fence_rtes;
	List	   *seen_queries;
	List	   *fences;
} CollectDeferredCx;

static bool
collect_deferred_walker(Node *n, CollectDeferredCx *cx)
{
	if (n == NULL)
		return false;
	CHECK_FOR_INTERRUPTS();
	SIFT_SKIP_CONST_LIST(n, false);
	if (IsA(n, Query))
	{
		Query	   *q = (Query *) n;
		List	   *f_rtes = NIL;

		if (list_member_ptr(cx->seen_queries, q))
			return false;
		cx->seen_queries = lappend(cx->seen_queries, q);
		foreach_node(RangeTblEntry, rte, q->rtable)
			if (list_member_ptr(cx->deferred_fence_rtes, rte))
				f_rtes = lappend(f_rtes, rte);
		if (f_rtes != NIL)
		{
			SiftDeferredFence *df = palloc0(sizeof(SiftDeferredFence));

			df->fence_rtes = f_rtes;
			collect_q_jsonb_srf_exprs(q, df);
			if (df->func_exprs == NIL)
			{
				foreach_ptr(RangeTblEntry, r, df->fence_rtes)
					sift_cte_wrap_rte_offset_zero(r);
				list_free(df->fence_rtes);
				pfree(df);
			}
			else
				cx->fences = lappend(cx->fences, df);
		}
		return query_tree_walker(q, collect_deferred_walker, cx, QTW_IGNORE_JOINALIASES);
	}
	return expression_tree_walker(n, collect_deferred_walker, cx);
}

List *
sift_cte_collect_deferred_fences(Query *root, const List *deferred_fence_rtes)
{
	CollectDeferredCx cx = {.deferred_fence_rtes = deferred_fence_rtes};

	if (root == NULL || deferred_fence_rtes == NIL)
		return NIL;
	collect_deferred_walker((Node *) root, &cx);
	list_free(cx.seen_queries);
	return cx.fences;
}

void
sift_cte_tag_deferred_fences(const List *fences, const Bitmapset *skip)
{
	ListCell   *lc;

	foreach(lc, fences)
	{
		const int	idx = foreach_current_index(lc);
		const SiftDeferredFence *df = (const SiftDeferredFence *) lfirst(lc);

		if (bms_is_member(idx, skip))
			continue;
		foreach_ptr(FuncExpr, fe, df->func_exprs)
			fe->location = SIFT_DEFERRED_LOC_BASE - idx;
	}
}

void
sift_cte_restore_deferred_fences(const List *fences)
{
	foreach_ptr(SiftDeferredFence, df, fences)
	{
		ListCell   *lc_fe,
				   *lc_loc;

		forboth(lc_fe, df->func_exprs, lc_loc, df->orig_locs)
			((FuncExpr *) lfirst(lc_fe))->location = lfirst_int(lc_loc);
	}
}

bool
sift_cte_join_needs_deferred_fence(const PlannerInfo *root)
{
	foreach_node(RangeTblEntry, rte, root->parse->rtable)
		if (rte->rtekind == RTE_FUNCTION)
			foreach_node(RangeTblFunction, rtf, rte->functions)
				if (IsA(rtf->funcexpr, FuncExpr))
				{
					const FuncExpr *fe = castNode(FuncExpr, rtf->funcexpr);

					if (fe->location <= SIFT_DEFERRED_LOC_BASE && sift_cte_is_jsonb_srf_oid(fe->funcid))
						return true;
				}
	return false;
}

static void
hit_deferred_in_plan(const Plan *p, int n_fences, Bitmapset **hits)
{
	if (p == NULL)
		return;
	if (IsA(p, FunctionScan))
	{
		const FunctionScan *fs = (const FunctionScan *) p;

		if (list_length(fs->functions) == 1)
		{
			const RangeTblFunction *rtf = linitial_node(RangeTblFunction, fs->functions);

			if (IsA(rtf->funcexpr, FuncExpr))
			{
				const FuncExpr *fe = (const FuncExpr *) rtf->funcexpr;
				const int	idx = SIFT_DEFERRED_LOC_BASE - fe->location;

				if (fe->location <= SIFT_DEFERRED_LOC_BASE && idx >= 0 && idx < n_fences &&
					sift_cte_is_jsonb_srf_oid(fe->funcid) &&
					(contain_var_clause((Node *) fs->functions) ||
					 agg_node_has_exec_param((Node *) fs->functions)))
					*hits = bms_add_member(*hits, idx);
			}
		}
	}
	if (IsA(p, CustomScan))
		foreach_ptr(Plan, c, ((const CustomScan *) p)->custom_plans)
			hit_deferred_in_plan(c, n_fences, hits);
	if (IsA(p, Append))
		foreach_ptr(Plan, c, ((const Append *) p)->appendplans)
			hit_deferred_in_plan(c, n_fences, hits);
	if (IsA(p, MergeAppend))
		foreach_ptr(Plan, c, ((const MergeAppend *) p)->mergeplans)
			hit_deferred_in_plan(c, n_fences, hits);
	if (IsA(p, SubqueryScan))
		hit_deferred_in_plan(((const SubqueryScan *) p)->subplan, n_fences, hits);
	hit_deferred_in_plan(p->lefttree, n_fences, hits);
	hit_deferred_in_plan(p->righttree, n_fences, hits);
}

Bitmapset *
sift_cte_hit_deferred_fences(const PlannedStmt *stmt, int n_fences)
{
	Bitmapset  *hits = NULL;

	if (stmt == NULL || n_fences <= 0)
		return NULL;
	hit_deferred_in_plan(stmt->planTree, n_fences, &hits);
	foreach_ptr(Plan, sp, stmt->subplans)
		hit_deferred_in_plan(sp, n_fences, &hits);
	return hits;
}

void
sift_cte_wrap_deferred_fences(const List *fences, const Bitmapset *which)
{
	int			idx = -1;

	while ((idx = bms_next_member(which, idx)) >= 0)
	{
		const SiftDeferredFence *df = list_nth(fences, idx);

		foreach_ptr(RangeTblEntry, rte, df->fence_rtes)
			sift_cte_wrap_rte_offset_zero(rte);
	}
}
