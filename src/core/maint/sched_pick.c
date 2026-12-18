#include "core/maint/sched_pick.h"

#include "datatype/timestamp.h"
#include "port/pg_bitutils.h"

#include "core/hash.h"
#include "core/maint/pool.h"

int			sift_max_derived_workers = 1;

#define CLAIM_SLOTS (4 * SIFT_MAINT_MAX_WORKERS)
#define DB_SLOTS (2 * SIFT_MAINT_DBSTATE)
#define CLAIM_RELATION 0x80000000U
#define CLAIM_HEAVY 0x40000000U
#define CLAIM_INDEX_MASK (CLAIM_HEAVY - 1)
#define PICK_FRONTIER_CAP 512

StaticAssertDecl((SIFT_MAINT_MAX_WORKERS & (SIFT_MAINT_MAX_WORKERS - 1)) == 0, "max workers is a power of two");
StaticAssertDecl(SIFT_MAINT_SLOTS <= CLAIM_INDEX_MASK, "claim indexes fit in the low bits");
StaticAssertDecl(SIFT_MAINT_MAX_WORKERS + SIFT_MAINT_DBSTATE < DB_SLOTS, "database probe table has an empty slot");

bool
sift_maint_runnable(const SiftMaintSlot *s, Oid db, bool allow_cold, TimestampTz now)
{
	return s->state == SIFT_SLOT_QUEUED && s->not_before <= now && (!OidIsValid(db) || s->db == db) &&
		(allow_cold || s->tier <= SIFT_TIER_P1);
}

/* ---------- read-only top-k heap frontier iterator ---------- */

typedef struct HeapFrontier
{
	const SiftMaintShmem *m;
	const uint16 *h;
	uint32		n;
	HeapKind	kind;
	uint32		len;
	bool		overflowed;
	uint32		pos[PICK_FRONTIER_CAP];
} HeapFrontier;

static void
frontier_push(HeapFrontier *f, uint32 hpos)
{
	uint32		k;

	if (hpos >= f->n)
		return;
	if (f->len >= PICK_FRONTIER_CAP)
	{
		f->overflowed = true;
		return;
	}
	k = f->len++;
	while (k > 0)
	{
		uint32		p = (k - 1) >> 1;

		if (!heap_cmp(f->m, f->kind, f->h[hpos], f->h[f->pos[p]]))
			break;
		f->pos[k] = f->pos[p];
		k = p;
	}
	f->pos[k] = hpos;
}

static void
frontier_init(HeapFrontier *f, const SiftMaintShmem *m, const uint16 *h, uint32 n, HeapKind kind)
{
	f->m = m;
	f->h = h;
	f->n = n;
	f->kind = kind;
	f->len = 0;
	f->overflowed = false;
	if (n > 0)
		frontier_push(f, 0);
}

static int
frontier_pop(HeapFrontier *f)
{
	uint32		top;
	uint32		last;
	uint32		k = 0;

	if (f->len == 0)
		return -1;
	top = f->pos[0];
	last = f->pos[--f->len];
	if (f->len > 0)
	{
		for (;;)
		{
			uint32		l = (k << 1) + 1;
			uint32		r = l + 1;
			uint32		best = k;

			if (l < f->len && heap_cmp(f->m, f->kind, f->h[f->pos[l]], f->h[last]))
				best = l;
			if (r < f->len && heap_cmp(f->m, f->kind, f->h[f->pos[r]], f->h[best == k ? last : f->pos[best]]))
				best = r;
			if (best == k)
				break;
			f->pos[k] = f->pos[best];
			k = best;
		}
		f->pos[k] = last;
	}
	frontier_push(f, (top << 1) + 1);
	frontier_push(f, (top << 1) + 2);
	return (int) f->h[top];
}

/* ---------- claim / db indexing and pick ---------- */

static uint64
part_key(const SiftMaintSlot *s)
{
	return sift_maint_part_parallel(s->kind, s->part_id) ? s->part_id : 0;
}

static int
claim_index(const SiftMaintShmem *m, const uint32 *claims, uint32 mask, const SiftMaintSlot *s, uint64 part, uint32 flags)
{
	uint64		rel = ((uint64) s->db << 32) | s->rel;
	uint32		i = sift_fmix64(sift_fold64(rel, part) ^ flags) & mask;

	for (; claims[i] != 0; i = (i + 1) & mask)
	{
		uint32		entry = claims[i];
		const SiftMaintSlot *c = &m->slot[(entry & CLAIM_INDEX_MASK) - 1];

		if (c->db == s->db && c->rel == s->rel && (entry & ~CLAIM_INDEX_MASK) == flags && (flags != 0 || part_key(c) == part))
			break;
	}
	return i;
}

