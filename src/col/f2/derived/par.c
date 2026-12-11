#include "postgres.h"

#include "access/genam.h"
#include "access/table.h"
#include "access/xact.h"
#include "common/int.h"
#include "optimizer/optimizer.h"
#include "storage/buffile.h"
#include "storage/sharedfileset.h"
#include "utils/rel.h"
#include "commands/defrem.h"
#include "utils/snapmgr.h"

#include "col/f2/derived/derived.h"
#include "col/f2/derived/span.h"
#include "col/f2/journal.h"
#include "col/f2/lookup/build.h"
#include "col/f2/lookup/sec.h"
#include "col/f2/preagg/am.h"
#include "col/f2/preagg/index_range.h"
#include "col/f2/proj/proj.h"
#include "core/f2/progress.h"
#include "core/memtrack.h"
#include "core/parbuild.h"

typedef struct DerivedParallel
{
	SiftParCommon common;
	Oid         base;
	Oid         refresh_heap;
	int         n;
	int         nranges;
	int         span_participants;
	uint64      span_granules;
	Size        range_bytes;
	uint64      budget;
	uint32      record_cap;
	pg_atomic_uint32 nrecords;
	bool        has_lookup_view;
	SiftDerivedListStamps lookup_stamps;
	Size		lookup_probe_bytes;
	pg_atomic_uint32 next;
	pg_atomic_uint64 range_used;
	pg_atomic_uint64 rows_rescanned;
	SharedFileSet files;
} DerivedParallel;

PGDLLEXPORT void sift_derived_build_worker(dsm_segment *seg, shm_toc *toc);

static void
share_records(DerivedParallel *sh, SiftDerivedRecord *records, SiftDerivedBuild *build)
{
	const uint32 n = build->ledger.n;
	const uint32 at = pg_atomic_fetch_add_u32(&sh->nrecords, n);

	SIFT_INVARIANT(at <= sh->record_cap && n <= sh->record_cap - at, "reserve derived ledger records for the build");
	if (n > 0)
		memcpy(records + at, build->ledger.records, n * sizeof(*records));
	build->ledger.n = 0;
}

static void
build_parts(DerivedParallel *sh, const SiftDerivedSourcePart *parts, Relation heap, Relation index,
			  const SiftDerivedBase *base, const void *spec, SiftDerivedBuild *build, SiftDerivedRecord *records)
{
	const SiftDerivedOps *ops = sift_derived_ops(index);
	MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift derived parallel part");

	build->budget = sh->budget;
	for (;;)
	{
		uint32      at = pg_atomic_fetch_add_u32(&sh->next, 1);
		MemoryContext old;

		if (at >= sh->n)
			break;
		old = MemoryContextSwitchTo(cx);
		ops->build_part(heap, index, base, spec, &parts[at], build);
		if (records != NULL)
			share_records(sh, records, build);
		MemoryContextSwitchTo(old);
		MemoryContextReset(cx);
		sift_f2_progress_part_done(index, parts[at].part.nrows);
	}
	MemoryContextDelete(cx);
}

static bool
can_split(const SiftDerivedSourcePart *part)
{
	return part->part.ngranules > 0 && !part->patched && part->part.dv_blk == InvalidBlockNumber;
}

typedef struct SpanPlan
{
	uint64	   *loads;
	int		   *owner;
	uint64		spanned;
} SpanPlan;

static int
least_loaded(const uint64 *loads, int participants)
{
	int at = 0;

	for (int p = 1; p < participants; p++)
		if (loads[p] < loads[at])
			at = p;
	return at;
}

/* Parts that cannot split first, largest first; the others in part order */
static int
span_order_cmp(const void *a, const void *b, void *arg)
{
	const SiftDerivedSourcePart *parts = arg;
	const int i = *(const int *) a;
	const int j = *(const int *) b;
	const bool split_i = can_split(&parts[i]);

	if (split_i != can_split(&parts[j]))
		return split_i ? 1 : -1;
	if (!split_i && parts[i].part.ngranules != parts[j].part.ngranules)
		return pg_cmp_u32(parts[j].part.ngranules, parts[i].part.ngranules);
	return pg_cmp_s32(i, j);
}

