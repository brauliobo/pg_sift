#ifndef SIFT_AGG_ORDER_FFI_H
#define SIFT_AGG_ORDER_FFI_H

#include "postgres.h"
#include "access/attnum.h"
#include "access/tupdesc.h"
#include "executor/tuptable.h"
#include "lib/stringinfo.h"
#include "nodes/primnodes.h"
#include "nodes/extensible.h"
#include "nodes/parsenodes.h"
#include "nodes/plannodes.h"
#include "utils/sortsupport.h"
#include "varatt.h"

typedef struct SiftBlockSort SiftBlockSort;

/* Comparator for raw-byte mode: returns < 0, 0, > 0. Must be pure C when parallel_safe is true. */
typedef int (*SiftBsRawCmp) (const uint8 *a, uint32 alen, uint64 ak0,
							 const uint8 *b, uint32 blen, uint64 bk0, void *arg);

/*
 * Raw-byte block sort: stores caller-formatted records with a 64-bit leading key k0.
 * If parallel_safe is true, in-memory runs sort in parallel on sift_par_pool threads.
 * bound > 0 keeps only the top `bound` rows (in-memory pruning + run truncation).
 */
extern SiftBlockSort *sift_bsort_begin_raw(MemoryContext parent, uint64 budget, int64 bound,
										   bool random_access, bool parallel_safe,
										   SiftBsRawCmp cmp, void *cmp_arg);
extern void sift_bsort_put_raw(SiftBlockSort *s, uint64 k0, const void *data, uint32 len);
extern bool sift_bsort_next_raw(SiftBlockSort *s, const uint8 **out, uint32 *out_len);

/*
 * PostgreSQL TupleDesc / SortSupport block sort: stores compact MinimalTuples in the block
 * arena and caches by-value leading key k0 in the 24-byte index entry to avoid tuple deforming.
 */
extern SiftBlockSort *sift_bsort_begin_tuple(MemoryContext parent, TupleDesc desc, int nkeys,
											 const AttrNumber *attnos, const Oid *sortops,
											 const Oid *collations, const bool *nulls_first,
											 uint64 budget, int64 bound, bool random_access);
extern void sift_bsort_put_slot(SiftBlockSort *s, TupleTableSlot *slot);
extern bool sift_bsort_get_slot(SiftBlockSort *s, bool forward, TupleTableSlot *slot);

/* Common lifecycle and cursor controls */
extern void sift_bsort_finish(SiftBlockSort *s);
extern bool sift_bsort_skip(SiftBlockSort *s, int64 n);
extern void sift_bsort_rescan(SiftBlockSort *s);
extern void sift_bsort_mark(SiftBlockSort *s);
extern void sift_bsort_restore(SiftBlockSort *s);
extern void sift_bsort_end(SiftBlockSort *s);

extern bool sift_bsort_spilled(const SiftBlockSort *s);
extern uint64 sift_bsort_nrows(const SiftBlockSort *s);
extern uint64 sift_bsort_spilled_bytes(const SiftBlockSort *s);

typedef enum SiftCutKind
{
	SIFT_CUT_NONE,
	SIFT_CUT_ROWS,				/* the first n inputs */
	SIFT_CUT_RANK,				/* the inputs of rank <= n */
	SIFT_CUT_DENSE				/* the inputs of dense_rank <= n */
} SiftCutKind;

typedef struct SiftCut
{
	SiftCutKind kind;
	int32		n;
} SiftCut;

/* the cut a carries */
extern SiftCut sift_agg_cut_of(const Aggref *a);
/* a carries the cut */
extern void sift_agg_cut_mark(Aggref *a, SiftCut cut);
/* the cut as EXPLAIN shows it after the aggregate: [1:n], [rank <= n], [dense_rank <= n] */
extern void sift_agg_cut_desc(StringInfo buf, const Aggref *a);

/* the Sorts of many rows of a finished plan that runs the aggregate scan, by keys of few distinct values, as Sift Sort nodes */
extern void sift_agg_rank_sorts(PlannedStmt *stmt);
extern PGDLLIMPORT const CustomScanMethods sift_agg_rank_plan_methods;

typedef enum RankKeyKind
{
	RK_RANKED = 0,
	RK_DIRECT_I32,
	RK_DIRECT_I64,
	RK_DIRECT_U64,
	RK_RAW
} RankKeyKind;

#endif
