#include "postgres.h"

#include "access/genam.h"
#include "access/table.h"
#include "access/xact.h"
#include "catalog/index.h"
#include "catalog/pg_index.h"
#include "catalog/pg_inherits.h"
#include "miscadmin.h"
#include "storage/sinval.h"
#include "utils/fmgroids.h"
#include "utils/lsyscache.h"
#include "utils/rel.h"
#include "utils/snapmgr.h"

#include "core/catalog.h"
#include "core/derived.h"
#include "core/maint/sched.h"
#include "table/utility/build.h"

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
			sift_derived_request_for_base(index);
		else if (index->rd_index->indisvalid && sift_derived_wants_restart(index))
			sift_derived_request(index);
		index_close(index, AccessShareLock);
	}
	table_close(heap, AccessShareLock);
}

static List *
reindex_ready_indexes(Relation indexes, Oid heapoid, TransactionId xid, List *ready)
{
	ScanKeyData key;
	SysScanDesc scan;
	HeapTuple   tuple;

	ScanKeyInit(&key, Anum_pg_index_indrelid, BTEqualStrategyNumber, F_OIDEQ, ObjectIdGetDatum(heapoid));
	scan = systable_beginscan(indexes, IndexIndrelidIndexId, true, SnapshotSelf, 1, &key);
	while (HeapTupleIsValid(tuple = systable_getnext(scan)))
	{
		Form_pg_index idx = (Form_pg_index) GETSTRUCT(tuple);

		if (idx->indisvalid && idx->indisready && TransactionIdEquals(HeapTupleHeaderGetXmin(tuple->t_data), xid))
			ready = lappend_oid(ready, idx->indexrelid);
	}
	systable_endscan(scan);
	return ready;
}

/* Each concurrent swap invalidates its heap and publishes a valid replacement in its own transaction. */
static void
wake_reindexed(XactEvent event, void *arg)
{
	TransactionId xid = GetTopTransactionIdIfAny();
	SharedInvalidationMessage *msgs;
	bool        init_file;
	int         nmsgs;
	List       *heaps = NIL;
	List       *ready = NIL;

	if (event != XACT_EVENT_PRE_COMMIT || !TransactionIdIsValid(xid))
		return;
	nmsgs = xactGetCommittedInvalidationMessages(&msgs, &init_file);
	for (int i = 0; i < nmsgs; i++)
		if (msgs[i].id == SHAREDINVALRELCACHE_ID && msgs[i].rc.dbId == MyDatabaseId && OidIsValid(msgs[i].rc.relId))
			heaps = list_append_unique_oid(heaps, msgs[i].rc.relId);
	if (msgs != NULL)
		pfree(msgs);
	if (heaps != NIL)
	{
		Relation indexes = table_open(IndexRelationId, AccessShareLock);

		foreach_oid(heapoid, heaps)
			ready = reindex_ready_indexes(indexes, heapoid, xid, ready);
		table_close(indexes, AccessShareLock);
		list_free(heaps);
	}
	foreach_oid(oid, ready)
		sift_tbl_wake_built_index(oid);
	list_free(ready);
}

bool
sift_tbl_wake_reindex_begin(void)
{
	if (!sift_db_has_extension() || !sift_maint_here_available())
		return false;
	RegisterXactCallback(wake_reindexed, NULL);
	return true;
}

void
sift_tbl_wake_reindex_end(void)
{
	UnregisterXactCallback(wake_reindexed, NULL);
}
