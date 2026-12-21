/*
 * core/f1/space/space.c - giving space back to the file: the orphan sweep, the truncation of the free end and the VACUUM space step
 * that moves the segments at the end of the file down (core/f1/store/store.h P7).
 */
#include "postgres.h"

#include "access/xact.h"
#include "common/int.h"
#include "miscadmin.h"
#include "commands/defrem.h"
#include "nodes/parsenodes.h"
#include "postmaster/autovacuum.h"
#include "storage/lmgr.h"
#include "storage/proc.h"
#include "tcop/pquery.h"
#include "utils/portal.h"
#include "utils/rel.h"
#include "utils/timestamp.h"

#include "core/f1/lane.h"
#include "core/maint/pacer.h"
#include "core/maint/maint.h"
#include "core/maint/int.h"
#include "core/maint/dir_maint.h"
#include "core/maint/vacuum.h"
#include "core/ops.h"
#include "core/restrict.h"
#include "core/waits.h"
#include "core/cmp.h"

/* VACUUM's truncation of a heap gives back at least this many blocks, or a 16th of the relation */
/* STOR[STOR-F2-08]: F1 freelist truncate floor and min-run blindness (8 MB / 128 KB holes) */
#define TRUNCATE_MIN_BLOCKS	1000
#define TRUNCATE_FRACTION	16

static bool space_worth(int64 blocks, BlockNumber nblocks);

/*
 * The scan for candidates runs without blocking appenders. A segment created meanwhile (allocated before it is in the directory) is excluded by
 * marking the blocks of the segments the scan did not see, under the lock that serializes creations: the hold is the new segments, not the index.
 */
int64
sift_maint_orphan_sweep(Relation index)
{
	SiftDirSnapshot *seen;
	Bitmapset  *cand = sift_store_orphans(index, &seen);
	SiftDirSnapshot *snap;
	Bitmapset  *ref;
	SiftExtent *ext;
	int			n;
	int64		freed;

	if (bms_is_empty(cand))
		return 0;
	/* a load of a table whose workers write groups that are in no directory yet: its blocks look like orphans, the next VACUUM sweeps */
	if (!ConditionalLockPage(index, SIFT_LOAD_LOCK_BLKNO, ExclusiveLock))
	{
		sift_dir_free(seen);
		bms_free(cand);
		return 0;
	}
	LockPage(index, SIFT_ACTIVE_LOCK_BLKNO, ExclusiveLock);
	snap = sift_dir_read(index);
	ref = sift_store_segment_blocks_since(index, snap, seen);
	cand = bms_del_members(cand, ref);
	ext = sift_store_block_extents(cand, &n);
	freed = bms_num_members(cand);
	if (n > 0)
		sift_dir_update(index, &(SiftDirChange) {.release = ext,.nrelease = n,.extra = InvalidBuffer});
	UnlockPage(index, SIFT_ACTIVE_LOCK_BLKNO, ExclusiveLock);
	UnlockPage(index, SIFT_LOAD_LOCK_BLKNO, ExclusiveLock);
	sift_dir_free(snap);
	sift_dir_free(seen);
	bms_free(ref);
	bms_free(cand);
	pfree(ext);
	return freed;
}

/*
 * A standby replays the lock record of an AccessExclusiveLock before it cuts the file, and waits for every query that holds the relation, up to
 * max_standby_streaming_delay (then cancels it; hot_standby_feedback does not help): the replay stalls for as long as a long query on the standby runs. A b-tree
 * is never cut, so the blocks stay free for the next rewrite while a physical standby streams.
 */
bool
sift_maint_standby_streams(void)
{
	return sift_maint_standby_info(NULL, NULL);
}

/* The file of this relation was made by this transaction (CREATE INDEX, REINDEX): no query of a standby can hold it before the commit */
bool
sift_maint_file_is_new(Relation rel)
{
	return rel->rd_createSubid != InvalidSubTransactionId || rel->rd_firstRelfilelocatorSubid != InvalidSubTransactionId;
}

/*
 * The new index of a concurrent build is not ready until its build ends: no query reads it and no insert reaches it. Its file is cut under an ExclusiveLock, which a standby
 * does not replay (it would wait for every query that planned on the table since the index entered the catalog, which hold a lock on it)
 */
static LOCKMODE
cut_lock(Relation rel)
{
	return rel->rd_rel->relkind == RELKIND_INDEX && !rel->rd_index->indisready ? ExclusiveLock : AccessExclusiveLock;
}

#define CUT_LOCK_WAIT_MS	250
#define CUT_LOCK_NAP_MS		5

static bool cut_nowait = false;

void
sift_maint_cut_nowait(bool on)
{
	cut_nowait = on;
}

/*
 * The executor opens every index of a table, the one of a concurrent build that is not ready included, and a reader or a writer holds a lock on a ready one for the length of
 * its statement: on a busy table the lock is rarely free at one instant. Like the tail cut of format 2 (SIFT_TAIL_SHRINK_WAIT_MS) the cut asks again every 5 ms for
 * 250 ms, conditionally, so that nobody queues behind the request; lock_timeout, when set and shorter, ends the wait, and a cancel ends it at once. The background
 * worker asks once: it holds the maintenance lock between its steps and the next step asks again. So does sift.table_maintain() (sift_maint_cut_nowait): its
 * contract is a pass that takes only what is free now and says busy otherwise, which a call from a client backend must keep.
 */
