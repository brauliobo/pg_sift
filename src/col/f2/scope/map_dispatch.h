#ifndef SIFT_F2_SCOPE_MAP_DISPATCH_H
#define SIFT_F2_SCOPE_MAP_DISPATCH_H

#include "common/hashfn.h"

#include "col/f2/scope/int.h"

/* Each bucket names measure slots, so one mask selects the requested leaves even when their dictionaries reuse codes. */
typedef struct MapDispatch
{
	SiftMeasMask bucket[2 * SIFT_SCOPE_MEAS_CAP];
} MapDispatch;

typedef struct SiftMapProjection
{
	const SiftScopeMapMeasure *m;
	int			val;
	int32		code;
	uint32		key_len;
	int64	   *out;
	uint8	   *out_null;
	const int64 *values;
	const bool *nulls;
} SiftMapProjection;

struct SiftPreaggPart;

#endif
