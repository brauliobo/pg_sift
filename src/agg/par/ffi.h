#ifndef SIFT_AGG_PAR_FFI_H
#define SIFT_AGG_PAR_FFI_H

#include "postgres.h"
#include "miscadmin.h"
#include "agg/engine.h"
#include "core/par/ffi.h"
#include "access/parallel.h"
#include "utils/rel.h"
#include "utils/snapshot.h"
#include "agg/ffi.h"
#include "agg/planning.h"
#include "agg/kern/kern.h"
#include "agg/window.h"
#include "core/par/portable.h"
#include "agg/win/datebin.h"
#include "agg/gpu/scan.h"
#include "agg/accumulator.h"
#include "nodes/pathnodes.h"
#include "core/memtrack.h"
#include "agg/par/par.h"
#include "agg/group/ffi.h"
#include "agg/distinct/ffi.h"
#include "agg/unnest/cells_two.h"
#include "agg/vexpr/vexpr.h"

#define SIFT_PAR_GROUP_MAX_KEYS	SIFT_AGG_MAX_KEYS
#define SIFT_PAR_GROUP_KEY_WORDS	(SIFT_PAR_GROUP_MAX_KEYS + 1)
#define SIFT_PAR_GROUP_MAX_SUM	64
#define SIFT_PAR_GROUP_LOW		4096
#define SIFT_PAR_GROUP_BY_KEY	UINT8_MAX
#define SIFT_STR_NULL			UINT32_MAX

typedef struct SiftParGroupSpec
{
	uint8		nk;				/* the key columns plus the NULL bitmask word, if present */
	uint32		strs;			/* bit j: key j is a text, else a word */
	uint8		nsum;			/* the accumulator words after the count */
	uint64		float_sums;		/* bit m: an AggAcc for a float sum starts at word m */
	uint64		avg_sums;		/* bit m: that float sum is an avg's, whose NaNs fold as float8_accum's */
	uint64		wide_sums;		/* bit m: a 128-bit integer sum (lo, hi) starts at word m */
	uint64		min_i64;		/* bit m: 2-word (has_val, int64) MIN starts at word m */
	uint64		max_i64;		/* bit m: 2-word (has_val, int64) MAX starts at word m */
	uint64		min_f64;		/* bit m: 2-word (has_val, f64 bits) MIN starts at word m */
	uint64		max_f64;		/* bit m: 2-word (has_val, f64 bits) MAX starts at word m */
	bool		key1_u32;		/* two words, and the second has no bit above 31 (a text is one): the count takes its upper half (16 or 32 byte slots) */
	bool		str_nulls_last;	/* SIFT_STR_NULL (and knulls integer NULLs) sort after non-NULL keys (SQL ASC NULLS LAST) */
	bool		has_knulls;		/* trailing word key[nk - 1] is the per-key integer NULL bitmask */
	uint16		topk;			/* 0: every group goes to the consumer; else the K best are kept */
	uint8		order;			/* 0: by count, 1 + i: by sum i (as int64), SIFT_PAR_GROUP_BY_KEY: by the keys alone */
	bool		desc;
} SiftParGroupSpec;

/* The bytes the tables of each of nthreads compute threads may take: 3/4 of the memory of a hash aggregate (work_mem * hash_mem_multiplier), the rest is the decode's */

static inline bool
sift_par_group_is_str(const SiftParGroupSpec *sp, int j)
{
	return ((uint64) sp->strs >> j) & 1;
}

typedef struct SiftStrRef
{
	const uint8 *p;
	uint32		len;
} SiftStrRef;

/* A group, or a partial aggregate of one: key[j] of a word key j, str[j] of a text key j */
typedef struct SiftParGroupRow
{
	uint64		key[SIFT_PAR_GROUP_KEY_WORDS];
	SiftStrRef	str[SIFT_PAR_GROUP_MAX_KEYS];
	uint64		count;
	uint64		sum[SIFT_PAR_GROUP_MAX_SUM];
} SiftParGroupRow;

