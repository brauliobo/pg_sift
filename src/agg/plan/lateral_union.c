/*
 * agg/plan/lateral_union.c - a LATERAL UNION [ALL] of sub-selects without FROM, or a LATERAL unnest(ARRAY[..]) of the row, as the sub-select of its arms' numbers (agg/plan/lateral_union.h).
 */
#include "postgres.h"

#include "access/transam.h"
#include "catalog/pg_operator_d.h"
#include "catalog/pg_type_d.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/clauses.h"
#include "optimizer/optimizer.h"
#include "parser/parse_coerce.h"
#include "parser/parsetree.h"
#include "rewrite/rewriteManip.h"
#include "utils/fmgroids.h"
#include "utils/lsyscache.h"

#include "agg/agg.h"
#include "agg/plan/ast.h"
#include "agg/plan/flat_rewrite.h"
#include "agg/plan/lateral_union.h"
#include "agg/safety.h"
#include "agg/unnest/jsonb.h"
#include "core/limits.h"

typedef struct Arms
{
	const SetOperationStmt *top;
	List	   *arms;			/* the Query of each arm, in the order of the set operation */
} Arms;

/* a sub-select of one row of expressions: no FROM, condition, aggregate, set-returning function, sub-select, sort or limit */
static bool
one_row_arm(const Query *a)
{
	return a->commandType == CMD_SELECT && a->setOperations == NULL && a->jointree->fromlist == NIL && a->jointree->quals == NULL && !a->hasAggs && !a->hasWindowFuncs &&
		!a->hasTargetSRFs && !a->hasSubLinks && a->groupClause == NIL && a->groupingSets == NIL && a->havingQual == NULL && a->sortClause == NIL && a->distinctClause == NIL &&
		a->limitCount == NULL && a->limitOffset == NULL && a->cteList == NIL && a->rowMarks == NIL && !contain_volatile_functions((Node *) a->targetList);
}

/* the arms of the tree n, each a one-row sub-select, under set operations of one kind */
static bool
collect_arms(const Query *q, const Node *n, Arms *s, int max_arms)
{
	const SetOperationStmt *op = (const SetOperationStmt *) n;

	if (IsA(n, RangeTblRef))
	{
		const RangeTblEntry *rte = rt_fetch(((const RangeTblRef *) n)->rtindex, q->rtable);

		if (list_length(s->arms) >= max_arms || rte->rtekind != RTE_SUBQUERY || !one_row_arm(rte->subquery))
			return false;
		s->arms = lappend(s->arms, rte->subquery);
		return true;
	}
	return IsA(n, SetOperationStmt) && op->op == SETOP_UNION && op->all == s->top->all &&
		collect_arms(q, op->larg, s, max_arms) && collect_arms(q, op->rarg, s, max_arms);
}

/* the expressions of the output columns of arm, at the level of the sub-select that replaces the set operation, of the types of the set operation's columns; NIL when one cannot be */
static List *
arm_columns(const Query *arm, const SetOperationStmt *top)
{
	List	   *cols = NIL;
	ListCell   *type = list_head(top->colTypes),
			   *typmod = list_head(top->colTypmods);

	foreach_node(TargetEntry, te, arm->targetList)
	{
		Node	   *e;

		if (te->resjunk)
			continue;
		if (type == NULL)
			return NIL;
		e = copyObject((Node *) te->expr);
		IncrementVarSublevelsUp(e, -1, 1);
		e = coerce_to_target_type(NULL, e, exprType(e), lfirst_oid(type), lfirst_int(typmod), COERCION_IMPLICIT, COERCE_IMPLICIT_CAST, -1);
		if (e == NULL)
			return NIL;
		cols = lappend(cols, e);
		type = lnext(top->colTypes, type);
		typmod = lnext(top->colTypmods, typmod);
	}
	return type == NULL ? cols : NIL;
}

static Node *
arm_is(int arm)
{
	Var		   *i = makeVar(1, 1, INT4OID, -1, InvalidOid, 0);

	return (Node *) make_opclause(Int4EqualOperator, BOOLOID, false, (Expr *) i, (Expr *) makeConst(INT4OID, -1, InvalidOid, 4, Int32GetDatum(arm), false, true),
								  InvalidOid, InvalidOid);
}

