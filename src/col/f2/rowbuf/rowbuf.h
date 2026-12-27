/*
 * col/rowbuf.h - rows in memory, columnar: what a transaction stages for one partition, what a slab or a set of parts is read back into, and what a part is written from.
 *
 * The arrays are parallel; strings are owned by the buffer (copied in the memory context it was made in). sift_rowbuf_sort puts the rows in the order of a part: the sort columns
 * in turn (each ascending with its nulls last unless the spec says SIFT_KEY_DESC or SIFT_KEY_NULLS_FIRST), then the _tid.
 */
#ifndef SIFT_ROWBUF_H
#define SIFT_ROWBUF_H

#include "core/host.h"

#include "col/f2/batch.h"
#include "col/granule/granule.h"
#include "core/limits.h"
#include "core/range.h"

#ifndef SIFT_COLTAG_WIDE_BLOB
#define SIFT_COLTAG_WIDE_BLOB		0xFE
#endif

typedef struct SiftCell
{
	bool		isnull;
	uint8		tag;			/* SIFT_COLTAG_*: a null cell whose value the column could not hold (0: a plain value or null) */
	int64		i;
	double		f;
	const char *s;
	uint32		slen;
	const char *xp;				/* the value of a null cell with a tag, as the column keeps it in its exception (NULL: none kept) */
	uint32		xplen;
} SiftCell;

/* The columns of the rows of a partition: their kinds, the sort columns, and the columns of the pre-aggregate a compacted part is written with (preagg: off by default) */
typedef struct SiftPartSpec
{
	int			ncols;
	const SiftCellKind *kinds;
	int			nsort;
	const uint16 *sort_cols;
	uint8		sort_flags[SIFT_KEY_ORDER_MAX];	/* of each sort column: SIFT_KEY_DESC, SIFT_KEY_NULLS_FIRST; none: ascending, NULLs last */
	bool		sort_without_tid;
	bool		preagg;
	const struct SiftPreaggDecl *preagg_decl;	/* the cubes the user declared, NULL: chosen from the data */
	const uint8 *hints;			/* per column the SiftChunkHint, NULL: all automatic */
	const uint8 *scales;		/* per column the scale of SIFT_CHINT_NUM64 */
	const bool *key_leaf;		/* per column: the leaf of a top-level key of a jsonb document, whose chunks keep on which rows the key exists (SiftColIn.key_leaf); NULL: none */
	const bool *map_key;		/* per column: the `#key` leaf of a map (SiftRows.map_key); NULL: none */
	int			time_col;		/* 1 + the integer column of the time stride index, 0: none */
	int			time_cols[SIFT_MANIFEST_TIME_COLS];	/* 1 + the integer column of each time bound of the manifest (the date and timestamp columns, the key's first), 0: none */
	int			compress_alg;	/* the wrap of the chunks of a part, 0: none */
	/*
	 * Arrays of objects: parent[c] is the column of the lengths of the arrays whose elements column c holds, -1 for a column of the rows (NULL: there are none). A row has as many
	 * values of c as the length it gives, so the rows are added with the elements of their arrays and a column of elements has a value for each element, not for each row.
	 */
	const int16 *parent;
	const struct SiftF2KllCols *kll;	/* the columns whose quantile sketches a part of level 1 and up keeps (SEC_KLL), NULL: none */
	const uint8 *skip_decl;		/* per-column SIFT_SKIP_DECL_* bitmask declared via skip_index DDL, NULL: auto only */
	const SiftPartColIdentity *col_ids;	/* a sift_table: the attribute of each column, kept in the schema of the parts written (ncol_ids == ncols); NULL: a sift_col index */
	int			ncol_ids;
	const void *defaults;		/* a sift_table that has fast defaults or dropped columns: SEC_SCHEMA_DEFAULTS of the parts written, and its stamp (NULL: none) */
	uint64		defaults_len;
	uint32		defaults_stamp;
	uint64		gen;			/* the build of the spec in this backend (sift_part_spec_stamp): specs of one nonzero gen are the same; 0: unstamped */
} SiftPartSpec;

