/*
 * col/f1_engine/store_ops_order.c - SiftOrderOps of Format 1 (core/store/ops.h). The files of col/f1_engine/ are the part of the Format 1 store that reads the engine's headers
 * (agg/), which a file of col/f1/ may not include (scripts/check/format-isolation.py); they move into col/f1/ once those headers are format-neutral.
 *
 * A Format 1 source gives the rows of its units as they are stored, so no prefix of attributes is an order of its batches (sorted_by is false and a sorted source is never asked for);
 * the lead key is the attribute its keyed units are cut by. scan_rows keeps the best rows of an ORDER BY .. LIMIT of one relation: from the global order of the first sort column when the
 * index keeps one (gorder_walk.h), whose first rows the heap confirms, else by folding the batches of its source (col/source_fold.h) into the best rows, with the quals the source
 * does not run decided on the decoded batch, the aggregates of the whole set and the chunks of a text match when the statement asks; the winners are the tags (TIDs) of the rows, which
 * the node fetches from the heap in order.
 */
/* check-memory: allow-allocs every array here follows the columns of one scan or the rows of one batch, not the rows of the relation */
#include "postgres.h"

#include "access/genam.h"
#include "access/table.h"
#include "access/tableam.h"
#include "catalog/pg_type_d.h"
#include "executor/executor.h"
#include "utils/lsyscache.h"
#include "utils/memutils.h"
#include "utils/rel.h"

#include "agg/engine.h"
#include "agg/topn/rows.h"
#include "agg/topn/topn.h"
#include "agg/vexpr.h"
#include "col/source_fold.h"
#include "col/f1/gorder/gorder.h"
#include "col/f1/reader.h"
#include "col/f1/runs.h"
#include "col/f1/store_ops.h"
#include "col/f1_engine/gorder_walk.h"
#include "core/compat.h"
#include "core/memtrack.h"
#include "core/sift.h"
#include "table/f1/rel.h"

static bool
order_sorted_by(Oid relid, bool is_table, const int *atts, int n)
{
	return false;
}

static int
order_lead_att(Oid relid, bool is_table)
{
	SiftF1Rel	r;
	const SiftF1ReaderOps *rd;
	int			leaf,
				att;

	if (is_table)
		return 0;
	r = sift_f1_rel_open(relid, false);
	rd = sift_f1_reader_of(false);
	leaf = rd->key_leaf(r.rel);
	att = leaf < 0 ? 0 : rd->layout(r.rel)->leaf[leaf].attno;
	sift_f1_rel_close(&r);
	return att;
}

/* ---- the row Top-N with what the batches of the source are folded for: keys computed from columns, the aggregates of the whole set, a text match ---- */

typedef struct RowsFold
{
	SiftAggRows *rows;
	SiftAggGroup *totals;
	const SiftSrcFold *fold;
} RowsFold;

static void
rows_emit(void *arg, const SiftBatchSel *bs, SiftVec *const *keyvec, SiftVec *const *argvec)
{
	const RowsFold *f = arg;

	sift_agg_rows_update(f->rows, bs, keyvec, sift_srcfold_tags(f->fold));
	if (f->totals != NULL)
		sift_agg_group_update(f->totals, bs, keyvec, argvec);
}

typedef struct RowsOpen
{
	MemoryContext cx;
	Snapshot	snap;
	SiftF1Scan	scan;
} RowsOpen;

static SiftAggSource *
rows_open(void *arg, const SiftAggInput *in, const SiftAggVexpr *quals, const struct SiftAggBq *texts)
{
	const RowsOpen *o = arg;
	SiftF1Scan	scan = o->scan;

	scan.texts = texts;
	return sift_f1_source_open(o->cx, o->snap, in, quals, &scan);
}

/* The units of a row Top-N by one integer column, with no filter, that the heads of their sorted runs answer (col/f1/runs.h): their best rows are offered without the unit being read */
typedef struct HeadSink
{
	SiftF1UnitSink sink;
	SiftAggRows *rows;
	SiftAggScanStats *stats;
	int			leaf;
	bool		desc;
	uint32		want;
} HeadSink;