static uint32
index_claims(const SiftMaintShmem *m, uint32 *claims, TimestampTz now, SiftDerivedCap *dcap)
{
	uint32		size;
	uint32		mask;
	int			rebuild_claimed = 0;
	int			incr_claimed = 0;

	Assert(m->nclaimed <= SIFT_MAINT_MAX_WORKERS);
	size = pg_nextpower2_32(Max(1U, 4 * m->nclaimed));
	mask = size - 1;

	if (claims)
		memset(claims, 0, size * sizeof(*claims));
	for (uint32 k = 0; k < m->nclaimed; k++)
	{
		uint16		i = m->claimed[k];
		const SiftMaintSlot *s = &m->slot[i];

		if (s->kind == SIFT_MK_DERIVED_REFRESH)
		{
			if (sift_maint_slot_is_derived_rebuild(m, s))
				rebuild_claimed++;
			else
				incr_claimed++;
		}
		if (!claims)
			continue;
		claims[claim_index(m, claims, mask, s, part_key(s), 0)] = i + 1;
		claims[claim_index(m, claims, mask, s, 0, CLAIM_RELATION)] = (i + 1) | CLAIM_RELATION;
		if (m->live[k].pool == SIFT_MPOOL_HEAVY)
			claims[claim_index(m, claims, mask, s, 0, CLAIM_HEAVY)] = (i + 1) | CLAIM_HEAVY;
	}
	sift_maint_derived_cap(m, rebuild_claimed, incr_claimed, now, dcap);
	return mask;
}

static bool
stepped(const SiftMaintShmem *m, const uint32 *claims, uint32 mask, const SiftMaintSlot *s)
{
	uint64		part = part_key(s);

	if (mask == 0)
		return false;
	if (sift_maint_pool_of_tier(s->tier) == SIFT_MPOOL_HEAVY && claims[claim_index(m, claims, mask, s, 0, CLAIM_HEAVY)] != 0)
		return true;
	if (part == 0)
		return claims[claim_index(m, claims, mask, s, 0, CLAIM_RELATION)] != 0;
	return claims[claim_index(m, claims, mask, s, 0, 0)] != 0 || claims[claim_index(m, claims, mask, s, part, 0)] != 0;
}

static int
db_index(const Oid *dbs, Oid db)
{
	uint32		i = sift_fmix32(db) & (DB_SLOTS - 1);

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
	if (m->dbstate_active > 0)
	{
		for (int i = 0; i < SIFT_MAINT_DBSTATE; i++)
			if (m->dbstate[i].db != InvalidOid && sift_maint_db_state_blocks(&m->dbstate[i], now))
				dbs[db_index(dbs, m->dbstate[i].db)] = m->dbstate[i].db;
	}
}

static bool
older(const SiftMaintShmem *m, int i, int best)
{
	return best < 0 || m->slot[i].enqueued_at < m->slot[best].enqueued_at ||
		(m->slot[i].enqueued_at == m->slot[best].enqueued_at && i < best);
}

/* The queued slots of one database: its db_dir chain, or the whole queue for dir_idx < 0 */
typedef struct SlotWalk
{
	const SiftMaintShmem *m;
	int			next;
	uint32		at;
	bool		chain;
} SlotWalk;

static SlotWalk
slot_walk(const SiftMaintShmem *m, int dir_idx)
{
	return (SlotWalk) {.m = m, .next = dir_idx >= 0 ? m->db_dir[dir_idx].head : -1, .chain = dir_idx >= 0};
}

static int
slot_walk_next(SlotWalk *w)
{
	int			i = w->next;

	if (!w->chain)
		return w->at < w->m->nqueued ? w->m->queued[w->at++] : -1;
	if (i >= 0)
		w->next = w->m->slot[i].db_next;
	return i;
}

/* False when db has nothing queued; *dir_idx is its db_dir chain, or -1 when the whole queue must be walked */
static bool
db_chain(const SiftMaintShmem *m, Oid db, int *dir_idx)
{
	*dir_idx = -1;
	if (!OidIsValid(db) || m->db_dir_overflow != 0)
		return true;
	*dir_idx = sift_maint_db_dir_find(m, db);
	return *dir_idx >= 0;
}

