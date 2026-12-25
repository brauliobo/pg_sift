/*
 * host_pg/agg_exec_leaf_api.c - thin C API wrappers & PG-AST/DSM entrypoints for aggregate execution.
 */
#include "postgres.h"

#ifdef SIFT_TESTING
#include "core/test_phase.h"
#endif

#include "access/heapam.h"
#include "access/tableam.h"
#include "access/xact.h"
#include "catalog/pg_operator_d.h"
#include "catalog/pg_type_d.h"
#include "common/int.h"
#include "executor/executor.h"
#include "libpq/pqformat.h"
#include "miscadmin.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/optimizer.h"
#include "storage/ipc.h"
#include "utils/builtins.h"
#include "utils/datum.h"
#include "utils/fmgroids.h"
#include "utils/lsyscache.h"
#include "utils/memutils.h"
#include "utils/numeric.h"
#include "utils/typcache.h"

#include "agg/budget.h"
#include "agg/datum.h"
#include "agg/exec/int.h"
#include "agg/expr/num.h"
#include "agg/expr/pg.h"
#include "agg/filter/pg.h"
#include "agg/first/first.h"
#include "agg/gpu/dict.h"
#include "agg/gpu/scan.h"
#include "agg/gpu/slot.h"
#include "agg/group/cmp.h"
#include "agg/group/compact.h"
#include "agg/group/ext.h"
#include "agg/group/fast.h"
#include "agg/group/int.h"
#include "agg/group/rows.h"
#include "agg/group/topk.h"
#include "agg/par/group_key.h"
#include "agg/par/gsink.h"
#include "agg/par/wordsink.h"
#include "agg/pct.h"
#include "agg/pipe.h"
#include "agg/pipe_int.h"
#include "agg/safety.h"
#include "agg/spill.h"
#include "agg/stream_exec.h"
#include "agg/sweep.h"
#include "agg/topn/rows.h"
#include "agg/topn/topk_run.h"
#include "agg/two/fold.h"
#include "agg/two/hash.h"
#include "agg/unnest/cells_int.h"
#include "agg/unnest/cells_two.h"
#include "agg/vet.h"
#include "agg/vexpr.h"
#include "agg/win/carry.h"
#include "agg/win/datebin.h"
#include "agg/win/partsort.h"
#include "agg/window.h"
#include "col/am.h"
#include "core/compat.h"
#include "core/explain.h"
#include "core/memtrack.h"
#include "core/par/pool.h"
#include "core/store/ops.h"
#include "core/zoneoff.h"
#include "host_pg/ffi_pg.h"

