/*
 * col/f2/prefetch/pg.c - the read ahead of the granules a scan reaches in a cold part (col/f2/prefetch/prefetch.h): the blocks of the plan go to one ReadStream (core/f2/io_stream.h), which
 * PostgreSQL 18 gives to io_uring or the I/O workers and PostgreSQL 17 to fadvise and vectored reads; each buffer it delivers is released at once, so that the reads of the scan find the pages in
 * shared buffers.
 */
#include "postgres.h"

#include "storage/bufmgr.h"

#include "col/f2/f2.h"
#include "col/f2/marks.h"
#include "col/f2/part/wide.h"
#include "col/f2/prefetch/prefetch.h"
#include "col/granule/granule.h"
#include "core/page.h"

#define SIFT_PF_COLS_MAX_GRANULES	32

typedef struct DirRange
{
	const SiftGranuleDesc *dir;
	uint32		ng;
} DirRange;

typedef struct PageSpan
{
	uint64		first;
	uint64		last;
} PageSpan;

static bool
dir_range(void *ctx, uint32 g, uint64 *off, uint32 *len)
{
	const DirRange *d = ctx;

	if (g >= d->ng)
		return false;
	*off = d->dir[g].data_off;
	*len = d->dir[g].data_len;
	return true;
}

static int
page_span_cmp(const void *av, const void *bv)
{
	const PageSpan *a = av,
			   *b = bv;

	return a->first < b->first ? -1 : a->first > b->first ? 1 : a->last < b->last ? -1 : a->last > b->last;
}

static uint64
issue_prefetch_pages(Relation rel, const SiftPart *part, const uint64 *pages, uint32 n)
{
	SiftBlockReq reqs[SIFT_PF_BATCH_PAGES];
	SiftExtentReadStream ios;
	SiftIoBufMeta meta;
	Buffer		buf;
	uint32		ncold = 0;

	if (n == 0)
		return 0;
	for (uint32 i = 0; i < n; i++)
	{
		BlockNumber blkno = sift_part_page_block(part, pages[i]);
		PrefetchBufferResult pr = PrefetchBuffer(rel, MAIN_FORKNUM, blkno);

		if (!BufferIsValid(pr.recent_buffer) && ncold < SIFT_PF_BATCH_PAGES)
			reqs[ncold++] = (SiftBlockReq) {.blkno = blkno,.logical_page = (uint32) pages[i]};
	}
	if (ncold > 0)
	{
		sift_ios_begin_reqs(&ios, rel, reqs, ncold, SIFT_PT_DATA, part->hdr.part_gen, part->hdr.part_id, SIFT_IOS_SELECTIVE);
		while ((buf = sift_ios_next(&ios, &meta)) != InvalidBuffer)
			UnlockReleaseBuffer(buf);
		sift_ios_end(&ios);
	}
	return n;
}

uint64
sift_f2_prefetch_spans(Relation rel, const SiftPart *part, const SiftGranuleDesc *dir, const uint32 spans[][2], int nspans)
{
	const SiftSecDirEntry *gs = sift_part_section(part, SEC_GRANULES);
	DirRange	dr = {.dir = dir,.ng = part->hdr.ngranules};
	SiftPfPlan *plan;
	uint64		pages[SIFT_PF_BATCH_PAGES];
	uint32		n;

	if (part->wide != NULL && part->remote == NULL && nspans > 0)
	{
		n = sift_wide_prefetch_pages(rel, part, spans, nspans, NULL, true, pages, SIFT_PF_BATCH_PAGES);
		return issue_prefetch_pages(rel, part, pages, n);
	}
	if (gs == NULL || dir == NULL || (part->hdr.flags & SIFT_PART_FLAG_INLINE_STREAM) || part->remote != NULL)
		return 0;
	plan = sift_pf_plan(dir_range, &dr, gs->off, SIFT_PAGE_PAYLOAD, spans, nspans);
	if (plan == NULL)
		return 0;
	n = sift_pf_batch(plan, SIFT_PF_BATCH_PAGES, pages);
	issue_prefetch_pages(rel, part, pages, n);
	sift_pf_free(plan);
	return n;
}

