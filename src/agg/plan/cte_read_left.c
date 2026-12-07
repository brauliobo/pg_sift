/*
 * agg/plan/cte_read_left.c - LEFT JOIN spine non-emptiness, tautological join quals, EC-safe qual checks, and SQL-SRF checks for agg/plan/cte_read.c.
 */
#include "postgres.h"

#include "catalog/pg_language_d.h"
#include "catalog/pg_namespace_d.h"
#include "catalog/pg_proc.h"
#include "catalog/pg_type_d.h"
#include "datatype/timestamp.h"
#include "miscadmin.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/clauses.h"
#include "optimizer/optimizer.h"
#include "optimizer/prep.h"
#include "parser/parsetree.h"
#include "utils/builtins.h"
#include "utils/date.h"
#include "utils/fmgroids.h"
#include "utils/fmgrprotos.h"
#include "utils/lsyscache.h"
#include "utils/syscache.h"
#include "utils/timestamp.h"

#include "agg/agg.h"
#include "agg/plan/cte_read.h"
#include "agg/plan/cte_read_int.h"
#include "agg/safety.h"
#include "agg/sort_raises.h"
#include "core/sift.h"

static const Node *
unwrap_relabel(const Node *n)
{
	while (n != NULL && IsA(n, RelabelType))
		n = (const Node *) ((const RelabelType *) n)->arg;
	return n;
}

static bool
values_multi_nonempty(const RangeTblEntry *rte)
{
	int			ncols;

	if (list_length(rte->values_lists) < 2 || contain_volatile_functions((Node *) rte->values_lists) ||
		sift_cte_planner_replaces((Node *) rte->values_lists, NULL) || agg_node_has_outer_ref((Node *) rte->values_lists, 0))
		return false;
	ncols = list_length(linitial_node(List, rte->values_lists));
	for (int col = 0; col < ncols; col++)
	{
		Const	   *first = NULL;

		foreach_node(List, row, rte->values_lists)
		{
			Node	   *folded;
			Const	   *c;

			if (col >= list_length(row) || !sift_cte_fold_consts((Node *) list_nth(row, col), &folded) ||
				!IsA(folded, Const) || ((const Const *) folded)->constisnull)
				continue;
			c = (Const *) folded;
			if (first == NULL)
				first = c;
			else if (!equal(first, c))
				return true;
		}
	}
	return false;
}

static bool
target_series_multi_row(const Query *q, const List *outer_queries)
{
	const RangeTblEntry *vrte;
	const FuncExpr *fn = NULL;
	int			nmulti = 0;
	Index		rti;

	if (q->jointree == NULL || list_length(q->jointree->fromlist) != 1 || !IsA(linitial(q->jointree->fromlist), RangeTblRef))
		return false;
	rti = linitial_node(RangeTblRef, q->jointree->fromlist)->rtindex;
	if (rti < 1 || rti > list_length(q->rtable))
		return false;
	{
		Query	   *rq = sift_cte_resolve_values_rtes(unconstify(Query *, q), outer_queries);

		vrte = rt_fetch(rti, rq->rtable);
		if (vrte->rtekind != RTE_VALUES || vrte->values_lists == NIL)
			return false;
		foreach_node(TargetEntry, te, rq->targetList)
			if (!te->resjunk && IsA(te->expr, FuncExpr) && ((const FuncExpr *) te->expr)->funcretset)
				fn = (const FuncExpr *) te->expr;
		if (fn == NULL)
			return false;
		if (list_length(vrte->values_lists) >= 2)
			return true;
		if (list_length(fn->args) >= 2 && list_length(fn->args) <= 3 &&
			(fn->funcid == F_GENERATE_SERIES_INT4_INT4 || fn->funcid == F_GENERATE_SERIES_INT4_INT4_INT4 ||
			 fn->funcid == F_GENERATE_SERIES_INT8_INT8 || fn->funcid == F_GENERATE_SERIES_INT8_INT8_INT8))
		{
			const List *row = linitial_node(List, vrte->values_lists);
			Node	   *lo = linitial(fn->args), *hi = lsecond(fn->args);
			const Var  *lv = IsA(lo, Var) ? (const Var *) lo : NULL;
			const Var  *hv = IsA(hi, Var) ? (const Var *) hi : NULL;
			Node	   *lf = NULL, *hf = NULL;

			if (lv != NULL && lv->varno == rti && lv->varlevelsup == 0 && lv->varattno >= 1 && lv->varattno <= list_length(row))
				lo = list_nth(row, lv->varattno - 1);
			if (hv != NULL && hv->varno == rti && hv->varlevelsup == 0 && hv->varattno >= 1 && hv->varattno <= list_length(row))
				hi = list_nth(row, hv->varattno - 1);
			if (sift_cte_fold_consts(lo, &lf) && sift_cte_fold_consts(hi, &hf) &&
				IsA(lf, Const) && IsA(hf, Const) && !((const Const *) lf)->constisnull && !((const Const *) hf)->constisnull &&
				list_length(fn->args) == 2)
			{
				const bool	i4 = fn->funcid == F_GENERATE_SERIES_INT4_INT4;
				const int64 a = i4 ? DatumGetInt32(((const Const *) lf)->constvalue) : DatumGetInt64(((const Const *) lf)->constvalue);
				const int64 b = i4 ? DatumGetInt32(((const Const *) hf)->constvalue) : DatumGetInt64(((const Const *) hf)->constvalue);

				nmulti = a < b ? 1 : 0;
			}
		}
	}
	return nmulti > 0;
}

