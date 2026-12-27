#include "postgres/pg_storage.h"
#include "core/span.h"
#include "optimizer/clauses.h"
#include "optimizer/optimizer.h"
#include "optimizer/paths.h"
#include "optimizer/restrictinfo.h"
#include "parser/parsetree.h"
#include "utils/datum.h"
#include "agg/ext.h"
#include "agg/gen/gen.h"
#include "agg/par/ffi.h"
#include "agg/ffi.h"
#include "agg/expr/pg.h"
#include "col/f2/agg/scan_int.h"
#include "col/f2/agg/ffi.h"
#include "col/f2/journal.h"
#include "col/f2/preagg/ffi.h"
#include "col/f2/ffi.h"
#include "col/granule/filter.h"
#include "col/f2/scan/int.h"
#include "col/pg.h"
#include "core/ffi.h"
#include "core/pg.h"
#include "core/runtime.h"
#include "postgres/ffi.h"
#include "col/f2/part/ffi.h"
#include "core/sift.h"
extern bool sift_f2_agg_eval_const_or_runtime(const SiftAggSpec *spec, const Node *r, Datum *out, bool *isnull);

static inline List * sift_preagg_veto_append(List *veto, Oid oid, const char *reason) { return lappend(veto, list_make2(makeInteger((int) oid), makeString(pstrdup(reason ? reason : "")))); }
static inline bool sift_preagg_stored_oid_allowed(Oid oid, const List *veto) { return sift_preagg_veto_reason(veto, oid) == NULL; }
static inline bool sift_part_has_col_delta(Relation rel, const SiftPartitionEntry *e) {
	SiftPartTailView tv;

	if ((e->flags & SIFT_PARTENTRY_HAS_COL_DELTA) == 0)
		return false;
	if (!sift_partentry_is_tail_backed(e))
		return true;
	sift_part_tail_read(rel, e, &tv);
	return tv.has_col_delta;
}

extern SiftStatus sift_rs_map_preagg_try_granule(SiftAggMapPreagg *m, const SiftF2GranOffer *o, bool *out, SiftErrBuf *err);
extern SiftStatus sift_rs_map_dim_open_rcol_expr(SiftAggMapPreagg *m, Expr *e, List *vars, uint8 *src_kind,
												 int *pay, int *nin_out, bool *uses_elem0,
												 SiftAggPgExpr ***cache_slot, int ncache, int idx, bool *owned_out,
												 SiftAggPgExpr **out, SiftErrBuf *err);
extern SiftStatus sift_rs_map_month_day_pair(PlannerInfo *root, RelOptInfo *rel, Relation heap, Relation base, const SiftAggSpec *spec, List *indexes, double rows, List **veto_io, double *cover_share_out, Oid *out, SiftErrBuf *err);
extern SiftStatus sift_rs_agg_scan_run_ext(const SiftAggSpec *, SiftAggGroup *, Relation, Relation, ScanKey, int,
										   Snapshot, const uint64 *, int, const SiftScopeRouter *,
										   SiftAggScanStats *, SiftAggStarRun *, SiftAggChunkFn, void *,
										   SiftErrBuf *);
extern SiftStatus sift_rs_agg_scan_begin(const SiftAggSpec *, Relation, Relation, ScanKey, int, const SiftStoreQuals *, Snapshot, SiftAggScanStats *, SiftAggStarRun *, SiftAggRows *, SiftAggBatchFn, void *, SiftAggScan **, SiftErrBuf *);
extern SiftStatus sift_rs_agg_scan_morsel(SiftAggScan *, SiftAggGroup *, const SiftParPartHdr *, uint32, uint32, SiftErrBuf *);
extern SiftStatus sift_rs_agg_scan_end(SiftAggScan *, SiftErrBuf *);
extern SiftStatus sift_rs_agg_source_par_plan(EState *, const SiftAggInput *, SiftParPlan *, SiftErrBuf *);
#define F2B_BOOL_TRAMP(rel, call) do { bool _ok = false; SIFT_RS_CALL((rel), (call)); return _ok; } while (0)
#define F2B_PTR_TRAMP(ty, rel, call) do { ty _r = NULL; SIFT_RS_CALL((rel), (call)); return _r; } while (0)
#define F2B_OID_TRAMP(rel, call) do { Oid _o = InvalidOid; SIFT_RS_CALL((rel), (call)); return _o; } while (0)

