/*
 * col/keystore/rel.c - the relation of a scope key store: find, adopt, create, depend, drop, follow the owner of the table
 *
 * One relation <table>_<column>_sift_values for each (table, column) that a scope index of another table joins by, text, varchar or uuid. It depends on the
 * table (DEPENDENCY_AUTO: DROP TABLE takes it) and each index that uses it depends on it (DEPENDENCY_NORMAL: it cannot be dropped under them). It is found by
 * that dependency; a restored dump has the relation but not the dependency, so the first index that is built adopts the relation of the first
 * free name that holds the column. It is made in the transaction of the index build that needs it, under a lock of the table that ends with the
 * transaction, so that two builds make one. The transaction that drops the last index that used it drops it too (gone_xact, the way the
 * track_changes triggers of col/f1/track/drop.c go).
 */
#include "postgres.h"

#include "access/genam.h"
#include "access/htup_details.h"
#include "access/relation.h"
#include "access/skey.h"
#include "access/table.h"
#include "access/tableam.h"
#include "access/xact.h"
#include "catalog/dependency.h"
#include "catalog/heap.h"
#include "catalog/indexing.h"
#include "catalog/namespace.h"
#include "catalog/pg_am.h"
#include "catalog/pg_class.h"
#include "catalog/pg_depend.h"
#include "catalog/pg_type.h"
#include "commands/comment.h"
#include "commands/defrem.h"
#include "commands/matview.h"
#include "commands/tablecmds.h"
#include "commands/tablespace.h"
#include "common/int.h"
#include "miscadmin.h"
#include "parser/analyze.h"
#include "parser/parser.h"
#include "rewrite/rewriteDefine.h"
#include "storage/fd.h"
#include "storage/lmgr.h"
#include "utils/builtins.h"
#include "utils/fmgroids.h"
#include "utils/inval.h"
#include "utils/lsyscache.h"
#include "utils/memutils.h"
#include "utils/rel.h"
#include "utils/resowner.h"
#include "utils/snapmgr.h"
#include "utils/syscache.h"
#include "utils/wait_event.h"

#include "col/am.h"
#include "col/scope/scope.h"
#include "col/keystore/keystore.h"
#include "core/bounds.h"
#include "core/catalog.h"
#include "core/cmp.h"
#include "core/limits.h"
#include "core/depend.h"
#include "core/dispatch.h"
#include "core/inspect.h"
#include "core/maint/maint.h"
#include "core/meta_peek.h"
#include "core/restrict.h"
#include "core/f1/store/store.h"
#include "core/catname.h"
#include "core/test_phase.h"

#define KEYSTORE_LOCK_CLASS	0x5D1C

static const char *keystore_comment =
	"Scope key store of column \"%s\" of table \"%s\", managed by sift: the distinct keys that the scope indexes that join by it name by a code. "
	"It holds keys only, no row ids or row data. Do not modify, truncate, rewrite or drop it: "
	"it goes with the last index that uses it, or with the table.";

static Oid
keystore_am(void)
{
	return get_table_am_oid(SIFT_KEYSTORE_AM_NAME, false);
}

bool
sift_keystore_is_store(Oid relid)
{
	HeapTuple	tp = SearchSysCache1(RELOID, ObjectIdGetDatum(relid));
	bool		is = false;

	if (HeapTupleIsValid(tp))
	{
		Form_pg_class cls = (Form_pg_class) GETSTRUCT(tp);

		is = cls->relkind == RELKIND_MATVIEW && OidIsValid(cls->relam) && cls->relam == get_table_am_oid(SIFT_KEYSTORE_AM_NAME, true);
		ReleaseSysCache(tp);
	}
	return is;
}

/* Whether the relation is a store of the column (its only attribute has the column's name) */
static bool
store_of_column(Oid relid, const char *col)
{
	char	   *an;

	if (!sift_keystore_is_store(relid))
		return false;
	an = get_attname(relid, 1, true);
	return an != NULL && strcmp(an, col) == 0;
}

