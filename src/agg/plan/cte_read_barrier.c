#include "postgres.h"

#include "access/transam.h"
#include "catalog/catalog.h"
#include "miscadmin.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/clauses.h"
#include "optimizer/optimizer.h"
#include "optimizer/prep.h"
#include "parser/parsetree.h"
#include "utils/array.h"
#include "utils/lsyscache.h"

#include "agg/agg.h"
#include "agg/plan/cte_read.h"
#include "agg/plan/cte_read_int.h"
#include "agg/safety.h"

static List *
barrier_filters(Node *quals)
{
	return quals != NULL && is_andclause((Expr *) quals) ? list_copy(castNode(BoolExpr, quals)->args) :
		make_ands_implicit((Expr *) quals);
}

static bool
barrier_quals_ok(Node *quals)
{
	List	   *seen = NIL;
	bool		ok = true;
	List	   *filters = barrier_filters(quals);

	foreach_ptr(Node, c, filters)
	{
		if (IsA(c, ScalarArrayOpExpr))
		{
			const ScalarArrayOpExpr *sa = (const ScalarArrayOpExpr *) c;
			const Node *lhs = list_length(sa->args) == 2 ? linitial(sa->args) : NULL;
			const Node *rhs = list_length(sa->args) == 2 ? lsecond(sa->args) : NULL;

			while (lhs != NULL && IsA(lhs, RelabelType))
				lhs = (const Node *) ((const RelabelType *) lhs)->arg;
			if (!sa->useOr || sa->opno >= FirstNormalObjectId || agg_node_may_raise(c) ||
				lhs == NULL || !IsA(lhs, Var) || ((const Var *) lhs)->varlevelsup != 0 || ((const Var *) lhs)->varattno <= 0 ||
				rhs == NULL || !IsA(rhs, Const) || ((const Const *) rhs)->constisnull ||
				!OidIsValid(get_base_element_type(((const Const *) rhs)->consttype)) ||
				ArrayGetNItems(ARR_NDIM(DatumGetArrayTypeP(((const Const *) rhs)->constvalue)),
							   ARR_DIMS(DatumGetArrayTypeP(((const Const *) rhs)->constvalue))) <= 0)
			{ ok = false; break; }
			foreach_ptr(Node, prev, seen)
				if (equal(lhs, prev)) { ok = false; break; }
			if (!ok) break;
			seen = lappend(seen, unconstify(Node *, lhs));
		}
		else if (!sift_cte_quals_ec_safe_seen(c, EC_ALLOW_IS_NULL | EC_ALLOW_NON_HASH_OP, &seen))
		{ ok = false; break; }
	}
	list_free(seen);
	list_free(filters);
	return ok;
}

static CommonTableExpr *find_uncond_mat_barrier(const Query *q, Index rti, const List *stack, const Query *owner,
												const char *name, CommonTableExpr *want, int depth, const List *filters);

static CommonTableExpr *
cte_uncond_mat_barrier(CommonTableExpr *cte, Index rti, const List *stack, int rtelevelsup, const Query *owner,
					   const char *name, CommonTableExpr *want, int depth, List *filters)
{
	if (cte == NULL || cte->cterecursive ||
		(stack != NIL && list_nth(stack, rtelevelsup) == owner && strcmp(cte->ctename, name) == 0) ||
		!IsA(cte->ctequery, Query))
		return NULL;
	if (!sift_cte_inlined(cte))
	{
		if (want == NULL)
			return (cte->ctematerialized == CTEMaterializeAlways ||
					(cte->ctematerialized == CTEMaterializeDefault && cte->cterefcount > 1)) ? cte : NULL;
		if (cte == want)
			return cte;
	}
	{
		const Query *cq = castNode(Query, cte->ctequery);
		List	   *sub_stack = lcons(unconstify(Query *, cq), list_copy_tail(stack, rtelevelsup));
		CommonTableExpr *res = find_uncond_mat_barrier(cq, rti, sub_stack, owner, name, want, depth + 1, filters);

		list_free(sub_stack);
		return res;
	}
}

