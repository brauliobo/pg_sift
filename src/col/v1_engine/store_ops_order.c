/*
 * col/v1_engine/store_ops_order.c - SiftOrderOps of Format 1 (core/store/ops.h). The files of col/v1_engine/ are the part of the Format 1 store that reads the engine's headers
 * (agg/), which a file of col/v1/ may not include (scripts/check-format-isolation.sh); they move into col/v1/ once those headers are format-neutral.
 *
 * A Format 1 source gives the rows of its units as they are stored, so no prefix of attributes is an order of its batches (sorted_by is false and a sorted source is never asked for);
 * the lead key is the attribute its keyed units are cut by. scan_rows keeps the best rows of an ORDER BY .. LIMIT of one relation: from the global order of the first sort column when the
 * index keeps one (v1_gorder_cursor.h), whose first rows the heap confirms, else by folding the batches of its source (col/source_fold.h) into the best rows, with the quals the source
 * does not run decided on the decoded batch, the aggregates of the whole set and the chunks of a text match when the statement asks; the winners are the tags (TIDs) of the rows, which
 * the node fetches from the heap in order.
 */
/* check-memory: allow-allocs every array here follows the columns of one scan or the rows of one batch, not the rows of the relation */
#include "postgres.h"

#include "access/genam.h"
#include "access/stratnum.h"
#include "access/table.h"
#include "access/tableam.h"
#include "catalog/pg_am_d.h"
#include "catalog/pg_type_d.h"
#include "commands/defrem.h"
#include "common/int.h"
#include "executor/executor.h"
#include "nodes/nodeFuncs.h"
#include "nodes/primnodes.h"
#include "rewrite/rewriteManip.h"
#include "utils/array.h"
#include "utils/lsyscache.h"
#include "utils/memutils.h"
#include "utils/rel.h"
#include "utils/typcache.h"

#include "agg/engine.h"
#include "agg/topn/rows.h"
#include "agg/topn/topn.h"
#include "agg/vexpr.h"
#include "col/am.h"
#include "col/source_fold.h"
#include "col/v1/gorder/gorder.h"
#include "col/v1/reader.h"
#include "col/v1/runs.h"
#include "col/v1/store_ops.h"
#include "col/v1_engine/gorder_cursor.h"
#include "core/compat.h"
#include "core/memtrack.h"
#include "core/sift.h"
#include "table/v1/rel.h"

static bool
order_sorted_by(Oid relid, bool is_table, const int *atts, int n)
{
	return false;
}

static int
order_lead_att(Oid relid, bool is_table)
{
	SiftV1Rel	r;
	const SiftV1ReaderOps *rd;
	int			leaf,
				att;

	if (is_table)
		return 0;
	r = sift_v1_rel_open(relid, false);
	rd = sift_v1_reader_of(false);
	leaf = rd->key_leaf(r.rel);
	att = leaf < 0 ? 0 : rd->layout(r.rel)->leaf[leaf].attno;
	sift_v1_rel_close(&r);
	return att;
}

/* ---- the row Top-N with what the batches of the source are folded for: keys computed from columns, the aggregates of the whole set, a text match ---- */

typedef struct RowsFold
{
	SiftV6Rows *rows;
	SiftV6Group *totals;
	const SiftSrcFold *fold;
} RowsFold;

static void
rows_emit(void *arg, const SiftBatchSel *bs, SiftVec *const *keyvec, SiftVec *const *argvec)
{
	const RowsFold *f = arg;

	sift_v6_rows_update(f->rows, bs, keyvec, sift_srcfold_tags(f->fold));
	if (f->totals != NULL)
		sift_v6_group_update(f->totals, bs, keyvec, argvec);
}

typedef struct RowsOpen
{
	MemoryContext cx;
	Snapshot	snap;
	SiftV1Scan	scan;
} RowsOpen;

static SiftV6Source *
rows_open(void *arg, const SiftV6Input *in, const SiftV6Vexpr *quals, const struct SiftV6Bq *texts)
{
	const RowsOpen *o = arg;
	SiftV1Scan	scan = o->scan;

	scan.texts = texts;
	return sift_v1_source_open(o->cx, o->snap, in, quals, &scan);
}

/* The units of a row Top-N by one integer column, with no filter, that the heads of their sorted runs answer (col/v1/runs.h): their best rows are offered without the unit being read */
typedef struct HeadSink
{
	SiftV1UnitSink sink;
	SiftV6Rows *rows;
	SiftV6ScanStats *stats;
	int			leaf;
	bool		desc;
	uint32		want;
} HeadSink;

