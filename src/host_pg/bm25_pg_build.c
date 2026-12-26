/*
 * host_pg/bm25_pg_build.c - Consolidated thin PG leaf primitives and worker
 * trampoline for BM25 Slice A Core (sys, doc, extract, build, ranges, uniq, facet).
 */
#include "host_pg/bm25_pg_a.h"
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
#include "agg/hybrid/hybrid.h"
#include "bm25/build/int.h"
#include "bm25/doctext.h"
#include "bm25/eval/eval.h"
#include "bm25/facet/f2_facet.h"
#include "bm25/facet/recheck.h"
#include "bm25/planner/planner.h"
#include "bm25/semi_cache.h"
#include "col/am.h"
#include "core/bounds.h"
#include "core/cachebudget.h"
#include "core/catalog.h"
#include "core/catname.h"
#include "core/dispatch.h"
#include "core/limits.h"
#include "core/maint/maint.h"
#include "core/meta_peek.h"
#include "core/progress.h"
#include "core/quarantine/quarantine.h"
#include "core/spill_gate.h"
#include "core/store/ops.h"
#include "core/subxact.h"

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
extern SiftStatus sift_rs_bm25a_build_worker(dsm_segment *, shm_toc *, SiftErrBuf *);
extern void bm25a_ts_register_hooks(SyscacheCallbackFunction cb, uint64 (*o) (void *), bool (*ev) (void *), Size (*b) (void *));
extern SiftStatus bm25a_build_table_scan_try(Relation h, Relation idx, IndexInfo *info, SiftBuildShared *sh, bool prog, void (*cb) (void *, uint32, uint16, Datum *, bool *, bool), void *ctx, double *rt, SiftErrBuf *e);
PGDLLEXPORT void sift_build_worker(dsm_segment *seg, shm_toc *toc);
void sift_build_worker(dsm_segment *seg, shm_toc *toc) { SIFT_RS_CALL(NULL, sift_rs_bm25a_build_worker(seg, toc, &_sift_eb)); }
SiftSpoolArena *sift_build_spool_arena(SiftBuildShared *sh) { return sh->spool_offset ? (SiftSpoolArena *) ((char *) sh + sh->spool_offset) : NULL; }
int64 sift_attr_datum(Oid t, Datum d) { return t == BOOLOID ? (DatumGetBool(d) ? 1 : 0) : t == INT2OID ? DatumGetInt16(d) : (t == INT4OID || t == DATEOID) ? DatumGetInt32(d) : DatumGetInt64(d); }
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
static void build_scan_tramp(Relation idx, ItemPointer tid, Datum *vs, bool *ns, bool alive, void *st) { ((BuildScanBridge *) st)->cb(((BuildScanBridge *) st)->ctx, ItemPointerGetBlockNumber(tid), ItemPointerGetOffsetNumber(tid), vs, ns, alive); }
SiftStatus bm25a_build_table_scan_try(Relation h, Relation idx, IndexInfo *info, SiftBuildShared *sh, bool prog, void (*cb) (void *, uint32, uint16, Datum *, bool *, bool), void *ctx, double *rt, SiftErrBuf *e) {
	BuildScanBridge br = {cb, ctx};
	PG_TRY_LEAF(e, *rt = table_index_build_scan(h, idx, info, sh != NULL, prog, build_scan_tramp, &br, sh ? sift_table_beginscan_parallel(h, SCAN_OF(sh)) : NULL));
}
static SiftSpoolRef *pk_slot(SiftBuildShared *sh, int s, int p) { return &((SiftSpoolRef *) ((char *) sh + sh->unique_offset))[s * sh->unique_partitions + p]; }
static shm_mq *rqueue(SiftBuildShared *sh, int w) { return (shm_mq *) ((char *) sh + sh->queue_offset + (Size) w * RANGE_QUEUE_BYTES); }
static void publish_dir_cb(SiftMetaPageData *m, SiftDirectoryData *d, Page ex, void *arg) {
	int ns = (int) ((Bm25aCall *) arg)->i[0];
	const SiftSegEntry *segs = ((Bm25aCall *) arg)->p[1];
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
	ok = kind == 0 ? (sh->ranges.gen > arg || sh->ranges.closed) : kind == 1 ? (sh->unique_sources > 0) : kind == 2 ? (sh->unique_done == sh->unique_partitions) : kind == 3 ? sh->ranges.range[arg].fin : kind == 4 ? sh->ranges.fst_finished : kind == 5 ? (sh->ranges.stream_done == arg) : (sh->nscanned == arg);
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
static bool bm25a_same_key(Relation idx, const Datum *a, const bool *an, const Datum *b, const bool *bn) {
	for (int k = 0; k < IndexRelationGetNumberOfKeyAttributes(idx); k++) {
		TypeCacheEntry *tc;
		if (an[k] || bn[k]) {
			if (an[k] != bn[k])
				return false;
			continue;
		}
		tc = lookup_type_cache(TupleDescAttr(RelationGetDescr(idx), k)->atttypid, TYPECACHE_EQ_OPR_FINFO);
		if (!OidIsValid(tc->eq_opr))
			ereport(ERROR, (errcode(ERRCODE_UNDEFINED_FUNCTION), errmsg("could not identify an equality operator for type %s", format_type_be(tc->type_id))));
		if (!DatumGetBool(FunctionCall2Coll(&tc->eq_opr_finfo, idx->rd_indcollation[k], a[k], b[k])))
			return false;
	}
	return true;
}

SiftStatus bm25a_leaf_sys(int op, Bm25aCall *a, SiftErrBuf *err) {
	SiftStatus st;
	SIFT_HOST_TRY(err, st) {
		if (op == 4)
			a->p[2] = a->b[0] ? sift_mem_allocset_create(a->p[0], a->p[1]) : AllocSetContextCreateInternal(a->p[0], a->p[1], ALLOCSET_SMALL_SIZES);
		else if (op == 13) {
			static const int cs[] = {ERRCODE_INTERNAL_ERROR, ERRCODE_FEATURE_NOT_SUPPORTED, ERRCODE_INVALID_PARAMETER_VALUE, ERRCODE_PROGRAM_LIMIT_EXCEEDED, ERRCODE_NULL_VALUE_NOT_ALLOWED, ERRCODE_INSUFFICIENT_RESOURCES, ERRCODE_WRONG_OBJECT_TYPE, ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE};
			/* check-errors: allow (forwards Rust error code, detail and hint) */
			ereport(ERROR, (errcode((a->i[0] >= 0 && a->i[0] < (int64) lengthof(cs)) ? cs[a->i[0]] : ERRCODE_INTERNAL_ERROR), errmsg("%s", (const char *) a->p[0]), a->p[1] ? errdetail("%s", (const char *) a->p[1]) : 0, a->p[2] ? errhint("%s", (const char *) a->p[2]) : 0));
		} else if (op == 17)
			a->u[0] = a->i[0] == 1 ? sift_limit_or(term_tf, a->u[0]) : a->i[0] == 2 ? sift_limit_or(doc_length, a->u[0]) : a->i[0] == 3 ? sift_limit_or(boost, a->u[0]) : a->i[0] == 4 ? sift_limit_or(doc_terms, a->u[0]) : a->i[0] == 5 ? sift_limit_or(max_segments, a->u[0]) : a->i[0] == 6 ? sift_limit_or(cscan_limit_hint, a->u[0]) : a->i[0] == 7 ? sift_limit_or(semi_set, a->u[0]) : a->i[0] == 8 ? sift_limit_or(term_bytes, a->u[0]) : a->i[0] == 9 ? sift_limit_or(bm25_facet_chunk_sbs, a->u[0]) : a->i[0] == 10 ? sift_limit_or(bm25_facet_sort_kb, a->u[0]) : a->u[0];
		else if (op == 21)
			a->i[0] =
#ifdef SIFT_TESTING
				a->i[0] == 1 ? sift_test_no_heap_positions : a->i[0] == 2 ? sift_test_range_bytes : a->i[0] == 3 ? sift_test_segfmt : a->i[0] == 4 ? sift_test_fail_merge : a->i[0] == 5 ? sift_test_fail_who : a->i[0] == 6 ? sift_test_create_format1 : a->i[0] == 7 ? sift_test_page_text : a->i[0] == 8 ? 1 : 0
#else
				0
#endif
				;
		else if (op == 23) {
			static const int v[] = {0, sift_resource_id(bm25_unique_probe, seen_generations_visits, count), sift_resource_id(bm25_unique_probe, candidates_visits, count), sift_resource_id(bm25_build_partition, ranges_write_visits, count), sift_resource_id(bm25_facet_reduce, facet_results_visits, count), sift_resource_id(bm25_facet_reduce, count_forward_visits, count), sift_resource_id(bm25_facet_reduce, count_dict_visits, count), sift_resource_id(bm25_facet_reduce, open_streams_visits, count), sift_resource_id(bm25_facet_reduce, flush_counts_visits, count), sift_resource_id(bm25_facet_reduce, read_buffer_visits, count), sift_resource_id(bm25_facet_reduce, facet_buffer_count_visits, count), sift_resource_id(bm25_facet_reduce, load_pending_visits, count), sift_resource_id(bm25_facet_reduce, begin_sort_visits, count), sift_resource_id(bm25_facet_reduce, facet_begin_visits, count), sift_resource_id(bm25_facet_reduce, fold_visits, count), sift_resource_id(bm25_facet_reduce, facet_finish_visits, count), sift_resource_id(bm25_build_partition, write_terms_visits, count)};
			if (a->i[0] >= 1 && a->i[0] < (int64) lengthof(v))
				sift_phase_visit(v[a->i[0]]);
		} else if (op == 24 && a->i[0] == 5)
			TEST_PHASE_GATE(SIFT_TEST_PHASE_BM25_ATTR_SOURCE);
		else if (op == 25)
			a->p[1] = (void *) RelationGetRelationName((Relation) a->p[0]);
		else if (op == 27) {
			Relation r = a->p[0];
			const SiftOptions *opt = (r->rd_index && r->rd_rel->relam) ? sift_index_options(r) : NULL;
			*(Bm25aIndexInfo *) a->p[1] = r->rd_index ? (Bm25aIndexInfo) {RelationGetRelid(r), r->rd_index->indrelid, IndexRelationGetNumberOfKeyAttributes(r), IndexRelationGetNumberOfAttributes(r), r->rd_index->indisunique, r->rd_index->indnullsnotdistinct, r->rd_index->indisvalid, r->rd_index->indisready, r->rd_indextuple ? !heap_attisnull(r->rd_indextuple, Anum_pg_index_indpred, NULL) : false, r->rd_rel->relam ? r->rd_rel->relam == sift_catalog()->am : false, (uint8) r->rd_rel->relkind, opt ? opt->positions : false, opt ? opt->analyzer : 0, opt ? opt->build_segments : 0, opt ? (float4) opt->k1 : 0, opt ? (float4) opt->b : 0} : (Bm25aIndexInfo) {.relid = RelationGetRelid(r), .relkind = (uint8) r->rd_rel->relkind};
		} else if (op == 33)
			*a = (Bm25aCall) {.p = {a->p[0], VARDATA_ANY((text *) a->p[0])}, .i = {VARSIZE_ANY_EXHDR((text *) a->p[0])}};
		else if (op == 34)
			a->p[0] = DatumGetTextPP((Datum) a->u[0]);
		else if (op == 35) {
			text *t = a->p[0] ? cstring_to_text_with_len(a->p[0], (int) a->i[0]) : palloc(VARHDRSZ + (Size) a->i[0]);
			if (!a->p[0])
				SET_VARSIZE(t, VARHDRSZ + (Size) a->i[0]);
			a->p[1] = t;
		} else if (op == 50) {
			IndexScanDesc sc = RelationGetIndexScan(a->p[0], (int) a->i[0], (int) a->i[1]);
			sc->opaque = a->p[1];
			a->p[2] = sc;
		} else if (op == 51)
			a->p[1] = ((IndexScanDesc) a->p[0])->opaque;
		else if (op == 52 && a->p[1] != NULL && ((IndexScanDesc) a->p[0])->numberOfKeys > 0)
			memcpy(((IndexScanDesc) a->p[0])->keyData, a->p[1], ((IndexScanDesc) a->p[0])->numberOfKeys * sizeof(ScanKeyData));
		else if (op == 53)
			*a = (Bm25aCall) {.p = {a->p[0], ((IndexScanDesc) a->p[0])->indexRelation, ((IndexScanDesc) a->p[0])->heapRelation, ((IndexScanDesc) a->p[0])->keyData}, .i = {((IndexScanDesc) a->p[0])->numberOfKeys}};
		else if (op == 54)
			*(Bm25aScanKey *) a->p[1] = (Bm25aScanKey) {((const ScanKeyData *) a->p[0])[a->i[0]].sk_attno, ((const ScanKeyData *) a->p[0])[a->i[0]].sk_strategy, (((const ScanKeyData *) a->p[0])[a->i[0]].sk_flags & SK_ISNULL) != 0, ((const ScanKeyData *) a->p[0])[a->i[0]].sk_argument};
		else if (op == 55) {
			ItemPointerSet(&((IndexScanDesc) a->p[0])->xs_heaptid, (BlockNumber) a->u[0], (OffsetNumber) a->u[1]);
			((IndexScanDesc) a->p[0])->xs_recheck = false;
		} else if (op == 56) {
			ItemPointerData tids[MaxHeapTuplesPerPage];
			for (int i = 0; i < (int) a->i[0]; i++)
				ItemPointerSet(&tids[i], (BlockNumber) a->u[0], ((const uint16 *) a->p[1])[i]);
			tbm_add_tuples(a->p[0], tids, (int) a->i[0], a->b[0]);
		} else if (op == 58) {
			pgstat_count_index_scan(((IndexScanDesc) a->p[0])->indexRelation);
			sift_count_search((IndexScanDesc) a->p[0]);
			a->p[1] = ((IndexScanDesc) a->p[0])->indexRelation;
		} else if (op == 59)
			*a = (Bm25aCall) {.u = {((SiftIndexState *) a->p[0])->dir->meta.flags, RelationGetRelid(((SiftIndexState *) a->p[0])->index)}};
		else if (op == 64) {
			ErrorSaveContext esc = {T_ErrorSaveContext};
			Datum d = 0;
			a->b[0] = DirectInputFunctionCallSafe(regconfigin, a->p[0], InvalidOid, -1, (Node *) &esc, &d);
			a->u[0] = a->b[0] ? DatumGetObjectId(d) : InvalidOid;
		} else if (op == 65 || op == 66) {
			TSConfigCacheEntry *c = lookup_ts_config_cache((Oid) a->u[0]);
			a->i[op == 65 ? 0 : 1] = op == 65 ? c->lenmap : ((int) a->i[0] < c->lenmap ? c->map[a->i[0]].len : 0);
		} else if (op == 67) {
			TSConfigCacheEntry *c = lookup_ts_config_cache((Oid) a->u[0]);
			TSDictionaryCacheEntry *d = lookup_ts_dictionary_cache(c->map[a->i[0]].dictIds[a->i[1]]);
			DictSubState ds = {false, false, NULL};
			TSLexeme *r = (TSLexeme *) DatumGetPointer(FunctionCall4(&d->lexize, PointerGetDatum(d->dictData), PointerGetDatum(a->p[0]), Int32GetDatum((int) a->i[2]), PointerGetDatum(&ds)));
			*(Bm25aLexRes *) a->p[2] = (Bm25aLexRes) {0, 0};
			if (r != NULL) {
				int l = r->lexeme ? (int) strlen(r->lexeme) : -1;
				if (l >= 0)
					memcpy(a->p[1], r->lexeme, Min(l, (int) a->i[3]));
				*(Bm25aLexRes *) a->p[2] = l < 0 ? (Bm25aLexRes) {1, 0} : (Bm25aLexRes) {(r->flags & TSL_FILTER) ? 2 : 3, l};
				for (TSLexeme *x = r; x->lexeme; x++)
					pfree(x->lexeme);
				pfree(r);
			}
		} else if (op == 70) {
			int sub = (int) a->i[0];
			if (sub == 0 && a->i[1] >= 0 && a->i[1] < 4) {
				pg_misc_cache_kinds[a->i[1]] = (SiftCacheKind) {a->p[0], a->p[1], a->p[2], a->p[3], NULL, a->p[4], NULL};
				sift_cache_register(&pg_misc_cache_kinds[a->i[1]]);
			} else if (sub == 1) {
				Snapshot snap = a->p[0];
				a->b[0] = snap->snapshot_type == SNAPSHOT_MVCC && !snap->suboverflowed && !snap->takenDuringRecovery && !IsolationIsSerializable() && !TransactionIdIsValid(GetTopTransactionIdIfAny()) && !TransactionIdIsValid(GetCurrentTransactionIdIfAny());
				if (a->b[0])
					a->u[0] = U64FromFullTransactionId(FullTransactionIdFromAllowableAt(ReadNextFullTransactionId(), snap->xmax));
			} else if (sub == 2) {
#ifdef SIFT_TESTING
				uint64 *st_p[] = {&sift_semi_cache_hits, &sift_segcache_stats.evicted, &sift_segcache_stats.refused, &sift_docdir_stats.hits, &sift_docdir_stats.loads};
				if (a->i[1] >= 0 && a->i[1] < 5)
					(*st_p[a->i[1]])++;
#endif
			} else if (sub == 4) {
				Relation idx = a->p[0];
				const SiftOptions *opts = sift_index_options(idx);
				int nkey = IndexRelationGetNumberOfKeyAttributes(idx);
				for (int k = 0; k < Min(nkey, (int) a->i[1]); k++)
					((const char **) a->p[1])[k] = NameStr(TupleDescAttr(RelationGetDescr(idx), k)->attname);
				*a = (Bm25aCall) {.p = {idx, a->p[1], (void *) opts, (void *) sift_options_fields(opts), (void *) RelationGetRelationName(idx)}, .i = {0, 0, nkey}};
			}
		}
	} SIFT_HOST_CATCH();
	return st;
}

SiftStatus bm25a_leaf_doc(int op, Bm25aCall *a, SiftErrBuf *err) {
	SiftStatus st;
	SIFT_HOST_TRY(err, st) {
		if (op == 0) {
			Relation idx = a->p[0];
			SiftDocKeys *k = a->p[1];
			*k = (SiftDocKeys) {.index = idx};
			for (int i = 0; i < IndexRelationGetNumberOfKeyAttributes(idx); i++) {
				Oid t = TupleDescAttr(RelationGetDescr(idx), i)->atttypid, of;
				bool iv;
				if (t != TEXTOID && t != VARCHAROID) {
					getTypeOutputInfo(t, &of, &iv);
					fmgr_info_cxt(of, &k->out[i], a->p[2]);
				}
				if (a->b[0]) {
					TypeCacheEntry *tc = lookup_type_cache(t, TYPECACHE_HASH_EXTENDED_PROC_FINFO);
					if (OidIsValid(tc->hash_extended_proc))
						fmgr_info_copy(&k->hash[i], &tc->hash_extended_proc_finfo, a->p[2]);
				}
			}
		} else if (op == 1)
			a->p[1] = ((SiftDocKeys *) a->p[0])->index;
		else if (op == 2)
			*a = (Bm25aCall) {.p = {a->p[0], &((SiftDocKeys *) a->p[0])->out[a->i[0]]}, .b = {OidIsValid(((SiftDocKeys *) a->p[0])->out[a->i[0]].fn_oid)}};
		else if (op == 3) {
			IndexInfo *ii = a->p[1];
			if (ii->ii_Expressions == NIL)
				for (int i = 0; i < ii->ii_NumIndexKeyAttrs; i++)
					((Datum *) a->p[4])[i] = sift_tbl_slot_getattr(a->p[0], a->p[2], ii->ii_IndexAttrNumbers[i], &((bool *) a->p[5])[i]);
			else {
				GetPerTupleExprContext((EState *) a->p[3])->ecxt_scantuple = a->p[2];
				FormIndexDatum(ii, a->p[2], a->p[3], a->p[4], a->p[5]);
			}
		} else if (op == 4) {
			SiftDocKeys *k = a->p[0];
			int c = (int) a->i[0];
			if (!OidIsValid(k->hash[c].fn_oid))
				ereport(ERROR, (errcode(ERRCODE_UNDEFINED_FUNCTION), errmsg("could not identify a hash function for type %s", format_type_be(TupleDescAttr(RelationGetDescr(k->index), c)->atttypid)), errhint("A UNIQUE sift index needs key columns of types that have a hash operator class.")));
			a->u[2] = DatumGetUInt64(FunctionCall2Coll(&k->hash[c], k->index->rd_indcollation[c], (Datum) a->u[0], UInt64GetDatum(a->u[1])));
		} else if (op == 6) {
			ArrayType *arr = DatumGetArrayTypeP((Datum) a->u[0]);
			*a = (Bm25aCall) {.p = {arr}, .u = {a->u[0], ARR_ELEMTYPE(arr)}};
		} else if (op == 7) {
			Relation idx = a->p[0];
			int nk = IndexRelationGetNumberOfKeyAttributes(idx), nc = Min(IndexRelationGetNumberOfAttributes(idx) - nk, SIFT_ATTR_MAXCOLS);
			a->i[0] = nk;
			a->i[1] = nc;
			for (int c = 0; c < nc; c++) {
				((Oid *) a->p[1])[c] = TupleDescAttr(RelationGetDescr(idx), nk + c)->atttypid;
				((AttrNumber *) a->p[2])[c] = idx->rd_index->indkey.values[nk + c];
			}
		} else if (op == 8) {
			Relation idx = a->p[0], h = a->p[1];
			a->b[0] = h->rd_rel->relam == HEAP_TABLE_AM_OID;
			for (int c = 0; c < (int) a->i[1]; c++) {
				AttrNumber an = idx->rd_index->indkey.values[a->i[0] + c];
				((AttrNumber *) a->p[2])[c] = an;
				((Oid *) a->p[3])[c] = TupleDescAttr(RelationGetDescr(h), an - 1)->atttypid;
			}
		} else if (op == 9 || op == 10) {
			Relation h = a->p[0];
			int n = (int) a->i[0], nc = (int) a->i[1];
			BlockNumber blk = (BlockNumber) a->u[0];
			Buffer buf = op == 9 && blk < RelationGetNumberOfBlocks(h) ? ReadBuffer(h, blk) : InvalidBuffer;
			Page pg = NULL;
			OffsetNumber maxoff = 0;
			memset(a->p[6], SIFT_AV_UNKNOWN, (Size) n * nc);
			if (buf != InvalidBuffer) {
				LockBuffer(buf, BUFFER_LOCK_SHARE);
				pg = BufferGetPage(buf);
				maxoff = PageGetMaxOffsetNumber(pg);
			}
			for (int i = 0; i < n; i++) {
				HeapTupleData tup;
				ItemPointerData tid;
				if (op == 9) {
					OffsetNumber off = ((const OffsetNumber *) a->p[1])[i];
					ItemId lp = (buf != InvalidBuffer && off <= maxoff) ? PageGetItemId(pg, off) : NULL;
					if (lp && ItemIdIsRedirected(lp))
						lp = (off = ItemIdGetRedirect(lp)) <= maxoff ? PageGetItemId(pg, off) : NULL;
					if (!lp || !ItemIdIsNormal(lp))
						continue;
					tup = (HeapTupleData) {.t_len = ItemIdGetLength(lp), .t_tableOid = RelationGetRelid(h), .t_data = (HeapTupleHeader) PageGetItem(pg, lp)};
					ItemPointerSet(&tup.t_self, blk, off);
				} else {
					ItemPointerSet(&tid, blk, ((const OffsetNumber *) a->p[1])[i]);
					if (!table_tuple_fetch_row_version(h, &tid, SnapshotAny, a->p[7]))
						continue;
				}
				for (int c = 0; c < nc; c++) {
					bool isn;
					Datum d;
					if (!((const bool *) a->p[4])[c])
						continue;
					d = op == 9 ? heap_getattr(&tup, ((const AttrNumber *) a->p[2])[c], RelationGetDescr(h), &isn) : slot_getattr(a->p[7], ((const AttrNumber *) a->p[2])[c], &isn);
					((int64 *) a->p[5])[c * n + i] = isn ? 0 : sift_attr_datum(((const Oid *) a->p[3])[c], d);
					((uint8 *) a->p[6])[c * n + i] = isn ? SIFT_AV_NULL : SIFT_AV_VALUE;
				}
			}
			if (buf != InvalidBuffer)
				UnlockReleaseBuffer(buf);
		} else if (op == 17)
			a->b[0] = sift_tbl_is_table(a->p[0]) && sift_tbl_ops(a->p[0])->stages_rows;
		else if (op == 18) {
			LOCKTAG tag;
			SET_LOCKTAG_RELATION(tag, MyDatabaseId, (Oid) a->u[0]);
			a->b[1] = false;
			for (VirtualTransactionId *v = GetLockConflicts(&tag, ShareLock, NULL); VirtualTransactionIdIsValid(*v); v++)
				if (TransactionIdIsValid(ProcNumberGetProc(v->procNumber)->xid) && (a->b[1] = true) && a->b[0])
					VirtualXactLock(*v, true);
		} else if (op == 19) {
			Relation idx = a->p[0], h = a->p[1];
			DocText *d = palloc0(sizeof(DocText));
			bool win = a->b[1] && idx->rd_index->indnkeyatts == 1 && sift_tbl_is_table(h) && sift_tbl_ops(h)->fetch_order != NULL;
			SIFT_TEST_GATE(sift_test_worker_gate && MyBackendType == B_BG_WORKER, 7);
			*d = (DocText) {.index = idx, .heap = h, .info = a->p[2], .estate = a->p[3], .slot = a->p[4], .fetch = sift_table_index_fetch_begin(h), .an = a->p[5], .nblocks = sift_vis_nblocks(h), .settle = a->b[0] && sift_tbl_is_table(h) && sift_tbl_ops(h)->stages_rows && !TransactionIdIsValid(GetTopTransactionIdIfAny()), .wcx = win ? sift_mem_allocset_create(CurrentMemoryContext, "sift doctext window") : NULL, .wkey = win ? palloc(16384 * sizeof(SiftKey)) : NULL, .wtext = win ? palloc(16384 * sizeof(text *)) : NULL, .wukey = win ? palloc(16384 * sizeof(uint64)) : NULL, .whas_ukey = win ? palloc(16384 * sizeof(bool)) : NULL, .wmax = win ? 256 : 0};
			a->p[6] = d;
			a->p[7] = &d->keys;
		} else if (op == 20) {
			DocText *d = a->p[0];
			table_index_fetch_end(d->fetch);
			*a = (Bm25aCall) {.p = {d, d->wcx, d->slot, d->estate, d->heap}, .b = {d->snapshot}};
		} else if (op == 21) {
			DocText *d = a->p[0];
			if (a->p[1])
				*(Bm25aDocTextState *) a->p[1] = (Bm25aDocTextState) {d->snapshot, d->batch_left, d->nblocks, d->settle, d->wcx != NULL, d->nwin, d->wpos, d->wmax};
			*a = (Bm25aCall) {.p = {d, d->heap, d->wcx, d->wkey, d->wtext, d->wukey, d->whas_ukey, &doctext_unread}, .u = {(uint64) (uintptr_t) d->an}};
		} else if (op == 22) {
			DocText *d = a->p[0];
			const Bm25aDocTextState *s = a->p[1];
			*d = (DocText) {.index = d->index, .heap = d->heap, .info = d->info, .estate = d->estate, .slot = d->slot, .fetch = d->fetch, .an = d->an, .keys = d->keys, .wcx = d->wcx, .wkey = d->wkey, .wtext = d->wtext, .wukey = d->wukey, .whas_ukey = d->whas_ukey, .snapshot = s->snapshot, .batch_left = s->batch_left, .nblocks = s->nblocks, .settle = s->settle, .nwin = s->nwin, .wpos = s->wpos, .wmax = s->wmax};
		} else if (op == 24) {
			ItemPointerData tid;
			bool ag = false, ad = false;
			ItemPointerSet(&tid, (BlockNumber) a->u[0], (OffsetNumber) a->u[1]);
			a->b[0] = (BlockNumber) a->u[0] < ((DocText *) a->p[0])->nblocks && table_index_fetch_tuple(((DocText *) a->p[0])->fetch, &tid, SnapshotAny, ((DocText *) a->p[0])->slot, &ag, &ad);
		} else if (op == 26) {
			DocText *d = a->p[0];
			ResetPerTupleExprContext(d->estate);
			GetPerTupleExprContext(d->estate)->ecxt_scantuple = d->slot;
			FormIndexDatum(d->info, d->slot, d->estate, a->p[1], a->p[2]);
			*a = (Bm25aCall) {.p = {d, a->p[1], a->p[2], GetPerTupleMemoryContext(d->estate), &d->keys, d->an}};
		} else if (op == 28) {
			ItemPointerData tid;
			ItemPointerSet(&tid, (BlockNumber) a->u[0], (OffsetNumber) a->u[1]);
			a->u[2] = sift_tbl_fetch_order(((DocText *) a->p[0])->fetch, &tid);
		} else if (op == 31) {
			DocText *d = a->p[0];
			uint32 idx = (uint32) a->u[0];
			text *t = a->b[0] ? NULL : a->p[1];
			a->u[2] = t ? VARSIZE_ANY(t) : 0;
			d->wtext[idx] = a->b[0] ? &doctext_unread : t ? memcpy(MemoryContextAlloc(d->wcx, a->u[2]), t, a->u[2]) : NULL;
			if (!a->b[0]) {
				d->wukey[idx] = a->u[1];
				d->whas_ukey[idx] = a->b[1];
			}
		}
	} SIFT_HOST_CATCH();
	return st;
}

SiftStatus bm25a_leaf_extract(int op, Bm25aCall *a, SiftErrBuf *err) {
	SiftStatus st;
	SIFT_HOST_TRY(err, st) {
		if (op == 0) {
			struct varlena *t = (struct varlena *) DatumGetPointer((Datum) a->u[0]);
			Bm25aVarlenaInfo *o = a->p[0];
			if (VARATT_IS_EXTERNAL_INDIRECT(t)) {
				struct varatt_indirect ind;
				VARATT_EXTERNAL_GET_POINTER(ind, t);
				t = ind.pointer;
			}
			*o = (Bm25aVarlenaInfo) {.raw_size = toast_raw_datum_size(PointerGetDatum(t)) - VARHDRSZ, .codec = -1};
			if (VARATT_IS_EXTERNAL_ONDISK(t)) {
				struct varatt_external te;
				VARATT_EXTERNAL_GET_POINTER(te, t);
				*o = (Bm25aVarlenaInfo) {.kind = 2, .raw_size = o->raw_size, .ext_size = VARATT_EXTERNAL_GET_EXTSIZE(te), .codec = VARATT_EXTERNAL_IS_COMPRESSED(te) ? VARATT_EXTERNAL_GET_COMPRESS_METHOD(te) : -1, .toast_relid = te.va_toastrelid, .toast_valueid = te.va_valueid};
			} else if (VARATT_IS_COMPRESSED(t))
				*o = (Bm25aVarlenaInfo) {.kind = 1, .raw_size = o->raw_size, .codec = VARDATA_COMPRESSED_GET_COMPRESS_METHOD(t), .data_ptr = (const uint8 *) VARDATA_4B_C(t), .data_len = VARSIZE(t) - VARHDRSZ - sizeof(uint32)};
			else
				o->data_ptr = (const uint8 *) VARDATA_ANY(t);
		} else if (op == 1) {
			table_relation_fetch_toast_slice(a->p[0], (Oid) a->u[0], (int) a->i[0], (int) a->i[1], (int) a->i[2], a->p[1]);
			memcpy(a->p[2], VARDATA((struct varlena *) a->p[1]), (int) a->i[2]);
		} else if (op == 6) {
			Oid fn = ((const SiftDocKeys *) a->p[0])->out[a->i[0]].fn_oid;
			a->i[1] = (!OidIsValid(fn) || fn == F_TEXTOUT || fn == F_VARCHAROUT) ? 0 : fn == F_JSONB_OUT ? 1 : fn == F_TSVECTOROUT ? 2 : 3;
		} else if (op == 7) {
			Numeric num = memcpy(palloc((int) a->i[0]), a->p[0], (int) a->i[0]);
			a->p[1] = DatumGetCString(DirectFunctionCall1(numeric_out, NumericGetDatum(num)));
			pfree(num);
		} else if (op == 8)
			a->u[0] = GetMemoryChunkSpace(a->p[0]);
		else if (op == 13) {
			bytea *b = palloc(VARHDRSZ + (Size) a->u[0]);
			SET_VARSIZE(b, VARHDRSZ + (Size) a->u[0]);
			memcpy(VARDATA(b), a->p[1], (Size) a->u[0]);
			tuplesort_putdatum(a->p[0], PointerGetDatum(b), false);
			pfree(b);
		} else if (op == 15) {
			Datum v;
			bool isn;
			a->b[0] = tuplesort_getdatum(a->b[1] ? ((DocCursor *) a->p[0])->sort : a->p[0], true, false, &v, &isn, NULL);
			if (a->b[0])
				*a = (Bm25aCall) {.p = {a->p[0], VARDATA_ANY(DatumGetPointer(v))}, .u = {VARSIZE_ANY_EXHDR(DatumGetPointer(v))}, .b = {true}};
		}
	} SIFT_HOST_CATCH();
	return st;
}

SiftStatus bm25a_leaf_build(int op, Bm25aCall *a, SiftErrBuf *err) {
	SiftStatus st;
	SIFT_HOST_TRY(err, st) {
		if (op == 0 && ((Relation) a->p[0])->rd_tableam != GetHeapamTableAmRoutine() && !sift_tbl_is_table(a->p[0]))
			ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("sift indexes require a heap or sift_table table"), errhint("Index a heap table, or copy the rows into one with CREATE TABLE ... AS SELECT.")));
		else if (op == 1)
			a->f[0] = ((Relation) a->p[0])->rd_rel->reltuples;
		else if (op == 2) {
			a->i[0] = ((IndexInfo *) a->p[0])->ii_ParallelWorkers;
			a->b[0] = ((IndexInfo *) a->p[0])->ii_Concurrent;
		} else if (op == 5) {
#ifdef SIFT_TESTING
			static const int ps[] = {PHASE_SCAN, PHASE_SPILL, PHASE_MERGE, PHASE_WRITE, 101, 102, 103};
			static const int gs[] = {SIFT_TEST_PHASE_BM25_SCAN, SIFT_TEST_PHASE_BM25_SPILL, SIFT_TEST_PHASE_BM25_MERGE, SIFT_TEST_PHASE_BM25_WRITE, SIFT_TEST_PHASE_BM25_MERGE_PROGRESS, SIFT_TEST_PHASE_BM25_MERGE_DONE, SIFT_TEST_PHASE_BM25_WRITE_PROGRESS};
			for (size_t i = 0; i < lengthof(ps); i++)
				if ((int) a->i[0] == ps[i])
					TEST_PHASE_GATE(gs[i]);
#endif
		} else if (op == 10)
			ereport(NOTICE, (errmsg("%s", (const char *) a->p[0])));
		else if (op == 22) {
			a->u[0] = 12 * BLCKSZ;
			for (int i = 0; i < IndexRelationGetNumberOfKeyAttributes((Relation) a->p[0]); i++)
				if (getBaseType(TupleDescAttr(RelationGetDescr((Relation) a->p[0]), i)->atttypid) == JSONBOID)
					a->u[0] = 256 * 1024;
		} else if (op == 23) {
			Relation idx = a->p[0];
			const SiftDocKeys *k = a->p[1];
			int nv = 0;
			a->b[0] = false;
			for (int i = 0; i < IndexRelationGetNumberOfKeyAttributes(idx); i++) {
				struct varlena *d;
				if (((const bool *) a->p[3])[i])
					continue;
				if (OidIsValid(k->out[i].fn_oid)) {
					a->b[0] = true;
					break;
				}
				d = (struct varlena *) DatumGetPointer(((const Datum *) a->p[2])[i]);
				if (VARATT_IS_EXTERNAL_INDIRECT(d)) {
					struct varatt_indirect ind;
					VARATT_EXTERNAL_GET_POINTER(ind, d);
					d = ind.pointer;
				}
				((Size *) a->p[4])[nv] = toast_raw_datum_size(PointerGetDatum(d));
				((bool *) a->p[6])[nv] = VARATT_IS_EXTERNAL(d) || VARATT_IS_COMPRESSED(d);
				((Size *) a->p[5])[nv] = ((bool *) a->p[6])[nv] ? toast_datum_size(PointerGetDatum(d)) : 0;
				nv++;
			}
			a->i[0] = nv;
		} else if (op == 24)
			a->p[1] = (void *) sift_index_options(a->p[0]);
		else if (op == 26) {
			sift_progress_build_phase("publish", 0);
			sift_dir_update(a->p[0], &(SiftDirChange) {.fn = publish_dir_cb, .arg = a, .nadd = (int) a->i[0], .extra = InvalidBuffer});
		} else if (op == 27)
			*(IndexBuildResult *) (a->p[0] = palloc0(sizeof(IndexBuildResult))) = (IndexBuildResult) {.heap_tuples = a->f[0], .index_tuples = a->f[1]};
		else if (op == 28) {
			RunHome *h = MemoryContextAllocZero(a->p[0], sizeof(RunHome));
			if (a->p[1] == NULL)
				a->p[3] = h->fileset = MemoryContextAlloc(a->p[0], sizeof(FileSet));
			else
				*h = (RunHome) {.fileset = &((SiftBuildShared *) a->p[1])->fileset.fs, .arena = sift_build_spool_arena(a->p[1]), .worker = (int) a->i[0], .resident_budget = (Size) a->u[0]};
			a->p[2] = h;
		} else if (op == 36) {
			SiftParLeader *ldr = a->p[2];
			SiftBuildShared *sh = ldr->shared;
			const SiftBuildParLayoutC *lay = a->p[3];
			*sh = (SiftBuildShared) {.common = {RelationGetRelid((Relation) a->p[0]), RelationGetRelid((Relation) a->p[1]), a->b[1]}, .nparticipants = (int) lay->participants, .scan_budget = (Size) a->u[0], .budget = lay->budget, .unique_offset = lay->unique_offset, .spool_offset = lay->spool_offset, .queue_offset = lay->queue_offset, .resident_budget = lay->resident_budget, .unique_partitions = (int) lay->partitions, .f21 = a->b[0]
#ifdef SIFT_TESTING
				, .part_live_offset = lay->parts_offset
#endif
			};
			MemSet((char *) sh + lay->unique_offset, 0, lay->spool_offset - lay->unique_offset);
			ConditionVariableInit(&sh->ranges.cv);
			ConditionVariableInit(&sh->scan_cv);
			SharedFileSetInit(&sh->fileset, ldr->pcxt->seg);
			SpinLockInit(&sh->mutex);
			*a = (Bm25aCall) {.p = {0, 0, 0, 0, sh, ldr->pcxt, sift_build_spool_arena(sh)}};
		} else if (op == 37)
			*a = (Bm25aCall) {.u = {MAXALIGN(add_size(BUFFERALIGN(sizeof(SiftBuildShared)), table_parallelscan_estimate(a->p[0], ((SiftParLeader *) a->p[1])->snapshot))), sizeof(SiftSpoolRef)}};
		else if (op == 39)
			a->u[0] = sizeof(SiftBuildPart);
		else if (op == 42) {
			int nest = NewGUCNestLevel();
			set_config_option("synchronize_seqscans", "off", PGC_USERSET, PGC_S_SESSION, GUC_ACTION_SAVE, true, 0, false);
			table_parallelscan_initialize(a->p[0], SCAN_OF((SiftBuildShared *) ((SiftParLeader *) a->p[1])->shared), ((SiftParLeader *) a->p[1])->snapshot);
			AtEOXact_GUC(false, nest);
		} else if (op == 38) {
			SiftParLeader *ldr = a->p[0];
			rwait(ldr->shared, 6, ldr->pcxt->nworkers_launched);
			sift_read_parallel_messages();
			TEST_PHASE_GATE(SIFT_TEST_PHASE_BM25_SCAN_DONE);
			*a = (Bm25aCall) {.p = {ldr, ldr->shared, ldr->parts}, .i = {ldr->pcxt->nworkers_launched}};
		} else if (op == 40) {
			const SiftBuildShared *sh = a->p[0];
			*(Bm25aSharedInfo *) a->p[2] = (Bm25aSharedInfo) {sh->nparticipants, sh->budget, sh->scan_budget, sh->resident_budget, sh->unique_partitions, sh->f21, a->p[1] ? ((const SiftParLeader *) a->p[1])->pcxt->nworkers_launched : 0, sh->reltuples, sh->indexed, sh->peak_kb};
		} else if (op == 41 || op == 45) {
			SiftBuildShared *sh = a->p[0];
			SpinLockAcquire(&sh->mutex);
			if (op == 41) {
				sh->reltuples += a->f[0];
				sh->indexed += a->f[1];
			} else
				sh->nscanned++;
			SpinLockRelease(&sh->mutex);
			if (op == 45)
				ConditionVariableSignal(&sh->scan_cv);
		} else if (op == 43) {
#ifdef SIFT_TESTING
			sift_test_build_peak = Max(sift_test_build_peak, ((SiftBuildShared *) ((SiftParLeader *) a->p[0])->shared)->peak_kb);
#endif
		} else if (op == 44) {
			SiftParWorker *w = palloc0(sizeof(*w));
			sift_par_worker_begin(w, a->p[1]);
			SharedFileSetAttach(&((SiftBuildShared *) w->shared)->fileset, a->p[0]);
			*a = (Bm25aCall) {.p = {0, 0, w, w->shared, &((SiftBuildPart *) w->parts)[ParallelWorkerNumber], w->heap, w->index, w->info}, .i = {ParallelWorkerNumber}};
		}
	} SIFT_HOST_CATCH();
	return st;
}

