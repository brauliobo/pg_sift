/*
 * agg/plan/mark_join.c - Mark-Join and correlated COUNT subquery unnesting (agg/plan/mark_join.h).
 */
#include "postgres.h"

#include "catalog/pg_aggregate_d.h"
#include "catalog/pg_namespace_d.h"
#include "catalog/pg_type_d.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/clauses.h"
#include "optimizer/optimizer.h"
#include "optimizer/tlist.h"
#include "parser/parse_clause.h"
#include "parser/parse_oper.h"
#include "parser/parsetree.h"
#include "rewrite/rewriteManip.h"
#include "utils/lsyscache.h"
#include "utils/typcache.h"

#include "agg/agg.h"
#include "agg/jsonpath.h"
#include "agg/plan/flat_rewrite.h"
#include "agg/plan/mark_join.h"
#include "agg/safety.h"

typedef struct MarkCtx
{
	Query	   *q;
	bool		apply;
	bool		changed;
	bool		in_where;
	bool		top_conj;		/* top-level AND conjunct of WHERE: PG already pulls up EXISTS / IN */
	bool		pos_bool;		/* strictly positive AND/OR context under WHERE: NULL and FALSE are equivalent */
	bool		negated;		/* inside NOT: NULL vs FALSE matters for ANY_SUBLINK */
	List	   *done;			/* pairs of (SubLink copy, replacement Node) */
} MarkCtx;

static RangeTblRef *
mk_rtref(Index rti)
{
	RangeTblRef *r = makeNode(RangeTblRef);

	r->rtindex = rti;
	return r;
}

static JoinExpr *
mk_left_join(Query *q, Node *rarg)
{
	RangeTblEntry *jrte = makeNode(RangeTblEntry);
	JoinExpr   *j = makeNode(JoinExpr);

	jrte->rtekind = RTE_JOIN;
	jrte->jointype = JOIN_LEFT;
	jrte->eref = makeAlias("unnamed_join", NIL);
	jrte->inFromCl = true;
	q->rtable = lappend(q->rtable, jrte);

	j->jointype = JOIN_LEFT;
	j->larg = list_length(q->jointree->fromlist) == 1
		? linitial(q->jointree->fromlist)
		: (Node *) makeFromExpr(q->jointree->fromlist, NULL);
	j->rarg = rarg;
	j->rtindex = list_length(q->rtable);
	return j;
}

static Node *
mk_not_null(Expr *e)
{
	NullTest   *nt = makeNode(NullTest);

	nt->arg = e;
	nt->nulltesttype = IS_NOT_NULL;
	nt->location = -1;
	return (Node *) nt;
}

static Node *
mk_coalesce_zero(Expr *e)
{
	CoalesceExpr *ce = makeNode(CoalesceExpr);
	Const	   *zero = makeConst(INT8OID, -1, InvalidOid, sizeof(int64), Int64GetDatum(0), false, true);

	ce->coalescetype = INT8OID;
	ce->coalescecollid = InvalidOid;
	ce->args = list_make2(e, zero);
	ce->location = -1;
	return (Node *) ce;
}

static bool
is_count_agg(const Aggref *a)
{
	char	   *name = get_func_name(a->aggfnoid);

	return name != NULL && strcmp(name, "count") == 0 && a->agglevelsup == 0 &&
		a->aggkind == AGGKIND_NORMAL && get_func_namespace(a->aggfnoid) == PG_CATALOG_NAMESPACE &&
		!contain_vars_of_level((Node *) a, 1);
}

