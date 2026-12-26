#ifndef SIFT_SCOPE_ACC_H
#define SIFT_SCOPE_ACC_H

#include "agg/agg.h"
#include "col/f2/scope/int.h"

typedef struct ScopeAggAcc
{
	uint64		cnt;
	SiftCI128	sum;
	double		sum_f;
	int64		min_bits;
	int64		max_bits;
	int32		last_eid;
} ScopeAggAcc;

#endif
