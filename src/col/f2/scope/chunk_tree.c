/*
 * col/f2/scope/chunk_tree.c - Chunked/Page-Tree scope_meta with Hot/Cold Stream Split:
 *   - Hot Stream: 8 KiB page-aligned LZ4 (hot_hdr + 64..128 key-range Hot chunks)
 *   - Cold Stream: 64 KiB ZSTD-3 + byte-plane transposition (Cold chunks)
 *   - Separate ent_route / member_keys chunk
 *   - Cross-query Hot LRU Cache (hot_cache.h)
 */
#include "postgres.h"

#include "col/compress.h"
#include "col/f2/scope/chunk_tree.h"
#include "core/f2/meta.h"
#include "core/memtrack.h"
#include "core/page_io.h"

typedef struct ColdSubChunk
{
	uint64		off;
	uint32		len;			/* high bit SIFT_COLD_SUB_PLANES if transposed */
	uint32		crc;
} ColdSubChunk;

struct ScopeChunkReader
{
	Relation	rel;
	const SiftPart *part;
	const SiftSecDirEntry *sec;
	MemoryContext cx;
	ScopeChunkTreeHdr hdr;
	ScopeKeyRangeChunk *chunks;
	ScopePlaneSpan spans[SIFT_SCOPE_SECTIONS_CAP];
	uint32		nspans;
	uint64		cold_end;
	uint64		hot_hdr_start;
	uint64		em_start;
	uint64		em_off;
	uint64		em_len;
	uint64		route_start;
	uint64		tail_start;
	uint64		rawlen;
	ScopeHotEntry *hot_pin;
	/* In-session decompressed buffers */
	char	   *hot_hdr_raw;
	char	   *tail_raw;
	char	  **hot_buf;
	char	  **cold_buf;
	char	   *em_buf;
	char	   *route_buf;
};

static int
plane_span_cmp(const void *a, const void *b)
{
	const ScopePlaneSpan *x = a,
			   *y = b;

	return x->off < y->off ? -1 : x->off > y->off;
}

static void
raw_read(const SiftScopeSection *s, uint64 off, uint64 len, void *dst)
{
	if (s->p != NULL)
		memcpy(dst, s->p + off, len);
	else if (len > 0)
		s->read(s->arg, s->off + off, len, dst);
}

static bool
footer_span_sec(const SiftScopeSection *obj, const SiftScopeSecEntry *e, uint32 width, ScopePlaneSpan *span)
{
	uint32		nrec;

	if (e->len < 16)
		return false;
	raw_read(obj, e->off + e->len - 16, sizeof(nrec), &nrec);
	if ((uint64) nrec * width > e->len - 16)
		return false;
	*span = (ScopePlaneSpan) {
		.off = (uint32) (e->off + e->len - 16 - (uint64) nrec * width),
		.nrec = nrec,
		.width = width
	};
	return true;
}

int
sift_scope_plane_spans(const SiftScopeSection *obj, ScopePlaneSpan *spans)
{
	SiftScopeTrailer tr;
	SiftScopeSecEntry dir[SIFT_SCOPE_SECTIONS_CAP];
	SiftScopeMetaHeader hdr = {0};
	uint32		ring;
	int			n = 0;

	if (obj->len < sizeof(tr))
		return -1;
	raw_read(obj, obj->len - sizeof(tr), sizeof(tr), &tr);
	if (tr.magic != SIFT_SCOPE_META_MAGIC || tr.nsec > SIFT_SCOPE_SECTIONS_CAP ||
		tr.dir_off > obj->len - sizeof(tr) || obj->len - sizeof(tr) - tr.dir_off != (uint64) tr.nsec * sizeof(*dir))
		return -1;
	raw_read(obj, tr.dir_off, tr.nsec * sizeof(*dir), dir);
	for (uint32 i = 0; i < tr.nsec; i++)
		if (dir[i].tag == SEC_SCOPE_HDR && dir[i].len >= sizeof(hdr))
			raw_read(obj, dir[i].off, sizeof(hdr), &hdr);
	if (hdr.magic != SIFT_SCOPE_META_MAGIC)
		return -1;
	ring = (hdr.flags & SIFT_SMETA_TOPK_WIDE) ? sizeof(SiftScopeTopKEntryWide) : sizeof(SiftScopeTopKEntry);
	for (uint32 i = 0; i < tr.nsec; i++)
	{
		bool		ok = true;

		switch (dir[i].tag)
		{
			case SEC_SCOPE_L0_SLICE:
				ok = footer_span_sec(obj, &dir[i], sizeof(SiftScopeL0SliceEntry), &spans[n++]);
				break;
			case SEC_SCOPE_L1:
				ok = footer_span_sec(obj, &dir[i], sizeof(SiftScopeL1Node), &spans[n++]);
				break;
			case SEC_SCOPE_L2:
				ok = footer_span_sec(obj, &dir[i], sizeof(SiftScopeL2Root), &spans[n++]);
				break;
			case SEC_SCOPE_TOPK:
				if (dir[i].flags == 0)
					spans[n++] = (ScopePlaneSpan) {.off = (uint32) dir[i].off, .nrec = (uint32) (dir[i].len / ring), .width = ring};
				else if (dir[i].flags == SIFT_SEC_TOPK_BLOCKS && dir[i].len >= sizeof(SiftScopeTopKBlock))
				{
					SiftScopeTopKBlock end;
					const uint64 body = dir[i].len - ((hdr.nkeys + SIFT_SCOPE_KEY_BLOCK - 1) / SIFT_SCOPE_KEY_BLOCK + 1) * sizeof(end);

					raw_read(obj, dir[i].off + dir[i].len - sizeof(end), sizeof(end), &end);
					if (end.raw_off == body && end.stored_off == body)
						spans[n++] = (ScopePlaneSpan) {.off = (uint32) dir[i].off, .nrec = (uint32) (body / ring), .width = ring};
				}
				break;
		}
		if (!ok)
			return -1;
	}
	if (n > 1)
		qsort(spans, n, sizeof(*spans), plane_span_cmp);
	return n;
}

