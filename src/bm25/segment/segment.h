#ifndef SIFT_SEGMENT_H
#define SIFT_SEGMENT_H
#include "core/host.h"
#include "core/cmp.h"
#define SIFT_ATTR_MAXCOLS	8
enum SiftAttrState
{
	SIFT_AV_VALUE = 0,
	SIFT_AV_NULL,
	SIFT_AV_UNKNOWN
};
/* A test of one INCLUDE column that the ranker applies to the docs of a block before it scores them (a doc whose value is unknown passes every test) */
enum SiftAttrOp
{
	SIFT_AT_EQ,
	SIFT_AT_NE,
	SIFT_AT_LT,
	SIFT_AT_LE,
	SIFT_AT_GT,
	SIFT_AT_GE,
	SIFT_AT_IN,					/* v is in set (nset ascending values) */
	SIFT_AT_NOT_IN,				/* v is not in set (nset == 0: set had NULL, always false) */
	SIFT_AT_ISNULL,
	SIFT_AT_NOTNULL
};
typedef struct SiftAttrTest
{
	int			col;
	int			op;
	int64		v;
	const int64 *set;
	int			nset;
} SiftAttrTest;
/*
 * bm25/dict/dict.h - per-segment term dictionary.
 *
 * DICT: front-coded blocks of SIFT_DICT_BLOCK terms in byte order. Block:
 *   u16 block bytes, u8 nterms (| SIFT_DICT_PACKED in segment format 3), varint post_base (offset of the block's first
 *   term blob), then per term: u8 shared prefix, u8 suffix length, suffix,
 *   varint df, u8 flags, u8 max_bound, and either the inline postings
 *   (varint key0 [, varint key1 - key0], tf bytes unless SIFT_TERM_ALL_TF1,
 *   then if SIFT_TERM_POS varint pos_len and the position records of the postings)
 *   or varint post_len, varint post_len - codec_len, [varint nnib unless
 *   SIFT_TERM_ALL_TF1] [varint pos_len if SIFT_TERM_POS]. Term blobs follow each other in term
 *   order, each at the next 4-byte aligned offset, so post_off is implied.
 *   A PACKED block's head is u8 shared | (suffix length - 1) << 4 (a nibble of 15: a byte with the value follows), suffix,
 *   u8 flags | min(df, 15) << 4 (15: varint df - 15 follows), u8 max_bound, and the inline keys are
 *   (blk << 9 | off - 1) in the two varints; the rest is as above.
 * DICTIDX: SiftDictIdx per block (slot_base: the number of terms with a counter slot before the block, see SiftTermInfo.slot; 0 in
 * segments written before format 2, whose terms have no slot); every 256th prefix forms the root array
 * (u64[dictroot_n]) kept in memory with the opened dictionary. A lookup
 * touches the root array, <= 1 DICTIDX page (binary search) and one block.
 */
#ifndef SIFT_DICT_H
#define SIFT_DICT_H
#include "core/sift.h"
#include "bm25/query/query.h"
#include "core/f1/store/store.h"
#define SIFT_DICT_BLOCK_MAX_BYTES	PG_UINT16_MAX	/* the length of a block is the first two bytes of it */
#define SIFT_INLINE_MAX			2	/* df <= this: postings inline in the entry */
#define SIFT_TERM_INLINE		0x02	/* postings in inline_keys/inline_tf */
#define SIFT_TERM_POS			0x08	/* the postings have position records (bm25/posting/posting.h): at the end of the term blob, or inline */
/* A segment's DICT section starts its last block within this many bytes (32-bit in formats 1..9, 64-bit in Format 2.1) */
#ifdef SIFT_TESTING
extern PGDLLIMPORT int sift_test_dict_max;
#define SIFT_DICT_MAX		((uint64) (sift_test_dict_max > 0 ? sift_test_dict_max : PG_UINT32_MAX))
#define SIFT_DICT_MAX_64	((uint64) (sift_test_dict_max > 0 ? sift_test_dict_max : (UINT64CONST(256) << 30)))
#else
#define SIFT_DICT_MAX		((uint64) PG_UINT32_MAX)
#define SIFT_DICT_MAX_64	(UINT64CONST(256) << 30)
#endif
#define sift_dict_max(fmt64)	((fmt64) ? SIFT_DICT_MAX_64 : SIFT_DICT_MAX)
typedef struct SiftTermInfo
{
	uint32		df;
	uint32		ldf;			/* df of the live docs: the dictionary's df until sift_seg_term_stats takes the vacuumed postings off */
	uint64		post_off;		/* term blob in the POSTINGS section */
	uint64		post_len;
	uint64		codec_len;		/* codec blob at the start of the term blob */
	uint32		nnib;			/* L1 members (tf > 1) */
	uint64		pos_len;		/* SIFT_TERM_POS: bytes at the end of the term blob, or of inline_pos */
	const uint8 *inline_pos;	/* inline term: its records back to back, in the dictionary block or the writer */
	SiftKey		inline_keys[SIFT_INLINE_MAX];
	uint8		inline_tf[SIFT_INLINE_MAX];
	uint8		flags;
	uint8		max_bound;		/* u8 bound over all postings */
	int32		slot;			/* of the term in the segment's dead-postings table, -1 for an inline term (see sift_dict_track_slots) */
} SiftTermInfo;
typedef struct SiftDict SiftDict;
/*
 * Visits terms in [lo, hi) (lo NULL = from the start, hi NULL = unbounded)
 * in byte order; return false from fn to stop. fn may use the stream
 * reader (blocks are copied before the visit).
 */
