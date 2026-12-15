/*
 * col/f2/part/wide_write.c - Format 2.1 WAL-logged wide column-stream part writer.
 *
 * Pass 1 streams each column's chunks into 64 KB compressed blocks spilled to a single
 * ResourceOwner-managed PG BufFile (never buffering an entire part in RAM). Pass 2
 * allocates exact PG extents and streams every contiguous column stream and the CRC32C
 * footer index into WAL-logged SIFT_PT_DATA pages via SiftPartBulkWriter / SiftBulkRun.
 */
#include "core/host.h"

#include "miscadmin.h"
#include "storage/buffile.h"

#include "col/codec/codec.h"
#include "col/compress.h"
#include "col/f2/part/wide_int.h"
#include "col/granule/granule.h"
#include "core/alloc_simd.h"
#include "core/errctx.h"
#include "core/f2/bulk_io.h"
#include "core/f2/bulk_run.h"
#include "core/f2/extent.h"
#include "core/f2/fsm/fsm.h"
#include "core/limits.h"
#include "core/memtrack.h"
#include "core/page_io.h"
#include "core/tempfile.h"

#define SIFT_WIDE_MEM_SPOOL_BYTES	(UINT64CONST(16) << 20)

typedef struct WideSpool
{
	BufFile    *file;
	char	   *mem;
	Size		len;
	Size		cap;
	Size		mem_limit;
} WideSpool;

static void
wide_spool_write(WideSpool *sp, const void *src, uint32 len, int *fileno, off_t *off)
{
	if (sp->file != NULL)
	{
		BufFileTell(sp->file, fileno, off);
		BufFileWrite(sp->file, src, len);
		return;
	}
	if (sp->len + len > sp->mem_limit && temp_file_limit != 0)
	{
		sp->file = BufFileCreateTemp(false);
		if (sp->len > 0)
			BufFileWrite(sp->file, sp->mem, sp->len);
		if (sp->mem != NULL)
		{
			pfree(sp->mem);
			sp->mem = NULL;
			sp->cap = 0;
		}
		BufFileTell(sp->file, fileno, off);
		BufFileWrite(sp->file, src, len);
		return;
	}
	*fileno = 0;
	*off = (off_t) sp->len;
	if (sp->len + len > sp->cap)
	{
		Size		ncap = sp->cap ? sp->cap : 65536;
		Size		need = sp->len + len;

		if (need > MaxAllocSize)
			ereport(ERROR, (errcode(ERRCODE_CONFIGURATION_LIMIT_EXCEEDED),
							errmsg("wide part temporary spool buffer exceeds maximum allocation size")));
		while (ncap < need && ncap < MaxAllocSize / 2)
			ncap *= 2;
		if (ncap < need)
			ncap = need;
		if (temp_file_limit != 0)
			ncap = Min(ncap, sp->mem_limit);
		sp->mem = sp->mem ? repalloc(sp->mem, ncap) : palloc(ncap);
		sp->cap = ncap;
	}
	memcpy(sp->mem + sp->len, src, len);
	sp->len += len;
}

static void
wide_spool_read(WideSpool *sp, int fileno, off_t off, void *dst, uint32 len)
{
	if (sp->file != NULL)
	{
		SIFT_INVARIANT(BufFileSeek(sp->file, fileno, off, SEEK_SET) == 0,
					   "sift: could not seek wide stream temp BufFile");
		BufFileReadExact(sp->file, dst, len);
		return;
	}
	memcpy(dst, sp->mem + off, len);
}

typedef struct WideTmpBlock
{
	int			fileno;
	off_t		tmp_off;
	SiftWideBlockDesc bd;
} WideTmpBlock;

typedef struct WideStreamWriter
{
	uint32		stream_id;
	uint64		raw_bytes;
	uint64		payload_len;
	uint64		disk_bytes;
	char	   *raw_buf;
	uint32		raw_len;
	uint32		raw_cap;
	bool		compress_block;
	WideTmpBlock *blocks;
	uint32		nblocks;
	uint32		blocks_cap;
} WideStreamWriter;

