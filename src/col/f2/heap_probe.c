/*
 * col/f2/heap_probe.c - which entries of an index the heap has no live version for (heap_probe.h)
 *
 * The track_changes triggers of an index built concurrently are visible to a writer from the commit of the build's first pass: a writer that was running before it deletes and updates rows the
 * first pass indexed without a word to the index. The validation pass, which every such writer has finished before, asks the heap for them, as it asks it for the rows the first pass missed.
 */
#include "postgres.h"

#include "access/heapam.h"
#include "access/htup_details.h"
#include "access/visibilitymap.h"
#include "catalog/pg_operator_d.h"
#include "catalog/pg_type_d.h"
#include "miscadmin.h"
#include "storage/bufmgr.h"
#include "storage/procarray.h"
#include "storage/read_stream.h"
#include "storage/smgr.h"
#include "utils/tuplesort.h"
#ifdef SIFT_TESTING
#include "funcapi.h"
#include "utils/builtins.h"
#include "core/f2/io_stream.h"
#define PROBE_IO_STREAM_ON	sift_test_io_read_stream
#else
#define PROBE_IO_STREAM_ON	true
#endif

#include "col/f2/heap_probe.h"
#include "col/f2/vacuum/vm.h"
#include "core/cmp.h"
#include "core/compat.h"
#include "core/limits.h"
#include "core/memtrack.h"
#include "core/visibility/visibility.h"
#include "core/sql/sql.h"
#include "table/dispatch.h"

#ifdef SIFT_TESTING
typedef struct ProbeStatsAccum
{
	uint64		vm_pages_read;
	uint64		heap_pages_read;
	uint64		batches;
	uint64		tids_offered;
	uint64		tids_vm_skipped;
	uint64		tids_probed;
	uint64		dead_found;
	uint64		vm_cache_overflow_skips;
} ProbeStatsAccum;

static ProbeStatsAccum last_probe_stats;

PG_FUNCTION_INFO_V1(sift_test_f2_probe_stats);

Datum
sift_test_f2_probe_stats(PG_FUNCTION_ARGS)
{
	bool		reset = PG_GETARG_BOOL(0);
	Datum		values[8];
	bool		nulls[8] = {false};

	values[0] = Int64GetDatum((int64) last_probe_stats.vm_pages_read);
	values[1] = Int64GetDatum((int64) last_probe_stats.heap_pages_read);
	values[2] = Int64GetDatum((int64) last_probe_stats.batches);
	values[3] = Int64GetDatum((int64) last_probe_stats.tids_offered);
	values[4] = Int64GetDatum((int64) last_probe_stats.tids_vm_skipped);
	values[5] = Int64GetDatum((int64) last_probe_stats.tids_probed);
	values[6] = Int64GetDatum((int64) last_probe_stats.dead_found);
	values[7] = Int64GetDatum((int64) last_probe_stats.vm_cache_overflow_skips);
	if (reset)
		memset(&last_probe_stats, 0, sizeof(last_probe_stats));
	PG_RETURN_DATUM(sift_result_row(fcinfo, values, nulls));
}
#endif

#define probe_sort_key(e)	((int64) (e)->tid)
#define probe_sort_zero(e)	0

static inline bool
probe_entry_less(const SiftProbeEntry *a, const SiftProbeEntry *b)
{
	return a->tid < b->tid;
}

SIFT_DEFINE_SORT(probe_fallback_sort, SiftProbeEntry, probe_entry_less)
SIFT_DEFINE_RADIX_SORT(probe_sort_entries, SiftProbeEntry, probe_sort_key, probe_sort_zero, probe_sort_zero, palloc, pfree, probe_fallback_sort)

static uint8
pack_visible(const uint8 *map)
{
	uint16		bits = (map[0] | ((uint16) map[1] << 8)) & 0x5555;

	bits = (bits | (bits >> 1)) & 0x3333;
	bits = (bits | (bits >> 2)) & 0x0f0f;
	return (uint8) (bits | (bits >> 4));
}

/*
 * CIC and RIC hold ShareUpdateExclusiveLock on the heap throughout, so VACUUM cannot remove a pre-trigger dead row and
 * then mark its page all-visible. Writers that can clear a sampled bit already have track_changes.
 */