static bool
left_nonempty_walk(const Query *q, const List *stack, const Node *n, bool need_multi)
{
	List	   *cur_stack = list_copy(stack);
	bool		ok = false;

	for (int hop = 0; hop < 64 && n != NULL && IsA(n, RangeTblRef); hop++)
	{
		const int	rti = ((const RangeTblRef *) n)->rtindex;
		const RangeTblEntry *rte;

		if (rti < 1 || rti > list_length(q->rtable))
			break;
		rte = rt_fetch(rti, q->rtable);
		if (rte->rtekind == RTE_VALUES)
		{
			ok = need_multi ? values_multi_nonempty(rte) : (rte->values_lists != NIL);
			break;
		}
		if (rte->rtekind == RTE_SUBQUERY)
		{
			q = rte->subquery;
			cur_stack = lcons(unconstify(Query *, q), cur_stack);
		}
		else if (rte->rtekind == RTE_CTE && !rte->self_reference && (int) rte->ctelevelsup < list_length(cur_stack))
		{
			const int	idx = (int) rte->ctelevelsup;
			const Query *owner = list_nth_node(Query, cur_stack, idx);
			const CommonTableExpr *cte = NULL;
			List	   *next_stack;

			foreach_node(CommonTableExpr, c, owner->cteList)
				if (strcmp(c->ctename, rte->ctename) == 0 && !c->cterecursive && IsA(c->ctequery, Query))
				{
					cte = c;
					break;
				}
			if (cte == NULL)
				break;
			q = castNode(Query, cte->ctequery);
			next_stack = lcons(unconstify(Query *, q), list_copy_tail(cur_stack, idx));
			list_free(cur_stack);
			cur_stack = next_stack;
		}
		else
			break;
		if (q->commandType != CMD_SELECT || q->setOperations != NULL || q->limitCount != NULL ||
			q->limitOffset != NULL || q->havingQual != NULL || q->jointree == NULL ||
			q->jointree->quals != NULL)
			break;
		if (need_multi)
		{
			bool		has_var = false;

			foreach_node(TargetEntry, te, q->targetList)
				if (!te->resjunk && contain_var_clause((Node *) te->expr))
					has_var = true;
			if (!has_var)
				break;
		}
		if (q->hasTargetSRFs)
		{
			List	   *outer = list_copy_tail(cur_stack, 1);

			ok = sift_cte_target_series_nonempty(q, outer) && (!need_multi || target_series_multi_row(q, outer));
			list_free(outer);
			break;
		}
		if (list_length(q->jointree->fromlist) != 1 || IsA(linitial(q->jointree->fromlist), JoinExpr))
		{
			List	   *outer = list_copy_tail(cur_stack, 1);

			ok = sift_cte_series_nonempty_ex(q, outer, need_multi);
			list_free(outer);
			break;
		}
		n = linitial(q->jointree->fromlist);
	}
	list_free(cur_stack);
	return ok;
}

