#include "core/host.h"
#include "core/bounds.h"

#include "utils/timestamp.h"

#include "col/f2/meta.h"
#include "core/damage.h"
#include "core/f2/fsm/int.h"
#include "core/page_io.h"

void
sift_fsm_ext_sort(ExtVec *v)
{
	if (v->n > 1)
		qsort(v->v, v->n, sizeof(SiftFsmExtent), sift_fsm_ext_cmp);
}

bool
sift_fsm_list_page_ok(Page page, uint16 size_class)
{
	const SiftFsmPageData *p = FSMP(page);
	uint32		head = sift_fsm_struct_head(p);

	return p->magic == SIFT_FSM_MAGIC && p->size_class == size_class && sift_page_sum_ok(page) &&
		head <= SIFT_FSM_PAGE_CAP && p->nentries <= SIFT_FSM_PAGE_CAP - head &&
		(p->nentries > 0 || head == 0) &&
		SiftPageGetUsed(page) == sift_fsm_list_bytes(p) &&
		(!(p->flags & SIFT_FSM_PAGE_DIRECTORY) ||
		 (size_class == SIFT_FSM_CLASS_QUEUE && p->nentries <= SIFT_FSM_QUEUE_CAP && FSMQ(p)->rank < 32 &&
		  (!p->nentries || ((p->pad & 0xffff) < p->nentries && (p->pad >> 16) > 0 &&
		   FullTransactionIdEquals(FSMQ(p)->min_safexid, p->ext[p->pad & 0xffff].safexid))))) &&
		(p->nentries > 0 || size_class >= SIFT_FSM_CLASS_QUEUE);
}

static int
descending_extent(const void *a, const void *b)
{
	return sift_fsm_ext_cmp(b, a);
}

int
sift_fsm_push_class_in(FsmCtx *c, SiftXlog *x, Page root, int cls, const SiftFsmExtent *ext, int n)
{
	SiftFsmMetaPageData *m = FSMM(root);
	BlockNumber head = m->class_head[cls];
	Page		page = NULL;
	int			room = 0;
	int			take;

	if (head != InvalidBlockNumber)
	{
		for (int i = 0; i < x->n; i++)
			if (BufferGetBlockNumber(x->buf[i]) == head)
				page = x->page[i];
		if (page == NULL)
		{
			Buffer		hbuf = sift_fsm_lock_list_page(c->rel, head, cls);

			if (FSMP(BufferGetPage(hbuf))->nentries < SIFT_FSM_PAGE_CAP)
				page = sift_xlog_register(x, hbuf, 0);
			else
				UnlockReleaseBuffer(hbuf);
		}
		if (page != NULL)
			room = SIFT_FSM_PAGE_CAP - FSMP(page)->nentries;
		if (room == 0)
			page = NULL;
	}
	if (page == NULL)
	{
		BlockNumber blk;

		if (x->n == MAX_GENERIC_XLOG_PAGES - 1 && SLABS(root)->chain != 0)
			return 0;
		blk = sift_fsm_slab_take(c->rel, x, root);
		if (blk == InvalidBlockNumber)
			return 0;
		page = sift_xlog_register(x, sift_blk_new(c->rel, blk), GENERIC_XLOG_FULL_IMAGE);
		sift_fsm_init_list_page(page, cls, 0, head);
		m->class_head[cls] = blk;
		room = SIFT_FSM_PAGE_CAP;
	}
	take = Min(room, n);
	if (take == 1 && FSMP(page)->nentries > 0)
	{
		uint32		at = 0;

		while (at < FSMP(page)->nentries && FSMP(page)->ext[at].start > ext->start)
			at++;
		memmove(&FSMP(page)->ext[at + 1], &FSMP(page)->ext[at], (FSMP(page)->nentries - at) * sizeof(SiftFsmExtent));
		FSMP(page)->ext[at] = *ext;
	}
	else
	{
		memcpy(&FSMP(page)->ext[FSMP(page)->nentries], ext, take * sizeof(SiftFsmExtent));
		if (take > 1)
			qsort(FSMP(page)->ext, FSMP(page)->nentries + take, sizeof(SiftFsmExtent), descending_extent);
	}
	FSMP(page)->nentries += take;
	m->class_free_extents[cls] += take;
	sift_fsm_list_seal(page);
	return take;
}

