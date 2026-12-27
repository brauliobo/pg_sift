#include "postgres.h"
#include "table/f2/ffi.h"
#include "postgres/pg_storage.h"
#include "access/attmap.h"
#include "utils/tuplesort.h"
#include "executor/nodeSubplan.h"
#include "nodes/makefuncs.h"
#include "optimizer/appendinfo.h"
#include "optimizer/optimizer.h"
#include "optimizer/pathnode.h"
#include "optimizer/paths.h"
#include "optimizer/restrictinfo.h"
#include "parser/parsetree.h"
#include "rewrite/rewriteManip.h"
#include "utils/spccache.h"
#include "agg/par/ffi.h"
#include "agg/ext.h"
#include "agg/ffi.h"
#include "agg/star/ffi.h"
#include "col/ffi.h"
#include "col/f2/journal.h"
#include "col/f2/tier/ffi.h"
#include "col/f2/agg/scan_int.h"
#include "col/f2/agg/ffi.h"
#include "col/f2/meta.h"
#include "col/f2/del/pend.h"
#include "col/f2/ffi.h"
#include "col/f2/cube/int.h"
#include "core/ffi.h"
#include "postgres/ffi.h"
#include "nodes/pathnodes.h"
#include "nodes/primnodes.h"
#include "nodes/execnodes.h"
#include "optimizer/cost.h"
#include "parser/parse_relation.h"
#include "utils/lsyscache.h"
#include "utils/selfuncs.h"
#include "agg/expr/pg.h"
#include "core/sift.h"
#include "core/compat.h"
#include "nodes/nodeFuncs.h"

static inline bool group_is_text_slot(const SiftAggCall *a) { return a->kind == SAGG_STRING_AGG || group_is_text_mm(a); }

static inline bool sift_agg_folds_overflow(const SiftAggCall *a) {
	const SiftAggKind base = sift_agg_kind_base(a->kind);

	return (base == SAGG_SUM || base == SAGG_AVG || (a->kind >= SAGG_STDDEV_POP && a->kind <= SAGG_VAR_SAMP)) && sift_agg_class(a->arg.typid) == SAGG_C_F64;
}
static inline bool group_is_ext(const SiftAggCall *a) { return (a->kind >= SAGG_STDDEV_POP && a->kind <= SAGG_BOOL_AND) || a->kind == SAGG_COUNT_ROWS || group_is_text_slot(a); }

static inline void
two_preagg_sort_stored(TwoPreaggCtx *ctx)
{
	const SiftStarDim *rdim = ctx->range_dim >= 0 ? ctx->u->pipe->dim[ctx->range_dim] : NULL;
	int			req_leaves[SIFT_AGG_MAX_KEYS + SIFT_STAR_MAX_KEYS + SIFT_STAR_MAX_DIMS + 1];
	bool		req_is_str[SIFT_AGG_MAX_KEYS + SIFT_STAR_MAX_KEYS + SIFT_STAR_MAX_DIMS + 1];
	int			nreq = 0;

	if (ctx->ext != NULL) {
		for (int i = 0; i < ctx->outer_spec->nkeys && nreq < (int) lengthof(req_leaves); i++)
			if (ctx->ext->keys[i].kind == STWO_KEY_ATTR && ctx->sp.attr_raw_leaf[i] >= 0) {
				req_leaves[nreq] = ctx->sp.attr_raw_leaf[i];
				req_is_str[nreq++] = sift_agg_class(ctx->outer_spec->key[i].typid) == SAGG_C_TEXT;
			}
		for (int s = 0; s < ctx->ext->n_spine_keys && nreq < (int) lengthof(req_leaves); s++)
			if (ctx->ext->spine_keys[s].kind == STWO_KEY_ATTR && ctx->sp.spine_attr_raw_leaf[s] >= 0) {
				req_leaves[nreq] = ctx->sp.spine_attr_raw_leaf[s];
				req_is_str[nreq++] = sift_agg_class(exprType(list_nth((List *) ctx->ext->spine_cell_keys, s))) == SAGG_C_TEXT;
			}
		for (uint32 m = ctx->ext->lookup_dims; m != 0 && nreq < (int) lengthof(req_leaves); m &= m - 1) {
			const int	d = pg_rightmost_one_pos32(m);

			if (ctx->sp.lookup_leaf[d] >= 0) {
				req_leaves[nreq] = ctx->sp.lookup_leaf[d];
				req_is_str[nreq++] = false;
			}
		}
		if (ctx->ext->mapping_entity_dim >= 0 && ctx->sp.entity_raw_leaf >= 0 && nreq < (int) lengthof(req_leaves)) {
			req_leaves[nreq] = ctx->sp.entity_raw_leaf;
			req_is_str[nreq++] = false;
		}
	}
	sift_preagg_stored_sort(ctx->stored, ctx->inner_spec->derived_list_preagg, ctx->u->vet.heap, ctx->u->host,
							&(SiftPreaggCovReq) {
								ctx->u->ps.pred, ctx->u->ps.npred, req_leaves, req_is_str, NULL, nreq,
								ctx->range_leaf, sift_agg_preagg_range_month_aligned(rdim),
								ctx->month_leaf, ctx->cal_stride, ctx->cal_date_source
							});
}
static inline void sift_derived_list_release(SiftDerivedListPart **slot) {
	if (*slot == NULL)
		return;
	sift_derived_list_unlock(*slot);
	sift_derived_list_close(*slot);
	*slot = NULL;
}
static inline bool sift_set_covers_i64(const int64_t *set, uint32_t n, int64_t lo, int64_t hi) {
	const uint64_t span = (uint64_t) hi - (uint64_t) lo;
	uint32_t	a = 0,
				b = n;

	SIFT_BISECT(uint32_t, m, a, b, set[m] < lo);
	return span < (uint64_t) (n - a) && set[a] == lo && set[a + span] == hi;
}

SiftStatus sift_pg_f2exec_scope_legs(void *p_1, void *p_2, void *p_3, int64 i_0, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		(void) ((*b_0) =
					(sift_scope_legs((Relation) p_1, (int32) i_0, (SiftScopeLeg *) p_3) == 1 &&
					 ((SiftScopeLeg *) p_3)[0].rel == ((const SiftScopeUnionProbe *) p_2)->legs[1].via_rel &&
					 ((SiftScopeLeg *) p_3)[0].member == ((const SiftScopeUnionProbe *) p_2)->legs[1].via_member &&
					 ((SiftScopeLeg *) p_3)[0].key == ((const SiftScopeUnionProbe *) p_2)->legs[1].via_join &&
					 (((const SiftScopeUnionProbe *) p_2)->legs[1].via_pred == NIL ||
					  equal(((const SiftScopeUnionProbe *) p_2)->legs[1].via_pred,
							((SiftScopeLeg *) p_3)[0].pred)))));
}
SiftStatus sift_pg_f2exec_agg_route_keys(void *p_1, void *p_2, void *p_3, int64 i_0, uint32 *w_0, uint32 w_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*w_0) = (uint32) sift_agg_route_keys((Oid) w_1, (Datum) i_0, (int64 *) p_1,
																(int32) (intptr_t) p_2, (int64 **) p_3)));
}
SiftStatus sift_pg_f2exec_f2_scope_open_plan(void **p_0, void *p_1, void *p_2, int64 i_0, int64 i_1, int64 i_2, uint32 w_1, bool b_0, bool b_1, SiftErrBuf *err) {
	SIFT_LEAF_TRY(SiftScopeSpan sp = {.all = b_0, .hi_open = b_1, .lo = i_1, .hi = i_2};
				  (void) ((*p_0) = sift_f2_scope_open_plan(
							  (Relation) ((void **) p_1)[0], ((const ScopeSpec *) ((void **) p_1)[1])->summary_oid,
							  ((const ScopeSpec *) ((void **) p_1)[1])->summary_gen,
							  ((const ScopeSpec *) ((void **) p_1)[1])->ord, (Snapshot) ((void **) p_1)[3],
							  ((const ScopeSpec *) ((void **) p_1)[1])->excl_col, (const int64 *) p_2, w_1,
							  (SiftKeyMap *) ((void **) p_1)[2], *(SiftMeasMask *) ((void **) p_1)[4],
							  ((const ScopeSpec *) ((void **) p_1)[1])->dim_mask,
							  ((const ScopeSpec *) ((void **) p_1)[1])->map_meas, sp, (i_0 & 1) != 0,
							  ((const ScopeSpec *) ((void **) p_1)[1])->map_each, (i_0 & 2) != 0));
	); }
