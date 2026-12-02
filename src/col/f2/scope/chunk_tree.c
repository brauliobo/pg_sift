/*
 * col/f2/scope/chunk_tree.c - Unified 64 KiB Sub-Chunk Reader for Chunked/Page-Tree scope_meta:
 *   - Hot Stream: LZ4 hot_hdr, then ZSTD + byte-plane transposition key-range Hot chunks (64 KiB sub-chunks)
 *   - Cold Stream: ZSTD + byte-plane transposition key-range Cold chunks (64 KiB sub-chunks)
 *   - Independent 64 KiB sub-chunked ZSTD sections: SEC_SCOPE_DICT, SEC_SCOPE_ENTITY_MONTH, SEC_SCOPE_ENT_ROUTE / SEC_SCOPE_MEMBER_KEYS
 *   - Cross-query per-sub-chunk Hot LRU Cache (hot_cache.c) with bounded per-reader LRU fallback
 */
#include "postgres.h"

#include "utils/memutils.h"

#include "col/compress.h"
#include "col/f2/scope/chunk_tree.h"
#include "col/f2/store/store.h"
#include "core/f2/meta.h"
#include "core/memtrack.h"
#include "core/page_io.h"

static void
reader_hot_hdr_read(ScopeChunkReader *r, uint64 local, uint64 len, char *dst)
{
	ScopeHotSubKey key = {
		.locator = r->locator,
		.part_gen = r->part->hdr.part_gen,
		.stream_id = SIFT_SCOPE_STREAM_HOT_HDR,
		.sub_idx = r->hdr.hot_hdr_crc
	};
	const char *cached;
	uint32		clen = 0;
	char	   *raw;

	if (len == 0)
		return;
	if (r->hot_hdr_raw != NULL)
	{
		memcpy(dst, r->hot_hdr_raw + local, len);
		return;
	}
	cached = sift_scope_hot_sub_get(&key, &clen);
	if (cached != NULL && clen == r->hdr.hot_hdr_raw_len)
	{
		memcpy(dst, cached + local, len);
		return;
	}
	raw = palloc(Max(r->hdr.hot_hdr_raw_len, 1));
	if (r->hdr.hot_hdr_len == r->hdr.hot_hdr_raw_len)
		sift_part_read_section_bytes(r->rel, r->part, r->sec, r->hdr.hot_hdr_off, r->hdr.hot_hdr_len, raw);
	else
	{
		char	   *packed = palloc(r->hdr.hot_hdr_len);

		sift_part_read_section_bytes(r->rel, r->part, r->sec, r->hdr.hot_hdr_off, r->hdr.hot_hdr_len, packed);
		if (!sift_colz_decompress(SIFT_CC_ALG_LZ4, packed, r->hdr.hot_hdr_len, raw, r->hdr.hot_hdr_raw_len))
			SIFT_SEG_CORRUPT(r->rel, r->part->hdr.part_gen, "Invalid compressed scope hot header.");
		pfree(packed);
	}
	if (r->hdr.hot_hdr_crc != sift_crc32c(raw, r->hdr.hot_hdr_raw_len))
		SIFT_SEG_CORRUPT(r->rel, r->part->hdr.part_gen, "Scope hot header checksum mismatch.");
	memcpy(dst, raw + local, len);
	if (sift_scope_hot_sub_put(&key, r->relhash, raw, r->hdr.hot_hdr_raw_len))
		pfree(raw);
	else
	{
		r->hot_hdr_raw = MemoryContextAlloc(r->cx, Max(r->hdr.hot_hdr_raw_len, 1));
		if (r->hdr.hot_hdr_raw_len > 0)
			memcpy(r->hot_hdr_raw, raw, r->hdr.hot_hdr_raw_len);
		pfree(raw);
	}
}

