/*
 * agg/order/bsort.h - reusable parallel external columnar block sorter (SiftBlockSort).
 *
 * Replaces per-subsystem PG Tuplesort fallbacks across group spill skew, exact COUNT(DISTINCT)
 * spill, window partition spill, Top-N (K > 100K / TEXT / NUMERIC), Sift Sort (rank.c),
 * DISTINCT ON spill, and ordered-set / DISTINCT / ORDER BY aggregates.
 *
 * Rows accumulate in contiguous block buffers (24-byte entry index with cached leading key k0
 * plus packed byte arena) strictly bounded by the caller's memory budget. Pure-C native key
 * runs sort in parallel on core/par/pool compute threads; overflow runs and their headers stream to temporary
 * files and merge via a bounded-memory k-way min-heap
 * (with automatic multi-pass merge when fan-in would exceed budget).
 */
#ifndef SIFT_AGG_ORDER_BSORT_H
#define SIFT_AGG_ORDER_BSORT_H

#include "postgres.h"

#include "access/attnum.h"
#include "access/tupdesc.h"
#include "executor/tuptable.h"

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

/* Records ordered by their bytes, as memcmp and then the shorter first: begin_raw with sift_bsort_bytes_cmp, rows put by sift_bsort_put_bytes */
extern int	sift_bsort_bytes_cmp(const uint8 *a, uint32 alen, uint64 ak0, const uint8 *b, uint32 blen, uint64 bk0, void *arg);
extern void sift_bsort_put_bytes(SiftBlockSort *s, const void *data, uint32 len);

/*
 * PostgreSQL TupleDesc / SortSupport block sort: stores compact MinimalTuples in the block
 * arena and caches by-value leading key k0 in the 24-byte index entry to avoid tuple deforming.
 */
extern SiftBlockSort *sift_bsort_begin_tuple(MemoryContext parent, TupleDesc desc, int nkeys,
											 const AttrNumber *attnos, const Oid *sortops,
											 const Oid *collations, const bool *nulls_first,
											 uint64 budget, int64 bound, bool random_access);
extern void sift_bsort_set_bound(SiftBlockSort *s, int64 bound);
extern void sift_bsort_put_slot(SiftBlockSort *s, TupleTableSlot *slot);
extern bool sift_bsort_get_slot(SiftBlockSort *s, bool forward, TupleTableSlot *slot);

/* Common lifecycle and cursor controls */
extern void sift_bsort_finish(SiftBlockSort *s);
extern bool sift_bsort_skip(SiftBlockSort *s, int64 n);
extern void sift_bsort_rescan(SiftBlockSort *s);
extern void sift_bsort_mark(SiftBlockSort *s);
extern void sift_bsort_restore(SiftBlockSort *s);
extern void sift_bsort_end(SiftBlockSort *s);

typedef struct SiftBsStats
{
	uint64		initial_runs;
	uint64		peak_headers;
	uint64		fan;
	uint64		budget;
	uint64		peak_bytes;
	uint64		input_buffer;
	uint64		run_comparisons;
	uint64		merge_comparisons;
	uint64		merge_rows;
	uint64		run_bytes;
	uint64		written;
	uint64		read;
} SiftBsStats;

extern const SiftBsStats *sift_bsort_stats(const SiftBlockSort *s);
extern bool sift_bsort_spilled(const SiftBlockSort *s);
extern uint64 sift_bsort_nrows(const SiftBlockSort *s);
extern uint64 sift_bsort_spilled_bytes(const SiftBlockSort *s);

#endif							/* SIFT_AGG_ORDER_BSORT_H */