/* CASE a.i WHEN 1 THEN v[0] WHEN 2 THEN v[1] .. ELSE v[n - 1] END */
static Expr *
by_arm(List *v, Oid type, Oid coll)
{
	CaseExpr   *c = makeNode(CaseExpr);

	c->casetype = type;
	c->casecollid = coll;
	c->location = -1;
	for (int k = 0; k < list_length(v) - 1; k++)
	{
		CaseWhen   *w = makeNode(CaseWhen);

		w->expr = (Expr *) arm_is(k + 1);
		w->result = list_nth(v, k);
		w->location = -1;
		c->args = lappend(c->args, w);
	}
	c->defresult = llast(v);
	return (Expr *) c;
}

/* the row of arm k is distinct from the row of each arm before it, by the equalities of the UNION (a NULL equals a NULL) */
static Expr *
distinct_from_earlier(const List *cols, int k, const SetOperationStmt *top)
{
	List	   *all = NIL;

	for (int j = 0; j < k; j++)
	{
		List	   *any = NIL;
		ListCell   *coll = list_head(top->colCollations);
		int			c = 0;

		foreach_node(SortGroupClause, g, top->groupClauses)
		{
			DistinctExpr *d = (DistinctExpr *) make_opclause(g->eqop, BOOLOID, false, copyObject(list_nth(list_nth(cols, k), c)), copyObject(list_nth(list_nth(cols, j), c)), InvalidOid,
															 lfirst_oid(coll));

			NodeSetTag(d, T_DistinctExpr);
			any = lappend(any, d);
			coll = lnext(top->colCollations, coll);
			c++;
		}
		all = lappend(all, make_orclause(any));
	}
	return make_andclause(all);
}

/* SELECT CASE a.i WHEN 1 THEN cols[0][c] .. END AS names[c], .. FROM (VALUES (1), (2) ..) a(i) [WHERE keep]: cols holds the output columns of each arm */
static Query *
numbered(const List *cols, const List *types, const List *colls, const List *names, Node *keep)
{
	RangeTblEntry *values = makeNode(RangeTblEntry);
	List	   *tlist = NIL;

	values->rtekind = RTE_VALUES;
	for (int k = 1; k <= list_length(cols); k++)
		values->values_lists = lappend(values->values_lists, list_make1(makeConst(INT4OID, -1, InvalidOid, 4, Int32GetDatum(k), false, true)));
	values->coltypes = list_make1_oid(INT4OID);
	values->coltypmods = list_make1_int(-1);
	values->colcollations = list_make1_oid(InvalidOid);
	values->eref = makeAlias("arms", list_make1(makeString("i")));
	values->inFromCl = true;
	for (int c = 0; c < list_length(names); c++)
	{
		List	   *v = NIL;

		foreach_ptr(List, arm, cols)
			v = lappend(v, copyObject(list_nth(arm, c)));
		tlist = lappend(tlist, makeTargetEntry(by_arm(v, list_nth_oid(types, c), list_nth_oid(colls, c)), c + 1, list_nth(names, c), false));
	}
	return sift_agg_single_rel_query(values, NIL, keep, tlist);
}

/* the sub-select of the arms' numbers of the set operation setop, which a UNION filters to the arms whose row is new */
static Query *
arm_numbers(const Query *setop, const Arms *s)
{
	const int64 max_distinct = sift_limit(lateral_union_distinct, SIFT_LATERAL_UNION_MAX_DISTINCT);
	const int64 narms = list_length(s->arms);
	const int64 ncols = list_length(s->top->colTypes);
	const int64 ngroup = list_length(s->top->groupClauses);
	List	   *cols = NIL;
	List	   *names = NIL;
	List	   *keep = NIL;
	Query	   *q;

	if (narms * ncols > max_distinct)
		return NULL;
	if (!s->top->all && (narms * (narms - 1) / 2) * ngroup > max_distinct)
		return NULL;

	foreach_node(Query, arm, s->arms)
	{
		List	   *c = arm_columns(arm, s->top);

		if (c == NIL)
			return NULL;
		cols = lappend(cols, c);
	}
	foreach_node(TargetEntry, te, setop->targetList)
		if (!te->resjunk)
			names = lappend(names, te->resname);
	if (!s->top->all)
	{
		keep = lappend(keep, makeBoolConst(true, false));
		for (int k = 1; k < list_length(cols); k++)
			keep = lappend(keep, distinct_from_earlier(cols, k, s->top));
	}
	q = numbered(cols, s->top->colTypes, s->top->colCollations, names, keep != NIL ? (Node *) by_arm(keep, BOOLOID, InvalidOid) : NULL);
	q->querySource = setop->querySource;
	return q;
}

