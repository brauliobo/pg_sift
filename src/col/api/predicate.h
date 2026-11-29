#ifndef SIFT_COL_PREDICATE_H
#define SIFT_COL_PREDICATE_H

#include "core/host.h"

#include "col/col.h"

struct SiftCDict;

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
extern void sift_ctest_make(const SiftColDef *def, struct SiftCDict *dict, const SiftColPred *p, SiftCTest *t);

/*
 * The test of a predicate on a leaf whose chunks hold the strings themselves (VAR leaves, and the inline chunks of STR leaves, whose unit has
 * no dictionary to translate the constants with): no dictionary needed, pred must outlive t. For a VAR leaf sift_ctest_make does this.
 */
extern void sift_ctest_make_strs(const SiftColPred *p, SiftCTest *t);

#endif