static void
planes_move_bytes(char *to, const char *from, const ScopePlaneSpan *s, bool put)
{
	for (uint64 r = 0; r < s->nrec; r++)
		for (uint32 b = 0; b < s->width; b++)
		{
			const uint64 rec = r * s->width + b,
						plane = b * s->nrec + r;

			to[put ? plane : rec] = from[put ? rec : plane];
		}
}

bool
sift_scope_chunk_planes(char *to, const char *from, uint32 off, uint32 len,
						const ScopePlaneSpan *spans, uint32 nspans, bool put)
{
	bool		moved = false;

	for (uint32 i = 0; i < nspans; i++)
	{
		const ScopePlaneSpan *s = &spans[i];
		uint32		first,
					end;

		if ((uint64) off + len <= s->off || off >= s->off + (uint64) s->nrec * s->width)
			continue;
		first = off <= s->off ? 0 : (off - s->off + s->width - 1) / s->width;
		end = Min(s->nrec, (off + len - s->off) / s->width);
		if (end <= first + 1)
			continue;
		if (!moved)
			memcpy(to, from, len);
		moved = true;
		{
			uint32		at = s->off + first * s->width - off;

			planes_move_bytes(to + at, from + at, &(ScopePlaneSpan) {.nrec = end - first, .width = s->width}, put);
		}
	}
	return moved;
}

static void
pad_align(SiftScopeWrite *out, uint64 align)
{
	static const char zeros[BLCKSZ] = {0};
	uint64		rem = out->len % align;

	if (rem != 0)
		sift_scope_write(out, zeros, align - rem);
}

static void
lz4_pack_block(const char *raw, uint32 len, StringInfo out)
{
	Size		clen = 0;
	char	   *packed = NULL;

	initStringInfo(out);
	if (len > 0 && sift_colz_available(SIFT_CC_ALG_LZ4))
	{
		Size		cap = sift_colz_bound(SIFT_CC_ALG_LZ4, len);

		packed = palloc(cap);
		clen = sift_colz_compress(SIFT_CC_ALG_LZ4, 0, raw, len, packed, cap);
	}
	if (clen > 0 && clen < (Size) len)
		appendBinaryStringInfo(out, packed, (int) clen);
	else
		appendBinaryStringInfo(out, raw, (int) len);
	if (packed != NULL)
		pfree(packed);
}

/* Compress [start, start + raw_len) into 64 KiB ZSTD-3 + chunk_planes sub-chunks */
static void
zstd_pack_range(const SiftScopeSection *raw_obj, uint64 start, uint32 raw_len,
				const ScopePlaneSpan *spans, uint32 nspans, StringInfo out, uint32 *raw_crc_out)
{
	uint32		nsub = raw_len == 0 ? 0 : (raw_len + SIFT_SCOPE_COLD_CHUNK_BYTES - 1) / SIFT_SCOPE_COLD_CHUNK_BYTES;
	ColdSubChunk *subs = palloc0(Max(nsub, 1) * sizeof(ColdSubChunk));
	char	   *raw = palloc(SIFT_SCOPE_COLD_CHUNK_BYTES);
	char	   *planes = palloc(SIFT_SCOPE_COLD_CHUNK_BYTES);
	Size		cap = sift_colz_bound(SIFT_CC_ALG_ZSTD, SIFT_SCOPE_COLD_CHUNK_BYTES);
	char	   *packed = cap != 0 ? palloc(cap) : NULL;
	uint32		idx_off;
	pg_crc32c	full_crc;

	INIT_CRC32C(full_crc);
	initStringInfo(out);
	appendBinaryStringInfo(out, (char *) &nsub, sizeof(nsub));
	idx_off = out->len;
	for (uint32 i = 0; i < nsub; i++)
		appendBinaryStringInfo(out, (char *) &subs[i], sizeof(subs[i]));
	for (uint32 i = 0; i < nsub; i++)
	{
		uint32		off = i * SIFT_SCOPE_COLD_CHUNK_BYTES;
		uint32		len = Min(SIFT_SCOPE_COLD_CHUNK_BYTES, raw_len - off);
		bool		transposed;
		Size		clen = 0;
		bool		compressed;

		CHECK_FOR_INTERRUPTS();
		raw_read(raw_obj, start + off, len, raw);
		COMP_CRC32C(full_crc, raw, len);
		transposed = nspans > 0 && sift_scope_chunk_planes(planes, raw, (uint32) (start + off), len, spans, nspans, true);
		if (packed != NULL)
			clen = sift_colz_compress(SIFT_CC_ALG_ZSTD, SIFT_SCOPE_PACK_LEVEL, transposed ? planes : raw, len, packed, cap);
		compressed = clen > 0 && clen < len;
		subs[i] = (ColdSubChunk) {
			.off = out->len,
			.len = compressed ? (uint32) clen : len,
			.crc = sift_crc32c(raw, len)
		};
		if (compressed && transposed)
			subs[i].len |= SIFT_COLD_SUB_PLANES;
		appendBinaryStringInfo(out, compressed ? packed : raw, compressed ? (int) clen : (int) len);
	}
	FIN_CRC32C(full_crc);
	if (raw_crc_out != NULL)
		*raw_crc_out = full_crc;
	if (nsub > 0)
		memcpy(out->data + idx_off, subs, nsub * sizeof(ColdSubChunk));
	pfree(subs);
	pfree(raw);
	pfree(planes);
	if (packed != NULL)
		pfree(packed);
}

