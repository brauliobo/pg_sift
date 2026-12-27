#ifndef SIFT_AGG_HT_FFI_H
#define SIFT_AGG_HT_FFI_H

#include "agg/kern/kern.h"
#include "core/limits.h"
#include "agg/vec.h"

#if defined(__x86_64__)
#include <emmintrin.h>
#elif defined(__aarch64__) && defined(__ARM_NEON)
#include <arm_neon.h>
#endif

#define SIFT_HT_GROUP_WIDTH		16
#define SIFT_HT_NO_EXT			UINT32_MAX

/* The key of a group: up to 16 bytes at an 8 byte boundary of the slot (an int128, a uuid or a string view is copied in with memcpy: their 16 byte alignment would not fit the slot), or the reference to a wide key */
typedef struct SiftWideKey
{
	uint32		len;
	uint8		bytes[FLEXIBLE_ARRAY_MEMBER];
} SiftWideKey;

typedef union SiftInlineKey16
{
	uint64		u64[2];
	int64		i64[2];
	struct
	{
		union
		{
			SiftWideKey *ref;
			uint64		len;
		};
		uint64		key_nulls;	/* the null flags of up to 64 key columns */
	}			wide;
} SiftInlineKey16;

/* [0..7] hash, [8..23] key, [24..27] flags (key nulls: bits 0..15, aggregate non-nulls: bits 16..31), [28..31] ext_idx, [32..63] aggregates */
typedef struct __attribute__((aligned(64))) SiftAggSlot64
{
	uint64		hash64;
	SiftInlineKey16 key;
	uint32		flags;
	uint32		ext_idx;
	union
	{
		int64		i64[4];
		double		f64[4];
		SiftI128	i128[2];
		uint8		raw[32];
	}			agg;
} SiftAggSlot64;

_Static_assert(sizeof(SiftAggSlot64) == 64, "SiftAggSlot64 is one cache line");

typedef struct SiftSaltedHT
{
	uint8	   *ctrl;			/* capacity + SIFT_HT_GROUP_WIDTH bytes: the first group is mirrored at the end, so that a group load never wraps */
	SiftAggSlot64 *slots;
	uint32		capacity;		/* a power of 2 */
	uint32		mask;
	uint32		count;
	uint32		grow_at;
	uint32		lock_at;		/* not 0: the batch upserts (sift_ht_upsert_batch, sift_ht_upsert_wide_lazy) make no group once the table has this many, and return NULL for a key it has not */
	uint32		gen;			/* never 0; changes whenever the slots move or the groups go (growth, clear): what a pointer to a slot was taken at */
	MemoryContext cxt;			/* what the table allocates in, whatever context is current when it grows */
	bool		key_is_wide;
	bool		key_is_text;	/* the wide keys are strings that are equal when their bytes are: made by sift_ht_init_str */
	uint32		ext_stride;		/* 0: no extended state; else a multiple of 16 */
	uint32		ext_dist_off;	/* byte offset in a state block of a SiftDistSet pointer, or SIFT_HT_NO_EXT */
	uint32		ext_used;
	uint32		ext_cap;
	uint8	   *ext_slab;
	uint64		arena_used;
	uint64		arena_cap;
	struct SiftHtChunk *arena;
	bool		inline_ext;
} SiftSaltedHT;

/* The bit i of the result is set when ctrl[i] == b, i < 16: the scalar specification and the level compiled for */
extern uint32 sift_ht_match16_scalar(const uint8 *ctrl, uint8 b);
extern uint32 sift_ht_match16(const uint8 *ctrl, uint8 b);
extern void sift_ht_simd_init(void);
extern bool sift_ht_use_simd;
#if defined(__x86_64__)
extern bool sift_ht_use_avx2;
extern uint32 sift_ht_next_occupied_avx2(const SiftSaltedHT *ht, uint32 pos);
#endif

/*
 * The same compare for the probe loops, as the mask the instruction gives with no further step: SSE2 a bit a lane (PMOVMSKB), NEON four bits a lane (a
 * compare and one narrowing shift: no table of bit weights, no chain of pairwise adds). SIFT_HT_MASK_NEXT is the index of the first matching lane,
 * SIFT_HT_MASK_CLEAR drops it; a mask is empty when it is 0. Respects sift.simd = 'scalar' via sift_ht_use_simd bound by sift_cpu_register().
 */
#if defined(__x86_64__)
typedef uint32 SiftHtMask;

