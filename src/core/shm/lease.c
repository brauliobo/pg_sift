/*
 * core/shm/lease.c - the leases of a writer of a relation: the numbers and the metadata pages it takes from Block 0 in advance (core/shm/lease.h), and the slots that hold back the vacuum of the
 * virtual blocks a backend still fills (core/shm/manifest.h).
 *
 * A slot of the table is claimed by a compare-and-swap of its seq from even to odd, written, and published by the next even value. Whoever uses a slot notes the seq it found it at and
 * looks at it again after the compare-and-swap that takes its number: a slot that was given to another relation in between makes the use void (the numbers it took are lost, which costs nothing),
 * and the pages of the pool are taken by a compare-and-swap of a word that carries the claim of the slot, so that a page of another relation is never taken. The one lock of a slot is held by
 * whoever asks Block 0 for a chunk and by whoever claims the slot, so a chunk is never written into the slot of another relation.
 */
#include "postgres.h"

#include "common/hashfn.h"
#include "miscadmin.h"
#include "port/pg_bitutils.h"
#include "storage/ipc.h"
#include "storage/proc.h"
#include "utils/timestamp.h"

#include "core/shm/dsmreg.h"
#include "core/dispatch.h"
#include "core/shm/budget.h"
#include "core/shm/lease.h"
#include "core/shm/lease_int.h"
#include "core/shm/lease_retired.h"
#include "core/shm/lease_slot.h"
#include "core/shm/manifest_int.h"
#include "core/shm/port.h"
#include "core/shm/tid_dyn.h"

StaticAssertDecl(SIFT_TID_SHARDS == SIFT_TID_DYN_SHARDS, "inline and dynamic TID lease shard counts must match");

uint32
sift_lease_slot_count(int max_backends)
{
	return max_backends <= 256 ? SIFT_LEASE_SLOTS :
		pg_nextpower2_32(Min((uint32) max_backends * 16U, SIFT_LEASE_SCALE_CAP));
}

static inline uint32 configured_lease_slots(void)
{
#ifdef SIFT_S49_STANDALONE
	return SIFT_LEASE_SLOTS;
#else
	return sift_lease_slot_count(MaxBackends);
#endif
}

static inline SiftMetaLeaseSlot *lease_slot_at(SiftMetaLeaseTable *t, uint32 idx) { return idx < SIFT_LEASE_SLOTS ? &t->slot[idx] : &t->extra[idx - SIFT_LEASE_SLOTS]; }
static inline Size lease_table_bytes(uint32 nslots) { return sizeof(SiftMetaLeaseTable) + (Size) (nslots - SIFT_LEASE_SLOTS) * sizeof(SiftMetaLeaseSlot); }

static SiftMetaLeaseTable *lease_table;
static bool lease_tried;
static SiftMetaLeaseSlot *filling_slot;
static uint64 filling_seq;
static bool fill_exit_registered;

static SiftMetaLeaseTable *
table_base(void *raw)
{
	return (SiftMetaLeaseTable *) TYPEALIGN(PG_CACHE_LINE_SIZE, raw);
}

static void
table_init(SIFT_DSM_INIT_ARGS)
{
	SiftMetaLeaseTable *t = table_base(ptr);
	uint32		nslots = configured_lease_slots();

	memset(t, 0, lease_table_bytes(nslots));
	t->tranche = sift_tranche_new(LEASE_TRANCHE);
	t->nslots = nslots;
	LWLockInitialize(&t->claim_lock, t->tranche);
	for (uint32 i = 0; i < SIFT_LEASE_CLAIM_SHARDS; i++)
		LWLockInitialize(&t->claim[i].lock, t->tranche);
	sift_retired_pool_init(&t->retired, t->tranche);
	LWLockInitialize(&t->tid_idx.unleased_lock, t->tranche);
	pg_atomic_init_u32(&t->tid_idx.unleased_total, 0);
	pg_atomic_init_u32(&t->tid_idx.unleased_overflow, 0);
	for (int i = 0; i < SIFT_TID_SHARDS; i++)
		pg_atomic_init_u32(&t->tid_idx.overflow[i], 0);
	for (int i = 0; i < SIFT_SHM_TID_LEASES; i++)
		pg_atomic_init_u32(&t->tid_idx.home_shard[i], 0);
	for (uint32 i = 0; i < nslots; i++)
	{
		SiftMetaLeaseSlot *s = lease_slot_at(t, i);

		LWLockInitialize(&s->lock, t->tranche);
		pg_atomic_init_u64(&s->seq, 0);
		pg_atomic_init_u64(&s->tick, 0);
		pg_atomic_init_u64(&s->gen_cur, 0);
		pg_atomic_init_u64(&s->gen_end, 0);
		pg_atomic_init_u64(&s->vb_cur, 0);
		pg_atomic_init_u64(&s->vb_end, 0);
		pg_atomic_init_u64(&s->pool.word, 0);
		pg_atomic_init_u32(&s->pool.filling, 0);
		for (int p = 0; p < SIFT_LEASE_PAGES; p++)
			pg_atomic_init_u32(&s->pool.page[p], 0);
	}
}