static bool
cut_lock_try(Relation rel, LOCKMODE mode, int *waited_ms)
{
	int			wait_ms = LockTimeout > 0 ? Min(LockTimeout, CUT_LOCK_WAIT_MS) : CUT_LOCK_WAIT_MS;
	int			waited;

	if (MyBackendType == B_BG_WORKER || cut_nowait)
		wait_ms = 0;

	for (waited = 0;; waited += CUT_LOCK_NAP_MS)
	{
		if (ConditionalLockRelation(rel, mode))
			break;
		if (waited >= wait_ms)
		{
			if (MyBackendType == B_BG_WORKER)
				sift_pacer_note_lock_yield(RelationGetRelid(rel));
			*waited_ms = waited;
			return false;
		}
		CHECK_FOR_INTERRUPTS();
		sift_wait(SIFT_WAIT_TAIL_LOCK, CUT_LOCK_NAP_MS);
	}
	return true;
}

/* Is the statement being run a VACUUM (VERBOSE)? An index access method is told DEBUG2 whatever the options (IndexVacuumInfo.message_level), so the statement is looked at */
static bool
vacuum_verbose(void)
{
	ListCell   *lc;

	if (ActivePortal == NULL)
		return false;
	foreach(lc, ActivePortal->stmts)
	{
		PlannedStmt *ps = lfirst(lc);

		if (IsA(ps, PlannedStmt) && ps->utilityStmt != NULL && IsA(ps->utilityStmt, VacuumStmt))
			foreach_node(DefElem, opt, ((VacuumStmt *) ps->utilityStmt)->options)
				if (strcmp(opt->defname, "verbose") == 0)
					return defGetBoolean(opt);
	}
	return false;
}

/*
 * A cut that does not happen says so once per VACUUM, with the blocks that stay in the file: at INFO under VACUUM VERBOSE, and at LOG in an autovacuum that logs
 * (log_autovacuum_min_duration >= 0). The worker's DEBUG1 stays.
 */
static int
skip_level(int elevel)
{
	if (elevel != DEBUG2)
		return elevel;
	if (AmAutoVacuumWorkerProcess() && Log_autovacuum_min_duration >= 0)
		return LOG;
	return vacuum_verbose() ? INFO : elevel;
}

static SiftShrinkBlock cut_why = SIFT_SHRINK_OPEN;

/* The INFO line of a cut that did not happen (space_say.c), and what kept it, which the metapage notes */
static void
cut_skipped(Relation rel, const char *what, int elevel, CutSkip why, int64 blocks, int waited, int64 more)
{
	cut_why = sift_cut_say_skipped(rel, what, skip_level(elevel), why, blocks, waited, more);
}

/*
 * The online cut and shrink (no AccessExclusiveLock: readers are never kept out, a writer waits for the cut of the free end only) are the way to give blocks back on an index
 * that a reader or a writer holds all the time: the VACUUM whose AccessExclusiveLock was refused uses them as a standby that streams makes it, on the horizon
 * of the blocks that left. cut_busy: the last cut asked for its lock in vain (sift_maint_cut_lock_busy); cut_fallback: the online path is on for this VACUUM.
 */
static bool cut_busy = false;
static int	cut_busy_ms = 0;
static bool cut_fallback = false;

static bool
online_fallback_possible(Relation rel)
{
	return rel->rd_rel->relkind == RELKIND_INDEX && cut_lock(rel) == AccessExclusiveLock && !sift_maint_file_is_new(rel) && !RecoveryInProgress();
}

bool
sift_maint_cut_lock_busy(void)
{
	return cut_busy;
}

/* What the online cut did in place of the cut that waited for its lock: one report per VACUUM, with the blocks it moved and the blocks it gave back */
typedef struct ShrinkNote
{
	SiftShrinkBlock why;
	TimestampTz shrunk;			/* 0: the file was not cut */
} ShrinkNote;

static bool
stamp_shrink(SiftMetaPageData *meta, void *arg)
{
	const ShrinkNote *n = arg;

	if (meta->shrink_blocked == n->why && n->shrunk == 0)
		return false;
	meta->shrink_blocked = n->why;
	if (n->shrunk != 0)
		meta->last_shrink = n->shrunk;
	return true;
}

static void
sift_maint_note_shrink(Relation rel, SiftShrinkBlock why, bool shrunk)
{
	ShrinkNote	n = {why, shrunk ? GetCurrentTimestamp() : 0};

	if (rel->rd_rel->relkind != RELKIND_INDEX || RecoveryInProgress())
		return;
	/* a cut with no reason of its own that leaves blocks free but not reusable yet: a snapshot that may still read them holds them */
	if (why == SIFT_SHRINK_OPEN)
	{
		SiftFreeStats fs = sift_store_free_stats(rel);

		if (sift_maint_space_worth(fs.blocks - fs.reusable, RelationGetNumberOfBlocks(rel)))
			n.why = SIFT_SHRINK_SNAPSHOT;
	}
	sift_meta_update(rel, stamp_shrink, &n);
}

