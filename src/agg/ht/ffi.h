#ifndef SIFT_AGG_HT_FFI_H
#define SIFT_AGG_HT_FFI_H

#include "agg/ht/ht.h"
#include "core/limits.h"

/* The buffer a record is built in: it grows */
typedef struct SiftRecBuf
{
	uint8	   *p;
	uint32		cap;
} SiftRecBuf;

/* Gets a record of one group (the hash of its group, the record, its length) */
typedef void (*SiftRecPut) (void *arg, uint64 hash, const uint8 *rec, uint32 len);

struct SiftRecMerge;

/*
 * The state of a group beyond its key: init puts a new group in its empty state, merge adds the state of src (a partial group of another table) into
 * dst; slot aggregates and the state block (NULL when the table has none) are both passed, with the shape (ctx is the caller's). wide_key, ext_stride
 * and ext_dist_off are those of sift_ht_init_ex, of the tables that make the records and the ones that merge them alike. A shape with ext_dist_off set
 * keeps count(DISTINCT) sets, which are shipped as records of values, never as the sets.
 *
 * A group whose state points into memory that does not go with the record (a value interned in the caller's tables, a string in its arena) has records of its
 * own, that hold the values: flush puts every group of a table as them (the slot records are not made), merge_rec merges one into the table of m, and part_begin
 * is called before a partition is merged, the memory of the values of the one before given back; held is the bytes the caller holds for the values of the
 * partition in hand, which count against the budget of its table.
 */
typedef struct SiftRadixShape
{
	bool		wide_key;
	bool		inline_ext;
	uint32		ext_stride;
	uint32		ext_dist_off;
	const void *ctx;
	void		(*init) (const struct SiftRadixShape *sh, SiftAggSlot64 *slot, uint8 *ext);
	void		(*merge) (const struct SiftRadixShape *sh, SiftAggSlot64 *dst, uint8 *dst_ext, const SiftAggSlot64 *src, const uint8 *src_ext);
	void		(*flush) (const struct SiftRadixShape *sh, const SiftSaltedHT *ht, SiftRecBuf *buf, SiftRecPut put, void *arg);
	void		(*merge_rec) (const struct SiftRadixShape *sh, struct SiftRecMerge *m, const uint8 *rec);
	void		(*part_begin) (const struct SiftRadixShape *sh);
	uint64		(*held) (const struct SiftRadixShape *sh);
} SiftRadixShape;

/* A shape whose groups have count(DISTINCT) sets keeps them in a state block of its own, and ships them as records of values that no flush of the caller makes */
static inline void
sift_rec_table_init(SiftSaltedHT *ht, uint32 slots, const SiftRadixShape *shape)
{
	SIFT_INVARIANT(shape->ext_dist_off == SIFT_HT_NO_EXT || (!shape->inline_ext && shape->flush == NULL),
				   "a group table keeps its count(DISTINCT) sets in an inline state or flushes them as the caller's records");
	sift_ht_init_ex(ht, slots, shape->wide_key, shape->ext_stride, shape->ext_dist_off);
	ht->inline_ext = shape->inline_ext;
}

/* The table the records are merged into and the bytes of the distinct sets it holds: init it with the shape, then merge every record */
typedef struct SiftRecMerge
{
	const SiftRadixShape *shape;
	SiftSaltedHT *ht;
	uint64		dist_bytes;
	uint8	   *ext_copy;		/* the state block of the record in hand, in storage aligned for the states: a record is aligned to 8 bytes */
} SiftRecMerge;

#define sift_spill_arena_limit() ((uint64) sift_limit(max_wide_alloc_bytes, MaxAllocSize) / 2)

typedef struct SiftGroupSpill SiftGroupSpill;

/* An empty single-file partitioned spill for records of shape (shape lives as long as spill) */
extern SiftGroupSpill *sift_gspill_new(const SiftRadixShape *shape, uint64 buffer_budget);
/* Flush every group of ht into the partitioned single spill file; ht is unchanged */
extern void sift_gspill_put_ht(SiftGroupSpill *sp, const SiftSaltedHT *ht);

/* Bucket inspection for two-level combining cache */
extern uint32 sift_gspill_nparts(const SiftGroupSpill *sp);

/*
 * Pull iterator: merges each non-empty bucket into a table of its own, bounded by budget.
 * Returns NULL after the last bucket. Seals the spill on begin.
 */
typedef struct SiftGroupSpillIter SiftGroupSpillIter;
extern SiftGroupSpillIter *sift_gspill_iter_begin(SiftGroupSpill *sp, uint64 budget, bool consume);
extern const SiftSaltedHT *sift_gspill_iter_next(SiftGroupSpillIter *it);
extern void sift_gspill_iter_end(SiftGroupSpillIter *it);

extern void sift_gspill_free(SiftGroupSpill *sp);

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

static inline uint8 *
sift_tlht_ext(const SiftTwoLevelHT *tl, const SiftAggSlot64 *slot)
{
	if (!tl->two_level)
		return sift_ht_ext(&tl->single, slot);
	return sift_ht_ext(&tl->buckets[sift_tlht_bucket_of(slot->hash64)], slot);
}

extern void sift_tlht_init(SiftTwoLevelHT *tl, const SiftRadixShape *shape, uint32 min_slots);
extern void sift_tlht_convert(SiftTwoLevelHT *tl);
extern SiftAggSlot64 *sift_tlht_upsert(SiftTwoLevelHT *tl, uint64 hash, const SiftInlineKey16 *key, bool *found);
extern void sift_tlht_upsert_batch(SiftTwoLevelHT *tl, const uint64 *hashes, const SiftInlineKey16 *keys,
								   uint32 n, SiftAggSlot64 **slots);
/* Evict coldest buckets into sp until resident bytes <= target_bytes; returns buckets evicted */
extern uint32 sift_tlht_evict_coldest(SiftTwoLevelHT *tl, SiftGroupSpill *sp, uint64 target_bytes);
/* Flush any remaining resident buckets (if only_spilled: only those already having disk chunks) */
extern void sift_tlht_flush_to_spill(SiftTwoLevelHT *tl, SiftGroupSpill *sp, bool only_spilled);
extern uint64 sift_tlht_bytes(const SiftTwoLevelHT *tl);
extern void sift_tlht_destroy(SiftTwoLevelHT *tl);

#endif
