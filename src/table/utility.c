/*
 * table/utility.c - the statements on a sift_table that its format has to see around the server's own work (ALTER TABLE and SET SCHEMA): the hook finds the table of
 * the format and calls the callbacks it has (table/dispatch.h); a format without them (Format 1 follows through its event trigger) is left alone. A sift_table that becomes a partition
 * (ATTACH PARTITION, CREATE TABLE ... PARTITION OF) is checked against the publications of the table it joins, DISCARD ALL empties the caches of the extension, and the rows of an index
 * that REINDEX CONCURRENTLY builds again follow it to its new OID.
 */
#include "postgres.h"

#include "access/genam.h"
#include "access/relation.h"
#include "access/table.h"
#include "access/tableam.h"
#include "access/xact.h"
#include "catalog/index.h"
#include "catalog/pg_namespace.h"
#include "catalog/namespace.h"
#include "catalog/pg_am_d.h"
#include "catalog/pg_inherits.h"
#include "commands/defrem.h"
#include "commands/event_trigger.h"
#include "commands/tablecmds.h"
#include "executor/spi.h"
#include "miscadmin.h"
#include "nodes/parsenodes.h"
#include "storage/lmgr.h"
#include "tcop/pquery.h"
#include "tcop/utility.h"
#include "utils/acl.h"
#include "utils/lsyscache.h"
#include "utils/memutils.h"
#include "utils/rel.h"
#include "utils/syscache.h"
#include "utils/snapmgr.h"
#include "utils/portal.h"

#include "col/api/rel.h"
#include "core/cachebudget.h"
#include "core/catalog.h"
#include "core/catname.h"
#include "core/derived.h"
#include "core/ops.h"
#include "core/owner_sql.h"
#include "table/dispatch.h"
#include "table/wal.h"

static ProcessUtility_hook_type prev_utility;
static const DropStmt *prepared_drop;

PG_FUNCTION_INFO_V1(sift_derived_ddl);

/* A statement that copies tables into new heaps runs now: ALTER TABLE, VACUUM FULL, CLUSTER */
static bool rewriting = false;
static bool vacuum_full_rewrite = false;

bool
sift_tbl_vacuum_full(void)
{
	return vacuum_full_rewrite;
}

static bool
rewrites_tables(Node *parse)
{
#if PG_VERSION_NUM >= 190000
	return IsA(parse, AlterTableStmt) || IsA(parse, VacuumStmt) || IsA(parse, RepackStmt);
#else
	return IsA(parse, AlterTableStmt) || IsA(parse, VacuumStmt) || IsA(parse, ClusterStmt);
#endif
}

/* The new heap of a rewrite is named after the table it replaces (make_new_heap), in its schema: nothing else of the catalog ties the two while the rows are copied */
Oid
sift_tbl_rewrite_source(Relation rel)
{
	const char *name = RelationGetRelationName(rel);
	char		heap[NAMEDATALEN];
	Oid			relid;

	if (!rewriting || sscanf(name, "pg_temp_%u", &relid) != 1)
		return InvalidOid;
	snprintf(heap, sizeof(heap), "pg_temp_%u", relid);
	if (strcmp(name, heap) != 0 || get_rel_namespace(relid) != RelationGetNamespace(rel) || !sift_relid_is_sift_table(relid))
		return InvalidOid;
	return relid;
}

/* The table the statement names, NULL when it is not a statement on a table the format has to see */
static RangeVar *
statement_relation(Node *parse, LOCKMODE *lock)
{
	*lock = AccessExclusiveLock;
	if (IsA(parse, AlterTableStmt) && castNode(AlterTableStmt, parse)->objtype == OBJECT_TABLE)
	{
		*lock = AlterTableGetLockLevel(castNode(AlterTableStmt, parse)->cmds);
		return castNode(AlterTableStmt, parse)->relation;
	}
	if (IsA(parse, AlterObjectSchemaStmt) && castNode(AlterObjectSchemaStmt, parse)->objectType == OBJECT_TABLE)
		return castNode(AlterObjectSchemaStmt, parse)->relation;
	return NULL;
}

/* A subcommand the server runs on the tables that inherit from the one named too (tablecmds.c recurses with it), of those the format has to see */
static bool
cmd_recurses(const AlterTableCmd *cmd)
{
	return cmd->subtype == AT_AddColumn || cmd->subtype == AT_DropColumn || cmd->subtype == AT_AlterColumnType || cmd->subtype == AT_DropNotNull || cmd->subtype == AT_DropConstraint;
}

/* The statement as the server runs it on an inheritor (a partition, a child of INHERITS): its subcommands that recurse; NULL when none does */
static Node *
inherited_statement(Node *parse)
{
	AlterTableStmt *stmt;

	if (!IsA(parse, AlterTableStmt))
		return NULL;
	stmt = makeNode(AlterTableStmt);
	*stmt = *castNode(AlterTableStmt, parse);
	stmt->cmds = NIL;
	foreach_node(AlterTableCmd, cmd, castNode(AlterTableStmt, parse)->cmds)
		if (cmd_recurses(cmd))
			stmt->cmds = lappend(stmt->cmds, cmd);
	return stmt->cmds != NIL ? (Node *) stmt : NULL;
}

