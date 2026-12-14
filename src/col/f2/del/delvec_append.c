#include "core/host.h"
#include "core/bounds.h"

#include "access/transam.h"
#include "lib/stringinfo.h"

#include "col/f2/del/delvec_delta.h"
#include "core/f2/fsm/fsm.h"
#include "core/hash.h"
#include "core/page_io.h"

struct SiftDvAppend
{
	SiftDvHeaderData header;
	SiftDvCoverage cov;
	uint32		oldlen;
	bool		has_cov;
	uint32		cov_bytes;
	char		data[FLEXIBLE_ARRAY_MEMBER];	/* cov_bytes of dirty bitmap, then tail */
};

static int
mark_cmp(const void *a, const void *b)
{
	const SiftDvMark *x = a,
			   *y = b;

	if (x->granule != y->granule)
		return x->granule < y->granule ? -1 : 1;
	if (x->xmax != y->xmax)
		return x->xmax < y->xmax ? -1 : 1;
	if (x->cmax != y->cmax)
		return x->cmax < y->cmax ? -1 : 1;
	return (int) x->row - (int) y->row;
}

static void
note_xid(SiftDvHeaderData *h, TransactionId xid, FullTransactionId next)
{
	if (TransactionIdIsValid(xid))
	{
		FullTransactionId f = sift_xid_fxid_at(next, xid);

		if (!FullTransactionIdIsValid(h->xid_min) || FullTransactionIdPrecedes(f, h->xid_min))
			h->xid_min = f;
		if (FullTransactionIdFollows(f, h->xid_max))
			h->xid_max = f;
		h->flags = (h->flags | SIFT_DV_FLAG_HAS_XMAX) & ~SIFT_DV_FLAG_ALL_SETTLED;
	}
}

static bool
encode_chunks(StringInfo out, SiftDvHeaderData *h, SiftDvMark *marks, int n, uint32 room)
{
	FullTransactionId next = ReadNextFullTransactionId();
	uint16 rows[SIFT_DV_DELTA_MAX_MARKS];
	uint8 seen[SIFT_DV_BITMAP_BYTES];
	uint32 granule = UINT32_MAX;

	qsort(marks, n, sizeof(*marks), mark_cmp);
	for (int from = 0; from < n;)
	{
		SiftDvMark m = marks[from];
		int count = 0;
		uint32 bytes;

		if (m.granule != granule)
		{
			granule = m.granule;
			memset(seen, 0, sizeof(seen));
		}
		while (from < n && count < SIFT_DV_DELTA_MAX_MARKS && marks[from].granule == m.granule &&
			   marks[from].xmax == m.xmax && marks[from].cmax == m.cmax)
		{
			uint16 row = marks[from++].row;
			uint8 bit = UINT8_C(1) << (row & 7);

			Assert(row < SIFT_GRANULE_ROWS);
			if ((seen[row >> 3] & bit) != 0)
				return false;
			seen[row >> 3] |= bit;
			rows[count++] = row;
		}
		bytes = m.granule > UINT16_MAX ? SIFT_DV_CHUNK32_BYTES(count) : SIFT_DV_CHUNK_BYTES(count);
		if (out->len + bytes > room)
			return false;
		if (m.granule <= UINT16_MAX)
		{
			SiftDvDeltaChunkHdr c = {.magic = SIFT_DV_DELTA_MAGIC,.granule_id = (uint16) m.granule,.nmarks = count,
				.xmax = m.xmax,.cmax = TransactionIdIsValid(m.xmax) ? m.cmax : 0,
				.chunk_flags = TransactionIdIsValid(m.xmax) ? 0 : SIFT_DV_DELTA_SETTLED};

			appendBinaryStringInfo(out, (const char *) &c, sizeof(c));
		}
		else
		{
			SiftDvDeltaChunkHdr32 c = {.magic = SIFT_DV_DELTA_MAGIC32,.nmarks = count,.granule_id = m.granule,
				.xmax = m.xmax,.cmax = TransactionIdIsValid(m.xmax) ? m.cmax : 0,
				.chunk_flags = TransactionIdIsValid(m.xmax) ? 0 : SIFT_DV_DELTA_SETTLED};

			appendBinaryStringInfo(out, (const char *) &c, sizeof(c));
		}
		appendBinaryStringInfo(out, (const char *) rows, count * sizeof(uint16));
		if (count & 1)
			appendBinaryStringInfo(out, "\0\0", 2);
		note_xid(h, m.xmax, next);
	}
	return true;
}

