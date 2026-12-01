/*
 * col/f2/build/build.c - CREATE INDEX writes cold parts. Large keyed builds sort across the heap before writing key ranges.
 */
#include "postgres.h"
#include "col/granule/granule.h"

#include "access/htup_details.h"
#include "access/tableam.h"
#include "access/xact.h"
#include "catalog/index.h"
#include "catalog/pg_operator_d.h"
#include "catalog/pg_type_d.h"
#include "datatype/timestamp.h"
#include "executor/tuptable.h"
#include "storage/fd.h"
#include "utils/timestamp.h"
#include "miscadmin.h"
#include "utils/snapmgr.h"

#include "col/f2/f2.h"
#include "col/pg.h"
#include "col/f2/agg/colstat.h"
#include "col/f2/build/par.h"
#include "col/f2/col_delta/idx.h"
#include "col/f2/connect.h"
#include "col/f2/compact/compact.h"
#include "col/f2/del/delete.h"
#include "col/f2/scope/scope.h"
#include "col/f2/store/store.h"
#include "col/f2/tier/host.h"
#include "col/f2/uniq/parts.h"
#include "col/f2/uniq/slab.h"
#include "col/f2/uniq/unique.h"
#include "col/f2/l0/stage.h"
#include "col/f2/cache.h"
#include "col/f2/gbuf/gbuf.h"
#include "col/scope/scope.h"
#include "core/compat.h"
#include "core/f2/fsm/fsm.h"
#include "core/f2/gate.h"
#include "core/f2/manifest/manifest.h"
#include "core/f2/progress.h"
#include "core/memtrack.h"
#include "core/page_io.h"
#include "core/shm/manifest.h"
#include "core/visibility/visibility.h"

/* The rows of a build are cold, immutable data: each run is written as the part a compaction of the level below would write, so the cold codecs (zstd, part dictionaries) apply at once */
#define SIFT_BUILD_LEVEL	SIFT_MAX_PART_LEVEL
#define SIFT_BUILD_TIER		SIFT_TIER_COLD_L2
#define SIFT_BUILD_MAX_PARTS 1024
#define SIFT_BUILD_SAMPLE_ROWS 8192
#define SIFT_BUILD_SAMPLE_RANGES 32

enum
{
	BUILD_KEY,
	BUILD_TID,
	BUILD_XMIN,
	BUILD_CMIN,
	BUILD_XMAX,
	BUILD_CMAX,
	BUILD_VALUES
};

typedef struct BuildKey
{
	uint8		bytes[SIFT_BOUND_BYTES];
} BuildKey;

struct SiftF2Build
{
	Relation	heap;
	Relation	index;
	SiftF2Rel  *f;
	SiftRowBuf *rb;
	SiftCell   *cells;
	SiftCell  **elem;
	MemoryContext cx;
	MemoryContext runcx;		/* what writing one run allocates: the part, its sections and the commit; reset after each run */
	MemoryContext rowcxt;
	TupleTableSlot *slot;
	SiftPendDelRec *ended;		/* the rows of the run the heap has deleted but a snapshot may still see: deleted in the part once it is committed */
	int			nended;
	int			capended;
	SiftPartDesc written[SIFT_PARTLIST_CAP];	/* the parts of the runs not yet in the manifest: one commit takes a page of them */
	int			nwritten;
	uint64		budget;
	uint64		rows;
	SiftF2RowTicker tick;
	int			nparticipants;
	SiftF2UniqueBuild *unique;	/* the rows of a unique index by key, to find two of one key (NULL: the index is not unique) */
	SiftF2BuildHand *hand;		/* a participant of a parallel build: where the parts it ends with wait for the commit of the leader (NULL: it commits them) */
	SiftF2BuildGens *gens;		/* the generations the leader reserved for the runs of the participants */
	int			ranges;
	int			range;
	const SiftF2BuildRange *splits;
	Tuplesortstate **sorts;
	int			nsorts;
	TupleTableSlot *sort_slot;
	TupleDesc	sort_desc;
	bool		sort_worker;
	bool		keys_cover_order;
	bool		tiny;			/* a part of the build is small enough for sift_compact_pack_tails */
};
typedef struct SiftF2Build BuildState;

