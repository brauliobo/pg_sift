/* col/f2/build/par.c - participants share a heap scan and either write parts or feed a parallel range sort. */
#include "postgres.h"

#include "access/parallel.h"
#include "access/tableam.h"
#include "storage/condition_variable.h"
#include "storage/spin.h"
#include "utils/wait_event.h"
#include "utils/guc.h"
#include "utils/rel.h"

#include "col/am.h"
#include "col/granule/granule.h"
#include "col/f2/build/par.h"
#include "col/f2/uniq/unique.h"
#include "core/f2/gate.h"
#include "core/f2/progress.h"
#include "core/memtrack.h"
#include "core/parbuild.h"

#define SIFT_BUILD_MIN_SORT_KB 64

typedef struct F2BuildShared
{
	SiftParCommon common;
	int			nparticipants;
	Size		sort_offset;
	Size		range_offset;
	Size		sort_stride;
	int			range_count;
	int			buckets;
	int			merge_kb;
	int			launched;
	int			scanned;
	bool		tiny;
	int			sort_kb;
	SiftF2BuildGens gens;
	slock_t		mutex;
	double		reltuples;
	uint64		indexed;
	int			ready;			/* the workers set up to scan */
	ConditionVariable ready_cv;
} F2BuildShared;

#define SCAN_OF(sh) ((ParallelTableScanDesc) ((char *) (sh) + BUFFERALIGN(sizeof(F2BuildShared))))

/* The slot of the participant in the hands of the build: the leader's is the first */
static SiftF2BuildHand *
hand_of(void *parts)
{
	return (SiftF2BuildHand *) parts + ParallelWorkerNumber + 1;
}

static void
add_counts(F2BuildShared *sh, double reltuples, uint64 indexed)
{
	SpinLockAcquire(&sh->mutex);
	sh->reltuples += reltuples;
	sh->indexed += indexed;
	SpinLockRelease(&sh->mutex);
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

static Sharedsort *
range_sort(const F2BuildShared *sh, void *parts, int b)
{
	return (Sharedsort *) ((char *) parts + b * sh->sort_stride);
}

static void
write_ranges(F2BuildShared *sh, void *parts, SiftF2Build *bs, int participant)
{
	arrive(sh, &sh->scanned);
	await(sh, &sh->scanned, true);
	for (int b = participant; b < sh->buckets; b += sh->launched + 1)
		sift_f2_build_sort_merge(bs, range_sort(sh, parts, b), sh->launched + 1, b, sh->buckets, sh->merge_kb);
	if (sift_f2_build_tiny(bs))
	{
		SpinLockAcquire(&sh->mutex);
		sh->tiny = true;
		SpinLockRelease(&sh->mutex);
	}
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
	double		reltuples;
	Size		scan_end;
	Size		sort_bytes;
	SortCoordinateData sort = {.isWorker = true,.nParticipants = -1};
	const SiftF2BuildRange *ranges;
	int			nranges = sift_f2_build_ranges(leader, &ranges);
	bool		ranged = nranges > 1;
	int			buckets = 0;
	Size		stride = 0;
	Size		range_offset;
	int			sort_total_kb = sift_mem_maint_kb() / 2;
	Size		parts_size;

	if (ranged)
		for (; nworkers > 0; nworkers--)
		{
			buckets = Min(nranges, nworkers + 1);
			if (sort_total_kb / (buckets * (nworkers + 1)) >= SIFT_BUILD_MIN_SORT_KB)
				break;
		}
	if (nworkers < 1)
		return false;
	if (ranged)
		stride = MAXALIGN(tuplesort_estimate_shared(nworkers + 1));
	parts_size = ranged ? mul_size(stride, buckets) : mul_size(sizeof(SiftF2BuildHand), nworkers + 1);
	sort_bytes = info->ii_Unique ? tuplesort_estimate_shared(nworkers + 1) : 0;
	ldr = sift_par_enter(info->ii_Concurrent);
	scan_end = BUFFERALIGN(add_size(BUFFERALIGN(sizeof(F2BuildShared)), table_parallelscan_estimate(heap, ldr->snapshot)));
	range_offset = MAXALIGN(add_size(scan_end, sort_bytes));
	if (!sift_par_setup(ldr, "sift_f2_build_worker", nworkers, add_size(range_offset, ranged ? mul_size(nranges, sizeof(*ranges)) : 0),
						parts_size, false))
		return false;
	sh = ldr->shared;
	*sh = (F2BuildShared) {.common = {RelationGetRelid(heap), RelationGetRelid(index), info->ii_Concurrent},.nparticipants = nworkers + 1,
		.range_offset = range_offset,.range_count = nranges,.sort_stride = stride,.buckets = buckets,
		.sort_kb = ranged ? sort_total_kb / (buckets * (nworkers + 1)) : 0,.merge_kb = sort_total_kb / (nworkers + 1)};
	SpinLockInit(&sh->mutex);
	ConditionVariableInit(&sh->ready_cv);
	if (ranged)
	{
		memcpy((char *) sh + range_offset, ranges, nranges * sizeof(*ranges));
		for (int b = 0; b < buckets; b++)
			tuplesort_initialize_shared(range_sort(sh, ldr->parts, b), sh->nparticipants, ldr->pcxt->seg);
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
	SpinLockAcquire(&sh->mutex);
	sh->launched = ldr->pcxt->nworkers_launched;
	SpinLockRelease(&sh->mutex);
	if (ranged)
		sift_f2_build_sort_scan(leader, ldr->parts, stride, buckets, sh->sort_kb);
	else
		sift_f2_build_share(leader, hand_of(ldr->parts), &sh->gens);
	await(sh, &sh->ready, false);
#ifdef SIFT_TESTING
	sift_test_col_workers = ldr->pcxt->nworkers_launched;
#endif
	reltuples = sift_f2_build_scan(leader, info, sift_table_beginscan_parallel(heap, SCAN_OF(sh)), true, sort.sharedsort != NULL ? &sort : NULL);
	if (ranged)
		write_ranges(sh, ldr->parts, leader, 0);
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
	sift_par_end(ldr);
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

	sift_par_worker_begin(&w, toc);
	sh = w.shared;
	sift_col_building = RelationGetRelid(w.index);
	bs = sift_f2_build_begin(w.heap, w.index, sh->nparticipants);
	if (sh->sort_kb > 0)
	{
		sift_f2_build_use_ranges(bs, (const SiftF2BuildRange *) ((const char *) sh + sh->range_offset), sh->range_count);
		for (int b = 0; b < sh->buckets; b++)
			tuplesort_attach_shared(range_sort(sh, w.parts, b), seg);
		sift_f2_build_sort_scan(bs, w.parts, sh->sort_stride, sh->buckets, sh->sort_kb);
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
	reltuples = sift_f2_build_scan(bs, w.info, sift_table_beginscan_parallel(w.heap, SCAN_OF(sh)), false, sort.sharedsort != NULL ? &sort : NULL);
	if (sh->buckets > 0)
		write_ranges(sh, w.parts, bs, ParallelWorkerNumber + 1);
	add_counts(sh, reltuples, sift_f2_build_rows(bs));
	sift_f2_build_end(bs);
	sift_par_worker_end(&w);
}
