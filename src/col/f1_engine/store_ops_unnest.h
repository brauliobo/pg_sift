/*
 * col/f1_engine/store_ops_unnest.h - the state of one pass of the aggregate scan of a LATERAL unnest over Format 1 (f1_store_ops_unnest.c), shared with the emission of its pairs
 * (f1_store_ops_unnest_emit.c) and the tests of the elements of a row (col/f1_engine/store_ops_unnest_test.c).
 */
#ifndef SIFT_COL_F1_ENGINE_F1_STORE_OPS_UNNEST_H
#define SIFT_COL_F1_ENGINE_F1_STORE_OPS_UNNEST_H

#include "postgres.h"

#include "access/tableam.h"
#include "catalog/pg_class_d.h"
#include "catalog/pg_type_d.h"
#include "executor/executor.h"
#include "optimizer/optimizer.h"
#include "utils/array.h"
#include "utils/date.h"
#include "utils/float.h"
#include "utils/fmgrprotos.h"
#include "utils/lsyscache.h"
#include "utils/rel.h"
#include "utils/timestamp.h"

#include "agg/ffi.h"
#include "agg/expr/str.h"
#include "agg/filter/ffi.h"
#include "agg/gather.h"
#include "agg/expr/pg.h"
#include "agg/pipe.h"
#include "agg/plan/rewrite.h"
#include "agg/qual/bqual.h"
#include "agg/star/ffi.h"
#include "agg/unnest/ffi.h"
#include "agg/unnest/pairs.h"
#include "agg/unnest/unnest.h"
#include "agg/unnest/jsonb.h"
#include "agg/vexpr.h"
#include "agg/vexpr/str.h"
#include "col/f1/store_ops.h"
#include "core/memtrack.h"

StaticAssertDecl(SIFT_F1_MAX_ELEM_COLS == SIFT_AGG_XELEM_COLS, "the element columns of a source are those of the unnest");
StaticAssertDecl(SIFT_F1_MAX_ELEM_ARRAYS == SIFT_AGG_XSTREAMS, "the arrays of a source are the streams of the unnest");

#endif							/* SIFT_COL_F1_ENGINE_F1_STORE_OPS_UNNEST_H */
