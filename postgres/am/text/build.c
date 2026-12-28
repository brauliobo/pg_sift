#include "postgres/pg_exec_group.h"
#include "postgres/requests.h"
#include "access/detoast.h"
#include "catalog/pg_am_d.h"
#include "catalog/pg_collation_d.h"
#include "catalog/pg_operator_d.h"
#include "executor/spi.h"
#include "funcapi.h"
#include "parser/parse_oper.h"
#include "pgstat.h"
#include "storage/lock.h"
#include "storage/predicate.h"
#include "storage/proc.h"
#include "storage/procarray.h"
#include "tsearch/ts_cache.h"
#include "tsearch/ts_public.h"
#include "utils/fmgroids.h"
#include "utils/lsyscache.h"
#include "utils/rls.h"
#include "utils/ruleutils.h"
#include "utils/snapmgr.h"
#include "utils/syscache.h"
#include "utils/tuplesort.h"
#include "utils/typcache.h"
#include "utils/wait_event.h"
#include "agg/ext.h"
#include "agg/planning.h"
#include "bm25/ffi.h"
#include "bm25/runs.h"
#include "col/ffi.h"
#include "core/cachebudget.h"
#include "core/runtime.h"
#include "core/ffi.h"
#include "core/limits.h"
#include "core/span.h"
#include "core/store/ops.h"
#include "postgres/callbacks/am.h"
int sift_docdir_min_sb = 128;
#ifdef SIFT_TESTING
uint64 sift_semi_cache_hits = 0, sift_facet_f2_hits = 0, sift_facet_f2_fallbacks = 0;
SiftSegCacheStats sift_segcache_stats;
SiftDocDirStats sift_docdir_stats;
SiftFacetStats sift_facet_stats;
int sift_test_range_pieces = 0, sift_test_build_worker_postings = 0;
#endif
static SiftCacheKind pg_misc_cache_kinds[4];
static text doctext_unread;
#define sift_rs_bm25a_build_worker ((SiftStatus (*)(dsm_segment *, shm_toc *, SiftErrBuf *)) sift_vtbl_bm25_host_pg[25])
extern void bm25a_ts_register_hooks(SyscacheCallbackFunction cb, uint64 (*o) (void *), bool (*ev) (void *), Size (*b) (void *));
extern SiftStatus bm25a_build_table_scan_try(Relation h, Relation idx, IndexInfo *info, SiftBuildShared *sh, bool prog, void (*cb) (void *, uint32, uint16, Datum *, bool *, bool), void *ctx, double *rt, SiftErrBuf *e);
PGDLLEXPORT void sift_build_worker(dsm_segment *seg, shm_toc *toc);
void sift_build_worker(dsm_segment *seg, shm_toc *toc) { SIFT_RS_CALL(NULL, sift_rs_bm25a_build_worker(seg, toc, &_sift_eb)); }
SiftSpoolArena *sift_build_spool_arena(SiftBuildShared *sh) { return sh->spool_offset ? (SiftSpoolArena *) ((char *) sh + sh->spool_offset) : NULL; }
int64
sift_attr_datum(Oid t, Datum d)
{
	return t == BOOLOID						? (DatumGetBool(d) ? 1 : 0)
		   : t == INT2OID					? DatumGetInt16(d)
		   : (t == INT4OID || t == DATEOID) ? DatumGetInt32(d)
											: DatumGetInt64(d);
}
Datum sift_attr_to_datum(Oid t, int64 v) { return t == BOOLOID ? BoolGetDatum(v != 0) : t == INT2OID ? Int16GetDatum(v) : (t == INT4OID || t == DATEOID) ? Int32GetDatum(v) : Int64GetDatum(v); }
Oid bm25a_rel_must_exist(Oid r) { return sift_rel_must_exist(r); }
bool bm25a_relid_is_sift_table(Oid r) { return sift_relid_is_sift_table(r); }

SiftStatus bm25a_rs_own_try(MemoryContext cx, void *p, void (*d) (void *), void **o, SiftErrBuf *e) { PG_TRY_LEAF(e, *o = sift_rs_own(cx, p, d)); }
void bm25a_ts_register_hooks(SyscacheCallbackFunction cb, uint64 (*o) (void *), bool (*ev) (void *), Size (*b) (void *)) {
	static const int caches[] = {TSCONFIGOID, TSCONFIGMAP, TSDICTOID, TSPARSEROID, NAMESPACEOID};
	(void) sift_cache_create_context("sift cache stem memos");
	pg_misc_cache_kinds[3] = (SiftCacheKind) {"bm25_analyze_ts", o, ev, NULL, NULL, b, NULL};
	sift_cache_register(&pg_misc_cache_kinds[3]);
	for (size_t i = 0; i < lengthof(caches); i++)
		sift_syscache_register(caches[i], cb, (Datum) 0);
}
SiftStatus bm25a_run_in_subxact_try(void (*cb) (void *), void *arg, bool *had_err, SiftErrBuf *e) {
	SiftStatus st;
	SIFT_HOST_TRY(e, st) {
		ErrorData *ed = sift_run_in_subxact(cb, arg, NULL, NULL, 0);
		*had_err = (ed != NULL);
		if (ed != NULL)
			FreeErrorData(ed);
	} SIFT_HOST_CATCH();
	return st;
}
typedef struct BuildScanBridge {
	void (*cb) (void *, uint32, uint16, Datum *, bool *, bool);
	void *ctx;
} BuildScanBridge;
static void
build_scan_tramp(Relation idx, ItemPointer tid, Datum *vs, bool *ns, bool alive, void *st)
{
	((BuildScanBridge *) st)
		->cb(((BuildScanBridge *) st)->ctx, ItemPointerGetBlockNumber(tid), ItemPointerGetOffsetNumber(tid), vs, ns,
			 alive);
}
SiftStatus bm25a_build_table_scan_try(Relation h, Relation idx, IndexInfo *info, SiftBuildShared *sh, bool prog, void (*cb) (void *, uint32, uint16, Datum *, bool *, bool), void *ctx, double *rt, SiftErrBuf *e) {
	BuildScanBridge br = {cb, ctx};
	PG_TRY_LEAF(e, *rt = table_index_build_scan(h, idx, info, sh != NULL, prog, build_scan_tramp, &br, sh ? sift_table_beginscan_parallel(h, SCAN_OF(sh)) : NULL));
}
static SiftSpoolRef *pk_slot(SiftBuildShared *sh, int s, int p) { return &((SiftSpoolRef *) ((char *) sh + sh->unique_offset))[s * sh->unique_partitions + p]; }
static shm_mq *rqueue(SiftBuildShared *sh, int w) { return (shm_mq *) ((char *) sh + sh->queue_offset + (Size) w * RANGE_QUEUE_BYTES); }
static void publish_dir_cb(SiftMetaPageData *m, SiftDirectoryData *d, Page ex, void *arg) {
	int ns = (int) ((Bm25PgPublishDirectory *) arg)->count;
	const SiftSegEntry *segs = ((Bm25PgPublishDirectory *) arg)->segments;
	m->next_gen = ns + 1;
	d->nsegs = ns;
	memcpy(d->segs, segs, ns * sizeof(SiftSegEntry));
	for (int i = 0; i < ns; i++) {
		m->ndocs += segs[i].ndocs;
		m->sum_dl += segs[i].sum_dl;
	}
}
static bool rwait_pred(SiftBuildShared *sh, int kind, int arg) {
	bool ok;
	SpinLockAcquire(&sh->mutex);
	ok = kind == 0	 ? (sh->ranges.gen > arg || sh->ranges.closed)
		 : kind == 1 ? (sh->unique_sources > 0)
		 : kind == 2 ? (sh->unique_done == sh->unique_partitions)
		 : kind == 3 ? sh->ranges.range[arg].fin
		 : kind == 4 ? sh->ranges.fst_finished
		 : kind == 5 ? (sh->ranges.stream_done == arg)
					 : (sh->nscanned == arg);
	SpinLockRelease(&sh->mutex);
	return ok;
}
static void rwait(SiftBuildShared *sh, int kind, int arg) {
	ConditionVariable *cv = kind == 6 ? &sh->scan_cv : &sh->ranges.cv;
	ConditionVariablePrepareToSleep(cv);
	while (!rwait_pred(sh, kind, arg))
		ConditionVariableSleep(cv, WAIT_EVENT_PARALLEL_CREATE_INDEX_SCAN);
	ConditionVariableCancelSleep();
}

