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

static inline double
scope_bits_double(int64 bits) { double d; memcpy(&d, &bits, sizeof(d)); return d; }

extern Datum sift_scope_acc_datum(const SiftAggCall *a, const ScopeAggAcc *acc, bool stored_float,
                                  bool has_rows, bool *isnull);

#endif
