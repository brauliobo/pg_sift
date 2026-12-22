/*
 * col/f2/scope/chunk_tree.h - Chunked/Page-Tree scope_meta with Hot/Cold Stream Split:
 *   - Scope Manifest Directory Page pointing to up to 128 independent key-range chunks: one hot page, one 64 KiB cold block at most
 *   - Hot Stream: ZSTD + byte-plane transposition, no chunk straddling a page it fits (HDR, KEYDIR, L2_ALL, L2_YEAR, L2_MONTH, DAYBLOCKS, EXCL, ENTITY_MONTH)
 *   - Cold Stream: ZSTD + byte-plane transposition (L1, L0, MONTHMAP, TOPK)
 *   - Cross-query Hot LRU Cache integration (hot_cache.h)
 */
#ifndef SIFT_F2_SCOPE_CHUNK_TREE_H
#define SIFT_F2_SCOPE_CHUNK_TREE_H

#include "postgres.h"

#include "utils/memutils.h"

#include "col/f2/scope/hot_cache.h"
#include "col/f2/scope/scope.h"

#define SIFT_SCOPE_CTREE_MAGIC		0x53435432U /* "SCT2" */
#define SIFT_SCOPE_CTREE_VER_V4		4
#define SIFT_SCOPE_CTREE_VER		5
#define SIFT_SCOPE_CTREE_VER_OPT_SPLIT		6
#define SIFT_SCOPE_CTREE_MAX_CHUNKS	1024
#define SIFT_SCOPE_COW_TARGET_PACKED	(UINT64CONST(6) << 20)
#define SIFT_SCOPE_COW_SAMPLE_MIN	(16 * SIFT_SCOPE_COW_TARGET_PACKED)
#define SIFT_SCOPE_CHUNK_BYTES		(64U * 1024)
#define SIFT_SCOPE_CHUNK_MAX_RAW	(UINT64CONST(2) << 30)	/* 2 GiB raw cap per chunk (< UINT32_MAX packed even if incompressible) */
#define SIFT_SCOPE_COMPACT_BYTES	(2U * SIFT_SCOPE_CHUNK_BYTES)
#define SIFT_SCOPE_PREBUILT_HDR_PAD	1024U	/* hot_hdr zero-pad headroom for CIC zero-copy in-place flip */
#define SIFT_SCOPE_SUB_LRU_SLOTS	24
#define SIFT_SCOPE_IDX_WIN_SLOTS	8
#define SIFT_SCOPE_IDX_WIN_LEN		64
/* STOR[STOR-SCOPE-05]: scope object zstd level 19 (level 22 measured equal at 160k rows), for the streams that may pack into one page; the larger ones take the bulk level */
#define SIFT_SCOPE_PACK_LEVEL		19
#define SIFT_SCOPE_BULK_LEVEL		3

#define SIFT_SCOPE_SUB_PLANES		(UINT32_C(1) << 31)
#define SIFT_SCOPE_SUB_L1_DELTA		(UINT32_C(1) << 30)
#define SIFT_SCOPE_SUB_FLAGS		(SIFT_SCOPE_SUB_PLANES | SIFT_SCOPE_SUB_L1_DELTA)

#define SIFT_SCOPE_STREAM_HOT_BASE	0U
#define SIFT_SCOPE_STREAM_COLD_BASE	SIFT_SCOPE_CTREE_MAX_CHUNKS
#define SIFT_SCOPE_STREAM_DICT		(2 * SIFT_SCOPE_CTREE_MAX_CHUNKS)
#define SIFT_SCOPE_STREAM_EM		(SIFT_SCOPE_STREAM_DICT + 1)
#define SIFT_SCOPE_STREAM_ROUTE		(SIFT_SCOPE_STREAM_EM + 1)
#define SIFT_SCOPE_STREAM_HOT_HDR	(SIFT_SCOPE_STREAM_ROUTE + 1)
#define SIFT_SCOPE_STREAM_COMPACT	(SIFT_SCOPE_STREAM_HOT_HDR + 1)
#define SIFT_SCOPE_STREAM_MONTHMAP	(SIFT_SCOPE_STREAM_COMPACT + 1)
#define SIFT_SCOPE_STREAM_DSET		(SIFT_SCOPE_STREAM_MONTHMAP + 1)
#define SIFT_SCOPE_STREAM_LAZY_GROUPS	(SIFT_SCOPE_STREAM_DSET + 1)
#define SIFT_SCOPE_STREAM_OPT_DIR		(SIFT_SCOPE_STREAM_LAZY_GROUPS + 1)
#define SIFT_SCOPE_STREAM_EM_RANGE		(SIFT_SCOPE_STREAM_OPT_DIR + 1)
#define SIFT_SCOPE_OPT_DIR_BLK			8192U

