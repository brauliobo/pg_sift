/*
 * col/f2/scope/chunk_tree.c - Chunked/Page-Tree scope_meta with Hot/Cold Stream Split:
 *   - Hot Stream: LZ4 hot_hdr, then ZSTD + byte-plane transposition key-range Hot chunks
 *   - Cold Stream: ZSTD + byte-plane transposition key-range Cold chunks
 *   - Separate ent_route / member_keys chunk
 *   - Cross-query Hot LRU Cache (hot_cache.h)
 */
#include "postgres.h"

#include "utils/memutils.h"

#include "col/compress.h"
#include "col/f2/scope/chunk_tree.h"
#include "col/f2/store/store.h"
#include "core/f2/meta.h"
#include "core/memtrack.h"
#include "core/page_io.h"

struct ScopeChunkReader
{
	Relation	rel;
	const SiftPart *part;
	const SiftSecDirEntry *sec;
	MemoryContext cx;
	MemoryContextCallback cleanup_cb;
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
footer_span_sec(const SiftScopeSection *obj, const SiftScopeSecEntry *e, uint32 width, ScopePlaneSpan *span, bool *emit)
{
	uint32		nrec;
	uint64		span_off,
				span_bytes;

	*emit = false;
	if (e->len < 16)
		return false;
	raw_read(obj, e->off + e->len - 16, sizeof(nrec), &nrec);
	span_bytes = (uint64) nrec * width;
	if (span_bytes > e->len - 16)
		return false;
	span_off = e->off + e->len - 16 - span_bytes;
	/* ScopePlaneSpan.off is uint32 on disk: skip transposition past 4 GiB */
	if (span_off <= UINT32_MAX && span_bytes <= UINT32_MAX - span_off)
	{
		*span = (ScopePlaneSpan) {
			.off = (uint32) span_off,
			.nrec = nrec,
			.width = width
		};
		*emit = true;
	}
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
		bool		emit = false;

		switch (dir[i].tag)
		{
			case SEC_SCOPE_L0_SLICE:
				ok = footer_span_sec(obj, &dir[i], sizeof(SiftScopeL0SliceEntry), &spans[n], &emit);
				n += emit;
				break;
			case SEC_SCOPE_L1:
				ok = footer_span_sec(obj, &dir[i], sizeof(SiftScopeL1Node), &spans[n], &emit);
				n += emit;
				break;
			case SEC_SCOPE_L2:
				ok = footer_span_sec(obj, &dir[i], sizeof(SiftScopeL2Root), &spans[n], &emit);
				n += emit;
				break;
			case SEC_SCOPE_TOPK:
				if (dir[i].flags == 0)
				{
					uint64		nrec = dir[i].len / ring;

					if (dir[i].off <= UINT32_MAX && nrec <= UINT32_MAX && nrec * ring <= UINT32_MAX - dir[i].off)
						spans[n++] = (ScopePlaneSpan) {.off = (uint32) dir[i].off, .nrec = (uint32) nrec, .width = ring};
				}
				else if (dir[i].flags == SIFT_SEC_TOPK_BLOCKS && dir[i].len >= sizeof(SiftScopeTopKBlock))
				{
					SiftScopeTopKBlock end;
					const uint64 body = dir[i].len - ((hdr.nkeys + SIFT_SCOPE_KEY_BLOCK - 1) / SIFT_SCOPE_KEY_BLOCK + 1) * sizeof(end);
					const uint64 nrec = body / ring;

					raw_read(obj, dir[i].off + dir[i].len - sizeof(end), sizeof(end), &end);
					if (end.raw_off == body && end.stored_off == body &&
						dir[i].off <= UINT32_MAX && nrec <= UINT32_MAX && nrec * ring <= UINT32_MAX - dir[i].off)
						spans[n++] = (ScopePlaneSpan) {.off = (uint32) dir[i].off, .nrec = (uint32) nrec, .width = ring};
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
sift_scope_chunk_planes(char *to, const char *from, uint64 off, uint32 len,
						const ScopePlaneSpan *spans, uint32 nspans, bool put)
{
	bool		moved = false;

	for (uint32 i = 0; i < nspans; i++)
	{
		const ScopePlaneSpan *s = &spans[i];
		const uint64 s_off = s->off;
		const uint64 s_end = s_off + (uint64) s->nrec * s->width;
		uint32		first,
					end;

		if (off + len <= s_off || off >= s_end)
			continue;
		first = off <= s_off ? 0 : (uint32) ((off - s_off + s->width - 1) / s->width);
		end = (uint32) Min((uint64) s->nrec, (off + len - s_off) / s->width);
		if (end <= first + 1)
			continue;
		if (!moved)
			memcpy(to, from, len);
		moved = true;
		{
			uint32		at = (uint32) (s_off + (uint64) first * s->width - off);

			planes_move_bytes(to + at, from + at, &(ScopePlaneSpan) {.nrec = end - first, .width = s->width}, put);
		}
	}
	return moved;
}

/* Writes a chunk where a read of it touches the fewest pages: a chunk that fits a page never straddles two; returns its offset */
static uint64
write_chunk(SiftScopeWrite *out, const char *data, uint32 len)
{
	static const char zeros[SIFT_PAGE_PAYLOAD] = {0};
	uint64		next = SIFT_PAYLOAD_BYTES(SIFT_PAYLOAD_PAGE(out->len) + 1);

	if (SIFT_PAYLOAD_PAGES(len) == 1 && SIFT_PAYLOAD_PAGE(out->len + len - 1) != SIFT_PAYLOAD_PAGE(out->len))
		sift_scope_write(out, zeros, next - out->len);
	sift_scope_write(out, data, len);
	return out->len - len;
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

static bool
zstd_unpack_range(Relation rel, const SiftPart *part, const char *blob, uint64 blob_len,
				  uint64 base_off, uint64 raw_len, const ScopePlaneSpan *spans, uint32 nspans, char *dst)
{
	uint32		nsub;
	const ScopeSubChunk *subs;
	char	   *planes = NULL;
	uint64		at = 0;

	if (raw_len == 0)
		return true;
	if (blob_len < sizeof(nsub))
		return false;
	memcpy(&nsub, blob, sizeof(nsub));
	if (blob_len < sizeof(nsub) + (uint64) nsub * sizeof(ScopeSubChunk))
		return false;
	subs = (const ScopeSubChunk *) (blob + sizeof(nsub));
	for (uint32 i = 0; i < nsub; i++)
	{
		uint32		len = (uint32) Min((uint64) SIFT_SCOPE_CHUNK_BYTES, raw_len - at);
		uint32		clen = subs[i].len & ~SIFT_SCOPE_SUB_PLANES;
		bool		transposed = (subs[i].len & SIFT_SCOPE_SUB_PLANES) != 0;

		if (subs[i].off > blob_len || clen == 0 || clen > len || clen > blob_len - subs[i].off || (transposed && clen == len))
			SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "Invalid scope chunk entry.");
		if (clen == len)
			memcpy(dst + at, blob + subs[i].off, len);
		else
		{
			if (!sift_colz_decompress(SIFT_CC_ALG_ZSTD, blob + subs[i].off, clen, dst + at, len))
				SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "Invalid compressed scope chunk.");
			if (transposed)
			{
				if (planes == NULL)
					planes = palloc(SIFT_SCOPE_CHUNK_BYTES);
				memcpy(planes, dst + at, len);
				if (!sift_scope_chunk_planes(dst + at, planes, base_off + at, len, spans, nspans, false))
					SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "Invalid scope chunk plane layout.");
			}
		}
		if (subs[i].crc != sift_crc32c(dst + at, len))
			SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "Scope chunk checksum mismatch.");
		at += len;
	}
	if (planes != NULL)
		pfree(planes);
	return at == raw_len;
}

/* A stream that may pack into one page: one sub-chunk at most */
static bool
small_stream(uint64 len)
{
	return len <= SIFT_SCOPE_CHUNK_BYTES;
}

/* The zstd level of a stream: the slow one buys a small summary its place in the part header page, a larger stream takes many pages at any level */
static int
stream_level(uint64 len)
{
	return small_stream(len) ? SIFT_SCOPE_PACK_LEVEL : SIFT_SCOPE_BULK_LEVEL;
}

/* The hot chunks no read of which decodes more than one page: the whole stream when it packs into one, else a page of raw bytes each */
static uint64
hot_chunks(const SiftScopeSection *raw_obj, uint64 start, uint64 len, const ScopePlaneSpan *spans, uint32 nspans)
{
	StringInfoData whole;
	bool		one_page;

	if (!small_stream(len))
		return SIFT_PAYLOAD_PAGES(len);
	sift_scope_pack_subs(raw_obj, start, (uint32) len, spans, nspans, SIFT_SCOPE_PACK_LEVEL, &whole, NULL);
	one_page = whole.len <= SIFT_PAGE_PAYLOAD;
	pfree(whole.data);
	return one_page ? 1 : SIFT_PAYLOAD_PAGES(len);
}

/* Enough chunks for no read to decode more than one hot page or one cold block */
static uint32
choose_nchunks(uint64 hot, uint64 cold_bytes)
{
	uint64		by_cold = (cold_bytes + SIFT_SCOPE_CHUNK_BYTES - 1) / SIFT_SCOPE_CHUNK_BYTES;

	return (uint32) Max(1, Min(Max(hot, by_cold), SIFT_SCOPE_CTREE_MAX_CHUNKS));
}

static uint32
raw_range_crc(const SiftScopeSection *raw_obj, uint64 off, uint32 len)
{
	pg_crc32c	crc;
	char	   *buf = palloc(SIFT_SCOPE_CHUNK_BYTES);
	uint32		at = 0;

	INIT_CRC32C(crc);
	while (at < len)
	{
		uint32		n = Min(SIFT_SCOPE_CHUNK_BYTES, len - at);

		raw_read(raw_obj, off + at, n, buf);
		COMP_CRC32C(crc, buf, n);
		at += n;
	}
	FIN_CRC32C(crc);
	pfree(buf);
	return crc;
}

/*
 * Writes raw [start, start + rlen) as one key-range chunk: the old chunk at old_off as it is when it packed the same bytes at the same place
 * (old_len > 0: an object of the same layout; and old_crc the same), else packed; its offset and the crc of its bytes into *off and *crc
 */
static uint32
put_chunk(const SiftScopeSection *raw_obj, SiftScopeWrite *out, uint64 start, uint32 rlen, const ScopePlaneSpan *spans, uint32 nspans, int level,
		  ScopeChunkReader *old, uint64 old_off, uint32 old_len, uint32 old_crc, uint64 *off, uint32 *crc, ScopeSubIndexPatch *patch)
{
	*off = out->len;
	*crc = 0;
	*patch = (ScopeSubIndexPatch) {0};
	if (rlen == 0)
		return 0;
	*crc = raw_range_crc(raw_obj, start, rlen);
	if (old_len > 0 && old_crc == *crc)
	{
		if (old_len <= SIFT_PAGE_PAYLOAD)
		{
			char	   *buf = palloc(old_len);

			sift_part_read_section_bytes(old->rel, old->part, old->sec, old_off, old_len, buf);
			*off = write_chunk(out, buf, old_len);
			pfree(buf);
		}
		else
		{
			char	   *buf = palloc(SIFT_SCOPE_CHUNK_BYTES);
			uint32		at = 0;

			*off = out->len;
			while (at < old_len)
			{
				uint32		n = Min(SIFT_SCOPE_CHUNK_BYTES, old_len - at);

				sift_part_read_section_bytes(old->rel, old->part, old->sec, old_off + at, n, buf);
				sift_scope_write(out, buf, n);
				at += n;
			}
			pfree(buf);
		}
		return old_len;
	}
	if (rlen <= SIFT_SCOPE_CHUNK_BYTES)
	{
		StringInfoData blob;
		uint32		blen;

		sift_scope_pack_subs(raw_obj, start, rlen, spans, nspans, level, &blob, NULL);
		blen = (uint32) blob.len;
		*off = write_chunk(out, blob.data, blen);
		pfree(blob.data);
		return blen;
	}
	{
		uint64		plen;

		*off = out->len;
		plen = sift_scope_pack_subs_to(raw_obj, start, rlen, spans, nspans, level, out, NULL, patch);
		if (plen > UINT32_MAX)
			ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED),
							errmsg("scope summary packed chunk exceeds 4 GiB limit"),
							errhint("Use fewer keys per member or cluster the scope.")));
		return (uint32) plen;
	}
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
	bool		reusable;
	ScopeSubIndexPatch patches[2 * SIFT_SCOPE_CTREE_MAX_CHUNKS + 2];
	uint32		npatches = 0;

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

	nchunks = (uint16) choose_nchunks(hot_chunks(raw_obj, cold_end, hot_data_len, spans, (uint32) nspans), cold_data_len);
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

	reusable = old_ctree != NULL && old_ctree->hdr.nchunks == nchunks && old_ctree->cold_end == cold_end &&
		old_ctree->hot_hdr_start == hot_hdr_start && (int) old_ctree->nspans == nspans &&
		(nspans == 0 || memcmp(old_ctree->spans, spans, (Size) nspans * sizeof(ScopePlaneSpan)) == 0);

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

	if (hot_hdr_raw_len > MaxAllocSize || out->len > UINT32_MAX)
		ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED),
						errmsg("scope summary hot header exceeds size limit"),
						errhint("Use fewer keys per member or cluster the scope.")));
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

	/* 2. Hot Stream chunks, 3. Cold Stream chunks */
	for (uint16 c = 0; c < nchunks; c++)
	{
		const ScopeKeyRangeChunk *was = reusable && (chunk_dirty == NULL || !chunk_dirty[c]) ? &old_ctree->chunks[c] : NULL;
		uint64		s0 = (hot_data_len * c) / nchunks;
		uint64		hraw = (hot_data_len * (c + 1)) / nchunks - s0;
		ScopeSubIndexPatch patch = {0};

		if (hraw > UINT32_MAX)
			ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED),
							errmsg("scope summary hot chunk exceeds 4 GiB limit"),
							errhint("Use fewer keys per member or cluster the scope.")));
		chunks[c].hot_raw_len = (uint32) hraw;
		chunks[c].hot_len = put_chunk(raw_obj, out, cold_end + s0, chunks[c].hot_raw_len, spans, (uint32) nspans, stream_level(hot_data_len), old_ctree,
									  was != NULL ? was->hot_off : 0, was != NULL && was->hot_raw_len == chunks[c].hot_raw_len ? was->hot_len : 0,
									  was != NULL ? was->hot_crc : 0, &chunks[c].hot_off, &chunks[c].hot_crc, &patch);
		if (patch.index != NULL)
			patches[npatches++] = patch;
	}
	cth.cold_stream_off = out->len;
	for (uint16 c = 0; c < nchunks; c++)
	{
		const ScopeKeyRangeChunk *was = reusable && (chunk_dirty == NULL || !chunk_dirty[c]) ? &old_ctree->chunks[c] : NULL;
		uint64		c0 = (cold_data_len * c) / nchunks;
		uint64		craw = (cold_data_len * (c + 1)) / nchunks - c0;
		ScopeSubIndexPatch patch = {0};

		if (craw > UINT32_MAX)
			ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED),
							errmsg("scope summary cold chunk exceeds 4 GiB limit"),
							errhint("Use fewer keys per member or cluster the scope.")));
		chunks[c].cold_raw_len = (uint32) craw;
		chunks[c].cold_len = put_chunk(raw_obj, out, c0, chunks[c].cold_raw_len, spans, (uint32) nspans, stream_level(cold_data_len), old_ctree,
									   was != NULL ? was->cold_off : 0, was != NULL && was->cold_raw_len == chunks[c].cold_raw_len ? was->cold_len : 0,
									   was != NULL ? was->cold_crc : 0, &chunks[c].cold_off, &chunks[c].cold_crc, &patch);
		if (patch.index != NULL)
			patches[npatches++] = patch;
	}

	/* 4. Pack separate ent_route / member_keys chunk & entity_month ZSTD chunk */
	if (route_raw_len > 0)
	{
		ScopeSubIndexPatch patch = {0};

		cth.reserved[0] = out->len;
		cth.reserved[1] = sift_scope_pack_subs_to(raw_obj, route_start, route_raw_len, NULL, 0, stream_level(route_raw_len), out, NULL, &patch);
		if (patch.index != NULL)
			patches[npatches++] = patch;
	}
	if (em_raw_len > 0)
	{
		ScopeSubIndexPatch patch = {0};

		em_off = out->len;
		em_len = sift_scope_pack_subs_to(raw_obj, em_start, em_raw_len, NULL, 0, stream_level(em_raw_len), out, NULL, &patch);
		if (patch.index != NULL)
			patches[npatches++] = patch;
	}
	cth.chunks_off = chunks_off;
	if (out->write_at != NULL)
	{
		out->write_at(out->arg, hdr_off, &cth, sizeof(cth));
		out->write_at(out->arg, chunks_off, chunks, (uint64) nchunks * sizeof(*chunks));
		out->write_at(out->arg, em_meta_off, &em_off, sizeof(em_off));
		out->write_at(out->arg, em_meta_off + sizeof(em_off), &em_len, sizeof(em_len));
		for (uint32 p = 0; p < npatches; p++)
			out->write_at(out->arg, patches[p].idx_off, patches[p].index, (uint64) patches[p].nsub * sizeof(ScopeSubChunk));
	}
	else if (out->read == NULL)
	{
		StringInfo	si = out->arg;

		memcpy(si->data + hdr_off, &cth, sizeof(cth));
		memcpy(si->data + chunks_off, chunks, (Size) nchunks * sizeof(*chunks));
		memcpy(si->data + em_meta_off, &em_off, sizeof(em_off));
		memcpy(si->data + em_meta_off + sizeof(em_off), &em_len, sizeof(em_len));
		for (uint32 p = 0; p < npatches; p++)
			memcpy(si->data + patches[p].idx_off, patches[p].index, (Size) patches[p].nsub * sizeof(ScopeSubChunk));
	}
	for (uint32 p = 0; p < npatches; p++)
		pfree(patches[p].index);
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

