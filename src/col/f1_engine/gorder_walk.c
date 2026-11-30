/*
 * col/f1_engine/gorder_walk.c - the Top-N of a Format 1 index over the global order of its first sort key (gorder_walk.h).
 */
/* check-memory: allow-allocs every array here follows the keys and the conditions of one plan, or the entries of one group of ties the budget of the walk bounds */
#include "postgres.h"

#include "access/nbtree.h"
#include "access/sysattr.h"
#include "catalog/pg_type_d.h"
#include "common/int.h"
#include "executor/executor.h"
#include "lib/stringinfo.h"
#include "nodes/bitmapset.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/optimizer.h"
#include "utils/builtins.h"
#include "utils/datum.h"
#include "utils/lsyscache.h"
#include "utils/rel.h"
#include "utils/array.h"
#include "utils/typcache.h"

#include "col/am.h"
#include "col/f1/gorder/gorder.h"
#include "col/f1/reader.h"
#include "col/f1/store_ops.h"
#include "col/f1_engine/gorder_cursor.h"
#include "col/f1_engine/gorder_walk.h"
#include "core/compat.h"
#include "core/sift.h"

/* the entries the walk examines at most: a qual that few rows pass, or an order of dead rows, is read faster from the units */
#define GORD_SCAN_MIN	4096
#define GORD_SCAN_MULT	64

/* The cut of an OFFSET bisects the key over every source, about 0.4 M instructions whatever the offset; walking the entries of exact units costs about 600 an entry, so it pays from about 3,000 */
#define GORD_SKIP_MIN	2048

/* A group of at least this many entries has the columns of its exact entries read from the units, not fetched */
#define GORD_VALUES_MIN	64

/*
 * The heap rows the walk of a scan with conditions fetches at most: as many as the units a Top-N reads cost, in fetches. A row of the units costs 1 / GORD_UNIT_FETCH of one, a heap
 * page they vet GORD_VET_PAGE; a fetch of the walk costs GORD_NEXT_FETCH of one when its row is on the page of the last (|correlation| squared of the lead key, as PostgreSQL prices it)
 */
#define GORD_UNIT_FETCH	16
#define GORD_VET_PAGE	4
#define GORD_NEXT_FETCH	0.25
#define GORD_ZONE_TESTS	8

/* A column of the heap whose values the units hold as integers: read for the exact entries of a group */
typedef struct UCol
{
	AttrNumber	att;
	int			leaf;
	Oid			typid;
} UCol;

typedef struct WalkPlan
{
	const SiftF1GWalkShape *sh;
	const SiftSrcLayout *lay;
	SiftF1GOrdSpec cur;
	SiftOrdBound bound;
	List	   *bounded;		/* the conditions the bound says */
	List	   *pinned;			/* the condition of pin i of the bound */
	SiftColZoneTest zone[GORD_ZONE_TESTS];	/* the tests of the conditions the zones of the units make: what a read of the units would take */
	int			nzone;
	AttrNumber	att[SIFT_AGG_MAX_KEYS];	/* the attribute of the heap of each key */
	bool		byval[SIFT_AGG_MAX_KEYS];
	int16		typlen[SIFT_AGG_MAX_KEYS];
	int			nucol;
	UCol	   *ucol;
	bool		ukeys;			/* every key after the lead is a column of ucol */
	bool		uquals;			/* every column of the conditions but the lead is */
	ExprState  *quals;
	ExprContext *econtext;
	TupleTableSlot *uslot;		/* a row of the heap's shape with the lead and the columns of ucol, from the units */
} WalkPlan;

/* An entry of the group of ties being read: an exact one, or a row the heap confirmed and the conditions passed, whose keys are at val[at * nkeys] */
typedef struct GEnt
{
	ItemPointerData tid;
	int			src;
	bool		exact;
	uint32		at;
} GEnt;

typedef struct TieGroup
{
	GEnt	   *ent;
	uint32		n;
	uint32		room;
	Datum	   *val;
	bool	   *nul;
	uint32		nheld;
	uint32		hroom;
	bool		isnull;
	int64		key;
	StringInfoData str;
} TieGroup;

