/*
 * agg/order/latest.c - the first rows of each group, asked with a window function the window node of the scan (agg/win/window.c) cannot read
 *
 * `SELECT .. FROM (SELECT .., row_number() OVER (PARTITION BY k ORDER BY o) rn FROM t) s WHERE rn <= N` keeps the first N rows of o for each k. The window node reads it where k and o
 * are columns of the one table of the sub-select; an order or a partition by an expression, or a join inside the sub-select, are the groups' arrays of each column, ordered by o and
 * cut at N inside the group, unnested with their ordinal (rn is the ordinal):
 * `(SELECT k, (array_agg(c ORDER BY o))[1:N] a FROM t GROUP BY k) g, LATERAL unnest(g.a) WITH ORDINALITY u(c, rn)`. The scan runs the aggregates, and a group's transition takes the
 * first N inputs of its sort only (agg/order/cut.h). The rows of a tie in o are in no order in the window and in the arrays alike.
 *
 * rank() <= N and dense_rank() <= N (N up to SIFT_CUT_RANK_MAX) keep the rows that tie: the arrays are read whole and carry a cut of the rows of rank <= N, or of the N best values of o,
 * and the window function stays in the query over the unnested rows with the condition on it (the rank of a row that is left is its own: every row that sorts before it is left too).
 * The sort and partition expressions are arrays of their own when the sub-select does not read them. The planner hook plans the statement both ways and keeps the rewritten plan when
 * it runs the scan and costs less (agg/plan/cte.c).
 */
#include "postgres.h"

#include "catalog/pg_aggregate_d.h"
#include "catalog/pg_namespace_d.h"
#include "catalog/pg_type_d.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/optimizer.h"
#include "parser/parsetree.h"
#include "utils/fmgroids.h"
#include "utils/lsyscache.h"

#include "agg/order/cut.h"
#include "agg/order/order.h"

/* the rows `rn = 1`, `rn <= n` or `rn < n + 1` (or the same with the operands swapped) keep of column attno of the range table entry rti: n, or 0 for another condition */
static int64
row_bound(Node *qual, Index rti, AttrNumber *attno)
{
	OpExpr	   *op = (OpExpr *) qual;
	Node	   *l,
			   *r;
	const Const *c;
	const char *name;
	bool		swapped;
	int64		n;

	if (!IsA(qual, OpExpr) || list_length(op->args) != 2 || get_func_namespace(op->opfuncid) != PG_CATALOG_NAMESPACE)
		return 0;
	swapped = IsA(linitial(op->args), Const);
	l = swapped ? lsecond(op->args) : linitial(op->args);
	r = swapped ? linitial(op->args) : lsecond(op->args);
	if (!IsA(l, Var) || !IsA(r, Const) || ((Var *) l)->varno != (int) rti || ((Var *) l)->varlevelsup != 0 || ((Var *) l)->vartype != INT8OID || ((Const *) r)->constisnull)
		return 0;
	c = (const Const *) r;
	if (c->consttype == INT4OID)
		n = DatumGetInt32(c->constvalue);
	else if (c->consttype == INT8OID)
		n = DatumGetInt64(c->constvalue);
	else
		return 0;
	if ((name = get_opname(op->opno)) == NULL)
		return 0;
	*attno = ((Var *) l)->varattno;
	if (strcmp(name, "=") == 0)
		return n == 1 ? 1 : 0;
	if (strcmp(name, swapped ? ">=" : "<=") == 0)
		return Max(n, 0);
	if (strcmp(name, swapped ? ">" : "<") == 0)
		return Max(n - 1, 0);
	return 0;
}

static bool
count_window_funcs(Node *n, int *count)
{
	if (n == NULL)
		return false;
	if (IsA(n, WindowFunc))
		(*count)++;
	return expression_tree_walker(n, count_window_funcs, count);
}

static int
expr_index(List *list, Node *e)
{
	foreach_ptr(Node, x, list)
		if (equal(x, e))
			return foreach_current_index(x);
	return -1;
}

/* the window node reads columns of the one table of the sub-select: an expression of its PARTITION BY or ORDER BY, or a join, is the arrays' */
static bool
beyond_window_node(const Query *sub, const WindowClause *w)
{
	List	   *clauses = list_concat_copy(w->partitionClause, w->orderClause);

	if (list_length(sub->jointree->fromlist) != 1 || !IsA(linitial(sub->jointree->fromlist), RangeTblRef))
		return true;
	foreach_node(SortGroupClause, sgc, clauses)
		if (!IsA(get_sortgroupclause_expr(sgc, sub->targetList), Var))
			return true;
	return false;
}

