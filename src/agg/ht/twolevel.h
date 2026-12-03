/*
 * agg/ht/twolevel.h - ClickHouse-style two-level (256-bucket) spillable hash table.
 *
 * Starts as a flat single-level SiftSaltedHT for cache-optimal low-cardinality aggregation
 * and automatically converts to 256 independent bucket tables (routed by top 8 hash bits
 * `hash >> 56`, matching SiftGroupSpill buckets 0..255) at ~100K groups or when approaching
 * work_mem. Keeps full work_mem active as a combining cache: under memory pressure, only the
 * coldest buckets evict to the single partitioned spill file while hot buckets stay resident.
 */
#ifndef SIFT_AGG_HT_TWOLEVEL_H
#define SIFT_AGG_HT_TWOLEVEL_H

#include "agg/ht/ht.h"
#include "agg/ht/spill.h"

#define SIFT_TWOLEVEL_BITS		8
#define SIFT_TWOLEVEL_BUCKETS	(1U << SIFT_TWOLEVEL_BITS)
#define SIFT_TWOLEVEL_THRESHOLD	98304U	/* ~100K groups auto-conversion threshold */

typedef struct SiftTwoLevelHT
{
	SiftRadixShape shape;
	MemoryContext cxt;
	bool		two_level;
	SiftSaltedHT single;
	SiftSaltedHT buckets[SIFT_TWOLEVEL_BUCKETS];
	bool		bucket_init[SIFT_TWOLEVEL_BUCKETS];
	uint64		bucket_epoch[SIFT_TWOLEVEL_BUCKETS];
	uint64		spilled_mask[SIFT_TWOLEVEL_BUCKETS / 64];
	uint64		epoch;
	uint64		count;
	uint32		evictions;
} SiftTwoLevelHT;

static inline uint32
sift_tlht_bucket_of(uint64 hash)
{
	return SIFT_HASH_RADIX(hash, SIFT_TWOLEVEL_BITS);
}

static inline bool
sift_tlht_bucket_spilled(const SiftTwoLevelHT *tl, uint32 b)
{
	return ((tl->spilled_mask[b >> 6] >> (b & 63)) & 1) != 0;
}

static inline uint8 *
sift_tlht_ext(const SiftTwoLevelHT *tl, const SiftAggSlot64 *slot)
{
	if (!tl->two_level)
		return sift_ht_ext(&tl->single, slot);
	return sift_ht_ext(&tl->buckets[sift_tlht_bucket_of(slot->hash64)], slot);
}

static inline const uint8 *
sift_tlht_wide_key(const SiftTwoLevelHT *tl, const SiftAggSlot64 *slot, uint32 *len)
{
	if (!tl->two_level)
		return sift_ht_wide_key(&tl->single, slot, len);
	return sift_ht_wide_key(&tl->buckets[sift_tlht_bucket_of(slot->hash64)], slot, len);
}

extern void sift_tlht_init(SiftTwoLevelHT *tl, const SiftRadixShape *shape, uint32 min_slots);
extern void sift_tlht_init_from_ht(SiftTwoLevelHT *tl, const SiftRadixShape *shape, SiftSaltedHT *src);
extern void sift_tlht_convert(SiftTwoLevelHT *tl);
extern SiftAggSlot64 *sift_tlht_upsert(SiftTwoLevelHT *tl, uint64 hash, const SiftInlineKey16 *key, bool *found);
extern SiftAggSlot64 *sift_tlht_upsert_wide(SiftTwoLevelHT *tl, uint64 hash, const void *key, uint32 len,
											uint64 nulls, bool *found);
extern void sift_tlht_upsert_batch(SiftTwoLevelHT *tl, const uint64 *hashes, const SiftInlineKey16 *keys,
								   uint32 n, SiftAggSlot64 **slots);
/* Evict coldest buckets into sp until resident bytes <= target_bytes; returns buckets evicted */
extern uint32 sift_tlht_evict_coldest(SiftTwoLevelHT *tl, SiftGroupSpill *sp, uint64 target_bytes);
/* Flush any remaining resident buckets (if only_spilled: only those already having disk chunks) */
extern void sift_tlht_flush_to_spill(SiftTwoLevelHT *tl, SiftGroupSpill *sp, bool only_spilled);
extern uint64 sift_tlht_bytes(const SiftTwoLevelHT *tl);
extern void sift_tlht_destroy(SiftTwoLevelHT *tl);

#endif							/* SIFT_AGG_HT_TWOLEVEL_H */