static bool
head_offer(void *arg, const SiftF1ReaderOps *rd, void *src, const SiftSrcUnit *unit)
{
	HeadSink   *h = arg;
	SiftCHeadEnt e[SIFT_CRUN_HEAD_MAX];
	const bool	isnull = false;

	if (!rd->unit_head(src, unit, h->leaf, h->desc, h->want, e))
		return false;
	for (uint32 i = 0; i < h->want; i++)
		sift_agg_rows_put_raw(h->rows, &e[i].key, NULL, NULL, &isnull, e[i].addr);
	h->stats->run_heads++;
	return true;
}

static bool
sort_desc(const SiftAggTopKItem *item)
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
static const SiftF1UnitSink *
head_sink(MemoryContext cx, const SiftAggSpec *spec, SiftAggRows *rows, Relation host, bool is_table, bool filtered, SiftAggScanStats *stats)
{
	const SiftAggCol *k = &spec->key[spec->topk_item[0].pos];
	const SiftSrcLayout *lay = sift_f1_reader_of(is_table)->layout(host);
	const SiftSrcLeaf *leaf = spec->nkeys == 1 && k->jleaf == 0 && int_key_type(k->typid) ? sift_f1_att_leaf(lay, k->attno) : NULL;
	HeadSink   *h;

	if (filtered || leaf == NULL || spec->nderive > 0 || spec->vqual != NIL || spec->topk == 0 || spec->topk > SIFT_CRUN_HEAD_MAX)
		return NULL;
	h = MemoryContextAllocZero(cx, sizeof(HeadSink));
	*h = (HeadSink) {.sink = {.offer = head_offer,.arg = h},.rows = rows,.stats = stats,.leaf = leaf - lay->leaf,.desc = sort_desc(&spec->topk_item[0]),.want = spec->topk};
	return &h->sink;
}