static SiftMetaLeaseTable *
lease_registry(void)
{
	if (lease_table == NULL && !lease_tried)
	{
		uint32		nslots = configured_lease_slots();
		/* MEM[MEM-SHM-10]: DSM lease table sift_shm_lease_2 (scalable slots + retired pools + sharded TID index) */
		void	   *raw = sift_dsm_try(LEASE_NAME, lease_table_bytes(nslots) + PG_CACHE_LINE_SIZE, table_init);

		lease_tried = true;
		if (raw != NULL)
		{
			lease_table = table_base(raw);
			sift_tranche_register(lease_table->tranche, LEASE_TRANCHE);
		}
	}
	return lease_table;
}

static uint32
slot_hash(const RelFileLocator *loc)
{
	return hash_bytes((const unsigned char *) loc, sizeof(RelFileLocator));
}

static inline uint32
lease_claim_shard(const RelFileLocator *loc)
{
	return slot_hash(loc) & (SIFT_LEASE_CLAIM_SHARDS - 1);
}

static inline SiftMetaLeaseSlot *
lease_slot_at_probe(SiftMetaLeaseTable *t, const RelFileLocator *loc, int p)
{
	uint32		h = slot_hash(loc);
	uint32		sh = h & (SIFT_LEASE_CLAIM_SHARDS - 1);
	uint32		per_shard = t->nslots / SIFT_LEASE_CLAIM_SHARDS;
	uint32		off = ((h >> 6) + (uint32) p) & (per_shard - 1);

	return lease_slot_at(t, sh * per_shard + off);
}

/* The slot of the file and the seq it was found at, without a lock; NULL where there is none */
static SiftMetaLeaseSlot *
slot_find(SiftMetaLeaseTable *t, const RelFileLocator *loc, uint64 *seq)
{
	for (int p = 0; p < SIFT_LEASE_PROBES; p++)
	{
		SiftMetaLeaseSlot *s = lease_slot_at_probe(t, loc, p);
		uint64		q = pg_atomic_read_u64(&s->seq);
		bool		mine;

		if (q & 1)
			continue;
		pg_read_barrier();
		mine = __atomic_load_n(&s->live, __ATOMIC_RELAXED) && RelFileLocatorEquals(sift_locator_load_relaxed(&s->locator), *loc);
		pg_read_barrier();
		if (mine && pg_atomic_read_u64(&s->seq) == q)
		{
			*seq = q;
			return s;
		}
	}
	return NULL;
}

/* The filling flag and the slot lock exclude refills while the claimant takes the unused pages. */
static bool
retire_pool(SiftMetaLeaseTable *t, SiftMetaLeaseSlot *s, RelFileLocator *discarded, int *npages)
{
	uint64		word = pg_atomic_read_u64(&s->pool.word);
	BlockNumber pages[SIFT_LEASE_PAGES];
	int			n = 0;

	if (npages != NULL)
		*npages = 0;
	if (POOL_FILLS(word) == 0)
		return false;
	word = pg_atomic_exchange_u64(&s->pool.word, POOL_WORD(POOL_CLAIM(word), POOL_FILLS(word), 0));
	for (uint32 mask = POOL_MASK(word); mask != 0 && n < SIFT_LEASE_PAGES; mask &= mask - 1)
		pages[n++] = pg_atomic_read_u32(&s->pool.page[pg_rightmost_one_pos32(mask)]);
	if (npages != NULL)
		*npages = n;
#if defined(SIFT_TESTING) && !defined(SIFT_S49_STANDALONE)
	if (n > 0 && sift_test_dsm_fail != NULL && strstr(sift_test_dsm_fail, "lease_retire_pause") != NULL)
		pg_usleep(500000L);
#endif
	return sift_retired_pool_put(&t->retired, &s->locator, pages, n, discarded);
}

static void
slot_reset(SiftMetaLeaseSlot *s, const RelFileLocator *loc, uint64 odd_seq, TimestampTz now)
{
	sift_locator_store_relaxed(&s->locator, loc);
	__atomic_store_n(&s->live, 1, __ATOMIC_RELAXED);
	pg_atomic_write_u64(&s->tick, (uint64) now);
	pg_atomic_write_u64(&s->gen_cur, 0);
	pg_atomic_write_u64(&s->gen_end, 0);
	pg_atomic_write_u64(&s->vb_cur, 0);
	pg_atomic_write_u64(&s->vb_end, 0);
	pg_atomic_write_u32(&s->pool.filling, 0);
	pg_atomic_write_u64(&s->pool.word, POOL_WORD(SEQ_CLAIM(odd_seq + 1), 0, 0));
}

