/*
 * agg/plan/date_shift.h - injective date-shift recognition for union collapse and post-reduction placement (agg/plan/date_shift.c).
 */
#ifndef SIFT_AGG_PLAN_DATE_SHIFT_H
#define SIFT_AGG_PLAN_DATE_SHIFT_H

#include "postgres.h"

#include "nodes/primnodes.h"

#include "agg/plan/int.h"

/* Recognize a pure-day constant shift of a DATE expression: d + k, k + d, d - k, or (d +/- interval 'N days')::date (month=0, time=0). */
extern bool sift_agg_union_date_shift_day(const Expr *expr, Expr **base_out, int32 *days_out);

/* Construct OpExpr date_pli(base, shift) returning DATEOID. */
extern Expr *sift_agg_make_date_pli(Expr *base, Expr *shift);

/*
 * Check whether all `narms` union arm expressions are pure-day constant shifts of one common DATE base.
 * If so, fills shifts[0..narms-1] with INT4 Const deltas and sets *base_out to the common base.
 */
extern bool sift_agg_union_day_shifts(Expr **exprs, int narms, Expr **shifts, Expr **base_out);

/*
 * Place an injective date-shift GROUP BY key after the day reduction when safe.
 * Returns true if compiled via underlying DATE base (and optional VALUES shift Var).
 */
extern bool sift_agg_place_date_shift_key(AggPlan *p, Expr *out, const List *group_exprs,
										  bool (*has_var)(const AggPlan *, const Expr *),
										  void (*add_var)(AggPlan *, Expr *));

#endif
