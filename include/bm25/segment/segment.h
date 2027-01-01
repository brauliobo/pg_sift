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
typedef struct SiftTermMatcher SiftTermMatcher;
#endif							/* SIFT_DICT_H */
#ifndef SIFT_POSTING_H
#define SIFT_POSTING_H
#include "core/sift.h"
#include "bm25/query/query.h"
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
typedef Size (*SiftPositionRead)(void *arg, uint8 *dst, Size cap);
typedef void (*SiftPostingHeader)(void *arg, const SiftTermInfo *info);
typedef struct SiftPostingCursor SiftPostingCursor;
#define sift_post_open ((SiftPostingCursor *(*)(SiftStreamReader *sr, const SiftTermInfo *info, MemoryContext mcxt)) sift_vtbl_bm25_host[19])
#define sift_post_open_verified ((SiftPostingCursor *(*)(SiftStreamReader *sr, const SiftTermInfo *info, MemoryContext mcxt)) sift_vtbl_bm25_host[20])
#define sift_post_cursor ((sift_cur *(*)(SiftPostingCursor *c)) sift_vtbl_bm25_host[16])
#define sift_post_rewind ((void (*)(SiftPostingCursor *c)) sift_vtbl_bm25_host[24])
typedef struct SiftGroupBounds
{
	uint32		gid;
	uint8		bound;
	uint8		blk_bound[SIFT_BLKS_PER_SB];
} SiftGroupBounds;
#define sift_post_bounds ((const SiftGroupBounds *(*)(SiftPostingCursor *c, int *n)) sift_vtbl_bm25_host[14])
#define sift_post_group_tf ((void (*)(SiftPostingCursor *c, uint8 *tf)) sift_vtbl_bm25_host[17])
#define sift_post_has_positions ((bool (*)(const SiftPostingCursor *c)) sift_vtbl_bm25_host[18])
typedef struct SiftPosBuf
{
	uint32	   *v;
	uint32		n;
	uint32		cap;
	MemoryContext mcxt;
} SiftPosBuf;
#define sift_post_positions ((void (*)(SiftPostingCursor *c, uint32 rank, SiftPosBuf *out)) sift_vtbl_bm25_host[23])
typedef struct SiftPosReader SiftPosReader;
#define sift_post_pos_reader ((SiftPosReader *(*)(SiftPostingCursor *c, MemoryContext mcxt)) sift_vtbl_bm25_host[22])
#define sift_post_pos_next ((const uint8 *(*)(SiftPosReader *r, uint32 *len)) sift_vtbl_bm25_host[21])
#define sift_post_check ((void (*)(SiftPostingCursor *c)) sift_vtbl_bm25_host[15])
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
extern int64 sift_wbuf_bulkdelete(Relation index, const SiftSegEntry *entry, IndexBulkDeleteCallback cb, void *cbstate, IndexBulkDeleteResult *stats);
#ifndef SIFT_PARALLEL_H
#define SIFT_PARALLEL_H
#include "core/sift.h"
typedef struct SiftParShared SiftParShared;
typedef struct SiftPar
{
	SiftParShared *sh;
	dsa_area   *area;
} SiftPar;
#define sift_par_estimate ((Size (*)(int nworkers)) sift_vtbl_bm25_host[7])
#define sift_par_free ((void (*)(SiftParShared *sh, dsa_area *area)) sift_vtbl_bm25_host[8])
#define sift_par_init ((void (*)(SiftParShared *sh, int nworkers, uint32 nsb)) sift_vtbl_bm25_host[9])
#define sift_par_reinit ((void (*)(SiftParShared *sh, dsa_area *area, int nworkers, uint32 nsb)) sift_vtbl_bm25_host[10])
#define sift_par_set_bind ((void (*)(SiftParShared *sh, dsa_area *area, const void *data, Size len)) sift_vtbl_bm25_host[11])
extern const void *sift_par_get_bind(const SiftPar *par, Size *len);
extern bool sift_par_next_range(void *arg, uint32 *lo, uint32 *hi);
#endif							/* SIFT_PARALLEL_H */
#endif							/* SIFT_SEGMENT_H */