SiftStatus sift_pg_f2exec_f2_scope_open_storage(void **p_0, void *p_1, void *p_2, int64 i_0, uint32 w_1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		(void) ((*p_0) = sift_f2_scope_open_storage(
					(const SiftScopeStorage *) ((void **) p_1)[0], (int32) (i_0 >> 32),
					(Snapshot) ((void **) p_1)[1], (int32) ((i_0 >> 8) & 0xFFFF), (const int64 *) p_2, w_1, NULL,
					*(SiftMeasMask *) ((void **) p_1)[2], (uint32) (uintptr_t) ((void **) p_1)[3], NIL,
					SIFT_SPAN_ALL, (i_0 & 1) != 0, false, (i_0 & 2) != 0)));
}
SiftStatus sift_pg_f2exec_f2s_readiness(void *p_0, void *p_1, int64 *i_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*i_0) = (int64) sift_f2s_readiness((Relation) p_0, (Snapshot) p_1))); }
SiftStatus sift_pg_f2exec_f2s_storage_cfg(void *p_0, void *p_1, void *p_2, void *p_3, int32 s_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_f2s_storage_cfg(&(SiftScopeStorage){.base = (Relation) p_0, .summaries = (Relation) p_1},
									   (const SiftF2Store *) p_2, s_1, (SiftF2ScopeCfg *) p_3));
}
SiftStatus sift_pg_f2exec_f2s_lists_possible(void *p_0, void *p_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = sift_f2s_lists_possible((const SiftF2Store *) p_0, (const SiftF2ScopeCfg *) p_1))); }
SiftStatus sift_pg_f2exec_f2s_list_value_leaf(void *p_0, int32 s_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = sift_f2s_list_value_leaf((const SiftF2Store *) p_0, s_1))); }
SiftStatus sift_pg_f2exec_f2_scope_excl_ok(void *p_0, int32 s_1, int32 s_2, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = sift_f2_scope_excl_ok((Relation) p_0, s_1, s_2))); }
SiftStatus sift_pg_f2exec_two_payload_equal(void *p_0, int64 i_0, int32 s_1, int32 s_2, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = sift_two_payload_equal((const SiftStarDim *) p_0, (uint32) s_1, (uint32) s_2,
														  (uint32) i_0)));
}
SiftStatus sift_pg_f2exec_f2s_key_members(void *p_0, void *p_1, int64 *i_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_f2s_key_members(((const SiftF2Scope *) p_0)->heap, ((const SiftF2Scope *) p_0)->rel,
									   ((const SiftF2Scope *) p_0)->summary, ((const SiftF2Scope *) p_0)->ord,
									   ((const SiftF2Scope *) p_0)->snap, NULL, i_0, 1, INT8OID, false,
									   (SiftScopeMembers *) p_1));
}
SiftStatus sift_pg_f2exec_horizon_vacuum_read_begin(void *p_0, void *p_1, void *p_2, int32 s_1, int32 s_2, bool *b_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY((void) ((*b_0) = s_1 == 0	  ? (sift_horizon_vacuum_read_begin((Relation) p_0), true)
								   : s_1 == 1 ? sift_scope_storage_open((const SiftScopeStorage *) p_0, s_2,
																		(SiftScopeMeta *) p_1, 0)
								   : s_1 == 2 ? sift_f2s_lists_of((SiftF2ScopeCfg *) p_0, (const SiftF2Store *) p_1,
																  (const SiftScopeMeta *) p_2)
											  : (sift_f2s_dims_of((SiftF2ScopeCfg *) p_0, (const SiftF2Store *) p_1,
																  (const SiftScopeMeta *) p_2),
												 true)));
}
SiftStatus sift_pg_f2exec_two_hash_probe(void **p_0, void *p_1, int32 s_1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		(void) ((*p_0) = s_1 == 0 ? (sift_two_hash_probe((struct TwoHash *) (*p_0), (TupleTableSlot *) p_1), NULL)
								  : sift_two_hash_next((struct TwoHash *) (*p_0))));
}
SiftStatus sift_pg_f2exec_agg_group_update_dist_cells(void *p_0, void *p_1, void *p_2, void *p_3, int32 s_1, bool b_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY(b_0 ? sift_agg_group_update_dist_cells((SiftAggGroup *) p_0, s_1, (const SiftBatchSel *) p_1,
														 (SiftVec **) p_2, (SiftVec **) p_3, false)
					  : sift_agg_group_update_cells((SiftAggGroup *) p_0, (const SiftBatchSel *) p_1,
													(SiftVec **) p_2, NULL, (const AggAcc *) p_3));
}
SiftStatus sift_pg_f2exec_agg_vec_put_datum(void *p_0, void *p_1, void *p_2, void *p_3, uint64 *u_0, uint32 w_1, int32 s_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY(bool nl = false;
	Datum v;
				  ((ExprContext *) p_0)->ecxt_outertuple = (TupleTableSlot *) p_1,
				  v = ExecEvalExpr((ExprState *) p_2, (ExprContext *) p_0, &nl),
				  (!nl && p_3) ? sift_agg_vec_put_datum((SiftVec *) p_3, (uint32) w_1, (Oid) s_1, v) : (void) 0,
				  (*u_0) = (uint64) v, (*b_0) = nl;
	); }
SiftStatus sift_pg_f2exec_make_attrmap(void **p_0, void *p_1, void *p_2, SiftErrBuf *err) { SIFT_LEAF_TRY(
		AttrMap    *mp = make_attrmap(RelationGetDescr((Relation) p_1)->natts);
		Relation	rel = (Relation) (*p_0);
		bool		wr = false;
		for (int i = 0; i < rel->rd_index->indnatts; i++)
			(rel->rd_index->indkey.values[i] > 0 && mp->attnums[rel->rd_index->indkey.values[i] - 1] == 0) ? (void) (mp->attnums[rel->rd_index->indkey.values[i] - 1] = i + 1) : (void) 0;
		(*p_0) = map_variable_attnos((Node *) p_2, 1, 0, mp, InvalidOid, &wr), ChangeVarNodes((Node *) (*p_0), 1, INDEX_VAR, 0), free_attrmap(mp);
	); }
