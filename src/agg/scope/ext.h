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
typedef enum ScopeTimeGrain
{
	SCOPE_GRAIN_MONTH = 0,
	SCOPE_GRAIN_YEAR = 1,
	SCOPE_GRAIN_DAY = 2,
	SCOPE_GRAIN_QUARTER = 3,
	SCOPE_GRAIN_WEEK = 4
} ScopeTimeGrain;

/* window.c */
extern ScopeTimeGrain sift_agg_scope_expr_grain(const Node *e);
extern int	sift_agg_shift_ts_safe(int64 ts, Interval iv, int64 *out);

/* the layout dim a plain INT/BOOL/TEXT column or a shredded ->> TEXT leaf of the facts is (-1: none), and a filter on it */
extern int	sift_agg_scope_scalar_dim(const ScopePlan *p, const Node *n, SiftScopeLayoutDimKind *kind_out);
extern bool sift_agg_scope_add_dim_filter(ScopePlan *p, ScopeDimFilter flt);

/* Whether two lists of constants, of the same types pairwise, are equal by the = of each type (by their bytes for a type with none) */
extern bool sift_agg_scope_const_lists_equal(const List *a, const List *b);

#endif							/* SIFT_AGG_SCOPE_EXT_H */
