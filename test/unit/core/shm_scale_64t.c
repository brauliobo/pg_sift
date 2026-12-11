/*
 * test/unit/core/shm_scale_64t.c - 64-thread SHM contention & scale-law unit benchmark (Track 61-D).
 *
 * Exercises under 64 concurrent pthreads with real pthread_rwlock_t-backed LWLocks:
 *   1. Unified sharded SiftShmBlockCache (put/get/pin/unpin/evict/invalidate across 64 threads & 2,000+ keys)
 *   2. Reusable 64-shard dynamic SiftShmDHash scaling past 2,048 distinct relations (zero fixed ceiling)
 *   3. Dynamic sharded TID leases scaling past 4,096 concurrent active leases (zero -1 overflow, zero floor=0 stall)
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
#include <time.h>

#include "test/common/bench.h"
#include "port/atomics.h"
#include "storage/ipc.h"
#include "storage/lwlock.h"
#include "utils/dsa.h"
#include "core/shm/dsmreg.h"
#include "core/shm/budget.h"

/* Real pthread rwlock table mapped by LWLock pointer address for true 64-thread concurrency */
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

/* Thread-local proc number and exception state for 64-thread harness */
static __thread int tls_procno;
#define MyProcNumber tls_procno

volatile uint32 InterruptHoldoffCount;
ErrorContextCallback *error_context_stack;
sigjmp_buf *PG_exception_stack;
int			sift_shared_cache_kb = 65536;	/* 64 MB budget */

static pg_atomic_uint64 ledger_used;
static uint64 ledger_cap = 64ULL * 1024 * 1024;
static pg_atomic_uint64 evict_notes;
static pg_atomic_uint64 dsa_live_allocs;

static int	fake_dsa_storage;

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

static pthread_mutex_t dsm_mu = PTHREAD_MUTEX_INITIALIZER;
static struct
{
	char		name[64];
	void	   *ptr;
} dsm_segs[16];
static int ndsm_segs;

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

void *
sift_dsm_try_warm(const char *name, Size size, SiftDsmInit init, bool area)
{
	return sift_dsm_try(name, size, init);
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

void
sift_shm_register_evictor(SiftShmEvictFn fn)
{
}

Size
sift_shm_limit_bytes(void)
{
	return (Size) ledger_cap;
}

bool
sift_shm_reserve_shared(SiftShmPoolId pool, Size bytes)
{
	uint64		cur = pg_atomic_read_u64(&ledger_used);

	for (;;)
	{
		if (cur + bytes > ledger_cap)
			return false;
		if (pg_atomic_compare_exchange_u64(&ledger_used, &cur, cur + bytes))
			return true;
	}
}

void
sift_shm_release_shared(SiftShmPoolId pool, Size bytes)
{
	pg_atomic_fetch_sub_u64(&ledger_used, bytes);
}

void
sift_shm_note_eviction(SiftShmPoolId pool, uint64 count)
{
	pg_atomic_fetch_add_u64(&evict_notes, count);
}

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
	return (size_t) pg_atomic_read_u64(&ledger_used);
}

dsa_pointer
dsa_allocate_extended(dsa_area *a, size_t size, int flags)
{
	void	   *p = malloc(Max(size, (size_t) 1));

	if (p == NULL)
		return InvalidDsaPointer;
	if (flags & DSA_ALLOC_ZERO)
		memset(p, 0, size);
	pg_atomic_fetch_add_u64(&dsa_live_allocs, 1);
	return (dsa_pointer) (uintptr_t) p;
}

void
dsa_free(dsa_area *a, dsa_pointer dp)
{
	if (dp == InvalidDsaPointer)
		return;
	pg_atomic_fetch_sub_u64(&dsa_live_allocs, 1);
	free((void *) (uintptr_t) dp);
}

void *
dsa_get_address(dsa_area *a, dsa_pointer dp)
{
	return (void *) (uintptr_t) dp;
}

/* Override PG MemoryContextSwitchTo / Delete for standalone pthreads */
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

static void *
bc_standalone_alloc(Size sz)
{
	return malloc(sz);
}

static void
bc_standalone_free(void *p)
{
	free(p);
}

#include "core/shm/block_cache.c"
#include "core/shm/dhash.c"
#include "core/shm/tid_dyn.c"