SiftStatus sift_pg_f2exec_f2s_fresh_snapshot(void **p_0, bool b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = b_0 ? sift_f2s_fresh_snapshot() : (UnregisterSnapshot((Snapshot) (*p_0)), NULL))); }
SiftStatus sift_pg_f2exec_scope_specs(void **p_0, int32 s_1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		(void) ((*p_0) = (sift_scope_specs((Relation) (*p_0)) && s_1 < sift_scope_specs((Relation) (*p_0))->n)
							 ? (void *) sift_scope_specs((Relation) (*p_0))->s[s_1]
							 : NULL));
}
SiftStatus sift_pg_f2exec_f2s_read_members(void *p_0, void *p_1, void *p_2, void *p_3, void *p_4, void *p_5, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_f2s_read_members((SiftF2MemberRead *) p_0, (Relation) p_1, (Relation) p_2,
										(const SiftScopeSpec *) p_3, (Snapshot) p_4, (SiftKeyMap *) p_5));
}
SiftStatus sift_pg_f2exec_spool_budget(void **p_0, void *p_1, uint64 u_0, int32 s_1, SiftErrBuf *err) { SIFT_LEAF_TRY(s_1 == 0	 ? (void) ((*p_0) = sift_spool_budget((Size) u_0))
				  : s_1 == 1 ? sift_spool_write((SiftSpool *) (*p_0), p_1, (Size) u_0)
				  : s_1 == 2 ? sift_spool_rewind((SiftSpool *) (*p_0))
				  : s_1 == 3 ? (void) sift_spool_read((SiftSpool *) (*p_0), p_1, (Size) u_0)
							 : sift_spool_close((SiftSpool *) (*p_0)));
}
SiftStatus sift_pg_f2exec_scan_key_init(void *p_0, void *p_1, uint64 u_0, uint32 w_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		ScanKeyData key;
		ScanKeyInit(&key, 1, BTEqualStrategyNumber, (Oid) w_1, (Datum) u_0), index_rescan((IndexScanDesc) p_0, &key, 1, NULL, 0), (*b_0) = index_getnext_slot((IndexScanDesc) p_0, ForwardScanDirection, (TupleTableSlot *) p_1);
	); }
SiftStatus sift_pg_f2exec_index_beginscan(void **p_0, void *p_1, void *p_2, int32 s_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = sift_index_beginscan((Relation) (*p_0), (Relation) p_1, (Snapshot) p_2, s_1))); }
SiftStatus sift_pg_f2exec_index_endscan(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(index_endscan((IndexScanDesc) p_0)); }
SiftStatus sift_pg_f2exec_agg_input_init_rel(void *p_0, void *p_1, bool b_0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		SiftAggInput *inp = (SiftAggInput *) p_0;
		if (b_0)
			sift_agg_input_init_rel(inp, (Relation) p_1);
		else
			sift_agg_input_init_table(inp, (Relation) p_1);
	); }
