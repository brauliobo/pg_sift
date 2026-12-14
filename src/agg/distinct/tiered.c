/*
 * agg/distinct/tiered.c - 3-tier adaptive per-group COUNT(DISTINCT) implementation (agg/distinct/tiered.h).
 */
#include "postgres.h"

#include "miscadmin.h"
#include "port/pg_bitutils.h"
#include "utils/memutils.h"

#include "agg/distinct/tiered.h"

#define TIER_POOL_CLASSES	5	/* 64B, 128B, 256B, 512B, 1024B */
#define TIER_MIN_CHUNK		4096U
#define TIER_MAX_CHUNK		65536U
#define TIER_BLOCK_MASK		1023U
#define TIER_CHUNK_SHIFT	10
#define TIER_NO_HANDLE		UINT32_MAX

StaticAssertDecl((TIER_MAX_CHUNK >> 6) == 1024, "max blocks per chunk fits 10-bit handle index");

typedef struct TierPool
{
	uint64	  **chunks;
	uint32	   *chunk_blocks;
	uint32		nchunks;
	uint32		chunks_cap;
	uint32		used_in_last;
	uint32		free_head;
} TierPool;

struct SiftTieredSet
{
	MemoryContext cx;
	uint64		budget;
	uint64		bytes;
	TierPool	pool[TIER_POOL_CLASSES];
};

static inline uint32
class_bytes(uint32 cls)
{
	return 64U << cls;
}

static inline uint32
class_words(uint32 cls)
{
	return 8U << cls;
}

static inline uint32
handle_chunk(uint32 h)
{
	return h >> TIER_CHUNK_SHIFT;
}

static inline uint32
handle_slot(uint32 h)
{
	return h & TIER_BLOCK_MASK;
}

static inline uint32
make_handle(uint32 chunk, uint32 slot)
{
	return (chunk << TIER_CHUNK_SHIFT) | slot;
}

static inline uint64 *
pool_ptr(const SiftTieredSet *ts, uint32 cls, uint32 h)
{
	const TierPool *p = &ts->pool[cls];

	return p->chunks[handle_chunk(h)] + (Size) handle_slot(h) * class_words(cls);
}

static uint32
pool_alloc(SiftTieredSet *ts, uint32 cls, bool zero)
{
	TierPool   *p = &ts->pool[cls];
	const uint32 bbytes = class_bytes(cls);
	uint32		h;
	uint64	   *blk;

	if (p->free_head != TIER_NO_HANDLE)
	{
		h = p->free_head;
		blk = pool_ptr(ts, cls, h);
		memcpy(&p->free_head, blk, sizeof(p->free_head));
		if (zero)
			memset(blk, 0, bbytes);
		return h;
	}
	if (p->nchunks == 0 || p->used_in_last == p->chunk_blocks[p->nchunks - 1])
	{
		const uint32 cbytes = Min(TIER_MAX_CHUNK, TIER_MIN_CHUNK << Min(p->nchunks, 4U));
		const uint32 blocks = cbytes / bbytes;
		uint64	   *chunk;

		if (ts->bytes + cbytes > ts->budget)
			return TIER_NO_HANDLE;
		if (p->nchunks == p->chunks_cap)
		{
			const uint32 ncap = Max(p->chunks_cap * 2, 8U);

			/* check-memory: allow chunk directory bounded by budget / 4096 */
			p->chunks = p->chunks ? repalloc(p->chunks, ncap * sizeof(*p->chunks)) :
				MemoryContextAlloc(ts->cx, ncap * sizeof(*p->chunks));
			/* check-memory: allow chunk directory bounded by budget / 4096 */
			p->chunk_blocks = p->chunk_blocks ? repalloc(p->chunk_blocks, ncap * sizeof(*p->chunk_blocks)) :
				MemoryContextAlloc(ts->cx, ncap * sizeof(*p->chunk_blocks));
			p->chunks_cap = ncap;
		}
		chunk = MemoryContextAlloc(ts->cx, cbytes);
		p->chunks[p->nchunks] = chunk;
		p->chunk_blocks[p->nchunks] = blocks;
		p->nchunks++;
		p->used_in_last = 0;
		ts->bytes += cbytes;
	}
	h = make_handle(p->nchunks - 1, p->used_in_last++);
	blk = pool_ptr(ts, cls, h);
	if (zero)
		memset(blk, 0, bbytes);
	return h;
}

