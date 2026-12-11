/*
 * test/unit/col/dictshm.c - the readers of the ring of shared dictionaries of col/dictshm/dictshm.c that fail (ERROR) where the ring is not yet attached in their backend: the
 * record found in the directory is not pinned for ever, and the ring stays free to be overwritten; a reader that misses in a server that keeps no dictionary yet does not make the ring.
 * Writers that replace the record of a key while readers pin it leave no replaced record behind, and the state of an entry is shared without a race (ThreadSanitizer).
 */
#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include "test/common/bench.h"

#include "col/dictshm/dictshm.c"
#include "col/dictshm/ring.c"
#include "core/shm/arena.c"

#include "test/unit/core/shm/stub_lwlock.h"

char	   *sift_test_dsm_fail;
int64_t		sift_limit_eff[SIFT_LIM_COUNT];
uint32		sift_ring_test_start;
int			dynamic_shared_memory_type = DSM_IMPL_MMAP;
int64		sift_stat_v[SIFT_STAT_COUNT];
volatile uint32 InterruptHoldoffCount;
ErrorContextCallback *error_context_stack;
sigjmp_buf *PG_exception_stack;

static void *ring_seg;
static int	ring_asks;
static bool ring_fails;
static MemoryContextCallback *reset_cb;

/* What errfinish does in the server: the error goes to the innermost PG_TRY */
void
pg_re_throw(void)
{
	siglongjmp(*PG_exception_stack, 1);
}

Size
sift_shm_pool_bytes(SiftShmPoolId pool)
{
	return 1 << 20;
}

/* The ring is the one segment the server has for its name; an attach can fail (an ERROR the caller does not catch: a parallel worker, a backend outside a transaction) */
void *
sift_dsm_attach(const char *name, Size size, SiftDsmInit init, bool *failed, const char *what, const char *setting, bool fail)
{
	if (strcmp(name, DSHM_RING_NAME) != 0)
		return stub_segment(size, init);
	ring_asks++;
	if (ring_fails)
	{
		ring_fails = false;
		pg_re_throw();
	}
	if (ring_seg == NULL)
		ring_seg = stub_segment(size, init);
	return ring_seg;
}

void *
sift_dsm_attach_arena(const char *name, Size size, Size region, SiftDsmInit init, bool *failed, const char *what, const char *setting, bool fail)
{
	return sift_dsm_attach(name, size, init, failed, what, setting, fail);
}

void *
sift_dsm_attach_first(const char *name, Size size, SiftDsmInit init, bool *failed, const char *what, const char *setting, bool fail)
{
	return sift_dsm_attach(name, size, init, failed, what, setting, fail);
}

void
sift_ring_test_note(const char *site, uint32 at)
{
}

void
sift_stats_share(SiftStat s, int64 n)
{
}

void
sift_shm_note_eviction(SiftShmPoolId pool, uint64 count)
{
}

bool
sift_shm_first(const char *name, const char *reason)
{
	return false;
}

bool
IsInParallelMode(void)
{
	return false;
}

void
before_shmem_exit(pg_on_exit_callback function, Datum arg)
{
}

SiftCDict *
sift_cdict_create(MemoryContext mcxt)
{
	SiftCDict  *d = palloc0(sizeof(SiftCDict));

	d->mcxt = mcxt;
	d->off = palloc0(sizeof(uint32));
	d->bytes = palloc0(1);
	return d;
}

void
MemoryContextRegisterResetCallback(MemoryContext context, MemoryContextCallback *cb)
{
	reset_cb = cb;
}

static DictKey
key_of(uint32 unit)
{
	DictKey		k;

	memset(&k, 0, sizeof(k));
	k.rel = (RelFileLocator) {.spcOid = 1663,.dbOid = 5,.relNumber = 16384};
	k.gen = 1;
	k.ndocs = 2;
	k.unit = unit;
	return k;
}

static uint32
pins_of(const DictKey *k)
{
	uint32		n = 0;

	for (int i = 0; i < dshm_entries(dshm); i++)
		if (ent_state(&dshm->dir[i]) != E_FREE && memcmp(&dshm->dir[i].key, k, sizeof(*k)) == 0)
			n += pg_atomic_read_u32(&dshm->dir[i].pins);
	return n;
}