/* The stores that depend on the table: calls fn(store, arg) for each; stops when fn returns true */
typedef bool (*StoreVisit) (Oid store, void *arg);

static void
each_store(Oid heapoid, StoreVisit fn, void *arg)
{
	SiftDependScan scan;
	SiftDependEdge e;
	List	   *found = NIL;

	sift_depend_scan_begin(&scan, RelationRelationId, heapoid, true);
	while (sift_depend_scan_next(&scan, &e))
		if (e.deptype == DEPENDENCY_AUTO && e.rel_subid == 0 && e.subid == 0)
			found = lappend_oid(found, e.rel);
	sift_depend_scan_end(&scan);
	foreach_oid(oid, found)
		if (sift_keystore_is_store(oid) && fn(oid, arg))
			break;
}

typedef struct FindArg
{
	const char *col;
	Oid			found;
} FindArg;

static bool
find_visit(Oid store, void *arg)
{
	FindArg    *f = arg;

	if (!store_of_column(store, f->col))
		return false;
	f->found = store;
	return true;
}

static Oid
keystore_find_oid(Oid heapoid, AttrNumber attno)
{
	FindArg		f = {get_attname(heapoid, attno, false), InvalidOid};

	each_store(heapoid, find_visit, &f);
	return f.found;
}

Oid
sift_keystore_find(Relation heap, AttrNumber attno)
{
	return keystore_find_oid(RelationGetRelid(heap), attno);
}

static void
depend_on(Oid classid_obj, Oid obj, Oid ref, DependencyType type)
{
	ObjectAddress a,
				b;

	ObjectAddressSet(a, classid_obj, obj);
	ObjectAddressSet(b, RelationRelationId, ref);
	sift_depend(&a, &b, type);
}

/* The names a store of the column can have: the first is the plain one, then those that ChooseRelationName picks when it is taken */
static char *
store_name(Relation heap, const char *col, int pass)
{
	char	   *label = pass == 0 ? SIFT_KEYSTORE_LABEL : psprintf("%s%d", SIFT_KEYSTORE_LABEL, pass);

	return makeObjectName(RelationGetRelationName(heap), col, label);
}

static List *pending_layout;
static void init_store(Oid store);

/* The relation of the first name that holds the column: the store, when a restored dump has it without its dependency on the table */
static Oid
store_by_name(Relation heap, const char *col)
{
	for (int pass = 0;; pass++)
	{
		Oid			cand = get_relname_relid(store_name(heap, col, pass), RelationGetNamespace(heap));

		if (!OidIsValid(cand) || store_of_column(cand, col))
			return cand;
	}
}

static Oid
adopt_by_name(Relation heap, const char *col)
{
	Oid			cand = store_by_name(heap, col);

	if (OidIsValid(cand))
	{
		depend_on(RelationRelationId, cand, RelationGetRelid(heap), DEPENDENCY_AUTO);
		CommandCounterIncrement();
		init_store(cand);
	}
	return cand;
}

void
sift_keystore_finish_layout(Relation rel)
{
	if (RelationGetNumberOfBlocks(rel) == 0)
	{
		SiftWriteTarget *wt;

		sift_tbl_push_new_format(SIFT_FORMAT_MAJOR);
		PG_TRY();
		{
			wt = sift_wt_begin(rel, sift_maint_file_is_new(rel) ? SIFT_WRITE_BULK : SIFT_WRITE_LAYOUT);
			sift_store_init_meta_ex(wt, 0, 0, 0, SIFT_KEYSTORE_META_FLAG);
			sift_wt_finish(wt);
		}
		PG_FINALLY();
		{
			sift_tbl_pop_new_format();
		}
		PG_END_TRY();
	}
}

static void
init_store(Oid store)
{
	Relation	rel = table_open(store, AccessExclusiveLock);

	sift_keystore_finish_layout(rel);
	table_close(rel, NoLock);
}