static void
pool_free(SiftTieredSet *ts, uint32 cls, uint32 h)
{
	TierPool   *p = &ts->pool[cls];
	uint64	   *blk = pool_ptr(ts, cls, h);

	memcpy(blk, &p->free_head, sizeof(p->free_head));
	p->free_head = h;
}

static SiftTieredSet *
sift_tiered_create(MemoryContext cx, uint64 budget_bytes)
{
	SiftTieredSet *ts = MemoryContextAllocZero(cx, sizeof(SiftTieredSet));

	ts->cx = cx;
	ts->budget = budget_bytes;
	ts->bytes = sizeof(SiftTieredSet);
	for (int c = 0; c < TIER_POOL_CLASSES; c++)
		ts->pool[c].free_head = TIER_NO_HANDLE;
	return ts;
}

static void
sift_tiered_set_budget(SiftTieredSet *ts, uint64 budget_bytes)
{
	ts->budget = budget_bytes;
}

uint64
sift_tiered_bytes(const SiftTieredSet *ts)
{
	return ts->bytes;
}

void
sift_tiered_free(SiftTieredSet *ts)
{
	for (int c = 0; c < TIER_POOL_CLASSES; c++)
	{
		TierPool   *p = &ts->pool[c];

		for (uint32 i = 0; i < p->nchunks; i++)
			pfree(p->chunks[i]);
		if (p->chunks != NULL)
			pfree(p->chunks);
		if (p->chunk_blocks != NULL)
			pfree(p->chunk_blocks);
	}
	pfree(ts);
}

static inline uint32
bitset_class_for(uint64 span_needed)
{
	uint32		cls = 0;

	while (cls < TIER_POOL_CLASSES - 1 && (UINT64CONST(512) << cls) < span_needed)
		cls++;
	return cls;
}

static inline void
bitset_set(uint64 *bits, uint64 off)
{
	bits[off >> 6] |= UINT64CONST(1) << (off & 63);
}

static inline bool
bitset_test_and_set(uint64 *bits, uint64 off)
{
	uint64	   *w = &bits[off >> 6];
	const uint64 bit = UINT64CONST(1) << (off & 63);

	if (*w & bit)
		return false;
	*w |= bit;
	return true;
}

static SiftDu64G *
ensure_gflat(MemoryContext cx, uint64 budget, const SiftTieredSet *ts, SiftDu64G **gflat_ptr)
{
	const uint64 ts_b = ts != NULL ? sift_tiered_bytes(ts) : 0;
	const uint64 gb = budget > ts_b ? budget - ts_b : 0;

	if (*gflat_ptr == NULL)
	{
		if (gb < 2048)
			return NULL;
		*gflat_ptr = sift_du64g_create(cx, gb);
	}
	else
		sift_du64g_set_budget(*gflat_ptr, gb);
	return *gflat_ptr;
}

static bool
promote_inline_to_slab(SiftTieredSet *ts, AggAcc *acc, uint64 val)
{
	const uint64 nan_bit = (uint64) acc->n & SIFT_TIER_NAN_BIT;
	const uint32 h = pool_alloc(ts, 0, false);
	uint64	   *blk;
	int64		mn,
				mx;
	uint64		vals[4];

	if (h == TIER_NO_HANDLE)
		return false;
	vals[0] = acc->v0;
	vals[1] = (uint64) acc->v1;
	vals[2] = (uint64) acc->aux;
	vals[3] = val;
	blk = pool_ptr(ts, 0, h);
	memcpy(blk, vals, sizeof(vals));
	mn = mx = (int64) vals[0];
	for (int i = 1; i < 4; i++)
	{
		const int64 x = (int64) vals[i];

		if (x < mn)
			mn = x;
		if (x > mx)
			mx = x;
	}
	acc->v0 = (uint64) mn;
	acc->v1 = mx;
	acc->aux = 0;
	acc->n = (int64) (SIFT_TIER_SLAB | nan_bit | (UINT64CONST(4) << SIFT_TIER_SLAB_SHIFT) | ((uint64) h << SIFT_TIER_HANDLE_SHIFT));
	return true;
}