void
sift_maint_report_fallback(Relation index, int elevel, uint64 moved, BlockNumber freed)
{
	cut_skipped(index, "index", elevel, SKIP_FALLBACK, moved / BLCKSZ, cut_busy_ms, freed);
	sift_maint_note_shrink(index, SIFT_SHRINK_OPEN, freed > 0);
}

void
sift_maint_online_fallback(bool on)
{
	cut_fallback = on;
	if (!on)
		cut_busy = false;
}

static const char *
cut_what(Relation rel)
{
	return rel->rd_rel->relkind == RELKIND_INDEX ? "index" : "table";
}

/* The lock of a cut of the file, only if it is free right now and no standby would stall on it: the mode taken, which the caller releases (cut_lock can change while the cut runs); NoLock when not taken */
static LOCKMODE
lock_for_cut(Relation rel, const char *what, int elevel)
{
	LOCKMODE	mode = cut_lock(rel);
	int			waited;

	if (mode == AccessExclusiveLock && !sift_maint_file_is_new(rel) && sift_maint_standby_streams())
	{
		cut_skipped(rel, what, elevel, SKIP_STANDBY, sift_store_free_stats(rel).blocks, 0, 0);
		return NoLock;
	}
	if (!cut_lock_try(rel, mode, &waited))
	{
		/* the cut that needs no lock beyond the ExclusiveLock of the online cut is the next thing the VACUUM tries (sift_maint_online_fallback), and says what it finds */
		if (online_fallback_possible(rel))
		{
			cut_busy = true;
			cut_busy_ms = waited;
			cut_why = SIFT_SHRINK_LOCK;
		}
		else
			cut_skipped(rel, what, elevel, SKIP_LOCK, sift_store_free_stats(rel).blocks, waited, 0);
		return NoLock;
	}
	return mode;
}

/*
 * A standby streams: an AccessExclusiveLock would make its replay wait for every query that holds the index. The free end that the horizon
 * (held back by the feedback of the standby) says no snapshot can read any more is cut under an ExclusiveLock instead, which a standby
 * does not replay: nothing reads those blocks, as nothing reads a block that a rewrite reuses. Nothing is moved.
 */
static BlockNumber
online_cut(Relation index, int elevel)
{
	BlockNumber volatile freed = 0;
	BlockNumber tail;

	cut_why = SIFT_SHRINK_OPEN;
	sift_store_cut_online(true);
	PG_TRY();
	{
		tail = sift_store_tail_blocks(index);
		if (tail > 0 && (tail >= TRUNCATE_MIN_BLOCKS || tail >= RelationGetNumberOfBlocks(index) / TRUNCATE_FRACTION))
		{
			int			waited;

			if (cut_lock_try(index, ExclusiveLock, &waited))
			{
				freed = sift_store_truncate(index);
				UnlockRelation(index, ExclusiveLock);
			}
			else
				cut_skipped(index, "index", elevel, SKIP_LOCK, sift_store_free_stats(index).blocks, waited, 0);
		}
		else
		{
			/* what the horizon holds back is cut by a later VACUUM, once the snapshots that may read it are gone */
			SiftFreeStats fs = sift_store_free_stats(index);

			if (space_worth(fs.blocks - fs.reusable, RelationGetNumberOfBlocks(index)))
				cut_skipped(index, "index", elevel, SKIP_SNAPSHOT, fs.blocks - fs.reusable, 0, 0);
		}
	}
	PG_FINALLY();
	{
		sift_store_cut_online(false);
	}
	PG_END_TRY();
	sift_maint_note_shrink(index, cut_why, freed > 0);
	if (freed > 0)
		sift_cut_say_truncated(index, "index", elevel, freed, true);
	return freed;
}

static bool
online_cut_wanted(Relation rel)
{
	return online_fallback_possible(rel) && (cut_fallback || sift_maint_standby_streams());
}

/*
 * Gives the free blocks at the end of the file back to the operating system, like VACUUM does for a
 * heap: when they are worth an exclusive lock, and only if AccessExclusiveLock on the index is free
 * right now (any scan, insert or step of the worker holds a lock on it), released as soon as the file
 * is cut (core/f1/store/store.h P7). The caller holds the maintenance lock exclusively.
 */
void
sift_maint_truncate(Relation index, int elevel)
{
	BlockNumber tail;
	BlockNumber freed;
	LOCKMODE	held;

	/* The lock is WAL-logged for a standby, which takes a transaction id */
	if (sift_xid_unassignable())
		return;
	if (online_cut_wanted(index))
	{
		(void) online_cut(index, elevel);
		return;
	}
	tail = sift_store_tail_blocks(index);
	if (tail == 0 || (tail < TRUNCATE_MIN_BLOCKS && tail < RelationGetNumberOfBlocks(index) / TRUNCATE_FRACTION))
		return;
	if ((held = lock_for_cut(index, "index", elevel)) == NoLock)
		return;
	freed = sift_store_truncate(index);
	UnlockRelation(index, held);
	if (freed > 0)
		sift_cut_say_truncated(index, "index", elevel, freed, false);
}

