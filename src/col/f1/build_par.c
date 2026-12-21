/*
 * col/f1/build_par.c - parallel CREATE INDEX / REINDEX of a sift_col index. The unit of work is a superblock: every
 * participant (the workers and the leader) claims the next one from a shared counter, scans its 256 heap pages, forms the batch and
 * encodes the unit into segments of its own, written through a SHARED write target after the leader has written the metapage. The
 * leader publishes the segments of all the participants in one directory update. A superblock is in exactly one segment.
 */
#include "postgres.h"

#include <math.h>

#include "access/parallel.h"
#include "access/tableam.h"
#include "core/build_progress.h"
#include "datatype/timestamp.h"
#include "optimizer/paths.h"
#include "pgstat.h"
#include "storage/condition_variable.h"
#include "utils/rel.h"
#include "utils/wait_event.h"

#include "col/f1/build.h"
#include "col/f1/build/int.h"
#include "core/limits.h"
#include "core/memtrack.h"
#include "core/parbuild.h"
#include "core/test_phase.h"
#include "core/waits.h"

/* The directory is shared by the participants: 16 of them leave 7 segments each */
#define MAX_WORKERS		15

/*
 * How many participants a build has is a weighted choice, not a size: B = log2(S) / log2(1.05) against C = G / 3 + W / 5, as for the arrays. Every participant writes segments of its
 * own, interleaved with the others' (a superblock is claimed at a time), and each segment is read by every statement: the floor of a statement grows by a unit's worth (+11% for the
 * count of one value), a lookup of 500 scattered keys through the point directory probes each segment (300,000 rows of 3 columns: 0.315 ms and 1,517 blocks in one segment, 0.577
 * and 2,527 in two; 600,000: 0.288 ms and 1,538, 1.049 and 3,553 in three), the index takes 4.3% more bytes, and the merge that restores one segment (0.24 s for 1,000,000 rows) costs
 * more than the build saved. What a participant saves is the build time: alone 107, 206 and 345 ms for 300,000, 600,000 and 1,000,000 rows of 3 columns (0.115 us a value), with
 * participants p about T / p + 25 ms a participant (94, 141 and 190 ms for 2, 3 and 3). Scored in the log scale of the formula, the build counts once (B of its speedup), a further
 * segment costs the floor (2.2) and its bytes (1.5) and, where the index has a point directory, one class of ten, the lookups (1.3): 300,000 rows of 3 columns are built alone, 600,000
 * and 1,000,000 by two, 1,000,000 rows of 13 columns by three, and a table of 10,000,000 rows of 13 columns by four where the server allows them. A table that sets parallel_workers,
 * a server that lowers min_parallel_table_scan_size and a test that lowers the limit below have the participants they ask for.
 */
#define PAR_BUILD_ROWS	150000
#define PAR_NS_VALUE	115.0		/* the serial build of one value of one column, ns */
#define PAR_MS_PART		25.0		/* what a participant costs the build: its start, its share of the publication, ms */
#define PAR_B_FLOOR		2.2			/* a further segment: the floor of a statement, +11%, in the steps of 5% */
#define PAR_B_BYTES		1.5			/* ... its bytes, 4.3% / 3 */
#define PAR_B_LOOKUP	1.3			/* ... and the lookups of a point directory, one class of ten */

/* the participants (the leader included) that the weighted choice gives a build of rows rows of cols columns, at most maxp; 1 builds alone */
static int
par_participants(double rows, int cols, bool point_dir, int maxp)
{
	double		serial = rows * cols * PAR_NS_VALUE / 1e6,
				best = 0;
	int			chosen = 1;

	for (int p = 2; p <= maxp; p++)
	{
		double		score = log2(serial / (serial / p + PAR_MS_PART * p)) / log2(1.05) - (p - 1) * (PAR_B_FLOOR + PAR_B_BYTES + (point_dir ? PAR_B_LOOKUP : 0));

		if (score > best)
		{
			best = score;
			chosen = p;
		}
	}
	return chosen;
}

/* The segments of a participant: slot i is worker i, the last launched one the leader's */
Size
sift_colp_part_size(int segcap)
{
	return MAXALIGN(offsetof(SiftColPart, segs) + segcap * sizeof(SiftSegEntry));
}

SiftColPart *
sift_colp_part(char *parts, int segcap, int slot)
{
	return (SiftColPart *) (parts + slot * sift_colp_part_size(segcap));
}

