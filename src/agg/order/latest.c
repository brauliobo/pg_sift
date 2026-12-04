/*
 * agg/order/latest.c - the first rows of each group, asked with a window function the window node of the scan (agg/win/window.c) cannot read
 *
 * `SELECT .. FROM (SELECT .., row_number() OVER (PARTITION BY k ORDER BY o) rn FROM t) s WHERE rn <= N` keeps the first N rows of o for each k. The window node reads it where k and o
 * are columns of the one table of the sub-select; an order or a partition by an expression, or a join inside the sub-select, are the groups' array of rows (a row of the columns when
 * there are more), ordered by o and cut at N inside the group, unnested with their ordinal (rn is the ordinal):
 * `(SELECT k, (array_agg(ROW(c, d) ORDER BY o))[1:N] a FROM t GROUP BY k) g, LATERAL unnest(g.a) WITH ORDINALITY u(c, d, rn)`. The scan runs the aggregates, and a group's transition takes the
 * first N inputs of its sort only (agg/order/cut.h). The rows of a tie in o are in no order in the window and in the arrays alike.
 *
 * rank() <= N and dense_rank() <= N (N up to SIFT_CUT_RANK_MAX) keep the rows that tie: the arrays are read whole and carry a cut of the rows of rank <= N, or of the N best values of o,
 * and the window function stays in the query over the unnested rows with the condition on it (the rank of a row that is left is its own: every row that sorts before it is left too).
 * The sort and partition expressions are arrays of their own when the sub-select does not read them. The planner hook plans the statement both ways and keeps the rewritten plan when
 * it runs the scan and costs less (agg/plan/cte.c).
 */
#include "postgres.h"

#include "catalog/pg_aggregate_d.h"
#include "catalog/pg_inherits.h"
#include "catalog/pg_namespace_d.h"
#include "catalog/pg_type_d.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/optimizer.h"
#include "parser/parsetree.h"
#include "parser/parse_clause.h"
#include "parser/parse_oper.h"
#include "utils/fmgroids.h"
#include "utils/lsyscache.h"
#include "utils/typcache.h"

#include "agg/order/cut.h"
#include "agg/order/order.h"
#include "agg/ht/ht.h"
#include "agg/plan/flat_rewrite.h"
#include "agg/safety.h"
#include "agg/unique_key.h"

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
		return n > 1 ? n - 1 : 0;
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