SiftStatus sift_pg_f2store_changes(void **p_0, uint64 u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = (void *) sift_f2_delta_ops.changes(((SiftDeltaReader *) (*p_0))->source, (uint32) u_0))); }
SiftStatus sift_pg_f2store_preagg_cd_prior_granule(void **p_0, void *p_1, void *p_2, void *p_3, uint64 u_0, uint64 u_1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		(void) ((*p_0) = sift_preagg_cd_prior_granule(
					(Relation) p_1, (const SiftPartitionEntry *) (uintptr_t) ((const uint64 *) p_3)[6],
					(const SiftPartTailView *) (uintptr_t) u_0, ((const uint64 *) p_3)[3],
					((const uint64 *) p_3)[4], (uint32) (u_1 >> 32), (uint32) u_1,
					(Snapshot) (uintptr_t) ((const uint64 *) p_3)[5], ((SiftPreaggStored *) p_2)->att_bloom,
					((SiftPreaggStored *) p_2)->inputs, ((SiftPreaggStored *) p_2)->binding.store,
					(SiftPreaggCdDigest){.delta_cut = ((const uint64 *) p_3)[2],
										 .h0 = ((const uint64 *) p_3)[0],
										 .h1 = ((const uint64 *) p_3)[1]})));
}
SiftStatus sift_pg_f2store_agg_qual_scankeys(void *p_0, void *p_1, void *p_2, void *p_3, void **p_4, int32 *s_1, int32 *s_2, SiftErrBuf *err) {
	SIFT_LEAF_TRY((void) (sift_agg_qual_scankeys(NULL, (List *) p_2, (Relation) p_0, (List *) p_1, 0,
												 (ScanKey *) p_3, s_1, (IndexRuntimeKeyInfo **) p_4, s_2)));
}
SiftStatus sift_pg_f2store_dvd_horizon_open(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_dvd_horizon_open((SiftDvHorizon *) p_0)); }
SiftStatus sift_pg_f2store_preagg_v2_subtract(void *p_0, void *p_1, void *p_2, void *p_3, uint64 u_0, uint64 u_1, bool *b_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY((void) ((*b_0) = sift_preagg_v2_subtract((const SiftPreaggCubeDesc *) p_0, (SiftPreaggGran *) p_1,
														   (const SiftGranuleView *) p_2, (const uint16 *) p_3,
														   (int) u_0, (const SiftPreaggReads *) (uintptr_t) u_1)));
}
SiftStatus sift_pg_f2store_preagg_gran_read(void *p_0, void *p_1, void *p_3, uint64 u_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_preagg_gran_read((Relation) p_0, (const SiftPreaggPart *) p_1, (int) (u_1 >> 32),
										(uint32) u_1, (SiftPreaggGran *) p_3));
}
SiftStatus sift_pg_f2store_derived_base_of(void *p_0, void *p_1, void *p_2, void **p_3, uint64 u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) (*(SiftDerivedBase *) (*p_3) = sift_derived_base_of(
							  (Relation) p_0, (Relation) p_1, (Relation) p_2, (SiftF2Store *) (uintptr_t) u_0)));
}
SiftStatus sift_pg_f2store_derived_bound_107_0(void *p_0, void *p_1, void *p_2, void **p_3, SiftErrBuf *err) { SIFT_LEAF_TRY((void) (*(SiftDerivedBase *) (*p_3) = sift_derived_bound((Relation) p_0, (Relation) p_1, (Relation) p_2))); }
SiftStatus sift_pg_f2store_preagg_index_prepare(void **p_0, void *p_1, void *p_2, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = (void *) sift_preagg_index_prepare((Relation) (*p_0), (Relation) p_1,
																	  (const SiftDerivedBase *) p_2, false)));
}
SiftStatus sift_pg_f2store_derived_identity(void *p_0, void *p_1, void **p_3, SiftErrBuf *err) { SIFT_LEAF_TRY((void) (*(SiftDerivedLinkHeader *) (*p_3) = sift_derived_identity((const SiftDerivedBase *) p_0, (Relation) p_1))); }
SiftStatus sift_pg_f2store_preagg_index_granularity(void *p_0, uint32 *w_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*w_0) = (uint32) sift_preagg_index_granularity((Relation) p_0))); }
SiftStatus sift_pg_f2store_derived_note_unusable(void *p_0, void *p_1, void *p_2, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_derived_note_unusable((Relation) p_0, (const SiftDerivedBase *) p_1, (const SiftDerivedLinkHeader *) p_2, "sift_preagg")); }
SiftStatus sift_pg_f2store_rel_unique_bound(void *p_0, void *p_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = sift_rel_unique_bound((PlannerInfo *) p_0, (RelOptInfo *) p_1))); }
SiftStatus sift_pg_f2store_derived_bind(void *p_0, void *p_1, void **p_2, SiftErrBuf *err) { SIFT_LEAF_TRY((void) (*(SiftDerivedBase *) (*p_2) = sift_derived_bind((Relation) p_0, (Relation) p_1))); }
SiftStatus sift_pg_f2store_derived_base_close(void *p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_derived_base_close((SiftDerivedBase *) p_0, (Relation) p_1)); }
SiftStatus sift_pg_f2store_preagg_veto_append(void **p_0, void *p_1, uint32 w_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = sift_preagg_veto_append((List *) (*p_0), (Oid) w_1, (const char *) p_1))); }
SiftStatus sift_pg_f2store_preagg_stored_oid_allowed(void *p_0, uint32 w_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = sift_preagg_stored_oid_allowed((Oid) w_1, (const List *) p_0))); }
SiftStatus sift_pg_f2store_agg_index_advice(void **p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = (void *) sift_agg_index_advice((Relation) (*p_0), (const SiftAggSpec *) p_1))); }
SiftStatus sift_pg_f2store_agg_cells_vqual_dict_var(void **p_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = (void *) sift_agg_cells_vqual_dict_var((const Node *) (*p_0)))); }
SiftStatus sift_pg_f2store_agg_cells_vqual_absent_leaf(void *p_0, int32 *s_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*s_1) = sift_agg_cells_vqual_absent_leaf((const Node *) p_0))); }
SiftStatus sift_pg_f2store_agg_limit_of(void **p_0, void **p_1, void **p_2, void **p_3, void **p_4, uint32 *w_0, uint32 *w_1, int32 *s_0, bool *b_0, bool *b_1, double *f_0, double *f_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) (({
		void *result_p0 = ((PlannerInfo *) (*p_0))->glob;
		void *result_p1 =
			((PlannerInfo *) (*p_0))->glob ? GetMemoryChunkContext(((PlannerInfo *) (*p_0))->glob) : NULL;
		void *result_p2 = ((PlannerInfo *) (*p_0))->parent_root;
		void *result_p3 = ((PlannerInfo *) (*p_0))->parse;
		void *result_p4 = (*p_1) ? ((RelOptInfo *) (*p_1))->indexlist : NIL;
		uint32 result_w0 = ((*p_1) && ((PlannerInfo *) (*p_0))->simple_rte_array)
							   ? planner_rt_fetch(((RelOptInfo *) (*p_1))->relid, (PlannerInfo *) (*p_0))->relid
							   : InvalidOid;
		uint32 result_w1 = ((PlannerInfo *) (*p_0))->parse ? sift_agg_limit_of(((PlannerInfo *) (*p_0))->parse) : 0;
		int32 result_s0 =
			((PlannerInfo *) (*p_0))->parse ? list_length(((PlannerInfo *) (*p_0))->parse->rtable) : 0;
		double result_f0 = (*p_1) ? ((RelOptInfo *) (*p_1))->rows : 0.0;
		double result_f1 = (*p_1) ? ((RelOptInfo *) (*p_1))->tuples : 0.0;
		bool result_b0 = (*p_1) && bms_equal(((PlannerInfo *) (*p_0))->all_baserels,
											 ((RelOptInfo *) (*p_1))->reloptkind == RELOPT_OTHER_MEMBER_REL
												 ? ((RelOptInfo *) (*p_1))->top_parent_relids
												 : ((RelOptInfo *) (*p_1))->relids);
		bool result_b1 = (*p_1) && extract_actual_clauses(((RelOptInfo *) (*p_1))->baserestrictinfo, true) != NIL;
		(*b_0) = result_b0;
		(*b_1) = result_b1;
		(*f_0) = result_f0;
		(*f_1) = result_f1;
		(*p_0) = result_p0;
		(*p_1) = result_p1;
		(*p_2) = result_p2;
		(*p_3) = result_p3;
		(*p_4) = result_p4;
		(*s_0) = result_s0;
		(*w_0) = result_w0;
		(*w_1) = result_w1;
		(void) 0;
	})));
}
SiftStatus sift_pg_f2store_indexkeys(void **p_0, void **p_2, uint32 *w_0, uint32 *w_1, uint32 *w_2, int32 *s_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) (({
		void *result_p0 = ((const IndexOptInfo *) (*p_2))->indexkeys;
		uint32 result_w0 = ((const IndexOptInfo *) (*p_2))->indexoid;
		uint32 result_w1 = ((const IndexOptInfo *) (*p_2))->relam;
		uint32 result_w2 = (((const IndexOptInfo *) (*p_2))->hypothetical ? 1u : 0u) |
						   (((const IndexOptInfo *) (*p_2))->indpred != NIL ? 2u : 0u) |
						   (((const IndexOptInfo *) (*p_2))->predOK ? 4u : 0u);
		int32 result_s0 = ((const IndexOptInfo *) (*p_2))->ncolumns;
		(*p_0) = result_p0;
		(*p_2) = 0;
		(*s_0) = result_s0;
		(*w_0) = result_w0;
		(*w_1) = result_w1;
		(*w_2) = result_w2;
		(void) 0;
	})));
}
SiftStatus sift_pg_f2store_list_append_unique_oid(void *p_0, uint32 w_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) (((PlannerInfo *) p_0)->glob->relationOids = list_append_unique_oid(((PlannerInfo *) p_0)->glob->relationOids, (Oid) w_1))); }
SiftStatus sift_pg_f2store_agg_arm_candidate_priced(void *p_1, void *p_2, double f_0, double f_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_agg_arm_candidate_priced(p_1 ? "sift_proj" : "sift_preagg", p_2, f_0,
												p_1 ? sift_agg_normal_cost((RelOptInfo *) p_1, -1) : f_1));
}
SiftStatus sift_pg_f2store_agg_arm_candidate_refused(void *p_1, void *p_2, void *p_3, void *p_4, double f_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_agg_arm_candidate_refused(p_1 ? "sift_proj" : "sift_preagg", p_2,
												 (AggRefusal) (uintptr_t) p_3, (const char *) p_4, f_0 != 0.0));
}
SiftStatus sift_pg_f2store_agg_table_prune(void *p_0, void *p_1, uint32 w_1, double *f_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*f_0) = sift_agg_table_prune((PlannerInfo *) p_0, ((RelOptInfo *) p_1)->relid,
														((RelOptInfo *) p_1)->baserestrictinfo,
														sift_agg_table_lead((Oid) w_1))));
}
SiftStatus sift_pg_f2store_derived_predicate_begin(void *p_0, void *p_1, void **p_2, SiftErrBuf *err) { SIFT_LEAF_TRY((void) (*(SiftDerivedPredicate *) (*p_2) = sift_derived_predicate_begin((Relation) p_0, (List *) p_1))); }
SiftStatus sift_pg_f2store_derived_scalar_datum(void *p_0, void *p_1, void *p_2, void *p_3, void *p_4, int32 s_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		SiftDerivedPredicate *pr = (SiftDerivedPredicate *) p_0;
		const SiftCell *cells = (const SiftCell *) p_2;
		const int *atts = (const int *) p_3, *leaves = (const int *) p_4;
		ExecClearTuple(pr->slot), ResetExprContext(pr->context);
		for (int i = 0; i < s_1; i++) pr->slot->tts_isnull[atts[i] - 1] = cells[i].isnull,
		pr->slot->tts_values[atts[i] - 1] =
			cells[i].isnull ? (Datum) 0
							: sift_derived_scalar_datum(((const SiftDerivedBase *) p_1)->store,
														TupleDescAttr(pr->slot->tts_tupleDescriptor, atts[i] - 1),
														leaves[i], cells[i], pr->context->ecxt_per_tuple_memory);
		ExecStoreVirtualTuple(pr->slot), (*b_0) = ExecQual(pr->qual, pr->context);
	); }
