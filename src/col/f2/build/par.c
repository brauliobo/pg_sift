/* col/f2/build/par.c - participants share a heap scan and either write parts or stage compressed slices for per-partition k-way merge. */
#include "postgres.h"

#include "access/parallel.h"
#include "access/tableam.h"
#include "storage/condition_variable.h"
#include "storage/spin.h"
#include "utils/wait_event.h"
#include "utils/guc.h"
#include "utils/rel.h"

#include "col/am.h"
#include "col/dsmreg.h"
#include "col/granule/granule.h"
#include "col/f2/build/par.h"
#include "col/f2/build/stage.h"
#include "col/f2/uniq/unique.h"
#include "core/f2/gate.h"
#include "core/f2/progress.h"
#include "core/memtrack.h"
#include "core/parbuild.h"

#define SIFT_STAGE_DSA_TRANCHE	"sift_f2_build_dsa"

typedef struct F2BuildShared
{
	SiftParCommon common;
	int			nparticipants;
	Size		sort_offset;
	Size		range_offset;
	Size		dsa_offset;
	Size		dsa_size;
	int			dsa_tranche;
	int			range_count;
	int			launched;
	int			scanned;
	bool		tiny;
	SiftF2BuildGens gens;
	SharedFileSet fileset;
	pg_atomic_uint32 next_part;
	pg_atomic_uint64 pool_used;
	slock_t		mutex;
	double		reltuples;
	uint64		indexed;
	int			ready;			/* the workers set up to scan */
	ConditionVariable ready_cv;
#ifdef SIFT_TESTING
	SiftF2StageStats stage_stats;
	pg_atomic_uint32 parts_written;
#endif
} F2BuildShared;

#define SCAN_OF(sh) ((ParallelTableScanDesc) ((char *) (sh) + BUFFERALIGN(sizeof(F2BuildShared))))

/* The slot of the participant in the hands of the build: the leader's is the first */
static SiftF2BuildHand *
hand_of(void *parts)
{
	return (SiftF2BuildHand *) parts + ParallelWorkerNumber + 1;
}

static void
add_counts(F2BuildShared *sh, double reltuples, uint64 indexed, int parts_written pg_attribute_unused())
{
	SpinLockAcquire(&sh->mutex);
	sh->reltuples += reltuples;
	sh->indexed += indexed;
	SpinLockRelease(&sh->mutex);
#ifdef SIFT_TESTING
	if (parts_written > 0)
		(void) pg_atomic_fetch_add_u32(&sh->parts_written, (uint32) parts_written);
#endif
}

static void
arrive(F2BuildShared *sh, int *count)
{
	SpinLockAcquire(&sh->mutex);
	(*count)++;
	SpinLockRelease(&sh->mutex);
	ConditionVariableBroadcast(&sh->ready_cv);
}

static void
await(F2BuildShared *sh, const int *count, bool scanning)
{
	ConditionVariablePrepareToSleep(&sh->ready_cv);
	for (;;)
	{
		bool		ready;

		SpinLockAcquire(&sh->mutex);
		ready = sh->launched > 0 && *count >= sh->launched + scanning;
		SpinLockRelease(&sh->mutex);
		if (ready)
			break;
		ConditionVariableSleep(&sh->ready_cv, WAIT_EVENT_PARALLEL_CREATE_INDEX_SCAN);
	}
	ConditionVariableCancelSleep();
}

/* A synchronized scan starts in the middle of the heap: the participants take blocks in the order of the heap whatever else is reading it */
static void
init_scan(Relation heap, F2BuildShared *sh, Snapshot snapshot)
{
	int			nest = NewGUCNestLevel();

	set_config_option("synchronize_seqscans", "off", PGC_USERSET, PGC_S_SESSION, GUC_ACTION_SAVE, true, 0, false);
	table_parallelscan_initialize(heap, SCAN_OF(sh), snapshot);
	AtEOXact_GUC(false, nest);
}

/*
 * A participant writes its share as parts of its own, and a share of less than a granule is a part of a few rows that costs a part's fixed bytes: a heap of fewer granules than the
 * participants asked for is built by fewer.
 */
int
sift_f2_build_workers(Relation heap, IndexInfo *info)
{
	BlockNumber pages;
	double		tuples,
				allvisfrac;

	if (info->ii_ParallelWorkers < 1)
		return 0;
	table_relation_estimate_size(heap, NULL, &pages, &tuples, &allvisfrac);
	return Max(0, Min(info->ii_ParallelWorkers, (int) (tuples / sift_f2_granule_rows()) - 1));
}