static void
load_visible(SiftHeapProbe *pr)
{
	Relation	heap = pr->heap;
	SMgrRelation smgr = RelationGetSmgr(heap);
	Size		budget = (Size) sift_limit_or(probe_vm_bytes, Min(sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 8, 1), MaxAllocSize));
	BlockNumber nvm;
	Size		bytes;
	BufferAccessStrategy bas;

	if (!smgrexists(smgr, VISIBILITYMAP_FORKNUM))
		return;
	nvm = smgrnblocks(smgr, VISIBILITYMAP_FORKNUM);
	pr->vm_heap_blocks = Min(RelationGetNumberOfBlocks(heap), (uint64) nvm * SIFT_VM_BLOCKS_PER_PAGE);
	pr->cached_blocks = (BlockNumber) Min((uint64) pr->vm_heap_blocks, (uint64) budget * 8);
	bytes = ((Size) pr->cached_blocks + 7) / 8;
	if (bytes == 0)
		return;
	/* check-memory: allow bounded by probe_vm_bytes (at most maint_mem / 8) */
	pr->visible = palloc(bytes);
	bas = GetAccessStrategy(BAS_BULKREAD);
	for (Size pos = 0; pos < bytes;)
	{
		Buffer		buf = ReadBufferExtended(heap, VISIBILITYMAP_FORKNUM, (BlockNumber) (pos / (SIFT_VM_MAPSIZE / 2)), RBM_ZERO_ON_ERROR, bas);
		Size		n = Min(bytes - pos, SIFT_VM_MAPSIZE / 2);
		const uint8 *map = (const uint8 *) PageGetContents(BufferGetPage(buf));

		CHECK_FOR_INTERRUPTS();
		LockBuffer(buf, BUFFER_LOCK_SHARE);
		for (Size i = 0; i < n; i++)
			pr->visible[pos + i] = pack_visible(&map[2 * i]);
		UnlockReleaseBuffer(buf);
		pos += n;
#ifdef SIFT_TESTING
		pr->vm_pages++;
#endif
	}
	if (bas != NULL)
		FreeAccessStrategy(bas);
}

void
sift_heap_probe_begin(SiftHeapProbe *pr, Relation heap, bool skip_visible)
{
	Size		counters = ((Size) 1 << SIFT_RADIX_MAX_DIGIT) * sizeof(uint32);
	Size		derived = Min(sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 4, 1), (Size) MaxAllocSize - counters);
	Size		budget = (Size) sift_limit_or(probe_batch_bytes, derived);
	int			max_entries;

	if (budget > counters + 2 * sizeof(SiftProbeEntry))
		max_entries = (int) Min((budget - counters) / (2 * sizeof(SiftProbeEntry)), (Size) MaxAllocSize / sizeof(SiftProbeEntry));
	else
		max_entries = (int) Max(1, budget / (2 * sizeof(SiftProbeEntry)));

	*pr = (SiftHeapProbe) {
		.heap = heap,
		.sift_table = sift_tbl_is_table(heap),
		.oldest = GetOldestNonRemovableTransactionId(heap),
		.cx = CurrentMemoryContext,
		.max_entries = max_entries,
	};
	if (skip_visible && !pr->sift_table)
		load_visible(pr);
	else
		pr->ordered = tuplesort_begin_datum(INT8OID, Int8LessOperator, InvalidOid, false,
											Max(64, (int) (derived / 1024)), NULL, TUPLESORT_NONE);
}

