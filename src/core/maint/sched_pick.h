#ifndef SIFT_MAINT_SCHED_PICK_H
#define SIFT_MAINT_SCHED_PICK_H

#include "core/maint/sched.h"

#include "datatype/timestamp.h"

typedef enum PickMode
{
	PICK_BEST,
	PICK_FAIR,
	PICK_UNSERVED,
	PICK_STARVED
} PickMode;

extern bool sift_maint_runnable(const SiftMaintSlot *s, Oid db, bool allow_cold, TimestampTz now);
extern int sift_maint_pick(const SiftMaintShmem *m, Oid db, bool allow_cold, TimestampTz now, PickMode mode);
extern bool sift_maint_needs_worker(const SiftMaintShmem *m, Oid db, bool allow_cold, TimestampTz now);
extern void sift_maint_idx_init(SiftMaintShmem *m);
extern void sift_maint_idx_insert(SiftMaintShmem *m, int i);
extern void sift_maint_idx_remove(SiftMaintShmem *m, int i);
extern int sift_maint_evict_victim(const SiftMaintShmem *m, uint32 score);
extern uint32 sift_maint_rel_bucket(Oid db, Oid rel);
extern int sift_maint_db_dir_find(const SiftMaintShmem *m, Oid db);
extern bool sift_maint_has_cold_idx(const SiftMaintShmem *m, Oid db, TimestampTz now);
extern bool sift_maint_due_soon_idx(const SiftMaintShmem *m, Oid db, TimestampTz horizon);

/* Whether any currently claimed slot runs at a lower priority tier than tier. */
static inline bool
sift_maint_has_lower_claim(const SiftMaintShmem *m, SiftPacerTier tier)
{
	for (uint32 k = 0; k < m->nclaimed; k++)
		if (m->slot[m->claimed[k]].tier > tier)
			return true;
	return false;
}

/* Number of currently claimed cold (P2/P3) jobs. */
static inline uint32
sift_maint_cold_claims(const SiftMaintShmem *m)
{
	uint32		n = 0;

	for (uint32 k = 0; k < m->nclaimed; k++)
		n += m->slot[m->claimed[k]].tier > SIFT_TIER_P1;
	return n;
}

/* Whether a runnable P0 slot is blocked behind a lower-tier claim on the same relation/partition. */
static inline bool
sift_maint_p0_blocked_by_lower(const SiftMaintShmem *m, TimestampTz now)
{
	if (m->queued_tier[SIFT_TIER_P0] == 0 || !sift_maint_has_lower_claim(m, SIFT_TIER_P0))
		return false;
	for (uint32 k = 0; k < m->nclaimed; k++)
	{
		const SiftMaintSlot *c = &m->slot[m->claimed[k]];
		uint64		cpart = sift_maint_part_parallel((SiftMaintKind) c->kind, c->part_id) ? c->part_id : 0;

		if (c->tier <= SIFT_TIER_P0)
			continue;
		for (int i = m->rel_head[sift_maint_rel_bucket(c->db, c->rel)]; i >= 0; i = m->slot[i].rel_next)
		{
			const SiftMaintSlot *s = &m->slot[i];
			uint64		spart = sift_maint_part_parallel((SiftMaintKind) s->kind, s->part_id) ? s->part_id : 0;

			if (s->tier == SIFT_TIER_P0 && s->db == c->db && s->rel == c->rel &&
				sift_maint_runnable(s, InvalidOid, true, now) &&
				(cpart == 0 || spart == 0 || spart == cpart))
				return true;
		}
	}
	return false;
}

#endif
