/*
 * col/f2/scope/chunk_pack.c - Packs a flat Format 2 scope summary into a Chunked/Page-Tree SEC_SCOPE_HDR stream:
 *   - LZ4 hot_hdr (KEYDIR, DIMS_META, MAP_MEAS, HDR, section dir, trailer)
 *   - Hot Stream and Cold Stream key-range-aligned chunks (ZSTD + byte-plane transposition)
 *   - Independent sub-chunked ZSTD sections for SEC_SCOPE_DICT, SEC_SCOPE_ENTITY_MONTH, and SEC_SCOPE_ENT_ROUTE / SEC_SCOPE_MEMBER_KEYS
 *   - Per-chunk and per-sub-chunk verbatim reuse on incremental refresh (honoring chunk_dirty)
 */
#include "postgres.h"

#include "utils/memutils.h"

#include "col/compress.h"
#include "col/f2/cube/emit_stream.h"
#include "col/f2/scope/chunk_tree.h"
#include "col/f2/store/store.h"
#include "core/f2/meta.h"
#include "core/memtrack.h"
#include "core/page_io.h"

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
	uint32		f[2];
	uint64		extra,
				span_off,
				span_bytes;

	*emit = false;
	if (e->len < 16)
		return false;
	raw_read(obj, e->off + e->len - 16, sizeof(f), f);
	extra = (f[1] & SIFT_SEC_FOOTER_OFF64) != 0 ? (uint64) f[0] * sizeof(uint32) : 0;
	span_bytes = (uint64) f[0] * width;
	if (span_bytes > e->len - 16 || extra > e->len - 16 - span_bytes)
		return false;
	span_off = e->off + e->len - 16 - extra - span_bytes;
	/* ScopePlaneSpan.off is uint32 on disk: skip transposition past 4 GiB */
	if (span_off <= UINT32_MAX && span_bytes <= UINT32_MAX - span_off)
	{
		*span = (ScopePlaneSpan) {
			.off = (uint32) span_off,
			.nrec = f[0],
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

typedef struct ClipSpan
{
	uint32		at;
	uint32		nrec;
	uint32		width;
} ClipSpan;

static uint32
collect_clipped_spans(uint64 off, uint32 len, const ScopePlaneSpan *spans, uint32 nspans, ClipSpan *out)
{
	uint32		n = 0;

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
		out[n++] = (ClipSpan) {
			.at = (uint32) (s_off + (uint64) first * s->width - off),
			.nrec = end - first,
			.width = s->width
		};
	}
	return n;
}

static bool
spans_match_relative(uint64 old_off, uint64 new_off, uint32 len,
					 const ScopePlaneSpan *old_spans, uint32 old_nspans,
					 const ScopePlaneSpan *new_spans, uint32 new_nspans)
{
	ClipSpan	a[SIFT_SCOPE_SECTIONS_CAP],
				b[SIFT_SCOPE_SECTIONS_CAP];
	uint32		na = collect_clipped_spans(old_off, len, old_spans, old_nspans, a);
	uint32		nb = collect_clipped_spans(new_off, len, new_spans, new_nspans, b);

	if (na != nb)
		return false;
	return na == 0 || memcmp(a, b, (Size) na * sizeof(ClipSpan)) == 0;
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

/* A stream that may pack into one page: up to two sub-chunks */
static bool
small_stream(uint64 len)
{
	return len <= SIFT_SCOPE_COMPACT_BYTES;
}

static int
stream_level(uint64 len)
{
	return small_stream(len) ? SIFT_SCOPE_PACK_LEVEL : SIFT_SCOPE_BULK_LEVEL;
}

/* The hot chunks no read of which decodes more than one page: 1 when the whole stream packs into one, else sized by its packed pages */
static uint64
hot_chunks(const SiftScopeSection *raw_obj, uint64 start, uint64 len, const ScopePlaneSpan *spans, uint32 nspans)
{
	StringInfoData whole;
	uint64		pages;

	if (len > SIFT_SCOPE_CHUNK_BYTES)
		return SIFT_PAYLOAD_PAGES(len);
	sift_scope_pack_subs(raw_obj, start, (uint32) len, spans, nspans, SIFT_SCOPE_PACK_LEVEL, &whole, NULL);
	pages = whole.len <= SIFT_PAGE_PAYLOAD ? 1 : Min(SIFT_PAYLOAD_PAGES(len), SIFT_PAYLOAD_PAGES((uint64) whole.len + (uint64) whole.len / 4));
	pfree(whole.data);
	return pages;
}

static uint32
choose_nchunks(uint64 hot, uint64 cold_bytes)
{
	uint64		by_cold = cold_bytes <= SIFT_SCOPE_COMPACT_BYTES ? 1 : (cold_bytes + SIFT_SCOPE_CHUNK_BYTES - 1) / SIFT_SCOPE_CHUNK_BYTES;

	return (uint32) Max(1, Min(Max(hot, by_cold), SIFT_SCOPE_CTREE_MAX_CHUNKS));
}

/* Packs a single blob (<= 128 KiB) with optional L1 exact-member delta and byte-plane transposition */
static void
pack_single_blob(const SiftScopeSection *raw_obj, uint64 start, uint32 rlen, uint64 cold_end,
				 const ScopePlaneSpan *spans, uint32 nspans, int level, StringInfo out, uint32 *raw_crc_out)
{
	char	   *raw = palloc(rlen);
	char	   *work = NULL;
	char	   *planes = NULL;
	const char *zsrc;
	Size		cap = Max(sift_colz_bound(SIFT_CC_ALG_ZSTD, rlen), (Size) rlen);
	char	   *packed = palloc(cap);
	Size		clen;
	uint32		crc,
				nsub = 1,
				take;
	bool		l1_delta = false,
				transposed = false,
				compressed;
	ScopeSubChunk sub;

	raw_read(raw_obj, start, rlen, raw);
	crc = sift_crc32c(raw, rlen);
	if (raw_crc_out != NULL)
		*raw_crc_out = crc;
	zsrc = raw;
	if (spans != NULL && nspans > 0)
	{
		work = palloc(rlen);
		l1_delta = sift_scope_l1_exact_delta(work, raw, start, rlen, cold_end, spans, nspans, true);
		if (l1_delta)
			zsrc = work;
		planes = palloc(rlen);
		transposed = sift_scope_chunk_planes(planes, zsrc, start, rlen, spans, nspans, true);
		if (transposed)
			zsrc = planes;
	}
	clen = sift_colz_compress(SIFT_CC_ALG_ZSTD, level, zsrc, rlen, packed, cap);
	compressed = clen > 0 && clen < (Size) rlen;
	take = compressed ? (uint32) clen : rlen;
	sub = (ScopeSubChunk) {
		.off = sizeof(nsub) + sizeof(sub),
		.len = take | (compressed && transposed ? SIFT_SCOPE_SUB_PLANES : 0) | (compressed && l1_delta ? SIFT_SCOPE_SUB_L1_DELTA : 0),
		.crc = crc
	};
	initStringInfo(out);
	appendBinaryStringInfo(out, (const char *) &nsub, sizeof(nsub));
	appendBinaryStringInfo(out, (const char *) &sub, sizeof(sub));
	appendBinaryStringInfo(out, compressed ? packed : raw, (int) take);
	pfree(packed);
	if (planes != NULL)
		pfree(planes);
	if (work != NULL)
		pfree(work);
	pfree(raw);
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

/* Writes raw [start, start + rlen) as one chunk: copies old compressed bytes verbatim when CRC/len/plane-span match */
static uint32
put_chunk(const SiftScopeSection *raw_obj, SiftScopeWrite *out, uint64 start, uint32 rlen, uint64 cold_end, const ScopePlaneSpan *spans, uint32 nspans, int level,
		  bool align_page, ScopeChunkReader *old, uint64 old_off, uint32 old_len, uint32 old_crc, bool can_reuse, uint64 *off, uint32 *crc, ScopeSubIndexPatch *patch)
{
	uint32	   *pack_crc = crc;

	*off = out->len;
	*crc = 0;
	*patch = (ScopeSubIndexPatch) {0};
	if (rlen == 0)
		return 0;
#ifdef SIFT_TESTING
	sift_f2_scope_chunk_stats.last_total_chunks++;
#endif
	if (can_reuse && old != NULL && old_len > 0)
	{
		*crc = raw_range_crc(raw_obj, start, rlen);
		pack_crc = NULL;
		if (old_crc == *crc)
		{
			if (align_page && old_len <= SIFT_PAGE_PAYLOAD)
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
#ifdef SIFT_TESTING
			sift_f2_scope_chunk_stats.last_reused_chunks++;
#endif
			return old_len;
		}
	}
	if (rlen <= SIFT_SCOPE_CHUNK_BYTES)
	{
		StringInfoData blob;
		uint32		blen;

		pack_single_blob(raw_obj, start, rlen, cold_end, spans, nspans, level, &blob, pack_crc);
		blen = (uint32) blob.len;
		if (align_page)
			*off = write_chunk(out, blob.data, blen);
		else
		{
			*off = out->len;
			sift_scope_write(out, blob.data, blen);
		}
		pfree(blob.data);
		return blen;
	}
	{
		uint64		plen;

		*off = out->len;
		plen = sift_scope_pack_subs_to(raw_obj, start, rlen, spans, nspans, level, out, pack_crc, patch);
		if (plen > UINT32_MAX)
			ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED),
							errmsg("scope summary packed chunk exceeds 4 GiB limit"),
							errhint("Use fewer keys per member or cluster the scope.")));
		return (uint32) plen;
	}
}

