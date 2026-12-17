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

/* ---------- intrusive heaps, (db, rel) hash buckets, and per-db directory ---------- */

uint32
sift_maint_rel_bucket(Oid db, Oid rel)
{
	uint64		k = ((uint64) db << 32) | rel;

	return (uint32) (sift_fmix64(k) & (SIFT_MAINT_REL_BUCKETS - 1));
}

typedef enum HeapKind
{
	HK_EVICT,
	HK_READY_MAX,
	HK_READY_AGE,
	HK_DELAY
} HeapKind;

static bool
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

static inline void
heap_set_pos(SiftMaintShmem *m, HeapKind kind, uint16 slot_idx, uint16 pos)
{
	SiftMaintSlot *s = &m->slot[slot_idx];

	if (kind == HK_EVICT)
		s->evict_pos = pos;
	else if (kind == HK_READY_AGE)
		s->age_pos = pos;
	else
		s->ready_pos = pos;
}

static void
heap_sift_up(SiftMaintShmem *m, HeapKind kind, uint16 *h, uint32 pos)
{
	uint16		slot_idx = h[pos];

	while (pos > 0)
	{
		uint32		parent = (pos - 1) >> 1;

		if (!heap_cmp(m, kind, slot_idx, h[parent]))
			break;
		h[pos] = h[parent];
		heap_set_pos(m, kind, h[pos], (uint16) pos);
		pos = parent;
	}
	h[pos] = slot_idx;
	heap_set_pos(m, kind, slot_idx, (uint16) pos);
}

static void
heap_sift_down(SiftMaintShmem *m, HeapKind kind, uint16 *h, uint32 n, uint32 pos)
{
	uint16		slot_idx = h[pos];

	for (;;)
	{
		uint32		left = (pos << 1) + 1;
		uint32		right = left + 1;
		uint32		best = pos;

		if (left < n && heap_cmp(m, kind, h[left], slot_idx))
			best = left;
		if (right < n && heap_cmp(m, kind, h[right], best == pos ? slot_idx : h[best]))
			best = right;
		if (best == pos)
			break;
		h[pos] = h[best];
		heap_set_pos(m, kind, h[pos], (uint16) pos);
		pos = best;
	}
	h[pos] = slot_idx;
	heap_set_pos(m, kind, slot_idx, (uint16) pos);
}

static void
heap_push(SiftMaintShmem *m, HeapKind kind, uint16 *h, uint32 *n, uint16 slot_idx)
{
	uint32		pos = (*n)++;

	h[pos] = slot_idx;
	heap_sift_up(m, kind, h, pos);
}

static void
heap_remove_at(SiftMaintShmem *m, HeapKind kind, uint16 *h, uint32 *n, uint32 pos)
{
	uint32		last = --(*n);

	if (pos == last)
		return;
	h[pos] = h[last];
	heap_set_pos(m, kind, h[pos], (uint16) pos);
	if (pos > 0 && heap_cmp(m, kind, h[pos], h[(pos - 1) >> 1]))
		heap_sift_up(m, kind, h, pos);
	else
		heap_sift_down(m, kind, h, last, pos);
}

void
sift_maint_idx_init(SiftMaintShmem *m)
{
	m->nevict = 0;
	m->ndelay = 0;
	m->nready_max[0] = m->nready_max[1] = 0;
	m->nready_age[0] = m->nready_age[1] = 0;
	m->db_dir_overflow = 0;
	m->dbstate_active = 0;
	memset(m->rel_head, 0xFF, sizeof(m->rel_head));
	memset(m->db_dir_hash, 0xFF, sizeof(m->db_dir_hash));
	memset(m->db_dir_free, 0xFF, sizeof(m->db_dir_free));
	memset(m->dbstate_hash, 0xFF, sizeof(m->dbstate_hash));
	for (int i = 0; i < SIFT_MAINT_DB_DIR_CAP; i++)
		m->db_dir[i].head = -1;
}

