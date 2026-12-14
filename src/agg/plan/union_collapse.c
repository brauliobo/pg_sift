#include "postgres.h"

#include "catalog/pg_class_d.h"
#include "catalog/pg_inherits.h"
#include "catalog/pg_operator_d.h"
#include "catalog/pg_type_d.h"
#include "miscadmin.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/clauses.h"
#include "optimizer/optimizer.h"
#include "optimizer/prep.h"
#include "parser/parsetree.h"
#include "rewrite/rewriteManip.h"
#include "utils/date.h"
#include "utils/fmgroids.h"
#include "utils/lsyscache.h"
#include "utils/rangetypes.h"
#include "utils/timestamp.h"
#include "utils/typcache.h"

#include "agg/call_raises.h"
#include "agg/jsonb_check.h"
#include "agg/plan_id.h"
#include "agg/plan/ast.h"
#include "agg/plan/qual.h"
#include "agg/plan/union_collapse.h"
#include "agg/safety.h"
#include "agg/source_rel.h"

typedef struct UnionArm
{
	Query	   *query;
	List	   *quals;
	List	   *values;
} UnionArm;

typedef struct UnionCollapse
{
	UnionArm   *arms;
	Expr	  **exprs;
	Expr	  **column;
	int			narms;
	Var		   *date;
	Var		   *branch;
	Index		values_rti;
	RangeTblEntry *values;
} UnionCollapse;

static bool
plain_select(const Query *q)
{
	return q->commandType == CMD_SELECT && q->jointree != NULL &&
		!q->hasAggs && q->groupClause == NIL && q->groupingSets == NIL && q->havingQual == NULL &&
		!q->hasWindowFuncs && !q->hasTargetSRFs && q->distinctClause == NIL && q->sortClause == NIL &&
		q->limitCount == NULL && q->limitOffset == NULL && q->cteList == NIL &&
		q->rowMarks == NIL && !q->hasModifyingCTE && !q->hasRowSecurity;
}

static bool
collect_arms(UnionCollapse *u, const Query *set, Node *n, int capacity)
{
	const SetOperationStmt *op;

	check_stack_depth();
	if (IsA(n, RangeTblRef))
	{
		const RangeTblEntry *rte = rt_fetch(castNode(RangeTblRef, n)->rtindex, set->rtable);
		Query	   *q = rte->subquery;

		if (u->narms == capacity || rte->rtekind != RTE_SUBQUERY || rte->security_barrier ||
			q->setOperations != NULL || !plain_select(q) || sift_agg_has_outer_vars((Node *) q, 0) ||
			contain_volatile_functions((Node *) q))
			return false;
		u->arms[u->narms++] = (UnionArm) {.query = q, .quals = sift_agg_conjuncts((Expr *) q->jointree->quals)};
		return true;
	}
	if (!IsA(n, SetOperationStmt))
		return false;
	op = castNode(SetOperationStmt, n);
	return op->op == SETOP_UNION && op->all && collect_arms(u, set, op->larg, capacity) && collect_arms(u, set, op->rarg, capacity);
}

static bool
matching_inputs(const UnionCollapse *u, const List *parents)
{
	Query	   *first = u->arms[0].query;
	Query		input = *first;
	FromExpr	sources = *first->jointree;

	foreach_node(RangeTblEntry, rte, first->rtable)
	{
		if (rte->securityQuals != NIL || rte->tablesample != NULL || rte->security_barrier)
			return false;
		if (rte->rtekind == RTE_RELATION && rte->relkind == RELKIND_FOREIGN_TABLE)
			return false;
	}
	for (int i = 0; i < u->narms; i++)
	{
		Query	   *q = u->arms[i].query;

		if (!equal(q->rtable, first->rtable) || !equal(q->rteperminfos, first->rteperminfos) ||
			!equal(q->jointree->fromlist, first->jointree->fromlist))
			return false;
	}
	input.targetList = NIL;
	sources.quals = NULL;
	input.jointree = &sources;
	return !agg_cte_body_expr_may_raise_stack(parents, NULL, (Node *) &input, NIL, false);
}

