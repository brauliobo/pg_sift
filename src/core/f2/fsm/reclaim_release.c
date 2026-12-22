/*
 * core/f2/fsm/reclaim_release.c - quarantine backpressure check and release entry point.
 */
#include "core/host.h"
#include "access/xact.h"
#include "miscadmin.h"

#include "col/f2/meta.h"
#include "core/f2/fsm/fsm.h"
#include "core/f2/fsm/int.h"
#include "core/horizon.h"
#include "core/limits.h"
#include "core/maint/maint.h"
#include "core/page_io.h"

static pg_noinline void
quarantine_backpressure_read_try(Relation rel, Buffer buf0, BlockNumber *hw, uint64 *mvcc_blocks, uint64 *not_live, uint32 holdoff)
{
	PG_TRY();
	{
		Buffer		rootbuf;
		const SiftFsmMetaPageData *m;

		*hw = SIFT_COL_META(BufferGetPage(buf0))->high_water;
		rootbuf = sift_fsm_share_root(rel);
		m = FSMM(BufferGetPage(rootbuf));
		*mvcc_blocks = m->quarantine_blocks;
		*not_live = *mvcc_blocks + sift_fsm_root_reusable(m) + sift_fsm_struct_pending(BufferGetPage(rootbuf));
		UnlockReleaseBuffer(rootbuf);
	}
	PG_CATCH();
	{
		sift_xlog_catch_release(&(SiftXlog) {0}, holdoff, buf0);
		PG_RE_THROW();
	}
	PG_END_TRY();
}

static bool
quarantine_backpressure(Relation rel, uint64 min_blocks, uint64 extra_blocks)
{
	uint32		holdoff;
	Buffer		buf0;
	BlockNumber hw = 0;
	uint64		mvcc_blocks = 0;
	uint64		not_live = 0;
	uint64		live;
	FullTransactionId dummy = InvalidFullTransactionId;

	sift_fsm_reclaim_maintenance(rel);
	holdoff = InterruptHoldoffCount;
	buf0 = sift_col_meta_lock(rel, BUFFER_LOCK_SHARE);
	quarantine_backpressure_read_try(rel, buf0, &hw, &mvcc_blocks, &not_live, holdoff);
	UnlockReleaseBuffer(buf0);
	/*
	 * Keep forward progress on small/single-part relations: lookahead
	 * (extra_blocks > 0) guards against overshooting an existing pinned
	 * quarantine, but must not starve the first compaction when quarantine
	 * is empty (mvcc_blocks == 0).
	 */
	if (extra_blocks > 0 && mvcc_blocks == 0)
		return false;
	mvcc_blocks += extra_blocks;
	if (mvcc_blocks < min_blocks)
		return false;
	hw = Min(hw, RelationGetNumberOfBlocks(rel));
	live = (uint64) hw > not_live ? (uint64) hw - not_live : 1;
	if (mvcc_blocks * 100 < live * SIFT_FSM_PIN_BACKPRESSURE_PCT)
		return false;
	/* Only treat quarantine as pinned when an older horizon, standby, or reader pin actually holds back reclamation */
	{
		FullTransactionId my_xid = GetTopFullTransactionIdIfAny();
		FullTransactionId target = FullTransactionIdIsValid(my_xid) ? my_xid : ReadNextFullTransactionId();

		return FullTransactionIdPrecedes(sift_horizon(rel), target) ||
			sift_horizon_vacuum_reading_other(rel, &dummy) ||
			sift_maint_standby_streams();
	}
}

bool
sift_fsm_quarantine_backpressure_min(Relation rel, uint64 min_blocks)
{
	return quarantine_backpressure(rel, min_blocks, 0);
}

bool
sift_fsm_quarantine_backpressure_for(Relation rel, uint64 extra_blocks)
{
	return quarantine_backpressure(rel, SIFT_FSM_PIN_MIN_BLOCKS, extra_blocks);
}

bool
sift_fsm_quarantine_backpressure(Relation rel)
{
	return quarantine_backpressure(rel, SIFT_FSM_PIN_MIN_BLOCKS, 0);
}

void
sift_fsm_release_in(Relation rel, SiftXlog *x, const SiftExtent *ext, int n, FullTransactionId safexid)
{
	Page root = sift_fsm_xlog_root(rel, x);

	sift_fsm_release_guard(rel, root, ext, n);
	sift_fsm_release_mvcc_in(rel, x, root, ext, n, safexid);
}
