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

/* Per-scan async prefetch pipeline attached to an open SiftTierRemote; returns NULL when backend has no async ops or remote already has an active pipeline. */
extern SiftTierPrefetch *sift_tier_pf_open(const SiftTierVia *via, SiftTierRemote *r);
extern void sift_tier_pf_close(SiftTierPrefetch *pf);

/* Enqueue desired stream ranges for lookahead and dispatch up to MAX_CONCURRENT / MAX_OUTSTANDING onto the persistent multi handle. */
extern void sift_tier_pf_enqueue(SiftTierPrefetch *pf, const SiftTierRawRange *raw, int nraw);

/* Advance cursor_off (freeing consumed buffers strictly behind it), reap any ready completions individually, and refill the multi handle. */
extern void sift_tier_pf_advance(SiftTierPrefetch *pf, uint64 cursor_off);

/* TableAM sequential-scan helper: opens/refills a 32-granule survivor-driven remote prefetch window and registers abort cleanup on owner_cx. */
struct SiftF2PartPin;

#endif							/* SIFT_F2_TIER_PREFETCH_H */