/* the columns of the sub-select of the arms' numbers that may raise; all of them when its condition may */
static Bitmapset *
raising_cols(const Query *arms)
{
	Bitmapset  *raising = NULL;
	bool		all = agg_node_may_raise(arms->jointree->quals);

	foreach_node(TargetEntry, te, arms->targetList)
		if (all || agg_node_may_raise((Node *) te->expr))
			raising = bms_add_member(raising, te->resno);
	return raising;
}

/* the sub-select of the arms' numbers that the lateral set operation sub of rte stands for; NULL when it is not one */
static Query *
union_of_rows(const RangeTblEntry *rte)
{
	const Query *sub = rte->subquery;
	const int	max_arms = (int) sift_limit(lateral_union_arms, SIFT_LATERAL_UNION_MAX_ARMS);
	Arms		s = {0};

	if (sub->setOperations == NULL || sub->sortClause != NIL || sub->limitCount != NULL || sub->limitOffset != NULL || sub->cteList != NIL || sub->rowMarks != NIL)
		return NULL;
	s.top = castNode(SetOperationStmt, sub->setOperations);
	if (!collect_arms(sub, sub->setOperations, &s, max_arms) || !contain_vars_of_level((Node *) s.arms, 1))
		return NULL;
	return arm_numbers(sub, &s);
}

/* the sub-select of the arms' numbers, one arm an element, that unnest(ARRAY[e1, e2 ..]) of rte stands for; NULL when it is not one */
static Query *
unnest_of_row(const RangeTblEntry *rte)
{
	const FuncExpr *fe = list_length(rte->functions) == 1 ? (const FuncExpr *) ((const RangeTblFunction *) linitial(rte->functions))->funcexpr : NULL;
	const int	max_arms = (int) sift_limit(lateral_union_arms, SIFT_LATERAL_UNION_MAX_ARMS);
	const ArrayExpr *a;
	List	   *cols = NIL;

	if (rte->funcordinality || fe == NULL || list_length(rte->eref->colnames) != 1 || !IsA(fe, FuncExpr) || fe->funcid != F_UNNEST_ANYARRAY || !IsA(linitial(fe->args), ArrayExpr))
		return NULL;
	a = linitial(fe->args);
	if (a->multidims || a->elements == NIL || list_length(a->elements) > max_arms ||
		!contain_vars_of_level((Node *) a, 0) || contain_volatile_functions((Node *) a) ||
		expression_returns_set((Node *) a) || checkExprHasSubLink((Node *) a))
		return NULL;
	foreach_ptr(Node, e, a->elements)
	{
		Node	   *c = copyObject(e);

		IncrementVarSublevelsUp(c, 1, 0);
		cols = lappend(cols, list_make1(c));
	}
	return numbered(cols, list_make1_oid(a->element_typeid), list_make1_oid(exprCollation((const Node *) fe)), list_make1(strVal(linitial(rte->eref->colnames))), NULL);
}

static Query *
lateral_rows(const RangeTblEntry *rte)
{
	if (!rte->lateral)
		return NULL;
	return rte->rtekind == RTE_SUBQUERY ? union_of_rows(rte) : rte->rtekind == RTE_FUNCTION ? unnest_of_row(rte) : NULL;
}

