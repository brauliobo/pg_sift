/*
 * agg/order/pg_hooks.h - prototypes for Round-3 agg/order PG host hooks.
 */
#ifndef SIFT_AGG_ORDER_PG_HOOKS_H
#define SIFT_AGG_ORDER_PG_HOOKS_H

#include "agg/order/bsort.h"
#include "host_pg/ffi_pg.h"

extern SiftStatus sift_apc_bsort_ctx_new(void *parent, void **cx_out, uint32 *run_rows_out, SiftErrBuf *err);
extern uint64 sift_apc_bsort_ctx_mem(void *cx);
extern void sift_apc_bsort_ctx_delete(void *cx);
extern SiftStatus sift_apc_bsort_alloc(void *cx, size_t bytes, bool zero, void **out, SiftErrBuf *err);
extern void sift_apc_bsort_pfree(void *ptr);
extern SiftStatus sift_apc_bsort_tuple_init(void *cx, void *desc_p, int nkeys, const int16 *attnos,
											const uint32 *sortops, const uint32 *collations, const bool *nulls_first,
											void **tuple_ctx_out, SiftErrBuf *err);
extern void sift_apc_bsort_tuple_free(void *tuple_ctx);
extern SiftStatus sift_apc_bsort_tuple_cmp(void *tuple_ctx, const uint8 *a, uint64 ak0, bool anull,
										   const uint8 *b, uint64 bk0, bool bnull, int *cmp_out, SiftErrBuf *err);
extern SiftStatus sift_apc_bsort_put_slot_extract(void *tuple_ctx, void *cx, void *slot_p, uint64 *k0_out,
												  uint32 *flags_out, uint8 **mt_out, uint32 *len_out, SiftErrBuf *err);
extern void sift_apc_bsort_store_slot(void *slot, const uint8 *row);
extern void sift_apc_bsort_clear_slot(void *slot);
extern bool sift_apc_bsort_par_usable(void);
extern int	sift_apc_bsort_par_threads(void);
extern SiftStatus sift_apc_bsort_par_run(int nt, void (*worker) (int, void *), void (*stop) (void *),
										 void *ctx, SiftErrBuf *err);
extern void sift_apc_bsort_buffile_tell(void *f, int *fileno, int64 *offset);
extern SiftStatus sift_apc_bsort_buffile_create(void *cx, void **out, SiftErrBuf *err);
extern void sift_apc_bsort_phase_visit(uint32 which);

extern SiftStatus sift_apc_rank_cxt_new(void *parent, const char *name, void **out, SiftErrBuf *err);
extern SiftStatus sift_apc_rank_cxt_alloc(void *cxt, size_t bytes, uint8 **out, SiftErrBuf *err);
extern void sift_apc_rank_cxt_reset(void *cxt);
extern void sift_apc_rank_cxt_delete(void *cxt);
extern size_t sift_apc_rank_cxt_mem(void *cxt);
extern void sift_apc_rank_pfree(void *ptr);
extern SiftStatus sift_apc_rank_apply_cmp(void *ssup, size_t da, size_t db, int *cmp_out, SiftErrBuf *err);
extern SiftStatus sift_apc_rank_detoast(void *cxt, size_t d, size_t *out, SiftErrBuf *err);
extern SiftStatus sift_apc_rank_toast_raw_size(size_t d, size_t *out, SiftErrBuf *err);
extern SiftStatus sift_apc_rank_slot_new(void *desc, void **out, SiftErrBuf *err);
extern void sift_apc_rank_slot_drop(void *slot);
extern SiftStatus sift_apc_rank_slot_getattr(void *slot_p, uint8 *tup, int16 att, size_t *val_out,
											 bool *null_out, SiftErrBuf *err);
extern SiftStatus sift_apc_rank_exec_child(void *child_p, int16 maxatt, void *tupcxt, SiftBlockSort *ts,
										   int nkeys, const int16 *atts, uint8 **tup_out, uint32 *tup_len_out,
										   size_t *vals_out, bool *nulls_out, bool *got_row_out, SiftErrBuf *err);
extern void sift_apc_rank_store_tuple(void *slot, uint8 *tup);
extern void sift_apc_rank_clear_slot(void *slot);
extern SiftStatus sift_apc_rank_to_bsort_init(void *pcxt, void *desc, int nkeys, const int16 *atts,
											  const uint32 *ops, const uint32 *colls, const bool *nfs, bool random,
											  uint8 *const *tups, uint64 nrows, void *slot_p,
											  SiftBlockSort **ts_out, SiftErrBuf *err);
extern size_t sift_apc_rank_work_mem_bytes(void);
extern void sift_apc_rank_rstat_skip(void);

#endif
