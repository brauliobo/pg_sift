#ifndef SIFT_SEGMENT_H
#define SIFT_SEGMENT_H
extern void (*const sift_vtbl_bm25_host[])(void);
#include "core/host.h"
#include "core/cachebudget.h"
#define SIFT_ATTR_MAXCOLS	8
enum SiftAttrState
{
	SIFT_AV_VALUE = 0,
	SIFT_AV_NULL,
	SIFT_AV_UNKNOWN
};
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
#ifndef SIFT_DICT_H
#define SIFT_DICT_H
#include "core/sift.h"
#include "bm25/query/query.h"
#include "core/f1/page.h"
#define SIFT_DICT_BLOCK_MAX_BYTES	PG_UINT16_MAX	/* the length of a block is the first two bytes of it */
#define SIFT_INLINE_MAX			2	/* df <= this: postings inline in the entry */
#define SIFT_TERM_INLINE		0x02	/* postings in inline_keys/inline_tf */
#define SIFT_TERM_POS			0x08	/* the postings have position records (bm25/posting/posting.h): at the end of the term blob, or inline */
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
typedef bool (*SiftDictVisit) (void *arg, const char *term, int len, const SiftTermInfo *info);
extern void sift_dict_scan(SiftDict *d, const char *lo, int lolen, const char *hi, int hilen, SiftDictVisit fn, void *arg);
typedef struct SiftTermMatcher SiftTermMatcher;
#endif							/* SIFT_DICT_H */
#ifndef SIFT_POSTING_H
#define SIFT_POSTING_H
#include "core/sift.h"
#include "bm25/query/query.h"
#ifndef SIFT_DICT_H
#define SIFT_DICT_H
#include "core/sift.h"
#include "bm25/query/query.h"
#include "core/f1/page.h"
#define SIFT_DICT_BLOCK_MAX_BYTES	PG_UINT16_MAX	/* the length of a block is the first two bytes of it */
#define SIFT_INLINE_MAX			2	/* df <= this: postings inline in the entry */
#define SIFT_TERM_INLINE		0x02	/* postings in inline_keys/inline_tf */
#define SIFT_TERM_POS			0x08	/* the postings have position records (bm25/posting/posting.h): at the end of the term blob, or inline */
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
typedef bool (*SiftDictVisit) (void *arg, const char *term, int len, const SiftTermInfo *info);
extern void sift_dict_scan(SiftDict *d, const char *lo, int lolen, const char *hi, int hilen, SiftDictVisit fn, void *arg);
typedef struct SiftTermMatcher SiftTermMatcher;
#endif							/* SIFT_DICT_H */
#include "core/f1/page.h"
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
#define sift_postw_begin ((SiftPostingWriter *(*)(SiftStreamWriter *sw, const SiftScoreRef *ref, MemoryContext mcxt)) sift_vtbl_bm25_host[50])
#define sift_postw_add ((void (*)(SiftPostingWriter *w, const SiftKey *keys, const uint8 *tf, const uint16 *dl, int n, const uint8 *pos, const uint32 *poslen)) sift_vtbl_bm25_host[49])
typedef Size (*SiftPositionRead)(void *arg, uint8 *dst, Size cap);
typedef void (*SiftPostingHeader)(void *arg, const SiftTermInfo *info);
#define sift_postw_end_term_mem ((const uint8 *(*)(SiftPostingWriter *w, SiftTermInfo *info, MemoryContext mcxt)) sift_vtbl_bm25_host[51])
typedef struct SiftPostingCursor SiftPostingCursor;
#define sift_post_open ((SiftPostingCursor *(*)(SiftStreamReader *sr, const SiftTermInfo *info, MemoryContext mcxt)) sift_vtbl_bm25_host[43])
#define sift_post_open_verified ((SiftPostingCursor *(*)(SiftStreamReader *sr, const SiftTermInfo *info, MemoryContext mcxt)) sift_vtbl_bm25_host[44])
#define sift_post_cursor ((sift_cur *(*)(SiftPostingCursor *c)) sift_vtbl_bm25_host[40])
#define sift_post_rewind ((void (*)(SiftPostingCursor *c)) sift_vtbl_bm25_host[48])
typedef struct SiftGroupBounds
{
	uint32		gid;
	uint8		bound;
	uint8		blk_bound[SIFT_BLKS_PER_SB];
} SiftGroupBounds;
#define sift_post_bounds ((const SiftGroupBounds *(*)(SiftPostingCursor *c, int *n)) sift_vtbl_bm25_host[38])
#define sift_post_group_tf ((void (*)(SiftPostingCursor *c, uint8 *tf)) sift_vtbl_bm25_host[41])
#define sift_post_has_positions ((bool (*)(const SiftPostingCursor *c)) sift_vtbl_bm25_host[42])
typedef struct SiftPosBuf
{
	uint32	   *v;
	uint32		n;
	uint32		cap;
	MemoryContext mcxt;
} SiftPosBuf;
#define sift_post_positions ((void (*)(SiftPostingCursor *c, uint32 rank, SiftPosBuf *out)) sift_vtbl_bm25_host[47])
typedef struct SiftPosReader SiftPosReader;
#define sift_post_pos_reader ((SiftPosReader *(*)(SiftPostingCursor *c, MemoryContext mcxt)) sift_vtbl_bm25_host[46])
#define sift_post_pos_next ((const uint8 *(*)(SiftPosReader *r, uint32 *len)) sift_vtbl_bm25_host[45])
#define sift_post_check ((void (*)(SiftPostingCursor *c)) sift_vtbl_bm25_host[39])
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
#define sift_segw_begin ((SiftSegmentWriter *(*)(SiftWriteTarget *wt, uint64 gen, const SiftScoreRef *ref, MemoryContext mcxt, bool positions, Size budget)) sift_vtbl_bm25_host[79])
#define sift_segw_add_docs ((void (*)(SiftSegmentWriter *w, const SiftKey *keys, const uint16 *dl, const uint16 *fdl, int n)) sift_vtbl_bm25_host[78])
#define sift_segw_begin_term ((SiftPostingWriter *(*)(SiftSegmentWriter *w, const char *term, int len)) sift_vtbl_bm25_host[80])
#define sift_segw_end_term ((void (*)(SiftSegmentWriter *w)) sift_vtbl_bm25_host[81])
#define sift_segw_finish ((void (*)(SiftSegmentWriter *w, SiftSegEntry *entry)) sift_vtbl_bm25_host[82])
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
#define sift_seg_open ((SiftSegment *(*)(Relation index, const SiftSegEntry *entry, MemoryContext mcxt)) sift_vtbl_bm25_host[72])
#define sift_seg_close ((void (*)(SiftSegment *seg)) sift_vtbl_bm25_host[63])	/* releases buffers only */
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
extern bool sift_segcache_get(const SiftStreamReader *sr, int kind, uint64 id, Size size, MemoryContext mcxt, void **obj, void **handle);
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
#define sift_seg_docs_next ((bool (*)(SiftSegment *seg, uint32 sb, SiftDocChunk *dc)) sift_vtbl_bm25_host[68])
#define sift_seg_page ((bool (*)(SiftSegment *seg, const SiftDocChunk *dc, int page, uint64 *present, const uint16 **dl)) sift_vtbl_bm25_host[73])
#define sift_seg_page_live ((void (*)(SiftSegment *seg, const SiftDocChunk *dc, int page, uint64 *live)) sift_vtbl_bm25_host[74])
#define sift_seg_sb_dirty ((bool (*)(SiftSegment *seg, uint32 sb)) sift_vtbl_bm25_host[75])
#define sift_seg_live_mask ((int (*)(SiftSegment *seg, uint32 sb, int page, uint64 *mask)) sift_vtbl_bm25_host[70])
#define sift_seg_live_docs ((uint64 (*)(SiftSegment *seg)) sift_vtbl_bm25_host[69])
#define sift_seg_live_rank ((int64 (*)(SiftSegment *seg, SiftKey key)) sift_vtbl_bm25_host[71])
#define sift_seg_delete_key ((bool (*)(SiftSegment *seg, SiftKey key)) sift_vtbl_bm25_host[67])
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
#define sift_seg_walk ((void (*)(SiftSegment *seg, const SiftScoreRef *ref, bool verify, SiftSegStats *st, SiftWalkVisit visit, void *arg)) sift_vtbl_bm25_host[77])
typedef struct SiftSegSink
{
	void		(*docs) (void *arg, const SiftKey *keys, const uint16 *dl, const uint16 *fdl, int n);
	void		(*term) (void *arg, const char *term, int len, const SiftTermInfo *info);
	void		(*postings) (void *arg, const SiftKey *keys, const uint8 *tf, const uint16 *dl, const uint8 *pos,
							 const uint32 *poslen, int n);
	bool		field_posting_dl;
} SiftSegSink;
#define sift_seg_stream ((void (*)(SiftSegment *seg, Size budget, const SiftSegSink *sink, void *arg)) sift_vtbl_bm25_host[76])
typedef struct SiftSegCursor SiftSegCursor;
typedef struct SiftSegReaders SiftSegReaders;
#define sift_seg_cursor ((SiftSegCursor *(*)(SiftSegment *seg, SiftSegReaders *readers, const char *lo, int lolen)) sift_vtbl_bm25_host[64])
#define sift_seg_cursor_doc ((bool (*)(SiftSegCursor *c, SiftKey *key, uint16 *dl, const uint16 **fdl)) sift_vtbl_bm25_host[66])
#define sift_seg_cursor_close ((void (*)(SiftSegCursor *c)) sift_vtbl_bm25_host[65])
extern PGDLLIMPORT int sift_prefix_gather_kb;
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
#include "bm25/query/query.h"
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
extern SiftWbufReader *sift_wbuf_open(Relation index, const SiftSegEntry *entry, MemoryContext mcxt, SiftWbufPageFilter filter, void *filter_arg);
extern bool sift_wbuf_next(SiftWbufReader *r, SiftWbufDoc *doc);
extern void sift_wbuf_totals(const SiftWbufReader *r, uint64 *ndocs, uint64 *sum_dl);
extern void sift_wbuf_close(SiftWbufReader *r);
extern int64 sift_wbuf_bulkdelete(Relation index, const SiftSegEntry *entry, IndexBulkDeleteCallback cb, void *cbstate, IndexBulkDeleteResult *stats);
#ifndef SIFT_PARALLEL_H
#define SIFT_PARALLEL_H
#include "core/sift.h"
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
#define sift_par_estimate ((Size (*)(int nworkers)) sift_vtbl_bm25_host[29])
#define sift_par_init ((void (*)(SiftParShared *sh, int nworkers, uint32 nsb)) sift_vtbl_bm25_host[31])
#define sift_par_reinit ((void (*)(SiftParShared *sh, dsa_area *area, int nworkers, uint32 nsb)) sift_vtbl_bm25_host[34])
#define sift_par_set_bind ((void (*)(SiftParShared *sh, dsa_area *area, const void *data, Size len)) sift_vtbl_bm25_host[35])
extern const void *sift_par_get_bind(const SiftPar *par, Size *len);
#define sift_par_attach ((void (*)(SiftPar *par)) sift_vtbl_bm25_host[27])
extern bool sift_par_next_range(void *arg, uint32 *lo, uint32 *hi);
#define sift_par_next_units ((bool (*)(SiftPar *par, int64 nunit, int64 *lo, int64 *hi)) sift_vtbl_bm25_host[32])
#define sift_par_publish ((void (*)(SiftPar *par, const SiftParHit *hits, int64 n)) sift_vtbl_bm25_host[33])
#define sift_par_finish ((bool (*)(SiftPar *par)) sift_vtbl_bm25_host[30])
#define sift_par_collect ((SiftParHit *(*)(SiftPar *par, int64 *n)) sift_vtbl_bm25_host[28])
#endif							/* SIFT_PARALLEL_H */
#endif							/* SIFT_SEGMENT_H */
