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

/* Starts a streaming emit: writes SEC_SCOPE_L0_SLICE and opens SEC_SCOPE_L1 directly on flat/stream. The stream lives in a child of parent; what it writes goes
   out in the context of this call, which finish is called in too (a writer of the caller may allocate there) */
extern SiftEmitStream *sift_emit_stream_begin(StringInfo flat, SiftScopeWrite *stream,
											  const SiftEmit *em, uint64 pool_limit, MemoryContext parent);

/* The section pools that have not spilled keep up to limit bytes each in memory (the builder's room once its own pools closed) */
extern void sift_emit_stream_raise_pools(SiftEmitStream *st, uint64 limit);
/* Share room across the unspilled section pools so a large section uses unused room without exceeding the budget */
extern void sift_emit_stream_share_room(SiftEmitStream *st, uint64 room);
extern void sift_emit_stream_set_budget(SiftEmitStream *st, SiftScopePoolBudget *budget);
extern uint64 sift_emit_stream_mem_used(const SiftEmitStream *st);

/* Optional: track peak allocated bytes of root_cx tree during streaming L1/key emission */
extern void sift_emit_stream_set_peak(SiftEmitStream *st, MemoryContext root_cx, uint64 *peak_bytes);

/* O(1) L1-RAM streaming per-key emission: emit one L1 node at a time directly to st->out, then finish the key */
extern void sift_emit_stream_key_begin(SiftEmitStream *st);
extern void sift_emit_stream_l1_node(SiftEmitStream *st, const SiftKeyNodeRec *nr);
extern void sift_emit_stream_key_finish(SiftEmitStream *st, SiftKeyRec *rec);
extern struct SiftOptWriters *sift_emit_stream_opt(SiftEmitStream *st);
extern bool sift_emit_stream_is_shard(const SiftEmitStream *st);
extern void sift_emit_stream_set_opt(SiftEmitStream *st, struct SiftOptWriters *opt);

/* Streams one key's L1 directly to out and TopK, MonthMap, L2, Year, DayBlock, Excl into section pools */
extern void sift_emit_stream_key(SiftEmitStream *st, SiftKeyRec *rec);

/* Finishes SEC_SCOPE_L1, streams remaining section pools out, writes tail sections and trailer, and frees state */
extern void sift_emit_stream_finish(SiftEmitStream *st, SiftEmit *em);

/* In a PG_CATCH after sift_error_take (core/tempfile.h): closes all open section pools and deletes the stream's MemoryContext without writing output */
extern void sift_emit_stream_abort(SiftEmitStream *st);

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

extern SiftEmitStream *sift_emit_stream_shard_begin(SiftScopeWrite *l1_out, bool wide, uint32 nrings,
													bool has_time, bool has_excl, uint64 pool_limit);
extern void sift_emit_stream_shard_finish(SiftEmitStream *st, SiftScopeWrite *out, SiftParShardFooter *ft);
extern void sift_emit_stream_stitch_info(SiftEmitStream *st, SiftEmitStreamStitch *info);
extern void sift_emit_stream_stitch_l1_desc(SiftEmitStream *st, const SiftScopeL1Node *d, uint32 hi, bool need_off64);
extern void sift_emit_stream_stitch_root(SiftEmitStream *st, SiftScopeL2Root *root,
										 const char *topk_bytes, uint32 topk_len, bool need_off64);

/* Shared merge driver & key-range stream helper (merge.c / merge_par.c) */
typedef void (*SiftScopeMergeKeysFn) (const SiftScopeMergeJob *job, const uint32 *slice_base,
									  bool wide, SiftEmitStream *st, MemoryContext root_cx, void *arg);
typedef void (*SiftScopeMergeMonthsFn) (SiftScopeWrite *out, void *arg);
extern void sift_scope_merge_with(const SiftScopeMergeJob *job, StringInfo out,
								  SiftScopeMergeKeysFn keys_fn, SiftScopeMergeMonthsFn months_fn, void *arg);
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

extern void sift_l1_encode_full(StringInfo blk, SiftScopeL1Node *d, const SiftScopeGranRef *refs, uint32 nrefs,
								const int64 *members, uint32 nmembers, const char *raw_bloom, uint32 raw_bloom_len,
								const SiftScopeCubeAcc *all, const SiftScopeMonthTable *months, const SiftScopeDayTable *days,
								const SiftScopeCubeAcc *excl_all, const SiftScopeMonthTable *excl_months,
								const SiftScopeDayTable *excl_days);
extern void sift_l1_encode_full_ex(StringInfo blk, SiftScopeL1Node *d, const SiftScopeGranRef *refs, uint32 nrefs,
								   const int64 *members, uint32 nmembers, const char *raw_bloom, uint32 raw_bloom_len,
								   const SiftScopeCubeAcc *all, const SiftScopeMonthTable *months, const SiftScopeDayTable *days,
								   const SiftScopeCubeAcc *excl_all, const SiftScopeMonthTable *excl_months,
								   const SiftScopeDayTable *excl_days, uint32 top2_min_rows);
extern bool sift_join_coalescible_state(SiftCoalMemMode amode, uint32 arefs, uint32 abloom_len, uint64 amembers,
										const SiftScopeL1Node *b);
