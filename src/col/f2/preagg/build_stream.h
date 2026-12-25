#ifndef SIFT_PREAGG_BUILD_STREAM_H
#define SIFT_PREAGG_BUILD_STREAM_H

#include "col/f2/preagg/merge.h"

typedef struct SiftPreaggStream SiftPreaggStream;

extern int	sift_test_preagg_cancel_runs;

/*
 * runs: where the groups go as sorted runs once they hold half of budget->cap, to be merged into one part at the finish;
 * NULL keeps them in memory (dictionary images must see every code before the cells are encoded)
 */
extern SiftPreaggStream *sift_preagg_stream_begin(const SiftPreaggPlan *plan, SiftPreaggBudget *budget,
												  const SiftPreaggSectionOpener *runs);
extern bool sift_preagg_stream_add(SiftPreaggStream *stream, const SiftColIn *cols, int nrows,
								   const SiftDictEnc *const *dicts, const bool *selected, uint64 bytes);
extern void *sift_preagg_stream_finish(SiftPreaggStream *stream, const SiftDictEnc *const *images, uint64 *len);
extern const uint64 *sift_preagg_stream_cube_elems(const SiftPreaggStream *stream);
extern uint64 sift_preagg_stream_member_rows(const SiftPreaggStream *stream);

#endif