typedef bool (*SiftDictVisit) (void *arg, const char *term, int len, const SiftTermInfo *info);
extern void sift_dict_scan(SiftDict *d, const char *lo, int lolen, const char *hi, int hilen,
						   SiftDictVisit fn, void *arg);
typedef struct SiftTermMatcher SiftTermMatcher;
#endif							/* SIFT_DICT_H */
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
/*
 * bm25/dict/dict.h - per-segment term dictionary.
 *
 * DICT: front-coded blocks of SIFT_DICT_BLOCK terms in byte order. Block:
 *   u16 block bytes, u8 nterms (| SIFT_DICT_PACKED in segment format 3), varint post_base (offset of the block's first
 *   term blob), then per term: u8 shared prefix, u8 suffix length, suffix,
 *   varint df, u8 flags, u8 max_bound, and either the inline postings
 *   (varint key0 [, varint key1 - key0], tf bytes unless SIFT_TERM_ALL_TF1,
 *   then if SIFT_TERM_POS varint pos_len and the position records of the postings)
 *   or varint post_len, varint post_len - codec_len, [varint nnib unless
 *   SIFT_TERM_ALL_TF1] [varint pos_len if SIFT_TERM_POS]. Term blobs follow each other in term
 *   order, each at the next 4-byte aligned offset, so post_off is implied.
 *   A PACKED block's head is u8 shared | (suffix length - 1) << 4 (a nibble of 15: a byte with the value follows), suffix,
 *   u8 flags | min(df, 15) << 4 (15: varint df - 15 follows), u8 max_bound, and the inline keys are
 *   (blk << 9 | off - 1) in the two varints; the rest is as above.
 * DICTIDX: SiftDictIdx per block (slot_base: the number of terms with a counter slot before the block, see SiftTermInfo.slot; 0 in
 * segments written before format 2, whose terms have no slot); every 256th prefix forms the root array
 * (u64[dictroot_n]) kept in memory with the opened dictionary. A lookup
 * touches the root array, <= 1 DICTIDX page (binary search) and one block.
 */
#ifndef SIFT_DICT_H
#define SIFT_DICT_H
#include "core/sift.h"
#include "bm25/query/query.h"
#include "core/f1/store/store.h"
#define SIFT_DICT_BLOCK_MAX_BYTES	PG_UINT16_MAX	/* the length of a block is the first two bytes of it */
#define SIFT_INLINE_MAX			2	/* df <= this: postings inline in the entry */
#define SIFT_TERM_INLINE		0x02	/* postings in inline_keys/inline_tf */
#define SIFT_TERM_POS			0x08	/* the postings have position records (bm25/posting/posting.h): at the end of the term blob, or inline */
/* A segment's DICT section starts its last block within this many bytes (32-bit in formats 1..9, 64-bit in Format 2.1) */
#ifdef SIFT_TESTING
extern PGDLLIMPORT int sift_test_dict_max;
#define SIFT_DICT_MAX		((uint64) (sift_test_dict_max > 0 ? sift_test_dict_max : PG_UINT32_MAX))
#define SIFT_DICT_MAX_64	((uint64) (sift_test_dict_max > 0 ? sift_test_dict_max : (UINT64CONST(256) << 30)))
#else
#define SIFT_DICT_MAX		((uint64) PG_UINT32_MAX)
#define SIFT_DICT_MAX_64	(UINT64CONST(256) << 30)
#endif
#define sift_dict_max(fmt64)	((fmt64) ? SIFT_DICT_MAX_64 : SIFT_DICT_MAX)
typedef struct SiftTermInfo
{
	uint32		df;
	uint32		ldf;			/* df of the live docs: the dictionary's df until sift_seg_term_stats takes the vacuumed postings off */
	uint64		post_off;		/* term blob in the POSTINGS section */
	uint64		post_len;
	uint64		codec_len;		/* codec blob at the start of the term blob */
	uint32		nnib;			/* L1 members (tf > 1) */
	uint64		pos_len;		/* SIFT_TERM_POS: bytes at the end of the term blob, or of inline_pos */
	const uint8 *inline_pos;	/* inline term: its records back to back, in the dictionary block or the writer */
	SiftKey		inline_keys[SIFT_INLINE_MAX];
	uint8		inline_tf[SIFT_INLINE_MAX];
	uint8		flags;
	uint8		max_bound;		/* u8 bound over all postings */
	int32		slot;			/* of the term in the segment's dead-postings table, -1 for an inline term (see sift_dict_track_slots) */
} SiftTermInfo;
typedef struct SiftDict SiftDict;
/*
 * Visits terms in [lo, hi) (lo NULL = from the start, hi NULL = unbounded)
 * in byte order; return false from fn to stop. fn may use the stream
 * reader (blocks are copied before the visit).
 */
