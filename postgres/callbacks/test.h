#ifndef SIFT_CALLBACKS_TEST_H
#define SIFT_CALLBACKS_TEST_H
#include "datatype/timestamp.h"
extern void (*const sift_vtbl_agg_exec_par_exec[])(void);
extern void (*const sift_vtbl_agg_exec_par_radix[])(void);
extern void (*const sift_vtbl_agg_exec_topn_tourn[])(void);
extern void (*const sift_vtbl_agg_exec_vexpr_dkey[])(void);
extern void (*const sift_vtbl_agg_plan_ile[])(void);
extern void (*const sift_vtbl_agg_plan_plan_expr_lower_mod[])(void);
extern void (*const sift_vtbl_agg_plan_plan_node_explain_stats[])(void);
extern void (*const sift_vtbl_agg_plan_plan_pb[])(void);
extern void (*const sift_vtbl_agg_plan_plan_pb_exports_mod[])(void);
extern void (*const sift_vtbl_col_am[])(void);
extern void (*const sift_vtbl_core_sys_runtime_spool[])(void);
extern void (*const sift_vtbl_f1_conn[])(void);
extern void (*const sift_vtbl_f1_lane[])(void);
extern void (*const sift_vtbl_f1_leaf[])(void);
extern void (*const sift_vtbl_f1_maint[])(void);
extern void (*const sift_vtbl_f1_scope_floor_sample[])(void);
extern void (*const sift_vtbl_f1_store[])(void);
extern void (*const sift_vtbl_f1_tomb[])(void);
extern void (*const sift_vtbl_f2_agg_leaf[])(void);
extern void (*const sift_vtbl_f2_agg_stats_card_mstats_card[])(void);
extern void (*const sift_vtbl_f2_scope_preagg_derived_ledger_api_mod[])(void);
extern void (*const sift_vtbl_f2_scope_preagg_derived_maint_api[])(void);
extern void (*const sift_vtbl_f2_storage_manifest[])(void);
extern void (*const sift_vtbl_f2_storage_storage_build_core_stream_api[])(void);
extern void (*const sift_vtbl_f2_storage_storage_build_scan_mod[])(void);
extern void (*const sift_vtbl_f2_storage_storage_l0_del_ops_pend_stamp[])(void);
extern void (*const sift_vtbl_f2_storage_storage_l0_ops[])(void);
extern void (*const sift_vtbl_f2_storage_storage_part_prune_time_bounds[])(void);
extern void (*const sift_vtbl_f2_storage_storage_root[])(void);
extern void (*const sift_vtbl_f2_storage_storage_root_cache_mod[])(void);
extern void (*const sift_vtbl_f2_storage_storage_root_check_heap[])(void);
extern void (*const sift_vtbl_f2_storage_storage_root_rel[])(void);
extern void (*const sift_vtbl_f2_storage_storage_root_scan[])(void);
extern void (*const sift_vtbl_f2_storage_storage_root_stor_pg_gbuf_pg[])(void);
extern void (*const sift_vtbl_f2_storage_storage_root_tail_mod[])(void);
extern void (*const sift_vtbl_f2_storage_storage_test_sql[])(void);
extern void (*const sift_vtbl_runtime_crt[])(void);
extern void (*const sift_vtbl_runtime_crt_host[])(void);
extern void (*const sift_vtbl_runtime_csys[])(void);
extern void (*const sift_vtbl_runtime_maint[])(void);
extern void (*const sift_vtbl_runtime_root_col[])(void);
extern void (*const sift_vtbl_runtime_root_zoneoff[])(void);
extern void (*const sift_vtbl_runtime_runtime[])(void);
extern void (*const sift_vtbl_runtime_shm_agg_join_exports[])(void);
extern void (*const sift_vtbl_runtime_shm_maint_db[])(void);
extern void (*const sift_vtbl_sift_ffi_selftest[])(void);
extern void (*const sift_vtbl_table_am[])(void);
extern void (*const sift_vtbl_table_f2[])(void);
#define agg_index_col ((int (*)(const IndexOptInfo *ii, AttrNumber attno)) sift_vtbl_agg_plan_ile[27])
#define agg_index_complete ((bool (*)(const IndexOptInfo *ii)) sift_vtbl_agg_plan_ile[28])
#define agg_node_has_extern_param ((bool (*)(const Node *node)) sift_vtbl_agg_plan_ile[31])
#define agg_query_has_rls ((bool (*)(PlannerInfo *root)) sift_vtbl_agg_plan_ile[20])
#define f2t_arg_bound ((const uint8 * (*)(FunctionCallInfo fcinfo, int n, uint8 *buf)) sift_vtbl_f2_storage_storage_test_sql[0])
#define f2t_open_col_index ((Relation (*)(FunctionCallInfo fcinfo, int lockmode)) sift_vtbl_f2_storage_storage_test_sql[1])
#define f2t_open_index ((Relation (*)(FunctionCallInfo fcinfo, int lockmode)) sift_vtbl_f2_storage_storage_test_sql[2])
#define sift_agg_card_query ((void (*)(const List *clauses, Index relid, const IndexOptInfo *ix, SiftAggCardQuery *out)) sift_vtbl_agg_plan_plan_pb_exports_mod[12])
#define sift_agg_card_rel ((bool (*)(PlannerInfo *root, RelOptInfo *rel, const IndexOptInfo *ix, const SiftCardStatsView *view)) sift_vtbl_agg_plan_plan_pb_exports_mod[13])
#define sift_agg_choose_workers ((int (*)(const SiftCostInputs *in, double selectivity, bool is_preagg, bool is_streaming, double fixed_cost, int max_workers, Cost *startup_out, Cost *total_out)) sift_vtbl_agg_plan_plan_pb[0])
#define sift_agg_explain ((void (*)(ExplainState *es, const SiftAggExplainStats *st, const char *simd, int workers_launched, int workers_planned)) sift_vtbl_agg_plan_plan_node_explain_stats[0])
#define sift_agg_input_bind ((void (*)(SiftAggInput *in, EState *estate)) sift_vtbl_agg_plan_plan_expr_lower_mod[4])
#define sift_agg_input_init_rel ((void (*)(SiftAggInput *in, Relation index)) sift_vtbl_agg_plan_plan_expr_lower_mod[6])
#define sift_agg_input_init_table ((void (*)(SiftAggInput *in, Relation tbl)) sift_vtbl_agg_plan_plan_expr_lower_mod[7])
#define sift_agg_join_test_try_fact_calls ((int64 (*)(bool reset)) sift_vtbl_runtime_shm_agg_join_exports[4])
#define sift_agg_par_share ((uint64 (*)(const SiftAggParDsmHdr *hdr)) sift_vtbl_agg_exec_par_exec[0])
#define sift_agg_sip_rel_paths ((void (*)(PlannerInfo *root, RelOptInfo *rel, Index rti, RangeTblEntry *rte)) sift_vtbl_agg_plan_ile[41])
#define sift_agg_vexpr_filter ((uint16 (*)(SiftVexprCtx *ctx, const SiftAggVexpr *quals, const SiftAggBatch *b, uint64 *out)) sift_vtbl_agg_plan_plan_expr_lower_mod[9])
#define sift_agg_vexpr_quals ((bool (*)(MemoryContext cxt, const List *clauses, Index relid, ParamListInfo params, SiftAggInput *in, SiftAggVexpr *out)) sift_vtbl_agg_plan_plan_expr_lower_mod[10])
#define sift_cache_discard_all ((void (*)(void)) sift_vtbl_runtime_crt_host[0])
#define sift_cat_delete ((void (*)(Relation catalog, ItemPointer tid)) sift_vtbl_runtime_crt[0])
#define sift_cat_insert ((void (*)(Relation catalog, HeapTuple tup)) sift_vtbl_runtime_crt[1])
#define sift_cat_update ((void (*)(Relation catalog, HeapTuple tup)) sift_vtbl_runtime_crt[2])
#define sift_check_relation ((void (*)(SiftCheck *ck, Oid relid, bool heapallindexed)) sift_vtbl_runtime_crt_host[21])
#define sift_col_dv_record_keys ((uint32 (*)(DvSettle *st, const SiftTomb *slots, uint32 n, SiftKey **keys)) sift_vtbl_f1_maint[0])
#define sift_col_dv_settle_begin ((DvSettle * (*)(Relation index)) sift_vtbl_f1_maint[1])
#define sift_col_dv_settle_end ((void (*)(DvSettle *st)) sift_vtbl_f1_maint[2])
#define sift_col_format_major ((uint16 (*)(Relation index)) sift_vtbl_col_am[21])
#define sift_col_index_defs ((const SiftColIndexMeta * (*)(Relation index)) sift_vtbl_col_am[23])
#define sift_col_interval_lanes ((void (*)(const Interval *iv, int64 *hi, int64 *lo, int64 *md)) sift_vtbl_runtime_root_col[11])
#define sift_col_is_index ((bool (*)(Relation index)) sift_vtbl_col_am[26])
#define sift_col_key_range ((bool (*)(Relation index, const SiftColPred *preds, int npreds, SiftKeyRange *out)) sift_vtbl_f1_store[21])
#define sift_col_lanes_interval ((Interval * (*)(int64 hi, int64 lo, int64 md)) sift_vtbl_runtime_root_col[14])
#define sift_col_meta_init ((void (*)(Relation rel, SiftAmKind am, uint64 compat_flags, uint32 schema_hash, uint32 state_flags)) sift_vtbl_f2_storage_storage_root_rel[3])
#define sift_col_meta_read ((SiftColMetaPageData (*)(Relation rel)) sift_vtbl_f2_storage_storage_root_rel[10])
#define sift_col_meta_read_inline ((SiftColMetaPageData (*)(Relation rel, SiftPartitionEntry **inline_entries, int *n)) sift_vtbl_f2_storage_storage_root_rel[11])
#define sift_col_meta_set_probed ((void (*)(Relation rel, uint32 witness, TransactionId xid)) sift_vtbl_f2_storage_storage_root_rel[8])
#define sift_col_meta_upgrade_minor ((void (*)(Relation rel, uint16 target_minor, uint64 add_compat_flags)) sift_vtbl_f2_storage_storage_root_rel[1])
#define sift_col_numeric_image ((uint8 * (*)(Datum value, uint32 *len, int32 *dscale)) sift_vtbl_runtime_root_col[18])
#define sift_col_numeric_wide_key ((int (*)(int scale, Datum value, SiftColRound round, int64 *hi, int64 *lo)) sift_vtbl_runtime_root_col[21])
#define sift_col_w128_numeric ((Datum (*)(sift_w128 v, int scale)) sift_vtbl_runtime_root_col[24])
#define sift_colk_rows_within ((bool (*)(SiftColSegment *seg, const SiftBound *lo, const SiftBound *hi)) sift_vtbl_f1_store[12])
#define sift_colk_segment_bound ((bool (*)(SiftColSegment *seg, bool last, SiftBound *out)) sift_vtbl_f1_store[13])
#define sift_conn_connect ((void (*)(Relation child_index, Relation parent_heap, Relation parent_index)) sift_vtbl_f1_conn[2])
#define sift_create_trigger ((ObjectAddress (*)(CreateTrigStmt *stmt, Oid relid, Oid funcoid)) sift_vtbl_runtime_crt[7])
#define sift_cseg_unit_room ((void (*)(SiftColSegment *seg, SegPriv *pv, uint32 len)) sift_vtbl_f1_leaf[22])
#define sift_depend ((void (*)(const ObjectAddress *dependent, const ObjectAddress *referenced, DependencyType type)) sift_vtbl_runtime_crt[8])
#define sift_derived_get ((SiftDerivedRecord * (*)(const SiftDerivedLedger *ledger, int i, SiftDerivedRecord *r)) sift_vtbl_f2_scope_preagg_derived_ledger_api_mod[0])
#define sift_derived_step ((SiftMaintStep (*)(Oid indexoid)) sift_vtbl_f2_scope_preagg_derived_maint_api[4])
#define sift_dir_free ((void (*)(SiftDirSnapshot *snap)) sift_vtbl_f1_store[0])
#define sift_dir_parts_read ((int (*)(Relation index, const SiftDirSnapshot *snap, SiftSegEntry **segs, SiftDirPart **parts)) sift_vtbl_f1_store[16])
#define sift_dirchain_parts ((int (*)(const SiftDirChain *chain, SiftDirPart **parts)) sift_vtbl_f1_store[39])
#define sift_dirchain_read ((int (*)(Relation index, BlockNumber root, uint64 version, int room, SiftSegEntry **segs, SiftDirChain *chain)) sift_vtbl_f1_store[40])
#define sift_drop_object ((void (*)(const ObjectAddress *object)) sift_vtbl_runtime_crt[10])
#define sift_dsm_attach ((void * (*)(const char *name, Size size, SiftDsmInit init, bool *failed, const char *what, const char *guc, bool test_fail)) sift_vtbl_runtime_csys[0])
#define sift_dsm_entry ((bool (*)(int i, bool others_only, const char **name, const char **build, uint64 *size, dsm_handle *handle, uint32 *users)) sift_vtbl_runtime_csys[1])
#define sift_dsm_join ((void * (*)(const char *name, Size size, SiftDsmInit init)) sift_vtbl_runtime_csys[3])
#define sift_errctx_push_diagnostic ((void (*)(SiftErrCtx *ctx, Oid relid)) sift_vtbl_runtime_crt[17])
#define sift_explain_resource ((void (*)(struct ExplainState *es, SiftResourceId id)) sift_vtbl_runtime_crt_host[39])
#define sift_extension_lock ((void (*)(Relation rel)) sift_vtbl_runtime_crt_host[25])
#define sift_extension_prepare ((void (*)(Relation rel)) sift_vtbl_runtime_crt_host[26])
#define sift_extension_release ((void (*)(Relation rel)) sift_vtbl_runtime_crt[19])
#define sift_extension_unlock ((void (*)(Relation rel)) sift_vtbl_runtime_crt[20])
#define sift_f1_idx_layout ((SiftSrcLayout * (*)(Relation index)) sift_vtbl_f1_leaf[10])
#define sift_f1_idx_scope_stats ((bool (*)(Relation index, SiftSrcStats *st)) sift_vtbl_f1_leaf[3])
#define sift_f1_idx_stats ((void (*)(Relation index, SiftSrcStats *st)) sift_vtbl_f1_leaf[11])
#define sift_f2_agg_card_view ((const SiftCardStatsView * (*)(Oid relid, bool is_table)) sift_vtbl_f2_agg_stats_card_mstats_card[0])
#define sift_f2_check_keys ((char * (*)(Relation index)) sift_vtbl_f2_storage_storage_root_check_heap[1])
#define sift_f2_gbuf_hold ((SiftF2GranuleBuf * (*)(SiftF2GranuleBuf *gb)) sift_vtbl_f2_storage_storage_root_stor_pg_gbuf_pg[0])
#define sift_f2_hot_cut ((int64 (*)(const SiftF2Rel *f)) sift_vtbl_f2_storage_storage_part_prune_time_bounds[2])
#define sift_f2_pull_begin ((SiftF2Pull * (*)(Relation rel, Snapshot snap, const SiftF2PullSpec *spec)) sift_vtbl_f2_agg_leaf[0])
#define sift_f2_pull_end ((void (*)(SiftF2Pull *p)) sift_vtbl_f2_agg_leaf[1])
#define sift_f2_pull_next ((const SiftF2ExtBatch * (*)(SiftF2Pull *p)) sift_vtbl_f2_agg_leaf[2])
#define sift_f2_rel ((SiftF2Rel * (*)(Relation index)) sift_vtbl_f2_storage_storage_root_rel[20])
#define sift_f2_scan_plan_get ((const struct SiftPlanSnapshot * (*)(Relation rel, const F2Scan *s)) sift_vtbl_f2_storage_storage_build_scan_mod[7])
#define sift_f2_step_budget ((uint64 (*)(void)) sift_vtbl_runtime_maint[14])
#define sift_f2_tail_relocate ((void (*)(Relation rel, const struct SiftF2Store *store, FullTransactionId horizon, int64 hot_cut)) sift_vtbl_f2_storage_storage_root_tail_mod[0])
#define sift_fsm_ctx_horizon ((void (*)(FsmCtx *c)) sift_vtbl_f2_storage_manifest[32])
#define sift_fsm_meta_pool_drain ((void (*)(Relation rel)) sift_vtbl_f2_storage_manifest[35])
#define sift_fsm_reclaim ((uint64 (*)(Relation rel)) sift_vtbl_f2_storage_manifest[36])
#define sift_fsm_reclaim_batch ((void (*)(FsmCtx *c)) sift_vtbl_f2_storage_manifest[33])
#define sift_fsm_release_unpublished ((void (*)(Relation rel, SiftExtent *ext, int *n)) sift_vtbl_f2_storage_manifest[37])
#define sift_fsm_sweep_orphans ((uint64 (*)(Relation rel)) sift_vtbl_f2_storage_manifest[42])
#define sift_horizon ((FullTransactionId (*)(Relation index)) sift_vtbl_runtime_crt_host[45])
#define sift_inspect_expect ((void (*)(Oid relid, const char *want, const char *use)) sift_vtbl_runtime_crt_host[84])
#define sift_l0_slab_flush ((bool (*)(Relation rel, uint64 part_id, const uint8 *key_lo, const SiftPartSpec *spec)) sift_vtbl_f2_storage_storage_l0_ops[1])
#define sift_lane_blocks ((BlockNumber * (*)(Relation index, const SiftSegEntry *entry, int *n)) sift_vtbl_f1_tomb[0])
#define sift_lane_read_header ((void (*)(Relation index, const SiftSegEntry *e, SiftWbufHeaderData *hdr)) sift_vtbl_f1_lane[5])
#define sift_lane_read_locked ((Buffer (*)(Relation index, BlockNumber blk, int mode)) sift_vtbl_f1_lane[6])
#define sift_maint_active_workers ((int (*)(void)) sift_vtbl_runtime_maint[26])
#define sift_maint_begin ((void (*)(SiftMaintShmem *m)) sift_vtbl_runtime_maint[40])
#define sift_maint_db_mark_rescan ((void (*)(SiftMaintShmem *m, Oid db)) sift_vtbl_runtime_shm_maint_db[0])
#define sift_maint_end ((void (*)(SiftMaintShmem *m)) sift_vtbl_runtime_maint[41])
#define sift_maint_heat_note ((void (*)(SiftMaintShmem *m, Oid rel)) sift_vtbl_runtime_maint[42])
#define sift_maint_lock ((bool (*)(Relation index, bool wait)) sift_vtbl_runtime_maint[0])
#define sift_maint_relation_step ((SiftMaintStep (*)(Relation rel, const SiftMaintClaim *claim)) sift_vtbl_runtime_maint[47])
#define sift_maint_schedule_f1_retry ((void (*)(Relation index, TimestampTz not_before)) sift_vtbl_runtime_maint[7])
#define sift_maint_step_begin ((bool (*)(void)) sift_vtbl_runtime_maint[34])
#define sift_maint_step_bytes ((uint64 (*)(void)) sift_vtbl_runtime_maint[35])
#define sift_maint_step_can_write_est ((bool (*)(uint64 budget, uint64 bytes, bool indivisible)) sift_vtbl_runtime_maint[36])
#define sift_maint_step_end ((void (*)(void)) sift_vtbl_runtime_maint[38])
#define sift_maint_step_spent ((bool (*)(uint64 budget)) sift_vtbl_runtime_maint[39])
#define sift_maint_table ((SiftMaintShmem * (*)(void)) sift_vtbl_runtime_maint[30])
#define sift_maint_unlock ((void (*)(Relation index)) sift_vtbl_runtime_maint[2])
#define sift_maint_wake_here ((void (*)(void)) sift_vtbl_runtime_maint[31])
#define sift_maint_worker_exit ((void (*)(SiftMaintShmem *m, int worker, int pid)) sift_vtbl_runtime_maint[46])
#define sift_manifest_batch_begin ((SiftManifestBatch * (*)(Relation rel, const SiftPartitionEntry *before, uint64 version, uint32 key_sig)) sift_vtbl_f2_storage_manifest[51])
#define sift_manifest_batch_end ((void (*)(SiftManifestBatch *batch)) sift_vtbl_f2_storage_manifest[52])
#define sift_manifest_batch_expect ((void (*)(SiftManifestBatch *batch, const SiftPartDesc *input, uint32 dv_len)) sift_vtbl_f2_storage_manifest[0])
#define sift_manifest_batch_publish ((bool (*)(SiftManifestBatch *batch, volatile bool *committed)) sift_vtbl_f2_storage_manifest[53])
#define sift_manifest_batch_put ((void (*)(SiftManifestBatch *batch, const SiftPartDesc *part)) sift_vtbl_f2_storage_manifest[54])
#define sift_manifest_batch_retire ((void (*)(SiftManifestBatch *batch, const SiftExtent *ext, int n)) sift_vtbl_f2_storage_manifest[1])
#define sift_manifest_check ((uint64 (*)(Relation rel)) sift_vtbl_f2_storage_manifest[43])
#define sift_manifest_find_entry_ver ((bool (*)(Relation rel, uint64 part_id, const uint8 *key_lo, SiftPartitionEntry *out, uint64 *ver_out)) sift_vtbl_f2_storage_manifest[57])
#define sift_manifest_find_key ((void (*)(Relation rel, const uint8 *key, SiftPartitionEntry *out)) sift_vtbl_f2_storage_manifest[58])
#define sift_manifest_lock_pair ((void (*)(Relation rel, uint64 a, uint64 b, bool acquire)) sift_vtbl_f2_storage_manifest[59])
#define sift_manifest_merge ((void (*)(Relation rel, uint64 keep_id, const uint8 *keep_lo, uint64 drop_id, const uint8 *drop_lo)) sift_vtbl_f2_storage_manifest[49])
#define sift_manifest_read_col_delta ((SiftColDeltaAnchor (*)(Relation rel, const SiftPartitionEntry *entry)) sift_vtbl_f2_storage_manifest[44])
#define sift_manifest_read_scopes ((SiftManifestScopeRef * (*)(Relation rel, const struct SiftColMetaPageData *meta, int *nscopes)) sift_vtbl_f2_storage_manifest[45])
#define sift_manifest_rehome_owners ((bool (*)(Relation rel, BlockNumber cut, uint64 *cursor, int *moved)) sift_vtbl_f2_storage_manifest[55])
#define sift_manifest_split ((uint64 (*)(Relation rel, uint64 part_id, const uint8 *key_lo, const uint8 *split_key)) sift_vtbl_f2_storage_manifest[50])
#define sift_mem_alloc ((void * (*)(SiftMemTracker *t, MemoryContext cx, Size bytes)) sift_vtbl_runtime_crt_host[27])
#define sift_mem_init ((void (*)(SiftMemTracker *t, const char *name, MemoryContext parent_cx, bool create_child, SiftBudgetClass cls, int nparticipants, int noperators)) sift_vtbl_runtime_crt_host[30])
#define sift_mem_would_exceed ((bool (*)(SiftMemTracker *t, Size extra)) sift_vtbl_runtime_crt[30])
#define sift_meta_is_f2 ((bool (*)(Relation rel)) sift_vtbl_runtime_crt_host[7])
#define sift_meta_peek_format ((SiftMetaPeek (*)(Relation rel)) sift_vtbl_runtime_crt_host[8])
#define sift_meta_resolve_major ((uint16 (*)(Relation rel)) sift_vtbl_runtime_crt_host[9])
#define sift_mf_recheck_version ((uint64 (*)(const SiftStructRead *read)) sift_vtbl_f2_storage_manifest[66])
#define sift_open_target ((Relation (*)(Oid relid, LOCKMODE lock, AclMode any_of)) sift_vtbl_runtime_crt_host[90])
#define sift_pacer_should_yield ((bool (*)(SiftPacerTier tier, Oid db, TimestampTz now)) sift_vtbl_runtime_maint[23])
#define sift_pacer_snapshot ((void (*)(SiftPacerSnapshot *out)) sift_vtbl_runtime_maint[24])
#define sift_pacer_wal_rate_kbps ((int (*)(void)) sift_vtbl_runtime_maint[25])
#define sift_par_barrier_arrive ((bool (*)(SiftParMember *m, uint32 wait_event)) sift_vtbl_runtime_crt_host[104])
#define sift_par_barrier_init ((void (*)(SiftParBarrier *b)) sift_vtbl_runtime_crt_host[105])
#define sift_par_barrier_join ((void (*)(SiftParMember *m, SiftParBarrier *b, ParallelContext *pcxt)) sift_vtbl_runtime_crt[38])
#define sift_par_coord_init ((SiftParCoord * (*)(void *raw, dsm_segment *seg, uint32 max_chunks, int n_workers, uint32 total_granules, uint32 local_cap)) sift_vtbl_agg_exec_par_radix[0])
#define sift_par_leader_queues ((shm_mq_handle ** (*)(SiftParCoord *c, dsm_segment *seg, ParallelContext *pcxt)) sift_vtbl_agg_exec_par_radix[3])
#define sift_par_worker_attach ((shm_mq_handle * (*)(SiftParCoord *c, dsm_segment *seg)) sift_vtbl_agg_exec_par_radix[4])
#define sift_part_lock_conditional ((bool (*)(const RelFileLocator *locator, uint32 part_id, LWLockMode mode)) sift_vtbl_runtime_crt_host[52])
#define sift_part_lock_pair ((void (*)(const RelFileLocator *locator, uint32 part_a, uint32 part_b)) sift_vtbl_runtime_crt_host[53])
#define sift_part_lock_stripe ((uint32 (*)(const RelFileLocator *locator, uint32 part_id)) sift_vtbl_runtime_crt[42])
#define sift_part_stream_abort ((void (*)(SiftPartStreamWriter *w)) sift_vtbl_f2_storage_storage_build_core_stream_api[1])
#define sift_part_tail_read ((void (*)(Relation rel, const struct SiftPartitionEntry *entry, SiftPartTailView *out)) sift_vtbl_f2_storage_manifest[67])
#define sift_part_tail_read_ver ((bool (*)(Relation rel, const struct SiftPartitionEntry *entry, uint64 snap_manifest_ver, SiftPartTailView *out)) sift_vtbl_f2_storage_manifest[68])
#define sift_part_try_seal ((bool (*)(Relation rel, uint32 part_id, SiftPartDesc *d, SiftXidHorizonCache *hc)) sift_vtbl_f2_storage_storage_root[28])
#define sift_part_unlock ((void (*)(const RelFileLocator *locator, uint32 part_id)) sift_vtbl_runtime_crt_host[55])
#define sift_part_unlock_pair ((void (*)(const RelFileLocator *locator, uint32 part_a, uint32 part_b)) sift_vtbl_runtime_crt_host[56])
#define sift_pend_del_read ((SiftPendDelRec * (*)(Relation rel, uint64 part_id, BlockNumber head, int *n, BlockNumber **pages, int *npages)) sift_vtbl_f2_storage_storage_l0_del_ops_pend_stamp[2])
#define sift_pin_slot_filter_a ((bool (*)(const SiftPinSlot *sl, SiftArena *a, SiftErr *err, struct SiftStrMemo *memo, uint64 *active, uint32 *nactive)) sift_vtbl_f2_storage_storage_root_scan[6])
#define sift_pin_win_end ((void (*)(SiftPinWin *w)) sift_vtbl_f2_storage_storage_root_scan[8])
#define sift_plan_cache_evict_all ((void (*)(void)) sift_vtbl_f2_storage_storage_root_cache_mod[1])
#define sift_plan_cache_get ((const SiftPlanSnapshot * (*)(Relation rel, MemoryContext mcxt)) sift_vtbl_f2_storage_storage_root_cache_mod[3])
#define sift_plan_has_l0 ((bool (*)(Relation rel, const SiftPlanSnapshot **plan, MemoryContext mcxt)) sift_vtbl_f2_storage_manifest[71])
#define sift_progress_begin ((bool (*)(Relation index, SiftJob job)) sift_vtbl_runtime_crt[44])
#define sift_progress_end ((void (*)(bool began)) sift_vtbl_runtime_crt[47])
#define sift_progress_phase ((void (*)(Relation index, const char *phase)) sift_vtbl_runtime_crt[50])
#define sift_resource_identity ((const SiftPhase * (*)(SiftResourceId id, Datum *schema, Datum *identity)) sift_vtbl_runtime_crt_host[42])
#define sift_rs_selftest_counts ((void (*)(uint64_t *live_out, uint64_t *dropped_out, uint64_t *unwind_drops_out)) sift_vtbl_sift_ffi_selftest[0])
#define sift_rs_selftest_handle_new ((void	   * (*)(uint64_t tag, SiftErrBuf *err)) sift_vtbl_sift_ffi_selftest[1])
#define sift_rs_selftest_host_err ((SiftStatus (*)(HostRel *rel, uint32_t bad_blkno, SiftErrBuf *err)) sift_vtbl_sift_ffi_selftest[2])
#define sift_rs_selftest_panic ((SiftStatus (*)(SiftErrBuf *err)) sift_vtbl_sift_ffi_selftest[3])
#define sift_rs_selftest_roundtrip ((SiftStatus (*)(uint64_t x, uint64_t *out, SiftErrBuf *err)) sift_vtbl_sift_ffi_selftest[4])
#define sift_scope_floor_get ((void (*)(const struct SiftMetaPageData *meta, int scope, SiftConnStamp *out)) sift_vtbl_f1_scope_floor_sample[2])
#define sift_scope_members ((int64 * (*)(Relation heap, Relation index, const char *key_name, SiftKeyMap *km, Snapshot snap, const int64 *keys, int nkeys, uint32 *n)) sift_vtbl_f1_leaf[8])
#define sift_scope_specs ((SiftScopeSpecs * (*)(Relation index)) sift_vtbl_agg_plan_plan_pb_exports_mod[26])
#define sift_shm_mem_admit ((bool (*)(Size bytes)) sift_vtbl_runtime_crt_host[59])
#define sift_shm_mem_release ((void (*)(Size bytes)) sift_vtbl_runtime_crt_host[61])
#define sift_shm_registry ((Table * (*)(void)) sift_vtbl_runtime_crt_host[68])
#define sift_shm_server_memory_limit ((Size (*)(void)) sift_vtbl_runtime_crt_host[62])
#define sift_shm_server_memory_used ((Size (*)(void)) sift_vtbl_runtime_crt_host[63])
#define sift_source_begin ((void (*)(SiftSourceCursor *cursor, const SiftPartitionEntry *entry)) sift_vtbl_f2_storage_manifest[46])
#define sift_source_close ((void (*)(SiftSourceCursor *cursor)) sift_vtbl_f2_storage_manifest[47])
#define sift_source_next ((bool (*)(Relation rel, const SiftPartitionEntry *entry, SiftSourceCursor *cursor, SiftSourcePage *page)) sift_vtbl_f2_storage_manifest[48])
#define sift_spool_begin ((SiftSpool * (*)(void)) sift_vtbl_core_sys_runtime_spool[3])
#define sift_store_init_meta ((void (*)(SiftWriteTarget *wt, const SiftOptions *opts, uint32 analyzer_hash, const char *analyzer_config)) sift_vtbl_runtime_crt_host[14])
#define sift_store_ops_for_oid ((const SiftStoreOps * (*)(Oid relid, bool is_table)) sift_vtbl_runtime_crt_host[99])
#define sift_store_ops_register ((void (*)(const SiftStoreOps *ops)) sift_vtbl_runtime_crt_host[100])
#define sift_store_ops_unregister ((void (*)(const SiftStoreOps *ops)) sift_vtbl_runtime_csys[14])
#define sift_store_verify ((void (*)(Relation index)) sift_vtbl_runtime_crt_host[13])
#define sift_struct_epoch_floor ((uint64 (*)(Relation rel)) sift_vtbl_runtime_crt_host[69])
#define sift_sw_align ((void (*)(SiftStreamWriter *sw, size_t align)) sift_vtbl_runtime_runtime[3])
#define sift_tbl_require ((void (*)(Relation rel)) sift_vtbl_table_am[9])
#define sift_tomb_set_chan ((void (*)(Relation rel, SiftTombLog *t, const SiftTombChan *c)) sift_vtbl_f1_tomb[27])
#define sift_tomb_walk_begin ((void (*)(SiftTombWalk *w, SiftTombLog *t)) sift_vtbl_f1_tomb[12])
#define sift_tomb_walk_end ((void (*)(SiftTombWalk *w)) sift_vtbl_f1_tomb[18])
#define sift_tomb_walk_next_rec ((SiftTomb * (*)(SiftTombWalk *w, SiftTomb *buf, uint32 *n)) sift_vtbl_f1_tomb[14])
#define sift_tourn_push ((bool (*)(SiftTournament *t, SiftTournKind kind, uint32 part_slot, uint32 local_g, uint32 part_idx, const SiftTournBound *k0, const SiftTournBound *k1)) sift_vtbl_agg_exec_topn_tourn[1])
#define sift_undepend ((void (*)(Oid classId, Oid objectId, DependencyType deptype, Oid refClassId, Oid refObjectId)) sift_vtbl_runtime_crt[16])
#define sift_vexpr_ctx_free ((void (*)(SiftVexprCtx *ctx)) sift_vtbl_agg_exec_vexpr_dkey[2])
#define sift_vexpr_ctx_new ((SiftVexprCtx * (*)(MemoryContext cxt)) sift_vtbl_agg_exec_vexpr_dkey[3])
#define sift_vexpr_eval ((void (*)(SiftVexprCtx *ctx, const SiftVexprProg *prog, const SiftVexprIn *in, const uint64 *active, uint16 n, SiftVexprOut *out)) sift_vtbl_agg_exec_vexpr_dkey[4])
#define sift_vis_begin ((void (*)(SiftVis *v, Relation heap, Snapshot snapshot, Relation index, uint32 dir_version)) sift_vtbl_runtime_csys[18])
#define sift_vis_count ((void (*)(Relation heap, BlockNumber nblocks, BlockNumber *visible, BlockNumber *clean)) sift_vtbl_runtime_csys[19])
#define sift_vis_end ((void (*)(SiftVis *v)) sift_vtbl_runtime_csys[15])
#define sift_vis_fetch ((bool (*)(SiftVis *v, ItemPointer tid, TupleTableSlot *slot)) sift_vtbl_runtime_csys[20])
#define sift_vm_horizon_xid ((TransactionId (*)(FullTransactionId fx, FullTransactionId next)) sift_vtbl_table_f2[6])
#define sift_wal_snapshot_conflict ((bool (*)(Relation index, BlockNumber blk, FullTransactionId horizon)) sift_vtbl_runtime_crt_host[44])
#define sift_worker_legacy_active ((int (*)(void)) sift_vtbl_runtime_crt[59])
#define sift_worker_queue_tier ((void (*)(SiftPacerTier tier)) sift_vtbl_runtime_crt[62])
#define sift_wt_write_seghdr ((BlockNumber (*)(SiftWriteTarget *wt, const SiftSegHeaderData *h, const SiftExtent *ext, uint32 n, const void *extra, uint32 extralen)) sift_vtbl_runtime_runtime[4])
#define sift_xid_horizon_init ((void (*)(SiftXidHorizonCache *c, FullTransactionId horizon)) sift_vtbl_runtime_crt[64])
#define zone_cover ((void (*)(ZoneOff *z, int64 lo, int64 hi)) sift_vtbl_runtime_root_zoneoff[0])
#define zone_open ((ZoneOff * (*)(MemoryContext cxt, const pg_tz *tz)) sift_vtbl_runtime_root_zoneoff[2])
#endif