/* The segments of every participant that wrote one */
SiftSegEntry *
sift_colp_collect(char *parts, int segcap, int nslots, int *nsegs)
{
	SiftSegEntry *segs;

	*nsegs = 0;
	for (int slot = 0; slot < nslots; slot++)
		*nsegs += sift_colp_part(parts, segcap, slot)->nsegs;
	if (*nsegs > SIFT_DIR_WIDE_MAX)
		ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED), errmsg("sift_col build needs more than %d segments", SIFT_DIR_WIDE_MAX),
						errhint("Raise maintenance_work_mem: each segment holds up to half of it.")));
	segs = palloc(*nsegs * sizeof(SiftSegEntry));
	*nsegs = 0;
	for (int slot = 0; slot < nslots; slot++)
	{
		SiftColPart *part = sift_colp_part(parts, segcap, slot);

		memcpy(segs + *nsegs, part->segs, part->nsegs * sizeof(SiftSegEntry));
		*nsegs += part->nsegs;
	}
	return segs;
}

void
sift_colp_gate_init(SiftColParGate *g)
{
	pg_atomic_init_u32(&g->ready, 0);
	ConditionVariableInit(&g->readycv);
	SpinLockInit(&g->mutex);
	g->reltuples = 0;
	g->indexed = 0;
}

void
sift_colp_gate_open(SiftColParGate *g, Relation index)
{
	sift_colb_init_meta(index);
	pg_atomic_write_membarrier_u32(&g->ready, 1);
	ConditionVariableBroadcast(&g->readycv);
}

void
sift_colp_gate_await(SiftColParGate *g)
{
	ConditionVariablePrepareToSleep(&g->readycv);
	while (pg_atomic_read_membarrier_u32(&g->ready) == 0)
		ConditionVariableSleep(&g->readycv, sift_wait_event(SIFT_WAIT_BUILD_GATE));
	ConditionVariableCancelSleep();
}

void
sift_colp_gate_add_counts(SiftColParGate *g, double reltuples, double indexed)
{
	SpinLockAcquire(&g->mutex);
	g->reltuples += reltuples;
	g->indexed += indexed;
	SpinLockRelease(&g->mutex);
}

typedef struct ColShared
{
	SiftParCommon common;
	BlockNumber nblocks;		/* of the heap when the build started */
	uint32		nsbs;			/* superblocks of those */
	Size		budget;			/* of the segment writer of a participant */
	int			segcap;			/* segments of a participant (sift_colb_segs_bound) */
	int			nslots;			/* participants planned (the leader included): the size of the parts */
	int			nlaunched;		/* workers launched, set before ready */
	BlockNumber gap;			/* the blocks reserved in front of the segments for the merge of the leader, gapn of them */
	uint32		gapn;
	pg_atomic_uint32 next;		/* the next superblock nobody has claimed */
	ColScanAcc	scan;			/* what the formula of the strings looked at, for the NOTICE of the leader */
	SiftColParGate gate;
} ColShared;

void
sift_colp_finish_part(SiftColPart *part, ColBuild *b, SiftWriteTarget *wt, SiftColParGate *gate, double reltuples)
{
	sift_wt_finish(wt);
	sift_colp_gate_add_counts(gate, reltuples, sift_colb_rows(b));
	sift_colb_free(b);
	(void) part;
}

static SiftColPart *
part_of(const ColShared *sh, char *parts, int slot)
{
	return sift_colp_part(parts, sh->segcap, slot);
}

/*
 * A participant claims whole superblocks, the first one by its slot so that every participant has a share whenever the table has
 * enough, whatever the speed of the workers' start.
 */
static void
participate(ColShared *sh, char *parts, int slot, Relation heap, Relation index, IndexInfo *info, Snapshot snapshot)
{
	SiftColPart *part = part_of(sh, parts, slot);
	SiftWriteTarget *wt = sift_wt_begin(index, SIFT_WRITE_SHARED);
	ColBuild   *b = sift_colb_begin(index, wt, sh->budget, part->segs, sh->segcap, true, sh->nlaunched + 1, !sh->common.isconcurrent);
	double		reltuples = 0;

	PG_TRY();
	{
		sift_colb_scan_watch(&sh->scan);
		for (uint32 sb = slot; sb < sh->nsbs; sb = pg_atomic_fetch_add_u32(&sh->next, 1))
		{
#ifdef SIFT_TESTING
			if (sift_test_col_fail_sb == sb + 1)
				elog(ERROR, "sift test: the participant of superblock %u fails", sb);	/* check-errors: allow */
#endif
			reltuples += sift_colb_scan_sb(b, heap, info, snapshot, sb, sh->nblocks);
		}
		part->nsegs = sift_colb_end(b);
	}
	PG_FINALLY();
	{
		sift_colb_scan_watch(NULL);
	}
	PG_END_TRY();
	sift_colp_finish_part(part, b, wt, &sh->gate, reltuples);
}