/* array_agg(e ORDER BY the window's order): the order expressions are arguments of its own, numbered from 1 */
static Aggref *
array_of(Expr *e, List *order, List *tlist)
{
	Aggref	   *a = makeNode(Aggref);
	const Oid	t = exprType((Node *) e);
	Index		ref = 0;

	a->aggfnoid = F_ARRAY_AGG_ANYNONARRAY;
	a->aggtype = get_array_type(t);
	a->aggcollid = a->inputcollid = exprCollation((Node *) e);
	a->aggargtypes = list_make1_oid(t);
	a->args = list_make1(makeTargetEntry(copyObject(e), 1, NULL, false));
	a->aggkind = AGGKIND_NORMAL;
	a->aggsplit = AGGSPLIT_SIMPLE;
	a->aggno = a->aggtransno = -1;
	a->location = -1;
	foreach_node(SortGroupClause, o, order)
	{
		SortGroupClause *c = copyObject(o);
		TargetEntry *te = copyObject(get_sortgroupclause_tle(o, tlist));

		te->resno = list_length(a->args) + 1;
		te->resjunk = true;
		te->ressortgroupref = c->tleSortGroupRef = ++ref;
		a->args = lappend(a->args, te);
		a->aggorder = lappend(a->aggorder, c);
	}
	return a;
}

static Const *
int4_const(int32 v)
{
	return makeConst(INT4OID, -1, InvalidOid, sizeof(int32), Int32GetDatum(v), false, true);
}

/* the array of e as the grouped query gives it: cut to its first n elements, or whole with the cut of the rows of rank or dense_rank <= n */
static Expr *
array_column(Expr *e, const WindowClause *w, List *tlist, SiftCut cut)
{
	Aggref	   *a = array_of(e, w->orderClause, tlist);
	SubscriptingRef *s;

	if (cut.kind != SIFT_CUT_ROWS)
	{
		sift_agg_cut_mark(a, cut);
		return (Expr *) a;
	}
	s = makeNode(SubscriptingRef);
	s->refcontainertype = s->refrestype = a->aggtype;
	s->refelemtype = exprType((Node *) e);
	s->reftypmod = -1;
	s->refcollid = a->aggcollid;
	s->reflowerindexpr = list_make1(int4_const(1));
	s->refupperindexpr = list_make1(int4_const(cut.n));
	s->refexpr = (Expr *) a;
	return (Expr *) s;
}

/* unnest of column col of the grouped query, the array of e */
static RangeTblFunction *
unnest_of(Expr *e, int col, const char *name)
{
	RangeTblFunction *rf = makeNode(RangeTblFunction);
	const Oid	t = exprType((Node *) e);
	const Oid	coll = exprCollation((Node *) e);
	FuncExpr   *f = makeFuncExpr(F_UNNEST_ANYARRAY, t, list_make1(makeVar(1, col, get_array_type(t), -1, coll, 0)), coll, coll, COERCE_EXPLICIT_CALL);

	f->funcretset = true;
	rf->funcexpr = (Node *) f;
	rf->funccolcount = 1;
	rf->funccolnames = list_make1(makeString(pstrdup(name)));
	rf->funccoltypes = list_make1_oid(t);
	rf->funccoltypmods = list_make1_int(-1);
	rf->funccolcollations = list_make1_oid(coll);
	return rf;
}

typedef struct Cut
{
	Query	   *sub;
	WindowClause *w;
	TargetEntry *rn;
	SiftCut		cut;
	List	   *keys;			/* the expressions of the partition: columns 1.. of the grouped query */
	List	   *cols;			/* the expressions that have an array, after the keys */
} Cut;

/* the keys and the columns with an array; false when a column cannot be an array element or nothing but the partition and the row number is read */
static bool
cut_columns(Cut *c)
{
	bool		junk = false;

	foreach_node(SortGroupClause, k, c->w->partitionClause)
		c->keys = lappend(c->keys, get_sortgroupclause_expr(k, c->sub->targetList));
	foreach_node(TargetEntry, te, c->sub->targetList)
	{
		const Oid	t = exprType((Node *) te->expr);

		if (te->resjunk)
			junk = true;
		else if (junk)
			return false;
		if (te == c->rn || (te->resjunk && c->cut.kind == SIFT_CUT_ROWS))
			continue;
		if (expr_index(c->keys, (Node *) te->expr) >= 0 || expr_index(c->cols, (Node *) te->expr) >= 0)
			continue;
		if (!OidIsValid(get_array_type(t)) || type_is_array(t) || type_is_rowtype(t))
			return false;
		c->cols = lappend(c->cols, te->expr);
	}
	return c->cols != NIL;
}