/* STOR[STOR-COL-02]: a run ends at its share of memory or at the whole granule that would overshoot it (a run holds at least one granule; no 4 MiB floor) */
static bool
run_full(const BuildState *bs)
{
	const SiftRowBuf *rb = bs->rb;

	return rb->mem_bytes >= bs->budget || (rb->n % sift_f2_granule_rows() == 0 && (double) rb->mem_bytes * (rb->n + sift_f2_granule_rows()) / rb->n > (double) bs->budget);
}

static void
write_ended(BuildState *bs)
{
	if (bs->nended > 0)
		sift_del_route(bs->index, bs->splits[bs->range].id, bs->splits[bs->range].lo, bs->ended, bs->nended, &bs->f->spec);
	bs->nended = 0;
}

static void
commit_parts(BuildState *bs, const SiftPartDesc *parts, int n)
{
	SiftManifestEdit e = {.part_id = bs->splits[bs->range].id,.key_lo = bs->splits[bs->range].lo,.add_parts = parts,.nadd = n};

	if (n > 0)
		sift_manifest_commit(bs->index, &e);
}

static void
commit_written(BuildState *bs)
{
	commit_parts(bs, bs->written, bs->nwritten);
	bs->nwritten = 0;
}

static void
hand_over(BuildState *bs)
{
	memcpy(bs->hand->parts, bs->written, bs->nwritten * sizeof(SiftPartDesc));
	bs->hand->n = bs->nwritten;
	bs->hand->tiny = bs->tiny;
	bs->nwritten = 0;
}

static uint64
next_gen(BuildState *bs)
{
	if (bs->gens != NULL)
	{
		uint64		gen = pg_atomic_fetch_add_u64(&bs->gens->next, 1);

		if (gen < bs->gens->end)
			return gen;
	}
	return sift_manifest_new_gen(bs->index, 1);
}

static void
write_run(BuildState *bs)
{
	SiftColIn  *cols;
	SiftRows	rows;
	MemoryContext old;
	Size		freed;

	if (bs->rb->n == 0)
		return;
	sift_f2_progress_phase(SIFT_F2_PHASE_WRITE);
	SIFT_F2_GATE(SIFT_F2_GATE_BUILD_WRITE);
	old = MemoryContextSwitchTo(bs->runcx);
	cols = palloc(bs->f->ncols * sizeof(SiftColIn));
	if (!bs->keys_cover_order || bs->sorts == NULL)
		sift_rowbuf_sort(bs->rb, &bs->f->spec);
	sift_rowbuf_cluster(bs->rb, &bs->f->spec, SIFT_BUILD_TIER);
	rows = sift_rowbuf_rows(bs->rb, cols, &bs->f->spec);
	rows.part_flags = SIFT_PART_FLAG_BUILT;
	/* STOR[STOR-WAL-02]: enable bulk_tail on F2 build (32-page smgr_bulk_write; F6 CIC WAL 26.45 -> 26.43 B/row measured) */
	rows.bulk_tail = true;
	SIFT_INVARIANT(bs->nwritten < SIFT_PARTLIST_CAP, "a build commits its parts before the list of them is full");
	bs->written[bs->nwritten] = sift_part_write_rows(bs->index, (uint32) bs->splits[bs->range].id, next_gen(bs), SIFT_BUILD_LEVEL, SIFT_BUILD_TIER, &rows);
	bs->tiny |= bs->written[bs->nwritten++].nbytes <= SIFT_PACKED_SLOT_MAX_BYTES;
	if (bs->nwritten == SIFT_PARTLIST_CAP || bs->nended > 0)
		commit_written(bs);
	write_ended(bs);
	MemoryContextSwitchTo(old);
	MemoryContextReset(bs->runcx);
	freed = bs->rb->mem_bytes;
	sift_rowbuf_free(bs->rb);
	sift_col_shred_reset_keys(sift_col_rel(bs->index)->shred);
	sift_mem_release_os(freed);
	old = MemoryContextSwitchTo(bs->cx);
	bs->rb = sift_rowbuf_new(&bs->f->spec);
	MemoryContextSwitchTo(old);
}

