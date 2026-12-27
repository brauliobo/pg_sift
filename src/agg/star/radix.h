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
} SiftStarRadix;

/* Stream NULL-key rows from rx->nulls BufFile in budget-sized batches into emit callback (zero ExecReScan) */
typedef void (*SiftStarUnmatchedFn) (void *ctx, int d, const SiftStarDim *batch);

#endif							/* SIFT_AGG_STAR_RADIX_H */
