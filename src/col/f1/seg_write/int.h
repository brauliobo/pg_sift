/*
 * col/f1/seg_write/int.h - what the files of the segment writer share
 * the statics one file of the writer calls from another
 */
#ifndef SIFT_COL_SEG_WRITE_INT_H
#define SIFT_COL_SEG_WRITE_INT_H

#include "core/memtrack.h"
#include "col/f1/ktab.h"
#include "col/f1/spool.h"
#include "col/f1/seg/int.h"

/* The entries of the point directory of one leaf: the key and the row number (in the segment) of each row with a value; bad: some unit cannot be listed (an overflow value, inline strings, too many rows) */
typedef struct OrdBlock
{
	uint32		nch;			/* chunks (0: none) */
	uint32		nent;
	uint32		nvals;
	SiftBlob	tab;
} OrdBlock;

typedef struct PointAcc
{
	int64	   *key;
	uint32	   *row;
	uint64	   *tid;			/* the heap address of each entry (a table of addresses, option point_tid_columns), else NULL */
	uint32		n;
	uint32		cap;
	bool		bad;
	bool		want;			/* the index names the leaf (option point_tid_columns) */
	bool		tids;			/* ... and wants the table to list heap addresses */
	bool		ends;			/* ... and keeps the ends of its order only (sift_cgord_pay, column format minor 40) */
	bool		tperm;			/* the order of the text leaf names its strings by their dictionary codes (version 5), so the dictionary is written to be read in place */
	bool		spool;			/* the leaf has an order array alone (no point directory, not grouped): its entries are in vals and nulls, not in the arrays below */
	bool		unordered;		/* some entry has a key or an address before that of the entry added before it */
	int64		last_key;
	uint64		last_tid;
	SiftEntSet	vals;
	SiftEntSet	nulls;
	bool		ord;			/* the leaf also gets a global order block (col/f1/gorder/gorder.h): the entries are kept for it, with the addresses of the rows without a value */
	int64	   *gk;				/* ord with a group leaf: the group of each entry of key, and of each one of ntid (a row with no group is left out when the block is built) */
	uint8	   *gok;
	int64	   *ngk;
	uint8	   *ngok;
	uint64	   *ntid;
	uint32		nn;
	uint32		ncap;
	uint32		gcap;
	OrdBlock	ob[2];			/* its blocks once built: the plain order, and (the group of the build's choice) the order sorted by group, which is the second slot of the leaf */
	uint32		nslots;			/* the block, once built at the end of the segment (0: none) */
	bool		exact;			/* ... with the slot count of SIFT_CPOINT_EXACT */
	SiftCPackPar par;			/* ... or as a packed table (par.pbits not 0, SIFT_CPOINT_PACKED): nslots is its entries */
	uint32		nkeys;
	uint32		words;
	StringInfoData tab;
} PointAcc;

/* The rows of each code of the dictionary of a leaf of the option count_columns, over the units added; bad: a unit stores strings inline or has an overflow value, so the rows would not add up */
typedef struct CountAcc
{
	uint32	   *rows;
	uint32		cap;
	bool		bad;
} CountAcc;

/* The small-set summaries (or the sorted runs) of one leaf: the blobs of its units one after the other and where each starts */
#define CDICT_LOOKUP_MIN	1024

#define LST_MIN_UNITS		64		/* a segment of fewer units keeps no leaf statistics: its zone arrays are a few pages */
#ifndef SEG_MIRROR_BYTES
#define SEG_MIRROR_BYTES	6144	/* what the mirror of the header page may take of it (col/f1/seg_write/mirror.c) */
#endif

/* The ranges of the stream the header page mirrors, in the order they are dropped when they do not all fit: the last go first */
typedef enum MirrorPrio
{
	MIR_ORDER = 1,				/* the headers of the global order blocks */
	MIR_POINTS,					/* the footer, header, records and parameters of the point directories */
	MIR_ZONES,					/* the directory of the zones */
	MIR_PAGG,					/* the header of the pre-aggregates */
	MIR_SETS,					/* the headers of the small-set summaries, the sorted runs and the sketches */
	MIR_HEAD,					/* the schema and the unit directory */
	MIR_ZONEARR					/* the zone arrays of the leaves: last, so that they never displace the rest */
} MirrorPrio;

typedef struct MirrorPiece
{
	uint64		off;
	uint32		len;
	uint32		at;				/* of its bytes in bytes */
	MirrorPrio	prio;
} MirrorPiece;

