#include "postgres.h"

#include "access/genam.h"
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
#include "col/f2/proj/proj.h"
#include "core/f2/progress.h"
#include "core/memtrack.h"
#include "core/parbuild.h"

typedef struct DerivedParallel
{
	SiftParCommon common;
	Oid         base;
	int         n;
	uint64      budget;
	bool        has_lookup_view;
	SiftDerivedListStamps lookup_stamps;
	pg_atomic_uint32 next;
	SharedFileSet files;
} DerivedParallel;

PGDLLEXPORT void sift_derived_build_worker(dsm_segment *seg, shm_toc *toc);

static void
build_parts(DerivedParallel *sh, const SiftDerivedSourcePart *parts, Relation heap, Relation index,
			  const SiftDerivedBase *base, SiftDerivedBuild *build)
{
	const SiftDerivedOps *ops = sift_derived_ops(index);
	void	   *spec = ops->prepare(heap, index, base, true);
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
		MemoryContextSwitchTo(old);
		MemoryContextReset(cx);
		sift_f2_progress_part_done(index, parts[at].part.nrows);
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
	BufFile    *file;

	sift_par_worker_begin(&w, toc);
	sh = w.shared;
	rel = sh->base == RelationGetRelid(w.heap) ? w.heap : index_open(sh->base, AccessShareLock);
	base = sift_derived_base_of(w.heap, rel, sift_f2_store_open(rel));
	SharedFileSetAttach(&sh->files, seg);
	sift_uncommitted_guard_init(&build->guard, w.index);
	if (sh->has_lookup_view)
	{
		build->lookup_view = MemoryContextAllocZero(build->guard.cx, sizeof(*build->lookup_view));
		build->lookup_view->snapshot = w.snapshot;
		build->lookup_view->stamps = sh->lookup_stamps;
		build->lookup_view->cx = build->guard.cx;
	}
	PG_TRY();
	{
		if (w.restored)
			PushActiveSnapshot(w.snapshot);
		PG_TRY(part);
		{
			build_parts(sh, w.parts, w.heap, w.index, &base, build);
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
		file = BufFileCreateFileSet(&sh->files.fs, psprintf("links-%d", ParallelWorkerNumber));
		BufFileWrite(file, &build->base_rows_rescanned, sizeof(build->base_rows_rescanned));
		BufFileWrite(file, &build->ledger.n, sizeof(build->ledger.n));
		if (build->ledger.n > 0)
			BufFileWrite(file, build->ledger.records, sizeof(*build->ledger.records) * build->ledger.n);
		BufFileExportFileSet(file);
		BufFileClose(file);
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

static int
record_cmp(const void *a, const void *b)
{
	const SiftDerivedRecord *ar = a;
	const SiftDerivedRecord *br = b;

	if (ar->link.src_gen != br->link.src_gen)
		return (ar->link.src_gen > br->link.src_gen) - (ar->link.src_gen < br->link.src_gen);
	if (ar->granule != br->granule)
		return (ar->granule > br->granule) - (ar->granule < br->granule);
	return (ar->link.derived_gen > br->link.derived_gen) - (ar->link.derived_gen < br->link.derived_gen);
}

bool
sift_derived_parallel_build(Relation heap, Relation index, const SiftDerivedBase *base, const IndexInfo *info,
							const SiftDerivedSourcePart *parts, int n, SiftDerivedBuild *build)
{
	int         nworkers = Min(info->ii_ParallelWorkers, n - 1);
	SiftParLeader *ldr;
	const SiftDerivedOps *ops = sift_derived_ops(index);
	SiftDerivedListBuildView *lookup_view = NULL;
	volatile bool live = false;
	volatile bool entered = true;

	if (nworkers < 1)
		return false;
	sift_f2_journal_flush();
	if (ops->kind == SIFT_AM_PREAGG)
	{
		const SiftPreaggIndexSpec *spec = ops->prepare(heap, index, base, false);

		if (spec != NULL && spec->lookup.decl != NULL)
		{
			SiftDerivedListBuildView view = sift_derived_list_prepare_on(&spec->lookup);

			if (view.snapshot == NULL)
				return false;
			lookup_view = MemoryContextAlloc(build->guard.cx, sizeof(*lookup_view));
			*lookup_view = view;
			lookup_view->cx = build->guard.cx;
		}
	}
	ldr = sift_par_enter(info->ii_Concurrent);
	PG_TRY();
	{
		entered = sift_par_setup(ldr, "sift_derived_build_worker", nworkers, sizeof(DerivedParallel), n * sizeof(*parts),
								 lookup_view != NULL ? lookup_view->snapshot : NULL);
		if (entered)
		{
			DerivedParallel *sh = ldr->shared;

			sh->common = (SiftParCommon) {RelationGetRelid(heap), RelationGetRelid(index), info->ii_Concurrent};
			sh->base = RelationGetRelid(base->rel);
			sh->n = n;
			sh->budget = sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, nworkers + 1, 1);
			sh->has_lookup_view = lookup_view != NULL;
			if (lookup_view != NULL)
				sh->lookup_stamps = lookup_view->stamps;
			pg_atomic_init_u32(&sh->next, 0);
			SharedFileSetInit(&sh->files, ldr->pcxt->seg);
			memcpy(ldr->parts, parts, n * sizeof(*parts));
			live = entered = sift_par_launch(ldr, get_am_name(index->rd_rel->relam), index, nworkers);
			if (live)
			{
				if (lookup_view != NULL)
					build->lookup_view = lookup_view;
				build_parts(sh, parts, heap, index, base, build);
				sift_par_wait(ldr);
				collect_records(sh, ldr->pcxt->nworkers_launched, sift_derived_part_id(index), build);
#ifdef SIFT_TESTING
				sift_f2_build_set_derived_workers(ldr->pcxt->nworkers_launched);
#endif
			}
		}
	}
	PG_CATCH();
	{
		if (lookup_view != NULL)
			sift_derived_list_view_end(lookup_view);
		sift_fsm_note_orphans(&index->rd_locator);
		if (entered)
			sift_par_end(ldr);
		PG_RE_THROW();
	}
	PG_END_TRY();
	if (entered)
		sift_par_end(ldr);
	if (!live && lookup_view != NULL)
	{
		sift_derived_list_view_end(lookup_view);
		pfree(lookup_view);
	}
	if (live)
	{
		SiftDerivedLedger *l = &build->ledger;

		if (l->n > 0)
			qsort(l->records, l->n, sizeof(*l->records), record_cmp);
		for (int i = 1; l->header.link_mode != SIFT_DERIVED_GRANULE_LINKS && i < l->n; i++)
			if (l->records[i - 1].link.src_gen == l->records[i].link.src_gen)
				l->header.link_mode = SIFT_DERIVED_MULTI_GEN;
	}
	return live;
}
