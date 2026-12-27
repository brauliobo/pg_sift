#include "postgres/ffi.h"
#include "executor/tuptable.h"

SiftStatus sift_pg_exec_drop_slot(TupleTableSlot *s, SiftErrBuf *err) { SIFT_LEAF_TRY(ExecDropSingleTupleTableSlot(s)); }
SiftStatus sift_pg_exec_clear_tuple(TupleTableSlot *s, SiftErrBuf *err) { SIFT_LEAF_TRY(ExecClearTuple(s)); }