static bool
zstd_unpack_range(Relation rel, const SiftPart *part, const char *blob, uint32 blob_len,
				  uint64 base_off, uint32 raw_len, const ScopePlaneSpan *spans, uint32 nspans, char *dst)
{
	uint32		nsub;
	const ColdSubChunk *subs;
	char	   *planes = NULL;
	uint32		at = 0;

	if (raw_len == 0)
		return true;
	if (blob_len < sizeof(nsub))
		return false;
	memcpy(&nsub, blob, sizeof(nsub));
	if (blob_len < sizeof(nsub) + (uint64) nsub * sizeof(ColdSubChunk))
		return false;
	subs = (const ColdSubChunk *) (blob + sizeof(nsub));
	for (uint32 i = 0; i < nsub; i++)
	{
		uint32		len = Min(SIFT_SCOPE_COLD_CHUNK_BYTES, raw_len - at);
		uint32		clen = subs[i].len & ~SIFT_COLD_SUB_PLANES;
		bool		transposed = (subs[i].len & SIFT_COLD_SUB_PLANES) != 0;

		if (subs[i].off + clen > blob_len || clen == 0 || clen > len || (transposed && clen == len))
			SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "Invalid scope cold chunk entry.");
		if (clen == len)
			memcpy(dst + at, blob + subs[i].off, len);
		else
		{
			if (!sift_colz_decompress(SIFT_CC_ALG_ZSTD, blob + subs[i].off, clen, dst + at, len))
				SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "Invalid compressed scope cold chunk.");
			if (transposed)
			{
				if (planes == NULL)
					planes = palloc(SIFT_SCOPE_COLD_CHUNK_BYTES);
				memcpy(planes, dst + at, len);
				if (!sift_scope_chunk_planes(dst + at, planes, (uint32) (base_off + at), len, spans, nspans, false))
					SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "Invalid scope chunk plane layout.");
			}
		}
		if (subs[i].crc != sift_crc32c(dst + at, len))
			SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "Scope cold chunk checksum mismatch.");
		at += len;
	}
	if (planes != NULL)
		pfree(planes);
	return at == raw_len;
}

/* Enough chunks for the keys, and for no read to decode more than one hot page or one cold block */
static uint32
choose_nchunks(uint32 nkeys, uint64 hot_bytes, uint64 cold_bytes)
{
	uint64		by_keys = nkeys >= SIFT_SCOPE_CTREE_MIN_CHUNKS ? Max(SIFT_SCOPE_CTREE_MIN_CHUNKS, nkeys / 8) : 1;
	uint64		by_hot = (hot_bytes + SIFT_SCOPE_HOT_ALIGN - 1) / SIFT_SCOPE_HOT_ALIGN;
	uint64		by_cold = (cold_bytes + SIFT_SCOPE_COLD_CHUNK_BYTES - 1) / SIFT_SCOPE_COLD_CHUNK_BYTES;

	return (uint32) Max(1, Min(Max(by_keys, Max(by_hot, by_cold)), SIFT_SCOPE_CTREE_MAX_CHUNKS));
}

static uint32
raw_range_crc(const SiftScopeSection *raw_obj, uint64 off, uint32 len)
{
	pg_crc32c	crc;
	char	   *buf = palloc(SIFT_SCOPE_COLD_CHUNK_BYTES);
	uint32		at = 0;

	INIT_CRC32C(crc);
	while (at < len)
	{
		uint32		n = Min(SIFT_SCOPE_COLD_CHUNK_BYTES, len - at);

		raw_read(raw_obj, off + at, n, buf);
		COMP_CRC32C(crc, buf, n);
		at += n;
	}
	FIN_CRC32C(crc);
	pfree(buf);
	return crc;
}