/* Build grouped subquery over single-table sub with tie equalities (and optional extra IN-key equality) */
static List *
build_grouped_sub(Query *g, RangeTblEntry *rte, Index rti, List *eqs, List *rest,
				  Expr *extra_in, Expr *extra_out, Oid extra_op, Oid extra_coll, Var **mark_col)
{
	List	   *names = NIL;
	List	   *on = NIL;

	g->jointree->quals = rest == NIL ? NULL : (Node *) make_ands_explicit(rest);
	foreach_node(OpExpr, eq, eqs)
	{
		Var		   *in,
				   *out;
		SortGroupClause *sgc = makeNode(SortGroupClause);
		const int	resno = list_length(g->targetList) + 1;
		bool		inner_left;
		Node	   *inner,
				   *outer;
		TargetEntry *key;
		Expr	   *v;

		sift_agg_key_equality((Node *) eq, &in, &out);
		inner_left = strip_relabel(linitial(eq->args)) == (Node *) in;
		inner = list_nth(eq->args, !inner_left);
		outer = copyObject((Node *) list_nth(eq->args, inner_left));
		IncrementVarSublevelsUp(outer, -1, 1);
		key = makeTargetEntry((Expr *) copyObject(inner), resno, psprintf("mk%d", resno), false);
		g->targetList = lappend(g->targetList, key);
		get_sort_group_operators(exprType(inner), true, true, false, &sgc->sortop, &sgc->eqop, NULL, &sgc->hashable);
		assignSortGroupRef(key, g->targetList);
		sgc->tleSortGroupRef = key->ressortgroupref;
		g->groupClause = lappend(g->groupClause, sgc);
		v = (Expr *) makeVarFromTargetEntry(rti, key);
		on = lappend(on, make_opclause(eq->opno, BOOLOID, false, inner_left ? v : (Expr *) outer,
									   inner_left ? (Expr *) outer : v, InvalidOid, eq->inputcollid));
		if (*mark_col == NULL)
			*mark_col = (Var *) copyObject(v);
	}
	if (extra_in != NULL)
	{
		SortGroupClause *sgc = makeNode(SortGroupClause);
		const int	resno = list_length(g->targetList) + 1;
		TargetEntry *key = makeTargetEntry((Expr *) copyObject(extra_in), resno, psprintf("mk%d", resno), false);
		Expr	   *v;

		/* Exclude NULLs from IN-set so only matching non-NULL keys produce a mark */
		g->jointree->quals = (Node *) make_and_qual(g->jointree->quals, mk_not_null((Expr *) copyObject(extra_in)));
		g->targetList = lappend(g->targetList, key);
		get_sort_group_operators(exprType((Node *) extra_in), true, true, false, &sgc->sortop, &sgc->eqop, NULL, &sgc->hashable);
		assignSortGroupRef(key, g->targetList);
		sgc->tleSortGroupRef = key->ressortgroupref;
		g->groupClause = lappend(g->groupClause, sgc);
		v = (Expr *) makeVarFromTargetEntry(rti, key);
		on = lappend(on, make_opclause(extra_op, BOOLOID, false, (Expr *) copyObject(extra_out), v, InvalidOid, extra_coll));
		*mark_col = (Var *) copyObject(v);
	}
	foreach_node(TargetEntry, te, g->targetList)
		names = lappend(names, makeString(te->resname != NULL ? te->resname : psprintf("c%d", te->resno)));
	rte->rtekind = RTE_SUBQUERY;
	rte->subquery = g;
	rte->lateral = false;
	rte->eref = makeAlias("sift_mark", names);
	rte->inFromCl = true;
	return on;
}

static bool
can_group_eq(Oid typid, Oid opno, Oid opcoll, Oid inner_coll)
{
	TypeCacheEntry *tc = lookup_type_cache(typid, TYPECACHE_EQ_OPR | TYPECACHE_LT_OPR);

	if (!OidIsValid(tc->eq_opr) || !OidIsValid(tc->lt_opr))
		return false;
	if (OidIsValid(opcoll) && opcoll != inner_coll)
		return false;
	return equality_ops_are_compatible(opno, tc->eq_opr);
}

static bool
ties_groupable(const List *eqs)
{
	foreach_node(OpExpr, eq, eqs)
	{
		Var		   *in,
				   *out;
		bool		inner_left;
		Node	   *inner;

		sift_agg_key_equality((Node *) eq, &in, &out);
		inner_left = strip_relabel(linitial(eq->args)) == (Node *) in;
		inner = list_nth(eq->args, !inner_left);
		if (!can_group_eq(exprType(inner), eq->opno, eq->inputcollid, exprCollation(inner)))
			return false;
	}
	return true;
}