static bool
walk(Node *n, bool *found)
{
	if (n == NULL)
		return false;
	SIFT_SKIP_CONST_LIST(n, false);
	if (!IsA(n, Query))
		return expression_tree_walker(n, walk, found);
	foreach_node(RangeTblEntry, rte, ((Query *) n)->rtable)
	{
		Query	   *arms = lateral_rows(rte);

		if (arms == NULL || !sift_agg_lateral_raising_ok((Query *) n, foreach_current_index(rte) + 1, raising_cols(arms)))
			continue;
		*found = true;
		rte->rtekind = RTE_SUBQUERY;
		rte->subquery = arms;
		rte->functions = NIL;
	}
	return query_tree_walker((Query *) n, walk, found, 0);
}

bool
sift_agg_lateral_union(Query *q)
{
	bool		found = false;

	if (q->commandType != CMD_SELECT)
		return false;
	walk((Node *) q, &found);
	return found;
}

static bool
arm_eq_var(const Expr *e, Index *rti, int32 *arm)
{
	const OpExpr *op = (const OpExpr *) e;
	const Node *l,
			   *r;
	const Var  *v;
	const Const *c;

	if (!IsA(e, OpExpr) || op->opno != Int4EqualOperator || list_length(op->args) != 2)
		return false;
	l = linitial(op->args);
	r = lsecond(op->args);
	if (IsA(r, Var) && IsA(l, Const))
	{
		const Node *t = l;

		l = r;
		r = t;
	}
	if (!IsA(l, Var) || !IsA(r, Const))
		return false;
	v = (const Var *) l;
	c = (const Const *) r;
	if (v->varlevelsup != 0 || v->varattno != 1 || v->vartype != INT4OID || c->constisnull || c->consttype != INT4OID)
		return false;
	*rti = v->varno;
	*arm = DatumGetInt32(c->constvalue);
	return true;
}

static bool
matches_arms_case(const CaseExpr *cx, Index *rti_out, int *n_out)
{
	Index		rti = 0;
	int			k = 0;

	if (cx == NULL || !IsA(cx, CaseExpr) || cx->arg != NULL || cx->args == NIL)
		return false;
	foreach_node(CaseWhen, w, cx->args)
	{
		Index		wrti;
		int32		arm;

		if (!arm_eq_var(w->expr, &wrti, &arm) || arm != k + 1)
			return false;
		if (k == 0)
			rti = wrti;
		else if (wrti != rti)
			return false;
		k++;
	}
	*rti_out = rti;
	*n_out = k + 1;
	return true;
}

static bool
is_true_const(const Node *n)
{
	const Const *c = (const Const *) n;

	return n != NULL && IsA(n, Const) && !c->constisnull && c->consttype == BOOLOID && DatumGetBool(c->constvalue);
}

