#ifndef SIFT_COL_H
#define SIFT_COL_H

#include "core/range.h"
#include "core/varint.h"
#include "core/simd_kern.h"
#include "core/wide_datum.h"
#include "core/filter.h"

struct SiftCGOrdBuf;
struct SiftCGOrdWant;
struct SiftCGOrdCuts;

#define SIFT_COL_FORMAT_MIN_READ 3			/* the oldest minor 3.1 reads; 3.0 read only minor 3 (no release wrote 0 to 2) */
#define SIFT_COL_FORMAT_VERS	4			/* the minor a segment with a version section needs, whatever sift.col_format_minor says */
#define SIFT_COL_FORMAT_PRESENCE	15		/* 3.3: the segment has the key list or bitmap (every distinct key) of some leaf in some unit; written only for an index whose key_columns keep a key list or bitmap, and then for a schema that has no shredded leaves or whose every kind is known */
#define SIFT_COL_FORMAT_KEYED	17			/* 3.4: the segment's units are cut by the range of the declared key (the reloption key_cut), not by superblock, and list their TIDs; written only for an index with the reloption key_cut and sift.col_format_minor 15 or more */
#define SIFT_COL_FORMAT_ROWKEY	43	/* 4.0: the index has a tombstone log (directory kind SIFT_SEG_TOMB) and the rows of its write buffer carry the transaction that inserted them (option track_changes) */
#define SIFT_COL_FORMAT_WBUFKEY	55	/* 5.1: the pages of the write buffer of a key_cut index with an integer key start with the range of the keys of their rows (SiftColPageHead), so that a read of a range of keys skips the pages that hold none of it: the format of the directory entry of the buffer, so that an older release refuses the index */
#define SIFT_COL_FORMAT_MAX_READ SIFT_COL_FORMAT_WBUFKEY	/* the newest minor this build reads */
#define SIFT_COL_META_FLAG		0x00010000	/* SiftMetaPageData.flags: this is a sift_col index */
#define SIFT_COL_MAX_COLS		128
#define SIFT_TBL_F2_MAX_COLS	1600		/* columns of a sift_table of format major 2: the 1,600 of PostgreSQL (MaxHeapAttributeNumber) */
#define SIFT_F2_MAX_COLS		1024		/* leaves of an index of format major 2: its granules name a column in 10 bits */
#define SIFT_COL_MAX_VALUE		0x3FFFFFFF	/* bytes of a string value: PostgreSQL's 1 GB */
#define SIFT_COL_UNIT_MAX_BYTES	SIFT_COL_MAX_VALUE	/* bytes of the strings of one leaf in one unit; the values past it are stored as overflow */
#define SIFT_COL_DICT_MAX_ENTRY	255			/* a longer string is never a dictionary entry of a segment: its unit stores the strings inline */
#define SIFT_COL_DICT_MAX_BYTES	(64 << 20)	/* bytes of one segment dictionary: a unit that would exceed it stores its strings inline */
#define SIFT_COL_UNIT_MAX_ROWS	(SIFT_SB_PAGES * MaxHeapTuplesPerPage)
/* ---------------------------------------------------------------------------
 * 1. Leaf columns and values
 * ------------------------------------------------------------------------- */

/* One leaf of a unit as the writer sees it, in the key domain; key is the segment's code for a dictionary leaf. n: the rows of the unit, the elements of the unit's list for a leaf of one */
typedef struct SiftCPaggCol
{
	const int64 *key;
	const uint64 *nulls;
	const uint64 *ovf;
	uint32		n;
	bool		ready;					/* key is usable: false for a STR leaf stored inline and for a leaf that was not decoded */
	bool		ranged;					/* the caller knows the zone: lo and hi bound the keys of the rows that are not NULL (false: not known) */
	int64		lo,
				hi;
} SiftCPaggCol;

typedef enum SiftColKind
{
	SIFT_COLK_SCALAR = 1,
	SIFT_COLK_GROUP				/* array of objects: its value in a row is the element count; its children are SCALAR leaves */
} SiftColKind;

/* Storage class. Every chunk holds integers in the key domain: INT as is, F4/F8 as the order-preserving key of the IEEE bits, STR a dictionary code */
typedef enum SiftColStore
{
	SIFT_COLS_INT = 1,			/* int2, int4, int8, bool, date, timestamp, timestamptz (and a GROUP's counts) */
	SIFT_COLS_F4,
	SIFT_COLS_F8,
	SIFT_COLS_STR,				/* text, varchar, char, name; per-segment dictionary */
	/*
	 * Opaque bytes of any length (up to 1 GB) with an exact round trip: numeric, uuid, long text, jsonb, arrays. The engine never
	 * interprets them; the owner of the segment (the table AM) defines the image. Not filterable except IS NULL, no dictionary, zones
	 * carry only nvals/nnull. The index AM does not offer it (CREATE INDEX refuses those types).
	 */
	SIFT_COLS_VAR
} SiftColStore;

#define SIFT_COL_MAX_SCALE		18	/* numeric precision (and so scale) the INT class holds exactly */
#define SIFT_COL_MAX_LANES		3	/* SIFT_COL_MAX_WIDE_SCALE (core/wide_datum.h) is the same limit for a scaled 128-bit integer of two lanes */

#define SIFT_COLD_ASTEXT	0x0002	/* a shredded text leaf that holds the `->>` text of any scalar (astext): not the string a jsonpath or `@>` compares; set in the index definition, the segments are those of a text leaf */
#define SIFT_COLD_NOIMAGE	0x0008	/* the image of an array that keeps its lengths is not stored: the head is NULL in every row (and lossy), the lanes and the elements hold the array; set in the index definition (option array_images) */
#define SIFT_COLD_SHAPE		0x0004	/* a range or network head and its lanes: told from the lengths of an array, which has as many VARLENA lanes */
#define SIFT_COLD_NET		0x0010	/* with SIFT_COLD_SHAPE: the head of a network (inet, cidr): the node of its block and the host bits inside it, a range has the start and the end */
#define SIFT_COLD_FOUND	0x0020	/* the flag of a connection (col/f1/conn/conn.h, leaf "<fk>#found"): the parent row of the key was found; not a column of the table, its attno is the attribute that holds the key */
#define SIFT_COLD_SCOPE	0x0040	/* the derived key of a scope (col/scope/ffi.h, leaf "<key_name>#scope"): the scope key of the row through its scope relation, an int8; NULL in every row an entity segment or the write buffer holds, filled in the scope segments; not a column of the table, its attno is the attribute that holds the member key */
#define SIFT_COLD_DERIVED	(SIFT_COLD_FOUND | SIFT_COLD_SCOPE)	/* a leaf no column of the table holds: the writer of a segment fills it from another table */
#define SIFT_COLD_LOSSY		0x0001	/* values that may not fit the declared type, or whose bytes are not the type's equality (char without a length): predicates on it must not be pushed down */

