#include "postgres.h"

#include "storage/ipc.h"
#include "utils/memutils.h"

#include "core/cachebudget.h"
#include "core/shm/lease_retired.h"

static dshash_table *retired_map;

static dshash_parameters
retired_parameters(int tranche)
{
	return (dshash_parameters) {
		.key_size = sizeof(RelFileLocator),
		.entry_size = sizeof(SiftRetiredPool),
		.compare_function = dshash_memcmp,
		.hash_function = dshash_memhash,
		.copy_function = dshash_memcpy,
		.tranche_id = tranche
	};
}

void
sift_retired_pool_init(SiftRetiredPools *pools, int tranche)
{
	dshash_parameters params = retired_parameters(tranche);
	dsa_area   *area = dsa_create_in_place(pools->arena, sizeof(pools->arena), tranche, NULL);
	dshash_table *map = dshash_create(area, &params, NULL);

	pools->handle = dshash_get_hash_table_handle(map);
	pg_atomic_init_u32(&pools->count, 0);
	dsa_pin(area);
	dshash_detach(map);
	dsa_detach(area);
	dsa_release_in_place(pools->arena);
}

static dshash_table *
attach(SiftRetiredPools *pools)
{
	if (retired_map == NULL)
	{
		dshash_parameters params = retired_parameters(0);
		MemoryContext cx = sift_cache_create_context("sift cache retired lease area");
		MemoryContext old = MemoryContextSwitchTo(cx);
		dsa_area   *area = dsa_attach_in_place(pools->arena, NULL);

		dsa_pin_mapping(area);
		before_shmem_exit(dsa_on_shmem_exit_release_in_place, PointerGetDatum(pools->arena));
		retired_map = dshash_attach(area, &params, pools->handle, NULL);
		MemoryContextSwitchTo(old);
	}
	return retired_map;
}

SiftRetiredPool *
sift_retired_pool_reserve(SiftRetiredPools *pools, const RelFileLocator *loc)
{
	bool		found;
	SiftRetiredPool *pool = dshash_find_or_insert(attach(pools), loc, &found);

	Assert(!found);
	pg_atomic_fetch_add_u32(&pools->count, 1);
	return pool;
}

void
sift_retired_pool_publish(SiftRetiredPool *entry)
{
	dshash_release_lock(retired_map, entry);
}

int
sift_retired_pool_take(SiftRetiredPools *pools, const RelFileLocator *loc, BlockNumber *pages)
{
	dshash_table *map;
	SiftRetiredPool *entry;
	int			n;

	if (pg_atomic_read_u32(&pools->count) == 0)
		return -1;
	map = attach(pools);
	entry = dshash_find(map, loc, true);
	if (entry == NULL)
		return -1;
	n = entry->n;
	memcpy(pages, entry->pages, n * sizeof(BlockNumber));
	dshash_delete_entry(map, entry);
	pg_atomic_fetch_sub_u32(&pools->count, 1);
	return n;
}

void
sift_retired_pool_forget(SiftRetiredPools *pools, const RelFileLocator *loc)
{
	if (pg_atomic_read_u32(&pools->count) != 0 && dshash_delete_key(attach(pools), loc))
		pg_atomic_fetch_sub_u32(&pools->count, 1);
}

void
sift_retired_pool_forget_db(SiftRetiredPools *pools, Oid db)
{
	dshash_seq_status scan;
	SiftRetiredPool *pool;

	if (pg_atomic_read_u32(&pools->count) == 0)
		return;
	dshash_seq_init(&scan, attach(pools), true);
	while ((pool = dshash_seq_next(&scan)) != NULL)
		if (pool->locator.dbOid == db)
		{
			dshash_delete_current(&scan);
			pg_atomic_fetch_sub_u32(&pools->count, 1);
		}
	dshash_seq_term(&scan);
}