/*
 * The heap hands the build a row that is not alive (tupleIsAlive false: deleted, but by a transaction a snapshot of the build's may not see, or by this one) so that an older snapshot
 * that uses the index finds it. It is no frozen row: the row keeps the transaction that inserted it, and the transaction that deleted it is written as a delete of the part, which
 * every snapshot that sees that transaction commit takes the row out by.
 */
static SiftPendDelRec
read_ended(BuildState *bs, ItemPointer tid, TransactionId *xmin, CommandId *cmin)
{
	bool		shouldfree;
	HeapTupleHeader hdr;
	SiftPendDelRec del;

	if (!table_tuple_fetch_row_version(bs->heap, tid, SnapshotAny, bs->slot))
		elog(ERROR, "sift_col: the heap scan gave a row that the heap does not hold");	/* check-errors: allow */
	hdr = ExecFetchSlotHeapTuple(bs->slot, false, &shouldfree)->t_data;
	*xmin = HeapTupleHeaderGetXmin(hdr);
	*cmin = TransactionIdIsCurrentTransactionId(*xmin) ? HeapTupleHeaderGetCmin(hdr) : 0;
	del = (SiftPendDelRec) {.tid = sift_f2_tid(tid),.xmax = HeapTupleHeaderGetUpdateXid(hdr)};
	del.cmax = TransactionIdIsCurrentTransactionId(del.xmax) ? HeapTupleHeaderGetCmax(hdr) : 0;
	return del;
}

static void
add_ended(BuildState *bs, SiftPendDelRec del)
{
	if (bs->nended == bs->capended)
	{
		bs->capended = Max(256, bs->capended * 2);
		bs->ended = bs->ended != NULL ? repalloc(bs->ended, bs->capended * sizeof(SiftPendDelRec)) : MemoryContextAlloc(bs->cx, bs->capended * sizeof(SiftPendDelRec));
	}
	bs->ended[bs->nended++] = del;
	bs->rb->mem_bytes += sizeof(SiftPendDelRec);
}

static void
add_row(BuildState *bs, ItemPointer tid, Datum *values, bool *isnull, TransactionId xmin, CommandId cmin, SiftPendDelRec del)
{
	uint8		key[SIFT_BOUND_BYTES];
	uint64		tid64 = sift_f2_tid(tid);

	sift_f2_row(bs->index, bs->f, bs->rowcxt, tid, values, isnull, bs->cells, bs->elem, key);
	if (TransactionIdIsValid(del.xmax))
		add_ended(bs, del);
	sift_rowbuf_add(bs->rb, tid64, xmin, cmin, 0, key, bs->cells, (const SiftCell *const *) bs->elem);
}

static int
range_start(const BuildState *bs, int bucket, int buckets)
{
	return (bucket * bs->ranges + buckets - 1) / buckets;
}

static int
sort_bucket(const BuildState *bs, const uint8 *key)
{
	int			lo = 0,
				hi = bs->nsorts;

	while (lo + 1 < hi)
	{
		int			mid = lo + (hi - lo) / 2;

		if (memcmp(key, bs->splits[range_start(bs, mid, bs->nsorts)].lo, SIFT_BOUND_BYTES) < 0)
			hi = mid;
		else
			lo = mid;
	}
	return lo;
}

static void
sort_row(BuildState *bs, ItemPointer tid, Datum *values, bool *isnull, TransactionId xmin, CommandId cmin, SiftPendDelRec del)
{
	TupleTableSlot *slot = bs->sort_slot;
	int			natts = RelationGetDescr(bs->index)->natts;
	struct
	{
		int32		len;
		uint8		bytes[SIFT_BOUND_BYTES];
	} key;

	SET_VARSIZE(&key, sizeof(key));
	sift_f2_key_of(sift_col_rel(bs->index), bs->f, bs->cells, tid, values, isnull, key.bytes);
	ExecClearTuple(slot);
	slot->tts_values[BUILD_KEY] = PointerGetDatum(&key);
	slot->tts_values[BUILD_TID] = PointerGetDatum(tid);
	slot->tts_values[BUILD_XMIN] = TransactionIdGetDatum(xmin);
	slot->tts_values[BUILD_CMIN] = CommandIdGetDatum(cmin);
	slot->tts_values[BUILD_XMAX] = TransactionIdGetDatum(del.xmax);
	slot->tts_values[BUILD_CMAX] = CommandIdGetDatum(del.cmax);
	memcpy(slot->tts_values + BUILD_VALUES, values, natts * sizeof(Datum));
	memcpy(slot->tts_isnull + BUILD_VALUES, isnull, natts * sizeof(bool));
	ExecStoreVirtualTuple(slot);
	tuplesort_puttupleslot(bs->sorts[sort_bucket(bs, key.bytes)], slot);
}

