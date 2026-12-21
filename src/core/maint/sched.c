#include "core/maint/pool.h"
#include "core/maint/sched_pick.h"
#include "datatype/timestamp.h"
#include "port/pg_bitutils.h"

#include "core/hash.h"
#include "core/u64set.h"

#define MAINT_MAGIC		0x53464D51

StaticAssertDecl(sizeof(SiftMaintSlot) == 128, "a slot is one 128 B line");
StaticAssertDecl(offsetof(SiftMaintShmem, horizon) - offsetof(SiftMaintShmem, worker) == sizeof(((SiftMaintShmem *) 0)->worker) + PG_CACHE_LINE_SIZE, "the worker table and pad precede the horizon");
StaticAssertDecl(offsetof(SiftMaintShmem, stats) == PG_CACHE_LINE_SIZE, "the counters start on line 1");
StaticAssertDecl(offsetof(SiftMaintShmem, fg_write_ops) % PG_CACHE_LINE_SIZE == 0, "the foreground counters have a line of their own");
StaticAssertDecl(offsetof(SiftMaintShmem, heat) % PG_CACHE_LINE_SIZE == 0, "the heat counters are line aligned");
StaticAssertDecl(offsetof(SiftMaintShmem, horizon) % PG_CACHE_LINE_SIZE == 0, "the horizon ring starts on a line");
StaticAssertDecl(sizeof(SiftMaintShmem) % PG_CACHE_LINE_SIZE == 0, "the table is a whole number of lines");

static uint64 partition_key(SiftMaintKind kind, uint64 part) { return sift_maint_part_parallel(kind, part) ? part : 0; }

static uint32
key_hash(const SiftMaintReq *r)
{
	uint64		x = (((uint64) r->db << 32) | r->rel) * UINT64CONST(0x9E3779B97F4A7C15) ^ ((uint64) r->kind + 1) * UINT64CONST(0xC2B2AE3D27D4EB4F);
	uint32		h;

	x ^= sift_fmix64(partition_key(r->kind, r->part_id)) ^ sift_fmix64(r->prepared_xid);
	h = (uint32) (x >> 32);

	return h ? h : 1;
}

Size sift_maint_shmem_size(void) { return sizeof(SiftMaintShmem); }

/* MEM[MEM-CORE-14]: SHM maintenance scheduler lock/queue state (inside MEM-SHM-06) */
void
sift_maint_shmem_init(SiftMaintShmem *m, int tranche_id, uint32 max_workers, uint32 naptime_ms)
{
	Assert((uintptr_t) m % PG_CACHE_LINE_SIZE == 0);
	memset(m, 0, sizeof(*m));
	sift_horizon_ring_init(&m->horizon);
	sift_shm_lock_init(&m->lock, tranche_id);
	pg_atomic_init_u32(&m->incompatible, 0);
	pg_atomic_init_u32(&m->seq, 0);
	pg_atomic_init_u32(&m->active_workers, 0);
	pg_atomic_init_u32(&m->max_workers, Min(max_workers, (uint32) sift_limit(maint_workers, SIFT_MAINT_MAX_WORKERS)));
	pg_atomic_init_u32(&m->launcher, 0);
	pg_atomic_init_u32(&m->launcher_async, 0);
	pg_atomic_init_u32(&m->session_gen, 0);
	pg_atomic_init_u64(&m->wal_next, 0);
	pg_atomic_init_u64(&m->fg_write_ops, 0);
	pg_atomic_init_u64(&m->fg_read_ops, 0);
	for (int i = 0; i < SIFT_MAINT_COALESCED_SHARDS; i++)
		pg_atomic_init_u64(&m->coalesced[i].n, 0);
	for (int i = 0; i < SIFT_MAINT_HEAT; i++)
		pg_atomic_init_u32(&m->heat[i], 0);
	pg_atomic_init_u64(&m->bgw_sample_ts_us, 0);
	pg_atomic_init_u32(&m->bgw_other_cached, 0);
	pg_atomic_init_u64(&m->heat_decayed_us, 0);
	pg_atomic_init_u64(&m->last_reap_us, 0);
	sift_maint_rss_init(m);
	memset(m->hash_idx, 0xFF, sizeof(m->hash_idx));
	memset(m->free_bits, 0xFF, sizeof(m->free_bits));
	sift_maint_idx_init(m);
	m->naptime_ms = naptime_ms;
	m->tranche = tranche_id;
	m->magic = MAINT_MAGIC;
}

void
sift_maint_set_limits(SiftMaintShmem *m, uint32 max_workers, uint32 naptime_ms)
{
	pg_atomic_write_u32(&m->max_workers, Min(max_workers, (uint32) sift_limit(maint_workers, SIFT_MAINT_MAX_WORKERS)));
	m->naptime_ms = naptime_ms;
}

/* The writers hold the lock; the odd value of seq tells a snapshot that what it copies is torn */
void sift_maint_begin(SiftMaintShmem *m) { sift_shm_lock(&m->lock); pg_atomic_write_u32(&m->seq, pg_atomic_read_u32(&m->seq) + 1); pg_write_barrier(); }
void sift_maint_end(SiftMaintShmem *m) { pg_write_barrier(); pg_atomic_write_u32(&m->seq, pg_atomic_read_u32(&m->seq) + 1); sift_shm_unlock(&m->lock); }

/* The slot of a key is looked up in hash_idx (open addressing, linear probing, a removal shifts its cluster back: no tombstones); an entry is read once, as covered() reads without the lock */
static int
find(const SiftMaintShmem *m, uint32 h, const SiftMaintReq *r)
{
	for (uint32 p = h & (SIFT_MAINT_HASH_SIZE - 1);; p = (p + 1) & (SIFT_MAINT_HASH_SIZE - 1))
	{
		int			i = ((const volatile int32 *) m->hash_idx)[p];

		if (i < 0)
			return -1;
		if (m->khash[i] == h && m->slot[i].db == r->db && m->slot[i].rel == r->rel && m->slot[i].kind == r->kind &&
			m->prepared_xid[i] == r->prepared_xid && partition_key(r->kind, m->slot[i].part_id) == partition_key(r->kind, r->part_id))
			return i;
	}
}