static bool
is_settle_of(const SiftMaintSlot *s, Oid db, Oid base)
{
	return s->db == db && s->rel == base && s->kind == SIFT_MK_L0_SETTLE;
}

/* A derived refresh waits while a level 0 settle of its base runs or is due, so its cycle reads the settled layout */
static bool
base_settling(const SiftMaintShmem *m, const SiftMaintSlot *s, TimestampTz now)
{
	const Oid	base = s->kind == SIFT_MK_DERIVED_REFRESH ? m->part_key[s - m->slot].refresh.base : InvalidOid;

	if (!OidIsValid(base))
		return false;
	for (uint32 k = 0; k < m->nclaimed; k++)
		if (is_settle_of(&m->slot[m->claimed[k]], s->db, base))
			return true;
	for (int i = m->rel_head[sift_maint_rel_bucket(s->db, base)]; i >= 0; i = m->slot[i].rel_next)
		if (is_settle_of(&m->slot[i], s->db, base) && sift_maint_runnable(&m->slot[i], InvalidOid, true, now))
			return true;
	return false;
}

static bool
slot_free(const SiftMaintShmem *m, const uint32 *claims, uint32 mask, const SiftMaintSlot *s, Oid db, bool allow_cold,
		  TimestampTz now)
{
	return sift_maint_runnable(s, db, allow_cold, now) && !sift_maint_rel_held(m, s->db, s->rel) && !stepped(m, claims, mask, s) &&
		!base_settling(m, s, now);
}

typedef struct PickCtx
{
	const SiftMaintShmem *m;
	const uint32 *claims;
	const Oid  *dbs;
	const SiftMaintDeferDbs *defer;
	uint32		mask;
	Oid			db;
	bool		allow_cold;
	bool		allow_derived_rebuild;
	bool		allow_derived_incr;
	bool		borrow_incr;
	bool		spawn;
	PickMode	mode;
	TimestampTz now;
	TimestampTz ready_by;
	TimestampTz min_age;
} PickCtx;

static bool
pick_eligible(const PickCtx *ctx, int i)
{
	const SiftMaintSlot *s = &ctx->m->slot[i];
	bool		is_derived = s->kind == SIFT_MK_DERIVED_REFRESH;
	bool		is_incr = is_derived && !sift_maint_slot_is_derived_rebuild(ctx->m, s);
	bool		allow_cold = ctx->allow_cold || (ctx->borrow_incr && is_incr);

	if (is_derived && (is_incr ? !ctx->allow_derived_incr : !ctx->allow_derived_rebuild))
		return false;
	if (!slot_free(ctx->m, ctx->claims, ctx->mask, s, ctx->mode == PICK_STARVED ? InvalidOid : ctx->db, allow_cold, ctx->ready_by))
		return false;
	if (s->tier > SIFT_TIER_P1 && !sift_maint_defer_starved(ctx->m->first_due[i], ctx->now) &&
		sift_maint_defer_has(ctx->defer, s->db))
		return false;
	if (ctx->spawn && (ctx->dbs[db_index(ctx->dbs, s->db)] != InvalidOid || (ctx->mode == PICK_STARVED && s->db == ctx->db) || s->db == ctx->defer->skip))
		return false;
	return true;
}

static void
pick_consider(const PickCtx *ctx, int i, int *best, uint32 *best_score, int *aged)
{
	const SiftMaintSlot *s = &ctx->m->slot[i];
	uint32		score;

	if ((ctx->mode == PICK_FAIR || ctx->spawn) && ctx->now - s->enqueued_at >= ctx->min_age && older(ctx->m, i, *aged))
		*aged = i;
	if (ctx->mode == PICK_STARVED)
		return;
	score = sift_maint_aged_score(s->score, (SiftPacerTier) s->tier, s->enqueued_at, ctx->now);
	if (*best < 0 || score > *best_score || (score == *best_score && older(ctx->m, i, *best)))
	{
		*best = i;
		*best_score = score;
	}
}

static uint64
pick_age_bonus(TimestampTz enqueued_at, TimestampTz now)
{
	if (now <= enqueued_at)
		return 0;
	return ((uint64) (now - enqueued_at) / SIFT_MAINT_AGE_QUANTUM_US) * SIFT_MAINT_AGE_STEP;
}

