#ifndef SIFT_AGG_STAR_FFI_H
#define SIFT_AGG_STAR_FFI_H
#include "postgres.h"
#include "core/host.h"
#include "agg/planning.h"
#include "agg/ffi.h"
#include "agg/star/star.h"
#include "access/skey.h"
#include "utils/relcache.h"
#include "agg/ext.h"
#include "executor/tuptable.h"
#include "utils/typcache.h"
#include "executor/executor.h"
#include "agg/join/ffi.h"
#include "agg/accumulator.h"
#include "nodes/extensible.h"
#include "core/cachebudget.h"
#include "access/genam.h"
#include "utils/sortsupport.h"
typedef struct SiftStarRadix
{
	MemoryContext cx;
	SiftSpillSet *parts;		/* radix-partitioned non-NULL-key rows (nparts partitions) */
	SiftSpillSet *nulls;		/* 1-partition spill set for NULL-key rows of preserved dims */
	uint32		nparts;
	uint32		nnull;
	uint64		nrows;
	uint64		bytes;
	uint8	   *scan_buf;
	uint32		scan_cap;
	SiftBytes	rec;
	bool		has_pending;
	SiftStarRow pend_row;
	MemoryContext pend_cx;
} SiftStarRadix;
typedef void (*SiftStarUnmatchedFn) (void *ctx, int d, const SiftStarDim *batch);
extern bool sift_agg_star_fit_raw_push(const SiftAggXDim *xd, const SiftStarDim *d, int k, SiftStarPush push, SiftStarPush *out);
extern bool sift_agg_star_fit_push(const SiftAggXDim *xd, const SiftStarDim *d, int k, SiftStarPush *out);
struct SiftStarDim;
struct SiftStarProbe;
typedef struct SiftStarLazy SiftStarLazy;
extern uint32 sift_star_lazy_probe(struct SiftStarDim *d, const struct SiftStarProbe *p, uint32 *match);
extern void sift_star_lazy_close(SiftStarLazy *lz);
typedef struct StarCell
{
	SiftStarCls cls;
	Oid			typid;
	bool		native;
	int16		typlen;
} StarCell;
typedef struct StarRead
{
	SiftStarShape shape;
	StarCell	key[SIFT_STAR_MAX_KEYS];
	StarCell	pay[SIFT_STAR_MAX_PAY];
	TypeCacheEntry *range_tc;
} StarRead;
typedef struct SiftAggStarRun SiftAggStarRun;
struct CustomScanState;
struct SiftAggFirstRow;
struct SiftAggScanSrc;
typedef enum SiftStarOpen
{
	SSO_DONE,					/* no pass is left */
	SSO_EMPTY,					/* the pass joins no fact row: an inner join of a dimension with no row of it */
	SSO_SCAN					/* the dimensions of the pass are read: scan the fact table */
} SiftStarOpen;
extern SiftAggStarRun *sift_agg_star_begin(const SiftAggExt *x, PlanState *const *children, struct CustomScanState *css, struct SiftAggFirstRow *first, MemoryContext cx);
extern void sift_agg_star_fact(SiftAggStarRun *r, const SiftAggSpec *spec, const SiftAggFoundFact *fact, const struct SiftAggScanSrc *src);
extern bool sift_agg_star_found_col(const SiftAggStarRun *r, int d, SiftAggCol *col);
extern SiftStarOpen sift_agg_star_open(SiftAggStarRun *r, uint32 pass, uint32 scans);
extern void sift_agg_star_open_raw(SiftAggStarRun *r);
extern bool sift_agg_star_next_raw(SiftAggStarRun *r);
extern PlanState *sift_agg_star_dim_ps(const SiftAggStarRun *r, int d);
extern const List *sift_agg_star_dim_states(const SiftAggStarRun *r);
extern bool sift_agg_star_joins_none(const SiftAggStarRun *r);
extern void sift_agg_star_scan_end(SiftAggStarRun *r, SiftAggPipe *p);
extern ScanKey sift_agg_star_scan_keys(SiftAggStarRun *r, Relation index, ScanKey keys, int nkeys, uint32 in_max, int *n);
extern int	sift_agg_star_attr_pushes(const SiftAggStarRun *r, int *att, const SiftAggXDim **xdim, const SiftStarDim **dim, int *key, SiftStarPush *push);
extern int	sift_agg_star_elem_pushes(const SiftAggStarRun *r, int *elem, const SiftStarDim **dim, int *key, SiftStarPush *push);
extern void sift_agg_star_attach(const SiftAggStarRun *r, SiftAggPipe *p);
extern bool sift_agg_star_one_pass(const SiftAggStarRun *r);
extern const SiftStarDim *sift_agg_star_dim_try(const SiftAggStarRun *r, int d);
#define STAR_MAX_PARTS	(1 << 16)
typedef struct SiftAggFirstRow
{
	PlanState  *ps;
	Relation	heap;
	ExprState  *qual;
} SiftAggFirstRow;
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
	SiftAggFirstRow *first;		/* the fact rows PostgreSQL reads when a dimension has no row (agg/star/ffi.h) */
	PlanState  *ps[SIFT_STAR_MAX_DIMS];
	struct SiftAggDimLeaves *leaves[SIFT_STAR_MAX_DIMS];	/* the rows of the plan from the leaves of an index of its table; NULL: from the plan */
	SiftStarDim dim[SIFT_STAR_MAX_DIMS];
	bool		have[SIFT_STAR_MAX_DIMS];
	StarPassDim pass[SIFT_STAR_MAX_DIMS];
	bool		read[SIFT_STAR_MAX_DIMS];	/* the plan has run: it is rescanned before it runs again */
	SiftAggFoundFact fact;		/* the fact scan whose found flags may answer a dimension (ops NULL: none) */
	const struct SiftAggScanSrc *fact_src;	/* fact scan source for lazy unnest safety checks (NULL when partitioned) */
	SiftAggFound *found[SIFT_STAR_MAX_DIMS];
	SiftAggFoundStats fstats;
	SiftKeyedDim *keyed_read;
	SiftDimTry *dc[SIFT_STAR_MAX_DIMS];	/* what the pass may keep of the dimension (agg/ffi.h) */
	bool		kept[SIFT_STAR_MAX_DIMS];	/* the table is an entry of the cache: pinned until the tables are freed, not freed with them */
	uint32		hits;			/* the dimensions read from the cache, and those read from the plan to be kept */
	uint32		built;
	bool		shared[SIFT_STAR_MAX_DIMS];	/* the table is the statement's, shared with the other nodes that join the same relation (agg/join/ffi.h): not this node's to free */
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
typedef struct LazyMemoKey
{
	int64		ival[SIFT_STAR_MAX_KEYS];
	uint32		soff[SIFT_STAR_MAX_KEYS];
	uint32		slen[SIFT_STAR_MAX_KEYS];
} LazyMemoKey;
typedef struct LazyMemoEntry
{
	uint64		hash;
	uint32		row;			/* 0 = cached miss, >= 1 = 1-based row in SiftStarDim */
	bool		used;
	LazyMemoKey key;
} LazyMemoEntry;
typedef struct LazySharedEnt
{
	uint64		hash;
	bool		used;
	bool		found;
	ItemPointerData tid;
	uint32		pay_valid;
	LazyMemoKey key;
	bool		pay_null[SIFT_STAR_MAX_PAY];
	int64		pay_i[SIFT_STAR_MAX_PAY];
	uint32		pay_off[SIFT_STAR_MAX_PAY];
	uint32		pay_len[SIFT_STAR_MAX_PAY];
} LazySharedEnt;
typedef struct LazySpec
{
	Oid			heap_relid, index_relid;
	ScanDirection dir;
	int			nkeys, ntb, nconst;
	AttrNumber	key_attnum[SIFT_STAR_MAX_KEYS];
	Oid			key_typid[SIFT_STAR_MAX_KEYS], key_coll[SIFT_STAR_MAX_KEYS];
	uint8		key_cls[SIFT_STAR_MAX_KEYS];
	AttrNumber	tb_attnum[SIFT_STAR_MAX_KEYS];
	Oid			tb_op[SIFT_STAR_MAX_KEYS], tb_coll[SIFT_STAR_MAX_KEYS];
	bool		tb_nulls_first[SIFT_STAR_MAX_KEYS];
	List	   *qual_nodes;
} LazySpec;
typedef struct LazyShared
{
	struct LazyShared *next;
	MemoryContext cx;
	Snapshot	snapshot;
	LazySpec	spec;
	int			npay;
	AttrNumber	pay_attnum[SIFT_STAR_MAX_PAY];
	uint8		pay_cls[SIFT_STAR_MAX_PAY];
	LazySharedEnt *ht;
	uint32		cap, used;
	char	   *arena;
	uint64		arena_used, arena_cap, budget;
} LazyShared;
struct SiftStarLazy
{
	MemoryContext cx, dim_cx, probe_cx;
	Relation	heap, index;
	bool		close_index;
	PlanState  *limit_ps, *iss_ps;
	Snapshot	snapshot;
	LazySpec	spec;
	IndexScanDesc iscan;
	IndexScanDesc range_iscan;
	bool		can_range;
	RegProcedure range_ge_proc, range_le_proc;
	TupleTableSlot *slot, *best_slot;
	ExprContext *econtext;
	ExprState  *qual;
	StarRead	rd;
	int			npay;
	ScanKeyData const_skey[SIFT_STAR_MAX_KEYS];
	AttrNumber	idx_col[SIFT_STAR_MAX_KEYS];
	uint8		col_to_key[SIFT_STAR_MAX_KEYS];
	RegProcedure key_eq_proc[SIFT_STAR_MAX_KEYS];
	AttrNumber	pay_attnum[SIFT_STAR_MAX_PAY];
	SortSupportData tb_ssup[SIFT_STAR_MAX_KEYS];
	LazyMemoEntry *memo;
	uint32		memo_cap;
	uint32		memo_used;
	char	   *memo_arena;
	uint64		memo_arena_used, memo_arena_cap, orig_budget;
	LazyShared *shared;
	bool		shared_hit;
	int8		shared_pay_map[SIFT_STAR_MAX_PAY];
	uint32		shared_pay_mask;
};
#endif	/* SIFT_AGG_STAR_FFI_H */