static int
first_free(const SiftMaintShmem *m)
{
	for (int w = 0; w < SIFT_MAINT_FREE_WORDS; w++)
		if (m->free_bits[w] != 0)
			return w * 64 + pg_rightmost_one_pos64(m->free_bits[w]);
	return -1;
}

static void
slot_take(SiftMaintShmem *m, int i, uint32 h)
{
	uint32		p = h & (SIFT_MAINT_HASH_SIZE - 1);

	while (m->hash_idx[p] >= 0)
		p = (p + 1) & (SIFT_MAINT_HASH_SIZE - 1);
	m->hash_idx[p] = (int32) i;
	m->khash[i] = h;
	m->free_bits[i / 64] &= ~(UINT64CONST(1) << (i % 64));
}

/* Removes slot i from hash_idx: the entries after it in its cluster move up into the hole when their probe path crosses it */
static void
hash_remove(SiftMaintShmem *m, int i)
{
	uint32		mask = SIFT_MAINT_HASH_SIZE - 1;
	uint32		hole = m->khash[i] & mask;

	while (m->hash_idx[hole] != i)
		hole = (hole + 1) & mask;
	for (uint32 p = (hole + 1) & mask; m->hash_idx[p] >= 0; p = (p + 1) & mask)
	{
		uint32		home = m->khash[m->hash_idx[p]] & mask;

		if (((p - home) & mask) >= ((p - hole) & mask))
		{
			m->hash_idx[hole] = m->hash_idx[p];
			hole = p;
		}
	}
	m->hash_idx[hole] = -1;
}

static void
remove_active(SiftMaintShmem *m, SiftMaintSlot *s, uint16 *index, uint32 *count)
{
	index[s->active_pos] = index[--*count];
	m->slot[index[s->active_pos]].active_pos = s->active_pos;
}

void
sift_maint_dequeue(SiftMaintShmem *m, SiftMaintSlot *s)
{
	sift_maint_idx_remove(m, (int) (s - m->slot));
	m->queued_tier[s->tier]--;
	if (sift_maint_part_parallel(s->kind, s->part_id))
		m->npart_queued--;
	remove_active(m, s, m->queued, &m->nqueued);
}

void
sift_maint_unclaim(SiftMaintShmem *m, SiftMaintSlot *s)
{
	m->live[s->active_pos] = m->live[m->nclaimed - 1];
	remove_active(m, s, m->claimed, &m->nclaimed);
	m->live[m->nclaimed] = (SiftMaintLive) {0};
}

void
sift_maint_slot_free(SiftMaintShmem *m, int i)
{
	hash_remove(m, i);
	memset(&m->slot[i], 0, sizeof(SiftMaintSlot));
	m->cursor[i] = (SiftMaintCursor) {0};
	m->unsettled_horizon[i] = 0;
	m->tally[i] = (SiftMaintTally) {0};
	m->khash[i] = 0;
	m->free_bits[i / 64] |= UINT64CONST(1) << (i % 64);
}

void
sift_maint_requeue(SiftMaintShmem *m, SiftMaintSlot *s, TimestampTz not_before)
{
	int			idx = (int) (s - m->slot);

	s->state = SIFT_SLOT_QUEUED;
	s->pid = 0;
	s->rerun = 0;
	s->inherited_failures = 0;
	s->phase = SIFT_PHASE_QUEUED;
	s->not_before = Max(s->not_before, not_before);
	if (s->not_before == 0)
		s->backoff_hits = 0;
	s->active_pos = m->nqueued;
	m->queued[m->nqueued++] = idx;
	m->queued_tier[s->tier]++;
	if (sift_maint_part_parallel(s->kind, s->part_id))
		m->npart_queued++;
	sift_maint_idx_insert(m, idx);
}

/* A request the full queue refused waits in refused[] once per key; rescan_needed ensures no relation is stranded */
static void
refuse(SiftMaintShmem *m, const SiftMaintReq *r, SiftPacerTier tier, uint32 score, TimestampTz now, uint64 req_seq)
{
	sift_maint_db_mark_rescan(m, r->db);
	for (uint32 k = 0; k < m->nrefused; k++)
	{
		SiftMaintRefused *f = &m->refused[k];

		if (f->db == r->db && f->rel == r->rel && f->kind == r->kind && f->prepared_xid == r->prepared_xid &&
			partition_key(r->kind, f->part_id) == partition_key(r->kind, r->part_id))
		{
			f->req_seq = Max(f->req_seq, req_seq);
			return;
		}
	}
	if (m->nrefused == SIFT_MAINT_REFUSED)
	{
		uint32 v = 0;
		for (uint32 k = 1; k < m->nrefused; k++)
			if (m->refused[k].score < m->refused[v].score || (m->refused[k].score == m->refused[v].score && m->refused[k].refused_at < m->refused[v].refused_at))
				v = k;
		if (score < m->refused[v].score) return;
		memmove(&m->refused[v], &m->refused[v + 1], (SIFT_MAINT_REFUSED - 1 - v) * sizeof(SiftMaintRefused));
	} else m->nrefused++;
	m->refused[m->nrefused - 1] = (SiftMaintRefused) {.db = r->db,.rel = r->rel,.kind = r->kind,.tier = tier,.score = score,.part_id = r->part_id,.refused_at = now,.req_seq = req_seq,.prepared_xid = r->prepared_xid,.part_key = r->part_key};
}

static SiftMaintEnq enqueue_locked(SiftMaintShmem *m, const SiftMaintReq *r, SiftPacerTier tier, uint32 score, TimestampTz now, uint64 req_seq);

void
sift_maint_requeue_refused(SiftMaintShmem *m)
{
	while (m->nrefused > 0 && first_free(m) >= 0)
	{
		const SiftMaintRefused *f = &m->refused[--m->nrefused];
		SiftMaintReq r = {.db = f->db,.rel = f->rel,.kind = f->kind,.tier = f->tier,.part_id = f->part_id,.prepared_xid = f->prepared_xid,.part_key = f->part_key};

		(void) enqueue_locked(m, &r, (SiftPacerTier) f->tier, f->score, f->refused_at, f->req_seq);
	}
}

