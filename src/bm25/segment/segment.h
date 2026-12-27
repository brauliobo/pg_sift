/*
 * bm25/segment/segment.h - immutable segments: writer (build, promotion, merge) and
 * reader (docmap, liveness, dictionary, term cursors).
 *
 * Stream layout: DOCMAP, POSTINGS, DICT, DICTIDX, dictionary root array.
 * DOCMAP: one record per SB with docs, in SB order, each 4-byte aligned:
 *   u32 ndocs, u32 chunk_len, codec chunk of the present docs
 *   (sift_chunk_encode), zero pad to 4, then for every present page in page
 *   order a u16 dl row indexed by offset (slot off-1) up to the page's
 *   highest present offset (absent slots 0); then the SB directory
 *   SiftDocSBRef[nsb] and a final u32 nsb. A doc's rank (liveness bit) is
 *   its position in key order. Liveness: one bit per doc in rank order, plus
 *   a dirty bit per SB (LIVE pages, see core/page.h).
 */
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

#include "bm25/dict/dict.h"
#include "bm25/posting/posting.h"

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

/* The attribute source of the index a target writes (NULL: it has no INCLUDE column, or the host keeps none); bm25/attr.c */
extern SiftAttrSrc *sift_attr_src(SiftWriteTarget *wt, MemoryContext mcxt);

/*
 * Writer: docs first (strictly ascending key; dl 0 for text without
 * tokens), then terms (strictly ascending bytes, possibly none). avgdl_ref
 * is the segment's own avgdl, so only k1 and b of ref are used. positions:
 * the terms' postings carry position records (SIFT_SEG_POSITIONS).
 */
typedef struct SiftSegmentWriter SiftSegmentWriter;

#ifdef SIFT_TESTING
/* sift.test_segfmt: the segment format a build, promotion or merge writes (0 = the build's own, SIFT_WRITE_SEGFMT) */
extern PGDLLIMPORT int sift_test_segfmt;
/* sift.test_dead_windows: the windows the dead postings of the segments were counted in (set 0 before) */
extern PGDLLIMPORT int sift_test_dead_windows;
#endif

/* budget: of the whole write, of which the writer takes its share (sift_merge_writer_bytes) */
extern SiftSegmentWriter *sift_segw_begin(SiftWriteTarget *wt, uint64 gen,
										  const SiftScoreRef *ref, MemoryContext mcxt, bool positions, Size budget);
/* fdl: the lengths of the fields of each doc (nfields each, see sift_segw_fields), NULL for a segment without */
extern void sift_segw_add_docs(SiftSegmentWriter *w, const SiftKey *keys, const uint16 *dl, const uint16 *fdl, int n);

extern SiftPostingWriter *sift_segw_begin_term(SiftSegmentWriter *w, const char *term, int len);
extern void sift_segw_end_term(SiftSegmentWriter *w);

/* Writes sections, LIVE pages (all live) and the header; fills the directory entry */
extern void sift_segw_finish(SiftSegmentWriter *w, SiftSegEntry *entry);

/* Reader: opened per scan or maintenance pass; everything lives in mcxt */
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

/* Reads the header and the dictionary root; ERRCODE_INDEX_CORRUPTED on format errors */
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

/*
 * The SB directory of the segment's docmap (nsb entries) and the doc rank where each SB starts (nsb + 1),
 * for the caller to fill: false when it must read them, true when they are those of an earlier query
 * (bm25/docdir.c). Call sift_docdir_ready(handle) once filled and checked. Both live as long as seg's memory context.
 */
extern bool sift_docdir_get(SiftSegment *seg, uint32 nsb, SiftDocSBRef **dir, uint64 **rank_base, void **handle);
extern void sift_docdir_ready(void *handle);
extern PGDLLIMPORT int sift_docdir_min_sb;

/*
 * size bytes (SIMD aligned) of what a kind of immutable bytes of the segment of sr holds at id, for the caller to fill: false
 * when it must (then call sift_segcache_ready(handle) once filled and checked; a NULL handle is memory of mcxt that nobody
 * keeps), true when they are those of an earlier query (bm25/segcache.c). Kept bytes live as long as mcxt.
 */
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
/* Is what sift_segcache_get would return already there and filled: no entry made, nothing pinned */
extern bool sift_segcache_has(const SiftStreamReader *sr, int kind, uint64 id, Size size);
extern void sift_segcache_ready(void *handle);

