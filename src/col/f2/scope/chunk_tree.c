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
#include "col/f2/cube/opt_stream.h"
#include "col/f2/scope/chunk_cow.h"
#include "col/f2/store/store.h"
#include "core/f2/meta.h"
#include "core/memtrack.h"
#include "core/page_io.h"

#ifdef SIFT_TESTING
SiftScopeChunkStats sift_f2_scope_chunk_stats;
#endif

static inline bool
ctree_hot_sub_copy(const ScopeHotSubKey *key, uint32 off, uint32 len, uint32 expect_total, char *dst)
{
#ifdef PGSHIM_H
	uint32		clen = 0;
	const char *cached = sift_scope_hot_sub_get(key, &clen);

	if (cached == NULL || clen != expect_total)
		return false;
	memcpy(dst, cached + off, len);
	return true;
#else
	return sift_scope_hot_sub_copy(key, off, len, expect_total, dst);
#endif
}

static bool
reader_cached(ScopeChunkReader *r, const ScopeHotSubKey *key, uint32 off, uint32 len, uint32 total, char *dst, bool reused)
{
	const bool hit = !r->verify && ctree_hot_sub_copy(key, off, len, total, dst);

#ifdef SIFT_TESTING
	if (!r->verify && reused)
	{
		sift_f2_scope_chunk_stats.reused_hot_hits += hit;
		sift_f2_scope_chunk_stats.reused_hot_misses += !hit;
	}
#endif
	return hit;
}

