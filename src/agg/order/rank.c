/*
 * agg/order/rank.c - Sift Sort: a Sort of many rows whose keys have few distinct values, sorted by the ranks of the values
 *
 * The tail of an analytics statement (a window over the groups of two scans, an ORDER BY of a join of them) sorts tens of thousands of rows by keys that are a handful of
 * distinct values each: the text of a category, the id of an entity, a month, a flag. The Sort of PostgreSQL calls the comparator of every key for every compare, n log n times.
 * This node reads the rows of the child, gives each distinct value of a key (found by its bytes) an id, sorts the distinct values once with the comparator of the key (the sort
 * operator, collation and nulls order the Sort would have used), and sorts the rows by the packed ranks with a radix sort: integer work per row, whatever the types. The rows and
 * their order are the Sort's; rows that tie come in the order they were read.
 *
 * A node that finds its input too small, its keys too varied or its rows more than work_mem hands what it read to a tuplesort (the Sort's own) and goes on with that. The plan
 * puts the node where a Sort was (agg/order/rank_plan.c).
 */
/* check-memory: allow-allocs a rank sort takes at most RANK_MAX_ROWS rows (40 million) and its bytes up to work_mem, then hands over to a tuplesort */
#include "postgres.h"

#include "common/hashfn.h"
#include "executor/executor.h"
#include "miscadmin.h"
#include "nodes/extensible.h"
#include "nodes/nodeFuncs.h"
#include "parser/parsetree.h"
#include "port/pg_bitutils.h"
#include "utils/lsyscache.h"
#include "utils/memutils.h"
#include "utils/ruleutils.h"
#include "utils/sortsupport.h"
#include "utils/tuplesort.h"

#include "agg/order/order.h"
#include "agg/rescan.h"
#include "core/cmp.h"
#include "core/host.h"
#include "core/memtrack.h"

/* a key with more than a fourth of the rows distinct, seen after this many rows or at the end, is not a key to rank */
#define RANK_SAMPLE 4096
/* ... and one that has read this many rows hands them to the tuplesort: the ranks are kept in memory */
#define RANK_MAX_ROWS 40000000
/* the rows come out in an order that is not the order in memory: the next ones are fetched ahead */
#define RANK_AHEAD 8

typedef struct RankKey
{
	AttrNumber	att;
	Oid			sortop;
	Oid			collation;
	bool		nulls_first;
	int16		typlen;
	bool		byval;
	SortSupportData ssup;
	uint32	   *slot;			/* open addressing: id + 1 of the value, 0 free */
	uint32		mask;
	Datum	   *val;			/* by id - 1 */
	uint32	   *hash;
	uint32		nd;
	uint32		cap;
} RankKey;

typedef struct RankExec
{
	CustomScanState css;
	int			nkeys;
	RankKey    *key;
	MemoryContext pcxt;			/* what lives as long as the node */
	MemoryContext cxt;			/* the rows and their keys of one pass */
	MemoryContext rowcxt;		/* one row */
	MinimalTuple *tup;
	uint32	   *ids;			/* nkeys ids a row */
	uint64		nrows;
	uint64		cap;
	Size		bytes;
	Size		key_bytes;
	uint32	   *perm;
	bool		done;			/* the rows are sorted */
	Tuplesortstate *ts;			/* the tuplesort they went to */
	const char *why;			/* ... and why */
	bool		random;			/* backward, mark and restore: the plan needs a sort that can */
	uint64		current;
	bool		eof;
	uint64		mark;
	bool		mark_eof;
	Size		mem;
} RankExec;

/* a distinct value of a key and its id */
typedef struct IdVal
{
	uint32		id;
	Datum		val;
} IdVal;

/* the ranks of a row packed into one integer, the first key in the high bits */
typedef struct PackedRow
{
	uint64		key;
	uint32		row;
} PackedRow;

#define PACKED_LESS(x, y) ((x)->key != (y)->key ? (x)->key < (y)->key : (x)->row < (y)->row)
SIFT_DEFINE_SORT(packed_cmp, PackedRow, PACKED_LESS)

