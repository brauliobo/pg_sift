/*
 * col/f2/scope/chunk_pack.c - Packs a flat Format 2 scope summary into a Chunked/Page-Tree SEC_SCOPE_HDR stream:
 *   - LZ4 hot_hdr (KEYDIR, DIMS_META, MAP_MEAS, HDR, section dir, trailer)
 *   - Hot Stream and Cold Stream key-range chunks (ZSTD + byte-plane transposition)
 *   - Independent sub-chunked ZSTD sections for SEC_SCOPE_DICT, SEC_SCOPE_ENTITY_MONTH, and SEC_SCOPE_ENT_ROUTE / SEC_SCOPE_MEMBER_KEYS
 */
#include "postgres.h"

#include "utils/memutils.h"

#include "col/compress.h"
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

bool
sift_scope_l1_exact_delta(char *to, const char *from, uint64 off, uint32 len, uint64 cold_end,
						  const ScopePlaneSpan *spans, uint32 nspans, bool put)
{
	const ScopePlaneSpan *l1_span = NULL;
	uint64		footer_off,
				pool_len = 0,
				padded_pool,
				l1_off;
	uint32		footer_nrec = 0;
	bool		moved = false;

	for (uint32 i = 0; i < nspans; i++)
		if (spans[i].width == sizeof(SiftScopeL1Node) && (uint64) spans[i].off < cold_end)
		{
			l1_span = &spans[i];
			break;
		}
	if (l1_span == NULL || l1_span->nrec == 0)
		return false;
	footer_off = (uint64) l1_span->off + (uint64) l1_span->nrec * sizeof(SiftScopeL1Node);
	if ((uint64) l1_span->off < off || footer_off + 16 > off + len)
		return false;
	memcpy(&footer_nrec, from + (footer_off - off), sizeof(footer_nrec));
	memcpy(&pool_len, from + (footer_off - off) + 8, sizeof(pool_len));
	padded_pool = (pool_len + 7) & ~UINT64CONST(7);
	if (footer_nrec != l1_span->nrec || padded_pool > l1_span->off)
		return false;
	l1_off = (uint64) l1_span->off - padded_pool;
	if (l1_off < off)
		return false;
	for (uint32 r = 0; r < l1_span->nrec; r++)
	{
		SiftScopeL1Node nd;
		uint32		nm,
					at;
		uint64		stack_buf[SIFT_SCOPE_EXACT_MEMBERS];
		uint64	   *tmp;

		memcpy(&nd, from + ((uint64) l1_span->off - off) + (uint64) r * sizeof(nd), sizeof(nd));
		if (nd.bloom_len == 0 || (nd.flags & SIFT_L1_HAS_BLOOM) || (nd.bloom_len & 7) != 0)
			continue;
		nm = nd.bloom_len / 8;
		if (nm <= 1 || (uint64) nd.bloom_off + nd.bloom_len > pool_len)
			continue;
		if (!moved)
		{
			if (to != from)
				memcpy(to, from, len);
			moved = true;
		}
		at = (uint32) (l1_off + nd.bloom_off - off);
		tmp = nm <= SIFT_SCOPE_EXACT_MEMBERS ? stack_buf : palloc((Size) nm * sizeof(uint64));
		if (put)
		{
			uint64		prev = 0;

			for (uint32 j = 0; j < nm; j++)
			{
				uint64		v;

				memcpy(&v, from + at + (Size) j * 8, 8);
				tmp[j] = v - prev;
				prev = v;
			}
			for (uint32 j = 0; j < nm; j++)
				for (uint32 b = 0; b < 8; b++)
					to[at + b * nm + j] = ((const char *) tmp)[(Size) j * 8 + b];
		}
		else
		{
			uint64		acc = 0;

			for (uint32 j = 0; j < nm; j++)
				for (uint32 b = 0; b < 8; b++)
					((char *) tmp)[(Size) j * 8 + b] = from[at + b * nm + j];
			for (uint32 j = 0; j < nm; j++)
			{
				acc += tmp[j];
				memcpy(to + at + (Size) j * 8, &acc, 8);
			}
		}
		if (tmp != stack_buf)
			pfree(tmp);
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

/* A stream that may pack into one page: up to two sub-chunks */
static bool
small_stream(uint64 len)
{
	return len <= SIFT_SCOPE_COMPACT_BYTES;
}

/* The zstd level of a stream: the slow one buys a small summary its place in the part header page, a larger stream takes many pages at any level */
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

/* Enough chunks for no read to decode more than one hot page or one cold block */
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

/*
 * Writes raw [start, start + rlen) as one key-range chunk: the old chunk at old_off as it is when it packed the same bytes at the same place
 * (old_len > 0: an object of the same layout; and old_crc the same), else packed; its offset and the crc of its bytes into *off and *crc
 */
static uint32
put_chunk(const SiftScopeSection *raw_obj, SiftScopeWrite *out, uint64 start, uint32 rlen, uint64 cold_end, const ScopePlaneSpan *spans, uint32 nspans, int level,
		  bool align_page, ScopeChunkReader *old, uint64 old_off, uint32 old_len, uint32 old_crc, uint64 *off, uint32 *crc, ScopeSubIndexPatch *patch)
{
	uint32	   *pack_crc = crc;

	*off = out->len;
	*crc = 0;
	*patch = (ScopeSubIndexPatch) {0};
	if (rlen == 0)
		return 0;
	if (old != NULL && old_len > 0)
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
				dict_start = 0,
				dict_off = 0,
				dict_len = 0,
				dict_meta_off = 0,
				em_start = 0,
				em_off = 0,
				em_len = 0,
				em_meta_off = 0,
				route_start = 0,
				tail_start,
				l2_roots_off = 0;
	bool		have_cold_end = false,
				have_hot_hdr = false,
				have_dict = false,
				have_em = false,
				have_route = false;
	uint64		hdr_off = 0,
				chunks_off = 0;
	ScopeChunkTreeHdr cth = {.magic = SIFT_SCOPE_CTREE_MAGIC, .version = SIFT_SCOPE_CTREE_VER};
	ScopeKeyRangeChunk *chunks;
	uint16		nchunks;
	uint64		hot_data_len,
				cold_data_len,
				dict_raw_len,
				em_raw_len,
				route_raw_len,
				hot_hdr_raw_len;
	char	   *hot_hdr_buf;
	StringInfoData hot_hdr_lz4;
	bool		reusable;
	ScopeSubIndexPatch patches[2 * SIFT_SCOPE_CTREE_MAX_CHUNKS + 3];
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
		if (dir[i].tag == SEC_SCOPE_L2 && !have_cold_end)
		{
			cold_end = dir[i].off;
			have_cold_end = true;
			if (dir[i].len >= 16)
				l2_roots_off = dir[i].off + dir[i].len - 16;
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
			}
			pfree(compact.data);
		}
		if (!packed_compact)
		{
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
				chunks[c].hot_len = put_chunk(raw_obj, out, cold_end + s0, chunks[c].hot_raw_len, cold_end, spans, (uint32) nspans, stream_level(hot_data_len), true, old_ctree,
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
				chunks[c].cold_len = put_chunk(raw_obj, out, c0, chunks[c].cold_raw_len, cold_end, spans, (uint32) nspans, stream_level(cold_data_len), false, old_ctree,
											   was != NULL ? was->cold_off : 0, was != NULL && was->cold_raw_len == chunks[c].cold_raw_len ? was->cold_len : 0,
											   was != NULL ? was->cold_crc : 0, &chunks[c].cold_off, &chunks[c].cold_crc, &patch);
				if (patch.index != NULL)
					patches[npatches++] = patch;
			}
		}
	}

	/* 4. Pack independent ZSTD sub-chunked sections: route, entity_month, dictionary */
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
	if (dict_raw_len > 0)
	{
		ScopeSubIndexPatch patch = {0};

		dict_off = out->len;
		dict_len = sift_scope_pack_subs_to(raw_obj, dict_start, dict_raw_len, NULL, 0, stream_level(dict_raw_len), out, NULL, &patch);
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
