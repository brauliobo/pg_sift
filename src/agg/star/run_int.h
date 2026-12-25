/*
 * agg/star/run_int.h - shared internals for star-join dimension execution (agg/star/run.c, agg/star/run_par.c).
 */
#ifndef SIFT_AGG_STAR_RUN_INT_H
#define SIFT_AGG_STAR_RUN_INT_H

#include "postgres.h"

#include "nodes/extensible.h"

#include "agg/budget.h"
#include "agg/dim_cache.h"
#include "agg/star/first_row.h"
#include "agg/star/leaves.h"
#include "agg/star/radix.h"
#include "agg/star/run.h"
#include "core/memtrack.h"

typedef struct StarPassDim
{
	uint32		part;
	uint32		nparts;
	uint32		chunk;
	bool		chunk_more;		/* streaming chunks of part: more rows remain in the open cursor or pend_row */
	bool		keyed;			/* a chunked outer, semi or anti dim also runs a distinct-keys pass */
	bool		in_keys;		/* currently on the distinct-keys pass of the chunked part */
	bool		dirty;			/* the part or chunk of the pass is not the one the table holds */
	bool		any_row;		/* at least one tuple read from the plan (even with NULL join key) */
} StarPassDim;

struct SiftAggStarRun
{
	const SiftAggExt *x;
	CustomScanState *css;		/* parent scan state for lazy-initializing worker dim plans */
	SiftAggFirstRow *first;		/* the fact rows PostgreSQL reads when a dimension has no row (agg/star/first_row.h) */
	PlanState  *ps[SIFT_STAR_MAX_DIMS];
	SiftAggDimLeaves *leaves[SIFT_STAR_MAX_DIMS];	/* the rows of the plan from the leaves of an index of its table (agg/star/leaves.h); NULL: from the plan */
	SiftStarDim dim[SIFT_STAR_MAX_DIMS];
	bool		have[SIFT_STAR_MAX_DIMS];
	StarPassDim pass[SIFT_STAR_MAX_DIMS];
	bool		read[SIFT_STAR_MAX_DIMS];	/* the plan has run: it is rescanned before it runs again */
	SiftAggFoundFact fact;		/* the fact scan whose found flags may answer a dimension (ops NULL: none) */
	const struct SiftAggScanSrc *fact_src;	/* fact scan source for lazy unnest safety checks (NULL when partitioned) */
	SiftAggFound *found[SIFT_STAR_MAX_DIMS];
	SiftAggFoundStats fstats;
	SiftKeyedDim *keyed_read;
	SiftDimTry *dc[SIFT_STAR_MAX_DIMS];	/* what the pass may keep of the dimension (agg/dim_cache.h) */
	bool		kept[SIFT_STAR_MAX_DIMS];	/* the table is an entry of the cache: pinned until the tables are freed, not freed with them */
	uint32		hits;			/* the dimensions read from the cache, and those read from the plan to be kept */
	uint32		built;
	bool		shared[SIFT_STAR_MAX_DIMS];	/* the table is the statement's, shared with the other nodes that join the same relation (agg/join/lookup.h): not this node's to free */
	uint32		nshared;		/* the tables another node had read */
	SiftStarRadix *radix[SIFT_STAR_MAX_DIMS];
	int			deferred;
	bool		pair_empty;
	uint32		passes;
	uint32		nulls[SIFT_STAR_MAX_DIMS];
	uint32		key_filters;	/* the columns of the fact table the keys of a dimension filtered in its last scan (sift_agg_star_scan_keys) */
	uint32		scans_left;		/* the scans of the fact table the pass still has to read */
	uint64		budget;			/* total hash_mem/2 budget shared dynamically across dimensions */
	uint64		bytes, tracked_dim;
	SiftAggBudget *exec_budget;
	double		unfiltered_fact_rows;
	MemoryContext qcx;			/* the query: the plans of the dimensions allocate their scans in it */
	MemoryContext cx;			/* the tables */
	MemoryContext rowcx;		/* one row of a plan */
	SiftMemTracker mt;			/* agg_lookup: the tables of the pass, held to half of hash_mem */
};

extern uint64 sift_agg_star_dim_budget(const SiftAggStarRun *r, int d);
extern void sift_agg_star_free_dim(SiftAggStarRun *r, int d);
extern void sift_agg_star_update_pair_empty(SiftAggStarRun *r);
extern bool sift_agg_star_try_scope_probe(SiftAggStarRun *r, int d, uint64 budget);

/* sift_planner::star_run_plan */
typedef struct StarDimRunInfo
{
	uint32		mode;
	int32		nkeys;
	bool		has_on;
	bool		has_found;
	uint32		nrows;
	uint32		nnull;
	uint32		nparts;
	uint32		chunk;
	bool		streams_nulls;
} StarDimRunInfo;

typedef struct SiftRsStarRunReq
{
	uint64		u64_a;
	uint64		u64_b;
	uint64		out_u64;
	uint32		u32_a;
	uint32		u32_b;
	uint32		u32_c;
	uint32		u32_d;
	uint32		u32_e;
	uint32		u32_f;
	uint32		u32_g;
	int32		i32_a;
	int32		i32_b;
	int32		i32_c;
	int32		i32_d;
	uint32		flags;
	const void *p0;
	const void *p1;
	const void *p2;
	const void *p3;
	const void *p4;
	void	   *pmut;
} SiftRsStarRunReq;

extern uint64 sift_rs_star_run_op(uint32 op, SiftRsStarRunReq *req);

#endif							/* SIFT_AGG_STAR_RUN_INT_H */
