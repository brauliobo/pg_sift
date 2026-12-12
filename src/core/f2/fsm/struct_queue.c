#include "core/host.h"

#include "miscadmin.h"

#include "col/f2/meta.h"
#include "core/f2/fsm/int.h"
#include "core/f2/fsm/struct_xlog.h"
#include "core/horizon.h"
#include "core/shm/struct_epoch.h"

void
sift_fsm_root_struct_init(Page root)
{
	*FSMSTRUCT(root) = (SiftFsmStructQueue) {.head = InvalidBlockNumber,.tail = InvalidBlockNumber};
	FSMM(root)->version = SIFT_FSM_VERSION;
}

Page
sift_fsm_xlog_root(Relation rel, SiftXlog *x)
{
	for (int i = 0; i < x->n; i++)
		if (BufferGetBlockNumber(x->buf[i]) == SIFT_FSM_BLKNO)
			return x->page[i];
	return sift_xlog_register(x, sift_fsm_lock_root(rel), 0);
}

uint64
sift_fsm_struct_pending(Page root)
{
	return sift_fsm_root_has_struct(root) ? FSMSTRUCT(root)->blocks : 0;
}

void
sift_fsm_walk_struct_queue(Relation rel, Page root, ExtVec *out, ExtVec *pages)
{
	Size first = out->n;
	BlockNumber tail;
	uint64 epoch = 0;
	const SiftFsmStructQueue *q = FSMSTRUCT(root);

	if (!sift_fsm_root_has_struct(root))
		return;
	tail = sift_fsm_walk_list(rel, q->head, SIFT_FSM_CLASS_STRUCT_Q, out, pages);
	if (tail != q->tail || out->n - first != q->extents || q->extents != q->blocks || q->reserved != 0 ||
		(sift_fsm_root_has_replay_fence(root) && FSMFENCE(root)->epoch > q->struct_epoch))
		SIFT_CORRUPT(rel, "The structural queue disagrees with the allocator root.");
	for (Size i = first; i < out->n; i++)
	{
		const SiftFsmExtent *e = &out->v[i];

		if (e->nblocks != 1 || e->retire_epoch == 0 || e->retire_epoch < epoch || e->retire_epoch > q->struct_epoch)
			SIFT_CORRUPT(rel, "The structural queue entry for block %u is invalid.", e->start);
		epoch = e->retire_epoch;
	}
}

static bool
tail_room(Relation rel, Page root, int n)
{
	BlockNumber tail = FSMSTRUCT(root)->tail;
	Buffer buf;
	bool room;

	if (tail == InvalidBlockNumber)
		return false;
	buf = sift_fsm_share_list_page(rel, tail, SIFT_FSM_CLASS_STRUCT_Q);
	room = FSMP(BufferGetPage(buf))->nentries + n <= SIFT_FSM_PAGE_CAP;
	UnlockReleaseBuffer(buf);
	return room;
}

static bool
struct_release_room(Relation rel, int n, bool check_pressure)
{
	uint32 holdoff = InterruptHoldoffCount;
	Buffer buf = sift_fsm_share_root(rel);
	bool room;

	PG_TRY();
	{
		Page root = BufferGetPage(buf);

		room = sift_fsm_root_has_struct(root) &&
			(!check_pressure || sift_fsm_struct_pending(root) + n <= SIFT_FSM_POOL_SPAN) && tail_room(rel, root, n);
	}
	PG_CATCH();
	{
		sift_xlog_catch_release(&(SiftXlog) {0}, holdoff, buf);
		PG_RE_THROW();
	}
	PG_END_TRY();
	UnlockReleaseBuffer(buf);
	return room;
}

bool
sift_fsm_struct_release_room(Relation rel, int n)
{
	return struct_release_room(rel, n, false);
}