typedef struct SetAcc
{
	StringInfoData blobs;
	uint64	   *off;			/* [capsb + 1]; unit u's blob is blobs[off[u], off[u + 1]) */
	bool		any;			/* some unit has one */
	uint32		kinds;			/* SETS_EXACT, SETS_BLOOM, SETS_PRES (RUNS_ORD, RUNS_IDENT): the kinds of blob the units have */
} SetAcc;

/*
 * The key groups of a scope segment (docs/COL-SCOPE.md): runs of consecutive units that hold the rows of one scope key, with the cube of the rows of the run. A unit of the segment holds a
 * few rows of each member of its key, so no unit has a table of the members; the run holds hundreds of them. The open group collects the leaves its cube reads, a closed one keeps its blob.
 */
typedef struct KeyGroups
{
	bool		on;
	MemoryContext cx;			/* the work of closing a group */
	SiftCPaggSpec spec;			/* the dims of the cube of a group: those of the segment that fit a run, with their integer measures */
	SiftCPaggSpec calspec;		/* the cells of days of the first calendar dim, the cube that the id sets by month go with (ndims 0: none) */
	int			nleaf;			/* the leaves the cube reads */
	int			leaf[SIFT_COL_MAX_COLS];
	int64	  **vals;			/* [nleaf] the rows of the open group, in the key domain, valcap of them: it grows with the group, up to SIFT_SUPER_KEY_ROWS */
	uint32		valcap;
	uint64	  **nulls;			/* ... their null and overflow bits, and whether any is set */
	uint64	  **ovf;
	bool	   *anynull;
	bool	   *anyovf;
	bool	   *ready;
	uint32		first;			/* the open group: its first unit, its units, its rows, its key */
	uint32		nunits;
	uint32		rows;
	int64		key;
	uint32		ng;				/* the closed groups: first unit, units, and the blobs of their cubes */
	uint32		cap;
	uint32	   *gfirst;
	uint32	   *gn;
	uint64	   *xsplit;			/* [ng] the bytes of the merged cube which the cube of the dims of the rows follows, and then the rollup of the rows (SUPER_X), in the blob of the group */
	uint64	   *cubeoff;		/* [ng + 1] */
	StringInfoData cube;
	uint64	   *setsoff;		/* [ng + 1]: the id sets of each group, in sets (a section after the cubes: reading a cube never crosses them) */
	StringInfoData sets;		/* [bytes of the cells of days u64][the cells][the id sets by month] */
} KeyGroups;

