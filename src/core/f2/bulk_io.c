/*
 * core/bulk_io.c - batched page writes (core/bulk_io.h).
 */
#include "core/host.h"

#include "access/xloginsert.h"

#include "core/f2/bulk_io.h"
#include "core/maint/pace.h"
#include "core/maint/sched.h"
#include "core/memtrack.h"
#include "core/extlock.h"
#include "core/f2/meta.h"
#include "core/page_io.h"

void
sift_bulk_extend(Relation rel, const SiftExtent *ext, int next)
{
	BlockNumber end = 0;

	for (int e = 0; e < next; e++)
		end = Max(end, ext[e].start + ext[e].nblocks);
	if (end > RelationGetNumberOfBlocks(rel))
		UnlockReleaseBuffer(sift_extend_zeroed_to(rel, end));
}

void
sift_bulk_begin(SiftPartBulkWriter *w, Relation rel)
{
	/* PostgreSQL retains expanded WAL record space for the lifetime of the backend. */
	*w = (SiftPartBulkWriter) {.rel = rel,.limit = sift_maint_step_active() || sift_f2_pace_active() || sift_mem_maint_kb() <= 8192 ? XLR_NORMAL_MAX_BLOCK_ID + 1 : SIFT_BULK_PAGES};
}

Page
sift_bulk_page(SiftPartBulkWriter *w, BlockNumber blk)
{
	if (w->n == w->limit)
		sift_bulk_end(w);
	if (w->page == NULL)
		w->page = palloc_aligned(sizeof(PGIOAlignedBlock) * w->limit, PG_IO_ALIGN_SIZE, 0);
	w->buf[w->n] = sift_blk_new(w->rel, blk);
	memset(w->page[w->n].data, 0, BLCKSZ);
	return w->page[w->n++].data;
}

void
sift_bulk_end(SiftPartBulkWriter *w)
{
	const int	n = w->n;
	Page		pages[SIFT_BULK_PAGES];

	for (int i = 0; i < n; i++)
		pages[i] = w->page[i].data;
	if (n > 0)
		sift_log_pages(w->rel, w->buf, pages, n);
	for (int i = 0; i < n; i++)
		UnlockReleaseBuffer(w->buf[i]);
	w->n = 0;
	if (w->page != NULL)
		pfree(w->page);
	w->page = NULL;
	if (n > 0)
	{
		sift_maint_written((uint64) n * BLCKSZ);
		sift_f2_pace_pages(n);
	}
}

void
sift_bulk_abort(SiftPartBulkWriter *w, uint32 holdoff)
{
	InterruptHoldoffCount = Max(InterruptHoldoffCount, holdoff + (RelationUsesLocalBuffers(w->rel) ? 0 : w->n));
	for (int i = 0; i < w->n; i++)
		UnlockReleaseBuffer(w->buf[i]);
	w->n = 0;
	if (w->page != NULL)
		pfree(w->page);
	w->page = NULL;
}
