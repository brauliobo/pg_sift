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

#include "col/f2/compact/lineage.h"
#include "col/f2/derived/derived.h"
#include "col/f2/journal.h"
#include "col/f2/lookup/build.h"
#include "col/f2/lookup/sec.h"
#include "col/f2/part/format.h"
#include "col/f2/preagg/am.h"
#include "col/f2/preagg/index_range.h"
#include "col/f2/preagg/stats_test.h"
#include "col/f2/proj/proj.h"
#include "core/f2/progress.h"
#include "core/maint/sched.h"
#include "core/memtrack.h"
#include "core/parbuild.h"
#include "core/spool.h"

typedef struct DerivedParallel
{
	SiftParCommon common;
	Oid         base;
	Oid         refresh_heap;
	int         n;
	int         nranges;
	int         ndirty;
	int         npriors;
	Size        range_bytes;
	uint64      budget;
	uint32      record_cap;
	pg_atomic_uint32 nrecords;
	bool        has_lookup_view;
	bool        creating;
	bool        report_progress;
	SiftDerivedListStamps lookup_stamps;
	Size		lookup_probe_bytes;
	pg_atomic_uint32 next;
	pg_atomic_uint64 range_used;
	pg_atomic_uint64 rows_rescanned;
	pg_atomic_uint64 rows_copied;
	pg_atomic_uint64 granules_read;
	SharedFileSet files;
} DerivedParallel;

static inline Size
dirty_records_off(int n)
{
	return MAXALIGN((Size) n * sizeof(SiftDerivedSourcePart));
}

static inline Size
dirty_ranges_off(int n, uint32 record_cap)
{
	return dirty_records_off(n) + MAXALIGN((Size) record_cap * sizeof(SiftDerivedRecord));
}

static inline Size
dirty_priors_off(int n, uint32 record_cap, int ndirty)
{
	return dirty_ranges_off(n, record_cap) + MAXALIGN((Size) ndirty * sizeof(SiftPreaggDirtyRange));
}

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
	build->report_progress = sh->report_progress;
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
		const uint64 before_rescanned = build->base_rows_rescanned;
		const uint64 before_progress = build->progress_rows;

		old = MemoryContextSwitchTo(cx);
		ops->build_part(heap, index, base, spec, &parts[at], build);
		if (records != NULL)
			share_records(sh, records, build);
		MemoryContextSwitchTo(old);
		MemoryContextReset(cx);
		if (sh->creating)
			sift_f2_progress_part_done(index, parts[at].part.nrows);
		else if (sh->report_progress)
		{
			const uint64 decoded = build->base_rows_rescanned - before_rescanned;
			const uint64 reported = build->progress_rows - before_progress;

			if (decoded > reported)
				sift_derived_progress_rows(build, decoded - reported);
		}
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