static bool
expr_matches_vatt(const Node *orig, const Node *cur)
{
	if (equal(orig, cur))
		return true;
	if (cur == NULL || orig == NULL)
		return false;
	if (IsA(cur, Var) && ((const Var *) cur)->varattno >= SIFT_AGG_ELEM_VATT)
	{
		const Var  *v = (const Var *) cur;

		return (IsA(orig, FuncExpr) || IsA(orig, CoerceViaIO) || IsA(orig, CaseExpr)) &&
			exprType(orig) == v->vartype &&
			bms_is_member(v->varno, pull_varnos(NULL, unconstify(Node *, orig)));
	}
	if (nodeTag(orig) != nodeTag(cur))
		return false;
	switch (nodeTag(orig))
	{
		case T_List:
			{
				const List *la = (const List *) orig;
				const List *lb = (const List *) cur;
				ListCell   *ca,
						   *cb;

				if (list_length(la) != list_length(lb))
					return false;
				forboth(ca, la, cb, lb)
					if (!expr_matches_vatt(lfirst(ca), lfirst(cb)))
						return false;
				return true;
			}
		case T_CaseExpr:
			{
				const CaseExpr *ca = (const CaseExpr *) orig;
				const CaseExpr *cb = (const CaseExpr *) cur;

				return ca->casetype == cb->casetype &&
					expr_matches_vatt((const Node *) ca->arg, (const Node *) cb->arg) &&
					expr_matches_vatt((const Node *) ca->args, (const Node *) cb->args) &&
					expr_matches_vatt((const Node *) ca->defresult, (const Node *) cb->defresult);
			}
		case T_CaseWhen:
			return expr_matches_vatt((const Node *) ((const CaseWhen *) orig)->expr, (const Node *) ((const CaseWhen *) cur)->expr) &&
				expr_matches_vatt((const Node *) ((const CaseWhen *) orig)->result, (const Node *) ((const CaseWhen *) cur)->result);
		case T_OpExpr:
			return ((const OpExpr *) orig)->opno == ((const OpExpr *) cur)->opno &&
				expr_matches_vatt((const Node *) ((const OpExpr *) orig)->args, (const Node *) ((const OpExpr *) cur)->args);
		case T_DistinctExpr:
			return ((const DistinctExpr *) orig)->opno == ((const DistinctExpr *) cur)->opno &&
				expr_matches_vatt((const Node *) ((const DistinctExpr *) orig)->args, (const Node *) ((const DistinctExpr *) cur)->args);
		case T_FuncExpr:
			return ((const FuncExpr *) orig)->funcid == ((const FuncExpr *) cur)->funcid &&
				expr_matches_vatt((const Node *) ((const FuncExpr *) orig)->args, (const Node *) ((const FuncExpr *) cur)->args);
		case T_BoolExpr:
			return ((const BoolExpr *) orig)->boolop == ((const BoolExpr *) cur)->boolop &&
				expr_matches_vatt((const Node *) ((const BoolExpr *) orig)->args, (const Node *) ((const BoolExpr *) cur)->args);
		case T_RelabelType:
			return ((const RelabelType *) orig)->resulttype == ((const RelabelType *) cur)->resulttype &&
				expr_matches_vatt((const Node *) ((const RelabelType *) orig)->arg, (const Node *) ((const RelabelType *) cur)->arg);
		case T_CoerceViaIO:
			return ((const CoerceViaIO *) orig)->resulttype == ((const CoerceViaIO *) cur)->resulttype &&
				expr_matches_vatt((const Node *) ((const CoerceViaIO *) orig)->arg, (const Node *) ((const CoerceViaIO *) cur)->arg);
		case T_NullTest:
			return ((const NullTest *) orig)->nulltesttype == ((const NullTest *) cur)->nulltesttype &&
				expr_matches_vatt((const Node *) ((const NullTest *) orig)->arg, (const Node *) ((const NullTest *) cur)->arg);
		default:
			return false;
	}
}

static bool
is_distinct_ne_op(const OpExpr *op)
{
	Oid			neg;

	return list_length(op->args) == 2 && op->opno < FirstNormalObjectId &&
		OidIsValid(neg = get_negator(op->opno)) &&
		(op_hashjoinable(neg, exprType(linitial(op->args))) ||
		 agg_op_strategy(op->opno, exprType(linitial(op->args))) == AGG_OP_NE);
}

static bool
distinct_tree_has_expr(const Node *n, const Node *expr, bool *found)
{
	if (n == NULL)
		return false;
	if (IsA(n, DistinctExpr))
	{
		const DistinctExpr *d = (const DistinctExpr *) n;

		if (list_length(d->args) != 2)
			return false;
		if (expr == NULL || expr_matches_vatt(linitial(d->args), expr) || expr_matches_vatt(lsecond(d->args), expr))
			*found = true;
		return true;
	}
	if (IsA(n, OpExpr) && is_distinct_ne_op((const OpExpr *) n))
	{
		const OpExpr *op = (const OpExpr *) n;

		if (expr == NULL || expr_matches_vatt(linitial(op->args), expr) || expr_matches_vatt(lsecond(op->args), expr))
			*found = true;
		return true;
	}
	if (is_notclause(n))
	{
		const Node *arg = (const Node *) get_notclausearg((Expr *) n);

		if (expr == NULL || expr_matches_vatt(arg, expr))
			*found = true;
		return true;
	}
	if (IsA(n, BooleanTest))
	{
		const Node *arg = (const Node *) ((const BooleanTest *) n)->arg;

		if (expr == NULL || expr_matches_vatt(arg, expr))
			*found = true;
		return true;
	}
	if ((expr == NULL && IsA(n, CaseExpr) && exprType(n) == BOOLOID) || (expr != NULL && expr_matches_vatt(n, expr)))
		return (*found = true), true;
	if (is_andclause(n) || is_orclause(n))
	{
		foreach_ptr(Node, arg, ((const BoolExpr *) n)->args)
			if (!distinct_tree_has_expr(arg, expr, found))
				return false;
		return true;
	}
	return false;
}

