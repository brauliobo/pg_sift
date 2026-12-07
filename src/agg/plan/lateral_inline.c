/*
 * agg/plan/lateral_inline.c - a one-row LATERAL sub-select the aggregate scan takes once the query computes its outputs (agg/plan/flat_rewrite.h):
 * - a LATERAL (SELECT exprs [WHERE gate] LIMIT 1) without FROM gives one row of exprs for each row of its left side (none or nulls where the gate fails): its columns are the exprs, the gate a
 *   condition of the query (CASE WHEN gate THEN expr END under a LEFT JOIN). An expr that may raise moves only where it runs for the same rows as the sub-select's;
 * - an output that may raise of a LATERAL (.. LIMIT 1) with FROM is computed by the query from the columns it reads, for the rows the sub-select gave one (the aggregate scan plans a
 *   lookup that computes its outputs for every key), under the same rule.
 */
#include "postgres.h"

#include "catalog/pg_type_d.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/optimizer.h"
#include "parser/parsetree.h"
#include "rewrite/rewriteManip.h"
#include "utils/fmgroids.h"

#include "agg/agg.h"
#include "agg/plan/cte_read.h"
#include "agg/plan/flat_rewrite.h"
#include "agg/plan/ast.h"
#include "agg/safety.h"
#include "agg/unnest/jsonb.h"

static bool sift_agg_one_row_query(Query *sq);

/* a sub-select of one row without FROM: its select list reads the query a level up, its WHERE (a gate) too */
static bool
fromless_row(RangeTblEntry *rte)
{
	Query	   *s = rte->subquery;

	return rte->rtekind == RTE_SUBQUERY && sift_agg_one_row_query(s) && s->rtable == NIL && s->jointree->fromlist == NIL && !s->hasAggs && !s->hasWindowFuncs &&
		!s->hasTargetSRFs && !s->hasSubLinks && s->groupClause == NIL && s->havingQual == NULL && s->distinctClause == NIL && s->limitOffset == NULL &&
		s->setOperations == NULL && s->cteList == NIL && !agg_node_may_raise(s->jointree->quals);
}

typedef struct Inline
{
	Index		rti;			/* the sub-select's entry, and the join's (0: none), whose columns name the sub-select's */
	Index		jrti;
	Index		outer_oj;		/* for inlined LEFT JOIN LATERAL mapping: outer->rtindex removed from dim vars, kept on elem vars */
	Index		elem_rti;		/* mapped element relid after OffsetVarNodes (0 when none) */
	Index		dim_rti;		/* mapped dimension relid after OffsetVarNodes (0 when none) */
	List	   *cols;			/* the expression each column of it becomes, in the terms of the query; NULL: the column stays */
	int			depth;
	bool		whole;			/* a whole-row reference of the entry, or a column of the join's */
	Bitmapset  *raising;		/* the columns that may raise */
	Bitmapset  *read;			/* the raising columns read, and those read where every row reaching the read evaluates them */
	Bitmapset  *always;
} Inline;

typedef struct SplitNull
{
	Index		elem_rti;
	Index		dim_rti;
	int			depth;
	Bitmapset  *elem_null;
	Bitmapset  *dim_null;
} SplitNull;

static Node *
split_null_mutator(Node *n, SplitNull *sn)
{
	Node	   *r;

	if (n == NULL)
		return NULL;
	if (IsA(n, Var))
	{
		Var		   *v = (Var *) copyObject(n);

		if (v->varlevelsup == sn->depth)
		{
			if (v->varno == (int) sn->dim_rti)
				v->varnullingrels = bms_union(v->varnullingrels, sn->dim_null);
			else if (v->varno == (int) sn->elem_rti)
				v->varnullingrels = bms_union(v->varnullingrels, sn->elem_null);
		}
		return (Node *) v;
	}
	if (!IsA(n, Query))
		return expression_tree_mutator(n, split_null_mutator, sn);
	sn->depth++;
	r = (Node *) query_tree_mutator((Query *) n, split_null_mutator, sn, 0);
	sn->depth--;
	return r;
}

static Node *
inline_mutator(Node *n, Inline *in)
{
	Node	   *r;

	if (n == NULL)
		return NULL;
	if (IsA(n, Var) && ((Var *) n)->varlevelsup == in->depth && ((Var *) n)->varno == in->rti && list_nth(in->cols, ((Var *) n)->varattno - 1) != NULL)
	{
		Node	   *col = copyObject(list_nth(in->cols, ((Var *) n)->varattno - 1));
		Bitmapset  *vnull = ((Var *) n)->varnullingrels;

		if (in->dim_rti != 0 && in->outer_oj != 0)
		{
			SplitNull	sn = {
				.elem_rti = in->elem_rti,
				.dim_rti = in->dim_rti,
				.depth = 0,
				.elem_null = bms_del_member(bms_copy(vnull), in->rti),
				.dim_null = bms_del_member(bms_del_member(bms_copy(vnull), in->rti), in->outer_oj)
			};

			r = split_null_mutator(col, &sn);
		}
		else
			r = add_nulling_relids(col, bms_make_singleton(in->rti), vnull);
		IncrementVarSublevelsUp(r, in->depth, 0);
		return r;
	}
	if (!IsA(n, Query))
		return expression_tree_mutator(n, inline_mutator, in);
	in->depth++;
	r = (Node *) query_tree_mutator((Query *) n, inline_mutator, in, 0);
	in->depth--;
	return r;
}

