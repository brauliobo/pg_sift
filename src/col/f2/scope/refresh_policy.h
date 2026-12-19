#ifndef SIFT_F2_SCOPE_REFRESH_POLICY_H
#define SIFT_F2_SCOPE_REFRESH_POLICY_H

#include "core/host.h"
#include "col/f2/cube/overlay.h"

#define SIFT_SCOPE_DUE_MAX_ROWS		2000000U

typedef enum SiftScopeDue
{
	SIFT_SCOPE_FRESH,
	SIFT_SCOPE_DUE,
	SIFT_SCOPE_URGENT
} SiftScopeDue;

static inline SiftScopeDue
sift_scope_refresh_tier(uint32 retired, uint32 bridged, uint32 pair_edits,
						uint64 added, uint64 kept, uint64 overlay_rows)
{
	if (retired > bridged || pair_edits > SIFT_SCOPE_OVERLAY_MAX_PAIR_EDITS ||
		(added > 0 && added >= (overlay_rows * 4 + 4) / 5))
		return SIFT_SCOPE_URGENT;
	if (pair_edits >= SIFT_SCOPE_DUE_PAIR_EDITS || retired > 1 ||
		(added > 0 && added >= Min(SIFT_SCOPE_DUE_MAX_ROWS, (kept + added + 49) / 50)))
		return SIFT_SCOPE_DUE;
	return SIFT_SCOPE_FRESH;
}

static inline bool
sift_scope_rebuild_cost(uint64 dirty_granules, uint64 live_granules, uint32 dirty_chunks, uint32 chunks)
{
	return chunks > 0 && 4 * dirty_granules > 3 * live_granules && 4 * dirty_chunks >= 3 * chunks;
}

typedef struct SiftScopeReconcileCost
{
	uint64		changed_members;
	uint64		total_members;
	uint64		ckpt_pairs;
	uint64		live_pairs;
	uint64		live_rows;
	uint64		steps;
	uint64		rebuild_steps;
	bool		resume_diff;
} SiftScopeReconcileCost;

/*
 * Choose between multi-step ranged reconcile and a full rebuild by computed cost.
 *
 * Every term is in record units (fact rows and pair entries), weighted by the
 * maintenance-step reader fallback window (steps vs rebuild_steps):
 * - Full rebuild: scans live_rows once and builds + writes live_pairs once.
 * - Ranged reconcile over steps > 1: refolds the changed_members share of
 *   live_rows, writes the checkpoint on each step, and on the remaining
 *   (steps - 1) steps rebuilds the live pair map and re-diffs the checkpoint
 *   (averaging half the checkpoint when resuming past the reconciled range,
 *   else the full checkpoint).
 */
static inline bool
sift_scope_reconcile_should_rebuild(const SiftScopeReconcileCost *c)
{
	const uint64 steps = Max(c->steps, (uint64) 1);
	const uint64 rebuild_steps = Max(c->rebuild_steps, (uint64) 1);
	const uint64 total_members = Max(c->total_members, Max(c->changed_members, (uint64) 1));
	const uint64 rem = steps - 1;
	unsigned __int128 reconcile_fact;
	unsigned __int128 diff_pairs;
	unsigned __int128 scan_cost;
	unsigned __int128 rediff_cost;
	unsigned __int128 ckpt_write_cost;
	unsigned __int128 reconcile_work;
	unsigned __int128 rebuild_work;

	if (steps <= 1)
		return false;
	reconcile_fact = ((unsigned __int128) c->live_rows * c->changed_members + total_members - 1) / total_members;
	diff_pairs = (unsigned __int128) c->ckpt_pairs + c->live_pairs;
	scan_cost = c->resume_diff ? (rem * diff_pairs + 1) / 2 : rem * diff_pairs;
	rediff_cost = (unsigned __int128) rem * c->live_pairs + scan_cost;
	ckpt_write_cost = (unsigned __int128) rem * ((diff_pairs + 1) / 2) + c->live_pairs;
	reconcile_work = reconcile_fact + rediff_cost + ckpt_write_cost;
	rebuild_work = (unsigned __int128) c->live_rows + (unsigned __int128) 2 * c->live_pairs;
	return reconcile_work * steps > rebuild_work * rebuild_steps;
}

#endif