static CommonTableExpr *
from_uncond_mat_barrier(const Query *q, const List *stack, const Node *n, const Query *owner,
						const char *name, CommonTableExpr *want, int depth, List *filters)
{
	check_stack_depth();
	if (n == NULL || depth > 8)
		return NULL;
	if (IsA(n, RangeTblRef))
	{
		const int	rti = ((const RangeTblRef *) n)->rtindex;
		const RangeTblEntry *rte = rti >= 1 && rti <= list_length(q->rtable) ? rt_fetch(rti, q->rtable) : NULL;

		if (rte == NULL || rte->securityQuals != NIL || rte->lateral)
			return NULL;
		if (rte->rtekind == RTE_SUBQUERY && rte->subquery != NULL)
		{
			List	   *sub_stack = lcons(rte->subquery, list_copy(stack));
			CommonTableExpr *res = find_uncond_mat_barrier(rte->subquery, rti, sub_stack, owner, name, want, depth + 1, filters);

			list_free(sub_stack);
			return res;
		}
		if (rte->rtekind == RTE_CTE && !rte->self_reference && rte->ctelevelsup < (Index) list_length(stack))
		{
			const Query *cte_owner = list_nth_node(Query, stack, rte->ctelevelsup);

			foreach_node(CommonTableExpr, c, cte_owner->cteList)
				if (strcmp(c->ctename, rte->ctename) == 0)
					return cte_uncond_mat_barrier(c, rti, stack, rte->ctelevelsup, owner, name, want, depth, filters);
		}
		return NULL;
	}
	if (IsA(n, FromExpr) && list_length(((const FromExpr *) n)->fromlist) == 1)
		return from_uncond_mat_barrier(q, stack, linitial(((const FromExpr *) n)->fromlist), owner, name, want, depth, filters);
	if (IsA(n, JoinExpr))
	{
		const JoinExpr *j = (const JoinExpr *) n;
		CommonTableExpr *lcte;

		if (j->jointype != JOIN_LEFT && j->jointype != JOIN_INNER)
			return NULL;
		if (j->quals != NULL && (agg_node_has_outer_ref(j->quals, 0) || sift_cte_planner_replaces(j->quals, NULL) ||
								 contain_volatile_functions(j->quals) || contain_subplans(j->quals) ||
								 (j->jointype == JOIN_INNER && agg_node_may_raise(j->quals))))
			return NULL;
		lcte = from_uncond_mat_barrier(q, stack, j->larg, owner, name, want, depth + 1, filters);
		if (lcte == NULL)
			return NULL;
		return from_uncond_mat_barrier(q, stack, j->rarg, owner, name, lcte, depth + 1, filters) == lcte ? lcte : NULL;
	}
	return NULL;
}

static CommonTableExpr *
find_uncond_mat_barrier(const Query *q, Index rti, const List *stack, const Query *owner, const char *name,
						CommonTableExpr *want, int depth, const List *inherited)
{
	Node	   *quals;
	List	   *filters;
	CommonTableExpr *barrier = NULL;

	if (q == NULL || depth > 8 || q->commandType != CMD_SELECT || q->limitCount != NULL || q->limitOffset != NULL ||
		q->havingQual != NULL || q->setOperations != NULL || q->rowMarks != NIL || q->hasTargetSRFs ||
		contain_volatile_functions((Node *) q) || q->jointree == NULL || list_length(q->jointree->fromlist) != 1 ||
		(q->hasWindowFuncs && agg_node_may_raise((Node *) q->targetList)))
		return NULL;
	quals = q->jointree->quals;
	if (quals != NULL && (agg_node_has_outer_ref(quals, 0) || agg_node_has_param(quals) ||
						  sift_cte_planner_replaces(quals, NULL) || contain_volatile_functions(quals) ||
						  agg_node_may_raise(quals) || !barrier_quals_ok(quals)))
		return NULL;
	filters = barrier_filters(quals);
	/* These are the wrappers PostgreSQL can flatten into the same filter. */
	if (!IsA(linitial(q->jointree->fromlist), RangeTblRef) || q->hasAggs || q->hasWindowFuncs ||
		q->groupClause != NIL || q->groupingSets != NIL || q->distinctClause != NIL)
		inherited = NIL;
	foreach_ptr(Node, clause, inherited)
	{
		Node	   *mapped;

		if (!sift_cte_remap_reader_expr(clause, q, rti, 0, false, &mapped) || !barrier_quals_ok(mapped))
			continue;
		List	   *mapped_filter = list_make1(mapped);
		const bool	contradiction = predicate_refuted_by(mapped_filter, filters, false);

		list_free(mapped_filter);
		if (contradiction)
		{
			list_free(filters);
			return NULL;
		}
		filters = lappend(filters, mapped);
	}
	barrier = from_uncond_mat_barrier(q, stack, linitial(q->jointree->fromlist), owner, name, want, depth, filters);
	list_free(filters);
	return barrier;
}