/* A slot that backed off until the horizon passes its mark (an unsettled deletion always waits on one): a request that has not seen the horizon pass it brings nothing new */
static bool
horizon_blocks(const SiftMaintShmem *m, int i, uint64 horizon)
{
	const SiftMaintSlot *s = &m->slot[i];
	uint64		mark = m->unsettled_horizon[i];

	return s->backed_off && (s->last_skip == SIFT_SKIP_UNSETTLED_DV || mark != 0) && (horizon == 0 || mark == 0 || horizon <= mark);
}

/* Update a slot's indexed scheduling fields (score, tier, enqueued_at, not_before), reindexing if queued. */
static void
slot_update_sched(SiftMaintShmem *m, int i, uint32 score, SiftPacerTier tier, TimestampTz enqueued_at, TimestampTz not_before)
{
	SiftMaintSlot *s = &m->slot[i];
	bool		upgrade = score > s->score;
	bool		reidx = s->state == SIFT_SLOT_QUEUED &&
		(upgrade || enqueued_at != s->enqueued_at || not_before != s->not_before);

	if (reidx)
		sift_maint_idx_remove(m, i);
	if (upgrade)
	{
		s->score = score;
		if (s->state == SIFT_SLOT_QUEUED)
		{
			m->queued_tier[s->tier]--;
			m->queued_tier[tier]++;
		}
		s->tier = tier;
		m->stats.upgraded++;
	}
	s->enqueued_at = enqueued_at;
	s->not_before = not_before;
	if (reidx)
		sift_maint_idx_insert(m, i);
}

static void
collapse_slot_to_whole(SiftMaintShmem *m, int i)
{
	SiftMaintSlot *s = &m->slot[i];
	SiftMaintReq r0 = {.db = s->db,.rel = s->rel,.kind = s->kind,.prepared_xid = m->prepared_xid[i]};
	uint32		h0 = key_hash(&r0);
	int			j = find(m, h0, &r0);

	if (j >= 0)
	{
		SiftMaintSlot *d = &m->slot[j];
		bool		d_queued = d->state == SIFT_SLOT_QUEUED;

		slot_update_sched(m, j, s->score, (SiftPacerTier) s->tier,
						  Min(d->enqueued_at, s->enqueued_at),
						  Max(d->not_before, s->not_before));
		m->first_due[j] = Min(m->first_due[j], m->first_due[i]);
		m->slot_seq[j] = Max(m->slot_seq[j], m->slot_seq[i]);
		d->failures = Max(d->failures, s->failures);
		d->rerun |= !d_queued;
		if (!d_queued)
			d->inherited_failures = Max(d->inherited_failures, s->failures);
		sift_maint_cursor_coalesce(d, &m->cursor[j]);
		sift_maint_dequeue(m, s);
		sift_maint_slot_free(m, i);
		m->stats.coalesced++;
	}
	else
	{
		hash_remove(m, i);
		s->part_id = 0;
		slot_take(m, i, h0);
		m->npart_queued--;
	}
}

static void
collapse_parallel(SiftMaintShmem *m)
{
	for (int at = (int) m->nqueued - 1; at >= 0 && m->npart_queued > 0; at--)
	{
		int			i = m->queued[at];

		if (sift_maint_part_parallel(m->slot[i].kind, m->slot[i].part_id) && m->cursor[i].compact == 0)
			collapse_slot_to_whole(m, i);
	}
}

static void
collapse_compact_l2_rel(SiftMaintShmem *m, Oid db, Oid rel, TransactionId xid)
{
	uint32		rb = sift_maint_rel_bucket(db, rel);

	for (uint32 step = 0, lim = m->nqueued; step < lim; step++)
	{
		int			victim = -1;

		for (int slot = m->rel_head[rb]; slot >= 0; slot = m->slot[slot].rel_next)
		{
			const SiftMaintSlot *s = &m->slot[slot];

			if (s->db == db && s->rel == rel && s->kind == SIFT_MK_COMPACT_L2 &&
				s->state == SIFT_SLOT_QUEUED && s->part_id != 0 &&
				m->cursor[slot].compact == 0 && m->prepared_xid[slot] == xid)
			{
				victim = slot;
				break;
			}
		}
		if (victim < 0)
			break;
		collapse_slot_to_whole(m, victim);
	}
}

#ifdef SIFT_TESTING
static bool
watched(const SiftMaintShmem *m, const SiftMaintSlot *s)
{
	const SiftMaintTestWatch *w = &m->test_watch;

	return s->db == w->db && s->rel == w->rel && (w->kind == SIFT_MK_N || s->kind == w->kind);
}
#endif

