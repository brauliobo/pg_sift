/*
 * bm25/posting/posting.h - term blobs: codec posting blob + scoring sidecar
 * A codec group (gid) is exactly one superblock (SB).
 *
 * df <= SIFT_INLINE_MAX lives in the dictionary entry. Otherwise the term
 * blob starts 4-byte aligned in the POSTINGS section:
 *   codec blob (sift_encode, tf disabled: matching data only), codec_len
 *   bytes: LIST (Elias-Fano) when df < sift_grouped_min_df, else GROUPED
 *   scoring sidecar at align4(codec_len), absent when it would be empty:
 *     GROUPED blobs: SiftGroupScore[ng] aligned with the codec group index,
 *                    then u8 blk_bound[16] rows, one per group flagged
 *                    SIFT_GS_BLKBOUND, in group order (row of group i = number
 *                    of flagged groups before i); blocks without postings are 0
 *     tf stream (absent when SIFT_TERM_ALL_TF1): L1 bits, one per posting
 *                    in rank order (tf > 1; rank = codec group base + rank
 *                    in group), ceil(df / 8) bytes; nnib nibbles
 *                    min(tf-2, 15), low nibble first, ceil(nnib / 2) bytes;
 *                    an escape byte min(tf, 255) - 17 per nibble 15
 *   position stream (SIFT_TERM_POS), the last pos_len bytes of the blob, unaligned:
 *                    u32 ckpt[ceil(df / SIFT_POS_EVERY)], the byte offset in the
 *                    records of every SIFT_POS_EVERY-th posting (rank order),
 *                    then one record per posting: the token ordinals of the
 *                    term in the doc, first << 1 | (n > 1), then n - 2 if
 *                    n > 1, then the n - 1 gaps minus one, all LEB128 varints
 *                    (bm25/analyze/analyze.h). n is the true count, which tf
 *                    saturates at 255. Only word terms with df > SIFT_INLINE_MAX
 *                    of a segment written with positions have one.
 *                    In a segment of format 4 (SIFT_TERM_POS2) the ckpt entries
 *                    are the offsets of blocks of SIFT_POS_EVERY postings
 *                    instead, and a block is the bit stream of bm25/posblk.c: a
 *                    byte (width of the largest first position, 0x40 when a
 *                    posting has several), then least significant bit first the
 *                    flags of the postings with several, the first positions at
 *                    that width, the Rice parameter of the gaps (4 bits), the
 *                    gamma codes of the n - 1 of those postings, the low bits of
 *                    all the gaps minus one and their quotients in unary. A
 *                    posting is read alone. A dictionary block says so with
 *                    SIFT_DICT_POS2; an inline term keeps the records.
 * LIST terms with every tf == 1 are the bare codec blob, followed by the position stream if any
 * (post_len == codec_len without). Readers copy the blob with SIFT_KERN_PAD bytes of padding.
 *
 * Bounds: u8 = ceil(255 * max(tf / (tf + K_ref(dl)))) with K_ref from the
 * segment's k1, b and avgdl_ref (sift_kern_bound_u8, conservative: >= every
 * posting's true value); queries scale by max(1, avgdl_now / avgdl_ref) and
 * stop only when the next bound is strictly below the threshold. LIST and
 * inline terms use the term's max_bound.
 */
#ifndef SIFT_POSTING_H
#define SIFT_POSTING_H

#include "core/sift.h"
#include "bm25/bitmap/bitmap.h"
#include "bm25/dict/dict.h"
#include "core/f1/store/store.h"

/* STOR[STOR-BM25-03]: SIFT_BLKBOUND_MIN 32->64 (omits 16B blk_bound on 32..63 posting SBs; ABI flag-gated) */
#define SIFT_BLKBOUND_MIN		64	/* postings in a group to store blk_bound[] */
#define SIFT_SPAN_MIN_DF		1024	/* LIST postings from which sift_post_bounds may skip decoding */

/*
 * df from which terms are GROUPED (bitmaps) rather than LIST. Terms of 8K to 64K postings
 * decode their Elias-Fano blocks in every query and have no block bounds as LIST; 8192 makes ranked AND 22%
 * and count(*) of ORs 27% faster for 10% more index (Wikipedia, 218K articles)
 */
#define SIFT_GROUPED_MIN_DF		8192

#define SIFT_POS_EVERY			32	/* postings per position checkpoint */
#define SIFT_POS_SHIFT			5