/*
 * Logical type of a leaf, part of the stored schema and of its hash. It is a tag of the format, not of any host: a host maps its own types
 * to it at its boundary (the PostgreSQL side is col/pg.h) and keeps what it cannot name here as OTHER, resolving the exact type from
 * its own catalog. The tag never changes how a chunk is stored (that is the storage class).
 */
typedef enum SiftColType
{
	SIFT_COLT_OTHER = 0,
	SIFT_COLT_BOOL,
	SIFT_COLT_INT2,
	SIFT_COLT_INT4,
	SIFT_COLT_INT8,
	SIFT_COLT_FLOAT4,
	SIFT_COLT_FLOAT8,
	/*
	 * Exact decimal, in one of three forms told apart by the head leaf: a scaled integer of the INT class (SiftColDef.scale, precision <= 18),
	 * a scaled 128-bit integer of two INT lanes (precision <= 38), or the canonical image of the number in a STR head with its display scale
	 * as the INT lane after it.
	 */
	SIFT_COLT_NUMERIC,
	SIFT_COLT_TEXT,				/* text, varchar, char(n), name */
	SIFT_COLT_BYTEA,
	SIFT_COLT_DATE,
	SIFT_COLT_TIMESTAMP,
	SIFT_COLT_TIMESTAMPTZ,
	SIFT_COLT_UUID,
	SIFT_COLT_JSONB,
	SIFT_COLT_MONEY,			/* INT class: the int64 count of the smallest currency unit */
	SIFT_COLT_INTERVAL,			/* three INT lanes: the canonical total as 128 bits (two lanes) and the month and day counts */
	SIFT_COLT_TIME,				/* INT class: the int64 microseconds since midnight */
	SIFT_COLT_ENUM,				/* INT class: the OID of the enum value (its order is the catalog's, read when a query runs) */
	SIFT_COLT_VARLENA,			/* STR class: the image of a varlena datum that no other tag names (an array, a range, a multirange, inet, cidr, bit, varbit), the varlena itself */
	SIFT_COLT_MACADDR,			/* STR class: the 6 bytes of the datum */
	SIFT_COLT_MACADDR8,			/* STR class: the 8 bytes of the datum */
	SIFT_COLT_TIMETZ,			/* STR class: the 12 bytes of the datum (the microseconds, then the zone in seconds), never compared as bytes */
	SIFT_COLT_END
} SiftColType;

typedef struct SiftColDef
{
	int16		id;				/* position in the leaf list, 0..ncols-1 */
	int16		parent;			/* id of the GROUP leaf this is a child of, -1 for a top level leaf */
	uint8		kind;			/* SiftColKind */
	uint8		store;			/* SiftColStore */
	uint16		flags;			/* SIFT_COLD_* */
	int16		attno;			/* 1-based attribute of the index the leaf comes from */
	uint8		type;			/* SiftColType: the logical type of the values the leaf yields to the host */
	const char *path;			/* "" for a plain attribute, else the shredder's path text (e.g. items[].category) */
	uint8		scale;			/* numeric(p, s) of the INT class: digits after the decimal point; the integer value is the number times 10^scale. 0 otherwise */
	/*
	 * Wide leaves: a value of more than 64 bits is `lanes` consecutive leaves of one attribute, each an ordinary leaf
	 * with its own chunk and zone. The first (the head, lane 0) is the leaf a planner addresses: lanes is 2 or 3 and the next lanes - 1 leaves
	 * have lane = 1, 2. A wide integer is lane 0 = the high word (signed) and lane 1 = the low word with the sign bit flipped, so comparing
	 * (lane 0, lane 1) in turn is the order of the value; any lane after those two is payload that equality and order ignore. Every lane has the
	 * NULL and overflow bits of the value. 0 and 0 for a leaf of one lane.
	 */
	uint8		lanes;
	uint8		lane;
	const char *name;			/* the name of the attribute of the index, for the messages of the limits; NULL when the host did not give it (a schema read from a segment) */
} SiftColDef;

/* a leaf with a declared shredder path ("" denotes a plain attribute) */
static inline bool
sift_col_def_has_path(const SiftColDef *d)
{
	return d->path[0] != '\0';
}

/* a leaf the shredder fills from a jsonb value (a path is declared): its NULL slots are JSON nulls or missing keys, and an astext leaf holds numbers and booleans as text */
static inline bool
sift_col_def_has_kinds(const SiftColDef *d)
{
	return d->store != SIFT_COLS_VAR && sift_col_def_has_path(d) && d->lane == 0 && !(d->flags & SIFT_COLD_DERIVED);	/* a lane after the head of a wide leaf has a path of its own (name#k) */
}

static inline bool
sift_col_def_is_wide(const SiftColDef *d)
{
	return d->lanes > 1;
}

/* the leaf "<column>#present" of a jsonb document (true, NULL where the document is SQL NULL): a flag of the column, no dimension or measure of the pre-aggregates */
static inline bool
sift_col_def_is_present(const SiftColDef *d)
{
	size_t		n = strlen(d->path);

	return n > 8 && strcmp(d->path + n - 8, "#present") == 0;
}

/*
 * The head of a range or a network: the image of the datum (a STR leaf) followed by the INT lanes its containment operators test (col/shape.c):
 * a range has the start and the end of the set it holds, a network the node of its block (first address, mask and family) and the offset of an IPv4 address inside it (3 leaves each). Reads of the value use the head alone.
 */
#define SIFT_COL_SHAPE_RANGE	1
#define SIFT_COL_SHAPE_INET		2