/* Scan the due prefix of delay_heap (not_before <= now). Returns false only if frontier overflowed. */
static bool
pick_scan_delay(const PickCtx *ctx, int *best, uint32 *best_score, int *aged)
{
	HeapFrontier f;
	int			i;

	if (ctx->m->ndelay == 0 || ctx->m->slot[ctx->m->delay_heap[0]].not_before > ctx->ready_by)
		return true;
	frontier_init(&f, ctx->m, ctx->m->delay_heap, ctx->m->ndelay, HK_DELAY);
	while ((i = frontier_pop(&f)) >= 0)
	{
		if (ctx->m->slot[i].not_before > ctx->ready_by)
			break;
		if (pick_eligible(ctx, i))
			pick_consider(ctx, i, best, best_score, aged);
	}
	return !f.overflowed;
}

/* Find oldest eligible aged slot (or heavy derived rebuild when rebuild_only) in bucket b. Returns false if frontier overflowed. */
static bool
pick_bucket_aged(const PickCtx *ctx, int b, bool rebuild_only, int *aged)
{
	HeapFrontier f;
	int			i;

	if (ctx->m->nready_age[b] == 0)
		return true;
	if (!rebuild_only && ctx->now - ctx->m->slot[ctx->m->ready_age[b][0]].enqueued_at < ctx->min_age)
		return true;
	frontier_init(&f, ctx->m, ctx->m->ready_age[b], ctx->m->nready_age[b], HK_READY_AGE);
	while ((i = frontier_pop(&f)) >= 0)
	{
		const SiftMaintSlot *s = &ctx->m->slot[i];

		if (!rebuild_only && ctx->now - s->enqueued_at < ctx->min_age)
			break;
		if (!rebuild_only && *aged >= 0 && !older(ctx->m, i, *aged))
			break;
		if ((!rebuild_only || sift_maint_slot_is_derived_rebuild(ctx->m, s)) && pick_eligible(ctx, i))
		{
			*aged = i;
			return true;
		}
	}
	return !f.overflowed;
}

/* Find exact best aged-score slot in ready bucket b using dual branch-and-bound on ready_max and ready_age. */
static bool
pick_bucket_best(const PickCtx *ctx, int b, int *best, uint32 *best_score)
{
	const SiftMaintShmem *m = ctx->m;
	HeapFrontier f;
	TimestampTz oldest_enq;
	uint64		max_bonus;
	uint32		top_non_p0 = 0;
	bool		exact_done = false;
	int			i;

	if (m->nready_max[b] == 0)
		return true;
	oldest_enq = m->slot[m->ready_age[b][0]].enqueued_at;
	max_bonus = pick_age_bonus(oldest_enq, ctx->now);
	top_non_p0 = b == 0 ? Min(m->slot[m->ready_max[0][0]].score, (uint32) SIFT_MAINT_AGED_MAX) : m->slot[m->ready_max[1][0]].score;

	/* Pass 1: descend ready_max[b] (base score DESC, enqueued_at ASC, slot ASC). */
	frontier_init(&f, m, m->ready_max[b], m->nready_max[b], HK_READY_MAX);
	while ((i = frontier_pop(&f)) >= 0)
	{
		const SiftMaintSlot *s = &m->slot[i];
		uint64		ub_raw = s->tier == SIFT_TIER_P0 ? (uint64) s->score : (uint64) s->score + max_bonus;
		uint32		ub = s->tier == SIFT_TIER_P0 ? s->score : (uint32) Min(ub_raw, (uint64) SIFT_MAINT_AGED_MAX);

		if (s->tier > SIFT_TIER_P0 && s->score > top_non_p0)
			top_non_p0 = s->score;
		if (*best >= 0)
		{
			const SiftMaintSlot *bs = &m->slot[*best];

			if (*best_score > ub)
			{
				exact_done = true;
				break;
			}
			if (*best_score == ub)
			{
				if (bs->tier == SIFT_TIER_P0 || max_bonus == 0)
				{
					exact_done = true;
					break;
				}
				if (bs->enqueued_at == oldest_enq && ub_raw < SIFT_MAINT_AGED_MAX &&
					(s->score < bs->score || !older(m, i, *best)))
				{
					exact_done = true;
					break;
				}
			}
		}
		if (pick_eligible(ctx, i))
		{
			uint32		sc = sift_maint_aged_score(s->score, (SiftPacerTier) s->tier, s->enqueued_at, ctx->now);

			if (*best < 0 || sc > *best_score || (sc == *best_score && older(m, i, *best)))
			{
				*best = i;
				*best_score = sc;
				if (s->tier == SIFT_TIER_P0 || max_bonus == 0)
				{
					exact_done = true;
					break;
				}
			}
		}
	}
	if (exact_done)
		return true;
	if (f.overflowed)
		return false;

	/* Pass 2: if aging is active and pass 1 didn't already prune, descend ready_age[b] (enqueued_at ASC, slot ASC). */
	if (max_bonus == 0 || (*best >= 0 && m->slot[*best].tier == SIFT_TIER_P0))
		return true;

	frontier_init(&f, m, m->ready_age[b], m->nready_age[b], HK_READY_AGE);
	while ((i = frontier_pop(&f)) >= 0)
	{
		const SiftMaintSlot *s = &m->slot[i];
		uint32		age_ub = (uint32) Min((uint64) top_non_p0 + pick_age_bonus(s->enqueued_at, ctx->now), (uint64) SIFT_MAINT_AGED_MAX);

		if (*best >= 0 && (*best_score > age_ub || (*best_score == age_ub && !older(m, i, *best))))
			return true;
		if (pick_eligible(ctx, i))
		{
			uint32		sc = sift_maint_aged_score(s->score, (SiftPacerTier) s->tier, s->enqueued_at, ctx->now);

			if (*best < 0 || sc > *best_score || (sc == *best_score && older(m, i, *best)))
			{
				*best = i;
				*best_score = sc;
			}
		}
	}
	return !f.overflowed;
}