typedef bool (*SiftDictVisit) (void *arg, const char *term, int len, const SiftTermInfo *info);
extern void sift_dict_scan(SiftDict *d, const char *lo, int lolen, const char *hi, int hilen,
						   SiftDictVisit fn, void *arg);
typedef struct SiftTermMatcher SiftTermMatcher;
#endif							/* SIFT_DICT_H */
#include "core/f1/store/store.h"
/*
 * df from which terms are GROUPED (bitmaps) rather than LIST. Terms of 8K to 64K postings
 * decode their Elias-Fano blocks in every query and have no block bounds as LIST; 8192 makes ranked AND 22%
 * and count(*) of ORs 27% faster for 10% more index (Wikipedia, 218K articles)
 */
#define SIFT_GROUPED_MIN_DF		8192
typedef struct SiftBmw128
{
	uint8		max_tf;			/* exact max tf in this 128-posting block (1..255) */
	uint8		flags;			/* reserved (0) */
	uint16		min_dl;			/* exact min dl in this 128-posting block (0..65535) */
} SiftBmw128;
StaticAssertDecl(sizeof(SiftBmw128) == 4, "SiftBmw128 must be 4 bytes");
typedef struct SiftGroupScore
{
	uint32		nib_base;		/* L1 members (nibbles) before this group */
	uint32		esc_base;		/* escape bytes before this group */
	uint8		bound;			/* max bound in the group */
	uint8		flags;			/* SIFT_GS_* */
	uint16		blk_mask;		/* Format 11: 16-bit occupied-block mask (0 in <= F1.10) */
} SiftGroupScore;
StaticAssertDecl(sizeof(SiftGroupScore) == 12, "SiftGroupScore must be 12 bytes");
typedef struct SiftGroupedSideHdr
{
	uint32		total_rows;		/* total SIFT_GS_BLKBOUND rows in this term */
	uint32		total_tf_ckpts;	/* total SIFT_GS_TF_CKPT entries in this term */
} SiftGroupedSideHdr;
StaticAssertDecl(sizeof(SiftGroupedSideHdr) == 8, "SiftGroupedSideHdr must be 8 bytes");
typedef struct SiftWinDirEnt
{
	uint8		last_gid[3];	/* 24-bit LE last group id in this 8-group window */
	uint8		max_bound;		/* max score bound across groups in this window */
	uint32		row_prefix;		/* SIFT_GS_BLKBOUND rows strictly before this window */
} SiftWinDirEnt;
StaticAssertDecl(sizeof(SiftWinDirEnt) == 8, "SiftWinDirEnt must be 8 bytes");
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
typedef struct SiftScoreRef
{
	float4		k1;
	float4		b;
	float4		avgdl;
	float4		avgdl_ref[SIFT_MAX_FIELDS];
} SiftScoreRef;
extern PGDLLIMPORT int sift_grouped_min_df;
#ifdef SIFT_TESTING
extern PGDLLIMPORT int sift_test_blob_max;
#define SIFT_BLOB_MAX		((uint64) (sift_test_blob_max > 0 ? sift_test_blob_max : PG_UINT32_MAX))
#define SIFT_BLOB_MAX_64	((uint64) (sift_test_blob_max > 0 ? sift_test_blob_max : (UINT64CONST(256) << 30)))
#else
#define SIFT_BLOB_MAX		((uint64) PG_UINT32_MAX)
#define SIFT_BLOB_MAX_64	(UINT64CONST(256) << 30)
#endif
#define sift_blob_max(fmt64)	((fmt64) ? SIFT_BLOB_MAX_64 : SIFT_BLOB_MAX)
typedef struct SiftPostingWriter SiftPostingWriter;
extern SiftPostingWriter *sift_postw_begin(SiftStreamWriter *sw, const SiftScoreRef *ref,
										   MemoryContext mcxt);
extern void sift_postw_add(SiftPostingWriter *w, const SiftKey *keys, const uint8 *tf,
						   const uint16 *dl, int n, const uint8 *pos, const uint32 *poslen);
typedef Size (*SiftPositionRead)(void *arg, uint8 *dst, Size cap);
typedef void (*SiftPostingHeader)(void *arg, const SiftTermInfo *info);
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
extern SiftPostingCursor *sift_post_open_verified(SiftStreamReader *sr, const SiftTermInfo *info,
												  MemoryContext mcxt);