/* A coarse candidate screen only; sift_store_relocate plans exact extent reservations with the allocator before accepting a move. */
#define SPACE_MIN_RUN		16
#define SPACE_ROUNDS		64		/* rounds of one call of sift_maint_space_rounds */
#define SPACE_QUANTUM		((uint64) 16 << 20)	/* what a round copies at least under the lock, which is let go between rounds */

static bool
space_worth(int64 blocks, BlockNumber nblocks)
{
	return blocks > 0 && (blocks >= TRUNCATE_MIN_BLOCKS || blocks >= nblocks / TRUNCATE_FRACTION);
}

/* The bytes the space step copied since sift_maint_space_budget began (a round that moves segments down may cut nothing yet) */
static uint64 space_copied;

/* Set between the rounds of one VACUUM once one copied something: the shift goes on to the end whatever the free blocks left below */
static bool space_resume;

/* A segment of the directory, as the space step sees it: where its blocks end and how many it takes */
typedef struct SpaceSeg
{
	uint64		gen;
	uint64		blocks;
	BlockNumber end;
} SpaceSeg;

static int
cmp_space_end_desc(const void *a, const void *b)
{
	return pg_cmp_u32(((const SpaceSeg *) b)->end, ((const SpaceSeg *) a)->end);
}

/* The segments of the directory with the blocks they take and where they end, the highest end first */
static int
space_segments(Relation rel, const SiftDirSnapshot *snap, SpaceSeg *seg)
{
	int			n = 0;

	for (int i = 0; i < snap->nsegs; i++)
	{
		const SiftSegEntry *e = &snap->segs[i];
		int			k;
		SiftExtent *ext = e->kind == SIFT_SEG_IMMUTABLE ? sift_store_immutable_extents(rel, e, &k) : sift_lane_extents(rel, e, &k);

		seg[n] = (SpaceSeg) {.gen = e->gen};
		for (int x = 0; x < k; x++)
		{
			seg[n].blocks += ext[x].nblocks;
			seg[n].end = Max(seg[n].end, ext[x].start + ext[x].nblocks);
		}
		pfree(ext);
		n++;
	}
	qsort(seg, n, sizeof(SpaceSeg), cmp_space_end_desc);
	return n;
}

/*
 * Rank tail prefixes by the expected file shrinkage within the remaining copy allowance. The destination boundary already includes
 * the free capacity occupied by the copies: subtracting their size again would reject useful moves in interleaved layouts.
 * sift_store_relocate proves each exact reservation fits below that boundary before accepting the candidate.
 */
static int
space_plan(Relation rel, const SiftDirSnapshot *snap, uint64 budget, SpaceSeg *seg, int64 *gain, BlockNumber *limit)
{
	int			n = space_segments(rel, snap, seg);
	SiftFreeProfile *fp = sift_store_free_profile(rel, SPACE_MIN_RUN);
	int			best = 0,
				step = 0;
	uint64		moved = 0;
	int64		all = 0;
	BlockNumber step_limit = 0;
	BlockNumber hwm = snap->meta.high_water;
	BlockNumber top;

	top = n > 0 ? seg[0].end : 0;	/* the free blocks above it go with the cut anyway */
	*gain = 0;
	for (int j = 1; j <= n; j++)
	{
		BlockNumber end = j < n ? seg[j].end : 0;
		BlockNumber lo = 0;
		BlockNumber hi = hwm;
		int64		net;

		moved += seg[j - 1].blocks;
		if (sift_free_profile_below(fp, hwm) < (int64) moved)
			break;
		/* the lowest end that holds them: the free blocks are taken from the start of the file up */
		SIFT_BISECT(BlockNumber, mid, lo, hi, sift_free_profile_below(fp, mid) < (int64) moved);
		end = Max(end, lo);
		net = (int64) top - (int64) end;
		all = Max(all, net);
		if (moved * BLCKSZ > budget)
			continue;
		step = j;
		step_limit = end;
		if (net > *gain)
		{
			*gain = net;
			best = j;
			*limit = end;
		}
	}
	sift_free_profile_free(fp);
	if (space_worth(*gain, hwm))
		return best;
	/*
	 * The cut is out of reach of the allowance (segments in the middle of the free blocks: each prefix of the ones that end the file leaves the next
	 * one near the end), but the whole move is worth it: the top ones go down now and the next round, or VACUUM, finds the rest
	 */
	if (step > 0 && space_worth(all, hwm) && step_limit < top)
	{
		*limit = step_limit;
		return step;
	}
	return 0;
}

/* The directory entry of a generation, or NULL when a step replaced it */
static const SiftSegEntry *
space_entry(const SiftDirSnapshot *snap, uint64 gen)
{
	for (int i = 0; i < snap->nsegs; i++)
		if (snap->segs[i].gen == gen)
			return &snap->segs[i];
	return NULL;
}


