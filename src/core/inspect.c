/*
 * core/inspect.c - see inspect.h.
 *
 * sift._may_inspect(table) is the rule of every view and inspector: a role that can read the table, that maintains it (owner or MAINTAIN: a DBA who may
 * VACUUM it may look at its indexes) or that is a member of pg_monitor. sift._require_owner and sift._require_select check the role that called the
 * function, outside any SECURITY DEFINER function (GetOuterUserId): the guard triggers of the catalogs that roles write through the sift functions use them.
 */
#include "postgres.h"

#include "access/genam.h"
#include "catalog/index.h"
#include "catalog/objectaddress.h"
#include "catalog/pg_authid_d.h"
#include "access/htup_details.h"
#include "catalog/pg_class.h"
#include "catalog/pg_index.h"
#include "commands/defrem.h"
#include "commands/trigger.h"
#include "access/relation.h"
#include "storage/lmgr.h"
#include "tcop/utility.h"
#include "catalog/namespace.h"
#include "fmgr.h"
#include "miscadmin.h"
#include "utils/acl.h"
#include "utils/lsyscache.h"
#include "utils/syscache.h"

#include "core/catname.h"
#include "core/inspect.h"

PG_FUNCTION_INFO_V1(sift_may_inspect_sql);
PG_FUNCTION_INFO_V1(sift_may_inspect_outer);
PG_FUNCTION_INFO_V1(sift_require_owner);
PG_FUNCTION_INFO_V1(sift_require_select);

/*
 * The SQL functions and views that look inside an index read its metapage, which an index of CREATE INDEX CONCURRENTLY or REINDEX CONCURRENTLY has not got until its
 * build ends (the file is empty, or written past shared buffers with the metapage last, and a standby replays the build from the same WAL): while it is not ready, or when the
 * build failed and left it so, the read is no corruption but a question the index cannot answer yet.
 */
void
sift_inspect_require_ready(Relation index)
{
	if (!index->rd_index->indisready)
		ereport(ERROR,
				(errcode(ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE),
				 errmsg("sift index \"%s\" is not ready to be read", RelationGetRelationName(index)),
				 errdetail("Its CREATE INDEX CONCURRENTLY or REINDEX CONCURRENTLY has not finished building it."),
				 errhint("Wait for the build to finish, or DROP INDEX the one a failed build left.")));
}

bool
sift_may_inspect_as(Oid user, Oid heap)
{
	bool		missing = false;

	if (has_privs_of_role(user, ROLE_PG_MONITOR))
		return true;
	return OidIsValid(heap) && pg_class_aclcheck_ext(heap, user, ACL_SELECT | ACL_MAINTAIN, &missing) == ACLCHECK_OK && !missing;
}

bool
sift_may_inspect(Oid heap)
{
	return sift_may_inspect_as(GetUserId(), heap);
}

/* The caller may read the statistics of the server of other roles: a member of pg_read_all_stats (what the pool sizes, the backends and the pacer of the maintenance say of the whole server) */
bool
sift_may_read_stats(void)
{
	return has_privs_of_role(GetUserId(), ROLE_PG_READ_ALL_STATS);
}

void
sift_require_stats_reader(const char *fn)
{
	if (!sift_may_read_stats())
		ereport(ERROR, (errcode(ERRCODE_INSUFFICIENT_PRIVILEGE), errmsg("permission denied for function %s", fn),
						errdetail("Only a role that is a member of pg_read_all_stats can call it.")));
}

/*
 * The caller holds one of the rights in any_of on the table (an index has the rights of its table). A function that changes a relation asks it before it takes the lock of the relation, and
 * again after it (the right may have gone while it waited), so that a role without the right neither waits for the lock of a table it may not touch nor holds it up.
 */
void
sift_require_acl(Oid relid, AclMode any_of)
{
	char		kind = get_rel_relkind(relid);
	Oid			table;

	if (kind == '\0')
		sift_rel_missing(relid);
	table = kind == RELKIND_INDEX ? IndexGetRelation(relid, true) : relid;
	if (!OidIsValid(table))
		sift_rel_missing(relid);
	if (pg_class_aclmask(table, GetUserId(), any_of, ACLMASK_ANY) == 0)
		aclcheck_error(ACLCHECK_NO_PRIV, get_relkind_objtype(kind), sift_rel_name(relid));
}