/* the columns of the entry that n reads (whole: a whole-row reference), at any level below the query */
static bool
cols_walker(Node *n, Inline *in)
{
	bool		r;

	if (n == NULL)
		return false;
	CHECK_FOR_INTERRUPTS();
	SIFT_SKIP_CONST_LIST(n, false);
	if (IsA(n, Var) && ((Var *) n)->varlevelsup == in->depth && in->jrti != 0 && ((Var *) n)->varno == in->jrti)
		in->whole = true;
	if (IsA(n, Var) && ((Var *) n)->varlevelsup == in->depth && ((Var *) n)->varno == in->rti)
	{
		in->whole |= ((Var *) n)->varattno <= 0;
		if (((Var *) n)->varattno > 0 && bms_is_member(((Var *) n)->varattno, in->raising))
			in->read = bms_add_member(in->read, ((Var *) n)->varattno);
		return false;
	}
	if (!IsA(n, Query))
		return expression_tree_walker(n, cols_walker, in);
	in->depth++;
	r = query_tree_walker((Query *) n, cols_walker, in, 0);
	in->depth--;
	return r;
}

/* the columns of the entry read where every input row evaluates them: down calls that evaluate each argument (no CASE, COALESCE, AND or OR, which may skip one) */
static void
always_read(Node *n, Inline *in)
{
	if (IsA(n, Var) && ((Var *) n)->varlevelsup == 0 && ((Var *) n)->varno == in->rti && ((Var *) n)->varattno > 0)
		in->always = bms_add_member(in->always, ((Var *) n)->varattno);
	else if (IsA(n, FuncExpr) || IsA(n, OpExpr))
		foreach_ptr(Node, a, IsA(n, FuncExpr) ? ((FuncExpr *) n)->args : ((OpExpr *) n)->args)
			always_read(a, in);
	else if (IsA(n, RelabelType))
		always_read((Node *) ((RelabelType *) n)->arg, in);
	else if (IsA(n, CoerceViaIO))
		always_read((Node *) ((CoerceViaIO *) n)->arg, in);
}

/* the arguments of the aggregates without FILTER of the level, which run for each row of a group */
static bool
agg_args_walker(Node *n, Inline *in)
{
	if (n == NULL || IsA(n, Query))
		return false;
	SIFT_SKIP_CONST_LIST(n, false);
	if (IsA(n, Aggref) && ((Aggref *) n)->agglevelsup == 0)
	{
		if (((Aggref *) n)->aggfilter == NULL)
			foreach_node(TargetEntry, te, ((Aggref *) n)->args)
				always_read((Node *) te->expr, in);
		return false;
	}
	return expression_tree_walker(n, agg_args_walker, in);
}

/* the rows of a set-returning function of the row, or of a sub-select that only selects columns of one */
static bool
function_rows(const RangeTblEntry *rte)
{
	const Query *s = rte->subquery;

	if (rte->rtekind == RTE_FUNCTION)
		return true;
	return rte->rtekind == RTE_SUBQUERY && list_length(s->rtable) == 1 && list_length(s->jointree->fromlist) == 1 && s->jointree->quals == NULL &&
		IsA(linitial(s->jointree->fromlist), RangeTblRef) && linitial_node(RangeTblEntry, s->rtable)->rtekind == RTE_FUNCTION && !s->hasAggs &&
		!s->hasWindowFuncs && !s->hasTargetSRFs && !s->hasSubLinks && s->groupClause == NIL && s->havingQual == NULL && s->distinctClause == NIL &&
		s->sortClause == NIL && s->limitCount == NULL && s->limitOffset == NULL && s->setOperations == NULL && s->cteList == NIL;
}

/*
 * a left side that gives every row of its table, whatever the order of its joins: the table, or the table LEFT JOINed to set-returning functions of its row (function_rows), which a lateral of their columns
 * stays above in every plan (items: those functions and their joins)
 */
static bool
table_rows(const Query *q, Node *n, Relids *items)
{
	const JoinExpr *j = (const JoinExpr *) n;

	if (IsA(n, RangeTblRef))
		return rt_fetch(((RangeTblRef *) n)->rtindex, q->rtable)->rtekind == RTE_RELATION;
	if (!IsA(n, JoinExpr) || j->jointype != JOIN_LEFT || !IsA(j->rarg, RangeTblRef) || !function_rows(rt_fetch(((RangeTblRef *) j->rarg)->rtindex, q->rtable)))
		return false;
	*items = bms_add_members(bms_add_member(*items, ((RangeTblRef *) j->rarg)->rtindex), j->rtindex != 0 ? bms_make_singleton(j->rtindex) : NULL);
	return table_rows(q, j->larg, items);
}

/*
 * May the sub-select's columns that can raise move to where the query reads them: the lateral joins the rows of the table (table_rows) in a grouped query whose WHERE and ON read none of its
 * functions (the filters of the table run before it in both plans), no condition of the query reads them, and each one read is read by a key or an aggregate of every row, as the sub-select
 * evaluates it for every row that reaches it
 */