static bool
int_type(Oid typid)
{
	return typid == INT2OID || typid == INT4OID || typid == INT8OID;
}

static bool
int_key_type(Oid typid)
{
	return int_type(typid) || typid == DATEOID || typid == TIMESTAMPOID || typid == TIMESTAMPTZOID;
}

static int64
key_of(Oid typid, Datum d)
{
	return typid == INT2OID ? DatumGetInt16(d) : typid == INT4OID || typid == DATEOID ? DatumGetInt32(d) : DatumGetInt64(d);
}

static Datum
key_datum(Oid typid, int64 key)
{
	return typid == INT2OID ? Int16GetDatum((int16) key) : typid == INT4OID || typid == DATEOID ? Int32GetDatum((int32) key) : Int64GetDatum(key);
}

/* the leaf of the index that holds heap attribute att alone, as integers of its type (-1: none) */
static int
int_leaf(const SiftSrcLayout *lay, Relation index, AttrNumber att)
{

	for (int c = 0; c < index->rd_index->indnatts; c++)
		if (index->rd_index->indkey.values[c] == att)
		{
			const SiftSrcLeaf *leaf = sift_f1_att_leaf(lay, c + 1);

			return leaf != NULL && int_key_type(leaf->typid) ? (int) (leaf - lay->leaf) : -1;
		}
	return -1;
}

/* ---- the plan: the keys, the conditions and the bound of the key they give ---- */

/* a node of the clause that the heap row alone does not decide: a column of another relation or of no attribute, a parameter, a subquery */
static bool
not_heap_row(Node *n, void *arg)
{
	const Index relid = *(Index *) arg;

	if (n == NULL)
		return false;
	if (IsA(n, Var))
		return ((Var *) n)->varno != (int) relid || ((Var *) n)->varlevelsup != 0 || ((Var *) n)->varattno <= 0;
	if (IsA(n, Param) || IsA(n, SubLink) || IsA(n, SubPlan))
		return true;
	return expression_tree_walker(n, not_heap_row, arg);
}

/* the strategy of operator opno in the btree family of type typid (0: none) */
static int
btree_strategy(Oid opno, Oid typid)
{
	return get_op_opfamily_strategy(opno, lookup_type_cache(typid, TYPECACHE_BTREE_OPFAMILY)->btree_opf);
}

/* the btree strategy of a comparison of an integer column of relid with a constant (either side) and the constant; 0 when the clause is none */
static int
cmp_clause(const Node *n, Index relid, AttrNumber *att, int64 *val)
{
	const OpExpr *op = (const OpExpr *) n;
	const Var  *v;
	const Const *c;
	bool		swap;
	int			strat;

	if (!IsA(n, OpExpr) || list_length(op->args) != 2)
		return 0;
	swap = IsA(linitial(op->args), Const);
	v = swap ? lsecond(op->args) : linitial(op->args);
	c = swap ? linitial(op->args) : lsecond(op->args);
	if (!IsA(v, Var) || !IsA(c, Const) || v->varno != (int) relid || v->varlevelsup != 0 || c->constisnull || !int_key_type(v->vartype) ||
		!(c->consttype == v->vartype || (int_type(c->consttype) && int_type(v->vartype))))
		return 0;
	strat = btree_strategy(op->opno, v->vartype);
	*att = v->varattno;
	*val = key_of(c->consttype, c->constvalue);
	return strat != 0 && swap ? BTCommuteStrategyNumber(strat) : strat;
}

/* the conjunct narrows the range of the key (lo, hi, ends included): a strict end past the extreme of int64 leaves the range empty */
static void
bound_narrow(SiftOrdBound *b, int strat, int64 v)
{
	int64		e = v;

	if (strat == BTLessStrategyNumber || strat == BTLessEqualStrategyNumber || strat == BTEqualStrategyNumber)
	{
		if (strat == BTLessStrategyNumber && pg_sub_s64_overflow(v, 1, &e))
			b->has_lo = true, b->lo = 1, e = 0;
		b->hi = b->has_hi ? Min(b->hi, e) : e;
		b->has_hi = true;
	}
	e = v;
	if (strat == BTGreaterStrategyNumber || strat == BTGreaterEqualStrategyNumber || strat == BTEqualStrategyNumber)
	{
		if (strat == BTGreaterStrategyNumber && pg_add_s64_overflow(v, 1, &e))
			b->has_hi = true, b->hi = 0, e = 1;
		b->lo = b->has_lo ? Max(b->lo, e) : e;
		b->has_lo = true;
	}
}