static bool
head_offer(void *arg, const SiftV1ReaderOps *rd, void *src, const SiftSrcUnit *unit)
{
	HeadSink   *h = arg;
	SiftCHeadEnt e[SIFT_CRUN_HEAD_MAX];
	const bool	isnull = false;

	if (!rd->unit_head(src, unit, h->leaf, h->desc, h->want, e))
		return false;
	for (uint32 i = 0; i < h->want; i++)
		sift_v6_rows_put_raw(h->rows, &e[i].key, NULL, NULL, &isnull, e[i].addr);
	h->stats->run_heads++;
	return true;
}

static bool
sort_desc(const SiftV6TopKItem *item)
{
	Oid			opfamily,
				opcintype;
	SiftCmpStrategy cmptype;

	get_ordering_op_properties(item->sortop, &opfamily, &opcintype, &cmptype);
	return cmptype == SIFT_CMP_GT;
}

static bool
int_key_type(Oid typid)
{
	return typid == INT2OID || typid == INT4OID || typid == INT8OID || typid == DATEOID || typid == TIMESTAMPOID || typid == TIMESTAMPTZOID;
}

/* the sink of the heads when every row of the relation is a candidate and the Top-N keeps no more rows than a head holds at one end */
static const SiftV1UnitSink *
head_sink(MemoryContext cx, const SiftV6Spec *spec, SiftV6Rows *rows, Relation host, bool is_table, bool filtered, SiftV6ScanStats *stats)
{
	const SiftV6Col *k = &spec->key[spec->topk_item[0].pos];
	const SiftSrcLayout *lay = sift_v1_reader_of(is_table)->layout(host);
	const SiftSrcLeaf *leaf = spec->nkeys == 1 && k->jleaf == 0 && int_key_type(k->typid) ? sift_v1_att_leaf(lay, k->attno) : NULL;
	HeadSink   *h;

	if (filtered || leaf == NULL || spec->nderive > 0 || spec->vqual != NIL || spec->topk == 0 || spec->topk > SIFT_CRUN_HEAD_MAX)
		return NULL;
	h = MemoryContextAllocZero(cx, sizeof(HeadSink));
	*h = (HeadSink) {.sink = {.offer = head_offer,.arg = h},.rows = rows,.stats = stats,.leaf = leaf - lay->leaf,.desc = sort_desc(&spec->topk_item[0]),.want = spec->topk};
	return &h->sink;
}

static void
rows_fold(const SiftV6Spec *spec, SiftV6Rows *rows, SiftV6Group *totals, struct SiftV6StarRun *star, Relation heap, Relation index, ScanKey keys, int nkeys,
		  const struct SiftStoreQuals *quals, Snapshot snap, SiftV6ScanStats *stats, SiftV6ChunkFn next_chunk, void *chunk_arg)
{
	MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift v1 rows");
	const bool	is_table = index == NULL;
	RowsOpen	o = {.cx = cx,.snap = snap,.scan = is_table ? (SiftV1Scan) {0} : sift_v1_key_scan(index, keys, nkeys, spec->vqual)};
	RowsFold	emit = {.rows = rows,.totals = totals};
	SiftSrcFoldArgs a = {.spec = spec,.stats = stats,.host = is_table ? heap : index,.is_table = is_table,
		.quals = is_table ? quals->clauses : sift_srcfold_scankey_quals(index, keys, nkeys),.estate = is_table ? quals->estate : NULL};
	SiftSrcFold *f;
	const struct SiftTidBridge *bridge;

	if (star != NULL)
	{
		a.group = totals;
		a.rows = rows;
		a.star = star;
	}
	else
	{
		a.emit = rows_emit;
		a.emit_arg = &emit;
	}
	emit.fold = f = sift_srcfold_new(&a, sift_mem_allocset_create(cx, "sift v1 rows fold"));
	if (totals == NULL && star == NULL && next_chunk == NULL)
		o.scan.cube = head_sink(cx, spec, rows, a.host, is_table, is_table ? quals->clauses != NIL : nkeys > 0, stats);
	if (!is_table && totals == NULL && star == NULL && spec->key[spec->topk_item[0].pos].jleaf == 0)
	{
		o.scan.bound = sift_v6_rows_bound(rows);
		o.scan.bound_att = spec->key[spec->topk_item[0].pos].attno;
	}
	if (next_chunk == NULL)
		sift_srcfold_run(f, rows_open, &o);
	while (next_chunk != NULL && next_chunk(chunk_arg, &bridge))
	{
		sift_srcfold_count_chunk(stats, bridge);
		o.scan.bridge = bridge;
		sift_srcfold_run(f, rows_open, &o);
	}
	sift_srcfold_finish(f);
	MemoryContextDelete(cx);
}

/* ---- the Top-N over the global order of the first sort column ---- */