static void
wsw_init(WideStreamWriter *w, uint32 stream_id)
{
	memset(w, 0, sizeof(*w));
	w->stream_id = stream_id;
}

static void
wsw_flush_block(WideStreamWriter *w, WideSpool *tmp, char *comp_buf, Size comp_cap)
{
	const void *src = w->raw_buf;
	uint32		store_len = w->raw_len;
	uint16		alg = SIFT_CC_ALG_NONE;
	int			fileno = 0;
	off_t		off = 0;

	if (w->raw_len == 0)
		return;
	if (w->compress_block && w->raw_len >= 128 && sift_colz_available(SIFT_CC_ALG_LZ4))
	{
		Size		clen = sift_colz_compress(SIFT_CC_ALG_LZ4, 1, w->raw_buf, w->raw_len, comp_buf, comp_cap);

		if (clen > 0 && clen + 16 < w->raw_len)
		{
			src = comp_buf;
			store_len = (uint32) clen;
			alg = SIFT_CC_ALG_LZ4;
		}
	}
	if (w->nblocks == w->blocks_cap)
	{
		const uint32 cap = w->blocks_cap ? w->blocks_cap * 2 : 4;

		sift_regrow_safe(CurrentMemoryContext, w->blocks, w->blocks_cap, cap, sizeof(WideTmpBlock));
	}
	wide_spool_write(tmp, src, store_len, &fileno, &off);
	w->blocks[w->nblocks++] = (WideTmpBlock) {
		.fileno = fileno,
		.tmp_off = off,
		.bd = {
			.file_off = w->payload_len,
			.comp_len = store_len,
			.raw_len = w->raw_len,
			.crc32c = sift_crc32c(src, store_len),
			.alg = alg,
			.flags = 0
		}
	};
	w->payload_len += store_len;
	w->raw_len = 0;
	w->compress_block = false;
}

static void
wsw_append(WideStreamWriter *w, WideSpool *tmp, char *comp_buf, Size comp_cap, const void *data, uint64 len, bool compressed)
{
	const char *p = data;

	while (len > 0)
	{
		uint32		take = (uint32) Min(len, (uint64) (SIFT_WIDE_BLOCK_SIZE - w->raw_len));
		uint32		need = w->raw_len + take;

		if (need > w->raw_cap)
		{
			uint32		ncap = w->raw_cap ? w->raw_cap : 4096;

			while (ncap < need && ncap < SIFT_WIDE_BLOCK_SIZE)
				ncap = Min(SIFT_WIDE_BLOCK_SIZE, ncap * 2);
			w->raw_buf = w->raw_buf ? repalloc(w->raw_buf, ncap) : palloc(ncap);
			w->raw_cap = ncap;
		}
		memcpy(w->raw_buf + w->raw_len, p, take);
		w->raw_len += take;
		w->compress_block |= !compressed;
		w->raw_bytes += take;
		p += take;
		len -= take;
		if (w->raw_len == SIFT_WIDE_BLOCK_SIZE)
			wsw_flush_block(w, tmp, comp_buf, comp_cap);
	}
}

static uint64
wsw_finalize(WideStreamWriter *w, WideSpool *tmp, char *comp_buf, Size comp_cap, SiftWideStreamHdr *hdr_out)
{
	uint64		data_base;

	wsw_flush_block(w, tmp, comp_buf, comp_cap);
	if (w->raw_buf != NULL)
	{
		pfree(w->raw_buf);
		w->raw_buf = NULL;
		w->raw_cap = 0;
	}
	if (w->raw_bytes == 0)
	{
		memset(hdr_out, 0, sizeof(*hdr_out));
		return 0;
	}
	data_base = sizeof(SiftWideStreamHdr) + (uint64) w->nblocks * sizeof(SiftWideBlockDesc);
	for (uint32 i = 0; i < w->nblocks; i++)
		w->blocks[i].bd.file_off += data_base;
	w->disk_bytes = data_base + w->payload_len;
	*hdr_out = (SiftWideStreamHdr) {
		.magic = SIFT_WIDE_STREAM_MAGIC,
		.version = SIFT_WIDE_FORMAT_VER,
		.stream_id = w->stream_id,
		.block_size = SIFT_WIDE_BLOCK_SIZE,
		.nblocks = w->nblocks,
		.crc32c = 0,
		.raw_bytes = w->raw_bytes,
		.disk_bytes = w->disk_bytes
	};
	{
		pg_crc32c	scrc;

		INIT_CRC32C(scrc);
		COMP_CRC32C(scrc, hdr_out, sizeof(*hdr_out));
		for (uint32 i = 0; i < w->nblocks; i++)
			COMP_CRC32C(scrc, &w->blocks[i].bd, sizeof(SiftWideBlockDesc));
		FIN_CRC32C(scrc);
		hdr_out->crc32c = scrc;
	}
	return w->disk_bytes;
}

