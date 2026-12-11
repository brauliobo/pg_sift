/*
 * col/am/lock.c - the lock a CREATE INDEX of a sift_col index takes first
 *
 * The event trigger reserves ShareRowExclusiveLock before PostgreSQL takes ShareLock for a build that may install triggers or journals.
 * Reserving the stronger lock first avoids upgrade deadlocks between builders. Plain Format 2 builds can share the heap lock.
 */
#include "postgres.h"

#include "access/genam.h"
#include "access/relation.h"
#include "access/table.h"
#include "commands/event_trigger.h"
#include "catalog/namespace.h"
#include "catalog/pg_am_d.h"
#include "catalog/pg_constraint.h"
#include "commands/defrem.h"
#include "commands/tablecmds.h"
#include "fmgr.h"
#include "lib/stringinfo.h"
#include "nodes/bitmapset.h"
#include "nodes/parsenodes.h"
#include "storage/lmgr.h"
#include "storage/lockdefs.h"
#include "storage/proc.h"
#include "storage/procarray.h"
#include "utils/fmgroids.h"
#include "utils/lsyscache.h"
#include "utils/syscache.h"

#include "col/am.h"
#include "col/am/conn_route.h"
#include "core/catalog.h"
#include "core/cmp.h"
#include "core/sift.h"

PG_FUNCTION_INFO_V1(sift_col_build_lock);

typedef struct ParentKey
{
	Oid			table;
	AttrNumber	att;
} ParentKey;

static int
parent_key_cmp(const ListCell *a, const ListCell *b)
{
	const ParentKey *x = lfirst(a),
			   *y = lfirst(b);

	return SIFT_CMP3(x->table, y->table);
}

static List *
add_parent_key(List *keys, Oid table, AttrNumber att)
{
	ParentKey  *key = palloc(sizeof(*key));

	*key = (ParentKey) {table, att};
	return lappend(keys, key);
}

/* Discover auto candidates from pg_constraint without locking the child table. The build still chooses and reports the connections. */
static List *
auto_parents(Oid child, List *index_params)
{
	List	   *keys = NIL;
	Bitmapset  *columns = NULL;
	Relation	catalog;
	ScanKeyData key;
	SysScanDesc scan;
	HeapTuple	tuple;

	foreach_node(IndexElem, elem, index_params)
	{
		AttrNumber	att = elem->name == NULL ? InvalidAttrNumber : get_attnum(child, elem->name);

		if (att > 0 && sift_conn_integer_type(get_atttype(child, att)))
			columns = bms_add_member(columns, att);
	}
	if (columns == NULL)
		return NIL;
	catalog = table_open(ConstraintRelationId, AccessShareLock);
	ScanKeyInit(&key, Anum_pg_constraint_conrelid, BTEqualStrategyNumber, F_OIDEQ, ObjectIdGetDatum(child));
	scan = systable_beginscan(catalog, ConstraintRelidTypidNameIndexId, true, NULL, 1, &key);
	while (HeapTupleIsValid(tuple = systable_getnext(scan)))
	{
		Form_pg_constraint fk = (Form_pg_constraint) GETSTRUCT(tuple);
		int			n;
		AttrNumber	from[INDEX_MAX_KEYS],
					to[INDEX_MAX_KEYS];

		if (fk->contype != CONSTRAINT_FOREIGN || !fk->convalidated || fk->confrelid == child)
			continue;
		DeconstructFkConstraintRow(tuple, &n, from, to, NULL, NULL, NULL, NULL, NULL);
		if (n == 1 && bms_is_member(from[0], columns) && sift_conn_integer_type(get_atttype(fk->confrelid, to[0])))
			keys = add_parent_key(keys, fk->confrelid, to[0]);
	}
	systable_endscan(scan);
	table_close(catalog, AccessShareLock);
	bms_free(columns);
	return keys;
}

static List *
named_parents(Oid child, const char *text)
{
	List	   *keys = NIL;
	const char *err = NULL;
	SiftConnSpecs *specs = sift_conn_parse(text, &err);

	if (specs == NULL)
		return NIL;
	for (int i = 0; i < specs->n; i++)
	{
		const SiftConnSpec *spec = specs->c[i];
		Oid			parent = sift_conn_relation_oid(child, spec->parent_schema, spec->parent_table, NoLock, true);
		AttrNumber	att;

		if (!OidIsValid(parent) || parent == child)
			continue;
		att = get_attnum(parent, spec->parent_key);
		if (att != InvalidAttrNumber)
			keys = add_parent_key(keys, parent, att);
	}
	sift_conn_specs_free(specs);
	return keys;
}

