#ifndef SIFT_PREAGG_DISTINCT_H
#define SIFT_PREAGG_DISTINCT_H

#include "col/f2/preagg/v2.h"
#include "core/span.h"

typedef struct SiftPreaggDistinct
{
	uint16		n;
	uint16		cap;
	bool		packed;
	bool		over;
	uint16		bm_bytes;
	int64	   *vals;
	uint8	   *bm;
} SiftPreaggDistinct;

/*
 * Writes an ascending stream of (value, multiplicity) as the smallest integer set: the caller puts the whole stream once per
 * pass while next_pass asks for another (shape, values, multiplicities), then reads ref. Its scratch is constant. Exact
 * multiplicities are kept exact; a stream with one of SIFT_PDIST_MULT_SAT is written with 2-bit multiplicities.
 */
typedef struct SiftPreaggSetWriter
{
	SiftPartBuf *dist;
	SiftPreaggDistRef ref;
	uint32		n;
	uint32		i;
	uint32		delta_bytes;
	uint32		mult_bytes;
	int64		first;
	int64		last;
	uint32		first_mult;
	uint8		mbits;
	uint8		pass;
	bool		all_one;
	bool		saturated;
	bool		fixed;
} SiftPreaggSetWriter;

extern void sift_preagg_set_begin(SiftPreaggSetWriter *w, SiftPartBuf *dist);
extern void sift_preagg_set_put(SiftPreaggSetWriter *w, int64 value, uint32 mult);
extern bool sift_preagg_set_next_pass(SiftPreaggSetWriter *w);

#define SIFT_PDIST_MULT_SAT	UINT32_MAX	/* the multiplicity a 2-bit code of 3 reads as: three or more, not known */

/* A packed integer set read in order, value by value, without unpacking it */
typedef struct SiftPreaggDistIter
{
	SiftSpan	span;			/* the values not read yet */
	const uint8 *counts;		/* 2-bit multiplicities (1, 2, >= 3), NULL when each is `one` or follows its value */
	uint32		n;
	uint32		i;
	int64		last;
	uint8		mode;
	uint8		one;
	bool		fixed;
	bool		bad;
} SiftPreaggDistIter;

extern bool sift_preagg_dist_iter_init(SiftPreaggDistIter *it, const SiftPreaggDistRef *ref, const uint8 *bytes);
extern bool sift_preagg_dist_iter_next(SiftPreaggDistIter *it, int64 *value, uint32 *mult);
extern void sift_preagg_distinct_add(SiftPreaggDistinct *set, int64 value, const SiftDictEnc *dict, uint32 count);
extern uint32 sift_preagg_distinct_unpack(const SiftPreaggDistRef *ref, const uint8 *bytes, int64 *values,
										  uint32 *mult, uint32 cap);
/* The values of the set: the codes (U32_LIST, DICT_BM) or the integers (I64_LIST), ascending; at most cap of them, else cap + 1 */
/* The same decoder on a compute thread: UINT32_MAX for a malformed list. */
extern uint32 sift_preagg_dist_decode(const SiftPreaggDistRef *ref, const uint8 *bytes, int64 *out, uint32 cap);
extern uint32 sift_preagg_dist_values(const SiftPreaggDistRef *ref, const uint8 *bytes, int64 *out, uint32 cap);
extern SiftPreaggDistRef sift_preagg_distinct_write(SiftPartBuf *dist, SiftPreaggDistinct *set, const SiftDictEnc *dict);
/*
 * The integer set less the values taken, written to out as *kept: taken is ascending, a value once for each row that leaves it. A
 * stream merge, in scratch constant past out. False when a value taken is not in the set or is taken more often than it holds. A
 * multiplicity of SIFT_PDIST_MULT_SAT (sets written before multiplicities were exact) means three or more: up to two can be taken
 * and leave the value in; *saturated is then set, as the multiplicity left is not known.
 */
extern bool sift_preagg_distinct_retract(SiftPartBuf *out, const SiftPreaggDistRef *ref, const uint8 *bytes, const int64 *taken,
										 uint32 ntaken, SiftPreaggDistRef *kept, bool *saturated);
extern SiftPreaggDistRef sift_preagg_distinct_remap(SiftPartBuf *dist, const SiftPreaggDistRef *ref,
												   const uint8 *bytes, const SiftDictEnc *dict);

#endif