typedef struct WidePageEmitter
{
	Relation	rel;
	const SiftPartIn *in;
	const SiftExtent *ext;
	int			next;
	int			ext_i;
	uint32		blk_i;
	SiftPartBulkWriter bw;
	SiftBulkRun *run;
	char		buf[SIFT_PAGE_PAYLOAD];
	uint32		used;
} WidePageEmitter;

static void
wpe_flush_page(WidePageEmitter *e)
{
	BlockNumber blk;
	bool		fresh;
	Page		pg;

	if (e->used == 0)
		return;
	while (e->ext_i < e->next && e->blk_i >= e->ext[e->ext_i].nblocks)
	{
		e->ext_i++;
		e->blk_i = 0;
	}
	SIFT_INVARIANT(e->ext_i < e->next, "sift: wide page emitter ran out of allocated extents");
	blk = e->ext[e->ext_i].start + e->blk_i++;
	fresh = e->run != NULL && sift_bulk_run_fresh(e->run, blk);
	pg = fresh ? sift_bulk_run_page(e->run) : sift_bulk_page(&e->bw, blk);
	sift_page_init_part(pg, SIFT_PT_DATA, e->in->part_gen, e->in->part_id);
	memcpy(SiftPageGetData(pg), e->buf, e->used);
	if (e->used < SIFT_PAGE_PAYLOAD)
		memset(SiftPageGetData(pg) + e->used, 0, SIFT_PAGE_PAYLOAD - e->used);
	SiftPageSetUsed(pg, e->used);
	if (fresh)
		sift_bulk_run_write(e->run, blk, pg);
	e->used = 0;
}

static void
wpe_write(WidePageEmitter *e, const void *data, uint64 len)
{
	const char *p = data;

	while (len > 0)
	{
		uint32		take = (uint32) Min(len, (uint64) (SIFT_PAGE_PAYLOAD - e->used));

		memcpy(e->buf + e->used, p, take);
		e->used += take;
		p += take;
		len -= take;
		if (e->used == SIFT_PAGE_PAYLOAD)
			wpe_flush_page(e);
	}
}

static void
wpe_emit_stream(WidePageEmitter *e, WideSpool *tmp, const WideStreamWriter *w, const SiftWideStreamHdr *hdr, char *io_buf)
{
	if (w->disk_bytes == 0)
		return;
	wpe_write(e, hdr, sizeof(*hdr));
	for (uint32 i = 0; i < w->nblocks; i++)
		wpe_write(e, &w->blocks[i].bd, sizeof(SiftWideBlockDesc));
	for (uint32 i = 0; i < w->nblocks; i++)
	{
		CHECK_FOR_INTERRUPTS();
		wide_spool_read(tmp, w->blocks[i].fileno, w->blocks[i].tmp_off, io_buf, w->blocks[i].bd.comp_len);
		wpe_write(e, io_buf, w->blocks[i].bd.comp_len);
	}
}

static const SiftSecInput *
find_sec_in(const SiftSecInput *secs, int nsec, uint16 tag, int *idx_out)
{
	for (int i = 0; i < nsec; i++)
		if (secs[i].tag == tag)
		{
			if (idx_out)
				*idx_out = i;
			return &secs[i];
		}
	return NULL;
}