static SiftMaintEnq
enqueue_locked(SiftMaintShmem *m, const SiftMaintReq *r, SiftPacerTier tier, uint32 score, TimestampTz now, uint64 req_seq)
{
	SiftMaintReq eff = *r;
	uint32		h;
	int			i;
	SiftMaintEnq res = SIFT_ENQ_QUEUED;
	SiftMaintSlot *s;

	if (eff.kind == SIFT_MK_COMPACT_PART)
		for (int slot = m->rel_head[sift_maint_rel_bucket(eff.db, eff.rel)], next; slot >= 0; slot = next)
		{
			s = &m->slot[slot];
			next = s->rel_next;
			if (s->db == eff.db && s->rel == eff.rel && s->kind == SIFT_MK_COMPACT_L2 &&
				s->state == SIFT_SLOT_QUEUED && m->cursor[slot].compact == 0 &&
				(s->part_id == eff.part_id || s->part_id == 0 || eff.part_id == 0))
			{
				sift_maint_dequeue(m, s);
				sift_maint_slot_free(m, slot);
			}
		}
	if (m->nqueued + m->nclaimed >= SIFT_MAINT_COALESCE_OCCUPANCY)
	{
		if (m->npart_queued > 0)
			collapse_parallel(m);
		if (sift_maint_part_parallel(eff.kind, eff.part_id))
			eff.part_id = 0;
	}
	h = key_hash(&eff);
	i = find(m, h, &eff);
	if (i < 0 && sift_maint_part_parallel(eff.kind, eff.part_id))
	{
		SiftMaintReq r0 = {.db = eff.db,.rel = eff.rel,.kind = eff.kind,.prepared_xid = eff.prepared_xid};

		if ((i = find(m, key_hash(&r0), &r0)) >= 0)
			eff.part_id = 0;
	}
	if (i < 0 && eff.kind == SIFT_MK_COMPACT_L2 && eff.part_id != 0)
	{
		uint32		n = 0;

		for (int slot = m->rel_head[sift_maint_rel_bucket(eff.db, eff.rel)]; slot >= 0; slot = m->slot[slot].rel_next)
			n += m->slot[slot].db == eff.db && m->slot[slot].rel == eff.rel &&
				m->slot[slot].kind == SIFT_MK_COMPACT_L2 && m->slot[slot].state == SIFT_SLOT_QUEUED &&
				m->slot[slot].part_id != 0 && m->prepared_xid[slot] == eff.prepared_xid;
		if (n >= SIFT_MAINT_COMPACT_L2_REL_CAP)
		{
			collapse_compact_l2_rel(m, eff.db, eff.rel, eff.prepared_xid);
			eff.part_id = 0;
			h = key_hash(&eff);
			i = find(m, h, &eff);
		}
	}
	if (i >= 0)
	{
		bool		tier_up,
					unsettled_wait,
					delay_tightened = false;
		TimestampTz not_before;

		s = &m->slot[i];
		if (eff.kind == SIFT_MK_DERIVED_REFRESH)
		{
			const uint32 prev_delay_ms = m->part_key[i].refresh.delay_ms;

			eff.part_key.refresh = sift_maint_refresh_merge(m->part_key[i].refresh, eff.part_key.refresh);
			delay_tightened = eff.part_key.refresh.delay_ms < prev_delay_ms;
			m->part_key[i] = eff.part_key;
			eff.wake_backoff |= sift_maint_refresh_ready(eff.part_key.refresh);
			score = s->quanta == 0 ? sift_maint_request_score(m, &eff, tier) : sift_maint_score(tier, 0);
		}
		m->slot_seq[i] = Max(m->slot_seq[i], req_seq);
		m->stats.coalesced++;
		m->tally[i].coalesced++;
		tier_up = score > s->score && tier < (SiftPacerTier) s->tier;
		unsettled_wait = horizon_blocks(m, i, eff.horizon) &&
			score <= s->score && s->part_id == eff.part_id;
		res = tier_up ? SIFT_ENQ_UPGRADED : SIFT_ENQ_COALESCED;
		if (s->part_id != eff.part_id)
			s->part_id = 0;
		not_before = s->not_before;
		if (s->state == SIFT_SLOT_QUEUED && not_before > now && s->failures == 0)
		{
			if ((tier_up || eff.wake_backoff) && !(s->kind == SIFT_MK_DERIVED_REFRESH && s->backed_off) && !unsettled_wait)
			{
				/* A higher-tier upgrade or non-failure wake supersedes a defer/busy timer. */
				not_before = 0;
				s->backoff_hits = 0;
				res = SIFT_ENQ_UPGRADED;
			}
			else if (s->kind == SIFT_MK_DERIVED_REFRESH && !s->backed_off && delay_tightened)
			{
				const TimestampTz deb = sift_maint_refresh_debounce(eff.part_key.refresh, now);

				if (deb < not_before)
				{
					not_before = deb;
					res = SIFT_ENQ_UPGRADED;
				}
			}
			else if (sift_maint_is_l0_drain((SiftMaintKind) s->kind))
			{
				s->backoff_hits++;
				if (s->backoff_hits >= SIFT_MAINT_L0_WATCHDOG_HITS)
				{
					not_before = 0;
					s->backoff_hits = 0;
					res = SIFT_ENQ_UPGRADED;
				}
			}
		}
		else if (s->state == SIFT_SLOT_QUEUED && not_before <= now)
		{
			not_before = 0;
			s->backoff_hits = 0;
		}
		if (eff.not_before > not_before && !tier_up && !eff.wake_backoff &&
			(s->state == SIFT_SLOT_CLAIMED || s->state == SIFT_SLOT_QUEUED))
			not_before = eff.not_before;
		slot_update_sched(m, i, score, tier, s->enqueued_at, not_before);
		s->rerun = s->state == SIFT_SLOT_CLAIMED;
		sift_maint_cursor_coalesce(s, &m->cursor[i]);
		return res;
	}
	if (m->nqueued + m->nclaimed == SIFT_MAINT_SLOTS)
	{
		if ((i = sift_maint_evict_victim(m, score)) < 0)
		{
			m->stats.overflowed++;
			refuse(m, &eff, tier, score, now, req_seq);
			return SIFT_ENQ_FULL;
		}
		sift_maint_db_mark_rescan(m, m->slot[i].db);
		sift_maint_dequeue(m, &m->slot[i]);
		sift_maint_slot_free(m, i);
		m->stats.evicted++;
		res = SIFT_ENQ_EVICTED;
	}
	else
		i = first_free(m);
	s = &m->slot[i];
	slot_take(m, i, h);
	m->slot_seq[i] = req_seq;
	m->prepared_xid[i] = eff.prepared_xid;
	m->part_key[i] = eff.part_key;
	s->db = eff.db;
	s->rel = eff.rel;
	s->kind = eff.kind;
	s->tier = tier;
	s->score = score;
	s->part_id = eff.part_id;
	s->enqueued_at = m->first_due[i] = now;
	sift_maint_requeue(m, s, eff.wake_backoff ? 0 : Max(eff.not_before, sift_maint_debounce(m, s, now)));
	m->stats.enqueued++;
#ifdef SIFT_TESTING
	if (watched(m, s))
		m->test_watch.enqueued++;
#endif
	return res;
}