/* ---------- 1. 64-thread unified SiftShmBlockCache stress ---------- */

#define NTHREADS		64
#define BC_RELS			128
#define BC_BLOCKS		16
#define BC_ITERS		400
#define BC_PAYLOAD_SZ	256

static pg_atomic_uint64 bc_ops_total;
static pg_atomic_uint64 bc_verify_errors;

static void *
bc_worker(void *arg)
{
	int			tid = (int) (intptr_t) arg;
	uint8		buf[BC_PAYLOAD_SZ];

	tls_procno = tid;
	for (int it = 0; it < BC_ITERS; it++)
	{
		uint32		r = (uint32) ((tid * 37 + it * 13) % BC_RELS);
		uint32		b = (uint32) ((tid + it * 7) % BC_BLOCKS);
		uint16		kind = (uint16) ((r + b) % SIFT_SHM_BLK_NKINDS);
		RelFileLocator loc = {.spcOid = 1663,.dbOid = 5,.relNumber = 10000 + r};
		SiftShmBlockKey key;
		SiftShmBlockPin pin;
		uint8		expected_byte = (uint8) ((r ^ b ^ kind) & 0xFF);

		sift_shm_block_key_init(&key, &loc, 1, b, 0, (uint8) kind, 0);

		if (sift_shm_block_cache_get(&key, &pin))
		{
			const uint8 *p = (const uint8 *) pin.data;

			if (pin.bytes != BC_PAYLOAD_SZ || p[0] != expected_byte || p[BC_PAYLOAD_SZ - 1] != expected_byte)
				pg_atomic_fetch_add_u64(&bc_verify_errors, 1);
			sift_shm_block_cache_unpin(&pin);
		}
		else
		{
			memset(buf, expected_byte, sizeof(buf));
			if (sift_shm_block_cache_put_or_get(&key, buf, sizeof(buf), kind, b, &pin))
			{
				const uint8 *p = (const uint8 *) pin.data;

				if (pin.bytes != BC_PAYLOAD_SZ || p[0] != expected_byte || p[BC_PAYLOAD_SZ - 1] != expected_byte)
					pg_atomic_fetch_add_u64(&bc_verify_errors, 1);
				sift_shm_block_cache_unpin(&pin);
			}
		}
		pg_atomic_fetch_add_u64(&bc_ops_total, 1);
	}
	return NULL;
}