/* Packs an independent sub-chunked section (dict / entity_month / route), copying unchanged 64 KiB sub-chunks verbatim from old_ctree */
static uint64
pack_or_reuse_subs(const SiftScopeSection *raw_obj, uint64 start, uint64 raw_len, int level, SiftScopeWrite *out,
				   ScopeChunkReader *old_ctree, uint64 old_blob_off, uint64 old_blob_len, uint64 old_raw_len,
				   ScopeSubIndexPatch *patch)
{
	uint32		old_nsub = 0;
	ScopeSubChunk *old_idx = NULL;
	uint64		nsub64;
	uint32		nsub;
	ScopeSubChunk *new_idx;
	uint64		base_off,
				idx_off;
	Size		comp_cap;
	char	   *raw_buf,
			   *comp_buf;

	*patch = (ScopeSubIndexPatch) {0};
	if (raw_len == 0)
		return 0;
	if (old_ctree == NULL || old_blob_len < sizeof(uint32) || old_raw_len == 0)
		return sift_scope_pack_subs_to(raw_obj, start, raw_len, NULL, 0, level, out, NULL, patch);

	sift_part_read_section_bytes(old_ctree->rel, old_ctree->part, old_ctree->sec, old_blob_off, sizeof(old_nsub), &old_nsub);
	if (old_nsub == 0 || (uint64) sizeof(uint32) + (uint64) old_nsub * sizeof(ScopeSubChunk) > old_blob_len)
		return sift_scope_pack_subs_to(raw_obj, start, raw_len, NULL, 0, level, out, NULL, patch);

	nsub64 = (raw_len + SIFT_SCOPE_CHUNK_BYTES - 1) / SIFT_SCOPE_CHUNK_BYTES;
	if (nsub64 > MaxAllocSize / sizeof(ScopeSubChunk))
		ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED),
						errmsg("scope summary packed section exceeds sub-chunk limit"),
						errhint("Use fewer keys per member or cluster the scope.")));
	nsub = (uint32) nsub64;
	old_idx = palloc((Size) old_nsub * sizeof(ScopeSubChunk));
	sift_part_read_section_bytes(old_ctree->rel, old_ctree->part, old_ctree->sec,
								 old_blob_off + sizeof(uint32), (uint64) old_nsub * sizeof(ScopeSubChunk), old_idx);
	new_idx = palloc0((Size) nsub * sizeof(ScopeSubChunk));
	comp_cap = Max(sift_colz_bound(SIFT_CC_ALG_ZSTD, SIFT_SCOPE_CHUNK_BYTES), SIFT_SCOPE_CHUNK_BYTES);
	raw_buf = palloc(SIFT_SCOPE_CHUNK_BYTES);
	comp_buf = palloc(comp_cap);

	base_off = out->len;
	sift_scope_write(out, &nsub, sizeof(nsub));
	idx_off = out->len;
	sift_scope_write(out, new_idx, (uint64) nsub * sizeof(ScopeSubChunk));

	for (uint32 i = 0; i < nsub; i++)
	{
		const uint64 off = (uint64) i * SIFT_SCOPE_CHUNK_BYTES;
		const uint32 sub_len = (uint32) Min((uint64) SIFT_SCOPE_CHUNK_BYTES, raw_len - off);
		const uint64 sub_out_off = out->len - base_off;
		uint32		crc;
		bool		reused = false;

		CHECK_FOR_INTERRUPTS();
		raw_read(raw_obj, start + off, sub_len, raw_buf);
		crc = sift_crc32c(raw_buf, sub_len);
		if (i < old_nsub)
		{
			const uint64 old_sub_off = (uint64) i * SIFT_SCOPE_CHUNK_BYTES;
			const uint32 old_sub_raw = old_sub_off < old_raw_len ? (uint32) Min((uint64) SIFT_SCOPE_CHUNK_BYTES, old_raw_len - old_sub_off) : 0;
			const uint32 old_packed = old_idx[i].len & ~SIFT_SCOPE_SUB_PLANES;

			if ((old_idx[i].len & SIFT_SCOPE_SUB_PLANES) == 0 && old_sub_raw == sub_len &&
				old_idx[i].crc == crc && old_packed > 0 && old_packed <= sub_len &&
				old_idx[i].off <= old_blob_len && old_packed <= old_blob_len - old_idx[i].off)
			{
				sift_part_read_section_bytes(old_ctree->rel, old_ctree->part, old_ctree->sec,
											 old_blob_off + old_idx[i].off, old_packed, comp_buf);
				sift_scope_write(out, comp_buf, old_packed);
				new_idx[i] = (ScopeSubChunk) {.off = sub_out_off, .len = old_packed, .crc = crc};
				reused = true;
			}
		}
		if (!reused)
		{
			Size		clen = sift_colz_compress(SIFT_CC_ALG_ZSTD, level, raw_buf, sub_len, comp_buf, comp_cap);
			bool		comp = clen > 0 && clen < (Size) sub_len;
			uint32		take = comp ? (uint32) clen : sub_len;

			sift_scope_write(out, comp ? comp_buf : raw_buf, take);
			new_idx[i] = (ScopeSubChunk) {.off = sub_out_off, .len = take, .crc = crc};
		}
	}
	pfree(comp_buf);
	pfree(raw_buf);
	pfree(old_idx);
	*patch = (ScopeSubIndexPatch) {.idx_off = idx_off, .nsub = nsub, .index = new_idx};
	return out->len - base_off;
}

