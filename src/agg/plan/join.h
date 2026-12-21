/*
 * agg/plan/join.h - star/dimension join and equivalence-class planner helpers for Sift Aggregate.
 */
#ifndef SIFT_AGG_PLAN_JOIN_H
#define SIFT_AGG_PLAN_JOIN_H

#include "postgres.h"

#include "nodes/pathnodes.h"

#include "agg/engine.h"
#include "agg/ext.h"

struct AggPlan;

/* The base relations of a join relation: its relids without the joins of the query */
extern Relids sift_agg_plan_base_relids(PlannerInfo *root, RelOptInfo *rel);
/* The path of a join: child_paths are the plans of the dimensions, whose cost and that of the join come on top of the scan's */
extern void sift_agg_add_join_path(struct AggPlan *p, List *group_exprs, List *having, List *child_paths, Cost extra_startup, Cost extra_total, double pg_rows);
extern double sift_agg_reported_groups(const struct AggPlan *p, List *group_exprs, double groups);
extern double sift_agg_sets_groups(const struct AggPlan *p, List *group_exprs, double rows, bool use_card);

/* The columns the planners of joins answer for plan.c: false when the expression is not one of theirs */
extern bool sift_agg_star_column(struct AggPlan *p, const Expr *e, SiftAggCol *out);
extern bool sift_agg_star_joined_col(struct AggPlan *p, Expr *e, bool key, SiftAggCol *out);
extern Path *sift_agg_dim_project_pexprs(struct AggPlan *p, int d, RelOptInfo *dim_rel, Path *child);

typedef struct SiftAggCompileSnap
{
	int			nderive;
	bool		derive_raises;
	int			nfcols;
	int			nfilters;
	int			nfreg;
	int			npgexpr;
	int			njmembers;
	int			njexpr;
	bool		jexpr_row;
	int			nrcol;
	SiftAggXElem elem;
	int			elem_nnames;
	int			nstreams;
	SiftAggXElem streams[SIFT_AGG_XSTREAMS - 1];
	int			stream_nnames[SIFT_AGG_XSTREAMS - 1];
	int			npay[SIFT_STAR_MAX_DIMS];
	int			jexpr_last_order;
	bool		jexpr_unordered;
	bool		heap_rows;
} SiftAggCompileSnap;

extern SiftAggCompileSnap sift_agg_compile_snap(const struct AggPlan *p);
extern void sift_agg_compile_restore(struct AggPlan *p, const SiftAggCompileSnap *s);
static inline bool
sift_agg_compile_fail(struct AggPlan *p, const SiftAggCompileSnap *s)
{
	sift_agg_compile_restore(p, s);
	return false;
}
extern int	sift_agg_group_key_resno(const PlannerInfo *root, int idx);
/* the class equates expressions of the query: a sort key (GROUP BY, ORDER BY) is a class of its one expression, which joins nothing */
extern bool sift_agg_ec_equates(const EquivalenceClass *ec);
extern bool sift_agg_std_ec_ops(const EquivalenceClass *ec);
/* The pieces of the planner of a star join that the planner of the other joins (agg/join/plan.h) reuses */
extern bool sift_agg_date_ts_pair(Oid a, Oid b);
extern bool sift_agg_key_types_agree(Oid ftype, Oid dtype, Oid inputcollid);
extern bool sift_agg_key_type_ok(Oid typid);
extern bool sift_agg_in_target(const RelOptInfo *rel, const Var *v);
extern bool sift_agg_dim_rel_readable_lim(PlannerInfo *root, RelOptInfo *rel, bool *limited);
extern double sift_agg_dim_hash_bytes(const RelOptInfo *rel);
extern double sift_agg_dim_dense_bytes(PlannerInfo *root, const RelOptInfo *rel, SiftAggJoinMode mode,
									   int nkeys, const Var *dvar, Oid ftype, uint64 budget,
									   double *span_out, bool *sparse_out);
extern bool sift_agg_dim_rel_readable(PlannerInfo *root, RelOptInfo *rel);
extern bool sift_agg_dim_rel_ok(PlannerInfo *root, RelOptInfo *rel, int ndims);
extern bool sift_agg_dim_rel_passes(PlannerInfo *root, RelOptInfo *rel, int ndims, SiftAggJoinMode mode, bool on_pairs);
extern bool sift_agg_join_for_clauses(PlannerInfo *root, Relids base, bool (*fn) (RestrictInfo *ri, void *arg), void *arg);
extern const OpExpr *sift_agg_join_key_op(const RestrictInfo *ri, bool *null_safe);
extern void sift_agg_join_key_prune_one(struct AggPlan *p, const Var *fvar, RelOptInfo *dim_rel, const Var *dvar);
extern double sift_agg_join_charge_and_lift(const RelOptInfo *fact, RelOptInfo *output_rel, double guess, double skew, double input_rows, double *charge);
extern void sift_agg_join_add_result(struct AggPlan *p, uint32 topk, GroupPathExtraData *extra, List *group_exprs, List *children, Cost startup, Cost total, double input_rows);
extern void sift_agg_star_upper_paths(PlannerInfo *root, RelOptInfo *input_rel, RelOptInfo *output_rel, GroupPathExtraData *extra, List *group_exprs, double *charge, Relids cut);
extern void sift_agg_star_rows_paths(PlannerInfo *root, RelOptInfo *input_rel, RelOptInfo *output_rel, uint32 k, Relids cut);

#endif							/* SIFT_AGG_PLAN_JOIN_H */
