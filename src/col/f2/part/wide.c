/*
 * col/f2/part/wide.c - Format 2.1 WAL-logged wide column-stream part reader.
 *
 * Reads contiguous per-column 64 KB compressed streams from part->extents[] via
 * sift_part_read_phys_bytes() and routes block decompression through core/f2/io_stream.h.
 * Zero raw sidecar files or external FDs: 100% WAL/replica/PITR/crash/DROP/TRUNCATE safe.
 */
#include "core/host.h"

#include "miscadmin.h"

#include "col/codec/codec.h"
#include "col/compress.h"
#include "col/f2/part/wide_int.h"
#include "core/cmp.h"
#include "core/page_io.h"

typedef struct WideStreamDir
{
	bool		loaded;
	SiftWideStreamHdr hdr;
	SiftWideBlockDesc *blocks;
} WideStreamDir;

struct SiftWidePart
{
	MemoryContext cx;
	SiftWideMeta meta;
	SiftWideStreamLoc *streams;	/* [0] = hdr_stream, [c + 1] = column stream c */
	WideStreamDir *dirs;		/* lazy-loaded per-stream block directories */
	SiftWideNonGranSeg *nongran;
	uint32		n_nongran;
	SiftWideGranIdx *granules;
	uint32		ngranules;
	SiftWideChunkLoc *chunks;
	uint32		n_chunks;
	SiftWideAdaptiveMark *marks;
	uint32		n_marks;
};

static uint32
stream_slot_of(const SiftWidePart *wp, uint32 stream_id)
{
	if (stream_id == SIFT_WIDE_STREAM_HDR)
		return 0;
	return stream_id + 1;
}

SiftWidePart *
sift_wide_open(Relation rel, const SiftPart *part)
{
	const SiftSecDirEntry *sec = sift_part_section(part, SEC_WIDE_STREAMS);
	SiftWideMeta m,
				check;
	SiftWidePart *wp;
	uint64		total_pages = 0;
	char	   *blob;
	const char *at;
	WideIdxHdr	ih;
	Size		sz_sl,
				sz_ng,
				sz_gr,
				sz_ch,
				sz_mk;
	pg_crc32c	crc;

	if (sec == NULL || sec->len != sizeof(SiftWideMeta) || !(sec->flags & SIFT_SEC_FLAG_INLINE))
		SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "Wide part is missing inline SEC_WIDE_STREAMS metadata.");
	memcpy(&m, part->inline_payload + sec->off, sizeof(m));
	check = m;
	check.crc32c = 0;
	if (m.magic != SIFT_WIDE_META_MAGIC || m.version < SIFT_WIDE_FORMAT_VER_V1 || m.version > SIFT_WIDE_FORMAT_VER ||
		sift_crc32c(&check, sizeof(check)) != m.crc32c)
		SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "Wide part SEC_WIDE_STREAMS metadata is corrupted.");
	for (uint32 i = 0; i < part->hdr.total_extents; i++)
		total_pages += part->extents[i].nblocks;
	if (SIFT_PAYLOAD_BYTES(total_pages) < m.phys_bytes || m.idx_phys_len < sizeof(WideIdxHdr) ||
		m.idx_phys_off + m.idx_phys_len > m.phys_bytes)
		SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "Wide part extents (%llu pages) do not cover %llu physical bytes.",
						 (unsigned long long) total_pages, (unsigned long long) m.phys_bytes);

	wp = palloc0(sizeof(SiftWidePart));
	wp->cx = CurrentMemoryContext;
	wp->meta = m;
	blob = MemoryContextAlloc(wp->cx, m.idx_phys_len);
	sift_part_read_phys_bytes(rel, part, m.idx_phys_off, m.idx_phys_len, blob);
	memcpy(&ih, blob, sizeof(ih));
	if (ih.magic != SIFT_WIDE_IDX_MAGIC || ih.version != m.version ||
		ih.ngranules != m.ngranules || ih.nstreams != m.nstreams)
		SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "Wide part footer index header is corrupted.");

	sz_sl = (Size) (ih.nstreams + 1) * sizeof(SiftWideStreamLoc);
	sz_ng = (Size) ih.n_nongran * sizeof(SiftWideNonGranSeg);
	sz_gr = (Size) ih.ngranules * sizeof(SiftWideGranIdx);
	sz_ch = (Size) ih.n_chunks * sizeof(SiftWideChunkLoc);
	sz_mk = (Size) ih.n_marks * sizeof(SiftWideAdaptiveMark);
	if (sizeof(ih) + sz_sl + sz_ng + sz_gr + sz_ch + sz_mk != m.idx_phys_len)
		SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "Wide part footer index length mismatch.");

	at = blob + sizeof(ih);
	INIT_CRC32C(crc);
	if (ih.version >= SIFT_WIDE_FORMAT_VER)
	{
		WideIdxHdr	ih_check = ih;

		ih_check.crc32c = 0;
		COMP_CRC32C(crc, &ih_check, sizeof(ih_check));
	}
	COMP_CRC32C(crc, at, m.idx_phys_len - sizeof(ih));
	FIN_CRC32C(crc);
	if (crc != ih.crc32c)
		SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "Wide part footer index checksum mismatch.");

	wp->streams = palloc(sz_sl);
	memcpy(wp->streams, at, sz_sl);
	at += sz_sl;
	wp->dirs = palloc0((Size) (ih.nstreams + 1) * sizeof(WideStreamDir));
	wp->n_nongran = ih.n_nongran;
	wp->ngranules = ih.ngranules;
	wp->n_chunks = ih.n_chunks;
	wp->n_marks = ih.n_marks;
	if (sz_ng > 0)
	{
		wp->nongran = palloc(sz_ng);
		memcpy(wp->nongran, at, sz_ng);
		at += sz_ng;
	}
	if (sz_gr > 0)
	{
		wp->granules = palloc(sz_gr);
		memcpy(wp->granules, at, sz_gr);
		at += sz_gr;
	}
	if (sz_ch > 0)
	{
		wp->chunks = MemoryContextAlloc(wp->cx, sz_ch);
		memcpy(wp->chunks, at, sz_ch);
		at += sz_ch;
	}
	if (sz_mk > 0)
	{
		wp->marks = palloc(sz_mk);
		memcpy(wp->marks, at, sz_mk);
	}
	pfree(blob);
	return wp;
}

