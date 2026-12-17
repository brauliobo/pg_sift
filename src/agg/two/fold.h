/*
 * agg/two/fold.h - the cells of the arms of a two-level aggregate folded into its outer groups: each cell's inputs (agg/two/int.h) evaluated into the vectors of a batch, which the
 * groups of Sift Aggregate (agg/engine.h) take as they take the batches of a scan.
 */
#ifndef SIFT_AGG_TWO_FOLD_H
#define SIFT_AGG_TWO_FOLD_H

#include "postgres.h"

#include "executor/tuptable.h"
#include "nodes/execnodes.h"
#include "utils/snapshot.h"

#include "agg/acc.h"
#include "agg/engine.h"

struct ExplainState;
struct SiftTwoExtPlan;
struct SiftAggState;
struct SiftAggScanSrc;
struct ScanKeyData;

extern void sift_two_run_raw(struct SiftAggState *ist, struct SiftAggScanSrc *src, struct SiftAggGroup *group,
							 struct ScanKeyData *keys, int nkeys, Snapshot snap);
struct TwoHash;

typedef struct TwoFold TwoFold;
typedef struct TwoDirectInput TwoDirectInput;

extern TwoDirectInput *sift_two_fold_direct_inputs(List *inputs, int natts);
extern void sift_two_fold_values(TwoFold *f, const TwoDirectInput *inputs, const Datum *values, const bool *nulls, TupleTableSlot *spine);
extern int sift_two_fold_direct_attno(const TwoDirectInput *inputs, int input, bool key);
extern bool sift_two_fold_direct_value(const TwoDirectInput *inputs, int input, const Datum *values, const bool *nulls, Datum *out);
extern bool sift_two_fold_direct_spine(const TwoDirectInput *inputs, int input);
extern const Const *sift_two_fold_direct_const(const TwoDirectInput *inputs, int input);
extern bool sift_two_fold_eval_spine(TwoFold *f, const TwoDirectInput *inputs, int input, TupleTableSlot *spine, Datum *out);
extern bool sift_two_fold_empty(const TwoFold *f);
extern void sift_two_fold_partials(TwoFold *f, uint32 disjoint);
extern void sift_two_fold_merge_vecs(TwoFold *f, SiftVec *const *keyvec, const AggAcc *acc, uint16 n, int distinct,
									 SiftVec *dist_arg, uint64 cells);
struct SiftTwoCoverage;
extern bool sift_two_stream_can_add(List *arms, List *id_attnos, PlanState *cand, int cand_id, MemoryContext cx);
extern TwoFold *sift_two_stream(const SiftAggSpec *spec, List *inputs, List *arms, List *id_attnos, List *dim, PlanState *spine,
                               ExprContext *fold_cx, ExprContext *hash_cx, MemoryContext cx, TupleDesc desc, struct TwoHash *shared_hash, int *streamed);
extern TwoFold *sift_two_stream_cov(const SiftAggSpec *spec, List *inputs, List *arms, List *id_attnos, List *dim, PlanState *spine,
                                   ExprContext *fold_cx, ExprContext *hash_cx, MemoryContext cx, TupleDesc desc, struct TwoHash *shared_hash,
                                   TwoFold *existing_fold, const struct SiftTwoCoverage *cov, int *streamed);
extern bool sift_two_fold_arm_projection_raises(PlanState *arm);
extern void sift_two_fold_arm(TwoFold *fold, PlanState *arm, struct TwoHash *hash);

extern SiftAggSpec *sift_two_fold_outer_spec(const SiftAggSpec *spec, const struct SiftTwoExtPlan *plan, bool left_spine, MemoryContext cx);

/* the fold of the spec's inputs into groups that leave as tuples of desc, in memory under cx; econtext (the caller's, made once for the node) evaluates the inputs */
extern TwoFold *sift_two_fold_new(const SiftAggSpec *spec, List *inputs, ExprContext *econtext, MemoryContext cx, TupleDesc desc);
/* one cell, the tuple of an arm, and the row of the spine it was joined to (NULL: no spine) */
extern void sift_two_fold_cell(TwoFold *f, TupleTableSlot *cell, TupleTableSlot *spine);
/* the last cells folded: the groups, done */
extern SiftAggGroup *sift_two_fold_finish(TwoFold *f);
extern SiftAggGroup *sift_two_fold_group(TwoFold *f);
extern void sift_two_fold_add_dist_pieces(TwoFold *f, uint64 rewrite_ids);
extern uint64 sift_two_fold_cells(const TwoFold *f);

extern void sift_two_fold_set_stream_parallel_batches(TwoFold *f, uint64 batches);
extern uint64 sift_two_fold_stream_parallel_batches(const TwoFold *f);

extern void sift_two_stream_explain(int arms, uint64 batches, struct ExplainState *es);

#endif							/* SIFT_AGG_TWO_FOLD_H */