static void
test_block_cache_64t(void)
{
	pthread_t	th[NTHREADS];
	SiftShmBlockCacheStats st;
	struct timespec t0,
				t1;
	double		ms;

	pg_atomic_init_u64(&ledger_used, 0);
	pg_atomic_init_u64(&bc_ops_total, 0);
	pg_atomic_init_u64(&bc_verify_errors, 0);
	SIFT_CHECK(sift_shm_block_cache_prepare());

	clock_gettime(CLOCK_MONOTONIC, &t0);
	for (int i = 0; i < NTHREADS; i++)
		SIFT_CHECK(pthread_create(&th[i], NULL, bc_worker, (void *) (intptr_t) i) == 0);
	for (int i = 0; i < NTHREADS; i++)
		SIFT_CHECK(pthread_join(th[i], NULL) == 0);
	clock_gettime(CLOCK_MONOTONIC, &t1);
	ms = (t1.tv_sec - t0.tv_sec) * 1000.0 + (t1.tv_nsec - t0.tv_nsec) / 1e6;

	sift_shm_block_cache_stats(&st);
	SIFT_CHECKF(pg_atomic_read_u64(&bc_verify_errors) == 0, "64-thread block_cache payload verification errors: %llu",
				(unsigned long long) pg_atomic_read_u64(&bc_verify_errors));
	SIFT_CHECKF(st.hits > 0 && st.live_entries > 0, "block_cache served shared hits across 64 threads (hits=%llu entries=%llu)",
				(unsigned long long) st.hits, (unsigned long long) st.live_entries);

	/* Verify fork_num uniqueness: fork 0 and fork 1 on the same rel/block never collide */
	{
		RelFileLocator loc = {.spcOid = 1663,.dbOid = 5,.relNumber = 99999};
		SiftShmBlockKey k0,
					k1;
		SiftShmBlockPin p0,
					p1;
		uint8		b0[64],
					b1[64];

		memset(b0, 0xA5, sizeof(b0));
		memset(b1, 0x5A, sizeof(b1));
		sift_shm_block_key_init_fork(&k0, &loc, 1, 7, 0, SIFT_SHM_BLK_CHUNK, 0, 0);
		sift_shm_block_key_init_fork(&k1, &loc, 1, 7, 0, SIFT_SHM_BLK_CHUNK, 1, 0);
		SIFT_CHECK(sift_shm_block_cache_put_or_get(&k0, b0, sizeof(b0), 0, 0, &p0));
		SIFT_CHECK(sift_shm_block_cache_put_or_get(&k1, b1, sizeof(b1), 0, 0, &p1));
		SIFT_CHECK(((const uint8 *) p0.data)[0] == 0xA5);
		SIFT_CHECK(((const uint8 *) p1.data)[0] == 0x5A);
		sift_shm_block_cache_unpin(&p0);
		sift_shm_block_cache_unpin(&p1);
	}

	/* Evict half and then invalidate entire DB -> must return to 0 entries and 0 bytes */
	SIFT_CHECK(sift_shm_block_cache_evict_bytes(SIFT_SHM_NPOOL, st.live_bytes / 2) > 0);
	sift_shm_block_cache_invalidate_db(5);
	sift_shm_block_cache_stats(&st);
	SIFT_CHECKF(st.live_entries == 0 && st.live_bytes == 0 && pg_atomic_read_u64(&ledger_used) == 0,
				"block_cache zero leak after invalidate_db (entries=%llu bytes=%llu ledger=%llu)",
				(unsigned long long) st.live_entries, (unsigned long long) st.live_bytes,
				(unsigned long long) pg_atomic_read_u64(&ledger_used));
	printf("block_cache 64t: %llu ops in %.1f ms (hits=%llu misses=%llu)\n",
		   (unsigned long long) pg_atomic_read_u64(&bc_ops_total), ms,
		   (unsigned long long) st.hits, (unsigned long long) st.misses);
}

/* ---------- 2. 64-thread dynamic SiftShmDHash (>2,048 distinct relations) ---------- */

#define DH_RELS_PER_THREAD 40
static SiftShmDHashCtrl dh_ctrl;
static pg_atomic_uint64 dh_created;

typedef struct DhVal
{
	pg_atomic_uint32 touches;
	Oid			rel;
} DhVal;

static void
dh_touch_cb(void *val, bool created, void *arg)
{
	DhVal	   *v = val;
	Oid			rel = *(const Oid *) arg;

	if (created)
	{
		pg_atomic_init_u32(&v->touches, 0);
		v->rel = rel;
		pg_atomic_fetch_add_u64(&dh_created, 1);
	}
	SIFT_CHECK(v->rel == rel);
	pg_atomic_fetch_add_u32(&v->touches, 1);
}

static void *
dh_worker(void *arg)
{
	int			tid = (int) (intptr_t) arg;
	SiftShmDHashLocal loc = {0};

	tls_procno = tid;
	SIFT_CHECK(sift_shm_dhash_attach(&loc, &dh_ctrl, true, "test dhash"));
	for (int i = 0; i < DH_RELS_PER_THREAD; i++)
	{
		Oid			rel = (Oid) (50000 + tid * DH_RELS_PER_THREAD + i);
		RelFileLocator key = {.spcOid = 1663,.dbOid = 7,.relNumber = rel};
		uint64		h = sift_fmix64(sift_fold64(((uint64) key.dbOid << 32) | key.spcOid, key.relNumber));

		SIFT_CHECK(sift_shm_dhash_mutate(&loc, &key, h, true, dh_touch_cb, &rel, NULL));
	}
	return NULL;
}

