/*
 * test/unit/core/shm_evict_budget.c - T3-1: SHM manifest clock/LRU snapshot eviction under tight shared_cache_kb and accurate dictshm/leafshm fixed-ring budget accounting.
 */
#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include <sys/mman.h>

#include "test/common/bench.h"
#include "test/common/pgshim.h"
#include "port/atomics.h"

#include "core/shm/manifest.c"
#include "core/shm/manifest_stats.c"
#include "core/shm/manifest_pub.c"
#include "core/shm/manifest_snap.c"

#include "test/unit/core/shm/stub_lwlock.h"

int			MaxBackends = 128;
char	   *sift_test_dsm_fail;
volatile uint32 InterruptHoldoffCount;
ErrorContextCallback *error_context_stack;
sigjmp_buf *PG_exception_stack;

static uint64 fake_dict_ring_bytes;
static uint64 fake_leaf_ring_bytes;
static uint64 dsm_list_calls;
static void *dsm_segs[8];
static char dsm_names[8][SIFT_DSM_NAME_LEN];
static Size dsm_sizes[8];
static int	ndsm_segs;

void
pg_re_throw(void)
{
	siglongjmp(*PG_exception_stack, 1);
}

void *
sift_dsm_try(const char *name, Size size, SiftDsmInit init)
{
	for (int i = 0; i < ndsm_segs; i++)
		if (strcmp(dsm_names[i], name) == 0)
			return dsm_segs[i];
	SIFT_CHECK(ndsm_segs < (int) lengthof(dsm_segs));
	dsm_segs[ndsm_segs] = stub_segment(size, init);
	strlcpy(dsm_names[ndsm_segs], name, sizeof(dsm_names[ndsm_segs]));
	dsm_sizes[ndsm_segs] = size;
	return dsm_segs[ndsm_segs++];
}

bool
sift_dsm_list(int i, char name[SIFT_DSM_NAME_LEN], uint64 *size)
{
	dsm_list_calls++;
	if (i == 0)
	{
		if (fake_dict_ring_bytes > 0)
		{
			strlcpy(name, "sift_col_dict_ring_5", SIFT_DSM_NAME_LEN);
			*size = fake_dict_ring_bytes;
		}
		else
			name[0] = '\0';
		return true;
	}
	if (i == 1)
	{
		if (fake_leaf_ring_bytes > 0)
		{
			strlcpy(name, "sift_col_leaf_stats_7", SIFT_DSM_NAME_LEN);
			*size = fake_leaf_ring_bytes;
		}
		else
			name[0] = '\0';
		return true;
	}
	return false;
}

void
before_shmem_exit(pg_on_exit_callback function, Datum arg)
{
}

int
sift_xact_callback(XactCallback callback, void *arg)
{
	return 0;
}

void
AbortOutOfAnyTransaction(void)
{
}

void
dsa_detach(dsa_area *a)
{
}

bool
RecoveryInProgress(void)
{
	return false;
}

MemoryContext
sift_cache_create_context(const char *name)
{
	return AllocSetContextCreate(CurrentMemoryContext, "test manifest area", ALLOCSET_SMALL_SIZES);
}

void
sift_lease_invalidate(const RelFileLocator *loc)
{
}

void
sift_lease_invalidate_db(Oid db)
{
}

void
sift_xact_track_file(const RelFileLocator *loc)
{
}

static int	dummy_area;

dsa_area *
dsa_create_ext(int tranche_id, size_t init_segment_size, size_t max_segment_size)
{
	return (dsa_area *) &dummy_area;
}

dsa_handle
dsa_get_handle(dsa_area *a)
{
	return 1;
}

