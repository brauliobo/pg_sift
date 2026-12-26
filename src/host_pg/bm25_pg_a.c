/*
 * host_pg/bm25_pg_a.c - Thin PG leaf primitives, SQL/worker trampolines, and
 * `r3_pg_*` shims for Wave-32 BM25 Slice A (Rust `r3_bm25_ffi::pg_a`).
 */
#include "host_pg/bm25_pg_a.h"
#include "storage/lock.h"
#include "utils/tuplesort.h"
#include "access/htup_details.h"
#include "access/relscan.h"
#include "access/transam.h"
#include "access/xact.h"
#include "catalog/pg_am_d.h"
#include "catalog/pg_operator_d.h"
#include "catalog/pg_type_d.h"
#include "commands/defrem.h"
#include "nodes/miscnodes.h"
#include "nodes/tidbitmap.h"
#include "pgstat.h"
#include "storage/lmgr.h"
#include "storage/proc.h"
#include "storage/procarray.h"
#include "tsearch/ts_cache.h"
#include "tsearch/ts_public.h"
#include "utils/array.h"
#include "utils/builtins.h"
#include "utils/lsyscache.h"
#include "utils/syscache.h"
#include "utils/typcache.h"
#include "access/detoast.h"
#include "access/toast_compression.h"
#include "utils/fmgroids.h"
#include "utils/numeric.h"
#include "bm25/runs/int.h"
#include "bm25/runs_int.h"
#include "bm25/build/int.h"
#include "bm25/doctext.h"
#include "bm25/estimate.h"
#include "bm25/eval/eval.h"
#include "bm25/facet/f2_facet.h"
#include "bm25/semi_cache.h"
#include "core/bounds.h"
#include "core/cachebudget.h"
#include "core/catname.h"
#include "core/compat.h"
#include "core/dispatch.h"
#include "core/f1/store/store.h"
#include "core/limits.h"
#include "core/maint/maint.h"
#include "core/maint/pacer.h"
#include "core/memtrack.h"
#include "core/meta_peek.h"
#include "core/ops.h"
#include "core/quarantine/quarantine.h"
#include "core/sql/sql.h"
#include "core/subxact.h"
#include "core/visibility/snapkey.h"
#include "bm25/planner/planner.h"

#define RS_SQL_TEXT(fn, rs) \
	Datum fn(PG_FUNCTION_ARGS) { text *_o = NULL; bool _n = false; SIFT_RS_CALL(NULL, rs(fcinfo, &_o, &_n, &_sift_eb)); if (_n) PG_RETURN_NULL(); PG_RETURN_TEXT_P(_o); }
#define RS_SQL_BOOL(fn, call) \
	Datum fn(PG_FUNCTION_ARGS) { bool _h = false; SIFT_RS_CALL(NULL, call); PG_RETURN_BOOL(_h); }
#define RS_SQL_VOID(fn, call) \
	Datum fn(PG_FUNCTION_ARGS) { SIFT_RS_CALL(NULL, call); return (Datum) 0; }
#define RS_SQL_F4(fn, call) \
	Datum fn(PG_FUNCTION_ARGS) { SIFT_RS_CALL(NULL, call); PG_RETURN_FLOAT4(0.0f); }

int			sift_docdir_min_sb = 128;
#ifdef SIFT_TESTING
uint64		sift_semi_cache_hits = 0, sift_facet_f2_hits = 0, sift_facet_f2_fallbacks = 0;
SiftSegCacheStats sift_segcache_stats;
SiftDocDirStats sift_docdir_stats;
SiftFacetStats sift_facet_stats;
int			sift_test_range_pieces = 0, sift_test_build_worker_postings = 0;
#endif

extern SiftStatus sift_rs_bm25a_parse_query(FunctionCallInfo, text **, bool *, SiftErrBuf *);
extern SiftStatus sift_rs_bm25a_field_query(FunctionCallInfo, text **, bool *, SiftErrBuf *);
extern SiftStatus sift_rs_bm25a_match(FunctionCallInfo, bool, bool *, SiftErrBuf *);
extern SiftStatus sift_rs_bm25a_match_any(FunctionCallInfo, bool *, SiftErrBuf *);
extern SiftStatus sift_rs_bm25a_key_equal(FunctionCallInfo, bool *, SiftErrBuf *);
extern SiftStatus sift_rs_bm25a_highlight(FunctionCallInfo, text **, bool *, SiftErrBuf *);
extern SiftStatus sift_rs_bm25a_score_only(FunctionCallInfo, bool, SiftErrBuf *);
extern SiftStatus sift_rs_bm25a_match_support(Node *, Node **, SiftErrBuf *);
extern SiftStatus sift_rs_bm25a_matchsel(FunctionCallInfo, double *, SiftErrBuf *);
extern SiftStatus sift_rs_bm25a_build_info(FunctionCallInfo, SiftErrBuf *);
extern SiftStatus sift_rs_bm25a_facet_counts(FunctionCallInfo, SiftErrBuf *);
extern SiftStatus sift_rs_bm25a_build_worker(dsm_segment *, shm_toc *, SiftErrBuf *);
extern bool sift_rs_bm25a_test_syn_lookup(const char *, const char *, int, const char **, int *);
extern SiftQuery *sift_am_column_query(SiftIndexState *, int, const char *, int);

static SiftCacheKind pg_misc_cache_kinds[4];
static text doctext_unread;

/* ---- r3_pg_* primitives for pg_cache_api.rs & pg_misc_api.rs ---- */

extern uint32 r3_pg_dir_version(Relation i);
extern bool r3_pg_cache_room(Size b);
extern bool r3_pg_cache_commit(void);
extern void r3_pg_cache_free(void *p);
extern void r3_pg_cache_delete_context(MemoryContext cx);
extern MemoryContext r3_pg_cache_create_context(const char *n);
extern MemoryContext r3_pg_cache_create_context_in(MemoryContext p, const char *n);
extern void r3_pg_cache_adopt(MemoryContext cx);
extern void *r3_pg_cache_alloc_aligned_no_oom(MemoryContext cx, Size sz, Size al);
extern void r3_pg_tsort_end(void *s);
extern bool r3_pg_semi_vis_eq(const void *v, void *s);
extern Size r3_pg_semi_vis_bytes(Snapshot s);
extern char *r3_pg_mcxt_strdup(MemoryContext cx, const char *s);
extern SiftStatus r3_pg_tsort_begin_bytea(int kb, void **o, SiftErrBuf *e);
extern SiftStatus r3_pg_tsort_perform(void *s, SiftErrBuf *e);
extern void r3_pg_cache_register_extra(int slot, const char *n, uint64 (*o) (void *), bool (*e1) (void *), void (*ea) (void *), Size (*b) (void *));
extern void r3_pg_eval_estimate_with_errctx(Relation idx, const SiftQuerySrc *srcs, int nq, SiftEstimate *est);
extern int r3_pg_index_key_info(Relation idx, const SiftOptions **oo, const char **ef, const char **rn, const char **an, int cap);
extern SiftStatus r3_pg_tsort_put_bytes(void *sort, const uint8 *raw, Size len, SiftErrBuf *err);
extern SiftStatus r3_pg_tsort_get_bytes(void *sort, uint8 *dst, Size expected_len, bool *ok_out, SiftErrBuf *err);
extern bool r3_pg_semi_snapshot_ok(Snapshot snap, uint64 *xmax_out);
extern void *r3_pg_semi_vis_copy(Snapshot snap, MemoryContext cx, Size xb);
extern void r3_pg_misc_stat_inc(int k);
extern void bm25a_ts_register_hooks(SyscacheCallbackFunction cb, uint64 (*o) (void *), bool (*ev) (void *), Size (*b) (void *));

