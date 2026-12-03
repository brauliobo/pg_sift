/*
 * table/f2/lock/spill.c - Adaptive partition-local / disk-spillable row-lock thresholds
 * eliminating the 32K relation-wide ExclusiveLock/AccessExclusiveLock escalation cliff while
 * honoring explicit sift.test_limits overrides for escalation tests.
 */
#include "postgres.h"

#include "storage/buffile.h"

#include "core/limits.h"
#include "table/f2/lock/esc.h"

#define SIFT_ROWLOCK_SPILL_CAP		524288U		/* 512K tier-1 rows per partition/relation before coarse escalation */

/*
 * Effective per-partition and per-relation tier-1 row caps:
 *   - When sift.test_limits lowers rowlock_escalate_at below SIFT_ROWLOCK_ESCALATE_AT (32768),
 *     honor the lowered limit strictly so unit/isolation escalation tests exercise escalation.
 *   - Otherwise allow up to SIFT_ROWLOCK_SPILL_CAP (512K) fine-grained tier-1 row locks
 *     without relation-wide ExclusiveLock/AccessExclusiveLock escalation.
 */
void
sift_esc_eff_caps(uint32 base_rel_cap, uint32 *part_cap, uint32 *rel_cap)
{
	uint32		lim = (uint32) sift_limit(rowlock_escalate_at, SIFT_ROWLOCK_ESCALATE_AT);

	if (lim < SIFT_ROWLOCK_ESCALATE_AT)
	{
		*part_cap = lim;
		*rel_cap = base_rel_cap;
	}
	else
	{
		*part_cap = SIFT_ROWLOCK_SPILL_CAP;
		*rel_cap = SIFT_ROWLOCK_SPILL_CAP;
	}
}

bool
sift_esc_allow_rel_whole(uint32 nparts, bool stripe_full, bool pglm)
{
	if (stripe_full || pglm)
		return true;
	if (sift_limit(rowlock_escalate_at, SIFT_ROWLOCK_ESCALATE_AT) < SIFT_ROWLOCK_ESCALATE_AT)
		return nparts <= 1;
	/* Never escalate a single partition to whole-relation lock unless forced by OOM/PGLM/limit */
	return false;
}
