#ifndef SIFT_COL_F2_PREAGG_MERGE_INDEX_INTERNAL_H
#define SIFT_COL_F2_PREAGG_MERGE_INDEX_INTERNAL_H

#include "col/f2/preagg/am.h"
#include "col/f2/derived/ledger_dir.h"

extern bool sift_preagg_global_merge(Relation index, const SiftPreaggIndexSpec *spec,
									 SiftDerivedBuild *build, const SiftDerivedRecord *prior,
									 const SiftPart *adjusted, int count, uint64 largest,
									 SiftDerivedRecord *record);

#endif
