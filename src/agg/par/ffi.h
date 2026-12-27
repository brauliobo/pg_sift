#ifndef SIFT_AGG_PAR_FFI_H
#define SIFT_AGG_PAR_FFI_H

#include "postgres.h"
#include "agg/kern/kern.h"
#include "agg/ffi.h"
#include "agg/window.h"
#include "core/par/arena.h"
#include "agg/engine.h"
#include "core/par/pin.h"
#include "agg/par/group.h"
#include "core/par/morsel.h"
#include "agg/par/cols.h"
#include "agg/win/datebin.h"
#include "agg/gpu/scan.h"
#include "agg/par/wordsink.h"
#include "agg/pipe.h"
#include "access/parallel.h"
#include "nodes/pathnodes.h"
#include "core/memtrack.h"
#include "agg/par/node.h"
#include "agg/par/par.h"
#include "agg/group/int.h"

typedef enum ParQualKind
{
	PQK_INT,
	PQK_TEXT
} ParQualKind;

typedef struct ParQual
{
	ParQualKind kind;
	int			at;				/* the leaf of the shape the qual reads */
	SiftCmpOp	op;
	int64		ival;
	SiftTextQual text;
} ParQual;

typedef struct SiftParWinKey
{
	bool		desc;
	bool		nulls_first;
	bool		f64;			/* the values are the bits of a float8, else int64 */
} SiftParWinKey;

typedef struct SiftParWinSpec
{
	int			n_ord;
	SiftParWinKey *ord;
	int			nfuncs;
	SiftWinFuncSpec *func;
} SiftParWinSpec;

typedef struct SiftParWinItem
{
	uint32		n;				/* the rows */
	uint32		nparts;
	const uint32 *pstart;		/* nparts + 1: the first row of each partition, then n */
	const uint64 *tag;
	const int64 *const *ord;	/* the value of the order key of each row: an int32 sign-extended, an int64, the bits of a float8 */
	const uint8 *const *ord_null;	/* 1: NULL */
	const int64 *const *arg;	/* the same for the argument of each function that has one */
	const uint8 *const *arg_null;
	uint32	   *perm;			/* scratch, n entries */
	uint32	   *tmp;			/* scratch, n entries */
	uint8	   *peer;			/* scratch, n entries */
	uint64	   *otag;			/* out: the tag of the o-th row of the sorted partitions */
	SiftWinVal *res;			/* out: n * nfuncs values, the function f of row o at o * nfuncs + f */
	bool	   *res_nulls;		/* out: nfuncs NULL flags per row */
} SiftParWinItem;

/* true; false with SIFT_ERR_SERIAL for a float8 sum that overflows (the leader raises it) */
extern bool sift_par_win_run(const SiftParWinSpec *sp, const SiftParWinItem *it, SiftErr *err);

typedef struct SiftAggParScan SiftAggParScan;

/*
 * The scan of the index (first: the leaf of each attribute) hands its granules over: NULL when the statement is not of the shape the threads run, the backend has no threads for it, or the memory
 * the threads need is more than work_mem allows. The answer goes to g, or to rows for the Top-N of rows (exactly one of them).
 */
extern SiftAggParScan *sift_agg_par_begin(const SiftAggSpec *spec, SiftAggGroup *g, SiftAggRows *rows, SiftAggScanStats *stats, const int *first, Relation index, Snapshot snap, SiftPinPartOk part_ok,
										void *part_arg);
extern SiftPinWin *sift_agg_par_window(SiftAggParScan *p);

/* The scan has read every part: the threads fold the granules handed over (or the scan does), and the groups are in g. Before the scan ends */
extern void sift_agg_par_end(SiftAggParScan *p);

struct ParLoad;

/* A key or an argument as the threads read it: the column itself (d is NULL), or d computed from the leaf `at` and the leaves of its conditions */
typedef struct ParSrc
{
	const SiftAggDerive *d;
	int			at;
	int			cond[SIFT_AGG_MAX_CASE];
} ParSrc;

/* The value of each row that passes, as a 64-bit integer xor flip, in out[0 .. nact) (an integer column, length, extract); false when a row has none (extract of an infinite timestamp) */
extern bool par_src_ints(const ParSrc *s, const struct ParLoad *ld, uint64 flip, uint64 *out);

/* The text of each row that passes, in out[0 .. nact) (a text column, the host of an URL, CASE) */
extern void par_src_strs(const ParSrc *s, const struct ParLoad *ld, SiftStrRef *out);

typedef struct SiftAggGSink SiftAggGSink;

typedef void (*SiftAggGSinkFold) (void *arg, const SiftParGroupRow *row);

/* The streams of nthreads threads of `bytes` each, for the groups of gs */
extern SiftAggGSink *sift_agg_gsink_new(MemoryContext cx, const SiftParGroupSpec *gs, int nthreads, size_t bytes);
extern bool sift_agg_gsink_full(const SiftAggGSink *s);
/* The leader: every group of every stream to fold */
extern void sift_agg_gsink_drain(SiftAggGSink *s, SiftAggGSinkFold fold, void *arg);

#define SIFT_PAR_ROWS_MAX_KEYS	SIFT_AGG_MAX_TOPK_ITEMS
#define SIFT_PAR_ROWS_K_MAX		1024

