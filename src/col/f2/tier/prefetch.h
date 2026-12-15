/*
 * col/f2/tier/prefetch.h - survivor-driven async multi-range prefetch pipeline for remote tiered parts.
 * Plans coalesced byte-range GETs obeying bounded gap, overfetch, single-GET, and outstanding limits,
 * dispatches them over the backend's persistent CURLM multi handle, verifies and publishes completions
 * individually, and cancels unused speculative transfers on LIMIT, rescan, or error.
 */
#ifndef SIFT_F2_TIER_PREFETCH_H
#define SIFT_F2_TIER_PREFETCH_H

#include "col/f2/tier/tier.h"

#define SIFT_TIER_PF_WINDOW_GRANULES	32
#define SIFT_TIER_PF_MAX_CONCURRENT		8
#define SIFT_TIER_PF_MAX_GET_BYTES		(UINT64CONST(2) << 20)
#define SIFT_TIER_PF_MAX_OUTSTANDING	(UINT64CONST(16) << 20)
#define SIFT_TIER_PF_MAX_GAP_BYTES		(UINT64CONST(64) << 10)
#define SIFT_TIER_PF_OVERFETCH_DEN		8	/* gap_bytes / useful_bytes <= 1/8 (12.5%) */

typedef struct SiftTierRawRange
{
	uint64		off;
	uint64		len;
} SiftTierRawRange;

typedef struct SiftTierPlanRange
{
	uint64		off;
	uint64		len;
	uint64		useful_bytes;
	uint64		gap_bytes;
} SiftTierPlanRange;

/* Pure byte-range coalescer: sorts/deduplicates desired ranges and merges within gap, overfetch, and max-GET bounds. Caller pfree()s *out. */
extern int	sift_tier_plan_ranges(const SiftTierRawRange *in, int nin, SiftTierPlanRange **out);

/* Per-scan async prefetch pipeline attached to an open SiftTierRemote; returns NULL when backend has no async ops or remote already has an active pipeline. */
extern SiftTierPrefetch *sift_tier_pf_open(const SiftTierVia *via, SiftTierRemote *r);
extern void sift_tier_pf_close(SiftTierPrefetch *pf);

/* Enqueue desired stream ranges for lookahead and dispatch up to MAX_CONCURRENT / MAX_OUTSTANDING onto the persistent multi handle. */
extern void sift_tier_pf_enqueue(SiftTierPrefetch *pf, const SiftTierRawRange *raw, int nraw);

/* Advance cursor_off (freeing consumed buffers strictly behind it), reap any ready completions individually, and refill the multi handle. */
extern void sift_tier_pf_advance(SiftTierPrefetch *pf, uint64 cursor_off);

/* Serve [off, off + len) from individually published verified buffers (waiting only for covering in-flight GETs); *handled is false when not covered by the pipeline. */
extern SiftTierStatus sift_tier_pf_read(SiftTierPrefetch *pf, uint64 off, uint64 len, void *dst, bool *handled, SiftTierErr *err);

/* TableAM sequential-scan helper: opens/refills a 32-granule survivor-driven remote prefetch window and registers abort cleanup on owner_cx. */
struct SiftF2PartPin;
extern void sift_tier_pf_table_step(Relation rel, struct SiftF2PartPin *pin, uint32 g, MemoryContext owner_cx,
									SiftTierPrefetch **pf_slot, uint32 *next_g, bool *cb_armed,
									bool (*wanted) (void *arg, uint32 g), void *wanted_arg);

#endif							/* SIFT_F2_TIER_PREFETCH_H */
