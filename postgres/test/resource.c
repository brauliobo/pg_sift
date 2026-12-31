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
release_nothing(void *arg pg_attribute_unused())
{
}

static const char *
clean_up(void)
{
	MemoryContext cx = AllocSetContextCreate(CurrentMemoryContext, "sift cleanup in a report", ALLOCSET_SMALL_SIZES);

	sift_on_reset(cx, release_nothing, NULL);
	MemoryContextDelete(cx);
	return "after a cleanup";
}

static const char *
report_and_clean_up(void)
{
	ereport(NOTICE, (errdetail("The inner detail."), errmsg("inner message %s", clean_up())));
	return "after the inner one";
}

static void
report_in_a_report(void *arg pg_attribute_unused())
{
	ereport(NOTICE, (errdetail("The outer detail."), errmsg("outer message %s", report_and_clean_up())));
}

SiftStatus
sift_test_clean_up_in_a_report(SiftErrBuf *err)
{
	return sift_guard(report_in_a_report, NULL, err);
}
#endif
