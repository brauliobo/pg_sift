#ifndef SIFT_PREAGG_BUILD_READ_H
#define SIFT_PREAGG_BUILD_READ_H

#include "col/f2/preagg/am.h"
#include "col/f2/preagg/cd_stamp.h"
#include "col/f2/preagg/image.h"

typedef struct SiftPreaggPartInput
{
	const SiftDerivedBase *base;
	const SiftPart *part;
	const SiftColRemap *remap;
	const SiftDerivedPredicate *predicate;
	const SiftDv *dv;
	SiftColDeltaPartMap *cd_map;
	Bitmapset  *local_dicts;
} SiftPreaggPartInput;

extern void sift_preagg_want_predicate(const SiftPreaggPartInput *input, bool *want);
extern bool *sift_preagg_physical_columns(const SiftPreaggPartInput *input, const bool *want);
extern bool sift_preagg_dv_granule_newly_dead(const SiftDv *prior_dv, uint32 prior_slot,
											  const SiftDv *cur_dv, uint32 g, uint16 nrows,
											  uint16 *diff_buf, uint16 *ndiff_out);
extern bool sift_preagg_dv_diff_excluded(const SiftPreaggPartInput *input, const SiftGranuleDesc *gd, uint32 g,
										 const SiftDv *prior_dv, uint32 prior_slot, const SiftDv *cur_dv,
										 const bool *pred_want, const bool *pred_phys, MemoryContext gran_cx);
extern bool sift_preagg_read_granule(const SiftPreaggPartInput *input, const SiftPreaggIndexSpec *spec,
									 uint32 g, const SiftGranuleDesc *gd, const bool *want,
									 const bool *phys_want, const bool *pred_want, const bool *pred_phys,
									 const SiftDictEnc *const *dicts, SiftPreaggImage *images,
									 SiftColIn *cols, const bool **selection, int *nrows_out);

struct SiftDerivedListBuild;
struct SiftPreaggStream;
extern bool sift_preagg_add_granule(SiftPreaggBuild *pa, struct SiftPreaggStream *stream, struct SiftDerivedListBuild *lookup, uint32 g, uint32 slot, const SiftGranuleDesc *gd,
									const SiftPreaggPartInput *input, const SiftPreaggIndexSpec *spec, const bool *want,
									const bool *phys_want, const bool *pred_want, const bool *pred_phys,
									const SiftDictEnc *const *dicts, SiftPreaggImage *images);

#endif