static void
build_dirty_ranges(DerivedParallel *sh, const SiftDerivedSourcePart *parts,
				   const SiftPreaggDirtyRange *dirty, const SiftDerivedRecord *priors,
				   Relation heap, Relation index, const SiftDerivedBase *base,
				   const SiftPreaggIndexSpec *spec, SiftDerivedBuild *build, SiftDerivedRecord *records)
{
	MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift derived dirty range");
	const SiftDerivedLedger *saved_prev = build->previous;
	const bool	saved_no_yield = build->no_yield;

	build->budget = sh->budget;
	build->report_progress = sh->report_progress;
	build->no_yield = true;
	for (;;)
	{
		uint32		at;
		MemoryContext old;
		SiftDerivedLedger prior_ledger = {0};

		if (sift_maint_step_lock_waiter())
		{
			pg_atomic_write_u32(&sh->next, sh->ndirty);
			break;
		}
		at = pg_atomic_fetch_add_u32(&sh->next, 1);
		if (at >= sh->ndirty)
			break;
		const SiftPreaggDirtyRange *r = &dirty[at];
		const SiftDerivedSourcePart *part = &parts[r->part_idx];
		const uint64 before_rescanned = build->base_rows_rescanned;
		const uint64 before_progress = build->progress_rows;

		if (r->prior_idx >= 0)
		{
			prior_ledger.header.link_mode = SIFT_DERIVED_GRANULE_LINKS;
			prior_ledger.records = unconstify(SiftDerivedRecord *, &priors[r->prior_idx]);
			prior_ledger.n = 1;
			build->previous = &prior_ledger;
		}
		else
			build->previous = NULL;
		old = MemoryContextSwitchTo(cx);
		sift_preagg_build_range(heap, index, base, part, spec, r->first, r->end, build, NULL);
		if (records != NULL)
			share_records(sh, records, build);
		MemoryContextSwitchTo(old);
		MemoryContextReset(cx);
		build->previous = NULL;
		if (sh->report_progress)
		{
			const uint64 decoded = build->base_rows_rescanned - before_rescanned;
			const uint64 reported = build->progress_rows - before_progress;

			if (decoded > reported)
				sift_derived_progress_rows(build, decoded - reported);
		}
	}
	build->previous = saved_prev;
	build->no_yield = saved_no_yield;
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
	records = sh->ndirty > 0 ? (SiftDerivedRecord *) ((char *) w.parts + dirty_records_off(sh->n)) :
		sh->record_cap > 0 ? (SiftDerivedRecord *) ((SiftDerivedSourcePart *) w.parts + sh->n) : NULL;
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
			if (sh->ndirty > 0)
			{
				const SiftPreaggIndexSpec *spec = sift_derived_ops(w.index)->prepare(w.heap, w.index, &base, false);
				const SiftPreaggDirtyRange *dirty = (const SiftPreaggDirtyRange *) ((char *) w.parts + dirty_ranges_off(sh->n, sh->record_cap));
				const SiftDerivedRecord *priors = (const SiftDerivedRecord *) ((char *) w.parts + dirty_priors_off(sh->n, sh->record_cap, sh->ndirty));

				SIFT_INVARIANT(spec != NULL, "open the validated derived index specification in the build worker");
				build_dirty_ranges(sh, w.parts, dirty, priors, w.heap, w.index, &base, spec, build, records);
			}
			else if (sh->nranges > 0)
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
		{
			pg_atomic_fetch_add_u64(&sh->rows_rescanned, build->base_rows_rescanned);
			pg_atomic_fetch_add_u64(&sh->rows_copied, build->copied_rows);
			pg_atomic_fetch_add_u64(&sh->granules_read, build->granules_read);
		}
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
	int         nworkers = refresh ?
		((RELATION_IS_LOCAL(heap) || RELATION_IS_LOCAL(index)) ? 0 : max_parallel_maintenance_workers) :
		info->ii_ParallelWorkers;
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
	const uint64 share = sift_mem_par_budget(SIFT_BUDGET_MAINT_MEM, nworkers + 1, 1);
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
			sh->ndirty = 0;
			sh->npriors = 0;
			sh->range_bytes = range_bytes;
			sh->budget = share;
			sh->record_cap = record_cap;
			sh->has_lookup_view = lookup_view != NULL;
			sh->creating = !refresh;
			sh->report_progress = build->report_progress;
			if (lookup_view != NULL)
				sh->lookup_stamps = lookup_view->stamps;
			sh->lookup_probe_bytes = probe_bytes;
			if (probe_bytes > 0)
				memcpy(sh + 1, lookup_view->probe, probe_bytes);
			pg_atomic_init_u32(&sh->next, 0);
			pg_atomic_init_u32(&sh->nrecords, 0);
			pg_atomic_init_u64(&sh->range_used, 0);
			pg_atomic_init_u64(&sh->rows_rescanned, 0);
			pg_atomic_init_u64(&sh->rows_copied, 0);
			pg_atomic_init_u64(&sh->granules_read, 0);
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

static bool
part_has_lineage(Relation base_rel, const SiftDerivedSourcePart *s, const SiftDerivedLedger *previous)
{
	if (s->patched || s->part.dv_blk != InvalidBlockNumber || s->part.ndead != 0 || s->part.col_delta_nblocks != 0)
		return false;
	MemoryContext old = CurrentMemoryContext;
	MemoryContext tmp = sift_mem_allocset_create(old, "sift derived par lineage");
	SiftCompactLineageView lin;
	bool		has;

	MemoryContextSwitchTo(tmp);
	has = sift_compact_lineage_read_for_ledger(base_rel, sift_part_open_desc(base_rel, &s->part, s->part_id), previous, &lin);
	MemoryContextSwitchTo(old);
	MemoryContextDelete(tmp);
	return has;
}

static bool
launch_dirty_ranges(Relation heap, Relation index, const SiftDerivedBase *base,
					const SiftPreaggIndexSpec *spec, const SiftDerivedSourcePart *parts, int n,
					const SiftPreaggSplitOut *split, int nworkers, SiftDerivedBuild *build)
{
	const Oid	heapoid = RelationGetRelid(heap);
	const Oid	indexoid = RelationGetRelid(index);
	uint64		record_cap = 0;

	for (int i = 0; i < split->ndirty; i++)
		record_cap += Max(split->dirty[i].end - split->dirty[i].first, 1U);
	if (record_cap > MaxAllocSize / sizeof(SiftDerivedRecord))
		return false;
	const uint64 share = sift_mem_par_budget(SIFT_BUDGET_MAINT_MEM, nworkers + 1, 1);
	const Size	shared_bytes = dirty_priors_off(n, (uint32) record_cap, split->ndirty) +
		MAXALIGN((Size) split->npriors * sizeof(SiftDerivedRecord));
	Snapshot	snapshot = ActiveSnapshotSet() ? GetActiveSnapshot() : GetTransactionSnapshot();
	SiftParLeader *ldr;
	volatile bool live = false, entered = true;

	sift_f2_journal_flush();
	ldr = sift_par_enter(false);
	PG_TRY();
	{
		entered = sift_par_setup(ldr, "sift_derived_build_worker", nworkers, sizeof(DerivedParallel), shared_bytes, snapshot);
		if (entered)
		{
			DerivedParallel *sh = ldr->shared;
			SiftDerivedRecord *records = (SiftDerivedRecord *) ((char *) ldr->parts + dirty_records_off(n));
			SiftPreaggDirtyRange *dirty = (SiftPreaggDirtyRange *) ((char *) ldr->parts + dirty_ranges_off(n, (uint32) record_cap));
			SiftDerivedRecord *priors = (SiftDerivedRecord *) ((char *) ldr->parts + dirty_priors_off(n, (uint32) record_cap, split->ndirty));

			sh->common = (SiftParCommon) {InvalidOid, indexoid, false};
			sh->refresh_heap = heapoid;
			sh->base = RelationGetRelid(base->rel);
			sh->n = n;
			sh->nranges = 0;
			sh->ndirty = split->ndirty;
			sh->npriors = split->npriors;
			sh->range_bytes = 0;
			sh->budget = share;
			sh->record_cap = (uint32) record_cap;
			sh->has_lookup_view = false;
			sh->creating = false;
			sh->report_progress = build->report_progress;
			sh->lookup_probe_bytes = 0;
			pg_atomic_init_u32(&sh->next, 0);
			pg_atomic_init_u32(&sh->nrecords, 0);
			pg_atomic_init_u64(&sh->range_used, 0);
			pg_atomic_init_u64(&sh->rows_rescanned, 0);
			pg_atomic_init_u64(&sh->rows_copied, 0);
			pg_atomic_init_u64(&sh->granules_read, 0);
			memcpy(ldr->parts, parts, (Size) n * sizeof(*parts));
			memcpy(dirty, split->dirty, (Size) split->ndirty * sizeof(*dirty));
			if (split->npriors > 0)
				memcpy(priors, split->priors, (Size) split->npriors * sizeof(*priors));
			entered = false;
			live = entered = sift_par_launch(ldr, get_am_name(index->rd_rel->relam), index, nworkers, NULL);
			if (live)
			{
				const uint64 saved_budget = build->budget;

				build_dirty_ranges(sh, parts, dirty, priors, heap, index, base, spec, build, NULL);
				build->budget = saved_budget;
				sift_par_wait(ldr);
				collect_shared_records(sh, records, sift_derived_part_id(index), build);
				build->granules_read += pg_atomic_read_u64(&sh->granules_read);
				sift_derived_progress_copied(build, pg_atomic_read_u64(&sh->rows_copied));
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
	return live;
}

bool
sift_derived_parallel_refresh(Relation heap, Relation index, const SiftDerivedBase *base,
							  const SiftDerivedLedger *previous, const void *spec,
							  SiftSpool *sources, int n, uint64 cap, SiftMaintPhase phase,
							  const SiftDerivedResumeCursor *cursor, SiftDerivedBuild *build,
							  bool *more, bool *remaining_after,
							  SiftDerivedResumeCursor *next_cursor, bool *did_work)
{
	const SiftDerivedOps *ops = sift_derived_ops(index);
	const SiftPreaggIndexSpec *preagg = ops->kind == SIFT_AM_PREAGG ? spec : NULL;
	const bool	by_granule = preagg != NULL && preagg->granularity == SIFT_PREAGG_GRANULE;
	const bool	can_range_split = by_granule && preagg->lookup.decl == NULL;
	const int	max_workers = (RELATION_IS_LOCAL(heap) || RELATION_IS_LOCAL(index)) ? 0 : max_parallel_maintenance_workers;
	enum { PART_CLEAN = 0, PART_DIRTY = 1, PART_DEFERRED = 2 };

	if (max_workers < 1 || n == 0 || IsInParallelMode() || previous == NULL || previous->n == 0 ||
		(build->lookup_view != NULL && build->lookup_view->snapshot == NULL))
		return false;
	SiftDerivedSourcePart *parts = palloc_array(SiftDerivedSourcePart, n);
	uint8	   *state = palloc0_array(uint8, n);
	SiftPreaggSplitOut split = {0};
	SiftDerivedSourcePart *dirty_parts = NULL;
	int			ndirty_parts = 0, total_dirty = 0;
	uint64		dirty_bytes = 0, last_dirty_gen = 0;
	bool		deferred_before = false, deferred_after = false, ok = true;
	SiftDerivedResumeCursor mid_cursor = {0};

	sift_spool_read(sources, parts, (Size) n * sizeof(*parts));
	sift_spool_rewind(sources);
	if (!can_range_split)
		dirty_parts = palloc_array(SiftDerivedSourcePart, n);
	for (int i = 0; i < n && ok; i++)
	{
		const SiftDerivedSourcePart *s = &parts[i];
		int			pos = sift_derived_lower(previous, s->part.part_gen);
		SiftDerivedRecord item;
		const bool	has_old = pos < previous->n && sift_derived_get(previous, pos, &item)->link.src_gen == s->part.part_gen;
		const bool	covered = build->ledger.header.link_mode != SIFT_DERIVED_GRANULE_LINKS ||
			(has_old && sift_derived_granule_span(&item) > 0);
		const bool	unsettled = s->part.dv_blk != InvalidBlockNumber && !(s->part.flags & SIFT_PART_FLAG_DV_SETTLED);

		if (s->reuse)
		{
			state[i] = PART_CLEAN;
			continue;
		}
		total_dirty++;
		const bool	before_cur = cursor != NULL && sift_derived_cursor_before(cursor, s->part.part_gen);
		if (before_cur || mid_cursor.src_gen != 0 || (cap > 0 && dirty_bytes >= cap && ndirty_parts > 0))
		{
			if (!has_old || !covered)
				ok = false;
			else
			{
				state[i] = PART_DEFERRED;
				deferred_before |= before_cur;
				deferred_after |= !before_cur;
			}
			continue;
		}
		if (ops->merge_part != NULL && !has_old && part_has_lineage(base->rel, s, previous))
		{
			ok = false;
			break;
		}
		if (can_range_split)
		{
			const uint32 rg = (cursor != NULL && cursor->src_gen == s->part.part_gen) ? cursor->granule : 0;
			const int	prev_ndirty = split.ndirty;
			bool		prefix_stale = false;

			if (s->patched || unsettled)
			{
				ok = false;
				break;
			}
			sift_preagg_split_dirty_part(index, base, preagg, s, i, previous, rg, &prefix_stale, &split);
			deferred_before |= prefix_stale;
			if (cap > 0 && split.ndirty > prev_ndirty)
			{
				int			kept = prev_ndirty;

				for (int d = prev_ndirty; d < split.ndirty; d++)
				{
					const SiftPreaggDirtyRange rng = split.dirty[d];
					const uint64 rbytes = Max(UINT64_C(1), (s->part.nbytes * (uint64) (rng.end - rng.first)) / Max(s->part.ngranules, 1U));

					if (kept > 0 && (dirty_bytes >= cap || mid_cursor.src_gen != 0) && rng.prior_idx >= 0)
					{
						if (mid_cursor.src_gen == 0)
							mid_cursor = (SiftDerivedResumeCursor) {.src_gen = s->part.part_gen, .granule = rng.first};
						deferred_after = true;
						if (split.ndeferred == split.deferred_cap)
						{
							split.deferred_cap = Max(split.deferred_cap * 2, 16);
							split.deferred = split.deferred ? repalloc_array(split.deferred, SiftDerivedRecord, split.deferred_cap) :
								palloc_array(SiftDerivedRecord, split.deferred_cap);
						}
						split.deferred[split.ndeferred++] = split.priors[rng.prior_idx];
					}
					else if (mid_cursor.src_gen != 0)
					{
						ok = false;
						break;
					}
					else
					{
						split.dirty[kept++] = rng;
						dirty_bytes += rbytes;
					}
				}
				split.ndirty = kept;
			}
			else if (split.ndirty > prev_ndirty)
				dirty_bytes += s->part.nbytes;
			state[i] = PART_DIRTY;
			if (split.ndirty > prev_ndirty)
			{
				ndirty_parts++;
				last_dirty_gen = s->part.part_gen;
			}
		}
		else
		{
			if ((cursor != NULL && cursor->src_gen == s->part.part_gen && cursor->granule > 0) ||
				(preagg != NULL && (has_old || s->patched || unsettled)))
			{
				ok = false;
				break;
			}
			dirty_parts[ndirty_parts++] = *s;
			state[i] = PART_DIRTY;
			dirty_bytes += s->part.nbytes;
			last_dirty_gen = s->part.part_gen;
		}
	}
	bool		ran = false;

	if (ok && can_range_split && split.ndirty > 0)
	{
		while (split.ndirty < max_workers + 1)
		{
			int			best = -1;
			uint32		best_span = 1;

			for (int i = 0; i < split.ndirty; i++)
			{
				const uint32 span = split.dirty[i].end - split.dirty[i].first;

				if (span > best_span)
				{
					best_span = span;
					best = i;
				}
			}
			if (best < 0)
				break;
			const SiftPreaggDirtyRange orig = split.dirty[best];
			const uint32 mid = orig.first + (orig.end - orig.first) / 2;

			split.dirty[best].end = mid;
			if (split.ndirty == split.dirty_cap)
			{
				split.dirty_cap = Max(split.dirty_cap * 2, 16);
				split.dirty = repalloc_array(split.dirty, SiftPreaggDirtyRange, split.dirty_cap);
			}
			split.dirty[split.ndirty++] = (SiftPreaggDirtyRange) {orig.part_idx, mid, orig.end, orig.prior_idx};
		}
		const int	nworkers = Min(max_workers, split.ndirty - 1);

		if (nworkers >= 1)
		{
			sift_maint_stage(phase, 0, (uint64) total_dirty);
			ran = launch_dirty_ranges(heap, index, base, preagg, parts, n, &split, nworkers, build);
		}
	}
	else if (ok && !can_range_split && ndirty_parts >= 2)
	{
		sift_maint_stage(phase, 0, (uint64) total_dirty);
		ran = sift_derived_parallel_build(heap, index, base, NULL, dirty_parts, ndirty_parts, spec, build);
	}
	if (ran)
	{
		SiftDerivedLedger *l = &build->ledger;

		build->written_bytes += l->header.total_derived_bytes;
		build->rebuilt_batches += can_range_split ? (uint64) l->n : (uint64) ndirty_parts;
		for (int i = 0; i < n; i++)
		{
			if (state[i] == PART_CLEAN || state[i] == PART_DEFERRED)
			{
				int			ppos = sift_derived_lower(previous, parts[i].part.part_gen);

				sift_derived_carry_records(previous, &parts[i], &ppos, build);
				if (state[i] == PART_CLEAN)
				{
					build->reused_batches++;
					SIFT_PREAGG_STAT_ADD(summary_granules_reused, ops->kind == SIFT_AM_PREAGG ? parts[i].part.ngranules : 0);
				}
			}
		}
		for (int k = 0; k < split.ncarried; k++)
		{
			sift_derived_append_carried(build, &split.carried[k]);
			build->reused_batches++;
			sift_derived_progress_carried(build, split.carried[k].part.nrows);
			SIFT_PREAGG_STAT_ADD(summary_granules_reused, sift_derived_payload_range(&split.carried[k]).len);
		}
		for (int k = 0; k < split.ndeferred; k++)
			sift_derived_append(build, &split.deferred[k]);
		if (l->n > 0)
			qsort_arg(l->records, l->n, sizeof(*l->records), record_cmp, l);
		if (l->header.link_mode != SIFT_DERIVED_GRANULE_LINKS)
			for (int i = 1; i < l->n; i++)
				if (l->records[i - 1].link.src_gen == l->records[i].link.src_gen)
					l->header.link_mode = SIFT_DERIVED_MULTI_GEN;
		sift_maint_stage(phase, (uint64) ndirty_parts, (uint64) total_dirty);
		*did_work = true;
		*more = deferred_before || deferred_after;
		*remaining_after = deferred_after;
		if (mid_cursor.src_gen != 0)
			*next_cursor = mid_cursor;
		else if (deferred_after)
			*next_cursor = (SiftDerivedResumeCursor) {.src_gen = last_dirty_gen, .granule = 0};
	}
	if (split.carried) pfree(split.carried);
	if (split.deferred) pfree(split.deferred);
	if (split.dirty) pfree(split.dirty);
	if (split.priors) pfree(split.priors);
	if (dirty_parts) pfree(dirty_parts);
	pfree(state);
	pfree(parts);
	return ran;
}
