#include "postgres.h"

#include "col/f2/compact/compact.h"
#include "core/limits.h"

static bool
part_is_cold(const SiftPartDesc *p)
{
	return (p->flags & SIFT_PART_FLAG_TIME_COLD) != 0;
}

static bool
cut_epochs(const SiftCompactCut *cut)
{
	return cut != NULL && cut->epoch_kind != SIFT_EPOCH_NONE;
}

uint32
sift_compact_l1_threshold(void)
{
	return Min(sift_limit(compact_fanout, SIFT_COMPACT_FANOUT), sift_limit(compact_l1_max, SIFT_COMPACT_L1_MAX));
}

bool
sift_compact_l1_due(uint32 count)
{
	return count >= sift_compact_l1_threshold();
}

static bool
plannable(const SiftPartDesc *p, int level, bool cold)
{
	return p->level == level && !(p->ext_flags & SIFT_PART_EXT_REMOTE) && part_is_cold(p) == cold;
}

bool
sift_compact_dead_l0(const SiftPartDesc *part, double scale)
{
	return plannable(part, 0, part_is_cold(part)) && sift_compact_dead_due(part->ndead, part->nrows, scale);
}

bool
sift_compact_group_l0(const SiftPartDesc *parts, int nparts, const SiftCompactGroup *group, bool dead_only, double scale)
{
	if (group->join)
		return false;
	for (int i = 0; i < group->n; i++)
		for (int j = 0; j < nparts; j++)
			if (parts[j].part_gen == group->gens[i] && (parts[j].level != 0 || (dead_only && !sift_compact_dead_l0(&parts[j], scale))))
				return false;
	return true;
}

bool
sift_compact_drains_l0(const SiftPartDesc *parts, int nparts, const SiftCompactGroup *group, int l0_count, bool keep_dead, double scale)
{
	const bool	dead_only = l0_count < SIFT_COMPACT_L0_FANOUT;

	return !(dead_only && (l0_count != 1 || keep_dead)) && sift_compact_group_l0(parts, nparts, group, dead_only, scale);
}

bool
sift_compact_l0_due(int count, uint64 bytes, uint64 settled, bool crowded, int threshold)
{
	if (threshold > 0 && count >= threshold)
		return true;
	return count >= sift_limit(compact_l0_max, SIFT_COMPACT_L0_MAX) || bytes >= SIFT_COMPACT_L0_BYTES ||
		(threshold <= 0 && count >= sift_limit(compact_l0_fanout, SIFT_COMPACT_L0_FANOUT) && bytes * SIFT_COMPACT_L0_SHARE >= settled) ||
		(crowded && count >= 2);
}

/* A LIGHT plan starts groups only at L0 or L1. The directory bounds each bucket from above, and an L0 pair may be in a crowded index. */
bool
sift_compact_light_maybe(const SiftPartitionEntry *e, const SiftCompactCut *cut, bool keep_dead)
{
	const bool summarized = sift_partentry_has_l1_count(e);
	const uint32 l1 = summarized ? sift_partentry_l1_count(e) : e->nparts - e->l0_count;
	const uint32 small = summarized ? sift_partentry_small_l1_count(e) : l1;

	if (e->l0_count == 0 && l1 == 0)
		return false;
	return (e->l0_count > 0 && sift_compact_l0_due(e->l0_count, e->total_bytes, 0, true, 0)) ||
		sift_compact_l1_due(l1) || small >= SIFT_COMPACT_SMALL_MIN ||
		(!keep_dead && e->total_dead > 0) || (e->flags & SIFT_PARTENTRY_HAS_COL_DELTA) != 0 ||
		(cut->tier && cut->at != PG_INT64_MIN && (e->flags & SIFT_PARTENTRY_HOT_ACTIVE) != 0) ||
		(l1 > 0 && cut_epochs(cut));
}
