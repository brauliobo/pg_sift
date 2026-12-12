/*
 * agg/order/bsort_int.h - private structures and cross-file helpers for SiftBlockSort
 * (shared between bsort.c and bsort_merge.c).
 */
#ifndef SIFT_AGG_ORDER_BSORT_INT_H
#define SIFT_AGG_ORDER_BSORT_INT_H

#include "postgres.h"

#include "access/htup_details.h"
#include "miscadmin.h"
#include "storage/buffile.h"
#include "utils/memutils.h"
#include "utils/sortsupport.h"

#include "agg/order/bsort.h"
#include "core/memtrack.h"

#define BSORT_MIN_BUDGET	((uint64) 64 * 1024)
#define BSORT_TAPE_BYTES	(2 * (BLCKSZ + 1024))
#define BSORT_READ_BUF		4096
#define BSORT_INIT_ENTRIES	256
#define BSORT_INIT_ARENA	(16 * 1024)
#define BSORT_PAR_MIN_ROWS	8192
#define BSORT_PAR_CHUNK		4096
#define BSORT_K0_NULL_FLAG	UINT32_C(0x80000000)
#define BSORT_LEN_MASK		UINT32_C(0x7FFFFFFF)
#define BSORT_RUN_HDR_BYTES	(sizeof(uint32) + sizeof(uint64))

typedef struct BsEntry
{
	uint64		k0;
	uint64		off;
	uint32		len_flags;
	uint32		pad;
} BsEntry;

typedef struct BsRun
{
	int			fileno;
	off_t		offset;
	uint64		nrows;
	uint64		bytes;
} BsRun;

StaticAssertDecl(sizeof(BsRun) <= 32, "block sort run header");

typedef struct BsTape
{
	BufFile    *data;
	BufFile    *headers;
	uint64		nruns;
} BsTape;

typedef struct BsMergeRun
{
	BsRun		run;
	uint8	   *buf;
	uint32		buf_cap;
	uint32		buf_pos;
	uint32		buf_len;
	uint64		cur_k0;
	uint32		cur_len_flags;
	uint8	   *cur_row;
	uint32		cur_cap;
} BsMergeRun;

typedef struct BsRandPos
{
	uint64		idx;
	bool		eof;
	int			prev_fileno;
	off_t		prev_offset;
	int			last_fileno;
	off_t		last_offset;
	int			next_fileno;
	off_t		next_offset;
} BsRandPos;

typedef struct BsRandHdr
{
	int32		prev_fileno;
	uint32		len;
	int64		prev_offset;
} BsRandHdr;

struct SiftBlockSort
{
	MemoryContext cx;
	MemoryContext cmp_cx;
	uint64		budget;
	uint32		run_rows;
	SiftBsStats stats;
	int64		bound;
	bool		random_access;
	bool		parallel_safe;
	bool		is_tuple;
	bool		finished;

	/* Raw-mode comparator */
	SiftBsRawCmp raw_cmp;
	void	   *raw_arg;

	/* Tuple-mode metadata */
	TupleDesc	desc;
	int			nkeys;
	AttrNumber *attnos;
	SortSupportData *ssup;
	bool		k0_byval;
	TupleTableSlot *cmp_a;
	TupleTableSlot *cmp_b;
	uint32		cmp_ops;

	/* In-memory run block buffer */
	BsEntry    *entries;
	uint64		nrows;
	uint64		entries_cap;
	uint8	   *arena;
	uint64		arena_used;
	uint64		arena_cap;

	BsTape		tape;
	BsRun		output;
	uint32		row_bytes;
	uint64		spilled_bytes;
	uint64		total_rows;

	/* k-way merge state */
	BsMergeRun *mruns;
	uint32		nmruns;
	uint32	   *heap;
	uint32		heap_n;
	bool		heap_pop_pending;
	uint32		heap_top_run;
	uint64		emitted;

	/* Random-access materialized file (when spilled && random_access) */
	BufFile    *rand_file;
	BsRandPos	rpos;
	BsRandPos	rmark;

	/* Aligned output copy buffer (valid until next read) */
	uint8	   *out_buf;
	uint32		out_cap;
};

/* Cross-file helpers (bsort.c <-> bsort_merge.c) */
extern int	bsort_compare_rows(SiftBlockSort *s, const uint8 *a, uint32 alen_flags, uint64 ak0,
							   const uint8 *b, uint32 blen_flags, uint64 bk0);
extern void bsort_sort_in_memory(SiftBlockSort *s);

extern void bsort_spill_current_run(SiftBlockSort *s);
extern bool bsort_try_prune_bound(SiftBlockSort *s);
extern void bsort_merge_runs(SiftBlockSort *s);
extern void bsort_tape_close(BsTape *tape);
extern void bsort_heap_free_runs(SiftBlockSort *s);

static inline uint64
bsort_memory(SiftBlockSort *s)
{
	uint64		used = MemoryContextMemAllocated(s->cx, true);

	s->stats.peak_bytes = Max(s->stats.peak_bytes, used);
	return used;
}

static inline bool
bsort_fits(SiftBlockSort *s, uint64 extra)
{
	uint64		tape = s->tape.data == NULL ? BSORT_TAPE_BYTES : 0;

	return bsort_memory(s) + extra + tape + SIFT_MEM_EXACT_BLOCK <= s->budget;
}

#endif							/* SIFT_AGG_ORDER_BSORT_INT_H */