SiftStatus sift_pg_f2exec_agg_bounds_of(void *p_0, void *p_1, void *p_2, uint32 w_1, int32 *s_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_agg_bounds_of((Node *) p_0, (Index) w_1, NULL, (SiftAggInput *) p_1, s_1, (SiftAggBound *) p_2)); }
SiftStatus sift_pg_f2exec_agg_or_ranges_of(void *p_0, void *p_1, void *p_2, uint32 w_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = sift_agg_or_ranges_of(CurrentMemoryContext, (Node *) p_0, (Index) w_1, NULL,
														 (SiftAggInput *) p_1, (SiftAggRangeSet *) p_2)));
}
SiftStatus sift_pg_f2exec_agg_input_attno(void *p_0, int32 *s_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*s_1) = sift_agg_input_attno((const SiftAggInput *) p_0, (AttrNumber) (*s_1)))); }
SiftStatus sift_pg_f2exec_preagg_cost_synopsis_read_meta(void *p_0, void **p_1, void *p_2, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		(void) (*(SiftColMetaPageData *) (*p_1) =
					p_2 ? sift_preagg_cost_synopsis_read_meta((Relation) p_0, (SiftPreaggCostSynopsis *) p_2, b_0)
						: sift_col_meta_read((Relation) p_0)));
}
SiftStatus sift_pg_f2exec_list_lookup_predicate(void *p_0, void *p_1, void *p_2, void **p_3, bool *b_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY((void) ((*b_0) = sift_list_lookup_predicate((Relation) p_0, (Relation) p_1, (const char *) p_2,
															  (List **) p_3)));
}
SiftStatus sift_pg_f2exec_list_lookup_simplify_notnull_coalesce(void **p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = sift_list_lookup_simplify_notnull_coalesce((Relation) (*p_0), (Node *) p_1))); }
SiftStatus sift_pg_f2exec_list_lookup_notnull_tautology(void *p_0, void *p_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = sift_list_lookup_notnull_tautology((Relation) p_0, (Node *) p_1))); }
SiftStatus sift_pg_f2exec_list_lookup_option(void **p_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = (void *) sift_list_lookup_option((Relation) (*p_0)))); }
SiftStatus sift_pg_f2exec_derived_cache_open(void **p_0, void *p_1, void *p_2, void *p_3, void *p_4, void *p_5, void *p_6, SiftErrBuf *err) { SIFT_LEAF_TRY(
		(void) ((*p_0) = sift_derived_cache_open(
					&(SiftListLookupSource){
						.index = (Relation) (*p_0),
						.base = (Relation) p_1,
						.schema = (const SiftColSchema *) p_2,
						.decl = sift_list_lookup_parse(
							(const char *) p_3,
							GET_STRING_RELOPTION((const SiftPreaggIndexOptions *) ((Relation) (*p_0))->rd_options,
												 unnest))},
					((const SiftColSchema *) p_2)->ncols, NULL, (Snapshot) p_4, (MemoryContext) p_5,
					(SiftMemTracker *) p_6)));
}
SiftStatus sift_pg_f2exec_derived_cache_close(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_derived_cache_close((SiftDerivedListCache *) p_0, AccessShareLock)); }
SiftStatus sift_pg_f2exec_derived_list_matches_view(void *p_0, void *p_1, uint32 w_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_derived_list_matches_view(
					  (SiftDerivedListPart *) p_0,
					  &(SiftDerivedListBuildView){.snapshot = ((SiftDerivedListCache *) p_1)->snap,
												  .header = ((SiftDerivedListCache *) p_1)->h,
												  .where = (char *) ((SiftDerivedListCache *) p_1)->r.where})
					  ? ((*b_0) = sift_lookup_granule_current_rdep((SiftDerivedListPart *) p_0, w_1,
																   (SiftDerivedListCache *) p_1),
						 MemoryContextReset(((SiftDerivedListCache *) p_1)->scratch_cx))
					  : (void) ((*b_0) = false));
}
SiftStatus sift_pg_f2exec_two_preagg_sort_stored(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(two_preagg_sort_stored((TwoPreaggCtx *) p_0)); }
SiftStatus sift_pg_f2exec_par_pool_wait(SiftErrBuf *err) { SIFT_LEAF_TRY(sift_par_pool_wait()); }
SiftStatus sift_pg_f2exec_preagg_stored_open_shared(void **p_0, void *p_1, void *p_2, void *p_3, int32 s_1, int32 s_2, SiftErrBuf *err) { SIFT_LEAF_TRY(
		(void) ((*p_0) = sift_preagg_stored_open_shared((Relation) (*p_0), (Relation) p_1, (const List *) p_2, s_1,
														(const List *const *) p_3, s_2)));
}
SiftStatus sift_pg_f2exec_preagg_stored_can_open(void *p_0, void *p_1, void *p_2, void *p_3, int32 s_1, bool *b_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY((void) ((*b_0) = sift_preagg_stored_can_open((Relation) p_0, (Relation) p_1, (Relation) p_2,
															   (const List *) p_3, s_1, NULL, NULL)));
}
SiftStatus sift_pg_f2exec_derived_list_open_query(void **p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = sift_derived_list_open_query((Relation) (*p_0), (const SiftPart *) p_1))); }
SiftStatus sift_pg_f2exec_preagg_gran_nulls_read(void *p_0, void *p_1, void *p_2, uint32 w_1, int32 s_1, bool *b_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY((void) ((*b_0) = sift_preagg_gran_nulls_read((Relation) p_0, (const SiftPreaggPart *) p_1, s_1,
															   w_1, (SiftPreaggGranNulls *) p_2)));
}
SiftStatus sift_pg_f2exec_preagg_dist_span_read(void **p_0, void *p_1, uint64 u_0, uint64 u_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = sift_preagg_dist_span_read((Relation) (*p_0), (const SiftPreaggPart *) p_1, u_0, u_1))); }
SiftStatus sift_pg_f2exec_preagg_gran_read_projected_owned(void *p_0, void *p_1, void *p_2, void *p_3, uint32 w_1, int32 s_1, SiftErrBuf *err) {
	SIFT_LEAF_TRY(sift_preagg_gran_read_projected_owned((Relation) p_0, (const SiftPreaggPart *) p_1, s_1, w_1,
														(const struct SiftPreaggReadSpec *) p_2,
														(SiftPreaggGran *) p_3));
}
SiftStatus sift_pg_f2exec_preagg_stored_close(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_preagg_stored_close((SiftPreaggStored *) p_0)); }
SiftStatus sift_pg_f2exec_preagg_stored_close_list(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_preagg_stored_close_list((List *) p_0)); }
SiftStatus sift_pg_f2exec_derived_list_close(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_derived_list_close((SiftDerivedListPart *) p_0)); }
SiftStatus sift_pg_f2exec_derived_list_unlock(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_derived_list_unlock((SiftDerivedListPart *) p_0), sift_derived_list_close((SiftDerivedListPart *) p_0)); }
SiftStatus sift_pg_f2exec_derived_list_release(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_derived_list_release((SiftDerivedListPart **) p_0)); }
SiftStatus sift_pg_f2exec_derived_list_load_deps(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_derived_list_load_deps((SiftDerivedListPart *) p_0)); }
SiftStatus sift_pg_f2exec_derived_list_mvcc_bypass(void *p_0, void *p_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = sift_derived_list_mvcc_bypass((SiftDerivedListPart *) p_0, (Snapshot) p_1))); }
SiftStatus sift_pg_f2exec_agg_star_open_raw(void *p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_agg_star_open_raw((struct SiftAggStarRun *) p_0), sift_agg_star_attach((struct SiftAggStarRun *) p_0, (SiftAggPipe *) p_1)); }
SiftStatus sift_pg_f2exec_agg_star_next_raw(void *p_0, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = sift_agg_star_next_raw((struct SiftAggStarRun *) p_0))); }
SiftStatus sift_pg_f2exec_agg_star_attach(void *p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_agg_star_attach((struct SiftAggStarRun *) p_0, (SiftAggPipe *) p_1)); }
SiftStatus
sift_pg_f2exec_outer_plan_state(void **p_0, void **p_1, void **p_2, void **p_3, void **p_4, void **p_5, void **p_6,
								void **p_7, void **p_8, void **p_9, uint32 *w_0, uint32 *w_1, uint32 *w_2,
								uint32 *w_3, int32 *s_0, int32 *s_1, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		PlanState *state = *p_0;
		Plan *plan = state->plan;
		*p_0 = plan->targetlist;
		*p_1 = plan->qual;
		*p_2 = outerPlanState(state);
		*p_3 = innerPlanState(state);
		*p_4 = *p_5 = *p_6 = *p_7 = *p_8 = NULL;
		*p_9 = state->state->es_param_list_info;
		*w_0 = *w_1 = *w_2 = *w_3 = 0;
		*s_0 = 0;
		switch (nodeTag(state)) {
			case T_AppendState:
			case T_MergeAppendState:
				if (IsA(state, AppendState)) {
					AppendState *append = (AppendState *) state;
					*p_4 = append->appendplans;
					*s_0 = append->as_nplans;
				}
				else {
					MergeAppendState *merge = (MergeAppendState *) state;
					*p_4 = merge->mergeplans;
					*s_0 = merge->ms_nplans;
				}
				*w_0 = 1;
				break;
			case T_SubqueryScanState:
			case T_CteScanState:
				*p_5 = IsA(state, SubqueryScanState) ? ((SubqueryScanState *) state)->subplan
					: ((CteScanState *) state)->cteplanstate;
				*w_0 = 2;
				*w_3 = ((Scan *) plan)->scanrelid;
				break;
			case T_CustomScanState:
				*p_6 = ((CustomScan *) plan)->custom_scan_tlist;
				*p_8 = ((CustomScan *) plan)->custom_plans;
				*w_0 = 3;
				break;
			case T_IndexOnlyScanState:
				*p_6 = ((IndexOnlyScan *) plan)->indextlist;
				*w_0 = 4;
				*w_3 = ((Scan *) plan)->scanrelid;
				break;
			default:
				break;
		}
		switch (nodeTag(plan)) {
			case T_NestLoop:
				*p_6 = ((NestLoop *) plan)->nestParams;
				*w_1 = 1;
				*w_2 = ((NestLoop *) plan)->join.jointype;
				break;
			case T_HashJoin:
			case T_MergeJoin:
				*p_6 = IsA(plan, HashJoin) ? ((HashJoin *) plan)->hashclauses : ((MergeJoin *) plan)->mergeclauses;
				*w_1 = 2;
				break;
			case T_IndexScan:
			case T_BitmapHeapScan:
				*p_7 = IsA(plan, IndexScan) ? ((IndexScan *) plan)->indexqualorig
					: ((BitmapHeapScan *) plan)->bitmapqualorig;
				*w_1 = IsA(plan, IndexScan) ? 3 : 5;
				break;
			case T_IndexOnlyScan:
			{
				IndexOnlyScan *scan = (IndexOnlyScan *) plan;
				*p_7 = scan->indexqual;
				*p_8 = scan->recheckqual;
				*w_1 = 4;
				break;
			}
			default:
				break;
		}
		*s_1 = list_length(state->state->es_range_table);
	); }
SiftStatus sift_pg_f2exec_exec_rt_fetch(void **p_0, uint32 *w_0, uint32 *w_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) (({
		uint32 result_w0 = exec_rt_fetch((Index) (*w_1), ((PlanState *) (*p_0))->state)->relid;
		uint32 result_w1 = (uint32) exec_rt_fetch((Index) (*w_1), ((PlanState *) (*p_0))->state)->rtekind;
		bool result_b0 = exec_rt_fetch((Index) (*w_1), ((PlanState *) (*p_0))->state)->inh;
		(*b_0) = result_b0;
		(*p_0) = 0;
		(*w_0) = result_w0;
		(*w_1) = result_w1;
		(void) 0;
	})));
}
SiftStatus sift_pg_f2exec_paramno(void **p_0, int32 *s_0, int32 *s_1, int32 *s_2, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) (({
		int32 result_s0 = ((const NestLoopParam *) (*p_0))->paramno;
		int32 result_s1 = ((const NestLoopParam *) (*p_0))->paramval
							  ? (int32) ((const NestLoopParam *) (*p_0))->paramval->varno
							  : 0;
		int32 result_s2 =
			((const NestLoopParam *) (*p_0))->paramval ? ((const NestLoopParam *) (*p_0))->paramval->varattno : 0;
		bool result_b0 = ((const NestLoopParam *) (*p_0))->paramval != NULL;
		(*b_0) = result_b0;
		(*p_0) = 0;
		(*s_0) = result_s0;
		(*s_1) = result_s1;
		(*s_2) = result_s2;
		(void) 0;
	})));
}
SiftStatus sift_pg_f2exec_int_key(void **p_0, int64 *i_0, uint64 *u_0, uint32 *w_0, int32 *s_1, bool *b_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY(ParamListInfo pli = (ParamListInfo) (*p_0);
				  ParamExternData pd, *prm = (pli && (*s_1) > 0 && (*s_1) <= pli->numParams)
												 ? (pli->paramFetch ? pli->paramFetch(pli, (*s_1), true, &pd)
																	: &pli->params[(*s_1) - 1])
												 : NULL;
		*b_0 = prm && !prm->isnull && OidIsValid(prm->ptype);
		*w_0 = *b_0 ? prm->ptype : InvalidOid;
		*u_0 = *b_0 ? prm->value : 0;
		*i_0 = (*w_0 == INT2OID || *w_0 == INT4OID || *w_0 == INT8OID) ? sift_int_key(*w_0, *u_0) : 0;
		*p_0 = NULL;
		*s_1 = 0;
	); }