static inline int
sift_col_def_shape(const SiftColDef *d)
{
	if (d->lane != 0 || d->type != SIFT_COLT_VARLENA || !(d->flags & SIFT_COLD_SHAPE))
		return 0;
	return d->flags & SIFT_COLD_NET ? SIFT_COL_SHAPE_INET : d->lanes == 3 ? SIFT_COL_SHAPE_RANGE : 0;
}

/* the first lane of the head def[i - 1] of a range or a network: the start of the set, an integer key the units can be cut by */
static inline bool
sift_col_def_shape_start(const SiftColDef *defs, int i)
{
	return defs[i].lane == 1 && sift_col_def_shape(&defs[i - 1]) != 0;
}

/*
 * The head of an array that keeps its lengths: the image, then the INT lanes cardinality(x) (lane 1) and
 * array_length(x, 1) (lane 2), each NULL where PostgreSQL's function is. A range or inet has the lanes of sift_col_def_shape, flagged SIFT_COLD_SHAPE.
 */
#define SIFT_COL_ARRLEN_LANES	3

static inline bool
sift_col_def_arrlen_head(const SiftColDef *d)
{
	return d->type == SIFT_COLT_VARLENA && d->lanes == SIFT_COL_ARRLEN_LANES && !(d->flags & SIFT_COLD_SHAPE);
}

/* the leaf of an array that keeps its whole image: alone (1-lane VARLENA), or the head of the lanes of its lengths */
static inline bool
sift_col_def_array_image(const SiftColDef *d)
{
	return d->type == SIFT_COLT_VARLENA && d->lane == 0 && !(d->flags & (SIFT_COLD_SHAPE | SIFT_COLD_NOIMAGE | SIFT_COLD_LOSSY));
}

/* how many of a head's leaves hold its value: the lanes of an array's lengths are read apart */
static inline int
sift_col_def_value_lanes(const SiftColDef *d)
{
	return sift_col_def_arrlen_head(d) || sift_col_def_shape(d) || d->lanes < 2 ? 1 : d->lanes;
}

/* the attribute of nleaves leaves from head d keeps its whole value in the leaves of sift_col_def_value_lanes, so a scan can read it as a PostgreSQL datum (sift_col_values_datum) */
static inline bool
sift_col_def_datum_ok(const SiftColDef *d, int nleaves)
{
	if (d->lane != 0 || d->kind != SIFT_COLK_SCALAR || (d->flags & (SIFT_COLD_DERIVED | SIFT_COLD_NOIMAGE)) || d->path[0] != '\0' || nleaves < sift_col_def_value_lanes(d))
		return false;
	switch (d->type)
	{
		case SIFT_COLT_MONEY:
		case SIFT_COLT_TIME:
		case SIFT_COLT_ENUM:
		case SIFT_COLT_NUMERIC:
		case SIFT_COLT_INTERVAL:
			return true;
		case SIFT_COLT_TEXT:
		case SIFT_COLT_UUID:
		case SIFT_COLT_BYTEA:
		case SIFT_COLT_VARLENA:
		case SIFT_COLT_MACADDR:
		case SIFT_COLT_MACADDR8:
		case SIFT_COLT_TIMETZ:
		case SIFT_COLT_OTHER:
			return d->store == SIFT_COLS_STR;
		default:
			return false;
	}
}

/* The JSON type of an overflowing value; the numbers are on disk */
#define SIFT_COLTAG_UNKNOWN		0
#define SIFT_COLTAG_STRING		1
#define SIFT_COLTAG_NUMBER		2
#define SIFT_COLTAG_OBJECT		4
#define SIFT_COLTAG_NONE		6		/* the leaf's path leads to no value: an array sits where the path declares an object (jsonb_typeof of the path is NULL) */
#define SIFT_COLTAG_JNULL		7		/* JSON null: a NULL slot that is not a missing key (never an overflow value); its jsonb_typeof is 'null' */
#define SIFT_COLTAG_OVF_MAX		SIFT_COLTAG_NONE	/* the last tag an overflow value has */
#define SIFT_COLTAG_MAX			7
#define SIFT_COLTAG_WIDE_BLOB	0xFE	/* a sift_table cell whose value is wide: the cell is its datum, not the bare bytes the other cells of a headerless table hold */
#define SIFT_COLTAG_ROOTKEY		9		/* format major 2: the document is an array or a string that holds the key of the leaf (jsonb_exists is true), the leaf has no value */

/* A value of a leaf in a row, or a constant of a predicate. INT: v.i. F4/F8: v.f (float4 promoted exactly). STR: v.s with len bytes (not terminated). */
typedef struct SiftColValue
{
	union
	{
		int64		i;
		double		f;
		const char *s;
	}			v;
	uint32		len;
	int64		lo;				/* a constant of a wide integer head (lanes == 2, INT): v.i is the key of lane 0, lo the key of lane 1 (sift_col_wide_hi / _lo) */
	bool		isnull;
	bool		overflow;		/* the value exists but the leaf cannot hold it (the shredder's OVERFLOW): stored as NULL and flagged; isnull is also set */
	const char *xp;				/* overflow: the value, as the shredder or the column kept it (a jsonb datum for a path, the datum of a column), NULL when none was kept */
	uint32		xplen;
	uint8		tag;			/* overflow: the JSON type of the value, SIFT_COLTAG_*, 0 when the writer does not know it. Otherwise 0, or what the leaf's
								 * own type does not say: SIFT_COLTAG_JNULL for a JSON null, the type of an astext leaf's number or boolean */
} SiftColValue;

/*
 * One row to index, as ambuild, aminsert and the shredder produce it. val[id] is the value of a top level scalar leaf; for a GROUP leaf
 * val[id].v.i is the element count (isnull: the array is absent). elem[id] of a child leaf points to val[parent].v.i values, NULL for
 * the other leaves. All memory belongs to the caller (a per-row context).
 */
typedef struct SiftColRow
{
	ItemPointerData tid;
	int			ncols;
	SiftColValue *val;
	SiftColValue **elem;
} SiftColRow;

/*
 * Order-preserving key of a float and back. The sign of zero is kept: -0 is the key just below +0 (-1 and 0), so every non-NaN value
 * comes back with the bits it went in with; PostgreSQL compares -0 and +0 equal, which the tests built by sift_ctest_make account
 * for (a constant of zero spans both keys). Every NaN is one NaN above +Inf.
 */