#define SIFT_SCOPE_EXTENT_BIT		(UINT64CONST(1) << 63)
#define SIFT_SCOPE_EXTENT_SLOTS_V4(n)	(2 * (n) + 3)
#define SIFT_SCOPE_EXTENT_SLOTS(n)	(2 * (n) + 5)
#define SIFT_SCOPE_EXTENT_SLOTS_OPT_SPLIT(n)	(2 * (n) + 6)

typedef struct ScopeChunkExtent
{
	uint64		chunk_gen;
	uint64		len;
	BlockNumber header_blk;
	uint32		extent_count;
} ScopeChunkExtent;

typedef struct ScopeChunkDirEntry
{
	ScopeChunkExtent hot;
	ScopeChunkExtent cold;
} ScopeChunkDirEntry;

StaticAssertDecl(sizeof(ScopeChunkExtent) == 24, "ScopeChunkExtent size");
StaticAssertDecl(offsetof(ScopeChunkExtent, chunk_gen) == 0, "ScopeChunkExtent.chunk_gen at offset 0");
StaticAssertDecl(offsetof(ScopeChunkExtent, header_blk) == 16, "ScopeChunkExtent.header_blk at offset 16");
StaticAssertDecl(sizeof(ScopeChunkDirEntry) == 48, "ScopeChunkDirEntry size");
StaticAssertDecl(offsetof(ScopeChunkDirEntry, cold) == 24, "ScopeChunkDirEntry.cold at offset 24");

typedef struct ScopeHotSubKey
{
	RelFileLocator locator;
	uint64		chunk_gen;
	uint32		stream_id;
	uint32		sub_idx;
} ScopeHotSubKey;

extern const char *sift_scope_hot_sub_get(const ScopeHotSubKey *key, uint32 *len);
extern bool sift_scope_hot_sub_copy(const ScopeHotSubKey *key, uint32 off, uint32 len, uint32 expect_total, char *dst);
extern bool sift_scope_hot_sub_put(const ScopeHotSubKey *key, uint32 relhash, const char *bytes, uint32 len);

/* The index entry of one SIFT_SCOPE_CHUNK_BYTES sub-chunk of a packed range: where its bytes are in the blob, their length, the checksum of the raw bytes */
typedef struct ScopeSubChunk
{
	uint64		off;
	uint32		len;			/* high bit SIFT_SCOPE_SUB_PLANES if transposed */
	uint32		crc;
} ScopeSubChunk;

#define SIFT_SCOPE_OPT_VAR_BIT	UINT32_C(0x80000000)
#define SIFT_SCOPE_OPT_RAW_BIT	UINT32_C(0x80000000)

typedef struct ScopeOptSubEntry
{
	uint64		raw_off;
	uint64		blob_off;
	uint32		raw_len;
	uint32		comp_len;		/* high bit SIFT_SCOPE_OPT_RAW_BIT if stored uncompressed */
	uint32		crc;
	uint32		pad;
} ScopeOptSubEntry;

StaticAssertDecl(sizeof(ScopeSubChunk) == 16, "ScopeSubChunk size");
StaticAssertDecl(offsetof(ScopeSubChunk, crc) == 12, "ScopeSubChunk.crc at offset 12");
StaticAssertDecl(sizeof(ScopeOptSubEntry) == 32, "ScopeOptSubEntry size");
StaticAssertDecl(offsetof(ScopeOptSubEntry, blob_off) == 8, "ScopeOptSubEntry.blob_off at offset 8");
StaticAssertDecl(offsetof(ScopeOptSubEntry, crc) == 24, "ScopeOptSubEntry.crc at offset 24");