Relation
sift_open_target(Oid relid, LOCKMODE lock, AclMode any_of)
{
	Relation	rel;
	Oid			table;

	sift_require_acl(relid, any_of);
	table = get_rel_relkind(relid) == RELKIND_INDEX ? IndexGetRelation(relid, true) : InvalidOid;
	if (OidIsValid(table))
		LockRelationOid(table, lock);
	rel = try_relation_open(relid, lock);
	if (rel == NULL)
		sift_rel_missing(relid);
	sift_require_acl(relid, any_of);
	return rel;
}

Relation
sift_try_open_listed(Oid relid, LOCKMODE lock, bool *busy)
{
	Relation	rel;

	if (busy != NULL && (*busy = !ConditionalLockRelationOid(relid, lock)))
		return NULL;
	rel = try_relation_open(relid, busy != NULL ? NoLock : lock);
	if (rel == NULL && busy != NULL)
		UnlockRelationOid(relid, lock);
	if (rel != NULL && RELATION_IS_OTHER_TEMP(rel))
	{
		relation_close(rel, lock);
		return NULL;
	}
	return rel;
}

Relation
sift_try_index_open_nowait(Oid relid, LOCKMODE lock, bool *busy)
{
	Relation	rel;

	if (!ConditionalLockRelationOid(relid, lock))
	{
		if (busy != NULL)
			*busy = true;
		return NULL;
	}
	if (busy != NULL)
		*busy = false;
	rel = try_index_open(relid, NoLock);
	if (rel == NULL)
		UnlockRelationOid(relid, lock);
	return rel;
}

void
sift_require_writable(const char *fn)
{
	PreventCommandIfReadOnly(fn);
	PreventCommandDuringRecovery(fn);
}

bool
sift_may_inspect_rel(Oid rel)
{
	char		kind = get_rel_relkind(rel);

	return sift_may_inspect(kind == RELKIND_INDEX || kind == RELKIND_PARTITIONED_INDEX ? IndexGetRelation(rel, true) : rel);
}

void
sift_check_inspect(Oid relid)
{
	Oid			heap = sift_heap_of_rel(relid);
	char	   *name;
	char	   *table;

	if (sift_may_inspect(heap))
		return;
	name = sift_rel_name(relid);
	table = sift_rel_name(heap);
	ereport(ERROR,
			(errcode(ERRCODE_INSUFFICIENT_PRIVILEGE),
			 errmsg("permission denied for %s \"%s\"", heap == relid ? "table" : "index", name),
			 errdetail("Only a role that can read table \"%s\", maintain it, or is a member of pg_monitor can do this.", table)));
}

/* A partitioned index has no storage: what reads a metapage or a segment is given the index of one of its partitions */
void
sift_refuse_partitioned_index(bool partitioned, const char *name)
{
	if (partitioned)
		ereport(ERROR, (errcode(ERRCODE_WRONG_OBJECT_TYPE), errmsg("\"%s\" is a partitioned index, which holds no data", name),
						errhint("Use the index of one of its partitions.")));
}

/*
 * What an inspector was given, before it opens the relation: the access method must be want (NULL: any of the three), and an object of another sift access method is
 * named with the function that serves it. A relation that does not exist is left to the open.
 */
void
sift_inspect_expect(Oid relid, const char *want, const char *use)
{
	HeapTuple	tup = SearchSysCache1(RELOID, ObjectIdGetDatum(relid));
	Form_pg_class form;
	const char *am;
	char	   *name;
	bool		is_index,
				is_sift,
				partitioned;

	if (!HeapTupleIsValid(tup))
		return;
	form = (Form_pg_class) GETSTRUCT(tup);
	am = OidIsValid(form->relam) ? get_am_name(form->relam) : NULL;
	name = pstrdup(NameStr(form->relname));
	is_index = form->relkind == RELKIND_INDEX;
	partitioned = form->relkind == RELKIND_PARTITIONED_INDEX;
	ReleaseSysCache(tup);
	is_sift = am != NULL && strncmp(am, "sift", 4) == 0;
	if (is_sift && (want == NULL || strcmp(am, want) == 0))
	{
		sift_refuse_partitioned_index(partitioned, name);
		return;
	}
	if (!is_sift)
		ereport(ERROR, (errcode(ERRCODE_WRONG_OBJECT_TYPE), errmsg("\"%s\" is not a %s index", name, want ? want : "sift")));
	ereport(ERROR,
			(errcode(ERRCODE_WRONG_OBJECT_TYPE),
			 errmsg("\"%s\" is a %s %s", name, am, is_index ? "index" : "table"),
			 use ? errhint("Use sift.%s.", use) : 0));
}