SiftStatus sift_pg_f2store_agg_bq_filter(void *p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_agg_bq_filter((SiftAggBq *) p_0, (SiftBatchSel *) p_1)); }
SiftStatus sift_pg_f2store_agg_derived_eval(void *p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_agg_derived_eval((SiftAggDerived *) p_0, (SiftBatchSel *) p_1)); }
SiftStatus sift_pg_f2store_agg_refuse_nan(void *p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_agg_refuse_nan((const SiftVec *) p_0, (const SiftBatchSel *) p_1)); }
SiftStatus sift_pg_f2store_load_leaves(void *p_0, void *p_1, void *p_2, int32 s_1, SiftErrBuf *err) { SIFT_LEAF_TRY(((const SiftF2Batch *) p_0)
					  ->load_leaves(((const SiftF2Batch *) p_0)->load_ctx, (const int *) p_1, s_1,
									(const uint64 *) p_2, ((const SiftF2Batch *) p_0)->n));
}
SiftStatus sift_pg_f2store_load_elems(void *p_0, void *p_1, void *p_2, int32 s_1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		((const SiftF2Batch *) p_0)
			->load_elems(((const SiftF2Batch *) p_0)->load_ctx, s_1, (const uint16 *) p_1, (int) (uintptr_t) p_2));
}
SiftStatus sift_pg_f2store_leaf_zone(void *p_0, void *p_1, void *p_2, int32 s_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = ((const SiftF2Batch *) p_0)
									   ->leaf_zone(((const SiftF2Batch *) p_0)->load_ctx, s_1, (SiftZone *) p_1,
												   (uint32 *) p_2)));
}
SiftStatus sift_pg_f2store_shred_held_int(void *p_0, int64 *i_0, uint32 w_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = sift_shred_held_int((const char *) p_0, w_1, i_0))); }
SiftStatus sift_pg_f2store_array_layout_from_lengths(void *p_0, void *p_1, void *p_2, uint32 w_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) (sift_array_layout_from_lengths((const int64 *) p_0, (const bool *) p_1, w_1,
														 (SiftArrayLayout *) p_2)));
}
SiftStatus sift_pg_f2store_agg_pipe_filter_raising(void **p_0, void *p_1, void *p_2, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = sift_agg_pipe_filter_raising((SiftAggPipe *) (*p_0), (int (*) (void *, int)) p_2, p_1))); }
SiftStatus sift_pg_f2store_agg_pipe_run_gated(void *p_0, void *p_1, void *p_2, void *p_3, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_agg_pipe_run_gated((SiftAggPipe *) p_0, (SiftVec **) p_1, (SiftBatchSel *) p_2,
										  (const SiftAggPipeGate *) p_3));
}
SiftStatus sift_pg_f2store_star_probe(void *p_0, void *p_1, void *p_2, uint64 *u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*u_0) = sift_star_probe((const SiftStarDim *) p_0, (const SiftStarProbe *) p_1, (uint32 *) p_2))); }
SiftStatus sift_pg_f2store_agg_pipe_eval_expr(void *p_0, void *p_1, void *p_2, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_agg_pipe_eval_expr((SiftAggPipe *) p_0, (SiftAggPipeBatch *) p_1, (Expr *) p_2)); }
SiftStatus sift_pg_f2store_agg_json_float_int_raise(uint32 w_1, double f_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) (sift_agg_json_float_int_raise((Oid) w_1, f_0))); }
SiftStatus sift_pg_f2store_agg_member_numeric_match(void **p_0, int32 s_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = (void *) sift_agg_member_numeric_match((const SiftAggSpec *) (*p_0), s_1))); }
SiftStatus sift_pg_f2store_agg_pgexpr_bind(void **p_0, void *p_1, void *p_2, void *p_3, void *p_4, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = sift_agg_pgexpr_bind(CurrentMemoryContext, (const SiftAggSpec *) (*p_0),
														(const SiftAggDerive *) p_1,
														(const SiftVec *(*)(void *, const SiftAggInCol *) ) p_2,
														p_3, (const SiftVec **) p_4)));
}
SiftStatus sift_pg_f2store_agg_datebin(void *p_0, void **p_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) (*(SiftDateBin *) (*p_1) = sift_agg_datebin((const SiftAggBin *) p_0))); }
SiftStatus sift_pg_f2store_datebin_raise(int32 s_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_datebin_raise((SiftDateBinStatus) s_1)); }
SiftStatus sift_pg_f2store_agg_pipe_new(void **p_0, void *p_1, void *p_2, void *p_3, void *p_4, int32 s_1, SiftErrBuf *err) { SIFT_LEAF_TRY((*p_0) =
					  sift_agg_pipe_new(CurrentMemoryContext, (const SiftAggSpec *) (*p_0), (SiftAggGroup *) p_2,
										(SiftAggRows *) p_3, s_1, (const SiftVecType *) p_1),
				  sift_agg_star_attach((SiftAggStarRun *) p_4, (SiftAggPipe *) (*p_0)));
}
SiftStatus sift_pg_f2store_agg_preagg_finish(void *p_0, void *p_1, void *p_2, uint64 u_0, int32 s_1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		sift_agg_preagg_finish((SiftAggPreagg *) p_1, (const SiftAggSpec *) p_0, (Relation) p_2, s_1 != 0, u_0));
}
SiftStatus sift_pg_f2store_agg_preagg_try_granule(void **p_0, int32 s_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = s_1 == 0 ? (void *) sift_agg_preagg_try_granule : (void *) sift_f2_agg_sink)); }
SiftStatus sift_pg_f2store_agg_bq_open(void **p_0, void *p_1, void *p_2, void *p_3, void *p_4, bool b_0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		(void) ((*p_0) = sift_agg_bq_open(CurrentMemoryContext, (const List *) (*p_0), (const SiftAggInput *) p_1,
										  (const SiftVec *(*)(void *, const SiftAggInCol *) ) p_2, p_3,
										  (const SiftAggExec *) p_4, b_0)));
}
SiftStatus sift_pg_f2store_agg_bq_open_uncast(void **p_0, void *p_1, void *p_2, void *p_3, void *p_4, bool b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = sift_agg_bq_open_uncast(CurrentMemoryContext, (const List *) (*p_0),
														   (const SiftAggInput *) p_1,
														   (const SiftVec *(*)(void *, const SiftAggInCol *) ) p_2,
														   p_3, (const SiftAggExec *) p_4, b_0)));
}
SiftStatus sift_pg_f2store_agg_tid_mask(void *p_0, void *p_1, void *p_2, uint64 *u_0, uint64 u_1, int32 s_1, int32 s_2, SiftErrBuf *err) {
	SIFT_LEAF_TRY((void) ((*u_0) = (uint64) sift_agg_tid_mask((SiftAggVet *) p_0, (*u_0), u_1, (const uint64 *) p_1,
															  s_1, s_2, (SiftBatchSel *) p_2)));
}
SiftStatus sift_pg_f2store_agg_star_joins_none(void *p_0, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = sift_agg_star_joins_none((const SiftAggStarRun *) p_0))); }
SiftStatus sift_pg_f2store_agg_preagg_star_ok(void *p_0, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = sift_agg_preagg_star_ok((const SiftAggSpec *) p_0))); }
SiftStatus sift_pg_f2store_agg_pgexpr_sourceless(void *p_0, void *p_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = sift_agg_pgexpr_sourceless((const SiftAggSpec *) p_0, (const SiftAggDerive *) p_1))); }
SiftStatus sift_pg_f2store_agg_preagg_try_part(void *p_0, void *p_1, void *p_2, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = sift_agg_preagg_try_part((SiftAggPreagg *) p_0, (const SiftPartDesc *) p_1,
															(const SiftColSchema *) p_2, (*b_0))));
}
SiftStatus sift_pg_f2store_ntids(void *p_0, void *p_1, void *p_2, uint64 *u_0, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = ((SiftAggChunkFn) p_0)(p_1, (const SiftTidBridge **) p_2),
						  (*u_0) = (*b_0) ? (*(const SiftTidBridge **) p_2)->ntids : 0));
}
SiftStatus sift_pg_f2store_agg_derive_batch(void *p_0, void *p_1, void *p_2, void *p_3, int32 s_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_agg_derive_batch((SiftAggGroup *) p_0, (SiftAggDerived *) p_1, s_1, (SiftBatchSel *) p_2,
										(SiftVec **) p_3));
}
SiftStatus sift_pg_f2store_agg_vet_end(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_agg_vet_end((SiftAggVet *) p_0)); }
SiftStatus sift_pg_f2store_agg_group_update(void *p_0, void *p_1, void *p_2, void *p_3, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_agg_group_update((SiftAggGroup *) p_0, (SiftBatchSel *) p_1, (SiftVec **) p_2, (SiftVec **) p_3)); }
SiftStatus sift_pg_f2store_agg_pipe_run(void *p_0, void *p_1, void *p_2, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_agg_pipe_run((SiftAggPipe *) p_0, (SiftVec **) p_1, (SiftBatchSel *) p_2)); }
SiftStatus sift_pg_f2store_sift_agg_batch_fn(void *p_0, void *p_1, void *p_2, void *p_3, void *p_4, SiftErrBuf *err) { SIFT_LEAF_TRY(((SiftAggBatchFn) p_0)(p_1, (SiftBatchSel *) p_2, (SiftVec **) p_3, (SiftVec **) p_4)); }
SiftStatus sift_pg_f2store_agg_star_scan_end(void *p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_agg_star_scan_end((SiftAggStarRun *) p_0, (SiftAggPipe *) p_1)); }
SiftStatus sift_pg_f2store_agg_test_wait(SiftErrBuf *err) { SIFT_LEAF_TRY(sift_agg_test_wait()); }
SiftStatus sift_pg_f2store_agg_preagg_attach(void *p_0, void *p_1, void *p_2, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_agg_preagg_attach((SiftAggPreagg *) p_0, (Relation) p_1, (Relation) p_2)); }
SiftStatus sift_pg_f2store_agg_preagg_set_group(void *p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_agg_preagg_set_group((SiftAggPreagg *) p_0, (SiftAggGroup *) p_1)); }
SiftStatus sift_pg_f2store_agg_par_end(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_agg_par_end((struct SiftAggParScan *) p_0)); }
SiftStatus sift_pg_f2store_agg_pinrun_end(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_agg_pinrun_end((struct SiftAggPinRun *) p_0)); }
SiftStatus sift_pg_f2store_pin_win_drain(void *p_0, void *p_1, void *p_2, void *p_3, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_pin_win_drain((SiftPinWin *) p_0, (uint64 *) p_1, (uint64 *) p_2, (uint64 *) p_3)); }
SiftStatus sift_pg_f2store_index_rescan(void *p_0, void *p_1, int32 s_1, SiftErrBuf *err) { SIFT_LEAF_TRY(index_rescan((IndexScanDesc) p_0, (ScanKey) p_1, s_1, NULL, 0)); }
SiftStatus sift_pg_f2store_f2_scan_sink(void *p_0, void *p_1, void *p_2, int32 s_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_f2_scan_sink((IndexScanDesc) p_0, sift_f2_agg_sink, p_1, (const int *) p_2, s_1)); }
SiftStatus sift_pg_f2store_f2_scan_morsel(void *p_0, void *p_1, uint64 u_0, int32 s_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_f2_scan_morsel((IndexScanDesc) p_0, (const SiftParPartRef *) p_1, (uint32) u_0, (uint32) s_1)); }
SiftStatus sift_pg_f2store_vx_affine_check(void *p_0, void *p_1, void *p_2, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_vx_affine_check((const SiftAggSpec *) p_0, (const SiftVec *) p_1, (SiftBatchSel *) p_2)); }
SiftStatus sift_pg_f2store_agg_preagg_begin(void **p_0, void *p_1, void *p_2, void *p_3, void *p_4, void *p_5, void *p_6, SiftErrBuf *err) { SIFT_LEAF_TRY(
		(*p_0) = sift_agg_preagg_begin((const SiftAggSpec *) (*p_0), (SiftAggGroup *) p_1, (const int *) p_2,
									   (SiftAggVet *) p_3, (AggVisMap *) p_4, (SiftAggScanStats *) p_5),
		((*p_0) && p_6) ? sift_agg_preagg_set_star((SiftAggPreagg *) (*p_0), (SiftAggStarRun *) p_6) : (void) 0);
}
SiftStatus sift_pg_f2store_agg_preagg_index_cover(void **p_0, void *p_1, void *p_2, void *p_3, void *p_4, void *p_5, void *p_6, void *p_7, int32 s_1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		(void) ((*p_0) = (void *) sift_agg_preagg_index_cover(
					(SiftAggPreagg *) (*p_0), (Relation) p_1, (Relation) p_2, (Snapshot) p_3,
					(const SiftScopeRouter *) p_4, (ScanKey) p_5, s_1, (const uint64 **) p_6, (int *) p_7)));
}
SiftStatus sift_pg_f2store_agg_par_begin(void **p_0, void *p_1, void *p_2, void *p_3, void *p_4, void *p_5, void *p_6, void *p_7, void *p_8, SiftErrBuf *err) { SIFT_LEAF_TRY(
		(void) ((*p_0) = sift_agg_par_begin((const SiftAggSpec *) (*p_0), (SiftAggGroup *) p_1, (SiftAggRows *) p_2,
											(SiftAggScanStats *) p_3, (const int *) p_4, (Relation) p_5,
											(Snapshot) p_6, (bool (*)(void *, const SiftPartDesc *)) p_7, p_8)));
}
SiftStatus sift_pg_f2store_agg_pin_begin(void **p_0, void *p_1, void *p_2, void *p_3, void *p_4, void *p_5, void *p_6, void *p_7, void *p_8, void *p_9, int32 s_1, SiftErrBuf *err) {
	SIFT_LEAF_TRY((void) ((*p_0) = sift_agg_pin_begin((const SiftAggSpec *) (*p_0), (SiftAggGroup *) p_1,
													  (SiftAggScanStats *) p_3, (const int *) p_4, (Relation) p_5,
													  (Snapshot) p_6, (bool (*)(void *, const SiftPartDesc *)) p_7,
													  p_8, (SiftAggPipe *) p_2, (const SiftAggPinCol *) p_9, s_1)));
}
SiftStatus sift_pg_f2store_pin_win_json(void **p_0, void *p_5, void *p_6, void *p_7, void *p_8, void *p_9, int32 s_1, SiftErrBuf *err) {
	SIFT_LEAF_TRY((void) ((*p_0) = sift_pin_win_json((Relation) p_5, (Snapshot) p_6, (const int *) p_9, s_1,
													 (const SiftColDef *) (*p_0),
													 (bool (*)(void *, const SiftPartDesc *)) p_7, p_8)));
}
SiftStatus sift_pg_f2store_agg_par_window(void **p_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = sift_agg_par_window((struct SiftAggParScan *) (*p_0)))); }
SiftStatus sift_pg_f2store_agg_pinrun_window(void **p_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = sift_agg_pinrun_window((struct SiftAggPinRun *) (*p_0)))); }
SiftStatus sift_pg_f2store_stage_has_pending(void *p_0, void *p_1, void *p_2, void *p_3, void **p_4, void **p_5, int32 s_1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		(!RecoveryInProgress() && sift_stage_has_pending((Relation) p_2)) ? sift_stage_flush((Relation) p_2)
																		  : (void) 0,
		sift_meta_plan_cache_begin();
		PG_TRY(); {
			(*p_4) = (void *) sift_plan_hydrated_get((Relation) p_2, CurrentMemoryContext),
			sift_agg_vis_fence(&((AggScan *) p_0)->vis, (Relation) p_2, (Snapshot) p_3,
							   sift_agg_vis_ask_index_ver(&((AggScan *) p_0)->vet, (Relation) p_2)),
			(*p_5) = sift_index_beginscan((Relation) p_1, (Relation) p_2, (Snapshot) p_3, s_1);
		} PG_FINALLY();
		{
			sift_meta_plan_cache_end();
		} PG_END_TRY();
	); }