extern sift_cur *sift_post_cursor(SiftPostingCursor *c);
extern void sift_post_rewind(SiftPostingCursor *c);
typedef struct SiftGroupBounds
{
	uint32		gid;
	uint8		bound;
	uint8		blk_bound[SIFT_BLKS_PER_SB];
} SiftGroupBounds;
extern const SiftGroupBounds *sift_post_bounds(SiftPostingCursor *c, int *n);
extern void sift_post_group_tf(SiftPostingCursor *c, uint8 *tf);
extern bool sift_post_has_positions(const SiftPostingCursor *c);
typedef struct SiftPosBuf
{
	uint32	   *v;
	uint32		n;
	uint32		cap;
	MemoryContext mcxt;
} SiftPosBuf;
extern void sift_post_positions(SiftPostingCursor *c, uint32 rank, SiftPosBuf *out);
typedef struct SiftPosReader SiftPosReader;
extern SiftPosReader *sift_post_pos_reader(SiftPostingCursor *c, MemoryContext mcxt);
extern const uint8 *sift_post_pos_next(SiftPosReader *r, uint32 *len);
extern void sift_post_check(SiftPostingCursor *c);
#endif							/* SIFT_POSTING_H */
typedef struct SiftDocSBRef
{
	uint32		sb;
	uint32		ndocs;
	uint64		off;			/* record offset in the stream */
} SiftDocSBRef;
StaticAssertDecl(sizeof(SiftDocSBRef) == 16, "SiftDocSBRef must be 16 bytes");
StaticAssertDecl(offsetof(SiftDocSBRef, sb) == 0, "SiftDocSBRef.sb at offset 0");
StaticAssertDecl(offsetof(SiftDocSBRef, ndocs) == 4, "SiftDocSBRef.ndocs at offset 4");
StaticAssertDecl(offsetof(SiftDocSBRef, off) == 8, "SiftDocSBRef.off at offset 8");
#define SIFT_ATTR_TABLE		16384	/* codes of a block for which an IN test is a table of bytes, not a search of its set */
/* The source of the values of the docs of a page at a write: state[col * n + i] and vals[col * n + i] for the doc at offs[i] of block blk */
typedef struct SiftAttrSrc
{
	int			ncols;
	bool		intlike[SIFT_ATTR_MAXCOLS];
	void		(*fetch) (void *arg, BlockNumber blk, const OffsetNumber *offs, int n, int64 *vals, uint8 *state);
	void	   *arg;
	void		(*close) (void *arg);	/* run by sift_segw_finish: a context callback would drop the slot after the contexts of the slot */
} SiftAttrSrc;
extern SiftAttrSrc *sift_attr_src(SiftWriteTarget *wt, MemoryContext mcxt);
typedef struct SiftSegmentWriter SiftSegmentWriter;
#ifdef SIFT_TESTING
extern PGDLLIMPORT int sift_test_segfmt;
extern PGDLLIMPORT int sift_test_dead_windows;
#endif
extern SiftSegmentWriter *sift_segw_begin(SiftWriteTarget *wt, uint64 gen,
										  const SiftScoreRef *ref, MemoryContext mcxt, bool positions, Size budget);
extern void sift_segw_add_docs(SiftSegmentWriter *w, const SiftKey *keys, const uint16 *dl, const uint16 *fdl, int n);
extern SiftPostingWriter *sift_segw_begin_term(SiftSegmentWriter *w, const char *term, int len);
extern void sift_segw_end_term(SiftSegmentWriter *w);
extern void sift_segw_finish(SiftSegmentWriter *w, SiftSegEntry *entry);
typedef struct SiftSegment
{
	Relation	index;
	SiftSegEntry entry;
	SiftSegHeaderData *hdr;		/* copy of the header page */
	SiftStreamReader sr;
	SiftDict   *dict;
	MemoryContext mcxt;
	void	   *docmap;			/* private: SB directory and the loaded SB */
	void	   *live;			/* private: dirty-SB bitmap */
	void	   *l2;				/* private: format 2 liveness (header, rows of the SB read last) */
	SiftKey		first_live;
	uint8		fmt;			/* segment format: SIFT_SEGFMT_* */
	bool		uncached;		/* read once by a maintenance pass: what it reads is not kept by the backend (bm25/segcache.c) */
} SiftSegment;
extern SiftSegment *sift_seg_open(Relation index, const SiftSegEntry *entry, MemoryContext mcxt);
extern void sift_seg_close(SiftSegment *seg);	/* releases buffers only */
typedef struct SiftDocChunk
{
	uint32		sb;
	uint32		ndocs;
	uint64		pagemask[SIFT_PAGEMASK_WORDS];
	uint64		rank_base;		/* segment rank of the SB's first doc */
	bool		dirty;			/* some doc in this SB was vacuumed */
} SiftDocChunk;
extern bool sift_docdir_get(SiftSegment *seg, uint32 nsb, SiftDocSBRef **dir, uint64 **rank_base, void **handle);
extern void sift_docdir_ready(void *handle);
extern PGDLLIMPORT int sift_docdir_min_sb;
typedef enum SiftSegcacheKind
{
	SIFT_SEGCACHE_DOCDIR,
	SIFT_SEGCACHE_BLOB,
	SIFT_SEGCACHE_ATTRDIR,
	SIFT_SEGCACHE_BOUNDS,
	SIFT_SEGCACHE_FIELDDEAD
} SiftSegcacheKind;
extern bool sift_segcache_can_keep(Size size);
extern bool sift_segcache_get(const SiftStreamReader *sr, int kind, uint64 id, Size size, MemoryContext mcxt,
							  void **obj, void **handle);
