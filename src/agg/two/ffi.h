#ifndef SIFT_AGG_TWO_FFI_H
#define SIFT_AGG_TWO_FFI_H

#include "postgres.h"
#include "executor/tuptable.h"
#include "nodes/execnodes.h"
#include "nodes/extensible.h"
#include "nodes/pathnodes.h"
#include "utils/snapshot.h"
#include "agg/acc.h"
#include "agg/engine.h"

typedef struct TwoHash TwoHash;
typedef void (*SiftTwoPairFn) (void *arg, TupleTableSlot *cell, TupleTableSlot *spine);

extern void sift_two_hash_join_spilled(TwoHash *h, TupleDesc cell_desc, SiftTwoPairFn emit, void *arg);
/* the rows the cell equals and the other conditions of the join hold for, one at a time into the spine's slot (NULL after the last) */
extern void sift_two_hash_probe(TwoHash *h, TupleTableSlot *cell);
extern TupleTableSlot *sift_two_hash_next(TwoHash *h);

typedef enum TwoDimKind
{
	TWO_DIM_INNER = 0,
	TWO_DIM_SPINE_LEFT = 1,
	TWO_DIM_LEFT = 2,
	TWO_DIM_SEMI = 3,
	TWO_DIM_ANTI = 4
} TwoDimKind;

/* the outer statement over the arms at UPPERREL_GROUP_AGG: the path of the node, or the refusal of the arm "two_level" */
extern void sift_agg_two_upper_paths(PlannerInfo *root, UpperRelationKind stage, RelOptInfo *input_rel, RelOptInfo *output_rel, void *extra);

extern PGDLLIMPORT const CustomScanMethods sift_agg_two_plan_methods;
extern List *sift_agg_two_input_states(const CustomScanState *node);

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

#endif
