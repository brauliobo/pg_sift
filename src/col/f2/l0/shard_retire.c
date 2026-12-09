#include "col/f2/l0/shard_dir.h"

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