uint32 r3_pg_dir_version(Relation i) { return sift_dir_version(i); }
bool r3_pg_cache_room(Size b) { return sift_cache_room(b); }
bool r3_pg_cache_commit(void) { return sift_cache_commit(); }
void r3_pg_cache_free(void *p) { sift_cache_free(p); }
void r3_pg_cache_delete_context(MemoryContext cx) { sift_cache_delete_context(cx); }
MemoryContext r3_pg_cache_create_context(const char *n) { return sift_cache_create_context(n); }
MemoryContext r3_pg_cache_create_context_in(MemoryContext p, const char *n) { return sift_cache_create_context_in(p, n); }
void r3_pg_cache_adopt(MemoryContext cx) { sift_cache_adopt(cx); }
void *r3_pg_cache_alloc_aligned_no_oom(MemoryContext cx, Size sz, Size al) { return MemoryContextAllocAligned(cx, sz, al, MCXT_ALLOC_HUGE | MCXT_ALLOC_NO_OOM); }
void r3_pg_tsort_end(void *s) { tuplesort_end((Tuplesortstate *) s); }
bool r3_pg_semi_vis_eq(const void *v, void *s) { return sift_snap_vis_equal((const SiftSnapVisKey *) v, (Snapshot) s); }
Size r3_pg_semi_vis_bytes(Snapshot s) { return sift_snap_vis_bytes(s); }
char *r3_pg_mcxt_strdup(MemoryContext cx, const char *s) { return MemoryContextStrdup(cx, s); }
SiftStatus r3_pg_tsort_begin_bytea(int kb, void **o, SiftErrBuf *e) { PG_TRY_LEAF(e, *o = tuplesort_begin_datum(BYTEAOID, ByteaLessOperator, InvalidOid, false, kb, NULL, TUPLESORT_NONE)); }
SiftStatus r3_pg_tsort_perform(void *s, SiftErrBuf *e) { PG_TRY_LEAF(e, tuplesort_performsort((Tuplesortstate *) s)); }

void r3_pg_cache_register_extra(int slot, const char *n, uint64 (*o) (void *), bool (*e1) (void *), void (*ea) (void *), Size (*b) (void *))
{
	if (slot < 0 || slot >= 4)
		return;
	pg_misc_cache_kinds[slot] = (SiftCacheKind) {n, o, e1, ea, NULL, b, NULL};
	sift_cache_register(&pg_misc_cache_kinds[slot]);
}
void r3_pg_eval_estimate_with_errctx(Relation idx, const SiftQuerySrc *srcs, int nq, SiftEstimate *est)
{
	SiftErrCtx ctx;
	sift_errctx_push(&ctx, RelationGetRelid(idx));
	sift_eval_estimate_src(idx, srcs, nq, est);
	sift_errctx_pop(&ctx);
}
int r3_pg_index_key_info(Relation idx, const SiftOptions **oo, const char **ef, const char **rn, const char **an, int cap)
{
	const SiftOptions *opts = sift_index_options(idx);
	int nkey = IndexRelationGetNumberOfKeyAttributes(idx);
	*oo = opts;
	*ef = sift_options_fields(opts);
	*rn = RelationGetRelationName(idx);
	for (int k = 0; k < Min(nkey, cap); k++)
		an[k] = NameStr(TupleDescAttr(RelationGetDescr(idx), k)->attname);
	return nkey;
}
SiftStatus r3_pg_tsort_put_bytes(void *sort, const uint8 *raw, Size len, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		char buf[VARHDRSZ + 32];
		SET_VARSIZE(buf, VARHDRSZ + len);
		memcpy(VARDATA(buf), raw, len);
		tuplesort_putdatum((Tuplesortstate *) sort, PointerGetDatum(buf), false);
	}
	SIFT_HOST_CATCH();
	return st;
}
SiftStatus r3_pg_tsort_get_bytes(void *sort, uint8 *dst, Size expected_len, bool *ok_out, SiftErrBuf *err)
{
	SiftStatus st;
	*ok_out = false;
	SIFT_HOST_TRY(err, st)
	{
		Datum val;
		bool isnull;
		if (tuplesort_getdatum((Tuplesortstate *) sort, true, false, &val, &isnull, NULL))
		{
			memcpy(dst, VARDATA_ANY(DatumGetPointer(val)), expected_len);
			*ok_out = true;
		}
	}
	SIFT_HOST_CATCH();
	return st;
}
bool r3_pg_semi_snapshot_ok(Snapshot snap, uint64 *xmax_out)
{
	if (snap->snapshot_type != SNAPSHOT_MVCC || snap->suboverflowed || snap->takenDuringRecovery ||
		IsolationIsSerializable() || TransactionIdIsValid(GetTopTransactionIdIfAny()) || TransactionIdIsValid(GetCurrentTransactionIdIfAny()))
		return false;
	*xmax_out = U64FromFullTransactionId(FullTransactionIdFromAllowableAt(ReadNextFullTransactionId(), snap->xmax));
	return true;
}
void *r3_pg_semi_vis_copy(Snapshot snap, MemoryContext cx, Size xb)
{
	SiftSnapVisKey *vis = MemoryContextAlloc(cx, sizeof(SiftSnapVisKey));
	*vis = sift_snap_vis_copy(snap, xb ? MemoryContextAlloc(cx, xb) : NULL);
	return vis;
}
void r3_pg_misc_stat_inc(int k)
{
#ifdef SIFT_TESTING
	if (k == 0)
		sift_semi_cache_hits++;
	else if (k == 1)
		sift_segcache_stats.evicted++;
	else if (k == 2)
		sift_segcache_stats.refused++;
	else if (k == 3)
		sift_docdir_stats.hits++;
	else if (k == 4)
		sift_docdir_stats.loads++;
#else
	(void) k;
#endif
}