void
sift_scope_ctree_pack(const SiftScopeSection *raw_obj, SiftScopeWrite *out,
					  ScopeChunkReader *old_ctree, const bool *chunk_dirty)
{
	SiftScopeTrailer tr;
	SiftScopeSecEntry dir[SIFT_SCOPE_SECTIONS_CAP];
	SiftScopeMetaHeader mh = {0};
	ScopePlaneSpan spans[SIFT_SCOPE_SECTIONS_CAP];
	int			nspans;
	uint64		cold_end = 0,
				hot_hdr_start = 0,
				em_start = 0,
				em_off = 0,
				em_len = 0,
				em_meta_off = 0,
				route_start = 0,
				tail_start,
				l2_roots_off = 0;
	uint64		hdr_off = 0,
				chunks_off = 0;
	ScopeChunkTreeHdr cth = {.magic = SIFT_SCOPE_CTREE_MAGIC, .version = SIFT_SCOPE_CTREE_VER};
	ScopeKeyRangeChunk *chunks;
	uint16		nchunks;
	uint64		hot_data_len,
				cold_data_len,
				em_raw_len,
				route_raw_len,
				hot_hdr_raw_len;
	char	   *hot_hdr_buf;
	StringInfoData hot_hdr_lz4;
	bool		cold_reusable = false;

	nspans = sift_scope_plane_spans(raw_obj, spans);
	SIFT_INVARIANT(nspans >= 0, "scope summary: invalid chunk layout");
	raw_read(raw_obj, raw_obj->len - sizeof(tr), sizeof(tr), &tr);
	raw_read(raw_obj, tr.dir_off, tr.nsec * sizeof(*dir), dir);
	tail_start = tr.dir_off;
	for (uint32 i = 0; i < tr.nsec; i++)
	{
		if (dir[i].tag == SEC_SCOPE_HDR)
			raw_read(raw_obj, dir[i].off, sizeof(mh), &mh);
		if (dir[i].tag == SEC_SCOPE_L2 && cold_end == 0)
		{
			cold_end = dir[i].off;
			if (dir[i].len >= 16)
				l2_roots_off = dir[i].off + dir[i].len - 16;
		}
		if (dir[i].tag == SEC_SCOPE_KEYDIR && hot_hdr_start == 0)
			hot_hdr_start = dir[i].off;
		if (dir[i].tag == SEC_SCOPE_ENTITY_MONTH && em_start == 0)
			em_start = dir[i].off;
		if ((dir[i].tag == SEC_SCOPE_ENT_ROUTE || dir[i].tag == SEC_SCOPE_MEMBER_KEYS) && route_start == 0)
			route_start = dir[i].off;
	}
	if (route_start == 0)
		route_start = tail_start;
	if (em_start == 0)
		em_start = route_start;
	if (hot_hdr_start == 0)
		hot_hdr_start = em_start;
	if (cold_end == 0)
		cold_end = hot_hdr_start;

	cold_data_len = cold_end;
	hot_data_len = hot_hdr_start - cold_end;
	hot_hdr_raw_len = (em_start - hot_hdr_start) + (raw_obj->len - tail_start);
	em_raw_len = route_start - em_start;
	route_raw_len = tail_start - route_start;

	nchunks = (uint16) choose_nchunks(mh.nkeys, hot_data_len, cold_data_len);
	chunks = palloc0(nchunks * sizeof(*chunks));

	if (l2_roots_off >= (uint64) mh.nkeys * sizeof(SiftScopeL2Root) && mh.nkeys > 0)
	{
		uint64		roots_base = l2_roots_off - (uint64) mh.nkeys * sizeof(SiftScopeL2Root);

		for (uint16 c = 0; c < nchunks; c++)
		{
			uint32		k0 = ((uint64) mh.nkeys * c) / nchunks;
			uint32		k1 = ((uint64) mh.nkeys * (c + 1)) / nchunks;

			chunks[c].key_first = k0;
			chunks[c].key_count = k1 - k0;
			if (k1 > k0)
			{
				SiftScopeL2Root r0,
								r1;

				raw_read(raw_obj, roots_base + (uint64) k0 * sizeof(r0), sizeof(r0), &r0);
				raw_read(raw_obj, roots_base + (uint64) (k1 - 1) * sizeof(r1), sizeof(r1), &r1);
				chunks[c].key_lo = r0.scope_key;
				chunks[c].key_hi = r1.scope_key;
				chunks[c].l1_first = r0.l1_first;
				chunks[c].l1_count = (r1.l1_first + r1.l1_count) - r0.l1_first;
			}
		}
	}

	if (old_ctree != NULL && old_ctree->hdr.nchunks == nchunks && old_ctree->cold_end == cold_end &&
		(int) old_ctree->nspans == nspans &&
		(nspans == 0 || memcmp(old_ctree->spans, spans, (Size) nspans * sizeof(ScopePlaneSpan)) == 0))
		cold_reusable = true;

	cth.nchunks = nchunks;
	cth.raw_total_len = raw_obj->len;

	hdr_off = out->len;
	sift_scope_write(out, &cth, sizeof(cth));
	sift_scope_write(out, spans, (uint64) nspans * sizeof(ScopePlaneSpan));
	chunks_off = out->len;
	sift_scope_write(out, chunks, (uint64) nchunks * sizeof(*chunks));
	sift_scope_write(out, &cold_end, sizeof(cold_end));
	sift_scope_write(out, &hot_hdr_start, sizeof(hot_hdr_start));
	sift_scope_write(out, &route_start, sizeof(route_start));
	sift_scope_write(out, &tail_start, sizeof(tail_start));
	sift_scope_write(out, &nspans, sizeof(nspans));
	sift_scope_write(out, &em_start, sizeof(em_start));
	em_meta_off = out->len;
	sift_scope_write(out, &em_off, sizeof(em_off));
	sift_scope_write(out, &em_len, sizeof(em_len));

	/* check-memory: allow hot_hdr metadata fits in summary header */
	hot_hdr_buf = MemoryContextAllocHuge(CurrentMemoryContext, Max(hot_hdr_raw_len, 1));
	raw_read(raw_obj, hot_hdr_start, em_start - hot_hdr_start, hot_hdr_buf);
	raw_read(raw_obj, tail_start, raw_obj->len - tail_start, hot_hdr_buf + (em_start - hot_hdr_start));
	lz4_pack_block(hot_hdr_buf, (uint32) hot_hdr_raw_len, &hot_hdr_lz4);
	cth.hot_hdr_off = (uint32) out->len;
	cth.hot_hdr_len = hot_hdr_lz4.len;
	cth.hot_hdr_raw_len = (uint32) hot_hdr_raw_len;
	cth.hot_hdr_crc = sift_crc32c(hot_hdr_buf, hot_hdr_raw_len);
	sift_scope_write(out, hot_hdr_lz4.data, hot_hdr_lz4.len);
	pfree(hot_hdr_lz4.data);
	pfree(hot_hdr_buf);

	/* 2. Pack Hot Stream chunks (8 KiB page-aligned LZ4; verbatim copy on clean old chunk) */
	for (uint16 c = 0; c < nchunks; c++)
	{
		uint64		s0 = (hot_data_len * c) / nchunks;
		uint64		s1 = (hot_data_len * (c + 1)) / nchunks;
		uint32		rlen = (uint32) (s1 - s0);

		if (nchunks > 1 && rlen > 0)
			pad_align(out, SIFT_SCOPE_HOT_ALIGN);
		chunks[c].hot_off = out->len;
		chunks[c].hot_raw_len = rlen;
		if (rlen > 0)
		{
			char	   *rbuf = palloc(rlen);
			StringInfoData lz;

			raw_read(raw_obj, cold_end + s0, rlen, rbuf);
			chunks[c].hot_crc = sift_crc32c(rbuf, rlen);
			if (old_ctree != NULL && c < old_ctree->hdr.nchunks && (chunk_dirty == NULL || !chunk_dirty[c]) &&
				old_ctree->chunks[c].hot_raw_len == rlen && old_ctree->chunks[c].hot_crc == chunks[c].hot_crc &&
				old_ctree->chunks[c].hot_len > 0)
			{
				char	   *packed = palloc(old_ctree->chunks[c].hot_len);

				sift_part_read_section_bytes(old_ctree->rel, old_ctree->part, old_ctree->sec,
											 old_ctree->chunks[c].hot_off, old_ctree->chunks[c].hot_len, packed);
				chunks[c].hot_len = old_ctree->chunks[c].hot_len;
				sift_scope_write(out, packed, chunks[c].hot_len);
				pfree(packed);
			}
			else
			{
				lz4_pack_block(rbuf, rlen, &lz);
				chunks[c].hot_len = lz.len;
				sift_scope_write(out, lz.data, lz.len);
				pfree(lz.data);
			}
			pfree(rbuf);
		}
	}

	/* 3. Pack Cold Stream chunks (64 KiB ZSTD-3 + chunk_planes; verbatim copy on clean old chunk) */
	if (nchunks > 1)
		pad_align(out, SIFT_SCOPE_HOT_ALIGN);
	cth.cold_stream_off = out->len;
	for (uint16 c = 0; c < nchunks; c++)
	{
		uint64		c0 = (cold_data_len * c) / nchunks;
		uint64		c1 = (cold_data_len * (c + 1)) / nchunks;
		uint32		rlen = (uint32) (c1 - c0);
		uint32		crc = 0;

		if (cold_reusable && (chunk_dirty == NULL || !chunk_dirty[c]) && rlen > 0 &&
			old_ctree->chunks[c].cold_raw_len == rlen && old_ctree->chunks[c].cold_len > 0 &&
			(crc = raw_range_crc(raw_obj, c0, rlen)) == old_ctree->chunks[c].cold_crc)
		{
			char	   *packed = palloc(old_ctree->chunks[c].cold_len);

			sift_part_read_section_bytes(old_ctree->rel, old_ctree->part, old_ctree->sec,
										 old_ctree->chunks[c].cold_off, old_ctree->chunks[c].cold_len, packed);
			chunks[c].cold_off = out->len;
			chunks[c].cold_len = old_ctree->chunks[c].cold_len;
			chunks[c].cold_raw_len = rlen;
			chunks[c].cold_crc = crc;
			sift_scope_write(out, packed, chunks[c].cold_len);
			pfree(packed);
		}
		else
		{
			StringInfoData cold_blob;

			zstd_pack_range(raw_obj, c0, rlen, spans, (uint32) nspans, &cold_blob, &crc);
			chunks[c].cold_off = out->len;
			chunks[c].cold_len = cold_blob.len;
			chunks[c].cold_raw_len = rlen;
			chunks[c].cold_crc = crc;
			sift_scope_write(out, cold_blob.data, cold_blob.len);
			pfree(cold_blob.data);
		}
	}

	/* 4. Pack separate ent_route / member_keys chunk & entity_month ZSTD-3 chunk */
	if (route_raw_len > 0)
	{
		StringInfoData route_zstd;

		zstd_pack_range(raw_obj, route_start, (uint32) route_raw_len, NULL, 0, &route_zstd, NULL);
		cth.reserved[0] = out->len;
		cth.reserved[1] = route_zstd.len;
		sift_scope_write(out, route_zstd.data, route_zstd.len);
		pfree(route_zstd.data);
	}
	if (em_raw_len > 0)
	{
		StringInfoData em_zstd;

		zstd_pack_range(raw_obj, em_start, (uint32) em_raw_len, NULL, 0, &em_zstd, NULL);
		em_off = out->len;
		em_len = em_zstd.len;
		sift_scope_write(out, em_zstd.data, em_zstd.len);
		pfree(em_zstd.data);
	}
	cth.chunks_off = chunks_off;
	if (out->write_at != NULL)
	{
		out->write_at(out->arg, hdr_off, &cth, sizeof(cth));
		out->write_at(out->arg, chunks_off, chunks, (uint64) nchunks * sizeof(*chunks));
		out->write_at(out->arg, em_meta_off, &em_off, sizeof(em_off));
		out->write_at(out->arg, em_meta_off + sizeof(em_off), &em_len, sizeof(em_len));
	}
	else if (out->read == NULL)
	{
		StringInfo	si = out->arg;

		memcpy(si->data + hdr_off, &cth, sizeof(cth));
		memcpy(si->data + chunks_off, chunks, (Size) nchunks * sizeof(*chunks));
		memcpy(si->data + em_meta_off, &em_off, sizeof(em_off));
		memcpy(si->data + em_meta_off + sizeof(em_off), &em_len, sizeof(em_len));
	}
	pfree(chunks);
}

