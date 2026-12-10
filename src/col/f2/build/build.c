#include "postgres.h"
#include <math.h>
#include "col/granule/granule.h"
#include "access/htup_details.h"
#include "access/table.h"
#include "access/tableam.h"
#include "access/xact.h"
#include "access/xlog.h"
#include "catalog/index.h"
#include "datatype/timestamp.h"
#include "executor/executor.h"
#include "storage/bufmgr.h"
#include "storage/fd.h"
#include "utils/timestamp.h"
#include "miscadmin.h"
#include "utils/snapmgr.h"
#include "utils/pg_lsn.h"

#include "col/f2/f2.h"
#include "table/dispatch.h"
#include "table/f2/row/state.h"
#include "col/f2/heap_probe.h"
#include "col/f2/lookup/decl.h"
#include "col/pg.h"
#include "col/f2/agg/colstat.h"
#include "col/f2/build/int.h"
#include "col/api/validate.h"
#include "col/f2/derived/derived.h"
#include "col/f2/build/par.h"
#include "col/f2/build/stage.h"
#include "col/f2/build/stream_write.h"
#include "col/f2/col_delta/idx.h"
#include "col/f2/connect.h"
#include "col/f2/compact/compact.h"
#include "col/f2/del/delete.h"
#include "col/f2/scope/hot_cache.h"
#include "col/f2/scope/scope.h"
#include "col/f2/store/store.h"
#include "col/f2/tier/host.h"
#include "col/f2/uniq/parts.h"
#include "col/f2/uniq/slab.h"
#include "col/f2/uniq/unique.h"
#include "col/f2/l0/stage.h"
#include "col/f2/rel_ops.h"
#include "col/f2/cache.h"
#include "col/f2/gbuf/gbuf.h"
#include "col/scope/scope.h"
#include "core/compat.h"
#include "core/dispatch.h"
#include "core/f2/fsm/fsm.h"
#include "core/f2/gate.h"
#include "core/f2/manifest/manifest.h"
#include "core/f2/progress.h"
#include "core/memtrack.h"
#include "core/maint/maint.h"
#include "core/maint/sched.h"
#include "core/page_io.h"
#include "core/shm/manifest.h"
#include "core/tempfile.h"
#include "core/visibility/visibility.h"
/* STOR[STOR-COL-02]: a run ends at its share of memory, at the whole granule that would overshoot it, or before rowbuf hits its row/element cap */
static bool
run_full(const BuildState *bs)
{
	const SiftRowBuf *rb = bs->rb;

	return sift_rowbuf_at_cap(rb, 0) || rb->mem_bytes >= bs->budget || (rb->n % sift_f2_granule_rows() == 0 && (double) rb->mem_bytes * (rb->n + sift_f2_granule_rows()) / rb->n > (double) bs->budget);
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
	const uint32 holdoff = InterruptHoldoffCount;

	if (bs->commit_lock != NULL)
		LWLockAcquire(bs->commit_lock, LW_EXCLUSIVE);
	PG_TRY();
	{
		commit_parts(bs, bs->written, bs->nwritten);
		bs->nwritten = 0;
	}
	PG_CATCH();
	{
		if (bs->commit_lock != NULL)
		{
			InterruptHoldoffCount = Max(InterruptHoldoffCount, holdoff + 1);
			LWLockRelease(bs->commit_lock);
		}
		PG_RE_THROW();
	}
	PG_END_TRY();
	if (bs->commit_lock != NULL)
		LWLockRelease(bs->commit_lock);
}