/* On a WRR rebuild turn, prefer the oldest eligible heavy derived rebuild over an incremental derived pick. */
static int
pick_wrr_rebuild_slot(const PickCtx *ctx, int best)
{
	int			wrr = -1;

	if (best < 0 || ctx->mode != PICK_BEST || !ctx->allow_cold || !ctx->allow_derived_rebuild ||
		ctx->m->derived_incr_streak < SIFT_MAINT_DERIVED_WRR_WEIGHT ||
		!sift_maint_slot_is_derived_incr(ctx->m, &ctx->m->slot[best]))
		return best;
	(void) pick_bucket_aged(ctx, 1, true, &wrr);
	return wrr >= 0 ? wrr : best;
}

static int
pick_scan(const PickCtx *ctx, int dir_idx)
{
	SlotWalk	walk = slot_walk(ctx->m, dir_idx);
	int			best = -1,
				aged = -1,
				wrr_rebuild = -1,
				i;
	uint32		best_score = 0;
	bool		want_wrr = ctx->mode == PICK_BEST && ctx->allow_cold && ctx->allow_derived_rebuild &&
		ctx->m->derived_incr_streak >= SIFT_MAINT_DERIVED_WRR_WEIGHT;

	while ((i = slot_walk_next(&walk)) >= 0)
		if (pick_eligible(ctx, i))
		{
			pick_consider(ctx, i, &best, &best_score, &aged);
			if (want_wrr && sift_maint_slot_is_derived_rebuild(ctx->m, &ctx->m->slot[i]) && older(ctx->m, i, wrr_rebuild))
				wrr_rebuild = i;
		}
	if (aged >= 0)
		return aged;
	return wrr_rebuild >= 0 && best >= 0 && sift_maint_slot_is_derived_incr(ctx->m, &ctx->m->slot[best]) ? wrr_rebuild : best;
}

