#ifndef SIFT_DERIVED_LIST_BUILD_H
#define SIFT_DERIVED_LIST_BUILD_H

#include "col/api/journal.h"
#include "col/f2/lookup/decl.h"
#include "col/f2/lookup/sec.h"
#include "col/f2/preagg/v2.h"
#include "col/granule/granule.h"

struct SiftJournalVerdict;
typedef struct SiftDerivedListBuild SiftDerivedListBuild;
typedef struct SiftDerivedListCache SiftDerivedListCache;
typedef struct SiftDerivedLookupProbe SiftDerivedLookupProbe;

typedef struct SiftDerivedListStamps
{
	Oid			journal[2];
	Oid			entity;
	SiftConnStamp stamp[2];
} SiftDerivedListStamps;

typedef struct SiftDerivedListBuildView
{
	SiftLookupStatus status;
	Snapshot	snapshot;
	SiftDerivedListStamps stamps;
	const SiftDerivedLookupProbe *probe;
	Size		probe_bytes;
	SiftDerivedListHdr header;
	char	   *where;
	MemoryContext cx;
	SiftDerivedListCache *cache;
	bool		owns_snapshot;
	bool		cache_failed;
} SiftDerivedListBuildView;

extern SiftDerivedListBuildView sift_derived_list_prepare(Relation index);
extern void sift_derived_list_view_end(SiftDerivedListBuildView *view);
extern Size sift_derived_list_view_pack_size(const SiftDerivedListBuildView *view);
extern void sift_derived_list_view_pack(const SiftDerivedListBuildView *view, void *buf);
extern SiftDerivedListBuildView *sift_derived_list_view_unpack(const void *buf, Size len, Snapshot snapshot, MemoryContext cx);
extern SiftDerivedListBuild *sift_derived_list_begin(Relation index, int ncols, const struct SiftPreaggDecl *decl, SiftDerivedListBuildView *view, const uint8 *int_card, const SiftRows *rows);
extern SiftDerivedListCache *sift_derived_list_view_cache(const SiftListLookupSource *source, int ncols,
														   SiftDerivedListBuildView *view);
extern SiftDerivedListBuild *sift_derived_list_begin_on_view(const SiftListLookupSource *source, const SiftPreaggPlan *plan, uint32 ng,
															SiftDerivedListBuildView *view, bool track_granules, bool emit_raw_cube, uint64 cap);
extern bool sift_derived_list_stamps_current(struct SiftJournalVerdict *verdict, const SiftDerivedListPart *lookup, Snapshot snap);
extern bool sift_derived_list_build_granule_current(SiftDerivedListBuild *b, const SiftDerivedListPart *src, uint32 g);
extern uint8 *sift_derived_list_stale_slots(const SiftListLookupSource *source, int ncols,
											SiftDerivedListBuildView *view, const SiftDerivedListPart *src,
											struct SiftJournalVerdict *verdict);
extern uint64 sift_derived_list_used(const SiftDerivedListBuild *b);
extern bool sift_derived_list_remap_granule(SiftDerivedListBuild *b, const SiftDerivedListPart *src,
											uint32 g, uint32 slot, const SiftGranuleDesc *gd);
extern bool sift_derived_list_copy_granule_remap(SiftDerivedListBuild *b, const SiftDerivedListPart *src, const char *section,
												 uint32 g, uint32 slot, const SiftGranuleDesc *gd,
												 const uint32 *const *base_codes, bool recompute_routes);
extern void sift_derived_list_use_cubes(SiftDerivedListBuild *b, const SiftPreaggPart *pp);
extern bool sift_derived_list_matches_plan(const SiftDerivedListPart *src, const SiftPreaggPlan *plan, int base_ncols);
extern bool sift_derived_list_matches_view(const SiftDerivedListPart *part, const SiftDerivedListBuildView *view);
extern void sift_derived_list_skip_granule(SiftDerivedListBuild *b, uint32 g);
extern bool sift_derived_list_add(SiftDerivedListBuild *b, uint32 g, const SiftColIn *cols, int nrows, const SiftDictEnc *const *dicts, uint64 bytes, const bool *selected);
extern void sift_derived_list_set_deps_out(SiftDerivedListBuild *b, SiftSecInput *deps_sec, SiftSecInput *raw_sec, bool *deps_has_refs);
extern void *sift_derived_list_finish(SiftDerivedListBuild *b, uint32 ng, const SiftDictEnc *const *images, uint64 *len);
extern void sift_derived_list_abort(SiftDerivedListBuild *b);

extern SiftDerivedListBuildView sift_derived_list_prepare_on(const SiftListLookupSource *source, bool defer_busy);

#ifdef SIFT_TESTING
extern int sift_test_derived_entity_batches;
extern PGDLLIMPORT bool sift_test_lookup_reverse_dims;
extern void sift_test_lookup_reverse_cubes(SiftPreaggBuild *pa, uint32 ng);
#endif

#endif