static inline int64
sift_col_f8_key(double f)
{
	uint64		b;

	if (f != f)
		b = UINT64CONST(0x7FF8000000000000);
	else
		memcpy(&b, &f, sizeof(b));
	return (int64) (b ^ ((uint64) ((int64) b >> 63) >> 1)) ;
}

/*
 * Order-preserving key of the first 8 bytes of a string: big endian, zero padded, sign bit flipped. s < t (bytewise) implies
 * prefix(s) <= prefix(t); strings of equal keys differ only after byte 8 or by trailing zero bytes. Zones and filters of inline strings use it.
 */
static inline int64
sift_col_str_prefix(const char *s, uint32 len)
{
	uint64		b = 0;

	for (uint32 i = 0; i < 8; i++)
		b = b << 8 | (i < len ? (uint8) s[i] : 0);
	return (int64) (b ^ UINT64CONST(0x8000000000000000));
}

static inline double
sift_col_f8_from_key(int64 key)
{
	uint64		b = (uint64) key ^ ((uint64) (key >> 63) >> 1);
	double		f;

	memcpy(&f, &b, sizeof(f));
	return f;
}
/* ---------------------------------------------------------------------------
 * 2. Metadata (planner)
 * ------------------------------------------------------------------------- */

/* Bit i of a mask of leaves for leaf i, bit 31 for every leaf from 31 on (the overflow leaves of a write buffer, SiftColIndexStats.wbuf_ovf) */

typedef struct SiftColIndexStats
{
	uint64		nrows;			/* rows of the immutable segments + write buffer records (dead ones included) */
	uint32		nsegments;		/* immutable */
	uint32		nwbuf;		/* write buffers */
	uint32		wbuf_ovf;		/* the leaves a write buffer holds an overflow value of (SIFT_COL_OVF_BIT) */
	uint32		wbuf_jnull;		/* ... and a JSON null of */
	uint64		wbuf_ovf_rows;	/* rows in buffers flagged for overflow */
	uint64		bytes;			/* of the immutable segments */
	uint32		nunits;			/* (segment, sb) units */
	double		keyed_frac;		/* share of the rows in segments whose units a declared key cuts: each such unit spans the whole heap */
	double		allvisible_frac;	/* share of the heap's pages the visibility map says all-visible (0..1) */
	double		clean_frac;		/* share of the heap's superblocks whose pages are all all-visible: the units whose pre-aggregates may answer (a keyed unit spans the heap: the heap as one) */
	BlockNumber heap_pages;
} SiftColIndexStats;

/*
 * What the immutable segments know about a leaf without reading a chunk: the unit zones (counts, min and max, the integer sum) and the
 * size of the segment dictionary. All counts include rows that were deleted since the build.
 */
typedef struct SiftColLeafStats
{
	double		nvals;			/* values the leaf holds: rows, or elements for a child */
	double		nnull;
	double		sum;			/* total of a GROUP leaf's counts (its elements), when has_sum */
	int64		min;			/* INT leaves, when has_range: the smallest and largest value of any unit */
	int64		max;
	double		span;			/* INT leaves: the widths (max - min + 1) of the zones of the units that hold a value, together */
	double		nzone;			/* ... and the number of those units */
	double		nunits;			/* the units of the leaf */
	double		novf;			/* ... and the number flagged with an overflow value */
	double		ovf_slots;		/* the overflow slots of a sample of those units (sift_cseg_leaf_stats) ... */
	double		ovf_vals;		/* ... and the slots of the leaf in them, so ovf_slots / ovf_vals is the share of a flagged unit that a scan reads again from the heap */
	double		set_sampled;	/* the units looked at for a small-set summary of the leaf (an even sample of each segment that has any) */
	double		set_units;		/* ... the ones that have it, */
	double		set_keys;		/* ... and the distinct keys they hold together */
	double		point_units;	/* the units of the segments that list the leaf's rows by value ... */
	double		point_keys;		/* ... the distinct keys of those lists ... */
	double		point_rows;		/* ... and the rows they list */
	double		point_tid_units;	/* ... of which the units of the segments whose lists hold heap addresses */
	double		head_units;		/* the units of the segments whose sorted runs hold heads (column format minor 18) */
	double		gord_rows;		/* the entries of the global order of the leaf (col/f1/gorder/gorder.h), over the segments that keep one ... */
	double		gord_bytes;		/* ... and their bytes */
	double		gord_chunks;	/* ... the chunks of their blocks ... */
	double		gord_compact_blocks;	/* ... the blocks with a compact chunk (order_layout; the chunks themselves are counted by sift_col_gorder_chunks, which reads the directories) ... */
	double		gord_perm;		/* the blocks of a text leaf that name their strings by dictionary codes (column format minor 42) */
	double		gord_ends_bytes;	/* ... and their bytes (gord_bytes is those of the complete blocks) */
	double		gord_ends_rows;	/* the values of the segments whose block holds the ends of the order only (column format minor 40): gord_rows leaves them out, as a range is not counted from them */
	double		gord_free_rows;	/* the rows of the segments that keep no order block of the leaf: a scan of the global order sorts them in memory (col/f1/scan/gorder.c) */
	double		gord_grp_rows;	/* ... of which the entries of the blocks grouped by a column (order_array_group), the leaf of which is gord_gcol */
	int			gord_gcol;
	uint32		gord_coll;		/* the collation of the text blocks of the leaf (UINT32_MAX when they differ), 0: none is text */
	uint32		dict_n;			/* STR: the largest segment dictionary (distinct values of a segment that has no inline unit) */
	bool		has_range;		/* no unit's zone is missing a bound (an overflowed or empty one) */
	bool		has_sum;
	bool		has_ovf;		/* some unit's zone is flagged with an overflow value (a dead row's too, until the segment is rewritten) */
	bool		inl;			/* some unit stores its strings inline: no dictionary describes them */
	bool		has_jnull;		/* some unit's zone is flagged SIFT_COLZ_JNULL: a NULL slot of the leaf is a JSON null (a segment written before the flag does not say) */
	double		rootless;		/* the share of the rows of the index that lie in a segment or a write buffer without SIFT_SEG_ROOTS (a leaf of a jsonb path): a document that is a string cannot be told from a missing key in it */
	bool		nokinds;		/* some segment of column format below SIFT_COL_FORMAT_KINDS holds NULL slots (or astext values) of the leaf: a JSON null and a missing key, or the type of a value, cannot be told in it */
} SiftColLeafStats;