static void
reader_hot_hdr_read(ScopeChunkReader *r, uint64 local, uint64 len, char *dst)
{
	ScopeHotSubKey key = sift_scope_sub_key(r, r->hdr.hot_hdr_off, r->hdr.hot_hdr_len, SIFT_SCOPE_STREAM_HOT_HDR, r->hdr.hot_hdr_crc);
	char	   *raw;

	if (!sift_range_within(local, len, r->hdr.hot_hdr_raw_len))
		SIFT_SEG_CORRUPT(r->rel, r->part->hdr.part_gen, "Scope hot header read out of range.");
	if (len == 0)
		return;
	if (r->hot_hdr_raw != NULL)
	{
		memcpy(dst, r->hot_hdr_raw + local, len);
		return;
	}
	if (!r->verify)
	{
		char	   *buf = MemoryContextAlloc(r->cx, r->hdr.hot_hdr_raw_len);

		if (ctree_hot_sub_copy(&key, 0, r->hdr.hot_hdr_raw_len, r->hdr.hot_hdr_raw_len, buf))
		{
			r->hot_hdr_raw = buf;
			memcpy(dst, buf + local, len);
			return;
		}
		pfree(buf);
	}
	raw = palloc(Max(r->hdr.hot_hdr_raw_len, 1));
	if (r->hdr.hot_hdr_len == r->hdr.hot_hdr_raw_len)
		sift_scope_ctree_packed_read(r, r->hdr.hot_hdr_off, r->hdr.hot_hdr_len, raw);
	else
	{
		char	   *packed = palloc(r->hdr.hot_hdr_len);

		sift_scope_ctree_packed_read(r, r->hdr.hot_hdr_off, r->hdr.hot_hdr_len, packed);
		sift_colz_require(SIFT_CC_ALG_LZ4, "scope hot header");
		if (!sift_colz_decompress(SIFT_CC_ALG_LZ4, packed, r->hdr.hot_hdr_len, raw, r->hdr.hot_hdr_raw_len))
			SIFT_SEG_CORRUPT(r->rel, r->part->hdr.part_gen, "Invalid compressed scope hot header.");
#ifdef SIFT_TESTING
		sift_f2_scope_chunk_stats.decompressed_bytes += (int64) r->hdr.hot_hdr_raw_len;
#endif
		pfree(packed);
	}
	if (r->hdr.hot_hdr_crc != sift_crc32c(raw, r->hdr.hot_hdr_raw_len))
		SIFT_SEG_CORRUPT(r->rel, r->part->hdr.part_gen, "Scope hot header checksum mismatch.");
	memcpy(dst, raw + local, len);
	if (!r->verify && !r->no_put && sift_scope_hot_sub_put(&key, r->relhash, raw, r->hdr.hot_hdr_raw_len))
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

		sift_scope_ctree_packed_read(r, blob_off, rlen, buf);
		memcpy(&nsub, buf, sizeof(nsub));
		if ((uint64) nsub != want_nsub)
			SIFT_SEG_CORRUPT(r->rel, r->part->hdr.part_gen, "Invalid scope sub-chunk count.");
		memcpy(victim->entries, buf + sizeof(nsub), (Size) cnt * sizeof(ScopeSubChunk));
	}
	else
	{
		sift_scope_ctree_packed_read(r, blob_off, sizeof(nsub), (char *) &nsub);
		if ((uint64) nsub != want_nsub)
			SIFT_SEG_CORRUPT(r->rel, r->part->hdr.part_gen, "Invalid scope sub-chunk count.");
		sift_scope_ctree_packed_read(r,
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

/* Keeps a sub-chunk of len bytes in the slot, in a buffer of its size */
static void
lru_keep(ScopeChunkReader *r, ScopeSubLruSlot *slot, uint32 stream_id, uint32 sub_idx, const char *raw, uint32 len)
{
	if (slot->bytes != NULL && slot->len != len)
	{
		pfree(slot->bytes);
		slot->bytes = NULL;
	}
	if (slot->bytes == NULL)
		slot->bytes = MemoryContextAlloc(r->cx, Max(len, 1));
	memcpy(slot->bytes, raw, len);
	slot->stream_id = stream_id;
	slot->sub_idx = sub_idx;
	slot->len = len;
	slot->used = ++r->lru_clock;
}

/*
 * COW span parts (r->cow != NULL) may have part_gen > root part_gen when the
 * root was not relocated, whereas extent-based COW (r->cow == NULL) allocates
 * newly written extents at first_gen + slot > root part_gen and keeps reused
 * extents at chunk_gen < root part_gen.
 */
static inline bool
scope_sub_is_reused(const ScopeChunkReader *r, const ScopeHotSubKey *key)
{
	return r->cow != NULL ? key->chunk_gen != r->part->hdr.part_gen : key->chunk_gen < r->part->hdr.part_gen;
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
		const ScopeHotSubKey key = sift_scope_sub_key(r, blob_off, blob_len, stream_id, sub_idx);
		const bool reused = scope_sub_is_reused(r, &key);

		if (!reader_cached(r, &key, in_sub, (uint32) take, sub_raw_len, dst, reused))
		{
			ScopeSubLruSlot *victim = &r->lru[0];
			ScopeSubLruSlot *hit = NULL;

			for (uint32 s = 0; s < r->nlru; s++)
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
				bool		transposed,
							l1_delta;
				char	   *raw;

				reader_sub_entry(r, stream_id, blob_off, blob_len, stream_raw_len, sub_idx, &sub);
				packed_len = sub.len & ~SIFT_SCOPE_SUB_FLAGS;
				transposed = (sub.len & SIFT_SCOPE_SUB_PLANES) != 0;
				l1_delta = (sub.len & SIFT_SCOPE_SUB_L1_DELTA) != 0;
				if (sub.off > blob_len || packed_len == 0 || packed_len > sub_raw_len ||
					packed_len > blob_len - sub.off || ((transposed || l1_delta) && (packed_len == sub_raw_len || !use_planes)))
					SIFT_SEG_CORRUPT(r->rel, r->part->hdr.part_gen, "Invalid scope sub-chunk entry.");
				raw = palloc(sub_raw_len);
				if (packed_len == sub_raw_len)
					sift_scope_ctree_packed_read(r, blob_off + sub.off, sub_raw_len, raw);
				else
				{
					char	   *packed = palloc(packed_len);

					sift_scope_ctree_packed_read(r, blob_off + sub.off, packed_len, packed);
					sift_colz_require(SIFT_CC_ALG_ZSTD, "scope sub-chunk");
					if (!sift_colz_decompress(SIFT_CC_ALG_ZSTD, packed, packed_len, raw, sub_raw_len))
						SIFT_SEG_CORRUPT(r->rel, r->part->hdr.part_gen, "Invalid compressed scope sub-chunk.");
#ifdef SIFT_TESTING
					sift_f2_scope_chunk_stats.decompressed_bytes += (int64) sub_raw_len;
					if (reused && !r->verify)
						sift_f2_scope_chunk_stats.reused_decompressed_bytes += sub_raw_len;
#endif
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
					if (l1_delta &&
						!sift_scope_l1_exact_delta(raw, raw,
												   plane_base_off + (uint64) sub_idx * SIFT_SCOPE_CHUNK_BYTES,
												   sub_raw_len, r->cold_end, r->spans, r->nspans, false))
						SIFT_SEG_CORRUPT(r->rel, r->part->hdr.part_gen, "Invalid scope sub-chunk L1 delta layout.");
				}
				if (sub.crc != sift_crc32c(raw, sub_raw_len))
					SIFT_SEG_CORRUPT(r->rel, r->part->hdr.part_gen, "Scope sub-chunk checksum mismatch.");
				memcpy(dst, raw + in_sub, take);
				if (!r->verify && !r->no_put && sift_scope_hot_sub_put(&key, r->relhash, raw, sub_raw_len))
					pfree(raw);
				else
				{
					lru_keep(r, victim, stream_id, sub_idx, raw, sub_raw_len);
					pfree(raw);
				}
			}
		}
		local += take;
		dst += take;
		len -= take;
	}
}

