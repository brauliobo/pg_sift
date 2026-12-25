/*
 * test/unit/col/f2/tier_policy.c - the policies a session opened, checked again against the catalog after it changed: a check an error cuts short leaves them to be
 * checked again, so that an id that names another location is never read through as the old one; the cutoff of a span never wraps.
 */
#define SIFT_S49_STANDALONE 1

#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include "test/common/check.h"
#include "test/common/pgshim.h"

#include "col/f2/store/store.h"
#include "col/f2/tier/host.h"
#include "core/owner_sql.h"
#include "host_pg/ffi_pg.h"

extern bool sift_tier_test_revalidate_cycle(bool setup);
extern SiftStatus sift_tier_pg_op_try(int op, void *a, SiftErrBuf *err);
extern void sift_tier_pg_info(int op, void *a);

SiftStatus
sift_tier_pg_op_try(int op, void *a pg_attribute_unused(), SiftErrBuf *err)
{
	SiftStatus	st;

	SIFT_HOST_TRY(err, st)
	{
		if (op == 1 || op == 3)
		{
			SiftOwnerSql q = {0};

			sift_owner_sql(100, &q);
		}
	}
	SIFT_HOST_CATCH();
	return st;
}

void
sift_tier_pg_info(int op pg_attribute_unused(), void *a pg_attribute_unused())
{
}

static bool catalog_fails;
static int	catalog_reads;

Oid
get_namespace_oid(const char *nspname, bool missing_ok)
{
	return 1;
}

Oid
get_relname_relid(const char *relname, Oid relnamespace)
{
	return 100;
}

uint32
GetSysCacheHashValue(int cacheId, Datum key1, Datum key2, Datum key3, Datum key4)
{
	return 7;
}

void
sift_owner_sql(Oid rel, const SiftOwnerSql *q)
{
	catalog_reads++;
	if (catalog_fails)
		ereport(ERROR, (errcode(ERRCODE_QUERY_CANCELED), errmsg("canceling statement due to user request")));
}

static bool do_setup;

static void
run_cycle(void *arg)
{
	*(bool *) arg = sift_tier_test_revalidate_cycle(do_setup);
}

static void
test_a_failed_recheck_is_made_again(void)
{
	bool		retired = false;

	catalog_fails = true;
	do_setup = true;
	SIFT_CHECKF(!pgshim_try(run_cycle, &retired), "the recheck is cancelled");
	catalog_fails = false;
	catalog_reads = 0;
	do_setup = false;
	SIFT_CHECK(pgshim_try(run_cycle, &retired));
	SIFT_CHECKF(catalog_reads == 1, "a cancelled recheck leaves the policies to be checked again (%d reads)", catalog_reads);
	SIFT_CHECKF(retired, "the id that names no policy now is retired");
}

static void
test_cutoff_before_the_epoch_does_not_wrap(void)
{
	SiftF2Store store = {.time_unit = {1}};

	SIFT_CHECKF(sift_tier_cutoff(&store, 0, PG_INT64_MIN + 10, 100) == PG_INT64_MIN, "a span past the earliest time is the earliest time");
}

int
main(void)
{
	pgshim_reset();
	test_a_failed_recheck_is_made_again();
	test_cutoff_before_the_epoch_does_not_wrap();
	return sift_check_summary();
}

void sift_f2_rel_invalidate(Oid relid) { pgshim_unreached("sift_f2_rel_invalidate"); }