/* the keys [lo, hi] a comparison of strategy strat with v passes; false: none */
static bool
strat_range(int strat, int64 v, int64 *lo, int64 *hi)
{
	*lo = PG_INT64_MIN;
	*hi = PG_INT64_MAX;
	if (strat == BTLessStrategyNumber)
		return !pg_sub_s64_overflow(v, 1, hi);
	if (strat == BTGreaterStrategyNumber)
		return !pg_add_s64_overflow(v, 1, lo);
	if (strat != BTGreaterEqualStrategyNumber)
		*hi = v;
	if (strat != BTLessEqualStrategyNumber)
		*lo = v;
	return true;
}

/* the values an equality or an IN list of constants pins an integer column of relid to (an equality is the strategy of cmp_clause, its value vals[0]); 0: none, or more than room */
static int
pin_values(const Node *n, Index relid, int strat, AttrNumber *att, int64 *vals, int room)
{
	const ScalarArrayOpExpr *sa = (const ScalarArrayOpExpr *) n;
	const Var  *v;
	const Const *c;
	Datum	   *elems;
	bool	   *nulls;
	int			nel;
	int16		len;
	bool		byval;
	char		align;

	if (!IsA(n, ScalarArrayOpExpr))
		return strat == BTEqualStrategyNumber && room > 0;
	v = linitial(sa->args);
	c = lsecond(sa->args);
	if (!sa->useOr || !IsA(v, Var) || !IsA(c, Const) || v->varno != (int) relid || v->varlevelsup != 0 || c->constisnull || !int_key_type(v->vartype) ||
		get_element_type(c->consttype) != v->vartype ||
		btree_strategy(sa->opno, v->vartype) != BTEqualStrategyNumber)
		return 0;
	get_typlenbyvalalign(v->vartype, &len, &byval, &align);
	deconstruct_array(DatumGetArrayTypeP(c->constvalue), v->vartype, len, byval, align, &elems, &nulls, &nel);
	if (nel == 0 || nel > room)
		return 0;
	for (int i = 0; i < nel; i++)
		if (nulls[i])
			return 0;
	for (int i = 0; i < nel; i++)
		vals[i] = key_of(v->vartype, elems[i]);
	*att = v->varattno;
	return nel;
}

/* the test the zones of leaf make of a comparison (strat) or of a list of n values */
static void
zone_add(WalkPlan *p, int leaf, int strat, int n, const int64 *vals)
{
	SiftColZoneTest *t = &p->zone[p->nzone];

	if (p->nzone == GORD_ZONE_TESTS)
		return;
	*t = (SiftColZoneTest) {.col = leaf,.lo = PG_INT64_MIN,.hi = PG_INT64_MAX};
	if (strat == 0)
	{
		memcpy(t->vals, vals, n * sizeof(int64));
		t->nvals = n;
	}
	else if (!strat_range(strat, vals[0], &t->lo, &t->hi))
		return;
	p->nzone++;
}

/* the pins of a condition on another integer leaf of an integer lead key (one condition a leaf): arrays grouped by the leaf give the entries of those groups only */
static void
pin_add(WalkPlan *p, Node *q, int leaf, int n, const int64 *vals)
{
	SiftOrdBound *b = &p->bound;

	if (OidIsValid(p->cur.collid) || n == 0 || n > SIFT_GORD_PIN_MAX - b->npin)
		return;
	for (int i = 0; i < b->npin; i++)
		if (b->pinleaf[i] == leaf)
			return;
	for (int i = 0; i < n; i++)
	{
		b->pinleaf[b->npin] = leaf;
		b->pinval[b->npin++] = vals[i];
		p->pinned = lappend(p->pinned, q);
	}
}