uint64
sift_wide_disk_bytes(const SiftWidePart *wp)
{
	return wp != NULL ? wp->meta.phys_bytes : 0;
}

static WideStreamDir *
wide_load_stream_dir(Relation rel, const SiftPart *part, SiftWidePart *wp, uint32 stream_id)
{
	uint32		slot = stream_slot_of(wp, stream_id);
	WideStreamDir *sd;
	SiftWideStreamLoc loc;
	SiftWideStreamHdr hdr,
				check;
	Size		dir_bytes;

	if (slot > wp->meta.nstreams)
		SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "Wide stream id %u out of range.", stream_id);
	sd = &wp->dirs[slot];
	if (sd->loaded)
		return sd;
	loc = wp->streams[slot];
	if (loc.phys_len < sizeof(hdr) || loc.phys_off + loc.phys_len > wp->meta.phys_bytes)
		SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "Wide stream %u extent range invalid.", stream_id);
	sift_part_read_phys_bytes(rel, part, loc.phys_off, sizeof(hdr), &hdr);
	if (hdr.magic != SIFT_WIDE_STREAM_MAGIC || hdr.version != wp->meta.version || hdr.stream_id != stream_id)
		SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "Wide stream %u has invalid header.", stream_id);
	dir_bytes = (Size) hdr.nblocks * sizeof(SiftWideBlockDesc);
	if (sizeof(hdr) + dir_bytes > loc.phys_len || (uint64) hdr.nblocks * wp->meta.block_size < hdr.raw_bytes)
		SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "Wide stream %u block directory invalid.", stream_id);
	if (dir_bytes > 0)
	{
		sd->blocks = MemoryContextAlloc(wp->cx, dir_bytes);
		sift_part_read_phys_bytes(rel, part, loc.phys_off + sizeof(hdr), dir_bytes, sd->blocks);
	}
	check = hdr;
	check.crc32c = 0;
	{
		pg_crc32c	scrc;

		INIT_CRC32C(scrc);
		COMP_CRC32C(scrc, &check, sizeof(check));
		if (hdr.version >= SIFT_WIDE_FORMAT_VER && dir_bytes > 0)
			COMP_CRC32C(scrc, sd->blocks, dir_bytes);
		FIN_CRC32C(scrc);
		if (scrc != hdr.crc32c)
			SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "Wide stream %u header checksum mismatch.", stream_id);
	}
	sd->hdr = hdr;
	sd->loaded = true;
	sift_ios_wide_note_stream();
	return sd;
}