typedef struct SiftColZones
{
	int			ncols;
	uint32		n;				/* units sampled */
	uint64		units;			/* units of the immutable segments the sample is taken from */
	uint64		seen;			/* candidates offered so far: the units of the segments, or the sampled ones of a segment with more than SIFT_COL_ZONE_SAMPLE */
	uint64		stride;			/* one candidate in stride is sampled */
	int64	  **lo;				/* [ncols][SIFT_COL_ZONE_SAMPLE] */
	int64	  **hi;
} SiftColZones;

typedef struct SiftColIndexMeta
{
	Oid			indexoid;
	Oid			heapoid;
	bool		valid;			/* indisvalid && indisready && indislive */
	bool		partial;		/* indpred != NIL: the plan must prove the query implies it (the index only holds those rows) */
	int			natts;			/* index attributes */
	int			ncols;			/* leaves */
	SiftColDef *cols;			/* [ncols] */
	SiftColIndexStats stats;
} SiftColIndexMeta;

/*
 * What a value derived from another table is as of (a connected index, col/f1/conn/conn.h): stored with the derived structure (a segment, a map), 16 bytes. Taken
 * BEFORE the parent's entries are read, with the snapshot it was taken for.
 */
#define SIFT_CONN_MAX_CONNECTIONS	8		/* connections of one index */
#define SIFT_SCOPE_MAX				4		/* scopes of one index (col/scope/ffi.h) */
#define SIFT_SCOPE_JOURNALS			3		/* journals a scope depends on: the pairs relation, and for two paths the joined relation and the via relation */

typedef struct SiftConnStamp
{
	uint64		lineage;		/* the id of the parent's journal: another after a rebuild of the parent index */
	uint32		xmin;			/* X, the horizon (xmin of the snapshot the value was derived under; a TransactionId) */
	uint32		reserved;		/* SIFT_CONN_STAMP_CLEAN and the insert horizon of the parent (SIFT_CONN_STAMP_HORIZON); 0 in a stamp that has neither */
} SiftConnStamp;
#define SIFT_CONN_STAMP_CLEAN	2	/* every row of the segment has a NULL key or a parent row under the stamp: a parent row inserted since cannot change a flag */
/*
 * Bit 0 says the stamp holds the insert horizon of the parent index when it was taken (its count of the rows that came in, SiftMetaPageData.inserted plus the records of its write
 * buffers) in the 30 bits above bit 1. A stamp written before it has bit 0 clear and says nothing of the rows that came since. Libraries that do not know the bits read only
 * SIFT_CONN_STAMP_CLEAN.
 */
#define SIFT_CONN_STAMP_HORIZON		1
#define SIFT_CONN_STAMP_HORIZON_SHIFT	2
#define SIFT_CONN_STAMP_HORIZON_MASK	((1U << 30) - 1)

static inline void
sift_conn_stamp_set_horizon(SiftConnStamp *st, uint32 horizon)
{
	st->reserved = (st->reserved & SIFT_CONN_STAMP_CLEAN) | SIFT_CONN_STAMP_HORIZON | ((horizon & SIFT_CONN_STAMP_HORIZON_MASK) << SIFT_CONN_STAMP_HORIZON_SHIFT);
}

/* The rows that came into the parent index between the stamp and a horizon read later; false when the stamp holds none */
static inline bool
sift_conn_stamp_inserted_since(const SiftConnStamp *st, uint32 horizon_now, uint64 *since)
{
	if (!(st->reserved & SIFT_CONN_STAMP_HORIZON))
		return false;
	*since = (horizon_now - (st->reserved >> SIFT_CONN_STAMP_HORIZON_SHIFT)) & SIFT_CONN_STAMP_HORIZON_MASK;
	return true;
}
/* Bit vector of n bits (a selection of rows, or of elements); nwords = SIFT_COL_NWORDS(n); bits past n are zero; count is the popcount */
typedef struct SiftColSel
{
	uint32		n;
	uint32		nwords;
	uint32		count;
	uint64	   *bits;
} SiftColSel;

typedef enum SiftColOp
{
	SIFT_COLOP_EQ = 1,			/* vals[0] */
	SIFT_COLOP_NE,				/* vals[0]: rows with a value different from it (NULL rows are not selected, as in SQL) */
	SIFT_COLOP_LT,
	SIFT_COLOP_LE,
	SIFT_COLOP_GT,
	SIFT_COLOP_GE,
	SIFT_COLOP_IN,				/* nvals constants (no NULL among them) */
	SIFT_COLOP_NOTIN,			/* nvals constants: rows whose value is none of them (NULL rows are not selected) */
	SIFT_COLOP_ISNULL,
	SIFT_COLOP_NOTNULL,
	SIFT_COLOP_PREFIX,			/* STR only: vals[0] is a prefix of the value (LIKE 'abc%' in the C collation) */
	SIFT_COLOP_CONTAINS,		/* STR only: vals[0] (not empty) is a substring of the value, bytewise (LIKE '%abc%') */
	SIFT_COLOP_NOTCONTAINS,		/* STR only: a non-NULL value that does not hold vals[0] (NOT LIKE '%abc%') */
	SIFT_COLOP_SUFFIX,			/* STR only: vals[0] is a suffix of the value, bytewise (LIKE '%abc') */
	SIFT_COLOP_ICONTAINS,		/* STR only: lower(value) holds vals[0], ASCII in lower case (ILIKE '%abc%'); with nvals 3, vals[1] and vals[2] are lower() of U+0130 and of U+212A, the two characters whose lower case is ASCII */
	SIFT_COLOP_SHAPE,			/* the head of a range or a network: vals[0].v.s is the SiftColWTest of a containment operator (col/shape.c), made by the access method scan */
	SIFT_COLOP_KEY_EXISTS,		/* format major 2: the leaf of a top-level key of a jsonb document; the rows where jsonb_exists(document, key) holds (col -1: no leaf keeps the key, the heap decides every row) */
	SIFT_COLOP_JSON_TYPE,		/* format major 2: the leaf of a top-level key of a jsonb document; vals[0].v.i is a set of JSON types (bit t for SIFT_COLTAG_t): the rows where jsonb_typeof(document -> key) is one of them */
	SIFT_COLOP_IPREFIX,			/* format major 2, STR: lower(value) starts with vals[0], ASCII in lower case (lower(col) LIKE 'abc%'); vals[1].v.i is 1 when the pattern has an i or a k (col/f2/pred/ffi.h) */
	SIFT_COLOP_IEQ,				/* format major 2, STR: lower(value) = vals[0], the same pattern (lower(col) = 'abc') */
	SIFT_COLOP_IIN,				/* format major 2, STR: lower(value) is one of vals[0..nvals-1], ASCII in lower case (lower(col) IN ('a', 'b')); non-ASCII falls back cleanly */
	SIFT_COLOP_ARR_OVERLAP,		/* format major 2, VARLENA image of int4[], int8[] or text[]: && the array of vals[0].v.s, a SiftArrQuery (col/f2/pred/ffi.h) */
	SIFT_COLOP_ARR_CONTAINS		/* format major 2, VARLENA image of an array: @> the same */
} SiftColOp;