static bool
raising_inline_ok(Query *q, Inline *in, JoinExpr *j)
{
	Relids		items = NULL;
	Relids		qvars;
	Relids		jvars;

	if (bms_is_empty(in->raising))
		return true;
	if (list_length(q->jointree->fromlist) != 1 || linitial(q->jointree->fromlist) != j || !table_rows(q, j->larg, &items) ||
		(!q->hasAggs && q->groupClause == NIL) || q->hasWindowFuncs || q->hasTargetSRFs || q->groupingSets != NIL ||
		checkExprHasSubLink(q->jointree->quals) || checkExprHasSubLink(j->quals))
		return false;
	qvars = pull_varnos(NULL, q->jointree->quals);
	jvars = pull_varnos(NULL, j->quals);
	if (bms_overlap(qvars, items) || bms_overlap(jvars, items) ||
		bms_is_member(in->rti, qvars) || bms_is_member(in->rti, jvars) ||
		(in->jrti != 0 && (bms_is_member(in->jrti, qvars) || bms_is_member(in->jrti, jvars))))
		return false;
	cols_walker((Node *) q->targetList, in);
	cols_walker(q->havingQual, in);
	foreach_node(SortGroupClause, sgc, q->groupClause)
		always_read(sift_agg_ungroup_expr(q, (Node *) get_sortgroupclause_expr(sgc, q->targetList)), in);
	agg_args_walker((Node *) q->targetList, in);
	agg_args_walker(q->havingQual, in);
	return bms_is_subset(in->read, in->always);
}

static bool
on_true(const JoinExpr *j)
{
	const Const *c = (const Const *) j->quals;

	return c == NULL || (IsA(c, Const) && !c->constisnull && DatumGetBool(c->constvalue));
}

/* a join whose right side gives its rows for every row of its left side: an inner join, or a LEFT JOIN on true */
static bool
on_every_row(const JoinExpr *j)
{
	return j->jointype != JOIN_LEFT || on_true(j);
}

bool
sift_agg_lateral_raising_ok(Query *q, Index rti, Bitmapset *raising)
{
	JoinExpr   *j = list_length(q->jointree->fromlist) == 1 ? linitial(q->jointree->fromlist) : NULL;
	Inline		in = {.rti = rti,.raising = raising};

	if (bms_is_empty(raising))
		return true;
	if (j == NULL || !IsA(j, JoinExpr) || (j->jointype != JOIN_INNER && j->jointype != JOIN_LEFT) || !on_every_row(j) || !IsA(j->rarg, RangeTblRef) ||
		((RangeTblRef *) j->rarg)->rtindex != rti)
		return false;
	in.jrti = j->rtindex;
	return raising_inline_ok(q, &in, j);
}

/* an expression of a sub-select in the terms of the query a level up */
static Node *
lifted(Node *e)
{
	e = copyObject(e);
	IncrementVarSublevelsUp(e, -1, 1);
	return e;
}

/* the columns of a sub-select without FROM: the expressions of its select list, NULL where the gate fails under a LEFT JOIN */
static void
fromless_cols(const Query *s, JoinType jointype, Inline *in)
{
	foreach_node(TargetEntry, te, s->targetList)
	{
		Node	   *e = lifted((Node *) te->expr);

		if (agg_node_may_raise(e))
			in->raising = bms_add_member(in->raising, te->resno);
		in->cols = lappend(in->cols, s->jointree->quals != NULL && jointype == JOIN_LEFT ? sift_agg_case_when(lifted(s->jointree->quals), e) : e);
	}
}

/* a one-row sub-select of a FROM list whose outputs that may raise move out of it: none of them is a key of its order, and no sub-select reads its columns (hoist_mutator moves expressions) */
static bool
raising_lookup(RangeTblEntry *rte, Inline *in)
{
	Query	   *s = rte->subquery;

	if (rte->rtekind != RTE_SUBQUERY || !sift_agg_one_row_query(s) || s->jointree->fromlist == NIL || s->hasAggs || s->hasWindowFuncs || s->hasTargetSRFs || s->hasSubLinks ||
		s->groupClause != NIL || s->setOperations != NULL || s->distinctClause != NIL || s->limitOffset != NULL)
		return false;
	foreach_node(TargetEntry, te, s->targetList)
		if (!te->resjunk && agg_node_may_raise((Node *) te->expr))
		{
			if (te->ressortgroupref != 0)
				return false;
			in->raising = bms_add_member(in->raising, te->resno);
		}
	return !bms_is_empty(in->raising);
}

typedef struct Hoist
{
	Index		rti;
	Query	   *s;
	RangeTblEntry *rte;
} Hoist;

/* the output of s that is the expression e, added before the junk columns (a new column of the entry) when there is none */
static AttrNumber
output_of(Hoist *h, Expr *e, const char *name)
{
	int			at = 0;
	TargetEntry *te;

	foreach_node(TargetEntry, o, h->s->targetList)
	{
		if (!o->resjunk && equal(o->expr, e))
			return o->resno;
		at += !o->resjunk;
	}
	te = makeTargetEntry((Expr *) copyObject(e), at + 1, pstrdup(name), false);
	h->s->targetList = list_insert_nth(h->s->targetList, at, te);
	h->rte->eref->colnames = lappend(h->rte->eref->colnames, makeString(te->resname));
	foreach_node(TargetEntry, o, h->s->targetList)
		o->resno = foreach_current_index(o) + 1;
	return te->resno;
}