bool
sift_agg_is_lateral_arm_case(const PlannerInfo *root, const CaseExpr *cx)
{
	Index		rti;
	int			n;
	const RangeTblEntry *rte;
	const RelOptInfo *rel;
	int			k = 0;

	if (root == NULL || !matches_arms_case(cx, &rti, &n) || (int) rti >= root->simple_rel_array_size)
		return false;
	rte = planner_rt_fetch(rti, unconstify(PlannerInfo *, root));
	if (rte->rtekind != RTE_VALUES || rte->alias != NULL || rte->eref == NULL || rte->eref->aliasname == NULL ||
		strcmp(rte->eref->aliasname, "arms") != 0 || list_length(rte->values_lists) != n)
		return false;
	foreach_ptr(List, row, rte->values_lists)
	{
		const Const *c;

		if (list_length(row) != 1 || !IsA(linitial(row), Const))
			return false;
		c = linitial_node(Const, row);
		if (c->constisnull || c->consttype != INT4OID || DatumGetInt32(c->constvalue) != ++k)
			return false;
	}
	rel = root->simple_rel_array[rti];
	if (rel == NULL || rel->baserestrictinfo != NIL || list_length(rel->joininfo) > 1)
		return false;
	foreach_node(EquivalenceClass, ec, root->eq_classes)
		if (bms_is_member(rti, ec->ec_relids))
			foreach_node(EquivalenceMember, em, ec->ec_members)
			{
				const Var  *v = IsA(em->em_expr, Var) ? (const Var *) em->em_expr : NULL;

				if (v != NULL && v->varno == rti)
					return false;
			}
	if (rel->joininfo != NIL)
	{
		const RestrictInfo *ri = linitial_node(RestrictInfo, rel->joininfo);
		const CaseExpr *jcx = (const CaseExpr *) ri->clause;
		Index		jrti;
		int			jn;

		const bool	is_keep = equal(ri->clause, cx);

		if (!matches_arms_case(jcx, &jrti, &jn) || jrti != rti || jn != n ||
			!is_true_const((const Node *) linitial_node(CaseWhen, jcx->args)->result))
			return false;
		for (int m = 1; m < n; m++)
		{
			const Node *keep_m = m < n - 1 ? (const Node *) list_nth_node(CaseWhen, jcx->args, m)->result : (const Node *) jcx->defresult;
			const Node *arm_m = is_keep ? NULL : m < n - 1 ? (const Node *) list_nth_node(CaseWhen, cx->args, m)->result : (const Node *) cx->defresult;
			bool		found = false;

			if (!is_true_const(keep_m) && (!distinct_tree_has_expr(keep_m, arm_m, &found) || !found))
				return false;
		}
	}
	return true;
}