static Page
tail_page(Relation rel, SiftXlog *x, const SiftPartDesc *d, uint32 p)
{
	BlockNumber blk = (BlockNumber) ((uint64) d->dv_blk + p);
	Buffer		buf = sift_blk_read(rel, blk, BUFFER_LOCK_EXCLUSIVE);

	sift_page_expect(rel, BufferGetPage(buf), blk, SIFT_PT_DELVEC, d->dv_gen, SIFT_PART_ID_ANY);
	return sift_xlog_register(x, buf, 0);
}

void
sift_dv_write_delta(Relation rel, const SiftPartDesc *d, const SiftDvAppend *append)
{
	const SiftDvHeaderData *h = &append->header;
	const uint32 oldlen = append->oldlen;
	SiftXlog	x = sift_xlog_start(rel);
	const uint32 first = SIFT_PAYLOAD_PAGE(oldlen);
	const uint32 last = SIFT_PAYLOAD_PAGE(h->stream_len - 1);
	Page		pages[MAX_GENERIC_XLOG_PAGES];
	Page		head;
	Buffer		root;

	Assert((last - first) + 1 + (first > 0) <= MAX_GENERIC_XLOG_PAGES);
	for (uint32 p = Max(first, 1); p <= last; p++)
		pages[p - first] = tail_page(rel, &x, d, p);
	root = sift_blk_read(rel, d->dv_blk, BUFFER_LOCK_EXCLUSIVE);
	sift_page_expect(rel, BufferGetPage(root), d->dv_blk, SIFT_PT_DELVEC, d->dv_gen, SIFT_PART_ID_ANY);
	Assert(((const SiftDvHeaderData *) SiftPageGetData(BufferGetPage(root)))->stream_len == oldlen);
#ifdef SIFT_TESTING
	const uint64 added = h->ndead_total - ((const SiftDvHeaderData *) SiftPageGetData(BufferGetPage(root)))->ndead_total;
#endif
	head = sift_xlog_register(&x, root, 0);
	memcpy(SiftPageGetData(head), h, sizeof(*h));
	if (append->has_cov)
	{
		memcpy(SiftPageGetData(head) + sizeof(SiftDvHeaderData), &append->cov, sizeof(SiftDvCoverage));
		if (append->cov_bytes > 0)
			memcpy(SiftPageGetData(head) + sizeof(SiftDvHeaderData) + sizeof(SiftDvCoverage),
				   append->data, append->cov_bytes);
	}
	if (first == 0)
		pages[0] = head;
	for (uint32 pos = oldlen; pos < h->stream_len;)
	{
		uint32		off = SIFT_PAYLOAD_OFF(pos);
		uint32		n = Min(h->stream_len - pos, SIFT_PAGE_PAYLOAD - off);
		Page		at = pages[SIFT_PAYLOAD_PAGE(pos) - first];

		memcpy(SiftPageGetData(at) + off, append->data + append->cov_bytes + pos - oldlen, n);
		SiftPageSetUsed(at, off + n);
		pos += n;
	}
	sift_xlog_done(&x);
#ifdef SIFT_TESTING
	sift_test_dv_appended += added;
#endif
}