/* Reader for inline-page compact summaries (cold + hot packed together as one <= 128 KiB blob) */
static void
reader_compact_read(ScopeChunkReader *r, uint64 local, uint64 len, char *dst)
{
	const ScopeKeyRangeChunk *ch = &r->chunks[0];
	const uint64 total_raw = r->hot_hdr_start;

	if (len == 0 || total_raw == 0)
		return;
	if (total_raw > SIFT_SCOPE_COMPACT_BYTES || (uint64) ch->cold_raw_len + ch->hot_raw_len != total_raw)
		SIFT_SEG_CORRUPT(r->rel, r->part->hdr.part_gen, "Invalid compact scope body size.");
	while (len > 0)
	{
		const uint32 sub_idx = (uint32) (local / SIFT_SCOPE_CHUNK_BYTES);
		const uint32 in_sub = (uint32) (local % SIFT_SCOPE_CHUNK_BYTES);
		const uint64 take = Min(len, (uint64) (SIFT_SCOPE_CHUNK_BYTES - in_sub));
		const uint32 sub_raw_len = (uint32) Min((uint64) SIFT_SCOPE_CHUNK_BYTES,
												total_raw - (uint64) sub_idx * SIFT_SCOPE_CHUNK_BYTES);
		const ScopeHotSubKey key = sift_scope_sub_key(r, ch->hot_off, ch->hot_len, SIFT_SCOPE_STREAM_COMPACT, sub_idx);

		if (!reader_cached(r, &key, in_sub, (uint32) take, sub_raw_len, dst, scope_sub_is_reused(r, &key)))
		{
			ScopeSubLruSlot *hit = NULL;

			for (uint32 s = 0; s < r->nlru; s++)
			{
				ScopeSubLruSlot *sl = &r->lru[s];

				if (sl->used != 0 && sl->stream_id == SIFT_SCOPE_STREAM_COMPACT && sl->sub_idx == sub_idx && sl->len == sub_raw_len)
				{
					hit = sl;
					break;
				}
			}
			if (hit != NULL)
			{
				hit->used = ++r->lru_clock;
				memcpy(dst, hit->bytes + in_sub, take);
			}
			else
			{
				uint32		nsub = 0,
							packed_len;
				ScopeSubChunk sub;
				char		hdr_buf[sizeof(uint32) + sizeof(ScopeSubChunk)];
				char	   *raw;
				bool		transposed,
							l1_delta;

				if (ch->hot_len < sizeof(hdr_buf))
					SIFT_SEG_CORRUPT(r->rel, r->part->hdr.part_gen, "Truncated compact scope blob.");
				sift_scope_ctree_packed_read(r, ch->hot_off, sizeof(hdr_buf), hdr_buf);
				memcpy(&nsub, hdr_buf, sizeof(nsub));
				memcpy(&sub, hdr_buf + sizeof(nsub), sizeof(sub));
				packed_len = sub.len & ~SIFT_SCOPE_SUB_FLAGS;
				transposed = (sub.len & SIFT_SCOPE_SUB_PLANES) != 0;
				l1_delta = (sub.len & SIFT_SCOPE_SUB_L1_DELTA) != 0;
				if (nsub != 1 || sub.off > ch->hot_len || packed_len == 0 || packed_len > total_raw ||
					packed_len > ch->hot_len - sub.off || ((transposed || l1_delta) && packed_len == total_raw))
					SIFT_SEG_CORRUPT(r->rel, r->part->hdr.part_gen, "Invalid compact scope sub-chunk.");
				raw = palloc((Size) total_raw);
				if (packed_len == total_raw)
					sift_scope_ctree_packed_read(r, ch->hot_off + sub.off, total_raw, raw);
				else
				{
					char	   *packed = palloc(packed_len);

					sift_scope_ctree_packed_read(r, ch->hot_off + sub.off, packed_len, packed);
					sift_colz_require(SIFT_CC_ALG_ZSTD, "compact scope blob");
					if (!sift_colz_decompress(SIFT_CC_ALG_ZSTD, packed, packed_len, raw, (Size) total_raw))
						SIFT_SEG_CORRUPT(r->rel, r->part->hdr.part_gen, "Invalid compressed compact scope blob.");
#ifdef SIFT_TESTING
					sift_f2_scope_chunk_stats.decompressed_bytes += (int64) total_raw;
#endif
					pfree(packed);
					if (transposed)
					{
						char	   *planes = palloc((Size) total_raw);

						memcpy(planes, raw, (Size) total_raw);
						if (!sift_scope_chunk_planes(raw, planes, 0, (uint32) total_raw, r->spans, r->nspans, false))
							SIFT_SEG_CORRUPT(r->rel, r->part->hdr.part_gen, "Invalid compact scope plane layout.");
						pfree(planes);
					}
					if (l1_delta && !sift_scope_l1_exact_delta(raw, raw, 0, (uint32) total_raw, r->cold_end, r->spans, r->nspans, false))
						SIFT_SEG_CORRUPT(r->rel, r->part->hdr.part_gen, "Invalid compact scope L1 delta layout.");
				}
				if (sub.crc != sift_crc32c(raw, (Size) total_raw))
					SIFT_SEG_CORRUPT(r->rel, r->part->hdr.part_gen, "Compact scope checksum mismatch.");
				memcpy(dst, raw + local, len);
				for (uint32 si = 0; (uint64) si * SIFT_SCOPE_CHUNK_BYTES < total_raw; si++)
				{
					const uint64 soff = (uint64) si * SIFT_SCOPE_CHUNK_BYTES;
					const uint32 slen = (uint32) Min((uint64) SIFT_SCOPE_CHUNK_BYTES, total_raw - soff);
					const ScopeHotSubKey skey = sift_scope_sub_key(r, ch->hot_off, ch->hot_len, SIFT_SCOPE_STREAM_COMPACT, si);

					if (r->verify || r->no_put || !sift_scope_hot_sub_put(&skey, r->relhash, raw + soff, slen))
					{
						ScopeSubLruSlot *victim = &r->lru[0];

						for (uint32 s = 0; s < r->nlru; s++)
							if (r->lru[s].used < victim->used)
								victim = &r->lru[s];
						lru_keep(r, victim, SIFT_SCOPE_STREAM_COMPACT, si, raw + soff, slen);
					}
				}
				pfree(raw);
				return;
			}
		}
		local += take;
		dst += take;
		len -= take;
	}
}