static List *
common_quals(UnionCollapse *u)
{
	List	   *common = NIL;

	foreach_ptr(Node, qual, list_copy(u->arms[0].quals))
	{
		bool		shared = true;

		for (int i = 1; i < u->narms && shared; i++)
			shared = list_member(u->arms[i].quals, qual);
		if (!shared)
			continue;
		common = lappend(common, qual);
		for (int i = 0; i < u->narms; i++)
			u->arms[i].quals = list_delete(u->arms[i].quals, qual);
	}
	return common;
}

static bool
date_operand(UnionCollapse *u, const Query *q, Node *n)
{
	Var		   *v;
	const RangeTblEntry *rte;

	if (!IsA(n, Var))
		return false;
	v = castNode(Var, n);
	if (v->vartype != DATEOID || v->varlevelsup != 0 || v->varattno <= 0)
		return false;
	if (u->date != NULL)
		return equal(u->date, v);
	rte = rt_fetch(v->varno, q->rtable);
	if (rte->rtekind != RTE_RELATION || !sift_agg_rel_scannable(rte->relid))
		return false;
	u->date = v;
	return true;
}

static Const *
arm_range(UnionCollapse *u, const UnionArm *arm, TypeCacheEntry *tc)
{
	RangeBound	lower = {.infinite = true, .lower = true};
	RangeBound	upper = {.infinite = true};
	bool		empty;
	RangeType  *range;

	if (arm->quals == NIL || list_length(arm->quals) > 2)
		return NULL;
	foreach_ptr(Node, n, arm->quals)
	{
		OpExpr	   *op;
		Const	   *c;
		Node	   *left, *right;
		Oid			fn;

		if (!IsA(n, OpExpr))
			return NULL;
		op = castNode(OpExpr, n);
		if (list_length(op->args) != 2)
			return NULL;
		left = linitial(op->args);
		right = lsecond(op->args);
		fn = get_opcode(IsA(left, Const) ? get_commutator(op->opno) : op->opno);
		if (IsA(left, Const))
		{
			Node	   *swap = left;

			left = right;
			right = swap;
		}
		if (!IsA(right, Const) || !date_operand(u, arm->query, left))
			return NULL;
		c = castNode(Const, right);
		if (c->constisnull)
			return NULL;
		if (fn == F_ELEM_CONTAINED_BY_RANGE && c->consttype == DATERANGEOID && list_length(arm->quals) == 1)
			return c;
		if (c->consttype != DATEOID)
			return NULL;
		if (fn == F_DATE_GE || fn == F_DATE_GT || fn == F_DATE_EQ)
		{
			if (!lower.infinite)
				return NULL;
			lower = (RangeBound) {.val = c->constvalue, .inclusive = fn != F_DATE_GT, .lower = true};
		}
		if (fn == F_DATE_LE || fn == F_DATE_LT || fn == F_DATE_EQ)
		{
			if (!upper.infinite)
				return NULL;
			upper = (RangeBound) {.val = c->constvalue, .inclusive = fn != F_DATE_LT};
		}
		if (fn != F_DATE_GE && fn != F_DATE_GT && fn != F_DATE_LE && fn != F_DATE_LT && fn != F_DATE_EQ)
			return NULL;
	}

	/* Skip canonicalization so advancing an inclusive bound cannot overflow the last finite date. */
	empty = !lower.infinite && !upper.infinite &&
		(int64) DatumGetDateADT(lower.val) + !lower.inclusive > (int64) DatumGetDateADT(upper.val) - !upper.inclusive;
	range = range_serialize(tc, &lower, &upper, empty, NULL);
	return makeConst(DATERANGEOID, -1, InvalidOid, -1, RangeTypePGetDatum(range), false, false);
}

static Var *
values_column(UnionCollapse *u, const char *name, Expr **exprs)
{
	RangeTblEntry *rte = u->values;
	const Oid	type = exprType((Node *) exprs[0]);
	const int32	mod = exprTypmod((Node *) exprs[0]);
	const Oid	coll = exprCollation((Node *) exprs[0]);

	rte->eref->colnames = lappend(rte->eref->colnames, makeString(pstrdup(name)));
	rte->coltypes = lappend_oid(rte->coltypes, type);
	rte->coltypmods = lappend_int(rte->coltypmods, mod);
	rte->colcollations = lappend_oid(rte->colcollations, coll);
	for (int i = 0; i < u->narms; i++)
		u->arms[i].values = lappend(u->arms[i].values, exprs[i]);
	return makeVar(u->values_rti, list_length(rte->coltypes), type, mod, coll, 0);
}