/* The shift of the segment that ends the file: its highest runs go down into the free blocks below them, as far as the allowance reaches */
typedef struct SpaceShift
{
	const SiftSegEntry *entry;
	SiftExtent *release;
	int			nrelease;
	uint64		budget;
	uint64		written;
} SpaceShift;

static void
space_shift(Relation rel, SiftWriteTarget *wt, const void *arg)
{
	SpaceShift *shift = (SpaceShift *) arg;
	SiftSegEntry fresh;
	SiftMaintSwitch sw = {.old = &shift->entry->gen,.nold = 1,.neu = &fresh};
	TimestampTz start = GetCurrentTimestamp();

	shift->written = sift_store_shift(rel, wt, shift->entry, shift->budget, &fresh, &shift->release, &shift->nrelease);
	if (shift->written == 0)
		return;
	sift_wt_publish(wt, &(SiftDirChange) {.fn = sift_maint_switch_segments,.arg = &sw,.nadd = 1,.release = shift->release,
					.nrelease = shift->nrelease,.extra = InvalidBuffer});
	sift_log_maint(rel, "shifted", start, shift->entry->ndocs, fresh.bytes);
}

/*
 * No segment fits the allowance whole (the one that ends the file is larger than it): the highest runs of that one go down a round at a time,
 * when the free blocks below it are worth the lock, and on to the end once a round has begun, so that the last of them is not left above a few free blocks. The segment keeps its generation and the cached state of a backend
 * holds no block, and the relation lock keeps every reader out; the column segments of a sift_table are the same segments.
 */
static bool
space_shift_round(Relation rel, const SiftDirSnapshot *snap, const SpaceSeg *seg, uint64 *budget)
{
	const SiftSegEntry *e;
	SpaceShift shift;

	if (snap->nsegs == 0 || (e = space_entry(snap, seg[0].gen)) == NULL ||
		e->kind != SIFT_SEG_IMMUTABLE ||
		(!space_resume && space_copied == 0 && !space_worth(sift_store_free_below(rel, seg[0].end, SPACE_MIN_RUN), snap->meta.high_water)))
		return false;
	shift = (SpaceShift) {.entry = e,.budget = *budget};
	if (run_step(rel, false, space_shift, &shift) != SIFT_STEP_DONE || shift.written == 0)
		return false;
	*budget -= Min(shift.written, *budget);
	space_copied += shift.written;
	SIFT_SPACE_TEST_POINT(4);
	return true;
}

/*
 * Writes the segments that end the file again, into the free blocks below them (space_plan chooses), so that the cut finds its end free:
 * a load leaves its write buffers below the column segment promoted from them, a merge leaves its output above the segments it replaced,
 * and a few live segments among free blocks would hold the file at its size for good. A second look follows each round, as the blocks
 * a segment was copied into are reserved by exact extent length, which can reject a coarse candidate. Every completed copy consumes the remaining allowance.
 */

/* The directory read again, the snapshot read before freed */
static void
reread(Relation rel, SiftDirSnapshot **snap)
{
	if (*snap != NULL)
		sift_dir_free(*snap);
	*snap = sift_dir_read(rel);
}

static void
space_relocate(Relation rel, uint64 budget, SiftRelocatePage relocate_page)
{
	SiftDirSnapshot *snap = NULL;
	SpaceSeg   *seg = NULL;

	while (budget > 0)
	{
		int64		gain;
		BlockNumber limit = 0;
		int			n;

		reread(rel, &snap);
		/* Relocation follows the same failure backoff as other automatic writes. Tail truncation remains available. */
		if (in_backoff(&snap->meta))
			break;
		seg = seg ? repalloc(seg, Max(snap->nsegs, 1) * sizeof(SpaceSeg)) : palloc(Max(snap->nsegs, 1) * sizeof(SpaceSeg));
		n = space_plan(rel, snap, budget, seg, &gain, &limit);
		if (n == 0)
		{
			if (!space_shift_round(rel, snap, seg, &budget))
				break;
			continue;
		}
		for (int i = 0; i < n; i++)
		{
			const SiftSegEntry *e;
			int nrelease;
			SiftExtent *release;
			SpaceMove move;

			reread(rel, &snap);
			if ((e = space_entry(snap, seg[i].gen)) == NULL)
				continue;
			release = e->kind == SIFT_SEG_IMMUTABLE ? sift_store_immutable_extents(rel, e, &nrelease) : sift_lane_extents(rel, e, &nrelease);
			move = (SpaceMove) {.entry = e,.release = release,.nrelease = nrelease,.limit = limit,.budget = budget,.relocate_page = relocate_page};
			if (run_step(rel, false, sift_space_move, &move) != SIFT_STEP_DONE || move.written == 0)
			{
				pfree(release);
				goto done;
			}
#ifdef SIFT_TESTING
			if (sift_test_space_error && e->kind == SIFT_SEG_WBUF_OPEN && !(e->flags & SIFT_TBL_SEG_TOMB))
				elog(ERROR, "sift test: error after open buffer relocation publication (header %u to %u)", e->header_blk, move.header);	/* check-errors: allow */
#endif
			SIFT_SPACE_TEST_POINT(2);
			budget -= move.written;
			space_copied += move.written;
			pfree(release);
			CHECK_FOR_INTERRUPTS();
		}
	}
done:
	if (seg)
		pfree(seg);
	if (snap)
		sift_dir_free(snap);
}