static inline SiftHtMask
sift_ht_match16_fast(const uint8 *ctrl, uint8 b)
{
	if (__builtin_expect(sift_ht_use_simd, 1))
		return (uint32) _mm_movemask_epi8(_mm_cmpeq_epi8(_mm_loadu_si128((const __m128i *) ctrl), _mm_set1_epi8((char) b)));
	return sift_ht_match16_scalar(ctrl, b);
}

#define SIFT_HT_MASK_NEXT(m)	((uint32) __builtin_ctz(m))
#define SIFT_HT_MASK_CLEAR(m)	((m) &= (m) - 1)
#elif defined(__aarch64__) && defined(__ARM_NEON)
typedef uint64 SiftHtMask;

static inline SiftHtMask
sift_ht_match16_fast(const uint8 *ctrl, uint8 b)
{
	if (__builtin_expect(sift_ht_use_simd, 1))
	{
		const uint8x16_t eq = vceqq_u8(vld1q_u8(ctrl), vdupq_n_u8(b));

		return vget_lane_u64(vreinterpret_u64_u8(vshrn_n_u16(vreinterpretq_u16_u8(eq), 4)), 0);
	}
	{
		uint64		m = 0;

		for (int i = 0; i < SIFT_HT_GROUP_WIDTH; i++)
			if (ctrl[i] == b)
				m |= UINT64CONST(0xF) << (4 * i);
		return m;
	}
}

#define SIFT_HT_MASK_NEXT(m)	((uint32) (__builtin_ctzll(m) >> 2))
#define SIFT_HT_MASK_CLEAR(m)	((m) &= ~(UINT64CONST(0xF) << __builtin_ctzll(m)))
#else
typedef uint32 SiftHtMask;

static inline SiftHtMask
sift_ht_match16_fast(const uint8 *ctrl, uint8 b)
{
	return sift_ht_match16_scalar(ctrl, b);
}

#define SIFT_HT_MASK_NEXT(m)	((uint32) __builtin_ctz(m))
#define SIFT_HT_MASK_CLEAR(m)	((m) &= (m) - 1)
#endif

/* An empty table of at least min_slots slots (and min_slots * 7 / 8 groups) in the current memory context */
extern void sift_ht_init(SiftSaltedHT *ht, uint32 min_slots);
/* The same, with wide keys and/or a state block of ext_stride bytes (rounded up to 16) per group, a SiftDistSet pointer at ext_dist_off of it or SIFT_HT_NO_EXT */
extern void sift_ht_init_ex(SiftSaltedHT *ht, uint32 min_slots, bool wide_key, uint32 ext_stride, uint32 ext_dist_off);
extern bool sift_text_bytes_equal(Oid collid);
extern void sift_ht_destroy(SiftSaltedHT *ht);
/* The bytes the table holds: its slots, its state blocks and its arena (not the distinct sets of its groups) */
static inline uint64
sift_ht_bytes(const SiftSaltedHT *ht)
{
	return (uint64) ht->capacity * (sizeof(SiftAggSlot64) + 1) + (uint64) ht->ext_cap * ht->ext_stride + ht->arena_cap;
}
/* A cleared table brought down to min_slots slots, with no state blocks and no key arena: the memory a spill gives back */
extern void sift_ht_shrink_to(SiftSaltedHT *ht, uint32 min_slots);
/* Room for n more groups without growing: the slots a batch of upserts returns stay valid */
extern void sift_ht_reserve(SiftSaltedHT *ht, uint32 n);
/* Room for n groups in the slots at once, so that a scan that meets about n groups does not rehash slots early; ext_slab grows lazily on demand */
extern void sift_ht_presize(SiftSaltedHT *ht, uint32 n);
/* The slot of the key (found = true), or a new one with the hash and key set, flags 0, ext_idx SIFT_HT_NO_EXT (a zeroed state block if the table has them) and the aggregates zero; grows when full. Inline-key tables only */
extern SiftAggSlot64 *sift_ht_upsert(SiftSaltedHT *ht, uint64 hash, const SiftInlineKey16 *key, bool *found);
/* The slot of the key, NULL when the table has no such group; never changes the table */
extern SiftAggSlot64 *sift_ht_find(const SiftSaltedHT *ht, uint64 hash, const SiftInlineKey16 *key);

/* The hash of len bytes (a wide key); the same bytes give the same hash at every level and on every host */
extern uint64 sift_hash_bytes(const void *p, uint32 len);