/* Check if ANY_SUBLINK (x IN (SELECT y FROM t ...)) can be mark-join unnested */
static bool
can_mark_in(const MarkCtx *mc, const SubLink *sl, List **eqs, List **rest,
			Expr **in_expr, Expr **out_expr, Oid *opno, Oid *coll)
{
	const Query *s = (const Query *) sl->subselect;
	const OpExpr *op = (const OpExpr *) sl->testexpr;
	Node	   *lhs,
			   *rhs;
	TargetEntry *te;
	Oid			lt,
				rt;

	if (sl->subLinkType != ANY_SUBLINK || mc->top_conj || !mc->in_where || !mc->pos_bool || mc->negated)
		return false;
	if (!IsA(op, OpExpr) || list_length(op->args) != 2 || !IsA(lsecond(op->args), Param))
		return false;
	if (!sift_agg_one_table(s) || s->groupClause != NIL || s->hasAggs || list_length(s->targetList) != 1)
		return false;
	te = linitial_node(TargetEntry, s->targetList);
	if (te->resjunk || contain_vars_of_level((Node *) te->expr, 1) ||
		contain_volatile_functions((Node *) te->expr) || agg_node_may_raise((Node *) te->expr))
		return false;
	lhs = linitial(op->args);
	rhs = (Node *) te->expr;
	if (contain_volatile_functions(lhs) || checkExprHasSubLink(lhs) ||
		!contain_vars_of_level(lhs, 0) || agg_node_may_raise(lhs))
		return false;
	lt = exprType(lhs);
	rt = exprType(rhs);
	if (!op_hashjoinable(op->opno, lt) || !op_strict(op->opno))
		return false;
	if (!can_group_eq(rt, op->opno, op->inputcollid, exprCollation(rhs)))
		return false;
	if (contain_vars_of_level((Node *) s->jointree->quals, 1))
	{
		if (!sift_agg_split_ties(s, eqs, rest) || !ties_groupable(*eqs))
			return false;
	}
	else
	{
		*eqs = NIL;
		*rest = s->jointree->quals != NULL ? make_ands_implicit((Expr *) s->jointree->quals) : NIL;
	}
	*in_expr = (Expr *) rhs;
	*out_expr = (Expr *) lhs;
	*opno = op->opno;
	*coll = op->inputcollid;
	return true;
}

static Node *
unnest_exists(MarkCtx *mc, SubLink *sl, List *eqs, List *rest)
{
	Query	   *q = mc->q;
	Query	   *g = copyObject((Query *) sl->subselect);
	RangeTblEntry *rte = makeNode(RangeTblEntry);
	const Index rti = list_length(q->rtable) + 1;
	Var		   *mark = NULL;
	JoinExpr   *j;

	g->targetList = NIL;
	rte->alias = makeAlias("sift_mark", NIL);
	q->rtable = lappend(q->rtable, rte);
	j = mk_left_join(q, (Node *) mk_rtref(rti));
	j->quals = (Node *) make_ands_explicit(build_grouped_sub(g, rte, rti, eqs, rest, NULL, NULL, InvalidOid, InvalidOid, &mark));
	q->jointree->fromlist = list_make1(j);
	mark->varnullingrels = bms_make_singleton(j->rtindex);
	mc->changed = true;
	return mk_not_null((Expr *) mark);
}

static Node *
unnest_in(MarkCtx *mc, SubLink *sl, List *eqs, List *rest, Expr *in_expr, Expr *out_expr, Oid opno, Oid coll)
{
	Query	   *q = mc->q;
	Query	   *g = copyObject((Query *) sl->subselect);
	RangeTblEntry *rte = makeNode(RangeTblEntry);
	const Index rti = list_length(q->rtable) + 1;
	Var		   *mark = NULL;
	JoinExpr   *j;

	g->targetList = NIL;
	rte->alias = makeAlias("sift_mark", NIL);
	q->rtable = lappend(q->rtable, rte);
	j = mk_left_join(q, (Node *) mk_rtref(rti));
	j->quals = (Node *) make_ands_explicit(build_grouped_sub(g, rte, rti, eqs, rest, in_expr, out_expr, opno, coll, &mark));
	q->jointree->fromlist = list_make1(j);
	mark->varnullingrels = bms_make_singleton(j->rtindex);
	mc->changed = true;
	return mk_not_null((Expr *) mark);
}