static SiftMetaLeaseSlot *
slot_take(SiftMetaLeaseTable *t, const RelFileLocator *loc, TimestampTz now, uint64 *seq, RelFileLocator *discarded, bool *has_discarded)
{
	SiftMetaLeaseSlot *best = NULL;
	uint64		oldest = PG_UINT64_MAX;

	for (int p = 0; p < SIFT_LEASE_PROBES; p++)
	{
		SiftMetaLeaseSlot *s = lease_slot_at_probe(t, loc, p);
		uint64		tick = __atomic_load_n(&s->live, __ATOMIC_RELAXED) ? pg_atomic_read_u64(&s->tick) : 0;
		uint32		expected = 0;

		if (tick >= oldest || !LWLockConditionalAcquire(&s->lock, LW_EXCLUSIVE))
			continue;
		if (!pg_atomic_compare_exchange_u32(&s->pool.filling, &expected, LEASE_EVICTING))
		{
			LWLockRelease(&s->lock);
			continue;
		}
		if (best != NULL)
		{
			pg_atomic_write_u32(&best->pool.filling, 0);
			LWLockRelease(&best->lock);
		}
		best = s;
		oldest = tick;
		if (!s->live)
			break;
	}
	if (best != NULL)
	{
		uint64		q = pg_atomic_read_u64(&best->seq);

		*has_discarded = retire_pool(t, best, discarded, NULL);
		pg_atomic_write_membarrier_u64(&best->seq, q + 1);
		slot_reset(best, loc, q + 1, now);
		pg_write_barrier();
		pg_atomic_write_u64(&best->seq, q + 2);
		*seq = q + 2;
		LWLockRelease(&best->lock);
	}
	return best;
}

/* The slot of the file, claimed under its shard's claim lock */
static SiftMetaLeaseSlot *
slot_claim(SiftMetaLeaseTable *t, const RelFileLocator *loc, uint64 *seq)
{
	TimestampTz now = GetCurrentTimestamp();
	LWLock	   *claim_lock = &t->claim[lease_claim_shard(loc)].lock;
	RelFileLocator discarded;
	bool		has_discarded = false;
	SiftMetaLeaseSlot *s;

	LWLockAcquire(claim_lock, LW_EXCLUSIVE);
	if ((s = slot_find(t, loc, seq)) == NULL)
		s = slot_take(t, loc, now, seq, &discarded, &has_discarded);
	LWLockRelease(claim_lock);
	if (has_discarded)
		sift_fsm_note_orphans(&discarded);
	if (s != NULL)
		sift_xact_track_file(loc);
	return s;
}

static SiftMetaLeaseSlot *
slot_get(SiftMetaLeaseTable *t, const RelFileLocator *loc, uint64 *seq)
{
	SiftMetaLeaseSlot *s = slot_find(t, loc, seq);

	return s != NULL ? s : slot_claim(t, loc, seq);
}

/* The slot is of no file: a claim moves its seq, so whoever noted the one before finds its use void, and what its chunks and its pool held is let go; one claimed again since seq was noted is left */
static void
slot_forget(SiftMetaLeaseSlot *s, uint64 seq)
{
	LWLockAcquire(&s->lock, LW_EXCLUSIVE);
	if (pg_atomic_read_u64(&s->seq) == seq)
	{
		Assert((seq & 1) == 0);
		pg_atomic_write_u64(&s->seq, seq + 1);
		pg_write_barrier();
		slot_reset(s, &s->locator, seq + 1, 0);
		__atomic_store_n(&s->live, 0, __ATOMIC_RELAXED);
		pg_write_barrier();
		pg_atomic_write_u64(&s->seq, seq + 2);
	}
	LWLockRelease(&s->lock);
}

void
sift_lease_invalidate(const RelFileLocator *loc)
{
	SiftMetaLeaseTable *t = lease_registry();
	LWLock	   *claim_lock;
	SiftMetaLeaseSlot *s;
	uint64		seq;

	if (t == NULL)
		return;
	claim_lock = &t->claim[lease_claim_shard(loc)].lock;
	LWLockAcquire(claim_lock, LW_EXCLUSIVE);
	s = slot_find(t, loc, &seq);
	LWLockRelease(claim_lock);
	/* not under the claim lock: a writer may hold the lock of the slot across Block 0 and its WAL (chunk_grow) */
	if (s != NULL)
		slot_forget(s, seq);
	/*
	 * Forget any retired pool after slot_forget() returns: if another backend evicted s via slot_take() between releasing claim_lock and acquiring s->lock, retire_pool() already published loc's old
	 * pages into t->retired under s->lock before releasing it.
	 */
	sift_retired_pool_forget(&t->retired, loc);
}

void
sift_lease_invalidate_db(Oid db)
{
	SiftMetaLeaseTable *t = lease_registry();

	if (t == NULL)
		return;
	/* not under a claim lock (as sift_lease_invalidate): the file of a slot is read between two reads of its seq, and slot_forget lets go of nothing a claim made since */
	for (uint32 i = 0; i < t->nslots; i++)
	{
		SiftMetaLeaseSlot *s = lease_slot_at(t, i);
		uint64		seq = pg_atomic_read_u64(&s->seq);
		bool		ours;

		pg_read_barrier();
		ours = (seq & 1) == 0 && __atomic_load_n(&s->live, __ATOMIC_RELAXED) && sift_locator_load_relaxed(&s->locator).dbOid == db;
		pg_read_barrier();
		if (ours && pg_atomic_read_u64(&s->seq) == seq)
			slot_forget(s, seq);
	}
	sift_retired_pool_forget_db(&t->retired, db);
}

/* ---------- the numbers ---------- */