/*
 * Parts that cannot split go whole, largest first, each to the least loaded participant (LPT). A splittable part goes whole there
 * when that keeps it within cap; the granules of the others (owner -1) fill every participant to one level, at most the even share.
 * No participant passes cap unless the parts that cannot split do: then the bound is max(cap, (U + (P - 1) * u) / P) for P
 * participants, U granules in parts that cannot split and the largest such part of u (the last part placed on the most loaded
 * participant found it at most at the mean of the others). A single part over cap alone sets max(u, cap).
 */
static SpanPlan
plan_spans(const DerivedParallel *sh, const SiftDerivedSourcePart *parts)
{
	const int participants = sh->span_participants;
	SpanPlan plan = {palloc0_array(uint64, participants), palloc_array(int, sh->n), 0};
	int *order = palloc_array(int, sh->n);
	uint64 total = 0;

	for (int i = 0; i < sh->n; i++)
	{
		total += Max(parts[i].part.ngranules, 1);
		order[i] = i;
	}
	qsort_arg(order, sh->n, sizeof(*order), span_order_cmp, (void *) parts);

	const uint64 share = (total + participants - 1) / participants;
	const uint64 cap = Min((total + 1) / 2, share + share / 2);

	for (int k = 0; k < sh->n; k++)
	{
		const int i = order[k];
		const uint64 load = Max(parts[i].part.ngranules, 1);
		const int at = least_loaded(plan.loads, participants);

		plan.owner[i] = can_split(&parts[i]) && plan.loads[at] + load > cap ? -1 : at;
		if (plan.owner[i] < 0)
			plan.spanned += load;
		else
			plan.loads[at] += load;
	}
	pfree(order);
	return plan;
}

static void
build_span_parts(DerivedParallel *sh, const SiftDerivedSourcePart *parts, Relation heap, Relation index,
				 const SiftDerivedBase *base, const SiftPreaggIndexSpec *spec, SiftDerivedBuild *build,
				 SiftDerivedRecord *records, int who, MemoryContext cx)
{
	const SiftDerivedOps *ops = sift_derived_ops(index);
	SpanPlan plan = plan_spans(sh, parts);
	const SiftBuildSpan span = sift_build_span_level(plan.spanned, plan.loads, who, sh->span_participants);
	uint64 base_g = 0;
#ifdef SIFT_TESTING
	uint64 granules = 0;

	sift_test_granule_dir_loads = 0;
#endif

	for (int i = 0; i < sh->n; i++)
	{
		const SiftDerivedSourcePart *source = &parts[i];
		const SiftPartDesc *part = &source->part;
		const bool spanned = plan.owner[i] < 0;
		const uint64 part_base = base_g;
		const uint64 lo = Max(part_base, span.first);
		const uint64 hi = Min(part_base + part->ngranules, span.end);

		if (spanned)
			base_g += part->ngranules;
		if (spanned ? lo >= hi : plan.owner[i] != who)
			continue;

		MemoryContext old = MemoryContextSwitchTo(cx);

		if (spanned)
			sift_preagg_build_range(heap, index, base, source, spec, lo - part_base, hi - part_base, build, NULL);
		else
			ops->build_part(heap, index, base, spec, source, build);
#ifdef SIFT_TESTING
		granules += spanned ? hi - lo : part->ngranules;
#endif
		(void) sift_mem_used(build->mem);
		if (records != NULL)
			share_records(sh, records, build);
		MemoryContextSwitchTo(old);
		MemoryContextResetOnly(cx);
	}
	pfree(plan.loads);
	pfree(plan.owner);
#ifdef SIFT_TESTING
	elog(DEBUG1, "sift preagg build: participant granules = " UINT64_FORMAT ", directory loads = " UINT64_FORMAT ", peak bytes = %zu, budget = %zu",
		 granules, sift_test_granule_dir_loads, build->mem->peak_bytes, build->mem->budget);
#endif
}