/* what the conjuncts say of the walk: the range of an integer lead key, where the merge starts and ends, the groups of the other leaves they pin, and the tests the zones make */
static void
bound_of(WalkPlan *p, Relation index, const List *clauses)
{
	foreach_ptr(Node, q, clauses)
	{
		AttrNumber	att = InvalidAttrNumber;
		int64		vals[SIFT_GORD_PIN_MAX];
		const int	strat = cmp_clause(q, p->sh->relid, &att, &vals[0]);
		const int	n = pin_values(q, p->sh->relid, strat, &att, vals, SIFT_GORD_PIN_MAX);
		const int	leaf = strat != 0 || n > 0 ? int_leaf(p->lay, index, att) : -1;

		if (leaf >= 0)
			zone_add(p, leaf, strat, n, vals);
		if (strat != 0 && att == p->cur.heap_att)
		{
			bound_narrow(&p->bound, strat, vals[0]);
			p->bounded = lappend(p->bounded, q);
		}
		else if (leaf >= 0)
			pin_add(p, q, leaf, n, vals);
	}
	p->cur.bound = p->bound.has_lo || p->bound.has_hi || p->bound.npin > 0 ? &p->bound : NULL;
}

/* the column att is read from the units (ucol) when its leaf holds it as integers; false when it is not */
static bool
ucol_add(WalkPlan *p, Relation heap, Relation index, AttrNumber att)
{
	const int	leaf = int_leaf(p->lay, index, att);

	for (int c = 0; c < p->nucol; c++)
		if (p->ucol[c].att == att)
			return true;
	if (leaf < 0)
		return false;
	p->ucol[p->nucol++] = (UCol) {.att = att,.leaf = leaf,.typid = TupleDescAttr(RelationGetDescr(heap), att - 1)->atttypid};
	return true;
}

/* the conditions the walk does not say, decided on the row of each entry: the bound says its own, and the pins of the leaf whose groups the merge reads theirs */
static List *
plan_residual(const WalkPlan *p, int grouped)
{
	List	   *rest = NIL;

	foreach_ptr(Node, q, p->sh->clauses)
	{
		bool		said = list_member_ptr(p->bounded, q);

		for (int i = 0; !said && i < p->bound.npin; i++)
			said = p->bound.pinleaf[i] == grouped && list_nth(p->pinned, i) == q;
		if (!said)
			rest = lappend(rest, q);
	}
	return rest;
}

static void
plan_quals(WalkPlan *p, Relation heap, Relation index, List *clauses)
{
	Bitmapset  *atts = NULL;
	int			a = -1;

	if (clauses == NIL)
		return;
	pull_varattnos((Node *) clauses, p->sh->relid, &atts);
	while ((a = bms_next_member(atts, a)) >= 0)
	{
		const AttrNumber att = (AttrNumber) (a + FirstLowInvalidHeapAttributeNumber);

		if (att != p->cur.heap_att)
			p->uquals &= ucol_add(p, heap, index, att);
	}
	fix_opfuncids((Node *) clauses);
	p->quals = ExecInitQual(clauses, NULL);
	p->econtext = CreateStandaloneExprContext();
}

/* the keys are plain columns of the index, the lead has a global order, and the heap row decides the conditions */
static bool
walk_shape(const SiftF1GWalkShape *sh, Relation heap, Relation index, Snapshot snap, const SiftSrcLayout **lay, SiftF1GOrdSpec *cur)
{
	const SiftAggCol *lead = &sh->key[sh->lead];
	const bool	text = lead->typid == TEXTOID && OidIsValid(sh->collid);
	Index		relid = sh->relid;
	const SiftSrcLeaf *leaf;

	if (sh->rows == 0 || sh->rows > SIFT_CORDER_MAX_ROWS || !(int_key_type(lead->typid) || text) || not_heap_row((Node *) sh->clauses, &relid))
		return false;
	for (int i = 0; i < sh->nkeys; i++)
	{
		const SiftAggCol *k = &sh->key[i];

		if (k->attno > index->rd_index->indnatts || k->jleaf != 0 || k->jmember != 0 || k->derive != 0 || index->rd_index->indkey.values[k->attno - 1] == 0)
			return false;
	}
	*lay = sift_f1_reader_of(false)->layout(index);
	leaf = sift_f1_att_leaf(*lay, lead->attno);
	if (leaf == NULL)
		return false;
	*cur = (SiftF1GOrdSpec) {.heap = heap,.index = index,.snapshot = snap,.leaf = (int) (leaf - (*lay)->leaf),.heap_att = index->rd_index->indkey.values[lead->attno - 1],
		.typid = lead->typid,.collid = text ? sh->collid : InvalidOid,.desc = sh->desc,.nulls_first = sh->nulls_first,.rows = (uint32) sh->rows,
		.budget = Max(GORD_SCAN_MIN, (uint64) GORD_SCAN_MULT * sh->rows),.fetches = PG_UINT64_MAX};
	return true;
}

