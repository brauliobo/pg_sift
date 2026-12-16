/*
 * agg/plan/having_filter.c - push a HAVING-implied shared aggregate FILTER predicate
 * into the query's WHERE clause so scan zone pruning and stored sift_preagg selection
 * can prune granules and answer from pre-aggregated summaries without dropping HAVING.
 */
#include "postgres.h"

#include "access/transam.h"
#include "catalog/pg_aggregate.h"
#include "catalog/pg_namespace_d.h"
#include "catalog/pg_proc.h"
#include "catalog/pg_type_d.h"
#include "miscadmin.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/clauses.h"
#include "optimizer/optimizer.h"
#include "parser/parsetree.h"
#include "rewrite/rewriteManip.h"
#include "utils/fmgrprotos.h"
#include "utils/fmgroids.h"
#include "utils/lsyscache.h"

#include "agg/agg.h"
#include "agg/call_raises.h"
#include "agg/plan/flat_rewrite.h"
#include "agg/safety.h"
#include "agg/sort_raises.h"
#include "core/compat.h"

typedef struct AggFilterCollect
{
	const Query *q;
	List	   *aggs;
	bool		bad;
} AggFilterCollect;

static bool
has_group_rte_var(Node *n, const Query *q)
{
#if PG_VERSION_NUM >= 180000
	if (n == NULL)
		return false;
	CHECK_FOR_INTERRUPTS();
	if (IsA(n, Var))
	{
		const Var  *v = (const Var *) n;

		if (v->varlevelsup == 0 && v->varno >= 1 && v->varno <= list_length(q->rtable))
			return rt_fetch(v->varno, q->rtable)->rtekind == RTE_GROUP;
		return false;
	}
	return expression_tree_walker(n, has_group_rte_var, unconstify(Query *, q));
#else
	(void) n;
	(void) q;
	return false;
#endif
}

static bool
filter_expr_safe(const Query *q, Expr *filter)
{
	return filter != NULL &&
		!contain_volatile_functions((Node *) filter) &&
		!agg_node_may_raise((Node *) filter) &&
		!expression_returns_set((Node *) filter) &&
		!contain_aggs_of_level((Node *) filter, 0) &&
		!checkExprHasSubLink((Node *) filter) &&
		!has_group_rte_var((Node *) filter, q);
}

static bool
collect_aggs_walker(Node *n, AggFilterCollect *cx)
{
	if (n == NULL)
		return false;
	CHECK_FOR_INTERRUPTS();
	SIFT_SKIP_CONST_LIST(n, false);
	if (IsA(n, Aggref))
	{
		Aggref	   *a = (Aggref *) n;

		if (a->agglevelsup != 0 || a->aggkind != AGGKIND_NORMAL ||
			!filter_expr_safe(cx->q, a->aggfilter))
		{
			cx->bad = true;
			return true;
		}
		cx->aggs = lappend(cx->aggs, a);
		return false;
	}
	return expression_tree_walker(n, collect_aggs_walker, cx);
}

static bool
agg_is_count(const Aggref *a)
{
	return a->agglevelsup == 0 && a->aggkind == AGGKIND_NORMAL &&
		(a->aggfnoid == F_COUNT_ || a->aggfnoid == F_COUNT_ANY) &&
		a->aggtype == INT8OID;
}

static bool
agg_null_on_empty(const Aggref *a)
{
	char	   *name;
	bool		ok;

	if (a->agglevelsup != 0 || a->aggkind != AGGKIND_NORMAL ||
		a->aggfnoid >= FirstNormalObjectId ||
		get_func_namespace(a->aggfnoid) != PG_CATALOG_NAMESPACE)
		return false;
	name = get_func_name(a->aggfnoid);
	if (name == NULL)
		return false;
	ok = strcmp(name, "sum") == 0 || strcmp(name, "avg") == 0 ||
		strcmp(name, "min") == 0 || strcmp(name, "max") == 0;
	pfree(name);
	return ok;
}

