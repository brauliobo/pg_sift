#include "postgres.h"

#include "access/transam.h"
#include "catalog/catalog.h"
#include "catalog/pg_proc.h"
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

static void
collect_and_clauses(const Node *quals, List **out)
{
	if (quals == NULL)
		return;
	if (is_andclause(unconstify(Node *, quals)))
		foreach_ptr(Node, arg, ((const BoolExpr *) quals)->args)
			collect_and_clauses(arg, out);
	else
		*out = lappend(*out, unconstify(Node *, quals));
}

static List *
barrier_filters(Node *quals)
{
	List	   *out = NIL;

	collect_and_clauses(quals, &out);
	return out;
}

static bool
barrier_op_args_ok(Oid opno, const Node *a0, const Node *a1, Oid expected_t1, bool same_type)
{
	const Node *u0 = a0,
			   *u1 = a1;

	if (opno >= FirstNormalObjectId || op_volatile(opno) != PROVOLATILE_IMMUTABLE ||
		(same_type && exprType(a0) != expected_t1))
		return false;
	while (IsA(u0, RelabelType))
		u0 = (const Node *) ((const RelabelType *) u0)->arg;
	while (IsA(u1, RelabelType))
		u1 = (const Node *) ((const RelabelType *) u1)->arg;
	return (!IsA(a0, RelabelType) || !IsA(u0, Const)) &&
		(!IsA(a1, RelabelType) || !IsA(u1, Const));
}

static bool
barrier_expr_vars_ok(const Node *n)
{
	List	   *vars;
	bool		ok = true;

	if (n == NULL || contain_volatile_functions(unconstify(Node *, n)) ||
		contain_subplans(unconstify(Node *, n)) || agg_node_has_outer_ref(unconstify(Node *, n), 0) ||
		agg_node_has_param(unconstify(Node *, n)) || sift_cte_planner_replaces(unconstify(Node *, n), NULL))
		return false;
	vars = pull_var_clause(unconstify(Node *, n), PVC_RECURSE_AGGREGATES | PVC_RECURSE_WINDOWFUNCS | PVC_RECURSE_PLACEHOLDERS);
	if (vars == NIL)
		return false;
	foreach_node(Var, v, vars)
		if (v->varlevelsup != 0 || v->varattno <= 0)
		{ ok = false; break; }
	list_free(vars);
	return ok;
}

static bool
barrier_post_op_ok(const OpExpr *op, bool same_type, List **seen)
{
	const Node *a0,
			   *a1,
			   *u0,
			   *u1;

	if (list_length(op->args) != 2)
		return false;
	a0 = linitial(op->args);
	a1 = lsecond(op->args);
	if (!barrier_op_args_ok(op->opno, a0, a1, exprType(a1), same_type && op_mergejoinable(op->opno, exprType(a0))))
		return false;
	u0 = a0;
	u1 = a1;
	while (IsA(u0, RelabelType))
		u0 = (const Node *) ((const RelabelType *) u0)->arg;
	while (IsA(u1, RelabelType))
		u1 = (const Node *) ((const RelabelType *) u1)->arg;
	if (IsA(u0, Const) || IsA(u1, Const))
	{
		const Const *k = IsA(u1, Const) ? (const Const *) u1 : (const Const *) u0;
		const Node *lhs = IsA(u1, Const) ? u0 : u1;

		if (k->constisnull || !barrier_expr_vars_ok(lhs))
			return false;
		foreach_ptr(Node, prev, *seen)
			if (equal(lhs, prev))
				return false;
		*seen = lappend(*seen, unconstify(Node *, lhs));
		return true;
	}
	return !op_mergejoinable(op->opno, exprType(a0)) && !equal(u0, u1) &&
		barrier_expr_vars_ok(u0) && barrier_expr_vars_ok(u1);
}

