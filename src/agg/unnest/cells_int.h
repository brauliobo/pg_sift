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

static inline const Node *
sift_agg_cells_strip_relabel(const Node *n)
{
	while (n != NULL && IsA(n, RelabelType))
		n = (const Node *) ((const RelabelType *) n)->arg;
	return n;
}

extern int	sift_agg_cells_range_dim(const SiftAggExt *x);
extern bool sift_agg_cells_filter_dims(const SiftAggExt *x);
extern bool sift_agg_cells_vqual_ok(const SiftAggSpec *spec, int rdim);
extern bool sift_agg_cells_month_key_ok(const SiftAggSpec *spec, int key_idx);
extern bool sift_agg_cells_may_raise(const SiftAggSpec *spec);
extern bool sift_agg_cells_pgexpr_ok(const Node *e);
extern bool sift_agg_cells_attr_input_ok(const SiftAggCol *k);
extern bool sift_agg_cells_jexpr_inputs_ok(const SiftAggSpec *spec, const Expr *je, int ldim,
										   uint32 *lookup_mask_out, bool *reads_lookup_out);
extern bool sift_agg_cells_derive_inputs_ok(const SiftAggSpec *spec, int k, int ldim,
											uint32 *lookup_mask_out, bool *reads_lookup_out);
extern bool sift_agg_shifted_month_jexpr(const SiftAggSpec *spec, int jexpr_idx, int rdim,
										 int *date_rcol_out, int *iv_pay_out, Interval *const_iv_out);
extern bool sift_agg_month_expr_jexpr(const SiftAggSpec *spec, int jexpr_idx, int rdim,
									  bool check_iv_bound, SiftMonthUnit *unit_out,
									  int *date_rcol_out, int *iv_pay_out, Interval *const_iv_out);
extern bool sift_agg_month_unit_dst_ok(SiftMonthUnit unit, int32 d0, int32 d1, int32 target);
extern bool sift_agg_ldim_keys_unique(const SiftStarDim *dim);

#endif							/* SIFT_AGG_UNNEST_CELLS_INT_H */
