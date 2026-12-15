/*
 * col/f2/agg/preagg_scope.h - Common scope composition across scalar, map,
 * list, and lookup preaggregate binders:
 *   - Boolean inclusion for membership (IN / EXISTS / unit-weight scopes)
 *   - Exact multiplicity scaling for join scopes
 *   - Set semantics for COUNT(DISTINCT) (included once iff mult > 0)
 */
#ifndef SIFT_COL_F2_AGG_PREAGG_SCOPE_H
#define SIFT_COL_F2_AGG_PREAGG_SCOPE_H

#include "agg/acc.h"
#include "agg/engine.h"
#include "agg/scope/scope.h"
#include "col/f2/agg/preagg.h"
#include "col/f2/agg/preagg_source.h"
#include "col/f2/preagg/v2.h"

typedef enum SiftPreaggScopeMode
{
	SIFT_PSCOPE_NONE = 0,		/* unscoped query */
	SIFT_PSCOPE_MEMBERSHIP = 1,	/* Boolean inclusion: weight in {0, 1} */
	SIFT_PSCOPE_MULTIPLICITY = 2	/* exact join multiplicity: weight >= 0 */
} SiftPreaggScopeMode;

typedef struct SiftPreaggScopeBind
{
	SiftPreaggScopeMode mode;
	int			scope_dim;		/* dimension index in cube, -1 if unscoped */
	const SiftScopeWeights *weights;
} SiftPreaggScopeBind;

extern bool sift_agg_preagg_scope_bind(const SiftScopeWeights *weights,
									   const SiftF2GranOffer *o,
									   const SiftPreaggCubeDesc *cd,
									   int raw_leaf,
									   SiftPreaggScopeBind *out);
extern uint32 sift_agg_preagg_scope_cell_mult(const SiftPreaggScopeBind *sb,
											  const SiftPreaggCubeDesc *cd,
											  const SiftKeyDict *dicts,
											  const SiftPreaggGroupHdr *grp);
extern bool sift_agg_preagg_scope_scale_cell(const SiftPreaggScopeBind *sb,
											 const SiftAggSpec *spec,
											 AggAcc *acc, uint32 mult);

#endif							/* SIFT_COL_F2_AGG_PREAGG_SCOPE_H */