/*
 * The store is a materialized view that is never populated: a publication (FOR ALL TABLES too) lists tables only, so an index built on a database
 * that publishes every table does not add a relation that subscribers lack, and pg_dump and pg_upgrade restore it empty (the view's query is a constant).
 */
static void
make_unpopulated_view(Oid store, const char *col)
{
	const char *sql = psprintf("SELECT NULL::text AS %s", quote_identifier(col));
	RawStmt    *raw = linitial_node(RawStmt, raw_parser(sql, RAW_PARSE_DEFAULT));
	Relation	rel = table_open(store, AccessExclusiveLock);

	DefineQueryRewrite(pstrdup("_RETURN"), store, NULL, CMD_SELECT, true, false, list_make1(parse_analyze_fixedparams(raw, sql, NULL, 0, NULL)));
	CommandCounterIncrement();
	SetMatViewPopulatedState(rel, false);
	table_close(rel, NoLock);
}

static Oid
create_store(Relation heap, Relation index, const char *col)
{
	char	   *name = ChooseRelationName(RelationGetRelationName(heap), col, SIFT_KEYSTORE_LABEL, RelationGetNamespace(heap), false);
	TupleDesc	td = CreateTemplateTupleDesc(1);
	Oid			store;

	TupleDescInitEntry(td, 1, col, TEXTOID, -1, 0);
	sift_tupdesc_finalize(td);
	sift_tbl_push_new_format(SIFT_FORMAT_MAJOR);
	PG_TRY();
	{
		store = sift_create_matview(name, RelationGetNamespace(heap), heap->rd_rel->relowner, keystore_am(), td, heap->rd_rel->relpersistence);
	}
	PG_FINALLY();
	{
		sift_tbl_pop_new_format();
	}
	PG_END_TRY();
	CommandCounterIncrement();
	make_unpopulated_view(store, col);
	depend_on(RelationRelationId, store, RelationGetRelid(heap), DEPENDENCY_AUTO);
	CreateComments(store, RelationRelationId, 0,
				   psprintf(keystore_comment, col, RelationGetRelationName(heap)));
	if (index->rd_rel->relam == sift_catalog()->scope_am)
	{
		MemoryContext old = MemoryContextSwitchTo(TopTransactionContext);

		pending_layout = lappend_oid(pending_layout, store);
		MemoryContextSwitchTo(old);
	}
	else
		init_store(store);
	return store;
}

static bool
index_depends_on(Oid index, Oid store)
{
	SiftDependScan scan;
	SiftDependEdge e;
	bool		found = false;

	sift_depend_scan_begin(&scan, RelationRelationId, index, false);
	while (!found && sift_depend_scan_next(&scan, &e))
		found = e.rel == store && e.deptype == DEPENDENCY_NORMAL;
	sift_depend_scan_end(&scan);
	return found;
}

static Oid
sift_keystore_ensure(Relation heap, Relation index, AttrNumber attno)
{
	const char *col = get_attname(RelationGetRelid(heap), attno, false);
	Oid			store;

	/* one creator at a time for the table, to the end of the transaction; what the one before made is then in the catalog */
	LockDatabaseObject(RelationRelationId, RelationGetRelid(heap), KEYSTORE_LOCK_CLASS, ExclusiveLock);
	AcceptInvalidationMessages();
	InvalidateCatalogSnapshot();
	store = sift_keystore_find(heap, attno);
	if (!OidIsValid(store))
		store = adopt_by_name(heap, col);
	if (!OidIsValid(store))
		store = create_store(heap, index, col);
	if (!index_depends_on(RelationGetRelid(index), store))
	{
		depend_on(RelationRelationId, RelationGetRelid(index), store, DEPENDENCY_NORMAL);
		CommandCounterIncrement();
	}
	return store;
}

typedef struct KeystoreNeed
{
	Relation	heap;
	AttrNumber	attno;
} KeystoreNeed;

