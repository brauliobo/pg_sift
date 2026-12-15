/*
 * core/f2/fsm/shrink.c - the cut of the tail of a relation of format major 2 (core/f2/fsm/fsm.h): the free extents past the last block in use go back to the file system, under a lock that is
 * only ever tried.
 */
#include "core/host.h"
#include "access/transam.h"
#include "common/pg_prng.h"
#include "catalog/storage.h"
#include "catalog/storage_xlog.h"
#include "miscadmin.h"
#include "port/pg_bitutils.h"
#include "postmaster/bgworker.h"
#include "storage/latch.h"
#include "storage/lmgr.h"
#include "storage/proc.h"
#include "storage/smgr.h"
#include "utils/wait_event.h"
#include "col/f2/meta.h"
#include "core/f2/fsm/fsm.h"
#include "core/maint/pace.h"
#include "core/f2/fsm/int.h"
#include "core/horizon.h"
#include "core/maint/maint.h"
#include "core/maint/sched.h"
#include "core/restrict.h"
#include "core/worker.h"
#include "core/f2/gate.h"
#include "core/visibility/visibility.h"
#include "core/wal_conflict.h"

/* Records whether the last shrink pass was blocked by readers, logging only a change or a cut (a blocked or idle VACUUM logs nothing each time) */
static void
note_shrink(Relation rel, bool blocked, bool cut)
{
	uint32		holdoff = InterruptHoldoffCount;
	Buffer		buf = sift_col_meta_lock(rel, BUFFER_LOCK_EXCLUSIVE);
	SiftXlog	x = {0};

	if (!cut && SIFT_COL_META(BufferGetPage(buf))->shrink_blocked == blocked)
	{
		UnlockReleaseBuffer(buf);
		return;
	}
	sift_fsm_note_shrink_try(rel, buf, &x, blocked, cut, holdoff);
}

bool sift_fsm_scanned_here(Relation rel) { return rel->rd_refcnt > 1; }

const char *
sift_fsm_tail_policy(void)
{
	if (!sift_maint_standby_streams())
		return "allowed";
	return sift_maint_standby_blocks_tail() ? "standby_deferred" : "standby_horizon";
}

/* Try the tail lock without queuing behind readers or keeping a higher-tier job waiting. */
static SiftTailShrinkResult
try_lock_truncate(Relation rel, bool foreground, int attempts)
{
	if (sift_fsm_scanned_here(rel) || sift_horizon_vacuum_reading(rel))
		return (SiftTailShrinkResult) {.lock_skipped = true};
	for (;;)
	{
		if (sift_maint_standby_blocks_tail())
			return (SiftTailShrinkResult) {.standby_skipped = true};
		if (ConditionalLockRelation(rel, AccessExclusiveLock))
			break;
		if (--attempts == 0 || sift_worker_should_yield(MyDatabaseId))
			return (SiftTailShrinkResult) {.lock_skipped = true};
		SIFT_TAIL_WAIT_GATE();
		CHECK_FOR_INTERRUPTS();
		(void) WaitLatch(MyLatch, WL_LATCH_SET | WL_TIMEOUT | WL_EXIT_ON_PM_DEATH, SIFT_TAIL_SHRINK_WAIT_MS + (foreground ? 0 : pg_prng_uint32(&pg_global_prng_state) % SIFT_TAIL_SHRINK_WAIT_MS), WAIT_EVENT_VACUUM_TRUNCATE);
		ResetLatch(MyLatch);
	}
	SiftTailShrinkResult skip = {.standby_skipped = sift_maint_standby_blocks_tail(),.lock_skipped = sift_horizon_vacuum_reading(rel)};

	if (skip.standby_skipped || skip.lock_skipped)
		UnlockRelation(rel, AccessExclusiveLock);
	return skip;
}

SiftTailShrinkResult
sift_fsm_tail_lock(Relation rel, bool retry_worker)
{
	const bool	foreground = !AmAutoVacuumWorkerProcess() && MyBgworkerEntry == NULL;
	int			attempts = retry_worker ? SIFT_TAIL_SHRINK_BACKGROUND_TRIES : 1;

	if (foreground)
		attempts = SIFT_TAIL_SHRINK_FOREGROUND_TRIES;
	return try_lock_truncate(rel, foreground, attempts);
}