static Node *
unnest_count(MarkCtx *mc, SubLink *sl, List *eqs, List *rest)
{
	Query	   *q = mc->q;
	Query	   *g = copyObject((Query *) sl->subselect);
	RangeTblEntry *rte = makeNode(RangeTblEntry);
	const Index rti = list_length(q->rtable) + 1;
	Var		   *mark = NULL;
	Var		   *cnt;
	JoinExpr   *j;

	rte->alias = makeAlias("sift_cnt", NIL);
	q->rtable = lappend(q->rtable, rte);
	j = mk_left_join(q, (Node *) mk_rtref(rti));
	j->quals = (Node *) make_ands_explicit(build_grouped_sub(g, rte, rti, eqs, rest, NULL, NULL, InvalidOid, InvalidOid, &mark));
	q->jointree->fromlist = list_make1(j);
	if (g->targetList == NIL)
		return (Node *) sl;
	cnt = makeVarFromTargetEntry(rti, linitial_node(TargetEntry, g->targetList));
	cnt->varnullingrels = bms_make_singleton(j->rtindex);
	mc->changed = true;
	return mk_coalesce_zero((Expr *) cnt);
}

static Node *
mark_mutator(Node *n, MarkCtx *mc)
{
	if (n == NULL || IsA(n, Query))
		return n;

	/* Implicit AND list (jointree->quals) preserves top_conj for each top-level conjunct */
	if (IsA(n, List))
		return expression_tree_mutator(n, mark_mutator, mc);

	/* Preserve top_conj across AND; keep pos_bool only across AND/OR under WHERE */
	if (IsA(n, BoolExpr))
	{
		BoolExpr   *be = (BoolExpr *) n;
		const bool	saved_top = mc->top_conj;
		const bool	saved_pos = mc->pos_bool;
		const bool	saved_neg = mc->negated;
		Node	   *r;

		if (be->boolop == AND_EXPR)
			r = expression_tree_mutator(n, mark_mutator, mc);
		else if (be->boolop == NOT_EXPR)
		{
			/* Top-level NOT EXISTS stays for PG anti-join; NOT inside OR becomes mark-join; NOT breaks 3VL equivalence for IN */
			mc->negated = !saved_neg;
			mc->pos_bool = false;
			r = expression_tree_mutator(n, mark_mutator, mc);
			mc->negated = saved_neg;
			mc->pos_bool = saved_pos;
		}
		else
		{
			/* OR_EXPR: neither EXISTS nor IN can be pulled up by PG -> unnest via Mark-Join! */
			mc->top_conj = false;
			r = expression_tree_mutator(n, mark_mutator, mc);
			mc->top_conj = saved_top;
		}
		return r;
	}

	if (IsA(n, SubLink))
	{
		SubLink    *sl = (SubLink *) n;
		const Query *s = (const Query *) sl->subselect;
		List	   *eqs = NIL,
				   *rest = NIL;
		Expr	   *in_e = NULL,
				   *out_e = NULL;
		Oid			opno = InvalidOid,
					coll = InvalidOid;

		if (sl->subLinkType != ANY_SUBLINK || (mc->in_where && !mc->top_conj && mc->pos_bool && !mc->negated))
			for (int i = 0; i < list_length(mc->done); i += 2)
				if (equal(n, list_nth(mc->done, i)))
					return copyObject(list_nth(mc->done, i + 1));

		/* 1. Non-top-level EXISTS / NOT EXISTS (inside OR / CASE) -> Mark-Join */
		if (sl->subLinkType == EXISTS_SUBLINK && mc->in_where && !mc->top_conj &&
			sift_agg_one_table(s) && s->groupClause == NIL && !s->hasAggs &&
			sift_agg_split_ties(s, &eqs, &rest) && ties_groupable(eqs))
		{
			Node	   *r;

			if (!mc->apply)
				return mc->changed = true, n;
			mc->done = lappend(mc->done, copyObject(n));
			r = unnest_exists(mc, sl, eqs, rest);
			mc->done = lappend(mc->done, r);
			return r;
		}

		/* 2. Non-top-level IN (SELECT ...) inside OR -> Mark-Join */
		if (can_mark_in(mc, sl, &eqs, &rest, &in_e, &out_e, &opno, &coll))
		{
			Node	   *r;

			if (!mc->apply)
				return mc->changed = true, n;
			mc->done = lappend(mc->done, copyObject(n));
			r = unnest_in(mc, sl, eqs, rest, in_e, out_e, opno, coll);
			mc->done = lappend(mc->done, r);
			return r;
		}

		/* 3. Correlated (SELECT count(...) FROM t WHERE t.k = outer.k) -> LEFT JOIN + COALESCE(c, 0) */
		if (sl->subLinkType == EXPR_SUBLINK && sift_agg_one_table(s) && s->groupClause == NIL &&
			s->hasAggs && list_length(s->targetList) == 1 &&
			IsA(linitial_node(TargetEntry, s->targetList)->expr, Aggref) &&
			is_count_agg((const Aggref *) linitial_node(TargetEntry, s->targetList)->expr) &&
			!agg_node_may_raise((Node *) s->targetList) && sift_agg_split_ties(s, &eqs, &rest) && ties_groupable(eqs))
		{
			Node	   *r;

			if (!mc->apply)
				return mc->changed = true, n;
			mc->done = lappend(mc->done, copyObject(n));
			r = unnest_count(mc, sl, eqs, rest);
			mc->done = lappend(mc->done, r);
			return r;
		}
		return n;
	}

	{
		const bool	saved_top = mc->top_conj;
		const bool	saved_pos = mc->pos_bool;
		Node	   *r;

		mc->top_conj = false;
		mc->pos_bool = false;
		r = expression_tree_mutator(n, mark_mutator, mc);
		mc->top_conj = saved_top;
		mc->pos_bool = saved_pos;
		return r;
	}
}