/* an expression of the sub-select in the terms of the query: its own columns as outputs of its entry, the columns a level up as the query's */
static Node *
hoist_mutator(Node *n, Hoist *h)
{
	if (n == NULL)
		return NULL;
	if (IsA(n, Var) && ((Var *) n)->varlevelsup == 0)
	{
		Var		   *v = (Var *) n;

		return (Node *) makeVar(h->rti, output_of(h, (Expr *) v, "sift_col"), v->vartype, v->vartypmod, v->varcollid, 0);
	}
	if (IsA(n, Var))
	{
		Var		   *v = copyObject((Var *) n);

		v->varlevelsup--;
		return (Node *) v;
	}
	return expression_tree_mutator(n, hoist_mutator, h);
}

/* the outputs of the sub-select that may raise become the columns they read and whether it gave a row: the query computes them for the rows it joins */
static void
hoist_cols(Index rti, RangeTblEntry *rte, Inline *in)
{
	Hoist		h = {rti, rte->subquery, rte};
	const int	n = list_length(h.s->targetList);
	Node	   *found = (Node *) makeVar(rti, output_of(&h, (Expr *) makeBoolConst(true, false), "sift_found"), BOOLOID, -1, InvalidOid, 0);
	TargetEntry *te;

	for (int c = 1; c <= n; c++)
		in->cols = lappend(in->cols, NULL);
	for (int c = -1; (c = bms_next_member(in->raising, c)) >= 0;)
	{
		te = list_nth_node(TargetEntry, h.s->targetList, c - 1);
		lfirst(list_nth_cell(in->cols, c - 1)) = sift_agg_case_when(found, hoist_mutator((Node *) te->expr, &h));
		te->expr = (Expr *) makeNullConst(exprType((Node *) te->expr), exprTypmod((Node *) te->expr), exprCollation((Node *) te->expr));
	}
}

/*
 * The join at *at of the FROM list of q, or one of the inner joins and left sides below it, whose right side is a one-row sub-select: one without FROM inlined, one with outputs that may
 * raise with those outputs computed by the query
 */
static bool
inline_in(Query *q, Node **at)
{
	JoinExpr   *j = (JoinExpr *) *at;
	Index		rti;
	RangeTblEntry *rte;
	Inline		in = {0};
	bool		fromless;

	if (!IsA(*at, JoinExpr) || (j->jointype != JOIN_INNER && j->jointype != JOIN_LEFT))
		return false;
	if (inline_in(q, &j->larg) || (j->jointype == JOIN_INNER && inline_in(q, &j->rarg)))
		return true;
	if (!IsA(j->rarg, RangeTblRef))
		return false;
	rte = rt_fetch(rti = ((RangeTblRef *) j->rarg)->rtindex, q->rtable);
	in.rti = rti;
	in.jrti = j->rtindex;
	fromless = fromless_row(rte);
	if (!fromless && !raising_lookup(rte, &in))
		return false;
	if (!on_every_row(j))
		return false;
	if (fromless)
		fromless_cols(rte->subquery, j->jointype, &in);
	query_tree_walker(q, cols_walker, &in, QTW_IGNORE_JOINALIASES);
	if (in.whole)
		return false;
	in.read = NULL;
	if (!raising_inline_ok(q, &in, j))
		return false;
	if (!fromless)
		hoist_cols(rti, rte, &in);
	else
	{
		if (j->jointype == JOIN_INNER)
		{
			List	   *conds = make_ands_implicit((Expr *) q->jointree->quals);

			if (j->quals != NULL)
				conds = lappend(conds, j->quals);
			if (rte->subquery->jointree->quals != NULL)
				conds = lappend(conds, lifted(rte->subquery->jointree->quals));
			q->jointree->quals = conds == NIL ? NULL : (Node *) make_ands_explicit(conds);
		}
		if (j->rtindex != 0)
			rt_fetch(j->rtindex, q->rtable)->jointype = JOIN_INNER;
		*at = j->larg;
	}
	*q = *(Query *) query_tree_mutator(q, inline_mutator, &in, 0);
	return true;
}

bool
sift_agg_inline_laterals(Query *q)
{
	bool		found = false;
	ListCell   *lc;

	if (q->commandType != CMD_SELECT || q->rowMarks != NIL || q->setOperations != NULL)
		return false;
	foreach(lc, q->jointree->fromlist)
		while (inline_in(q, (Node **) &lfirst(lc)))
			found = true;
	return found;
}

/* a select of joined rows, grouped or not: the reader of the mapping, whose sub-selects, grouping sets and CTEs read its columns as they read any other */
static bool
joined_rows(const Query *q)
{
	return q->commandType == CMD_SELECT && !q->hasWindowFuncs && !q->hasTargetSRFs && !q->hasRowSecurity && q->rowMarks == NIL && q->setOperations == NULL &&
		q->distinctClause == NIL && q->sortClause == NIL && q->limitOffset == NULL && q->limitCount == NULL;
}