SiftStatus sift_pg_f2exec_int_key_202_1(int64 *i_0, uint64 u_0, uint32 w_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*i_0) = sift_int_key((Oid) w_1, (Datum) u_0))); }
SiftStatus sift_pg_f2exec_agg_pgexpr_exec(void *p_0, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = sift_agg_pgexpr_exec((const Node *) p_0))); }
SiftStatus sift_pg_f2exec_agg_pgexpr_item(void *p_0, void *p_1, void *p_2, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_agg_pgexpr_item((const SiftAggSpec *) p_0, (const SiftAggDerive *) p_1, (SiftAggPgItem *) p_2)); }
SiftStatus sift_pg_f2exec_agg_pgexpr_reset_cache(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_agg_pgexpr_reset_cache((SiftAggPgExpr *) p_0)); }
SiftStatus sift_pg_f2exec_agg_pgexpr_open(void **p_0, void *p_1, void *p_2, void *p_3, void *p_4, int32 s_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = sift_agg_pgexpr_open(
							  (MemoryContext) (*p_0), (PlanState *) p_1,
							  sift_agg_pgexpr_renumber((const Expr *) p_2, SIFT_AGG_PGX_RELID, 0, (List *) p_3),
							  s_1, (const SiftAggPgIn *) p_4)));
}
SiftStatus sift_pg_f2exec_agg_pgexpr_eval_one(void *p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_agg_pgexpr_eval_one((SiftAggPgExpr *) p_0, (const SiftVec *const *) p_1, 0)); }
SiftStatus sift_pg_f2exec_agg_folds_overflow(void **p_0, uint32 *w_0, uint32 *w_1, bool *b_0, bool *b_1, bool *b_2, SiftErrBuf *err) { SIFT_LEAF_TRY(
		const SiftAggCall *call = *p_0;
		*b_0 = group_is_gen(call);
		*b_1 = group_is_ext(call);
		*b_2 = sift_agg_folds_overflow(call);
		*w_0 = (uint32) group_acc_op(call);
		*w_1 = (uint32) sift_agg_nan_op(call);
		*p_0 = 0;
	); }
