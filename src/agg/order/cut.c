/*
 * agg/order/cut.c - the cuts of agg/order/cut.h
 */
#include "postgres.h"

#include "catalog/pg_aggregate_d.h"
#include "catalog/pg_type_d.h"
#include "nodes/nodeFuncs.h"
#include "utils/fmgroids.h"

#include "agg/order/cut.h"

#define CUT_FIRST	(-2)

SiftCut
sift_agg_cut_of(const Aggref *a)
{
	const int32 code = CUT_FIRST - a->location;

	return a->location > CUT_FIRST ? (SiftCut) {SIFT_CUT_NONE, 0} : (SiftCut) {(SiftCutKind) (code & 3),code >> 2};
}

void
sift_agg_cut_mark(Aggref *a, SiftCut cut)
{
	Assert(cut.kind != SIFT_CUT_NONE && cut.n >= 1 && cut.n <= PG_INT32_MAX >> 3);
	a->location = CUT_FIRST - ((cut.n << 2) | (int32) cut.kind);
}

/* an array_agg whose elements are its inputs in the order of the call, one by one */
static bool
cuttable(const Aggref *a)
{
	return a->aggfnoid == F_ARRAY_AGG_ANYNONARRAY && a->aggkind == AGGKIND_NORMAL && a->agglevelsup == 0 && a->aggorder != NIL && a->aggdistinct == NIL &&
		a->location > CUT_FIRST;
}

/* the int4 constant a subscript is, 0 for another */
static int32
bound_of(const Node *e)
{
	const Const *c = (const Const *) e;

	return e != NULL && IsA(e, Const) && c->consttype == INT4OID && !c->constisnull ? DatumGetInt32(c->constvalue) : 0;
}

/* the elements the subscript reads from the first: a[n] and a[1:n] (or a[:n]) read n, anything else 0 */
static int32
first_n(const SubscriptingRef *s)
{
	if (s->refassgnexpr != NULL || list_length(s->refupperindexpr) != 1)
		return 0;
	if (s->reflowerindexpr != NIL && (list_length(s->reflowerindexpr) != 1 || (linitial(s->reflowerindexpr) != NULL && bound_of(linitial(s->reflowerindexpr)) != 1)))
		return 0;
	return Max(bound_of(linitial(s->refupperindexpr)), 0);
}

typedef struct CutUse
{
	Aggref	   *a;
	int32		n;				/* 0: read whole */
} CutUse;

static bool
uses_walker(Node *n, List **uses)
{
	CutUse	   *u;

	if (n == NULL)
		return false;
	if (IsA(n, SubscriptingRef) && IsA(((SubscriptingRef *) n)->refexpr, Aggref) && cuttable((Aggref *) ((SubscriptingRef *) n)->refexpr))
	{
		u = palloc(sizeof(CutUse));
		*u = (CutUse) {(Aggref *) ((SubscriptingRef *) n)->refexpr, first_n((SubscriptingRef *) n)};
		*uses = lappend(*uses, u);
		return false;
	}
	if (IsA(n, Aggref))
	{
		u = palloc(sizeof(CutUse));
		*u = (CutUse) {(Aggref *) n, 0};
		*uses = lappend(*uses, u);
		return false;
	}
	return expression_tree_walker(n, uses_walker, uses);
}

/* the most elements any use of a reads, 0 when one reads it whole */
static int32
cut_rows(const List *uses, const Aggref *a)
{
	int32		n = 0;

	foreach_ptr(CutUse, u, (List *) uses)
		if (equal(u->a, a))
		{
			if (u->n == 0 || !cuttable(u->a))
				return 0;
			n = Max(n, u->n);
		}
	return n;
}

List *
sift_agg_slice_cuts(Node *exprs, Node *having)
{
	List	   *uses = NIL,
			   *cuts = NIL;

	uses_walker(exprs, &uses);
	uses_walker(having, &uses);
	foreach_ptr(CutUse, u, uses)
	{
		const int32 n = cut_rows(uses, u->a);
		Aggref	   *copy;

		if (n == 0 || n > PG_INT32_MAX >> 3 || sift_agg_cut_find(cuts, u->a) != u->a)
			continue;
		copy = copyObject(u->a);
		sift_agg_cut_mark(copy, (SiftCut) {SIFT_CUT_ROWS, n});
		cuts = lappend(cuts, copy);
	}
	return cuts;
}

Aggref *
sift_agg_cut_find(List *cuts, Aggref *a)
{
	foreach_node(Aggref, c, cuts)
		if (equal(c, a))
			return c;
	return a;
}

void
sift_agg_cut_desc(StringInfo buf, const Aggref *a)
{
	const SiftCut cut = sift_agg_cut_of(a);

	if (cut.kind == SIFT_CUT_ROWS)
		appendStringInfo(buf, "[1:%d]", cut.n);
	else if (cut.kind != SIFT_CUT_NONE)
		appendStringInfo(buf, "[%s <= %d]", cut.kind == SIFT_CUT_RANK ? "rank" : "dense_rank", cut.n);
}