/* The rows of a unit of the scan: the words of key j in key[j][0..n) or its texts in str[j][0..n), and the argument m in arg[m][0..n) */
typedef struct SiftParGroupBatch
{
	uint32		n;
	const uint64 *key[SIFT_PAR_GROUP_KEY_WORDS];
	const SiftStrRef *str[SIFT_PAR_GROUP_MAX_KEYS];
	const uint64 *arg[SIFT_PAR_GROUP_MAX_SUM];
} SiftParGroupBatch;

typedef struct SiftParGroupHooks
{
	/* Thread `worker`: the rows of the items [lo, hi), in memory of scratch that is valid until the next call; false, with err filled, when it cannot (the items are none of them folded) */
	bool		(*fill) (void *arg, int worker, uint32 lo, uint32 hi, SiftArena *scratch, SiftParGroupBatch *out, SiftErr *err);
	/* A group, or a partial aggregate of one, that thread `worker` held, on the thread of the run once the others are done (the row is the callee's for the call only); the consumer adds what it gets to what it has */
	void		(*emit) (void *arg, int worker, const SiftParGroupRow *row);
	/* NULL or, after the partial aggregates of everything folded, the items that are still to be done */
	void		(*overflow) (void *arg, const SiftParRange *left, uint32 nleft);
	void	   *arg;
} SiftParGroupHooks;

typedef struct SiftParGroup SiftParGroup;

/*
 * The state of the run: its tables and streams are in the state arenas of ar, its K best in the work arenas. high_card: every row goes to the partitions (the planner expects more than
 * SIFT_PAR_GROUP_LOW groups). rows_bound: the rows the run folds at most (a count that takes half a slot holds below 2^31). NULL, with err set, for a spec that does not hold or an arena that is
 * too small for the first tables.
 */
extern SiftParGroup *sift_par_group_create(SiftParArenas *ar, const SiftParGroupSpec *spec, bool high_card, uint64 rows_bound, const SiftParGroupHooks *hooks, SiftErr *err);

/* The operator: sift_par_run(cfg, &sift_par_group_ops, g, ar, rel) */
extern const SiftParOps sift_par_group_ops;

typedef struct SiftAggParNode SiftAggParNode;

/* What EXPLAIN prints of a parallel node: the strategy the planner chose, and once the node has shut down what its participants did */
typedef struct SiftAggParSummary
{
	const char *strategy;
	bool		ran;
	bool		escalated;
	uint64		morsels_stolen;
	uint64		radix_parts;
	uint64		partial_recs;
	uint64		partial_bytes;
	uint64		rows_scanned;
	uint64		grans_scanned;
	uint64		grans_pruned_zone;
	uint64		grans_pruned_bloom;
	uint64		grans_pruned_skip;
	uint64		grans_pruned_search;
	uint64		grans_pruned_dict;
	uint64		grans_pruned_tid;
	uint64		grans_pruned_router;
	uint64		l0_slabs_read;
	uint64		bytes_compressed;
	uint64		bytes_decoded;
	SiftScanCacheStats cache;
	uint64		coverage_direct;
	uint64		coverage_parts;
	uint64		coverage_granules;
	uint64		coverage_residual;
	uint64		grans_preagg;
	uint64		grans_preagg_delta;
	uint64		grans_preagg_super;
	uint64		grans_preagg_net;
	uint64		grans_except_read;
	uint64		point_rows;
	uint64		heap_reread_rows;
	uint64		heap_vet_rows;
	uint64		log_vet_rows;
	uint64		heap_rows_dead;
	uint64		heap_vet_blocks;
	uint64		heap_vet_why[SIFT_VET_NWHY];
	uint64		aio_batches;
	uint64		aio_blocks;
	uint64		topk_dropped;
	uint64		workers;
	uint64		dirty_rows;
} SiftAggParSummary;

