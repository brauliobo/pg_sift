#ifndef SIFT_DERIVED_LIST_BUILD_H
#define SIFT_DERIVED_LIST_BUILD_H

#include "col/api/journal.h"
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
	MemoryContext cx;
	SiftDerivedListCache *cache;
	bool		owns_snapshot;
	bool		cache_failed;
} SiftDerivedListBuildView;

extern SiftDerivedListBuildView sift_derived_list_prepare(Relation index);
extern void sift_derived_list_view_end(SiftDerivedListBuildView *view);
extern SiftDerivedListBuild *sift_derived_list_begin(Relation index, int ncols, const struct SiftPreaggDecl *decl, SiftDerivedListBuildView *view, const uint8 *int_card, const SiftRows *rows);
extern void sift_derived_list_add(SiftDerivedListBuild *b, uint32 g, const SiftColIn *cols, int nrows, const SiftDictEnc *const *dicts, uint64 bytes);
extern void *sift_derived_list_finish(SiftDerivedListBuild *b, uint32 ng, uint64 *len);
extern void sift_derived_list_abort(SiftDerivedListBuild *b);

#ifdef SIFT_TESTING
extern int sift_test_derived_entity_batches;
#endif

#endif