/* sift._may_inspect(table regclass): NULL (no such table) is false, but for a member of pg_monitor, who sees the rows that name a dropped table */
Datum
sift_may_inspect_sql(PG_FUNCTION_ARGS)
{
	PG_RETURN_BOOL(sift_may_inspect(PG_ARGISNULL(0) ? InvalidOid : PG_GETARG_OID(0)));
}

/* sift._may_inspect_outer(table regclass): sift._may_inspect for the role that called the outermost function, which a SECURITY DEFINER function does not change */
Datum
sift_may_inspect_outer(PG_FUNCTION_ARGS)
{
	PG_RETURN_BOOL(sift_may_inspect_as(GetOuterUserId(), PG_ARGISNULL(0) ? InvalidOid : PG_GETARG_OID(0)));
}

/* sift._require_owner(table regclass): the role that called the function owns the table (or is a superuser; NULL, a table that is gone: only a superuser) */
Datum
sift_require_owner(PG_FUNCTION_ARGS)
{
	Oid			user = GetOuterUserId();
	Oid			relid = PG_ARGISNULL(0) ? InvalidOid : PG_GETARG_OID(0);

	if (!OidIsValid(relid))
	{
		if (!superuser_arg(user))
			ereport(ERROR, (errcode(ERRCODE_INSUFFICIENT_PRIVILEGE), errmsg("must be superuser to change the definition of a table that does not exist")));
	}
	else if (!object_ownercheck(RelationRelationId, sift_rel_must_exist(relid), user))
		aclcheck_error(ACLCHECK_NOT_OWNER, get_relkind_objtype(get_rel_relkind(relid)), get_rel_name(relid));
	PG_RETURN_VOID();
}

/* sift._require_select(rel regclass): the role that called the function may read the relation (a table or a view) */
Datum
sift_require_select(PG_FUNCTION_ARGS)
{
	Oid			relid = PG_ARGISNULL(0) ? InvalidOid : PG_GETARG_OID(0);

	if (!OidIsValid(relid))
		ereport(ERROR, (errcode(ERRCODE_UNDEFINED_TABLE), errmsg("the relation does not exist")));
	if (pg_class_aclcheck(sift_rel_must_exist(relid), GetOuterUserId(), ACL_SELECT) != ACLCHECK_OK)
		aclcheck_error(ACLCHECK_NO_PRIV, get_relkind_objtype(get_rel_relkind(relid)), get_rel_name(relid));
	PG_RETURN_VOID();
}

/*
 * The BEFORE ROW trigger function fn of a catalog of the extension (sift.table_paths, sift.table_option_values) is on that table: its rows name the tables it acts on, so a function that
 * runs on a table of another role would act on any table that role names.
 */
void
sift_check_catalog_trigger(FunctionCallInfo fcinfo, const char *fn, const char *catalog)
{
	TriggerData *td = (TriggerData *) fcinfo->context;

	if (!CALLED_AS_TRIGGER(fcinfo) || !TRIGGER_FIRED_BEFORE(td->tg_event) || !TRIGGER_FIRED_FOR_ROW(td->tg_event))
		ereport(ERROR, (errcode(ERRCODE_E_R_I_E_TRIGGER_PROTOCOL_VIOLATED), errmsg("%s is a BEFORE ROW trigger function", fn),
						errhint("It is attached to %s; it cannot be called from SQL.", catalog)));
	if (RelationGetNamespace(td->tg_relation) != get_namespace_oid("sift", false) || strcmp(RelationGetRelationName(td->tg_relation), strchr(catalog, '.') + 1) != 0)
		ereport(ERROR, (errcode(ERRCODE_E_R_I_E_TRIGGER_PROTOCOL_VIOLATED), errmsg("%s runs on %s only", fn, catalog)));
}
