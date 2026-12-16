/*
 * agg/distinct/fused_spill.h - partitioned incremental spill for fused COUNT(DISTINCT) arms:
 * stores (group_prefix, val, mask) once per distinct pair and merges masks with bitwise OR,
 * avoiding N-arm record expansion and double-table peaks.
 */
#ifndef SIFT_AGG_DISTINCT_FUSED_SPILL_H
#define SIFT_AGG_DISTINCT_FUSED_SPILL_H

#include "postgres.h"

#include "agg/budget.h"
#include "agg/distinct/distinct.h"

typedef struct SiftFusedSpill SiftFusedSpill;

typedef void (*SiftFusedSpillEmit) (void *arg, const uint8 *prefix, uint32 plen, uint64 mask);

extern SiftFusedSpill *sift_fused_spill_create(MemoryContext cx, uint64 budget,
											   SiftAggBudget *exec_budget,
											   SiftDistinctGroupHash group_hash,
											   SiftDistinctKeyEqual equal,
											   void *equal_arg);
/*
 * Put one (group_prefix, val, mask) record.
 * gkey: NULL/0 for ungrouped; otherwise [plen: uint32][prefix: plen bytes] (same layout as SiftDistinct).
 */
extern void sift_fused_spill_put(SiftFusedSpill *fs, const uint8 *gkey, uint32 gkey_len, uint64 val, uint64 mask);
/* Merge all partitions, OR-ing masks per (group, val), and call emit once per distinct (group, val). */
extern void sift_fused_spill_finish(SiftFusedSpill *fs, uint64 budget, SiftFusedSpillEmit emit, void *arg);
extern uint64 sift_fused_spill_mem_bytes(const SiftFusedSpill *fs);
extern void sift_fused_spill_stats(const SiftFusedSpill *fs, uint64 *records, uint64 *bytes, uint64 *passes, uint64 *peak_bytes);
extern void sift_fused_spill_free(SiftFusedSpill *fs);

#endif							/* SIFT_AGG_DISTINCT_FUSED_SPILL_H */
