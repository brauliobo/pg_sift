/*
 * col/am/sql_dispatch.c - the SQL functions that read or drive the file of an index (sift.col_space, sift.col_extents, sift.col_verify ...): each is answered by the table of
 * the format of its index (col/am/format_ops.h), so no format reads the blocks of another. An index of no sift_col format (a BM25 index, a sift_table) is the directory formats' to answer.
 */
#include "postgres.h"

#include "access/relation.h"
#include "catalog/pg_class.h"
#include "fmgr.h"
#include "storage/lmgr.h"
#include "utils/lsyscache.h"

#include "col/am.h"
#include "core/catalog.h"
#include "core/check.h"
#include "core/derived.h"
#include "core/errctx.h"
#include "core/inspect.h"
#include "core/meta_peek.h"
#include "core/ops.h"
#include "core/sql/api.h"
#include "core/sql/sql.h"
#include "table/dispatch.h"

PG_FUNCTION_INFO_V1(sift_col_tracking);
PG_FUNCTION_INFO_V1(sift_col_refresh);
PG_FUNCTION_INFO_V1(sift_col_clustering);

static uint16
table_major(Oid relid)
{
	Relation	rel = try_relation_open(relid, AccessShareLock);
	uint16		major = 0;

	if (rel == NULL)
		return 0;
	if (rel->rd_rel->relkind != RELKIND_INDEX && sift_tbl_is_table(rel))
		major = sift_meta_resolve_major(rel);
	relation_close(rel, AccessShareLock);
	return major;
}

static const SiftColFormatOps *
ops_of_index(Oid indexoid)
{
	uint16		major = sift_am_oid_is_derived(sift_relid_relam(indexoid)) ? SIFT_FORMAT2_MAJOR : sift_col_index_oid_format(indexoid);

	if (major == 0)
		major = table_major(indexoid);
	return sift_col_ops_of_major(major ? major : SIFT_FORMAT_MAJOR);
}

/* Checked from the catalog before block 0 is locked or read: what changes the index wants MAINTAIN, what reads it the right to inspect it */
static void
require_acl(Oid relid, SiftColSqlFn fn)
{
	SiftApiAm	am;

	if (get_rel_relkind(relid) == '\0' || !sift_api_am_by_oid(get_rel_relam(relid), &am))
		return;
	if (fn == SIFT_SQL_VERIFY || fn == SIFT_SQL_MAINTAIN || fn == SIFT_SQL_REFRESH)
		sift_check_maintain(relid);
	else
		sift_check_inspect(relid);
}

/* The format is read from block 0 in a diagnostic scope: a block 0 that is no metapage fails the call and takes no index out of service */
static Datum
dispatch(SiftColSqlFn fn, FunctionCallInfo fcinfo)
{
	Oid			relid = PG_GETARG_OID(0);
	SiftErrCtx	ctx;
	const SiftColFormatOps *ops;

	require_acl(relid, fn);
	if (fn == SIFT_SQL_SECTIONS && sift_am_oid_is_derived(sift_relid_relam(relid)))
		return sift_col_ops_of_major(SIFT_FORMAT2_MAJOR)->sql(fn, fcinfo);
	sift_errctx_push_diagnostic(&ctx, relid);
	ops = ops_of_index(relid);
	sift_errctx_pop(&ctx);
	return ops->sql(fn, fcinfo);
}

/*
 * Choices and worker history use the directory answer when there is no readable on-disk format; they report on the index, so damage they meet takes it out of service no more
 * than a check does. Worker history waits behind no REINDEX, as its workers' probes do not: an index locked away answers nothing here, so no format's probe meets it once released.
 */
static Relation
open_stored(Oid relid, SiftColSqlFn fn)
{
	Relation	rel;

	if (fn == SIFT_SQL_CHOICES)
		LockRelationOid(relid, AccessShareLock);
	else if (!ConditionalLockRelationOid(relid, AccessShareLock))
		return NULL;
	rel = try_relation_open(relid, NoLock);
	if (rel == NULL)
		UnlockRelationOid(relid, AccessShareLock);
	return rel;
}

