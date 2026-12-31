#ifndef SIFT_COL_H
#define SIFT_COL_H
extern void (*const sift_vtbl_core_host[])(void);
extern void (*const sift_vtbl_f1_host[])(void);
extern void (*const sift_vtbl_f1_host_pg[])(void);
extern void (*const sift_vtbl_table_host[])(void);
#include "core/sift.h"
#include "col/hll.h"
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
typedef enum SiftColStore
{
	SIFT_COLS_INT = 1,			/* int2, int4, int8, bool, date, timestamp, timestamptz (and a GROUP's counts) */
	SIFT_COLS_F4,
	SIFT_COLS_F8,
	SIFT_COLS_STR,				/* text, varchar, char, name; per-segment dictionary */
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
typedef enum SiftColType
{
	SIFT_COLT_OTHER = 0,
	SIFT_COLT_BOOL,
	SIFT_COLT_INT2,
	SIFT_COLT_INT4,
	SIFT_COLT_INT8,
	SIFT_COLT_FLOAT4,
	SIFT_COLT_FLOAT8,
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
	uint8		lanes;
	uint8		lane;
	const char *name;			/* the name of the attribute of the index, for the messages of the limits; NULL when the host did not give it (a schema read from a segment) */
} SiftColDef;
static inline bool
sift_col_def_has_path(const SiftColDef *d)
{
	return d->path[0] != '\0';
}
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
#define SIFT_COL_ARRLEN_LANES	3
static inline bool
sift_col_def_arrlen_head(const SiftColDef *d)
{
	return d->type == SIFT_COLT_VARLENA && d->lanes == SIFT_COL_ARRLEN_LANES && !(d->flags & SIFT_COLD_SHAPE);
}
static inline bool
sift_col_def_array_image(const SiftColDef *d)
{
	return d->type == SIFT_COLT_VARLENA && d->lane == 0 && !(d->flags & (SIFT_COLD_SHAPE | SIFT_COLD_NOIMAGE | SIFT_COLD_LOSSY));
}
static inline int
sift_col_def_value_lanes(const SiftColDef *d)
{
	return sift_col_def_arrlen_head(d) || sift_col_def_shape(d) || d->lanes < 2 ? 1 : d->lanes;
}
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
typedef struct SiftColRow
{
	ItemPointerData tid;
	int			ncols;
	SiftColValue *val;
	SiftColValue **elem;
} SiftColRow;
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
static inline double
sift_col_f8_from_key(int64 key)
{
	uint64		b = (uint64) key ^ ((uint64) (key >> 63) >> 1);
	double		f;
	memcpy(&f, &b, sizeof(f));
	return f;
}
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
#define SIFT_CONN_STAMP_HORIZON		1
#define SIFT_CONN_STAMP_HORIZON_SHIFT	2
#define SIFT_CONN_STAMP_HORIZON_MASK	((1U << 30) - 1)
static inline void
sift_conn_stamp_set_horizon(SiftConnStamp *st, uint32 horizon)
{
	st->reserved = (st->reserved & SIFT_CONN_STAMP_CLEAN) | SIFT_CONN_STAMP_HORIZON | ((horizon & SIFT_CONN_STAMP_HORIZON_MASK) << SIFT_CONN_STAMP_HORIZON_SHIFT);
}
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
	SIFT_COL_CMP_ARR_CONTAINS		/* format major 2, VARLENA image of an array: @> the same */
} SiftColOp;
typedef struct SiftColPred
{
	int			col;			/* leaf id */
	SiftColOp	op;
	int			nvals;
	const SiftColValue *vals;
	uint32		collid;			/* STR: the collation the constants are compared by; 0: the bytes */
	bool		exc_pass;		/* a row the leaf holds as an exception passes: a qual of the batches decides it, the predicate only prunes (COL_STRAT_JSONB_LENGTH) */
} SiftColPred;
typedef struct SiftColDict
{
	uint32		n;
	const uint32 *off;			/* n + 1 byte offsets */
	const char *bytes;
	uint64		id;				/* identifies (segment, leaf): equal ids mean the same codes */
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
	const uint32 *offsets;
	uint32		nrows;
} SiftColVec;
#define SIFT_COLO_NOACL		0x0008	/* skip the table privilege check only (the RLS check stays): the executor of the query checked the privileges of the role, or of the view owner, on the columns it reads */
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
extern bool sift_col_key_range(Relation index, const SiftColPred *preds, int npreds, SiftKeyRange *out);
typedef bool (*SiftColLeafKeys) (int leaf, const void *arg, int64 *lo, int64 *hi, bool *null);
extern bool sift_col_key_range_by(Relation index, SiftColLeafKeys leaf_keys, const void *arg, SiftKeyRange *out);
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
extern int sift_colw_alts(const SiftColWTest *t, const SiftColPred *alt[2], int npred[2]);
extern void sift_col_shape_values(const SiftColDef *def, Datum d, SiftColValue *v);
extern void sift_col_shape_test(const SiftColDef *def, Oid typid, int op, Datum operand, MemoryContext mcxt, SiftColWTest *t);
extern bool sift_col_shape_apply(const SiftColUnit *unit, const SiftColWTest *t, SiftColSel *sel);
/* A TID of the bridge may be one of a row of the unit: a unit of one superblock (not key-cut) holds one only when the bridge has a TID in that superblock */
struct SiftTidBridge;
extern void sift_col_read(const SiftColUnit *unit, int col, const SiftColSel *sel, SiftColVec *vec);
/* One entry of the head of a sorted run (col/f1/portable.h): the key of a row and its heap address (block << 16 | offset) */
typedef struct SiftCHeadEnt
{
	int64		key;
	uint64		addr;
} SiftCHeadEnt;
struct SiftMetaPageData;
extern const struct SiftMetaPageData *sift_col_source_meta(const SiftColSource *src);
typedef enum SiftArrKind
{
	SIFT_ARR_TEXT = 1,
	SIFT_ARR_INT4,
	SIFT_ARR_INT8
} SiftArrKind;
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
#include "core/host.h"
#define SIFT_FSST_MAX_SYMBOLS	255
#define SIFT_FSST_ESCAPE		255
#define SIFT_FSST_SYMBOL_BYTES	8
#define SIFT_FSST_SLACK			8		/* what a decode may write past the last byte it returns */
#define SIFT_FSST_BUCKETS		512		/* the hash of the 2-byte prefixes of the symbols of 2 bytes or more */
typedef struct SiftFsstBucket
{
	uint16		prefix;
	uint8		at;						/* its symbols are order[at .. at + n), the longest first; n = 0: a free bucket */
	uint8		n;
} SiftFsstBucket;
typedef struct SiftFsst
{
	uint32		nsym;
	uint8		len[256];				/* of each symbol; the escape copies one byte */
	uint8		sym[256][SIFT_FSST_SYMBOL_BYTES];	/* zero padded; the escape's is all zero */
	uint64		mask[256];				/* the bytes of sym[c] in a word: what the encoder compares */
	uint8		single[256];			/* the code of the symbol of the one byte b, else the escape */
	uint8		maxlen[256];			/* the longest symbol that starts with byte b, 1 when none */
	SiftFsstBucket bucket[SIFT_FSST_BUCKETS];
	uint8		order[SIFT_FSST_MAX_SYMBOLS];
} SiftFsst;
extern void sift_fsst_train(SiftFsst *t, const char *const *p, const uint32 *len, uint32 n, uint32 *permille);
extern uint32 sift_fsst_encode(const SiftFsst *t, const char *s, uint32 len, uint8 *out);
#define sift_fsst_encode_safe_prefix ((uint32 (*)(const SiftFsst *t, const char *prefix, uint32 plen, uint8 *out, uint32 *raw_len)) sift_vtbl_core_host[46])
extern uint32 sift_fsst_encode_table(const SiftFsst *t, uint8 *out, uint32 cap);
static inline void
sift_fsst_put_table(StringInfo s, const SiftFsst *t)
{
	uint8		buf[4 + SIFT_FSST_MAX_SYMBOLS + SIFT_FSST_MAX_SYMBOLS * SIFT_FSST_SYMBOL_BYTES + 8];
	uint32		n = sift_fsst_encode_table(t, buf, (uint32) sizeof(buf));
	sift_sb_append(s, buf, (int) n);
}
extern uint32 sift_fsst_read_table(SiftFsst *t, const uint8 *p, uint32 avail);
#define sift_fsst_decode_strs ((bool (*)(const SiftFsst *t, const uint8 *enc, const uint32 *off, uint32 n, uint8 *out, uint64 cap, uint32 *outoff)) sift_vtbl_core_host[45])
#define sift_fsst_decode ((uint32 (*)(const SiftFsst *t, const uint8 *in, uint32 inlen, uint8 *out)) sift_vtbl_core_host[44])
#define SIFT_KLL_K_MAX			1024
#define SIFT_KLL_MIN_LEVEL_CAP	8
#define SIFT_KLL_MAX_LEVELS		48
#define SIFT_KLL_WIRE_HDR		56
#define SIFT_KLL_WIRE_MAX		(SIFT_KLL_WIRE_HDR + 2 * SIFT_KLL_MAX_LEVELS + 8 + 8 * (3 * SIFT_KLL_K_MAX + SIFT_KLL_MIN_LEVEL_CAP * SIFT_KLL_MAX_LEVELS))
#define SIFT_KLL_COLUMNS_PER_PART 256
typedef struct SiftKll
{
	MemoryContext cxt;
	uint16		k;
	uint8		nlevels;
	bool		l0_sorted;
	uint64		n;				/* values ingested, the sum of the weights of the items */
	double		min;			/* exact */
	double		max;
	uint64		rng;
	uint64		flips;			/* bit h: the parity level h keeps next; it flips at each compaction of the level, so their errors cancel */
	uint32		cap;			/* length of items */
	uint32		tcap;			/* items kept before a compaction: the sum of the capacities of the levels */
	uint32		tmp_cap;
	double	   *tmp;			/* the items a compaction hands up */
	uint32		lvl[SIFT_KLL_MAX_LEVELS + 1];	/* level h is items[lvl[h] .. lvl[h + 1]); the used items end at the end of the array */
	double	   *items;
} SiftKll;
#define sift_kll_init ((bool (*)(SiftKll *s, uint16 k, MemoryContext cxt)) sift_vtbl_core_host[62])
#define sift_kll_init_seeded ((bool (*)(SiftKll *s, uint16 k, uint64 seed, MemoryContext cxt)) sift_vtbl_core_host[63])
#define sift_kll_free ((void (*)(SiftKll *s)) sift_vtbl_core_host[61])
#define sift_kll_add ((bool (*)(SiftKll *s, double v)) sift_vtbl_core_host[57])
#define sift_kll_merge ((void (*)(SiftKll *dst, const SiftKll *src)) sift_vtbl_core_host[64])
#define sift_kll_weight ((uint64 (*)(const SiftKll *s)) sift_vtbl_core_host[69])
#define sift_kll_size ((uint32 (*)(const SiftKll *s)) sift_vtbl_core_host[66])
#define sift_kll_quantiles ((bool (*)(const SiftKll *s, const double *ps, uint32 np, double *out)) sift_vtbl_core_host[65])
#define sift_kll_encode ((uint32 (*)(const SiftKll *s, uint8 *out, uint32 cap)) sift_vtbl_core_host[60])
#define sift_kll_check ((bool (*)(const uint8 *blob, uint32 len)) sift_vtbl_core_host[58])
#define sift_kll_decode ((bool (*)(SiftKll *s, const uint8 *blob, uint32 len, MemoryContext cxt)) sift_vtbl_core_host[59])
typedef struct SiftKllSpecCol
{
	const char *name;			/* in the text of the option: inside the double quotes of a quoted name, whose "" is a quote */
	uint32		len;
	uint16		k;				/* of a kll column */
	bool		kll;			/* false: a column of an hll group */
	bool		quoted;
} SiftKllSpecCol;
#define sift_kll_spec_col_is ((bool (*)(const SiftKllSpecCol *c, const char *name)) sift_vtbl_core_host[67])
#define sift_kll_spec_parse ((const char *(*)(const char *opt, SiftKllSpecCol *cols, uint32 cap, uint32 *n)) sift_vtbl_core_host[68])
/*
 * col/like/simd.h - LIKE '%needle%' and ILIKE '%needle%' on the bytes of a string column: a substring search over 32 bytes (AVX2) or 16 (NEON) at a time, with a scalar body that gives the same
 * answers, and a scan of the strings of a dictionary or of a decoded block of strings in one pass over their bytes.
 *
 * The search compares the first and the last byte of the needle with every position of a block at once and verifies only the positions where both match. The case folded form (ILIKE) folds the
 * ASCII letters of both sides; it keeps the bytes of other characters as they are, which is exact for every row but those that hold a character whose lower case is ASCII only in Unicode: U+0130
 * and U+212A (the dotted capital I and the Kelvin sign), whose lower case is `i` and `k`. A needle that has an `i` or a `k` leaves such a row it did not find the needle in as SIFT_LIKE_MAYBE for
 * the decoder to decide (a row with no byte above 0x7F is always decided here).
 *
 * Strings are bytes: the collation is the caller's to check (a nondeterministic collation, or a case folding that is not ASCII, is the heap's).
 */
