/*
 * test/unit/core/shm/tid_lease_mixed.c - mixed inline, dynamic DSA overflow, cross-shard spill,
 * unleased fallback, and concurrent writer/floor-reader tests for TID vblock leases.
 */
#define SIFT_BC_STANDALONE 1

#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include <pthread.h>
#include <stdlib.h>
#include <string.h>

#include "test/common/bench.h"
#include "port/atomics.h"
#include "storage/ipc.h"
#include "storage/lwlock.h"
#include "utils/dsa.h"
#include "utils/timestamp.h"
#include "core/shm/dsmreg.h"
#include "core/shm/budget.h"
#include "core/shm/manifest_int.h"

/* Real pthread rwlock table mapped by LWLock pointer address for multi-thread tests */
#define RW_TABLE_SIZE 4096
static pthread_rwlock_t rw_table[RW_TABLE_SIZE];
static pthread_once_t rw_once = PTHREAD_ONCE_INIT;

static void
rw_table_init(void)
{
	for (int i = 0; i < RW_TABLE_SIZE; i++)
		pthread_rwlock_init(&rw_table[i], NULL);
}

static inline pthread_rwlock_t *
rw_for(LWLock *lock)
{
	uintptr_t	h = (uintptr_t) lock;

	h ^= h >> 16;
	h *= UINT64CONST(0x45d9f3b);
	h ^= h >> 16;
	return &rw_table[h & (RW_TABLE_SIZE - 1)];
}

void
LWLockInitialize(LWLock *lock, int tranche_id)
{
	pthread_once(&rw_once, rw_table_init);
	memset(lock, 0, sizeof(*lock));
}

bool
LWLockAcquire(LWLock *lock, LWLockMode mode)
{
	pthread_rwlock_t *rw = rw_for(lock);

	if (mode == LW_SHARED)
		pthread_rwlock_rdlock(rw);
	else
		pthread_rwlock_wrlock(rw);
	return true;
}

bool
LWLockConditionalAcquire(LWLock *lock, LWLockMode mode)
{
	pthread_rwlock_t *rw = rw_for(lock);
	int			rc = (mode == LW_SHARED) ? pthread_rwlock_tryrdlock(rw) : pthread_rwlock_trywrlock(rw);

	return rc == 0;
}

void
LWLockRelease(LWLock *lock)
{
	pthread_rwlock_unlock(rw_for(lock));
}

static __thread int tls_procno;
#define MyProcNumber tls_procno

int			MaxBackends = 64;
volatile uint32 InterruptHoldoffCount;
volatile sig_atomic_t InterruptPending;
ErrorContextCallback *error_context_stack;
sigjmp_buf *PG_exception_stack;

void
ProcessInterrupts(void)
{
}

void
pg_re_throw(void)
{
	abort();
}

int
LWLockNewTrancheId(void)
{
	return 1;
}

void
LWLockRegisterTranche(int tranche_id, const char *tranche_name)
{
}

void
sift_dsm_note_mapped_bytes(const char *name, uint64 bytes)
{
}

void
sift_fsm_note_orphans(const RelFileLocator *loc)
{
}

void
sift_xact_track_file(const RelFileLocator *loc)
{
}

TimestampTz
GetCurrentTimestamp(void)
{
	static pg_atomic_uint64 ts;

	return (TimestampTz) pg_atomic_add_fetch_u64(&ts, 1);
}

static pthread_mutex_t dsm_mu = PTHREAD_MUTEX_INITIALIZER;
static struct
{
	char		name[64];
	void	   *ptr;
} dsm_segs[16];
static int	ndsm_segs;

void *
sift_dsm_try(const char *name, Size size, SiftDsmInit init)
{
	void	   *p = NULL;

	pthread_mutex_lock(&dsm_mu);
	for (int i = 0; i < ndsm_segs; i++)
		if (strcmp(dsm_segs[i].name, name) == 0)
		{
			p = dsm_segs[i].ptr;
			break;
		}
	if (p == NULL)
	{
		p = aligned_alloc(PG_CACHE_LINE_SIZE, TYPEALIGN(PG_CACHE_LINE_SIZE, size));
		SIFT_CHECK(p != NULL);
		memset(p, 0, size);
		if (init != NULL)
			init(p);
		strncpy(dsm_segs[ndsm_segs].name, name, 63);
		dsm_segs[ndsm_segs].ptr = p;
		ndsm_segs++;
	}
	pthread_mutex_unlock(&dsm_mu);
	return p;
}