/* Fetch one ScopeSubChunk descriptor via a small 64-entry (1 KiB) cached index window */
static void
reader_sub_entry(ScopeChunkReader *r, uint32 stream_id, uint64 blob_off, uint64 blob_len,
				 uint64 stream_raw_len, uint32 sub_idx, ScopeSubChunk *out)
{
	const uint64 want_nsub = (stream_raw_len + SIFT_SCOPE_CHUNK_BYTES - 1) / SIFT_SCOPE_CHUNK_BYTES;
	const uint32 win_first = (sub_idx / SIFT_SCOPE_IDX_WIN_LEN) * SIFT_SCOPE_IDX_WIN_LEN;
	ScopeSubIdxWin *victim = &r->idx_win[0];
	uint32		nsub = 0;
	uint32		cnt;

	if ((uint64) sub_idx >= want_nsub)
		SIFT_SEG_CORRUPT(r->rel, r->part->hdr.part_gen, "Scope sub-chunk index out of range.");
	for (uint32 i = 0; i < SIFT_SCOPE_IDX_WIN_SLOTS; i++)
	{
		ScopeSubIdxWin *w = &r->idx_win[i];

		if (w->count > 0 && w->stream_id == stream_id && w->first_idx == win_first)
		{
			w->used = ++r->idx_clock;
			*out = w->entries[sub_idx - win_first];
			return;
		}
		if (w->used < victim->used)
			victim = w;
	}
	if (blob_len < sizeof(nsub) || blob_len - sizeof(nsub) < want_nsub * sizeof(ScopeSubChunk))
		SIFT_SEG_CORRUPT(r->rel, r->part->hdr.part_gen, "Truncated scope sub-chunk index.");
	cnt = (uint32) Min((uint64) SIFT_SCOPE_IDX_WIN_LEN, want_nsub - win_first);
	if (win_first == 0)
	{
		char		buf[sizeof(uint32) + SIFT_SCOPE_IDX_WIN_LEN * sizeof(ScopeSubChunk)];
		const uint64 rlen = sizeof(nsub) + (uint64) cnt * sizeof(ScopeSubChunk);

		sift_part_read_section_bytes(r->rel, r->part, r->sec, blob_off, rlen, buf);
		memcpy(&nsub, buf, sizeof(nsub));
		if ((uint64) nsub != want_nsub)
			SIFT_SEG_CORRUPT(r->rel, r->part->hdr.part_gen, "Invalid scope sub-chunk count.");
		memcpy(victim->entries, buf + sizeof(nsub), (Size) cnt * sizeof(ScopeSubChunk));
	}
	else
	{
		sift_part_read_section_bytes(r->rel, r->part, r->sec, blob_off, sizeof(nsub), (char *) &nsub);
		if ((uint64) nsub != want_nsub)
			SIFT_SEG_CORRUPT(r->rel, r->part->hdr.part_gen, "Invalid scope sub-chunk count.");
		sift_part_read_section_bytes(r->rel, r->part, r->sec,
									 blob_off + sizeof(nsub) + (uint64) win_first * sizeof(ScopeSubChunk),
									 (uint64) cnt * sizeof(ScopeSubChunk), (char *) victim->entries);
	}
	victim->stream_id = stream_id;
	victim->first_idx = win_first;
	victim->count = cnt;
	victim->nsub = nsub;
	victim->used = ++r->idx_clock;
	*out = victim->entries[sub_idx - win_first];
}