SiftStatus sift_pg_f2exec_set_covers_i64(void *p_0, int64 i_0, int64 i_1, uint32 w_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = sift_set_covers_i64((const int64 *) p_0, w_1, i_0, i_1))); }
SiftStatus sift_pg_f2exec_agg_star_scan_keys(void **p_0, void *p_1, void *p_2, int32 s_1, int32 s_2, int32 *s_3, SiftErrBuf *err) {
	SIFT_LEAF_TRY((void) ((*p_0) = sift_agg_star_scan_keys((SiftAggStarRun *) (*p_0), (Relation) p_1, (ScanKey) p_2,
														   s_1, s_2, s_3)));
}
SiftStatus sift_pg_f2exec_sink(void *p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY(((SiftAggPipe *) p_0)->sink(((SiftAggPipe *) p_0)->sink_arg, (const SiftBatchSel *) p_1, ((SiftAggPipe *) p_0)->keyvec, ((SiftAggPipe *) p_0)->argvec)); }
SiftStatus sift_pg_f2exec_agg_vet_begin(void *p_0, void *p_1, void *p_2, void *p_3, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_agg_vet_begin((SiftAggVet *) p_0, (Relation) p_1, (Snapshot) p_2, (SiftAggScanStats *) p_3)); }
SiftStatus sift_pg_f2exec_agg_bq_open(void **p_0, void *p_1, void *p_2, void *p_3, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = sift_agg_bq_open(
							  CurrentMemoryContext, ((UnRun *) (*p_0))->spec->vqual, (const SiftAggInput *) p_1,
							  (const SiftVec *(*)(void *, const SiftAggInCol *) ) p_2, p_3,
							  ((UnRun *) (*p_0))->spec->exec, ((UnRun *) (*p_0))->spec->vqual_ordered)));
}
SiftStatus sift_pg_f2exec_agg_bq_filter(void *p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_agg_bq_filter((SiftAggBq *) p_0, (SiftBatchSel *) p_1)); }
SiftStatus sift_pg_f2exec_agg_elem_eval(void *p_0, void *p_1, void *p_2, void *p_3, uint32 w_1, uint32 w_2, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_agg_elem_eval((SiftAggElemEval *) p_0, (const SiftVec *) p_1, w_1, w_2,
									 (const SiftUnnestIn *) p_2, (uint64 *) p_3));
}
SiftStatus sift_pg_f2exec_agg_elem_col_vec(void *p_0, void *p_1, void *p_2, void *p_3, void **p_4, uint32 w_1, uint32 w_2, int32 s_1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		(void) (*(SiftVec *) (*p_4) = sift_agg_elem_col_vec((const SiftAggXElem *) p_0, s_1, (SiftVecType) w_1, p_1,
															(const uint64 *) p_2, w_2, (MemoryContext) p_3)));
}
SiftStatus sift_pg_f2exec_f2_agg_zone_tests(void **p_0, void *p_1, void *p_2, void *p_3, int32 *s_1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		(void) ((*p_0) = (void *) sift_f2_agg_zone_tests((const SiftAggSpec *) (*p_0), (Relation) p_1,
														 (SiftAggStarRun *) p_2, s_1, (SiftAggScanStats *) p_3)));
}
SiftStatus sift_pg_f2exec_un_setup(void *p_0, void *p_1, void *p_2, void *p_3, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_un_setup((SiftUnEmit *) p_0, (const SiftUnLayout *) p_1, (SiftAggGroup *) p_2, (SiftAggStarRun *) p_3)); }
SiftStatus sift_pg_f2exec_un_emit_pairs(void *p_0, void *p_1, void *p_2, uint32 w_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_un_emit_pairs((SiftUnEmit *) p_0, (const SiftVec *) p_1, (const SiftVec *) p_2, w_1)); }
SiftStatus sift_pg_f2exec_un_pair_buf_flush(void *p_0, void *p_1, void *p_2, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_un_pair_buf_flush((SiftUnPairBuf *) p_0, (const SiftUnEmit *) p_1, (const SiftVec *) p_2)); }
SiftStatus sift_pg_f2exec_un_pair_buf_push(void *p_0, void *p_1, void *p_2, void *p_3, uint32 w_1, uint32 w_2, SiftErrBuf *err) {
	SIFT_LEAF_TRY(sift_un_pair_buf_push((SiftUnPairBuf *) p_0, (const SiftUnEmit *) p_1, (const SiftVec *) p_2,
										(const SiftVec *) p_3, w_1, w_2));
}
SiftStatus sift_pg_f2exec_un_emit_chunk_batched(void *p_0, void *p_1, void *p_2, void *p_3, void *p_4, void *p_5, uint32 *w_0, uint32 w_1, uint32 w_2, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*w_0) = sift_un_emit_chunk_batched(
							  (SiftUnPairBuf *) p_0, (const SiftUnEmit *) p_1, (const SiftVec *) p_2,
							  (const SiftVec *) p_3, (const uint64 *) p_4, w_1, w_2, (ErrorData *const *) p_5)));
}
SiftStatus sift_pg_f2exec_un_month_column(void *p_0, void *p_1, void *p_2, void *p_3, void **p_4, uint32 w_1, int32 s_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) (*(SiftVec *) (*p_4) =
							  sift_un_month_column((SiftUnEmit *) p_0, s_1, (const SiftVec *) p_1, (uint16) w_1,
												   (const uint64 *) p_2, (MemoryContext) p_3)));
}
SiftStatus sift_pg_f2exec_un_pairs_new(void **p_0, uint32 w_1, int32 s_1, int32 s_2, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = sift_un_pairs_new(CurrentMemoryContext, (SiftAggPipe *) (*p_0), s_1, s_2, w_1))); }
SiftStatus sift_pg_f2exec_create_executor_state(void **p_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = CreateExecutorState())); }
SiftStatus sift_pg_f2exec_free_executor_state(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(FreeExecutorState((EState *) p_0)); }
SiftStatus sift_pg_f2exec_agg_exec_context(void **p_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = sift_agg_exec_context((const SiftAggSpec *) (*p_0)))); }
SiftStatus sift_pg_f2exec_agg_recfn_new(void **p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = sift_agg_recfn_new(CurrentMemoryContext, (const SiftAggXElem *) (*p_0), (List *) p_1))); }
SiftStatus sift_pg_f2exec_exec_prepare_expr(void **p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = ExecPrepareExpr((Expr *) (*p_0), (EState *) p_1))); }
SiftStatus sift_pg_f2exec_agg_late_probe_open(void **p_0, void *p_1, void *p_2, void *p_3, SiftErrBuf *err) { SIFT_LEAF_TRY(p_3 ? (void) (((SiftAggRecFn *) p_3)->need_val = (p_1 != NULL)) : (void) 0,
				  (void) ((*p_0) = sift_agg_late_probe_open((List *) (*p_0), (List *) p_1, (EState *) p_2,
															(SiftAggRecFn *) p_3)));
}
SiftStatus sift_pg_f2exec_agg_recfn_free(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_agg_recfn_free((SiftAggRecFn *) p_0)); }
SiftStatus sift_pg_f2exec_agg_row_tests_open_exec(void *p_0, void *p_1, void *p_2, SiftErrBuf *err) { SIFT_LEAF_TRY(((UnRun *) p_0)->tests =
					  sift_agg_row_tests_open_exec(CurrentMemoryContext, ((UnRun *) p_0)->spec),
				  sift_agg_row_tests_bind_dims(((UnRun *) p_0)->tests, ((UnRun *) p_0)->star,
											   (int (*)(void *, const SiftAggCol *)) p_1, p_2));
}
SiftStatus sift_pg_f2exec_agg_row_tests_eval_mask(void *p_0, void *p_1, uint32 w_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_agg_row_tests_eval_mask(
		((UnRun *) p_0)->tests, (const SiftAggStreamIn *) p_1, ((UnRun *) p_0)->fv, ((UnRun *) p_0)->outer_slot,
		((UnRun *) p_0)->held, w_1, ((UnRun *) p_0)->yes, ((UnRun *) p_0)->known));
}
SiftStatus sift_pg_f2exec_vx_out_init(void *p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_vx_out_init((SiftVxOut *) p_0, (MemoryContext) p_1)); }
SiftStatus sift_pg_f2exec_pdel_lookup(void **p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = (void *) sift_pdel_lookup((bool (*) (void *, uint64)) (*p_0), p_1))); }
SiftStatus sift_pg_f2exec_agg_spec_vatt_col(void *p_0, void **p_1, uint32 w_1, int32 s_1, int32 s_2, SiftErrBuf *err) { SIFT_LEAF_TRY(
		(void) (*(SiftAggCol *) (*p_1) = sift_agg_spec_vatt_col((const SiftAggSpec *) p_0, s_1, (Oid) w_1, s_2)));
}
SiftStatus sift_pg_f2exec_f2_agg_doc_cache_get(void **p_0, void *p_1, uint64 u_0, int32 s_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = (void *) sift_f2_agg_doc_cache_get(
							  &((UnRun *) (*p_0))->vet, ((UnRun *) (*p_0))->stats, (MemoryContext) p_1,
							  &((UnRun *) (*p_0))->doc_cache, &((UnRun *) (*p_0))->doc_cache_n,
							  &((UnRun *) (*p_0))->doc_cache_cap, &((UnRun *) (*p_0))->doc_cache_has_tid,
							  &((UnRun *) (*p_0))->doc_cache_last_tid, (AttrNumber) s_1, u_0)));
}
SiftStatus sift_pg_f2exec_agg_json_payload_member(void *p_0, void *p_1, void *p_2, void **p_3, uint32 w_1, uint32 *w_2, bool *b_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY((void) ((*b_0) = sift_agg_json_payload_member((const char *) p_0, w_1, (List *) p_1,
																(MemoryContext) p_2, (const char **) p_3, w_2)));
}
SiftStatus sift_pg_f2exec_agg_json_array_length(void *p_0, void *p_1, int64 *i_0, uint32 w_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = sift_agg_json_array_length((const char *) p_0, w_1, (MemoryContext) p_1, i_0))); }

static uint64 cost_bits(double value) {
	uint64 bits;

	memcpy(&bits, &value, sizeof(bits));
	return bits;
}

void sift_plan_read_var(const Var *p, uint64 *r) {
	r[0] = p->varno;
	r[1] = (uint64) (int64) p->varattno;
	r[2] = p->varlevelsup;
	r[3] = p->vartype;
	r[4] = (uint64) (int64) p->vartypmod;
	r[5] = p->varcollid;
}

void sift_plan_read_constant(const Const *p, uint64 *r) {
	r[0] = p->consttype;
	r[1] = p->constisnull;
	r[2] = p->constvalue;
}

void sift_plan_read_param(const Param *p, uint64 *r) {
	r[0] = p->paramkind;
	r[1] = (uint64) (int64) p->paramid;
	r[2] = p->paramtype;
}

void sift_plan_read_operator(const OpExpr *p, uint64 *r) {
	r[0] = p->opno;
	r[1] = SIFT_U64_PTR(p->args);
}

void sift_plan_read_function(const FuncExpr *p, uint64 *r) {
	r[0] = p->funcid;
	r[1] = p->funcformat;
	r[2] = SIFT_U64_PTR(p->args);
}

void sift_plan_read_nulltest(const NullTest *p, uint64 *r) {
	r[0] = p->argisrow;
	r[1] = SIFT_U64_PTR(p->arg);
}

void sift_plan_read_scalar_array(const ScalarArrayOpExpr *p, uint64 *r) {
	r[0] = p->opno;
	r[1] = p->useOr;
	r[2] = SIFT_U64_PTR(p->args);
}

void sift_plan_read_case(const CaseExpr *p, uint64 *r) {
	r[0] = SIFT_U64_PTR(p->arg);
	r[1] = SIFT_U64_PTR(p->args);
	r[2] = SIFT_U64_PTR(p->defresult);
}

void sift_plan_read_target(const TargetEntry *p, uint64 *r) {
	r[0] = SIFT_U64_PTR(p->expr);
	r[1] = (uint64) (int64) p->resno;
	r[2] = p->ressortgroupref;
}