static bool
promote_slab_to_bitset(SiftTieredSet *ts, AggAcc *acc, uint32 h_slab, uint64 *blk, int64 mn, int64 mx, uint64 val)
{
	const uint64 nan_bit = (uint64) acc->n & SIFT_TIER_NAN_BIT;
	const uint64 span = (uint64) mx - (uint64) mn + 1;
	const uint32 bcls = bitset_class_for(span);
	const uint64 nbits = UINT64CONST(512) << bcls;
	const uint32 bh = pool_alloc(ts, bcls, true);
	const uint64 base = (int64) val < (int64) blk[0] ? (uint64) mx + 1 - nbits : (uint64) mn;
	uint64	   *bits;

	if (bh == TIER_NO_HANDLE)
		return false;
	bits = pool_ptr(ts, bcls, bh);
	for (uint32 i = 0; i < 32; i++)
		bitset_set(bits, blk[i] - base);
	bitset_set(bits, val - base);
	pool_free(ts, 2, h_slab);
	acc->v0 = base;
	acc->v1 = (int64) nbits;
	acc->aux = 33;
	acc->n = (int64) (SIFT_TIER_BITSET | nan_bit | ((uint64) bcls << SIFT_TIER_CNT_SHIFT) | ((uint64) bh << SIFT_TIER_HANDLE_SHIFT));
	return true;
}

static bool
promote_slab_to_gflat(MemoryContext cx, uint64 budget, SiftTieredSet *ts, SiftDu64G **gflat_ptr,
					  AggAcc *acc, uint32 gid, uint32 h_slab, const uint64 *blk, uint64 val)
{
	const uint64 nan_bit = (uint64) acc->n & SIFT_TIER_NAN_BIT;
	SiftDu64G  *d = ensure_gflat(cx, budget, ts, gflat_ptr);

	if (d == NULL)
		return false;

	for (uint32 i = 0; i < 32; i++)
		if (!sift_du64g_add(d, gid, blk[i]))
			return false;
	if (!sift_du64g_add(d, gid, val))
		return false;
	pool_free(ts, 2, h_slab);
	acc->n = (int64) (SIFT_TIER_SPILLABLE | nan_bit);
	acc->v0 = 0;
	acc->v1 = 0;
	acc->aux = 0;
	return true;
}

static bool
add_slab(MemoryContext cx, uint64 budget, SiftTieredSet *ts, SiftDu64G **gflat_ptr, AggAcc *acc, uint32 gid, uint64 val)
{
	const uint64 w = (uint64) acc->n;
	const uint32 cls = (uint32) ((w >> SIFT_TIER_CNT_SHIFT) & 0xF);
	const uint32 cnt = (uint32) ((w >> SIFT_TIER_SLAB_SHIFT) & 0xFF);
	const uint32 h = (uint32) (w >> SIFT_TIER_HANDLE_SHIFT);
	uint64	   *blk = pool_ptr(ts, cls, h);
	const uint32 cap = class_words(cls);
	int64		mn,
				mx;

	for (uint32 i = 0; i < cnt; i++)
		if (blk[i] == val)
			return true;
	mn = (int64) acc->v0;
	mx = acc->v1;
	if ((int64) val < mn)
		mn = (int64) val;
	if ((int64) val > mx)
		mx = (int64) val;
	if (cnt < cap)
	{
		blk[cnt] = val;
		acc->v0 = (uint64) mn;
		acc->v1 = mx;
		acc->n = (int64) ((w & ~UINT64CONST(0xFF00)) | ((uint64) (cnt + 1) << SIFT_TIER_SLAB_SHIFT));
		return true;
	}
	if (cls < 2)
	{
		const uint32 nh = pool_alloc(ts, cls + 1, false);
		uint64	   *nblk;

		if (nh == TIER_NO_HANDLE)
			return false;
		nblk = pool_ptr(ts, cls + 1, nh);
		memcpy(nblk, blk, cnt * sizeof(uint64));
		nblk[cnt] = val;
		pool_free(ts, cls, h);
		acc->v0 = (uint64) mn;
		acc->v1 = mx;
		acc->n = (int64) (SIFT_TIER_SLAB | (w & SIFT_TIER_NAN_BIT) | ((uint64) (cls + 1) << SIFT_TIER_CNT_SHIFT) |
						  ((uint64) (cnt + 1) << SIFT_TIER_SLAB_SHIFT) | ((uint64) nh << SIFT_TIER_HANDLE_SHIFT));
		return true;
	}
	/* 33rd distinct value: Tier 2 (dense bitset) when compact, else Tier 3 (SiftDu64G) */
	if ((uint64) mx - (uint64) mn < SIFT_TIER2_MAX_BITS)
		return promote_slab_to_bitset(ts, acc, h, blk, mn, mx, val);
	return promote_slab_to_gflat(cx, budget, ts, gflat_ptr, acc, gid, h, blk, val);
}

