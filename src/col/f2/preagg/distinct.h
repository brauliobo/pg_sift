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
 * pass while next_pass asks for another (shape, values, multiplicities), then reads ref. Its scratch is constant.
 */
typedef struct SiftPreaggSetWriter
{
	SiftPartBuf *dist;
	SiftPreaggDistRef ref;
	uint32		n;
	uint32		i;
	uint32		delta_bytes;
	int64		first;
	int64		last;
	uint8		first_mult;
	uint8		mbits;
	uint8		pass;
	bool		all_one;
	bool		fixed;
} SiftPreaggSetWriter;

extern void sift_preagg_set_begin(SiftPreaggSetWriter *w, SiftPartBuf *dist);
extern void sift_preagg_set_put(SiftPreaggSetWriter *w, int64 value, uint8 mult);
extern bool sift_preagg_set_next_pass(SiftPreaggSetWriter *w);
/* A packed integer set read in order, value by value, without unpacking it */
typedef struct SiftPreaggDistIter
{
	SiftSpan	span;			/* the values not read yet */
	const uint8 *counts;		/* 2-bit multiplicities (1, 2, >= 3), NULL when each is `one` */
	uint32		n;
	uint32		i;
	int64		last;
	uint8		mode;
	uint8		one;
	bool		fixed;
	bool		bad;
} SiftPreaggDistIter;

extern bool sift_preagg_dist_iter_init(SiftPreaggDistIter *it, const SiftPreaggDistRef *ref, const uint8 *bytes);
extern bool sift_preagg_dist_iter_next(SiftPreaggDistIter *it, int64 *value, uint8 *mult);
extern void sift_preagg_distinct_add(SiftPreaggDistinct *set, int64 value, const SiftDictEnc *dict, uint8 count);
extern uint32 sift_preagg_distinct_unpack(const SiftPreaggDistRef *ref, const uint8 *bytes, int64 *values,
										  uint8 *mult, uint32 cap);
extern SiftPreaggDistRef sift_preagg_distinct_write(SiftPartBuf *dist, SiftPreaggDistinct *set, const SiftDictEnc *dict);
/*
 * The integer set less the values taken, written to out as *kept: taken is ascending, a value once for each row that leaves it. A
 * stream merge, in scratch constant past out. False when a value taken is not in the set or is taken more often than it holds. A
 * multiplicity of 3 means three or more: up to two can be taken and leave the value in; *saturated is then set, as the multiplicity
 * left is not known.
 */
extern bool sift_preagg_distinct_retract(SiftPartBuf *out, const SiftPreaggDistRef *ref, const uint8 *bytes, const int64 *taken,
										 uint32 ntaken, SiftPreaggDistRef *kept, bool *saturated);
extern SiftPreaggDistRef sift_preagg_distinct_remap(SiftPartBuf *dist, const SiftPreaggDistRef *ref,
												   const uint8 *bytes, const SiftDictEnc *dict);

#endif