static void
mat_barrier_from_walk(const Query *q, const List *stack, const Node *n, const Query *owner, const char *name,
					  const Bitmapset *qvars, bool ec_direct, List *filters, uint8 keep_flags, uint8 *rt_flags, int nrtable,
					  List **barriers_out)
{
	if (n == NULL)
		return;
	if (IsA(n, RangeTblRef))
	{
		const int	rti = ((const RangeTblRef *) n)->rtindex;
		const RangeTblEntry *rte = rti >= 1 && rti <= nrtable && rt_flags[rti] == 0 ? rt_fetch(rti, q->rtable) : NULL;
		CommonTableExpr *cte;

		if (rte != NULL && (bms_is_empty(qvars) || (bms_num_members(qvars) == 1 && bms_is_member(rti, qvars))))
		{
			bool		inlined_wrap = rte->rtekind == RTE_SUBQUERY;

			if (!inlined_wrap && rte->rtekind == RTE_CTE && !rte->self_reference && rte->ctelevelsup < (Index) list_length(stack))
				foreach_node(CommonTableExpr, c, list_nth_node(Query, stack, rte->ctelevelsup)->cteList)
					if (strcmp(c->ctename, rte->ctename) == 0) { inlined_wrap = sift_cte_inlined(c); break; }
			if ((ec_direct || inlined_wrap) &&
				(cte = from_uncond_mat_barrier(q, stack, n, owner, name, NULL, 1, filters)) != NULL)
			{
				rt_flags[rti] = keep_flags;
				if (barriers_out != NULL)
					*barriers_out = list_append_unique_ptr(*barriers_out, cte);
			}
		}
	}
	else if (IsA(n, FromExpr) && list_length(((const FromExpr *) n)->fromlist) == 1)
		mat_barrier_from_walk(q, stack, linitial(((const FromExpr *) n)->fromlist), owner, name, qvars, ec_direct, filters, keep_flags, rt_flags, nrtable, barriers_out);
	else if (IsA(n, JoinExpr))
	{
		const JoinExpr *j = (const JoinExpr *) n;
		const Node *sides[2] = {(j->jointype == JOIN_LEFT || j->jointype == JOIN_FULL) ? j->larg : NULL,
			(j->jointype == JOIN_RIGHT || j->jointype == JOIN_FULL) ? j->rarg : NULL}, *other[2] = {j->rarg, j->larg};

		for (int i = 0; i < 2; i++)
			if (sides[i] != NULL)
			{
				Relids rels = get_relids_in_jointree(unconstify(Node *, other[i]), true, true);

				if (!bms_overlap(qvars, rels))
					mat_barrier_from_walk(q, stack, sides[i], owner, name, qvars, ec_direct, filters, keep_flags, rt_flags, nrtable, barriers_out);
				bms_free(rels);
			}
	}
}

void
sift_cte_mat_barrier_props(const Query *q, const Query *f, const List *stack, const Query *owner,
						   const char *name, bool whole, uint8 *rt_flags, int nrtable, List **barriers_out)
{
	Node	   *quals = f->jointree != NULL ? f->jointree->quals : NULL;
	Relids		qvars;
	bool		ec_direct;
	List	   *filters;

	if (q->commandType != CMD_SELECT || q->limitCount != NULL || q->limitOffset != NULL ||
		f->havingQual != NULL || q->havingQual != NULL || q->setOperations != NULL ||
		q->rowMarks != NIL || q->hasTargetSRFs || quals == NULL ||
		agg_node_has_outer_ref(quals, 0) || agg_node_has_param(quals) ||
		sift_cte_planner_replaces(quals, NULL) || contain_volatile_functions(quals) ||
		agg_node_may_raise(quals))
		return;
	ec_direct = sift_cte_quals_ec_safe(quals, EC_ALLOW_IS_NULL);
	if (!ec_direct && !sift_cte_quals_ec_safe(quals, EC_ALLOW_IS_NULL | EC_ALLOW_NON_HASH_OP))
		return;
	filters = barrier_filters(quals);
	qvars = pull_varnos(NULL, quals);
	mat_barrier_from_walk(q, stack, (const Node *) f->jointree, owner, name, qvars, ec_direct, filters,
						  RT_UNCOND | (whole ? RT_WHOLE : 0) |
						  (!sift_cte_planner_replaces((Node *) q->targetList, NULL) ? (RT_UNCOND_W | RT_LOCAL_UNCOND_W) : 0),
						  rt_flags, nrtable, barriers_out);
	bms_free(qvars);
	list_free(filters);
}
