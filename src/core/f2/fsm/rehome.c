/*
 * core/f2/fsm/rehome.c - the way down of the metadata that holds the end of the file (core/f2/fsm/fsm.h): a slab claimed at the end of the file while the blocks below were still held by what a
 * compaction was replacing keeps whatever page was written to it last, and the pages of the slabs below, which a commit fills first, are free again by the time the compaction is over. The
 * pages in use of the slabs at the end are taken down into the free pages below them (the manifest and the part headers by a commit, the lists of the allocator here), after the slabs below
 * are given room for them out of the free extents under them; the slabs that are left with no page in use go with the next cut of the file (sift_fsm_slabs_idle).
 */
#include "core/host.h"

#include "core/f2/fsm/int.h"
#include "core/page_io.h"

static pg_noinline void
adopt_below_try(FsmCtx *c, const SiftExtent *ext, int n, uint32 holdoff)
{
	PG_TRY();
	{
		sift_fsm_adopt_slabs(c, ext, n);
	}
	PG_CATCH();
	{
		sift_fsm_ctx_catch(c, holdoff);
		PG_RE_THROW();
	}
	PG_END_TRY();
}

static void
adopt_below(Relation rel, const SiftExtent *ext, int n)
{
	uint32		holdoff = InterruptHoldoffCount;
	FsmCtx		c = sift_fsm_ctx_open(rel);

	adopt_below_try(&c, ext, n, holdoff);
	sift_fsm_ctx_close(&c);
}

static Relation moving_meta;

Relation
sift_fsm_meta_move_set(Relation rel)
{
	Relation	prev = moving_meta;

	moving_meta = rel;
	return prev;
}

bool
sift_fsm_meta_move_active(Relation rel)
{
	return rel == moving_meta;
}

bool
sift_fsm_move_meta_below(Relation rel, BlockNumber cut, uint32 pages)
{
	const bool	exclusive = sift_fsm_meta_move_active(rel);
	uint32		lack = sift_fsm_meta_move_short_below(rel, cut, pages, exclusive);
	uint32		want;
	SiftExtent	ext[16];
	int			n;

	if (lack == 0)
		return true;
	if (lack > SIFT_FSM_META_SLAB)
		return false;
	/* Prefer a single slab of at least SIFT_FSM_SLAB_FIRST so tail repack keeps headroom without claiming a larger slab. */
	want = Min(pg_nextpower2_32(Max(lack, SIFT_FSM_SLAB_FIRST)), SIFT_FSM_META_SLAB);
	n = sift_fsm_alloc_below(rel, want, cut, true, ext, 1);
	if (n == 0)
		n = sift_fsm_alloc_below(rel, lack, cut, true, ext, (int) Min(lack, (uint32) lengthof(ext)));
	if (n == 0)
		return false;
	adopt_below(rel, ext, n);
	return sift_fsm_meta_move_short_below(rel, cut, pages, exclusive) == 0;
}

bool
sift_fsm_slab_room_below(Relation rel, BlockNumber from)
{
	uint32		needed = sift_fsm_meta_short_below(rel, from, false);
	uint32		target = needed ? needed : sift_fsm_meta_short_below(rel, from, true);
	SiftExtent	ext;
	int			n = 0;

	/* Keep temporary copy-on-write space out of the permanent slab size. */
	for (uint32 want = Min(TYPEALIGN(SIFT_FSM_SLAB_FIRST, target), SIFT_FSM_META_SLAB); want > 0 && n == 0; want /= 2)
		n = sift_fsm_alloc_below(rel, want, from, true, &ext, 1);
	if (n > 0)
		adopt_below(rel, &ext, n);
	return sift_fsm_meta_short_below(rel, from, false) == 0;
}

static BlockNumber
head_of(Relation rel, int cls)
{
	Buffer		rootbuf = sift_fsm_lock_root(rel);
	Page root = BufferGetPage(rootbuf);
	SiftFsmMetaPageData *m = FSMM(root);
	BlockNumber head;

	if (cls == SIFT_FSM_CLASS_STRUCT_Q)
		head = sift_fsm_root_has_struct(root) ? FSMSTRUCT(root)->head : InvalidBlockNumber;
	else
		head = cls == SIFT_FSM_CLASS_QUEUE ? m->quarantine_head : m->class_head[cls];

	UnlockReleaseBuffer(rootbuf);
	return head;
}

static BlockNumber
next_of(Relation rel, int cls, BlockNumber blk)
{
	Buffer		buf = sift_fsm_lock_list_page(rel, blk, cls);
	BlockNumber next = FSMP(BufferGetPage(buf))->next_blk;

	UnlockReleaseBuffer(buf);
	return next;
}

/*
 * The page at blk, which follows prev in the list of cls, copied to the lowest free page of the slabs and the link to it changed in the same record, when that page is lower than blk: where the page is
 * after the call. The old block goes back to its slab in that record when the page of its slab fits, else in a record after it.
 */
