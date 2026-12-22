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

#include "bm25/attr.h"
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

/*
 * The values of the INCLUDE columns (SIFT_SEGFMT_ATTR): per column and SB one record after the docmap records (the records of a column are
 * together, so a statement reads the pages of the columns it tests), with a base, the code that stands for "unknown" and the rows of the SB's present
 * pages in the width the range of the SB's values needs. A slot holds 0 for NULL, v - base + 1
 * for the value v, the unknown code for a doc whose heap tuple was gone when the segment was written. A column that is not an integer-like type has
 * no rows (flags SIFT_ATTR_NOROWS): every doc passes its tests.
 */
#define SIFT_ATTR_NOROWS	1
#define SIFT_ATTR_NOUNK		2		/* no doc of the SB is unknown in this column: base and unk are its exact range, and a test no value of it passes drops the SB (an older segment never sets it) */
#define SIFT_ATTR_MAXWIDTH	56
#define SIFT_ATTR_RAW		64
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
typedef void (*SiftWriteProgress) (void *arg, uint64 docs);

#ifdef SIFT_TESTING
/* sift.test_segfmt: the segment format a build, promotion or merge writes (0 = the build's own, SIFT_WRITE_SEGFMT) */
extern PGDLLIMPORT int sift_test_segfmt;
/* sift.test_dead_windows: the windows the dead postings of the segments were counted in (set 0 before) */
extern PGDLLIMPORT int sift_test_dead_windows;
#endif

/*
 * The shares of the budget of a segment write: the inputs (a merge's cursors, the scratch of their segments and their doc caches) take half,
 * the writer a quarter (its SB buffers and every spool of a section it writes out of order), the term being written an eighth, and the
 * writer's fixed state (stream pages, FST registry, the buffers of a staged term) the last eighth
 */
static inline Size
sift_merge_reader_bytes(Size budget)
{
	return budget / 2;
}

static inline Size
sift_merge_writer_bytes(Size budget)
{
	return budget / 4;
}

/* budget: of the whole write, of which the writer takes its share (sift_merge_writer_bytes) */
extern SiftSegmentWriter *sift_segw_begin(SiftWriteTarget *wt, uint64 gen,
										  const SiftScoreRef *ref, MemoryContext mcxt, bool positions, Size budget);
/* fdl: the lengths of the fields of each doc (nfields each, see sift_segw_fields), NULL for a segment without */
extern void sift_segw_add_docs(SiftSegmentWriter *w, const SiftKey *keys, const uint16 *dl, const uint16 *fdl, int n);
/* The segment keeps the length of each of nfields fields of its docs (format SIFT_SEGFMT_FIELDDL); before the first doc */
extern void sift_segw_fields(SiftSegmentWriter *w, int nfields);
/* The values of the INCLUDE columns of the docs that follow are fetched from src when an SB is flushed; before the first doc */
extern void sift_segw_use_arena(SiftSegmentWriter *w, SiftSpoolArena *arena);
extern void sift_segw_finish_docs(SiftSegmentWriter *w);
extern void sift_segw_attrs(SiftSegmentWriter *w, const SiftAttrSrc *src);
extern void sift_segw_track(SiftSegmentWriter *w, SiftWriteProgress progress, void *arg);
extern void sift_segw_captured_attrs(SiftSegmentWriter *w, uint16 layout);
extern void sift_segw_add_docs_attrs(SiftSegmentWriter *w, const SiftKey *keys, const uint16 *dl, const uint16 *fdl,
									const int64 *values, const uint8 *nulls, int n);

#define SIFT_ATTR_COLS(layout)		((layout) & 0xff)
#define SIFT_ATTR_INTLIKE(layout)	((layout) >> 8)

/* Terms that take more than term_bytes in memory are staged in temporary files as they arrive (sift_postw_spool), before the first term */
extern void sift_segw_spool(SiftSegmentWriter *w, Size term_bytes);

/* Returns the posting writer for this term; finish it with sift_segw_end_term */
extern SiftScoreRef sift_segw_score_ref(const SiftSegmentWriter *w);
extern SiftPostingWriter *sift_segw_begin_term(SiftSegmentWriter *w, const char *term, int len);
extern void sift_segw_end_term(SiftSegmentWriter *w);

/*
 * The segment written by several processes: each writes a range of the terms into a writer that has a stream of its own for the term
 * blobs (post: its offsets count from 0) and the dictionary entries of the terms in the file ent. The writer of the docs then appends the ranges in
 * term order (avgdl: what the ranges were scored with, which the docs must come to): the blobs of a range after the padding to 4 bytes the stream of a single writer has, the entries to the dictionary with
 * the offsets of the blobs moved to where they landed. The segment is the one a single writer makes, byte for byte.
 */