static bool
collect_uncond_walker(Node *n, List **uncond)
{
	if (n == NULL)
		return false;
	if (IsA(n, SubPlan) || IsA(n, SubLink) || IsA(n, Aggref) || IsA(n, WindowFunc) || IsA(n, PlaceHolderVar))
		return false;
	if (IsA(n, CaseExpr))
	{
		const CaseExpr *cx = (const CaseExpr *) n;

		*uncond = lappend(*uncond, n);
		collect_uncond_walker((Node *) cx->arg, uncond);
		if (cx->arg == NULL && cx->args != NIL)
			collect_uncond_walker((Node *) linitial_node(CaseWhen, cx->args)->expr, uncond);
		return false;
	}
	if (IsA(n, CoalesceExpr))
	{
		const CoalesceExpr *cx = (const CoalesceExpr *) n;

		if (cx->args != NIL)
			collect_uncond_walker((Node *) linitial(cx->args), uncond);
		return false;
	}
	if (IsA(n, MinMaxExpr))
		return false;
	if (IsA(n, RowCompareExpr))
	{
		const RowCompareExpr *rc = (const RowCompareExpr *) n;

		if (rc->largs != NIL)
			collect_uncond_walker((Node *) linitial(rc->largs), uncond);
		if (rc->rargs != NIL)
			collect_uncond_walker((Node *) linitial(rc->rargs), uncond);
		return false;
	}
	if (IsA(n, JsonExpr))
	{
		collect_uncond_walker(((const JsonExpr *) n)->formatted_expr, uncond);
		return false;
	}
	if (is_andclause(n) || is_orclause(n))
	{
		const BoolExpr *bx = (const BoolExpr *) n;

		if (bx->args != NIL)
			collect_uncond_walker((Node *) linitial(bx->args), uncond);
		return false;
	}
	if (!IsA(n, Var) && !IsA(n, Const) && !IsA(n, Param))
		*uncond = lappend(*uncond, n);
	return expression_tree_walker(n, collect_uncond_walker, uncond);
}

static Node *
mask_uncond_mutator(Node *n, const List *uncond)
{
	if (n == NULL)
		return NULL;
	if (list_member(uncond, n))
		return (Node *) makeVar(1, 1, exprType(n), -1, InvalidOid, 0);
	return expression_tree_mutator(n, mask_uncond_mutator, unconstify(List *, uncond));
}

static bool
branch_needs_short(Node *branch, const List *uncond)
{
	if (branch == NULL || !agg_node_may_raise(branch))
		return false;
	if (uncond == NIL)
		return true;
	return agg_node_may_raise(mask_uncond_mutator(copyObject(branch), uncond));
}

static Node *
walk_short_branch(Node *branch, Node *(*fn) (Node *, void *), void *ctx, int *in_short, const List *uncond)
{
	Node	   *out;

	if (*in_short == 0 && !branch_needs_short(branch, uncond))
		return fn(branch, ctx);
	(*in_short)++;
	out = fn(branch, ctx);
	(*in_short)--;
	return out;
}

