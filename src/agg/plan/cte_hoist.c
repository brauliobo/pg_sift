/*
 * agg/plan/cte_hoist.c - hoisting of uncorrelated aggregate/window ANY_SUBLINKs and safe dependency checks for shared CTE inlining (agg/plan/cte_hoist.h).
 */
#include "postgres.h"

#include "miscadmin.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/clauses.h"
#include "optimizer/optimizer.h"
#include "parser/parsetree.h"
#include "rewrite/rewriteManip.h"

#include "agg/agg.h"
#include "agg/plan/ast.h"
#include "agg/plan/cte_hoist.h"
#include "agg/plan/cte_read.h"
#include "agg/plan/lineage.h"
#include "agg/safety.h"

/* does a node of the sub-select read a level above it (depth is how far the walk went below the sub-select) */
static bool
outer_ref_walker(Node *n, int *depth)
{
	bool		r;

	if (n == NULL)
		return false;
	CHECK_FOR_INTERRUPTS();
	SIFT_SKIP_CONST_LIST(n, false);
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
sift_cte_hoistable(const SubLink *sl, bool restated)
{
	Query	   *sub = castNode(Query, sl->subselect);
	int			depth = -1;

	return sl->subLinkType == ANY_SUBLINK && sub->commandType == CMD_SELECT && sub->rowMarks == NIL &&
		!sub->hasModifyingCTE && sub->cteList == NIL &&
		(restated || query_has_agg_or_window(sub, 6)) &&
		!contain_volatile_functions(sl->subselect) && !outer_ref_walker((Node *) sub, &depth);
}

CommonTableExpr *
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

static bool
hoistable_where_sublink(const Query *owner, const Query *body, Node *qual, const List *safe_queries)
{
	return IsA(qual, SubLink) && sift_cte_hoistable((const SubLink *) qual, false) &&
		!agg_cte_body_expr_may_raise_except(unconstify(Query *, owner), unconstify(Query *, body), ((const SubLink *) qual)->testexpr, safe_queries);
}

static bool
rte_unnullable_in_from(const Node *n, Index rti)
{
	if (n == NULL)
		return false;
	if (IsA(n, RangeTblRef))
		return ((const RangeTblRef *) n)->rtindex == (int) rti;
	if (IsA(n, FromExpr))
	{
		foreach_ptr(Node, item, ((const FromExpr *) n)->fromlist)
			if (rte_unnullable_in_from(item, rti))
				return true;
		return false;
	}
	if (IsA(n, JoinExpr))
	{
		const JoinExpr *j = (const JoinExpr *) n;

		if (j->jointype == JOIN_INNER)
			return rte_unnullable_in_from(j->larg, rti) || rte_unnullable_in_from(j->rarg, rti);
		if (j->jointype == JOIN_LEFT || j->jointype == JOIN_SEMI || j->jointype == JOIN_ANTI)
			return rte_unnullable_in_from(j->larg, rti);
		if (j->jointype == JOIN_RIGHT)
			return rte_unnullable_in_from(j->rarg, rti);
		return false;
	}
	return false;
}

static bool
reader_reads_cte_unnullable(const Query *owner, const Query *reader, const CommonTableExpr *dep)
{
	Index		rti = 0;

	if (reader->jointree == NULL)
		return false;
	foreach_node(RangeTblEntry, rte, reader->rtable)
	{
		rti++;
		if (rte->rtekind == RTE_CTE && !rte->self_reference && rte->ctelevelsup == 1 &&
			strcmp(rte->ctename, dep->ctename) == 0 && rte_unnullable_in_from((const Node *) reader->jointree, rti))
			return true;
	}
	return false;
}

/*
 * True when dep is an inlined CTE of owner whose only raising expressions are hoistable, quiet-testexpr uncorrelated ANY_SUBLINKs in its WHERE,
 * and reader reads dep on a non-nullable side of its FROM tree.
 */
static bool
inlined_hoist_dep(const Query *owner, const Query *reader, const CommonTableExpr *dep, const List *safe_queries, bool *hoist_raises)
{
	const Query *dq = IsA(dep->ctequery, Query) ? (const Query *) dep->ctequery : NULL;
	List	   *keep = NIL;
	bool		has_hoist = false;
	bool		raises = false;
	Query		chk;

	if (dq == NULL || !list_member_ptr(owner->cteList, dep) || !sift_cte_inlined(dep) ||
		!reader_reads_cte_unnullable(owner, reader, dep))
		return false;
	if (dq->commandType != CMD_SELECT || dq->rowMarks != NIL || dq->hasAggs || dq->groupClause != NIL ||
		dq->groupingSets != NIL || dq->havingQual != NULL || dq->limitCount != NULL || dq->limitOffset != NULL ||
		dq->setOperations != NULL || dq->hasWindowFuncs || dq->distinctClause != NIL || dq->cteList != NIL ||
		dq->jointree == NULL)
		return false;
	foreach_ptr(Node, qual, make_ands_implicit((Expr *) dq->jointree->quals))
	{
		if (hoistable_where_sublink(owner, dq, qual, safe_queries))
		{
			has_hoist = true;
			raises |= agg_cte_body_expr_may_raise_except(unconstify(Query *, owner), unconstify(Query *, dq), qual, safe_queries);
		}
		else
			keep = lappend(keep, qual);
	}
	if (!has_hoist)
		return false;
	chk = *dq;
	chk.jointree = makeFromExpr(dq->jointree->fromlist, keep == NIL ? NULL : (Node *) make_ands_explicit(keep));
	if (agg_cte_body_expr_may_raise_except(unconstify(Query *, owner), &chk, (Node *) &chk, safe_queries))
		return false;
	*hoist_raises = raises;
	return true;
}

bool
sift_cte_prepare_safe_queries(const Query *owner, const Query *body, const List *deps, bool raises_below,
							  const List *safe_queries, List **eval_safe, bool *force_where_raises)
{
	List	   *extra = list_copy(safe_queries);
	bool		force = false;

	if (raises_below)
	{
		foreach_ptr(CommonTableExpr, dep, deps)
		{
			bool		hoist_raises = false;

			if (list_member_ptr(safe_queries, dep->ctequery) ||
				!agg_cte_query_may_raise_except(dep->ctequery, safe_queries))
				continue;
			if (!inlined_hoist_dep(owner, body, dep, safe_queries, &hoist_raises))
			{
				list_free(extra);
				return false;
			}
			extra = lappend(extra, dep->ctequery);
			force |= hoist_raises;
		}
	}
	*eval_safe = extra;
	*force_where_raises = force;
	return true;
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

List *
sift_cte_hoist_in_body_and_deps(Query *body, const List *deps, List *ctes, int *hoisted)
{
	if (body->jointree != NULL)
		foreach_ptr(Node, qual, make_ands_implicit((Expr *) body->jointree->quals))
			if (IsA(qual, SubLink) && sift_cte_hoistable((SubLink *) qual, body->cteList == NIL && sift_agg_cte_drop_restated((SubLink *) qual, ctes)))
				ctes = lappend(ctes, sift_cte_hoist((SubLink *) qual, ++(*hoisted)));
	foreach_ptr(CommonTableExpr, dep, deps)
	{
		Query	   *dq = IsA(dep->ctequery, Query) ? (Query *) dep->ctequery : NULL;
		List	   *added = NIL;

		if (dq == NULL || !list_member_ptr(ctes, dep) || !sift_cte_inlined(dep) ||
			dq->cteList != NIL || dq->jointree == NULL)
			continue;
		foreach_ptr(Node, qual, make_ands_implicit((Expr *) dq->jointree->quals))
			if (IsA(qual, SubLink) && sift_cte_hoistable((SubLink *) qual, false))
				added = lappend(added, sift_cte_hoist((SubLink *) qual, ++(*hoisted)));
		ctes = insert_ctes_before(ctes, dep, added);
	}
	return ctes;
}
