/*
 * col/f2/scope/chunk_tree.c - Reader for Chunked/Page-Tree scope_meta with Hot/Cold Stream Split:
 *   - Hot Stream: LZ4 hot_hdr, then ZSTD + byte-plane transposition key-range Hot chunks
 *   - Cold Stream: ZSTD + byte-plane transposition key-range Cold chunks
 *   - Independent sub-chunked ZSTD sections: SEC_SCOPE_DICT, SEC_SCOPE_ENTITY_MONTH, SEC_SCOPE_ENT_ROUTE / SEC_SCOPE_MEMBER_KEYS
 *   - Cross-query Hot LRU Cache integration (hot_cache.h)
 */
#include "postgres.h"

#include "utils/memutils.h"

#include "col/compress.h"
#include "col/f2/scope/chunk_tree.h"
#include "col/f2/store/store.h"
#include "core/f2/meta.h"
#include "core/memtrack.h"
#include "core/page_io.h"

static bool
zstd_unpack_range(Relation rel, const SiftPart *part, const char *blob, uint64 blob_len,
				  uint64 base_off, uint64 raw_len, const ScopePlaneSpan *spans, uint32 nspans, char *dst)
{
	uint32		nsub;
	char	   *planes = NULL;
	uint64		at = 0;

	if (raw_len == 0)
		return true;
	if (blob_len < sizeof(nsub))
		return false;
	memcpy(&nsub, blob, sizeof(nsub));
	if (blob_len < sizeof(nsub) + (uint64) nsub * sizeof(ScopeSubChunk))
		return false;
	for (uint32 i = 0; i < nsub; i++)
	{
		ScopeSubChunk sub;
		uint32		len = (uint32) Min((uint64) SIFT_SCOPE_CHUNK_BYTES, raw_len - at);
		uint32		clen;
		bool		transposed;

		memcpy(&sub, blob + sizeof(nsub) + (uint64) i * sizeof(sub), sizeof(sub));
		clen = sub.len & ~SIFT_SCOPE_SUB_PLANES;
		transposed = (sub.len & SIFT_SCOPE_SUB_PLANES) != 0;

		if (sub.off > blob_len || clen == 0 || clen > len || clen > blob_len - sub.off || (transposed && clen == len))
			SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "Invalid scope chunk entry.");
		if (clen == len)
			memcpy(dst + at, blob + sub.off, len);
		else
		{
			if (!sift_colz_decompress(SIFT_CC_ALG_ZSTD, blob + sub.off, clen, dst + at, len))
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
		if (sub.crc != sift_crc32c(dst + at, len))
			SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "Scope chunk checksum mismatch.");
		at += len;
	}
	if (planes != NULL)
		pfree(planes);
	return at == raw_len;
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

static const char *
reader_dict_sub(ScopeChunkReader *r, uint32 idx, uint64 dict_raw_len)
{
	uint32		slot;
	uint32		raw_len;
	uint32		clen;
	char	   *dst;

	if (r->dict_subs == NULL)
	{
		uint32		nsub;
		uint64		want_nsub = (dict_raw_len + SIFT_SCOPE_CHUNK_BYTES - 1) / SIFT_SCOPE_CHUNK_BYTES;

		if (r->dict_len < sizeof(nsub))
			SIFT_SEG_CORRUPT(r->rel, r->part->hdr.part_gen, "Truncated scope dictionary chunk.");
		sift_part_read_section_bytes(r->rel, r->part, r->sec, r->dict_off, sizeof(nsub), (char *) &nsub);
		if ((uint64) nsub != want_nsub ||
			r->dict_len < sizeof(nsub) + (uint64) nsub * sizeof(ScopeSubChunk))
			SIFT_SEG_CORRUPT(r->rel, r->part->hdr.part_gen, "Invalid scope dictionary sub-chunk index.");
		/* check-memory: allow dictionary sub-chunk index array for lazy 64 KiB reads */
		r->dict_subs = MemoryContextAllocHuge(r->cx, Max((Size) nsub, 1) * sizeof(ScopeSubChunk));
		sift_part_read_section_bytes(r->rel, r->part, r->sec, r->dict_off + sizeof(nsub),
									 (uint64) nsub * sizeof(ScopeSubChunk), (char *) r->dict_subs);
		r->dict_nsub = nsub;
	}
	if (idx >= r->dict_nsub)
		SIFT_SEG_CORRUPT(r->rel, r->part->hdr.part_gen, "Scope dictionary sub-chunk index out of range.");
	for (slot = 0; slot < SIFT_SCOPE_DICT_CACHE_SLOTS; slot++)
		if (r->dict_cache_idx[slot] == idx)
			return r->dict_cache_buf[slot];
	slot = r->dict_cache_next;
	r->dict_cache_next = (slot + 1) % SIFT_SCOPE_DICT_CACHE_SLOTS;
	if (r->dict_cache_buf[slot] == NULL)
		r->dict_cache_buf[slot] = MemoryContextAlloc(r->cx, SIFT_SCOPE_CHUNK_BYTES);
	dst = r->dict_cache_buf[slot];
	raw_len = (uint32) Min((uint64) SIFT_SCOPE_CHUNK_BYTES, dict_raw_len - (uint64) idx * SIFT_SCOPE_CHUNK_BYTES);
	clen = r->dict_subs[idx].len & ~SIFT_SCOPE_SUB_PLANES;
	if ((r->dict_subs[idx].len & SIFT_SCOPE_SUB_PLANES) != 0 ||
		r->dict_subs[idx].off > r->dict_len || clen == 0 || clen > raw_len ||
		clen > r->dict_len - r->dict_subs[idx].off)
		SIFT_SEG_CORRUPT(r->rel, r->part->hdr.part_gen, "Invalid scope dictionary chunk entry.");
	if (clen == raw_len)
		sift_part_read_section_bytes(r->rel, r->part, r->sec, r->dict_off + r->dict_subs[idx].off, raw_len, dst);
	else
	{
		char	   *packed = palloc(clen);

		sift_part_read_section_bytes(r->rel, r->part, r->sec, r->dict_off + r->dict_subs[idx].off, clen, packed);
		if (!sift_colz_decompress(SIFT_CC_ALG_ZSTD, packed, clen, dst, raw_len))
			SIFT_SEG_CORRUPT(r->rel, r->part->hdr.part_gen, "Invalid compressed scope dictionary chunk.");
		pfree(packed);
	}
	if (r->dict_subs[idx].crc != sift_crc32c(dst, raw_len))
		SIFT_SEG_CORRUPT(r->rel, r->part->hdr.part_gen, "Scope dictionary chunk checksum mismatch.");
	r->dict_cache_idx[slot] = idx;
	return dst;
}

