/*
 * agg/ht/spill.h - the groups of a table (agg/ht/ht.h) that outgrew its memory, on disk:
 * 256-bucket partitioned spill stored in a SINGLE temporary BufFile per spill level
 * (ClickHouse TemporaryDataOnDisk pattern), eliminating per-partition file descriptor explosion
 * while preserving fine-grained bucket-by-bucket merge and re-spill.
 *
 * Records (agg/ht/rec.h) are routed by the top 8 bits of the hash (SIFT_HASH_RADIX(hash, 8))
 * at depth 0, matching SiftTwoLevelHT buckets 0..255. Skewed partitions that still exceed
 * budget re-partition deeper or fall back to SiftBlockSort (agg/order/bsort.h), never PG Tuplesort.
 */
#ifndef SIFT_AGG_GROUP_SPILL_H
#define SIFT_AGG_GROUP_SPILL_H

#include "agg/ht/rec.h"
#include "core/limits.h"

#define SIFT_SPILL_PARTS		256
#define SIFT_SPILL_LOCAL_CAP	4096	/* minimum slots of the active combining cache table */
#define SIFT_SPILL_STAGE_BYTES	(8 * 1024)	/* max per-bucket staging buffer before chunk write */
#define SIFT_SPILL_MAX_DEPTH	8
#define sift_spill_arena_limit() ((uint64) sift_limit(max_wide_alloc_bytes, MaxAllocSize) / 2)
#define SIFT_SPILL_SOFT_PERCENT	80		/* of its memory a table spills cold buckets */

typedef struct SiftGroupSpill SiftGroupSpill;

/* An empty single-file partitioned spill for records of shape (shape lives as long as spill) */
extern uint64 sift_gspill_buffer_bytes(uint64 budget);
extern SiftGroupSpill *sift_gspill_new(const SiftRadixShape *shape, uint64 buffer_budget);
/* Flush every group of ht into the partitioned single spill file; ht is unchanged */
extern void sift_gspill_put_ht(SiftGroupSpill *sp, const SiftSaltedHT *ht);
/* Flush a single pre-partitioned bucket table (bucket 0..255) into sp */
extern void sift_gspill_put_bucket_ht(SiftGroupSpill *sp, uint32 bucket, const SiftSaltedHT *ht);
/* Put one pre-encoded record directly into sp (routed by hash) */
extern void sift_gspill_put_rec(SiftGroupSpill *sp, uint64 hash, const uint8 *rec, uint32 len);
extern void sift_gspill_flush(SiftGroupSpill *sp);

/* Bucket inspection for two-level combining cache */
extern uint32 sift_gspill_nparts(const SiftGroupSpill *sp);
extern bool sift_gspill_has_bucket(const SiftGroupSpill *sp, uint32 bucket);

/*
 * Pull iterator: merges each non-empty bucket into a table of its own, bounded by budget.
 * Returns NULL after the last bucket. Seals the spill on begin.
 */
typedef struct SiftGroupSpillIter SiftGroupSpillIter;
extern SiftGroupSpillIter *sift_gspill_iter_begin(SiftGroupSpill *sp, uint64 budget, bool consume);
extern const SiftSaltedHT *sift_gspill_iter_next(SiftGroupSpillIter *it);
extern void sift_gspill_iter_end(SiftGroupSpillIter *it);

/* Diagnostics for EXPLAIN */
extern uint64 sift_gspill_bytes(const SiftGroupSpill *sp);
extern uint32 sift_gspill_puts(const SiftGroupSpill *sp);
extern void sift_gspill_free(SiftGroupSpill *sp);

#endif							/* SIFT_AGG_GROUP_SPILL_H */