static void
build_cb(Relation index, ItemPointer tid, Datum *values, bool *isnull, bool tupleIsAlive, void *arg)
{
	BuildState *bs = arg;
	SiftPendDelRec del = {0};
	TransactionId xmin = FrozenTransactionId;
	CommandId	cmin = 0;

	if (bs->unique != NULL && tupleIsAlive)
		sift_f2_unique_build_add(bs->unique, values, isnull);
	if (!tupleIsAlive)
		del = read_ended(bs, tid, &xmin, &cmin);
	if (bs->sorts != NULL)
		sort_row(bs, tid, values, isnull, xmin, cmin, del);
	else
		add_row(bs, tid, values, isnull, xmin, cmin, del);
	MemoryContextReset(bs->rowcxt);
	bs->rows++;
	sift_f2_progress_row(&bs->tick);
	if (bs->sorts == NULL && run_full(bs))
	{
		write_run(bs);
		sift_f2_progress_phase(SIFT_F2_PHASE_SCAN);
	}
}

static int
build_key_cmp(const void *a, const void *b)
{
	return memcmp(a, b, SIFT_BOUND_BYTES);
}

typedef struct BuildSample
{
	BuildState *bs;
	BuildKey   *keys;
	int			n;
	int			limit;
} BuildSample;

static void
sample_cb(Relation index, ItemPointer tid, Datum *values, bool *isnull, bool alive, void *arg)
{
	BuildSample *sample = arg;
	BuildState *bs = sample->bs;
	SiftPartSpec spec = bs->f->spec;
	uint8		key[SIFT_BOUND_BYTES];

	if (sample->n == sample->limit)
		return;
	sift_f2_key_of(sift_col_rel(index), bs->f, bs->cells, tid, values, isnull, key);
	spec.nsort = 1;
	sift_row_key_prefix(&spec, bs->cells, sample->keys[sample->n++].bytes);
}

static void
build_ranges(BuildState *bs, IndexInfo *info)
{
	BlockNumber pages;
	double		tuples, allvisfrac, bytes, runs;
	int			target, capacity, ranges;
	BuildSample sample;
	SiftF2BuildRange *splits;

	if (sift_spec_int_keys(&bs->f->spec) == 0)
		return;
	table_relation_estimate_size(bs->heap, NULL, &pages, &tuples, &allvisfrac);
	bytes = Max((double) pages * BLCKSZ, tuples * bs->rb->row_slot_bytes);
	runs = bytes / bs->budget;
	if (runs <= 2 || pages == 0 || tuples < 2)
		return;
	/* Allow for the sort tuple and key, and for input and output tapes to coexist during a merge. */
	if (temp_file_limit >= 0 &&
		2 * (bytes + tuples * (sizeof(MinimalTupleData) + sizeof(BuildKey))) > temp_file_limit * 1024.0)
		return;
	sift_f2_progress_phase(SIFT_F2_PHASE_SAMPLE);
	capacity = Min(SIFT_BUILD_SAMPLE_ROWS, bs->budget / (4 * sizeof(BuildKey)));
	target = (int) Min(Max(runs / 2, 2), Min(SIFT_BUILD_MAX_PARTS, capacity / 2));
	splits = repalloc0((void *) bs->splits, sizeof(*splits), target * sizeof(*splits));
	bs->splits = splits;
	ranges = Min(pages, SIFT_BUILD_SAMPLE_RANGES);
	sample = (BuildSample) {.bs = bs,.keys = palloc(capacity * sizeof(BuildKey))};
	for (int i = 0; i < ranges; i++)
	{
		BlockNumber start = (uint64) i * pages / ranges;
		BlockNumber end = (uint64) (i + 1) * pages / ranges;
		BlockNumber len = (BlockNumber) Min(end - start, Max(1, ceil((double) capacity * pages / (ranges * tuples))));

		sample.limit = Min(capacity, sample.n + capacity / ranges);
		(void) table_index_build_range_scan(bs->heap, bs->index, info, false, false, false, start, len, sample_cb, &sample, NULL);
	}
	qsort(sample.keys, sample.n, sizeof(BuildKey), build_key_cmp);
	for (int i = 1; i < target && sample.n > 0; i++)
	{
		const BuildKey *key = &sample.keys[i * sample.n / target];

		if (build_key_cmp(key, &sample.keys[0]) > 0 && build_key_cmp(key, splits[bs->ranges - 1].lo) > 0)
			memcpy(splits[bs->ranges++].lo, key->bytes, SIFT_BOUND_BYTES);
	}
	pfree(sample.keys);
	for (int i = 1; i < bs->ranges; i++)
		splits[i].id = sift_manifest_split(bs->index, splits[i - 1].id, splits[i - 1].lo, splits[i].lo);
}

