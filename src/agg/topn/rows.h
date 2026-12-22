/*
 * agg/topn/rows.h - ORDER BY .. LIMIT K of the rows of one table in Sift Aggregate: the rows the scan keeps are offered to a heap of the best K by their sort columns (a row is built only as far as the
 * first column that tells it from the worst row held), and the heap keeps each winner's sort columns and its heap address; the node fetches the winners from the heap in order, so a statement that reads
 * 105 columns reads them for K rows.
 */
#ifndef SIFT_AGG_TOPN_ROWS_H
#define SIFT_AGG_TOPN_ROWS_H

#include "postgres.h"

#include "agg/engine.h"


#define SIFT_AGG_ROWS_ADDR_BITS	48
/* the K of a row Top-N with no LIMIT: every row, sorted */
#define SIFT_AGG_ROWS_ALL		PG_UINT32_MAX

/* EXPLAIN of a row Top-N: its sort keys and the rows its heap holds */
extern void sift_agg_rows_explain(ExplainState *es, const SiftAggSpec *spec);
/* The K of a row Top-N whose LIMIT and OFFSET the execution gives (SiftAggSpec.topk_count), evaluated in ec as the Limit node above evaluates them: their sum (at least 1: a heap keeps a row), SIFT_AGG_ROWS_ALL for no limit */
extern uint32 sift_agg_rows_given_k(const List *count, ExprContext *ec);
/* The rows an OFFSET passes over, evaluated by node ps as the Limit node evaluates it: 0 for none or NULL, the Limit's own error for a negative one */
extern int64 sift_agg_offset_value(ExprState *offset, ExprContext *ec);
/* the next n best rows are passed over */
extern void sift_agg_rows_skip(SiftAggRows *r, int64 n);
/* spec.topk rows, the sort columns being the keys of the spec in the order of spec.topk_item: a heap of the best, or a sort bounded by K for a K past what the heap holds */
extern SiftAggRows *sift_agg_rows_new(MemoryContext cx, const SiftAggSpec *spec);
/* the rows of bs, whose keys are keyvec and whose heap addresses are tid[row] */
extern void sift_agg_rows_update(SiftAggRows *r, const SiftBatchSel *bs, SiftVec *const *keyvec, const uint64 *tid);
/* One row by the Datums of its sort columns (spec.key order) and its heap address: kept if it is among the best */
extern void sift_agg_rows_put(SiftAggRows *r, const Datum *values, const bool *isnull, uint64 tid);
/* A row the compute threads of the backend (agg/par/run.h) found among the best: its sort columns (isnull; ival for an integer, str for a text) and its heap address */
extern void sift_agg_rows_put_raw(SiftAggRows *r, const int64 *ival, const char *const *str, const uint32 *slen, const bool *isnull, uint64 tid);
/* What a row must beat to stay, as the scan takes it (col/f2/sink/sink.h): kept up to date by sift_agg_rows_update; NULL when the first sort column is not an integer the zones of a granule bound */
extern const SiftF2Bound *sift_agg_rows_bound(const SiftAggRows *r);
struct SiftAtomicBound;
/* Share the leading integer sort-key threshold across parallel workers via a SiftAtomicBound */
extern void sift_agg_rows_set_shared_bound(SiftAggRows *r, struct SiftAtomicBound *shared);
extern void sift_agg_rows_sync_bound(SiftAggRows *r);
/* Key k of a row Top-N reads its first sort column, a text in byte order: the scan gives it as the codes of a dictionary, which bound the rows */
extern bool sift_agg_rows_code_key(const SiftAggSpec *spec, int k);
/* The rows the first sort column, a text in byte order, left out by their dictionary codes alone (EXPLAIN ANALYZE) */
extern uint64 sift_agg_rows_coded_out(const SiftAggRows *r);
/* The rows pruned by SIMD leading-key threshold filtering before secondary keys and TIDs are touched */
extern uint64 sift_agg_rows_simd_pruned(const SiftAggRows *r);
extern void sift_agg_rows_finish(SiftAggRows *r);
/* the files of a sort that spilled are closed (the memory goes with the context of the rows) */
extern void sift_agg_rows_end(SiftAggRows *r);
/* the rows offered from now on are those of partition source: their addresses are told from those of the others */
extern void sift_agg_rows_source(SiftAggRows *r, uint32 source);
/* the partition and the heap address of the next best row; false after the last */
extern bool sift_agg_rows_next(SiftAggRows *r, uint32 *source, uint64 *tid);
/* the key of the row sift_agg_rows_next gave: a sort column, or a column of a dimension the row carries */
extern Datum sift_agg_rows_key(const SiftAggRows *r, int key, bool *isnull);
/* The aggregates of the whole set a row Top-N carries: a group of no keys, which the scan feeds every row it keeps */
extern SiftAggGroup *sift_agg_rows_totals_new(MemoryContext cx, const SiftAggSpec *spec);

#endif							/* SIFT_AGG_TOPN_ROWS_H */
