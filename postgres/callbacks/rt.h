#ifndef SIFT_CALLBACKS_RT_H
#define SIFT_CALLBACKS_RT_H
extern void (*const sift_vtbl_agg_plan_plan_fuse_scope[])(void);
extern void (*const sift_vtbl_agg_plan_plan_maint_entry[])(void);
extern void (*const sift_vtbl_agg_plan_plan_pb_exports_mod[])(void);
extern void (*const sift_vtbl_agg_plan_plan_quarantine_orch[])(void);
extern void (*const sift_vtbl_agg_plan_plan_quarantine_pg_ops[])(void);
extern void (*const sift_vtbl_bm25_index_access_doc[])(void);
extern void (*const sift_vtbl_bm25_planner_maintenance_exports_plan[])(void);
extern void (*const sift_vtbl_col_am[])(void);
extern void (*const sift_vtbl_f1_maint[])(void);
extern void (*const sift_vtbl_f1_store[])(void);
extern void (*const sift_vtbl_f2_scope_preagg_derived_maint_api[])(void);
extern void (*const sift_vtbl_f2_scope_preagg_pdl_pg_derived_am_part1[])(void);
extern void (*const sift_vtbl_f2_scope_preagg_pdl_pg_derived_bind[])(void);
extern void (*const sift_vtbl_f2_storage_manifest[])(void);
extern void (*const sift_vtbl_f2_storage_storage_compact_exec_core[])(void);
extern void (*const sift_vtbl_f2_storage_storage_meta_plan[])(void);
extern void (*const sift_vtbl_f2_storage_storage_root_rel[])(void);
extern void (*const sift_vtbl_runtime_crt[])(void);
extern void (*const sift_vtbl_runtime_crt_host[])(void);
extern void (*const sift_vtbl_runtime_csys[])(void);
extern void (*const sift_vtbl_runtime_maint[])(void);
extern void (*const sift_vtbl_table_am[])(void);
#define agg_explain_begin ((void (*)(void)) sift_vtbl_agg_plan_plan_pb_exports_mod[0])
#define agg_explain_take ((List * (*)(void)) sift_vtbl_agg_plan_plan_pb_exports_mod[2])
#define alloc_blocks ((BlockNumber (*)(Relation index, Buffer metabuf, uint32 want, uint32 min, uint32 *got)) sift_vtbl_f1_store[37])
#define alloc_blocks_below ((BlockNumber (*)(Relation index, Buffer metabuf, uint32 want, uint32 min, BlockNumber limit, uint32 *got)) sift_vtbl_f1_store[38])
#define lock_meta ((Buffer (*)(Relation index, int mode)) sift_vtbl_f1_store[34])
#define sift_agg_fuse_run_active ((bool (*)(void)) sift_vtbl_agg_plan_plan_fuse_scope[6])
#define sift_agg_fuse_run_enter ((void (*)(SiftAggFuseRunScope *scope, const EState *estate, bool bounded)) sift_vtbl_agg_plan_plan_fuse_scope[7])
#define sift_agg_fuse_run_leave ((void (*)(const SiftAggFuseRunScope *scope)) sift_vtbl_agg_plan_plan_fuse_scope[8])
#define sift_bgw_stamp_build ((void (*)(BackgroundWorker *bw)) sift_vtbl_runtime_crt_host[32])
#define sift_bm25_assemble_doc ((text * (*)(Relation index, const Datum *values, const bool *isnull, MemoryContext cx)) sift_vtbl_bm25_index_access_doc[0])
#define sift_bm25_check ((void (*)(SiftCheck *ck, Oid indexoid, bool heapallindexed)) sift_vtbl_bm25_planner_maintenance_exports_plan[5])
#define sift_bm25_stats ((void (*)(Relation index, SiftIndexStats *st)) sift_vtbl_bm25_planner_maintenance_exports_plan[7])
#define sift_col_check ((void (*)(SiftCheck *ck, Oid indexoid, bool heapallindexed)) sift_vtbl_col_am[4])
#define sift_col_f1_track_step ((SiftMaintStep (*)(Relation index)) sift_vtbl_f1_maint[6])
#define sift_col_meta_note_failure ((void (*)(Relation rel, const ErrorData *err)) sift_vtbl_f2_storage_storage_root_rel[6])
#define sift_col_stats ((void (*)(Relation index, SiftIndexStats *st)) sift_vtbl_f1_maint[18])
#define sift_damage_caught ((bool (*)(const ErrorData *e)) sift_vtbl_agg_plan_plan_quarantine_pg_ops[0])
#define sift_derived_base_oid ((Oid (*)(Relation heap, Oid indexoid)) sift_vtbl_f2_scope_preagg_pdl_pg_derived_bind[8])
#define sift_derived_maintain ((void (*)(Oid indexoid, struct MaintainResult *res)) sift_vtbl_f2_scope_preagg_derived_maint_api[3])
#define sift_derived_request ((void (*)(Relation index)) sift_vtbl_f2_scope_preagg_pdl_pg_derived_am_part1[7])
#define sift_derived_status ((void (*)(struct StatusRow *row, Relation heap, Relation base, Relation index)) sift_vtbl_f2_scope_preagg_derived_maint_api[2])
#define sift_derived_wants_restart ((bool (*)(Relation index)) sift_vtbl_f2_scope_preagg_derived_maint_api[5])
#define sift_dir_free ((void (*)(SiftDirSnapshot *snap)) sift_vtbl_f1_store[0])
#define sift_dir_pin ((Buffer (*)(Relation index)) sift_vtbl_f1_store[1])
#define sift_dir_publish ((void (*)(Relation index, const SiftDirChange *chg, SiftWriteTarget *wt)) sift_vtbl_f1_store[2])
#define sift_dir_version_peek ((uint32 (*)(Buffer dirbuf)) sift_vtbl_f1_store[3])
#define sift_dsm_join ((void * (*)(const char *name, Size size, SiftDsmInit init)) sift_vtbl_runtime_csys[3])
#define sift_extension_any_held ((bool (*)(void)) sift_vtbl_runtime_crt[18])
#define sift_f2_maint_step ((SiftMaintStep (*)(Relation rel, const SiftMaintClaim *claim)) sift_vtbl_f2_storage_storage_compact_exec_core[6])
#define sift_f2_pace_fg_enter ((bool (*)(int wal_rate_kbps, Oid bucket_rel)) sift_vtbl_runtime_maint[13])
#define sift_f2_rescan_rel ((void (*)(Relation rel)) sift_vtbl_f2_storage_storage_compact_exec_core[8])
#define sift_freelist_walk ((void (*)(Relation index, Buffer metabuf, SiftFreeListVisit visit, void *arg)) sift_vtbl_f1_store[4])
#define sift_index_quarantined ((bool (*)(Relation index)) sift_vtbl_agg_plan_plan_maint_entry[1])
#define sift_ios_exec_slices ((void (*)(Relation rel, const SiftBlockReq *reqs, uint32 nreqs, const SiftCopySlice *slices, char *dst_base, SiftPageType expect_type, uint64 expect_gen, uint32 expect_part_id, SiftIoMode mode)) sift_vtbl_f2_storage_manifest[103])
#define sift_maint_request_worker ((bool (*)(Relation index, SiftWorkerKind kind)) sift_vtbl_runtime_maint[6])
#define sift_maint_worker_connect ((Oid (*)(Datum main_arg, ErrorContextCallback *errctx)) sift_vtbl_runtime_maint[8])
#define sift_may_inspect_rel ((bool (*)(Oid rel)) sift_vtbl_runtime_crt_host[88])
#define sift_mem_note_freed ((void (*)(Size freed)) sift_vtbl_runtime_crt[27])
#define sift_meta_inspect_ops ((const SiftInspectOps * (*)(SiftMetaPeek peek, bool table)) sift_vtbl_runtime_crt[31])
#define sift_meta_peek_format ((SiftMetaPeek (*)(Relation rel)) sift_vtbl_runtime_crt_host[8])
#define sift_meta_plan_cache_begin ((void (*)(void)) sift_vtbl_f2_storage_storage_meta_plan[4])
#define sift_meta_plan_cache_begin_glob ((void (*)(const void *glob)) sift_vtbl_f2_storage_storage_meta_plan[5])
#define sift_meta_plan_cache_end ((void (*)(void)) sift_vtbl_f2_storage_storage_meta_plan[6])
#define sift_meta_plan_cache_end_glob ((void (*)(bool keep_for_glob)) sift_vtbl_f2_storage_storage_meta_plan[7])
#define sift_meta_quarantine_ops ((const SiftInspectOps * (*)(SiftMetaPeek peek)) sift_vtbl_runtime_crt[32])
#define sift_quar_meta_info ((bool (*)(Relation index, int *sqlerrcode, char *reason, Size reason_len)) sift_vtbl_runtime_crt_host[10])
#define sift_quarantine_planned ((void (*)(Relation index)) sift_vtbl_agg_plan_plan_quarantine_orch[2])
#define sift_rel_label ((const char * (*)(Oid relid)) sift_vtbl_runtime_crt[13])
#define sift_shm_mem_pressure ((SiftMemAdmitState (*)(Size extra)) sift_vtbl_runtime_crt_host[60])
#define sift_standby_sender_active ((bool (*)(const struct WalSnd *w)) sift_vtbl_runtime_maint[17])
#define sift_store_ops_any_am ((bool (*)(void)) sift_vtbl_runtime_csys[10])
#define sift_store_removable ((bool (*)(Relation index, FullTransactionId xid)) sift_vtbl_f1_store[7])
#define sift_tbl_check ((void (*)(SiftCheck *ck, Oid relid)) sift_vtbl_table_am[3])
#define sift_tbl_ops_of_major ((const SiftTableFormatOps * (*)(uint16 major)) sift_vtbl_table_am[8])
#define sift_try_open_index ((Relation (*)(Oid indexoid, LOCKMODE lock)) sift_vtbl_runtime_maint[10])
#define sift_try_open_listed ((Relation (*)(Oid relid, LOCKMODE lock, bool *busy)) sift_vtbl_runtime_crt_host[96])
#define sift_vis_begin ((void (*)(SiftVis *v, Relation heap, Snapshot snapshot, Relation index, uint32 dir_version)) sift_vtbl_runtime_csys[18])
#define sift_vis_end ((void (*)(SiftVis *v)) sift_vtbl_runtime_csys[15])
#define sift_vis_fetch ((bool (*)(SiftVis *v, ItemPointer tid, TupleTableSlot *slot)) sift_vtbl_runtime_csys[20])
#define store_update ((void (*)(Relation index, const SiftDirChange *chg, bool publish, SiftWriteTarget *published)) sift_vtbl_f1_store[36])
#endif
