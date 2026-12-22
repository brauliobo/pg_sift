/*
 * test/unit/col/f2/plan_cache_oom.c - a reload of the plan snapshot of col/f2/cache.c that runs out of memory at any of its allocations leaves the snapshot whole: the part lists, the
 * partitions, the table of their places, the scope maps and the card view it held are all still there to read (AddressSanitizer finds a read of one that was freed). The card
 * views that another statement pins are kept when new ones replace them, and go with the last pin.
 */
#define SIFT_S49_STANDALONE 1

#include "postgres.h"

#include "access/xlog.h"
#include "lib/ilist.h"
#include "miscadmin.h"
#include "port/pg_bitutils.h"
#include "utils/hsearch.h"
#include "utils/memutils.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include "test/common/bench.h"
#include "test/common/oom.h"

#define palloc(n)	oom_alloc(CurrentMemoryContext, n)
#define palloc0(n)	oom_alloc_zero(CurrentMemoryContext, n)
#define sift_cache_delete_context(cx)		test_delete(cx)
#define sift_cache_adopt_in(cx, parent)	test_adopt(cx, parent)

uint64
sift_cache_tick(void)
{
	static uint64 tick;

	return ++tick;
}

static void test_delete(MemoryContext cx);
static void test_adopt(MemoryContext cx, MemoryContext parent);

#include "col/f2/cache.c"
#include "col/f2/cache_views.c"

#undef palloc
#undef palloc0
#undef MemoryContextAlloc
#undef MemoryContextAllocZero
#undef repalloc
#undef sift_cache_delete_context
#undef sift_cache_adopt_in

enum { NPARTS = 3 };

static int	npartitions;
static uint64 dir_gen;

MemoryContext
sift_mem_allocset_create(MemoryContext parent, const char *name)
{
	return CurrentMemoryContext;
}

void
sift_stats_share(SiftStat s, int64 n)
{
}

bool
RecoveryInProgress(void)
{
	return false;
}

void
sift_struct_read_begin(Relation rel, SiftStructRead *read)
{
	(void) rel;
	memset(read, 0, sizeof(*read));
}

void
sift_struct_read_end(SiftStructRead *read)
{
	(void) read;
}

SiftShmIndexMeta
sift_col_meta_shm(const Relation rel, const SiftColMetaPageData *m)
{
	(void) rel;
	return (SiftShmIndexMeta) {
		.manifest_version = m->manifest_version,
		.nscopes = m->nscopes,
		.total_rows = m->total_rows,
	};
}

SiftManifestRead
sift_manifest_read_directory(Relation rel, SiftColMetaPageData *page, SiftManifestScopeRef **scopes, int *nscopes)
{
	SiftManifestRead mr = {.n = npartitions,.version = 1};

	(void) rel;
	*page = (SiftColMetaPageData) {.manifest_version = mr.version,.nscopes = 2,.total_rows = 1000};
	mr.entries = palloc0(npartitions * sizeof(SiftPartitionEntry));
	for (int i = 0; i < npartitions; i++)
	{
		mr.entries[i].part_id = i + 1;
		mr.entries[i].manifest_gen = dir_gen;
		mr.entries[i].nparts = NPARTS;
	}
	if (scopes != NULL)
	{
		SiftManifestScopeRef *refs = palloc0(2 * sizeof(SiftManifestScopeRef));

		for (uint32 i = 0; i < 2; i++)
		{
			refs[i].scope_ord = i;
			refs[i].meta_gen = 7;
		}
		*scopes = refs;
		*nscopes = 2;
	}
	return mr;
}

SiftPartDesc *
sift_manifest_read_parts(Relation rel, const SiftPartitionEntry *entry, int *nparts)
{
	SiftPartDesc *parts = palloc0(NPARTS * sizeof(SiftPartDesc));

	for (int i = 0; i < NPARTS; i++)
		parts[i].part_gen = entry->part_id * 100 + i;
	*nparts = NPARTS;
	return parts;
}

Size
MemoryContextMemAllocated(MemoryContext context, bool recurse)
{
	return 0;
}

void
sift_cache_resync_context(MemoryContext cx)
{
}