static bool
sift_agg_topk_tie_safe(const Expr *expr)
{
	switch (exprType((const Node *) expr))
	{
		case TEXTOID:
		case VARCHAROID:
			return sift_text_bytes_equal(exprCollation((const Node *) expr));
		case NUMERICOID:
			return exprTypmod((const Node *) expr) >= VARHDRSZ;
		case BOOLOID:
		case INT2OID:
		case INT4OID:
		case INT8OID:
		case DATEOID:
		case TIMESTAMPOID:
		case TIMESTAMPTZOID:
		case UUIDOID:
			return true;
		default:
			return false;
	}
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

static void
function_column(RangeTblFunction *rf, const Expr *e, char *name)
{
	rf->funccolcount++;
	rf->funccolnames = lappend(rf->funccolnames, makeString(name));
	rf->funccoltypes = lappend_oid(rf->funccoltypes, exprType((const Node *) e));
	rf->funccoltypmods = lappend_int(rf->funccoltypmods, exprTypmod((const Node *) e));
	rf->funccolcollations = lappend_oid(rf->funccolcollations, exprCollation((const Node *) e));
}

static RangeTblFunction *
unnest_of(Expr *e, int col, int field)
{
	RangeTblFunction *rf = makeNode(RangeTblFunction);
	const Oid	t = exprType((Node *) e);
	const Oid	coll = exprCollation((Node *) e);
	FuncExpr   *f = makeFuncExpr(F_UNNEST_ANYARRAY, t, list_make1(makeVar(1, col, get_array_type(t), -1, coll, 0)), coll, coll, COERCE_EXPLICIT_CALL);

	f->funcretset = true;
	rf->funcexpr = (Node *) f;
	if (IsA(e, RowExpr))
	{
		foreach_ptr(Expr, arg, ((RowExpr *) e)->args)
			function_column(rf, arg, psprintf("c%d", field++));
	}
	else
	{
		function_column(rf, e, psprintf("c%d", field));
		rf->funccoltypmods = list_make1_int(-1);
	}
	return rf;
}

static int
field_count(const Expr *e)
{
	return IsA(e, RowExpr) ? list_length(((const RowExpr *) e)->args) : 1;
}

typedef struct Cut
{
	Query	   *sub;
	WindowClause *w;
	TargetEntry *rn;
	SiftCut		cut;
	List	   *keys;			/* the expressions of the partition: columns 1.. of the grouped query */
	List	   *cols;			/* the expressions that have an array, after the keys */
	int			nfields;
} Cut;

static bool
dense_text_cut(const Cut *c)
{
	bool		text = false;
	int			payload = 0;

	foreach_node(SortGroupClause, key, c->w->partitionClause)
	{
		Expr	   *expr = (Expr *) get_sortgroupclause_expr(key, c->sub->targetList);

		if (!sift_agg_topk_tie_safe(expr))
			return false;
		text |= exprType((Node *) expr) == TEXTOID || exprType((Node *) expr) == VARCHAROID;
	}
	foreach_node(SortGroupClause, key, c->w->orderClause)
		if (!sift_agg_topk_tie_safe((Expr *) get_sortgroupclause_expr(key, c->sub->targetList)))
			return false;
	foreach_node(TargetEntry, te, c->sub->targetList)
		if (te != c->rn && get_sortgroupref_clause_noerr(te->ressortgroupref, c->w->partitionClause) == NULL &&
			get_sortgroupref_clause_noerr(te->ressortgroupref, c->w->orderClause) == NULL)
			payload++;
	return text && payload <= 1;
}


static bool
cut_add_column(Cut *c, Expr *expr)
{
	const Oid	t = exprType((Node *) expr);

	if (expr_index(c->keys, (Node *) expr) >= 0 || expr_index(c->cols, (Node *) expr) >= 0)
		return true;
	if (!OidIsValid(get_array_type(t)) || type_is_array(t))
		return false;
	if (type_is_rowtype(t) && (t != RECORDOID || !IsA(expr, RowExpr) || field_count(expr) == 0))
		return false;
	c->cols = lappend(c->cols, expr);
	c->nfields += field_count(expr);
	return true;
}

/*
 * the keys and the columns with an array; false when a column cannot be an array element or nothing but the partition and the row number is read, or when equal keys may differ
 * (1.0 and 1.00, 'a' and 'A' of a nondeterministic collation): the group gives each row the key of one of them
 */
static bool
cut_columns(Cut *c)
{
	bool		junk = false;

	foreach_node(SortGroupClause, k, c->w->partitionClause)
	{
		Node	   *key = get_sortgroupclause_expr(k, c->sub->targetList);

		if (!agg_type_equal_image(exprType(key), exprCollation(key)))
			return false;
		c->keys = lappend(c->keys, key);
	}
	foreach_node(TargetEntry, te, c->sub->targetList)
	{
		if (te->resjunk)
			junk = true;
		else if (junk)
			return false;
		if (te == c->rn || (te->resjunk && c->cut.kind == SIFT_CUT_ROWS))
			continue;
		if (!cut_add_column(c, te->expr))
			return false;
	}
	return true;
}

/* the columns as the element of one array: a row of their fields when there are more, so a tie in the order cannot pair the fields of different rows */
static Expr *
element_of(const Cut *c)
{
	RowExpr    *row;

	if (list_length(c->cols) == 1)
		return linitial(c->cols);
	row = makeNode(RowExpr);
	row->row_typeid = RECORDOID;
	row->row_format = COERCE_IMPLICIT_CAST;
	row->location = -1;
	foreach_ptr(Expr, e, c->cols)
		row->args = list_concat(row->args, IsA(e, RowExpr) ? list_copy(((RowExpr *) e)->args) : list_make1(e));
	for (int f = 1; f <= list_length(row->args); f++)
		row->colnames = lappend(row->colnames, makeString(psprintf("c%d", f)));
	return (Expr *) row;
}

/* the grouped query: the keys, then the array of the rows */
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
	g->targetList = lappend(g->targetList, makeTargetEntry(array_column(element_of(c), c->w, c->sub->targetList, c->cut), list_length(g->targetList) + 1, pstrdup("a"), false));
	names = lappend(names, makeString(pstrdup("a")));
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

/* the array unnested, with the ordinal as the last column for row_number */
static RangeTblEntry *
unnested(const Cut *c)
{
	RangeTblEntry *rte = makeNode(RangeTblEntry);
	RangeTblFunction *rf = unnest_of(element_of(c), list_length(c->keys) + 1, 1);
	List	   *names = list_copy(rf->funccolnames);

	rte->functions = list_make1(rf);
	if (c->cut.kind == SIFT_CUT_ROWS)
		names = lappend(names, makeString(pstrdup("rn")));
	rte->rtekind = RTE_FUNCTION;
	rte->funcordinality = c->cut.kind == SIFT_CUT_ROWS;
	rte->lateral = true;
	rte->inFromCl = true;
	rte->eref = makeAlias("u", names);
	return rte;
}

static Expr *
column_of(const Cut *c, const Expr *e)
{
	const int	key = expr_index(c->keys, (Node *) e);
	const int	col = expr_index(c->cols, (Node *) e);
	int			field = 1;
	Expr	   *v;

	if (key >= 0)
		return (Expr *) makeVar(1, key + 1, exprType((Node *) e), exprTypmod((Node *) e), exprCollation((Node *) e), 0);
	for (int i = 0; i < col; i++)
		field += field_count(list_nth(c->cols, i));
	if (IsA(e, RowExpr))
	{
		RowExpr    *row = copyObject((RowExpr *) e);

		row->args = NIL;
		foreach_ptr(Expr, arg, ((const RowExpr *) e)->args)
			row->args = lappend(row->args, makeVar(2, field++, exprType((Node *) arg), exprTypmod((Node *) arg), exprCollation((Node *) arg), 0));
		return (Expr *) row;
	}
	if (list_length(c->cols) > 1)
		return (Expr *) makeVar(2, field, exprType((Node *) e), exprTypmod((Node *) e), exprCollation((Node *) e), 0);
	v = (Expr *) makeVar(2, field, exprType((Node *) e), -1, exprCollation((Node *) e), 0);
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
		Expr	   *expr;

		if (te->resjunk && c->cut.kind == SIFT_CUT_ROWS)
			continue;
		expr = te != c->rn ? column_of(c, te->expr) : c->cut.kind != SIFT_CUT_ROWS ? copyObject(te->expr) :
			(Expr *) makeVar(2, c->nfields + 1, INT8OID, -1, InvalidOid, 0);
		t = makeTargetEntry(expr, te->resno, te->resname, te->resjunk);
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
	if (bounds == NIL || n > SIFT_CUT_MAX || attno < 1 || attno > list_length(c.sub->targetList) || !IsA((c.rn = list_nth_node(TargetEntry, c.sub->targetList, attno - 1))->expr, WindowFunc))
		return false;
	fn = ((WindowFunc *) c.rn->expr)->winfnoid;
	c.cut = (SiftCut) {fn == F_ROW_NUMBER ? SIFT_CUT_ROWS : fn == F_RANK_ ? SIFT_CUT_RANK : fn == F_DENSE_RANK_ ? SIFT_CUT_DENSE : SIFT_CUT_NONE, (int32) n};
	count_window_funcs((Node *) c.sub->targetList, &count);
	if (c.cut.kind == SIFT_CUT_NONE || (c.cut.kind != SIFT_CUT_ROWS && n > SIFT_CUT_RANK_MAX) || count != 1 || list_length(c.sub->windowClause) != 1 ||
		((WindowFunc *) c.rn->expr)->aggfilter != NULL)
		return false;
	c.w = linitial_node(WindowClause, c.sub->windowClause);
	if (c.w->partitionClause == NIL || c.w->orderClause == NIL || !(beyond_window_node(c.sub, c.w) || (c.cut.kind == SIFT_CUT_DENSE && dense_text_cut(&c))) || c.sub->commandType != CMD_SELECT || c.sub->setOperations != NULL ||
		c.sub->hasAggs || c.sub->hasTargetSRFs || c.sub->hasForUpdate || c.sub->hasSubLinks || c.sub->groupClause != NIL || c.sub->groupingSets != NIL ||
		c.sub->havingQual != NULL || c.sub->distinctClause != NIL || c.sub->sortClause != NIL || c.sub->limitOffset != NULL || c.sub->limitCount != NULL ||
		c.sub->rowMarks != NIL || contain_volatile_functions((Node *) c.sub) || !cut_columns(&c) || c.cols == NIL)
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

bool
sift_agg_first_value_distinct(Query *q, bool apply)
{
	const WindowClause *w;
	List	   *outputs = NIL;

	if (q->commandType != CMD_SELECT || q->hasTargetSRFs || !q->hasWindowFuncs || q->hasDistinctOn || q->distinctClause == NIL ||
		q->limitOption == LIMIT_OPTION_WITH_TIES || list_length(q->windowClause) != 1)
		return false;
	w = linitial_node(WindowClause, q->windowClause);
	if (w->partitionClause == NIL || w->orderClause == NIL || w->frameOptions != FRAMEOPTION_DEFAULTS ||
		contain_volatile_functions((Node *) q->targetList))
		return false;
	foreach_node(TargetEntry, te, q->targetList)
	{
		const WindowFunc *f = (const WindowFunc *) te->expr;

		if (te->resjunk || get_sortgroupref_clause_noerr(te->ressortgroupref, w->partitionClause) != NULL)
			continue;
		if (!IsA(f, WindowFunc) || f->winfnoid != F_FIRST_VALUE || f->winref != w->winref || list_length(f->args) != 1 ||
			!IsA(linitial(f->args), Var))
			return false;
		outputs = lappend(outputs, te);
	}
	foreach_node(SortGroupClause, key, w->partitionClause)
		if (get_sortgroupref_clause_noerr(key->tleSortGroupRef, q->distinctClause) == NULL)
			return false;
	if (outputs == NIL)
		return false;
	foreach_node(SortGroupClause, key, q->sortClause)
		if (get_sortgroupref_clause_noerr(key->tleSortGroupRef, w->partitionClause) == NULL)
			return false;
	if (apply)
	{
		foreach_node(TargetEntry, te, outputs)
		{
			Expr	   *value = linitial(((WindowFunc *) te->expr)->args);
			const int32	mod = exprTypmod((Node *) te->expr);
			const Oid	coll = exprCollation((Node *) te->expr);

			te->expr = exprTypmod((Node *) value) == mod && exprCollation((Node *) value) == coll ? value :
				(Expr *) makeRelabelType(value, exprType((Node *) te->expr), mod, coll, COERCE_IMPLICIT_CAST);
		}
		foreach_node(SortGroupClause, key, w->partitionClause)
			if (get_sortgroupref_clause_noerr(key->tleSortGroupRef, q->sortClause) == NULL)
				q->sortClause = lappend(q->sortClause, key);
		q->distinctClause = list_copy_head(q->sortClause, list_length(w->partitionClause));
		foreach_node(SortGroupClause, key, w->orderClause)
			if (get_sortgroupref_clause_noerr(key->tleSortGroupRef, q->sortClause) == NULL)
				q->sortClause = lappend(q->sortClause, key);
		q->windowClause = NIL;
		q->hasWindowFuncs = false;
		q->hasDistinctOn = true;
	}
	return true;
}

int32
sift_agg_topk_limit(Query *s, bool *unique)
{
	Query		shape = *s;
	const Const *limit;
	int64		k;
	SiftAggKey *keys;
	int			n = 0;
	Oid			relid;
	bool		image = true,
				ordered_unique;

	if (s->limitOption != LIMIT_OPTION_COUNT || s->limitCount == NULL || s->hasAggs || s->groupClause != NIL || s->sortClause == NIL)
		return 0;
	limit = (const Const *) eval_const_expressions(NULL, s->limitCount);
	if (!IsA(limit, Const) || limit->constisnull || limit->consttype != INT8OID)
		return 0;
	k = DatumGetInt64(limit->constvalue);
	shape.limitCount = NULL;
	if (k < 1 || k > 32 || !sift_agg_one_table(&shape) || rt_fetch(1, s->rtable)->tablesample != NULL)
		return 0;
	if (k == 1 && count_nonjunk_tlist_entries(s->targetList) == 1 && !get_sortgroupclause_tle(linitial(s->sortClause), s->targetList)->resjunk)
		return 0;
	foreach_node(TargetEntry, te, s->targetList)
	{
		const Oid	type = exprType((Node *) te->expr);

		if (!IsA(te->expr, Var) || ((Var *) te->expr)->varlevelsup != 0 || ((Var *) te->expr)->varattno <= 0 ||
			(!te->resjunk && (!OidIsValid(get_array_type(type)) || type_is_array(type) || type_is_rowtype(type))))
			return 0;
		image &= te->resjunk || sift_agg_topk_tie_safe(te->expr);
	}
	keys = palloc_array(SiftAggKey, list_length(s->sortClause));
	foreach_node(SortGroupClause, sc, s->sortClause)
	{
		const Var  *v = (const Var *) get_sortgroupclause_expr(sc, s->targetList);
		const TypeCacheEntry *tc = lookup_type_cache(v->vartype, TYPECACHE_EQ_OPR);

		if (sc->eqop != tc->eq_opr)
			return 0;
		if (v->vartype == INT2OID || v->vartype == INT4OID || v->vartype == INT8OID)
			keys[n++] = (SiftAggKey) {.expr = (const Node *) v,.opno = sc->eqop,.collid = v->varcollid};
	}
	relid = rt_fetch(1, s->rtable)->relid;
	ordered_unique = n > 0 && !has_subclass(relid) && sift_agg_unique_key(relid, 1, 0, n, keys);
	if (unique != NULL)
		*unique = ordered_unique;
	if (!image && !ordered_unique)
		return 0;
	return (int32) k;
}

Query *
sift_agg_grouped_topk(Query *sub, int32 k, bool unique)
{
	WindowClause *w = makeNode(WindowClause);
	Cut			c = {.sub = sub,.w = w,.cut = {SIFT_CUT_ROWS, k}};

	w->partitionClause = sub->groupClause;
	w->orderClause = sub->sortClause;
	foreach_node(TargetEntry, te, unique ? NIL : sub->targetList)
	{
		SortGroupClause *key;
		Oid			lt,
					eq;

		if (te->resjunk || get_sortgroupref_clause_noerr(te->ressortgroupref, w->partitionClause) != NULL)
			continue;
		get_sort_group_operators(exprType((Node *) te->expr), true, true, false, &lt, &eq, NULL, NULL);
		key = get_sortgroupref_clause_noerr(te->ressortgroupref, w->orderClause);
		if (key != NULL && key->eqop == eq)
			continue;
		Assert(key == NULL);
		key = makeNode(SortGroupClause);
		key->tleSortGroupRef = assignSortGroupRef(te, sub->targetList);
		key->sortop = lt;
		key->eqop = eq;
		w->orderClause = lappend(w->orderClause, key);
	}
	sub->groupClause = sub->sortClause = NIL;
	sub->limitCount = NULL;
	if (!cut_columns(&c))
		return NULL;
	if (c.cols == NIL)
		cut_add_column(&c, (Expr *) int4_const(0));
	return cut_query(&c);
}