void
sift_maint_idx_insert(SiftMaintShmem *m, int i)
{
	SiftMaintSlot *s = &m->slot[i];
	uint32		rb = sift_maint_rel_bucket(s->db, s->rel);
	int			d;
	int			cold = s->tier > SIFT_TIER_P1 ? 1 : 0;

	/* Link into (db, rel) hash bucket dlist. */
	s->rel_prev = -1;
	s->rel_next = m->rel_head[rb];
	if (m->rel_head[rb] >= 0)
		m->slot[m->rel_head[rb]].rel_prev = i;
	m->rel_head[rb] = i;

	/* Link into per-db directory dlist. */
	d = sift_maint_db_dir_acquire(m, s->db);
	if (d >= 0)
	{
		SiftMaintDbDir *dir = &m->db_dir[d];

		s->db_dir_idx = (uint16) d;
		s->db_prev = -1;
		s->db_next = dir->head;
		if (dir->head >= 0)
			m->slot[dir->head].db_prev = i;
		dir->head = i;
		dir->count++;
		if (cold)
			dir->cold_count++;
	}
	else
	{
		s->db_dir_idx = SIFT_MAINT_NO_POS;
		s->db_prev = s->db_next = -1;
		m->db_dir_overflow++;
	}

	/* Insert into eviction min-heap and ready/delay heaps. */
	s->heap_flags = cold ? SIFT_HEAP_COLD : 0;
	heap_push(m, HK_EVICT, m->evict_heap, &m->nevict, (uint16) i);
	if (s->not_before > 0)
	{
		s->heap_flags |= SIFT_HEAP_IN_DELAY;
		heap_push(m, HK_DELAY, m->delay_heap, &m->ndelay, (uint16) i);
	}
	else
	{
		heap_push(m, HK_READY_MAX, m->ready_max[cold], &m->nready_max[cold], (uint16) i);
		heap_push(m, HK_READY_AGE, m->ready_age[cold], &m->nready_age[cold], (uint16) i);
	}
}

void
sift_maint_idx_remove(SiftMaintShmem *m, int i)
{
	SiftMaintSlot *s = &m->slot[i];
	uint32		rb = sift_maint_rel_bucket(s->db, s->rel);
	int			cold = (s->heap_flags & SIFT_HEAP_COLD) != 0 ? 1 : 0;

	/* Unlink from (db, rel) hash bucket dlist. */
	if (s->rel_prev >= 0)
		m->slot[s->rel_prev].rel_next = s->rel_next;
	else
		m->rel_head[rb] = s->rel_next;
	if (s->rel_next >= 0)
		m->slot[s->rel_next].rel_prev = s->rel_prev;
	s->rel_prev = s->rel_next = -1;

	/* Unlink from per-db directory dlist. */
	if (s->db_dir_idx != SIFT_MAINT_NO_POS)
	{
		int			d = s->db_dir_idx;
		SiftMaintDbDir *dir = &m->db_dir[d];

		if (s->db_prev >= 0)
			m->slot[s->db_prev].db_next = s->db_next;
		else
			dir->head = s->db_next;
		if (s->db_next >= 0)
			m->slot[s->db_next].db_prev = s->db_prev;
		dir->count--;
		if (cold)
			dir->cold_count--;
		if (dir->count == 0)
			sift_maint_db_dir_release(m, d);
		s->db_dir_idx = SIFT_MAINT_NO_POS;
		s->db_prev = s->db_next = -1;
	}
	else if (m->db_dir_overflow > 0)
		m->db_dir_overflow--;

	/* Remove from eviction heap and ready/delay heaps. */
	heap_remove_at(m, HK_EVICT, m->evict_heap, &m->nevict, s->evict_pos);
	if (s->heap_flags & SIFT_HEAP_IN_DELAY)
		heap_remove_at(m, HK_DELAY, m->delay_heap, &m->ndelay, s->ready_pos);
	else
	{
		heap_remove_at(m, HK_READY_MAX, m->ready_max[cold], &m->nready_max[cold], s->ready_pos);
		heap_remove_at(m, HK_READY_AGE, m->ready_age[cold], &m->nready_age[cold], s->age_pos);
	}
	s->heap_flags = 0;
}