typedef struct WideBlockLoadCtx
{
	Relation	rel;
	const SiftPart *part;
	SiftWideStreamLoc loc;
	const WideStreamDir *sd;
	uint32		block_idx;
} WideBlockLoadCtx;

static uint32
wide_block_loader(void *arg, char *out_buf, uint32 out_cap)
{
	WideBlockLoadCtx *c = arg;
	const SiftWideBlockDesc *bd;
	uint64		phys_off;
	char	   *comp;

	if (c->block_idx >= c->sd->hdr.nblocks)
		SIFT_SEG_CORRUPT(c->rel, c->part->hdr.part_gen, "Wide block %u out of range (%u).",
						 c->block_idx, c->sd->hdr.nblocks);
	bd = &c->sd->blocks[c->block_idx];
	phys_off = c->loc.phys_off + bd->file_off;
	if (bd->raw_len > out_cap || bd->file_off + bd->comp_len > c->loc.phys_len)
		SIFT_SEG_CORRUPT(c->rel, c->part->hdr.part_gen, "Wide block %u bounds invalid (%u / %u).",
						 c->block_idx, bd->raw_len, bd->comp_len);
	if (bd->alg == SIFT_CC_ALG_NONE)
	{
		if (bd->comp_len != bd->raw_len)
			SIFT_SEG_CORRUPT(c->rel, c->part->hdr.part_gen, "Wide block %u uncompressed length mismatch (%u / %u).",
							 c->block_idx, bd->comp_len, bd->raw_len);
		sift_part_read_phys_bytes(c->rel, c->part, phys_off, bd->comp_len, out_buf);
		sift_ios_wide_note_disk(bd->comp_len);
		if (sift_crc32c(out_buf, bd->comp_len) != bd->crc32c)
			SIFT_SEG_CORRUPT(c->rel, c->part->hdr.part_gen, "Wide block %u CRC mismatch.", c->block_idx);
		return bd->raw_len;
	}
	comp = palloc(bd->comp_len);
	sift_part_read_phys_bytes(c->rel, c->part, phys_off, bd->comp_len, comp);
	sift_ios_wide_note_disk(bd->comp_len);
	if (sift_crc32c(comp, bd->comp_len) != bd->crc32c)
	{
		pfree(comp);
		SIFT_SEG_CORRUPT(c->rel, c->part->hdr.part_gen, "Wide block %u compressed CRC mismatch.", c->block_idx);
	}
	if (bd->alg != SIFT_CC_ALG_LZ4 && bd->alg != SIFT_CC_ALG_ZSTD)
	{
		pfree(comp);
		SIFT_SEG_CORRUPT(c->rel, c->part->hdr.part_gen, "Wide block %u has invalid compression algorithm %u.", c->block_idx, bd->alg);
	}
	if (!sift_colz_available(bd->alg))
	{
		pfree(comp);
		sift_colz_require(bd->alg, "wide block");
	}
	if (!sift_colz_decompress(bd->alg, comp, bd->comp_len, out_buf, bd->raw_len))
	{
		pfree(comp);
		SIFT_SEG_CORRUPT(c->rel, c->part->hdr.part_gen, "Wide block %u decompression failed.", c->block_idx);
	}
	pfree(comp);
	return bd->raw_len;
}

/* The first of n chunks in ascending order that ends after rel_lo */
static uint32
first_chunk(const SiftWideChunkLoc *cs, uint32 n, uint32 rel_lo)
{
	uint32		lo = 0;

	SIFT_BISECT(uint32, m, lo, n, cs[m].virt_off + cs[m].len <= rel_lo);
	return lo;
}

