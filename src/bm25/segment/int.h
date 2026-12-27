/*
 * bm25/segment/int.h - shared by the files of the segment code (segment.c, writer.c, liveness.c, walk.c, livestream.c).
 */
#ifndef SIFT_SEGMENT_INT_H
#define SIFT_SEGMENT_INT_H

#include "core/host.h"

#include "core/f1/live/live.h"
#include "bm25/segment/segment.h"

#define ULL(x)			((unsigned long long) (x))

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

/* segment.c: the docmap of the reader */
extern SIFT_INTERNAL DocMap *docmap(SiftSegment *seg);
extern SIFT_INTERNAL DocMap *loaded(SiftSegment *seg, const SiftDocChunk *dc);
extern SIFT_INTERNAL DocMap *indexed(SiftSegment *seg, const SiftDocChunk *dc);

#endif							/* SIFT_SEGMENT_INT_H */