bool
sift_f2_build_par(Relation heap, Relation index, IndexInfo *info, SiftF2Build *leader, IndexBuildResult *res)
{
	int			nworkers = info->ii_ParallelWorkers;
	SiftParLeader *ldr;
	F2BuildShared *sh;
	double		reltuples = 0;
	Size		scan_end;
	Size		sort_bytes;
	SortCoordinateData sort = {.isWorker = true,.nParticipants = -1};
	const SiftF2BuildRange *ranges;
	int			nranges = sift_f2_build_ranges(leader, &ranges);
	bool		ranged = nranges > 1;
	Size		range_offset;
	Size		dsa_offset;
	Size		dsa_size = 0;
	Size		shared_size;
	Size		parts_size;
	dsa_area   *volatile dsa = NULL;

	if (nworkers < 1)
		return false;
	parts_size = ranged ? mul_size(sizeof(SiftF2StageWorkerSlot), nworkers + 1) : mul_size(sizeof(SiftF2BuildHand), nworkers + 1);
	sort_bytes = info->ii_Unique ? tuplesort_estimate_shared(nworkers + 1) : 0;
	ldr = sift_par_enter(info->ii_Concurrent);
	scan_end = BUFFERALIGN(add_size(BUFFERALIGN(sizeof(F2BuildShared)), table_parallelscan_estimate(heap, ldr->snapshot)));
	range_offset = MAXALIGN(add_size(scan_end, sort_bytes));
	dsa_offset = MAXALIGN(add_size(range_offset, ranged ? mul_size(nranges, sizeof(*ranges)) : 0));
	if (ranged)
		dsa_size = MAXALIGN(Max((Size) (64 * 1024), dsa_minimum_size()));
	shared_size = add_size(dsa_offset, dsa_size);
	if (!sift_par_setup(ldr, "sift_f2_build_worker", nworkers, shared_size, parts_size, false))
		return false;
	sh = ldr->shared;
	*sh = (F2BuildShared) {
		.common = {RelationGetRelid(heap), RelationGetRelid(index), info->ii_Concurrent},
		.nparticipants = nworkers + 1,
		.range_offset = range_offset,
		.dsa_offset = dsa_offset,
		.dsa_size = dsa_size,
		.range_count = nranges
	};
	SpinLockInit(&sh->mutex);
	ConditionVariableInit(&sh->ready_cv);
	if (ranged)
	{
		void	   *dsa_place = (char *) sh + dsa_offset;
		Size		pool_cap = sift_f2_stage_pool_cap(sift_f2_build_budget(sh->nparticipants, info->ii_Unique ? 2 : 1));
		Size		init_seg = Max(DSA_MIN_SEGMENT_SIZE, Min(DSA_DEFAULT_INIT_SEGMENT_SIZE, pool_cap));
		dsa_area   *init_dsa;

		memcpy((char *) sh + range_offset, ranges, nranges * sizeof(*ranges));
		memset(ldr->parts, 0, parts_size);
		SharedFileSetInit(&sh->fileset, ldr->pcxt->seg);
		pg_atomic_init_u32(&sh->next_part, 0);
		pg_atomic_init_u64(&sh->pool_used, 0);
		sh->dsa_tranche = sift_tranche_new(SIFT_STAGE_DSA_TRANCHE);
		sift_tranche_register(sh->dsa_tranche, SIFT_STAGE_DSA_TRANCHE);
		init_dsa = dsa_create_in_place_ext(dsa_place, dsa_size, sh->dsa_tranche, ldr->pcxt->seg, init_seg, DSA_MAX_SEGMENT_SIZE);
		on_dsm_detach(ldr->pcxt->seg, dsa_on_dsm_detach_release_in_place, PointerGetDatum(dsa_place));
		dsa_detach(init_dsa);
	}
	else
	{
		uint64		first_gen = sift_manifest_new_gen(index, SIFT_F2_BUILD_GENS_PER_PARTICIPANT * sh->nparticipants);

		pg_atomic_init_u64(&sh->gens.next, first_gen);
		sh->gens.end = first_gen + SIFT_F2_BUILD_GENS_PER_PARTICIPANT * sh->nparticipants;
	}
	init_scan(heap, sh, ldr->snapshot);
	if (sort_bytes > 0)
	{
		sh->sort_offset = scan_end;
		sort.sharedsort = (Sharedsort *) ((char *) sh + scan_end);
		tuplesort_initialize_shared(sort.sharedsort, sh->nparticipants, ldr->pcxt->seg);
	}
	if (!sift_par_launch(ldr, "sift_col", index, nworkers))
		return false;

	PG_TRY();
	{
		SpinLockAcquire(&sh->mutex);
		sh->launched = ldr->pcxt->nworkers_launched;
		SpinLockRelease(&sh->mutex);
		if (ranged)
		{
			dsa = dsa_attach_in_place((char *) sh + dsa_offset, ldr->pcxt->seg);
			sift_f2_build_stage_begin(leader, true, 0, sh->nparticipants, dsa, &sh->fileset, ldr->parts, &sh->pool_used
#ifdef SIFT_TESTING
									  ,&sh->stage_stats
#endif
				);
		}
		else
			sift_f2_build_share(leader, hand_of(ldr->parts), &sh->gens);
		await(sh, &sh->ready, false);
#ifdef SIFT_TESTING
		sift_test_col_workers = ldr->pcxt->nworkers_launched;
#endif
		reltuples = sift_f2_build_scan(leader, info, sift_table_beginscan_parallel(heap, SCAN_OF(sh)), true,
									   sort.sharedsort != NULL ? &sort : NULL);
		if (ranged)
		{
			arrive(sh, &sh->scanned);
			await(sh, &sh->scanned, true);
			sift_f2_progress_phase(SIFT_F2_PHASE_WRITE);
			sift_f2_build_stage_merge(leader, &sh->next_part);
			if (sift_f2_build_tiny(leader))
			{
				SpinLockAcquire(&sh->mutex);
				sh->tiny = true;
				SpinLockRelease(&sh->mutex);
			}
		}
		sift_par_wait(ldr);
		if (sort.sharedsort != NULL)
		{
			sort.isWorker = false;
			sort.nParticipants = ldr->pcxt->nworkers_launched + 1;
			sift_f2_unique_build_end(sift_f2_unique_build_begin(heap, index, 1, &sort), false);
		}
		sift_f2_progress_phase(SIFT_F2_PHASE_WRITE);
		if (ranged)
			sift_f2_build_note_tiny(leader, sh->tiny);
		else
			sift_f2_build_commit_hands(leader, ldr->parts, sh->nparticipants);
		res->heap_tuples = reltuples + sh->reltuples;
		res->index_tuples = sh->indexed;
#ifdef SIFT_TESTING
		{
			int32		total_parts = (int32) pg_atomic_read_u32(&sh->parts_written) + sift_f2_build_parts_written(leader);

			sift_f2_build_set_stats((int64) pg_atomic_read_u64(&sh->stage_stats.temp_bytes),
									(int64) pg_atomic_read_u64(&sh->stage_stats.temp_files),
									nranges,
									total_parts,
									ldr->pcxt->nworkers_launched,
									(int64) pg_atomic_read_u64(&sh->stage_stats.peak_bytes),
									(int64) pg_atomic_read_u64(&sh->stage_stats.spilled_slices));
		}
#endif
	}
	PG_FINALLY();
	{
		sift_f2_build_stage_end(leader);
		if (dsa != NULL)
			dsa_detach(dsa);
		sift_par_end(ldr);
	}
	PG_END_TRY();
	return true;
}

