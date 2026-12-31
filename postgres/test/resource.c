#include "postgres.h"
#include "core/pg.h"
#include "postgres/ffi.h"
#include "postgres/guard.h"
#include "postgres/reset.h"
#include "utils/inval.h"

#ifdef SIFT_TESTING
static void
ct_burn_inval(Datum arg pg_attribute_unused(), Oid relid pg_attribute_unused())
{
}

void
sift_test_consume_relcache_slot(void)
{
	CacheRegisterRelcacheCallback(ct_burn_inval, (Datum) 0);
}

void
sift_test_leak_allocations(void)
{
	static void *volatile sink;

	for (int i = 0; i < 256; i++)
		sink = malloc(1000 + i);
	(void) sink;
	sink = NULL;
}

static void
fail_release(void *arg pg_attribute_unused())
{
	ereport(ERROR, (errcode(ERRCODE_DIVISION_BY_ZERO), errmsg("the cleanup failed")));
}

/* The way of code that frees its memory before it raises the error again. */
static void
fail_and_clean_up(void *arg pg_attribute_unused())
{
	MemoryContext cx = AllocSetContextCreate(CurrentMemoryContext, "sift failing cleanup", ALLOCSET_SMALL_SIZES);

	sift_on_reset(cx, fail_release, NULL);
	PG_TRY();
	{
		ereport(ERROR, (errcode(ERRCODE_CHECK_VIOLATION), errmsg("the first error"), errdetail("Its detail.")));
	}
	PG_CATCH();
	{
		MemoryContextDelete(cx);
		PG_RE_THROW();
	}
	PG_END_TRY();
}

SiftStatus
sift_test_fail_and_clean_up(SiftErrBuf *err)
{
	return sift_guard(fail_and_clean_up, NULL, err);
}
#endif