static const char *
reader_hot_hdr(ScopeChunkReader *r)
{
	const char *cached;
	uint32		clen;
	char	   *raw;
	char	   *packed;

	if (r->hot_hdr_raw != NULL)
		return r->hot_hdr_raw;
	if (r->hot_pin != NULL && (cached = sift_scope_hot_get_hdr(r->hot_pin, &clen)) != NULL && clen == r->hdr.hot_hdr_raw_len)
	{
		r->hot_hdr_raw = (char *) cached;
		return r->hot_hdr_raw;
	}
	raw = MemoryContextAlloc(r->cx, Max(r->hdr.hot_hdr_raw_len, 1));
	if (r->hdr.hot_hdr_len == r->hdr.hot_hdr_raw_len)
		sift_part_read_section_bytes(r->rel, r->part, r->sec, r->hdr.hot_hdr_off, r->hdr.hot_hdr_len, raw);
	else
	{
		packed = palloc(r->hdr.hot_hdr_len);
		sift_part_read_section_bytes(r->rel, r->part, r->sec, r->hdr.hot_hdr_off, r->hdr.hot_hdr_len, packed);
		if (!sift_colz_decompress(SIFT_CC_ALG_LZ4, packed, r->hdr.hot_hdr_len, raw, r->hdr.hot_hdr_raw_len))
			SIFT_SEG_CORRUPT(r->rel, r->part->hdr.part_gen, "Invalid compressed scope hot header.");
		pfree(packed);
	}
	if (r->hdr.hot_hdr_crc != sift_crc32c(raw, r->hdr.hot_hdr_raw_len))
		SIFT_SEG_CORRUPT(r->rel, r->part->hdr.part_gen, "Scope hot header checksum mismatch.");
	sift_scope_hot_put_hdr(r->hot_pin, raw, r->hdr.hot_hdr_raw_len);
	r->hot_hdr_raw = raw;
	return raw;
}