static Const *
branch_number(int i)
{
	return makeConst(INT4OID, -1, InvalidOid, sizeof(int32), Int32GetDatum(i), false, true);
}

static Expr *
branch_case(UnionCollapse *u, Expr **exprs)
{
	CaseExpr   *c = makeNode(CaseExpr);

	if (u->branch == NULL)
	{
		for (int i = 0; i < u->narms; i++)
			u->column[i] = (Expr *) branch_number(i);
		u->branch = values_column(u, "_bid", u->column);
	}
	c->casetype = exprType((Node *) exprs[0]);
	c->casecollid = exprCollation((Node *) exprs[0]);
	c->location = -1;
	c->defresult = (Expr *) makeNullConst(c->casetype, exprTypmod((Node *) exprs[0]), c->casecollid);
	for (int i = 0; i < u->narms; i++)
	{
		CaseWhen   *when = makeNode(CaseWhen);

		when->expr = make_opclause(Int4EqualOperator, BOOLOID, false, (Expr *) copyObject(u->branch),
								  (Expr *) branch_number(i), InvalidOid, InvalidOid);
		when->result = exprs[i];
		when->location = -1;
		c->args = lappend(c->args, when);
	}
	return (Expr *) c;
}

static OpExpr *
date_shift(Expr *expr)
{
	FuncExpr   *cast;
	OpExpr	   *op;

	if (!IsA(expr, FuncExpr))
		return NULL;
	cast = castNode(FuncExpr, expr);
	if (cast->funcid != F_DATE_TIMESTAMP || list_length(cast->args) != 1 || !IsA(linitial(cast->args), OpExpr))
		return NULL;
	op = linitial_node(OpExpr, cast->args);
	if (get_opcode(op->opno) != F_DATE_PL_INTERVAL || list_length(op->args) != 2 ||
		!IsA(lsecond(op->args), Const))
		return NULL;
	return op;
}

static Expr *
with_shift(Expr *wrapper, Expr *base, Expr *shift)
{
	FuncExpr   *cast = copyObject(castNode(FuncExpr, wrapper));

	linitial_node(OpExpr, cast->args)->args = list_make2(base, shift);
	return (Expr *) cast;
}

static Expr *
shifted_column(UnionCollapse *u, Expr **exprs, const char *name)
{
	Expr	   *wrapper = NULL;
	Expr	   *base = NULL;
	Expr	  **shifts = u->column;

	for (int i = 0; i < u->narms && wrapper == NULL; i++)
	{
		const OpExpr *op = date_shift(exprs[i]);

		if (op != NULL)
		{
			wrapper = exprs[i];
			base = linitial(op->args);
		}
	}
	if (wrapper == NULL)
		return NULL;
	for (int i = 0; i < u->narms; i++)
	{
		const OpExpr *op = date_shift(exprs[i]);

		if (equal(exprs[i], base))
		{
			Interval   *zero = palloc0(sizeof(Interval));

			shifts[i] = (Expr *) makeConst(INTERVALOID, -1, InvalidOid, sizeof(Interval), PointerGetDatum(zero), false, false);
			/* A date can be representable even when its conversion to timestamp is not. */
			if (agg_query_expr_may_raise(u->arms[i].query, (Node *) with_shift(wrapper, base, shifts[i])))
				return NULL;
		}
		else if (op != NULL && equal(linitial(op->args), base))
			shifts[i] = lsecond(op->args);
		else
			return NULL;
	}
	return with_shift(wrapper, base, (Expr *) values_column(u, name, shifts));
}

static bool
column_type(const Expr *e, const SetOperationStmt *set, int col)
{
	return exprType((const Node *) e) == list_nth_oid(set->colTypes, col) &&
		exprTypmod((const Node *) e) == list_nth_int(set->colTypmods, col) &&
		exprCollation((const Node *) e) == list_nth_oid(set->colCollations, col);
}

