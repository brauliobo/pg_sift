/* host_pg/col_f1_rs.h - Shared Rust FFI extern prototypes for host_pg/{col,f1}_*.c. */
#ifndef SIFT_HOST_PG_COL_F1_RS_H
#define SIFT_HOST_PG_COL_F1_RS_H
#include "host_pg/col_f1_pg.h"
#include "datatype/timestamp.h"
extern void sift_rs_col_default_class_inval(void);
extern void sift_rs_col_expand_ko_offsets(const int *ko_names, int n, bool autochosen, int *lead_out, int *last_out, int *group_out, int *key_out);
extern SiftStatus sift_rs_col_hear_swap_xact(bool is_pre_commit, bool is_abort, bool has_xid, SiftErrBuf *err);
extern SiftStatus sift_rs_col_init_relopts(uint32 kind, SiftErrBuf *err);
extern SiftStatus sift_rs_col_like_handed_pattern(const char *pat, int len, bool infix, char **out_pat, int *out_kind, SiftErrBuf *err);
extern SiftStatus sift_rs_col_maint_sql(int which, void *fcinfo, Datum *out_d, SiftErrBuf *eb);
extern SiftStatus sift_rs_col_offers_order(bool creating_ext, bool *out, SiftErrBuf *err);
extern int sift_rs_col_par_participants(double rows, int cols, bool point_dir, int maxp);
extern void sift_rs_col_plan_memo_reset(void *arg);
extern void sift_rs_col_ric_clear(void);
extern SiftStatus sift_rs_col_rollup_refresh(Oid index_oid, int *out_n, SiftErrBuf *eb);
extern void sift_rs_col_rows_memo_inval(bool is_indexrelid, uint32 hashvalue);
extern int sift_rs_col_sqlstate_for_tag(int tag);
extern void sift_rs_col_track_bump_gen(void);
extern bool sift_rs_col_track_concurrent_valid(void);
extern SiftStatus sift_rs_col_track_convert(int *out_n, SiftErrBuf *eb);
extern void sift_rs_col_track_end_xact(void);
extern SiftStatus sift_rs_col_track_gone_xact(int event, SiftErrBuf *eb);
extern bool sift_rs_col_track_is_xact_end(int ev);
extern StrategyNumber sift_rs_col_translatecmptype(int cmptype);
extern int sift_rs_col_translatestrategy(StrategyNumber strategy);
extern bool sift_rs_cursor_ahead(void *arg, uint64 *off, uint64 *len);
extern void sift_rs_dead_evict_all(void);
extern bool sift_rs_dead_evict_one(void);
extern uint64 sift_rs_dead_oldest(void);
extern void sift_rs_f1_set_made_ring_fn(uint32_t (*f)(void));
extern SiftStatus sift_rs_f1_test_sql(int32 id, FunctionCallInfo fcinfo, Datum *out, bool *isnull, SiftErrBuf *err);
extern void sift_rs_f2b_btree_memo_inval(uint32 hashvalue);
extern MemoryContext sift_rs_gkept_evict_pick(bool *evicted);
extern uint64 sift_rs_gkept_oldest(void);
extern void sift_rs_ioss_add(void *w);
extern void *sift_rs_ioss_cur(void);
extern void sift_rs_ioss_remove(void *w);
extern void *sift_rs_ioss_swap_cur(void *next);
extern void *sift_rs_ioss_take_for_ps(void *ps, void *(*get_ps)(const void *));
extern bool sift_rs_ks_cache_evict(void);
extern uint64 sift_rs_ks_cache_oldest(void);
extern void sift_rs_ks_dir_edit_apply(SiftSegEntry *segs, int *nsegs_io, uint64 *next_gen_io, const void *ed_ptr);
extern void sift_rs_ks_drop_subxact(int event, SubTransactionId sub, SubTransactionId parent);
extern SiftStatus sift_rs_ks_drop_unused(SiftErrBuf *err);
extern bool sift_rs_ks_is_store_rel(char relkind, Oid relam, Oid ks_am);
extern SiftStatus sift_rs_ks_layout_xact(int event, SiftErrBuf *err);
extern Size sift_rs_ks_run_cache_bytes(Size cdict_struct_bytes, uint32 n_codes, uint32 str_bytes);
extern SiftStatus sift_rs_maint_worker_step(Oid indexoid, bool last, int *out_res, SiftErrBuf *eb);
extern void sift_rs_names_before_clear(void);
extern void sift_rs_names_set_following(bool val);
extern void sift_rs_ordm_release(void *arg);
extern void sift_rs_scope_floor_lower_cb(SiftMetaPageData *meta, const SiftDirectoryData *dir, const SiftScopeStamps *mine);
extern void sift_rs_scope_floor_put_cb(SiftMetaPageData *meta, const SiftScopeStamps *fs);
extern void sift_rs_scope_probe_arm(int fail_at);
extern SiftStatus sift_rs_scope_probe_open_close(void *index, int scope, int *counted, SiftErrBuf *eb);
extern void sift_rs_shred_arr_elem_meta(Oid elem_oid, bool float8_byval, int16 *typlen_out, bool *typbyval_out, char *typalign_out);
extern bool sift_rs_shred_arr_is_int(Oid elem_oid);
extern Oid sift_rs_shred_recheck_input_fn(int shred_ty);
extern int sift_rs_shred_save_sqlstate(int code_tag);
extern void sift_rs_sj_groups_evict_all(void);
extern bool sift_rs_sj_groups_evict_one(void);
extern SiftStatus sift_rs_sj_groups_fill(void *tags, void *arg, SiftErrBuf *eb);
extern uint64 sift_rs_sj_groups_oldest(void);
extern SiftStatus sift_rs_srcfold_add_col(void *st, int attno, int jmember, int cls, bool takes_nan, int gate,
										  int vatt, bool jsonb_cast, bool jint, bool vatt_raises, bool reads_vqual,
										  int next_slot, int *slot_out, bool *is_new_out, SiftErrBuf *err);
extern SiftStatus sift_rs_test_scope_entries(void *rsi, void *index, MemoryContext mcxt, const SiftSegEntry *segs,
											 int nsegs, SiftColBatch *batch, bool visible_only,
											 SiftStatus (*vis_fetch)(void *, ItemPointerData *, bool *,
																	 SiftErrBuf *),
											 void *vis_ctx, SiftErrBuf *err);
extern bool sift_rs_unit_spare_evict_one(void);
extern uint64 sift_rs_unit_spare_oldest(void);
#endif /* SIFT_HOST_PG_COL_F1_RS_H */
