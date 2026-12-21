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
#include "core/errctx.h"
#include "core/shm/budget.h"
#include "core/shm/dsmreg.h"
#include "col/granule/granule.h"
#include "col/f2/build/p1_summary.h"
#include "col/f2/build/int.h"
#include "col/f2/build/par.h"
#include "col/f2/build/stage.h"
#include "col/f2/build/stream_write.h"
#include "col/f2/scope/build_int.h"
#include "col/f2/scope/scope.h"
#include "col/f2/uniq/unique.h"
#include "core/f2/bulk_run.h"
#include "core/f2/gate.h"
#include "core/f2/manifest/manifest.h"
#include "core/f2/progress.h"
#include "core/maint/maint.h"
#include "core/memtrack.h"
#include "core/parbuild.h"
#include "core/tempfile.h"

#define SIFT_STAGE_DSA_TRANCHE		"sift_f2_build_dsa"
#define SIFT_BUILD_COMMIT_TRANCHE	"sift_f2_build_commit"

static int
named_tranche(int *slot, const char *name)
{
	if (*slot <= 0)
		*slot = sift_tranche_shared(name);
	return *slot;
}

static int
stage_dsa_tranche(void)
{
	static int	tranche = 0;

	return named_tranche(&tranche, SIFT_STAGE_DSA_TRANCHE);
}

static int
build_commit_tranche(void)
{
	static int	tranche = 0;

	return named_tranche(&tranche, SIFT_BUILD_COMMIT_TRANCHE);
}

typedef struct F2BuildShared
{
	SiftParCommon common;
	SiftDerivedListStamps derived_stamps;
	Size		derived_probe_offset;
	int			nparticipants;
	Size		sort_offset;
	Size		range_offset;
	Size		range_parts_offset;
	Size		dsa_offset;
	Size		dsa_size;
	int			dsa_tranche;
	int			range_count;
	bool		staged;
	Size		est_stage_bytes;
	bool		direct_spill;
	bool		file_private;	/* only this build reads or writes the index file (sift_bulk_run_file_private) */
	dsa_pointer shared_codecs_dp;
	Size		shared_codecs_len;
	bool		tiny;
	dsa_pointer fuse_dp;		/* the summaries written with the parts (col/f2/scope/build_fused.c), InvalidDsaPointer: built after them */
	SiftF2BuildGens gens;
	int			commit_tranche;
	LWLock		commit_lock;
	SharedFileSet fileset;
	SiftF2StageClaims claims;
	pg_atomic_uint32 unique_next;
	pg_atomic_uint64 pool_used;
	slock_t		mutex;
	double		reltuples;
	uint64		indexed;
	SiftParBarrier phase;		/* joined: set up to scan; ranged phases: scanned, optional UNIQUE validation, codecs and claims published */
#ifdef SIFT_TESTING
	SiftF2StageStats stage_stats;
	pg_atomic_uint32 parts_written;
	int			worker_entity_batches;
#endif
} F2BuildShared;

#define SCAN_OF(sh) ((ParallelTableScanDesc) ((char *) (sh) + BUFFERALIGN(sizeof(F2BuildShared))))
#define RANGE_OUT_OF(sh) ((SiftF2BuildRangeOut *) ((char *) (sh) + (sh)->range_parts_offset))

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
#ifdef SIFT_TESTING
	sh->worker_entity_batches = Max(sh->worker_entity_batches, sift_test_derived_entity_batches);
#endif
	SpinLockRelease(&sh->mutex);
#ifdef SIFT_TESTING
	if (parts_written > 0)
		(void) pg_atomic_fetch_add_u32(&sh->parts_written, (uint32) parts_written);
#endif
}