static Expr *
merge_column(UnionCollapse *u, const SetOperationStmt *set, int col, Node *guard, const List *parents)
{
	Expr	  **exprs = u->exprs;
	Expr	  **constants = u->column;
	bool		identical = true, uniform_values = true;
	char		name[32];

	for (int i = 0; i < u->narms; i++)
	{
		Query	   *q = u->arms[i].query;
		TargetEntry *te = list_nth_node(TargetEntry, q->targetList, col);
		Expr	   *e = te->expr;

		if (te->resjunk || !column_type(e, set, col) || agg_cte_body_expr_may_raise_stack(parents, q, (Node *) e, NIL, true))
			return NULL;
		exprs[i] = e;
		identical &= equal(e, exprs[0]);
		if (!IsA(e, Const) && !IsA(e, Param) && !contain_var_clause((Node *) e) && !checkExprHasSubLink((Node *) e) &&
			!contain_mutable_functions((Node *) e) && !agg_query_qual_may_raise(q, (Node *) e))
			e = (Expr *) eval_const_expressions(NULL, (Node *) e);
		constants[i] = e;
		uniform_values &= (IsA(e, Const) || (IsA(e, Param) && castNode(Param, e)->paramkind == PARAM_EXTERN)) &&
			column_type(e, set, col);
	}
	if (identical)
	{
		/* A pulled-up outer filter can evaluate this before the join or its WHERE. */
		if (agg_cte_body_expr_may_raise_stack(parents, u->arms[0].query, (Node *) exprs[0], NIL, false))
			return (Expr *) sift_agg_case_when(guard, (Node *) exprs[0]);
		return exprs[0];
	}
	snprintf(name, sizeof(name), "_out%d", col + 1);
	if (uniform_values)
		return (Expr *) values_column(u, name, constants);
	if (list_nth_oid(set->colTypes, col) == DATEOID)
	{
		Expr	   *shift = shifted_column(u, exprs, name);

		if (shift != NULL)
			return shift;
	}
	return branch_case(u, exprs);
}

static bool
inner_sources(const Node *n)
{
	check_stack_depth();
	if (IsA(n, RangeTblRef))
		return true;
	if (IsA(n, JoinExpr))
	{
		const JoinExpr *j = sift_cast_const(JoinExpr, n);

		return j->jointype == JOIN_INNER && inner_sources(j->larg) && inner_sources(j->rarg);
	}
	return false;
}

static bool
raises_at_join(const FromExpr *from, const Relids relids)
{
	Relids		sources;
	bool		match;

	foreach_ptr(Node, n, from->fromlist)
		if (!inner_sources(n))
			return false;
	/* A filter evaluated at an earlier join can raise before other inputs discard the row. */
	sources = get_relids_in_jointree((Node *) from, false, false);
	match = bms_equal(relids, sources);
	bms_free(sources);
	return match;
}

static bool
fact_membership_sublink(const List *parents, Query *arm, Node *n, Index fact)
{
	const SubLink *sl = IsA(n, SubLink) ? (const SubLink *) n : NULL;
	Relids		r;
	bool		ok;

	if (sl == NULL || sl->subLinkType != ANY_SUBLINK || contain_volatile_functions(n) ||
		agg_cte_body_expr_may_raise_stack(parents, arm, n, NIL, false))
		return false;
	r = pull_varnos_of_level(NULL, sl->testexpr, 0);
	ok = bms_membership(r) == BMS_SINGLETON && bms_singleton_member(r) == fact;
	bms_free(r);
	return ok;
}