static void *
packed_copy(size_t bytes)
{
	return bytes <= MaxAllocSize ? palloc_extended(bytes, MCXT_ALLOC_NO_OOM) : NULL;
}

/* the rows come in the order of their number, which the radix sort keeps among equal keys; the unsigned key is moved to the signed order the sort works in */
#define PACKED_KEY(x) ((int64) ((x)->key ^ UINT64CONST(0x8000000000000000)))
#define PACKED_ZERO(x) ((int64) 0)
#define PACKED_ROW(x) ((x)->row)
SIFT_DEFINE_RADIX_SORT(packed_sort, PackedRow, PACKED_KEY, PACKED_ZERO, PACKED_ROW, packed_copy, pfree, packed_cmp)

typedef struct RankTuples
{
	int			nord;
	const uint32 *rank;			/* per row, nord ranks */
} RankTuples;

static int
tuple_cmp(const void *a, const void *b, void *arg)
{
	const RankTuples *t = arg;
	const uint32 x = *(const uint32 *) a,
				y = *(const uint32 *) b;
	const uint32 *rx = t->rank + (Size) x * t->nord,
			   *ry = t->rank + (Size) y * t->nord;

	for (int o = 0; o < t->nord; o++)
		if (rx[o] != ry[o])
			return rx[o] < ry[o] ? -1 : 1;
	return x < y ? -1 : x > y;
}

/* the order of n rows by their ranks (nord of them each, row by row in tup), rows that tie in the order they came in: a radix sort of the packed ranks when they fit 64 bits, else a sort by tuple */
static uint32 *
rank_perm(const uint32 *tup, uint32 n, int nord)
{
	const RankTuples t = {nord, tup};
	uint32	   *perm = palloc(n * sizeof(uint32));
	uint32	   *top = palloc0(nord * sizeof(uint32));
	int			bits = 0;

	for (uint32 i = 0; i < n; i++)
	{
		CHECK_FOR_INTERRUPTS();
		for (int o = 0; o < nord; o++)
			top[o] = Max(top[o], tup[(Size) i * nord + o]);
	}
	for (int o = 0; o < nord; o++)
		bits += pg_leftmost_one_pos32(top[o] | 1) + 1;
	if (bits <= 64)
	{
		PackedRow  *pk = palloc(n * sizeof(PackedRow));

		for (uint32 i = 0; i < n; i++)
		{
			uint64		k = 0;

			CHECK_FOR_INTERRUPTS();
			for (int o = 0; o < nord; o++)
				k = (k << (pg_leftmost_one_pos32(top[o] | 1) + 1)) | tup[(Size) i * nord + o];
			pk[i] = (PackedRow) {k, i};
		}
		packed_sort(pk, n);
		for (uint32 i = 0; i < n; i++)
			perm[i] = pk[i].row;
		pfree(pk);
	}
	else
	{
		for (uint32 i = 0; i < n; i++)
			perm[i] = i;
		qsort_arg(perm, n, sizeof(uint32), tuple_cmp, (void *) &t);
	}
	pfree(top);
	return perm;
}

/* ---- the keys: the distinct values of a column by their bytes ---- */

static void
rank_key_init(RankExec *ex, RankKey *k, TupleDesc desc, AttrNumber att, Oid sortop, Oid collation, bool nulls_first)
{
	k->att = att;
	k->sortop = sortop;
	k->collation = collation;
	k->nulls_first = nulls_first;
	get_typlenbyval(TupleDescAttr(desc, att - 1)->atttypid, &k->typlen, &k->byval);
	k->ssup.ssup_cxt = ex->pcxt;
	k->ssup.ssup_collation = collation;
	k->ssup.ssup_nulls_first = nulls_first;
	PrepareSortSupportFromOrderingOp(sortop, &k->ssup);
}

static void
rank_key_reset(RankKey *k)
{
	k->slot = NULL;
	k->val = NULL;
	k->hash = NULL;
	k->nd = 0;
	k->cap = 0;
	k->mask = 0;
}

