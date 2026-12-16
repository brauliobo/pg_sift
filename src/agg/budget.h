/*
 * agg/budget.h - shared work_mem, hash memory and u64set capacity helpers.
 */
#ifndef SIFT_AGG_BUDGET_H
#define SIFT_AGG_BUDGET_H

#include "postgres.h"

#include "executor/nodeHash.h"
#include "miscadmin.h"

#include "core/u64set.h"

static inline uint64
sift_work_budget(void)
{
	return (uint64) Max(work_mem, 1) * 1024;
}

static inline uint64
sift_hash_budget(void)
{
	return (uint64) get_hash_memory_limit();
}

static inline uint64
sift_u64set_cap_from_work_mem(int share, uint64 min_keys)
{
	const uint64 bytes = sift_work_budget() / (uint64) Max(share, 1);

	return Min(Max(bytes / (2 * sizeof(uint64)), min_keys), SIFT_U64SET_MAX_KEYS);
}

/* Unified execution memory budget shared across groups, dims, DISTINCT, decode, expr caches, and spill workspaces. */
typedef enum SiftAggMemComp
{
	SIFT_AMEM_GROUP = 0,
	SIFT_AMEM_DIST,
	SIFT_AMEM_DIM,
	SIFT_AMEM_DECODE,
	SIFT_AMEM_EXPR,
	SIFT_AMEM_SPILL,
	SIFT_AMEM_COUNT
} SiftAggMemComp;

typedef struct SiftAggBudget
{
	uint64		total;
	uint64		reserved;
	uint64		peak_total;
	uint64		comp_cur[SIFT_AMEM_COUNT];
	uint64		comp_peak[SIFT_AMEM_COUNT];
} SiftAggBudget;

static inline void
sift_agg_budget_init(SiftAggBudget *b, uint64 total)
{
	memset(b, 0, sizeof(*b));
	b->total = total;
}

static inline uint64
sift_agg_budget_room(const SiftAggBudget *b, uint64 self_bytes)
{
	uint64		other;

	if (b == NULL || b->total == UINT64_MAX)
		return UINT64_MAX;
	other = b->reserved > self_bytes ? b->reserved - self_bytes : 0;
	return b->total > other ? b->total - other : 0;
}

static inline void
sift_agg_budget_note(SiftAggBudget *b, SiftAggMemComp c)
{
	if (b->comp_cur[c] > b->comp_peak[c])
		b->comp_peak[c] = b->comp_cur[c];
	if (b->reserved > b->peak_total)
		b->peak_total = b->reserved;
}

static inline bool
sift_agg_budget_try_reserve(SiftAggBudget *b, SiftAggMemComp c, uint64 bytes)
{
	if (b == NULL || bytes == 0)
		return true;
	if (b->total != UINT64_MAX && (bytes > b->total || b->reserved > b->total - bytes))
		return false;
	b->comp_cur[c] += bytes;
	b->reserved += bytes;
	sift_agg_budget_note(b, c);
	return true;
}

static inline void
sift_agg_budget_reserve_force(SiftAggBudget *b, SiftAggMemComp c, uint64 bytes)
{
	if (b == NULL || bytes == 0)
		return;
	b->comp_cur[c] += bytes;
	b->reserved += bytes;
	sift_agg_budget_note(b, c);
}

static inline void
sift_agg_budget_release(SiftAggBudget *b, SiftAggMemComp c, uint64 bytes)
{
	uint64		drop;

	if (b == NULL || bytes == 0)
		return;
	drop = Min(bytes, b->comp_cur[c]);
	b->comp_cur[c] -= drop;
	b->reserved = b->reserved > drop ? b->reserved - drop : 0;
}

static inline void
sift_agg_budget_update(SiftAggBudget *b, SiftAggMemComp c, uint64 *tracked, uint64 new_bytes)
{
	const uint64 old = *tracked;

	*tracked = new_bytes;
	if (b == NULL || new_bytes == old)
		return;
	if (new_bytes > old)
		sift_agg_budget_reserve_force(b, c, new_bytes - old);
	else
		sift_agg_budget_release(b, c, old - new_bytes);
}

#endif							/* SIFT_AGG_BUDGET_H */