bool
IsInParallelMode(void)
{
	return false;
}

bool
RecoveryInProgress(void)
{
	return false;
}

void
before_shmem_exit(pg_on_exit_callback fn, Datum arg)
{
}

MemoryContext
sift_cache_create_context(const char *name)
{
	return NULL;
}

static int	fake_dsa_storage;

dsa_area *
dsa_create_ext(int tranche_id, size_t init_segment_size, size_t max_segment_size)
{
	return (dsa_area *) &fake_dsa_storage;
}

dsa_handle
dsa_get_handle(dsa_area *a)
{
	return 1;
}

dsa_area *
dsa_attach(dsa_handle handle)
{
	return (dsa_area *) &fake_dsa_storage;
}

void
dsa_pin(dsa_area *a)
{
}

void
dsa_pin_mapping(dsa_area *a)
{
}

void
dsa_detach(dsa_area *a)
{
}

size_t
dsa_get_total_size(dsa_area *a)
{
	return 0;
}

dsa_pointer
dsa_allocate_extended(dsa_area *a, size_t size, int flags)
{
	void	   *p = malloc(Max(size, (size_t) 1));

	if (p == NULL)
		return InvalidDsaPointer;
	if (flags & DSA_ALLOC_ZERO)
		memset(p, 0, size);
	return (dsa_pointer) (uintptr_t) p;
}

void
dsa_free(dsa_area *a, dsa_pointer dp)
{
	if (dp == InvalidDsaPointer)
		return;
	free((void *) (uintptr_t) dp);
}

void *
dsa_get_address(dsa_area *a, dsa_pointer dp)
{
	return (void *) (uintptr_t) dp;
}

static inline MemoryContext
noop_mcxt_switch(MemoryContext cx)
{
	return cx;
}

static inline void
noop_mcxt_delete(MemoryContext cx)
{
}

#define MemoryContextSwitchTo(cx) noop_mcxt_switch(cx)
#define MemoryContextDelete(cx) noop_mcxt_delete(cx)

static Table *tid_table;

Table *
sift_shm_registry(void)
{
	return tid_table;
}

#include "core/shm/dhash.c"
#include "core/shm/tid_dyn.c"
#include "core/shm/lease.c"
#include "core/shm/lease_retired.c"

static void
reset_shm_state(void)
{
	if (dyn_ctrl != NULL && dyn_area != NULL)
	{
		for (uint32 s = 0; s < SIFT_TID_DYN_SHARDS; s++)
		{
			uint32		nc = pg_atomic_read_u32(&dyn_ctrl->shard[s].nchunks);

			for (uint32 k = 0; k < nc; k++)
			{
				dsa_pointer dp = pg_atomic_exchange_u64(&dyn_ctrl->shard[s].chunk_dp[k], InvalidDsaPointer);

				if (dp != InvalidDsaPointer)
					dsa_free(dyn_area, dp);
			}
			pg_atomic_write_u32(&dyn_ctrl->shard[s].nchunks, 0);
		}
	}
	free(tid_table);
	tid_table = aligned_alloc(PG_CACHE_LINE_SIZE, TYPEALIGN(PG_CACHE_LINE_SIZE, sizeof(Table)));
	SIFT_CHECK(tid_table != NULL);
	memset(tid_table, 0, sizeof(Table));

	if (lease_table != NULL)
	{
		for (int i = 0; i < SIFT_TID_SHARDS; i++)
			pg_atomic_write_u32(&lease_table->tid_idx.overflow[i], 0);
		for (int i = 0; i < SIFT_SHM_TID_LEASES; i++)
			pg_atomic_write_u32(&lease_table->tid_idx.home_shard[i], 0);
		pg_atomic_write_u32(&lease_table->tid_idx.unleased_total, 0);
		pg_atomic_write_u32(&lease_table->tid_idx.unleased_overflow, 0);
		lease_table->tid_idx.unleased_used = 0;
		memset(lease_table->tid_idx.unleased, 0, sizeof(lease_table->tid_idx.unleased));
	}
	SIFT_CHECK(lease_registry() != NULL);
	SIFT_CHECK(dyn_ctrl_get() != NULL);
	sift_tid_dyn_test_disable(false);
}