/* One compare-and-swap for the run: false where the chunk holds fewer than `min` numbers (a run is n of them, or what is left of the chunk when that is at least min) */
static bool
chunk_take(pg_atomic_uint64 *cur, pg_atomic_uint64 *end, uint64 n, uint64 min, uint64 *first, uint64 *got)
{
	for (uint32 spins = 0;;)
	{
		uint64		e = pg_atomic_read_u64(end),
					c,
					k;

		pg_read_barrier();
		c = pg_atomic_read_u64(cur);
		if (c >= e || e - c < min)
			return false;
		k = Min(n, e - c);
		if (pg_atomic_compare_exchange_u64(cur, &c, c + k))
		{
			*first = c;
			*got = k;
			return true;
		}
		sift_spin_backoff_no_cfi(&spins);
	}
}

/* The chunk after the one that is used up, asked of the owner under the lock of the slot; false where the slot was given to another relation meanwhile (the caller starts again) */
static void
tick_sample(SiftMetaLeaseSlot *s)
{
	static uint32 uses;

	if ((++uses & 63) == 0)
		pg_atomic_write_u64(&s->tick, (uint64) GetCurrentTimestamp());
}

static bool
chunk_grow(SiftMetaLeaseSlot *s, uint64 seq, pg_atomic_uint64 *cur, pg_atomic_uint64 *end, uint64 n, uint64 min, uint64 chunk, SiftLeaseGrow grow, void *arg,
		   uint64 *tail_first, uint64 *tail_got)
{
	uint64		first,
				got;

	*tail_first = 0;
	*tail_got = 0;
	LWLockAcquire(&s->lock, LW_EXCLUSIVE);
	if (pg_atomic_read_u64(&s->seq) != seq)
	{
		LWLockRelease(&s->lock);
		return false;
	}
	if (pg_atomic_read_u64(end) - Min(pg_atomic_read_u64(cur), pg_atomic_read_u64(end)) >= min)
	{
		LWLockRelease(&s->lock);
		return true;
	}
	first = grow(arg, Max(chunk, n), &got);
	Assert(first >= pg_atomic_read_u64(end) && got > 0);
	if (got < min)
	{
		pg_atomic_write_u64(cur, first + got);
		pg_write_barrier();
		pg_atomic_write_u64(end, first + got);
		pg_atomic_write_u64(&s->tick, (uint64) GetCurrentTimestamp());
		LWLockRelease(&s->lock);
		*tail_first = first;
		*tail_got = got;
		return true;
	}
	pg_atomic_write_u64(cur, first);
	pg_write_barrier();
	pg_atomic_write_u64(end, first + got);
	pg_atomic_write_u64(&s->tick, (uint64) GetCurrentTimestamp());
	LWLockRelease(&s->lock);
	return true;
}

uint64
sift_lease_take(SiftLeaseKind kind, const RelFileLocator *loc, uint64 n, uint64 min, SiftLeaseGrow grow, void *arg, uint64 *got)
{
	SiftMetaLeaseTable *t = lease_registry();
	uint64		chunk = kind == SIFT_LEASE_GEN ? SIFT_LEASE_GEN_CHUNK : SIFT_LEASE_VBLOCK_CHUNK;

	for (uint32 spins = 0;;)
	{
		SiftMetaLeaseSlot *s;
		uint64		seq,
					first;
		pg_atomic_uint64 *cur,
				   *end;

		if (t == NULL || (s = slot_get(t, loc, &seq)) == NULL)
		{
			first = grow(arg, n, got);
			Assert(*got > 0);
			return first;
		}
		cur = kind == SIFT_LEASE_GEN ? &s->gen_cur : &s->vb_cur;
		end = kind == SIFT_LEASE_GEN ? &s->gen_end : &s->vb_end;
		if (chunk_take(cur, end, n, min, &first, got))
		{
			if (pg_atomic_read_u64(&s->seq) == seq)
			{
				tick_sample(s);
				return first;
			}
			sift_spin_backoff(&spins);
			continue;
		}
		if (chunk_grow(s, seq, cur, end, n, min, chunk, grow, arg, &first, got) && *got > 0)
			return first;
		sift_spin_backoff(&spins);
	}
}

static uint64
lease_cursor(SiftLeaseKind kind, const RelFileLocator *loc)
{
	SiftMetaLeaseTable *t = lease_registry();
	SiftMetaLeaseSlot *s;
	uint64		seq,
				end,
				cur;

	if (t == NULL || (s = slot_find(t, loc, &seq)) == NULL)
		return UINT64_MAX;
	end = pg_atomic_read_u64(kind == SIFT_LEASE_VBLOCK ? &s->vb_end : &s->gen_end);
	pg_read_barrier();
	cur = end == 0 ? UINT64_MAX : pg_atomic_read_u64(kind == SIFT_LEASE_VBLOCK ? &s->vb_cur : &s->gen_cur);
	pg_read_barrier();
	return pg_atomic_read_u64(&s->seq) == seq ? cur : UINT64_MAX;
}

uint64
sift_lease_vblock_cursor(const RelFileLocator *loc)
{
	return lease_cursor(SIFT_LEASE_VBLOCK, loc);
}

uint64
sift_lease_gen_cursor(const RelFileLocator *loc)
{
	return lease_cursor(SIFT_LEASE_GEN, loc);
}