/* Format 2.1: Tantivy-style fixed 128-doc BMW block header with exact (max_tf, min_dl) */
#define SIFT_BMW128_SHIFT		7
#define SIFT_BMW128_SIZE		128
#define SIFT_BMW128_COUNT(df)	(((uint64) (df) + SIFT_BMW128_SIZE - 1) >> SIFT_BMW128_SHIFT)

typedef struct SiftBmw128
{
	uint8		max_tf;			/* exact max tf in this 128-posting block (1..255) */
	uint8		flags;			/* reserved (0) */
	uint16		min_dl;			/* exact min dl in this 128-posting block (0..65535) */
} SiftBmw128;

StaticAssertDecl(sizeof(SiftBmw128) == 4, "SiftBmw128 must be 4 bytes");

#define SIFT_GS_ALL_TF1			0x01	/* no L1 member in the group */
#define SIFT_GS_BLKBOUND		0x02
#define SIFT_GS_TF_CKPT			0x04	/* Format 11: dense group has a 24B SiftTfCkpt entry */

#define SIFT_TF_CKPT_MIN		256		/* min postings in a non-TF1 group to emit SiftTfCkpt */
#define SIFT_LIST_RESTART_BLOCKS 8		/* Elias-Fano blocks per Format 11 LIST restart record */
#define SIFT_LIST_RESTART_STEP	(SIFT_LIST_BLOCK * SIFT_LIST_RESTART_BLOCKS)
#define SIFT_LIST_RESTART_COUNT(df) ((df) > SIFT_LIST_RESTART_STEP ? (((uint64) (df) - 1) / SIFT_LIST_RESTART_STEP) : 0)

typedef struct SiftGroupScore
{
	uint32		nib_base;		/* L1 members (nibbles) before this group */
	uint32		esc_base;		/* escape bytes before this group */
	uint8		bound;			/* max bound in the group */
	uint8		flags;			/* SIFT_GS_* */
	uint16		blk_mask;		/* Format 11: 16-bit occupied-block mask (0 in <= F1.10) */
} SiftGroupScore;

StaticAssertDecl(sizeof(SiftGroupScore) == 12, "SiftGroupScore must be 12 bytes");

/* Format 11: GROUPED sidecar header (8 bytes) at ALIGN4(codec_len) */
typedef struct SiftGroupedSideHdr
{
	uint32		total_rows;		/* total SIFT_GS_BLKBOUND rows in this term */
	uint32		total_tf_ckpts;	/* total SIFT_GS_TF_CKPT entries in this term */
} SiftGroupedSideHdr;

StaticAssertDecl(sizeof(SiftGroupedSideHdr) == 8, "SiftGroupedSideHdr must be 8 bytes");

/* Format 11: GROUPED 8-group window directory entry (8 bytes, ~1 B/group) */
typedef struct SiftWinDirEnt
{
	uint8		last_gid[3];	/* 24-bit LE last group id in this 8-group window */
	uint8		max_bound;		/* max score bound across groups in this window */
	uint32		row_prefix;		/* SIFT_GS_BLKBOUND rows strictly before this window */
} SiftWinDirEnt;

StaticAssertDecl(sizeof(SiftWinDirEnt) == 8, "SiftWinDirEnt must be 8 bytes");

/* Format 11: dense group TF quarter checkpoints (24 bytes per qualifying group) */
typedef struct SiftTfCkpt
{
	uint32		group_idx;		/* codec group index (sorted ascending) */
	uint8		nib_rel[3][3];	/* 24-bit LE nibble offsets at ranks n/4, n/2, 3*n/4 */
	uint8		esc_rel[3][3];	/* 24-bit LE escape offsets at ranks n/4, n/2, 3*n/4 */
	uint16		reserved;		/* 0 */
} SiftTfCkpt;

StaticAssertDecl(sizeof(SiftTfCkpt) == 24, "SiftTfCkpt must be 24 bytes");

/* Format 11: sparse LIST restart record every 8 Elias-Fano blocks (24 bytes, ~0.012 B/posting) */
typedef struct SiftListRestart
{
	uint64		codec_off;		/* byte offset of EF block (r + 1) * 8 in codec blob */
	uint64		prev_key;		/* last encoded key before this block */
	uint32		nib_base;		/* L1 members (nibbles) before rank (r + 1) * 2048 */
	uint32		esc_base;		/* escape bytes before rank (r + 1) * 2048 */
} SiftListRestart;

StaticAssertDecl(sizeof(SiftListRestart) == 24, "SiftListRestart must be 24 bytes");