Size sift_cache_limit_bytes(void) { return MaxAllocSize; }
bool sift_cache_room(Size need) { return need <= MaxAllocSize; }

bool
sift_cache_commit(void)
{
	return true;
}

void
sift_cache_retire_context(MemoryContext cx)
{
	(void) cx;
}

/* The card contexts of the test, by the context they were adopted under: a delete frees the ones under it too */
enum { NCARDS = 8 };

static MemoryContext card_parent[NCARDS];
static bool card_deleted[NCARDS];

static int
card_of(MemoryContext cx)
{
	return (uintptr_t) cx >= 0x10 && (uintptr_t) cx < 0x10 * (NCARDS + 1) ? (int) ((uintptr_t) cx / 0x10) - 1 : -1;
}

static MemoryContext
card(int i)
{
	return (MemoryContext) (uintptr_t) (0x10 * (i + 1));
}

static void
test_adopt(MemoryContext cx, MemoryContext parent)
{
	if (card_of(cx) >= 0)
		card_parent[card_of(cx)] = parent;
}

static void
test_delete(MemoryContext cx)
{
	if (card_of(cx) < 0)
		return;
	card_deleted[card_of(cx)] = true;
	for (int i = 0; i < NCARDS; i++)
		if (card_parent[i] == cx)
			test_delete(card(i));
}

static SiftShmIndexMeta meta = {.manifest_version = 1,.nscopes = 2,.total_rows = 1000};
static FormData_pg_index unique_index = {.indisunique = true};
static RelationData relation = {.rd_index = &unique_index};
static SiftPlanSnapshot snap;

static void
reload(void *arg)
{
	load(&snap, NULL, &relation, &meta);
}

/* Everything the snapshot names is there to read, and says what a read of the directory of dir_gen gave */
static void
snapshot_whole(uint64 gen)
{
	SIFT_CHECK(snap.npartitions == npartitions);
	for (int i = 0; i < snap.npartitions; i++)
	{
		SIFT_CHECKF(snap.partitions[i].part_id == (uint64) i + 1 && snap.partlists[i].manifest_gen == gen,
					"partition %d names part %llu of generation %llu", i, (unsigned long long) snap.partitions[i].part_id, (unsigned long long) snap.partlists[i].manifest_gen);
		for (int p = 0; p < snap.partlists[i].nparts; p++)
			SIFT_CHECK(snap.partlists[i].parts[p].part_gen == (uint64) (i + 1) * 100 + p);
		SIFT_CHECK(snap.part_id_ht == NULL || part_id_place(snap.partitions, snap.part_id_ht, snap.part_id_mask, i + 1) == i);
	}
	for (int i = 0; i < snap.nscope_maps; i++)
		SIFT_CHECK(!snap.scope_maps[i].loaded || snap.scope_maps[i].meta_gen == 7);
}

/* Every allocation of a reload that moves every partition fails in turn: the snapshot keeps what it read before */
static void
test_reload_oom(void)
{
	int			n;

	npartitions = PART_ID_HT_MIN_PARTITIONS + 4;
	dir_gen = 1;
	SIFT_CHECK(pgshim_try(reload, NULL));
	SIFT_CHECK(snap.fingerprinted);
	snap.scope_maps = palloc0(2 * sizeof(SiftPlanScopeMap));
	snap.nscope_maps = 2;
	snap.scope_maps[0] = (SiftPlanScopeMap) {.scope_ord = 0,.loaded = true,.meta_gen = 7};
	snapshot_whole(1);
	dir_gen = 2;
	oom_allocs = 0;
	SIFT_CHECK(pgshim_try(reload, NULL));
	snapshot_whole(2);
	n = oom_allocs;
	for (int k = 0; k < n; k++)
	{
		snap.card_cx = card(0);
		snap.card_built = true;
		card_deleted[0] = false;
		dir_gen = 3 + k;
		oom_after = k;
		SIFT_CHECKF(!pgshim_try(reload, NULL), "allocation %d of %d failed", k, n);
		oom_after = -1;
		snapshot_whole(2 + k);
		SIFT_CHECKF(snap.card_cx == card(0) && snap.card_built && !card_deleted[0], "a reload that failed at allocation %d dropped the card view", k);
		dir_gen = 3 + k;
		SIFT_CHECK(pgshim_try(reload, NULL));
		snapshot_whole(3 + k);
	}
}