BM25_REQUEST_BEGIN(bm25_pg_create_context, Bm25PgCreateContext)
		a->context = a->tracked ? sift_mem_allocset_create(a->parent, a->name) : AllocSetContextCreateInternal(a->parent, a->name, ALLOCSET_SMALL_SIZES);
BM25_REQUEST_END
BM25_REQUEST_BEGIN(bm25_pg_report_error, Bm25PgReportError)
		static const int cs[] = {ERRCODE_INTERNAL_ERROR,		  ERRCODE_FEATURE_NOT_SUPPORTED,
								 ERRCODE_INVALID_PARAMETER_VALUE, ERRCODE_PROGRAM_LIMIT_EXCEEDED,
								 ERRCODE_NULL_VALUE_NOT_ALLOWED,  ERRCODE_INSUFFICIENT_RESOURCES,
								 ERRCODE_WRONG_OBJECT_TYPE,		  ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE};
		/* check-errors: allow (forwards Rust error code, detail and hint) */
		ereport(
			ERROR,
			(errcode((a->code >= 0 && a->code < (int64) lengthof(cs)) ? cs[a->code] : ERRCODE_INTERNAL_ERROR),
			 errmsg("%s", (const char *) a->message), a->detail ? errdetail("%s", (const char *) a->detail) : 0,
			 a->hint ? errhint("%s", (const char *) a->hint) : 0));
BM25_REQUEST_END
BM25_REQUEST_BEGIN(bm25_pg_limit, Bm25PgLimit)
		a->value = a->kind == 1	  ? sift_limit_or(term_tf, a->value)
				  : a->kind == 2  ? sift_limit_or(doc_length, a->value)
				  : a->kind == 3  ? sift_limit_or(boost, a->value)
				  : a->kind == 4  ? sift_limit_or(doc_terms, a->value)
				  : a->kind == 5  ? sift_limit_or(max_segments, a->value)
				  : a->kind == 6  ? sift_limit_or(cscan_limit_hint, a->value)
				  : a->kind == 7  ? sift_limit_or(semi_set, a->value)
				  : a->kind == 8  ? sift_limit_or(term_bytes, a->value)
				  : a->kind == 9  ? sift_limit_or(bm25_facet_chunk_sbs, a->value)
				  : a->kind == 10 ? sift_limit_or(bm25_facet_sort_kb, a->value)
								  : a->value;
BM25_REQUEST_END
BM25_REQUEST_BEGIN(bm25_pg_test_setting, Bm25PgTestSetting)
		a->setting =
#ifdef SIFT_TESTING
			a->setting == 1   ? sift_test_no_heap_positions
			: a->setting == 2 ? sift_test_range_bytes
			: a->setting == 3 ? sift_test_segfmt
			: a->setting == 4 ? sift_test_fail_merge
			: a->setting == 5 ? sift_test_fail_who
			: a->setting == 6 ? sift_test_create_format1
			: a->setting == 7 ? sift_test_page_text
			: a->setting == 8 ? 1
						   : 0
#else
			0
#endif
			;
BM25_REQUEST_END
BM25_REQUEST_BEGIN(bm25_pg_resource_id, Bm25PgResourceId)
		static const int v[] = {0,
								sift_resource_id(bm25_unique_probe, seen_generations_visits, count),
								sift_resource_id(bm25_unique_probe, candidates_visits, count),
								sift_resource_id(bm25_build_partition, ranges_write_visits, count),
								sift_resource_id(bm25_facet_reduce, facet_results_visits, count),
								sift_resource_id(bm25_facet_reduce, count_forward_visits, count),
								sift_resource_id(bm25_facet_reduce, count_dict_visits, count),
								sift_resource_id(bm25_facet_reduce, open_streams_visits, count),
								sift_resource_id(bm25_facet_reduce, flush_counts_visits, count),
								sift_resource_id(bm25_facet_reduce, read_buffer_visits, count),
								sift_resource_id(bm25_facet_reduce, facet_buffer_count_visits, count),
								sift_resource_id(bm25_facet_reduce, load_pending_visits, count),
								sift_resource_id(bm25_facet_reduce, begin_sort_visits, count),
								sift_resource_id(bm25_facet_reduce, facet_begin_visits, count),
								sift_resource_id(bm25_facet_reduce, fold_visits, count),
								sift_resource_id(bm25_facet_reduce, facet_finish_visits, count),
								sift_resource_id(bm25_build_partition, write_terms_visits, count)};
		if (a->resource >= 1 && a->resource < (int64) lengthof(v))
			sift_phase_visit(v[a->resource]);
BM25_REQUEST_END
BM25_REQUEST_BEGIN(bm25_pg_visit_phase, Bm25PgVisitPhase)
		if (a->phase == 5)
		TEST_PHASE_GATE(SIFT_TEST_PHASE_BM25_ATTR_SOURCE);
BM25_REQUEST_END
BM25_REQUEST_BEGIN(bm25_pg_relation_name, Bm25PgRelationName)
		a->name = (void *) RelationGetRelationName((Relation) a->relation);
BM25_REQUEST_END
BM25_REQUEST_BEGIN(bm25_pg_index_info, Bm25PgIndexInfo)
		Relation r = a->relation;
		const SiftOptions *opt = (r->rd_index && r->rd_rel->relam) ? sift_index_options(r) : NULL;
		*(Bm25aIndexInfo *) a->info =
			r->rd_index ? (Bm25aIndexInfo){RelationGetRelid(r),
										   r->rd_index->indrelid,
										   IndexRelationGetNumberOfKeyAttributes(r),
										   IndexRelationGetNumberOfAttributes(r),
										   r->rd_index->indisunique,
										   r->rd_index->indnullsnotdistinct,
										   r->rd_index->indisvalid,
										   r->rd_index->indisready,
										   r->rd_indextuple
											   ? !heap_attisnull(r->rd_indextuple, Anum_pg_index_indpred, NULL)
											   : false,
										   r->rd_rel->relam ? r->rd_rel->relam == sift_catalog()->am : false,
										   (uint8) r->rd_rel->relkind,
										   opt ? opt->positions : false,
										   opt ? opt->analyzer : 0,
										   opt ? opt->build_segments : 0,
										   opt ? (float4) opt->k1 : 0,
										   opt ? (float4) opt->b : 0}
						: (Bm25aIndexInfo){.relid = RelationGetRelid(r), .relkind = (uint8) r->rd_rel->relkind};
BM25_REQUEST_END
BM25_REQUEST_BEGIN(bm25_pg_text_data, Bm25PgTextData)
		*a = (Bm25PgTextData){.text = a->text, .data = VARDATA_ANY((text *) a->text), .length = VARSIZE_ANY_EXHDR((text *) a->text)};