static void
read_stream_span(Relation rel, const SiftPart *part, uint32 stream_id, uint64 raw_off, uint64 len, char *dst, bool cache_put)
{
	SiftWidePart *wp = part->wide;
	const WideStreamDir *sd;
	uint32		bs = wp->meta.block_size;
	uint32		slot = stream_slot_of(wp, stream_id);

	if (len == 0)
		return;
	sd = wide_load_stream_dir(rel, part, wp, stream_id);
	if (raw_off + len > sd->hdr.raw_bytes)
		SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "Wide stream %u read [%llu, +%llu) past %llu.",
						 stream_id, (unsigned long long) raw_off, (unsigned long long) len,
						 (unsigned long long) sd->hdr.raw_bytes);
	while (len > 0)
	{
		uint32		bidx = (uint32) (raw_off / bs);
		uint32		boff = (uint32) (raw_off % bs);
		uint32		take = (uint32) Min(len, (uint64) (bs - boff));
		SiftBlockCacheKey key = {
			.locator = rel->rd_locator,
			.header_blk = part->header_blk,
			.part_id = part->hdr.part_id,
			.part_gen = part->hdr.part_gen,
			.stream_id = stream_id,
			.block_idx = bidx,
			.cacheable = rel->rd_rel->relpersistence != RELPERSISTENCE_TEMP &&
				part->header_blk != InvalidBlockNumber && part->hdr.part_gen != 0,
			.cache_put = cache_put
		};
		WideBlockLoadCtx ctx = {
			.rel = rel,
			.part = part,
			.loc = wp->streams[slot],
			.sd = sd,
			.block_idx = bidx
		};

		CHECK_FOR_INTERRUPTS();
		sift_ios_wide_read_block(&key, boff, take, dst, wide_block_loader, &ctx);
		raw_off += take;
		dst += take;
		len -= take;
	}
}

static void
wide_read_one(Relation rel, const SiftPart *part, uint64 off, uint64 len, char *dst, bool cache_put)
{
	const SiftWidePart *wp = part->wide;
	uint64		end = off + len;
	uint32		lo = 0,
				hi = wp->ngranules;

	if (len == 0)
		return;
	memset(dst, 0, len);
	for (uint32 i = 0; i < wp->n_nongran; i++)
	{
		const SiftWideNonGranSeg *ng = &wp->nongran[i];
		uint64		s_lo = Max(off, ng->virt_off);
		uint64		s_hi = Min(end, ng->virt_off + ng->len);

		if (s_lo < s_hi)
			read_stream_span(rel, part, SIFT_WIDE_STREAM_HDR, ng->hdr_raw_off + (s_lo - ng->virt_off),
							 s_hi - s_lo, dst + (s_lo - off), cache_put);
	}
	if (wp->ngranules == 0 || end <= wp->meta.granules_sec_off ||
		off >= wp->meta.granules_sec_off + wp->meta.granules_sec_len)
		return;
	while (lo < hi)
	{
		uint32		mid = lo + ((hi - lo) >> 1);

		if (wp->granules[mid].virt_off + wp->granules[mid].data_len <= off)
			lo = mid + 1;
		else
			hi = mid;
	}
	for (uint32 g = lo; g < wp->ngranules && wp->granules[g].virt_off < end; g++)
	{
		const SiftWideGranIdx *gi = &wp->granules[g];
		uint64		g_lo = Max(off, gi->virt_off);
		uint64		g_hi = Min(end, gi->virt_off + gi->data_len);
		uint32		rel_lo,
					rel_hi;

		CHECK_FOR_INTERRUPTS();
		if (g_lo >= g_hi)
			continue;
		rel_lo = (uint32) (g_lo - gi->virt_off);
		rel_hi = (uint32) (g_hi - gi->virt_off);
		if (rel_lo < gi->hdr_len)
		{
			uint32		h_hi = Min(rel_hi, gi->hdr_len);

			read_stream_span(rel, part, SIFT_WIDE_STREAM_HDR, gi->hdr_raw_off + rel_lo,
							 h_hi - rel_lo, dst + (g_lo - off), cache_put);
		}
		if (rel_hi <= gi->hdr_len || gi->nchunks_stored == 0)
			continue;
		{
			const SiftWideChunkLoc *cs = wp->chunks + gi->chunk_base;

			for (uint32 ci = first_chunk(cs, gi->nchunks_stored, rel_lo); ci < gi->nchunks_stored && cs[ci].virt_off < rel_hi; ci++)
			{
				uint32		c_lo = Max(rel_lo, cs[ci].virt_off);
				uint32		c_hi = Min(rel_hi, cs[ci].virt_off + cs[ci].len);

				if (c_lo < c_hi)
					read_stream_span(rel, part, cs[ci].stream_id, cs[ci].raw_off + (c_lo - cs[ci].virt_off),
									 c_hi - c_lo, dst + ((gi->virt_off + c_lo) - off), cache_put);
			}
		}
	}
}