/* star: the lookup tables of the joins of the scan (NULL: none), which the leader reads once and the workers map from the shared block */
extern SiftAggParNode *sift_agg_par_node_begin(const SiftAggSpec *spec, TupleDesc desc, const SiftAggScanSrc *sources, int nsources, struct SiftAggStarRun *star, Snapshot snap, MemoryContext mcx,
											 MemoryContext tuple_cx);
extern Size sift_agg_par_node_estimate(SiftAggParNode *pn, ParallelContext *pcxt);
extern bool sift_agg_par_node_next(SiftAggParNode *pn, Datum *values, bool *isnull);
extern void sift_agg_par_node_rows(SiftAggParNode *pn, struct SiftAggRows *rows, SiftAggScanStats *stats);
extern void sift_agg_par_node_end(SiftAggParNode *pn);
extern void sift_agg_par_node_summary(const SiftAggParNode *pn, SiftAggParSummary *out);
/* The rows of the lookup tables the leader shared with the workers through the block */
extern uint64 sift_agg_par_node_lookup_rows(const SiftAggParNode *pn);

/* What the participants of the scan counted, added to the counters of EXPLAIN (ANALYZE) */
struct SiftAggExplainStats;
extern void sift_agg_par_node_explain(const SiftAggParNode *par, struct SiftAggExplainStats *ex);

#define SIFT_PAR_WORD_AGGS	16

/* A sum of gs: the validity (1 for a non-NULL argument) or the value (0 for a NULL one) of the argument of aggregate agg */
typedef struct SiftParWordSlot
{
	int			agg;
	bool		valid;
} SiftParWordSlot;

typedef struct SiftParWordShape
{
	SiftParGroupSpec gs;
	int			nk;				/* the keys of the statement: the keys of gs, or none: one group of key 0 */
	int			nsum;
	SiftParWordSlot slot[SIFT_PAR_GROUP_MAX_SUM];
	int8		n_slot[SIFT_PAR_WORD_AGGS];	/* aggregate j: the sum that counts its non-NULL arguments, or -1: the rows of the group */
	int8		v_slot[SIFT_PAR_WORD_AGGS];	/* aggregate j: the sum of its arguments, or -1 */
} SiftParWordShape;

typedef struct SiftParWords SiftParWords;

/* The sink of one thread, for at most cap rows an item: made by the leader */
extern SiftParWords *sift_par_words_new(MemoryContext cx, const SiftParWordShape *sh, uint32 cap);
/* An item starts */
extern void sift_par_words_reset(SiftParWords *w);
/* The SiftAggBatchFn of the pipe: its arg is the SiftParWords */
extern void sift_par_words_sink(void *w, const SiftBatchSel *bs, SiftVec *const *keyvec, SiftVec *const *argvec);
extern void sift_par_words_out(const SiftParWords *w, SiftParGroupBatch *out);

typedef struct SiftParCol
{
	const int64 *v;
	const bool *isnull;
} SiftParCol;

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

/* Whether the statement is one the threads fold: its keys, aggregates and the columns of its dimensions are integers or (one key) text; a spec the planner made for the scan of the fact columns */
extern bool sift_par_star_shape(const SiftAggSpec *spec, SiftParWordShape *sh);

typedef struct SiftParStar SiftParStar;

/* The pipes and buffers of nthreads threads over the dimensions of pipe (the pipe of the leader, with its dimensions open): everything a thread takes, made now, by the leader */
extern SiftParStar *sift_par_star_new(MemoryContext cx, const SiftParWordShape *sh, const SiftAggPipe *pipe, int nthreads);

/* Thread `worker`: the words of the n rows of a granule (fact[i] the column of slot i of the pipe, active the rows of the granule that pass), valid until the next call of the thread */
extern bool sift_par_star_batch(SiftParStar *st, int worker, const SiftParCol *fact, const uint64 *active, int n, SiftErr *err, SiftParGroupBatch *out);