SiftStatus bm25a_leaf_ranges(int op, Bm25aCall *a, SiftErrBuf *err) {
	SiftStatus st;
	SIFT_HOST_TRY(err, st) {
		SiftBuildShared *sh = a->p[0];
		SiftBuildRanges *rg = sh ? &sh->ranges : NULL;
		if (op == 0) {
			SpinLockAcquire(&sh->mutex);
			*(Bm25aRangesInfo *) a->p[1] = (Bm25aRangesInfo) {rg->gen, rg->closed, rg->nruns, rg->nsegs, rg->nranges, rg->writers, rg->stream, rg->external_fst, rg->writer_mem, rg->fst_estimate, IsParallelWorker(), ParallelWorkerNumber};
			SpinLockRelease(&sh->mutex);
		} else if (op == 1)
			rwait(sh, (int) a->i[0], (int) a->i[1]);
		else if (op == 2) {
			int sub = (int) a->i[0], arg = (int) a->i[1], r = 0;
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
					r = sub == 0 ? ((rg->gen == arg && rg->next < rg->nranges) ? rg->next++ : -1) : sub == 2 ? sh->unique_next++ : sub == 5 ? rg->range[arg].fin : sub == 6 ? (rg->next > arg) : 0;
				SpinLockRelease(&sh->mutex);
				if (sub == 3 || sub == 4 || sub == 7)
					ConditionVariableBroadcast(&rg->cv);
			}
			a->i[2] = r;
		} else if (op == 3) {
			bool fst = sh->f21;
#ifdef SIFT_TESTING
			fst = sift_test_create_format1 ? false : sift_test_segfmt > 0 ? Min(sift_test_segfmt, sh->f21 ? SIFT_SEGFMT_FMT11 : SIFT_WRITE_SEGFMT) >= SIFT_SEGFMT_F21 : fst;
#endif
			SpinLockAcquire(&sh->mutex);
			rg->gen++;
			rg->next = rg->stream_done = 0;
			rg->nranges = (int) a->i[0] + 1;
			rg->fst_claimed = rg->fst_finished = false;
			rg->writers = (int) a->i[1];
			rg->stream = a->b[0];
			rg->external_fst = fst && !a->b[0];
			MemSet(rg->range, 0, sizeof(rg->range));
			SpinLockRelease(&sh->mutex);
			ConditionVariableBroadcast(&rg->cv);
#ifdef SIFT_TESTING
			sift_test_range_pieces += rg->nranges;
#endif
		} else if (op == 11) {
			int sub = (int) a->i[0], idx = (int) a->i[1];
			if (sub == 0)
				*a = (Bm25aCall) {.p = {sh, &sh->fileset.fs, sift_build_spool_arena(sh), &rg->ref, rg->cut, rg->seg}, .u = {sh->budget}, .i = {0, sh->nparticipants}, .b = {sh->f21}};
			else if (sub == 1 || sub == 2 || sub == 6) {
				SiftSpoolRef *slot = sub == 1 ? &rg->starts : sub == 2 ? &rg->fst : pk_slot(sh, idx, (int) a->i[2]);
				if (a->b[0])
					*slot = *(const SiftSpoolRef *) a->p[1];
				else
					*(SiftSpoolRef *) a->p[1] = *slot;
				if (sub == 2) {
					if (a->b[0])
						rg->fst_estimate = a->u[0];
					else
						a->u[0] = rg->fst_estimate;
				}
			} else if (sub == 3 && a->b[0]) {
				rg->range[idx].post = *(const SiftSpoolRef *) a->p[1];
				rg->range[idx].ent = *(const SiftSpoolRef *) a->p[2];
				SpinLockAcquire(&sh->mutex);
				rg->range[idx].nterms = a->u[0];
#ifdef SIFT_TESTING
				if (rg->nsegs == 0 && IsParallelWorker())
					rg->range[idx].worker_postings = a->u[1];
#endif
				rg->range[idx].fin = true;
				SpinLockRelease(&sh->mutex);
				ConditionVariableBroadcast(&rg->cv);
			} else if (sub == 3) {
				if (a->p[1])
					*(SiftSpoolRef *) a->p[1] = rg->range[idx].post;
				if (a->p[2])
					*(SiftSpoolRef *) a->p[2] = rg->range[idx].ent;
				a->u[0] = rg->range[idx].nterms;
				a->u[1] = TEST_KNOB(rg->range[idx].worker_postings, 0);
			} else if (sub == 4 && a->b[0])
				rg->run[idx] = (typeof(rg->run[idx])) {.worker = (int) a->i[2], .id = (int) a->i[3], .storage = *(const SiftSpoolRef *) a->p[1]};
			else if (sub == 4) {
				*(SiftSpoolRef *) a->p[1] = rg->run[idx].storage;
				a->i[2] = rg->run[idx].worker;
				a->i[3] = rg->run[idx].id;
			} else if (sub == 5) {
				rg->nruns = (int) a->i[1];
				rg->nsegs = (int) a->i[2];
				rg->writer_mem = (Size) a->u[0];
				rg->ref = *(const SiftScoreRef *) a->p[1];
			} else if (sub == 7 && rg->external_fst) {
				SpinLockAcquire(&sh->mutex);
				a->b[0] = rg->range[idx].ent_read;
				rg->range[idx].ent_read = true;
				SpinLockRelease(&sh->mutex);
			} else if (sub == 7)
				a->b[0] = true;
			else if (sub == 8) {
				SpinLockAcquire(&sh->mutex);
				rg->fst_finished |= (idx == 0);
				rg->stream_done += (idx != 0);
				SpinLockRelease(&sh->mutex);
				ConditionVariableBroadcast(&rg->cv);
			} else if (sub == 9) {
#ifdef SIFT_TESTING
				if (idx == 0)
					sift_test_build_worker_postings = Min(INT_MAX, (uint64) sift_test_build_worker_postings + a->u[0]);
				else if (idx == 1)
					(void) (a->b[0] ? ((a->u[0] = rg->range[a->i[2]].start_bytes), (a->u[1] = sizeof(rg->cut) + sizeof(rg->starts))) : (rg->range[a->i[2]].start_bytes = (Size) a->u[0]));
				else if (idx == 2)
					SIFT_SPILL_GATE(SIFT_TEST_PHASE_BM25_MERGE_SPILL);
				else if (idx == 3)
					TEST_PHASE_GATE(SIFT_TEST_PHASE_BM25_FST_PROGRESS);
				else if (idx == 4)
					sift_test_build_peak = Max(sift_test_build_peak, sh->peak_kb);
#endif
			}
		} else if (op == 12) {
			int w = a->i[0] == 0 ? (int) a->i[1] : ParallelWorkerNumber;
			ParallelContext *pcxt = a->i[0] == 0 ? a->p[1] : NULL;
			*a = (Bm25aCall) {.p = {0, 0, rqueue(sh, w), MyProc, pcxt ? pcxt->seg : a->p[1], pcxt ? pcxt->worker[w].bgwhandle : NULL}, .u = {RANGE_QUEUE_BYTES}};
		}
	} SIFT_HOST_CATCH();
	return st;
}