bool
sift_cte_left_nonempty(const Query *q, const List *stack, const Node *n)
{
	return left_nonempty_walk(q, stack, n, false);
}

static bool grouped_barrier_query(const Query *sub, int depth);

static bool
grouped_setop_ok(const Query *parent, const Node *n, int depth)
{
	const SetOperationStmt *s = (const SetOperationStmt *) n;

	if (n == NULL)
		return false;
	if (IsA(n, RangeTblRef))
	{
		const int	rti = ((const RangeTblRef *) n)->rtindex;
		const RangeTblEntry *rte;

		if (rti < 1 || rti > list_length(parent->rtable))
			return false;
		rte = rt_fetch(rti, parent->rtable);
		return rte->rtekind == RTE_SUBQUERY && !rte->lateral && rte->securityQuals == NIL &&
			grouped_barrier_query(rte->subquery, depth + 1);
	}
	return IsA(n, SetOperationStmt) && s->op == SETOP_UNION && s->all &&
		grouped_setop_ok(parent, s->larg, depth) &&
		grouped_setop_ok(parent, s->rarg, depth);
}

static bool
grouped_barrier_query(const Query *sub, int depth)
{
	if (depth > 16 || sub == NULL || sub->commandType != CMD_SELECT || sub->hasTargetSRFs ||
		sub->hasWindowFuncs || sub->limitCount != NULL || sub->limitOffset != NULL ||
		sub->rowMarks != NIL || sub->groupingSets != NIL)
		return false;
	if (sub->setOperations != NULL)
		return grouped_setop_ok(sub, sub->setOperations, depth);
	return sub->hasAggs || sub->groupClause != NIL;
}

static bool
right_grouped_barrier(const Query *q, const List *stack, const Node *n)
{
	const RangeTblEntry *rte;
	const Query *sub = NULL;

	if (n == NULL || !IsA(n, RangeTblRef))
		return false;
	{
		const int	rti = ((const RangeTblRef *) n)->rtindex;

		if (rti < 1 || rti > list_length(q->rtable))
			return false;
		rte = rt_fetch(rti, q->rtable);
	}
	if (rte->lateral || rte->securityQuals != NIL)
		return false;
	if (rte->rtekind == RTE_SUBQUERY)
		sub = rte->subquery;
	else if (rte->rtekind == RTE_CTE && !rte->self_reference && (int) rte->ctelevelsup < list_length(stack))
	{
		const Query *owner = list_nth_node(Query, stack, rte->ctelevelsup);

		foreach_node(CommonTableExpr, c, owner->cteList)
			if (strcmp(c->ctename, rte->ctename) == 0 && !c->cterecursive && IsA(c->ctequery, Query) && sift_cte_inlined(c))
			{
				sub = castNode(Query, c->ctequery);
				break;
			}
	}
	return sub != NULL && grouped_barrier_query(sub, 0);
}

static bool
rel_unnullable_here(const Node *n, Index rti)
{
	if (n == NULL)
		return false;
	if (IsA(n, RangeTblRef))
		return ((const RangeTblRef *) n)->rtindex == (int) rti;
	if (IsA(n, FromExpr))
	{
		foreach_ptr(Node, item, ((const FromExpr *) n)->fromlist)
			if (rel_unnullable_here(item, rti))
				return true;
		return false;
	}
	return IsA(n, JoinExpr) &&
		((((const JoinExpr *) n)->jointype == JOIN_INNER &&
		  (rel_unnullable_here(((const JoinExpr *) n)->larg, rti) || rel_unnullable_here(((const JoinExpr *) n)->rarg, rti))) ||
		 (((const JoinExpr *) n)->jointype == JOIN_LEFT && rel_unnullable_here(((const JoinExpr *) n)->larg, rti)) ||
		 (((const JoinExpr *) n)->jointype == JOIN_RIGHT && rel_unnullable_here(((const JoinExpr *) n)->rarg, rti)));
}

static bool resolve_const_col(const Query *q, const List *stack, AttrNumber attno, Const **out, int depth);

