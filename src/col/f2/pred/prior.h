#ifndef SIFT_PRED_PRIOR_H
#define SIFT_PRED_PRIOR_H

#include "col/col.h"
#include "col/f2/portable.h"

typedef struct SiftPredPrior
{
	SiftPredShape shape;
	double		pass;
} SiftPredPrior;

static inline SiftPredPrior
sift_pred_prior(SiftColOp op)
{
	switch (op)
	{
		case SIFT_COLOP_EQ:
		case SIFT_COLOP_IN:
			return (SiftPredPrior) {SIFT_PS_EQ, op == SIFT_COLOP_EQ ? 0.1 : 0.2};
		case SIFT_COLOP_LT:
		case SIFT_COLOP_LE:
		case SIFT_COLOP_GT:
		case SIFT_COLOP_GE:
		case SIFT_COLOP_PREFIX:
			return (SiftPredPrior) {SIFT_PS_RANGE, op == SIFT_COLOP_PREFIX ? 0.2 : 0.5};
		case SIFT_COLOP_ISNULL:
			return (SiftPredPrior) {SIFT_PS_ISNULL, 0};
		case SIFT_COLOP_NOTNULL:
			return (SiftPredPrior) {SIFT_PS_NOTNULL, 0};
		case SIFT_COLOP_CONTAINS:
		case SIFT_COLOP_ICONTAINS:
		case SIFT_COLOP_SUFFIX:
			return (SiftPredPrior) {SIFT_PS_SUBSTRING, 0.2};
		case SIFT_COLOP_NE:
		case SIFT_COLOP_NOTIN:
			return (SiftPredPrior) {SIFT_PS_OTHER, 0.9};
		default:
			return (SiftPredPrior) {SIFT_PS_OTHER, 0.5};
	}
}

static inline void
sift_colop_prior(SiftColOp op, double unit, double null_pass, double *pass, double *cost)
{
	SiftPredPrior p = sift_pred_prior(op);
	bool		null_test = p.shape == SIFT_PS_ISNULL || p.shape == SIFT_PS_NOTNULL;

	*pass = null_test ? (p.shape == SIFT_PS_ISNULL ? null_pass : 1.0 - null_pass) : p.pass;
	*cost = null_test ? 0.1 : p.shape == SIFT_PS_SUBSTRING ? 15.0 : unit;
}

#endif