/* ---- Rust FFI entrypoint declarations ---- */
extern SiftStatus sift_rs_group_dist_init(SiftAggGroup *g, SiftErrBuf *err);
extern SiftStatus sift_rs_group_dist_emit_mask(SiftAggGroup *g, AggSet *set, const AggFusedGroup *fg, const uint8 *prefix, uint32 plen, uint64 mask, SiftErrBuf *err);
extern SiftStatus sift_rs_group_dist_key_equal(void *arg, const uint8 *a, uint32 alen, const uint8 *b, uint32 blen, bool *eq_out, SiftErrBuf *err);
extern SiftStatus sift_rs_group_dist_dist_of(SiftAggGroup *g, AggSet *set, SiftDistinct **out, SiftErrBuf *err);
extern SiftStatus sift_rs_group_dist_dict_part(SiftAggGroup *g, int attno, const SiftDictSrc *src, SiftErrBuf *err);
extern SiftStatus sift_rs_group_dist_dict_drain(SiftAggGroup *g, AggDistKeyFn fn, void *arg, SiftErrBuf *err);
extern SiftStatus sift_rs_group_dist_plain(SiftAggGroup *g, AggSet *set, int j, uint16 n_raw, const uint64 *take, SiftVec *const *argvec, SiftErrBuf *err);
extern SiftStatus sift_rs_group_dist_slots_by_gid(const SiftSaltedHT *ht, const SiftAggSlot64 ***out, SiftErrBuf *err);
extern SiftStatus sift_rs_group_dist_gflat_flush(SiftAggGroup *g, AggSet *set, SiftErrBuf *err);
extern SiftStatus sift_rs_group_dist_enter_spill(SiftAggGroup *g, AggSet *set, SiftErrBuf *err);
extern SiftStatus sift_rs_group_dist_note_group(SiftAggGroup *g, AggSet *set, const SiftAggSlot64 *s, SiftErrBuf *err);
extern SiftStatus sift_rs_group_dist_group_rows(SiftAggGroup *g, AggSet *set, int j, SiftVec *const *argvec, uint16 n, SiftErrBuf *err);
extern SiftStatus sift_rs_group_dist_fold_value(SiftAggGroup *g, uint32 slot, const int64 *key, const SiftAggStrIn *str, uint64 nulls, uint64 value, const uint8 *text, uint32 len, bool is_text, SiftErrBuf *err);
extern SiftStatus sift_rs_group_dist_add(SiftAggGroup *g, AggSet *set, uint32 slot, const void *key, uint32 len, SiftErrBuf *err);
extern SiftStatus sift_rs_group_dist_add_dkey(SiftAggGroup *g, AggSet *set, uint32 slot, const SiftDistinctKey *k, SiftErrBuf *err);
extern SiftStatus sift_rs_group_dist_count(SiftAggGroup *g, uint32 k, uint64 *count_out, SiftErrBuf *err);
extern SiftStatus sift_rs_group_dist_finish(SiftAggGroup *g, SiftErrBuf *err);
extern SiftStatus sift_rs_group_dist_put_slot_prefix(SiftAggGroup *g, AggSet *set, SiftDistinctKey *k, const SiftAggSlot64 *slot, SiftErrBuf *err);
extern SiftStatus sift_rs_group_dist_fused_init(SiftAggGroup *g, SiftErrBuf *err);
extern SiftStatus sift_rs_group_dist_tiered_rows(SiftAggGroup *g, AggSet *set, int j, SiftVec *const *argvec, uint16 n, SiftErrBuf *err);
extern SiftStatus sift_rs_group_dist_flush_set(SiftAggGroup *g, AggSet *set, SiftErrBuf *err);
extern SiftStatus sift_rs_group_dist_gflat_emit(SiftAggGroup *g, AggSet *set, int k, const SiftAggSlot64 ***by_gid, SiftErrBuf *err);
extern SiftStatus sift_rs_group_dist_tiered_finish(SiftAggGroup *g, AggSet *set, SiftErrBuf *err);
extern SiftStatus sift_rs_group_dist_fused_group_arms(SiftAggGroup *g, AggSet *set, int f, const SiftVec *v, uint64 arms, uint16 n, SiftErrBuf *err);
extern SiftStatus sift_rs_group_dist_fused_plain_arms(SiftAggGroup *g, AggSet *set, int f, const SiftVec *v, uint64 arms, const SiftBatchSel *bs, const uint64 *frows, SiftErrBuf *err);
extern SiftStatus sift_rs_group_dist_fused_group(SiftAggGroup *g, AggSet *set, int f, SiftVec *const *argvec, uint16 n, SiftErrBuf *err);
extern SiftStatus sift_rs_group_dist_fused_plain(SiftAggGroup *g, AggSet *set, int f, const SiftBatchSel *bs, SiftVec *const *argvec, SiftErrBuf *err);
extern SiftStatus sift_rs_group_dist_fused_single(SiftAggGroup *g, AggSet *set, int j, SiftVec *const *argvec, uint16 n, SiftErrBuf *err);
extern SiftStatus sift_rs_group_dist_fused_merge_batch(SiftAggGroup *g, AggSet *set, int f, const uint32 *gids, const uint64 *vals, const uint64 *masks, const uint8 *prefix_buf, const uint32 *offs, const uint32 *plens, uint32 n, SiftErrBuf *err);
extern SiftStatus sift_rs_agg_first_new(void *cx, TupleDesc desc, const SiftAggFirstKeys *keys, uint64 budget, SiftAggFirst **out, SiftErrBuf *err);
extern SiftStatus sift_rs_agg_first_offer(SiftAggFirst *f, TupleTableSlot *slot, SiftErrBuf *err);
extern SiftStatus sift_rs_agg_first_next(SiftAggFirst *f, TupleTableSlot *slot, bool *got_out, SiftErrBuf *err);
extern SiftStatus sift_rs_group_table_only(SiftAggGroup *g, AggSet *set, SiftErrBuf *err);
extern SiftStatus sift_rs_cells_update(SiftAggGroup *g, const SiftBatchSel *bs_in, uint16 all_n, bool use_all_rows, SiftVec *const *keyvec, SiftVec *const *argvec, const AggAcc *acc, uint64 eval_fclause_mask, const uint8 *agg_mode, SiftErrBuf *err);
extern SiftStatus sift_rs_cells_dist_update(SiftAggGroup *g, const int *aggs, int naggs, const SiftBatchSel *bs_in, uint16 all_n, bool use_all_rows, SiftVec *const *keyvec, SiftVec *const *argvec, SiftVec *single_dist_arg, uint64 eval_fclause_mask, SiftErrBuf *err);
extern SiftStatus sift_rs_window_create(void *cxt, const SiftWindowSpec *spec, uint64 max_bytes, SiftWinNext next, SiftWinSkip skip, void *src, SiftWinEmit emit, void *emit_arg, SiftWindowExec **out, SiftErrBuf *err);
extern SiftStatus sift_rs_window_step(SiftWindowExec *w, bool *emitted_out, SiftErrBuf *err);
extern SiftStatus sift_rs_win_partsort_open(void *cx, SiftAggSource *in, const SiftWinPsSpec *spec, SiftAggSource **out, SiftErrBuf *err);
extern SiftStatus sift_rs_gtopk_new(void *cx, uint32 k, TupleDesc desc, int nitems, const SiftAggTopKItem *items, bool ties, SiftGTopK **out, SiftErrBuf *err);
extern SiftStatus sift_rs_gtopk_wants_compare(SiftGTopK *t, SiftTopKCompare compare, void *ctx, bool *wants_out, SiftErrBuf *err);
extern SiftStatus sift_rs_gtopk_wants(SiftGTopK *t, SiftTopKValue value, void *ctx, bool *wants_out, SiftErrBuf *err);
extern SiftStatus sift_rs_gtopk_put(SiftGTopK *t, const Datum *values, const bool *isnull, SiftErrBuf *err);
extern SiftStatus sift_rs_gtopk_finish(SiftGTopK *t, SiftErrBuf *err);
extern SiftStatus sift_rs_gtopk_next(SiftGTopK *t, const Datum **values, const bool **isnull, bool *got_out, SiftErrBuf *err);
extern SiftStatus sift_rs_topk_run_new(void *cx, const SiftAggSpec *spec, TupleDesc desc, SiftAggTopKRun **out, SiftErrBuf *err);
extern SiftStatus sift_rs_topk_run_offer_groups(SiftAggTopKRun *r, SiftAggGroup *g, ExprState *qual, ExprContext *ec, TupleTableSlot *slot, SiftErrBuf *err);
extern SiftStatus sift_rs_topk_run_next(SiftAggTopKRun *r, Datum *values, bool *isnull, bool *got_out, SiftErrBuf *err);
extern SiftStatus sift_rs_topk_run_wants(SiftAggTopKRun *r, SiftTopKValue value, void *ctx, bool *wants_out, SiftErrBuf *err);
extern SiftStatus sift_rs_topk_run_wants_compare(SiftAggTopKRun *r, SiftTopKCompare compare, void *ctx, bool *wants_out, SiftErrBuf *err);
extern SiftStatus sift_rs_topk_run_put(SiftAggTopKRun *r, const Datum *values, const bool *isnull, SiftErrBuf *err);
extern SiftStatus sift_rs_topk_run_finish(SiftAggTopKRun *r, SiftErrBuf *err);
extern SiftStatus sift_rs_agg_rows_new(void *cx, const SiftAggSpec *spec, SiftAggRows **out, SiftErrBuf *err);
extern SiftStatus sift_rs_agg_rows_put(SiftAggRows *r, const Datum *values, const bool *isnull, uint64 tid, SiftErrBuf *err);
extern SiftStatus sift_rs_agg_rows_update(SiftAggRows *r, const SiftBatchSel *bs, SiftVec *const *keyvec, const uint64 *tid, SiftErrBuf *err);
extern SiftStatus sift_rs_agg_rows_put_raw(SiftAggRows *r, const int64 *ival, const char *const *str, const uint32 *slen, const bool *isnull, uint64 tid, SiftErrBuf *err);
extern SiftStatus sift_rs_agg_rows_finish(SiftAggRows *r, SiftErrBuf *err);
extern SiftStatus sift_rs_agg_rows_next(SiftAggRows *r, uint32 *source, uint64 *tid, bool *got_out, SiftErrBuf *err);
extern SiftStatus sift_rs_agg_rows_skip(SiftAggRows *r, int64 n, SiftErrBuf *err);
extern SiftStatus sift_rs_two_hash_new(List *dim, PlanState *ps, ExprContext *econtext, void *cx, bool allow_spill, TwoHash **out, SiftErrBuf *err);
extern SiftStatus sift_rs_two_hash_probe(TwoHash *h, TupleTableSlot *cell, SiftErrBuf *err);
extern SiftStatus sift_rs_two_hash_next(TwoHash *h, TupleTableSlot **slot_out, SiftErrBuf *err);
extern SiftStatus sift_rs_two_hash_collect(TwoHash *h, int64 **rows, uint32 *n_io, uint32 *cap_io, void *cx, uint32 *found_out, SiftErrBuf *err);
extern SiftStatus sift_rs_two_hash_put_cell(TwoHash *h, TupleTableSlot *cell, SiftErrBuf *err);
extern SiftStatus sift_rs_two_fold_eval_spine(TwoFold *f, const TwoDirectInput *inputs, int input, void *spine, Datum *out, bool *out_nonnull, SiftErrBuf *err);
extern SiftStatus sift_rs_two_fold_merge_vecs(TwoFold *f, SiftVec *const *keyvec, const AggAcc *acc, uint16 n, int distinct, SiftVec *dist_arg, uint64 cells, SiftErrBuf *err);
extern SiftStatus sift_rs_two_fold_values(TwoFold *f, const TwoDirectInput *inputs, const Datum *values, const bool *nulls, void *spine, SiftErrBuf *err);
extern SiftStatus sift_rs_two_fold_cell(TwoFold *f, void *cell, void *spine, SiftErrBuf *err);
extern SiftStatus sift_rs_two_fold_finish(TwoFold *f, void **out_group, SiftErrBuf *err);
extern SiftStatus sift_rs_two_fold_outer_spec(const void *spec, const void *plan, bool left_spine, void *cx, void **out_spec, SiftErrBuf *err);
extern SiftStatus sift_rs_two_fold_arm(TwoFold *fold, void *arm, void *hash, SiftErrBuf *err);
extern SiftStatus sift_rs_two_run_raw(void *ist, void *src, void *group, void *keys, int nkeys, void *snap, SiftErrBuf *err);
extern uint64 sift_rs_group_dist_live_bytes(const void *g);
extern uint64 sift_rs_group_dist_bytes(const void *g);
extern SiftStatus sift_rs_group_keys_put(const void *g, const void *set, const int64 *key, const SiftAggStrIn *str_in, uint64 nulls, void *out, uint64 *out_hash, SiftErrBuf *err);
extern SiftStatus sift_rs_group_keys_take(void *g, void *set, void *ht, uint64 nulls, const char **p, void **out_slot, SiftErrBuf *err);
extern SiftStatus sift_rs_group_reset_state(void *g, int mode, SiftErrBuf *err);
extern SiftStatus sift_rs_group_spill_if_over(void *g, SiftErrBuf *err);
extern void sift_rs_group_rows_stats(const void *g, uint64 *puts, uint64 *bytes);
extern SiftStatus sift_rs_group_rows_replay(void *g, bool *out_more, SiftErrBuf *err);
extern SiftStatus sift_rs_stream_init(SiftStreamExec *se, int nkeys, int nvals, bool descending, bool rows_mode, uint64 offset, uint64 limit, void (*emit_group) (void *, const SiftStreamGroup *), void (*emit_row) (void *, const SiftStreamRow *), void *arg, SiftErrBuf *err);
extern SiftStatus sift_rs_stream_add_source(SiftStreamExec *se, SiftStreamNext next, void *src, SiftErrBuf *err);
extern SiftStatus sift_rs_stream_step(SiftStreamExec *se, bool *more_out, SiftErrBuf *err);
extern SiftStatus sift_rs_agg_vet_mask(SiftAggVet *v, const uint64 *tid, int off, SiftVetWhy why, int n, SiftBatchSel *bs, uint16 *active_out, SiftErrBuf *err);
extern SiftStatus sift_rs_agg_tid_mask(SiftAggVet *v, uint64 lo, uint64 hi, const uint64 *tid, int off, int n, SiftBatchSel *bs, uint16 *active_out, SiftErrBuf *err);
extern SiftStatus sift_rs_agg_pipe_batch_new(SiftAggPipe *p, int own_from, SiftAggPipeBatch **out, SiftErrBuf *err);
extern SiftStatus sift_rs_agg_pipe_level_of(SiftAggPipe *p, int l, SiftAggPipeBatch **out, SiftErrBuf *err);
extern bool sift_rs_pipe_bind_cells(SiftAggPipe *p, SiftVec *const *fact, int dist_agg, SiftVec *dist_arg);
extern SiftStatus sift_rs_gpu_slot_claim(SiftGpuShm *shm, uint32 *gen_out, int *idx_out, SiftErrBuf *err);
extern SiftStatus sift_rs_gpu_slot_wait(SiftGpuShm *shm, SiftGpuSlot *s, uint32 gen, uint32 *state_out, SiftErrBuf *err);
extern SiftStatus sift_rs_gpu_slot_handoff(SiftGpuSlot *s, uint32 gen, uint32 target_state, bool *ok_out, SiftErrBuf *err);
extern SiftStatus sift_rs_gpu_slot_stream(SiftGpuShm *shm, SiftGpuSlot *s, uint32 gen, const char *stage, SiftVkResult *res, SiftGpuResSink sink, void *arg, bool *ok_out, SiftErrBuf *err);
extern SiftStatus sift_rs_gpu_result_feed(const SiftVkJob *job, const SiftVkResult *res, SiftGpuResSink sink, void *arg, SiftErrBuf *err);
extern SiftStatus sift_rs_gpu_slot_result(SiftGpuShm *shm, SiftGpuSlot *s, uint32 gen, const char *stage, void *cx, SiftVkResult *res, bool *ok_out, SiftErrBuf *err);
extern SiftStatus sift_rs_wide_batch_init(SiftWideBatch *wb, void *cx, uint16 rows, SiftErrBuf *err);
extern SiftStatus sift_rs_wide_batch_build(SiftWideBatch *wb, const int *kidx, int nk, SiftVec *const *keyvec, const uint16 *sel, uint16 n, SiftErrBuf *err);
extern SiftStatus sift_rs_wide_batch_upsert(SiftSaltedHT *ht, const SiftWideBatch *wb, uint16 n, SiftAggSlot64 **slots, SiftErrBuf *err);
extern SiftStatus sift_rs_wide_dict_upsert(SiftWideBatch *wb, void *cx, SiftSaltedHT *ht, const int *kidx, int nk, SiftVec *const *keyvec, const uint16 *sel, uint16 n, uint64 *hash, SiftAggSlot64 **slots, bool *handled_out, SiftErrBuf *err);
extern SiftStatus sift_rs_str_batch_upsert(SiftSaltedHT *ht, const SiftVec *kv, const uint16 *sel, uint16 n, uint64 *hash, SiftAggSlot64 **slots, SiftErrBuf *err);
extern SiftStatus sift_rs_group_sets_settle(SiftAggGroup *g, SiftErrBuf *err);
extern SiftStatus sift_rs_group_sets_unfold(SiftAggGroup *g, SiftErrBuf *err);
extern SiftStatus sift_rs_group_compact_flush(SiftAggGroup *g, AggSet *set, SiftErrBuf *err);
extern SiftStatus sift_rs_group_compact_batch_run(SiftAggGroup *g, AggSet *set, const SiftBatchSel *bs, SiftVec *const *keyvec, SiftVec *const *argvec, bool *handled_out, SiftErrBuf *err);
extern SiftStatus sift_rs_group_gid_fold_slice_run(SiftAggGroup *g, AggSet *set, uint16 n, SiftVec *const *argvec, SiftErrBuf *err);
extern SiftStatus sift_rs_group_compact_any(const SiftAggGroup *g, const AggSet *set, void *fn, bool *found_out, SiftErrBuf *err);
extern SiftStatus sift_rs_group_compact_next(SiftAggGroup *g, AggSet *set, Datum *values, bool *isnull, const AggAcc **acc_out, SiftErrBuf *err);
extern SiftStatus sift_rs_group_tlht_next(const SiftAggGroup *g, AggSet *set, Datum *values, bool *isnull, const AggAcc **acc_out, SiftErrBuf *err);
extern SiftStatus sift_rs_group_bulk_settle(SiftAggGroup *g, SiftErrBuf *err);
extern SiftStatus sift_rs_group_bulk_next(SiftAggGroup *g, Datum *values, bool *isnull, bool *got_out, SiftErrBuf *err);
extern SiftStatus sift_rs_group_bulk_any(const SiftAggGroup *g, void *fn, bool *found_out, SiftErrBuf *err);
extern SiftStatus sift_rs_group_fold_rec(SiftAggGroup *g, const int64 *key, const SiftAggStrIn *str, uint64 key_nulls, const SiftAggAccIn *acc, SiftErrBuf *err);
extern SiftStatus sift_rs_group_key_datums(const SiftAggGroup *g, const AggSet *set, const SiftSaltedHT *ht, const SiftAggSlot64 *s, Datum *values, bool *isnull, uint32 want, SiftErrBuf *err);
extern SiftStatus sift_rs_group_agg_datum(const SiftAggGroup *g, const SiftAggCall *a, const AggAcc *acc, uint32 mask, Datum *val_out, bool *isnull_out, SiftErrBuf *err);
extern SiftStatus sift_rs_group_raise_overflow(const SiftAggGroup *g, uint32 mask, const AggAcc *acc, SiftErrBuf *err);
extern SiftStatus sift_rs_group_ht_any(const SiftAggGroup *g, uint32 mask, const SiftSaltedHT *ht, void *fn, bool *found_out, SiftErrBuf *err);
extern SiftStatus sift_rs_group_ext_fold_row(SiftAggGroup *g, const SiftAggCall *a, AggAcc *acc, const SiftVec *v, uint16 r, SiftErrBuf *err);
extern SiftStatus sift_rs_group_ext_plain(SiftAggGroup *g, const SiftAggCall *a, AggAcc *acc, const SiftVec *v, const uint64 *take, uint16 n_raw, SiftErrBuf *err);
extern SiftStatus sift_rs_group_ext_merge_text(SiftAggGroup *g, const SiftAggCall *a, AggAcc *d, const AggAcc *s, const char *bytes, SiftErrBuf *err);
extern SiftStatus sift_rs_group_ext_merge(SiftAggGroup *g, const SiftAggCall *a, AggAcc *d, const AggAcc *s, SiftErrBuf *err);
extern SiftStatus sift_rs_agg_vexpr_dup(void *cx, const SiftAggVexpr *quals, void **out_ptr, SiftErrBuf *err);
extern bool sift_rs_agg_vexpr_ts_bounds(const SiftAggVexpr *quals, const SiftAggInput *in, const SiftAggBatch *b, void **zone_out, int64 *lo_out, int64 *hi_out);
extern bool sift_rs_win_carry_type_ok(Oid typid, SiftVecType type);
extern void *sift_rs_win_carry_create(const SiftWinCarrySpec *spec);
extern void sift_rs_win_carry_drop(void *p);
extern void sift_rs_win_carry_put(void *p, const SiftAggBatch *b);
extern bool sift_rs_win_carry_take(void *p, uint64 tag, Datum *values, bool *isnull);
extern SiftStatus sift_rs_winx_create(const SiftWinxSpec *spec, void **out_ptr, SiftErrBuf *err);
extern void sift_rs_winx_drop(void *p);
extern void sift_rs_winx_drop_mem(void *p);
extern SiftWinxBatch *sift_rs_winx_batch_ptr(void *p);
extern void sift_rs_winx_set_eof(void *p);
extern int32 sift_rs_winx_step(void *p, uint64 *tag_out, const SiftWinxVal **res_out, SiftErrBuf *err);
extern const SiftWinxStats *sift_rs_winx_stats(const void *p);
extern void *sift_rs_spill_create(void *cx, uint32 nparts);
extern void sift_rs_spill_drop(void *p);
extern void sift_rs_spill_drop_mem(void *p);
extern uint32 sift_rs_spill_nparts_of(const void *p);
extern SiftStatus sift_rs_spill_put(void *p, uint32 part, uint64 tag, const uint8 *bytes, uint32 len, bool *check_int, SiftErrBuf *err);
extern SiftStatus sift_rs_spill_rewind(void *p, uint32 part, SiftErrBuf *err);
extern SiftStatus sift_rs_spill_get(void *p, uint32 part, uint64 *tag_out, uint8 **buf_io, uint32 *cap_io, uint32 *len_out, bool *found_out, bool *check_int, SiftErrBuf *err);
extern void sift_rs_spill_drop_part(void *p, uint32 part);
extern uint64 sift_rs_spill_part_records(const void *p, uint32 part);
extern uint64 sift_rs_spill_part_bytes(const void *p, uint32 part);
extern uint64 sift_rs_spill_total_bytes(const void *p);
extern void *sift_rs_par_words_new(const SiftParWordShape *sh, uint32 cap);
extern void sift_rs_par_words_drop(void *p);
extern void sift_rs_par_words_reset(void *p);
extern void sift_rs_par_words_sink(void *p, const SiftBatchSel *bs, SiftVec *const *keyvec, SiftVec *const *argvec);
extern bool sift_rs_par_words_halted(const void *p);
extern bool sift_rs_par_words_refused(const void *p, SiftErr *err);
extern void sift_rs_par_words_out(const void *p, SiftParGroupBatch *out);
extern bool sift_rs_gsink_parse_next(const SiftParGroupSpec *gs, const uint8 *b, uint32 len, uint32 *off, SiftParGroupRow *row);
extern void sift_rs_gsink_emit(const SiftParGroupSpec *gs, SiftRadixOut *out, atomic_bool *full, const SiftParGroupRow *row);
extern uint64 sift_rs_gsink_records(const void *const *outs, int n);

