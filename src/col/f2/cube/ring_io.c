#include "core/host.h"

#include "col/codec/codec.h"
#include "col/compress.h"
#include "col/f2/cube/int.h"
#include "core/damage.h"
#include "core/memtrack.h"

typedef struct TopKBlocks
{
	SiftScopeSection disk;
	MemoryContext cx;
	uint32		count;
	uint32		cached;
	SiftScopeTopKBlock  *fences;
	char	   *raw;
	Size		cap;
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
write_block(StringInfo out, uint32 raw_off, SiftKeyRec *recs, uint32 n, uint32 nrings, bool wide)
{
	for (uint32 i = 0; i < n; i++)
		if (recs[i].root.flags & SIFT_L2_HAS_TOPK)
		{
			uint32		bytes = sift_rings_bytes(&recs[i].root, nrings, wide);

			SIFT_INVARIANT((uint64) raw_off + out->len + bytes <= UINT32_MAX, "scope object: the rings of %u keys do not fit a 32-bit offset", i + 1);
			uint32		off = raw_off + out->len;

			if (recs[i].topk_wide != wide)
				put_ring_as(out, &recs[i], wide, nrings);
			else if (recs[i].from != NULL)
				sift_scope_bytes_append(out, &recs[i].from->topk, recs[i].root.topk_off, bytes);
			else
				appendBinaryStringInfo(out, recs[i].topk, bytes);
			recs[i].root.topk_off = off;
		}
}

uint32
sift_scope_topk_write(StringInfo out, uint64 start, SiftKeyRec *recs, uint32 nrecs, uint32 nrings, bool wide)
{
	const uint32 n = (nrecs + SIFT_SCOPE_KEY_BLOCK - 1) / SIFT_SCOPE_KEY_BLOCK;
	StringInfoData block;
	SiftScopeTopKBlock  *dir;
	uint32		raw = 0;

	initStringInfo(&block);
	if (n <= 1)
	{
		write_block(&block, 0, recs, nrecs, nrings, wide);
		appendBinaryStringInfo(out, block.data, block.len);
		pfree(block.data);
		return pack_block(out, start, true) ? SIFT_SEC_LZ4 : 0;
	}
	dir = palloc((n + 1) * sizeof(*dir));
	for (uint32 i = 0; i < n; i++)
	{
		const uint32 first = i * SIFT_SCOPE_KEY_BLOCK;

		dir[i] = (SiftScopeTopKBlock) {raw, out->len - start};
		resetStringInfo(&block);
		write_block(&block, raw, recs + first, Min(nrecs - first, SIFT_SCOPE_KEY_BLOCK), nrings, wide);
		raw += block.len;
		pack_block(&block, 0, false);
		appendBinaryStringInfo(out, block.data, block.len);
	}
	dir[n] = (SiftScopeTopKBlock) {raw, out->len - start};
	appendBinaryStringInfo(out, (char *) dir, (n + 1) * sizeof(*dir));
	pfree(dir);
	pfree(block.data);
	return SIFT_SEC_TOPK_BLOCKS;
}

static void
unpack_block(TopKBlocks *b, uint32 i, uint32 stored, uint32 raw)
{
	char	   *owned;
	const char *packed = sift_scope_bytes_view(&b->disk, b->fences[i].stored_off, stored, &owned);

	if (b->cap < raw)
	{
		b->raw = b->raw == NULL ? MemoryContextAlloc(b->cx, raw) : repalloc(b->raw, raw);
		b->cap = raw;
	}
	if (!sift_colz_decompress(SIFT_CC_ALG_LZ4, packed, stored, b->raw, raw))
		SIFT_DAMAGE_OTHER_DATA(errmsg("invalid compressed scope ring block"));
	b->cached = i;
	if (owned != NULL)
		pfree(owned);
}

void
sift_scope_topk_read_blocks(void *arg, uint64 off, uint64 len, void *dst)
{
	TopKBlocks *b = arg;
	uint32		lo = 0, hi = b->count;

	while (lo + 1 < hi)
	{
		const uint32 mid = lo + (hi - lo) / 2;

		if (b->fences[mid].raw_off <= off)
			lo = mid;
		else
			hi = mid;
	}
	const SiftScopeTopKBlock a = b->fences[lo], z = b->fences[lo + 1];
	const uint32 stored = z.stored_off - a.stored_off, raw = z.raw_off - a.raw_off;

	if (off + len > z.raw_off)
		SIFT_DAMAGE_OTHER_DATA(errmsg("scope ring crosses its key block"));
	if (stored == raw)
		sift_scope_bytes_read(&b->disk, a.stored_off + off - a.raw_off, len, dst);
	else
	{
		if (b->cached != lo)
			unpack_block(b, lo, stored, raw);
		memcpy(dst, b->raw + off - a.raw_off, len);
	}
}

bool
sift_scope_topk_open_blocks(SiftScopeMeta *m)
{
	const uint32 n = (m->hdr.nkeys + SIFT_SCOPE_KEY_BLOCK - 1) / SIFT_SCOPE_KEY_BLOCK;
	const Size bytes = (n + 1) * sizeof(SiftScopeTopKBlock);
	const uint32 cap = SIFT_SCOPE_KEY_BLOCK * m->ntopk_rings * SIFT_SCOPE_TOPK_CAP * sizeof(SiftScopeTopKEntryWide);
	MemoryContext cx;
	TopKBlocks *b;

	if (n < 2 || m->topk.len < bytes || m->topk.len - bytes > UINT32_MAX)
		return false;
	cx = sift_mem_allocset_create(CurrentMemoryContext, "sift scope ring blocks");
	b = MemoryContextAlloc(cx, sizeof(*b));
	*b = (TopKBlocks) {.disk = m->topk,.cx = cx,.count = n,.cached = UINT32_MAX};
	b->fences = MemoryContextAlloc(cx, bytes);
	const uint64 dir = m->topk.len - bytes;

	sift_scope_bytes_read(&b->disk, dir, bytes, b->fences);
	if (b->fences[0].raw_off != 0 || b->fences[0].stored_off != 0 || b->fences[n].stored_off != dir)
		goto invalid;
	for (uint32 i = 0; i < n; i++)
	{
		const uint32 raw = b->fences[i + 1].raw_off - b->fences[i].raw_off;
		const uint32 stored = b->fences[i + 1].stored_off - b->fences[i].stored_off;

		if (raw > cap || stored > raw || raw > (uint64) stored * 255 || (stored < raw && !sift_colz_available(SIFT_CC_ALG_LZ4)))
			goto invalid;
	}
	m->topk_stored = m->topk.len;
	m->topk_cx = cx;
	m->topk = (SiftScopeSection) {.len = b->fences[n].raw_off,.read = sift_scope_topk_read_blocks,.arg = b};
	return true;

invalid:
	MemoryContextDelete(cx);
	return false;
}