static inline void
sift_put_u24(uint8 dst[3], uint32 v)
{
	dst[0] = (uint8) (v & 0xff);
	dst[1] = (uint8) ((v >> 8) & 0xff);
	dst[2] = (uint8) ((v >> 16) & 0xff);
}

static inline uint32
sift_get_u24(const uint8 src[3])
{
	return (uint32) src[0] | ((uint32) src[1] << 8) | ((uint32) src[2] << 16);
}

typedef struct SiftScoreRef
{
	float4		k1;
	float4		b;
	float4		avgdl;
	float4		avgdl_ref[SIFT_MAX_FIELDS];
} SiftScoreRef;

/* SIFT_GROUPED_MIN_DF; the sift.grouped_min_df GUC overrides it in SIFT_TESTING builds */
extern PGDLLIMPORT int sift_grouped_min_df;

/* The postings of a term take at most this many bytes (32-bit in formats 1..9, 64-bit in Format 2.1) */
#ifdef SIFT_TESTING
extern PGDLLIMPORT int sift_test_blob_max;
#define SIFT_BLOB_MAX		((uint64) (sift_test_blob_max > 0 ? sift_test_blob_max : PG_UINT32_MAX))
#define SIFT_BLOB_MAX_64	((uint64) (sift_test_blob_max > 0 ? sift_test_blob_max : (UINT64CONST(256) << 30)))
#else
#define SIFT_BLOB_MAX		((uint64) PG_UINT32_MAX)
#define SIFT_BLOB_MAX_64	(UINT64CONST(256) << 30)
#endif
#define sift_blob_max(fmt64)	((fmt64) ? SIFT_BLOB_MAX_64 : SIFT_BLOB_MAX)

extern uint8 sift_bound_u8(const SiftScoreRef *ref, uint32 tf, uint32 dl);

/*
 * Writer: postings of one term in strictly ascending key order, with tf and the doc's dl. pos
 * holds the position records of the n postings back to back, poslen their lengths; both NULL for
 * a term without positions (all postings of a term alike). The positions are dropped for the
 * terms that stay inline.
 */
typedef struct SiftPostingWriter SiftPostingWriter;

extern SiftPostingWriter *sift_postw_begin(SiftStreamWriter *sw, const SiftScoreRef *ref,
										   MemoryContext mcxt);
extern void sift_postw_add(SiftPostingWriter *w, const SiftKey *keys, const uint8 *tf,
						   const uint16 *dl, int n, const uint8 *pos, const uint32 *poslen);

typedef Size (*SiftPositionRead)(void *arg, uint8 *dst, Size cap);

extern void sift_postw_add_source(SiftPostingWriter *w, SiftKey key, uint8 tf, uint16 dl,
								  const uint8 *prefix, Size len, SiftPositionRead read, void *arg);

/*
 * A term that takes term_bytes (SIFT_POSTW_BYTES a posting, and SIFT_GROUPED_MIN_DF postings) is staged group by group
 * in temporary files while it arrives, and its blob is copied from them when it ends, the same bytes as from memory. Its
 * memory is then the postings of its last group and what its spools keep of their share, whatever its df; below
 * term_bytes it is the postings (SIFT_POSTW_BYTES each, as without). A writer without a stream stages nothing.
 */
#define SIFT_POSTW_BYTES	10
extern void sift_postw_spool(SiftPostingWriter *w, Size term_bytes);

/* Stage from the first batch if this term already exceeds the spool threshold. */
extern void sift_postw_expect(SiftPostingWriter *w, uint64 df);
/*
 * The postings of a term of a field (the first byte of the term is SIFT_FIELD_BYTE) are bounded as if every doc were the shortest: a field is scored
 * with the length of the field in the doc, which no bound from the length of the doc (or of any average) covers. Set per term, before its postings.
 */
extern void sift_postw_field(SiftPostingWriter *w, int field);
extern void sift_postw_pack(SiftPostingWriter *w);
extern void sift_postw_posblk(SiftPostingWriter *w);
extern void sift_postw_f21(SiftPostingWriter *w);
extern void sift_postw_fmt11(SiftPostingWriter *w);

/*
 * Finishes the term: encodes, writes the blob (unless inline) and fills every
 * SiftTermInfo field. Memory: about 10 bytes per posting of the term.
 */
extern void sift_postw_end_term(SiftPostingWriter *w, SiftTermInfo *info);
typedef void (*SiftPostingHeader)(void *arg, const SiftTermInfo *info);
extern void sift_postw_emit_term(SiftPostingWriter *w, SiftPostingHeader header, void *arg);