typedef struct SiftRowBuf
{
	int			ncols;
	SiftCellKind *kinds;
	int			n;
	int			max;
	uint64	   *tid;
	uint32	   *xmin;
	uint32	   *cmin;
	SubTransactionId *subxid;
	uint8	  (*keys)[SIFT_BOUND_BYTES];
	int64	  **i;
	double	  **f;
	const char ***s;			/* per column the strings of its rows */
	uint32	  **slen;
	bool	  **isnull;
	uint8	  **tag;
	const char ***xpay;			/* per column, once a value keeps its payload: the payload of each value */
	uint32	  **xplen;
	int16	   *parent;			/* of the spec; NULL when no column holds elements */
	int16		ngroups;		/* the columns of lengths (those that have elements), as groups[0 .. ngroups) ascending */
	int16	   *groups;
	int16	   *child_off;		/* [ngroups + 1]: the columns of elements of groups[i] are children[child_off[i] .. child_off[i + 1]), ascending */
	int16	   *children;
	uint32	  **estart;			/* per column of lengths: the first element of each row and, past the last row, the elements there are (so n + 1 entries) */
	uint32	   *nelem;
	uint32	   *ecap;
	bool		dropped_refs;
	uint64		mem_bytes;
	uint32		row_slot_bytes;	/* what a slot of the row arrays holds, counted into mem_bytes when the arrays grow */
	MemoryContext cx;
	SiftStrArena strs;			/* the strings of the rows: chunks of cx, not an allocation for each */
} SiftRowBuf;

/* Column c holds the elements of the arrays of another column / the lengths of arrays */
static inline bool
sift_rowbuf_is_child(const SiftRowBuf *rb, int c)
{
	return rb->parent != NULL && rb->parent[c] >= 0;
}

static inline bool
sift_rowbuf_is_group(const SiftRowBuf *rb, int c)
{
	return rb->estart != NULL && rb->estart[c] != NULL;
}

typedef void (*SiftRowBufTopTagVisit) (const SiftRowBuf *rb, int col, int row, void *arg);

/* Calls visit for every cell in top-level columns (never element child columns) whose tag equals tag in rows [r0, r1). */
static inline void
sift_rowbuf_visit_top_tag(const SiftRowBuf *rb, uint8 tag, int r0, int r1, SiftRowBufTopTagVisit visit, void *arg)
{
	if (rb == NULL || rb->tag == NULL)
		return;
	r0 = Max(r0, 0);
	r1 = Min(r1, rb->n);
	for (int c = 0; c < rb->ncols; c++)
	{
		if (sift_rowbuf_is_child(rb, c) || rb->tag[c] == NULL)
			continue;
		for (int r = r0; r < r1; r++)
			if (rb->tag[c][r] == tag)
				visit(rb, c, r, arg);
	}
}

typedef void (*SiftRowBufWideVisit) (const SiftRowBuf *rb, int col, int row, const char *bytes, uint32 len, void *arg);

/* Calls visit for every un-disarmed wide blob cell in top-level columns in rows [r0, r1). */
static inline void
sift_rowbuf_visit_wide(const SiftRowBuf *rb, int r0, int r1, SiftRowBufWideVisit visit, void *arg)
{
	if (rb == NULL || rb->tag == NULL || rb->xpay == NULL)
		return;
	r0 = Max(r0, 0);
	r1 = Min(r1, rb->n);
	for (int c = 0; c < rb->ncols; c++)
	{
		if (sift_rowbuf_is_child(rb, c) || rb->tag[c] == NULL || rb->xpay[c] == NULL)
			continue;
		for (int r = r0; r < r1; r++)
			if (rb->tag[c][r] == SIFT_COLTAG_WIDE_BLOB && rb->xpay[c][r] != NULL)
				visit(rb, c, r, rb->xpay[c][r], rb->xplen[c][r], arg);
	}
}

extern SiftRowBuf *sift_rowbuf_new(const SiftPartSpec *spec);
/* A buffer whose memory context has that name: "sift cache ..." for one a backend cache keeps beyond the statement (core/leak_test.c) */
extern SiftRowBuf *sift_rowbuf_new_named(const SiftPartSpec *spec, const char *name);

/* Adds a row: its cells and, for each column of elements, the cells of its elements (elem[c] has as many as the length in the cell of the column of its lengths; NULL when the spec has no such column) */
extern void sift_rowbuf_add(SiftRowBuf *rb, uint64 tid, uint32 xmin, uint32 cmin, SubTransactionId subxid, const uint8 *key, const SiftCell *cells, const SiftCell *const *elem);

/* Row r of src added to dst with the given inserter (elements and payloads included) */
extern void sift_rowbuf_copy_row(SiftRowBuf *dst, const SiftRowBuf *src, int r, uint32 xmin, uint32 cmin, SubTransactionId subxid);

/* The leading sort columns whose cells are integers: a row key, the bounds of the manifest and the key ranges of a scan are made of those alone (a text or a uuid column ends them) */
static inline int
sift_spec_int_keys(const SiftPartSpec *spec)
{
	int			n = 0;

	while (n < spec->nsort && spec->kinds[spec->sort_cols[n]] == SIFT_CELL_INT)
		n++;
	return n;
}

