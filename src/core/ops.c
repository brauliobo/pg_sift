/*
 * core/ops.c - privilege check of the maintenance functions, LOG lines of maintenance, the checks after ALTER INDEX ... SET (options)
 * (see core/ops.h). Nothing here runs on the query or aminsert paths.
 */
#include "postgres.h"
#include "core/meta_peek.h"
#include "core/maint/maint.h"
#include "core/derived.h"
#include "core/maint/options.h"
#include "core/bounds.h"

#include "access/genam.h"
#include "access/relation.h"
#include "access/table.h"
#include "access/xact.h"
#include "access/xlog.h"
#include "catalog/dependency.h"
#include "catalog/index.h"
#include "catalog/objectaccess.h"
#include "catalog/pg_am_d.h"
#include "catalog/pg_class.h"
#include "catalog/pg_depend.h"
#include "catalog/pg_index.h"
#include "catalog/storage.h"
#include "commands/defrem.h"
#include "access/reloptions.h"
#include "miscadmin.h"
#include "storage/sinval.h"
#include "storage/standby.h"
#include "utils/acl.h"
#include "utils/array.h"
#include "utils/fmgroids.h"
#include "utils/guc.h"
#include "utils/lsyscache.h"
#include "utils/memutils.h"
#include "utils/snapmgr.h"
#include "utils/syscache.h"
#include "utils/timestamp.h"

#include "core/cachebudget.h"
#include "core/catalog.h"
#include "core/catname.h"
#include "core/depend.h"
#include "core/dispatch.h"
#include "core/sift.h"
#include "bm25/analyze/analyze.h"
#include "col/am.h"
#include "col/api/journal.h"
#include "col/pg.h"
#include "col/keystore/keystore.h"
#include "core/errctx.h"
#include "core/format_ux.h"
#include "core/maint/sched.h"
#include "core/ops.h"
#include "core/shm/manifest.h"
#include "core/f1/store/store.h"
#include "table/dispatch.h"

int			sift_log_min_duration = 1000;
int			sift_vacuum_parallel_workers = 0;

static object_access_hook_type prev_object_access_hook;

void
sift_check_maintain(Oid relid)
{
	Oid			heap = sift_heap_of_rel(relid);
	bool		missing = false;
	char	   *name;
	char	   *table;

	if (pg_class_aclcheck_ext(heap, GetUserId(), ACL_MAINTAIN, &missing) == ACLCHECK_OK)
		return;
	if (missing)
		sift_rel_missing(relid);
	name = sift_rel_name(relid);
	table = sift_rel_name(heap);
	ereport(ERROR,
			(errcode(ERRCODE_INSUFFICIENT_PRIVILEGE),
			 errmsg("permission denied for %s \"%s\"", heap == relid ? "table" : "index", name),
			 errdetail("Only the owner of table \"%s\" or a role with the MAINTAIN privilege on it can do this.", table)));
}

static long
elapsed_ms(TimestampTz start)
{
	long		secs;
	int			usecs;

	TimestampDifference(start, GetCurrentTimestamp(), &secs, &usecs);
	return secs * 1000 + usecs / 1000;
}

void
sift_log_maint(Relation index, const char *what, TimestampTz start, int64 docs, int64 bytes)
{
	int64		us = GetCurrentTimestamp() - start;
	char		took[SIFT_UX_QUANTITY],
				count[SIFT_UX_QUANTITY],
				size[SIFT_UX_QUANTITY];
	StringInfoData extra;

	if (sift_log_min_duration < 0 || us / 1000 < sift_log_min_duration)
		return;
	initStringInfo(&extra);
	if (docs >= 0)
		appendStringInfo(&extra, ", %s documents", sift_fmt_count(count, sizeof(count), docs));
	if (bytes >= 0)
		appendStringInfo(&extra, ", %s", sift_fmt_bytes(size, sizeof(size), bytes));
	ereport(LOG,
			(errmsg("sift: %s index \"%s\" in %s%s", what, RelationGetRelationName(index), sift_fmt_duration(took, sizeof(took), us), extra.data)));
}

#define WARN_SLOTS	8