static bool
barrier_quals_ok(Node *quals, bool same_type, bool allow_post_barrier)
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
			Oid			elem_type;

			while (lhs != NULL && IsA(lhs, RelabelType))
				lhs = (const Node *) ((const RelabelType *) lhs)->arg;
			if (!sa->useOr || rhs == NULL || !IsA(rhs, Const) || ((const Const *) rhs)->constisnull ||
				!OidIsValid((elem_type = get_base_element_type(((const Const *) rhs)->consttype))) ||
				!barrier_op_args_ok(sa->opno, linitial(sa->args), rhs, elem_type, same_type) ||
				agg_node_may_raise(c) || lhs == NULL || !IsA(lhs, Var) ||
				((const Var *) lhs)->varlevelsup != 0 || ((const Var *) lhs)->varattno <= 0 ||
				ArrayGetNItems(ARR_NDIM(DatumGetArrayTypeP(((const Const *) rhs)->constvalue)),
							   ARR_DIMS(DatumGetArrayTypeP(((const Const *) rhs)->constvalue))) <= 0)
			{ ok = false; break; }
			foreach_ptr(Node, prev, seen)
				if (equal(lhs, prev)) { ok = false; break; }
			if (!ok) break;
			seen = lappend(seen, unconstify(Node *, lhs));
		}
		else if ((IsA(c, OpExpr) &&
				  (list_length(((const OpExpr *) c)->args) != 2 ||
				   !barrier_op_args_ok(((const OpExpr *) c)->opno, linitial(((const OpExpr *) c)->args),
									   lsecond(((const OpExpr *) c)->args),
									   exprType(lsecond(((const OpExpr *) c)->args)), same_type))) ||
				 !sift_cte_quals_ec_safe_seen(c, EC_ALLOW_IS_NULL | EC_ALLOW_NON_HASH_OP, &seen))
		{
			if (!allow_post_barrier || !IsA(c, OpExpr) || !barrier_post_op_ok((const OpExpr *) c, same_type, &seen))
			{ ok = false; break; }
		}
	}
	list_free(seen);
	list_free(filters);
	return ok;
}

static bool
barrier_post_agg_qual_ok(const Query *q, Node *mapped, List **seen_post)
{
	const Node *lhs = NULL;

	if (!q->hasAggs || q->groupingSets != NIL || q->distinctClause != NIL || q->hasWindowFuncs ||
		agg_node_has_outer_ref(mapped, 0) || agg_node_has_param(mapped) ||
		sift_cte_planner_replaces(mapped, NULL) || contain_volatile_functions(mapped) || contain_subplans(mapped))
		return false;
	if (IsA(mapped, NullTest))
	{
		const NullTest *nt = (const NullTest *) mapped;

		if (nt->argisrow)
			return false;
		lhs = (const Node *) nt->arg;
	}
	else if (IsA(mapped, OpExpr))
	{
		const OpExpr *op = (const OpExpr *) mapped;
		const Node *a, *b;
		const Const *k;

		if (list_length(op->args) != 2 ||
			!barrier_op_args_ok(op->opno, linitial(op->args), lsecond(op->args),
								exprType(lsecond(op->args)), op_mergejoinable(op->opno, exprType(linitial(op->args)))))
			return false;
		a = linitial(op->args);
		b = lsecond(op->args);
		while (IsA(a, RelabelType))
			a = (const Node *) ((const RelabelType *) a)->arg;
		while (IsA(b, RelabelType))
			b = (const Node *) ((const RelabelType *) b)->arg;
		lhs = IsA(b, Const) ? a : IsA(a, Const) ? b : NULL;
		k = IsA(b, Const) ? (const Const *) b : IsA(a, Const) ? (const Const *) a : NULL;
		if (lhs == NULL || k->constisnull)
			return false;
	}
	else
		return false;
	while (lhs != NULL && IsA(lhs, RelabelType))
		lhs = (const Node *) ((const RelabelType *) lhs)->arg;
	if (lhs == NULL || !contain_agg_clause(unconstify(Node *, lhs)))
		return false;
	foreach_ptr(Node, prev, *seen_post)
		if (equal(lhs, prev))
			return false;
	*seen_post = lappend(*seen_post, unconstify(Node *, lhs));
	return true;
}