static bool
any_sift_table(List *relids)
{
	foreach_oid(relid, relids)
		if (sift_relid_is_sift_table(relid))
			return true;
	return false;
}

/* Of the locked tables, those of a format the hook serves */
static List *
ours_of(List *relids)
{
	List	   *ours = NIL;

	foreach_oid(relid, relids)
	{
		Relation	rel;

		if (!sift_relid_is_sift_table(relid))
			continue;
		rel = relation_open(relid, NoLock);
		if (sift_tbl_is_table(rel))
			ours = lappend_oid(ours, relid);
		relation_close(rel, NoLock);
	}
	return ours;
}

/* The table the statement names, locked once its owner is the role that runs it: a role without the right fails before it waits for the lock */
static Oid
lock_owned(RangeVar *rv, LOCKMODE lock)
{
	return RangeVarGetRelidExtended(rv, lock, RVR_MISSING_OK, RangeVarCallbackOwnsRelation, NULL);
}

/*
 * The sift_tables the statement changes, locked as the statement will lock them: the one it names and, unless it says ONLY, those that inherit from it. A table of another access method is not
 * locked before the server checks the right to the statement, but for one whose inheritors are sift_tables: the statement locks the inheritors after it, and they are locked in that order.
 */
static List *
statement_tables(Node *parse, LOCKMODE *lock, Oid *named)
{
	RangeVar   *rv = statement_relation(parse, lock);
	Oid			relid = *named = rv != NULL ? RangeVarGetRelid(rv, NoLock, true) : InvalidOid;

	if (!OidIsValid(relid))
		return NIL;
	if (rv->inh && inherited_statement(parse) != NULL && has_subclass(relid) && any_sift_table(find_all_inheritors(relid, NoLock, NULL)))
	{
		relid = *named = lock_owned(rv, *lock);
		return OidIsValid(relid) ? ours_of(find_all_inheritors(relid, *lock, NULL)) : NIL;
	}
	if (!sift_relid_is_sift_table(relid) || !OidIsValid(relid = *named = lock_owned(rv, *lock)))
		return NIL;
	return ours_of(list_make1_oid(relid));
}

/* A sift_table that is a partition of a published table is published, which the catalog says only once the statement has made it a partition */
static bool
has_brin_index(Relation rel)
{
	List	   *indexes = RelationGetIndexList(rel);
	bool		found = false;

	foreach_oid(idx, indexes)
	{
		if (get_rel_relam(idx) == BRIN_AM_OID)
		{
			found = true;
			break;
		}
	}
	list_free(indexes);
	return found;
}

static void
check_brin_guard(Node *parse)
{
	if ((!IsA(parse, IndexStmt) && !IsA(parse, AlterTableStmt)) || !sift_db_has_extension())
		return;
	if (IsA(parse, IndexStmt))
	{
		IndexStmt  *stmt = castNode(IndexStmt, parse);

		if (stmt->accessMethod != NULL && strcmp(stmt->accessMethod, "brin") == 0)
		{
			Oid			relid = RangeVarGetRelid(stmt->relation, NoLock, true);

			if (OidIsValid(relid) && (sift_relid_is_sift_table(relid) ||
									  (stmt->relation->inh && has_subclass(relid) && any_sift_table(find_all_inheritors(relid, NoLock, NULL)))))
			{
				relid = lock_owned(stmt->relation, ShareUpdateExclusiveLock);
				if (OidIsValid(relid))
					ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED),
									errmsg("BRIN indexes are not supported on sift_table \"%s\"", stmt->relation->relname),
									errhint("Use a B-tree index instead; sift_table keeps per-granule min/max zones.")));
			}
		}
	}
	else if (IsA(parse, AlterTableStmt) && castNode(AlterTableStmt, parse)->objtype == OBJECT_TABLE)
	{
		AlterTableStmt *stmt = castNode(AlterTableStmt, parse);

		foreach_ptr(AlterTableCmd, cmd, stmt->cmds)
		{
			if (cmd->subtype == AT_SetAccessMethod &&
				strcmp(cmd->name != NULL ? cmd->name : default_table_access_method, "sift_table") == 0)
			{
				Oid			relid = lock_owned(stmt->relation, AccessExclusiveLock);

				if (OidIsValid(relid))
				{
					Relation	rel = relation_open(relid, NoLock);
					bool		brin = has_brin_index(rel);

					relation_close(rel, NoLock);
					if (brin)
						ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED),
										errmsg("cannot set access method of table \"%s\" to sift_table while it has a BRIN index",
											   stmt->relation->relname),
										errhint("Drop the BRIN index first, or keep the table on heap.")));
				}
				break;
			}
		}
	}
}

