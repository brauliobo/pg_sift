/*
 * core/f2/fsm/release_guard.c - what a release of extents must hold before it is queued (core/f2/fsm/fsm.h): the extents are blocks of the file past the metapage and the root of the allocator, and no
 * block is named twice. A caller that releases a block it does not own is caught here, at the call that did it; later the queue can only say that two extents overlap (reclaim), not who put them.
 * A testing or assert build also checks the block against what is free or queued already.
 */
#include "core/host.h"

#include "col/f2/part/format.h"
#include "core/errctx.h"
#include "core/f2/fsm/fsm.h"
#include "core/f2/fsm/int.h"
#include "core/f2/fsm/release_guard.h"
#include "core/f2/meta.h"
#include "core/sift.h"

static int
ext_start_cmp(const void *a, const void *b)
{
	BlockNumber x = ((const SiftExtent *) a)->start,
				y = ((const SiftExtent *) b)->start;

	return x < y ? -1 : x > y;
}

static void
check_batch(Relation rel, const SiftExtent *ext, int n)
{
	SiftExtent *sorted = n > 1 ? palloc(n * sizeof(SiftExtent)) : NULL;

	for (int i = 0; i < n; i++)
		if (ext[i].nblocks == 0 || ext[i].start <= SIFT_FSM_BLKNO || (uint64) ext[i].start + ext[i].nblocks > SIFT_F2_LOCK_FLOOR)
			SIFT_CORRUPT(rel, "A release of %u blocks at block %u is not a range of blocks that can be freed.", ext[i].nblocks, ext[i].start);
	if (n > 1)
	{
		memcpy(sorted, ext, n * sizeof(SiftExtent));
		qsort(sorted, n, sizeof(SiftExtent), ext_start_cmp);
		for (int i = 1; i < n; i++)
			if ((uint64) sorted[i - 1].start + sorted[i - 1].nblocks > sorted[i].start)
				SIFT_CORRUPT(rel, "A release names block %u twice.", sorted[i].start);
		pfree(sorted);
	}
}

#if defined(SIFT_TESTING) || defined(USE_ASSERT_CHECKING)
/* Is a block of the release in a list already: the double free, found at the caller that makes it. The listed extents do not overlap, so they are sorted once and each released one is looked for by its start */
static void
check_unheld(Relation rel, Page root, const SiftExtent *ext, int n)
{
	SiftFsmMetaPageData *m = FSMM(root);
	ExtVec		held = {0},
				pages = {0};

	for (int k = 0; k < SIFT_FSM_NCLASSES; k++)
		sift_fsm_walk_list(rel, m->class_head[k], k, &held, &pages);
	sift_fsm_walk_list(rel, m->quarantine_head, SIFT_FSM_CLASS_QUEUE, &held, &pages);
	sift_fsm_walk_struct_queue(rel, root, &held, &pages);
	sift_fsm_ext_sort(&held);
	for (int i = 0; i < n; i++)
	{
		Size		lo = 0,
					hi = held.n;

		while (lo < hi)
		{
			Size		mid = lo + (hi - lo) / 2;

			if ((uint64) held.v[mid].start + held.v[mid].nblocks <= ext[i].start)
				lo = mid + 1;
			else
				hi = mid;
		}
		if (lo < held.n && (uint64) held.v[lo].start < (uint64) ext[i].start + ext[i].nblocks)
			SIFT_CORRUPT(rel, "A release of block %u frees a block that is free or queued already (duplicate release of block %u).", ext[i].start, held.v[lo].start);
	}
	if (held.v != NULL)
		pfree(held.v);
	if (pages.v != NULL)
		pfree(pages.v);
}
#endif

void
sift_fsm_release_guard(Relation rel, Page root, const SiftExtent *ext, int n)
{
	check_batch(rel, ext, n);
#if defined(SIFT_TESTING) || defined(USE_ASSERT_CHECKING)
	check_unheld(rel, root, ext, n);
#endif
}