int
sift_f2_build_ranges(const SiftF2Build *bs, const SiftF2BuildRange **ranges)
{
	*ranges = bs->splits;
	return bs->ranges;
}

void
sift_f2_build_use_ranges(SiftF2Build *bs, const SiftF2BuildRange *ranges, int n)
{
	pfree((void *) bs->splits);
	bs->splits = ranges;
	bs->ranges = n;
}

static Tuplesortstate *
build_sort(BuildState *bs, SortCoordinate coordinate, int sort_kb)
{
	AttrNumber	keys[] = {BUILD_KEY + 1};
	Oid			ops[] = {ByteaLessOperator};
	Oid			colls[] = {InvalidOid};
	bool		nulls[] = {false};
	TupleDesc	src = RelationGetDescr(bs->index);

	if (bs->sort_desc == NULL)
	{
		bs->sort_desc = CreateTemplateTupleDesc(BUILD_VALUES + src->natts);
		TupleDescInitEntry(bs->sort_desc, BUILD_KEY + 1, NULL, BYTEAOID, -1, 0);
		TupleDescInitEntry(bs->sort_desc, BUILD_TID + 1, NULL, TIDOID, -1, 0);
		TupleDescInitEntry(bs->sort_desc, BUILD_XMIN + 1, NULL, XIDOID, -1, 0);
		TupleDescInitEntry(bs->sort_desc, BUILD_CMIN + 1, NULL, CIDOID, -1, 0);
		TupleDescInitEntry(bs->sort_desc, BUILD_XMAX + 1, NULL, XIDOID, -1, 0);
		TupleDescInitEntry(bs->sort_desc, BUILD_CMAX + 1, NULL, CIDOID, -1, 0);
		for (int a = 0; a < src->natts; a++)
			TupleDescCopyEntry(bs->sort_desc, BUILD_VALUES + a + 1, src, a + 1);
		sift_tupdesc_finalize(bs->sort_desc);
	}
	return tuplesort_begin_heap(bs->sort_desc, 1, keys, ops, colls, nulls, sort_kb, coordinate, TUPLESORT_NONE);
}

void
sift_f2_build_sort_scan(SiftF2Build *bs, void *shared, Size stride, int buckets, int sort_kb)
{
	bs->nsorts = buckets;
	bs->sorts = palloc(buckets * sizeof(Tuplesortstate *));
	bs->sort_worker = shared != NULL;
	for (int b = 0; b < buckets; b++)
	{
		SortCoordinateData coordinate = {.isWorker = true,.nParticipants = -1};

		if (shared != NULL)
			coordinate.sharedsort = (Sharedsort *) ((char *) shared + b * stride);
		bs->sorts[b] = build_sort(bs, shared != NULL ? &coordinate : NULL, sort_kb);
	}
	bs->sort_slot = MakeSingleTupleTableSlot(bs->sort_desc, &TTSOpsVirtual);
	memset(bs->sort_slot->tts_isnull, 0, BUILD_VALUES * sizeof(bool));
}