static SiftF2ScopeFuse *
leader_publish_codecs(F2BuildShared *sh, SiftF2Build *leader, SiftF2StageWorkerSlot *slots, dsa_area *dsa, ParallelContext *pcxt)
{
	int			npart = pcxt->nworkers_launched + 1;
	SiftP1WorkerSummary **local_sums = palloc0((Size) npart * sizeof(SiftP1WorkerSummary *));
	const void **blobs = palloc0((Size) npart * sizeof(const void *));
	Size	   *lens = palloc0((Size) npart * sizeof(Size));
	SiftBuildSharedCodecs *sc;
	struct SiftF2ScopeFuse *fz;
	void	   *sc_blob;
	Size		sc_len = 0;
	dsa_pointer sc_dp;

	local_sums[0] = sift_f2_build_stage_p1_summary(leader);
	for (int w = 1; w < npart; w++)
	{
		if (slots[w].p1_dp != InvalidDsaPointer)
		{
			blobs[w] = dsa_get_address(dsa, slots[w].p1_dp);
			lens[w] = slots[w].p1_len;
		}
	}
	sc = sift_p1_build_shared_codecs(sift_f2_build_rel(leader), SIFT_TIER_COLD_L2,
									 local_sums, blobs, lens, npart);
	for (int w = 1; w < npart; w++)
	{
		if (slots[w].p1_dp != InvalidDsaPointer)
		{
			dsa_free(dsa, slots[w].p1_dp);
			slots[w].p1_dp = InvalidDsaPointer;
		}
	}
	pfree(local_sums);
	pfree(blobs);
	pfree(lens);
	sc_blob = sift_shared_codecs_serialize(sc, &sc_len);
	sc_dp = dsa_allocate(dsa, sc_len);
	memcpy(dsa_get_address(dsa, sc_dp), sc_blob, sc_len);
	pfree(sc_blob);
	sift_f2_build_stage_set_shared_codecs(leader, sc);
	fz = sift_f2_build_fuse_decide(leader, sc, npart);
	if (fz != NULL)
	{
		sh->fuse_dp = dsa_allocate(dsa, sift_f2_scope_fuse_size(fz));
		sift_f2_scope_fuse_share(fz, dsa_get_address(dsa, sh->fuse_dp), &sh->fileset.fs, pcxt);
	}
	sh->shared_codecs_dp = sc_dp;
	sh->shared_codecs_len = sc_len;
	sift_f2_build_stage_plan_claims(leader, &sh->claims);
	return fz;
}

static void
worker_take_codecs(F2BuildShared *sh, SiftF2Build *bs, dsa_area *dsa)
{
	SiftBuildSharedCodecs *sc = sift_shared_codecs_deserialize(sift_f2_build_rel(bs),
										dsa_get_address(dsa, sh->shared_codecs_dp),
										sh->shared_codecs_len);
	sift_f2_build_stage_set_shared_codecs(bs, sc);
	if (sh->fuse_dp != InvalidDsaPointer)
		sift_f2_build_fuse_attach(bs, dsa_get_address(dsa, sh->fuse_dp), &sh->fileset.fs, ParallelWorkerNumber + 1);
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

	if (info->ii_ParallelWorkers < 1 || RelationGetNumberOfBlocks(heap) == 0)
		return 0;
	table_relation_estimate_size(heap, NULL, &pages, &tuples, &allvisfrac);
	return Max(0, Min(info->ii_ParallelWorkers, (int) (tuples / sift_f2_granule_rows()) - 1));
}

/* The layout of the shared segment of a build, and the leader's handles on it */
typedef struct ParLayout
{
	Size		scan_end;
	Size		sort_bytes;
	Size		range_offset;
	Size		range_parts_offset;
	Size		dsa_offset;
	Size		dsa_size;
	Size		shared_size;
	Size		parts_size;
	bool		staged;
} ParLayout;