struct SiftColSegWriter
{
	SiftMemTracker tracker;		/* the tree of mcxt, held to the budget the writer was begun with */
	KeyGroups  *kg;				/* NULL: not a scope segment, or its pre-aggregates are off (segw_kg_add decides at the first unit) */
	bool		kg_known;
	SiftWriteTarget *wt;
	SiftColFill *fill;	/* the found flags of every unit are filled from the parent tables, and the stamps are written (sift_colw_set_fill) */
	SiftColFoundView *found;	/* the view of a batch with leaves of its own for the flags, NULL for a schema without connections */
	uint64		index_rows;		/* the rows of the index (sift_colw_set_index_rows) */
	uint64		gen;
	const SiftColSchema *schema;
	const SiftCcPolicy *pol;	/* [ncols] compression policy per leaf, NULL: plain chunks */
	MemoryContext mcxt;
	MemoryContext scxt;			/* the entries of the order arrays the writer holds (col/f1/spool.h): a context of their own, to measure them */
	MemoryContext dcxt;			/* the dictionaries of the STR leaves and the rows counted for their codes: what the strings of the segment take */
	MemoryContext pcxt;			/* the arrays of the point directories and of the order arrays that keep theirs, and the tables built from them */
	SiftStreamWriter *sw;
	SiftCDict **dict;			/* [ncols], STR leaves */
	uint32	  **dictmap;		/* [ncols] scratch: batch code -> segment code */
	bool	   *inl;			/* [ncols] scratch: the STR leaf is stored inline in the unit being added */
	SiftCZone  *zones;			/* [unit * ncols + col] */
	MirrorPiece *mirror;		/* what segw_mirror took of the stream so far */
	int			nmirror;
	int			capmirror;
	StringInfoData mirror_bytes;
	uint8	   *lst;			/* the leaf statistics block (seg_int.h LstHeader), made with the zones; NULL for a segment of fewer than LST_MIN_UNITS units */
	Size		lstlen;
	SiftCPaggSpec pagg;			/* the pre-aggregates to write (docs/COL-PREAGG.md) */
	SiftCLeafAgg *lagg;			/* [unit * ncols + col] exact sums of the INT leaves */
	uint64	   *cubeoff;		/* [unit]: offset of the unit's cube blob in cube; [nsb] the end */
	StringInfoData cube;		/* the cube blobs of all units */
	uint64	   *ecubeoff;		/* the same for the element blobs (minor 4) */
	StringInfoData ecube;
	uint64	   *xcubeoff;		/* the same for the exception cubes and element blobs (minor 19): a unit with none has an empty blob */
	StringInfoData xcube;
	uint64	   *xecubeoff;
	StringInfoData xecube;
	bool		excepts;		/* the units may get exceptions: a sift_col index, written under a setting that allows them */
	bool		anyexc;			/* some unit has exceptions: the segment is column format minor 19 */
	bool		anymeaslen;		/* some unit has a rollup with the length of each measure: the segment is column format minor 36 */
	uint64	   *pmask;			/* [unit * SIFT_PAGEMASK_WORDS]: the pages of its superblock that hold the rows of the unit (superunits) */
	SiftColSBRef *sbdir;
	uint32		nsb;
	uint32		capsb;
	uint64		rows;
	uint32		sb_lo;
	uint32		sb_hi;
	int			keycol;			/* the leaf the key-cut units are cut by (the first of cut), -1: none */
	bool		arrival;		/* the units are in the order they were written, not the order of the key: the segment does not record a cut (sift_colw_set_arrival) */
	int			ncut;			/* the leaves the units are cut by (the key_cut of the index, the cut of a scope), recorded after the schema; 0: by TID range */
	int			cut[SIFT_COL_CUT_MAX];
	uint32		aim_rows;		/* the rows of a unit of the page cut of the table: a key-cut unit's cube is budgeted as that unit's */
	bool		keyed;			/* the units are key-cut: the segment is column format minor 17 */
	SiftColFirstUnitFn first_fn;	/* told the first unit (sift_colw_on_first_unit) */
	void	   *first_arg;
	uint8		format;			/* SiftSegEntry.format: what the writer was begun with (a segment with a version section needs SIFT_COL_FORMAT_VERS, the sift_table sees to it); 4 writes the tags of overflow values */
	uint8		setting;		/* the minor the caller asked for, before the schema and the kinds narrowed it: 7 lets a cube hold min and max, 9 a unit the rollup of its rows, 10 a unit the small-set summary of a leaf, 12 the sorted run of a leaf */
	SetAcc	   *set;			/* [ncols], NULL unless the segment keeps small-set summaries (sift_colw_set_preagg) */
	bool		anysets;
	bool		anypres;		/* some unit keeps a key list or bitmap of a leaf (minor 15) */
	bool		anyrunl;		/* ... and one of them as runs of consecutive keys (minor 24) */
	SetAcc	   *run;			/* [ncols], NULL unless the segment keeps sorted runs (sift_colw_set_preagg) */
	bool		anyruns;
	bool		anyheads;		/* ... and one of them has its head (column format minor 18) */
	SetAcc	   *hll;			/* [ncols], NULL unless the segment keeps HyperLogLog sketches (sift_colw_set_preagg) */
	bool		anyhll;
	SiftCKtab  *kt;				/* the key tables of the leaves the index keeps key lists for (minor 22), NULL when the segment has none to keep */
	StringInfoData ktab;
	CountAcc   *cnt;			/* [ncols], NULL unless the segment counts the rows of the codes of some leaf (option count_columns, minor 24) */
	PointAcc   *pt;				/* [ncols], NULL unless the segment keeps point directories (sift_colw_set_preagg) */
	bool		anypoints;		/* some leaf has a point directory to write */
	bool		anyord;			/* some leaf has a global order block to write (minor 30; minor 21 had chunks of SIFT_CGORD_ROWS) */
	bool		anydual;		/* ... and some leaf a second one, sorted by group (minor 31) */
	bool		anydense;		/* ... and some chunk codes its addresses with the bits of its largest offset (minor 38) */
	bool		anytextord;		/* ... and some leaf of text (minor 32) */
	bool		anytextperm;	/* ... whose strings it names by dictionary codes (minor 42) */
	bool		wantord;		/* some leaf has a global order block to write: its addresses are packed, so the segment is of the rooted layout */
	bool		wantends;		/* ... some leaf will, so the segment is of the rooted layout whether or not it has a point directory */
	bool		anyends;		/* ... and some of them keeps the ends of the order only (minor 40) */
	bool		anycompact;		/* ... and some of them is a compact block (minor 41) */
	bool		anyseek;		/* ... and some chunk is a seekable one (minor 44) */
	bool		anypacked;		/* ... and one of them is a packed table (column format minor 36) */
	bool		anytids;		/* ... and one of them lists heap addresses, or the rows of the values of a list in the frame of the addresses (column format minor 16) */
	bool		inexact;		/* some unit lacks its kinds: the segment keeps the minor it has (minor 14 promises complete kinds) */
	uint8	   *dform;			/* [ncols] the dictionary is written in blocks to be read in place (DICT_BLOCKS), and with the order to be searched in place (DICT_LOOKUP): minor 14; 0: the compact form */
	StringInfoData buf;
	/* the version section: one VersUnit per unit, the vectors of the units, the range of the xids */
	VersUnit   *vunit;
	StringInfoData vblob;
	bool		anyver;
	uint32		vmin;
	uint32		vmax;
};

