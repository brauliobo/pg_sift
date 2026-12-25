#ifndef SIFT_COL_SCHEMA_H
#define SIFT_COL_SCHEMA_H

#include "core/host.h"
#include "core/sift_rs_ffi.h"

#include "col/col.h"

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


/* c is each child leaf of the group leaf g of schema s, k its place in the index */

extern SiftColSchema *sift_rs_cschema_create(MemoryContext mcxt, const SiftColDef *defs, int n, SiftErrBuf *err);

/*
 * Copies and validates the leaf list: ids 0..n-1 in order, a child's parent is an earlier GROUP leaf, groups are top level (parent -1),
 * 1 <= n <= SIFT_COL_MAX_COLS. ERRCODE_INVALID_PARAMETER_VALUE otherwise. Allocates in mcxt.
 */
static inline SiftColSchema *
sift_cschema_create(MemoryContext mcxt, const SiftColDef *defs, int n)
{
	SiftErrBuf	eb = {0};
	SiftColSchema *s = sift_rs_cschema_create(mcxt, defs, n, &eb);

	if (s == NULL)
		ereport(ERROR, (errcode(ERRCODE_INVALID_PARAMETER_VALUE), errmsg("%s", eb.msg)));
	return s;
}

/* The SCHEMA section of a segment: magic 'COLS', ncols, hash, per leaf a fixed part and the path */
extern int	sift_cschema_nconn(const SiftColSchema *s);
extern int	sift_cschema_nscope(const SiftColSchema *s);
extern void sift_cschema_serialize(const SiftColSchema *s, StringInfo out);
/* NULL if the bytes are not a schema (the caller raises ERRCODE_INDEX_CORRUPTED) */
extern SiftColSchema *sift_cschema_parse(MemoryContext mcxt, const void *data, Size len);

#endif