BM25_REQUEST_END
BM25_REQUEST_BEGIN(bm25_pg_text_datum, Bm25PgTextDatum)
		a->text = DatumGetTextPP((Datum) a->datum);
BM25_REQUEST_END
BM25_REQUEST_BEGIN(bm25_pg_make_text, Bm25PgMakeText)
		text *t = a->data ? cstring_to_text_with_len(a->data, (int) a->length) : palloc(VARHDRSZ + (Size) a->length);
		if (!a->data)
			SET_VARSIZE(t, VARHDRSZ + (Size) a->length);
		a->text = t;
BM25_REQUEST_END
BM25_REQUEST_BEGIN(bm25_pg_begin_scan, Bm25PgBeginScan)
		IndexScanDesc sc = RelationGetIndexScan(a->index, (int) a->keys, (int) a->order_bys);
		sc->opaque = a->opaque;
		a->scan = sc;
BM25_REQUEST_END
BM25_REQUEST_BEGIN(bm25_pg_scan_opaque, Bm25PgScanOpaque)
		a->opaque = ((IndexScanDesc) a->scan)->opaque;
BM25_REQUEST_END
BM25_REQUEST_BEGIN(bm25_pg_copy_keys, Bm25PgCopyKeys)
		if (a->keys != NULL && ((IndexScanDesc) a->scan)->numberOfKeys > 0)
		memcpy(((IndexScanDesc) a->scan)->keyData, a->keys, ((IndexScanDesc) a->scan)->numberOfKeys * sizeof(ScanKeyData));
BM25_REQUEST_END
BM25_REQUEST_BEGIN(bm25_pg_scan_info, Bm25PgScanInfo)
		*a = (Bm25PgScanInfo){.scan = a->scan, .index = ((IndexScanDesc) a->scan)->indexRelation, .heap = ((IndexScanDesc) a->scan)->heapRelation, .keys = ((IndexScanDesc) a->scan)->keyData, .count = ((IndexScanDesc) a->scan)->numberOfKeys};
BM25_REQUEST_END
BM25_REQUEST_BEGIN(bm25_pg_scan_key, Bm25PgScanKey)
		*(Bm25aScanKey *) a->key =
			(Bm25aScanKey){((const ScanKeyData *) a->keys)[a->position].sk_attno,
						   ((const ScanKeyData *) a->keys)[a->position].sk_strategy,
						   (((const ScanKeyData *) a->keys)[a->position].sk_flags & SK_ISNULL) != 0,
						   ((const ScanKeyData *) a->keys)[a->position].sk_argument};
BM25_REQUEST_END
BM25_REQUEST_BEGIN(bm25_pg_set_tid, Bm25PgSetTid)
		ItemPointerSet(&((IndexScanDesc) a->scan)->xs_heaptid, (BlockNumber) a->block, (OffsetNumber) a->offset);
		((IndexScanDesc) a->scan)->xs_recheck = false;
BM25_REQUEST_END
BM25_REQUEST_BEGIN(bm25_pg_add_tuples, Bm25PgAddTuples)
		ItemPointerData tids[MaxHeapTuplesPerPage];
		for (int i = 0; i < (int) a->count; i++)
			ItemPointerSet(&tids[i], (BlockNumber) a->block, ((const uint16 *) a->offsets)[i]);
		tbm_add_tuples(a->bitmap, tids, (int) a->count, a->recheck);
BM25_REQUEST_END
BM25_REQUEST_BEGIN(bm25_pg_count_scan, Bm25PgCountScan)
		pgstat_count_index_scan(((IndexScanDesc) a->scan)->indexRelation);
		sift_count_search((IndexScanDesc) a->scan);
		a->index = ((IndexScanDesc) a->scan)->indexRelation;
BM25_REQUEST_END
BM25_REQUEST_BEGIN(bm25_pg_index_flags, Bm25PgIndexFlags)
		*a = (Bm25PgIndexFlags){.flags = ((SiftIndexState *) a->state)->dir->meta.flags, .relid = RelationGetRelid(((SiftIndexState *) a->state)->index)};
BM25_REQUEST_END
BM25_REQUEST_BEGIN(bm25_pg_reg_config, Bm25PgRegConfig)
		ErrorSaveContext esc = {T_ErrorSaveContext};
		Datum d = 0;
		a->valid = DirectInputFunctionCallSafe(regconfigin, a->name, InvalidOid, -1, (Node *) &esc, &d);
		a->oid = a->valid ? DatumGetObjectId(d) : InvalidOid;
BM25_REQUEST_END
BM25_REQUEST_BEGIN(bm25_pg_config_map, Bm25PgConfigMap)
		TSConfigCacheEntry *c = lookup_ts_config_cache((Oid) a->config);
		if (!a->lookup_token)
			a->token = c->lenmap;
		else
			a->count = ((int) a->token < c->lenmap ? c->map[a->token].len : 0);
BM25_REQUEST_END
BM25_REQUEST_BEGIN(bm25_pg_lexize, Bm25PgLexize)
		TSConfigCacheEntry *c = lookup_ts_config_cache((Oid) a->config);
		TSDictionaryCacheEntry *d = lookup_ts_dictionary_cache(c->map[a->token].dictIds[a->dictionary]);
		DictSubState ds = {false, false, NULL};
		TSLexeme *r = (TSLexeme *) DatumGetPointer(FunctionCall4(&d->lexize, PointerGetDatum(d->dictData), PointerGetDatum(a->word), Int32GetDatum((int) a->length), PointerGetDatum(&ds)));
		*(Bm25aLexRes *) a->result = (Bm25aLexRes) {0, 0};
		if (r != NULL) {
			int l = r->lexeme ? (int) strlen(r->lexeme) : -1;
			if (l >= 0)
				memcpy(a->lexemes, r->lexeme, Min(l, (int) a->count));
			*(Bm25aLexRes *) a->result = l < 0 ? (Bm25aLexRes) {1, 0} : (Bm25aLexRes) {(r->flags & TSL_FILTER) ? 2 : 3, l};
			for (TSLexeme *x = r; x->lexeme; x++)
				pfree(x->lexeme);
			pfree(r);
		}
BM25_REQUEST_END
BM25_REQUEST_BEGIN(bm25_pg_cache_action, Bm25PgCacheAction)
		int sub = (int) a->action;
		if (sub == 0 && a->kind >= 0 && a->kind < 4) {
			pg_misc_cache_kinds[a->kind] = (SiftCacheKind) {a->context, a->name, a->callback, a->release, NULL, a->reset, NULL};
			sift_cache_register(&pg_misc_cache_kinds[a->kind]);
		} else if (sub == 1) {
			Snapshot snap = a->context;
			a->success = snap->snapshot_type == SNAPSHOT_MVCC && !snap->suboverflowed &&
					  !snap->takenDuringRecovery && !IsolationIsSerializable() &&
					  !TransactionIdIsValid(GetTopTransactionIdIfAny()) &&
					  !TransactionIdIsValid(GetCurrentTransactionIdIfAny());
			if (a->success)
				a->value = U64FromFullTransactionId(FullTransactionIdFromAllowableAt(ReadNextFullTransactionId(), snap->xmax));
		} else if (sub == 2) {
#ifdef SIFT_TESTING
			uint64 *st_p[] = {&sift_semi_cache_hits, &sift_segcache_stats.evicted, &sift_segcache_stats.refused, &sift_docdir_stats.hits, &sift_docdir_stats.loads};
			if (a->kind >= 0 && a->kind < 5)
				(*st_p[a->kind])++;
#endif
		} else if (sub == 4) {
			Relation idx = a->context;
			const SiftOptions *opts = sift_index_options(idx);
			int nkey = IndexRelationGetNumberOfKeyAttributes(idx);
			for (int k = 0; k < Min(nkey, (int) a->kind); k++)
				((const char **) a->name)[k] = NameStr(TupleDescAttr(RelationGetDescr(idx), k)->attname);
			*a = (Bm25PgCacheAction){.context = idx, .name = a->name, .callback = (void *) opts, .release = (void *) sift_options_fields(opts), .reset = (void *) RelationGetRelationName(idx), .action = 0, .kind = 0, .count = nkey};
		}