static const char *
reader_hot_chunk(ScopeChunkReader *r, uint16 c)
{
	const ScopeKeyRangeChunk *ch = &r->chunks[c];
	const char *cached;
	uint32		clen;
	char	   *raw;

	if (r->hot_buf[c] != NULL)
		return r->hot_buf[c];
	if (r->hot_pin != NULL && (cached = sift_scope_hot_get_chunk(r->hot_pin, c, &clen)) != NULL && clen == ch->hot_raw_len)
	{
		r->hot_buf[c] = (char *) cached;
		return r->hot_buf[c];
	}
	raw = MemoryContextAlloc(r->cx, Max(ch->hot_raw_len, 1));
	if (ch->hot_raw_len > 0)
	{
		if (ch->hot_len == ch->hot_raw_len)
			sift_part_read_section_bytes(r->rel, r->part, r->sec, ch->hot_off, ch->hot_len, raw);
		else
		{
			char	   *packed = palloc(ch->hot_len);

			sift_part_read_section_bytes(r->rel, r->part, r->sec, ch->hot_off, ch->hot_len, packed);
			if (!sift_colz_decompress(SIFT_CC_ALG_LZ4, packed, ch->hot_len, raw, ch->hot_raw_len))
				SIFT_SEG_CORRUPT(r->rel, r->part->hdr.part_gen, "Invalid compressed scope hot chunk.");
			pfree(packed);
		}
		if (ch->hot_crc != sift_crc32c(raw, ch->hot_raw_len))
			SIFT_SEG_CORRUPT(r->rel, r->part->hdr.part_gen, "Scope hot chunk checksum mismatch.");
	}
	sift_scope_hot_put_chunk(r->hot_pin, c, raw, ch->hot_raw_len);
	r->hot_buf[c] = raw;
	return raw;
}