/*
 * A predicate on one leaf; the constants are SiftColValues of the leaf's store (INT: v.i, F4/F8: v.f, STR: v.s/len). Several
 * predicates in an array are ANDed. For an F4 leaf a double constant is compared as float8 against the promoted value, as PostgreSQL does.
 * Range operators on STR compare bytes, which is the order of the C collation only: collid is the collation of the comparison, and a leaf of format major 2 leaves the test to the heap
 * where the bytes do not decide it (a nondeterministic collation, a range under any but the C one).
 */
typedef struct SiftColPred
{
	int			col;			/* leaf id */
	SiftColOp	op;
	int			nvals;
	const SiftColValue *vals;
	uint32		collid;			/* STR: the collation the constants are compared by; 0: the bytes */
	bool		exc_pass;		/* a row the leaf holds as an exception passes: a qual of the batches decides it, the predicate only prunes (COL_STRAT_JSONB_LENGTH) */
} SiftColPred;

/* A STR leaf's dictionary for the unit's segment: code -> bytes. Valid for the life of the unit's segment in the source. */
typedef struct SiftColDict
{
	uint32		n;
	const uint32 *off;			/* n + 1 byte offsets */
	const char *bytes;
	uint64		id;				/* identifies (segment, leaf): equal ids mean the same codes */
	/* the codes in byte order of their strings: stored (minor 14) or sorted already, else NULL; `rows`: the rows a scan is about to compare with the strings, which
	 * the dictionary adds to those of the scans before it and sorts itself once they reach a few times its entries, as a dictionary tested often builds its
	 * hash (cdict_find); octx is its argument */
	const uint32 *(*order) (const void *octx, uint64 rows);
	const void *octx;
	/* A dictionary of many strings that the segment stores in blocks and the backend has not loaded (sift_col_read_lane): off and bytes are NULL, get gives the string of a code (into buf of
	 * SIFT_COL_DICT_MAX_ENTRY bytes, valid until the next call) by decompressing its block, and sift_col_dict_full(gctx, &d) sets the arrays of the whole dictionary in d (its id stays), loaded now */
	const char *(*get) (const void *gctx, uint32 code, uint32 *len, char *buf);
	const void *gctx;
} SiftColDict;
extern void sift_col_dict_full(const void *gctx, SiftColDict *self);

#define SIFT_COL_DICT_LEN(d, c)		((d)->off[(c) + 1] - (d)->off[(c)])
#define SIFT_COL_DICT_STR(d, c)		((d)->bytes + (d)->off[c])

/* Decoded values of a leaf for selected rows (or elements), in selection order */
typedef struct SiftColVec
{
	SiftColStore store;
	uint32		n;
	const int64 *i;				/* INT */
	const double *f;			/* F4, F8 (the float4 promoted) */
	const uint32 *codes;		/* STR: indexes into dict */
	const SiftColDict *dict;	/* STR */
	const uint64 *voff;			/* VAR: n + 1 byte offsets into vbytes */
	const char *vbytes;			/* VAR */
	const uint64 *nulls;		/* NULL when the leaf has no NULL among these values; bit set = NULL */
	const uint64 *ovf;			/* NULL when none of these values overflowed; bit set = overflow (also set in nulls): the heap is the truth for them */
	/*
	 * Leaf read through a row selection that is a child of a group: the values are the elements of the selected rows, row k owning
	 * elements offsets[k] .. offsets[k + 1] - 1 (nrows + 1 entries). NULL for other leaves. A GROUP leaf read this way yields the
	 * counts as INT values (its nulls are the absent arrays).
	 */
	const uint32 *offsets;
	uint32		nrows;
} SiftColVec;

#define SIFT_COLO_NOACL		0x0008	/* skip the table privilege check only (the RLS check stays): the executor of the query checked the privileges of the role, or of the view owner, on the columns it reads */

/* EXPLAIN and cost feedback of a source */
typedef struct SiftColCounters
{
	int64		segments;		/* immutable segments in the directory snapshot */
	int64		wbuf_rows;	/* rows read from write buffers */
	int64		dirty_rows;	/* rows of the units with a dead row that were read as units (sift_col_vacuum_tick prices the rewrite by them) */
	int64		units;			/* candidate units visited */
	int64		units_pruned;	/* skipped by their zone maps or small-set summaries */
	int64		units_set;		/* of those, the ones only a small-set summary could skip */
	int64		rows_scanned;	/* rows of the units visited */
	int64		point_units;	/* units narrowed to the rows a point directory lists (SIFT_COLO_POINT_ROWS) */
	int64		point_rows;		/* and the rows they were narrowed to */
	int64		run_windows;	/* units whose range on a leaf with a sorted run was answered by the run (sift_col_filter) */
	int64		rows_vetted;	/* rows checked for visibility (page not all-visible) */
	int64		rows_log;		/* ... of those, the rows the tombstone log decided and no heap page was read for */
	int64		heap_pages;
	int64		bytes_decoded;
	int64		tests_made;		/* predicates turned into a test of the stored codes (a LUT over a segment's dictionary for a text or an image leaf) */
	SiftSimdLevel simd;			/* the level the kernels ran at (sift_cpu.active) */
} SiftColCounters;

typedef struct SiftColSource SiftColSource;

/*
 * One unit = the rows of one segment inside one superblock. The fields before priv are read-only for the caller.
 */
