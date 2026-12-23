#include "core/host.h"

#include "col/codec/codec.h"
#include "col/compress.h"
#include "col/f2/cube/int.h"
#include "core/damage.h"
#include "core/memtrack.h"

#define TOPK_CACHE_SLOTS 8

typedef struct TopKCache
{
	uint32		block;
	uint64		used;
	char	   *raw;
	Size		cap;
} TopKCache;

typedef struct TopKBlocks
{
	SiftScopeSection disk;
	MemoryContext cx;
	MemoryContext parent_cx;
	SiftScopeMeta *meta;
	uint32		count;
	uint32		cap;
	bool		wide;
	bool		loaded;
	uint64		clock;
	SiftScopeTopKBlock64 *fences;
	TopKCache	cache[TOPK_CACHE_SLOTS];
} TopKBlocks;

static void
put_ring_as(StringInfo out, const SiftKeyRec *rec, bool wide, uint32 nrings)
{
	for (uint32 r = 0; r < nrings; r++)
	{
		SiftScopeNewest e[SIFT_SCOPE_TOPK_CAP];
		SiftTopKHeap h = {.n = sift_ring_count(&rec->root, r),.e = e};
		if (rec->from != NULL)
			h.n = sift_scope_topk_get_ring(rec->from, &rec->root, r, h.e);
		else
			sift_topk_read(rec->topk + sift_ring_start(&rec->root, r, rec->topk_wide), h.n, rec->topk_wide, h.e);
		(void) sift_topk_write(&h, wide, out);
	}
}
/* The legacy single block prefixes its raw length. Key blocks store it in the fences. */
static bool
pack_block(StringInfo out, uint64 start, bool legacy)
{
	uint64		raw_len = out->len - start;
	uint32		raw32 = (uint32) raw_len;
	char	   *packed;
	Size		cap,
				clen = 0;

	SIFT_INVARIANT(raw_len <= UINT32_MAX, "scope object: the rings take %llu bytes", (unsigned long long) raw_len);
	if (raw_len > 0 && (!legacy || raw_len <= 64 * 1024) && sift_scope_inner_lz4())
	{
		cap = sift_colz_bound(SIFT_CC_ALG_LZ4, raw_len);
		packed = palloc(cap);
		clen = sift_colz_compress(SIFT_CC_ALG_LZ4, 0, out->data + start, raw_len, packed, cap);
		if (clen > 0 && (clen + (legacy ? sizeof(raw32) : 0)) * 100 <= raw_len * (100 - SIFT_SCOPE_TOPK_LZ4_MIN_PCT))
		{
			out->len = start;
			if (legacy)
				appendBinaryStringInfo(out, (char *) &raw32, sizeof(raw32));
			appendBinaryStringInfo(out, packed, clen);
			pfree(packed);
			return true;
		}
		pfree(packed);
	}
	return false;
}

static void
write_block(StringInfo out, uint64 raw_off, SiftKeyRec *recs, uint32 n, uint32 nrings, bool wide)
{
	for (uint32 i = 0; i < n; i++)
		if (recs[i].root.flags & SIFT_L2_HAS_TOPK)
		{
			uint32		bytes = sift_rings_bytes(&recs[i].root, nrings, wide);

			uint64		off = raw_off + out->len;

			if (recs[i].topk_wide != wide)
				put_ring_as(out, &recs[i], wide, nrings);
			else if (recs[i].from != NULL)
				sift_scope_bytes_append(out, &recs[i].from->topk, sift_scope_ring_offset(&recs[i].root), bytes);
			else
				appendBinaryStringInfo(out, recs[i].topk, bytes);
			recs[i].root.topk_off = (uint32) off;
			recs[i].root.reserved0 = off >> 32;
		}
}

