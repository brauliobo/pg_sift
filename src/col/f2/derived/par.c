#include "postgres.h"

#include "access/genam.h"
#include "storage/buffile.h"
#include "storage/sharedfileset.h"
#include "utils/rel.h"

#include "col/f2/derived/proj.h"
#include "core/memtrack.h"
#include "core/parbuild.h"

typedef struct DerivedParallel
{
	SiftParCommon common;
	Oid         base;
	int         n;
	uint64      budget;
	pg_atomic_uint32 next;
	SharedFileSet files;
} DerivedParallel;

PGDLLEXPORT void sift_derived_build_worker(dsm_segment *seg, shm_toc *toc);

static void
project_parts(DerivedParallel *sh, const SiftDerivedSourcePart *parts, Relation heap, Relation index,
			  const SiftDerivedBase *base, SiftDerivedBuild *build)
{
	SiftProjColumns cols = sift_proj_columns_of_store(base->rel, base->store);
	SiftProjSpec spec;
	SiftProjPartSpec layout;
	MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift derived parallel part");

	(void) sift_derived_proj_spec(index, base, &cols, &spec, true);
	sift_proj_part_spec(base->store, &spec, &cols, &layout);
	build->budget = sh->budget;
	for (;;)
	{
		uint32      at = pg_atomic_fetch_add_u32(&sh->next, 1);
		MemoryContext old;

		if (at >= sh->n)
			break;
		old = MemoryContextSwitchTo(cx);
		sift_derived_proj_build_part(heap, index, base, &spec, &layout, &parts[at].part, parts[at].part_id, build);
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
	BufFile    *file;

	sift_par_worker_begin(&w, toc);
	sh = w.shared;
	rel = sh->base == RelationGetRelid(w.heap) ? w.heap : index_open(sh->base, AccessShareLock);
	base = sift_derived_base_of(w.heap, rel, sift_f2_store_open(rel));
	SharedFileSetAttach(&sh->files, seg);
	sift_uncommitted_guard_init(&build->guard, w.index);
	PG_TRY();
	{
		project_parts(sh, w.parts, w.heap, w.index, &base, build);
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
collect_records(DerivedParallel *sh, int nworkers, SiftDerivedBuild *build)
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
				sift_uncommitted_guard_track_part(&build->guard, &record.part, SIFT_PROJ_PART_ID);
		}
		BufFileClose(file);
	}
}

static int
record_cmp(const void *a, const void *b)
{
	const SiftDerivedLinkEntry *al = &((const SiftDerivedRecord *) a)->link;
	const SiftDerivedLinkEntry *bl = &((const SiftDerivedRecord *) b)->link;

	if (al->src_gen != bl->src_gen)
		return (al->src_gen > bl->src_gen) - (al->src_gen < bl->src_gen);
	return (al->derived_gen > bl->derived_gen) - (al->derived_gen < bl->derived_gen);
}

bool
sift_derived_parallel_build(Relation heap, Relation index, const SiftDerivedBase *base, const IndexInfo *info,
							const SiftDerivedSourcePart *parts, int n, SiftDerivedBuild *build)
{
	int         nworkers = Min(info->ii_ParallelWorkers, n - 1);
	SiftParLeader *ldr;
	volatile bool live = false;
	volatile bool entered = true;

	if (nworkers < 1)
		return false;
	ldr = sift_par_enter(info->ii_Concurrent);
	PG_TRY();
	{
		entered = sift_par_setup(ldr, "sift_derived_build_worker", nworkers, sizeof(DerivedParallel), n * sizeof(*parts), NULL);
		if (entered)
		{
			DerivedParallel *sh = ldr->shared;

			sh->common = (SiftParCommon) {RelationGetRelid(heap), RelationGetRelid(index), info->ii_Concurrent};
			sh->base = RelationGetRelid(base->rel);
			sh->n = n;
			sh->budget = sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, nworkers + 1, 1);
			pg_atomic_init_u32(&sh->next, 0);
			SharedFileSetInit(&sh->files, ldr->pcxt->seg);
			memcpy(ldr->parts, parts, n * sizeof(*parts));
			live = entered = sift_par_launch(ldr, "sift_proj", index, nworkers);
			if (live)
			{
				project_parts(sh, parts, heap, index, base, build);
				sift_par_wait(ldr);
				collect_records(sh, ldr->pcxt->nworkers_launched, build);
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
			qsort(l->records, l->n, sizeof(*l->records), record_cmp);
		for (int i = 1; i < l->n; i++)
			if (l->records[i - 1].link.src_gen == l->records[i].link.src_gen)
				l->header.link_mode = SIFT_DERIVED_MULTI_GEN;
	}
	return live;
}
