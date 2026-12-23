#include "postgres.h"
#include "core/bounds.h"

#include "access/genam.h"
#include "access/parallel.h"
#include "access/table.h"
#include "access/xact.h"
#include "access/xlog.h"
#include "common/int.h"
#include "miscadmin.h"
#include "optimizer/optimizer.h"
#include "postmaster/autovacuum.h"
#include "storage/buffile.h"
#include "storage/sharedfileset.h"
#include "utils/rel.h"
#include "commands/defrem.h"
#include "utils/snapmgr.h"

#include "col/compress.h"
#include "col/f2/compact/lineage.h"
#include "col/f2/derived/derived.h"
#include "col/f2/derived/dirty_plan.h"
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
#include "core/test_phase.h"
#include "core/worker.h"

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
	bool        has_patched;
	bool        lookup_certified, lookup_cert_full;
	bool		creating;
	bool		report_progress;
	uint8		link_mode;
	SiftConnStamp certified_lookup[2];
	Size		lookup_view_bytes;
	pg_atomic_uint32 next;
	pg_atomic_uint64 range_used;
	pg_atomic_uint64 rows_rescanned;
	pg_atomic_uint64 rows_copied;
	pg_atomic_uint64 rows_carried;
	pg_atomic_uint64 granules_read;
	pg_atomic_uint64 bytes_decoded;
#ifdef SIFT_TESTING
	pg_atomic_uint64 test_summary_reused;
#endif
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

	const bool	saved_no_yield = build->no_yield;

	build->budget = sh->budget;
	build->report_progress = sh->report_progress && !IsParallelWorker();
	build->no_yield = true;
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
		sift_colz_cctx_release();
		sift_mem_trim_os();
		if (sh->creating)
			sift_f2_progress_part_done(index, parts[at].part.nrows);
		else if (sh->report_progress && !IsParallelWorker())
		{
			const uint64 decoded = build->base_rows_rescanned - before_rescanned;
			const uint64 reported = build->progress_rows - before_progress;

			if (decoded > reported)
				sift_derived_progress_rows(build, decoded - reported);
		}
	}
	build->no_yield = saved_no_yield;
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
		sift_colz_cctx_release();
		sift_mem_trim_os();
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
	const bool	by_granule = spec->granularity == SIFT_PREAGG_GRANULE || spec->lookup.decl != NULL;
	struct SiftJournalVerdict *verdict = sh->has_lookup_view ? sift_preagg_verdict(index) : NULL;

	build->budget = sh->budget;
	build->report_progress = sh->report_progress && !IsParallelWorker();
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
			prior_ledger.header.link_mode = build->ledger.header.link_mode;
			prior_ledger.records = unconstify(SiftDerivedRecord *, &priors[r->prior_idx]);
			prior_ledger.n = 1;
			prior_ledger.lookup_certified = sh->lookup_certified; prior_ledger.header.synced_base_manifest_version = sh->lookup_cert_full;
			memcpy(prior_ledger.certified_lookup, sh->certified_lookup, sizeof(sh->certified_lookup));
			prior_ledger.verdict = verdict;
			build->previous = &prior_ledger;
		}
		else
			build->previous = NULL;
		old = MemoryContextSwitchTo(cx);
		if (by_granule)
			sift_preagg_build_range(heap, index, base, part, spec, r->first, r->end, build, NULL);
		else
			sift_preagg_index_part(heap, index, base, spec, part, build);
		if (records != NULL)
			share_records(sh, records, build);
		MemoryContextSwitchTo(old);
		MemoryContextReset(cx);
		sift_colz_cctx_release();
		sift_mem_trim_os();
		build->previous = NULL;
#ifdef SIFT_TESTING
		if (IsParallelWorker())
			sift_test_phase_wait(SIFT_TEST_PHASE_DERIVED_RANGE_DONE);	/* a test cuts a worker short after a range it built */
