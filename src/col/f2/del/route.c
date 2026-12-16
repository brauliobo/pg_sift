/*
 * col/f2/del/route.c - where the pending deletes of a statement go (col/f2/del/delete.h): the buffer of the partition, or a fold of it by the statement or by the maintenance.
 */
#include "core/host.h"

#include "miscadmin.h"

#include "col/f2/del/delete.h"
#include "col/f2/del/pend.h"
#include "col/f2/vacuum/run.h"
#include "core/f2/gate.h"
#include "core/maint/sched.h"
#include "core/part_lock.h"

#define SIFT_DEL_FINISH_TRIES	16

/* The deletes of a partition may have left the rows of a part dead enough to rewrite: the maintenance is asked for it (a long chain or a slab of its own are asked for where they grow) */
static void
note_dead(Relation rel, uint64 part_id, const uint8 *key_lo)
{
	SiftPartitionEntry e;

	if (sift_manifest_find_entry(rel, part_id, key_lo, &e))
		sift_f2_maint_note_parts(rel, &e, 1, false);
}

static bool
forced_fold_at(Relation rel, uint64 part_id, const SiftPartitionEntry *e, BlockNumber *blocked_slab)
{
	bool		foldable = false;
	SiftPartTailView tv;

	*blocked_slab = InvalidBlockNumber;
	sift_part_tail_read(rel, e, &tv);
	if (tv.pd_head != InvalidBlockNumber &&
		sift_pend_del_stamp(rel, part_id, tv.pd_head, SIFT_PD_CHAIN_UNSETTLED).pages >= 4 * SIFT_PEND_DEL_FOLD_PAGES)
		foldable = sift_pend_del_foldable(rel, part_id, e->key_lo, 0, false, blocked_slab);
	return *blocked_slab != InvalidBlockNumber || foldable;
}

static BlockNumber
blocked_forced_slab(Relation rel, uint64 part_id, const uint8 *key_lo)
{
	SiftPartitionEntry e;
	BlockNumber blocked_slab = InvalidBlockNumber;

	if (sift_manifest_find_entry(rel, part_id, key_lo, &e))
		(void) forced_fold_at(rel, part_id, &e, &blocked_slab);
	return blocked_slab;
}

static bool
next_forced_slab_blocker(Relation rel, uint64 *part_id, uint8 *key_lo, BlockNumber *blocked_slab)
{
	SiftPartitionEntry e;
	const uint8 *k = key_lo;
	bool		more;

	sift_manifest_lock_part(rel, part_id, &k, &e);
	memcpy(key_lo, e.key_lo, SIFT_BOUND_BYTES);
	more = forced_fold_at(rel, *part_id, &e, blocked_slab);
	sift_part_lock_release(rel, *part_id, SIFT_PART_CHANGE, ExclusiveLock);
	return more;
}

/* The records do not fit the pages of the chain, and a page for them is the one that makes it SIFT_PEND_DEL_FOLD_PAGES long */
static bool
fills_last_page(Relation rel, uint64 part_id, const uint8 *key_lo, int n)
{
	SiftPartitionEntry e;
	SiftPartTailView tv;
	SiftChainStamp st;

	if (!sift_manifest_find_entry(rel, part_id, key_lo, &e))
		return false;
	sift_part_tail_read(rel, &e, &tv);
	if (tv.pd_head == InvalidBlockNumber)
		return false;
	st = sift_pend_del_stamp(rel, part_id, tv.pd_head, SIFT_PD_CHAIN_UNSETTLED);
	return st.pages + 1 >= SIFT_PEND_DEL_FOLD_PAGES && st.count + n > (uint64) st.pages * SIFT_PEND_DEL_CAP;
}

/*
 * A buffer of pending deletes that has SIFT_PEND_DEL_FOLD_PAGES pages is folded by the maintenance when it is there, not by the statement that filled it; a statement folds it itself when the queue
 * is not there or the buffer has grown to four times that. A statement that folds the buffer anyway does not write the page that makes it long enough first: the records go into the fold.
 */