pg_noinline bool
sift_fsm_pop_class_try(FsmCtx *c, SiftXlog *x, int cls, SiftFsmExtent *e, uint32 holdoff)
{
	bool		ok = false;

	PG_TRY();
	{
		Page		root;
		BlockNumber emptied;

		*x = sift_xlog_start(c->rel);
		root = sift_xlog_register(x, sift_fsm_lock_root(c->rel), 0);
		if (!sift_fsm_pop_class_in(c, x, root, cls, e, &emptied))
			sift_fsm_xlog_abort_own(c, x);
		else
		{
			if (emptied != InvalidBlockNumber)
				sift_fsm_slab_put(c->rel, x, root, emptied);
			sift_fsm_root_seal(root);
			sift_fsm_xlog_done(c, x);
			ok = true;
		}
	}
	PG_CATCH();
	{
		sift_fsm_xlog_catch(c, x, holdoff);
		PG_RE_THROW();
	}
	PG_END_TRY();
	return ok;
}

pg_noinline uint32
sift_fsm_push_free_run_step(FsmCtx *c, SiftXlog *x, BlockNumber start, uint32 n, uint32 holdoff)
{
	uint32		before = n;

	PG_TRY();
	{
		Page		root;

		*x = sift_xlog_start(c->rel);
		root = sift_xlog_register(x, sift_fsm_lock_root(c->rel), 0);
		while (n > 0 && x->n < MAX_GENERIC_XLOG_PAGES)
		{
			int			cls = sift_fsm_class_floor(n);
			SiftFsmExtent extent = {.start = start,.nblocks = SIFT_FSM_CLASS_BLOCKS(cls)};

			if (sift_fsm_push_class_in(c, x, root, cls, &extent, 1) == 0)
				break;
			start += extent.nblocks;
			n -= extent.nblocks;
		}
		if (n == before)
			sift_fsm_xlog_abort_own(c, x);
		else
		{
			sift_fsm_root_seal(root);
			sift_fsm_xlog_done(c, x);
		}
	}
	PG_CATCH();
	{
		sift_fsm_xlog_catch(c, x, holdoff);
		PG_RE_THROW();
	}
	PG_END_TRY();
	return before - n;
}

pg_noinline void
sift_fsm_prepare_release_try(FsmCtx *c, uint32 holdoff)
{
	PG_TRY();
	{
		sift_fsm_queue_new_head(c);
	}
	PG_CATCH();
	{
		sift_fsm_ctx_catch(c, holdoff);
		PG_RE_THROW();
	}
	PG_END_TRY();
}