void
sift_wide_read_bytes(Relation rel, const SiftPart *part, uint64 off, uint64 len, void *dst)
{
	/* Mirror compact part read.c: skip SHM insertion on large sequential / maintenance scans (e.g. ANALYZE). */
	bool		cache_put = part->io_mode != SIFT_IOS_MAINT_SEQ && len < SIFT_PAYLOAD_BYTES(8);

	wide_read_one(rel, part, off, len, dst, cache_put);
}

typedef struct WideRangePiece
{
	uint32		stream_id;
	uint64		raw_off;
	uint32		len;
	uint32		dst_off;
} WideRangePiece;

static int
wide_piece_cmp(const void *a, const void *b)
{
	const WideRangePiece *x = a,
			   *y = b;

	if (x->stream_id != y->stream_id)
		return x->stream_id < y->stream_id ? -1 : 1;
	return x->raw_off < y->raw_off ? -1 : x->raw_off > y->raw_off;
}

void
sift_wide_read_ranges(Relation rel, const SiftPart *part, const SiftByteRange *ranges, int n, char *dst_base,
					  SiftIoMode mode)
{
	const SiftWidePart *wp = part->wide;
	WideRangePiece *pieces;
	bool		cache_put = mode != SIFT_IOS_MAINT_SEQ;
	int			np = 0,
				cap;

	if (n <= 0)
		return;
	if (n == 1)
	{
		wide_read_one(rel, part, ranges[0].off, ranges[0].len, dst_base + ranges[0].dst_off, cache_put);
		return;
	}
	cap = n * 2 + 8;
	pieces = palloc((Size) cap * sizeof(WideRangePiece));
	for (int i = 0; i < n; i++)
	{
		uint64		off = ranges[i].off,
					len = ranges[i].len;
		uint32		dst_off = ranges[i].dst_off;
		uint32		lo = 0,
					hi = wp->ngranules;

		if (len == 0)
			continue;
		if (off < wp->meta.granules_sec_off || off + len > wp->meta.granules_sec_off + wp->meta.granules_sec_len)
		{
			wide_read_one(rel, part, off, len, dst_base + dst_off, cache_put);
			continue;
		}
		while (lo < hi)
		{
			uint32		mid = lo + ((hi - lo) >> 1);

			if (wp->granules[mid].virt_off + wp->granules[mid].data_len <= off)
				lo = mid + 1;
			else
				hi = mid;
		}
		if (lo >= wp->ngranules || off + len > wp->granules[lo].virt_off + wp->granules[lo].data_len)
		{
			wide_read_one(rel, part, off, len, dst_base + dst_off, cache_put);
			continue;
		}
		{
			const SiftWideGranIdx *gi = &wp->granules[lo];
			uint32		rel_lo = (uint32) (off - gi->virt_off);
			uint32		rel_hi = (uint32) (off + len - gi->virt_off);

			memset(dst_base + dst_off, 0, len);
			if (rel_lo < gi->hdr_len)
			{
				uint32		h_hi = Min(rel_hi, gi->hdr_len);

				if (np == cap)
				{
					cap *= 2;
					pieces = repalloc(pieces, (Size) cap * sizeof(WideRangePiece));
				}
				pieces[np++] = (WideRangePiece) {SIFT_WIDE_STREAM_HDR, gi->hdr_raw_off + rel_lo, h_hi - rel_lo, dst_off};
			}
			if (rel_hi > gi->hdr_len && gi->nchunks_stored > 0)
			{
				const SiftWideChunkLoc *cs = wp->chunks + gi->chunk_base;

				for (uint32 ci = first_chunk(cs, gi->nchunks_stored, rel_lo); ci < gi->nchunks_stored && cs[ci].virt_off < rel_hi; ci++)
				{
					uint32		c_lo = Max(rel_lo, cs[ci].virt_off);
					uint32		c_hi = Min(rel_hi, cs[ci].virt_off + cs[ci].len);

					if (c_lo < c_hi)
					{
						if (np == cap)
						{
							cap *= 2;
							pieces = repalloc(pieces, (Size) cap * sizeof(WideRangePiece));
						}
						pieces[np++] = (WideRangePiece) {cs[ci].stream_id, cs[ci].raw_off + (c_lo - cs[ci].virt_off), c_hi - c_lo, dst_off + (c_lo - rel_lo)};
					}
				}
			}
		}
	}
	if (np > 1)
		qsort(pieces, np, sizeof(WideRangePiece), wide_piece_cmp);
	for (int i = 0; i < np; i++)
		read_stream_span(rel, part, pieces[i].stream_id, pieces[i].raw_off, pieces[i].len, dst_base + pieces[i].dst_off, cache_put);
	pfree(pieces);
}