void
sift_fsm_prepare_struct_tail(FsmCtx *c, int n)
{
	Relation rel = c->rel;
	uint32 holdoff = InterruptHoldoffCount;
	SiftXlog *x;

	if (sift_fsm_struct_release_room(rel, n))
		return;
	x = palloc0(sizeof(*x));
	if (sift_fsm_stats_fast(rel).meta_free == 0)
		sift_fsm_grow_meta(c);
	PG_TRY();
	{
		Page root, page;
		SiftFsmStructQueue *q;
		BlockNumber blk;

		*x = sift_xlog_start(rel);
		root = sift_fsm_xlog_root(rel, x);
		q = FSMSTRUCT(root);
		blk = sift_fsm_slab_take(rel, x, root);
		SIFT_INVARIANT(blk != InvalidBlockNumber, "the allocator reserves a page for the structural queue");
		if (q->tail == InvalidBlockNumber)
			q->head = blk;
		else
		{
			Page tail = sift_xlog_register(x, sift_fsm_lock_list_page(rel, q->tail, SIFT_FSM_CLASS_STRUCT_Q), 0);

			FSMP(tail)->next_blk = blk;
			sift_fsm_list_seal(tail);
		}
		q->tail = blk;
		page = sift_xlog_register(x, sift_blk_new(rel, blk), GENERIC_XLOG_FULL_IMAGE);
		sift_fsm_init_list_page(page, SIFT_FSM_CLASS_STRUCT_Q, SIFT_FSM_PAGE_DEFERRED, InvalidBlockNumber);
		sift_fsm_list_seal(page);
		sift_fsm_root_seal(root);
		sift_fsm_xlog_done(c, x);
	}
	PG_CATCH();
	{
		sift_fsm_xlog_catch(c, x, holdoff);
		PG_RE_THROW();
	}
	PG_END_TRY();
	pfree(x);
}

static void
make_release_room(FsmCtx *c, void *arg)
{
	const SiftMetaCommon *meta = &SIFT_COL_META(BufferGetPage(c->buf0))->common;
	int n = *(int *) arg;

	if ((meta->ro_compat_flags & SIFT_ROCOMPAT_FSM_ROOT_V2) == 0)
		sift_fsm_quarantine_upgrade(c);
	if ((meta->compat_flags & SIFT_COMPAT_FSM_STRUCT_Q) == 0)
		sift_fsm_struct_upgrade(c);
	if (sift_fsm_stats_fast(c->rel).struct_pending_blocks + n > SIFT_FSM_POOL_SPAN)
		sift_fsm_reclaim_struct_batch(c, SIFT_FSM_STRUCT_RECLAIM_MAX_PAGES);
	if (n <= SIFT_FSM_PAGE_CAP)
		sift_fsm_prepare_struct_tail(c, n);
}

bool
sift_fsm_prepare_struct_release(Relation rel, int n)
{
	uint32 holdoff = InterruptHoldoffCount;
	FsmCtx c;

	if (n == 0 || !sift_struct_epoch_attach())
		return false;
	if (struct_release_room(rel, n, true))
		return true;
	c = sift_fsm_ctx_open(rel);
	sift_fsm_ctx_try(&c, make_release_room, &n, holdoff);
	sift_fsm_ctx_close(&c);
	return true;
}

static void
append_entries(Page page, const SiftExtent *ext, int n, uint64 fence)
{
	SiftFsmPageData *p = FSMP(page);
	bool structural = p->size_class == SIFT_FSM_CLASS_STRUCT_Q;

	Assert(p->nentries + n <= SIFT_FSM_PAGE_CAP);
	for (int i = 0; i < n; i++)
	{
		SiftFsmExtent *entry = &p->ext[p->nentries++];

		*entry = (SiftFsmExtent) {.start = ext[i].start,.nblocks = ext[i].nblocks};
		if (structural)
		{
			Assert(ext[i].nblocks == 1);
			entry->retire_epoch = fence;
		}
		else
			entry->safexid = FullTransactionIdFromU64(fence);
	}
	sift_fsm_list_seal(page);
}