/* ---- Thin dlsym / SQL / helper trampolines ---- */

PGDLLEXPORT void sift_build_worker(dsm_segment *seg, shm_toc *toc);
void sift_build_worker(dsm_segment *seg, shm_toc *toc) { SIFT_RS_CALL(NULL, sift_rs_bm25a_build_worker(seg, toc, &_sift_eb)); }
SiftSpoolArena *sift_build_spool_arena(SiftBuildShared *sh) { return sh->spool_offset ? (SiftSpoolArena *) ((char *) sh + sh->spool_offset) : NULL; }
int64 sift_attr_datum(Oid t, Datum d) { return t == BOOLOID ? (DatumGetBool(d) ? 1 : 0) : t == INT2OID ? DatumGetInt16(d) : (t == INT4OID || t == DATEOID) ? DatumGetInt32(d) : DatumGetInt64(d); }
Datum sift_attr_to_datum(Oid t, int64 v) { return t == BOOLOID ? BoolGetDatum(v != 0) : t == INT2OID ? Int16GetDatum(v) : (t == INT4OID || t == DATEOID) ? Int32GetDatum(v) : Int64GetDatum(v); }
RS_SQL_TEXT(sift_parse_query, sift_rs_bm25a_parse_query)
RS_SQL_TEXT(sift_field_query, sift_rs_bm25a_field_query)
RS_SQL_TEXT(sift_highlight, sift_rs_bm25a_highlight)
RS_SQL_BOOL(sift_match, sift_rs_bm25a_match(fcinfo, false, &_h, &_sift_eb))
RS_SQL_BOOL(sift_match_idx, sift_rs_bm25a_match(fcinfo, true, &_h, &_sift_eb))
PG_FUNCTION_INFO_V1(sift_match_any);
RS_SQL_BOOL(sift_match_any, sift_rs_bm25a_match_any(fcinfo, &_h, &_sift_eb))
PG_FUNCTION_INFO_V1(sift_key_equal);
RS_SQL_BOOL(sift_key_equal, sift_rs_bm25a_key_equal(fcinfo, &_h, &_sift_eb))
Datum sift_version(PG_FUNCTION_ARGS) { PG_RETURN_TEXT_P(cstring_to_text(SIFT_MODULE_VERSION)); }
RS_SQL_F4(sift_score, sift_rs_bm25a_score_only(fcinfo, false, &_sift_eb))
RS_SQL_F4(sift_max_score, sift_rs_bm25a_score_only(fcinfo, true, &_sift_eb))
RS_SQL_VOID(sift_build_info, sift_rs_bm25a_build_info(fcinfo, &_sift_eb))
RS_SQL_VOID(sift_facet_counts, sift_rs_bm25a_facet_counts(fcinfo, &_sift_eb))
Datum sift_match_support(PG_FUNCTION_ARGS)
{
	Node *r = NULL;
	SIFT_RS_CALL(NULL, sift_rs_bm25a_match_support((Node *) PG_GETARG_POINTER(0), &r, &_sift_eb));
	PG_RETURN_POINTER(r);
}
Datum sift_matchsel(PG_FUNCTION_ARGS)
{
	double s = 0.05;
	SIFT_RS_CALL(NULL, sift_rs_bm25a_matchsel(fcinfo, &s, &_sift_eb));
	PG_RETURN_FLOAT8(s);
}
#ifdef SIFT_TESTING
PG_FUNCTION_INFO_V1(sift_test_syn_init);
PG_FUNCTION_INFO_V1(sift_test_syn_lexize);
typedef struct SynDict
{
	char *map;
	bool filter;
} SynDict;
Datum sift_test_syn_init(PG_FUNCTION_ARGS)
{
	SynDict *d = palloc0(sizeof(SynDict));
	foreach_ptr(DefElem, e, (List *) PG_GETARG_POINTER(0))
	{
		if (strcmp(e->defname, "map") == 0)
			d->map = defGetString(e);
		else if (strcmp(e->defname, "filter") == 0)
			d->filter = defGetBoolean(e);
		else
			ereport(ERROR, (errcode(ERRCODE_INVALID_PARAMETER_VALUE), errmsg("unrecognized synonym parameter: \"%s\"", e->defname)));
	}
	PG_RETURN_POINTER(d);
}
Datum sift_test_syn_lexize(PG_FUNCTION_ARGS)
{
	SynDict *d = (SynDict *) PG_GETARG_POINTER(0);
	const char *val = NULL;
	int vlen = 0;
	if (sift_rs_bm25a_test_syn_lookup(d->map, (const char *) PG_GETARG_POINTER(1), PG_GETARG_INT32(2), &val, &vlen))
	{
		TSLexeme *res = palloc0(2 * sizeof(TSLexeme));
		res[0].lexeme = pnstrdup(val, vlen);
		res[0].flags = d->filter ? TSL_FILTER : 0;
		PG_RETURN_POINTER(res);
	}
	PG_RETURN_POINTER(NULL);
}
#endif

SiftStatus bm25a_call_try(void (*cb) (void *), void *ctx, SiftErrBuf *e) { PG_TRY_LEAF(e, cb(ctx)); }
SiftStatus bm25a_rs_own_try(MemoryContext cx, void *p, void (*d) (void *), void **o, SiftErrBuf *e) { PG_TRY_LEAF(e, *o = sift_rs_own(cx, p, d)); }
void bm25a_ts_register_hooks(SyscacheCallbackFunction cb, uint64 (*o) (void *), bool (*ev) (void *), Size (*b) (void *))
{
	(void) sift_cache_create_context("sift cache stem memos");
	r3_pg_cache_register_extra(3, "bm25_analyze_ts", o, ev, NULL, b);
	sift_syscache_register(TSCONFIGOID, cb, (Datum) 0);
	sift_syscache_register(TSCONFIGMAP, cb, (Datum) 0);
	sift_syscache_register(TSDICTOID, cb, (Datum) 0);
	sift_syscache_register(TSPARSEROID, cb, (Datum) 0);
	sift_syscache_register(NAMESPACEOID, cb, (Datum) 0);
}
SiftStatus bm25a_run_in_subxact_try(void (*cb) (void *), void *arg, bool *had_err, SiftErrBuf *e)
{
	SiftStatus st;
	SIFT_HOST_TRY(e, st)
	{
		ErrorData *ed = sift_run_in_subxact(cb, arg, NULL, NULL, 0);
		*had_err = (ed != NULL);
		if (ed != NULL)
			FreeErrorData(ed);
	}
	SIFT_HOST_CATCH();
	return st;
}