static bool
walk_plan(WalkPlan *p, const SiftF1GWalkShape *sh, Relation heap, Relation index, Snapshot snap)
{
	*p = (WalkPlan) {.sh = sh,.ukeys = true,.uquals = true};
	if (!walk_shape(sh, heap, index, snap, &p->lay, &p->cur))
		return false;
	p->ucol = palloc((SIFT_AGG_MAX_KEYS + RelationGetNumberOfAttributes(heap)) * sizeof(UCol));
	for (int i = 0; i < sh->nkeys; i++)
	{
		const SiftAggCol *k = &sh->key[i];

		p->att[i] = index->rd_index->indkey.values[k->attno - 1];
		get_typlenbyval(k->typid, &p->typlen[i], &p->byval[i]);
		if (i != sh->lead)
			p->ukeys &= int_key_type(k->typid) && ucol_add(p, heap, index, p->att[i]);
	}
	bound_of(p, index, sh->clauses);
	p->uslot = MakeSingleTupleTableSlot(CreateTupleDescCopy(RelationGetDescr(heap)), &TTSOpsVirtual);
	return true;
}

/* ---- the planner's price of the walk of scan_rows ---- */

/* the share of the values of the first sort column the segments keep in a plain order for the walk to read them all in order (as gord_group counts a group order) */
#define GORD_PLAN_COVER	0.9

/* the leaf of the index column an equality of a clause of indexqual pins to a constant or to a parameter of the execution; -1: none */
static int
pinned_leaf(const SiftSrcLayout *lay, const Node *q)
{
	const OpExpr *op = (const OpExpr *) q;
	const Var  *v;
	const SiftSrcLeaf *leaf;

	if (!IsA(q, OpExpr) || list_length(op->args) != 2 || !IsA(linitial(op->args), Var) || !(IsA(lsecond(op->args), Const) || IsA(lsecond(op->args), Param)))
		return -1;
	v = linitial(op->args);
	if (!int_key_type(v->vartype) || btree_strategy(op->opno, v->vartype) != BTEqualStrategyNumber)
		return -1;
	leaf = sift_f1_att_leaf(lay, v->varattno);
	return leaf == NULL ? -1 : (int) (leaf - lay->leaf);
}

double
sift_f1_gwalk_rows(const SiftF1GWalkShape *sh, Relation heap, Relation index, const List *indexqual, double sel)
{
	const SiftSrcLayout *lay;
	SiftF1GOrdSpec cur;
	SiftSrcStats st;
	int			group;
	bool		pinned = false;
	double		rest,
				walked;

	if (!walk_shape(sh, heap, index, NULL, &lay, &cur))
		return -1;
	sift_f1_reader_of(false)->stats(index, &st);
	group = st.gord_group[cur.leaf];
	foreach_ptr(Node, q, (List *) indexqual)
		pinned |= group >= 0 && pinned_leaf(lay, q) == group;
	if (!pinned && st.gord_cover[cur.leaf] < GORD_PLAN_COVER)
		return -1;
	rest = pinned && st.ndistinct[group] > 0 ? Min(sel * st.ndistinct[group], 1.0) : sel;
	walked = sh->rows / Max(rest, 1e-9);
	return walked <= cur.budget ? walked : -1;
}

/* ---- the groups of ties ---- */

static bool
same_key(const WalkPlan *p, const TieGroup *gr, const SiftF1GRow *row)
{
	if (!p->sh->ties)
		return false;
	if (row->isnull != gr->isnull || row->isnull)
		return row->isnull == gr->isnull;
	return OidIsValid(p->cur.collid) ? row->slen == (uint32) gr->str.len && memcmp(row->str, gr->str.data, row->slen) == 0 : row->key == gr->key;
}