/*
 * The main fork cut to nblocks as RelationTruncate cuts it, and no other fork: the visibility map of a table is indexed by the virtual block of a row, which the size of the file does not bound, so
 * the cut of RelationTruncate would clear the bits of the vblocks past it (and log a full image of its last page)
 */
static bool
truncate_main(Relation rel, BlockNumber nblocks)
{
	SMgrRelation reln = RelationGetSmgr(rel);
	ForkNumber	fork = MAIN_FORKNUM;
	BlockNumber old;

	reln->smgr_targblock = InvalidBlockNumber;
	for (int i = 0; i <= MAX_FORKNUM; i++)
		reln->smgr_cached_nblocks[i] = InvalidBlockNumber;
	old = smgrnblocks(reln, MAIN_FORKNUM);
	SIFT_F2_GATE(SIFT_F2_GATE_TRUNCATE);
	if (sift_maint_standby_blocks_tail())
		return false;
	RelationPreTruncate(rel);
	Assert((MyProc->delayChkptFlags & (DELAY_CHKPT_START | DELAY_CHKPT_COMPLETE)) == 0);
	MyProc->delayChkptFlags |= DELAY_CHKPT_START | DELAY_CHKPT_COMPLETE;
	START_CRIT_SECTION();
	if (RelationNeedsWAL(rel))
	{
		xl_smgr_truncate xlrec = {.blkno = nblocks,.rlocator = rel->rd_locator,.flags = SMGR_TRUNCATE_HEAP};

		XLogBeginInsert();
		XLogRegisterData((char *) &xlrec, sizeof(xlrec));
		XLogFlush(XLogInsert(RM_SMGR_ID, XLOG_SMGR_TRUNCATE | XLR_SPECIAL_REL_UPDATE));
	}
	sift_smgrtruncate(RelationGetSmgr(rel), &fork, 1, &old, &nblocks);
	END_CRIT_SECTION();
	MyProc->delayChkptFlags &= ~(DELAY_CHKPT_START | DELAY_CHKPT_COMPLETE);
	return true;
}

static bool
enough_blocks(uint64 blocks, BlockNumber hw, bool relocated)
{
	return relocated ? blocks > 0 :
		blocks >= SIFT_TAIL_SHRINK_MIN_BLOCKS && blocks * 100 >= (uint64) hw * SIFT_TAIL_SHRINK_FREE_PCT;
}

static BlockNumber
high_water(Relation rel)
{
	Buffer		buf0 = sift_col_meta_lock(rel, BUFFER_LOCK_SHARE);
	BlockNumber hw = SIFT_COL_META(BufferGetPage(buf0))->high_water;

	UnlockReleaseBuffer(buf0);
	return hw;
}

static bool
may_shrink(Relation rel, bool relocated)
{
	BlockNumber hw = high_water(rel);
	Buffer		root = sift_fsm_share_root(rel);
	Page		page = BufferGetPage(root);
	const SiftFsmMetaPageData *m = FSMM(page);
	uint64		free = sift_fsm_root_reusable(m) + m->quarantine_blocks + sift_fsm_struct_pending(page) +
		m->meta_free_count + pg_popcount32(m->pool_mask);

	UnlockReleaseBuffer(root);
	return enough_blocks(free, hw, relocated) || RelationGetNumberOfBlocks(rel) > hw;
}

typedef struct TailPlan
{
	BlockNumber cut;			/* the block the file is truncated to */
	uint64		matured;		/* the blocks of the file whose quarantine only the lock matures */
} TailPlan;

/* The pass is worth the lock: its cut releases blocks of the file (all of them when the file reaches past the high water), or it matures enough of the quarantine for the passes after it */
static bool
worth_lock(Relation rel, BlockNumber nblocks, TailPlan plan, bool relocated)
{
	return (plan.cut < nblocks && (nblocks > high_water(rel) || enough_blocks(nblocks - plan.cut, nblocks, relocated))) ||
		enough_blocks(plan.matured, nblocks, relocated);
}