bool
sift_wide_should_write(Relation rel, const SiftPartIn *in, const SiftSecInput *secs, int nsec,
					   uint16 hdr_ver, bool inline_stream, uint64 stream_bytes)
{
	const SiftSecInput *gdir, *grans;

	if (hdr_ver < SIFT_PARTHDR_VERSION_2_1 || inline_stream || stream_bytes == 0)
		return false;
	if ((in->flags & SIFT_PART_FLAG_SCOPE) != 0 || in->ngranules == 0 || in->ncols == 0)
		return false;
	if ((in->fmt21_flags & SIFT_PART_F21_WIDE) == 0 &&
		(in->level < 1 || in->ncols < sift_limit(wide_part_min_cols, SIFT_WIDE_MIN_COLS)))
		return false;
	gdir = find_sec_in(secs, nsec, SEC_GRANULE_DIR, NULL);
	grans = find_sec_in(secs, nsec, SEC_GRANULES, NULL);
	if (gdir == NULL || grans == NULL || gdir->fill != NULL || grans->inline_in_header)
		return false;
	return gdir->len == (uint64) in->ngranules * sizeof(SiftGranuleDesc);
}

static int
chunk_loc_cmp(const void *a, const void *b)
{
	uint32		x = ((const SiftWideChunkLoc *) a)->virt_off;
	uint32		y = ((const SiftWideChunkLoc *) b)->virt_off;

	return x < y ? -1 : x > y;
}

static int
nongran_cmp(const void *a, const void *b)
{
	uint64		x = ((const SiftWideNonGranSeg *) a)->virt_off;
	uint64		y = ((const SiftWideNonGranSeg *) b)->virt_off;

	return x < y ? -1 : x > y;
}

static void
insert_wide_sec(SiftSecInput *secs, SiftSecDirEntry *dir, int *nsec, uint32 *inline_bytes, const SiftWideMeta *meta)
{
	int			n = *nsec,
				pos = n;

	for (int i = 0; i < n; i++)
		if (secs[i].tag > SEC_WIDE_STREAMS)
		{
			pos = i;
			break;
		}
	if (pos < n)
	{
		memmove(&secs[pos + 1], &secs[pos], (Size) (n - pos) * sizeof(SiftSecInput));
		memmove(&dir[pos + 1], &dir[pos], (Size) (n - pos) * sizeof(SiftSecDirEntry));
	}
	secs[pos] = (SiftSecInput) {.tag = SEC_WIDE_STREAMS, .flags = SIFT_SEC_FLAG_REQUIRED, .data = meta, .len = sizeof(SiftWideMeta), .inline_in_header = true};
	dir[pos] = (SiftSecDirEntry) {.tag = SEC_WIDE_STREAMS, .flags = SIFT_SEC_FLAG_REQUIRED | SIFT_SEC_FLAG_INLINE, .crc32c = sift_crc32c(meta, sizeof(SiftWideMeta)), .off = *inline_bytes, .len = sizeof(SiftWideMeta)};
	*inline_bytes += MAXALIGN(sizeof(SiftWideMeta));
	*nsec = n + 1;
}