/*
 * The online shrink: the immutable segments lose what lies above `keep` (sift_store_shrink), step by step, while the index is in use. keep is the lowest end of the file
 * such that the blocks of the segments above it fit in the reusable free runs below it; the file is cut there by the cut that follows, once the horizon
 * (held back by the feedback of a standby, and by its queries) has passed the runs that left. A VACUUM copies at most a share of the file and no more than
 * sift.vacuum_rewrite_limit, the next one goes on.
 */
#define SHRINK_SHARE	4

typedef struct SpaceShrink
{
	const SiftSegEntry *entry;
	BlockNumber keep;
	uint64		budget;
	SiftExtent *release;
	int			nrelease;
	uint64		written;
} SpaceShrink;

static void
space_shrink_step(Relation rel, SiftWriteTarget *wt, const void *arg)
{
	SpaceShrink *sh = (SpaceShrink *) arg;
	SiftSegEntry fresh;
	SiftMaintSwitch sw = {.old = &sh->entry->gen,.nold = 1,.neu = &fresh};
	TimestampTz start = GetCurrentTimestamp();

	sh->written = sift_store_shrink(rel, wt, sh->entry, sh->keep, sh->budget, &fresh, &sh->release, &sh->nrelease);
	if (sh->written == 0)
		return;
	SIFT_SPACE_TEST_POINT(5);
	sift_wt_publish(wt, &(SiftDirChange) {.fn = sift_maint_switch_segments,.arg = &sw,.nadd = 1,.release = sh->release,
					.nrelease = sh->nrelease,.chain_below = sh->keep,.chain_below_mode = SIFT_CHAIN_BELOW_FALLBACK,.extra = InvalidBuffer});
	SIFT_SPACE_TEST_POINT(6);
	sift_log_maint(rel, "shrunk", start, sh->entry->ndocs, fresh.bytes);
}

#define SPACE_CHAIN_SPARE	3	/* free blocks beside one for each page moved: the interior pages above a moved leaf and the root are written again too */

/* The lowest end of the file such that the shrink and the chain step move every block above it into the reusable runs below it */
static BlockNumber
shrink_fit(const SiftShrinkLayout *l, const SiftDirSnapshot *snap)
{
	BlockNumber lo = 0;
	BlockNumber hi = snap->meta.high_water;

	SIFT_BISECT(BlockNumber, mid, lo, hi, !sift_store_shrink_fits(l, mid, SPACE_CHAIN_SPARE));
	return lo;
}

/* The end the file is moved to, or its end now when the cut that follows would not be worth the copy (the screen of the space step) */
static BlockNumber
shrink_keep(Relation rel, const SiftDirSnapshot *snap)
{
	SiftShrinkLayout *l = sift_store_shrink_layout(rel, snap);
	BlockNumber keep = shrink_fit(l, snap);

	sift_store_shrink_layout_free(l);
	return space_worth((int64) snap->meta.high_water - keep, snap->meta.high_water) ? keep : snap->meta.high_water;
}

/* Where the shrink would end the file (sift.col_space), and the blocks of the segments that lie above that: what it has still to move */
BlockNumber
sift_maint_shrink_target(Relation rel, int64 *movable)
{
	SiftDirSnapshot *snap = sift_dir_read(rel);
	SiftShrinkLayout *l = sift_store_shrink_layout(rel, snap);
	BlockNumber keep = shrink_fit(l, snap);

	*movable = sift_store_shrink_above(l, keep);
	sift_store_shrink_layout_free(l);
	sift_dir_free(snap);
	return keep;
}

/* Does a write buffer lie above where the shrink would end the file? It cannot move while appenders keep its lane tails: sealing it promotes its rows into a segment below, and the next buffer starts in the lowest free run */
bool
sift_maint_buffer_above_shrink(Relation rel)
{
	SiftDirSnapshot *snap = sift_dir_read(rel);
	BlockNumber keep = shrink_keep(rel, snap);
	uint64		wbuf_blocks = 0;
	bool		above = false;

	for (int i = 0; i < snap->nsegs && keep < snap->meta.high_water; i++)
	{
		int			k;
		SiftExtent *lane;

		if (snap->segs[i].kind == SIFT_SEG_IMMUTABLE)
			continue;
		lane = sift_lane_extents(rel, &snap->segs[i], &k);
		for (int x = 0; x < k; x++)
		{
			above |= lane[x].start + lane[x].nblocks > keep;
			wbuf_blocks += lane[x].nblocks;
		}
		pfree(lane);
	}
	if (above && !online_cut_wanted(rel))
	{
		SiftFreeStats fs = sift_store_free_stats(rel);
		above = space_worth(fs.reusable, snap->meta.high_water) && fs.reusable >= (int64) wbuf_blocks;
	}
	sift_dir_free(snap);
	return above;
}