/* the entries the walk examines at most: a qual that few rows pass, or an order of dead rows, is read faster from the units */
#define GORD_SCAN_MIN	4096
#define GORD_SCAN_MULT	64
/*
 * The heap rows the walk of a scan with clauses fetches at most: as many as the units a Top-N reads cost, in fetches. A row of the units costs 1 / GORD_UNIT_FETCH of one, a heap
 * page they vet GORD_VET_PAGE; a fetch of the walk costs GORD_NEXT_FETCH of one when its row is on the page of the last (|correlation| squared of the sort column, as PostgreSQL prices it)
 */
#define GORD_UNIT_FETCH	16
#define GORD_VET_PAGE	4
#define GORD_NEXT_FETCH	0.25
#define GORD_ZONE_TESTS	8

/* What the two Top-N entries of the store (the rows of scan_rows, the tournament of topn_open) tell of their sort: the columns of the index, the direction of the first, the rows they want */
typedef struct GOrdShape
{
	int			nkeys;
	const SiftV6Col *key;
	bool		desc;
	bool		nulls_first;
	bool		ties;			/* more sort columns than the first: the rows that tie on it are all read */
	uint32		rows;
	uint64		skip;			/* the first rows of the order the Top-N passes over (its OFFSET): read unordered where the walk can */
} GOrdShape;

typedef struct GOrdPlan
{
	SiftV1GOrdSpec cur;
	int			nkeys;
	AttrNumber	att[SIFT_V6_MAX_KEYS];	/* the attribute of the heap of each sort column */
	Oid			typid[SIFT_V6_MAX_KEYS];
	List	   *clauses;		/* the conjuncts of the scan over the heap row (Vars of varno 1) */
	List	   *bounded;		/* ... that the bounds of the walk say */
	List	   *pinned;			/* ... that pin i says (cur.pinleaf[i]) */
	ExprState  *quals;			/* ... the others, which the heap row of an entry decides */
	ExprContext *econtext;
	SiftColZoneTest zone[GORD_ZONE_TESTS];	/* the tests of the clauses that the zones of the units say: what a read of the units would take */
	int			nzone;
	bool		ties;			/* more sort columns than the first: the rows that tie on it are all read */
	uint64		skip;			/* GOrdShape.skip */
} GOrdPlan;

/* the rows the walk found, before the Top-N takes them: a walk that cannot answer leaves the Top-N as it was */
typedef struct GOrdWinners
{
	int			nkeys;
	uint32		n;
	uint32		room;
	uint64		skipped;		/* the first rows of the order passed over before the winners (sift_v1_gord_skip) */
	Datum	   *val;
	bool	   *nul;
	uint64	   *tid;
} GOrdWinners;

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

/* a node of a clause the heap row alone does not decide: a column that is not an attribute of the table, a parameter or a subquery */
static bool
beyond_heap_row(Node *n, void *natts)
{
	if (n == NULL)
		return false;
	if (IsA(n, Var))
		return ((Var *) n)->varno != 1 || ((Var *) n)->varlevelsup != 0 || ((Var *) n)->varattno <= 0 || ((Var *) n)->varattno > *(int *) natts;
	if (IsA(n, Param) || IsA(n, SubLink) || IsA(n, SubPlan))
		return true;
	return expression_tree_walker(n, beyond_heap_row, natts);
}

static bool
json_key(const ScanKeyData *k)
{
	return k->sk_strategy == COL_STRAT_JSONB_EXISTS || k->sk_strategy == COL_STRAT_JSONB_TYPE;
}

/* The index column of a heap attribute whose leaf holds it alone, as the leaf's number; -1: none */
static int
heap_att_leaf(Relation index, AttrNumber att)
{
	const SiftSrcLayout *lay = sift_v1_reader_of(false)->layout(index);
	const SiftSrcLeaf *leaf;

	for (int i = 0; i < index->rd_index->indnatts; i++)
		if (index->rd_index->indkey.values[i] == att)
			return (leaf = sift_v1_att_leaf(lay, i + 1)) == NULL ? -1 : (int) (leaf - lay->leaf);
	return -1;
}

/* The comparison a clause makes of an integer column with a constant of its type, as a btree strategy with the column on the left (0: it is not one) */
static int
int_cmp(Node *n, AttrNumber *att, int64 *val)
{
	const OpExpr *op = (const OpExpr *) n;
	const Node *l,
			   *r;
	const Var  *v;
	const Const *c;
	int			strat;

	if (!IsA(n, OpExpr) || list_length(op->args) != 2)
		return 0;
	l = linitial(op->args);
	r = lsecond(op->args);
	v = (const Var *) (IsA(l, Var) ? l : r);
	c = (const Const *) (IsA(l, Var) ? r : l);
	if (!IsA(v, Var) || !IsA(c, Const) || c->constisnull || c->consttype != v->vartype || !int_key_type(v->vartype))
		return 0;
	strat = get_op_opfamily_strategy(op->opno, get_opclass_family(GetDefaultOpClass(v->vartype, BTREE_AM_OID)));
	if ((const Node *) v == r && strat != BTEqualStrategyNumber && strat != 0)
		strat = BTMaxStrategyNumber + 1 - strat;
	*att = v->varattno;
	*val = key_of(v->vartype, c->constvalue);
	return strat;
}