int
sift_maint_evict_victim(const SiftMaintShmem *m, uint32 score)
{
	int			v;

	if (m->nevict == 0)
		return -1;
	v = m->evict_heap[0];
	if (m->slot[v].kind == SIFT_MK_QUARANTINE_MARK)
		return -1;
	return m->slot[v].score < score ? v : -1;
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
	if (!sift_maint_runnable(s, ctx->mode == PICK_STARVED ? InvalidOid : ctx->db, allow_cold, ctx->ready_by) ||
		sift_maint_rel_held(ctx->m, s->db, s->rel) ||
		stepped(ctx->m, ctx->claims, ctx->mask, s))
		return false;
	if (s->tier > SIFT_TIER_P1 && (ctx->now - s->enqueued_at < SIFT_MAINT_DEFER_STARVE_US) &&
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
pick_scan_db_chain(const PickCtx *ctx, int dir_idx)
{
	int			best = -1,
				aged = -1,
				wrr_rebuild = -1;
	uint32		best_score = 0;
	bool		want_wrr = ctx->mode == PICK_BEST && ctx->allow_cold && ctx->allow_derived_rebuild &&
		ctx->m->derived_incr_streak >= SIFT_MAINT_DERIVED_WRR_WEIGHT;

	for (int i = ctx->m->db_dir[dir_idx].head; i >= 0; i = ctx->m->slot[i].db_next)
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

static int
pick_scan_fallback(const PickCtx *ctx)
{
	int			best = -1,
				aged = -1,
				wrr_rebuild = -1;
	uint32		best_score = 0;
	bool		want_wrr = ctx->mode == PICK_BEST && ctx->allow_cold && ctx->allow_derived_rebuild &&
		ctx->m->derived_incr_streak >= SIFT_MAINT_DERIVED_WRR_WEIGHT;

	for (uint32 at = 0; at < ctx->m->nqueued; at++)
	{
		int			i = ctx->m->queued[at];

		if (pick_eligible(ctx, i))
		{
			pick_consider(ctx, i, &best, &best_score, &aged);
			if (want_wrr && sift_maint_slot_is_derived_rebuild(ctx->m, &ctx->m->slot[i]) && older(ctx->m, i, wrr_rebuild))
				wrr_rebuild = i;
		}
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
				has_starved = m->slot[i].tier > SIFT_TIER_P1 && (now - m->slot[i].enqueued_at >= SIFT_MAINT_DEFER_STARVE_US);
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
			return pick_scan_db_chain(&ctx, d);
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

		return d < 0 ? -1 : pick_scan_db_chain(&ctx, d);
	}
	return pick_scan_fallback(&ctx);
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
	bool		all_derived;

	if (m->nqueued == 0)
		return false;
	(void) index_claims(m, NULL, horizon, &dcap);
	all_derived = dcap.rebuild_avail > 0 && dcap.incr_avail > 0;
	if (!OidIsValid(db) && all_derived && m->rel_holds_active == 0)
		return m->nready_max[0] + m->nready_max[1] > 0 || (m->ndelay > 0 && m->slot[m->delay_heap[0]].not_before <= horizon);
	if (OidIsValid(db) && m->db_dir_overflow == 0)
	{
		int			d = sift_maint_db_dir_find(m, db);

		if (d < 0)
			return false;
		if (all_derived && m->rel_holds_active == 0 && m->db_dir[d].count == m->nqueued)
			return m->nready_max[0] + m->nready_max[1] > 0 || (m->ndelay > 0 && m->slot[m->delay_heap[0]].not_before <= horizon);
		for (int i = m->db_dir[d].head; i >= 0; i = m->slot[i].db_next)
			if (derived_cap_allows(m, &m->slot[i], &dcap) && sift_maint_runnable(&m->slot[i], db, true, horizon) && !sift_maint_rel_held(m, m->slot[i].db, m->slot[i].rel))
				return true;
		return false;
	}
	for (uint32 at = 0; at < m->nqueued; at++)
		if (derived_cap_allows(m, &m->slot[m->queued[at]], &dcap) && sift_maint_runnable(&m->slot[m->queued[at]], db, true, horizon) &&
			!sift_maint_rel_held(m, m->slot[m->queued[at]].db, m->slot[m->queued[at]].rel))
			return true;
	return false;
}

static bool
worker_candidate(const SiftMaintShmem *m, const SiftMaintSlot *s, const uint32 *claims, uint32 mask,
				 Oid db, bool allow_cold, TimestampTz now, SiftDerivedCap *dcap)
{
	if (!sift_maint_runnable(s, db, allow_cold, now) || sift_maint_rel_held(m, s->db, s->rel) ||
		stepped(m, claims, mask, s))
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
	int			runnable = 0,
				workers = 0,
				d = -1;
	uint32		mask;

	if (sift_maint_db_held(m, db, now))
		return false;
	if (OidIsValid(db) && m->db_dir_overflow == 0)
	{
		d = sift_maint_db_dir_find(m, db);
		if (d < 0 || (!allow_cold && m->db_dir[d].count == m->db_dir[d].cold_count))
			return false;
	}
	for (int w = 0; w < SIFT_MAINT_MAX_WORKERS; w++)
		workers += m->worker[w].state != 0 && m->worker[w].db == db;
	if (!allow_cold && workers > 0)
		return false;
	mask = index_claims(m, claims, now, &dcap);
	for (uint32 k = 0; k < m->nclaimed; k++)
		workers -= m->slot[m->claimed[k]].db == db;
	if (d >= 0)
	{
		for (int i = m->db_dir[d].head; i >= 0 && runnable <= workers; i = m->slot[i].db_next)
			runnable += worker_candidate(m, &m->slot[i], claims, mask, db, allow_cold, now, &dcap);
		return runnable > workers;
	}
	for (uint32 at = 0; at < m->nqueued && runnable <= workers; at++)
		runnable += worker_candidate(m, &m->slot[m->queued[at]], claims, mask, db, allow_cold, now, &dcap);
	return runnable > workers;
}