extern bool sift_segcache_has(const SiftStreamReader *sr, int kind, uint64 id, Size size);
extern void sift_segcache_ready(void *handle);
#ifdef SIFT_TESTING
typedef struct SiftSegCacheStats
{
	uint64		evicted;
	uint64		refused;
} SiftSegCacheStats;
extern SiftSegCacheStats sift_segcache_stats;
#endif
#ifdef SIFT_TESTING
typedef struct SiftDocDirStats
{
	uint64		loads;
	uint64		hits;
	uint64		bytes_read;		/* of directories, cached or not */
} SiftDocDirStats;
extern SiftDocDirStats sift_docdir_stats;
#endif
extern bool sift_seg_docs_next(SiftSegment *seg, uint32 sb, SiftDocChunk *dc);
extern bool sift_seg_page(SiftSegment *seg, const SiftDocChunk *dc, int page,
						  uint64 *present, const uint16 **dl);
extern void sift_seg_page_live(SiftSegment *seg, const SiftDocChunk *dc, int page,
							   uint64 *live);
extern bool sift_seg_sb_dirty(SiftSegment *seg, uint32 sb);
extern int	sift_seg_live_mask(SiftSegment *seg, uint32 sb, int page, uint64 *mask);
/*
 * VACUUM: calls cb for every live doc; clears liveness bits and sets dirty
 * SB bits for deleted ones (generic WAL, <= 4 pages per record). Caller holds
 * the maintenance lock. Returns docs removed; adds to stats.
 */
extern uint64 sift_seg_live_docs(SiftSegment *seg);
/*
 * The rank of the live doc key (its position among the segment's docs, which indexes the liveness bits), -1 when the
 * segment holds no live doc with it; and the deletion of that one doc, the same way VACUUM deletes (the dirty flag, then the
 * bits): true when it was live. The caller holds the maintenance lock (a host without one has a single writer).
 */
extern int64 sift_seg_live_rank(SiftSegment *seg, SiftKey key);
extern bool sift_seg_delete_key(SiftSegment *seg, SiftKey key);
#define SIFT_DF_CLASSES 9
typedef struct SiftDfClassStats
{
	uint64		terms;
	uint64		postings;
	uint64		inline_terms;
	uint64		list_terms;
	uint64		grouped_terms;
	uint64		codec_bytes;	/* inline terms: 0 */
	uint64		sidecar_bytes;	/* group scores, block bounds, tf stream, padding */
} SiftDfClassStats;
typedef struct SiftPartStats
{
	uint64		docmap_dl;		/* dl rows */
	uint64		docmap_presence;	/* the codec chunk of each SB's present docs, its headers and padding */
	uint64		docmap_attr;	/* the INCLUDE values of the SBs */
	uint64		docmap_dir;		/* SB directory */
	uint64		list_codec;		/* LIST blobs */
	uint64		grouped_dir;	/* GROUPED blobs: header, key/poff/base */
	uint64		grouped_payload;	/* ... the containers */
	uint64		gscore;			/* SiftGroupScore */
	uint64		blkbound;		/* block bound rows */
	uint64		tf_l1;
	uint64		tf_nib;
	uint64		tf_esc;
	uint64		align_pad;		/* between the codec blob and its sidecar */
	uint64		pos_ckpt;		/* positions of the blobs: checkpoints */
	uint64		pos_records;	/* ... and records */
	uint64		dict_terms;		/* front-coded suffixes and their two length bytes */
	uint64		dict_entries;	/* df, flags, bound and, for a blob, its lengths */
	uint64		dict_inline_keys;	/* inline keys and tf bytes */
	uint64		dict_inline_pos;	/* inline position records and their length */
	uint64		dict_blocks;	/* block headers */
	uint64		dictidx;		/* DICTIDX and root array */
	uint64		inline_terms;
	uint64		blob_terms;
} SiftPartStats;
typedef struct SiftSegStats
{
	uint64		nterms;
	uint64		postings;
	uint64		dict_bytes;		/* DICT + DICTIDX + root */
	SiftDfClassStats cls[SIFT_DF_CLASSES];
	SiftPartStats parts;
} SiftSegStats;
typedef void (*SiftWalkVisit) (void *arg, const char *term, int len, const SiftTermInfo *info,
							   const SiftKey *keys, const uint8 *tf, const uint16 *dl, int n);
/*
 * Walks every term of the segment (dictionary order) and decodes its
 * postings. With verify, checks the docmap, liveness, dictionary order and
 * counts, postings (subset of the docmap, count == df, tf stream lengths,
 * group and block bounds >= the true maximum computed with ref's k1 and b
 * and the segment's avgdl_ref, position records against tf and dl) and
 * raises ERRCODE_INDEX_CORRUPTED. visit may be NULL. Memory: the dl of the SBs a
 * term touches within half the maintenance memory (as sift_seg_stream), a group and
 * a window of the position records, whatever the segment.
 */