/*
 * 1. Deterministic single-thread model test:
 *    - absent registry (t == NULL) returns false
 *    - untouched shard (nc == 0) keeps next_vblock
 *    - inline exhaustion (32) -> multi-chunk dynamic DSA (70 > 64) -> disabled-DSA cross-shard spill (4)
 *    - distinct lo values, idle retirement across all three tiers, stale wake failure,
 *      overflow tag cleanup, unleased accounting, and cursor clamping.
 */
static void
test_mixed_inline_dynamic_spill_and_retire(void)
{
	RelFileLocator loc = {.spcOid = 1663, .dbOid = 5, .relNumber = 30001};
	RelFileLocator other = {.spcOid = 1663, .dbOid = 5, .relNumber = 30002};
	enum { N_INLINE = SIFT_TID_PER_SHARD, N_DYN = 70, N_SPILL = 4, N_TOTAL = N_INLINE + N_DYN + N_SPILL };
	int			slots[N_TOTAL];
	uint64		seqs[N_TOTAL];
	uint64		floor = 0;
	uint32		sh;

	reset_shm_state();
	tls_procno = 5;
	sh = tid_shard_of(&loc);

	/* Absent registry returns false */
	{
		Table	   *saved = tid_table;

		tid_table = NULL;
		floor = 777;
		SIFT_CHECK(!sift_shm_tid_lease_floor(&loc, 5000, &floor));
		SIFT_CHECK(sift_shm_tid_lease_acquire(&loc, &seqs[0]) == -1);
		SIFT_CHECK(!sift_shm_tid_unleased(&loc, 1));
		tid_table = saved;
	}

	/* Untouched shard with nc == 0 keeps next_vblock */
	floor = 0;
	SIFT_CHECK(sift_shm_tid_lease_floor(&loc, 5000, &floor));
	SIFT_CHECKF(floor == 5000, "empty shard floor=%llu expected 5000", (unsigned long long) floor);

	/* Acquire 32 inline slots */
	for (int i = 0; i < N_INLINE; i++)
	{
		slots[i] = sift_shm_tid_lease_acquire(&loc, &seqs[i]);
		SIFT_CHECKF(slots[i] >= 0 && slots[i] < SIFT_SHM_TID_LEASES,
					"inline[%d] got slot %d", i, slots[i]);
		SIFT_CHECK((uint32) slots[i] / SIFT_TID_PER_SHARD == sh);
		sift_shm_tid_lease_set(slots[i], (uint64) (1000 + i));
	}

	/* Acquire 70 dynamic slots (> 1 chunk of 64, so nchunks >= 2) */
	for (int i = 0; i < N_DYN; i++)
	{
		int			k = N_INLINE + i;

		slots[k] = sift_shm_tid_lease_acquire(&loc, &seqs[k]);
		SIFT_CHECKF(slots[k] >= SIFT_SHM_TID_LEASES,
					"dynamic[%d] got non-dynamic slot %d", i, slots[k]);
		sift_shm_tid_lease_set(slots[k], (uint64) (2000 + i));
	}
	SIFT_CHECKF(pg_atomic_read_u32(&dyn_ctrl->shard[sh].nchunks) == 2,
				"expected 2 dynamic chunks, got %u",
				pg_atomic_read_u32(&dyn_ctrl->shard[sh].nchunks));

	/* Disable DSA to force cross-shard spill for 4 more leases */
	sift_tid_dyn_test_disable(true);
	for (int i = 0; i < N_SPILL; i++)
	{
		int			k = N_INLINE + N_DYN + i;

		slots[k] = sift_shm_tid_lease_acquire(&loc, &seqs[k]);
		SIFT_CHECKF(slots[k] >= 0 && slots[k] < SIFT_SHM_TID_LEASES,
					"spill[%d] got slot %d", i, slots[k]);
		SIFT_CHECK((uint32) slots[k] / SIFT_TID_PER_SHARD != sh);
		SIFT_CHECK(pg_atomic_read_u32(&lease_table->tid_idx.home_shard[slots[k]]) == sh + 1);
		sift_shm_tid_lease_set(slots[k], (uint64) (500 + i));
	}
	sift_tid_dyn_test_disable(false);
	SIFT_CHECKF(pg_atomic_read_u32(&lease_table->tid_idx.overflow[sh]) == N_SPILL,
				"overflow[%u]=%u expected %d",
				sh, pg_atomic_read_u32(&lease_table->tid_idx.overflow[sh]), N_SPILL);

	/* Active minimum across all three tiers is spill[0] = 500 */
	SIFT_CHECK(sift_shm_tid_lease_floor(&loc, 5000, &floor));
	SIFT_CHECKF(floor == 500, "all-active floor=%llu expected 500", (unsigned long long) floor);

	/* Unrelated relation on another shard is unaffected (nc == 0) */
	SIFT_CHECK(sift_shm_tid_lease_floor(&other, 5000, &floor));
	SIFT_CHECKF(floor == 5000, "other relation floor=%llu expected 5000", (unsigned long long) floor);

	/* Mark the lowest slots in all three tiers idle: spill[0..1], inline[0], dynamic[0] */
	sift_shm_tid_lease_idle(slots[N_INLINE + N_DYN + 0]);
	sift_shm_tid_lease_idle(slots[N_INLINE + N_DYN + 1]);
	sift_shm_tid_lease_idle(slots[0]);
	sift_shm_tid_lease_idle(slots[N_INLINE + 0]);

	/* Wake with stale seq must fail; wake with current seq succeeds on inline[0] */
	SIFT_CHECK(!sift_shm_tid_lease_wake(slots[0], seqs[0] + 99));
	SIFT_CHECK(sift_shm_tid_lease_wake(slots[0], seqs[0]));
	/* Put inline[0] back to idle so floor retires it */
	sift_shm_tid_lease_idle(slots[0]);

	/* Floor scan retires idle slots across inline, dynamic, and spill; new min is spill[2] = 502 */
	SIFT_CHECK(sift_shm_tid_lease_floor(&loc, 5000, &floor));
	SIFT_CHECKF(floor == 502, "post-retire floor=%llu expected 502", (unsigned long long) floor);
	SIFT_CHECKF(pg_atomic_read_u32(&lease_table->tid_idx.overflow[sh]) == N_SPILL - 2,
				"overflow[%u] after retiring 2 spills = %u expected %d",
				sh, pg_atomic_read_u32(&lease_table->tid_idx.overflow[sh]), N_SPILL - 2);

	/* Retired slots cannot be woken even with their old seq */
	SIFT_CHECK(!sift_shm_tid_lease_wake(slots[0], seqs[0]));
	SIFT_CHECK(!sift_shm_tid_lease_wake(slots[N_INLINE + 0], seqs[N_INLINE + 0]));
	SIFT_CHECK(!sift_shm_tid_lease_wake(slots[N_INLINE + N_DYN + 0], seqs[N_INLINE + N_DYN + 0]));

	/* Release remaining spill slots; floor moves to inline[1] = 1001 and overflow drops to 0 */
	sift_shm_tid_lease_release(slots[N_INLINE + N_DYN + 2], seqs[N_INLINE + N_DYN + 2]);
	sift_shm_tid_lease_release(slots[N_INLINE + N_DYN + 3], seqs[N_INLINE + N_DYN + 3]);
	SIFT_CHECK(pg_atomic_read_u32(&lease_table->tid_idx.overflow[sh]) == 0);
	SIFT_CHECK(sift_shm_tid_lease_floor(&loc, 5000, &floor));
	SIFT_CHECKF(floor == 1001, "after spill release floor=%llu expected 1001", (unsigned long long) floor);

	/* Release remaining inline slots; floor moves to dynamic[1] = 2001 */
	for (int i = 1; i < N_INLINE; i++)
		sift_shm_tid_lease_release(slots[i], seqs[i]);
	SIFT_CHECK(sift_shm_tid_lease_floor(&loc, 5000, &floor));
	SIFT_CHECKF(floor == 2001, "after inline release floor=%llu expected 2001", (unsigned long long) floor);

	/* Unleased writer forces floor=0 for this relation, then clears cleanly */
	SIFT_CHECK(sift_shm_tid_unleased(&loc, 1));
	SIFT_CHECK(sift_shm_tid_lease_floor(&loc, 5000, &floor));
	SIFT_CHECKF(floor == 0, "unleased writer must clamp floor=0 (got %llu)", (unsigned long long) floor);
	SIFT_CHECK(sift_shm_tid_lease_floor(&other, 5000, &floor));
	SIFT_CHECKF(floor == 5000, "exact unleased must not clamp other relation (got %llu)", (unsigned long long) floor);
	SIFT_CHECK(sift_shm_tid_unleased(&loc, -1));
	SIFT_CHECK(sift_shm_tid_lease_floor(&loc, 5000, &floor));
	SIFT_CHECKF(floor == 2001, "after unleased clear floor=%llu expected 2001", (unsigned long long) floor);

	/* Release all remaining dynamic slots; floor advances to next_vblock */
	for (int i = 1; i < N_DYN; i++)
		sift_shm_tid_lease_release(slots[N_INLINE + i], seqs[N_INLINE + i]);
	SIFT_CHECK(sift_shm_tid_lease_floor(&loc, 5000, &floor));
	SIFT_CHECKF(floor == 5000, "after all released floor=%llu expected 5000", (unsigned long long) floor);
}