extern SiftSegmentWriter *sift_segw_begin_range(SiftStreamWriter *post, SiftSpool *ent, const SiftScoreRef *ref, MemoryContext mcxt, bool f21);
typedef void (*SiftEmitTerm)(void *arg, const char *term, int len, const SiftTermInfo *info);
typedef void (*SiftReadTerm)(void *arg, void *out, Size len);
extern SiftSegmentWriter *sift_segw_begin_emit(SiftStreamWriter *sw, SiftEmitTerm emit, void *arg, const SiftScoreRef *ref, MemoryContext mcxt, bool f21);
extern void sift_segw_receive_term(SiftSegmentWriter *w, const char *term, int len, SiftTermInfo *info, SiftReadTerm read, void *arg);
extern void sift_segw_external_fst(SiftSegmentWriter *w);
extern void sift_segw_adopt_fst(SiftSegmentWriter *w, SiftSpool *sp, uint64 estimate);
extern int sift_segw_range_entry(SiftSpool *ent, char *term, SiftTermInfo *info);
extern uint64 sift_segw_range_terms(const SiftSegmentWriter *w);
#ifdef SIFT_TESTING
extern uint64 sift_segw_range_postings(const SiftSegmentWriter *w);
#endif
extern void sift_segw_adopt_range(SiftSegmentWriter *w, SiftSpool *post, SiftSpool *ent, uint64 nterms, const SiftScoreRef *ref);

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
extern void sift_seg_init(void);
/* As sift_seg_open, for a segment that a merge or a VACUUM reads once and then deletes: its blobs, directories and sums stay in mcxt */
extern SiftSegment *sift_seg_open_once(Relation index, const SiftSegEntry *entry, MemoryContext mcxt);
extern void sift_seg_close(SiftSegment *seg);	/* releases buffers only */
/* Gives back the buffers of the SB it read last (read again when needed) */
extern void sift_seg_release_sb(SiftSegment *seg);

typedef struct SiftDocChunk
{
	uint32		sb;
	uint32		ndocs;
	uint64		pagemask[SIFT_PAGEMASK_WORDS];
	uint64		rank_base;		/* segment rank of the SB's first doc */
	bool		dirty;			/* some doc in this SB was vacuumed */
} SiftDocChunk;

/* The fields whose length each doc of the segment has (0 for a segment of an older format: it has the doc's length only), and their sums over all its docs, vacuumed ones included */
extern int	sift_seg_nfields(SiftSegment *seg);
extern void sift_seg_field_sums(SiftSegment *seg, uint64 *sum_dl);

/* The fields of the index the segment is of (what a merge writes for its docs: those of the segment's own trailer when it has one) */
extern int	sift_seg_index_nfields(SiftSegment *seg);

/* The length of each field over the live docs of a segment of format SIFT_SEGFMT_FIELDDL (the sums of its trailer less those of the docs VACUUM removed) */
extern void sift_seg_live_field_sums(SiftSegment *seg, uint64 *sum_dl);

/* Checks the lengths of the fields of every doc and their sums against the tf of the words of the postings (corruption otherwise) */
extern void sift_seg_verify_fields(SiftSegment *seg);

/* The lengths of nf fields of every doc of a segment of an older format, [rank][field] over all its docs (rank order), from the tf of the words of its postings; allocated in mcxt */
extern uint16 *sift_seg_legacy_field_dl(SiftSegment *seg, int nf, MemoryContext mcxt);

/* The lengths of the nf fields of the doc at off (0-based) of page: from the segment's records, or from legacy (sift_seg_legacy_field_dl) when it has none */
extern float4 sift_seg_field_avgdl_ref(SiftSegment *seg, int field);
extern uint16 sift_seg_doc_field_dl(SiftSegment *seg, const SiftDocChunk *dc, int page, int off, const uint16 *legacy, int nf, int field);
extern void sift_seg_doc_fields(SiftSegment *seg, const SiftDocChunk *dc, int page, int off, const uint16 *legacy, int nf, uint16 *out);

/* The rows of field f (0-based) of the pages of a block (SIFT_BLK_PAGES pages) set in want that have docs, as sift_seg_block_dl has the docs' lengths; valid until the next docmap call on seg */
extern void sift_seg_block_field_dl(SiftSegment *seg, const SiftDocChunk *dc, int block, uint32 want, int f, const uint16 **rows);

/* The columns of INCLUDE a segment holds values of (0 for a segment of an older format) */
extern int	sift_seg_attr_ncols(SiftSegment *seg);

/* Does a column of superblock sb leave no doc that passes the tests (read from the headers of the records, not their rows) */
extern bool sift_seg_attr_excludes(SiftSegment *seg, uint32 sb, const SiftAttrTest *tests, int n);