static bool
expr_null_on_empty(Node *n)
{
	if (n == NULL)
		return false;
	CHECK_FOR_INTERRUPTS();
	if (IsA(n, Aggref))
		return agg_null_on_empty((const Aggref *) n);
	if (IsA(n, RelabelType))
		return expr_null_on_empty((Node *) ((const RelabelType *) n)->arg);
	if (IsA(n, OpExpr) || IsA(n, FuncExpr))
	{
		const bool	strict = IsA(n, OpExpr) ? op_strict(((const OpExpr *) n)->opno) :
			func_strict(((const FuncExpr *) n)->funcid);
		const List *args = IsA(n, OpExpr) ? ((const OpExpr *) n)->args :
			((const FuncExpr *) n)->args;

		if (!strict)
			return false;
		foreach_ptr(Node, arg, args)
			if (expr_null_on_empty(arg))
				return true;
		return false;
	}
	if (IsA(n, ScalarArrayOpExpr))
	{
		const ScalarArrayOpExpr *saop = (const ScalarArrayOpExpr *) n;

		return saop->useOr && op_strict(saop->opno) &&
			list_length(saop->args) == 2 &&
			expr_null_on_empty(linitial(saop->args));
	}
	if (IsA(n, BoolExpr))
	{
		const BoolExpr *b = (const BoolExpr *) n;

		return b->boolop == NOT_EXPR && list_length(b->args) == 1 &&
			expr_null_on_empty(linitial(b->args));
	}
	return false;
}

/* Evaluate a count(*) / count(col) expression (optionally wrapped in a safe cast) at 0. */
static bool
count_zero_value(Node *n, Datum *zero_out)
{
	if (IsA(n, RelabelType))
		return count_zero_value((Node *) ((const RelabelType *) n)->arg, zero_out);
	if (IsA(n, Aggref) && agg_is_count((const Aggref *) n))
	{
		*zero_out = Int64GetDatum(0);
		return true;
	}
	if (IsA(n, FuncExpr))
	{
		const FuncExpr *fe = (const FuncExpr *) n;
		Datum		inner;

		if (list_length(fe->args) == 1 &&
			fe->funcid < FirstNormalObjectId &&
			func_strict(fe->funcid) &&
			func_volatile(fe->funcid) == PROVOLATILE_IMMUTABLE &&
			!agg_node_may_raise(n) &&
			count_zero_value(linitial(fe->args), &inner))
		{
			*zero_out = OidFunctionCall1Coll(fe->funcid, fe->inputcollid, inner);
			return true;
		}
	}
	return false;
}

static bool
count_op_rejects_zero(const OpExpr *op)
{
	Node	   *a0,
			   *a1;
	const Const *c;
	Datum		zero;
	bool		lhs_count;
	Oid			opfuncid;
	Datum		res;

	if (list_length(op->args) != 2 || op->opno >= FirstNormalObjectId ||
		op->opresulttype != BOOLOID || !op_strict(op->opno))
		return false;
	a0 = linitial(op->args);
	a1 = lsecond(op->args);
	if (IsA(a1, Const) && count_zero_value(a0, &zero))
	{
		c = (const Const *) a1;
		lhs_count = true;
	}
	else if (IsA(a0, Const) && count_zero_value(a1, &zero))
	{
		c = (const Const *) a0;
		lhs_count = false;
	}
	else
		return false;
	if (c->constisnull)
		return true;
	opfuncid = get_opcode(op->opno);
	if (!OidIsValid(opfuncid) || func_volatile(opfuncid) != PROVOLATILE_IMMUTABLE ||
		agg_node_may_raise((Node *) unconstify(OpExpr *, op)))
		return false;
	res = OidFunctionCall2Coll(opfuncid, op->inputcollid,
							   lhs_count ? zero : c->constvalue,
							   lhs_count ? c->constvalue : zero);
	return !DatumGetBool(res);
}

static bool
clause_rejects_empty(Node *clause)
{
	if (clause == NULL)
		return false;
	if (IsA(clause, BooleanTest))
	{
		const BooleanTest *bt = (const BooleanTest *) clause;

		if (bt->booltesttype == IS_TRUE)
			return clause_rejects_empty((Node *) bt->arg);
		if (bt->booltesttype == IS_FALSE)
			return expr_null_on_empty((Node *) bt->arg);
		return false;
	}
	if (IsA(clause, NullTest))
	{
		const NullTest *nt = (const NullTest *) clause;

		return nt->nulltesttype == IS_NOT_NULL && !nt->argisrow &&
			expr_null_on_empty((Node *) nt->arg);
	}
	if (expr_null_on_empty(clause))
		return true;
	if (IsA(clause, OpExpr))
		return count_op_rejects_zero((const OpExpr *) clause);
	return false;
}