void
sift_heap_probe_end(SiftHeapProbe *pr)
{
	Size		freed = 0;

#ifdef SIFT_TESTING
	if (sift_test_build_gate)
		elog(DEBUG1, "sift validation probe: " UINT64_FORMAT " VM pages, " UINT64_FORMAT " heap pages, " UINT64_FORMAT " batches",
			 pr->vm_pages, pr->heap_pages, pr->batches);
	last_probe_stats.vm_pages_read += pr->vm_pages;
	last_probe_stats.heap_pages_read += pr->heap_pages;
	last_probe_stats.batches += pr->batches;
	last_probe_stats.tids_offered += pr->tids_offered;
	last_probe_stats.tids_vm_skipped += pr->tids_vm_skipped;
	last_probe_stats.tids_probed += pr->tids_probed;
	last_probe_stats.dead_found += pr->dead_found;
	last_probe_stats.vm_cache_overflow_skips += pr->vm_overflow_skips;
#endif
	if (pr->visible != NULL)
	{
		pfree(pr->visible);
		freed += ((Size) pr->cached_blocks + 7) / 8;
	}
	if (pr->ordered != NULL)
		tuplesort_end(pr->ordered);
	if (pr->entries != NULL)
	{
		pfree(pr->entries);
		freed += (Size) pr->max_entries * sizeof(SiftProbeEntry);
	}
	sift_mem_release_os(freed);
}

void
sift_hot_walk_begin(SiftHotWalk *w, Page page, OffsetNumber root)
{
	*w = (SiftHotWalk) {.page = page,.next = root,.prior = InvalidTransactionId};
}

static ItemId
walk_item(const SiftHotWalk *w, OffsetNumber off)
{
	return off != InvalidOffsetNumber && off <= PageGetMaxOffsetNumber(w->page) ? PageGetItemId(w->page, off) : NULL;
}

/* As heap_hot_search_buffer walks: one redirect at the root, a version whose inserter is the updater of the one before, at most a page of versions */
HeapTupleHeader
sift_hot_walk_next(SiftHotWalk *w)
{
	ItemId		lp = walk_item(w, w->next);
	HeapTupleHeader tuple;

	if (lp != NULL && w->hops == 0 && ItemIdIsRedirected(lp))
		lp = walk_item(w, w->next = ItemIdGetRedirect(lp));
	w->off = w->next;
	w->next = InvalidOffsetNumber;
	if (lp == NULL || !ItemIdIsNormal(lp) || w->hops++ >= MaxHeapTuplesPerPage)
		return NULL;
	tuple = (HeapTupleHeader) PageGetItem(w->page, lp);
	if (TransactionIdIsValid(w->prior) && !TransactionIdEquals(HeapTupleHeaderGetRawXmin(tuple), w->prior))
		return NULL;
	if (HeapTupleHeaderIsHotUpdated(tuple))
	{
		w->next = ItemPointerGetOffsetNumber(&tuple->t_ctid);
		w->prior = HeapTupleHeaderGetUpdateXid(tuple);
	}
	return tuple;
}

static bool
probe_gone(SiftHeapProbe *pr, Buffer buf, uint64 tid, SiftPendDelRec *rec)
{
	const BlockNumber blk = (BlockNumber) (tid >> 16);
	SiftHotWalk w;
	HeapTupleHeader tuple;
	TransactionId xmax = InvalidTransactionId;
	bool		gone = true;

	sift_hot_walk_begin(&w, BufferGetPage(buf), (OffsetNumber) (tid & 0xFFFF));
	while (gone && (tuple = sift_hot_walk_next(&w)) != NULL)
	{
		HeapTupleData ht = {.t_data = tuple,.t_len = ItemIdGetLength(PageGetItemId(w.page, w.off)),.t_tableOid = RelationGetRelid(pr->heap)};

		if (HeapTupleHeaderXminCommitted(tuple) && (tuple->t_infomask & HEAP_XMAX_INVALID))
		{
			gone = false;
			break;
		}
		ItemPointerSet(&ht.t_self, blk, w.off);
		switch (HeapTupleSatisfiesVacuum(&ht, pr->oldest, buf))
		{
			case HEAPTUPLE_DEAD:
				xmax = InvalidTransactionId;
				break;
			case HEAPTUPLE_RECENTLY_DEAD:
				xmax = HeapTupleHeaderGetUpdateXid(ht.t_data);
				break;
			default:
				gone = false;
				break;
		}
	}
	if (gone)
		*rec = (SiftPendDelRec) {.tid = tid,.xmax = xmax,.cmax = 0};
	return gone;
}

typedef struct ProbeSpan
{
	int			start;
	int			count;
} ProbeSpan;

typedef struct ProbeStreamState
{
	const SiftProbeEntry *entries;
	int			n;
	int			pos;
} ProbeStreamState;