BlockNumber
sift_del_route(Relation rel, uint64 part_id, const uint8 *key_lo, const SiftPendDelRec *recs, int n, const SiftPartSpec *spec)
{
	bool		maint = sift_maint_here_available();
	bool		may_flush_slab = !sift_part_lock_mode_held(rel, part_id, SIFT_PART_CHANGE, ExclusiveLock);
	BlockNumber blocked_slab = InvalidBlockNumber;

	if (n >= SIFT_BULK_DEL_MIN || (!maint && fills_last_page(rel, part_id, key_lo, n) &&
								  sift_pend_del_foldable(rel, part_id, key_lo, 1, may_flush_slab, NULL)))
	{
		(void) sift_del_bulk(rel, part_id, key_lo, recs, n, true, spec);
		if (!may_flush_slab)
			blocked_slab = blocked_forced_slab(rel, part_id, key_lo);
	}
	else
	{
		int			pages = sift_pend_del_append(rel, part_id, key_lo, recs, n, 0);
		bool		forced = pages >= 4 * SIFT_PEND_DEL_FOLD_PAGES;
		bool		watchdog = pages >= 2 * SIFT_PEND_DEL_FOLD_PAGES;

		if (maint && pages < SIFT_PEND_DEL_FOLD_PAGES)
			sift_pend_del_request_ready(rel, part_id, key_lo);
		else if (sift_pend_del_foldable(rel, part_id, key_lo, 0, may_flush_slab || (maint && !forced),
								   forced && !may_flush_slab ? &blocked_slab : NULL) &&
			(forced || !(watchdog ? sift_f2_maint_wake(rel, SIFT_MK_PEND_DEL_FOLD, part_id, key_lo) :
						 sift_f2_maint_request(rel, SIFT_MK_PEND_DEL_FOLD, part_id, key_lo))))
		{
			(void) sift_del_bulk(rel, part_id, key_lo, NULL, 0, true, spec);
			if (forced && !may_flush_slab)
				blocked_slab = blocked_forced_slab(rel, part_id, key_lo);
		}
	}
	note_dead(rel, part_id, key_lo);
	return blocked_slab;
}

bool
sift_del_route_range(Relation rel, uint64 part_id, const uint8 *key_lo, const uint8 *key_hi,
					 const SiftPendDelRec *recs, int n, const SiftPartSpec *spec)
{
	BlockNumber blocked_slab;

	if (sift_del_bulk_range(rel, part_id, key_lo, key_hi, recs, n, true, spec) < 0)
		return false;
	blocked_slab = blocked_forced_slab(rel, part_id, key_lo);
	note_dead(rel, part_id, key_lo);
	sift_del_route_finish(rel, part_id, key_lo, spec, blocked_slab);
	return true;
}

void
sift_del_route_finish(Relation rel, uint64 part_id, const uint8 *key_lo, const SiftPartSpec *spec, BlockNumber blocked_slab)
{
	SiftPartitionEntry e;
	uint8		cur_key[SIFT_BOUND_BYTES];
	bool		more = blocked_slab != InvalidBlockNumber;

	if (!more)
		return;
	memcpy(cur_key, key_lo, sizeof(cur_key));
	for (int tries = 0; tries < SIFT_DEL_FINISH_TRIES && more; tries++)
	{
		CHECK_FOR_INTERRUPTS();
		if (blocked_slab != InvalidBlockNumber)
			(void) sift_l0_slab_flush_at(rel, part_id, cur_key, spec, blocked_slab);
		(void) sift_del_bulk(rel, part_id, cur_key, NULL, 0, true, spec);
		SIFT_F2_GATE(SIFT_F2_GATE_DEL_FINISH);
		more = next_forced_slab_blocker(rel, &part_id, cur_key, &blocked_slab);
	}
	sift_manifest_find_key(rel, cur_key, &e);
	sift_f2_maint_note_parts(rel, &e, 1, false);
}
