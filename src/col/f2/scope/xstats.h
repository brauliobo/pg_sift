/*
 * col/f2/scope/xstats.h - what one read of a summary by the Sift Scope Summary node did, for EXPLAIN (ANALYZE, SIFT): the cubes it took of years, months and day blocks, the reads of the L1
 * nodes, the pending deletes it placed in granules, the rows of the overlay and the caches it asked. Counted only while a node that EXPLAIN (ANALYZE) instruments reads (sift_scope_xs_on):
 * the backend reads one summary at a time, so the counters are plain fields of one struct.
 */
#ifndef SIFT_F2_SCOPE_XSTATS_H
#define SIFT_F2_SCOPE_XSTATS_H

struct ExplainState;

typedef struct SiftXsCache
{
	uint64		hit;
	uint64		miss;
} SiftXsCache;

typedef struct SiftScopeExecStats
{
	uint64		years, months, dayblocks;
	uint64		cd_partitions, cd_pages, cd_rows, overlay_peak;
	const char *fallback;
	uint64		slice_fallbacks;
	const char *slice_why;		/* the first reason a window was sliced from the rows instead of the stored cubes */
	const char *range_why;		/* the first reason the cubes of years, months and day blocks could not serve a range */
	uint64		l1_mask_scans, l1_mask_granules;
	uint64		pd_memo, pd_hash, pd_granule;	/* pending delete addresses placed in a granule: by the memo of the part, the address hash, the addresses of each granule a read visits */
	uint64		added_rows, added_parts, added_slabs;
	uint64		gone_rows, gone_grans, dv_rows_decoded;
	SiftXsCache dv_delta, slab, gone, hot_sub, live_cube;
	const char *bypass;			/* the first reason a cache was not asked */
} SiftScopeExecStats;

extern bool sift_scope_xs_on;
extern SiftScopeExecStats sift_scope_xs;

#define SIFT_XS_ADD(field, v)	do { if (sift_scope_xs_on) sift_scope_xs.field += (v); } while (0)
#define SIFT_XS_CACHE(c, found)	do { if (sift_scope_xs_on) { if (found) sift_scope_xs.c.hit++; else sift_scope_xs.c.miss++; } } while (0)
#define SIFT_XS_MASK(kept)		do { if (sift_scope_xs_on) { sift_scope_xs.l1_mask_scans++; sift_scope_xs.l1_mask_granules += (kept); } } while (0)
#define SIFT_XS_WHY(field, why)	do { if (sift_scope_xs_on && sift_scope_xs.field == NULL) sift_scope_xs.field = (why); } while (0)

/* read(arg) counted into *into (the rescans of a node add up; NULL: not counted). A read nested in another counts apart, and the counters of the outer read come back however the inner one ends */
extern void sift_scope_xs_count(SiftScopeExecStats *into, void (*read) (void *), void *arg);
/* The two lines of EXPLAIN (ANALYZE, SIFT): Scope Summary Work and Scope Caches */
extern void sift_scope_xs_explain(const SiftScopeExecStats *xs, struct ExplainState *es);

#endif							/* SIFT_F2_SCOPE_XSTATS_H */
