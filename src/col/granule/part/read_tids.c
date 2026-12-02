/*
 * col/granule/part/read_tids.c - the _tid column of the granules of a part: SEC_TID_OFFSETS gives the end of the chunk in each record, so the header and the chunk of
 * every granule come from one read of exactly those bytes, a window of granules in one stream of the blocks.
 */
#include "core/host.h"

#include "storage/bufmgr.h"
#include "storage/read_stream.h"

#include "col/granule/part/int.h"
#include "core/compat.h"
#include "core/f2/io_stream.h"
#include "core/maint/pacer.h"
#include "core/page_io.h"

static int
tid_range_cmp(const void *av, const void *bv)
{
	const SiftByteRange *a = av,
			   *b = bv;

	return a->off < b->off ? -1 : a->off > b->off;
}

/* The bytes [0, end) of granule g, its header and its _tid chunk: checked against the directory and the section */
static uint32
tid_span(Relation rel, const SiftPart *part, const SiftSecDirEntry *gs, const SiftGranuleDesc *gd, uint32 g, uint32 end)
{
	uint32		hdrlen = offsetof(SiftGranuleHeader, chunks) + (part->hdr.ncols + 1) * sizeof(SiftChunkRef);

	if (gs == NULL || gd->data_off + gd->data_len > gs->len || hdrlen > gd->data_len)
		SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "Granule %u of the part is outside its section.", g);
	if (end > gd->data_len || end < hdrlen)
		SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "The _tid chunk of granule %u lies outside it.", g);
	return end;
}

/* The view of a record read by tid_span, after its header says the chunk ends where SEC_TID_OFFSETS does */
static SiftGranuleView
tid_view(Relation rel, const SiftPart *part, const SiftGranuleDesc *gd, uint32 g, char *rec, uint32 end)
{
	const SiftGranuleHeader *hdr = (const SiftGranuleHeader *) rec;

	if (hdr->magic != SIFT_GRANULE_MAGIC || hdr->nchunks != part->hdr.ncols + 1 || hdr->nrows == 0 || hdr->nrows > SIFT_GRANULE_ROWS || hdr->nrows != gd->nrows)
		SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "The row count of granule %u is invalid.", g);
	if (sift_granule_tid_end(rec) != end)
		SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "The _tid offset of granule %u does not match its header.", g);
	return (SiftGranuleView) {.rec = rec,.len = end,.hdr = hdr};
}

uint64 *
sift_part_read_tids(Relation rel, const SiftPart *part, const SiftGranuleDesc *dir, uint32 g)
{
	const SiftSecDirEntry *gs = sift_part_section(part, SEC_GRANULES);
	uint32		end = tid_span(rel, part, gs, &dir[g], g, sift_part_tid_ends(rel, part)[g]);
	char	   *rec = palloc(end);
	SiftGranuleView v;
	uint64	   *out;

	sift_part_read_bytes(rel, part, gs->off + dir[g].data_off, end, rec);
	v = tid_view(rel, part, &dir[g], g, rec, end);
	/* check-memory: allow the rows of one granule, at most SIFT_GRANULE_ROWS */
	out = palloc(dir[g].nrows * sizeof(uint64));
	sift_granule_tids(&v, out);
	pfree(rec);
	return out;
}

#define SIFT_TID_VISIT_BATCH_GRANULES	1024
#define SIFT_TID_VISIT_BATCH_BYTES		(16u << 20)
#define SIFT_TID_VISIT_RING_KB			2048

typedef struct VisitStreamCtx
{
	const SiftBlockReq *reqs;
	uint32		nreqs;
	uint32		cursor;
} VisitStreamCtx;

static BlockNumber
visit_stream_cb(ReadStream *stream, void *cb_data, void *per_buf_data)
{
	VisitStreamCtx *st = cb_data;
	SiftIoBufMeta *meta = per_buf_data;

	if (st->cursor >= st->nreqs)
		return InvalidBlockNumber;
	meta->req_idx = st->cursor;
	meta->blkno = st->reqs[st->cursor++].blkno;
	return meta->blkno;
}

