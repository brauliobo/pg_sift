/*
 * col/f2/cube/emit_stream.h - O(1 key) streaming scope summary emitter (emit_stream.c).
 * Private to col/f2/cube/. Keeps per-key section payloads in LZ4-backed SiftScopePool
 * buffers and only compact fixed-size descriptor arrays in RAM, writing the exact
 * on-disk format of sift_emit_object() on finish.
 */
#ifndef SIFT_COL_SCOPE_EMIT_STREAM_H
#define SIFT_COL_SCOPE_EMIT_STREAM_H

#include "col/f2/cube/int.h"

struct SiftOptWriters;

/* Per-section inline cap before spilling to LZ4-backed BufFile (2 MiB * <=6 buffered sections <= 12 MiB inline) */
#define SIFT_EMIT_STREAM_POOL_CAP	(2U * 1024U * 1024U)

typedef struct SiftEmitStream SiftEmitStream;

typedef struct SiftEmitStreamStitch
{
	SiftScopeWrite *out;
	uint64		l1_start;
	bool		wide;
	uint32		nrings;
	bool		has_time;
	bool		has_excl;
	SiftScopeWrite *mm_wr;
	SiftScopeWrite *l2_wr;
	SiftScopeWrite *year_wr;
	SiftScopePool *year_desc_pool;
	uint32	   *nyears;
	SiftScopeWrite *day_wr;
	SiftScopePool *day_desc_pool;
	uint32	   *ndays;
	SiftScopeWrite *excl_wr;
	SiftScopePool *excl_key_pool;
	SiftScopePool *excl_year_pool;
	SiftScopePool *excl_month_pool;
	SiftScopePool *excl_db_pool;
	uint32	   *nexcl_keys;
	uint32	   *nexcl_years;
	uint32	   *nexcl_months;
	uint32	   *nexcl_dbs;
	uint32	   *nkeys;
	uint32	   *nnodes;
} SiftEmitStreamStitch;

/* Shared merge driver & key-range stream helper (merge.c / merge_par.c) */
typedef void (*SiftScopeMergeKeysFn) (const SiftScopeMergeJob *job, const uint32 *slice_base,
									  bool wide, SiftEmitStream *st, MemoryContext root_cx, void *arg);
typedef void (*SiftScopeMergeMonthsFn) (SiftScopeWrite *out, void *arg);

/* Streams a SiftScopePool sequentially to out and closes it immediately */
extern void sift_scpool_stream_and_close(SiftScopeWrite *out, SiftScopePool *p);

/* Shared emit helpers exported by emit.c */
extern uint64 sift_emit_begin_section(SiftScopeWrite *out, SiftScopeSecEntry *dir, uint32 *nsec, uint16 tag);
extern void sift_emit_end_section(SiftScopeWrite *out, SiftScopeSecEntry *dir, uint32 *nsec, uint64 start);

#endif							/* SIFT_COL_SCOPE_EMIT_STREAM_H */
