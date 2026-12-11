#include "postgres.h"

#include "access/heapam.h"
#include "catalog/index.h"
#include "lib/ilist.h"
#include "pgstat.h"
#include "tcop/pquery.h"
#include "utils/portal.h"
#include "utils/resowner.h"
#include "utils/snapmgr.h"

#include "col/api/validate.h"
#include "table/utility/validate.h"

typedef struct BuildSnapshot
{
	dlist_node	link;
	MemoryContextCallback cleanup;
	Portal		portal;
	Oid			heap;
	Oid			index;
	RelFileLocator heap_file;
	RelFileLocator index_file;
#ifdef SIFT_TESTING
	uint64		blocks;
	uint64		scans;
#endif
	Size		bytes;
	char		data[FLEXIBLE_ARRAY_MEMBER];
} BuildSnapshot;

static dlist_head builds = DLIST_STATIC_INIT(builds);
static TableAmRoutine validation_am;

static void
forget_build(void *arg)
{
	BuildSnapshot *build = arg;

	dlist_delete(&build->link);
}

void
sift_concurrent_validation_remember(Relation heap, Relation index, Snapshot snapshot)
{
	BuildSnapshot *build;
	Size		bytes;

	if (ActivePortal == NULL || heap->rd_tableam != GetHeapamTableAmRoutine())
		return;
	bytes = snapshot != NULL ? EstimateSnapshotSpace(snapshot) : 0;
	build = MemoryContextAlloc(ActivePortal->portalContext, offsetof(BuildSnapshot, data) + bytes);
	build->portal = ActivePortal;
	build->heap = RelationGetRelid(heap);
	build->index = RelationGetRelid(index);
	build->heap_file = heap->rd_locator;
	build->index_file = index->rd_locator;
	build->bytes = bytes;
	if (snapshot != NULL)
		SerializeSnapshot(snapshot, build->data);
	build->cleanup = (MemoryContextCallback) {.func = forget_build, .arg = build};
	MemoryContextRegisterResetCallback(ActivePortal->portalContext, &build->cleanup);
	dlist_push_head(&builds, &build->link);
}

static BuildSnapshot *
build_of(Relation heap, Relation index)
{
	dlist_iter	iter;

	dlist_foreach(iter, &builds)
	{
		BuildSnapshot *build = dlist_container(BuildSnapshot, link, iter.cur);

		if (build->portal == ActivePortal && build->heap == RelationGetRelid(heap) &&
			build->index == RelationGetRelid(index) && RelFileLocatorEquals(build->heap_file, heap->rd_locator) &&
			RelFileLocatorEquals(build->index_file, index->rd_locator))
			return build;
	}
	return NULL;
}

bool
sift_concurrent_validation_start(Relation heap, Relation index)
{
	BuildSnapshot *build = build_of(heap, index);

	if (build == NULL)
		return false;
#ifdef SIFT_TESTING
	build->blocks = sift_f2_validation_heap_blocks(heap);
	build->scans = heap->pgstat_info != NULL ? heap->pgstat_info->counts.numscans : 0;
#endif
	return true;
}

static void
restore_heapam(Datum arg)
{
	Relation	heap = (Relation) DatumGetPointer(arg);

	heap->rd_tableam = GetHeapamTableAmRoutine();
}

static const ResourceOwnerDesc validation_resource = {
	.name = "sift validation heap AM",
	.release_phase = RESOURCE_RELEASE_BEFORE_LOCKS,
	.release_priority = RELEASE_PRIO_RELCACHE_REFS - 1,
	.ReleaseResource = restore_heapam,
};

static void
validate_scan(Relation heap, Relation index, IndexInfo *info, Snapshot snapshot, ValidateIndexState *state)
{
	BuildSnapshot *build = build_of(heap, index);
	uint64		worker_blocks pg_attribute_unused() = 0;

	restore_heapam(PointerGetDatum(heap));
	ResourceOwnerForget(CurrentResourceOwner, PointerGetDatum(heap), &validation_resource);
	RelationDecrementReferenceCount(heap);
	Assert(build != NULL);
	if (build->bytes != 0)
		worker_blocks = sift_f2_validate_concurrent(heap, index, info, snapshot, state, build->data, build->bytes);
#ifdef SIFT_TESTING
	elog(DEBUG1, "sift validation counters: blocks=" UINT64_FORMAT " leader_scans=" UINT64_FORMAT,
		 worker_blocks + sift_f2_validation_heap_blocks(heap) - build->blocks,
		 (heap->pgstat_info != NULL ? (uint64) heap->pgstat_info->counts.numscans : 0) - build->scans);
#endif
}

/*
 * Keep the server's waits, snapshots, transaction boundaries and index swap. Substitute the
 * heap callback only between its index bulk-delete call and the validation scan of that index.
 */
void
sift_concurrent_validation_arm(Relation heap)
{
	Assert(heap->rd_tableam == GetHeapamTableAmRoutine());
	RelationIncrementReferenceCount(heap);
	ResourceOwnerEnlarge(CurrentResourceOwner);
	ResourceOwnerRemember(CurrentResourceOwner, PointerGetDatum(heap), &validation_resource);
	validation_am = *heap->rd_tableam;
	validation_am.index_validate_scan = validate_scan;
	heap->rd_tableam = &validation_am;
}
