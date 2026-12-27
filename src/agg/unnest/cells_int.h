/*
 * agg/unnest/cells_int.h - shared cell-eligibility helpers across agg/unnest/cells.c, cells_two.c, and month_shift.c.
 */
#ifndef SIFT_AGG_UNNEST_CELLS_INT_H
#define SIFT_AGG_UNNEST_CELLS_INT_H

#include "postgres.h"

#include "agg/engine.h"
#include "agg/ext.h"
#include "agg/star/star.h"
#include "agg/unnest/cells.h"

extern bool sift_agg_cells_pgexpr_ok(const Node *e);
extern bool sift_agg_month_expr_jexpr(const SiftAggSpec *spec, int jexpr_idx, int rdim,
									  bool check_iv_bound, SiftMonthUnit *unit_out,
									  int *date_rcol_out, int *iv_pay_out, Interval *const_iv_out);
extern bool sift_agg_rdim_shift_interval(const SiftStarDim *dim, int pay, uint32 row, Interval *out);

#endif							/* SIFT_AGG_UNNEST_CELLS_INT_H */