typedef struct ScopeKeyRangeChunk
{
	int64		key_lo;
	int64		key_hi;
	uint64		hot_off;		/* offsets in SEC_SCOPE_HDR, each within one page when it fits one */
	uint64		cold_off;
	uint32		key_first;
	uint32		key_count;
	uint32		l1_first;
	uint32		l1_count;
	uint32		l0_first;
	uint32		l0_count;
	uint32		hot_len;		/* ZSTD + chunk_planes bytes */
	uint32		hot_raw_len;
	uint32		hot_crc;
	uint32		cold_len;		/* ZSTD + chunk_planes bytes */
	uint32		cold_raw_len;
	uint32		cold_crc;
} ScopeKeyRangeChunk;

StaticAssertDecl(sizeof(ScopeKeyRangeChunk) == 80, "ScopeKeyRangeChunk size");
StaticAssertDecl(offsetof(ScopeKeyRangeChunk, hot_off) == 16, "ScopeKeyRangeChunk.hot_off at offset 16");
StaticAssertDecl(offsetof(ScopeKeyRangeChunk, cold_off) == 24, "ScopeKeyRangeChunk.cold_off at offset 24");

typedef struct ScopeChunkTreeHdr
{
	uint32		magic;
	uint16		version;
	uint16		nchunks;
	uint32		hot_hdr_off;
	uint32		hot_hdr_len;
	uint32		hot_hdr_raw_len;
	uint32		hot_hdr_crc;
	uint64		cold_stream_off;
	uint64		raw_total_len;
	uint64		chunks_off;
	uint64		reserved[2];
} ScopeChunkTreeHdr;

StaticAssertDecl(sizeof(ScopeChunkTreeHdr) == 64, "ScopeChunkTreeHdr size");
StaticAssertDecl(offsetof(ScopeChunkTreeHdr, magic) == 0, "ScopeChunkTreeHdr.magic at offset 0");
StaticAssertDecl(offsetof(ScopeChunkTreeHdr, version) == 4, "ScopeChunkTreeHdr.version at offset 4");
StaticAssertDecl(offsetof(ScopeChunkTreeHdr, chunks_off) == 40, "ScopeChunkTreeHdr.chunks_off at offset 40");

typedef struct ScopePackedRange
{
	uint64		raw_off;
	uint64		raw_len;
	uint64		blob_off;
	uint64		blob_len;
} ScopePackedRange;

typedef struct ScopeEmSpan
{
	uint64		raw_off;
	uint64		blob_off;
	uint64		cube_base;
	uint32		raw_len;
	uint32		blob_len;
	uint32		encoded_len;
	uint32		entries;
} ScopeEmSpan;

typedef struct ScopeChunkReader ScopeChunkReader;

extern uint64 sift_scope_em_pack(const SiftScopeSection *raw, uint64 start, uint64 len, uint64 section_len, uint64 pair_data,
								 ScopeChunkReader *old_ctree, SiftScopeWrite *out);
extern bool sift_scope_em_decode(const ScopeEmSpan *s, const char *encoded, SiftScopeEntityMonthEntry *entries);

/* Pack flat v2 object bytes/BufFile into chunked Hot/Cold SEC_SCOPE_HDR stream */
extern bool sift_scope_ctree_pack(const SiftScopeSection *raw_obj, SiftScopeWrite *out,
								  ScopeChunkReader *old_ctree, const bool *chunk_dirty);
extern bool sift_scope_ctree_pack_prebuilt(const SiftScopeSection *raw_obj, SiftScopeWrite *out);
extern bool sift_scope_ctree_pack_ex(const SiftScopeSection *raw_obj, SiftScopeWrite *out,
									 ScopeChunkReader *old_ctree, const bool *chunk_dirty,
									 uint64 chunk_max_raw);

/* LZ4-pack a hot header into out, raw when packing does not shrink it; errors past MaxAllocSize */
extern void sift_scope_lz4_pack(const char *raw, uint64 len, StringInfo out);

/* Open chunked Hot/Cold SEC_SCOPE_HDR part into SiftScopeMeta (with hot_cache LRU) */
extern bool sift_scope_ctree_open(Relation rel, const SiftPart *part, SiftScopeMeta *m, uint32 flags);

/* Every byte of the summary read from its pages: each sub-chunk decompressed and checked against its checksum, the hot header against its own */

extern void sift_scope_ctree_verify(Relation rel, const SiftPart *part);

/* Plane transposition helper shared with pack.c */
typedef struct ScopePlaneSpan
{
	uint32		off;
	uint32		nrec;
	uint32		width;
} ScopePlaneSpan;

