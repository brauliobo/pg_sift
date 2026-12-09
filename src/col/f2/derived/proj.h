#ifndef SIFT_F2_DERIVED_PROJ_H
#define SIFT_F2_DERIVED_PROJ_H

#include "col/f2/derived/derived.h"
#include "col/f2/proj/proj.h"

typedef struct SiftDerivedBuild
{
	SiftDerivedLedger ledger;
	int         capacity;
	uint64      budget;
	uint64      base_rows_rescanned;
	SiftUncommittedGuard guard;
} SiftDerivedBuild;

typedef struct SiftDerivedSourcePart
{
	SiftPartDesc part;
	uint32      part_id;
} SiftDerivedSourcePart;

extern bool sift_derived_parallel_build(Relation heap, Relation index, const SiftDerivedBase *base, const IndexInfo *info,
										const SiftDerivedSourcePart *parts, int n, SiftDerivedBuild *build);
extern bool sift_derived_proj_orderable(Oid type, Oid collid);
extern bool sift_derived_proj_spec(Relation index, const SiftDerivedBase *base, const SiftProjColumns *cols, SiftProjSpec *spec, bool creating);
extern void sift_derived_append(SiftDerivedBuild *build, const SiftDerivedRecord *record);
extern void sift_derived_proj_build_part(Relation heap, Relation index, const SiftDerivedBase *base, const SiftProjSpec *spec,
										const SiftProjPartSpec *layout, const SiftPartDesc *part, uint32 part_id, SiftDerivedBuild *build);

#endif