uint32
sift_scope_topk_write(SiftScopeWrite *out, SiftKeyRec *recs, uint32 nrecs, uint32 nrings, bool wide)
{
	const uint32 n = (nrecs + SIFT_SCOPE_KEY_BLOCK - 1) / SIFT_SCOPE_KEY_BLOCK;
	const uint64 start = out->len;
	StringInfoData block;
	SiftScopeTopKBlock64 *dir;
	uint64		raw = 0;
	uint32		flags;

	initStringInfo(&block);
	if (n <= 1)
	{
		write_block(&block, 0, recs, nrecs, nrings, wide);
		flags = pack_block(&block, 0, true) ? SIFT_SEC_LZ4 : 0;
		sift_scope_write(out, block.data, block.len);
		pfree(block.data);
		return flags;
	}
	dir = palloc(((Size) n + 1) * sizeof(*dir));
	for (uint32 i = 0; i < n; i++)
	{
		const uint32 first = i * SIFT_SCOPE_KEY_BLOCK;

		dir[i] = (SiftScopeTopKBlock64) {raw, out->len - start};
		resetStringInfo(&block);
		write_block(&block, raw, recs + first, Min(nrecs - first, SIFT_SCOPE_KEY_BLOCK), nrings, wide);
		raw += block.len;
		pack_block(&block, 0, false);
		sift_scope_write(out, block.data, block.len);
	}
	dir[n] = (SiftScopeTopKBlock64) {raw, out->len - start};
	flags = SIFT_SEC_TOPK_BLOCKS64;
	if (raw <= UINT32_MAX && dir[n].stored_off <= UINT32_MAX)
	{
		SiftScopeTopKBlock *small = palloc(((Size) n + 1) * sizeof(*small));

		for (uint32 i = 0; i <= n; i++)
			small[i] = (SiftScopeTopKBlock) {dir[i].raw_off, dir[i].stored_off};
		sift_scope_write(out, small, ((Size) n + 1) * sizeof(*small));
		pfree(small);
		flags = SIFT_SEC_TOPK_BLOCKS;
	}
	else
		sift_scope_write(out, dir, ((Size) n + 1) * sizeof(*dir));
	pfree(dir);
	pfree(block.data);
	return flags;
}

static char *
unpack_block(TopKBlocks *b, uint32 i, uint32 stored, uint32 raw)
{
	TopKCache  *victim = &b->cache[0];
	char	   *owned;
	const char *packed;

	for (int s = 0; s < TOPK_CACHE_SLOTS; s++)
	{
		TopKCache  *slot = &b->cache[s];

		if (slot->used != 0 && slot->block == i)
		{
			slot->used = ++b->clock;
			return slot->raw;
		}
		if (slot->used < victim->used)
			victim = slot;
	}
	packed = sift_scope_bytes_view(&b->disk, b->fences[i].stored_off, stored, &owned);
	if (victim->cap < raw)
	{
		victim->raw = victim->raw == NULL ? MemoryContextAlloc(b->cx, raw) : repalloc(victim->raw, raw);
		victim->cap = raw;
	}
	sift_colz_require(SIFT_CC_ALG_LZ4, "scope ring block");
	if (!sift_colz_decompress(SIFT_CC_ALG_LZ4, packed, stored, victim->raw, raw))
		SIFT_DAMAGE_OTHER_DATA(errmsg("invalid compressed scope ring block"));
	victim->block = i;
	victim->used = ++b->clock;
	if (owned != NULL)
		pfree(owned);
	return victim->raw;
}

static bool
topk_load_fences(TopKBlocks *b)
{
	const uint32 n = b->count;
	const Size	bytes = ((Size) n + 1) * (b->wide ? sizeof(SiftScopeTopKBlock64) : sizeof(SiftScopeTopKBlock));
	const uint64 dir = b->disk.len - bytes;

	if (n < 2 || b->disk.len < bytes)
		return false;
	b->fences = MemoryContextAlloc(b->cx, ((Size) n + 1) * sizeof(*b->fences));
	if (b->wide)
		sift_scope_bytes_read(&b->disk, dir, bytes, b->fences);
	else
	{
		SiftScopeTopKBlock *small = palloc(bytes);

		sift_scope_bytes_read(&b->disk, dir, bytes, small);
		for (uint32 i = 0; i <= n; i++)
			b->fences[i] = (SiftScopeTopKBlock64) {small[i].raw_off, small[i].stored_off};
		pfree(small);
	}
	if (b->fences[0].raw_off != 0 || b->fences[0].stored_off != 0 || b->fences[n].stored_off != dir)
		return false;
	for (uint32 i = 0; i < n; i++)
	{
		const uint64 raw = b->fences[i + 1].raw_off - b->fences[i].raw_off;
		const uint64 stored = b->fences[i + 1].stored_off - b->fences[i].stored_off;

		if (b->fences[i + 1].raw_off < b->fences[i].raw_off || b->fences[i + 1].stored_off < b->fences[i].stored_off ||
			raw > b->cap || stored > raw || raw > (uint64) stored * 255)
			return false;
		if (stored < raw)
			sift_colz_require(SIFT_CC_ALG_LZ4, "scope ring block");
	}
	b->loaded = true;
	return true;
}

