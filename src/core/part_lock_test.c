/*
 * core/part_lock_test.c - SQL test helpers for partition locks (core/part_lock.h),
 * compiled only with SIFT_TESTING.
 */
#include "postgres.h"

#ifdef SIFT_TESTING

#include "fmgr.h"
#include "storage/lwlock.h"
#include "storage/relfilelocator.h"

#include "core/part_lock.h"

PG_FUNCTION_INFO_V1(sift_test_part_lock_stripe);
PG_FUNCTION_INFO_V1(sift_test_part_lock_try);
PG_FUNCTION_INFO_V1(sift_test_part_unlock);
PG_FUNCTION_INFO_V1(sift_test_part_lock_pair);
PG_FUNCTION_INFO_V1(sift_test_part_unlock_pair);

static RelFileLocator
locator_of(Oid rel)
{
	return (RelFileLocator) {.spcOid = 1,.dbOid = 2,.relNumber = rel};
}

Datum
sift_test_part_lock_stripe(PG_FUNCTION_ARGS)
{
	RelFileLocator loc = locator_of(PG_GETARG_OID(0));

	PG_RETURN_INT32((int32) sift_part_lock_stripe(&loc, PG_GETARG_INT32(1)));
}

Datum
sift_test_part_lock_try(PG_FUNCTION_ARGS)
{
	RelFileLocator loc = locator_of(PG_GETARG_OID(0));

	PG_RETURN_BOOL(sift_part_lock_conditional(&loc, PG_GETARG_INT32(1), PG_GETARG_BOOL(2) ? LW_EXCLUSIVE : LW_SHARED));
}

Datum
sift_test_part_unlock(PG_FUNCTION_ARGS)
{
	RelFileLocator loc = locator_of(PG_GETARG_OID(0));

	sift_part_unlock(&loc, PG_GETARG_INT32(1));
	PG_RETURN_VOID();
}

Datum
sift_test_part_lock_pair(PG_FUNCTION_ARGS)
{
	RelFileLocator loc = locator_of(PG_GETARG_OID(0));

	sift_part_lock_pair(&loc, PG_GETARG_INT32(1), PG_GETARG_INT32(2));
	PG_RETURN_VOID();
}

Datum
sift_test_part_unlock_pair(PG_FUNCTION_ARGS)
{
	RelFileLocator loc = locator_of(PG_GETARG_OID(0));

	sift_part_unlock_pair(&loc, PG_GETARG_INT32(1), PG_GETARG_INT32(2));
	PG_RETURN_VOID();
}

#endif							/* SIFT_TESTING */