static uint16
chunk_index_for_off(const uint64 *starts, uint16 nchunks, uint64 off)
{
	uint16		lo = 0, hi = nchunks;

	while (lo < hi)
	{
		uint16		mid = lo + (hi - lo) / 2;

		if (starts[mid + 1] <= off)
			lo = mid + 1;
		else
			hi = mid;
	}
	return lo;
}

bool
sift_scope_ctree_read_em_directory(ScopeChunkReader *r, uint64 packed_len)
{
	uint32		n;
	uint64		size,
				cubes = 0,
				packed = 0;

	if (r->em_len < sizeof(n) || !sift_range_within(r->em_off, r->em_len, packed_len))
		return false;
	sift_scope_ctree_packed_read(r, r->em_off + r->em_len - sizeof(n), sizeof(n), &n);
	size = (uint64) n * sizeof(ScopeEmSpan);
	if (n == 0 || size > MaxAllocSize || size > r->em_len - sizeof(n))
		return false;
	r->em_spans = palloc(size);
	r->nem_spans = n;
	r->em_cached = PG_UINT32_MAX;
	sift_scope_ctree_packed_read(r, r->em_off + r->em_len - sizeof(n) - size, size, r->em_spans);
	for (uint32 i = 0; i < n; i++)
	{
		const ScopeEmSpan *s = &r->em_spans[i];

		if (s->raw_off != cubes || s->blob_off != packed || !s->raw_len || !s->blob_len || !s->encoded_len ||
			(s->entries ? s->raw_len > SIFT_SCOPE_CHUNK_BYTES || s->raw_len % sizeof(SiftScopeEntityMonthEntry) != 0 ||
			 s->encoded_len > SIFT_SCOPE_CHUNK_BYTES * 2 : s->raw_len != s->encoded_len))
			return false;
		cubes += s->raw_len;
		packed += s->blob_len;
	}
	return cubes == r->route_start - r->em_start && packed == r->em_len - sizeof(n) - size;
}

static void
read_em_ranges(ScopeChunkReader *r, uint64 off, uint64 len, char *dst)
{
	uint32		lo = 0,
				hi = r->nem_spans;

	while (lo < hi)
	{
		const uint32 mid = lo + (hi - lo) / 2;
		const ScopeEmSpan *s = &r->em_spans[mid];

		if (s->raw_off + s->raw_len <= off)
			lo = mid + 1;
		else
			hi = mid;
	}
	for (uint32 i = lo; len > 0; i++)
	{
		const ScopeEmSpan *s = &r->em_spans[i];
		const uint32 local = (uint32) (off - s->raw_off);
		const uint64 take = Min(len, (uint64) (s->raw_len - local));

		if (s->entries)
		{
			if (r->em_cached != i)
			{
				char	   *encoded = palloc(s->encoded_len);

				reader_sub_read(r, SIFT_SCOPE_STREAM_EM_RANGE + i, r->em_off + s->blob_off, s->blob_len,
								s->encoded_len, 0, false, 0, s->encoded_len, encoded);
				if (r->em_entries == NULL)
					r->em_entries = MemoryContextAlloc(r->cx, SIFT_SCOPE_CHUNK_BYTES);
				if (!sift_scope_em_decode(s, encoded, (SiftScopeEntityMonthEntry *) r->em_entries))
					SIFT_SEG_CORRUPT(r->rel, r->part->hdr.part_gen, "Invalid entity-month chunk entries.");
				r->em_cached = i;
				pfree(encoded);
			}
			memcpy(dst, r->em_entries + local, take);
		}
		else
			reader_sub_read(r, SIFT_SCOPE_STREAM_EM_RANGE + i, r->em_off + s->blob_off, s->blob_len,
							s->raw_len, 0, false, local, take, dst);
		off += take, dst += take, len -= take;
	}
}

