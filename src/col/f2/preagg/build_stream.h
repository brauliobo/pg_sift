#ifndef SIFT_PREAGG_BUILD_STREAM_H
#define SIFT_PREAGG_BUILD_STREAM_H

#include "col/f2/preagg/v2.h"

typedef struct SiftPreaggStream SiftPreaggStream;

extern SiftPreaggStream *sift_preagg_stream_begin(const SiftPreaggPlan *plan, SiftPreaggBudget *budget);
extern bool sift_preagg_stream_add(SiftPreaggStream *stream, const SiftColIn *cols, int nrows,
								   const SiftDictEnc *const *dicts, const bool *selected, uint64 bytes);
extern void *sift_preagg_stream_finish(SiftPreaggStream *stream, const SiftDictEnc *const *images, uint64 *len);

#endif