static bool
from_is_mat_cte_ref(const Query *q, const List *stack, const Node *n)
{
	int			rti;
	const RangeTblEntry *rte;

	if (!IsA(n, RangeTblRef))
		return false;
	rti = ((const RangeTblRef *) n)->rtindex;
	rte = rti >= 1 && rti <= list_length(q->rtable) ? rt_fetch(rti, q->rtable) : NULL;
	if (rte == NULL || rte->rtekind != RTE_CTE || rte->self_reference || rte->ctelevelsup >= (Index) list_length(stack))
		return false;
	foreach_node(CommonTableExpr, c, list_nth_node(Query, stack, rte->ctelevelsup)->cteList)
		if (strcmp(c->ctename, rte->ctename) == 0)
			return !sift_cte_inlined(c);
	return false;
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

static bool
has_const_walker(Node *n, void *ctx)
{
	if (n == NULL)
		return false;
	if (IsA(n, Const))
		return true;
	return expression_tree_walker(n, has_const_walker, ctx);
}

static bool
expr_const_free_in_rels(Node *n, Relids rels, bool allow_raise)
{
	List	   *vars;
	Relids		cvars = NULL;
	bool		ok = true;

	if (n == NULL || has_const_walker(n, NULL) || contain_volatile_functions(n) ||
		(!allow_raise && agg_node_may_raise(n)) ||
		agg_node_has_outer_ref(n, 0) || agg_node_has_param(n) || sift_cte_planner_replaces(n, NULL) ||
		contain_subplans(n))
		return false;
	vars = pull_var_clause(n, PVC_RECURSE_AGGREGATES | PVC_RECURSE_WINDOWFUNCS | PVC_RECURSE_PLACEHOLDERS);
	if (vars == NIL)
		return false;
	foreach_node(Var, v, vars)
	{
		if (v->varlevelsup != 0 || v->varattno <= 0 || !bms_is_member(v->varno, rels))
		{ ok = false; break; }
		cvars = bms_add_member(cvars, v->varno);
	}
	ok = ok && !bms_is_empty(cvars);
	list_free(vars);
	bms_free(cvars);
	return ok;
}

static bool
join_on_pure_equijoin(const Query *q, const List *stack, const Node *rarg, Node *quals,
					  Relids lrels, Relids rrels, bool larg_unfiltered_mat_cte, bool allow_raise)
{
	Node	   *folded = quals;
	List	   *clauses,
			   *seen_vars = NIL;
	bool		ok = true;

	if (quals == NULL)
		return true;
	if (!sift_cte_fold_consts(quals, &folded))
		return false;
	clauses = barrier_filters(folded);
	if (list_length(clauses) == 1)
	{
		Node	   *c = linitial(clauses);
		const OpExpr *op;
		Node	   *lhs,
				   *rhs;
		Oid			ltype;

		ok = IsA(c, OpExpr) && list_length((op = (const OpExpr *) c)->args) == 2 &&
			(allow_raise || !agg_node_may_raise(c));
		if (ok)
		{
			lhs = linitial(op->args);
			rhs = lsecond(op->args);
			ltype = exprType(lhs);
			ok = barrier_op_args_ok(op->opno, lhs, rhs, exprType(rhs), true) &&
				op_hashjoinable(op->opno, ltype) &&
				((expr_const_free_in_rels(lhs, lrels, allow_raise) && expr_const_free_in_rels(rhs, rrels, allow_raise)) ||
				 (expr_const_free_in_rels(lhs, rrels, allow_raise) && expr_const_free_in_rels(rhs, lrels, allow_raise)));
		}
		list_free(clauses);
		return ok;
	}
	if (!from_is_mat_cte_ref(q, stack, rarg) && !larg_unfiltered_mat_cte)
	{
		list_free(clauses);
		return false;
	}
	foreach_ptr(Node, c, clauses)
	{
		const OpExpr *op;
		const Node *lhs,
				   *rhs;
		Oid			ltype;

		if (!IsA(c, OpExpr)) { ok = false; break; }
		op = (const OpExpr *) c;
		if (list_length(op->args) != 2 || agg_node_may_raise(c))
		{ ok = false; break; }
		lhs = linitial(op->args);
		rhs = lsecond(op->args);
		ltype = exprType(lhs);
		if (!barrier_op_args_ok(op->opno, lhs, rhs, exprType(rhs), true) ||
			!op_hashjoinable(op->opno, ltype))
		{ ok = false; break; }
		while (IsA(lhs, RelabelType))
			lhs = (const Node *) ((const RelabelType *) lhs)->arg;
		while (IsA(rhs, RelabelType))
			rhs = (const Node *) ((const RelabelType *) rhs)->arg;
		if (!IsA(lhs, Var) || !IsA(rhs, Var) ||
			((const Var *) lhs)->varlevelsup != 0 || ((const Var *) lhs)->varattno <= 0 ||
			((const Var *) rhs)->varlevelsup != 0 || ((const Var *) rhs)->varattno <= 0)
		{ ok = false; break; }
		const Index lno = ((const Var *) lhs)->varno,
					rno = ((const Var *) rhs)->varno;
		const bool	lr = bms_is_member(lno, lrels) && bms_is_member(rno, rrels);
		const bool	rl = bms_is_member(lno, rrels) && bms_is_member(rno, lrels);

		if (lr == rl)
		{ ok = false; break; }
		foreach_ptr(Node, prev, seen_vars)
			if (equal(lhs, prev) || equal(rhs, prev))
			{ ok = false; break; }
		if (!ok)
			break;
		seen_vars = lappend(lappend(seen_vars, unconstify(Node *, lhs)), unconstify(Node *, rhs));
	}
	list_free(seen_vars);
	list_free(clauses);
	return ok;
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
		List	   *lfilters = filters,
				   *rfilters = filters;
		bool		split = false;

		if (j->jointype != JOIN_LEFT && j->jointype != JOIN_INNER)
			return NULL;
		if (j->quals != NULL && (agg_node_has_outer_ref(j->quals, 0) || sift_cte_planner_replaces(j->quals, NULL) ||
								 contain_volatile_functions(j->quals) || contain_subplans(j->quals) ||
								 (j->jointype == JOIN_INNER && agg_node_may_raise(j->quals))))
			return NULL;
		if (j->jointype == JOIN_INNER && j->quals != NULL)
		{
			Relids		lrels = get_relids_in_jointree(j->larg, false, false),
						rrels = get_relids_in_jointree(j->rarg, false, false);
			const bool	on_ok = join_on_pure_equijoin(q, stack, j->rarg, j->quals, lrels, rrels, false, false);

			bms_free(lrels);
			bms_free(rrels);
			if (!on_ok)
				return NULL;
		}
		if (filters != NIL)
		{
			Relids		lrels,
						rrels,
						allrels;
			bool		on_ok = true,
						has_cross = false;

			if (j->jointype != JOIN_LEFT)
				return NULL;
			lrels = get_relids_in_jointree(j->larg, false, false);
			rrels = get_relids_in_jointree(j->rarg, false, false);
			allrels = bms_union(lrels, rrels);
			lfilters = rfilters = NIL;
			split = true;
			foreach_ptr(Node, c, filters)
			{
				List	   *vars = pull_var_clause(c, PVC_RECURSE_AGGREGATES | PVC_RECURSE_WINDOWFUNCS | PVC_RECURSE_PLACEHOLDERS);
				Relids		cvars = NULL;
				bool		bad_var = vars == NIL;

				foreach_node(Var, v, vars)
				{
					if (v->varlevelsup != 0 || v->varno <= 0)
					{
						bad_var = true;
						break;
					}
					cvars = bms_add_member(cvars, v->varno);
				}
				list_free(vars);
				const bool	in_l = !bad_var && bms_is_subset(cvars, lrels);
				const bool	in_r = !bad_var && bms_is_subset(cvars, rrels);
				const bool	cross = !bad_var && !in_l && !in_r &&
					bms_overlap(cvars, lrels) && bms_overlap(cvars, rrels) && bms_is_subset(cvars, allrels);

				bms_free(cvars);
				if (bad_var || (in_l && in_r) || (!in_l && !in_r && !cross))
				{
					bms_free(allrels);
					bms_free(lrels);
					bms_free(rrels);
					list_free(lfilters);
					list_free(rfilters);
					return NULL;
				}
				if (in_l)
					lfilters = lappend(lfilters, c);
				else if (in_r)
					rfilters = lappend(rfilters, c);
				else
					has_cross = true;
			}
			if (rfilters != NIL || has_cross)
				on_ok = !lfilters && from_is_mat_cte_ref(q, stack, j->larg) &&
					join_on_pure_equijoin(q, stack, j->rarg, j->quals, lrels, rrels, true, true);
			bms_free(allrels);
			bms_free(lrels);
			bms_free(rrels);
			if (!on_ok)
			{
				list_free(lfilters);
				list_free(rfilters);
				return NULL;
			}
		}
		lcte = from_uncond_mat_barrier(q, stack, j->larg, owner, name, want, depth + 1, lfilters);
		if (lcte != NULL)
			lcte = from_uncond_mat_barrier(q, stack, j->rarg, owner, name, lcte, depth + 1, rfilters) == lcte ? lcte : NULL;
		if (split)
		{
			list_free(lfilters);
			list_free(rfilters);
		}
		return lcte;
	}
	return NULL;
}