int
sift_maint_pick(const SiftMaintShmem *m, Oid db, bool allow_cold, bool borrow_incr, TimestampTz now, PickMode mode, const SiftMaintDeferDbs *defer)
{
	uint32		claims[CLAIM_SLOTS];
	Oid			dbs[DB_SLOTS];
	PickCtx		ctx;
	SiftDerivedCap dcap;
	int			best = -1,
				aged = -1;
	uint32		best_score = 0;
	bool		ok = true;
	bool		cold_scan;

	if (OidIsValid(db) && mode != PICK_STARVED && defer != NULL && !defer->cold_exhausted && sift_maint_defer_has(defer, db))
	{
		bool		has_starved = false;

		if (m->db_dir_overflow == 0)
		{
			int			d = sift_maint_db_dir_find(m, db);

			for (int i = d >= 0 ? m->db_dir[d].head : -1; i >= 0 && !has_starved; i = m->slot[i].db_next)
				has_starved = m->slot[i].tier > SIFT_TIER_P1 && sift_maint_defer_starved(m->first_due[i], now);
		}
		else
			has_starved = true;
		if (!has_starved)
		{
			allow_cold = false;
			borrow_incr = false;
		}
	}
	cold_scan = allow_cold || borrow_incr;
	if (m->nqueued == 0 || (!cold_scan && m->queued_tier[SIFT_TIER_P0] + m->queued_tier[SIFT_TIER_P1] == 0))
		return -1;

	ctx.m = m;
	ctx.claims = claims;
	ctx.dbs = dbs;
	ctx.defer = defer;
	ctx.mask = index_claims(m, claims, now, &dcap);
	ctx.db = db;
	ctx.allow_cold = allow_cold;
	ctx.allow_derived_rebuild = dcap.rebuild_avail > 0;
	ctx.allow_derived_incr = dcap.incr_avail > 0;
	ctx.borrow_incr = borrow_incr && ctx.allow_derived_incr;
	cold_scan = allow_cold || ctx.borrow_incr;
	ctx.spawn = mode == PICK_UNSERVED || mode == PICK_STARVED;
	ctx.mode = mode;
	ctx.now = now;
	ctx.ready_by = defer != NULL && defer->ready_by != 0 ? defer->ready_by : now;
	ctx.min_age = mode == PICK_FAIR ? SIFT_MAINT_AGE_QUANTUM_US : SIFT_MAINT_STARVED_NAPS * (TimestampTz) m->naptime_ms * 1000;
	if (ctx.spawn)
		index_databases(m, dbs, now);

	/* Per-db queries: if db is absent or small relative to the global queue, walk only db's intrusive dlist. */
	if (OidIsValid(db) && mode != PICK_STARVED && m->db_dir_overflow == 0)
	{
		int			d = sift_maint_db_dir_find(m, db);

		if (d < 0)
			return -1;
		if (!cold_scan && m->db_dir[d].count == m->db_dir[d].cold_count)
			return -1;
		if (m->db_dir[d].count <= 128 || m->db_dir[d].count * 4 < m->nqueued)
			return pick_scan(&ctx, d);
	}

	/* Check delayed slots that are now due. */
	ok = pick_scan_delay(&ctx, &best, &best_score, &aged);

	/* An unserved P0 claim must not be preempted by an aged lower-tier request on another unserved DB. */
	if (ok && mode == PICK_UNSERVED && m->queued_tier[SIFT_TIER_P0] > 0)
	{
		ok = pick_bucket_best(&ctx, 0, &best, &best_score);
		if (ok && best >= 0 && m->slot[best].tier == SIFT_TIER_P0)
			return best;
	}

	/* For FAIR / UNSERVED / STARVED, find oldest eligible aged slot via ready_age heaps. */
	if (ok && (mode == PICK_FAIR || ctx.spawn))
	{
		ok = pick_bucket_aged(&ctx, 0, false, &aged);
		if (ok && cold_scan)
			ok = pick_bucket_aged(&ctx, 1, false, &aged);
		if (ok && (aged >= 0 || mode == PICK_STARVED))
			return aged;
	}

	/* Find best aged-score slot via ready_max + ready_age branch-and-bound. */
	if (ok)
	{
		if (mode != PICK_UNSERVED || m->queued_tier[SIFT_TIER_P0] == 0)
			ok = pick_bucket_best(&ctx, 0, &best, &best_score);
		if (ok && cold_scan)
		{
			bool		need_cold = best < 0;

			if (!need_cold && m->nready_max[1] > 0 && m->slot[best].tier > SIFT_TIER_P0)
			{
				uint64		cold_bonus = pick_age_bonus(m->slot[m->ready_age[1][0]].enqueued_at, now);
				uint32		cold_ub = (uint32) Min((uint64) m->slot[m->ready_max[1][0]].score + cold_bonus, (uint64) SIFT_MAINT_AGED_MAX);

				need_cold = cold_ub >= best_score;
			}
			if (need_cold)
				ok = pick_bucket_best(&ctx, 1, &best, &best_score);
		}
	}
	if (ok)
		return aged >= 0 ? aged : pick_wrr_rebuild_slot(&ctx, best);

	if (OidIsValid(db) && mode != PICK_STARVED && m->db_dir_overflow == 0)
	{
		int			d = sift_maint_db_dir_find(m, db);

		return d < 0 ? -1 : pick_scan(&ctx, d);
	}
	return pick_scan(&ctx, -1);
}