static void
layout(ParLayout *lay, const SiftF2Build *leader, Snapshot snapshot, int nworkers)
{
	int			nranges = lay->staged ? leader->ranges : 0;

	lay->parts_size = mul_size(lay->staged ? sizeof(SiftF2StageWorkerSlot) : sizeof(SiftF2BuildHand), nworkers + 1);
	lay->sort_bytes = sift_f2_build_needs_unique_sort(leader) ? tuplesort_estimate_shared(nworkers + 1) : 0;
	lay->scan_end = BUFFERALIGN(add_size(BUFFERALIGN(sizeof(F2BuildShared)), table_parallelscan_estimate(leader->heap, snapshot)));
	lay->range_offset = MAXALIGN(add_size(lay->scan_end, lay->sort_bytes));
	lay->range_parts_offset = MAXALIGN(add_size(lay->range_offset, mul_size(nranges, sizeof(*leader->splits))));
	lay->dsa_offset = MAXALIGN(add_size(lay->range_parts_offset, mul_size(nranges, sizeof(SiftF2BuildRangeOut))));
	lay->dsa_size = lay->staged ? MAXALIGN(Max((Size) (64 * 1024), dsa_minimum_size())) : 0;
	lay->shared_size = add_size(lay->dsa_offset, lay->dsa_size);
}

static void
init_ranged(F2BuildShared *sh, const ParLayout *lay, const SiftF2Build *leader, dsm_segment *seg)
{
	void	   *dsa_place = (char *) sh + lay->dsa_offset;
	Size		worker_budget = sift_f2_build_budget(sh->nparticipants, lay->sort_bytes > 0 ? 2 : 1);
	Size		pool_cap = sift_f2_stage_pool_cap(worker_budget);
	Size		total_pool_cap = Min(pool_cap * (Size) sh->nparticipants,
									 Max((Size) 64 * 1024, (Size) sift_mem_maint_kb() * 1024 * 3 / 4));
	double		est_comp = leader->est_comp_bytes;
	Size		init_seg = Max(DSA_MIN_SEGMENT_SIZE, Min(DSA_DEFAULT_INIT_SEGMENT_SIZE, pool_cap));
	uint64		first_gen = sift_manifest_new_gen(leader->index, leader->ranges);

	sh->direct_spill = sift_f2_stage_direct_spill(est_comp, total_pool_cap);
	sh->est_stage_bytes = (Size) est_comp;
	sh->gens.first = first_gen;
	sh->gens.end = first_gen + (uint64) leader->ranges;
	pg_atomic_init_u64(&sh->gens.next, sh->gens.end);
	memcpy((char *) sh + lay->range_offset, leader->splits, (Size) leader->ranges * sizeof(*leader->splits));
	memset(RANGE_OUT_OF(sh), 0, (Size) leader->ranges * sizeof(SiftF2BuildRangeOut));
	for (int i = 0; i < leader->ranges; i++)
	{
		RANGE_OUT_OF(sh)[i].parts_dp = InvalidDsaPointer;
		RANGE_OUT_OF(sh)[i].dels_dp = InvalidDsaPointer;
	}
	SharedFileSetInit(&sh->fileset, seg);
	pg_atomic_init_u64(&sh->pool_used, 0);
	pg_atomic_init_u32(&sh->unique_next, 0);
	sh->dsa_tranche = stage_dsa_tranche();
	dsa_detach(dsa_create_in_place_ext(dsa_place, lay->dsa_size, sh->dsa_tranche, seg, init_seg, DSA_MAX_SEGMENT_SIZE));
}

