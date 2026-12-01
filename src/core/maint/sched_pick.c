#include "core/maint/sched_pick.h"

#include "datatype/timestamp.h"
#include "port/pg_bitutils.h"

#include "core/hash.h"

#define CLAIM_SLOTS (4 * SIFT_MAINT_MAX_WORKERS)
#define DB_SLOTS (2 * SIFT_MAINT_DBSTATE)
#define CLAIM_RELATION 0x80000000U
#define CLAIM_INDEX_MASK (CLAIM_RELATION - 1)

StaticAssertDecl((SIFT_MAINT_MAX_WORKERS & (SIFT_MAINT_MAX_WORKERS - 1)) == 0, "max workers is a power of two");
StaticAssertDecl(SIFT_MAINT_SLOTS <= CLAIM_INDEX_MASK, "claim indexes fit in the low bits");
StaticAssertDecl(SIFT_MAINT_MAX_WORKERS + SIFT_MAINT_DBSTATE < DB_SLOTS, "database probe table has an empty slot");

bool
sift_maint_runnable(const SiftMaintSlot *s, Oid db, bool allow_cold, TimestampTz now)
{
	return s->state == SIFT_SLOT_QUEUED && s->not_before <= now && (!OidIsValid(db) || s->db == db) &&
		(allow_cold || s->tier <= SIFT_TIER_P1);
}

static uint64
part_key(const SiftMaintSlot *s)
{
	return sift_maint_part_parallel(s->kind, s->part_id) ? s->part_id : 0;
}

static int
claim_index(const SiftMaintShmem *m, const uint32 *claims, uint32 mask, const SiftMaintSlot *s, uint64 part, bool whole)
{
	uint64 rel = ((uint64) s->db << 32) | s->rel;
	uint32 i = sift_fmix64(sift_fold64(rel, part) ^ whole) & mask;

	for (; claims[i] != 0; i = (i + 1) & mask)
	{
		uint32 entry = claims[i];
		const SiftMaintSlot *c = &m->slot[(entry & CLAIM_INDEX_MASK) - 1];

		if (c->db == s->db && c->rel == s->rel && ((entry & CLAIM_RELATION) != 0) == whole && (whole || part_key(c) == part))
			break;
	}
	return i;
}

static uint32
index_claims(const SiftMaintShmem *m, uint32 *claims)
{
	uint32 size;
	uint32 mask;

	Assert(m->nclaimed <= SIFT_MAINT_MAX_WORKERS);
	size = pg_nextpower2_32(Max(1U, 4 * m->nclaimed));
	mask = size - 1;

	memset(claims, 0, size * sizeof(*claims));
	for (uint32 k = 0; k < m->nclaimed; k++)
	{
		uint16 i = m->claimed[k];
		const SiftMaintSlot *s = &m->slot[i];

		claims[claim_index(m, claims, mask, s, part_key(s), false)] = i + 1;
		claims[claim_index(m, claims, mask, s, 0, true)] = (i + 1) | CLAIM_RELATION;
	}
	return mask;
}

static bool
stepped(const SiftMaintShmem *m, const uint32 *claims, uint32 mask, const SiftMaintSlot *s)
{
	uint64 part = part_key(s);

	if (mask == 0)
		return false;
	if (part == 0)
		return claims[claim_index(m, claims, mask, s, 0, true)] != 0;
	return claims[claim_index(m, claims, mask, s, 0, false)] != 0 || claims[claim_index(m, claims, mask, s, part, false)] != 0;
}

static int
db_index(const Oid *dbs, Oid db)
{
	uint32 i = sift_fmix32(db) & (DB_SLOTS - 1);

	while (dbs[i] != InvalidOid && dbs[i] != db)
		i = (i + 1) & (DB_SLOTS - 1);
	return i;
}

static void
index_databases(const SiftMaintShmem *m, Oid *dbs, TimestampTz now)
{
	memset(dbs, 0, DB_SLOTS * sizeof(*dbs));
	for (int w = 0; w < SIFT_MAINT_MAX_WORKERS; w++)
		if (m->worker[w].state != 0)
			dbs[db_index(dbs, m->worker[w].db)] = m->worker[w].db;
	for (int i = 0; i < SIFT_MAINT_DBSTATE; i++)
		if (sift_maint_db_state_blocks(&m->dbstate[i], now))
			dbs[db_index(dbs, m->dbstate[i].db)] = m->dbstate[i].db;
}

static bool
older(const SiftMaintShmem *m, int i, int best)
{
	return best < 0 || m->slot[i].enqueued_at < m->slot[best].enqueued_at ||
		(m->slot[i].enqueued_at == m->slot[best].enqueued_at && i < best);
}

int
sift_maint_pick(const SiftMaintShmem *m, Oid db, bool allow_cold, TimestampTz now, PickMode mode)
{
	uint32 claims[CLAIM_SLOTS];
	Oid dbs[DB_SLOTS];
	bool spawn = mode == PICK_UNSERVED || mode == PICK_STARVED;
	int best = -1, aged = -1;
	uint32 best_score = 0, mask;
	TimestampTz min_age = mode == PICK_FAIR ? SIFT_MAINT_AGE_QUANTUM_US : SIFT_MAINT_STARVED_NAPS * (TimestampTz) m->naptime_ms * 1000;

	if (m->nqueued == 0 || (!allow_cold && m->queued_tier[SIFT_TIER_P0] + m->queued_tier[SIFT_TIER_P1] == 0))
		return -1;
	mask = index_claims(m, claims);
	if (spawn)
		index_databases(m, dbs, now);
	for (uint32 at = 0; at < m->nqueued; at++)
	{
		int i = m->queued[at];
		const SiftMaintSlot *s = &m->slot[i];
		uint32 score;

		if (!sift_maint_runnable(s, mode == PICK_STARVED ? InvalidOid : db, allow_cold, now) || stepped(m, claims, mask, s))
			continue;
		if (spawn && (dbs[db_index(dbs, s->db)] != InvalidOid || (mode == PICK_STARVED && s->db == db)))
			continue;
		if ((mode == PICK_FAIR || spawn) && now - s->enqueued_at >= min_age && older(m, i, aged))
			aged = i;
		if (mode == PICK_STARVED)
			continue;
		score = sift_maint_aged_score(s->score, (SiftPacerTier) s->tier, s->enqueued_at, now);
		if (best < 0 || score > best_score || (score == best_score && older(m, i, best)))
		{
			best = i;
			best_score = score;
		}
	}
	return aged >= 0 ? aged : best;
}

bool
sift_maint_needs_worker(const SiftMaintShmem *m, Oid db, bool allow_cold, TimestampTz now)
{
	uint32 claims[CLAIM_SLOTS];
	int runnable = 0, workers = 0;
	uint32 mask;

	if (sift_maint_db_held(m, db, now))
		return false;
	for (int w = 0; w < SIFT_MAINT_MAX_WORKERS; w++)
		workers += m->worker[w].state != 0 && m->worker[w].db == db;
	mask = index_claims(m, claims);
	for (uint32 k = 0; k < m->nclaimed; k++)
		workers -= m->slot[m->claimed[k]].db == db;
	for (uint32 at = 0; at < m->nqueued && runnable <= workers; at++)
	{
		const SiftMaintSlot *s = &m->slot[m->queued[at]];

		runnable += sift_maint_runnable(s, db, allow_cold, now) && !stepped(m, claims, mask, s);
	}
	return runnable > workers;
}