static void
keep(const DictKey *k)
{
	uint32		off[3] = {0, 3, 6};
	SiftCDict	d = {.n = 2,.off = off,.bytes = "abcdef",.nbytes = 6};

	SIFT_CHECK(sift_dictshm_write(k, &d) == SIFT_DICTSHM_KEPT);
}

/* Whether the read raised an ERROR, caught as the caller of the code under test would catch it */
static bool
read_raises(const DictKey *k)
{
	sigjmp_buf	jb;
	sigjmp_buf *outer = PG_exception_stack;

	if (sigsetjmp(jb, 0) != 0)
	{
		PG_exception_stack = outer;
		return true;
	}
	PG_exception_stack = &jb;
	(void) sift_dictshm_read(k, CurrentMemoryContext);
	PG_exception_stack = outer;
	return false;
}

/* A backend that keeps nothing and misses does not make the ring */
static void
test_miss_makes_no_ring(void)
{
	DictKey		k = key_of(1);

	SIFT_CHECK(sift_dictshm_read(&k, CurrentMemoryContext) == NULL);
	SIFT_CHECKF(ring_asks == 0 && !dshm->ring_ready, "a read that missed made the ring (%d asks)", ring_asks);
}

/* Another backend kept the record; this one, with the ring not yet attached, fails to attach it: the record is not pinned, and a reader that attaches it reads and gives it back */
static void
test_failed_attach_leaves_no_pin(void)
{
	DictKey		k = key_of(2);
	SiftCDict  *d;

	keep(&k);
	ring = NULL;
	ring_fails = true;
	SIFT_CHECKF(read_raises(&k), "the attach of the ring fails");
	SIFT_CHECKF(pins_of(&k) == 0, "a reader that failed to attach the ring holds %u pins on the record for ever", pins_of(&k));
	d = sift_dictshm_read(&k, CurrentMemoryContext);
	SIFT_CHECKF(d != NULL && d->n == 2 && memcmp(d->bytes, "abcdef", 6) == 0 && pins_of(&k) == 1, "the next reader reads the record in place and pins it");
	reset_cb->func(reset_cb->arg);
	SIFT_CHECKF(pins_of(&k) == 0, "the context of the scan gives the pin back");
}

static void
test_bucket_admission(void)
{
	DictKey		facts = key_of(3),
				events = key_of(4),
				orders = key_of(5);
	uint32		off[] = {0, 3, 6};
	SiftCDict	d = {.n = 2,.off = off,.bytes = "abcdef",.nbytes = 6};

	keep(&facts);
	dshm->shard[0].head = dshm->shard[0].base;
	dshm->shard[0].wrap_gen++;
	SIFT_CHECK(sift_dictshm_write(&events, &d) == SIFT_DICTSHM_DEFERRED);
	SIFT_CHECK(sift_dictshm_write(&orders, &d) == SIFT_DICTSHM_DEFERRED);
	SIFT_CHECK(sift_dictshm_write(&events, &d) == SIFT_DICTSHM_KEPT);
	SIFT_CHECK(sift_dictshm_write(&orders, &d) == SIFT_DICTSHM_KEPT);
}

#define CHURN_ROUNDS	5000
#define CHURN_WRITERS	2

/* A writer that replaces the record of the key by one with more arrays, as sift_dictshm_write enters it (under the ring lock and the lock of the bucket) */
static void
churn_write(Dshm *s, const DictKey *k, LWLock *lock, int round)
{
	int sh_idx = dshm_shard_of_slot(s, (int) (bucket(s, k) - s->dir));
	DshmRingShard *sh = &s->shard[sh_idx];
	int evicted = 0;
	int flight;
	Size off;

	LWLockAcquire(&sh->lock.lock, LW_EXCLUSIVE);
	if (ring_take(s, sh_idx, DSHM_ALIGN, &off, &flight, &evicted))
	{
		int slot;

		LWLockAcquire(lock, LW_EXCLUSIVE);
		slot = ent_reserve(s, sh, k, round % 2 ? F_ORDER : F_ORDER | F_SLOTS, off, DSHM_ALIGN, sh->wrap_gen, &evicted);
		if (slot >= 0)
			ent_publish(s, slot, k);
		LWLockRelease(lock);
		sh->flight[flight].len = 0;
	}
	LWLockRelease(&sh->lock.lock);
}