static bool
row_passes(const WalkPlan *p, TupleTableSlot *slot)
{
	if (p->quals == NULL)
		return true;
	p->econtext->ecxt_scantuple = slot;
	ResetExprContext(p->econtext);
	return ExecQual(p->quals, p->econtext);
}

/* the keys of the row in slot, copied out of it */
static void
keys_of(const WalkPlan *p, TupleTableSlot *slot, Datum *val, bool *nul)
{
	for (int j = 0; j < p->sh->nkeys; j++)
	{
		val[j] = slot_getattr(slot, p->att[j], &nul[j]);
		val[j] = nul[j] ? (Datum) 0 : datumCopy(val[j], p->byval[j], p->typlen[j]);
	}
}

static void
group_add(const WalkPlan *p, SiftF1GOrd *g, TieGroup *gr, SiftF1GRow *row)
{
	const int	nk = p->sh->nkeys;
	GEnt	   *e;

	if (gr->n == 0)
	{
		gr->isnull = row->isnull;
		gr->key = row->key;
		resetStringInfo(&gr->str);
		if (row->str != NULL)
			appendBinaryStringInfo(&gr->str, row->str, row->slen);
	}
	if (!row->exact && !(sift_f1_gord_confirm(g, row) && row_passes(p, sift_f1_gord_row(g, row))))
		return;
	if (gr->n == gr->room)
	{
		gr->room = Max(gr->room * 2, 64);
		gr->ent = gr->ent == NULL ? palloc(gr->room * sizeof(GEnt)) : repalloc(gr->ent, gr->room * sizeof(GEnt));
	}
	e = &gr->ent[gr->n++];
	*e = (GEnt) {.tid = row->tid,.src = row->src,.exact = row->exact};
	if (row->exact)
		return;
	if (gr->nheld == gr->hroom)
	{
		gr->hroom = Max(gr->hroom * 2, 64);
		gr->val = gr->val == NULL ? palloc((size_t) gr->hroom * nk * sizeof(Datum)) : repalloc(gr->val, (size_t) gr->hroom * nk * sizeof(Datum));
		gr->nul = gr->nul == NULL ? palloc((size_t) gr->hroom * nk * sizeof(bool)) : repalloc(gr->nul, (size_t) gr->hroom * nk * sizeof(bool));
	}
	e->at = gr->nheld++;
	keys_of(p, sift_f1_gord_row(g, row), gr->val + (size_t) e->at * nk, gr->nul + (size_t) e->at * nk);
}

static void
winner_put(SiftF1GWinners *w, const Datum *val, const bool *nul, ItemPointerData tid)
{
	if (w->n == w->room)
	{
		w->room = Max(w->room * 2, 64);
		w->val = w->val == NULL ? palloc((size_t) w->room * w->nkeys * sizeof(Datum)) : repalloc(w->val, (size_t) w->room * w->nkeys * sizeof(Datum));
		w->nul = w->nul == NULL ? palloc((size_t) w->room * w->nkeys * sizeof(bool)) : repalloc(w->nul, (size_t) w->room * w->nkeys * sizeof(bool));
		w->tid = w->tid == NULL ? palloc(w->room * sizeof(uint64)) : repalloc(w->tid, w->room * sizeof(uint64));
	}
	memcpy(w->val + (size_t) w->n * w->nkeys, val, w->nkeys * sizeof(Datum));
	memcpy(w->nul + (size_t) w->n * w->nkeys, nul, w->nkeys * sizeof(bool));
	w->tid[w->n++] = sift_key_from_tid(&tid);
}