Node *
sift_agg_short_mutator(Node *n, Node *(*fn) (Node *, void *), void *ctx, const PlannerInfo *root, int *in_short)
{
	if (IsA(n, CaseExpr))
	{
		CaseExpr   *cx = makeNode(CaseExpr);
		List	   *args = NIL;
		List	   *uncond = NIL;
		const bool	arm_dispatch = sift_agg_is_lateral_arm_case(root, (const CaseExpr *) n);

		*cx = *(const CaseExpr *) n;
		if (!arm_dispatch && *in_short == 0)
		{
			collect_uncond_walker((Node *) cx->arg, &uncond);
			if (cx->arg == NULL && cx->args != NIL)
				collect_uncond_walker((Node *) linitial_node(CaseWhen, cx->args)->expr, &uncond);
		}
		cx->arg = (Expr *) fn((Node *) cx->arg, ctx);
		foreach_node(CaseWhen, w, cx->args)
		{
			CaseWhen   *nw = makeNode(CaseWhen);

			*nw = *w;
			if (arm_dispatch)
			{
				nw->expr = (Expr *) fn((Node *) w->expr, ctx);
				nw->result = (Expr *) fn((Node *) w->result, ctx);
			}
			else
			{
				nw->expr = (cx->arg == NULL && foreach_current_index(w) == 0) ?
					(Expr *) fn((Node *) w->expr, ctx) :
					(Expr *) walk_short_branch((Node *) w->expr, fn, ctx, in_short, uncond);
				nw->result = (Expr *) walk_short_branch((Node *) w->result, fn, ctx, in_short, uncond);
			}
			args = lappend(args, nw);
		}
		cx->args = args;
		cx->defresult = arm_dispatch ? (Expr *) fn((Node *) cx->defresult, ctx) :
			(Expr *) walk_short_branch((Node *) cx->defresult, fn, ctx, in_short, uncond);
		list_free(uncond);
		return (Node *) cx;
	}
	if (IsA(n, CoalesceExpr))
	{
		CoalesceExpr *cx = makeNode(CoalesceExpr);
		List	   *args = NIL;
		List	   *uncond = NIL;

		*cx = *(const CoalesceExpr *) n;
		if (*in_short == 0 && cx->args != NIL)
			collect_uncond_walker((Node *) linitial(cx->args), &uncond);
		foreach_ptr(Node, a, cx->args)
			args = lappend(args, foreach_current_index(a) == 0 ? fn(a, ctx) :
						   walk_short_branch(a, fn, ctx, in_short, uncond));
		cx->args = args;
		list_free(uncond);
		return (Node *) cx;
	}
	if (IsA(n, MinMaxExpr))
	{
		Node	   *out;

		(*in_short)++;
		out = expression_tree_mutator(n, fn, ctx);
		(*in_short)--;
		return out;
	}
	if (is_andclause(n) || is_orclause(n))
	{
		BoolExpr   *bx = makeNode(BoolExpr);
		List	   *args = NIL;
		List	   *uncond = NIL;

		*bx = *(const BoolExpr *) n;
		if (*in_short == 0 && bx->args != NIL)
			collect_uncond_walker((Node *) linitial(bx->args), &uncond);
		foreach_ptr(Node, a, bx->args)
			args = lappend(args, foreach_current_index(a) == 0 ? fn(a, ctx) :
						   walk_short_branch(a, fn, ctx, in_short, uncond));
		bx->args = args;
		list_free(uncond);
		return (Node *) bx;
	}
	if (IsA(n, RowCompareExpr))
	{
		RowCompareExpr *rc = makeNode(RowCompareExpr);
		List	   *largs = NIL;
		List	   *rargs = NIL;
		List	   *uncond = NIL;

		*rc = *(const RowCompareExpr *) n;
		if (*in_short == 0)
		{
			if (rc->largs != NIL)
				collect_uncond_walker((Node *) linitial(rc->largs), &uncond);
			if (rc->rargs != NIL)
				collect_uncond_walker((Node *) linitial(rc->rargs), &uncond);
		}
		foreach_ptr(Node, a, rc->largs)
			largs = lappend(largs, foreach_current_index(a) == 0 ? fn(a, ctx) :
							walk_short_branch(a, fn, ctx, in_short, uncond));
		foreach_ptr(Node, a, rc->rargs)
			rargs = lappend(rargs, foreach_current_index(a) == 0 ? fn(a, ctx) :
							walk_short_branch(a, fn, ctx, in_short, uncond));
		rc->largs = largs;
		rc->rargs = rargs;
		list_free(uncond);
		return (Node *) rc;
	}
	if (IsA(n, JsonExpr))
	{
		JsonExpr   *je = makeNode(JsonExpr);
		List	   *passing = NIL;
		List	   *uncond = NIL;

		*je = *(const JsonExpr *) n;
		if (*in_short == 0)
			collect_uncond_walker(je->formatted_expr, &uncond);
		je->formatted_expr = fn(je->formatted_expr, ctx);
		je->path_spec = walk_short_branch(je->path_spec, fn, ctx, in_short, uncond);
		foreach_ptr(Node, v, je->passing_values)
			passing = lappend(passing, walk_short_branch(v, fn, ctx, in_short, uncond));
		je->passing_values = passing;
		if (je->on_empty != NULL)
		{
			JsonBehavior *b = makeNode(JsonBehavior);

			*b = *je->on_empty;
			b->expr = walk_short_branch(b->expr, fn, ctx, in_short, uncond);
			je->on_empty = b;
		}
		if (je->on_error != NULL)
		{
			JsonBehavior *b = makeNode(JsonBehavior);

			*b = *je->on_error;
			b->expr = walk_short_branch(b->expr, fn, ctx, in_short, uncond);
			je->on_error = b;
		}
		list_free(uncond);
		return (Node *) je;
	}
	return expression_tree_mutator(n, fn, ctx);
}