/* The workers need the metapage and the superblocks to share before they allocate a block */
static void
open_gate(ColShared *sh, Relation heap, Relation index, int nlaunched)
{
	sh->gapn = nlaunched > 0 ? sift_col_build_gap(heap, index) : 0;	/* the leader alone leaves no peers */
#ifdef SIFT_TESTING
	if (sift_test_col_gap_blocks >= 0)
		sh->gapn = sift_test_col_gap_blocks;
#endif
	if (sh->gapn > 0)
		sh->gap = sift_alloc_extent(index, sh->gapn, SIFT_PT_FREE, 0, NULL);
	sh->nlaunched = nlaunched;
	sh->budget = sift_colb_budget(nlaunched + 1);	/* fewer participants than planned share the memory between fewer */
	pg_atomic_write_u32(&sh->next, nlaunched + 1);
	sift_colp_gate_open(&sh->gate, index);
}

static void
init_shared(ColShared *sh, Relation index, IndexInfo *info, BlockNumber nblocks, int nslots)
{
	*sh = (ColShared) {.common = {index->rd_index->indrelid, RelationGetRelid(index), info->ii_Concurrent},
		.nblocks = nblocks, .nslots = nslots,
		.budget = sift_colb_budget(nslots)};
	sh->nsbs = ((uint64) sh->nblocks + SIFT_SB_PAGES - 1) >> SIFT_SB_SHIFT;
	sh->segcap = sift_colb_segs_bound(index, sh->nsbs);
	sift_colp_gate_init(&sh->gate);
	pg_atomic_init_u32(&sh->next, 0);
	SpinLockInit(&sh->scan.mutex);
}

/*
 * Does a parallel build pay? Without key_cut the participants take disjoint superblocks and their segments stay as they are: the scan is shared and nothing follows
 * (1,000,000 rows of 13 columns: 1,700 ms alone, 780 ms with 2 workers, 340 ms with 8). With key_cut every participant holds all the keys, and the merge that follows
 * rewrites every row; the workers can only take it in slices of the key range, which read every input again (instructions +77%, WAL twice, the file longer by the
 * segments of the participants), and a concurrent build has no such merge at all: its participants' runs, each holding every key, would stay as the index. On the tip
 * (the rewrite of one process is 2.2 times faster than when the slices were measured, and the grouped order arrays are built by default) it does not pay at any size measured:
 * 13 columns, 1,000,000 rows, 64 MB of `maintenance_work_mem`: 3,223 ms alone, 3,769 with 4 workers and 3,998 with 8 (CPU 3,201 / 3,736 / 3,962 ms of the backend alone);
 * 4,000,000 rows: 13.7 s alone, 28.5 s with 4 and 29.1 s with 8 on one core, so a key_cut index is built by one process, whichever form of CREATE INDEX or REINDEX makes it, and
 * its rows go to the files of the ranges of the key (col/f1/build/spill.c): the key is in one unit when the build ends (the test option sift.test_col_parallel_always keeps the
 * participants' build for the tests of their merge).
 */
static bool
build_pays(Relation index, IndexInfo *info)
{
	if (!sift_col_key_cut(sift_col_rel(index)))
		return true;
#ifdef SIFT_TESTING
	if (sift_test_col_parallel_always)
		return true;
#endif
	return false;
}