#ifndef SIFT_LIKE_SIMD_H
#define SIFT_LIKE_SIMD_H
#include "core/cpu.h"
typedef enum SiftLikeVerdict
{
	SIFT_LIKE_NO,
	SIFT_LIKE_YES,
	SIFT_LIKE_MAYBE				/* only for a case folded needle with an i or a k, on a row with bytes above 0x7F that does not hold it as ASCII */
} SiftLikeVerdict;
typedef struct SiftLikeNeedle
{
	uint8	   *bytes;			/* the needle, with the ASCII capitals made lower case when folded */
	uint32		len;
	bool		fold;
	bool		has_ik;			/* folded, and the needle has an i or a k */
	uint8		first;
	uint8		last;
	uint8		first_or;		/* 0x20 where the byte is a letter and the compare must fold it, else 0 */
	uint8		last_or;
	bool		tw_periodic;	/* Two-Way critical factorization: x[0..tw_ell] == x[tw_per..tw_per+tw_ell] */
	int32		tw_ell;
	uint32		tw_per;
} SiftLikeNeedle;
extern void sift_like_needle_borrow(SiftLikeNeedle *nd, const uint8 *folded, uint32 len, bool fold);
#define sift_like_find ((int64 (*)(const SiftLikeNeedle *nd, const uint8 *hay, size_t hlen)) sift_vtbl_core_host[71])
#define sift_like_dict ((uint32 (*)(const SiftLikeNeedle *nd, uint32 n, const uint32 *off, const uint8 *bytes, uint64 *match, uint64 *maybe)) sift_vtbl_core_host[70])
/* Whether a block has a byte above 0x7F */
#define sift_like_has_high ((bool (*)(const uint8 *p, size_t len)) sift_vtbl_core_host[73])
#define sift_like_fold_ascii ((bool (*)(const uint8 *src, uint8 *dst, size_t len)) sift_vtbl_core_host[72])
typedef enum SiftLikeShape
{
	SIFT_LIKE_OTHER,
	SIFT_LIKE_CONTAINS,
	SIFT_LIKE_PREFIX,
	SIFT_LIKE_SUFFIX,
	SIFT_LIKE_EQUAL
} SiftLikeShape;
typedef struct SiftLikeSimdOps
{
	int64		(*find) (const SiftLikeNeedle *nd, const uint8 *hay, size_t hlen);
	bool		(*has_high) (const uint8 *p, size_t len);
	bool		(*fold_ascii) (const uint8 *src, uint8 *dst, size_t len);
} SiftLikeSimdOps;
extern const SiftLikeSimdOps *sift_like_simd;
#define sift_like_simd_for ((const SiftLikeSimdOps *(*)(SiftSimdLevel level)) sift_vtbl_core_host[74])
extern void sift_like_simd_init(void);
#endif							/* SIFT_LIKE_SIMD_H */
#ifdef SIFT_TESTING
typedef struct SiftExecDictStats
{
	uint64		code_u32_decodes;
	uint64		code_i64_temps;
	uint64		str_view_allocs;
	uint64		group_batches;
	uint64		dist_batches;
	uint64		shared_batches;
} SiftExecDictStats;
extern SiftExecDictStats sift_exec_dict_stats;
#define SIFT_EXEC_DICT_STAT_INC(field) (__atomic_fetch_add(&sift_exec_dict_stats.field, 1, __ATOMIC_RELAXED))
#else
#define SIFT_EXEC_DICT_STAT_INC(field) ((void) 0)
#endif							/* SIFT_TESTING */
#include "core/span.h"
struct SiftCDictLook;
typedef struct SiftCDict
{
	MemoryContext mcxt;
	uint32		n;
	uint32		cap;
	uint32	   *off;			/* n + 1 */
	char	   *bytes;
	Size		nbytes;
	Size		bytescap;
	uint64	   *slots;			/* open addressing table: the hash of the string above its code + 1; built by intern, and by find once the dictionary has been asked a few times */
	uint32		nslots;
	uint32		finds;			/* linear finds so far, before the table is worth building */
	uint32		tests;			/* linear value tests so far, before the sorted order is worth building */
	uint64		orows;			/* rows of top-N scans compared with the strings so far (cdict_order) */
	uint32	   *sorted;			/* the codes in byte order of their strings; built by match once the dictionary has been tested a few times */
	void		(*built) (struct SiftCDict *d, void *arg);	/* a dictionary read in place: called when its hash table or sorted order has just been made, to share them (col/dictcache.c) */
	void	   *built_arg;
	bool		blocked;		/* parsed from the blocks of a segment of column format minor 14 (sift.col_verify checks the minor) */
	bool		stored_order;	/* sorted came from the stored form that is searched in place (sift.col_verify checks it) */
	const struct SiftCDictLook *look;	/* a dictionary that stays in the stream (n only): find and match read the segment (col/f1/seg/seg.c) */
	uint32	   *rows;			/* writer only: the rows of each code (option count_columns); serialized with the order as DICT_LOOKUP_COUNT */
	bool		hashed;			/* writer only: serialize the hash of the strings after the order (DICT_HASHED) */
	bool		packperm;		/* writer only: serialize the order packed (DICT_PERM_PACKED) */
	int			leaf1;			/* writer only: 1 + the leaf of the dictionary (0: unknown), for the hook of the formula */
	const struct SiftColDef *leaf;	/* the leaf of a batch dictionary, named by the errors (NULL: unknown) */
	bool		scan;			/* writer only: the parsed dictionary does not fit the cache, every test that reads it unwraps the strings again (wrap_choose_scan) */
	bool		lz4_blocks;		/* writer only: set by the serializer when a block of the blocks form took LZ4 (the segment is then of minor SIFT_COL_FORMAT_TSIG) */
	bool		tsig;			/* writer only: a blocks form is followed by the trigram signature of each block (DICT_TSIG_MAGIC) */
} SiftCDict;
typedef struct SiftCDictLook
{
	int64		(*find) (const struct SiftCDictLook *look, const char *s, uint32 len);
	uint32		(*match) (const struct SiftCDictLook *look, SiftColOp op, const SiftColValue *c, int nvals, uint64 *lut);
	const char *(*str) (const struct SiftCDictLook *look, uint32 code, uint32 *len);	/* the string of a code, read in place: held until the next call */
} SiftCDictLook;
extern SiftCDict *sift_cdict_create(MemoryContext mcxt);
extern uint32 sift_rs_cdict_intern(SiftCDict *d, const char *s, uint32 len, SiftErrBuf *err);
static inline uint32
sift_cdict_intern(SiftCDict *d, const char *s, uint32 len)
{
	SiftErrBuf	eb = {0};
	uint32		code = sift_rs_cdict_intern(d, s, len, &eb);
	if (code == UINT32_MAX)
		ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED), errmsg("%s", eb.msg), errhint("%s", eb.hint)));
	return code;
}
extern int64 sift_cdict_find(SiftCDict *d, const char *s, uint32 len);
extern uint32 sift_cdict_match(SiftCDict *d, SiftColOp op, const SiftColValue *c, int nvals, uint64 *lut);
#define sift_cstr_cmp ((int (*)(const char *a, uint32 alen, const char *b, uint32 blen)) sift_vtbl_table_host[9])
#define sift_cdict_str ((const char *(*)(const SiftCDict *d, uint32 code, uint32 *len)) sift_vtbl_table_host[1])
#define sift_cdict_view ((void (*)(const SiftCDict *d, uint64 id, SiftColDict *view)) sift_vtbl_table_host[2])
typedef uint32 SiftCTestKind;
typedef struct SiftCTest
{
	SiftCTestKind kind;
	int64		lo;				/* RANGE / NRANGE bounds; for LUT and SET the smallest and largest key that can match */
	int64		hi;
	const int64 *set;			/* palloc'd by sift_ctest_make */
	uint32		nset;
	bool		chain;			/* SET: the nodes on the way to a network (anc_match of core/simd_kern.h with chain_c, chain_flip, chain_bmin, chain_bmax) */
	uint64		chain_c;
	uint64		chain_flip;
	uint64		chain_bmin;
	uint64		chain_bmax;
	const uint64 *lut;			/* palloc'd by sift_ctest_make */
	uint32		lutbits;
	uint64		fold[4];		/* LUT / STR EQ: the bits (code & 255) the test can match, to compare with a zone's set */
	bool		fold_valid;
	const SiftColPred *pred;	/* STR: the predicate, for the zones of inline units (which have no codes); not copied */
	const struct SiftCStrSet *strset;	/* STRS: the constants of an IN or NOT IN list longer than SIFT_CSTRSET_MIN, sorted */
} SiftCTest;
typedef struct SiftCStrSet SiftCStrSet;
#define sift_ctest_make ((void (*)(const SiftColDef *def, SiftCDict *dict, const SiftColPred *p, SiftCTest *t)) sift_vtbl_f1_host[13])
#define sift_ctest_make_strs ((void (*)(const SiftColPred *p, SiftCTest *t)) sift_vtbl_f1_host[14])
typedef struct SiftListLookupDecl
{
	char	   *list_path;
	char	   *fk;
	char	   *schema[2];
	char	   *relation[2];
	char	   *entity_pk;
	char	   *entity_attr;
	char	   *lk_attr;
	char	   *key[2];
	char	   *raw[2];
	char	   *out[2];
	char	   *where;
	char	   *bypass;
} SiftListLookupDecl;
extern SiftListLookupDecl *sift_list_lookup_parse(const char *value, const char *unnest);
typedef struct SiftColSchema
{
	int			ncols;
	int			ngroups;
	bool		contain;		/* some leaf is the head of a range or network with the lanes of its containment operators: column format minor 26 (SIFT_COL_FORMAT_CONTAIN) */
	bool		wide;			/* some leaf is a lane, money or interval (sift_col_def_needs_wide): a segment of this schema is column format minor 5 */
	bool		kinds;			/* some leaf is filled from a jsonb path (sift_col_def_has_kinds): a segment of this schema whose kinds are complete is column format minor 6 */
	bool		connected;		/* some leaf is the found flag of a connection (SIFT_COLD_FOUND): a segment of this schema is column format minor 44 (SIFT_COL_FORMAT_CONN) */
	bool		coded;			/* some derived key of a scope holds store codes (SIFT_COLD_CODED): column format minor 50 (SIFT_COL_FORMAT_SCOPEKEY) */
	bool		scoped;			/* some leaf is the derived key of a scope (SIFT_COLD_SCOPE): a segment of this schema is column format minor 45 (SIFT_COL_FORMAT_SCOPE) */
	SiftColDef *cols;			/* [ncols], paths copied */
	int16	   *child_off;		/* [ncols + 1]: the children of the group leaf g are children[child_off[g] .. child_off[g + 1]), in the order of their ids; NULL without groups */
	int16	   *children;		/* [ncols - ngroups] */
	uint32		hash;			/* of ids, kinds, stores, type OIDs, attnos, parents, paths (not flags) */
} SiftColSchema;
struct SiftFfiFrame;
extern void __attribute__((noreturn)) sift_pg_raise_status(struct SiftFfiFrame *frame, SiftStatus st, const SiftErrBuf *err);
/* Runs a call into Rust that reports to &eb, and raises its error with every field. */
#define SIFT_RS_CHECKED(call_expr) \
	do { \
		SiftErrBuf	eb = {0}; \
		SiftStatus	_st = (call_expr); \
		if (unlikely(_st != SIFT_STATUS_OK)) \
			sift_pg_raise_status(NULL, _st, &eb); \
	} while (0)
