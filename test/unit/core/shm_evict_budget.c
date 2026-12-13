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
#include "core/shm/manifest_retire.c"
#include "core/shm/manifest_snap.c"
#include "core/shm/block_cache.c"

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

void *
sift_dsm_try_warm(const char *name, Size size, SiftDsmInit init, bool area)
{
	return sift_dsm_try(name, size, init);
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

bool
IsInParallelMode(void)
{
	return false;
}

void
sift_dsm_note_mapped_bytes(const char *name, uint64 bytes)
{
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
	sift_shm_budget_prepare();
	SIFT_CHECK(sift_shm_reserve_locked(SIFT_SHM_COL_DICT, fake_dict_ring_bytes, NULL));
	SIFT_CHECK(sift_shm_reserve_locked(SIFT_SHM_COL_LEAF, fake_leaf_ring_bytes, NULL));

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

	SIFT_CHECK(sift_shm_release_locked(SIFT_SHM_COL_DICT, fake_dict_ring_bytes));
	SIFT_CHECK(sift_shm_release_locked(SIFT_SHM_COL_LEAF, fake_leaf_ring_bytes));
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

	sift_shared_cache_kb = 256;	/* 256 KiB total; the manifest share holds four ~25 KiB snapshots. */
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
	SIFT_CHECK(st_after.snap_bytes <= sift_shm_pool_bytes(SIFT_SHM_MANIFEST));
	SIFT_CHECKF(st_after.snaps_live > 0 && st_after.snaps_live < (uint32) nrels,
				"eviction must keep working set within budget (snaps_live=%u)", st_after.snaps_live);

	{
		Size		limit = sift_shm_pool_bytes(SIFT_SHM_COL_DICT);

		SIFT_CHECK(sift_shm_reserve_shared(SIFT_SHM_COL_DICT, limit));
		SIFT_CHECK(!sift_shm_reserve_shared(SIFT_SHM_COL_DICT, 1));
		sift_shm_manifest_stats(&st_before);
		SIFT_CHECK(st_before.snaps_live == st_after.snaps_live);
		sift_shm_release_shared(SIFT_SHM_COL_DICT, limit);
	}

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

static Size evictable_bytes;

static Size
evict_one_chunk(SiftShmPoolId pool, Size target)
{
	Size		freed = Min(evictable_bytes, Min(target, (Size) 64 * 1024));

	if (pool != SIFT_SHM_COL_DICT && pool != SIFT_SHM_NPOOL)
		return 0;
	evictable_bytes -= freed;
	sift_shm_release_shared(SIFT_SHM_COL_DICT, freed);
	return freed;
}

static void
test_retry_partial_evictions(void)
{
	Size		limit;

	sift_shared_cache_kb = 256;
	limit = sift_shm_pool_bytes(SIFT_SHM_COL_DICT);
	sift_shm_register_evictor(evict_one_chunk);
	SIFT_CHECK(sift_shm_reserve_shared(SIFT_SHM_COL_DICT, limit));
	evictable_bytes = limit;
	SIFT_CHECK(sift_shm_reserve_shared(SIFT_SHM_COL_DICT, limit));
	SIFT_CHECK(evictable_bytes == 0 && sift_shm_total_bytes() == limit);
	sift_shm_release_shared(SIFT_SHM_COL_DICT, limit);
	SIFT_CHECK(sift_shm_total_bytes() == 0);
}

static void
test_block_eviction_pool_counters(void)
{
	static const struct
	{
		SiftShmBlockKind kind;
		SiftShmPoolId pool;
	} samples[] = {
		{SIFT_SHM_BLK_DICT, SIFT_SHM_COL_DICT},
		{SIFT_SHM_BLK_ZONE_MAP, SIFT_SHM_COL_LEAF},
		{SIFT_SHM_BLK_CHUNK, SIFT_SHM_MANIFEST},
	};
	const RelFileLocator loc = {.spcOid = 1663, .dbOid = 5, .relNumber = 55000};
	const uint8 data[128] = {0};
	SiftShmPoolStat before[lengthof(samples)];
	SiftShmBlockCacheStats stats;

	for (int i = 0; i < lengthof(samples); i++)
	{
		SiftShmBlockKey key;

		sift_shm_pool_stat(samples[i].pool, &before[i]);
		sift_shm_block_key_init(&key, &loc, 1, 0, 0, samples[i].kind, 0);
		SIFT_CHECK(sift_shm_block_cache_put(&key, data, sizeof(data), 0, 0, NULL));
	}

	SIFT_CHECK(sift_shm_evict(SIFT_SHM_NPOOL, sift_shm_limit_bytes()) > 0);
	for (int i = 0; i < lengthof(samples); i++)
	{
		SiftShmPoolStat after;

		sift_shm_pool_stat(samples[i].pool, &after);
		SIFT_CHECK(after.evictions == before[i].evictions + 1);
	}
	sift_shm_block_cache_stats(&stats);
	SIFT_CHECK(stats.evictions == lengthof(samples) && stats.live_entries == 0);
	bc_area_leave(0, (Datum) 0);
	SIFT_CHECK(sift_shm_total_bytes() == 0);
}

static void
test_per_pool_admission(void)
{
	static const SiftShmBlockKind kinds[SIFT_SHM_NPOOL] = {
		[SIFT_SHM_MANIFEST] = SIFT_SHM_BLK_CHUNK,
		[SIFT_SHM_COL_DICT] = SIFT_SHM_BLK_DICT,
		[SIFT_SHM_COL_LEAF] = SIFT_SHM_BLK_ZONE_MAP
	};
	const RelFileLocator loc = {.spcOid = 1663, .dbOid = 5, .relNumber = 55001};
	const uint8 data[128] = {0};

	for (int pool = 0; pool < SIFT_SHM_NPOOL; pool++)
	{
		SiftShmBlockKey key;

		sift_shm_block_key_init(&key, &loc, 1, 0, 0, kinds[pool], 0);
		SIFT_CHECK(sift_shm_block_cache_put(&key, data, sizeof(data), 0, 0, NULL));
	}
	for (int pool = 0; pool < SIFT_SHM_NPOOL; pool++)
	{
		Size		limit = sift_shm_pool_bytes(pool);
		SiftShmPoolStat stat;
		SiftShmBlockCacheStats blocks;

		SIFT_CHECK(sift_shm_reserve_shared(pool, limit));
		SIFT_CHECK(!sift_shm_reserve_shared(pool, 1));
		sift_shm_pool_stat(pool, &stat);
		sift_shm_block_cache_stats(&blocks);
		SIFT_CHECK(stat.used_bytes == limit);
		SIFT_CHECK(blocks.live_entries == SIFT_SHM_NPOOL - pool - 1);
		sift_shm_release_shared(pool, limit);
	}
	sift_shm_block_cache_invalidate_rel(&loc);
	SIFT_CHECK(sift_shm_total_bytes() == 0);
}

static void
test_manifest_victim_probes(int occupancy)
{
	RelFileLocator loc = {.spcOid = 1663, .dbOid = 10, .relNumber = 62000 + occupancy * 64};
	SiftShmSnapSpec spec = {.manifest_version = 1};

	for (int i = 0; i < occupancy; i++)
	{
		SiftShmIndexMeta meta = {.locator = loc, .state_flags = SIFT_SHM_SLOT_VALID, .manifest_version = 1};

		meta.locator.relNumber += i;
		SIFT_CHECK(sift_shm_manifest_publish(&meta, &spec));
	}
	pg_atomic_write_u32(&table->evict_hand, 8171);
	manifest_evict_probes = 0;
	SIFT_CHECK(sift_shm_manifest_evict_bytes(SIFT_SHM_MANIFEST, 1) > 0);
	fprintf(stderr, "manifest occupancy=%d probes=%u\n", occupancy, manifest_evict_probes);
	SIFT_CHECKF(manifest_evict_probes == occupancy, "one probe per occupied slot");
	SIFT_CHECK(pg_atomic_read_u32(&table->snaps_live) == occupancy - 1);
	for (int i = 0; i < occupancy; i++, loc.relNumber++)
		sift_shm_manifest_invalidate(&loc, false);
	SIFT_CHECK(pg_atomic_read_u32(&table->snaps_live) == 0);
}

static void
test_block_victim_probes(int occupancy, int expected)
{
	RelFileLocator loc = {.spcOid = 1663, .dbOid = 10, .relNumber = 63000};
	SiftShmBlockPin pins[80];
	const uint8 data[64] = {0};
	uint32		blk = 0;
	int			resume = occupancy == 8 ? 0 : expected;
	int			n = 0;

	while (n < occupancy)
	{
		SiftShmBlockKey key;

		sift_shm_block_key_init(&key, &loc, 1, blk++, 0, SIFT_SHM_BLK_CHUNK, 0);
		if (key_shard(key_hash64(&key)) == 0)
		{
			SIFT_CHECK(sift_shm_block_cache_put(&key, data, sizeof(data), 0, 0, &pins[n]));
			n++;
		}
	}
	bc_evict_probes = 0;
	SIFT_CHECK(evict_from_shard(bc_ctrl, bc_area, 0, SIFT_SHM_MANIFEST, 1) == 0);
	fprintf(stderr, "block occupancy=%d probes=%u\n", occupancy, bc_evict_probes);
	SIFT_CHECKF(bc_evict_probes == expected, "bounded probes per shard lock");
	pg_atomic_write_u64(&((BcEntry *) dsa_get_address(bc_area, pins[resume].entry_dp))->last_tick, 0);
	sift_shm_block_cache_unpin(&pins[resume]);
	bc_evict_probes = 0;
	SIFT_CHECK(evict_from_shard(bc_ctrl, bc_area, 0, SIFT_SHM_MANIFEST, 1) > 0);
	fprintf(stderr, "block occupancy=%d resumed probes=%u\n", occupancy, bc_evict_probes);
	SIFT_CHECKF(bc_evict_probes == 1, "the next pass resumes at the clock cursor");
	for (int i = 0; i < occupancy; i++)
		sift_shm_block_cache_unpin(&pins[i]);
	sift_shm_block_cache_invalidate_rel(&loc);
	SIFT_CHECK(sift_shm_total_bytes() == 0);
}

static void
test_backend_cache_never_exceeds_cap(void)
{
	const int	saved_limit = sift_max_server_memory_usage;
	const Size	cap = (sift_shm_pool_bytes(SIFT_SHM_MANIFEST) / 1024) * 1024;
	const Size	reserved = cap - 32 * 1024;

	sift_max_server_memory_usage = (int) (cap / 1024);
	SIFT_CHECK(sift_shm_reserve_shared(SIFT_SHM_MANIFEST, reserved));
	SIFT_CHECK(sift_shm_server_memory_used() == reserved);
	/* 64 KiB cache report step exceeds 32 KiB headroom: must refuse without exceeding cap */
	SIFT_CHECK(!sift_shm_backend_cache_note(64 * 1024));
	SIFT_CHECKF(sift_shm_server_memory_used() <= sift_shm_server_memory_limit(),
				"committed %zu exceeded cap %zu", sift_shm_server_memory_used(), sift_shm_server_memory_limit());
	SIFT_CHECK(sift_shm_server_memory_used() == reserved);
	/* Exact 32 KiB fits; 1 more byte must refuse without exceeding cap */
	SIFT_CHECK(sift_shm_backend_cache_note(32 * 1024));
	SIFT_CHECK(sift_shm_server_memory_used() == cap);
	SIFT_CHECK(!sift_shm_backend_cache_note(1));
	SIFT_CHECK(sift_shm_server_memory_used() == cap);
	SIFT_CHECK(sift_shm_backend_cache_note(-(int64) (32 * 1024)));
	sift_shm_release_shared(SIFT_SHM_MANIFEST, reserved);
	SIFT_CHECK(sift_shm_server_memory_used() == 0);
	sift_max_server_memory_usage = saved_limit;
}

int
main(void)
{
	SIFT_CHECK(sift_shm_registry() != NULL);
	test_fixed_ring_accounting();
	sift_shm_register_evictor(sift_shm_manifest_evict_bytes);
	test_manifest_eviction_tight_budget();
	test_retry_partial_evictions();
	sift_shm_block_cache_init();
	test_block_eviction_pool_counters();
	test_per_pool_admission();
	test_manifest_victim_probes(8);
	test_manifest_victim_probes(48);
	test_block_victim_probes(8, 16);
	test_block_victim_probes(80, 64);
	test_backend_cache_never_exceeds_cap();
	return sift_check_summary();
}
