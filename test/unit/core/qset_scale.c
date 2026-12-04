/*
 * test/unit/core/qset_scale.c - H16: scalable/DSA quarantine set removes 128 KB static per-backend BSS and fixed 8192 cap.
 */
#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include <sys/mman.h>

#include "test/common/bench.h"
#include "test/common/pgshim.h"
#include "test/common/oom.h"

#include "core/quarantine/set.c"
#include "test/unit/core/shm/stub_lwlock.h"

static int	dummy_dsa;

MemoryContext
sift_cache_create_context(const char *name)
{
	return CurrentMemoryContext;
}

void *
sift_dsm_join(const char *name, Size size, SiftDsmInit init)
{
	return stub_segment(size, init);
}

int
sift_tranche_shared(const char *name)
{
	return 0;
}

dsa_area *
dsa_create_ext(int tranche_id, size_t init_segment_size, size_t max_segment_size)
{
	return (dsa_area *) &dummy_dsa;
}

dsa_handle
dsa_get_handle(dsa_area *a)
{
	return 1;
}

dsa_area *
dsa_attach(dsa_handle handle)
{
	return (dsa_area *) &dummy_dsa;
}

void
dsa_pin(dsa_area *a)
{
}

void
dsa_pin_mapping(dsa_area *a)
{
}

