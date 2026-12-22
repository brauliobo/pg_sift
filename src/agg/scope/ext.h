/*
 * agg/scope/ext.h - internal extensions for Track G OLAP summary coverage
 * (shared across agg/scope/{plan.c,plan_ext.c,window.c,dim_compose.c} and col/f2/agg/scope/).
 */
#ifndef SIFT_AGG_SCOPE_EXT_H
#define SIFT_AGG_SCOPE_EXT_H

#include "catalog/pg_type_d.h"

#include "agg/scope/scope.h"

#define SCOPE_TOPK_MAX_KEYS			64

/* Flag bit in ScopeSpec.bound_strat[i]: bound was unwrapped from session-TZ-dependent date_trunc(tstz) and requires UTC at runtime */
#define SCOPE_BOUND_UTC_ONLY		0x100

/* Encoded per-aggregate FILTER (WHERE <dim predicate>) in SiftAggCall.fclause (disjoint from SCOPE_FCLAUSE_ARR_FLAG 0x1000) */
#define SCOPE_FCLAUSE_DIM_EQ_STR	0x2000
#define SCOPE_FCLAUSE_DIM_EQ_INT	0x4000
#define SCOPE_FCLAUSE_DIM_NULL		0x6000
#define SCOPE_FCLAUSE_DIM_KEY_EX	0x8000
#define SCOPE_FCLAUSE_DIM_JOIN_FLT	0xA000
#define SCOPE_FCLAUSE_DIM_TAG_MASK	0xE000
#define SCOPE_FCLAUSE_DIM_DIM(fc)	((fc) & 0x7)
#define SCOPE_FCLAUSE_DIM_NEG(fc)	(((fc) >> 3) & 1)
#define SCOPE_FCLAUSE_DIM_IDX(fc)	(((fc) >> 16) & 0x7FFF)
#define SCOPE_FCLAUSE_DIM_MAKE(tag, dim, neg, idx) \
	((tag) | ((dim) & 0x7) | (((neg) & 1) << 3) | (((idx) & 0x7FFF) << 16))

typedef enum ScopeTimeGrain
{
	SCOPE_GRAIN_MONTH = 0,
	SCOPE_GRAIN_YEAR = 1,
	SCOPE_GRAIN_DAY = 2,
	SCOPE_GRAIN_QUARTER = 3,
	SCOPE_GRAIN_WEEK = 4
} ScopeTimeGrain;

/* ISO Monday-start week floor day_id (PG day_id 0 = 2000-01-01 = Saturday) */
static inline int32
sift_scope_week_day(int32 d)
{
	return d - (((d % 7) + 12) % 7);
}

/* window.c */
extern ScopeTimeGrain sift_agg_scope_expr_grain(const Node *e);
extern int	sift_agg_shift_ts_safe(int64 ts, Interval iv, int64 *out);
extern const Node *sift_agg_strip_period_interval(const Node *e, const ScopePlan *p, Interval *iv_out, const Var **iv_var_out, bool *neg_out, bool *shifted);
extern bool sift_agg_scope_windows_whole_units(const ScopePlan *p);
/* The value of the constant expression expr, run once, as a Const of the type, typmod and collation of like */
extern Const *sift_agg_scope_eval_const(Node *expr, const Node *like);

/* path.c */
extern int	sift_agg_scope_measure_col(ScopePlan *p, const Expr *arg, bool *is_f8_leaf);

/* plan_ext.c */
extern int	sift_agg_scope_measure_json(ScopePlan *p, const Expr *arg, bool *is_f8_leaf);
extern bool sift_agg_scope_check_dim_output_usage(PlannerInfo *root, Index relid, RelOptInfo *out, GroupPathExtraData *extra, AttrNumber pk_att, bool *used_out);
extern bool sift_agg_scope_compile_dim_join_filter(ScopePlan *p, const Node *filter, int *fclause_out);
extern bool sift_agg_scope_dim_rel_source_ok(PlannerInfo *root, RelOptInfo *drel, bool *is_union_all_out);
extern bool sift_agg_scope_dim_join_edge(PlannerInfo *root, RelOptInfo *fact, RelOptInfo *drel, bool *is_left_out, AttrNumber *pk_att, AttrNumber *fk_att, Oid *pk_type, Oid *pk_index_out, bool check_unique, bool need_fk);
extern bool sift_agg_scope_facts_joininfo_ok(PlannerInfo *root, RelOptInfo *fact, Relids dim_relids);
extern bool sift_agg_scope_expr_hashable_det(Node *g);
extern Node *sift_agg_scope_strip_nullingrels(Node *n);
extern Expr *sift_agg_scope_null_expr(PlannerInfo *root, Index relid, const Expr *e);
extern int	sift_agg_scope_dim_out_slot(ScopePlan *p, Node *n);
extern bool sift_agg_scope_add_dim_out_exprs(ScopePlan *p, RelOptInfo *out, GroupPathExtraData *extra);
extern int	sift_agg_scope_topk_dim_expr(ScopePlan *p, const Expr *e, bool *dim_needed);
extern void sift_agg_scope_topk_collect_quals(ScopePlan *p, const bool *dim_needed);
extern bool sift_agg_scope_topk_find_dims(ScopePlan *p, Relids brels, const PathTarget *target);