static uint64
bitset_hi(const uint64 *bits, uint64 nbits)
{
	const uint32 nwords = (uint32) (nbits >> 6);

	for (uint32 w = nwords; w > 0; w--)
		if (bits[w - 1] != 0)
			return ((uint64) (w - 1) << 6) + (uint64) (63 - __builtin_clzll(bits[w - 1]));
	return 0;
}

static void
bitset_copy_shifted(uint64 *dst, const uint64 *src, uint64 old_nbits, uint64 shift)
{
	const uint32 nwords = (uint32) (old_nbits >> 6);

	if (shift == 0)
	{
		memcpy(dst, src, nwords * sizeof(uint64));
		return;
	}
	for (uint32 w = 0; w < nwords; w++)
	{
		uint64		m = src[w];

		while (m != 0)
		{
			const uint64 bit = (uint64) (w << 6) + (uint64) __builtin_ctzll(m);

			bitset_set(dst, bit + shift);
			m &= m - 1;
		}
	}
}

static bool
grow_bitset(SiftTieredSet *ts, AggAcc *acc, uint32 bcls, uint32 h, uint64 *old_bits,
			uint64 old_base, uint64 old_nbits, uint64 new_base, uint32 nbcls, uint64 val)
{
	const uint64 nan_bit = (uint64) acc->n & SIFT_TIER_NAN_BIT;
	const uint64 shift = old_base - new_base;
	uint64	   *nbits_ptr;
	uint32		nh = h;

	if (nbcls == bcls)
	{
		uint64		tmp[SIFT_TIER2_MAX_BITS / 64];
		const uint32 nwords = (uint32) (old_nbits >> 6);

		memset(tmp, 0, nwords * sizeof(uint64));
		bitset_copy_shifted(tmp, old_bits, old_nbits, shift);
		bitset_set(tmp, val - new_base);
		memcpy(old_bits, tmp, nwords * sizeof(uint64));
	}
	else
	{
		nh = pool_alloc(ts, nbcls, true);
		if (nh == TIER_NO_HANDLE)
			return false;
		nbits_ptr = pool_ptr(ts, nbcls, nh);
		bitset_copy_shifted(nbits_ptr, old_bits, old_nbits, shift);
		bitset_set(nbits_ptr, val - new_base);
		pool_free(ts, bcls, h);
	}
	acc->v0 = new_base;
	acc->v1 = (int64) (UINT64CONST(512) << nbcls);
	acc->aux++;
	acc->n = (int64) (SIFT_TIER_BITSET | nan_bit | ((uint64) nbcls << SIFT_TIER_CNT_SHIFT) | ((uint64) nh << SIFT_TIER_HANDLE_SHIFT));
	return true;
}