/* The columns of ucol of the exact entries of the group, from the units: uv[c * m + k] and ust[c * m + k] for the k-th exact entry (sift_f1_gord_values); m: their number */
static uint32
group_values(const WalkPlan *p, SiftF1GOrd *g, const TieGroup *gr, int64 **uv, uint8 **ust)
{
	int		   *src = palloc(gr->n * sizeof(int));
	SiftKey    *tid = palloc(gr->n * sizeof(SiftKey));
	uint32		m = 0;

	for (uint32 i = 0; i < gr->n; i++)
		if (gr->ent[i].exact)
		{
			src[m] = gr->ent[i].src;
			tid[m++] = sift_key_from_tid(&gr->ent[i].tid);
		}
	*uv = palloc(((size_t) p->nucol * m + SIFT_COL_PAD / 8 + 1) * sizeof(int64));
	*ust = palloc((size_t) p->nucol * m + 1);
	for (int c = 0; c < p->nucol; c++)
		sift_f1_gord_values(g, p->ucol[c].leaf, src, tid, m, *uv + (size_t) c * m, *ust + (size_t) c * m);
	pfree(src);
	pfree(tid);
	return m;
}

/* the row of the k-th exact entry from the units, when they hold every column of ucol of it (NULL: the heap must give it) */
static TupleTableSlot *
unit_row(const WalkPlan *p, Datum lead, bool lead_null, const int64 *uv, const uint8 *ust, uint32 m, uint32 k)
{
	TupleTableSlot *s = p->uslot;

	for (int c = 0; c < p->nucol; c++)
		if (ust[(size_t) c * m + k] == 0)
			return NULL;
	ExecClearTuple(s);
	memset(s->tts_isnull, true, s->tts_tupleDescriptor->natts * sizeof(bool));
	s->tts_values[p->cur.heap_att - 1] = lead;
	s->tts_isnull[p->cur.heap_att - 1] = lead_null;
	for (int c = 0; c < p->nucol; c++)
	{
		const size_t at = (size_t) c * m + k;

		s->tts_isnull[p->ucol[c].att - 1] = ust[at] == 2;
		s->tts_values[p->ucol[c].att - 1] = ust[at] == 2 ? (Datum) 0 : key_datum(p->ucol[c].typid, uv[at]);
	}
	return ExecStoreVirtualTuple(s);
}

/*
 * The group is read: wholly before the OFFSET (thrown), its rows are counted; else they are the winners. An exact entry needs its row only for the conditions, and past the OFFSET for its keys:
 * the units give it in a group large enough, the heap in any other. true: the rows wanted are all counted or kept.
 */
static bool
group_close(const WalkPlan *p, SiftF1GOrd *g, TieGroup *gr, SiftF1GWinners *w)
{
	const SiftF1GWalkShape *sh = p->sh;
	const int	nk = sh->nkeys;
	const bool	thrown = w->skipped + w->n + gr->n <= sh->skip,
				need_row = p->quals != NULL || (!thrown && nk > 1),
				units = need_row && gr->n >= GORD_VALUES_MIN && p->uquals && (thrown || p->ukeys);
	const Datum lead = gr->isnull ? (Datum) 0 : OidIsValid(p->cur.collid) ? PointerGetDatum(cstring_to_text_with_len(gr->str.data, gr->str.len)) : key_datum(p->cur.typid, gr->key);
	int64	   *uv = NULL;
	uint8	   *ust = NULL;
	const uint32 m = units ? group_values(p, g, gr, &uv, &ust) : 0;
	uint32		k = 0;
	Datum		val[SIFT_AGG_MAX_KEYS];
	bool		nul[SIFT_AGG_MAX_KEYS];

	for (uint32 i = 0; i < gr->n; i++)
	{
		const GEnt *e = &gr->ent[i];
		TupleTableSlot *slot = NULL;

		if (!e->exact)
		{
			if (thrown)
				w->skipped++;
			else
				winner_put(w, gr->val + (size_t) e->at * nk, gr->nul + (size_t) e->at * nk, e->tid);
			continue;
		}
		if (units)
			slot = unit_row(p, lead, gr->isnull, uv, ust, m, k++);
		if (need_row && slot == NULL)
		{
			SiftF1GRow	row = {.tid = e->tid};

			slot = sift_f1_gord_row(g, &row);
		}
		if (need_row && !row_passes(p, slot))
			continue;
		if (thrown)
		{
			w->skipped++;
			continue;
		}
		if (slot != NULL)
			keys_of(p, slot, val, nul);
		else
			val[0] = lead, nul[0] = gr->isnull;
		winner_put(w, val, nul, e->tid);
	}
	if (units)
	{
		pfree(uv);
		pfree(ust);
	}
	gr->n = gr->nheld = 0;
	return w->skipped + w->n >= sh->rows;
}