static bool
opt_blob_has(const ScopePackedRange *b, uint64 off)
{
	return b->raw_len > 0 && off >= b->raw_off && off < b->raw_off + b->raw_len;
}

static void
opt_index_read(ScopeChunkReader *r, uint32 sid, const ScopePackedRange *b, ScopeOptCache *oc)
{
	const ScopeHotSubKey key = sift_scope_sub_key(r, b->blob_off, b->blob_len, sid, PG_UINT32_MAX);
	uint32		bytes = 0;
	const char *cached = r->verify ? NULL : sift_scope_hot_sub_get(&key, &bytes);
	uint32		marker = 0;

	if (cached != NULL)
	{
		oc->is_var = bytes != sizeof(marker);
		oc->has_entries = oc->is_var;
		if (oc->is_var)
		{
			SIFT_INVARIANT(bytes <= sizeof(oc->entries) && bytes % sizeof(ScopeOptSubEntry) == 0,
						   "invalid cached scope optional stream index size");
			oc->cnt = bytes / sizeof(ScopeOptSubEntry);
			memcpy(oc->entries, cached, bytes);
		}
		return;
	}
	if (b->blob_len >= 2 * sizeof(uint32))
		sift_scope_ctree_packed_read(r, b->blob_off, sizeof(marker), &marker);
	oc->is_var = marker == SIFT_SCOPE_OPT_VAR_BIT;
	oc->has_entries = false;
	if (oc->is_var)
	{
		sift_scope_ctree_packed_read(r, b->blob_off + b->blob_len - sizeof(uint32), sizeof(uint32), &oc->cnt);
		if (oc->cnt == 0 || (uint64) oc->cnt * sizeof(ScopeOptSubEntry) + 2 * sizeof(uint32) > b->blob_len)
			SIFT_SEG_CORRUPT(r->rel, r->part->hdr.part_gen, "Truncated scope opt sub-chunk index.");
		oc->idx_off = b->blob_off + b->blob_len - sizeof(uint32) - (uint64) oc->cnt * sizeof(ScopeOptSubEntry);
		if (oc->cnt > lengthof(oc->entries))
		{
			if (oc->cnt <= SIFT_SCOPE_OPT_MAX_CACHED_ENTS)
			{
				const uint64 ebytes = (uint64) oc->cnt * sizeof(ScopeOptSubEntry);

				oc->ext_entries = MemoryContextAlloc(r->cx, (Size) ebytes);
				sift_scope_ctree_packed_read(r, oc->idx_off, ebytes, oc->ext_entries);
				oc->has_entries = true;
			}
			return;
		}
		bytes = oc->cnt * sizeof(ScopeOptSubEntry);
		sift_scope_ctree_packed_read(r, oc->idx_off, bytes, oc->entries);
		oc->has_entries = true;
	}
	if (!r->verify && !r->no_put)
		(void) sift_scope_hot_sub_put(&key, r->relhash, oc->is_var ? (const char *) oc->entries : (const char *) &marker,
									  oc->is_var ? bytes : sizeof(marker));
}

