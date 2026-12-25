/*
 * col/f2/cache.h - the partition directory and the part lists of an index of format major 2, parsed once per backend and kept under the budget of sift.backend_cache_kb.
 *
 * A snapshot is valid while Block 0 still holds the (manifest_version, scope_dir_gen) it was read at: every commit of the manifest bumps the version, so one buffer read tells a hit from a
 * miss. A miss reloads the directory (one to three pages) and the part list of only the partitions whose manifest_gen moved.
 */
#ifndef SIFT_F2_CACHE_H
#define SIFT_F2_CACHE_H

#include "postgres.h"

#include "storage/relfilelocator.h"
#include "utils/rel.h"

#include "core/f2/manifest/manifest.h"
#include "core/shm/manifest.h"

extern SiftShmIndexMeta sift_f2_manifest_meta(Relation rel);
extern SiftShmIndexMeta sift_f2_manifest_meta_plan(Relation rel);

typedef struct SiftPlanPartList
{
	uint64		part_id;
	uint64		manifest_gen;	/* the manifest_gen of the partition entry the parts were read at */
	int			nparts;
	SiftPartDesc *parts;
} SiftPlanPartList;

struct SiftScopeMapMeasures;
struct SiftPlanScopeMap;
struct SiftPlanPreagg;
struct SiftPreaggCubeDesc;

/* A part a card view sampled: a part that moves keeps its generation, so its header block is part of what the view may open again */
typedef struct SiftPlanCardPart
{
	uint64		part_gen;
	BlockNumber header_blk;
} SiftPlanCardPart;

typedef struct SiftPlanTailStats
{
	double		addr_frac;
	bool		has_l0;
} SiftPlanTailStats;

typedef struct SiftPlanSnapshot
{
	RelFileLocator locator;
	uint64		manifest_version;
	uint64		scope_dir_gen;
	uint64		total_rows;
	uint64		total_dead;
	uint64		total_bytes;
	uint64		tail_appends;
	SiftPlanTailStats tail_stats;
	bool		tail_stats_cached;
	int			npartitions;
	SiftPartitionEntry *partitions;	/* in key order */
	SiftPlanPartList *partlists;	/* [npartitions], the list of partitions[i] */
	SiftPartTailView *tails;	/* optional per-statement hydrated PartTail views [npartitions]; NULL on cached snapshots */
	uint32	   *part_id_ht;		/* the place of a partition in partitions, plus one, by part_id (open addressing, a power of two long); NULL for a directory of at most 16 partitions */
	uint32		part_id_mask;
	int			nscopes;
	SiftManifestScopeRef *scopes;	/* ascending by scope_ord */
	struct SiftPlanScopeMap *scope_maps;	/* [nscope_maps], cached decoded map_meas per (scope_ord, meta_gen) */
	int			nscope_maps;
	struct SiftPlanPreagg *preagg;			/* cached best preagg part descriptors & granule coverage, in cx; NULL until loaded */
	struct SiftCardStatsView *card_view;	/* the statistics folded for the planner (col/f2/agg/card.c), in card_cx; NULL until built */
	MemoryContext card_cx;			/* current card_view context (mirrored from Rust PlanCardLifecycle) */
	uint64		lifecycle_id;		/* opaque SnapId owned by Rust PlanCardLifecycle (0 = untracked) */
	MemoryContextCallback card_cb;	/* notifies Rust PlanCardLifecycle when cx is deleted on any teardown path */
	MemoryContext card_old;			/* first pending retired card_cx while pinned (mirrored from Rust PlanCardLifecycle) */
	bool		card_built;			/* a build was tried for this snapshot (it may have left no view) */
	uint32		card_schema_hash;	/* schema hash card_view was built for */
	uint64		card_version;		/* manifest_version at which card_view was built (advanced on scope-only ticks) */
	uint64		card_live_rows;		/* live rows when card_view was built */
	uint32		card_nparts;		/* total parts across partitions when card_view was built */
	int			card_nsampled;		/* number of sampled parts in card_sampled */
	SiftPlanCardPart card_sampled[16];	/* the parts sampled in card_view, which opens them again for a leaf it has not folded yet */
	uint64		checked_plan;		/* am_leaf_plan sequence that last validated this snapshot */
	bool		slabs_in_memory;	/* a copy made for a statement of a standby: its partitions list their micro-slabs as parts (col/f2/slab_view.h), so nothing is kept of it */
	MemoryContext cx;
	Size		size;
	int			pins;				/* mirrored from Rust PlanCardLifecycle */
	bool		retired;			/* mirrored from Rust PlanCardLifecycle: no more in the cache */
	uint64		used;
	dlist_node	node, queue;
	bool		fingerprinted;
	uint64		parts_fp, visibility_fp;
} SiftPlanSnapshot;

/*
 * The snapshot of the index as of Block 0 now, valid until mcxt is reset: the newest entry of the cache, shared with the backend's later statements (the budget drops the oldest others for
 * it), or private to mcxt when it alone passes the budget. A snapshot a statement still pins when the manifest moves leaves the cache to it, and a new one takes its place.
 */