SiftDvAppend *
sift_dv_prepare_delta(Relation rel, const SiftPartDesc *d, const SiftDvImage *img,
					  const SiftDvMark *marks, int n, MemoryContext cx)
{
	sift_phase_visit(sift_resource_id(table_delta_coverage, dv_prepare_delta_visits, count));
	const SiftDvHeaderData *base = sift_dv_image_header(img);
	SiftDvHeaderData h = *base;
	const uint32 oldlen = h.stream_len;
	const uint64 first = Max(1, SIFT_PAYLOAD_PAGE(oldlen));
	const uint64 limit = Min((uint64) UINT32_MAX, SIFT_PAYLOAD_BYTES(Min(d->dv_nblocks, first + MAX_GENERIC_XLOG_PAGES - 1)));
	const uint32 pad = (uint32) (INTALIGN((uint64) oldlen) - oldlen);
	StringInfoData tail;
	SiftDvMark *sorted;
	SiftDvAppend *append;
	SiftDvCoverage cov = {0};
	uint64	   *dirty = NULL;
	uint32		cov_bytes = 0;
	bool		is_v2 = sift_dv_hdr_is_v2(base);
	bool		fits;

	if (d->dv_nblocks > SIFT_FSM_MAX_EXTENT)
		return NULL;
	if (is_v2)
	{
		memcpy(&cov, (const char *) base + sizeof(SiftDvHeaderData), sizeof(cov));
		cov_bytes = (uint32) ((uint64) cov.nwords * sizeof(uint64));
		/* Multi-page coverage bitmap (> 64,384 granules) falls back to CoW rewrite */
		if (sizeof(SiftDvHeaderData) + sizeof(SiftDvCoverage) + (uint64) cov_bytes > SIFT_PAGE_PAYLOAD)
			return NULL;
	}
	if ((uint64) d->dv_blk + d->dv_nblocks > InvalidBlockNumber)
		SIFT_SEG_CORRUPT(rel, d->part_gen, "The deletion vector extent at block %u is outside the relation.", d->dv_blk);
	if ((uint64) oldlen + pad + (uint64) n * sizeof(uint16) > limit)
		return NULL;
	initStringInfo(&tail);
	appendBinaryStringInfo(&tail, "\0\0\0", pad);
	sorted = memcpy(palloc(n * sizeof(*sorted)), marks, n * sizeof(*sorted));
	fits = encode_chunks(&tail, &h, sorted, n, (uint32) (limit - oldlen));
	if (!fits)
	{
		pfree(sorted);
		pfree(tail.data);
		return NULL;
	}
	if (is_v2 && cov_bytes > 0)
	{
		dirty = palloc(cov_bytes);
		memcpy(dirty, (const char *) base + sizeof(SiftDvHeaderData) + sizeof(SiftDvCoverage), cov_bytes);
		for (int k = 0; k < n; k++)
			if (sorted[k].granule < h.ngranules)
				dirty[sorted[k].granule >> 6] |= UINT64CONST(1) << (sorted[k].granule & 63);
		cov.bitmap_crc = sift_crc32c((const char *) dirty, cov_bytes);
	}
	pfree(sorted);
	h.ndead_total += n;
	h.stream_len += tail.len;
	if ((h.flags & SIFT_DV_FLAG_DELTA_TAIL) == 0)
	{
		/* check-memory: allow the base vector copy while computing its delta-tail checksum */
		char *bytes = MemoryContextAllocHuge(CurrentMemoryContext, (Size) oldlen + pad);

		memset(bytes, 0, (Size) oldlen + pad);
		h.flags |= SIFT_DV_FLAG_DELTA_TAIL;
		h.pad = oldlen + pad;
		memcpy(bytes, base, oldlen);
		h.crc32c = sift_dvd_base_crc(bytes, h.pad);
		pfree(bytes);
	}
	append = MemoryContextAlloc(cx, offsetof(SiftDvAppend, data) + cov_bytes + tail.len);
	append->header = h;
	append->cov = cov;
	append->oldlen = oldlen;
	append->has_cov = is_v2;
	append->cov_bytes = cov_bytes;
	if (dirty != NULL)
	{
		memcpy(append->data, dirty, cov_bytes);
		pfree(dirty);
	}
	memcpy(append->data + cov_bytes, tail.data, tail.len);
	pfree(tail.data);
	return append;
}

bool
sift_dv_stream_untailed(Relation rel, BlockNumber dv_blk, uint32 *len)
{
	Buffer		buf = sift_blk_read(rel, dv_blk, BUFFER_LOCK_SHARE);
	const SiftDvHeaderData *h = (const SiftDvHeaderData *) SiftPageGetData(BufferGetPage(buf));
	const bool	untailed = (h->flags & SIFT_DV_FLAG_DELTA_TAIL) == 0;

	*len = h->stream_len;
	UnlockReleaseBuffer(buf);
	return untailed;
}