static void
write_batch(Relation rel, const SiftExtent *ext, int n, const BlockNumber *pages, uint16 cls, uint64 fence)
{
	int npages = sift_fsm_pages_for(n);
	uint16 flags = SIFT_FSM_PAGE_DEFERRED;
	uint32 holdoff = InterruptHoldoffCount;
	SiftXlog *x = palloc0(sizeof(*x));

	if (cls == SIFT_FSM_CLASS_STRUCT_Q)
		flags |= SIFT_FSM_PAGE_STRUCT_BATCH;
	PG_TRY();
	{
		for (int i = 0; i < npages; i++)
		{
			int take = Min(n, SIFT_FSM_PAGE_CAP);
			Page page;

			*x = sift_xlog_start(rel);
			page = sift_xlog_register(x, sift_blk_new(rel, pages[i]), GENERIC_XLOG_FULL_IMAGE);
			sift_fsm_init_list_page(page, cls, flags, i + 1 < npages ? pages[i + 1] : InvalidBlockNumber);
			append_entries(page, ext, take, fence);
			sift_xlog_done(x);
			ext += take;
			n -= take;
		}
	}
	PG_CATCH();
	{
		sift_xlog_catch_release(x, holdoff, InvalidBuffer);
		PG_RE_THROW();
	}
	PG_END_TRY();
	pfree(x);
}

static void
link_batch(Relation rel, SiftXlog *x, uint16 cls, BlockNumber *head, BlockNumber *tail, const BlockNumber *pages, int n)
{
	/* The detached pages become reachable in the record that also publishes the new manifest. */
	if (!BlockNumberIsValid(*tail))
		*head = pages[0];
	else
	{
		Page old_tail = sift_xlog_register(x, sift_fsm_lock_list_page(rel, *tail, cls), 0);

		FSMP(old_tail)->next_blk = pages[0];
		sift_fsm_list_seal(old_tail);
	}
	*tail = pages[sift_fsm_pages_for(n) - 1];
}

static void
release_struct(Relation rel, SiftXlog *x, Page root, const SiftExtent *ext, int n, const BlockNumber *pages)
{
	SiftFsmStructQueue *q = FSMSTRUCT(root);
	uint64 epoch = q->struct_epoch = sift_struct_epoch_advance(q->struct_epoch);

	if (pages == NULL)
	{
		Page tail = sift_xlog_register(x, sift_fsm_lock_list_page(rel, q->tail, SIFT_FSM_CLASS_STRUCT_Q), 0);

		append_entries(tail, ext, n, epoch);
	}
	else
	{
		write_batch(rel, ext, n, pages, SIFT_FSM_CLASS_STRUCT_Q, epoch);
		link_batch(rel, x, SIFT_FSM_CLASS_STRUCT_Q, &q->head, &q->tail, pages, n);
	}
	q->extents += n;
	q->blocks += n;
	sift_fsm_root_seal(root);
}

static void
release_quarantine_batch(Relation rel, SiftXlog *x, Page root, const SiftExtent *ext, int n, const BlockNumber *pages, FullTransactionId safexid)
{
	SiftFsmMetaPageData *m = FSMM(root);

	write_batch(rel, ext, n, pages, SIFT_FSM_CLASS_QUEUE, U64FromFullTransactionId(safexid));
	link_batch(rel, x, SIFT_FSM_CLASS_QUEUE, &m->quarantine_head, &m->quarantine_tail, pages, n);
	m->quarantine_extents += n;
	for (int i = 0; i < n; i++)
	{
		m->quarantine_blocks += ext[i].nblocks;
		if (sift_fsm_root_v2(root))
			sift_fsm_quarantine_note(FSMV2(root), safexid);
	}
	sift_fsm_root_seal(root);
}

void
sift_fsm_publish_release_in(Relation rel, SiftXlog *x, const SiftExtent *ext, int n, int nstruct, const BlockNumber *queue_pages, FullTransactionId safexid)
{
	Page root = sift_fsm_xlog_root(rel, x);

	sift_fsm_release_guard(rel, root, ext, n);
	if (nstruct == 0 && queue_pages != NULL)
		release_quarantine_batch(rel, x, root, ext, n, queue_pages, safexid);
	else
	{
		if (nstruct > 0)
			release_struct(rel, x, root, ext, nstruct, queue_pages);
		if (n > nstruct)
			sift_fsm_release_mvcc_in(rel, x, root, ext + nstruct, n - nstruct, safexid);
	}
}