#ifdef SIFT_TESTING
void
sift_lease_vblock_forget(const RelFileLocator *loc)
{
	SiftMetaLeaseTable *t = lease_registry();
	SiftMetaLeaseSlot *s;
	uint64		seq;

	if (t != NULL && (s = slot_find(t, loc, &seq)) != NULL)
		pg_atomic_write_u64(&s->vb_cur, pg_atomic_read_u64(&s->vb_end));
}

int
sift_lease_test_evict(const RelFileLocator *loc)
{
	SiftMetaLeaseTable *t = lease_registry();
	LWLock	   *claim_lock;
	SiftMetaLeaseSlot *s;
	uint64		seq;
	RelFileLocator discarded;
	bool		has_discarded = false;
	int			evicted = -1;

	if (t == NULL)
		return -1;
	claim_lock = &t->claim[lease_claim_shard(loc)].lock;
	LWLockAcquire(claim_lock, LW_EXCLUSIVE);
	s = slot_find(t, loc, &seq);
	if (s != NULL)
	{
		uint32		expected = 0;

		LWLockAcquire(&s->lock, LW_EXCLUSIVE);
		if (pg_atomic_read_u64(&s->seq) == seq &&
			pg_atomic_compare_exchange_u32(&s->pool.filling, &expected, LEASE_EVICTING))
		{
			has_discarded = retire_pool(t, s, &discarded, &evicted);
			pg_atomic_write_membarrier_u64(&s->seq, seq + 1);
			slot_reset(s, &s->locator, seq + 1, 0);
			__atomic_store_n(&s->live, 0, __ATOMIC_RELAXED);
			pg_write_barrier();
			pg_atomic_write_u64(&s->seq, seq + 2);
		}
		LWLockRelease(&s->lock);
	}
	LWLockRelease(claim_lock);
	if (has_discarded)
		sift_fsm_note_orphans(&discarded);
	return evicted;
}
#endif

/* ---------- the pages ---------- */

bool
sift_lease_page_take(const RelFileLocator *loc, BlockNumber *blks, int n)
{
	SiftMetaLeaseTable *t = lease_registry();
	SiftMetaLeaseSlot *s;
	uint64		seq,
				w;

	if (t == NULL || (s = slot_find(t, loc, &seq)) == NULL)
		return false;
	w = pg_atomic_read_u64(&s->pool.word);
	for (uint32 spins = 0;;)
	{
		uint32		mask = POOL_MASK(w),
					left = mask;

		if (pg_popcount32(mask) < n || POOL_CLAIM(w) != SEQ_CLAIM(seq))
			return false;
		pg_read_barrier();
		for (int k = 0; k < n; k++, left &= left - 1)
			blks[k] = pg_atomic_read_u32(&s->pool.page[pg_rightmost_one_pos32(left)]);
		if (pg_atomic_compare_exchange_u64(&s->pool.word, &w, (w & ~(uint64) 0xFFFFFFFF) | left))
		{
			tick_sample(s);
			return true;
		}
		sift_spin_backoff_no_cfi(&spins);
	}
}

bool
sift_lease_take_try(SiftLeaseKind kind, const RelFileLocator *loc, uint64 n, uint64 *first)
{
	SiftMetaLeaseTable *t = lease_registry();
	SiftMetaLeaseSlot *s;
	uint64		seq,
				got;

	if (t == NULL || (s = slot_find(t, loc, &seq)) == NULL)
		return false;
	return chunk_take(kind == SIFT_LEASE_GEN ? &s->gen_cur : &s->vb_cur, kind == SIFT_LEASE_GEN ? &s->gen_end : &s->vb_end, n, n, first, &got) && pg_atomic_read_u64(&s->seq) == seq;
}

/* The filling of a pool that a backend ends by exiting (FATAL runs no PG_CATCH): the pool is left empty for the next backend to fill */
static void
fill_exit(int code, Datum arg)
{
	uint32		flag = ((uint32) SEQ_CLAIM(filling_seq) << 1) | 1;

	if (filling_slot != NULL)
		(void) pg_atomic_compare_exchange_u32(&filling_slot->pool.filling, &flag, 0);
	filling_slot = NULL;
}

bool
sift_lease_page_room(const RelFileLocator *loc, bool *lost)
{
	SiftMetaLeaseTable *t = lease_registry();
	SiftMetaLeaseSlot *s;
	uint64		seq,
				w;
	uint32		flag,
				expected = 0;

	if (t == NULL || (s = slot_get(t, loc, &seq)) == NULL)
		return false;
	flag = ((uint32) SEQ_CLAIM(seq) << 1) | 1;
	if (POOL_MASK(pg_atomic_read_u64(&s->pool.word)) != 0 || !pg_atomic_compare_exchange_u32(&s->pool.filling, &expected, flag))
		return false;
	/* the pool as the filling found it: another backend may have filled it, or the slot gone to another file, since the read above */
	w = pg_atomic_read_u64(&s->pool.word);
	if (POOL_MASK(w) != 0 || pg_atomic_read_u64(&s->seq) != seq)
	{
		(void) pg_atomic_compare_exchange_u32(&s->pool.filling, &flag, 0);
		return false;
	}
	*lost = POOL_FILLS(w) == 0;
	filling_slot = s;
	filling_seq = seq;
	if (!fill_exit_registered)
	{
		sift_shm_register_before_exit(fill_exit, 0);
		fill_exit_registered = true;
	}
	return true;
}

