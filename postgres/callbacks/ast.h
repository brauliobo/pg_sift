#ifndef SIFT_CALLBACKS_AST_H
#define SIFT_CALLBACKS_AST_H
extern void (*const sift_vtbl_agg_exec_group_cube_approx[])(void);
extern void (*const sift_vtbl_agg_exec_sweep_exec[])(void);
extern void (*const sift_vtbl_agg_exec_vexpr_dkey[])(void);
extern void (*const sift_vtbl_agg_plan_ile[])(void);
extern void (*const sift_vtbl_agg_plan_plan_bridge_ast_helpers[])(void);
extern void (*const sift_vtbl_agg_plan_plan_expr_lower_mod[])(void);
extern void (*const sift_vtbl_agg_plan_plan_maint_entry[])(void);
extern void (*const sift_vtbl_agg_plan_plan_order_bsort_cursor[])(void);
extern void (*const sift_vtbl_agg_plan_plan_pb[])(void);
extern void (*const sift_vtbl_agg_plan_plan_pb_exports_mod[])(void);
extern void (*const sift_vtbl_agg_plan_plan_pb_exports_part3[])(void);
extern void (*const sift_vtbl_agg_plan_plan_qual_exports[])(void);
extern void (*const sift_vtbl_agg_plan_plan_qual_granule_bounds[])(void);
extern void (*const sift_vtbl_agg_plan_plan_qual_scan_bounds[])(void);
extern void (*const sift_vtbl_agg_plan_plan_quarantine_orch[])(void);
extern void (*const sift_vtbl_agg_plan_plan_quarantine_pg_ops[])(void);
extern void (*const sift_vtbl_agg_plan_plan_rewrites_plan_core[])(void);
extern void (*const sift_vtbl_col_am[])(void);
extern void (*const sift_vtbl_col_f2_kll[])(void);
extern void (*const sift_vtbl_f2_agg_proj[])(void);
extern void (*const sift_vtbl_f2_agg_stats_card_mstats_card[])(void);
extern void (*const sift_vtbl_f2_scope_preagg[])(void);
extern void (*const sift_vtbl_f2_scope_preagg_derived_maint_api[])(void);
extern void (*const sift_vtbl_f2_scope_preagg_pdl_pg_derived_bind[])(void);
extern void (*const sift_vtbl_f2_scope_preagg_pdl_pg_derived_ops_mod[])(void);
extern void (*const sift_vtbl_f2_storage_storage_build_scan[])(void);
extern void (*const sift_vtbl_f2_storage_storage_build_scan_mod[])(void);
extern void (*const sift_vtbl_f2_storage_storage_compact_exec_core[])(void);
extern void (*const sift_vtbl_f2_storage_storage_part_marks_mod[])(void);
extern void (*const sift_vtbl_f2_storage_storage_part_prune_mod[])(void);
extern void (*const sift_vtbl_f2_storage_storage_part_prune_time_bounds[])(void);
extern void (*const sift_vtbl_f2_storage_storage_root[])(void);
extern void (*const sift_vtbl_f2_storage_storage_root_rel[])(void);
extern void (*const sift_vtbl_f2_storage_storage_store_scan[])(void);
extern void (*const sift_vtbl_runtime_crt[])(void);
extern void (*const sift_vtbl_runtime_crt_host[])(void);
extern void (*const sift_vtbl_runtime_csys[])(void);
extern void (*const sift_vtbl_runtime_maint[])(void);
extern void (*const sift_vtbl_runtime_root_col[])(void);
extern void (*const sift_vtbl_runtime_root_zoneoff[])(void);
extern void (*const sift_vtbl_runtime_shm_agg_join_exports[])(void);
extern void (*const sift_vtbl_table_col_am[])(void);
#define agg_builtin_call_raises_queries ((bool (*)(const char *name, const char *src, List *args, Oid result, Oid inputcollid, Node *quals, List *rtable, List *queries, bool ignore_bc_trunc)) sift_vtbl_agg_plan_ile[5])
#define agg_relid_has_rls ((bool (*)(Oid relid)) sift_vtbl_agg_plan_ile[22])
#define agg_type_user_compared ((bool (*)(Oid type)) sift_vtbl_agg_plan_ile[6])
#define agg_volatile_call_quiet ((bool (*)(const char *src, List *args)) sift_vtbl_agg_plan_ile[4])
#define compile_preds ((void (*)(F2Scan *s, const SiftColSchema *schema)) sift_vtbl_f2_storage_storage_build_scan_mod[0])
#define key_value ((void (*)(Oid argtype, int32 typmod, Datum d, SiftColValue *v)) sift_vtbl_col_am[17])
#define part_open_slot ((bool (*)(Relation rel, F2Scan *s, SiftCdiMapSlot *slot, const SiftColSchema *schema, const SiftPartitionEntry *e, const SiftPartTailView *tv, uint64 snap_manifest_ver, SiftF2PartPin *pin, Snapshot snap, uint32 only_g, PartCx *cx)) sift_vtbl_f2_storage_storage_build_scan[1])
#define scan_preds ((bool (*)(IndexScanDesc scan, ColKeys *k, SiftColPred *preds)) sift_vtbl_col_am[18])
#define scan_slab ((void (*)(Relation rel, F2Scan *s, const SiftF2Rel *f, const SiftColSchema *schema, const SiftPartitionEntry *e, BlockNumber l0_head, const SiftPendDelIndex *px, Snapshot snap)) sift_vtbl_f2_storage_storage_build_scan[3])
#define scan_span ((void (*)(Relation rel, F2Scan *s, const SiftColSchema *schema, SiftF2PartPin *pin, const PartPreds *pp, uint32 lo, uint32 hi, const SiftPendDelIndex *px, Snapshot snap)) sift_vtbl_f2_storage_storage_build_scan[2])
#define sift_agg_arm_candidate_refused ((void (*)(const char *arm, const SiftRefusalCandidate *cand, AggRefusal why, const char *detail, bool of_shape)) sift_vtbl_agg_plan_plan_pb_exports_mod[6])
#define sift_agg_array_elems ((void (*)(ArrayType *a, Datum **elems, bool **nulls, int *n)) sift_vtbl_agg_plan_ile[9])
#define sift_agg_bounds_of ((void (*)(const Node *clause, Index relid, ParamListInfo params, SiftAggInput *in, int *n, SiftAggBound *bound)) sift_vtbl_agg_plan_plan_qual_granule_bounds[2])
#define sift_agg_ec_equates ((bool (*)(const EquivalenceClass *ec)) sift_vtbl_runtime_shm_agg_join_exports[1])
#define sift_agg_group_methods ((const CustomPathMethods * (*)(void)) sift_vtbl_agg_plan_plan_rewrites_plan_core[1])
#define sift_agg_input_holds ((bool (*)(const SiftAggInput *in, int att, SiftAggClass cls)) sift_vtbl_agg_plan_ile[49])
#define sift_agg_input_init_rel ((void (*)(SiftAggInput *in, Relation index)) sift_vtbl_agg_plan_plan_expr_lower_mod[6])
#define sift_agg_inset_of ((bool (*)(MemoryContext keep, const Node *clause, Index relid, ParamListInfo params, SiftAggInput *in, SiftAggInSet *out)) sift_vtbl_agg_plan_ile[11])
#define sift_agg_json_append_scankeys ((void (*)(List *jsonqual, Oid reloid, bool is_table, ScanKey keys, int *nkeys)) sift_vtbl_agg_plan_plan_qual_exports[12])
#define sift_agg_json_member ((bool (*)(const Expr *e, bool as_text, const Var **doc, const char **key)) sift_vtbl_agg_plan_plan_qual_exports[15])
#define sift_agg_null_range_of ((bool (*)(MemoryContext keep, const Node *clause, Index relid, ParamListInfo params, SiftAggInput *in, SiftAggRangeSet *out)) sift_vtbl_agg_plan_plan_qual_granule_bounds[3])
#define sift_agg_or_ranges_of ((bool (*)(MemoryContext keep, const Node *clause, Index relid, ParamListInfo params, SiftAggInput *in, SiftAggRangeSet *out)) sift_vtbl_agg_plan_plan_qual_granule_bounds[4])
#define sift_agg_plain_var ((const Var * (*)(const Node *n)) sift_vtbl_agg_plan_plan_bridge_ast_helpers[3])
#define sift_agg_proj_ctx_choose ((SiftAggProjChoice (*)(const SiftAggProjCtx *c, const SiftAggProjQuery *q)) sift_vtbl_f2_agg_proj[0])
#define sift_agg_proj_served_gens ((uint64 * (*)(const SiftAggProjCtx *c, const SiftAggProjSource *s, int *n)) sift_vtbl_f2_agg_proj[1])
#define sift_agg_qual_private_strategy ((int (*)(Oid opno, Oid opfamily)) sift_vtbl_agg_plan_plan_qual_exports[25])
#define sift_agg_rel_owned ((bool (*)(Oid relid, bool is_table)) sift_vtbl_agg_plan_ile[52])
#define sift_agg_resolve_tz ((pg_tz * (*)(const char *name)) sift_vtbl_agg_plan_plan_pb_exports_part3[12])
#define sift_agg_std_ec_ops ((bool (*)(const EquivalenceClass *ec)) sift_vtbl_runtime_shm_agg_join_exports[7])
#define sift_agg_sweep_begin ((SiftAggSweep * (*)(const SiftAggSpec *spec, const SiftAggScanSrc *src, Snapshot snap, SiftAggScanStats *stats, TupleDesc desc, const SiftAggSweepLead *lead)) sift_vtbl_agg_exec_sweep_exec[1])
#define sift_agg_sweep_done ((void (*)(SiftAggSweep *w, SiftAggGroup *g)) sift_vtbl_agg_exec_sweep_exec[2])
#define sift_agg_sweep_end ((void (*)(SiftAggSweep *w)) sift_vtbl_agg_exec_sweep_exec[3])
#define sift_agg_sweep_next ((SiftAggGroup * (*)(SiftAggSweep *w)) sift_vtbl_agg_exec_sweep_exec[4])
#define sift_agg_sweep_spills ((uint64 (*)(const SiftAggSweep *w)) sift_vtbl_agg_exec_sweep_exec[5])
#define sift_agg_time_bound_of ((bool (*)(const Node *clause, Index relid, ParamListInfo params, SiftTimeBound *out)) sift_vtbl_agg_plan_plan_qual_scan_bounds[1])
#define sift_bsort_begin_tuple ((SiftBlockSort * (*)(MemoryContext parent, TupleDesc desc, int nkeys, const AttrNumber *attnos, const Oid *sortops, const Oid *collations, const bool *nulls_first, uint64 budget, int64 bound, bool random_access)) sift_vtbl_agg_plan_plan_order_bsort_cursor[0])
#define sift_bsort_get_slot ((bool (*)(SiftBlockSort *s, bool forward, TupleTableSlot *slot)) sift_vtbl_agg_plan_plan_order_bsort_cursor[1])
#define sift_bsort_put_slot ((void (*)(SiftBlockSort *s, TupleTableSlot *slot)) sift_vtbl_agg_plan_plan_order_bsort_cursor[2])
#define sift_col_key_numeric ((Datum (*)(int scale, int64 key)) sift_vtbl_runtime_root_col[13])
#define sift_col_key_preds ((bool (*)(const ScanKeyData *keys, int nkeys, ColKeys *k, SiftColPred *preds)) sift_vtbl_col_am[28])
#define sift_col_meta_read ((SiftColMetaPageData (*)(Relation rel)) sift_vtbl_f2_storage_storage_root_rel[10])
#define sift_col_numeric_leaf_key ((bool (*)(int scale, Datum value, int64 *key)) sift_vtbl_runtime_root_col[19])
#define sift_col_or_consts ((const Var * (*)(const Node *q, Oid *opno, Datum **vals, int *nvals)) sift_vtbl_col_am[31])
#define sift_col_preds_keep ((int (*)(SiftColPred *preds, int n)) sift_vtbl_table_col_am[0])
#define sift_col_shape_test ((void (*)(const SiftColDef *def, Oid typid, int op, Datum operand, MemoryContext mcxt, SiftColWTest *t)) sift_vtbl_runtime_root_col[5])
#define sift_col_type_of_oid ((uint8 (*)(Oid typid)) sift_vtbl_runtime_root_col[22])
#define sift_col_values_datum ((Datum (*)(const SiftColDef *def, Oid typid, int16 typlen, bool typbyval, const SiftColValue *v, MemoryContext cx)) sift_vtbl_runtime_root_col[23])
#define sift_collation_ascii_lower ((bool (*)(Oid collid)) sift_vtbl_runtime_crt_host[33])
#define sift_default_btree_opclass ((Oid (*)(Oid type)) sift_vtbl_runtime_crt_host[34])
#define sift_default_btree_opfamily ((Oid (*)(Oid type)) sift_vtbl_runtime_crt_host[35])
#define sift_derived_base_of ((SiftDerivedBase (*)(Relation heap, Relation index, Relation rel, SiftF2Store *store)) sift_vtbl_f2_scope_preagg_pdl_pg_derived_bind[7])
#define sift_derived_identity ((SiftDerivedLinkHeader (*)(const SiftDerivedBase *base, Relation index)) sift_vtbl_f2_scope_preagg_pdl_pg_derived_bind[1])
#define sift_derived_note_unusable ((void (*)(Relation index, const SiftDerivedBase *base, const SiftDerivedLinkHeader *header, const char *arm)) sift_vtbl_f2_scope_preagg_derived_maint_api[1])
#define sift_derived_quarantine_guard ((bool (*)(Relation index, SiftSubxactFn fn, void *arg, MemoryContext run_cx, const char *what)) sift_vtbl_f2_scope_preagg[7])
#define sift_derived_scalar_datum ((Datum (*)(const SiftF2Store *store, Form_pg_attribute att, int leaf, SiftCell cell, MemoryContext cx)) sift_vtbl_f2_scope_preagg_pdl_pg_derived_ops_mod[3])
#define sift_f2_agg_card_view ((const SiftCardStatsView * (*)(Oid relid, bool is_table)) sift_vtbl_f2_agg_stats_card_mstats_card[0])
#define sift_f2_entry_meets_time ((bool (*)(const SiftPartitionEntry *e, const SiftF2TimeWin *w)) sift_vtbl_f2_storage_storage_part_prune_time_bounds[0])
#define sift_f2_first_reaching ((int (*)(const struct SiftPlanSnapshot *plan, const uint8 *lo)) sift_vtbl_f2_storage_storage_build_scan_mod[2])
#define sift_f2_key_plan ((void (*)(const SiftF2Rel *f, const SiftColDef *cols, const SiftColPred *preds, int npreds, SiftF2KeySet *keys, SiftKeyPlan *plan)) sift_vtbl_f2_storage_storage_part_marks_mod[5])
#define sift_f2_key_set ((bool (*)(Relation rel, const SiftF2Rel *f, const SiftColPred *preds, int npreds, SiftF2KeySet *ks)) sift_vtbl_f2_storage_storage_part_prune_mod[0])
#define sift_f2_key_set_union ((void (*)(const SiftF2Rel *f, const SiftScanSpans *ranges, SiftF2KeySet *keys, MemoryContext cx)) sift_vtbl_f2_storage_storage_part_prune_mod[1])
#define sift_f2_kll_columns ((void (*)(Relation index, const struct SiftColRel *r, const char *sketches, SiftF2KllCols *out)) sift_vtbl_col_f2_kll[0])
#define sift_f2_kll_validate ((void (*)(const char *value)) sift_vtbl_col_f2_kll[1])
#define sift_f2_l0_bounds_wanted ((bool (*)(const SiftPartTailView *tv, const SiftF2KeySet *keys, const SiftF2TimeWin *win, uint32 key_sig)) sift_vtbl_f2_storage_storage_part_prune_time_bounds[3])
#define sift_f2_last_overlapping ((int (*)(const struct SiftPlanSnapshot *plan, int from, const uint8 *hi)) sift_vtbl_f2_storage_storage_build_scan_mod[3])
#define sift_f2_maint_note_parts ((void (*)(Relation rel, const struct SiftPartitionEntry *entries, int n, bool after_fold)) sift_vtbl_f2_storage_storage_compact_exec_core[5])
#define sift_f2_part_meets_time ((bool (*)(const SiftPartDesc *d, const SiftF2TimeWin *w)) sift_vtbl_f2_storage_storage_part_prune_time_bounds[4])
#define sift_f2_part_overlaps ((bool (*)(const SiftPartDesc *d, const SiftF2KeySet *ks)) sift_vtbl_f2_storage_storage_part_prune_mod[2])
#define sift_f2_part_wanted ((bool (*)(F2Scan *s, const SiftPartTailView *tv, const SiftPartDesc *d)) sift_vtbl_f2_storage_storage_build_scan_mod[5])
#define sift_f2_returned_tuple ((HeapTuple (*)(IndexScanDesc scan, F2Scan *s)) sift_vtbl_f2_agg_proj[4])
#define sift_f2_scan_collect ((void (*)(IndexScanDesc scan, F2Scan *s)) sift_vtbl_f2_storage_storage_build_scan[4])
#define sift_f2_scan_count ((void (*)(IndexScanDesc scan)) sift_vtbl_f2_storage_storage_build_scan_mod[6])
#define sift_f2_scan_plan_get ((const struct SiftPlanSnapshot * (*)(Relation rel, const F2Scan *s)) sift_vtbl_f2_storage_storage_build_scan_mod[7])
#define sift_f2_select_entry ((bool (*)(const SiftPartitionEntry *e, const SiftPartTailView *tv, const SiftF2KeySet *keys, const SiftF2TimeWin *time, SiftF2TimeWin *win)) sift_vtbl_f2_storage_storage_build_scan_mod[8])
#define sift_f2_spec_key_sig ((uint32 (*)(const SiftPartSpec *spec)) sift_vtbl_f2_storage_storage_root[7])
#define sift_f2_time_window ((bool (*)(const SiftF2Rel *f, const SiftColPred *preds, int npreds, SiftF2TimeWin *w)) sift_vtbl_f2_storage_storage_part_prune_time_bounds[6])
#define sift_f2_view_numeric_exception ((Datum (*)(const ColView *cv, int r)) sift_vtbl_f2_storage_storage_root[32])
#define sift_has_agg_spec ((bool (*)(const CustomScan *cs)) sift_vtbl_agg_plan_plan_pb[3])
#define sift_horizon_read_guard ((bool (*)(Relation index)) sift_vtbl_runtime_crt_host[46])
#define sift_horizon_read_unguard ((void (*)(Relation index, bool guarded)) sift_vtbl_runtime_crt[21])
#define sift_in_set_add_numeric ((void (*)(SiftInSet *set, Datum num, int scale)) sift_vtbl_agg_exec_vexpr_dkey[1])
#define sift_index_quarantined ((bool (*)(Relation index)) sift_vtbl_agg_plan_plan_maint_entry[1])
#define sift_is_agg_family_scan ((bool (*)(const CustomScan *cs)) sift_vtbl_agg_plan_plan_pb[4])
#define sift_is_agg_scan ((bool (*)(const CustomScan *cs)) sift_vtbl_agg_plan_plan_pb[6])
#define sift_is_agg_scan_excl_join_filter ((bool (*)(const CustomScan *cs)) sift_vtbl_agg_plan_plan_pb[7])
#define sift_is_scope_scan ((bool (*)(const CustomScan *cs)) sift_vtbl_agg_plan_plan_pb[8])
#define sift_jrnl_covers_rows ((bool (*)(Relation heap, Relation index)) sift_vtbl_col_am[43])
#define sift_jrnl_take ((SiftConnWhy (*)(Relation heap, Relation index, Snapshot snap, SiftConnStamp *stamp)) sift_vtbl_col_am[45])
#define sift_jrnl_unchanged ((bool (*)(Relation heap, Relation index, const SiftConnStamp *stamp, Snapshot snap)) sift_vtbl_col_am[46])
#define sift_mem_raw_bytes ((Size (*)(SiftBudgetClass cls)) sift_vtbl_runtime_crt[28])
#define sift_meta_peek_format ((SiftMetaPeek (*)(Relation rel)) sift_vtbl_runtime_crt_host[8])
#define sift_pacer_record_foreground ((void (*)(int64 usecs)) sift_vtbl_runtime_maint[22])
#define sift_progress_pass ((void (*)(SiftPhaseId phase)) sift_vtbl_runtime_crt[49])
#define sift_progress_value ((void (*)(SiftResourceId id, uint64 value)) sift_vtbl_runtime_crt[51])
#define sift_proj_columns_of_store ((SiftProjColumns (*)(Relation rel, const struct SiftF2Store *store)) sift_vtbl_f2_scope_preagg[18])
#define sift_proj_part_spec ((void (*)(const struct SiftF2Store *store, const SiftProjSpec *s, const SiftProjColumns *cols, SiftProjPartSpec *out)) sift_vtbl_f2_scope_preagg[19])
#define sift_quarantine_net ((void (*)(Relation index, uint32 meta_flags)) sift_vtbl_agg_plan_plan_quarantine_pg_ops[1])
#define sift_quarantine_planned ((void (*)(Relation index)) sift_vtbl_agg_plan_plan_quarantine_orch[2])
#define sift_scope_parse ((SiftScopeSpecs * (*)(const char *text, const char **err)) sift_vtbl_agg_plan_plan_pb_exports_mod[25])
#define sift_stats_index_advice ((void (*)(Oid rel, const char *slug, int64 units, const char *ddl)) sift_vtbl_agg_exec_group_cube_approx[2])
#define sift_store_deconstruct_array ((void (*)(ArrayType *arr, Oid elemtype, Datum **el, bool **nl, int *n)) sift_vtbl_runtime_crt_host[98])
#define sift_store_granule_answered ((bool (*)(SiftStorePart *p, uint32 g)) sift_vtbl_f2_storage_storage_store_scan[8])
#define sift_store_ops_at ((const SiftStoreOps * (*)(int i)) sift_vtbl_runtime_csys[11])
#define sift_store_ops_count ((int (*)(void)) sift_vtbl_runtime_csys[12])
#define sift_vexpr_filter ((uint16 (*)(SiftVexprCtx *ctx, const SiftVexprProg *prog, const SiftVexprIn *in, uint64 *active, uint16 n)) sift_vtbl_agg_exec_vexpr_dkey[5])
#define zone_is_utc ((bool (*)(const pg_tz *tz)) sift_vtbl_runtime_root_zoneoff[1])
#define zone_open ((ZoneOff * (*)(MemoryContext cxt, const pg_tz *tz)) sift_vtbl_runtime_root_zoneoff[2])
#endif
