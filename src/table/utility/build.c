#include "postgres.h"

#include "access/genam.h"
#include "access/htup_details.h"
#include "access/table.h"
#include "access/xact.h"
#include "catalog/index.h"
#include "catalog/pg_index.h"
#include "catalog/pg_inherits.h"
#include "utils/lsyscache.h"
#include "utils/memutils.h"
#include "utils/rel.h"
#include "utils/syscache.h"

#include "core/catalog.h"
#include "core/derived.h"
#include "core/maint/sched.h"
#include "core/steps.h"
#include "table/utility/build.h"

static MemoryContext reindex_context;
static List *reindex_builds;
static bool defer_derived_active;
static MemoryContext defer_derived_ctx;
static List *defer_derived_indexes;

void
sift_tbl_wake_built_index(Oid oid)
{
	Oid         am = sift_relid_relam(oid);
	Oid         heapoid;
	Relation    heap;
	Relation    index;

	if (am != sift_catalog()->col_am && !sift_am_oid_is_derived(am))
		return;
	if (!sift_maint_here_available())
		return;
	if (get_rel_relkind(oid) == RELKIND_PARTITIONED_INDEX)
	{
		List       *children = find_all_inheritors(oid, NoLock, NULL);

		foreach_oid(child, children)
			if (get_rel_relkind(child) == RELKIND_INDEX)
				sift_tbl_wake_built_index(child);
		list_free(children);
		return;
	}
	heapoid = IndexGetRelation(oid, true);
	if (!OidIsValid(heapoid) || (heap = try_table_open(heapoid, AccessShareLock)) == NULL)
		return;
	index = try_index_open(oid, AccessShareLock);
	if (index != NULL)
	{
		if (am == sift_catalog()->col_am)
			sift_derived_request_for_base_part(index, SIFT_BASE_COMPRESSED | SIFT_BASE_REBUILT, 0);
		else if (index->rd_index->indisvalid && sift_derived_wants_restart(index))
			sift_derived_request(index);
		index_close(index, AccessShareLock);
	}
	table_close(heap, AccessShareLock);
}

/* Only the top-level REINDEX can run a concurrent build while its callback is registered. */
void
sift_tbl_track_reindex_build(Oid oid, bool concurrent)
{
	MemoryContext old;

	if (!concurrent || reindex_context == NULL)
		return;
	old = MemoryContextSwitchTo(reindex_context);
	reindex_builds = lappend_oid(reindex_builds, oid);
	MemoryContextSwitchTo(old);
}

static List *
reindex_ready_indexes(TransactionId xid)
{
	List	   *ready = NIL;
	ListCell   *cell;

	foreach(cell, reindex_builds)
	{
		Oid			oid = lfirst_oid(cell);
		HeapTuple	tuple = SearchSysCache1(INDEXRELID, ObjectIdGetDatum(oid));
		Form_pg_index idx;

		if (!HeapTupleIsValid(tuple))
			continue;
		idx = (Form_pg_index) GETSTRUCT(tuple);
		if (idx->indisvalid && idx->indisready && TransactionIdEquals(HeapTupleHeaderGetXmin(tuple->t_data), xid))
		{
			ready = lappend_oid(ready, oid);
			reindex_builds = foreach_delete_current(reindex_builds, cell);
		}
		ReleaseSysCache(tuple);
	}
	return ready;
}

/* Each concurrent swap publishes its replacements in its own transaction. */
static void
wake_reindexed(XactEvent event, void *arg)
{
	TransactionId xid = GetTopTransactionIdIfAny();
	List	   *ready;

	if (event != XACT_EVENT_PRE_COMMIT || reindex_builds == NIL || !TransactionIdIsValid(xid))
		return;
	ready = reindex_ready_indexes(xid);
	foreach_oid(oid, ready)
		sift_tbl_wake_built_index(oid);
	list_free(ready);
}

bool
sift_tbl_wake_reindex_begin(void)
{
	if (reindex_context != NULL || !sift_db_has_extension() || !sift_maint_here_available())
		return false;
	RegisterXactCallback(wake_reindexed, NULL);
	reindex_context = PortalContext;
	return true;
}

void
sift_tbl_wake_reindex_end(void)
{
	UnregisterXactCallback(wake_reindexed, NULL);
	list_free(reindex_builds);
	reindex_builds = NIL;
	reindex_context = NULL;
}

bool
sift_tbl_defer_derived_begin(void)
{
	if (defer_derived_active || !sift_db_has_extension())
		return false;
	defer_derived_active = true;
	defer_derived_ctx = CurrentMemoryContext;
	defer_derived_indexes = NIL;
	return true;
}

List *
sift_tbl_defer_derived_end(void)
{
	List	   *indexes = defer_derived_indexes;

	defer_derived_active = false;
	defer_derived_ctx = NULL;
	defer_derived_indexes = NIL;
	return indexes;
}

bool
sift_tbl_defer_derived_build(Oid oid)
{
	MemoryContext old;

	if (!defer_derived_active)
		return false;
	old = MemoryContextSwitchTo(defer_derived_ctx);
	defer_derived_indexes = list_append_unique_oid(defer_derived_indexes, oid);
	MemoryContextSwitchTo(old);
	return true;
}

void
sift_tbl_refresh_deferred_derived(List *indexes)
{
	SIFT_LINEAR_WALK(walk, list_length(indexes));

	if (indexes == NIL)
		return;
	CommandCounterIncrement();
	foreach_oid(oid, indexes)
	{
		Oid			heapoid = IndexGetRelation(oid, true);
		Relation	heap;
		Relation	index;

		SIFT_WALK_STEP(walk);
		if (!OidIsValid(heapoid) || (heap = try_table_open(heapoid, AccessShareLock)) == NULL)
			continue;
		index = try_index_open(oid, ShareUpdateExclusiveLock);
		if (index != NULL && index->rd_index->indisvalid && sift_am_oid_is_derived(index->rd_rel->relam))
			sift_derived_refresh_now(heap, index);
		if (index != NULL)
			index_close(index, ShareUpdateExclusiveLock);
		table_close(heap, AccessShareLock);
	}
	list_free(indexes);
}