/*
 * Outside a VACUUM hold, an already covered request can join the queue without changing it. During a hold, stamp it under the lock so an older sweep cannot retire it.
 */
static bool
covered(SiftMaintShmem *m, const SiftMaintReq *r, uint32 score, TimestampTz now)
{
	uint32		seq = pg_atomic_read_u32(&m->seq);
	bool		hit = false;
	int			i;

	if (seq & 1)
		return false;
	pg_read_barrier();
	if (sift_maint_rel_held(m, r->db, r->rel))
		return false;
	i = find(m, key_hash(r), r);
	if (i < 0 && sift_maint_part_parallel(r->kind, r->part_id))
	{
		SiftMaintReq r0 = {.db = r->db,.rel = r->rel,.kind = r->kind,.prepared_xid = r->prepared_xid};

		i = find(m, key_hash(&r0), &r0);
	}
	if (i >= 0)
	{
		const SiftMaintSlot *s = &m->slot[i];
		bool		unsettled_wait = horizon_blocks(m, i, r->horizon);

		hit = !m->cursor[i].active && (s->state == SIFT_SLOT_QUEUED || (s->state == SIFT_SLOT_CLAIMED && s->rerun)) &&
			s->score >= score && (s->part_id == 0 || s->part_id == r->part_id) &&
			r->not_before <= s->not_before &&
			(((!r->wake_backoff || unsettled_wait) && !sift_maint_is_l0_drain(r->kind)) || s->not_before <= now);
	}
	pg_read_barrier();
	if (!hit || pg_atomic_read_u32(&m->seq) != seq)
		return false;
	pg_atomic_fetch_add_u64(&m->coalesced[sift_shm_my_procno() % SIFT_MAINT_COALESCED_SHARDS].n, 1);
	return true;
}

SiftMaintEnq
sift_maint_enqueue(SiftMaintShmem *m, const SiftMaintHost *host, const SiftMaintReq *req)
{
	SiftPacerTier tier = sift_maint_request_tier(req);
	TimestampTz now = host->now();
	SiftMaintEnq res;
	uint32		score;

	if (m == NULL)
		return SIFT_ENQ_UNAVAILABLE;
	sift_maint_heat_decay_due(m, now);
	score = sift_maint_request_score(m, req, tier);
	if (req->kind != SIFT_MK_DERIVED_REFRESH && covered(m, req, score, now))
		return SIFT_ENQ_COALESCED;
	sift_maint_begin(m);
	res = enqueue_locked(m, req, tier, score, now, ++m->req_seq);
	sift_maint_end(m);
	return res;
}

static int
worker_for(const SiftMaintShmem *m, Oid db)
{
	for (int w = 0; w < SIFT_MAINT_MAX_WORKERS; w++)
		if (m->worker[w].state != 0 && m->worker[w].db == db)
			return w;
	return -1;
}

static bool
db_tier_queued(const SiftMaintShmem *m, Oid db, SiftPacerTier tier)
{
	int			d = sift_maint_db_dir_find(m, db);

	return d >= 0 && m->db_dir[d].tier_count[tier] > 0;
}

static bool
claim_next(SiftMaintShmem *m, const SiftMaintHost *host, Oid db, bool allow_cold, bool pace, SiftMaintClaim *out)
{
	TimestampTz now = host->now();
	SiftMaintSlot *s;
	SiftMaintDeferDbs defer = {0};
	int			i;

	sift_shm_lock(&m->lock);
	if (pace && (pg_atomic_read_u32(&m->max_workers) == 0 ||
				 m->nclaimed >= pg_atomic_read_u32(&m->max_workers) ||
				 sift_maint_workers_taken(m) > (int) pg_atomic_read_u32(&m->max_workers)))
	{
		sift_shm_unlock(&m->lock);
		return false;
	}
	i = sift_maint_pick_paced(m, host, db, allow_cold, now, PICK_BEST, false, true, pace ? &defer : NULL, true);
	if (i < 0)
	{
		sift_shm_unlock(&m->lock);
		return false;
	}
	pg_atomic_fetch_add_u32(&m->seq, 1);
	pg_write_barrier();
	s = &m->slot[i];
	s->state = SIFT_SLOT_CLAIMED;
	s->pid = host->self_pid();
	s->gen = ++m->next_gen;
	s->claimed_at = now;
	if (s->kind == SIFT_MK_DERIVED_REFRESH)
		m->part_key[i].refresh = sift_maint_refresh_claimed(m->part_key[i].refresh);
	s->phase = SIFT_PHASE_SCAN;
	s->last_skip = SIFT_SKIP_NONE;
	sift_maint_dequeue(m, s);
	s->not_before = 0;
	m->unsettled_horizon[i] = 0;
	s->active_pos = m->nclaimed;
	m->live[m->nclaimed] = (SiftMaintLive) {0};
	m->live[m->nclaimed].pool = sift_maint_pool_for_slot(m, s, (int) pg_atomic_read_u32(&m->max_workers), now);
	m->claimed[m->nclaimed++] = i;
	m->claim_seq++;
	m->stats.claimed++;
	m->tally[i].claims++;
#ifdef SIFT_TESTING
	if (watched(m, s))
		sift_maint_test_watch_attempt(&m->test_watch, s->part_id);
#endif
	*out = (SiftMaintClaim) {i, s->gen, s->db, s->rel, (SiftMaintKind) s->kind, (SiftPacerTier) s->tier, s->part_id, s->score,
		s->failures, s->enqueued_at, m->prepared_xid[i], m->cursor[i], m->part_key[i],
		s->done, s->total, s->bytes_written, s->quanta, m->first_due[i]};
	const bool	tier_drained = m->queued_tier[s->tier] == 0 || !db_tier_queued(m, s->db, (SiftPacerTier) s->tier);
	sift_maint_end(m);
	if (tier_drained && host->clear_starved != NULL)
		host->clear_starved(out->tier, out->db, now);
	return true;
}
bool sift_maint_claim(SiftMaintShmem *m, const SiftMaintHost *host, Oid db, bool allow_cold, SiftMaintClaim *out) { return claim_next(m, host, db, allow_cold, false, out); }
static bool owns(const SiftMaintSlot *s, const SiftMaintClaim *c, int pid) { return s->state == SIFT_SLOT_CLAIMED && s->gen == c->gen && s->pid == pid; }