static void
write_sorted(BuildState *bs, Tuplesortstate *sort)
{
	TupleTableSlot *slot = MakeSingleTupleTableSlot(bs->sort_desc, &TTSOpsMinimalTuple);

	while (tuplesort_gettupleslot(sort, true, false, slot, NULL))
	{
		Datum	   *values = slot->tts_values;
		ItemPointer tid;
		SiftPendDelRec del;
		const uint8 *key;

		slot_getallattrs(slot);
		key = (const uint8 *) VARDATA_ANY(DatumGetPointer(values[BUILD_KEY]));
		while (bs->range + 1 < bs->ranges && memcmp(key, bs->splits[bs->range + 1].lo, SIFT_BOUND_BYTES) >= 0)
		{
			write_run(bs);
			commit_written(bs);
			bs->range++;
		}
		if (bs->rb->n > 0 && run_full(bs))
			write_run(bs);
		tid = (ItemPointer) DatumGetPointer(values[BUILD_TID]);
		del = (SiftPendDelRec) {.tid = sift_f2_tid(tid),.xmax = DatumGetTransactionId(values[BUILD_XMAX]),.cmax = DatumGetCommandId(values[BUILD_CMAX])};
		add_row(bs, tid, values + BUILD_VALUES, slot->tts_isnull + BUILD_VALUES, DatumGetTransactionId(values[BUILD_XMIN]), DatumGetCommandId(values[BUILD_CMIN]), del);
		MemoryContextReset(bs->rowcxt);
	}
	ExecDropSingleTupleTableSlot(slot);
	write_run(bs);
	commit_written(bs);
}

static void
finish_sort_scan(BuildState *bs)
{
	ExecDropSingleTupleTableSlot(bs->sort_slot);
	bs->sort_slot = NULL;
	for (int b = 0; b < bs->nsorts; b++)
	{
		Tuplesortstate *sort = bs->sorts[b];

		tuplesort_performsort(sort);
		if (!bs->sort_worker)
			write_sorted(bs, sort);
		tuplesort_end(sort);
	}
	pfree(bs->sorts);
	bs->sorts = NULL;
}

void
sift_f2_build_sort_merge(SiftF2Build *bs, Sharedsort *shared, int participants, int bucket, int buckets, int sort_kb)
{
	SortCoordinateData coordinate = {.nParticipants = participants,.sharedsort = shared};
	Tuplesortstate *sort = build_sort(bs, &coordinate, sort_kb);

	bs->range = range_start(bs, bucket, buckets);
	bs->budget = Min(bs->budget, sift_f2_build_budget(participants, 2));
	bs->sorts = &sort;
	tuplesort_performsort(sort);
	write_sorted(bs, sort);
	tuplesort_end(sort);
	bs->sorts = NULL;
}

uint64
sift_f2_build_budget(int nparticipants, int noperators)
{
	/* MEM[MEM-COL-11]: f2 build run budget, 3/4 of the share each of the noperators (the build, and the sort of a unique index) of each participant has of the maintenance budget */
	return sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, nparticipants, noperators) * 3 / 4;
}

SiftF2Build *
sift_f2_build_begin(Relation heap, Relation index, int nparticipants)
{
	SiftF2Build *bs = palloc0(sizeof(SiftF2Build));

	SiftF2BuildRange *initial = palloc0(sizeof(*initial));

	initial->id = 1;
	bs->ranges = 1;
	bs->splits = initial;
	bs->heap = heap;
	bs->index = index;
	bs->cx = CurrentMemoryContext;
	bs->f = sift_f2_rel(index);
	bs->keys_cover_order = bs->f->spec.nsort <= SIFT_BOUND_COMPS && sift_spec_int_keys(&bs->f->spec) == bs->f->spec.nsort;
	bs->rowcxt = AllocSetContextCreate(bs->cx, "sift f2 build row", ALLOCSET_SMALL_SIZES);
	bs->cells = palloc0(bs->f->ncols * sizeof(SiftCell));
	bs->elem = palloc0(bs->f->ncols * sizeof(SiftCell *));
	bs->rb = sift_rowbuf_new(&bs->f->spec);
	bs->slot = table_slot_create(heap, NULL);
	bs->runcx = sift_mem_allocset_create(bs->cx, "sift f2 build run");
	bs->budget = sift_f2_build_budget(nparticipants, index->rd_index->indisunique ? 2 : 1);
	bs->nparticipants = nparticipants;
	return bs;
}