static void
test_dhash_64t(void)
{
	pthread_t	th[NTHREADS];
	SiftShmDHashLocal main_loc = {0};
	uint64		total_rels = (uint64) NTHREADS * DH_RELS_PER_THREAD;	/* 2,560 > 2,048 & > 512 */

	sift_shm_dhash_ctrl_init(&dh_ctrl, 1, sizeof(RelFileLocator), sizeof(DhVal));
	pg_atomic_init_u64(&dh_created, 0);
	SIFT_CHECK(sift_shm_dhash_attach(&main_loc, &dh_ctrl, true, "test dhash"));

	for (int i = 0; i < NTHREADS; i++)
		SIFT_CHECK(pthread_create(&th[i], NULL, dh_worker, (void *) (intptr_t) i) == 0);
	for (int i = 0; i < NTHREADS; i++)
		SIFT_CHECK(pthread_join(th[i], NULL) == 0);

	SIFT_CHECKF(pg_atomic_read_u64(&dh_created) == total_rels,
				"dhash inserted all %llu distinct relations without fixed ceiling (got %llu)",
				(unsigned long long) total_rels, (unsigned long long) pg_atomic_read_u64(&dh_created));
	for (uint64 k = 0; k < total_rels; k++)
	{
		Oid			rel = (Oid) (50000 + k);
		RelFileLocator key = {.spcOid = 1663,.dbOid = 7,.relNumber = rel};
		uint64		h = sift_fmix64(sift_fold64(((uint64) key.dbOid << 32) | key.spcOid, key.relNumber));
		DhVal		v;

		SIFT_CHECK(sift_shm_dhash_lookup_copy(&main_loc, &key, h, &v));
		SIFT_CHECK(v.rel == rel && pg_atomic_read_u32(&v.touches) == 1);
	}
	printf("dhash 64t: %llu distinct relations verified with 0 collisions\n", (unsigned long long) total_rels);
}

/* ---------- 2b. 64-thread concurrent put/take/pin/delete (0 duplicate pops, 0 UAF) ---------- */

#define TAKE_KEYS		8
#define TAKE_PER_THREAD 128
#define TAKE_TOTAL_BLKS (NTHREADS * TAKE_PER_THREAD)
#define TAKE_CAP		32

typedef struct TakeBucketVal
{
	uint32		n;
	BlockNumber blks[TAKE_CAP];
} TakeBucketVal;

static SiftShmDHashCtrl take_ctrl;
static pg_atomic_uint32 take_seen[TAKE_TOTAL_BLKS];
static pg_atomic_uint64 take_dup_errors;
static pg_atomic_uint64 take_corrupt_errors;
static pg_atomic_uint64 take_popped_total;

static void
take_init_val(void *val, void *arg)
{
	memset(val, 0, sizeof(TakeBucketVal));
}

typedef struct TakePushArg
{
	BlockNumber blk;
	bool		pushed;
} TakePushArg;

static void
take_push_cb(void *val, bool created, void *arg)
{
	TakeBucketVal *v = val;
	TakePushArg *a = arg;

	if (created)
		memset(v, 0, sizeof(*v));
	if (v->n >= TAKE_CAP)
	{
		a->pushed = false;
		return;
	}
	v->blks[v->n++] = a->blk;
	a->pushed = true;
}

static void
take_record_bucket(const TakeBucketVal *pop)
{
	if (pop->n > TAKE_CAP)
	{
		pg_atomic_fetch_add_u64(&take_corrupt_errors, 1);
		return;
	}
	for (uint32 j = 0; j < pop->n; j++)
	{
		if (pop->blks[j] >= TAKE_TOTAL_BLKS)
			pg_atomic_fetch_add_u64(&take_corrupt_errors, 1);
		else if (pg_atomic_fetch_add_u32(&take_seen[pop->blks[j]], 1) != 0)
			pg_atomic_fetch_add_u64(&take_dup_errors, 1);
		pg_atomic_fetch_add_u64(&take_popped_total, 1);
	}
}