static BlockNumber
probe_stream_next(ReadStream *stream, void *cb_data, void *per_buf_data)
{
	ProbeStreamState *st = cb_data;

	if (st->pos >= st->n)
		return InvalidBlockNumber;
	{
		BlockNumber blk = (BlockNumber) (st->entries[st->pos].tid >> 16);
		int			start = st->pos;

		while (st->pos < st->n && (BlockNumber) (st->entries[st->pos].tid >> 16) == blk)
			st->pos++;
		if (per_buf_data != NULL)
			*((ProbeSpan *) per_buf_data) = (ProbeSpan) {.start = start,.count = st->pos - start};
		return blk;
	}
}

/* Filter out blocks beyond the VM cache that the heap visibility map reports all-visible before starting batched AIO. */
static int
filter_vm_overflow(SiftHeapProbe *pr, int n)
{
	Buffer		vm = InvalidBuffer;
	int			out = 0;

	if (pr->sift_table || pr->cached_blocks >= pr->vm_heap_blocks)
		return n;
	for (int i = 0, end; i < n; i = end)
	{
		BlockNumber blk = (BlockNumber) (pr->entries[i].tid >> 16);

		CHECK_FOR_INTERRUPTS();
		for (end = i + 1; end < n && (BlockNumber) (pr->entries[end].tid >> 16) == blk; end++)
			;
		if (blk >= pr->cached_blocks && blk < pr->vm_heap_blocks &&
			(visibilitymap_get_status(pr->heap, blk, &vm) & VISIBILITYMAP_ALL_VISIBLE) != 0)
		{
#ifdef SIFT_TESTING
			pr->vm_overflow_skips += (uint64) (end - i);
			pr->tids_vm_skipped += (uint64) (end - i);
#endif
			continue;
		}
		if (out != i)
		{
			for (int k = i; k < end; k++)
				pr->entries[out++] = pr->entries[k];
		}
		else
			out += end - i;
	}
	if (BufferIsValid(vm))
		ReleaseBuffer(vm);
	return out;
}

typedef struct ProbeXid
{
	bool		found;
	TransactionId xmin;
	CommandId	cmin;
	TransactionId xmax;
	CommandId	cmax;
} ProbeXid;

static ProbeXid
probe_xid(Relation heap, uint64 tid)
{
	ProbeXid	x = {0};

	x.found = sift_tbl_ops(heap)->row_ends(heap, tid, &x.xmin, &x.cmin, &x.xmax, &x.cmax);
	return x;
}

/* A deleter every snapshot has passed is settled. A newer one stays, so that snapshot still finds the row. */
static bool
row_gone(SiftHeapProbe *pr, uint64 tid, SiftPendDelRec *rec)
{
	ProbeXid	x = probe_xid(pr->heap, tid);
	TransactionId xmax = x.xmax;
	bool		recent;

	if (!x.found || !TransactionIdIsValid(xmax) || TransactionIdIsInProgress(xmax) || TransactionIdDidAbort(xmax))
		return false;
	if (TransactionIdIsCurrentTransactionId(xmax) && x.cmax >= GetCurrentCommandId(false))
		return false;
	recent = TransactionIdIsNormal(xmax) && !TransactionIdIsCurrentTransactionId(xmax) && !TransactionIdPrecedes(xmax, pr->oldest);
	*rec = (SiftPendDelRec) {.tid = tid,.xmax = recent ? xmax : InvalidTransactionId};
	return true;
}

bool
sift_heap_probe_ended(Relation heap, uint64 tid, TransactionId *xmin, CommandId *cmin, SiftPendDelRec *del)
{
	ProbeXid	x = probe_xid(heap, tid);

	if (!x.found || !TransactionIdIsNormal(x.xmax) || TransactionIdDidAbort(x.xmax))
		return false;
	*xmin = x.xmin;
	*cmin = TransactionIdIsCurrentTransactionId(x.xmin) ? x.cmin : 0;
	*del = (SiftPendDelRec) {.tid = tid,.xmax = x.xmax,.cmax = TransactionIdIsCurrentTransactionId(x.xmax) ? x.cmax : 0};
	return true;
}