bool
sift_warn_due(Relation index, SiftWarnKind kind)
{
	static struct
	{
		Oid			relid;
		TimestampTz at;
	}			seen[SIFT_WARN_KINDS][WARN_SLOTS];
	TimestampTz now = GetCurrentTimestamp();
	int			at = 0;

	for (int i = 0; i < WARN_SLOTS; i++)
	{
		if (seen[kind][i].relid == RelationGetRelid(index))
		{
			at = i;
			break;
		}
		if (seen[kind][i].at < seen[kind][at].at)
			at = i;
	}
	if (seen[kind][at].relid == RelationGetRelid(index) && now - seen[kind][at].at < USECS_PER_MINUTE)
		return false;
	seen[kind][at].relid = RelationGetRelid(index);
	seen[kind][at].at = now;
	return true;
}

void
sift_log_stall(Relation index, TimestampTz start)
{
	static TimestampTz last;
	long		ms = elapsed_ms(start);

	if (sift_log_min_duration < 0 || ms < sift_log_min_duration || GetCurrentTimestamp() - last < USECS_PER_MINUTE)
		return;
	last = GetCurrentTimestamp();
	ereport(LOG,
			(errmsg("sift: an insert waited %ld ms for room in the directory of index \"%s\"", ms, RelationGetRelationName(index)),
			 errhint("The maintenance worker is behind: it promotes and merges the segments, and a seal waits for it when the directory is nearly full.")));
}

static void
maint_errcontext(void *arg)
{
	char	   *name = sift_errctx_name((Oid) (uintptr_t) arg);

	errcontext("sift maintenance worker of index \"%s\"", name);
	pfree(name);
}

void
sift_maint_context(ErrorContextCallback *cb, Oid indexoid)
{
	cb->callback = maint_errcontext;
	cb->arg = (void *) (uintptr_t) indexoid;
	cb->previous = error_context_stack;
	error_context_stack = cb;
}

/*
 * An index that holds documents analyzed with other options than it now has is not left so: the ALTER INDEX fails, and the queries and inserts of its table go on. An index without a
 * directory (the invalid one a failed CREATE INDEX CONCURRENTLY leaves before its build wrote a block) holds none.
 */
static void
check_analyzer_options(Relation index)
{
	SiftAnalyzerConfig cfg;
	uint32		hash,
				flags;

	sift_analyzer_config_from_index(index, &cfg);
	if (sift_store_meta_peek(index, &hash, &flags) && hash != cfg.hash)
		sift_lane_alter_refuse(index, "analyzer options");
}

/* The reloptions of an index as the catalog holds them now (a copy), NULL when it has none */
static ArrayType *
index_reloptions_copy(HeapTuple tuple)
{
	bool		isnull;
	Datum		d = SysCacheGetAttr(RELOID, tuple, Anum_pg_class_reloptions, &isnull);

	return isnull ? NULL : DatumGetArrayTypePCopy(d);
}

static bool
has_index_am(Oid heapoid, Oid am)
{
	Relation	heap = relation_open(heapoid, NoLock);
	List	   *indexes = RelationGetIndexList(heap);
	bool		found = false;

	foreach_oid(ixid, indexes)
		if ((found = sift_relid_relam(ixid) == am))
			break;
	list_free(indexes);
	relation_close(heap, NoLock);
	return found;
}

static bool
has_col_dependents(Oid target)
{
	SiftDependScan scan;
	SiftDependEdge e;
	bool		found = false;

	sift_depend_scan_begin(&scan, RelationRelationId, target, true);
	while (!found && sift_depend_scan_next(&scan, &e))
		found = e.deptype == DEPENDENCY_NORMAL && e.rel_subid == 0 && sift_col_is_index_oid(e.rel);
	sift_depend_scan_end(&scan);
	return found;
}

static bool
btree_target_has_col_dependents(Oid heapoid, Oid indexoid)
{
	Relation	heap = relation_open(heapoid, NoLock);
	List	   *indexes = RelationGetIndexList(heap);
	bool		found = has_col_dependents(heapoid) || has_col_dependents(indexoid);

	/* The concurrent swap has already moved dependencies to the replacement index. */
	foreach_oid(oid, indexes)
		if (found || (sift_relid_relam(oid) == BTREE_AM_OID && (found = has_col_dependents(oid))))
			break;
	list_free(indexes);
	relation_close(heap, NoLock);
	return found;
}

static bool
index_needs_standby_fence(Oid heapoid, Oid indexoid, const SiftCatalog *cat)
{
	Oid			am = sift_relid_relam(indexoid);

	return am == cat->col_am || am == cat->am || sift_relid_relam(heapoid) == cat->tbl_am ||
		(am == BTREE_AM_OID && btree_target_has_col_dependents(heapoid, indexoid)) ||
		has_index_am(heapoid, cat->col_am) || has_index_am(heapoid, cat->am);
}