static void
check_partition_publication(RangeVar *child)
{
	Oid			relid = RangeVarGetRelid(child, NoLock, true);
	Relation	rel;

	if (!OidIsValid(relid))
		return;
	rel = relation_open(relid, NoLock);
	if (sift_tbl_is_table(rel))
	{
		if (has_brin_index(rel))
		{
			char	   *name = pstrdup(RelationGetRelationName(rel));

			relation_close(rel, NoLock);
			ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED),
							errmsg("BRIN indexes are not supported on sift_table \"%s\"", name),
							errhint("Drop the BRIN index from the partitioned table or use a B-tree index.")));
		}
		sift_tbl_check_publication(rel);
	}
	relation_close(rel, NoLock);
}

static void
check_new_partitions(Node *parse)
{
	ListCell   *lc;

	if (IsA(parse, CreateStmt) && castNode(CreateStmt, parse)->partbound != NULL)
		check_partition_publication(castNode(CreateStmt, parse)->relation);
	else if (IsA(parse, AlterTableStmt))
		foreach(lc, castNode(AlterTableStmt, parse)->cmds)
		{
			AlterTableCmd *cmd = lfirst_node(AlterTableCmd, lc);

			if (cmd->subtype == AT_AttachPartition)
				check_partition_publication(castNode(PartitionCmd, cmd->def)->name);
		}
}

/* The participants VACUUM (PARALLEL n) asks the compaction of its indexes and tables for (par.h); the options of every other statement ask none */
static int
vacuum_parallel(Node *parse)
{
	if (IsA(parse, VacuumStmt))
		foreach_ptr(DefElem, opt, castNode(VacuumStmt, parse)->options)
			if (strcmp(opt->defname, "parallel") == 0)
				return defGetInt32(opt);
	return 0;
}

static bool
vacuum_full(Node *parse)
{
	if (IsA(parse, VacuumStmt))
		foreach_ptr(DefElem, opt, castNode(VacuumStmt, parse)->options)
			if (strcmp(opt->defname, "full") == 0)
				return defGetBoolean(opt);
	return false;
}

/* An index that a catalog of the extension names by OID (sift.tier_policies), as it was before REINDEX CONCURRENTLY built it again */
typedef struct Rebuilt
{
	Oid			relid;
	Oid			table;
	Oid			nsp;
	NameData	name;
} Rebuilt;

typedef struct RebuiltRead
{
	MemoryContext cx;
	List	   *out;
} RebuiltRead;

/* The two catalogs read with the policies: a database without the extension, or with the SQL of a version before them, has none */
static Oid
rebind_catalog(void)
{
	Oid			nsp = get_namespace_oid("sift", true);

	return OidIsValid(nsp) ? get_relname_relid("tier_policies", nsp) : InvalidOid;
}

static bool
reindex_concurrently(Node *parse)
{
	if (IsA(parse, ReindexStmt))
		foreach_ptr(DefElem, opt, castNode(ReindexStmt, parse)->params)
			if (strcmp(opt->defname, "concurrently") == 0)
				return defGetBoolean(opt);
	return false;
}

static void
read_rebuilt(void *arg)
{
	RebuiltRead *r = arg;
	MemoryContext old = MemoryContextSwitchTo(r->cx);

	for (uint64 i = 0; i < SPI_processed; i++)
	{
		bool		isnull;
		Oid			relid = DatumGetObjectId(SPI_getbinval(SPI_tuptable->vals[i], SPI_tuptable->tupdesc, 1, &isnull));
		HeapTuple	tp = SearchSysCache1(RELOID, ObjectIdGetDatum(relid));
		Oid			table = IndexGetRelation(relid, true);
		Rebuilt    *b;

		if (!HeapTupleIsValid(tp))
			continue;
		if (((Form_pg_class) GETSTRUCT(tp))->relkind == RELKIND_INDEX && OidIsValid(table))
		{
			b = palloc(sizeof(Rebuilt));
			*b = (Rebuilt) {relid, table, ((Form_pg_class) GETSTRUCT(tp))->relnamespace, ((Form_pg_class) GETSTRUCT(tp))->relname};
			r->out = lappend(r->out, b);
		}
		ReleaseSysCache(tp);
	}
	MemoryContextSwitchTo(old);
}

/*
 * The indexes the catalogs of the extension name, read before REINDEX CONCURRENTLY: it builds each index it rebuilds under a new OID, gives it the name of the old one and drops that one without
 * the event triggers of a DROP, so only the name and the table tie the two
 */
static List *
named_indexes(bool concurrent)
{
	Oid			catalog = concurrent ? rebind_catalog() : InvalidOid;
	RebuiltRead r = {CurrentMemoryContext, NIL};

	if (OidIsValid(catalog))
		sift_owner_sql(catalog, &(SiftOwnerSql) {.sql = "SELECT relid::pg_catalog.oid FROM sift.tier_policies",
					   .read_only = true,.expect = SPI_OK_SELECT,.rows = read_rebuilt,.out = &r});
	return r.out;
}