#define sift_rs_cschema_create ((SiftColSchema *(*)(MemoryContext mcxt, const SiftColDef *defs, int n, SiftErrBuf *err)) sift_vtbl_table_host[11])
static inline SiftColSchema *
sift_cschema_create(MemoryContext mcxt, const SiftColDef *defs, int n)
{
	SiftErrBuf	eb = {0};
	SiftColSchema *s = sift_rs_cschema_create(mcxt, defs, n, &eb);
	if (s == NULL)
		ereport(ERROR, (errcode(ERRCODE_INVALID_PARAMETER_VALUE), errmsg("%s", eb.msg)));
	return s;
}
#define sift_rs_cschema_serialize ((SiftStatus (*)(const SiftColSchema *s, StringInfo out, SiftErrBuf *err)) sift_vtbl_table_host[4])
static inline void
sift_cschema_serialize(const SiftColSchema *s, StringInfo out)
{
	SIFT_RS_CHECKED(sift_rs_cschema_serialize(s, out, &eb));
}
#define sift_cschema_parse ((SiftColSchema *(*)(MemoryContext mcxt, const void *data, Size len)) sift_vtbl_table_host[3])
#define sift_rs_ident_take ((char *(*)(const char **pp, const char *stops, SiftErrBuf *err)) sift_vtbl_table_host[12])
static inline char *
sift_ident_take(const char **pp, const char *stops)
{
	SiftErrBuf	eb = {0};
	char	   *res = sift_rs_ident_take(pp, stops, &eb);
	if (res == NULL)
		ereport(ERROR, (errcode(ERRCODE_INVALID_PARAMETER_VALUE), errmsg("%s", eb.msg)));
	return res;
}
#define sift_cpagg_leaf_list ((const char *(*)(const char *opt, const SiftColSchema *s, const char *const *names, bool *leaf, bool (*ok) (const SiftColSchema *, const SiftColDef *), const char *bad)) sift_vtbl_f1_host[12])
#endif							/* SIFT_COL_H */