extern void sift_seg_walk(SiftSegment *seg, const SiftScoreRef *ref, bool verify,
						  SiftSegStats *st, SiftWalkVisit visit, void *arg);
/*
 * Streams the live part of the segment: docs first (ascending key, dl), then every term with a live posting in dictionary order (info->df is the live count).
 * The segment is delivered to a merge (the runs of sift_run_from_segment) or a reader of its terms, in memory that does not grow with the segment. term() comes first
 * with info->df the number of live postings, then postings() until they are delivered: key order, tf, the dl of the doc, and with
 * SIFT_TERM_POS in info->flags the records back to back and their lengths. A term comes in batches of one group (a superblock)
 * at most, except a small term of a vacuumed segment, which is counted first and then comes in one. The memory is the dl of
 * the docs of the SBs a term touches, kept for the next term (budget bytes at most, 2.3 bytes a doc; a segment that does not
 * fit has its SBs read again for each term that touches them), a batch, and the blob of the term, which sift_post_open
 * copies whole: about a byte a posting of the hottest term. Without term() the docs only.
 */
typedef struct SiftSegSink
{
	void		(*docs) (void *arg, const SiftKey *keys, const uint16 *dl, const uint16 *fdl, int n);
	void		(*term) (void *arg, const char *term, int len, const SiftTermInfo *info);
	void		(*postings) (void *arg, const SiftKey *keys, const uint8 *tf, const uint16 *dl, const uint8 *pos,
							 const uint32 *poslen, int n);
	bool		field_posting_dl;
} SiftSegSink;
extern void sift_seg_stream(SiftSegment *seg, Size budget, const SiftSegSink *sink, void *arg);
typedef struct SiftSegCursor SiftSegCursor;
typedef struct SiftSegReaders SiftSegReaders;
extern SiftSegCursor *sift_seg_cursor(SiftSegment *seg, SiftSegReaders *readers, const char *lo, int lolen);
extern bool sift_seg_cursor_doc(SiftSegCursor *c, SiftKey *key, uint16 *dl, const uint16 **fdl);
extern void sift_seg_cursor_close(SiftSegCursor *c);
/* kB of postings one pass of a wide prefix gathers: past it the superblocks are built in windows that fit (a test GUC) */
extern PGDLLIMPORT int sift_prefix_gather_kb;
typedef struct SiftAttrRef
{
	uint64		off;
	uint32		len;
	uint32		reserved;
} SiftAttrRef;
typedef struct SiftAttrColHdr
{
	int64		base;
	uint64		unk;
	uint32		reserved;
	uint8		width;
	uint8		flags;
	uint16		pad;
} SiftAttrColHdr;
typedef struct SiftAttrDirEntry
{
	SiftAttrRef ref;
	SiftAttrColHdr zone;
} SiftAttrDirEntry;
#define SIFT_MAX_BM25_FIELDS	16
typedef struct SiftFieldDlRef
{
	uint64		off;			/* stream offset of the record */
	uint32		len;			/* its bytes */
	uint8		dlcode;			/* rows of 16 >> dlcode bits */
	uint8		pad[3];
} SiftFieldDlRef;
StaticAssertDecl(sizeof(SiftFieldDlRef) == 16, "SiftFieldDlRef must be 16 bytes");
typedef struct SiftFieldDlTrailer
{
	uint32		magic;			/* SIFT_FIELDDL_MAGIC */
	uint32		nfields;		/* 1..SIFT_MAX_FIELDS */
	uint64		fdir_off;		/* stream offset of SiftFieldDlRef[nsb][nfields] */
	uint64		sum_dl[SIFT_MAX_BM25_FIELDS];	/* the length of each field over all docs of the segment, vacuumed ones included */
	uint64		ndocs_nz[SIFT_MAX_BM25_FIELDS];	/* the docs that have a word in the field */
} SiftFieldDlTrailer;
StaticAssertDecl(sizeof(SiftFieldDlTrailer) == 272, "SiftFieldDlTrailer must be 272 bytes");
#define SIFT_DIRTY_WINDOW	256
typedef struct DocIndex
{
	uint32		before[SIFT_SB_PAGES];	/* docs on earlier pages (present pages) */
	uint8		maskidx[SIFT_SB_PAGES]; /* present-page index (present pages) */
	const uint8 *rows[SIFT_SB_PAGES];	/* the stored dl row of each present page, NULL for the others */
	uint16		rowlen[SIFT_SB_PAGES];	/* slots of the row: its page's highest present offset */
	uint32		xoff[SIFT_SB_PAGES];	/* where the row of the page starts in xdl */
} DocIndex;
typedef struct DocMap
{
	SiftDocSBRef *dir;
	uint64	   *rank_base;
	uint32		nsb;
	uint32		dir_first;
	uint32		rank_step;
	uint32		rank_at;
	uint64		rank;
	uint32		dirty_first;
	uint8		dirty[SIFT_DIRTY_WINDOW];
	SiftDocSBRef current;
	uint64		dir_off;
	uint64		recs_end;		/* where the SB records end: the directory, or the INCLUDE records after them */
	uint32		ncols;			/* INCLUDE columns the segment holds */
	SiftFieldDlTrailer *ft;		/* field lengths of the segment (SIFT_SEGFMT_FIELDDL), else NULL */
	uint16	   *fxdl[SIFT_MAX_FIELDS];	/* the record of the field in SB fxsb, its rows expanded to 16 bits, one after the other (fxoff) */
	Size		fxcap[SIFT_MAX_FIELDS];
	int64		fxsb[SIFT_MAX_FIELDS];	/* its index in the SB directory, -1 none */
	uint32		xslots;			/* slots of the expanded rows of the loaded SB (xoff of its pages), for fxdl */
	uint8	   *frec;			/* scratch: a record as stored */
	Size		freccap;
	bool		azones;
	const uint8 *adir;			/* their records, by SB, read once the query needs more than a few (attr_ref) */
	SiftAttrDirEntry atmp;			/* the one record read alone, valid until the next attr_ref */
	int			areads;			/* records read alone so far */
	int64		acur[SIFT_ATTR_MAXCOLS];	/* the SB whose record of the column is in arec, -1 none */
	uint8	   *arec[SIFT_ATTR_MAXCOLS];
	Size		arecap[SIFT_ATTR_MAXCOLS];
	SiftAttrColHdr ahdr[SIFT_ATTR_MAXCOLS];
	uint32	   *arow[SIFT_ATTR_MAXCOLS];	/* where the row of each present page starts, from the record of the column (SIFT_SB_PAGES, once read) */
	int64		cur;			/* loaded SB (index into dir), -1 none */
	uint8	   *rec;
	Size		reccap;
	uint64		reclen;			/* bytes of the loaded SB's record */
	uint64		pagemask[SIFT_PAGEMASK_WORDS];
	int			np;				/* present pages */
	int			nwmax;			/* words of offsets of the fullest page */
	uint64	   *om;				/* canonical offset masks of present pages */
	const uint8 *row0;			/* the dl rows of the pages, after the chunk */
	int			dlcode;			/* width of the dl rows: 16 >> dlcode bits */
	bool		indexed;		/* before, maskidx, rows and rowlen are set */
	DocIndex   *ix;
	MemoryContext mcxt;
	uint16	   *xdl;			/* narrow rows expanded to 16 bits, one after the other, for the pages in xdone */
	Size		xcap;
	uint64		xdone[SIFT_PAGEMASK_WORDS];
	bool		live_ok;		/* live_bits holds the bits of SB live_sb */
	uint32		live_sb;
	uint8	   *live_bits;		/* the SB's docs, bit i for rank rank_base + i, from bit rank_base % 8 */
	Size		live_cap;
	bool		live_om_ok;		/* live_om holds the live offsets of the loaded SB's pages */
	uint64	   *live_om;		/* nwmax words per present page, in the order of om */
} DocMap;
#include "bm25/analyze/analyze.h"
extern void sift_wbuf_stage_init(void);
extern uint64 sift_wbuf_seal(Relation index, bool force);
extern uint64 sift_wbuf_seal_vacuum(Relation index);
typedef struct SiftWbufDoc
{
	ItemPointerData tid;
	uint16		dl;
	uint8		nfields;		/* of field_dl */
	const uint16 *field_dl;		/* the lengths of the fields of the doc, NULL for a doc written without (an older build) */
	uint32		nterms;			/* may exceed 64k distinct terms */
	bool		deleted;
	bool		has_pos;		/* true when record carried SIFT_WBUF_POS inline positions */
	const uint32 *hash;
	const uint8 *tf;
	const uint8 *len;
	const char *terms;			/* concatenated, sum(len) bytes */
	const uint16 *poslen;		/* [nterms] byte length of each term's position record (0 for synthetic), NULL when !has_pos */
	const uint8 *pos;			/* concatenated, sum(poslen) bytes, NULL when !has_pos */
} SiftWbufDoc;
typedef struct SiftWbufReader SiftWbufReader;
typedef bool (*SiftWbufPageFilter) (void *arg, const uint64 *bloom, int nwords);
extern bool sift_wbuf_has_field_totals(const SiftSegEntry *entry);
extern void sift_wbuf_skipped_fields(const SiftWbufReader *r, uint64 *ndocs, uint64 *sum);
extern bool sift_wbuf_bloom_has(const uint64 *bloom, int nwords, uint32 hash);
extern void sift_wbuf_note_walked(const SiftWbufReader *r);
extern SiftWbufReader *sift_wbuf_open(Relation index, const SiftSegEntry *entry, MemoryContext mcxt,
									SiftWbufPageFilter filter, void *filter_arg);