/* Share or stronger conflicts with the child build lock. Waiting for it first can cycle. */
static bool
parent_held_strong(Oid relid)
{
	LOCKTAG		tag;
	int			count = 0;
	VirtualTransactionId *held;

	SET_LOCKTAG_RELATION(tag, MyDatabaseId, relid);
	held = GetLockConflicts(&tag, RowExclusiveLock, &count);
	pfree(held);
	return count > 0;
}

static void
lock_unavailable(Oid relid)
{
	ereport(ERROR, (errcode(ERRCODE_LOCK_NOT_AVAILABLE), errmsg("could not lock table \"%s\" to build the index", get_rel_name(relid)),
					errhint("Run the statement again.")));
}

static void
prelock_parent(const ParentKey *key, const SiftColFormatOps *ops)
{
	Relation	parent;
	Oid			pidx;

	if (CheckRelationOidLockedByMe(key->table, ShareLock, true) || parent_held_strong(key->table))
		return;
	/* GetLockConflicts sees granted locks only, so an ungranted AccessExclusive request still blocks AccessShare. */
	if (!ConditionalLockRelationOid(key->table, AccessShareLock))
		lock_unavailable(key->table);
	parent = try_relation_open(key->table, NoLock);
	if (parent == NULL)
	{
		UnlockRelationOid(key->table, AccessShareLock);
		return;
	}
	if (parent->rd_rel->relkind == RELKIND_RELATION && parent->rd_rel->relam == HEAP_TABLE_AM_OID &&
		OidIsValid(pidx = sift_conn_serving_index(parent, key->att, ops->major)))
	{
		Relation	index = index_open(pidx, AccessShareLock);
		bool		missing = !ops->journal->ready(parent, index);

		index_close(index, AccessShareLock);
		if (missing && !parent_held_strong(key->table) && !ConditionalLockRelation(parent, ShareLock) &&
			!parent_held_strong(key->table))
			LockRelation(parent, ShareLock);
	}
	relation_close(parent, AccessShareLock);
}

static IndexStmt *
ordinary_col_index(Node *parse)
{
	IndexStmt  *stmt;

	if (!IsA(parse, IndexStmt))
		return NULL;
	stmt = castNode(IndexStmt, parse);
	return !stmt->concurrent && stmt->accessMethod != NULL && strcmp(stmt->accessMethod, "sift_col") == 0 ? stmt : NULL;
}

static const char *
build_option(const IndexStmt *stmt, const char *name)
{
	const char *value = "";

	foreach_node(DefElem, opt, stmt->options)
		if (opt->defnamespace == NULL && strcmp(opt->defname, name) == 0 && opt->arg != NULL)
			value = defGetString(opt);
	return value;
}

static void
prepare_connect(IndexStmt *stmt)
{
	const SiftColFormatOps *ops;
	Oid			child;
	List	   *keys;
	const char *text;

	if (!sift_db_has_extension())
		return;
	text = build_option(stmt, "connect");
	if (text[0] == '\0' || strcmp(text, "off") == 0 || strcmp(text, "auto:") == 0)
		return;
	ops = sift_col_ops_for_build();
	if (ops->journal->ready == NULL)
		return;
	child = RangeVarGetRelidExtended(stmt->relation, NoLock, RVR_MISSING_OK, RangeVarCallbackOwnsRelation, NULL);
	/* RowExclusive or ShareUpdateExclusive on the child cycles with a blocking parent ShareLock, as Share or stronger does. */
	if (!OidIsValid(child) || get_rel_relam(child) != HEAP_TABLE_AM_OID || CheckRelationOidLockedByMe(child, RowExclusiveLock, true))
		return;
	keys = strcmp(text, "auto") == 0 ? auto_parents(child, stmt->indexParams) : named_parents(child, text);
	list_sort(keys, parent_key_cmp);
	/* A later parent would cycle with the build that locks this child first. */
	foreach_ptr(ParentKey, key, keys)
		if (key->table < child)
			prelock_parent(key, ops);
	list_free_deep(keys);
}

static bool
plain_build(const IndexStmt *stmt)
{
	const char *connect = build_option(stmt, "connect");
	const char *scope = build_option(stmt, "scope");

	/* A replacement can inherit the origin's Format 1 connection routing. */
	return !OidIsValid(sift_col_repack_index_oid(stmt->idxname)) && sift_col_ops_for_build()->tracks_addresses &&
		strcmp(build_option(stmt, "track_changes"), "off") == 0 &&
		(connect[0] == '\0' || strcmp(connect, "off") == 0 || strcmp(connect, "auto:") == 0) &&
		(scope[0] == '\0' || strcmp(scope, "off") == 0) && build_option(stmt, "list_lookup")[0] == '\0';
}