/* The least and greatest key (sift_row_key) and sort cells (sift_row_key_prefix) of some rows */
typedef struct SiftGranuleKeyRange
{
	uint8		lo[SIFT_BOUND_BYTES];
	uint8		hi[SIFT_BOUND_BYTES];
	uint8		plo[SIFT_BOUND_BYTES];
	uint8		phi[SIFT_BOUND_BYTES];
} SiftGranuleKeyRange;

/*
 * A string column of the rows that is held as the integer codes of a dictionary (the kind of its column in the spec of the buffer is SIFT_CELL_INT): what the codes of the dictionary of
 * the part a granule is of are in that dictionary. to == NULL (or no map): the column is read as it is.
 */
typedef struct SiftCodeMap
{
	const uint32 *to;
	uint32		n;
} SiftCodeMap;

/*
 * A part written under another tuple descriptor than the table has now (ALTER TABLE ADD or DROP COLUMN): current column c is chunk phys[c] of the part, or, with phys[c] < 0, a column the
 * part was written before: every row gets the cell missing[c] (all null, or the fast default). The chunks of dropped columns are named by no column and are not read. A numeric column that
 * ALTER TABLE .. TYPE made unconstrained or wider than a scaled integer keeps the parts written before it: with num64_scale[c] >= 0 chunk phys[c] holds scaled integers of that scale (NaN as
 * exceptions) and the current column keeps numeric values; num64_scale is NULL when no column is so.
 */
typedef struct SiftColRemap
{
	int			ncols;
	const int16 *phys;
	const SiftCell *missing;
	const int16 *num64_scale;
	/* the part lacks leaves of the store that no row of it can give (the paths a table declared after the part was written): a part written from it names those leaves of its own as no column's (compact.c) */
	bool		incomplete;
} SiftColRemap;

/* Removes the rows for which drop(rb, r, arg) says so (it may change the rows it keeps); returns the rows removed */
typedef bool (*SiftRowDrop) (SiftRowBuf *rb, int r, void *arg);

/* Row r as a cell of column c */
extern SiftCell sift_rowbuf_cell(const SiftRowBuf *rb, int c, int r);

extern bool sift_rowbuf_sort(SiftRowBuf *rb, const SiftPartSpec *spec);

/*
 * Rows of a part at the level of warm and cold that tie on their sort columns (or all of them, with no sort column) put next to each other when they share a few low-cardinality columns
 * (at most 3, the fewest distinct values first, in a snake order so that a run of values ends where the next begins), or, with no sort column and no such column, in the order of a
 * Hilbert curve over two columns; kept only when the first granule gets at least half a byte a row smaller counting its row addresses. Call it right after sift_rowbuf_sort, before the
 * rows are written. Returns whether the rows moved.
 */
extern bool sift_rowbuf_cluster(SiftRowBuf *rb, const SiftPartSpec *spec, SiftCompressTier tier);

/*
 * The trial of the order of a stream of granules of one part: the first two granules, then one in 128, measure it, and the granules between take the order the last trial kept, unmeasured
 */
typedef struct SiftClusterGate
{
	uint32		probes;
	uint32		since;
	bool		moved;
} SiftClusterGate;

extern bool sift_rowbuf_cluster_gated(SiftRowBuf *rb, const SiftPartSpec *spec, SiftCompressTier tier, SiftClusterGate *gate);

/* The rows as the view a part is written from (the arrays are the buffer's) */
extern SiftRows sift_rowbuf_rows(SiftRowBuf *rb, SiftColIn *cols, const SiftPartSpec *spec);

/* The rows and elements one allocation of each array holds: the key of a row (40 bytes) and a value or address of an element (8) are the widest */
#define ROWBUF_MAX_ROWS		(MaxAllocSize / SIFT_BOUND_BYTES)
#define ROWBUF_MAX_ELEMS	(MaxAllocSize / 8)

static inline int
sift_rowbuf_row_cap(void)
{
	return (int) sift_limit(rowbuf_rows, ROWBUF_MAX_ROWS);
}

static inline uint32
sift_rowbuf_elem_cap(void)
{
	return (uint32) sift_limit(rowbuf_elems, ROWBUF_MAX_ELEMS);
}

static inline bool
sift_rowbuf_at_cap(const SiftRowBuf *rb, int extra_rows)
{
	int			max_rows = sift_rowbuf_row_cap();
	uint32		max_elems = sift_rowbuf_elem_cap();
	uint32		headroom = Min(max_elems / 16, (uint32) (1 << 20));

	if ((int64) rb->n + extra_rows >= max_rows)
		return true;
	for (int gi = 0; gi < rb->ngroups; gi++)
		if (rb->nelem[rb->groups[gi]] >= max_elems - headroom)
			return true;
	return false;
}

extern void sift_rowbuf_free(SiftRowBuf *rb);

#endif							/* SIFT_ROWBUF_H */