static bool
guarded_quals(const List *parents, Query *arm, List **common, Node *range, Index fact, Oid *raising_rel, bool *need_exact)
{
	List	   *quiet = NIL,
			   *guard_quals = NIL;
	Node	   *raising = NULL;

	*need_exact = false;
	foreach_ptr(Node, qual, *common)
	{
		if (!agg_cte_body_expr_may_raise_stack(parents, arm, qual, NIL, false))
			quiet = lappend(quiet, qual);
		else if (raising != NULL)
			return false;
		else
			raising = qual;
	}
	if (raising != NULL)
	{
		const RangeTblEntry *rte = rt_fetch(fact, arm->rtable);
		const Relids relids = pull_varnos_of_level(NULL, raising, 0);
		const bool	at_join = bms_membership(relids) == BMS_MULTIPLE;
		Node	   *guard;

		if (rte->relkind == RELKIND_PARTITIONED_TABLE || (rte->inh && has_subclass(rte->relid)) ||
			!bms_is_member(fact, relids) || (at_join && !raises_at_join(arm->jointree, relids)))
			return false;
		foreach_ptr(Node, n, quiet)
		{
			const NullTest *test = IsA(n, NullTest) ? (const NullTest *) n : NULL;
			const Node *arg = test != NULL && !test->argisrow ? (const Node *) test->arg : n;
			const Var  *v = sift_agg_plain_var(arg);

			if (v != NULL && v->varno == fact)
				guard_quals = lappend(guard_quals, n);
			else if (fact_membership_sublink(parents, arm, n, fact))
				*need_exact = true;
			else
				return false;
		}
		guard = make_and_qual(range, (Node *) make_ands_explicit(guard_quals));
		quiet = lappend(quiet, sift_agg_case_when(guard, raising));
		*raising_rel = rte->relid;
	}
	*common = quiet;
	return true;
}

typedef struct UnionWalk
{
	List	   *parents;
	bool		changed;
	bool		checked_aggs, aggs_raise;
	bool		exact_safe;
	List	   *raising_rels;
	int			ref_delta;
	int			ref_depth;
} UnionWalk;

static bool raising_filter_safe(UnionWalk *w, Oid raising_rel, const UnionCollapse *u, bool need_exact, bool *exact_safe);