void
sift_lease_page_recovered(void)
{
	SiftMetaLeaseSlot *s = filling_slot;
	uint64		word = pg_atomic_read_u64(&s->pool.word);

	Assert(POOL_MASK(word) == 0 && POOL_FILLS(word) == 0);
	pg_atomic_write_u64(&s->pool.word, POOL_WORD(POOL_CLAIM(word), 1, 0));
}

int
sift_lease_page_fill(const BlockNumber *blks, int n)
{
	SiftMetaLeaseSlot *s = filling_slot;
	uint32		flag = ((uint32) SEQ_CLAIM(filling_seq) << 1) | 1;
	int			kept = 0;

	Assert(s != NULL);
	filling_slot = NULL;
	LWLockAcquire(&s->lock, LW_EXCLUSIVE);
	if (n > 0 && pg_atomic_read_u64(&s->seq) == filling_seq)
	{
		uint64		w = pg_atomic_read_u64(&s->pool.word);
		uint32		fresh = 0;

		for (uint32 free = ~POOL_MASK(w); kept < n && free != 0; free &= free - 1)
		{
			int			i = pg_rightmost_one_pos32(free);

			pg_atomic_write_u32(&s->pool.page[i], blks[kept++]);
			fresh |= UINT32_C(1) << i;
		}
		for (uint32 spins = 0;
			 fresh != 0 && !pg_atomic_compare_exchange_u64(&s->pool.word, &w, POOL_WORD(POOL_CLAIM(w), POOL_FILLS_NEXT(w), POOL_MASK(w) | fresh));)
			sift_spin_backoff_no_cfi(&spins);
		pg_atomic_write_u64(&s->tick, (uint64) GetCurrentTimestamp());
	}
	(void) pg_atomic_compare_exchange_u32(&s->pool.filling, &flag, 0);
	LWLockRelease(&s->lock);
	return kept;
}

int
sift_lease_page_drain(const RelFileLocator *loc, BlockNumber *blks)
{
	SiftMetaLeaseTable *t = lease_registry();
	LWLock	   *claim_lock;
	int			n = 0;

	if (t == NULL)
		return 0;
	/*
	 * Serialize with slot_take()/retire_pool() on this shard so an in-flight
	 * eviction cannot clear s->pool.word before publishing those pages into
	 * t->retired while a caller drains both before an orphan sweep.
	 */
	claim_lock = &t->claim[lease_claim_shard(loc)].lock;
	LWLockAcquire(claim_lock, LW_EXCLUSIVE);
	while (n < SIFT_LEASE_PAGES && sift_lease_page_pop(loc, &blks[n]))
		n++;
	LWLockRelease(claim_lock);
	return n;
}

int
sift_lease_retired_drain(const RelFileLocator *loc, BlockNumber *pages)
{
	SiftMetaLeaseTable *t = lease_registry();

	return t != NULL ? sift_retired_pool_take(&t->retired, loc, pages) : -1;
}

/* ---------- the vblock leases of the backends ---------- */

static inline uint32
tid_shard_of(const RelFileLocator *loc)
{
	return slot_hash(loc) & (SIFT_TID_SHARDS - 1);
}

static inline void
tid_clear_overflow_locked(SiftMetaLeaseTable *lt, int slot)
{
	uint32		old_home = lt != NULL ? pg_atomic_exchange_u32(&lt->tid_idx.home_shard[slot], 0) : 0;

	if (old_home > 0)
		pg_atomic_fetch_sub_u32(&lt->tid_idx.overflow[old_home - 1], 1);
}

static bool
lease_claim(Table *t, SiftMetaLeaseTable *lt, int at, uint32 expected, const RelFileLocator *locator, uint32 home_tag, uint64 *seq)
{
	SiftShmTidLease *l = &t->lease[at];

	if (!sift_tid_slot_reserve(l, expected))
		return false;
	tid_clear_overflow_locked(lt, at);
	if (lt != NULL && home_tag > 0)
		pg_atomic_write_u32(&lt->tid_idx.home_shard[at], home_tag);
	sift_tid_slot_publish(l, locator, seq);
	return true;
}