static F2BuildShared *
init_shared(SiftParLeader *ldr, const ParLayout *lay, Relation heap, Relation index, IndexInfo *info, SiftF2Build *leader,
			int nworkers, SortCoordinate sort)
{
	F2BuildShared *sh = ldr->shared;

	memset(ldr->parts, 0, lay->parts_size);
	*sh = (F2BuildShared) {
		.common = {RelationGetRelid(heap), RelationGetRelid(index), info->ii_Concurrent},
		.nparticipants = nworkers + 1,
		.file_private = sift_bulk_run_file_private(index),
		.range_offset = lay->range_offset,
		.range_parts_offset = lay->range_parts_offset,
		.dsa_offset = lay->dsa_offset,
		.dsa_size = lay->dsa_size,
		.range_count = leader->ranges,
		.staged = lay->staged,
		.shared_codecs_dp = InvalidDsaPointer,
		.fuse_dp = InvalidDsaPointer
	};
	sh->derived_stamps = leader->derived.stamps;
	if (leader->derived.probe_bytes > 0)
	{
		sh->derived_probe_offset = lay->shared_size;
		memcpy((char *) sh + sh->derived_probe_offset, leader->derived.probe, leader->derived.probe_bytes);
	}
	SpinLockInit(&sh->mutex);
	sift_par_barrier_init(&sh->phase);
	if (lay->staged)
		init_ranged(sh, lay, leader, ldr->pcxt->seg);
	else
	{
		uint64		first_gen = sift_manifest_new_gen(index, SIFT_F2_BUILD_GENS_PER_PARTICIPANT * sh->nparticipants);

		sh->commit_tranche = build_commit_tranche();
		LWLockInitialize(&sh->commit_lock, sh->commit_tranche);
		pg_atomic_init_u64(&sh->gens.next, first_gen);
		sh->gens.end = first_gen + SIFT_F2_BUILD_GENS_PER_PARTICIPANT * sh->nparticipants;
	}
	init_scan(heap, sh, ldr->snapshot);
	if (lay->sort_bytes > 0)
	{
		sh->sort_offset = lay->scan_end;
		sort->sharedsort = (Sharedsort *) ((char *) sh + lay->scan_end);
		tuplesort_initialize_shared(sort->sharedsort, sh->nparticipants, ldr->pcxt->seg);
	}
	return sh;
}

static void
check_unique(SiftF2Build *leader, SortCoordinate sort, int nparticipants)
{
	if (sort->sharedsort == NULL)
		return;
	sort->isWorker = false;
	sort->nParticipants = nparticipants;
	sift_f2_unique_build_end(sift_f2_unique_build_begin(leader->heap, leader->index, 1, sort), false);
}

static void
lead_ranged_write(F2BuildShared *sh, SiftParLeader *ldr, SiftParMember *phase, IndexInfo *info, SiftF2Build *leader, dsa_area *dsa, SortCoordinate sort)
{
	SiftF2ScopeFuse *fz;

	sift_par_barrier_lead(phase, WAIT_EVENT_PARALLEL_CREATE_INDEX_SCAN);
	if (sift_f2_stage_check_unique(leader->stage, leader, &sh->unique_next))
		sift_par_barrier_lead(phase, WAIT_EVENT_PARALLEL_CREATE_INDEX_SCAN);
	check_unique(leader, sort, ldr->pcxt->nworkers_launched + 1);
	sift_f2_progress_phase(SIFT_F2_PHASE_WRITE);
	sift_progress_build_phase("spill_merge", sh->range_count);
	fz = leader_publish_codecs(sh, leader, ldr->parts, dsa, ldr->pcxt);
	sift_par_barrier_lead(phase, WAIT_EVENT_PARALLEL_CREATE_INDEX_SCAN);
	sift_par_barrier_finish(phase);
	sift_f2_build_stage_merge(leader, &sh->claims);
	if (sift_f2_build_tiny(leader))
	{
		SpinLockAcquire(&sh->mutex);
		sh->tiny = true;
		SpinLockRelease(&sh->mutex);
	}
	if (fz != NULL)
		sift_f2_scope_fuse_par_leader(fz, &sh->fileset, dsa, (const SiftF2BuildRange *) ((const char *) sh + sh->range_offset),
									  RANGE_OUT_OF(sh), sh->range_count, info->ii_Concurrent);
}

static void
lead_ranged_commit(F2BuildShared *sh, IndexInfo *info, SiftF2Build *leader, dsa_area *dsa)
{
	(void) sift_f2_build_commit_ranged(leader);
	sift_f2_build_fuse_end(leader, true, info->ii_Concurrent);
	if (sh->fuse_dp != InvalidDsaPointer)
	{
		sift_f2_scope_fuse_par_cleanup(dsa_get_address(dsa, sh->fuse_dp), dsa);
		dsa_free(dsa, sh->fuse_dp);
		sh->fuse_dp = InvalidDsaPointer;
	}
	if (sh->shared_codecs_dp != InvalidDsaPointer)
	{
		dsa_free(dsa, sh->shared_codecs_dp);
		sh->shared_codecs_dp = InvalidDsaPointer;
	}
	sift_f2_build_note_tiny(leader, sh->tiny);
}

