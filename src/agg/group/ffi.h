#ifndef SIFT_AGG_GROUP_FFI_H
#define SIFT_AGG_GROUP_FFI_H

#include "postgres.h"
#include "agg/ht/ht.h"
#include "agg/kern/kern.h"
#include "agg/vec.h"
#include "core/scan_types.h"
#include "commands/explain.h"
#include "executor/tuptable.h"
#include "agg/engine.h"
#include "utils/sortsupport.h"

/* The dictionary of a key column whose rows are codes (SVEC_DICT32): gen names the part it is of when it is the dictionary of the part (it is the same strings for every granule of the part), else 0 */
typedef struct SiftKeyDict
{
	SiftGranuleDict d;
	uint64		gen;
} SiftKeyDict;

#define SIFT_PACK_MAX_KEYS		12

typedef struct SiftPackSpec
{
	int			nk;
	uint8		width[SIFT_PACK_MAX_KEYS];
	bool		sign[SIFT_PACK_MAX_KEYS];
	uint8		shift[SIFT_PACK_MAX_KEYS];
} SiftPackSpec;

typedef struct SiftWideDictCache SiftWideDictCache;

typedef struct SiftWideBatch
{
	uint8	   *buf;
	size_t		cap;
	uint32	   *off;
	uint32	   *len;
	uint64	   *nulls;
	uint64	   *hash;
	uint16		cap_rows;
	SiftWideDictCache *dcache;
} SiftWideBatch;

#define SIFT_LOCK_SET_MAX	255

typedef struct SiftLockSet
{
	bool		built;
	bool		usable;			/* the first key of the K groups is a non-NULL integer in at most SIFT_LOCK_SET_MAX values */
	uint8		n;
	int64		v[SIFT_LOCK_SET_MAX];
} SiftLockSet;

typedef struct SiftAggOrder SiftAggOrder;

/* the next group of the node into the values and flags of slot (the node's tuple), false after the last */
typedef bool (*SiftAggGroupNext) (void *arg, TupleTableSlot *slot);

struct SiftAggSweep;
struct SiftAggScanSrc;

/* Every group next gives, sorted by spec->ord, or with a sweep the groups of its bands as they come, each band sorted; the sort lives in cx */
extern SiftAggOrder *sift_agg_order_run(MemoryContext cx, const SiftAggSpec *spec, TupleTableSlot *slot, struct SiftAggSweep *sweep, SiftAggGroupNext next, void *arg);
/* The sweep of the groups of the node in the order of its first order key (agg/ffi.h), NULL when it is not to be had */
extern struct SiftAggSweep *sift_agg_order_sweep(const SiftAggSpec *spec, const struct SiftAggScanSrc *src, int nsources, Snapshot snap, SiftAggScanStats *stats, TupleDesc desc);
/* The next group in order into the values and flags of slot: valid until the next call; false after the last */
extern bool sift_agg_order_next(SiftAggOrder *o, TupleTableSlot *slot);
/* The sort and its files end, and the sweep */
extern void sift_agg_order_end(SiftAggOrder *o);
/* EXPLAIN ANALYZE of an ordered node: Group Order, the groups sorted and their keys, the bands of a sweep, and the spills of the group tables */
extern void sift_agg_explain_groups(const SiftAggSpec *spec, const SiftAggOrder *o, uint64 spills, ExplainState *es);

#define SIFT_TOPK_MAX_K		65536
/* the value of the sort column item of the row being offered */
typedef Datum (*SiftTopKValue) (void *ctx, int item, bool *isnull);
typedef int (*SiftTopKCompare) (void *ctx, int item, Datum worst, bool isnull, SortSupport order);

typedef struct SiftGTopK SiftGTopK;

/* desc: the columns of a row; items: its sort columns and their order; ties: every row that ties the K-th stays too (after the K, in no order of their own) */
extern SiftGTopK *sift_gtopk_new(MemoryContext cx, uint32 k, TupleDesc desc, int nitems, const SiftAggTopKItem *items, bool ties);
/* the row (copied) in place of the worst row, or added; only after sift_gtopk_wants said true for it */
extern void sift_gtopk_put(SiftGTopK *t, const Datum *values, const bool *isnull);
/* the rows best first */
extern void sift_gtopk_finish(SiftGTopK *t);
extern uint32 sift_gtopk_count(const SiftGTopK *t);
/* the next row, best first, after sift_gtopk_finish: valid until the next call */
extern bool sift_gtopk_next(SiftGTopK *t, const Datum **values, const bool **isnull);

#endif