static bool
promote_bitset_to_gflat(MemoryContext cx, uint64 budget, SiftTieredSet *ts, SiftDu64G **gflat_ptr,
						AggAcc *acc, uint32 gid, uint32 bcls, uint32 h, const uint64 *bits, uint64 base, uint64 nbits, uint64 val)
{
	const uint64 nan_bit = (uint64) acc->n & SIFT_TIER_NAN_BIT;
	const uint32 nwords = (uint32) (nbits >> 6);
	SiftDu64G  *d = ensure_gflat(cx, budget, ts, gflat_ptr);

	if (d == NULL)
		return false;

	for (uint32 w = 0; w < nwords; w++)
	{
		uint64		m = bits[w];

		while (m != 0)
		{
			const uint64 bit = (uint64) (w << 6) + (uint64) __builtin_ctzll(m);

			if (!sift_du64g_add(d, gid, base + bit))
				return false;
			m &= m - 1;
		}
	}
	if (!sift_du64g_add(d, gid, val))
		return false;
	pool_free(ts, bcls, h);
	acc->n = (int64) (SIFT_TIER_SPILLABLE | nan_bit);
	acc->v0 = 0;
	acc->v1 = 0;
	acc->aux = 0;
	return true;
}

static bool
add_bitset(MemoryContext cx, uint64 budget, SiftTieredSet *ts, SiftDu64G **gflat_ptr, AggAcc *acc, uint32 gid, uint64 val)
{
	const uint64 w = (uint64) acc->n;
	const uint32 bcls = (uint32) ((w >> SIFT_TIER_CNT_SHIFT) & 0xF);
	const uint32 h = (uint32) (w >> SIFT_TIER_HANDLE_SHIFT);
	uint64	   *bits = pool_ptr(ts, bcls, h);
	const uint64 base = acc->v0;
	const uint64 nbits = (uint64) acc->v1;
	const uint64 off = val - base;

	if (likely(off < nbits))
	{
		if (bitset_test_and_set(bits, off))
			acc->aux++;
		return true;
	}
	{
		const uint64 back = base - val;

		if (back < SIFT_TIER2_MAX_BITS)
		{
			const uint64 need_span = bitset_hi(bits, nbits) + 1 + back;

			if (need_span <= SIFT_TIER2_MAX_BITS && (uint64) (acc->aux + 1) * 32 >= need_span)
			{
				const uint64 target = need_span > nbits - (nbits >> 2) && nbits < SIFT_TIER2_MAX_BITS ?
					Min((uint64) SIFT_TIER2_MAX_BITS, Max(need_span, nbits + 1)) : Max(need_span, nbits);
				const uint32 nbcls = bitset_class_for(target);
				const uint64 new_nbits = UINT64CONST(512) << nbcls;
				const uint64 slack = new_nbits - need_span;
				const uint64 shift = back + slack - (slack >> 2);

				return grow_bitset(ts, acc, bcls, h, bits, base, nbits, base - shift, nbcls, val);
			}
		}
		else if (off + 1 <= SIFT_TIER2_MAX_BITS && (uint64) (acc->aux + 1) * 32 >= off + 1)
			return grow_bitset(ts, acc, bcls, h, bits, base, nbits, base, bitset_class_for(off + 1), val);
	}
	return promote_bitset_to_gflat(cx, budget, ts, gflat_ptr, acc, gid, bcls, h, bits, base, nbits, val);
}

bool
sift_tiered_add_slow(MemoryContext cx, uint64 budget, SiftTieredSet **ts_ptr, SiftDu64G **gflat_ptr,
					 AggAcc *acc, uint32 gid, uint64 val)
{
	const uint32 tag = sift_tiered_tag(acc);
	const uint64 gflat_b = *gflat_ptr != NULL ? sift_du64g_bytes(*gflat_ptr) : 0;
	const uint64 ts_budget = budget > gflat_b ? budget - gflat_b : 0;

	if (tag == SIFT_TIER_SPILLABLE)
	{
		SiftDu64G  *d = ensure_gflat(cx, budget, *ts_ptr, gflat_ptr);

		return d != NULL && sift_du64g_add(d, gid, val);
	}
	if (*ts_ptr == NULL)
		*ts_ptr = sift_tiered_create(cx, ts_budget);
	else
		sift_tiered_set_budget(*ts_ptr, ts_budget);
	if (tag == SIFT_TIER_INLINE)
		return promote_inline_to_slab(*ts_ptr, acc, val);
	if (tag == SIFT_TIER_SLAB)
		return add_slab(cx, budget, *ts_ptr, gflat_ptr, acc, gid, val);
	return add_bitset(cx, budget, *ts_ptr, gflat_ptr, acc, gid, val);
}