static bool
resolve_const_setop(const Query *parent, const List *stack, const Node *n, AttrNumber attno, Const **out, int depth)
{
	const SetOperationStmt *s = (const SetOperationStmt *) n;
	Const	   *lc = NULL, *rc = NULL;

	if (n == NULL || depth > 16)
		return false;
	if (IsA(n, RangeTblRef))
	{
		const int	rti = ((const RangeTblRef *) n)->rtindex;
		const RangeTblEntry *rte;
		List	   *sub_stack;
		bool		ok;

		if (rti < 1 || rti > list_length(parent->rtable))
			return false;
		rte = rt_fetch(rti, parent->rtable);
		if (rte->rtekind != RTE_SUBQUERY || rte->lateral || rte->securityQuals != NIL)
			return false;
		sub_stack = lcons(rte->subquery, list_copy(stack));
		ok = resolve_const_col(rte->subquery, sub_stack, attno, out, depth + 1);
		list_free(sub_stack);
		return ok;
	}
	if (!IsA(n, SetOperationStmt) || s->op != SETOP_UNION || !s->all)
		return false;
	return resolve_const_setop(parent, stack, s->larg, attno, &lc, depth) &&
		resolve_const_setop(parent, stack, s->rarg, attno, &rc, depth) &&
		((lc->constisnull && rc->constisnull && lc->consttype == rc->consttype) ||
		 (!lc->constisnull && !rc->constisnull && equal(lc, rc))) &&
		(*out = lc, true);
}

static bool
resolve_const_var(const Query *q, const List *stack, const Var *v, Const **out, int depth)
{
	const RangeTblEntry *rte;
	Node	   *folded = NULL;

	if (depth > 16 || v->varlevelsup != 0 || v->varattno < 1 || v->varno < 1 || v->varno > list_length(q->rtable))
		return false;
	rte = rt_fetch(v->varno, q->rtable);
	if (rte->lateral || rte->securityQuals != NIL)
		return false;
	if (rte->rtekind == RTE_VALUES)
	{
		const List *row;

		if (list_length(rte->values_lists) != 1)
			return false;
		row = linitial_node(List, rte->values_lists);
		if (v->varattno > list_length(row))
			return false;
		return sift_cte_fold_consts((Node *) list_nth(row, v->varattno - 1), &folded) && IsA(folded, Const) &&
			(*out = (Const *) folded, true);
	}
	if (rte->rtekind == RTE_SUBQUERY && rte->subquery != NULL)
	{
		List	   *sub_stack = lcons(rte->subquery, list_copy(stack));
		bool		ok = resolve_const_col(rte->subquery, sub_stack, v->varattno, out, depth + 1);

		list_free(sub_stack);
		return ok;
	}
	if (rte->rtekind == RTE_CTE && !rte->self_reference && (int) rte->ctelevelsup < list_length(stack))
	{
		const int	idx = (int) rte->ctelevelsup;
		const Query *owner = list_nth_node(Query, stack, idx);

		foreach_node(CommonTableExpr, c, owner->cteList)
			if (strcmp(c->ctename, rte->ctename) == 0 && !c->cterecursive && IsA(c->ctequery, Query))
			{
				Query	   *cq = castNode(Query, c->ctequery);
				List	   *sub_stack = lcons(cq, list_copy_tail(stack, idx));
				bool		ok = resolve_const_col(cq, sub_stack, v->varattno, out, depth + 1);

				list_free(sub_stack);
				return ok;
			}
	}
	return false;
}

static bool
resolve_const_expr(const Query *q, const List *stack, const Node *e, Const **out, int depth)
{
	const Node *u = unwrap_relabel(e);
	Node	   *folded = NULL;

	if (u == NULL || depth > 16)
		return false;
	if (IsA(u, Const))
		return (*out = (Const *) u, true);
	if (!contain_var_clause(unconstify(Node *, u)) && sift_cte_fold_consts(unconstify(Node *, u), &folded) && IsA(folded, Const))
		return (*out = (Const *) folded, true);
	if (IsA(u, Var))
	{
		const Var  *v = (const Var *) u;

#if PG_VERSION_NUM >= 180000
		if (v->varlevelsup == 0 && v->varno >= 1 && v->varno <= list_length(q->rtable))
		{
			const RangeTblEntry *rte = rt_fetch(v->varno, q->rtable);

			if (rte->rtekind == RTE_GROUP && v->varattno >= 1 && v->varattno <= list_length(rte->groupexprs))
				return resolve_const_expr(q, stack, (const Node *) list_nth(rte->groupexprs, v->varattno - 1), out, depth + 1);
		}
#endif
		return rel_unnullable_here((const Node *) q->jointree, v->varno) &&
			resolve_const_var(q, stack, v, out, depth);
	}
	return false;
}

