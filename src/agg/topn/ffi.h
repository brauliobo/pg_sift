#ifndef SIFT_AGG_TOPN_FFI_H
#define SIFT_AGG_TOPN_FFI_H

#include "postgres.h"
#include "agg/engine.h"
#include "executor/executor.h"
#include "agg/group/ffi.h"
#include "executor/tuptable.h"
#include "nodes/execnodes.h"
#include "agg/ffi.h"
#include "agg/topn/topn.h"
#include "agg/topn/tourn.h"

/* the K of a row Top-N with no LIMIT: every row, sorted */
#define SIFT_AGG_ROWS_ALL		PG_UINT32_MAX

/* EXPLAIN of a row Top-N: its sort keys and the rows its heap holds */
extern void sift_agg_rows_explain(ExplainState *es, const SiftAggSpec *spec);
/* The K of a row Top-N whose LIMIT and OFFSET the execution gives (SiftAggSpec.topk_count), evaluated in ec as the Limit node above evaluates them: their sum (at least 1: a heap keeps a row), SIFT_AGG_ROWS_ALL for no limit */
extern uint32 sift_agg_rows_given_k(const List *count, ExprContext *ec);
/* The rows an OFFSET passes over, evaluated by node ps as the Limit node evaluates it: 0 for none or NULL, the Limit's own error for a negative one */
extern int64 sift_agg_offset_value(ExprState *offset, ExprContext *ec);
/* spec.topk rows, the sort columns being the keys of the spec in the order of spec.topk_item: a heap of the best, or a sort bounded by K for a K past what the heap holds */
extern SiftAggRows *sift_agg_rows_new(MemoryContext cx, const SiftAggSpec *spec);
/* the rows of bs, whose keys are keyvec and whose heap addresses are tid[row] */
extern void sift_agg_rows_update(SiftAggRows *r, const SiftBatchSel *bs, SiftVec *const *keyvec, const uint64 *tid);
/* One row by the Datums of its sort columns (spec.key order) and its heap address: kept if it is among the best */
extern void sift_agg_rows_put(SiftAggRows *r, const Datum *values, const bool *isnull, uint64 tid);
/* A row the compute threads of the backend (agg/par/ffi.h) found among the best: its sort columns (isnull; ival for an integer, str for a text) and its heap address */
extern void sift_agg_rows_put_raw(SiftAggRows *r, const int64 *ival, const char *const *str, const uint32 *slen, const bool *isnull, uint64 tid);
extern void sift_agg_rows_finish(SiftAggRows *r);
/* the partition and the heap address of the next best row; false after the last */
extern bool sift_agg_rows_next(SiftAggRows *r, uint32 *source, uint64 *tid);
/* The aggregates of the whole set a row Top-N carries: a group of no keys, which the scan feeds every row it keeps */
extern SiftAggGroup *sift_agg_rows_totals_new(MemoryContext cx, const SiftAggSpec *spec);

typedef struct SiftAggTopKRun SiftAggTopKRun;

/* desc: the tuple of the node (the keys then the aggregates, as the scan tlist has them) */
extern SiftAggTopKRun *sift_agg_topk_run_new(MemoryContext cx, const SiftAggSpec *spec, TupleDesc desc);
/*
 * Offers every group of g (the node's HAVING qual, if any, is tried on the whole tuple with ec and slot, the scan slot of the node); the groups that a spilled run left in a tuplestore come
 * as tuples.
 */
extern void sift_agg_topk_run_groups(SiftAggTopKRun *r, SiftAggGroup *g, ExprState *qual, ExprContext *ec, TupleTableSlot *slot);
/* The next best tuple; false after the last */
extern bool sift_agg_topk_run_next(SiftAggTopKRun *r, Datum *values, bool *isnull);

/* Bounded batch of SiftAggRows winners with block-ordered fact & dim row-ref heap fetches */
typedef struct SiftAggRowBatch SiftAggRowBatch;

extern SiftAggRowBatch *sift_agg_row_batch_new(MemoryContext parent, const SiftAggSpec *spec, const List *tlist, EState *estate);
extern void sift_agg_row_batch_end(SiftAggRowBatch *b);
extern bool sift_agg_row_batch_next(SiftAggRowBatch *b, SiftAggRows *rows, const SiftAggSpec *spec,
									SiftAggScanSrc *sources, const Datum *totals, const bool *totals_null,
									const List *tlist, Snapshot snap, SiftAggScanStats *stats, TupleTableSlot *slot);

#endif
