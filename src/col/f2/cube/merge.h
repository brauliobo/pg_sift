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

#endif							/* SIFT_COL_SCOPE_MERGE_H */