/* ---- Compact SIFT_RS_CALL wrapper macros ---- */
#define W_VOID(fn, sig, rsfn, ...) \
void fn sig \
{ \
	SIFT_RS_CALL(NULL, rsfn(__VA_ARGS__, &_sift_eb)); \
}

#define W_RET(rt, init, fn, sig, rsfn, ...) \
rt fn sig \
{ \
	rt _r = (init); \
	SIFT_RS_CALL(NULL, rsfn(__VA_ARGS__, &_r, &_sift_eb)); \
	return _r; \
}

W_VOID(group_dist_init, (SiftAggGroup *g), sift_rs_group_dist_init, g)
W_VOID(group_dist_emit_mask, (SiftAggGroup *g, AggSet *s, const AggFusedGroup *fg, const uint8 *p, uint32 pl, uint64 m), sift_rs_group_dist_emit_mask, g, s, fg, p, pl, m)
W_RET(bool, false, group_dist_key_equal, (void *a, const uint8 *x, uint32 xl, const uint8 *y, uint32 yl), sift_rs_group_dist_key_equal, a, x, xl, y, yl)
W_RET(SiftDistinct *, NULL, group_dist_dist_of, (SiftAggGroup *g, AggSet *s), sift_rs_group_dist_dist_of, g, s)
W_VOID(group_dist_dict_part, (SiftAggGroup *g, int attno, const SiftDictSrc *src), sift_rs_group_dist_dict_part, g, attno, src)
W_VOID(group_dist_dict_drain, (SiftAggGroup *g, AggDistKeyFn fn, void *arg), sift_rs_group_dist_dict_drain, g, fn, arg)
W_VOID(group_dist_plain, (SiftAggGroup *g, AggSet *s, int j, uint16 n, const uint64 *t, SiftVec *const *av), sift_rs_group_dist_plain, g, s, j, n, t, av)
W_RET(const SiftAggSlot64 **, NULL, group_dist_slots_by_gid, (const SiftSaltedHT *ht), sift_rs_group_dist_slots_by_gid, ht)
W_VOID(group_dist_gflat_flush, (SiftAggGroup *g, AggSet *s), sift_rs_group_dist_gflat_flush, g, s)
W_VOID(group_dist_enter_spill, (SiftAggGroup *g, AggSet *s), sift_rs_group_dist_enter_spill, g, s)
W_VOID(group_dist_note_group, (SiftAggGroup *g, AggSet *s, const SiftAggSlot64 *sl), sift_rs_group_dist_note_group, g, s, sl)
W_VOID(group_dist_group_rows, (SiftAggGroup *g, AggSet *s, int j, SiftVec *const *av, uint16 n), sift_rs_group_dist_group_rows, g, s, j, av, n)
W_VOID(group_dist_fold_value, (SiftAggGroup *g, uint32 sl, const int64 *k, const SiftAggStrIn *st, uint64 nl, uint64 v, const uint8 *t, uint32 l, bool it), sift_rs_group_dist_fold_value, g, sl, k, st, nl, v, t, l, it)
W_VOID(group_dist_add, (SiftAggGroup *g, AggSet *s, uint32 sl, const void *k, uint32 l), sift_rs_group_dist_add, g, s, sl, k, l)
W_VOID(group_dist_add_dkey, (SiftAggGroup *g, AggSet *s, uint32 sl, const SiftDistinctKey *k), sift_rs_group_dist_add_dkey, g, s, sl, k)
W_RET(uint64, 0, group_dist_count, (SiftAggGroup *g, uint32 k), sift_rs_group_dist_count, g, k)
W_VOID(group_dist_finish, (SiftAggGroup *g), sift_rs_group_dist_finish, g)
W_VOID(group_dist_put_slot_prefix, (SiftAggGroup *g, AggSet *s, SiftDistinctKey *k, const SiftAggSlot64 *sl), sift_rs_group_dist_put_slot_prefix, g, s, k, sl)
W_VOID(group_dist_fused_init, (SiftAggGroup *g), sift_rs_group_dist_fused_init, g)
W_VOID(group_dist_tiered_rows, (SiftAggGroup *g, AggSet *s, int j, SiftVec *const *av, uint16 n), sift_rs_group_dist_tiered_rows, g, s, j, av, n)
W_VOID(group_dist_flush_set, (SiftAggGroup *g, AggSet *s), sift_rs_group_dist_flush_set, g, s)
W_VOID(group_dist_gflat_emit, (SiftAggGroup *g, AggSet *s, int k, const SiftAggSlot64 ***bg), sift_rs_group_dist_gflat_emit, g, s, k, bg)
W_VOID(group_dist_tiered_finish, (SiftAggGroup *g, AggSet *s), sift_rs_group_dist_tiered_finish, g, s)
W_VOID(group_dist_fused_group_arms, (SiftAggGroup *g, AggSet *s, int f, const SiftVec *v, uint64 a, uint16 n), sift_rs_group_dist_fused_group_arms, g, s, f, v, a, n)
W_VOID(group_dist_fused_plain_arms, (SiftAggGroup *g, AggSet *s, int f, const SiftVec *v, uint64 a, const SiftBatchSel *bs, const uint64 *fr), sift_rs_group_dist_fused_plain_arms, g, s, f, v, a, bs, fr)
W_VOID(group_dist_fused_group, (SiftAggGroup *g, AggSet *s, int f, SiftVec *const *av, uint16 n), sift_rs_group_dist_fused_group, g, s, f, av, n)
W_VOID(group_dist_fused_plain, (SiftAggGroup *g, AggSet *s, int f, const SiftBatchSel *bs, SiftVec *const *av), sift_rs_group_dist_fused_plain, g, s, f, bs, av)
W_VOID(group_dist_fused_single, (SiftAggGroup *g, AggSet *s, int j, SiftVec *const *av, uint16 n), sift_rs_group_dist_fused_single, g, s, j, av, n)
W_VOID(group_dist_fused_merge_batch, (SiftAggGroup *g, AggSet *s, int f, const uint32 *gids, const uint64 *vals, const uint64 *m, const uint8 *pb, const uint32 *o, const uint32 *pl, uint32 n), sift_rs_group_dist_fused_merge_batch, g, s, f, gids, vals, m, pb, o, pl, n)
W_RET(SiftAggFirst *, NULL, sift_agg_first_new, (MemoryContext cx, TupleDesc td, const SiftAggFirstKeys *k, uint64 b), sift_rs_agg_first_new, (void *) cx, td, k, b)
W_VOID(sift_agg_first_offer, (SiftAggFirst *f, TupleTableSlot *sl), sift_rs_agg_first_offer, f, sl)
W_RET(bool, false, sift_agg_first_next, (SiftAggFirst *f, TupleTableSlot *sl), sift_rs_agg_first_next, f, sl)
W_VOID(group_table_only, (SiftAggGroup *g, AggSet *s), sift_rs_group_table_only, g, s)
W_VOID(sift_agg_group_merge_cells, (SiftAggGroup *g, SiftVec *const *kv, const AggAcc *a, uint16 n), sift_rs_cells_update, g, NULL, n, true, kv, NULL, a, 0, NULL)
W_VOID(sift_agg_group_update_cells, (SiftAggGroup *g, const SiftBatchSel *bs, SiftVec *const *kv, SiftVec *const *av, const AggAcc *a), sift_rs_cells_update, g, bs, 0, false, kv, av, a, av != NULL ? UINT64_MAX : 0, NULL)
W_VOID(sift_agg_group_update_cells_prov, (SiftAggGroup *g, const SiftBatchSel *bs, SiftVec *const *kv, SiftVec *const *av, const AggAcc *a, uint64 fm, const uint8 *am), sift_rs_cells_update, g, bs, 0, false, kv, av, a, fm, am)
W_VOID(sift_agg_group_merge_dist, (SiftAggGroup *g, int agg, SiftVec *const *kv, SiftVec *a, uint16 n), sift_rs_cells_dist_update, g, &agg, 1, NULL, n, true, kv, NULL, a, 0)
W_VOID(sift_agg_group_update_dist_cells, (SiftAggGroup *g, int agg, const SiftBatchSel *bs, SiftVec *const *kv, SiftVec *const *av, bool flt), sift_rs_cells_dist_update, g, &agg, 1, bs, 0, false, kv, av, NULL, flt ? UINT64_MAX : 0)
W_VOID(sift_agg_group_update_dist_cells_prov, (SiftAggGroup *g, int agg, const SiftBatchSel *bs, SiftVec *const *kv, SiftVec *const *av, uint64 fm), sift_rs_cells_dist_update, g, &agg, 1, bs, 0, false, kv, av, NULL, fm)
W_VOID(sift_agg_group_update_dist_batch, (SiftAggGroup *g, const int *aggs, int na, const SiftBatchSel *bs, SiftVec *const *kv, SiftVec *const *av, bool flt), sift_rs_cells_dist_update, g, aggs, na, bs, 0, false, kv, av, NULL, flt ? UINT64_MAX : 0)
W_RET(SiftWindowExec *, NULL, sift_window_create, (MemoryContext cx, const SiftWindowSpec *sp, uint64 mb, SiftWinNext nx, SiftWinSkip sk, void *sr, SiftWinEmit em, void *ea), sift_rs_window_create, (void *) cx, sp, mb, nx, sk, sr, em, ea)
W_RET(bool, false, sift_window_step, (SiftWindowExec *w), sift_rs_window_step, w)
W_RET(SiftAggSource *, NULL, sift_win_partsort_open, (MemoryContext cx, SiftAggSource *in, const SiftWinPsSpec *sp), sift_rs_win_partsort_open, (void *) cx, in, sp)
W_RET(SiftGTopK *, NULL, sift_gtopk_new, (MemoryContext cx, uint32 k, TupleDesc td, int ni, const SiftAggTopKItem *it, bool t), sift_rs_gtopk_new, (void *) cx, k, td, ni, it, t)
W_RET(bool, false, sift_gtopk_wants_compare, (SiftGTopK *t, SiftTopKCompare c, void *ctx), sift_rs_gtopk_wants_compare, t, c, ctx)
W_RET(bool, false, sift_gtopk_wants, (SiftGTopK *t, SiftTopKValue v, void *ctx), sift_rs_gtopk_wants, t, v, ctx)
W_VOID(sift_gtopk_put, (SiftGTopK *t, const Datum *v, const bool *n), sift_rs_gtopk_put, t, v, n)
W_VOID(sift_gtopk_finish, (SiftGTopK *t), sift_rs_gtopk_finish, t)
W_RET(bool, false, sift_gtopk_next, (SiftGTopK *t, const Datum **v, const bool **n), sift_rs_gtopk_next, t, v, n)
W_RET(SiftAggTopKRun *, NULL, sift_agg_topk_run_new, (MemoryContext cx, const SiftAggSpec *sp, TupleDesc td), sift_rs_topk_run_new, (void *) cx, sp, td)
W_VOID(sift_agg_topk_run_offer_groups, (SiftAggTopKRun *r, SiftAggGroup *g, ExprState *q, ExprContext *ec, TupleTableSlot *sl), sift_rs_topk_run_offer_groups, r, g, q, ec, sl)
W_RET(bool, false, sift_agg_topk_run_next, (SiftAggTopKRun *r, Datum *v, bool *n), sift_rs_topk_run_next, r, v, n)
W_RET(bool, false, sift_agg_topk_run_wants, (SiftAggTopKRun *r, SiftTopKValue v, void *ctx), sift_rs_topk_run_wants, r, v, ctx)
W_RET(bool, false, sift_agg_topk_run_wants_compare, (SiftAggTopKRun *r, SiftTopKCompare c, void *ctx), sift_rs_topk_run_wants_compare, r, c, ctx)
W_VOID(sift_agg_topk_run_put, (SiftAggTopKRun *r, const Datum *v, const bool *n), sift_rs_topk_run_put, r, v, n)
W_VOID(sift_agg_topk_run_finish, (SiftAggTopKRun *r), sift_rs_topk_run_finish, r)
W_RET(SiftAggRows *, NULL, sift_agg_rows_new, (MemoryContext cx, const SiftAggSpec *sp), sift_rs_agg_rows_new, (void *) cx, sp)
W_VOID(sift_agg_rows_put, (SiftAggRows *r, const Datum *v, const bool *n, uint64 t), sift_rs_agg_rows_put, r, v, n, t)
W_VOID(sift_agg_rows_update, (SiftAggRows *r, const SiftBatchSel *bs, SiftVec *const *kv, const uint64 *t), sift_rs_agg_rows_update, r, bs, kv, t)
W_VOID(sift_agg_rows_put_raw, (SiftAggRows *r, const int64 *iv, const char *const *s, const uint32 *sl, const bool *n, uint64 t), sift_rs_agg_rows_put_raw, r, iv, s, sl, n, t)
W_VOID(sift_agg_rows_finish, (SiftAggRows *r), sift_rs_agg_rows_finish, r)
W_RET(bool, false, sift_agg_rows_next, (SiftAggRows *r, uint32 *sr, uint64 *t), sift_rs_agg_rows_next, r, sr, t)
W_VOID(sift_agg_rows_skip, (SiftAggRows *r, int64 n), sift_rs_agg_rows_skip, r, n)
W_RET(TwoHash *, NULL, sift_two_hash_new, (List *d, PlanState *ps, ExprContext *ec, MemoryContext cx, bool as), sift_rs_two_hash_new, d, ps, ec, (void *) cx, as)
W_VOID(sift_two_hash_probe, (TwoHash *h, TupleTableSlot *c), sift_rs_two_hash_probe, h, c)
W_RET(TupleTableSlot *, NULL, sift_two_hash_next, (TwoHash *h), sift_rs_two_hash_next, h)
W_RET(uint32, 0, sift_two_hash_collect, (TwoHash *h, int64 **r, uint32 *n, uint32 *c, MemoryContext cx), sift_rs_two_hash_collect, h, r, n, c, (void *) cx)
W_VOID(sift_two_hash_put_cell, (TwoHash *h, TupleTableSlot *c), sift_rs_two_hash_put_cell, h, c)
W_RET(bool, false, sift_two_fold_eval_spine, (TwoFold *f, const TwoDirectInput *in, int i, TupleTableSlot *sp, Datum *o), sift_rs_two_fold_eval_spine, f, in, i, sp, o)
W_VOID(sift_two_fold_merge_vecs, (TwoFold *f, SiftVec *const *kv, const AggAcc *a, uint16 n, int d, SiftVec *da, uint64 c), sift_rs_two_fold_merge_vecs, f, kv, a, n, d, da, c)
W_VOID(sift_two_fold_values, (TwoFold *f, const TwoDirectInput *in, const Datum *v, const bool *n, TupleTableSlot *sp), sift_rs_two_fold_values, f, in, v, n, sp)
W_VOID(sift_two_fold_cell, (TwoFold *f, TupleTableSlot *c, TupleTableSlot *sp), sift_rs_two_fold_cell, f, c, sp)
W_VOID(sift_two_fold_arm, (TwoFold *f, PlanState *a, TwoHash *h), sift_rs_two_fold_arm, f, a, h)
W_VOID(sift_two_run_raw, (SiftAggState *ist, SiftAggScanSrc *sr, SiftAggGroup *g, ScanKey k, int nk, Snapshot sn), sift_rs_two_run_raw, ist, sr, g, k, nk, sn)
W_RET(uint64, 0, group_keys_put, (const SiftAggGroup *g, const AggSet *s, const int64 *k, const SiftAggStrIn *st, uint64 nl, SiftHugeBytes *o), sift_rs_group_keys_put, g, s, k, st, nl, o)
W_VOID(group_reset_state, (SiftAggGroup *g, AggResetMode m), sift_rs_group_reset_state, g, (int) m)
W_VOID(group_spill_if_over, (SiftAggGroup *g), sift_rs_group_spill_if_over, g)
W_RET(bool, false, group_rows_replay, (SiftAggGroup *g), sift_rs_group_rows_replay, g)
W_VOID(sift_stream_init, (SiftStreamExec *se, int nk, int nv, bool d, bool rm, uint64 off, uint64 lim, void (*eg) (void *, const SiftStreamGroup *), void (*er) (void *, const SiftStreamRow *), void *a), sift_rs_stream_init, se, nk, nv, d, rm, off, lim, eg, er, a)
W_VOID(sift_stream_add_source, (SiftStreamExec *se, SiftStreamNext nx, void *sr), sift_rs_stream_add_source, se, nx, sr)
W_RET(bool, false, sift_stream_step, (SiftStreamExec *se), sift_rs_stream_step, se)
W_RET(uint16, 0, sift_agg_vet_mask, (SiftAggVet *v, const uint64 *t, int o, SiftVetWhy w, int n, SiftBatchSel *bs), sift_rs_agg_vet_mask, v, t, o, w, n, bs)
W_RET(uint16, 0, sift_agg_tid_mask, (SiftAggVet *v, uint64 lo, uint64 hi, const uint64 *t, int o, int n, SiftBatchSel *bs), sift_rs_agg_tid_mask, v, lo, hi, t, o, n, bs)
W_RET(SiftAggPipeBatch *, NULL, sift_agg_pipe_batch_new, (SiftAggPipe *p, int of), sift_rs_agg_pipe_batch_new, p, of)
W_RET(int, -1, sift_gpu_slot_claim, (SiftGpuShm *shm, uint32 *gen), sift_rs_gpu_slot_claim, shm, gen)
W_RET(bool, false, sift_gpu_slot_page, (SiftGpuSlot *s, uint32 g), sift_rs_gpu_slot_handoff, s, g, SIFT_GPU_S_PAGE)
W_RET(bool, false, sift_gpu_slot_req_page, (SiftGpuSlot *s, uint32 g), sift_rs_gpu_slot_handoff, s, g, SIFT_GPU_S_REQ_PAGE)
W_RET(bool, false, sift_gpu_slot_stream, (SiftGpuShm *shm, SiftGpuSlot *s, uint32 g, const char *st, SiftVkResult *r, SiftGpuResSink sk, void *a), sift_rs_gpu_slot_stream, shm, s, g, st, r, sk, a)
W_VOID(sift_gpu_result_feed, (const SiftVkJob *j, const SiftVkResult *r, SiftGpuResSink sk, void *a), sift_rs_gpu_result_feed, j, r, sk, a)
W_RET(bool, false, sift_gpu_slot_result, (SiftGpuShm *shm, SiftGpuSlot *s, uint32 g, const char *st, MemoryContext cx, SiftVkResult *r), sift_rs_gpu_slot_result, shm, s, g, st, (void *) cx, r)
W_VOID(sift_wide_batch_init, (SiftWideBatch *wb, MemoryContext cx, uint16 rows), sift_rs_wide_batch_init, wb, (void *) cx, rows)
W_VOID(sift_wide_batch_build, (SiftWideBatch *wb, const int *ki, int nk, SiftVec *const *kv, const uint16 *sl, uint16 n), sift_rs_wide_batch_build, wb, ki, nk, kv, sl, n)
W_VOID(sift_wide_batch_upsert, (SiftSaltedHT *ht, const SiftWideBatch *wb, uint16 n, SiftAggSlot64 **sl), sift_rs_wide_batch_upsert, ht, wb, n, sl)
W_RET(bool, false, sift_wide_dict_upsert, (SiftWideBatch *wb, MemoryContext cx, SiftSaltedHT *ht, const int *ki, int nk, SiftVec *const *kv, const uint16 *sl, uint16 n, uint64 *h, SiftAggSlot64 **s), sift_rs_wide_dict_upsert, wb, (void *) cx, ht, ki, nk, kv, sl, n, h, s)
W_VOID(sift_str_batch_upsert, (SiftSaltedHT *ht, const SiftVec *kv, const uint16 *sl, uint16 n, uint64 *h, SiftAggSlot64 **s), sift_rs_str_batch_upsert, ht, kv, sl, n, h, s)
W_VOID(group_sets_settle, (SiftAggGroup *g), sift_rs_group_sets_settle, g)
W_VOID(group_sets_unfold, (SiftAggGroup *g), sift_rs_group_sets_unfold, g)
W_VOID(group_compact_flush, (SiftAggGroup *g, AggSet *s), sift_rs_group_compact_flush, g, s)
W_RET(bool, false, group_compact_batch, (SiftAggGroup *g, AggSet *s, const SiftBatchSel *bs, SiftVec *const *kv, SiftVec *const *av), sift_rs_group_compact_batch_run, g, s, bs, kv, av)
W_VOID(group_gid_fold_slice, (SiftAggGroup *g, AggSet *s, uint16 n, SiftVec *const *av), sift_rs_group_gid_fold_slice_run, g, s, n, av)
W_RET(bool, false, group_compact_any, (const SiftAggGroup *g, const AggSet *s, GroupAccFn fn), sift_rs_group_compact_any, g, s, (void *) fn)
W_RET(const AggAcc *, NULL, group_compact_next, (SiftAggGroup *g, AggSet *s, Datum *v, bool *n), sift_rs_group_compact_next, g, s, v, n)
W_RET(const AggAcc *, NULL, group_tlht_next, (const SiftAggGroup *g, AggSet *s, Datum *v, bool *n), sift_rs_group_tlht_next, g, s, v, n)
W_VOID(group_bulk_settle, (SiftAggGroup *g), sift_rs_group_bulk_settle, g)
W_RET(bool, false, group_bulk_next, (SiftAggGroup *g, Datum *v, bool *n), sift_rs_group_bulk_next, g, v, n)
W_RET(bool, false, group_bulk_any, (const SiftAggGroup *g, GroupAccFn fn), sift_rs_group_bulk_any, g, (void *) fn)
W_VOID(sift_agg_group_fold_rec, (SiftAggGroup *g, const int64 *k, const SiftAggStrIn *s, uint64 kn, const SiftAggAccIn *a), sift_rs_group_fold_rec, g, k, s, kn, a)
W_VOID(group_key_datums, (const SiftAggGroup *g, const AggSet *s, const SiftSaltedHT *ht, const SiftAggSlot64 *sl, Datum *v, bool *n, uint32 w), sift_rs_group_key_datums, g, s, ht, sl, v, n, w)
W_RET(bool, false, group_ht_any, (const SiftAggGroup *g, uint32 m, const SiftSaltedHT *ht, GroupAccFn fn), sift_rs_group_ht_any, g, m, ht, (void *) fn)
W_VOID(group_ext_fold_row, (SiftAggGroup *g, const SiftAggCall *a, AggAcc *acc, const SiftVec *v, uint16 r), sift_rs_group_ext_fold_row, g, a, acc, v, r)
W_VOID(group_ext_plain, (SiftAggGroup *g, const SiftAggCall *a, AggAcc *acc, const SiftVec *v, const uint64 *t, uint16 n), sift_rs_group_ext_plain, g, a, acc, v, t, n)
W_VOID(group_ext_merge_text, (SiftAggGroup *g, const SiftAggCall *a, AggAcc *d, const AggAcc *s, const char *b), sift_rs_group_ext_merge_text, g, a, d, s, b)
W_VOID(group_ext_merge, (SiftAggGroup *g, const SiftAggCall *a, AggAcc *d, const AggAcc *s), sift_rs_group_ext_merge, g, a, d, s)

