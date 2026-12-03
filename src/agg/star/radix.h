/*
 * agg/star/radix.h - Single-pass radix-partitioned external dimension store for star joins.
 *
 * Replaces multi-pass ExecReScan (log2(P)+P child rescans + NULL-key rescans) in agg/star/run.c:
 * every dimension PlanState is scanned strictly ONCE. If a dimension overflows its work_mem
 * budget, already-buffered rows plus all remaining rows from the single open scan are routed
 * into SiftSpillSet radix partitions (and NULL-key rows of preserved RIGHT/FULL dimensions into
 * a dedicated 1-partition spill set). Subsequent passes and chunks read solely from local
 * BufFile partitions with zero ExecReScan calls.
 */
#ifndef SIFT_AGG_STAR_RADIX_H
#define SIFT_AGG_STAR_RADIX_H

#include "core/host.h"

#include "agg/bytes.h"
#include "agg/spill.h"
#include "agg/star/star.h"

typedef struct SiftStarRadix
{
	MemoryContext cx;
	SiftSpillSet *parts;		/* radix-partitioned non-NULL-key rows (nparts partitions) */
	SiftSpillSet *nulls;		/* 1-partition spill set for NULL-key rows of preserved dims */
	uint32		nparts;
	uint32		nnull;
	uint64		nrows;
	uint64		bytes;
	uint8	   *scan_buf;
	uint32		scan_cap;
	SiftBytes	rec;
	bool		has_pending;
	SiftStarRow pend_row;
	MemoryContext pend_cx;
	/* Accumulated matched bitsets across odometer cycles for multi-dim spill with preserved dims */
	struct SiftStarMatchedSlot *matched_slots;	/* [matched_n / matched_cap] */
	uint32		matched_n;
	uint32		matched_cap;
} SiftStarRadix;

extern SiftStarRadix *sift_star_radix_new(MemoryContext cx);
extern void sift_star_radix_free(SiftStarRadix *rx);

/* Open the radix partition set (nparts >= 1) and drain all rows already in dim into it */
extern void sift_star_radix_spill_dim(SiftStarRadix *rx, const SiftStarDim *dim, uint32 nparts);

/* Serialize one SiftStarRow into the radix partition set (is_null=false) or null-key spill set (is_null=true) */
extern void sift_star_radix_put(SiftStarRadix *rx, const SiftStarShape *sh, const SiftStarRow *row, bool is_null);

/* Read next row from a spill partition (parts or nulls); string pointers valid until next call */
extern bool sift_star_radix_get(SiftStarRadix *rx, SiftSpillSet *set, uint32 part, const SiftStarShape *sh, SiftStarRow *row);

/* Load a full partition, distinct-keys pass, or one streamed chunk from rx->parts[part] into dim */
extern bool sift_star_radix_load(SiftStarRadix *rx, uint32 part, const SiftStarShape *sh, SiftStarDim *dim,
								 bool chunked, bool rewind, bool in_keys, bool *chunk_more);
/* Load partition part, repartitioning rx from local BufFiles (zero ExecReScan) on pass 0 when needed */
extern bool sift_star_radix_fit(SiftStarRadix *rx, uint32 part, const SiftStarShape *sh, SiftStarDim *dim,
								uint32 max_parts, bool can_repart, uint32 *nparts_io, bool *chunk_more);

/* Accumulate dim->matched bits for (part, chunk) across odometer cycles and merge back on final pass */
extern void sift_star_radix_accum_matched(SiftStarRadix *rx, uint32 part, uint32 chunk, const SiftStarDim *dim);
extern void sift_star_radix_merge_matched(SiftStarRadix *rx, uint32 part, uint32 chunk, SiftStarDim *dim);

/* Stream NULL-key rows from rx->nulls BufFile in budget-sized batches into emit callback (zero ExecReScan) */
typedef void (*SiftStarUnmatchedFn) (void *ctx, int d, const SiftStarDim *batch);
extern void sift_star_radix_stream_nulls(SiftStarRadix *rx, const SiftStarShape *sh, int d, SiftStarUnmatchedFn emit, void *ctx);

#endif							/* SIFT_AGG_STAR_RADIX_H */
