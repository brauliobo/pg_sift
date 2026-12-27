#ifndef SIFT_AGG_TWO_FFI_H
#define SIFT_AGG_TWO_FFI_H

#include "postgres.h"
#include "executor/tuptable.h"
#include "nodes/execnodes.h"
#include "nodes/extensible.h"
#include "nodes/pathnodes.h"
#include "utils/snapshot.h"
#include "agg/accumulator.h"
#include "agg/engine.h"
#include "utils/tuplesort.h"
#include "agg/ext.h"
#include "agg/planning.h"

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

typedef struct TwoState
{
	CustomScanState css;
	SiftAggSpec *spec;
	List	   *inputs;
	List	   *labels;
	List	   *sort;
	List	   *dims;			/* packed dims list (dims_list, post_quals), NIL for none */
	int			ndims;
	int		   *dim_kind;
	int		   *dim_off;
	int		   *dim_ncols;
	TupleTableSlot *dim_slot;	/* combined virtual slot for all dims when ndims >= 2 || dim_kind[0] == TWO_DIM_LEFT */
	ExprState  *post;			/* the WHERE above a LEFT JOIN to the dims, tested on each joined row (NULL: none) */
	ExprContext *post_cx;
	ExprContext *fold_cx;		/* the inputs of the fold, and the keys of the dim hashes: made once, every run of a rescan uses them */
	ExprContext *hash_cx;
	List	   *arms;			/* the PlanState of each arm, which are not the node's custom_ps: EXPLAIN shows no node of them; the dims' are */
	MemoryContext gcx;
	SiftAggGroup *group;
	SiftAggGroup **arm_groups;
	int			n_arm_groups;
	int			arm_group_at;
	struct SiftAggPgExpr ***jexpr_cache;
	Tuplesortstate *sorted;		/* the groups in the order of the GROUP BY, when the plan asks for it */
	TupleTableSlot *sorted_slot;
	int			id_attno;
	Bitmapset  *disjoint_arms;
	Bitmapset  *stored_arms;
	int			disjoint_folds;
	List	   *arm_id_attnos;
	uint64		cells;
	uint64		preagg_grans;
	int			stored_preagg_arms;
	int			streamed;
	uint64		stream_parallel_batches;
	uint64		inner_peak_bytes;
	uint64		inner_budget_bytes;
	uint64		inner_spill_count;
	uint64		inner_spill_bytes;
	uint64		inner_spill_parts;
	bool		scope_served;
	bool		scope_dirty;
	bool		ran;
	const char *fallback_reason;
} TwoState;

struct SiftTwoExtPlan;
static inline int
sift_two_arm_id_attno(const TwoState *st, int a)
{
	return a >= 0 && a < list_length(st->arm_id_attnos) ? list_nth_int(st->arm_id_attnos, a) : 0;
}
extern void sift_two_bind_plan_hash(const TwoState *st, int a, TwoHash *hash, struct SiftTwoExtPlan *plan);
struct SiftAggState;
extern bool sift_two_arm_star_open(struct SiftAggState *ist, const struct SiftTwoExtPlan *plan);
extern TwoFold *sift_two_open_fold(TwoState *st);

typedef struct TwoArm
{
	RelOptInfo *rel;			/* the sub-select of the arm in the outer statement */
	PlannerInfo *sub;
	List	   *cols;			/* of each column of the outer FROM item, the expression of the arm's target list it is */
	List	   *id;				/* the group expression of the arm that is the unique row id */
	Path	   *path;			/* the subquery scan of the arm over its Sift Aggregate path, whose tuple is a cell */
} TwoArm;

/* One outer dimension relation (or combined preserved spine) joined to the arms */
typedef struct TwoDim
{
	RelOptInfo *rel;			/* base rel or JoinRel of this outer dimension */
	Relids		rels;			/* base relids contained in this dimension */
	Path	   *path;
	TwoDimKind	kind;
	List	   *cell_keys;		/* the expressions of the arms / earlier dims of the equalities */
	List	   *spine_keys;		/* ... and those of this dimension */
	List	   *ops;			/* the equality operator of each, its left operand the cell's */
	List	   *colls;
	List	   *null_safe;		/* IS NOT DISTINCT FROM: a NULL equals a NULL */
	List	   *match_quals;	/* the other conditions of this join: a cell and a dim row match when they hold */
} TwoDim;

typedef struct TwoPlan
{
	PlannerInfo *root;
	RelOptInfo *input;			/* the input of the outer aggregate: the FROM item, or its join to the outer dims */
	RelOptInfo *rel;			/* the FROM item of the arms */
	Index		srti;
	int			ndims;
	TwoDim	   *dim;
	List	   *post_quals;		/* the WHERE above LEFT JOINs: tested on each joined row */
	int			ncols;
	int			narms;
	int			arm_capacity;
	TwoArm	   *arm;
	SiftAggSpec *spec;			/* the outer aggregate: its columns are the inputs */
	List	   *inputs;			/* the expression of each input over the columns of the FROM item */
	List	   *dist_bases;		/* non-volatile base expressions of fusable COUNT(DISTINCT) calls */
	List	   *scan_tlist;		/* the keys, then the aggregates */
	List	   *group_exprs;
	bool		sorted;			/* the groups can leave in the order of the GROUP BY / ORDER BY */
	List	   *sort;			/* of each sort key: its column of the group tuple, sort operator, collation and nulls_first */
	List	   *sort_clauses;	/* SortGroupClause list matching sort (for pathkeys) */
	AggRefusal	why_code;		/* refusal code paired with why */
	char	   *why;			/* the first reason the statement is no two-level aggregate */
	bool		candidate;		/* an arm is a Sift Aggregate scan: a refusal of the arms is worth reporting (a statement whose arms the scan does not answer names none) */
} TwoPlan;

#endif	/* SIFT_AGG_TWO_FFI_H */
