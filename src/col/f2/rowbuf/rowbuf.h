#ifndef SIFT_ROWBUF_H
#define SIFT_ROWBUF_H
#include "core/host.h"
#include "col/f2/meta.h"
#include "col/granule/granule.h"
#include "core/limits.h"
#include "core/sift.h"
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
extern void sift_rowbuf_add(SiftRowBuf *rb, uint64 tid, uint32 xmin, uint32 cmin, SubTransactionId subxid, const uint8 *key, const SiftCell *cells, const SiftCell *const *elem);
typedef struct SiftColRemap
{
	int			ncols;
	const int16 *phys;
	const SiftCell *missing;
	const int16 *num64_scale;
	bool		incomplete;
} SiftColRemap;
extern SiftCell sift_rowbuf_cell(const SiftRowBuf *rb, int c, int r);
extern bool sift_rowbuf_sort(SiftRowBuf *rb, const SiftPartSpec *spec);
typedef struct SiftClusterGate
{
	uint32		probes;
	uint32		since;
	bool		moved;
} SiftClusterGate;
extern SiftRows sift_rowbuf_rows(SiftRowBuf *rb, SiftColIn *cols, const SiftPartSpec *spec);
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
extern void sift_rowbuf_free(SiftRowBuf *rb);
#endif							/* SIFT_ROWBUF_H */