static void
unpin_one(void)
{
	Unpin		u = {.snap = &snap};

	unpin(&u);
}

/* A card view another statement pins is kept until its last pin goes, with every view put while it was pinned; one nobody else pins is freed when it is replaced */
static void
test_card_put_pinned(void)
{
	memset(card_deleted, 0, sizeof(card_deleted));
	snap.card_cx = NULL;
	sift_lru_add(&eviction, &snap.queue, true);
	snap.pins = 1;
	sift_plan_card_put(&snap, NULL, card(1), 1, NULL, 0);
	sift_plan_card_put(&snap, NULL, card(2), 1, NULL, 0);
	SIFT_CHECKF(snap.card_cx == card(2) && snap.card_old == NULL && card_deleted[1], "the view only its own statement read is freed, not kept");
	snap.pins = 2;
	sift_plan_card_put(&snap, NULL, card(3), 1, NULL, 0);
	SIFT_CHECKF(snap.card_cx == card(3) && snap.card_old == card(2) && !card_deleted[2], "the view another statement pins is kept");
	snap.pins = 3;
	sift_plan_card_put(&snap, NULL, card(4), 1, NULL, 0);
	SIFT_CHECKF(snap.card_cx == card(4) && snap.card_old == card(2) && !card_deleted[3], "a second view put while pinned is kept with the first");
	unpin_one();
	unpin_one();
	SIFT_CHECKF(snap.card_old == card(2) && !card_deleted[2] && !card_deleted[3], "the views stay while a pin is left");
	unpin_one();
	SIFT_CHECKF(snap.card_old == NULL && card_deleted[2] && card_deleted[3] && !card_deleted[4], "the last unpin frees every replaced view and keeps the current one");
}

static void
test_scope_merge(void)
{
	SiftPlanScopeMap *maps = palloc0(4 * sizeof(*maps));
	SiftManifestScopeRef refs[] = {{.scope_ord = 2,.meta_gen = 9}, {.scope_ord = 4,.meta_gen = 3}, {.scope_ord = 8,.meta_gen = 7}};
	SiftPlanSnapshot plan = {.scope_maps = maps,.nscope_maps = 4,.scopes = refs,.nscopes = lengthof(refs)};
	SiftPlanScopeMap *next;

	maps[0] = (SiftPlanScopeMap) {.loaded = true,.scope_ord = 1,.meta_gen = 9};
	maps[2] = (SiftPlanScopeMap) {.loaded = true,.scope_ord = 4,.meta_gen = 2};
	maps[3] = (SiftPlanScopeMap) {.loaded = true,.scope_ord = 8,.meta_gen = 7,.schema_hash = 123};
	next = next_scope_maps(&plan, refs, lengthof(refs));
	SIFT_CHECK(!next[0].loaded && !next[1].loaded);
	SIFT_CHECK(next[2].loaded && next[2].schema_hash == 123);
	SIFT_CHECK(scope_position(&plan, 2) == 0 && scope_position(&plan, 8) == 2);
	SIFT_CHECK(scope_position(&plan, 3) == -1 && scope_position(&plan, 9) == -1);
}

int
main(void)
{
	test_reload_oom();
	test_card_put_pinned();
	test_scope_merge();
	pgshim_reset();
	return sift_check_summary();
}

extern void pgshim_unreached(const char *what) __attribute__((noreturn));
MemoryContext sift_cache_create_context_in(MemoryContext parent, const char *name) { pgshim_unreached("sift_cache_create_context_in"); }
Size sift_cache_cx_bytes(MemoryContext cx) { pgshim_unreached("sift_cache_cx_bytes"); }
void sift_cache_destroy_hash(struct HTAB *hash) { pgshim_unreached("sift_cache_destroy_hash"); }
bool sift_cache_used_in_xact(uint64 tick) { pgshim_unreached("sift_cache_used_in_xact"); }