static const char *
reader_cold_chunk(ScopeChunkReader *r, uint16 c)
{
	const ScopeKeyRangeChunk *ch = &r->chunks[c];
	uint64		c0;
	char	   *packed,
			   *raw;

	if (r->cold_buf[c] != NULL)
		return r->cold_buf[c];
	raw = MemoryContextAlloc(r->cx, Max(ch->cold_raw_len, 1));
	if (ch->cold_raw_len > 0)
	{
		c0 = (r->cold_end * c) / r->hdr.nchunks;
		packed = palloc(ch->cold_len);
		sift_part_read_section_bytes(r->rel, r->part, r->sec, ch->cold_off, ch->cold_len, packed);
		if (!zstd_unpack_range(r->rel, r->part, packed, ch->cold_len, c0, ch->cold_raw_len, r->spans, r->nspans, raw))
			SIFT_SEG_CORRUPT(r->rel, r->part->hdr.part_gen, "Invalid compressed scope cold chunk.");
		pfree(packed);
	}
	r->cold_buf[c] = raw;
	return raw;
}

static const char *
reader_route(ScopeChunkReader *r)
{
	uint32		raw_len = (uint32) (r->tail_start - r->route_start);
	uint64		off = r->hdr.reserved[0],
				len = r->hdr.reserved[1];
	char	   *packed;

	if (r->route_buf != NULL || raw_len == 0)
		return r->route_buf;
	r->route_buf = MemoryContextAlloc(r->cx, raw_len);
	packed = palloc(len);
	sift_part_read_section_bytes(r->rel, r->part, r->sec, off, len, packed);
	if (!zstd_unpack_range(r->rel, r->part, packed, (uint32) len, 0, raw_len, NULL, 0, r->route_buf))
		SIFT_SEG_CORRUPT(r->rel, r->part->hdr.part_gen, "Invalid compressed scope route chunk.");
	pfree(packed);
	return r->route_buf;
}

static const char *
reader_em(ScopeChunkReader *r)
{
	uint32		raw_len = (uint32) (r->route_start - r->em_start);
	char	   *packed;

	if (r->em_buf != NULL || raw_len == 0)
		return r->em_buf;
	r->em_buf = MemoryContextAlloc(r->cx, raw_len);
	packed = palloc(r->em_len);
	sift_part_read_section_bytes(r->rel, r->part, r->sec, r->em_off, r->em_len, packed);
	if (!zstd_unpack_range(r->rel, r->part, packed, (uint32) r->em_len, 0, raw_len, NULL, 0, r->em_buf))
		SIFT_SEG_CORRUPT(r->rel, r->part->hdr.part_gen, "Invalid compressed scope entity_month chunk.");
	pfree(packed);
	return r->em_buf;
}

static void
ctree_read(void *arg, uint64 off, uint64 len, void *out)
{
	ScopeChunkReader *r = arg;
	char	   *dst = out;

	while (len > 0)
	{
		uint64		take;

		if (off >= r->tail_start)
		{
			const char *hh = reader_hot_hdr(r);
			uint64		local = (r->em_start - r->hot_hdr_start) + (off - r->tail_start);

			take = Min(len, r->rawlen - off);
			memcpy(dst, hh + local, take);
		}
		else if (off >= r->route_start)
		{
			const char *rb = reader_route(r);
			uint64		local = off - r->route_start;

			take = Min(len, r->tail_start - off);
			memcpy(dst, rb + local, take);
		}
		else if (off >= r->em_start)
		{
			const char *eb = reader_em(r);
			uint64		local = off - r->em_start;

			take = Min(len, r->route_start - off);
			memcpy(dst, eb + local, take);
		}
		else if (off >= r->hot_hdr_start)
		{
			const char *hh = reader_hot_hdr(r);
			uint64		local = off - r->hot_hdr_start;

			take = Min(len, r->em_start - off);
			memcpy(dst, hh + local, take);
		}
		else if (off >= r->cold_end)
		{
			uint64		hot_len = r->hot_hdr_start - r->cold_end;
			uint64		rel_off = off - r->cold_end;
			uint16		c = (uint16) Min((rel_off * r->hdr.nchunks) / Max(hot_len, 1), r->hdr.nchunks - 1);
			uint64		s0,
						s1;
			const char *hb;

			while (c + 1 < r->hdr.nchunks && (hot_len * (c + 1)) / r->hdr.nchunks <= rel_off)
				c++;
			while (c > 0 && (hot_len * c) / r->hdr.nchunks > rel_off)
				c--;
			s0 = (hot_len * c) / r->hdr.nchunks;
			s1 = (hot_len * (c + 1)) / r->hdr.nchunks;
			hb = reader_hot_chunk(r, c);
			take = Min(len, s1 - rel_off);
			memcpy(dst, hb + (rel_off - s0), take);
		}
		else
		{
			uint64		cold_len = r->cold_end;
			uint16		c = (uint16) Min((off * r->hdr.nchunks) / Max(cold_len, 1), r->hdr.nchunks - 1);
			uint64		c0,
						c1;
			const char *cb;

			while (c + 1 < r->hdr.nchunks && (cold_len * (c + 1)) / r->hdr.nchunks <= off)
				c++;
			while (c > 0 && (cold_len * c) / r->hdr.nchunks > off)
				c--;
			c0 = (cold_len * c) / r->hdr.nchunks;
			c1 = (cold_len * (c + 1)) / r->hdr.nchunks;
			cb = reader_cold_chunk(r, c);
			take = Min(len, c1 - off);
			memcpy(dst, cb + (off - c0), take);
		}
		off += take;
		dst += take;
		len -= take;
	}
}