/* The index REINDEX CONCURRENTLY built in place of b: once b is gone, the index of its table that has its name */
static Oid
rebuilt_as(const Rebuilt *b)
{
	Oid			relid = SearchSysCacheExists1(RELOID, ObjectIdGetDatum(b->relid)) ? InvalidOid : get_relname_relid(NameStr(b->name), b->nsp);

	return OidIsValid(relid) && get_rel_relkind(relid) == RELKIND_INDEX && IndexGetRelation(relid, true) == b->table ? relid : InvalidOid;
}

static const char *const rebind_sql[] = {
	"UPDATE sift.tier_policies SET relid = $2 WHERE relid::pg_catalog.oid = $1",
};

/*
 * The rows of each rebuilt index name the new one: its policy keeps its scope, so the sweep of the new index finds the objects of the
 * old one (another relfilenumber) unnamed and deletes them as it deletes those of a REINDEX
 */
static void
rebind_rebuilt(List *named)
{
	foreach_ptr(Rebuilt, b, named)
	{
		Oid			to = rebuilt_as(b);
		Oid			types[] = {OIDOID, OIDOID};
		Datum		values[] = {ObjectIdGetDatum(b->relid), ObjectIdGetDatum(to)};

		if (OidIsValid(to))
			for (int i = 0; i < (int) lengthof(rebind_sql); i++)
				sift_owner_sql(rebind_catalog(), &(SiftOwnerSql) {.sql = rebind_sql[i],.nargs = 2,.types = types,.values = values,.expect = SPI_OK_UPDATE});
	}
}

/* The format of each table as the statement finds it: a table the statement takes off sift_table is still told to the callbacks of the format it left */
static List *
formats_of(List *relids)
{
	List	   *formats = NIL;

	foreach_oid(relid, relids)
	{
		Relation	rel = relation_open(relid, NoLock);

		formats = lappend(formats, unconstify(SiftTableFormatOps *, sift_tbl_ops(rel)));
		relation_close(rel, NoLock);
	}
	return formats;
}

/* Calls the callback of the format on each table, the statement as it runs on that table */
static void
each_table(List *relids, List *formats, Oid named, Node *parse, void (*call) (Relation rel, const SiftTableFormatOps *ops, Node *stmt))
{
	Node	   *inherited = relids != NIL ? inherited_statement(parse) : NULL;
	ListCell   *lr,
			   *lf;

	forboth(lr, relids, lf, formats)
	{
		Relation	rel = relation_open(lfirst_oid(lr), NoLock);

		call(rel, lfirst(lf), lfirst_oid(lr) == named ? parse : inherited);
		relation_close(rel, NoLock);
	}
}

static void
call_before(Relation rel, const SiftTableFormatOps *ops, Node *stmt)
{
	if (ops->ddl_before != NULL && IsA(stmt, AlterTableStmt))
		ops->ddl_before(rel, castNode(AlterTableStmt, stmt));
}

/* A table that is still a sift_table may have been rewritten into another format; one that left it has the format it was in */
static void
call_after(Relation rel, const SiftTableFormatOps *before, Node *stmt)
{
	const SiftTableFormatOps *ops = sift_tbl_is_table(rel) ? sift_tbl_ops(rel) : before;

	if (ops->ddl_after != NULL)
		ops->ddl_after(rel, stmt);
}

static void
check_lookup_types(Node *parse, Oid named, LOCKMODE lock)
{
	AlterTableStmt *stmt;
	List	   *columns = NIL;
	List	   *tables;

	if (!OidIsValid(named) || !IsA(parse, AlterTableStmt))
		return;
	stmt = castNode(AlterTableStmt, parse);
	foreach_node(AlterTableCmd, cmd, stmt->cmds)
		if (cmd->subtype == AT_AlterColumnType)
			columns = lappend(columns, cmd->name);
	if (columns == NIL || !OidIsValid(named = lock_owned(stmt->relation, lock)))
		return;
	tables = stmt->relation->inh ? find_all_inheritors(named, lock, NULL) : list_make1_oid(named);
	foreach_oid(heap, tables)
		foreach_ptr(char, col, columns)
			sift_list_lookup_check_type(heap, col);
	list_free(tables);
	list_free(columns);
}

static bool
owns_drop_index(Oid oid)
{
	return object_ownercheck(RelationRelationId, oid, GetUserId()) ||
		object_ownercheck(NamespaceRelationId, get_rel_namespace(oid), GetUserId());
}

typedef struct IndexHeapLock
{
	Oid         oid;
	LOCKMODE    lock;
} IndexHeapLock;