/* the grouped query: the keys, then the array of each column */
static RangeTblEntry *
grouped(const Cut *c)
{
	Query	   *g = copyObject(c->sub);
	RangeTblEntry *rte = makeNode(RangeTblEntry);
	List	   *names = NIL;

	g->targetList = NIL;
	foreach_node(SortGroupClause, k, c->w->partitionClause)
	{
		TargetEntry *te = copyObject(get_sortgroupclause_tle(k, c->sub->targetList));

		te->resno = list_length(g->targetList) + 1;
		te->resjunk = false;
		te->resname = psprintf("k%d", te->resno);
		g->targetList = lappend(g->targetList, te);
		names = lappend(names, makeString(te->resname));
	}
	foreach_ptr(Expr, e, c->cols)
	{
		TargetEntry *te = makeTargetEntry(array_column(e, c->w, c->sub->targetList, c->cut), list_length(g->targetList) + 1, psprintf("a%d", foreach_current_index(e) + 1), false);

		g->targetList = lappend(g->targetList, te);
		names = lappend(names, makeString(te->resname));
	}
	g->windowClause = NIL;
	g->hasWindowFuncs = false;
	g->hasAggs = true;
	g->groupClause = list_copy(c->w->partitionClause);
	rte->rtekind = RTE_SUBQUERY;
	rte->subquery = g;
	rte->inFromCl = true;
	rte->eref = makeAlias("g", names);
	return rte;
}

/* the arrays unnested together (a ROWS FROM of one unnest each), with the ordinal as the last column for row_number */
static RangeTblEntry *
unnested(const Cut *c)
{
	RangeTblEntry *rte = makeNode(RangeTblEntry);
	List	   *names = NIL;

	foreach_ptr(Expr, e, c->cols)
	{
		char	   *name = psprintf("c%d", foreach_current_index(e) + 1);

		rte->functions = lappend(rte->functions, unnest_of(e, list_length(c->keys) + foreach_current_index(e) + 1, name));
		names = lappend(names, makeString(name));
	}
	if (c->cut.kind == SIFT_CUT_ROWS)
		names = lappend(names, makeString(pstrdup("rn")));
	rte->rtekind = RTE_FUNCTION;
	rte->funcordinality = c->cut.kind == SIFT_CUT_ROWS;
	rte->lateral = true;
	rte->inFromCl = true;
	rte->eref = makeAlias("u", names);
	return rte;
}

/* column te of the sub-select read from the rewrite: rn the ordinal (or the window over the rows left), a key of the groups, an element of the arrays (with its own modifier) */
static Expr *
column_of(const Cut *c, const TargetEntry *te)
{
	const Expr *e = te->expr;
	const int	key = expr_index(c->keys, (Node *) e);
	Expr	   *v;

	if (te == c->rn)
		return c->cut.kind == SIFT_CUT_ROWS ? (Expr *) makeVar(2, list_length(c->cols) + 1, INT8OID, -1, InvalidOid, 0) : copyObject(te->expr);
	if (key >= 0)
		return (Expr *) makeVar(1, key + 1, exprType((Node *) e), exprTypmod((Node *) e), exprCollation((Node *) e), 0);
	v = (Expr *) makeVar(2, expr_index(c->cols, (Node *) e) + 1, exprType((Node *) e), -1, exprCollation((Node *) e), 0);
	return exprTypmod((Node *) e) == -1 ? v : (Expr *) makeRelabelType(v, exprType((Node *) e), exprTypmod((Node *) e), exprCollation((Node *) e), COERCE_IMPLICIT_CAST);
}

/* the sub-select as the groups' arrays: it gives the same columns in the same positions */
static Query *
cut_query(const Cut *c)
{
	Query	   *top = makeNode(Query);
	RangeTblRef *g = makeNode(RangeTblRef),
			   *u = makeNode(RangeTblRef);

	foreach_node(TargetEntry, te, c->sub->targetList)
	{
		TargetEntry *t;

		if (te->resjunk && c->cut.kind == SIFT_CUT_ROWS)
			continue;
		t = makeTargetEntry(column_of(c, te), te->resno, te->resname, te->resjunk);
		t->ressortgroupref = c->cut.kind == SIFT_CUT_ROWS ? 0 : te->ressortgroupref;
		top->targetList = lappend(top->targetList, t);
	}
	g->rtindex = 1;
	u->rtindex = 2;
	top->commandType = CMD_SELECT;
	top->canSetTag = true;
	top->rtable = list_make2(grouped(c), unnested(c));
	top->jointree = makeFromExpr(list_make2(g, u), NULL);
	if (c->cut.kind != SIFT_CUT_ROWS)
	{
		top->windowClause = list_make1(copyObject(c->w));
		top->hasWindowFuncs = true;
	}
	return top;
}

