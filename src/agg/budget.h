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

static inline void
sift_hash_budget_check(Size bytes, const char *what, const char *hint)
{
	const uint64 budget = sift_hash_budget();

	if ((uint64) bytes > budget)
		ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED),
						errmsg("%s needs %zu kB, more than hash memory (%zu kB)",
							   what, (size_t) ((bytes + 1023) / 1024), (size_t) (budget / 1024)),
						errhint("Raise work_mem or hash_mem_multiplier%s%s.", hint ? ", or " : "", hint ? hint : "")));
}

static inline uint64
sift_u64set_cap_from_work_mem(int share, uint64 min_keys)
{
	const uint64 bytes = sift_work_budget() / (uint64) Max(share, 1);

	return Min(Max(bytes / (2 * sizeof(uint64)), min_keys), SIFT_U64SET_MAX_KEYS);
}

#endif							/* SIFT_AGG_BUDGET_H */
