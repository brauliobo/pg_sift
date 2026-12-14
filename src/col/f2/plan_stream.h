#ifndef SIFT_F2_PLAN_STREAM_H
#define SIFT_F2_PLAN_STREAM_H

#include "core/f2/par_part.h"

struct SiftStoreScan;
typedef void (*SiftPlanEmit) (void *, const SiftParPlan *);

typedef struct SiftPlanStream
{
	SiftPlanEmit emit;
	void	   *arg;
	MemoryContext caller;
	MemoryContext cx;
	Size		bytes, peak;
	uint32		cd_view_off;
	uint32		cdview_len;
} SiftPlanStream;

typedef void (*SiftPlanVisit) (void *, SiftPlanStream *, const SiftPartitionEntry *, const SiftPartTailView *, uint64, const SiftPartDesc *);

extern Size sift_f2_plan_window(void);
extern Size sift_f2_stream_parts(Relation rel, Snapshot snap, Size bytes, SiftPlanEmit emit, void *arg, SiftPlanVisit visit, void *state);
extern Size sift_f2_stream_parts_matching(Relation rel, Snapshot snap, Size bytes, SiftPlanEmit emit, void *arg,
										  SiftPlanPartMatch match, SiftPlanVisit visit, void *state);
extern void sift_f2_stream_ref(SiftPlanStream *stream, const SiftParPartRef *ref);
extern Size sift_f2_par_plan_stream(IndexScanDesc scan, Size bytes, SiftPlanEmit emit, void *arg);
extern Size sift_f2_store_par_stream(struct SiftStoreScan *scan, Size bytes, SiftPlanEmit emit, void *arg);

extern void sift_f2_store_morsel_stream(struct SiftStoreScan *s, bool (*lookup) (void *, uint64), void *arg);
extern void sift_f2_store_morsel_set_cdview(struct SiftStoreScan *s, SiftParCdViewRead read_fn, void *arg);

#endif
