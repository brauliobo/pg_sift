/*
 * test/unit/col/f2/plan_cache_oom.c - a reload of the plan snapshot of col/f2/cache.c that runs out of memory at any of its allocations leaves the snapshot whole: the part lists, the
 * partitions, the table of their places and the scope maps it held are all still there to read (AddressSanitizer finds a read of one that was freed). A card view that another
 * statement pins is kept when a new one replaces it, and goes with the last pin.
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

#include "col/f2/cache.c"

#undef palloc
#undef palloc0
#undef MemoryContextAlloc
#undef MemoryContextAllocZero
#undef repalloc

enum { NPARTS = 3 };

static int	npartitions;
static uint64 dir_gen;

MemoryContext
sift_mem_allocset_create(MemoryContext parent, const char *name)
{
	return CurrentMemoryContext;
}

bool
sift_shm_snap_with_epoch(const RelFileLocator *locator, uint64 version, SiftShmSnapFn fn, void *arg)
{
	return false;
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

SiftManifestRead
sift_manifest_read_range(Relation rel, const uint8 *lo, const uint8 *hi)
{
	SiftManifestRead mr = {.n = npartitions,.version = 1};

	mr.entries = palloc0(npartitions * sizeof(SiftPartitionEntry));
	for (int i = 0; i < npartitions; i++)
	{
		mr.entries[i].part_id = i + 1;
		mr.entries[i].manifest_gen = dir_gen;
	}
	return mr;
}

SiftManifestScopeRef *
sift_manifest_read_scope_dir(Relation rel, BlockNumber scope_dir_blk, uint32 nscopes, uint64 scope_dir_gen, int *nread)
{
	SiftManifestScopeRef *refs = palloc0(Max(nscopes, 1) * sizeof(SiftManifestScopeRef));

	for (uint32 i = 0; i < nscopes; i++)
	{
		refs[i].scope_ord = i;
		refs[i].meta_gen = 7;
	}
	*nread = nscopes;
	return refs;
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

bool
sift_cache_commit(void)
{
	return true;
}

void
sift_cache_adopt_in(MemoryContext cx, MemoryContext parent)
{
}

static SiftShmIndexMeta meta = {.manifest_version = 1,.nscopes = 2,.total_rows = 1000};
static RelationData relation;
static SiftPlanSnapshot snap;

static void
reload(void *arg)
{
	load(&snap, &relation, &meta);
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
		dir_gen = 3 + k;
		oom_after = k;
		SIFT_CHECKF(!pgshim_try(reload, NULL), "allocation %d of %d failed", k, n);
		oom_after = -1;
		snapshot_whole(2 + k);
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

/* A card view another statement pins is kept until its last pin goes; one nobody else pins is freed when it is replaced */
static void
test_card_put_pinned(void)
{
	MemoryContext first = (MemoryContext) 0x10,
				second = (MemoryContext) 0x20,
				third = (MemoryContext) 0x30;

	snap.pins = 1;
	sift_plan_card_put(&snap, NULL, first, 1, NULL, 0);
	sift_plan_card_put(&snap, NULL, second, 1, NULL, 0);
	SIFT_CHECKF(snap.card_cx == second && snap.card_old == NULL, "the view only its own statement read is freed, not kept");
	snap.pins = 2;
	sift_plan_card_put(&snap, NULL, third, 1, NULL, 0);
	SIFT_CHECKF(snap.card_cx == third && snap.card_old == second, "the view another statement pins is kept");
	unpin_one();
	SIFT_CHECKF(snap.card_old == second, "the view stays while a pin is left");
	unpin_one();
	SIFT_CHECKF(snap.card_old == NULL, "the last unpin frees the replaced view");
}

int
main(void)
{
	test_reload_oom();
	test_card_put_pinned();
	pgshim_reset();
	return sift_check_summary();
}