extern void	segw_sw_pad8(SiftStreamWriter *sw);

/* The entries a set of the order arrays holds in memory before it writes a run: the sets of the leaves, two for each, share a quarter of the budget of the writer (at least a run of 128 entries) */
static inline uint32
segw_set_rows(const SiftColSegWriter *w)
{
	return (uint32) Min(Max(w->tracker.budget / 4 / ((Size) Max(w->schema->ncols, 1) * 2 * sizeof(SiftEnt)), 128), SIFT_ESET_ROWS);
}

/* The bytes of a block of an order array the writer keeps in memory before they go to a file: its leaves share a quarter of its budget (at least SIFT_BLOB_MIN) */
static inline Size
segw_blob_mem(const SiftColSegWriter *w)
{
	return Max(w->tracker.budget / 4 / (Size) Max(w->schema->ncols, 1), (Size) SIFT_BLOB_MIN);
}

extern bool	segw_elem_point(const SiftColSegWriter *w, int c);

extern bool	segw_gorder_grouped(const SiftColSegWriter *w, int c);

extern bool	segw_gorder_plain(const SiftColSegWriter *w, int c);

extern void	segw_add_preagg(SiftColSegWriter *w, const SiftColBatch *b, Size unit_bytes);

extern void	segw_add_vers(SiftColSegWriter *w, const SiftColBatch *b);

/* The key groups (col/f1/seg_write/groups.c): the unit just encoded (its zones are in place) joins the open group of its key or opens one; at the end the closed ones are written by build_super */
extern void	segw_kg_add(SiftColSegWriter *w, const SiftCPaggCol *cols, uint32 nrows);
extern void	segw_kg_close(SiftColSegWriter *w);

extern uint64	segw_put8(SiftColSegWriter *w, const void *data, Size len);
/* Writes the bytes to the stream and keeps a copy for the mirror of the header page (prio: how long it stays when they do not all fit); segw_mirror alone keeps the copy of bytes written at off */
extern void	segw_mirror(SiftColSegWriter *w, MirrorPrio prio, uint64 off, const void *data, Size len);
extern void	segw_write_mirrored(SiftColSegWriter *w, MirrorPrio prio, const void *data, Size len);
/* The mirror for a header page that lists nextents extents (palloc'd), NULL with *len 0: nothing to mirror */
extern void *segw_mirror_block(SiftColSegWriter *w, uint32 nextents, uint32 *len);

extern bool	segw_rooted_ok(const SiftColSegWriter *w);

extern void	segw_build_points(SiftColSegWriter *w);

/* Drops the entries a leaf spooled: its order array cannot be written */
extern void	segw_drop_spool(PointAcc *a);

/* Closes the files of the point directories and order arrays: after the segment is written */
extern void	segw_free_points(SiftColSegWriter *w);

extern void	segw_write_points(SiftColSegWriter *w, SiftSectionRef *sec);

extern void	segw_write_dicts(SiftColSegWriter *w, SiftSectionRef *sec);
extern bool	segw_dict_uncached(const SiftColSegWriter *w, int c, int pct);

extern SetsLeaf *	segw_layout_blobs(SiftColSegWriter *w, const SetAcc *acc, Size *at, uint64 *start, uint64 *bytes, int *nleaves);

extern void	segw_write_blobs(SiftColSegWriter *w, const SetAcc *acc, uint32 magic, SetsLeaf *sl, int n);

extern void	segw_write_zones(SiftColSegWriter *w, SiftSectionRef *sec);

extern void	segw_write_vers(SiftColSegWriter *w);

#endif