void
sift_fsm_release_quiet(Relation rel, const SiftExtent *ext, int n, FullTransactionId safexid)
{
	if (rel == NULL || n <= 0)
		return;
	HOLD_INTERRUPTS();
	SIFT_PG_TRY_QUIET();
	{
		sift_fsm_release(rel, ext, n, safexid);
	}
	SIFT_PG_CATCH_QUIET();
	{
		FlushErrorState();
		sift_fsm_note_orphans(&rel->rd_locator);
	}
	SIFT_PG_END_TRY_QUIET();
	RESUME_INTERRUPTS();
}

void
sift_fsm_release_blocks_quiet(Relation rel, const BlockNumber *blocks, int n)
{
	sift_fsm_release_unpublished_blocks_quiet(rel, blocks, &n);
}

void
sift_fsm_release_part_quiet(Relation rel, BlockNumber header_blk, uint64 part_gen, uint32 part_id)
{
	if (rel == NULL || header_blk == InvalidBlockNumber)
		return;
	HOLD_INTERRUPTS();
	SIFT_PG_TRY_QUIET();
	{
		int			nb;
		SiftExtent *blocks = sift_part_blocks(sift_part_open(rel, header_blk, part_gen, part_id), &nb);

		if (nb > 0)
			sift_fsm_release_unpublished(rel, blocks, &nb);
		if (blocks != NULL)
			pfree(blocks);
	}
	SIFT_PG_CATCH_QUIET();
	{
		FlushErrorState();
		sift_fsm_note_orphans(&rel->rd_locator);
	}
	SIFT_PG_END_TRY_QUIET();
	RESUME_INTERRUPTS();
}

void
sift_uncommitted_guard_init(SiftUncommittedGuard *g, Relation rel)
{
	memset(g, 0, sizeof(*g));
	g->rel = rel;
	g->cx = CurrentMemoryContext;
	g->ext = g->ext_inline;
	g->cap_ext = SIFT_UNCOMMITTED_EXT_INLINE;
	g->parts = g->part_inline;
	g->cap_parts = SIFT_UNCOMMITTED_PART_INLINE;
	g->armed = true;
}

static void
reserve_extents(SiftUncommittedGuard *g, int n)
{
	if (g->next + n > g->cap_ext)
	{
		MemoryContext old = MemoryContextSwitchTo(g->cx);
		int			ncap = Max(g->cap_ext * 2, g->next + n);
		SiftExtent *nv = g->ext == g->ext_inline
			? memcpy(palloc((Size) ncap * sizeof(SiftExtent)), g->ext, (Size) g->next * sizeof(SiftExtent))
			: repalloc(g->ext, (Size) ncap * sizeof(SiftExtent));

		g->ext = nv;
		g->cap_ext = ncap;
		MemoryContextSwitchTo(old);
	}
}

BlockNumber
sift_uncommitted_guard_alloc_meta(SiftUncommittedGuard *g, Relation rel)
{
	BlockNumber blk;

	if (g != NULL)
		reserve_extents(g, 1);
	blk = sift_fsm_alloc_meta_page(rel);
	if (g != NULL)
		g->ext[g->next++] = (SiftExtent) {blk, 1};
	return blk;
}

void
sift_uncommitted_guard_track_extents(SiftUncommittedGuard *g, const SiftExtent *ext, int n)
{
	if (g == NULL || !g->armed || ext == NULL || n <= 0)
		return;
	g->may_orphan = true;
	reserve_extents(g, n);
	g->may_orphan = false;
	memcpy(g->ext + g->next, ext, (Size) n * sizeof(SiftExtent));
	g->next += n;
}

void
sift_uncommitted_guard_track_blocks(SiftUncommittedGuard *g, const BlockNumber *blks, int n)
{
	if (g == NULL || !g->armed || blks == NULL || n <= 0)
		return;
	for (int i = 0; i < n; i++)
		if (blks[i] != InvalidBlockNumber)
		{
			SiftExtent	e = {blks[i], 1};

			sift_uncommitted_guard_track_extents(g, &e, 1);
		}
}