static Query *
collapse_union(Query *q, const List *parents, Oid *raising_rel, UnionWalk *w)
{
	UnionCollapse u = {0};
	const SetOperationStmt *set;
	TypeCacheEntry *tc;
	List	   *stack, *quals, *bounds = NIL, *outputs = NIL, *from;
	Var		   *range_col;
	Expr	   *contains;
	Node	   *guard, *range_qual;
	Query	   *first, *body;
	FromExpr   *common;
	bool		has_sublinks = false;
	bool		has_rows = false,
				need_exact = false,
				exact_safe = false;
	int			ncols;
	const int	nrtes = list_length(q->rtable);

	if (q->setOperations == NULL || !plain_select(q) || q->rteperminfos != NIL ||
		q->jointree->fromlist != NIL || q->jointree->quals != NULL || nrtes < 2)
		return NULL;
	u.arms = palloc_array(UnionArm, nrtes);
	if (!collect_arms(&u, q, q->setOperations, nrtes) || u.narms != nrtes)
		return NULL;
	stack = lappend(list_copy(parents), q);
	if (!matching_inputs(&u, stack))
		return NULL;
	set = castNode(SetOperationStmt, q->setOperations);
	ncols = list_length(set->colTypes);
	quals = common_quals(&u);
	tc = lookup_type_cache(DATERANGEOID, TYPECACHE_RANGE_INFO);
	u.exprs = palloc_array(Expr *, u.narms);
	u.column = palloc_array(Expr *, u.narms);
	for (int i = 0; i < u.narms; i++)
	{
		UnionArm   *arm = &u.arms[i];
		Const	   *range = arm_range(&u, arm, tc);

		if (range == NULL || list_length(arm->query->targetList) != ncols)
			return NULL;
		has_rows |= !RangeIsEmpty(DatumGetRangeTypeP(range->constvalue));
		u.column[i] = (Expr *) range;
		bounds = lappend(bounds, make_ands_explicit(arm->quals));
		has_sublinks |= arm->query->hasSubLinks;
	}
	if (!has_rows)
		return NULL;
	first = u.arms[0].query;
	u.values = makeNode(RangeTblEntry);
	u.values->rtekind = RTE_VALUES;
	u.values->eref = makeAlias("_sift_ub", NIL);
	u.values->inFromCl = true;
	u.values_rti = list_length(first->rtable) + 1;
	range_col = values_column(&u, "_rng", u.column);
	contains = make_opclause(OID_RANGE_ELEM_CONTAINED_OP, BOOLOID, false,
							 (Expr *) copyObject(u.date), (Expr *) range_col, InvalidOid, InvalidOid);
	range_qual = (Node *) make_orclause(bounds);
	if (!guarded_quals(stack, first, &quals, range_qual, u.date->varno, raising_rel, &need_exact))
		return NULL;
	if (OidIsValid(*raising_rel) && !raising_filter_safe(w, *raising_rel, &u, need_exact, &exact_safe))
		return NULL;
	if (exact_safe)
	{
		*raising_rel = InvalidOid;
		w->exact_safe = true;
	}
	common = makeFromExpr(first->jointree->fromlist, (Node *) make_ands_explicit(quals));
	guard = make_and_qual(range_qual, agg_inner_quals((Node *) common));

	foreach_node(TargetEntry, tle, q->targetList)
	{
		TargetEntry *te = copyObject(tle);
		const int	col = te->resno - 1;

		if (te->resjunk || col < 0 || col >= ncols)
			return NULL;
		te->expr = merge_column(&u, set, col, guard, stack);
		if (te->expr == NULL || !column_type(te->expr, set, col))
			return NULL;
		outputs = lappend(outputs, te);
	}
	list_free(stack);
	for (int i = 0; i < u.narms; i++)
		u.values->values_lists = lappend(u.values->values_lists, u.arms[i].values);

	body = makeNode(Query);
	*body = *q;
	/* The surviving range table belongs to the first arm. */
	body->queryId = first->queryId;
	body->setOperations = NULL;
	body->rteperminfos = first->rteperminfos;
	body->rtable = lappend(list_copy(first->rtable), u.values);
	body->targetList = outputs;
	body->hasSubLinks = has_sublinks;

	from = first->jointree->fromlist;
	if (list_length(from) == 1)
	{
		JoinExpr   *join = makeNode(JoinExpr);
		RangeTblEntry *rte = makeNode(RangeTblEntry);

		rte->rtekind = RTE_JOIN;
		rte->jointype = JOIN_INNER;
		rte->eref = makeAlias("unnamed_join", NIL);
		rte->inFromCl = true;
		body->rtable = lappend(body->rtable, rte);
		join->jointype = JOIN_INNER;
		join->larg = linitial(from);
		join->rarg = (Node *) sift_agg_rtr(u.values_rti);
		join->quals = (Node *) contains;
		join->rtindex = list_length(body->rtable);
		from = list_make1(join);
	}
	else
	{
		from = lappend(list_copy(from), sift_agg_rtr(u.values_rti));
		quals = lappend(quals, contains);
	}
	quals = lappend(quals, range_qual);
	body->jointree = makeFromExpr(from, (Node *) make_ands_explicit(quals));

	body = copyObject(body);
	IncrementVarSublevelsUp((Node *) body, -1, 1);
	return body;
}

static bool
query_aggs_may_raise(Node *n, void *context)
{
	if (n == NULL)
		return false;
	if (IsA(n, Query))
	{
		Query	   *q = castNode(Query, n);

		return (q->hasAggs && agg_query_aggs_may_raise(q)) ||
			query_tree_walker(q, query_aggs_may_raise, context, QTW_IGNORE_JOINALIASES);
	}
	return expression_tree_walker(n, query_aggs_may_raise, context);
}

/* Collapsing branches can interleave rows that originally reached a raising aggregate first. */
static bool
raising_filter_safe(UnionWalk *w, Oid raising_rel, const UnionCollapse *u, bool need_exact, bool *exact_safe)
{
	Query	   *top = linitial_node(Query, w->parents);

	*exact_safe = false;
	if (!w->checked_aggs)
	{
		w->aggs_raise = query_aggs_may_raise((Node *) top, NULL);
		w->checked_aggs = true;
	}
	if (!w->aggs_raise && !need_exact)
		return true;
	if (u != NULL && u->narms > 0 && u->date != NULL &&
		sift_agg_rel_exact_bounded(raising_rel, u->date->varno, u->arms[0].query,
								   u->arms[0].query->jointree != NULL ? u->arms[0].query->jointree->quals : NULL,
								   top))
		return (*exact_safe = true), true;
	return false;
}