BM25_REQUEST_END

BM25_REQUEST_BEGIN(bm25_pg_init_keys, Bm25PgInitKeys)
		Relation idx = a->index;
		SiftDocKeys *k = a->keys;
		*k = (SiftDocKeys) {.index = idx};
		for (int i = 0; i < IndexRelationGetNumberOfKeyAttributes(idx); i++) {
			Oid t = TupleDescAttr(RelationGetDescr(idx), i)->atttypid, of;
			bool iv;
			if (t != TEXTOID && t != VARCHAROID) {
				getTypeOutputInfo(t, &of, &iv);
				fmgr_info_cxt(of, &k->out[i], a->analyzer);
			}
			if (a->valid) {
				TypeCacheEntry *tc = lookup_type_cache(t, TYPECACHE_HASH_EXTENDED_PROC_FINFO);
				if (OidIsValid(tc->hash_extended_proc))
					fmgr_info_copy(&k->hash[i], &tc->hash_extended_proc_finfo, a->analyzer);
			}
		}
BM25_REQUEST_END
BM25_REQUEST_BEGIN(bm25_pg_key_index, Bm25PgKeyIndex)
		a->index = ((SiftDocKeys *) a->keys)->index;
BM25_REQUEST_END
BM25_REQUEST_BEGIN(bm25_pg_key_output, Bm25PgKeyOutput)
		*a = (Bm25PgKeyOutput){.keys = a->keys, .output = &((SiftDocKeys *) a->keys)->out[a->column], .valid = OidIsValid(((SiftDocKeys *) a->keys)->out[a->column].fn_oid)};
BM25_REQUEST_END
BM25_REQUEST_BEGIN(bm25_pg_form_keys, Bm25PgFormKeys)
		IndexInfo *ii = a->info;
		if (ii->ii_Expressions == NIL)
			for (int i = 0; i < ii->ii_NumIndexKeyAttrs; i++)
				((Datum *) a->values)[i] = sift_tbl_slot_getattr(a->slot, a->heap, ii->ii_IndexAttrNumbers[i], &((bool *) a->nulls)[i]);
		else {
			GetPerTupleExprContext((EState *) a->estate)->ecxt_scantuple = a->heap;
			FormIndexDatum(ii, a->heap, a->estate, a->values, a->nulls);
		}
BM25_REQUEST_END
BM25_REQUEST_BEGIN(bm25_pg_hash_key, Bm25PgHashKey)
		SiftDocKeys *k = a->keys;
		int c = (int) a->column;
		if (!OidIsValid(k->hash[c].fn_oid))
			ereport(ERROR, (errcode(ERRCODE_UNDEFINED_FUNCTION), errmsg("could not identify a hash function for type %s", format_type_be(TupleDescAttr(RelationGetDescr(k->index), c)->atttypid)), errhint("A UNIQUE sift index needs key columns of types that have a hash operator class.")));
		a->seed = DatumGetUInt64(FunctionCall2Coll(&k->hash[c], k->index->rd_indcollation[c], (Datum) a->value, UInt64GetDatum(a->hash)));
BM25_REQUEST_END
BM25_REQUEST_BEGIN(bm25_pg_array_info, Bm25PgArrayInfo)
		ArrayType *arr = DatumGetArrayTypeP((Datum) a->datum);
		*a = (Bm25PgArrayInfo){.array = arr, .datum = a->datum, .element = ARR_ELEMTYPE(arr)};
BM25_REQUEST_END
BM25_REQUEST_BEGIN(bm25_pg_included_columns, Bm25PgIncludedColumns)
		Relation idx = a->index;
		int nk = IndexRelationGetNumberOfKeyAttributes(idx), nc = Min(IndexRelationGetNumberOfAttributes(idx) - nk, SIFT_ATTR_MAXCOLS);
		a->keys = nk;
		a->count = nc;
		for (int c = 0; c < nc; c++) {
			((Oid *) a->types)[c] = TupleDescAttr(RelationGetDescr(idx), nk + c)->atttypid;
			((AttrNumber *) a->attributes)[c] = idx->rd_index->indkey.values[nk + c];
		}
BM25_REQUEST_END
BM25_REQUEST_BEGIN(bm25_pg_heap_columns, Bm25PgHeapColumns)
		Relation idx = a->index, h = a->heap;
		a->standard = h->rd_rel->relam == HEAP_TABLE_AM_OID;
		for (int c = 0; c < (int) a->count; c++) {
			AttrNumber an = idx->rd_index->indkey.values[a->keys + c];
			((AttrNumber *) a->attributes)[c] = an;
			((Oid *) a->types)[c] = TupleDescAttr(RelationGetDescr(h), an - 1)->atttypid;
		}
BM25_REQUEST_END
BM25_REQUEST_BEGIN(bm25_pg_read_attributes, Bm25PgReadAttributes)
		Relation h = a->heap;
		int n = (int) a->rows, nc = (int) a->columns;
		BlockNumber blk = (BlockNumber) a->block;
		Buffer buf = !a->use_table && blk < RelationGetNumberOfBlocks(h) ? ReadBuffer(h, blk) : InvalidBuffer;
		Page pg = NULL;
		OffsetNumber maxoff = 0;
		memset(a->status, SIFT_AV_UNKNOWN, (Size) n * nc);
		if (buf != InvalidBuffer) {
			LockBuffer(buf, BUFFER_LOCK_SHARE);
			pg = BufferGetPage(buf);
			maxoff = PageGetMaxOffsetNumber(pg);
		}
		for (int i = 0; i < n; i++) {
			HeapTupleData tup;
			ItemPointerData tid;
			if (!a->use_table) {
				OffsetNumber off = ((const OffsetNumber *) a->offsets)[i];
				ItemId lp = (buf != InvalidBuffer && off <= maxoff) ? PageGetItemId(pg, off) : NULL;
				if (lp && ItemIdIsRedirected(lp))
					lp = (off = ItemIdGetRedirect(lp)) <= maxoff ? PageGetItemId(pg, off) : NULL;
				if (!lp || !ItemIdIsNormal(lp))
					continue;
				tup = (HeapTupleData) {.t_len = ItemIdGetLength(lp), .t_tableOid = RelationGetRelid(h), .t_data = (HeapTupleHeader) PageGetItem(pg, lp)};
				ItemPointerSet(&tup.t_self, blk, off);
			} else {
				ItemPointerSet(&tid, blk, ((const OffsetNumber *) a->offsets)[i]);
				if (!table_tuple_fetch_row_version(h, &tid, SnapshotAny, a->slot))
					continue;
			}
			for (int c = 0; c < nc; c++) {
				bool isn;
				Datum d;
				if (!((const bool *) a->intlike)[c])
					continue;
				d = !a->use_table ? heap_getattr(&tup, ((const AttrNumber *) a->attributes)[c], RelationGetDescr(h), &isn) : slot_getattr(a->slot, ((const AttrNumber *) a->attributes)[c], &isn);
				((int64 *) a->values)[c * n + i] = isn ? 0 : sift_attr_datum(((const Oid *) a->types)[c], d);
				((uint8 *) a->status)[c * n + i] = isn ? SIFT_AV_NULL : SIFT_AV_VALUE;
			}
		}
		if (buf != InvalidBuffer)
			UnlockReleaseBuffer(buf);