static bool
plain_heap(Oid oid)
{
	HeapTuple	tuple = SearchSysCache1(RELOID, ObjectIdGetDatum(oid));
	Form_pg_class rel;
	bool		plain;

	if (!HeapTupleIsValid(tuple))
		return false;
	rel = (Form_pg_class) GETSTRUCT(tuple);
	plain = rel->relkind == RELKIND_RELATION && rel->relam == HEAP_TABLE_AM_OID && !rel->relispartition;
	ReleaseSysCache(tuple);
	return plain;
}

/* A blocking upgrade queues behind a waiter of the RowExclusive or stronger lock already held. */
static Oid
lock_child(IndexStmt *stmt, Oid child, LOCKMODE mode)
{
	if (!OidIsValid(child) || !CheckRelationOidLockedByMe(child, RowExclusiveLock, true))
		return RangeVarGetRelidExtended(stmt->relation, mode, RVR_MISSING_OK, RangeVarCallbackOwnsRelation, NULL);
	if (!CheckRelationOidLockedByMe(child, mode, true) && !ConditionalLockRelationOid(child, mode))
		lock_unavailable(child);
	return child;
}

static void
lock_build_heap(IndexStmt *stmt)
{
	Oid			child = RangeVarGetRelidExtended(stmt->relation, NoLock, RVR_MISSING_OK, RangeVarCallbackOwnsRelation, NULL);

	if (plain_build(stmt) && plain_heap(child))
	{
		if (CheckRelationOidLockedByMe(child, ShareLock, true))
			return;
		child = lock_child(stmt, child, ShareLock);
		/* A concurrent ATTACH or name change can change the target while we wait for ShareLock. */
		if (!OidIsValid(child) || plain_heap(child))
			return;
		UnlockRelationOid(child, ShareLock);
	}
	(void) lock_child(stmt, child, ShareRowExclusiveLock);
}

void
sift_col_prepare_connect(Node *parse)
{
	IndexStmt  *stmt = ordinary_col_index(parse);

	if (stmt != NULL)
		prepare_connect(stmt);
}

/*
 * The transactions that hold a lock of the table that conflicts with mode are waited for before the build asks for mode: a request that waits for a long writer queues every writer that comes
 * after it, and a request after the wait waits only for those that began since. It is what PostgreSQL does between the transactions of CREATE INDEX CONCURRENTLY (WaitForLockers): nothing
 * is held and nothing queues while the old writers finish.
 */
void
sift_col_drain_writers(Oid relid, LOCKMODE mode)
{
	LOCKTAG		tag;
	int			count = 0;
	VirtualTransactionId *conflicts;

	SET_LOCKTAG_RELATION(tag, MyDatabaseId, relid);
	conflicts = GetLockConflicts(&tag, mode, &count);
	if (count > 0)
	{
		StringInfoData buf;
		int			shown = 0;

		initStringInfo(&buf);
		for (int i = 0; i < count && shown < 8; i++)
		{
			PGPROC	   *proc = conflicts[i].procNumber != INVALID_PROC_NUMBER ? ProcNumberGetProc(conflicts[i].procNumber) : NULL;
			int			pid = proc != NULL ? proc->pid : 0;

			if (shown > 0)
				appendStringInfoString(&buf, ", ");
			appendStringInfo(&buf, "PID %d (vxid %d/%u)", pid, conflicts[i].procNumber, conflicts[i].localTransactionId);
			shown++;
		}
		if (count > shown)
			appendStringInfo(&buf, ", and %d more", count - shown);
		ereport(LOG, (errmsg("waiting for %d active writer(s) on %s: %s", count, sift_rel_label(relid), buf.data)));
		pfree(buf.data);
	}
	pfree(conflicts);
	WaitForLockers(tag, mode, false);
}

Datum
sift_col_build_lock(PG_FUNCTION_ARGS)
{
	IndexStmt  *stmt;

	if (!CALLED_AS_EVENT_TRIGGER(fcinfo))
		ereport(ERROR, (errcode(ERRCODE_E_R_I_E_EVENT_TRIGGER_PROTOCOL_VIOLATED), errmsg("not fired by the event trigger manager")));
	stmt = ordinary_col_index(((EventTriggerData *) fcinfo->context)->parsetree);
	if (stmt != NULL)
	{
		/* A backend can load pg_sift for the first time through this trigger, after ProcessUtility entered. */
		prepare_connect(stmt);
		lock_build_heap(stmt);
	}
	PG_RETURN_NULL();
}
