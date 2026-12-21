#include "core/host.h"
#include "core/bounds.h"

#include "miscadmin.h"

#include "col/f2/meta.h"
#include "core/f2/fsm/int.h"
#include "core/f2/fsm/retire.h"
#include "core/f2/fsm/struct_xlog.h"
#include "core/horizon.h"
#include "core/shm/struct_epoch.h"

/* Gate quarantine reclaim on the quarantine page's own LSN when known, else block 0. */
bool
sift_fsm_payload_replayed(Relation rel, Page meta, XLogRecPtr qpage_lsn)
{
	XLogRecPtr	lsn = XLogRecPtrIsInvalid(qpage_lsn) ? PageGetLSN(meta) : qpage_lsn;

	return !(SIFT_COL_META(meta)->common.compat_flags & SIFT_COMPAT_PACK_OWNERS) ||
		!RelationNeedsWAL(rel) || rel->rd_createSubid != InvalidSubTransactionId ||
		rel->rd_newRelfilelocatorSubid != InvalidSubTransactionId || lsn <= sift_standby_replay_floor();
}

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
	int n = *(int *) arg;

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
	uint32 head = sift_fsm_struct_head(p);

	Assert(p->nentries + n <= SIFT_FSM_PAGE_CAP);
	if (structural && head > 0 &&
		(head + p->nentries + n > SIFT_FSM_PAGE_CAP || !sift_f24_ext_write_allowed() ||
		 sift_format_version < SIFT_F2_FMT_2_4))
	{
		if (p->nentries > 0)
		{
			char	   *base = (char *) p + offsetof(SiftFsmPageData, ext);

			memmove(base, base + head * sizeof(SiftFsmExtent), p->nentries * sizeof(SiftFsmExtent));
		}
		p->pad = 0;
		head = 0;
	}
	for (int i = 0; i < n; i++)
	{
		SiftFsmExtent *entry = &p->ext[head + p->nentries++];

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

void
sift_fsm_stage_batch(Relation rel, SiftReleaseBatch *b, BlockNumber blk)
{
	sift_phase_visit(sift_resource_id(core_manifest_retire, fsm_stage_batch_visits, count));
	uint16		flags = SIFT_FSM_PAGE_DEFERRED;
	uint32		holdoff = InterruptHoldoffCount;
	SiftXlog   *x = palloc0(sizeof(*x));

	if (b->cls == SIFT_FSM_CLASS_STRUCT_Q)
		flags |= SIFT_FSM_PAGE_STRUCT_BATCH;
	Buffer		root = sift_fsm_share_root(rel);

	PG_TRY();
	{
		sift_fsm_release_guard(rel, BufferGetPage(root), b->ext, b->used);
	}
	PG_FINALLY();
	{
		sift_xlog_catch_release(x, holdoff, root);
	}
	PG_END_TRY();
	PG_TRY();
	{
		Page		page;

		*x = sift_xlog_start(rel);
		page = sift_xlog_register(x, sift_blk_new(rel, blk), GENERIC_XLOG_FULL_IMAGE);
		sift_fsm_init_list_page(page, b->cls, flags, b->head);
		append_entries(page, b->ext, b->used, 0);
		sift_xlog_done(x);
		if (b->head == InvalidBlockNumber)
			b->tail = blk;
		b->head = blk;
		b->used = 0;
	}
	PG_CATCH();
	{
		sift_xlog_catch_release(x, holdoff, InvalidBuffer);
		PG_RE_THROW();
	}
	PG_END_TRY();
	pfree(x);
}

/* Detached batches acquire their reader fence under the same block 0 lock as the root switch. */
static void
fence_batch(Relation rel, const SiftReleaseBatch *b, uint64 fence, BlockNumber *head, BlockNumber *tail)
{
	sift_phase_visit(sift_resource_id(core_manifest_retire, fence_batch_visits, count));
	uint32		holdoff = InterruptHoldoffCount;
	SiftXlog   *x = palloc0(sizeof(*x));

	PG_TRY();
	{
		BlockNumber blk = b->head;
		FsmQueueForest forest;

		if (b->cls == SIFT_FSM_CLASS_QUEUE)
			sift_fsm_queue_load(rel, *head, &forest);
		for (int left = b->count; left > 0;)
		{
			Page		page;
			SiftFsmPageData *p;

			*x = sift_xlog_start(rel);
			page = sift_xlog_register(x, sift_fsm_lock_list_page(rel, blk, b->cls), 0);
			p = FSMP(page);
			if (p->nentries == 0 || p->nentries > left)
				SIFT_CORRUPT(rel, "Invalid detached release page at block %u.", blk);
			for (uint32 i = 0; i < p->nentries; i++)
				p->ext[sift_fsm_struct_head(p) + i].retire_epoch = fence;
			left -= p->nentries;
			if ((left == 0) != (blk == b->tail && p->next_blk == InvalidBlockNumber))
				SIFT_CORRUPT(rel, "Invalid detached release tail at block %u.", blk);
			if (b->cls == SIFT_FSM_CLASS_QUEUE)
			{
				BlockNumber next = p->next_blk;

				p->next_blk = *head;
				sift_fsm_queue_push(&forest, blk, p);
				if (!BlockNumberIsValid(*head))
					*tail = blk;
				*head = blk;
				blk = next;
			}
			else
				blk = p->next_blk;
			sift_fsm_list_seal(page);
			sift_xlog_done(x);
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
link_batch(Relation rel, SiftXlog *x, BlockNumber *head, BlockNumber *tail, const SiftReleaseBatch *b, uint64 fence)
{
	fence_batch(rel, b, fence, head, tail);
	if (b->cls == SIFT_FSM_CLASS_QUEUE)
		return;
	if (!BlockNumberIsValid(*tail))
		*head = b->head;
	else
	{
		Page		old = sift_xlog_register(x, sift_fsm_lock_list_page(rel, *tail, b->cls), 0);

		FSMP(old)->next_blk = b->head;
		sift_fsm_list_seal(old);
	}
	*tail = b->tail;
}

void
sift_fsm_attach_batches(Relation rel, SiftXlog *x, const SiftRetire *release, FullTransactionId safexid)
{
	sift_phase_visit(sift_resource_id(core_manifest_retire, fsm_attach_batches_visits, count));
	Page		root = sift_fsm_xlog_root(rel, x);
	const SiftReleaseBatch *s = &release->structural, *p = &release->payload;

	if (s->used + p->used)
		sift_fsm_release_guard(rel, root, release->ext, s->used + p->used);
	if (s->count)
	{
		SiftFsmStructQueue *q = FSMSTRUCT(root);
		uint64		epoch = q->struct_epoch = sift_struct_epoch_advance(q->struct_epoch);

		if (s->used)
		{
			Page		tail = sift_xlog_register(x, sift_fsm_lock_list_page(rel, q->tail, s->cls), 0);

			append_entries(tail, s->ext, s->used, epoch);
		}
		else
			link_batch(rel, x, &q->head, &q->tail, s, epoch);
		q->extents += s->count;
		q->blocks += s->blocks;
	}
	if (p->used)
		sift_fsm_release_mvcc_in(rel, x, root, p->ext, p->used, safexid);
	else if (p->count)
	{
		SiftFsmMetaPageData *m = FSMM(root);

		link_batch(rel, x, &m->quarantine_head, &m->quarantine_tail, p, U64FromFullTransactionId(safexid));
		m->quarantine_extents += p->count;
		m->quarantine_blocks += p->blocks;
		if (sift_fsm_root_v2(root))
			for (int i = 0; i < p->count; i++)
				sift_fsm_quarantine_note(FSMV2(root), safexid);
	}
	sift_fsm_root_seal(root);
}

static uint32
reclaim_entries(FsmCtx *c, SiftXlog *x, Page root, const SiftFsmPageData *p, uint32 limit, uint64 through)
{
	Relation rel = c->rel;
	SiftFsmExtent data[SIFT_FSM_STRUCT_RECLAIM_MAX_PAGES];
	const SiftFsmExtent *live = p->ext + sift_fsm_struct_head(p);
	uint32 n = 0;
	bool in_slab;

	if (through == 0 || p->nentries == 0 || live[0].retire_epoch > through)
		return 0;
	in_slab = sift_fsm_slab_contains_in(rel, root, x, live[0].start);
	for (; n < Min(p->nentries, limit) && n < lengthof(data) && live[n].retire_epoch <= through; n++)
	{
		BlockNumber blk = live[n].start;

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
prepare_replay_fence(FsmCtx *c, SiftXlog *x, bool set_head_cap)
{
	Page		root;

	if (set_head_cap)
	{
		Assert(!c->shared && (x->n == 0 || x->buf[0] == c->buf0));
		Page		p0 = sift_xlog_register(x, c->buf0, 0);
		SiftColMetaPageData *m = SIFT_COL_META(p0);

		if (m->common.format_minor < SIFT_F2_FMT_2_4)
			m->common.format_minor = SIFT_F2_FMT_2_4;
		m->common.compat_flags |= SIFT_F24_FSM_STRUCT_HEAD;
		sift_meta_seal(p0, m->common.struct_size);
		sift_fsm_xlog_done(c, x);
		sift_meta_memo_inval(c->rel);
		return true;
	}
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
	const SiftFsmExtent *live = p->ext + sift_fsm_struct_head(p);
	uint64		first = live[0].retire_epoch;
	SiftFsmStructFence *fence = FSMFENCE(root);

	if (sift_fsm_root_has_replay_fence(root) && first <= fence->epoch)
		return false;
	((PageHeader) root)->pd_upper = SIFT_PAGE_DATA_OFFSET + SIFT_FSM_STRUCT_FENCE_OFF;
	/* Only the root covers detached pages until the record linking them to the manifest is replayed. */
	if ((p->flags & SIFT_FSM_PAGE_STRUCT_BATCH) == 0 && root_lsn > replayed)
		*fence = (SiftFsmStructFence) {.epoch = live[p->nentries - 1].retire_epoch,.lsn = page_lsn};
	else
		*fence = (SiftFsmStructFence) {.epoch = FSMSTRUCT(root)->struct_epoch,.lsn = root_lsn};
	return true;
}

static uint32
reclaim_head(FsmCtx *c, SiftXlog *x, uint32 limit, uint64 oldest, XLogRecPtr replayed, XLogRecPtr *root_lsn, bool drain, bool *need_cap)
{
	Relation rel = c->rel;
	Page root = sift_fsm_xlog_root(rel, x);
	SiftFsmStructQueue *q = FSMSTRUCT(root);
	const SiftMetaCommon *meta = &SIFT_COL_META(BufferGetPage(c->buf0))->common;
	const bool f24_head_ok = sift_f24_ext_write_allowed() &&
		sift_format_version >= SIFT_F2_FMT_2_4 &&
		meta->format_minor >= SIFT_F2_FMT_2_4;
	const bool allow_head = f24_head_ok && (meta->compat_flags & SIFT_F24_FSM_STRUCT_HEAD) != 0;
	BlockNumber head;
	Page page;
	SiftFsmPageData *p;
	uint64 through = oldest - 1;
	uint32 n;
	uint32 old_head;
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
	if (p->nentries > 0 && p->ext[sift_fsm_struct_head(p)].retire_epoch > through)
		sift_struct_epoch_stats.reader_blocked++;
	else if (replayed != PG_UINT64_MAX && p->nentries > 0)
	{
		const SiftFsmStructFence *fence = FSMFENCE(root);

		fenced = record_replay_fence(root, p, *root_lsn, PageGetLSN(page), replayed);
		through = fence->lsn <= replayed ? Min(through, fence->epoch) : 0;
		if (through == 0)
			sift_struct_epoch_stats.replay_blocked++;
	}
	if (!allow_head && f24_head_ok && !fenced && p->nentries > 1 && through > 0 &&
		p->ext[sift_fsm_struct_head(p)].retire_epoch <= through &&
		(limit < p->nentries || p->nentries > SIFT_FSM_STRUCT_RECLAIM_MAX_PAGES ||
		 p->ext[sift_fsm_struct_head(p) + p->nentries - 1].retire_epoch > through))
	{
		sift_fsm_xlog_abort_own(c, x);
		*need_cap = true;
		return 0;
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
	old_head = sift_fsm_struct_head(p);
	if (n > 0)
		sift_fsm_struct_reuse_log(rel, p->ext + old_head, n);
	p->nentries -= n;
	if (p->nentries == 0)
		p->pad = 0;
	else if (allow_head)
		p->pad += n;
	else if (old_head > 0 || n > 0)
	{
		char	   *base = (char *) p + offsetof(SiftFsmPageData, ext);

		memmove(base, base + (old_head + n) * sizeof(SiftFsmExtent), p->nentries * sizeof(SiftFsmExtent));
		p->pad = 0;
	}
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
			if (!prepare_replay_fence(c, x, false))
			{
				sift_fsm_ctx_exclusive(c);
				sift_fsm_claim_slab(c);
				*x = sift_xlog_start(rel);
				SIFT_INVARIANT(prepare_replay_fence(c, x, false), "claiming a slab makes room for the structural replay fence");
			}
		}
		while (freed < max_pages)
		{
			bool		need_cap = false;
			uint32		n;

			*x = sift_xlog_start(rel);
			n = reclaim_head(c, x, (uint32) (max_pages - freed), floor, replayed, &root_lsn,
							 max_pages == PG_UINT32_MAX, &need_cap);
			if (need_cap)
			{
				sift_fsm_ctx_exclusive(c);
				*x = sift_xlog_start(rel);
				(void) prepare_replay_fence(c, x, true);
				continue;
			}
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
