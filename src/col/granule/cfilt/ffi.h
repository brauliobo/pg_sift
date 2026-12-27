#ifndef SIFT_COL_GRANULE_CFILT_FFI_H
#define SIFT_COL_GRANULE_CFILT_FFI_H

#include "core/host.h"
#include "core/cpu.h"
#include "col/granule/cfilt/kern.h"
#include "col/codec/codec.h"
#include "core/par/portable.h"
#include "col/ffi.h"
#include "col/granule/filter.h"
#include "col/like/simd.h"

typedef struct SiftCfSimdOps
{
	void		(*range_w8) (const uint8 *p, uint32 n, uint8 a, uint8 span, uint64 *out);
	uint32		(*range_hpack) (const uint8 *packed, uint32 bits, uint32 n, uint32 a, uint32 span, uint64 *out);
	uint32		(*bitmap_hpack) (const uint8 *packed, uint32 bits, uint32 n, const uint64 *bm, uint64 lim, uint64 *out);
	uint32		(*set_hpack) (const uint8 *packed, uint32 bits, uint32 n, const uint32 *vals, uint32 nset, uint64 *out);
	void		(*vblock_set) (const uint8 *src, uint32 W, uint32 rows, const uint32 *vals, uint32 nset, uint64 *out);
	void		(*vblock_bitmap) (const uint8 *src, uint32 W, uint32 rows, const uint64 *bm, uint64 lim, uint64 *out);
} SiftCfSimdOps;

extern const SiftCfSimdOps *sift_cf_simd;
extern const SiftCfSimdOps *sift_cf_simd_for(SiftSimdLevel level);
extern void sift_cf_simd_init(void);

/* What the kernels did on this thread, for the tests and the counters of a scan: the chunks they tested, by the node they read, and those they left to the filters of the codec */
typedef struct SiftCfCcStats
{
	uint64		node[10];		/* by node tag of the codec (SIFT_CCN_*), the root under its wrappers */
	uint64		declined;
} SiftCfCcStats;

extern _Thread_local SiftCfCcStats sift_cf_cc_stats;

/*
 * Tests the keys of the chunk with t by the kernels: true when they read the chunk, with dense holding a bit for each of its sift_cc_nrows keys (the words past them 0); false: the chunk is not one
 * they read and dense is not written. dense has SIFT_COL_NWORDS(n) words.
 *
 * The scan uses it for the sets of more keys than a few ranges can take (granule_filter.c), where the codec decodes the chunk and searches each key: the kernels test a set as a bitmap of the offsets
 * (or of the entries of a dictionary, or the runs), 3 to 200 times faster on every node (tests/cfilt_cc_test.c prints both). The ranges stay with the filters of the codec: they run in vector registers
 * on the vertical packing and the arrays, and are 2.5 to 4 times faster than these kernels, which read the same nodes (also printed).
 */
extern bool sift_cf_cc_filter(const SiftCc *cc, const SiftCfTest *t, uint64 *dense);

/* On a worker (core/par/portable.h): *handled is what sift_cf_cc_filter returns; false, with err filled, when the arena is full */
extern bool sift_cf_cc_filter_a(SiftArena *a, SiftErr *err, const SiftCc *cc, const SiftCfTest *t, uint64 *dense, bool *handled);

/*
 * The bits of the rows of a string chunk that pass a <>, LIKE '%lit%', ILIKE '%lit%' or NOT LIKE '%lit%' predicate, for the values of dense_live (a bit for each value of the chunk, live_nn of them set;
 * NULL: all): the strings of the others are not decoded or tested and their bits are not defined; the chunks of strings that sit in the bytes of the record are tested in place and allocate nothing, and
 * a block or a FSST chunk keeps what it decoded in the memo (the live strings of a FSST chunk are decoded alone when they are few). false: the predicate or the chunk is one the caller decodes row by row.
 */
extern bool sift_cfstr_bits_live(const SiftCfiltPred *cp, const SiftChunk *c, const uint64 *dense_live, uint32 live_nn, uint64 *dense);

/*
 * The strings a filter decoded whole (a block or a FSST chunk) are kept for the view of the same granule. A memo is the leader's (sift_cfstr_memo_open makes it in cx, and it is gone when cx is reset or
 * deleted; the functions without _in find it, and only on the backend thread) or a worker's: a SiftStrMemo the worker owns, zeroed, passed to the *_in and *_a functions, whose strings are the arena's, so a worker zeroes it whenever it
 * rewinds the arena. sift_cfstr_memo_strs_in gives the strings of the rows (ascending; NULL: the first nrows rows) of column col of v from the memo, false when the filter kept nothing for the column.
 */
#define SIFT_STR_MEMO_MAX	8

typedef struct SiftStrMemoEnt
{
	const char *rec;
	int			col;
	const uint32 *offs;
	const char *bytes;
	const uint64 *live;			/* the ranks that were decoded (the others are empty in offs), NULL: all */
} SiftStrMemoEnt;

struct SiftStrMemo
{
	MemoryContext cx;			/* the strings are chunks of cx; NULL: they are the arena's */
	int			n;
	SiftStrMemoEnt e[SIFT_STR_MEMO_MAX];
};

extern void sift_cfstr_memo_open(MemoryContext cx);
extern SiftStrMemo *sift_cfstr_memo_active(void);
extern bool sift_cfstr_memo_strs_in(const SiftStrMemo *m, const SiftGranuleView *v, int col, const uint16 *rows, uint16 nrows, SiftStrCell *out);

/* The same filter keeping what it decodes in m (NULL: nothing is kept) */
extern bool sift_cfstr_bits_live_in(SiftStrMemo *m, const SiftCfiltPred *cp, const SiftChunk *c, const uint64 *dense_live, uint32 live_nn, uint64 *dense);

/* On a worker: *handled is what sift_cfstr_bits_live returns; false, with err filled, is a damaged chunk or an arena that is full */
extern bool sift_cfstr_bits_live_a(SiftArena *a, SiftErr *err, SiftStrMemo *m, const SiftCfiltPred *cp, const SiftChunk *c, const uint64 *dense_live, uint32 live_nn, uint64 *dense, bool *handled);

#endif