typedef struct ScopeSubIndexPatch
{
	uint64		idx_off;
	uint32		nsub;
	ScopeSubChunk *index;
} ScopeSubIndexPatch;

typedef struct ScopeSubLruSlot
{
	uint32		stream_id;
	uint32		sub_idx;
	uint32		len;			/* of the sub-chunk, which bytes holds exactly */
	uint64		used;
	char	   *bytes;
} ScopeSubLruSlot;

typedef struct ScopeSubIdxWin
{
	uint32		stream_id;
	uint32		first_idx;
	uint32		count;
	uint32		nsub;
	uint64		used;
	ScopeSubChunk entries[SIFT_SCOPE_IDX_WIN_LEN];
} ScopeSubIdxWin;

typedef struct ScopeExtentReader
{
	MemoryContext cx;
	SiftPart   *part;
	uint32		slot;
} ScopeExtentReader;

#define SIFT_SCOPE_OPT_INLINE_ENTS 128
#define SIFT_SCOPE_OPT_MAX_CACHED_ENTS 65536
#define SIFT_SCOPE_OPT_LRU_SLOTS 4

typedef struct ScopeOptSubSlot
{
	bool		valid;
	uint32		sub_idx;
	uint32		sub_len;
	uint32		sub_cap;
	uint64		used;
	char	   *sub_bytes;
} ScopeOptSubSlot;

typedef struct ScopeOptCache
{
	bool		checked;
	bool		is_var;
	bool		has_entries;
	uint32		cnt;
	uint64		idx_off;
	uint64		lru_clock;
	ScopeOptSubEntry *ext_entries;
	ScopeOptSubEntry entries[SIFT_SCOPE_OPT_INLINE_ENTS];
	ScopeOptSubSlot lru[SIFT_SCOPE_OPT_LRU_SLOTS];
} ScopeOptCache;

struct ScopeChunkReader
{
	Relation	rel;
	RelFileLocator locator;
	uint32		relhash;
	const SiftPart *part;
	const SiftSecDirEntry *sec;
	const struct ScopeCowDir *cow;
	SiftPart  **cow_parts;
	uint64	   *cow_ends;
	SiftPartReadPage *cow_read_page;
	uint32		root_prefix;
	uint32		nextents;
	ScopeChunkExtent *extents;
	ScopeExtentReader extent_readers[2];
	MemoryContext cx;
	ScopeChunkTreeHdr hdr;
	ScopeKeyRangeChunk *chunks;
	uint16	   *key_chunks;
	int64	   *key_chunk_max_hi;
	uint16		nkey_chunks;
	uint64	   *hot_start;
	uint64	   *cold_start;
	ScopePlaneSpan spans[SIFT_SCOPE_SECTIONS_CAP];
	uint32		nspans;
	uint64		cold_end;
	uint64		hot_hdr_start;
	uint64		dict_start;
	uint64		dict_off;
	uint64		dict_len;
	uint64		em_start;
	uint64		em_off;
	uint64		em_len;
	ScopePackedRange monthmap;
	ScopePackedRange dset_stream;
	ScopePackedRange lazy_groups;
	ScopePackedRange opt_dir;
	ScopeEmSpan *em_spans;
	uint32		nem_spans;
	uint32		em_cached;
	char	   *em_entries;
	uint64		route_start;
	uint64		tail_start;
	uint64		rawlen;
	/* Fallback hot_hdr copy when hot_cache declines, plus bounded per-reader 64 KiB LRU and index windows */
	char	   *hot_hdr_raw;
	bool		verify;			/* sift.check: every byte is read from the pages and checked, none from the cache of the server */
	bool		no_put;			/* maintenance refresh: read from cache on hit, do not insert and evict query-warmed entries */
	uint64		lru_clock;
	uint64		trim_clock;		/* lru_clock at the last trim: a slot used at or before it was not read since */
	uint64		idx_clock;
	uint32		nlru;			/* the slots of lru in use */
	ScopeSubLruSlot lru[SIFT_SCOPE_SUB_LRU_SLOTS];
	ScopeSubIdxWin idx_win[SIFT_SCOPE_IDX_WIN_SLOTS];
	ScopeOptCache opt_cache[5];
};

extern void sift_scope_cow_key(const struct ScopeCowDir *dir, uint64 off, uint64 len, ScopeHotSubKey *key);
extern void sift_scope_cow_read(ScopeChunkReader *r, uint64 off, uint64 len, void *dst);