/*
 * The same without a stream (sift_postw_begin with a NULL sw): the term blob in mcxt, padded as the
 * readers need it and shared by every cursor of sift_post_open_blob; NULL for an inline term, which
 * has none. info->post_off stays 0.
 */
extern const uint8 *sift_postw_end_term_mem(SiftPostingWriter *w, SiftTermInfo *info, MemoryContext mcxt);

/*
 * Reader for one term of one segment. Wraps a codec cursor (usable in codec
 * AND/OR/ANDNOT trees) plus the sidecar. Allocations in mcxt; the term blob
 * is copied out of shared buffers, so the cursor holds no buffer (the stream
 * reader keeps its last page pinned and locked until the caller's next
 * sift_sr_get or sift_sr_release).
 */
typedef struct SiftPostingCursor SiftPostingCursor;

extern SiftPostingCursor *sift_post_open(SiftStreamReader *sr, const SiftTermInfo *info,
										 MemoryContext mcxt);

/* As sift_post_open, for a segment a maintenance pass reads once: the blob and the bounds of the term are in mcxt, not kept by the backend (bm25/segcache.c) */
extern SiftPostingCursor *sift_post_open_stream(SiftStreamReader *sr, const SiftTermInfo *info, MemoryContext mcxt);
extern SiftPostingCursor *sift_post_open_uncached(SiftStreamReader *sr, const SiftTermInfo *info,
												  MemoryContext mcxt);

/* A cursor over a blob of sift_postw_end_term_mem (not copied: it must outlive the cursor) */
extern SiftPostingCursor *sift_post_open_blob(const SiftTermInfo *info, const uint8 *blob, MemoryContext mcxt);

/* As sift_post_open, for sift.verify: the codec blob's lengths and offsets are validated first, so corrupt postings raise instead of overrunning */
extern SiftPostingCursor *sift_post_open_verified(SiftStreamReader *sr, const SiftTermInfo *info,
												  MemoryContext mcxt);

#ifdef SIFT_TESTING
/* What this backend's cursors allocated (sift._test_read_stats) */
typedef struct SiftPostStats
{
	uint64		cursors;		/* cursors opened */
	uint64		curbuf_bytes;	/* ... and the buffers they decode groups into */
	uint64		blobs;			/* term blobs copied out of the index */
	uint64		blob_bytes;
	uint64		blob_hits;		/* term blobs found in the backend's cache instead */
	uint64		stream_docs;	/* documents decoded for postings, including repeated loads */
	uint64		group_tf;		/* groups whose tf stream was decoded whole */
	uint64		pos_ckpt_bytes;
	uint64		stream_groups;
	uint64		block_tf;		/* blocks whose tf stream was decoded on their own */
	uint64		tf_decoded_postings;	/* postings whose tf was decoded (group + block) */
	uint64		rank_streams;
	uint64		metadata_groups;
	uint64		metadata_windows;
	uint64		metadata_bytes;
	uint64		resident_groups;
	uint64		stream_cursor_bytes;
} SiftPostStats;
extern SiftPostStats sift_post_stats;
#endif

/* Another cursor over the same blob (shared, read-only), before the first group */
extern SiftPostingCursor *sift_post_clone(const SiftPostingCursor *src, MemoryContext mcxt);

/* The codec cursor positioned by the caller with sift_seek()/sift_next() */
extern sift_cur *sift_post_cursor(SiftPostingCursor *c);

/* Repositions the codec cursor before the first group */
extern void sift_post_rewind(SiftPostingCursor *c);

/* Groups of a GROUPED term and how many of them carry a block bound row (0, 0 for the others): the byte accounting of sift_seg_walk */
extern void sift_post_group_stats(const SiftPostingCursor *c, uint32 *ng, uint32 *nrows);
/* Format 11 sidecar metadata bytes of the term (0 for <= F1.10), for sift_seg_walk byte accounting */
extern uint64 sift_post_fmt11_bytes(const SiftPostingCursor *c);
/* Format 2.1: 128-doc BMW exact (max_tf, min_dl) upper bound over posting ranks [rank_lo, rank_hi), or -1 if absent */
extern bool sift_post_has_bmw128(const SiftPostingCursor *c);
extern float4 sift_post_bmw128_ub(SiftPostingCursor *c, uint32 rank_lo, uint32 rank_hi,
								  float4 k1, float4 b, float4 avgdl, float4 w_scale);
