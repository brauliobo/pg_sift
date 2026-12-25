#ifndef SIFT_AGG_TWO_EXEC_INT_H
#define SIFT_AGG_TWO_EXEC_INT_H

#include "postgres.h"

#include "agg/two/fold.h"
#include "agg/two/hash.h"
#include "agg/two/int.h"
#include "utils/tuplesort.h"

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

extern void sift_two_fold_pair(TwoState *st, TwoFold *fold, TupleTableSlot *cell, TupleTableSlot *sp);
extern void sift_two_fold_unmatched(TwoState *st, TwoFold *fold, TwoHash *hash);
extern void sift_two_fold_hashed(TwoState *st, TwoFold *fold, TwoHash *hash);
extern void sift_two_fold_arms(TwoState *st, TwoFold *fold);
extern void sift_two_explain_routes(const TwoState *st, ExplainState *es);
extern void sift_two_explain_arms(const TwoState *st, ExplainState *es);
extern int	sift_two_partition_cohorts(const int *order, int nord, int narms, const Bitmapset *eligible,
									   CustomScanState **csss, struct SiftAggState **ists,
									   bool has_pair, int pair_a0, int pair_a1,
									   int *cohort_of, int *cohort_sz);
struct SiftTwoExtPlan;
struct SiftAggXDim;
extern bool sift_two_pair_rollup_ok(const SiftAggSpec *outer_spec, const struct SiftAggState *ist0,
									const struct SiftAggState *ist1, const struct SiftTwoExtPlan *p0,
									const struct SiftTwoExtPlan *p1, int sub_ecol);
static inline int
sift_two_arm_id_attno(const TwoState *st, int a)
{
	return a >= 0 && a < list_length(st->arm_id_attnos) ? list_nth_int(st->arm_id_attnos, a) : 0;
}
static inline void
sift_two_commit_arm_fold(TwoState *st, TwoFold *afold)
{
	st->cells += sift_two_fold_cells(afold);
	st->arm_groups[st->n_arm_groups++] = sift_two_fold_finish(afold);
}
extern void sift_two_bind_plan_hash(const TwoState *st, int a, TwoHash *hash, struct SiftTwoExtPlan *plan);
extern bool sift_two_xdim_keys_match(const struct SiftAggXDim *xd, const struct SiftAggXDim *yd, bool require_plain_attr);
extern bool sift_two_arm_star_open(struct SiftAggState *ist, const struct SiftTwoExtPlan *plan);
extern void sift_two_arm_star_close(struct SiftAggState *ist);
extern TwoFold *sift_two_open_fold(TwoState *st);
extern TwoFold *sift_two_drop_fold(TwoState *st);
extern void sift_two_note_inner_group(TwoState *st, const SiftAggGroup *g);
extern void sift_two_drain_inner_group(TwoState *st, SubqueryScanState *sub, CustomScanState *css, SiftAggGroup *igroup,
									   TwoHash *hash, TwoFold *fold);
extern void sift_two_run_preagg_cohorts(TwoState *st, EState *estate, const int *order, int nord, int narms,
										const Bitmapset *eligible, SubqueryScanState **subs, CustomScanState **csss,
										struct SiftAggState **ists, struct SiftTwoExtPlan *plans,
										bool has_pair, int pair_a0, int pair_a1,
										TwoHash *hash, TwoFold **fold_io,
										Bitmapset **shared_done_io, Bitmapset **shared_bailed_io);

#endif