/* One column of the pages of a block (SIFT_BLK_PAGES pages) set in want that have docs: the rows of their slots, NULL for the others */
typedef struct SiftAttrBlock
{
	int64		base;
	uint64		unk;
	int			width;
	bool		norows;
	const uint8 *row[SIFT_BLK_PAGES];
	int			nslots[SIFT_BLK_PAGES];	/* the slots of each row */
} SiftAttrBlock;

extern void sift_seg_attr_page_mask(const SiftAttrBlock *ab, int pg, const SiftAttrTest *test, uint64 *mask, uint64 *unknown);
extern void sift_seg_block_attr(SiftSegment *seg, const SiftDocChunk *dc, int block, uint32 want, int col, SiftAttrBlock *out);

/* The value of slot (offset - 1) in the row of page pg of the block: an SiftAttrState, and the value in *v for SIFT_AV_VALUE */
static inline int
sift_attr_get(const SiftAttrBlock *a, int pg, int slot, int64 *v)
{
	uint64		code;
	uint64		bit;

	if (a->norows || a->row[pg] == NULL)
		return SIFT_AV_UNKNOWN;
	if (a->width == SIFT_ATTR_RAW)
	{
		memcpy(v, a->row[pg] + slot * sizeof(*v), sizeof(*v));
		return a->row[pg][a->nslots[pg] * sizeof(*v) + slot];
	}
	bit = (uint64) slot * a->width;
	memcpy(&code, a->row[pg] + (bit >> 3), sizeof(code));
	code = (code >> (bit & 7)) & ((UINT64CONST(1) << a->width) - 1);
	if (code == 0)
		return SIFT_AV_NULL;
	if (code == a->unk)
		return SIFT_AV_UNKNOWN;
	*v = (int64) ((uint64) a->base + code - 1);
	return SIFT_AV_VALUE;
}

/* Docs of one SB; false when the segment has none there */
extern bool sift_seg_docs(SiftSegment *seg, uint32 sb, SiftDocChunk *dc);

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
/* The index file is built again in place: what the backend keeps of its segments names the contents before */
extern void sift_segcache_drop_file(const RelFileLocator *loc);

/* sift_segcache_get of the segment, whose bytes are in its memory context alone when it is read once */
static inline bool
sift_seg_cache_get(SiftSegment *seg, int kind, uint64 id, Size size, void **obj, void **handle)
{
	if (!seg->uncached)
		return sift_segcache_get(&seg->sr, kind, id, size, seg->mcxt, obj, handle);
	*handle = NULL;
	*obj = MemoryContextAllocAligned(seg->mcxt, size, SIFT_SIMD_ALIGN, MCXT_ALLOC_HUGE);
	return false;
}

/* sift_post_open of a term of the segment, uncached when it is read once */
static inline SiftPostingCursor *
sift_seg_post_open(SiftSegment *seg, const SiftTermInfo *info, MemoryContext mcxt)
{
	return seg->uncached ? sift_post_open_uncached(&seg->sr, info, mcxt) : sift_post_open(&seg->sr, info, mcxt);
}
#ifdef SIFT_TESTING
/* Entries dropped for room, and blobs that did not fit though a cursor held every entry (sift._test_read_stats) */
typedef struct SiftSegCacheStats
{
	uint64		evicted;
	uint64		refused;
} SiftSegCacheStats;
extern SiftSegCacheStats sift_segcache_stats;
extern Size sift_segcache_bytes(void);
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

/*
 * The dl rows of the pages of block (SIFT_BLK_PAGES pages) of the SB in dc whose bit is set in want, NULL for the pages that have no docs
 * or are not wanted; valid until the next docmap call on seg
 */
extern void sift_seg_block_dl(SiftSegment *seg, const SiftDocChunk *dc, int block, uint32 want, const uint16 **rows);

/* Live offsets of a page (== present unless dc->dirty) */
extern void sift_seg_page_live(SiftSegment *seg, const SiftDocChunk *dc, int page,
							   uint64 *live);

/* Does the SB hold vacuumed docs, known without reading its docs (false when the segment has none there) */
extern bool sift_seg_sb_dirty(SiftSegment *seg, uint32 sb);

/*
 * The docs and tokens of the segment that are live. The header's count of a segment of format 1 holds its vacuumed docs too; in
 * format 2 the liveness header keeps the dead ones, so the totals are exact.
 */
extern void sift_seg_live_totals(SiftSegment *seg, uint64 *ndocs, uint64 *sum_dl);

/*
 * Do the dfs the segment's terms carry (info.ldf) count its live docs: its table of dead postings is the one of the liveness rows
 * now and was when the segment read its first df (a VACUUM changes the rows first, the table after, in its cleanup). False for a
 * vacuumed segment of format 1
 */
extern bool sift_seg_live_stable(SiftSegment *seg);

/* Is the doc of the key live (true in a clean SB, and for a key the segment does not hold) */
extern bool sift_seg_key_live(SiftSegment *seg, SiftKey key);