static uint64
opt_blob_read(ScopeChunkReader *r, uint32 sid, const ScopePackedRange *b, uint64 off, uint64 len, char *dst)
{
	const uint64 take = Min(len, b->raw_off + b->raw_len - off);
	const int	slot = sid == SIFT_SCOPE_STREAM_DSET ? 0 : (sid == SIFT_SCOPE_STREAM_LAZY_GROUPS ? 1 : (sid == SIFT_SCOPE_STREAM_ROUTE ? 3 : 2));
	ScopeOptCache *oc = &r->opt_cache[slot];

	if (!oc->checked)
	{
		opt_index_read(r, sid, b, oc);
		oc->checked = true;
	}
	if (!oc->is_var)
	{
		const bool	use_planes = sid == SIFT_SCOPE_STREAM_ROUTE;

		reader_sub_read(r, sid, b->blob_off, b->blob_len, b->raw_len,
						use_planes ? r->route_start : 0, use_planes, off - b->raw_off, take, dst);
		return take;
	}
	{
		uint64		pos = off - b->raw_off,
					rem = take;
		char	   *out = dst;

		while (rem > 0)
		{
			uint32		lo = 0,
						hi = oc->cnt,
						found = PG_UINT32_MAX;
			ScopeOptSubEntry e = {0};
			uint32		clen,
						in_off,
						n;

			while (lo < hi)
			{
				uint32		mid = lo + (hi - lo) / 2;
				ScopeOptSubEntry m;

				if (oc->has_entries)
					m = (oc->ext_entries != NULL ? oc->ext_entries : oc->entries)[mid];
				else
					sift_scope_ctree_packed_read(r, oc->idx_off + (uint64) mid * sizeof(m), sizeof(m), &m);
				if (pos < m.raw_off)
					hi = mid;
				else if (pos >= m.raw_off + m.raw_len)
					lo = mid + 1;
				else
				{
					e = m;
					found = mid;
					break;
				}
			}
			if (found == PG_UINT32_MAX || e.raw_len == 0 || pos < e.raw_off || pos >= e.raw_off + e.raw_len)
				SIFT_SEG_CORRUPT(r->rel, r->part->hdr.part_gen, "Scope opt sub-chunk lookup out of range.");
			in_off = (uint32) (pos - e.raw_off);
			n = (uint32) Min(rem, (uint64) (e.raw_len - in_off));
			{
				ScopeOptSubSlot *hit = NULL,
							   *victim = &oc->lru[0];

				if (!r->verify)
				{
					for (uint32 s = 0; s < SIFT_SCOPE_OPT_LRU_SLOTS; s++)
					{
						ScopeOptSubSlot *sl = &oc->lru[s];

						if (sl->valid && sl->sub_idx == found && sl->sub_len == e.raw_len && sl->sub_bytes != NULL)
						{
							hit = sl;
							break;
						}
						if (sl->used < victim->used)
							victim = sl;
					}
				}
				if (hit != NULL)
				{
					hit->used = ++oc->lru_clock;
					memcpy(out, hit->sub_bytes + in_off, n);
				}
				else
				{
					const ScopeHotSubKey key = sift_scope_sub_key(r, b->blob_off, b->blob_len, sid, found);
					const bool	can_hot = e.raw_len <= SIFT_SCOPE_CHUNK_BYTES;
					const bool	reused = scope_sub_is_reused(r, &key);

					if (!can_hot || !reader_cached(r, &key, in_off, n, e.raw_len, out, reused))
					{
						char	   *raw;

						clen = e.comp_len & ~SIFT_SCOPE_OPT_RAW_BIT;
						if (e.blob_off + clen > b->blob_len)
							SIFT_SEG_CORRUPT(r->rel, r->part->hdr.part_gen, "Truncated scope opt sub-chunk payload.");
						if (victim->sub_cap < e.raw_len)
						{
							char	   *nb = MemoryContextAlloc(r->cx, e.raw_len);

							if (victim->sub_bytes != NULL)
								pfree(victim->sub_bytes);
							victim->sub_bytes = nb;
							victim->sub_cap = e.raw_len;
						}
						victim->valid = false;
						raw = victim->sub_bytes;
						if ((e.comp_len & SIFT_SCOPE_OPT_RAW_BIT) != 0)
						{
							if (clen != e.raw_len)
								SIFT_SEG_CORRUPT(r->rel, r->part->hdr.part_gen, "Invalid raw scope opt sub-chunk length.");
							sift_scope_ctree_packed_read(r, b->blob_off + e.blob_off, clen, raw);
						}
						else
						{
							char	   *cbuf = palloc(Max(clen, 1U));

							sift_scope_ctree_packed_read(r, b->blob_off + e.blob_off, clen, cbuf);
							sift_colz_require(SIFT_CC_ALG_ZSTD, "scope opt sub-chunk");
							if (!sift_colz_decompress(SIFT_CC_ALG_ZSTD, cbuf, clen, raw, e.raw_len))
								SIFT_SEG_CORRUPT(r->rel, r->part->hdr.part_gen, "Damaged scope opt sub-chunk.");
#ifdef SIFT_TESTING
							sift_f2_scope_chunk_stats.decompressed_bytes += (int64) e.raw_len;
#endif
							pfree(cbuf);
						}
						memcpy(out, raw + in_off, n);
						if (can_hot && !r->verify && !r->no_put)
							(void) sift_scope_hot_sub_put(&key, r->relhash, raw, e.raw_len);
						if (!r->verify)
						{
							victim->valid = true;
							victim->sub_idx = found;
							victim->sub_len = e.raw_len;
							victim->used = ++oc->lru_clock;
						}
					}
				}
			}
			pos += n;
			out += n;
			rem -= n;
		}
	}
	return take;
}

bool
sift_scope_ctree_opt_blob_valid(const ScopeChunkReader *r, const ScopePackedRange *b, uint64 raw_lim, uint64 packed_len)
{
	if (b->raw_len == 0)
		return true;
	if (!sift_range_within(b->raw_off, b->raw_len, raw_lim))
		return false;
	if (b->blob_off & SIFT_SCOPE_EXTENT_BIT)
	{
		const uint32 slot = sift_scope_extent_slot(b->blob_off);
		const uint32 local = (uint32) b->blob_off;

		return slot < r->nextents && r->extents[slot].len > 0 &&
			sift_range_within(local, b->blob_len, r->extents[slot].len);
	}
	return sift_range_within(b->blob_off, b->blob_len, packed_len);
}