static void
reader_dict_read(ScopeChunkReader *r, uint64 local, uint64 len, char *dst)
{
	uint64		raw_len = r->em_start - r->dict_start;

	if (len == 0 || raw_len == 0)
		return;
	if (raw_len <= SIFT_SCOPE_DICT_FULL_CAP)
	{
		if (r->dict_buf == NULL)
		{
			char	   *packed;

			/* check-memory: allow dictionary buffer bounded by SIFT_SCOPE_DICT_FULL_CAP */
			r->dict_buf = MemoryContextAllocHuge(r->cx, raw_len);
			/* check-memory: allow compressed dictionary chunk freed immediately after unpack */
			packed = MemoryContextAllocHuge(CurrentMemoryContext, Max(r->dict_len, 1));
			sift_part_read_section_bytes(r->rel, r->part, r->sec, r->dict_off, r->dict_len, packed);
			if (!zstd_unpack_range(r->rel, r->part, packed, r->dict_len, 0, raw_len, NULL, 0, r->dict_buf))
				SIFT_SEG_CORRUPT(r->rel, r->part->hdr.part_gen, "Invalid compressed scope dictionary chunk.");
			pfree(packed);
		}
		memcpy(dst, r->dict_buf + local, len);
		return;
	}
	while (len > 0)
	{
		uint32		idx = (uint32) (local / SIFT_SCOPE_CHUNK_BYTES);
		uint32		in_sub = (uint32) (local % SIFT_SCOPE_CHUNK_BYTES);
		uint64		take = Min(len, (uint64) (SIFT_SCOPE_CHUNK_BYTES - in_sub));
		const char *sub = reader_dict_sub(r, idx, raw_len);

		memcpy(dst, sub + in_sub, take);
		local += take;
		dst += take;
		len -= take;
	}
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
			uint64		local = (r->dict_start - r->hot_hdr_start) + (off - r->tail_start);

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
		else if (off >= r->dict_start)
		{
			take = Min(len, r->em_start - off);
			reader_dict_read(r, off - r->dict_start, take, dst);
		}
		else if (off >= r->hot_hdr_start)
		{
			const char *hh = reader_hot_hdr(r);
			uint64		local = off - r->hot_hdr_start;

			take = Min(len, r->dict_start - off);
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
	need = hdr.chunks_off + (uint64) hdr.nchunks * sizeof(ScopeKeyRangeChunk) + 4 * sizeof(uint64) + sizeof(int) + 6 * sizeof(uint64);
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
	for (uint32 i = 0; i < SIFT_SCOPE_DICT_CACHE_SLOTS; i++)
		r->dict_cache_idx[i] = UINT32_MAX;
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
	at += sizeof(r->em_len);
	memcpy(&r->dict_start, hbuf + at, sizeof(r->dict_start));
	at += sizeof(r->dict_start);
	memcpy(&r->dict_off, hbuf + at, sizeof(r->dict_off));
	at += sizeof(r->dict_off);
	memcpy(&r->dict_len, hbuf + at, sizeof(r->dict_len));
	if (halloc != NULL)
		pfree(halloc);
	if (r->cold_end > r->hot_hdr_start || r->hot_hdr_start > r->dict_start || r->dict_start > r->em_start ||
		r->em_start > r->route_start || r->route_start > r->tail_start || r->tail_start > r->rawlen)
		return false;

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