/* NULL when no worker could be launched: nothing is written and the caller builds alone */
static SiftParLeader *
begin_parallel(Relation heap, Relation index, IndexInfo *info)
{
	const int	max_w = (int) sift_limit(par_build_workers, MAX_WORKERS);
	int			nworkers = Min(info->ii_ParallelWorkers, max_w);
	SiftParLeader *ldr;
	ColShared  *sh;
	BlockNumber pages;
	BlockNumber nblocks;
	uint32		nsbs;
	double		tuples,
				allvisfrac;

	if (RelationGetParallelWorkers(heap, -1) < 0)
	{
		int			limit = sift_limit(par_build_rows, PAR_BUILD_ROWS);

		table_relation_estimate_size(heap, NULL, &pages, &tuples, &allvisfrac);
		if (limit != PAR_BUILD_ROWS || min_parallel_table_scan_size < 1024)
			nworkers = Min(nworkers, (int) Min(tuples / (limit * Min(1.0, min_parallel_table_scan_size / 1024.0)), max_w) - 1);
		else
			nworkers = par_participants(tuples, index->rd_index->indnatts, *sift_col_options_point_tid_columns(index) != '\0',
										Min(nworkers, max_w) + 1) - 1;
	}
	if (nworkers < 1)
		return NULL;
	ldr = sift_par_enter(info->ii_Concurrent);
	nblocks = RelationGetNumberOfBlocks(heap);
	nsbs = ((uint64) nblocks + SIFT_SB_PAGES - 1) >> SIFT_SB_SHIFT;
	if (!sift_par_setup(ldr, "sift_col_build_worker", nworkers, sizeof(ColShared),
						mul_size(sift_colp_part_size(sift_colb_segs_bound(index, nsbs)), nworkers + 1), info->ii_Concurrent ? ldr->snapshot : NULL))
		return NULL;
	sh = ldr->shared;
	init_shared(sh, index, info, nblocks, nworkers + 1);
	if (!sift_par_launch(ldr, "sift_col", index, nworkers, NULL))
		return NULL;
	open_gate(sh, heap, index, ldr->pcxt->nworkers_launched);
	return ldr;
}

/*
 * The second phase: the merge of the segments the participants left, by key range. The workers of the scan are gone, so a second round is launched on the
 * same pattern; each participant takes the next slice of the key range until there are none (sift_col_merge_slice), and the leader makes the one switch of
 * the directory that puts the slices in the place of the segments. Nothing is visible before it, so an error in a worker ends the build as one in the scan.
 */
#define MERGE_ROW_BYTES	16

typedef struct MergeShared
{
	SiftParCommon common;
	int			n;
	int			nslices;
	int			nparticipants;	/* the leader and the workers the merge asked for: they divide maintenance_work_mem */
	int			nmax;			/* the segments a slice may write: its writer is cut by its share of that memory */
	pg_atomic_uint32 next;
	SiftSegEntry in[FLEXIBLE_ARRAY_MEMBER];
} MergeShared;

static void
merge_slices(MergeShared *sh, SiftSegEntry *out, Relation index)
{
	uint32		i;

	while ((i = pg_atomic_fetch_add_u32(&sh->next, 1)) < sh->nslices)
		sift_col_merge_slice(index, sh->in, sh->n, i, sh->nslices, sh->nparticipants, sh->nmax, &out[(Size) i * sh->nmax]);
}

/* the segments a slice may write: its writer holds at most its share of maintenance_work_mem, which the rows of a narrow segment fill in a few bytes each (MERGE_ROW_BYTES of memory for a byte of segment at the least) */
static int
merge_slice_room(const SiftSegEntry *in, int n, int nparticipants, int nslices)
{
	uint64		bytes = 0;
	Size		writer = Max(sift_col_merge_writer_budget(nparticipants), 1);

	for (int i = 0; i < n; i++)
		bytes += in[i].bytes;
	return (int) Min((uint64) 2 + bytes / nslices * MERGE_ROW_BYTES / writer, (uint64) SIFT_DIR_WIDE_MAX);
}