static void
reserve_parts(SiftUncommittedGuard *g, int n)
{
	if (g->nparts + n > g->cap_parts)
	{
		MemoryContext old = MemoryContextSwitchTo(g->cx);
		int			ncap = Max(g->cap_parts * 2, g->nparts + n);
		SiftUncommittedPart *nv = g->parts == g->part_inline
			? memcpy(palloc((Size) ncap * sizeof(SiftUncommittedPart)), g->parts, (Size) g->nparts * sizeof(SiftUncommittedPart))
			: repalloc(g->parts, (Size) ncap * sizeof(SiftUncommittedPart));

		g->parts = nv;
		g->cap_parts = ncap;
		MemoryContextSwitchTo(old);
	}
}

void
sift_uncommitted_guard_track_part(SiftUncommittedGuard *g, const SiftPartDesc *d, uint32 part_id)
{
	if (g == NULL || !g->armed || d == NULL || d->header_blk == InvalidBlockNumber || (d->ext_flags & SIFT_PART_EXT_REMOTE) != 0)
		return;
	g->may_orphan = true;
	reserve_parts(g, 1);
	g->may_orphan = false;
	g->parts[g->nparts++] = (SiftUncommittedPart) {.desc = *d,.part_id = part_id};
}

void
sift_uncommitted_guard_transfer(SiftUncommittedGuard *dst, SiftUncommittedGuard *src)
{
	if (src == NULL || !src->armed)
		return;
	if (dst == NULL || !dst->armed)
	{
		sift_uncommitted_guard_disarm(src);
		return;
	}
	if (src->next > 0)
		reserve_extents(dst, src->next);
	if (src->nparts > 0)
		reserve_parts(dst, src->nparts);
	if (src->next > 0)
	{
		memcpy(dst->ext + dst->next, src->ext, (Size) src->next * sizeof(SiftExtent));
		dst->next += src->next;
	}
	if (src->nparts > 0)
	{
		memcpy(dst->parts + dst->nparts, src->parts, (Size) src->nparts * sizeof(SiftUncommittedPart));
		dst->nparts += src->nparts;
	}
	dst->may_orphan |= src->may_orphan;
	sift_uncommitted_guard_disarm(src);
}

void
sift_uncommitted_guard_disarm(SiftUncommittedGuard *g)
{
	if (g == NULL)
		return;
	g->armed = false;
	g->may_orphan = false;
	if (g->ext != NULL && g->ext != g->ext_inline)
		pfree(g->ext);
	if (g->parts != NULL && g->parts != g->part_inline)
		pfree(g->parts);
	g->ext = NULL;
	g->parts = NULL;
	g->next = 0;
	g->nparts = 0;
}

void
sift_uncommitted_guard_abort_quiet(SiftUncommittedGuard *g)
{
	if (g == NULL || !g->armed)
		return;
	g->armed = false;
	if (g->may_orphan && g->rel != NULL)
		sift_fsm_note_orphans(&g->rel->rd_locator);
	if (g->next > 0)
		sift_fsm_release_unpublished_quiet(g->rel, g->ext, &g->next);
	for (int i = 0; i < g->nparts; i++)
		sift_fsm_release_part_quiet(g->rel, g->parts[i].desc.header_blk, g->parts[i].desc.part_gen, g->parts[i].part_id);
	sift_uncommitted_guard_disarm(g);
}

void
sift_uncommitted_guard_finish(SiftUncommittedGuard *g, bool committed)
{
	HOLD_INTERRUPTS();
	if (committed)
		sift_uncommitted_guard_disarm(g);
	else
		sift_uncommitted_guard_abort_quiet(g);
	RESUME_INTERRUPTS();
}

void
sift_uncommitted_guard_rethrow(SiftUncommittedGuard *g, bool committed)
{
	ErrorData  *edata;

	MemoryContextSwitchTo(g->cx);
	edata = CopyErrorData();
	FlushErrorState();
	sift_uncommitted_guard_finish(g, committed);
	sift_error_rethrow(edata);
}