static inline Datum
rank_mask(const RankKey *k, Datum d)
{
	switch (k->typlen)
	{
		case 1:
			return (Datum) (uint8) d;
		case 2:
			return (Datum) (uint16) d;
		case 4:
			return (Datum) (uint32) d;
		default:
			return d;
	}
}

static bool
rank_same(const RankKey *k, Datum a, Datum b)
{
	Size		la;

	if (k->byval)
		return a == b;
	if (k->typlen != -1)
		return memcmp(DatumGetPointer(a), DatumGetPointer(b), k->typlen) == 0;
	la = VARSIZE_ANY_EXHDR(DatumGetPointer(a));
	return la == VARSIZE_ANY_EXHDR(DatumGetPointer(b)) && memcmp(VARDATA_ANY(DatumGetPointer(a)), VARDATA_ANY(DatumGetPointer(b)), la) == 0;
}

static uint32
rank_hash(const RankKey *k, Datum d)
{
	if (k->byval)
		return hash_bytes_uint32((uint32) d ^ (uint32) (d >> 32));
	if (k->typlen == -1)
		return hash_bytes((const unsigned char *) VARDATA_ANY(DatumGetPointer(d)), (int) VARSIZE_ANY_EXHDR(DatumGetPointer(d)));
	return hash_bytes((const unsigned char *) DatumGetPointer(d), k->typlen);
}

static void
rank_key_grow(RankExec *ex, RankKey *k)
{
	const uint32 ncap = k->cap ? k->cap * 2 : 64;
	const uint32 nmask = ncap * 2 - 1;
	MemoryContext old = MemoryContextSwitchTo(ex->cxt);
	uint32	   *nslot = palloc0((Size) (nmask + 1) * sizeof(uint32));

	SIFT_REGROW(k->val, ncap * sizeof(Datum));
	SIFT_REGROW(k->hash, ncap * sizeof(uint32));
	for (uint32 i = 0; i < k->nd; i++)
	{
		uint32		at = k->hash[i] & nmask;

		while (nslot[at] != 0)
			at = (at + 1) & nmask;
		nslot[at] = i + 1;
	}
	if (k->slot)
		pfree(k->slot);
	k->slot = nslot;
	k->mask = nmask;
	ex->key_bytes += (Size) (ncap - k->cap) * (sizeof(Datum) + 3 * sizeof(uint32));
	k->cap = ncap;
	MemoryContextSwitchTo(old);
}

/* the id (from 1) of a value; a value met for the first time is kept */
static uint32
rank_intern(RankExec *ex, RankKey *k, Datum d)
{
	uint32		h,
				at;

	if (k->byval)
		d = rank_mask(k, d);
	else if (k->typlen == -1 && VARATT_IS_EXTENDED(DatumGetPointer(d)))
		d = PointerGetDatum(pg_detoast_datum_packed((struct varlena *) DatumGetPointer(d)));
	h = rank_hash(k, d);
	if (k->nd * 2 >= k->cap)
		rank_key_grow(ex, k);
	for (at = h & k->mask; k->slot[at] != 0; at = (at + 1) & k->mask)
	{
		const uint32 i = k->slot[at] - 1;

		if (k->hash[i] == h && rank_same(k, k->val[i], d))
			return i + 1;
	}
	if (!k->byval)
	{
		const Size	len = k->typlen == -1 ? VARSIZE_ANY(DatumGetPointer(d)) : (Size) k->typlen;
		void	   *copy = MemoryContextAlloc(ex->cxt, len);

		memcpy(copy, DatumGetPointer(d), len);
		d = PointerGetDatum(copy);
		ex->key_bytes += MAXALIGN(len);
	}
	k->val[k->nd] = d;
	k->hash[k->nd] = h;
	k->slot[at] = ++k->nd;
	return k->nd;
}

static int
idval_cmp(const void *a, const void *b, void *arg)
{
	return ApplySortComparator(((const IdVal *) a)->val, false, ((const IdVal *) b)->val, false, (SortSupport) arg);
}