static bool
topk_ensure_loaded(TopKBlocks *b)
{
	MemoryContext cx;

	if (b->loaded)
		return true;
	cx = sift_mem_allocset_create(b->parent_cx, "sift scope ring blocks");
	b->cx = cx;
	if (!topk_load_fences(b))
	{
		b->cx = NULL;
		MemoryContextDelete(cx);
		return false;
	}
	if (b->meta != NULL && b->meta->topk.read == sift_scope_topk_read_blocks && b->meta->topk.arg == b)
	{
		b->meta->topk_cx = cx;
		b->meta->topk.len = b->fences[b->count].raw_off;
		b->meta->topk_packed = false;
	}
	return true;
}

void
sift_scope_topk_read_blocks(void *arg, uint64 off, uint64 len, void *dst)
{
	TopKBlocks *b = arg;
	uint32		lo = 0, hi = b->count;

	if (!b->loaded && !topk_ensure_loaded(b))
		SIFT_DAMAGE_OTHER_DATA(errmsg("invalid scope ring block fences"));
	while (lo + 1 < hi)
	{
		const uint32 mid = lo + (hi - lo) / 2;

		if (b->fences[mid].raw_off <= off)
			lo = mid;
		else
			hi = mid;
	}
	const SiftScopeTopKBlock64 a = b->fences[lo], z = b->fences[lo + 1];
	const uint32 stored = z.stored_off - a.stored_off, raw = z.raw_off - a.raw_off;

	if (off + len > z.raw_off)
		SIFT_DAMAGE_OTHER_DATA(errmsg("scope ring crosses its key block"));
	if (stored == raw)
		sift_scope_bytes_read(&b->disk, a.stored_off + off - a.raw_off, len, dst);
	else
		memcpy(dst, unpack_block(b, lo, stored, raw) + (off - a.raw_off), len);
}

bool
sift_scope_topk_open_blocks(SiftScopeMeta *m, bool wide)
{
	const uint32 n = (m->hdr.nkeys + SIFT_SCOPE_KEY_BLOCK - 1) / SIFT_SCOPE_KEY_BLOCK;
	const uint32 cap = SIFT_SCOPE_KEY_BLOCK * m->ntopk_rings * SIFT_SCOPE_TOPK_CAP * sizeof(SiftScopeTopKEntryWide);
	TopKBlocks *b;

	/* Materialize deferred TOPK block fences on first ensure_topk() */
	if (m->topk.read == sift_scope_topk_read_blocks)
	{
		b = m->topk.arg;
		b->meta = m;
		if (!topk_ensure_loaded(b))
			return false;
		m->topk_cx = b->cx;
		m->topk.len = b->fences[b->count].raw_off;
		return true;
	}

	{
		const Size	bytes = ((Size) n + 1) * (wide ? sizeof(SiftScopeTopKBlock64) : sizeof(SiftScopeTopKBlock));

		if (n < 2 || m->topk.len < bytes)
			return false;
		b = palloc0(sizeof(*b));
		*b = (TopKBlocks) {.disk = m->topk, .parent_cx = CurrentMemoryContext, .meta = m, .count = n, .cap = cap, .wide = wide};
		m->topk_stored = m->topk.len;
		m->topk_cx = NULL;
		m->topk = (SiftScopeSection) {.len = m->topk.len, .read = sift_scope_topk_read_blocks, .arg = b};
		if (m->topk_packed)
			return true;
		if (!topk_ensure_loaded(b))
		{
			pfree(b);
			m->topk.read = NULL;
			m->topk.arg = NULL;
			return false;
		}
		return true;
	}
}

bool
sift_scope_topk_can_append(const SiftScopeMeta *old, uint64 add_len)
{
	if (old->topk_raw != NULL)
		return false;
	if (old->topk.read != sift_scope_topk_read_blocks)
		return !old->topk_packed;
	{
		TopKBlocks *b = old->topk.arg;

		if (!b->loaded && !topk_ensure_loaded(b))
			return false;
		if (b->count == 0)
			return false;
		return (b->fences[b->count].raw_off - b->fences[b->count - 1].raw_off) + add_len <= b->cap;
	}
}

