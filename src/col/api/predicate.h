#ifndef SIFT_COL_PREDICATE_H
#define SIFT_COL_PREDICATE_H

#include "core/host.h"
#include "core/sift_rs_ffi.h"
#include "col/col.h"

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

/* The two searches a test makes of a dictionary, for one that stays in the stream */
typedef struct SiftCDictLook
{
	int64		(*find) (const struct SiftCDictLook *look, const char *s, uint32 len);
	uint32		(*match) (const struct SiftCDictLook *look, SiftColOp op, const SiftColValue *c, int nvals, uint64 *lut);
	const char *(*str) (const struct SiftCDictLook *look, uint32 code, uint32 *len);	/* the string of a code, read in place: held until the next call */
} SiftCDictLook;

extern SiftCDict *sift_cdict_create(MemoryContext mcxt);
extern uint32 sift_rs_cdict_intern(SiftCDict *d, const char *s, uint32 len, SiftErrBuf *err);
/* The code of the value, adding it when new; len <= SIFT_COL_MAX_VALUE (ERRCODE_PROGRAM_LIMIT_EXCEEDED otherwise) */
static inline uint32
sift_cdict_intern(SiftCDict *d, const char *s, uint32 len)
{
	SiftErrBuf	eb = {0};
	uint32		code = sift_rs_cdict_intern(d, s, len, &eb);

	if (code == UINT32_MAX)
		ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED), errmsg("%s", eb.msg), errhint("%s", eb.hint)));
	return code;
}
/* The code, or -1 */
extern int64 sift_cdict_find(SiftCDict *d, const char *s, uint32 len);
/* Sets in lut the bit of every code whose string satisfies op (LT, LE, GT, GE in byte order, PREFIX) against c; returns how many */
/* c: the nvals constants of the predicate (more than one only for ICONTAINS) */
extern uint32 sift_cdict_match(SiftCDict *d, SiftColOp op, const SiftColValue *c, int nvals, uint64 *lut);
/* Bytewise order of strings */
extern int	sift_cstr_cmp(const char *a, uint32 alen, const char *b, uint32 blen);

/* The bytes and length of a code < d->n */
extern const char *sift_cdict_str(const SiftCDict *d, uint32 code, uint32 *len);
/* The same of a dictionary that stays in the stream (d->look), whose string is held until the next call for any code of it */
extern void sift_cdict_view(const SiftCDict *d, uint64 id, SiftColDict *view);

/*
 * Tests: a predicate of a leaf made executable against one segment's dictionary (a STR constant becomes a code or a LUT; a constant
 * absent from the dictionary makes EQ / IN / PREFIX match nothing and NE / NOTIN everything non-NULL).
 */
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

/* dict: the segment's dictionary of the leaf (STR; may be NULL for the other stores). Allocates the LUT in CurrentMemoryContext. */
extern void sift_ctest_make(const SiftColDef *def, SiftCDict *dict, const SiftColPred *p, SiftCTest *t);

/*
 * The test of a predicate on a leaf whose chunks hold the strings themselves (VAR leaves, and the inline chunks of STR leaves, whose unit has
 * no dictionary to translate the constants with): no dictionary needed, pred must outlive t. For a VAR leaf sift_ctest_make does this.
 */
extern void sift_ctest_make_strs(const SiftColPred *p, SiftCTest *t);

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

extern void sift_cschema_serialize(const SiftColSchema *s, StringInfo out);
/* NULL if the bytes are not a schema (the caller raises ERRCODE_INDEX_CORRUPTED) */
extern SiftColSchema *sift_cschema_parse(MemoryContext mcxt, const void *data, Size len);

extern char *sift_rs_ident_take(const char **pp, const char *stops, SiftErrBuf *err);

/* One name of an option list up to a character of stops, trimmed or in double quotes (palloc'd; empty at the end); *pp is left on the stop. ERROR for a quote that is not closed */
static inline char *
sift_ident_take(const char **pp, const char *stops)
{
	SiftErrBuf	eb = {0};
	char	   *res = sift_rs_ident_take(pp, stops, &eb);

	if (res == NULL)
		ereport(ERROR, (errcode(ERRCODE_INVALID_PARAMETER_VALUE), errmsg("%s", eb.msg)));
	return res;
}

/* Resolves the names of a column list against the schema, or checks syntax when s is NULL. */
extern const char *sift_cpagg_leaf_list(const char *opt, const SiftColSchema *s, const char *const *names, bool *leaf,
									bool (*ok) (const SiftColSchema *, const SiftColDef *), const char *bad);

#endif	/* SIFT_COL_PREDICATE_H */