/* The raw_len bytes of the chunk of len bytes at off, which start at base_off of the object, into raw */
static void
read_chunk(ScopeChunkReader *r, uint64 off, uint32 len, uint64 base_off, uint32 raw_len, char *raw)
{
	char	   *packed;

	if (raw_len == 0)
		return;
	packed = palloc(len);
	sift_part_read_section_bytes(r->rel, r->part, r->sec, off, len, packed);
	if (!zstd_unpack_range(r->rel, r->part, packed, len, base_off, raw_len, r->spans, r->nspans, raw))
		SIFT_SEG_CORRUPT(r->rel, r->part->hdr.part_gen, "Invalid compressed scope chunk.");
	pfree(packed);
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
	read_chunk(r, ch->hot_off, ch->hot_len, r->cold_end + ((r->hot_hdr_start - r->cold_end) * c) / r->hdr.nchunks, ch->hot_raw_len, raw);
	sift_scope_hot_put_chunk(r->hot_pin, c, raw, ch->hot_raw_len);
	r->hot_buf[c] = raw;
	return raw;
}

static const char *
reader_cold_chunk(ScopeChunkReader *r, uint16 c)
{
	const ScopeKeyRangeChunk *ch = &r->chunks[c];

	if (r->cold_buf[c] == NULL)
	{
		r->cold_buf[c] = MemoryContextAlloc(r->cx, Max(ch->cold_raw_len, 1));
		read_chunk(r, ch->cold_off, ch->cold_len, (r->cold_end * c) / r->hdr.nchunks, ch->cold_raw_len, r->cold_buf[c]);
	}
	return r->cold_buf[c];
}