/* ---- Flat SIFT_HOST_TRY leaf dispatchers: sys, doc, uniq, funcs ---- */

SiftStatus bm25a_leaf_sys(int op, Bm25aCall *a, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		if (op == 4)
			a->p[2] = a->b[0] ? sift_mem_allocset_create(a->p[0], a->p[1]) : AllocSetContextCreateInternal(a->p[0], a->p[1], ALLOCSET_SMALL_SIZES);
		else if (op == 13)
		{
			static const int cs[] = {ERRCODE_INTERNAL_ERROR, ERRCODE_FEATURE_NOT_SUPPORTED, ERRCODE_INVALID_PARAMETER_VALUE, ERRCODE_PROGRAM_LIMIT_EXCEEDED, ERRCODE_NULL_VALUE_NOT_ALLOWED, ERRCODE_INSUFFICIENT_RESOURCES};
			int c = (a->i[0] >= 0 && a->i[0] < (int64) lengthof(cs)) ? cs[a->i[0]] : ERRCODE_INTERNAL_ERROR;
			ereport(ERROR, (errcode(c), errmsg("%s", (const char *) a->p[0]), a->p[1] ? errdetail("%s", (const char *) a->p[1]) : 0, a->p[2] ? errhint("%s", (const char *) a->p[2]) : 0));
		}
		else if (op == 17)
			a->u[0] = a->i[0] == 1 ? sift_limit(term_tf, a->u[0]) : a->i[0] == 2 ? sift_limit(doc_length, a->u[0]) : a->i[0] == 3 ? sift_limit(boost, a->u[0]) : a->i[0] == 4 ? sift_limit(doc_terms, a->u[0]) : a->i[0] == 5 ? sift_limit(max_segments, a->u[0]) : a->i[0] == 6 ? sift_limit(cscan_limit_hint, a->u[0]) : a->i[0] == 7 ? sift_limit(semi_set, a->u[0]) : a->i[0] == 8 ? sift_limit(term_bytes, a->u[0]) : a->i[0] == 9 ? sift_limit(bm25_facet_chunk_sbs, a->u[0]) : a->i[0] == 10 ? sift_limit_or(bm25_facet_sort_kb, a->u[0]) : a->u[0];
		else if (op == 21)
#ifdef SIFT_TESTING
			a->i[0] = a->i[0] == 1 ? sift_test_no_heap_positions : a->i[0] == 2 ? sift_test_range_bytes : a->i[0] == 3 ? sift_test_segfmt : a->i[0] == 4 ? sift_test_fail_merge : a->i[0] == 5 ? sift_test_fail_who : a->i[0] == 6 ? sift_test_create_format1 : a->i[0] == 7 ? sift_test_page_text : a->i[0] == 8 ? 1 : 0;
#else
			a->i[0] = 0;
#endif
		else if (op == 23)
		{
			static const int v[] = {0, sift_resource_id(bm25_unique_probe, seen_generations_visits, count), sift_resource_id(bm25_unique_probe, candidates_visits, count), sift_resource_id(bm25_build_partition, ranges_write_visits, count), sift_resource_id(bm25_facet_reduce, facet_results_visits, count), sift_resource_id(bm25_facet_reduce, count_forward_visits, count), sift_resource_id(bm25_facet_reduce, count_dict_visits, count), sift_resource_id(bm25_facet_reduce, open_streams_visits, count), sift_resource_id(bm25_facet_reduce, flush_counts_visits, count), sift_resource_id(bm25_facet_reduce, read_buffer_visits, count), sift_resource_id(bm25_facet_reduce, facet_buffer_count_visits, count), sift_resource_id(bm25_facet_reduce, load_pending_visits, count), sift_resource_id(bm25_facet_reduce, begin_sort_visits, count), sift_resource_id(bm25_facet_reduce, facet_begin_visits, count), sift_resource_id(bm25_facet_reduce, fold_visits, count), sift_resource_id(bm25_facet_reduce, facet_finish_visits, count)};
			if (a->i[0] >= 1 && a->i[0] < (int64) lengthof(v))
				sift_phase_visit(v[a->i[0]]);
		}
		else if (op == 24 && a->i[0] == 5)
			TEST_PHASE_GATE(SIFT_TEST_PHASE_BM25_ATTR_SOURCE);
		else if (op == 25)
			a->p[1] = (void *) RelationGetRelationName((Relation) a->p[0]);
		else if (op == 27)
		{
			Relation r = a->p[0];
			Bm25aIndexInfo *o = a->p[1];
			memset(o, 0, sizeof(*o));
			o->relid = RelationGetRelid(r);
			o->relkind = (uint8) r->rd_rel->relkind;
			if (r->rd_index != NULL)
			{
				const SiftOptions *opt = r->rd_rel->relam ? sift_index_options(r) : NULL;
				*o = (Bm25aIndexInfo) {RelationGetRelid(r), r->rd_index->indrelid, IndexRelationGetNumberOfKeyAttributes(r), IndexRelationGetNumberOfAttributes(r), r->rd_index->indisunique, r->rd_index->indnullsnotdistinct, r->rd_index->indisvalid, r->rd_index->indisready, r->rd_indextuple ? !heap_attisnull(r->rd_indextuple, Anum_pg_index_indpred, NULL) : false, r->rd_rel->relam ? r->rd_rel->relam == sift_catalog()->am : false, (uint8) r->rd_rel->relkind, opt ? opt->positions : false, opt ? opt->analyzer : 0, opt ? opt->build_segments : 0, opt ? (float4) opt->k1 : 0, opt ? (float4) opt->b : 0};
			}
		}
		else if (op == 29)
			a->p[0] = table_open(a->b[0] ? sift_rel_must_exist((Oid) a->u[0]) : (Oid) a->u[0], AccessShareLock);
		else if (op == 33)
		{
			a->p[1] = VARDATA_ANY((text *) a->p[0]);
			a->i[0] = VARSIZE_ANY_EXHDR((text *) a->p[0]);
		}
		else if (op == 34)
			a->p[0] = DatumGetTextPP((Datum) a->u[0]);
		else if (op == 35)
		{
			text *t = a->p[0] ? cstring_to_text_with_len(a->p[0], (int) a->i[0]) : palloc(VARHDRSZ + (Size) a->i[0]);
			if (!a->p[0])
				SET_VARSIZE(t, VARHDRSZ + (Size) a->i[0]);
			a->p[1] = t;
		}
		else if (op == 50)
		{
			IndexScanDesc sc = RelationGetIndexScan(a->p[0], (int) a->i[0], (int) a->i[1]);
			sc->opaque = a->p[1];
			a->p[2] = sc;
		}
		else if (op == 51)
			a->p[1] = ((IndexScanDesc) a->p[0])->opaque;
		else if (op == 52 && a->p[1] != NULL && ((IndexScanDesc) a->p[0])->numberOfKeys > 0)
			memcpy(((IndexScanDesc) a->p[0])->keyData, a->p[1], ((IndexScanDesc) a->p[0])->numberOfKeys * sizeof(ScanKeyData));
		else if (op == 53)
		{
			IndexScanDesc sc = a->p[0];
			a->p[1] = sc->indexRelation;
			a->p[2] = sc->heapRelation;
			a->p[3] = sc->keyData;
			a->i[0] = sc->numberOfKeys;
		}
		else if (op == 54)
		{
			const ScanKeyData *k = &((const ScanKeyData *) a->p[0])[a->i[0]];
			*(Bm25aScanKey *) a->p[1] = (Bm25aScanKey) {k->sk_attno, k->sk_strategy, (k->sk_flags & SK_ISNULL) != 0, k->sk_argument};
		}
		else if (op == 55)
		{
			ItemPointerSet(&((IndexScanDesc) a->p[0])->xs_heaptid, (BlockNumber) a->u[0], (OffsetNumber) a->u[1]);
			((IndexScanDesc) a->p[0])->xs_recheck = false;
		}
		else if (op == 56)
		{
			ItemPointerData tids[MaxHeapTuplesPerPage];
			const uint16 *os = a->p[1];
			for (int i = 0; i < (int) a->i[0]; i++)
				ItemPointerSet(&tids[i], (BlockNumber) a->u[0], os[i]);
			tbm_add_tuples(a->p[0], tids, (int) a->i[0], a->b[0]);
		}
		else if (op == 58)
		{
			IndexScanDesc sc = a->p[0];
			SiftErrCtx *ec = MemoryContextAlloc(a->p[1], sizeof(SiftErrCtx));
			SiftIndexState *is = sift_state_open(sc->indexRelation, a->p[1]);
			sift_quarantine_net(sc->indexRelation, is->dir->meta.flags);
			sift_errctx_push(ec, RelationGetRelid(sc->indexRelation));
			sift_count_search(sc);
			pgstat_count_index_scan(sc->indexRelation);
			a->p[2] = is;
			a->p[3] = ec;
		}
		else if (op == 59)
		{
			if (a->p[0] != NULL)
				sift_state_close(a->p[0]);
			if (a->p[1] != NULL)
				sift_errctx_pop(a->p[1]);
			sift_pacer_note_foreground(a->i[0]);
		}
		else if (op == 60)
		{
			text *q = DatumGetTextPP((Datum) a->u[0]);
			a->p[1] = a->b[0] ? sift_am_column_query(a->p[0], (int) a->i[0], VARDATA_ANY(q), VARSIZE_ANY_EXHDR(q)) : sift_state_query(a->p[0], VARDATA_ANY(q), VARSIZE_ANY_EXHDR(q));
		}
		else if (op == 64)
		{
			ErrorSaveContext esc = {T_ErrorSaveContext};
			Datum d = 0;
			a->b[0] = DirectInputFunctionCallSafe(regconfigin, a->p[0], InvalidOid, -1, (Node *) &esc, &d);
			a->u[0] = a->b[0] ? DatumGetObjectId(d) : InvalidOid;
		}
		else if (op == 65)
			a->i[0] = lookup_ts_config_cache((Oid) a->u[0])->lenmap;
		else if (op == 66)
		{
			TSConfigCacheEntry *c = lookup_ts_config_cache((Oid) a->u[0]);
			a->i[1] = (int) a->i[0] < c->lenmap ? c->map[a->i[0]].len : 0;
		}
		else if (op == 67)
		{
			TSConfigCacheEntry *c = lookup_ts_config_cache((Oid) a->u[0]);
			TSDictionaryCacheEntry *d = lookup_ts_dictionary_cache(c->map[a->i[0]].dictIds[a->i[1]]);
			DictSubState ds = {false, false, NULL};
			TSLexeme *r = (TSLexeme *) DatumGetPointer(FunctionCall4(&d->lexize, PointerGetDatum(d->dictData), PointerGetDatum(a->p[0]), Int32GetDatum((int) a->i[2]), PointerGetDatum(&ds)));
			Bm25aLexRes *ro = a->p[2];
			*ro = (Bm25aLexRes) {0, 0};
			if (r != NULL)
			{
				int l = r->lexeme ? (int) strlen(r->lexeme) : -1;
				if (l < 0)
					ro->status = 1;
				else
				{
					memcpy(a->p[1], r->lexeme, Min(l, (int) a->i[3]));
					*ro = (Bm25aLexRes) {(r->flags & TSL_FILTER) ? 2 : 3, l};
				}
				for (TSLexeme *x = r; x->lexeme; x++)
					pfree(x->lexeme);
				pfree(r);
			}
		}
	}
	SIFT_HOST_CATCH();
	return st;
}