SiftStatus sift_pg_f2store_col_key_preds(void *p_0, void *p_1, void *p_2, void *p_3, uint64 u_0, uint32 w_1, uint32 w_2, int32 s_1, int32 s_2, int32 s_3, bool *b_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY((void) ((*b_0) = sift_col_key_preds(&(ScanKeyData){.sk_flags = s_1,
																	 .sk_attno = (AttrNumber) s_2,
																	 .sk_strategy = s_3,
																	 .sk_subtype = (Oid) w_1,
																	 .sk_collation = (Oid) w_2,
																	 .sk_argument = (Datum) u_0},
													  1,
													  &(ColKeys){.defs = ((const SiftColSchema *) p_0)->cols,
																 .ndefs = ((const SiftColSchema *) p_0)->ncols,
																 .first = (const int *) p_1,
																 .idesc = (TupleDesc) p_2},
													  (SiftColPred *) p_3)));
}
SiftStatus sift_pg_f2store_col_or_consts(void **p_0, void **p_1, uint32 *w_0, uint32 *w_1, uint32 *w_2, int32 *s_0, int32 *s_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY(Oid opno = InvalidOid;
				  const Var *v = sift_col_or_consts((const Node *) (*p_0), &opno, (Datum **) p_1, s_1);
		*b_0 = v && *s_1 > 0;
		*s_0 = 0;
		*w_0 = *b_0 ? opno : InvalidOid;
		*w_1 = *b_0 ? v->vartype : InvalidOid;
		*w_2 = *b_0 ? (uint32) v->varattno : 0;
		if (!*b_0) {
			*p_0 = *p_1 = NULL;
			*s_1 = 0;
		}
	); }