extern bool sift_wbuf_next(SiftWbufReader *r, SiftWbufDoc *doc);
extern void sift_wbuf_totals(const SiftWbufReader *r, uint64 *ndocs, uint64 *sum_dl);
extern void sift_wbuf_close(SiftWbufReader *r);
/*
 * VACUUM: calls cb for every live doc and flags the ones it reports dead;
 * returns the docs removed. Caller holds the maintenance lock.
 */
extern int64 sift_wbuf_bulkdelete(Relation index, const SiftSegEntry *entry,
								 IndexBulkDeleteCallback cb, void *cbstate,
								 IndexBulkDeleteResult *stats);
/*
 * bm25/parallel.h - shared state of a parallel-aware Sift BM25 Search / Sift BM25 Count
 *
 *
 * The state lives in the custom scan node's DSM chunk. Range scans (heap-order
 * matches, count) hand out morsels of superblocks from one atomic counter.
 * A ranked scan hands out morsels of its bound-ordered units the same way and
 * shares the threshold: every participant keeps a top-k of what it scored,
 * publishes the k-th best score it holds (any participant's is a lower bound
 * of the final k-th best, so the maximum prunes for all), and the last one to
 * finish merges the published hits and emits them; the others return none.
 *
 * A filter the scan pushes down (the bitmap of the other quals) is built once, by the first participant that needs it, and published
 * in the area as the arrays of its masks, which every other participant reads in place.
 */