static void
rows_fold(const SiftAggSpec *spec, SiftAggRows *rows, SiftAggGroup *totals, struct SiftAggStarRun *star, Relation heap, Relation index, ScanKey keys, int nkeys,
		  const struct SiftStoreQuals *quals, Snapshot snap, SiftAggScanStats *stats, SiftAggChunkFn next_chunk, void *chunk_arg)
{
	MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift f1 rows");
	const bool	is_table = index == NULL;
	RowsOpen	o = {.cx = cx,.snap = snap,.scan = is_table ? (SiftF1Scan) {0} : sift_f1_key_scan(index, keys, nkeys, spec->vqual)};
	RowsFold	emit = {.rows = rows,.totals = totals};
	SiftSrcFoldArgs a = {.spec = spec,.stats = stats,.host = is_table ? heap : index,.is_table = is_table,
		.quals = is_table ? quals->clauses : sift_srcfold_scankey_quals(index, keys, nkeys),.estate = is_table ? quals->estate : NULL};
	SiftSrcFold *f;
	const struct SiftTidBridge *bridge;

	if (!is_table)
		sift_f1_star_prunes(index, star, &o.scan);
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
	emit.fold = f = sift_srcfold_new(&a, sift_mem_allocset_create(cx, "sift f1 rows fold"));
	if (totals == NULL && star == NULL && next_chunk == NULL)
		o.scan.cube = head_sink(cx, spec, rows, a.host, is_table, is_table ? quals->clauses != NIL : nkeys > 0, stats);
	if (!is_table && totals == NULL && star == NULL && spec->key[spec->topk_item[0].pos].jleaf == 0)
	{
		o.scan.bound = sift_agg_rows_bound(rows);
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

/* ---- the Top-N over the global order of the first sort column (gorder_walk.h) ---- */

static bool
json_key(const ScanKeyData *k)
{
	return k->sk_strategy == COL_STRAT_JSONB_EXISTS || k->sk_strategy == COL_STRAT_JSONB_TYPE;
}

/* the reader the walks of the source keep from one run of the node to the next */
static SiftF1GOrdKeep *
rows_keep(SiftRowsKeep *keep)
{
	if (keep != NULL && keep->state == NULL)
		keep->state = sift_f1_gord_keep_new(keep->cx);
	return keep != NULL ? keep->state : NULL;
}

static void
order_rows_end(SiftRowsKeep *keep)
{
	sift_f1_gord_keep_end(keep->state);
}

/* the sort of the row Top-N of spec */
static SiftF1GWalkShape
rows_shape(const SiftAggSpec *spec)
{
	const SiftAggTopKItem *item = &spec->topk_item[0];
	return (SiftF1GWalkShape) {.nkeys = spec->nkeys,.key = spec->key,.lead = item->pos,.collid = item->collid,.desc = sort_desc(item),
		.nulls_first = item->nulls_first,.ties = spec->nkeys > 1 || spec->topk_ties,.rows = spec->topk,.skip = spec->skip_rows,.relid = 1};
}

static bool
gorder_rows(const SiftAggSpec *spec, SiftAggRows *rows, Relation heap, Relation index, ScanKey keys, int nkeys, Snapshot snap, SiftAggScanStats *stats, SiftRowsKeep *keep)
{
	MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift f1 gorder");
	SiftF1GWalkShape sh = rows_shape(spec);
	SiftF1GWinners w = {0};
	bool		answered = index != NULL;

	for (int i = 0; i < nkeys && answered; i++)
		answered = !json_key(&keys[i]);
	if (answered)
	{
		MemoryContext old = MemoryContextSwitchTo(cx);

		sh.clauses = list_concat(sift_srcfold_scankey_quals(index, keys, nkeys), list_copy(spec->vqual));
		MemoryContextSwitchTo(old);
		answered = sift_f1_gwalk(cx, &sh, heap, index, snap, rows_keep(keep), &w);
	}
	for (uint32 i = 0; answered && i < w.n; i++)
		sift_agg_rows_put(rows, w.val + (size_t) i * w.nkeys, w.nul + (size_t) i * w.nkeys, w.tid[i]);
	stats->batches += answered;
	stats->rows += w.examined;
	stats->global_order_reads += answered;
	stats->global_order_fetches += answered ? w.fetched : 0;
	stats->rows_skipped = answered ? w.skipped : 0;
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
	int			nkeys;
	Oid			typid[SIFT_TOURN_MAX_KEYS];
	AttrNumber	att[SIFT_TOURN_MAX_KEYS];	/* the attribute of the heap of each sort key */
	SiftF1GWinners w;
	uint64		fetched;		/* the heap rows the walk and the fetch of the winners read */
	IndexFetchTableData *fetch;
	TupleTableSlot *slot;
} TopNSrc;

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

/* the integer sort key of the heap attribute att (-1: none): its value is the winner's key, which the walk confirmed */
static int
sort_col(const TopNSrc *s, AttrNumber att)
{
	for (int j = 0; j < s->nkeys; j++)
		if (s->att[j] == att && s->typid[j] != TEXTOID)
			return j;
	return -1;
}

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
			row.key[j] = s->w.nul[at] ? 0 : key_of(s->typid[j], s->w.val[at]);
		}
		sift_tourn_offer(t, &row);
	}
}

static void
topn_unused(void *src, SiftTournament *t, const SiftTopNSchedTok *tok)
{
	SIFT_INVARIANT(false, "the Top-N source of a Format 1 index has one unit, which is read");
}

/* the columns of a winner: the sort keys from its keys alone, any other from the heap row */
static bool
topn_fetch(void *src, const SiftTopNWinRow *w, const AttrNumber *attnos, int n, Datum *values, bool *isnull)
{
	TopNSrc    *s = src;
	ItemPointerData tid;
	bool		again = false,
				dead;
	int			keyed = 0;

	for (int j; keyed < n && (j = sort_col(s, attnos[keyed])) >= 0; keyed++)
	{
		isnull[keyed] = (w->nulls >> j) & 1;
		values[keyed] = isnull[keyed] ? (Datum) 0 : key_datum(s->typid[j], w->key[j]);
	}
	if (keyed == n)
		return true;
	sift_key_to_tid(w->tid, &tid);
	if (!table_index_fetch_tuple(s->fetch, &tid, s->snapshot, s->slot, &again, &dead))
		return false;
	s->fetched++;
	for (int i = 0; i < n; i++)
		values[i] = slot_getattr(s->slot, attnos[i], &isnull[i]);
	return true;
}