SiftStatus sift_pg_f2store_agg_ranges_of(void *p_0, void *p_1, void *p_2, void *p_3, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		(void) ((*b_0) = sift_agg_ranges_of(CurrentMemoryContext, (const Node *) p_0, SIFT_AGG_BQ_RELID,
											(ParamListInfo) p_1, (SiftAggInput *) p_2, (SiftAggRangeSet *) p_3) &&
						 ((SiftAggRangeSet *) p_3)->nranges > 0));
}
SiftStatus sift_pg_f2store_agg_star_attr_pushes(void *p_0, void *p_1, void *p_2, void *p_3, void *p_4, void *p_5, int32 *s_1, SiftErrBuf *err) {
	SIFT_LEAF_TRY((void) ((*s_1) = sift_agg_star_attr_pushes((const SiftAggStarRun *) p_0, (int *) p_1,
															 (const SiftAggXDim **) p_2, (const SiftStarDim **) p_3,
															 (int *) p_4, (SiftStarPush *) p_5)));
}
SiftStatus sift_pg_f2store_f2_agg_eval_const_or_runtime(void *p_0, void *p_1, uint64 *u_0, bool *b_0, bool *b_1, SiftErrBuf *err) {
	SIFT_LEAF_TRY((void) ((*b_0) = sift_f2_agg_eval_const_or_runtime((const SiftAggSpec *) p_0, (const Node *) p_1,
																	 (Datum *) u_0, b_1)));
}
SiftStatus sift_pg_f2store_f2_store_part_phys(void **p_0, void *p_1, void *p_2, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = (void *) sift_f2_store_part_phys(
							  (const SiftF2Store *) p_1,
							  ((const SiftF2Store *) p_1)
								  ->host->build_col_map((const SiftF2Store *) p_1, (Relation) (*p_0),
														(SiftPart *) p_2, CurrentMemoryContext),
							  CurrentMemoryContext)));
}
SiftStatus sift_pg_f2store_plan_cache_get_plan(void **p_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = (void *) sift_plan_cache_get_plan((Relation) (*p_0)))); }
SiftStatus sift_pg_f2store_plan_tail_stats(void *p_0, void *p_1, void *p_2, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = sift_plan_tail_stats((Relation) p_0, (const SiftPlanSnapshot **) p_1, (MemoryContext) p_2).has_l0)); }
SiftStatus sift_pg_f2store_plan_card_built(void *p_0, uint32 w_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = sift_plan_card_built((const SiftPlanSnapshot *) p_0, w_1))); }
SiftStatus sift_pg_f2store_plan_card_get(void **p_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = (void *) sift_plan_card_get((const SiftPlanSnapshot *) (*p_0)))); }
SiftStatus sift_pg_f2store_plan_card_put(void *p_0, void *p_1, void *p_2, void *p_3, uint32 w_1, int32 s_1, SiftErrBuf *err) {
	SIFT_LEAF_TRY(sift_plan_card_put((const SiftPlanSnapshot *) p_0, (SiftCardStatsView *) p_1, (MemoryContext) p_2,
									 w_1, (const SiftPlanCardPart *) p_3, s_1));
}
SiftStatus sift_pg_f2store_part_set_read_page(void *p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_part_set_read_page((SiftPart *) p_0, MemoryContextAllocZero((MemoryContext) p_1, sizeof(SiftPartReadPage)), 0)); }
SiftStatus sift_pg_f2store_f2_store_scan_open(void **p_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = sift_f2_store_scan_open((const SiftStoreScanOpts *) (*p_0)))); }
SiftStatus sift_pg_f2store_f2_store_scan_next_run(void **p_0, bool b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = sift_f2_store_scan_next_run((SiftStoreScan *) (*p_0), b_0))); }
SiftStatus sift_pg_f2store_f2_store_part_next(void *p_0, void *p_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = sift_f2_store_part_next((SiftStorePart *) p_0, (SiftF2Batch *) p_1))); }
SiftStatus sift_pg_f2store_f2_store_scan_morsel_begin(void *p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_f2_store_scan_morsel_begin((SiftStoreScan *) p_0, (const uint64 *) p_1)); }
SiftStatus sift_pg_f2store_f2_store_scan_morsel(void *p_0, void *p_1, void *p_2, void *p_3, uint32 w_1, uint32 w_2, SiftErrBuf *err) {
	SIFT_LEAF_TRY(sift_f2_store_scan_morsel((SiftStoreScan *) p_0, (const SiftParPartRef *) p_1, w_1, w_2,
											(SiftF2Sink) p_2, p_3));
}
SiftStatus sift_pg_f2store_f2_store_scan_close(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_f2_store_scan_close((SiftStoreScan *) p_0)); }
SiftStatus sift_pg_f2store_struct_epoch_hold(void *p_0, void *p_2, SiftErrBuf *err) { SIFT_LEAF_TRY((void) sift_struct_epoch_hold((Relation) p_0, ((EState *) p_2)->es_query_cxt)); }
SiftStatus sift_pg_f2store_agg_vexpr_filter(void *p_0, void *p_1, void *p_2, void *p_3, uint64 *u_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY((void) ((*u_0) = (uint64) sift_agg_vexpr_filter((SiftVexprCtx *) p_0, (const SiftAggVexpr *) p_1,
																  (const SiftAggBatch *) p_2, (uint64 *) p_3)));
}
SiftStatus sift_pg_f2store_es_query_cxt(void **p_0, void **p_1, void **p_2, SiftErrBuf *err) { SIFT_LEAF_TRY((void) (({
		void *result_p0 = ((EState *) (*p_0))->es_query_cxt;
		void *result_p1 = ((EState *) (*p_0))->es_snapshot;
		void *result_p2 = ((EState *) (*p_0))->es_param_list_info;
		(*p_0) = result_p0;
		(*p_1) = result_p1;
		(*p_2) = result_p2;
		(void) 0;
	})));
}
SiftStatus sift_pg_f2store_f2_tid_set(void *p_0, void *p_1, void *p_2, uint64 u_0, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		ItemPointerData tid;
		sift_f2_tid_set(&tid, u_0), (*b_0) = table_tuple_fetch_row_version((Relation) p_0, &tid, (Snapshot) p_1, (TupleTableSlot *) p_2);
	); }
