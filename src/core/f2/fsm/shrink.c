/*
 * core/f2/fsm/shrink.c - the cut of the tail of a relation of format major 2 (core/f2/fsm/fsm.h): the free extents past the last block in use go back to the file system, under a lock that is
 * only ever tried.
 */
#include "core/host.h"
#include "access/parallel.h"
#include "access/transam.h"
#include "access/xact.h"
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
#include "core/errctx.h"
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

/*
 * Wait in the lock manager queue for AccessExclusiveLock with a bounded timeout so current readers finish and new readers queue behind the cut. Use an internal subtransaction so timeout or
 * deadlock unwinds PGPROC/PROCLOCK, resource owners, LWLocks and interrupt holdoffs cleanly before skipping the cut.
 */
static bool
try_lock_truncate_queued(Relation rel)
{
	const int	prev_timeout = LockTimeout;
	const int	timeout_ms = (prev_timeout > 0 && prev_timeout < SIFT_TAIL_SHRINK_FOREGROUND_TIMEOUT_MS) ?
		prev_timeout : SIFT_TAIL_SHRINK_FOREGROUND_TIMEOUT_MS;
	MemoryContext oldcx = CurrentMemoryContext;
	ResourceOwner oldowner = CurrentResourceOwner;
	volatile bool locked = false;

	if (ConditionalLockRelation(rel, AccessExclusiveLock))
		return true;
	SIFT_TAIL_WAIT_GATE();
	CHECK_FOR_INTERRUPTS();
	BeginInternalSubTransaction(NULL);
	SIFT_PG_TRY_QUIET();
	{
		LockTimeout = timeout_ms;
		LockRelation(rel, AccessExclusiveLock);
		LockTimeout = prev_timeout;
		ReleaseCurrentSubTransaction();
		MemoryContextSwitchTo(oldcx);
		CurrentResourceOwner = oldowner;
		locked = true;
	}
	SIFT_PG_CATCH_QUIET();
	{
		ErrorData  *err;

		LockTimeout = prev_timeout;
		MemoryContextSwitchTo(oldcx);
		err = CopyErrorData();
		FlushErrorState();
		RollbackAndReleaseCurrentSubTransaction();
		MemoryContextSwitchTo(oldcx);
		CurrentResourceOwner = oldowner;
		if (err->sqlerrcode != ERRCODE_LOCK_NOT_AVAILABLE &&
			err->sqlerrcode != ERRCODE_T_R_DEADLOCK_DETECTED)
			sift_error_rethrow(err);
		FreeErrorData(err);
	}
	SIFT_PG_END_TRY_QUIET();
	return locked;
}

/* Try the tail lock without keeping a higher-tier background job waiting. */
static SiftTailShrinkResult
try_lock_truncate(Relation rel, bool foreground, int attempts)
{
	if (sift_fsm_scanned_here(rel) || sift_horizon_vacuum_reading(rel))
		return (SiftTailShrinkResult) {.lock_skipped = true};
	if (foreground)
	{
		if (sift_maint_standby_blocks_tail())
			return (SiftTailShrinkResult) {.standby_skipped = true};
		if (!try_lock_truncate_queued(rel))
			return (SiftTailShrinkResult) {.lock_skipped = true};
	}
	else
	{
		for (int i = 0; i < attempts; i++)
		{
			if (sift_maint_standby_blocks_tail())
				return (SiftTailShrinkResult) {.standby_skipped = true};
			if (ConditionalLockRelation(rel, AccessExclusiveLock))
				break;
			if (i + 1 == attempts || sift_worker_should_yield(MyDatabaseId))
				return (SiftTailShrinkResult) {.lock_skipped = true};
			SIFT_TAIL_WAIT_GATE();
			CHECK_FOR_INTERRUPTS();
			(void) WaitLatch(MyLatch, WL_LATCH_SET | WL_TIMEOUT | WL_EXIT_ON_PM_DEATH, SIFT_TAIL_SHRINK_WAIT_MS + pg_prng_uint32(&pg_global_prng_state) % SIFT_TAIL_SHRINK_WAIT_MS, WAIT_EVENT_VACUUM_TRUNCATE);
			ResetLatch(MyLatch);
		}
	}
	SiftTailShrinkResult skip = {.standby_skipped = sift_maint_standby_blocks_tail(),.lock_skipped = sift_horizon_vacuum_reading(rel)};

	if (skip.standby_skipped || skip.lock_skipped)
		UnlockRelation(rel, AccessExclusiveLock);
	return skip;
}

