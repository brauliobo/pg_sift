#ifndef SIFT_AGG_JOIN_FFI_H
#define SIFT_AGG_JOIN_FFI_H

#include "postgres.h"
#include "nodes/extensible.h"
#include "nodes/pathnodes.h"
#include "core/host.h"
#include "access/tupdesc.h"
#include "nodes/execnodes.h"
#include "agg/vec.h"
#include "access/parallel.h"
#include "port/atomics.h"
#include "storage/barrier.h"
#include "agg/engine.h"
#include "commands/explain.h"
#include "executor/executor.h"
#include "agg/ext.h"
#include "core/store/ops.h"
#include "agg/star/star.h"

extern PGDLLIMPORT const CustomPathMethods sift_agg_batch_agg_path_methods;
extern PGDLLIMPORT const CustomScanMethods sift_agg_batch_agg_plan_methods;

/* Offer composable vectorized Sift Batch Aggregate path over join, subquery, CTE, or UNION ALL */
extern void sift_agg_batch_agg_paths(PlannerInfo *root, RelOptInfo *input_rel, RelOptInfo *output_rel,
									 GroupPathExtraData *extra);

extern PGDLLIMPORT const CustomScanMethods sift_agg_join_plan_methods;
extern PGDLLIMPORT const CustomScanMethods sift_agg_asof_plan_methods;

extern bool sift_agg_join_path_info(const CustomPath *cp, JoinType *jointype, List **restrictlist);

typedef enum SiftAsofDir
{
	SIFT_ASOF_BACKWARD			/* r.ts <= l.ts ORDER BY r.ts DESC LIMIT 1; 1 = forward */
} SiftAsofDir;

typedef struct SiftAsofSpec
{
	SiftAsofDir dir;
	bool		strict;			/* r.ts < l.ts, or r.ts > l.ts */
} SiftAsofSpec;

/* A batch of dim rows in the order of its parts; valid bitmaps NULL: every row is */
typedef struct SiftAsofBatch
{
	uint32		n;
	const int64 *key;
	const int64 *ts;
	const uint64 *key_valid;
	const uint64 *ts_valid;
	const uint64 *tag;			/* the caller's identifier of the dim row */
} SiftAsofBatch;

/* The next batch (valid until the following call); false at the end of dim */
typedef bool (*SiftAsofNext) (void *ctx, SiftAsofBatch *out);
typedef void (*SiftAsofRetain) (void *ctx, uint64 tag);

typedef struct SiftAsofHit
{
	bool		found;
	uint64		tag;
	int64		ts;
} SiftAsofHit;

typedef struct SiftAsofStream SiftAsofStream;

extern SiftAsofStream *sift_asof_open(MemoryContext cx, SiftAsofSpec spec, SiftAsofNext next, SiftAsofRetain retain, void *ctx);
/* The match of a fact row; the rows with a non-NULL k and ts must come in nondecreasing (k, ts) order (a violation is an error) */
extern SiftAsofHit sift_asof_probe(SiftAsofStream *s, int64 key, bool key_null, int64 ts, bool ts_null);

typedef struct SiftGraceStats
{
	uint64		build_rows;
	uint64		probe_rows;
	uint64		spilled_bytes;	/* written to temporary files, both sides */
	uint32		partitions;		/* of the first split */
	uint32		max_level;		/* 0: no spill, 1: one split, more: a partition split again */
	uint32		chunk_passes;	/* scans of a probe file for a chunk of an unsplittable partition */
	uint64		peak_bytes;
} SiftGraceStats;

/*
 * build is NULL for the probe row of a left/full join that matched nothing, and for anti/semi rows;
 * probe is NULL for the build row of a right/full join that matched nothing.
 */
typedef struct SiftJoinPair
{
	const uint8 *probe;
	uint32		plen;
	const uint8 *build;
	uint32		blen;
} SiftJoinPair;

/* Optional residual join-qual predicate evaluated on key-matched candidate pairs before recording a match */
typedef bool (*SiftJoinMatchFn) (void *ctx, const SiftJoinPair *pair);

#define SIFT_PIPE_MAX_COLS	64

typedef struct SiftPipeBatch
{
	int			ncols;
	uint16		nrows;			/* valid rows in [0, SIFT_VEC_LEN] */
	SiftVec		col[SIFT_PIPE_MAX_COLS];
	void	   *data[SIFT_PIPE_MAX_COLS];
	uint64	   *valid;			/* [ncols * SIFT_VEC_WORDS] */
	Oid			typid[SIFT_PIPE_MAX_COLS];
	int16		typlen[SIFT_PIPE_MAX_COLS];
	bool		typbyval[SIFT_PIPE_MAX_COLS];
	SiftBatchSel *sel;			/* 64-byte aligned via MemoryContextAllocAligned so SiftPipeBatch stays MAXALIGN-safe */
	TupleDesc	desc;
	MemoryContext batch_cx;		/* reset per batch; holds detoasted strings/datums */
} SiftPipeBatch;

_Static_assert(_Alignof(SiftPipeBatch) <= MAXIMUM_ALIGNOF, "SiftPipeBatch must fit in MAXALIGN storage (e.g. CustomScanState newNode)");

typedef bool (*SiftBatchNextFn) (void *ctx, SiftPipeBatch *out);
typedef void (*SiftBatchResetFn) (void *ctx);

