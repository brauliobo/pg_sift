/*
 * core/shm/lease_test.c - test functions of the Block 0 leases and of the contention of the registries (core/shm/lease.h, manifest.h, core/maint/sched.h), compiled only with SIFT_TESTING:
 * the exclusive locks of Block 0 a backend took, and loops that a test runs in many sessions at once to time the shared-memory paths.
 */
#include "postgres.h"

#ifdef SIFT_TESTING

#include "fmgr.h"
#include "miscadmin.h"
#include "storage/ipc.h"
#include "storage/proc.h"
#include "utils/builtins.h"
#include "utils/timestamp.h"

#include "core/maint/sched.h"
#include "core/shm/budget.h"
#include "core/shm/lease.h"
#include "core/shm/manifest_int.h"

PG_FUNCTION_INFO_V1(sift_test_lease_block0_x);
PG_FUNCTION_INFO_V1(sift_test_lease_maint);
PG_FUNCTION_INFO_V1(sift_test_tid_lease_claiming);
PG_FUNCTION_INFO_V1(sift_test_tid_lease_claims);

static void
release_test_claim(int code, Datum arg)
{
	Table	   *t = sift_shm_registry();

	pg_atomic_write_u32(&t->lease[DatumGetInt32(arg)].owner, 0);
}

Datum
sift_test_tid_lease_claiming(PG_FUNCTION_ARGS)
{
	Table	   *t = sift_shm_registry();

	for (int i = SIFT_SHM_TID_LEASES - 1; i >= 0; i--)
	{
		uint32		free_owner = 0;

		if (pg_atomic_compare_exchange_u32(&t->lease[i].owner, &free_owner, SIFT_TID_LEASE_CLAIMING))
		{
			sift_shm_register_before_exit(release_test_claim, Int32GetDatum(i));
			PG_RETURN_BOOL(true);
		}
	}
	PG_RETURN_BOOL(false);
}

Datum
sift_test_tid_lease_claims(PG_FUNCTION_ARGS)
{
	Table	   *t = sift_shm_registry();
	int			claims = 0;

	for (int i = 0; i < SIFT_SHM_TID_LEASES; i++)
		claims += pg_atomic_read_u32(&t->lease[i].owner) == SIFT_TID_LEASE_CLAIMING;
	PG_RETURN_INT32(claims);
}

uint64		sift_lease_block0_x_locks[SIFT_B0_SITES];

/* sift._test_lease_block0_x(site int4): the exclusive locks of Block 0 this backend has taken at a site of a writer (SiftBlock0Site: the counters, the allocator, the vblocks, a commit of a part), at all of them for -1 */
Datum
sift_test_lease_block0_x(PG_FUNCTION_ARGS)
{
	int32		site = PG_GETARG_INT32(0);
	uint64		n = 0;

	for (int i = 0; i < SIFT_B0_SITES; i++)
		if (site < 0 || site == i)
			n += sift_lease_block0_x_locks[i];
	PG_RETURN_INT64((int64) n);
}

/*
 * sift._test_lease_maint(rel oid, iters int8, what int4): the microseconds this backend takes for iters requests that a queued request of the relation already covers (what 0), or for iters
 * notes of a read of a relation of the heat table (what 1: the relations rel .. rel + 63)
 */
Datum
sift_test_lease_maint(PG_FUNCTION_ARGS)
{
	Oid			rel = PG_GETARG_OID(0);
	int64		iters = PG_GETARG_INT64(1);
	int32		what = PG_GETARG_INT32(2);
	SiftMaintReq req = {.db = MyDatabaseId,.rel = rel,.kind = SIFT_MK_COMPACT_PART,.tier = SIFT_MAINT_TIER_DEFAULT};
	SiftMaintShmem *m = sift_maint_table();
	TimestampTz start;

	if (m == NULL)
		elog(ERROR, "sift test: the maintenance queue is not there");
	(void) sift_maint_enqueue(m, &sift_maint_server_host, &req);
	start = GetCurrentTimestamp();
	for (int64 n = 0; n < iters; n++)
	{
		if (what == 0)
			(void) sift_maint_enqueue(m, &sift_maint_server_host, &req);
		else
			sift_maint_heat_note(m, rel + (Oid) (n & 63));
		if ((n & 1023) == 0)
			CHECK_FOR_INTERRUPTS();
	}
	PG_RETURN_INT64(GetCurrentTimestamp() - start);
}

#endif