/* The whole parts of a participant and its span of the granules of the spanned parts in order, each source part opened once */
static void
build_spans(DerivedParallel *sh, const SiftDerivedSourcePart *parts, Relation heap, Relation index,
			const SiftDerivedBase *base, const SiftPreaggIndexSpec *spec, SiftDerivedBuild *build,
			SiftDerivedRecord *records, int who)
{
	const uint64 budget = build->budget;
	MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift derived source part");
	SiftMemTracker *const mem = palloc0_object(SiftMemTracker);

	sift_mem_init_sub(mem, "preagg_par_build", cx, false, sh->budget);
	build->budget = sh->budget;
	build->mem = mem;
	PG_TRY();
	{
		build_span_parts(sh, parts, heap, index, base, spec, build, records, who, cx);
	}
	PG_FINALLY();
	{
		build->budget = budget;
		build->mem = NULL;
		sift_mem_end(mem);
		MemoryContextDelete(cx);
	}
	PG_END_TRY();
	pfree(mem);
}

static SiftPreaggRange *
range_headers(const DerivedParallel *sh, const SiftDerivedSourcePart *part)
{
	return (SiftPreaggRange *) ((SiftDerivedRecord *) (part + 1) + sh->record_cap);
}

static char *
range_buffer(const DerivedParallel *sh, const SiftPreaggRange *ranges)
{
	return (char *) (ranges + sh->nranges);
}

static uint64
reserve_range(DerivedParallel *sh, Size len)
{
	const uint64 bytes = MAXALIGN(len);
	uint64 off = pg_atomic_read_u64(&sh->range_used);

	do
	{
		if (bytes > sh->range_bytes - off)
			return UINT64_MAX;
	} while (!pg_atomic_compare_exchange_u64(&sh->range_used, &off, off + bytes));
	return off;
}

typedef struct RangeStage
{
	DerivedParallel *shared;
	SiftPreaggRange *ranges;
	uint32 first;
	uint32 end;
	int at;
} RangeStage;

static bool
stage_range(void *arg, const void *data, SiftPreaggRange range)
{
	const RangeStage *stage = arg;
	DerivedParallel *sh = stage->shared;
	const bool by_granule = sh->record_cap > 0;

	if (by_granule && (range.len == 0 || range.first != stage->first || range.ngranules != stage->end - stage->first))
		return false;
	if (range.len > 0)
	{
		range.format_flags = ((const SiftPreaggSecHdr *) data)->flags;
		range.buffer_offset = reserve_range(sh, range.len);
		if (range.buffer_offset != UINT64_MAX)
			memcpy(range_buffer(sh, stage->ranges) + range.buffer_offset, data, range.len);
		else if (by_granule)
			return false;
		else
		{
			BufFile *file = BufFileCreateFileSet(&sh->files.fs, psprintf("granules-%d", stage->at));

			BufFileWrite(file, (void *) data, range.len);
			BufFileExportFileSet(file);
			BufFileClose(file);
		}
	}
	stage->ranges[stage->at] = range;
	return true;
}

static void
build_range(DerivedParallel *sh, int at, const SiftDerivedSourcePart *part, Relation heap,
			Relation index, const SiftDerivedBase *base, const SiftPreaggIndexSpec *spec, SiftDerivedBuild *build)
{
	RangeStage stage = {sh, range_headers(sh, part),
		(uint64) at * part->part.ngranules / sh->nranges,
		(uint64) (at + 1) * part->part.ngranules / sh->nranges, at};
	const SiftPreaggRangeSink sink = {stage_range, &stage};

	build->budget = sh->budget;
	sift_preagg_build_range(heap, index, base, part, spec, stage.first, stage.end, build, &sink);
}

