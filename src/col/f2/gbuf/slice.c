/*
 * col/f2/gbuf/slice.c - per-column slice loading for SiftF2GranuleBuf (col/f2/gbuf/gbuf.h):
 * reads the granule header plus only requested column chunks into individual per-column buffers
 * in gb->cx, avoiding monolithic palloc(gd->data_len) that trips PostgreSQL's 1 GiB MaxAllocSize
 * limit on wide tables (100-500+ columns).
 */
#include "postgres.h"

#include "utils/memutils.h"

#include "col/f2/gbuf/int.h"
#include "core/page.h"
#include "core/page_io.h"

#define SIFT_GBUF_SLICE_BATCH_BYTES	(4U << 20)
#define SIFT_GBUF_SLICE_STACK_N		16

typedef struct SliceReq
{
	int			chunk;
	uint32		off;
	uint32		len;
} SliceReq;

static int
slice_req_cmp(const void *av, const void *bv)
{
	const SliceReq *a = av,
			   *b = bv;

	return a->off < b->off ? -1 : a->off > b->off;
}

static uint32
slice_prefix_len(uint64 base, uint32 hdrlen, uint32 data_len)
{
	return hdrlen + Min(data_len - hdrlen, SIFT_PAGE_PAYLOAD - SIFT_PAYLOAD_OFF(base + hdrlen - 1) - 1);
}

static uint64
read_slice_batch(Relation rel, const SiftPart *part, SiftF2GranuleBuf *gb, const SliceReq *reqs, int n)
{
	uint64		total_read = 0;

	if (n == 1)
	{
		const SliceReq *r = &reqs[0];
		char	   *buf = MemoryContextAlloc(gb->cx, r->len);
		uint32		have = r->off < gb->prefix_len ? Min(r->len, gb->prefix_len - r->off) : 0;

		if (have > 0)
			memcpy(buf, gb->rec + r->off, have);
		if (have < r->len)
		{
			if (gb->maint_io)
			{
				SiftByteRange one = {.off = gb->gran_base + r->off + have, .len = r->len - have, .dst_off = 0};

				sift_part_read_ranges(rel, part, &one, 1, buf + have, SIFT_IOS_MAINT_SEQ);
			}
			else
				sift_part_read_bytes(rel, part, gb->gran_base + r->off + have, r->len - have, buf + have);
			total_read += r->len - have;
		}
		gb->chunk_slices[r->chunk] = buf;
		return total_read;
	}

	/*
	 * Multi-chunk batch: read ranges directly into one buffer in gb->cx so chunks past prefix_len point
	 * straight into it with zero staging copy or double allocation.
	 */
	{
		SiftByteRange ranges_s[SIFT_GBUF_SLICE_STACK_N];
		uint32		have_s[SIFT_GBUF_SLICE_STACK_N];
		uint32		dst_off_s[SIFT_GBUF_SLICE_STACK_N];
		SiftByteRange *ranges = n <= SIFT_GBUF_SLICE_STACK_N ? ranges_s : palloc(sizeof(SiftByteRange) * n);
		uint32	   *have = n <= SIFT_GBUF_SLICE_STACK_N ? have_s : palloc(sizeof(uint32) * n);
		uint32	   *dst_off = n <= SIFT_GBUF_SLICE_STACK_N ? dst_off_s : palloc(sizeof(uint32) * n);
		int			nr = 0;
		uint32		stage_len = 0;
		uint64		read_bytes = 0;
		char	   *stage = NULL;

		for (int i = 0; i < n; i++)
		{
			have[i] = reqs[i].off < gb->prefix_len ? Min(reqs[i].len, gb->prefix_len - reqs[i].off) : 0;
			dst_off[i] = stage_len;
			if (have[i] < reqs[i].len)
			{
				uint32		rem = reqs[i].len - have[i];

				ranges[nr++] = (SiftByteRange) {.off = gb->gran_base + reqs[i].off + have[i],.len = rem,.dst_off = stage_len};
				stage_len = MAXALIGN(stage_len + rem);
				read_bytes += rem;
			}
		}
		if (nr > 0)
		{
			stage = MemoryContextAlloc(gb->cx, stage_len);
			sift_part_read_ranges(rel, part, ranges, nr, stage, gb->maint_io ? SIFT_IOS_MAINT_SEQ : SIFT_IOS_SELECTIVE);
			total_read = read_bytes;
		}
		for (int i = 0; i < n; i++)
		{
			if (have[i] == 0)
				gb->chunk_slices[reqs[i].chunk] = stage + dst_off[i];
			else
			{
				char	   *buf = MemoryContextAlloc(gb->cx, reqs[i].len);

				memcpy(buf, gb->rec + reqs[i].off, have[i]);
				if (have[i] < reqs[i].len)
					memcpy(buf + have[i], stage + dst_off[i], reqs[i].len - have[i]);
				gb->chunk_slices[reqs[i].chunk] = buf;
			}
		}
		if (n > SIFT_GBUF_SLICE_STACK_N)
		{
			pfree(dst_off);
			pfree(have);
			pfree(ranges);
		}
	}
	return total_read;
}

