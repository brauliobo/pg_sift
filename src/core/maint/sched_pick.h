#ifndef SIFT_MAINT_SCHED_PICK_H
#define SIFT_MAINT_SCHED_PICK_H

#include "core/hash.h"
#include "core/maint/pool.h"
#include "core/maint/sched.h"

#include "datatype/timestamp.h"

typedef enum PickMode
{
	PICK_BEST,
	PICK_FAIR,
	PICK_UNSERVED,
	PICK_STARVED
} PickMode;

typedef enum HeapKind
{
	HK_EVICT,
	HK_READY_MAX,
	HK_READY_AGE,
	HK_DELAY
} HeapKind;

static inline bool
heap_cmp(const SiftMaintShmem *m, HeapKind kind, uint16 a, uint16 b)
{
	const SiftMaintSlot *sa = &m->slot[a];
	const SiftMaintSlot *sb = &m->slot[b];

	switch (kind)
	{
		case HK_EVICT:
			return sa->score != sb->score ? sa->score < sb->score :
				(sa->enqueued_at != sb->enqueued_at ? sa->enqueued_at > sb->enqueued_at : a < b);
		case HK_READY_MAX:
			return sa->score != sb->score ? sa->score > sb->score :
				(sa->enqueued_at != sb->enqueued_at ? sa->enqueued_at < sb->enqueued_at : a < b);
		case HK_READY_AGE:
			return sa->enqueued_at != sb->enqueued_at ? sa->enqueued_at < sb->enqueued_at : a < b;
		case HK_DELAY:
			return sa->not_before != sb->not_before ? sa->not_before < sb->not_before : a < b;
	}
	return false;
}

#define SIFT_MAINT_DEFER_DBS_MAX 64

typedef struct SiftMaintDeferDbs
{
	Oid			db[SIFT_MAINT_DEFER_DBS_MAX];
	int			n;
	bool		overflow;
	bool		cold_exhausted;
	uint32		overflow_probes;
	uint64		overflow_bloom[8];
	Oid			skip;			/* a database that gets no new worker, whatever its tier */
	TimestampTz ready_by;
} SiftMaintDeferDbs;

static inline bool
sift_maint_defer_has(const SiftMaintDeferDbs *d, Oid db)
{
	if (d == NULL)
		return false;
	for (int k = 0; k < d->n; k++)
		if (d->db[k] == db)
			return true;
	if (d->cold_exhausted)
		return true;
	if (d->overflow)
	{
		uint32		h1 = sift_fmix32(db) & 511U;
		uint32		h2 = sift_fmix32(db ^ UINT32_C(0x9E3779B9)) & 511U;

		return ((d->overflow_bloom[h1 >> 6] >> (h1 & 63)) & 1) != 0 &&
			   ((d->overflow_bloom[h2 >> 6] >> (h2 & 63)) & 1) != 0;
	}
	return false;
}

static inline void
sift_maint_defer_add(SiftMaintDeferDbs *d, Oid db)
{
	uint32		h1,
				h2;

	if (sift_maint_defer_has(d, db))
		return;
	if (d->n < SIFT_MAINT_DEFER_DBS_MAX)
	{
		d->db[d->n++] = db;
		return;
	}
	d->overflow = true;
	h1 = sift_fmix32(db) & 511U;
	h2 = sift_fmix32(db ^ UINT32_C(0x9E3779B9)) & 511U;
	d->overflow_bloom[h1 >> 6] |= UINT64CONST(1) << (h1 & 63);
	d->overflow_bloom[h2 >> 6] |= UINT64CONST(1) << (h2 & 63);
	if (++d->overflow_probes >= SIFT_MAINT_DEFER_DBS_MAX)
		d->cold_exhausted = true;
}

/* The tests the picker applies to a queued slot (its deadline, the hold of its relation, a claim it would step on, the derived permits), taken once for a look at the whole queue */
typedef struct SiftMaintAdmission
{
	uint32		claims[4 * SIFT_MAINT_MAX_WORKERS];
	uint32		mask;
	SiftDerivedCap dcap;
	TimestampTz now;
} SiftMaintAdmission;