static uint64
opt_dir_read(ScopeChunkReader *r, const ScopePackedRange *b, uint64 off, uint64 len, char *dst)
{
	const uint64 take = Min(len, b->raw_off + b->raw_len - off);
	ScopeOptCache *oc = &r->opt_cache[4];
	const ScopeOptSubEntry *ents;
	uint64		pos = off - b->raw_off;
	uint64		rem = take;
	char	   *out = dst;

	if (!oc->checked)
	{
		if (b->blob_len < 2 * sizeof(uint32))
			SIFT_SEG_CORRUPT(r->rel, r->part->hdr.part_gen, "Truncated scope opt_dir blob.");
		opt_index_read(r, SIFT_SCOPE_STREAM_OPT_DIR, b, oc);
		if (!oc->is_var || oc->cnt == 0)
			SIFT_SEG_CORRUPT(r->rel, r->part->hdr.part_gen, "Invalid scope opt_dir block count.");
		oc->checked = true;
	}
	ents = oc->ext_entries != NULL ? oc->ext_entries : oc->entries;
	while (rem > 0)
	{
		const uint32 idx = (uint32) (pos / SIFT_SCOPE_OPT_DIR_BLK);
		const uint32 in_off = (uint32) (pos % SIFT_SCOPE_OPT_DIR_BLK);
		ScopeOptSubEntry e;
		ScopeOptSubSlot *hit = NULL,
					   *victim = &oc->lru[0];
		uint32		n;

		if (idx >= oc->cnt)
			SIFT_SEG_CORRUPT(r->rel, r->part->hdr.part_gen, "Scope opt_dir block index out of range.");
		if (oc->has_entries)
			e = ents[idx];
		else
			sift_scope_ctree_packed_read(r, oc->idx_off + (uint64) idx * sizeof(e), sizeof(e), &e);
		if (e.raw_len == 0 || in_off >= e.raw_len || e.raw_len > SIFT_SCOPE_OPT_DIR_BLK)
			SIFT_SEG_CORRUPT(r->rel, r->part->hdr.part_gen, "Invalid scope opt_dir block entry.");
		n = (uint32) Min(rem, (uint64) (e.raw_len - in_off));
		if (!r->verify)
		{
			for (uint32 s = 0; s < SIFT_SCOPE_OPT_LRU_SLOTS; s++)
			{
				ScopeOptSubSlot *sl = &oc->lru[s];

				if (sl->valid && sl->sub_idx == idx && sl->sub_len == e.raw_len && sl->sub_bytes != NULL)
				{
					hit = sl;
					break;
				}
				if (sl->used < victim->used)
					victim = sl;
			}
		}
		if (hit != NULL)
		{
			hit->used = ++oc->lru_clock;
			memcpy(out, hit->sub_bytes + in_off, n);
		}
		else
		{
			const ScopeHotSubKey key = sift_scope_sub_key(r, b->blob_off, b->blob_len, SIFT_SCOPE_STREAM_OPT_DIR, idx);
			const bool	reused = scope_sub_is_reused(r, &key);

			if (!reader_cached(r, &key, in_off, n, e.raw_len, out, reused))
			{
				const uint32 clen = e.comp_len & ~SIFT_SCOPE_OPT_RAW_BIT;
				char	   *raw;

				if (e.blob_off + clen > b->blob_len)
					SIFT_SEG_CORRUPT(r->rel, r->part->hdr.part_gen, "Truncated scope opt_dir block payload.");
				if (victim->sub_cap < e.raw_len)
				{
					char	   *nb = MemoryContextAlloc(r->cx, e.raw_len);

					if (victim->sub_bytes != NULL)
						pfree(victim->sub_bytes);
					victim->sub_bytes = nb;
					victim->sub_cap = e.raw_len;
				}
				victim->valid = false;
				raw = victim->sub_bytes;
				if ((e.comp_len & SIFT_SCOPE_OPT_RAW_BIT) != 0)
				{
					if (clen != e.raw_len)
						SIFT_SEG_CORRUPT(r->rel, r->part->hdr.part_gen, "Invalid raw scope opt_dir block length.");
					sift_scope_ctree_packed_read(r, b->blob_off + e.blob_off, clen, raw);
				}
				else
				{
					char	   *cbuf = palloc(Max(clen, 1U));

					sift_scope_ctree_packed_read(r, b->blob_off + e.blob_off, clen, cbuf);
					sift_colz_require(SIFT_CC_ALG_LZ4, "scope opt_dir block");
					if (!sift_colz_decompress(SIFT_CC_ALG_LZ4, cbuf, clen, raw, e.raw_len))
						SIFT_SEG_CORRUPT(r->rel, r->part->hdr.part_gen, "Damaged scope opt_dir block.");
					pfree(cbuf);
				}
				if (sift_crc32c(raw, e.raw_len) != e.crc)
					SIFT_SEG_CORRUPT(r->rel, r->part->hdr.part_gen, "Scope opt_dir block checksum mismatch.");
				memcpy(out, raw + in_off, n);
				if (!r->verify && !r->no_put)
					(void) sift_scope_hot_sub_put(&key, r->relhash, raw, e.raw_len);
				if (!r->verify)
				{
					victim->valid = true;
					victim->sub_idx = idx;
					victim->sub_len = e.raw_len;
					victim->used = ++oc->lru_clock;
				}
			}
		}
		pos += n;
		out += n;
		rem -= n;
	}
	return take;
}