/* Unified 64 KiB sub-chunk reader for Hot, Cold, Dict, EM, and Route streams */
static void
reader_sub_read(ScopeChunkReader *r, uint32 stream_id, uint64 blob_off, uint64 blob_len,
				uint64 stream_raw_len, uint64 plane_base_off, bool use_planes,
				uint64 local, uint64 len, char *dst)
{
	if (len == 0 || stream_raw_len == 0)
		return;
	while (len > 0)
	{
		const uint32 sub_idx = (uint32) (local / SIFT_SCOPE_CHUNK_BYTES);
		const uint32 in_sub = (uint32) (local % SIFT_SCOPE_CHUNK_BYTES);
		const uint64 take = Min(len, (uint64) (SIFT_SCOPE_CHUNK_BYTES - in_sub));
		const uint32 sub_raw_len = (uint32) Min((uint64) SIFT_SCOPE_CHUNK_BYTES,
												stream_raw_len - (uint64) sub_idx * SIFT_SCOPE_CHUNK_BYTES);
		const ScopeHotSubKey key = {
			.locator = r->locator,
			.part_gen = r->part->hdr.part_gen,
			.stream_id = stream_id,
			.sub_idx = sub_idx
		};
		uint32		clen = 0;
		const char *cached = sift_scope_hot_sub_get(&key, &clen);

		if (cached != NULL && clen == sub_raw_len)
			memcpy(dst, cached + in_sub, take);
		else
		{
			ScopeSubLruSlot *victim = &r->lru[0];
			ScopeSubLruSlot *hit = NULL;

			for (uint32 s = 0; s < SIFT_SCOPE_SUB_LRU_SLOTS; s++)
			{
				ScopeSubLruSlot *sl = &r->lru[s];

				if (sl->used != 0 && sl->stream_id == stream_id && sl->sub_idx == sub_idx && sl->len == sub_raw_len)
				{
					hit = sl;
					break;
				}
				if (sl->used < victim->used)
					victim = sl;
			}
			if (hit != NULL)
			{
				hit->used = ++r->lru_clock;
				memcpy(dst, hit->bytes + in_sub, take);
			}
			else
			{
				ScopeSubChunk sub;
				uint32		packed_len;
				bool		transposed;
				char	   *raw;

				reader_sub_entry(r, stream_id, blob_off, blob_len, stream_raw_len, sub_idx, &sub);
				packed_len = sub.len & ~SIFT_SCOPE_SUB_PLANES;
				transposed = (sub.len & SIFT_SCOPE_SUB_PLANES) != 0;
				if (sub.off > blob_len || packed_len == 0 || packed_len > sub_raw_len ||
					packed_len > blob_len - sub.off || (transposed && (packed_len == sub_raw_len || !use_planes)))
					SIFT_SEG_CORRUPT(r->rel, r->part->hdr.part_gen, "Invalid scope sub-chunk entry.");
				raw = palloc(sub_raw_len);
				if (packed_len == sub_raw_len)
					sift_part_read_section_bytes(r->rel, r->part, r->sec, blob_off + sub.off, sub_raw_len, raw);
				else
				{
					char	   *packed = palloc(packed_len);

					sift_part_read_section_bytes(r->rel, r->part, r->sec, blob_off + sub.off, packed_len, packed);
					if (!sift_colz_decompress(SIFT_CC_ALG_ZSTD, packed, packed_len, raw, sub_raw_len))
						SIFT_SEG_CORRUPT(r->rel, r->part->hdr.part_gen, "Invalid compressed scope sub-chunk.");
					pfree(packed);
					if (transposed)
					{
						char	   *planes = palloc(sub_raw_len);

						memcpy(planes, raw, sub_raw_len);
						if (!sift_scope_chunk_planes(raw, planes,
													 plane_base_off + (uint64) sub_idx * SIFT_SCOPE_CHUNK_BYTES,
													 sub_raw_len, r->spans, r->nspans, false))
							SIFT_SEG_CORRUPT(r->rel, r->part->hdr.part_gen, "Invalid scope sub-chunk plane layout.");
						pfree(planes);
					}
				}
				if (sub.crc != sift_crc32c(raw, sub_raw_len))
					SIFT_SEG_CORRUPT(r->rel, r->part->hdr.part_gen, "Scope sub-chunk checksum mismatch.");
				memcpy(dst, raw + in_sub, take);
				if (sift_scope_hot_sub_put(&key, r->relhash, raw, sub_raw_len))
					pfree(raw);
				else
				{
					if (victim->bytes == NULL)
						victim->bytes = MemoryContextAlloc(r->cx, SIFT_SCOPE_CHUNK_BYTES);
					memcpy(victim->bytes, raw, sub_raw_len);
					pfree(raw);
					victim->stream_id = stream_id;
					victim->sub_idx = sub_idx;
					victim->len = sub_raw_len;
					victim->used = ++r->lru_clock;
				}
			}
		}
		local += take;
		dst += take;
		len -= take;
	}
}

