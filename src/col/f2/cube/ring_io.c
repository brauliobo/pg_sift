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
			raw > b->cap || stored > raw || raw > (uint64) stored * 255 || (stored < raw && !sift_colz_available(SIFT_CC_ALG_LZ4)))
			return false;
	}
	b->loaded = true;
	return true;
}

void
sift_scope_topk_read_blocks(void *arg, uint64 off, uint64 len, void *dst)
{
	TopKBlocks *b = arg;
	uint32		lo = 0, hi = b->count;

	if (!b->loaded && !topk_load_fences(b))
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
	MemoryContext cx;
	TopKBlocks *b;

	/* Materialize deferred TOPK block fences on first ensure_topk() */
	if (m->topk.read == sift_scope_topk_read_blocks)
	{
		TopKBlocks *stub = m->topk.arg;

		if (stub->loaded)
			return true;
		cx = sift_mem_allocset_create(stub->cx, "sift scope ring blocks");
		b = MemoryContextAllocZero(cx, sizeof(*b));
		*b = (TopKBlocks) {.disk = stub->disk, .cx = cx, .count = stub->count, .cap = stub->cap, .wide = stub->wide};
		if (!topk_load_fences(b))
		{
			MemoryContextDelete(cx);
			return false;
		}
		pfree(stub);
		m->topk_cx = cx;
		m->topk = (SiftScopeSection) {.len = b->fences[b->count].raw_off, .read = sift_scope_topk_read_blocks, .arg = b};
		return true;
	}

	{
		const Size	bytes = ((Size) n + 1) * (wide ? sizeof(SiftScopeTopKBlock64) : sizeof(SiftScopeTopKBlock));

		if (n < 2 || m->topk.len < bytes)
			return false;
		if (m->topk_packed)
		{
			b = palloc0(sizeof(*b));
			*b = (TopKBlocks) {.disk = m->topk, .cx = CurrentMemoryContext, .count = n, .cap = cap, .wide = wide};
			m->topk_stored = m->topk.len;
			m->topk_cx = NULL;
			m->topk = (SiftScopeSection) {.len = m->topk.len, .read = sift_scope_topk_read_blocks, .arg = b};
			return true;
		}
	}
	cx = sift_mem_allocset_create(CurrentMemoryContext, "sift scope ring blocks");
	b = MemoryContextAllocZero(cx, sizeof(*b));
	*b = (TopKBlocks) {.disk = m->topk, .cx = cx, .count = n, .cap = cap, .wide = wide};
	if (!topk_load_fences(b))
	{
		MemoryContextDelete(cx);
		return false;
	}
	m->topk_stored = m->topk.len;
	m->topk_cx = cx;
	m->topk = (SiftScopeSection) {.len = b->fences[n].raw_off, .read = sift_scope_topk_read_blocks, .arg = b};
	return true;
}