/* ---- Remaining small C entrypoints ---- */

#define W_RETC(rt, ct, init, fn, sig, rsfn, ...) \
rt fn sig \
{ \
	ct _r = (init); \
	SIFT_RS_CALL(NULL, rsfn(__VA_ARGS__, &_r, &_sift_eb)); \
	return (rt) _r; \
}

W_RETC(SiftAggGroup *, void *, NULL, sift_two_fold_finish, (TwoFold *f), sift_rs_two_fold_finish, f)
W_RETC(SiftAggSpec *, void *, NULL, sift_two_fold_outer_spec, (const SiftAggSpec *s, const SiftTwoExtPlan *p, bool ls, MemoryContext cx), sift_rs_two_fold_outer_spec, s, p, ls, cx)
W_RETC(SiftAggSlot64 *, void *, NULL, group_keys_take, (SiftAggGroup *g, AggSet *s, SiftSaltedHT *ht, uint64 nl, const char **p), sift_rs_group_keys_take, g, s, ht, nl, p)
W_RETC(SiftGpuSlotState, uint32, SIFT_GPU_S_FREE, sift_gpu_slot_wait, (SiftGpuShm *shm, SiftGpuSlot *s, uint32 g), sift_rs_gpu_slot_wait, shm, s, g)
W_RETC(SiftAggVexpr *, void *, NULL, sift_agg_vexpr_dup, (MemoryContext cx, const SiftAggVexpr *q), sift_rs_agg_vexpr_dup, (void *) cx, q)