/*
 * Sets info->ldf, the df of the live docs, of a term the dictionary gave (format 2: its df less the dead postings of its slot,
 * or the live ones of its inline keys). info->df, which sizes the posting lists, stays.
 */
extern void sift_seg_term_stats(SiftSegment *seg, SiftTermInfo *info);

/*
 * For a dirty SB (sift_seg_sb_dirty): the live postings of the pages of group g that pages, a subset of g's, selects, and the live offsets
 * of one page among a mask's. They read the SB's docs only in format 1; format 2 keeps the live offsets of the SB's pages in its liveness run
 */
extern uint64 sift_seg_live_count(SiftSegment *seg, const sift_grp *g, const uint64 *pages);
extern int	sift_seg_live_mask(SiftSegment *seg, uint32 sb, int page, uint64 *mask);
/* A cursor over the groups of all the live docs of the segment, which the complement of a match is taken from (ANDNOT) */
extern sift_cur *sift_seg_live_cursor(SiftSegment *seg, MemoryContext cx);

/* Keeps in mask, a subset of the present offsets of a page of a dirty SB (dc->dirty), the live ones; returns how many are left */
extern int	sift_seg_page_mask_live(SiftSegment *seg, const SiftDocChunk *dc, int page, uint64 *mask);

/* The live docs of an SB as a group of bitmaps, a row per page with live docs (legacy is its storage for old segments); NULL for an SB without */
extern const sift_grp *sift_seg_live_rows(SiftSegment *seg, uint32 sb, sift_grp *legacy);

extern bool sift_seg_lookup(SiftSegment *seg, const char *term, int len, SiftTermInfo *info);

/* Does the dictionary term still have a posting of a live doc (always true in a clean segment) */
extern bool sift_seg_term_live(SiftSegment *seg, const SiftTermInfo *info);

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
/*
 * Counts the vacuumed postings of each term again, when docs were cleared since they were counted. VACUUM does it after the merges,
 * so a segment it rewrites does not pay for a table that is dropped; until then the old table stands (see sift_seg_live_stable).
 * Also refreshes the persisted dirty-block bound override sidecar in live2 whenever h.ndead advanced.
 */
extern void sift_seg_refresh_dead(SiftSegment *seg, const SiftScoreRef *ref);

/* Persisted dirty-block bound overrides from live2 (bm25/livebounds.c) */
extern void sift_seg_refresh_bounds(SiftSegment *seg, const SiftScoreRef *ref);
extern bool sift_seg_has_live_bounds(SiftSegment *seg);
extern bool sift_seg_apply_live_bounds(SiftSegment *seg, uint64 post_off, uint32 sb,
									   const uint8 disk[SIFT_BLKS_PER_SB], uint8 out[SIFT_BLKS_PER_SB]);

extern int64 sift_seg_bulkdelete(SiftSegment *seg, IndexBulkDeleteCallback cb, void *cbstate,
								 IndexBulkDeleteResult *stats);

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

/* df class bounds: class i holds lo[i] <= df < lo[i + 1] */
extern const uint32 sift_df_class_lo[SIFT_DF_CLASSES];
extern const char *const sift_df_class_name[SIFT_DF_CLASSES];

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

extern SiftSegReaders *sift_seg_readers(Size budget, int depth);
/* What a merge holds for an input of nsb SBs, and more for each input that reads a term */
extern Size sift_seg_input_bytes(void);
extern Size sift_seg_term_bytes(void);
extern Size sift_seg_sb_bytes(void);
/* readers: NULL for a cursor of the docs */
extern SiftSegCursor *sift_seg_cursor(SiftSegment *seg, SiftSegReaders *readers, const char *lo, int lolen);
/* fdl: the lengths of the fields of the doc (sift_seg_cursor_nfields of them), valid until the next call; NULL for none */
extern bool sift_seg_cursor_doc(SiftSegCursor *c, SiftKey *key, uint16 *dl, const uint16 **fdl);
extern int	sift_seg_cursor_nfields(const SiftSegCursor *c);
extern bool sift_seg_cursor_term(SiftSegCursor *c, const char **term, int *len, SiftTermInfo *info);
/* The next live posting of the term; rec / len: its position record (NULL when the term has none). Read until false, which gives back what reading the term holds. */
extern bool sift_seg_cursor_posting(SiftSegCursor *c, SiftKey *key, uint8 *tf, uint16 *dl, const uint8 **rec, uint32 *len);
extern void sift_seg_cursor_close(SiftSegCursor *c);

/* The live docs of the segment and their dl, as sift_seg_stream would deliver them (a dirty segment counts them) */
extern void sift_seg_live_stats(SiftSegment *seg, uint64 *ndocs, uint64 *sum_dl);

#endif							/* SIFT_SEGMENT_H */
