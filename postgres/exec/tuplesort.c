#include "postgres/ffi.h"
#include "utils/tuplesort.h"

SiftStatus sift_pg_tuplesort_end(Tuplesortstate *sort, SiftErrBuf *err) { SIFT_LEAF_TRY(tuplesort_end(sort)); }
SiftStatus sift_pg_tuplesort_perform(Tuplesortstate *sort, SiftErrBuf *err) { SIFT_LEAF_TRY(tuplesort_performsort(sort)); }