static bool
walk_union_ctes(Node *n, UnionWalk *w)
{
	if (n == NULL)
		return false;
	if (IsA(n, Query))
	{
		Query	   *q = castNode(Query, n);

		check_stack_depth();
		w->parents = lappend(w->parents, q);
		if (w->ref_delta == 0)
		{
			foreach_node(CommonTableExpr, cte, q->cteList)
			{
				Query	   *body;
				Oid			raising_rel = InvalidOid;

				if (cte->cterecursive || cte->cterefcount == 0 || !IsA(cte->ctequery, Query))
					continue;
				body = collapse_union(castNode(Query, cte->ctequery), w->parents, &raising_rel, w);
				if (body == NULL)
					continue;

				/* Removing a set-operation level also removes the repeated references to enclosing CTEs. */
				w->ref_depth = list_length(w->parents);
				w->ref_delta = -1;
				walk_union_ctes(cte->ctequery, w);
				w->ref_delta = 1;
				walk_union_ctes((Node *) body, w);
				w->ref_delta = 0;
				cte->ctequery = (Node *) body;
				w->changed = true;
				if (OidIsValid(raising_rel))
					w->raising_rels = list_append_unique_oid(w->raising_rels, raising_rel);
			}
		}
		query_tree_walker(q, walk_union_ctes, w, QTW_EXAMINE_RTES_BEFORE | QTW_IGNORE_JOINALIASES);
		w->parents = list_delete_last(w->parents);
		return false;
	}
	if (IsA(n, RangeTblEntry))
	{
		const RangeTblEntry *rte = castNode(RangeTblEntry, n);
		const int	level = list_length(w->parents) - 1 - (int) rte->ctelevelsup;

		if (w->ref_delta != 0 && rte->rtekind == RTE_CTE && !rte->self_reference && level >= 0 && level < w->ref_depth)
		{
			Query	   *owner = list_nth_node(Query, w->parents, level);

			foreach_node(CommonTableExpr, cte, owner->cteList)
				if (strcmp(cte->ctename, rte->ctename) == 0)
				{
					cte->cterefcount += w->ref_delta;
					break;
				}
		}
		return false;
	}
	return expression_tree_walker(n, walk_union_ctes, w);
}

bool
sift_agg_union_cte_collapse(Query *parse, List **raising_rels, bool *exact_safe)
{
	UnionWalk	w = {0};

	walk_union_ctes((Node *) parse, &w);
	*raising_rels = w.raising_rels;
	if (exact_safe != NULL)
		*exact_safe = w.exact_safe;
	return w.changed;
}

typedef struct UnionScanCheck
{
	const List *rtable;
	const List *relations;
	bool		baseline;
} UnionScanCheck;

/* A parameterized fact scan may discard an unmatched row before running its raising WHERE. */
static bool
qual_raises_last(const List *quals)
{
	bool		raises = false;

	foreach_ptr(Node, qual, quals)
	{
		if (agg_node_may_raise(qual))
			raises = true;
		else if (raises)
			return false;
	}
	return true;
}

static bool
unsafe_union_scan(const Plan *plan, const void *arg)
{
	const UnionScanCheck *check = arg;
	const Scan *scan = (const Scan *) plan;

	switch (nodeTag(plan))
	{
		case T_SeqScan:
		case T_SampleScan:
		case T_IndexScan:
		case T_IndexOnlyScan:
		case T_BitmapHeapScan:
		case T_TidScan:
		case T_TidRangeScan:
		case T_ForeignScan:
		case T_CustomScan:
			if (!check->baseline && sift_is_agg_scan_excl_join_filter((const CustomScan *) plan))
				return false;
			return scan->scanrelid > 0 &&
				list_member_oid(check->relations, rt_fetch(scan->scanrelid, check->rtable)->relid) &&
				(!check->baseline || !bms_is_empty(plan->extParam) || !qual_raises_last(plan->qual));
		default:
			return false;
	}
}

bool
sift_agg_union_scans_safe(const PlannedStmt *stmt, const List *relations, bool baseline)
{
	const UnionScanCheck check = {stmt->rtable, relations, baseline};

	return relations == NIL || !sift_agg_stmt_has_node(stmt, unsafe_union_scan, &check);
}