#endif
		if (sh->report_progress && !IsParallelWorker())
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
	build->ledger.header.link_mode = sh->link_mode;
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
	if (sh->lookup_view_bytes > 0)
		build->lookup_view = sift_derived_list_view_unpack(sh + 1, sh->lookup_view_bytes,
														   w.snapshot, build->guard.cx);
	PG_TRY();
	{
		if (w.restored)
			PushActiveSnapshot(w.snapshot);
		PG_TRY(part);
		{
			if (sh->has_patched)
			{
				const SiftPlanSnapshot *wplan = sift_plan_cache_get(base.rel, build->guard.cx);

				sift_plan_ensure_hydrated(base.rel, &wplan, build->guard.cx);
				build->plan = wplan;
			}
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
			pg_atomic_fetch_add_u64(&sh->rows_carried, build->carried_rows);
			pg_atomic_fetch_add_u64(&sh->granules_read, build->granules_read);
			pg_atomic_fetch_add_u64(&sh->bytes_decoded, build->scanned_bytes);
#ifdef SIFT_TESTING
			pg_atomic_fetch_add_u64(&sh->test_summary_reused, (uint64) sift_preagg_refresh_stats.summary_granules_reused);
#endif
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

static bool
is_prior_payload(uint64 derived_gen, const SiftDerivedRecord *priors, int npriors)
{
	if (derived_gen == 0 || priors == NULL)
		return false;
	for (int i = 0; i < npriors; i++)
		if (priors[i].link.derived_gen == derived_gen)
			return true;
	return false;
}

static void
collect_shared_records(DerivedParallel *sh, const SiftDerivedRecord *records,
					   const SiftDerivedRecord *priors, int npriors,
					   uint32 part_id, SiftDerivedBuild *build)
{
	const uint32 n = pg_atomic_read_u32(&sh->nrecords);

	build->base_rows_rescanned += pg_atomic_read_u64(&sh->rows_rescanned);
#ifdef SIFT_TESTING
	SIFT_PREAGG_STAT_ADD(summary_granules_reused, pg_atomic_read_u64(&sh->test_summary_reused));
#endif
	for (uint32 i = 0; i < n; i++)
	{
		const SiftDerivedRecord *record = &records[i];

		if (is_prior_payload(record->link.derived_gen, priors, npriors))
			sift_derived_append_carried(build, record);
		else
		{
			sift_derived_append(build, record);
			if (record->link.derived_gen != 0)
				sift_uncommitted_guard_track_part(&build->guard, &record->part, part_id);
		}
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

static void
derived_par_init_shared(DerivedParallel *sh, Oid heapoid, Oid indexoid, bool concurrent, bool refresh,
						Oid base_oid, int n, int nranges, int ndirty, int npriors, Size range_bytes,
						uint64 budget, uint32 record_cap, bool has_patched, const SiftDerivedLedger *previous,
						const SiftDerivedBuild *build, const SiftDerivedListBuildView *lookup_view,
						Size view_bytes)
{
	sh->common = (SiftParCommon) {refresh ? InvalidOid : heapoid, indexoid, concurrent};
	sh->refresh_heap = refresh ? heapoid : InvalidOid;
	sh->base = base_oid;
	sh->n = n;
	sh->nranges = nranges;
	sh->ndirty = ndirty;
	sh->npriors = npriors;
	sh->range_bytes = range_bytes;
	sh->budget = budget;
	sh->record_cap = record_cap;
	sh->has_lookup_view = lookup_view != NULL;
	sh->has_patched = has_patched;
	sh->lookup_certified = previous != NULL && previous->lookup_certified; sh->lookup_cert_full = sh->lookup_certified && previous->header.synced_base_manifest_version != 0;
	if (sh->lookup_certified)
		memcpy(sh->certified_lookup, previous->certified_lookup, sizeof(sh->certified_lookup));
	sh->creating = !refresh;
	sh->report_progress = build->report_progress;
	sh->link_mode = build->ledger.header.link_mode;
	sh->lookup_view_bytes = view_bytes;
	if (view_bytes > 0)
		sift_derived_list_view_pack(lookup_view, sh + 1);
	pg_atomic_init_u32(&sh->next, 0);
	pg_atomic_init_u32(&sh->nrecords, 0);
	pg_atomic_init_u64(&sh->range_used, 0);
	pg_atomic_init_u64(&sh->rows_rescanned, 0);
	pg_atomic_init_u64(&sh->rows_copied, 0);
	pg_atomic_init_u64(&sh->rows_carried, 0);
	pg_atomic_init_u64(&sh->granules_read, 0);
	pg_atomic_init_u64(&sh->bytes_decoded, 0);
#ifdef SIFT_TESTING
	pg_atomic_init_u64(&sh->test_summary_reused, 0);
#endif
}

static inline bool
derived_par_setup(SiftParLeader *ldr, int nworkers, Size view_bytes, Size shared_bytes, Snapshot snapshot)
{
	return sift_par_setup(ldr, "sift_derived_build_worker", nworkers,
						  add_size(sizeof(DerivedParallel), view_bytes), shared_bytes, snapshot);
}

static void
derived_par_abort(Relation index, SiftParLeader *ldr, bool entered)
{
	sift_fsm_note_orphans(&index->rd_locator);
	if (entered)
		sift_par_end(ldr);
}

int
sift_derived_refresh_max_workers(Relation heap, Relation index)
{
	if (AmAutoVacuumWorkerProcess() || !IsUnderPostmaster || RecoveryInProgress() || IsInParallelMode() || IsParallelWorker() || IsSubTransaction() ||
		RELATION_IS_LOCAL(heap) || RELATION_IS_LOCAL(index) || max_parallel_workers <= 0 || max_parallel_maintenance_workers <= 0 ||
		(sift_worker_paced() && !sift_maint_async_enabled()))
		return 0;
	const int	rel_pw = RelationGetParallelWorkers(heap, -1);
	const int	cap = Min(max_parallel_maintenance_workers, max_parallel_workers);
	return rel_pw >= 0 ? Min(rel_pw, cap) : cap;
}

bool
sift_derived_parallel_build(Relation heap, Relation index, const SiftDerivedBase *base, const IndexInfo *info,
							const SiftDerivedSourcePart *parts, int n, const void *spec, SiftDerivedBuild *build)
{
	sift_phase_visit(sift_resource_id(col_derived_schedule, derived_parallel_build_visits, count));
	const Oid heapoid = RelationGetRelid(heap), indexoid = RelationGetRelid(index);
	const bool refresh = info == NULL, concurrent = !refresh && info->ii_Concurrent;
	const SiftDerivedOps *ops = sift_derived_ops(index);
	int         nworkers = refresh ? sift_derived_refresh_max_workers(heap, index) : info->ii_ParallelWorkers;
	const SiftPreaggIndexSpec *range_spec = NULL;
	SiftParLeader *ldr;
	SiftDerivedListBuildView *lookup_view = build->lookup_view;
	Snapshot snapshot = lookup_view != NULL ? lookup_view->snapshot : NULL;
	volatile bool live = false, entered = true;

	if (nworkers < 1 || n == 0 || IsInParallelMode() || (lookup_view != NULL && snapshot == NULL))
		return false;
	const SiftPreaggIndexSpec *preagg = ops->kind == SIFT_AM_PREAGG ? spec : NULL;
	const bool batched = preagg != NULL && preagg->granularity == SIFT_PREAGG_GRANULE && preagg->lookup.decl == NULL;
	const bool independent = preagg != NULL && preagg->lookup.decl == NULL && preagg->dict_leaves == NULL;

	if (independent && n == 1 && parts->part.ngranules >= 2 && can_split(parts))
		range_spec = preagg;
	nworkers = Min(nworkers, range_spec != NULL ? (int) (parts->part.ngranules / 2) : n - 1);
	if (nworkers < 1) return false;
	if (refresh && snapshot == NULL) snapshot = ActiveSnapshotSet() ? GetActiveSnapshot() : GetTransactionSnapshot();
	const int nranges = range_spec != NULL ? nworkers + 1 : 0;
	uint64 record_cap = preagg != NULL && n > 1 ? n : 0;

	if (batched || (preagg != NULL && (preagg->granularity == SIFT_PREAGG_GRANULE || preagg->lookup.decl != NULL) && n > 1))
	{
		record_cap = 0;
		for (int i = 0; i < n; i++)
			record_cap += Max(parts[i].part.ngranules, 1);
	}
	if (record_cap > MaxAllocSize / sizeof(SiftDerivedRecord)) return false;
	const Size record_bytes = record_cap * sizeof(SiftDerivedRecord);
	const uint64 share = sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, nworkers + 1, 1);
	const Size range_bytes = nranges == 0 ? 0 : batched ? sift_preagg_batch_target(share) : Min(build->budget, SIFT_PAG_AGG_CAP);
	const Size shared_bytes = n * sizeof(*parts) + record_bytes + nranges * sizeof(SiftPreaggRange) + range_bytes;
	const Size view_bytes = sift_derived_list_view_pack_size(lookup_view);

	sift_f2_journal_flush();
	ldr = sift_par_enter(concurrent);
	PG_TRY();
	{
		entered = derived_par_setup(ldr, nworkers, view_bytes, shared_bytes, snapshot);
		if (entered)
		{
			DerivedParallel *sh = ldr->shared;
			SiftDerivedRecord *records = (SiftDerivedRecord *) ((SiftDerivedSourcePart *) ldr->parts + n);

			derived_par_init_shared(sh, heapoid, indexoid, concurrent, refresh, RelationGetRelid(base->rel),
									n, nranges, 0, 0, range_bytes, share, (uint32) record_cap, false, NULL,
									build, lookup_view, view_bytes);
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
						collect_shared_records(sh, records, NULL, 0, sift_derived_part_id(index), build);
					else
						build->base_rows_rescanned += pg_atomic_read_u64(&sh->rows_rescanned);
					collect_ranges(sh, shared_part, index, range_spec, build);
				}
				else
				{
					build_parts(sh, parts, heap, index, base, spec, build, NULL);
					sift_par_wait(ldr);
					if (record_cap > 0)
						collect_shared_records(sh, records, NULL, 0, sift_derived_part_id(index), build);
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
		derived_par_abort(index, ldr, entered);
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
launch_dirty_ranges(Relation heap, Relation index, const SiftDerivedBase *base,
					const SiftPreaggIndexSpec *spec, const SiftDerivedLedger *previous,
					const SiftDerivedSourcePart *parts, int n,
					const SiftPreaggSplitOut *split, bool has_patched, int nworkers, SiftDerivedBuild *build)
{
	const Oid	heapoid = RelationGetRelid(heap);
	const Oid	indexoid = RelationGetRelid(index);
	SiftDerivedListBuildView *lookup_view = build->lookup_view;
	const Size	view_bytes = sift_derived_list_view_pack_size(lookup_view);
	uint64		record_cap = 0;

	for (int i = 0; i < split->ndirty; i++)
		record_cap += Max(split->dirty[i].end - split->dirty[i].first, 1U);
	if (record_cap > MaxAllocSize / sizeof(SiftDerivedRecord))
		return false;
	const uint64 share = sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, nworkers + 1, 1);
	const Size	shared_bytes = dirty_priors_off(n, (uint32) record_cap, split->ndirty) +
		MAXALIGN((Size) split->npriors * sizeof(SiftDerivedRecord));
	Snapshot	snapshot = lookup_view != NULL ? lookup_view->snapshot :
		(ActiveSnapshotSet() ? GetActiveSnapshot() : GetTransactionSnapshot());
	SiftParLeader *ldr;
	volatile bool live = false, entered = true;

	sift_f2_journal_flush();
	ldr = sift_par_enter(false);
	PG_TRY();
	{
		entered = derived_par_setup(ldr, nworkers, view_bytes, shared_bytes, snapshot);
		if (entered)
		{
			DerivedParallel *sh = ldr->shared;
			SiftDerivedRecord *records = (SiftDerivedRecord *) ((char *) ldr->parts + dirty_records_off(n));
			SiftPreaggDirtyRange *dirty = (SiftPreaggDirtyRange *) ((char *) ldr->parts + dirty_ranges_off(n, (uint32) record_cap));
			SiftDerivedRecord *priors = (SiftDerivedRecord *) ((char *) ldr->parts + dirty_priors_off(n, (uint32) record_cap, split->ndirty));

			derived_par_init_shared(sh, heapoid, indexoid, false, true, RelationGetRelid(base->rel),
									n, 0, split->ndirty, split->npriors, 0, share, (uint32) record_cap,
									has_patched, previous, build, lookup_view, view_bytes);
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
#ifdef SIFT_TESTING
				sift_test_phase_wait(SIFT_TEST_PHASE_DERIVED_COLLECT);
#endif
				collect_shared_records(sh, records, split->priors, split->npriors, sift_derived_part_id(index), build);
				build->granules_read += pg_atomic_read_u64(&sh->granules_read);
				build->scanned_bytes += pg_atomic_read_u64(&sh->bytes_decoded);
				sift_derived_progress_copied(build, pg_atomic_read_u64(&sh->rows_copied));
				sift_derived_progress_carried(build, pg_atomic_read_u64(&sh->rows_carried));
				sift_derived_progress_rows(build, pg_atomic_read_u64(&sh->rows_rescanned));
#ifdef SIFT_TESTING
				sift_f2_build_set_derived_workers(ldr->pcxt->nworkers_launched);
#endif
			}
		}
	}
	PG_CATCH();
	{
		derived_par_abort(index, ldr, entered);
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
							  const SiftDerivedDirtyPlan *dplan, uint64 cap, bool building, SiftMaintPhase phase,
							  SiftDerivedBuild *build, bool *more,
							  SiftDerivedResumeCursor *next_cursor, bool *did_work,
							  uint16 *defer_reasons)
{
	const SiftDerivedOps *ops = sift_derived_ops(index);
	const SiftPreaggIndexSpec *preagg = ops->kind == SIFT_AM_PREAGG ? spec : NULL;
	const bool	by_granule = preagg != NULL && (preagg->granularity == SIFT_PREAGG_GRANULE || preagg->lookup.decl != NULL);
	const bool	part_preagg = preagg != NULL && preagg->granularity == SIFT_PREAGG_PART;
	const bool	can_range_split = by_granule || part_preagg;
	const int	n = dplan->nparts, max_workers = sift_derived_refresh_max_workers(heap, index);
	const int	par_min = building ? max_workers + 1 : 1;

	if (max_workers < 1 || n == 0 || IsInParallelMode() || previous == NULL || previous->n == 0 ||
		dplan->cursor.granule > 0 || (build->lookup_view != NULL && build->lookup_view->snapshot == NULL))
		return false;
	SiftDerivedSourcePart *parts = palloc_array(SiftDerivedSourcePart, n);
	uint8	   *state = palloc0_array(uint8, n);
	SiftPreaggSplitOut split = {0};
	SiftDerivedSourcePart *dirty_parts = NULL;
	int			ndirty_parts = 0, total_dirty = 0;
	uint64		admitted_bytes = 0, last_dirty_gen = 0;
	bool		deferred_before = false, deferred_after = false, deferred_target = false, ok = true, has_patched = false;

	if (!can_range_split)
		dirty_parts = palloc_array(SiftDerivedSourcePart, n);
	for (int i = 0; i < n && ok; i++)
	{
		const SiftDerivedPartPlan *pp = &dplan->parts[i];
		const SiftDerivedSourcePart *s = &pp->source;
		const SiftDerivedPartDisp disp =
			sift_derived_part_disp(pp, cap > 0 && admitted_bytes >= cap && ndirty_parts >= par_min, defer_reasons);

		parts[i] = *s;
		state[i] = (uint8) disp;
		if (disp == SIFT_DPART_CLEAN_CARRY || disp == SIFT_DPART_UNSETTLED_CARRY)
			continue;
		if (pp->before_cursor || pp->after_target)
		{
			deferred_before |= pp->before_cursor;
			deferred_target |= pp->after_target;
			continue;
		}
		total_dirty++;
		if (disp == SIFT_DPART_DEFERRED_CARRY || disp == SIFT_DPART_DEFERRED_PENDING)
		{
			deferred_after = true;
			continue;
		}
		if (disp == SIFT_DPART_LINEAGE)
			continue;
		has_patched |= s->patched;
		if (by_granule)
		{
			if (sift_derived_part_needs_repack(previous, s->part.part_gen))
			{
				ok = false;
				break;
			}
			sift_derived_split_dirty_part(base->rel, pp, i, previous, preagg != NULL ? preagg->att_bloom : 0, &split);
		}
		else if (part_preagg && !(build->ledger.header.link_mode == SIFT_DERIVED_GRANULE_LINKS && pp->has_old))
			sift_derived_split_add_part(pp, i, previous, &split);
		else
		{
			if (preagg != NULL && pp->has_old)
			{
				ok = false;
				break;
			}
			dirty_parts[ndirty_parts++] = *s;
		}
		admitted_bytes += sift_derived_part_admit_bytes(pp);
		last_dirty_gen = s->part.part_gen;
		if (can_range_split)
			ndirty_parts++;
	}
	bool		ran = false;
	if (ok && can_range_split && split.ndirty > 0 && (!by_granule || dplan->candidate_granules >= 2))
	{
		if (by_granule)
			sift_derived_split_bisect(&split, dplan->parts, max_workers + 1);
		const int	nworkers = Min(max_workers, split.ndirty - 1);

		if (nworkers >= 1)
		{
			sift_maint_stage(phase, 0, (uint64) total_dirty);
			ran = launch_dirty_ranges(heap, index, base, preagg, previous, parts, n, &split, has_patched, nworkers, build);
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
		SiftDerivedResumeCursor lineage_cursor = {0};
		SiftSpool  *pending = NULL;
		bool		lineage_yielded = false, lineage_more = false, lineage_deferred = false;
		const bool	gran_links = l->header.link_mode == SIFT_DERIVED_GRANULE_LINKS;

		build->rebuilt_batches += can_range_split ? (uint64) l->n : (uint64) ndirty_parts;
		build->written_bytes += build->source_written_bytes;
		build->source_written_bytes = 0;
		for (int i = 0; i < n; i++)
		{
			const SiftDerivedPartDisp disp = (SiftDerivedPartDisp) state[i];

			if (disp != SIFT_DPART_LINEAGE && disp != SIFT_DPART_REBUILD)
			{
				const SiftDerivedRecord *old = (disp == SIFT_DPART_UNSETTLED_CARRY && dplan->parts[i].has_old) ?
					sift_derived_record(previous, parts[i].part.part_gen) : NULL;

				sift_derived_apply_carried_disp(disp, ops, previous, &parts[i], old, gran_links, NULL, build, &pending);
			}
			else if (disp == SIFT_DPART_LINEAGE)
			{
				if (lineage_yielded)
				{
					lineage_deferred = true;
					*defer_reasons |= SIFT_DDEFER_BUDGET;
					sift_derived_apply_carried_disp(SIFT_DPART_DEFERRED_PENDING, ops, previous, &parts[i], NULL, gran_links, NULL, build, &pending);
					continue;
				}
				const uint64 before_bytes = build->ledger.header.total_derived_bytes, before_scanned = build->scanned_bytes;
				const bool	merged = ops->merge_part != NULL && ops->merge_part(heap, index, base, spec, &parts[i], previous, build);

				if (!merged) ops->build_part(heap, index, base, spec, &parts[i], build);
				sift_derived_finish_source(ops, &parts[i], previous, NULL, build, before_bytes, before_scanned,
										   merged, &lineage_cursor, &lineage_yielded, &lineage_more);
				if (lineage_yielded) *defer_reasons |= SIFT_DDEFER_BUDGET;
			}
		}
		for (int k = 0; k < split.ncarried; k++)
		{
			sift_derived_append_carried(build, &split.carried[k]);
			build->reused_batches++;
			sift_derived_progress_carried(build, split.carried[k].part.nrows);
			SIFT_PREAGG_STAT_ADD(summary_granules_reused, sift_derived_payload_range(&split.carried[k]).len);
		}
		if (pending != NULL)
		{
			if (!sift_maint_step_lock_waiter())
				sift_derived_retain_superseded(base->rel, previous, build, pending);
			sift_spool_close(pending);
		}
		if (l->n > 0)
			qsort_arg(l->records, l->n, sizeof(*l->records), record_cmp, l);
		if (l->header.link_mode != SIFT_DERIVED_GRANULE_LINKS)
			for (int i = 1; i < l->n; i++)
				if (l->records[i - 1].link.src_gen == l->records[i].link.src_gen)
					l->header.link_mode = SIFT_DERIVED_MULTI_GEN;
		if (sift_maint_step_lock_waiter()) *defer_reasons |= SIFT_DDEFER_LOCK_WAITER;
		else sift_maint_stage(phase, (uint64) ndirty_parts, (uint64) total_dirty);
		*did_work = true;
		*more = deferred_before || deferred_after || deferred_target || lineage_more || lineage_deferred;
		if (*more) build->global_member_invalidated = true;
		if (lineage_more || lineage_deferred)
			*next_cursor = sift_derived_cursor_with_target(lineage_cursor.src_gen, lineage_cursor.granule, dplan->target_gen);
		else if (deferred_after)
			*next_cursor = sift_derived_cursor_with_target(Max(last_dirty_gen, lineage_cursor.src_gen), 0, dplan->target_gen);
	}
	if (split.carried) pfree(split.carried);
	if (split.deferred) pfree(split.deferred);
	if (split.dirty) pfree(split.dirty);
	if (split.priors) pfree(split.priors);
	if (dirty_parts) pfree(dirty_parts);
	pfree(state); pfree(parts);
	return ran;
}