BM25_REQUEST_END
BM25_REQUEST_BEGIN(bm25_pg_stages_rows, Bm25PgStagesRows)
		a->enabled = sift_tbl_is_table(a->heap) && sift_tbl_ops(a->heap)->stages_rows;
BM25_REQUEST_END
BM25_REQUEST_BEGIN(bm25_pg_lock_conflicts, Bm25PgLockConflicts)
		LOCKTAG tag;
		SET_LOCKTAG_RELATION(tag, MyDatabaseId, (Oid) a->relation);
		a->conflict = false;
		for (VirtualTransactionId *v = GetLockConflicts(&tag, ShareLock, NULL); VirtualTransactionIdIsValid(*v); v++)
			if (TransactionIdIsValid(ProcNumberGetProc(v->procNumber)->xid) && (a->conflict = true) && a->wait)
				VirtualXactLock(*v, true);
BM25_REQUEST_END
BM25_REQUEST_BEGIN(bm25_pg_open_text, Bm25PgOpenText)
		Relation idx = a->index, h = a->heap;
		DocText *d = palloc0(sizeof(DocText));
		bool win = a->window && idx->rd_index->indnkeyatts == 1 && sift_tbl_is_table(h) && sift_tbl_ops(h)->fetch_order != NULL;
		SIFT_TEST_GATE(sift_test_worker_gate && MyBackendType == B_BG_WORKER, 7);
		*d =
			(DocText){.index = idx,
					  .heap = h,
					  .info = a->analyzer,
					  .estate = a->keys,
					  .slot = a->state,
					  .fetch = sift_table_index_fetch_begin(h),
					  .an = a->context,
					  .nblocks = sift_vis_nblocks(h),
					  .settle = a->snapshot && sift_tbl_is_table(h) && sift_tbl_ops(h)->stages_rows &&
								!TransactionIdIsValid(GetTopTransactionIdIfAny()),
					  .wcx = win ? sift_mem_allocset_create(CurrentMemoryContext, "sift doctext window") : NULL,
					  .wkey = win ? palloc(16384 * sizeof(SiftKey)) : NULL,
					  .wtext = win ? palloc(16384 * sizeof(text *)) : NULL,
					  .wukey = win ? palloc(16384 * sizeof(uint64)) : NULL,
					  .whas_ukey = win ? palloc(16384 * sizeof(bool)) : NULL,
					  .wmax = win ? 256 : 0};
		a->slot = d;
		a->info = &d->keys;
BM25_REQUEST_END
BM25_REQUEST_BEGIN(bm25_pg_close_text, Bm25PgCloseText)
		DocText *d = a->state;
		table_index_fetch_end(d->fetch);
		*a = (Bm25PgCloseText){.state = d, .context = d->wcx, .slot = d->slot, .estate = d->estate, .heap = d->heap, .snapshot = d->snapshot};
BM25_REQUEST_END
BM25_REQUEST_BEGIN(bm25_pg_text_state, Bm25PgTextState)
		DocText *d = a->state;
		if (a->heap)
			*(Bm25aDocTextState *) a->heap = (Bm25aDocTextState) {d->snapshot, d->batch_left, d->nblocks, d->settle, d->wcx != NULL, d->nwin, d->wpos, d->wmax};
		*a = (Bm25PgTextState){.state = d, .heap = d->heap, .context = d->wcx, .keys = d->wkey, .texts = d->wtext, .unique_keys = d->wukey, .has_keys = d->whas_ukey, .order = &doctext_unread, .value = (uint64) (uintptr_t) d->an};
BM25_REQUEST_END
BM25_REQUEST_BEGIN(bm25_pg_set_text_state, Bm25PgSetTextState)
		DocText *d = a->state;
		const Bm25aDocTextState *s = a->info;
		*d = (DocText){.index = d->index,
					   .heap = d->heap,
					   .info = d->info,
					   .estate = d->estate,
					   .slot = d->slot,
					   .fetch = d->fetch,
					   .an = d->an,
					   .keys = d->keys,
					   .wcx = d->wcx,
					   .wkey = d->wkey,
					   .wtext = d->wtext,
					   .wukey = d->wukey,
					   .whas_ukey = d->whas_ukey,
					   .snapshot = s->snapshot,
					   .batch_left = s->batch_left,
					   .nblocks = s->nblocks,
					   .settle = s->settle,
					   .nwin = s->nwin,
					   .wpos = s->wpos,
					   .wmax = s->wmax};
BM25_REQUEST_END
BM25_REQUEST_BEGIN(bm25_pg_fetch_text, Bm25PgFetchText)
		ItemPointerData tid;
		bool ag = false, ad = false;
		ItemPointerSet(&tid, (BlockNumber) a->block, (OffsetNumber) a->offset);
		a->found = (BlockNumber) a->block < ((DocText *) a->state)->nblocks && table_index_fetch_tuple(((DocText *) a->state)->fetch, &tid, SnapshotAny, ((DocText *) a->state)->slot, &ag, &ad);
BM25_REQUEST_END
BM25_REQUEST_BEGIN(bm25_pg_text_keys, Bm25PgTextKeys)
		DocText *d = a->state;
		ResetPerTupleExprContext(d->estate);
		GetPerTupleExprContext(d->estate)->ecxt_scantuple = d->slot;
		FormIndexDatum(d->info, d->slot, d->estate, a->values, a->nulls);
		*a = (Bm25PgTextKeys){.state = d, .values = a->values, .nulls = a->nulls, .context = GetPerTupleMemoryContext(d->estate), .keys = &d->keys, .analyzer = d->an};
BM25_REQUEST_END
BM25_REQUEST_BEGIN(bm25_pg_fetch_order, Bm25PgFetchOrder)
		ItemPointerData tid;
		ItemPointerSet(&tid, (BlockNumber) a->block, (OffsetNumber) a->offset);
		a->order = sift_tbl_fetch_order(((DocText *) a->state)->fetch, &tid);
BM25_REQUEST_END
BM25_REQUEST_BEGIN(bm25_pg_store_text, Bm25PgStoreText)
		DocText *d = a->state;
		uint32 idx = (uint32) a->position;
		text *t = a->unread ? NULL : a->text;
		a->size = t ? VARSIZE_ANY(t) : 0;
		d->wtext[idx] = a->unread ? &doctext_unread : t ? memcpy(MemoryContextAlloc(d->wcx, a->size), t, a->size) : NULL;
		if (!a->unread) {
			d->wukey[idx] = a->key;
			d->whas_ukey[idx] = a->has_key;
		}
BM25_REQUEST_END