uint64
sift_f2_prefetch_cols(Relation rel, const SiftPart *part, const SiftGranuleDesc *dir, const uint32 spans[][2], int nspans, const bool *want, bool want_tids)
{
	const SiftSecDirEntry *gs;
	uint32		glist[SIFT_PF_COLS_MAX_GRANULES];
	uint32		ng = 0;
	uint32		nchunks,
				hdrlen,
				nwant = 0;
	SiftByteRange hdr_ranges[SIFT_PF_COLS_MAX_GRANULES];
	char	   *hdrs;
	SiftPart	pcopy;
	PageSpan   *pspans;
	uint32		nps = 0;
	uint64		pages[SIFT_PF_BATCH_PAGES];
	uint32		npages = 0;
	uint64		total_pages = 0;

	if (part->wide != NULL && part->remote == NULL && nspans > 0)
	{
		npages = sift_wide_prefetch_pages(rel, part, spans, nspans, want, want_tids, pages, SIFT_PF_BATCH_PAGES);
		return issue_prefetch_pages(rel, part, pages, npages);
	}
	if (want == NULL)
		return sift_f2_prefetch_spans(rel, part, dir, spans, nspans);
	gs = sift_part_section(part, SEC_GRANULES);
	if (gs == NULL || dir == NULL || nspans <= 0 || (part->hdr.flags & SIFT_PART_FLAG_INLINE_STREAM) || part->remote != NULL)
		return 0;
	nchunks = (uint32) part->hdr.ncols + 1;
	for (uint32 c = 0; c < part->hdr.ncols; c++)
		nwant += want[c];
	if (nwant == 0 && !want_tids)
		return 0;
	for (int i = 0; i < nspans && ng < SIFT_PF_COLS_MAX_GRANULES; i++)
		for (uint32 g = spans[i][0]; g < spans[i][1] && ng < SIFT_PF_COLS_MAX_GRANULES; g++)
			if (g < part->hdr.ngranules && dir[g].data_len > 0)
				glist[ng++] = g;
	if (ng == 0)
		return 0;
	if (ng == 1 && (uint64) dir[glist[0]].data_len < SIFT_PAYLOAD_BYTES(SIFT_PF_SINGLE_MIN_PAGES))
		return 0;
	hdrlen = (uint32) (offsetof(SiftGranuleHeader, chunks) + (Size) nchunks * sizeof(SiftChunkRef));
	for (uint32 i = 0; i < ng; i++)
	{
		const SiftGranuleDesc *gd = &dir[glist[i]];

		if (hdrlen > gd->data_len || (uint64) gd->data_off + gd->data_len > gs->len)
			return 0;
		hdr_ranges[i] = (SiftByteRange) {.off = gs->off + gd->data_off,.len = hdrlen,.dst_off = (uint64) i * hdrlen};
	}
	hdrs = palloc((Size) ng * hdrlen);
	pcopy = *part;
	pcopy.read_page = NULL;
	sift_part_read_ranges(rel, &pcopy, hdr_ranges, (int) ng, hdrs, SIFT_IOS_SELECTIVE);
	pspans = palloc((Size) ng * (nwant + (want_tids ? 1 : 0)) * sizeof(PageSpan));
	for (uint32 i = 0; i < ng; i++)
	{
		const SiftGranuleHeader *h = (const SiftGranuleHeader *) (hdrs + (Size) i * hdrlen);
		const uint64 base = gs->off + dir[glist[i]].data_off;

		if (h->magic != SIFT_GRANULE_MAGIC || h->nchunks != nchunks)
			continue;
		for (uint32 c = 0; c < nchunks; c++)
		{
			const SiftChunkRef *ref = &h->chunks[c];

			if (c == 0 ? !want_tids : !want[c - 1])
				continue;
			if (ref->len == 0)
				continue;
			pspans[nps++] = (PageSpan) {
				.first = SIFT_PAYLOAD_PAGE(base + ref->off),
				.last = SIFT_PAYLOAD_PAGE(base + ref->off + ref->len - 1)
			};
		}
	}
	pfree(hdrs);
	if (nps == 0)
	{
		pfree(pspans);
		return 0;
	}
	if (nps > 1)
		qsort(pspans, nps, sizeof(PageSpan), page_span_cmp);
	{
		uint64		run_first = pspans[0].first,
					run_last = pspans[0].last;

		for (uint32 i = 1; i <= nps; i++)
		{
			uint64		run_len;

			if (i < nps && pspans[i].first <= run_last + 1 + SIFT_PF_MAX_GAP_PAGES)
			{
				if (pspans[i].last > run_last)
					run_last = pspans[i].last;
				continue;
			}
			run_len = run_last - run_first + 1;
			total_pages += run_len;
			for (uint64 k = 0; k < run_len && npages < SIFT_PF_BATCH_PAGES; k++)
				pages[npages++] = run_first + k;
			if (i < nps)
			{
				run_first = pspans[i].first;
				run_last = pspans[i].last;
			}
		}
	}
	pfree(pspans);
	if (total_pages < (ng <= 1 ? SIFT_PF_SINGLE_MIN_PAGES : SIFT_PF_MIN_PAGES))
		return 0;
	return issue_prefetch_pages(rel, part, pages, npages);
}
