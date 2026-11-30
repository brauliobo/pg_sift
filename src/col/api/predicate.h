#ifndef SIFT_COL_PREDICATE_H
#define SIFT_COL_PREDICATE_H

#include "core/host.h"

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
/* The code of the value, adding it when new; len <= SIFT_COL_MAX_VALUE (ERRCODE_PROGRAM_LIMIT_EXCEEDED otherwise) */
extern uint32 sift_cdict_intern(SiftCDict *d, const char *s, uint32 len);
/* "the sift_col column "name", path p" of a leaf, for the messages of the limits; "a sift_col column" when the leaf has no name */
extern const char *sift_cleaf_label(const struct SiftColDef *leaf);
/* The code, or -1 */
extern int64 sift_cdict_find(SiftCDict *d, const char *s, uint32 len);
/* Whether a string passes a LT, LE, GT, GE (byte order) or PREFIX predicate on the string c */
extern bool sift_cstr_matches(SiftColOp op, const char *s, uint32 len, const SiftColValue *c);
/* Sets in lut the bit of every code whose string satisfies op (LT, LE, GT, GE in byte order, PREFIX) against c; returns how many */
/* c: the nvals constants of the predicate (more than one only for ICONTAINS) */
extern uint32 sift_cdict_match(SiftCDict *d, SiftColOp op, const SiftColValue *c, int nvals, uint64 *lut);
extern void sift_cstrs_contains(uint64 *out, const char *bytes, const uint32 *off, uint32 n, SiftColOp op, const SiftColValue *c, int nvals);
/* Bytewise order of strings */
extern int	sift_cstr_cmp(const char *a, uint32 alen, const char *b, uint32 blen);
/* The strings of a dictionary in byte order, by position: a search of them is the same whether they are in memory or in the stream */
typedef struct SiftCSorted
{
	uint32		n;
	const char *(*str) (const void *ctx, uint32 pos, uint32 *len);
	const void *ctx;
} SiftCSorted;
static inline int
sift_csorted_cmp(const SiftCSorted *s, uint32 pos, const SiftColValue *c)
{
	uint32		len;
	const char *p = s->str(s->ctx, pos, &len);

	return sift_cstr_cmp(p, len, c->v.s, c->len);
}

static inline bool
sift_csorted_prefix(const SiftCSorted *s, uint32 pos, const SiftColValue *c)
{
	uint32		len;
	const char *p = s->str(s->ctx, pos, &len);

	return sift_cstr_matches(SIFT_COLOP_PREFIX, p, len, c);
}

extern uint32 sift_csorted_bound(const SiftCSorted *s, const SiftColValue *c, bool after);
extern void sift_csorted_range(const SiftCSorted *s, SiftColOp op, const SiftColValue *c, uint32 *from, uint32 *to);
/* The bytes and length of a code < d->n */
extern const char *sift_cdict_str(const SiftCDict *d, uint32 code, uint32 *len);
/* The same of a dictionary that stays in the stream (d->look), whose string is held until the next call for any code of it */
extern const char *sift_cdict_get(const SiftCDict *d, uint32 code, uint32 *len);
/* the hash of the tables of dictionaries in memory (never stored) */
extern uint32 sift_cdict_mem_hash(const char *s, uint32 len);
extern void sift_cdict_view(const SiftCDict *d, uint64 id, SiftColDict *view);

/*
 * Tests: a predicate of a leaf made executable against one segment's dictionary (a STR constant becomes a code or a LUT; a constant
 * absent from the dictionary makes EQ / IN / PREFIX match nothing and NE / NOTIN everything non-NULL).
 */
typedef enum SiftCTestKind
{
	SIFT_CT_NONE,				/* no row matches */
	SIFT_CT_NONNULL,			/* every non-NULL row */
	SIFT_CT_RANGE,				/* lo <= key <= hi (signed, key domain) */
	SIFT_CT_NRANGE,				/* non-NULL and not in [lo, hi] */
	SIFT_CT_LUT,				/* STR: lut bit of the code (lutbits >= the dictionary size) */
	SIFT_CT_ISNULL,
	SIFT_CT_NOTNULL,
	SIFT_CT_SET,				/* INT/F4/F8 IN with two or more distinct constants: key is one of set[] (ascending) */
	SIFT_CT_NSET,				/* non-NULL and none of set[] */
	SIFT_CT_STRS				/* STRS and ISTR chunks: pred holds, string by string; an inline chunk first filters on its prefix blob */
} SiftCTestKind;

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

/*
 * The one matcher of an IN list over strings or bytes: the constants sorted once, a binary search for each value (a comparison with each constant up to
 * SIFT_CSTRSET_MIN). The chunks of strings and the records of a write buffer (sift_cwbuf_lookup) use it; for the keys of the integer leaves the same
 * sorted set is the SIFT_CT_SET of sift_ctest_make, probed with sift_ctest_key.
 */
#define SIFT_CSTRSET_MIN	8
typedef struct SiftCStrSet SiftCStrSet;
extern SiftCStrSet *sift_cstrset_make(const SiftColValue *vals, int n);
extern bool sift_cstrset_has(const SiftCStrSet *s, const char *str, uint32 len);
/* Whether key is one of the keys a test of an integer leaf (RANGE, SET, NONE...) holds, as the units' filter decides it */
extern bool sift_ctest_key(const SiftCTest *t, int64 key);

/* dict: the segment's dictionary of the leaf (STR; may be NULL for the other stores). Allocates the LUT in CurrentMemoryContext. */
extern void sift_ctest_make(const SiftColDef *def, SiftCDict *dict, const SiftColPred *p, SiftCTest *t);

/*
 * The test of a predicate on a leaf whose chunks hold the strings themselves (VAR leaves, and the inline chunks of STR leaves, whose unit has
 * no dictionary to translate the constants with): no dictionary needed, pred must outlive t. For a VAR leaf sift_ctest_make does this.
 */
extern void sift_ctest_make_strs(const SiftColPred *p, SiftCTest *t);

#endif