PGDLLEXPORT void sift_f2_build_worker(dsm_segment *seg, shm_toc *toc);

void
sift_f2_build_worker(dsm_segment *seg, shm_toc *toc)
{
	SiftParWorker w;
	F2BuildShared *sh;
	SiftF2Build *bs;
	double		reltuples;
	SortCoordinateData sort = {.isWorker = true,.nParticipants = -1};
	dsa_area   *volatile dsa = NULL;
	bool		ranged;

	sift_par_worker_begin(&w, toc);
	sh = w.shared;
	ranged = sh->range_count > 1;
	sift_col_building = RelationGetRelid(w.index);
	bs = sift_f2_build_begin(w.heap, w.index, sh->nparticipants);
	PG_TRY();
	{
		if (ranged)
		{
			sift_f2_build_use_ranges(bs, (const SiftF2BuildRange *) ((const char *) sh + sh->range_offset), sh->range_count);
			SharedFileSetAttach(&sh->fileset, seg);
			sift_tranche_register(sh->dsa_tranche, SIFT_STAGE_DSA_TRANCHE);
			dsa = dsa_attach_in_place((char *) sh + sh->dsa_offset, seg);
			sift_f2_build_stage_begin(bs, true, ParallelWorkerNumber + 1, sh->nparticipants, dsa, &sh->fileset, w.parts, &sh->pool_used
#ifdef SIFT_TESTING
									  ,&sh->stage_stats
#endif
				);
		}
		else
			sift_f2_build_share(bs, hand_of(w.parts), &sh->gens);
		if (sh->sort_offset != 0)
		{
			sort.sharedsort = (Sharedsort *) ((char *) sh + sh->sort_offset);
			tuplesort_attach_shared(sort.sharedsort, seg);
		}
		arrive(sh, &sh->ready);
		SIFT_F2_GATE(SIFT_F2_GATE_BUILD_SCAN);	/* the workers wait, the leader does not: a test that holds the gate finds a worker still scanning */
		reltuples = sift_f2_build_scan(bs, w.info, sift_table_beginscan_parallel(w.heap, SCAN_OF(sh)), false,
									   sort.sharedsort != NULL ? &sort : NULL);
		if (ranged)
		{
			arrive(sh, &sh->scanned);
			await(sh, &sh->scanned, true);
			sift_f2_build_stage_merge(bs, &sh->next_part);
			if (sift_f2_build_tiny(bs))
			{
				SpinLockAcquire(&sh->mutex);
				sh->tiny = true;
				SpinLockRelease(&sh->mutex);
			}
		}
		add_counts(sh, reltuples, sift_f2_build_rows(bs),
#ifdef SIFT_TESTING
				   sift_f2_build_parts_written(bs)
#else
				   0
#endif
			);
	}
	PG_FINALLY();
	{
		sift_f2_build_stage_end(bs);
		if (dsa != NULL)
			dsa_detach(dsa);
		sift_f2_build_end(bs);
		sift_par_worker_end(&w);
	}
	PG_END_TRY();
}