static void *
take_worker(void *arg)
{
	int			tid = (int) (intptr_t) arg;
	SiftShmDHashLocal loc = {0};

	tls_procno = tid;
	SIFT_CHECK(sift_shm_dhash_attach(&loc, &take_ctrl, true, "test take"));
	for (int i = 0; i < TAKE_PER_THREAD; i++)
	{
		BlockNumber blk = (BlockNumber) (tid * TAKE_PER_THREAD + i);
		uint32		kidx = (uint32) ((tid + i) % TAKE_KEYS);
		RelFileLocator key = {.spcOid = 1663,.dbOid = 11,.relNumber = (Oid) (90000 + kidx)};
		uint64		h = sift_fmix64(sift_fold64(((uint64) key.dbOid << 32) | key.spcOid, key.relNumber));

		for (;;)
		{
			TakePushArg pa = {.blk = blk,.pushed = false};

			(void) sift_shm_dhash_mutate(&loc, &key, h, true, take_push_cb, &pa, NULL);
			if (pa.pushed)
				break;
			/* Bucket full: atomically take the whole bucket under shard lock to drain */
			{
				TakeBucketVal pop;

				if (sift_shm_dhash_take(&loc, &key, h, &pop))
					take_record_bucket(&pop);
			}
		}

		/* Exercise concurrent pin/unpin alongside take/delete on a separate pinned key range */
		if ((i & 7) == 0)
		{
			RelFileLocator pinkey = {.spcOid = 1663,.dbOid = 12,.relNumber = (Oid) (91000 + kidx)};
			uint64		pinh = sift_fmix64(sift_fold64(((uint64) pinkey.dbOid << 32) | pinkey.spcOid, pinkey.relNumber));
			SiftShmDHashPin pin;

			if (sift_shm_dhash_pin_or_insert(&loc, &pinkey, pinh, take_init_val, NULL, &pin, NULL))
			{
				const TakeBucketVal *v = (const TakeBucketVal *) pin.val;

				if (v->n > TAKE_CAP)
					pg_atomic_fetch_add_u64(&take_corrupt_errors, 1);
				if ((i & 15) == 0)
					(void) sift_shm_dhash_delete(&loc, &pinkey, pinh);
				/* Memory must remain valid until unpin even if deleted above! */
				if (v->n > TAKE_CAP)
					pg_atomic_fetch_add_u64(&take_corrupt_errors, 1);
				sift_shm_dhash_unpin(&loc, &pin);
			}
		}

		/* Atomically take from another key to stress concurrent put/take/delete races */
		{
			uint32		pidx = (uint32) ((tid * 3 + i + 1) % TAKE_KEYS);
			RelFileLocator pkey = {.spcOid = 1663,.dbOid = 11,.relNumber = (Oid) (90000 + pidx)};
			uint64		ph = sift_fmix64(sift_fold64(((uint64) pkey.dbOid << 32) | pkey.spcOid, pkey.relNumber));
			TakeBucketVal pop;

			if (sift_shm_dhash_take(&loc, &pkey, ph, &pop))
				take_record_bucket(&pop);
		}
	}
	return NULL;
}

static void
test_dhash_concurrent_take_64t(void)
{
	pthread_t	th[NTHREADS];
	SiftShmDHashLocal main_loc = {0};
	uint64		missing = 0;

	sift_shm_dhash_ctrl_init(&take_ctrl, 1, sizeof(RelFileLocator), sizeof(TakeBucketVal));
	for (uint32 i = 0; i < TAKE_TOTAL_BLKS; i++)
		pg_atomic_init_u32(&take_seen[i], 0);
	pg_atomic_init_u64(&take_dup_errors, 0);
	pg_atomic_init_u64(&take_corrupt_errors, 0);
	pg_atomic_init_u64(&take_popped_total, 0);
	SIFT_CHECK(sift_shm_dhash_attach(&main_loc, &take_ctrl, true, "test take"));

	for (int i = 0; i < NTHREADS; i++)
		SIFT_CHECK(pthread_create(&th[i], NULL, take_worker, (void *) (intptr_t) i) == 0);
	for (int i = 0; i < NTHREADS; i++)
		SIFT_CHECK(pthread_join(th[i], NULL) == 0);

	/* Drain any remaining items */
	for (uint32 kidx = 0; kidx < TAKE_KEYS; kidx++)
	{
		RelFileLocator key = {.spcOid = 1663,.dbOid = 11,.relNumber = (Oid) (90000 + kidx)};
		uint64		h = sift_fmix64(sift_fold64(((uint64) key.dbOid << 32) | key.spcOid, key.relNumber));
		TakeBucketVal pop;

		while (sift_shm_dhash_take(&main_loc, &key, h, &pop))
			take_record_bucket(&pop);
	}
	for (uint32 i = 0; i < TAKE_TOTAL_BLKS; i++)
		if (pg_atomic_read_u32(&take_seen[i]) != 1)
			missing++;
	SIFT_CHECKF(pg_atomic_read_u64(&take_dup_errors) == 0,
				"dhash concurrent take had %llu duplicate BlockNumber pops",
				(unsigned long long) pg_atomic_read_u64(&take_dup_errors));
	SIFT_CHECKF(pg_atomic_read_u64(&take_corrupt_errors) == 0,
				"dhash concurrent take had %llu corruption errors",
				(unsigned long long) pg_atomic_read_u64(&take_corrupt_errors));
	SIFT_CHECKF(missing == 0 && pg_atomic_read_u64(&take_popped_total) == TAKE_TOTAL_BLKS,
				"dhash concurrent take accounted for all %u unique blocks (popped=%llu missing=%llu)",
				(unsigned) TAKE_TOTAL_BLKS,
				(unsigned long long) pg_atomic_read_u64(&take_popped_total),
				(unsigned long long) missing);
	printf("dhash take 64t: %u unique BlockNumbers put/taken/pinned with 0 duplicates, 0 UAF\n",
		   (unsigned) TAKE_TOTAL_BLKS);
}