/* sift_post_open of a term of the segment, uncached when it is read once */
#ifdef SIFT_TESTING
/* Entries dropped for room, and blobs that did not fit though a cursor held every entry (sift._test_read_stats) */
typedef struct SiftSegCacheStats
{
	uint64		evicted;
	uint64		refused;
} SiftSegCacheStats;
extern SiftSegCacheStats sift_segcache_stats;
#endif

#ifdef SIFT_TESTING
/* Directories read from the segment and found in the backend's cache (sift._test_read_stats) */
typedef struct SiftDocDirStats
{
	uint64		loads;
	uint64		hits;
	uint64		bytes_read;		/* of directories, cached or not */
} SiftDocDirStats;
extern SiftDocDirStats sift_docdir_stats;
#endif

/* First SB >= sb with docs; false past the last one */
extern bool sift_seg_docs_next(SiftSegment *seg, uint32 sb, SiftDocChunk *dc);

/*
 * Present offsets of page (sb*256 + page) and their dl row (dl[off-1]);
 * present is zero and dl NULL for pages without docs (false). present and dl
 * may be NULL when the caller wants neither: the rows of format 3 are narrower than 16
 * bits on disk and expanded on request. dl valid until the next docmap call
 * on seg.
 */
extern bool sift_seg_page(SiftSegment *seg, const SiftDocChunk *dc, int page,
						  uint64 *present, const uint16 **dl);

/* Live offsets of a page (== present unless dc->dirty) */
extern void sift_seg_page_live(SiftSegment *seg, const SiftDocChunk *dc, int page,
							   uint64 *live);

/* Does the SB hold vacuumed docs, known without reading its docs (false when the segment has none there) */
extern bool sift_seg_sb_dirty(SiftSegment *seg, uint32 sb);

/*
 * For a dirty SB (sift_seg_sb_dirty): the live postings of the pages of group g that pages, a subset of g's, selects, and the live offsets
 * of one page among a mask's. They read the SB's docs only in format 1; format 2 keeps the live offsets of the SB's pages in its liveness run
 */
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

/* Where the bytes of a segment go (sift._test_segment_parts): the DOCMAP, the blobs of the terms with postings and the DICT */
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

/* The postings of one group of a term, in key order, with their tf and the dl of their docs (a term comes in several groups) */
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

/*
 * The same live part of a segment as a cursor, for a merge that reads its input segments directly: the docs in key order, or the
 * terms from lo (NULL: the first), each with its live postings in key order. A cursor reads either, not both. next_term gives info->df an upper bound on live postings; the term and info are valid until the next call.
 */
typedef struct SiftSegCursor SiftSegCursor;

/*
 * The readers of a merge: the cursors over its input segments share the work of reading a term's postings (its decode state and the
 * arrays of its group and pending postings), which a cursor holds only while it reads them, and share a doc cache.
 */
typedef struct SiftSegReaders SiftSegReaders;

/* readers: NULL for a cursor of the docs */
extern SiftSegCursor *sift_seg_cursor(SiftSegment *seg, SiftSegReaders *readers, const char *lo, int lolen);
/* fdl: the lengths of the fields of the doc (sift_seg_cursor_nfields of them), valid until the next call; NULL for none */
extern bool sift_seg_cursor_doc(SiftSegCursor *c, SiftKey *key, uint16 *dl, const uint16 **fdl);
extern void sift_seg_cursor_close(SiftSegCursor *c);

/* kB of postings one pass of a wide prefix gathers: past it the superblocks are built in windows that fit (a test GUC) */
extern PGDLLIMPORT int sift_prefix_gather_kb;

/* The record of one column of a SB (SIFT_SEGFMT_ATTR): where it is and how long; the records are grouped by column and the trailer is SiftAttrRef[nsb][ncols], u64 recs_end, u32 ncols, u32 nsb */
typedef struct SiftAttrRef
{
	uint64		off;
	uint32		len;
	uint32		reserved;
} SiftAttrRef;

/* The header of a column's record of a SB; the rows of its present pages follow */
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

/* Reader docmap state */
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

#endif							/* SIFT_SEGMENT_H */