/* Probe home shard's 32 inline slots, then dynamic DSA overflow chunks (zero floor=0 stall), falling back to cross-shard spill only if DSA unavailable */
int
sift_shm_tid_lease_acquire(const RelFileLocator *locator, uint64 *seq)
{
	Table	   *t = sift_shm_registry();
	SiftMetaLeaseTable *lt = lease_registry();
	uint32		sh, base, off;
	int			dyn_slot;

	if (t == NULL)
		return -1;
	sh = tid_shard_of(locator);
	base = sh * SIFT_TID_PER_SHARD;
	off = ((uint32) MyProcNumber * 7) & (SIFT_TID_PER_SHARD - 1);
	for (uint32 i = 0; i < SIFT_TID_PER_SHARD; i++)
	{
		int			at = (int) (base + ((off + i) & (SIFT_TID_PER_SHARD - 1)));
		uint32		owner = pg_atomic_read_u32(&t->lease[at].owner);

		if ((owner == 0 || sift_tid_slot_is_idle(owner)) && lease_claim(t, lt, at, owner, locator, 0, seq))
			return at;
	}
	if ((dyn_slot = sift_tid_dyn_acquire(sh, locator, seq)) >= 0)
		return dyn_slot;
	if (lt != NULL)
		pg_atomic_fetch_add_u32(&lt->tid_idx.overflow[sh], 1);
	for (uint32 i = SIFT_TID_PER_SHARD; i < SIFT_SHM_TID_LEASES; i++)
	{
		int			at = (int) ((base + off + i) & (SIFT_SHM_TID_LEASES - 1));
		uint32		owner = pg_atomic_read_u32(&t->lease[at].owner);
		bool		in_home = ((uint32) at / SIFT_TID_PER_SHARD) == sh;

		if ((owner == 0 || sift_tid_slot_is_idle(owner)) && lease_claim(t, lt, at, owner, locator, in_home ? 0 : sh + 1, seq))
		{
			if (lt != NULL && in_home)
				pg_atomic_fetch_sub_u32(&lt->tid_idx.overflow[sh], 1);
			return at;
		}
	}
	if (lt != NULL)
		pg_atomic_fetch_sub_u32(&lt->tid_idx.overflow[sh], 1);
	return -1;
}

static inline SiftShmTidLease *
tid_lease_ptr(int slot)
{
	return slot < SIFT_SHM_TID_LEASES ? &sift_shm_registry()->lease[slot] : sift_tid_dyn_slot(slot);
}

void
sift_shm_tid_lease_set(int slot, uint64 lo)
{
	SiftShmTidLease *l = tid_lease_ptr(slot);

	if (l != NULL)
		pg_atomic_write_u64(&l->lo, lo);
}

void
sift_shm_tid_lease_idle(int slot)
{
	SiftShmTidLease *l = tid_lease_ptr(slot);

	if (l != NULL)
		pg_atomic_write_u32(&l->owner, ((uint32) MyProcNumber + 1) | SIFT_TID_LEASE_IDLE);
}

bool
sift_shm_tid_lease_wake(int slot, uint64 seq)
{
	SiftShmTidLease *l = tid_lease_ptr(slot);
	uint32		idle = ((uint32) MyProcNumber + 1) | SIFT_TID_LEASE_IDLE;

	return l != NULL && pg_atomic_read_u64(&l->seq) == seq &&
		pg_atomic_compare_exchange_u32(&l->owner, &idle, (uint32) MyProcNumber + 1);
}

void
sift_shm_tid_lease_release(int slot, uint64 seq)
{
	SiftShmTidLease *l = tid_lease_ptr(slot);
	SiftMetaLeaseTable *lt = lease_registry();
	uint32		active = (uint32) MyProcNumber + 1,
				idle = active | SIFT_TID_LEASE_IDLE;

	if (l == NULL || pg_atomic_read_u64(&l->seq) != seq)
		return;
	if (!pg_atomic_compare_exchange_u32(&l->owner, &active, SIFT_TID_LEASE_CLAIMING) &&
		!pg_atomic_compare_exchange_u32(&l->owner, &idle, SIFT_TID_LEASE_CLAIMING))
		return;
	if (slot < SIFT_SHM_TID_LEASES)
		tid_clear_overflow_locked(lt, slot);
	sift_tid_slot_retire(l);
}

static pg_atomic_uint32 *
unleased_of(Table *t, const RelFileLocator *locator)
{
	return &t->unleased[slot_hash(locator) % SIFT_SHM_TID_UNLEASED];
}

static uint32
unleased_slot(const RelFileLocator *loc)
{
	return slot_hash(loc) & (SIFT_UNLEASED_CAP - 1);
}

static void
unleased_delete_at(SiftUnleasedEntry *entries, uint32 empty)
{
	uint32		mask = SIFT_UNLEASED_CAP - 1;

	for (uint32 k = 0, cur = (empty + 1) & mask; k < mask && entries[cur].count != 0; k++, cur = (cur + 1) & mask)
		if (((cur - unleased_slot(&entries[cur].locator)) & mask) >= ((cur - empty) & mask))
		{
			entries[empty] = entries[cur];
			entries[cur].count = 0;
			empty = cur;
		}
	entries[empty] = (SiftUnleasedEntry) {0};
}

static bool
unleased_probe(const SiftUnleasedEntry *entries, const RelFileLocator *loc, uint32 *pos)
{
	uint32		mask = SIFT_UNLEASED_CAP - 1, p = unleased_slot(loc);

	for (uint32 k = 0; k < SIFT_UNLEASED_CAP; k++, p = (p + 1) & mask)
		if (entries[p].count == 0 || RelFileLocatorEquals(entries[p].locator, *loc))
		{
			*pos = p;
			return entries[p].count != 0;
		}
	*pos = SIFT_UNLEASED_CAP;
	return false;
}