typedef struct SiftParRowsSpec
{
	uint8		nkeys;			/* the sort columns, 1 .. SIFT_PAR_ROWS_MAX_KEYS */
	bool		str[SIFT_PAR_ROWS_MAX_KEYS];	/* a text column (bytes in byte order); else a 64-bit integer */
	bool		desc[SIFT_PAR_ROWS_MAX_KEYS];
	bool		nulls_first[SIFT_PAR_ROWS_MAX_KEYS];
	uint16		k;
} SiftParRowsSpec;

/* The rows of a unit of the scan: their addresses, and the sort column j in key[j][0..n) (isnull[j]: NULL for none) or str[j][0..n) (length SIFT_STR_NULL: NULL) */
typedef struct SiftParRowsBatch
{
	uint32		n;
	const uint64 *tid;
	const int64 *key[SIFT_PAR_ROWS_MAX_KEYS];
	const bool *isnull[SIFT_PAR_ROWS_MAX_KEYS];
	const SiftStrRef *str[SIFT_PAR_ROWS_MAX_KEYS];
} SiftParRowsBatch;

typedef struct SiftParRowsRow
{
	uint64		tid;
	int64		key[SIFT_PAR_ROWS_MAX_KEYS];
	SiftStrRef	str[SIFT_PAR_ROWS_MAX_KEYS];
	bool		isnull[SIFT_PAR_ROWS_MAX_KEYS];
} SiftParRowsRow;

typedef struct SiftParRowsHooks
{
	/* Thread `worker`: the rows of the items [lo, hi), in memory of scratch that is valid until the next call; false, with err filled, when it cannot (the items are none of them offered) */
	bool		(*fill) (void *arg, int worker, uint32 lo, uint32 hi, SiftArena *scratch, SiftParRowsBatch *out, SiftErr *err);
	/* The leader, once for each of the K best in order (the row is the callee's for the call only) */
	void		(*emit) (void *arg, const SiftParRowsRow *row);
	void	   *arg;
} SiftParRowsHooks;

typedef struct SiftParRows SiftParRows;

/* NULL, with err set, for a spec that does not hold or an arena that is too small for the K best of every thread */
extern SiftParRows *sift_par_rows_create(SiftParArenas *ar, const SiftParRowsSpec *spec, const SiftParRowsHooks *hooks, SiftErr *err);

/* The operator: sift_par_run(cfg, &sift_par_rows_ops, r, ar, rel) */
extern const SiftParOps sift_par_rows_ops;

#define SIFT_TS_NULL_WORD		UINT64_MAX
#define SIFT_TS_SIGN			(UINT64CONST(1) << 63)

/* One key of the statement: a column of the window, binned or not */
typedef struct SiftTsKey
{
	int			at;				/* its column among the columns of the shape */
	bool		binned;
	SiftDateBin bin;
} SiftTsKey;

typedef struct SiftTsShape
{
	int			nk;
	SiftTsKey	key[SIFT_PAR_GROUP_MAX_KEYS];
	int			nsum;
	int			sum_at[SIFT_PAR_GROUP_MAX_SUM];
	int			ncount;			/* the columns COUNT(col) counts */
	int			count_at[SIFT_PAR_GROUP_MAX_SUM];
	int			ncols;
	SiftParGroupSpec gs;
} SiftTsShape;

/* The key and argument words of the n rows of a granule whose bit is set in active (nact of them), in memory of a. false with err: SIFT_ERR_SERIAL for the rows the scan must do, SIFT_ERR_ARENA_FULL */
extern bool sift_tseries_batch(const SiftTsShape *sh, const SiftParCol *col, const uint64 *active, uint32 nact, int n, SiftArena *a, SiftErr *err, SiftParGroupBatch *out);

typedef struct SiftAggPinRun SiftAggPinRun;

/* A column of the batch of a scan: its leaf, and whether it is an integer without a scale that a thread decodes as the scan does */
typedef struct SiftAggPinCol
{
	int			leaf;
	bool		plain_int;
} SiftAggPinCol;

extern SiftPinWin *sift_agg_pinrun_window(SiftAggPinRun *r);
/* The scan has read every part: the threads fold the granules handed over (or the scan does), and every group is in the groups of the statement. Before the scan ends */
extern void sift_agg_pinrun_end(SiftAggPinRun *r);

extern SiftAggPinRun *sift_agg_pin_begin(const SiftAggSpec *spec, SiftAggGroup *g, SiftAggScanStats *stats, const int *first, Relation index, Snapshot snap, SiftPinPartOk part_ok, void *part_arg,
									   const SiftAggPipe *pipe, const SiftAggPinCol *cols, int ncols);

struct SiftAggAggPrice;

typedef struct SiftAggParReader SiftAggParReader;

typedef struct SiftAggParOwner
{
	SiftMemGrant grant;
	ParallelContext *launch;
} SiftAggParOwner;

extern SiftAggGroup *sift_agg_par_local_group(void *local);

/* Prices the serial path by the compute threads of the backend that run its scan, when the spec is one they take (agg/par/ffi.h, agg/par/ffi.h) */
/* the rows of the granules the scan of the spec reads: those the zone maps leave to its quals */
extern double sift_agg_granule_rows(PlannerInfo *root, RelOptInfo *rel, const SiftAggSpec *spec, const struct SiftAggAggPrice *scan);

typedef struct SiftAggParDistOut SiftAggParDistOut;

typedef struct SiftAggParDist SiftAggParDist;

#endif