SiftTailShrinkResult
sift_fsm_tail_lock(Relation rel, bool retry_worker)
{
	const bool	foreground = !AmAutoVacuumWorkerProcess() && MyBgworkerEntry == NULL && !IsInParallelMode();
	int			attempts = retry_worker ? SIFT_TAIL_SHRINK_BACKGROUND_TRIES : 1;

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

bool
sift_fsm_tail_enough(uint64 blocks, BlockNumber total, bool relocated)
{
	return relocated ? blocks > 0 :
		blocks >= SIFT_TAIL_SHRINK_MIN_BLOCKS && blocks * 100 >= (uint64) total * SIFT_TAIL_SHRINK_FREE_PCT;
}

static BlockNumber
high_water(Relation rel)
{
	Buffer		buf0 = sift_col_meta_lock(rel, BUFFER_LOCK_SHARE);
	BlockNumber hw = SIFT_COL_META(BufferGetPage(buf0))->high_water;

	UnlockReleaseBuffer(buf0);
	return hw;
}

SiftTailCoarse
sift_fsm_tail_coarse(Relation rel, BlockNumber hw, BlockNumber nblocks)
{
	Buffer		root = sift_fsm_share_root(rel);
	Page		page = BufferGetPage(root);
	const SiftFsmMetaPageData *m = FSMM(page);
	SiftTailCoarse c = {
		.reusable = sift_fsm_root_reusable(m),
		.quarantine = m->quarantine_blocks,
		.meta_free = (uint64) m->meta_free_count + pg_popcount32(m->pool_mask),
		.struct_pending = sift_fsm_struct_pending(page),
		.beyond_hw = nblocks > hw ? (uint64) (nblocks - hw) : 0,
	};

	UnlockReleaseBuffer(root);
	c.total = c.reusable + c.quarantine + c.meta_free + c.struct_pending + c.beyond_hw;
	return c;
}

bool
sift_fsm_tail_coarse_eligible(const SiftTailCoarse *coarse, BlockNumber hw, bool relocated)
{
	return coarse->beyond_hw > 0 || sift_fsm_tail_enough(coarse->total, hw, relocated);
}

/*
 * O(1) read-only bound on metadata-slab tail blocks that draining pool_mask and reclaiming unblocked
 * structural retirements can free at `end`. Returns 0 when no metadata slab ends at `end` (interior-only).
 */
uint64
sift_fsm_tail_pending_meta_blocks(Relation rel, BlockNumber end)
{
	SiftFsmQuarantinePeek peek = sift_fsm_quarantine_peek(rel);
	uint64		pending = peek.struct_reader_blocked || peek.struct_replay_blocked ? 0 : peek.struct_pending_blocks;
	uint32		holdoff = InterruptHoldoffCount;
	Buffer		rootbuf = sift_fsm_share_root(rel);
	uint64		reclaimable = 0;

	PG_TRY();
	{
		Page		root = BufferGetPage(rootbuf);
		const SiftFsmMetaPageData *m = FSMM(root);
		uint64		pool_blocks = pg_popcount32(m->pool_mask);

		pending += pool_blocks;
		if (pending > 0)
		{
			SiftFsmSlabDir d = sift_fsm_dir_read(rel, root, NULL);
			int			k = sift_fsm_dir_find(&d, end - 1);

			if (k > 0 && d.slab[k]->start + d.slab[k]->nblocks == end)
			{
				const SiftFsmSlab *s = d.slab[k];
				uint32		used = sift_fsm_slab_used(s);
				uint64		after_free = (uint64) m->meta_free_count + pending;

				if (used <= pending && after_free >= s->nblocks + sift_fsm_meta_reserve(d.n - 1))
					reclaimable = s->nblocks;
				else if (used > 0)
				{
					uint32		rem_used = used > pending ? used - (uint32) pending : 0;
					uint32		keep = Max(rem_used, SIFT_FSM_SLAB_FIRST);

					if (s->nblocks >= keep + SIFT_TAIL_SHRINK_MIN_BLOCKS)
						reclaimable = s->nblocks - keep;
				}
			}
			sift_fsm_dir_free(&d);
		}
	}
	PG_CATCH();
	{
		sift_xlog_catch_release(&(SiftXlog) {0}, holdoff, rootbuf);
		PG_RE_THROW();
	}
	PG_END_TRY();
	UnlockReleaseBuffer(rootbuf);
	return reclaimable;
}

static bool
may_shrink(Relation rel, bool relocated)
{
	BlockNumber hw = high_water(rel);
	BlockNumber nblocks = RelationGetNumberOfBlocks(rel);
	SiftTailCoarse coarse = sift_fsm_tail_coarse(rel, hw, nblocks);

	return sift_fsm_tail_coarse_eligible(&coarse, hw, relocated);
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
	return (plan.cut < nblocks && (nblocks > high_water(rel) || sift_fsm_tail_enough(nblocks - plan.cut, nblocks, relocated))) ||
		sift_fsm_tail_enough(plan.matured, nblocks, relocated);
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
	{
		if (may_shrink(rel, relocated))
			sift_maint_note_tail_deferred(MyDatabaseId);
		return (SiftTailShrinkResult) {.standby_skipped = true};
	}
	if (sift_xid_unassignable())
		return (SiftTailShrinkResult) {0};
	res = tail_shrink_pass(rel, relocated);
	if (res.standby_skipped)
		sift_maint_note_tail_deferred(MyDatabaseId);
	else
		note_shrink(rel, res.lock_skipped, res.blocks_truncated > 0);
	return res;
}
