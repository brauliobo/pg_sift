#include "col/f2/l0/shard_dir.h"
#include "core/damage.h"

typedef struct ReleasePages
{
	const SiftL0PageIO *io;
	BlockNumber blocks[128];
	int			n;
} ReleasePages;

static void
release_page(void *ctx, BlockNumber blk)
{
	ReleasePages *r = ctx;

	Assert(r->n < lengthof(r->blocks));
	r->blocks[r->n++] = blk;
	if (r->n == lengthof(r->blocks))
	{
		r->io->release(r->io->ctx, r->blocks, r->n);
		r->n = 0;
	}
}

void
sift_l0_dir_release(const SiftL0PageIO *io, BlockNumber anchor, bool follow_draining)
{
	ReleasePages pages = {.io = io};
	SiftL0ScanVisitor drained = {.after_page = release_page,.ctx = &pages};

	sift_l0_scan(io, anchor, &drained, follow_draining);
	if (pages.n > 0)
		io->release(io->ctx, pages.blocks, pages.n);
}

void
sift_l0_flush_retire(SiftL0Flush *f)
{
	sift_l0_dir_release(f->io, f->old_dir, true);
	if (f->replacement == InvalidBlockNumber)
		sift_l0_dir_release(f->io, f->active_dir, false);
	else
		f->io->release(f->io->ctx, &f->active_dir, 1);
}

#ifdef USE_ASSERT_CHECKING
static void
walk_total(void *ctx, BlockNumber blk, const char *pg)
{
	SiftL0Totals *totals = ctx;

	totals->pages++;
	if (SiftPageGetOpaque((Page) pg)->type == SIFT_PT_PEND_DEL)
		totals->pd_pages++;
	else if (!sift_l0_page_is_dir(pg))
		totals->rows += SIFT_L0_SL(pg)->page_rows;
}
#endif

/* Older directories derived pd_pages from the eight-bit count in each tail. */
static uint32
legacy_pd_pages(const SiftL0PageIO *io, BlockNumber blk)
{
	uint32		pages = 0;

	while (BlockNumberIsValid(blk))
	{
		BlockNumber next;

		if (++pages > PG_UINT16_MAX)
			SIFT_DAMAGE_INDEX(NULL, errmsg("sift: the L0 pending-delete chain through block %u loops back on itself", blk));
		next = SIFT_L0_PD(io->read_lock(io->ctx, blk, SIFT_PT_PEND_DEL))->prev_blk;
		io->read_unlock(io->ctx, blk);
		blk = next;
	}
	return pages;
}

SiftL0Totals
sift_l0_dir_totals(const SiftL0PageIO *io, BlockNumber anchor, SiftL0ShardDirData dir, bool follow_draining)
{
	SiftL0Totals totals = {0};
	uint32		dirs = 0;

	for (;;)
	{
		totals.pages++;
		for (uint32 s = 0; s < dir.nshards; s++)
		{
			uint32		pd_pages = dir.pd_pages[s];

			if ((dir.dir_flags & SIFT_L0_DIR_PD_PAGES) == 0 && pd_pages > (SIFT_PEND_DEL_PAGES_MASK >> SIFT_PEND_DEL_PAGES_SHIFT))
				pd_pages = legacy_pd_pages(io, dir.pd_tail[s]);
			totals.rows += SIFT_L0_SL(io->read_lock(io->ctx, dir.slab_tail[s], SIFT_PT_L0_SLAB))->chain_rows;
			io->read_unlock(io->ctx, dir.slab_tail[s]);
			totals.pages += dir.slab_pages[s] + pd_pages;
			totals.pd_pages += pd_pages;
		}
		if (!follow_draining || !BlockNumberIsValid(dir.draining_slab_blk))
			break;
		if (++dirs > PG_UINT16_MAX)
			SIFT_DAMAGE_INDEX(NULL, errmsg("sift: the L0 directory chain through block %u loops back on itself", anchor));
		dir = sift_l0_dir_read(io, dir.draining_slab_blk);
	}
#ifdef USE_ASSERT_CHECKING
	{
		SiftL0Totals walked = {0};
		SiftL0ScanVisitor v = {.page = walk_total,.ctx = &walked};

		sift_l0_scan(io, anchor, &v, follow_draining);
		Assert(totals.rows == walked.rows && totals.pages == walked.pages && totals.pd_pages == walked.pd_pages);
	}
#endif
	return totals;
}