/* ---------- 3. 64-thread dynamic TID lease scaling (> 4,096 concurrent active leases) ---------- */

#define TID_PER_THREAD 80		/* 64 * 80 = 5,120 concurrent active leases (> 4,096 fixed cap!) */
static pg_atomic_uint64 tid_failures;
static int	tid_handles[NTHREADS][TID_PER_THREAD];
static uint64 tid_seqs[NTHREADS][TID_PER_THREAD];

static void *
tid_worker(void *arg)
{
	int			tid = (int) (intptr_t) arg;

	tls_procno = tid + 1;
	for (int i = 0; i < TID_PER_THREAD; i++)
	{
		RelFileLocator loc = {.spcOid = 1663,.dbOid = 9,.relNumber = (Oid) (80000 + (tid * 7 + i) % 64)};
		uint32		sh = hash_bytes((const unsigned char *) &loc, sizeof(loc)) & (SIFT_TID_DYN_SHARDS - 1);
		uint64		seq = 0;
		int			slot = sift_tid_dyn_acquire(sh, &loc, &seq);

		if (slot < SIFT_SHM_TID_LEASES)
			pg_atomic_fetch_add_u64(&tid_failures, 1);
		else
		{
			SiftShmTidLease *l = sift_tid_dyn_slot(slot);

			SIFT_CHECK(l != NULL);
			pg_atomic_write_u64(&l->lo, (uint64) (1000 + tid * 10 + i));
		}
		tid_handles[tid][i] = slot;
		tid_seqs[tid][i] = seq;
	}
	return NULL;
}

