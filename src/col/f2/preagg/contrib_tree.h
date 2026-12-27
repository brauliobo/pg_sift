#ifndef SIFT_PREAGG_CONTRIB_TREE_H
#define SIFT_PREAGG_CONTRIB_TREE_H

#include "col/f2/derived/derived.h"
#include "col/f2/preagg/v2.h"

typedef struct SiftPreaggStreamCaps
{
	uint32		summary_flags;
	uint32		meas_flags[SIFT_PREAGG_MAX_MEAS];
	uint32		bins_flags;
	uint32		distinct_flags;
	uint32		sketch_flags;
} SiftPreaggStreamCaps;

struct SiftPreaggIndexSpec;

#ifdef SIFT_TESTING
extern int	sift_test_fail_contrib_level;
extern int	sift_test_fail_relink_rewrite;
#endif

#endif							/* SIFT_PREAGG_CONTRIB_TREE_H */