typedef struct SiftColUnit
{
	SiftColSource *src;
	uint32		sb;
	uint32		nrows;
	bool		in_wbuf;		/* rows of a write buffer (chunks encoded in memory) */
	uint32		nsu;			/* a group of units (sift_col_super): the units it stands for, whose merged pre-aggregates are all it has; 0 for a unit */
	int			except;			/* sift_col_unit_except: the leaf whose NULL rows the histograms and rollups of the unit answer for; -1: the unit's own rows */
	void	   *priv;
} SiftColUnit;

extern void sift_col_unit_split(SiftColSource *src, const SiftColUnit *unit);

/*
 * The keys of the key_cut that a conjunction of predicates confines a scan to, when it confines it: the leading cut leaves each equal to a value (or NULL) and the next one in a range or
 * a set, in the order of the bound (core/range.h). false: the predicates confine no key of the cut.
 */
extern bool sift_col_key_range(Relation index, const SiftColPred *preds, int npreds, SiftKeyRange *out);
/* ... of any conjunction: leaf_keys gives the least and the greatest key of the leaf the conjunction admits (or that it admits NULL), false when it says nothing of the leaf */
typedef bool (*SiftColLeafKeys) (int leaf, const void *arg, int64 *lo, int64 *hi, bool *null);
extern bool sift_col_key_range_by(Relation index, SiftColLeafKeys leaf_keys, const void *arg, SiftKeyRange *out);

/* Makes a source that has begun no scan of its units ready for another read of the global order in the statement (the counters at zero, what the global order made forgotten, the exactness
 * of its units kept); false when it has, or its segments left the directory: open again */
extern bool sift_col_rescan(SiftColSource *src);

/*
 * The one hook between the engine and the table it indexes: which rows of a unit are visible. The index glue installs the
 * heap/visibility-map implementation (sift_vis) at open; the table AM (col-tam) installs its own. sb_mask: the pages of the superblock whose
 * rows are all visible to the snapshot (256 bits, zero = check everything). filter_page: keeps in offmask (bit off-1 per heap offset) only the
 * offsets of block blk visible to the snapshot and returns how many are left.
 */
typedef struct SiftColVisibility
{
	void		(*sb_mask) (void *arg, uint32 sb, uint64 *pagemask);
	int			(*filter_page) (void *arg, BlockNumber blk, uint64 *offmask);
	void		(*counters) (void *arg, int64 *rows_vetted_heap_pages);	/* heap pages read since the last call, may be NULL */
	void	   *arg;
	void		(*stream) (void *arg, BlockNumber (*next) (void *nextarg), void *nextarg, bool whole);	/* reads the pages next gives through filter_page's reads, ahead and combined; next NULL ends it; may be NULL */
} SiftColVisibility;

extern const SiftColDef *sift_col_def(const SiftColSource *src, int col);

/* Is the number of each stored unit the heap superblock of its rows? Not once a segment cuts its units by key or TID range */

/*
 * Starts (or restarts) the iteration over the units of superblocks [sb_lo, sb_hi) (sb_hi exclusive, PG_UINT32_MAX = to the end). Units whose
 * zone maps exclude the predicates (all ANDed) are skipped and counted. preds are copied; may be NULL.
 */
extern void sift_col_begin(SiftColSource *src, const SiftColPred *preds, int npreds, uint32 sb_lo, uint32 sb_hi);

/*
 * A zone test of the scan beyond the conjunction of predicates: a unit is kept when every pred may select a row of it and every kid keeps
 * it (any: some kid keeps it, each tested on its own: an OR). It tests the zones only; the caller filters the rows.
 */
struct SiftSipFilter;
struct SiftSipStats;

typedef struct SiftColPrune
{
	const SiftColPred *preds;
	int			npreds;
	bool		any;
	int			nkids;
	const struct SiftColPrune *kids;
	int			range_head;		/* 1 + leaf of a table range, or 0 for ordinary leaf predicates */
	Oid			range_type;
	const struct SiftSipFilter *sip;	/* runtime join filter for Layer A granule pruning; NULL: none */
	const int64 *set;			/* the sorted distinct keys of a join (agg/star/star.h SSP_EXACT): a granule whose zone of key_col holds none is not read; NULL: none */
	uint32		nset;
	int			key_col;		/* leaf id tested against sip or set */
	struct SiftSipStats *sip_stats;	/* optional granule probe/prune counters */
	bool		has_safe_guard;	/* true: only prune granules whose safe_col zone lies in [safe_lo, safe_hi] */
	bool		safe_allow_inf;	/* true: single-value +/-infinity zone is also safe */
	Oid			safe_type;		/* DATEOID, TIMESTAMPOID, or TIMESTAMPTZOID */
	int			safe_col;		/* leaf id checked for domain safety */
	int64		safe_lo;
	int64		safe_hi;
} SiftColPrune;

/*
 * Before sift_col_begin: the scan feeds a Top-N that keeps the best rows by the integer leaf col and holds bound up to date (it must outlive the scan). The units are walked from the
 * end of the segments whose zones hold the best values first, and a stored unit whose zone of col holds no row that beats the bound is not read.
 */

extern uint32 sift_col_sel_count(SiftColSel *sel);							/* recounts */
extern uint32 sift_col_sel_idx(const SiftColSel *sel, uint32 *idx);		/* positions of the set bits (room for sel->count + SIFT_COL_IDXPAD) */

typedef enum SiftColWVerdict
{
	SIFT_COLW_NONE,
	SIFT_COLW_ALL,				/* every row, NULL ones too (x <> ALL of an empty list) */
	SIFT_COLW_NONNULL,
	SIFT_COLW_NONNULL_NONAN,
	SIFT_COLW_NAN,
	SIFT_COLW_PRED,
	SIFT_COLW_SHAPE				/* a containment operator on a range or a network: `shape` (col/shape.c) */
} SiftColWVerdict;

/*
 * The operators on the head of a range or a network (col/shape.c) as ops of sift_colw_test, with the head on the left and the operand (a range, an
 * element of its subtype, a network) on the right.
 */