void
sift_agg_topk_run_groups(SiftAggTopKRun *r, SiftAggGroup *g, ExprState *q, ExprContext *ec, TupleTableSlot *sl)
{
	sift_agg_topk_run_offer_groups(r, g, q, ec, sl);
	sift_agg_topk_run_finish(r);
}

Datum
group_agg_datum(const SiftAggGroup *g, const SiftAggCall *a, const AggAcc *acc, uint32 m, bool *isn)
{
	Datum		d = 0;

	SIFT_RS_CALL(NULL, sift_rs_group_agg_datum(g, a, acc, m, &d, isn, &_sift_eb));
	return d;
}

bool
group_raise_overflow(const SiftAggGroup *g, uint32 m, const AggAcc *acc)
{
	SIFT_RS_CALL(NULL, sift_rs_group_raise_overflow(g, m, acc, &_sift_eb));
	return false;
}

uint64 group_dist_live_bytes(const SiftAggGroup *g) { return sift_rs_group_dist_live_bytes(g); }
uint64 group_dist_bytes(const SiftAggGroup *g) { return sift_rs_group_dist_bytes(g); }
void group_rows_stats(const SiftAggGroup *g, uint64 *p, uint64 *b) { sift_rs_group_rows_stats(g, p, b); }

void
sift_agg_vexpr_cover(const SiftAggVexpr *quals, const SiftAggInput *in, const SiftAggBatch *b)
{
	void	   *zone = NULL;
	int64		lo = 0,
				hi = 0;

	if (sift_rs_agg_vexpr_ts_bounds(quals, in, b, &zone, &lo, &hi))
		zone_cover((ZoneOff *) zone, lo, hi);
}