/*
 * The cut takes the front of the OFFSET off the order (a walk with conditions decides each row, and reads them all); the groups follow until the rows wanted are counted or kept. The winners
 * are the order's when the walk ended at a group past them, or at the end of every source; where it ran out of budget, or of the entries of the ends of a segment's order, it says nothing.
 */
static bool
walk_run(const WalkPlan *p, SiftF1GOrd *g, SiftF1GWinners *w)
{
	TieGroup		gr = {0};
	SiftF1GRow	row;
	bool		closed = false;

	initStringInfo(&gr.str);
	if (p->quals == NULL && p->sh->skip >= GORD_SKIP_MIN)
		w->skipped = sift_f1_gord_skip(g, p->sh->skip);
	while (!closed && sift_f1_gord_next(g, &row))
	{
		if (gr.n > 0 && !same_key(p, &gr, &row))
			closed = group_close(p, g, &gr, w);
		if (!closed)
			group_add(p, g, &gr, &row);
	}
	if (!closed && gr.n > 0 && !sift_f1_gord_over(g))
		(void) group_close(p, g, &gr, w);
	return !sift_f1_gord_over(g) && (closed || !sift_f1_gord_short(g));
}

/*
 * The heap rows the walk of a scan with conditions may fetch, past those of its winners: as many as the units a Top-N reads and the heap pages that are not all-visible whose rows
 * they vet cost (no statistics: no correlation). The winners are the rows it gives, less an OFFSET it passes over unread (no condition is left, or the units hold the columns of those left),
 * and no more than the units hold for the scan.
 * false: the winners alone cost more than the units
 */
static bool
walk_budget(const WalkPlan *p, SiftF1GOrd *g)
{
	const Form_pg_class rel = p->cur.heap->rd_rel;
	const double vis = rel->relpages > 0 ? Min(1.0, (double) rel->relallvisible / rel->relpages) : 0;
	double		rows,
				fetches,
				winners,
				ndistinct,
				corr = 0;
	int32		width;

	if (p->sh->clauses == NIL)
		return true;
	rows = sift_f1_gord_zone_rows(g, p->zone, p->nzone);
	if (!keycols_col_stats(p->cur.heap, p->cur.heap_att, &ndistinct, &corr, &width))
		corr = 0;
	fetches = (rows / GORD_UNIT_FETCH + GORD_VET_PAGE * (1 - vis) * Min(rows, Max(rel->relpages, 1))) / (1 - corr * corr * (1 - GORD_NEXT_FETCH));
	winners = Min(rows, p->cur.rows - (p->uquals ? Min(p->sh->skip, p->cur.rows) : 0));
	if (fetches < winners)
		return false;
	sift_f1_gord_fetches(g, (uint64) (fetches - winners));
	return true;
}

bool
sift_f1_gwalk(MemoryContext cx, const SiftF1GWalkShape *sh, Relation heap, Relation index, Snapshot snap, SiftF1GOrdKeep *keep, SiftF1GWinners *w)
{
	MemoryContext old = MemoryContextSwitchTo(cx);
	WalkPlan	p;
	SiftF1GOrd *g;
	bool		answered = false;

	*w = (SiftF1GWinners) {.nkeys = sh->nkeys};
	if (walk_plan(&p, sh, heap, index, snap) && (g = sift_f1_gord_open(cx, &p.cur, keep)) != NULL)
	{
		plan_quals(&p, heap, index, plan_residual(&p, sift_f1_gord_grouped(g)));
		answered = walk_budget(&p, g) && walk_run(&p, g, w);
		w->examined = sift_f1_gord_examined(g);
		w->fetched = sift_f1_gord_fetched(g);
		sift_f1_gord_close(g);
	}
	if (p.uslot != NULL)
		ExecDropSingleTupleTableSlot(p.uslot);
	if (p.econtext != NULL)
		FreeExprContext(p.econtext, true);
	MemoryContextSwitchTo(old);
	return answered;
}