/* A reader that pins the live record of the key, as sift_dictshm_read does, and gives the pin back without the lock of the bucket */
static void
churn_read(Dshm *s, const DictKey *k, DshmEnt *b, LWLock *lock)
{
	int			at = -1;

	LWLockAcquire(lock, LW_SHARED);
	for (int i = 0; i < DSHM_WAYS && at < 0; i++)
		if (ent_state(&b[i]) == E_LIVE && memcmp(&b[i].key, k, sizeof(*k)) == 0)
		{
			pg_atomic_fetch_add_u32(&b[i].pins, 1);
			at = (int) (b - s->dir) + i;
		}
	LWLockRelease(lock);
	if (at >= 0)
		slot_unpin(s, at);
}

static void
churn(void *arg, int worker)
{
	const DictKey *k = arg;
	DshmEnt    *b = bucket(dshm, k);
	LWLock	   *lock = bucket_lock_of(dshm, (int) (b - dshm->dir));

	for (int round = 0; round < CHURN_ROUNDS; round++)
		if (worker < CHURN_WRITERS)
			churn_write(dshm, k, lock, round);
		else
			churn_read(dshm, k, b, lock);
}

/*
 * Two writers replace the record of a key while four readers pin and unpin it: the state of an entry is read without the lock of its bucket, and no record a newer one replaced
 * stays unpinned and not free.
 */
static void
test_replace_under_readers(void)
{
	DictKey		k = key_of(6);
	DshmEnt    *b = bucket(dshm, &k);
	int			live = 0;

	unit_run_workers(CHURN_WRITERS + 4, churn, &k);
	for (int i = 0; i < DSHM_WAYS; i++)
	{
		SIFT_CHECKF(pg_atomic_read_u32(&b[i].pins) == 0, "entry %d of the bucket holds %u pins after its readers left", i, pg_atomic_read_u32(&b[i].pins));
		SIFT_CHECKF(ent_state(&b[i]) != E_STALE, "entry %d of the bucket was replaced and never freed", i);
		live += ent_state(&b[i]) == E_LIVE && memcmp(&b[i].key, &k, sizeof(k)) == 0;
	}
	SIFT_CHECKF(live == 1, "the key has %d live records", live);
}