static bool
clauses_share_var(Node *a, Node *b)
{
	List	   *va = pull_var_clause(a, PVC_RECURSE_AGGREGATES | PVC_RECURSE_WINDOWFUNCS | PVC_RECURSE_PLACEHOLDERS),
			   *vb = pull_var_clause(b, PVC_RECURSE_AGGREGATES | PVC_RECURSE_WINDOWFUNCS | PVC_RECURSE_PLACEHOLDERS);
	bool		shared = false;

	foreach_node(Var, xa, va)
		foreach_node(Var, xb, vb)
			if (equal(xa, xb))
			{ shared = true; break; }
	list_free(va);
	list_free(vb);
	return shared;
}

static CommonTableExpr *
find_uncond_mat_barrier(const Query *q, Index rti, const List *stack, const Query *owner, const char *name,
						CommonTableExpr *want, int depth, const List *inherited)
{
	Node	   *quals;
	List	   *filters,
			   *seen_post = NIL;
	CommonTableExpr *barrier = NULL;

	if (q == NULL || depth > 8 || q->commandType != CMD_SELECT || q->limitCount != NULL || q->limitOffset != NULL ||
		q->havingQual != NULL || q->setOperations != NULL || q->rowMarks != NIL || q->hasTargetSRFs || q->hasSubLinks ||
		contain_volatile_functions((Node *) q) || q->jointree == NULL || list_length(q->jointree->fromlist) != 1 ||
		(q->hasWindowFuncs && agg_node_may_raise((Node *) q->targetList)))
		return NULL;
	quals = q->jointree->quals;
	if (quals != NULL && (agg_node_has_outer_ref(quals, 0) || agg_node_has_param(quals) ||
						  sift_cte_planner_replaces(quals, NULL) || contain_volatile_functions(quals) ||
						  agg_node_may_raise(quals) || !sift_cte_fold_consts(quals, &quals) ||
						  !barrier_quals_ok(quals, false, false)))
		return NULL;
	filters = barrier_filters(quals);
	if (inherited != NIL &&
		((!IsA(linitial(q->jointree->fromlist), RangeTblRef) &&
		  !(IsA(linitial(q->jointree->fromlist), JoinExpr) &&
			linitial_node(JoinExpr, q->jointree->fromlist)->jointype == JOIN_LEFT)) ||
		 q->hasWindowFuncs || q->groupingSets != NIL || q->distinctClause != NIL))
	{
		list_free(filters);
		return NULL;
	}
	foreach_ptr(Node, clause, inherited)
	{
		Node	   *mapped;
		bool		same_var = false;

		if (!sift_cte_remap_reader_expr(clause, q, rti, 0, false, &mapped) ||
			!sift_cte_fold_consts(mapped, &mapped))
		{
			list_free(seen_post);
			list_free(filters);
			return NULL;
		}
		if (q->hasAggs || q->groupClause != NIL)
		{
			if (!barrier_post_agg_qual_ok(q, mapped, &seen_post))
			{
				list_free(seen_post);
				list_free(filters);
				return NULL;
			}
			continue;
		}
		foreach_ptr(Node, prev, filters)
			if (clauses_share_var(mapped, prev))
			{
				same_var = true;
				if (!barrier_quals_ok(prev, true, false))
				{
					list_free(seen_post);
					list_free(filters);
					return NULL;
				}
			}
		if (!barrier_quals_ok(mapped, same_var, !same_var))
		{
			list_free(seen_post);
			list_free(filters);
			return NULL;
		}
		List	   *mapped_filter = list_make1(mapped);
		const bool	contradiction = predicate_refuted_by(mapped_filter, filters, false);

		list_free(mapped_filter);
		if (contradiction)
		{
			list_free(seen_post);
			list_free(filters);
			return NULL;
		}
		filters = lappend(filters, mapped);
	}
	list_free(seen_post);
	barrier = from_uncond_mat_barrier(q, stack, linitial(q->jointree->fromlist), owner, name, want, depth, filters);
	list_free(filters);
	return barrier;
}