SiftStatus sift_pg_f2store_tourn_run(void *p_0, void *p_1, void *p_2, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_tourn_run((SiftTournament *) p_0, (const SiftTournOps *) p_1, p_2)); }
SiftStatus sift_pg_f2store_part_has_col_delta(void *p_0, void *p_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = sift_part_has_col_delta((Relation) p_0, (const SiftPartitionEntry *) p_1))); }
SiftStatus sift_pg_f2store_part_tail_read(void *p_0, void *p_1, void *p_2, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_part_tail_read((Relation) p_0, (const SiftPartitionEntry *) p_1, (SiftPartTailView *) p_2)); }
SiftStatus sift_pg_f2store_tourn_page_frontier(void *p_0, uint32 w_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_tourn_page_frontier((SiftTournament *) p_0, w_1)); }
SiftStatus sift_pg_f2store_tourn_push(void *p_0, void *p_1, void *p_2, uint32 w_1, uint32 w_2, uint32 w_3, int32 s_1, bool *b_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY((void) ((*b_0) = sift_tourn_push((SiftTournament *) p_0, (SiftTournKind) s_1, w_1, w_2, w_3,
												   (const SiftTournBound *) p_1, (const SiftTournBound *) p_2)));
}
SiftStatus sift_pg_f2store_tourn_offer(void *p_0, void *p_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = sift_tourn_offer((SiftTournament *) p_0, (const SiftTopNWinRow *) p_1))); }
SiftStatus sift_pg_f2store_agg_input_bind(void *p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_agg_input_bind((SiftAggInput *) p_0, (EState *) p_1)); }
void sift_f2_sink_verdict(const F2Scan *s, Verdict v, uint64 *live, uint64 *maybe, int r) {
	if (v == V_MAYBE && !s->sink_maybe)
		ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("a qual of the aggregate cannot be decided on the stored values"), errhint("Run the statement with sift.enable_agg = off: the heap decides such a qual.")));
	live[r >> 6] |= (uint64) (v == V_YES) << (r & 63), maybe[r >> 6] |= (uint64) (v == V_MAYBE) << (r & 63);
}
void sift_agg_preagg_meas_acc(const SiftAggCall *a, const SiftPreaggMeasure *pm, AggAcc *out) { !sift_agg_preagg_try_meas_acc(a, pm, out) ? float_overflow_error() : (void) 0; }
Oid sift_agg_map_month_day_pair(PlannerInfo *rt, RelOptInfo *rl, Relation h, Relation b, const SiftAggSpec *sp, List *ix, double rows, List **v, double *cs) {
	F2B_OID_TRAMP(NULL, sift_rs_map_month_day_pair(rt, rl, h, b, sp, ix, rows, v, cs, &_o, &_sift_eb));
}
bool sift_agg_map_preagg_try_granule(void *a, const SiftF2GranOffer *o) { F2B_BOOL_TRAMP(NULL, sift_rs_map_preagg_try_granule((SiftAggMapPreagg *) a, o, &_ok, &_sift_eb)); }
SiftAggPgExpr * sift_agg_map_dim_open_rcol_expr(SiftAggMapPreagg *m, Expr *e, List *v, uint8 *sk, int *pay, int *nin, bool *ue, SiftAggPgExpr ***cs, int nc, int i, bool *ow) {
	F2B_PTR_TRAMP(SiftAggPgExpr *, NULL,
				  sift_rs_map_dim_open_rcol_expr(m, e, v, sk, pay, nin, ue, cs, nc, i, ow, &_r, &_sift_eb));
}
void sift_r3_raw_note_source_view_visit(void) { sift_phase_visit(sift_resource_id(col_lookup_raw_copy, source_view_visits, count)); }
bool sift_f2e_pg_pdel_idx_has(const void *px, uint64 tid) { return sift_pdel_idx_has((const SiftPendDelIndex *) px, tid); }
bool sift_f2e_pg_part_read_sec(void *rel, const void *part, const void *zs, uint64 off, uint64 len, void *dst, SiftErrBuf *err) {
	F2AGG_TRY_RET(err, bool, false,
				  (sift_part_read_section_bytes((Relation) rel, (const SiftPart *) part,
												(const SiftSecDirEntry *) zs, off, len, dst),
				   true));
}
void * sift_f2e_pg_read_sec_in_cx(Relation rel, const SiftPart *part, uint16 tag, MemoryContext cx, uint64 *len_out, SiftErrBuf *err) {
 void *result = NULL;
 SiftStatus st;
 SIFT_HOST_TRY(err, st) {
  MemoryContext old = cx ? MemoryContextSwitchTo(cx) : CurrentMemoryContext;
  result = sift_part_read_section(rel, part, tag, len_out);
  if (cx)
	  MemoryContextSwitchTo(old);
 }
 SIFT_HOST_CATCH();
 if (st != SIFT_STATUS_OK)
	 *len_out = 0;
 return st == SIFT_STATUS_OK ? result : NULL;
}
SiftGranuleView
sift_agg_correction_view(const SiftF2GranOffer *o, const bool *want)
{
	char	   *rec = MemoryContextAllocHuge(CurrentMemoryContext, o->gd->data_len);
	return (sift_phase_visit(sift_resource_id(col_preagg_overlay, correction_view_visits, count)), sift_part_read_granule_into(o->rel, o->part, o->g, want, o->gd, rec), sift_granule_open_part(o->rel, o->part, rec, o->gd->data_len, o->gd));
}
bool sift_agg_preagg_rows_known(const SiftAggVet *vet, AggVisMap *vis, const SiftF2GranOffer *o) {
	return o->vis != SIFT_GVIS_HEAP
			   ? o->vis == SIFT_GVIS_SETTLED
			   : (sift_agg_vis_part_settled(vet, o->desc) ||
				  sift_agg_vis_range_all_visible(vis, vet->heap, o->desc, o->gd->tid_min, o->gd->tid_max, 4096));
}
const Node *
sift_f2_agg_strip_relabel_node(const Node *e)
{
	while (e && IsA(e, RelabelType))
		e = (const Node *) ((const RelabelType *) e)->arg;
	return e;
}
bool sift_f2_agg_eval_const_or_runtime(const SiftAggSpec *spec, const Node *r, Datum *out, bool *isnull) {
	PlanState  *ps = spec->exec ? spec->exec->ps : NULL;
	if (IsA(r, Const))
		return (*isnull = ((const Const *) r)->constisnull, *out = ((const Const *) r)->constvalue, true);
	if (ps && !contain_var_clause((Node *) r) && !contain_volatile_functions((Node *) r) && !contain_subplans((Node *) r)) {
		int16		len;
		bool		byval;
		return (*out = ExecEvalExprSwitchContext(ExecInitExpr((Expr *) r, ps), GetPerTupleExprContext(ps->state), isnull), get_typlenbyval(exprType(r), &len, &byval), *out = *isnull ? (Datum) 0 : datumCopy(*out, byval, len), true);
	}
	return false;
}
void
sift_agg_scan_run_ext(const SiftAggSpec *sp, SiftAggGroup *g, Relation h, Relation idx, ScanKey k, int nk,
					  Snapshot sn, const uint64 *sk, int nsk, const SiftScopeRouter *rt, SiftAggScanStats *st,
					  SiftAggStarRun *star, SiftAggChunkFn nc, void *ca)
{
	SIFT_RS_CALL(NULL,
				 sift_rs_agg_scan_run_ext(sp, g, h, idx, k, nk, sn, sk, nsk, rt, st, star, nc, ca, &_sift_eb));
}
SiftAggScan * sift_agg_scan_begin(const SiftAggSpec *sp, Relation h, Relation idx, ScanKey k, int nk, const SiftStoreQuals *q, Snapshot sn, SiftAggScanStats *st, SiftAggStarRun *star, SiftAggRows *r, SiftAggBatchFn em, void *ea) {
	F2B_PTR_TRAMP(SiftAggScan *, NULL,
				  sift_rs_agg_scan_begin(sp, h, idx, k, nk, q, sn, st, star, r, em, ea, &_r, &_sift_eb));
}
void sift_agg_scan_morsel(SiftAggScan *s, SiftAggGroup *into, const SiftParPartHdr *h, uint32 f, uint32 n) { SIFT_RS_CALL(NULL, sift_rs_agg_scan_morsel(s, into, h, f, n, &_sift_eb)); }
void sift_agg_scan_unmatched(SiftAggScan *s) { sift_agg_pipe_finish(s->pipe); }
void sift_agg_scan_end(SiftAggScan *s) { SIFT_RS_CALL(NULL, sift_rs_agg_scan_end(s, &_sift_eb)); }
void sift_f2_agg_source_par_plan(EState *es, const SiftAggInput *in, SiftParPlan *o) { SIFT_RS_CALL(NULL, sift_rs_agg_source_par_plan(es, in, o, &_sift_eb)); }