/* the rank of each id: the distinct values sorted by the comparator of the key, values it calls equal one rank, NULL before them or after */
static uint32 *
rank_of(RankKey *k)
{
	IdVal	   *vals = palloc((Size) k->nd * sizeof(IdVal) + sizeof(IdVal));
	uint32	   *rank = palloc0(((Size) k->nd + 1) * sizeof(uint32));
	uint32		r = 0;

	for (uint32 i = 0; i < k->nd; i++)
		vals[i] = (IdVal) {i + 1, k->val[i]};
	qsort_arg(vals, k->nd, sizeof(IdVal), idval_cmp, &k->ssup);
	for (uint32 i = 0; i < k->nd; i++)
	{
		if (i == 0 || ApplySortComparator(vals[i - 1].val, false, vals[i].val, false, &k->ssup) != 0)
			r++;
		rank[vals[i].id] = r;
	}
	rank[0] = k->nulls_first ? 0 : r + 1;
	pfree(vals);
	return rank;
}

/* ---- the rows ---- */

static void
rank_free(RankExec *ex)
{
	MemoryContextReset(ex->cxt);
	ex->tup = NULL;
	ex->ids = NULL;
	ex->perm = NULL;
	ex->nrows = 0;
	ex->cap = 0;
	ex->bytes = 0;
	ex->key_bytes = 0;
	for (int i = 0; i < ex->nkeys; i++)
		rank_key_reset(&ex->key[i]);
}

static void
rank_to_tuplesort(RankExec *ex, const char *why)
{
	TupleTableSlot *slot = ex->css.ss.ss_ScanTupleSlot;
	AttrNumber *att = MemoryContextAlloc(ex->cxt, ex->nkeys * sizeof(AttrNumber));
	Oid		   *op = MemoryContextAlloc(ex->cxt, ex->nkeys * sizeof(Oid));
	Oid		   *coll = MemoryContextAlloc(ex->cxt, ex->nkeys * sizeof(Oid));
	bool	   *nf = MemoryContextAlloc(ex->cxt, ex->nkeys * sizeof(bool));
	MemoryContext old = MemoryContextSwitchTo(ex->pcxt);

	for (int i = 0; i < ex->nkeys; i++)
	{
		att[i] = ex->key[i].att;
		op[i] = ex->key[i].sortop;
		coll[i] = ex->key[i].collation;
		nf[i] = ex->key[i].nulls_first;
	}
	ex->ts = tuplesort_begin_heap(slot->tts_tupleDescriptor, ex->nkeys, att, op, coll, nf, work_mem, NULL, ex->random ? TUPLESORT_RANDOMACCESS : TUPLESORT_NONE);
	MemoryContextSwitchTo(old);
	ex->why = why;
	for (uint64 i = 0; i < ex->nrows; i++)
	{
		ExecStoreMinimalTuple(ex->tup[i], slot, false);
		tuplesort_puttupleslot(ex->ts, slot);
	}
	ExecClearTuple(slot);
	rank_free(ex);
}

static bool
rank_varied(const RankExec *ex)
{
	for (int i = 0; i < ex->nkeys; i++)
		if ((uint64) ex->key[i].nd * 4 > ex->nrows)
			return true;
	return false;
}

/* one row of the child kept with the ids of its keys */
static void
rank_put(RankExec *ex, TupleTableSlot *in, uint64 max_rows)
{
	MemoryContext old = MemoryContextSwitchTo(ex->cxt);

	if (ex->nrows == ex->cap)
	{
		const uint64 ncap = Min(max_rows, ex->cap ? ex->cap * 2 : 1024);

		SIFT_REGROW(ex->tup, ncap * sizeof(MinimalTuple));
		SIFT_REGROW(ex->ids, ncap * ex->nkeys * sizeof(uint32));
		ex->cap = ncap;
	}
	ex->tup[ex->nrows] = ExecCopySlotMinimalTuple(in);
	ex->bytes += MAXALIGN(ex->tup[ex->nrows]->t_len) + sizeof(MinimalTuple) + ex->nkeys * (3 * sizeof(uint32));
	MemoryContextSwitchTo(ex->rowcxt);
	for (int i = 0; i < ex->nkeys; i++)
	{
		RankKey    *k = &ex->key[i];

		ex->ids[ex->nrows * ex->nkeys + i] = in->tts_isnull[k->att - 1] ? 0 : rank_intern(ex, k, in->tts_values[k->att - 1]);
	}
	ex->nrows++;
	MemoryContextSwitchTo(old);
	MemoryContextReset(ex->rowcxt);
}