BM25_REQUEST_BEGIN(bm25_pg_inspect_datum, Bm25PgInspectDatum)
		struct varlena *t = (struct varlena *) DatumGetPointer((Datum) a->datum);
		Bm25aVarlenaInfo *o = a->info;
		if (VARATT_IS_EXTERNAL_INDIRECT(t)) {
			struct varatt_indirect ind;
			VARATT_EXTERNAL_GET_POINTER(ind, t);
			t = ind.pointer;
		}
		*o = (Bm25aVarlenaInfo) {.raw_size = toast_raw_datum_size(PointerGetDatum(t)) - VARHDRSZ, .codec = -1};
		if (VARATT_IS_EXTERNAL_ONDISK(t)) {
			struct varatt_external te;
			VARATT_EXTERNAL_GET_POINTER(te, t);
			*o = (Bm25aVarlenaInfo){
				.kind = 2,
				.raw_size = o->raw_size,
				.ext_size = VARATT_EXTERNAL_GET_EXTSIZE(te),
				.codec = VARATT_EXTERNAL_IS_COMPRESSED(te) ? VARATT_EXTERNAL_GET_COMPRESS_METHOD(te) : -1,
				.toast_relid = te.va_toastrelid,
				.toast_valueid = te.va_valueid};
		} else if (VARATT_IS_COMPRESSED(t))
			*o = (Bm25aVarlenaInfo) {.kind = 1, .raw_size = o->raw_size, .codec = VARDATA_COMPRESSED_GET_COMPRESS_METHOD(t), .data_ptr = (const uint8 *) VARDATA_4B_C(t), .data_len = VARSIZE(t) - VARHDRSZ - sizeof(uint32)};
		else
			o->data_ptr = (const uint8 *) VARDATA_ANY(t);
BM25_REQUEST_END
BM25_REQUEST_BEGIN(bm25_pg_toast_slice, Bm25PgToastSlice)
		table_relation_fetch_toast_slice(a->relation, (Oid) a->value_id, (int) a->size, (int) a->offset, (int) a->length, a->buffer);
		memcpy(a->output, VARDATA((struct varlena *) a->buffer), (int) a->length);
BM25_REQUEST_END
BM25_REQUEST_BEGIN(bm25_pg_output_kind, Bm25PgOutputKind)
		Oid fn = ((const SiftDocKeys *) a->keys)->out[a->column].fn_oid;
		a->kind = (!OidIsValid(fn) || fn == F_TEXTOUT || fn == F_VARCHAROUT) ? 0 : fn == F_JSONB_OUT ? 1 : fn == F_TSVECTOROUT ? 2 : 3;
BM25_REQUEST_END
BM25_REQUEST_BEGIN(bm25_pg_numeric_text, Bm25PgNumericText)
		Numeric num = memcpy(palloc((int) a->length), a->data, (int) a->length);
		a->text = DatumGetCString(DirectFunctionCall1(numeric_out, NumericGetDatum(num)));
		pfree(num);
BM25_REQUEST_END
BM25_REQUEST_BEGIN(bm25_pg_chunk_space, Bm25PgChunkSpace)
		a->size = GetMemoryChunkSpace(a->pointer);
BM25_REQUEST_END
BM25_REQUEST_BEGIN(bm25_pg_sort_put, Bm25PgSortPut)
		bytea *b = palloc(VARHDRSZ + (Size) a->length);
		SET_VARSIZE(b, VARHDRSZ + (Size) a->length);
		memcpy(VARDATA(b), a->data, (Size) a->length);
		tuplesort_putdatum(a->sort, PointerGetDatum(b), false);
		pfree(b);
BM25_REQUEST_END
BM25_REQUEST_BEGIN(bm25_pg_sort_get, Bm25PgSortGet)
		Datum v;
		bool isn;
		a->found = tuplesort_getdatum(a->cursor ? ((DocCursor *) a->sort)->sort : a->sort, true, false, &v, &isn, NULL);
		if (a->found)
			*a = (Bm25PgSortGet){.sort = a->sort, .data = VARDATA_ANY(DatumGetPointer(v)), .length = VARSIZE_ANY_EXHDR(DatumGetPointer(v)), .found = true};
BM25_REQUEST_END

BM25_REQUEST_BEGIN(bm25_pg_check_heap, Bm25PgCheckHeap)
		if (((Relation) a->heap)->rd_tableam != GetHeapamTableAmRoutine() && !sift_tbl_is_table(a->heap))
		ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("sift indexes require a heap or sift_table table"), errhint("Index a heap table, or copy the rows into one with CREATE TABLE ... AS SELECT.")));
BM25_REQUEST_END
BM25_REQUEST_BEGIN(bm25_pg_heap_tuples, Bm25PgHeapTuples)
		a->tuples = ((Relation) a->heap)->rd_rel->reltuples;
BM25_REQUEST_END
BM25_REQUEST_BEGIN(bm25_pg_build_info, Bm25PgBuildInfo)
		a->workers = ((IndexInfo *) a->info)->ii_ParallelWorkers;
		a->concurrent = ((IndexInfo *) a->info)->ii_Concurrent;
BM25_REQUEST_END
BM25_REQUEST_BEGIN(bm25_pg_build_progress, Bm25PgBuildProgress)
		#ifdef SIFT_TESTING
		static const int ps[] = {PHASE_SCAN, PHASE_SPILL, PHASE_MERGE, PHASE_WRITE, 101, 102, 103};
		static const int gs[] = {SIFT_TEST_PHASE_BM25_SCAN,			  SIFT_TEST_PHASE_BM25_SPILL,
								 SIFT_TEST_PHASE_BM25_MERGE,		  SIFT_TEST_PHASE_BM25_WRITE,
								 SIFT_TEST_PHASE_BM25_MERGE_PROGRESS, SIFT_TEST_PHASE_BM25_MERGE_DONE,
								 SIFT_TEST_PHASE_BM25_WRITE_PROGRESS};
		for (size_t i = 0; i < lengthof(ps); i++)
			if ((int) a->phase == ps[i])
				sift_test_phase_wait_id(gs[i]);
#endif
BM25_REQUEST_END
BM25_REQUEST_BEGIN(bm25_pg_build_notice, Bm25PgBuildNotice)
		ereport(NOTICE, (errmsg("%s", (const char *) a->message)));
BM25_REQUEST_END
BM25_REQUEST_BEGIN(bm25_pg_key_space, Bm25PgKeySpace)
		a->bytes = 12 * BLCKSZ;
		for (int i = 0; i < IndexRelationGetNumberOfKeyAttributes((Relation) a->index); i++)
			if (getBaseType(TupleDescAttr(RelationGetDescr((Relation) a->index), i)->atttypid) == JSONBOID)
				a->bytes = 256 * 1024;
BM25_REQUEST_END
BM25_REQUEST_BEGIN(bm25_pg_document_sizes, Bm25PgDocumentSizes)
		Relation idx = a->index;
		const SiftDocKeys *k = a->keys;
		int nv = 0;
		a->external = false;
		for (int i = 0; i < IndexRelationGetNumberOfKeyAttributes(idx); i++) {
			struct varlena *d;
			if (((const bool *) a->nulls)[i])
				continue;
			if (OidIsValid(k->out[i].fn_oid)) {
				a->external = true;
				break;
			}
			d = (struct varlena *) DatumGetPointer(((const Datum *) a->values)[i]);
			if (VARATT_IS_EXTERNAL_INDIRECT(d)) {
				struct varatt_indirect ind;
				VARATT_EXTERNAL_GET_POINTER(ind, d);
				d = ind.pointer;
			}
			((Size *) a->sizes)[nv] = toast_raw_datum_size(PointerGetDatum(d));
			((bool *) a->output)[nv] = VARATT_IS_EXTERNAL(d) || VARATT_IS_COMPRESSED(d);
			((Size *) a->columns)[nv] = ((bool *) a->output)[nv] ? toast_datum_size(PointerGetDatum(d)) : 0;
			nv++;
		}
		a->count = nv;