bool
sift_colp_merge(Relation index, const SiftSegEntry *in, int n, int nworkers, int nslices, TimestampTz start, bool partitions)
{
	SiftParLeader *ldr = sift_par_enter(false);
	MergeShared *sh;
	SiftSegEntry *out,
			   *made;
	int			nout = 0;
	int			nmax = merge_slice_room(in, n, nworkers + 1, nslices);

	if (!sift_par_setup(ldr, "sift_col_merge_worker", nworkers, offsetof(MergeShared, in) + n * sizeof(SiftSegEntry), (Size) nslices * nmax * sizeof(SiftSegEntry), NULL))
		return false;
	sh = ldr->shared;
	out = ldr->parts;
	*sh = (MergeShared) {.common = {InvalidOid, RelationGetRelid(index), false}, .n = n, .nslices = nslices, .nparticipants = nworkers + 1, .nmax = nmax};
	pg_atomic_init_u32(&sh->next, 0);
	memcpy(sh->in, in, n * sizeof(SiftSegEntry));
	memset(out, 0, (Size) nslices * nmax * sizeof(SiftSegEntry));
	if (!sift_par_launch(ldr, "sift_col", index, nworkers, NULL))
		return false;
	merge_slices(sh, out, index);
	sift_par_wait(ldr);
	made = palloc((Size) nslices * nmax * sizeof(SiftSegEntry));
	for (int i = 0; i < nslices * nmax; i++)
		if (out[i].ndocs > 0)
			made[nout++] = out[i];
	sift_par_end(ldr);
	sift_col_merge_switch(index, in, n, made, nout, start, 0, partitions ? nout : 0, NULL, NULL);
	return true;
}

PGDLLEXPORT void sift_col_merge_worker(dsm_segment *seg, shm_toc *toc);

void
sift_col_merge_worker(dsm_segment *seg, shm_toc *toc)
{
	SiftParWorker w;

	sift_par_worker_begin(&w, toc);
	merge_slices(w.shared, w.parts, w.index);
	sift_par_worker_end(&w);
}

IndexBuildResult *
sift_colp_build(Relation heap, Relation index, IndexInfo *info)
{
	IndexBuildResult *res;
	SiftParLeader *ldr;
	ColShared  *sh;
	SiftSegEntry *segs;
	int			nsegs;
	BlockNumber gap;
	uint32		gapn;
	int			nmerge;

	if (!build_pays(index, info))
		return NULL;
	ldr = begin_parallel(heap, index, info);
	if (ldr == NULL)
		return NULL;
	sh = ldr->shared;
	res = palloc0(sizeof(IndexBuildResult));
	sift_build_heap_total(heap);
	pgstat_progress_update_param(PROGRESS_SCAN_BLOCKS_TOTAL, sh->nblocks);
	pgstat_progress_update_param(PROGRESS_CREATEIDX_SUBPHASE, SIFT_COL_PHASE_SCAN);
	participate(sh, ldr->parts, sh->nlaunched, heap, index, info, ldr->snapshot);
	sift_par_wait(ldr);
	sift_colb_scan_report(index, &sh->scan);
	pgstat_progress_update_param(PROGRESS_CREATEIDX_SUBPHASE, SIFT_COL_PHASE_WRITE);
#ifdef SIFT_TESTING
	sift_test_phase_wait(SIFT_TEST_PHASE_COL_BUILD_WRITE);
#endif
	res->heap_tuples = sh->gate.reltuples;
	res->index_tuples = sh->gate.indexed;
#ifdef SIFT_TESTING
	sift_test_col_workers = sh->nlaunched;
#endif
	segs = sift_colp_collect(ldr->parts, sh->segcap, sh->nlaunched + 1, &nsegs);
	gap = sh->gap;
	gapn = sh->gapn;
	nmerge = info->ii_Concurrent ? 0 : sh->nlaunched;
	sift_par_end(ldr);
	sift_colb_publish(index, segs, nsegs, !info->ii_Concurrent && sift_col_track_on(index));
	sift_col_build_merge(index, gap, gapn, nmerge);
	return res;
}

PGDLLEXPORT void sift_col_build_worker(dsm_segment *seg, shm_toc *toc);

void
sift_col_build_worker(dsm_segment *seg, shm_toc *toc)
{
	SiftParWorker w;

	sift_par_worker_begin(&w, toc);
	sift_colp_gate_await(&((ColShared *) w.shared)->gate);
#ifdef SIFT_TESTING
	sift_test_phase_wait(SIFT_TEST_PHASE_COL_BUILD_SCAN);	/* a test holds the advisory lock to find a worker that is still scanning */
#endif
	participate(w.shared, w.parts, ParallelWorkerNumber, w.heap, w.index, w.info, w.snapshot);
	sift_par_worker_end(&w);
}

#ifdef SIFT_TESTING
PG_FUNCTION_INFO_V1(sift_test_par_participants);
Datum
sift_test_par_participants(PG_FUNCTION_ARGS)
{
	PG_RETURN_INT32(par_participants((double) PG_GETARG_INT64(0), PG_GETARG_INT32(1), PG_GETARG_BOOL(2), PG_GETARG_INT32(3)));
}
#endif