/* the rows by the ranks of their keys */
static void
rank_sort(RankExec *ex)
{
	MemoryContext old = MemoryContextSwitchTo(ex->cxt);
	uint32	   *tup = palloc((Size) ex->nrows * ex->nkeys * sizeof(uint32));

	for (int i = 0; i < ex->nkeys; i++)
	{
		uint32	   *rank = rank_of(&ex->key[i]);

		for (uint64 r = 0; r < ex->nrows; r++)
		{
			CHECK_FOR_INTERRUPTS();
			tup[r * ex->nkeys + i] = rank[ex->ids[r * ex->nkeys + i]];
		}
		pfree(rank);
	}
	ex->perm = rank_perm(tup, (uint32) ex->nrows, ex->nkeys);
	pfree(tup);
	pfree(ex->ids);
	ex->ids = NULL;
	MemoryContextSwitchTo(old);
	ex->mem = ex->bytes + ex->key_bytes + ex->nrows * sizeof(uint32);
	ex->current = 0;
	ex->eof = false;
}

/* read the child, sort what it gave */
static void
rank_fill(RankExec *ex)
{
	PlanState  *child = linitial(ex->css.custom_ps);
	const Size row_width = Max(Max(sizeof(PackedRow), sizeof(IdVal)), (Size) ex->nkeys * sizeof(uint32));
	const uint64 max_rows = Min(RANK_MAX_ROWS, MaxAllocSize / row_width - 1);
	uint64		sample = RANK_SAMPLE;
	int			maxatt = 0;

	for (int i = 0; i < ex->nkeys; i++)
		maxatt = Max(maxatt, ex->key[i].att);
	for (;;)
	{
		TupleTableSlot *in = ExecProcNode(child);

		if (TupIsNull(in))
			break;
		CHECK_FOR_INTERRUPTS();
		if (ex->ts)
		{
			tuplesort_puttupleslot(ex->ts, in);
			continue;
		}
		slot_getsomeattrs(in, maxatt);
		rank_put(ex, in, max_rows);
		if (ex->bytes + ex->key_bytes > (Size) work_mem * 1024L || ex->nrows >= max_rows)
			rank_to_tuplesort(ex, "memory");
		else if (ex->nrows == sample)
		{
			if (rank_varied(ex))
				rank_to_tuplesort(ex, "distinct values");
			sample *= 2;
		}
	}
	if (ex->ts == NULL && ex->nrows < SIFT_RANK_MIN_ROWS)
		rank_to_tuplesort(ex, "rows");
	else if (ex->ts == NULL && rank_varied(ex))
		rank_to_tuplesort(ex, "distinct values");
	if (ex->ts)
		tuplesort_performsort(ex->ts);
	else
		rank_sort(ex);
	ex->done = true;
}

static TupleTableSlot *
rank_exec(CustomScanState *node)
{
	RankExec   *ex = (RankExec *) node;
	TupleTableSlot *slot = node->ss.ss_ScanTupleSlot;
	const bool	forward = ScanDirectionIsForward(node->ss.ps.state->es_direction);

	if (!ex->done)
		rank_fill(ex);
	if (ex->ts)
	{
		(void) tuplesort_gettupleslot(ex->ts, forward, false, slot, NULL);
		return slot;
	}
	ExecClearTuple(slot);
	/* what tuplesort does at the ends: backward after the last row gives the last, else the one before the last given */
	if (forward)
	{
		if (ex->current >= ex->nrows)
		{
			ex->eof = true;
			return slot;
		}
		if (ex->current + RANK_AHEAD < ex->nrows)
			__builtin_prefetch(ex->tup[ex->perm[ex->current + RANK_AHEAD]]);
		ExecStoreMinimalTuple(ex->tup[ex->perm[ex->current++]], slot, false);
		return slot;
	}
	if (ex->current == 0)
		return slot;
	if (ex->eof)
		ex->eof = false;
	else if (--ex->current == 0)
		return slot;
	ExecStoreMinimalTuple(ex->tup[ex->perm[ex->current - 1]], slot, false);
	return slot;
}