SiftStatus bm25a_leaf_uniq(int op, Bm25aCall *a, SiftErrBuf *err) {
	SiftStatus st;
	SIFT_HOST_TRY(err, st) {
		if (op == 0) {
			Relation h = a->p[0], idx = a->p[1];
			IndexInfo *ii = BuildIndexInfo(idx);
			EState *es = CreateExecutorState();
			*a = (Bm25aCall) {.p = {h, idx, ii, es, a->b[0] ? MakeSingleTupleTableSlot(CreateTupleDescCopyConstr(RelationGetDescr(h)), table_slot_callbacks(h)) : table_slot_create(h, NULL), a->b[0] ? NULL : sift_table_index_fetch_begin(h), ii->ii_Predicate ? ExecPrepareQual(ii->ii_Predicate, es) : NULL}};
		} else if (op == 1)
			table_index_fetch_end(a->p[0]);
		else if (op == 2)
			a->p[1] = sift_table_index_fetch_begin(a->p[0]);
		else if (op == 3) {
			ExecClearTuple(a->p[0]);
			table_index_fetch_end(a->p[1]);
		} else if (op == 4 || op == 17) {
			SnapshotData dirty;
			ItemPointerData tid;
			Datum rv[INDEX_MAX_KEYS];
			bool rn[INDEX_MAX_KEYS], ag = false, ad = false;
			EState *es = op == 4 ? a->p[2] : a->p[1];
			TupleTableSlot *sl = op == 4 ? a->p[3] : a->p[2];
			InitDirtySnapshot(dirty);
			ItemPointerSet(&tid, (BlockNumber) a->u[0], (OffsetNumber) a->u[1]);
			a->i[0] = 0;
			a->b[0] = table_index_fetch_tuple(op == 4 ? a->p[4] : a->p[3], &tid, &dirty, sl, &ag, &ad);
			if (a->b[0]) {
				ExprContext *ec = GetPerTupleExprContext(es);
				if (op == 17) {
					ResetExprContext(ec);
					ec->ecxt_scantuple = sl;
					FormIndexDatum(a->p[0], sl, es, a->p[4], a->p[5]);
				} else if (TransactionIdIsValid(dirty.xmin))
					a->i[0] = 2;
				else {
					ResetExprContext(ec);
					ec->ecxt_scantuple = sl;
					if (!a->p[5] || ExecQual(a->p[5], ec)) {
						FormIndexDatum(a->p[1], sl, es, rv, rn);
						if (bm25a_same_key(a->p[0], a->p[6], a->p[7], rv, rn))
							a->i[0] = !TransactionIdIsValid(dirty.xmax) ? 1 : 2;
					}
				}
				if (op == 4 && a->i[0] == 2) {
					a->u[2] = TransactionIdIsValid(dirty.xmin) ? dirty.xmin : dirty.xmax;
					a->u[3] = dirty.speculativeToken;
				}
			}
		} else if (op == 7) {
			Relation h = a->p[0], idx = a->p[1];
			ereport(ERROR, (errcode(ERRCODE_UNIQUE_VIOLATION), a->b[0] ? errmsg("could not create unique index \"%s\"", RelationGetRelationName(idx)) : errmsg("duplicate key value violates unique constraint \"%s\"", RelationGetRelationName(idx)), a->p[2] ? errdetail(a->b[0] ? "Key %s is duplicated." : "Key %s already exists.", (const char *) a->p[2]) : 0, errtableconstraint(h, RelationGetRelationName(idx))));
		} else if (op == 8) {
			SiftDirSnapshot *dir = sift_dir_read_memo(a->p[0]);
			if (sift_dir_layout_differs(dir, (uint32) a->u[0]))
				sift_lane_layout_error(a->p[0], "analyzer options");
			*(Bm25aDirMeta *) a->p[1] = (Bm25aDirMeta) {dir->version, dir->nsegs, dir->meta.flags, false};
			a->p[2] = dir;
		} else if (op == 19) {
			Form_pg_attribute att = TupleDescAttr(RelationGetDescr((Relation) a->p[0]), (int) a->i[0]);
			a->p[1] = NameStr(att->attname);
			a->u[0] = att->atttypid;
		}
	} SIFT_HOST_CATCH();
	return st;
}