uint64
sift_f2_gbuf_ensure_chunks(Relation rel, SiftF2GranuleBuf *gb, const int *chunks, int nchunks)
{
	const SiftGranuleHeader *h;
	SliceReq	reqs_s[SIFT_GBUF_SLICE_STACK_N];
	SliceReq   *reqs;
	int			nreq = 0;
	uint64		bytes_read = 0;
	SiftPart	part;

	if (nchunks <= 0)
		return 0;
	if (gb->chunk_slices == NULL)
		return gb->lazy != NULL ? sift_lazy_granule_load(rel, gb->lazy, chunks, nchunks) : 0;
	h = gb->view.hdr;
	reqs = nchunks <= SIFT_GBUF_SLICE_STACK_N ? reqs_s : palloc(sizeof(SliceReq) * nchunks);
	for (int i = 0; i < nchunks; i++)
	{
		int			c = chunks[i];
		const SiftChunkRef *ref;
		bool		dup = false;

		if (c < 0 || (uint32) c >= gb->nchunks || gb->chunk_slices[c] != NULL)
			continue;
		ref = &h->chunks[c];
		if (ref->len == 0)
		{
			gb->chunk_slices[c] = gb->rec;
			continue;
		}
		if ((uint64) ref->off + ref->len <= gb->prefix_len)
		{
			gb->chunk_slices[c] = gb->rec + ref->off;
			continue;
		}
		for (int j = 0; j < nreq; j++)
			if (reqs[j].chunk == c)
			{
				dup = true;
				break;
			}
		if (!dup)
			reqs[nreq++] = (SliceReq) {.chunk = c,.off = ref->off,.len = ref->len};
	}
	if (nreq == 0)
	{
		if (reqs != reqs_s)
			pfree(reqs);
		return 0;
	}
	if (nreq > 1)
		qsort(reqs, nreq, sizeof(SliceReq), slice_req_cmp);
	part = *gb->pin->part;
	sift_part_set_read_page(&part, NULL, 0);
	for (int from = 0; from < nreq;)
	{
		uint64		batch = reqs[from].len;
		int			to = from + 1;

		while (to < nreq && batch + reqs[to].len <= SIFT_GBUF_SLICE_BATCH_BYTES)
			batch += reqs[to++].len;
		bytes_read += read_slice_batch(rel, &part, gb, reqs + from, to - from);
		from = to;
	}
	if (reqs != reqs_s)
		pfree(reqs);
	return bytes_read;
}

SiftF2GranuleBuf *
sift_f2_gbuf_load_maint(Relation rel, SiftF2GranuleBuf *gb)
{
	int		   *chunks = palloc(sizeof(int) * gb->nchunks);

	gb->maint_io = true;
	for (uint32 c = 0; c < gb->nchunks; c++)
		chunks[c] = (int) c;
	(void) sift_f2_gbuf_ensure_chunks(rel, gb, chunks, (int) gb->nchunks);
	pfree(chunks);
	return gb;
}

void
sift_f2_gbuf_init_sliced(Relation rel, SiftF2GranuleBuf *gb, const bool *want, bool load_chunks)
{
	SiftPart	part = *gb->pin->part;
	const SiftSecDirEntry *gs = sift_part_section(gb->pin->part, SEC_GRANULES);
	uint32		nchunks = (uint32) gb->pin->part->hdr.ncols + 1;
	uint32		hdrlen = (uint32) (offsetof(SiftGranuleHeader, chunks) + (Size) nchunks * sizeof(SiftChunkRef));
	uint64		base;
	uint32		prefix;
	char	   *hdr_buf;

	/* Keep the metadata page available across granule reads. */
	sift_part_set_read_page(&part, NULL, 0);
	if (gs == NULL || (uint64) gb->gdesc.data_off + gb->gdesc.data_len > gs->len || hdrlen > gb->gdesc.data_len)
		SIFT_SEG_CORRUPT(rel, gb->pin->part->hdr.part_gen, "Granule %u of the part is outside its section.", gb->granule_id);
	base = gs->off + gb->gdesc.data_off;
	prefix = (part.remote == NULL && part.wide == NULL) ? slice_prefix_len(base, hdrlen, gb->gdesc.data_len) : hdrlen;
	hdr_buf = palloc(prefix);
	sift_part_read_bytes(rel, &part, base, prefix, hdr_buf);
	gb->rec = hdr_buf;
	gb->nchunks = nchunks;
	gb->prefix_len = prefix;
	gb->gran_base = base;
	gb->chunk_slices = palloc0(sizeof(char *) * nchunks);
	gb->view = sift_granule_open_part(rel, gb->pin->part, hdr_buf, gb->gdesc.data_len, &gb->gdesc);
	gb->view.chunks = (const char *const *) gb->chunk_slices;
	if (load_chunks)
	{
		int		   *chunks = palloc(sizeof(int) * nchunks);
		int			nc = 0;

		chunks[nc++] = SIFT_COL_TID_IDX;
		for (uint32 c = 1; c < nchunks; c++)
			if (want == NULL || want[c - 1])
				chunks[nc++] = (int) c;
		(void) sift_f2_gbuf_ensure_chunks(rel, gb, chunks, nc);
		pfree(chunks);
	}
}