static void
build_worker_ranges(DerivedParallel *sh, const SiftDerivedSourcePart *part, Relation heap, Relation index,
					const SiftDerivedBase *base, SiftDerivedBuild *build, SiftDerivedRecord *records)
{
	const SiftDerivedOps *ops = sift_derived_ops(index);
	const SiftPreaggIndexSpec *spec = ops->prepare(heap, index, base, true);
	MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift derived granule range");

	for (;;)
	{
		const uint32 at = pg_atomic_fetch_add_u32(&sh->next, 1);
		MemoryContext old;

		if (at >= sh->nranges - 1)
			break;
		old = MemoryContextSwitchTo(cx);
		build_range(sh, at, part, heap, index, base, spec, build);
		if (records != NULL)
			share_records(sh, records, build);
		MemoryContextSwitchTo(old);
		MemoryContextReset(cx);
	}
	MemoryContextDelete(cx);
}

void
sift_derived_build_worker(dsm_segment *seg, shm_toc *toc)
{
	SiftParWorker w;
	DerivedParallel *sh;
	Relation    rel;
	SiftDerivedBase base;
	SiftDerivedBuild *build = palloc0(sizeof(*build));
	SiftDerivedRecord *records;
	BufFile    *file;

	sift_par_worker_begin(&w, toc);
	sh = w.shared;
	if (OidIsValid(sh->refresh_heap))
	{
		w.heaplock = AccessShareLock;
		w.heap = table_open(sh->refresh_heap, AccessShareLock);
	}
	rel = sh->base == RelationGetRelid(w.heap) ? w.heap : index_open(sh->base, AccessShareLock);
	base = sift_derived_base_of(w.heap, rel, sift_f2_store_open(rel));
	records = sh->record_cap > 0 ? (SiftDerivedRecord *) ((SiftDerivedSourcePart *) w.parts + sh->n) : NULL;
	if (records == NULL)
		SharedFileSetAttach(&sh->files, seg);
	sift_uncommitted_guard_init(&build->guard, w.index);
	if (sh->has_lookup_view)
	{
		build->lookup_view = MemoryContextAllocZero(build->guard.cx, sizeof(*build->lookup_view));
		build->lookup_view->snapshot = w.snapshot;
		build->lookup_view->stamps = sh->lookup_stamps;
		if (sh->lookup_probe_bytes > 0)
			build->lookup_view->probe = (const SiftDerivedLookupProbe *) (sh + 1);
		build->lookup_view->cx = build->guard.cx;
	}
	PG_TRY();
	{
		if (w.restored)
			PushActiveSnapshot(w.snapshot);
		PG_TRY(part);
		{
			if (sh->nranges > 0)
				build_worker_ranges(sh, w.parts, w.heap, w.index, &base, build, records);
			else
			{
				const void *spec = sift_derived_ops(w.index)->prepare(w.heap, w.index, &base, false);

				SIFT_INVARIANT(spec != NULL, "open the validated derived index specification in the build worker");
				if (sh->span_participants > 0)
					build_spans(sh, w.parts, w.heap, w.index, &base, spec, build, records, ParallelWorkerNumber + 1);
				else
					build_parts(sh, w.parts, w.heap, w.index, &base, spec, build, records);
			}
		}
		PG_FINALLY(part);
		{
			if (build->lookup_view != NULL)
			{
				sift_derived_list_view_end(build->lookup_view);
				build->lookup_view = NULL;
			}
			if (w.restored)
				PopActiveSnapshot();
		}
		PG_END_TRY(part);
		if (records != NULL || sh->nranges > 0)
			pg_atomic_fetch_add_u64(&sh->rows_rescanned, build->base_rows_rescanned);
		else
		{
			file = BufFileCreateFileSet(&sh->files.fs, psprintf("links-%d", ParallelWorkerNumber));
			BufFileWrite(file, &build->base_rows_rescanned, sizeof(build->base_rows_rescanned));
			BufFileWrite(file, &build->ledger.n, sizeof(build->ledger.n));
			if (build->ledger.n > 0)
				BufFileWrite(file, build->ledger.records, sizeof(*build->ledger.records) * build->ledger.n);
			BufFileExportFileSet(file);
			BufFileClose(file);
		}
		sift_uncommitted_guard_disarm(&build->guard);
	}
	PG_CATCH();
	{
		sift_uncommitted_guard_rethrow(&build->guard, false);
	}
	PG_END_TRY();
	if (rel != w.heap)
		index_close(rel, AccessShareLock);
	sift_par_worker_end(&w);
}

