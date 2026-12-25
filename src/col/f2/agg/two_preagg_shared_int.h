#ifndef SIFT_TWO_PREAGG_SHARED_INT_H
#define SIFT_TWO_PREAGG_SHARED_INT_H

#include "col/f2/agg/two_preagg_int.h"
#include "col/f2/agg/rs_ffi.h"

struct TwoSharedScan
{
	TwoPreaggCtx *ctxs;
	int			narms;
	int			lead_idx;
	bool	   *active;
	bool	   *missed;
	bool	   *arm_bailed;
	bool	   *arm_uncovered;
	struct TwoGranSet **served;
	SiftTwoCoverage *cov;
	bool		deferred_stream;
	bool		allow_bail_all;
	bool		bailed_all;
	F2RsWholeGenSetHandle **whole_sets;
	F2RsSharedCacheHandle *caches;
	List	   *mvcc_cache;
	MemoryContext cache_cx;
	MemoryContext span_cx;
	SiftMemTracker part_mem;
	MemoryContext part_cx;
};

extern void two_preagg_shared_reset_cache(TwoSharedScan *sh);
extern void two_preagg_shared_flush_all(void *arg);
extern bool two_preagg_shared_arm_whole_done(const TwoSharedScan *sh, int i, uint64 gen);
extern void two_preagg_shared_arm_whole_add(TwoSharedScan *sh, int i, uint64 gen);

#endif
