/*
 * col/f2/cube/meta_refresh.h - Deletes, pair edits and refresh declarations for scope summary metadata.
 */
#ifndef SIFT_COL_SCOPE_META_REFRESH_H
#define SIFT_COL_SCOPE_META_REFRESH_H

typedef struct SiftScopeQueryNeeds
{
	bool		minmax;			/* the query reads a MIN or MAX */
	int32		month;			/* SIFT_SCOPE_NO_MONTH: all time */
	bool		distinct;		/* the query reads a COUNT(DISTINCT) of a declared set */
	bool		dim_bins;		/* the query reads histogram bin counts over a dim or rollup */
	bool		has_need;		/* when true, only measures/dims/maps in need are read */
	SiftScopeNeedMask need;
	bool		unfiltered_excl; /* true when reading Live+Excluded merged on SIFT_SMETA_DUAL_EXCL */
} SiftScopeQueryNeeds;

typedef struct SiftScopeDeltaStats
{
	uint64		dead_total;
	uint32		granule_scans;	/* granules of a level-1 node that was rebuilt from its granules, a scan of their live rows when they have dead rows */
	uint32		node_descents;
	uint32		subtracted;		/* granules whose few dead rows were taken out */
	uint32		surgical;		/* granules replaced alone: their cube out, their live rows in */
	bool		aborted;
	bool		clean;			/* no part has a deletion vector: the cube of the key was returned as it is */
} SiftScopeDeltaStats;

/* The cube of a key with the dead rows of the entity parts taken out, valid for the query's needs; false when the key has no live row in the month */
extern bool sift_scope_key_gross_cube(const SiftScopeMeta *m, const SiftScopeL2Root *r, const SiftScopeQueryNeeds *q, SiftScopeCubeAcc *out);
extern bool sift_scope_node_gross_cube(const SiftScopeMeta *m, const SiftScopeL1Node *n, const SiftScopeQueryNeeds *q, SiftScopeCubeAcc *out);
extern bool sift_scope_object_cube_live(const SiftScopeMeta *m, const SiftScopeL2Root *r, const SiftScopeQueryNeeds *q, const SiftScopeEntity *e, SiftScopeCubeAcc *out, SiftScopeDeltaStats *st);
extern bool sift_scope_cube_live(const SiftScopeMeta *m, const SiftScopeL2Root *r, const SiftScopeQueryNeeds *q, const SiftScopeEntity *e, SiftScopeCubeAcc *out, SiftScopeDeltaStats *st);
/* The months of a key as the object and the rows it lacks hold them: ascending, distinct, palloc'd; the count is returned */
extern uint32 sift_scope_months_live(const SiftScopeMeta *m, const SiftScopeL2Root *r, const SiftScopeEntity *e, int32 **months);

typedef enum SiftScopePatch { SIFT_PATCH_OK, SIFT_PATCH_RESCAN } SiftScopePatch;
typedef struct SiftScopeNewPart { uint64 part_gen; uint32 ngranules; uint64 part_id; uint32 phys_first; } SiftScopeNewPart;
typedef struct SiftScopePartSwap { const uint64 *old_gens; uint32 nold; const SiftScopeNewPart *added; uint32 nadded; } SiftScopePartSwap;

/* The cube of a key after pair edits: removed members taken out, added members put in (at most SIFT_SCOPE_PATCH_MEMBERS together) */
extern SiftScopePatch sift_scope_cube_patch(SiftScopeCubeAcc *acc, const SiftScopeQueryNeeds *q, const SiftScopeEntity *e, const int64 *added, uint32 nadded, const int64 *removed, uint32 nremoved);
/* acc less the cube sub of rows it holds; false when what is left may be wrong for the query (a minimum or maximum, a float sum, a distinct set the rows may have held) */
extern bool sift_scope_cube_take_out(SiftScopeCubeAcc *acc, const SiftScopeCubeAcc *sub, const SiftScopeQueryNeeds *q);
/* The medium path: the sum of the level-1 nodes of a key that hold none of the changed members; touched[i] marks the nodes that do */
extern void sift_scope_cube_untouched(const SiftScopeMeta *m, const SiftScopeL2Root *r, int32 month, const int64 *changed, uint32 nchanged, SiftScopeCubeAcc *out, bool *touched);
/* A member that is in several of the queried keys is counted once: takes out (mult - 1) copies of its cube */
extern SiftScopePatch sift_scope_cube_dedupe(SiftScopeCubeAcc *acc, const SiftScopeQueryNeeds *q, const SiftScopeEntity *e, const int64 *members, const uint32 *mult, uint32 n);

/* The refresh of the keys whose pairs changed (dirty, ascending; pm is the new pair map): a key with no changed member is copied in bytes; of a dirty key only the level-1 nodes holding changed members are built again; unused level-0 slices are dropped or renumbered */
extern void sift_scope_refresh_dirty(const SiftScopeMeta *old, const SiftScopeBuildSpec *spec, SiftScopePairMap *pm, const SiftScopeDirty *dirty, uint32 ndirty, const SiftScopeGranSource *src, StringInfo out, SiftScopeBuildStats *stats);

/* The refresh after a compaction: each ref to a retired part becomes a ref to the granules of the new parts; only nodes with a retired ref are built again, every other node is copied */
extern void sift_scope_refresh_parts(const SiftScopeMeta *old, const SiftScopeBuildSpec *spec, SiftScopePairMap *pm, const SiftScopePartSwap *swap, const SiftScopeGranSource *src, StringInfo out, SiftScopeBuildStats *stats);
/* A compaction and pair edits in one pass (sift_scope_refresh_parts): the nodes of a key with a retired ref or a changed member of dirty (ascending by key) are built again, every other node and key is copied as bytes */
extern void sift_scope_refresh_combined(const SiftScopeMeta *old, const SiftScopeBuildSpec *spec, SiftScopePairMap *pm, const SiftScopePartSwap *swap, const SiftScopeDirty *dirty, uint32 ndirty, const SiftScopeGranSource *src, StringInfo out, SiftScopeBuildStats *stats);

#endif							/* SIFT_COL_SCOPE_META_REFRESH_H */