extern void sift_post_init(void);

#define SIFT_POST_WINDOW 8

/* Scoring view of a group (bound, blk bounds) */
typedef struct SiftGroupBounds
{
	uint32		gid;
	uint8		bound;
	uint8		blk_bound[SIFT_BLKS_PER_SB];
} SiftGroupBounds;

/*
 * Resident bounds are valid for the cursor's lifetime. A streamed term returns
 * NULL and the count. Its window holds a bound until the next seek.
 * LIST and inline terms return one entry
 * per group touched, all at max_bound; a LIST term with more than
 * SIFT_SPAN_MIN_DF postings and a posting per group on average returns
 * every group from its first to its last without reading the postings.
 */
extern const SiftGroupBounds *sift_post_bounds(SiftPostingCursor *c, int *n);
extern const SiftGroupBounds *sift_post_window_bound(SiftPostingCursor *c, uint32 i);
extern uint32 sift_post_window_seek(SiftPostingCursor *c, uint32 start, uint32 gid);
extern uint32 sift_post_window_count(const SiftPostingCursor *c);
extern int	sift_post_window_max_bound(const SiftPostingCursor *c, uint32 win);
/* The largest bound of any posting of the term: that of its groups, which sift_post_bounds lists */
extern uint8 sift_post_max_bound(const SiftPostingCursor *c);

/*
 * tf of every posting of the cursor's current group, rank order; tf needs
 * the group's n entries plus SIFT_KERN_PAD bytes.
 */
extern void sift_post_group_tf(SiftPostingCursor *c, uint8 *tf);

/*
 * tf of the blk_cnt postings that start at rank blk_rank of the cursor's current group (blk_rank + blk_cnt within the group), rank order, the same bytes
 * sift_post_group_tf gives for them; tf needs blk_cnt entries plus SIFT_KERN_PAD bytes. A block scored on its own decodes its own postings only.
 */
extern void sift_post_block_tf(SiftPostingCursor *c, uint32 blk_rank, uint32 blk_cnt, uint8 *tf);

/* The bytes of the term's blob in the segment's stream (false: it is inline), and whether a query kept them already */
extern bool sift_post_blob_range(const SiftTermInfo *info, uint64 *off, uint64 *len);
extern bool sift_post_blob_cached(const SiftStreamReader *sr, const SiftTermInfo *info);

/* Is tf 1 for every posting of the cursor's current group (the scorers then take no tf stream at all) */
extern bool sift_post_group_all_tf1(SiftPostingCursor *c);

/* Does the term carry positions */
extern bool sift_post_has_positions(const SiftPostingCursor *c);

/* Occurrences of one posting, ascending; v grows as needed, allocated in mcxt */
typedef struct SiftPosBuf
{
	uint32	   *v;
	uint32		n;
	uint32		cap;
	MemoryContext mcxt;
} SiftPosBuf;

/* Positions of the posting of the given rank in the term (the group's base plus the rank in the group) */
extern void sift_post_positions(SiftPostingCursor *c, uint32 rank, SiftPosBuf *out);

/*
 * The records of a term with positions in rank order, read through a window of the stream instead of whole: each call returns
 * the next record and its length, valid until the next call. The cursor must outlive the reader.
 */
typedef struct SiftPosReader SiftPosReader;

extern SiftPosReader *sift_post_pos_reader(SiftPostingCursor *c, MemoryContext mcxt);
extern const uint8 *sift_post_pos_next(SiftPosReader *r, uint32 *len);
extern const uint8 *sift_post_pos_record(SiftPosReader *r, uint32 rank, uint32 *len);
/* What sift_seg_walk checks of a term's records: the next one starts at its block's checkpoint, and none is left after the last posting */
extern bool sift_post_pos_ckpt_ok(SiftPosReader *r, uint32 rank);
extern uint64 sift_post_pos_rest(const SiftPosReader *r);

/*
 * The record at p: its end, the occurrences it holds and the last one; raises
 * ERRCODE_INDEX_CORRUPTED when it runs past end
 */
extern const uint8 *sift_pos_skip(const uint8 *p, const uint8 *end, uint32 *n, uint32 *last);

/*
 * Checks the sidecar against the codec blob: tf stream lengths and group
 * checkpoints, flags (ERRCODE_INDEX_CORRUPTED). Bounds need the docs' dl and
 * are checked by sift_seg_walk.
 */
extern void sift_post_check(SiftPostingCursor *c);

#endif							/* SIFT_POSTING_H */
