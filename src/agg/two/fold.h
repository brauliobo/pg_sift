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

struct SiftTwoExtPlan;

struct TwoHash;

typedef struct TwoFold TwoFold;
typedef struct TwoDirectInput TwoDirectInput;

extern TwoDirectInput *sift_two_fold_direct_inputs(List *inputs, int natts);
struct SiftTwoCoverage;
extern bool sift_two_stream_can_add(List *arms, List *id_attnos, PlanState *cand, int cand_id, MemoryContext cx);
extern TwoFold *sift_two_stream(const SiftAggSpec *spec, List *inputs, List *arms, List *id_attnos, List *dim, PlanState *spine,
                               ExprContext *fold_cx, ExprContext *hash_cx, MemoryContext cx, TupleDesc desc, struct TwoHash *shared_hash, int *streamed);
extern TwoFold *sift_two_stream_cov(const SiftAggSpec *spec, List *inputs, List *arms, List *id_attnos, List *dim, PlanState *spine,
                                   ExprContext *fold_cx, ExprContext *hash_cx, MemoryContext cx, TupleDesc desc, struct TwoHash *shared_hash,
                                   TwoFold *existing_fold, const struct SiftTwoCoverage *cov, int *streamed);
extern bool sift_two_fold_arm_projection_raises(PlanState *arm);

extern SiftAggSpec *sift_two_fold_outer_spec(const SiftAggSpec *spec, const struct SiftTwoExtPlan *plan, bool left_spine, MemoryContext cx);

/* the fold of the spec's inputs into groups that leave as tuples of desc, in memory under cx; econtext (the caller's, made once for the node) evaluates the inputs */
extern TwoFold *sift_two_fold_new(const SiftAggSpec *spec, List *inputs, ExprContext *econtext, MemoryContext cx, TupleDesc desc);
extern SiftAggGroup *sift_two_fold_group(TwoFold *f);
extern void sift_two_fold_add_dist_pieces(TwoFold *f, uint64 rewrite_ids);

#endif							/* SIFT_AGG_TWO_FOLD_H */