/*
 * 2. Multi-thread TSan stress test:
 *    Pre-fill the target shard's 32 inline slots so writers churn dynamic chunks
 *    (acquire -> set lo -> idle / wake / release) while floor readers scan concurrently.
 *    Verifies no data race on locator/owner/seq/lo and no unsafe floor above an active pinned writer.
 */
#define STRESS_WRITERS	4
#define STRESS_READERS	2
#if defined(__SANITIZE_THREAD__) || defined(__SANITIZE_ADDRESS__)
#define STRESS_OPS		200
#else
#define STRESS_OPS		400
#endif

static const RelFileLocator stress_loc_a = {.spcOid = 1663, .dbOid = 7, .relNumber = 41001};
static const RelFileLocator stress_loc_b = {.spcOid = 1663, .dbOid = 7, .relNumber = 41002};
static pg_atomic_uint32 stress_stop;
static pg_atomic_uint64 stress_unsafe_floors;
static pthread_barrier_t stress_start;
static uint64 stress_pinned_lo;

static void *
stress_writer(void *arg)
{
	int			id = (int) (intptr_t) arg;

	tls_procno = 10 + id;
	pthread_barrier_wait(&stress_start);
	for (int i = 0; i < STRESS_OPS; i++)
	{
		const RelFileLocator *loc = ((i + id) & 1) == 0 ? &stress_loc_a : &stress_loc_b;
		uint64		seq = 0;
		int			slot = sift_shm_tid_lease_acquire(loc, &seq);

		SIFT_CHECK(slot >= 0);
		sift_shm_tid_lease_set(slot, stress_pinned_lo + 100 + (uint64) (i & 63));
		if ((i % 3) == 0)
		{
			sift_shm_tid_lease_idle(slot);
			if ((i % 6) == 0)
			{
				if (sift_shm_tid_lease_wake(slot, seq))
					sift_shm_tid_lease_release(slot, seq);
			}
			else
			{
				/* Leave idle for a reader or another writer to retire/reuse */
			}
		}
		else
		{
			sift_shm_tid_lease_release(slot, seq);
		}
	}
	return NULL;
}

