/*
 * agg/plan/lateral_union.c - a LATERAL UNION [ALL] of sub-selects without FROM, or a LATERAL unnest(ARRAY[..]) of the row, as the sub-select of its arms' numbers (agg/plan/lateral_union.h).
 */
#include "postgres.h"

#include "catalog/pg_operator_d.h"
#include "catalog/pg_type_d.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/optimizer.h"
#include "parser/parse_coerce.h"
#include "parser/parsetree.h"
#include "rewrite/rewriteManip.h"
#include "utils/fmgroids.h"

#include "agg/agg.h"
#include "agg/plan/ast.h"
#include "agg/plan/flat_rewrite.h"
#include "agg/plan/lateral_union.h"
#include "agg/safety.h"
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