bool
sift_shm_tid_unleased(const RelFileLocator *locator, int delta)
{
	Table	   *t = sift_shm_registry();
	SiftMetaLeaseTable *lt;
	uint32		p;
	bool		found;

	if (t == NULL)
		return false;
	if ((lt = lease_registry()) == NULL)
	{
		pg_atomic_fetch_add_u32(unleased_of(t, locator), (uint32) delta);
		return true;
	}
	LWLockAcquire(&lt->tid_idx.unleased_lock, LW_EXCLUSIVE);
	found = unleased_probe(lt->tid_idx.unleased, locator, &p);
	if (delta > 0)
	{
		if (found || (p < SIFT_UNLEASED_CAP && lt->tid_idx.unleased_used < SIFT_UNLEASED_CAP - 1))
		{
			lt->tid_idx.unleased_used += !found;
			lt->tid_idx.unleased[p].locator = *locator;
			lt->tid_idx.unleased[p].count += (uint32) delta;
		}
		else
			pg_atomic_fetch_add_u32(&lt->tid_idx.unleased_overflow, (uint32) delta);
		pg_atomic_fetch_add_u32(&lt->tid_idx.unleased_total, (uint32) delta);
	}
	else if (delta < 0)
	{
		uint32		sub = (uint32) (-delta);

		if (found)
		{
			lt->tid_idx.unleased[p].count = lt->tid_idx.unleased[p].count > sub ? lt->tid_idx.unleased[p].count - sub : 0;
			if (lt->tid_idx.unleased[p].count == 0)
			{
				unleased_delete_at(lt->tid_idx.unleased, p);
				lt->tid_idx.unleased_used--;
			}
		}
		else if (pg_atomic_read_u32(&lt->tid_idx.unleased_overflow) >= sub)
			pg_atomic_fetch_sub_u32(&lt->tid_idx.unleased_overflow, sub);
		pg_atomic_fetch_sub_u32(&lt->tid_idx.unleased_total, sub);
	}
	LWLockRelease(&lt->tid_idx.unleased_lock);
	return true;
}

static bool
unleased_has_exact(SiftMetaLeaseTable *lt, const RelFileLocator *locator)
{
	uint32		p;
	bool		hit;

	if (lt == NULL || pg_atomic_read_u32(&lt->tid_idx.unleased_total) == 0)
		return false;
	if (pg_atomic_read_u32(&lt->tid_idx.unleased_overflow) > 0)
		return true;
	LWLockAcquire(&lt->tid_idx.unleased_lock, LW_SHARED);
	hit = unleased_probe(lt->tid_idx.unleased, locator, &p);
	LWLockRelease(&lt->tid_idx.unleased_lock);
	return hit;
}

static void
tid_floor_scan_slot(Table *t, SiftMetaLeaseTable *lt, int i, const RelFileLocator *locator, uint64 *floor)
{
	SiftShmTidLease *l = &t->lease[i];

	for (uint32 spins = 0;;)
	{
		SiftTidSlotObs obs = sift_tid_slot_observe(l, locator, floor);

		if (obs == SIFT_TID_OBS_RETRY)
		{
			sift_spin_backoff(&spins);
			continue;
		}
		if (obs == SIFT_TID_OBS_IDLE_CLAIMED)
		{
			tid_clear_overflow_locked(lt, i);
			sift_tid_slot_retire(l);
		}
		break;
	}
}

bool
sift_shm_tid_lease_floor(const RelFileLocator *locator, uint64 next_vblock, uint64 *floor)
{
	Table	   *t = sift_shm_registry();
	SiftMetaLeaseTable *lt;
	uint32		sh,
				home;
	bool		spilled;

	if (t == NULL)
		return false;
	lt = lease_registry();
	/* the cursor before the runs with no slot: a run counted after the cursor was read starts at it or later */
	*floor = Min(next_vblock, sift_lease_vblock_cursor(locator));
	pg_read_barrier();
	if (lt == NULL || pg_atomic_read_u32(unleased_of(t, locator)) > 0 || unleased_has_exact(lt, locator))
		*floor = 0;
	sh = tid_shard_of(locator);
	home = sh * SIFT_TID_PER_SHARD;
	spilled = lt == NULL || pg_atomic_read_u32(&lt->tid_idx.overflow[sh]) != 0;
	for (uint32 i = home; i < home + SIFT_TID_PER_SHARD; i++)
		tid_floor_scan_slot(t, lt, (int) i, locator, floor);
	/* the slots the shard spilled into carry its tag: a word each is read, not the lease */
	for (uint32 i = 0; spilled && i < SIFT_SHM_TID_LEASES; i++)
		if (i / SIFT_TID_PER_SHARD != sh && (lt == NULL || pg_atomic_read_u32(&lt->tid_idx.home_shard[i]) == sh + 1))
			tid_floor_scan_slot(t, lt, (int) i, locator, floor);
	sift_tid_dyn_scan_floor(sh, locator, floor);
#ifdef SIFT_TESTING
	if ((SIFT_SHM_TID_LEASES - 1) / SIFT_TID_PER_SHARD != sh && pg_atomic_read_u32(&t->lease[SIFT_SHM_TID_LEASES - 1].owner) == SIFT_TID_LEASE_CLAIMING)
		tid_floor_scan_slot(t, lt, SIFT_SHM_TID_LEASES - 1, locator, floor);
#endif
	return true;
}