static bool
index_retired_in_xact(Relation indexes, Oid heapoid, TransactionId xid, const SiftCatalog *cat)
{
	ScanKeyData key;
	SysScanDesc scan;
	HeapTuple	tuple;
	bool		found = false;

	ScanKeyInit(&key, Anum_pg_index_indrelid, BTEqualStrategyNumber, F_OIDEQ, ObjectIdGetDatum(heapoid));
	scan = systable_beginscan(indexes, IndexIndrelidIndexId, true, SnapshotSelf, 1, &key);
	while (HeapTupleIsValid(tuple = systable_getnext(scan)))
	{
		Form_pg_index idx = (Form_pg_index) GETSTRUCT(tuple);

		if (!idx->indislive && TransactionIdEquals(HeapTupleHeaderGetXmin(tuple->t_data), xid) &&
			(found = index_needs_standby_fence(heapoid, idx->indexrelid, cat)))
			break;
	}
	systable_endscan(scan);
	return found;
}

/* Drain standby readers before the dead-index invalidation, one transaction before PostgreSQL logs the index deletion lock. */
static void
index_retirement_xact(XactEvent event, void *arg)
{
	TransactionId xid = GetTopTransactionIdIfAny();
	SharedInvalidationMessage *msgs;
	bool		init_file;
	int			nmsgs;
	List	   *heaps = NIL;
	Relation	indexes;
	const SiftCatalog *cat;

	if (event != XACT_EVENT_PRE_COMMIT || !TransactionIdIsValid(xid) || !XLogStandbyInfoActive() || !sift_db_has_extension())
		return;
	nmsgs = xactGetCommittedInvalidationMessages(&msgs, &init_file);
	for (int i = 0; i < nmsgs; i++)
		if (msgs[i].id == SHAREDINVALRELCACHE_ID && msgs[i].rc.dbId == MyDatabaseId && OidIsValid(msgs[i].rc.relId))
			heaps = list_append_unique_oid(heaps, msgs[i].rc.relId);
	if (heaps != NIL)
	{
		cat = sift_catalog();
		indexes = table_open(IndexRelationId, AccessShareLock);
		foreach_oid(heapoid, heaps)
			if (index_retired_in_xact(indexes, heapoid, xid, cat))
				LogAccessExclusiveLock(MyDatabaseId, heapoid);
		table_close(indexes, AccessShareLock);
		list_free(heaps);
	}
	if (msgs != NULL)
		pfree(msgs);
}

void
sift_index_retirement_begin(void)
{
	sift_xact_keep_for_statement(index_retirement_xact);
}

typedef struct XactFile
{
	RelFileLocator loc;
	SubTransactionId subid;
} XactFile;

static MemoryContext xact_files_cx;
static XactFile *xact_files;
static int	nxact_files;
static int	cap_xact_files;

/*
 * Remembers a newly created or rewritten relation file that entered shared memory in this (sub)transaction: smgrDoPendingDeletes(false) frees PG's list before XACT_EVENT_ABORT and
 * SUBXACT_EVENT_ABORT_SUB run, so the stack keeps those files until their (sub)transaction ends.
 */
void
sift_xact_track_file(const RelFileLocator *loc)
{
	RelFileLocator *pending;
	int			n;
	bool		found = false;
	SubTransactionId subid;

	if (!IsTransactionState() || sift_catalog_absent() || !sift_db_has_extension())
		return;
	n = smgrGetPendingDeletes(false, &pending);
	if (n == 0)
		return;
	for (int i = 0; i < n && !found; i++)
		found = RelFileLocatorEquals(pending[i], *loc);
	pfree(pending);
	if (!found)
		return;
	subid = GetCurrentSubTransactionId();
	for (int i = nxact_files - 1; i >= 0; i--)
		if (RelFileLocatorEquals(xact_files[i].loc, *loc) && xact_files[i].subid == subid)
			return;
	if (nxact_files == cap_xact_files)
	{
		int			next = cap_xact_files == 0 ? 16 : cap_xact_files * 2;

		if (xact_files_cx == NULL)
			xact_files_cx = sift_cache_create_context("sift cache xact files");
		xact_files = xact_files == NULL ?
			MemoryContextAlloc(xact_files_cx, next * sizeof(XactFile)) :
			repalloc(xact_files, next * sizeof(XactFile));
		cap_xact_files = next;
	}
	xact_files[nxact_files++] = (XactFile) {.loc = *loc,.subid = subid};
	sift_xact_touch();
}

