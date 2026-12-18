/*
 * test/unit/core/shm/manifest_invalidate.c - listener registration and dispatch
 * order of core/shm/manifest.c: duplicate registration is idempotent, lease
 * invalidation always precedes registered listeners, ordinary invalidation skips
 * drop-only listeners, committed drop invokes ordinary and drop-only listeners
 * in registration order, and database invalidation invokes lease DB invalidation
 * before all registered DB listeners.
 */
#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include "test/common/bench.h"

#include "core/shm/manifest.c"

typedef enum EventKind
{
	EV_LEASE_REL,
	EV_LEASE_DB,
	EV_ORD1_REL,
	EV_ORD1_DB,
	EV_DROP1_REL,
	EV_DROP1_DB,
	EV_ORD2_REL,
	EV_ORD2_DB,
	EV_REL_ONLY,
	EV_DB_ONLY,
	EV_EXTRA_REL,
	EV_EXTRA_DB,
} EventKind;

typedef struct Event
{
	EventKind	kind;
	RelFileLocator loc;
	Oid			db;
} Event;

#define MAX_TRACE 64
static Event trace[MAX_TRACE];
static int	ntrace;

static void
trace_reset(void)
{
	ntrace = 0;
}

static void
trace_rel(EventKind kind, const RelFileLocator *loc)
{
	SIFT_CHECK(ntrace < MAX_TRACE);
	if (ntrace < MAX_TRACE)
	{
		trace[ntrace].kind = kind;
		trace[ntrace].loc = *loc;
		trace[ntrace].db = InvalidOid;
		ntrace++;
	}
}

static void
trace_db(EventKind kind, Oid db)
{
	SIFT_CHECK(ntrace < MAX_TRACE);
	if (ntrace < MAX_TRACE)
	{
		trace[ntrace].kind = kind;
		memset(&trace[ntrace].loc, 0, sizeof(RelFileLocator));
		trace[ntrace].db = db;
		ntrace++;
	}
}

void
sift_lease_invalidate(const RelFileLocator *locator)
{
	trace_rel(EV_LEASE_REL, locator);
}

void
sift_lease_invalidate_db(Oid db)
{
	trace_db(EV_LEASE_DB, db);
}

static void ord1_rel(const RelFileLocator *loc) { trace_rel(EV_ORD1_REL, loc); }
static void ord1_db(Oid db) { trace_db(EV_ORD1_DB, db); }
static void drop1_rel(const RelFileLocator *loc) { trace_rel(EV_DROP1_REL, loc); }
static void drop1_db(Oid db) { trace_db(EV_DROP1_DB, db); }
static void ord2_rel(const RelFileLocator *loc) { trace_rel(EV_ORD2_REL, loc); }
static void ord2_db(Oid db) { trace_db(EV_ORD2_DB, db); }
static void rel_only(const RelFileLocator *loc) { trace_rel(EV_REL_ONLY, loc); }
static void db_only(Oid db) { trace_db(EV_DB_ONLY, db); }
static void extra_rel_a(const RelFileLocator *loc) { trace_rel(EV_EXTRA_REL, loc); }
static void extra_rel_b(const RelFileLocator *loc) { trace_rel(EV_EXTRA_REL, loc); }
static void extra_rel_c(const RelFileLocator *loc) { trace_rel(EV_EXTRA_REL, loc); }
static void extra_rel_d(const RelFileLocator *loc) { trace_rel(EV_EXTRA_REL, loc); }
static void extra_db_a(Oid db) { trace_db(EV_EXTRA_DB, db); }

static bool
loc_eq(RelFileLocator a, RelFileLocator b)
{
	return a.spcOid == b.spcOid && a.dbOid == b.dbOid && a.relNumber == b.relNumber;
}

static void
check_rel_trace(const EventKind *want, int nwant, RelFileLocator loc, const char *label)
{
	SIFT_CHECKF(ntrace == nwant, "%s: event count %d != %d", label, ntrace, nwant);
	for (int i = 0; i < nwant && i < ntrace; i++)
	{
		SIFT_CHECKF(trace[i].kind == want[i], "%s[%d]: kind %d != %d", label, i, trace[i].kind, want[i]);
		SIFT_CHECKF(loc_eq(trace[i].loc, loc), "%s[%d]: locator mismatch", label, i);
	}
}

static void
check_db_trace(const EventKind *want, int nwant, Oid db, const char *label)
{
	SIFT_CHECKF(ntrace == nwant, "%s: event count %d != %d", label, ntrace, nwant);
	for (int i = 0; i < nwant && i < ntrace; i++)
	{
		SIFT_CHECKF(trace[i].kind == want[i], "%s[%d]: kind %d != %d", label, i, trace[i].kind, want[i]);
		SIFT_CHECKF(trace[i].db == db, "%s[%d]: db %u != %u", label, i, trace[i].db, db);
	}
}