static bool
unnest_level(Query *q, bool apply)
{
	MarkCtx		mc = {.q = q, .apply = apply};
	bool		flat;

	if (q->commandType != CMD_SELECT || !q->hasSubLinks || q->jointree == NULL || q->jointree->fromlist == NIL ||
		q->groupingSets != NIL || q->hasWindowFuncs || q->hasTargetSRFs || q->setOperations != NULL || q->rowMarks != NIL)
		return false;
	flat = !q->hasAggs && q->groupClause == NIL;
	mc.in_where = true;
	mc.top_conj = true;
	mc.pos_bool = true;
	q->jointree->quals = mark_mutator(q->jointree->quals, &mc);
	mc.in_where = false;
	mc.top_conj = false;
	mc.pos_bool = false;
	if (flat)
		q->targetList = (List *) mark_mutator((Node *) q->targetList, &mc);
	return mc.changed;
}

typedef struct MarkWalk
{
	bool		apply;
	bool		found;
} MarkWalk;

static bool
mark_query_walker(Node *n, MarkWalk *w)
{
	if (n == NULL)
		return false;
	SIFT_SKIP_CONST_LIST(n, false);
	if (!IsA(n, Query))
		return expression_tree_walker(n, mark_query_walker, w);
	w->found |= unnest_level((Query *) n, w->apply);
	return query_tree_walker((Query *) n, mark_query_walker, w, 0);
}

bool
sift_agg_mark_join_unnest(Query *q, bool apply)
{
	MarkWalk	w = {.apply = apply};

	if (q->commandType != CMD_SELECT || q->rowMarks != NIL || agg_query_reads_rls(q))
		return false;
	mark_query_walker((Node *) q, &w);
	return w.found;
}