/* Two writers reserve in order A then B, B publishes first and is pinned, then A publishes: ring order stays monotonic (A before B), so wrap never overwrites pinned B */
static void
test_out_of_order_ring_preserves_pinned(void)
{
	DictKey		ka = key_of(10),
				kb = key_of(11);
	uint32		off[] = {0, 3, 6};
	SiftCDict	da = {.n = 2,.off = off,.bytes = "AAAAAA",.nbytes = 6},
				db = {.n = 2,.off = off,.bytes = "BBBBBB",.nbytes = 6};
	Layout		la = layout(da.n, da.nbytes, 0, 0),
				lb = layout(db.n, db.nbytes, 0, 0);
	int			sa,
				sb;
	int			fa = -1,
				fb = -1,
				ev = 0;
	uint64		ga,
				gb;
	Size		oa,
				ob;
	SiftCDict  *pinned_b;
	int			idx_a,
				idx_b;
	DshmRingLink *links = dshm_links(dshm);
	bool		seen_a = false,
				seen_b_after_a = false;

	SIFT_CHECK(ring_get(dshm));
	/* Find two keys in the same ring shard */
	sa = dshm_shard_of_bucket(dshm, bucket_idx(dshm, &ka));
	for (uint32 u = 11; u < 1000; u++)
	{
		kb = key_of(u);
		sb = dshm_shard_of_bucket(dshm, bucket_idx(dshm, &kb));
		if (sb == sa)
			break;
	}
	SIFT_CHECK(sa == sb);
	SIFT_CHECK(ring_take(dshm, sa, la.total, &oa, &fa, &ev));
	ga = dshm->shard[sa].wrap_gen;
	idx_a = ent_reserve(dshm, &dshm->shard[sa], &ka, 0, oa, la.total, ga, &ev);
	SIFT_CHECK(idx_a >= 0);

	SIFT_CHECK(ring_take(dshm, sb, lb.total, &ob, &fb, &ev));
	gb = dshm->shard[sb].wrap_gen;
	idx_b = ent_reserve(dshm, &dshm->shard[sb], &kb, 0, ob, lb.total, gb, &ev);
	SIFT_CHECK(idx_b >= 0);

	/* B finishes copying and publishes FIRST, while A is still E_INFLIGHT */
	{
		DshmHdr		hb = {.magic = DSHM_MAGIC,.key = kb,.n = db.n,.nbytes = db.nbytes,.flags = 0,.nslots = 0};
		char	   *rec = ring + ob;

		memcpy(rec, &hb, sizeof(hb));
		memcpy(rec + sizeof(hb), db.off, ((Size) db.n + 1) * sizeof(uint32));
		memcpy(rec + lb.bytes_at, db.bytes, db.nbytes);
		dshm->shard[sb].flight[fb].len = 0;
		ent_publish(dshm, idx_b, &kb);
	}

	/* Reader pins B while A is still E_INFLIGHT */
	pinned_b = sift_dictshm_read(&kb, CurrentMemoryContext);
	SIFT_CHECKF(pinned_b != NULL && memcmp(pinned_b->bytes, "BBBBBB", 6) == 0 && pins_of(&kb) == 1,
				"pinned B is readable while A is still inflight");

	/* A finishes copying and publishes SECOND */
	{
		DshmHdr		ha = {.magic = DSHM_MAGIC,.key = ka,.n = da.n,.nbytes = da.nbytes,.flags = 0,.nslots = 0};
		char	   *rec = ring + oa;

		memcpy(rec, &ha, sizeof(ha));
		memcpy(rec + sizeof(ha), da.off, ((Size) da.n + 1) * sizeof(uint32));
		memcpy(rec + la.bytes_at, da.bytes, da.nbytes);
		dshm->shard[sa].flight[fa].len = 0;
		ent_publish(dshm, idx_a, &ka);
	}

	/* Verify ring list order has A strictly before B (monotonic in (gen, off)) */
	for (int32 cur = dshm->shard[sa].list_head; cur >= 0; cur = links[cur].next)
	{
		if (cur == idx_a)
			seen_a = true;
		else if (cur == idx_b && seen_a)
			seen_b_after_a = true;
		if (links[cur].next >= 0)
		{
			int32		nxt = links[cur].next;
			const DshmEnt *e1 = &dshm->dir[cur];
			const DshmEnt *e2 = &dshm->dir[nxt];

			SIFT_CHECKF(links[cur].gen < links[nxt].gen || (links[cur].gen == links[nxt].gen && e1->off < e2->off),
						"ring order must be strictly monotonic in (gen, off)");
		}
	}
	SIFT_CHECKF(seen_a && seen_b_after_a, "ring kept reservation order A before B despite out-of-order publish");

	/* Verify ring_busy_until sees pinned B on wrap and never lets a wrap overwrite B */
	SIFT_CHECKF(ring_busy_until(dshm, &dshm->shard[sa], oa, la.total + lb.total, gb + 1) == ob + lb.total,
				"ring_busy_until protects pinned B behind A");
	SIFT_CHECK(memcmp(pinned_b->bytes, "BBBBBB", 6) == 0);
	reset_cb->func(reset_cb->arg);
	SIFT_CHECK(pins_of(&kb) == 0);
}

int
main(void)
{
	sift_limit_eff[SIFT_LIM_dict_shm_cap_kb] = 4096;
	sift_test_col_dict_shared = 1;
	SIFT_CHECK(dshm_get() != NULL);
	test_miss_makes_no_ring();
#ifndef __SANITIZE_THREAD__
	/* one thread; ThreadSanitizer does not find the jmp_buf the ERROR goes to */
	test_failed_attach_leaves_no_pin();
#endif
	test_bucket_admission();
	test_replace_under_readers();
	test_out_of_order_ring_preserves_pinned();
	return sift_check_summary();
}