static void
collect_records(DerivedParallel *sh, int nworkers, uint32 part_id, SiftDerivedBuild *build)
{
	for (int i = 0; i < nworkers; i++)
	{
		BufFile    *file = BufFileOpenFileSet(&sh->files.fs, psprintf("links-%d", i), O_RDONLY, false);
		uint64      rows;
		int         n;

#ifdef SIFT_TESTING
		sift_f2_build_add_derived_temp(BufFileSize(file));
#endif
		BufFileReadExact(file, &rows, sizeof(rows));
		build->base_rows_rescanned += rows;
		BufFileReadExact(file, &n, sizeof(n));
		for (int j = 0; j < n; j++)
		{
			SiftDerivedRecord record;

			BufFileReadExact(file, &record, sizeof(record));
			sift_derived_append(build, &record);
			if (record.link.derived_gen != 0)
				sift_uncommitted_guard_track_part(&build->guard, &record.part, part_id);
		}
		BufFileClose(file);
	}
}

static void
collect_shared_records(DerivedParallel *sh, const SiftDerivedRecord *records, uint32 part_id, SiftDerivedBuild *build)
{
	const uint32 n = pg_atomic_read_u32(&sh->nrecords);

	build->base_rows_rescanned += pg_atomic_read_u64(&sh->rows_rescanned);
	for (uint32 i = 0; i < n; i++)
	{
		const SiftDerivedRecord *record = &records[i];

		sift_derived_append(build, record);
		if (record->link.derived_gen != 0)
			sift_uncommitted_guard_track_part(&build->guard, &record->part, part_id);
	}
}

typedef struct RangeRead
{
	DerivedParallel *shared;
	const SiftPreaggRange *ranges;
} RangeRead;

static const void *
read_range(const void *arg, int at)
{
	const RangeRead *input = arg;
	DerivedParallel *sh = input->shared;
	const SiftPreaggRange *range = &input->ranges[at];

	if (range->buffer_offset != UINT64_MAX)
		return range_buffer(sh, input->ranges) + range->buffer_offset;
	BufFile *file = BufFileOpenFileSet(&sh->files.fs, psprintf("granules-%d", at), O_RDONLY, false);
	/* check-memory: allow one preagg section bounded by SIFT_PAG_AGG_CAP */
	void *data = palloc(range->len);

	BufFileReadExact(file, data, range->len);
	BufFileClose(file);
	return data;
}

static void
collect_ranges(DerivedParallel *sh, const SiftDerivedSourcePart *part, Relation index,
			   const SiftPreaggIndexSpec *spec, SiftDerivedBuild *build)
{
	const SiftPreaggRange *ranges = range_headers(sh, part);
	const RangeRead input = {sh, ranges};

#ifdef SIFT_TESTING
	for (int i = 0; i < sh->nranges; i++)
		if (ranges[i].buffer_offset == UINT64_MAX)
			sift_f2_build_add_derived_temp(ranges[i].len);
#endif
	sift_preagg_write_ranges(index, part, spec, ranges, sh->nranges, read_range, &input, build);
	sift_f2_progress_part_done(index, part->part.nrows);
}

static int
record_cmp(const void *a, const void *b, void *ledger)
{
	return sift_derived_record_cmp(ledger, a, b);
}