static bool
resolve_const_col(const Query *q, const List *stack, AttrNumber attno, Const **out, int depth)
{
	const TargetEntry *te;

	if (depth > 16 || q == NULL || q->commandType != CMD_SELECT || q->groupingSets != NIL)
		return false;
	if (q->setOperations != NULL)
		return resolve_const_setop(q, stack, q->setOperations, attno, out, depth);
	te = get_tle_by_resno(q->targetList, attno);
	return te != NULL && !te->resjunk && resolve_const_expr(q, stack, (const Node *) te->expr, out, depth);
}

static bool
left_tautology_ok(const Query *q, const List *stack, const JoinExpr *j)
{
	Relids		lrels, rrels;
	bool		ok = true;

	if (!sift_cte_left_nonempty(q, stack, j->larg) || !right_grouped_barrier(q, stack, j->rarg))
		return false;
	lrels = get_relids_in_jointree(j->larg, true, true);
	rrels = get_relids_in_jointree(j->rarg, true, true);
	foreach_ptr(Node, c, make_ands_implicit((Expr *) j->quals))
	{
		const bool	ns = is_notclause(c) && IsA(get_notclausearg((Expr *) c), DistinctExpr);
		const OpExpr *op = ns ? (const OpExpr *) get_notclausearg((Expr *) c) : (IsA(c, OpExpr) ? (const OpExpr *) c : NULL);
		const Node *a, *b;
		const Var  *va, *vb;
		Const	   *ca = NULL, *cb = NULL;

		if (op == NULL || list_length(op->args) != 2 || op->opno >= FirstNormalObjectId ||
			!op_hashjoinable(op->opno, exprType(linitial(op->args))))
		{ ok = false; break; }
		a = unwrap_relabel(linitial(op->args));
		b = unwrap_relabel(lsecond(op->args));
		if (!IsA(a, Var) || !IsA(b, Var))
		{ ok = false; break; }
		va = (const Var *) a;
		vb = (const Var *) b;
		if (va->varlevelsup != 0 || vb->varlevelsup != 0 ||
			!((bms_is_member(va->varno, lrels) && bms_is_member(vb->varno, rrels)) ||
			  (bms_is_member(vb->varno, lrels) && bms_is_member(va->varno, rrels))) ||
			!resolve_const_var(q, stack, va, &ca, 0) ||
			!resolve_const_var(q, stack, vb, &cb, 0))
		{ ok = false; break; }
		if (ns ? !((ca->constisnull && cb->constisnull && ca->consttype == cb->consttype) ||
				   (!ca->constisnull && !cb->constisnull && equal(ca, cb)))
			   : (ca->constisnull || cb->constisnull || !equal(ca, cb)))
		{ ok = false; break; }
	}
	bms_free(lrels);
	bms_free(rrels);
	return ok;
}

static bool
left_join_quals_vars_ok(const JoinExpr *j)
{
	Relids		lrels, rrels;
	bool		ok = true;

	if (j->quals == NULL || agg_node_has_outer_ref(j->quals, 0) || sift_cte_planner_replaces(j->quals, NULL) ||
		contain_volatile_functions(j->quals) || agg_node_may_raise(j->quals))
		return false;
	lrels = get_relids_in_jointree(j->larg, true, true);
	rrels = get_relids_in_jointree(j->rarg, true, true);
	foreach_ptr(Node, c, make_ands_implicit((Expr *) j->quals))
	{
		Relids		vnos = pull_varnos(NULL, c);

		ok &= bms_overlap(vnos, lrels) && bms_overlap(vnos, rrels);
		bms_free(vnos);
	}
	bms_free(lrels);
	bms_free(rrels);
	return ok;
}