pg_noinline void
sift_fsm_repack_write_try(FsmCtx *c, SiftXlog *x, const ExtVec *idle, SiftFsmExtent home,
						  const BlockNumber *take_root, int ntake_root, SiftSpool *put_root,
						  const BlockNumber *heads, const FsmOutput *byclass, const bool *keep, bool meta_only,
						  BlockNumber qhead, BlockNumber qtail, const FsmPending *pending, BlockNumber *new_hw, BlockNumber cut, uint32 holdoff)
{
	sift_phase_visit(sift_resource_id(core_fsm_reclaim, fsm_repack_write_try_visits, count));
	PG_TRY();
	{
		Relation	rel = c->rel;
		Page		wroot;
		SiftFsmSlabDir dir;
		SiftFsmMetaPageData *m;

		*x = sift_xlog_start(rel);
		if (new_hw != NULL && cut != InvalidBlockNumber)
			(void) sift_xlog_register(x, c->buf0, 0);
		wroot = sift_xlog_register(x, sift_fsm_lock_root(rel), 0);
		sift_fsm_slabs_drop(wroot, idle);
		if (home.nblocks > 0)
			sift_fsm_slab_add(wroot, home.start, home.nblocks);
		dir = sift_fsm_dir_read(rel, wroot, x);
		for (int i = 0; i < ntake_root; i++)
			sift_fsm_dir_claim(&dir, take_root[i]);
		sift_spool_rewind(put_root);
		for (uint64 off = 0; off < sift_spool_len(put_root); off += sizeof(SiftExtent))
		{
			SiftExtent	e;

			sift_spool_read(put_root, &e, sizeof(e));
			for (uint32 b = 0; b < e.nblocks; b++)
				sift_fsm_dir_put(&dir, e.start + b);
		}
		sift_fsm_dir_free(&dir);
		m = FSMM(wroot);
		for (int k = 0; k < SIFT_FSM_NCLASSES && !meta_only; k++)
			if (!keep[k])
			{
				m->class_head[k] = heads[k];
				sift_fsm_window_forget(wroot, k);
				m->class_free_extents[k] = (uint32) byclass[k].n;
			}
		m->quarantine_head = qhead;
		m->quarantine_tail = qtail;
		m->quarantine_extents = (uint32) pending->n;
		m->quarantine_blocks = pending->blocks;
		if (sift_fsm_root_v2(wroot))
		{
			FSMV2(wroot)->quarantine_min_safexid = pending->summary.quarantine_min_safexid;
			FSMV2(wroot)->quarantine_min_count = pending->summary.quarantine_min_count;
		}
		sift_fsm_root_seal(wroot);
		if (new_hw != NULL && cut != InvalidBlockNumber)
			sift_fsm_set_high_water(c, x, cut);
		sift_fsm_xlog_done(c, x);
	}
	PG_CATCH();
	{
		sift_fsm_xlog_catch(c, x, holdoff);
		PG_RE_THROW();
	}
	PG_END_TRY();
}

pg_noinline void
sift_fsm_repack_lists_newlog_try(Relation rel, SiftNewPageLog *lists,
								 const FsmOutput *byclass, const bool *keep, bool meta_only,
								 const FsmPending *pending, const BlockNumber *taken,
								 BlockNumber *heads, BlockNumber *qhead, BlockNumber *qtail,
								 uint32 holdoff)
{
	sift_phase_visit(sift_resource_id(core_fsm_reclaim, fsm_repack_lists_newlog_try_visits, count));
	PG_TRY();
	{
		int			ntaken = 0;
		*qhead = *qtail = InvalidBlockNumber;
		for (int k = 0; k <= SIFT_FSM_CLASS_QUEUE; k++)
		{
			bool		queue = k == SIFT_FSM_CLASS_QUEUE;
			Size		n = queue ? pending->n : byclass[k].n;
			SiftSpool  *stream = queue ? pending->stream : byclass[k].stream;
			int			npages = queue ? sift_fsm_queue_pages_for(n) : sift_fsm_pages_for(n);
			FsmQueueForest forest = {0};

			if (!queue && (meta_only || keep[k]))
				continue;
			if (!queue)
				heads[k] = npages ? taken[ntaken + npages - 1] : InvalidBlockNumber;
			else if (npages)
			{
				*qhead = taken[ntaken];
				*qtail = taken[ntaken + npages - 1];
			}
			sift_spool_rewind(stream);
			for (int p = npages - 1; p >= 0; p--)
			{
				int			cnt = Min(n, (queue ? SIFT_FSM_QUEUE_CAP : SIFT_FSM_PAGE_CAP));
				const int slot = ntaken + p;
				BlockNumber next = p ? taken[slot - 1] : InvalidBlockNumber;
				PGAlignedBlock data;
				Page		pg;

				sift_spool_read(stream, data.data, cnt * (queue ? sizeof(SiftFsmExtent) : sizeof(BlockNumber)));
				pg = sift_newlog_page(lists, taken[slot]);
				if (queue)
					next = forest.n ? forest.trees[forest.n - 1].blk : InvalidBlockNumber;
				sift_fsm_init_list_page(pg, k, queue ? SIFT_FSM_PAGE_DEFERRED : 0, next);
				if (queue)
					memcpy(FSMP(pg)->ext, data.data, cnt * sizeof(SiftFsmExtent));
				else
					for (int j = 0; j < cnt; j++)
						FSMP(pg)->ext[cnt - j - 1] = (SiftFsmExtent) {
							.start = ((BlockNumber *) data.data)[j], .nblocks = SIFT_FSM_CLASS_BLOCKS(k)};
				FSMP(pg)->nentries = cnt;
				if (queue)
					sift_fsm_queue_push(&forest, taken[ntaken + p], FSMP(pg));
				sift_fsm_list_seal(pg);
				n -= cnt;
			}
			ntaken += npages;
		}
		sift_newlog_end(lists);
	}
	PG_CATCH();
	{
		sift_xlog_catch_release(&lists->x, holdoff, InvalidBuffer);
		PG_RE_THROW();
	}
	PG_END_TRY();
}