#define SIFT_COLW_SHAPE_FIRST	16
#define SIFT_COLW_R_CONTAINS	16		/* @> a range */
#define SIFT_COLW_R_CONTAINED	17		/* <@ a range */
#define SIFT_COLW_R_OVERLAPS	18
#define SIFT_COLW_R_BEFORE		19		/* << */
#define SIFT_COLW_R_AFTER		20		/* >> */
#define SIFT_COLW_R_OVERLEFT	21		/* &< */
#define SIFT_COLW_R_OVERRIGHT	22		/* &> */
#define SIFT_COLW_R_ADJACENT	23		/* -|- */
#define SIFT_COLW_R_ELEM		24		/* @> an element */
#define SIFT_COLW_N_SUB			25		/* << a network */
#define SIFT_COLW_N_SUBEQ		26		/* <<= */
#define SIFT_COLW_N_SUP			27		/* >> */
#define SIFT_COLW_N_SUPEQ		28		/* >>= */
#define SIFT_COLW_N_OVERLAP		29		/* && */
#define SIFT_COLW_R_EQ			30		/* = a range (only the access method scan asks for it) */
#define SIFT_COLW_N_EQ			31		/* = a network: the node and the host bits of an IPv4 value, the rows of the node of an IPv6 one are decided by PostgreSQL's operator */
#define SIFT_COLW_R_EMPTY		32
#define SIFT_COLW_R_NONEMPTY	33
#define SIFT_COLW_R_LOWER_INF	34
#define SIFT_COLW_R_LOWER_FIN	35		/* NOT lower_inf: an empty range has no infinite bound */
#define SIFT_COLW_R_UPPER_INF	36
#define SIFT_COLW_R_UPPER_FIN	37
#define SIFT_COLW_R_LOWER_INC	38
#define SIFT_COLW_R_LOWER_EXC	39		/* NOT lower_inc: true of an empty range and of an infinite bound */
#define SIFT_COLW_R_UPPER_INC	40
#define SIFT_COLW_R_UPPER_EXC	41

typedef struct SiftColShape SiftColShape;

typedef struct SiftColWTest
{
	SiftColWVerdict verdict;
	SiftColPred pred;
	bool		nan_passes;
	SiftColShape *shape;
} SiftColWTest;

/* The alternatives whose union a unit is pruned by for a containment test (each is the predicates, all true, of one way the test holds; 0: the test prunes nothing); the zone of a lane that holds an overflow keeps its unit */
extern int sift_colw_alts(const SiftColWTest *t, const SiftColPred *alt[2], int npred[2]);

extern void sift_col_shape_values(const SiftColDef *def, Datum d, SiftColValue *v);
extern void sift_col_shape_test(const SiftColDef *def, Oid typid, int op, Datum operand, MemoryContext mcxt, SiftColWTest *t);
extern bool sift_col_shape_apply(const SiftColUnit *unit, const SiftColWTest *t, SiftColSel *sel);

/* The overflow bits of the chunk of leaf col, *n slots (the rows of a top level leaf, the elements of the unit for a child leaf); NULL when the leaf holds no overflow value. Valid until the next unit */

/* A TID of the bridge may be one of a row of the unit: a unit of one superblock (not key-cut) holds one only when the bridge has a TID in that superblock */
struct SiftTidBridge;
extern bool sift_col_unit_bridge_may(const SiftColUnit *unit, const struct SiftTidBridge *bridge);

/*
 * Decodes leaf col for the rows of sel (NULL: all rows of the unit; for a child leaf: the elements of those rows, with vec->offsets), or, for
 * a child leaf, with elemsel set (the elements it selects; offsets then count the selected elements per row of rowsel, or are NULL if rowsel
 * is NULL). The vectors live in the source's arena until the next read of the same leaf or sift_col_next.
 */
extern void sift_col_read(const SiftColUnit *unit, int col, const SiftColSel *sel, SiftColVec *vec);

/*
 * The sorted run of leaf col in the unit: false when the unit has none (a unit of a write buffer, a leaf without the option, a unit written
 * before it). Positions [0, *nvals) of the run are the ordinals of the rows with a value, ascending by (key, ordinal), the next *nnull those of the NULL
 * rows ascending, the rest those of the rows whose value overflowed the leaf, ascending. sift_col_run_read gives the entries [pos, pos + cnt), each a row of the unit.
 * *id names the unit among those of the scan (the generation of its segment and its place in it), so that a scan can come back to it.
 */
/* One entry of the head of a sorted run (col/f1/portable.h): the key of a row and its heap address (block << 16 | offset) */
typedef struct SiftCHeadEnt
{
	int64		key;
	uint64		addr;
} SiftCHeadEnt;
/* The head of the run found by sift_col_run_info: its H (0: the run has none), then nlo entries from the low end and nhi from the high end into out (2 H entries) */
/* The order of the keys of leaf col in this unit in row order (sift_cc_order): 1 never decrease, -1 never increase, 2 unknown but a run of rows is cheap to decode, 0 neither. The NULL rows hold a filler that keeps the order */
/* ... and whether that run is the rows in their own order (no entries stored) */

/* The metapage as the scan read it when it opened */
struct SiftMetaPageData;
extern const struct SiftMetaPageData *sift_col_source_meta(const SiftColSource *src);

/* The index-bound declarations (relcache, planner expressions, shredder adapter, options, SQL entry points): col/pg.h, PostgreSQL only */

/* The right hand side of && and @> over an array leaf (SIFT_COLOP_ARR_OVERLAP, SIFT_COLOP_ARR_CONTAINS); the tests over a stored image are col/f2/pred/ffi.h */
typedef enum SiftArrKind
{
	SIFT_ARR_TEXT = 1,
	SIFT_ARR_INT4,
	SIFT_ARR_INT8
} SiftArrKind;

/* The right hand side of an array operator, deduplicated: its elements are borrowed (they stay the caller's while the query is used); a scan owns the scratch of the @> count */
typedef struct SiftArrQuery
{
	SiftArrKind kind;
	uint32		n;				/* distinct elements that are not NULL */
	bool		has_null;		/* the array had a NULL element */
	const uint8 **ptr;			/* TEXT: the bytes of each element */
	uint32	   *len;
	int64	   *ival;			/* INT4, INT8 */
	uint32		nslots;			/* a power of two; 0 when n <= SIFT_ARRQ_LINEAR */
	int32	   *slot;			/* element index + 1, 0 for a free slot */
	uint32	   *seen;			/* the @> count: the generation of the call that saw each element */
	uint32		gen;
} SiftArrQuery;

#endif							/* SIFT_COL_H */