BM25_REQUEST_END
BM25_REQUEST_BEGIN(bm25_pg_build_options, Bm25PgBuildOptions)
		a->options = (void *) sift_index_options(a->index);
BM25_REQUEST_END
BM25_REQUEST_BEGIN(bm25_pg_publish_directory, Bm25PgPublishDirectory)
		sift_progress_build_phase("publish", 0);
		sift_dir_update(a->index, &(SiftDirChange) {.fn = publish_dir_cb, .arg = a, .nadd = (int) a->count, .extra = InvalidBuffer});
BM25_REQUEST_END
BM25_REQUEST_BEGIN(bm25_pg_build_result, Bm25PgBuildResult)
		*(IndexBuildResult *) (a->result = palloc0(sizeof(IndexBuildResult))) = (IndexBuildResult) {.heap_tuples = a->heap_tuples, .index_tuples = a->index_tuples};
BM25_REQUEST_END
BM25_REQUEST_BEGIN(bm25_pg_run_home, Bm25PgRunHome)
		RunHome *h = MemoryContextAllocZero(a->context, sizeof(RunHome));
		if (a->fileset == NULL)
			a->shared = h->fileset = MemoryContextAlloc(a->context, sizeof(FileSet));
		else
			*h = (RunHome) {.fileset = &((SiftBuildShared *) a->fileset)->fileset.fs, .arena = sift_build_spool_arena(a->fileset), .worker = (int) a->worker, .resident_budget = (Size) a->budget};
		a->home = h;
BM25_REQUEST_END
BM25_REQUEST_BEGIN(bm25_pg_init_parallel, Bm25PgInitParallel)
		SiftParLeader *ldr = a->leader;
		SiftBuildShared *sh = ldr->shared;
		const SiftBuildParLayoutC *lay = a->layout;
		*sh = (SiftBuildShared){
			.common = {RelationGetRelid((Relation) a->heap), RelationGetRelid((Relation) a->index), a->leader_participates},
			.nparticipants = (int) lay->participants,
			.scan_budget = (Size) a->budget,
			.budget = lay->budget,
			.unique_offset = lay->unique_offset,
			.spool_offset = lay->spool_offset,
			.queue_offset = lay->queue_offset,
			.resident_budget = lay->resident_budget,
			.unique_partitions = (int) lay->partitions,
			.f21 = a->concurrent
#ifdef SIFT_TESTING
			,
			.part_live_offset = lay->parts_offset
#endif
		};
		MemSet((char *) sh + lay->unique_offset, 0, lay->spool_offset - lay->unique_offset);
		ConditionVariableInit(&sh->ranges.cv);
		ConditionVariableInit(&sh->scan_cv);
		SharedFileSetInit(&sh->fileset, ldr->pcxt->seg);
		SpinLockInit(&sh->mutex);
		*a = (Bm25PgInitParallel){.heap = 0, .index = 0, .leader = 0, .layout = 0, .shared = sh, .scan = ldr->pcxt, .fileset = sift_build_spool_arena(sh)};
BM25_REQUEST_END
BM25_REQUEST_BEGIN(bm25_pg_parallel_size, Bm25PgParallelSize)
		*a = (Bm25PgParallelSize){.size = MAXALIGN(add_size(BUFFERALIGN(sizeof(SiftBuildShared)), table_parallelscan_estimate(a->heap, ((SiftParLeader *) a->leader)->snapshot))), .offset = sizeof(SiftSpoolRef)};
BM25_REQUEST_END
BM25_REQUEST_BEGIN(bm25_pg_partition_size, Bm25PgPartitionSize)
		a->size = sizeof(SiftBuildPart);
BM25_REQUEST_END
BM25_REQUEST_BEGIN(bm25_pg_parallel_scan, Bm25PgParallelScan)
		int nest = NewGUCNestLevel();
		set_config_option("synchronize_seqscans", "off", PGC_USERSET, PGC_S_SESSION, GUC_ACTION_SAVE, true, 0, false);
		table_parallelscan_initialize(a->heap, SCAN_OF((SiftBuildShared *) ((SiftParLeader *) a->scan)->shared), ((SiftParLeader *) a->scan)->snapshot);
		AtEOXact_GUC(false, nest);
BM25_REQUEST_END
BM25_REQUEST_BEGIN(bm25_pg_adopt_runs, Bm25PgAdoptRuns)
		SiftParLeader *ldr = a->leader;
		rwait(ldr->shared, 6, ldr->pcxt->nworkers_launched);
		sift_read_parallel_messages();
		TEST_PHASE_GATE(SIFT_TEST_PHASE_BM25_SCAN_DONE);
		*a = (Bm25PgAdoptRuns){.leader = ldr, .home = ldr->shared, .runs = ldr->parts, .workers = ldr->pcxt->nworkers_launched};
BM25_REQUEST_END
BM25_REQUEST_BEGIN(bm25_pg_shared_info, Bm25PgSharedInfo)
		const SiftBuildShared *sh = a->shared;
		*(Bm25aSharedInfo *) a->info =
			(Bm25aSharedInfo){sh->nparticipants,
							  sh->budget,
							  sh->scan_budget,
							  sh->resident_budget,
							  sh->unique_partitions,
							  sh->f21,
							  a->leader ? ((const SiftParLeader *) a->leader)->pcxt->nworkers_launched : 0,
							  sh->reltuples,
							  sh->indexed,
							  sh->peak_kb};
BM25_REQUEST_END
BM25_REQUEST_BEGIN(bm25_pg_add_counts, Bm25PgAddCounts)
		SiftBuildShared *sh = a->shared;
		SpinLockAcquire(&sh->mutex);
		if (!a->count_worker) {
			sh->reltuples += a->tuples;
			sh->indexed += a->indexed;
		} else
			sh->nscanned++;
		SpinLockRelease(&sh->mutex);
		if (a->count_worker)
			ConditionVariableSignal(&sh->scan_cv);
BM25_REQUEST_END
BM25_REQUEST_BEGIN(bm25_pg_finish_parallel, Bm25PgFinishParallel)
		#ifdef SIFT_TESTING
		sift_test_build_peak = Max(sift_test_build_peak, ((SiftBuildShared *) ((SiftParLeader *) a->leader)->shared)->peak_kb);
#endif
BM25_REQUEST_END
BM25_REQUEST_BEGIN(bm25_pg_begin_worker, Bm25PgBeginWorker)
		SiftParWorker *w = palloc0(sizeof(*w));
		sift_par_worker_begin(w, a->toc);
		SharedFileSetAttach(&((SiftBuildShared *) w->shared)->fileset, a->segment);
		*a = (Bm25PgBeginWorker){.segment = 0, .toc = 0, .worker = w, .shared = w->shared, .part = &((SiftBuildPart *) w->parts)[ParallelWorkerNumber], .heap = w->heap, .index = w->index, .info = w->info, .worker_id = ParallelWorkerNumber};
BM25_REQUEST_END

BM25_REQUEST_BEGIN(bm25_pg_ranges_info, Bm25PgRangesInfo)
		SiftBuildShared *sh = a->shared;
		SiftBuildRanges *rg = sh ? &sh->ranges : NULL;

		SpinLockAcquire(&sh->mutex);
		*(Bm25aRangesInfo *) a->info = (Bm25aRangesInfo) {rg->gen, rg->closed, rg->nruns, rg->nsegs, rg->nranges, rg->writers, rg->stream, rg->external_fst, rg->writer_mem, rg->fst_estimate, IsParallelWorker(), ParallelWorkerNumber};
		SpinLockRelease(&sh->mutex);
