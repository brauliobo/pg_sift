#ifndef SIFT_AGG_DISTINCT_FFI_H
#define SIFT_AGG_DISTINCT_FFI_H

#include "postgres.h"
#include "agg/acc_type.h"
#include "agg/distinct/u64.h"
#include "core/host.h"
#include "agg/vec.h"
#include "agg/batch.h"
#include "agg/bytes.h"

typedef struct SiftTieredSet SiftTieredSet;

typedef struct SiftDistinct SiftDistinct;

/* The key of a row of several columns */
typedef SiftBytes SiftDistinctKey;

/* Numeric wire bytes with display scale zeroed so 1.0 and 1.00 have identical bytes; caller pfree()s. */
extern bytea *sift_distinct_numeric_wire(Datum d);

#endif