static void
topk_copy_all(const SiftScopeSection *sec, SiftScopeWrite *out, char *dst)
{
	if (sec->len == 0)
		return;
	if (sec->read != sift_scope_topk_read_blocks)
	{
		if (out != NULL)
			sift_scope_stream_range(out, sec, 0, sec->len);
		else
			sift_scope_bytes_read(sec, 0, sec->len, dst);
		return;
	}
	{
		TopKBlocks *b = sec->arg;

		if (!b->loaded && !topk_ensure_loaded(b))
			SIFT_DAMAGE_OTHER_DATA(errmsg("invalid scope ring block fences"));
		for (uint32 i = 0; i < b->count; i++)
		{
			const uint64 off = b->fences[i].raw_off;
			const uint64 len = b->fences[i + 1].raw_off - off;

			if (len == 0)
				continue;
			if (out != NULL)
				sift_scope_stream_range(out, sec, off, len);
			else
				sift_scope_topk_read_blocks(b, off, len, dst + off);
		}
	}
}

void
sift_scope_topk_append_blocks(const SiftScopeMeta *old, const SiftScopeSection *pat_topk,
							  SiftScopeWrite *out, uint16 *flags_out, uint64 *delta_out)
{
	if (old->topk.read != sift_scope_topk_read_blocks)
	{
		*delta_out = old->topk.len;
		*flags_out = 0;
		if (old->topk.len > 0)
			sift_scope_stream_range(out, &old->topk, 0, old->topk.len);
		topk_copy_all(pat_topk, out, NULL);
		return;
	}
	{
		TopKBlocks *b = old->topk.arg;
		const uint32 n = b->count;
		const SiftScopeTopKBlock64 la = b->fences[n - 1],
									lz = b->fences[n];
		const uint64 last_raw = lz.raw_off - la.raw_off;
		const uint64 last_stored = lz.stored_off - la.stored_off;
		const uint64 new_raw = last_raw + pat_topk->len;
		SiftScopeTopKBlock64 *fences;
		uint64		new_stored;

		*delta_out = lz.raw_off;
		if (pat_topk->len == 0)
		{
			sift_scope_stream_range(out, &b->disk, 0, b->disk.len);
			*flags_out = b->wide ? SIFT_SEC_TOPK_BLOCKS64 : SIFT_SEC_TOPK_BLOCKS;
			return;
		}
		if (la.stored_off > 0)
			sift_scope_stream_range(out, &b->disk, 0, la.stored_off);
		{
			char	   *raw = palloc(Max(new_raw, 1));
			char	   *comp = NULL;
			Size		clen = 0;

			if (last_raw > 0)
			{
				if (last_stored == last_raw)
					sift_scope_bytes_read(&b->disk, la.stored_off, last_raw, raw);
				else
					memcpy(raw, unpack_block(b, n - 1, (uint32) last_stored, (uint32) last_raw), last_raw);
			}
			topk_copy_all(pat_topk, NULL, raw + last_raw);
			if (last_stored < last_raw && new_raw > 0 && sift_colz_available(SIFT_CC_ALG_LZ4))
			{
				const Size	cap = sift_colz_bound(SIFT_CC_ALG_LZ4, new_raw);

				comp = palloc(cap);
				clen = sift_colz_compress(SIFT_CC_ALG_LZ4, 0, raw, new_raw, comp, cap);
			}
			if (clen > 0 && (uint64) clen < new_raw && new_raw <= (uint64) clen * 255)
			{
				sift_scope_write(out, comp, (uint64) clen);
				new_stored = clen;
			}
			else
			{
				sift_scope_write(out, raw, new_raw);
				new_stored = new_raw;
			}
			if (comp != NULL)
				pfree(comp);
			pfree(raw);
		}
		fences = palloc(((Size) n + 1) * sizeof(*fences));
		memcpy(fences, b->fences, (Size) n * sizeof(*fences));
		fences[n] = (SiftScopeTopKBlock64) {lz.raw_off + pat_topk->len, la.stored_off + new_stored};
		if (fences[n].raw_off <= UINT32_MAX && fences[n].stored_off <= UINT32_MAX)
		{
			SiftScopeTopKBlock *small = palloc(((Size) n + 1) * sizeof(*small));

			for (uint32 i = 0; i <= n; i++)
				small[i] = (SiftScopeTopKBlock) {(uint32) fences[i].raw_off, (uint32) fences[i].stored_off};
			sift_scope_write(out, small, ((uint64) n + 1) * sizeof(*small));
			pfree(small);
			*flags_out = SIFT_SEC_TOPK_BLOCKS;
		}
		else
		{
			sift_scope_write(out, fences, ((uint64) n + 1) * sizeof(*fences));
			*flags_out = SIFT_SEC_TOPK_BLOCKS64;
		}
		pfree(fences);
	}
}