/* A sift_table address is not a heap page: ReadBuffer and a HOT walk would call every live row gone. */
static void
probe_read_rows(SiftHeapProbe *pr, int keep, SiftHeapProbeDeadBatch apply, void *arg)
{
	int			hit_max,
				nhits = 0,
				cap = 0;
	SiftProbeDeadHit *hits = NULL;

	hit_max = (int) Max(64, Min(sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 8, 1) / sizeof(SiftProbeDeadHit),
								MaxAllocSize / sizeof(SiftProbeDeadHit)));
	for (int i = 0; i < keep;)
	{
		uint64		tid = pr->entries[i].tid;
		int			next = i + 1;
		SiftPendDelRec rec;

		CHECK_FOR_INTERRUPTS();
		while (next < keep && pr->entries[next].tid == tid)
			next++;
#ifdef SIFT_TESTING
		pr->tids_probed++;
#endif
		if (row_gone(pr, tid, &rec))
			for (int j = i; j < next; j++)
			{
				if (nhits == cap)
				{
					cap = (int) Min(Max(64, cap * 2), hit_max);
					/* check-memory: allow bounded by maint_mem / 8 */
					hits = hits != NULL ? repalloc(hits, (Size) cap * sizeof(SiftProbeDeadHit))
						: MemoryContextAlloc(pr->cx, (Size) cap * sizeof(SiftProbeDeadHit));
				}
				hits[nhits++] = (SiftProbeDeadHit) {.part_slot = pr->entries[j].part_slot,.rec = rec};
#ifdef SIFT_TESTING
				pr->dead_found++;
#endif
			}
		i = next;
		if (nhits >= hit_max)
		{
			apply(arg, hits, nhits);
			nhits = 0;
		}
	}
	if (nhits > 0)
		apply(arg, hits, nhits);
	if (hits != NULL)
		pfree(hits);
}

static void
probe_read_sorted(SiftHeapProbe *pr, int keep, SiftHeapProbeDeadBatch apply, void *arg)
{
	ProbeStreamState st;
	BufferAccessStrategy bas;
	ReadStream *rs;
	int			hit_max;
	SiftProbeDeadHit *hits = NULL;
	int			nhits = 0,
				cap = 0;

	if (keep == 0)
		return;
	if (pr->sift_table)
	{
		SIFT_TEST_GATE(sift_test_build_gate, 21);
		probe_read_rows(pr, keep, apply, arg);
		return;
	}
	st = (ProbeStreamState) {.entries = pr->entries,.n = keep,.pos = 0};
	bas = GetAccessStrategy(BAS_BULKREAD);
	rs = PROBE_IO_STREAM_ON
		? read_stream_begin_relation(READ_STREAM_MAINTENANCE | SIFT_READ_STREAM_BATCHING,
									 bas, pr->heap, MAIN_FORKNUM,
									 probe_stream_next, &st, sizeof(ProbeSpan))
		: NULL;
	hit_max = (int) Max(64, Min(sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 8, 1) / sizeof(SiftProbeDeadHit),
								MaxAllocSize / sizeof(SiftProbeDeadHit)));
	for (;;)
	{
		Buffer		buf;
		ProbeSpan	span = {0};

		CHECK_FOR_INTERRUPTS();
		if (rs != NULL)
		{
			void	   *per_buf = NULL;

			buf = read_stream_next_buffer(rs, &per_buf);
			if (!BufferIsValid(buf))
				break;
			span = *(const ProbeSpan *) per_buf;
		}
		else
		{
			BlockNumber blk = probe_stream_next(NULL, &st, &span);

			if (!BlockNumberIsValid(blk))
				break;
			buf = ReadBufferExtended(pr->heap, MAIN_FORKNUM, blk, RBM_NORMAL, bas);
		}
#ifdef SIFT_TESTING
		pr->heap_pages++;
#endif
		LockBuffer(buf, BUFFER_LOCK_SHARE);
		for (int i = span.start; i < span.start + span.count;)
		{
			uint64		tid = pr->entries[i].tid;
			int			next = i + 1;
			SiftPendDelRec rec;

			while (next < span.start + span.count && pr->entries[next].tid == tid)
				next++;
#ifdef SIFT_TESTING
			pr->tids_probed++;
#endif
			if (probe_gone(pr, buf, tid, &rec))
			{
				for (int j = i; j < next; j++)
				{
					if (nhits == cap)
					{
						cap = (int) Min(Max(64, cap * 2), hit_max);
						/* check-memory: allow bounded by maint_mem / 8 */
						hits = hits != NULL ? repalloc(hits, (Size) cap * sizeof(SiftProbeDeadHit))
							: MemoryContextAlloc(pr->cx, (Size) cap * sizeof(SiftProbeDeadHit));
					}
					hits[nhits++] = (SiftProbeDeadHit) {
						.part_slot = pr->entries[j].part_slot,
						.rec = rec,
					};
#ifdef SIFT_TESTING
					pr->dead_found++;
#endif
				}
			}
			i = next;
		}
		UnlockReleaseBuffer(buf);
		if (nhits >= hit_max)
		{
			apply(arg, hits, nhits);
			nhits = 0;
		}
	}
	if (rs != NULL)
		read_stream_end(rs);
	if (bas != NULL)
		FreeAccessStrategy(bas);
	if (nhits > 0)
		apply(arg, hits, nhits);
	if (hits != NULL)
		pfree(hits);
}