#ifndef SIFT_PARALLEL_H
#define SIFT_PARALLEL_H
#include "core/par/portable.h"
typedef struct SiftParHit
{
	SiftKey		key;			/* the visible tuple */
	SiftKey		root;			/* the index entry that found it (differs along a HOT chain) */
	float4		score;
} SiftParHit;
typedef struct SiftParSlot
{
	dsa_pointer hits;
	int64		nhits;
	bool		streaming;		/* producer streams bounded chunks through hits */
	bool		ready;			/* streaming: chunk in hits is ready for the emitter */
	bool		eof;			/* streaming: producer finished */
} SiftParSlot;
#ifdef PG_CACHE_LINE_SIZE
#define SIFT_PAR_LINE	PG_CACHE_LINE_SIZE
#else
#define SIFT_PAR_LINE	128
#endif
#define SIFT_PAR_PAD(name, type)	char name[SIFT_PAR_LINE - sizeof(type)]
typedef struct SiftParShared
{
	int			nplanned;		/* participants the plan counts on: workers + leader */
	int			nslots;
	uint32		nsb;			/* range scans: superblocks [0, nsb) */
	uint32		morsel;			/* range scans: superblocks per claim */
	char		pad_plan[SIFT_PAR_LINE - 2 * sizeof(int) - 2 * sizeof(uint32)];
	pg_atomic_uint64 next;		/* next morsel */
	SIFT_PAR_PAD(pad_next, pg_atomic_uint64);
	SiftAtomicBound theta;		/* ranked: the threshold */
	SIFT_PAR_PAD(pad_theta, SiftAtomicBound);
	pg_atomic_uint32 filter_state;	/* SIFT_PAR_FILTER_* */
	ConditionVariable filter_cv;	/* signalled when the filter is ready */
	dsa_pointer filter_bm;		/* the published filter (SiftParFilterHdr, its superblocks, its rows) */
	char		pad_filter[SIFT_PAR_LINE];
	slock_t		mutex;			/* guards what follows */
	int			nattached;
	int			nfinished;
	bool		emitter_taken;
	bool		wbuf_taken;
	bool		stream_done;
	ConditionVariable stream_cv;
	pg_atomic_uint32 units_state;
	ConditionVariable units_cv;
	dsa_pointer units;
	int64		units_n;
	dsa_pointer bind;			/* ranked: bind of the leader, see sift_plan_export */
	Size		bind_len;
	SiftParSlot slot[FLEXIBLE_ARRAY_MEMBER];
} SiftParShared;
typedef struct SiftPar
{
	SiftParShared *sh;
	dsa_area   *area;
	int			slot;
} SiftPar;
extern Size sift_par_estimate(int nworkers);
/* Leader: (re)initializes the chunk for a scan over nsb superblocks */
extern void sift_par_init(SiftParShared *sh, int nworkers, uint32 nsb);
extern void sift_par_reinit(SiftParShared *sh, dsa_area *area, int nworkers, uint32 nsb);
extern void sift_par_set_bind(SiftParShared *sh, dsa_area *area, const void *data, Size len);
extern const void *sift_par_get_bind(const SiftPar *par, Size *len);
extern void sift_par_attach(SiftPar *par);
/* Range scans: the next superblock range [lo, hi); the SiftNextRangeFn of the iterator */
extern bool sift_par_next_range(void *arg, uint32 *lo, uint32 *hi);
extern bool sift_par_next_units(SiftPar *par, int64 nunit, int64 *lo, int64 *hi);
extern void sift_par_publish(SiftPar *par, const SiftParHit *hits, int64 n);
extern bool sift_par_finish(SiftPar *par);
extern SiftParHit *sift_par_collect(SiftPar *par, int64 *n);
#endif							/* SIFT_PARALLEL_H */
#endif							/* SIFT_SEGMENT_H */