/*
 * The horizon the preview judges the quarantine at. One at the next xid holds nothing back: on an idle primary a safexid passes it only once an xid is taken, which only the WAL-logged
 * lock of the cut does, so the preview counts the quarantine and the pass after that lock reclaims it. A standby that pins the blocks holds the horizon below the next xid.
 */
static FullTransactionId
preview_horizon(FullTransactionId standby)
{
	return !sift_standby_conflicts && FullTransactionIdEquals(standby, ReadNextFullTransactionId()) ? InvalidFullTransactionId : standby;
}

/* exclusive: under the AccessExclusiveLock of the cut, where the quarantine matures at the standby horizon alone */
static TailPlan
tail_cut(Relation rel, bool relocated, bool exclusive, FullTransactionId standby, void (*fn) (FsmCtx *, void *))
{
	uint32		holdoff = InterruptHoldoffCount;
	TailPlan	plan = {0};
	ReclaimArg	a = {.new_hw = &plan.cut};
	FsmCtx		c = sift_fsm_ctx_open(rel);

	c.exclusive = exclusive;
	c.trim_inner_slabs = relocated && rel->rd_rel->relkind == RELKIND_INDEX;
	c.standby_horizon = standby;
	sift_fsm_ctx_try(&c, fn, &a, holdoff);
	sift_fsm_ctx_close(&c);
	plan.matured = a.freed;
	return plan;
}

uint64
sift_fsm_suffix_blocks(Relation rel, BlockNumber nblocks, uint64 *matured)
{
	FullTransactionId standby = sift_maint_standby_streams() ? sift_standby_safe_horizon(rel, false) : InvalidFullTransactionId;
	TailPlan	plan = tail_cut(rel, false, true, preview_horizon(standby), sift_fsm_preview_cut);

	*matured = plan.matured;
	return plan.cut < nblocks ? nblocks - plan.cut : 0;
}

static SiftTailShrinkResult
tail_shrink_pass(Relation rel, bool relocated)
{
	SiftTailShrinkResult res = {0};
	BlockNumber new_hw, nblocks;
	FullTransactionId standby;

	if (sift_fsm_sweep_due(rel))
		(void) sift_fsm_sweep_orphans(rel);
	if (!may_shrink(rel, relocated))
		return res;
	sift_fsm_meta_pool_drain(rel);
	(void) sift_fsm_reclaim(rel);
	standby = sift_maint_standby_streams() ? sift_standby_safe_horizon(rel, false) : InvalidFullTransactionId;
	(void) tail_cut(rel, relocated, false, standby, sift_fsm_reclaim_cb);
	nblocks = RelationGetNumberOfBlocks(rel);
	if (!worth_lock(rel, nblocks, tail_cut(rel, relocated, true, preview_horizon(standby), sift_fsm_preview_cut), relocated))
		return res;
	res = sift_fsm_tail_lock(rel, true);
	if (res.standby_skipped || res.lock_skipped)
		return res;
	sift_fsm_meta_pool_drain(rel);
	new_hw = tail_cut(rel, relocated, true, standby, sift_fsm_reclaim_cb).cut;
	nblocks = RelationGetNumberOfBlocks(rel);
	res.standby_skipped = nblocks > new_hw && !truncate_main(rel, new_hw);
	if (nblocks > new_hw && !res.standby_skipped)
	{
		res.blocks_truncated = nblocks - new_hw;
		sift_maint_step_note_cut();
	}
	UnlockRelation(rel, AccessExclusiveLock);
	return res;
}

SiftTailShrinkResult
sift_fsm_tail_shrink(Relation rel, bool relocated)
{
	SiftTailShrinkResult res;
	SIFT_F2_GATE(SIFT_F2_GATE_TAIL_SHRINK);
	if (sift_maint_standby_blocks_tail())
		return (SiftTailShrinkResult) {.standby_skipped = true};
	if (sift_xid_unassignable())
		return (SiftTailShrinkResult) {0};
	res = tail_shrink_pass(rel, relocated);
	if (!res.standby_skipped)
		note_shrink(rel, res.lock_skipped, res.blocks_truncated > 0);
	return res;
}