void
sift_tiered_finalize(AggAcc *acc)
{
	const uint64 w = (uint64) acc->n;
	const uint32 tag = (uint32) (w & SIFT_TIER_TAG_MASK);
	const int64	has_nan = (w & SIFT_TIER_NAN_BIT) != 0 ? 1 : 0;
	uint64		cnt = 0;

	switch (tag)
	{
		case SIFT_TIER_INLINE:
			cnt = (w >> SIFT_TIER_CNT_SHIFT) & 0xF;
			break;
		case SIFT_TIER_SLAB:
			cnt = (w >> SIFT_TIER_SLAB_SHIFT) & 0xFF;
			break;
		case SIFT_TIER_BITSET:
			cnt = (uint64) acc->aux;
			break;
		case SIFT_TIER_SPILLABLE:
		case SIFT_TIER_EMPTY:
		default:
			cnt = 0;
			break;
	}
	*acc = (AggAcc) {.n = 0, .v0 = cnt, .v1 = 0, .aux = has_nan};
}

void
sift_tiered_drain_acc(SiftTieredSet *ts, AggAcc *acc, SiftTieredEmitFn fn, void *arg)
{
	const uint64 w = (uint64) acc->n;
	const uint32 tag = (uint32) (w & SIFT_TIER_TAG_MASK);
	const int64	has_nan = (w & SIFT_TIER_NAN_BIT) != 0 ? 1 : 0;

	if (w == 0)
		return;
	switch (tag)
	{
		case SIFT_TIER_INLINE:
			{
				const uint32 cnt = (uint32) ((w >> SIFT_TIER_CNT_SHIFT) & 0xF);

				fn(arg, acc->v0);
				if (cnt >= 2)
					fn(arg, (uint64) acc->v1);
				if (cnt == 3)
					fn(arg, (uint64) acc->aux);
			}
			break;
		case SIFT_TIER_SLAB:
			{
				const uint32 cls = (uint32) ((w >> SIFT_TIER_CNT_SHIFT) & 0xF);
				const uint32 cnt = (uint32) ((w >> SIFT_TIER_SLAB_SHIFT) & 0xFF);
				const uint32 h = (uint32) (w >> SIFT_TIER_HANDLE_SHIFT);
				const uint64 *blk = pool_ptr(ts, cls, h);

				for (uint32 i = 0; i < cnt; i++)
					fn(arg, blk[i]);
				pool_free(ts, cls, h);
			}
			break;
		case SIFT_TIER_BITSET:
			{
				const uint32 bcls = (uint32) ((w >> SIFT_TIER_CNT_SHIFT) & 0xF);
				const uint32 h = (uint32) (w >> SIFT_TIER_HANDLE_SHIFT);
				const uint64 *bits = pool_ptr(ts, bcls, h);
				const uint64 base = acc->v0;
				const uint32 nwords = (uint32) ((uint64) acc->v1 >> 6);

				for (uint32 i = 0; i < nwords; i++)
				{
					uint64		m = bits[i];

					while (m != 0)
					{
						const uint64 bit = (uint64) (i << 6) + (uint64) __builtin_ctzll(m);

						fn(arg, base + bit);
						m &= m - 1;
					}
				}
				pool_free(ts, bcls, h);
			}
			break;
		case SIFT_TIER_SPILLABLE:
		case SIFT_TIER_EMPTY:
		default:
			break;
	}
	*acc = (AggAcc) {.n = 0, .v0 = 0, .v1 = 0, .aux = has_nan};
}