/* joined rows alone: the mapping, a CTE that PostgreSQL pulls up */
static bool
plain_rows(const Query *q)
{
	return joined_rows(q) && !q->hasAggs && q->groupClause == NIL && q->havingQual == NULL && !q->hasSubLinks && q->groupingSets == NIL && q->cteList == NIL;
}

static const RangeTblEntry *
from_rte(const Query *q, const Node *n)
{
	return IsA(n, RangeTblRef) ? rt_fetch(((const RangeTblRef *) n)->rtindex, q->rtable) : NULL;
}

static bool
exact_mapping_cast(Node *n, const Index *rti)
{
	if (n == NULL)
		return false;
	if (IsA(n, FuncExpr))
	{
		const FuncExpr *f = (const FuncExpr *) n;

		if (f->funcid == F_INT2_JSONB || f->funcid == F_INT4_JSONB || f->funcid == F_INT8_JSONB)
		{
			const Var  *v = linitial(f->args);

			if (IsA(v, Var) && v->varlevelsup == 0 && v->varno == *rti)
				return true;
		}
	}
	return expression_tree_walker(n, exact_mapping_cast, (void *) rti);
}

/* the member of an inner join tree (no alias, no USING) that is range table entry rti, NULL: none */
static Node **
inner_member(Node **at, Index rti)
{
	JoinExpr   *j = (JoinExpr *) *at;
	Node	  **member;

	if (IsA(j, RangeTblRef))
		return ((RangeTblRef *) j)->rtindex == rti ? at : NULL;
	if (!IsA(j, JoinExpr) || j->jointype != JOIN_INNER || j->alias != NULL || j->usingClause != NIL)
		return NULL;
	member = inner_member(&j->larg, rti);
	return member != NULL ? member : inner_member(&j->rarg, rti);
}

/* stack: the query of column v, then the queries around it. v reads a table column itself, or through CTEs PostgreSQL plans inline and pulls up (sift_cte_inlined) */
static bool
reads_table_column(List *stack, const Var *v)
{
	const RangeTblEntry *rte = rt_fetch(v->varno, ((const Query *) linitial(stack))->rtable);
	const Query *owner = rte->rtekind == RTE_CTE && !rte->self_reference && rte->ctelevelsup < (Index) list_length(stack) ? list_nth(stack, rte->ctelevelsup) : NULL;
	const TargetEntry *te;

	if (rte->rtekind == RTE_RELATION || owner == NULL)
		return rte->rtekind == RTE_RELATION;
	foreach_node(CommonTableExpr, cte, owner->cteList)
		if (strcmp(cte->ctename, rte->ctename) == 0)
		{
			const Query *body = castNode(Query, cte->ctequery);

			te = v->varattno > 0 ? get_tle_by_resno(body->targetList, v->varattno) : NULL;
			return sift_cte_inlined(cte) && plain_rows(body) && te != NULL && IsA(te->expr, Var) && ((const Var *) te->expr)->varlevelsup == 0 &&
				reads_table_column(lcons(unconstify(Query *, body), list_copy_tail(stack, rte->ctelevelsup)), (const Var *) te->expr);
		}
	return false;
}

/* At least one top-level conjunct in ON fails (evaluates to NULL/FALSE) whenever elem produced no row (all elem columns NULL). */
static bool
elem_null_fails_on(const Node *quals, Index elem_rti)
{
	if (quals == NULL)
		return false;
	foreach_ptr(Node, c, make_ands_implicit((Expr *) quals))
		if (!agg_node_nonstrict(c) && bms_is_member(elem_rti, pull_varnos(NULL, c)))
			return true;
	return false;
}

static bool
expr_null_without_elem(Expr *e, Index elem_rti, Index dim_rti)
{
	Relids		rels;

	if (IsA(e, Var))
	{
		const Var  *v = (const Var *) e;

		return v->varlevelsup == 0 && (v->varno == elem_rti || v->varno == dim_rti);
	}
	if (agg_node_nonstrict((Node *) e))
		return false;
	rels = pull_varnos(NULL, (Node *) e);
	return bms_is_member(elem_rti, rels) || bms_is_member(dim_rti, rels);
}

static bool
left_mapping_target_ok(const SiftAggElemRte *exp, const Query *s, Index elem_rti, Index dim_rti)
{
	if (exp->fn == SAGG_E_EACH || exp->fn == SAGG_E_EACH_TEXT)
		return true;
	foreach_node(TargetEntry, te, s->targetList)
		if (!expr_null_without_elem(te->expr, elem_rti, dim_rti))
			return false;
	return true;
}

static Expr *
gate_each_expr(Index elem_rti, Index dim_rti, Expr *e)
{
	NullTest   *nt;
	Var		   *k;

	if (expr_null_without_elem(e, elem_rti, dim_rti))
		return e;
	k = makeVar(elem_rti, 1, TEXTOID, -1, DEFAULT_COLLATION_OID, 0);
	nt = makeNode(NullTest);
	nt->arg = (Expr *) k;
	nt->nulltesttype = IS_NOT_NULL;
	nt->location = -1;
	return (Expr *) sift_agg_case_when((Node *) nt, (Node *) e);
}

