#ifndef SIFT_F2_DERIVED_COVERAGE_H
#define SIFT_F2_DERIVED_COVERAGE_H

#include <stdbool.h>
#include <stdint.h>

/*
 * Snapshot-bound coverage classification per logical contribution leaf
 * (granule, part, scope L1 node, or scope key slice) across derived
 * summaries (sift_preagg and sift_scope).
 */
typedef enum SiftDerivedCoverage
{
	SIFT_COV_DIRECT = 0,	/* Stored derived contribution is exact for snapshot S */
	SIFT_COV_CORRECT,		/* Stored derived contribution + bounded residual delta */
	SIFT_COV_REFOLD,		/* Stored derived leaf cannot be corrected; refold leaf alone */
	SIFT_COV_NEW,			/* Uncovered by derived summary (new part/slab/gen) */
	SIFT_COV_EXCLUDED		/* Pruned / empty for query; zero contribution */
} SiftDerivedCoverage;

typedef struct SiftDerivedLeafInput
{
	bool		pruned;			/* Excluded by predicate, span, keyset, or empty */
	bool		has_derived;	/* A valid derived summary record covers this leaf */
	bool		live_enabled;	/* Live residual-delta stitching is allowed */
	bool		has_prior_cd;	/* Derived record already folded column deltas */
	bool		cd_matches;		/* Current col-delta digest matches applied state */
	bool		prior_cd_ready;	/* Prior col-delta state at applied cut was recovered */
	bool		has_col_delta;	/* Snapshot sees relevant column-delta patches */
	bool		has_dv_delta;	/* Snapshot dead/pending/unseen differs from baseline */
	bool		baseline_valid;	/* Baseline DV (if any) is available and subset of live dead */
	bool		has_rel_edit;	/* Membership / lookup / pair edit affects this leaf */
	bool		delta_bounded;	/* Delta row/memory/operation budget within limits */
} SiftDerivedLeafInput;

static inline SiftDerivedCoverage
sift_derived_classify_leaf(const SiftDerivedLeafInput *in)
{
	if (in->pruned)
		return SIFT_COV_EXCLUDED;
	if (!in->has_derived)
		return SIFT_COV_NEW;
	if (!in->has_col_delta && !in->has_dv_delta && !in->has_rel_edit &&
		(!in->has_prior_cd || in->cd_matches))
		return SIFT_COV_DIRECT;
	if (!in->live_enabled || !in->baseline_valid || !in->delta_bounded)
		return SIFT_COV_REFOLD;
	if (in->has_prior_cd && (!in->cd_matches || in->has_dv_delta) && !in->prior_cd_ready)
		return SIFT_COV_REFOLD;
	return SIFT_COV_CORRECT;
}

#endif