List *
sift_keystore_need(List *needs, Relation heap, AttrNumber attno)
{
	KeystoreNeed *n = palloc(sizeof(KeystoreNeed));

	*n = (KeystoreNeed) {heap, attno};
	return lappend(needs, n);
}

static int
need_cmp(const ListCell *a, const ListCell *b)
{
	const KeystoreNeed *x = lfirst(a);
	const KeystoreNeed *y = lfirst(b);

	if (RelationGetRelid(x->heap) != RelationGetRelid(y->heap))
		return pg_cmp_u32(RelationGetRelid(x->heap), RelationGetRelid(y->heap));
	return pg_cmp_s16(x->attno, y->attno);
}

void
sift_keystore_ensure_all(List *needs, Relation index)
{
	const KeystoreNeed *prev = NULL;

	list_sort(needs, need_cmp);
	foreach_ptr(KeystoreNeed, n, needs)
	{
		if (prev != NULL && RelationGetRelid(prev->heap) == RelationGetRelid(n->heap) && prev->attno == n->attno)
			continue;
		(void) sift_keystore_ensure(n->heap, index, n->attno);
#ifdef SIFT_TESTING
		sift_test_phase_wait(SIFT_TEST_PHASE_COL_KEYSTORE_LOCK);
#endif
		prev = n;
	}
}

/* The table whose keys the store holds (the one it depends on) */
static Oid
store_table(Oid store)
{
	SiftDependScan scan;
	SiftDependEdge e;
	Oid			heap = InvalidOid;

	sift_depend_scan_begin(&scan, RelationRelationId, store, false);
	while (!OidIsValid(heap) && sift_depend_scan_next(&scan, &e))
		if (e.deptype == DEPENDENCY_AUTO)
			heap = e.rel;
	sift_depend_scan_end(&scan);
	return heap;
}

/* A store that no index depends on */
static bool
unused_visit(Oid store, void *arg)
{
	SiftDependScan scan;
	SiftDependEdge e;
	bool		used = false;

	sift_depend_scan_begin(&scan, RelationRelationId, store, true);
	while (!used && sift_depend_scan_next(&scan, &e))
		used = e.deptype == DEPENDENCY_NORMAL;
	sift_depend_scan_end(&scan);
	if (!used)
		*(List **) arg = lappend_oid(*(List **) arg, store);
	return false;
}

static void
sift_keystore_drop_unused(Relation heap)
{
	List	   *unused = NIL;

	LockDatabaseObject(RelationRelationId, RelationGetRelid(heap), KEYSTORE_LOCK_CLASS, ExclusiveLock);
	AcceptInvalidationMessages();
	InvalidateCatalogSnapshot();
	each_store(RelationGetRelid(heap), unused_visit, &unused);
	foreach_oid(store, unused)
	{
		ObjectAddress obj;

		ObjectAddressSet(obj, RelationRelationId, store);
		sift_drop_object(&obj);
	}
}

/* The high word groups heaps. The low word identifies drops undone by a savepoint, even for indexes created in it. */
typedef struct DropSet
{
	uint64		keys[SIFT_DROP_PAGE_EVENTS];
	int			n;
	int			width;
	File		file;
	uint64		written;
} DropSet;

static DropSet *drops;
static SubTransactionId first_drop;
SiftDropStats sift_drop_stats;

static File
drop_file(void)
{
	ResourceOwner saved = CurrentResourceOwner;
	File		file;

	PrepareTempTablespaces();
	CurrentResourceOwner = TopTransactionResourceOwner;
	file = OpenTemporaryFile(false);
	CurrentResourceOwner = saved;
	return file;
}

static void
write_page(DropSet *set)
{
	sift_phase_visit(sift_resource_id(col_index_retire, write_page_visits, count));
	Size		bytes = set->n * sizeof(uint64);

	if (FileWrite(set->file, set->keys, bytes, set->written * sizeof(uint64), WAIT_EVENT_BUFFILE_WRITE) != (ssize_t) bytes)
		ereport(ERROR, (errcode(ERRCODE_IO_ERROR), errmsg("could not write index drop events: %m")));
	sift_drop_stats.temp_written += bytes;
	set->written += set->n;
	set->n = 0;
}

