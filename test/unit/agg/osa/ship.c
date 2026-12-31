/*
 * agg/osa/ship.c - agg_osa_hold huge allocation at >44.74M groups (1 GiB OsaPosition array).
 */
#include "postgres.h"

#include "utils/memutils.h"
#include "utils/typcache.h"

#include "agg/gen/gen.h"
#include "test/common/check.h"
#include "test/common/pgshim.h"

MemoryContext
sift_mem_allocset_create(MemoryContext parent, const char *name)
{
	(void) name;
	return parent;
}

void
get_typlenbyval(Oid typid, int16 *typlen, bool *typbyval)
{
	(void) typid;
	*typlen = sizeof(int64);
	*typbyval = true;
}

TypeCacheEntry *
lookup_type_cache(Oid type_id, int flags)
{
	static TypeCacheEntry ent = {.typlen = sizeof(int64), .typbyval = true};

	(void) type_id;
	(void) flags;
	return &ent;
}

void
agg_gen_sort_each(struct AggGenSort *s, AggPairFn fn, void *arg)
{
	(void) s;
	(void) fn;
	(void) arg;
}

static void
test_osa_hold_over_44m_groups(void)
{
	AggGen		gen = {.cx = CurrentMemoryContext};
	AggGenArg	arg = {.typid = INT8OID};
	AggGenAgg	ga = {.arg = &arg,.nsid = (uint32) (MaxAllocSize / 24) + 1};

	agg_osa_hold(&gen, &ga);
	SIFT_CHECK(ga.held != NULL);
	agg_osa_release(&ga);
	pgshim_reset();
}

int
main(void)
{
	pgshim_keep();
	pgshim_xact_begin();
	test_osa_hold_over_44m_groups();
	pgshim_xact_end();
	return sift_check_summary();
}

/* Explicit unreached in-tree test doubles (not autostubbed) */
void agg_gen_keep_result(AggGen *gen, AggGenAgg *ga, AggAcc *acc, Datum value, bool isnull) { pgshim_unreached("agg_gen_keep_result"); }
void agg_gen_sort_put_weighted(struct AggGenSort *s, uint32 sid, const Datum *args, const bool *nulls, int64 count) { pgshim_unreached("agg_gen_sort_put_weighted"); }