bool
sift_maint_complete(SiftMaintShmem *m, const SiftMaintHost *host, const SiftMaintClaim *claim, SiftMaintStep result)
{
	TimestampTz now = host->now();
	TimestampTz not_before = 0;
	SiftMaintSlot *s = &m->slot[claim->slot];
	int			wakes[SIFT_MAINT_REL_HOLDS], nwake;
	uint64		wal_bytes;
	bool		requeue = true;

	sift_maint_begin(m);
	if (!owns(s, claim, host->self_pid()))
	{
		sift_maint_end(m);
		return false;
	}
	nwake = sift_maint_rel_hold_wakes(m, s->db, s->rel, wakes);
	wal_bytes = m->live[s->active_pos % SIFT_MAINT_MAX_WORKERS].wal_bytes;
	if (result == SIFT_MSTEP_DONE || result == SIFT_MSTEP_MORE)
	{
		const SiftMaintLive *lv = &m->live[s->active_pos % SIFT_MAINT_MAX_WORKERS];
		uint64		cum_done = s->done + lv->done;
		uint64		cum_total = lv->total > 0 ? Max(s->total, s->done + lv->total) : s->total;

		s->done = cum_done;
		s->total = cum_total > 0 ? Max(cum_total, s->done) : 0;
		s->bytes_written += lv->bytes_written;
	}
	sift_maint_unclaim(m, s);
	if (result == SIFT_MSTEP_FAILED && sift_maint_skip_is_transient((SiftMaintSkip) s->last_skip))
		result = s->last_skip == SIFT_SKIP_LOCK_BUSY ? SIFT_MSTEP_BUSY : SIFT_MSTEP_DEFERRED;
	s->backed_off = result == SIFT_MSTEP_BUSY || result == SIFT_MSTEP_DEFERRED;
	sift_maint_tally_end(m, claim->slot, result, wal_bytes);
	switch (result)
	{
		case SIFT_MSTEP_DONE:
		case SIFT_MSTEP_MORE:
			if (result == SIFT_MSTEP_DONE &&
				(s->kind == SIFT_MK_MERGE_PART || s->kind == SIFT_MK_SCOPE_REFRESH || s->kind == SIFT_MK_TAIL_SHRINK || s->kind == SIFT_MK_DERIVED_REFRESH))
				*sift_maint_recent(m, s->db, s->rel, s->kind) = (SiftMaintRecent) {s->db, s->rel, now, s->kind, s->last_skip};
			m->stats.completed++;
			s->crashes = 0;
			s->failures = s->inherited_failures;
			s->enqueued_at = now;
			sift_maint_note_derived_step(m, s, result);
			if (s->kind != SIFT_MK_DERIVED_REFRESH)
				s->quanta = result == SIFT_MSTEP_MORE ? Min(s->quanta + 1, UINT8_MAX) : 0;
			requeue = result == SIFT_MSTEP_MORE || (s->rerun && s->last_skip != SIFT_SKIP_STANDBY_STREAM);
			if (result == SIFT_MSTEP_DONE && requeue)
			{
				m->tally[claim->slot].reruns++;
				s->done = s->total = s->bytes_written = 0;
				m->first_due[claim->slot] = now;
			}
			not_before = result == SIFT_MSTEP_DONE ? sift_maint_debounce(m, s, now) : 0;
			break;
		case SIFT_MSTEP_BUSY:
			not_before = now + SIFT_MAINT_BUSY_US;
			break;
		case SIFT_MSTEP_DEFERRED:
			not_before = now + (s->last_skip == SIFT_SKIP_PACER_OLTP ? SIFT_MAINT_BUSY_US : SIFT_MAINT_DEFER_US);
			break;
		case SIFT_MSTEP_FAILED:
			s->failures++;
			not_before = now + sift_maint_kind_backoff_us(m, (SiftMaintKind) s->kind, s->failures);
			break;
		case SIFT_MSTEP_GONE:
			m->stats.completed++;
			requeue = false;
			break;
	}
	if (!requeue && result == SIFT_MSTEP_GONE)
		for (int i = 0; i < SIFT_MAINT_JOB_ERRS; i++)
			if (m->job_errs[i].sqlstate != 0 && m->job_errs[i].db == s->db && m->job_errs[i].rel == s->rel && m->job_errs[i].kind == s->kind)
				memset(&m->job_errs[i], 0, sizeof(m->job_errs[i]));
	if (requeue)
		sift_maint_requeue(m, s, not_before);
	else
		sift_maint_slot_free(m, claim->slot);
	sift_maint_requeue_refused(m);
	sift_maint_end(m);
	if (host->wake != NULL)
		for (int k = 0; k < nwake; k++)
			host->wake(wakes[k]);
	return true;
}

/* A request of another database has waited SIFT_MAINT_STARVED_NAPS naps without a worker (waited: no wait at all, for a worker that has nothing to do): the worker that serves db leaves and the next one goes to that database */
static bool
other_db_waits(SiftMaintShmem *m, const SiftMaintHost *host, Oid db, PickMode mode)
{
	TimestampTz now = host->now();
	SiftMaintDeferDbs defer = {0};
	bool		waits;

	sift_shm_lock(&m->lock);
	waits = sift_maint_pick_paced(m, host, db, true, now, mode, false, false, &defer, false) >= 0;
	sift_shm_unlock(&m->lock);
	return waits;
}