extern bool sift_join_coalescible_pair(const SiftScopeL1Node *a, const SiftScopeL1Node *b);
extern bool sift_join_bloom_pair_candidate(SiftCoalMemMode amode, uint32 arefs, uint32 abloom_len,
										   const SiftScopeL1Node *b);
extern bool sift_join_bloom_union_fits(const char *cbloom, uint32 cbloom_len,
									   const SiftScopeL1Node *nd, const char *blk, uint32 blk_len);
extern bool sift_join_bloom_nodes_fit(const SiftScopeL1Node *a, const char *ablk, uint32 ablk_len,
									  const SiftScopeL1Node *b, const char *bblk, uint32 bblk_len);
extern void sift_join_coal_fold_members(const SiftScopeL1Node *nd, const char *blk, uint32 blk_len, bool first,
										SiftCoalMemMode *mode, int64 **cmembers, uint32 *ncmembers, uint32 *cmembers_cap,
										char **cbloom, uint32 *cbloom_len, uint64 *cbloom_members);
extern bool sift_join_key_has_coalescible(const SiftScopeMeta *m, const SiftScopeL2Root *root);
extern void sift_join_rec_copy_stream(SiftEmitStream *st, const SiftScopeMeta *m, uint32 ord,
									  const SiftScopeL2Root *root, SiftJoinRefFn ref_fn, void *ref_arg);
extern bool sift_join_key_stream(SiftEmitStream *st, const SiftScopeBuildSpec *spec, int64 key,
								 const SiftJoinSrc *src, uint32 nsrc, const uint32 *depth, uint32 nrings,
								 bool wide, bool coalesce_nodes, SiftJoinRefFn ref_fn, void *ref_arg);

/* Explicitly frees heap allocations owned by a SiftKeyRec (free_node_blocks: true when nr->block was palloc'd) */
extern void sift_key_rec_free(SiftKeyRec *rec, bool free_node_blocks);

/* Shared emit helpers exported by emit.c */
extern void sift_emit_block(SiftScopeWrite *out, const char *p, const SiftScopeSection *section, uint64 lo, uint32 len,
							uint32 base_off, uint32 cells, uint32 nmonths, int64 delta);
extern uint64 sift_emit_begin_section(SiftScopeWrite *out, SiftScopeSecEntry *dir, uint32 *nsec, uint16 tag);
extern void sift_emit_relocate_l1_node(SiftScopeL1Node *d, uint32 old_base, uint64 at);
extern void sift_emit_end_section(SiftScopeWrite *out, SiftScopeSecEntry *dir, uint32 *nsec, uint64 start);
extern void sift_emit_l0_section(SiftScopeWrite *out, SiftScopeSecEntry *dir, uint32 *nsec, const SiftEmit *em, bool *off64);
extern void sift_emit_l1_node(SiftScopeWrite *out, uint64 l1_start, uint32 node_id, uint32 key_ord,
							  const SiftKeyNodeRec *nr, SiftScopeL1Node *out_desc, uint32 *out_hi, bool *l1_off64);
extern void sift_l2_block_opt(StringInfo blk, SiftScopeL2Root *root, const SiftScopeCubeAcc *all,
							  const SiftScopeMonthTable *months, struct SiftOptWriters *opt);
extern void sift_l2_block_ex(StringInfo blk, SiftScopeL2Root *root, const SiftScopeCubeAcc *all,
							 const SiftScopeMonthTable *months, struct SiftOptWriters *opt, uint32 top2_min_rows);
extern void sift_emit_l2_root(SiftScopeWrite *out, uint64 l2_start, const SiftKeyRec *rec,
							  SiftScopeL2Root *out_root, bool *off64, struct SiftOptWriters *opt);
extern void sift_emit_tail_sections(SiftScopeWrite *out, SiftScopeSecEntry *dir, uint32 *nsec, const SiftEmit *em,
									SiftScopeMetaHeader *hdr, uint32 nkeys, uint32 nnodes,
									const int64 *keydir, uint32 nkeydir, struct SiftOptWriters *opt);

/* Per-key streaming helpers exported by dayblock_emit.c */
extern void sift_emit_years_key(uint32 key_ord, const SiftKeyRec *r, SiftScopeWrite *out, uint64 base,
								SiftScopeYearCell **cells, uint32 *nc, uint32 *cap, MemoryContext dir_mcxt,
								struct SiftOptWriters *opt);
extern void sift_emit_dayblocks_key(uint32 key_ord, const SiftKeyRec *r, SiftScopeWrite *out, uint64 base,
									SiftScopeDayBlockEntry **entries, uint32 *ne, uint32 *cap, MemoryContext dir_mcxt);
extern void sift_emit_excl_key(uint32 key_ord, const SiftKeyRec *r, SiftScopeWrite *out, uint64 base,
							   SiftScopeExclKey **keys, uint32 *nk, uint32 *ck,
							   SiftScopeYearCell **years, uint32 *ny, uint32 *cy,
							   SiftScopeExclMonthCell **months, uint32 *nm, uint32 *cm,
							   SiftScopeDayBlockEntry **dbs, uint32 *ndb, uint32 *cdb, MemoryContext dir_mcxt,
							   struct SiftOptWriters *opt);

#endif							/* SIFT_COL_SCOPE_EMIT_STREAM_H */