SiftStatus bm25a_leaf_doc(int op, Bm25aCall *a, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		if (op == 0)
		{
			Relation idx = a->p[0];
			SiftDocKeys *k = a->p[1];
			k->index = idx;
			for (int i = 0; i < IndexRelationGetNumberOfKeyAttributes(idx); i++)
			{
				Oid t = TupleDescAttr(RelationGetDescr(idx), i)->atttypid;
				k->out[i].fn_oid = InvalidOid;
				if (t != TEXTOID && t != VARCHAROID)
				{
					Oid of;
					bool iv;
					getTypeOutputInfo(t, &of, &iv);
					fmgr_info_cxt(of, &k->out[i], a->p[2]);
				}
				if (a->b[0])
				{
					TypeCacheEntry *tc = lookup_type_cache(t, TYPECACHE_HASH_EXTENDED_PROC_FINFO);
					k->hash[i].fn_oid = InvalidOid;
					if (OidIsValid(tc->hash_extended_proc))
						fmgr_info_copy(&k->hash[i], &tc->hash_extended_proc_finfo, a->p[2]);
				}
			}
		}
		else if (op == 1)
			a->p[1] = ((SiftDocKeys *) a->p[0])->index;
		else if (op == 2)
		{
			SiftDocKeys *k = a->p[0];
			if (!OidIsValid(k->out[a->i[0]].fn_oid))
				a->p[1] = DatumGetTextPP((Datum) a->u[0]);
			else
			{
				char *s = OutputFunctionCall(&k->out[a->i[0]], (Datum) a->u[0]);
				a->p[1] = cstring_to_text(s);
				pfree(s);
			}
		}
		else if (op == 3)
		{
			IndexInfo *ii = a->p[1];
			if (ii->ii_Expressions == NIL)
				for (int i = 0; i < ii->ii_NumIndexKeyAttrs; i++)
					((Datum *) a->p[4])[i] = sift_tbl_slot_getattr(a->p[0], a->p[2], ii->ii_IndexAttrNumbers[i], &((bool *) a->p[5])[i]);
			else
			{
				GetPerTupleExprContext((EState *) a->p[3])->ecxt_scantuple = a->p[2];
				FormIndexDatum(ii, a->p[2], a->p[3], a->p[4], a->p[5]);
			}
		}
		else if (op == 4)
		{
			SiftDocKeys *k = a->p[0];
			int c = (int) a->i[0];
			if (!OidIsValid(k->hash[c].fn_oid))
				ereport(ERROR, (errcode(ERRCODE_UNDEFINED_FUNCTION), errmsg("could not identify a hash function for type %s", format_type_be(TupleDescAttr(RelationGetDescr(k->index), c)->atttypid)), errhint("A UNIQUE sift index needs key columns of types that have a hash operator class.")));
			a->u[2] = DatumGetUInt64(FunctionCall2Coll(&k->hash[c], k->index->rd_indcollation[c], (Datum) a->u[0], UInt64GetDatum(a->u[1])));
		}
		else if (op == 6)
		{
			ArrayType *arr = DatumGetArrayTypeP((Datum) a->u[0]);
			Oid et = ARR_ELEMTYPE(arr);
			int16 l;
			bool bv;
			char al;
			Datum *es;
			bool *ns;
			int n;
			get_typlenbyvalalign(et, &l, &bv, &al);
			deconstruct_array(arr, et, l, bv, al, &es, &ns, &n);
			a->u[1] = et;
			a->p[0] = es;
			a->p[1] = ns;
			a->i[0] = n;
		}
		else if (op == 7)
		{
			Relation idx = a->p[0];
			int nk = IndexRelationGetNumberOfKeyAttributes(idx), nc = Min(IndexRelationGetNumberOfAttributes(idx) - nk, SIFT_ATTR_MAXCOLS);
			a->i[0] = nk;
			a->i[1] = nc;
			for (int c = 0; c < nc; c++)
			{
				((Oid *) a->p[1])[c] = TupleDescAttr(RelationGetDescr(idx), nk + c)->atttypid;
				((AttrNumber *) a->p[2])[c] = idx->rd_index->indkey.values[nk + c];
			}
		}
		else if (op == 8)
		{
			Relation idx = sift_wt_index(a->p[0]);
			int nk = IndexRelationGetNumberOfKeyAttributes(idx), nc = Min(IndexRelationGetNumberOfAttributes(idx) - nk, SIFT_ATTR_MAXCOLS);
			a->i[0] = nc;
			if (nc > 0)
			{
				Relation h = table_open(idx->rd_index->indrelid, AccessShareLock);
				TupleTableSlot *sl = NULL;
				if (h->rd_rel->relam != HEAP_TABLE_AM_OID)
				{
					MemoryContext old = MemoryContextSwitchTo(a->p[1]);
					sl = table_slot_create(h, NULL);
					MemoryContextSwitchTo(old);
				}
				for (int c = 0; c < nc; c++)
				{
					AttrNumber an = idx->rd_index->indkey.values[nk + c];
					((AttrNumber *) a->p[2])[c] = an;
					((Oid *) a->p[3])[c] = TupleDescAttr(RelationGetDescr(h), an - 1)->atttypid;
				}
				a->p[4] = h;
				a->p[5] = sl;
			}
		}
		else if (op == 9 || op == 10)
		{
			Relation h = a->p[0];
			const OffsetNumber *offs = a->p[1];
			const AttrNumber *an = a->p[2];
			const Oid *ty = a->p[3];
			const bool *il = a->p[4];
			int64 *vals = a->p[5];
			uint8 *so = a->p[6];
			int n = (int) a->i[0], nc = (int) a->i[1];
			BlockNumber blk = (BlockNumber) a->u[0];
			Buffer buf = op == 9 && blk < RelationGetNumberOfBlocks(h) ? ReadBuffer(h, blk) : InvalidBuffer;
			Page pg = NULL;
			OffsetNumber maxoff = 0;
			memset(so, SIFT_AV_UNKNOWN, (Size) n * nc);
			if (buf != InvalidBuffer)
			{
				LockBuffer(buf, BUFFER_LOCK_SHARE);
				pg = BufferGetPage(buf);
				maxoff = PageGetMaxOffsetNumber(pg);
			}
			for (int i = 0; i < n; i++)
			{
				HeapTupleData tup;
				ItemPointerData tid;
				if (op == 9)
				{
					OffsetNumber off = offs[i];
					ItemId lp;
					if (buf == InvalidBuffer || off > maxoff)
						continue;
					lp = PageGetItemId(pg, off);
					if (ItemIdIsRedirected(lp))
					{
						off = ItemIdGetRedirect(lp);
						if (off > maxoff)
							continue;
						lp = PageGetItemId(pg, off);
					}
					if (!ItemIdIsNormal(lp))
						continue;
					tup.t_data = (HeapTupleHeader) PageGetItem(pg, lp);
					tup.t_len = ItemIdGetLength(lp);
					tup.t_tableOid = RelationGetRelid(h);
					ItemPointerSet(&tup.t_self, blk, off);
				}
				else
				{
					ItemPointerSet(&tid, blk, offs[i]);
					if (!table_tuple_fetch_row_version(h, &tid, SnapshotAny, a->p[7]))
						continue;
				}
				for (int c = 0; c < nc; c++)
				{
					bool isn;
					Datum d;
					if (!il[c])
						continue;
					d = op == 9 ? heap_getattr(&tup, an[c], RelationGetDescr(h), &isn) : slot_getattr(a->p[7], an[c], &isn);
					vals[c * n + i] = isn ? 0 : sift_attr_datum(ty[c], d);
					so[c * n + i] = isn ? SIFT_AV_NULL : SIFT_AV_VALUE;
				}
			}
			if (buf != InvalidBuffer)
				UnlockReleaseBuffer(buf);
		}
		else if (op == 11)
		{
			if (a->p[1] != NULL)
				ExecDropSingleTupleTableSlot(a->p[1]);
			table_close(a->p[0], AccessShareLock);
		}
		else if (op == 12)
		{
			Datum v;
			bool isn;
			a->b[0] = tuplesort_getdatum(((DocCursor *) a->p[0])->sort, true, false, &v, &isn, NULL);
			if (a->b[0])
			{
				a->p[1] = VARDATA_ANY(DatumGetPointer(v));
				a->u[0] = VARSIZE_ANY_EXHDR(DatumGetPointer(v));
			}
		}
		else if (op == 17)
			a->b[0] = sift_tbl_is_table(a->p[0]) && sift_tbl_ops(a->p[0])->stages_rows;
		else if (op == 18)
		{
			LOCKTAG tag;
			SET_LOCKTAG_RELATION(tag, MyDatabaseId, (Oid) a->u[0]);
			a->b[1] = false;
			for (VirtualTransactionId *v = GetLockConflicts(&tag, ShareLock, NULL); VirtualTransactionIdIsValid(*v); v++)
				if (TransactionIdIsValid(ProcNumberGetProc(v->procNumber)->xid))
				{
					a->b[1] = true;
					if (a->b[0])
						VirtualXactLock(*v, true);
				}
		}
		else if (op == 19)
		{
			Relation idx = a->p[0];
			DocText *d = palloc0(sizeof(DocText));
			SIFT_TEST_GATE(sift_test_worker_gate && MyBackendType == B_BG_WORKER, 7);
			d->index = idx;
			d->heap = table_open(idx->rd_index->indrelid, AccessShareLock);
			d->info = BuildIndexInfo(idx);
			d->estate = CreateExecutorState();
			d->slot = table_slot_create(d->heap, NULL);
			d->fetch = sift_table_index_fetch_begin(d->heap);
			d->an = sift_analyzer_create(a->p[1], CurrentMemoryContext);
			sift_analyzer_set_positions(d->an, true);
			sift_bm25_doc_keys(idx, &d->keys, CurrentMemoryContext);
			d->nblocks = sift_vis_nblocks(d->heap);
			d->settle = a->b[0] && sift_tbl_is_table(d->heap) && sift_tbl_ops(d->heap)->stages_rows && !TransactionIdIsValid(GetTopTransactionIdIfAny());
			if (a->b[1] && idx->rd_index->indnkeyatts == 1 && sift_tbl_is_table(d->heap) && sift_tbl_ops(d->heap)->fetch_order != NULL)
			{
				d->wcx = sift_mem_allocset_create(CurrentMemoryContext, "sift doctext window");
				d->wkey = palloc(16384 * sizeof(SiftKey));
				d->wtext = palloc(16384 * sizeof(text *));
				d->wukey = palloc(16384 * sizeof(uint64));
				d->whas_ukey = palloc(16384 * sizeof(bool));
				d->wmax = 256;
			}
			a->p[2] = d;
		}
		else if (op == 20)
		{
			DocText *d = a->p[0];
			if (d->snapshot)
				PopActiveSnapshot();
			table_index_fetch_end(d->fetch);
			if (d->wcx != NULL)
				MemoryContextDelete(d->wcx);
			ExecDropSingleTupleTableSlot(d->slot);
			FreeExecutorState(d->estate);
			table_close(d->heap, AccessShareLock);
		}
		else if (op == 21 || op == 22)
		{
			DocText *d = a->p[0];
			Bm25aDocTextState *s = a->p[1];
			if (op == 21)
				*s = (Bm25aDocTextState) {d->snapshot, d->batch_left, d->nblocks, d->settle, d->wcx != NULL, d->nwin, d->wpos, d->wmax};
			else
			{
				d->snapshot = s->snapshot;
				d->batch_left = s->batch_left;
				d->nblocks = s->nblocks;
				d->settle = s->settle;
				d->nwin = s->nwin;
				d->wpos = s->wpos;
				d->wmax = s->wmax;
			}
		}
		else if (op == 23)
		{
			if (a->b[0])
				PopActiveSnapshot();
			PushActiveSnapshot(GetTransactionSnapshot());
		}
		else if (op == 24)
		{
			DocText *d = a->p[0];
			ItemPointerData tid;
			bool ag = false, ad = false;
			ItemPointerSet(&tid, (BlockNumber) a->u[0], (OffsetNumber) a->u[1]);
			a->b[0] = (BlockNumber) a->u[0] < d->nblocks && table_index_fetch_tuple(d->fetch, &tid, SnapshotAny, d->slot, &ag, &ad);
		}
		else if (op == 25)
			a->p[1] = ((DocText *) a->p[0])->heap;
		else if (op == 26)
		{
			DocText *d = a->p[0];
			ResetPerTupleExprContext(d->estate);
			GetPerTupleExprContext(d->estate)->ecxt_scantuple = d->slot;
			FormIndexDatum(d->info, d->slot, d->estate, a->p[1], a->p[2]);
			a->p[3] = GetPerTupleMemoryContext(d->estate);
			a->p[4] = &d->keys;
			a->p[5] = d->an;
		}
		else if (op == 27)
			MemoryContextReset(((DocText *) a->p[0])->wcx);
		else if (op == 28)
		{
			ItemPointerData tid;
			ItemPointerSet(&tid, (BlockNumber) a->u[0], (OffsetNumber) a->u[1]);
			a->u[2] = sift_tbl_fetch_order(((DocText *) a->p[0])->fetch, &tid);
		}
		else if (op == 29)
			((DocText *) a->p[0])->wkey[a->u[0]] = a->u[1];
		else if (op == 30)
			a->u[1] = ((DocText *) a->p[0])->wkey[a->u[0]];
		else if (op == 31)
		{
			DocText *d = a->p[0];
			uint32 idx = (uint32) a->u[0];
			a->u[2] = 0;
			if (a->b[0])
				d->wtext[idx] = &doctext_unread;
			else
			{
				text *t = a->p[1];
				d->wukey[idx] = a->u[1];
				d->whas_ukey[idx] = a->b[1];
				d->wtext[idx] = t ? MemoryContextAlloc(d->wcx, VARSIZE_ANY(t)) : NULL;
				if (t)
				{
					memcpy(d->wtext[idx], t, VARSIZE_ANY(t));
					a->u[2] = VARSIZE_ANY(t);
				}
			}
		}
		else if (op == 32)
		{
			DocText *d = a->p[0];
			uint32 idx = (uint32) a->u[0];
			a->b[0] = d->wtext[idx] == &doctext_unread;
			a->p[1] = a->b[0] ? NULL : d->wtext[idx];
			a->u[1] = d->wukey[idx];
			a->b[1] = d->whas_ukey[idx];
			a->p[2] = d->an;
		}
	}
	SIFT_HOST_CATCH();
	return st;
}


