/*
 * test/unit/col/f2/tier_policy.c - the policies a session opened, checked again against the catalog after it changed (col/f2/tier/policy.c): a check an error cuts short leaves them to be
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

#include "col/f2/tier/policy.c"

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

/* The catalog names no policy of the id any longer, or cannot be read */
void
sift_owner_sql(Oid rel, const SiftOwnerSql *q)
{
	catalog_reads++;
	if (catalog_fails)
		ereport(ERROR, (errcode(ERRCODE_QUERY_CANCELED), errmsg("canceling statement due to user request")));
}

/* What opened_for does first */
static void
run_revalidate(void *arg)
{
	if (policies_checked != policies_changes)
		revalidate();
}

static void
test_a_failed_recheck_is_made_again(void)
{
	Opened		slot = {.policy_id = 1,.loaded = true};

	sift_lru_add(&opened, &slot.node, false);
	policies_changes = 1;
	policies_checked = 0;
	catalog_fails = true;
	SIFT_CHECKF(!pgshim_try(run_revalidate, NULL), "the recheck is cancelled");
	SIFT_CHECKF(policies_checked != policies_changes && !slot.retired, "a cancelled recheck leaves the policies to be checked again");
	catalog_fails = false;
	catalog_reads = 0;
	SIFT_CHECK(pgshim_try(run_revalidate, NULL));
	SIFT_CHECKF(catalog_reads == 1 && slot.retired && policies_checked == policies_changes, "the next ask reads the catalog and retires the id that names no policy now");
	dlist_delete(&slot.node);
}

/* The cutoff of a span reaching past the earliest time a timestamp holds is that earliest time, not a wrap to the latest */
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

/* Explicit unreached in-tree test doubles (not autostubbed) */
void sift_f2_rel_invalidate(Oid relid) { pgshim_unreached("sift_f2_rel_invalidate"); }
void sift_tier_cache_close(SiftTierCache *c) { pgshim_unreached("sift_tier_cache_close"); }
void sift_tier_close(SiftTierBackend *be) { pgshim_unreached("sift_tier_close"); }