/* ---- Vet, Pipe, Pct, Rows-plan, Filter/Derive ---- */

void
sift_agg_vet_begin(SiftAggVet *v, Relation heap, Snapshot snap, SiftAggScanStats *stats)
{
	*v = (SiftAggVet) {.heap = heap, .snap = snap, .stats = stats, .vm_blk = InvalidBlockNumber};
	v->fetch = sift_table_index_fetch_begin(heap);
	v->slot = table_slot_create(heap, NULL);
}

void
sift_agg_vet_end(SiftAggVet *v)
{
	if (BufferIsValid(v->vmbuf))
		ReleaseBuffer(v->vmbuf);
	ExecDropSingleTupleTableSlot(v->slot);
	table_index_fetch_end(v->fetch);
}

bool
sift_agg_vet_fetch_tid(IndexFetchTableData *fetch, Snapshot snap, TupleTableSlot *slot, uint64 addr)
{
	ItemPointerData tid;
	bool		again = false,
				dead = false;

	sift_f2_tid_set(&tid, addr);
	return table_index_fetch_tuple(fetch, &tid, snap, slot, &again, &dead);
}

bool
sift_agg_vet_fetch(SiftAggVet *v, uint64 addr)
{
	return sift_agg_vet_fetch_tid(v->fetch, v->snap, v->slot, addr);
}

