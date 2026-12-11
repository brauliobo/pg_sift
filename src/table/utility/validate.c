#include "postgres.h"

#include "access/heapam.h"
#include "catalog/index.h"
#include "pgstat.h"
#include "utils/portal.h"
#include "utils/snapmgr.h"

#include "col/api/validate.h"
#include "core/derived.h"
#include "table/utility/validate.h"

typedef struct BuildSnapshot
{
	Oid			index;
	Size		bytes;
	char		data[FLEXIBLE_ARRAY_MEMBER];
} BuildSnapshot;

static SiftConcurrentValidation *current;
static TableAmRoutine validation_am;

static void
restore_heapam(SiftConcurrentValidation *validation)
{
	if (validation->heap != NULL)
	{
		validation->heap->rd_tableam = validation->heapam;
		validation->heap = NULL;
	}
}

void
sift_concurrent_validation_begin(SiftConcurrentValidation *validation)
{
	*validation = (SiftConcurrentValidation) {.outer = current};
	current = validation;
}

void
sift_concurrent_validation_end(SiftConcurrentValidation *validation)
{
	restore_heapam(validation);
	list_free_deep(validation->builds);
	current = validation->outer;
	pfree(validation);
}

void
sift_concurrent_validation_remember(Relation index, Snapshot snapshot)
{
	if (current != NULL)
	{
		MemoryContext old = MemoryContextSwitchTo(PortalContext);
		Size		bytes = EstimateSnapshotSpace(snapshot);
		BuildSnapshot *build = palloc(offsetof(BuildSnapshot, data) + bytes);

		build->index = RelationGetRelid(index);
		build->bytes = bytes;
		SerializeSnapshot(snapshot, build->data);
		current->builds = lappend(current->builds, build);
		MemoryContextSwitchTo(old);
	}
}

static BuildSnapshot *
snapshot_of(Relation index)
{
	foreach_ptr(BuildSnapshot, build, current->builds)
		if (build->index == RelationGetRelid(index))
			return build;
	return NULL;
}

bool
sift_concurrent_validation_start(Relation heap, Relation index)
{
	if (current == NULL || heap->rd_tableam != GetHeapamTableAmRoutine() ||
		(!sift_am_oid_is_derived(index->rd_rel->relam) && snapshot_of(index) == NULL))
		return false;
#ifdef SIFT_TESTING
	current->blocks = sift_f2_validation_heap_blocks(heap);
	current->scans = heap->pgstat_info != NULL ? heap->pgstat_info->counts.numscans : 0;
#endif
	return true;
}

static void
validate_scan(Relation heap, Relation index, IndexInfo *info, Snapshot snapshot, ValidateIndexState *state)
{
	BuildSnapshot *build = snapshot_of(index);
	uint64		worker_blocks pg_attribute_unused() = 0;

	restore_heapam(current);
	if (build != NULL)
		worker_blocks = sift_f2_validate_concurrent(heap, index, info, snapshot, state, build->data, build->bytes);
#ifdef SIFT_TESTING
	elog(DEBUG1, "sift validation counters: blocks=" UINT64_FORMAT " leader_scans=" UINT64_FORMAT,
		 worker_blocks + sift_f2_validation_heap_blocks(heap) - current->blocks,
		 (heap->pgstat_info != NULL ? (uint64) heap->pgstat_info->counts.numscans : 0) - current->scans);
#endif
}

/*
 * Keep the server's waits, snapshots, transaction boundaries and index swap. Substitute the
 * heap callback only between its index bulk-delete call and the validation scan of that index.
 */
void
sift_concurrent_validation_arm(Relation heap, Relation index)
{
	const TableAmRoutine *heapam = GetHeapamTableAmRoutine();

	validation_am = *heapam;
	validation_am.index_validate_scan = validate_scan;
	current->heap = heap;
	current->heapam = heapam;
	heap->rd_tableam = &validation_am;
}