bool
sift_wide_write(Relation rel, SiftPartIn *in, SiftSecInput *secs, SiftSecDirEntry *dir,
				int *nsec, uint32 *inline_bytes, uint64 stream_bytes, uint64 chunk,
				SiftExtent *volatile *ext_out, volatile int *next_out, volatile int *taken_out,
				volatile BlockNumber *extlist_out, volatile uint32 *ninline_out, SiftWideMeta *meta_out)
{
	int			gdir_idx = -1,
				gran_idx = -1;
	const SiftSecInput *gdir_sec = find_sec_in(secs, *nsec, SEC_GRANULE_DIR, &gdir_idx);
	const SiftSecInput *gran_sec = find_sec_in(secs, *nsec, SEC_GRANULES, &gran_idx);
	const SiftGranuleDesc *gdir = (const SiftGranuleDesc *) gdir_sec->data;
	uint32		nstreams = (uint32) in->ncols + 1;
	uint32		ng = in->ngranules;
	WideStreamWriter hdr_w;
	WideStreamWriter *col_w;
	SiftWideStreamHdr *shdrs;
	SiftWideStreamLoc *slocs;
	SiftWideNonGranSeg *nongran;
	uint32		n_nongran = 0;
	SiftWideGranIdx *gidx;
	SiftWideChunkLoc *chunks = NULL;
	uint32		n_chunks = 0,
				chunks_cap = 0;
	SiftWideAdaptiveMark *marks;
	uint32		n_marks = 0,
				mark_first_g = 0;
	uint64		cum_bytes = 0,
				mark_bytes = 0,
				row_cursor = 0,
				phys_cursor = 0,
				idx_phys_off,
				idx_phys_len,
				phys_bytes;
	char	   *gbuf = NULL;
	uint64		gbuf_cap = 0;
	Size		comp_cap = Max((Size) SIFT_WIDE_BLOCK_SIZE + 1024, sift_colz_bound(SIFT_CC_ALG_LZ4, SIFT_WIDE_BLOCK_SIZE));
	char	   *comp_buf;
	pg_crc32c	gran_crc;
	Size		budget = sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 8);
	const uint32 holdoff = InterruptHoldoffCount;
	volatile bool admitted = false;
	MemoryContext scratch = sift_mem_allocset_create(CurrentMemoryContext, "sift wide write");
	MemoryContext old = MemoryContextSwitchTo(scratch);
	WideSpool  *spool = palloc0(sizeof(*spool));
	WidePageEmitter *wpe = palloc0(sizeof(*wpe));

	sift_bulk_begin(&wpe->bw, rel);
	PG_TRY();
	{
		WideIdxHdr	ih;
		pg_crc32c	icrc;
		uint64		npages;
		bool		pre_extended;
		uint32		fixed,
					ninline;

		spool->mem_limit = Min(SIFT_WIDE_MEM_SPOOL_BYTES, budget);
		if (stream_bytes > SIFT_WIDE_MEM_SPOOL_BYTES && temp_file_limit != 0)
			spool->file = BufFileCreateTemp(false);
		comp_buf = palloc(comp_cap);
		wsw_init(&hdr_w, SIFT_WIDE_STREAM_HDR);
		col_w = palloc0((Size) nstreams * sizeof(WideStreamWriter));
		for (uint32 c = 0; c < nstreams; c++)
			wsw_init(&col_w[c], c);
		shdrs = palloc0((Size) (nstreams + 1) * sizeof(SiftWideStreamHdr));
		slocs = palloc0((Size) (nstreams + 1) * sizeof(SiftWideStreamLoc));
		nongran = palloc0((Size) Max(*nsec, 1) * sizeof(SiftWideNonGranSeg));
		gidx = palloc0((Size) ng * sizeof(SiftWideGranIdx));
		marks = palloc0((Size) (ng + 1) * sizeof(SiftWideAdaptiveMark));

		/* Pass 1a: stream non-granule sections into hdr_w -> BufFile */
		for (int i = 0; i < *nsec; i++)
		{
			if (secs[i].inline_in_header || i == gran_idx || secs[i].len == 0)
				continue;
			nongran[n_nongran++] = (SiftWideNonGranSeg) {dir[i].off, secs[i].len, hdr_w.raw_bytes};
			if (secs[i].fill == NULL)
				wsw_append(&hdr_w, spool, comp_buf, comp_cap, secs[i].data, secs[i].len, false);
			else
			{
				pg_crc32c	scrc;
				char	   *fbuf = palloc(SIFT_WIDE_BLOCK_SIZE);

				INIT_CRC32C(scrc);
				for (uint64 off = 0; off < secs[i].len;)
				{
					uint64		take = Min(secs[i].len - off, (uint64) SIFT_WIDE_BLOCK_SIZE);

					MemoryContextSwitchTo(old);
					secs[i].fill(secs[i].fill_arg, off, take, fbuf);
					MemoryContextSwitchTo(scratch);
					COMP_CRC32C(scrc, fbuf, take);
					wsw_append(&hdr_w, spool, comp_buf, comp_cap, fbuf, take, false);
					off += take;
				}
				FIN_CRC32C(scrc);
				dir[i].crc32c = (secs[i].flags & SIFT_SEC_FLAG_NO_CRC) ? 0 : scrc;
				pfree(fbuf);
			}
		}
		if (n_nongran > 1)
			qsort(nongran, n_nongran, sizeof(SiftWideNonGranSeg), nongran_cmp);

		/* Pass 1b: stream granules into hdr_w + per-column streams -> BufFile */
		INIT_CRC32C(gran_crc);
		for (uint32 g = 0; g < ng; g++)
		{
			const SiftGranuleDesc *gd = &gdir[g];
			const char *rec;
			const SiftGranuleHeader *gh;
			uint32		hdr_len,
						g_chunk_base = n_chunks,
						g_stored = 0;

			CHECK_FOR_INTERRUPTS();
			if (gran_sec->fill == NULL)
				rec = (const char *) gran_sec->data + gd->data_off;
			else
			{
				if (gbuf_cap < gd->data_len)
				{
					/* check-memory: allow one granule record, bounded by its rows */
					gbuf = gbuf ? repalloc_huge(gbuf, gd->data_len) : MemoryContextAllocHuge(scratch, gd->data_len);
					gbuf_cap = gd->data_len;
				}
				MemoryContextSwitchTo(old);
				gran_sec->fill(gran_sec->fill_arg, gd->data_off, gd->data_len, gbuf);
				MemoryContextSwitchTo(scratch);
				if (!(gran_sec->flags & SIFT_SEC_FLAG_NO_CRC))
					COMP_CRC32C(gran_crc, gbuf, gd->data_len);
				rec = gbuf;
			}
			gh = (const SiftGranuleHeader *) rec;
			hdr_len = (uint32) (offsetof(SiftGranuleHeader, chunks) + (Size) gh->nchunks * sizeof(SiftChunkRef));
			if (hdr_len > gd->data_len || gh->nchunks > nstreams)
				SIFT_SEG_CORRUPT(rel, in->part_gen, "Wide write: granule %u header invalid (%u > %u).", g, hdr_len, gd->data_len);
			gidx[g] = (SiftWideGranIdx) {dir[gran_idx].off + gd->data_off, hdr_w.raw_bytes, gd->data_len, hdr_len, g_chunk_base, 0};
			wsw_append(&hdr_w, spool, comp_buf, comp_cap, rec, hdr_len, false);
			for (uint32 c = 0; c < gh->nchunks; c++)
			{
				const SiftChunkRef *cr = &gh->chunks[c];

				if (cr->len == 0)
					continue;
				if ((uint64) cr->off + cr->len > gd->data_len)
					SIFT_SEG_CORRUPT(rel, in->part_gen, "Wide write: granule %u chunk %u out of bounds.", g, c);
				if (n_chunks == chunks_cap)
				{
					chunks_cap = chunks_cap ? Min((uint32) (MaxAllocSize / sizeof(SiftWideChunkLoc)), chunks_cap * 2) : Max(ng * 4, 64);
					chunks = chunks ? repalloc(chunks, (Size) chunks_cap * sizeof(SiftWideChunkLoc))
						: MemoryContextAlloc(scratch, (Size) chunks_cap * sizeof(SiftWideChunkLoc));
				}
				chunks[n_chunks++] = (SiftWideChunkLoc) {cr->off, cr->len, col_w[c].raw_bytes, (uint16) c, 0, 0};
				wsw_append(&col_w[c], spool, comp_buf, comp_cap, rec + cr->off, cr->len, (cr->flags & SIFT_CHUNK_COMPRESSED) != 0);
				g_stored++;
			}
			for (uint32 i = 1; i < g_stored; i++)
			{
				SiftWideChunkLoc key = chunks[g_chunk_base + i];
				uint32		j = i;

				while (j > 0 && chunk_loc_cmp(&chunks[g_chunk_base + j - 1], &key) > 0)
				{
					chunks[g_chunk_base + j] = chunks[g_chunk_base + j - 1];
					j--;
				}
				chunks[g_chunk_base + j] = key;
			}
			gidx[g].nchunks_stored = g_stored;
			cum_bytes += gd->data_len;
			mark_bytes += gd->data_len;
			if (mark_bytes >= SIFT_WIDE_DEFAULT_GRANULE_BYTES || g + 1 == ng)
			{
				marks[n_marks++] = (SiftWideAdaptiveMark) {row_cursor, cum_bytes, mark_first_g, (g - mark_first_g) + 1};
				mark_first_g = g + 1;
				mark_bytes = 0;
			}
			row_cursor += gd->nrows;
		}
		if (gran_sec->fill != NULL)
		{
			FIN_CRC32C(gran_crc);
			dir[gran_idx].crc32c = (gran_sec->flags & SIFT_SEC_FLAG_NO_CRC) ? 0 : gran_crc;
		}
		if (gbuf != NULL)
		{
			pfree(gbuf);
			gbuf = NULL;
		}

		/* Finalize stream headers & compute exact contiguous physical layout */
		slocs[0] = (SiftWideStreamLoc) {phys_cursor, wsw_finalize(&hdr_w, spool, comp_buf, comp_cap, &shdrs[0])};
		phys_cursor += slocs[0].phys_len;
		for (uint32 c = 0; c < nstreams; c++)
		{
			slocs[c + 1] = (SiftWideStreamLoc) {phys_cursor, wsw_finalize(&col_w[c], spool, comp_buf, comp_cap, &shdrs[c + 1])};
			phys_cursor += slocs[c + 1].phys_len;
		}
		idx_phys_off = phys_cursor;
		idx_phys_len = sizeof(WideIdxHdr) + (uint64) (nstreams + 1) * sizeof(SiftWideStreamLoc) +
			(uint64) n_nongran * sizeof(SiftWideNonGranSeg) + (uint64) ng * sizeof(SiftWideGranIdx) +
			(uint64) n_chunks * sizeof(SiftWideChunkLoc) + (uint64) n_marks * sizeof(SiftWideAdaptiveMark);
		phys_bytes = idx_phys_off + idx_phys_len;

		ih = (WideIdxHdr) {
			.magic = SIFT_WIDE_IDX_MAGIC,
			.version = SIFT_WIDE_FORMAT_VER,
			.ngranules = ng,
			.nstreams = nstreams,
			.n_nongran = n_nongran,
			.n_chunks = n_chunks,
			.n_marks = n_marks
		};
		INIT_CRC32C(icrc);
		COMP_CRC32C(icrc, &ih, sizeof(ih));
		COMP_CRC32C(icrc, slocs, (Size) (nstreams + 1) * sizeof(SiftWideStreamLoc));
		if (n_nongran > 0)
			COMP_CRC32C(icrc, nongran, (Size) n_nongran * sizeof(*nongran));
		if (ng > 0)
			COMP_CRC32C(icrc, gidx, (Size) ng * sizeof(*gidx));
		if (n_chunks > 0)
			COMP_CRC32C(icrc, chunks, (Size) n_chunks * sizeof(*chunks));
		if (n_marks > 0)
			COMP_CRC32C(icrc, marks, (Size) n_marks * sizeof(*marks));
		FIN_CRC32C(icrc);
		ih.crc32c = icrc;

		*meta_out = (SiftWideMeta) {
			.magic = SIFT_WIDE_META_MAGIC,
			.version = SIFT_WIDE_FORMAT_VER,
			.nstreams = nstreams,
			.ngranules = ng,
			.block_size = SIFT_WIDE_BLOCK_SIZE,
			.granule_bytes_target = SIFT_WIDE_DEFAULT_GRANULE_BYTES,
			.n_adaptive_marks = n_marks,
			.crc32c = 0,
			.idx_phys_off = idx_phys_off,
			.idx_phys_len = idx_phys_len,
			.phys_bytes = phys_bytes,
			.granules_sec_off = dir[gran_idx].off,
			.granules_sec_len = gran_sec->len,
			.stream_bytes = stream_bytes
		};
		meta_out->crc32c = sift_crc32c(meta_out, sizeof(*meta_out));

		/* Insert inline SEC_WIDE_STREAMS before sizing inline extents in SIFT_PT_PARTHDR */
		insert_wide_sec(secs, dir, nsec, inline_bytes, meta_out);
		fixed = sizeof(SiftPartHeaderData) + (uint32) (*nsec) * sizeof(SiftSecDirEntry);

		/* Pass 2: allocate WAL-logged PG extents in caller context & stream blocks sequentially */
		npages = SIFT_PAYLOAD_PAGES(phys_bytes);
		ninline = (SIFT_PAGE_PAYLOAD - fixed - *inline_bytes) / sizeof(SiftExtent);
		if (in->inline_extent_cap >= 0)
			ninline = Min(ninline, (uint32) in->inline_extent_cap);
		admitted = sift_part_admit(rel, in, npages, ninline);
		if (!admitted)
			goto close_spool;
		MemoryContextSwitchTo(old);
		*ext_out = palloc((npages + 1) * sizeof(SiftExtent));
		*next_out = 0;
		sift_part_alloc(rel, in, npages, chunk, *ext_out, next_out, taken_out, &pre_extended);
		ninline = Min(ninline, (uint32) (*next_out));
		*ninline_out = ninline;
		if ((int) ninline < *next_out)
			*extlist_out = sift_extlist_write(rel, in->part_gen, in->part_id, *ext_out + ninline, *next_out - (int) ninline);
		MemoryContextSwitchTo(scratch);

		wpe->rel = rel;
		wpe->in = in;
		wpe->ext = *ext_out;
		wpe->next = *next_out;
		wpe->run = pre_extended ? sift_bulk_run_start_fresh(rel, wpe->ext, wpe->next) : in->bulk_tail ? sift_bulk_run_begin(rel, wpe->ext, wpe->next) : NULL;
		if (wpe->run == NULL)
			sift_bulk_extend(rel, wpe->ext, wpe->next);

		wpe_emit_stream(wpe, spool, &hdr_w, &shdrs[0], comp_buf);
		for (uint32 c = 0; c < nstreams; c++)
			wpe_emit_stream(wpe, spool, &col_w[c], &shdrs[c + 1], comp_buf);
		wpe_write(wpe, &ih, sizeof(ih));
		wpe_write(wpe, slocs, (uint64) (nstreams + 1) * sizeof(SiftWideStreamLoc));
		if (n_nongran > 0)
			wpe_write(wpe, nongran, (uint64) n_nongran * sizeof(*nongran));
		if (ng > 0)
			wpe_write(wpe, gidx, (uint64) ng * sizeof(*gidx));
		if (n_chunks > 0)
			wpe_write(wpe, chunks, (uint64) n_chunks * sizeof(*chunks));
		if (n_marks > 0)
			wpe_write(wpe, marks, (uint64) n_marks * sizeof(*marks));
		wpe_flush_page(wpe);

		if (wpe->bw.n > 0)
			SIFT_POINT("sift-part-wide-buffered");
		sift_bulk_end(&wpe->bw);
		if (wpe->run != NULL)
		{
			sift_bulk_run_end(wpe->run);
			wpe->run = NULL;
		}
close_spool:
		sift_buffile_close(&spool->file);
	}
	PG_CATCH();
	{
		ErrorData  *err;

		MemoryContextSwitchTo(old);
		sift_bulk_abort(&wpe->bw, holdoff);
		err = sift_error_take(old);
		if (wpe->run != NULL)
			sift_bulk_run_abort(wpe->run);
		sift_buffile_close_unwind(&spool->file);
		MemoryContextDelete(scratch);
		sift_error_rethrow(err);
	}
	PG_END_TRY();
	MemoryContextSwitchTo(old);
	MemoryContextDelete(scratch);
	return admitted;
}