typedef struct ParEnv
{
	const SiftAggSpec *spec;
	SiftAggSpec	part_spec;		/* spec for the states of a partition: presized for its share of the groups of the query */
	SiftAggSpec	scan_spec;		/* spec for the states a participant folds its rows into: presized for the groups that fit its share of the memory */
	MemoryContext cx;
	MemoryContext scan_cx;		/* scan state allocations, tracked under owner */
	TupleDesc	desc;
	MemoryContext tuple_cx;		/* what a finished group is made in: the per-tuple memory of the node */
	SiftAggParDsmHdr *hdr;
	SiftMemTracker owner;
	SiftMemTracker scan_mt;
	Size		scan_bytes;		/* cached MemoryContextMemAllocated(scan_cx, true), refreshed outside hot batch loop */
	Size		direct_bytes;	/* cached MemoryContextMemAllocated(cx, false), refreshed outside hot batch loop */
	const SiftAggScanSrc *sources;
	struct SiftAggStarRun *star;	/* the lookup tables of the joins (NULL: none) */
	uint32		nsources;
	Snapshot	snap;
	SiftAggScan **scan;			/* of each source, begun by the first morsel of it */
	SiftAggParReader *reader;
	SiftAggScanStats stats;
	SiftAggScanStats seen;
	AggAccOp    *op;
	struct ParLocal *cur;
	void		(*relief) (void *arg);	/* what the scan runs after a batch: the participant hands over what it holds over its share */
	SiftAggRecPut dist_put;
	void	   *relief_arg;
	bool		lean;			/* the COUNT(DISTINCT) aggregates are those of agg/par/ffi.h */
	bool		has_tail;		/* a record of a group may have bytes after its accumulators (tail_build) */
} ParEnv;

typedef struct ParLocal
{
	ParEnv	   *env;
	MemoryContext cx;
	SiftAggGroup *g;
	bool		scanning;
	uint64		growth;
	SiftDistCache *seen;
	uint8	   *rec;
	Size		rec_cap;
	SiftAggParDistOut *dist_out;	/* a participant that scans: its COUNT(DISTINCT) rows (agg/par/ffi.h) */
	SiftAggParDist *dist;		/* the owner of a partition: the values of its COUNT(DISTINCT) aggregates (agg/par/ffi.h) */
	SiftHugeBytes keys;
	SiftHugeBytes tail;			/* the bytes after the accumulators of the record in hand */
} ParLocal;

#define SIFT_UN_COLS_MAX	SIFT_VEXPR_MAX_REGS

/* One batch of rows with their arrays, immutable from the leader's feed until the release of its slot */
typedef struct SiftUnSlot
{
	uint32		n;				/* the rows */
	uint32		nelems;			/* the elements of their arrays */
	int			ncols;
	int			nel;			/* the columns of the element */
	SiftVec		col[SIFT_UN_COLS_MAX];
	SiftVec		elem[SIFT_UN_ELEMS_MAX];	/* those the statement reads; the others are empty */
	const uint64 *emask;		/* the elements that pass the quals of the element (nelems bits); NULL: all of them */
	uint64		mask[SIFT_VEC_WORDS];	/* the rows that take part, those the index cannot hold left out */
	uint64		doc_valid[SIFT_VEC_WORDS];
	uint32		lengths[SIFT_VEC_LEN];
	uint32		offsets[SIFT_VEC_LEN + 1];
	uint32		block_off[SIFT_VEC_LEN / 64 + 1];
	/* what the vectors point to: the leader makes it, and grows it for a batch that needs more */
	void	   *data[SIFT_UN_COLS_MAX];
	uint64	   *valid[SIFT_UN_COLS_MAX];
	void	   *edata[SIFT_UN_ELEMS_MAX];
	uint64	   *evalid[SIFT_UN_ELEMS_MAX];
	uint64	   *ebits;
	MemoryContext strings;
} SiftUnSlot;