void sift_plan_read_window(const WindowFunc *p, uint64 *r) {
	r[0] = p->winfnoid;
	r[1] = p->wintype;
	r[2] = p->winref;
	r[3] = p->winstar;
	r[4] = SIFT_U64_PTR(p->args);
	r[5] = SIFT_U64_PTR(p->aggfilter);
	r[6] = SIFT_U64_PTR(p->runCondition);
}

void sift_plan_read_condition(const WindowFuncRunCondition *p, uint64 *r) {
	r[0] = p->opno;
	r[1] = p->wfunc_left;
	r[2] = SIFT_U64_PTR(p->arg);
}

void sift_plan_read_clause(const WindowClause *p, uint64 *r) {
	r[0] = p->winref;
	r[1] = SIFT_U64_PTR(p->partitionClause);
	r[2] = SIFT_U64_PTR(p->orderClause);
}

void sift_plan_read_sort(const SortGroupClause *p, uint64 *r) {
	r[0] = p->sortop;
	r[1] = p->nulls_first;
}

void sift_plan_read_restrict(const RestrictInfo *p, uint64 *r) {
	r[0] = p->pseudoconstant;
	r[1] = SIFT_U64_PTR(p->clause);
}

void sift_plan_read_aggregate(const Aggref *p, uint64 *r) {
	r[0] = p->aggfnoid;
	r[1] = p->aggstar;
	r[2] = p->aggkind;
	r[3] = SIFT_U64_PTR(p->args);
	r[4] = SIFT_U64_PTR(p->aggdistinct);
	r[5] = SIFT_U64_PTR(p->aggorder);
}

void sift_plan_read_path(const Path *p, uint64 *r) {
	r[0] = nodeTag(p);
	r[1] = SIFT_U64_PTR(p->parent);
	r[2] = SIFT_U64_PTR(p->pathtarget);
	r[3] = SIFT_U64_PTR(p->param_info);
	r[4] = p->parallel_safe;
	r[5] = cost_bits(p->rows);
	r[6] = cost_bits(p->startup_cost);
	r[7] = cost_bits(p->total_cost);
}

void sift_plan_read_path_data(const Path *pt, uint64 *r) {
	r[0] = SIFT_U64_PTR(pt->pathkeys);
	r[1] = pt->pathtarget != NULL ? (uint64) (int64) pt->pathtarget->width : 0;
	r[2] = pt->pathtarget != NULL ? SIFT_U64_PTR(pt->pathtarget->exprs) : 0;
	r[3] = IsA(pt, CustomPath) ? SIFT_U64_PTR(((const CustomPath *) pt)->methods) :
		IsA(pt, SubqueryScanPath) ? SIFT_U64_PTR(((const SubqueryScanPath *) pt)->subpath) :
		IsA(pt, ProjectionPath) ? SIFT_U64_PTR(((const ProjectionPath *) pt)->subpath) :
		IsA(pt, MemoizePath) ? SIFT_U64_PTR(((const MemoizePath *) pt)->subpath) :
		IsA(pt, LimitPath) ? SIFT_U64_PTR(((const LimitPath *) pt)->subpath) :
		IsA(pt, SortPath) ? SIFT_U64_PTR(((const SortPath *) pt)->subpath) :
		IsA(pt, IncrementalSortPath) ? SIFT_U64_PTR(((const IncrementalSortPath *) pt)->spath.subpath) :
		IsA(pt, GatherMergePath) ? SIFT_U64_PTR(((const GatherMergePath *) pt)->subpath) :
		IsA(pt, NestPath) ? SIFT_U64_PTR(((const NestPath *) pt)->jpath.outerjoinpath) : 0;
	r[4] = IsA(pt, CustomPath) ? SIFT_U64_PTR(((const CustomPath *) pt)->custom_paths) :
		IsA(pt, LimitPath) ? SIFT_U64_PTR(((const LimitPath *) pt)->limitOffset) :
		IsA(pt, NestPath) ? SIFT_U64_PTR(((const NestPath *) pt)->jpath.innerjoinpath) : 0;
	r[5] = IsA(pt, CustomPath) ? SIFT_U64_PTR(((const CustomPath *) pt)->custom_private) : 0;
}

void sift_plan_read_relation(const RelOptInfo *p, uint64 *r) {
	r[0] = p->relid;
	r[1] = p->reloptkind;
	r[2] = p->rtekind;
	r[3] = p->consider_parallel;
	r[4] = (uint64) (int64) p->rel_parallel_workers;
	r[5] = cost_bits(p->rows);
	r[6] = cost_bits(p->tuples);
	r[7] = SIFT_U64_PTR(p->baserestrictinfo);
}

void sift_plan_read_rel_target(const RelOptInfo *p, uint64 *r) {
	r[0] = SIFT_U64_PTR(p->reltarget);
	r[1] = p->reltarget != NULL ? SIFT_U64_PTR(p->reltarget->exprs) : 0;
	r[2] = SIFT_U64_PTR(p->pathlist);
	r[3] = SIFT_U64_PTR(p->lateral_relids);
}

void sift_plan_read_root(const PlannerInfo *p, uint64 *r) {
	r[0] = SIFT_U64_PTR(p->parse);
	r[1] = p->glob->parallelModeOK;
	r[2] = p->glob->boundParams != NULL;
	r[3] = p->parent_root != NULL;
	r[4] = p->query_level;
	r[5] = SIFT_U64_PTR(p->sort_pathkeys);
	r[6] = SIFT_U64_PTR(p->window_pathkeys);
	r[7] = SIFT_U64_PTR(p->distinct_pathkeys);
}

void sift_plan_query_properties(const Query *p, uint64 *r) {
	r[0] = p->commandType;
	r[1] = (p->hasAggs ? 1U : 0U) |
		(p->hasWindowFuncs ? 2U : 0U) |
		(p->hasTargetSRFs ? 4U : 0U) |
		(p->hasDistinctOn ? 8U : 0U) |
		(p->groupClause != NIL ? 16U : 0U) |
		(p->groupingSets != NIL ? 32U : 0U) |
		(p->distinctClause != NIL ? 64U : 0U) |
		(p->setOperations != NULL ? 128U : 0U) |
		(p->rowMarks != NIL ? 256U : 0U) |
		((uint32) p->limitOption << 16);
	r[2] = SIFT_U64_PTR(p->targetList);
	r[3] = SIFT_U64_PTR(p->sortClause);
	r[4] = SIFT_U64_PTR(p->distinctClause);
	r[5] = SIFT_U64_PTR(p->windowClause);
	r[6] = SIFT_U64_PTR(p->limitCount);
	r[7] = SIFT_U64_PTR(p->limitOffset);
}

void sift_plan_read_grouping(const PlannerInfo *p, uint64 *r) {
	r[0] = SIFT_U64_PTR(p->processed_groupClause);
	r[1] = SIFT_U64_PTR(p->processed_tlist);
	r[2] = SIFT_U64_PTR(p->parse->groupClause);
}