static void
test_order_and_dedup(void)
{
	RelFileLocator loc = {.spcOid = 1663, .dbOid = 42, .relNumber = 9001};
	const EventKind want_ordinary[] = {EV_LEASE_REL, EV_ORD1_REL, EV_ORD2_REL, EV_REL_ONLY};
	const EventKind want_drop[] = {EV_LEASE_REL, EV_ORD1_REL, EV_DROP1_REL, EV_ORD2_REL, EV_REL_ONLY};
	const EventKind want_db[] = {EV_LEASE_DB, EV_ORD1_DB, EV_DROP1_DB, EV_ORD2_DB, EV_DB_ONLY};

	ninvalidators = 0;
	sift_shm_manifest_register_invalidator(ord1_rel, ord1_db);
	sift_shm_manifest_register_drop(drop1_rel, drop1_db);
	sift_shm_manifest_register_invalidator(ord2_rel, ord2_db);
	sift_shm_manifest_register_invalidator(rel_only, NULL);
	sift_shm_manifest_register_drop(NULL, db_only);
	SIFT_CHECKF(ninvalidators == 5, "registered 5 distinct listeners, got %d", ninvalidators);

	/* Duplicate registration is idempotent */
	sift_shm_manifest_register_invalidator(ord1_rel, ord1_db);
	sift_shm_manifest_register_drop(drop1_rel, drop1_db);
	sift_shm_manifest_register_invalidator(rel_only, NULL);
	sift_shm_manifest_register_drop(NULL, db_only);
	SIFT_CHECKF(ninvalidators == 5, "duplicate registrations must not grow table, got %d", ninvalidators);

	/* Ordinary invalidation (quarantine false/true) and forget: lease first, drop-only skipped */
	trace_reset();
	sift_shm_manifest_invalidate(&loc, false);
	check_rel_trace(want_ordinary, 4, loc, "invalidate(false)");

	trace_reset();
	sift_shm_manifest_invalidate(&loc, true);
	check_rel_trace(want_ordinary, 4, loc, "invalidate(true)");

	trace_reset();
	sift_shm_manifest_forget(&loc);
	check_rel_trace(want_ordinary, 4, loc, "forget");

	/* Committed drop: lease first, then ordinary and drop-only in registration order */
	trace_reset();
	sift_shm_manifest_drop_rel(&loc);
	check_rel_trace(want_drop, 5, loc, "drop_rel");

	/* Database invalidation: lease DB first, then all DB listeners (ordinary and drop-only) */
	trace_reset();
	sift_shm_manifest_invalidate_db(42);
	check_db_trace(want_db, 5, 42, "invalidate_db");
}

static void
test_capacity_bound(void)
{
	RelFileLocator loc = {.spcOid = 1663, .dbOid = 77, .relNumber = 1234};

	ninvalidators = 0;
	sift_shm_manifest_register_invalidator(ord1_rel, ord1_db);
	sift_shm_manifest_register_drop(drop1_rel, drop1_db);
	sift_shm_manifest_register_invalidator(ord2_rel, ord2_db);
	sift_shm_manifest_register_invalidator(rel_only, NULL);
	sift_shm_manifest_register_drop(NULL, db_only);
	sift_shm_manifest_register_invalidator(extra_rel_a, extra_db_a);
	sift_shm_manifest_register_invalidator(extra_rel_b, NULL);
	sift_shm_manifest_register_invalidator(extra_rel_c, NULL);
	SIFT_CHECKF(ninvalidators == MAX_INVALIDATORS, "filled to MAX_INVALIDATORS (%d), got %d",
				MAX_INVALIDATORS, ninvalidators);

	/* Overflow beyond MAX_INVALIDATORS is ignored without corrupting the table */
	sift_shm_manifest_register_invalidator(extra_rel_d, NULL);
	SIFT_CHECKF(ninvalidators == MAX_INVALIDATORS, "overflow registration ignored, got %d", ninvalidators);

	trace_reset();
	sift_shm_manifest_drop_rel(&loc);
	/* lease + 7 listeners with non-NULL on_rel (db_only has NULL on_rel) */
	SIFT_CHECKF(ntrace == 8, "full table drop_rel trace len %d != 8", ntrace);
	SIFT_CHECK(trace[0].kind == EV_LEASE_REL);
}

int
main(void)
{
	test_order_and_dedup();
	test_capacity_bound();
	return sift_check_summary();
}