SiftAggPipeBatch *
sift_agg_pipe_level_of(SiftAggPipe *p, int l)
{
	SiftAggPipeBatch *b = NULL;

	if (p->lvl[l] != NULL)
		return p->lvl[l];
	SIFT_RS_CALL(NULL, sift_rs_agg_pipe_level_of(p, l, &b, &_sift_eb));
	return b;
}

void
sift_agg_pipe_gated(SiftAggPipe *p, const SiftAggPipeGate *g, void (*run) (void *), void *arg)
{
	const SiftAggPipeGate *volatile outer = p->gate;

	p->gate = g;
	PG_TRY();
	{
		run(arg);
	}
	PG_FINALLY();
	{
		p->gate = outer;
	}
	PG_END_TRY();
}

typedef struct PipeRunCtx
{
	SiftAggPipe *p;
	SiftVec    *const *fact;
	SiftBatchSel *bs;
} PipeRunCtx;

static void
pipe_run_cb(void *arg)
{
	const PipeRunCtx *r = arg;

	sift_agg_pipe_run(r->p, r->fact, r->bs);
}

void
sift_agg_pipe_run_gated(SiftAggPipe *p, SiftVec *const *fact, SiftBatchSel *bs, const SiftAggPipeGate *g)
{
	PipeRunCtx	r = {p, fact, bs};

	sift_agg_pipe_gated(p, g, pipe_run_cb, &r);
}

void
sift_agg_pipe_run_matched(SiftAggPipe *p, SiftVec *const *fact, SiftBatchSel *bs, uint32 pre_mask, const uint32 *const *pre_match)
{
	p->pre_mask = pre_mask;
	memcpy(p->pre_match, pre_match, p->ndims * sizeof(*pre_match));
	sift_agg_pipe_run(p, fact, bs);
	p->pre_mask = 0;
}

void
sift_agg_pipe_cells(SiftAggPipe *p, SiftVec *const *fact, const SiftBatchSel *bs, const AggAcc *acc)
{
	SIFT_INVARIANT(sift_rs_pipe_bind_cells(p, fact, -1, NULL),
				   "the cells of relation %u reached a pipe whose rows go elsewhere than to its groups", p->spec->relid);
	sift_agg_group_update_cells(p->group, bs, p->keyvec, p->argvec, acc);
}

static bool
pct_fraction_ok(const Aggref *a)
{
	const Const *c;
	double		fraction;

	if (list_length(a->aggdirectargs) != 1 || list_length(a->aggorder) != 1)
		return false;
	c = linitial(a->aggdirectargs);
	if (!IsA(c, Const) || c->constisnull)
		return false;
	fraction = DatumGetFloat8(c->constvalue);
	return fraction >= 0.0 && fraction <= 1.0;
}

bool
sift_agg_pct_cont_of(const Aggref *a, bool *desc)
{
	const SortGroupClause *sgc;
	bool		is_desc = false;
	Oid			eqop;

	if (a->aggfnoid != F_PERCENTILE_CONT_FLOAT8_FLOAT8 || !pct_fraction_ok(a))
		return false;
	sgc = linitial_node(SortGroupClause, a->aggorder);
	if (sgc->sortop == Float8LessOperator)
		is_desc = false;
	else if (!OidIsValid(eqop = get_equality_op_for_ordering_op(sgc->sortop, &is_desc)) || get_opcode(eqop) != F_FLOAT8EQ)
		return false;
	if (desc != NULL)
		*desc = is_desc;
	return true;
}

bool
sift_agg_pct_disc_of(const Aggref *a, bool *desc)
{
	const SortGroupClause *sgc;
	bool		is_desc = false;

	if (a->aggfnoid != F_PERCENTILE_DISC_FLOAT8_ANYELEMENT || !pct_fraction_ok(a))
		return false;
	sgc = linitial_node(SortGroupClause, a->aggorder);
	if (!OidIsValid(get_equality_op_for_ordering_op(sgc->sortop, &is_desc)))
		return false;
	if (desc != NULL)
		*desc = is_desc;
	return true;
}

uint32
sift_agg_rows_given_k(const List *count, ExprContext *ec)
{
	const Node *offset = lsecond(count);
	bool		limit_null,
				offset_null = true;
	const int64 limit = DatumGetInt64(ExecEvalExprSwitchContext(ExecInitExpr(linitial(count), NULL), ec, &limit_null));
	const int64 skip = offset == NULL ? 0 : DatumGetInt64(ExecEvalExprSwitchContext(ExecInitExpr((Expr *) offset, NULL), ec, &offset_null));
	int64		sum;

	if (limit_null || limit < 0 || pg_add_s64_overflow(limit, offset_null || skip < 0 ? 0 : skip, &sum) || sum >= SIFT_AGG_ROWS_ALL)
		return SIFT_AGG_ROWS_ALL;
	return (uint32) Max(sum, 1);
}

int64
sift_agg_offset_value(ExprState *offset, ExprContext *ec)
{
	bool		isnull;
	int64		n;

	if (offset == NULL)
		return 0;
	n = DatumGetInt64(ExecEvalExprSwitchContext(offset, ec, &isnull));
	if (!isnull && n < 0)
		ereport(ERROR, (errcode(ERRCODE_INVALID_ROW_COUNT_IN_RESULT_OFFSET_CLAUSE), errmsg("OFFSET must not be negative")));
	return isnull ? 0 : n;
}

SiftAggGroup *
sift_agg_rows_totals_new(MemoryContext cx, const SiftAggSpec *spec)
{
	SiftAggSpec *totals = MemoryContextAlloc(cx, sizeof(SiftAggSpec));
	TupleDesc	desc = CreateTemplateTupleDesc(spec->naggs);

	*totals = *spec;
	totals->nkeys = 0;
	totals->rows = false;
	totals->topk = 0;
	for (int j = 0; j < spec->naggs; j++)
		TupleDescInitEntry(desc, j + 1, NULL, spec->agg[j].restype, -1, 0);
	sift_tupdesc_finalize(desc);
	return sift_agg_group_new(totals, cx, desc);
}

/* ---- Opaque handle wrappers: SiftSpillSet, SiftWinCarry, SiftWinx, SiftParWords, SiftAggGSink ---- */

struct SiftSpillSet
{
	MemoryContext cx;
	SiftRsOwned *own;
	void	   *rs;
};

typedef struct SpillWhere
{
	uint32		part;
	uint32		nparts;
} SpillWhere;

static void
spill_err_context(void *arg)
{
	const SpillWhere *w = arg;
	const int	ec = geterrcode();

	if (ec == ERRCODE_CONFIGURATION_LIMIT_EXCEEDED || ec == ERRCODE_IO_ERROR || ec == ERRCODE_DISK_FULL)
		errcontext("partition %u of %u of the spill files of an aggregate scan; more work_mem spills less", w->part, w->nparts);
}

static void
spill_drop_cb(void *p)
{
	if (IsTransactionState() && !proc_exit_inprogress)
		sift_rs_spill_drop(p);
	else
		sift_rs_spill_drop_mem(p);
}

SiftSpillSet *
sift_spill_create(MemoryContext cx, uint32 nparts)
{
	SiftSpillSet *s;

	SIFT_INVARIANT(nparts >= 2 && (nparts & (nparts - 1)) == 0, "spill: %u partitions is no power of two", nparts);
	s = MemoryContextAllocZero(cx, sizeof(SiftSpillSet));
	s->cx = cx;
	s->rs = sift_rs_spill_create((void *) cx, nparts);
	s->own = sift_rs_own(cx, s->rs, spill_drop_cb);
	return s;
}

uint32 sift_spill_nparts_of(const SiftSpillSet *s) { return sift_rs_spill_nparts_of(s->rs); }
uint64 sift_spill_part_records(const SiftSpillSet *s, uint32 part) { return sift_rs_spill_part_records(s->rs, part); }
uint64 sift_spill_part_bytes(const SiftSpillSet *s, uint32 part) { return sift_rs_spill_part_bytes(s->rs, part); }
uint64 sift_spill_total_bytes(const SiftSpillSet *s) { return sift_rs_spill_total_bytes(s->rs); }
void sift_spill_drop(SiftSpillSet *s, uint32 part) { sift_rs_spill_drop_part(s->rs, part); }

void
sift_spill_put(SiftSpillSet *s, uint32 part, uint64 tag, const void *bytes, uint32 len)
{
	MemoryContext old = MemoryContextSwitchTo(s->cx);
	bool		check_int = false;
	SpillWhere	where = {.part = part, .nparts = sift_rs_spill_nparts_of(s->rs)};
	ErrorContextCallback cb = {.callback = spill_err_context, .arg = &where, .previous = error_context_stack};

	error_context_stack = &cb;
	SIFT_RS_CALL(NULL, sift_rs_spill_put(s->rs, part, tag, bytes, len, &check_int, &_sift_eb));
	error_context_stack = cb.previous;
	MemoryContextSwitchTo(old);
	if (check_int)
		CHECK_FOR_INTERRUPTS();
}

void
sift_spill_rewind(SiftSpillSet *s, uint32 part)
{
	MemoryContext old = MemoryContextSwitchTo(s->cx);

	SIFT_RS_CALL(NULL, sift_rs_spill_rewind(s->rs, part, &_sift_eb));
	MemoryContextSwitchTo(old);
}