bool
sift_derived_parallel_build(Relation heap, Relation index, const SiftDerivedBase *base, const IndexInfo *info,
							const SiftDerivedSourcePart *parts, int n, const void *spec, SiftDerivedBuild *build)
{
	const Oid heapoid = RelationGetRelid(heap);
	const Oid indexoid = RelationGetRelid(index);
	const bool refresh = info == NULL;
	const bool concurrent = !refresh && info->ii_Concurrent;
	const SiftDerivedOps *ops = sift_derived_ops(index);
	int         nworkers = refresh ? plan_create_index_workers(heapoid, indexoid) : info->ii_ParallelWorkers;
	const SiftPreaggIndexSpec *range_spec = NULL;
	SiftParLeader *ldr;
	SiftDerivedListBuildView *lookup_view = build->lookup_view;
	Snapshot snapshot = lookup_view != NULL ? lookup_view->snapshot : NULL;
	volatile bool live = false;
	volatile bool entered = true;

	if (nworkers < 1 || n == 0 || IsInParallelMode() || (lookup_view != NULL && snapshot == NULL))
		return false;
	const SiftPreaggIndexSpec *preagg = ops->kind == SIFT_AM_PREAGG ? spec : NULL;
	const bool batched = preagg != NULL && preagg->granularity == SIFT_PREAGG_GRANULE && preagg->lookup.decl == NULL;
	const bool independent = preagg != NULL && preagg->lookup.decl == NULL && preagg->dict_leaves == NULL;
	uint64 span_granules = 0;

	if (independent && n == 1 && parts->part.ngranules >= 2 && can_split(parts))
		range_spec = preagg;
	if (independent && batched && n > 1)
		for (int i = 0; i < n; i++)
			if (can_split(&parts[i]))
				span_granules += parts[i].part.ngranules;
	nworkers = Min(nworkers, range_spec != NULL ? (int) (parts->part.ngranules / 2) :
				   Max(n - 1, (int) Min(Max(span_granules, 1) - 1, INT_MAX)));
	if (nworkers < 1)
		return false;
	if (refresh && snapshot == NULL)
		snapshot = ActiveSnapshotSet() ? GetActiveSnapshot() : GetTransactionSnapshot();
	const int nranges = range_spec != NULL ? nworkers + 1 : 0;
	uint64 record_cap = preagg != NULL && n > 1 ? n : 0;

	if (batched)
	{
		record_cap = 0;
		for (int i = 0; i < n; i++)
			record_cap += Max(parts[i].part.ngranules, 1);
	}
	if (record_cap > MaxAllocSize / sizeof(SiftDerivedRecord))
		return false;
	const Size record_bytes = record_cap * sizeof(SiftDerivedRecord);
	const uint64 share = sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, nworkers + 1, 1);
	const Size range_bytes = nranges == 0 ? 0 : batched ? sift_preagg_batch_target(share) : Min(build->budget, SIFT_PAG_AGG_CAP);
	const Size shared_bytes = n * sizeof(*parts) + record_bytes + nranges * sizeof(SiftPreaggRange) + range_bytes;
	const Size probe_bytes = lookup_view != NULL ? lookup_view->probe_bytes : 0;

	sift_f2_journal_flush();
	ldr = sift_par_enter(concurrent);
	PG_TRY();
	{
		entered = sift_par_setup(ldr, "sift_derived_build_worker", nworkers, add_size(sizeof(DerivedParallel), probe_bytes), shared_bytes,
								 snapshot);
		if (entered)
		{
			DerivedParallel *sh = ldr->shared;
			SiftDerivedRecord *records = (SiftDerivedRecord *) ((SiftDerivedSourcePart *) ldr->parts + n);

			sh->common = (SiftParCommon) {refresh ? InvalidOid : heapoid, indexoid, concurrent};
			sh->refresh_heap = refresh ? heapoid : InvalidOid;
			sh->base = RelationGetRelid(base->rel);
			sh->n = n;
			sh->nranges = nranges;
			sh->span_participants = span_granules >= 2 ? nworkers + 1 : 0;
			sh->span_granules = span_granules;
			sh->range_bytes = range_bytes;
			sh->budget = share;
			sh->record_cap = record_cap;
			sh->has_lookup_view = lookup_view != NULL;
			if (lookup_view != NULL)
				sh->lookup_stamps = lookup_view->stamps;
			sh->lookup_probe_bytes = probe_bytes;
			if (probe_bytes > 0)
				memcpy(sh + 1, lookup_view->probe, probe_bytes);
			pg_atomic_init_u32(&sh->next, 0);
			pg_atomic_init_u32(&sh->nrecords, 0);
			pg_atomic_init_u64(&sh->range_used, 0);
			pg_atomic_init_u64(&sh->rows_rescanned, 0);
			if (record_cap == 0)
				SharedFileSetInit(&sh->files, ldr->pcxt->seg);
			memcpy(ldr->parts, parts, n * sizeof(*parts));
			if (nranges > 0)
				memset(range_headers(sh, ldr->parts), 0, nranges * sizeof(SiftPreaggRange));
			entered = false;
			live = entered = sift_par_launch(ldr, get_am_name(index->rd_rel->relam), index, nworkers, NULL);
			if (live)
			{
				if (range_spec != NULL)
				{
					const SiftDerivedSourcePart *shared_part = ldr->parts;
					MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift derived leader range");
					MemoryContext old = MemoryContextSwitchTo(cx);

					const uint64 budget = build->budget;

					build_range(sh, sh->nranges - 1, shared_part, heap, index, base, range_spec, build);
					build->budget = budget;
					MemoryContextSwitchTo(old);
					MemoryContextDelete(cx);
					sift_par_wait(ldr);
					if (record_cap > 0)
						collect_shared_records(sh, records, sift_derived_part_id(index), build);
					else
						build->base_rows_rescanned += pg_atomic_read_u64(&sh->rows_rescanned);
					collect_ranges(sh, shared_part, index, range_spec, build);
				}
				else if (sh->span_participants > 0)
				{
					const int launched = ldr->pcxt->nworkers_launched;

					build_spans(sh, parts, heap, index, base, preagg, build, NULL, 0);
					for (int who = launched + 1; who < sh->span_participants; who++)
						build_spans(sh, parts, heap, index, base, preagg, build, NULL, who);
					sift_par_wait(ldr);
					collect_shared_records(sh, records, sift_derived_part_id(index), build);
					for (int i = 0; i < n; i++)
						sift_f2_progress_part_done(index, parts[i].part.nrows);
				}
				else
				{
					build_parts(sh, parts, heap, index, base, spec, build, NULL);
					sift_par_wait(ldr);
					if (record_cap > 0)
						collect_shared_records(sh, records, sift_derived_part_id(index), build);
					else
						collect_records(sh, ldr->pcxt->nworkers_launched, sift_derived_part_id(index), build);
				}
#ifdef SIFT_TESTING
				sift_f2_build_set_derived_workers(ldr->pcxt->nworkers_launched);
#endif
			}
		}
	}
	PG_CATCH();
	{
		sift_fsm_note_orphans(&index->rd_locator);
		if (entered)
			sift_par_end(ldr);
		PG_RE_THROW();
	}
	PG_END_TRY();
	if (entered)
		sift_par_end(ldr);
	if (live)
	{
		SiftDerivedLedger *l = &build->ledger;

		if (l->n > 0)
			qsort_arg(l->records, l->n, sizeof(*l->records), record_cmp, l);
		if (l->header.link_mode != SIFT_DERIVED_GRANULE_LINKS)
			for (int i = 1; i < l->n; i++)
				if (l->records[i - 1].link.src_gen == l->records[i].link.src_gen)
					l->header.link_mode = SIFT_DERIVED_MULTI_GEN;
	}
	return live;
}
