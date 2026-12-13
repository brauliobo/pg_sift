/*
 * core/shm/manifest.c - DSM table for sift_table vblock leases (core/shm/lease.c)
 * and relation/database invalidation listener dispatch (core/shm/manifest.h).
 *
 * No index metadata cache, no DSA, no snapshots, no LWLocks, and no eviction.
 */
#include "postgres.h"

#include "core/shm/dsmreg.h"
#include "core/shm/lease.h"
#include "core/shm/manifest_int.h"

#define REGISTRY_NAME	"sift_shm_tid_lease_1"
#define MAX_INVALIDATORS 8

static Table *table;
static bool registry_tried;

static struct
{
	SiftShmInvalidateRelFn on_rel;
	SiftShmInvalidateDbFn on_db;
	bool		drop_only;
} invalidators[MAX_INVALIDATORS];
static int	ninvalidators;

static Table *
table_base(void *raw)
{
	return (Table *) TYPEALIGN(PG_CACHE_LINE_SIZE, raw);
}

static void
table_init(SIFT_DSM_INIT_ARGS)
{
	Table	   *t = table_base(ptr);

	memset(t, 0, sizeof(Table));
	for (int i = 0; i < SIFT_SHM_MANIFEST_SLOTS; i++)
		pg_atomic_init_u64(&t->vm_changes[i].n, 0);
	for (int i = 0; i < SIFT_SHM_TID_UNLEASED; i++)
		pg_atomic_init_u32(&t->unleased[i], 0);
	for (int i = 0; i < SIFT_SHM_TID_LEASES; i++)
	{
		pg_atomic_init_u32(&t->lease[i].owner, 0);
		pg_atomic_init_u64(&t->lease[i].lo, 0);
		pg_atomic_init_u64(&t->lease[i].seq, 0);
	}
}

Table *
sift_shm_registry(void)
{
	if (!registry_tried)
	{
		/* MEM[MEM-SHM-03]: fixed DSM vblock lease table sift_shm_tid_lease_1 (4096 vblock leases + VM counters) */
		void	   *raw = sift_dsm_try(REGISTRY_NAME, sizeof(Table) + PG_CACHE_LINE_SIZE, table_init);

		registry_tried = true;
		if (raw != NULL)
			table = table_base(raw);
	}
	return table;
}

static void
register_invalidator(SiftShmInvalidateRelFn on_rel, SiftShmInvalidateDbFn on_db, bool drop_only)
{
	for (int i = 0; i < ninvalidators; i++)
		if (invalidators[i].on_rel == on_rel && invalidators[i].on_db == on_db && invalidators[i].drop_only == drop_only)
			return;
	if (ninvalidators < MAX_INVALIDATORS)
	{
		invalidators[ninvalidators].on_rel = on_rel;
		invalidators[ninvalidators].on_db = on_db;
		invalidators[ninvalidators].drop_only = drop_only;
		ninvalidators++;
	}
}

void
sift_shm_manifest_register_invalidator(SiftShmInvalidateRelFn on_rel, SiftShmInvalidateDbFn on_db)
{
	register_invalidator(on_rel, on_db, false);
}

void
sift_shm_manifest_register_drop(SiftShmInvalidateRelFn on_rel, SiftShmInvalidateDbFn on_db)
{
	register_invalidator(on_rel, on_db, true);
}

static void
dispatch_rel(const RelFileLocator *locator, bool committed_drop)
{
	sift_lease_invalidate(locator);
	for (int i = 0; i < ninvalidators; i++)
		if (invalidators[i].on_rel != NULL && (!invalidators[i].drop_only || committed_drop))
			invalidators[i].on_rel(locator);
}

void
sift_shm_manifest_invalidate(const RelFileLocator *locator, bool quarantine)
{
	(void) quarantine;
	dispatch_rel(locator, false);
}

void
sift_shm_manifest_drop_rel(const RelFileLocator *locator)
{
	dispatch_rel(locator, true);
}

void
sift_shm_manifest_forget(const RelFileLocator *locator)
{
	dispatch_rel(locator, false);
}

void
sift_shm_manifest_invalidate_db(Oid db)
{
	sift_lease_invalidate_db(db);
	for (int i = 0; i < ninvalidators; i++)
		if (invalidators[i].on_db != NULL)
			invalidators[i].on_db(db);
}

#ifdef SIFT_TESTING
void
sift_shm_manifest_test_postwal_fault(void)
{
	if (sift_test_dsm_fail != NULL && strstr(sift_test_dsm_fail, "manifest_drop_snap") != NULL)
		ereport(ERROR, (errcode(ERRCODE_INSUFFICIENT_RESOURCES),
						errmsg("sift test: the snapshot of the slot cannot be dropped (manifest_drop_snap)")));	/* check-errors: allow */
}
#endif