static Datum
dispatch_stored(SiftColSqlFn fn, FunctionCallInfo fcinfo)
{
	Oid			relid = PG_GETARG_OID(0);
	Relation	rel;
	uint16		major = SIFT_FORMAT_MAJOR;
	SiftApiAm	am;
	SiftErrCtx	ctx;
	Datum		result;

	require_acl(relid, fn);
	rel = open_stored(relid, fn);
	if (rel == NULL && fn != SIFT_SQL_CHOICES)
	{
		sift_inspect_expect(relid, NULL, NULL);
		PG_RETURN_NULL();
	}
	sift_errctx_push_diagnostic(&ctx, relid);
	if (rel != NULL)
	{
		if (sift_api_am_of(rel, &am) && am != SIFT_API_BM25)
		{
			if (fn == SIFT_SQL_CHOICES && sift_api_am_is_derived(am))
				ereport(ERROR, (errcode(ERRCODE_WRONG_OBJECT_TYPE),
								errmsg("\"%s\" is a %s index", RelationGetRelationName(rel), sift_api_am_name(am))));
			if (RELKIND_HAS_STORAGE(rel->rd_rel->relkind))
			{
				SiftMetaPeek peek = sift_meta_peek_format(rel);

				if (peek.status == SIFT_FMT_KNOWN)
					major = peek.major;
			}
		}
		relation_close(rel, AccessShareLock);
	}
	result = sift_col_ops_of_major(major)->sql(fn, fcinfo);
	sift_errctx_pop(&ctx);
	return result;
}

typedef struct OpsOf
{
	Oid			indexoid;
	const SiftColFormatOps *ops;
} OpsOf;

static void
resolve_ops(void *arg)
{
	OpsOf	   *o = arg;

	o->ops = ops_of_index(o->indexoid);
}

/* The format is read from block 0 inside a step of the check: a block 0 that is not a metapage is the problem found, and this report of damage takes no index out of service */
void
sift_col_check(SiftCheck *ck, Oid indexoid, bool heapallindexed)
{
	SiftErrCtx	ctx;
	OpsOf		o = {.indexoid = indexoid};
	bool		resolved;

	sift_inspect_expect(indexoid, "sift_col", NULL);
	sift_check_maintain(indexoid);
	sift_errctx_push_diagnostic(&ctx, indexoid);
	resolved = sift_check_step(ck, SIFT_CHECK_WHOLE, resolve_ops, &o);
	sift_errctx_pop(&ctx);
	if (resolved)
		o.ops->check(ck, indexoid, heapallindexed);
}

#define SIFT_SQL_ENTRY(name, fn) \
	extern PGDLLEXPORT Datum name(PG_FUNCTION_ARGS); \
	Datum name(PG_FUNCTION_ARGS) \
	{ \
		return dispatch(fn, fcinfo); \
	}

PG_FUNCTION_INFO_V1(sift_index_choices);

Datum
sift_index_choices(PG_FUNCTION_ARGS)
{
	return dispatch_stored(SIFT_SQL_CHOICES, fcinfo);
}

SIFT_SQL_ENTRY(sift_col_sections, SIFT_SQL_SECTIONS)
Datum
sift_worker_state(PG_FUNCTION_ARGS)
{
	if (PG_ARGISNULL(0) || !OidIsValid(PG_GETARG_OID(0)))
		PG_RETURN_NULL();
	if (sift_am_oid_is_derived(sift_relid_relam(PG_GETARG_OID(0))))
		return dispatch_stored(SIFT_SQL_WORKER_STATE, fcinfo);
	return dispatch(SIFT_SQL_WORKER_STATE, fcinfo);
}
SIFT_SQL_ENTRY(sift_col_space, SIFT_SQL_SPACE)
SIFT_SQL_ENTRY(sift_col_extents, SIFT_SQL_EXTENTS)
SIFT_SQL_ENTRY(sift_col_shrink_history, SIFT_SQL_SHRINK_HISTORY)
SIFT_SQL_ENTRY(sift_col_index_info, SIFT_SQL_INDEX_INFO)
SIFT_SQL_ENTRY(sift_col_segments, SIFT_SQL_SEGMENTS)
SIFT_SQL_ENTRY(sift_col_leaves, SIFT_SQL_LEAVES)
SIFT_SQL_ENTRY(sift_col_verify, SIFT_SQL_VERIFY)
SIFT_SQL_ENTRY(sift_col_maintain, SIFT_SQL_MAINTAIN)
SIFT_SQL_ENTRY(sift_col_maintenance_due, SIFT_SQL_MAINTENANCE_DUE)
SIFT_SQL_ENTRY(sift_col_maintenance_status, SIFT_SQL_MAINTENANCE_STATUS)
SIFT_SQL_ENTRY(sift_col_tracking, SIFT_SQL_TRACKING)
SIFT_SQL_ENTRY(sift_col_clustering, SIFT_SQL_CLUSTERING)

Datum
sift_worker_history(PG_FUNCTION_ARGS)
{
	return dispatch_stored(SIFT_SQL_WORKER_HISTORY, fcinfo);
}

/* not STRICT: a NULL index gives NULL, as it did before the format chose the answer */
Datum
sift_col_refresh(PG_FUNCTION_ARGS)
{
	if (PG_ARGISNULL(0))
		PG_RETURN_NULL();
	return dispatch(SIFT_SQL_REFRESH, fcinfo);
}