/*
 * Every file the transaction deletes at its commit (DROP, TRUNCATE, REINDEX, VACUUM FULL, CLUSTER, a rewrite) or abort gives back its slot of the registry of the manifests (core/shm/manifest.h), with
 * the snapshot it holds: the relation keeps its exclusive lock to the end, so no reader publishes the old file again
 */
static void
forget_deleted_files(XactEvent event, void *arg pg_attribute_unused())
{
	RelFileLocator *files;
	int			n;

	if (event == XACT_EVENT_PRE_COMMIT || event == XACT_EVENT_PRE_PREPARE)
	{
		n = smgrGetPendingDeletes(true, &files);
		if (n == 0)
			return;
		if (sift_db_has_extension())
			for (int i = 0; i < n; i++)
				sift_shm_manifest_drop_rel(&files[i]);
		pfree(files);
		return;
	}
	if (event == XACT_EVENT_COMMIT || event == XACT_EVENT_PREPARE || event == XACT_EVENT_PARALLEL_COMMIT)
	{
		nxact_files = 0;
		return;
	}
	if (event != XACT_EVENT_ABORT && event != XACT_EVENT_PARALLEL_ABORT)
		return;
	n = smgrGetPendingDeletes(false, &files);
	if (n > 0)
	{
		for (int i = 0; i < n; i++)
			sift_shm_manifest_invalidate(&files[i]);
		pfree(files);
	}
	for (int i = 0; i < nxact_files; i++)
		sift_shm_manifest_invalidate(&xact_files[i].loc);
	nxact_files = 0;
}

static void
forget_subxact_files(SubXactEvent event, SubTransactionId mySubid, SubTransactionId parentSubid, void *arg pg_attribute_unused())
{
	int			keep = 0;

	if (event == SUBXACT_EVENT_COMMIT_SUB)
	{
		for (int i = 0; i < nxact_files; i++)
			if (xact_files[i].subid == mySubid)
				xact_files[i].subid = parentSubid;
		return;
	}
	if (event != SUBXACT_EVENT_ABORT_SUB)
		return;
	for (int i = 0; i < nxact_files; i++)
	{
		if (xact_files[i].subid == mySubid)
			sift_shm_manifest_invalidate(&xact_files[i].loc);
		else
			xact_files[keep++] = xact_files[i];
	}
	nxact_files = keep;
}

/* The queued maintenance of a dropped relation gives its slots back at once: a step would only find the relation gone */
static void
forget_queued_maintenance(Oid relid)
{
	SiftMaintShmem *m = sift_maint_table();

	if (m != NULL)
		sift_maint_rel_purge(m, MyDatabaseId, relid);
}

static void
alter_maintenance(Relation index, ArrayType *before, bool col)
{
	Oid			oid = RelationGetRelid(index);
	SiftMaintOptions *old = before ? (SiftMaintOptions *) index->rd_indam->amoptions(PointerGetDatum(before), false) : NULL;
	const bool	derived = sift_am_oid_is_derived(index->rd_rel->relam);
	const bool	async_refresh = !derived || sift_derived_options_async_refresh(index->rd_options);
	const bool	was_async_refresh = !derived || sift_derived_options_async_refresh(old);
	const bool	disabled = !sift_maint_options(index)->enabled ||
		(derived && (!sift_derived_allows_async_refresh(index) || (was_async_refresh && !async_refresh)));
	const bool	was_disabled = old != NULL && (!old->enabled || !was_async_refresh);

	if (disabled)
	{
		if (sift_maint_rel_vacuum_begin(oid, true))
			sift_maint_rel_vacuum_end(oid, true, true);
	}
	else if (was_disabled && sift_async_maintenance)
		sift_meta_restart_maintenance(index, col);
}

/*
 * After ALTER INDEX ... SET / RESET (options) of a sift or sift_col index: the new options must fit the index (a name that is not a leaf of it, a type the
 * option does not take), which fails the ALTER and not the queries, inserts and VACUUM that would read them next. An object access hook and not a
 * ProcessUtility hook: the first ALTER of a session that has not used sift loads this library while it runs, after the utility hook of the statement was
 * read, and PostgreSQL reads the object access hook when the catalog row is updated. That is before the command counter moves on: the old row is the one
 * in the cache until then, so the options are compared across the increment, and the check reads the new ones.
 */
