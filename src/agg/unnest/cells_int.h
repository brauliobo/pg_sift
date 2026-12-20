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
extern bool sift_agg_cells_agg_ok(const SiftAggSpec *spec, const SiftAggCall *a, bool allow_f2);
extern uint64 sift_agg_raw_elem_cols(const SiftAggSpec *spec, const SiftAggElemEval *eev);
extern bool sift_agg_cells_filter_dims(const SiftAggExt *x);
extern bool sift_agg_cells_vqual_ok(const SiftAggSpec *spec, int rdim);
extern bool sift_agg_cells_month_key_ok(const SiftAggSpec *spec, int key_idx);
extern bool sift_agg_cells_may_raise(const SiftAggSpec *spec);
extern bool sift_agg_cells_pgexpr_ok(const Node *e);
extern bool sift_agg_cells_attr_input_ok(const SiftAggCol *k);
extern bool sift_agg_cells_jexpr_inputs_ok(const SiftAggSpec *spec, const Expr *je, uint32 lookup_dims, uint32 *key_lookup_dims);
extern bool sift_agg_cells_derive_inputs_ok(const SiftAggSpec *spec, int k, uint32 lookup_dims, uint32 *key_lookup_dims);
extern bool sift_agg_month_expr_jexpr(const SiftAggSpec *spec, int jexpr_idx, int rdim,
									  bool check_iv_bound, SiftMonthUnit *unit_out,
									  int *date_rcol_out, int *iv_pay_out, Interval *const_iv_out);
extern bool sift_agg_ldim_keys_unique(const SiftStarDim *dim);
extern bool sift_agg_rdim_shift_interval(const SiftStarDim *dim, int pay, uint32 row, Interval *out);

#endif							/* SIFT_AGG_UNNEST_CELLS_INT_H */