/*
 * Associate the mapping LEFT JOIN of an expansion the aggregate scan unnests (sift_agg_unnest_rte_function: jsonb_each, jsonb_to_recordset ...) of one document with its fact and members, so
 * its ON can read both below a nullable input (INNER or LEFT JOIN LATERAL). stack: q, then the queries around it
 */
static bool
inline_mapping_at(List *stack, Node **at)
{
	Query	   *q = linitial(stack);
	JoinExpr   *outer;
	JoinExpr   *map;
	const RangeTblEntry *rte, *elem, *dim;
	const FuncExpr *fn;
	const Var  *doc;
	Query	   *s;
	Inline		in = {0};
	SiftAggElemRte expansion;
	Index		elem_rti;

	if (!IsA(*at, JoinExpr))
		return false;
	outer = (JoinExpr *) *at;
	if ((outer->jointype == JOIN_INNER || outer->jointype == JOIN_LEFT) && inline_mapping_at(stack, &outer->larg))
		return true;
	if (outer->jointype == JOIN_INNER && inline_mapping_at(stack, &outer->rarg))
		return true;
	rte = from_rte(q, outer->rarg);
	if ((outer->jointype != JOIN_INNER && outer->jointype != JOIN_LEFT) || !on_true(outer) ||
		rte == NULL || rte->rtekind != RTE_SUBQUERY || !rte->lateral || rte->security_barrier)
		return false;
	s = rte->subquery;
	if (!plain_rows(s) || list_length(s->rtable) != 3 || s->jointree->quals != NULL ||
		list_length(s->jointree->fromlist) != 1 || !IsA(linitial(s->jointree->fromlist), JoinExpr))
		return false;
	map = linitial(s->jointree->fromlist);
	elem = from_rte(s, map->larg);
	dim = from_rte(s, map->rarg);
	if (map->jointype != JOIN_LEFT || elem == NULL || elem->rtekind != RTE_FUNCTION || list_length(elem->functions) != 1 ||
		dim == NULL || dim->rtekind != RTE_RELATION || agg_query_rte_has_rls(s, dim))
		return false;
	elem_rti = ((const RangeTblRef *) map->larg)->rtindex;
	if (outer->jointype == JOIN_LEFT && !elem_null_fails_on(map->quals, elem_rti))
		return false;
	fn = (const FuncExpr *) linitial_node(RangeTblFunction, elem->functions)->funcexpr;
	if (!IsA(fn, FuncExpr) || list_length(fn->args) != 1 || pull_vars_of_level(linitial(fn->args), 0) != NIL ||
		list_length(pull_vars_of_level(linitial(fn->args), 1)) != 1 || !sift_agg_unnest_rte_function(linitial(elem->functions), linitial(fn->args), &expansion))
		return false;
	if (outer->jointype == JOIN_LEFT &&
		!left_mapping_target_ok(&expansion, s, ((const RangeTblRef *) map->larg)->rtindex, ((const RangeTblRef *) map->rarg)->rtindex))
		return false;
	doc = linitial(pull_vars_of_level(linitial(fn->args), 1));
	if (!reads_table_column(stack, doc) || inner_member(&outer->larg, doc->varno) == NULL ||
		contain_volatile_functions((Node *) s) || agg_node_may_raise((Node *) s->targetList))
		return false;
	in.rti = ((RangeTblRef *) outer->rarg)->rtindex;
	in.jrti = outer->rtindex;
	/* A float leaf cannot round an exact JSONB number at integer boundaries. Keep the original plan's reuse of the mapped members. */
	if (exact_mapping_cast((Node *) list_make2(q->targetList, q->havingQual), &in.rti))
		return false;
	query_tree_walker(q, cols_walker, &in, QTW_IGNORE_JOINALIASES);
	if (in.whole)
		return false;

	{
		const int	rtoff = list_length(q->rtable);

		s = copyObject(s);
		OffsetVarNodes((Node *) s, rtoff, 0);
		IncrementVarSublevelsUp((Node *) s, -1, 1);
		map = linitial(s->jointree->fromlist);
		elem_rti = ((RangeTblRef *) map->larg)->rtindex;
		if (outer->jointype == JOIN_LEFT)
		{
			in.outer_oj = outer->rtindex;
			in.elem_rti = elem_rti;
			in.dim_rti = ((RangeTblRef *) map->rarg)->rtindex;
		}
		foreach_node(TargetEntry, te, s->targetList)
			in.cols = lappend(in.cols, outer->jointype == JOIN_LEFT ? gate_each_expr(elem_rti, ((RangeTblRef *) map->rarg)->rtindex, te->expr) : te->expr);
		outer->rarg = map->larg;
		map->larg = (Node *) outer;
		*at = (Node *) map;
		CombineRangeTables(&q->rtable, &q->rteperminfos, s->rtable, s->rteperminfos);
		rt_fetch(elem_rti, q->rtable)->lateral = true;
		*q = *(Query *) query_tree_mutator(q, inline_mutator, &in, QTW_IGNORE_CTE_SUBQUERIES);
	}
	return true;
}

