/*
 * src/host_pg/col_admin.c - PostgreSQL cache/shm/projection admin SQL entrypoints and ixscan hooks.
 */
#pragma GCC diagnostic ignored "-Wmissing-prototypes"
#include "host_pg/col_f1_rs.h"
#include "core/cachebudget.h"
#include "access/sysattr.h"
#include "access/visibilitymap.h"
#include "catalog/dependency.h"
#include "catalog/pg_depend.h"
#include "catalog/pg_index.h"
#include "catalog/pg_inherits.h"
#include "catalog/pg_proc.h"
#include "catalog/pg_subscription_rel.h"
#include "catalog/pg_trigger.h"
#include "commands/trigger.h"
#include "mb/pg_wchar.h"
#include "nodes/bitmapset.h"
#include "nodes/parsenodes.h"
#include "parser/parse_clause.h"
#include "parser/parse_collate.h"
#include "parser/parse_node.h"
#include "parser/parse_relation.h"
#include "parser/parser.h"
#include "storage/lock.h"
#include "storage/predicate.h"
#include "storage/spin.h"
#include "tcop/cmdtag.h"
#include "tcop/pquery.h"
#include "utils/acl.h"
#include "utils/guc.h"
#include "utils/portal.h"
#include "col/am/conn_route.h"
#include "col/ixscan.h"
#include "col/track_hear.h"
#include "core/depend.h"
#include "core/shm/dsmreg.h"
#include "core/sql/api.h"
#include "catalog/pg_constraint.h"
#include "commands/event_trigger.h"
#include "commands/extension.h"
#include "commands/tablecmds.h"
#include "storage/lockdefs.h"
#include "storage/proc.h"
#include "storage/procarray.h"
#include "bm25/am.h"
#include "col/am/int.h"
#include "table/utility/build.h"
PG_FUNCTION_INFO_V1(sift_cache_stats);
PG_FUNCTION_INFO_V1(sift_shared_memory);
PG_FUNCTION_INFO_V1(sift_shared_memory_pools);
PG_FUNCTION_INFO_V1(sift_shared_memory_pools_visible);
PG_FUNCTION_INFO_V1(sift_col_projection_filter_served);
PG_FUNCTION_INFO_V1(sift_col_projection_index_sql);
typedef struct CR3CacheRow {
	const char *scope;
	const char *name;
	bool		counted;
	uint64		hits;
	uint64		misses;
	uint64		evictions;
	bool		sized;
	uint64		bytes_used;
	uint64		bytes_budget;
	bool		standby;
	uint64		standby_bypassed;
} CR3CacheRow;
#define NOTES_NAME		"sift_shm_notes_1"
#define NOTES_MAX		24
#define NOTE_REASON_LEN	200
typedef struct ShmNote {
	char		name[SIFT_DSM_NAME_LEN];
	char		reason[NOTE_REASON_LEN];
} ShmNote;
typedef struct ShmNotes {
	slock_t		mutex;
	int			n;
	ShmNote		note[NOTES_MAX];
} ShmNotes;
static const Oid cache_types[8] = {TEXTOID, TEXTOID, INT8OID, INT8OID, INT8OID, INT8OID, INT8OID, INT8OID};
SiftStatus sift_r3_require_stats_reader(const char *what, SiftErrBuf *err) {
	CF_TRY(err, sift_require_stats_reader(what));
}
SiftStatus sift_r3_cache_stats_init(void *fcinfo_p, SiftErrBuf *err) {
	CF_TRY(err,
		FunctionCallInfo fcinfo = (FunctionCallInfo) fcinfo_p;
		ReturnSetInfo *rsi = (ReturnSetInfo *) fcinfo->resultinfo;
		InitMaterializedSRF(fcinfo, 0);
		sift_api_check_desc(rsi->setDesc, cache_types, 8, 8);
	);
}
SiftStatus sift_r3_cache_kind_next(int idx, CR3CacheRow *r, bool *found_out, SiftErrBuf *err) {
	SiftStatus st;
	*found_out = false;
	SIFT_HOST_TRY(err, st) {
		uint64 evicted = 0;
		const SiftCacheKind *k = sift_cache_kind_at(idx, &evicted);
		if (k != NULL) {
			*found_out = true;
			r->name = k->name;
			r->counted = k->counts != NULL;
			r->hits = r->counted ? k->counts->hits : 0;
			r->misses = r->counted ? k->counts->misses : 0;
			r->evictions = evicted;
			r->sized = k->bytes != NULL;
			r->bytes_used = r->sized ? k->bytes(k->ctx) : 0;
			r->bytes_budget = sift_cache_limit_bytes();
			r->standby = false;
			r->standby_bypassed = 0;
		}
	}
	SIFT_HOST_CATCH();
	return st;
}
SiftStatus sift_r3_cache_stats_put(void *fcinfo_p, const CR3CacheRow *r, SiftErrBuf *err) {
	CF_TRY(err,
		ReturnSetInfo *rsi = (ReturnSetInfo *) ((FunctionCallInfo) fcinfo_p)->resultinfo;
		Datum v[8] = {
			CStringGetTextDatum(r->scope), CStringGetTextDatum(r->name), Int64GetDatum((int64) r->hits), Int64GetDatum((int64) r->misses),
			Int64GetDatum((int64) r->evictions), Int64GetDatum((int64) r->bytes_used), Int64GetDatum((int64) r->bytes_budget), Int64GetDatum((int64) r->standby_bypassed)
		};
		bool nulls[8] = {false, false, !r->counted, !r->counted, false, !r->sized, false, !r->standby};
		tuplestore_putvalues(rsi->setResult, rsi->setDesc, v, nulls);
	);
}
static void notes_init(SIFT_DSM_INIT_ARGS) {
	ShmNotes *s = ptr;
	memset(s, 0, sizeof(*s));
	SpinLockInit(&s->mutex);
}
bool sift_shm_first(const char *name, const char *reason) {
	ShmNotes *s = sift_dsm_try(NOTES_NAME, sizeof(ShmNotes), notes_init);
	bool first = true;
	int i;
	if (s == NULL)
		return true;
	SpinLockAcquire(&s->mutex);
	for (i = 0; i < s->n && strcmp(s->note[i].name, name) != 0; i++)
		;
	if (i < s->n)
		first = strcmp(s->note[i].reason, reason) != 0;
	if (i < NOTES_MAX) {
		strlcpy(s->note[i].name, name, sizeof(s->note[i].name));
		strlcpy(s->note[i].reason, reason, sizeof(s->note[i].reason));
		s->n = Max(s->n, i + 1);
	}
	SpinLockRelease(&s->mutex);
	return first;
}
SiftStatus sift_r3_shm_init_srf(void *fcinfo_p, SiftErrBuf *err) {
	CF_TRY(err, InitMaterializedSRF((FunctionCallInfo) fcinfo_p, 0));
}
int sift_r3_shm_notes_copy(ShmNote *copy) {
	ShmNotes *notes = sift_dsm_find(NOTES_NAME, NULL);
	int n = 0;
	if (notes != NULL) {
		SpinLockAcquire(&notes->mutex);
		n = notes->n;
		memcpy(copy, notes->note, n * sizeof(ShmNote));
		SpinLockRelease(&notes->mutex);
	}
	return n;
}
SiftStatus sift_r3_shm_put_row(void *fcinfo_p, const char *name, bool has_size, uint64 size, bool shared, const char *reason, SiftErrBuf *err) {
	CF_TRY(err,
		ReturnSetInfo *rsi = (ReturnSetInfo *) ((FunctionCallInfo) fcinfo_p)->resultinfo;
		Datum v[8] = {0};
		bool nulls[8] = {false, true, !has_size, true, true, true, false, reason == NULL};
		v[0] = CStringGetTextDatum(name);
		if (has_size)
			v[2] = Int64GetDatum((int64) size);
		v[6] = BoolGetDatum(shared);
		if (reason != NULL)
			v[7] = CStringGetTextDatum(reason);
		tuplestore_putvalues(rsi->setResult, rsi->setDesc, v, nulls);
	);
}
static IndexStmt *proj_parse_stmt(const char *sql, int nleaves, bool with, bool filtered) {
	List *raw = raw_parser(sql, RAW_PARSE_DEFAULT);
	IndexStmt *stmt = list_length(raw) == 1 ? (IndexStmt *) ((RawStmt *) linitial(raw))->stmt : NULL;
	if (stmt == NULL || !IsA(stmt, IndexStmt) || list_length(stmt->indexParams) != nleaves || (stmt->options != NIL) != with ||
		(stmt->whereClause != NULL) != filtered || stmt->indexIncludingParams != NIL || stmt->tableSpace != NULL)
		ereport(ERROR, (errcode(ERRCODE_INVALID_PARAMETER_VALUE), errmsg("a projection is not one CREATE INDEX statement: %s", sql),
						errdetail("Each column of a projection is one index element and its filter one expression.")));
	return stmt;
}
static bool proj_index_holds_columns(Relation index, List *conjuncts) {
	Bitmapset *attrs = NULL;
	int x = -1;
	pull_varattnos((Node *) conjuncts, 1, &attrs);
	while ((x = bms_next_member(attrs, x)) >= 0) {
		AttrNumber att = x + FirstLowInvalidHeapAttributeNumber;
		bool held = false;
		for (int i = 0; i < index->rd_index->indnatts; i++)
			held |= index->rd_index->indkey.values[i] == att;
		if (!held)
			return false;
	}
	return true;
}
SiftStatus sift_r3_proj_filter_served_pg(Oid heap_oid, const char *filter, Oid index_oid, bool *out, SiftErrBuf *err) {
	SiftStatus st;
	*out = false;
	SIFT_HOST_TRY(err, st) {
		Relation heap = relation_open(sift_rel_must_exist(heap_oid), AccessShareLock);
		Relation index = relation_open(sift_rel_must_exist(index_oid), AccessShareLock);
		Oid uid;
		int sec;
		int nest;
		char *sql;
		ParseState *pstate;
		Node *expr;
		List *pred;
		List *conj;
		if (index->rd_rel->relkind != RELKIND_INDEX || index->rd_rel->relam != sift_catalog()->col_am || index->rd_index->indrelid != RelationGetRelid(heap))
			ereport(ERROR, (errcode(ERRCODE_WRONG_OBJECT_TYPE), errmsg("\"%s\" is not a sift_col index of \"%s\"", RelationGetRelationName(index), RelationGetRelationName(heap))));
		if (!sift_may_inspect_as(GetOuterUserId(), RelationGetRelid(heap)))
			aclcheck_error(ACLCHECK_NO_PRIV, OBJECT_TABLE, RelationGetRelationName(heap));
		GetUserIdAndSecContext(&uid, &sec);
		SetUserIdAndSecContext(heap->rd_rel->relowner, sec | SECURITY_RESTRICTED_OPERATION);
		nest = NewGUCNestLevel();
		RestrictSearchPath();
		pred = RelationGetIndexPredicate(index);
		sql = psprintf("CREATE INDEX ON t USING sift_col (x) WHERE %s", filter);
		pstate = make_parsestate(NULL);
		pstate->p_sourcetext = sql;
		addNSItemToQuery(pstate, addRangeTableEntryForRelation(pstate, heap, AccessShareLock, NULL, false, true), true, true, true);
		expr = transformWhereClause(pstate, proj_parse_stmt(sql, 1, false, true)->whereClause, EXPR_KIND_INDEX_PREDICATE, "WHERE");
		assign_expr_collations(pstate, expr);
		expr = eval_const_expressions(NULL, expr);
		expr = (Node *) canonicalize_qual((Expr *) expr, true);
		free_parsestate(pstate);
		conj = make_ands_implicit((Expr *) expr);
		*out = pred == NIL ? proj_index_holds_columns(index, conj) :
			predicate_implied_by(pred, conj, false) && (predicate_implied_by(conj, pred, false) || proj_index_holds_columns(index, conj));
		AtEOXact_GUC(false, nest);
		SetUserIdAndSecContext(uid, sec);
		relation_close(index, AccessShareLock);
		relation_close(heap, AccessShareLock);
	}
	SIFT_HOST_CATCH();
	return st;
}
SiftStatus sift_r3_proj_validate_stmt(const char *sql, int nleaves, bool with, bool filtered, SiftErrBuf *err) {
	CF_TRY(err, (void) proj_parse_stmt(sql, nleaves, with, filtered));
}
SiftStatus sift_r3_proj_quote_ident(const char *ident, const char **out, SiftErrBuf *err) {
	*out = NULL;
	CF_TRY(err, *out = quote_identifier(ident));
}
SiftStatus sift_r3_proj_source_qualname(Oid source, char **out, SiftErrBuf *err) {
	SiftStatus st;
	*out = NULL;
	SIFT_HOST_TRY(err, st) {
		Oid s = sift_rel_must_exist(source);
		*out = quote_qualified_identifier(sift_namespace_name(get_rel_namespace(s)), sift_rel_name(s));
	}
	SIFT_HOST_CATCH();
	return st;
}
SiftStatus sift_r3_ix_att_pos_pg(Relation ix, AttrNumber att, int *out, SiftErrBuf *err) {
	SiftStatus st;
	*out = 0;
	SIFT_HOST_TRY(err, st) {
		for (int i = 0; i < ix->rd_index->indnatts; i++)
			if (ix->rd_index->indkey.values[i] == att) {
				*out = index_can_return(ix, i + 1) ? i + 1 : 0;
				break;
			}
	}
	SIFT_HOST_CATCH();
	return st;
}
bool sift_r3_ix_rel_can_ios(Relation rel, Snapshot snap) {
	return rel->rd_rel->relam == HEAP_TABLE_AM_OID && snap != NULL && snap->snapshot_type == SNAPSHOT_MVCC;
}
SiftStatus sift_r3_ixscan_open_and_rescan(SiftIxScan *s, ScanKey keys, SiftErrBuf *err) {
	CF_TRY(err,
		if (s->scan == NULL) {
			s->scan = sift_index_beginscan(s->rel, s->ix, s->snap, s->nkeys);
			s->scan->xs_want_itup = s->ios;
			s->slot = table_slot_create(s->rel, NULL);
			if (s->ios)
				s->islot = MakeSingleTupleTableSlot(RelationGetDescr(s->rel), &TTSOpsVirtual);
		}
		index_rescan(s->scan, keys, s->nkeys, NULL, 0);
	);
}
SiftStatus sift_r3_ixscan_next_non_ios(SiftIxScan *s, TupleTableSlot **slot_out, SiftErrBuf *err) {
	*slot_out = NULL;
	CF_TRY(err, if (index_getnext_slot(s->scan, ForwardScanDirection, s->slot)) *slot_out = s->slot);
}
SiftStatus sift_r3_ixscan_next_tid(SiftIxScan *s, bool *has_tid_out, BlockNumber *blk_out, SiftErrBuf *err) {
	SiftStatus st;
	*has_tid_out = false;
	*blk_out = InvalidBlockNumber;
	SIFT_HOST_TRY(err, st) {
		ItemPointer tid = index_getnext_tid(s->scan, ForwardScanDirection);
		if (tid != NULL) {
			*has_tid_out = true;
			*blk_out = ItemPointerGetBlockNumber(tid);
		}
	}
	SIFT_HOST_CATCH();
	return st;
}
SiftStatus sift_r3_ixscan_vm_all_visible(SiftIxScan *s, BlockNumber blk, bool *vis_out, SiftErrBuf *err) {
	*vis_out = false;
	CF_TRY(err, *vis_out = VM_ALL_VISIBLE(s->rel, blk, &s->vmbuf));
}
SiftStatus sift_r3_ixscan_index_row(SiftIxScan *s, BlockNumber blk, TupleTableSlot **slot_out, SiftErrBuf *err) {
	SiftStatus st;
	*slot_out = NULL;
	SIFT_HOST_TRY(err, st) {
		TupleTableSlot *slot = s->islot;
		PredicateLockPage(s->rel, blk, s->snap);
		ExecClearTuple(slot);
		memset(slot->tts_isnull, true, slot->tts_tupleDescriptor->natts * sizeof(bool));
		for (int i = 0; i < s->natts; i++)
			slot->tts_values[s->att[i] - 1] = index_getattr(s->scan->xs_itup, s->pos[i], s->scan->xs_itupdesc, &slot->tts_isnull[s->att[i] - 1]);
		*slot_out = ExecStoreVirtualTuple(slot);
	}
	SIFT_HOST_CATCH();
	return st;
}
SiftStatus sift_r3_ixscan_fetch_heap(SiftIxScan *s, bool *found_out, SiftErrBuf *err) {
	SiftStatus st;
	*found_out = false;
	SIFT_HOST_TRY(err, st) {
		do {
			if (index_fetch_heap(s->scan, s->slot)) {
				*found_out = true;
				break;
			}
		} while (s->scan->xs_heap_continue);
	}
	SIFT_HOST_CATCH();
	return st;
}
SiftStatus sift_r3_ixscan_slot_pair(TupleTableSlot *slot, AttrNumber att0, AttrNumber att1, Datum *a, bool *na, Datum *b, bool *nb, SiftErrBuf *err) {
	CF_TRY(err,
		*a = slot_getattr(slot, att0, na);
		*b = slot_getattr(slot, att1, nb);
	);
}
SiftStatus sift_r3_ixscan_end_pg(SiftIxScan *s, SiftErrBuf *err) {
	CF_TRY(err,
		if (BufferIsValid(s->vmbuf))
			ReleaseBuffer(s->vmbuf);
		if (s->islot != NULL)
			ExecDropSingleTupleTableSlot(s->islot);
		if (s->slot != NULL)
			ExecDropSingleTupleTableSlot(s->slot);
		if (s->scan != NULL)
			index_endscan(s->scan);
	);
}
Datum sift_cache_stats(PG_FUNCTION_ARGS) {
	const char *scope = text_to_cstring(PG_GETARG_TEXT_PP(0));
	SIFT_RS_CALL(NULL, sift_rs_cache_stats(fcinfo, scope, &_sift_eb));
	return (Datum) 0;
}
Datum sift_shared_memory(PG_FUNCTION_ARGS) {
	SIFT_RS_CALL(NULL, sift_rs_shared_memory(fcinfo, &_sift_eb));
	return (Datum) 0;
}
Datum sift_shared_memory_pools(PG_FUNCTION_ARGS) {
	sift_require_stats_reader("sift.shared_memory_pools()");
	InitMaterializedSRF(fcinfo, 0);
	return (Datum) 0;
}
Datum sift_shared_memory_pools_visible(PG_FUNCTION_ARGS) {
	InitMaterializedSRF(fcinfo, 0);
	return (Datum) 0;
}
Datum sift_col_projection_filter_served(PG_FUNCTION_ARGS) {
	bool result = false;
	SIFT_RS_CALL(NULL, sift_rs_col_projection_filter_served(PG_GETARG_OID(0), text_to_cstring(PG_GETARG_TEXT_PP(1)), PG_GETARG_OID(2), &result, &_sift_eb));
	PG_RETURN_BOOL(result);
}
Datum sift_col_projection_index_sql(PG_FUNCTION_ARGS) {
	Datum *elems;
	bool *nulls;
	int n;
	const char **leaves;
	char *out_sql = NULL;
	SIFT_ARG_REQUIRED(0, "sift._projection_index_sql", "index");
	SIFT_ARG_REQUIRED(1, "sift._projection_index_sql", "source");
	SIFT_ARG_REQUIRED(2, "sift._projection_index_sql", "leaves");
	SIFT_ARG_REQUIRED(5, "sift._projection_index_sql", "conc");
	deconstruct_array_builtin(PG_GETARG_ARRAYTYPE_P(2), TEXTOID, &elems, &nulls, &n);
	leaves = palloc(Max(n, 1) * sizeof(const char *));
	for (int i = 0; i < n; i++)
		leaves[i] = nulls[i] ? "" : TextDatumGetCString(elems[i]);
	SIFT_RS_CALL(NULL, sift_rs_col_projection_index_sql(text_to_cstring(PG_GETARG_TEXT_PP(0)), PG_GETARG_OID(1), leaves, n,
		PG_ARGISNULL(3) ? NULL : text_to_cstring(PG_GETARG_TEXT_PP(3)), PG_ARGISNULL(4) ? NULL : text_to_cstring(PG_GETARG_TEXT_PP(4)),
		PG_GETARG_BOOL(5), &out_sql, &_sift_eb));
	PG_RETURN_TEXT_P(cstring_to_text(out_sql));
}
int sift_ix_att_pos(Relation ix, AttrNumber att) { CF_RET(ix, int, 0, sift_rs_ix_att_pos(ix, att, &_cf_o, &_sift_eb)); }
void sift_ixscan_init(SiftIxScan *s, Relation rel, Relation ix, Snapshot snap, int nkeys, const AttrNumber *atts, int natts) { SIFT_RS_CALL(ix, sift_rs_ixscan_init(s, rel, ix, snap, nkeys, atts, natts, &_sift_eb)); }
void sift_ixscan_init2(SiftIxScan *s, Relation rel, Relation ix, Snapshot snap, int nkeys, AttrNumber a, AttrNumber b) {
	const AttrNumber atts[] = {a, b};
	sift_ixscan_init(s, rel, ix, snap, nkeys, atts, 2);
}
void sift_ixscan_rescan(SiftIxScan *s, ScanKey keys) { SIFT_RS_CALL(s->ix, sift_rs_ixscan_rescan(s, keys, &_sift_eb)); }
TupleTableSlot *sift_ixscan_next_slot(SiftIxScan *s) { CF_RET(s->ix, TupleTableSlot *, NULL, sift_rs_ixscan_next_slot(s,&_cf_o, &_sift_eb)); }
bool sift_ixscan_next(SiftIxScan *s, Datum *a, bool *na, Datum *b, bool *nb) { CF_RET(s->ix, bool, false, sift_rs_ixscan_next(s, a, na, b, nb, &_cf_o, &_sift_eb)); }
void sift_ixscan_end(SiftIxScan *s) { SIFT_RS_CALL(s->ix, sift_rs_ixscan_end(s, &_sift_eb)); }
typedef struct CParentKey {
	Oid table;
	AttrNumber att;
} CParentKey;
typedef struct CVxidConflict {
	int pid;
	int proc_number;
	uint32 local_xid;
} CVxidConflict;
SiftStatus sift_r3_raise_err_try(int code_tag, const char *msg, const char *detail, const char *hint, SiftErrBuf *err) {
	SiftStatus st;
	int code = sift_rs_col_sqlstate_for_tag(code_tag);
	SIFT_HOST_TRY(err, st) {
		ereport(ERROR, (errcode(code), errmsg("%s", msg), detail != NULL ? errdetail("%s", detail) : 0, hint != NULL ? errhint("%s", hint) : 0));
	}
	SIFT_HOST_CATCH();
	return st;
}
#ifdef SIFT_TESTING
int sift_test_col_workers = 0;
#endif
const char *sift_r3_module_version(void) { return SIFT_MODULE_VERSION; }
void sift_r3_col_reset_test_workers(void) {
#ifdef SIFT_TESTING
	sift_test_col_workers = 0;
#endif
}
SiftStatus sift_r3_col_ops_flush_held_try(const SiftColFormatOps *ops, SiftErrBuf *err) {
	CF_TRY(err, ops->flush_held());
}
SiftStatus sift_r3_col_format1_only_try(Relation index, bool *out_only, SiftErrBuf *err) {
	CF_TRY(err,
		Relation heap = table_open(index->rd_index->indrelid, AccessShareLock);
		*out_only = sift_conn_route_format1(heap, index);
		table_close(heap, NoLock);
	);
}
SiftStatus sift_r3_col_ops_check_build_try(const SiftColFormatOps *ops, Relation heap, Relation index, SiftErrBuf *err) {
	CF_TRY(err, if (ops->check_build_features != NULL) ops->check_build_features(heap, index));
}
SiftStatus sift_r3_col_ambuild_run_try(const SiftColFormatOps *ops, Relation heap, Relation index, IndexInfo *info, IndexBuildResult **out_res, SiftErrBuf *err) {
	CF_TRY(err,
		if (info->ii_Concurrent && ops->major == SIFT_FORMAT_MAJOR && OidIsValid(sift_col_ric_origin(index)))
			ereport(NOTICE, (errmsg("sift_col index \"%s\" will stay in Format 1", sift_col_final_name(index))));
		*out_res = ops->ambuild(heap, index, info);
		sift_tbl_track_reindex_build(RelationGetRelid(index), info->ii_Concurrent);
	);
}
SiftStatus sift_r3_col_ambuildempty_run_try(const SiftColFormatOps *ops, Relation index, SiftErrBuf *err) {
	CF_TRY(err, ops->ambuildempty(index));
}
SiftStatus sift_r3_col_quarantine_skips_try(Relation index, int skip_kind, bool *out_skip, SiftErrBuf *err) {
	CF_TRY(err, *out_skip = sift_quarantine_skips(index, (SiftQuarSkip) skip_kind));
}
SiftStatus sift_r3_col_aminsert_run_try(Relation index, Datum *values, bool *isnull, ItemPointer heap_tid, Relation heap, int checkUnique, bool indexUnchanged, IndexInfo *indexInfo, bool *out, SiftErrBuf *err) {
	CF_TRY(err, *out = sift_col_ops(index)->aminsert(index, values, isnull, heap_tid, heap, (IndexUniqueCheck) checkUnique, indexUnchanged, indexInfo));
}
SiftStatus sift_r3_col_vacuum_stats_try(IndexBulkDeleteResult *stats, IndexBulkDeleteResult **out, SiftErrBuf *err) {
	CF_TRY(err, *out = stats != NULL ? stats : palloc0(sizeof(IndexBulkDeleteResult)));
}
SiftStatus sift_r3_col_ambulkdelete_run_try(IndexVacuumInfo *info, IndexBulkDeleteResult *stats, IndexBulkDeleteCallback cb, void *cb_state, IndexBulkDeleteResult **out, SiftErrBuf *err) {
	CF_TRY(err, *out = sift_col_ops(info->index)->ambulkdelete(info, stats, cb, cb_state));
}
SiftStatus sift_r3_col_amvacuumcleanup_run_try(IndexVacuumInfo *info, IndexBulkDeleteResult *stats, IndexBulkDeleteResult **out, SiftErrBuf *err) {
	CF_TRY(err, *out = sift_col_ops(info->index)->amvacuumcleanup(info, stats));
}
SiftStatus sift_r3_col_amcostestimate_run_try(PlannerInfo *root, IndexPath *path, double loop_count, Cost *startup, Cost *total, Selectivity *selectivity, double *correlation, double *pages, SiftErrBuf *err) {
	CF_TRY(err,
		Relation index = index_open(path->indexinfo->indexoid, AccessShareLock);
		if (sift_quarantine_cost(index, path->indexinfo->pages, startup, total, selectivity, correlation, pages)) {
			index_close(index, NoLock);
		} else {
			const SiftColFormatOps *ops = sift_col_ops(index);
			index_close(index, NoLock);
			ops->amcostestimate(root, path, loop_count, startup, total, selectivity, correlation, pages);
			if (path->path.pathkeys == NIL)
				*correlation = 0.0;
		}
	);
}
int64 sift_r3_col_ops_first_build_phase(const SiftColFormatOps *ops) { return ops->first_build_phase; }
SiftStatus sift_r3_col_ops_buildphasename_try(const SiftColFormatOps *ops, int64 phase, char **out, SiftErrBuf *err) {
	CF_TRY(err, *out = ops->ambuildphasename(phase));
}
SiftStatus sift_r3_col_ambeginscan_run_try(Relation index, int nkeys, int norderbys, uint32 quar_flag, IndexScanDesc *out, SiftErrBuf *err) {
	CF_TRY(err,
		if (sift_index_quarantined(index))
			sift_quarantine_net(index, quar_flag);
		*out = sift_col_ops(index)->ambeginscan(index, nkeys, norderbys);
	);
}
SiftStatus sift_r3_col_amcanreturn_run_try(Relation index, int attno, bool *out, SiftErrBuf *err) {
	CF_TRY(err, *out = !sift_index_quarantined(index) && sift_col_ops(index)->amcanreturn(index, attno));
}
SiftStatus sift_r3_col_default_opclass_present_try(bool *out, SiftErrBuf *err) {
	CF_TRY(err, *out = OidIsValid(GetDefaultOpClass(ANYELEMENTOID, get_index_am_oid("sift_col", true))));
}
const SiftColFormatOps *sift_col_ops_of_major(uint16 major) { CF_RET(NULL, const SiftColFormatOps *, NULL, sift_rs_col_ops_of_major(major,&_cf_o, &_sift_eb)); }
const SiftColFormatOps *sift_col_ops_for_build(void) { CF_RET(NULL, const SiftColFormatOps *, NULL, sift_rs_col_ops_for_build(&_cf_o, &_sift_eb)); }
void sift_col_flush_held(void) { SIFT_RS_CALL(NULL, sift_rs_col_flush_held(&_sift_eb)); }
#define SCAN_OPS(scan) (((SiftColScanHeader *) (scan)->opaque)->ops)
static IndexBuildResult *route_ambuild(Relation heap, Relation index, IndexInfo *info) { CF_RET(index, IndexBuildResult *, NULL, sift_rs_col_route_ambuild(heap, index, info,&_cf_o, &_sift_eb)); }
static void route_ambuildempty(Relation index) { SIFT_RS_CALL(index, sift_rs_col_route_ambuildempty(index, &_sift_eb)); }
static bool route_aminsert(Relation index, Datum *v, bool *n, ItemPointer tid, Relation heap, IndexUniqueCheck u, bool ch, IndexInfo *ii) {
	CF_RET(index, bool, false, sift_rs_col_route_aminsert(index, v, n, tid, heap, (int) u, ch, ii,&_cf_o, &_sift_eb));
}
static IndexBulkDeleteResult *route_ambulkdelete(IndexVacuumInfo *info, IndexBulkDeleteResult *s, IndexBulkDeleteCallback cb, void *cs) { CF_RET(info->index, IndexBulkDeleteResult *, NULL, sift_rs_col_route_ambulkdelete(info->index, info, s, cb, cs,&_cf_o, &_sift_eb)); }
static IndexBulkDeleteResult *route_amvacuumcleanup(IndexVacuumInfo *info, IndexBulkDeleteResult *s) { CF_RET(info->index, IndexBulkDeleteResult *, NULL, sift_rs_col_route_amvacuumcleanup(info->index, info, s,&_cf_o, &_sift_eb)); }
static void route_amcostestimate(PlannerInfo *root, IndexPath *path, double lc, Cost *st, Cost *tot, Selectivity *sel, double *cor, double *pgs) { CF_CALL(NULL, sift_rs_col_route_amcostestimate(root, path, lc, st, tot, sel, cor, pgs, &_sift_eb)); }
static char *route_ambuildphasename(int64 phase) { CF_RET(NULL, char *, NULL, sift_rs_col_route_ambuildphasename(phase,&_cf_o, &_sift_eb)); }
static IndexScanDesc route_ambeginscan(Relation index, int nk, int no) {
	CF_RET(index, IndexScanDesc, NULL, sift_rs_col_route_ambeginscan(index, nk, no,&_cf_o, &_sift_eb));
}
static void route_amrescan(IndexScanDesc s, ScanKey k, int nk, ScanKey o, int no) { SCAN_OPS(s)->amrescan(s, k, nk, o, no); }
static int64 route_amgetbitmap(IndexScanDesc s, TIDBitmap *t) { return SCAN_OPS(s)->amgetbitmap(s, t); }
static bool route_amgettuple(IndexScanDesc s, ScanDirection d) { return SCAN_OPS(s)->amgettuple(s, d); }
static void route_amendscan(IndexScanDesc s) { SCAN_OPS(s)->amendscan(s); }
static void route_ammarkpos(IndexScanDesc s) { SCAN_OPS(s)->ammarkpos(s); }
static void route_amrestrpos(IndexScanDesc s) { SCAN_OPS(s)->amrestrpos(s); }
static bool route_amcanreturn(Relation index, int attno) {
	CF_RET(index, bool, false, sift_rs_col_route_amcanreturn(index, attno,&_cf_o, &_sift_eb));
}
static bool col_amvalidate(Oid opclassoid pg_attribute_unused()) { return true; }
#if PG_VERSION_NUM >= 180000
static CompareType col_translatestrategy(StrategyNumber strategy, Oid opfamily pg_attribute_unused()) { return (CompareType) sift_rs_col_translatestrategy(strategy); }
static StrategyNumber col_translatecmptype(CompareType cmptype, Oid opfamily pg_attribute_unused()) { return sift_rs_col_translatecmptype((int) cmptype); }
#endif
static void default_class_inval(Datum arg pg_attribute_unused(), int cacheid pg_attribute_unused(), uint32 hv pg_attribute_unused()) { sift_rs_col_default_class_inval(); }
void sift_col_am_init(void) {
	sift_syscache_register(CLAOID, default_class_inval, (Datum) 0);
	sift_syscache_register(AMOID, default_class_inval, (Datum) 0);
}
Datum sift_col_handler(PG_FUNCTION_ARGS) {
	IndexAmRoutine *am = sift_am_routine(COL_STRAT_ARRAY_OVERLAP, 1, true);
	bool offers = false;
	am->ambuild = route_ambuild;
	am->ambuildempty = route_ambuildempty;
	am->aminsert = route_aminsert;
	am->ambulkdelete = route_ambulkdelete;
	am->amvacuumcleanup = route_amvacuumcleanup;
	am->amcostestimate = route_amcostestimate;
	am->amoptions = am_col_amoptions;
	am->ambuildphasename = route_ambuildphasename;
	am->amvalidate = col_amvalidate;
	am->ambeginscan = route_ambeginscan;
	am->amrescan = route_amrescan;
	am->amgetbitmap = route_amgetbitmap;
	am->amgettuple = route_amgettuple;
	am->ammarkpos = route_ammarkpos;
	am->amrestrpos = route_amrestrpos;
	am->amcanreturn = route_amcanreturn;
	am->amendscan = route_amendscan;
	am->amsearcharray = am->amsearchnulls = am->amcaninclude = am->amcanunique = true;
	SIFT_RS_CALL(NULL, sift_rs_col_offers_order(creating_extension, &offers, &_sift_eb));
	am->amcanorder = offers;
#if PG_VERSION_NUM >= 180000
	am->amconsistentordering = offers;
	am->amtranslatestrategy = col_translatestrategy;
	am->amtranslatecmptype = col_translatecmptype;
#endif
	PG_RETURN_POINTER(am);
}
void *sift_r3_lock_ordinary_col_index(Node *parse) {
	IndexStmt *stmt;
	if (parse == NULL || !IsA(parse, IndexStmt))
		return NULL;
	stmt = castNode(IndexStmt, parse);
	return !stmt->concurrent && stmt->accessMethod != NULL && strcmp(stmt->accessMethod, "sift_col") == 0 ? stmt : NULL;
}
SiftStatus sift_r3_lock_db_has_extension_try(bool *out, SiftErrBuf *err) {
	CF_TRY(err, *out = sift_db_has_extension());
}
SiftStatus sift_r3_lock_build_option_try(const IndexStmt *stmt, const char *name, const char **out, SiftErrBuf *err) {
	CF_TRY(err,
		const char *val = "";
		foreach_node(DefElem, opt, stmt->options)
			if (opt->defnamespace == NULL && strcmp(opt->defname, name) == 0 && opt->arg != NULL)
				val = defGetString(opt);
		*out = val;
	);
}
SiftStatus sift_r3_lock_build_ops_info_try(bool *has_jready, bool *tracks_addr, const void **ops_out, SiftErrBuf *err) {
	CF_TRY(err,
		const SiftColFormatOps *ops = sift_col_ops_for_build();
		*has_jready = ops->journal->ready != NULL;
		*tracks_addr = ops->tracks_addresses;
		*ops_out = ops;
	);
}
const char *sift_r3_lock_stmt_idxname(const IndexStmt *stmt) { return stmt->idxname; }
SiftStatus sift_r3_lock_child_relid_try(IndexStmt *stmt, int mode, Oid *out_oid, SiftErrBuf *err) {
	CF_TRY(err, *out_oid = RangeVarGetRelidExtended(stmt->relation, (LOCKMODE) mode, RVR_MISSING_OK, RangeVarCallbackOwnsRelation, NULL));
}
SiftStatus sift_r3_lock_is_plain_heap_am_try(Oid oid, bool *out, SiftErrBuf *err) {
	CF_TRY(err, *out = get_rel_relam(oid) == HEAP_TABLE_AM_OID);
}
SiftStatus sift_r3_lock_is_plain_heap_try(Oid oid, bool *out, SiftErrBuf *err) {
	CF_TRY(err,
		HeapTuple t = SearchSysCache1(RELOID, ObjectIdGetDatum(oid));
		if (!HeapTupleIsValid(t))
			*out = false;
		else {
			Form_pg_class r = (Form_pg_class) GETSTRUCT(t);
			*out = r->relkind == RELKIND_RELATION && r->relam == HEAP_TABLE_AM_OID && !r->relispartition;
			ReleaseSysCache(t);
		}
	);
}
bool sift_r3_lock_held_by_me(Oid oid, int mode) { return CheckRelationOidLockedByMe(oid, (LOCKMODE) mode, true); }
SiftStatus sift_r3_lock_conditional_oid_try(Oid oid, int mode, bool *out, SiftErrBuf *err) {
	CF_TRY(err, *out = ConditionalLockRelationOid(oid, (LOCKMODE) mode));
}
SiftStatus sift_r3_lock_unlock_oid_try(Oid oid, int mode, SiftErrBuf *err) {
	CF_TRY(err, UnlockRelationOid(oid, (LOCKMODE) mode));
}
SiftStatus sift_r3_lock_rel_name_try(Oid oid, char **out, SiftErrBuf *err) {
	CF_TRY(err, *out = get_rel_name(oid));
}
SiftStatus sift_r3_lock_collect_auto_parents_try(Oid child, IndexStmt *stmt, CParentKey **out_keys, int *out_n, SiftErrBuf *err) {
	CF_TRY(err,
		Bitmapset *cols = NULL;
		int cap = 16, n = 0;
		CParentKey *arr = NULL;
		foreach_node(IndexElem, elem, stmt->indexParams) {
			AttrNumber a = elem->name == NULL ? InvalidAttrNumber : get_attnum(child, elem->name);
			if (a > 0 && sift_conn_integer_type(get_atttype(child, a)))
				cols = bms_add_member(cols, a);
		}
		if (cols != NULL) {
			Relation cat;
			SysScanDesc scan = sift_host_oid_scan_begin(ConstraintRelationId, ConstraintRelidTypidNameIndexId, Anum_pg_constraint_conrelid, child, &cat);
			HeapTuple tup;
			while (HeapTupleIsValid(tup = systable_getnext(scan))) {
				Form_pg_constraint fk = (Form_pg_constraint) GETSTRUCT(tup);
				int nf;
				AttrNumber from[INDEX_MAX_KEYS], to[INDEX_MAX_KEYS];
				if (fk->contype != CONSTRAINT_FOREIGN || !fk->convalidated || fk->confrelid == child)
					continue;
				DeconstructFkConstraintRow(tup, &nf, from, to, NULL, NULL, NULL, NULL, NULL);
				if (nf == 1 && bms_is_member(from[0], cols) && sift_conn_integer_type(get_atttype(fk->confrelid, to[0]))) {
					if (arr == NULL)
						arr = palloc(cap * sizeof(CParentKey));
					else if (n >= cap) {
						cap *= 2;
						arr = repalloc(arr, cap * sizeof(CParentKey));
					}
					arr[n++] = (CParentKey) {fk->confrelid, to[0]};
				}
			}
			systable_endscan(scan);
			table_close(cat, AccessShareLock);
			bms_free(cols);
		}
		*out_keys = arr;
		*out_n = n;
	);
}
SiftStatus sift_r3_lock_collect_named_parents_try(Oid child, const char *text, CParentKey **out_keys, int *out_n, SiftErrBuf *err) {
	CF_TRY(err,
		const char *perr = NULL;
		SiftConnSpecs *specs = sift_conn_parse(text, &perr);
		CParentKey *arr = NULL;
		int n = 0;
		if (specs != NULL) {
			arr = palloc(Max(specs->n, 1) * sizeof(CParentKey));
			for (int i = 0; i < specs->n; i++) {
				const SiftConnSpec *s = specs->c[i];
				Oid p = sift_conn_relation_oid(child, s->parent_schema, s->parent_table, NoLock, true);
				AttrNumber a;
				if (!OidIsValid(p) || p == child)
					continue;
				if ((a = get_attnum(p, s->parent_key)) != InvalidAttrNumber)
					arr[n++] = (CParentKey) {p, a};
			}
			sift_conn_specs_free(specs);
		}
		*out_keys = arr;
		*out_n = n;
	);
}
static bool parent_held_strong(Oid relid) {
	LOCKTAG tag;
	int count = 0;
	VirtualTransactionId *held;
	SET_LOCKTAG_RELATION(tag, MyDatabaseId, relid);
	held = GetLockConflicts(&tag, RowExclusiveLock, &count);
	pfree(held);
	return count > 0;
}
SiftStatus sift_r3_lock_prelock_parent_try(Oid table, AttrNumber att, const SiftColFormatOps *ops, SiftErrBuf *err) {
	CF_TRY(err,
		if (!CheckRelationOidLockedByMe(table, ShareLock, true) && !parent_held_strong(table)) {
			Relation parent = try_relation_open(table, AccessShareLock);
			if (parent != NULL) {
				Oid pidx;
				if (parent->rd_rel->relkind == RELKIND_RELATION && parent->rd_rel->relam == HEAP_TABLE_AM_OID &&
					OidIsValid(pidx = sift_conn_serving_index(parent, att, ops->major))) {
					Relation idx = index_open(pidx, AccessShareLock);
					bool missing = !ops->journal->ready(parent, idx);
					index_close(idx, AccessShareLock);
					if (missing && !parent_held_strong(table) && !ConditionalLockRelation(parent, ShareLock) && !parent_held_strong(table))
						LockRelation(parent, ShareLock);
				}
				relation_close(parent, AccessShareLock);
			}
		}
	);
}
SiftStatus sift_r3_lock_get_conflicts_try(Oid relid, int mode, CVxidConflict **out_items, int *out_count, SiftErrBuf *err) {
	CF_TRY(err,
		LOCKTAG tag;
		int count = 0;
		VirtualTransactionId *c;
		CVxidConflict *arr = NULL;
		SET_LOCKTAG_RELATION(tag, MyDatabaseId, relid);
		c = GetLockConflicts(&tag, (LOCKMODE) mode, &count);
		if (count > 0) {
			arr = palloc(count * sizeof(CVxidConflict));
			for (int i = 0; i < count; i++) {
				PGPROC *proc = c[i].procNumber != INVALID_PROC_NUMBER ? ProcNumberGetProc(c[i].procNumber) : NULL;
				arr[i] = (CVxidConflict) {proc != NULL ? proc->pid : 0, (int) c[i].procNumber, c[i].localTransactionId};
			}
		}
		pfree(c);
		*out_items = arr;
		*out_count = count;
	);
}
SiftStatus sift_r3_lock_log_waiting_try(Oid relid, int count, const char *detail, SiftErrBuf *err) {
	CF_TRY(err, ereport(LOG, (errmsg("waiting for %d active writer(s) on %s: %s", count, sift_rel_label(relid), detail))));
}
SiftStatus sift_r3_lock_wait_for_lockers_try(Oid relid, int mode, SiftErrBuf *err) {
	CF_TRY(err,
		LOCKTAG tag;
		SET_LOCKTAG_RELATION(tag, MyDatabaseId, relid);
		WaitForLockers(tag, (LOCKMODE) mode, false);
	);
}
void *sift_r3_lock_evtrig_parsetree(FunctionCallInfo fcinfo, bool *out_ok) {
	*out_ok = CALLED_AS_EVENT_TRIGGER(fcinfo);
	return *out_ok ? ((EventTriggerData *) fcinfo->context)->parsetree : NULL;
}
PG_FUNCTION_INFO_V1(sift_col_build_lock);
void sift_col_prepare_connect(Node *parse) { SIFT_RS_CALL(NULL, sift_rs_col_prepare_connect(parse, &_sift_eb)); }
void sift_col_drain_writers(Oid relid, LOCKMODE mode) { SIFT_RS_CALL(NULL, sift_rs_col_drain_writers(relid, (int) mode, &_sift_eb)); }
Datum sift_col_build_lock(PG_FUNCTION_ARGS) {
	SIFT_RS_CALL(NULL, sift_rs_col_build_lock(fcinfo, &_sift_eb));
	PG_RETURN_NULL();
}
#define J_OF(idx) (sift_col_ops(idx)->journal)
SiftStatus sift_r3_conn_jrnl_on_try(Relation index, bool *out, SiftErrBuf *err) {
	CF_TRY(err, *out = !sift_index_quarantined(index) && J_OF(index)->on(index));
}
SiftStatus sift_r3_conn_jrnl_take_try(Relation heap, Relation index, Snapshot snap, SiftConnStamp *stamp, int *out_why, SiftErrBuf *err) {
	CF_TRY(err, *out_why = (int) J_OF(index)->take(heap, index, snap, stamp));
}
SiftStatus sift_r3_conn_jrnl_vouches_try(Relation heap, Relation index, const SiftConnStamp *stamp, Snapshot snap, int *out_why, SiftErrBuf *err) {
	CF_TRY(err, *out_why = (int) J_OF(index)->vouches(heap, index, stamp, snap));
}
uint32 sift_r3_conn_snap_xmin(Snapshot snap) { return snap->xmin; }
SiftStatus sift_r3_conn_rel_is_f1_index_try(Relation rel, bool *out, SiftErrBuf *err) {
	CF_TRY(err, *out = rel->rd_rel->relkind == RELKIND_INDEX && sift_col_ops(rel)->major != SIFT_FORMAT2_MAJOR);
}
SiftStatus sift_r3_conn_jrnl_inserted_rows_try(Relation heap, Relation index, const SiftConnStamp *from, uint64 *out_rows, SiftErrBuf *err) {
	CF_TRY(err, *out_rows = J_OF(index)->inserted_rows(heap, index, from));
}
SiftStatus sift_r3_conn_jrnl_changed_try(Relation heap, Relation index, const SiftConnStamp *stamp, Snapshot snap, uint32 cap, bool heap_rows, SiftConnKeys *out, int *out_why, SiftErrBuf *err) {
	CF_TRY(err, *out_why = (int) J_OF(index)->changed(heap, index, stamp, snap, cap, heap_rows, out));
}
SiftStatus sift_r3_conn_jrnl_unchanged_try(Relation heap, Relation index, const SiftConnStamp *stamp, Snapshot snap, bool *out_ok, SiftErrBuf *err) {
	CF_TRY(err,
		if (J_OF(index)->unchanged != NULL)
			*out_ok = J_OF(index)->unchanged(heap, index, stamp, snap);
		else {
			MemoryContext cx = AllocSetContextCreate(CurrentMemoryContext, "sift dimension journal", ALLOCSET_SMALL_SIZES);
			MemoryContext old = MemoryContextSwitchTo(cx);
			SiftConnKeys keys = {0};
			*out_ok = sift_jrnl_vouches(heap, index, stamp, snap) == SIFT_CONN_OK &&
					  sift_jrnl_inserted_rows(heap, index, stamp, snap) == 0 &&
					  sift_jrnl_changed(heap, index, stamp, snap, 0, true, &keys) == SIFT_CONN_OK;
			MemoryContextSwitchTo(old);
			MemoryContextDelete(cx);
		}
	);
}
SiftStatus sift_r3_conn_journal_alter_try(Relation heap, Relation index, SiftErrBuf *err) {
	CF_TRY(err, J_OF(index)->alter(heap, index));
}
