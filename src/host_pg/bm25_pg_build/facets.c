#include "host_pg/bm25_pg_a.h"
#include "core/sift.h"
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
#include "agg/hybrid/hybrid.h"
#include "bm25/build/int.h"
#include "bm25/ffi.h"
#include "bm25/eval/int.h"
#include "col/ffi.h"
#include "core/bounds.h"
#include "core/cachebudget.h"
#include "core/runtime.h"
#include "core/ffi.h"
#include "core/limits.h"
#include "core/maint/maint.h"
#include "core/test_phase.h"
#include "core/store/ops.h"

static inline bool
sift_store_ops_serves_hybrid(const SiftStoreOps *ops)
{
	return ops != NULL && ops->hybrid != NULL && ops->hybrid->scan != NULL && ops->hybrid->fold_begin != NULL;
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

SiftStatus bm25a_leaf_uniq(int op, Bm25aCall *a, SiftErrBuf *err) {
	SiftStatus st;
	SIFT_HOST_TRY(err, st) {
		if (op == 0) {
			Relation h = a->p[0], idx = a->p[1];
			IndexInfo *ii = BuildIndexInfo(idx);
			EState *es = CreateExecutorState();
			*a =
				(Bm25aCall){.p = {h, idx, ii, es,
								  a->b[0] ? MakeSingleTupleTableSlot(CreateTupleDescCopyConstr(RelationGetDescr(h)),
																	 table_slot_callbacks(h))
										  : table_slot_create(h, NULL),
								  a->b[0] ? NULL : sift_table_index_fetch_begin(h),
								  ii->ii_Predicate ? ExecPrepareQual(ii->ii_Predicate, es) : NULL}};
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
			ereport(ERROR, (errcode(ERRCODE_UNIQUE_VIOLATION),
							a->b[0] ? errmsg("could not create unique index \"%s\"", RelationGetRelationName(idx))
									: errmsg("duplicate key value violates unique constraint \"%s\"",
											 RelationGetRelationName(idx)),
							a->p[2] ? errdetail(a->b[0] ? "Key %s is duplicated." : "Key %s already exists.",
												(const char *) a->p[2])
									: 0,
							errtableconstraint(h, RelationGetRelationName(idx))));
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
			uint64 *st_add[21] = {&sift_facet_stats.binds,
								  &sift_facet_stats.chunks,
								  &sift_facet_stats.superblocks,
								  &sift_facet_stats.dict_chunks,
								  &sift_facet_stats.terms,
								  NULL,
								  &sift_facet_stats.f2_chunks,
								  &sift_facet_stats.f2_sbs,
								  &sift_facet_f2_hits,
								  &sift_facet_f2_fallbacks,
								  &sift_facet_stats.opens,
								  &sift_facet_stats.docs,
								  &sift_facet_stats.ordered,
								  &sift_facet_stats.consumed,
								  &sift_facet_stats.partials,
								  &sift_facet_stats.emitted,
								  &sift_facet_stats.visits,
								  &sift_facet_stats.comparisons,
								  &sift_facet_stats.nulls,
								  NULL,
								  &sift_facet_stats.handoff_bytes};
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
                if (sub == 1)
                    tuplesort_puttupleslot(a->p[2], put);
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
				*a = (Bm25aCall){.p = {a->p[0], ((ReturnSetInfo *) a->p[0])->setDesc, (void *) &TTSOpsVirtual,
									   (void *) &TTSOpsMinimalTuple, ((ReturnSetInfo *) a->p[0])->setResult},
								 .u = {op0, TextLessOperator, C_COLLATION_OID},
								 .i = {0, TUPLESORT_ALLOWBOUNDED}};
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
						if (!sift_index_quarantined(h) &&
							sift_store_ops_serves_hybrid(ops = sift_store_ops_for_oid(RelationGetRelid(h), true)) &&
							ops->hybrid->facet_docvalues && ops->zone &&
							ops->schema(RelationGetRelid(h), true, &ts) && att <= ts.natts &&
							ts.att_first[att] >= 0 && ts.leaves->cols[ts.att_first[att]].store == SIFT_COLS_STR)
						{
							leaf = ts.att_first[att];
							ist = ok = true;
						}
					} else {
						List *indexes = RelationGetIndexList(h);
						SIFT_LINEAR_WALK(walk, list_length(indexes));
						foreach_oid(id, indexes) {
							Relation ix = index_open(id, AccessShareLock);
							SIFT_WALK_STEP(walk);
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