int
sift_maint_run(SiftMaintShmem *m, const SiftMaintHost *host, Oid db, int max_steps, SiftMaintStepFn step, void *arg, bool *yielded)
{
	SiftMaintClaim c;
	int			n = 0;
	TimestampTz next_check = 0;

	*yielded = false;
	while (n < max_steps && !*yielded && claim_next(m, host, db, true, true, &c))
	{
		TimestampTz now;

		sift_maint_complete(m, host, &c, step(&c, arg));
		if (host->pace != NULL)
			host->pace(c.tier);
		now = host->now();
		*yielded = host->should_yield(c.tier, now);
		if (!*yielded && now >= next_check)
		{
			*yielded = other_db_waits(m, host, db, PICK_STARVED);
			next_check = now + SIFT_MAINT_YIELD_CHECK_US;
		}
		n++;
	}
	if (n == 0)
		*yielded = other_db_waits(m, host, InvalidOid, PICK_UNSERVED);
	return n;
}

/* A reservation given back: its slot may have been reaped and reserved again meanwhile, when the caller held no lock */
static void ticket_free_locked(SiftMaintShmem *m, SiftMaintTicket t) { if (m->worker[t.worker].state == 1 && m->worker[t.worker].gen == t.gen) sift_maint_worker_free(m, t.worker); }

static SiftMaintTicket
reserve_locked(SiftMaintShmem *m, Oid db, SiftPacerTier tier, TimestampTz now, int effective_max, SiftMaintPool pool)
{
	int			limit = Min(effective_max, (int) pg_atomic_read_u32(&m->max_workers));

	if (pg_atomic_read_u32(&m->incompatible) || !sift_maint_pool_has_slot(m, limit, pool) ||
		(pool == SIFT_MPOOL_HEAVY && tier > SIFT_TIER_P1 && limit >= 2 && sift_maint_workers_taken(m) >= limit - 1))
		return (SiftMaintTicket) {-1};
	for (int w = 0; w < SIFT_MAINT_MAX_WORKERS; w++)
	{
		if (m->worker[w].state != 0)
			continue;
		m->worker[w] = (SiftMaintWorkerSlot) {.state = 1, .pool = (uint8) pool, .gen = m->worker[w].gen + 1, .db = db, .lease_until = now + SIFT_MAINT_LEASE_US};
		pg_atomic_fetch_add_u32(&m->active_workers, 1);
		return (SiftMaintTicket) {w, m->worker[w].gen, (uint8) pool};
	}
	return (SiftMaintTicket) {-1};
}

/*
 * The workers of the other pool count against the same sift.max_maint_workers. Each pool takes its slot and then reads the count of the other, so of two that take theirs together at least
 * one sees both and gives its own back: the limit is never passed, even for a moment. The caller holds no lock of the table
 */
static bool
reserve_over_shared_limit(SiftMaintShmem *m, const SiftMaintHost *host, SiftMaintTicket t)
{
	bool		over = (int) pg_atomic_read_u32(&m->active_workers) + (host->other_workers != NULL ? host->other_workers() : 0) > (int) pg_atomic_read_u32(&m->max_workers);

	if (over)
	{
		sift_maint_begin(m);
		ticket_free_locked(m, t);
		sift_maint_end(m);
	}
	return over;
}

static int effective_max_of(SiftMaintShmem *m, const SiftMaintHost *host) { return host->effective_max != NULL ? host->effective_max(m) : (int) pg_atomic_read_u32(&m->max_workers); }

SiftMaintTicket
sift_maint_worker_reserve(SiftMaintShmem *m, const SiftMaintHost *host, Oid db, SiftPacerTier tier)
{
	TimestampTz now = host->now();
	int			cap = effective_max_of(m, host);
	SiftMaintTicket t;

	sift_maint_begin(m);
	t = reserve_locked(m, db, tier, now, cap, sift_maint_pool_of_tier(tier));
	sift_maint_end(m);
	return t.worker >= 0 && reserve_over_shared_limit(m, host, t) ? (SiftMaintTicket) {-1} : t;
}

bool
sift_maint_spawn_reserved(SiftMaintShmem *m, const SiftMaintHost *host, Oid db, SiftMaintTicket t)
{
	bool		ok = host->spawn(db, t);

	sift_maint_begin(m);
	if (!ok)
		ticket_free_locked(m, t);
	m->stats.spawned += ok;
	m->stats.spawn_failed += !ok;
	sift_maint_end(m);
	return ok;
}

SiftMaintKick sift_maint_kick(SiftMaintShmem *m, const SiftMaintHost *host) { return sift_maint_kick_but(m, host, InvalidOid); }