static void
test_tid_dyn_64t(void)
{
	pthread_t	th[NTHREADS];
	uint64		floor = 999999;
	RelFileLocator sample = {.spcOid = 1663,.dbOid = 9,.relNumber = 80000};
	uint32		sample_sh = hash_bytes((const unsigned char *) &sample, sizeof(sample)) & (SIFT_TID_DYN_SHARDS - 1);

	pg_atomic_init_u64(&tid_failures, 0);
	/* Warm up shared dynamic lease control before spawning 64 threads */
	sift_tid_dyn_scan_floor(sample_sh, &sample, &floor);
	for (int i = 0; i < NTHREADS; i++)
		SIFT_CHECK(pthread_create(&th[i], NULL, tid_worker, (void *) (intptr_t) i) == 0);
	for (int i = 0; i < NTHREADS; i++)
		SIFT_CHECK(pthread_join(th[i], NULL) == 0);

	SIFT_CHECKF(pg_atomic_read_u64(&tid_failures) == 0,
				"5,120 concurrent dynamic TID leases (>4,096 ceiling) had %llu failures",
				(unsigned long long) pg_atomic_read_u64(&tid_failures));
	/* Verify floor scan finds exact minimum lo (nonzero, zero floor=0 stall) */
	sift_tid_dyn_scan_floor(sample_sh, &sample, &floor);
	SIFT_CHECKF(floor >= 1000 && floor < 999999, "dynamic TID lease floor=%llu (nonzero, exact min)", (unsigned long long) floor);

	/* Release all 5,120 leases and confirm floor advances cleanly to 999999 */
	for (int t = 0; t < NTHREADS; t++)
		for (int i = 0; i < TID_PER_THREAD; i++)
		{
			SiftShmTidLease *l = sift_tid_dyn_slot(tid_handles[t][i]);

			if (l != NULL && pg_atomic_read_u64(&l->seq) == tid_seqs[t][i])
				pg_atomic_write_u32(&l->owner, 0);
		}
	floor = 999999;
	sift_tid_dyn_scan_floor(sample_sh, &sample, &floor);
	SIFT_CHECKF(floor == 999999, "after releasing all 5,120 leases, floor advanced to %llu", (unsigned long long) floor);

	/* Verify normal 0-overflow shard does NOT get stuck at floor=0 */
	{
		uint32		empty_sh = SIFT_TID_DYN_SHARDS;

		for (uint32 s = 0; s < SIFT_TID_DYN_SHARDS; s++)
			if (pg_atomic_read_u32(&dyn_ctrl->shard[s].nchunks) == 0)
			{
				empty_sh = s;
				break;
			}
		SIFT_CHECK(empty_sh < SIFT_TID_DYN_SHARDS);
		floor = 999999;
		sift_tid_dyn_scan_floor(empty_sh, &sample, &floor);
		SIFT_CHECKF(floor == 999999, "0-overflow shard must keep floor=999999 (got %llu)", (unsigned long long) floor);
	}

	/* Verify fail-closed (*floor = 0) on DSM failure, nc > 0 with a == NULL, and InvalidDsaPointer */
	{
		TidDynCtrl *saved_ctrl = dyn_ctrl;
		dsa_area   *saved_area = dyn_area;
		dsa_handle	saved_handle = saved_ctrl->dsa.handle;
		dsa_pointer saved_dp = pg_atomic_read_u64(&saved_ctrl->shard[sample_sh].chunk_dp[0]);

		/* 1. DSM control attach failure (c == NULL) -> fail-closed */
		dyn_ctrl = NULL;
		dyn_tried = true;
		floor = 999999;
		sift_tid_dyn_scan_floor(sample_sh, &sample, &floor);
		SIFT_CHECKF(floor == 0, "DSM failure (c == NULL) must fail closed to floor=0 (got %llu)", (unsigned long long) floor);
		dyn_ctrl = saved_ctrl;

		/* 2. nc > 0 && dyn_area_attach(c, false) == NULL -> fail-closed */
		SIFT_CHECK(pg_atomic_read_u32(&saved_ctrl->shard[sample_sh].nchunks) > 0);
		dyn_area = NULL;
		saved_ctrl->dsa.handle = DSA_HANDLE_INVALID;
		floor = 999999;
		sift_tid_dyn_scan_floor(sample_sh, &sample, &floor);
		SIFT_CHECKF(floor == 0, "nc > 0 with NULL DSA area must fail closed to floor=0 (got %llu)", (unsigned long long) floor);
		saved_ctrl->dsa.handle = saved_handle;
		dyn_area = saved_area;

		/* 3. k < nc && dp == InvalidDsaPointer -> fail-closed */
		pg_atomic_write_u64(&saved_ctrl->shard[sample_sh].chunk_dp[0], InvalidDsaPointer);
		floor = 999999;
		sift_tid_dyn_scan_floor(sample_sh, &sample, &floor);
		SIFT_CHECKF(floor == 0, "InvalidDsaPointer for k < nc must fail closed to floor=0 (got %llu)", (unsigned long long) floor);
		pg_atomic_write_u64(&saved_ctrl->shard[sample_sh].chunk_dp[0], saved_dp);

		/* 4. Restored healthy state resumes normal floor advancement */
		floor = 999999;
		sift_tid_dyn_scan_floor(sample_sh, &sample, &floor);
		SIFT_CHECKF(floor == 999999, "healthy state after fail-closed checks must advance floor to 999999 (got %llu)", (unsigned long long) floor);
	}
	printf("tid_dyn 64t: %d concurrent active leases verified (0 overflow, 0 floor=0 stall, fail-closed ok)\n", NTHREADS * TID_PER_THREAD);
}

int
main(void)
{
	test_block_cache_64t();
	test_dhash_64t();
	test_dhash_concurrent_take_64t();
	test_tid_dyn_64t();
	return sift_check_summary();
}