SiftStatus bm25a_leaf_extract(int op, Bm25aCall *a, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		if (op == 0)
		{
			struct varlena *t = (struct varlena *) DatumGetPointer((Datum) a->u[0]);
			Bm25aVarlenaInfo *o = a->p[0];
			memset(o, 0, sizeof(*o));
			o->codec = -1;
			if (VARATT_IS_EXTERNAL_INDIRECT(t))
			{
				struct varatt_indirect ind;
				VARATT_EXTERNAL_GET_POINTER(ind, t);
				t = ind.pointer;
			}
			o->raw_size = toast_raw_datum_size(PointerGetDatum(t)) - VARHDRSZ;
			if (VARATT_IS_EXTERNAL_ONDISK(t))
			{
				struct varatt_external te;
				VARATT_EXTERNAL_GET_POINTER(te, t);
				o->kind = 2;
				o->toast_relid = te.va_toastrelid;
				o->toast_valueid = te.va_valueid;
				o->ext_size = VARATT_EXTERNAL_GET_EXTSIZE(te);
				if (VARATT_EXTERNAL_IS_COMPRESSED(te))
					o->codec = VARATT_EXTERNAL_GET_COMPRESS_METHOD(te);
			}
			else if (VARATT_IS_COMPRESSED(t))
			{
				o->kind = 1;
				o->data_ptr = (const uint8 *) VARDATA_4B_C(t);
				o->data_len = VARSIZE(t) - VARHDRSZ - sizeof(uint32);
				o->codec = VARDATA_COMPRESSED_GET_COMPRESS_METHOD(t);
			}
			else
				o->data_ptr = (const uint8 *) VARDATA_ANY(t);
		}
		else if (op == 1)
		{
			table_relation_fetch_toast_slice(a->p[0], (Oid) a->u[0], (int) a->i[0], (int) a->i[1], (int) a->i[2], a->p[1]);
			memcpy(a->p[2], VARDATA((struct varlena *) a->p[1]), (int) a->i[2]);
		}
		else if (op == 4)
		{
			SIFT_INVARIANT(BufFileSeek(a->p[0], 0, a->i[0], SEEK_SET) == 0, "sift: could not seek in build text");
			BufFileReadExact(a->p[0], a->p[1], (int) a->i[1]);
		}
		else if (op == 6)
		{
			Oid fn = ((const SiftDocKeys *) a->p[0])->out[a->i[0]].fn_oid;
			a->i[1] = (!OidIsValid(fn) || fn == F_TEXTOUT || fn == F_VARCHAROUT) ? 0 : fn == F_JSONB_OUT ? 1 : fn == F_TSVECTOROUT ? 2 : 3;
		}
		else if (op == 7)
		{
			Numeric num = palloc((int) a->i[0]);
			memcpy(num, a->p[0], (int) a->i[0]);
			a->p[1] = DatumGetCString(DirectFunctionCall1(numeric_out, NumericGetDatum(num)));
			pfree(num);
		}
		else if (op == 8)
		{
			MemoryContext sc = AllocSetContextCreate(CurrentMemoryContext, "sift build key output", ALLOCSET_SMALL_SIZES);
			MemoryContext old = MemoryContextSwitchTo(sc);
			char *s = OutputFunctionCall(&((SiftDocKeys *) a->p[0])->out[a->i[0]], (Datum) a->u[0]);
			a->u[1] = GetMemoryChunkSpace(s);
			MemoryContextSwitchTo(old);
			a->p[1] = s;
			a->p[2] = sc;
		}
		else if (op == 9)
		{
			RunIO *io = palloc0(sizeof(RunIO));
			SiftRun *run = run_new_home(a->p[0], a->p[1], (int) a->i[0]);
			io_init_write(io, run, (Size) a->u[0]);
			run->ndocs = 1;
			run->sum_dl = a->u[2];
			io_varint(io, 1);
			io_varint(io, a->b[0]);
			io_varint(io, a->i[0]);
			io_varint(io, a->u[3]);
			io_varint(io, a->u[1]);
			io_varint(io, a->u[2]);
			for (int f = 0; f < (int) a->i[0]; f++)
			{
				run->sum_fdl[f] = ((const uint16 *) a->p[2])[f];
				io_varint(io, run->sum_fdl[f]);
			}
			if (a->u[3] != 0)
				io_put_attrs(io, (uint16) a->u[3], a->p[3], (uint8) a->u[4]);
			*(void **) a->p[4] = io;
			*(void **) a->p[5] = run;
		}
		else if (op == 10)
		{
			RunIO *io = *(RunIO **) a->p[3];
			SiftRun *run = *(SiftRun **) a->p[4];
			run_sample(io, a->p[1], (int) a->i[0]);
			io_put(io, a->p[0], (int) a->u[0]);
			if (a->p[2] != NULL && a->u[1] > 0)
			{
				uint8 buf[BLCKSZ];
				SIFT_INVARIANT(BufFileSeek(a->p[2], 0, 0, SEEK_SET) == 0, "sift: could not rewind build positions");
				for (uint64 left = a->u[1]; left > 0;)
				{
					int n = Min(left, sizeof(buf));
					CHECK_FOR_INTERRUPTS();
					BufFileReadExact(a->p[2], buf, n);
					io_put(io, buf, n);
					left -= n;
				}
				SIFT_INVARIANT(BufFileSeek(a->p[2], 0, 0, SEEK_SET) == 0, "sift: could not rewind build positions");
			}
			runs_run_note_term(run, (int) a->i[0], 1, a->u[2] + a->u[1]);
		}
		else if (op == 11)
			run_finish(*(SiftRun **) a->p[1], *(RunIO **) a->p[0]);
		else if (op == 12)
			a->p[0] = tuplesort_begin_datum(BYTEAOID, ByteaLessOperator, InvalidOid, false, (int) a->i[0], NULL, a->b[0] ? TUPLESORT_RANDOMACCESS : TUPLESORT_NONE);
		else if (op == 13)
		{
			char data[VARHDRSZ + 2 * SIFT_MAX_TERM_BYTES + 32] pg_attribute_aligned(MAXIMUM_ALIGNOF);
			SET_VARSIZE(data, VARHDRSZ + (Size) a->u[0]);
			memcpy(VARDATA(data), a->p[1], (Size) a->u[0]);
			tuplesort_putdatum(a->p[0], PointerGetDatum(data), false);
		}
		else if (op == 15)
		{
			Datum v;
			bool isn;
			a->b[0] = tuplesort_getdatum(a->p[0], true, false, &v, &isn, NULL);
			if (a->b[0])
			{
				a->p[1] = VARDATA_ANY(DatumGetPointer(v));
				a->u[0] = VARSIZE_ANY_EXHDR(DatumGetPointer(v));
			}
		}
	}
	SIFT_HOST_CATCH();
	return st;
}