/* The leader scans its share with the launched workers, then commits every participant's parts */
static void
lead(F2BuildShared *sh, SiftParLeader *ldr, SiftParMember *phase, Relation heap, IndexInfo *info, SiftF2Build *leader,
	 SortCoordinate sort, dsa_area *dsa, IndexBuildResult *res)
{
	bool		ranged = sh->staged;
	int			np = ldr->pcxt->nworkers_launched + 1;
	double		reltuples;

	if (ranged)
	{
		sift_f2_build_share(leader, NULL, &sh->gens, NULL);
		sift_f2_build_use_range_out(leader, RANGE_OUT_OF(sh));
		sift_f2_build_stage_begin(leader, true, sh->direct_spill, sh->est_stage_bytes,
								  0, sh->nparticipants, dsa, &sh->fileset, ldr->parts, &sh->pool_used
#ifdef SIFT_TESTING
								  ,&sh->stage_stats
#endif
			);
	}
	else
		sift_f2_build_share(leader, hand_of(ldr->parts), &sh->gens, &sh->commit_lock);
	sift_par_barrier_await(phase, np, WAIT_EVENT_PARALLEL_CREATE_INDEX_SCAN);
	if (!ranged)
		sift_par_barrier_finish(phase);
#ifdef SIFT_TESTING
	sift_test_col_workers = ldr->pcxt->nworkers_launched;
#endif
	reltuples = sift_f2_build_scan(leader, info, sift_table_beginscan_parallel(heap, SCAN_OF(sh)), true,
								   sort->sharedsort != NULL ? sort : NULL);
	if (ranged)
		lead_ranged_write(sh, ldr, phase, info, leader, dsa, sort);
	sift_par_wait(ldr);
	if (!ranged)
		check_unique(leader, sort, np);
	sift_f2_progress_phase(SIFT_F2_PHASE_WRITE);
	sift_progress_build_phase("write", 1);
	if (ranged)
		lead_ranged_commit(sh, info, leader, dsa);
	else
		sift_f2_build_commit_hands(leader, ldr->parts, np);
	sift_progress_build_unit();
	res->heap_tuples = reltuples + sh->reltuples;
	res->index_tuples = sh->indexed;
#ifdef SIFT_TESTING
	sift_test_derived_entity_batches = Max(sift_test_derived_entity_batches, sh->worker_entity_batches);
	sift_f2_build_set_stats(&sh->stage_stats, sh->range_count,
							(int32) pg_atomic_read_u32(&sh->parts_written) + sift_f2_build_parts_written(leader), np - 1);
#endif
}

/* The parallel build of the leader ended; unwind: in a PG_CATCH after sift_error_take, its files closed quietly */
static void
leader_end(SiftParLeader *ldr, SiftParMember *phase, SiftF2Build *leader, bool live, bool entered, bool ranged, dsa_area *dsa, bool unwind)
{
	if (live)
	{
		sift_par_barrier_leave(phase);
		sift_par_stop(ldr);
#ifdef SIFT_TESTING
		if (unwind && sift_f2_stage_stats_cur != NULL)
			sift_f2_build_unique_stats_error(sift_f2_stage_stats_cur);
#endif
		sift_f2_build_abort_ranged(leader);
		if (ranged)
			sift_f2_build_use_range_out(leader, NULL);
	}
	sift_f2_build_drop(leader, unwind);
	if (live)
	{
		ConditionVariableCancelSleep();
		if (dsa != NULL)
			dsa_detach(dsa);
	}
	if (entered)
		sift_par_end(ldr);
}

/*
 * False when no worker could be launched: the leader then builds alone, and the summaries begun for the participants that never came are dropped, for the serial build to
 * begin its own
 */