static void
visit_read_ranges(Relation rel, const SiftPart *part, const SiftByteRange *ranges, int n, char *dst_base, SiftIoMode mode)
{
	SiftByteRange *sorted;
	uint64		cap = 0;
	SiftBlockReq *reqs;
	SiftCopySlice *slices;
	uint32		nreqs = 0,
				nslices = 0;
	BufferAccessStrategy bas;
	ReadStream *rs;
	VisitStreamCtx st;
#ifdef SIFT_TESTING
	const bool	use_stream = sift_test_io_read_stream;
#else
	const bool	use_stream = true;
#endif

	if (n <= 0)
		return;
	if (mode != SIFT_IOS_FULL_SEQ || (part->hdr.flags & SIFT_PART_FLAG_INLINE_STREAM) != 0 || part->remote != NULL || n == 1)
	{
		sift_part_read_ranges(rel, part, ranges, n, dst_base, mode);
		return;
	}
	/* check-memory: allow bounded to one TID visit window (at most SIFT_TID_VISIT_BATCH_GRANULES) */
	sorted = palloc((Size) n * sizeof(SiftByteRange));
	memcpy(sorted, ranges, (Size) n * sizeof(SiftByteRange));
	qsort(sorted, n, sizeof(SiftByteRange), tid_range_cmp);
	for (int i = 0; i < n; i++)
		if (sorted[i].len > 0)
			cap += SIFT_PAYLOAD_PAGE(sorted[i].off + sorted[i].len - 1) - SIFT_PAYLOAD_PAGE(sorted[i].off) + 1;
	if (cap == 0)
	{
		pfree(sorted);
		return;
	}
	/* check-memory: allow bounded to one TID visit window (at most 16 MiB) */
	reqs = palloc((Size) cap * sizeof(SiftBlockReq));
	/* check-memory: allow bounded to one TID visit window (at most 16 MiB) */
	slices = palloc((Size) cap * sizeof(SiftCopySlice));
	for (int i = 0; i < n; i++)
	{
		uint64		off = sorted[i].off,
					len = sorted[i].len;
		uint32		done = 0;

		while (len > 0)
		{
			uint64		page = SIFT_PAYLOAD_PAGE(off),
						in_page = SIFT_PAYLOAD_OFF(off),
						k = Min(len, SIFT_PAGE_PAYLOAD - in_page);

			if (nreqs == 0 || reqs[nreqs - 1].logical_page != page)
				reqs[nreqs++] = (SiftBlockReq) {.blkno = sift_part_page_block(part, page),.logical_page = (uint32) page,.slice_first = nslices};
			reqs[nreqs - 1].slice_count++;
			slices[nslices++] = (SiftCopySlice) {.page_off = (uint16) in_page,.len = (uint16) k,.dst_off = sorted[i].dst_off + done};
			off += k;
			len -= k;
			done += k;
		}
	}
	if (nreqs <= 1)
	{
		pfree(sorted);
		pfree(reqs);
		pfree(slices);
		sift_part_read_ranges(rel, part, ranges, n, dst_base, mode);
		return;
	}
	bas = sift_maint_ring != NULL ? sift_maint_ring : GetAccessStrategyWithSize(BAS_BULKREAD, SIFT_TID_VISIT_RING_KB);
	st = (VisitStreamCtx) {.reqs = reqs,.nreqs = nreqs,.cursor = 0};
	rs = use_stream
		? read_stream_begin_relation(READ_STREAM_FULL | READ_STREAM_MAINTENANCE | READ_STREAM_SEQUENTIAL | SIFT_READ_STREAM_BATCHING,
									 bas, rel, MAIN_FORKNUM, visit_stream_cb, &st, sizeof(SiftIoBufMeta))
		: NULL;
	for (;;)
	{
		Buffer		buf;
		SiftIoBufMeta meta;
		const SiftBlockReq *r;

		if (rs != NULL)
		{
			void	   *per_buf = NULL;

			buf = read_stream_next_buffer(rs, &per_buf);
			if (!BufferIsValid(buf))
				break;
			meta = *(SiftIoBufMeta *) per_buf;
		}
		else
		{
			if (st.cursor >= st.nreqs)
				break;
			meta = (SiftIoBufMeta) {.req_idx = st.cursor,.blkno = st.reqs[st.cursor].blkno};
			st.cursor++;
			buf = ReadBufferExtended(rel, MAIN_FORKNUM, meta.blkno, RBM_NORMAL, bas);
		}
		LockBuffer(buf, BUFFER_LOCK_SHARE);
		sift_page_expect(rel, BufferGetPage(buf), meta.blkno, SIFT_PT_DATA, part->hdr.part_gen, part->hdr.part_id);
		r = &reqs[meta.req_idx];
		for (uint32 s = r->slice_first; s < r->slice_first + r->slice_count; s++)
			memcpy(dst_base + slices[s].dst_off, SiftPageGetData(BufferGetPage(buf)) + slices[s].page_off, slices[s].len);
		UnlockReleaseBuffer(buf);
	}
	if (rs != NULL)
		read_stream_end(rs);
	if (bas != NULL && bas != sift_maint_ring)
		FreeAccessStrategy(bas);
	pfree(sorted);
	pfree(reqs);
	pfree(slices);
}

/* The _tid column of granules [g0, g0 + n): windows of granules, each one stream of the blocks of exactly their headers and _tid chunks */
void
sift_part_visit_tids(Relation rel, const SiftPart *part, const SiftGranuleDesc *dir, uint32 g0, uint32 n,
					 SiftIoMode mode, SiftGranuleTidsVisit visit, void *arg)
{
	const SiftSecDirEntry *gs = sift_part_section(part, SEC_GRANULES);
	const uint32 *ends = n > 0 ? sift_part_tid_ends(rel, part) : NULL;
	uint64		tids[SIFT_GRANULE_ROWS];

	for (uint32 w0 = 0; w0 < n;)
	{
		uint32		wn = 0;
		Size		total = 0;
		SiftByteRange *ranges;
		char	   *buf;

		while (w0 + wn < n && wn < SIFT_TID_VISIT_BATCH_GRANULES)
		{
			uint32		g = g0 + w0 + wn,
						end = tid_span(rel, part, gs, &dir[g], g, ends[g]);

			if (wn > 0 && total + end > SIFT_TID_VISIT_BATCH_BYTES)
				break;
			total += end;
			wn++;
		}
		/* check-memory: allow bounded to SIFT_TID_VISIT_BATCH_GRANULES */
		ranges = palloc((Size) wn * sizeof(SiftByteRange));
		/* check-memory: allow bounded to SIFT_TID_VISIT_BATCH_BYTES */
		buf = palloc(total);
		total = 0;
		for (uint32 i = 0; i < wn; i++)
		{
			uint32		g = g0 + w0 + i;

			ranges[i] = (SiftByteRange) {gs->off + dir[g].data_off, ends[g], (uint32) total};
			total += ends[g];
		}
		visit_read_ranges(rel, part, ranges, (int) wn, buf, mode);
		for (uint32 i = 0; i < wn; i++)
		{
			uint32		g = g0 + w0 + i;
			SiftGranuleView v = tid_view(rel, part, &dir[g], g, buf + ranges[i].dst_off, ends[g]);

			sift_granule_tids(&v, tids);
			visit(arg, g, tids, dir[g].nrows);
		}
		pfree(buf);
		pfree(ranges);
		w0 += wn;
	}
}