static inline bool
derived_cap_allows(const SiftMaintShmem *m, const SiftMaintSlot *s, const SiftDerivedCap *dcap)
{
	return s->kind != SIFT_MK_DERIVED_REFRESH ||
		(sift_maint_slot_is_derived_rebuild(m, s) ? dcap->rebuild_avail > 0 : dcap->incr_avail > 0);
}

static inline bool
p0_due_slot(const SiftMaintShmem *m, const SiftMaintSlot *s, Oid db, TimestampTz now)
{
	return s->tier == SIFT_TIER_P0 && sift_maint_runnable(s, db, true, now) &&
		!sift_maint_rel_held(m, s->db, s->rel) && !sift_maint_db_held(m, s->db, now);
}

bool
sift_maint_has_due_p0(const SiftMaintShmem *m, Oid db, TimestampTz now)
{
	HeapFrontier f;
	int			i;
	bool		ovf = false;

	if (m->queued_tier[SIFT_TIER_P0] == 0)
		return false;
	if (m->nready_max[0] > 0 && m->slot[m->ready_max[0][0]].tier == SIFT_TIER_P0)
	{
		if (!OidIsValid(db) && m->rel_holds_active == 0 && m->dbstate_active == 0)
			return true;
		frontier_init(&f, m, m->ready_max[0], m->nready_max[0], HK_READY_MAX);
		while ((i = frontier_pop(&f)) >= 0 && m->slot[i].tier == SIFT_TIER_P0)
			if (p0_due_slot(m, &m->slot[i], db, now)) return true;
		ovf |= f.overflowed;
	}
	if (m->ndelay > 0 && m->slot[m->delay_heap[0]].not_before <= now)
	{
		frontier_init(&f, m, m->delay_heap, m->ndelay, HK_DELAY);
		while ((i = frontier_pop(&f)) >= 0 && m->slot[i].not_before <= now)
			if (p0_due_slot(m, &m->slot[i], db, now)) return true;
		ovf |= f.overflowed;
	}
	if (ovf)
		for (uint32 at = 0; at < m->nqueued; at++)
			if (p0_due_slot(m, &m->slot[m->queued[at]], db, now)) return true;
	return false;
}

bool
sift_maint_due_soon_idx(const SiftMaintShmem *m, Oid db, TimestampTz horizon)
{
	SiftDerivedCap dcap;
	SlotWalk	walk;
	int			d,
				i;

	if (m->nqueued == 0 || !db_chain(m, db, &d))
		return false;
	(void) index_claims(m, NULL, horizon, &dcap);
	if (dcap.rebuild_avail > 0 && dcap.incr_avail > 0 && m->rel_holds_active == 0 &&
		(!OidIsValid(db) || (d >= 0 && m->db_dir[d].count == m->nqueued)))
		return m->nready_max[0] + m->nready_max[1] > 0 || (m->ndelay > 0 && m->slot[m->delay_heap[0]].not_before <= horizon);
	for (walk = slot_walk(m, d); (i = slot_walk_next(&walk)) >= 0;)
		if (derived_cap_allows(m, &m->slot[i], &dcap) && sift_maint_runnable(&m->slot[i], db, true, horizon) &&
			!sift_maint_rel_held(m, m->slot[i].db, m->slot[i].rel))
			return true;
	return false;
}

static int
db_claims(const SiftMaintShmem *m, Oid db)
{
	int			n = 0;

	for (uint32 k = 0; k < m->nclaimed; k++)
		n += m->slot[m->claimed[k]].db == db;
	return n;
}

static bool
worker_candidate(const SiftMaintShmem *m, const SiftMaintSlot *s, const uint32 *claims, uint32 mask,
				 Oid db, bool allow_cold, TimestampTz now, SiftDerivedCap *dcap)
{
	if (!slot_free(m, claims, mask, s, db, allow_cold, now))
		return false;
	if (s->kind != SIFT_MK_DERIVED_REFRESH)
		return true;
	if (sift_maint_slot_is_derived_rebuild(m, s))
		return dcap->rebuild_avail > 0 && (dcap->rebuild_avail--, true);
	return dcap->incr_avail-- > 0;
}

