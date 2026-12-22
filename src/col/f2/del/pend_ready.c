#include "core/host.h"

#include "storage/procarray.h"

#include "col/f2/del/pend.h"
#include "col/f2/l0/slab.h"
#include "col/f2/vacuum/run.h"
#include "core/f2/walk.h"
#include "core/maint/sched.h"
#include "core/page_io.h"

uint16
sift_pend_del_wait_reason(Relation rel, bool slab_busy)
{
	uint16		flags = SIFT_PEND_DEL_WAITING;

	if (rel->rd_rel->relkind == RELKIND_INDEX && !rel->rd_index->indisvalid)
		flags |= SIFT_PEND_DEL_WAIT_INDEX;
	if (slab_busy)
		flags |= SIFT_PEND_DEL_WAIT_SLAB;
	return flags;
}

static bool
xid_resolved(Page page, const SiftPendDelPageData *pd)
{
	int			n = (SiftPageGetUsed(page) - offsetof(SiftPendDelPageData, recs)) / sizeof(SiftPendDelRec);

	for (int i = 0; i < n; i++)
		if ((pd->recs[i].tid & SIFT_PD_TID_SUCC) == 0 &&
			(!TransactionIdIsNormal(pd->recs[i].xmax) || !TransactionIdIsInProgress(pd->recs[i].xmax)))
			return true;
	return false;
}

static bool
chain_ready(Relation rel, const SiftPartitionEntry *e, const SiftPartTailView *tv_in, Page head_page,
			int min_normal, int growing, bool may_flush_slab, bool urgent, BlockNumber *blocked_slab)
{
	SiftWalk	w = SIFT_WALK_INIT(rel, "the pending deletes");
	SiftPartTailView local_tv;
	const SiftPartTailView *tv = tv_in;
	bool		index_ready = (sift_pend_del_wait_reason(rel, false) & SIFT_PEND_DEL_WAIT_INDEX) == 0;
	bool		check_slab;
	bool		due = false, ready = false;
	int			normal = growing;

	if (tv == NULL)
	{
		sift_part_tail_read(rel, e, &local_tv);
		tv = &local_tv;
	}
	check_slab = tv->l0_head != InvalidBlockNumber;
	for (BlockNumber blk = tv->pd_head; sift_walk_on(&w, blk);)
	{
		bool		first = blk == tv->pd_head;
		Buffer		buf = (first && head_page != NULL) ? InvalidBuffer : sift_pd_lock_page(rel, blk, (uint32) e->part_id, BUFFER_LOCK_SHARE);
		Page		page = buf != InvalidBuffer ? BufferGetPage(buf) : head_page;
		const SiftPendDelPageData *pd = (const SiftPendDelPageData *) SiftPageGetData(page);
		uint16		flags = pd->flags;
		FullTransactionId min_xid = pd->min_xid;
		bool		transactional = urgent && index_ready && FullTransactionIdIsNormal(pd->max_xid);
		bool		resolved = (flags & SIFT_PEND_DEL_WAIT_MASK) == SIFT_PEND_DEL_WAITING && xid_resolved(page, pd);

		blk = pd->next_blk;
		if (buf != InvalidBuffer)
			UnlockReleaseBuffer(buf);
		if ((flags & SIFT_PEND_DEL_SETTLED) != 0)
			return ready || (first && min_normal == 0);
		/* A fold replaces the unsettled chain, so a slab-blocked page pins it even when another page is ready. */
		if (check_slab && (flags & SIFT_PEND_DEL_WAIT_SLAB) != 0)
		{
			if (!may_flush_slab || !sift_l0_slab_flush_available(rel, e))
			{
				if (blocked_slab != NULL)
					*blocked_slab = tv->l0_head;
				return false;
			}
			check_slab = false;
		}
		if ((flags & SIFT_PEND_DEL_WAITING) == 0)
		{
			due |= min_normal == 0 || (flags & SIFT_PEND_DEL_PLAIN) != 0 || GlobalVisCheckRemovableFullXid(NULL, min_xid);
			normal++;
			ready |= transactional || (normal >= min_normal && due);
		}
		else if ((flags & SIFT_PEND_DEL_WAIT_INDEX) == 0 || index_ready)
			ready |= resolved || (flags & (SIFT_PEND_DEL_WAIT_INDEX | SIFT_PEND_DEL_WAIT_SLAB)) != 0;
		if (ready && !check_slab)
			return true;
	}
	return ready;
}

bool
sift_pend_del_chain_ready_at(Relation rel, const SiftPartitionEntry *e, const SiftPartTailView *tv, Page head_page,
							 int min_normal, int growing, bool may_flush_slab, bool urgent, BlockNumber *blocked_slab)
{
	return chain_ready(rel, e, tv, head_page, min_normal, growing, may_flush_slab, urgent, blocked_slab);
}

bool
sift_pend_del_chain_ready(Relation rel, const SiftPartitionEntry *e, int min_normal, int growing, bool may_flush_slab)
{
	return chain_ready(rel, e, NULL, NULL, min_normal, growing, may_flush_slab, false, NULL);
}

bool
sift_pend_del_foldable(Relation rel, uint64 part_id, const uint8 *key_lo, int growing, bool may_flush_slab, BlockNumber *blocked_slab)
{
	SiftPartitionEntry e;

	return sift_manifest_find_entry(rel, part_id, key_lo, &e) &&
		chain_ready(rel, &e, NULL, NULL, SIFT_PEND_DEL_FOLD_PAGES, growing, may_flush_slab, false, blocked_slab);
}

bool
sift_pend_del_worker_ready(Relation rel, const SiftPartitionEntry *e, bool urgent)
{
	return chain_ready(rel, e, NULL, NULL, SIFT_PEND_DEL_FOLD_PAGES, 0, true, urgent, NULL);
}

void
sift_pend_del_request_ready(Relation rel, uint64 part_id, const uint8 *key_lo)
{
	SiftPartitionEntry e;

	if (sift_maint_here_available() && sift_manifest_find_entry(rel, part_id, key_lo, &e) && sift_pend_del_worker_ready(rel, &e, true))
		(void) sift_f2_maint_request(rel, SIFT_MK_PEND_DEL_FOLD, part_id, key_lo);
}

void
sift_pend_del_request_ready_at(Relation rel, const SiftPartitionEntry *e, const SiftPartTailView *tv, bool head_ready)
{
	if (!sift_maint_here_available())
		return;
	if (head_ready || sift_pend_del_chain_ready_at(rel, e, tv, NULL, SIFT_PEND_DEL_FOLD_PAGES, 0, true, true, NULL))
		(void) sift_f2_maint_request(rel, SIFT_MK_PEND_DEL_FOLD, e->part_id, e->key_lo);
}