typedef struct WidePageSpan
{
	uint64		first;
	uint64		last;
} WidePageSpan;

static int
wide_page_span_cmp(const void *av, const void *bv)
{
	const WidePageSpan *a = av,
			   *b = bv;

	return a->first < b->first ? -1 : a->first > b->first ? 1 : a->last < b->last ? -1 : a->last > b->last;
}

uint32
sift_wide_prefetch_pages(Relation rel, const SiftPart *part, const uint32 spans[][2], int nspans,
						 const bool *want, bool want_tids, uint64 *pages_out, uint32 max_pages)
{
	SiftWidePart *wp = part->wide;
	uint32		bs;
	WidePageSpan pspans[512];
	uint32		nps = 0,
				ng = 0,
				npages = 0;
	uint32		glist[32];

	if (wp == NULL || nspans <= 0 || max_pages == 0 || part->remote != NULL)
		return 0;
	bs = wp->meta.block_size;
	if (bs == 0)
		return 0;
	for (int i = 0; i < nspans && ng < 32; i++)
		for (uint32 g = spans[i][0]; g < spans[i][1] && ng < 32; g++)
			if (g < wp->ngranules)
				glist[ng++] = g;
	if (ng == 0)
		return 0;
	for (uint32 i = 0; i < ng && nps < lengthof(pspans); i++)
	{
		const SiftWideGranIdx *gi = &wp->granules[glist[i]];
		const SiftWideChunkLoc *cs = wp->chunks + gi->chunk_base;

		for (uint32 ci = 0; ci < gi->nchunks_stored && nps < lengthof(pspans); ci++)
		{
			uint32		sid = cs[ci].stream_id;
			uint32		slot = stream_slot_of(wp, sid);
			const WideStreamDir *sd;
			uint32		b_lo,
						b_hi;

			if (cs[ci].len == 0)
				continue;
			if (want != NULL)
			{
				if (sid == 0)
				{
					if (!want_tids)
						continue;
				}
				else if (sid - 1 < part->hdr.ncols && !want[sid - 1])
					continue;
			}
			sd = wide_load_stream_dir(rel, part, wp, sid);
			if (sd->hdr.nblocks == 0)
				continue;
			b_lo = (uint32) (cs[ci].raw_off / bs);
			b_hi = (uint32) ((cs[ci].raw_off + cs[ci].len - 1) / bs);
			if (b_hi >= sd->hdr.nblocks)
				b_hi = sd->hdr.nblocks - 1;
			for (uint32 b = b_lo; b <= b_hi && nps < lengthof(pspans); b++)
			{
				const SiftWideBlockDesc *bd = &sd->blocks[b];
				uint64		poff;

				if (bd->comp_len == 0)
					continue;
				poff = wp->streams[slot].phys_off + bd->file_off;
				pspans[nps++] = (WidePageSpan) {
					.first = SIFT_PAYLOAD_PAGE(poff),
					.last = SIFT_PAYLOAD_PAGE(poff + bd->comp_len - 1)
				};
			}
		}
	}
	if (nps == 0)
		return 0;
	if (nps > 1)
		qsort(pspans, nps, sizeof(WidePageSpan), wide_page_span_cmp);
	{
		uint64		run_first = pspans[0].first,
					run_last = pspans[0].last;

		for (uint32 i = 1; i <= nps; i++)
		{
			if (i < nps && pspans[i].first <= run_last + 1)
			{
				if (pspans[i].last > run_last)
					run_last = pspans[i].last;
				continue;
			}
			for (uint64 k = 0, cnt = run_last - run_first + 1; k < cnt && npages < max_pages; k++)
				pages_out[npages++] = run_first + k;
			if (npages >= max_pages)
				break;
			if (i < nps)
			{
				run_first = pspans[i].first;
				run_last = pspans[i].last;
			}
		}
	}
	return npages;
}