static void
sift_object_access(ObjectAccessType access, Oid classId, Oid objectId, int subId, void *arg)
{
	sift_phase_visit(sift_resource_id(col_index_retire, object_access_visits, count));
	const SiftCatalog *cat;
	HeapTuple	tuple;
	Form_pg_class cls;
	ArrayType  *before = NULL;
	bool		ours,
				col,
				preagg,
				is_index,
				table,
				temp,
				stored;

	if (prev_object_access_hook)
		prev_object_access_hook(access, classId, objectId, subId, arg);
	if (access == OAT_POST_CREATE && classId == RelationRelationId && subId == 0 && sift_db_has_extension())
		sift_col_ric_record(objectId, sift_catalog()->col_am);
	if ((access != OAT_DROP && access != OAT_POST_ALTER) || classId != RelationRelationId || subId != 0 || !sift_db_has_extension())
		return;
	cat = sift_catalog();
	tuple = SearchSysCache1(RELOID, ObjectIdGetDatum(objectId));
	if (!HeapTupleIsValid(tuple))
		return;
	cls = (Form_pg_class) GETSTRUCT(tuple);
	table = cls->relkind == RELKIND_RELATION || cls->relkind == RELKIND_MATVIEW;
	temp = cls->relpersistence == RELPERSISTENCE_TEMP;
	is_index = cls->relkind == RELKIND_INDEX;
	col = is_index && cls->relam == cat->col_am;
	preagg = is_index && cls->relam == cat->preagg_am;
	ours = is_index && (col || cls->relam == cat->am || sift_am_oid_is_derived(cls->relam));
	stored = ours || (table && cls->relam == cat->tbl_am);
	if (ours && access == OAT_POST_ALTER)
		before = index_reloptions_copy(tuple);
	ReleaseSysCache(tuple);
	if (stored)
		sift_xact_touch();
	if (access == OAT_DROP)
	{
		if (col)
		{
			ObjectAccessDrop *drop = arg;
			Oid			heapoid = IndexGetRelation(objectId, false);

			sift_drop_stats.owners++;
			sift_col_track_dropping(objectId, heapoid, (drop->dropflags & PERFORM_DELETION_CONCURRENTLY) != 0);
		}
		if (stored)
			forget_queued_maintenance(objectId);
		if (table && stored)
			sift_tbl_dropping(objectId, temp);
		return;
	}
	if (table && has_index_am(objectId, cat->col_am))
		sift_keystore_follow_owner(objectId);
	if (!ours)
		return;
	CommandCounterIncrement();
	tuple = SearchSysCache1(RELOID, ObjectIdGetDatum(objectId));
	if (HeapTupleIsValid(tuple))
	{
		ArrayType  *after = index_reloptions_copy(tuple);
		bool		same = before == NULL || after == NULL ? before == after : VARSIZE(before) == VARSIZE(after) && memcmp(before, after, VARSIZE(before)) == 0;

		ReleaseSysCache(tuple);
		if (!same)
		{
			Relation	index = relation_open(objectId, NoLock);

			if (col)
				sift_col_alter_check(index, PointerGetDatum(before));
			else if (preagg)
				sift_list_lookup_reset(index, PointerGetDatum(before));
			else if (index->rd_rel->relam == cat->am)
				check_analyzer_options(index);
			alter_maintenance(index, before, col);
			relation_close(index, NoLock);
		}
	}
}

void
sift_ops_init(void)
{
	DefineCustomIntVariable("sift.log_min_duration",
							"Logs the promotions, merges and maintenance worker runs of an index that take at least this long (ms), -1 to log none.",
							NULL, &sift_log_min_duration, 1000, -1, INT_MAX,
							PGC_SUSET, GUC_UNIT_MS, NULL, NULL, NULL);
	prev_object_access_hook = object_access_hook;
	object_access_hook = sift_object_access;
	sift_xact_callback(index_retirement_xact, NULL);
	if (IsTransactionState())
		sift_index_retirement_begin();
	sift_xact_callback(forget_deleted_files, NULL);
	sift_subxact_callback(forget_subxact_files, NULL);
	sift_col_track_init();
	sift_keystore_init();
}