static void
rank_begin(CustomScanState *node, EState *estate, int eflags)
{
	RankExec   *ex = (RankExec *) node;
	CustomScan *cs = (CustomScan *) node->ss.ps.plan;
	TupleDesc	desc = node->ss.ss_ScanTupleSlot->tts_tupleDescriptor;
	List	   *att = linitial(cs->custom_private),
			   *op = lsecond(cs->custom_private),
			   *coll = lthird(cs->custom_private),
			   *nf = lfourth(cs->custom_private);

	ex->pcxt = CurrentMemoryContext;
	/* MEM[MEM-AGG-25]: the rows of a rank sort and the distinct values of its keys, up to work_mem (then a tuplesort takes them) */
	ex->cxt = sift_mem_allocset_create(ex->pcxt, "sift rank sort");
	ex->rowcxt = AllocSetContextCreate(ex->pcxt, "sift rank sort row", ALLOCSET_SMALL_SIZES);
	ex->nkeys = list_length(att);
	ex->key = palloc0(ex->nkeys * sizeof(RankKey));
	ex->random = (eflags & (EXEC_FLAG_REWIND | EXEC_FLAG_BACKWARD | EXEC_FLAG_MARK)) != 0;
	/* the child is read once, forward, whatever the parent asks of the node */
	foreach_ptr(Plan, plan, cs->custom_plans)
		node->custom_ps = lappend(node->custom_ps, ExecInitNode(plan, estate, eflags & ~(EXEC_FLAG_REWIND | EXEC_FLAG_BACKWARD | EXEC_FLAG_MARK)));
	for (int i = 0; i < ex->nkeys; i++)
		rank_key_init(ex, &ex->key[i], desc, (AttrNumber) list_nth_int(att, i), list_nth_oid(op, i), list_nth_oid(coll, i), list_nth_int(nf, i) != 0);
}

static void
rank_end(CustomScanState *node)
{
	RankExec   *ex = (RankExec *) node;

	if (ex->ts)
		tuplesort_end(ex->ts);
	foreach_ptr(PlanState, child, node->custom_ps)
		ExecEndNode(child);
	MemoryContextDelete(ex->cxt);
	MemoryContextDelete(ex->rowcxt);
}

static void
rank_rescan(CustomScanState *node)
{
	RankExec   *ex = (RankExec *) node;
	PlanState  *child = linitial(node->custom_ps);

	/* the slot may hold a row of the sort, which ends below */
	ExecClearTuple(node->ss.ss_ScanTupleSlot);
	/* the same rows, again: only a sort that can go back to the start can, and only when the child's rows are the same */
	if (ex->done && ex->random && child->chgParam == NULL && !bms_overlap(node->ss.ps.chgParam, child->plan->allParam))
	{
		if (ex->ts)
			tuplesort_rescan(ex->ts);
		ex->current = 0;
		ex->eof = false;
		return;
	}
	if (ex->ts)
		tuplesort_end(ex->ts);
	ex->ts = NULL;
	rank_free(ex);
	ex->done = false;
	ex->why = NULL;
	ex->mem = 0;
	sift_agg_rescan_propagate(node);
}

static void
rank_mark(CustomScanState *node)
{
	RankExec   *ex = (RankExec *) node;

	if (ex->ts)
		tuplesort_markpos(ex->ts);
	ex->mark = ex->current;
	ex->mark_eof = ex->eof;
}