typedef struct SpaceChain
{
	BlockNumber keep;
	bool		deferred;
} SpaceChain;

static void
space_chain_step(Relation rel, SiftWriteTarget *wt, const void *arg)
{
	SpaceChain *sc = (SpaceChain *) arg;

	sc->deferred = false;
	sift_wt_publish(wt, &(SiftDirChange) {.chain_below = sc->keep,.chain_below_mode = SIFT_CHAIN_BELOW_DEFER,
					.chain_deferred = &sc->deferred,.extra = InvalidBuffer});
}

static int
chain_from(const SiftDirSnapshot *snap, BlockNumber blk)
{
	int			n = 0;

	for (int i = 0; i < snap->nchain; i++)
		n += snap->chain[i] >= blk;
	return n;
}

/* The pages of a chained directory at or above keep go below it (the segments are all below): the bytes written */
static uint64
shrink_chain(Relation rel, const SiftDirSnapshot *snap, BlockNumber keep)
{
	uint64		above = chain_from(snap, keep);
	SpaceChain	sc = {.keep = keep};

	if (above == 0 || run_step(rel, false, space_chain_step, &sc) != SIFT_STEP_DONE || sc.deferred)
		return 0;
	return above * BLCKSZ;
}

/* The pages of a chained directory above the highest segment go to the lowest free blocks, the holes the replaced segments left (a directory update allocates at the end of the file): the bytes written */
static uint64
space_chain(Relation rel)
{
	SiftDirSnapshot *snap = sift_dir_read(rel);
	SpaceSeg   *seg = palloc(Max(snap->nsegs, 1) * sizeof(SpaceSeg));
	BlockNumber lo = snap->nchain > 0 && space_segments(rel, snap, seg) > 0 ? seg[0].end : 0,
				hi = snap->nchain > 0 ? snap->meta.high_water : 0;
	uint64		moved;
	SiftFreeProfile *fp = sift_store_free_profile(rel, 1);

	SIFT_BISECT(BlockNumber, mid, lo, hi,
				sift_free_profile_below(fp, mid) < (chain_from(snap, mid) > 0 ? Min(chain_from(snap, mid) * 2 + SPACE_CHAIN_SPARE, snap->nchain + 1) : 0));
	sift_free_profile_free(fp);
	moved = shrink_chain(rel, snap, lo);
	pfree(seg);
	sift_dir_free(snap);
	return moved;
}

uint64
sift_maint_shrink(Relation rel, int elevel)
{
	SiftDirSnapshot *snap = NULL;
	uint64		total = 0;
	uint64		budget;

	if (!online_cut_wanted(rel))
		return 0;
	budget = Min((uint64) RelationGetNumberOfBlocks(rel) * BLCKSZ / SHRINK_SHARE, sift_vacuum_rewrite_cap());
	while (budget > 0)
	{
		BlockNumber keep;
		SpaceSeg   *seg;
		int			nseg = 0;
		uint64		moved = 0;

		reread(rel, &snap);
		if (in_backoff(&snap->meta))
			break;
		keep = shrink_keep(rel, snap);
		if (keep >= snap->meta.high_water)
			break;
		seg = palloc(Max(snap->nsegs, 1) * sizeof(SpaceSeg));
		/* the segment that ends the file highest goes first: its pieces above keep are the ones that hold the cut; one that cannot move any goes to the next */
		for (int i = 0; i < snap->nsegs; i++)
		{
			int			k;
			SiftExtent *e;

			if (snap->segs[i].kind != SIFT_SEG_IMMUTABLE)
				continue;
			e = sift_store_immutable_extents(rel, &snap->segs[i], &k);
			seg[nseg] = (SpaceSeg) {.gen = snap->segs[i].gen};
			for (int x = 0; x < k; x++)
				seg[nseg].end = Max(seg[nseg].end, e[x].start + e[x].nblocks);
			if (seg[nseg].end > keep)
				nseg++;
			pfree(e);
		}
		qsort(seg, nseg, sizeof(SpaceSeg), cmp_space_end_desc);
		for (int i = 0; i < nseg && moved == 0; i++)
		{
			SpaceShrink sh = {.entry = space_entry(snap, seg[i].gen),.keep = keep,.budget = budget};

			if (sh.entry == NULL || run_step(rel, false, space_shrink_step, &sh) != SIFT_STEP_DONE)
				break;
			moved = sh.written;
		}
		pfree(seg);
		if (moved == 0)
			moved = shrink_chain(rel, snap, keep);
		if (moved == 0)
			break;
		budget -= Min(moved, budget);
		total += moved;
		CHECK_FOR_INTERRUPTS();
	}
	if (snap)
		sift_dir_free(snap);
	if (total > 0)
		sift_cut_say_relocated(rel, elevel, total);
	return total;
}