static inline uint32
sift_scope_extent_slot(uint64 off)
{
	return (uint32) ((off & ~SIFT_SCOPE_EXTENT_BIT) >> 32);
}

#ifndef PGSHIM_H
extern uint32 sift_scope_root_read(Relation rel, const SiftPart *part, const SiftSecDirEntry *sec,
								  ScopeChunkExtent **out, uint32 *count);
extern SiftPart *sift_scope_extent_open(Relation rel, const ScopeChunkExtent *ext);
extern void sift_scope_extent_read(ScopeChunkReader *r, uint64 off, uint64 len, void *dst);
#endif

#ifdef SIFT_TESTING
typedef struct SiftScopeChunkStats
{
	int64		last_reused_chunks;
	int64		last_total_chunks;
	int64		decompressed_bytes;
	int64		packed_read_blocks;
	int64		extent_writes;
	int64		extent_reuses;
	int64		reused_bytes_written;
	int64		extent_payload_written;
	int64		root_payload_written;
	int64		extent_bytes_written;
	int64		reused_decompressed_bytes;
	int64		reused_hot_hits;
	int64		reused_hot_misses;
	int64		hot_packed_bytes;
	int64		cold_packed_bytes;
	int64		header_packed_bytes;
	int64		route_packed_bytes;
	int64		entity_month_packed_bytes;
	int64		dict_packed_bytes;
	int64		monthmap_packed_bytes;
	int64		scope_chunks_rewritten;
	int64		clean_payload_bytes_reencoded;
	int64		cow_spans_reused_early;
	int64		cow_spans_deduped_late;
	int64		em_spans_reused_early;
	int64		em_spans_rebuilt;
	int64		em_cubes_reencoded;
	int64		packed_temp_bytes;
	int64		cow_bytes_written;
} SiftScopeChunkStats;

extern SiftScopeChunkStats sift_f2_scope_chunk_stats;
#endif

static inline void
sift_scope_ctree_packed_read(ScopeChunkReader *r, uint64 off, uint64 len, void *dst)
{
#if defined(SIFT_TESTING) && !defined(PGSHIM_H)
	if (len > 0)
	{
		const uint64 lo = (off & SIFT_SCOPE_EXTENT_BIT) ? (uint64) (uint32) off : off + r->root_prefix;

		sift_f2_scope_chunk_stats.packed_read_blocks += (int64) ((lo + len - 1) / BLCKSZ - lo / BLCKSZ + 1);
	}
#endif
#ifndef PGSHIM_H
	if (off & SIFT_SCOPE_EXTENT_BIT)
	{
		sift_scope_extent_read(r, off, len, dst);
		return;
	}
#endif
	if (r->cow != NULL)
		sift_scope_cow_read(r, off, len, dst);
	else
		sift_part_read_section_bytes(r->rel, r->part, r->sec, off + r->root_prefix, len, dst);
}

static inline ScopeHotSubKey
sift_scope_sub_key(const ScopeChunkReader *r, uint64 off, uint64 len, uint32 stream, uint32 sub)
{
	ScopeHotSubKey key = {.locator = r->locator,.chunk_gen = r->part->hdr.part_gen,.stream_id = stream,.sub_idx = sub};

	if ((off & SIFT_SCOPE_EXTENT_BIT) && sift_scope_extent_slot(off) < r->nextents)
	{
		const ScopeChunkExtent *ext = &r->extents[sift_scope_extent_slot(off)];

		key.chunk_gen = ext->chunk_gen;
		key.stream_id = 0;
	}
	else if (r->cow != NULL)
		sift_scope_cow_key(r->cow, off, len, &key);
	return key;
}

/* In-memory plan entry for one chunk in a hot or cold stream */
typedef struct ScopeStreamChunkPlan
{
	uint64		off;
	uint32		rlen;
	uint64		old_off;
	uint32		old_len;
	uint32		old_crc;
	bool		can_reuse;
	bool		borrowed;
	uint8		action;
	uint32		job_idx;
	uint32		crc;
} ScopeStreamChunkPlan;

static inline void
sift_scope_chunk_raw_read(const SiftScopeSection *s, uint64 off, uint64 len, void *dst)
{
	if (s->p != NULL)
		memcpy(dst, s->p + off, len);
	else if (len > 0)
		s->read(s->arg, s->off + off, len, dst);
}

