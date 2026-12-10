#include "postgres.h"

#include "access/genam.h"
#include "access/table.h"
#include "catalog/index.h"
#include "catalog/namespace.h"
#include "utils/lsyscache.h"
#include "utils/rel.h"

#include "core/catalog.h"
#include "core/derived.h"
#include "core/maint/sched.h"
#include "table/utility/build.h"

void
sift_tbl_wake_built_index(Oid oid)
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

void
sift_tbl_wake_concurrent_build(Node *parse, bool reindex)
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
		sift_tbl_wake_built_index(target);
	else if (idxname == NULL)
		foreach_oid(indexoid, RelationGetIndexList(heap))
			sift_tbl_wake_built_index(indexoid);
	table_close(heap, AccessShareLock);
}