dsa_pointer
dsa_allocate_extended(dsa_area *a, size_t size, int flags)
{
	char	   *raw;

	size += MAXIMUM_ALIGNOF;
	raw = mmap(NULL, size, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
	SIFT_CHECK(raw != MAP_FAILED);
	*(size_t *) raw = size;
	return (dsa_pointer) (uintptr_t) (raw + MAXIMUM_ALIGNOF);
}

void
dsa_free(dsa_area *a, dsa_pointer dp)
{
	char	   *raw = (char *) (uintptr_t) dp - MAXIMUM_ALIGNOF;

	munmap(raw, *(size_t *) raw);
}

void *
dsa_get_address(dsa_area *a, dsa_pointer dp)
{
	return (void *) (uintptr_t) dp;
}

static sigjmp_buf err_jmp;
static bool err_caught;

static void
on_err(void)
{
	err_caught = true;
	siglongjmp(err_jmp, 1);
}

static void
test_small_bss_and_beyond_8192(void)
{
	const int	total = 10000;
	uint64		g0;

	/* Per-backend static BSS must not be 128 KB. */
	SIFT_CHECKF(sizeof(mine) <= 1024,
				"per-backend quarantine mirror static BSS must be <= 1 KB (got %zu bytes)", sizeof(mine));

	g0 = sift_qset_generation();
	pgshim_error_hook = on_err;
	err_caught = false;

	if (sigsetjmp(err_jmp, 0) == 0)
	{
		for (int i = 0; i < total; i++)
		{
			RelFileLocator loc = {.spcOid = 1663, .dbOid = 5, .relNumber = (RelFileNumber) (100000 + i)};

			sift_qset_add(&loc);
		}
	}
	pgshim_error_hook = NULL;

	SIFT_CHECKF(!err_caught, "sift_qset_add must scale past 8192 without throwing ERROR");
	if (err_caught)
		return;

	SIFT_CHECKF(sift_qset_count() == total, "expected %d quarantined rels, got %d", total, sift_qset_count());
	SIFT_CHECKF(sift_qset_generation() >= g0 + total, "generation must advance with each add");

	/* Duplicate add is idempotent. */
	{
		RelFileLocator dup = {.spcOid = 1663, .dbOid = 5, .relNumber = 100042};

		sift_qset_add(&dup);
		SIFT_CHECK(sift_qset_count() == total);
	}

	for (int i = 0; i < total; i++)
	{
		RelFileLocator present = {.spcOid = 1663, .dbOid = 5, .relNumber = (RelFileNumber) (100000 + i)};
		RelFileLocator absent = {.spcOid = 1663, .dbOid = 5, .relNumber = (RelFileNumber) (900000 + i)};

		SIFT_CHECK(sift_qset_has(&present));
		SIFT_CHECK(!sift_qset_has(&absent));
	}

	for (int i = 0; i < total; i++)
	{
		RelFileLocator loc = {.spcOid = 1663, .dbOid = 5, .relNumber = (RelFileNumber) (100000 + i)};

		sift_qset_remove(&loc);
	}
	SIFT_CHECKF(sift_qset_count() == 0, "after removing all, count must be 0 (got %d)", sift_qset_count());
	{
		RelFileLocator gone = {.spcOid = 1663, .dbOid = 5, .relNumber = 100000};

		SIFT_CHECK(!sift_qset_has(&gone));
	}
}

static void
has_first(void *arg)
{
	(void) sift_qset_has(arg);
}

/* A refresh whose mirror cannot grow leaves it naming the generation it had: the next lookup reads the set again and finds what it holds */
static void
test_qset_oom_recover(void)
{
	RelFileLocator locs[3];
	size_t		live;
	int			allocs;

	for (int i = 0; i < 3; i++)
	{
		locs[i] = (RelFileLocator) {.spcOid = 1663,.dbOid = 6,.relNumber = (RelFileNumber) (300 + i)};
		sift_qset_add(&locs[i]);
	}
	SIFT_CHECK(mine.cap == 0);
	live = pgshim_live_bytes();
	oom_after = 0;
	SIFT_CHECKF(!pgshim_try(has_first, &locs[0]) && pgshim_sqlstate == ERRCODE_OUT_OF_MEMORY, "the mirror's allocation fails");
	SIFT_CHECKF(pgshim_live_bytes() == live, "a mirror that cannot grow keeps no chunk of its own (%zu bytes left)", pgshim_live_bytes() - live);
	oom_after = -1;
	SIFT_CHECKF(mine.n == 0 && mine.gen != sift_qset_generation(), "a failed refresh keeps the old generation (n %u)", mine.n);
	oom_after = 1;
	allocs = oom_allocs;
	SIFT_CHECK(pgshim_try(has_first, &locs[0]));
	SIFT_CHECKF(oom_allocs - allocs == 1, "the mirror grows in one allocation, none left behind by a later one that fails (%d)", oom_allocs - allocs);
	oom_after = -1;
	for (int i = 0; i < 3; i++)
		SIFT_CHECKF(sift_qset_has(&locs[i]), "relation %d is found after the failed refresh", i);
	for (int i = 0; i < 3; i++)
		sift_qset_remove(&locs[i]);
	SIFT_CHECK(sift_qset_count() == 0);
}

/* An inline writer that saw dsa_state 0 under the spinlock still writes while dsa_lock is ready: a refresh under dsa_lock waits for it */
int
s_lock(volatile slock_t *lock, const char *file, int line, const char *func)
{
	while (TAS_SPIN(lock))
		sched_yield();
	return 0;
}

static pg_atomic_uint32 writer_held,
			writer_go;

static void *
inline_writer(void *arg)
{
	SiftQSet   *q = arg;
	RelFileLocator late = {.spcOid = 1663,.dbOid = 5,.relNumber = 777};

	SpinLockAcquire(&q->lock);
	pg_atomic_write_u32(&writer_held, 1);
	while (pg_atomic_read_u32(&writer_go) == 0)
		sched_yield();
	usleep(20000);
	q->inline_rel[q->n++] = late;
	pg_atomic_fetch_add_u64(&q->gen, 1);
	SpinLockRelease(&q->lock);
	return NULL;
}

static void
release_writer(void)
{
	pg_atomic_write_u32(&writer_go, 1);
}

static void
test_refresh_waits_for_inline_writer(void)
{
	SiftQSet   *q = qset();
	RelFileLocator late = {.spcOid = 1663,.dbOid = 5,.relNumber = 777};
	pthread_t	t;

	SIFT_DSM_INIT_CALL(qset_init, q);
	qset_tranche_registered = false;	/* a set made again: this backend has not seen its lock yet */
	pg_atomic_init_u32(&writer_held, 0);
	pg_atomic_init_u32(&writer_go, 0);
	for (int i = 0; i < 3; i++)
	{
		RelFileLocator loc = {.spcOid = 1663,.dbOid = 5,.relNumber = (RelFileNumber) (500 + i)};

		sift_qset_add(&loc);
	}
	SIFT_CHECK(pthread_create(&t, NULL, inline_writer, q) == 0);
	while (pg_atomic_read_u32(&writer_held) == 0)
		sched_yield();
	qset_ensure_dsa_lock(q);
	stub_hook_lock = &q->dsa_lock;
	stub_hook = release_writer;
	refresh(q);
	SIFT_CHECK(pthread_join(t, NULL) == 0);
	SIFT_CHECKF(mine.n == 4, "a refresh read %u relations while an inline writer added the 4th", mine.n);
	SIFT_CHECK(hash_find(mine.rel, mine.at, mine.hcap - 1, &late, NULL, NULL));
}

int
main(void)
{
	test_qset_oom_recover();
	test_small_bss_and_beyond_8192();
#ifndef __SANITIZE_THREAD__
	/* the spinlock of PostgreSQL is a test-and-set instruction that ThreadSanitizer does not see as a lock */
	test_refresh_waits_for_inline_writer();
#endif
	return sift_check_summary();
}