static uint16
chunk_index_for_off(uint64 total, uint16 nchunks, uint64 rel_off, uint64 *s0_out, uint64 *s1_out)
{
	uint16		c = (uint16) Min((rel_off * nchunks) / Max(total, 1), nchunks - 1);

	while (c + 1 < nchunks && (total * (c + 1)) / nchunks <= rel_off)
		c++;
	while (c > 0 && (total * c) / nchunks > rel_off)
		c--;
	*s0_out = (total * c) / nchunks;
	*s1_out = (total * (c + 1)) / nchunks;
	return c;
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
			uint64		local = (r->dict_start - r->hot_hdr_start) + (off - r->tail_start);

			take = Min(len, r->rawlen - off);
			reader_hot_hdr_read(r, local, take, dst);
		}
		else if (off >= r->route_start)
		{
			take = Min(len, r->tail_start - off);
			reader_sub_read(r, SIFT_SCOPE_STREAM_ROUTE, r->hdr.reserved[0], r->hdr.reserved[1],
							r->tail_start - r->route_start, 0, false, off - r->route_start, take, dst);
		}
		else if (off >= r->em_start)
		{
			take = Min(len, r->route_start - off);
			reader_sub_read(r, SIFT_SCOPE_STREAM_EM, r->em_off, r->em_len,
							r->route_start - r->em_start, 0, false, off - r->em_start, take, dst);
		}
		else if (off >= r->dict_start)
		{
			take = Min(len, r->em_start - off);
			reader_sub_read(r, SIFT_SCOPE_STREAM_DICT, r->dict_off, r->dict_len,
							r->em_start - r->dict_start, 0, false, off - r->dict_start, take, dst);
		}
		else if (off >= r->hot_hdr_start)
		{
			take = Min(len, r->dict_start - off);
			reader_hot_hdr_read(r, off - r->hot_hdr_start, take, dst);
		}
		else if (off >= r->cold_end)
		{
			const uint64 hot_len = r->hot_hdr_start - r->cold_end;
			const uint64 rel_off = off - r->cold_end;
			uint64		s0,
						s1;
			const uint16 c = chunk_index_for_off(hot_len, r->hdr.nchunks, rel_off, &s0, &s1);
			const ScopeKeyRangeChunk *ch = &r->chunks[c];

			take = Min(len, s1 - rel_off);
			reader_sub_read(r, SIFT_SCOPE_STREAM_HOT_BASE + c, ch->hot_off, ch->hot_len,
							ch->hot_raw_len, r->cold_end + s0, true, rel_off - s0, take, dst);
		}
		else
		{
			uint64		c0,
						c1;
			const uint16 c = chunk_index_for_off(r->cold_end, r->hdr.nchunks, off, &c0, &c1);
			const ScopeKeyRangeChunk *ch = &r->chunks[c];

			take = Min(len, c1 - off);
			reader_sub_read(r, SIFT_SCOPE_STREAM_COLD_BASE + c, ch->cold_off, ch->cold_len,
							ch->cold_raw_len, c0, true, off - c0, take, dst);
		}
		off += take;
		dst += take;
		len -= take;
	}
}

void
sift_ctree_close(void *arg)
{
	(void) arg;
}

void
sift_ctree_set_rel(void *arg, void *rel)
{
	ScopeChunkReader *r = arg;

	if (r != NULL)
	{
		r->rel = (Relation) rel;
		if (r->rel != NULL)
		{
			r->locator = r->rel->rd_locator;
			r->relhash = sift_f2_rel_hash(r->rel);
		}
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
	r->locator = rel->rd_locator;
	r->relhash = sift_f2_rel_hash(rel);
	r->part = part;
	r->sec = sec;
	r->cx = CurrentMemoryContext;
	r->hdr = hdr;
	r->rawlen = hdr.raw_total_len;
	r->chunks = palloc(hdr.nchunks * sizeof(ScopeKeyRangeChunk));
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

	obj = (SiftScopeSection) {.len = r->rawlen, .read = ctree_read, .arg = r};
	if (!sift_scope_meta_open_range(m, &obj, flags))
		return false;
	m->chunk_reader = r;
	m->chunk_close = sift_ctree_close;
	m->chunk_rebind = sift_ctree_set_rel;
	return true;
}
