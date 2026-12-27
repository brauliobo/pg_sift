#pragma GCC diagnostic ignored "-Wmissing-prototypes"
#include "table/f1/ffi.h"
#include "catalog/pg_class.h"
#include "col/ffi.h"
#include "commands/comment.h"
#include "commands/defrem.h"
#include "commands/matview.h"
#include "commands/tablecmds.h"
#include "core/ffi.h"
#include "core/span.h"
#include "parser/analyze.h"
#include "parser/parser.h"
#include "rewrite/rewriteDefine.h"
#include "utils/syscache.h"

#define KEYSTORE_LOCK_CLASS 0x5D1C
typedef struct KsNeed
{
	Relation heap;
	Oid relid;
	AttrNumber attno;
} KsNeed;
static Oid *
sift_cm_dep_scan(Oid cid, Oid oid, bool rev, uint8 deptype, bool zsub, bool zrsub, int *n_out)
{
	SiftDependScan sc;
	SiftDependEdge e;
	int n = 0, cap = 0;
	Oid *arr = NULL;
	sift_depend_scan_begin(&sc, cid, oid, rev);
	while (sift_depend_scan_next(&sc, &e))
		if ((deptype == 0 || e.deptype == deptype) && (!zsub || e.subid == 0) &&
		    (!zrsub || e.rel_subid == 0))
		{
			if (n == cap)
			{
				cap = Max(8, cap * 2);
				SIFT_REGROW(arr, cap * sizeof(Oid));
			}

			arr[n++] = e.rel;
		}

	sift_depend_scan_end(&sc);
	*n_out = n;
	return arr;
}

SiftStatus
sift_ks_scan_dependencies(Oid cid, Oid oid, bool rev, uint8 deptype, bool zsub, bool zrsub,
                          Oid **arr, int *n, SiftErrBuf *eb)
{
	CF_TRY(eb, *arr = sift_cm_dep_scan(cid, oid, rev, deptype, zsub, zrsub, n));
}

SiftStatus
sift_ks_drop_relation(Oid oid, SiftErrBuf *eb)
{
	SiftStatus status = SIFT_STATUS_OK;

	SIFT_HOST_TRY(eb, status)
	{
		ObjectAddress obj;
		ObjectAddressSet(obj, RelationRelationId, oid);
		sift_drop_object(&obj);
	}
	SIFT_HOST_CATCH();
	return status;
}

SiftStatus
sift_ks_depend(Oid oid, Oid parent, uint8 kind, SiftErrBuf *eb)
{
	SiftStatus status = SIFT_STATUS_OK;

	SIFT_HOST_TRY(eb, status)
	{
		ObjectAddress obj, ref;
		ObjectAddressSet(obj, RelationRelationId, oid);
		ObjectAddressSet(ref, RelationRelationId, parent);
		sift_depend(&obj, &ref, (DependencyType) kind);
	}
	SIFT_HOST_CATCH();
	return status;
}

SiftStatus
sift_ks_undepend(Oid oid, Oid parent, uint8 kind, SiftErrBuf *eb)
{
	CF_TRY(eb, sift_undepend(RelationRelationId, oid, (DependencyType) kind, RelationRelationId,
	                         parent));
}

SiftStatus
sift_ks_change_owner(Oid oid, Oid owner, SiftErrBuf *eb)
{
	CF_TRY(eb, sift_change_owner(oid, owner));
}

SiftStatus
sift_ks_lock_catalog(Oid oid, SiftErrBuf *eb)
{
	SiftStatus status = SIFT_STATUS_OK;

	SIFT_HOST_TRY(eb, status)
	{
		LockDatabaseObject(RelationRelationId, oid, KEYSTORE_LOCK_CLASS, ExclusiveLock);
		AcceptInvalidationMessages();
		InvalidateCatalogSnapshot();
	}
	SIFT_HOST_CATCH();
	return status;
}

SiftStatus
sift_ks_advance_command(SiftErrBuf *eb)
{
	CF_TRY(eb, CommandCounterIncrement());
}

SiftStatus
sift_ks_comment(Oid oid, const char *text, SiftErrBuf *eb)
{
	CF_TRY(eb, CreateComments(oid, RelationRelationId, 0, text));
}

SiftStatus
sift_ks_rel_finish_layout_try(Relation rel, uint32 meta_flag, SiftErrBuf *eb)
{
	SiftStatus status = SIFT_STATUS_OK;

	SIFT_HOST_TRY(eb, status)
	{
		if (RelationGetNumberOfBlocks(rel) == 0)
		{
			sift_tbl_push_new_format(SIFT_FORMAT_MAJOR);
			PG_TRY();
			{
				SiftWriteTarget *wt = sift_wt_begin(
				    rel, sift_maint_file_is_new(rel) ? SIFT_WRITE_BULK : SIFT_WRITE_LAYOUT);
				sift_store_init_meta_ex(wt, 0, 0, 0, meta_flag);
				sift_wt_finish(wt);
			}
			PG_FINALLY();
			{
				sift_tbl_pop_new_format();
			}
			PG_END_TRY();
		}
	}
	SIFT_HOST_CATCH();
	return status;
}

SiftStatus
sift_ks_append_need(List *needs, KsNeed *need, List **out, SiftErrBuf *eb)
{
	if (needs != NIL && needs->type == T_List && needs->length < needs->max_length)
	{
		needs->elements[needs->length++].ptr_value = need;
		*out = needs;
		return SIFT_STATUS_OK;
	}
	CF_TRY(eb, *out = lappend(needs, need));
}

