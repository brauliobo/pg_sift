/*
 * col/f2/scope/budget.h - refresh-wide memory budget and multi-quantum part
 * slicing for sift_scope builds and incremental refreshes.
 */
#ifndef SIFT_F2_SCOPE_BUDGET_H
#define SIFT_F2_SCOPE_BUDGET_H

#include "col/f2/scope/build_int.h"

typedef struct SiftScopeRefreshBudget
{
	MemoryContext root_cx;
	uint64		total_budget;
	uint64		resident_bytes;
	uint64		remaining_bytes;
	uint64		pool_limit;
	SiftScopePoolBudget pool_budget;
} SiftScopeRefreshBudget;

extern void sift_f2s_refresh_budget_prepare(SiftScopeRefreshBudget *rb, MemoryContext root_cx,
											uint64 total_budget);
extern void sift_f2s_refresh_budget_bind(SiftScopeRefreshBudget *rb, SiftScopeBuildSpec *spec);
extern void sift_f2s_refresh_budget_init(SiftScopeRefreshBudget *rb, MemoryContext root_cx,
										 uint64 total_budget, SiftScopeBuildSpec *spec);
extern uint32 sift_f2s_refresh_member_cap(const SiftScopeRefreshBudget *rb);
extern uint64 sift_f2s_refresh_pair_cap(const SiftScopeRefreshBudget *rb);
extern void sift_f2s_refresh_budget_attach(SiftScopeRefreshBudget *rb, ScopeObjectOutput *obj);
extern bool sift_f2s_refresh_cap_diff(SiftF2PartDiff *diff, uint64 cap);
extern bool sift_f2s_refresh_hold_after(SiftF2PartDiff *diff, uint64 frontier);
extern SiftScopeInput *sift_f2s_input_slice_budget(Relation rel, const SiftScopeInput *full,
												   const SiftManifestRead *mr, uint64 cap,
												   bool *partial_out, uint32 *total_out);

#endif							/* SIFT_F2_SCOPE_BUDGET_H */