/* The pairs of the slot into p, until halt (when given) refuses a batch: the rows of the slot in the order of the serial run */
extern void sift_un_slot_pairs(SiftUnPairs *p, const SiftUnSlot *sl, bool left, const SiftParWords *halt);

/* Whether the statement is one the threads fold: an unnest of an array or of the leaves of a jsonb array (jsonb_array_elements, jsonb_to_recordset) with keys and arguments that are plain columns of the table or the element, as agg/par/ffi.h says */
extern bool sift_par_unnest_shape(const SiftAggSpec *spec, SiftParWordShape *sh);

typedef struct SiftParUnnest SiftParUnnest;

/* The sink, pairs and pipe of each of nthreads threads, over the pipe of the leader (the types of whose fact slots are the ncols columns of the slot, then the nel of the element, those of eused the pairs gather) */
extern SiftParUnnest *sift_par_unnest_new(MemoryContext cx, const SiftParWordShape *sh, const SiftAggPipe *pipe, bool left, int nthreads, int ncols, int nel, uint32 eused);
/* Thread `worker`: the words of the pairs of the slot, valid until its next call; SIFT_ERR_SERIAL, SIFT_ERR_ARENA_FULL leave the slot to the leader */
extern bool sift_par_unnest_batch(SiftParUnnest *un, int worker, const SiftUnSlot *sl, SiftErr *err, SiftParGroupBatch *out);

typedef struct SiftParDistinctSpec
{
	uint8		kw;				/* the words of the key (0 with no text: no key) */
	bool		kstr;			/* and a text key */
	uint8		nsum;			/* the sums of 64-bit arguments, of the rows of the group */
	bool		vstr;			/* the counted value is a text (else a 64-bit word) */
	bool		novalue;		/* nothing is counted: only the rows, sums and text extremes of the groups (a key is needed) */
	uint8		nmm;			/* the minimums and maximums of a text column of the rows of a group */
	uint8		mm_max;			/* bit m: the aggregate m is a maximum */
	uint32		direct_n;		/* a key of one word, in direct_n values from direct_lo: 0 for none */
	int64		direct_lo;
} SiftParDistinctSpec;

#define SIFT_PAR_DISTINCT_MM_MAX	4

/* The rows of a unit of the scan: the key words of column j in key[j][0..n), the text keys in kstr[0..n), the sum arguments m in sum[m][0..n), and the counted values */
typedef struct SiftParDistinctBatch
{
	uint32		n;
	const uint64 *key[SIFT_PAR_GROUP_KEY_WORDS];
	const SiftStrRef *kstr;
	const uint64 *sum[SIFT_PAR_GROUP_MAX_SUM];
	const uint64 *val;			/* a word value: vnull[i] says it is NULL (vnull may be NULL: none is) */
	const uint8 *vnull;
	const SiftStrRef *vstr;		/* a text value: the length SIFT_STR_NULL is a NULL */
	const SiftStrRef *mm[SIFT_PAR_DISTINCT_MM_MAX];	/* the texts of the minimums and maximums: the length SIFT_STR_NULL is a NULL, which they leave out */
} SiftParDistinctBatch;

typedef struct SiftParDistinctHooks
{
	/* Thread `worker`: the rows of the items [lo, hi), in memory of scratch that is valid until the next call; false, with err filled, when it cannot (the run is then not an answer) */
	bool		(*fill) (void *arg, int worker, uint32 lo, uint32 hi, SiftArena *scratch, SiftParDistinctBatch *out, SiftErr *err);
	/* NULL or, after SIFT_ERR_WORK_MEM (the run is no answer), the items that are not done */
	void		(*overflow) (void *arg, const SiftParRange *left, uint32 nleft);
	void	   *arg;
} SiftParDistinctHooks;

typedef struct SiftParDistinct SiftParDistinct;

/* NULL, with err set, when an arena is too small for the first tables */
extern SiftParDistinct *sift_par_distinct_create(SiftParArenas *ar, const SiftParDistinctSpec *spec, const SiftParDistinctHooks *hooks, SiftErr *err);