static void
spill_page(DropSet *set)
{
	if (set->file < 0)
		set->file = drop_file();
	sift_sort_u64(set->keys, set->n);
	write_page(set);
	sift_drop_stats.runs++;
}

static void
add_drop(DropSet *set, Oid heap, TransactionId xid)
{
	if (set->n == set->width)
		spill_page(set);
	set->keys[set->n++] = ((uint64) heap << 32) | xid;
}

static int
read_page(File file, uint64 *keys, uint64 start, uint64 end, int width)
{
	sift_phase_visit(sift_resource_id(col_index_retire, read_page_visits, count));
	int			n = Min(end - start, (uint64) width);
	Size		bytes = n * sizeof(uint64);

	if (FileRead(file, keys, bytes, start * sizeof(uint64), WAIT_EVENT_BUFFILE_READ) != (ssize_t) bytes)
		ereport(ERROR, (errcode(ERRCODE_IO_ERROR), errmsg("could not read index drop events: %m")));
	sift_drop_stats.temp_read += bytes;
	return n;
}

typedef struct DropRun
{
	uint64	   *keys;
	uint64		pos;
	uint64		end;
	int			at;
	int			n;
} DropRun;

static bool
run_ready(DropRun *run, File src, int width)
{
	if (run->pos == run->end)
		return false;
	if (run->at == run->n)
	{
		run->at = 0;
		run->n = read_page(src, run->keys, run->pos, run->end, width);
	}
	return true;
}

static void
merge_pair(DropSet *set, File src, uint64 start, uint64 mid, uint64 end)
{
	sift_phase_visit(sift_resource_id(col_index_retire, merge_pair_visits, count));
	int			width = Max(1, set->width / 3);
	DropRun		left = {.keys = set->keys + width, .pos = start, .end = mid};
	DropRun		right = {.keys = set->keys + 2 * width, .pos = mid, .end = end};

	while (left.pos < mid || right.pos < end)
	{
		bool		have_left = run_ready(&left, src, width);
		bool		have_right = run_ready(&right, src, width);
		DropRun    *next = !have_right || (have_left && left.keys[left.at] <= right.keys[right.at]) ? &left : &right;

		if (set->n == width)
		{
			CHECK_FOR_INTERRUPTS();
			write_page(set);
		}
		set->keys[set->n++] = next->keys[next->at++];
		next->pos++;
	}
}

/* Fixed-width runs need no directory. Split the resident page between both readers and the output. */
static void
merge_drops(DropSet *set)
{
	sift_phase_visit(sift_resource_id(col_index_retire, merge_drops_visits, count));
	uint64		count = set->written;

	for (uint64 run = set->width; run < count; run *= 2)
	{
		File		src = set->file;

		set->file = drop_file();
		set->written = 0;
		for (uint64 base = 0; base < count; base += 2 * run)
			merge_pair(set, src, base, Min(base + run, count), Min(base + 2 * run, count));
		if (set->n)
			write_page(set);
		FileClose(src);
	}
}

static bool
clean_heaps(DropSet *set)
{
	sift_phase_visit(sift_resource_id(col_index_retire, clean_heaps_visits, count));
	Oid			last = InvalidOid;
	uint64		count = set->written + set->n;

	if (set->file < 0)
		sift_sort_u64(set->keys, set->n);
	else
	{
		spill_page(set);
		merge_drops(set);
	}
	for (uint64 pos = 0; pos < count; pos += set->width)
	{
		if (set->file >= 0)
			set->n = read_page(set->file, set->keys, pos, count, set->width);
		for (int i = 0; i < set->n; i++)
		{
			uint64		key = set->keys[i];
			Oid			heapoid = key >> 32;
			TransactionId xid = (TransactionId) key;
			Relation	heap;

			if (heapoid == last || (TransactionIdIsValid(xid) && !TransactionIdIsCurrentTransactionId(xid)))
				continue;
			last = heapoid;
			sift_drop_stats.unique_heaps++;
			heap = try_table_open(heapoid, AccessShareLock);
			if (heap != NULL)
			{
				sift_keystore_drop_unused(heap);
				sift_drop_stats.cleanups++;
				table_close(heap, NoLock);
			}
		}
	}
	if (set->file >= 0)
		FileClose(set->file);
	pfree(set);
	return OidIsValid(last);
}

