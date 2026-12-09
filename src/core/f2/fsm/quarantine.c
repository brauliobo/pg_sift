#include "core/host.h"

#include "miscadmin.h"

#include "col/f2/meta.h"
#include "core/f2/fsm/int.h"
#include "core/f2/walk.h"
#include "core/horizon.h"
#include "core/maint/maint.h"
#include "core/maint/pace.h"

void
sift_fsm_root_v2_init(Page root, SiftFsmRootV2 summary)
{
	*FSMV2(root) = summary;
	FSMM(root)->version = SIFT_FSM_VERSION_V2;
	FSMM(root)->window_first = FSMM(root)->window_target = 0;
	for (int k = 0; k < SIFT_FSM_WINDOW_CLASSES; k++)
		FSMV2(root)->window_prev[k] = InvalidBlockNumber;
}

void
sift_fsm_quarantine_note(SiftFsmRootV2 *v2, FullTransactionId xid)
{
	if (v2->quarantine_min_count == 0 || FullTransactionIdPrecedes(xid, v2->quarantine_min_safexid))
	{
		v2->quarantine_min_safexid = xid;
		v2->quarantine_min_count = 1;
	}
	else if (FullTransactionIdEquals(xid, v2->quarantine_min_safexid))
		v2->quarantine_min_count++;
}

static SiftFsmRootV2
queue_summary(Relation rel, BlockNumber head, bool valid_only)
{
	SiftFsmRootV2 summary = {0};
	SiftWalk	w = SIFT_WALK_INIT(rel, "the allocator quarantine");

	for (BlockNumber blk = head; sift_walk_on(&w, blk);)
	{
		Buffer		buf = sift_fsm_share_list_page(rel, blk, SIFT_FSM_CLASS_QUEUE);
		const SiftFsmPageData *p = FSMP(BufferGetPage(buf));

		for (uint32 i = 0; i < p->nentries; i++)
			if (!valid_only || FullTransactionIdIsValid(p->ext[i].safexid))
				sift_fsm_quarantine_note(&summary, p->ext[i].safexid);
		blk = p->next_blk;
		UnlockReleaseBuffer(buf);
	}
	return summary;
}

void
sift_fsm_quarantine_refresh(Relation rel, SiftFsmRootV2 *v2, const SiftFsmPageData *queue, SiftFsmQuarantineTail *tail)
{
	SiftFsmRootV2 summary;

	/* A batch promotes from one head under block 0, so the remaining pages only need one pass. */
	if (!tail->scanned)
	{
		tail->summary = queue_summary(rel, queue->next_blk, false);
		tail->scanned = true;
	}
	summary = tail->summary;
	for (uint32 i = 0; i < queue->nentries; i++)
		sift_fsm_quarantine_note(&summary, queue->ext[i].safexid);
	v2->quarantine_min_safexid = summary.quarantine_min_safexid;
	v2->quarantine_min_count = summary.quarantine_min_count;
}

static pg_noinline bool
upgrade_root(FsmCtx *c, SiftXlog *x, bool structural, uint32 holdoff)
{
	bool		upgraded;

	PG_TRY();
	{
		Page		root, meta;

		*x = sift_xlog_start(c->rel);
		meta = sift_xlog_register(x, c->buf0, 0);
		root = sift_xlog_register(x, sift_fsm_lock_root(c->rel), 0);
		upgraded = sift_fsm_spill_root_slab(c, x, root, structural ? SIFT_FSM_ROOT_SLABS : SIFT_FSM_ROOT_SLABS_V2);
		if (upgraded)
		{
			if (structural)
			{
				sift_fsm_root_struct_init(root);
				SIFT_COL_META(meta)->common.compat_flags |= SIFT_COMPAT_FSM_STRUCT_Q;
			}
			else
			{
				sift_fsm_root_v2_init(root, queue_summary(c->rel, FSMM(root)->quarantine_head, false));
				SIFT_COL_META(meta)->common.ro_compat_flags |= SIFT_ROCOMPAT_FSM_ROOT_V2;
			}
			sift_fsm_root_seal(root);
			sift_meta_seal(meta, SIFT_COL_META(meta)->common.struct_size);
			sift_fsm_xlog_done(c, x);
		}
		else
			sift_fsm_xlog_abort_own(c, x);
	}
	PG_CATCH();
	{
		sift_fsm_xlog_catch(c, x, holdoff);
		PG_RE_THROW();
	}
	PG_END_TRY();
	return upgraded;
}

static void
upgrade_layout(FsmCtx *c, bool structural)
{
	SiftXlog	x = {0};

	if (!upgrade_root(c, &x, structural, InterruptHoldoffCount))
	{
		sift_fsm_claim_slab(c);
		SIFT_INVARIANT(upgrade_root(c, &x, structural, InterruptHoldoffCount), "claiming a slab makes room for the old root descriptor");
	}
}

void sift_fsm_quarantine_upgrade(FsmCtx *c) { upgrade_layout(c, false); }
void sift_fsm_struct_upgrade(FsmCtx *c) { upgrade_layout(c, true); }

static void
ensure_v2(FsmCtx *c, void *arg)
{
	if ((SIFT_COL_META(BufferGetPage(c->buf0))->common.ro_compat_flags & SIFT_ROCOMPAT_FSM_ROOT_V2) == 0)
		sift_fsm_quarantine_upgrade(c);
}

void
sift_fsm_ensure_root_v2(Relation rel)
{
	Buffer		buf = sift_fsm_share_root(rel);
	bool		v2 = sift_fsm_root_v2(BufferGetPage(buf));

	UnlockReleaseBuffer(buf);
	if (!v2)
	{
		uint32		holdoff = InterruptHoldoffCount;
		FsmCtx		c = sift_fsm_ctx_open(rel);

		sift_fsm_ctx_try(&c, ensure_v2, NULL, holdoff);
		sift_fsm_ctx_close(&c);
	}
}

SiftFsmQuarantinePeek
sift_fsm_quarantine_peek(Relation rel)
{
	SiftFsmQuarantinePeek p = {0};
	uint32		holdoff = InterruptHoldoffCount;
	Buffer		rootbuf = sift_fsm_share_root(rel);

	PG_TRY();
	{
		Page		root = BufferGetPage(rootbuf);

		p.blocks = FSMM(root)->quarantine_blocks;
		if (sift_fsm_root_v2(root))
			p.min_safexid = FSMV2(root)->quarantine_min_safexid;
		if (p.blocks > 0 && !FullTransactionIdIsValid(p.min_safexid))
			p.min_safexid = queue_summary(rel, FSMM(root)->quarantine_head, true).quarantine_min_safexid;
	}
	PG_CATCH();
	{
		sift_xlog_catch_release(&(SiftXlog) {0}, holdoff, rootbuf);
		PG_RE_THROW();
	}
	PG_END_TRY();
	UnlockReleaseBuffer(rootbuf);
	if (p.blocks == 0)
		return p;
	p.horizon = sift_horizon(rel);
	p.vacuum_reading = sift_horizon_vacuum_reading(rel);
	p.standby_horizon = sift_maint_standby_streams() ? sift_standby_safe_horizon(rel, false) : InvalidFullTransactionId;
	return p;
}
