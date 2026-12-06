/*
 * core/f2/chain_io.c - the writes of new pages as full images (core/f2/chain_io.h).
 */
#include "core/host.h"

#include "miscadmin.h"

#include "core/shm/dsmreg.h"
#include "core/f2/chain_io.h"
#include "core/f2/walk.h"
#include "core/page_io.h"

static void
sift_f2_newlog_run(Relation rel, SiftNewLogBody body, void *arg)
{
	SiftNewPageLog log = SIFT_NEWLOG_BEGIN(rel);
	uint32		holdoff = InterruptHoldoffCount;

	PG_TRY();
	{
		body(&log, arg);
		sift_newlog_end(&log);
	}
	PG_CATCH();
	{
		sift_xlog_catch_release(&log.x, holdoff, InvalidBuffer);
		PG_RE_THROW();
	}
	PG_END_TRY();
}

typedef struct PagesArg
{
	const BlockNumber *blks;
	int			n;
	SiftPagesFill fill;
	void	   *arg;
} PagesArg;

static void
pages_body(SiftNewPageLog *log, void *arg)
{
	const PagesArg *a = arg;
	PGAlignedBlock img;

	for (int p = a->n - 1; p >= 0; p--)
	{
		a->fill(img.data, p, a->blks, a->n, a->arg);
		memcpy(sift_newlog_page(log, a->blks[p]), img.data, BLCKSZ);
#ifdef SIFT_TESTING
		if (sift_test_dsm_fail != NULL && strstr(sift_test_dsm_fail, "chain_write") != NULL)
			ereport(ERROR, (errcode(ERRCODE_DISK_FULL), errmsg("sift test: a page of a new chain is not written (chain_write)")));	/* check-errors: allow */
#endif
	}
}

void
sift_f2_pages_write(Relation rel, const BlockNumber *blks, int n, SiftPagesFill fill, void *arg)
{
	PagesArg	a = {blks, n, fill, arg};

	sift_f2_newlog_run(rel, pages_body, &a);
}

static void
chain_fill(char *img, int p, const BlockNumber *blks, int n, void *arg)
{
	const SiftChainSpec *s = arg;
	int			from = p * s->cap;

	s->fill(img, from, Min(s->n - from, s->cap), p + 1 < n ? blks[p + 1] : InvalidBlockNumber, s->arg);
}

BlockNumber
sift_f2_chain_write(Relation rel, const SiftChainSpec *s)
{
	int			npages = s->n > 0 ? (s->n + s->cap - 1) / s->cap : 0;
	BlockNumber *blks,
				head;

	if (npages == 0)
		return InvalidBlockNumber;
	blks = palloc(npages * sizeof(BlockNumber));
	for (int p = 0; p < npages; p++)
		blks[p] = s->alloc(rel, s->alloc_arg);
	sift_f2_pages_write(rel, blks, npages, chain_fill, (void *) s);
	head = blks[0];
	pfree(blks);
	return head;
}

void
sift_f2_chain_read(Relation rel, BlockNumber head, const SiftChainReadSpec *s)
{
	PGAlignedBlock img;
	SiftWalk	w = SIFT_WALK_INIT(rel, s->what);

	for (BlockNumber blk = head; sift_walk_on(&w, blk);)
	{
		Buffer		buf = sift_blk_read(rel, blk, BUFFER_LOCK_SHARE);

		memcpy(img.data, BufferGetPage(buf), BLCKSZ);
		UnlockReleaseBuffer(buf);
		sift_page_expect(rel, img.data, blk, s->type, s->gen, s->part_id);
		if ((s->magic != 0 && *(const uint32 *) SiftPageGetData(img.data) != s->magic) || !sift_page_sum_ok(img.data))
			SIFT_CORRUPT(rel, "Block %u: the magic or the checksum of %s is wrong.", blk, s->what);
		if (s->pages != NULL)
			(*s->pages)++;
		blk = s->on_page(rel, blk, img.data, s->arg);
	}
}