/* the sub-select rti of q whose window the WHERE of q cuts, as the arrays when apply; whether it is one */
static bool
cut_of(Query *q, Index rti, bool apply)
{
	RangeTblEntry *rte = rt_fetch(rti, q->rtable);
	Cut			c = {.sub = rte->subquery};
	List	   *quals,
			   *bounds = NIL;
	AttrNumber	attno = 0;
	int64		n = 0;
	int			count = 0;
	Oid			fn;

	if (rte->rtekind != RTE_SUBQUERY || rte->lateral || !c.sub->hasWindowFuncs || q->jointree->quals == NULL)
		return false;
	quals = make_ands_implicit((Expr *) q->jointree->quals);
	foreach_ptr(Node, qual, quals)
	{
		AttrNumber	a = 0;
		const int64 b = row_bound(qual, rti, &a);

		if (b > 0 && (attno == 0 || a == attno))
		{
			attno = a;
			bounds = lappend(bounds, qual);
			n = n == 0 ? b : Min(n, b);
		}
	}
	if (bounds == NIL || attno < 1 || attno > list_length(c.sub->targetList) || !IsA((c.rn = list_nth_node(TargetEntry, c.sub->targetList, attno - 1))->expr, WindowFunc))
		return false;
	fn = ((WindowFunc *) c.rn->expr)->winfnoid;
	c.cut = (SiftCut) {fn == F_ROW_NUMBER ? SIFT_CUT_ROWS : fn == F_RANK_ ? SIFT_CUT_RANK : fn == F_DENSE_RANK_ ? SIFT_CUT_DENSE : SIFT_CUT_NONE, (int32) Min(n, PG_INT32_MAX >> 3)};
	count_window_funcs((Node *) c.sub->targetList, &count);
	if (c.cut.kind == SIFT_CUT_NONE || (c.cut.kind != SIFT_CUT_ROWS && n > SIFT_CUT_RANK_MAX) || count != 1 || list_length(c.sub->windowClause) != 1 ||
		((WindowFunc *) c.rn->expr)->aggfilter != NULL)
		return false;
	c.w = linitial_node(WindowClause, c.sub->windowClause);
	if (c.w->partitionClause == NIL || c.w->orderClause == NIL || !beyond_window_node(c.sub, c.w) || c.sub->commandType != CMD_SELECT || c.sub->setOperations != NULL ||
		c.sub->hasAggs || c.sub->hasTargetSRFs || c.sub->hasForUpdate || c.sub->hasSubLinks || c.sub->groupClause != NIL || c.sub->groupingSets != NIL ||
		c.sub->havingQual != NULL || c.sub->distinctClause != NIL || c.sub->sortClause != NIL || c.sub->limitOffset != NULL || c.sub->limitCount != NULL ||
		c.sub->rowMarks != NIL || contain_volatile_functions((Node *) c.sub) || !cut_columns(&c))
		return false;
	if (!apply)
		return true;
	rte->subquery = cut_query(&c);
	if (c.cut.kind == SIFT_CUT_ROWS)
	{
		quals = list_difference_ptr(quals, bounds);
		q->jointree->quals = quals == NIL ? NULL : (Node *) make_ands_explicit(quals);
	}
	return true;
}

/* the sub-selects that stand in the FROM list or under the inner joins of q (a condition of the WHERE is one of every row they leave) */
static bool
cut_in(Query *q, Node *n, bool apply)
{
	if (IsA(n, RangeTblRef))
		return cut_of(q, ((RangeTblRef *) n)->rtindex, apply);
	if (IsA(n, JoinExpr) && ((JoinExpr *) n)->jointype == JOIN_INNER)
	{
		const bool	left = cut_in(q, ((JoinExpr *) n)->larg, apply);

		return cut_in(q, ((JoinExpr *) n)->rarg, apply) || left;
	}
	return false;
}

bool
sift_agg_window_cut(Query *q, bool apply)
{
	bool		changed = false;

	if (q->commandType != CMD_SELECT || q->jointree == NULL)
		return false;
	foreach_ptr(Node, item, q->jointree->fromlist)
		changed |= cut_in(q, item, apply);
	return changed;
}