bool
sift_f2_build_par(Relation heap, Relation index, IndexInfo *info, SiftF2Build *leader, IndexBuildResult *res)
{
	int			nworkers = info->ii_ParallelWorkers;
	MemoryContext cx = CurrentMemoryContext;
	SortCoordinateData sort = {.isWorker = true,.nParticipants = -1};
	SiftParLeader *ldr;
	SiftParMember phase = {0};
	ParLayout	lay = {.staged = sift_f2_build_needs_stage(leader, info)};
	F2BuildShared *sh;
	dsa_area   *volatile dsa = NULL;
	volatile bool live = false;
	volatile bool entered;

	if (nworkers < 1)
		return false;
	if (lay.staged)
		sift_f2_build_fuse_begin(leader);
	ldr = sift_par_enter(info->ii_Concurrent);
	entered = true;
	PG_TRY();
	{
		layout(&lay, leader, ldr->snapshot, nworkers);
		live = entered = sift_par_setup(ldr, "sift_f2_build_worker", nworkers,
									  add_size(lay.shared_size, leader->derived.probe_bytes), lay.parts_size, leader->derived.snapshot);
		if (live)
		{
			sh = init_shared(ldr, &lay, heap, index, info, leader, nworkers, &sort);
			sift_par_barrier_join(&phase, &sh->phase, ldr->pcxt);
			live = entered = false;
			live = entered = sift_par_launch(ldr, "sift_col", index, nworkers, &phase);
		}
		if (live)
		{
			if (lay.staged)
				dsa = dsa_attach_in_place((char *) sh + lay.dsa_offset, ldr->pcxt->seg);
			lead(sh, ldr, &phase, heap, info, leader, &sort, dsa, res);
		}
	}
	PG_CATCH();
	{
		ErrorData  *e = sift_error_take(cx);

		leader_end(ldr, &phase, leader, live, entered, lay.staged, dsa, true);
		sift_error_rethrow(e);
	}
	PG_END_TRY();
	leader_end(ldr, &phase, leader, live, entered, lay.staged, dsa, false);
	return live;
}

static bool
worker_stage_ready(F2BuildShared *sh, SiftF2Build *bs, SiftParMember *phase)
{
	if (!sift_par_barrier_arrive(phase, WAIT_EVENT_PARALLEL_CREATE_INDEX_SCAN))
		return false;
	if (sift_f2_stage_check_unique(bs->stage, bs, &sh->unique_next) &&
		!sift_par_barrier_arrive(phase, WAIT_EVENT_PARALLEL_CREATE_INDEX_SCAN))
		return false;
	return sift_par_barrier_arrive(phase, WAIT_EVENT_PARALLEL_CREATE_INDEX_SCAN);
}

PGDLLEXPORT void sift_f2_build_worker(dsm_segment *seg, shm_toc *toc);

static SiftF2Build *active_worker_build;

static void
worker_abort(int code, Datum arg)
{
	SiftF2Build *bs = active_worker_build;

	if (bs == NULL)
		return;
	active_worker_build = NULL;

	MemoryContextSwitchTo(bs->cx);
	sift_f2_build_drop(bs, true);
}

/* The build of a worker ended; unwind: in a PG_CATCH after sift_error_take, its files closed quietly */
static void
worker_end(SiftParWorker *w, SiftParMember *phase, SiftF2Build *bs, dsa_area *dsa, Oid outer_building, Oid outer_bulk, bool unwind)
{
	ConditionVariableCancelSleep();
	sift_par_barrier_leave(phase);
	active_worker_build = NULL;
	sift_f2_build_drop(bs, unwind);
	if (dsa != NULL)
		dsa_detach(dsa);
	sift_f2_build_end(bs);
	sift_bulk_run_set_building(outer_bulk);
	sift_col_building = outer_building;
	sift_par_worker_end(w);
}