static pg_noinline BlockNumber
rehome_page_try(FsmCtx *c, SiftXlog *x, int cls, BlockNumber prev, BlockNumber blk, uint32 holdoff)
{
	Buffer volatile old = InvalidBuffer;
	BlockNumber res = blk;
	bool		freed = false;

	PG_TRY();
	{
		Page		root,
					page;
		SiftFsmMetaPageData *m;
		SiftFsmSlabDir d;
		BlockNumber to;

		*x = sift_xlog_start(c->rel);
		root = sift_xlog_register(x, sift_fsm_lock_root(c->rel), 0);
		m = FSMM(root);
		d = sift_fsm_dir_read(c->rel, root, x);
		d.lowest_partial = -1;
		to = sift_fsm_dir_take(&d);
		if (to == InvalidBlockNumber || to >= blk)
		{
			sift_fsm_dir_free(&d);
			sift_fsm_xlog_abort_own(c, x);
		}
		else
		{
			old = sift_fsm_lock_list_page(c->rel, blk, cls);
			/* Multi-page quarantine directories store dir.after/dir.right/repair_tree block numbers on sibling pages. */
			if (cls == SIFT_FSM_CLASS_QUEUE &&
				(FSMP(BufferGetPage(old))->flags & SIFT_FSM_PAGE_DIRECTORY) &&
				(m->quarantine_head != blk || m->quarantine_tail != blk))
			{
				UnlockReleaseBuffer(old);
				old = InvalidBuffer;
				sift_fsm_dir_free(&d);
				sift_fsm_xlog_abort_own(c, x);
			}
			else
			{
				page = sift_xlog_register(x, sift_blk_new(c->rel, to), GENERIC_XLOG_FULL_IMAGE);
				memcpy(page, BufferGetPage(old), BLCKSZ);
				UnlockReleaseBuffer(old);
				old = InvalidBuffer;
				sift_fsm_list_seal(page);
				if (prev != InvalidBlockNumber)
				{
					Page		before = sift_xlog_register(x, sift_fsm_lock_list_page(c->rel, prev, cls), 0);

					FSMP(before)->next_blk = to;
					sift_fsm_list_seal(before);
				}
				else if (cls == SIFT_FSM_CLASS_STRUCT_Q)
					FSMSTRUCT(root)->head = to;
				else if (cls == SIFT_FSM_CLASS_QUEUE)
					m->quarantine_head = to;
				else
					m->class_head[cls] = to;
				sift_fsm_window_forget(root, cls);
				if (cls == SIFT_FSM_CLASS_STRUCT_Q && FSMSTRUCT(root)->tail == blk)
					FSMSTRUCT(root)->tail = to;
				if (cls == SIFT_FSM_CLASS_QUEUE && m->quarantine_tail == blk)
					m->quarantine_tail = to;
				freed = sift_fsm_dir_fits(&d, blk);
				if (freed)
					sift_fsm_dir_put(&d, blk);
				sift_fsm_dir_free(&d);
				sift_fsm_root_seal(root);
				sift_fsm_xlog_done(c, x);
				res = to;
			}
		}
	}
	PG_CATCH();
	{
		if (old != InvalidBuffer)
			sift_xlog_catch_release(&(SiftXlog) {0}, holdoff, old);
		sift_fsm_xlog_catch(c, x, holdoff);
		PG_RE_THROW();
	}
	PG_END_TRY();
	if (res != blk && !freed)
		sift_fsm_slab_mark(c->rel, &blk, 1, true);
	return res;
}

BlockNumber
sift_fsm_rehome_list_page(FsmCtx *c, int cls, BlockNumber prev, BlockNumber blk)
{
	SiftXlog	x = {0};

	return rehome_page_try(c, &x, cls, prev, blk, InterruptHoldoffCount);
}

static pg_noinline uint32
rehome_lists_try(FsmCtx *c, BlockNumber from, uint32 holdoff)
{
	uint32		moved = 0;

	PG_TRY();
	{
		for (int cls = 0; cls <= SIFT_FSM_CLASS_STRUCT_Q; cls++)
		{
			BlockNumber prev = InvalidBlockNumber,
						blk = head_of(c->rel, cls);

			while (blk != InvalidBlockNumber)
			{
				BlockNumber next = next_of(c->rel, cls, blk),
							at = blk >= from ? sift_fsm_rehome_list_page(c, cls, prev, blk) : blk;

				moved += at != blk;
				prev = at;
				blk = next;
			}
		}
	}
	PG_CATCH();
	{
		sift_fsm_ctx_catch(c, holdoff);
		PG_RE_THROW();
	}
	PG_END_TRY();
	return moved;
}

uint32
sift_fsm_rehome_lists(Relation rel, BlockNumber from)
{
	uint32		holdoff = InterruptHoldoffCount;
	FsmCtx		c = sift_fsm_ctx_open(rel);
	uint32		moved = rehome_lists_try(&c, from, holdoff);

	sift_fsm_ctx_close(&c);
	return moved;
}
