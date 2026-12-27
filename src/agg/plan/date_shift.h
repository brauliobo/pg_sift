/*
 * agg/plan/date_shift.h - injective date-shift recognition for union collapse and post-reduction placement (agg/plan/date_shift.c).
 */
#ifndef SIFT_AGG_PLAN_DATE_SHIFT_H
#define SIFT_AGG_PLAN_DATE_SHIFT_H

#include "postgres.h"

#include "nodes/primnodes.h"

#include "agg/plan/int.h"

/*
 * Place an injective date-shift GROUP BY key after the day reduction when safe.
 * Returns true if compiled via underlying DATE base (and optional VALUES shift Var).
 */
extern bool sift_agg_place_date_shift_key(AggPlan *p, Expr *out, const List *group_exprs,
										  bool (*has_var)(const AggPlan *, const Expr *),
										  void (*add_var)(AggPlan *, Expr *));

#endif
