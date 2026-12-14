#include "postgres.h"
#include "core/bounds.h"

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
#include "col/f2/journal.h"
#include "col/f2/lookup/build.h"
#include "col/f2/lookup/sec.h"
#include "col/f2/preagg/am.h"
#include "col/f2/preagg/index_range.h"
#include "col/f2/proj/proj.h"
#include "core/f2/progress.h"
#include "core/maint/sched.h"
#include "core/memtrack.h"
#include "core/parbuild.h"

typedef struct DerivedParallel
{
	SiftParCommon common;
	Oid         base;
	Oid         refresh_heap;
	int         n;
	int         nranges;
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
		uint32      at;
		MemoryContext old;

		if (sift_maint_step_lock_waiter())
		{
			pg_atomic_write_u32(&sh->next, sh->n);
			break;
		}
		at = pg_atomic_fetch_add_u32(&sh->next, 1);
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
	base = sift_derived_base_of(w.heap, w.index, rel, sift_f2_store_open(rel));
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
	sift_phase_visit(sift_resource_id(col_derived_schedule, derived_parallel_build_visits, count));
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

	if (independent && n == 1 && parts->part.ngranules >= 2 && can_split(parts))
		range_spec = preagg;
	nworkers = Min(nworkers, range_spec != NULL ? (int) (parts->part.ngranules / 2) : n - 1);
	if (nworkers < 1)
		return false;
	if (refresh && snapshot == NULL)
		snapshot = ActiveSnapshotSet() ? GetActiveSnapshot() : GetTransactionSnapshot();
	const int nranges = range_spec != NULL ? nworkers + 1 : 0;
	uint64 record_cap = preagg != NULL && n > 1 ? n : 0;

	if (batched || (preagg != NULL && preagg->granularity == SIFT_PREAGG_GRANULE && n > 1))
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