static void
lock_index_heap(const RangeVar *rv, Oid oid, Oid old_oid, void *arg)
{
	IndexHeapLock *heap = arg;
	Oid         next = OidIsValid(oid) ? IndexGetRelation(oid, true) : InvalidOid;

	if (next == heap->oid)
		return;
	if (OidIsValid(heap->oid))
		UnlockRelationOid(heap->oid, heap->lock);
	if (OidIsValid(next))
		LockRelationOid(next, heap->lock);
	heap->oid = next;
}

typedef struct DropIndexSession
{
	LockRelId   heap;
	LockRelId   index;
	List       *changed;
} DropIndexSession;

static void
prepare_drop_indexes(const DropStmt *stmt, DropIndexSession *session)
{
	List       *drop = NIL;
	List       *heaps = NIL;
	Oid         col_am = sift_catalog()->col_am;
	LOCKMODE    lock = stmt->concurrent ? ShareUpdateExclusiveLock : AccessExclusiveLock;

	if (stmt->removeType != OBJECT_INDEX ||
		(stmt->concurrent && (stmt->behavior != DROP_RESTRICT || list_length(stmt->objects) != 1)))
		return;
	foreach_ptr(List, names, stmt->objects)
	{
		RangeVar   *rv = makeRangeVarFromNameList(names);
		Oid         oid = RangeVarGetRelid(rv, NoLock, true);
		Oid         am = OidIsValid(oid) ? sift_relid_relam(oid) : InvalidOid;
		IndexHeapLock heap = {.lock = lock};

		if (OidIsValid(am) && (am == col_am || sift_am_oid_is_derived(am)) && owns_drop_index(oid) &&
			(!stmt->concurrent || get_rel_relkind(oid) == RELKIND_INDEX))
		{
			oid = RangeVarGetRelidExtended(rv, lock, RVR_MISSING_OK, lock_index_heap, &heap);
			if (OidIsValid(oid))
				drop = list_concat_unique_oid(drop, find_all_inheritors(oid, NoLock, NULL));
		}
	}
	foreach_oid(oid, drop)
	{
		Oid         heapoid;

		if (get_rel_relkind(oid) != RELKIND_INDEX || sift_relid_relam(oid) != col_am)
			continue;
		heapoid = IndexGetRelation(oid, true);
		if (OidIsValid(heapoid) && !list_member_oid(heaps, heapoid))
			heaps = lappend_oid(heaps, heapoid);
	}
	foreach_oid(oid, heaps)
	{
		Relation    heap = try_table_open(oid, lock);
		List       *changed;

		if (heap == NULL)
			continue;
		changed = sift_derived_drop_bases(heap, drop, stmt->concurrent && heap->rd_rel->relpersistence != RELPERSISTENCE_TEMP);
		if (changed != NIL)
		{
			MemoryContext old = MemoryContextSwitchTo(MessageContext);

			session->changed = copyObject(changed);
			MemoryContextSwitchTo(old);
			session->heap = heap->rd_lockInfo.lockRelId;
			session->index = (LockRelId) {.dbId = session->heap.dbId,.relId = linitial_oid(drop)};
		}
		table_close(heap, NoLock);
	}
	if (heaps != NIL)
		CommandCounterIncrement();
}

static void
alter_derived_tree(Oid oid, AlterTableStmt *stmt, List *cmds, bool rebind)
{
	Oid         heapoid = IndexGetRelation(oid, false);
	Relation    index;
	bool        partitioned;

	check_stack_depth();
	if (!object_ownercheck(RelationRelationId, oid, GetUserId()))
		aclcheck_error(ACLCHECK_NOT_OWNER, OBJECT_INDEX, sift_rel_name(oid));
	LockRelationOid(heapoid, ShareUpdateExclusiveLock);
	index = index_open(oid, ShareUpdateExclusiveLock);
	partitioned = index->rd_rel->relkind == RELKIND_PARTITIONED_INDEX;
	EventTriggerAlterTableStart((Node *) stmt);
	EventTriggerAlterTableRelid(oid);
	sift_derived_set_options(index, cmds);
	foreach_node(AlterTableCmd, cmd, cmds)
		EventTriggerCollectAlterTableSubcmd((Node *) cmd, InvalidObjectAddress);
	EventTriggerAlterTableEnd();
	if (partitioned)
	{
		List       *children = find_inheritance_children(oid, NoLock);

		foreach_oid(child, children)
			alter_derived_tree(child, stmt, cmds, rebind);
		list_free(children);
	}
	else
	{
		Relation    heap = table_open(sift_rel_must_exist(heapoid), NoLock);

		sift_derived_alter(heap, index, rebind);
		table_close(heap, NoLock);
	}
	if (rebind)
		sift_derived_localize_base(index);
	index_close(index, NoLock);
}