/*
 * dim_compose.c; sift_agg_scope_ec_equality: the class equates its members by the default btree equality of type under a deterministic collation, the bytes a key map compares;
 * sift_agg_scope_unique_col: a unique, immediate, total index of the column alone by an operator family of the class, so a join on it keeps a row of the other side at most once
 */
extern bool sift_agg_scope_ec_equality(const EquivalenceClass *ec, Oid type);
extern bool sift_agg_scope_unique_col(const RelOptInfo *rel, AttrNumber att, const EquivalenceClass *ec);
extern Oid	sift_agg_scope_unique_op_index(const RelOptInfo *rel, AttrNumber att, Oid opno);
extern bool sift_agg_scope_compile_dim_filter(ScopePlan *p, const Node *filter, int *fclause_out);
extern bool sift_agg_scope_compile_dim_out_group(ScopePlan *p, Node *g);
/* the layout dim a plain INT/BOOL/TEXT column or a shredded ->> TEXT leaf of the facts is (-1: none), and a filter on it */
extern int	sift_agg_scope_scalar_dim(const ScopePlan *p, const Node *n, SiftScopeLayoutDimKind *kind_out);
extern bool sift_agg_scope_add_dim_filter(ScopePlan *p, ScopeDimFilter flt);
extern int	sift_agg_scope_find_layout_dim(const ScopePlan *p, int col, int path, SiftScopeLayoutDimKind kind);

/* dim_set.c: dim = ANY(array) or dim <> ALL(array) of a value of the run, the array evaluated when the summary is read */
extern bool sift_agg_scope_compile_dim_set(ScopePlan *p, const ScalarArrayOpExpr *sa);

/* dim_compose.c */
extern bool sift_agg_scope_add_dim_rel(ScopePlan *p, RelOptInfo *drel, RelOptInfo *out, GroupPathExtraData *extra, Relids *dim_relids);

/* map_each.c: CROSS JOIN LATERAL jsonb_each(map) over complete SiftScopeMapMeasures */
extern bool sift_agg_scope_try_map_each(const SiftScopeOps *scope, PlannerInfo *root, RelOptInfo *input_rel,
										RelOptInfo *out, GroupPathExtraData *extra, const SiftScopeSemi *semi);
extern bool sift_agg_scope_map_each_prepare(ScopePlan *p);
extern bool sift_agg_scope_map_each_group(ScopePlan *p, Node *g);
extern int	sift_agg_scope_map_each_out_col(ScopePlan *p, Node *n);
extern bool sift_agg_scope_map_each_agg(ScopePlan *p, Aggref *written, Aggref *a, SiftAggCall *g);
extern bool sift_agg_scope_map_bin_filter(const ScopePlan *p, const Node *n, int *mask);
extern bool sift_agg_scope_map_each_finalize(ScopePlan *p);
/* list_cube.c: CROSS JOIN LATERAL jsonb_to_recordset over SEC_SCOPE_LIST_CUBE */
extern bool sift_agg_scope_try_list_cube(const SiftScopeOps *scope, PlannerInfo *root, RelOptInfo *input_rel,
										 RelOptInfo *out, GroupPathExtraData *extra, const SiftScopeSemi *semi);
extern bool sift_agg_scope_list_cube_prepare(ScopePlan *p);
extern bool sift_agg_scope_list_cube_group(ScopePlan *p, Node *g, int *slot_out);
extern int	sift_agg_scope_list_cube_out_col(ScopePlan *p, const Node *n);
extern bool sift_agg_scope_list_cube_agg(ScopePlan *p, Aggref *written, Aggref *a, SiftAggCall *g);
extern bool sift_agg_scope_list_cube_finalize(ScopePlan *p);
/* bin_band.c: GROUP BY CASE score-band histogram over stored bin_n[5] */
extern bool sift_agg_scope_compile_bin_qual(ScopePlan *p, const Expr *clause);
extern bool sift_agg_scope_compile_bin_band(ScopePlan *p, Node *g);
extern bool sift_agg_scope_finalize_bin_bands(ScopePlan *p);
extern bool sift_agg_scope_compile_member_rollup(ScopePlan *p, List *tlist);
extern bool sift_agg_scope_map_rel_fn(PlannerInfo *root, const RelOptInfo *rel, const ScopePlan *p,
									  bool allow_join, int *col_out, bool *is_text_out);
extern const Var *sift_agg_scope_map_arg_chain(const Node *e, List **path_out);
extern bool sift_agg_scope_mentions_rel(Node *n, Index relid);
extern bool sift_agg_scope_fn_rel_path(PlannerInfo *root, const RelOptInfo *rel, const ScopePlan *p,
									   bool allow_join, bool want_recordset, int *col_out, bool *is_text_out,
									   List **path_out, const RangeTblFunction **rtf_out);
extern bool sift_agg_scope_fn_rel_isolated(PlannerInfo *root, const RelOptInfo *fn_rel, Relids all_rels);
extern char *sift_agg_scope_expected_path(const SiftColSchema *cs, int att, const List *path, const char *suffix);

/* The value of a constant of float4, float8, int2, int4 or int8 as a double: false for a NULL, another type, or an int8 out of the exact range of a double */
extern bool sift_agg_scope_const_double(const Const *c, double *out);
/* Whether two lists of constants, of the same types pairwise, are equal by the = of each type (by their bytes for a type with none) */
extern bool sift_agg_scope_const_lists_equal(const List *a, const List *b);

#endif							/* SIFT_AGG_SCOPE_EXT_H */