/* The bytes of a string view: its 12 inline bytes (prefix and tail, zero padded), or the string it points to */
static inline const uint8 *
sift_strview_bytes(const SiftStrView *v)
{
	return v->len <= 12 ? (const uint8 *) v + offsetof(SiftStrView, prefix) : (const uint8 *) v->u.ptr;
}

/*
 * The staged prefetch of a probe loop: the control group of the hash SIFT_HT_PREFETCH rows ahead, the first slot its salt matches, or else the first empty one (that slot, not the first of the group, is where the key is or goes)
 * SIFT_HT_PREFETCH_SLOT rows ahead, and, for a wide table, the bytes of the key of that slot SIFT_HT_PREFETCH_KEY ahead: each stage reads what the one before it brought in.
 */

/* The index of the first occupied slot at or after pos (capacity when there is none): 16 (SSE2/NEON) or 32 (AVX2) control bytes at a time, whose top bits are the occupied ones. ctrl has 16 bytes after the capacity */
static inline uint32
sift_ht_next_occupied(const SiftSaltedHT *ht, uint32 pos)
{
#if defined(__x86_64__)
	if (__builtin_expect(sift_ht_use_simd, 1))
	{
		if (pos < ht->capacity)
		{
			const uint32 m = (uint32) _mm_movemask_epi8(_mm_loadu_si128((const __m128i *) (ht->ctrl + pos)));

			if (m != 0)
				return Min(pos + (uint32) __builtin_ctz(m), ht->capacity);
			pos += 16;
			if (__builtin_expect(sift_ht_use_avx2, 1))
				return sift_ht_next_occupied_avx2(ht, pos);
			while (pos < ht->capacity)
			{
				const uint32 m2 = (uint32) _mm_movemask_epi8(_mm_loadu_si128((const __m128i *) (ht->ctrl + pos)));

				if (m2 != 0)
					return Min(pos + (uint32) __builtin_ctz(m2), ht->capacity);
				pos += 16;
			}
		}
		return ht->capacity;
	}
#elif defined(__aarch64__) && defined(__ARM_NEON)
	if (__builtin_expect(sift_ht_use_simd, 1))
	{
		while (pos < ht->capacity)
		{
			const uint8x16_t occ = vcltzq_s8(vreinterpretq_s8_u8(vld1q_u8(ht->ctrl + pos)));
			const uint64 m = vget_lane_u64(vreinterpret_u64_u8(vshrn_n_u16(vreinterpretq_u16_u8(occ), 4)), 0);

			if (m != 0)
				return Min(pos + (uint32) (__builtin_ctzll(m) >> 2), ht->capacity);
			pos += 16;
		}
		return ht->capacity;
	}
#endif
	while (pos < ht->capacity)
	{
		uint64		w;

		memcpy(&w, ht->ctrl + pos, sizeof(w));
		w &= UINT64CONST(0x8080808080808080);
		if (w != 0)
			return Min(pos + ((uint32) __builtin_ctzll(w) >> 3), ht->capacity);
		pos += 8;
	}
	return ht->capacity;
}

#define SIFT_HT_FOREACH(ht, s) \
	for (uint32 i_ = sift_ht_next_occupied(ht, 0); i_ < (ht)->capacity; i_ = sift_ht_next_occupied(ht, i_ + 1)) \
		if ((s) = &(ht)->slots[i_], true)

/* The state block of group number idx (the ext_idx of its slot) of a table made with one */
static inline uint8 *
sift_ht_ext_idx(const SiftSaltedHT *ht, uint32 idx)
{
	return ht->ext_slab + (size_t) idx * ht->ext_stride;
}

/* The state block of a slot of a table made with one */
static inline uint8 *
sift_ht_ext(const SiftSaltedHT *ht, const SiftAggSlot64 *s)
{
	return ht->inline_ext ? (uint8 *) s->agg.raw : sift_ht_ext_idx(ht, s->ext_idx);
}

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

static inline void
sift_i128_add(SiftI128 *a, SiftI128 b)
{
	const uint64 lo = a->lo + b.lo;

	a->hi = (int64) ((uint64) a->hi + (uint64) b.hi + (lo < a->lo));
	a->lo = lo;
}

static inline SiftI128
sift_i128_of_i64(int64 v)
{
	SiftI128	r = {(uint64) v, v < 0 ? -1 : 0};

	return r;
}

#endif	/* SIFT_AGG_HT_FFI_H */