static void
alter_derived(AlterTableStmt *stmt, bool before)
{
	List       *options = NIL;
	List       *remaining = NIL;
	bool        rebind = false;
	bool        scope_definition = false;
	Oid         oid;
	Oid         heapoid;

	foreach_node(AlterTableCmd, cmd, stmt->cmds)
		if (cmd->subtype == AT_SetRelOptions || cmd->subtype == AT_ResetRelOptions)
		{
			options = lappend(options, cmd);
			foreach_node(DefElem, opt, (List *) cmd->def)
			{
				bool        base = strcmp(opt->defname, "base") == 0;

				rebind |= base;
				scope_definition |= !base && strcmp(opt->defname, "refresh") != 0 && strcmp(opt->defname, "populate") != 0;
			}
		}
		else
			remaining = lappend(remaining, cmd);
	if (options == NIL)
		return;
	oid = RangeVarGetRelid(stmt->relation, NoLock, true);
	if (!OidIsValid(oid) || !sift_am_oid_is_derived(sift_relid_relam(oid)))
		return;
	if (get_rel_relkind(oid) == RELKIND_PARTITIONED_INDEX)
	{
		IndexHeapLock heap = {.lock = ShareUpdateExclusiveLock};

		if (!before || !object_ownercheck(RelationRelationId, oid, GetUserId()))
			return;
		oid = RangeVarGetRelidExtended(stmt->relation, heap.lock, RVR_MISSING_OK, lock_index_heap, &heap);
		if (!OidIsValid(oid) || get_rel_relkind(oid) != RELKIND_PARTITIONED_INDEX || !sift_am_oid_is_derived(sift_relid_relam(oid)))
			return;
		if (scope_definition)
			ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED),
							errmsg("cannot change the definition of a partitioned derived index"),
							errhint("Create a new derived index with the desired definition.")));
		alter_derived_tree(oid, stmt, options, rebind);
		stmt->cmds = remaining;
		return;
	}
	heapoid = IndexGetRelation(oid, false);
	if (before)
	{
		if (object_ownercheck(RelationRelationId, oid, GetUserId()))
		{
			if (scope_definition && sift_relid_relam(oid) == sift_catalog()->scope_am)
				ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("cannot change the definition of a sift_scope index"),
								errhint("Create a new scope index with the desired definition.")));
			LockRelationOid(heapoid, ShareUpdateExclusiveLock);
		}
	}
	else
	{
		Relation    heap = table_open(heapoid, NoLock);
		Relation    index = index_open(oid, NoLock);

		sift_derived_alter(heap, index, rebind);
		if (rebind)
			sift_derived_localize_base(index);
		index_close(index, NoLock);
		table_close(heap, NoLock);
	}
}

static void
rename_derived_base(const RenameStmt *stmt, bool before)
{
	if (before)
	{
		Oid oid = RangeVarGetRelid(stmt->relation, NoLock, true);

		if (OidIsValid(oid) && sift_relid_relam(oid) == sift_catalog()->col_am && owns_drop_index(oid))
			LockRelationOid(IndexGetRelation(oid, false), ShareUpdateExclusiveLock);
	}
	else
	{
		List *indexes = NIL;
		MemoryContext cx = CurrentMemoryContext;
		int rc;

		SPI_connect();
		rc = SPI_execute("SELECT objid FROM pg_catalog.pg_event_trigger_ddl_commands()"
						 " WHERE classid = 'pg_catalog.pg_class'::pg_catalog.regclass AND command_tag = 'ALTER INDEX'", true, 0);
		SIFT_INVARIANT(rc == SPI_OK_SELECT, "collect renamed index addresses");
		for (uint64 i = 0; i < SPI_processed; i++)
		{
			bool isnull;
			Oid oid = DatumGetObjectId(SPI_getbinval(SPI_tuptable->vals[i], SPI_tuptable->tupdesc, 1, &isnull));

			if (!isnull && sift_relid_relam(oid) == sift_catalog()->col_am)
			{
				MemoryContext old = MemoryContextSwitchTo(cx);

				indexes = lappend_oid(indexes, oid);
				MemoryContextSwitchTo(old);
			}
		}
		SPI_finish();
		foreach_oid(oid, indexes)
		{
			Relation heap = table_open(sift_rel_must_exist(IndexGetRelation(oid, false)), NoLock);

			sift_derived_renamed_base(heap, oid);
			table_close(heap, NoLock);
		}
	}
}

Datum
sift_derived_ddl(PG_FUNCTION_ARGS)
{
	EventTriggerData *event;
	Node       *stmt;
	bool        before;

	if (!CALLED_AS_EVENT_TRIGGER(fcinfo))
		ereport(ERROR, (errcode(ERRCODE_E_R_I_E_EVENT_TRIGGER_PROTOCOL_VIOLATED), errmsg("not fired by the event trigger manager")));
	event = (EventTriggerData *) fcinfo->context;
	stmt = event->parsetree;
	before = strcmp(event->event, "ddl_command_start") == 0;
	if (IsA(stmt, DropStmt) && stmt != (const Node *) prepared_drop && !castNode(DropStmt, stmt)->concurrent)
		prepare_drop_indexes(castNode(DropStmt, stmt), NULL);
	else if (IsA(stmt, AlterTableStmt) && castNode(AlterTableStmt, stmt)->objtype == OBJECT_INDEX)
		alter_derived(castNode(AlterTableStmt, stmt), before);
	else if (IsA(stmt, RenameStmt) && castNode(RenameStmt, stmt)->renameType == OBJECT_INDEX)
		rename_derived_base(castNode(RenameStmt, stmt), before);
	if (!before)
		sift_derived_partition_ddl(stmt);
	PG_RETURN_NULL();
}

