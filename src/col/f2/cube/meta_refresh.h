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

typedef enum SiftScopePatch { SIFT_PATCH_OK, SIFT_PATCH_RESCAN } SiftScopePatch;
typedef struct SiftScopeNewPart { uint64 part_gen; uint32 ngranules; uint64 part_id; uint32 phys_first; } SiftScopeNewPart;
typedef struct SiftScopePartSwap { const uint64 *old_gens; uint32 nold; const SiftScopeNewPart *added; uint32 nadded; } SiftScopePartSwap;

/* The refresh of the keys whose pairs changed (dirty, ascending; pm is the new pair map): a key with no changed member is copied in bytes; of a dirty key only the level-1 nodes holding changed members are built again; unused level-0 slices are dropped or renumbered */
extern void sift_scope_refresh_dirty(const SiftScopeMeta *old, const SiftScopeBuildSpec *spec, SiftScopePairMap *pm, const SiftScopeDirty *dirty, uint32 ndirty, const SiftScopeGranSource *src, StringInfo out, SiftScopeBuildStats *stats);

#endif							/* SIFT_COL_SCOPE_META_REFRESH_H */