double
sift_f2_build_scan(SiftF2Build *bs, IndexInfo *info, TableScanDesc scan, bool progress, SortCoordinate sort)
{
	double		reltuples;

	bs->unique = sift_f2_unique_build_begin(bs->heap, bs->index, bs->nparticipants, sort);
	reltuples = table_index_build_scan(bs->heap, bs->index, info, true, progress, build_cb, bs, scan);
	if (bs->unique != NULL)
		sift_f2_unique_build_end(bs->unique, sort != NULL);
	bs->unique = NULL;
	sift_f2_progress_rows_flush(&bs->tick);
	if (bs->sorts != NULL)
	{
		finish_sort_scan(bs);
		return reltuples;
	}
	write_run(bs);
	if (bs->hand != NULL)
		hand_over(bs);
	else
		commit_written(bs);
	return reltuples;
}

void
sift_f2_build_share(SiftF2Build *bs, SiftF2BuildHand *hand, SiftF2BuildGens *gens)
{
	bs->hand = hand;
	bs->gens = gens;
}

void
sift_f2_build_commit_hands(SiftF2Build *leader, const SiftF2BuildHand *hands, int n)
{
	SiftPartDesc *all = palloc(n * sizeof(hands->parts));
	int			nall = 0;

	for (int i = 0; i < n; i++)
	{
		memcpy(all + nall, hands[i].parts, hands[i].n * sizeof(SiftPartDesc));
		nall += hands[i].n;
		leader->tiny |= hands[i].tiny;
	}
	commit_parts(leader, all, nall);
	pfree(all);
}

bool
sift_f2_build_tiny(const SiftF2Build *bs)
{
	return bs->tiny;
}

void
sift_f2_build_note_tiny(SiftF2Build *bs, bool tiny)
{
	bs->tiny |= tiny;
}

uint64
sift_f2_build_rows(const SiftF2Build *bs)
{
	return bs->rows;
}

void
sift_f2_build_end(SiftF2Build *bs)
{
	ExecDropSingleTupleTableSlot(bs->slot);
	sift_rowbuf_free(bs->rb);
	MemoryContextDelete(bs->runcx);
	sift_mem_release_os(bs->budget);
}

/*
 * The options a bare 'auto' stands for, chosen from the rows (written for the rebuilds that follow); AUTO_PENDING when the table had too few rows for the choice or no jsonb document to
 * read paths from. An automatic track_changes is off for a table no statement trigger hears (sift_col_track_deaf), as Format 1 decides it: only a column the user named is an error.
 */
static uint32
resolve_auto(Relation heap, Relation index)
{
	bool		deferred;

	if (!IsBinaryUpgrade && strcmp(sift_col_options_row_key(index), "auto") == 0 && sift_col_track_deaf(heap) != NULL)
		sift_col_set_option(index, "track_changes", "off");
	if (sift_col_paths_redecide(index))
		sift_col_auto_paths(heap, index);
	deferred = sift_f2_auto_key_order(heap, index);
	return deferred || sift_col_rel(index)->paths_pending ? SIFT_META_FLAG_AUTO_PENDING : 0;
}

static uint32
meta_flags(const SiftF2Rel *f, uint32 pending)
{
	return (f->nkey == 0 ? SIFT_META_FLAG_UNKEYED : 0) | pending;
}

void
sift_f2_forget_file(Relation rel)
{
	const RelFileLocator *loc = &rel->rd_locator;

	sift_stage_discard(rel);
	sift_plan_cache_forget(loc);
	sift_f2_gbuf_forget(rel);
	sift_fsm_cache_discard_rel(rel);
	sift_shm_manifest_invalidate(loc, false);
	sift_f2_invalidate_now(rel);
	sift_manifest_anchor_forget();
	sift_agg_colstat_forget(loc);
	sift_cdi_proj_leaves_forget(loc);
	sift_tier_refs_forget(loc);
	sift_uniq_parts_forget(loc);
	sift_uniq_slab_forget(loc);
	sift_uniq_shm_release(loc);
}