static void
wake_built_index(Oid oid)
{
	Oid         am = sift_relid_relam(oid);
	Relation    index;

	if (am != sift_catalog()->col_am && !sift_am_oid_is_derived(am))
		return;
	if (!sift_maint_here_available())
		return;
	index = try_index_open(oid, AccessShareLock);
	if (index == NULL)
		return;
	if (am == sift_catalog()->col_am)
		sift_derived_request_for_base(index);
	else if (index->rd_index->indisvalid && sift_derived_wants_restart(index))
		sift_derived_request(index);
	index_close(index, AccessShareLock);
}

static bool
is_maint_index_am(const char *am)
{
	return am != NULL && (strcmp(am, "sift_col") == 0 || strcmp(am, "sift_proj") == 0 ||
						  strcmp(am, "sift_preagg") == 0 || strcmp(am, "sift_scope") == 0);
}

static void
wake_concurrent_build(Node *parse, bool reindex)
{
	RangeVar   *rv;
	const char *idxname = NULL;
	Relation    heap;
	Oid         oid;
	Oid         target = InvalidOid;

	if (IsA(parse, IndexStmt))
	{
		const IndexStmt *stmt = castNode(IndexStmt, parse);

		if (!stmt->concurrent || !is_maint_index_am(stmt->accessMethod))
			return;
		rv = stmt->relation;
		idxname = stmt->idxname;
	}
	else if (reindex)
	{
		const ReindexStmt *stmt = castNode(ReindexStmt, parse);

		if (stmt->kind != REINDEX_OBJECT_INDEX && stmt->kind != REINDEX_OBJECT_TABLE)
			return;
		rv = stmt->relation;
		if (stmt->kind == REINDEX_OBJECT_INDEX)
		{
			target = RangeVarGetRelid(rv, NoLock, true);
			if (!OidIsValid(target))
				return;
		}
	}
	else
		return;
	oid = OidIsValid(target) ? IndexGetRelation(target, true) : RangeVarGetRelid(rv, NoLock, true);
	if (!OidIsValid(oid))
		return;
	heap = try_table_open(oid, AccessShareLock);
	if (heap == NULL)
		return;
	if (idxname != NULL)
		target = get_relname_relid(idxname, RelationGetNamespace(heap));
	if (OidIsValid(target))
		wake_built_index(target);
	else if (idxname == NULL)
		foreach_oid(indexoid, RelationGetIndexList(heap))
			wake_built_index(indexoid);
	table_close(heap, AccessShareLock);
}

static void
tbl_utility_next(PlannedStmt *pstmt, const char *query, bool readonly, ProcessUtilityContext context, ParamListInfo params, QueryEnvironment *env, DestReceiver *dest, QueryCompletion *qc)
{
	(prev_utility != NULL ? prev_utility : standard_ProcessUtility) (pstmt, query, readonly, context, params, env, dest, qc);
}

static void
tbl_utility_run(PlannedStmt *pstmt, const char *query, bool readonly, ProcessUtilityContext context, ParamListInfo params, QueryEnvironment *env, DestReceiver *dest, QueryCompletion *qc)
{
	Node	   *parse = pstmt->utilityStmt;
	LOCKMODE	lock;
	Oid			named;
	List	   *relids = statement_tables(parse, &lock, &named);
	int			workers = sift_vacuum_parallel_workers;
	bool		outer = rewriting;
	bool		outer_full = vacuum_full_rewrite;
	bool		reindex = reindex_concurrently(parse);
	DropStmt   *drop = IsA(parse, DropStmt) ? castNode(DropStmt, parse) : NULL;
	List	   *formats = formats_of(relids);
	List	   *rebuilt = named_indexes(reindex);
	const DropStmt *previous_drop = prepared_drop;

	if (reindex || (drop != NULL && drop->concurrent && drop->removeType == OBJECT_INDEX))
		sift_index_retirement_begin();
	check_brin_guard(parse);
	check_lookup_types(parse, named, lock);
	each_table(relids, formats, named, parse, call_before);
	if (drop != NULL && !drop->concurrent)
		prepare_drop_indexes(drop, NULL);
	PG_TRY();
	{
		sift_vacuum_parallel_workers = vacuum_parallel(parse);
		rewriting = rewriting || rewrites_tables(parse);
		prepared_drop = drop;
		vacuum_full_rewrite = vacuum_full_rewrite || vacuum_full(parse);
		tbl_utility_next(pstmt, query, readonly, context, params, env, dest, qc);
	}
	PG_FINALLY();
	{
		sift_vacuum_parallel_workers = workers;
		rewriting = outer;
		prepared_drop = previous_drop;
		vacuum_full_rewrite = outer_full;
	}
	PG_END_TRY();
	wake_concurrent_build(parse, reindex);
	check_new_partitions(parse);
	rebind_rebuilt(rebuilt);
	if (IsA(parse, DiscardStmt) && castNode(DiscardStmt, parse)->target == DISCARD_ALL)
		sift_cache_discard_all();
	each_table(relids, formats, named, parse, call_after);
}