void
sift_ctree_read(void *arg, uint64 off, uint64 len, void *out)
{
	ScopeChunkReader *r = arg;
	char	   *dst = out;

	if (!sift_range_within(off, len, r->rawlen))
		SIFT_SEG_CORRUPT(r->rel, r->part->hdr.part_gen, "Scope read out of range.");
	while (len > 0)
	{
		uint64		take;

		if (off >= r->tail_start)
		{
			uint64		local = (r->dict_start - r->hot_hdr_start) + (off - r->tail_start);

			take = Min(len, r->rawlen - off);
			reader_hot_hdr_read(r, local, take, dst);
		}
		else if (opt_blob_has(&r->opt_dir, off))
			take = opt_dir_read(r, &r->opt_dir, off, len, dst);
		else if (opt_blob_has(&r->lazy_groups, off))
			take = opt_blob_read(r, SIFT_SCOPE_STREAM_LAZY_GROUPS, &r->lazy_groups, off, len, dst);
		else if (opt_blob_has(&r->dset_stream, off))
			take = opt_blob_read(r, SIFT_SCOPE_STREAM_DSET, &r->dset_stream, off, len, dst);
		else if (off >= r->route_start)
		{
			const uint64 route_end = r->dset_stream.raw_len > 0 ? r->dset_stream.raw_off :
				(r->lazy_groups.raw_len > 0 ? r->lazy_groups.raw_off :
				 (r->opt_dir.raw_len > 0 ? r->opt_dir.raw_off : r->tail_start));

			if (off >= route_end)
			{
				uint64		next = r->tail_start;

				if (r->dset_stream.raw_len > 0 && r->dset_stream.raw_off > off)
					next = Min(next, r->dset_stream.raw_off);
				if (r->lazy_groups.raw_len > 0 && r->lazy_groups.raw_off > off)
					next = Min(next, r->lazy_groups.raw_off);
				if (r->opt_dir.raw_len > 0 && r->opt_dir.raw_off > off)
					next = Min(next, r->opt_dir.raw_off);
				take = Min(len, next - off);
				memset(dst, 0, take);
			}
			else
			{
				const ScopePackedRange rr = {.raw_off = r->route_start, .raw_len = route_end - r->route_start,
											 .blob_off = r->hdr.reserved[0], .blob_len = r->hdr.reserved[1]};

				take = opt_blob_read(r, SIFT_SCOPE_STREAM_ROUTE, &rr, off, len, dst);
			}
		}
		else if (off >= r->em_start)
		{
			take = Min(len, r->route_start - off);
			if (r->nem_spans > 0)
				read_em_ranges(r, off - r->em_start, take, dst);
			else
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
		else if (opt_blob_has(&r->monthmap, off))
			take = opt_blob_read(r, SIFT_SCOPE_STREAM_MONTHMAP, &r->monthmap, off, len, dst);
		else if (r->hdr.nchunks == 1 && r->chunks[0].cold_raw_len > 0 && r->chunks[0].cold_len == 0 && r->chunks[0].hot_len > 0)
		{
			take = Min(len, r->hot_hdr_start - off);
			if (r->monthmap.raw_len > 0 && off < r->monthmap.raw_off)
				take = Min(take, r->monthmap.raw_off - off);
			reader_compact_read(r, off, take, dst);
		}
		else if (off >= r->cold_end)
		{
			const uint64 rel_off = off - r->cold_end;
			const uint16 c = chunk_index_for_off(r->hot_start, r->hdr.nchunks, rel_off);
			const uint64 s0 = r->hot_start[c], s1 = r->hot_start[c + 1];
			const ScopeKeyRangeChunk *ch = &r->chunks[c];

			take = Min(len, s1 - rel_off);
			reader_sub_read(r, SIFT_SCOPE_STREAM_HOT_BASE + c, ch->hot_off, ch->hot_len,
							ch->hot_raw_len, r->cold_end + s0, true, rel_off - s0, take, dst);
		}
		else
		{
			const uint16 c = chunk_index_for_off(r->cold_start, r->hdr.nchunks, off);
			const uint64 c0 = r->cold_start[c], c1 = r->cold_start[c + 1];
			const ScopeKeyRangeChunk *ch = &r->chunks[c];

			take = Min(len, c1 - off);
			if (r->monthmap.raw_len > 0 && off < r->monthmap.raw_off)
				take = Min(take, r->monthmap.raw_off - off);
			reader_sub_read(r, SIFT_SCOPE_STREAM_COLD_BASE + c, ch->cold_off, ch->cold_len,
							ch->cold_raw_len, c0, true, off - c0, take, dst);
		}
		off += take;
		dst += take;
		len -= take;
	}
}