static bool
inline_mapping(List *stack)
{
	Query	   *q = linitial(stack);

	if (!joined_rows(q) || list_length(q->jointree->fromlist) != 1)
		return false;
	return inline_mapping_at(stack, (Node **) &linitial(q->jointree->fromlist));
}

typedef struct MappingWalk
{
	bool found;
	List *stack;	/* the query walked, then the queries around it */
} MappingWalk;

static bool
mapping_walker(Node *n, MappingWalk *w)
{
	if (n == NULL)
		return false;
	SIFT_SKIP_CONST_LIST(n, false);
	if (!IsA(n, Query))
		return expression_tree_walker(n, mapping_walker, w);
	w->stack = lcons(n, w->stack);
	if (query_tree_walker((Query *) n, mapping_walker, w, QTW_IGNORE_JOINALIASES))
		return true;
	w->found |= inline_mapping(w->stack);
	w->stack = list_delete_first(w->stack);
	return false;
}

bool
sift_agg_inline_mappings(Query *q)
{
	MappingWalk w = {0};

	if (q->commandType == CMD_SELECT && q->rowMarks == NIL)
		mapping_walker((Node *) q, &w);
	return w.found;
}

/* Find relation rti inside INNER/LEFT join tree *at; accumulate LEFT join rtindexes crossed on nullable rarg paths into *crossed. */
static Node **
dim_target_member(Node **at, Index rti, Relids *crossed)
{
	JoinExpr   *j = (JoinExpr *) *at;
	Node	  **member;

	if (IsA(j, RangeTblRef))
		return ((RangeTblRef *) j)->rtindex == rti ? at : NULL;
	if (!IsA(j, JoinExpr) || (j->jointype != JOIN_INNER && j->jointype != JOIN_LEFT) || j->alias != NULL || j->usingClause != NIL)
		return NULL;
	member = dim_target_member(&j->larg, rti, crossed);
	if (member != NULL)
		return member;
	member = dim_target_member(&j->rarg, rti, crossed);
	if (member != NULL && j->jointype == JOIN_LEFT && j->rtindex != 0)
		*crossed = bms_add_member(*crossed, j->rtindex);
	return member;
}

static bool
only_dim_and_laterals(const Query *q, const Node *n, Index dim_rti)
{
	if (IsA(n, RangeTblRef))
	{
		const Index rti = ((const RangeTblRef *) n)->rtindex;
		const RangeTblEntry *rte = rt_fetch(rti, q->rtable);

		return rti == dim_rti || (rte->rtekind == RTE_FUNCTION && rte->lateral);
	}
	if (!IsA(n, JoinExpr))
		return false;
	return only_dim_and_laterals(q, ((const JoinExpr *) n)->larg, dim_rti) &&
		only_dim_and_laterals(q, ((const JoinExpr *) n)->rarg, dim_rti);
}

static bool
place_dimension_unnest(Query *q, Node **at)
{
	JoinExpr   *j = (JoinExpr *) *at;
	const RangeTblEntry *rte;
	const Node *fn;
	Var		   *array;
	Node	  **member;
	Relids		crossed = NULL;
	bool		found = false;

	if (!IsA(j, JoinExpr))
		return false;
	if (j->jointype == JOIN_INNER || j->jointype == JOIN_LEFT)
	{
		found |= place_dimension_unnest(q, &j->larg);
		if (j->jointype == JOIN_INNER)
			found |= place_dimension_unnest(q, &j->rarg);
		if (found)
			return true;
	}
	if (j->jointype != JOIN_LEFT || j->alias != NULL || j->usingClause != NIL || !on_every_row(j) ||
		!IsA(j->larg, JoinExpr) || !IsA(j->rarg, RangeTblRef))
		return false;
	rte = rt_fetch(((RangeTblRef *) j->rarg)->rtindex, q->rtable);
	if (rte->rtekind != RTE_FUNCTION || !rte->lateral || list_length(rte->functions) != 1)
		return false;
	fn = linitial_node(RangeTblFunction, rte->functions)->funcexpr;
	if (!IsA(fn, FuncExpr) || ((const FuncExpr *) fn)->funcid != F_UNNEST_ANYARRAY)
		return false;
	array = linitial(((const FuncExpr *) fn)->args);
	if (!IsA(array, Var) || array->varlevelsup != 0 ||
		rt_fetch(array->varno, q->rtable)->rtekind != RTE_RELATION ||
		only_dim_and_laterals(q, j->larg, array->varno) ||
		(member = dim_target_member(&j->larg, array->varno, &crossed)) == NULL ||
		!bms_is_subset(array->varnullingrels, crossed) ||
		contain_volatile_functions((Node *) q))
		return false;
	{
		const Index urti = ((RangeTblRef *) j->rarg)->rtindex;

		array->varnullingrels = bms_del_members(bms_copy(array->varnullingrels), crossed);
		*at = j->larg;
		j->larg = *member;
		*member = (Node *) j;
		if (!bms_is_empty(crossed))
			sift_agg_add_nulling_relids(q, urti, crossed);
	}
	return true;
}