static DropSet *
new_drops(MemoryContext context)
{
	sift_phase_visit(sift_resource_id(col_index_retire, new_drops_visits, count));
	SiftPhaseInputs in = sift_phase_inputs();
	DropSet    *set = MemoryContextAllocZero(context, sizeof(DropSet));

	sift_drop_stats.peak_bytes = Max(sift_drop_stats.peak_bytes, GetMemoryChunkSpace(set));
	set->width = sift_resource_bound(sift_resource_id(col_index_drop_cleanup, page_events, count), &in).value;
	set->file = -1;
	return set;
}

void
sift_keystore_note_drop(Oid heapoid)
{
	if (drops == NULL)
	{
		drops = new_drops(TopTransactionContext);
		first_drop = GetCurrentSubTransactionId();
	}
	add_drop(drops, heapoid, IsSubTransaction() ? GetCurrentTransactionId() : InvalidTransactionId);
	sift_drop_stats.queued++;
}

bool
sift_keystore_finish_drops(void)
{
	bool		deleted;

	if (drops == NULL)
		return false;
	PushActiveSnapshot(GetTransactionSnapshot());
	/* Removing an unused journal can itself report a column index drop. Finish collecting before sorting. */
	sift_scope_journal_drop_unused();
	deleted = clean_heaps(drops);
	drops = NULL;
	sift_drop_stats.queued = 0;
	PopActiveSnapshot();
	CommandCounterIncrement();
	return deleted;
}

PG_FUNCTION_INFO_V1(sift_col_value_store_drop_unused);

/*
 * sift._col_value_store_drop_unused(): the stores that no index uses, in every table of the database, are dropped. It is what the event trigger of the extension
 * runs after a DROP that took an index: a session that dropped the last index of a store without loading the library (DROP INDEX needs none) leaves nobody
 * to drop it (gone_xact is the library's)
 */
Datum
sift_col_value_store_drop_unused(PG_FUNCTION_ARGS)
{
	Oid			am = get_table_am_oid(SIFT_KEYSTORE_AM_NAME, true);
	Relation	drel;
	ScanKeyData key[2];
	SysScanDesc scan;
	HeapTuple	tup;
	DropSet    *heaps = NULL;

	sift_require_writable("sift._col_value_store_drop_unused()");
	sift_scope_journal_drop_unused();
	if (!OidIsValid(am))
		PG_RETURN_VOID();
	drel = table_open(DependRelationId, AccessShareLock);
	ScanKeyInit(&key[0], Anum_pg_depend_refclassid, BTEqualStrategyNumber, F_OIDEQ, ObjectIdGetDatum(AccessMethodRelationId));
	ScanKeyInit(&key[1], Anum_pg_depend_refobjid, BTEqualStrategyNumber, F_OIDEQ, ObjectIdGetDatum(am));
	scan = systable_beginscan(drel, DependReferenceIndexId, true, NULL, 2, key);
	while (HeapTupleIsValid(tup = systable_getnext(scan)))
	{
		Form_pg_depend d = (Form_pg_depend) GETSTRUCT(tup);
		Oid			heap = d->classid == RelationRelationId ? store_table(d->objid) : InvalidOid;

		if (OidIsValid(heap))
		{
			if (heaps == NULL)
				heaps = new_drops(CurrentMemoryContext);
			add_drop(heaps, heap, InvalidTransactionId);
		}
	}
	systable_endscan(scan);
	table_close(drel, AccessShareLock);
	if (heaps != NULL)
		clean_heaps(heaps);
	PG_RETURN_VOID();
}