extern void sift_maint_admission(const SiftMaintShmem *m, TimestampTz now, SiftMaintAdmission *a);
/* The first of those tests queued slot i fails, read only: SIFT_SKIP_DEBOUNCE (its deadline is ahead), PAUSED, PEER or CAP_REACHED; SIFT_SKIP_NONE when only a worker (or the pacer, for P2 and P3) is missing */
extern SiftMaintSkip sift_maint_admission_blocker(const SiftMaintShmem *m, const SiftMaintAdmission *a, int i);
extern bool sift_maint_spawn_reserved(SiftMaintShmem *m, const SiftMaintHost *host, Oid db, SiftMaintTicket t);
extern bool sift_maint_runnable(const SiftMaintSlot *s, Oid db, bool allow_cold, TimestampTz now);
extern int sift_maint_pick(const SiftMaintShmem *m, Oid db, bool allow_cold, bool borrow_incr, TimestampTz now, PickMode mode, const SiftMaintDeferDbs *defer);
extern int sift_maint_pick_derived_incr(const SiftMaintShmem *m, TimestampTz now, const SiftMaintDeferDbs *defer);
extern bool sift_maint_needs_worker(const SiftMaintShmem *m, Oid db, bool allow_cold, TimestampTz now);
extern void sift_maint_idx_init(SiftMaintShmem *m);
extern void sift_maint_idx_insert(SiftMaintShmem *m, int i);
extern void sift_maint_idx_remove(SiftMaintShmem *m, int i);
extern int sift_maint_evict_victim(const SiftMaintShmem *m, uint32 score);
extern uint32 sift_maint_rel_bucket(Oid db, Oid rel);
extern int sift_maint_db_dir_acquire(SiftMaintShmem *m, Oid db);
extern void sift_maint_db_dir_release(SiftMaintShmem *m, int idx);
extern int sift_maint_db_dir_find(const SiftMaintShmem *m, Oid db);
extern void sift_maint_dequeue(SiftMaintShmem *m, SiftMaintSlot *s);
extern void sift_maint_slot_free(SiftMaintShmem *m, int i);
extern void sift_maint_requeue_refused(SiftMaintShmem *m);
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

/* The database of a runnable P0 slot blocked behind a lower-tier claim on the same relation/partition, or InvalidOid */
static inline Oid
sift_maint_p0_blocked_by_lower(const SiftMaintShmem *m, TimestampTz now)
{
	if (m->queued_tier[SIFT_TIER_P0] == 0 || !sift_maint_has_lower_claim(m, SIFT_TIER_P0))
		return InvalidOid;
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
				return s->db;
		}
	}
	return InvalidOid;
}

/* Pick the best runnable slot under lock, checking host->defer_cold(cand_db) unlocked per candidate database. */
static inline int
sift_maint_pick_paced(SiftMaintShmem *m, const SiftMaintHost *host, Oid db, bool allow_cold, TimestampTz now, PickMode mode,
					  bool shared, bool check_cold_cap, SiftMaintDeferDbs *defer, bool *fair_out)
{
	for (;;)
	{
		int			maxw = (int) pg_atomic_read_u32(&m->max_workers);
		int			reserve = sift_maint_fast_reserve(maxw);
		bool		cold_cap_hit = check_cold_cap && maxw >= 2 && sift_maint_cold_claims(m) >= (uint32) (maxw - reserve);
		bool		cold = allow_cold && !cold_cap_hit;
		bool		borrow_incr = allow_cold && cold_cap_hit && sift_max_derived_workers > 0 && sift_maint_can_borrow_fast(m, maxw, now);
		bool		fair = fair_out != NULL && (m->claim_seq + 1) % SIFT_MAINT_FAIR_EVERY == 0;
		int			i = sift_maint_pick(m, db, cold, borrow_incr, now, fair ? PICK_FAIR : mode, defer);

		if (fair_out != NULL)
			*fair_out = fair;
		if (i < 0 || m->slot[i].tier <= SIFT_TIER_P1 || defer == NULL ||
			sift_maint_defer_starved(m->first_due[i], now))
			return i;
		{
			Oid			cand_db = m->slot[i].db;
			bool		deferred;

			sift_shm_unlock(&m->lock);
			deferred = host->defer_cold(cand_db);
			shared ? sift_shm_lock_shared(&m->lock) : sift_shm_lock(&m->lock);
			if (!deferred)
			{
				maxw = (int) pg_atomic_read_u32(&m->max_workers);
				reserve = sift_maint_fast_reserve(maxw);
				cold_cap_hit = check_cold_cap && maxw >= 2 && sift_maint_cold_claims(m) >= (uint32) (maxw - reserve);
				cold = allow_cold && !cold_cap_hit;
				borrow_incr = allow_cold && cold_cap_hit && sift_max_derived_workers > 0 && sift_maint_can_borrow_fast(m, maxw, now);
				fair = fair_out != NULL && (m->claim_seq + 1) % SIFT_MAINT_FAIR_EVERY == 0;
				if (fair_out != NULL)
					*fair_out = fair;
				i = sift_maint_pick(m, db, cold, borrow_incr, now, fair ? PICK_FAIR : mode, defer);
				if (i < 0 || m->slot[i].tier <= SIFT_TIER_P1 || m->slot[i].db == cand_db ||
					sift_maint_defer_starved(m->first_due[i], now))
					return i;
			}
			else
				sift_maint_defer_add(defer, cand_db);
		}
	}
}

#endif