SiftMaintKick
sift_maint_kick_but(SiftMaintShmem *m, const SiftMaintHost *host, Oid skip)
{
	TimestampTz now = host->now();
	SiftMaintDeferDbs defer = {.skip = skip};
	bool		busy = false, rescan = false, lower_claimed = false, chosen_incr = false;
	SiftPacerTier tier = SIFT_TIER_P0;
	SiftMaintKick res = SIFT_KICK_WOKE;
	Oid			db = InvalidOid, p0_blocked;
	SiftMaintTicket t = {-1};
	int			i, j = -1, cap, self_pid = host->self_pid(), nwake = 0, wake[SIFT_MAINT_MAX_WORKERS];
#ifdef SIFT_TESTING
	int			self_w = -1;
#endif

	if (sift_maint_worker_starts_blocked(m))
		return SIFT_KICK_NONE;
	sift_maint_reap_due(m, host, now);
	sift_shm_lock_shared(&m->lock);
	i = sift_maint_pick_paced(m, host, InvalidOid, true, now, PICK_BEST, true, true, &defer, false);
	p0_blocked = sift_maint_p0_blocked_by_lower(m, now);
	if (i < 0)
	{
		if (m->rescan_needed && m->nrefused == 0 && m->nqueued + m->nclaimed < SIFT_MAINT_COALESCE_OCCUPANCY &&
			OidIsValid(db = sift_maint_db_rescan_next(m, now, skip)))
		{
			tier = SIFT_TIER_P3;
			rescan = true;
		}
		else
		{
			res = defer.n > 0 ? SIFT_KICK_DEFERRED : SIFT_KICK_NONE;
			sift_shm_unlock(&m->lock);
			if (OidIsValid(p0_blocked))
				host->note_starved(SIFT_TIER_P0, p0_blocked, now);
			return res;
		}
	}
#ifdef SIFT_TESTING
	self_w = sift_maint_worker_by_pid(m, self_pid);
#endif
	if (!rescan)
		nwake = sift_maint_collect_wakes(m, m->slot[i].db, skip, self_pid, wake);
	if (!rescan)
	{
		Oid			best_db = m->slot[i].db;
		SiftPacerTier best_tier = (SiftPacerTier) m->slot[i].tier;
		int			mw = (int) pg_atomic_read_u32(&m->max_workers);
		bool		unserved_cold = mw < 2 || sift_maint_workers_taken(m) + 1 < mw;
		bool		turn = (m->spawn_seq + 1) % SIFT_MAINT_FAIR_EVERY == 0 &&
			(j = sift_maint_pick_paced(m, host, best_db, true, now, PICK_STARVED, true, true, &defer, false)) >= 0;

		int			chosen = -1;

		if (!turn)
			j = sift_maint_pick_paced(m, host, InvalidOid, unserved_cold, now, PICK_UNSERVED, true, true, &defer, false);
		if (j >= 0 && (turn || best_tier > SIFT_TIER_P0 || m->slot[j].tier == SIFT_TIER_P0))
			chosen = j;
		else if (best_db != skip && sift_maint_needs_worker(m, best_db, !sift_maint_defer_has(&defer, best_db), now))
		{
			j = 0; busy = true; chosen = i;
		}
		else if (j >= 0)
			chosen = j;
		else if (best_tier == SIFT_TIER_P0 && sift_maint_has_lower_claim(m, SIFT_TIER_P0))
			p0_blocked = best_db;
		if (chosen >= 0)
		{
			db = m->slot[chosen].db; tier = (SiftPacerTier) m->slot[chosen].tier;
			chosen_incr = sift_maint_slot_is_derived_incr(m, &m->slot[chosen]);
		}
		if ((chosen < 0 || (tier > SIFT_TIER_P0 && !chosen_incr)) &&
			!sift_maint_pool_has_slot(m, mw, SIFT_MPOOL_HEAVY) &&
			sift_maint_can_borrow_fast(m, mw, now) &&
			sift_maint_pool_has_slot(m, mw, SIFT_MPOOL_FAST))
		{
			int			di = sift_maint_pick_derived_incr(m, now, &defer);

			if (di >= 0 && (worker_for(m, m->slot[di].db) < 0 ||
							sift_maint_needs_worker(m, m->slot[di].db, !sift_maint_defer_has(&defer, m->slot[di].db), now)))
			{
				chosen = di;
				j = di;
				db = m->slot[di].db;
				tier = (SiftPacerTier) m->slot[di].tier;
				chosen_incr = true;
				busy = worker_for(m, db) >= 0;
			}
		}
	}
	bool		has_worker = busy || (!rescan && j >= 0 && worker_for(m, db) >= 0);

	sift_shm_unlock(&m->lock);
	if (rescan || j >= 0)
	{
		bool		db_deferred = !rescan && (sift_maint_defer_has(&defer, db) || (has_worker && host->defer_cold != NULL && host->defer_cold(db)));

		cap = effective_max_of(m, host);
		sift_maint_begin(m);
		lower_claimed = sift_maint_has_lower_claim(m, tier);
		if (rescan)
			res = (!m->rescan_needed || worker_for(m, db) >= 0) ? SIFT_KICK_NONE : (t = reserve_locked(m, db, tier, now, cap, SIFT_MPOOL_HEAVY)).worker >= 0 ? SIFT_KICK_SPAWNED : SIFT_KICK_NOSLOT;
		else
		{
			SiftMaintPool pool = sift_maint_kick_pool(m, tier, chosen_incr, cap, now);
			bool		need = sift_maint_needs_worker(m, db, !db_deferred, now) ||
				(pool == SIFT_MPOOL_FAST && tier == SIFT_TIER_P0 && !db_deferred && sift_maint_pool_needs_fast(m, db, now));

			res = !need ? SIFT_KICK_WOKE : (t = reserve_locked(m, db, tier, now, cap, pool)).worker >= 0 ? SIFT_KICK_SPAWNED : SIFT_KICK_NOSLOT;
		}
		m->spawn_seq += res == SIFT_KICK_SPAWNED;
		sift_maint_end(m);
	}
	if (res == SIFT_KICK_SPAWNED && reserve_over_shared_limit(m, host, t))
		res = SIFT_KICK_NOSLOT;
	for (int w = 0; w < nwake; w++)
	{
#ifdef SIFT_TESTING
		if (self_w >= 0)
			pg_atomic_fetch_add_u64(wake[w] == m->worker[self_w].procno ? &m->test_watch.self_wakes : &m->test_watch.peer_wakes, 1);
#endif
		host->wake(wake[w]);
	}
	if (OidIsValid(p0_blocked))
		host->note_starved(SIFT_TIER_P0, p0_blocked, now);
	if (res == SIFT_KICK_NOSLOT)
	{
		if (!busy || (tier == SIFT_TIER_P0 && lower_claimed))
			host->note_starved(tier, db, now);
		return busy ? SIFT_KICK_WOKE : SIFT_KICK_NOSLOT;
	}
	if (res != SIFT_KICK_SPAWNED || sift_maint_spawn_reserved(m, host, db, t))
		return res;
	if (!busy || (tier == SIFT_TIER_P0 && lower_claimed))
		host->note_starved(tier, db, now);
	return busy ? SIFT_KICK_WOKE : SIFT_KICK_NOSLOT;
}

SiftMaintEnq
sift_maint_request(SiftMaintShmem *m, const SiftMaintHost *host, SiftMaintMode mode, const SiftMaintReq *req)
{
	SiftMaintEnq res = sift_maint_enqueue(m, host, req);

	if (mode >= SIFT_MAINT_MODE_DYNAMIC && res != SIFT_ENQ_UNAVAILABLE &&
		(mode == SIFT_MAINT_MODE_DYNAMIC || res != SIFT_ENQ_COALESCED))
		sift_maint_dispatch(m, host, mode, InvalidOid);
	return res;
}