static bool
having_rejects_empty(Node *having)
{
	foreach_ptr(Node, clause, make_ands_implicit((Expr *) having))
		if (clause_rejects_empty(clause))
			return true;
	return false;
}

static bool
query_quiet_for_filter_push(Query *q)
{
	foreach_node(RangeTblEntry, rte, q->rtable)
		if (rte->securityQuals != NIL || agg_rte_raises_itself(rte))
			return false;
	return !contain_volatile_functions((Node *) q->targetList) &&
		!contain_volatile_functions(q->havingQual) &&
		!contain_volatile_functions((Node *) q->jointree) &&
		!agg_query_qual_may_raise(q, (Node *) q->jointree) &&
		!agg_query_sorts_raise(q) &&
		!agg_query_expr_may_raise(q, (Node *) q->targetList) &&
		!agg_query_expr_may_raise(q, q->havingQual);
}

static List *
shared_filter_conjuncts(const List *aggs)
{
	const Aggref *first = linitial_node(Aggref, aggs);
	List	   *shared = list_copy(make_ands_implicit(first->aggfilter));

	foreach_node(Aggref, a, aggs)
	{
		List	   *cur;

		if (a == first)
			continue;
		cur = make_ands_implicit(a->aggfilter);
		foreach_ptr(Expr, e, shared)
			if (!list_member(cur, e))
				shared = foreach_delete_current(shared, e);
		if (shared == NIL)
			return NIL;
	}
	return shared;
}

static bool
push_having_filter(Query *q)
{
	AggFilterCollect cx = {.q = q};
	List	   *shared,
			   *existing,
			   *add = NIL;

	if (q->commandType != CMD_SELECT || !q->hasAggs || q->havingQual == NULL ||
		q->groupClause == NIL || q->groupingSets != NIL || q->jointree == NULL ||
		q->hasSubLinks || q->hasWindowFuncs || q->hasTargetSRFs ||
		q->rowMarks != NIL || q->setOperations != NULL)
		return false;
	if (!query_quiet_for_filter_push(q))
		return false;
	collect_aggs_walker((Node *) q->targetList, &cx);
	if (!cx.bad)
		collect_aggs_walker(q->havingQual, &cx);
	if (cx.bad || cx.aggs == NIL)
		return false;
	shared = shared_filter_conjuncts(cx.aggs);
	if (shared == NIL || !having_rejects_empty(q->havingQual))
		return false;
	foreach_node(Aggref, a, cx.aggs)
	{
		List	   *keep = NIL;

		foreach_ptr(Expr, e, make_ands_implicit(a->aggfilter))
			if (!list_member(shared, e))
				keep = lappend(keep, e);
		a->aggfilter = keep == NIL ? NULL : make_ands_explicit(keep);
	}
	existing = make_ands_implicit((Expr *) q->jointree->quals);
	foreach_ptr(Expr, e, shared)
		if (!list_member(existing, e))
			add = lappend(add, copyObject(e));
	if (add != NIL)
		q->jointree->quals = (Node *) make_ands_explicit(list_concat(existing, add));
	return true;
}

static bool
walk_having_filters(Node *n, bool *found)
{
	if (n == NULL)
		return false;
	CHECK_FOR_INTERRUPTS();
	SIFT_SKIP_CONST_LIST(n, false);
	if (IsA(n, Query))
	{
		Query	   *q = (Query *) n;

		if (push_having_filter(q))
			*found = true;
		return query_tree_walker(q, walk_having_filters, found, 0);
	}
	return expression_tree_walker(n, walk_having_filters, found);
}

bool
sift_agg_having_filter_push(Query *q)
{
	bool		found = false;

	if (q->commandType == CMD_SELECT && q->rowMarks == NIL)
		walk_having_filters((Node *) q, &found);
	return found;
}