typedef struct SiftBatchProducer
{
	PlanState  *ps;
	const char *kind;
	SiftBatchNextFn next;
	SiftBatchResetFn reset;
	void	   *ctx;
} SiftBatchProducer;

/* Query-scoped producer registry (cleaned up on es_query_cxt reset) */
extern void sift_batch_register(EState *estate, PlanState *ps, const char *kind,
								SiftBatchNextFn next, SiftBatchResetFn reset, void *ctx);

extern void sift_pipe_batch_append_slot(SiftPipeBatch *b, TupleTableSlot *slot);

#define SIFT_JPAR_MAGIC		0x534A5032U

typedef struct SiftJoinParDsm
{
	uint32		magic;
	Barrier		build_barrier;
	pg_atomic_uint32 build_claimed;
	pg_atomic_uint32 shared_ready;
	pg_atomic_uint32 error_flag;
	pg_atomic_uint64 build_rows;
	pg_atomic_uint64 probe_rows;
	pg_atomic_uint64 spilled_bytes;
	pg_atomic_uint64 peak_bytes;
	pg_atomic_uint32 partitions;
	pg_atomic_uint32 participants;
	pg_atomic_uint32 workers;
	uint32		nparticipants;
	uint64		buf_cap;
	uint64		buf_used;
	uint64		rec_count;
	/* followed by MAXALIGN'd payload bytes of serialized build records */
} SiftJoinParDsm;

typedef void (*SiftJparBuildFn) (void *arg, bool to_dsm, bool *dsm_ok);

extern PGDLLIMPORT const CustomScanMethods sift_agg_push_plan_methods;

/* The methods of the paths of the scan a join pushes its keys into (agg/plan/order.c orders them) */
extern const CustomPathMethods *sift_agg_push_methods(void);

typedef struct SiftAggFound SiftAggFound;

/* What the found flags did for the dimensions of a node: the dimensions they answered, the keys the journals named, the parent btree probes, and why a dimension they could answer was read */
typedef struct SiftAggFoundStats
{
	uint32		proofs;
	uint64		keys;
	uint64		probes;
	const char *why;
} SiftAggFoundStats;

/* The scan of the fact table whose dimensions the flags may answer: one index of a format that keeps them, read by the aggregate (not the rows of a Top-N, not an unnest) */
typedef struct SiftAggFoundFact
{
	const SiftStoreOps *ops;
	Relation	heap;
	Relation	index;
	Snapshot	snap;
} SiftAggFoundFact;

/* The column of the fact scan that holds the flag */
extern SiftAggCol sift_agg_found_col(const SiftAggFound *f);
/* Clears from the rows of bs those the join does not keep: flag is the column of sift_agg_found_col, key the probing key of the dimension */
extern void sift_agg_found_explain(const SiftAggFoundStats *s, ExplainState *es);

/*
 * The paths of the star and of the lookup joins (below) of an aggregate or a DISTINCT over a join; the plans of PostgreSQL that probe a fact relation once a key of a lookup it
 * only guesses, or of a small one on a skewed column, are charged for the keys it passes, once whichever planner found the lookup (sift_agg_lookups_guess, sift_agg_join_skew_keys)
 */
extern void sift_agg_lookup_paths(PlannerInfo *root, RelOptInfo *input_rel, RelOptInfo *output_rel, GroupPathExtraData *extra, List *group_exprs);

#ifdef SIFT_TESTING
extern int64 sift_agg_join_test_try_fact_calls(bool reset);
#endif

/* dim_row[i] (1-based, 0: none) of the n pairs of a batch matched the rows they name: marks them, for a dimension of a RIGHT or FULL join */
extern void sift_agg_lookup_mark(const SiftStarDim *d, const uint32 *dim_row, uint32 n);
/* The rows (1-based) of the dimension no pair matched, at most cap of them from *next (0 at the first call); returns how many, 0 when there are no more */
extern uint32 sift_agg_lookup_unmatched(const SiftStarDim *d, uint32 *next, uint32 *dim_row, uint32 cap);

typedef struct SiftAggResid SiftAggResid;

/* The evaluators of x->resid and x->on, in cx; NULL when the join has no such condition */
extern SiftAggResid *sift_agg_resid_new(MemoryContext cx, const SiftAggExt *x);
extern void sift_agg_resid_free(SiftAggResid *r);
/* whether there are conditions of that kind */
extern bool sift_agg_resid_has(const SiftAggResid *r, int dim);
/* cols[i] is the vector of x->rcol[i], read only for the columns the conditions name; clears the rows of bs the conditions do not keep (NULL is not true) */
extern void sift_agg_resid_filter(SiftAggResid *r, int dim, const SiftVec *const *cols, SiftBatchSel *bs);

/* What the scans of the plans of lookups ran, as the Lookup lines of EXPLAIN ANALYZE count it; probes: the direct probes of a child plan (agg/explain.c) */
typedef struct SiftLookupReads
{
	double		read;			/* rows the scans read */
	double		loaded;			/* rows they passed on */
	double		index_scans;
	double		probes;
} SiftLookupReads;

/* Adds what the scans of the plan of ps and below it ran to r (a planstate_tree_walker) */
extern bool sift_lookup_reads(PlanState *ps, SiftLookupReads *r);

#endif	/* SIFT_AGG_JOIN_FFI_H */