static uint32
reclaim_entries(FsmCtx *c, SiftXlog *x, Page root, const SiftFsmPageData *p, uint32 limit, uint64 through)
{
	Relation rel = c->rel;
	SiftFsmExtent data[SIFT_FSM_STRUCT_RECLAIM_MAX_PAGES];
	uint32 n = 0;
	bool in_slab;

	if (through == 0 || p->nentries == 0 || p->ext[0].retire_epoch > through)
		return 0;
	in_slab = sift_fsm_slab_contains_in(rel, root, x, p->ext[0].start);
	for (; n < Min(p->nentries, limit) && n < lengthof(data) && p->ext[n].retire_epoch <= through; n++)
	{
		BlockNumber blk = p->ext[n].start;

		if (sift_fsm_slab_contains_in(rel, root, x, blk) != in_slab)
			break;
		if (in_slab)
		{
			if (!sift_fsm_slab_can_put(rel, root, x, blk))
				break;
			sift_fsm_slab_put(rel, x, root, blk);
		}
		else
			data[n] = (SiftFsmExtent) {.start = blk,.nblocks = 1};
	}
	return in_slab ? n : sift_fsm_push_class_in(c, x, root, 0, data, n);
}

static bool
prepare_replay_fence(FsmCtx *c, SiftXlog *x)
{
	Page root;

	(void) sift_xlog_register(x, c->buf0, 0);
	root = sift_fsm_xlog_root(c->rel, x);
	if (!sift_fsm_root_has_struct(root) || FSMSTRUCT(root)->blocks == 0 || SLABS(root)->nslabs <= SIFT_FSM_ROOT_SLABS)
	{
		sift_fsm_xlog_abort_own(c, x);
		return true;
	}
	if (!sift_fsm_spill_root_slab(c, x, root, SIFT_FSM_ROOT_SLABS))
	{
		sift_fsm_xlog_abort_own(c, x);
		return false;
	}
	sift_fsm_root_seal(root);
	sift_fsm_xlog_done(c, x);
	return true;
}

static bool
record_replay_fence(Page root, const SiftFsmPageData *p, XLogRecPtr root_lsn, XLogRecPtr page_lsn, XLogRecPtr replayed)
{
	uint64		first = p->ext[0].retire_epoch;
	SiftFsmStructFence *fence = FSMFENCE(root);

	if (sift_fsm_root_has_replay_fence(root) && first <= fence->epoch)
		return false;
	((PageHeader) root)->pd_upper = SIFT_PAGE_DATA_OFFSET + SIFT_FSM_STRUCT_FENCE_OFF;
	/* Only the root covers detached pages until the record linking them to the manifest is replayed. */
	if ((p->flags & SIFT_FSM_PAGE_STRUCT_BATCH) == 0 && root_lsn > replayed)
		*fence = (SiftFsmStructFence) {.epoch = p->ext[p->nentries - 1].retire_epoch,.lsn = page_lsn};
	else
		*fence = (SiftFsmStructFence) {.epoch = FSMSTRUCT(root)->struct_epoch,.lsn = root_lsn};
	return true;
}