dsa_area *
dsa_attach(dsa_handle handle)
{
	return (dsa_area *) &dummy_area;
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

size_t
dsa_get_total_size(dsa_area *a)
{
	return 0;
}

/* Fixed dictshm/leafshm rings must be accounted for in the shared budget so manifest cannot overshoot 100% (was 158%). */
static void
test_fixed_ring_accounting(void)
{
	SiftShmPoolStat dict_st,
				leaf_st;

	sift_shared_cache_kb = 4096;	/* 4 MiB total */
	fake_dict_ring_bytes = sift_shm_pool_bytes(SIFT_SHM_COL_DICT);	/* 42% = 1761607 B */
	fake_leaf_ring_bytes = sift_shm_pool_bytes(SIFT_SHM_COL_LEAF);	/* 16% = 671088 B */
	sift_shm_fixed_add(SIFT_SHM_COL_DICT, fake_dict_ring_bytes);
	sift_shm_fixed_add(SIFT_SHM_COL_LEAF, fake_leaf_ring_bytes);

	dsm_list_calls = 0;
	sift_shm_pool_stat(SIFT_SHM_COL_DICT, &dict_st);
	sift_shm_pool_stat(SIFT_SHM_COL_LEAF, &leaf_st);
	SIFT_CHECKF(dict_st.used_bytes >= fake_dict_ring_bytes,
				"dictshm fixed ring must be accounted in col_dict used_bytes (got %llu, want >= %llu)",
				(unsigned long long) dict_st.used_bytes, (unsigned long long) fake_dict_ring_bytes);
	SIFT_CHECKF(leaf_st.used_bytes >= fake_leaf_ring_bytes,
				"leafshm fixed ring must be accounted in col_leaf used_bytes (got %llu, want >= %llu)",
				(unsigned long long) leaf_st.used_bytes, (unsigned long long) fake_leaf_ring_bytes);
	SIFT_CHECKF(sift_shm_total_bytes() >= fake_dict_ring_bytes + fake_leaf_ring_bytes,
				"total shared bytes must include dictshm+leafshm fixed rings (got %zu)",
				sift_shm_total_bytes());

	/* Remaining budget is ~42% (~1.76 MiB); reserving 3 MiB for manifest must be refused (no 158% overshoot). */
	{
		bool		overshot = sift_shm_reserve_shared(SIFT_SHM_MANIFEST, 3 * 1024 * 1024);

		SIFT_CHECKF(!overshot,
					"manifest reservation must not overshoot shared_cache_kb past dictshm+leafshm fixed rings");
		if (overshot)
			sift_shm_release_shared(SIFT_SHM_MANIFEST, 3 * 1024 * 1024);
	}

	/* Reserving 1 MiB fits inside remaining ~1.76 MiB. */
	SIFT_CHECKF(sift_shm_reserve_shared(SIFT_SHM_MANIFEST, 1024 * 1024),
				"manifest reservation within remaining budget must succeed");
	sift_shm_release_shared(SIFT_SHM_MANIFEST, 1024 * 1024);
	SIFT_CHECKF(dsm_list_calls == 0,
				"fixed-ring accounting must never call sift_dsm_list() (got %llu)",
				(unsigned long long) dsm_list_calls);

	sift_shm_fixed_sub(SIFT_SHM_COL_DICT, fake_dict_ring_bytes);
	sift_shm_fixed_sub(SIFT_SHM_COL_LEAF, fake_leaf_ring_bytes);
	fake_dict_ring_bytes = 0;
	fake_leaf_ring_bytes = 0;
	SIFT_CHECKF(sift_shm_total_bytes() == 0,
				"releasing fixed rings returns total bytes to 0 (got %zu)", sift_shm_total_bytes());
}

/* Tight shared_cache_kb must evict cold snapshots (clock/LRU) when reserve_shared fails so new publications succeed. */
static void
test_manifest_eviction_tight_budget(void)
{
	static uint8 entries[800 * 32];
	SiftShmManifestStats st_before,
				st_after;
	int			published = 0;
	const int	nrels = 24;

	sift_shared_cache_kb = 256;	/* 256 KiB total; each 800-part snapshot is ~32 KiB -> at most ~7 fit */
	fake_dict_ring_bytes = 0;
	fake_leaf_ring_bytes = 0;

	sift_shm_manifest_stats(&st_before);
	for (int i = 0; i < nrels; i++)
	{
		SiftShmIndexMeta m = {
			.locator = {.spcOid = 1663, .dbOid = 5, .relNumber = 50000 + i},
			.state_flags = SIFT_SHM_SLOT_VALID,
			.manifest_version = 1,
			.npartitions = 800
		};
		SiftShmSnapSpec spec = {
			.manifest_version = 1,
			.npartitions = 800,
			.part_entries = entries,
			.part_entry_size = 32
		};

		if (sift_shm_manifest_publish(&m, &spec))
			published++;
		/* Touch index 0 repeatedly so it stays hot under LRU/clock. */
		if (i == 0 || (i % 4) == 0)
		{
			SiftShmIndexMeta hot;
			RelFileLocator loc0 = {.spcOid = 1663, .dbOid = 5, .relNumber = 50000};

			(void) sift_shm_manifest_peek(&loc0, &hot);
		}
	}
	sift_shm_manifest_stats(&st_after);

	SIFT_CHECKF(published == nrels,
				"tight budget must evict old snapshots so all %d publications succeed (published=%d)", nrels, published);
	SIFT_CHECKF(st_after.evictions > st_before.evictions,
				"tight budget must record snapshot evictions (before=%llu, after=%llu)",
				(unsigned long long) st_before.evictions, (unsigned long long) st_after.evictions);
	SIFT_CHECKF(st_after.snap_bytes <= sift_shm_limit_bytes(),
				"live snap_bytes (%llu) must stay within shared_cache_kb (%zu)",
				(unsigned long long) st_after.snap_bytes, sift_shm_limit_bytes());
	SIFT_CHECKF(st_after.snaps_live > 0 && st_after.snaps_live < (uint32) nrels,
				"eviction must keep working set within budget (snaps_live=%u)", st_after.snaps_live);

	for (int i = 0; i < nrels; i++)
	{
		RelFileLocator loc = {.spcOid = 1663, .dbOid = 5, .relNumber = 50000 + i};

		sift_shm_manifest_invalidate(&loc, false);
	}
	sift_shm_manifest_stats(&st_after);
	SIFT_CHECKF(st_after.snaps_live == 0 && st_after.snap_bytes == 0,
				"invalidating all rels frees all snapshots (snaps_live=%u, bytes=%llu)",
				st_after.snaps_live, (unsigned long long) st_after.snap_bytes);
}

int
main(void)
{
	SIFT_CHECK(sift_shm_registry() != NULL);
	test_fixed_ring_accounting();
	test_manifest_eviction_tight_budget();
	return sift_check_summary();
}
