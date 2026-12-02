/*
 * test/unit/table/f2/lock/ovf_scale.c - heavy overflow in a single stripe (table/f2/lock/ovf.c):
 * O(1) hashed DSA lookup, reset, remove, and sweep across thousands of entries in one stripe,
 * with full chunk reclamation when drained.
 */
#define SIFT_S49_STANDALONE 1

#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include "test/common/check.h"

static uint64 key_compares;
static uint64 dsa_derefs;

#define memcmp(a, b, n) (key_compares++, __builtin_memcmp((a), (b), (n)))
#include "table/f2/lock/ovf.c"
#undef memcmp

enum { M = 8192, SI = 5 };

char	   *sift_test_dsm_fail = NULL;
sigjmp_buf *PG_exception_stack = NULL;
ErrorContextCallback *error_context_stack = NULL;

void *
dsa_get_address(dsa_area *a, dsa_pointer p)
{
	dsa_derefs++;
	return (void *) p;
}

void
dsa_free(dsa_area *a, dsa_pointer p)
{
	free((void *) p);
}

static SiftRowLockKey
key_n(uint64 n)
{
	return (SiftRowLockKey) {.locator = {.spcOid = 1663,.dbOid = 5,.relNumber = 16384},.tid = (n << 16) | 1};
}

static void
add_key(SiftRowLockTable *t, uint64 n)
{
	SiftRowLockKey k = key_n(n);

	if (!sift_rowlock_has_room(t, SI))
	{
		spare = (dsa_pointer) aligned_alloc(PG_CACHE_LINE_SIZE, sizeof(SiftRowLockChunk));
		pg_atomic_fetch_add_u32(&t->chunks_out, 1);
	}
	sift_rowlock_add(t, SI, &k)->nholders = 1;
}

static bool
drop_even_tid(SiftRowLockEntry *e, void *arg)
{
	(void) arg;
	return ((e->key.tid >> 16) & 1) == 0;
}

static bool
drop_all(SiftRowLockEntry *e, void *arg)
{
	(void) e;
	(void) arg;
	return true;
}

int
main(void)
{
	SiftRowLockTable *t = calloc(1, sizeof(SiftRowLockTable));
	double		derefs_per_find;
	double		compares_per_find;

	area = (dsa_area *) t;
	owner = t;
	t->hdr[SI].overflow = InvalidDsaPointer;

	for (uint64 n = 0; n < M; n++)
		add_key(t, n);

	SIFT_CHECKF(sift_rowlock_count(t, SI).in_chunks == M - SIFT_ROWLOCK_BUCKETS,
				"expected %d overflow entries, got %llu", M - SIFT_ROWLOCK_BUCKETS,
				(unsigned long long) sift_rowlock_count(t, SI).in_chunks);

	/* O(1) lookup check across all M entries */
	key_compares = 0;
	dsa_derefs = 0;
	for (uint64 n = 0; n < M; n++)
	{
		SiftRowLockKey k = key_n(n);
		SiftRowLockEntry *e = sift_rowlock_find(t, SI, &k);

		SIFT_CHECKF(e != NULL && e->key.tid == k.tid, "row %llu found", (unsigned long long) n);
	}
	derefs_per_find = (double) dsa_derefs / M;
	compares_per_find = (double) key_compares / M;
	SIFT_CHECKF(derefs_per_find <= 8.0,
				"O(1) overflow find derefs %.2f per lookup (limit 8.0; O(L) scan does ~65)", derefs_per_find);
	SIFT_CHECKF(compares_per_find <= 2.0,
				"O(1) overflow find compares %.2f keys per lookup (limit 2.0)", compares_per_find);

	/* Negative lookups also O(1) */
	dsa_derefs = 0;
	for (uint64 n = M; n < M + 1024; n++)
	{
		SiftRowLockKey k = key_n(n);

		SIFT_CHECKF(sift_rowlock_find(t, SI, &k) == NULL, "absent row %llu not found", (unsigned long long) n);
	}
	derefs_per_find = (double) dsa_derefs / 1024.0;
	SIFT_CHECKF(derefs_per_find <= 8.0, "O(1) miss derefs %.2f per lookup (limit 8.0)", derefs_per_find);

	/* Reset an overflow entry to a brand new key */
	{
		SiftRowLockKey old_k = key_n(M - 10);
		SiftRowLockKey new_k = key_n(M + 99999);
		SiftRowLockEntry *e = sift_rowlock_find(t, SI, &old_k);

		SIFT_CHECKF(e != NULL, "reset target found");
		sift_rowlock_reset(t, SI, e, &new_k);
		SIFT_CHECKF(sift_rowlock_find(t, SI, &old_k) == NULL, "reset old key gone");
		SIFT_CHECKF(sift_rowlock_find(t, SI, &new_k) == e, "reset new key found at same address");
		sift_rowlock_reset(t, SI, e, &old_k);
		SIFT_CHECKF(sift_rowlock_find(t, SI, &old_k) == e, "reset restored");
	}

	/* Sweep half the entries and verify exactness */
	sift_rowlock_sweep(t, SI, drop_even_tid, NULL);
	sift_rowlock_free_emptied();
	for (uint64 n = 0; n < M; n++)
	{
		SiftRowLockKey k = key_n(n);
		SiftRowLockEntry *e = sift_rowlock_find(t, SI, &k);

		SIFT_CHECKF((e != NULL) == ((n & 1) != 0), "row %llu state after sweep", (unsigned long long) n);
	}

	/* Drain completely and verify zero chunks leaked */
	sift_rowlock_sweep(t, SI, drop_all, NULL);
	sift_rowlock_chunks_release();
	SIFT_CHECKF(pg_atomic_read_u32(&t->hdr[SI].total_n) == 0, "stripe empty after full sweep");
	SIFT_CHECKF(t->hdr[SI].overflow == InvalidDsaPointer, "overflow pointer cleared");
	SIFT_CHECKF(sift_rowlock_chunks_out(t) == 0, "all DSA chunks returned (%u left)", sift_rowlock_chunks_out(t));
	free(t);
	return sift_check_summary();
}