void sift_plan_read_unwrap(const Node *p, uint64 *r) {
	r[0] = IsA(p, RelabelType) ? SIFT_U64_PTR(((const RelabelType *) p)->arg) :
		IsA(p, PlaceHolderVar) ? SIFT_U64_PTR(((const PlaceHolderVar *) p)->phexpr) :
		IsA(p, CoerceViaIO) ? SIFT_U64_PTR(((const CoerceViaIO *) p)->arg) :
		IsA(p, CaseWhen) ? SIFT_U64_PTR(((const CaseWhen *) p)->result) :
		IsA(p, RangeTblFunction) ? SIFT_U64_PTR(((const RangeTblFunction *) p)->funcexpr) : 0;
	r[1] = IsA(p, RelabelType) ? ((const RelabelType *) p)->resulttype : 0;
}
static Node *pwt_initplan_mut(Node *n, PlannerInfo *root) {
	if (n != NULL && IsA(n, Param) && ((const Param *) n)->paramkind == PARAM_EXEC) {
		SIFT_LINEAR_WALK(w, list_length(root->init_plans));
		foreach_node(SubPlan, sp, root->init_plans) {
			SIFT_WALK_STEP(w);
			if (list_member_int(sp->setParam, ((const Param *) n)->paramid))
				return copyObject((Node *) sp);
		}
	}
	return expression_tree_mutator(n, pwt_initplan_mut, root);
}
typedef struct PwtRowMutCtx {
	int			(*place_fn) (void *, const Var *);
	void	   *ctx;
} PwtRowMutCtx;
static Node *pwt_row_var_mut(Node *n, PwtRowMutCtx *mc) {
	if (n != NULL && IsA(n, Var)) {
		Var		   *v = (Var *) copyObject(n);
		v->varattno = (AttrNumber) (mc->place_fn(mc->ctx, v) + 1);
		return (Node *) v;
	}
	return expression_tree_mutator(n, pwt_row_var_mut, mc);
}

void sift_plan_param(ParamListInfo params, int id, uint64 *r) {
	ParamExternData work;
	const ParamExternData *prm = params->paramFetch ? params->paramFetch(params, id, false, &work) : &params->params[id - 1];

	r[0] = prm->value;
	r[1] = prm->isnull;
	r[2] = prm->ptype;
}

void sift_plan_rte(PlannerInfo *root, EState *estate, Index idx, int att, uint64 *r) {
	RangeTblEntry *rte = root ? planner_rt_fetch(idx, root) : exec_rt_fetch(idx, estate);

	r[0] = rte->relid;
	r[1] = rte->rtekind;
	r[2] = rte->eref ? SIFT_U64_PTR(rte->eref->aliasname) : 0;
	r[3] = att > 0 ? SIFT_U64_PTR(get_rte_attribute_name(rte, (AttrNumber) att)) : 0;
	r[4] = att > 0 && rte->eref && att <= list_length(rte->eref->colnames)
		? SIFT_U64_PTR(strVal(list_nth(rte->eref->colnames, att - 1))) : 0;
	r[5] = SIFT_U64_PTR(rte->functions);
}

void sift_plan_distinct(PlannerInfo *root, Node *expr, uint64 *r) {
	VariableStatData vd;
	bool isdef = false;

	examine_variable(root, expr, 0, &vd);
	r[1] = cost_bits(get_variable_numdistinct(&vd, &isdef));
	ReleaseVariableStats(vd);
	r[0] = isdef;
}

double sift_plan_qual_cost(Node *expr, PlannerInfo *root) {
	QualCost cost = {0};

	cost_qual_eval_node(&cost, expr, root);
	return cost.per_tuple;
}

void sift_plan_price(Path *path, Cost startup, Cost total) {
	path->startup_cost = startup;
	path->total_cost = total;
}

CustomPath * sift_plan_copy(const CustomPath *path) { return sift_agg_copy_custom_path(path); }

void sift_plan_parallel(CustomPath *path, int workers, Cost startup, Cost total, List *paths, List *private_data) {
	path->path.parallel_aware = true;
	path->path.parallel_safe = true;
	path->path.parallel_workers = workers;
	sift_plan_price(&path->path, startup, total);
	path->custom_paths = paths;
	path->custom_private = private_data;
}

void sift_plan_keys(Path *path, List *keys) { path->pathkeys = keys; }

void
sift_plan_limit(LimitPath *limit, CustomPath *pushed, List *private_data, Node *offset)
{
	pushed->custom_private = private_data;
	limit->limitOffset = offset;
	if (IsA(limit->subpath, ProjectionPath)) {
		ProjectionPath *projection = palloc(sizeof(*projection));

		memcpy(projection, limit->subpath, sizeof(*projection));
		projection->subpath = &pushed->path;
		limit->subpath = &projection->path;
	}
	else
		limit->subpath = &pushed->path;
}

int32 sift_plan_width(const PlannerInfo *root, Index relid, AttrNumber att, int32 width) {
	const RelOptInfo *rel = relid > 0 && (int) relid < root->simple_rel_array_size ? root->simple_rel_array[relid] : NULL;

	if (rel && att >= rel->min_attr && att <= rel->max_attr && rel->attr_widths[att - rel->min_attr] > 0)
		return Max(width, rel->attr_widths[att - rel->min_attr]);
	return width;
}

double sift_plan_index_cost(PlannerInfo *root, IndexPath *path) {
	Cost startup = 0, total = 0;
	Selectivity selectivity = 0;
	double correlation = 0, pages = 0;

	if (path->indexinfo && path->indexinfo->amcostestimate)
		path->indexinfo->amcostestimate(root, path, 1.0, &startup, &total, &selectivity, &correlation, &pages);
	return total;
}

Node * sift_plan_init(Node *node, PlannerInfo *root) { return pwt_initplan_mut(node, root); }
static Var * index_var(Var *var) {
	Var *copy = copyObject(var);

	copy->varno = INDEX_VAR;
	return copy;
}

Node * sift_plan_nulltest(NullTest *expr, Var *var) {
	NullTest *copy = copyObject(expr);

	copy->arg = (Expr *) index_var(var);
	return (Node *) copy;
}

Node * sift_plan_operator(OpExpr *expr, Var *var, Oid op, Node *rhs) {
	OpExpr *copy = copyObject(expr);

	copy->opno = op;
	copy->opfuncid = get_opcode(op);
	copy->args = list_make2(index_var(var), copyObject(rhs));
	return (Node *) copy;
}

Node * sift_plan_array(ScalarArrayOpExpr *expr, Var *var, Node *rhs) {
	ScalarArrayOpExpr *copy = copyObject(expr);

	copy->args = list_make2(index_var(var), copyObject(rhs));
	return (Node *) copy;
}

void sift_plan_eval(ExprState *state, ExprContext *ctx, uint64 *r) {
	bool isnull = false;

	r[0] = ExecEvalExprSwitchContext(state, ctx, &isnull);
	r[1] = isnull;
}

void sift_plan_reset(ExprContext *ctx) { ResetExprContext(ctx); }

void sift_plan_slot(ExprContext *ctx, TupleTableSlot *slot) { ctx->ecxt_scantuple = slot; }

Node * sift_plan_row(Node *node, void *place, void *arg) {
	PwtRowMutCtx ctx = {(int (*) (void *, const Var *)) place, arg};

	return pwt_row_var_mut(node, &ctx);
}

void sift_plan_source_cost(PlannerInfo *root, const RelOptInfo *rel, List *exprs, const SiftAggRelSource *source, uint64 *r) {
	PathTarget target = {.exprs = exprs};
	RelOptInfo scan = *rel;
	Cost open = 0, total = 0;

	scan.reltarget = &target;
	sift_agg_source_scan_price(root, &scan, source, 0, &open, &total);
	r[0] = cost_bits(open);
	r[1] = cost_bits(total);
}

void sift_plan_sort_cost(PlannerInfo *root, double cost, double rows, int width, int memory, double limit, uint64 *r) {
	Path sort = {0};

	sift_cost_internal_sort(&sort, root, cost, rows, width, 0, memory, limit);
	r[0] = cost_bits(sort.startup_cost);
	r[1] = cost_bits(sort.total_cost);
}
