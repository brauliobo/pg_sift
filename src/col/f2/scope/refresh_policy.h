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

#endif
