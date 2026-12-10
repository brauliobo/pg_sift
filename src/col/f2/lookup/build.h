#ifndef SIFT_DERIVED_LIST_BUILD_H
#define SIFT_DERIVED_LIST_BUILD_H

#include "col/api/journal.h"
#include "col/f2/lookup/decl.h"
#include "col/f2/lookup/sec.h"
#include "col/f2/preagg/v2.h"
#include "col/granule/granule.h"

typedef struct SiftDerivedListBuild SiftDerivedListBuild;
typedef struct SiftDerivedListCache SiftDerivedListCache;

typedef struct SiftDerivedListStamps
{
	Oid			journal[2];
	SiftConnStamp stamp[2];
} SiftDerivedListStamps;

typedef struct SiftDerivedListBuildView
{
	Snapshot	snapshot;
	SiftDerivedListStamps stamps;
	SiftDerivedListHdr header;
	char	   *where;
	MemoryContext cx;
	SiftDerivedListCache *cache;
	bool		owns_snapshot;
	bool		cache_failed;
} SiftDerivedListBuildView;

extern SiftDerivedListBuildView sift_derived_list_prepare(Relation index);
extern void sift_derived_list_view_end(SiftDerivedListBuildView *view);
extern SiftDerivedListBuild *sift_derived_list_begin(Relation index, int ncols, const struct SiftPreaggDecl *decl, SiftDerivedListBuildView *view, const uint8 *int_card, const SiftRows *rows);
extern SiftDerivedListBuild *sift_derived_list_begin_on(const SiftListLookupSource *source, int ncols, const SiftPreaggPlan *plan, uint32 ng);
extern SiftDerivedListBuild *sift_derived_list_begin_on_view(const SiftListLookupSource *source, int ncols, const SiftPreaggPlan *plan, uint32 ng,
															SiftDerivedListBuildView *view, bool bypass_only);
extern void sift_derived_list_use_cubes(SiftDerivedListBuild *b, const SiftPreaggPart *pp);
extern bool sift_derived_list_matches_view(const SiftDerivedListPart *part, const SiftDerivedListBuildView *view);
extern void sift_derived_list_add(SiftDerivedListBuild *b, uint32 g, const SiftColIn *cols, int nrows, const SiftDictEnc *const *dicts, uint64 bytes, const bool *selected);
extern void *sift_derived_list_finish(SiftDerivedListBuild *b, uint32 ng, uint64 *len);
extern void sift_derived_list_abort(SiftDerivedListBuild *b);

extern SiftDerivedListBuildView sift_derived_list_prepare_on(const SiftListLookupSource *source);
extern SiftDerivedListBuild *sift_derived_list_begin_granule(const SiftListLookupSource *source, const SiftPreaggPlan *plan,
															uint64 cap, SiftDerivedListBuildView *view);

#ifdef SIFT_TESTING
extern int sift_test_derived_entity_batches;
#endif

#endif
