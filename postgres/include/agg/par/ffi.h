#ifndef SIFT_AGG_PAR_FFI_H
#define SIFT_AGG_PAR_FFI_H
extern void (*const sift_vtbl_agg_exec_host_pg[])(void);
extern void (*const sift_vtbl_agg_plan_host_pg[])(void);
#include "postgres.h"
#include "miscadmin.h"
#include "agg/engine.h"
#include "core/scan_types.h"
#include "access/parallel.h"
#include "utils/rel.h"
#include "utils/snapshot.h"
#include "agg/ffi.h"
#include "agg/planning.h"
#include "agg/vec.h"
#include "core/sift.h"
#include "agg/ext.h"
#include "agg/accumulator.h"
#include "nodes/pathnodes.h"
#include "core/cachebudget.h"
#include "agg/gen/gen.h"
#include "agg/two/ffi.h"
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
typedef struct SiftParGroupRow
{
	uint64		key[SIFT_PAR_GROUP_KEY_WORDS];
	SiftStrRef	str[SIFT_PAR_GROUP_MAX_KEYS];
	uint64		count;
	uint64		sum[SIFT_PAR_GROUP_MAX_SUM];
} SiftParGroupRow;
typedef struct SiftParGroupBatch
{
	uint32		n;
	const uint64 *key[SIFT_PAR_GROUP_KEY_WORDS];
	const SiftStrRef *str[SIFT_PAR_GROUP_MAX_KEYS];
	const uint64 *arg[SIFT_PAR_GROUP_MAX_SUM];
} SiftParGroupBatch;
typedef struct SiftParGroupHooks
{
	bool		(*fill) (void *arg, int worker, uint32 lo, uint32 hi, SiftArena *scratch, SiftParGroupBatch *out, SiftErr *err);
	void		(*emit) (void *arg, int worker, const SiftParGroupRow *row);
	void		(*overflow) (void *arg, const SiftParRange *left, uint32 nleft);
	void	   *arg;
} SiftParGroupHooks;
typedef struct SiftParGroup SiftParGroup;
#define sift_par_group_create ((SiftParGroup *(*)(SiftParArenas *ar, const SiftParGroupSpec *spec, bool high_card, uint64 rows_bound, const SiftParGroupHooks *hooks, SiftErr *err)) sift_vtbl_agg_exec_host_pg[141])
extern const SiftParOps sift_par_group_ops;
typedef struct SiftAggParNode SiftAggParNode;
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
extern SiftAggParNode *sift_agg_par_node_begin(const SiftAggSpec *spec, TupleDesc desc, const SiftAggScanSrc *sources, int nsources, struct SiftAggStarRun *star, Snapshot snap, MemoryContext mcx, MemoryContext tuple_cx);
extern Size sift_agg_par_node_estimate(SiftAggParNode *pn, ParallelContext *pcxt);
extern bool sift_agg_par_node_next(SiftAggParNode *pn, Datum *values, bool *isnull);
extern void sift_agg_par_node_rows(SiftAggParNode *pn, struct SiftAggRows *rows, SiftAggScanStats *stats);
extern void sift_agg_par_node_end(SiftAggParNode *pn);
extern void sift_agg_par_node_summary(const SiftAggParNode *pn, SiftAggParSummary *out);
extern uint64 sift_agg_par_node_lookup_rows(const SiftAggParNode *pn);
#define SIFT_PAR_WORD_AGGS	16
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
#define sift_par_words_new ((SiftParWords *(*)(MemoryContext cx, const SiftParWordShape *sh, uint32 cap)) sift_vtbl_agg_exec_host_pg[151])
#define sift_par_words_reset ((void (*)(SiftParWords *w)) sift_vtbl_agg_exec_host_pg[153])
#define sift_par_words_sink ((void (*)(void *w, const SiftBatchSel *bs, SiftVec *const *keyvec, SiftVec *const *argvec)) sift_vtbl_agg_exec_host_pg[154])
#define sift_par_words_out ((void (*)(const SiftParWords *w, SiftParGroupBatch *out)) sift_vtbl_agg_exec_host_pg[152])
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
#define sift_par_win_run ((bool (*)(const SiftParWinSpec *sp, const SiftParWinItem *it, SiftErr *err)) sift_vtbl_agg_exec_host_pg[150])
typedef struct SiftAggParScan SiftAggParScan;
extern SiftAggParScan *sift_agg_par_begin(const SiftAggSpec *spec, SiftAggGroup *g, SiftAggRows *rows, SiftAggScanStats *stats, const int *first, Relation index, Snapshot snap, SiftPinPartOk part_ok, void *part_arg);
extern SiftPinWin *sift_agg_par_window(SiftAggParScan *p);
extern void sift_agg_par_end(SiftAggParScan *p);
struct ParLoad;
typedef struct ParSrc
{
	const SiftAggDerive *d;
	int			at;
	int			cond[SIFT_AGG_MAX_CASE];
} ParSrc;
#define par_src_ints ((bool (*)(const ParSrc *s, const struct ParLoad *ld, uint64 flip, uint64 *out)) sift_vtbl_agg_exec_host_pg[13])
#define par_src_strs ((void (*)(const ParSrc *s, const struct ParLoad *ld, SiftStrRef *out)) sift_vtbl_agg_exec_host_pg[14])
typedef struct SiftAggGSink SiftAggGSink;
typedef void (*SiftAggGSinkFold) (void *arg, const SiftParGroupRow *row);
extern SiftAggGSink *sift_agg_gsink_new(MemoryContext cx, const SiftParGroupSpec *gs, int nthreads, size_t bytes);
extern bool sift_agg_gsink_full(const SiftAggGSink *s);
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
	bool		(*fill) (void *arg, int worker, uint32 lo, uint32 hi, SiftArena *scratch, SiftParRowsBatch *out, SiftErr *err);
	void		(*emit) (void *arg, const SiftParRowsRow *row);
	void	   *arg;
} SiftParRowsHooks;
typedef struct SiftParRows SiftParRows;
#define sift_par_rows_create ((SiftParRows *(*)(SiftParArenas *ar, const SiftParRowsSpec *spec, const SiftParRowsHooks *hooks, SiftErr *err)) sift_vtbl_agg_exec_host_pg[143])
extern const SiftParOps sift_par_rows_ops;
#define SIFT_TS_NULL_WORD		UINT64_MAX
#define SIFT_TS_SIGN			(UINT64CONST(1) << 63)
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
#define sift_tseries_batch ((bool (*)(const SiftTsShape *sh, const SiftParCol *col, const uint64 *active, uint32 nact, int n, SiftArena *a, SiftErr *err, SiftParGroupBatch *out)) sift_vtbl_agg_exec_host_pg[199])
typedef struct SiftAggPinRun SiftAggPinRun;
typedef struct SiftAggPinCol
{
	int			leaf;
	bool		plain_int;
} SiftAggPinCol;
extern SiftPinWin *sift_agg_pinrun_window(SiftAggPinRun *r);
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
#define sift_agg_par_local_group ((SiftAggGroup *(*)(void *local)) sift_vtbl_agg_exec_host_pg[40])
#define sift_agg_granule_rows ((double (*)(PlannerInfo *root, RelOptInfo *rel, const SiftAggSpec *spec, const struct SiftAggAggPrice *scan)) sift_vtbl_agg_exec_host_pg[19])
typedef struct SiftAggParDistOut SiftAggParDistOut;
typedef struct SiftAggParDist SiftAggParDist;
#define sift_par_star_shape ((bool (*)(const SiftAggSpec *spec, SiftParWordShape *sh)) sift_vtbl_agg_exec_host_pg[146])
typedef struct SiftParStar SiftParStar;
#define sift_par_star_new ((SiftParStar *(*)(MemoryContext cx, const SiftParWordShape *sh, const SiftAggPipe *pipe, int nthreads)) sift_vtbl_agg_exec_host_pg[145])
#define sift_par_star_batch ((bool (*)(SiftParStar *st, int worker, const SiftParCol *fact, const uint64 *active, int n, SiftErr *err, SiftParGroupBatch *out)) sift_vtbl_agg_exec_host_pg[144])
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
	void	   *data[SIFT_UN_COLS_MAX];
	uint64	   *valid[SIFT_UN_COLS_MAX];
	void	   *edata[SIFT_UN_ELEMS_MAX];
	uint64	   *evalid[SIFT_UN_ELEMS_MAX];
	uint64	   *ebits;
	MemoryContext strings;
} SiftUnSlot;
#define sift_un_slot_pairs ((void (*)(SiftUnPairs *p, const SiftUnSlot *sl, bool left, const SiftParWords *halt)) sift_vtbl_agg_exec_host_pg[211])
#define sift_par_unnest_shape ((bool (*)(const SiftAggSpec *spec, SiftParWordShape *sh)) sift_vtbl_agg_exec_host_pg[149])
typedef struct SiftParUnnest SiftParUnnest;
#define sift_par_unnest_new ((SiftParUnnest *(*)(MemoryContext cx, const SiftParWordShape *sh, const SiftAggPipe *pipe, bool left, int nthreads, int ncols, int nel, uint32 eused)) sift_vtbl_agg_exec_host_pg[148])
#define sift_par_unnest_batch ((bool (*)(SiftParUnnest *un, int worker, const SiftUnSlot *sl, SiftErr *err, SiftParGroupBatch *out)) sift_vtbl_agg_exec_host_pg[147])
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
	bool		(*fill) (void *arg, int worker, uint32 lo, uint32 hi, SiftArena *scratch, SiftParDistinctBatch *out, SiftErr *err);
	void		(*overflow) (void *arg, const SiftParRange *left, uint32 nleft);
	void	   *arg;
} SiftParDistinctHooks;
typedef struct SiftParDistinct SiftParDistinct;
#define sift_par_distinct_create ((SiftParDistinct *(*)(SiftParArenas *ar, const SiftParDistinctSpec *spec, const SiftParDistinctHooks *hooks, SiftErr *err)) sift_vtbl_agg_exec_host_pg[139])
extern const SiftParOps sift_par_distinct_ops;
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
#define sift_par_distinct_each ((void (*)(const SiftParDistinct *d, void (*fn) (void *arg, const SiftParDistinctRow *row), void *arg)) sift_vtbl_agg_exec_host_pg[140])
#define sift_par_distinct_bits_or ((uint64 (*)(const uint64 *const *bits, int nbits, uint32 nwords, int t, int nthreads, uint64 *out)) sift_vtbl_agg_exec_host_pg[138])
#define PAR_SIGN_FLIP	(UINT64CONST(1) << 63)
struct ParKind;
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
	bool		(*shape) (const SiftAggSpec *sp, const int *first, ParShape *sh);
	void		(*sizes) (const ParShape *sh, uint32 groups_est, uint64 rows, int nthreads, ParSizes *sz);
	void	   *(*create) (SiftAggParScan *p, SiftParArenas *ar, uint64 rows, SiftErr *err);
	const SiftParOps *ops;
	void		(*setup) (SiftAggParScan *p);
	bool		(*skip) (SiftAggParScan *p, uint32 job);
	void		(*done) (SiftAggParScan *p);
	void		(*partial) (SiftAggParScan *p);
	bool		drains;
	bool		merges;
} ParKind;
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
#define sift_key_hash ((uint64 (*)(const SiftKeyShape *sh, const uint64 *w, const uint8 *p, uint32 len)) sift_vtbl_agg_exec_host_pg[131])
#define sift_keytab_init ((bool (*)(SiftKeyTab *t, SiftArena *a, SiftKeyShape sh, bool borrow)) sift_vtbl_agg_exec_host_pg[132])
#define sift_keytab_init_direct ((bool (*)(SiftKeyTab *t, SiftArena *a, SiftKeyShape sh, int64 lo, uint32 n)) sift_vtbl_agg_exec_host_pg[133])
#define sift_keytab_intern_hashed ((uint32 (*)(SiftKeyTab *t, const SiftTabKey *k)) sift_vtbl_agg_exec_host_pg[134])
#include "nodes/execnodes.h"
#include "agg/star/ffi.h"
typedef struct SiftAggState
{
	CustomScanState css;
	SiftAggSpec *spec;
	ExprState  *skip;			/* the OFFSET of a row Top-N (spec->skip), evaluated at each run */
	PlanState *fallback;
	PlanState *pg_fallback;
	int			eflags;
	int			path_avgs;
	bool		path_avgs_checked;
	bool		path_avgs_unsafe;
	int			nsources;
	SiftAggScanSrc *sources;		/* the index of the plan, or the index of each live partition of a partitioned table */
	MemoryContext gcx;
	MemoryContext rcx;
	MemoryContext pcx;			/* SiftAggSpec.part_finish: the groups of the partition part_at, given before the next one is read */
	MemoryContext rtkeys_cx;	/* runtime scan keys: reset on each bind_params so they outlive ExecScan's ResetExprContext without leaking per rescan */
	int			part_at;
	SiftAggGroup *group;
	SiftAggBudget budget;
	SiftAggBudget *exec_budget;
	SiftAggScanStats stats;
	SiftAggGpu	gpu;
	SiftAggStarRun *star;		/* the dimensions of a star join */
	uint32		star_passes;
	uint32		star_shared;
	bool		star_multipass;
	bool		star_preopened;
	SiftAggTopKRun *topk;
	SiftAggOrder *order;		/* the groups sorted for the pathkeys of the path (agg/group/ffi.h) */
	SiftAggSweep *sweep;		/* the groups read in the order of the zones of the first order key, a band at a time (agg/ffi.h) */
	SiftAggRows *rows;
	SiftAggRowBatch *row_batch;
	Datum	   *totals;			/* a row Top-N with aggregates of the whole set: their values, which every row it gives carries */
	bool	   *totals_null;
	bool		ran;
	bool		explain_only;
	bool		source_entered;
	bool		route_deferred;
	SiftAggFuseArm arm;			/* in the registry of the statement: arms of one index and one set of keys scan once */
	SiftAggParNode *par;			/* a parallel node: the participants' scan of the units of the index (agg/par/node.c) */
	int64		dict_shared0[2];	/* the backend's counts of shared dictionaries hit and missed when the node began */
} SiftAggState;
extern void exec_agg_explain(CustomScanState *node, List *ancestors, ExplainState *es);
#define exec_agg_use_postgres ((void (*)(SiftAggState *st)) sift_vtbl_agg_exec_host_pg[3])
extern void exec_agg_par_initialize(CustomScanState *node, ParallelContext *pcxt, void *coordinate);
extern void exec_agg_par_reinitialize(CustomScanState *node, ParallelContext *pcxt, void *coordinate);
extern void exec_agg_par_worker(CustomScanState *node, shm_toc *toc, void *coordinate);
extern void exec_agg_shutdown(CustomScanState *node);
#include "nodes/primnodes.h"
#include "nodes/extensible.h"
static inline SiftDateBin
sift_agg_datebin(const SiftAggBin *bin)
{
	return (SiftDateBin) {.stride_us = bin->stride_us,.origin = bin->origin,.date_source = bin->date_source,
		.out_date = bin->out_date,.stride_status = bin->status};
}
#define sift_datebin_raise ((void (*)(SiftDateBinStatus s)) sift_vtbl_agg_plan_host_pg[338])
typedef struct SiftWinCarry SiftWinCarry;
extern void sift_win_carry_put(SiftWinCarry *c, const SiftAggBatch *b);
typedef struct SiftWinPsKey
{
	int			slot;			/* the column of the input */
	bool		desc;
	bool		nulls_first;
	Oid			typid;
	Oid			collid;
} SiftWinPsKey;
typedef struct SiftWinPsSpec
{
	int			ncols;
	SiftVecType type[SIFT_AGG_MAX_COLS];
	int16		scale[SIFT_AGG_MAX_COLS];
	Oid			typid[SIFT_AGG_MAX_COLS];
	Oid			collid[SIFT_AGG_MAX_COLS];
	int			n_part;			/* 0: the whole input is one partition */
	int			*part_slot;
	int			n_ord;
	SiftWinPsKey *ord;
	uint64		max_bytes;
	uint64		keep;
} SiftWinPsSpec;
struct SiftAggWinx;
typedef struct SiftAggWindowSpec
{
	Oid			indexoid;
	Index		rti;
	SiftWindowSpec win;
	int			*part_slot;	/* the slots of the input of the keys and of the arguments of the functions (-1: none) */
	int			*ord_slot;
	int			*arg_slot;
	int			*arg2_slot;
	Oid			*arg_typid;
	Oid			*res_typid;
	int16		*arg_scale;
	Oid			*part_collid;
	Oid			*ord_collid;
	struct SiftAggWinx *winx;	/* a function has a FILTER or a numeric argument: SiftWinx runs the window (agg/win/x_glue.h), win has only its keys and the number of functions */
	bool		partsort;		/* the parts are sorted by the PARTITION BY keys only: each partition is sorted by the window order as it is read (agg/win/ffi.h) */
	bool		regroup;		/* with partsort: the parts are not sorted by the keys either: the rows of each partition are put together first (agg/win/par.h) */
	bool		empty;			/* the run condition of this execution lets no row pass */
	SiftWinPsSpec ps;
} SiftAggWindowSpec;
extern PGDLLIMPORT const CustomScanMethods sift_agg_window_plan_methods;
#define sift_agg_window_upper_paths ((void (*)(PlannerInfo *root, UpperRelationKind stage, RelOptInfo *input_rel, RelOptInfo *output_rel, void *extra)) sift_vtbl_agg_exec_host_pg[100])
typedef struct SiftAggWindowRun SiftAggWindowRun;
#endif /* SIFT_AGG_PAR_FFI_H */
