/*
 * col/f2/cube/merge.h - multi-source scope summary merge job types and entry point.
 */
#ifndef SIFT_COL_SCOPE_MERGE_H
#define SIFT_COL_SCOPE_MERGE_H

/* Maps a source's local granule range [local_base, local_base + ngranules) to manifest global_base (sorted by local_base) */
typedef struct SiftPartGidxMap
{
	uint32		local_base;
	uint32		ngranules;
	uint32		global_base;
} SiftPartGidxMap;

/* An object of the granules of a parallel build, or of a participant's parts written with their summary: built over the pair map and the spec of the merge, its granules mapped by part_gidx_map (or shifted by gidx_shift when NULL) */
typedef struct SiftScopeMergeSrc
{
	const SiftScopeMeta *meta;
	uint32		gidx_shift;
	const SiftPartGidxMap *part_gidx_map;
	uint32		npart_gidx_map;
} SiftScopeMergeSrc;

typedef struct SiftScopeMergeJob
{
	const SiftScopeBuildSpec *spec;	/* the spec of every source; its output takes the object */
	const SiftScopePairMap *pm;
	const SiftScopePartMapEntry *parts;	/* the part map of the object */
	const uint64 *part_ids;				/* optional base partition id per part (parallel to parts) */
	uint32		nparts;
	const SiftScopeMergeSrc *src;	/* of disjoint granules */
	uint32		nsrc;
	uint64	   *peak_bytes;		/* optional: high-water mark of CurrentMemoryContext tree during merge */
	void		(*range_done) (void);
	void		(*await_ranges) (const struct SiftScopeMergeJob *job, void *arg);
	void	   *range_arg;
} SiftScopeMergeJob;

/* The object of the granules of every source: a key of one source is copied as bytes, a key of several is joined from their nodes; the slices of each follow those of the one before */
extern void sift_scope_merge(const SiftScopeMergeJob *job, StringInfo out);

static inline uint8
sift_need_dset_mask(SiftScopeNeedMask n)
{
	return n.dset_mask != 0 ? n.dset_mask : (n.distinct ? UINT8_MAX : 0);
}

static inline uint16
sift_need_group_mask(SiftScopeNeedMask n, uint32 ndims, uint32 nrollups)
{
	const uint16 dmask = ndims > 0 ? (uint16) (n.dim_mask & ((UINT32_C(1) << ndims) - 1U)) : 0;
	const uint16 rmask = nrollups > 0 ? (uint16) ((n.rollup_mask & ((UINT32_C(1) << nrollups) - 1U)) << ndims) : 0;

	return dmask | rmask;
}

static inline SiftScopeNeedMask
sift_scope_query_need_mask(const SiftScopeQueryNeeds *q)
{
	SiftScopeNeedMask n = q->has_need ? q->need : SIFT_SCOPE_NEED_ALL;

	if (!q->distinct)
	{
		n.distinct = false;
		n.dset_mask = 0;
	}
	else if (n.dset_mask == 0)
		n.dset_mask = UINT8_MAX;
	if (!q->dim_bins)
		n.dim_bins = false;
	return n;
}

#endif							/* SIFT_COL_SCOPE_MERGE_H */