extern int	sift_scope_plane_spans(const SiftScopeSection *obj, ScopePlaneSpan *spans);
/*
 * [start, start + raw_len) of the raw object as a blob of ZSTD sub-chunks of SIFT_SCOPE_CHUNK_BYTES (each transposed by spans when they cover it): the count, the index, the bytes. The
 * sub-chunks are compressed at the zstd level on the compute threads of the backend (pack_par.c), a window of them at a time within the maintenance memory; *raw_crc_out: the checksum of the whole range
 */
extern void sift_scope_pack_subs(const SiftScopeSection *raw_obj, uint64 start, uint64 raw_len, const ScopePlaneSpan *spans, uint32 nspans, int level, StringInfo out, uint32 *raw_crc_out);
extern uint64 sift_scope_pack_subs_to(const SiftScopeSection *raw_obj, uint64 start, uint64 raw_len, const ScopePlaneSpan *spans, uint32 nspans, int level, SiftScopeWrite *out, uint32 *raw_crc_out, ScopeSubIndexPatch *patch);
extern void sift_scope_align_chunk_out(SiftScopeWrite *out, uint32 len);
extern void sift_scope_chunk_stream_range(uint64 off, uint32 len, void (*read_fn)(const void *src, uint64 off, uint32 n, char *buf), const void *src, void (*sink_fn)(void *dst, const char *buf, uint32 n), void *dst);
extern uint64 sift_scope_copy_reused_chunk(SiftScopeWrite *out, ScopeChunkReader *old, uint64 old_off, uint32 old_len, bool align_page);
extern bool sift_scope_pack_par_ready(uint32 nitems);
extern void sift_scope_pack_small_run(const SiftScopeSection *raw_obj, SiftScopeWrite *out,
									  ScopeStreamChunkPlan *plan, uint16 nplan, uint64 cold_end,
									  const ScopePlaneSpan *spans, uint32 nspans, int level,
									  bool is_hot, ScopeChunkReader *old_ctree, ScopeKeyRangeChunk *chunks);
extern uint64 sift_scope_pack_or_reuse_subs(const SiftScopeSection *raw_obj, uint64 start, uint64 raw_len,
											const ScopePlaneSpan *spans, uint32 nspans,
											int level, SiftScopeWrite *out, ScopeChunkReader *old_ctree,
											uint64 old_blob_off, uint64 old_blob_len, uint64 old_raw_off, uint64 old_raw_len,
											uint64 *new_blob_off, ScopeSubIndexPatch *patch);
extern uint64 sift_scope_pack_opt_subs(const SiftScopeSection *raw_obj, uint64 start, uint64 raw_len,
									   const ScopePackedRange *opt_dir, uint32 expect_magic, int level, SiftScopeWrite *out,
									   ScopeChunkReader *old_ctree, uint64 old_blob_off, uint64 old_blob_len,
									   uint64 old_raw_off, uint64 old_raw_len,
									   uint64 *new_blob_off, ScopeSubIndexPatch *patch);
/* Whether spans read from a summary transpose within its rawlen raw bytes: each record at least a byte wide, all of its records inside */
extern bool sift_scope_spans_valid(const ScopePlaneSpan *spans, uint32 nspans, uint64 rawlen);
extern void sift_scope_planes_move(char *to, const char *from, uint64 nrec, uint32 width, bool put);
extern bool sift_scope_chunk_planes(char *to, const char *from, uint64 off, uint32 len,
									const ScopePlaneSpan *spans, uint32 nspans, bool put);
extern bool sift_scope_l1_exact_delta(char *to, const char *from, uint64 off, uint32 len, uint64 cold_end,
									  const ScopePlaneSpan *spans, uint32 nspans, bool put);

/* Key-range stream partitioner (chunk_part.c) */
typedef struct ScopeKeyLayout
{
	const SiftScopeSection *obj;
	uint32		nkeys;
	uint64		l2_roots_base;
	uint64		l1_descs_base;
	uint64		l1_hi_base;
	uint32		l1_nnodes;
	bool		l1_off64;
} ScopeKeyLayout;

typedef struct ScopeStreamSeg
{
	uint64		off;
	uint64		len;
	uint32		k0;
	uint32		k1;
	bool		has_keys;
	uint16		reused;			/* old stream slot plus one */
} ScopeStreamSeg;