void
sift_scope_ctree_pack(const SiftScopeSection *raw_obj, SiftScopeWrite *out,
					  ScopeChunkReader *old_ctree, const bool *chunk_dirty)
{
	sift_scope_ctree_pack_ex(raw_obj, out, old_ctree, chunk_dirty, SIFT_SCOPE_CHUNK_MAX_RAW);
}

void
sift_scope_ctree_pack_ex(const SiftScopeSection *raw_obj, SiftScopeWrite *out,
						 ScopeChunkReader *old_ctree, const bool *chunk_dirty,
						 uint64 chunk_max_raw)
{
	SiftScopeTrailer tr;
	SiftScopeSecEntry dir[SIFT_SCOPE_SECTIONS_CAP];
	SiftScopeMetaHeader mh = {0};
	ScopePlaneSpan spans[SIFT_SCOPE_SECTIONS_CAP];
	int			nspans;
	uint64		cold_end = 0,
				hot_hdr_start = 0,
				dict_start = 0,
				dict_off = 0,
				dict_len = 0,
				dict_meta_off = 0,
				em_start = 0,
				em_off = 0,
				em_len = 0,
				em_meta_off = 0,
				route_start = 0,
				tail_start;
	bool		have_cold_end = false,
				have_hot_hdr = false,
				have_dict = false,
				have_em = false,
				have_route = false;
	uint64		hdr_off = 0,
				chunks_off = 0;
	ScopeChunkTreeHdr cth = {.magic = SIFT_SCOPE_CTREE_MAGIC, .version = SIFT_SCOPE_CTREE_VER};
	ScopeKeyRangeChunk *chunks;
	ScopeStreamSeg hot_segs[SIFT_SCOPE_CTREE_MAX_CHUNKS],
				cold_segs[SIFT_SCOPE_CTREE_MAX_CHUNKS];
	uint16		nhot_segs,
				ncold_segs,
				nchunks,
				target;
	ScopeKeyLayout kl = {.obj = raw_obj};
	uint64		hot_data_len,
				cold_data_len,
				dict_raw_len,
				em_raw_len,
				route_raw_len,
				hot_hdr_raw_len;
	char	   *hot_hdr_buf;
	StringInfoData hot_hdr_lz4;
	ScopeSubIndexPatch patches[2 * SIFT_SCOPE_CTREE_MAX_CHUNKS + 3];
	uint32		npatches = 0;

#ifdef SIFT_TESTING
	sift_f2_scope_chunk_stats.last_reused_chunks = 0;
	sift_f2_scope_chunk_stats.last_total_chunks = 0;
#endif
	nspans = sift_scope_plane_spans(raw_obj, spans);
	SIFT_INVARIANT(nspans >= 0, "scope summary: invalid chunk layout");
	raw_read(raw_obj, raw_obj->len - sizeof(tr), sizeof(tr), &tr);
	raw_read(raw_obj, tr.dir_off, tr.nsec * sizeof(*dir), dir);
	tail_start = tr.dir_off;
	for (uint32 i = 0; i < tr.nsec; i++)
	{
		if (dir[i].tag == SEC_SCOPE_HDR)
			raw_read(raw_obj, dir[i].off, sizeof(mh), &mh);
		if (dir[i].tag == SEC_SCOPE_L1)
		{
			uint32		nrec;
			uint64		roff,
						pool;
			bool		off64;

			if (sift_scope_read_footer_meta(raw_obj, &dir[i], sizeof(SiftScopeL1Node), &nrec, &roff, &pool, &off64))
			{
				kl.l1_descs_base = roff;
				kl.l1_nnodes = nrec;
				kl.l1_off64 = off64;
				kl.l1_hi_base = roff + (uint64) nrec * sizeof(SiftScopeL1Node);
			}
		}
		if (dir[i].tag == SEC_SCOPE_L2 && !have_cold_end)
		{
			uint32		nrec;
			uint64		roff,
						pool;

			cold_end = dir[i].off;
			have_cold_end = true;
			if (sift_scope_read_footer_meta(raw_obj, &dir[i], sizeof(SiftScopeL2Root), &nrec, &roff, &pool, NULL))
				kl.l2_roots_base = roff;
		}
		if (dir[i].tag == SEC_SCOPE_KEYDIR && !have_hot_hdr)
		{
			hot_hdr_start = dir[i].off;
			have_hot_hdr = true;
		}
		if (dir[i].tag == SEC_SCOPE_DICT && !have_dict)
		{
			dict_start = dir[i].off;
			have_dict = true;
		}
		if (dir[i].tag == SEC_SCOPE_ENTITY_MONTH && !have_em)
		{
			em_start = dir[i].off;
			have_em = true;
		}
		if ((dir[i].tag == SEC_SCOPE_ENT_ROUTE || dir[i].tag == SEC_SCOPE_MEMBER_KEYS) && !have_route)
		{
			route_start = dir[i].off;
			have_route = true;
		}
	}
	if (!have_route)
		route_start = tail_start;
	if (!have_em)
		em_start = route_start;
	if (!have_dict)
		dict_start = em_start;
	if (!have_hot_hdr)
		hot_hdr_start = dict_start;
	if (!have_cold_end)
		cold_end = hot_hdr_start;

	cold_data_len = cold_end;
	hot_data_len = hot_hdr_start - cold_end;
	hot_hdr_raw_len = (dict_start - hot_hdr_start) + (raw_obj->len - tail_start);
	dict_raw_len = em_start - dict_start;
	em_raw_len = route_start - em_start;
	route_raw_len = tail_start - route_start;
	kl.nkeys = mh.nkeys;

	target = (uint16) choose_nchunks(hot_chunks(raw_obj, cold_end, hot_data_len, spans, (uint32) nspans), cold_data_len);
	if (target > 1 && kl.nkeys > 1 && (hot_data_len + cold_data_len) >= 16 * SIFT_SCOPE_CHUNK_BYTES)
		target = (uint16) Min((uint32) SIFT_SCOPE_CTREE_MAX_CHUNKS, Max((uint32) target, (uint32) 128));
	if (old_ctree != NULL && old_ctree->hdr.nchunks > 1 && old_ctree->hdr.nchunks <= SIFT_SCOPE_CTREE_MAX_CHUNKS &&
		old_ctree->rawlen > 0 && raw_obj->len >= old_ctree->rawlen / 2 && raw_obj->len <= old_ctree->rawlen * 2)
		target = old_ctree->hdr.nchunks;

	nhot_segs = sift_scope_partition_stream_ex(&kl, dir, tr.nsec, cold_end, hot_hdr_start, target, chunk_max_raw, hot_segs);
	ncold_segs = sift_scope_partition_stream_ex(&kl, dir, tr.nsec, 0, cold_end, target, chunk_max_raw, cold_segs);
	nchunks = Max(1, Max(nhot_segs, ncold_segs));
	chunks = palloc0(nchunks * sizeof(*chunks));

	for (uint16 c = 0; c < nchunks; c++)
	{
		const ScopeStreamSeg *ks = (c < nhot_segs && hot_segs[c].has_keys) ? &hot_segs[c] :
			(c < ncold_segs && cold_segs[c].has_keys) ? &cold_segs[c] : NULL;

		if (ks != NULL && kl.l2_roots_base > 0)
		{
			SiftScopeL2Root r0,
						r1;

			chunks[c].key_first = ks->k0;
			chunks[c].key_count = ks->k1 - ks->k0;
			raw_read(raw_obj, kl.l2_roots_base + (uint64) ks->k0 * sizeof(r0), sizeof(r0), &r0);
			raw_read(raw_obj, kl.l2_roots_base + (uint64) (ks->k1 - 1) * sizeof(r1), sizeof(r1), &r1);
			chunks[c].key_lo = r0.scope_key;
			chunks[c].key_hi = r1.scope_key;
			chunks[c].l1_first = r0.l1_first;
			chunks[c].l1_count = (r1.l1_first + r1.l1_count) - r0.l1_first;
		}
	}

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
	sift_scope_write(out, &dict_start, sizeof(dict_start));
	dict_meta_off = out->len;
	sift_scope_write(out, &dict_off, sizeof(dict_off));
	sift_scope_write(out, &dict_len, sizeof(dict_len));

	if (hot_hdr_raw_len > MaxAllocSize || out->len > UINT32_MAX)
		ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED),
						errmsg("scope summary hot header exceeds size limit"),
						errhint("Use fewer keys per member or cluster the scope.")));
	/* check-memory: allow hot_hdr metadata fits in summary header */
	hot_hdr_buf = MemoryContextAllocHuge(CurrentMemoryContext, Max(hot_hdr_raw_len, 1));
	raw_read(raw_obj, hot_hdr_start, dict_start - hot_hdr_start, hot_hdr_buf);
	raw_read(raw_obj, tail_start, raw_obj->len - tail_start, hot_hdr_buf + (dict_start - hot_hdr_start));
	lz4_pack_block(hot_hdr_buf, (uint32) hot_hdr_raw_len, &hot_hdr_lz4);
	cth.hot_hdr_off = (uint32) out->len;
	cth.hot_hdr_len = hot_hdr_lz4.len;
	cth.hot_hdr_raw_len = (uint32) hot_hdr_raw_len;
	cth.hot_hdr_crc = sift_crc32c(hot_hdr_buf, hot_hdr_raw_len);
	sift_scope_write(out, hot_hdr_lz4.data, hot_hdr_lz4.len);
	pfree(hot_hdr_lz4.data);
	pfree(hot_hdr_buf);

	/* 2. Hot Stream chunks, 3. Cold Stream chunks (or single inline-page compact blob for small summaries) */
	{
		bool		packed_compact = false;
		const uint64 inline_cap = SIFT_PAGE_PAYLOAD - sizeof(SiftPartHeaderData) - sizeof(SiftSecDirEntry);

		if (nchunks == 1 && cold_data_len > 0 && hot_data_len > 0 &&
			cold_data_len + hot_data_len <= SIFT_SCOPE_COMPACT_BYTES &&
			em_raw_len == 0 && route_raw_len == 0 && dict_raw_len <= SIFT_SCOPE_CHUNK_BYTES)
		{
			StringInfoData compact;
			uint32		whole_crc = 0;
			uint64		dict_bound = dict_raw_len > 0 ? dict_raw_len + sizeof(uint32) + sizeof(ScopeSubChunk) : 0;

			pack_single_blob(raw_obj, 0, (uint32) (cold_data_len + hot_data_len), cold_end,
							 spans, (uint32) nspans, SIFT_SCOPE_PACK_LEVEL, &compact, &whole_crc);
			if (MAXALIGN(out->len + (uint64) compact.len + dict_bound) <= inline_cap)
			{
				chunks[0].hot_raw_len = (uint32) hot_data_len;
				chunks[0].cold_raw_len = (uint32) cold_data_len;
				chunks[0].hot_off = write_chunk(out, compact.data, (uint32) compact.len);
				chunks[0].hot_len = (uint32) compact.len;
				chunks[0].hot_crc = whole_crc;
				chunks[0].cold_off = 0;
				chunks[0].cold_len = 0;
				chunks[0].cold_crc = 0;
				cth.cold_stream_off = out->len;
				packed_compact = true;
#ifdef SIFT_TESTING
				sift_f2_scope_chunk_stats.last_total_chunks = 1;
#endif
			}
			pfree(compact.data);
		}
		if (!packed_compact)
		{
			uint64		old_hot_off = old_ctree != NULL ? old_ctree->cold_end : 0;
			uint64		old_cold_off = 0;
			const bool	old_compact = old_ctree != NULL && old_ctree->hdr.nchunks == 1 &&
				old_ctree->chunks[0].cold_len == 0 && old_ctree->chunks[0].cold_raw_len > 0;

			for (uint16 c = 0; c < nchunks; c++)
			{
				const uint64 h_off = c < nhot_segs ? hot_segs[c].off : hot_hdr_start;
				const uint64 hraw = c < nhot_segs ? hot_segs[c].len : 0;
				const ScopeKeyRangeChunk *was = (old_ctree != NULL && !old_compact && c < old_ctree->hdr.nchunks &&
												 (chunk_dirty == NULL || !chunk_dirty[c])) ? &old_ctree->chunks[c] : NULL;
				bool		can_reuse = false;
				ScopeSubIndexPatch patch = {0};

				if (hraw > UINT32_MAX)
					ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED),
									errmsg("scope summary hot chunk exceeds 4 GiB limit"),
									errhint("Use fewer keys per member or cluster the scope.")));
				if (was != NULL && was->hot_raw_len == (uint32) hraw && was->hot_len > 0)
					can_reuse = spans_match_relative(old_hot_off, h_off, (uint32) hraw,
													 old_ctree->spans, old_ctree->nspans, spans, (uint32) nspans);
				if (old_ctree != NULL && c < old_ctree->hdr.nchunks)
					old_hot_off += old_ctree->chunks[c].hot_raw_len;
				chunks[c].hot_raw_len = (uint32) hraw;
				chunks[c].hot_len = put_chunk(raw_obj, out, h_off, chunks[c].hot_raw_len, cold_end, spans, (uint32) nspans,
											  stream_level(hot_data_len), true, old_ctree,
											  was != NULL ? was->hot_off : 0, was != NULL ? was->hot_len : 0,
											  was != NULL ? was->hot_crc : 0, can_reuse, &chunks[c].hot_off, &chunks[c].hot_crc, &patch);
				if (patch.index != NULL)
					patches[npatches++] = patch;
			}
			cth.cold_stream_off = out->len;
			for (uint16 c = 0; c < nchunks; c++)
			{
				const uint64 c_off = c < ncold_segs ? cold_segs[c].off : cold_end;
				const uint64 craw = c < ncold_segs ? cold_segs[c].len : 0;
				const bool	cold_dirty = chunk_dirty != NULL && chunk_dirty[c] && !(c < nhot_segs && hot_segs[c].has_keys);
				const ScopeKeyRangeChunk *was = (old_ctree != NULL && !old_compact && c < old_ctree->hdr.nchunks && !cold_dirty) ?
					&old_ctree->chunks[c] : NULL;
				bool		can_reuse = false;
				ScopeSubIndexPatch patch = {0};

				if (craw > UINT32_MAX)
					ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED),
									errmsg("scope summary cold chunk exceeds 4 GiB limit"),
									errhint("Use fewer keys per member or cluster the scope.")));
				if (was != NULL && was->cold_raw_len == (uint32) craw && was->cold_len > 0)
					can_reuse = spans_match_relative(old_cold_off, c_off, (uint32) craw,
													 old_ctree->spans, old_ctree->nspans, spans, (uint32) nspans);
				if (old_ctree != NULL && c < old_ctree->hdr.nchunks)
					old_cold_off += old_ctree->chunks[c].cold_raw_len;
				chunks[c].cold_raw_len = (uint32) craw;
				chunks[c].cold_len = put_chunk(raw_obj, out, c_off, chunks[c].cold_raw_len, cold_end, spans, (uint32) nspans,
											   stream_level(cold_data_len), false, old_ctree,
											   was != NULL ? was->cold_off : 0, was != NULL ? was->cold_len : 0,
											   was != NULL ? was->cold_crc : 0, can_reuse, &chunks[c].cold_off, &chunks[c].cold_crc, &patch);
				if (patch.index != NULL)
					patches[npatches++] = patch;
			}
		}
	}

	/* 4. Pack independent ZSTD sub-chunked sections: route, entity_month, dictionary (reusing unchanged sub-chunks) */
	if (route_raw_len > 0)
	{
		ScopeSubIndexPatch patch = {0};

		cth.reserved[0] = out->len;
		cth.reserved[1] = pack_or_reuse_subs(raw_obj, route_start, route_raw_len, stream_level(route_raw_len), out,
											 old_ctree,
											 old_ctree != NULL ? old_ctree->hdr.reserved[0] : 0,
											 old_ctree != NULL ? old_ctree->hdr.reserved[1] : 0,
											 old_ctree != NULL ? (old_ctree->tail_start - old_ctree->route_start) : 0,
											 &patch);
		if (patch.index != NULL)
			patches[npatches++] = patch;
	}
	if (em_raw_len > 0)
	{
		ScopeSubIndexPatch patch = {0};

		em_off = out->len;
		em_len = pack_or_reuse_subs(raw_obj, em_start, em_raw_len, stream_level(em_raw_len), out,
									old_ctree,
									old_ctree != NULL ? old_ctree->em_off : 0,
									old_ctree != NULL ? old_ctree->em_len : 0,
									old_ctree != NULL ? (old_ctree->route_start - old_ctree->em_start) : 0,
									&patch);
		if (patch.index != NULL)
			patches[npatches++] = patch;
	}
	if (dict_raw_len > 0)
	{
		ScopeSubIndexPatch patch = {0};

		dict_off = out->len;
		dict_len = pack_or_reuse_subs(raw_obj, dict_start, dict_raw_len, stream_level(dict_raw_len), out,
									  old_ctree,
									  old_ctree != NULL ? old_ctree->dict_off : 0,
									  old_ctree != NULL ? old_ctree->dict_len : 0,
									  old_ctree != NULL ? (old_ctree->em_start - old_ctree->dict_start) : 0,
									  &patch);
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
		out->write_at(out->arg, dict_meta_off, &dict_off, sizeof(dict_off));
		out->write_at(out->arg, dict_meta_off + sizeof(dict_off), &dict_len, sizeof(dict_len));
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
		memcpy(si->data + dict_meta_off, &dict_off, sizeof(dict_off));
		memcpy(si->data + dict_meta_off + sizeof(dict_off), &dict_len, sizeof(dict_len));
		for (uint32 p = 0; p < npatches; p++)
			memcpy(si->data + patches[p].idx_off, patches[p].index, (Size) patches[p].nsub * sizeof(ScopeSubChunk));
	}
	for (uint32 p = 0; p < npatches; p++)
		pfree(patches[p].index);
	pfree(chunks);
}