static void
stress_read_floor(void)
{
	uint64		floor = 0;

	SIFT_CHECK(sift_shm_tid_lease_floor(&stress_loc_a, 999999, &floor));
	if (floor > stress_pinned_lo)
		pg_atomic_fetch_add_u64(&stress_unsafe_floors, 1);
}

static void *
stress_reader(void *arg)
{
	int			id = (int) (intptr_t) arg;

	tls_procno = 30 + id;
	stress_read_floor();
	pthread_barrier_wait(&stress_start);
	while (pg_atomic_read_u32(&stress_stop) == 0)
		stress_read_floor();
	return NULL;
}

static void
test_concurrent_dynamic_writers_and_floor_readers(void)
{
	pthread_t	writers[STRESS_WRITERS];
	pthread_t	readers[STRESS_READERS];
	int			pin_slots[SIFT_TID_PER_SHARD];
	uint64		pin_seqs[SIFT_TID_PER_SHARD];
	int			dyn_pin_slot;
	uint64		dyn_pin_seq = 0;
	uint64		floor = 0;

	reset_shm_state();
	tls_procno = 2;
	stress_pinned_lo = 12345;
	pg_atomic_init_u32(&stress_stop, 0);
	pg_atomic_init_u64(&stress_unsafe_floors, 0);
	SIFT_CHECK(pthread_barrier_init(&stress_start, NULL, STRESS_READERS + STRESS_WRITERS) == 0);

	/* Fill all 32 inline slots of stress_loc_a's shard so writers hit dynamic chunks */
	for (int i = 0; i < SIFT_TID_PER_SHARD; i++)
	{
		pin_slots[i] = sift_shm_tid_lease_acquire(&stress_loc_a, &pin_seqs[i]);
		SIFT_CHECK(pin_slots[i] >= 0 && pin_slots[i] < SIFT_SHM_TID_LEASES);
		sift_shm_tid_lease_set(pin_slots[i], 500000);
	}
	/* Hold one active dynamic lease at stress_pinned_lo so floor must never exceed it */
	dyn_pin_slot = sift_shm_tid_lease_acquire(&stress_loc_a, &dyn_pin_seq);
	SIFT_CHECK(dyn_pin_slot >= SIFT_SHM_TID_LEASES);
	sift_shm_tid_lease_set(dyn_pin_slot, stress_pinned_lo);

	for (int i = 0; i < STRESS_READERS; i++)
		SIFT_CHECK(pthread_create(&readers[i], NULL, stress_reader, (void *) (intptr_t) i) == 0);
	for (int i = 0; i < STRESS_WRITERS; i++)
		SIFT_CHECK(pthread_create(&writers[i], NULL, stress_writer, (void *) (intptr_t) i) == 0);

	for (int i = 0; i < STRESS_WRITERS; i++)
		SIFT_CHECK(pthread_join(writers[i], NULL) == 0);
	pg_atomic_write_u32(&stress_stop, 1);
	for (int i = 0; i < STRESS_READERS; i++)
		SIFT_CHECK(pthread_join(readers[i], NULL) == 0);

	SIFT_CHECKF(pg_atomic_read_u64(&stress_unsafe_floors) == 0,
				"observed %llu unsafe floors > pinned lo %llu",
				(unsigned long long) pg_atomic_read_u64(&stress_unsafe_floors),
				(unsigned long long) stress_pinned_lo);
	SIFT_CHECK(pthread_barrier_destroy(&stress_start) == 0);

	/* Release pinned dynamic + inline leases; idle leftovers are retired by floor scan */
	sift_shm_tid_lease_release(dyn_pin_slot, dyn_pin_seq);
	for (int i = 0; i < SIFT_TID_PER_SHARD; i++)
		sift_shm_tid_lease_release(pin_slots[i], pin_seqs[i]);
	SIFT_CHECK(sift_shm_tid_lease_floor(&stress_loc_a, 999999, &floor));
	SIFT_CHECKF(floor == 999999, "post-stress floor=%llu expected 999999", (unsigned long long) floor);
}

int
main(void)
{
	test_mixed_inline_dynamic_spill_and_retire();
	test_concurrent_dynamic_writers_and_floor_readers();
	reset_shm_state();
	free(tid_table);
	tid_table = NULL;
	for (int i = 0; i < ndsm_segs; i++)
		free(dsm_segs[i].ptr);
	ndsm_segs = 0;
	return sift_check_summary();
}