static uint64
topn_fetches(void *src)
{
	return ((const TopNSrc *) src)->fetched;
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

/* false: the order cannot answer this run (a condition the heap rows cannot decide, a segment that lacks the order, a walk that reads more than the units): the node sorts the rows of the source */
static bool
order_topn_open(EState *estate, const SiftAggTopNSpec *spec, const SiftAggInput *in, const SiftAggVexpr *quals, List *clauses, SiftAggTopNSource *dst)
{
	const SiftF1GWalkShape sh = {.nkeys = spec->nkeys,.key = spec->key,.collid = spec->collation[0],.desc = spec->order[0].desc,.nulls_first = spec->order[0].nulls_first,
		.ties = spec->nkeys > 1 || spec->with_ties,.rows = Min(spec->rows, SIFT_CORDER_MAX_ROWS + 1),.skip = spec->skip,.clauses = clauses,.relid = spec->rti};
	MemoryContext cx = sift_mem_allocset_create(estate->es_query_cxt, "sift f1 topn");
	Relation	index = index_open(spec->indexoid, AccessShareLock);
	Relation	heap = table_open(index->rd_index->indrelid, AccessShareLock);
	TopNSrc    *s = MemoryContextAllocZero(cx, sizeof(TopNSrc));

	if (!sift_f1_gwalk(cx, &sh, heap, index, estate->es_snapshot, NULL, &s->w))
	{
		table_close(heap, NoLock);
		index_close(index, NoLock);
		MemoryContextDelete(cx);
		return false;
	}
	GORD_ANSWERED(true);
	s->nkeys = spec->nkeys;
	for (int j = 0; j < spec->nkeys; j++)
	{
		s->typid[j] = spec->key[j].typid;
		s->att[j] = index->rd_index->indkey.values[spec->key[j].attno - 1];
	}
	s->cx = cx;
	s->heap = heap;
	s->snapshot = estate->es_snapshot;
	s->fetched = s->w.fetched;
	s->fetch = sift_table_index_fetch_begin(heap);
	s->slot = table_slot_create(heap, NULL);
	index_close(index, NoLock);
	*dst = (SiftAggTopNSource) {.ops = {.expand = topn_unused,.frontier_next = topn_unused,.scan = topn_scan},.src = s,.seed = topn_seed,.fetch = topn_fetch,.close = topn_close,
		.fetches = topn_fetches,.skipped = s->w.skipped,.global_order = true};
	return true;
}

static double
order_walk_rows(const SiftAggSpec *spec, double sel)
{
	SiftF1Rel	r;
	SiftF1GWalkShape sh;
	double		walked;

	if (spec->is_table || (spec->rows_unbounded && spec->vqual != NIL) || spec->naggs > 0 || spec->nderive > 0 || spec->ext != NULL || OidIsValid(spec->text_indexoid) || spec->jsonqual != NIL)
		return -1;
	sh = rows_shape(spec);
	sh.clauses = spec->vqual;
	r = sift_f1_rel_open(spec->relid, false);
	walked = sift_f1_gwalk_rows(&sh, r.heap, r.rel, spec->indexqual, sel);
	sift_f1_rel_close(&r);
	return walked;
}

static void
order_scan_rows(const SiftAggSpec *spec, SiftAggRows *rows, SiftAggGroup *totals, struct SiftAggStarRun *star, Relation heap, Relation index, ScanKey keys, int nkeys,
				const struct SiftStoreQuals *quals, Snapshot snap, const struct SiftScopeRouter *router, SiftAggScanStats *stats, SiftAggChunkFn next_chunk, void *chunk_arg, SiftRowsKeep *keep)
{
	if (totals == NULL && star == NULL && next_chunk == NULL && spec->nderive == 0 && !(spec->rows_unbounded && spec->vqual != NIL) && gorder_rows(spec, rows, heap, index, keys, nkeys, snap, stats, keep))
		return;
	rows_fold(spec, rows, totals, star, heap, index, keys, nkeys, quals, snap, stats, next_chunk, chunk_arg);
}

const SiftOrderOps f1_order_ops = {
	.sorted_by = order_sorted_by,
	.lead_att = order_lead_att,
	.scan_rows = order_scan_rows,
	.rows_end = order_rows_end,
	.rows_serves = SIFT_ROWS_ALL,
	.walk_rows = order_walk_rows,
	.topn_open = order_topn_open
};