BM25_REQUEST_END
BM25_REQUEST_BEGIN(bm25_pg_wait_ranges, Bm25PgWaitRanges)
		SiftBuildShared *sh = a->shared;

rwait(sh, (int) a->kind, (int) a->argument);
BM25_REQUEST_END
BM25_REQUEST_BEGIN(bm25_pg_range_lock, Bm25PgRangeLock)
		SiftBuildShared *sh = a->shared;
		SiftBuildRanges *rg = sh ? &sh->ranges : NULL;

		int sub = (int) a->action, arg = (int) a->argument, r = 0;
		bool skip = false;
#ifdef SIFT_TESTING
		skip = sub == 0 && sift_test_fail_merge > 0 && !sift_test_merge_participant();
#endif
		if (skip)
			r = -1;
		else {
			SpinLockAcquire(&sh->mutex);
			if (sub == 1 && rg->gen == arg && rg->external_fst && !rg->fst_claimed)
				r = rg->fst_claimed = true;
			else if (sub == 3)
				sh->unique_done++;
			else if (sub == 4)
				rg->closed = true;
			else if (sub == 7)
				sh->unique_sources = arg;
			else
				r = sub == 0   ? ((rg->gen == arg && rg->next < rg->nranges) ? rg->next++ : -1)
					: sub == 2 ? sh->unique_next++
					: sub == 5 ? rg->range[arg].fin
					: sub == 6 ? (rg->next > arg)
							   : 0;
			SpinLockRelease(&sh->mutex);
			if (sub == 3 || sub == 4 || sub == 7)
				ConditionVariableBroadcast(&rg->cv);
		}
		a->result = r;
BM25_REQUEST_END
BM25_REQUEST_BEGIN(bm25_pg_publish_range, Bm25PgPublishRange)
		SiftBuildShared *sh = a->shared;
		SiftBuildRanges *rg = sh ? &sh->ranges : NULL;

		bool fst = sh->f21;
#ifdef SIFT_TESTING
		fst = sift_test_create_format1 ? false : sift_test_segfmt > 0 ? Min(sift_test_segfmt, sh->f21 ? SIFT_SEGFMT_FMT11 : SIFT_WRITE_SEGFMT) >= SIFT_SEGFMT_F21 : fst;
#endif
		SpinLockAcquire(&sh->mutex);
		rg->gen++;
		rg->next = rg->stream_done = 0;
		rg->nranges = (int) a->start + 1;
		rg->fst_claimed = rg->fst_finished = false;
		rg->writers = (int) a->end;
		rg->stream = a->ready;
		rg->external_fst = fst && !a->ready;
		MemSet(rg->range, 0, sizeof(rg->range));
		SpinLockRelease(&sh->mutex);
		ConditionVariableBroadcast(&rg->cv);
#ifdef SIFT_TESTING
		sift_test_range_pieces += rg->nranges;
#endif
BM25_REQUEST_END
BM25_REQUEST_BEGIN(bm25_pg_range_field, Bm25PgRangeField)
		SiftBuildShared *sh = a->shared;
		SiftBuildRanges *rg = sh ? &sh->ranges : NULL;

		int sub = (int) a->action, idx = (int) a->index;
		if (sub == 1 || sub == 2 || sub == 6) {
			SiftSpoolRef *slot = sub == 1 ? &rg->starts : sub == 2 ? &rg->fst : pk_slot(sh, idx, (int) a->field);
			if (a->flag)
				*slot = *(const SiftSpoolRef *) a->data;
			else
				*(SiftSpoolRef *) a->data = *slot;
			if (sub == 2) {
				if (a->flag)
					rg->fst_estimate = a->value;
				else
					a->value = rg->fst_estimate;
			}
		} else if (sub == 3 && a->flag) {
			rg->range[idx].post = *(const SiftSpoolRef *) a->data;
			rg->range[idx].ent = *(const SiftSpoolRef *) a->output;
			SpinLockAcquire(&sh->mutex);
			rg->range[idx].nterms = a->value;
#ifdef SIFT_TESTING
			if (rg->nsegs == 0 && IsParallelWorker())
				rg->range[idx].worker_postings = a->size;
#endif
			rg->range[idx].fin = true;
			SpinLockRelease(&sh->mutex);
			ConditionVariableBroadcast(&rg->cv);
		} else if (sub == 3) {
			if (a->data)
				*(SiftSpoolRef *) a->data = rg->range[idx].post;
			if (a->output)
				*(SiftSpoolRef *) a->output = rg->range[idx].ent;
			a->value = rg->range[idx].nterms;
			a->size = TEST_KNOB(rg->range[idx].worker_postings, 0);
		} else if (sub == 4 && a->flag)
			rg->run[idx] = (typeof(rg->run[idx])) {.worker = (int) a->field, .id = (int) a->number, .storage = *(const SiftSpoolRef *) a->data};
		else if (sub == 4) {
			*(SiftSpoolRef *) a->data = rg->run[idx].storage;
			a->field = rg->run[idx].worker;
			a->number = rg->run[idx].id;
		} else if (sub == 5) {
			rg->nruns = (int) a->index;
			rg->nsegs = (int) a->field;
			rg->writer_mem = (Size) a->value;
			rg->ref = *(const SiftScoreRef *) a->data;
		} else if (sub == 7 && rg->external_fst) {
			SpinLockAcquire(&sh->mutex);
			a->flag = rg->range[idx].ent_read;
			rg->range[idx].ent_read = true;
			SpinLockRelease(&sh->mutex);
		} else if (sub == 7)
			a->flag = true;
		else if (sub == 8) {
			SpinLockAcquire(&sh->mutex);
			rg->fst_finished |= (idx == 0);
			rg->stream_done += (idx != 0);
			SpinLockRelease(&sh->mutex);
			ConditionVariableBroadcast(&rg->cv);
		} else if (sub == 9) {
#ifdef SIFT_TESTING
			if (idx == 0)
				sift_test_build_worker_postings = Min(INT_MAX, (uint64) sift_test_build_worker_postings + a->value);
			else if (idx == 1)
				(void) (a->flag ? ((a->value = rg->range[a->field].start_bytes), (a->size = sizeof(rg->cut) + sizeof(rg->starts))) : (rg->range[a->field].start_bytes = (Size) a->value));
			else if (idx == 2)
				SIFT_SPILL_GATE(SIFT_TEST_PHASE_BM25_MERGE_SPILL);
			else if (idx == 3)
				TEST_PHASE_GATE(SIFT_TEST_PHASE_BM25_FST_PROGRESS);
			else if (idx == 4)
				sift_test_build_peak = Max(sift_test_build_peak, sh->peak_kb);
#endif
		}
BM25_REQUEST_END
BM25_REQUEST_BEGIN(bm25_pg_attach_queue, Bm25PgAttachQueue)
		SiftBuildShared *sh = a->shared;


		int w = a->action == 0 ? (int) a->worker : ParallelWorkerNumber;
		ParallelContext *pcxt = a->action == 0 ? a->leader : NULL;
		*a = (Bm25PgAttachQueue){.shared = 0, .leader = 0, .queue = rqueue(sh, w), .process = MyProc, .segment = pcxt ? pcxt->seg : a->leader, .handle = pcxt ? pcxt->worker[w].bgwhandle : NULL, .size = RANGE_QUEUE_BYTES};
BM25_REQUEST_END