extern uint64 sift_f2s3_loc_oldest_rs(void *ctx);
extern bool sift_f2s3_loc_evict_one_rs(void *ctx);
static const SiftCacheKind loc_tid_index_kind = {"f2_tid_indexes", sift_f2s3_loc_oldest_rs,
												 sift_f2s3_loc_evict_one_rs, NULL};

SiftStatus sift_f2s3_slab_gate_reread_try(SiftErrBuf *err) { SIFT_LEAF_TRY(SIFT_F2_GATE(SIFT_F2_GATE_SLAB_REREAD)); }

void
sift_f2s3_slab_visit_keep(void)
{
	sift_phase_visit(sift_resource_id(core_cache_eviction, keep_rows_visits, count));
}

void
sift_f2s3_par_visit_window(void)
{
	sift_phase_visit(sift_resource_id(agg_parallel_stream, f2_plan_window_visits, count));
}
void sift_f2s3_loc_register_cache(void) {
	sift_cache_register(&loc_tid_index_kind);
	f2_gbuf_register_invalidation();
}
void sift_f2s3_loc_rel_meta(Relation rel, Oid *relid, uint32 *relhash, bool *is_index) {
	*relid = RelationGetRelid(rel);
	*relhash = sift_f2_rel_hash(rel);
	*is_index = rel->rd_rel->relkind == RELKIND_INDEX;
}
Size sift_f2s3_loc_tid_limit(void) { return sift_limit_or(tid_index_max, 64); }
void sift_f2s3_loc_pin_uncache_if_over(SiftF2PartPin *pin) {
	if (!pin->uncached) {
		sift_cache_resync_context(pin->cx);
		if (!sift_cache_commit())
			sift_f2_pin_uncache(pin);
	}
}
SiftStatus sift_f2s3_loc_packed_call_try(SiftF2PackedHit packed_fn, SiftF2PartPin *pin, const SiftPartitionEntry *entry, const SiftTidHashHit *hits, int nhits, void *arg, bool *taken_out, SiftErrBuf *err) {
	SIFT_LEAF_TRY(*taken_out = packed_fn(pin, entry, hits, nhits, arg));
}
SiftF2GranuleLoader sift_f2s3_loc_gbuf_load_fn(void) { return sift_f2_gbuf_load; }