bool
sift_cte_left_spine_ok(const Query *q, const List *stack, const JoinExpr *j)
{
	if (!left_join_quals_vars_ok(j))
		return false;
	return (left_nonempty_walk(q, stack, j->larg, true) && right_grouped_barrier(q, stack, j->rarg)) ||
		left_tautology_ok(q, stack, j);
}

bool
sift_cte_quals_ec_safe(Node *quals, bool allow_expr_eq, bool level0_only, bool allow_win_preds)
{
	List	   *seen_lhs = NIL;
	bool		ok = true;

	foreach_ptr(Node, c, make_ands_implicit((Expr *) quals))
	{
		if (IsA(c, Const))
		{
			ok = !((const Const *) c)->constisnull && DatumGetBool(((const Const *) c)->constvalue);
			if (!ok)
				break;
			continue;
		}
		if (level0_only && !contain_vars_of_level(c, 0))
		{ ok = false; break; }
		if (IsA(c, NullTest))
		{
			const NullTest *nt = (const NullTest *) c;
			const Node *arg = unwrap_relabel((const Node *) nt->arg);

			if ((nt->nulltesttype != IS_NOT_NULL && !(allow_win_preds && nt->nulltesttype == IS_NULL)) ||
				nt->argisrow || arg == NULL || !IsA(arg, Var) ||
				((const Var *) arg)->varlevelsup != 0 || ((const Var *) arg)->varattno <= 0)
			{ ok = false; break; }
			if (allow_win_preds)
			{
				foreach_ptr(Node, prev, seen_lhs)
					if (equal(arg, prev))
					{ ok = false; break; }
				if (!ok)
					break;
				seen_lhs = lappend(seen_lhs, unconstify(Node *, arg));
			}
			continue;
		}
		if (IsA(c, OpExpr))
		{
			const OpExpr *op = (const OpExpr *) c;
			const Node *a, *b, *lhs;
			const Const *k;

			if (list_length(op->args) != 2 || op->opno >= FirstNormalObjectId ||
				(!allow_win_preds && !op_hashjoinable(op->opno, exprType(linitial(op->args)))) ||
				agg_node_may_raise(c))
			{ ok = false; break; }
			a = unwrap_relabel(linitial(op->args));
			b = unwrap_relabel(lsecond(op->args));
			lhs = IsA(b, Const) ? a : IsA(a, Const) ? b : NULL;
			k = IsA(b, Const) ? (const Const *) b : IsA(a, Const) ? (const Const *) a : NULL;
			if (lhs == NULL || k->constisnull ||
				(IsA(lhs, Var) ? (((const Var *) lhs)->varlevelsup != 0 || ((const Var *) lhs)->varattno <= 0)
							   : (!allow_expr_eq || !contain_var_clause((Node *) lhs))))
			{ ok = false; break; }
			foreach_ptr(Node, prev, seen_lhs)
				if (equal(lhs, prev))
				{ ok = false; break; }
			if (!ok)
				break;
			seen_lhs = lappend(seen_lhs, unconstify(Node *, lhs));
			continue;
		}
		ok = false;
		break;
	}
	list_free(seen_lhs);
	return ok;
}

static bool
sql_func_walker(Node *n, void *cx)
{
	if (n == NULL)
		return false;
	CHECK_FOR_INTERRUPTS();
	SIFT_SKIP_CONST_LIST(n, false);
	if (IsA(n, FuncExpr))
	{
		HeapTuple	tup = SearchSysCache1(PROCOID, ObjectIdGetDatum(((const FuncExpr *) n)->funcid));
		bool		is_sql = HeapTupleIsValid(tup) && ((Form_pg_proc) GETSTRUCT(tup))->prolang == SQLlanguageId;

		if (HeapTupleIsValid(tup))
			ReleaseSysCache(tup);
		if (is_sql)
			return true;
	}
	return !IsA(n, Query) && expression_tree_walker(n, sql_func_walker, cx);
}

bool
sift_cte_no_sql_func(const Node *n)
{
	return !sql_func_walker(unconstify(Node *, n), NULL);
}