bool
sift_spill_get(SiftSpillSet *s, uint32 part, uint64 *tag, uint8 **buf, uint32 *cap, uint32 *len)
{
	bool		found = false;
	bool		check_int = false;
	SpillWhere	where = {.part = part, .nparts = sift_rs_spill_nparts_of(s->rs)};
	ErrorContextCallback cb = {.callback = spill_err_context, .arg = &where, .previous = error_context_stack};

	error_context_stack = &cb;
	SIFT_RS_CALL(NULL, sift_rs_spill_get(s->rs, part, tag, buf, cap, len, &found, &check_int, &_sift_eb));
	error_context_stack = cb.previous;
	if (check_int)
		CHECK_FOR_INTERRUPTS();
	return found;
}

bool
sift_spill_get_in(SiftSpillSet *s, uint32 part, uint64 *tag, uint8 **buf, uint32 *cap, uint32 *len)
{
	MemoryContext old = MemoryContextSwitchTo(s->cx);
	const bool	found = sift_spill_get(s, part, tag, buf, cap, len);

	MemoryContextSwitchTo(old);
	return found;
}

void
sift_spill_free(SiftSpillSet *s)
{
	sift_rs_owned_drop(s->own);
	pfree(s);
}

struct SiftWinCarry
{
	SiftRsOwned *own;
	void	   *rs;
};

SiftWinCarry *
sift_win_carry_open(MemoryContext cx, SiftAggInput *in, const Var *const *vars, int nvars, uint64 max_bytes)
{
	SiftWinCarrySpec cs = {.nvars = nvars, .max_bytes = max_bytes};
	SiftAggInput candidate = *in;
	SiftWinCarry *c;

	if (nvars == 0)
		return NULL;
	cs.slot = MemoryContextAlloc(cx, nvars * sizeof(int));
	cs.typid = MemoryContextAlloc(cx, nvars * sizeof(Oid));
	for (int i = 0; i < nvars; i++)
	{
		SiftAggInCol col;

		if (!sift_agg_vec_type(vars[i]->vartype, vars[i]->vartypmod, &col) ||
			!sift_rs_win_carry_type_ok(vars[i]->vartype, col.type))
			return NULL;
		cs.slot[i] = sift_agg_input_add_var(&candidate, vars[i]);
		cs.typid[i] = vars[i]->vartype;
		if (cs.slot[i] < 0)
			return NULL;
	}
	*in = candidate;
	c = MemoryContextAlloc(cx, sizeof(SiftWinCarry));
	c->rs = sift_rs_win_carry_create(&cs);
	c->own = sift_rs_own(cx, c->rs, sift_rs_win_carry_drop);
	return c;
}

void sift_win_carry_put(SiftWinCarry *c, const SiftAggBatch *b) { sift_rs_win_carry_put(c->rs, b); }
bool sift_win_carry_take(SiftWinCarry *c, uint64 tag, Datum *v, bool *n) { return sift_rs_win_carry_take(c->rs, tag, v, n); }
void
sift_win_carry_free(SiftWinCarry *c)
{
	sift_rs_owned_drop(c->own);
	pfree(c);
}

struct SiftWinx
{
	SiftRsOwned *own;
	void	   *rs;
	SiftWinxNext next;
	void	   *src;
	SiftWinxEmit emit;
	void	   *emit_arg;
};

static void
winx_drop_cb(void *p)
{
	if (IsTransactionState() && !proc_exit_inprogress)
		sift_rs_winx_drop(p);
	else
		sift_rs_winx_drop_mem(p);
}

SiftWinx *
sift_winx_create(MemoryContext cx, const SiftWinxSpec *spec, SiftWinxNext next, void *src, SiftWinxEmit emit, void *emit_arg)
{
	SiftWinx   *w = MemoryContextAllocZero(cx, sizeof(SiftWinx));
	void	   *rs = NULL;

	SIFT_RS_CALL(NULL, sift_rs_winx_create(spec, &rs, &_sift_eb));
	w->rs = rs;
	w->own = sift_rs_own(cx, rs, winx_drop_cb);
	w->next = next;
	w->src = src;
	w->emit = emit;
	w->emit_arg = emit_arg;
	return w;
}

bool
sift_winx_step(SiftWinx *w)
{
	for (;;)
	{
		SiftErrBuf	eb = {0};
		uint64		tag = 0;
		const SiftWinxVal *res = NULL;
		int32		rc = sift_rs_winx_step(w->rs, &tag, &res, &eb);

		if (rc == 1)
		{
			w->emit(w->emit_arg, tag, res);
			return true;
		}
		if (rc == 0)
			return false;
		if (rc == 2)
		{
			SiftWinxBatch *b = sift_rs_winx_batch_ptr(w->rs);

			CHECK_FOR_INTERRUPTS();
			if (!w->next(w->src, b))
				sift_rs_winx_set_eof(w->rs);
			continue;
		}
		if (rc == 3)
		{
			CHECK_FOR_INTERRUPTS();
			continue;
		}
		ereport(ERROR, (errcode(ERRCODE_NUMERIC_VALUE_OUT_OF_RANGE),
						errmsg("%s", eb.msg[0] != '\0' ? eb.msg : "window execution error")));
	}
}

const SiftWinxStats *sift_winx_stats(const SiftWinx *w) { return sift_rs_winx_stats(w->rs); }
void
sift_winx_free(SiftWinx *w)
{
	sift_rs_owned_drop(w->own);
	pfree(w);
}

struct SiftParWords
{
	SiftRsOwned *own;
	void	   *rs;
};

SiftParWords *
sift_par_words_new(MemoryContext cx, const SiftParWordShape *sh, uint32 cap)
{
	SiftParWords *w = MemoryContextAllocZero(cx, sizeof(SiftParWords));

	w->rs = sift_rs_par_words_new(sh, cap);
	w->own = sift_rs_own(cx, w->rs, sift_rs_par_words_drop);
	return w;
}

void sift_par_words_reset(SiftParWords *w) { sift_rs_par_words_reset(w->rs); }
void sift_par_words_sink(void *arg, const SiftBatchSel *bs, SiftVec *const *kv, SiftVec *const *av) { sift_rs_par_words_sink(((SiftParWords *) arg)->rs, bs, kv, av); }
bool sift_par_words_halted(const SiftParWords *w) { return sift_rs_par_words_halted(w->rs); }
bool sift_par_words_refused(const SiftParWords *w, SiftErr *err) { return sift_rs_par_words_refused(w->rs, err); }
void sift_par_words_out(const SiftParWords *w, SiftParGroupBatch *out) { sift_rs_par_words_out(w->rs, out); }

typedef struct GSinkStream
{
	SiftArena  *arena;
	SiftRadixOut out;
} GSinkStream;

struct SiftAggGSink
{
	SiftParGroupSpec gs;
	int			nthreads;
	atomic_bool full;
	GSinkStream *s[SIFT_PAR_MAX_THREADS];
};

SiftAggGSink *
sift_agg_gsink_new(MemoryContext cx, const SiftParGroupSpec *gs, int nthreads, size_t bytes)
{
	SiftAggGSink *k = MemoryContextAllocZero(cx, sizeof(SiftAggGSink));

	k->gs = *gs;
	k->nthreads = nthreads;
	atomic_init(&k->full, false);
	for (int t = 0; t < nthreads; t++)
	{
		k->s[t] = MemoryContextAllocAligned(cx, sizeof(GSinkStream), SIFT_ARENA_ALIGN, 0);
		k->s[t]->arena = sift_arena_create(cx, bytes);
		sift_radix_init(&k->s[t]->out, k->s[t]->arena);
	}
	return k;
}

void sift_agg_gsink_emit(SiftAggGSink *k, int worker, const SiftParGroupRow *row) { sift_rs_gsink_emit(&k->gs, &k->s[worker]->out, &k->full, row); }
bool sift_agg_gsink_full(const SiftAggGSink *k) { return atomic_load_explicit(&k->full, memory_order_relaxed); }

uint64
sift_agg_gsink_records(const SiftAggGSink *k)
{
	const void *outs[SIFT_PAR_MAX_THREADS];

	for (int t = 0; t < k->nthreads; t++)
		outs[t] = &k->s[t]->out;
	return sift_rs_gsink_records(outs, k->nthreads);
}

typedef struct GSinkDrain
{
	const SiftParGroupSpec *gs;
	SiftAggGSinkFold fold;
	void	   *arg;
} GSinkDrain;

static bool
gsink_drain_chunk(void *arg, const uint8 *b, uint32 len)
{
	const GSinkDrain *d = arg;
	uint32		off = 0;
	SiftParGroupRow row;

	while (sift_rs_gsink_parse_next(d->gs, b, len, &off, &row))
		d->fold(d->arg, &row);
	return true;
}

void
sift_agg_gsink_drain(SiftAggGSink *k, SiftAggGSinkFold fold, void *arg)
{
	GSinkDrain	d = {.gs = &k->gs, .fold = fold, .arg = arg};

	for (int t = 0; t < k->nthreads; t++)
		sift_radix_scan(&k->s[t]->out, 0, gsink_drain_chunk, &d);
}
