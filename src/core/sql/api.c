/*
 * core/sql/api.c - see sql_api.h.
 */
#include "postgres.h"

#include "access/relation.h"
#include "catalog/index.h"
#include "commands/defrem.h"
#include "storage/lmgr.h"
#include "utils/builtins.h"
#include "utils/lsyscache.h"

#include "col/api/format.h"
#include "core/catalog.h"
#include "core/catname.h"
#include "core/damage.h"
#include "core/errctx.h"
#include "core/ops.h"
#include "core/inspect.h"
#include "core/sql/sql.h"
#include "core/sql/inspect_ops.h"

static const char *const am_names[] = {
	[SIFT_API_BM25] = "sift",
	[SIFT_API_COL] = "sift_col",
	[SIFT_API_TABLE] = "sift_table"
};

const char *
sift_api_am_name(SiftApiAm am)
{
	return am_names[am];
}

bool
sift_api_am_by_oid(Oid amoid, SiftApiAm *am)
{
	const char *name = OidIsValid(amoid) ? get_am_name(amoid) : NULL;

	for (int i = 0; name != NULL && i < (int) lengthof(am_names); i++)
		if (strcmp(name, am_names[i]) == 0)
		{
			*am = (SiftApiAm) i;
			return true;
		}
	return false;
}

bool
sift_api_am_of(Relation rel, SiftApiAm *am)
{
	return sift_api_am_by_oid(rel->rd_rel->relam, am);
}

/* An index is opened with its table locked first, in the order of DROP TABLE and TRUNCATE: a caller that holds the index and then asks for its table (sift.maintain) waits for them */
static SiftApiRel
api_open(Oid relid, LOCKMODE lock, bool allow_scope, bool *is_scope)
{
	SiftApiRel	r = {0};
	Oid			heapoid = IndexGetRelation(relid, true);

	if (is_scope != NULL)
		*is_scope = false;
	sift_inspect_expect(relid, NULL, NULL);
	if (!sift_may_inspect_rel(sift_rel_must_exist(relid)))
		sift_require_acl(relid, ACL_SELECT | ACL_MAINTAIN);
	if (OidIsValid(heapoid))
		LockRelationOid(heapoid, lock);
	r.rel = relation_open(relid, lock);
	if (!sift_api_am_of(r.rel, &r.am))
	{
		if (!allow_scope || r.rel->rd_rel->relam != sift_catalog()->scope_am)
			ereport(ERROR, (errcode(ERRCODE_WRONG_OBJECT_TYPE), errmsg("\"%s\" is not a sift index or sift_table", RelationGetRelationName(r.rel))));
		r.am = SIFT_API_COL;
		if (is_scope != NULL)
			*is_scope = true;
	}
	sift_check_inspect(RelationGetRelid(r.rel));
	if (r.rel->rd_rel->relkind == RELKIND_INDEX)
		sift_inspect_require_ready(r.rel);
	r.peek = sift_meta_peek_format(r.rel);
	if (r.peek.status == SIFT_FMT_OTHER)
		ereport(ERROR,
				(errcode(ERRCODE_FEATURE_NOT_SUPPORTED),
				 errmsg("\"%s\" is in format %u.%u, which this release does not read", RelationGetRelationName(r.rel), r.peek.major, r.peek.minor),
				 errhint("A newer release of pg_sift wrote it.")));
	if (r.peek.status == SIFT_FMT_BAD)
	{
		SiftErrCtx	ctx;

		sift_errctx_push_diagnostic(&ctx, relid);
		SIFT_DAMAGE_INDEX(r.rel, errmsg("\"%s\" has no metapage: block 0 is not one of pg_sift", RelationGetRelationName(r.rel)));
	}
	r.inspect = sift_meta_inspect_ops(r.peek, r.am == SIFT_API_TABLE);
	return r;
}

SiftApiRel
sift_api_open(Oid relid, LOCKMODE lock)
{
	return api_open(relid, lock, false, NULL);
}

SiftApiRel
sift_api_open_scope(Oid relid, LOCKMODE lock, bool *is_scope)
{
	return api_open(relid, lock, true, is_scope);
}

void
sift_api_close(SiftApiRel *r, LOCKMODE lock)
{
	relation_close(r->rel, lock);
	r->rel = NULL;
}

void
sift_api_check_desc(TupleDesc desc, const Oid *types, int nmin, int ncols)
{
	bool		same = desc->natts >= nmin && desc->natts <= ncols;

	for (int i = 0; same && i < desc->natts; i++)
		same = TupleDescAttr(desc, i)->atttypid == types[i];
	if (!same)
		ereport(ERROR, (errcode(ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE),
						errmsg("the SQL declaration of this pg_sift function does not match the library (a result row of %d columns, the library writes %d)", desc->natts, ncols),
						errhint("Run ALTER EXTENSION pg_sift UPDATE in this database.")));
}

static Datum
sift_api_numeric2(int64 hundredths)
{
	uint64		a = hundredths < 0 ? -(uint64) hundredths : (uint64) hundredths;

	return DirectFunctionCall3(numeric_in, CStringGetDatum(psprintf("%s" UINT64_FORMAT ".%02d", hundredths < 0 ? "-" : "", a / 100, (int) (a % 100))),
							   ObjectIdGetDatum(InvalidOid), Int32GetDatum(-1));
}

Datum
sift_api_percent(uint64 part, uint64 whole)
{
	return sift_api_numeric2((int64) (((__int128) part * 10000 + whole / 2) / whole));
}

Datum
sift_api_ratio(uint64 num, uint64 den)
{
	return sift_api_numeric2((int64) (((__int128) num * 100 + den / 2) / den));
}

const char *
sift_api_shrink_blocked_by(uint16 shrink_blocked)
{
	return shrink_blocked == SIFT_SHRINK_OPEN ? NULL : sift_shrink_block_name((SiftShrinkBlock) shrink_blocked);
}

/*
 * sift.index_format(rel): the metapage format of a sift index, a sift_col index or a sift_table, whichever format it is in; a relation with no block yet reports what a first write gives it.
 * long_words, for a sift (BM25) index only: it was built by a release that stores a word over 255 bytes as a prefix and a hash (an index of an earlier build says false, a REINDEX tells).
 * reads, for the other two: the column formats this build reads.
 */
Datum
sift_index_format(PG_FUNCTION_ARGS)
{
	SiftApiRel	r = sift_api_open(PG_GETARG_OID(0), AccessShareLock);
	bool		bm25 = r.am == SIFT_API_BM25;
	bool		empty = r.peek.status == SIFT_FMT_EMPTY;
	Datum		v[4] = {Int32GetDatum(empty ? sift_meta_resolve_major(r.rel) : r.peek.major),
						Int32GetDatum(empty ? sift_meta_resolve_minor(r.rel) : r.peek.minor)};
	bool		nulls[4] = {false, false, !bm25, bm25};

	if (bm25)
		v[2] = BoolGetDatum(r.inspect == NULL || r.inspect->long_words == NULL || r.inspect->long_words(r.rel));
	else
		v[3] = CStringGetTextDatum(psprintf("%d to %d", SIFT_COL_FORMAT_MIN_READ, SIFT_COL_FORMAT_MAX_READ));
	sift_api_close(&r, AccessShareLock);
	PG_RETURN_DATUM(sift_result_row(fcinfo, v, nulls));
}
