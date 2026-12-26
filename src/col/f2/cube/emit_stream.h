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
#define SIFT_EMIT_STREAM_NPOOLS	15

typedef struct SiftEmitStream SiftEmitStream;

/* Parallel merge shard mode & leader stitch helpers (emit_stream.c / merge_par.c) */
#define SIFT_PAR_SHARD_MAGIC	UINT32_C(0x53504D31)
#define SIFT_PAR_SHARD_L1_OFF64	(1U << 0)
#define SIFT_PAR_SHARD_OFF64	(1U << 1)

typedef struct SiftParShardFooter
{
	uint32		magic;
	uint32		flags;
	uint32		nkeys;
	uint32		nnodes;
	uint32		nyears;
	uint32		ndays;
	uint32		nexcl_keys;
	uint32		nexcl_years;
	uint32		nexcl_months;
	uint32		nexcl_dbs;
	uint64		l1_off;
	uint64		l1_len;
	uint64		l1_desc_off;
	uint64		l1_desc_len;
	uint64		l1_hi_off;
	uint64		l1_hi_len;
	uint64		topk_off;
	uint64		topk_len;
	uint64		mm_off;
	uint64		mm_len;
	uint64		l2_off;
	uint64		l2_len;
	uint64		root_off;
	uint64		root_len;
	uint64		year_off;
	uint64		year_len;
	uint64		year_desc_off;
	uint64		year_desc_len;
	uint64		day_off;
	uint64		day_len;
	uint64		day_desc_off;
	uint64		day_desc_len;
	uint64		excl_off;
	uint64		excl_len;
	uint64		excl_key_off;
	uint64		excl_key_len;
	uint64		excl_year_off;
	uint64		excl_year_len;
	uint64		excl_month_off;
	uint64		excl_month_len;
	uint64		excl_db_off;
	uint64		excl_db_len;
} SiftParShardFooter;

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
extern void sift_scope_merge_key_range(const SiftScopeMergeJob *job, const uint32 *slice_base,
									   const uint32 *depth, uint32 nrings, bool wide,
									   uint32 key_lo, uint32 key_hi, SiftEmitStream *st, MemoryContext root_cx);

/* Streams a SiftScopePool sequentially to out and closes it immediately */
extern void sift_scpool_stream_and_close(SiftScopeWrite *out, SiftScopePool *p);

/* Streaming join/copy & L1 coalescing helpers (join.c / join_coal.c) */
typedef enum SiftCoalMemMode
{
	SIFT_COAL_MEM_EXACT = 0,
	SIFT_COAL_MEM_BLOOM = 1,
	SIFT_COAL_MEM_RANGE = 2
} SiftCoalMemMode;

extern void sift_l1_encode_full_ex(StringInfo blk, SiftScopeL1Node *d, const SiftScopeGranRef *refs, uint32 nrefs,
								   const int64 *members, uint32 nmembers, const char *raw_bloom, uint32 raw_bloom_len,
								   const SiftScopeCubeAcc *all, const SiftScopeMonthTable *months, const SiftScopeDayTable *days,
								   const SiftScopeCubeAcc *excl_all, const SiftScopeMonthTable *excl_months,
								   const SiftScopeDayTable *excl_days, uint32 top2_min_rows);
extern bool sift_join_key_stream(SiftEmitStream *st, const SiftScopeBuildSpec *spec, int64 key,
								 const SiftJoinSrc *src, uint32 nsrc, const uint32 *depth, uint32 nrings,
								 bool wide, bool coalesce_nodes, SiftJoinRefFn ref_fn, void *ref_arg);

/* Shared emit helpers exported by emit.c */
extern uint64 sift_emit_begin_section(SiftScopeWrite *out, SiftScopeSecEntry *dir, uint32 *nsec, uint16 tag);
extern void sift_emit_end_section(SiftScopeWrite *out, SiftScopeSecEntry *dir, uint32 *nsec, uint64 start);

#endif							/* SIFT_COL_SCOPE_EMIT_STREAM_H */