/* The operator: sift_par_run(cfg, &sift_par_distinct_ops, d, ar, rel) */
extern const SiftParOps sift_par_distinct_ops;

/* A group of the answer: its key, its rows (a row with a NULL value is one), the sums of them, and the distinct values of its rows (NULL not counted) */
typedef struct SiftParDistinctRow
{
	uint64		key[SIFT_PAR_GROUP_KEY_WORDS];
	const uint8 *str;
	uint32		len;
	uint64		rows;
	uint64		sum[SIFT_PAR_GROUP_MAX_SUM];
	uint64		distinct;
	SiftStrRef	mm[SIFT_PAR_DISTINCT_MM_MAX];	/* the text of each minimum or maximum: p NULL when no row had one */
} SiftParDistinctRow;

/* After a run that is an answer: every group once (with no key, one group, also with no rows) */
extern void sift_par_distinct_each(const SiftParDistinct *d, void (*fn) (void *arg, const SiftParDistinctRow *row), void *arg);

/* The OR of the nbits bitsets (nwords words each) over the words of thread t of nthreads, into out (when not NULL); returns the bits set in them */
extern uint64 sift_par_distinct_bits_or(const uint64 *const *bits, int nbits, uint32 nwords, int t, int nthreads, uint64 *out);

#define PAR_SIGN_FLIP	(UINT64CONST(1) << 63)

struct ParKind;

/* The leaves a thread decodes of every granule, and what the operator of the statement makes of them */
typedef struct ParShape
{
	const struct ParKind *kind;
	bool		table;			/* the leaves are those of a sift_table: a text is the datum of its cell */
	int			nleaves;
	int			leaf_cap;
	int		   *leaf;
	bool	   *codes;	/* the leaf is a text read as the codes of the dictionary of the granule when it has one */
	int			nk;
	ParSrc		key_src[SIFT_PAR_GROUP_MAX_KEYS];
	int			nsum;
	ParSrc		sum_src[SIFT_PAR_GROUP_MAX_SUM];
	SiftParGroupSpec gs;
	SiftParDistinctSpec ds;		/* distinct: the keys (words, then the text), the sums and the counted value */
	int			val_at;			/* distinct: the leaf of the counted value */
	int			mm_at[SIFT_PAR_DISTINCT_MM_MAX];	/* distinct: the leaf of each text minimum or maximum */
	bool		ktext[SIFT_PAR_GROUP_MAX_KEYS];	/* the key is a text, else an integer */
	bool		dist_knulls;	/* distinct: trailing key word holds per-key integer NULL bitmask */
	int			nq;
	const ParQual *q;	/* the quals no scan key says, which a thread runs on the leaves it decoded */
	SiftParRowsSpec rs;			/* rows */
	int			rkey_at[SIFT_PAR_ROWS_MAX_KEYS];
} ParShape;

/* The memory of a thread: what it needs at least (so that the statement can start), and what it would like */
typedef struct ParSizes
{
	size_t		scratch;
	size_t		work;
	size_t		state_min;
	size_t		state_want;
} ParSizes;

struct SiftAggParScan
{
	MemoryContext cx;
	const SiftAggSpec *spec;
	SiftAggGroup *g;
	SiftAggAccIn *acc;
	SiftAggRows *rows;
	SiftAggScanStats *stats;
	Relation	index;
	SiftPinWin *win;
	ParShape	sh;
	void	   *op;				/* the operator of the kind, made when the threads start */
	bool		finishing;
	uint32		next_job;		/* the first granule of the window the ring has not been fed yet */
	uint32	   *job_of;			/* the granule of the window that each item of the ring holds */
	uint32		npending;
	uint32	   *pending;		/* the granules a thread left to the leader */
	struct
	{
		uint64		rows;
		char		pad[56];
	}			w[SIFT_PAR_MAX_THREADS];
};