void
sift_f2s3_loc_visit_build(void)
{
	sift_phase_visit(sift_resource_id(col_tid_locate, tid_index_build_visits, count));
#ifdef SIFT_TESTING
	if (sift_test_phase_gate)
		elog(DEBUG1, "sift locate index build");
#endif
}
bool sift_f2s3_loc_stress(void) {
#ifdef SIFT_TESTING
	return sift_cache_stress;
#else
	return false;
#endif
}
SiftStatus f2e_loc_rel(Relation rel, SiftF2Rel **metadata, SiftErrBuf *err) { SIFT_LEAF_TRY(*metadata = sift_f2_rel(rel)); }
SiftStatus f2e_loc_load(Relation rel, SiftF2Store *store, SiftF2PartPin *pin, uint32 granule, SiftF2GranuleLoader loader, SiftF2GranuleBuf **buffer, SiftErrBuf *err) { SIFT_LEAF_TRY(*buffer = loader(rel, store, pin, granule)); }
SiftStatus f2e_loc_visit(SiftF2GranuleBuf *buffer, const SiftPartitionEntry *entry, const SiftPartTailView *tail, void *arg, SiftF2GranuleVisit visit, bool *stop, SiftErrBuf *err) {
	SIFT_LEAF_TRY(*stop = visit(buffer, entry, tail, arg));
}
SiftStatus f2e_loc_accept(const SiftF2GranuleBuf *buffer, const SiftPartitionEntry *entry, int row, void *arg, SiftF2RowAccept accept, bool *accepted, SiftErrBuf *err) {
	SIFT_LEAF_TRY(*accepted = accept(buffer, entry, row, arg));
}
SiftStatus f2e_loc_appends(Relation rel, uint32 part_id, bool *recovery, uint64 *appends, SiftErrBuf *err) { SIFT_LEAF_TRY(
		*recovery = RecoveryInProgress();
		*appends = *recovery ? 0 : sift_part_appends(&rel->rd_locator, part_id);
	); }

#ifdef SIFT_TESTING
#include "executor/instrument.h"
#include "pgstat.h"

typedef struct LocateUsage {
	int64 blocks, hits, reads, dirtied, written, temp_read, temp_written;
	uint64 wal;
} LocateUsage;

SiftStatus f2e_loc_usage(Relation rel, LocateUsage *out, SiftErrBuf *err) { SIFT_LEAF_TRY(
		*out = (LocateUsage) {
			pgstat_should_count_relation(rel) ? rel->pgstat_info->counts.blocks_fetched : -1,
			pgBufferUsage.shared_blks_hit, pgBufferUsage.shared_blks_read, pgBufferUsage.shared_blks_dirtied,
			pgBufferUsage.shared_blks_written, pgBufferUsage.temp_blks_read, pgBufferUsage.temp_blks_written,
			pgWalUsage.wal_bytes
		};
	); }

SiftStatus f2e_loc_report(Relation rel, const LocateUsage *u, bool found, int requests, uint64 parts, uint64 granules, uint64 sleeps, SiftErrBuf *err) { SIFT_LEAF_TRY(
		int64 blocks = u->blocks < 0 ? -1 : rel->pgstat_info->counts.blocks_fetched - u->blocks;

		elog(DEBUG1, "sift locate work: attempts=%d retries=%d parts=" UINT64_FORMAT, requests, requests - 1, parts);
		elog(DEBUG1, "sift locate: found=%d tid_requests=%d granules=" UINT64_FORMAT " blocks=" INT64_FORMAT
			 " sleeps=" UINT64_FORMAT " hits=" INT64_FORMAT " reads=" INT64_FORMAT " dirtied=" INT64_FORMAT
			 " written=" INT64_FORMAT " temp_read=" INT64_FORMAT " temp_written=" INT64_FORMAT " wal=" UINT64_FORMAT,
			 found, requests, granules, blocks, sleeps, pgBufferUsage.shared_blks_hit - u->hits,
			 pgBufferUsage.shared_blks_read - u->reads, pgBufferUsage.shared_blks_dirtied - u->dirtied,
			 pgBufferUsage.shared_blks_written - u->written, (pgBufferUsage.temp_blks_read - u->temp_read) * BLCKSZ,
			 (pgBufferUsage.temp_blks_written - u->temp_written) * BLCKSZ, pgWalUsage.wal_bytes - u->wal);
	); }
#endif

SiftStatus
f2e_loc_begin(Relation rel, bool *guarded, bool *is_index, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		sift_phase_visit(sift_resource_id(col_tid_locate, locate_guarded_visits, count));
		*guarded = sift_horizon_read_guard(rel);
		*is_index = rel->rd_rel->relkind == RELKIND_INDEX;
	); }

SiftStatus f2e_loc_plan(Relation rel, MemoryContext pins, bool retry, const SiftPlanSnapshot **plan, SiftErrBuf *err) { SIFT_LEAF_TRY(
		SIFT_STEP(LOCATE_RETRY);
		*plan = sift_plan_cache_get(rel, pins);
		if (retry) {
#ifdef SIFT_TESTING
			elog(DEBUG1, "sift locate restart");
#endif
			SIFT_F2_GATE(SIFT_F2_GATE_LOCATE_AGAIN);
		}
	); }

void f2e_loc_packed(SiftF2PackedTry *packed, uint64 version, SiftF2PackedHit *hit, void **arg) {
	packed->manifest_ver = version;
	*hit = packed->hit;
	*arg = packed->arg;
}
void f2e_loc_found(const SiftF2PackedTry *packed, bool *found) { *found = packed->found; }

void
f2e_loc_candidates(void)
{
	sift_phase_visit(sift_resource_id(col_tid_locate, visit_candidates_visits, count));
}

SiftStatus
f2e_loc_finish(Relation rel, const SiftPlanSnapshot *plan, const SiftStructRead *read,
			   SiftF2Loc *loc, SiftF2LocateRemap remap, SiftF2RowCheck check, void *arg, uint64 tid,
			   int attempt, bool found, bool published, bool *result, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		*result = found;
		if (!found && remap) {
			*result = remap(plan, read, tid, loc, arg);
			if (!attempt && !published)
				SIFT_F2_GATE(SIFT_F2_GATE_LOCATE_MISS);
		}
		if (*result && check) {
			loc->captured_version = plan->manifest_version;
			check(rel, tid, loc, arg);
			loc->captured_version = 0;
		}
		if (!attempt && published)
			SIFT_F2_GATE(SIFT_F2_GATE_LOCATE_PUBLISHED);
	); }

SiftStatus f2e_slab_info(const SiftF2Store *store, const SiftPartSpec **spec, Snapshot *snapshot, bool *recovery, SiftErrBuf *err) { SIFT_LEAF_TRY(
		*spec = &store->spec;
		*snapshot = ActiveSnapshotSet() ? GetActiveSnapshot() : GetTransactionSnapshot();
		*recovery = RecoveryInProgress();
	); }

SiftStatus
f2e_slab_visible(Snapshot snap, const TransactionId *xmin, const CommandId *cmin, uint8 *visible,
				 int rows, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		SiftXidCache cache;
		sift_xid_cache_init(&cache, snap);
		for (int i = 0; i < rows; i++)
			visible[i] = sift_vis_inserted_cached(&cache, xmin[i], cmin[i]);
	); }

SiftStatus
f2e_slab_part(Relation rel, const SiftPartSpec *spec, SiftRowBuf *buffer, SiftPartDesc *desc,
			  uint32 part_id, SiftPart **part, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		SiftColIn *cols = palloc(Max(spec->ncols, 1) * sizeof(*cols));
		SiftRows rows = sift_rowbuf_rows(buffer, cols, spec);
		*part = sift_part_rows_in_memory(rel, part_id, SIFT_TIER_HOT_L0, &rows, desc);
	); }

SiftStatus f2e_slab_plan(Relation rel, MemoryContext cx, SiftPlanPartMatch match, void *arg, const SiftPlanSnapshot **plan, SiftErrBuf *err) { SIFT_LEAF_TRY(
		*plan = match ? sift_plan_hydrated_get_matching(rel, cx, match, arg)
					  : sift_plan_hydrated_get(rel, cx);
	); }