void
sift_f2_build_worker(dsm_segment *seg, shm_toc *toc)
{
	MemoryContext cx = CurrentMemoryContext;
	SiftParWorker w;
	F2BuildShared *sh;
	SiftF2Build *bs;
	double		reltuples;
	SortCoordinateData sort = {.isWorker = true,.nParticipants = -1};
	dsa_area   *volatile dsa = NULL;
	SiftParMember phase = {0};
	bool		ranged;
	Oid			outer_building;
	Oid			outer_bulk;

	sift_par_worker_begin(&w, toc);
	sh = w.shared;
	ranged = sh->staged;
	outer_building = sift_col_building;
	sift_col_building = RelationGetRelid(w.index);
	outer_bulk = sift_bulk_run_set_building(sh->file_private ? RelationGetRelid(w.index) : InvalidOid);
	bs = sift_f2_build_begin(w.heap, w.index, sh->nparticipants);
	sift_shm_register_before_exit(worker_abort, 0);
	active_worker_build = bs;
	if (w.restored)
	{
		bs->derived.snapshot = w.snapshot;
		bs->derived.stamps = sh->derived_stamps;
		if (sh->derived_probe_offset > 0)
			bs->derived.probe = (const SiftDerivedLookupProbe *) ((const char *) sh + sh->derived_probe_offset);
		bs->derived.cx = cx;
	}
	PG_TRY();
	{
		if (ranged)
		{
			sift_f2_build_use_ranges(bs, (const SiftF2BuildRange *) ((const char *) sh + sh->range_offset), sh->range_count);
			sift_f2_build_use_range_out(bs, RANGE_OUT_OF(sh));
			sift_f2_build_share(bs, NULL, &sh->gens, NULL);
			SharedFileSetAttach(&sh->fileset, seg);
			sift_tranche_register(sh->dsa_tranche, SIFT_STAGE_DSA_TRANCHE);
			dsa = dsa_attach_in_place((char *) sh + sh->dsa_offset, seg);
			sift_f2_build_stage_begin(bs, true, sh->direct_spill, sh->est_stage_bytes,
									  ParallelWorkerNumber + 1, sh->nparticipants, dsa, &sh->fileset, w.parts, &sh->pool_used
#ifdef SIFT_TESTING
									  ,&sh->stage_stats
#endif
				);
		}
		else
		{
			sift_tranche_register(sh->commit_tranche, SIFT_BUILD_COMMIT_TRANCHE);
			sift_f2_build_share(bs, hand_of(w.parts), &sh->gens, &sh->commit_lock);
		}
		if (sh->sort_offset != 0)
		{
			sort.sharedsort = (Sharedsort *) ((char *) sh + sh->sort_offset);
			tuplesort_attach_shared(sort.sharedsort, seg);
		}
		sift_par_barrier_join(&phase, &sh->phase, NULL);
		if (!ranged)
			sift_par_barrier_finish(&phase);
		SIFT_F2_GATE(SIFT_F2_GATE_BUILD_SCAN);	/* the workers wait, the leader does not: a test that holds the gate finds a worker still scanning */
		reltuples = sift_f2_build_scan(bs, w.info, sift_table_beginscan_parallel(w.heap, SCAN_OF(sh)), false,
									   sort.sharedsort != NULL ? &sort : NULL);
		if (ranged && worker_stage_ready(sh, bs, &phase))
		{
			sift_par_barrier_finish(&phase);
			worker_take_codecs(sh, bs, dsa);
			sift_f2_build_stage_merge(bs, &sh->claims);
			if (sift_f2_build_tiny(bs))
			{
				SpinLockAcquire(&sh->mutex);
				sh->tiny = true;
				SpinLockRelease(&sh->mutex);
			}
			if (sh->fuse_dp != InvalidDsaPointer)
				sift_f2_scope_fuse_par_worker(dsa_get_address(dsa, sh->fuse_dp), &sh->fileset, dsa);
		}
		add_counts(sh, reltuples, sift_f2_build_rows(bs),
#ifdef SIFT_TESTING
				   sift_f2_build_parts_written(bs)
#else
				   0
#endif
			);
	}
	PG_CATCH();
	{
		ErrorData  *e = sift_error_take(cx);

		worker_end(&w, &phase, bs, dsa, outer_building, outer_bulk, true);
		sift_error_rethrow(e);
	}
	PG_END_TRY();
	worker_end(&w, &phase, bs, dsa, outer_building, outer_bulk, false);
}