pg_noinline void
sift_fsm_ctx_try(FsmCtx *c, void (*fn)(FsmCtx *, void *), void *arg, uint32 holdoff)
{
	PG_TRY();
	{
		fn(c, arg);
	}
	PG_CATCH();
	{
		sift_fsm_ctx_catch(c, holdoff);
		PG_RE_THROW();
	}
	PG_END_TRY();
}

pg_noinline void
sift_fsm_extend_high_water_try(FsmCtx *c, SiftXlog *x, BlockNumber start, uint32 n, uint32 holdoff)
{
	PG_TRY();
	{
		*x = sift_xlog_start(c->rel);
		sift_fsm_set_high_water(c, x, start + n);
		sift_xlog_finish(x);
	}
	PG_CATCH();
	{
		sift_fsm_xlog_catch(c, x, holdoff);
		PG_RE_THROW();
	}
	PG_END_TRY();
}

pg_noinline void
sift_fsm_note_shrink_try(Relation rel, Buffer buf, SiftXlog *x, uint16 blocked, bool cut, uint32 holdoff)
{
	PG_TRY();
	{
		Page		p0;
		SiftColMetaPageData *m;

		*x = sift_xlog_start(rel);
		p0 = sift_xlog_register(x, buf, 0);
		m = SIFT_COL_META(p0);
		m->shrink_blocked = blocked;
		if (cut)
			m->last_shrink_at = GetCurrentTimestamp();
		sift_meta_seal(p0, m->common.struct_size);
		sift_xlog_done(x);
	}
	PG_CATCH();
	{
		sift_xlog_catch_release(x, holdoff, x->n == 0 ? buf : InvalidBuffer);
		PG_RE_THROW();
	}
	PG_END_TRY();
}

/* Every entry of the list that starts at head, with the blocks of its pages; the pages are checked as they are read */
BlockNumber
sift_fsm_walk_list(Relation rel, BlockNumber head, uint16 size_class, ExtVec *out, ExtVec *pages)
{
	BlockNumber left = RelationGetNumberOfBlocks(rel), tail = InvalidBlockNumber;

	for (BlockNumber blk = head; blk != InvalidBlockNumber;)
	{
		Buffer		buf;
		Page		page;

		CHECK_FOR_INTERRUPTS();
		if (left-- == 0)
			SIFT_CORRUPT(rel, "An allocator list loops.");
		buf = sift_fsm_share_list_page(rel, blk, size_class);
		page = BufferGetPage(buf);
		{
			const SiftFsmPageData *p = FSMP(page);
			uint32		off = sift_fsm_struct_head(p);

			for (uint32 i = 0; i < p->nentries; i++)
				sift_fsm_extvec_add(out, p->ext[off + i].start, p->ext[off + i].nblocks, p->ext[off + i].safexid);
		}
		sift_fsm_extvec_add(pages, blk, 1, InvalidFullTransactionId);
		tail = blk;
		blk = FSMP(page)->next_blk;
		UnlockReleaseBuffer(buf);
	}
	return tail;
}