typedef struct FctRls {
	Relation heap;
	SiftVis vis;
	TupleTableSlot *slot;
	char *query;
} FctRls;
typedef struct F2SinkWrap {
	int leaf;
	void (*cb) (void *, const Bm25aHybridBatch *);
	void *arg;
} F2SinkWrap;
static void f2_sink_tramp(void *arg, const SiftHybridBatch *b) {
	F2SinkWrap *w = arg;
	const ColView *cv = &((const ColView *) b->cols)[w->leaf];
	Bm25aHybridBatch hb = {b->n, b->score != NULL, b->tid, b->live, cv->tag, cv->isnull, (const char *const *) cv->s, cv->slen};
	w->cb(w->arg, &hb);
}

SiftStatus bm25a_leaf_facet(int op, Bm25aCall *a, SiftErrBuf *err) {
	SiftStatus st;
	SIFT_HOST_TRY(err, st) {
		if (op == 0) {
#ifdef SIFT_TESTING
			uint64 *st_add[21] = {&sift_facet_stats.binds, &sift_facet_stats.chunks, &sift_facet_stats.superblocks, &sift_facet_stats.dict_chunks, &sift_facet_stats.terms, NULL, &sift_facet_stats.f2_chunks, &sift_facet_stats.f2_sbs, &sift_facet_f2_hits, &sift_facet_f2_fallbacks, &sift_facet_stats.opens, &sift_facet_stats.docs, &sift_facet_stats.ordered, &sift_facet_stats.consumed, &sift_facet_stats.partials, &sift_facet_stats.emitted, &sift_facet_stats.visits, &sift_facet_stats.comparisons, &sift_facet_stats.nulls, NULL, &sift_facet_stats.handoff_bytes};
			int k = (int) a->i[0];
			if (k == 5)
				sift_facet_stats.peak_bytes = Max((Size) a->u[0], sift_facet_stats.peak_bytes);
			else if (k == 19)
				sift_facet_stats.sort_kb = Max(sift_facet_stats.sort_kb, a->u[0]);
			else if (k >= 0 && k < 21 && st_add[k])
				*st_add[k] += a->u[0];
#endif
		} else if (op == 3) {
			Relation h = a->p[0];
			a->p[3] = NULL;
			if (check_enable_rls(RelationGetRelid(h), InvalidOid, false) == RLS_ENABLED) {
				FctRls *r = MemoryContextAllocZero(a->p[2], sizeof(FctRls));
				*r = (FctRls) {.heap = h, .slot = table_slot_create(h, NULL), .query = MemoryContextStrdup(a->p[2], psprintf("SELECT ctid FROM ONLY %s WHERE ctid OPERATOR(pg_catalog.=) ANY ($1)", quote_qualified_identifier(get_namespace_name(RelationGetNamespace(h)), RelationGetRelationName(h))))};
				sift_vis_begin(&r->vis, h, a->p[1] ? a->p[1] : GetActiveSnapshot(), NULL, 0);
				a->p[3] = r;
			}
		} else if (op == 4) {
			FctRls *r = a->p[0];
			ItemPointerData tid;
			ItemPointerSet(&tid, (BlockNumber) a->u[0], (OffsetNumber) a->u[1]);
			a->u[2] = sift_vis_fetch(&r->vis, &tid, r->slot) ? (((uint64) ItemPointerGetBlockNumber(&tid) << 16) | ItemPointerGetOffsetNumber(&tid)) : 0;
		} else if (op == 5) {
			if (a->i[0] == 0)
				a->p[1] = ((FctRls *) a->p[0])->query;
			else {
				uint64 *vs = a->p[1];
				a->u[1] = SPI_processed;
				for (uint64 i = 0; i < SPI_processed; i++) {
					bool isn;
					ItemPointer tp = DatumGetItemPointer(SPI_getbinval(SPI_tuptable->vals[i], SPI_tuptable->tupdesc, 1, &isn));
					vs[i] = ((uint64) ItemPointerGetBlockNumber(tp) << 16) | ItemPointerGetOffsetNumber(tp);
				}
			}
		} else if (op == 6) {
			FctRls *r = a->p[0];
			*a = (Bm25aCall) {.p = {r, &r->vis, r->slot, r->query}};
		} else if (op == 9) {
			int sub = (int) a->i[0];
			if (sub == 0) {
				Snapshot snap = GetActiveSnapshot();
				SiftFacetRecheck *rc = palloc0(sizeof(*rc));
				sift_facet_recheck_begin(rc, a->p[0], a->p[1], snap, (uint32) a->u[0]);
				*a = (Bm25aCall) {.p = {0, 0, 0, rc, &rc->vis, snap}};
			} else if (sub == 1) {
				sift_facet_recheck_end(a->p[0]);
				pfree(a->p[0]);
			} else if (sub == 2) {
				Snapshot sn = GetActiveSnapshot();
				PredicateLockRelation(a->p[0], sn);
				a->p[2] = sn;
			} else if (sub == 3) {
				int leaf = (int) a->i[1];
				const SiftStoreOps *ops = a->p[2];
				SiftHybridScan sc = {.heap = a->p[0], .index = a->p[1], .snap = a->p[4], .leaves = &leaf, .nleaves = 1, .bridge = a->p[5], .quals = a->p[3]};
				F2SinkWrap sw = {leaf, (void (*) (void *, const Bm25aHybridBatch *)) a->p[6], a->p[7]};
				ops->hybrid->scan(&sc, f2_sink_tramp, &sw);
			} else if (sub == 4)
				a->p[1] = palloc0(sizeof(SiftVis));
			else if (sub == 5)
				ResetPerTupleExprContext((EState *) a->p[0]);
		} else if (op == 25) {
			int sub = (int) a->i[0];
			if (sub == 0) {
				if (a->p[0])
					sift_tupdesc_finalize(a->p[0]);
				a->p[1] = (void *) &TTSOpsVirtual;
				a->p[2] = (void *) &TTSOpsMinimalTuple;
			} else if (sub == 1 || sub == 2) {
				TupleTableSlot *put = a->p[0];
				char raw[VARHDRSZ + 8 + SIFT_MAX_TERM_BYTES] pg_attribute_aligned(MAXIMUM_ALIGNOF);
				if (sub == 1) {
					SET_VARSIZE(raw, VARHDRSZ + (Size) a->i[1]);
					memcpy(VARDATA(raw), a->p[1], (Size) a->i[1]);
					ExecClearTuple(put);
					put->tts_values[0] = PointerGetDatum(raw);
					put->tts_isnull[0] = false;
				} else {
					put->tts_values[0] = PointerGetDatum(a->p[1]);
					put->tts_values[1] = Int64GetDatum(a->i[1]);
					put->tts_isnull[0] = a->p[1] == NULL;
					put->tts_isnull[1] = false;
				}
				ExecStoreVirtualTuple(put);
			} else if (sub == 3)
				ExecClearTuple(a->p[0]);
			else if (sub == 4) {
#ifdef SIFT_TESTING
				TuplesortInstrumentation ti;
				tuplesort_get_stats(a->p[0], &ti);
				if (a->i[1] == 0)
					*(ti.spaceType == SORT_SPACE_TYPE_DISK ? &sift_facet_stats.order_disk_kb : &sift_facet_stats.order_mem_kb) += ti.spaceUsed;
				else if (ti.spaceType == SORT_SPACE_TYPE_DISK) {
					*(a->i[1] == 1 ? &sift_facet_stats.partial_disk_kb : &sift_facet_stats.final_disk_kb) += ti.spaceUsed;
					if (a->i[1] == 1)
						SIFT_SPILL_GATE(SIFT_TEST_PHASE_FACET_SPILL);
				}
#endif
			} else if (sub == 5) {
				bool isn;
				Datum v = slot_getattr(a->p[0], 1, &isn);
				struct varlena *vl = DatumGetByteaPP(v);
				int ln = VARSIZE_ANY_EXHDR(vl);
				memcpy(a->p[1], VARDATA_ANY(vl), Min(ln, (int) a->i[1]));
				a->i[2] = ln;
				if (a->b[0])
					a->i[3] = DatumGetInt64(slot_getattr(a->p[0], 2, &isn));
				if ((Pointer) vl != DatumGetPointer(v))
					pfree(vl);
				if (!a->b[0])
					ExecClearTuple(a->p[0]);
			} else if (sub == 6) {
				Oid op0 = InvalidOid;
				if (!a->b[0])
					get_sort_group_operators(INT8OID, false, false, true, NULL, NULL, &op0, NULL);
				*a = (Bm25aCall) {.p = {a->p[0], ((ReturnSetInfo *) a->p[0])->setDesc, (void *) &TTSOpsVirtual, (void *) &TTSOpsMinimalTuple, ((ReturnSetInfo *) a->p[0])->setResult}, .u = {op0, TextLessOperator, C_COLLATION_OID}, .i = {0, TUPLESORT_ALLOWBOUNDED}};
			}
		} else if (op == 28) {
			Relation h = a->p[0], fidx = a->p[1], cidx = NULL;
			const SiftStoreOps *ops = NULL;
			int leaf = -1;
			bool ok = false, ist = false;
			a->b[0] = false;
			if (IndexRelationGetNumberOfKeyAttributes(fidx) == 1 && fidx->rd_index->indkey.values[0] > 0) {
				AttrNumber att = fidx->rd_index->indkey.values[0];
				Oid typ = TupleDescAttr(RelationGetDescr(h), att - 1)->atttypid;
				if (typ == TEXTOID || typ == VARCHAROID) {
					if (sift_tbl_is_table(h)) {
						SiftStoreSchema ts;
						if (!sift_index_quarantined(h) && sift_store_ops_serves_hybrid(ops = sift_store_ops_for_oid(RelationGetRelid(h), true)) && ops->hybrid->facet_docvalues && ops->zone && ops->schema(RelationGetRelid(h), true, &ts) && att <= ts.natts && ts.att_first[att] >= 0 && ts.leaves->cols[ts.att_first[att]].store == SIFT_COLS_STR) {
							leaf = ts.att_first[att];
							ist = ok = true;
						}
					} else
						foreach_oid(id, RelationGetIndexList(h)) {
							Relation ix = index_open(id, AccessShareLock);
							if (ix->rd_index->indisvalid && ix->rd_index->indisready && heap_attisnull(ix->rd_indextuple, Anum_pg_index_indpred, NULL) && sift_store_ops_may_own(ix->rd_rel->relam, false)) {
								if (sift_index_quarantined(ix))
									sift_quarantine_planned(ix);
								else if (sift_store_ops_serves_hybrid(ops = sift_store_ops_for_oid(id, false)) && ops->hybrid->facet_docvalues)
									for (int i = 0; i < ix->rd_index->indnatts; i++)
										if (ix->rd_index->indkey.values[i] == att && sift_col_rel(ix)->schema->cols[sift_col_rel(ix)->first[i + 1]].store == SIFT_COLS_STR) {
											leaf = sift_col_rel(ix)->first[i + 1];
											cidx = ix;
											ok = true;
											break;
										}
							}
							if (ok)
								break;
							index_close(ix, AccessShareLock);
						}
					if (ok) {
						SiftAnalyzerConfig cfg;
						sift_analyzer_config_from_options(sift_index_options(fidx), &cfg);
						PredicateLockRelation(h, GetActiveSnapshot());
						*a = (Bm25aCall) {.p = {h, fidx, a->p[2], cidx, (void *) ops, ist ? ops->zone->compile_quals(h, NIL, NIL, a->p[2]) : NULL, sift_analyzer_create(&cfg, a->p[2])}, .i = {att, leaf}, .b = {true}};
					}
				}
			}
		} else if (op == 31) {
			SiftFacetRecheck *rc = a->p[0];
			ItemPointerData tid;
			a->p[1] = NULL;
			a->b[0] = false;
			sift_f2_tid_set(&tid, a->u[0]);
			if (sift_vis_fetch(&rc->vis, &tid, rc->slot)) {
				bool isn;
				Datum d = slot_getattr(rc->slot, (AttrNumber) a->i[0], &isn);
				if (!isn) {
					text *t = DatumGetTextPP(d);
					a->p[1] = t;
					a->b[0] = (Pointer) t != DatumGetPointer(d);
				}
			}
		}
	} SIFT_HOST_CATCH();
	return st;
}
