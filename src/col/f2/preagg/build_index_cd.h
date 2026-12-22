#ifndef SIFT_COL_F2_PREAGG_BUILD_INDEX_CD_H
#define SIFT_COL_F2_PREAGG_BUILD_INDEX_CD_H

#include "col/f2/derived/derived.h"
#include "col/f2/preagg/am.h"

extern void sift_preagg_write_payload(Relation index, SiftPartIn *in, SiftDerivedRecord *record,
									  SiftDerivedBuild *build);
extern char *sift_preagg_serialize_dv(const SiftDv *dv, uint32 *len);
extern bool sift_preagg_try_fold_cd_delta(Relation heap, Relation index, const SiftDerivedBase *base,
										  const SiftPreaggIndexSpec *spec, const SiftPartDesc *part,
										  uint32 part_id, SiftDerivedBuild *build);
extern bool sift_preagg_try_fold_dv_delta(Relation heap, Relation index, const SiftDerivedBase *base,
										  const SiftPreaggIndexSpec *spec, const SiftPartDesc *part,
										  uint32 part_id, SiftDerivedBuild *build);

#endif
