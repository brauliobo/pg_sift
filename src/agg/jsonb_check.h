/*
 * agg/jsonb_check.h - proof of non-raising JSONB casts from table constraints or runtime-checked paths.
 */
#ifndef SIFT_AGG_JSONB_CHECK_H
#define SIFT_AGG_JSONB_CHECK_H

#include "agg/plan/int.h"

/*
 * True for a numeric leaf rechecked at execution or a float leaf with a validated CHECK and no unheld exceptions.
 */
extern bool sift_agg_json_check_safe(const AggPlan *p, const SiftAggCol *c);
extern bool sift_agg_json_check_vatt_safe(const AggPlan *p, int attno);

extern Node *sift_agg_strip_safe_json_casts(AggPlan *p, Node *node);

/* Expected jsonb_typeof() result ("array" or "object") for a JSONB element SRF, or NULL for any other function. */
extern const char *sift_agg_jsonb_srf_want_type(Oid funcid);
/* True when a validated, enforced, inherited-safe CHECK constraint on fact guarantees expr is NULL or has jsonb_typeof() = want_type. */
extern bool sift_agg_jsonb_expr_typeof_checked(PlannerInfo *root, const RelOptInfo *fact, Index fact_varno, const Expr *expr, const char *want_type);

#endif							/* SIFT_AGG_JSONB_CHECK_H */