static void
undo_drop_rebind(const DropIndexSession *session)
{
	Relation heap;
	Relation base;

	AbortCurrentTransaction();
	StartTransactionCommand();
	heap = try_table_open(session->heap.relId, ShareUpdateExclusiveLock);
	if (heap != NULL)
	{
		base = try_index_open(session->index.relId, ShareUpdateExclusiveLock);
		if (base != NULL)
		{
			sift_derived_restore_bases(heap, base, session->changed);
			index_close(base, NoLock);
		}
		table_close(heap, NoLock);
	}
	CommitTransactionCommand();
}

static void
tbl_utility_ddl(PlannedStmt *pstmt, const char *query, bool readonly, ProcessUtilityContext context, ParamListInfo params, QueryEnvironment *env, DestReceiver *dest, QueryCompletion *qc)
{
	Node	   *parse = pstmt->utilityStmt;
	DropIndexSession session = {0};
	volatile bool committed = false;
	volatile bool session_locked = true;

	if (IsA(parse, DropStmt) && castNode(DropStmt, parse)->concurrent && castNode(DropStmt, parse)->removeType == OBJECT_INDEX)
	{
		PreventInTransactionBlock(context == PROCESS_UTILITY_TOPLEVEL, "DROP INDEX CONCURRENTLY");
		prepare_drop_indexes(castNode(DropStmt, parse), &session);
	}
	if (!OidIsValid(session.heap.relId))
	{
		tbl_utility_run(pstmt, query, readonly, context, params, env, dest, qc);
		return;
	}

	/* PostgreSQL's concurrent drop requires a transaction with no assigned XID. Keep the same relation locks across the rebind commit. */
	LockRelationIdForSession(&session.heap, ShareUpdateExclusiveLock);
	LockRelationIdForSession(&session.index, ShareUpdateExclusiveLock);
	PG_TRY();
	{
		PG_TRY(drop);
		{
			PopActiveSnapshot();
			CommitTransactionCommand();
			committed = true;
			StartTransactionCommand();
			MemoryContextSwitchTo(PortalContext);
			EnsurePortalSnapshotExists();
			tbl_utility_run(pstmt, query, readonly, context, params, env, dest, qc);
		}
		PG_CATCH(drop);
		{
			if (committed)
			{
				ErrorData *error;

				MemoryContextSwitchTo(MessageContext);
				error = CopyErrorData();
				FlushErrorState();
				HOLD_INTERRUPTS();
				session_locked = false;
				undo_drop_rebind(&session);
				RESUME_INTERRUPTS();
				ReThrowError(error);
			}
			PG_RE_THROW();
		}
		PG_END_TRY(drop);
		foreach_ptr(List, binding, session.changed)
			wake_built_index(linitial_oid(binding));
	}
	PG_FINALLY();
	{
		list_free_deep(session.changed);
		if (session_locked)
		{
			UnlockRelationIdForSession(&session.index, ShareUpdateExclusiveLock);
			UnlockRelationIdForSession(&session.heap, ShareUpdateExclusiveLock);
		}
	}
	PG_END_TRY();
}


static void
tbl_utility(PlannedStmt *pstmt, const char *query, bool readonly, ProcessUtilityContext context, ParamListInfo params, QueryEnvironment *env, DestReceiver *dest, QueryCompletion *qc)
{
	switch (nodeTag(pstmt->utilityStmt))
	{
		case T_AlterObjectSchemaStmt:
		case T_AlterTableStmt:
		case T_CreateStmt:
		case T_DiscardStmt:
		case T_DropStmt:
		case T_IndexStmt:
		case T_ReindexStmt:
		case T_VacuumStmt:
#if PG_VERSION_NUM >= 190000
		case T_RepackStmt:
#else
		case T_ClusterStmt:
#endif
			break;
		default:
			if (sift_vacuum_parallel_workers == 0)
			{
				tbl_utility_next(pstmt, query, readonly, context, params, env, dest, qc);
				return;
			}
			break;
	}
	tbl_utility_ddl(pstmt, query, readonly, context, params, env, dest, qc);
}

void
sift_tbl_utility_init(void)
{
	prev_utility = ProcessUtility_hook;
	ProcessUtility_hook = tbl_utility;
}