static void
commit_run_tail(BuildState *bs)
{
	const uint32 holdoff = InterruptHoldoffCount;

	if (bs->nended == 0)
		return;
	if (bs->commit_lock != NULL)
		LWLockAcquire(bs->commit_lock, LW_EXCLUSIVE);
	PG_TRY();
	{
		if (bs->nwritten > 0)
		{
			commit_parts(bs, bs->written, bs->nwritten);
			bs->nwritten = 0;
		}
		write_ended(bs);
	}
	PG_CATCH();
	{
		if (bs->commit_lock != NULL)
		{
			InterruptHoldoffCount = Max(InterruptHoldoffCount, holdoff + 1);
			LWLockRelease(bs->commit_lock);
		}
		PG_RE_THROW();
	}
	PG_END_TRY();
	if (bs->commit_lock != NULL)
		LWLockRelease(bs->commit_lock);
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
reset_rowbuf(BuildState *bs)
{
	Size		freed = bs->rb->mem_bytes;
	MemoryContext old;

	sift_rowbuf_free(bs->rb);
	sift_col_shred_reset_keys(sift_col_rel(bs->index)->shred);
	sift_mem_release_os(freed);
	old = MemoryContextSwitchTo(bs->cx);
	bs->rb = sift_rowbuf_new(&bs->f->spec);
	MemoryContextSwitchTo(old);
}

static SiftRowBuf *
build_new_rb(void *ctx pg_attribute_unused(), const SiftPartSpec *spec)
{
	return sift_rowbuf_new(spec);
}

static void
write_part_rb(BuildState *bs, SiftRowBuf *rb, uint32 flags)
{
	SiftColIn  *cols = palloc(bs->f->ncols * sizeof(SiftColIn));
	SiftRows	rows;

	sift_rowbuf_cluster(rb, &bs->f->spec, SIFT_BUILD_TIER);
	rows = sift_rowbuf_rows(rb, cols, &bs->f->spec);
	rows.part_flags = flags;
	rows.derived = &bs->derived;
	/* STOR[STOR-WAL-02]: enable bulk_tail on F2 build (32-page smgr_bulk_write; F6 CIC WAL 26.45 -> 26.43 B/row measured) */
	rows.bulk_tail = true;
	SIFT_INVARIANT(bs->nwritten < SIFT_PARTLIST_CAP, "a build commits its parts before the list of them is full");
	bs->written[bs->nwritten] = sift_part_write_rows(bs->index, (uint32) bs->splits[bs->range].id, next_gen(bs), SIFT_BUILD_LEVEL, SIFT_BUILD_TIER, &rows);
	bs->parts_written++;
	bs->tiny |= bs->written[bs->nwritten++].nbytes <= SIFT_PACKED_SLOT_MAX_BYTES;
	if (bs->nwritten == SIFT_PARTLIST_CAP)
		commit_written(bs);
}

static void
write_run(BuildState *bs)
{
	MemoryContext old;
	SiftCompactCut cut = sift_f2_rel_cut(bs->f);
	SiftEpochSink es;
	int64		single_ep = 0;

	if (bs->rb->n == 0)
		return;
	sift_f2_progress_phase(SIFT_F2_PHASE_WRITE);
	SIFT_F2_GATE(SIFT_F2_GATE_BUILD_WRITE);
	old = MemoryContextSwitchTo(bs->runcx);
	if (!bs->presorted)
		sift_rowbuf_sort(bs->rb, &bs->f->spec);
	if (cut.epoch_kind != SIFT_EPOCH_NONE && sift_epoch_cut_splits(&cut, &bs->f->spec) &&
		(sift_epoch_sink_init(&es, bs->runcx, 0), sift_epoch_split_rb(&cut, &bs->f->spec, bs->rb, &es, build_new_rb, bs, &single_ep)))
	{
		for (int b = 0; b < es.nbuckets; b++)
			if (es.items[b].rb != NULL && es.items[b].rb->n > 0)
			{
				write_part_rb(bs, es.items[b].rb, SIFT_PART_FLAG_BUILT | sift_epoch_part_flag(&cut, es.items[b].epoch_id));
				sift_rowbuf_free(es.items[b].rb);
			}
	}
	else
		write_part_rb(bs, bs->rb, SIFT_PART_FLAG_BUILT | (cut.epoch_kind != SIFT_EPOCH_NONE && sift_epoch_cut_splits(&cut, &bs->f->spec) ? sift_epoch_part_flag(&cut, single_ep) : 0));
	commit_run_tail(bs);
	{
		Size		run_freed = MemoryContextMemAllocated(bs->runcx, true);

		MemoryContextSwitchTo(old);
		MemoryContextReset(bs->runcx);
		reset_rowbuf(bs);
		sift_mem_release_os(run_freed);
	}
}

/*
 * The heap hands the build a row that is not alive (tupleIsAlive false: deleted, but by a transaction a snapshot of the build's may not see, or by this one) so that an older snapshot
 * that uses the index finds it. It is no frozen row: the row keeps the transaction that inserted it, and the transaction that deleted it is written as a delete of the part, which
 * every snapshot that sees that transaction commit takes the row out by. The address is the root of the row's HOT chain: the first version holds the inserter of the row, the last
 * one (the version the build was given) its deleter. The heap lets go of the page before it hands the row: a prune in between may have taken the chain, which then no snapshot
 * sees, and its slot may hold a row of its own. Such a row is not written (false). A format 2 sift_table address is a virtual block: unique and exclusion
 * builds read the inserter and the deleter from the row, and a settled delete (no normal deleter) is not written.
 */
static bool
read_ended(BuildState *bs, ItemPointer tid, TransactionId *xmin, CommandId *cmin, SiftPendDelRec *del)
{
	if (sift_tbl_is_f2(bs->heap))
	{
		uint64		addr = sift_f2_tid(tid);
		SiftRowState rs = sift_row_state_read(bs->heap, addr);

		if (!rs.found || !TransactionIdIsNormal(rs.xmax) || TransactionIdDidAbort(rs.xmax))
			return false;
		*xmin = rs.xmin;
		*cmin = TransactionIdIsCurrentTransactionId(*xmin) ? rs.cmin : 0;
		*del = (SiftPendDelRec) {.tid = addr,.xmax = rs.xmax,.cmax = TransactionIdIsCurrentTransactionId(rs.xmax) ? rs.cmax : 0};
		return true;
	}
	Buffer		buf = ReadBuffer(bs->heap, ItemPointerGetBlockNumber(tid));
	SiftHotWalk w;
	HeapTupleHeader first,
				last,
				next;
	bool		held;

	LockBuffer(buf, BUFFER_LOCK_SHARE);
	sift_hot_walk_begin(&w, BufferGetPage(buf), ItemPointerGetOffsetNumber(tid));
	first = sift_hot_walk_next(&w);
	for (last = first; first != NULL && (next = sift_hot_walk_next(&w)) != NULL;)
		last = next;
	held = first != NULL && !(last->t_infomask & HEAP_XMAX_INVALID) && !HEAP_XMAX_IS_LOCKED_ONLY(last->t_infomask);
	if (held)
	{
		*xmin = HeapTupleHeaderGetXmin(first);
		*cmin = TransactionIdIsCurrentTransactionId(*xmin) ? HeapTupleHeaderGetCmin(first) : 0;
		*del = (SiftPendDelRec) {.tid = sift_f2_tid(tid),.xmax = HeapTupleHeaderGetUpdateXid(last)};
		held = TransactionIdIsValid(del->xmax) && !TransactionIdDidAbort(del->xmax);
		del->cmax = TransactionIdIsCurrentTransactionId(del->xmax) ? HeapTupleHeaderGetCmax(last) : 0;
	}
	UnlockReleaseBuffer(buf);
	return held;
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

static void
flush_stage_work(BuildState *bs)
{
	Size		alloc_bytes;

	if (bs->rb == NULL || bs->rb->n == 0)
		return;
	alloc_bytes = bs->rb->mem_bytes;
	sift_f2_stage_flush_work(bs->stage, bs->rb, bs->ended, bs->nended);
	bs->nended = 0;
	sift_build_rowbuf_reset(bs->rb);
	sift_col_shred_reset_keys(sift_col_rel(bs->index)->shred);
	if (alloc_bytes > bs->rb->mem_bytes)
		sift_mem_release_os(alloc_bytes - bs->rb->mem_bytes);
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
	if (!tupleIsAlive && !read_ended(bs, tid, &xmin, &cmin, &del))
		return;
	add_row(bs, tid, values, isnull, xmin, cmin, del);
	MemoryContextReset(bs->rowcxt);
	bs->rows++;
	sift_f2_progress_row(&bs->tick);
	if (bs->stage != NULL)
	{
		if (sift_f2_stage_work_full(bs->stage, bs->rb))
			flush_stage_work(bs);
	}
	else if (run_full(bs))
	{
		write_run(bs);
		sift_f2_progress_phase(SIFT_F2_PHASE_SCAN);
	}
}

typedef uint8 BuildKey[SIFT_BOUND_BYTES];

static int
build_key_cmp(const void *a, const void *b)
{
	return memcmp(a, b, SIFT_BOUND_BYTES);
}

typedef struct BuildSample
{
	BuildState *bs;
	BuildKey   *split_keys;
	SiftRowBuf *rb;
	Size		rb_cap;
	int			n;
	int			cur_range;
	int			nranges;
	int			last_range;
	int			inversions;
	bool		boundary_inversion;
	BuildKey	last;
	IndexInfo  *info;
	EState	   *estate;
	ExprContext *econtext;
	ExprState  *qual;
} BuildSample;

static void
sample_cb(BuildSample *sample, ItemPointer tid, const Datum *values, const bool *isnull)
{
	BuildState *bs = sample->bs;
	SiftPartSpec spec = bs->f->spec;
	BuildKey	key;
	uint64		range_cap = (uint64) sample->rb_cap * (sample->cur_range + 1) / sample->nranges;

	if (sample->rb->mem_bytes < range_cap && !sift_rowbuf_at_cap(sample->rb, 0))
	{
		sift_f2_row(bs->index, bs->f, bs->rowcxt, tid, values, isnull, bs->cells, bs->elem, key);
		sift_rowbuf_add(sample->rb, sift_f2_tid(tid), FrozenTransactionId, 0, 0, key, bs->cells, (const SiftCell *const *) bs->elem);
	}
	else
		sift_f2_key_of(sift_col_rel(bs->index), bs->f, bs->cells, tid, values, isnull, key);
	if (sample->n > 0 && build_key_cmp(key, sample->last) < 0)
	{
		sample->inversions++;
		sample->boundary_inversion |= sample->last_range != sample->cur_range;
	}
	memcpy(sample->last, key, sizeof(key));
	sample->last_range = sample->cur_range;
	spec.nsort = 1;
	sift_row_key_prefix(&spec, bs->cells, sample->split_keys[sample->n++]);
	MemoryContextReset(bs->rowcxt);
}

static bool
sample_slot(TupleTableSlot *slot, int range, void *arg)
{
	BuildSample *sample = arg;
	Datum		values[INDEX_MAX_KEYS];
	bool		isnull[INDEX_MAX_KEYS];

	sample->econtext->ecxt_scantuple = slot;
	ResetExprContext(sample->econtext);
	if (!ExecQual(sample->qual, sample->econtext))
		return false;
	FormIndexDatum(sample->info, slot, sample->estate, values, isnull);
	sample->cur_range = range;
	sample_cb(sample, &slot->tts_tid, values, isnull);
	return true;
}

#ifdef SIFT_TESTING
static Size last_sample_bytes;
static XLogRecPtr last_build_init_lsn;

PG_FUNCTION_INFO_V1(sift_test_build_sample_bytes);

Datum
sift_test_build_sample_bytes(PG_FUNCTION_ARGS)
{
	PG_RETURN_INT64(last_sample_bytes);
}

PG_FUNCTION_INFO_V1(sift_test_build_init_lsn);

Datum
sift_test_build_init_lsn(PG_FUNCTION_ARGS)
{
	PG_RETURN_LSN(last_build_init_lsn);
}
#endif

static double
build_part_target_bytes(Size budget)
{
	return Min(SIFT_BUILD_TARGET_PART_BYTES, Max(SIFT_BUILD_PART_FLOOR_BYTES, (double) budget / 2.0));
}

static int
build_sample_capacity(double est_bytes, Size budget)
{
	double		part_target = build_part_target_bytes(budget);
	uint64		mem_cap = Max((uint64) 64, (uint64) (budget / (4 * sizeof(BuildKey))));
	uint64		max_cap = (uint64) SIFT_BUILD_MAX_PARTS * 2;
	uint64		want = SIFT_BUILD_SAMPLE_ROWS;
	double		est_parts = ceil(est_bytes / part_target);

	if (est_parts > (double) (SIFT_BUILD_SAMPLE_ROWS / 2))
	{
		uint64		scaled = est_parts >= (double) SIFT_BUILD_MAX_PARTS
			? max_cap
			: (uint64) est_parts * 2;

		want = Max(want, scaled);
	}
	return (int) Min(Min(want, max_cap), mem_cap);
}

static int
build_target_parts(double est_comp_bytes, double est_mem_bytes, double tuples, Size budget, int nparticipants, double mem_bpr, int capacity)
{
	double		part_target = build_part_target_bytes(budget);
	int			max_parts = (int) Min((Size) SIFT_BUILD_MAX_PARTS, Min((Size) (capacity / 2), MaxAllocSize / sizeof(SiftF2BuildRange)));
	int			target;

	if (max_parts < 2)
		return 1;
	target = (int) Min((double) max_parts, Max(2.0, ceil(est_comp_bytes / part_target)));
	if (nparticipants > 1 && tuples >= (double) nparticipants * sift_f2_granule_rows())
		target = Max(target, Min(nparticipants * 2, (int) Min((double) max_parts, tuples / sift_f2_granule_rows())));
	if (nparticipants > 1 && (double) budget < 2.0 * mem_bpr * sift_f2_granule_rows() &&
		tuples >= 2.0 * sift_f2_granule_rows())
		target = Max(target, Min((int) Min((double) max_parts, ceil(est_mem_bytes / ((double) budget * 0.9))),
								 (int) Min((double) max_parts, tuples / (sift_f2_granule_rows() / 2))));
	return Min(target, max_parts);
}

static SiftColSample
build_sample_plan(Relation heap, Size budget, bool concurrent)
{
	SiftColSample sample = {0};
	double		allvisfrac;
	BlockNumber toast_pages = 0;

	table_relation_estimate_size(heap, NULL, &sample.pages, &sample.tuples, &allvisfrac);
	sample.pages = RelationGetNumberOfBlocks(heap);
	if (OidIsValid(heap->rd_rel->reltoastrelid))
	{
		Relation	toast = table_open(heap->rd_rel->reltoastrelid, AccessShareLock);

		toast_pages = RelationGetNumberOfBlocks(toast);
		table_close(toast, AccessShareLock);
	}
	sample.capacity = build_sample_capacity(((double) sample.pages + toast_pages) * BLCKSZ, budget);
	sample.page_budget = concurrent ? Max(1, (BlockNumber) ((uint64) sample.pages * 7 / 100)) : sample.pages;
	sample.nranges = Min(sample.page_budget, SIFT_BUILD_SAMPLE_RANGES);
	return sample;
}

static void
build_ranges(BuildState *bs, IndexInfo *info, const SiftColSample *plan)
{
	double		tuples = plan->tuples;
	int			capacity = plan->capacity, target;
	MemoryContext sample_cx, old;
	BuildSample sample;
	double		mem_bpr,
				comp_bpr,
				est_mem_bytes,
				est_comp_bytes,
				total_work_budget,
				total_pool_cap,
				est_spill;
	Size		pool_cap;
	SiftF2BuildRange *splits;
	BuildKey   *bounds;
	Size		freed;

	if (sift_spec_int_keys(&bs->f->spec) == 0 || plan->pages == 0 || tuples < 2)
		return;
	sift_f2_progress_phase(SIFT_F2_PHASE_SAMPLE);
	sample_cx = sift_mem_allocset_create(bs->cx, "sift f2 build sample");
	old = MemoryContextSwitchTo(sample_cx);
	sample = (BuildSample) {
		.bs = bs,
		.split_keys = palloc((Size) capacity * sizeof(BuildKey)),
		.rb = sift_rowbuf_new(&bs->f->spec),
		.rb_cap = Min(bs->budget / 8, (Size) 32 << 20),
		.nranges = plan->nranges,
		.info = info,
		.estate = CreateExecutorState()
	};
	sample.econtext = GetPerTupleExprContext(sample.estate);
	sample.qual = ExecPrepareQual(info->ii_Predicate, sample.estate);
	sift_col_sample_visit(bs->heap, plan, sample_slot, &sample);
	FreeExecutorState(sample.estate);
	info->ii_ExpressionsState = NIL;
#ifdef SIFT_TESTING
	last_sample_bytes = MemoryContextMemAllocated(sample_cx, true);
#endif
	if (sample.rb->n > 0 && sample.n >= 2)
	{
		uint64		used_mem = sample.rb->mem_bytes - (uint64) (sample.rb->max - sample.rb->n) * sample.rb->row_slot_bytes;

		mem_bpr = Max(1.0, (double) used_mem / sample.rb->n);
		sift_rowbuf_sort(sample.rb, &bs->f->spec);
		comp_bpr = Max(1.0, (double) sift_f2_stage_measure_slice(sample.rb, &bs->f->spec) / sample.rb->n);
	}
	else
		mem_bpr = comp_bpr = 0;
	freed = sample.rb->mem_bytes;
	sift_rowbuf_free(sample.rb);
	sift_col_shred_reset_keys(sift_col_rel(bs->index)->shred);
	sift_mem_release_os(freed);
	if (mem_bpr == 0)
		goto done;
	est_mem_bytes = tuples * mem_bpr;
	est_comp_bytes = tuples * comp_bpr;
	bs->est_comp_bytes = est_comp_bytes;
	total_work_budget = Min((double) sift_mem_maint_kb() * 1024.0 * 0.75, (double) bs->budget * bs->nparticipants);
	if (est_mem_bytes <= total_work_budget)
		goto done;
	if (!sample.boundary_inversion && sample.inversions * 200 <= sample.n)
	{
#ifdef SIFT_TESTING
		sift_f2_build_stats_monotonic();
#endif
		goto done;
	}
	pool_cap = sift_f2_stage_pool_cap(bs->budget);
	total_pool_cap = Min((double) sift_mem_maint_kb() * 1024.0 * 0.75, (double) pool_cap * bs->nparticipants);
	est_spill = Max(0.0, est_comp_bytes * 1.25 + tuples * 3.0 - total_pool_cap); /* 3 B/row for TID and key deltas */
	if (temp_file_limit >= 0 && est_spill > (double) temp_file_limit * 1024.0)
		goto done;
	target = build_target_parts(est_comp_bytes * 0.70, est_mem_bytes, tuples, bs->budget, bs->nparticipants, mem_bpr, capacity);
	if (target < 2)
		goto done;
	bounds = palloc_array(BuildKey, target);
	qsort(sample.split_keys, sample.n, sizeof(BuildKey), build_key_cmp);
	for (int i = 1; i < target; i++)
	{
		const uint8 *key = sample.split_keys[(int) ((int64) i * sample.n / target)];
		const uint8 *prev = bs->ranges > 1 ? bounds[bs->ranges - 2] : sample.split_keys[0];

		if (build_key_cmp(key, prev) > 0)
			memcpy(bounds[bs->ranges++ - 1], key, SIFT_BOUND_BYTES);
	}
	if (bs->ranges > 1)
	{
		uint64		id = sift_manifest_split_empty(bs->index, bounds, bs->ranges - 1);

		splits = repalloc0((void *) bs->splits, sizeof(*splits), (Size) bs->ranges * sizeof(*splits));
		bs->splits = splits;
		for (int i = 1; i < bs->ranges; i++)
		{
			splits[i].id = id++;
			memcpy(splits[i].lo, bounds[i - 1], SIFT_BOUND_BYTES);
		}
	}
done:
	MemoryContextSwitchTo(old);
	MemoryContextDelete(sample_cx);
}

uint64
sift_f2_build_part_gen(SiftF2Build *bs, int range)
{
	if (bs->stage == NULL || bs->gens == NULL)
		return next_gen(bs);
	if (bs->range_gen_taken == NULL)
		bs->range_gen_taken = MemoryContextAllocZero(bs->cx, (Size) bs->ranges * sizeof(bool));
	if (bs->range_gen_taken[range])
		return sift_manifest_new_gen(bs->index, 1);
	bs->range_gen_taken[range] = true;
	return bs->gens->first + (uint64) range;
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
	bs->runcx = sift_mem_allocset_create(bs->cx, "sift f2 build run");
	sift_f2_build_refresh_budget(bs, nparticipants);
	return bs;
}

double
sift_f2_build_scan(SiftF2Build *bs, IndexInfo *info, TableScanDesc scan, bool progress, SortCoordinate sort)
{
	double		reltuples;
	if (progress && info->ii_Concurrent)
		scan = sift_f2_concurrent_build_scan(bs->heap, bs->index, scan);
	if (sort != NULL || sift_f2_build_needs_unique_sort(bs))
		bs->unique = sift_f2_unique_build_begin(bs->heap, bs->index, bs->nparticipants, sort);
	reltuples = table_index_build_scan(bs->heap, bs->index, info, true, progress, build_cb, bs, scan);
	if (bs->unique != NULL)
		sift_f2_unique_build_end(bs->unique, sort != NULL);
	bs->unique = NULL;
	sift_f2_progress_rows_flush(&bs->tick);
	if (bs->stage != NULL)
	{
		Size		rb_freed;

		flush_stage_work(bs);
		rb_freed = MemoryContextMemAllocated(bs->rb->cx, true);
		sift_rowbuf_free(bs->rb);
		bs->rb = NULL;
		sift_col_shred_reset_keys(sift_col_rel(bs->index)->shred);
		sift_mem_release_os(rb_freed);
		sift_f2_stage_scan_done(bs->stage);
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
sift_f2_build_share(SiftF2Build *bs, SiftF2BuildHand *hand, SiftF2BuildGens *gens, LWLock *commit_lock)
{
	bs->hand = hand;
	bs->gens = gens;
	bs->commit_lock = commit_lock;
}

void
sift_f2_build_commit_hands(SiftF2Build *leader, const SiftF2BuildHand *hands, int n)
{
	SiftPartDesc *all = palloc(n * sizeof(hands->parts));
	int			nall = 0;

	for (int i = 0; i < n; i++)
	{
		SIFT_INVARIANT(hands[i].n <= SIFT_PARTLIST_CAP, "parallel build participant %d left %u parts, more than a list holds", i, hands[i].n);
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

#ifdef SIFT_TESTING
int
sift_f2_build_parts_written(const SiftF2Build *bs)
{
	return bs->parts_written;
}

#endif

void
sift_f2_build_end(SiftF2Build *bs)
{
	Size		freed = bs->budget;

	sift_derived_list_view_end(&bs->derived);
	sift_f2_build_stage_end(bs);
	if (bs->rb != NULL)
	{
		freed += MemoryContextMemAllocated(bs->rb->cx, true);
		sift_rowbuf_free(bs->rb);
	}
	if (bs->runcx != NULL)
	{
		freed += MemoryContextMemAllocated(bs->runcx, true);
		MemoryContextDelete(bs->runcx);
	}
	if (bs->rowcxt != NULL)
		MemoryContextDelete(bs->rowcxt);
	sift_mem_release_os(freed);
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
	sift_tier_refs_forget(loc);
	sift_uniq_parts_forget(loc);
	sift_uniq_slab_forget(loc);
	sift_uniq_shm_release(loc);
	sift_scope_hot_cache_forget(loc);
}

#ifdef SIFT_TESTING
#include "storage/lmgr.h"

static bool last_cic_tail_held_sre = false;

PG_FUNCTION_INFO_V1(sift_test_f2_build_tail_held_sre);

Datum
sift_test_f2_build_tail_held_sre(PG_FUNCTION_ARGS)
{
	PG_RETURN_BOOL(last_cic_tail_held_sre);
}

/* The index a build of this backend runs for: none once every build ended, caught or not */
PG_FUNCTION_INFO_V1(sift_test_col_building);

Datum
sift_test_col_building(PG_FUNCTION_ARGS)
{
	PG_RETURN_OID(sift_col_building);
}
#endif

/* The build of the backend ended; unwind: in a PG_CATCH after sift_error_take, its files closed quietly */
static void
serial_end(SiftF2Build *bs, Oid outer, bool unwind)
{
	if (bs != NULL)
	{
		if (unwind)
			sift_derived_list_view_end(&bs->derived);
		sift_f2_build_abort_ranged(bs);
		sift_f2_build_drop(bs, unwind);
	}
	sift_col_building = outer;
}

IndexBuildResult *
sift_f2_ambuild(Relation heap, Relation index, IndexInfo *info)
{
	IndexBuildResult *res = palloc0(sizeof(IndexBuildResult));
	Oid			outer = sift_col_building;
	MemoryContext cx = CurrentMemoryContext;
	SiftF2Build *volatile bs = NULL;
	TimestampTz start = GetCurrentTimestamp();
	SiftF2Choices choices;
	bool		tiny;
	uint32		fused;

#ifdef SIFT_TESTING
	sift_f2_build_stats_reset();
	last_sample_bytes = 0;
#endif
	if (heap->rd_tableam != GetHeapamTableAmRoutine() && !sift_tbl_is_table(heap))
		ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("sift_col indexes require a heap table"),
						errhint("Index a heap table, or copy the rows into one with CREATE TABLE ... AS SELECT.")));
	info->ii_ParallelWorkers = sift_f2_build_workers(heap, info);
	sift_col_warn_f2_build_relopts(heap, index);
	sift_xact_touch();
	sift_f2_forget_file(index);
	sift_f2_schema_hash_forget(index);
	sift_f2_connect_resolve(heap, index);
	sift_scope_resolve(heap, index, false, info->ii_Concurrent ? SIFT_JOURNAL_DEFER : SIFT_JOURNAL_PLAIN);
	choices = sift_f2_choices(index);
	if (!info->ii_Concurrent && sift_f2_scoped(index))
		sift_scope_start(heap, index, true);
	sift_col_building = RelationGetRelid(index);
	PG_TRY();
	{
		Size		budget = sift_f2_build_budget(info->ii_ParallelWorkers + 1, index->rd_index->indisunique ? 2 : 1);
		SiftColSample plan = {0};
		MemoryContext sample_cx = sift_mem_allocset_create(cx, "sift f2 auto sample");
		MemoryContext old = MemoryContextSwitchTo(sample_cx);
		uint32		pending;

		if (sift_col_key_order_auto_pending(index) || choices.paths)
		{
			sift_f2_progress_phase(SIFT_F2_PHASE_SAMPLE);
			plan = build_sample_plan(heap, budget, info->ii_Concurrent);
			sift_col_sample_collect(heap, &plan, budget / 4);
		}
		pending = sift_f2_resolve_auto(heap, index, &plan);
		MemoryContextSwitchTo(old);
		SiftListLookupSource lookup = sift_list_lookup_source(index);
		sift_list_lookup_ddl(&lookup);
		bs = sift_f2_build_begin(heap, index, info->ii_ParallelWorkers + 1);
		bs->derived = sift_derived_list_prepare(index);
		sift_col_meta_init(index, SIFT_AM_COL, sift_col_track_on(index) ? SIFT_COMPAT_TRACK_DELETES : 0, sift_col_rel(index)->schema->hash, meta_flags(bs->f, pending));
		if (plan.rows == NULL && sift_spec_int_keys(&bs->f->spec) > 0)
			plan = build_sample_plan(heap, bs->budget, info->ii_Concurrent);
		build_ranges(bs, info, &plan);
		sift_mem_delete_release(sample_cx);
#ifdef SIFT_TESTING
		last_build_init_lsn = GetXLogInsertRecPtr();
#endif
		sift_f2_progress_heap(heap);
		sift_f2_progress_phase(SIFT_F2_PHASE_SCAN);
		if (!sift_f2_build_par(heap, index, info, bs, res))
		{
			sift_f2_build_refresh_budget(bs, 1);
			if (sift_f2_build_needs_stage(bs, info))
			{
				bool		direct_spill = sift_f2_stage_direct_spill(bs->est_comp_bytes, sift_f2_stage_pool_cap(bs->budget));

				sift_f2_build_stage_begin(bs, false, direct_spill, (Size) bs->est_comp_bytes, 0, 1, NULL, NULL, NULL, NULL
#ifdef SIFT_TESTING
										  ,&bs->stage_stats
#endif
				);
			}
			SIFT_F2_GATE(SIFT_F2_GATE_BUILD_SCAN);
			res->heap_tuples = sift_f2_build_scan(bs, info, NULL, true, NULL);
			if (bs->stage != NULL)
			{
				SiftP1WorkerSummary *p1 = sift_f2_stage_p1_summary(bs->stage);
				SiftBuildSharedCodecs *sc;

				sift_f2_stage_check_unique(bs->stage, bs);
				sift_f2_progress_phase(SIFT_F2_PHASE_WRITE);
				sc = sift_p1_build_shared_codecs(bs->f, SIFT_BUILD_TIER, &p1, NULL, NULL, 1);
				sift_f2_stage_set_shared_codecs(bs->stage, sc);
				sift_f2_build_fuse_begin(bs);
				(void) sift_f2_build_fuse_decide(bs, sc, 1);
				sift_f2_build_stage_merge(bs, NULL);
				(void) sift_f2_build_commit_ranged(bs);
				sift_f2_build_fuse_end(bs, true, info->ii_Concurrent);
			}
#ifdef SIFT_TESTING
			sift_f2_build_set_stats(&bs->stage_stats, bs->ranges, bs->parts_written, 0);
#endif
		}
	}
	PG_CATCH();
	{
		ErrorData  *e = sift_error_take(cx);

		serial_end(bs, outer, true);
		ReThrowError(e);
	}
	PG_END_TRY();
	serial_end(bs, outer, false);
	res->index_tuples += bs->rows;
	tiny = bs->tiny;
	fused = bs->scopes_fused;
	sift_f2_build_end(bs);
	if (sift_f2_scoped(index) && !IsBinaryUpgrade && sift_f2_scope_pending(index, fused) &&
		(!info->ii_Concurrent || sift_f2_scope_prebuildable(index)))
	{
		sift_f2_progress_scopes(heap, index);
		if (info->ii_Concurrent)
			sift_f2_scope_prebuild(heap, index, fused);
		else
			sift_f2_scope_build(heap, index, fused);
		sift_f2_progress_scopes_done(heap, index);
	}
	/* Finish index-local tail work before scope and tracking upgrade relation locks. */
	sift_fsm_mark_clean_init(index);
	if (tiny || sift_f2_scoped(index))
		(void) sift_compact_pack_tails(index);
	/* A standby skips the cut below. Retired pages of this new file would stay pending until it replays. */
	if (sift_maint_standby_blocks_tail())
		(void) sift_fsm_reclaim(index);
	(void) sift_fsm_tail_shrink(index, false);
#ifdef SIFT_TESTING
	if (info->ii_Concurrent)
		last_cic_tail_held_sre = CheckRelationLockedByMe(heap, ShareRowExclusiveLock, true);
#endif
	sift_f2_say_build(heap, index, start, res->index_tuples, choices);
	SIFT_TEST_GATE(sift_test_build_gate, 8);
	SIFT_F2_GATE(SIFT_COL_GATE_TAIL);
	if (info->ii_Concurrent && sift_f2_scoped(index))
		sift_scope_resolve(heap, index, true, SIFT_JOURNAL_EMPTY);
	sift_scope_start(heap, index, info->ii_Concurrent);
	if (sift_col_track_on(index) && !sift_col_track_awaits_update())
	{
		sift_f2_progress_phase(SIFT_F2_PHASE_TRACK);
		sift_f2_track_install(heap, index, info->ii_Concurrent);
		if (!info->ii_Concurrent)
			sift_f2_track_seal(heap, index);
	}
	sift_f2_connect_build(heap, index);
	if (!info->ii_Concurrent)
		sift_derived_request_for_base(index);
	sift_maint_record_build(RelationGetRelid(index));
	return res;
}

void
sift_f2_ambuildempty(Relation index)
{
	SiftF2Rel  *f = sift_f2_rel(index);
	uint32		pending = sift_col_rel(index)->paths_pending || sift_col_key_order_auto_pending(index) ? SIFT_META_FLAG_AUTO_PENDING : 0;

	sift_col_meta_init_fork(index, SIFT_AM_COL, sift_col_track_on(index) ? SIFT_COMPAT_TRACK_DELETES : 0, sift_col_rel(index)->schema->hash, meta_flags(f, pending));
}
