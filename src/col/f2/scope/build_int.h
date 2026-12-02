/*
 * col/f2/scope/build_int.h - what the build (build.c) and the refresh (refresh.c, prebuilt.c) of the summaries of a scope share: the object a summary is written to, the spec of a build, the
 * full build of one scope and the commit that publishes summaries.
 */
#ifndef SIFT_F2_SCOPE_BUILD_INT_H
#define SIFT_F2_SCOPE_BUILD_INT_H

#include "storage/buffile.h"

#include "col/f2/scope/chunk_tree.h"
#include "col/f2/scope/int.h"

/* The bytes of a summary object: in memory up to limit, in a temporary file past it */
typedef struct ScopeObjectOutput
{
	StringInfoData bytes;
	BufFile    *file;
	uint64		limit;
} ScopeObjectOutput;

typedef SiftManifestScopeRef (*ScopeBuilder) (Relation heap, Relation rel, SiftF2Store *store, const SiftF2ScopeCfg *base, const SiftManifestRead *mr, Snapshot snap);

/* The parts of the manifest against those a summary names: the named ones that are gone, the ones added since, and their rows */
typedef struct SiftF2PartDiff
{
	uint64	   *retired;
	uint32		nretired;
	SiftScopeNewPart *added;
	uint32		nadded;
	uint64		added_rows;
	uint64		kept_rows;
} SiftF2PartDiff;

/* How pressing a refresh of a summary is (ordered) */
typedef enum SiftScopeDue
{
	SIFT_SCOPE_FRESH,			/* the reads overlay what changed: a rewrite does not pay yet */
	SIFT_SCOPE_DUE,				/* worth a refresh at the tier of the kind */
	SIFT_SCOPE_URGENT			/* the reads lose the summary, or soon will: a refresh ahead of the rest */
} SiftScopeDue;

extern void sift_f2s_diff_parts(Relation rel, const SiftScopeMeta *old, const SiftManifestRead *mr, SiftF2PartDiff *d);
extern SiftScopeDue sift_f2s_due(const SiftF2PartDiff *d, uint32 changed_pairs);
/*
 * old patched with diff and the members of changed, or of the pairs that differ from then when then is not NULL, in one pass, written to a new part (*ref); of_old: the config with the maps
 * and measures old keeps. false when the changed members cannot be coded: the caller builds the summary again
 */
extern bool sift_f2s_refresh_write(Relation heap, Relation rel, SiftF2Store *store, const SiftF2ScopeCfg *of_old, const SiftManifestRead *mr, Snapshot snap,
								   SiftScopeMeta *old, const SiftF2PartDiff *diff, SiftConnKeys *changed, const SiftScopePairMap *then, SiftManifestScopeRef *ref);

extern void sift_f2s_obj_append(void *arg, const void *bytes, uint64 len);
extern void sift_f2s_obj_read(void *arg, uint64 off, uint64 len, void *dst);
extern uint64 sift_f2s_obj_limit(void);
/* The object packed into the part of a summary; old_ctree: the summary it replaces, whose chunks that did not change are copied as they are */
extern SiftManifestScopeRef sift_f2s_write_object(Relation rel, int ord, ScopeObjectOutput *obj, uint64 len, uint64 gen, uint32 nkeys, ScopeChunkReader *old_ctree, const bool *chunk_dirty);
extern void sift_f2s_spec_init(Relation rel, const SiftF2Store *store, const SiftF2ScopeCfg *sc, Snapshot snap, uint64 gen, SiftScopeBuildSpec *spec);
extern bool sift_f2s_buildable(Relation heap, Relation rel, SiftF2Store *store, const SiftF2ScopeCfg *cfg, const SiftManifestRead *mr, Snapshot snap);
extern SiftManifestScopeRef sift_f2s_build_one(Relation heap, Relation rel, SiftF2Store *store, const SiftF2ScopeCfg *base, const SiftManifestRead *mr, Snapshot snap);
/* one(...) in a memory context of its own: the reference to the part it wrote is all that stays */
extern SiftManifestScopeRef sift_f2s_build_scratch(ScopeBuilder one, Relation heap, Relation rel, SiftF2Store *store, const SiftF2ScopeCfg *base, const SiftManifestRead *mr, Snapshot snap);
extern void sift_f2s_commit_scopes(Relation rel, const SiftManifestRead *mr, SiftManifestScopeRef *refs, int nrefs);
/* The summary of a concurrent build, validated: the prebuilt one patched with what changed since the first pass, or built again */
extern SiftManifestScopeRef sift_f2s_validate_one(Relation heap, Relation rel, SiftF2Store *store, const SiftF2ScopeCfg *base, const SiftManifestRead *mr, Snapshot snap);

#endif							/* SIFT_F2_SCOPE_BUILD_INT_H */