/* An array unnest reads only its own lookup row. Associate the LEFT JOIN with that input, so the lookup can be built with its expanded rows. */
bool
sift_agg_place_dimension_unnests(Query *q)
{
	bool		found = false;
	ListCell   *lc;

	if (q->commandType != CMD_SELECT || q->rowMarks != NIL || (!q->hasAggs && q->groupClause == NIL))
		return false;
	foreach(lc, q->jointree->fromlist)
		while (place_dimension_unnest(q, (Node **) &lfirst(lc)))
			found = true;
	return found;
}

typedef struct Reads
{
	Index		rti;			/* the sub-select's entry */
	Index		jrti;			/* the join's entry (0: none); around: the entries of the joins around it, whose aliases hold the sub-select's columns */
	Bitmapset  *around;
	int			level;
	bool		found;
} Reads;

static bool
reads_walker(Node *n, Reads *c)
{
	bool		r;

	if (n == NULL || c->found)
		return false;
	CHECK_FOR_INTERRUPTS();
	SIFT_SKIP_CONST_LIST(n, false);
	if (IsA(n, Var))
	{
		Var		   *v = (Var *) n;

		c->found = v->varlevelsup == c->level && (v->varno == c->rti || (c->jrti != 0 && v->varno == c->jrti) || bms_is_member(v->varno, c->around));
		return false;
	}
	if (!IsA(n, Query))
		return expression_tree_walker(n, reads_walker, c);
	c->level++;
	r = query_tree_walker((Query *) n, reads_walker, c, QTW_IGNORE_JOINALIASES);
	c->level--;
	return r;
}

static bool
is_read(Query *q, JoinExpr *j, Index rti, Bitmapset *around)
{
	Reads		c = {rti, j->rtindex, around, 0, false};
	Node	   *quals = j->quals;

	j->quals = NULL;
	query_tree_walker(q, reads_walker, &c, QTW_IGNORE_JOINALIASES);
	j->quals = quals;
	return c.found;
}

static bool
sift_agg_one_row_query(Query *sq)
{
	Const	   *limit;

	if (sq->commandType != CMD_SELECT || sq->limitOption != LIMIT_OPTION_COUNT || sq->limitCount == NULL || sq->rowMarks != NIL || sq->hasModifyingCTE ||
		contain_volatile_functions((Node *) sq))
		return false;
	limit = (Const *) eval_const_expressions(NULL, sq->limitCount);
	return IsA(limit, Const) && !limit->constisnull && limit->consttype == INT8OID && DatumGetInt64(limit->constvalue) == 1;
}

static Node *
drop_in(Query *q, Node *jt, Bitmapset *around)
{
	JoinExpr   *j = (JoinExpr *) jt;
	Bitmapset  *inner;
	RangeTblEntry *rte;

	if (IsA(jt, FromExpr))
	{
		ListCell   *lc;

		foreach(lc, ((FromExpr *) jt)->fromlist)
			lfirst(lc) = drop_in(q, lfirst(lc), around);
		return jt;
	}
	if (!IsA(jt, JoinExpr))
		return jt;
	inner = j->rtindex != 0 ? bms_add_member(bms_copy(around), j->rtindex) : around;
	j->larg = drop_in(q, j->larg, inner);
	j->rarg = drop_in(q, j->rarg, inner);
	if (j->jointype != JOIN_LEFT || !IsA(j->rarg, RangeTblRef))
		return jt;
	rte = rt_fetch(((RangeTblRef *) j->rarg)->rtindex, q->rtable);
	if (rte->rtekind != RTE_SUBQUERY || !sift_agg_one_row_query(rte->subquery) || contain_volatile_functions(j->quals) ||
		agg_query_dropped_may_raise(q, (Node *) list_make2(j->quals, rte->subquery)) ||
		is_read(q, j, ((RangeTblRef *) j->rarg)->rtindex, around))
		return jt;
	if (j->rtindex != 0)
		rt_fetch(j->rtindex, q->rtable)->jointype = JOIN_INNER;
	return j->larg;
}

static void drop_level(Query *q);

static bool
drop_sublinks(Node *n, void *cx)
{
	if (n == NULL)
		return false;
	CHECK_FOR_INTERRUPTS();
	SIFT_SKIP_CONST_LIST(n, false);
	if (IsA(n, Query))
	{
		drop_level((Query *) n);
		return false;
	}
	return expression_tree_walker(n, drop_sublinks, cx);
}

static void
drop_level(Query *q)
{
	if (q->commandType != CMD_SELECT || q->rowMarks != NIL)
		return;
	foreach_node(CommonTableExpr, cte, q->cteList)
		drop_level(castNode(Query, cte->ctequery));
	if (q->setOperations == NULL)
		foreach_node(RangeTblEntry, rte, q->rtable)
			if (rte->rtekind == RTE_SUBQUERY && !rte->security_barrier)
				drop_level(rte->subquery);
	if (q->hasSubLinks)
		query_tree_walker(q, drop_sublinks, NULL, QTW_IGNORE_RANGE_TABLE | QTW_IGNORE_CTE_SUBQUERIES);
	q->jointree = (FromExpr *) drop_in(q, (Node *) q->jointree, NULL);
}

void
sift_agg_drop_unused_laterals(Query *q)
{
	drop_level(q);
}