/* Is a free run of blocks worth the exclusive lock of the space step (the screen of sift_maint_space) */
bool
sift_maint_space_worth(int64 blocks, BlockNumber nblocks)
{
	return space_worth(blocks, nblocks);
}

void
sift_maint_space(Relation rel, SiftRelocatePage relocate_page, int elevel)
{
	sift_maint_space_budget(rel, relocate_page, elevel, sift_vacuum_rewrite_cap());
}

/*
 * The cut of the file under the lock of the cut, after the screens of the callers: moves segments down into the holes when budget allows (0: only the free end is
 * cut) and truncates. The lock keeps every reader out, so every record released is reusable here (sift_store_space_exclusive); returns the blocks cut off the end.
 */
static BlockNumber
cut_locked(Relation rel, SiftRelocatePage relocate_page, int elevel, uint64 budget)
{
	BlockNumber volatile freed = 0;
	LOCKMODE	held;

	cut_why = SIFT_SHRINK_OPEN;
	if ((held = lock_for_cut(rel, cut_what(rel), elevel)) == NoLock)
	{
		sift_maint_note_shrink(rel, cut_why, false);
		return 0;
	}
	PG_TRY();
	{
		sift_store_space_exclusive(rel, true);
		if (budget > 0)
		{
			(void) sift_recycle(rel);
			SIFT_SPACE_TEST_POINT(1);
			space_relocate(rel, budget, relocate_page);
			space_copied += space_chain(rel);
		}
		freed = sift_store_truncate(rel);
	}
	PG_FINALLY();
	{
		sift_store_space_exclusive(rel, false);
	}
	PG_END_TRY();
	UnlockRelation(rel, held);
	sift_maint_note_shrink(rel, SIFT_SHRINK_OPEN, freed > 0);
	if (freed > 0)
		sift_cut_say_truncated(rel, cut_what(rel), elevel, freed, false);
	return freed;
}

/* The space step with a cap on the bytes it may copy under the lock (0: only the free tail is cut); the blocks it cut off the end of the file */
BlockNumber
sift_maint_space_budget(Relation rel, SiftRelocatePage relocate_page, int elevel, uint64 budget)
{
	BlockNumber nblocks;

	/* The lock is WAL-logged for a standby, which takes a transaction id */
	if (sift_xid_unassignable())
		return 0;
	space_copied = 0;
	cut_busy = false;
	if (online_cut_wanted(rel))
		return online_cut(rel, elevel);
	nblocks = RelationGetNumberOfBlocks(rel);
	budget = Min(budget, (uint64) nblocks * BLCKSZ);
	/*
	 * nothing to cut and not enough free blocks to be worth gathering (what this VACUUM released is not reusable yet, but is once the
	 * relation is locked): do not stop the relation for it
	 */
	if (!space_worth(sift_store_tail_blocks(rel), nblocks) &&
		!(budget > 0 && (space_resume || space_worth(sift_store_free_stats(rel).blocks, nblocks))))
	{
		sift_maint_note_shrink(rel, SIFT_SHRINK_OPEN, false);
		return 0;
	}
	return cut_locked(rel, relocate_page, elevel, budget);
}

/*
 * The free end a rewrite leaves: the blocks it released are held back by the snapshot of its own transaction, so the screen of the space step (which counts only
 * what the horizon frees) sees no tail, while under the lock of the cut every record is reusable. VACUUM defers its moves to a due rewrite and cuts only an end
 * that is free, so without this the end stays until a VACUUM finds the rewrite not due.
 */
BlockNumber
sift_maint_cut_released(Relation rel, int elevel)
{
	space_copied = 0;
	cut_busy = false;
	if (online_cut_wanted(rel))
		return online_cut(rel, elevel);
	return cut_locked(rel, NULL, elevel, 0);
}

/*
 * Rounds of the space step: the cap is what all the rounds copy together (the next VACUUM goes on where this one stopped), a round of at most a quantum of it, or a SPACE_ROUNDS-th of it
 * when that is more. Rounds follow while one copies segments or cuts a worthwhile end, the lock let go between them, so that the lock is not held for more than a round.
 */
void
sift_maint_space_rounds(Relation rel, SiftRelocatePage relocate_page, int elevel, uint64 budget)
{
	uint64		copied = 0;
	uint64		quantum;

	budget = Min(budget, (uint64) RelationGetNumberOfBlocks(rel) * BLCKSZ);
	quantum = Max(SPACE_QUANTUM, budget / SPACE_ROUNDS);
	space_resume = false;
	/* a round that fails leaves no resume for the space step of another caller */
	PG_TRY();
	{
		for (int round = 0; round < SPACE_ROUNDS; round++)
		{
			BlockNumber freed = sift_maint_space_budget(rel, relocate_page, elevel, Min(budget - copied, quantum));

			copied += space_copied;
			if (budget == 0 || copied >= budget || (space_copied == 0 && !space_worth(freed, RelationGetNumberOfBlocks(rel) + freed)))
				break;
			space_resume = space_copied > 0;
			CHECK_FOR_INTERRUPTS();
		}
	}
	PG_FINALLY();
	{
		space_resume = false;
	}
	PG_END_TRY();
}
