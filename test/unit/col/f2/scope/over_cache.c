/*
 * test/unit/col/f2/scope/over_cache.c - the exclusion cubes a scan keeps across statements (col/f2/scope/over_cache.c): a second put of a (key, span) the
 * cache holds replaces its cube and frees the one it held, with or without a cube in its place, so that repeated puts never grow an entry, and a get answers
 * the last put.
 */
#define SIFT_S49_STANDALONE 1

#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include "test/common/check.h"
#include "test/common/pgshim.h"

static void count_delete_context(MemoryContext cx);

#define sift_cache_delete_context	count_delete_context
#include "core/cache_slot.c"
#include "col/f2/scope/over_cache.c"
#undef sift_cache_delete_context

#define NENT	8

volatile sig_atomic_t InterruptPending = false;
bool		sift_scope_xs_on = false;
SiftScopeExecStats sift_scope_xs;

static GoneEntry ents[NENT];
static bool ent_used[NENT];
static int	deleted;

static void
count_delete_context(MemoryContext cx)
{
	deleted += cx != NULL;
}

HTAB *
hash_create(const char *tabname, long nelem, const HASHCTL *info, int flags)
{
	memset(ent_used, 0, sizeof(ent_used));
	return (HTAB *) ents;
}

void *
hash_search(HTAB *hashp, const void *keyPtr, HASHACTION action, bool *foundPtr)
{
	for (int i = 0; i < NENT; i++)
		if (ent_used[i] && memcmp(&ents[i].k, keyPtr, sizeof(GoneKey)) == 0)
		{
			if (foundPtr != NULL)
				*foundPtr = true;
			return &ents[i];
		}
	if (action != HASH_ENTER)
		return NULL;
	for (int i = 0; i < NENT; i++)
		if (!ent_used[i])
		{
			ent_used[i] = true;
			memcpy(&ents[i].k, keyPtr, sizeof(GoneKey));
			*foundPtr = false;
			return &ents[i];
		}
	return NULL;
}

void
sift_cache_register(const SiftCacheKind *kind)
{
}

bool
sift_cache_room(Size need)
{
	return true;
}

bool
sift_cache_commit(void)
{
	return true;
}

uint64
sift_cache_tick(void)
{
	static uint64 tick;

	return ++tick;
}

MemoryContext
sift_cache_create_context_in(MemoryContext parent, const char *name)
{
	return AllocSetContextCreateInternal(parent, name, ALLOCSET_DEFAULT_SIZES);
}

void
sift_cache_adopt(MemoryContext cx)
{
}

Size
sift_cache_cx_bytes(MemoryContext cx)
{
	return 0;
}

void
sift_cache_adopt_in(MemoryContext cx, MemoryContext parent)
{
}

static int64
gone_rows(const SiftF2ScopeParts *p, SiftScopeGone *res)
{
	SiftScopeCubeAcc out;
	const SiftScopeSpan all = {.all = true};
	int64		rows;

	if (!sift_f2s_gone_cache_get(p, 1, all, &out, res))
		return -1;
	if (*res != SIFT_GONE_ROWS)
		return 0;
	rows = (int64) out.row_count;
	sift_scube_free(&out);
	return rows;
}

static void
test_summary_identity(const SiftF2ScopeParts *p, SiftF2ScopeCfg *sc, const SiftScopeCubeAcc *a)
{
	const SiftScopeSpan all = {.all = true};
	const RelFileLocator storage = sc->summary;
	SiftScopeGone res;

	sift_f2s_gone_cache_put(p, 1, all, a);
	sc->summary.spcOid++;
	SIFT_CHECK(gone_rows(p, &res) == -1);
	sc->summary = storage;
	SIFT_CHECK(gone_rows(p, &res) == 3);
	sift_pin_cache_drop_all(&gone_pool);
	deleted = 0;
}

int
main(void)
{
	RelationData rel = {.rd_locator = {1, 2, 3}};
	SiftF2ScopeCfg sc = {0};
	SnapshotData snap = {.snapshot_type = SNAPSHOT_MVCC,.xmin = 100,.xmax = 101};
	SiftF2ScopeParts p = {.rel = &rel,.sc = &sc,.snap = &snap,.excl_leaf = -1};
	const SiftScopeSpan all = {.all = true};
	SiftScopeCubeAcc a,
				b;
	SiftScopeGone res;

	sift_scube_init(&a, (SiftScopeShape) {.nmeas = 1});
	sift_scube_init(&b, (SiftScopeShape) {.nmeas = 1});
	a.row_count = 3;
	b.row_count = 5;
	test_summary_identity(&p, &sc, &a);
	sift_f2s_gone_cache_put(&p, 1, all, &a);
	SIFT_CHECKF(gone_rows(&p, &res) == 3 && deleted == 0, "the first put is answered");
	sc.summary.relNumber++;
	SIFT_CHECK(gone_rows(&p, &res) == -1);
	sc.summary.relNumber--;
	sift_f2s_gone_cache_put(&p, 1, all, &b);
	SIFT_CHECKF(deleted == 1, "a second put of the key freed %d cubes of the first", deleted);
	SIFT_CHECKF(gone_rows(&p, &res) == 5, "a get answers the second put");
	sift_f2s_gone_cache_put(&p, 1, all, NULL);
	SIFT_CHECKF(deleted == 2 && gone_rows(&p, &res) == 0 && res == SIFT_GONE_NONE, "a put of no cube freed the one held and answers none");
	sift_f2s_gone_cache_put(&p, 1, all, &a);
	SIFT_CHECKF(deleted == 2 && gone_rows(&p, &res) == 3, "a cube in place of none frees nothing");
	sift_pin_cache_drop_all(&gone_pool);
	SIFT_CHECKF(deleted == 3 && gone_rows(&p, &res) == -1, "dropping the cache frees its context and answers no get");
	sift_scube_free(&a);
	sift_scube_free(&b);
	return sift_check_summary();
}
