#include "core/host.h"
#include "core/bounds.h"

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

static void
note_min(SiftFsmRootV2 *v2, FullTransactionId xid, uint32 count)
{
	if (count == 0)
		return;
	if (v2->quarantine_min_count == 0 || FullTransactionIdPrecedes(xid, v2->quarantine_min_safexid))
	{
		v2->quarantine_min_safexid = xid;
		v2->quarantine_min_count = count;
	}
	else if (FullTransactionIdEquals(xid, v2->quarantine_min_safexid))
		v2->quarantine_min_count += count;
}

void
sift_fsm_quarantine_note(SiftFsmRootV2 *v2, FullTransactionId xid)
{
	note_min(v2, xid, 1);
}

/* The former zero padding stores the minimum's first slot and multiplicity. */
void
sift_fsm_queue_summarize(SiftFsmPageData *p)
{
	sift_phase_visit(sift_resource_id(core_fsm_reclaim, fsm_queue_summarize_visits, count));
	uint32		slot = 0, count = 0;

	for (uint32 i = 0; i < p->nentries; i++)
	{
		if (FullTransactionIdPrecedes(p->ext[i].safexid, p->ext[slot].safexid))
		{
			slot = i;
			count = 0;
		}
		if (FullTransactionIdEquals(p->ext[i].safexid, p->ext[slot].safexid))
			count++;
	}
	p->pad = (count << 16) | slot;
}

static void
note_page(SiftFsmRootV2 *summary, const SiftFsmPageData *p, bool valid_only)
{
	sift_phase_visit(sift_resource_id(core_fsm_reclaim, note_page_visits, count));
	uint32		slot = p->pad & 0xffff;
	uint32		count = p->pad >> 16;

	if (count && slot < p->nentries && (!valid_only || FullTransactionIdIsValid(p->ext[slot].safexid)))
		note_min(summary, p->ext[slot].safexid, count);
	else
		for (uint32 i = 0; i < p->nentries; i++)
			if (!valid_only || FullTransactionIdIsValid(p->ext[i].safexid))
				sift_fsm_quarantine_note(summary, p->ext[i].safexid);
}

/* The pages following the head, then one aggregate for the rest. Only records
 * that leave this suffix intact or explicitly advance it carry its LSN forward. */
typedef struct QueueWindow
{
	RelFileLocator locator;
	XLogRecPtr	lsn;
	SiftFsmRootV2 page[64];
	SiftFsmRootV2 rest;
	int			first, n;
	bool		ready;
} QueueWindow;

static QueueWindow window;

static bool
window_matches(Relation rel, Page root)
{
	return window.ready && RelationNeedsWAL(rel) && window.lsn == PageGetLSN(root) &&
		RelFileLocatorEquals(window.locator, rel->rd_locator);
}

static SiftFsmRootV2
queue_summary(Relation rel, BlockNumber head, bool valid_only, QueueWindow *cache)
{
	sift_phase_visit(sift_resource_id(core_fsm_reclaim, queue_summary_visits, count));
	SiftFsmRootV2 summary = {0};
	SiftWalk	w = SIFT_WALK_INIT(rel, "the allocator quarantine");

	for (BlockNumber blk = head; sift_walk_on(&w, blk);)
	{
		Buffer		buf = sift_fsm_share_list_page(rel, blk, SIFT_FSM_CLASS_QUEUE);
		const SiftFsmPageData *p = FSMP(BufferGetPage(buf));

		if (cache)
			note_page(cache->n < lengthof(cache->page) ? &cache->page[cache->n++] : &cache->rest, p, false);
		else
			note_page(&summary, p, valid_only);
		blk = p->next_blk;
		UnlockReleaseBuffer(buf);
	}
	return summary;
}

void
sift_fsm_quarantine_refresh(Relation rel, Page root, const SiftFsmPageData *queue)
{
	sift_phase_visit(sift_resource_id(core_fsm_reclaim, fsm_quarantine_refresh_visits, count));
	SiftFsmRootV2 summary;

	if (!window_matches(rel, root))
	{
		window = (QueueWindow) {.locator = rel->rd_locator, .lsn = PageGetLSN(root)};
		queue_summary(rel, queue->next_blk, false, &window);
		window.ready = true;
	}
	summary = window.rest;
	for (int i = window.first; i < window.n; i++)
		note_min(&summary, window.page[i].quarantine_min_safexid, window.page[i].quarantine_min_count);
	note_page(&summary, queue, false);
	FSMV2(root)->quarantine_min_safexid = summary.quarantine_min_safexid;
	FSMV2(root)->quarantine_min_count = summary.quarantine_min_count;
}

void
sift_fsm_queue_finish(FsmCtx *c, SiftXlog *x, bool advance)
{
	Page		root = BufferGetPage(x->buf[0]);
	bool		carry = window_matches(c->rel, root);

	Assert(BufferGetBlockNumber(x->buf[0]) == SIFT_FSM_BLKNO);
	sift_xlog_finish(x);
	if (carry)
	{
		window.lsn = PageGetLSN(root);
		if (advance && window.first == window.n)
			window.ready = false;
		else if (advance)
		{
			window.first++;
			note_page(&window.rest, FSMP(BufferGetPage(x->buf[1])), false);
		}
	}
	sift_fsm_xlog_release_own(c, x);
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
				sift_fsm_root_v2_init(root, queue_summary(c->rel, FSMM(root)->quarantine_head, false, NULL));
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
			p.min_safexid = queue_summary(rel, FSMM(root)->quarantine_head, true, NULL).quarantine_min_safexid;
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