static void
drop_subxact(SubXactEvent event, SubTransactionId sub, SubTransactionId parent, void *arg)
{
	if (drops == NULL || sub != first_drop)
		return;
	if (event == SUBXACT_EVENT_COMMIT_SUB)
		first_drop = parent;
	else if (event == SUBXACT_EVENT_ABORT_SUB)
	{
		if (drops->file >= 0)
			FileClose(drops->file);
		pfree(drops);
		drops = NULL;
		sift_drop_stats.queued = 0;
	}
}

static void
layout_xact(XactEvent event, void *arg)
{
	if (sift_xact_is_end(event))
	{
		drops = NULL;
		sift_drop_stats.queued = 0;
		pending_layout = NIL;
	}
	if (!sift_xact_is_pre_end(event) || RecoveryInProgress())
		return;
	foreach_oid(store, pending_layout)
		if (SearchSysCacheExists1(RELOID, ObjectIdGetDatum(store)))
			init_store(store);
}

void
sift_keystore_init(void)
{
	sift_xact_callback(layout_xact, NULL);
	sift_subxact_callback(drop_subxact, NULL);
}

/* The owner of the stores of the table is the table's (ALTER TABLE ... OWNER TO), as an index's is */
static bool
owner_visit(Oid store, void *arg)
{
	Oid			owner = *(Oid *) arg;
	HeapTuple	tp = SearchSysCache1(RELOID, ObjectIdGetDatum(store));
	bool		differs;

	if (!HeapTupleIsValid(tp))
		return false;
	differs = ((Form_pg_class) GETSTRUCT(tp))->relowner != owner;
	ReleaseSysCache(tp);
	if (differs)
		sift_change_owner(store, owner);
	return false;
}

void
sift_keystore_follow_owner(Oid heapoid)
{
	HeapTuple	tp = SearchSysCache1(RELOID, ObjectIdGetDatum(heapoid));
	Oid			owner;

	if (!HeapTupleIsValid(tp))
		return;
	owner = ((Form_pg_class) GETSTRUCT(tp))->relowner;
	ReleaseSysCache(tp);
	each_store(heapoid, owner_visit, &owner);
}

/*
 * The stores of a table take the name its name and schema give them (<table>_<column>_sift_values, in the schema of the table) when it is renamed or moved, as the stores of a table made now
 * have it: a restored dump has the relation of a store without its dependency on the table, and the first index that is built adopts the relation of that name (store_by_name).
 */
static bool
names_visit(Oid store, void *arg)
{
	Relation	heap = arg;
	Oid			nsp = RelationGetNamespace(heap),
				was = get_rel_namespace(store);
	const char *col = get_attname(store, 1, false);
	char	   *name = NULL;

	for (int pass = 0; name == NULL; pass++)
	{
		char	   *cand = store_name(heap, col, pass);

		if (was == nsp && strcmp(cand, sift_rel_name(store)) == 0)
			return false;
		if (!OidIsValid(get_relname_relid(cand, nsp)))
			name = cand;
	}
	if (strcmp(name, sift_rel_name(store)) != 0)
	{
		RenameRelationInternal(store, name, true, false);
		CommandCounterIncrement();
	}
	if (was != nsp)
	{
		Relation	rel = relation_open(store, AccessExclusiveLock);
		ObjectAddresses *moved = new_object_addresses();

		AlterTableNamespaceInternal(rel, was, nsp, moved);
		free_object_addresses(moved);
		relation_close(rel, NoLock);
	}
	CreateComments(store, RelationRelationId, 0, psprintf(keystore_comment, col, RelationGetRelationName(heap)));
	return false;
}

void
sift_keystore_follow_names(Oid heapoid)
{
	Relation	heap = try_table_open(heapoid, AccessShareLock);

	if (heap == NULL)
		return;
	each_store(heapoid, names_visit, heap);
	table_close(heap, AccessShareLock);
}
