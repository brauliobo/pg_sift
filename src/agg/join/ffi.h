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
typedef struct SiftAsofBatch
{
	uint32		n;
	const int64 *key;
	const int64 *ts;
	const uint64 *key_valid;
	const uint64 *ts_valid;
	const uint64 *tag;			/* the caller's identifier of the dim row */
} SiftAsofBatch;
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
typedef struct SiftJoinPair
{
	const uint8 *probe;
	uint32		plen;
	const uint8 *build;
	uint32		blen;
} SiftJoinPair;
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
} SiftJoinParDsm;
typedef void (*SiftJparBuildFn) (void *arg, bool to_dsm, bool *dsm_ok);
extern PGDLLIMPORT const CustomScanMethods sift_agg_push_plan_methods;
extern const CustomPathMethods *sift_agg_push_methods(void);
typedef struct SiftAggFound SiftAggFound;
typedef struct SiftAggFoundStats
{
	uint32		proofs;
	uint64		keys;
	uint64		probes;
	const char *why;
} SiftAggFoundStats;
typedef struct SiftAggFoundFact
{
	const SiftStoreOps *ops;
	Relation	heap;
	Relation	index;
	Snapshot	snap;
} SiftAggFoundFact;
extern SiftAggCol sift_agg_found_col(const SiftAggFound *f);
extern void sift_agg_found_explain(const SiftAggFoundStats *s, ExplainState *es);
extern void sift_agg_lookup_paths(PlannerInfo *root, RelOptInfo *input_rel, RelOptInfo *output_rel, GroupPathExtraData *extra, List *group_exprs);
#ifdef SIFT_TESTING
extern int64 sift_agg_join_test_try_fact_calls(bool reset);
#endif
extern void sift_agg_lookup_mark(const SiftStarDim *d, const uint32 *dim_row, uint32 n);
extern uint32 sift_agg_lookup_unmatched(const SiftStarDim *d, uint32 *next, uint32 *dim_row, uint32 cap);
typedef struct SiftAggResid SiftAggResid;
extern SiftAggResid *sift_agg_resid_new(MemoryContext cx, const SiftAggExt *x);
extern void sift_agg_resid_free(SiftAggResid *r);
extern bool sift_agg_resid_has(const SiftAggResid *r, int dim);
extern void sift_agg_resid_filter(SiftAggResid *r, int dim, const SiftVec *const *cols, SiftBatchSel *bs);
typedef struct SiftLookupReads
{
	double		read;			/* rows the scans read */
	double		loaded;			/* rows they passed on */
	double		index_scans;
	double		probes;
} SiftLookupReads;
extern bool sift_lookup_reads(PlanState *ps, SiftLookupReads *r);
#endif	/* SIFT_AGG_JOIN_FFI_H */
