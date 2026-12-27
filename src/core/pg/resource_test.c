#include "postgres.h"
#include "core/pg/resource_test.h"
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
#endif