static bool
lat_from_contains_rti(const Node *n, Index rti)
{
	if (n == NULL)
		return false;
	if (IsA(n, RangeTblRef))
		return ((const RangeTblRef *) n)->rtindex == (int) rti;
	if (IsA(n, FromExpr))
	{
		foreach_ptr(Node, item, ((const FromExpr *) n)->fromlist)
			if (lat_from_contains_rti(item, rti))
				return true;
		return false;
	}
	if (IsA(n, JoinExpr))
	{
		const JoinExpr *j = (const JoinExpr *) n;

		return lat_from_contains_rti(j->larg, rti) || lat_from_contains_rti(j->rarg, rti);
	}
	return false;
}

static bool
lat_join_after_uncond_ok(const Node *n, Index rti)
{
	if (n == NULL)
		return false;
	if (IsA(n, RangeTblRef))
		return ((const RangeTblRef *) n)->rtindex == (int) rti;
	if (IsA(n, FromExpr))
	{
		const FromExpr *fe = (const FromExpr *) n;

		if (fe->quals != NULL)
			return false;
		foreach_ptr(Node, item, fe->fromlist)
			if (lat_from_contains_rti(item, rti))
				return lat_join_after_uncond_ok(item, rti);
		return false;
	}
	if (IsA(n, JoinExpr))
	{
		const JoinExpr *j = (const JoinExpr *) n;
		const bool	true_quals = j->quals == NULL ||
			(IsA(j->quals, Const) && !((const Const *) j->quals)->constisnull && DatumGetBool(((const Const *) j->quals)->constvalue));

		if (lat_from_contains_rti(j->larg, rti))
			return (j->jointype == JOIN_LEFT || (j->jointype == JOIN_INNER && true_quals)) &&
				lat_join_after_uncond_ok(j->larg, rti);
		if (lat_from_contains_rti(j->rarg, rti))
			return (j->jointype == JOIN_INNER || j->jointype == JOIN_LEFT) && true_quals &&
				lat_join_after_uncond_ok(j->rarg, rti);
		return false;
	}
	return false;
}

typedef struct LatSrfVarsCx
{
	const Query *q;
	const Bitmapset *uncond_reach_rtis;
	const List *stack;
	const Query *owner;
	const Query *body;
	const char *name;
	bool		has_uncond_var;
	bool		bad;
} LatSrfVarsCx;

static bool
lat_rte_col_nonconst(const Query *q, Index varno, AttrNumber attno, const List *stack,
					 const Query *owner, const Query *body, const char *name)
{
	const RangeTblEntry *lrte;
	const Query *src = NULL;

	if (varno < 1 || varno > list_length(q->rtable) || attno <= 0)
		return false;
	lrte = rt_fetch(varno, q->rtable);
	if (lrte->rtekind == RTE_RELATION)
		return true;
	if (lrte->rtekind == RTE_SUBQUERY)
		src = lrte->subquery;
	else if (lrte->rtekind == RTE_CTE && !lrte->self_reference && (int) lrte->ctelevelsup < list_length(stack))
	{
		if (strcmp(lrte->ctename, name) == 0 && list_nth(stack, lrte->ctelevelsup) == owner)
			src = body;
		else
		{
			foreach_node(CommonTableExpr, cte, list_nth_node(Query, stack, lrte->ctelevelsup)->cteList)
				if (strcmp(cte->ctename, lrte->ctename) == 0 && sift_cte_inlined(cte))
				{
					src = castNode(Query, cte->ctequery);
					break;
				}
		}
	}
	if (src == NULL)
		return false;
	foreach_node(TargetEntry, te, src->targetList)
		if (!te->resjunk && te->resno == attno)
		{
			Node	   *folded;

			return sift_cte_fold_consts((Node *) te->expr, &folded) && contain_var_clause(folded);
		}
	return false;
}