/* Every block of a stream lies inside it, after its directory, matches its checksum and decodes to its length, and the blocks hold exactly the bytes of the stream */
static void
check_stream(Relation rel, const SiftPart *part, SiftWidePart *wp, uint32 stream_id, char *scratch)
{
	const WideStreamDir *sd = wide_load_stream_dir(rel, part, wp, stream_id);
	WideBlockLoadCtx ctx = {.rel = rel,.part = part,.loc = wp->streams[stream_slot_of(wp, stream_id)],.sd = sd};
	uint64		data_base = sizeof(SiftWideStreamHdr) + (uint64) sd->hdr.nblocks * sizeof(SiftWideBlockDesc),
				raw = 0;

	for (ctx.block_idx = 0; ctx.block_idx < sd->hdr.nblocks; ctx.block_idx++)
	{
		const SiftWideBlockDesc *bd = &sd->blocks[ctx.block_idx];

		CHECK_FOR_INTERRUPTS();
		if (bd->file_off < data_base || (ctx.block_idx + 1 < sd->hdr.nblocks && bd->raw_len != wp->meta.block_size))
			SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "Wide stream %u block %u lies at %llu with %u bytes.", stream_id, ctx.block_idx,
							 (unsigned long long) bd->file_off, bd->raw_len);
		raw += wide_block_loader(&ctx, scratch, wp->meta.block_size);
	}
	if (raw != sd->hdr.raw_bytes)
		SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "Wide stream %u blocks hold %llu bytes and its header %llu.", stream_id, (unsigned long long) raw,
						 (unsigned long long) sd->hdr.raw_bytes);
}

void
sift_wide_check(Relation rel, const SiftPart *part)
{
	SiftWidePart *wp = part->wide;
	char	   *scratch;

	if (wp == NULL)
		return;
	if (wp->meta.block_size != SIFT_WIDE_BLOCK_SIZE)
		SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "Wide part blocks are %u bytes.", wp->meta.block_size);
	scratch = palloc(SIFT_WIDE_BLOCK_SIZE);
	for (uint32 slot = 0; slot <= wp->meta.nstreams; slot++)
		if (wp->streams[slot].phys_len > 0)
			check_stream(rel, part, wp, slot == 0 ? SIFT_WIDE_STREAM_HDR : slot - 1, scratch);
	for (uint32 i = 0; i < wp->n_chunks; i++)
	{
		const SiftWideChunkLoc *cl = &wp->chunks[i];
		uint32		slot = stream_slot_of(wp, cl->stream_id);

		if (cl->len > 0 && (slot > wp->meta.nstreams || !wp->dirs[slot].loaded || cl->raw_off + cl->len > wp->dirs[slot].hdr.raw_bytes))
			SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "Wide chunk %u names [%llu, +%u) of stream %u, which does not hold it.", i,
							 (unsigned long long) cl->raw_off, cl->len, (unsigned) cl->stream_id);
	}
	pfree(scratch);
}