extern SiftManifestRead sift_plan_cache_directory(Relation rel);
extern uint64 sift_plan_cache_l0_count(Relation rel, uint32 *npartitions);
extern bool sift_plan_cache_open_cached(Relation rel);
extern bool sift_plan_cache_matches(Relation rel, const SiftShmIndexMeta *meta);
extern bool sift_plan_cache_peek_route(Relation rel, const uint8 *key, SiftManifestRoute *route);

static inline void
sift_plan_part_anchor(const SiftPlanPartList *pl, uint64 *first_gen, BlockNumber *first_blk, uint32 *total_parts)
{
	if (pl->nparts > 0 && *first_blk == InvalidBlockNumber)
	{
		*first_gen = pl->parts[0].part_gen;
		*first_blk = pl->parts[0].header_blk;
	}
	*total_parts += (uint32) pl->nparts;
}
typedef struct SiftPlanPartStats
{
	uint64		nparts;
	uint64		uncompacted;
	uint64		tails;
} SiftPlanPartStats;

extern bool sift_plan_cache_nparts(Relation rel, uint64 version, SiftPlanPartStats *out);
extern const SiftPlanSnapshot *sift_plan_cache_get_meta(Relation rel, const SiftShmIndexMeta *meta, MemoryContext mcxt);
extern const SiftPlanSnapshot *sift_plan_cache_get(Relation rel, MemoryContext mcxt);
extern const SiftPlanSnapshot *sift_plan_cache_get_plan(Relation rel);
extern const SiftPlanSnapshot *sift_plan_hydrated_get(Relation rel, MemoryContext mcxt);
extern bool sift_plan_has_l0(Relation rel, const SiftPlanSnapshot **plan, MemoryContext mcxt);
extern SiftPlanTailStats sift_plan_tail_stats(Relation rel, const SiftPlanSnapshot **plan, MemoryContext mcxt);

/* The statistics of the snapshot's version of the manifest, kept with it: card_cx, made under the caller's context so an error frees it, is adopted by snap->cx; NULL stands for an index that has none to give */
extern bool sift_plan_card_built(const SiftPlanSnapshot *snap, uint32 schema_hash);
extern const struct SiftCardStatsView *sift_plan_card_get(const SiftPlanSnapshot *snap);
extern void sift_plan_card_put(const SiftPlanSnapshot *snap, struct SiftCardStatsView *view, MemoryContext card_cx,
							   uint32 schema_hash, const SiftPlanCardPart *sampled, int nsampled);

/* Decoded map_meas + dim layout cached per (scope_ord, meta_gen) in the plan snapshot */
struct SiftF2ScopeLayout;
struct SiftScopeBaseBins;
extern bool sift_plan_scope_map_get(const SiftPlanSnapshot *snap, int ord, uint64 meta_gen, uint32 *schema_hash, struct SiftScopeMapMeasures *out, struct SiftF2ScopeLayout *dims_out, bool *has_base_bins_out, struct SiftScopeBaseBins *base_bins_out);
extern void sift_plan_scope_map_put(const SiftPlanSnapshot *snap, int ord, uint64 meta_gen, uint32 schema_hash, const struct SiftScopeMapMeasures *maps, const struct SiftF2ScopeLayout *dims, bool has_base_bins, const struct SiftScopeBaseBins *base_bins);

/* Cached preagg cube descriptors & per-cube granule coverage for the best preagg part of snap */
extern bool sift_plan_preagg_get(const SiftPlanSnapshot *snap, uint64 part_gen, BlockNumber header_blk, uint32 schema_hash,
								 int nphys, int *ncubes, const struct SiftPreaggCubeDesc **cubes, const int16 **phys,
								 uint64 *cov_loaded, const double **cov);
extern void sift_plan_preagg_put(const SiftPlanSnapshot *snap, uint64 part_gen, BlockNumber header_blk, uint32 schema_hash,
								 int ncubes, const struct SiftPreaggCubeDesc *cubes, const int16 *phys, int nphys,
								 uint64 cov_loaded, const double *cov);
extern void sift_plan_preagg_set_cov(const SiftPlanSnapshot *snap, uint64 part_gen, BlockNumber header_blk, uint32 schema_hash, int cube, double cov);

/* Drops every snapshot nobody pins */
extern void sift_plan_cache_evict_all(void);

/* What a TRUNCATE of a table made in the transaction leaves: the file stays and its manifest versions start again, so a snapshot of it must not be taken for one of the new rows */
extern void sift_plan_cache_forget(const RelFileLocator *locator);

#ifdef SIFT_TESTING
typedef struct SiftPlanCacheStats
{
	int64		hits;
	int64		refreshes;
	int64		builds;
	int64		private_builds;
	int64		partlists_read;
	int64		shm_loads;		/* directories and lists copied out of the snapshot the registry in shared memory holds */
	int64		shm_publishes;	/* snapshots this backend read from the pages and gave the registry */
} SiftPlanCacheStats;

extern SiftPlanCacheStats sift_plan_cache_stats;
#endif

#endif