static const char *
reader_route(ScopeChunkReader *r)
{
	uint64		raw_len = r->tail_start - r->route_start;
	uint64		off = r->hdr.reserved[0],
				len = r->hdr.reserved[1];
	char	   *packed;

	if (r->route_buf != NULL || raw_len == 0)
		return r->route_buf;
	/* check-memory: allow route section of one scope summary */
	r->route_buf = MemoryContextAllocHuge(r->cx, raw_len);
	/* check-memory: allow compressed route chunk freed immediately after unpack */
	packed = MemoryContextAllocHuge(CurrentMemoryContext, Max(len, 1));
	sift_part_read_section_bytes(r->rel, r->part, r->sec, off, len, packed);
	if (!zstd_unpack_range(r->rel, r->part, packed, len, 0, raw_len, NULL, 0, r->route_buf))
		SIFT_SEG_CORRUPT(r->rel, r->part->hdr.part_gen, "Invalid compressed scope route chunk.");
	pfree(packed);
	return r->route_buf;
}

static const char *
reader_em(ScopeChunkReader *r)
{
	uint64		raw_len = r->route_start - r->em_start;
	char	   *packed;

	if (r->em_buf != NULL || raw_len == 0)
		return r->em_buf;
	/* check-memory: allow entity_month section of one scope summary */
	r->em_buf = MemoryContextAllocHuge(r->cx, raw_len);
	/* check-memory: allow compressed entity_month chunk freed immediately after unpack */
	packed = MemoryContextAllocHuge(CurrentMemoryContext, Max(r->em_len, 1));
	sift_part_read_section_bytes(r->rel, r->part, r->sec, r->em_off, r->em_len, packed);
	if (!zstd_unpack_range(r->rel, r->part, packed, r->em_len, 0, raw_len, NULL, 0, r->em_buf))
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

void
sift_ctree_set_rel(void *arg, void *rel)
{
	ScopeChunkReader *r = arg;

	if (r != NULL)
		r->rel = (Relation) rel;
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
	if (r->hot_pin != NULL)
	{
		sift_scope_hot_set_relhash(r->hot_pin, sift_f2_rel_hash(rel));
		r->cleanup_cb.func = sift_ctree_close;
		r->cleanup_cb.arg = r;
		MemoryContextRegisterResetCallback(r->cx, &r->cleanup_cb);
	}
	obj = (SiftScopeSection) {.len = r->rawlen, .read = ctree_read, .arg = r};
	if (!sift_scope_meta_open_range(m, &obj, flags))
	{
		sift_ctree_close(r);
		return false;
	}
	m->chunk_reader = r;
	m->chunk_close = sift_ctree_close;
	m->chunk_rebind = sift_ctree_set_rel;
	return true;
}