IndexBuildResult *
sift_f2_ambuild(Relation heap, Relation index, IndexInfo *info)
{
	IndexBuildResult *res = palloc0(sizeof(IndexBuildResult));
	Oid			outer = sift_col_building;
	SiftF2Build *volatile bs;
	TimestampTz start = GetCurrentTimestamp();
	SiftF2Choices choices;
	bool		tiny;

	if (heap->rd_tableam != GetHeapamTableAmRoutine())
		ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("sift_col indexes require a heap table"),
						errhint("Index a heap table, or copy the rows into one with CREATE TABLE ... AS SELECT.")));
	info->ii_ParallelWorkers = sift_f2_build_workers(heap, info);
	sift_col_warn_f2_build_relopts(heap, index);
	sift_f2_forget_file(index);
	sift_f2_connect_resolve(heap, index);
	sift_scope_resolve(heap, index, false, info->ii_Concurrent ? SIFT_JOURNAL_DEFER : SIFT_JOURNAL_PLAIN);
	choices = sift_f2_choices(index);
	if (!info->ii_Concurrent && sift_f2_scoped(index))
		sift_scope_start(heap, index, true);
	sift_col_building = RelationGetRelid(index);
	PG_TRY();
	{
		uint32		pending;

		if (choices.key_order || choices.paths)
			sift_f2_progress_phase(SIFT_F2_PHASE_SAMPLE);
		pending = resolve_auto(heap, index);
		bs = sift_f2_build_begin(heap, index, info->ii_ParallelWorkers + 1);
		sift_col_meta_init(index, SIFT_AM_COL, sift_col_track_on(index) ? SIFT_COMPAT_TRACK_DELETES : 0, sift_col_rel(index)->schema->hash, meta_flags(bs->f, pending));
		build_ranges(bs, info);
		sift_f2_progress_heap(heap);
		sift_f2_progress_phase(SIFT_F2_PHASE_SCAN);
		if (!sift_f2_build_par(heap, index, info, bs, res))
		{
			if (bs->ranges > 1)
				sift_f2_build_sort_scan(bs, NULL, 0, 1, sift_mem_maint_kb() / 4);
			SIFT_F2_GATE(SIFT_F2_GATE_BUILD_SCAN);
			res->heap_tuples = sift_f2_build_scan(bs, info, NULL, true, NULL);
		}
	}
	PG_FINALLY();
	{
		sift_col_building = outer;
	}
	PG_END_TRY();
	res->index_tuples += bs->rows;
	tiny = bs->tiny;
	sift_f2_build_end(bs);
	if (sift_f2_scoped(index) && !info->ii_Concurrent && !IsBinaryUpgrade)
	{
		sift_f2_progress_scopes(heap, index);
		sift_f2_scope_build(heap, index);
		sift_f2_progress_scopes_done(heap, index);
	}
	SIFT_F2_GATE(SIFT_COL_GATE_TAIL);
	if (info->ii_Concurrent && sift_f2_scoped(index))
		sift_scope_resolve(heap, index, true, SIFT_JOURNAL_EMPTY);
	SIFT_TEST_GATE(sift_test_build_gate, 8);
	if (sift_col_track_on(index) && !sift_col_track_awaits_update())
	{
		sift_f2_progress_phase(SIFT_F2_PHASE_TRACK);
		sift_f2_track_install(heap, index, info->ii_Concurrent);
		if (!info->ii_Concurrent)
			sift_f2_track_seal(heap, index);
	}
	sift_f2_connect_build(heap, index);
	sift_scope_start(heap, index, info->ii_Concurrent);
	sift_f2_say_build(heap, index, start, res->index_tuples, choices);
	if (tiny || sift_f2_scoped(index))
		(void) sift_compact_pack_tails(index);
	(void) sift_fsm_tail_shrink(index, false);
	return res;
}

void
sift_f2_ambuildempty(Relation index)
{
	SiftF2Rel  *f = sift_f2_rel(index);
	uint32		pending = sift_col_rel(index)->paths_pending || sift_col_key_order_auto_pending(index) ? SIFT_META_FLAG_AUTO_PENDING : 0;

	sift_col_meta_init_fork(index, SIFT_AM_COL, sift_col_track_on(index) ? SIFT_COMPAT_TRACK_DELETES : 0, sift_col_rel(index)->schema->hash, meta_flags(f, pending));
}