static void
reserve_probe_entries(SiftHeapProbe *pr)
{
	if (pr->entries == NULL)
	{
		/* check-memory: allow bounded by probe_batch_bytes (at most maint_mem / 4) */
		pr->entries = MemoryContextAlloc(pr->cx, (Size) pr->max_entries * sizeof(SiftProbeEntry));
	}
}

/* A full seal reads the index's whole TID stream in heap-page order, including when the sort spills. */
static void
probe_ordered(SiftHeapProbe *pr, SiftHeapProbeDeadBatch apply, void *arg)
{
	Datum		d;
	bool		isnull;
	int			n = 0;

	reserve_probe_entries(pr);
	tuplesort_performsort(pr->ordered);
	while (tuplesort_getdatum(pr->ordered, true, false, &d, &isnull, NULL))
	{
		const uint64 packed = (uint64) DatumGetInt64(d) ^ (UINT64CONST(1) << 63);

		pr->entries[n++] = (SiftProbeEntry) {.tid = packed >> 16,.part_slot = (uint16) packed};
		if (n == pr->max_entries)
		{
			probe_read_sorted(pr, n, apply, arg);
			n = 0;
		}
	}
	probe_read_sorted(pr, n, apply, arg);
	tuplesort_reset(pr->ordered);
	pr->ordered_pending = false;
}

void
sift_heap_probe_flush(SiftHeapProbe *pr, SiftHeapProbeDeadBatch apply, void *arg)
{
	if (pr->nentries == 0 && !pr->ordered_pending)
		return;
#ifdef SIFT_TESTING
	pr->batches++;
#endif
	if (pr->ordered_pending)
		probe_ordered(pr, apply, arg);
	else
	{
		probe_sort_entries(pr->entries, pr->nentries);
		probe_read_sorted(pr, filter_vm_overflow(pr, pr->nentries), apply, arg);
		pr->nentries = 0;
	}
}

void
sift_heap_probe_add(SiftHeapProbe *pr, uint64 tid, uint16 part_slot, SiftHeapProbeDeadBatch apply, void *arg)
{
	BlockNumber blk = (BlockNumber) (tid >> 16);

#ifdef SIFT_TESTING
	pr->tids_offered++;
#endif
	if (!pr->sift_table && blk < pr->cached_blocks && (pr->visible[blk / 8] & (1U << (blk % 8))) != 0)
	{
#ifdef SIFT_TESTING
		pr->tids_vm_skipped++;
#endif
		return;
	}
	if (pr->ordered != NULL)
	{
		const uint64 packed = (tid << 16) | part_slot;

		tuplesort_putdatum(pr->ordered, Int64GetDatum((int64) (packed ^ (UINT64CONST(1) << 63))), false);
		pr->ordered_pending = true;
		return;
	}
	reserve_probe_entries(pr);
	pr->entries[pr->nentries++] = (SiftProbeEntry) {
		.tid = tid,
		.part_slot = part_slot,
	};
	if (pr->nentries == pr->max_entries)
		sift_heap_probe_flush(pr, apply, arg);
}
