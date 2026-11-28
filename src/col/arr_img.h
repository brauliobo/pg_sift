/*
 * col/arr_img.h - the elements of the stored image of an array (a detoasted ArrayType of int4, int8 or text elements, any alignment), read in place in the order unnest gives them, NULL ones
 * included: the && and @> tests of Format 2 (col/f2/pred/ext.h) and the unnest of an array an index keeps as its image alone, in both formats. Portable (core/host.h).
 */
#ifndef SIFT_COL_ARR_IMG_H
#define SIFT_COL_ARR_IMG_H

#include "core/host.h"
#include "col/col.h"

typedef struct SiftArrImg
{
	const uint8 *p;
	uint64		len;
	uint64		pos;			/* the bytes of the next element */
	uint32		idx;			/* and its place */
	uint32		nitems;			/* the elements of every dimension, NULL ones included */
	const uint8 *nullmap;		/* NULL when no element is */
	SiftArrKind kind;
} SiftArrImg;

typedef enum SiftArrStep
{
	SIFT_ARR_BAD = -1,			/* the image does not hold the element: the heap decides the row */
	SIFT_ARR_END,
	SIFT_ARR_NULL,
	SIFT_ARR_VALUE
} SiftArrStep;

/* The walk of an image whose elements are of kind; false for an image it does not take (another element type, a header it cannot read): the heap decides the row */
extern bool sift_arr_img_open(SiftArrImg *a, SiftArrKind kind, const uint8 *img, uint32 img_len);
/* The next element in the order unnest gives them: a text as *p and *len (into the image), an integer as *v */
extern SiftArrStep sift_arr_img_next(SiftArrImg *a, const uint8 **p, uint32 *len, int64 *v);

#endif							/* SIFT_COL_ARR_IMG_H */