static uint32
reclaim_head(FsmCtx *c, SiftXlog *x, uint32 limit, uint64 oldest, XLogRecPtr replayed, XLogRecPtr *root_lsn, bool drain)
{
	Relation rel = c->rel;
	Page root = sift_fsm_xlog_root(rel, x);
	SiftFsmStructQueue *q = FSMSTRUCT(root);
	BlockNumber head;
	Page page;
	SiftFsmPageData *p;
	uint64 through = oldest - 1;
	uint32 n;
	bool unlink;
	bool fenced = false;

	if (!sift_fsm_root_has_struct(root) || q->head == InvalidBlockNumber)
	{
		sift_fsm_xlog_abort_own(c, x);
		return 0;
	}
	if (XLogRecPtrIsInvalid(*root_lsn))
		*root_lsn = PageGetLSN(root);
	head = q->head;
	page = sift_xlog_register(x, sift_fsm_lock_list_page(rel, head, SIFT_FSM_CLASS_STRUCT_Q), 0);
	p = FSMP(page);
	if (p->nentries > 0 && p->ext[0].retire_epoch > through)
		sift_struct_epoch_stats.reader_blocked++;
	else if (replayed != PG_UINT64_MAX && p->nentries > 0)
	{
		const SiftFsmStructFence *fence = FSMFENCE(root);

		fenced = record_replay_fence(root, p, *root_lsn, PageGetLSN(page), replayed);
		through = fence->lsn <= replayed ? Min(through, fence->epoch) : 0;
		if (through == 0)
			sift_struct_epoch_stats.replay_blocked++;
	}
	n = reclaim_entries(c, x, root, p, limit, through);
	unlink = n < limit && n == p->nentries && (drain || q->tail != head) && sift_fsm_slab_can_put(rel, root, x, head);
	if (n == 0 && !unlink && !fenced)
	{
		sift_fsm_xlog_abort_own(c, x);
		return 0;
	}
	if (unlink)
	{
		q->head = p->next_blk;
		if (q->head == InvalidBlockNumber)
			q->tail = InvalidBlockNumber;
		sift_fsm_slab_put(rel, x, root, head);
	}
	if (n > 0)
		sift_fsm_struct_reuse_log(rel, p->ext, n);
	p->nentries -= n;
	memmove(p->ext, p->ext + n, p->nentries * sizeof(SiftFsmExtent));
	memset(p->ext + p->nentries, 0, n * sizeof(SiftFsmExtent));
	q->blocks -= n;
	q->extents -= n;
	sift_fsm_list_seal(page);
	sift_fsm_root_seal(root);
	sift_fsm_xlog_done(c, x);
	return n + unlink;
}

uint64
sift_fsm_reclaim_struct_batch(FsmCtx *c, uint32 max_pages)
{
	Relation rel = c->rel;
	uint64 freed = 0;
	uint64 floor;
	XLogRecPtr replayed;
	XLogRecPtr root_lsn = InvalidXLogRecPtr;
	SiftXlog *x;
	uint32 holdoff;

	floor = sift_struct_epoch_floor(rel);
	if (floor == 0)
		return 0;
	/* A file created here is invisible to a standby, so its retired pages need not wait for replay. */
	replayed = RelationNeedsWAL(rel) && rel->rd_createSubid == InvalidSubTransactionId &&
		rel->rd_newRelfilelocatorSubid == InvalidSubTransactionId ? sift_standby_replay_floor() : PG_UINT64_MAX;
	holdoff = InterruptHoldoffCount;
	x = palloc0(sizeof(*x));
	PG_TRY();
	{
		if (replayed != PG_UINT64_MAX && SIFT_FSM_ROOT_SLABS < SIFT_FSM_ROOT_SLABS_V3)
		{
			*x = sift_xlog_start(rel);
			if (!prepare_replay_fence(c, x))
			{
				sift_fsm_claim_slab(c);
				*x = sift_xlog_start(rel);
				SIFT_INVARIANT(prepare_replay_fence(c, x), "claiming a slab makes room for the structural replay fence");
			}
		}
		while (freed < max_pages)
		{
			uint32 n;

			*x = sift_xlog_start(rel);
			n = reclaim_head(c, x, (uint32) (max_pages - freed), floor, replayed, &root_lsn, max_pages == PG_UINT32_MAX);
			if (n == 0)
				break;
			freed += n;
		}
	}
	PG_CATCH();
	{
		sift_fsm_xlog_catch(c, x, holdoff);
		PG_RE_THROW();
	}
	PG_END_TRY();
	pfree(x);
	return freed;
}