static void
mark_from_rtis(const Node *n, uint8 keep_flags, uint8 *rt_flags, int nrtable)
{
	if (n == NULL)
		return;
	if (IsA(n, RangeTblRef))
	{
		const int	rti = ((const RangeTblRef *) n)->rtindex;

		if (rti >= 1 && rti <= nrtable && rt_flags[rti] == 0)
			rt_flags[rti] = keep_flags;
	}
	else if (IsA(n, FromExpr) && list_length(((const FromExpr *) n)->fromlist) == 1)
		mark_from_rtis(linitial(((const FromExpr *) n)->fromlist), keep_flags, rt_flags, nrtable);
	else if (IsA(n, JoinExpr))
	{
		const JoinExpr *j = (const JoinExpr *) n;

		mark_from_rtis(j->larg, keep_flags, rt_flags, nrtable);
		if (j->jointype == JOIN_INNER || j->jointype == JOIN_FULL)
			mark_from_rtis(j->rarg, keep_flags, rt_flags, nrtable);
	}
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
		CommonTableExpr *cte;
		const Node *sides[2] = {(j->jointype == JOIN_LEFT || j->jointype == JOIN_FULL) ? j->larg : NULL,
			(j->jointype == JOIN_RIGHT || j->jointype == JOIN_FULL) ? j->rarg : NULL}, *other[2] = {j->rarg, j->larg};

		if ((cte = from_uncond_mat_barrier(q, stack, n, owner, name, NULL, 1, filters)) != NULL)
		{
			mark_from_rtis(n, keep_flags, rt_flags, nrtable);
			if (barriers_out != NULL)
				*barriers_out = list_append_unique_ptr(*barriers_out, cte);
			return;
		}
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

static bool
barrier_outer_quals_ok(Node *quals, Node **folded_out)
{
	Node	   *folded = quals;

	if (agg_node_has_outer_ref(quals, 0) || agg_node_has_param(quals) ||
		sift_cte_planner_replaces(quals, NULL) || contain_volatile_functions(quals) ||
		contain_subplans(quals) || !sift_cte_fold_consts(quals, &folded) ||
		!barrier_quals_ok(folded, false, true))
		return false;
	*folded_out = folded;
	return true;
}

void
sift_cte_mat_barrier_props(const Query *q, const Query *f, const List *stack, const Query *owner,
						   const char *name, bool whole, uint8 *rt_flags, int nrtable, List **barriers_out)
{
	Node	   *quals = f->jointree != NULL ? f->jointree->quals : NULL;
	Relids		qvars;
	List	   *filters;

	if (q->commandType != CMD_SELECT || q->limitCount != NULL || q->limitOffset != NULL ||
		f->havingQual != NULL || q->havingQual != NULL || q->setOperations != NULL ||
		q->rowMarks != NIL || q->hasTargetSRFs || quals == NULL ||
		!barrier_outer_quals_ok(quals, &quals))
		return;
	const bool	ec_direct = !agg_node_may_raise(quals) && sift_cte_quals_ec_safe(quals, EC_ALLOW_IS_NULL);

	filters = barrier_filters(quals);
	qvars = pull_varnos(NULL, quals);
	mat_barrier_from_walk(q, stack, (const Node *) f->jointree, owner, name, qvars, ec_direct, filters,
						  RT_UNCOND | (whole ? RT_WHOLE : 0) |
						  (!sift_cte_planner_replaces((Node *) q->targetList, NULL) ? (RT_UNCOND_W | RT_LOCAL_UNCOND_W) : 0),
						  rt_flags, nrtable, barriers_out);
	bms_free(qvars);
	list_free(filters);
}

CommonTableExpr *
sift_cte_query_mat_barrier(const Query *q, const Query *f, const List *stack,
						   const Query *owner, const char *name)
{
	Node	   *quals = f->jointree != NULL ? f->jointree->quals : NULL;
	List	   *filters = NIL;
	CommonTableExpr *cte;

	if (q->commandType != CMD_SELECT || q->limitCount != NULL || q->limitOffset != NULL ||
		f->havingQual != NULL || q->havingQual != NULL || q->setOperations != NULL ||
		q->rowMarks != NIL || q->hasTargetSRFs || q->hasSubLinks ||
		contain_volatile_functions((Node *) q) || f->jointree == NULL)
		return NULL;
	if (quals != NULL)
	{
		if (!barrier_outer_quals_ok(quals, &quals))
			return NULL;
		filters = barrier_filters(quals);
	}
	cte = from_uncond_mat_barrier(q, stack, (const Node *) f->jointree, owner, name, NULL, 1, filters);
	list_free(filters);
	return cte;
}