typedef struct ParKind
{
	/* Whether the statement is of this kind: fills the shape and the leaves (first: the leaf of each attribute; NULL when only the shape is asked for) */
	bool		(*shape) (const SiftAggSpec *sp, const int *first, ParShape *sh);
	void		(*sizes) (const ParShape *sh, uint32 groups_est, uint64 rows, int nthreads, ParSizes *sz);
	/* The operator, in the arenas; NULL with err set when it does not fit them. The leaves are read through the hooks that take p */
	void	   *(*create) (SiftAggParScan *p, SiftParArenas *ar, uint64 rows, SiftErr *err);
	const SiftParOps *ops;
	/* The leader, once the window exists (NULL: nothing to set up): what the window tracks of the granules the kind needs */
	void		(*setup) (SiftAggParScan *p);
	/* The leader, before a granule of the window is fed (NULL: none is left out): whether no row of it can be in the answer */
	bool		(*skip) (SiftAggParScan *p, uint32 job);
	/* The leader, after a run that every row went through: the answer into the groups or rows of the statement (NULL: the operator's finish did it) */
	void		(*done) (SiftAggParScan *p);
	void		(*partial) (SiftAggParScan *p);
	/* The operator hands what it folded to the leader when memory runs out (the rest of the items go to the scan); else the whole window is replayed */
	bool		drains;
	/* What the threads find joins what the scan found exactly (the K best rows of both are the K best of all): rows the scan read itself are no reason to replay the granules of the window */
	bool		merges;
} ParKind;

/* The rows of a granule that a thread folds, and their leaves decoded */
typedef struct ParLoad
{
	uint32		n;				/* the rows of the granule */
	uint32		nact;			/* the rows that pass */
	bool		table;			/* the leaves are those of a sift_table (ParShape) */
	uint64	   *active;			/* the bitmap of the rows that pass */
	ColView    *cv;
} ParLoad;

#define SIFT_KEYTAB_NONE	UINT32_MAX
#define SIFT_KEY_HEAD		3

typedef struct SiftKeyShape
{
	uint8		kw;				/* the words of a key */
	bool		str;			/* and a text */
	uint8		npay;			/* the words of an entry that belong to the caller */
} SiftKeyShape;

typedef struct SiftTabKey
{
	uint64		h;				/* sift_key_hash of the rest */
	const uint64 *w;
	const uint8 *p;
	uint32		len;
} SiftTabKey;

typedef struct SiftKeyTab
{
	SiftArena  *a;
	SiftKeyShape sh;
	bool		borrow;
	uint32		ew;
	uint32		payoff;			/* the words of an entry before those of the caller */
	uint32		count;
	uint32		ecap;
	uint32		scap;
	uint64	   *ent;
	uint64	   *slot;
	uint32		direct_n;
	uint64		direct_lo;
} SiftKeyTab;

/* The hash of a key: the words and the bytes, in an order that makes {1, "a"} and {"a", 1} two keys of two shapes, not one */
extern uint64 sift_key_hash(const SiftKeyShape *sh, const uint64 *w, const uint8 *p, uint32 len);

/* false when the arena has no room for the first entries */
extern bool sift_keytab_init(SiftKeyTab *t, SiftArena *a, SiftKeyShape sh, bool borrow);

/* The keys of one word, lo .. lo + n - 1 (as words: a negative lo wraps); false when the arena has no room for the entries */
extern bool sift_keytab_init_direct(SiftKeyTab *t, SiftArena *a, SiftKeyShape sh, int64 lo, uint32 n);

/* The number of the key (k->h is its hash), a new one when it is new; SIFT_KEYTAB_NONE when the arena has no room (a direct table: the key is out of its range): the table is then as it was */
extern uint32 sift_keytab_intern_hashed(SiftKeyTab *t, const SiftTabKey *k);

#endif	/* SIFT_AGG_PAR_FFI_H */