extern void sift_ctree_read(void *arg, uint64 off, uint64 len, void *out);
extern uint32 sift_scope_chunk_key_bound(const ScopeKeyLayout *kl, int64 key, bool upper);
extern uint16 sift_scope_preserve_stream(const SiftScopeSection *obj, const ScopeChunkReader *old, bool hot,
										 ScopeStreamSeg *segs, uint16 nsegs);
extern uint16 sift_scope_preserve_stream_direct(const SiftScopeSection *obj, const ScopeChunkReader *old, bool hot,
												uint64 stream_start, uint64 stream_end, ScopeStreamSeg *segs);
extern uint64 sift_scope_pack_route_subs(const SiftScopeSection *raw_obj, const SiftScopeSecEntry *dir, uint32 nsec,
										 uint64 route_start, uint64 route_raw_len, int level, SiftScopeWrite *out,
										 ScopeChunkReader *old_ctree, uint64 *out_off);
extern bool sift_scope_chunk_next_reusable(const SiftScopeSection *obj, const ScopeChunkReader *old, bool hot,
										   uint32 *ref_i, uint16 *chunk_k, const bool *selected,
										   uint64 cursor, uint64 limit, bool skip_empty,
										   uint16 *k_out, uint64 *len_out, uint64 *dst_out);
extern ScopeOptSubEntry *sift_scope_opt_read_old_ents(ScopeChunkReader *old_ctree,
													  uint64 old_blob_off, uint64 old_blob_len,
													  uint32 *old_cnt_out);
extern uint32 sift_scope_opt_prepare_sub(SiftScopeWrite *out, uint64 base_off, ScopeOptSubEntry *ent,
										 const SiftScopeSection *raw_obj, uint64 raw_off,
										 char **raw_buf, Size *raw_cap);
extern void sift_scope_opt_compress_sub(SiftScopeWrite *out, ScopeOptSubEntry *ent,
										const char *raw_buf, uint32 rlen, int level,
										char **comp_buf, Size *comp_cap);
extern void sift_scope_fill_chunk_keys(const SiftScopeSection *raw_obj, const ScopeKeyLayout *kl,
									   const ScopeChunkReader *old_ctree, bool stable_cow, bool direct,
									   const ScopeStreamSeg *hot_segs, uint16 nhot_segs,
									   const ScopeStreamSeg *cold_segs, uint16 ncold_segs,
									   ScopeKeyRangeChunk *chunks, uint16 nchunks);
extern bool sift_scope_read_footer_meta(const SiftScopeSection *obj, const SiftScopeSecEntry *e, uint32 rec_size,
										uint32 *nrec, uint64 *recs_off, uint64 *pool_len, bool *off64);
extern uint16 sift_scope_partition_stream(const ScopeKeyLayout *kl, const SiftScopeSecEntry *dir, uint32 nsec,
										  uint64 stream_start, uint64 stream_end, uint16 target, ScopeStreamSeg *segs);
extern uint16 sift_scope_partition_stream_ex(const ScopeKeyLayout *kl, const SiftScopeSecEntry *dir, uint32 nsec,
											 uint64 stream_start, uint64 stream_end, uint16 target,
											 uint64 max_raw, bool stable, bool split_footers, ScopeStreamSeg *segs);

extern uint64 sift_scope_pack_opt_dir(const SiftScopeSection *raw_obj, uint64 start, uint64 raw_len,
									  SiftScopeWrite *out, ScopeChunkReader *old_ctree, uint64 *new_blob_off);
extern bool sift_scope_ctree_read_em_directory(ScopeChunkReader *r, uint64 packed_len);
extern bool sift_scope_ctree_opt_blob_valid(const ScopeChunkReader *r, const ScopePackedRange *b, uint64 raw_lim, uint64 packed_len);
extern uint32 sift_scope_opt_blocks_add(ScopeOptSubEntry **arr, uint32 *cnt, uint32 *cap,
										uint64 off, uint64 end, uint32 max_sub);
extern bool sift_scope_opt_copy_old_sub(ScopeChunkReader *old_ctree, SiftScopeWrite *out,
										ScopeOptSubEntry *ent, const ScopeOptSubEntry *old_ent,
										uint64 old_blob_off, uint64 old_blob_len,
										char **comp_buf, Size *comp_cap);

#endif							/* SIFT_F2_SCOPE_CHUNK_TREE_H */