static void
rank_restore(CustomScanState *node)
{
	RankExec   *ex = (RankExec *) node;

	if (ex->ts)
		tuplesort_restorepos(ex->ts);
	ex->current = ex->mark;
	ex->eof = ex->mark_eof;
}

static void
rank_explain(CustomScanState *node, List *ancestors, ExplainState *es)
{
	RankExec   *ex = (RankExec *) node;
	CustomScan *cs = (CustomScan *) node->ss.ps.plan;
	Plan	   *child = linitial(cs->custom_plans);
	List	   *att = linitial(cs->custom_private),
			   *coll = lthird(cs->custom_private),
			   *nf = lfourth(cs->custom_private);
	List	   *context = set_deparse_context_plan(es->deparse_cxt, child, lcons(cs, ancestors));
	const bool	useprefix = list_length(es->rtable) > 1 || es->verbose;
	List	   *keys = NIL;
	StringInfoData buf;

	for (int i = 0; i < list_length(att); i++)
	{
		const TargetEntry *tle = get_tle_by_resno(child->targetlist, list_nth_int(att, i));

		initStringInfo(&buf);
		appendStringInfoString(&buf, deparse_expression((Node *) tle->expr, context, useprefix, true));
		if (OidIsValid(list_nth_oid(coll, i)) && list_nth_oid(coll, i) != exprCollation((Node *) tle->expr))
			appendStringInfo(&buf, " COLLATE %s", generate_collation_name(list_nth_oid(coll, i)));
		if (ex->key[i].ssup.ssup_reverse)
			appendStringInfoString(&buf, " DESC");
		if ((list_nth_int(nf, i) != 0) != ex->key[i].ssup.ssup_reverse)
			appendStringInfoString(&buf, list_nth_int(nf, i) != 0 ? " NULLS FIRST" : " NULLS LAST");
		keys = lappend(keys, buf.data);
	}
	ExplainPropertyList("Sort Key", keys, es);
	if (!es->analyze || !ex->done)
		return;
	if (ex->ts)
	{
		ExplainPropertyText("Sort Method", "PostgreSQL sort", es);
		ExplainPropertyText("Sort Fallback", ex->why, es);
		return;
	}
	ExplainPropertyText("Sort Method", "Value ranks", es);
	if (es->format == EXPLAIN_FORMAT_TEXT)
	{
		initStringInfo(&buf);
		for (int i = 0; i < ex->nkeys; i++)
			appendStringInfo(&buf, "%s%u", i ? ", " : "", ex->key[i].nd);
		ExplainPropertyText("Distinct Values Per Sort Key", buf.data, es);
	}
	else
	{
		ExplainOpenGroup("Distinct Values Per Sort Key", "Distinct Values Per Sort Key", true, es);
		for (int i = 0; i < ex->nkeys; i++)
			ExplainPropertyUInteger(psprintf("Key %d", i + 1), NULL, ex->key[i].nd, es);
		ExplainCloseGroup("Distinct Values Per Sort Key", "Distinct Values Per Sort Key", true, es);
	}
	ExplainPropertyInteger("Sort Memory", "kB", (int64) ((ex->mem + 1023) / 1024), es);
}

static const CustomExecMethods rank_exec_methods = {
	.CustomName = "Sift Sort",
	.BeginCustomScan = rank_begin,
	.ExecCustomScan = rank_exec,
	.EndCustomScan = rank_end,
	.ReScanCustomScan = rank_rescan,
	.MarkPosCustomScan = rank_mark,
	.RestrPosCustomScan = rank_restore,
	.ExplainCustomScan = rank_explain,
};

static Node *
rank_create_state(CustomScan *cscan)
{
	RankExec   *ex = (RankExec *) newNode(sizeof(RankExec), T_CustomScanState);

	ex->css.methods = &rank_exec_methods;
	ex->css.flags = cscan->flags;
	ex->css.slotOps = &TTSOpsMinimalTuple;
	return (Node *) ex;
}

const CustomScanMethods sift_agg_rank_plan_methods = {"Sift Sort", rank_create_state};