/* the keys [lo, hi] that a comparison of strategy strat with val passes; false: none */
static bool
strat_range(int strat, int64 val, int64 *lo, int64 *hi)
{
	*lo = PG_INT64_MIN;
	*hi = PG_INT64_MAX;
	if (strat == BTLessStrategyNumber)
		return !pg_sub_s64_overflow(val, 1, hi);
	if (strat == BTGreaterStrategyNumber)
		return !pg_add_s64_overflow(val, 1, lo);
	if (strat != BTGreaterEqualStrategyNumber)
		*hi = val;
	if (strat != BTLessEqualStrategyNumber)
		*lo = val;
	return true;
}

/* The bound a comparison sets on the first sort column; false: it sets none the walk can start or stop at */
static bool
key_bound(SiftV1GOrdSpec *cur, int strat, int64 val)
{
	int64		lo,
				hi;

	if (!strat_range(strat, val, &lo, &hi))
		return false;
	if (strat != BTLessStrategyNumber && strat != BTLessEqualStrategyNumber)
	{
		cur->lo = cur->has_lo ? Max(cur->lo, lo) : lo;
		cur->has_lo = true;
	}
	if (strat != BTGreaterStrategyNumber && strat != BTGreaterEqualStrategyNumber)
	{
		cur->hi = cur->has_hi ? Min(cur->hi, hi) : hi;
		cur->has_hi = true;
	}
	return true;
}