void
sift_ctree_close(void *arg)
{
	ScopeChunkReader *r = arg;

	if (r != NULL && r->hot_pin != NULL)
	{
		sift_scope_hot_unpin(r->hot_pin);
		r->hot_pin = NULL;
	}
}

bool
sift_scope_ctree_open(Relation rel, const SiftPart *part, SiftScopeMeta *m, uint32 flags)
{
	const SiftSecDirEntry *sec = sift_part_section(part, SEC_SCOPE_HDR);
	ScopeChunkTreeHdr hdr;
	ScopeChunkReader *r;
	uint64		at,
				head_n,
				need;
	char		first[4096];
	char	   *hbuf = first;
	char	   *halloc = NULL;
	SiftScopeSection obj;
	uint32		nspans_i = 0;

	if (sec == NULL || sec->len < sizeof(hdr))
		return false;
	head_n = Min(sec->len, (uint64) sizeof(first));
	sift_part_read_section_bytes(rel, part, sec, 0, head_n, first);
	memcpy(&hdr, first, sizeof(hdr));
	if (hdr.magic != SIFT_SCOPE_CTREE_MAGIC || hdr.version != SIFT_SCOPE_CTREE_VER ||
		hdr.nchunks == 0 || hdr.nchunks > SIFT_SCOPE_CTREE_MAX_CHUNKS)
		return false;
	need = hdr.chunks_off + (uint64) hdr.nchunks * sizeof(ScopeKeyRangeChunk) + 4 * sizeof(uint64) + sizeof(int) + 3 * sizeof(uint64);
	if (hdr.hot_hdr_off < need || hdr.hot_hdr_off > sec->len || hdr.chunks_off < sizeof(hdr))
		return false;
	nspans_i = (uint32) ((hdr.chunks_off - sizeof(hdr)) / sizeof(ScopePlaneSpan));
	if (nspans_i > SIFT_SCOPE_SECTIONS_CAP)
		return false;
	if (hdr.hot_hdr_off > head_n)
	{
		halloc = palloc(hdr.hot_hdr_off);
		memcpy(halloc, first, head_n);
		sift_part_read_section_bytes(rel, part, sec, head_n, hdr.hot_hdr_off - head_n, halloc + head_n);
		hbuf = halloc;
	}
	r = palloc0(sizeof(*r));
	r->rel = rel;
	r->part = part;
	r->sec = sec;
	r->cx = CurrentMemoryContext;
	r->hdr = hdr;
	r->rawlen = hdr.raw_total_len;
	r->chunks = palloc(hdr.nchunks * sizeof(ScopeKeyRangeChunk));
	r->hot_buf = palloc0(hdr.nchunks * sizeof(char *));
	r->cold_buf = palloc0(hdr.nchunks * sizeof(char *));
	r->nspans = nspans_i;
	if (nspans_i > 0)
		memcpy(r->spans, hbuf + sizeof(hdr), nspans_i * sizeof(ScopePlaneSpan));
	memcpy(r->chunks, hbuf + hdr.chunks_off, hdr.nchunks * sizeof(ScopeKeyRangeChunk));
	at = hdr.chunks_off + (uint64) hdr.nchunks * sizeof(ScopeKeyRangeChunk);
	memcpy(&r->cold_end, hbuf + at, sizeof(r->cold_end));
	at += sizeof(r->cold_end);
	memcpy(&r->hot_hdr_start, hbuf + at, sizeof(r->hot_hdr_start));
	at += sizeof(r->hot_hdr_start);
	memcpy(&r->route_start, hbuf + at, sizeof(r->route_start));
	at += sizeof(r->route_start);
	memcpy(&r->tail_start, hbuf + at, sizeof(r->tail_start));
	at += sizeof(r->tail_start) + sizeof(int);
	memcpy(&r->em_start, hbuf + at, sizeof(r->em_start));
	at += sizeof(r->em_start);
	memcpy(&r->em_off, hbuf + at, sizeof(r->em_off));
	at += sizeof(r->em_off);
	memcpy(&r->em_len, hbuf + at, sizeof(r->em_len));
	if (halloc != NULL)
		pfree(halloc);

	r->hot_pin = sift_scope_hot_acquire(&rel->rd_locator, 0, part->hdr.part_gen, hdr.nchunks, hdr.hot_hdr_crc);
	obj = (SiftScopeSection) {.len = r->rawlen, .read = ctree_read, .arg = r};
	if (!sift_scope_meta_open_range(m, &obj, flags))
	{
		sift_ctree_close(r);
		return false;
	}
	m->chunk_reader = r;
	m->chunk_close = sift_ctree_close;
	return true;
}
