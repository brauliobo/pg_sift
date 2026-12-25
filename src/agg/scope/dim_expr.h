/*
 * agg/scope/dim_expr.h - planner matching and rewriting for derived expressions
 * over one or more scope dimension columns (`dim_expr.c`, called from `dim_compose.c`).
 */
#ifndef SIFT_AGG_SCOPE_DIM_EXPR_H
#define SIFT_AGG_SCOPE_DIM_EXPR_H

#include "agg/scope/scope.h"

extern bool sift_agg_scope_derived_dim_match(const ScopePlan *p, const Node *g, int *dim_out, uint32 *dim_mask_out);
extern Expr *sift_agg_scope_derived_dim_rewrite(const ScopePlan *p, const Expr *g);

#endif							/* SIFT_AGG_SCOPE_DIM_EXPR_H */