bool
sift_maint_needs_worker(const SiftMaintShmem *m, Oid db, bool allow_cold, TimestampTz now)
{
	uint32		claims[CLAIM_SLOTS];
	SiftDerivedCap dcap;
	SlotWalk	walk;
	int			runnable = 0,
				workers,
				d,
				i;
	uint32		mask;

	if (sift_maint_db_held(m, db, now) || !db_chain(m, db, &d) ||
		(d >= 0 && !allow_cold && m->db_dir[d].count == m->db_dir[d].cold_count))
		return false;
	workers = sift_maint_db_worker_count(m, db);
	if (!allow_cold && workers > 0)
		return false;
	mask = index_claims(m, claims, now, &dcap);
	workers -= db_claims(m, db);
	for (walk = slot_walk(m, d); runnable <= workers && (i = slot_walk_next(&walk)) >= 0;)
		runnable += worker_candidate(m, &m->slot[i], claims, mask, db, allow_cold, now, &dcap);
	return runnable > workers;
}

int
sift_maint_pick_derived_incr(const SiftMaintShmem *m, TimestampTz now, const SiftMaintDeferDbs *defer)
{
	uint32		claims[CLAIM_SLOTS];
	Oid			dbs[DB_SLOTS];
	SiftDerivedCap dcap;
	uint32		mask;
	int			unserved = -1,
				served = -1;

	if (m->nqueued == 0 || sift_max_derived_workers <= 0)
		return -1;
	mask = index_claims(m, claims, now, &dcap);
	if (dcap.incr_avail <= 0)
		return -1;
	index_databases(m, dbs, now);
	for (uint32 at = 0; at < m->nqueued; at++)
	{
		int			i = m->queued[at];
		const SiftMaintSlot *s = &m->slot[i];

		if (!sift_maint_slot_is_derived_incr(m, s) || !slot_free(m, claims, mask, s, InvalidOid, true, now))
			continue;
		if (defer != NULL && (s->db == defer->skip ||
							  (!sift_maint_defer_starved(m->first_due[i], now) && sift_maint_defer_has(defer, s->db))))
			continue;
		if (dbs[db_index(dbs, s->db)] == InvalidOid)
		{
			if (older(m, i, unserved))
				unserved = i;
		}
		else if (older(m, i, served))
			served = i;
	}
	return unserved >= 0 ? unserved : served;
}

bool
sift_maint_higher_priority_waiting(const SiftMaintShmem *m, Oid db, uint32 my_score, TimestampTz now)
{
	uint32		claims[CLAIM_SLOTS];
	SiftDerivedCap dcap;
	SlotWalk	walk;
	uint32		mask;
	int			d,
				i;

	if (m->nqueued == 0 || my_score == 0 || !OidIsValid(db) || sift_maint_db_held(m, db, now) ||
		sift_maint_db_worker_count(m, db) > db_claims(m, db) || !db_chain(m, db, &d))
		return false;
	mask = index_claims(m, claims, now, &dcap);
	for (walk = slot_walk(m, d); (i = slot_walk_next(&walk)) >= 0;)
		if (m->slot[i].score > my_score && derived_cap_allows(m, &m->slot[i], &dcap) &&
			slot_free(m, claims, mask, &m->slot[i], db, true, now))
			return true;
	return false;
}

void
sift_maint_admission(const SiftMaintShmem *m, TimestampTz now, SiftMaintAdmission *a)
{
	StaticAssertStmt(lengthof(a->claims) == CLAIM_SLOTS, "an admission holds the claim index of the picker");
	a->now = now;
	a->mask = index_claims(m, a->claims, now, &a->dcap);
}

SiftMaintSkip
sift_maint_admission_blocker(const SiftMaintShmem *m, const SiftMaintAdmission *a, int i)
{
	const SiftMaintSlot *s = &m->slot[i];

	if (s->not_before > a->now)
		return SIFT_SKIP_DEBOUNCE;
	if (sift_maint_rel_held(m, s->db, s->rel))
		return SIFT_SKIP_PAUSED;
	if (stepped(m, a->claims, a->mask, s))
		return SIFT_SKIP_PEER;
	if (!derived_cap_allows(m, s, &a->dcap))
		return SIFT_SKIP_CAP_REACHED;
	return SIFT_SKIP_NONE;
}