SiftStatus
sift_ks_needs(List *needs, KsNeed **out, int *len, SiftErrBuf *eb)
{
	SiftStatus status = SIFT_STATUS_OK;

	SIFT_HOST_TRY(eb, status)
	{
		int i = 0;
		*len = list_length(needs);
		*out = *len ? palloc_array(KsNeed, *len) : NULL;
		foreach_ptr(KsNeed, n, needs)(*out)[i++] = *n;
	}
	SIFT_HOST_CATCH();
	return status;
}

SiftStatus
sift_ks_candidate(Relation heap, const char *col, int pass, Oid nsp, char **name, Oid *oid,
                  SiftErrBuf *eb)
{
	SiftStatus status = SIFT_STATUS_OK;

	SIFT_HOST_TRY(eb, status)
	{
		const char *label =
		    pass == 0 ? SIFT_KEYSTORE_LABEL : psprintf("%s%d", SIFT_KEYSTORE_LABEL, pass);
		*name = makeObjectName(RelationGetRelationName(heap), col, label);
		*oid = get_relname_relid(*name, nsp);
	}
	SIFT_HOST_CATCH();
	return status;
}

SiftStatus
sift_ks_rename(Oid store, Oid was, Oid nsp, const char *name, SiftErrBuf *eb)
{
	SiftStatus status = SIFT_STATUS_OK;

	SIFT_HOST_TRY(eb, status)
	{
		if (name)
		{
			RenameRelationInternal(store, name, true, false);
			CommandCounterIncrement();
		}
		if (was != nsp)
		{
			Relation srel = relation_open(store, AccessExclusiveLock);
			ObjectAddresses *moved = new_object_addresses();
			AlterTableNamespaceInternal(srel, was, nsp, moved);
			free_object_addresses(moved);
			relation_close(srel, NoLock);
		}
	}
	SIFT_HOST_CATCH();
	return status;
}

SiftStatus
sift_ks_create(Relation heap, const char *col, Relation index, Oid *out, bool *pending,
               SiftErrBuf *eb)
{
	SiftStatus status = SIFT_STATUS_OK;

	SIFT_HOST_TRY(eb, status)
	{
		char *name = ChooseRelationName(RelationGetRelationName(heap), col, SIFT_KEYSTORE_LABEL,
		                                RelationGetNamespace(heap), false);
		TupleDesc td = CreateTemplateTupleDesc(1);
		Oid store = InvalidOid;
		TupleDescInitEntry(td, 1, col, TEXTOID, -1, 0);
		sift_tupdesc_finalize(td);
		sift_tbl_push_new_format(SIFT_FORMAT_MAJOR);
		PG_TRY();
		{
			store = sift_create_matview(name, RelationGetNamespace(heap), heap->rd_rel->relowner,
			                            get_table_am_oid(SIFT_KEYSTORE_AM_NAME, false), td,
			                            heap->rd_rel->relpersistence);
		}
		PG_FINALLY();
		{
			sift_tbl_pop_new_format();
		}
		PG_END_TRY();
		CommandCounterIncrement();
		const char *sql = psprintf("SELECT NULL::text AS %s", quote_identifier(col));
		Relation mrel = table_open(store, AccessExclusiveLock);
		RawStmt *raw = linitial_node(RawStmt, raw_parser(sql, RAW_PARSE_DEFAULT));
		Query *query = parse_analyze_fixedparams(raw, sql, NULL, 0, NULL);
		DefineQueryRewrite(pstrdup("_RETURN"), store, NULL, CMD_SELECT, true, false,
		                   list_make1(query));
		CommandCounterIncrement();
		SetMatViewPopulatedState(mrel, false);
		table_close(mrel, NoLock);
		*out = store;
		*pending = index->rd_rel->relam == sift_catalog()->scope_am;
	}
	SIFT_HOST_CATCH();
	return status;
}

SiftStatus
sift_ks_drop_candidates(Oid **stores, int *n, SiftErrBuf *eb)
{
	SiftStatus status = SIFT_STATUS_OK;

	SIFT_HOST_TRY(eb, status)
	{
		sift_require_writable("sift._col_value_store_drop_unused()");
		sift_scope_journal_drop_unused();
		Oid am = get_table_am_oid(SIFT_KEYSTORE_AM_NAME, true);
		*n = 0;
		*stores = OidIsValid(am)
		              ? sift_cm_dep_scan(AccessMethodRelationId, am, true, 0, false, false, n)
		              : NULL;
	}
	SIFT_HOST_CATCH();
	return status;
}
#ifdef SIFT_TESTING

SiftStatus
sift_ks_wait_lock(SiftErrBuf *eb)
{
	CF_TRY(eb, sift_test_phase_wait(SIFT_TEST_PHASE_COL_KEYSTORE_LOCK));
}
#endif
typedef struct KsRelation
{
	Oid owner;
	Oid namespace_oid;
	Oid am;
	uint8 kind;
	bool is_store;
	bool found;
} KsRelation;

SiftStatus
sift_ks_relation(Oid oid, KsRelation *out, SiftErrBuf *eb)
{
	SiftStatus status = SIFT_STATUS_OK;

	SIFT_HOST_TRY(eb, status)
	{
		HeapTuple tp = SearchSysCache1(RELOID, ObjectIdGetDatum(oid));
		out->found = HeapTupleIsValid(tp);
		if (out->found)
		{
			Form_pg_class cls = (Form_pg_class) GETSTRUCT(tp);
			out->owner = cls->relowner;
			out->namespace_oid = cls->relnamespace;
			out->am = cls->relam;
			out->kind = cls->relkind;
			out->is_store = sift_rs_ks_is_store_rel(cls->relkind, cls->relam,
			                                        get_table_am_oid(SIFT_KEYSTORE_AM_NAME, true));
			ReleaseSysCache(tp);
		}
	}
	SIFT_HOST_CATCH();
	return status;
}