/* The values a clause pins another leaf to: an equality, or an IN list of constants of the column's type; 0: none (or more than the pins left) */
static int
pin_values(Node *n, AttrNumber *att, int64 *vals, int room)
{
	const ScalarArrayOpExpr *sa = (const ScalarArrayOpExpr *) n;
	const Var  *v;
	const Const *c;
	Datum	   *elems;
	bool	   *nulls;
	int			nel,
				strat = int_cmp(n, att, vals);
	int16		len;
	bool		byval;
	char		align;

	if (strat != 0 || !IsA(n, ScalarArrayOpExpr))
		return strat == BTEqualStrategyNumber && room > 0;
	v = linitial(sa->args);
	c = lsecond(sa->args);
	if (!sa->useOr || !IsA(v, Var) || !IsA(c, Const) || c->constisnull || !int_key_type(v->vartype) || get_element_type(c->consttype) != v->vartype ||
		get_op_opfamily_strategy(sa->opno, get_opclass_family(GetDefaultOpClass(v->vartype, BTREE_AM_OID))) != BTEqualStrategyNumber)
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

/* the test the zones make of a comparison (strat) or a list of n values of leaf */
static void
zone_add(GOrdPlan *p, int leaf, int strat, int n, const int64 *vals)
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

/* What the clauses say the walk reads: the bounds of the first sort column, and the groups of the other leaves they pin (one clause a leaf) */
static void
gorder_narrow(GOrdPlan *p, Relation index)
{
	foreach_ptr(Node, q, p->clauses)
	{
		AttrNumber	att;
		int64		vals[SIFT_GORD_PIN_MAX];
		const int	strat = int_cmp(q, &att, &vals[0]);
		const int	n = pin_values(q, &att, vals, SIFT_GORD_PIN_MAX);
		const int	leaf = strat != 0 || n > 0 ? heap_att_leaf(index, att) : -1;
		bool		taken = false;

		if (leaf >= 0)
			zone_add(p, leaf, strat, n, vals);
		if (strat != 0 && att == p->att[0] && key_bound(&p->cur, strat, vals[0]))
		{
			p->bounded = lappend(p->bounded, q);
			continue;
		}
		if (n == 0 || n > SIFT_GORD_PIN_MAX - p->cur.npin || att == p->att[0] || leaf < 0)
			continue;
		for (int i = 0; i < p->cur.npin; i++)
			taken |= p->cur.pinleaf[i] == leaf;
		for (int i = 0; !taken && i < n; i++)
		{
			p->cur.pinleaf[p->cur.npin] = leaf;
			p->cur.pinval[p->cur.npin++] = vals[i];
			p->pinned = lappend(p->pinned, q);
		}
	}
}

/* The clauses of the scan over the heap row (Vars of varno 1, no parameter): false when one is not, and the walk cannot decide the rows */
static bool
gorder_quals(List *clauses, Relation heap, Relation index, GOrdPlan *p)
{
	int			natts = RelationGetNumberOfAttributes(heap);

	foreach_ptr(Node, q, clauses)
		if (beyond_heap_row(q, &natts))
			return false;
	p->clauses = clauses;
	gorder_narrow(p, index);
	return true;
}

/* The clauses the walk does not say, decided on the heap row of each entry: those of its bounds, and the pins of the leaf whose groups it reads, are the walk's */
static void
gorder_residual(MemoryContext cx, GOrdPlan *p, SiftV1GOrd *g)
{
	const int	grouped = sift_v1_gord_grouped(g);
	List	   *rest = NIL;
	MemoryContext old;

	foreach_ptr(Node, q, p->clauses)
	{
		bool		said = list_member_ptr(p->bounded, q);

		for (int i = 0; !said && i < p->cur.npin; i++)
			said = p->cur.pinleaf[i] == grouped && list_nth(p->pinned, i) == q;
		if (!said)
			rest = lappend(rest, q);
	}
	if (rest == NIL)
		return;
	old = MemoryContextSwitchTo(cx);
	fix_opfuncids((Node *) rest);
	p->quals = ExecInitQual(rest, NULL);
	p->econtext = CreateStandaloneExprContext();
	MemoryContextSwitchTo(old);
}

/* the clauses of the scan keys of the rows path and the quals no key says; false: a key no clause says */
static bool
rows_clauses(const SiftV6Spec *spec, Relation index, ScanKey keys, int nkeys, List **clauses)
{
	for (int i = 0; i < nkeys; i++)
		if (json_key(&keys[i]))
			return false;
	*clauses = list_concat(sift_srcfold_scankey_quals(index, keys, nkeys), list_copy(spec->vqual));
	return true;
}

/* the sort columns are plain columns of the index whose heap values are the Datums of an int64 key, the first of a type the order of its key is the order of */
static bool
gorder_plan(const GOrdShape *sh, Relation heap, Relation index, Snapshot snap, GOrdPlan *p)
{
	const SiftSrcLayout *lay = sift_v1_reader_of(false)->layout(index);
	const SiftSrcLeaf *leaf;

	*p = (GOrdPlan) {.nkeys = sh->nkeys,.ties = sh->ties,.skip = sh->skip};
	if (sh->rows == 0 || sh->rows > SIFT_CORDER_MAX_ROWS)
		return false;
	for (int i = 0; i < sh->nkeys; i++)
	{
		if (sh->key[i].attno > index->rd_index->indnatts || !int_key_type(sh->key[i].typid))
			return false;
		p->att[i] = index->rd_index->indkey.values[sh->key[i].attno - 1];
		p->typid[i] = sh->key[i].typid;
		if (p->att[i] == 0)
			return false;
	}
	leaf = sift_v1_att_leaf(lay, sh->key[0].attno);
	if (leaf == NULL)
		return false;
	p->cur = (SiftV1GOrdSpec) {.heap = heap,.index = index,.snapshot = snap,.leaf = leaf - lay->leaf,.heap_att = p->att[0],.typid = p->typid[0],.desc = sh->desc,
		.nulls_first = sh->nulls_first,.rows = sh->rows,.budget = Max(GORD_SCAN_MIN, (uint64) GORD_SCAN_MULT * sh->rows),.fetches = PG_UINT64_MAX};
	return true;
}

/* false: the row fails the quals of the scan */
static bool
winner_add(GOrdWinners *w, const GOrdPlan *p, SiftV1GOrd *g, SiftV1GRow *row)
{
	TupleTableSlot *slot = NULL;
	Datum	   *val;
	bool	   *nul;

	if (p->quals != NULL || p->ties)
	{
		slot = sift_v1_gord_row(g, row);
		if (p->quals != NULL)
		{
			p->econtext->ecxt_scantuple = slot;
			ResetExprContext(p->econtext);
			if (!ExecQual(p->quals, p->econtext))
				return false;
		}
	}
	if (w->n == w->room)
	{
		w->room = Max(w->room * 2, 64);
		w->val = w->val == NULL ? palloc(w->room * w->nkeys * sizeof(Datum)) : repalloc(w->val, w->room * w->nkeys * sizeof(Datum));
		w->nul = w->nul == NULL ? palloc(w->room * w->nkeys * sizeof(bool)) : repalloc(w->nul, w->room * w->nkeys * sizeof(bool));
		w->tid = w->tid == NULL ? palloc(w->room * sizeof(uint64)) : repalloc(w->tid, w->room * sizeof(uint64));
	}
	val = w->val + (size_t) w->n * w->nkeys;
	nul = w->nul + (size_t) w->n * w->nkeys;
	for (int j = 0; j < w->nkeys; j++)
		if (slot != NULL)
			val[j] = slot_getattr(slot, p->att[j], &nul[j]);
		else
		{
			nul[j] = row->isnull;
			val[j] = row->isnull ? (Datum) 0 : key_datum(p->typid[0], row->key);
		}
	w->tid[w->n++] = sift_key_from_tid(&row->tid);
	return true;
}

/*
 * The first rows of the order, and with more sort columns every row that ties the last on the first (the rows that sort first among them are not the order's first). The winners are
 * the order's own while the walk ended inside it: after the rows wanted (or the rows that tie the last), or at the end of every source; where it ran out of budget or of a segment's ends it says nothing.
 */
static bool
gorder_walk(SiftV1GOrd *g, const GOrdPlan *p, uint32 rows, GOrdWinners *w)
{
	SiftV1GRow	row;
	int64		last = 0;
	bool		last_null = false,
				done = false;

	w->skipped = p->ties || p->quals != NULL ? 0 : sift_v1_gord_skip(g, p->skip);
	rows -= (uint32) w->skipped;
	while (!(w->n >= rows && !p->ties) && sift_v1_gord_next(g, &row))
	{
		if (w->n >= rows && (row.isnull != last_null || row.key != last))
		{
			done = true;
			break;
		}
		if (winner_add(w, p, g, &row))
		{
			last = row.key;
			last_null = row.isnull;
		}
	}
	done |= w->n >= rows && !p->ties;
	return !sift_v1_gord_over(g) && (done || !sift_v1_gord_short(g));
}

/*
 * The heap rows the walk of a scan with clauses may fetch, past those of its winners: as many as the units a Top-N reads and the heap pages that are not all-visible whose rows
 * they vet cost (no statistics: no correlation). The winners are the rows it gives, less an OFFSET it passes over unread, and no more than the units hold for the scan.
 * false: the winners alone cost more than the units
 */
static bool
gorder_budget(const GOrdPlan *p, SiftV1GOrd *g)
{
	const Form_pg_class rel = p->cur.heap->rd_rel;
	const double vis = rel->relpages > 0 ? Min(1.0, (double) rel->relallvisible / rel->relpages) : 0;
	const bool	skips = !p->ties && p->quals == NULL && sift_v1_gord_skips(g);
	double		rows,
				fetches,
				winners,
				ndistinct,
				corr = 0;
	int32		width;

	if (p->clauses == NIL)
		return true;
	rows = sift_v1_gord_zone_rows(g, p->zone, p->nzone);
	if (!keycols_col_stats(p->cur.heap, p->att[0], &ndistinct, &corr, &width))
		corr = 0;
	fetches = (rows / GORD_UNIT_FETCH + GORD_VET_PAGE * (1 - vis) * Min(rows, Max(rel->relpages, 1))) / (1 - corr * corr * (1 - GORD_NEXT_FETCH));
	winners = Min(rows, p->cur.rows - (skips ? Min(p->skip, p->cur.rows) : 0));
	if (fetches < winners)
		return false;
	sift_v1_gord_fetches(g, (uint64) (fetches - winners));
	return true;
}

/* the winners of the order the stored segments and the write buffers give, as the snapshot sees them, in cx; false: the order cannot answer, and nothing was kept */
static bool
gorder_winners(MemoryContext cx, GOrdPlan *p, uint32 rows, GOrdWinners *w, uint64 *examined, SiftV1GOrdKeep *keep)
{
	SiftV1GOrd *g = sift_v1_gord_open(cx, &p->cur, keep);
	MemoryContext old = MemoryContextSwitchTo(cx);
	bool		answered = false;

	*w = (GOrdWinners) {.nkeys = p->nkeys};
	if (g != NULL)
	{
		gorder_residual(cx, p, g);
		answered = gorder_budget(p, g) && gorder_walk(g, p, rows, w);
		*examined = sift_v1_gord_examined(g);
		sift_v1_gord_close(g);
	}
	MemoryContextSwitchTo(old);
	return answered;
}

/* ---- the rows of scan_rows ---- */

/* the reader the walks of the source keep from one run of the node to the next */
static SiftV1GOrdKeep *
rows_keep(SiftRowsKeep *keep)
{
	if (keep != NULL && keep->state == NULL)
		keep->state = sift_v1_gord_keep_new(keep->cx);
	return keep != NULL ? keep->state : NULL;
}

static void
order_rows_end(SiftRowsKeep *keep)
{
	sift_v1_gord_keep_end(keep->state);
}

/* the sort of the row Top-N of spec */
static GOrdShape
rows_shape(const SiftV6Spec *spec)
{
	const SiftV6TopKItem *item = &spec->topk_item[0];
	return (GOrdShape) {.nkeys = spec->nkeys,.key = spec->key,.desc = sort_desc(item),.nulls_first = item->nulls_first,.ties = spec->nkeys > 1 || spec->topk_ties,
		.rows = spec->topk};
}

static bool
gorder_rows(const SiftV6Spec *spec, SiftV6Rows *rows, Relation heap, Relation index, ScanKey keys, int nkeys, Snapshot snap, SiftV6ScanStats *stats, SiftRowsKeep *keep)
{
	MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift v1 gorder");
	const GOrdShape sh = rows_shape(spec);
	GOrdPlan	p;
	GOrdWinners w = {0};
	uint64		examined = 0;
	List	   *clauses;
	bool		answered;

	answered = index != NULL && rows_clauses(spec, index, keys, nkeys, &clauses) && gorder_plan(&sh, heap, index, snap, &p) && gorder_quals(clauses, heap, index, &p) &&
		gorder_winners(cx, &p, spec->topk, &w, &examined, rows_keep(keep));
	for (uint32 i = 0; answered && i < w.n; i++)
		sift_v6_rows_put(rows, w.val + (size_t) i * w.nkeys, w.nul + (size_t) i * w.nkeys, w.tid[i]);
	stats->batches += answered;
	stats->rows += examined;
	stats->global_order_reads += answered;
	GORD_ANSWERED(answered);
	MemoryContextDelete(cx);
	return answered;
}

/* ---- the tournament of topn_open: one unit that holds the winners of the order ---- */

typedef struct TopNSrc
{
	MemoryContext cx;
	Relation	heap;
	Snapshot	snapshot;
	GOrdPlan	plan;
	GOrdWinners w;
	IndexFetchTableData *fetch;
	TupleTableSlot *slot;
} TopNSrc;

static void
topn_seed(void *src, SiftTournament *t)
{
	const SiftTournBound unknown = {0};

	sift_tourn_push(t, STOK_GRANULE, 0, 0, 0, &unknown, NULL);
}

static void
topn_scan(void *src, SiftTournament *t, const SiftTopNSchedTok *tok)
{
	const TopNSrc *s = src;

	for (uint32 i = 0; i < s->w.n; i++)
	{
		SiftTopNWinRow row = {.tid = s->w.tid[i]};

		for (int j = 0; j < s->w.nkeys; j++)
		{
			const size_t at = (size_t) i * s->w.nkeys + j;

			row.nulls |= (uint8) (s->w.nul[at] << j);
			row.key[j] = s->w.nul[at] ? 0 : key_of(s->plan.typid[j], s->w.val[at]);
		}
		sift_tourn_offer(t, &row);
	}
}

static void
topn_unused(void *src, SiftTournament *t, const SiftTopNSchedTok *tok)
{
	SIFT_INVARIANT(false, "the Top-N source of a Format 1 index has one unit, which is read");
}

/* the sort column of the heap attribute att (-1: none): its value is the winner's key, which the walk confirmed */
static int
sort_col(const GOrdPlan *p, AttrNumber att)
{
	for (int j = 0; j < p->nkeys; j++)
		if (p->att[j] == att)
			return j;
	return -1;
}

/* the columns of a winner: the sort columns from its keys alone, any other from the heap row */
static bool
topn_fetch(void *src, const SiftTopNWinRow *w, const AttrNumber *attnos, int n, Datum *values, bool *isnull)
{
	const TopNSrc *s = src;
	ItemPointerData tid;
	bool		again = false,
				dead;
	int			keyed = 0;

	for (int i = 0; i < n; i++)
	{
		const int	j = sort_col(&s->plan, attnos[i]);

		if (j < 0)
			break;
		isnull[i] = (w->nulls >> j) & 1;
		values[i] = isnull[i] ? (Datum) 0 : key_datum(s->plan.typid[j], w->key[j]);
		keyed++;
	}
	if (keyed == n)
		return true;
	sift_key_to_tid(w->tid, &tid);
	if (!table_index_fetch_tuple(s->fetch, &tid, s->snapshot, s->slot, &again, &dead))
		return false;
	for (int i = 0; i < n; i++)
		values[i] = slot_getattr(s->slot, attnos[i], &isnull[i]);
	return true;
}

static void
topn_close(void *src)
{
	TopNSrc    *s = src;

	table_index_fetch_end(s->fetch);
	ExecDropSingleTupleTableSlot(s->slot);
	table_close(s->heap, NoLock);
	MemoryContextDelete(s->cx);
}

/* false: the order cannot answer this run (a clause the heap row cannot decide, a segment that lacks the order, a walk that reads more than the units): the node sorts the rows of the source */
static bool
order_topn_open(EState *estate, const SiftV6TopNSpec *spec, const SiftV6Input *in, const SiftV6Vexpr *quals, List *clauses, SiftV6TopNSource *dst)
{
	const GOrdShape sh = {.nkeys = spec->nkeys,.key = spec->key,.desc = spec->order[0].desc,.nulls_first = spec->order[0].nulls_first,.ties = spec->nkeys > 1,
		.rows = (uint32) Min(spec->rows, SIFT_CORDER_MAX_ROWS + 1),.skip = spec->skip};
	MemoryContext cx = sift_mem_allocset_create(estate->es_query_cxt, "sift v1 topn");
	Relation	index = index_open(spec->indexoid, AccessShareLock);
	Relation	heap = table_open(index->rd_index->indrelid, AccessShareLock);
	TopNSrc    *s = MemoryContextAllocZero(cx, sizeof(TopNSrc));
	List	   *heap_clauses = copyObject(clauses);
	uint64		examined;

	ChangeVarNodes((Node *) heap_clauses, spec->rti, 1, 0);
	if (!gorder_plan(&sh, heap, index, estate->es_snapshot, &s->plan) || !gorder_quals(heap_clauses, heap, index, &s->plan) ||
		!gorder_winners(cx, &s->plan, sh.rows, &s->w, &examined, NULL))
	{
		table_close(heap, NoLock);
		index_close(index, NoLock);
		MemoryContextDelete(cx);
		return false;
	}
	GORD_ANSWERED(true);
	s->cx = cx;
	s->heap = heap;
	s->snapshot = estate->es_snapshot;
	s->fetch = sift_table_index_fetch_begin(heap);
	s->slot = table_slot_create(heap, NULL);
	index_close(index, NoLock);
	*dst = (SiftV6TopNSource) {.ops = {.expand = topn_unused,.frontier_next = topn_unused,.scan = topn_scan},.src = s,.seed = topn_seed,.fetch = topn_fetch,.close = topn_close,
		.skipped = s->w.skipped,.global_order = true};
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
	if (!int_key_type(v->vartype) || get_op_opfamily_strategy(op->opno, lookup_type_cache(v->vartype, TYPECACHE_BTREE_OPFAMILY)->btree_opf) != BTEqualStrategyNumber)
		return -1;
	leaf = sift_v1_att_leaf(lay, v->varattno);
	return leaf == NULL ? -1 : (int) (leaf - lay->leaf);
}

/* The entries the walk of scan_rows reads for the best rows of spec, the clauses passing a share sel of the rows: the entries of the group an equality pins when the segments keep the
 * order by that group, else of the plain order, each confirmed on its heap row; -1 when the order cannot answer (the same shape gorder_rows refuses, or more entries than its budget) */
static double
order_walk_rows(const SiftV6Spec *spec, double sel)
{
	SiftV1Rel	r;
	SiftSrcStats st;
	GOrdShape	sh;
	GOrdPlan	p;
	int			natts,
				group = -1;
	bool		pinned = false,
				planned;
	double		rest,
				walked;

	if (spec->is_table || spec->naggs > 0 || spec->nderive > 0 || spec->ext != NULL || OidIsValid(spec->text_indexoid) || spec->jsonqual != NIL)
		return -1;
	sh = rows_shape(spec);
	r = sift_v1_rel_open(spec->relid, false);
	natts = RelationGetNumberOfAttributes(r.heap);
	planned = gorder_plan(&sh, r.heap, r.rel, NULL, &p);
	foreach_ptr(Node, q, spec->vqual)
		planned &= !beyond_heap_row(q, &natts);
	if (planned)
	{
		sift_v1_reader_of(false)->stats(r.rel, &st);
		group = st.gord_group[p.cur.leaf];
		foreach_ptr(Node, q, spec->indexqual)
			pinned |= group >= 0 && pinned_leaf(sift_v1_reader_of(false)->layout(r.rel), q) == group;
		planned = pinned || st.gord_cover[p.cur.leaf] >= GORD_PLAN_COVER;
	}
	sift_v1_rel_close(&r);
	if (!planned)
		return -1;
	rest = pinned && st.ndistinct[group] > 0 ? Min(sel * st.ndistinct[group], 1.0) : sel;
	walked = sh.rows / Max(rest, 1e-9);
	return walked <= p.cur.budget ? walked : -1;
}

static void
order_scan_rows(const SiftV6Spec *spec, SiftV6Rows *rows, SiftV6Group *totals, struct SiftV6StarRun *star, Relation heap, Relation index, ScanKey keys, int nkeys,
				const struct SiftStoreQuals *quals, Snapshot snap, SiftV6ScanStats *stats, SiftV6ChunkFn next_chunk, void *chunk_arg, SiftRowsKeep *keep)
{
	if (totals == NULL && star == NULL && next_chunk == NULL && spec->nderive == 0 && gorder_rows(spec, rows, heap, index, keys, nkeys, snap, stats, keep))
		return;
	rows_fold(spec, rows, totals, star, heap, index, keys, nkeys, quals, snap, stats, next_chunk, chunk_arg);
}

const SiftOrderOps v1_order_ops = {
	.sorted_by = order_sorted_by,
	.lead_att = order_lead_att,
	.scan_rows = order_scan_rows,
	.rows_end = order_rows_end,
	.rows_serves = SIFT_ROWS_ALL,
	.walk_rows = order_walk_rows,
	.topn_open = order_topn_open
};