static bool
lat_srf_vars_walker(Node *n, LatSrfVarsCx *cx)
{
	if (n == NULL || cx->bad)
		return false;
	CHECK_FOR_INTERRUPTS();
	SIFT_SKIP_CONST_LIST(n, false);
	if (IsA(n, Var))
	{
		const Var  *v = (const Var *) n;

		if (v->varlevelsup != 1)
			return (cx->bad = true), true;
		if (bms_is_member(v->varno, cx->uncond_reach_rtis) &&
			lat_rte_col_nonconst(cx->q, v->varno, v->varattno, cx->stack, cx->owner, cx->body, cx->name))
			cx->has_uncond_var = true;
		return false;
	}
	if (IsA(n, Query) || IsA(n, Param) || IsA(n, SubLink) || IsA(n, SubPlan))
		return (cx->bad = true), true;
	return expression_tree_walker(n, lat_srf_vars_walker, cx);
}

bool
sift_cte_lateral_subq_after_body_ok(const Query *q, Index lat_rti, const Bitmapset *uncond_reach_rtis,
									struct HTAB *folded_cache, const List *stack,
									const Query *owner, const Query *body, const char *name)
{
	const RangeTblEntry *rte,
			   *fn_rte;
	Query	   *sub;
	Node	   *fns;
	const RangeTblFunction *rtf;
	const FuncExpr *fe;
	LatSrfVarsCx cx = {.q = q,.uncond_reach_rtis = uncond_reach_rtis,.stack = stack,.owner = owner,.body = body,.name = name};

	if (bms_is_empty(uncond_reach_rtis) || q == NULL || q->commandType != CMD_SELECT ||
		q->setOperations != NULL || q->limitCount != NULL || q->limitOffset != NULL ||
		q->rowMarks != NIL || q->jointree == NULL || q->jointree->quals != NULL ||
		lat_rti < 1 || lat_rti > list_length(q->rtable) || !lat_join_after_uncond_ok((const Node *) q->jointree, lat_rti))
		return false;
	rte = rt_fetch(lat_rti, q->rtable);
	if (rte->rtekind != RTE_SUBQUERY || !rte->lateral || rte->securityQuals != NIL || rte->subquery == NULL)
		return false;
	sub = sift_cte_folded_query_cached(folded_cache, rte->subquery);
	if (sub == NULL || sub->commandType != CMD_SELECT || sub->hasModifyingCTE || sub->hasRowSecurity ||
		sub->limitCount != NULL || sub->limitOffset != NULL || sub->setOperations != NULL ||
		sub->cteList != NIL || sub->rowMarks != NIL || sub->hasAggs || sub->hasWindowFuncs ||
		sub->hasSubLinks || sub->hasTargetSRFs || sub->groupClause != NIL || sub->groupingSets != NIL ||
		sub->havingQual != NULL || sub->distinctClause != NIL ||
		contain_volatile_functions((Node *) sub) || sift_cte_planner_replaces((Node *) sub, NULL) ||
		agg_query_sorts_raise(sub) || sub->jointree == NULL ||
		list_length(sub->rtable) != 1 || list_length(sub->jointree->fromlist) != 1 ||
		!IsA(linitial(sub->jointree->fromlist), RangeTblRef) ||
		linitial_node(RangeTblRef, sub->jointree->fromlist)->rtindex != 1 ||
		agg_query_expr_may_raise(sub, (Node *) sub->targetList) ||
		agg_query_expr_may_raise(sub, sub->jointree->quals))
		return false;
	fn_rte = linitial_node(RangeTblEntry, sub->rtable);
	if (fn_rte->rtekind != RTE_FUNCTION || fn_rte->securityQuals != NIL || list_length(fn_rte->functions) != 1 ||
		!sift_cte_no_sql_func((const Node *) fn_rte->functions) ||
		contain_volatile_functions((Node *) fn_rte->functions) ||
		sift_cte_planner_replaces((Node *) fn_rte->functions, NULL) ||
		!sift_cte_fold_consts((Node *) fn_rte->functions, &fns) ||
		!IsA(fns, List) || list_length((List *) fns) != 1)
		return false;
	rtf = linitial_node(RangeTblFunction, (List *) fns);
	if (!IsA(rtf->funcexpr, FuncExpr))
		return false;
	fe = (const FuncExpr *) rtf->funcexpr;
	if (!fe->funcretset || agg_query_expr_may_raise(sub, (Node *) fe->args))
		return false;
	lat_srf_vars_walker((Node *) fe->args, &cx);
	return !cx.bad && cx.has_uncond_var;
}
