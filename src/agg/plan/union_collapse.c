#include "postgres.h"

#include "access/stratnum.h"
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
#include "utils/builtins.h"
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
#include "agg/plan/date_shift.h"
#include "agg/plan/qual.h"
#include "agg/plan/union_collapse.h"
#include "agg/safety.h"
#include "agg/source_rel.h"

typedef struct ArmBranch
{
	bool		is_range_val;
	Expr	   *range_expr;
	bool		is_eq;
	Expr	   *eq_expr;
	bool		has_lo, lo_inc;
	Expr	   *lo_expr;
	bool		has_hi, hi_inc;
	Expr	   *hi_expr;
	bool		has_param;
} ArmBranch;

typedef struct UnionArm
{
	Query	   *query;
	List	   *quals;
	List	   *values;
	ArmBranch	branch;
} UnionArm;

typedef struct UnionCollapse
{
	UnionArm   *arms;
	Expr	  **exprs;
	Expr	  **column;
	int			narms;
	Var		   *key;
	Oid			key_type;
	Oid			key_coll;
	Oid			btree_opf;
	Oid			eq_op;
	Oid			lt_op;
	Oid			le_op;
	Oid			gt_op;
	Oid			ge_op;
	Oid			range_type;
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

static Oid
range_type_for_type(Oid typid)
{
	switch (typid)
	{
		case DATEOID: return DATERANGEOID;
		case INT4OID: return INT4RANGEOID;
		case INT8OID: return INT8RANGEOID;
		case TIMESTAMPOID: return TSRANGEOID;
		case TIMESTAMPTZOID: return TSTZRANGEOID;
		default: return InvalidOid;
	}
}

static bool
key_operand(UnionCollapse *u, const Query *q, Node *n)
{
	Var		   *v;
	const RangeTblEntry *rte;
	TypeCacheEntry *tc;

	if (!IsA(n, Var))
		return false;
	v = castNode(Var, n);
	if (v->varlevelsup != 0 || v->varattno <= 0)
		return false;
	if (u->key != NULL)
		return equal(u->key, v);
	rte = rt_fetch(v->varno, q->rtable);
	if (rte->rtekind != RTE_RELATION || !sift_agg_rel_scannable(rte->relid) || !agg_coll_det(v->varcollid))
		return false;
	tc = lookup_type_cache(v->vartype, TYPECACHE_BTREE_OPFAMILY | TYPECACHE_EQ_OPR | TYPECACHE_LT_OPR | TYPECACHE_GT_OPR);
	if (!OidIsValid(tc->eq_opr))
		return false;
	u->key = v; u->key_type = v->vartype; u->key_coll = v->varcollid;
	u->btree_opf = tc->btree_opf; u->eq_op = tc->eq_opr; u->lt_op = tc->lt_opr; u->gt_op = tc->gt_opr;
	u->le_op = OidIsValid(tc->btree_opf) ? get_opfamily_member(tc->btree_opf, v->vartype, v->vartype, BTLessEqualStrategyNumber) : InvalidOid;
	u->ge_op = OidIsValid(tc->btree_opf) ? get_opfamily_member(tc->btree_opf, v->vartype, v->vartype, BTGreaterEqualStrategyNumber) : InvalidOid;
	u->range_type = range_type_for_type(v->vartype);
	return true;
}

static bool
is_branch_rhs(const Node *n, Oid want_type)
{
	if (IsA(n, Const))
		return !((const Const *) n)->constisnull && ((const Const *) n)->consttype == want_type;
	if (IsA(n, Param))
		return ((const Param *) n)->paramkind == PARAM_EXTERN && ((const Param *) n)->paramtype == want_type;
	return false;
}

static bool
parse_arm_branch(UnionCollapse *u, UnionArm *arm)
{
	ArmBranch  *b = &arm->branch;

	*b = (ArmBranch) {0};
	if (arm->quals == NIL || list_length(arm->quals) > 2)
		return false;
	foreach_ptr(Node, n, arm->quals)
	{
		OpExpr	   *op;
		Node	   *left, *right;
		Oid			opno;
		int			strat;

		if (!IsA(n, OpExpr))
			return false;
		op = castNode(OpExpr, n);
		if (list_length(op->args) != 2 || !agg_coll_det(op->inputcollid))
			return false;
		left = linitial(op->args);
		right = lsecond(op->args);
		opno = op->opno;
		if (IsA(left, Const) || IsA(left, Param))
		{
			Node	   *swap = left;

			left = right;
			right = swap;
			opno = get_commutator(opno);
			if (!OidIsValid(opno))
				return false;
		}
		if (!key_operand(u, arm->query, left))
			return false;
		if (get_opcode(opno) == F_ELEM_CONTAINED_BY_RANGE)
		{
			if (!OidIsValid(u->range_type) || list_length(arm->quals) != 1 || !is_branch_rhs(right, u->range_type))
				return false;
			b->is_range_val = true;
			b->range_expr = (Expr *) right;
			b->has_param = IsA(right, Param);
			return true;
		}
		if (!is_branch_rhs(right, u->key_type))
			return false;
		b->has_param |= IsA(right, Param);
		strat = OidIsValid(u->btree_opf) ? get_op_opfamily_strategy(opno, u->btree_opf) : 0;
		if (strat == BTEqualStrategyNumber || opno == u->eq_op)
		{
			if (list_length(arm->quals) != 1 || b->has_lo || b->has_hi)
				return false;
			b->is_eq = true;
			b->eq_expr = (Expr *) right;
			b->has_lo = b->lo_inc = true;
			b->lo_expr = (Expr *) right;
			b->has_hi = b->hi_inc = true;
			b->hi_expr = (Expr *) right;
			return true;
		}
		if (strat == BTGreaterEqualStrategyNumber || strat == BTGreaterStrategyNumber)
		{
			if (b->has_lo)
				return false;
			b->has_lo = true;
			b->lo_inc = (strat == BTGreaterEqualStrategyNumber);
			b->lo_expr = (Expr *) right;
		}
		else if (strat == BTLessEqualStrategyNumber || strat == BTLessStrategyNumber)
		{
			if (b->has_hi)
				return false;
			b->has_hi = true;
			b->hi_inc = (strat == BTLessEqualStrategyNumber);
			b->hi_expr = (Expr *) right;
		}
		else
			return false;
	}
	return b->has_lo || b->has_hi;
}

static Const *
empty_range_const(Oid range_type, TypeCacheEntry *rtc)
{
	RangeBound	lo = {.infinite = true, .lower = true};
	RangeBound	hi = {.infinite = true};
	RangeType  *r = range_serialize(rtc, &lo, &hi, true, NULL);

	return makeConst(range_type, -1, InvalidOid, -1, RangeTypePGetDatum(r), false, false);
}

static Const *
build_const_range(const UnionCollapse *u, const ArmBranch *b, TypeCacheEntry *rtc)
{
	RangeBound	lower = {.infinite = true, .lower = true};
	RangeBound	upper = {.infinite = true};
	bool		empty = false;
	RangeType  *range;

	if (b->is_range_val)
		return castNode(Const, b->range_expr);
	if (b->has_lo)
		lower = (RangeBound) {.val = castNode(Const, b->lo_expr)->constvalue, .inclusive = b->lo_inc, .lower = true};
	if (b->has_hi)
		upper = (RangeBound) {.val = castNode(Const, b->hi_expr)->constvalue, .inclusive = b->hi_inc};
	if (!lower.infinite && !upper.infinite)
	{
		if (u->key_type == DATEOID)
			empty = (int64) DatumGetDateADT(lower.val) + !lower.inclusive > (int64) DatumGetDateADT(upper.val) - !upper.inclusive;
		else if (u->key_type == INT4OID)
			empty = (int64) DatumGetInt32(lower.val) + !lower.inclusive > (int64) DatumGetInt32(upper.val) - !upper.inclusive;
		else if (u->key_type == INT8OID)
			empty = (__int128) DatumGetInt64(lower.val) + !lower.inclusive > (__int128) DatumGetInt64(upper.val) - !upper.inclusive;
		else
		{
			int32		cmp = DatumGetInt32(FunctionCall2Coll(&rtc->rng_cmp_proc_finfo, rtc->rng_collation, lower.val, upper.val));

			empty = cmp > 0 || (cmp == 0 && !(lower.inclusive && upper.inclusive));
		}
	}
	range = range_serialize(rtc, &lower, &upper, empty, NULL);
	return makeConst(u->range_type, -1, InvalidOid, -1, RangeTypePGetDatum(range), false, false);
}

static Expr *
coalesce_empty_range(Oid range_type, Expr *range_expr, TypeCacheEntry *rtc)
{
	CoalesceExpr *ce = makeNode(CoalesceExpr);

	ce->coalescetype = range_type;
	ce->coalescecollid = InvalidOid;
	ce->args = list_make2(copyObject(range_expr), empty_range_const(range_type, rtc));
	ce->location = -1;
	return (Expr *) ce;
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

	if (sift_agg_union_day_shifts(exprs, u->narms, shifts, &base))
		return sift_agg_make_date_pli(base, (Expr *) values_column(u, name, shifts));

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

typedef struct OuterQualCtx
{
	const char *ctename;
	int			attno;
	int			depth;
	Index		rti;
	bool		in_qual;
	bool		found;
} OuterQualCtx;

static bool
cte_col_in_outer_quals_walk(Node *n, OuterQualCtx *ctx)
{
	if (n == NULL || ctx->found)
		return ctx->found;
	if (IsA(n, Query))
	{
		const Query *q = (const Query *) n;
		OuterQualCtx sub = *ctx;

		check_stack_depth();
		sub.depth++;
		sub.rti = 0;
		sub.in_qual = false;
		foreach_node(RangeTblEntry, rte, q->rtable)
			if (rte->rtekind == RTE_CTE && !rte->self_reference &&
				(int) rte->ctelevelsup == sub.depth && strcmp(rte->ctename, ctx->ctename) == 0)
			{
				sub.rti = foreach_current_index(rte) + 1;
				if (q->jointree != NULL)
				{
					sub.in_qual = true;
					(void) expression_tree_walker((Node *) q->jointree, cte_col_in_outer_quals_walk, &sub);
					sub.in_qual = false;
				}
				if (sub.found)
					return (ctx->found = true);
			}
		(void) query_tree_walker(unconstify(Query *, q), cte_col_in_outer_quals_walk, &sub, QTW_IGNORE_JOINALIASES);
		return (ctx->found = sub.found);
	}
	if (IsA(n, Var))
	{
		const Var  *v = (const Var *) n;

		if (ctx->in_qual && ctx->rti > 0 && v->varno == ctx->rti && v->varattno == ctx->attno && v->varlevelsup == 0)
			return (ctx->found = true);
		return false;
	}
	return expression_tree_walker(n, cte_col_in_outer_quals_walk, ctx);
}

/* True when any reference to column col (0-based) of CTE ctename appears in a WHERE or JOIN qual of owner. */
static bool
cte_col_in_outer_quals(const Query *owner, const char *ctename, int col)
{
	OuterQualCtx ctx = {.ctename = ctename,.attno = col + 1,.depth = -1};

	if (owner == NULL || ctename == NULL)
		return true;
	(void) cte_col_in_outer_quals_walk((Node *) owner, &ctx);
	return ctx.found;
}

static Expr *
merge_column(UnionCollapse *u, const SetOperationStmt *set, int col, Node *guard, const List *parents, const Query *owner, const char *ctename)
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

		if (te->resjunk || !column_type(e, set, col))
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
		if (agg_cte_body_expr_may_raise_stack(parents, u->arms[0].query, (Node *) exprs[0], NIL, false) &&
			cte_col_in_outer_quals(owner, ctename, col))
			return (Expr *) sift_agg_case_when(guard, (Node *) exprs[0]);
		return exprs[0];
	}
	for (int i = 0; i < u->narms; i++)
		if (agg_cte_body_expr_may_raise_stack(parents, u->arms[i].query, (Node *) exprs[i], NIL, true))
			return NULL;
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
collapse_union(Query *q, const List *parents, const char *ctename, Oid *raising_rel, UnionWalk *w)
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
	bool		all_eq = true, any_param = false, uniform_bounds = true, all_range_val = true;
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
	u.exprs = palloc_array(Expr *, u.narms);
	u.column = palloc_array(Expr *, u.narms);
	for (int i = 0; i < u.narms; i++)
	{
		UnionArm   *arm = &u.arms[i];

		if (!parse_arm_branch(&u, arm) || list_length(arm->query->targetList) != ncols)
			return NULL;
		all_eq &= arm->branch.is_eq;
		any_param |= arm->branch.has_param;
		all_range_val &= arm->branch.is_range_val;
		uniform_bounds &= !arm->branch.is_range_val && arm->branch.has_lo && arm->branch.has_hi &&
			arm->branch.lo_inc == u.arms[0].branch.lo_inc && arm->branch.hi_inc == u.arms[0].branch.hi_inc;
		bounds = lappend(bounds, make_ands_explicit(arm->quals));
		has_sublinks |= arm->query->hasSubLinks;
	}
	first = u.arms[0].query;
	u.values = makeNode(RangeTblEntry);
	u.values->rtekind = RTE_VALUES;
	u.values->eref = makeAlias("_sift_ub", NIL);
	u.values->inFromCl = true;
	u.values_rti = list_length(first->rtable) + 1;
	if (all_eq)
	{
		for (int i = 0; i < u.narms; i++)
			u.column[i] = copyObject(u.arms[i].branch.eq_expr);
		has_rows = true;
		range_col = values_column(&u, "_key", u.column);
		contains = make_opclause(u.eq_op, BOOLOID, false,
								 (Expr *) copyObject(u.key), (Expr *) range_col, InvalidOid, u.key_coll);
	}
	else if (any_param && uniform_bounds)
	{
		Oid			lo_op = u.arms[0].branch.lo_inc ? u.ge_op : u.gt_op;
		Oid			hi_op = u.arms[0].branch.hi_inc ? u.le_op : u.lt_op;
		Var		   *lo_col, *hi_col;

		if (!OidIsValid(lo_op) || !OidIsValid(hi_op))
			return NULL;
		for (int i = 0; i < u.narms; i++)
			u.column[i] = copyObject(u.arms[i].branch.lo_expr);
		lo_col = values_column(&u, "_lo", u.column);
		for (int i = 0; i < u.narms; i++)
			u.column[i] = copyObject(u.arms[i].branch.hi_expr);
		hi_col = values_column(&u, "_hi", u.column);
		has_rows = true;
		contains = make_andclause(list_make2(
			make_opclause(lo_op, BOOLOID, false, (Expr *) copyObject(u.key), (Expr *) lo_col, InvalidOid, u.key_coll),
			make_opclause(hi_op, BOOLOID, false, (Expr *) copyObject(u.key), (Expr *) hi_col, InvalidOid, u.key_coll)));
	}
	else
	{
		if (!OidIsValid(u.range_type) || (any_param && !all_range_val))
			return NULL;
		tc = lookup_type_cache(u.range_type, TYPECACHE_RANGE_INFO);
		for (int i = 0; i < u.narms; i++)
		{
			const ArmBranch *b = &u.arms[i].branch;

			if (!b->has_param)
			{
				Const	   *range = build_const_range(&u, b, tc);

				has_rows |= !RangeIsEmpty(DatumGetRangeTypeP(range->constvalue));
				u.column[i] = (Expr *) range;
			}
			else
			{
				has_rows = true;
				u.column[i] = coalesce_empty_range(u.range_type, b->range_expr, tc);
			}
		}
		if (!has_rows)
			return NULL;
		range_col = values_column(&u, "_rng", u.column);
		contains = make_opclause(OID_RANGE_ELEM_CONTAINED_OP, BOOLOID, false,
								 (Expr *) copyObject(u.key), (Expr *) range_col, InvalidOid, InvalidOid);
	}
	if (!has_rows)
		return NULL;
	range_qual = (Node *) make_orclause(bounds);
	if (!guarded_quals(stack, first, &quals, range_qual, u.key->varno, raising_rel, &need_exact))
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
		te->expr = merge_column(&u, set, col, guard, stack, parents != NIL ? llast_node(Query, parents) : NULL, ctename);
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
	if (u != NULL && u->narms > 0 && u->key != NULL &&
		sift_agg_rel_exact_bounded(raising_rel, u->key->varno, u->arms[0].query,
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
				body = collapse_union(castNode(Query, cte->ctequery), w->parents, cte->ctename, &raising_rel, w);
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
